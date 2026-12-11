//! Block-store proof surface (server-block-store design D9): the store API
//! through the lib target, and the DB's own refusal of what the API never
//! offers. One temp database per test.

use server::settings::{
    DEFAULT_LISTEN, DatabaseSettings, LlmSettings, LogSettings, ProjectsSettings, ServerSettings,
    Settings,
};
use server::store::{BlockDraft, BlockKind, BlockStore, StoreError};
use std::path::Path;
use std::str::FromStr;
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
        projects: ProjectsSettings { roots: vec![] },
    }
}

fn draft(parent_id: Option<String>, payload: &str) -> BlockDraft {
    BlockDraft {
        parent_id,
        kind: BlockKind::Prompt,
        payload: payload.to_string(),
        provenance: None,
    }
}

async fn open_store(tmp: &TempDir) -> BlockStore {
    BlockStore::open(&db_settings(&tmp.path().join("dev.db")))
        .await
        .unwrap()
}

async fn rowid_of(store: &BlockStore, id: &str) -> i64 {
    sqlx::query_scalar("SELECT rowid FROM block WHERE id = ?")
        .bind(id)
        .fetch_one(store.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn fresh_open_creates_the_database_at_the_configured_location() {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("dev.db");
    assert!(!db.exists());
    let store = BlockStore::open(&db_settings(&db)).await.unwrap();
    assert!(db.exists(), "first open must create the database");
    assert!(
        store.history().await.unwrap().is_empty(),
        "empty store lists no blocks"
    );

    // The only files in the temp root are the db and its WAL sidecars.
    let entries: Vec<String> = std::fs::read_dir(tmp.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    for e in &entries {
        assert!(e.starts_with("dev.db"), "unexpected file in temp root: {e}");
    }
    // The embedded migrator never materializes a stray migrations/
    // directory — not here, not at the workspace root (the sqlx-cli
    // footgun; D6). The test cwd is the crate root, where migrations/ is
    // legitimately committed; the wrong-place twin (a store-local
    // src/store/migrations, the sqlx path footgun) must not exist.
    let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("server/ has a parent");
    assert!(
        !workspace_root.join("migrations").exists(),
        "stray migrations/ at the workspace root"
    );
    assert!(
        !std::env::current_dir()
            .unwrap()
            .join("src/store/migrations")
            .exists(),
        "stray migrations/ under src/store"
    );
}

#[tokio::test]
async fn journal_mode_introspects_wal() {
    let tmp = TempDir::new().unwrap();
    let store = BlockStore::open(&db_settings(&tmp.path().join("dev.db")))
        .await
        .unwrap();
    let mode: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(mode.to_lowercase(), "wal");
}

#[tokio::test]
async fn configured_location_is_honored_and_nowhere_else() {
    // Spec "Store location comes from resolved settings": the store opens
    // exactly where the resolved url says.
    let tmp = TempDir::new().unwrap();
    let custom = tmp.path().join("elsewhere.sqlite");
    let store = BlockStore::open(&db_settings(&custom)).await.unwrap();
    let id = store.append(draft(None, "{}")).await.unwrap().id;
    assert!(custom.exists());
    assert!(store.get(&id).await.unwrap().is_some());
    // Nothing opened at the default location relative to the test cwd.
    assert!(
        !std::env::current_dir().unwrap().join("dev.db").exists(),
        "store leaked to the cwd default location"
    );
}

// ---------- 3.2 model + id minting ----------

#[test]
fn unknown_kind_string_is_rejected_naming_the_kind() {
    let err = BlockKind::from_str("zebra").unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("zebra"), "error must name the value: {msg}");
    assert!(matches!(err, StoreError::UnknownKind(k) if k == "zebra"));
    // The defined set round-trips.
    assert_eq!(BlockKind::from_str("prompt").unwrap(), BlockKind::Prompt);
    assert_eq!(
        BlockKind::from_str("response").unwrap(),
        BlockKind::Response
    );
    assert_eq!(BlockKind::Prompt.as_str(), "prompt");
    assert_eq!(BlockKind::Response.as_str(), "response");
    // Empty and case variants are outside the set.
    assert!(BlockKind::from_str("").is_err());
    assert!(BlockKind::from_str("Prompt").is_err());
}

#[tokio::test]
async fn rapid_appends_yield_strictly_increasing_ids() {
    let tmp = TempDir::new().unwrap();
    let store = open_store(&tmp).await;
    let mut ids = Vec::new();
    for _ in 0..200 {
        ids.push(store.append(draft(None, "{}")).await.unwrap().id);
    }
    for w in ids.windows(2) {
        assert!(
            w[0] < w[1],
            "ids must strictly increase: {} !< {}",
            w[0],
            w[1]
        );
    }
    assert_eq!(ids.len(), 200);
}

// ---------- 3.3 append / get ----------

#[tokio::test]
async fn append_then_get_is_byte_identical_for_nasty_payloads() {
    let tmp = TempDir::new().unwrap();
    let store = open_store(&tmp).await;
    let fixtures = [
        r#"{"z":1,"a":2}"#,
        r#"{"a":2,"z":1}"#,
        r#"{"v":1.0}"#,
        r#"{"v":1e2}"#,
        r#"{"nested":{"deep":[1,2,{"x":null}]}}"#,
        "{\"text\":\"unicode ✓ 世界 \\\"quoted\\\"\"}",
        r#"[3,2,1]"#,
        r#""just a string""#,
    ];
    let mut committed = Vec::new();
    for payload in fixtures {
        let block = store
            .append(BlockDraft {
                parent_id: None,
                kind: BlockKind::Response,
                payload: payload.to_string(),
                provenance: None,
            })
            .await
            .unwrap();
        assert_eq!(
            block.provenance, None,
            "appends without provenance stay unset"
        );
        assert_eq!(block.kind, BlockKind::Response);
        assert!(block.created > 0);
        committed.push(block);
    }
    for block in &committed {
        let fetched = store
            .get(&block.id)
            .await
            .unwrap()
            .expect("must be present");
        assert_eq!(&fetched, block, "read-your-write, field-for-field");
        assert_eq!(
            fetched.payload, block.payload,
            "stored text must be byte-identical"
        );
    }
}

#[tokio::test]
async fn get_unknown_id_is_none() {
    let tmp = TempDir::new().unwrap();
    let store = open_store(&tmp).await;
    assert!(
        store
            .get("01HZY000000000000000000000")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn unknown_parent_is_rejected_and_nothing_is_committed() {
    let tmp = TempDir::new().unwrap();
    let store = open_store(&tmp).await;
    // Well-formed ULID shape, never committed — the FK has no shape to lean
    // on; this is the real constraint check.
    let never = store.append(draft(None, "{}")).await.unwrap().id;
    let missing = {
        // A different well-formed id that we never insert. The FK admits on
        // existence alone, so the id's position relative to `never` is
        // irrelevant — any never-committed ULID exercises the real check.
        let mut generator = ulid::Generator::new();
        generator.generate().unwrap().to_string()
    };
    let err = store.append(draft(Some(missing.clone()), "{}")).await;
    assert!(
        matches!(err, Err(StoreError::UnknownParent)),
        "expected UnknownParent, got {err:?}"
    );
    // The failed attempt committed nothing; the earlier block is untouched.
    let history = store.history().await.unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].id, never);
    assert!(store.get(&missing).await.unwrap().is_none());
}

#[tokio::test]
async fn malformed_payload_is_rejected_and_nothing_is_committed() {
    let tmp = TempDir::new().unwrap();
    let store = open_store(&tmp).await;
    for bad in ["{not json", r#"{"a":}"#, "", "[]]", r#"{"a":1"b":2}"#] {
        let err = store
            .append(draft(None, bad))
            .await
            .expect_err("malformed payload must be refused");
        assert!(
            matches!(err, StoreError::MalformedPayload(_)),
            "expected MalformedPayload, got {err:?}"
        );
    }
    assert!(store.history().await.unwrap().is_empty());
}

// ---------- provenance slot (llm-turn block-store delta) ----------

#[tokio::test]
async fn provenance_round_trips_exact_text_whatever_its_shape() {
    let tmp = TempDir::new().unwrap();
    let store = open_store(&tmp).await;
    // Key order, spacing, number forms, nesting, unicode, and even
    // NON-JSON text: the store never interprets or validates the slot,
    // so whatever rides in must ride back out byte-for-byte.
    let fixtures = [
        r#"{"model":"m","url":"https://x.test/v1"}"#,
        r#"{ "z" : 1 , "a" : [ 3 , 2 , 1 ] }"#,
        r#"{"v":1.0,"w":1e2}"#,
        r#"{"usage":{"input":0,"output":0},"unicode":"✓ 世界"}"#,
        "not even json",
        r#""just a string""#,
    ];
    for (i, prov) in fixtures.iter().enumerate() {
        let block = store
            .append(BlockDraft {
                parent_id: None,
                kind: BlockKind::Response,
                payload: format!(r#"{{"text":"p{i}"}}"#),
                provenance: Some(prov.to_string()),
            })
            .await
            .unwrap();
        assert_eq!(
            block.provenance.as_deref(),
            Some(*prov),
            "append answer must carry the exact text"
        );
        let fetched = store.get(&block.id).await.unwrap().unwrap();
        assert_eq!(
            fetched.provenance.as_deref(),
            Some(*prov),
            "read-back must be byte-identical"
        );
    }
    // history() carries it too — the same rows, the same exact text.
    let history = store.history().await.unwrap();
    for (i, row) in history.iter().enumerate() {
        assert_eq!(row.provenance.as_deref(), Some(fixtures[i]));
    }
}

#[tokio::test]
async fn append_without_provenance_reads_back_unset() {
    let tmp = TempDir::new().unwrap();
    let store = open_store(&tmp).await;
    let block = store.append(draft(None, r#"{"text":"hi"}"#)).await.unwrap();
    assert_eq!(block.provenance, None, "append answer must read unset");
    let fetched = store.get(&block.id).await.unwrap().unwrap();
    assert_eq!(fetched.provenance, None, "get reads unset");
    assert_eq!(
        store.history().await.unwrap()[0].provenance,
        None,
        "history reads unset"
    );
    // The column really is NULL, not an empty-string stand-in.
    let raw: Option<String> = sqlx::query_scalar("SELECT provenance FROM block WHERE id = ?")
        .bind(&block.id)
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(raw, None);
}

// ---------- 3.4 ancestors / history ----------

#[tokio::test]
async fn chain_of_three_ancestors_are_returned_deepest_to_root() {
    let tmp = TempDir::new().unwrap();
    let store = open_store(&tmp).await;
    let root = store.append(draft(None, r#"{"n":0}"#)).await.unwrap();
    let mid = store
        .append(draft(Some(root.id.clone()), r#"{"n":1}"#))
        .await
        .unwrap();
    let leaf = store
        .append(draft(Some(mid.id.clone()), r#"{"n":2}"#))
        .await
        .unwrap();

    let chain = store.ancestors(&leaf.id).await.unwrap();
    let got: Vec<&str> = chain.iter().map(|b| b.id.as_str()).collect();
    assert_eq!(
        got,
        vec![leaf.id.as_str(), mid.id.as_str(), root.id.as_str()]
    );

    // Mid sees only its own tail; the root's chain is just itself.
    let mid_chain = store.ancestors(&mid.id).await.unwrap();
    assert_eq!(mid_chain.len(), 2);
    let root_chain = store.ancestors(&root.id).await.unwrap();
    assert_eq!(root_chain.len(), 1);
    assert_eq!(root_chain[0].id, root.id);

    // Unknown id is an empty vec, not an error.
    assert!(
        store
            .ancestors("01HZY000000000000000000000")
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn two_root_chains_coexist_and_walk_independently() {
    let tmp = TempDir::new().unwrap();
    let store = open_store(&tmp).await;
    let a = store.append(draft(None, "{}")).await.unwrap();
    let a2 = store.append(draft(Some(a.id.clone()), "{}")).await.unwrap();
    let b = store.append(draft(None, "{}")).await.unwrap();

    let a_chain = store.ancestors(&a2.id).await.unwrap();
    assert_eq!(a_chain.len(), 2);
    assert!(
        a_chain.iter().all(|blk| blk.id != b.id),
        "a's chain must not see b"
    );
    let b_chain = store.ancestors(&b.id).await.unwrap();
    assert_eq!(b_chain.len(), 1);

    let history = store.history().await.unwrap();
    let ids: Vec<&str> = history.iter().map(|blk| blk.id.as_str()).collect();
    assert_eq!(ids, vec![a.id.as_str(), a2.id.as_str(), b.id.as_str()]);
}

#[tokio::test]
async fn history_order_survives_backwards_created_stamps() {
    let tmp = TempDir::new().unwrap();
    let store = open_store(&tmp).await;
    // Deliberately nonsensical stamps: descending while appends ascend.
    let t = 1_700_000_000_000_i64;
    let first = store.append_at(draft(None, r#"{"n":1}"#), t).await.unwrap();
    let second = store
        .append_at(draft(Some(first.id.clone()), r#"{"n":2}"#), t - 1_000_000)
        .await
        .unwrap();
    let third = store
        .append_at(draft(Some(second.id.clone()), r#"{"n":3}"#), t - 2_000_000)
        .await
        .unwrap();

    let history = store.history().await.unwrap();
    let ids: Vec<&str> = history.iter().map(|blk| blk.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![first.id.as_str(), second.id.as_str(), third.id.as_str()],
        "history follows rowid, never the (skewed) created column"
    );
    // The stamps are stored faithfully — display metadata, nothing more.
    assert_eq!(history[0].created, t);
    assert_eq!(history[2].created, t - 2_000_000);
}

// ---------- 4.1 trigger enforcement (raw SQL — what the API never offers) ----------

#[tokio::test]
async fn raw_update_is_refused_with_content_rowid_and_position_intact() {
    let tmp = TempDir::new().unwrap();
    let store = open_store(&tmp).await;
    let only = store.append(draft(None, r#"{"keep":"me"}"#)).await.unwrap();
    let rowid = rowid_of(&store, &only.id).await;

    let err = sqlx::query("UPDATE block SET payload = '{\"clobbered\":true}' WHERE id = ?")
        .bind(&only.id)
        .execute(store.pool())
        .await
        .expect_err("raw UPDATE must be refused");
    assert!(
        err.to_string().contains("append-only"),
        "trigger message expected: {err}"
    );

    let block = store
        .get(&only.id)
        .await
        .unwrap()
        .expect("block must survive");
    assert_eq!(block.payload, r#"{"keep":"me"}"#, "payload intact");
    assert_eq!(rowid_of(&store, &only.id).await, rowid, "rowid unmoved");
    let history = store.history().await.unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].id, only.id, "history position intact");
}

#[tokio::test]
async fn raw_delete_is_refused_with_content_rowid_and_position_intact() {
    let tmp = TempDir::new().unwrap();
    let store = open_store(&tmp).await;
    let first = store.append(draft(None, "{}")).await.unwrap();
    let second = store
        .append(draft(Some(first.id.clone()), "{}"))
        .await
        .unwrap();
    let rowid = rowid_of(&store, &first.id).await;

    let err = sqlx::query("DELETE FROM block WHERE id = ?")
        .bind(&first.id)
        .execute(store.pool())
        .await
        .expect_err("raw DELETE must be refused");
    assert!(err.to_string().contains("append-only"), "{err}");

    assert!(
        store.get(&first.id).await.unwrap().is_some(),
        "block must survive"
    );
    assert_eq!(rowid_of(&store, &first.id).await, rowid, "rowid unmoved");
    let history = store.history().await.unwrap();
    assert_eq!(history.len(), 2, "no row removed");
    assert_eq!(history[1].id, second.id, "second block unmoved");
}

#[tokio::test]
async fn insert_or_replace_cannot_swap_a_block() {
    let tmp = TempDir::new().unwrap();
    let store = open_store(&tmp).await;
    let block = store
        .append(draft(None, r#"{"original":true}"#))
        .await
        .unwrap();
    let rowid = rowid_of(&store, &block.id).await;

    // The sharpest attack: REPLACE deletes the conflicting row during
    // conflict resolution — and SQLite fires DELETE triggers for
    // REPLACE-induced deletes only with recursive_triggers=ON (default OFF).
    // The BEFORE INSERT guard must abort before conflict resolution runs.
    let err = sqlx::query(
        "INSERT OR REPLACE INTO block (id, parent_id, kind, payload, provenance, created)
         VALUES (?, NULL, 'response', '{\"swapped\":true}', NULL, 1)",
    )
    .bind(&block.id)
    .execute(store.pool())
    .await
    .expect_err("INSERT OR REPLACE must be refused");
    assert!(err.to_string().contains("append-only"), "{err}");

    let after = store
        .get(&block.id)
        .await
        .unwrap()
        .expect("block must survive");
    assert_eq!(after.payload, r#"{"original":true}"#, "payload intact");
    assert_eq!(after.kind, BlockKind::Prompt, "kind intact");
    assert_eq!(
        rowid_of(&store, &block.id).await,
        rowid,
        "same rowid: REPLACE never ran"
    );
    assert_eq!(
        store.history().await.unwrap().len(),
        1,
        "single history position"
    );
}

#[tokio::test]
async fn insert_or_replace_with_explicit_rowid_cannot_evict_a_block() {
    // The rowid side of the same door: a fresh id slips past the
    // id = NEW.id guard, and REPLACE's conflict resolution would otherwise
    // delete the row holding that rowid WITHOUT firing delete triggers —
    // only PRAGMA recursive_triggers=ON (set on every pooled connection by
    // the store) routes that delete through block_no_delete.
    let tmp = TempDir::new().unwrap();
    let store = open_store(&tmp).await;

    let pragma: i64 = sqlx::query_scalar("PRAGMA recursive_triggers")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(
        pragma, 1,
        "pool must run every connection with recursive_triggers ON"
    );

    let first = store.append(draft(None, r#"{"keep":1}"#)).await.unwrap();
    let second = store.append(draft(None, r#"{"keep":2}"#)).await.unwrap();
    let first_rowid = rowid_of(&store, &first.id).await;

    let fresh = {
        let mut generator = ulid::Generator::new();
        generator.generate().unwrap().to_string()
    };
    let err = sqlx::query(
        "INSERT OR REPLACE INTO block (rowid, id, parent_id, kind, payload, created)
         VALUES (?, ?, NULL, 'prompt', '{\"evicted\":true}', 0)",
    )
    .bind(first_rowid)
    .bind(&fresh)
    .execute(store.pool())
    .await
    .expect_err("explicit-rowid INSERT OR REPLACE must be refused");
    assert!(
        err.to_string().contains("append-only"),
        "delete trigger's message expected: {err}"
    );

    let survivor = store
        .get(&first.id)
        .await
        .unwrap()
        .expect("block must survive");
    assert_eq!(survivor.payload, r#"{"keep":1}"#, "payload intact");
    assert_eq!(
        rowid_of(&store, &first.id).await,
        first_rowid,
        "rowid unmoved"
    );
    assert!(
        store.get(&fresh).await.unwrap().is_none(),
        "attacker row not committed"
    );
    let history = store.history().await.unwrap();
    let ids: Vec<&str> = history.iter().map(|blk| blk.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![first.id.as_str(), second.id.as_str()],
        "history intact"
    );
}

#[tokio::test]
async fn self_parent_insert_is_refused_by_the_schema() {
    // The immediate FK check passes a row that supplies its own parent key
    // even with foreign_keys=ON (it runs at end of statement), which would
    // hand ancestry walks a cycle; block_no_self_parent closes that door.
    let tmp = TempDir::new().unwrap();
    let store = open_store(&tmp).await;

    let err = sqlx::query(
        "INSERT INTO block (id, parent_id, kind, payload, created)
         VALUES ('SELF', 'SELF', 'prompt', '{}', 0)",
    )
    .execute(store.pool())
    .await
    .expect_err("a self-parent row must be refused");
    assert!(err.to_string().contains("own parent"), "{err}");
    assert!(
        store.get("SELF").await.unwrap().is_none(),
        "nothing committed"
    );
}

#[tokio::test]
async fn ancestors_reports_a_planted_cycle_instead_of_hanging() {
    // One multi-row statement passes the end-of-statement FK check with a
    // mutual pair (both rows exist by check time), and a hand-run shell
    // runs with foreign_keys off to begin with: whatever the door, the
    // read path must Err, never loop forever. Simulate the out-of-band
    // door by dropping FK on one pooled connection for the insert.
    let tmp = TempDir::new().unwrap();
    let store = open_store(&tmp).await;

    let mut conn = store.pool().acquire().await.unwrap();
    sqlx::query("PRAGMA foreign_keys = OFF")
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO block (id, parent_id, kind, payload, created)
         VALUES ('CYCA', 'CYCB', 'prompt', '{}', 0), ('CYCB', 'CYCA', 'prompt', '{}', 1)",
    )
    .execute(&mut *conn)
    .await
    .expect("cycle planting simulates the out-of-band door");
    sqlx::query("PRAGMA foreign_keys = ON")
        .execute(&mut *conn)
        .await
        .unwrap();
    drop(conn);

    let err = store
        .ancestors("CYCA")
        .await
        .expect_err("a planted cycle must surface as an error, not a hang");
    assert!(
        matches!(&err, StoreError::AncestryCycle(id) if id == "CYCA"),
        "cycle variant naming the repeat expected: {err}"
    );
}

// ---------- 4.2 restart durability ----------

#[tokio::test]
async fn restart_preserves_blocks_rowid_monotonicity_and_triggers() {
    let tmp = TempDir::new().unwrap();
    let settings = db_settings(&tmp.path().join("dev.db"));

    let store1 = BlockStore::open(&settings).await.unwrap();
    let first = store1.append(draft(None, r#"{"gen":1}"#)).await.unwrap();
    let second = store1
        .append(draft(Some(first.id.clone()), r#"{"gen":1}"#))
        .await
        .unwrap();
    let rowids = (
        rowid_of(&store1, &first.id).await,
        rowid_of(&store1, &second.id).await,
    );
    drop(store1);

    let store2 = BlockStore::open(&settings).await.unwrap();
    assert_eq!(
        store2.get(&first.id).await.unwrap().unwrap(),
        first,
        "block 1 survives"
    );
    assert_eq!(
        store2.get(&second.id).await.unwrap().unwrap(),
        second,
        "block 2 survives"
    );
    assert_eq!(
        rowid_of(&store2, &first.id).await,
        rowids.0,
        "rowids stable across restart"
    );
    assert_eq!(rowid_of(&store2, &second.id).await, rowids.1);

    let third = store2
        .append(draft(Some(second.id.clone()), r#"{"gen":2}"#))
        .await
        .unwrap();
    let third_rowid = rowid_of(&store2, &third.id).await;
    assert!(
        third_rowid > rowids.0.max(rowids.1),
        "post-restart append keeps rowid monotonic"
    );

    let history = store2.history().await.unwrap();
    let ids: Vec<&str> = history.iter().map(|blk| blk.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![first.id.as_str(), second.id.as_str(), third.id.as_str()]
    );
    let chain = store2.ancestors(&third.id).await.unwrap();
    assert_eq!(chain.len(), 3, "ancestor walk survives restart");

    // Triggers are schema state: the reopened store refuses raw UPDATE and
    // raw DELETE too (matching what tasks 4.2 promises: both triggers are
    // persistent schema, both get a post-reopen witness).
    let err = sqlx::query("UPDATE block SET kind = 'prompt' WHERE id = ?")
        .bind(&third.id)
        .execute(store2.pool())
        .await
        .expect_err("triggers must survive restart");
    assert!(err.to_string().contains("append-only"), "{err}");
    let err = sqlx::query("DELETE FROM block WHERE id = ?")
        .bind(&second.id)
        .execute(store2.pool())
        .await
        .expect_err("delete trigger must survive restart");
    assert!(err.to_string().contains("append-only"), "{err}");
    assert!(
        store2.get(&second.id).await.unwrap().is_some(),
        "block survives"
    );
}
