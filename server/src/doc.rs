//! Loro doc service (walking-skeleton design D3).
//!
//! The server owns the only writable `LoroDoc`. Every commit is the same
//! three-step sequence: produce the placement update by mutating the live
//! doc (captured through `subscribe_local_update`), write block + update
//! BLOBs in one SQL transaction, then — and only then — publish the update
//! bytes on the broadcast channel. Replicas therefore never observe an
//! update whose block has not committed; a failed transaction rewinds the
//! live doc to the persisted state by replay, so the in-memory doc is
//! always a function of the durable log alone.

use crate::store::{Block, BlockDraft, BlockStore, StoreError};
use loro::{LoroDoc, LoroError, Subscription};
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;

/// Frames published on the fan-out channel: raw binary Loro update bytes.
/// The WS layer adds the D6 frame tag; nothing else may inject frames.
pub type UpdateFrame = Arc<[u8]>;

/// Broadcast queue depth per peer: the skeleton's commit rate is a person
/// typing; a consumer that falls this far behind is dead weight and gets
/// disconnected (spec: lagged consumers disconnect, never block fan-out).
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
    fanout: broadcast::Sender<UpdateFrame>,
}

impl DocService {
    /// Boot a service from the store: replay every persisted update, in
    /// sequence order, into a fresh document before serving.
    pub async fn open(store: Arc<BlockStore>) -> Result<Self, StoreError> {
        let captured: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
        let (doc, capture) = Self::boot(&store, &captured).await?;
        Ok(Self {
            store,
            commits: tokio::sync::Mutex::new(()),
            doc: Mutex::new(doc),
            captured,
            _capture: Mutex::new(Some(capture)),
            fanout: broadcast::channel(BROADCAST_CAPACITY).0,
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
        place: impl FnOnce(&LoroDoc) -> Result<(), LoroError>,
    ) -> Result<Block, StoreError> {
        let _guard = self.commits.lock().await;
        // Take the subscription's current capture window: the doc handle is
        // shared, and anything else writing here would be a bug — the drain
        // makes that bug loud (bytes we did not author would be persisted
        // with this block, and the restart test would not converge).
        self.captured.lock().unwrap().clear();
        let doc = self.doc.lock().unwrap().clone();
        if let Err(e) = place(&doc) {
            // Nothing was written; rewind the doc to the log's state.
            self.reload_locked().await?;
            return Err(StoreError::Document(e.to_string()));
        }
        // Flush the placement ops into ONE committed local update, delivered
        // synchronously to the capture subscription. Verified against the
        // vendored 1.19.1/1.19.2 sources: the Rust facade has no auto-commit,
        // and implicit per-op commits do NOT emit `subscribe_local_update`
        // (server/tests/loro_commit_semantics.rs) — the explicit commit is load-bearing.
        doc.commit();
        let updates = std::mem::take(&mut *self.captured.lock().unwrap());
        let block = match self.store.append_with_update(draft, &updates).await {
            Ok(block) => block,
            Err(e) => {
                // Speculative mutation must not outlive its row.
                self.reload_locked().await?;
                return Err(e);
            }
        };
        for bytes in updates {
            // Receiver count 0 is fine (nobody connected yet); the send
            // itself cannot fail for another reason.
            let _ = self.fanout.send(Arc::from(bytes));
        }
        Ok(block)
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

    /// A receiver for live update frames (per-peer registration happens at
    /// WS-join time, design D3: subscribe before composing catch-up).
    pub fn subscribe_updates(&self) -> broadcast::Receiver<UpdateFrame> {
        self.fanout.subscribe()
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
