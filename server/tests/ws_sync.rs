//! WebSocket relay protocol tests (walking-skeleton group 4): the D6
//! handshake gate, version-vector catch-up, and live fan-out with
//! disposable replicas — driven by real WS clients against a real Axum
//! server on an ephemeral port.

use futures_util::{SinkExt, StreamExt};
use server::doc::DocService;
use server::settings::{
    DEFAULT_LISTEN, DatabaseSettings, LlmSettings, LogSettings, ProjectsSettings, ServerSettings,
    Settings,
};
use server::store::{BlockDraft, BlockKind, BlockStore};
use server::sync::{
    ERR_PROTOCOL, ERR_VERSION_MISMATCH, TAG_EPHEMERAL, TAG_ERR, TAG_HELLO, TAG_UPDATE, frame,
    hello_payload,
};
use std::net::SocketAddr;
use std::sync::Arc;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_tungstenite::MaybeTlsStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;

fn db_settings(path: &std::path::Path) -> Settings {
    Settings {
        llm: LlmSettings {
            url: "https://x.test".into(),
            model_id: "m".into(),
            key: None,
        },
        log: LogSettings::default(),
        database: DatabaseSettings {
            url: format!("sqlite://{}", path.display()),
        },
        server: ServerSettings {
            listen: DEFAULT_LISTEN.into(),
        },
        projects: ProjectsSettings { roots: vec![] },
    }
}

async fn open_store(dir: &TempDir) -> Arc<BlockStore> {
    Arc::new(
        BlockStore::open(&db_settings(&dir.path().join("test.db")))
            .await
            .unwrap(),
    )
}

async fn spawn_server(store: Arc<BlockStore>) -> (SocketAddr, Arc<DocService>, JoinHandle<()>) {
    let service = Arc::new(DocService::open(store.clone()).await.unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = Arc::new(server::app::AppState::new(
        service.clone(),
        store,
        Arc::new(server::provider::ScriptedProvider::new(
            "unused in relay tests",
        )),
    ));
    let app = server::sync::router(state);
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (addr, service, handle)
}

/// Raw upgrade handshake with an explicit extra header (origin gate tests).
async fn raw_upgrade(addr: SocketAddr, extra: &str) -> Vec<u8> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut sock = tokio::net::TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "GET /ws HTTP/1.1\r\nHost: {addr}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n{extra}\r\n"
    );
    sock.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    // Read until head terminator (up to a bounded window).
    let mut buf = [0u8; 1024];
    loop {
        let n = tokio::time::timeout(std::time::Duration::from_secs(3), sock.read(&mut buf))
            .await
            .expect("server responsive")
            .unwrap();
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
        if raw.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    raw
}

#[tokio::test]
async fn cross_origin_upgrade_is_forbidden() {
    // Zero-auth is LAN-scoped, not web-origin-scoped: a page on another
    // origin must not be able to open /ws from the user's browser.
    let dir = TempDir::new().unwrap();
    let (addr, _service, server) = spawn_server(open_store(&dir).await).await;
    let evil = "Origin: http://evil.example\r\n";
    let raw = raw_upgrade(addr, evil).await;
    let head = String::from_utf8_lossy(&raw).to_lowercase();
    assert!(head.starts_with("http/1.1 403"), "got: {head}");
    // Same-origin (origin names the Host) still upgrades.
    let ok = format!("Origin: http://{addr}\r\n");
    let raw = raw_upgrade(addr, &ok).await;
    assert!(
        String::from_utf8_lossy(&raw).starts_with("HTTP/1.1 101"),
        "same-origin upgrade broke: {:?}",
        &raw[..raw.len().min(64)]
    );
    // Absent Origin (non-browser client) is the contract above: allowed.
    let raw = raw_upgrade(addr, "").await;
    assert!(
        String::from_utf8_lossy(&raw).starts_with("HTTP/1.1 101"),
        "originless upgrade broke"
    );
    server.abort();
}

async fn connect(addr: SocketAddr) -> WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>> {
    let (ws, _) = connect_async(format!("ws://{addr}/ws")).await.unwrap();
    ws
}

