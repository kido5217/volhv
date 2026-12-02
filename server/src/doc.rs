//! Loro doc service (walking-skeleton design D3 + D6).
//!
//! The server owns the only writable `LoroDoc`. Every commit is the same
//! three-step sequence: produce the placement update by mutating the live
//! doc (captured through `subscribe_local_update`), write block + update
//! BLOBs in one SQL transaction, then — and only then — publish the update
//! bytes on the fan-out channel. Replicas therefore never observe an
//! update whose block has not committed; a failed transaction rewinds the
//! live doc to the persisted state by replay, so the in-memory doc is
//! always a function of the durable log alone.
//!
//! Mid-stream turn text rides the same channel as `Ephemeral` frames through
//! an `EphemeralStore` (60 s TTL): ONE ordered broadcast so a commit's
//! `Update` and its turn-key removal can never reach a peer out of order —
//! the broadcast-before-clear invariant lives in the channel, not in
//! caller discipline. Ephemeral bytes are never persisted anywhere.

use crate::store::{Block, BlockDraft, BlockStore, StoreError};
use loro::awareness::EphemeralStore;
use loro::{LoroDoc, LoroError, Subscription};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;

/// Raw binary payload shared by both frame kinds.
pub type FrameBytes = Arc<[u8]>;

/// Fan-out frame kinds: `Update` carries Loro update export bytes,
/// `Ephemeral` carries EphemeralStore encode (delta) bytes. The WS layer
/// maps them to D6 tags `0x02`/`0x03`; nothing else may inject frames.
#[derive(Debug, Clone)]
pub enum SyncFrame {
    Update(FrameBytes),
    Ephemeral(FrameBytes),
    /// D6 code-3 signal: the turn for this prompt-block id failed. The WS
    /// layer renders it as an `err` frame to every peer — unlike codes 1–2
    /// it is a broadcast, not a close.
    TurnFailure {
        prompt_id: String,
    },
}

/// Turn-text ephemeral keys live under this prefix (design D6): a turn's
/// key is `turn:<prompt-block-id>`, value = cumulative streamed text.
pub const TURN_KEY_PREFIX: &str = "turn:";

/// Ephemeral entry TTL (design D3): generous vs. real generation latency;
/// removal on commit/abort is prompt, TTL is only the backstop.
pub const EPHEMERAL_TTL_MS: i64 = 60_000;

/// Sweep period for `remove_outdated` (Rust has no auto-expiry timer).
const SWEEP_PERIOD: Duration = Duration::from_secs(1);

/// How many recent code-3 failures a join replays (see
/// `DocService::replayable_failures`): bounded memory and bounded per-join
/// cost; the client's committed-child suppression handles older history.
const RECENT_FAILURES_CAP: usize = 32;

use std::time::Duration;

/// Broadcast queue depth per peer: the skeleton's commit rate is a person
/// typing plus ~100 ms-batched token frames; a consumer that falls this far
/// behind is dead weight and gets disconnected (spec: lagged consumers
/// disconnect, never block fan-out).
const BROADCAST_CAPACITY: usize = 256;

