//! End-to-end continuity checks (walking-skeleton group 7): a restart
//! loses nothing (blocks AND doc replay), and two concurrent servers can
//! share one database file (WAL multi-reader).

use futures_util::{SinkExt, StreamExt};
use server::app::AppState;
use server::commands::serve;
use server::provider::ScriptedProvider;
use server::settings::{
    DEFAULT_LISTEN, DatabaseSettings, LlmSettings, LogSettings, ProjectsSettings, ServerSettings,
    Settings,
};
use server::store::{BlockKind, BlockStore};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite;

#[tokio::test]
async fn corrupt_update_row_aborts_boot_before_any_bind() {
    // The boot order is the contract (serve module docs: store → replay →
    // bind), and the replay-error path existed without a witness: an update
    // log that cannot replay must abort with NO port bound — a
    // misconfigured or corrupt database never half-listens.
    let dir = TempDir::new().unwrap();
    let mut s = settings(&dir.path().join("corrupt.db"));
    let store = BlockStore::open(&s).await.unwrap();
    drop(store); // migrations done; plant the garbage row out of band
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect(&s.database.url)
        .await
        .unwrap();
    sqlx::query("INSERT INTO loro_update (payload) VALUES (?)")
        .bind(vec![0xABu8; 64])
        .execute(&pool)
        .await
        .unwrap();
    drop(pool);

    // The port stays HELD by the probe while boot runs. If boot ever
    // bound before replaying, it dies on AddressInUse and never reports
    // the replay fault — so demanding the replay message with the port
    // occupied is what pins replay-before-bind, not just "boot failed".
    let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = probe.local_addr().unwrap();
    s.server.listen = addr.to_string();

    let err = serve::run(&s, None)
        .await
        .expect_err("a corrupt update log must abort the boot");
    assert!(
        err.contains("doc replay failed"),
        "must fail in replay, not on the occupied port: {err}"
    );
    drop(probe);
}

fn settings(path: &std::path::Path) -> Settings {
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

async fn open_state(dir: &TempDir, text: &str) -> Arc<AppState> {
    let store = Arc::new(
        BlockStore::open(&settings(&dir.path().join("e2e.db")))
            .await
            .unwrap(),
    );
    Arc::new(
        AppState::open(store, Arc::new(ScriptedProvider::new(text).chunk_size(8)))
            .await
            .unwrap(),
    )
}

async fn serve_on(state: &Arc<AppState>) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = state.router();
    let handle = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (addr, handle)
}