/// A peer's hello: version as given, vv from its current (possibly empty)
/// replica doc — the exact bytes a browser client will put on the wire.
async fn send_hello(
    ws: &mut WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>,
    version: &str,
    replica: &loro::LoroDoc,
) {
    let vv = replica
        .frontiers_to_vv(&replica.state_frontiers())
        .unwrap_or_default()
        .encode();
    ws.send(Message::Binary(
        frame(TAG_HELLO, &hello_payload(version, &vv)).into(),
    ))
    .await
    .unwrap();
}

async fn next_frame(
    ws: &mut WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>,
) -> Option<(u8, Vec<u8>)> {
    loop {
        return match ws.next().await {
            Some(Ok(Message::Binary(bytes))) => {
                let (tag, rest) = bytes.split_first().expect("framed message");
                Some((*tag, rest.to_vec()))
            }
            Some(Ok(Message::Close(_))) | Some(Err(_)) | None => None,
            Some(Ok(_)) => continue, // ping/pong etc.: not a data frame
        };
    }
}

fn prompt(text: &str) -> BlockDraft {
    BlockDraft {
        parent_id: None,
        kind: BlockKind::Prompt,
        payload: format!("{{\"text\": {:?}}}", text),
        provenance: None,
    }
}

fn place(doc: &loro::LoroDoc, id: &str) -> Result<(), loro::LoroError> {
    doc.get_movable_list("order").push(id)?;
    Ok(())
}

async fn commit(service: &DocService, text: &str) {
    service
        .commit_with(prompt(text), |doc, _| place(doc, text))
        .await
        .unwrap();
}

#[tokio::test]
async fn accepted_hello_gets_catchup_then_live_updates() {
    let dir = TempDir::new().unwrap();
    let (addr, service, server) = spawn_server(open_store(&dir).await).await;
    let mut ws = connect(addr).await;
    let replica = loro::LoroDoc::new();
    send_hello(&mut ws, loro::LORO_VERSION, &replica).await;

    // Empty server: the catch-up frame still arrives (a valid empty export).
    let (tag, bytes) = next_frame(&mut ws).await.expect("catch-up frame");
    assert_eq!(tag, TAG_UPDATE);
    replica.import(&bytes).unwrap();
    assert_eq!(replica.get_deep_value(), service.doc().get_deep_value());

    // Live fan-out: a commit reaches the peer and converges the replica.
    commit(&service, "live").await;
    let (tag, bytes) = next_frame(&mut ws).await.expect("live frame");
    assert_eq!(tag, TAG_UPDATE);
    replica.import(&bytes).unwrap();
    assert_eq!(replica.get_deep_value(), service.doc().get_deep_value());

    drop(ws);
    server.abort();
}

#[tokio::test]
async fn mismatched_version_is_refused_with_code_one_and_no_data() {
    let dir = TempDir::new().unwrap();
    let (addr, service, server) = spawn_server(open_store(&dir).await).await;
    commit(&service, "secret").await; // doc data that must NOT leak
    let mut ws = connect(addr).await;
    let replica = loro::LoroDoc::new();
    send_hello(&mut ws, "1.18.0", &replica).await;

    let (tag, payload) = next_frame(&mut ws).await.expect("err frame");
    assert_eq!(tag, TAG_ERR);
    assert_eq!(payload[0], ERR_VERSION_MISMATCH);
    // Nothing else arrives; then the socket dies.
    assert!(next_frame(&mut ws).await.is_none(), "connection must close");
    server.abort();
}

#[tokio::test]
async fn versionless_hello_is_refused_before_any_data() {
    let dir = TempDir::new().unwrap();
    let (addr, service, server) = spawn_server(open_store(&dir).await).await;
    commit(&service, "secret").await;
    let mut ws = connect(addr).await;
    let replica = loro::LoroDoc::new();
    send_hello(&mut ws, "", &replica).await;

    let (tag, payload) = next_frame(&mut ws).await.expect("err frame");
    assert_eq!(tag, TAG_ERR);
    assert_eq!(
        payload[0], ERR_VERSION_MISMATCH,
        "empty version = gate fail"
    );
    assert!(next_frame(&mut ws).await.is_none());
    server.abort();
}

