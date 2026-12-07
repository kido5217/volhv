//! Doc-service proof surface (walking-skeleton group 3): the `loro_update`
//! table's append-only refusals, the transactional block+update commit, and
//! the boot-replay convergence a restart must guarantee.

use server::doc::DocService;
use server::settings::{
    DEFAULT_LISTEN, DatabaseSettings, LlmSettings, LogSettings, ProjectsSettings, ServerSettings,
    Settings,
};
use server::store::{BlockDraft, BlockKind, BlockStore, StoreError};
use std::sync::Arc;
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

#[tokio::test]
async fn replayable_failures_dedup_and_evict_at_cap() {
    // The join-replay ring (round-10 fix): a repeat broadcast for the same
    // prompt never doubles, and the bounded window keeps the most recent
    // 32 distinct failures in occurrence order.
    let dir = TempDir::new().unwrap();
    let service = DocService::open(open_store(&dir).await).await.unwrap();
    service.broadcast_turn_failure("A");
    service.broadcast_turn_failure("A");
    assert_eq!(service.replayable_failures(), vec!["A".to_string()]);
    for i in 0..40u32 {
        service.broadcast_turn_failure(&format!("P{i:02}"));
    }
    let ring = service.replayable_failures();
    assert_eq!(ring.len(), 32, "cap holds after a 41-distinct burst");
    assert_eq!(ring.first().unwrap(), "P08", "oldest aged out, A included");
    assert_eq!(ring.last().unwrap(), "P39", "newest kept");
}

async fn open_store(dir: &TempDir) -> Arc<BlockStore> {
    Arc::new(
        BlockStore::open(&db_settings(&dir.path().join("test.db")))
            .await
            .unwrap(),
    )
}

fn prompt(parent: Option<String>, text: &str) -> BlockDraft {
    BlockDraft {
        parent_id: parent,
        kind: BlockKind::Prompt,
        payload: format!("{{\"text\": {text}}}", text = json_str(text)),
        provenance: None,
    }
}

fn json_str(s: &str) -> String {
    format!("{:?}", s) // Rust debug-escape is valid JSON string syntax for these fixtures
}

/// Placement opinion for a committed block: order list push + parent
/// pointer entry. The skeleton's doc shape (design D3) — ordering and
/// pointers, never text.
fn place(doc: &loro::LoroDoc, id: &str, parent: Option<&str>) -> Result<(), loro::LoroError> {
    doc.get_movable_list("order").push(id)?;
    doc.get_map("parents").insert(id, parent.unwrap_or(""))?;
    Ok(())
}

/// Drain any queued frames into `peer` (doc frames import; ephemeral frames
/// are not the doc's business), returning whether any DOC frame arrived.
fn drain_import(
    rx: &mut tokio::sync::broadcast::Receiver<server::doc::SyncFrame>,
    peer: &mut loro::LoroDoc,
) -> bool {
    let mut any = false;
    while let Ok(frame) = rx.try_recv() {
        if let server::doc::SyncFrame::Update(bytes) = frame {
            peer.import(&bytes[..]).unwrap();
            any = true;
        }
    }
    any
}

// ---- 3.1: migration + append-only refusals ----

#[tokio::test]
async fn loro_update_table_applies_on_fresh_database() {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    // Migration applied: a plain insert works, seq auto-assigns.
    sqlx::query("INSERT INTO loro_update (payload) VALUES (?)")
        .bind(vec![1u8, 2, 3])
        .execute(store.pool())
        .await
        .unwrap();
    let row: (i64,) = sqlx::query_as("SELECT seq FROM loro_update")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert!(row.0 > 0);
}

#[tokio::test]
async fn loro_update_rows_reject_update_and_delete() {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    sqlx::query("INSERT INTO loro_update (payload) VALUES (?)")
        .bind(vec![9u8])
        .execute(store.pool())
        .await
        .unwrap();
    let e = sqlx::query("UPDATE loro_update SET payload = ?")
        .bind(vec![0u8])
        .execute(store.pool())
        .await
        .unwrap_err();
    assert!(
        e.to_string().contains("append-only"),
        "UPDATE must be refused: {e}"
    );
    let e = sqlx::query("DELETE FROM loro_update")
        .execute(store.pool())
        .await
        .unwrap_err();
    assert!(
        e.to_string().contains("append-only"),
        "DELETE must be refused: {e}"
    );
    // The INSERT OR REPLACE door too (belt-and-braces standard): an explicit
    // seq collision aborts, OR-clause or not.
    let e = sqlx::query("INSERT OR REPLACE INTO loro_update (seq, payload) VALUES (1, ?)")
        .bind(vec![7u8])
        .execute(store.pool())
        .await
        .unwrap_err();
    assert!(
        e.to_string().contains("append-only"),
        "REPLACE must be refused: {e}"
    );
    // The original row survives every refusal.
    let count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM loro_update")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(count.0, 1);
}