pub struct DocService {
    store: Arc<BlockStore>,
    /// Serializes whole commits (mutate → persist → publish). Async mutex:
    /// the critical section spans the DB transaction.
    commits: tokio::sync::Mutex<()>,
    /// Swap-able handle: a failed persist reloads the doc from the log
    /// (see `commit_with`'s rollback note).
    doc: Mutex<LoroDoc>,
    /// Bytes captured by the local-update subscription between the `drain`
    /// at commit start and the `drain` after the mutation.
    captured: Arc<Mutex<Vec<Vec<u8>>>>,
    /// Kept alive for the service's life: dropping the Subscription
    /// unsubscribes the capture sink.
    _capture: Mutex<Option<Subscription>>,
    /// Mid-stream turn text (design D3/D6). Lives only in memory: ephemeral
    /// bytes never touch SQLite, the doc, or the update log.
    ephemeral: EphemeralStore,
    /// Kept alive for the service's life: forwards every locally-encoded
    /// ephemeral delta (sets, deletes) onto the fan-out.
    _ephemeral_sub: Subscription,
    /// Kept alive for the service's life: the sweeper's removal events fire
    /// on the EVENT subscriber, not the local-update encoder (vendored
    /// awareness.rs: `remove_outdated` notifies `subscribers` only) — this
    /// adapter replays each timed-out key as an explicit delete, which
    /// encodes the tombstone delta peers need to stop rendering the turn.
    _ephemeral_events: Subscription,
    fanout: broadcast::Sender<SyncFrame>,
    /// Coalescing window for `batch_set` (design D3: ~100 ms batches): a
    /// burst of token chunks becomes ONE set per key per flush tick.
    pending: Mutex<HashMap<String, String>>,
    /// Wall-clock millisecond of each key's most recent flush. Exists for
    /// the same-millisecond LWW guard in `end_turn` — see there.
    last_flush_ms: Mutex<HashMap<String, u64>>,
    /// Sticky fatal marker for a failed rewind: set when a speculative doc
    /// mutation cannot be undone because replaying the persisted log failed
    /// too (the double-failure path in `commit_with`). From then on the live
    /// doc may carry placements whose block rows never committed, so commits
    /// and new joins stay blocked for the life of the process — the log is
    /// the authority, and a restart replays from it.
    recovery_required: AtomicBool,
    /// Recent code-3 turn failures (oldest at the front, deduplicated).
    /// The live broadcast reaches only then-connected peers, and the join
    /// ephemeral snapshot carries LIVE keys only — so a peer reconnecting
    /// after a gap could otherwise render a dead turn as streaming with
    /// no path to learn the failure (round-10 finding).
    recent_failures: Mutex<VecDeque<String>>,
}

impl DocService {
    /// Boot a service from the store: replay every persisted update, in
    /// sequence order, into a fresh document before serving. Production
    /// parameters: 60 s ephemeral TTL, 1 s sweep.
    pub async fn open(store: Arc<BlockStore>) -> Result<Self, StoreError> {
        Self::open_with(store, EPHEMERAL_TTL_MS, Some(SWEEP_PERIOD)).await
    }