#[tokio::test]
async fn missing_hello_severed_with_protocol_code() {
    let dir = TempDir::new().unwrap();
    let (addr, _service, server) = spawn_server(open_store(&dir).await).await;
    let mut ws = connect(addr).await;
    // Update frame instead of hello: the "late hello" shape (data first).
    ws.send(Message::Binary(frame(TAG_UPDATE, &[0x00]).into()))
        .await
        .unwrap();
    let (tag, payload) = next_frame(&mut ws).await.expect("err frame");
    assert_eq!(tag, TAG_ERR);
    assert_eq!(payload[0], ERR_PROTOCOL);
    assert!(next_frame(&mut ws).await.is_none());
    server.abort();
}

#[tokio::test]
async fn peer_sent_update_severs_only_that_peer() {
    let dir = TempDir::new().unwrap();
    let (addr, service, server) = spawn_server(open_store(&dir).await).await;
    let mut good = connect(addr).await;
    let replica = loro::LoroDoc::new();
    send_hello(&mut good, loro::LORO_VERSION, &replica).await;
    next_frame(&mut good).await.expect("catch-up");

    let mut bad = connect(addr).await;
    let empty = loro::LoroDoc::new();
    send_hello(&mut bad, loro::LORO_VERSION, &empty).await;
    next_frame(&mut bad).await.expect("catch-up");

    // The bad replica tries to WRITE into the doc: an update frame upstream.
    let rogue = loro::LoroDoc::new();
    rogue.get_map("m").insert("evil", 1).unwrap();
    rogue.commit();
    let rogue_update = rogue
        .export(loro::ExportMode::all_updates())
        .unwrap()
        .to_vec();
    bad.send(Message::Binary(frame(TAG_UPDATE, &rogue_update).into()))
        .await
        .unwrap();

    let (tag, payload) = next_frame(&mut bad).await.expect("err frame");
    assert_eq!(tag, TAG_ERR);
    assert_eq!(payload[0], ERR_PROTOCOL);
    assert!(
        next_frame(&mut bad).await.is_none(),
        "bad peer disconnected"
    );

    // The good peer is untouched and still receives live commits.
    commit(&service, "still-here").await;
    let (tag, bytes) = next_frame(&mut good).await.expect("live frame");
    assert_eq!(tag, TAG_UPDATE);
    replica.import(&bytes).unwrap();
    assert_eq!(replica.get_deep_value(), service.doc().get_deep_value());
    server.abort();
}

