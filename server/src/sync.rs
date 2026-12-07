//! WebSocket sync relay (walking-skeleton design D1 + D6).
//!
//! Hand-rolled version-vector exchange in Axum — `loro-websocket-server`'s
//! interval-persistence model conflicts with the same-transaction BLOB
//! persistence (memory #302), so the relay borrows only the standard shape:
//! hello → catch-up export → live fan-out. Browsers are read-only replicas
//! of block content: a post-hello frame is absorbed only through the
//! opinion lane below (client-writable order/tip/entry opinions, never
//! content or placement); anything else severs, never absorbed.
//!
//! Frame contract (D6, byte-level, binary WS messages): 1-byte tag +
//! payload. `0x01 hello` = `u8 ver_len` + UTF-8 version + `u32be vv_len` +
//! state-vector bytes; `0x02 update` = raw Loro update export bytes; `0x03
//! ephemeral` = raw EphemeralStore encode bytes (group 5); `0x04 err` = `u8
//! code` + UTF-8 reason, codes 1 version-mismatch / 2 protocol-violation /
//! 3 turn-failure / 4 opinion-schema-violation (sessions change D6: the
//! frame is rejected, the connection stays).
//!
//! Post-hello, `0x02` is the ONE frame kind a peer may send, and only via
//! the opinion lane (sessions change D2): every such frame passes the gate
//! in [`crate::doc::DocService::apply_opinion_frame`] — opinion-only
//! containers, schema pass under the commits guard — and anything else
//! severs, never absorbed.

use crate::app::AppState;
use crate::doc::SyncFrame;
use axum::Router;
use axum::extract::State;
use axum::extract::ws::Message as WsMessage;
use axum::extract::ws::WebSocket;
use axum::extract::ws::WebSocketUpgrade;
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::response::IntoResponse as _;
use axum::response::Response;
use axum::routing::get;
use futures_util::{SinkExt, StreamExt};
use loro::VersionVector;
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio::time::{Duration, timeout};

pub const TAG_HELLO: u8 = 0x01;
pub const TAG_UPDATE: u8 = 0x02;
pub const TAG_EPHEMERAL: u8 = 0x03;
pub const TAG_ERR: u8 = 0x04;

/// `err` codes (D6): 1–2 sever, 3 is a broadcast survivors receive, 4
/// rejects one opinion frame while the connection stays (sessions D6).
pub const ERR_VERSION_MISMATCH: u8 = 1;
pub const ERR_PROTOCOL: u8 = 2;
pub const ERR_TURN_FAILURE: u8 = 3;
pub const ERR_OPINION_SCHEMA: u8 = 4;

/// What the reader does with the peer after a gate verdict on its frame.
pub enum OpinionAction {
    /// Applied or inertly dropped: keep the connection open.
    Keep,
    /// Send the err frame and KEEP the connection (code-4 rejections).
    Notice { code: u8, reason: String },
    /// Send the err frame, then close (protocol violations).
    Sever { code: u8, reason: String },
}

/// How long a socket may take to produce its hello frame. "Missing hello"
/// is only observable as a timeout; the value is generous because the
/// client's WASM first load races this clock.
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);

/// Cap on ONE websocket write. A peer that stopped reading (full TCP
/// buffers, half-open socket) must never pin `run_peer` — and with it
/// `serve`'s return — to an unbounded `send().await`: the drain cut
/// cannot fire while a write is pending, so every write is capped and
/// exceeding the cap counts the peer dead. Two seconds bounds the
/// worst-case post-drain tail at one cap per in-flight write, at
/// skeleton-scale frame sizes (KB-class catch-up, LAN doctrine).
const WRITE_CAP: Duration = Duration::from_secs(2);