// ---- 3.2: transactional pair ----

#[tokio::test]
async fn commit_writes_both_rows() {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    let block = store
        .append_with_update(prompt(None, "hi"), &[vec![1u8, 2, 3]])
        .await
        .unwrap();
    assert_eq!(store.get(&block.id).await.unwrap().unwrap().id, block.id);
    let updates = store.load_updates().await.unwrap();
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].payload, vec![1u8, 2, 3]);
}

#[tokio::test]
async fn aborted_transaction_leaves_neither_row() {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    // The same two inserts the commit path performs, rolled back: neither
    // row may exist afterwards (this is the invariant the one-transaction
    // commit exists to guarantee).
    let mut tx = store.pool().begin().await.unwrap();
    sqlx::query("INSERT INTO block (id, parent_id, kind, payload, created) VALUES (?,?,?,?,?)")
        .bind("01TXNPAIR0000000000000000")
        .bind(None::<String>)
        .bind("prompt")
        .bind("{\"text\": \"x\"}")
        .bind(0i64)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO loro_update (payload) VALUES (?)")
        .bind(vec![5u8])
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert!(
        store
            .get("01TXNPAIR0000000000000000")
            .await
            .unwrap()
            .is_none()
    );
    assert!(store.load_updates().await.unwrap().is_empty());
}

#[tokio::test]
async fn unknown_parent_abort_sides_with_no_update_row() {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    let e = store
        .append_with_update(
            prompt(Some("01NEVERCOMMITTED000000000".into()), "hi"),
            &[vec![1u8]],
        )
        .await
        .unwrap_err();
    assert!(matches!(e, StoreError::UnknownParent), "{e:?}");
    // Atomicity: the FK failure rolled the update insert out too.
    assert!(store.load_updates().await.unwrap().is_empty());
}

// ---- 3.3: boot replay + commit-point integration ----

#[tokio::test]
async fn restart_replays_committed_blocks_to_identical_state() {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    let service = DocService::open(store.clone()).await.unwrap();

    let a = service
        .commit_with(prompt(None, "first"), |doc, _| place(doc, "block-a", None))
        .await
        .unwrap();
    service
        .commit_with(
            prompt(Some(a.id.clone()), "second"),
            |doc, _id: &server::store::BlockId| place(doc, "block-b", Some(&a.id)),
        )
        .await
        .unwrap();
    let before_frontiers = service.state_frontiers();
    let before_value = service.doc().get_deep_value();
    drop(service);

    // "Restart": a brand-new service over the same store.
    let reopened = DocService::open(store.clone()).await.unwrap();
    assert_eq!(reopened.state_frontiers(), before_frontiers);
    assert_eq!(reopened.doc().get_deep_value(), before_value);

    // And the new service can still commit on top of replayed state.
    let c = reopened
        .commit_with(
            prompt(Some(a.id.clone()), "third"),
            |doc, _id: &server::store::BlockId| place(doc, "block-c", Some(&a.id)),
        )
        .await
        .unwrap();
    assert_eq!(c.kind, BlockKind::Prompt);
}

