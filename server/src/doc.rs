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
use loro::event::DiffEvent;
use loro::{LoroDoc, LoroError, LoroValue, Subscription};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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
    /// `[projects] roots` from settings (sessions change D1/D3): the
    /// opinion lane's path validator admits only continuations of these.
    /// Immutable after construction — settings resolve once at boot.
    project_roots: Vec<std::path::PathBuf>,
    /// Admission sequence for opinion-lane frames: [`DocService::opinion_arrived`]
    /// claims the next number, and [`DocService::join_snapshot`] reads the
    /// counter as its drain watermark — admissions claimed before the
    /// watermark are drained; admissions after it ride live delivery to the
    /// already-registered subscriber and never block a join (thread 746,
    /// PR #21 round 19).
    opinion_seq: Arc<AtomicU64>,
    /// Admissions completed out of order: finished seqs below the
    /// completion floor are removed as the floor advances past them.
    opinion_completed: Arc<Mutex<BTreeSet<u64>>>,
    /// Completion floor: every admission with seq below it has finished.
    opinion_floor: Arc<AtomicU64>,
    /// Notified whenever the completion floor advances.
    opinion_idle: Arc<tokio::sync::Notify>,
    /// Clock the WS reader's opinion-rate accounting reads (see
    /// [`DocService::opinion_now`]). System clock in production; tests
    /// install a manual one so burst boundaries are structural rather
    /// than latency-dependent (PR #21 round 19).
    opinion_clock: Arc<dyn (Fn() -> std::time::Instant) + Send + Sync>,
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
            project_roots: Vec::new(),
            opinion_seq: Arc::new(AtomicU64::new(0)),
            opinion_completed: Arc::new(Mutex::new(BTreeSet::new())),
            opinion_floor: Arc::new(AtomicU64::new(0)),
            opinion_idle: Arc::new(tokio::sync::Notify::new()),
            opinion_clock: Arc::new(std::time::Instant::now),
        })
    }

    /// Attach the `[projects] roots` the opinion lane validates against
    /// (sessions change D1/D3). Construction-time API: call once at boot,
    /// before the service is shared (serve does); a late call simply
    /// swaps the list the next schema pass reads.
    pub fn with_project_roots(&mut self, roots: Vec<std::path::PathBuf>) {
        self.project_roots = roots;
    }

    /// The reader clock for opinion-rate accounting. Every use site
    /// reads it through here — never `Instant::now()` directly — so a
    /// test can install a manual clock and make the burst/refill
    /// boundary exact. Test seam only; production never calls the
    /// setter, leaving the system clock.
    pub fn opinion_now(&self) -> std::time::Instant {
        (self.opinion_clock)()
    }

    /// Construction-time swap of the reader clock (see
    /// [`DocService::opinion_now`]).
    pub fn with_opinion_clock(
        &mut self,
        clock: Arc<dyn (Fn() -> std::time::Instant) + Send + Sync>,
    ) {
        self.opinion_clock = clock;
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

    // ---- opinion write-back lane (sessions change D2/D3) ----

    /// Validate one peer-sent `0x02` frame as a candidate opinion update.
    /// The gate judges the **import outcome observed on a fork** of the live
    /// doc, never the live doc itself (#475): a touch-only prefilter would
    /// pass a frame whose BLOB later replays corruption into every replica.
    ///
    /// Ordering (design D2/D3):
    /// 1. recovery entry check — while the doc requires recovery every frame
    ///    severs before any fork work (spec: recovery precedes every other
    ///    lane outcome; no inert drop, no error frame);
    /// 2. fork + `import_batch_detailed` observing touched container
    ///    IDENTITIES (name + kind, from the diff events) — import failure,
    ///    leftover pending ops, or rolled-back ops ⇒ `Sever`; a touched
    ///    container off the allow-list (mixed included), a mapped name
    ///    whose KIND is wrong, or any non-root (child) container touch ⇒
    ///    `Sever`. Zero-apply frames are NOT decided here: the guard-held
    ///    recheck in [`Self::commit_opinion`] judges “fully known” against
    ///    CURRENT live state (the prefilter fork's view can be stale), and
    ///    even a benign resend re-runs the schema pass.
    ///
    /// This is the transport/container PREFILTER only (#476): it holds no
    /// guard and runs no state-dependent schema checks. Those live in
    /// [`Self::commit_opinion`], under the same guard as the commit — a
    /// `Clean` verdict here is provisional until that re-validates against
    /// current live state, which is what makes two concurrent same-path
    /// creates impossible to both pass (D3).
    pub async fn validate_opinion_frame(&self, bytes: &[u8]) -> OpinionVerdict {
        // Size bound FIRST (task 2.1): an oversized frame never buys a
        // fork or an O(n) doc clone — bound breach is a protocol violation.
        if bytes.len() > OPINION_FRAME_MAX {
            return OpinionVerdict::Sever(format!(
                "opinion frame of {} bytes exceeds the {OPINION_FRAME_MAX} bound",
                bytes.len()
            ));
        }
        if self.recovery_required() {
            return OpinionVerdict::Sever(
                "opinion frame refused: server needs recovery, restart required".into(),
            );
        }
        // Transport prefilter on a fork: the live doc's subscriptions are
        // untouched, and the fork carries no local-update sink — so the
        // import never encodes update bytes (the zero-skip in txn.rs) while
        // the root subscription still observes touched containers.
        let fork = self.doc().fork();
        let observed = match import_observing_roots(&fork, bytes) {
            Ok(o) => o,
            Err(e) => {
                return OpinionVerdict::Sever(format!("opinion update failed to import: {e}"));
            }
        };
        let detail = observed.detail;
        if let Some(e) = &detail.rollback_error {
            return OpinionVerdict::Sever(format!("opinion update imported rolled-back: {e}"));
        }
        // Per-blob failures the batch call swallowed (import_batch_detailed
        // returns Ok even when a blob failed on its own).
        for blob in &detail.blobs {
            if let loro::ImportBlobOutcome::Failed(e) = blob {
                return OpinionVerdict::Sever(format!("opinion update blob failed: {e}"));
            }
        }
        if detail.status.pending.is_some() {
            return OpinionVerdict::Sever(
                "opinion update left operations pending on missing dependencies".into(),
            );
        }
        if observed.nested {
            return OpinionVerdict::Sever(
                "update touches a nested container; the opinion lane addresses root containers only"
                    .into(),
            );
        }
        // Applied ops with NO visible change are legitimate lane traffic:
        // a concurrent rename that loses the map merge records its op,
        // emits no diff, and changes no value (spec: a fully-applied,
        // container-clean update proceeds to schema validation — and it
        // MUST persist, or the author's later frames pend on the dropped
        // ops). The crafted zero-effect shapes this admits — deletes of
        // nonexistent keys, sets equal to the MERGE TARGET — are
        // zero-effect against the state they merge into, yet the
        // recorded op keeps its (lamport, peer) fold rank exactly like
        // a mandated-persisted lane loser: a concurrent lower-ranked
        // write can lose to it. (An equal-value set against the AUTHOR's
        // own current value never reaches a frame at all: the facade's
        // insert skips it — txn.rs `skip_unchanged_map` returns Ok with
        // no op recorded, so there is nothing to rank.)
        // Crafted frames with real bite still sever on the visible
        // channels: every set+delete net-zero pair contains a visible
        // insertion (deletes emit no diff), root materialization changes
        // the inventory below, and wrong-kind twins surface as touched
        // identities.
        // Deep-value-changed roots must carry lane names — this is the
        // channel that sees what the diff channel cannot: deletions emit
        // no diff at all, and a materialized empty root changes the root
        // inventory without touching a value.
        for name in &observed.changed {
            if !matches!(
                name.as_str(),
                "projects" | "sessions" | "projects_order" | "sessions_order"
            ) {
                return OpinionVerdict::Sever(format!(
                    "update changes non-opinion container `{name}`"
                ));
            }
        }
        for (name, kind) in &observed.touched {
            // Names AND kinds re-checked from the import's own container
            // identities (D3): unmapped names are protocol violations
            // regardless of kind; a mapped name must carry its mapped
            // KIND — read from the event, because the deep value cannot
            // tell a MovableList from a plain List, and the accessor
            // probes would materialize the very root being inspected.
            let want = match name.as_str() {
                "projects" | "sessions" => loro::ContainerType::Map,
                "projects_order" | "sessions_order" => loro::ContainerType::MovableList,
                _ => {
                    return OpinionVerdict::Sever(format!(
                        "update touches non-opinion container `{name}`"
                    ));
                }
            };
            if *kind != want {
                return OpinionVerdict::Sever(format!(
                    "container `{name}` has the wrong type for the opinion lane: found {}, required {}",
                    container_kind_name(*kind),
                    container_kind_name(want),
                ));
            }
        }
        OpinionVerdict::Clean
    }

    /// The guard-held commit half of the gate: re-observes EVERYTHING
    /// against current live state under the commits guard — import outcome
    /// on a fresh fork, container names AND types, then the state-dependent
    /// schema pass — before importing live, persisting block-less, and
    /// relaying (D2/D3: the loser of a same-path race re-runs the schema
    /// pass and sees the winner's entry). The relay echo back to the author
    /// IS the commit ack (D4). A persist failure unwinds exactly like
    /// [`Self::commit_with`]: reload from the authoritative log, sticky
    /// `recovery_required` if the reload itself fails (#345).
    ///
    /// Nothing trusted is carried across from the unlocked prefilter: D3
    /// requires the state-dependent checks to run in the same guard as the
    /// commit, and a frame judged against an older fork is stale by
    /// construction. `Ok(false)` means the frame's ops turned out fully
    /// known against live state (benign race with an identical update) —
    /// nothing persisted, nothing relayed, connection stays open.
    pub async fn commit_opinion(&self, payload: &[u8]) -> Result<bool, DocOpinionError> {
        let _guard = self.commits.lock().await;
        // Authoritative recovery re-check (the flag is only ever set while
        // holding this guard).
        if self.recovery_required() {
            return Err(DocOpinionError::Sever(
                "opinion frame refused: server needs recovery, restart required".into(),
            ));
        }
        // Re-import against the LIVE doc on a fresh fork of current state:
        // the outcome checks repeat here (live is the authority — a pending
        // op over live state is poison even if the earlier fork accepted),
        // then the state-dependent schema pass runs against live ⊕ frame.
        let live = self.doc();
        let recheck = live.fork();
        let observed = match import_observing_roots(&recheck, payload) {
            Ok(o) => o,
            Err(e) => {
                return Err(DocOpinionError::Sever(format!(
                    "opinion update failed to import: {e}"
                )));
            }
        };
        let detail = observed.detail;
        if let Some(e) = &detail.rollback_error {
            return Err(DocOpinionError::Sever(format!(
                "opinion update imported rolled-back: {e}"
            )));
        }
        for blob in &detail.blobs {
            match blob {
                loro::ImportBlobOutcome::Failed(e) => {
                    return Err(DocOpinionError::Sever(format!(
                        "opinion update blob failed: {e}"
                    )));
                }
                loro::ImportBlobOutcome::Imported(_) => {}
                loro::ImportBlobOutcome::RolledBack => {
                    return Err(DocOpinionError::Sever(
                        "opinion update imported rolled-back".into(),
                    ));
                }
            }
        }
        if detail.status.pending.is_some() {
            return Err(DocOpinionError::Sever(
                "opinion update left operations pending on missing dependencies".into(),
            ));
        }
        // Benign duplicate against LIVE state (spec: "Duplicate frame is
        // inert") — judged here, under the guard, never on the
        // prefilter's possibly-stale fork view. The verdict is not taken
        // yet: the container re-checks and the schema pass below run for
        // zero-apply frames too, so no unchecked shape reaches a decision
        // (and a fully-known frame still cannot smuggle a state-dependent
        // violation past the guard). The outcome returns after them.
        let zero_apply = detail.status.success.is_empty();
        // Container names AND kinds re-observed against CURRENT live
        // state: a frame judged against an older fork is stale by
        // construction (D3: everything state-dependent runs in the guard).
        if observed.nested {
            return Err(DocOpinionError::Sever(
                "update touches a nested container; the opinion lane addresses root containers only"
                    .into(),
            ));
        }
        // Zero-visible-change frames proceed like any applied frame (the
        // merge-loser witness: a rename absorbed by the winner's value is
        // valid traffic). The name/kind re-checks below judge the frame
        // against CURRENT live state — everything state-dependent runs in
        // the guard, and the schema pass accepts the absorbed write whose
        // final value the live doc already carries (unchanged, valid). If
        // this frame's ops turn out fully known, `zero_apply` returns it
        // inert as before; new-but-absorbed ops persist and relay, so the
        // author's causal chain never pends on a dropped frame.
        for name in &observed.changed {
            if !matches!(
                name.as_str(),
                "projects" | "sessions" | "projects_order" | "sessions_order"
            ) {
                return Err(DocOpinionError::Sever(format!(
                    "update changes non-opinion container `{name}`"
                )));
            }
        }
        for (name, kind) in &observed.touched {
            let want = match name.as_str() {
                "projects" | "sessions" => loro::ContainerType::Map,
                "projects_order" | "sessions_order" => loro::ContainerType::MovableList,
                _ => {
                    return Err(DocOpinionError::Sever(format!(
                        "update touches non-opinion container `{name}`"
                    )));
                }
            };
            if *kind != want {
                return Err(DocOpinionError::Sever(format!(
                    "container `{name}` has the wrong type for the opinion lane: found {}, required {}",
                    container_kind_name(*kind),
                    container_kind_name(want),
                )));
            }
        }
        // The schema pass runs for EVERY frame that reaches this point —
        // including one whose ops turn out fully known (zero-apply): its
        // bytes would otherwise reach the append-only log unchecked, and
        // the duplicate-resend fast path must not skip the state-dependent
        // verdicts either.
        if let Err(fault) =
            schema_pass(&live, &recheck, self.store.as_ref(), &self.project_roots).await
        {
            return Err(match fault {
                SchemaFault::Reject(reason) => DocOpinionError::Schema(reason),
                SchemaFault::StoreFault(reason) => DocOpinionError::Fault(reason),
            });
        }
        if zero_apply {
            // Nothing persisted, nothing relayed, connection stays open.
            return Ok(false);
        }
        // Apply to the live doc itself. The bytes to persist and relay are
        // the frame's OWN payload: in Loro an import is not a local change,
        // so the `subscribe_local_update` capture sink (the placement lane's
        // mechanism, where the server itself mutates the doc) records
        // nothing here — and must not. The pending and zero-op outcomes
        // were refused above, so this payload is exactly what applied; the
        // same BLOB replayed at boot reproduces the same ops in row order.
        match live.import(payload) {
            Ok(status) => {
                live.commit();
                if status.pending.is_some() {
                    return Err(DocOpinionError::Sever(
                        "live import left pending ops".into(),
                    ));
                }
            }
            Err(e) => {
                // The live doc may now hold partial state: rewind from the
                // authoritative log; a failed rewind is the sticky posture.
                if let Err(r) = self.reload_locked().await {
                    self.set_recovery_required();
                    return Err(DocOpinionError::Recovery(format!(
                        "opinion import failed ({e}) and the doc could not be rewound ({r}): \
                         recovery required, restart the server"
                    )));
                }
                return Err(DocOpinionError::Sever(format!(
                    "live opinion import failed: {e}"
                )));
            }
        }
        if let Err(e) = self
            .store
            .persist_opinion_updates(&[payload.to_vec()])
            .await
        {
            // The mutation must not outlive its rows — exact rewind like
            // `commit_with`; sticky if the rewind double-fails.
            if let Err(r) = self.reload_locked().await {
                self.set_recovery_required();
                return Err(DocOpinionError::Recovery(format!(
                    "opinion persist failed ({e}) and the doc could not be rewound ({r}): \
                     recovery required, restart the server"
                )));
            }
            return Err(DocOpinionError::Persist(e));
        }
        // The relay echo back to the author IS the commit ack (D4): the
        // fan-out reaches every peer including the submitting one.
        let _ = self
            .fanout
            .send(SyncFrame::Update(Arc::from(payload.to_vec())));
        Ok(true)
    }

    /// Full opinion-lane gate for one peer `0x02` frame — the single entry
    /// point `run_peer` calls. The two-step (unlocked fork prefilter, then
    /// the guard-held commit that REVALIDATES everything) means no verdict
    /// is ever stale at apply time: `commit_opinion` re-runs import
    /// outcome, container touches, and the schema pass against current live
    /// state under the commits guard, so a race that changes the doc between
    /// the steps can only turn `Clean` into `Schema`/`Sever`, never admit a
    /// frame the gate would now reject.
    pub async fn apply_opinion_frame(&self, bytes: &[u8]) -> OpinionVerdict {
        match self.validate_opinion_frame(bytes).await {
            OpinionVerdict::Clean => match self.commit_opinion(bytes).await {
                Ok(true) => OpinionVerdict::Applied,
                // Raced with an identical update: inert, connection kept.
                Ok(false) => OpinionVerdict::Inert,
                Err(DocOpinionError::Schema(reason)) => OpinionVerdict::Rejected(reason),
                Err(DocOpinionError::Sever(reason)) => OpinionVerdict::Sever(reason),
                // Store failure with the doc rewound clean: the frame is
                // the server's own fault, not the peer's protocol error —
                // the sync layer maps `Failed` to a code-2 sever (the
                // client's reconnect-resync-retry posture), so staged
                // ops survive and the frame may be resent.
                Err(DocOpinionError::Persist(e)) => {
                    OpinionVerdict::Failed(format!("opinion update could not be persisted: {e}"))
                }
                // Validation could not reach a verdict (store read down):
                // same server-fault posture as a persist failure — code 2,
                // never a code-4 that discards the client's staged work.
                Err(DocOpinionError::Fault(reason)) => OpinionVerdict::Failed(reason),
                Err(DocOpinionError::Recovery(reason)) => OpinionVerdict::Sever(reason),
            },
            other => other,
        }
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
        // The retry therefore fires whenever the key was flushed at all
        // since its last end: predicting a stamp collision from a
        // wall-clock delta is unsound (an NTP step between the two stamps
        // can manufacture or hide the tie), while turn keys are never
        // reused, so the retry's later tombstone is inert wherever the
        // first delete already won — a spurious retry costs one frame, a
        // missed retry is a 60 s stale card. Outside a tokio runtime (tests
        // that drive the service synchronously) the retry is skipped: no
        // fan-out exists there to go stale anyway.
        let was_flushed = self.last_flush_ms.lock().unwrap().remove(&key).is_some();
        if was_flushed && let Ok(handle) = tokio::runtime::Handle::try_current() {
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

    /// The configured `[projects] roots` the opinion lane validates against
    /// (sessions change D1/D3). Sourced once from settings at construction.
    pub fn project_roots(&self) -> &[std::path::PathBuf] {
        &self.project_roots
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

    /// Atomic WS join (design D1 + D3): reads the opinion drain
    /// watermark FIRST, registers the live subscription next, then
    /// composes the ephemeral snapshot and the catch-up export while
    /// holding the commits guard — commits fan out only under that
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
        // Catch-up completeness for the opinion lane (PR #21 round-10,
        // thread 746; bounded in round 19, boundary tightened in round
        // 20, thread 4843202405). A frame admitted over an already-dead
        // socket may sit between admission and relay — its commit
        // queued behind this join's guard section — and would then
        // reach the new subscriber only as a LIVE update while the
        // exported snapshot lacks it. Drain the admissions claimed
        // BEFORE the watermark first.
        //
        // Order (PR #21 round 21, thread 4845406522): read the
        // watermark FIRST, drain SECOND, and register the live
        // subscription only once the commits guard is held. The drain
        // waits ONLY for admissions that claimed their seq before this
        // join read its watermark — later admissions cannot delay
        // catch-up at all — and the receiver accrues unread frames
        // only across the snapshot compose and send, never across the
        // whole drain (a long drain under heavy fan-out — opinion
        // relays, plus the unguarded ephemeral ticks and turn
        // failures — can no longer lag the 256-slot receiver before it
        // ever starts reading).
        //
        // Completeness survives because every committed DOCUMENT-UPDATE
        // fan-out happens UNDER the commits guard (`commit_with` and
        // `commit_opinion` send inside their guard section). Ephemeral
        // ticks and turn-failure broadcasts publish UNGUARDED (round-22
        // correction, thread 4851141385) and are deliberately outside
        // this handoff's completeness claim: a joiner learns ephemeral
        // state from `ephemeral_snapshot` below (cumulative
        // `encode_all`, LWW-idempotent against a tick that raced the
        // snapshot) and turn failures from the recent-failure ring
        // replay in `run_peer`. For any commit C and this
        // join's guard section J: either C's guard section ends before
        // J begins — its effects are committed, hence inside the
        // export J takes under that same guard — or C broadcasts only
        // after J released the guard, which is after J subscribed. No
        // frame falls between the two delivery channels. An admission
        // before the watermark may already be committed or queued
        // behind this very guard: neither live delivery nor the export
        // could carry it in that second shape, so the drain waits for
        // its completion — a finite set, each completion advancing the
        // floor, so the drain always exits.
        let watermark = self.opinion_seq.load(Ordering::Acquire);
        loop {
            // A FRESH waiter each iteration: a `Notified` built once
            // outside the loop stays completed after the first wake,
            // so every later `enable()`/`await` pair would return
            // Ready immediately — a busy loop holding a runtime worker
            // while the opinion it waits for can never run.
            let idle = self.opinion_idle.notified();
            tokio::pin!(idle);
            // Register interest before reading the floor: a completion
            // that lands between the read and the await wakes this
            // (enabled) waiter instead of being lost.
            idle.as_mut().enable();
            if self.opinion_floor.load(Ordering::Acquire) >= watermark {
                break;
            }
            idle.as_mut().await;
        }
        let _guard = self.commits.lock().await;
        if self.recovery_required() {
            return Err(JoinError::RecoveryRequired);
        }
        // Registered under the guard, before the export (round 21,
        // thread 4845406522): see the ordering argument above — every
        // commit is either inside the export or reaches this receiver
        // live, and the unread window starts here instead of before
        // the drain.
        let live = self.subscribe_frames();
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

    /// Count an opinion-lane frame from the server reader's ADMISSION of
    /// it (the reader takes this synchronously when it pulls the frame
    /// off the socket, past the rate gate) until its gate sequence
    /// (validate → live import → persist → relay) finishes.
    /// [`DocService::join_snapshot`] drains the admissions claimed
    /// before its watermark, so an update admitted before a peer closed
    /// can never be absent from that peer's next join while still on
    /// its way to the doc (thread 746).
    ///
    /// The boundary is server admission, not wire arrival: a frame left
    /// unread in a half-closed socket's buffer is admitted only when its
    /// reader gets there — possibly after a replacement connection's
    /// join has already read its watermark — and then lands as a live
    /// update after that join's catch-up. The browser accounts for
    /// exactly that residual with its quiet-window ghosts
    /// (web/src/sync.ts, `ghostsSettled`: catch-up alone is NOT the
    /// proof of an old send's death; the grace window is).
    /// Public for the contract witness (`tests/opinion_writeback.rs`);
    /// production callers are the WS reader only.
    pub fn opinion_arrived(&self) -> OpinionInflight {
        let seq = self.opinion_seq.fetch_add(1, Ordering::Release);
        OpinionInflight {
            seq,
            completed: self.opinion_completed.clone(),
            floor: self.opinion_floor.clone(),
            idle: self.opinion_idle.clone(),
        }
    }
    /// Encoded state frontiers of the live doc — the restart-convergence
    /// witness used by the boot test.
    pub fn state_frontiers(&self) -> Vec<u8> {
        self.doc().state_frontiers().encode()
    }
}

/// RAII count for one in-flight opinion-lane frame — see
/// [`DocService::opinion_arrived`]. Dropping it (the gate sequence
/// finished, whatever the verdict) records the admission's completion,
/// advances the completion floor across its contiguous prefix, and wakes
/// any join waiting for that admission in the catch-up drain.
pub struct OpinionInflight {
    seq: u64,
    completed: Arc<Mutex<BTreeSet<u64>>>,
    floor: Arc<AtomicU64>,
    idle: Arc<tokio::sync::Notify>,
}

impl Drop for OpinionInflight {
    fn drop(&mut self) {
        // Completing out of order is normal (gate tails race each
        // other): park the seq, then advance the floor across the
        // contiguous prefix. Only a floor advance can change what a
        // waiting join is allowed to see, so only it notifies.
        let advanced = {
            let mut done = self.completed.lock().unwrap();
            done.insert(self.seq);
            let mut moved = false;
            while done.remove(&self.floor.load(Ordering::Acquire)) {
                self.floor.fetch_add(1, Ordering::Release);
                moved = true;
            }
            moved
        };
        if advanced {
            self.idle.notify_waiters();
        }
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

// ================= opinion write-back lane (sessions change D2/D3) =================
//
// The one lane where peer-sent `0x02` frames are accepted (they otherwise
// sever): the four client-writable root containers below, gated by the
// import outcome observed on a speculative fork, then by a schema pass
// under the commits guard. The gate judges the OUTCOME (#475) — a
// touch-only prefilter would let a corrupting BLOB into the append-only
// `loro_update` log, replaying corruption into every future replica.

/// The client-writable root containers (D2). Anything else a frame touches
/// — `blocks` placement above all — is a protocol violation: sever.
pub const OPINION_CONTAINERS: [&str; 4] =
    ["projects", "projects_order", "sessions", "sessions_order"];

/// Bound on one map VALUE's text (D2: map values are plain values; the
/// web-side codec writes titles/paths as plain values; a hand-authored
/// client may stuff 64 KiB per value; beyond this the frame is abuse).
const OPINION_ENTRY_MAX: usize = 64 * 1024;

/// Bound on entry count and order length (D3 bounds).
const OPINION_ENTRY_COUNT_MAX: usize = 10_000;

/// Bound on ONE peer opinion frame's wire bytes (task 2.1): checked before
/// any doc work. A legal create burst is KB-sized; 1 MiB is already two
/// orders of magnitude of headroom, and beyond it the frame is abuse.
const OPINION_FRAME_MAX: usize = 1024 * 1024;

/// Human name for a Loro container kind, for container-violation reason
/// strings. The lane's gate compares KINDS directly against
/// `loro::ContainerType` (the diff event's own identity field); this is
/// display only, never a match arm that could silently accept an unknown
/// kind.
fn container_kind_name(kind: loro::ContainerType) -> &'static str {
    match kind {
        loro::ContainerType::Map => "map",
        loro::ContainerType::MovableList => "movable list",
        loro::ContainerType::List => "list",
        loro::ContainerType::Tree => "tree",
        loro::ContainerType::Text => "text",
        _ => "other",
    }
}

/// Gate verdict for one peer frame. The fork prefilter emits `Clean` as a
/// PROVISIONAL pass; [`DocService::apply_opinion_frame`] re-runs everything
/// under the commits guard in [`DocService::commit_opinion`] (D3).
#[derive(Debug)]
pub enum OpinionVerdict {
    /// Every check passed; the commit step still revalidates.
    Clean,
    /// Schema violation (code-4 territory): reject the frame, keep the
    /// connection — only the reason text is the contract (D6).
    Rejected(String),
    /// Container violation or poison import outcome: sever, and the frame's
    /// bytes reach no update log and no peer (#475).
    Sever(String),
    /// Valid frame that applied zero ops (everything already known — a
    /// benign resend): dropped inertly, no persist, no relay, no close.
    /// Only the guard-held [`DocService::commit_opinion`] recheck mints
    /// this: at the unlocked prefilter a first copy still IN FLIGHT (live
    /// mutated, not yet durable) looks identical to a durable duplicate,
    /// and silence on its resend would strand that sender with no echo
    /// and no error if the first copy then fails and rewinds.
    Inert,
    /// Server-side fault after a passed gate (store persist failure with
    /// the doc rewound clean, or a store read failure before any
    /// mutation): nothing persisted or relayed; the frame may be retried.
    /// Maps to the one D6-admissible action that keeps the client's
    /// staged ops intact for retry (see [`OpinionVerdict::into_action`]).
    Failed(String),
    /// The frame was applied, persisted, and relayed (incl. the echo to
    /// the author — the commit ack, D4).
    Applied,
}

impl OpinionVerdict {
    /// Map the verdict onto the connection action `run_peer` takes: keep,
    /// send an err frame and stay open, or send err then close.
    pub fn into_action(self) -> crate::sync::OpinionAction {
        match self {
            // `Clean` never reaches here in the wired path (the caller
            // always runs the commit half), but the mapping is honest.
            OpinionVerdict::Clean | OpinionVerdict::Applied | OpinionVerdict::Inert => {
                crate::sync::OpinionAction::Keep
            }
            OpinionVerdict::Rejected(reason) => crate::sync::OpinionAction::Notice {
                code: crate::sync::ERR_OPINION_SCHEMA,
                reason,
            },
            // Server-side persist failure with the doc rewound clean:
            // severing is the only spec-admissible action. The D6 wire
            // table admits no keep-open server-fault code: code 4 would
            // command the client to DISCARD its staged ops (wrong — the
            // frame may well succeed on retry), and codes 1–2 are the
            // table's sever band, whose client behavior — drop the
            // connection, reconnect, resync, retry pending writes
            // untouched — is exactly the right response to a transient
            // server fault. The reason text names the true cause.
            OpinionVerdict::Failed(reason) => crate::sync::OpinionAction::Sever {
                code: crate::sync::ERR_PROTOCOL,
                reason,
            },
            OpinionVerdict::Sever(reason) => crate::sync::OpinionAction::Sever {
                code: crate::sync::ERR_PROTOCOL,
                reason,
            },
        }
    }
}

/// Why [`DocService::commit_opinion`] refused an already-validated frame.
/// `Sever` here is the race-closed recheck: the doc changed between the
/// unlocked prefilter and the guard-held commit.
#[derive(Debug)]
pub enum DocOpinionError {
    /// Protocol violation against current live state: sever.
    Sever(String),
    /// Schema violation: reject, connection stays open (D4 code-4).
    Schema(String),
    /// Store persist failed and the doc was rewound from the log — the
    /// frame may be retried; connection stays open.
    Persist(StoreError),
    /// Persist (or import) failed AND the rewind failed: sticky recovery
    /// posture reached (spec: recovery wins over every lane outcome).
    Recovery(String),
    /// A server-side fault during validation (a failed store read): not
    /// the frame's verdict — the connection severs with code 2 (the
    /// client's reconnect-resync-retry posture) and the staged ops
    /// survive; NOT a code-4, whose client behavior is to DISCARD valid
    /// work. D4 reserves 4 for shape verdicts the gate REACHED.
    Fault(String),
}

impl std::fmt::Display for DocOpinionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Sever(r) => write!(f, "opinion lane protocol violation: {r}"),
            Self::Schema(r) => write!(f, "opinion schema violation: {r}"),
            Self::Persist(e) => write!(f, "opinion persist failed: {e}"),
            Self::Recovery(r) => write!(f, "opinion lane recovery posture: {r}"),
            Self::Fault(r) => write!(f, "opinion lane server fault: {r}"),
        }
    }
}

impl std::error::Error for DocOpinionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Persist(e) => Some(e),
            _ => None,
        }
    }
}

