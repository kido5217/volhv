//! Append-only block store (openspec/changes/server-block-store).
//!
//! SQLite is the immutable content log: one STRICT `block` table whose rows
//! are inserted once and never touched again — enforced at the interface by
//! an API with no update/delete surface, and in the schema by the
//! BEFORE UPDATE/DELETE/INSERT triggers of `0001_block.sql` (design D3).
//! `rowid` through `history()` is the only commit-order authority; ids are
//! opaque assignment stamps (design D4). The store reads no configuration
//! of its own: the location arrives through resolved [`Settings`] only.

mod model;

pub use model::{Block, BlockDraft, BlockId, BlockKind, StoreError};

/// One persisted Loro update: a BLOB in commit sequence order (design D3).
/// The sequence is database-assigned (`rowid`), never caller-supplied.
#[derive(Debug, Clone)]
pub struct LoroUpdate {
    pub seq: i64,
    pub payload: Vec<u8>,
}

use crate::settings::Settings;
use sqlx::Row;
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions, SqliteSynchronous,
};
use std::str::FromStr;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub struct BlockStore {
    pool: SqlitePool,
    /// One generator per store (design D4): yields strictly increasing ids
    /// inside a millisecond; the guard is taken for one id and released
    /// before any await — std's MutexGuard is explicitly `!Send`.
    ids: Mutex<ulid::Generator>,
}

impl BlockStore {
    /// Open (creating and migrating on first use) the database named by the
    /// resolved settings. The url was shape-validated and absolutized at
    /// resolve time, so it reaches sqlx's parser verbatim (design D5).
    pub async fn open(settings: &Settings) -> Result<Self, StoreError> {
        Self::open_url(&settings.database.url).await
    }

    async fn open_url(url: &str) -> Result<Self, StoreError> {
        // create_if_missing is off by default in sqlx — without the flag the
        // bootstrap requirement fails at the first open (design D6/D7).
        // The connection quartet (design D2): WAL lets later read-heavy
        // consumers run beside the serialized writer; foreign_keys is what
        // makes the parent-edge FK mean anything.
        let options = SqliteConnectOptions::from_str(url)?
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .busy_timeout(Duration::from_millis(5000))
            .foreign_keys(true);
        // recursive_triggers has no builder on SqliteConnectOptions (verified
        // against the vendored 0.9.1 options), so it rides after_connect and
        // lands on EVERY pooled connection. It is what closes the rowid side
        // of the INSERT OR REPLACE door: REPLACE-induced deletes (including
        // one aimed at an explicit rowid, where the id-side guard of
        // block_no_overwrite cannot see the collision) otherwise remove rows
        // without firing delete triggers — and BEFORE DELETE is our only
        // witness for those (sqlite.org/lang_conflict.html). With the pragma
        // ON, any REPLACE that must delete hits block_no_delete and aborts.
        // Our triggers contain no nested statements, so the pragma is
        // otherwise inert here.
        let pool = SqlitePoolOptions::new()
            .after_connect(|conn, _meta| {
                Box::pin(async move {
                    sqlx::query("PRAGMA recursive_triggers = ON")
                        .execute(&mut *conn)
                        .await
                        .map(|_| ())
                })
            })
            .connect_with(options)
            .await?;
        sqlx::migrate!("./migrations").run(&pool).await?;
        Ok(Self {
            pool,
            ids: Mutex::new(ulid::Generator::new()),
        })
    }

    /// The pool behind the store, for the raw-SQL immutability proofs and
    /// later read-side consumers; application writes go through
    /// [`BlockStore::append`].
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Commit a block, stamping `created` with the current unix millis.
    pub async fn append(&self, draft: BlockDraft) -> Result<Block, StoreError> {
        self.append_at(draft, unix_now_ms()).await
    }