/// Sever a not-yet-split socket with an err code: capped send, capped
/// close. Uncapped, either await can hang on a peer that stopped
/// reading — sever paths must never themselves become the hang.
async fn sever(mut socket: WebSocket, code: u8, reason: &str) {
    let _ = timeout(
        WRITE_CAP,
        socket.send(WsMessage::Binary(err_frame(code, reason).into())),
    )
    .await;
    let _ = timeout(WRITE_CAP, socket.close()).await;
}

/// Capped data write on a not-yet-split socket: true when delivered
/// within the cap.
async fn send_capped(socket: &mut WebSocket, bytes: Vec<u8>) -> bool {
    matches!(
        timeout(WRITE_CAP, socket.send(WsMessage::Binary(bytes.into()))).await,
        Ok(Ok(()))
    )
}

/// One tagged wire frame (D6): tag byte then payload, nothing between.
pub fn frame(tag: u8, payload: &[u8]) -> Vec<u8> {
    frame_for(tag, payload)
}

fn frame_for(tag: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + payload.len());
    out.push(tag);
    out.extend_from_slice(payload);
    out
}

/// `err` frame: code byte + UTF-8 reason.
pub fn err_frame(code: u8, reason: &str) -> Vec<u8> {
    let mut p = Vec::with_capacity(1 + reason.len());
    p.push(code);
    p.extend_from_slice(reason.as_bytes());
    frame(TAG_ERR, &p)
}

/// `hello` payload: `u8 ver_len` + version + `u32be vv_len` + vv bytes.
pub fn hello_payload(version: &str, vv: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + version.len() + 4 + vv.len());
    out.push(version.len() as u8);
    out.extend_from_slice(version.as_bytes());
    out.extend_from_slice(&(vv.len() as u32).to_be_bytes());
    out.extend_from_slice(vv);
    out
}

/// Split a `hello` payload back into (version, vv bytes); `None` on any
/// framing violation (declared lengths that do not match the body).
pub fn parse_hello(payload: &[u8]) -> Option<(&str, &[u8])> {
    let (&ver_len, rest) = payload.split_first()?;
    if rest.len() < ver_len as usize {
        return None;
    }
    let (version, rest) = rest.split_at(ver_len as usize);
    let version = std::str::from_utf8(version).ok()?;
    if rest.len() < 4 {
        return None;
    }
    let vv_len = u32::from_be_bytes(rest[..4].try_into().ok()?) as usize;
    // Exact length both ways: a declared vv followed by trailing bytes (or
    // short of them) is a framing violation — the prefix never parses on.
    if rest[4..].len() != vv_len {
        return None;
    }
    let vv = &rest[4..];
    Some((version, vv))
}

/// Router holding the sync surface. Group 6 mounts the HTTP endpoints and
/// assets alongside this.
pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/ws", get(ws_handler))
        .with_state(state)
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
) -> Response {
    // Origin gate. WebSocket upgrades bypass CORS, so without this a page
    // on any origin could open ws://<this server>/ws from the user's own
    // browser and read every token and placement (the zero-auth policy is
    // scoped to the LAN, not to arbitrary web origins). A present Origin
    // must name the request Host exactly; an ABSENT Origin is allowed —
    // non-browser clients (native tools, tests) send none, and a browser
    // always sends one, so nothing web-reachable slips through.
    if let Some(origin) = headers.get(axum::http::header::ORIGIN) {
        let host_matches = headers
            .get(axum::http::header::HOST)
            .and_then(|h| h.to_str().ok())
            .is_some_and(|host| origin_matches_host(origin.as_bytes(), host.as_bytes()));
        if !host_matches {
            return (
                StatusCode::FORBIDDEN,
                "websocket origin does not match host",
            )
                .into_response();
        }
    }
    ws.on_upgrade(move |socket| run_peer(socket, state.service.clone(), state.shutdown_signal()))
}