#[tokio::test]
async fn fanout_publishes_update_after_commit() {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    let service = DocService::open(store.clone()).await.unwrap();
    let mut rx = service.subscribe_frames();

    service
        .commit_with(prompt(None, "live"), |doc, _| place(doc, "block-x", None))
        .await
        .unwrap();

    // Post-commit the frames are queued (nonblocking receive: the publish
    // happened during commit_with, which already returned). One commit can
    // span several containers, so it can capture several updates; drain all.
    let mut frames: Vec<_> = Vec::new();
    while let Ok(frame) = rx.try_recv() {
        frames.push(frame);
    }
    let frames: Vec<_> = frames
        .iter()
        .filter_map(|f| match f {
            server::doc::SyncFrame::Update(b) => Some(b.clone()),
            _ => None,
        })
        .collect();
    assert!(!frames.is_empty(), "commit must publish the update bytes");
    // The frames import into a foreign doc to the committed state — what
    // group 4's relay will forward verbatim.
    let peer = loro::LoroDoc::new();
    for frame in &frames {
        peer.import(frame).unwrap();
    }
    assert_eq!(peer.get_deep_value(), service.doc().get_deep_value());
    // Nothing further pending: exactly the commit's bytes were published.
    assert!(rx.try_recv().is_err(), "no frames beyond the commit's");
}

#[tokio::test]
async fn failed_persist_rewinds_live_doc() {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    let service = DocService::open(store.clone()).await.unwrap();
    let mut rx = service.subscribe_frames();
    let mut peer = loro::LoroDoc::new();

    service
        .commit_with(prompt(None, "kept"), |doc, _| place(doc, "block-a", None))
        .await
        .unwrap();
    assert!(drain_import(&mut rx, &mut peer));
    assert_eq!(peer.get_deep_value(), service.doc().get_deep_value());
    let before_frontiers = service.state_frontiers();
    let before_value = service.doc().get_deep_value();

    // Unknown parent: the transaction aborts AFTER the placement mutation
    // ran on the live doc — the service must rewind to the log's state, and
    // the aborted commit must publish NOTHING.
    let e = service
        .commit_with(
            prompt(Some("01NEVERCOMMITTED000000000".into()), "doomed"),
            |doc, _| place(doc, "block-bad", None),
        )
        .await
        .unwrap_err();
    assert!(matches!(e, StoreError::UnknownParent), "{e:?}");
    assert!(
        !drain_import(&mut rx, &mut peer),
        "no frames for a failed commit"
    );
    assert_eq!(service.state_frontiers(), before_frontiers);
    assert_eq!(service.doc().get_deep_value(), before_value);
    assert_eq!(peer.get_deep_value(), before_value);

    // A subsequent good commit converges the peer with ONLY its own bytes:
    // anything leaked from the rewound attempt would divergence-fail here.
    service
        .commit_with(prompt(None, "after"), |doc, _| place(doc, "block-c", None))
        .await
        .unwrap();
    assert!(drain_import(&mut rx, &mut peer));
    assert_eq!(peer.get_deep_value(), service.doc().get_deep_value());
    // And the durable log holds exactly the two good commits.
    let _ = &peer;
    let count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM block")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(count.0, 2);
}

#[tokio::test]
async fn replay_persists_every_update_row_and_order() {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    let service = DocService::open(store.clone()).await.unwrap();
    for i in 0..5 {
        service
            .commit_with(
                prompt(None, &format!("n{i}")),
                |doc, _id: &server::store::BlockId| {
                    doc.get_movable_list("order").push(format!("b{i}"))?;
                    Ok(())
                },
            )
            .await
            .unwrap();
    }
    let updates = store.load_updates().await.unwrap();
    assert_eq!(updates.len(), 5);
    // Sequence strictly increases — the replay order contract.
    assert!(updates.windows(2).all(|w| w[0].seq < w[1].seq));
    // Replaying through a fresh service yields identical state.
    let before = service.doc().get_deep_value();
    drop(service);
    let reopened = DocService::open(store).await.unwrap();
    assert_eq!(reopened.doc().get_deep_value(), before);
}

