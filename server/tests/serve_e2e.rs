//! End-to-end continuity checks (walking-skeleton group 7): a restart
//! loses nothing (blocks AND doc replay), and two concurrent servers can
//! share one database file (WAL multi-reader).

use server::app::AppState;
use server::commands::serve;
use server::provider::ScriptedProvider;
use server::settings::{
    DEFAULT_LISTEN, DatabaseSettings, LlmSettings, LogSettings, ServerSettings, Settings,
};
use server::store::{BlockKind, BlockStore};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio_tungstenite::connect_async;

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

    // A port nobody holds: if boot ever reached bind, this would listen.
    let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = probe.local_addr().unwrap();
    drop(probe);
    s.server.listen = addr.to_string();

    let err = serve::run(&s, None, None)
        .await
        .expect_err("a corrupt update log must abort the boot");
    assert!(
        err.contains("doc replay failed"),
        "named the failing stage: {err}"
    );
    assert!(
        tokio::net::TcpStream::connect(addr).await.is_err(),
        "no port may be bound when replay failed"
    );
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

#[tokio::test(flavor = "multi_thread")]
async fn restart_loses_nothing_and_replays_state() {
    let dir = TempDir::new().unwrap();
    let state = open_state(&dir, serve::DEMO_TEXT).await;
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
    assert_eq!(response["text"], serve::DEMO_TEXT);

    // The restarted server answers its own WS + POST legs, and its replayed
    // doc catch-up carries the pre-restart ops (a syncing replica receives
    // a non-empty update — proven byte-level in ws_sync's mid-stream join
    // against this same DocService path).
    let (addr2, server2) = serve_on(&state2).await;
    let (_ws2, _) = connect_async(format!("ws://{addr2}/ws")).await.unwrap();
    let (status, _) = crud(addr2, "POST", "/turn", r#"{"text": "after restart"}"#).await;
    assert_eq!(status, 202, "turns continue after restart");
    wait_rows(&state2.store, 4).await;
    server2.abort();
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
    let (status, _) = crud(addr2, "POST", "/turn", r#"{"text": "again"}"#).await;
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