/// Outcome vocabulary of the guard-held schema pass: a shape verdict
/// (code 4), or a server fault that must not be dressed as one.
#[derive(Debug)]
pub(crate) enum SchemaFault {
    /// The frame violated the D3 contract: reject with code 4.
    Reject(String),
    /// The pass could not reach a verdict (store read failed): server
    /// fault, code 2 sever, client work survives.
    StoreFault(String),
}

impl From<String> for SchemaFault {
    fn from(s: String) -> Self {
        SchemaFault::Reject(s)
    }
}

/// The fork's observed import of one peer frame: the batch detail plus
/// the CONTAINER IDENTITIES it touched — (root name, kind) per root diff,
/// and a flag for any diff addressing a non-root (child) container.
/// Kind comes from the event's own `ContainerID::Root { name, kind }`,
/// so the gate rejects wrong-kind identities from the import itself —
/// without an accessor that could materialize the root being inspected.
pub(crate) struct ForkObservation {
    pub detail: loro::ImportBatchDetail,
    pub touched: Vec<(String, loro::ContainerType)>,
    pub nested: bool,
    /// Root NAMES whose deep value the import changed — including roots a
    /// DIFF never reported: deletions emit no diff, and a materialized
    /// empty root changes the root inventory without changing any value.
    /// The diff channel cannot report either (no diff ⇒ no identity), and
    /// op-level targets are pub(crate) inside loro-internal — the deep
    /// value is the facade's only complete change channel. A name outside
    /// the four lane names here is off-lane regardless of kind.
    pub changed: Vec<String>,
}

