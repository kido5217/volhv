//! The skeleton's signature integration test (walking-skeleton task 8.2)
//! and the mismatched-peer test (8.3): a real server on a real socket,
//! two real WS peers, HTTP on the same origin, real restart from SQLite.

use futures_util::{SinkExt, StreamExt};
use loro::awareness::EphemeralStore;
use loro::{LoroDoc, LoroValue};
use std::net::SocketAddr;
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

type Peer = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

/// The real `volhv serve` binary on a chosen port: full-process e2e.
/// (The library-level serve path is serve_e2e's restart coverage.)
async fn spawn_server(dir: &TempDir) -> (SocketAddr, tokio::process::Child) {
    spawn_server_with(dir, &[]).await
}

/// Same, with extra `serve` argv (e.g. `("--abort-at", "3")`): flags are
/// only truly covered when a test drives the real binary with real argv.
async fn spawn_server_with(dir: &TempDir, extra: &[&str]) -> (SocketAddr, tokio::process::Child) {
    let db = dir.path().join("sig.db");
    let config = dir.path().join("volhv.toml");
    // Grab a free port, release it, and hand it to the child via config.
    let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = probe.local_addr().unwrap();
    drop(probe);
    std::fs::write(
        &config,
        format!(
            "[llm]\nurl = \"https://x.test\"\nmodel_id = \"m\"\n\n[database]\nurl = \"sqlite://{}\"\n\n[server]\nlisten = \"{}\"\n",
            db.display(),
            addr,
        ),
    )
    .unwrap();
    let child = tokio::process::Command::new(env!("CARGO_BIN_EXE_volhv"))
        .args(["--config", config.to_str().unwrap(), "serve"])
        .args(extra)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    // Wait for the port to accept before any client touches it.
    for _ in 0..100 {
        if tokio::net::TcpStream::connect(addr).await.is_ok() {
            return (addr, child);
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("server did not bind {addr}");
}

fn hello_frame(version: &str, vv: &[u8]) -> Vec<u8> {
    let v = version.as_bytes();
    let mut out = vec![server::sync::TAG_HELLO, v.len() as u8];
    out.extend_from_slice(v);
    out.extend_from_slice(&(vv.len() as u32).to_be_bytes());
    out.extend_from_slice(vv);
    out
}

async fn join_peer(addr: SocketAddr, version: &str, doc: &LoroDoc) -> Peer {
    let (mut ws, _) = connect_async(format!("ws://{addr}/ws")).await.unwrap();
    let vv = doc
        .frontiers_to_vv(&doc.state_frontiers())
        .unwrap_or_default();
    ws.send(Message::Binary(hello_frame(version, &vv.encode()).into()))
        .await
        .unwrap();
    ws
}

/// Raw HTTP/1.1 (close-term) client: no library in the e2e path.
async fn http(addr: SocketAddr, method: &str, path: &str, body: &str) -> (u16, String) {
    let ctype = if body.is_empty() {
        ""
    } else {
        "Content-Type: application/json\r\n"
    };
    let mut sock = tokio::net::TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Length: {}\r\nConnection: close\r\n{ctype}\r\n{body}",
        body.len()
    );
    sock.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    sock.read_to_end(&mut raw).await.unwrap();
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("head");
    let head = String::from_utf8_lossy(&raw[..split]).to_lowercase();
    let status: u16 = head
        .split_whitespace()
        .nth(1)
        .expect("status")
        .parse()
        .unwrap();
    (
        status,
        String::from_utf8_lossy(&raw[split + 4..]).to_string(),
    )
}

fn order_ids(doc: &LoroDoc) -> Vec<String> {
    let list = doc.get_movable_list("order");
    (0..)
        .map_while(|i| list.get(i))
        .map(|v| match v.into_value().unwrap() {
            LoroValue::String(s) => s.to_string(),
            other => format!("{other:?}"),
        })
        .collect()
}

#[tokio::test]
async fn signature_full_loop_two_peers_and_restart() {
    let dir = TempDir::new().unwrap();
    let text = server::commands::serve::DEMO_TEXT;
    let (addr, mut server) = spawn_server(&dir).await;

    // Two peers join an empty server.
    let doc_a = LoroDoc::new();
    let doc_b = LoroDoc::new();
    let mut peer_a = join_peer(addr, loro::LORO_VERSION, &doc_a).await;
    let mut peer_b = join_peer(addr, loro::LORO_VERSION, &doc_b).await;

    // Parentless POST /turn over real HTTP.
    let (status, body) = http(addr, "POST", "/turn", r#"{"text":"hello volhv"}"#).await;
    assert_eq!(status, 202, "accepted, got {status} {body}");
    let prompt_id = serde_json::from_str::<serde_json::Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Ephemeral partial seen mid-stream by both peers, then the commits.
    let key = format!("turn:{prompt_id}");
    let eph_a = EphemeralStore::new(60_000);
    let eph_b = EphemeralStore::new(60_000);
    let mut partial_seen_a = false;
    let mut partial_seen_b = false;
    let mut committed_a = false;
    let mut committed_b = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while !(committed_a && committed_b) {
        tokio::select! {
            // Both sockets open but silent must FAIL at the deadline,
            // not park the select forever (the top-of-loop check can
            // only fire after a frame lands).
            _ = tokio::time::sleep_until(deadline) =>
                panic!("no convergence within 15s (deadline branch)"),
            msg = peer_a.next() => match msg.expect("peer_a open").expect("peer_a frame") {
                Message::Binary(b) if b[0] == server::sync::TAG_EPHEMERAL => {
                    eph_a.apply(&b[1..]).unwrap();
                    if let Some(LoroValue::String(t)) = eph_a.get(&key)
                        && !t.is_empty()
                        && t.chars().count() < text.chars().count()
                    {
                        assert!(
                            !committed_a,
                            "peer_a learned a partial AFTER importing its commit (wire order violated)"
                        );
                        partial_seen_a = true;
                    }
                }
                Message::Binary(b) if b[0] == server::sync::TAG_UPDATE => {
                    doc_a.import(&b[1..]).unwrap();
                    // Convergence means the RESPONSE placement, not merely
                    // an update frame (an empty catch-up frame arrives at
                    // join time by design).
                    let committed_now = order_ids(&doc_a).len() >= 2;
                    if committed_now && !committed_a {
                        // Assert AT the commit import: a final-only assert
                        // could also be satisfied by a partial that landed
                        // AFTER the commit — the wrong causal direction.
                        assert!(
                            partial_seen_a,
                            "peer_a committed before ever seeing a partial"
                        );
                    }
                    committed_a = committed_now;
                }
                other => panic!("unexpected peer_a frame: {other:?}"),
            },
            msg = peer_b.next() => match msg.expect("peer_b open").expect("peer_b frame") {
                Message::Binary(b) if b[0] == server::sync::TAG_EPHEMERAL => {
                    eph_b.apply(&b[1..]).unwrap();
                    // Independent of peer A: B silently missing every
                    // ephemeral frame while still importing doc updates
                    // must fail THIS flag, not A's.
                    if let Some(LoroValue::String(t)) = eph_b.get(&key)
                        && !t.is_empty()
                        && t.chars().count() < text.chars().count()
                    {
                        assert!(
                            !committed_b,
                            "peer_b learned a partial AFTER importing its commit (wire order violated)"
                        );
                        partial_seen_b = true;
                    }
                }
                Message::Binary(b) if b[0] == server::sync::TAG_UPDATE => {
                    doc_b.import(&b[1..]).unwrap();
                    let committed_now = order_ids(&doc_b).len() >= 2;
                    if committed_now && !committed_b {
                        assert!(
                            partial_seen_b,
                            "peer_b committed before ever seeing a partial"
                        );
                    }
                    committed_b = committed_now;
                }
                other => panic!("unexpected peer_b frame: {other:?}"),
            },
        }
    }
    // Per-connection frame order (server broadcast-before-clear, ordered
    // writer queue) makes each flag causally EARLIER than that peer's
    // commit import, so both prove "partial before commit", per peer.
    assert!(
        partial_seen_a && partial_seen_b,
        "mid-stream partial must be visible on BOTH peers before the commit          (a={partial_seen_a}, b={partial_seen_b}, keys={:?}, val={:?})",
        eph_a.keys(),
        eph_a.get(&key),
    );
    assert_eq!(order_ids(&doc_a), order_ids(&doc_b), "peers converged");
    assert_eq!(order_ids(&doc_a).len(), 2, "prompt + response placed");

    // Block content from the read surface, exact envelope and parenting.
    let (status, body) = http(addr, "GET", "/blocks", "").await;
    assert_eq!(status, 200);
    let history: Vec<serde_json::Value> = serde_json::from_str(&body).unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0]["payload"]["text"], "hello volhv");
    // The binary serves the scripted demo provider: its text, not ours.
    assert_eq!(history[1]["payload"]["text"], text);
    assert_eq!(history[1]["parent"], serde_json::json!(prompt_id));
    let response_id = history[1]["id"].as_str().unwrap().to_string();
    let (status, body) = http(addr, "GET", &format!("/blocks/{response_id}"), "").await;
    assert_eq!(status, 200);
    let single: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(single["payload"]["text"], text);
    drop(peer_a);
    drop(peer_b);

    // RESTART: kill the process, boot a fresh one on the same database —
    // a fresh peer's catch-up must rebuild the exact pre-restart document
    // state, and SQLite still answers content.
    server.kill().await.unwrap();
    server.wait().await.unwrap();
    let (addr2, _server2) = spawn_server(&dir).await;
    let doc_c = LoroDoc::new();
    let mut peer_c = join_peer(addr2, loro::LORO_VERSION, &doc_c).await;
    // Import catch-up frames until the doc carries the committed placement.
    while order_ids(&doc_c).len() < 2 {
        let msg = tokio::time::timeout(Duration::from_secs(5), peer_c.next())
            .await
            .expect("catch-up update frame")
            .expect("frame")
            .expect("no error");
        let Message::Binary(b) = msg else {
            panic!("expected catch-up update, got {msg:?}")
        };
        assert_eq!(b[0], server::sync::TAG_UPDATE);
        doc_c.import(&b[1..]).unwrap();
    }
    assert_eq!(
        order_ids(&doc_c),
        order_ids(&doc_a),
        "restart replays state"
    );
    let (status, body) = http(addr2, "GET", &format!("/blocks/{response_id}"), "").await;
    assert_eq!(status, 200);
    assert!(body.contains("skeleton online"));
}

