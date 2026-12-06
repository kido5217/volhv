//! The skeleton's signature integration test (walking-skeleton task 8.2)
//! and the mismatched-peer test (8.3): a real server on a real socket,
//! two real WS peers, HTTP on the same origin, real restart from SQLite.
//! llm-turn 5.4: the binary boots the HTTP provider, so every written
//! config carries an `[llm]` url and key, and the turn-driving tests point
//! `[llm] url` at the shared loopback fake — the process never dials a
//! real endpoint, and the streamed text is the test's own.

mod common;

use common::{End, Plan};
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
/// Post-5.4 the written `[llm]` section is a parameter: the serve runtime
/// is the HTTP provider, a keyless boot refuses every turn (D5), and the
/// turn-driving tests hand the child the loopback fake's url.
async fn spawn_server_with(
    dir: &TempDir,
    llm_url: &str,
    llm_key: &str,
) -> (SocketAddr, tokio::process::Child) {
    let db = dir.path().join("sig.db");
    let config = dir.path().join("volhv.toml");
    // A free port is a CLAIM, not a reservation: between probe-release
    // and the child's bind, any other process's ephemeral bind can steal
    // it — then the child dies on AddressInUse while the port still
    // accepts connections from its new owner. So: re-draw a port each
    // attempt, and readiness = the CHILD IS STILL ALIVE *and* the port
    // answers a real WS handshake (a bind collision kills the child
    // within its boot, so alive-and-handshaking means a NON-VOLHV
    // stranger cannot be the answerer; a concurrent volhv could pass,
    // but the text-asserting tests dial their own fake and would fail
    // loudly against a stranger's empty state).
    for attempt in 0..5 {
        let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = probe.local_addr().unwrap();
        drop(probe);
        // llm_key values are test constants written verbatim: a key with
        // `"` or `\` would corrupt the TOML; none ever supplied by callers.
        std::fs::write(
            &config,
            format!(
                "[llm]\nurl = \"{llm_url}\"\nmodel_id = \"m\"\nkey = \"{llm_key}\"\n\n[database]\nurl = \"sqlite://{}\"\n\n[server]\nlisten = \"{}\"\n",
                db.display(),
                addr,
            ),
        )
        .unwrap();
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_volhv"))
            .args(["--config", config.to_str().unwrap(), "serve"])
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut died = None;
        for _ in 0..100 {
            if let Some(status) = child.try_wait().unwrap() {
                died = Some(status);
                break;
            }
            match ws_ready(addr).await {
                Ready::Yes => return (addr, child),
                Ready::No(r) => {
                    if attempt == 4 {
                        eprintln!("[helper] probe {addr} -> {r:?}");
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        // Port stolen (child died on bind) or never answered: reap and
        // re-draw. Only a persistent failure reaches the panic.
        let _ = child.kill().await;
        let why = match died {
            Some(s) => format!("child exited {s} (port {addr} likely stolen)"),
            None => format!("no accept from {addr}"),
        };
        if attempt == 4 {
            panic!("server never took its port {addr}: {why}");
        }
    }
    unreachable!()
}

/// What a readiness probe saw, for the failure witness.
#[derive(Debug)]
enum Ready {
    Yes,
    No(ProbeOutcome),
}

#[derive(Debug)]
enum ProbeOutcome {
    Update,
    // Detail rides the Debug output only when a probe actually fails;
    // variants carry no payload because the green path never reads one.
    Connect,
    Send,
    NoFrame,
    Frame,
    Timeout,
}

/// Protocol-checked readiness: a full hello handshake answered with an
/// update frame. A port's previous owner answering TCP is not readiness;
/// only our sync protocol completing is (any volhv answers it — see the
/// helper's comment for the stranger analysis). The probe peer is then
/// dropped — the server tears the join down on socket close.
async fn ws_ready(addr: SocketAddr) -> Ready {
    let probe = async {
        let (mut ws, _) = match connect_async(format!("ws://{addr}/ws")).await {
            Ok(v) => v,
            Err(_) => return ProbeOutcome::Connect,
        };
        // A REAL replica's hello: an empty LoroDoc's encoded state vector.
        // The zero-byte encoding is "undecodable state vector" to the
        // server — only the doc-minted bytes (a single 0x00 map-count)
        // parse, exactly as join_peer sends them.
        let doc = loro::LoroDoc::new();
        let vv = doc
            .frontiers_to_vv(&doc.state_frontiers())
            .unwrap_or_default();
        if ws
            .send(Message::Binary(
                hello_frame(loro::LORO_VERSION, &vv.encode()).into(),
            ))
            .await
            .is_err()
        {
            return ProbeOutcome::Send;
        }
        match ws.next().await {
            None => ProbeOutcome::NoFrame,
            Some(Err(_)) => ProbeOutcome::Frame,
            Some(Ok(Message::Binary(b))) if b.first() == Some(&server::sync::TAG_UPDATE) => {
                ProbeOutcome::Update
            }
            Some(Ok(_)) => ProbeOutcome::Frame,
        }
    };
    match tokio::time::timeout(Duration::from_millis(500), probe).await {
        Ok(ProbeOutcome::Update) => Ready::Yes,
        Ok(o) => Ready::No(o),
        Err(_) => Ready::No(ProbeOutcome::Timeout),
    }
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

/// One scripted SSE delta event payload for the loopback fake.
fn delta(text: &str) -> String {
    format!(r#"{{"choices":[{{"delta":{{"content":"{text}"}}}}]}}"#)
}

/// Poll the read surface until the history reaches `len` rows.
async fn wait_history(addr: SocketAddr, len: usize) -> Vec<serde_json::Value> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let (status, body) = http(addr, "GET", "/blocks", "").await;
        assert_eq!(status, 200);
        let history: Vec<serde_json::Value> = serde_json::from_str(&body).unwrap();
        if history.len() >= len {
            return history;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "history never reached {len}: {body}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn signature_full_loop_two_peers_and_restart() {
    // The response text is the TEST's, scripted through the raw loopback
    // fake (5.4): chunked with a 120 ms gap so the 100 ms batch tick
    // catches mid-stream partials, exactly what the scripted demo provider
    // used to guarantee with its human-ish pacing.
    let text = "alpha bravo charlie delta echo";
    let fake = common::spawn(vec![Plan::Sse {
        // Each segment keeps its trailing space: concatenation of the
        // deltas is exactly `text`, so the committed row equals it.
        events: text.split_inclusive(' ').map(delta).collect(),
        end: End::Done,
        gap_ms: 120,
    }]);
    let dir = TempDir::new().unwrap();
    let (addr, mut server) = spawn_server_with(&dir, &fake.url, "sk-e2e").await;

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
    // The response is the fake's scripted text: the binary streamed it
    // through the real HTTP provider, reassembled exactly.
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
    let (addr2, _server2) = spawn_server_with(&dir, &fake.url, "sk-e2e").await;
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
    assert!(
        body.contains("charlie"),
        "restart serves the committed text"
    );
}

/// context-turns task 4.1: the wire-shape witness through the REAL
/// binary. A two-turn conversation is driven over real HTTP against the
/// loopback fake, which now records every request body byte-for-byte.
/// The second turn's body must carry the full conversation: a `messages`
/// array, root-first, role-first bytes, with the committed first answer
/// as the assistant element — assembled server-side, never client-held.
#[tokio::test]
async fn two_turn_conversation_rides_the_wire_root_first() {
    let fake = common::spawn(vec![
        Plan::Sse {
            events: vec![delta("first answer")],
            end: End::Done,
            gap_ms: 0,
        },
        Plan::Sse {
            events: vec![delta("second answer")],
            end: End::Done,
            gap_ms: 0,
        },
    ]);
    let dir = TempDir::new().unwrap();
    let (addr, _server) = spawn_server_with(&dir, &fake.url, "sk-wire").await;

    let (status, body) = http(addr, "POST", "/turn", r#"{"text":"first question"}"#).await;
    assert_eq!(status, 202, "accepted, got {status} {body}");
    let history = wait_history(addr, 2).await;
    assert_eq!(history[1]["payload"]["text"], "first answer");
    let response_id = history[1]["id"].as_str().unwrap().to_string();

    // The response row commits before run_turn returns and frees the busy
    // slot, so the row can be visible while a 409 still stands. Retry only
    // the 409 under a deadline — a refused turn commits nothing, so a retry
    // cannot duplicate a turn (the window `post_accepted` absorbs in
    // `http_api.rs`; its helper is file-private, so this file loops inline).
    let follow_up = format!(r#"{{"text":"second question","parent":"{response_id}"}}"#);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let (status, body) = loop {
        let (status, body) = http(addr, "POST", "/turn", &follow_up).await;
        if status != 409 || std::time::Instant::now() >= deadline {
            break (status, body);
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };
    assert_eq!(status, 202, "accepted, got {status} {body}");
    let history = wait_history(addr, 4).await;
    assert_eq!(history[3]["payload"]["text"], "second answer");

    let bodies = fake.request_bodies();
    assert_eq!(bodies.len(), 2, "one provider request per turn");

    // Turn 1 rode the single-message context; turn 2 the whole path.
    let sent: serde_json::Value = serde_json::from_slice(&bodies[0]).unwrap();
    assert_eq!(
        sent["messages"],
        serde_json::json!([{"role": "user", "content": "first question"}])
    );
    let sent: serde_json::Value = serde_json::from_slice(&bodies[1]).unwrap();
    assert_eq!(
        sent["messages"],
        serde_json::json!([
            { "role": "user", "content": "first question" },
            { "role": "assistant", "content": "first answer" },
            { "role": "user", "content": "second question" },
        ]),
        "root-first chronological array — the answer rode the path, not a client"
    );

    // The BYTE-level witness (D2): struct order is wire order, so each
    // message opens with `"role"`. A json!-built body would alphabetize
    // to `"content"` first — this assertion is what pins the difference
    // through the binary's only provider.
    let wire = String::from_utf8(bodies[1].clone()).unwrap();
    for fragment in [
        r#"{"role":"user","content":"first question"}"#,
        r#"{"role":"assistant","content":"first answer"}"#,
        r#"{"role":"user","content":"second question"}"#,
    ] {
        assert!(
            wire.contains(fragment),
            "wire must carry {fragment} verbatim: {wire}"
        );
    }
    assert!(
        !wire.contains(r#""content":"first question","role""#),
        "content-first (alphabetized) message objects must not appear: {wire}"
    );
}

#[tokio::test]
async fn mismatched_peer_rejected_before_any_update() {
    let dir = TempDir::new().unwrap();
    // No turn is driven here, but the config still carries a complete
    // [llm] shape (url + key) like every other written config now does.
    let (addr, _server) = spawn_server_with(&dir, "https://x.test", "sk-mismatch").await;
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

/// The replacement for the retired `--abort-at` process test (5.4): the
/// real binary boots the real HTTP provider pointed at the loopback fake,
/// which sends one delta then drops the socket without `[DONE]`. That
/// missing completion signal must surface as a code-3 broadcast over the real
/// socket with nothing committed — process-level proof of the failure
/// path through the binary's only provider.
#[tokio::test]
async fn provider_drop_mid_stream_broadcasts_code_three_over_the_process() {
    let fake = common::spawn(vec![Plan::Sse {
        events: vec![delta("dying mid ")],
        end: End::Eof,
        gap_ms: 0,
    }]);
    let dir = TempDir::new().unwrap();
    let (addr, _server) = spawn_server_with(&dir, &fake.url, "sk-drop").await;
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
