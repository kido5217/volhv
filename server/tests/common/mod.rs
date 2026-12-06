//! Shared loopback fake for provider contract tests (llm-turn 3.x/4.x):
//! a scripted HTTP/1.1 upstream that answers each incoming request from a
//! plan list (the LAST plan repeats forever), counting requests. Raw
//! sockets on purpose — wiremock delivers fixed bodies whole and cannot
//! hold a stream open, go silent, or drop mid-body (design constraint that
//! forces the hand-rolled fake; precedent: signature_e2e's inline fake).
//!
//! Included by every test file that needs it (`mod common;`); subsets of
//! the surface are used per file, hence the allow.
//!
//! context-turns 4.0: every request's FULL body bytes are recorded too,
//! exposed via [`Fake::request_bodies`] — the wire-shape witness asserts
//! what the provider actually wrote (uninterpreted, in arrival order).

#![allow(dead_code)]

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// How a scripted SSE response ends after its events.
#[derive(Clone)]
pub enum End {
    /// Final `data: [DONE]` event and the terminating chunk: clean.
    Done,
    /// Close the connection without [DONE]: EOF (or a decode error) at
    /// the client, never a happy end.
    Eof,
    /// Keep the connection open with no further bytes: the idle clock
    /// runs out on its own.
    Stall,
}

/// One request's scripted answer.
#[derive(Clone)]
pub enum Plan {
    /// Fixed status; `retry_after` rides verbatim as the seconds header.
    Status {
        status: u16,
        retry_after: Option<&'static str>,
    },
    /// 200 SSE; each event is one `data:` event (a payload starting with
    /// ':' is written as a raw comment line), `gap_ms` between writes.
    Sse {
        events: Vec<String>,
        end: End,
        gap_ms: u64,
    },
    /// Accept, then close without any response bytes: a pre-stream
    /// transport failure the provider must see as an attempt failure.
    CloseNow,
    /// 200 SSE headers, then hold the connection with zero bytes:
    /// starves the first-token clock.
    HeadersThenStall,
    /// Accept and read the request, then answer with NOTHING — not even
    /// response headers: starves the request itself (the send never
    /// resolves without a watchdog armed at send time).
    Silence,
    /// 200 SSE whose ONE event is written in two wire writes split at
    /// `split_at` bytes of the event payload (a mid-`data:`-line TCP
    /// fragment, `gap_ms` apart), then the sentinel and trailer: the
    /// receiver must reassemble the line exactly.
    SseFragmented {
        event: String,
        split_at: usize,
        gap_ms: u64,
    },
}