    /// `open` with explicit ephemeral timing — the test seam for the
    /// sweeper's periodic-task proof (task 5.1). `sweep = None` disables
    /// the background task.
    pub async fn open_with(
        store: Arc<BlockStore>,
        ttl_ms: i64,
        sweep: Option<Duration>,
    ) -> Result<Self, StoreError> {
        let captured: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
        let (doc, capture) = Self::boot(&store, &captured).await?;
        let fanout = broadcast::channel::<SyncFrame>(BROADCAST_CAPACITY).0;
        let ephemeral = EphemeralStore::new(ttl_ms);
        // Local ephemeral encodes (set/delete/sweep) fan out live. The
        // callback must not block: it only clones bytes into the channel.
        let sender = fanout.clone();
        let ephemeral_sub = ephemeral.subscribe_local_updates(Box::new(move |bytes| {
            let _ = sender.send(SyncFrame::Ephemeral(Arc::from(bytes.as_slice())));
            true
        }));
        let events_store = ephemeral.clone();
        let ephemeral_events = ephemeral.subscribe(Box::new(move |ev| {
            if ev.by == loro::awareness::EphemeralEventTrigger::Timeout {
                for key in ev.removed.iter() {
                    // Re-delete the purged key: `_set_local_state(None)`
                    // fans the tombstone out through the local subscription.
                    events_store.delete(key);
                }
            }
            true
        }));
        if let Some(period) = sweep {
            let store = ephemeral.clone();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(period);
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    tick.tick().await;
                    // Purges expired keys; removals fan out through the
                    // subscription installed above (peers stop seeing a dead
                    // turn's text without any extra plumbing).
                    store.remove_outdated();
                }
            });
        }
        Ok(Self {
            store,
            commits: tokio::sync::Mutex::new(()),
            doc: Mutex::new(doc),
            captured,
            _capture: Mutex::new(Some(capture)),
            ephemeral,
            _ephemeral_sub: ephemeral_sub,
            _ephemeral_events: ephemeral_events,
            fanout,
            pending: Mutex::new(HashMap::new()),
            last_flush_ms: Mutex::new(HashMap::new()),
            recovery_required: AtomicBool::new(false),
            recent_failures: Mutex::new(VecDeque::new()),
        })
    }

    /// Fresh doc + captured replay on the caller's capture sink, with the
    /// subscription installed AFTER the replay so boot replay never echoes
    /// into it. The sink is an input (never a fresh Arc): the service's
    /// `captured` field and the subscription must point at the SAME
    /// allocation for the whole service life — a reload that re-pointed one
    /// side would silently zero every later capture.
    async fn boot(
        store: &BlockStore,
        captured: &Arc<Mutex<Vec<Vec<u8>>>>,
    ) -> Result<(LoroDoc, Subscription), StoreError> {
        let doc = LoroDoc::new();
        replay_updates(&doc, store).await?;
        let sink = captured.clone();
        let sub = doc.subscribe_local_update(Box::new(move |bytes| {
            sink.lock().unwrap().push(bytes.clone());
            true
        }));
        Ok((doc, sub))
    }

    /// Commit point (design D3): mutate → transactional persist → publish.
    ///
    /// `place` carries the caller's placement opinion for this block (branch
    /// ordering entries — content NEVER rides the doc, it lives in the block
    /// row). The mutation lands on the live doc before the transaction
    /// because the update BYTES are what the transaction must contain — but
    /// nothing becomes visible (no broadcast) until after commit. On persist
    /// failure the live doc is reloaded from the persisted log, so the
    /// speculative mutation is unwound exactly, not approximately.
    pub async fn commit_with(
        &self,
        draft: BlockDraft,
        place: impl FnOnce(&LoroDoc, &crate::store::BlockId) -> Result<(), LoroError>,
    ) -> Result<Block, StoreError> {
        let _guard = self.commits.lock().await;
        self.recovery_ok()?;
        // Mint + validate first: `place` must reference the id, and a bad
        // payload fails here with the doc untouched (no rewind needed).
        let block = self.store.prepare(&draft)?;
        // Take the subscription's current capture window: the doc handle is
        // shared, and anything else writing here would be a bug — the drain
        // makes that bug loud (bytes we did not author would be persisted
        // with this block, and the restart test would not converge).
        self.captured.lock().unwrap().clear();
        let doc = self.doc.lock().unwrap().clone();
        if let Err(e) = place(&doc, &block.id) {
            // Nothing was written; rewind the doc to the log's state. If the
            // rewind itself fails, the doc is untrusted from here on.
            if let Err(r) = self.reload_locked().await {
                self.set_recovery_required();
                return Err(StoreError::Document(format!(
                    "placement failed ({e}) and the doc could not be rewound ({r}): \
                     recovery required, restart the server"
                )));
            }
            return Err(StoreError::Document(e.to_string()));
        }
        // Flush the placement ops into ONE committed local update, delivered
        // synchronously to the capture subscription. Verified against the
        // vendored 1.19.1/1.19.2 sources: the Rust facade has no auto-commit,
        // and implicit per-op commits do NOT emit `subscribe_local_update`
        // (server/tests/loro_commit_semantics.rs) — the explicit commit is
        // load-bearing.
        doc.commit();
        let updates = std::mem::take(&mut *self.captured.lock().unwrap());
        if let Err(e) = self.store.commit_prepared(&block, &updates).await {
            // Speculative mutation must not outlive its row. If the rewind
            // fails too, the live doc keeps placements no row backs — block
            // every further doc-facing operation until restart.
            if let Err(r) = self.reload_locked().await {
                self.set_recovery_required();
                return Err(StoreError::Document(format!(
                    "commit failed ({e}) and the doc could not be rewound ({r}): \
                     recovery required, restart the server"
                )));
            }
            return Err(e);
        }
        for bytes in updates {
            // Receiver count 0 is fine (nobody connected yet); the send
            // itself cannot fail for another reason.
            let _ = self.fanout.send(SyncFrame::Update(Arc::from(bytes)));
        }
        Ok(block)
    }

    // ---- recovery-required state (failed rewind) ----

    /// Entry check for the commit path — see the `recovery_required` field.
    fn recovery_ok(&self) -> Result<(), StoreError> {
        if self.recovery_required.load(Ordering::SeqCst) {
            return Err(StoreError::Document(
                "recovery required: the live doc may carry unpersisted placements; \
                 restart the server"
                    .into(),
            ));
        }
        Ok(())
    }

    /// True while doc-facing operations are blocked (failed rewind, or set
    /// deliberately). The WS join path checks this BEFORE `join_snapshot` so
    /// a poisoned doc is never exported to a peer.
    pub fn recovery_required(&self) -> bool {
        self.recovery_required.load(Ordering::SeqCst)
    }

    /// Test seam (and operator kill switch): force the sticky state that a
    /// failed rewind sets, to exercise the commit/join block.
    pub fn set_recovery_required(&self) {
        self.recovery_required.store(true, Ordering::SeqCst);
    }

    // ---- ephemeral turn channel (design D3/D6, tasks 5.2–5.3) ----

    /// Queue cumulative turn text for `turn:<prompt-id>`. Only the newest
    /// value per key survives until the next flush (token chunks coalesce);
    /// the turn driver calls `flush_ephemeral` on its ~100 ms tick.
    pub fn batch_turn_text(&self, prompt_id: &str, cumulative: &str) {
        self.pending.lock().unwrap().insert(
            format!("{TURN_KEY_PREFIX}{prompt_id}"),
            cumulative.to_string(),
        );
    }

    /// Apply the coalesced window: one `set` per dirty key, each fanning out
    /// a delta through the ephemeral subscription. A key made dirty and
    /// cleared again within one window encodes exactly once.
    pub fn flush_ephemeral(&self) {
        let dirty = std::mem::take(&mut *self.pending.lock().unwrap());
        if dirty.is_empty() {
            return;
        }
        let now = now_ms();
        for (key, value) in dirty {
            self.ephemeral.set(&key, value);
            self.last_flush_ms.lock().unwrap().insert(key, now);
        }
    }

    /// End a turn's ephemeral presence NOW (commit or abort path): the
    /// batched window for the key is dropped — a cleared turn must not be
    /// resurrected by a late flush — and the delete fans out as a removal
    /// delta. Callers order this AFTER the turn's `Update` frames have been
    /// committed+published (D3: broadcast-before-clear; both kinds share one
    /// ordered channel, so send order is arrival order per peer).
    pub fn end_turn(&self, prompt_id: &str) {
        let key = format!("{TURN_KEY_PREFIX}{prompt_id}");
        self.pending.lock().unwrap().remove(&key);
        self.ephemeral.delete(&key);
        // Same-millisecond LWW guard. loro-internal 1.19.2 awareness.rs:
        // `apply()` ignores an incoming state whose timestamp is <= the
        // stored one, and `_set_local_state` stamps a raw wall-clock ms with
        // no uniqueness bump — so a DELETE sharing its millisecond with the
        // key's last SET is SILENTLY DROPPED by every live peer, which then
        // renders the dead turn until the TTL backstop (a real collision
        // surfaced as the intermittent ws_sync mid-stream test failure).
        // When the recorded flush ms could share the delete's millisecond,
        // re-delete just past the next ms boundary: the retry's strictly
        // larger timestamp always wins LWW, turn keys are never reused so a
        // redundant tombstone is inert, and the ±1 comparison is deliberately
        // inclusive — a spurious retry costs one frame, a missed retry is a
        // 60 s stale card. Outside a tokio runtime (tests that drive the
        // service synchronously) the retry is skipped: no fan-out exists
        // there to go stale anyway.
        let deleted_ms = now_ms();
        let may_tie = self
            .last_flush_ms
            .lock()
            .unwrap()
            .remove(&key)
            .is_some_and(|set_ms| deleted_ms.saturating_sub(set_ms) <= 1);
        if may_tie && let Ok(handle) = tokio::runtime::Handle::try_current() {
            let eph = self.ephemeral.clone();
            handle.spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
                eph.delete(&key);
            });
        }
    }

    /// Snapshot of all live ephemeral entries (D6: sent to a peer at join so
    /// a mid-stream joiner recovers the partial text). `None` when nothing
    /// is in flight — no frame, no apply cost for the common idle join.
    pub fn ephemeral_snapshot(&self) -> Option<Vec<u8>> {
        if self.ephemeral.keys().is_empty() {
            None
        } else {
            Some(self.ephemeral.encode_all())
        }
    }

    /// Current value of a turn key (test/recovery introspection).
    pub fn turn_text(&self, prompt_id: &str) -> Option<String> {
        self.ephemeral
            .get(&format!("{TURN_KEY_PREFIX}{prompt_id}"))
            .and_then(|v| match v {
                loro::LoroValue::String(s) => Some(s.to_string()),
                _ => None,
            })
    }

    /// Rebuild the live doc from the persisted log while holding the commits
    /// guard, re-installing the capture subscription on the fresh handle.
    async fn reload_locked(&self) -> Result<(), StoreError> {
        let (doc, capture) = Self::boot(&self.store, &self.captured).await?;
        *self.doc.lock().unwrap() = doc;
        // Unsubscribe the discarded handle only AFTER the replacement is
        // installed: one sink, never zero subscribers in the window.
        if let Some(old) = self._capture.lock().unwrap().replace(capture) {
            old.unsubscribe();
        }
        // Start the new window empty — the reload replay must never leak
        // bytes into a later commit's capture.
        self.captured.lock().unwrap().clear();
        Ok(())
    }

    /// Broadcast the D6 code-3 turn-failure signal (reason = prompt block
    /// id) to every connected peer. Ordering with the turn's ephemeral clear
    /// is the caller's: clear first, then fail — peers must never see a
    /// failure for a key that is still growing.
    pub fn broadcast_turn_failure(&self, prompt_id: &str) {
        // Record BEFORE the live send: a peer joining between this failure
        // and any later one must replay it too (the client's code-3
        // handler is idempotent, so double delivery costs nothing).
        {
            let mut failures = self.recent_failures.lock().unwrap();
            if !failures.iter().any(|p| p == prompt_id) {
                failures.push_back(prompt_id.to_string());
                while failures.len() > RECENT_FAILURES_CAP {
                    failures.pop_front();
                }
            }
        }
        let _ = self.fanout.send(SyncFrame::TurnFailure {
            prompt_id: prompt_id.to_string(),
        });
    }

    /// The replayable recent failures in occurrence order (design D6
    /// code-3, reason = prompt id), joined per `run_peer`: closes the
    /// gap-failure blind spot for reconnecting replicas.
    pub fn replayable_failures(&self) -> Vec<String> {
        self.recent_failures
            .lock()
            .unwrap()
            .iter()
            .cloned()
            .collect()
    }

    /// A receiver for live sync frames. Prefer [`Self::join_snapshot`] for
    /// peers (design D1: the subscription must register BEFORE the catch-up
    /// export is composed — this raw form exists for tests and the writer
    /// task that already holds a registered receiver).
    pub fn subscribe_frames(&self) -> broadcast::Receiver<SyncFrame> {
        self.fanout.subscribe()
    }

    /// Atomic WS join (design D1 + D3): registers the live subscription
    /// FIRST, then composes the ephemeral snapshot and the catch-up export
    /// while holding the commits guard — commits fan out only under that
    /// guard, so the export can neither MISS a commit the subscription
    /// already carries, nor expose a placement from a transaction that can
    /// still roll back. The receiver may already buffer frames newer than
    /// the export; import is idempotent-convergent and ephemeral entries
    /// are re-emitted LWW, so overlap is a no-op in both directions.
    ///
    /// The recovery flag is checked INSIDE the guard, not only by the
    /// caller: a commit can fail its rewind and set the flag while a join
    /// waits for this very guard, so the entry check upstream is racy by
    /// construction. Under the guard, flag-false proves no double-failure
    /// commit is live — the flag is only ever set while holding it.
    pub async fn join_snapshot(
        &self,
        peer_vv: &loro::VersionVector,
    ) -> Result<(broadcast::Receiver<SyncFrame>, Option<Vec<u8>>, Vec<u8>), JoinError> {
        let live = self.subscribe_frames();
        let _guard = self.commits.lock().await;
        if self.recovery_required() {
            return Err(JoinError::RecoveryRequired);
        }
        let ephemeral = self.ephemeral_snapshot();
        let catch_up = self
            .doc()
            .export(loro::ExportMode::updates(peer_vv))
            .map_err(JoinError::Export)?;
        Ok((live, ephemeral, catch_up))
    }

    /// Live doc handle for read-only inspection (tests, status surfaces).
    /// Writers go through `commit_with` — never mutate this handle directly.
    pub fn doc(&self) -> LoroDoc {
        self.doc.lock().unwrap().clone()
    }
    /// Encoded state frontiers of the live doc — the restart-convergence
    /// witness used by the boot test.
    pub fn state_frontiers(&self) -> Vec<u8> {
        self.doc().state_frontiers().encode()
    }
}