/// Import `bytes` into `fork` while observing root-container touches on the
/// FORK only. `subscribe_root` puts the fork's state into event-recording
/// mode and the post-import checkout emits the diffs (subscription.rs);
/// crucially the fork carries NO local-update subscription, so the import
/// never encodes update bytes (the zero-skip in txn.rs) — which is also
/// why event subscription poisons `subscribe_local_update` (#527): mixing
/// a root subscription with a local-update sink on one doc turns the
/// normally-dead encode branch on. The live doc's subscriptions are
/// untouched: the fork has its own observer and sink (loro.rs `fork`).
pub(crate) fn import_observing_roots(
    fork: &LoroDoc,
    bytes: &[u8],
) -> loro::LoroResult<ForkObservation> {
    let touched: Arc<Mutex<Vec<(String, loro::ContainerType)>>> = Default::default();
    let nested: Arc<Mutex<bool>> = Default::default();
    let sink = touched.clone();
    let nested_sink = nested.clone();
    let sub = fork.subscribe_root(Arc::new(move |event: DiffEvent<'_>| {
        let mut names = sink.lock().unwrap();
        for diff in event.events {
            match &diff.target {
                // A ROOT touch records (name, container_type): the
                // `container_type` is part of the container's identity
                // (loro-common: the same ContainerID can never carry a
                // conflicting ContainerType), which rejects a wrong-type
                // root outright (a plain List posing as a MovableList, a
                // Tree under a lane name) — the deep value cannot make
                // that distinction (List and MovableList share
                // `LoroValue::List`) and accessors would materialize the
                // root being inspected.
                loro::ContainerID::Root {
                    name,
                    container_type,
                } => {
                    // Dedup on the FULL identity (name, kind): Loro keys
                    // roots by (name, ContainerType), so one frame can
                    // legitimately touch `x` as a Map and `x` as a List.
                    // Name-only dedup would drop the second identity when
                    // the allowed kind arrives first — and the gate's
                    // checks iterate the list, so the dropped wrong-kind
                    // identity would never be seen. The typed accessor
                    // cannot backstop this: it resolves the REQUESTED kind
                    // even when a different kind shares the name.
                    let name = name.to_string();
                    if !names
                        .iter()
                        .any(|(n, k)| *n == name && *k == *container_type)
                    {
                        names.push((name, *container_type));
                    }
                }
                // A NON-ROOT (child) target: the lane's legitimate ops
                // all address root containers directly (entries are JSON
                // TEXT values, order lists hold strings), so any child
                // target is off-lane by construction.
                loro::ContainerID::Normal { .. } => {
                    *nested_sink.lock().unwrap() = true;
                }
            }
        }
    }));
    // Root inventory before and after: `get_deep_value` enumerates the
    // doc's registered root containers (state.rs: keys are root NAMES,
    // empty roots included — the config that hides them is off). Cheap
    // here because the lane doc holds only the opinion roots plus the
    // server's own placement roots; the delta (not the full set) is what
    // the gate judges, so pre-existing roots of any name pass untouched.
    let before = root_values(fork);
    let detail = fork.import_batch_detailed(&[bytes.to_vec()]);
    sub.unsubscribe();
    let after = root_values(fork);
    let mut changed: Vec<String> = before
        .iter()
        .filter(|(n, v)| after.iter().find(|(m, _)| m == n).map(|(_, w)| w) != Some(v))
        .map(|(n, _)| n.clone())
        .collect();
    for (n, _) in &after {
        if !before.iter().any(|(m, _)| m == n) {
            changed.push(n.clone());
        }
    }
    changed.sort();
    Ok(ForkObservation {
        detail: detail?,
        touched: std::mem::take(&mut *touched.lock().unwrap()),
        nested: std::mem::take(&mut *nested.lock().unwrap()),
        changed,
    })
}