#[tokio::test]
async fn mismatched_peer_rejected_before_any_update() {
    let dir = TempDir::new().unwrap();
    let (addr, _server) = spawn_server(&dir).await;
    let (mut ws, _) = connect_async(format!("ws://{addr}/ws")).await.unwrap();
    ws.send(Message::Binary(
        hello_frame("0.0.0-not-the-pair", &[]).into(),
    ))
    .await
    .unwrap();
    // First frame: the err, and nothing else ever.
    let first = ws.next().await.unwrap().unwrap();
    let Message::Binary(b) = first else {
        panic!("expected err frame, got {first:?}")
    };
    assert_eq!(b[0], server::sync::TAG_ERR);
    assert_eq!(b[1], server::sync::ERR_VERSION_MISMATCH);
    // Then the connection ends (Close then EOF); nothing but the err ever
    // arrives — no update frame can precede the rejection.
    loop {
        match ws.next().await {
            None => break,
            Some(Ok(Message::Close(_))) => continue,
            Some(Ok(other)) => panic!("mismatched peer got extra data: {other:?}"),
            Some(Err(_)) => break,
        }
    }
}

#[tokio::test]
async fn serve_abort_at_flag_broadcasts_code_three_over_the_process() {
    // Round-7 F7: the --abort-at plumbing (main → serve → provider) was only
    // covered at provider and AppState level — an argv rename would have
    // passed CI. This test spawns the real binary with the real flag.
    let dir = TempDir::new().unwrap();
    let (addr, _server) = spawn_server_with(&dir, &["--abort-at", "3"]).await;
    let doc = LoroDoc::new();
    let mut peer = join_peer(addr, loro::LORO_VERSION, &doc).await;

    let (status, body) = http(addr, "POST", "/turn", r#"{"text":"kill me"}"#).await;
    assert_eq!(status, 202, "accepted, got {status} {body}");
    let prompt_id = serde_json::from_str::<serde_json::Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // The code-3 survivor frame naming the dead turn reaches a real peer.
    let mut err: Option<(u8, String)> = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while err.is_none() && tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_secs(5), peer.next()).await {
            Ok(Some(Ok(Message::Binary(b)))) if b[0] == server::sync::TAG_ERR => {
                err = Some((b[1], String::from_utf8_lossy(&b[2..]).to_string()));
            }
            Ok(Some(Ok(Message::Binary(_)))) => {} // ephemeral en route
            _ => break,                            // socket death or timeout
        }
    }
    assert_eq!(
        err,
        Some((server::sync::ERR_TURN_FAILURE, prompt_id.clone())),
        "the process-level abort must broadcast code 3 with the prompt id"
    );

    // Nothing committed: the history holds only the prompt.
    let (status, body) = http(addr, "GET", "/blocks", "").await;
    assert_eq!(status, 200);
    let history: Vec<serde_json::Value> = serde_json::from_str(&body).unwrap();
    assert_eq!(history.len(), 1, "aborted turn commits no response: {body}");
    assert_eq!(history[0]["id"], serde_json::json!(prompt_id));
}
