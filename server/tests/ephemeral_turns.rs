//! Ephemeral turn channel (walking-skeleton group 5): TTL sweeper, ~100 ms
//! batching semantics, and the D3 broadcast-before-clear ordering — at the
//! service level; the WS leg is proven in tests/ws_sync.rs.

use server::doc::SyncFrame;
use server::settings::{
    DEFAULT_LISTEN, DatabaseSettings, LlmSettings, LogSettings, ProjectsSettings, ServerSettings,
    Settings,
};
use server::store::{BlockDraft, BlockKind, BlockStore};
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;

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

fn prompt(text: &str) -> BlockDraft {
    BlockDraft {
        parent_id: None,
        kind: BlockKind::Prompt,
        payload: format!("{{\"text\": {:?}}}", text),
        provenance: None,
    }
}

async fn commit(service: &server::doc::DocService, text: &str) -> server::store::Block {
    service
        .commit_with(prompt(text), |doc, _id: &server::store::BlockId| {
            doc.get_movable_list("order").push(text)?;
            Ok(())
        })
        .await
        .unwrap()
}

/// Collect the frames queued so far as (kind, bytes).
fn drained(rx: &mut tokio::sync::broadcast::Receiver<SyncFrame>) -> Vec<(&'static str, Vec<u8>)> {
    let mut out = Vec::new();
    while let Ok(frame) = rx.try_recv() {
        out.push(match frame {
            SyncFrame::Update(b) => ("update", b.to_vec()),
            SyncFrame::Ephemeral(b) => ("ephemeral", b.to_vec()),
            SyncFrame::TurnFailure { prompt_id } => ("failure", prompt_id.into_bytes()),
        });
    }
    out
}

#[tokio::test]
async fn sweeper_purges_expired_keys_and_broadcasts_removals() {
    let dir = TempDir::new().unwrap();
    let service = server::doc::DocService::open_with(
        open_store(&dir).await,
        40, // ms TTL
        Some(Duration::from_millis(20)),
    )
    .await
    .unwrap();
    let mut rx = service.subscribe_frames();

    // A "turn" whose removal nobody triggers: only the sweeper can end it.
    service.batch_turn_text("dead", "half a sentence");
    service.flush_ephemeral();
    assert_eq!(
        service.turn_text("dead").as_deref(),
        Some("half a sentence")
    );

    // A fake client replica tracking what peers would see.
    let client = loro::awareness::EphemeralStore::new(60_000);
    client
        .apply(&service.ephemeral_snapshot().unwrap())
        .unwrap();
    let frames = drained(&mut rx);
    assert_eq!(
        frames.iter().filter(|(k, _)| *k == "ephemeral").count(),
        1,
        "one set delta"
    );
    for (_, bytes) in &frames {
        client.apply(bytes).unwrap();
    }
    assert_eq!(
        client
            .get("turn:dead")
            .and_then(|v| match v {
                loro::LoroValue::String(s) => Some(s.to_string()),
                _ => None,
            })
            .as_deref(),
        Some("half a sentence")
    );

    // Past TTL + sweep period: the key is gone server-side AND the removal
    // reached the replica through a broadcast delta (not a snapshot re-fetch).
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(service.turn_text("dead"), None, "sweeper purged the key");
    let removals = drained(&mut rx);
    assert!(
        removals
            .iter()
            .any(|(k, _)| *k == "ephemeral")
            .then(|| client
                .apply(&removals.iter().find(|(k, _)| *k == "ephemeral").unwrap().1)
                .unwrap())
            .is_some(),
        "a removal delta was broadcast"
    );
    assert_eq!(client.get("turn:dead"), None, "replica sees the purge");
}

#[tokio::test]
async fn burst_coalesces_to_one_set_and_final_value_is_full_text() {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    let service = server::doc::DocService::open_with(store.clone(), 60_000, None)
        .await
        .unwrap();
    let mut rx = service.subscribe_frames();

    // A token burst: 20 chunk callbacks, one flush at the batch tick.
    let mut cumulative = String::new();
    for i in 0..20 {
        cumulative.push_str(&format!("tok{i} "));
        service.batch_turn_text("burst", &cumulative);
    }
    assert_eq!(
        drained(&mut rx),
        Vec::<(&str, Vec<u8>)>::new(),
        "unflushed chunks must not touch the wire"
    );
    service.flush_ephemeral();
    let frames = drained(&mut rx);
    assert_eq!(
        frames.iter().filter(|(k, _)| *k == "ephemeral").count(),
        1,
        "20 chunk writes → exactly ONE wire delta"
    );
    service.flush_ephemeral(); // second tick: nothing dirty → no traffic
    assert_eq!(drained(&mut rx).len(), 0, "clean flush emits nothing");
    assert_eq!(
        service.turn_text("burst").as_deref(),
        Some(cumulative.as_str())
    );
}

#[tokio::test]
async fn end_turn_clears_immediately_and_orders_after_the_update() {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    let service = server::doc::DocService::open_with(store.clone(), 60_000, None)
        .await
        .unwrap();
    let mut rx = service.subscribe_frames();

    let block = commit(&service, "q").await;
    let turn_key = block.id.to_string();
    service.batch_turn_text(&turn_key, "partial answer");
    service.flush_ephemeral();
    drained(&mut rx);

    // Stream end: committed response (Update frames) THEN clear the turn key.
    let response = service
        .commit_with(
            BlockDraft {
                parent_id: Some(block.id),
                kind: BlockKind::Response,
                payload: r#"{"text": "partial answer"}"#.into(),
                provenance: None,
            },
            |doc, _id: &server::store::BlockId| {
                doc.get_movable_list("order").push("answer")?;
                Ok(())
            },
        )
        .await
        .unwrap();
    service.end_turn(&turn_key);

    let frames = drained(&mut rx);
    let first_ephemeral = frames.iter().position(|(k, _)| *k == "ephemeral");
    let last_update = frames.iter().rposition(|(k, _)| *k == "update");
    assert!(
        last_update.is_some() && first_ephemeral.is_some_and(|e| e > last_update.unwrap()),
        "commit-then-clear order must survive on the shared channel: {frames:?}"
    );
    assert_eq!(service.turn_text(&turn_key), None);
    assert_eq!(service.ephemeral_snapshot(), None, "nothing in flight");

    // A queued-but-unflushed chunk cannot resurrect a cleared turn.
    service.batch_turn_text(&turn_key, "zombie");
    service.end_turn(&turn_key);
    service.flush_ephemeral();
    assert_eq!(service.turn_text(&turn_key), None);

    // Nothing ephemeral was ever persisted: one update row per commit, the
    // blocks reference no ephemeral bytes, no extra rows at all.
    let updates = store.load_updates().await.unwrap();
    assert_eq!(updates.len(), 2, "prompt + response only");
    let history = store.history().await.unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[1].id, response.id);
}