async fn wait_rows(store: &BlockStore, len: usize) {
    for _ in 0..200 {
        if store.history().await.unwrap().len() >= len {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("history never reached {len}");
}

/// Test-local scripted answer (5.4 retired `serve::DEMO_TEXT` with the
/// scripted boot path; the scripted provider itself still stands in here).
const FIRST_ANSWER: &str = "the answer that survives a restart";

#[tokio::test(flavor = "multi_thread")]
async fn restart_loses_nothing_and_replays_state() {
    let dir = TempDir::new().unwrap();
    let state = open_state(&dir, FIRST_ANSWER).await;
    let (addr, server) = serve_on(&state).await;

    // A live WS peer on the first boot (route answers; frames are the
    // relay suites' job).
    let ws = connect_async(format!("ws://{addr}/ws")).await.unwrap();
    let (status, body) = crud(addr, "POST", "/turn", r#"{"text": "before restart"}"#).await;
    assert_eq!(status, 202);
    let v: serde_json::Value = serde_json::from_slice(body.as_bytes()).unwrap();
    let prompt_id = v["id"].as_str().unwrap().to_string();
    wait_rows(&state.store, 2).await;
    drop(ws);
    server.abort(); // hard stop: the next open IS the restart

    // Reopen: fresh pool, fresh doc service — replay from SQLite only.
    let state2 = open_state(&dir, "next answer").await;
    let history = state2.store.history().await.unwrap();
    assert_eq!(history.len(), 2, "both rows survive the restart");
    assert_eq!(history[0].id.to_string(), prompt_id);
    assert_eq!(history[0].payload, r#"{"text":"before restart"}"#);
    assert_eq!(history[0].kind, BlockKind::Prompt);
    assert_eq!(history[1].kind, BlockKind::Response);
    let response: serde_json::Value = serde_json::from_str(&history[1].payload).unwrap();
    assert_eq!(response["text"], FIRST_ANSWER);

    // The restarted server answers its own WS + POST legs, and its replayed
    // doc catch-up carries the pre-restart ops (a syncing replica receives
    // a non-empty update — proven byte-level in ws_sync's mid-stream join
    // against this same DocService path).
    let (addr2, server2) = serve_on(&state2).await;
    // A WS upgrade proves only the route. The replay claim is pinned by
    // handshaking a fresh replica and finding BOTH pre-restart placements
    // in the catch-up it imports.
    let (mut ws2, _) = connect_async(format!("ws://{addr2}/ws")).await.unwrap();
    let fresh = loro::LoroDoc::new();
    let vv = fresh
        .frontiers_to_vv(&fresh.state_frontiers())
        .unwrap_or_default()
        .encode();
    let mut payload = server::sync::hello_payload(loro::LORO_VERSION, &vv);
    let mut hello = vec![server::sync::TAG_HELLO];
    hello.append(&mut payload);
    ws2.send(tungstenite::Message::Binary(hello.into()))
        .await
        .unwrap();
    let catch_up = tokio::time::timeout(Duration::from_secs(5), ws2.next())
        .await
        .expect("catch-up frame arrives")
        .expect("peer open")
        .expect("frame")
        .into_data();
    assert_eq!(catch_up[0], server::sync::TAG_UPDATE);
    fresh.import(&catch_up[1..]).unwrap();
    let placed: Vec<String> = (0..)
        .map_while(|i| fresh.get_movable_list("order").get(i))
        .filter_map(|v| v.into_value().ok())
        .map(|val| match val {
            loro::LoroValue::String(t) => t.to_string(),
            other => format!("{other:?}"),
        })
        .collect();
    let response_id = history[1].id.to_string();
    assert!(
        placed.contains(&prompt_id) && placed.contains(&response_id),
        "the restarted server's catch-up must replay both placements, got {placed:?}"
    );
    drop(ws2);
    let (status, _) = crud(addr2, "POST", "/turn", r#"{"text": "after restart"}"#).await;
    assert_eq!(status, 202, "turns continue after restart");
    wait_rows(&state2.store, 4).await;
    server2.abort();
}

/// POST /turn tolerant of the window between a turn's rows landing and
/// the turn task freeing the slot: only 409 is retried, under a deadline;
/// any other status returns immediately.
async fn crud_accepted(addr: SocketAddr, text: &str) -> (u16, String) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let (status, body) = crud(addr, "POST", "/turn", &format!(r#"{{"text": "{text}"}}"#)).await;
        if status != 409 {
            return (status, body);
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "server {addr} never released its turn slot"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn two_servers_share_one_database() {
    let dir = TempDir::new().unwrap();
    let state1 = open_state(&dir, "first answer").await;
    let state2 = open_state(&dir, "second answer").await;
    let (addr2, server2) = serve_on(&state2).await;
    let (_addr1, server1) = serve_on(&state1).await;

    // A turn through server B; server A's independent pool must see the
    // rows through the shared WAL file.
    let (status, _) = crud(addr2, "POST", "/turn", r#"{"text": "via second server"}"#).await;
    assert_eq!(status, 202);
    wait_rows(&state1.store, 2).await;
    let history = state1.store.history().await.unwrap();
    assert_eq!(history[0].payload, r#"{"text":"via second server"}"#);
    let response: serde_json::Value = serde_json::from_str(&history[1].payload).unwrap();
    assert_eq!(response["text"], "second answer");

    // And B can take a second turn (no lock contention kills the pair).
    // A's row count can satisfy before B's turn task releases its slot
    // guard: retry only the legitimate 409, bounded.
    let (status, _) = crud_accepted(addr2, "again").await;
    assert_eq!(status, 202);
    wait_rows(&state1.store, 4).await;
    server1.abort();
    server2.abort();
}

/// Raw HTTP/1.1 (close-term) client: no library in the e2e path.
async fn crud(addr: SocketAddr, method: &str, path: &str, body: &str) -> (u16, String) {
    let ctype = if body.is_empty() {
        ""
    } else {
        "Content-Type: application/json\r\n"
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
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