/// Every materialized root as (name, deep value), sorted by name. Empty
/// roots count (the config that hides them is off), so materialization
/// without any value op still shows as an inventory change.
fn root_values(doc: &LoroDoc) -> Vec<(String, loro::LoroValue)> {
    match doc.get_deep_value() {
        loro::LoroValue::Map(m) => {
            let mut roots: Vec<(String, loro::LoroValue)> = m.unwrap().into_iter().collect();
            roots.sort_by(|a, b| a.0.cmp(&b.0));
            roots
        }
        _ => Vec::new(),
    }
}

/// The state-dependent schema pass (D3): runs inside the commits guard,
/// against `live` PROJECTED with the frame (the `projected` fork is the
/// live doc plus this frame — built by the caller under the same guard).
/// Checking projected state, not live alone, is what makes a frame that
/// creates an entry AND names it in its path valid ("live ⊕ frame", D3);
/// checking live alone would reject its own create.
///
/// Shape checks are required-shape checks only: the lane relays entries
/// verbatim (D2 — clients may grow fields the server never heard of), so
/// absent keys pass and unknown keys are never inspected.
async fn schema_pass(
    live: &LoroDoc,
    projected: &LoroDoc,
    store: &BlockStore,
    roots: &[std::path::PathBuf],
) -> Result<(), SchemaFault> {
    // Type-conflict check BEFORE any accessor: `get_map`/`get_movable_list`
    // PANIC on an existing container of the other type (they auto-create
    // only when absent). The gate already rejects a wrong-kind TOUCH from
    // the import event's container identity; this is the belt for a
    // wrong-kind root that exists without being touched — the schema pass
    // must never be the panic site. The frame that would have to walk
    // around such a root is refused with code 4 (not a sever: the
    // offending bytes already live in the log, severing cannot undo
    // them).
    for (name, want) in [
        ("projects", "map"),
        ("sessions", "map"),
        ("projects_order", "movable_list"),
        ("sessions_order", "movable_list"),
    ] {
        if let Err(e) = assert_opinion_type(projected, name, want) {
            return Err(SchemaFault::Reject(format!(
                "container `{name}` has the wrong type for the opinion lane: {e}"
            )));
        }
    }
    let proj_projects = projected.get_map("projects");
    let proj_sessions = projected.get_map("sessions");
    let proj_projects_order = projected.get_movable_list("projects_order");
    let proj_sessions_order = projected.get_movable_list("sessions_order");
    // NO HARD DELETIONS (D5): the only legal deletion is the `deleted:true`
    // tombstone, which KEEPS the key live. A frame that removes a live key
    // from a map is invisible to every remaining-entry check below (it
    // inspects what survived, never the gap), yet the removal would persist
    // and relay: every replica loses the entry, the freed path claim cannot
    // be restored by a later tombstone rewrite, and the order lists keep a
    // dangling id. Dangling ids are tolerated for RACES — that tolerance
    // must not become a hole through which a frame deletes. A key that was
    // never live (the frame creates nothing and removes nothing, or the
    // tombstone churn left a hole) is untouched by this check.
    for (map_name, live_map, proj_map) in [
        ("projects", &live.get_map("projects"), &proj_projects),
        ("sessions", &live.get_map("sessions"), &proj_sessions),
    ] {
        for id in live_map.keys() {
            if proj_map.get(id.as_ref()).is_none() {
                return Err(SchemaFault::Reject(format!(
                    "{map_name} entry `{id}` was removed; entries are deleted only by setting `deleted:true`"
                )));
            }
        }
    }
    // Bounds first (D3): every container under the lane is bounded before
    // anything parses it — entry counts, order lengths, entry VALUES
    // (D2: map values are plain values; a container-valued entry is
    // schema poison, never silently skipped).
    for (map_name, map) in [("projects", &proj_projects), ("sessions", &proj_sessions)] {
        if map.len() > OPINION_ENTRY_COUNT_MAX {
            return Err(SchemaFault::Reject(format!(
                "{map_name}: {} entries exceed the {OPINION_ENTRY_COUNT_MAX} bound",
                map.len()
            )));
        }
        for id in map.keys() {
            match map.get(id.as_ref()) {
                Some(loro::ValueOrContainer::Value(LoroValue::String(text)))
                    if text.len() > OPINION_ENTRY_MAX =>
                {
                    return Err(SchemaFault::Reject(format!(
                        "{map_name} entry `{id}`: entry value exceeds {OPINION_ENTRY_MAX} bytes"
                    )));
                }
                Some(loro::ValueOrContainer::Container(_)) => {
                    return Err(SchemaFault::Reject(format!(
                        "{map_name} entry `{id}`: values must be plain, found a container"
                    )));
                }
                Some(loro::ValueOrContainer::Value(_)) | None => {}
            }
        }
    }
    // Entry JSON shape (D2/D3): each map VALUE is the entry's JSON TEXT
    // in the web codec's exact shape — project `{"name","path"}`,
    // session `{"project","title","tip"}` (`encodeEntry` output).
    // Required fields and types only — unknown fields relay verbatim;
    // `deleted:true` tombstones keep their entries live in the map (D5),
    // so every entry carries its shape. Entry COUNT and value size are
    // bounded above.
    validate_entry_json(&proj_projects, EntrySpec::PROJECT)?;
    validate_entry_json(&proj_sessions, EntrySpec::SESSION)?;
    for (list_name, list) in [
        ("projects_order", &proj_projects_order),
        ("sessions_order", &proj_sessions_order),
    ] {
        if list.len() > OPINION_ENTRY_COUNT_MAX {
            return Err(SchemaFault::Reject(format!(
                "{list_name}: {} entries exceed the {OPINION_ENTRY_COUNT_MAX} bound",
                list.len()
            )));
        }
    }
    // Order lists: entries must be STRING ids, and that is the only
    // per-element check (D3): ids pointing at missing or tombstoned
    // entries are explicitly TOLERATED ("renderers filter"), and the same
    // id can appear twice by design — the client's staging re-fork replays
    // an order push under a fresh peer (D4), so a duplicate is a legal
    // concurrent artifact, not schema poison; readers keep the first
    // occurrence. Rejecting either would err-4 frames the design
    // produces and poison the lane (a rejected frame discards ALL that
    // connection's staged ops).
    for (list_name, order) in [
        ("projects_order", &proj_projects_order),
        ("sessions_order", &proj_sessions_order),
    ] {
        for i in 0..order.len() {
            match order.get(i) {
                Some(loro::ValueOrContainer::Value(LoroValue::String(_))) => {}
                Some(v) => {
                    return Err(SchemaFault::Reject(format!(
                        "{list_name} entry {i} must be a string id, found {}",
                        match v {
                            loro::ValueOrContainer::Value(value) => value_kind(&value),
                            loro::ValueOrContainer::Container(_) => "container",
                        }
                    )));
                }
                None => {}
            }
        }
    }

    // CONTAINMENT (D3) applies to EVERY project write that leaves the
    // entry live — including a title-only edit whose path is unchanged:
    // a settings narrowing can orphan a stored path, and the next live
    // write touching that project must surface it (spec: strict root
    // continuation on every accepted write). UNIQUENESS keeps the spec's
    // frame-scoped trigger (this frame PINS the folder: create, path
    // change, or undelete), so a pre-existing duplicate never locks the
    // lane for unrelated writes (spec scenarios). Rechecking the frame's
    // writes under current state is also what makes the same-path create
    // race impossible to both pass. Existence is NOT required (spec
    // scenario: a path may precede anything on disk).
    let (containment_paths, collision_paths) = frame_entry_paths(live, projected)?;
    for path in &containment_paths {
        validate_project_path(path, roots)?;
    }
    if !collision_paths.is_empty() {
        // Owners counted over LIVE projects only (D3): a tombstoned
        // project does not hold its path — deleting frees the folder, and
        // undeleting must re-win it against whoever claimed it meanwhile.
        // Compared on NORMALIZED paths (D3: `/a/b` = `/a/b/`). ONE pass
        // over the projected map, then O(1) lookups per candidate: the
        // per-candidate full-map reparse it replaces would push every
        // join and commit behind an O(entries × candidates) parse storm
        // held inside the commits guard.
        let mut live_owners: std::collections::HashMap<String, usize> = Default::default();
        for id in proj_projects.keys() {
            let Some(loro::ValueOrContainer::Value(LoroValue::String(text))) =
                proj_projects.get(id.as_ref())
            else {
                continue;
            };
            let Ok(b) = serde_json::from_str::<serde_json::Value>(text.as_str()) else {
                continue;
            };
            if b.get("deleted").and_then(|d| d.as_bool()).unwrap_or(false) {
                continue;
            }
            let Some(p) = b.get("path").and_then(|p| p.as_str()) else {
                continue;
            };
            *live_owners.entry(norm_path(p).to_string()).or_default() += 1;
        }
        for path in &collision_paths {
            if live_owners.get(norm_path(path)).copied().unwrap_or(0) > 1 {
                return Err(SchemaFault::Reject(format!(
                    "project path `{path}` is not unique among live projects"
                )));
            }
        }
    }

    // Session tips: null-or-existing-block (D3), the lane's one
    // content-touching check. Only NEW or CHANGED non-null tips are
    // gathered: a tip that already stood on the live entry for the same
    // session was verified at its own write time, and block rows are
    // immortal (#300: no DELETE path exists), so it cannot have gone
    // missing — while the rename of ANY session would otherwise pay a
    // full tip sweep of the entire map under the commits guard. The read
    // itself is ids-only (no payload decode): the guard must not queue
    // conversation bytes behind a metadata edit.
    let tip_ids = collect_changed_tips(&proj_sessions, &live.get_map("sessions"));
    // A store READ failure is the server's fault, never the frame's: the
    // write may have been perfectly valid. Route it as a server fault
    // (code 2 sever — the client keeps its staged ops and retries on
    // reconnect), not a code-4 that would DISCARD valid work over a
    // transient error. Code 4 stays reserved for verdicts the pass
    // REACHED with a successful read (the missing tip below).
    // `tip_ids` holds EXACTLY the new-or-changed tips (deduplicated), so
    // the verdict iterates the set it fetched — unchanged tips were
    // verified at their own write and never enter either collection.
    let existing_tips = store.existing_ids(&tip_ids).await.map_err(|e| {
        SchemaFault::StoreFault(format!(
            "could not check session tips against the block store: {e}"
        ))
    })?;
    for tip in &tip_ids {
        if !existing_tips.contains(tip.as_str()) {
            return Err(SchemaFault::Reject(format!(
                "session tip `{tip}` is not a committed block"
            )));
        }
    }
    Ok(())
}