/// `scheme://authority` Origin vs the request Host authority, with default
/// ports normalized (`http:` implies 80, `https:` implies 443) so an
/// implicit-port origin still names its host.
fn origin_matches_host(origin: &[u8], host: &[u8]) -> bool {
    let scheme = match origin {
        o if o.starts_with(b"http://") => &b"http"[..],
        o if o.starts_with(b"https://") => &b"https"[..],
        _ => return false,
    };
    let authority = &origin[scheme.len() + 3..];
    let authority = match authority.iter().position(|&c| c == b'/') {
        Some(i) => &authority[..i],
        None => authority,
    };
    let default_port: u16 = match scheme {
        b"http" => 80,
        b"https" => 443,
        _ => return false,
    };
    split_authority(authority, default_port) == split_authority(host, default_port)
}

/// `host[:port]` → `(host, port)`, with an absent port taking `default`
/// (bracketed IPv6 literals keep their closing bracket before the port).
fn split_authority(authority: &[u8], default: u16) -> (&[u8], u16) {
    let colon = if authority.starts_with(b"[") {
        // IPv6: find the colon after the closing bracket, if any.
        authority.iter().position(|&c| c == b']').and_then(|close| {
            authority[close..]
                .iter()
                .position(|&c| c == b':')
                .map(|p| close + p)
        })
    } else {
        authority.iter().position(|&c| c == b':')
    };
    match colon {
        Some(i) => (
            &authority[..i],
            std::str::from_utf8(&authority[i + 1..])
                .ok()
                .and_then(|p| p.parse().ok())
                .unwrap_or(default),
        ),
        None => (authority, default),
    }
}

