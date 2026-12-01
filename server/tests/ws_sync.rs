//! WebSocket relay protocol tests (walking-skeleton group 4): the D6
//! handshake gate, version-vector catch-up, and live fan-out with
//! disposable replicas — driven by real WS clients against a real Axum
//! server on an ephemeral port.

use futures_util::{SinkExt, StreamExt};
use server::doc::DocService;
use server::settings::{
    DEFAULT_LISTEN, DatabaseSettings, LlmSettings, LogSettings, ServerSettings, Settings,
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
            },
            |doc, _id: &server::store::BlockId| {
                doc.get_movable_list("order").push("a")?;
                Ok(())
            },
        )
        .await
        .unwrap();
    service.end_turn(&turn_key);

    // On the wire the committed update must arrive BEFORE the clear.
    let mut saw_update = false;
    for _ in 0..8 {
        let (tag, bytes) = next_frame(&mut ws).await.expect("closing frames");
        match tag {
            TAG_UPDATE => {
                replica.import(&bytes).unwrap();
                saw_update = true;
            }
            TAG_EPHEMERAL => {
                assert!(saw_update, "clear must not overtake the commit");
                client.apply(&bytes).unwrap();
                break;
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