/// The non-null tips a frame NEWLY claims: every projected session entry
/// whose tip is a string the live entry does not already carry — a changed
/// tip, or a create with no live row to compare. Unchanged tips are
/// excluded: verified at their own write over immortal rows, so a title
/// rename reaches the store with nothing to look up.
fn collect_changed_tips(
    proj_sessions: &loro::LoroMap,
    live_sessions: &loro::LoroMap,
) -> Vec<String> {
    let mut tip_ids: Vec<String> = Vec::new();
    for id in proj_sessions.keys() {
        let Some(loro::ValueOrContainer::Value(LoroValue::String(text))) =
            proj_sessions.get(id.as_ref())
        else {
            continue; // shape errors raised by validate_entry_json above
        };
        let Ok(body) = serde_json::from_str::<serde_json::Value>(text.as_str()) else {
            continue; // ditto
        };
        let Some(serde_json::Value::String(new_tip)) = body.get("tip") else {
            continue; // null/absent tip: nothing to check
        };
        let prev_tip: Option<String> = match live_sessions
            .get(id.as_ref())
            .and_then(|v| match v {
                loro::ValueOrContainer::Value(LoroValue::String(t)) => {
                    serde_json::from_str::<serde_json::Value>(t.as_str()).ok()
                }
                _ => None,
            })
            .and_then(|p| p.get("tip").cloned())
        {
            Some(serde_json::Value::String(s)) => Some(s),
            _ => None,
        };
        if prev_tip.as_deref() == Some(new_tip.as_str()) {
            continue; // unchanged: verified at its own write, immortal row
        }
        if !tip_ids.iter().any(|b| b == new_tip) {
            tip_ids.push(new_tip.clone());
        }
    }
    tip_ids
}