/// A turn in flight; a peer that connects now must recover the partial text
/// from the ephemeral snapshot and keep growing (spec: mid-stream joiners).
#[tokio::test]
async fn mid_stream_join_recovers_partial_then_growth() {
    let dir = TempDir::new().unwrap();
    let (addr, service, server) = spawn_server(open_store(&dir).await).await;
    let prompt = service
        .commit_with(prompt("q"), |doc, _id: &server::store::BlockId| {
            doc.get_movable_list("order").push("q")?;
            Ok(())
        })
        .await
        .unwrap();
    let turn_key = prompt.id.to_string();
    let wire_key = format!("turn:{turn_key}"); // the server's ephemeral key

    service.batch_turn_text(&turn_key, "Hello, ");
    service.flush_ephemeral();

    // Joining mid-stream: ephemeral snapshot first, then doc catch-up.
    let mut ws = connect(addr).await;
    let replica = loro::LoroDoc::new();
    let client = loro::awareness::EphemeralStore::new(60_000);
    send_hello(&mut ws, loro::LORO_VERSION, &replica).await;

    let (tag, bytes) = next_frame(&mut ws).await.expect("join frames");
    assert_eq!(tag, TAG_EPHEMERAL, "in-flight text arrives before catch-up");
    client.apply(&bytes).unwrap();
    let got = client.get(&wire_key).and_then(|v| match v {
        loro::LoroValue::String(s) => Some(s.to_string()),
        _ => None,
    });
    assert_eq!(got.as_deref(), Some("Hello, "));
    let (tag, bytes) = next_frame(&mut ws).await.expect("catch-up");
    assert_eq!(tag, TAG_UPDATE);
    replica.import(&bytes).unwrap();

    // The turn keeps streaming: growth reaches the mid-stream joiner.
    service.batch_turn_text(&turn_key, "Hello, world");
    service.flush_ephemeral();
    let (tag, bytes) = next_frame(&mut ws).await.expect("growth frame");
    assert_eq!(tag, TAG_EPHEMERAL);
    client.apply(&bytes).unwrap();
    let got = client.get(&wire_key).and_then(|v| match v {
        loro::LoroValue::String(s) => Some(s.to_string()),
        _ => None,
    });
    assert_eq!(got.as_deref(), Some("Hello, world"));

    // Stream end: commit the response, then clear the turn key (D3 order).
    service
        .commit_with(
            BlockDraft {
                parent_id: Some(prompt.id),
                kind: BlockKind::Response,
                payload: r#"{"text": "Hello, world"}"#.into(),
                provenance: None,
            },
            |doc, _id: &server::store::BlockId| {
                doc.get_movable_list("order").push("a")?;
                Ok(())
            },
        )
        .await
        .unwrap();
    service.end_turn(&turn_key);

    // On the wire the committed update must arrive BEFORE the real clear.
    // The first ephemeral frame after the commit can be a tombstone the
    // peer-side LWW drops (same-millisecond tie with the last SET — see
    // DocService::end_turn), cleared only by the service's retry ms later,
    // so keep reading until the key is genuinely gone.
    let mut saw_update = false;
    for _ in 0..16 {
        // Deadlined so a retry clear that never arrives FAILS the test in
        // seconds instead of parking it on an open, silent socket forever.
        let (tag, bytes) =
            tokio::time::timeout(std::time::Duration::from_secs(5), next_frame(&mut ws))
                .await
                .expect("closing frame within 5 s (the retry clear never arrived)")
                .expect("closing frames");
        match tag {
            TAG_UPDATE => {
                replica.import(&bytes).unwrap();
                saw_update = true;
            }
            TAG_EPHEMERAL => {
                client.apply(&bytes).unwrap();
                if client.get(&wire_key).is_none() {
                    assert!(saw_update, "clear must not overtake the commit");
                    break;
                }
            }
            other => panic!("unexpected tag {other:#04x}"),
        }
    }
    assert_eq!(
        client.get(&wire_key),
        None,
        "peers stop seeing the finished turn"
    );
    assert_eq!(replica.get_deep_value(), service.doc().get_deep_value());
    server.abort();
}

#[tokio::test]
async fn turn_cleared_in_its_last_flush_millisecond_still_reaches_peers() {
    // Root cause of an intermittent CI failure: awareness LWW ignores a
    // tombstone whose timestamp is <= the stored entry's, and
    // _set_local_state stamps raw wall-clock ms — a SET and the turn's
    // DELETE sharing one millisecond leave live peers dropping the clear
    // until the TTL backstop. This drives the tightest flush -> end_turn
    // sequence repeatedly (the tie window is hit often) and requires every
    // turn's key to actually vanish from a live peer within ms. Without
    // the retry-clear in DocService::end_turn the tie iteration starves:
    // the bounded frame budget below ends with the Some(...) assert.
    let dir = TempDir::new().unwrap();
    let (addr, service, server) = spawn_server(open_store(&dir).await).await;
    let mut ws = connect(addr).await;
    let replica = loro::LoroDoc::new();
    send_hello(&mut ws, loro::LORO_VERSION, &replica).await;
    let (tag, _) = next_frame(&mut ws).await.expect("catch-up");
    assert_eq!(tag, TAG_UPDATE);
    let client = loro::awareness::EphemeralStore::new(60_000);

    for i in 0..40u32 {
        let pid = format!("same-ms-{i}");
        let key = format!("turn:{pid}");
        service.batch_turn_text(&pid, "x");
        service.flush_ephemeral();
        service.end_turn(&pid);
        let mut saw_set = false;
        for _ in 0..25 {
            let (tag, bytes) =
                tokio::time::timeout(std::time::Duration::from_millis(400), next_frame(&mut ws))
                    .await
                    .expect("frame within 400 ms")
                    .expect("socket open");
            if tag == TAG_EPHEMERAL {
                client.apply(&bytes).unwrap();
            } else {
                replica.import(&bytes).unwrap();
            }
            saw_set |= client.get(&key).is_some();
            if saw_set && client.get(&key).is_none() {
                break;
            }
        }
        assert!(saw_set, "set frame for iter {i} reached the peer");
        assert_eq!(
            client.get(&key),
            None,
            "same-millisecond turn clear must reach the peer: iter {i}"
        );
    }
    server.abort();
}

