//! Terminal stream budgets (llm-turn task 4.2): a stalled stream starves
//! the first-token clock; silence after the last parsed event starves the
//! idle clock (keepalive comments reset it); neither budget ever re-issues
//! a request; and a turn that dies on a budget still releases the busy
//! slot. All waits run at test-time budgets via the builder overrides.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{End, Plan};
use futures_util::StreamExt;
use server::app::AppState;
use server::provider::{ChatMessage, ChatRole, HttpProvider, Provider, ProviderEvent};
use server::settings::{
    DEFAULT_LISTEN, DatabaseSettings, LlmSettings, LogSettings, ProjectsSettings, ServerSettings,
    Settings,
};
use server::store::BlockStore;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tempfile::TempDir;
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
        projects: ProjectsSettings { roots: vec![] },
    }
}

fn delta(text: &str) -> String {
    format!(r#"{{"choices":[{{"delta":{{"content":"{text}"}}}}]}}"#)
}

fn user(text: &str) -> ChatMessage {
    ChatMessage {
        role: ChatRole::User,
        content: text.to_string(),
    }
}

async fn collect_all(
    p: &HttpProvider,
) -> Vec<Result<ProviderEvent, server::provider::ProviderError>> {
    p.generate(&[user("x")]).collect().await
}

#[tokio::test]
async fn first_token_budget_starvation_fails_with_one_request_only() {
    // Headers arrive, then nothing: the attempt produced no parsed event,
    // so the first-token clock fires and — terminal — issues no further
    // request (D3: budgets are not attempt failures).
    let fake = common::spawn(vec![Plan::HeadersThenStall]);
    let provider = HttpProvider::new(&fake.url, "m", Some("k".to_string()))
        .with_first_token_budget(Duration::from_millis(50));
    let t0 = Instant::now();
    let items = collect_all(&provider).await;
    assert_eq!(items.len(), 1, "terminal Err, nothing before it: {items:?}");
    let msg = items[0].as_ref().unwrap_err().to_string();
    assert!(msg.contains("first-token"), "{msg}");
    assert_eq!(
        fake.requests.load(Ordering::SeqCst),
        1,
        "budgets never re-request"
    );
    assert!(
        t0.elapsed() >= Duration::from_millis(40),
        "the budget was really spent"
    );
}

#[tokio::test]
async fn idle_budget_fails_after_the_last_event_with_deltas_preserved() {
    // One delta, then silence: the delta reaches the caller (already
    // fanned-out text is never re-requested), then the idle clock kills
    // the stream.
    let fake = common::spawn(vec![Plan::Sse {
        events: vec![delta("x")],
        end: End::Stall,
        gap_ms: 0,
    }]);
    let provider = HttpProvider::new(&fake.url, "m", Some("k".to_string()))
        .with_idle_budget(Duration::from_millis(80));
    let items = collect_all(&provider).await;
    assert_eq!(items.len(), 2, "delta then terminal Err: {items:?}");
    assert_eq!(items[0], Ok(ProviderEvent::Delta("x".into())));
    let msg = items[1].as_ref().unwrap_err().to_string();
    assert!(msg.contains("idle"), "{msg}");
    assert_eq!(fake.requests.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn keepalive_comments_reset_the_idle_clock() {
    // Events (a delta, then keepalives at 60 ms gaps) hold a 150 ms idle
    // budget open: four pings span 240 ms after the delta — total stream
    // life well beyond one idle window, so a parser that fails to refresh
    // the idle clock on keepalives dies at ~150 ms with an "idle" error
    // BEFORE the close at ~240 ms. Each gap alone stays under the budget.
    // Keepalives deliver no deltas of their own.
    let fake = common::spawn(vec![Plan::Sse {
        events: vec![
            delta("x").to_string(),
            ": ping".to_string(),
            ": ping".to_string(),
            ": ping".to_string(),
            ": ping".to_string(),
        ],
        end: End::Eof,
        gap_ms: 60,
    }]);
    let provider = HttpProvider::new(&fake.url, "m", Some("k".to_string()))
        .with_idle_budget(Duration::from_millis(150));
    let items = collect_all(&provider).await;
    assert_eq!(
        items.len(),
        2,
        "the delta, then the CLOSE failure: {items:?}"
    );
    assert_eq!(items[0], Ok(ProviderEvent::Delta("x".into())));
    let msg = items[1].as_ref().unwrap_err().to_string();
    assert!(
        (msg.contains("before completion") || msg.contains("dropped")) && !msg.contains("idle"),
        "the stream was alive when it dropped, not idle-stalled: {msg}"
    );
}

#[tokio::test]
async fn keepalives_never_discharge_the_first_token_budget() {
    // A gateway that queues and pings: comment lines forever (20 ms gaps,
    // well inside a 2 s idle budget) but no text delta. The hard
    // first-token deadline must kill the attempt at 60 ms — while the
    // stream is still visibly alive — with exactly one request (a breach
    // is not a retryable status, D6).
    let fake = common::spawn(vec![Plan::Sse {
        events: std::iter::repeat_n(": ping".to_string(), 20).collect(),
        end: End::Stall,
        gap_ms: 20,
    }]);
    let provider = HttpProvider::new(&fake.url, "m", Some("k".to_string()))
        .with_first_token_budget(Duration::from_millis(60))
        .with_idle_budget(Duration::from_secs(2));
    let items = collect_all(&provider).await;
    assert_eq!(items.len(), 1, "terminal Err, no deltas: {items:?}");
    let msg = items[0].as_ref().unwrap_err().to_string();
    assert!(
        msg.contains("first-token") && !msg.contains("idle"),
        "keepalives may not push the turn past the first-token budget: {msg}"
    );
    assert_eq!(
        fake.requests.load(Ordering::SeqCst),
        1,
        "a budget breach never re-requests"
    );
}

#[tokio::test]
async fn an_unanswered_connection_fails_on_the_first_token_budget() {
    // The header-less stall: the server accepts the connection and answers
    // with NOTHING. The watchdog is armed at send, so the attempt dies at
    // the budget instead of hanging the turn (and the busy slot) forever.
    let fake = common::spawn(vec![Plan::Silence]);
    let provider = HttpProvider::new(&fake.url, "m", Some("k".to_string()))
        .with_first_token_budget(Duration::from_millis(50));
    let items = collect_all(&provider).await;
    assert_eq!(items.len(), 1, "terminal Err, nothing before it: {items:?}");
    let msg = items[0].as_ref().unwrap_err().to_string();
    assert!(msg.contains("first-token"), "{msg}");
    assert_eq!(
        fake.requests.load(Ordering::SeqCst),
        1,
        "a budget breach never re-requests"
    );
}

async fn post_turn(state: &Arc<AppState>, body: &'static str) -> axum::response::Response {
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

#[tokio::test]
async fn a_stalled_failed_turn_holds_the_slot_then_releases_it() {
    // The stalled turn owns the busy slot while the stream lives, and its
    // budget-triggered failure runs the normal failure close: the next
    // submission lands. If the stall could leak the slot, the second POST
    // would 409 forever.
    let dir = TempDir::new().unwrap();
    let store = Arc::new(
        BlockStore::open(&db_settings(&dir.path().join("t.db")))
            .await
            .unwrap(),
    );
    // Request 1: one delta then silence (idle-out). Request 2: a complete
    // stream so the follow-up turn finishes clean.
    let fake = common::spawn(vec![
        Plan::Sse {
            events: vec![delta("x")],
            end: End::Stall,
            gap_ms: 0,
        },
        Plan::Sse {
            events: vec![delta("ok")],
            end: End::Done,
            gap_ms: 0,
        },
    ]);
    let provider = HttpProvider::new(&fake.url, "m", Some("k".to_string()))
        .with_idle_budget(Duration::from_millis(100));
    let state = Arc::new(
        AppState::open(store.clone(), Arc::new(provider))
            .await
            .unwrap(),
    );

    let res = post_turn(&state, r#"{"text":"one"}"#).await;
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    assert!(state.turn_in_flight(), "the stalled turn holds the slot");

    // The failure close lands within a generous window of the 100 ms budget.
    for _ in 0..100 {
        if !state.turn_in_flight() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        !state.turn_in_flight(),
        "the stalled failure released the slot"
    );

    let res = post_turn(&state, r#"{"text":"two"}"#).await;
    assert_eq!(
        res.status(),
        StatusCode::ACCEPTED,
        "slot usable after the stall"
    );
    for _ in 0..100 {
        if !state.turn_in_flight() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // Two prompts committed; only the second turn produced a response (the
    // stalled first turn committed none).
    let blocks = store.history().await.unwrap();
    let responses = blocks
        .iter()
        .filter(|b| matches!(b.kind, server::store::BlockKind::Response))
        .count();
    assert_eq!(responses, 1, "the stalled turn left no response row");
}

#[tokio::test]
async fn a_data_line_split_mid_json_reassembles_exactly() {
    // The one covenant prong no whole-event writer can exercise: the TCP
    // wire splits a `data:` line mid-JSON. The reassembly buffer must
    // join the fragments into exactly the scripted delta — one event,
    // clean sentinel close, no phantom second event, no truncation.
    let fake = common::spawn(vec![Plan::SseFragmented {
        event: delta("reassembled whole"),
        split_at: "data: ".len() + 7, // mid-JSON, inside the content field
        gap_ms: 30,
    }]);
    let provider = HttpProvider::new(&fake.url, "m", Some("k".to_string()));
    let items = collect_all(&provider).await;
    assert_eq!(
        items,
        vec![
            Ok(ProviderEvent::Delta("reassembled whole".into())),
            Ok(ProviderEvent::Done(server::provider::CompletionMeta {
                usage: None,
                finish_reason: None,
            })),
        ],
        "the split line must read as exactly one scripted event"
    );
    assert_eq!(fake.requests.load(Ordering::SeqCst), 1);
}