    /// `append` with an injected `created` — the only way to produce
    /// clock-skew history in tests. Hidden from rustdoc, but `pub` so
    /// integration tests can reach it (`pub(crate)` is invisible to them).
    #[doc(hidden)]
    pub async fn append_at(&self, draft: BlockDraft, created_ms: i64) -> Result<Block, StoreError> {
        let block = self.prepare_at(draft, created_ms)?;
        let mut tx = self.pool.begin().await?;
        insert_block(&mut *tx, &block).await?;
        tx.commit().await?;
        Ok(block)
    }

    /// Validate, mint, and stamp `created`, without touching the database.
    fn prepare_at(&self, draft: BlockDraft, created_ms: i64) -> Result<Block, StoreError> {
        self.prepare_id(draft, self.next_id(), created_ms)
    }

    /// Public mint-and-validate (walking-skeleton design D3): the doc
    /// service needs the id BEFORE persisting — placement ops in Loro
    /// reference it and must ship inside the same transaction's BLOB.
    pub fn prepare(&self, draft: &BlockDraft) -> Result<Block, StoreError> {
        // Cloning the draft's payload once here is the same copy the old
        // by-value path made; nothing about validation changes.
        self.prepare_id(draft.clone(), self.next_id(), unix_now_ms())
    }

    fn prepare_id(
        &self,
        draft: BlockDraft,
        id: BlockId,
        created_ms: i64,
    ) -> Result<Block, StoreError> {
        // Well-formedness first (spec): a malformed payload is rejected
        // before anything touches the database. The text itself is stored
        // as-is — validated via Value, persisted as the caller's bytes.
        serde_json::from_str::<serde_json::Value>(&draft.payload)
            .map_err(|e| StoreError::MalformedPayload(e.to_string()))?;
        Ok(Block {
            id,
            parent_id: draft.parent_id.clone(),
            kind: draft.kind,
            payload: draft.payload.clone(),
            // Provenance is persisted as exact text WITHOUT validation: the
            // store must not interpret the slot's content (llm-turn delta).
            provenance: draft.provenance.clone(),
            created: created_ms,
        })
    }

    /// Commit a block AND its Loro update BLOBs in ONE SQL transaction
    /// (walking-skeleton design D3): restart either sees both halves of a
    /// commit or neither — a block whose placement update was lost, or an
    /// update referencing a block that never committed, are both impossible.
    /// Each update rides its own BLOB row (design: one row each; replay
    /// imports in sequence order, so split updates of one commit are fine).
    pub async fn append_with_update(
        &self,
        draft: BlockDraft,
        updates: &[Vec<u8>],
    ) -> Result<Block, StoreError> {
        self.append_with_update_at(draft, updates, unix_now_ms())
            .await
    }