/// The per-entry JSON requirements (D3: required fields and types only).
struct EntrySpec {
    name: &'static str,
    /// field name → human type description, presence required.
    required: &'static [(&'static str, &'static str)],
}

impl EntrySpec {
    const PROJECT: EntrySpec = EntrySpec {
        name: "project",
        required: &[("name", "a string"), ("path", "a string")],
    };
    const SESSION: EntrySpec = EntrySpec {
        name: "session",
        required: &[
            ("project", "a string"),
            ("title", "a string"),
            ("tip", "a string or null"),
        ],
    };
}

/// Entry-level JSON validation for one opinion map: value is JSON TEXT,
/// parses to an OBJECT, carries the required fields with the required
/// types, and the optional `deleted` flag is `true` when present (D2: the
/// tombstone keeps its entry live in the map). `tip` shape is checked by
/// the caller's store pass; unknown fields pass untouched.
fn validate_entry_json(map: &loro::LoroMap, spec: EntrySpec) -> Result<(), String> {
    for id in map.keys() {
        let Some(value) = map.get(id.as_ref()) else {
            continue;
        };
        let raw = match value {
            loro::ValueOrContainer::Container(_) => {
                return Err(format!(
                    "{} entry `{id}` holds a container; the lane stores plain JSON text only",
                    spec.name
                ));
            }
            loro::ValueOrContainer::Value(LoroValue::String(text)) => text.to_string(),
            loro::ValueOrContainer::Value(other) => {
                return Err(format!(
                    "{} entry `{id}` must be JSON text, found {}",
                    spec.name,
                    value_kind(&other)
                ));
            }
        };
        let body: serde_json::Value = serde_json::from_str(&raw)
            .map_err(|_| format!("{} entry `{id}` is not valid JSON", spec.name))?;
        let obj = body
            .as_object()
            .ok_or_else(|| format!("{} entry `{id}` must be a JSON object", spec.name))?;
        for (field, want) in spec.required {
            match obj.get(*field) {
                None => {
                    return Err(format!(
                        "{} entry `{id}`: missing required field `{field}`",
                        spec.name
                    ));
                }
                Some(v) => {
                    let ok = match *want {
                        "a string" => v.is_string(),
                        // D3: `tip` is required as a KEY; its value is a
                        // block id or explicit null (a new root-less or
                        // not-yet-tipped session).
                        "a string or null" => v.is_string() || v.is_null(),
                        _ => true,
                    };
                    if !ok {
                        return Err(format!(
                            "{} entry `{id}`: `{field}` must be {want}, found {}",
                            spec.name,
                            json_kind(v)
                        ));
                    }
                }
            }
        }
        if let Some(deleted) = obj.get("deleted")
            && !matches!(deleted, serde_json::Value::Bool(true))
        {
            return Err(format!(
                "{} entry `{id}`: `deleted` must be true when present (absent = live)",
                spec.name
            ));
        }
    }
    Ok(())
}

