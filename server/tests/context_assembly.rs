//! Context assembly contract (openspec/changes/context-turns task 2.2):
//! the ancestor path mapped to chat messages — root-first, roles mapped,
//! branch siblings provably absent — and the loud refusals: unknown start,
//! dangling parent, planted cycle, envelope violation (never a partial
//! context), plus the D4 cap: untouched at 512, oldest-dropped-with-a-
//! marker above it. Integrity violations are planted the block_store way
//! (raw SQL on a FK-disabled pooled connection) — the API cannot write
//! them, which is exactly why the read path needs the guards.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::response::Response;
use server::app::AppState;
use server::context::{ContextError, MAX_CONTEXT_MESSAGES, assemble, truncation_marker};
use server::provider::{ChatMessage, ChatRole, ScriptedProvider};
use server::settings::{
    DEFAULT_LISTEN, DatabaseSettings, LlmSettings, LogSettings, ProjectsSettings, ServerSettings,
    Settings,
};
use server::store::{BlockDraft, BlockKind, BlockStore, StoreError};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tower::ServiceExt;

fn db_settings(path: &Path) -> Settings {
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

async fn open_store(tmp: &TempDir) -> BlockStore {
    BlockStore::open(&db_settings(&tmp.path().join("dev.db")))
        .await
        .unwrap()
}

fn text_json(text: &str) -> String {
    serde_json::json!({ "text": text }).to_string()
}

fn msg(role: ChatRole, content: &str) -> ChatMessage {
    ChatMessage {
        role,
        content: content.to_string(),
    }
}

/// Append through the real API: the app's own envelope shape and kinds.
async fn push(store: &BlockStore, kind: BlockKind, parent: Option<&str>, text: &str) -> String {
    store
        .append(BlockDraft {
            parent_id: parent.map(|p| p.to_string()),
            kind,
            payload: text_json(text),
            provenance: None,
        })
        .await
        .unwrap()
        .id
}

fn fresh_ulid() -> String {
    let mut generator = ulid::Generator::new();
    generator.generate().unwrap().to_string()
}

/// The block-derived message list alone (the sessions D6 reshape moved
/// the truncation marker out of the assembler return — tests that do not
/// care about the cap read the list through here).
async fn assembled(store: &BlockStore, id: &str) -> Vec<ChatMessage> {
    assemble(store, id).await.unwrap().messages
}

// ---------- happy path: the walk, the order, the roles ----------

#[tokio::test]
async fn linear_chain_maps_roles_root_first_and_ends_with_the_tip() {
    let tmp = TempDir::new().unwrap();
    let store = open_store(&tmp).await;
    let q1 = push(&store, BlockKind::Prompt, None, "Q1").await;
    let a1 = push(&store, BlockKind::Response, Some(&q1), "A1").await;
    let q2 = push(&store, BlockKind::Prompt, Some(&a1), "Q2").await;
    let a2 = push(&store, BlockKind::Response, Some(&q2), "A2").await;

    let messages = assembled(&store, &a2).await;
    assert_eq!(
        messages,
        vec![
            msg(ChatRole::User, "Q1"),
            msg(ChatRole::Assistant, "A1"),
            msg(ChatRole::User, "Q2"),
            msg(ChatRole::Assistant, "A2"),
        ],
        "root-first, Prompt→user / Response→assistant, ending at the tip"
    );
    // Mid-chain start: the prompt itself is the last message of its own
    // request — the turn's prompt is never omitted.
    let messages = assembled(&store, &q2).await;
    assert_eq!(
        messages,
        vec![
            msg(ChatRole::User, "Q1"),
            msg(ChatRole::Assistant, "A1"),
            msg(ChatRole::User, "Q2"),
        ]
    );
}

#[tokio::test]
async fn branch_siblings_stay_off_the_context_path() {
    let tmp = TempDir::new().unwrap();
    let store = open_store(&tmp).await;
    let q = push(&store, BlockKind::Prompt, None, "shared question").await;
    // Two responses grafted under one prompt: a branched history.
    let kept = push(&store, BlockKind::Response, Some(&q), "kept branch").await;
    let other = push(&store, BlockKind::Response, Some(&q), "off-path branch").await;
    assert_ne!(kept, other);
    let q2 = push(
        &store,
        BlockKind::Prompt,
        Some(&other),
        "continues the other one",
    )
    .await;

    // Walking from the `kept` side sees the kept branch only…
    let messages = assembled(&store, &kept).await;
    assert_eq!(
        messages,
        vec![
            msg(ChatRole::User, "shared question"),
            msg(ChatRole::Assistant, "kept branch"),
        ]
    );
    // …and the turn continuing the OTHER branch provably lacks the kept
    // sibling: only the single ancestor path is ever assembled.
    let messages = assembled(&store, &q2).await;
    assert_eq!(
        messages,
        vec![
            msg(ChatRole::User, "shared question"),
            msg(ChatRole::Assistant, "off-path branch"),
            msg(ChatRole::User, "continues the other one"),
        ]
    );

    // Two prompts under one parent: the sibling prompt of the walked
    // branch is equally absent (the exclusion is not response-specific).
    let q3 = push(&store, BlockKind::Prompt, Some(&other), "sibling prompt").await;
    let messages = assembled(&store, &q3).await;
    assert_eq!(
        messages,
        vec![
            msg(ChatRole::User, "shared question"),
            msg(ChatRole::Assistant, "off-path branch"),
            msg(ChatRole::User, "sibling prompt"),
        ],
        "the other prompt under the same parent stays off-path"
    );
}

#[tokio::test]
async fn content_round_trips_byte_equal_through_the_envelope() {
    // Content fidelity: whatever byte-exact text the store holds inside
    // the {"text": …} envelope (the app commits untrimmed) emerges as
    // message content unchanged — whitespace, quotes, newlines, non-ASCII.
    let tmp = TempDir::new().unwrap();
    let store = open_store(&tmp).await;
    let tricky = "  keep \"me\" exact — ünïcødé ✓\n tabs\ttoo  ";
    let tip = push(&store, BlockKind::Prompt, None, tricky).await;
    let messages = assembled(&store, &tip).await;
    assert_eq!(messages, vec![msg(ChatRole::User, tricky)]);
}

#[tokio::test]
async fn assembly_stores_nothing() {
    // The assembled list is a query-time artifact: assembly is a pure
    // read, history() zero-diff including length across a call.
    let tmp = TempDir::new().unwrap();
    let store = open_store(&tmp).await;
    let root = push(&store, BlockKind::Prompt, None, "Q").await;
    let tip = push(&store, BlockKind::Response, Some(&root), "A").await;
    let before = store.history().await.unwrap();
    let messages = assembled(&store, &tip).await;
    assert_eq!(messages.len(), 2, "the read itself worked");
    // Full-row equality: ids, payload AND provenance envelopes are all
    // untouched — the spec scenario names every field, so pin every field.
    let after = store.history().await.unwrap();
    assert_eq!(after, before);
}

// ---------- loud refusals (D3): no partial context, ever ----------

#[tokio::test]
async fn assembly_from_an_unknown_block_is_named() {
    let tmp = TempDir::new().unwrap();
    let store = open_store(&tmp).await;
    let missing = fresh_ulid();
    let err = assemble(&store, &missing)
        .await
        .expect_err("no row to walk");
    assert!(
        matches!(&err, ContextError::PromptAbsent(id) if id == &missing),
        "PromptAbsent naming the id expected: {err}"
    );
}

#[tokio::test]
async fn dangling_parent_refuses_the_whole_walk() {
    let tmp = TempDir::new().unwrap();
    let store = open_store(&tmp).await;
    let root = push(&store, BlockKind::Prompt, None, "root").await;
    // FK-disabled surgery (block_store's precedent): a committed row whose
    // parent names nothing — planted via INSERT because the append-only
    // UPDATE trigger refuses every rewrite, FK off or not. `ancestors`
    // stops at this row SILENTLY — a short context the provider must
    // never see.
    let child = "DANCHILD";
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
    .bind(child)
    .bind(&ghost)
    .execute(&mut *conn)
    .await
    .expect("dangling-parent planting simulates the out-of-band door");
    sqlx::query("PRAGMA foreign_keys = ON")
        .execute(&mut *conn)
        .await
        .unwrap();
    drop(conn);

    let err = assemble(&store, child).await.expect_err("grafted chain");
    assert!(
        matches!(&err, ContextError::DanglingParent { block, parent }
            if block.as_str() == child && parent.as_str() == ghost),
        "DanglingParent naming block and parent expected: {err}"
    );
    // The untouched root still assembles: the refusal is about the chain,
    // not a global lockout.
    assert_eq!(
        assembled(&store, &root).await,
        vec![msg(ChatRole::User, "root")]
    );
}

#[tokio::test]
async fn planted_cycle_refuses_the_walk_naming_the_repeat() {
    let tmp = TempDir::new().unwrap();
    let store = open_store(&tmp).await;
    // The block_store cycle-planting pattern, verbatim: one multi-row
    // statement under FK-off passes the end-of-statement check.
    let mut conn = store.pool().acquire().await.unwrap();
    sqlx::query("PRAGMA foreign_keys = OFF")
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO block (id, parent_id, kind, payload, created)
         VALUES ('CYCA', 'CYCB', 'prompt', '{\"text\":\"a\"}', 0),
                ('CYCB', 'CYCA', 'prompt', '{\"text\":\"b\"}', 1)",
    )
    .execute(&mut *conn)
    .await
    .expect("cycle planting simulates the out-of-band door");
    sqlx::query("PRAGMA foreign_keys = ON")
        .execute(&mut *conn)
        .await
        .unwrap();
    drop(conn);

    let err = assemble(&store, "CYCA")
        .await
        .expect_err("cycle must Err, not hang");
    assert!(
        matches!(&err, ContextError::Store(StoreError::AncestryCycle(id)) if id == "CYCA"),
        "Store(AncestryCycle) surfacing through ContextError expected: {err}"
    );
}

