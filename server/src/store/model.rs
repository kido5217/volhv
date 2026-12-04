//! Block data model (server-block-store design D3/D7).
//!
//! The payload is carried as the caller's exact JSON text — never a parsed,
//! re-serialized `Value` — because the immutable content log keeps the
//! producer's bytes (serde_json's `Value` would silently sort keys and
//! normalize numbers). Well-formedness is validated at append; storage and
//! retrieval are byte-exact.

use std::fmt;
use std::str::FromStr;

/// Opaque, sortable block id (monotonically assigned ULID text; design D4).
/// Never a
/// content hash: a graft must mint a NEW node even for identical content.
pub type BlockId = String;

/// The committed kinds. No SQL CHECK constraint on purpose (design D3):
/// kinds evolve through this enum without migrations; unknown strings fail
/// here and on read-back, naming the offending value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockKind {
    Prompt,
    Response,
}

impl BlockKind {
    pub fn as_str(self) -> &'static str {
        match self {
            BlockKind::Prompt => "prompt",
            BlockKind::Response => "response",
        }
    }
}

impl FromStr for BlockKind {
    type Err = StoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "prompt" => Ok(BlockKind::Prompt),
            "response" => Ok(BlockKind::Response),
            other => Err(StoreError::UnknownKind(other.to_string())),
        }
    }
}

/// A committed block: one row of the append-only log, fields never modified
/// after commit. `provenance` is optional generation metadata (llm-turn):
/// exact caller text, NULL for appends that supply none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub id: BlockId,
    pub parent_id: Option<BlockId>,
    pub kind: BlockKind,
    pub payload: String,
    pub provenance: Option<String>,
    /// Unix milliseconds, display metadata only — never the ordering
    /// authority (that is `rowid`, surfaced through `history()`).
    pub created: i64,
}

/// A block awaiting commit: everything the store does not mint itself.
/// The kind is typed, so an unknown kind is rejected at draft construction
/// (`BlockKind::from_str`), before the store is reached. `provenance` is
/// optional free JSON text: the store persists it under the same byte-exact
/// discipline as the payload but never interprets, validates, or normalizes
/// it (llm-turn block-store delta).
#[derive(Debug, Clone)]
pub struct BlockDraft {
    pub parent_id: Option<BlockId>,
    pub kind: BlockKind,
    pub payload: String,
    pub provenance: Option<String>,
}

#[derive(Debug)]
pub enum StoreError {
    /// The draft named a parent id that was never committed. Mapped from
    /// the FK violation on the insert itself — no pre-check, no TOCTOU
    /// (design D7).
    UnknownParent,
    /// Payload was not well-formed JSON; nothing was committed.
    MalformedPayload(String),
    /// A committed block's provenance slot holds text that is not JSON —
    /// a covenant violation (the app commits JSON envelopes), surfaced on
    /// the read path rather than dropped from the block object.
    MalformedProvenance(String),
    /// A kind string outside the defined set, naming the offending value.
    UnknownKind(String),
    /// The stored parent chain revisits a block: an out-of-band edit (the
    /// store's own `append` cannot) planted an ancestry cycle. Names the
    /// first repeated id. `ancestors` refuses rather than loop forever or
    /// truncate silently.
    AncestryCycle(BlockId),
    /// A Loro document operation failed (import of a persisted update, or a
    /// placement mutation) — the doc service's boundary into Loro. Names the
    /// Loro error's message; BLOB bytes are never echoed.
    Document(String),
    /// A store (SQLite/sqlx) failure on the migration path of `open`.
    Migration(sqlx::migrate::MigrateError),
    /// Any store (SQLite/sqlx) failure. Read paths return `Result` so a
    /// failure is never silent-empty: `Ok(empty)` is reserved for the
    /// unknown-id and empty-store cases.
    Database(sqlx::Error),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::UnknownParent => write!(
                f,
                "unknown parent block: the referenced parent id was never committed"
            ),
            StoreError::MalformedPayload(detail) => {
                write!(f, "malformed JSON payload: {detail}")
            }
            StoreError::MalformedProvenance(detail) => {
                write!(f, "malformed provenance JSON: {detail}")
            }
            StoreError::UnknownKind(kind) => {
                write!(
                    f,
                    "unknown block kind `{kind}`: expected \"prompt\" or \"response\""
                )
            }
            StoreError::AncestryCycle(id) => write!(
                f,
                "ancestry cycle at block `{id}`: the parent chain revisits a block (out-of-band edit?)"
            ),
            StoreError::Document(detail) => write!(f, "document failure: {detail}"),
            StoreError::Migration(e) => write!(f, "block store migration failure: {e}"),
            StoreError::Database(e) => write!(f, "block store failure: {e}"),
        }
    }
}

impl std::error::Error for StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            StoreError::Database(e) => Some(e),
            StoreError::Migration(e) => Some(e),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for StoreError {
    fn from(e: sqlx::Error) -> Self {
        StoreError::Database(e)
    }
}

impl From<sqlx::migrate::MigrateError> for StoreError {
    fn from(e: sqlx::migrate::MigrateError) -> Self {
        StoreError::Migration(e)
    }
}