    /// `append_with_update` with injected `created` (test-only clock skew).
    #[doc(hidden)]
    pub async fn append_with_update_at(
        &self,
        draft: BlockDraft,
        updates: &[Vec<u8>],
        created_ms: i64,
    ) -> Result<Block, StoreError> {
        let block = self.prepare_at(draft, created_ms)?;
        let mut tx = self.pool.begin().await?;
        insert_block(&mut *tx, &block).await?;
        for update in updates {
            sqlx::query("INSERT INTO loro_update (payload) VALUES (?)")
                .bind(update)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(block)
    }

    /// Persist a caller-prepared block plus its Loro update BLOBs in ONE
    /// transaction, with no id minting (the id exists in the prepared
    /// block). Payload validation already happened in `prepare`; the
    /// triggers, not this method, are the persistence guarantee.
    pub async fn commit_prepared(
        &self,
        block: &Block,
        updates: &[Vec<u8>],
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await?;
        insert_block(&mut *tx, block).await?;
        for update in updates {
            sqlx::query("INSERT INTO loro_update (payload) VALUES (?)")
                .bind(update)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Persist opinion-lane Loro update BLOBs with NO block row (sessions
    /// change D2): the same `loro_update` table, triggers, and boot replay
    /// as block-attached updates — the table is seq-keyed with no block FK
    /// (`0002_loro_update.sql`), so block-less rows are native, not a
    /// migration. One statement, one transaction: either every slice of the
    /// frame persists or none does (they are one causal chain; boot replays
    /// in row order). Callers hold the commits guard, so seq order equals
    /// commit order.
    pub async fn persist_opinion_updates(&self, updates: &[Vec<u8>]) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await?;
        for update in updates {
            sqlx::query("INSERT INTO loro_update (payload) VALUES (?)")
                .bind(update)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Every persisted Loro update in sequence order — the boot-replay
    /// source (design D3). Read paths return `Result`: a DB failure is never
    /// a silently empty replay.
    pub async fn load_updates(&self) -> Result<Vec<LoroUpdate>, StoreError> {
        let rows = sqlx::query("SELECT seq, payload FROM loro_update ORDER BY seq")
            .fetch_all(&self.pool)
            .await?;
        rows.iter()
            .map(|row| {
                Ok(LoroUpdate {
                    seq: row.try_get("seq")?,
                    payload: row.try_get("payload")?,
                })
            })
            .collect()
    }

    /// Batch retrieve: the subset of `ids` that exist, keyed by id.
    /// Duplicates in the input are irrelevant (set semantics on the read);
    /// an id with no row simply has no entry. The opinion lane's tip check
    /// (every session tip must be a committed block) runs this once per
    /// frame instead of one round-trip per tip.
    pub async fn get_many(
        &self,
        ids: &[String],
    ) -> Result<std::collections::HashMap<String, Block>, StoreError> {
        let mut out = std::collections::HashMap::new();
        if ids.is_empty() {
            return Ok(out);
        }
        // SQLite has no array-bind in sqlx; chunk the IN-list. The opinion
        // bound caps tip count at OPINION_ENTRY_COUNT_MAX, so the chunking
        // also keeps any single statement under SQLite's variable limit.
        const CHUNK: usize = 500;
        for chunk in ids.chunks(CHUNK) {
            let mut qb: sqlx::QueryBuilder<sqlx::Sqlite> = sqlx::QueryBuilder::new(
                "SELECT id, parent_id, kind, payload, provenance, created FROM block WHERE id IN (",
            );
            qb.push_values(chunk, |mut b, id| {
                b.push_bind(id);
            });
            qb.push(")");
            for row in qb.build().fetch_all(&self.pool).await? {
                out.insert(row.try_get::<String, _>("id")?, row_to_block(&row)?);
            }
        }
        Ok(out)
    }

    /// The subset of `ids` that have rows — IDS ONLY, no payload, no
    /// provenance decode. Existence checks (the opinion lane's tip rule)
    /// must not load conversation bytes: this runs under the commits
    /// guard, where every decoded payload row delays block commits and
    /// WS joins behind a metadata-only edit.
    pub async fn existing_ids(
        &self,
        ids: &[String],
    ) -> Result<std::collections::HashSet<String>, StoreError> {
        let mut out = std::collections::HashSet::new();
        if ids.is_empty() {
            return Ok(out);
        }
        const CHUNK: usize = 500;
        for chunk in ids.chunks(CHUNK) {
            let mut qb: sqlx::QueryBuilder<sqlx::Sqlite> =
                sqlx::QueryBuilder::new("SELECT id FROM block WHERE id IN (");
            qb.push_values(chunk, |mut b, id| {
                b.push_bind(id);
            });
            qb.push(")");
            for id in qb
                .build()
                .fetch_all(&self.pool)
                .await?
                .iter()
                .map(|r| r.try_get::<String, _>("id"))
            {
                out.insert(id?);
            }
        }
        Ok(out)
    }

    /// Retrieve one block; an unknown id is `Ok(None)`, a store failure is
    /// `Err` — never a silent empty for the wrong reason.
    pub async fn get(&self, id: &str) -> Result<Option<Block>, StoreError> {
        let row = sqlx::query(
            "SELECT id, parent_id, kind, payload, provenance, created FROM block WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|row| row_to_block(&row)).transpose()
    }

    /// The full chain from the block up to and including its root,
    /// nearest-first. Unknown id → empty vec (not an error); a DB failure
    /// mid-walk is an error, not an empty; a hand-planted ancestry cycle is
    /// `AncestryCycle`, never a hang or a silent truncation.
    pub async fn ancestors(&self, id: &str) -> Result<Vec<Block>, StoreError> {
        // Iterative walk, not a UNION ALL recursive CTE: SQLite documents
        // that a CTE over a cyclic table with UNION ALL never terminates
        // (no duplicate detection), and immediate FK checks do admit
        // cycle-bearing raw inserts (multi-row mutual pairs pass the
        // end-of-statement check; bare shells run with foreign_keys off).
        // A visited set turns any such cycle into AncestryCycle. Cost is
        // one hop per depth — block trees are shallow by construction.
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut current = self.get(id).await?;
        while let Some(block) = current {
            if !seen.insert(block.id.clone()) {
                return Err(StoreError::AncestryCycle(block.id));
            }
            let parent = block.parent_id.clone();
            out.push(block);
            current = match parent {
                Some(p) => self.get(&p).await?,
                None => None,
            };
        }
        Ok(out)
    }

    /// Every block in commit order. `rowid` is the sequence truth (design
    /// D3): appends strictly increase it because deletes are impossible,
    /// and nothing reorders it short of a `VACUUM` (which nothing runs).
    pub async fn history(&self) -> Result<Vec<Block>, StoreError> {
        let rows = sqlx::query(
            "SELECT id, parent_id, kind, payload, provenance, created FROM block ORDER BY rowid",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(row_to_block).collect()
    }

    /// Take one id, release the lock. ulid 3.0.0 hands exhaustion over as
    /// `Err(Overflow)` for the caller to resolve (verified against the
    /// vendored 3.0.0 source); `commit_overflow_increment` carries into the
    /// next millisecond keeping monotonicity — never a panic, never a
    /// regression. Poison cannot happen here (no await, no panic path in
    /// the generator), but recovering via `into_inner` keeps the promise
    /// structurally total.
    fn next_id(&self) -> BlockId {
        let mut generator = self.ids.lock().unwrap_or_else(|e| e.into_inner());
        match generator.generate() {
            Ok(id) => id.to_string(),
            Err(overflow) => overflow.commit_overflow_increment().to_string(),
        }
    }
}

/// Insert one prepared block on an open transaction. The FK violation on an
/// unknown parent arrives from the insert itself — no pre-check, no TOCTOU
/// (design D7).
async fn insert_block<'x, E>(tx: &'x mut E, block: &Block) -> Result<(), StoreError>
where
    &'x mut E: sqlx::Executor<'x, Database = sqlx::Sqlite>,
{
    let inserted = sqlx::query(
        "INSERT INTO block (id, parent_id, kind, payload, provenance, created)
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(&block.id)
    .bind(&block.parent_id)
    .bind(block.kind.as_str())
    .bind(&block.payload)
    .bind(&block.provenance)
    .bind(block.created)
    .execute(tx)
    .await;
    if let Err(e) = inserted {
        if matches!(&e, sqlx::Error::Database(d) if d.is_foreign_key_violation()) {
            return Err(StoreError::UnknownParent);
        }
        return Err(e.into());
    }
    Ok(())
}

fn row_to_block(row: &sqlx::sqlite::SqliteRow) -> Result<Block, StoreError> {
    let kind: String = row.try_get("kind")?;
    Ok(Block {
        id: row.try_get("id")?,
        parent_id: row.try_get("parent_id")?,
        kind: BlockKind::from_str(&kind)?,
        payload: row.try_get("payload")?,
        provenance: row.try_get("provenance")?,
        created: row.try_get("created")?,
    })
}

fn unix_now_ms() -> i64 {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    i64::try_from(ms).unwrap_or(i64::MAX)
}