/// Human name for a JSON value's kind, for rejection reasons.
fn json_kind(v: &serde_json::Value) -> &'static str {
    match v {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "bool",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}
/// Split the project entries this frame rewrote (entry TEXT differs from
/// live) into (containment_paths, collision_paths):
/// - containment: every rewrite that leaves the entry live — including a
///   title-only edit whose path is unchanged — because a settings change
///   can orphan a stored path and any live write must re-earn root
///   continuation (spec: continuation on every accepted write);
/// - collisions: only writes that PIN the folder — create, path change,
///   or a tombstone→live undelete (the path string may be unchanged but
///   uniqueness must count a revived project; spec scopes uniqueness to
///   the frame's own claims so a pre-existing duplicate never locks the
///   lane for unrelated writes).
fn frame_entry_paths(
    live: &LoroDoc,
    projected: &LoroDoc,
) -> Result<(Vec<String>, Vec<String>), String> {
    // `get_map` materializes an absent root, which would mutate the LIVE
    // doc when the first project frame arrives — read through a throwaway
    // fork instead (the projected fork may already contain this frame's
    // create, so live alone is the diff's other side).
    let live_scratch = live.fork();
    let live_map = live_scratch.get_map("projects");
    let proj_map = projected.get_map("projects");
    // Full entry TEXT, so a title-only edit reads as "rewritten" even
    // though its path is identical.
    let entry_body = |map: &loro::LoroMap, id: &str| -> Option<(String, serde_json::Value)> {
        let Some(loro::ValueOrContainer::Value(LoroValue::String(text))) = map.get(id) else {
            return None;
        };
        let Ok(body) = serde_json::from_str::<serde_json::Value>(text.as_str()) else {
            return None;
        };
        Some((text.to_string(), body))
    };
    let body_path = |body: &serde_json::Value| -> Option<String> {
        body.get("path")
            .and_then(|p| p.as_str())
            .map(|p| p.to_string())
    };
    let body_deleted = |body: &serde_json::Value| -> bool {
        body.get("deleted")
            .and_then(|d| d.as_bool())
            .unwrap_or(false)
    };
    let mut containment = Vec::new();
    let mut collisions = Vec::new();
    for id in proj_map.keys() {
        let Some((proj_text, proj_body)) = entry_body(&proj_map, &id) else {
            continue; // entry-shape errors surface in the main pass
        };
        let Some(path) = body_path(&proj_body) else {
            continue; // ditto
        };
        let live_side = entry_body(&live_map, &id);
        let rewritten = live_side
            .as_ref()
            .map(|(t, _)| t != &proj_text)
            .unwrap_or(true); // absent live: a create
        if !rewritten || body_deleted(&proj_body) {
            continue; // untouched this frame, or a tombstone (frees claims)
        }
        containment.push(path.clone());
        let newly_live = live_side
            .as_ref()
            .map(|(_, b)| body_deleted(b))
            .unwrap_or(true); // create or undelete
        let path_changed = live_side
            .as_ref()
            .and_then(|(_, b)| body_path(b))
            .map(|lp| norm_path(&lp) != norm_path(&path))
            .unwrap_or(true); // no live path at all: counts as a claim
        if newly_live || path_changed {
            collisions.push(path);
        }
    }
    Ok((containment, collisions))
}