#[tokio::test]
async fn recovery_required_is_sticky_and_leaves_the_log_readable() {
    // The failed-rewind state a double persist/replay failure sets (sticky
    // marker in doc.rs, round: CodeRabbit Major): once set, no further
    // commit may mutate the live doc, attempts do not clear the flag, and
    // the log reads HTTP answers from stay exact. Only restart recovers
    // (boot replays from the log).
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    let service = DocService::open(store.clone()).await.unwrap();
    service
        .commit_with(prompt(None, "healthy"), |doc, id| {
            place(doc, &id.to_string(), None)
        })
        .await
        .unwrap();
    assert!(!service.recovery_required());

    service.set_recovery_required();
    let err = service
        .commit_with(prompt(None, "blocked"), |doc, id| {
            place(doc, &id.to_string(), None)
        })
        .await
        .unwrap_err();
    assert!(err.to_string().contains("recovery required"), "{err}");

    // Repeated attempts stay refused; the state is sticky, not one-shot.
    assert!(service.recovery_required());
    assert!(
        service
            .commit_with(prompt(None, "still blocked"), |_, _| Ok(()))
            .await
            .is_err()
    );
    assert!(service.recovery_required());
    // The log (the authority restarts replay from) is untouched by the
    // refused attempts.
    let history = store.history().await.unwrap();
    assert_eq!(history.len(), 1);

    // Recovery IS restart: a fresh service on the same log serves commits.
    drop(service);
    let reopened = DocService::open(store.clone()).await.unwrap();
    assert!(!reopened.recovery_required());
    reopened
        .commit_with(prompt(None, "after restart"), |doc, id| {
            place(doc, &id.to_string(), None)
        })
        .await
        .unwrap();
    assert_eq!(store.history().await.unwrap().len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn a_join_queued_behind_the_commits_guard_refuses_after_the_flag_flips() {
    // The CodeRabbit-reopened race: an entry check BEFORE the guard is
    // racy by construction — a commit failing its rewind sets the recovery
    // flag UNDER the guard, exactly while a joiner waits to acquire it, and
    // the joiner must then refuse rather than export a doc that may hold
    // placements no row backs. Pinned here as the exact sequence: the flag
    // flips while the joiner is provably queued on the guard.
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;
    let service = Arc::new(DocService::open(store.clone()).await.unwrap());
    service
        .commit_with(prompt(None, "healthy"), |doc, id| {
            place(doc, &id.to_string(), None)
        })
        .await
        .unwrap();

    // Positive control: a join on the healthy doc succeeds (so the refusal
    // below cannot pass by being unconditional).
    let fresh = loro::LoroDoc::new();
    let vv = fresh
        .frontiers_to_vv(&fresh.state_frontiers())
        .unwrap_or_default();
    assert!(service.join_snapshot(&vv).await.is_ok());

    // The committer parks INSIDE `place` — which runs with the commits
    // guard held — so the guard is provably busy from `started` onward.
    let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let flag_svc = service.clone();
    let committer = tokio::spawn(async move {
        flag_svc
            .clone()
            .commit_with(prompt(None, "failing"), move |doc, id| {
                place(doc, &id.to_string(), None)?;
                started_tx.send(()).unwrap();
                // Park until released; flip the flag exactly where the
                // double-failure unwind does it: under the guard, before
                // releasing it.
                let _ = release_rx.recv();
                flag_svc.set_recovery_required();
                Ok(())
            })
            .await
    });
    started_rx.recv().unwrap(); // guard held from here on

    // The join future is driven by THIS task and polled with a noop waker:
    // its first poll must park — the only await point inside `join_snapshot`
    // is the commits guard — so `Pending` proves the joiner waits ON THE
    // GUARD before the flag flips. No sleeps, no inferred scheduling.
    use std::future::Future;
    let peer = loro::LoroDoc::new();
    let peer_vv = peer
        .frontiers_to_vv(&peer.state_frontiers())
        .unwrap_or_default();
    let join_fut = service.join_snapshot(&peer_vv);
    let mut join_fut = std::pin::pin!(join_fut);
    let waker = futures_util::task::noop_waker();
    let mut cx = std::task::Context::from_waker(&waker);
    assert!(
        matches!(join_fut.as_mut().poll(&mut cx), std::task::Poll::Pending),
        "joiner must be parked on the commits guard while the committer holds it"
    );

    // Queued-before-the-flip is now proven, not timed: release the
    // committer — the flag flips under the guard, then the guard frees.
    drop(release_tx);
    committer.await.unwrap().unwrap(); // emulated commit lands; guard free

    // Drive it to completion: it must resolve as the refusal. An
    // entry-check-only implementation serves the healthy doc right here.
    let joined = match join_fut.as_mut().poll(&mut cx) {
        std::task::Poll::Ready(r) => r,
        std::task::Poll::Pending => panic!("join must resolve once the guard is released"),
    };
    assert!(
        matches!(joined, Err(server::doc::JoinError::RecoveryRequired)),
        "a join queued while the flag flipped under the guard must be refused, not served the doc"
    );
    assert!(service.recovery_required());
}