/// One peer's whole life: handshake, catch-up, then two cooperative tasks
/// (a single writer owns the sink; a reader that sees any peer-authored
/// frame severs through the writer, so err-before-close ordering holds).
async fn run_peer(
    mut socket: WebSocket,
    service: Arc<crate::doc::DocService>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) {
    // A peer whose upgrade resolves after begin_shutdown subscribes to a
    // watch whose value is ALREADY true — changed() would never resolve and
    // the connection would hold serve() forever (round-7's hang class,
    // subscribe-after-send variant). Check the value on entry, and select
    // on the signal through hello: no gap between the two states.
    if *shutdown.borrow_and_update() {
        return; // drain underway: drop quietly, replicas are disposable
    }
    let hello = tokio::select! {
        r = timeout(HELLO_TIMEOUT, socket.recv()) => r,
        // Cut before hello lands: sever now rather than wait out
        // HELLO_TIMEOUT with the sink idle while the server stops.
        _ = shutdown.changed() => return,
    };
    let first = match hello {
        Ok(Some(Ok(WsMessage::Binary(bytes)))) => bytes,
        Ok(Some(Ok(_))) | Ok(Some(Err(_))) | Ok(None) => {
            // Text/invalid/closed first frame: hello never arrived as binary.
            sever(socket, ERR_PROTOCOL, "hello required").await;
            return;
        }
        Err(_) => {
            sever(socket, ERR_PROTOCOL, "hello timeout").await;
            return;
        }
    };

    let (tag, payload) = match first.split_first() {
        Some((t, p)) => (*t, p),
        None => {
            sever(socket, ERR_PROTOCOL, "empty frame").await;
            return;
        }
    };
    if tag != TAG_HELLO {
        sever(socket, ERR_PROTOCOL, "hello must be first").await;
        return;
    }
    let Some((version, vv_bytes)) = parse_hello(payload) else {
        sever(socket, ERR_PROTOCOL, "malformed hello").await;
        return;
    };
    // D5 version gate: identical release strings only, exact equality. An
    // empty version is the versionless-client case — also refused here,
    // before any decode work or doc data can leak.
    if version != loro::LORO_VERSION {
        let reason = format!("server loro is {}", loro::LORO_VERSION);
        sever(socket, ERR_VERSION_MISMATCH, &reason).await;
        return;
    }
    let Ok(peer_vv) = VersionVector::decode(vv_bytes) else {
        sever(socket, ERR_PROTOCOL, "undecodable state vector").await;
        return;
    };

    // A failed rewind poisons the live doc for the life of the process
    // (doc.rs `recovery_required`): refuse the join rather than export
    // placements no block row backs. The HTTP read surface stays exact —
    // the log is the authority.
    if service.recovery_required() {
        sever(
            socket,
            ERR_PROTOCOL,
            "server needs recovery: restart required",
        )
        .await;
        return;
    }

    // Mid-stream join recovery (design D6) + catch-up (D1), composed
    // atomically: the live subscription registers BEFORE the catch-up
    // export, and the export is composed under the commits guard — so a
    // commit can neither slip into a gap between export and registration,
    // nor leak from a transaction still able to roll back. Frames the
    // receiver already buffers may overlap the snapshot/export; import is
    // idempotent and ephemeral entries are LWW, so overlap converges.
    let (mut live, ephemeral, catch_up) = match service.join_snapshot(&peer_vv).await {
        Ok(join) => join,
        // The flag can flip WHILE we waited for the commits guard (a commit
        // failing its rewind sets it under that same guard): re-export from
        // a poisoned doc is exactly what the entry check above exists to
        // prevent, so the check inside join_snapshot is the one that
        // closes the race — this arm makes the outcome a code-2 sever.
        Err(crate::doc::JoinError::RecoveryRequired) => {
            sever(
                socket,
                ERR_PROTOCOL,
                "server needs recovery: restart required",
            )
            .await;
            return;
        }
        Err(e @ crate::doc::JoinError::Export(_)) => {
            sever(socket, ERR_PROTOCOL, &e.to_string()).await;
            return;
        }
    };
    // The ephemeral snapshot goes first (None when idle: no frame, no
    // apply cost for the common idle join), then everything the peer's
    // declared vv does not cover as ONE update frame.
    // Capped writes with the cut re-checked between frames: a peer that
    // stops reading here can cost at most one WRITE_CAP of shutdown,
    // never an unbounded stall past the drain window.
    if *shutdown.borrow_and_update() {
        return;
    }
    if let Some(snapshot) = ephemeral
        && !send_capped(&mut socket, frame(TAG_EPHEMERAL, &snapshot)).await
    {
        return;
    }
    if *shutdown.borrow_and_update() {
        return;
    }
    if !send_capped(&mut socket, frame(TAG_UPDATE, &catch_up)).await {
        return;
    }
    // Replay recent turn failures (round-10): a code-3 that fired during
    // this peer's connection gap reached only the then-live peers — the
    // ephemeral snapshot carries live keys, never missed tombstones — so
    // without this a reconnecting tab renders a dead turn as streaming
    // until unrelated activity repaints it. Idempotent client-side, so
    // failures this peer already saw cost a no-op re-delivery.
    for prompt_id in service.replayable_failures() {
        // Same discipline as the catch-up loop: if the drain cut landed
        // between frames, stop writing — do not start a replay write the
        // socket may already be losing.
        if *shutdown.borrow_and_update() {
            return;
        }
        if !send_capped(&mut socket, err_frame(ERR_TURN_FAILURE, &prompt_id)).await {
            return;
        }
    }
    let (mut sink, mut stream) = socket.split();
    let (tx, mut control) = mpsc::channel::<PeerControl>(4);

    let writer = tokio::spawn(async move {
        let mut shutdown = shutdown;
        loop {
            // Biased: the drain cut outranks queued frames — under load the
            // writer must never keep streaming into a past-deadline socket
            // just because a frame was ready first.
            tokio::select! {
                biased;
                // Drain window elapsed (or the server state is gone): cut
                // this replica. Post-upgrade hyper ignores graceful_shutdown,
                // so this watch arm is the only thing that lets `serve`
                // return with a browser tab open.
                _ = shutdown.changed() => break,
                msg = control.recv() => match msg {
                    Some(PeerControl::Sever { code, reason }) => {
                        let _ = timeout(
                            WRITE_CAP,
                            sink.send(WsMessage::Binary(err_frame(code, &reason).into())),
                        )
                        .await;
                        break;
                    }
                    Some(PeerControl::Notice { code, reason }) => {
                        // err frame, no close (code-4). A write the stalled
                        // peer cannot receive is treated as death — same
                        // cap discipline as every other write.
                        let sent = timeout(
                            WRITE_CAP,
                            sink.send(WsMessage::Binary(err_frame(code, &reason).into())),
                        )
                        .await;
                        if !matches!(sent, Ok(Ok(()))) {
                            break;
                        }
                    }
                    Some(PeerControl::Bye) | None => break,
                },
                live_frame = live.recv() => match live_frame {
                    Ok(frame) => {
                        // One channel, one writer: doc-update vs ephemeral
                        // arrival order per peer equals server send order —
                        // D3's broadcast-before-clear needs nothing more.
                        let out = match frame {
                            SyncFrame::Update(bytes) => frame_for(TAG_UPDATE, &bytes),
                            SyncFrame::Ephemeral(bytes) => frame_for(TAG_EPHEMERAL, &bytes),
                            // Code 3 is a survivor broadcast: peers learn
                            // the turn died and keep their connection (D6).
                            SyncFrame::TurnFailure { prompt_id } => {
                                err_frame(ERR_TURN_FAILURE, &prompt_id)
                            }
                        };
                        let sent =
                            timeout(WRITE_CAP, sink.send(WsMessage::Binary(out.into()))).await;
                        if !matches!(sent, Ok(Ok(()))) {
                            break; // socket dead or stalled past the cap
                        }
                    }
                    // A lagged consumer is a dead consumer: disconnect it
                    // rather than let one slow replica back-pressure the
                    // fan-out (spec: replicas are disposable).
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => break,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                },
            }
        }
        let _ = timeout(WRITE_CAP, sink.close()).await;
    });

    let reader = tokio::spawn(async move {
        // The opinion lane (sessions change D2): the ONE frame kind a peer
        // may send post-hello is 0x02, and only through the gate. A frame
        // under review holds the reader — later frames queue behind it in
        // the socket — serializing one connection's own writes, the shape
        // the staging client sends (one write, await the ack).
        //
        // Per-connection token bucket (task 2.1 lane bound): every accepted
        // 0x02 buys a fork (O(doc)) plus a guard-held validation — cheap to
        // ask, costly to answer. Burst 20, +10/s refill: a human-driven
        // client writes tens per minute; the breach path exists for flood
        // abusers, not for typing. Breach severs as a protocol violation
        // (the frame is abuse, not a schema slip).
        const OPINION_BURST: u32 = 20;
        const OPINION_REFILL_PER_SEC: u64 = 10;
        let mut tokens = OPINION_BURST;
        let mut last_refill = std::time::Instant::now();
        while let Some(msg) = stream.next().await {
            let action: OpinionAction = match msg {
                Ok(WsMessage::Binary(bytes)) => match bytes.split_first() {
                    Some((tag, payload)) if *tag == TAG_UPDATE => {
                        let now = std::time::Instant::now();
                        let elapsed = now.duration_since(last_refill);
                        let secs = elapsed.as_secs();
                        if secs > 0 {
                            tokens = tokens
                                .saturating_add(
                                    (secs * OPINION_REFILL_PER_SEC).min(u32::MAX as u64) as u32,
                                )
                                .min(OPINION_BURST);
                            // Advance by the WHOLE seconds credited, not to
                            // `now`: the sub-second remainder still owes its
                            // refill. Resetting to `now` silently burns it —
                            // a frame at t=1.09s credits 1s and discards
                            // 90ms; by t=2.01s only 0.92s has counted and a
                            // steady 10/s client could be severed inside
                            // its own budget.
                            last_refill += std::time::Duration::from_secs(secs);
                        }
                        if tokens == 0 {
                            OpinionAction::Sever {
                                code: ERR_PROTOCOL,
                                reason: "opinion frame rate exceeded".into(),
                            }
                        } else {
                            tokens -= 1;
                            // Detached commit owner. The gate's tail —
                            // live import, persist, rewind-on-failure,
                            // relay — must NOT live or die with this
                            // socket: if the writer side exits first
                            // (dead or stalled peer), the select below
                            // ABORTS this reader, and an in-flight
                            // `.await` inside `apply_opinion_frame` would
                            // be dropped between the live mutation and
                            // its BLOB row — the doc then carries an
                            // opinion no log holds, and the next join
                            // exports it. Same discipline as a committed
                            // turn outliving its HTTP connection (#344):
                            // spawn the sequence, await only its verdict.
                            // If this reader dies, the task runs to
                            // completion — persist or rewind finishes,
                            // and the relay rides the service's fan-out
                            // channel, not this socket.
                            let svc = service.clone();
                            let bytes = payload.to_vec();
                            match tokio::spawn(async move { svc.apply_opinion_frame(&bytes).await })
                                .await
                            {
                                Ok(action) => action.into_action(),
                                // The gate task panicked: a server-side
                                // fault, not the peer's protocol error —
                                // sever with the protocol code (the only
                                // D6 action for a fault verdict), the
                                // reason names the true cause.
                                Err(_) => OpinionAction::Sever {
                                    code: ERR_PROTOCOL,
                                    reason: "opinion gate task failed".into(),
                                },
                            }
                        }
                    }
                    Some((_, _)) => OpinionAction::Sever {
                        code: ERR_PROTOCOL,
                        reason: "peers must not send frames".into(),
                    },
                    None => OpinionAction::Sever {
                        code: ERR_PROTOCOL,
                        reason: "empty frame".into(),
                    },
                },
                Ok(WsMessage::Text(_)) => OpinionAction::Sever {
                    code: ERR_PROTOCOL,
                    reason: "text frames not accepted".into(),
                },
                Ok(_) => continue, // ping/pong close: axum answers pings; close ends the stream
                Err(_) => break,   // transport death: no frame to send
            };
            match action {
                // Frame applied (or dropped inertly): connection stays.
                // The writer relays an applied frame to every peer incl.
                // this one — the echo is the commit ack (D4).
                OpinionAction::Keep => continue,
                // err frame without close (code-4: the client discards the
                // staged op, the connection stays — D6).
                OpinionAction::Notice { code, reason } => {
                    if tx.send(PeerControl::Notice { code, reason }).await.is_err() {
                        break;
                    }
                    continue;
                }
                // Ordering: the writer emits the err frame then closes;
                // after sending, no further peer frames are processed.
                OpinionAction::Sever { code, reason } => {
                    let _ = tx.send(PeerControl::Sever { code, reason }).await;
                    break;
                }
            }
        }
        // Peer closed or died: let the writer drain and exit.
        let _ = tx.send(PeerControl::Bye).await;
    });

    // Either side ending ends the peer — but NOT symmetrically: when the
    // reader exits it may have queued a Sever the writer must still deliver
    // (err-before-close), so the reader arm DRAINS the writer (it exits via
    // control-channel close) instead of aborting it; only the writer arm
    // aborts, because a finished writer has nothing left to hand off.
    let mut writer = writer;
    let mut reader = reader;
    tokio::select! {
        _ = &mut writer => { reader.abort(); }
        _ = &mut reader => { let _ = writer.await; }
    }
}

/// Internal reader→writer signaling. Not a wire type.
enum PeerControl {
    /// Send the typed err frame, then sever — err-before-close per D6.
    Sever { code: u8, reason: String },
    /// Send the typed err frame and KEEP the connection (code-4 opinion
    /// rejections; D6: the frame fails, the connection survives).
    Notice { code: u8, reason: String },
    /// Peer-initiated end: close quietly.
    Bye,
}