#[tokio::test]
async fn envelope_violations_refuse_the_walk() {
    // The three shapes D3 names. Invalid JSON cannot pass the API's
    // validation, so it rides the out-of-band door (raw INSERT — no
    // payload CHECK exists in the schema).
    let tmp = TempDir::new().unwrap();
    let store = open_store(&tmp).await;
    sqlx::query(
        "INSERT INTO block (id, parent_id, kind, payload, created) VALUES
         ('BADJSON', NULL, 'prompt', '{oops', 0),
         ('BADNONE', NULL, 'prompt', '{\"nope\":1}', 1),
         ('BADNUM',  NULL, 'prompt', '{\"text\":42}', 2)",
    )
    .execute(store.pool())
    .await
    .unwrap();
    for bad in ["BADJSON", "BADNONE", "BADNUM"] {
        match assemble(&store, bad).await {
            Err(ContextError::Payload { block, reason }) => {
                assert_eq!(block, bad);
                assert!(!reason.is_empty(), "a reason must be carried");
            }
            other => panic!("Payload expected for {bad}, got {other:?}"),
        }
    }

    // Envelope validity is a property of the WHOLE walked chain: a bad
    // block BELOW a good tip still refuses the whole request — every
    // walked block is checked, before any truncation.
    sqlx::query(
        "INSERT INTO block (id, parent_id, kind, payload, created)
         VALUES ('BADROOT', NULL, 'response', '{\"nope\":1}', 3)",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let tip = push(&store, BlockKind::Prompt, Some("BADROOT"), "valid tip").await;
    match assemble(&store, &tip).await {
        Err(ContextError::Payload { block, .. }) => assert_eq!(block, "BADROOT"),
        other => panic!("Payload naming BADROOT expected, got {other:?}"),
    }
}

// ---------- D4: the message cap ----------

/// Append a linear chain of `n` alternating Prompt/Response blocks; texts
/// are zero-padded so slice positions are readable in assertions.
async fn chain(store: &BlockStore, n: usize) -> String {
    let mut parent: Option<String> = None;
    let mut tip = String::new();
    for i in 0..n {
        let kind = if i % 2 == 0 {
            BlockKind::Prompt
        } else {
            BlockKind::Response
        };
        tip = push(store, kind, parent.as_deref(), &format!("m{i:04}")).await;
        parent = Some(tip.clone());
    }
    tip
}

#[tokio::test]
async fn chain_at_the_cap_is_untouched() {
    let tmp = TempDir::new().unwrap();
    let store = open_store(&tmp).await;
    let tip = chain(&store, MAX_CONTEXT_MESSAGES).await;
    let assembly = assemble(&store, &tip).await.unwrap();
    let messages = assembly.messages;
    assert!(assembly.dropped.is_none(), "no truncation at the cap");
    assert_eq!(messages.len(), MAX_CONTEXT_MESSAGES, "no marker at the cap");
    assert!(
        messages.iter().all(|m| m.role != ChatRole::System),
        "a chain within the cap gains no system marker"
    );
    assert_eq!(messages[0], msg(ChatRole::User, "m0000"));
    assert_eq!(*messages.last().unwrap(), msg(ChatRole::Assistant, "m0511"));
}

#[tokio::test]
async fn over_cap_chain_with_a_bad_dropped_ancestor_still_refuses() {
    // D3: envelopes are verified over the FULL walked path BEFORE the
    // D4 drop. A bad block sitting inside the window truncation would
    // drop must refuse the whole request, not ride through unseen —
    // integrity is a property of the chain, not of the kept window.
    let tmp = TempDir::new().unwrap();
    let store = open_store(&tmp).await;
    sqlx::query(
        "INSERT INTO block (id, parent_id, kind, payload, created)
         VALUES ('BADESCAPE', NULL, 'prompt', '{\"nope\":1}', 0)",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let mut parent = Some("BADESCAPE".to_string());
    let mut tip = String::new();
    for i in 0..MAX_CONTEXT_MESSAGES {
        let kind = if i % 2 == 0 {
            BlockKind::Response
        } else {
            BlockKind::Prompt
        };
        tip = push(&store, kind, parent.as_deref(), &format!("m{i:04}")).await;
        parent = Some(tip.clone());
    }
    // The bad root is the oldest of cap+1 walked blocks — squarely in the
    // dropped window. It must still be named.
    match assemble(&store, &tip).await {
        Err(ContextError::Payload { block, .. }) => assert_eq!(block, "BADESCAPE"),
        Ok(assembly) => panic!(
            "the bad dropped ancestor must refuse, not truncate past it: \
             {} messages, first {:#?}",
            assembly.messages.len(),
            assembly.messages[0]
        ),
        Err(other) => panic!("Payload expected, got {other:?}"),
    }
}

// ---------- sessions D6: the preview endpoint == the live request ----------

async fn post_turn(state: &Arc<AppState>, body: String) -> Response {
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

async fn get_uri(state: &Arc<AppState>, uri: &str) -> Response {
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

async fn wait_history(store: &BlockStore, len: usize) -> Vec<server::store::Block> {
    for _ in 0..200 {
        let h = store.history().await.unwrap();
        if h.len() >= len {
            return h;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("history never reached {len} blocks");
}

fn preview_messages(body: &serde_json::Value) -> serde_json::Value {
    body["messages"].clone()
}

#[tokio::test]
async fn preview_equals_the_live_turn_request_under_the_cap() {
    // Spec "Preview equals the live turn request": run a REAL turn with
    // the recording provider, then preview at the very parent that turn
    // walked — the preview must be byte-identical to what the provider
    // received (ChatMessage's own Serialize is the yardstick on both sides).
    let tmp = TempDir::new().unwrap();
    let store = Arc::new(open_store(&tmp).await);
    let scripted = Arc::new(ScriptedProvider::new("answer"));
    let state = Arc::new(
        AppState::open(store.clone(), scripted.clone())
            .await
            .unwrap(),
    );

    let res = post_turn(&state, r#"{"text":"first question"}"#.into()).await;
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    drop(body_json(res).await);
    wait_history(&store, 2).await;
    // The row lands before the driver releases the busy slot (the release
    // drops after run_turn returns), so a second POST racing straight in
    // can draw 409 on a timing-dependent window. Wait for the slot to
    // clear — bounded, so a stuck driver reports itself instead of the
    // test flaking on 409.
    for _ in 0..200 {
        if !state.turn_in_flight() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        !state.turn_in_flight(),
        "the first driver never released the slot"
    );
    let history = store.history().await.unwrap();
    let a1 = history[1].id.clone();

    let res = post_turn(&state, format!(r#"{{"text":"second","parent":"{a1}"}}"#)).await;
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    drop(body_json(res).await);
    wait_history(&store, 4).await;
    let history = store.history().await.unwrap();
    let q2 = history[2].id.clone(); // the second turn's own prompt block

    let live = scripted.last_messages().expect("a request was recorded");
    let res = get_uri(&state, &format!("/debug/context?parent={q2}")).await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = body_json(res).await;
    assert_eq!(
        preview_messages(&body),
        serde_json::to_value(&live).unwrap(),
        "the preview IS the request the live turn sent"
    );
    assert_eq!(body["truncated"]["applied"], serde_json::json!(false));
    assert_eq!(body["truncated"]["dropped"], serde_json::json!(null));
}

#[tokio::test]
async fn preview_over_cap_reports_truncation_and_matches_the_request_minus_marker() {
    // The one place the two diverge, by design: the live request carries
    // the prefix marker; the preview reports it as data instead. Strip
    // the marker from the recorded request and the lists must be equal
    // again — the same kept window, block for block.
    let tmp = TempDir::new().unwrap();
    let store = Arc::new(open_store(&tmp).await);
    let tip = chain(&store, MAX_CONTEXT_MESSAGES + 8).await;
    let scripted = Arc::new(ScriptedProvider::new("answer"));
    let state = Arc::new(
        AppState::open(store.clone(), scripted.clone())
            .await
            .unwrap(),
    );

    let res = post_turn(&state, format!(r#"{{"text":"overflow","parent":"{tip}"}}"#)).await;
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    drop(body_json(res).await);
    wait_history(&store, MAX_CONTEXT_MESSAGES + 10).await;
    let history = store.history().await.unwrap();
    assert_eq!(
        history.last().unwrap().kind,
        server::store::BlockKind::Response,
        "the turn completed; its prompt sits one below the response"
    );
    let new_prompt = history[history.len() - 2].id.clone();

    let live = scripted.last_messages().expect("a request was recorded");
    // Walked: cap+8 chain + this prompt → 9 dropped, marker is the head.
    let dropped = 9usize;
    assert_eq!(
        live[0],
        truncation_marker(dropped),
        "the live request is prefixed"
    );

    let res = get_uri(&state, &format!("/debug/context?parent={new_prompt}")).await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = body_json(res).await;
    assert_eq!(body["truncated"]["applied"], serde_json::json!(true));
    assert_eq!(body["truncated"]["dropped"], serde_json::json!(dropped));
    let without_marker: Vec<_> = live[1..].to_vec();
    assert_eq!(
        preview_messages(&body),
        serde_json::to_value(&without_marker).unwrap(),
        "same kept window; the marker is the only difference"
    );
}

#[tokio::test]
async fn the_plus_one_at_the_cap_boundary_shifts_truncation() {
    // The spec's shifted configuration — preview at parent X, then TURN
    // at X — pinned where the two views actually diverge: a chain of
    // exactly cap length previews whole (nothing dropped), while the
    // live request at the same parent crosses the cap by the new prompt
    // and arrives prefixed with marker(1).
    let tmp = TempDir::new().unwrap();
    let store = Arc::new(open_store(&tmp).await);
    let tip = chain(&store, MAX_CONTEXT_MESSAGES).await;
    let scripted = Arc::new(ScriptedProvider::new("answer"));
    let state = Arc::new(
        AppState::open(store.clone(), scripted.clone())
            .await
            .unwrap(),
    );

    let res = get_uri(&state, &format!("/debug/context?parent={tip}")).await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = body_json(res).await;
    let preview_msgs = body["messages"].as_array().unwrap().clone();
    assert_eq!(preview_msgs.len(), MAX_CONTEXT_MESSAGES);
    assert_eq!(body["truncated"]["applied"], serde_json::json!(false));
    assert_eq!(body["truncated"]["dropped"], serde_json::json!(null));

    let res = post_turn(&state, format!(r#"{{"text":"edge","parent":"{tip}"}}"#)).await;
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    drop(body_json(res).await);
    wait_history(&store, MAX_CONTEXT_MESSAGES + 2).await;
    let live = scripted.last_messages().expect("a request was recorded");
    assert_eq!(live[0], truncation_marker(1), "the +1 shifted truncation");
    assert_eq!(live.len(), MAX_CONTEXT_MESSAGES + 1, "marker + kept window");
    // The live window is a suffix of the previewed window: same order,
    // minus the one dropped oldest ancestor, then the new prompt head.
    let live_msgs = serde_json::to_value(&live).unwrap();
    let live_msgs = live_msgs.as_array().unwrap();
    assert_eq!(
        &live_msgs[1..MAX_CONTEXT_MESSAGES],
        &preview_msgs[1..],
        "the kept window is the preview's, minus the dropped ancestor"
    );
}

#[tokio::test]
async fn preview_reads_leave_no_trace_in_the_store_or_the_doc() {
    // Spec "A preview read is invisible": repeated previews add no block
    // row, no Loro update, and move no doc frontier — the handler is a
    // pure store walk (there is nothing to intercept; the assertion is
    // the byte-level absence).
    let tmp = TempDir::new().unwrap();
    let store = Arc::new(open_store(&tmp).await);
    let q = push(&store, server::store::BlockKind::Prompt, None, "hello").await;
    let state = Arc::new(
        AppState::open(store.clone(), Arc::new(ScriptedProvider::new("unused")))
            .await
            .unwrap(),
    );
    let before_history = store.history().await.unwrap();
    let before_updates: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM loro_update")
        .fetch_one(store.pool())
        .await
        .unwrap();
    let before_frontiers = state.service.doc().state_frontiers().encode();

    for _ in 0..3 {
        let res = get_uri(&state, &format!("/debug/context?parent={q}")).await;
        assert_eq!(res.status(), StatusCode::OK);
        let body = body_json(res).await;
        assert_eq!(body["messages"].as_array().unwrap().len(), 1);
    }

    assert_eq!(
        store.history().await.unwrap(),
        before_history,
        "no block rows appear"
    );
    let after_updates: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM loro_update")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(after_updates, before_updates, "no Loro updates appear");
    assert_eq!(
        state.service.doc().state_frontiers().encode(),
        before_frontiers,
        "no doc operation is applied"
    );
}

#[tokio::test]
async fn preview_refuses_unknown_parents_like_a_walk() {
    let tmp = TempDir::new().unwrap();
    let store = Arc::new(open_store(&tmp).await);
    let state = Arc::new(
        AppState::open(store.clone(), Arc::new(ScriptedProvider::new("unused")))
            .await
            .unwrap(),
    );
    let missing = fresh_ulid();
    let res = get_uri(&state, &format!("/debug/context?parent={missing}")).await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    let body = body_json(res).await;
    assert_eq!(body["error"], serde_json::json!("unknown block id"));

    let res = get_uri(&state, "/debug/context").await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND, "no parent, no preview");
}

#[tokio::test]
async fn chain_over_the_cap_drops_the_oldest_with_a_marker() {
    let tmp = TempDir::new().unwrap();
    let store = open_store(&tmp).await;
    let overflow = MAX_CONTEXT_MESSAGES + 8;
    let tip = chain(&store, overflow).await;
    let assembly = assemble(&store, &tip).await.unwrap();
    // D6 reshape: the assembler returns the KEPT window plus the drop
    // count as data — the marker is the requester's prefix at request
    // build (`truncation_marker`), asserted here for its exact shape and
    // at the live-request site by the http_api witnesses.
    assert_eq!(
        assembly.dropped,
        Some(overflow - MAX_CONTEXT_MESSAGES),
        "the drop count is returned as data"
    );
    let messages = assembly.messages;
    assert_eq!(
        messages.len(),
        MAX_CONTEXT_MESSAGES,
        "the returned list is the kept window; the marker is additional"
    );
    assert_eq!(
        truncation_marker(overflow - MAX_CONTEXT_MESSAGES),
        msg(
            ChatRole::System,
            "Earlier context omitted: 8 blocks (context truncated)."
        ),
        "the marker run_turn prefixes names the drop count"
    );
    // The kept window is the NEAREST blocks: everything before was dropped.
    assert_eq!(messages[0], msg(ChatRole::User, "m0008"));
    assert_eq!(
        *messages.last().unwrap(),
        msg(ChatRole::Assistant, "m0519"),
        "the tip (this turn's chain end) is never dropped"
    );
    assert!(
        !messages.iter().skip(1).any(|m| m.role == ChatRole::System),
        "exactly one marker"
    );
}