#[tokio::test]
async fn recovery_required_server_severs_joining_peers() {
    // A failed rewind makes the live doc untrusted (doc.rs
    // recovery_required, CodeRabbit Major): join must refuse with a code-2
    // err rather than export placements no block row backs.
    let dir = TempDir::new().unwrap();
    let (addr, service, server) = spawn_server(open_store(&dir).await).await;
    service.set_recovery_required();
    let mut ws = connect(addr).await;
    send_hello(&mut ws, loro::LORO_VERSION, &loro::LoroDoc::new()).await;
    let (tag, bytes) = next_frame(&mut ws)
        .await
        .expect("err frame before any catch-up");
    assert_eq!(tag, TAG_ERR);
    assert_eq!(bytes[0], ERR_PROTOCOL);
    assert!(
        next_frame(&mut ws).await.is_none(),
        "socket must close after the recovery sever"
    );
    server.abort();
}

#[tokio::test]
async fn gap_reconnect_covers_exactly_the_missing_range() {
    let dir = TempDir::new().unwrap();
    let (addr, service, server) = spawn_server(open_store(&dir).await).await;
    let replica = loro::LoroDoc::new();

    // Session one: catch up empty, receive one commit, then go away.
    let mut ws = connect(addr).await;
    send_hello(&mut ws, loro::LORO_VERSION, &replica).await;
    replica
        .import(&next_frame(&mut ws).await.unwrap().1)
        .unwrap();
    commit(&service, "first").await;
    replica
        .import(&next_frame(&mut ws).await.unwrap().1)
        .unwrap();
    drop(ws); // disconnect

    // Offline growth the peer never saw.
    commit(&service, "missed-one").await;
    commit(&service, "missed-two").await;

    // Reconnect declaring current state: catch-up must cover the gap.
    let mut ws = connect(addr).await;
    send_hello(&mut ws, loro::LORO_VERSION, &replica).await;
    let (tag, gap) = next_frame(&mut ws).await.expect("gap frame");
    assert_eq!(tag, TAG_UPDATE);
    replica.import(&gap).unwrap();
    assert_eq!(
        replica.get_deep_value(),
        service.doc().get_deep_value(),
        "reconnected replica must converge, gap fully covered"
    );
    assert_eq!(
        replica.state_frontiers().encode(),
        service.doc().state_frontiers().encode(),
        "frontiers equal: nothing missing, nothing more needed"
    );
    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_joins_never_miss_a_commit() {
    // Design D1 race regression: the live subscription must register
    // BEFORE the catch-up export is composed. Join peers while commits
    // fan out; every peer must converge on the FULL final state — a
    // peer stuck short means a commit fell into an export/subscribe gap.
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    let (addr, service, server) = spawn_server(store.clone()).await;

    let commits = {
        let service = service.clone();
        tokio::spawn(async move {
            for i in 0..30u32 {
                commit(&service, &format!("racer-{i:02}")).await;
                tokio::time::sleep(std::time::Duration::from_millis(15)).await;
            }
        })
    };

    let mut joiners = Vec::new();
    for j in 0..12 {
        joiners.push(tokio::spawn(async move {
            // Stagger inside the commit window so joins land at every
            // phase relative to fan-outs.
            tokio::time::sleep(std::time::Duration::from_millis(30 + 20 * j)).await;
            let mut ws = connect(addr).await;
            let replica = loro::LoroDoc::new();
            send_hello(&mut ws, loro::LORO_VERSION, &replica).await;
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                let count = (0..)
                    .map_while(|i| replica.get_movable_list("order").get(i))
                    .count();
                if count >= 30 {
                    return true;
                }
                if tokio::time::Instant::now() > deadline {
                    return false;
                }
                match tokio::time::timeout(
                    std::time::Duration::from_millis(200),
                    next_frame(&mut ws),
                )
                .await
                {
                    Ok(Some((TAG_UPDATE, bytes))) => {
                        replica.import(&bytes).unwrap();
                    }
                    Ok(Some((_tag, _))) => {}
                    // Stream ended: every further poll returns None at
                    // once, so spinning to the deadline just burns a
                    // worker — this joiner failed.
                    Ok(None) => return false,
                    // A recv timeout inside the deadline: keep waiting.
                    Err(_) => {}
                }
            }
        }));
    }

    commits.await.unwrap();
    // Drain window: give every joiner room to reach 30.
    for (i, j) in joiners.into_iter().enumerate() {
        assert!(j.await.unwrap(), "joiner {i} missed a commit forever");
    }
    server.abort();
}

