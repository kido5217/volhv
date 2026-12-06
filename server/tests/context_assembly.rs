//! Context assembly contract (openspec/changes/context-turns task 2.2):
//! the ancestor path mapped to chat messages — root-first, roles mapped,
//! branch siblings provably absent — and the loud refusals: unknown start,
//! dangling parent, planted cycle, envelope violation (never a partial
//! context), plus the D4 cap: untouched at 512, oldest-dropped-with-a-
//! marker above it. Integrity violations are planted the block_store way
//! (raw SQL on a FK-disabled pooled connection) — the API cannot write
//! them, which is exactly why the read path needs the guards.

use server::context::{ContextError, MAX_CONTEXT_MESSAGES, assemble};
use server::provider::{ChatMessage, ChatRole};
use server::settings::{
    DEFAULT_LISTEN, DatabaseSettings, LlmSettings, LogSettings, ServerSettings, Settings,
};
use server::store::{BlockDraft, BlockKind, BlockStore, StoreError};
use std::path::Path;
use tempfile::TempDir;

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

// ---------- happy path: the walk, the order, the roles ----------

#[tokio::test]
async fn linear_chain_maps_roles_root_first_and_ends_with_the_tip() {
    let tmp = TempDir::new().unwrap();
    let store = open_store(&tmp).await;
    let q1 = push(&store, BlockKind::Prompt, None, "Q1").await;
    let a1 = push(&store, BlockKind::Response, Some(&q1), "A1").await;
    let q2 = push(&store, BlockKind::Prompt, Some(&a1), "Q2").await;
    let a2 = push(&store, BlockKind::Response, Some(&q2), "A2").await;

    let messages = assemble(&store, &a2).await.unwrap();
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
    let messages = assemble(&store, &q2).await.unwrap();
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
    let messages = assemble(&store, &kept).await.unwrap();
    assert_eq!(
        messages,
        vec![
            msg(ChatRole::User, "shared question"),
            msg(ChatRole::Assistant, "kept branch"),
        ]
    );
    // …and the turn continuing the OTHER branch provably lacks the kept
    // sibling: only the single ancestor path is ever assembled.
    let messages = assemble(&store, &q2).await.unwrap();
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
    let messages = assemble(&store, &q3).await.unwrap();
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
    let messages = assemble(&store, &tip).await.unwrap();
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
    let messages = assemble(&store, &tip).await.unwrap();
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
        assemble(&store, &root).await.unwrap(),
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
    let messages = assemble(&store, &tip).await.unwrap();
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
        Ok(messages) => panic!(
            "the bad dropped ancestor must refuse, not truncate past it: \
             {} messages, first {:#?}",
            messages.len(),
            messages[0]
        ),
        Err(other) => panic!("Payload expected, got {other:?}"),
    }
}

#[tokio::test]
async fn chain_over_the_cap_drops_the_oldest_with_a_marker() {
    let tmp = TempDir::new().unwrap();
    let store = open_store(&tmp).await;
    let overflow = MAX_CONTEXT_MESSAGES + 8;
    let tip = chain(&store, overflow).await;
    let messages = assemble(&store, &tip).await.unwrap();
    // Marker + the nearest `cap` blocks: the marker is ADDITIVE, it never
    // evicts one more real message to fit inside the cap.
    assert_eq!(messages.len(), MAX_CONTEXT_MESSAGES + 1);
    assert_eq!(
        messages[0],
        msg(
            ChatRole::System,
            &format!(
                "Earlier context omitted: {} blocks (context truncated).",
                overflow - MAX_CONTEXT_MESSAGES
            )
        ),
        "the prefix marker names the drop count"
    );
    // The kept window is the NEAREST blocks: everything before was dropped.
    assert_eq!(messages[1], msg(ChatRole::User, "m0008"));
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