/// D3 path grammar over the RAW string — deliberately not
/// `std::path::Path::components`, which normalizes `.` and `..` away: the
/// spec rejects any path containing those segments, so they must be
/// visible to the checker, not silently collapsed.
///
/// Rules: absolute (leading `/`); a single trailing `/` is NORMALIZED
/// away (D3: `/a/b` = `/a/b/` — compared component-wise); no other empty
/// components (no `//`); no `.` or `..` segments; no NUL; at least one
/// named component. Rooted at or strictly below a settings root (exact
/// match or true descendant) by whole components
/// (a string prefix is not containment — `/srv/wo` must not admit
/// `/srv/work/x`). Existence is NOT checked: a project path may be created
/// before anything exists on disk (spec scenario).
fn split_path(path: &str) -> Result<Vec<&str>, String> {
    let Some(rest) = path.strip_prefix('/') else {
        return Err(format!("project path `{path}` must be absolute"));
    };
    if rest.is_empty() {
        return Err("project path `/` is not a project directory (it is a root)".to_string());
    }
    // D3 normalization: one trailing separator carries no information
    // (`/a/b` = `/a/b/`). Stripping it before the component walk makes
    // grammar AND uniqueness see one spelling; a doubled `//` still
    // surfaces as an empty component below.
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    if rest.is_empty() {
        return Err("project path `/` is not a project directory (it is a root)".to_string());
    }
    let mut comps = Vec::new();
    for comp in rest.split('/') {
        if comp.is_empty() {
            return Err(format!(
                "project path `{path}` contains an empty component (no `//` or trailing `/`)"
            ));
        }
        if comp == "." || comp == ".." {
            return Err(format!(
                "project path `{path}` contains a forbidden component"
            ));
        }
        if comp.contains('\\') || comp.contains('\0') {
            return Err(format!(
                "project path `{path}` contains a forbidden byte in a component"
            ));
        }
        comps.push(comp);
    }
    Ok(comps)
}

/// D3 path normalization for COMPARISON: one trailing separator carries
/// no information (`/a/b` = `/a/b/`). Grammar normalizes internally via
/// [`split_path`]; uniqueness uses this so both sides of a comparison
/// share one spelling.
fn norm_path(p: &str) -> &str {
    p.strip_suffix('/').unwrap_or(p)
}

fn validate_project_path(path: &str, roots: &[std::path::PathBuf]) -> Result<(), String> {
    let comps = split_path(path)?;
    // Settings roots are normalized at resolve (no trailing slash); a
    // defensive empty-component strip keeps the comparison component-wise
    // even if a caller passes a raw path.
    for root in roots {
        let Some(rest) = root.to_str().and_then(|r| r.strip_prefix('/')) else {
            continue; // non-UTF8 or relative root cannot anchor containment
        };
        let rc: Vec<&str> = rest.split('/').filter(|c| !c.is_empty()).collect();
        if comps.len() < rc.len() {
            continue; // shorter than the root: cannot be it or below it
        }
        // Exact match of a declared root is ACCEPTED (a project may be
        // declared at the root itself); anything below it must continue
        // component-wise — a look-alike prefix (`/srv/wo` vs `/srv/work`)
        // is not containment.
        if comps[..rc.len()] == rc[..] {
            return Ok(());
        }
    }
    Err(format!(
        "project path `{path}` is not below a configured [projects] root"
    ))
}

/// Belt the gate cannot replace: assert the root container `name` carries
/// the required opinion-lane type — `map` or `movable_list` — before any
/// accessor runs. Loro 1.19.1's `try_get_map`/`try_get_movable_list` route
/// through `resolve_and_ensure_container`: an absent root MATERIALIZES as
/// the requested kind (`Some`), a container present under the same name
/// with a different kind returns `None` — and unlike the deep value they
/// tell `MovableList` from a plain `List` (both share `LoroValue::List`,
/// which is why the old deep-shape check waved a plain List through as a
/// MovableList, and the accessor then PANICKED). The gate now rejects
/// wrong kinds from the import event's own container identity; this is
/// the belt for a wrong-kind root that exists without being touched. A
/// materialization lands on `projected` — a throwaway fork — never live.
fn assert_opinion_type(doc: &LoroDoc, name: &str, want: &str) -> Result<(), String> {
    let holds = match want {
        "map" => doc.try_get_map(name).is_some(),
        "movable_list" => doc.try_get_movable_list(name).is_some(),
        _ => true,
    };
    if holds {
        Ok(())
    } else {
        Err(format!(
            "container `{name}` exists as a different container kind than {want}"
        ))
    }
}

/// Human name for a LoroValue's kind, for rejection reasons.
fn value_kind(v: &LoroValue) -> &'static str {
    match v {
        LoroValue::Null => "null",
        LoroValue::Bool(_) => "bool",
        LoroValue::Double(_) => "number",
        LoroValue::I64(_) => "integer",
        LoroValue::String(_) => "string",
        LoroValue::List(_) => "list",
        LoroValue::Map(_) => "map",
        LoroValue::Binary(_) => "binary",
        LoroValue::Container(_) => "container",
    }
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

/// Unit witnesses for the changed-tip rule (CodeRabbit #4822679372):
/// which ids reach the store lookup is the fix's whole content — a
/// shadowed second collection silently re-checked every immortal tip.
#[cfg(test)]
mod tip_tests {
    use super::collect_changed_tips;
    use loro::LoroDoc;

    fn entry(doc: &LoroDoc, id: &str, json: &str) {
        doc.get_map("sessions")
            .insert(id, json.to_string())
            .unwrap();
    }

    #[test]
    fn only_new_or_changed_tips_reach_the_store_lookup() {
        let live = LoroDoc::new();
        entry(&live, "s1", r#"{"project":"p","title":"t","tip":"B1"}"#);
        entry(&live, "s2", r#"{"project":"p","title":"t","tip":"B2"}"#);

        // The projection needs no history: the schema pass reads exactly
        // these two entry maps, so the projected doc is built directly.
        let proj = LoroDoc::new();
        // s1: title-only rename, tip UNCHANGED — must not be looked up.
        entry(
            &proj,
            "s1",
            r#"{"project":"p","title":"renamed","tip":"B1"}"#,
        );
        // s2: tip CHANGED — must be looked up.
        entry(&proj, "s2", r#"{"project":"p","title":"t","tip":"B9"}"#);
        // s3: CREATE with a tip — must be looked up.
        entry(&proj, "s3", r#"{"project":"p","title":"new","tip":"B3"}"#);
        // s4: CREATE with a null tip — never looked up.
        entry(&proj, "s4", r#"{"project":"p","title":"root","tip":null}"#);

        let mut got = collect_changed_tips(&proj.get_map("sessions"), &live.get_map("sessions"));
        got.sort();
        assert_eq!(got, vec!["B3".to_string(), "B9".to_string()]);
    }

    #[test]
    fn a_pure_rename_frame_checks_no_tips_at_all() {
        // A RENAME, not an empty projection: the frame's entry carries a
        // new title and the SAME tip, and the changed set must still be
        // empty — the immortal tip rides along unchecked.
        let live = LoroDoc::new();
        entry(&live, "s1", r#"{"project":"p","title":"t","tip":"B1"}"#);
        let proj = LoroDoc::new();
        entry(
            &proj,
            "s1",
            r#"{"project":"p","title":"renamed","tip":"B1"}"#,
        );
        assert!(
            collect_changed_tips(&proj.get_map("sessions"), &live.get_map("sessions")).is_empty()
        );
    }
}