#[tokio::test]
async fn begin_shutdown_cuts_open_ws_peers() {
    // Round-7 F1: hyper's graceful_shutdown is a no-op once a connection is
    // upgraded, so the drain-end watch is the only thing that stops `serve`
    // with a browser tab open. This peer IS the tab: after begin_shutdown
    // its stream must end without the peer closing anything itself.
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    let service = Arc::new(DocService::open(store.clone()).await.unwrap());
    let state = Arc::new(server::app::AppState::new(
        service,
        store,
        Arc::new(server::provider::ScriptedProvider::new("unused")),
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = server::sync::router(state.clone());
    // Mirror production stop wiring (serve.rs) minus the signal and the
    // wall-clock window: the same watch drives the graceful stop, so this
    // pins the WHOLE chain — cut fired → serve returns.
    let stopping = state.clone();
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async move { stopping.wait_shutdown().await })
            .await
            .unwrap();
    });

    let mut ws = connect(addr).await;
    let replica = loro::LoroDoc::new();
    send_hello(&mut ws, loro::LORO_VERSION, &replica).await;
    let (tag, _) = next_frame(&mut ws).await.expect("catch-up frame");
    assert_eq!(tag, TAG_UPDATE);

    // The drain window elapsed. The cut must reach this open peer; the
    // timeout keeps a regression a failure instead of a hang.
    state.begin_shutdown();
    let ended = tokio::time::timeout(std::time::Duration::from_secs(5), next_frame(&mut ws)).await;
    assert!(
        matches!(ended, Ok(None)),
        "drain-end cut must sever an open peer (got {ended:?})"
    );
    // The user-visible failure was `serve` never returning — pin THAT, not
    // just the socket close: a cut that leaves any connection task alive
    // must fail here.
    let served = tokio::time::timeout(std::time::Duration::from_secs(5), server).await;
    assert!(
        matches!(served, Ok(Ok(()))),
        "serve must RETURN (not panic) once the cut severs the peer, got {served:?}"
    );
}

