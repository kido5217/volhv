//! HTTP surface + turn lifecycle tests (walking-skeleton group 6):
//! submission validation, the busy gate, the commit-on-stream-end rule,
//! the failure path, and the byte-exact read surface. API calls run over
//! `oneshot` (no socket); the two tests that need live WS peers drive a
//! real server.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::response::Response;
use futures_util::{SinkExt, StreamExt};
use server::app::AppState;
use server::commands::serve;
use server::doc::SyncFrame;
use server::provider::{ChatMessage, ChatRole, HttpProvider, ScriptedProvider};
use server::settings::{
    DEFAULT_LISTEN, DatabaseSettings, LlmSettings, LogSettings, ServerSettings, Settings,
};
use server::store::{BlockDraft, BlockKind, BlockStore};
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
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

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

fn fresh_ulid() -> String {
    // Post /turn parses `parent` as a ULID (400 before the assembler
    // otherwise), so planted ids must be well-formed: the walk guard, not
    // the id syntax, is the thing under test.
    let mut generator = ulid::Generator::new();
    generator.generate().unwrap().to_string()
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
    // llm-turn D4: the provenance field is always present; unset reads
    // back as JSON null on every block object.
    assert_eq!(list[0]["provenance"], serde_json::Value::Null);
    assert_eq!(list[1]["provenance"], serde_json::Value::Null);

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

#[tokio::test]
async fn committed_response_block_carries_the_provenance_envelope() {
    // Task 5.1 (llm-turn D4): a completed turn commits the envelope —
    // provider identity, reported usage, turn-task timing, finish reason
    // — and the read surface serves it verbatim. Scripted provider:
    // synthetic identity, usage absent (never guessed), reason "stop".
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    let state = app_await(ScriptedProvider::new(TEXT), store.clone()).await;
    let res = post(&state, serde_json::json!({ "text": "why" }).to_string()).await;
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    let history = wait_for_history(&store, 2).await;

    // The prompt keeps provenance unset; the response carries the envelope.
    assert_eq!(history[0].provenance, None);
    let stored = history[1].provenance.as_ref().expect("response provenance");
    let env: serde_json::Value = serde_json::from_str(stored).unwrap();
    assert_eq!(env["model"], "scripted");
    assert_eq!(env["url"], "scripted://test");
    assert_eq!(
        env["usage"],
        serde_json::Value::Null,
        "absent, not zero-filled"
    );
    assert_eq!(env["finish_reason"], "stop");
    let ttft = env["timing"]["ttft_ms"]
        .as_u64()
        .expect("first delta was timed");
    let total = env["timing"]["total_ms"].as_u64().expect("Done was timed");
    assert!(ttft <= total, "one clock, monotonic: {ttft} > {total}");

    // Contractual key order (D4): the stored text itself is the evidence.
    let at = |k: &str| stored.find(&format!("\"{k}\"")).unwrap_or(usize::MAX);
    assert!(
        at("model") < at("url")
            && at("url") < at("usage")
            && at("usage") < at("timing")
            && at("timing") < at("finish_reason"),
        "envelope order is model, url, usage, timing, finish_reason: {stored}"
    );
    assert!(
        stored.find("\"ttft_ms\"").unwrap() < stored.find("\"total_ms\"").unwrap(),
        "timing order: {stored}"
    );

    // The read surface embeds the envelope byte-exactly on both routes,
    // and prompt blocks read it as null.
    let one = get(&state, format!("/blocks/{}", history[1].id)).await;
    let bytes = axum::body::to_bytes(one.into_body(), usize::MAX)
        .await
        .unwrap();
    assert!(
        String::from_utf8_lossy(&bytes).contains(stored.as_str()),
        ":id route serves the stored envelope verbatim"
    );
    let list = body_json(get(&state, "/blocks".into()).await).await;
    assert_eq!(list[1]["provenance"], env);
    assert_eq!(list[0]["provenance"], serde_json::Value::Null);
}

/// Canned SSE body for the wiremock e2e legs (same dialect the provider
/// contract tests drive, delivered as one fixed body).
fn sse_canned(events: &[&str], done: bool) -> ResponseTemplate {
    let mut s = String::new();
    for e in events {
        s.push_str(&format!("data: {e}\n\n"));
    }
    if done {
        s.push_str("data: [DONE]\n\n");
    }
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(s)
}

#[tokio::test]
async fn http_provider_turn_commits_envelope_read_surface_serves_it() {
    // Task 5.1's wiremock leg: a FULL turn against a fake OpenAI endpoint —
    // reported usage and finish reason ride the committed envelope, the
    // read surface serves the stored bytes verbatim, and timing carries
    // measured values (non-null ttft because deltas streamed).
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(sse_canned(
            &[
                r#"{"choices":[{"delta":{"content":"Hel"}}]}"#,
                r#"{"choices":[{"delta":{"content":"lo"}}]}"#,
                r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
                r#"{"choices":[],"usage":{"prompt_tokens":7,"completion_tokens":3}}"#,
            ],
            true,
        ))
        .mount(&srv)
        .await;
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    let state = Arc::new(
        AppState::open(
            store.clone(),
            Arc::new(HttpProvider::new(
                srv.uri(),
                "gpt-test",
                Some("sk-test".into()),
            )),
        )
        .await
        .unwrap(),
    );
    let res = post(
        &state,
        serde_json::json!({ "text": "say hello" }).to_string(),
    )
    .await;
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    let history = wait_for_history(&store, 2).await;

    // Committed text equals streamed text.
    let prompt = &history[0];
    let response = &history[1];
    assert_eq!(
        response.parent_id.as_ref().unwrap().to_string(),
        prompt.id.to_string()
    );
    assert_eq!(
        response.payload, r#"{"text":"Hello"}"#,
        "row text equals the stream"
    );
    assert_eq!(prompt.provenance, None, "prompt blocks stay unset");

    // The envelope: identity from the provider it was built from, usage and
    // reason exactly as the fake reported, timing measured by the turn task.
    let stored = response.provenance.as_ref().expect("response provenance");
    let env: serde_json::Value = serde_json::from_str(stored).unwrap();
    assert_eq!(env["model"], "gpt-test");
    assert_eq!(env["url"], srv.uri(), "the configured endpoint, verbatim");
    assert_eq!(env["usage"]["input"], 7);
    assert_eq!(env["usage"]["output"], 3);
    assert_eq!(env["finish_reason"], "stop");
    let ttft = env["timing"]["ttft_ms"]
        .as_u64()
        .expect("deltas streamed, so ttft is measured");
    let total = env["timing"]["total_ms"]
        .as_u64()
        .expect("total is always measured");
    assert!(ttft <= total, "one clock, monotonic: {ttft} > {total}");

    // Byte-equal on the :id route (substring of the raw response body),
    // deep-equal inside the list route, and the prompt reads null there.
    let one = get(&state, format!("/blocks/{}", response.id)).await;
    assert_eq!(one.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(one.into_body(), usize::MAX)
        .await
        .unwrap();
    assert!(
        String::from_utf8_lossy(&bytes).contains(stored.as_str()),
        ":id route serves the stored envelope byte-exactly"
    );
    let list = body_json(get(&state, "/blocks".into()).await).await;
    assert_eq!(list[0]["provenance"], serde_json::Value::Null);
    assert_eq!(list[1]["provenance"], env, "list carries the same field");
}

#[tokio::test]
async fn provider_silence_commits_envelope_with_nulls_not_guesses() {
    // The null-usage variant of 5.1's verification: a dialect that reports
    // neither usage nor finish reason still completes, and the envelope
    // records those facts as null — never zero-filled, never guessed.
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(sse_canned(
            &[r#"{"choices":[{"delta":{"content":"quiet answer"}}]}"#],
            true,
        ))
        .mount(&srv)
        .await;
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    let state = Arc::new(
        AppState::open(
            store.clone(),
            Arc::new(HttpProvider::new(
                srv.uri(),
                "silent-1",
                Some("sk-x".into()),
            )),
        )
        .await
        .unwrap(),
    );
    let res = post(&state, serde_json::json!({ "text": "answer" }).to_string()).await;
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    let history = wait_for_history(&store, 2).await;
    assert_eq!(history[1].payload, r#"{"text":"quiet answer"}"#);

    let stored = history[1].provenance.as_ref().expect("envelope lands");
    let env: serde_json::Value = serde_json::from_str(stored).unwrap();
    assert_eq!(env["model"], "silent-1");
    assert_eq!(
        env["usage"],
        serde_json::Value::Null,
        "absent usage stays null"
    );
    assert_eq!(
        env["finish_reason"],
        serde_json::Value::Null,
        "absent reason stays null"
    );
    assert!(
        env["timing"]["ttft_ms"].is_number(),
        "deltas streamed, so ttft is measured"
    );
    assert!(env["timing"]["total_ms"].is_number());
}

#[tokio::test]
async fn zero_delta_completion_records_null_first_token_time() {
    // turn-streaming spec "Zero-delta completion has no first-token time":
    // a normal completion that surfaced no delta has no first token to
    // time — ttft is null, total is the measured duration. (Scripted
    // provider with empty text: Done arrives with no Delta before it.)
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    let state = app_await(ScriptedProvider::new(""), store.clone()).await;
    let res = post(&state, serde_json::json!({ "text": "hi" }).to_string()).await;
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    let history = wait_for_history(&store, 2).await;

    let stored = history[1].provenance.as_ref().expect("response provenance");
    let env: serde_json::Value = serde_json::from_str(stored).unwrap();
    assert_eq!(
        history[1].payload, r#"{"text":""}"#,
        "empty completion commits normally"
    );
    assert_eq!(
        env["timing"]["ttft_ms"],
        serde_json::Value::Null,
        "no first token, no time"
    );
    assert!(
        env["timing"]["total_ms"].is_number(),
        "total is always the measured value"
    );
}

#[tokio::test]
async fn covenant_violation_fails_the_read_never_serves_escaped_output() {
    // The store accepts provenance unvalidated (block-store delta), so the
    // JSON covenant is the APP's; a planted non-JSON value must make the
    // HTTP read fail — never leak an escaped or altered rendering of it.
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    let planted = "not json at all {";
    store
        .append(server::store::BlockDraft {
            parent_id: None,
            kind: server::store::BlockKind::Response,
            payload: r#"{"text":"fine"}"#.to_string(),
            provenance: Some(planted.to_string()),
        })
        .await
        .expect("the store does not interpret provenance");
    let state = app_await(ScriptedProvider::new("y"), store.clone()).await;
    let id = store.history().await.unwrap()[0].id.to_string();

    let res = get(&state, format!("/blocks/{id}")).await;
    assert_eq!(
        res.status(),
        StatusCode::INTERNAL_SERVER_ERROR,
        "the read fails"
    );
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    let body = String::from_utf8_lossy(&bytes).to_string();
    assert!(
        !body.contains(planted),
        "no escaped or echoed output: {body}"
    );

    // The list route is all-or-nothing too: one violating row fails the
    // whole read rather than serving the rest with a mangled element.
    let list = get(&state, "/blocks".into()).await;
    assert_eq!(list.status(), StatusCode::INTERNAL_SERVER_ERROR);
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
    let err = serve::run(&settings, None).await.unwrap_err();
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
    // Test-local scripted text (5.4: serve itself boots the HTTP provider).
    let state = Arc::new(
        AppState::open(
            store.clone(),
            Arc::new(ScriptedProvider::new("boot smoke answer")),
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
        AppState::open(store, Arc::new(ScriptedProvider::new("ctype walk answer")))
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

// -------------------------------------------- real-provider failure (5.3)

#[tokio::test]
async fn http_provider_midstream_drop_no_response_clears_ephemeral_code3() {
    // Task 5.3: the HttpProvider failure path lands on the existing no-commit
    // contract — same assertions as the scripted abort test, driving the real
    // client against the raw loopback fake (wiremock cannot die mid-body).
    // Script: one delta now, a second 150 ms later, then the connection dies
    // with no sentinel — the 100 ms batch tick lands between the first
    // delta's arrival and the drop, so the ephemeral key is provably live
    // before it must be cleared.
    let fake = common::spawn(vec![common::Plan::Sse {
        events: vec![
            r#"{"choices":[{"delta":{"content":"partial "}}]}"#.to_string(),
            r#"{"choices":[{"delta":{"content":"answer"}}]}"#.to_string(),
        ],
        end: common::End::Eof,
        gap_ms: 150,
    }]);
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    let state = Arc::new(
        AppState::open(
            store.clone(),
            Arc::new(HttpProvider::new(&fake.url, "m", Some("sk-x".into()))),
        )
        .await
        .unwrap(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_state = state.clone();
    let srv = tokio::spawn(async move {
        axum::serve(listener, server_state.router()).await.unwrap();
    });
    let mut ws = connect(addr).await;

    let (status, body) = reqwestish(addr, "POST", "/turn", r#"{"text": "go"}"#).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let prompt_id = v["id"].as_str().unwrap().to_string();

    // Growth was fanned out before the failure (otherwise the "cleared"
    // assertion below proves nothing).
    let mut saw_growth = false;
    for _ in 0..50 {
        if state.service.ephemeral_snapshot().is_some() {
            saw_growth = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        saw_growth,
        "the streamed text reached the ephemeral channel before the drop"
    );

    // A live peer receives the code-3 failure naming the prompt.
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

    // The turn's ephemeral entries are cleared promptly (TTL expiry is the
    // backstop, not the mechanism).
    let mut cleared = false;
    for _ in 0..100 {
        if state.service.ephemeral_snapshot().is_none() {
            cleared = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(cleared, "the failed turn's ephemeral entries were removed");

    // Store truth: the prompt stays, no response ever appears.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let history = store.history().await.unwrap();
    assert_eq!(history.len(), 1, "prompt only, no response row");
    assert_eq!(history[0].id.to_string(), prompt_id);

    // The busy slot survived the stalled-failure un-leaked: the next turn
    // is accepted (it fails the same scripted way — only the claim matters).
    let (status, _) = reqwestish(addr, "POST", "/turn", r#"{"text": "retry"}"#).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    srv.abort();
}

// ------------------------------------------------------------ key gate (5.2)

#[tokio::test]
async fn keyless_submission_refused_503_store_untouched_replicas_silent() {
    // D5: a keyless server refuses BEFORE commit/slot/broadcast. Live WS
    // peer proves "replicas observe nothing"; the follow-up 503 proves the
    // refusal claimed no slot; the empty store proves nothing committed.
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    let state = Arc::new(
        AppState::open(
            store.clone(),
            // Never dialled: the refusal happens pre-request. Port 1 is
            // reserved and closed on loopback by convention anyway.
            Arc::new(HttpProvider::new("http://127.0.0.1:1", "m", None)),
        )
        .await
        .unwrap(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        axum::serve(listener, state.router()).await.unwrap();
    });
    let mut ws = connect(addr).await;
    // Drain the join catch-up frames: anything left AFTER this point is
    // attributed to the submission.
    loop {
        let got = tokio::time::timeout(Duration::from_millis(250), ws.next()).await;
        if !matches!(got, Ok(Some(Ok(_)))) {
            break;
        }
    }

    let (status, body) = reqwestish(addr, "POST", "/turn", r#"{"text": "x"}"#).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let text = String::from_utf8_lossy(&body).to_string();
    assert!(
        text.contains("llm.key"),
        "names the missing settings key: {text}"
    );
    assert!(
        !text.contains("Bearer") && !text.contains("sk-"),
        "never a value: {text}"
    );

    // Nothing committed, and the replica received nothing for it.
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        store.history().await.unwrap().is_empty(),
        "refusal commits no block"
    );
    let quiet = tokio::time::timeout(Duration::from_millis(400), ws.next()).await;
    assert!(quiet.is_err(), "connected replicas observe nothing");

    // Validation still precedes the key gate: malformed body 400 and
    // unknown parent 400/404 answer even on a keyless server (spec: the
    // refusal lands "after request validation").
    let (status, _) = reqwestish(addr, "POST", "/turn", "not json").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = reqwestish(addr, "POST", "/turn", r#"{"parent": "nope", "text": "x"}"#).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Refusal claimed no slot: another submission answers 503, not 409.
    let (status, _) = reqwestish(addr, "POST", "/turn", r#"{"text": "again"}"#).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    srv.abort();
}

#[tokio::test]
async fn keyless_refusal_leaves_no_slot_keyed_boot_accepts() {
    // Spec scenario "Refusal leaves the server idle" at HTTP level: after
    // a refusal, the keyed configuration is accepted normally. Settings
    // resolve once at boot, so the "restart" is a second AppState over the
    // same store — and the [llm] url points at the loopback fake, so the
    // accepted turn never dials a real endpoint.
    let fake = common::spawn(vec![common::Plan::Sse {
        events: vec![r#"{"choices":[{"delta":{"content":"later"}}]}"#.to_string()],
        end: common::End::Done,
        gap_ms: 0,
    }]);
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;

    // First boot: no key. Refused, store untouched, fake never dialled.
    let keyless = Arc::new(
        AppState::open(
            store.clone(),
            Arc::new(HttpProvider::new(&fake.url, "m", None)),
        )
        .await
        .unwrap(),
    );
    let res = post(&keyless, r#"{"text": "x"}"#.into()).await;
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(store.history().await.unwrap().is_empty());
    assert_eq!(
        fake.requests.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the refusal issues no provider request"
    );
    drop(keyless);

    // Operator adds the key; server restarts (fresh AppState = fresh
    // settings resolution): the submission is accepted and completes.
    let keyed = Arc::new(
        AppState::open(
            store.clone(),
            Arc::new(HttpProvider::new(&fake.url, "m", Some("sk-real".into()))),
        )
        .await
        .unwrap(),
    );
    let res = post(&keyed, r#"{"text": "x"}"#.into()).await;
    assert_eq!(
        res.status(),
        StatusCode::ACCEPTED,
        "refusal left nothing behind"
    );
    let history = wait_for_history(&store, 2).await;
    assert_eq!(
        history[1].payload, r#"{"text":"later"}"#,
        "the keyed turn ran against the fake"
    );
    assert_eq!(fake.requests.load(std::sync::atomic::Ordering::SeqCst), 1);
}

// -------------------------------------------- context-turns (tasks 3.2)

#[tokio::test]
async fn second_turn_request_carries_the_whole_conversation_path() {
    // Spec "Multi-turn conversation": the SECOND turn's provider request
    // is the full ancestor path — first prompt, the committed answer,
    // second prompt — root-first with mapped roles (the scripted
    // provider records what `generate` received).
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    let scripted = Arc::new(ScriptedProvider::new("answer"));
    let state = Arc::new(
        AppState::open(store.clone(), scripted.clone())
            .await
            .unwrap(),
    );

    let res = post(&state, r#"{"text":"first question"}"#.to_string()).await;
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    drop(body_json(res).await);
    wait_for_history(&store, 2).await;

    let history = store.history().await.unwrap();
    assert_eq!(history[1].kind, BlockKind::Response, "turn 1 answered");
    let response_id = history[1].id.clone();
    let res = post_accepted(
        &state,
        format!(r#"{{"text":"second question","parent":"{response_id}"}}"#),
    )
    .await;
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    wait_for_history(&store, 4).await;

    let messages = scripted.last_messages().expect("a request was recorded");
    assert_eq!(
        messages,
        vec![
            ChatMessage {
                role: ChatRole::User,
                content: "first question".into(),
            },
            ChatMessage {
                role: ChatRole::Assistant,
                content: "answer".into(),
            },
            ChatMessage {
                role: ChatRole::User,
                content: "second question".into(),
            },
        ],
        "the second turn's request is the full ancestor path, root-first"
    );
}

#[tokio::test]
async fn context_walk_failure_fails_the_turn_without_response() {
    // Spec "Context walk failure" (design D5): a committed prompt whose
    // walked ancestor violates the text envelope takes the PRE-STREAM
    // route — provider never called, nothing committed, ephemeral
    // presence cleared, code-3 broadcast naming the prompt — and the
    // prompt itself stays readable as an off-path orphan while the
    // server keeps serving.
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    let scripted = Arc::new(ScriptedProvider::new("never generated"));
    let state = Arc::new(
        AppState::open(store.clone(), scripted.clone())
            .await
            .unwrap(),
    );

    // Store-legal but app-illegal: valid JSON that is not the text
    // envelope — the door the app can never open, the guard must close.
    let bad = store
        .append(BlockDraft {
            parent_id: None,
            kind: BlockKind::Prompt,
            payload: r#"{"nope":1}"#.to_string(),
            provenance: None,
        })
        .await
        .unwrap();

    // Registered BEFORE the POST: the fan-out frame is the code-3
    // witness (the WS layer renders TurnFailure as err code 3; the
    // socket-level mapping is signature_e2e's process proof).
    let mut frames = state.service.subscribe_frames();

    let res = post(
        &state,
        format!(r#"{{"text":"poisoned lineage","parent":"{}"}}"#, bad.id),
    )
    .await;
    assert_eq!(res.status(), StatusCode::ACCEPTED, "the prompt committed");
    let prompt_id = body_json(res).await["id"].as_str().unwrap().to_string();

    // Frames en route may precede: the prompt's placement update and the
    // turn-key tombstone share the ordered channel with the failure.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let frame = tokio::time::timeout_at(deadline, frames.recv())
            .await
            .expect("the turn failure never reached the fan-out")
            .expect("fan-out open");
        match frame {
            SyncFrame::TurnFailure { prompt_id: pid } => {
                assert_eq!(pid, prompt_id, "the failure names the failed turn");
                break;
            }
            SyncFrame::Update(_) | SyncFrame::Ephemeral(_) => continue,
        }
    }

    // Nothing committed as an answer; the prompt rides on, readable.
    let history = store.history().await.unwrap();
    assert_eq!(history.len(), 2, "bad ancestor + the committed prompt");
    assert_eq!(
        history
            .iter()
            .filter(|b| matches!(b.kind, BlockKind::Response))
            .count(),
        0,
        "a failed walk commits no response"
    );
    let orphan = get(&state, format!("/blocks/{prompt_id}")).await;
    assert_eq!(
        orphan.status(),
        StatusCode::OK,
        "the committed prompt stays readable"
    );

    // Ephemeral presence cleared (never grew; end_turn ran anyway), and
    // the provider never received a request.
    assert_eq!(state.service.turn_text(&prompt_id), None);
    assert!(
        scripted.last_messages().is_none(),
        "generate must never run for an unassemblable context"
    );

    // The server stays serving: a fresh turn on a clean path succeeds.
    let res = post_accepted(&state, r#"{"text":"recovery"}"#.to_string()).await;
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    wait_for_history(&store, 4).await;
    assert_eq!(
        scripted.last_messages().unwrap(),
        vec![ChatMessage {
            role: ChatRole::User,
            content: "recovery".into(),
        }],
        "the recovery turn rides a clean single-message context"
    );
}

#[tokio::test]
async fn context_dangling_parent_fails_the_turn_without_response() {
    // Spec scenario "Dangling parent fails the turn" at turn level: the
    // shortened chain must not ride to the provider either. FK-disabled
    // planting (context_assembly's precedent) puts a committed row whose
    // parent names nothing; `ancestors` stops there SILENTLY, so only the
    // assembler's terminal check can catch it — before generate runs.
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    let scripted = Arc::new(ScriptedProvider::new("never generated"));
    let state = Arc::new(
        AppState::open(store.clone(), scripted.clone())
            .await
            .unwrap(),
    );

    let child = fresh_ulid();
    let ghost = fresh_ulid();
    let mut conn = store.pool().acquire().await.unwrap();
    sqlx::query("PRAGMA foreign_keys = OFF")
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO block (id, parent_id, kind, payload, created)
         VALUES (?, ?, 'prompt', '{\"text\":\"child\"}', 1)",
    )
    .bind(&child)
    .bind(&ghost)
    .execute(&mut *conn)
    .await
    .expect("dangling-parent planting simulates the out-of-band door");
    sqlx::query("PRAGMA foreign_keys = ON")
        .execute(&mut *conn)
        .await
        .unwrap();
    drop(conn);

    let mut frames = state.service.subscribe_frames();
    let res = post(
        &state,
        format!(r#"{{"text":"orphan-lineage turn","parent":"{child}"}}"#),
    )
    .await;
    assert_eq!(res.status(), StatusCode::ACCEPTED, "the prompt committed");
    let prompt_id = body_json(res).await["id"].as_str().unwrap().to_string();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let frame = tokio::time::timeout_at(deadline, frames.recv())
            .await
            .expect("the turn failure never reached the fan-out")
            .expect("fan-out open");
        match frame {
            SyncFrame::TurnFailure { prompt_id: pid } => {
                assert_eq!(pid, prompt_id, "the failure names the failed turn");
                break;
            }
            SyncFrame::Update(_) | SyncFrame::Ephemeral(_) => continue,
        }
    }

    // Planted row + the committed prompt, no answer; the provider never
    // saw the shortened chain.
    let history = store.history().await.unwrap();
    assert_eq!(history.len(), 2, "planted ancestor + the committed prompt");
    assert_eq!(
        history
            .iter()
            .filter(|b| matches!(b.kind, BlockKind::Response))
            .count(),
        0,
        "a dangling walk commits no response"
    );
    assert_eq!(state.service.turn_text(&prompt_id), None);
    assert!(
        scripted.last_messages().is_none(),
        "the truncated chain must not reach generate"
    );
}

#[tokio::test]
async fn context_planted_cycle_fails_the_turn_without_response() {
    // Spec scenario "Walk error yields failure" at turn level with the
    // store's cycle guard: planting per context_assembly's verbatim
    // pattern, then a turn under the cycle. The walk refuses with
    // AncestryCycle mid-chain — the turn takes the same D5 route.
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    let scripted = Arc::new(ScriptedProvider::new("never generated"));
    let state = Arc::new(
        AppState::open(store.clone(), scripted.clone())
            .await
            .unwrap(),
    );

    let c_a = fresh_ulid();
    let c_b = fresh_ulid();
    let mut conn = store.pool().acquire().await.unwrap();
    sqlx::query("PRAGMA foreign_keys = OFF")
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO block (id, parent_id, kind, payload, created)
         VALUES (?, ?, 'prompt', '{\"text\":\"a\"}', 0),
                (?, ?, 'prompt', '{\"text\":\"b\"}', 1)",
    )
    .bind(&c_a)
    .bind(&c_b)
    .bind(&c_b)
    .bind(&c_a)
    .execute(&mut *conn)
    .await
    .expect("cycle planting simulates the out-of-band door");
    sqlx::query("PRAGMA foreign_keys = ON")
        .execute(&mut *conn)
        .await
        .unwrap();
    drop(conn);

    let mut frames = state.service.subscribe_frames();
    let res = post(
        &state,
        format!(r#"{{"text":"cyclic-lineage turn","parent":"{c_a}"}}"#),
    )
    .await;
    assert_eq!(res.status(), StatusCode::ACCEPTED, "the prompt committed");
    let prompt_id = body_json(res).await["id"].as_str().unwrap().to_string();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let frame = tokio::time::timeout_at(deadline, frames.recv())
            .await
            .expect("the turn failure never reached the fan-out")
            .expect("fan-out open");
        match frame {
            SyncFrame::TurnFailure { prompt_id: pid } => {
                assert_eq!(pid, prompt_id, "the failure names the failed turn");
                break;
            }
            SyncFrame::Update(_) | SyncFrame::Ephemeral(_) => continue,
        }
    }

    let history = store.history().await.unwrap();
    assert_eq!(history.len(), 3, "cycle pair + the committed prompt");
    assert_eq!(
        history
            .iter()
            .filter(|b| matches!(b.kind, BlockKind::Response))
            .count(),
        0,
        "a cycling walk commits no response"
    );
    assert_eq!(state.service.turn_text(&prompt_id), None);
    assert!(
        scripted.last_messages().is_none(),
        "generate must never run against a cycle"
    );
}