pub struct Fake {
    /// `http://{addr}` — the settings-shaped base url.
    pub url: String,
    pub requests: Arc<AtomicUsize>,
    bodies: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl Fake {
    /// Every recorded request body, in arrival order (context-turns 4.0).
    pub fn request_bodies(&self) -> Vec<Vec<u8>> {
        self.bodies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

pub fn spawn(plans: Vec<Plan>) -> Fake {
    let requests = Arc::new(AtomicUsize::new(0));
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").expect("loopback bind");
    std_listener.set_nonblocking(true).unwrap();
    let listener = TcpListener::from_std(std_listener).expect("tokio adopt");
    let addr = listener.local_addr().unwrap();
    let counter = requests.clone();
    let recorder = bodies.clone();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(serve(listener, counter, recorder, plans));
    });
    Fake {
        url: format!("http://{addr}"),
        requests,
        bodies,
    }
}

async fn serve(
    listener: TcpListener,
    counter: Arc<AtomicUsize>,
    recorder: Arc<Mutex<Vec<Vec<u8>>>>,
    plans: Vec<Plan>,
) {
    // Held-open sockets for Stall/HeadersThenStall: parked forever so the
    // client experiences a live-but-silent stream.
    let mut parked: Vec<TcpStream> = Vec::new();
    loop {
        let (mut sock, _) = listener.accept().await.unwrap();
        let n = counter.fetch_add(1, Ordering::SeqCst);
        let body = read_request(&mut sock).await;
        recorder
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(body);
        let plan = plans[n.min(plans.len() - 1)].clone();
        match plan {
            Plan::CloseNow => drop(sock),
            Plan::Silence => parked.push(sock),
            Plan::Status {
                status,
                retry_after,
            } => {
                let head = format!(
                    "HTTP/1.1 {status} {}\r\ncontent-length: 4\r\n{}connection: close\r\n\r\nnope",
                    reason(status),
                    retry_after
                        .map(|v| format!("retry-after: {v}\r\n"))
                        .unwrap_or_default()
                );
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
            Plan::HeadersThenStall => {
                let _ = sock
                    .write_all(
                        b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                          transfer-encoding: chunked\r\n\r\n",
                    )
                    .await;
                parked.push(sock);
            }
            Plan::SseFragmented {
                event,
                split_at,
                gap_ms,
            } => {
                let _ = sock
                    .write_all(
                        b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                          transfer-encoding: chunked\r\n\r\n",
                    )
                    .await;
                // One event, TWO HTTP chunks: the chunk boundary lands
                // mid-`data:`-line (mid-JSON) — the case a whole-event
                // writer can never produce and the reassembly buffer
                // must survive.
                let payload = format!("data: {event}\n\n");
                assert!(
                    split_at > 0 && split_at < payload.len(),
                    "SseFragmented must split INSIDE the payload (0 would \
                     emit the chunked terminator): split_at {split_at}, len {}",
                    payload.len()
                );
                let at = split_at;
                let _ = sock.write_all(format!("{at:x}\r\n").as_bytes()).await;
                let _ = sock.write_all(&payload.as_bytes()[..at]).await;
                let _ = sock.write_all(b"\r\n").await;
                if gap_ms > 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(gap_ms)).await;
                }
                let rest = payload.len() - at;
                let _ = sock.write_all(format!("{rest:x}\r\n").as_bytes()).await;
                let _ = sock.write_all(&payload.as_bytes()[at..]).await;
                let _ = sock.write_all(b"\r\n").await;
                write_chunk(&mut sock, "data: [DONE]").await;
                let _ = sock.write_all(b"0\r\n\r\n").await;
                drop(sock);
            }
            Plan::Sse {
                events,
                end,
                gap_ms,
            } => {
                let _ = sock
                    .write_all(
                        b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                          transfer-encoding: chunked\r\n\r\n",
                    )
                    .await;
                for ev in events {
                    if gap_ms > 0 {
                        tokio::time::sleep(std::time::Duration::from_millis(gap_ms)).await;
                    }
                    let line = if ev.starts_with(':') {
                        ev
                    } else {
                        format!("data: {ev}")
                    };
                    write_chunk(&mut sock, &line).await;
                }
                match end {
                    End::Done => {
                        write_chunk(&mut sock, "data: [DONE]").await;
                        let _ = sock.write_all(b"0\r\n\r\n").await;
                        drop(sock);
                    }
                    End::Eof => drop(sock),
                    End::Stall => parked.push(sock),
                }
            }
        }
    }
}

async fn read_request(sock: &mut TcpStream) -> Vec<u8> {
    // Read headers, then the Content-Length body: the provider always
    // sends a small JSON body; nothing here interprets it — the caller
    // records the bytes exactly as they arrived.
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        if sock.read(&mut byte).await.unwrap_or(0) == 0 {
            return Vec::new();
        }
        buf.push(byte[0]);
    }
    let lowered = String::from_utf8_lossy(&buf).to_lowercase();
    let length: usize = lowered
        .lines()
        .find_map(|l| l.strip_prefix("content-length:"))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0);
    let mut body = vec![0u8; length];
    if length > 0 {
        let _ = sock.read_exact(&mut body).await;
    }
    body
}

async fn write_chunk(sock: &mut TcpStream, event_line: &str) {
    let payload = format!("{event_line}\n\n");
    let _ = sock
        .write_all(format!("{:x}\r\n", payload.len()).as_bytes())
        .await;
    let _ = sock.write_all(payload.as_bytes()).await;
    let _ = sock.write_all(b"\r\n").await;
}

fn reason(status: u16) -> &'static str {
    match status {
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        408 => "Request Timeout",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Status",
    }
}