/// Raw HTTP helper (mirrors signature_e2e's): close-term, no library, so
/// the client-side header the Content-Type gate demands is explicit.
async fn http_req(addr: SocketAddr, method: &str, path: &str, body: &str) -> (u16, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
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

/// Poll an async predicate to truth (10 ms cadence) within a bound.
async fn wait_until<F, Fut>(what: &str, f: F)
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..1500 {
        if f().await {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("condition not reached within 15 s: {what}");
}

#[tokio::test]
async fn failed_turn_fired_during_a_gap_is_replayed_on_join() {
    // Round-10 F1: the code-3 broadcast reaches only then-live peers, and
    // the join ephemeral snapshot carries live keys, not tombstones — a
    // tab reconnecting after a gap must learn the failure from the bounded
    // join replay, or it renders the dead turn as streaming forever.
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    let service = Arc::new(DocService::open(store.clone()).await.unwrap());
    let provider = Arc::new(
        server::provider::ScriptedProvider::new("some demo answer")
            .chunk_size(4)
            .abort_at(1),
    );
    let state = Arc::new(server::app::AppState::new(service.clone(), store, provider));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, state.router()).await.unwrap();
    });

    // The whole turn lives and dies with NO peer connected.
    let (status, body) = http_req(addr, "POST", "/turn", r#"{"text":"die once"}"#).await;
    assert_eq!(status, 202, "turn accepted: {status} {body}");
    let marker = "\"id\":\"";
    let prompt_id = body[body.find(marker).expect("id field") + marker.len()..]
        .split('"')
        .next()
        .unwrap()
        .to_string();
    let svc = service.clone();
    let pid = prompt_id.clone();
    wait_until("failure recorded for replay", move || {
        let svc = svc.clone();
        let pid = pid.clone();
        async move { svc.replayable_failures().iter().any(|p| p == &pid) }
    })
    .await;

    // The gapped tab reconnects: catch-up update first, then the replayed
    // code-3 naming the dead turn. (No ephemeral frame can precede: the
    // server cleared the key before the failure.)
    let mut ws = connect(addr).await;
    let replica = loro::LoroDoc::new();
    send_hello(&mut ws, loro::LORO_VERSION, &replica).await;
    let (tag, catch_up) = next_frame(&mut ws).await.expect("catch-up frame");
    assert_eq!(tag, TAG_UPDATE);
    // The placement must be IN the catch-up payload: the separate HTTP
    // row proves the store has it, not that a joining replica ever learns
    // it. Import, then check the doc — the failure replay that follows
    // lands on a replica that actually has the turn.
    replica.import(&catch_up).unwrap();
    let placed = (0..)
        .map_while(|i| replica.get_movable_list("order").get(i))
        .filter_map(|v| v.into_value().ok())
        .any(|val| match val {
            loro::LoroValue::String(s) => *s == prompt_id,
            _ => false,
        });
    assert!(
        placed,
        "catch-up export must carry the failed turn's placement"
    );
    let frame = tokio::time::timeout(std::time::Duration::from_secs(5), next_frame(&mut ws))
        .await
        .expect("replayed failure frame arrives unprompted");
    match frame {
        Some((TAG_ERR, body)) => {
            assert_eq!(body[0], server::sync::ERR_TURN_FAILURE);
            assert_eq!(
                String::from_utf8_lossy(&body[1..]),
                prompt_id,
                "replay names the failed prompt"
            );
        }
        other => panic!("expected replayed code 3, got {other:?}"),
    }

    // The aborted turn committed nothing but the prompt; the doc order the
    // catch-up carried includes it (the tab repaints prompt + failed card,
    // and its stale live card is dropped by the client's eph.delete).
    let (status, body) = http_req(addr, "GET", "/blocks", "").await;
    assert_eq!(status, 200);
    assert!(body.contains(&prompt_id), "prompt row present: {body}");
    assert!(
        !body.contains("\"response\""),
        "aborted turn left no response row: {body}"
    );
    server.abort();
}

