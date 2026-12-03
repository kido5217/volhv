//! HTTP surface + turn lifecycle tests (walking-skeleton group 6):
//! submission validation, the busy gate, the commit-on-stream-end rule,
//! the failure path, and the byte-exact read surface. API calls run over
//! `oneshot` (no socket); the two tests that need live WS peers drive a
//! real server.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::response::Response;
use futures_util::{SinkExt, StreamExt};
use server::app::AppState;
use server::commands::serve;
use server::provider::ScriptedProvider;
use server::settings::{
    DEFAULT_LISTEN, DatabaseSettings, LlmSettings, LogSettings, ServerSettings, Settings,
};
use server::store::BlockStore;
use server::sync::{ERR_TURN_FAILURE, TAG_ERR, TAG_HELLO, frame, hello_payload};
use sqlx::Connection as _;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;
use tower::ServiceExt;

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

async fn app_await(provider: ScriptedProvider, store: Arc<BlockStore>) -> Arc<AppState> {
    Arc::new(AppState::open(store, Arc::new(provider)).await.unwrap())
}

async fn post(state: &Arc<AppState>, body: String) -> Response {
    state
        .router()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/turn")
                .header("content-type", "application/json")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap()
}

async fn get(state: &Arc<AppState>, uri: String) -> Response {
    state
        .router()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap()
}