/// Why [`DocService::join_snapshot`] refused a join. The distinction is
/// wire-visible: recovery is a terminal server state (restart required),
/// an export failure is this peer's version vector being garbage.
#[derive(Debug)]
pub enum JoinError {
    /// The doc surface is frozen pending restart — never export from it.
    RecoveryRequired,
    /// The catch-up export failed against the declared version vector.
    Export(loro::LoroEncodeError),
}

impl std::fmt::Display for JoinError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RecoveryRequired => write!(f, "recovery required, restart the server"),
            Self::Export(e) => write!(f, "catch-up export failed: {e}"),
        }
    }
}

impl std::error::Error for JoinError {}

/// Boot replay: import every persisted update in sequence order.
///
/// REPLAY DEBT (design Risks, task 3.4): this replays the FULL log on every
/// boot — unbounded growth, acceptable at skeleton scale only. The compaction
/// path (re-export a snapshot, truncate old rows) is deliberately NOT taken
/// now: the shallow-snapshot route has a known upstream wasm trap bug
/// (loro-dev/loro#1361-D per the design's Risks section), and a shallow
/// cutoff also breaks sync with any pre-cutoff peer. Tolerable while browsers
/// are disposable replicas; a future change owns the snapshot-and-prune.
async fn replay_updates(doc: &LoroDoc, store: &BlockStore) -> Result<(), StoreError> {
    for update in store.load_updates().await? {
        doc.import(&update.payload)
            .map_err(|e| StoreError::Document(e.to_string()))?;
    }
    Ok(())
}

/// Wall-clock ms since the epoch — the same quantity (and clock source class)
/// loro-internal awareness stamps on entries and tombstones; `end_turn` uses
/// it to judge a possible same-millisecond tie with the key's last flush.
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default()
}