#[tokio::test]
async fn recorded_failures_do_not_survive_restart() {
    // D6: the replay window is "bounded, not durable" — the ring lives in
    // DocService memory, so a restarted server must replay nothing about a
    // turn that died before the restart (the web/README restart boundary is
    // contract, not accident).
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    let service = Arc::new(DocService::open(store.clone()).await.unwrap());
    let provider = Arc::new(
        server::provider::ScriptedProvider::new("some demo answer")
            .chunk_size(4)
            .abort_at(1),
    );
    let state = Arc::new(server::app::AppState::new(
        service.clone(),
        store.clone(),
        provider,
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, state.router()).await.unwrap();
    });

    // A turn dies with no peer attached, pre-restart.
    let (status, body) = http_req(addr, "POST", "/turn", r#"{"text":"die once"}"#).await;
    assert_eq!(status, 202, "turn accepted: {status} {body}");
    let marker = "\"id\":\"";
    let prompt_id = body[body.find(marker).expect("id field") + marker.len()..]
        .split('"')
        .next()
        .unwrap()
        .to_string();
    let svc = service.clone();
    let pid = prompt_id.clone();
    wait_until("failure recorded pre-restart", move || {
        let svc = svc.clone();
        let pid = pid.clone();
        async move { svc.replayable_failures().iter().any(|p| p == &pid) }
    })
    .await;
    server.abort();

    // Restart: same database, fresh DocService — the ring is structurally
    // empty, which is the whole durable-boundary guarantee.
    let service2 = Arc::new(DocService::open(store.clone()).await.unwrap());
    assert!(
        service2.replayable_failures().is_empty(),
        "replay window must not outlive the process: {:?}",
        service2.replayable_failures()
    );

    // And it must be true on the wire too: a peer joining the restarted
    // surface gets its catch-up update and then silence — the dead turn is
    // no longer learnable at all.
    let provider2 = Arc::new(server::provider::ScriptedProvider::new("unused"));
    let state2 = Arc::new(server::app::AppState::new(service2, store, provider2));
    let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr2 = listener2.local_addr().unwrap();
    let server2 = tokio::spawn(async move {
        axum::serve(listener2, state2.router()).await.unwrap();
    });
    let mut ws = connect(addr2).await;
    let replica = loro::LoroDoc::new();
    send_hello(&mut ws, loro::LORO_VERSION, &replica).await;
    let (tag, _) = next_frame(&mut ws).await.expect("catch-up frame");
    assert_eq!(tag, TAG_UPDATE);
    match tokio::time::timeout(std::time::Duration::from_millis(300), next_frame(&mut ws)).await {
        Err(_elapsed) => {}
        Ok(Some((tag, body))) => {
            panic!(
                "unexpected frame after restart catch-up: tag {tag}, {prompt_id} unknown: {body:?}"
            )
        }
        Ok(None) => panic!("socket closed after restart catch-up"),
    }
    server2.abort();
}

#[tokio::test]
async fn joiner_arriving_after_the_cut_is_dropped_before_hello() {
    // The run_peer entry-check arm (subscribe-after-send race: this peer's
    // watch receiver would subscribe AFTER begin_shutdown and could never
    // observe a change). Plain serve, no graceful wiring: the entry-check
    // alone must drop this joiner at once, before any hello exchange.
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    let service = Arc::new(DocService::open(store.clone()).await.unwrap());
    let state = Arc::new(server::app::AppState::new(
        service,
        store,
        Arc::new(server::provider::ScriptedProvider::new("unused")),
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = server::sync::router(state.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    state.begin_shutdown();

    let mut ws = connect(addr).await;
    // No hello is ever sent: the server must end the connection on its own.
    let ended = tokio::time::timeout(std::time::Duration::from_secs(5), ws.next()).await;
    assert!(
        matches!(
            ended,
            Ok(Some(Ok(Message::Close(_)))) | Ok(Some(Err(_))) | Ok(None)
        ),
        "post-cut joiner must be dropped before hello (got {ended:?})"
    );
    server.abort();
}

#[tokio::test]
async fn hello_with_trailing_bytes_is_refused_before_any_catchup() {
    // Framing is exact both ways (CodeRabbit minor): a well-formed hello
    // followed by junk is a framing violation, not a parseable prefix —
    // honouring the prefix would export catch-up against a state vector
    // the server never actually saw in full.
    let dir = TempDir::new().unwrap();
    let (addr, _service, server) = spawn_server(open_store(&dir).await).await;
    let mut ws = connect(addr).await;
    let replica = loro::LoroDoc::new();
    let vv = replica
        .frontiers_to_vv(&replica.state_frontiers())
        .unwrap_or_default()
        .encode();
    let mut payload = hello_payload(loro::LORO_VERSION, &vv);
    payload.push(0xAA);
    ws.send(Message::Binary(frame(TAG_HELLO, &payload).into()))
        .await
        .unwrap();
    let (tag, bytes) = next_frame(&mut ws)
        .await
        .expect("err frame for the oversized hello");
    assert_eq!(tag, TAG_ERR);
    assert_eq!(bytes[0], ERR_PROTOCOL);
    assert!(
        next_frame(&mut ws).await.is_none(),
        "socket must close after the framing sever"
    );
    server.abort();
}