async fn body_json(res: Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

async fn wait_for_history(store: &BlockStore, len: usize) -> Vec<server::store::Block> {
    for _ in 0..200 {
        let h = store.history().await.unwrap();
        if h.len() >= len {
            return h;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("history never reached {len} rows");
}

const TEXT: &str = "the quick brown fox";

/// An id shaped like a real one but absent from any store.
fn ghost_id() -> String {
    let mut g = ulid::Generator::new();
    g.generate().unwrap().to_string()
}

// ------------------------------------------------------------ POST /turn

/// Follow-up POST after a COMPLETED turn, tolerant of the narrow window
/// between the response row landing and the turn task dropping its slot
/// guard: retry only 409 (the busy slot), fail everything else
/// immediately, give up loudly if the slot never frees.
async fn post_accepted(state: &Arc<AppState>, body: String) -> Response {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let res = post(state, body.clone()).await;
        if res.status() != StatusCode::CONFLICT {
            return res;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the busy slot never released after the turn completed"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn client_disconnect_mid_commit_still_delivers_the_turn() {
    // CodeRabbit Major: `commit_with` used to run inline in the handler
    // after the busy slot was claimed — axum drops the handler future on
    // client disconnect, so cancelling at that await leaked `busy` for the
    // life of the process (every later POST /turn 409) and could strand the
    // doc half-speculative. The commit+turn now runs in a detached driver
    // task. timeout(ZERO, ..) polls the handler exactly once: it claims the
    // slot and spawns the driver synchronously, then parks at the commit
    // await and is dropped — the wire-level disconnect.
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    let state = app_await(ScriptedProvider::new("answer"), store.clone()).await;
    // Deterministic park: hold SQLite's write lock for the cancel window.
    // Under CI contention the driver's commit used to settle inside a
    // single poll, so the ZERO timeout raced the very state it demands
    // (the handler answered, failing the premise). With the lock held the
    // commit CANNOT complete, and it resumes the moment we drop it.
    let opts = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(dir.path().join("test.db"))
        .create_if_missing(true);
    let mut blocker = sqlx::sqlite::SqliteConnection::connect_with(&opts)
        .await
        .unwrap();
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut blocker)
        .await
        .unwrap();
    let late = tokio::time::timeout(
        Duration::ZERO,
        post(
            &state,
            serde_json::json!({ "text": "hello cancel" }).to_string(),
        ),
    )
    .await;
    assert!(late.is_err(), "handler must park at the commit await");
    drop(blocker); // releases the write lock: the parked commit proceeds
    // The driver delivers anyway: prompt, then response.
    let hist = wait_for_history(&store, 2).await;
    assert!(
        hist.iter()
            .any(|b| b.kind == server::store::BlockKind::Prompt)
    );
    assert!(
        hist.iter()
            .any(|b| b.kind == server::store::BlockKind::Response)
    );
    // The slot is free again: the next turn is accepted and completes.
    // (post_accepted absorbs only the legitimate 409 window between the
    // response row and the guard drop; a leaked slot still fails here.)
    let res = post_accepted(&state, serde_json::json!({ "text": "second" }).to_string()).await;
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    wait_for_history(&store, 4).await;
}

#[tokio::test]
async fn root_prompt_accepted_then_commits_prompt_and_response() {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    let state = app_await(ScriptedProvider::new(TEXT).chunk_size(5), store.clone()).await;

    let res = post(&state, r#"{"text": "hi"}"#.into()).await;
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    let body = body_json(res).await;
    let prompt_id = body["id"].as_str().unwrap().to_string();

    // Busy slot is held until the turn task ends; wait for its two rows.
    let history = wait_for_history(&store, 2).await;
    assert_eq!(history.len(), 2, "exactly prompt + one response");
    let prompt_row = &history[0];
    assert_eq!(prompt_row.id.to_string(), prompt_id);
    assert_eq!(prompt_row.kind, server::store::BlockKind::Prompt);
    assert_eq!(prompt_row.parent_id, None, "null parent = root prompt");
    assert_eq!(prompt_row.payload, r#"{"text":"hi"}"#);

    let response = &history[1];
    assert_eq!(response.kind, server::store::BlockKind::Response);
    assert_eq!(response.parent_id.as_ref().unwrap().to_string(), prompt_id);
    let payload: serde_json::Value = serde_json::from_str(&response.payload).unwrap();
    assert_eq!(payload["text"], TEXT, "row text equals the full stream");

    // Busy slot released: a second turn is accepted.
    let res = post(&state, r#"{"text": "again"}"#.into()).await;
    assert_eq!(res.status(), StatusCode::ACCEPTED);
}

#[tokio::test]
async fn busy_second_submission_is_409_and_commits_nothing() {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    // Slow provider keeps the turn in flight deterministically.
    let state = app_await(
        ScriptedProvider::new("aaaaaaaaaaaaaaaaaaaaaaaaaa")
            .chunk_size(1)
            .delay(Duration::from_millis(20)),
        store.clone(),
    )
    .await;

    let first = post(&state, r#"{"text": "one"}"#.into()).await;
    assert_eq!(first.status(), StatusCode::ACCEPTED);
    let second = post(&state, r#"{"text": "two"}"#.into()).await;
    assert_eq!(second.status(), StatusCode::CONFLICT);

    // The rejected submission committed NOTHING: only the two rows of the
    // accepted turn ever exist.
    let history = wait_for_history(&store, 2).await;
    tokio::time::sleep(Duration::from_millis(200)).await; // give a leak a chance
    assert_eq!(store.history().await.unwrap().len(), 2);
    assert_eq!(history[0].payload, r#"{"text":"one"}"#);
    assert_eq!(
        history[1].payload,
        r#"{"text":"aaaaaaaaaaaaaaaaaaaaaaaaaa"}"#
    );
}

#[tokio::test]
async fn unknown_parent_404_commits_nothing() {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    let state = app_await(ScriptedProvider::new(TEXT), store.clone()).await;

    let ghost = ghost_id();
    let res = post(&state, format!(r#"{{"parent": "{ghost}", "text": "x"}}"#)).await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    assert!(
        store.history().await.unwrap().is_empty(),
        "nothing committed"
    );
}

#[tokio::test]
async fn invalid_bodies_400_commit_nothing() {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    let state = app_await(ScriptedProvider::new(TEXT), store.clone()).await;

    for body in [
        "",                                   // empty body
        "not json",                           // malformed
        r#"{"text": ""}"#,                    // empty text
        r#"{"text": "   "}"#,                 // whitespace-only text
        r#"{"text": 42}"#,                    // wrong type
        r#"{"parent": "nope", "text": "x"}"#, // malformed parent id
    ] {
        let res = post(&state, body.to_string()).await;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "body: {body:?}");
    }
    assert!(store.history().await.unwrap().is_empty());
}

#[tokio::test]
async fn existing_parent_links_the_prompt() {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    let state = app_await(ScriptedProvider::new(TEXT), store.clone()).await;

    let first = body_json(post(&state, r#"{"text": "root"}"#.into()).await).await;
    let root_id = first["id"].as_str().unwrap().to_string();
    wait_for_history(&store, 2).await;

    let second = post_accepted(
        &state,
        format!(r#"{{"parent": "{root_id}", "text": "reply"}}"#),
    )
    .await;
    assert_eq!(second.status(), StatusCode::ACCEPTED);
    let history = wait_for_history(&store, 3).await;
    assert_eq!(history[2].parent_id.as_ref().unwrap().to_string(), root_id);
    assert_eq!(history[2].payload, r#"{"text":"reply"}"#);

    // The doc carries the attachment too: the prompt's parent edge and the
    // response's parent edge are both placement opinions (D6).
    let doc = state.service.doc();
    let parents = doc.get_map("parents");
    let prompt_id = history[2].id.to_string();
    assert_eq!(
        parents
            .get(&prompt_id)
            .and_then(|v| v.into_value().ok())
            .and_then(|v| v.into_string().ok())
            .map(|s| s.to_string()),
        Some(root_id.clone()),
        "prompt's parent edge must reach the Loro doc"
    );
}

// ------------------------------------------------------ GET /blocks*

#[tokio::test]
async fn read_surface_returns_exact_bytes_and_history_order() {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    // Odd whitespace + key order: any normalization would be visible.
    let odd = r#"{  "z": 1, "text":  "spaced ", "a": [3,2,1] }"#.to_string();
    store
        .append(server::store::BlockDraft {
            parent_id: None,
            kind: server::store::BlockKind::Prompt,
            payload: odd.clone(),
            provenance: None,
        })
        .await
        .unwrap();
    // A second row makes this an ORDER test: a handler reversing the
    // history passes a one-row list, nothing passes this.
    store
        .append(server::store::BlockDraft {
            parent_id: None,
            kind: server::store::BlockKind::Response,
            payload: r#"{"text":"second"}"#.to_string(),
            provenance: None,
        })
        .await
        .unwrap();
    let state = app_await(ScriptedProvider::new("y"), store.clone()).await;

    let res = get(&state, "/blocks".into()).await;
    assert_eq!(res.status(), StatusCode::OK);
    let raw = String::from_utf8(
        axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(
        raw.contains(&odd),
        "payload must be byte-for-byte as appended"
    );

    let list: Vec<serde_json::Value> = serde_json::from_str(&raw).unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0]["kind"], "prompt");
    assert_eq!(list[0]["parent"], serde_json::Value::Null);
    assert_eq!(list[1]["kind"], "response");

    let id = list[0]["id"].as_str().unwrap().to_string();
    let second_id = list[1]["id"].as_str().unwrap().to_string();
    let (first_stored, second_stored) = {
        let h = store.history().await.unwrap();
        (h[0].id.to_string(), h[1].id.to_string())
    };
    assert_eq!(
        (id.as_str(), second_id.as_str()),
        (first_stored.as_str(), second_stored.as_str()),
        "/blocks must return history (rowid) order, not reversed"
    );
    let single = get(&state, format!("/blocks/{id}")).await;
    assert_eq!(single.status(), StatusCode::OK);
    let one_bytes = axum::body::to_bytes(single.into_body(), usize::MAX)
        .await
        .unwrap();
    let one: serde_json::Value = serde_json::from_slice(&one_bytes).unwrap();
    let stored: serde_json::Value =
        serde_json::from_str(&store.get(&id).await.unwrap().unwrap().payload).unwrap();
    assert_eq!(one["payload"], stored, "same payload via :id route");
    assert!(
        String::from_utf8_lossy(&one_bytes).contains(&odd),
        ":id route is byte-exact too"
    );

    let missing = get(&state, format!("/blocks/{}", ghost_id())).await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    let garbage = get(&state, "/blocks/not-an-id".into()).await;
    assert_eq!(
        garbage.status(),
        StatusCode::NOT_FOUND,
        "bogus id is unknown, not a crash"
    );

    // ULID-shaped but unnameable: the all-zero id passes any shape check
    // yet no generator can ever mint it (real ids are time-ordered), so a
    // 404 here proves the store lookup answered, not a syntax pre-filter.
    let absent = get(&state, "/blocks/00000000000000000000000000".into()).await;
    assert_eq!(
        absent.status(),
        StatusCode::NOT_FOUND,
        "well-formed absent id is a lookup miss, not a shape rejection"
    );
}

// ------------------------------------------------- failure + serve smoke

#[tokio::test]
async fn aborted_turn_no_response_err3_to_peers_prompt_remains() {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    let state = Arc::new(
        AppState::open(
            store.clone(),
            Arc::new(
                ScriptedProvider::new("won't finish this stream")
                    .chunk_size(3)
                    .abort_at(2),
            ),
        )
        .await
        .unwrap(),
    );

    // Live WS peer must receive the code-3 broadcast with the prompt id.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, state.router()).await.unwrap();
    });
    let mut ws = connect(addr).await;

    // Submit over the SAME live server.
    let (status, body) = reqwestish(addr, "POST", "/turn", r#"{"text": "go"}"#).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let prompt_id = v["id"].as_str().unwrap().to_string();

    // Expect an err frame, code 3, reason = prompt block id.
    let mut got = None;
    for _ in 0..40 {
        let Ok(Some(Ok(Message::Binary(b)))) =
            tokio::time::timeout(Duration::from_secs(2), ws.next()).await
        else {
            break;
        };
        if b.first() == Some(&TAG_ERR) {
            got = Some((b[1], String::from_utf8_lossy(&b[2..]).to_string()));
            break;
        }
    }
    assert_eq!(
        got,
        Some((ERR_TURN_FAILURE, prompt_id.clone())),
        "code-3 broadcast naming the failed turn's prompt"
    );

    // DB truth: the prompt stays, no response ever appears.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let history = store.history().await.unwrap();
    assert_eq!(history.len(), 1, "prompt only, no response row");
    assert_eq!(history[0].id.to_string(), prompt_id);

    // Busy slot released after failure: the next turn is accepted.
    let (status, _) = reqwestish(addr, "POST", "/turn", r#"{"text": "retry"}"#).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    server.abort();
}

#[tokio::test]
async fn unusable_database_aborts_serve_before_binding() {
    let mut settings = db_settings(std::path::Path::new("/nonexistent-dir-xyz/volhv.db"));
    // Ephemeral port picked by the OS, then released — no fixed-port race.
    let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let free_port = probe.local_addr().unwrap().port();
    drop(probe);
    settings.server.listen = format!("127.0.0.1:{free_port}");
    let err = serve::run(&settings, None, None).await.unwrap_err();
    assert!(err.contains("database"), "got: {err}");
    // The configured port was never bound: binding it still succeeds.
    assert!(
        TcpListener::bind(format!("127.0.0.1:{free_port}"))
            .await
            .is_ok(),
        "port was bound despite the failed boot"
    );
}

#[tokio::test]
async fn named_host_listen_resolves_and_binds() {
    // The settings contract admits named hosts (bind-time DNS); the bind
    // ladder must resolve them, not refuse them outright.
    let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let listener = serve::bind_listen(&format!("localhost:{port}"))
        .await
        .expect("named host must resolve and bind");
    assert_eq!(listener.local_addr().unwrap().port(), port);
}

#[tokio::test(flavor = "multi_thread")]
async fn boot_smoke_serves_api_and_ws() {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    // Same assembly order as serve::run (store → state → bind), on an
    // ephemeral port so the smoke test cannot race other suites.
    let state = Arc::new(
        AppState::open(
            store.clone(),
            Arc::new(ScriptedProvider::new(serve::DEMO_TEXT)),
        )
        .await
        .unwrap(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, state.router()).await.unwrap();
    });

    // GET /blocks over a raw socket: no client library allowed in this leg.
    let (status, body) = reqwestish(addr, "GET", "/blocks", "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"[]", "fresh server lists no blocks");

    // WS handshake on the same origin (peer held; frames exercised
    // exhaustively in the relay suites — here we prove the route answers).
    let _ws = connect(addr).await;

    // And the POST leg boots a turn end-to-end on the same server.
    let (status, body) = reqwestish(addr, "POST", "/turn", r#"{"text": "smoke"}"#).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let pid = v["id"].as_str().unwrap().to_string();
    wait_for_history(&store, 2).await;
    let (status, body) = reqwestish(addr, "GET", &format!("/blocks/{pid}"), "").await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8_lossy(&body).contains("\"prompt\""));
    server.abort();
}

/// WS peer that completed the D6 handshake (for the real-socket tests).
async fn connect(
    addr: SocketAddr,
) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>> {
    let (mut ws, _) = connect_async(format!("ws://{addr}/ws")).await.unwrap();
    let replica = loro::LoroDoc::new();
    let vv = replica
        .frontiers_to_vv(&replica.state_frontiers())
        .unwrap_or_default()
        .encode();
    ws.send(Message::Binary(
        frame(TAG_HELLO, &hello_payload(loro::LORO_VERSION, &vv)).into(),
    ))
    .await
    .unwrap();
    ws
}

/// Minimal HTTP/1.1 client for the no-library legs: fixed body, close-term.
#[tokio::test(flavor = "multi_thread")]
async fn turn_requires_json_content_type() {
    // Cross-site form posts (text/plain simple requests) must not reach
    // the commit path.
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    let state = Arc::new(
        AppState::open(store, Arc::new(ScriptedProvider::new(serve::DEMO_TEXT)))
            .await
            .unwrap(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, state.router()).await.unwrap();
    });
    let (status, body) = reqwestish_headers(
        addr,
        "POST",
        "/turn",
        r#"{"text": "x"}"#,
        "Content-Type: text/plain;charset=UTF-8\r\n",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        String::from_utf8_lossy(&body).contains("application/json"),
        "unhelpful rejection: {body:?}"
    );
    // The honest client still works.
    let (status, _) = reqwestish(addr, "POST", "/turn", r#"{"text": "x"}"#).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    server.abort();
}

async fn reqwestish_headers(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: &str,
    extra: &str,
) -> (StatusCode, Vec<u8>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut sock = tokio::net::TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n{body}",
        body.len()
    );
    sock.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    sock.read_to_end(&mut raw).await.unwrap();
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("http head");
    let head = String::from_utf8_lossy(&raw[..split]).to_lowercase();
    let status: u16 = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    (
        StatusCode::from_u16(status).unwrap(),
        raw[split + 4..].to_vec(),
    )
}

async fn reqwestish(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: &str,
) -> (StatusCode, Vec<u8>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut sock = tokio::net::TcpStream::connect(addr).await.unwrap();
    let ctype = if body.is_empty() {
        ""
    } else {
        "Content-Type: application/json\r\n"
    };
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Length: {}\r\nConnection: close\r\n{ctype}\r\n{body}",
        body.len()
    );
    sock.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    sock.read_to_end(&mut raw).await.unwrap();
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("http head");
    let head = String::from_utf8_lossy(&raw[..split]).to_lowercase();
    let status: u16 = head
        .split_whitespace()
        .nth(1)
        .expect("status line")
        .parse()
        .unwrap();
    (
        StatusCode::from_u16(status).expect("status code"),
        raw[split + 4..].to_vec(),
    )
}

#[tokio::test]
async fn draining_server_refuses_new_turns_with_service_unavailable() {
    // The drain window keeps the listener up; a turn CLAIMED there would
    // be cancelled half-streamed when the runtime drops — an orphan
    // prompt row with no response and no code-3. Once the shutdown
    // sequence marks the state draining, the endpoint refuses claims:
    // 503, nothing minted. (The bounded wait for an in-flight slot lives
    // on serve's shutdown path, which needs a real process — see
    // signature_e2e for the process-level complements.)
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    let state = app_await(ScriptedProvider::new("never"), store.clone()).await;
    state.set_draining();
    let res = post(
        &state,
        serde_json::json!({ "text": "too late" }).to_string(),
    )
    .await;
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(
        store.history().await.unwrap().is_empty(),
        "a drained claim must commit nothing"
    );
}
