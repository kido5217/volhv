# Design

## Context

The server today is a synchronous CLI: `main` parses clap args, `settings::resolve()` produces validated settings in one pass (single-resolver rule), and `logging::init()` installs tracing. There is no database, no async runtime, no frontend. See proposal.md - Why for motivation; the behavior contract is in `specs/block-store/spec.md` and the `settings` delta.

Constraints carried in (from project memory / PLAN.md): SQLite is the immutable content log and the sole authority's store; Loro (later changes) never holds content; settings values resolve only through `resolve()` — the store must not read env vars itself; sibling ordering is Loro's job, so the store orders nothing but append sequence.

## Goals / Non-Goals

**Goals:**
- A `BlockStore` module with an append-only API proven by integration tests; no HTTP, no user-facing subcommand.
- Schema, migrations, pragmas, and id generation decided once — later changes only add tables additively.
- `[database]` settings section integrated into the existing fail-fast resolver batch.

**Non-Goals:**
- Loro update-log table (sync change), provenance payload and usage/timing columns (LLM-turn change), workspace scoping, FTS, blob/attachment storage, Litestream sidecar, engine abstraction.

## Decisions

### D1: sqlx over SQLite with tokio, not rusqlite
`sqlx` (sqlite feature, runtime queries — no `sqlx::query!` compile-time macros, which would need a live `DATABASE_URL` at build time) + a `tokio` current-thread runtime (`#[tokio::main]` on `main`; clap flow stays sync-style, store calls are awaited). Chosen because sqlx emits tracing events natively (the same facade-alignment argument as choosing tracing over log) and because every later change (axum, WS) is async — a rusqlite/sync start means rewriting the data layer at change 2. Alternative considered: rusqlite + r2d2 (sync, mature) — rejected for the rewrite cost, not capability.

### D2: Connection discipline = the opencode quartet
On every connection: `PRAGMA journal_mode=WAL; synchronous=NORMAL; busy_timeout=5000; foreign_keys=ON`. WAL is what lets later read-heavy consumers (sync catch-up) run beside the single writer; `foreign_keys` is required for the parent-edge FK to mean anything. Verified precedent: opencode v2 `packages/core/src/database/database.ts` runs the same four pragmas at open.

### D3: Schema — one STRICT `block` table, rowid carries history
```sql
CREATE TABLE block (
  id         TEXT NOT NULL PRIMARY KEY,
  parent_id  TEXT REFERENCES block(id),
  kind       TEXT NOT NULL,
  payload    TEXT NOT NULL,
  provenance TEXT,
  created    INTEGER NOT NULL
) STRICT;
CREATE INDEX block_parent_idx ON block(parent_id);
CREATE TRIGGER block_no_update BEFORE UPDATE ON block
  BEGIN SELECT RAISE(ABORT, 'block is append-only'); END;
CREATE TRIGGER block_no_delete BEFORE DELETE ON block
  BEGIN SELECT RAISE(ABORT, 'block is append-only'); END;
```
- TEXT PK keeps the ULID as identity; SQLite still gives the table an implicit rowid, which is the commit-sequence truth (history reads `ORDER BY rowid`, never `created` — timestamps tie and go backwards). `WITHOUT ROWID` rejected: it optimizes PK lookups at the cost of the rowid ordering we depend on.
- Triggers enforce the spec's storage-layer guarantee against hand-edits and future code; the Rust API (D7) enforces it at the interface. Belt and braces per cairn's append-only spec pattern.
- `STRICT` gives type discipline (sqlite.org STRICT docs); `kind` gets no CHECK constraint on purpose — kinds evolve through the Rust enum without migrations.
- Ancestor path = recursive CTE from the given id following `parent_id` to NULL, `UNION ALL` (SQLite rejects recursive CTEs with aggregates), ordered by a depth counter.
- `payload` is opaque JSON validated as well-formed by the store (`serde_json` for the value type and the well-formedness check), shape owned by kinds in later changes; `provenance` exists NULLABLE and stays NULL in this change (decided during exploration).

### D4: ULID ids via `ulid::Generator`, monotonic within a process
The `ulid` crate (v3.x): `BlockStore` holds one `ulid::Generator`, whose `generate()` yields strictly increasing ids (random part incremented inside the same millisecond). Same-millisecond exhaustion returns `Err(Overflow)`; the policy is `commit_overflow_increment` — carry into the next millisecond keeping monotonicity — so ids never regress and no panic path exists. (`MonotonicUlid` is the removed 1.x API — do not reference it; `Generator` is the v3 monotonic type.) Content-hash ids rejected during exploration because grafts must mint *new* nodes for identical content (a hash-as-identity collides with that). `uuid` v7 rejected: ordering is only millisecond-granular, random inside the ms. Crate version pinned at task time against crates.io.

### D5: `sqlite://` URL handling — prefix rule, not `Url` parsing
The resolver stores `database.url` as a string, rejects empty (including the prefix-only `sqlite://`, whose path part is empty), raw/escaped whitespace or control characters, and requires the literal prefix `sqlite://`, treating everything after it as a filesystem path (absolute or cwd-relative). An unsupported-scheme error names `database.url` and quotes the scheme name only — never the rest of the value — mirroring the existing `llm.url` credential-no-echo hardening. `url::Url` is deliberately not used for extraction — it would interpret `./dev.db` as a host and mangle relative paths. A parent-directory create-and-write-probe (reusing the `log.path` helper) runs **only for values actually supplied in the config file**; the compiled default is never probed, mirroring `log.path` whose absent default skips the probe — otherwise a read-only cwd would kill `settings show` on a store nothing opens yet. The scheme prefix is the future engine seam (PLAN.md); only `sqlite` is accepted.

### D6: Migrations — sqlx embedded migrator, crate-root directory
`sqlx::migrate!("./migrations")` — the macro path is relative to the crate root (`server/`), so migrations live at `server/migrations/0001_block.sql` (one file now), run inside `BlockStore::open()`. Idempotent reopen satisfies the bootstrap/durability spec without any CLI migration command. Rollback story: none needed — the store is greenfield, deleting the dev DB file is the revert.

### D7: Lib target, module and API shape
`server` is a bin-only crate today (`Cargo.toml` has only `[[bin]]`), and integration tests link a package's lib target — so this change first introduces `server/src/lib.rs` exposing `settings`, `logging`, `commands`, and the new `store`; `main.rs` becomes a thin binary calling into the lib. Without this, nothing in `server/tests/` can import anything and the entire proof surface is un-buildable; as a side benefit the store API is `pub` in the lib, so no `dead_code` noise reaches the clippy gate.
`server/src/store/`: `mod.rs` (open, pragmas, migrator), `model.rs` (`Block`, `BlockKind {Prompt, Response}`, `BlockDraft` with a `serde_json::Value` payload); migrations at crate-root `server/migrations/` (D6). `BlockStore::open(&Settings)` builds `SqliteConnectOptions` with `.create_if_missing(true)` — sqlx's default is `false` ("a new file will not be created if one is not found"), so without the flag the bootstrap spec fails at the first open — plus the pragma quartet on the same options, then runs the migrator. API: `open(&Settings) -> Result<Self>`, `append(BlockDraft) -> Result<BlockId>`, `get(BlockId)`, `ancestors(BlockId) -> Vec<Block>`, `history() -> Vec<Block>` (commit order). The time-injecting `append_at` is `#[doc(hidden)] pub` — reachable from integration tests (a `pub(crate)` item is invisible to `tests/`), hidden from rustdoc; it is the only way to produce clock-skew history. No `update*`/`delete*` methods exist — the append-only contract is partly a compile-time fact. `append` with an unknown parent fails on the FK, which the API maps to a typed `StoreError::UnknownParent` (single round trip: insert catches FK violation rather than pre-checking, avoiding TOCTOU).

### D8: Settings integration
`Settings` gains `database: DatabaseSettings { url: String }`; the new validation rules join the existing batch-listing-every-violation behavior. Unknown-key detection is a manual per-section `rest` scan (top level, `[llm]`, `[log]` in `settings/mod.rs`) — this change must add the matching `[database]` scan so `database.<bogus>` reports by dotted path like every other section; it does not come for free. `volhv.example.toml` gains the section. `main` gains no new subcommand; nothing else consumes the store in this change (later changes wire it).

### D9: Proof surface = integration tests only
Tests in `server/tests/block_store.rs`, linking the lib target per D7 (`use server::store::…`): happy-path append/get/ancestors/history, unknown kind, FK rejection, restart reopen, clock-skew ordering (inject an old `created` via `#[doc(hidden)]` `append_at`, assert rowid order), rapid-append monotonic id ordering, and trigger enforcement by firing raw `UPDATE`/`DELETE` through the pool's own connection — proving the DB refuses what the API never offers. `tempfile` for per-test databases (dev-dep). WAL siblings (`-wal`/`-shm`) are already covered by the existing `.gitignore` `dev.db*` entry — confirm, don't re-add.

## Risks / Trade-offs

- [tokio arrives early for a CLI with one command] → confined: current-thread runtime, all command code stays sync-style; cost is compile time, not shape.
- [`sqlite://` prefix rule is a hand-rolled validator] → the rule is four checks with named-key errors, tested; a real URL parser mangles filesystem paths and adds a dependency that cannot be trusted with this grammar.
- [Triggers can't stop someone dropping the table] → out of threat model: the operator owns the file; the spec's guarantee is about app paths and accidental misuse, matching every surveyed precedent (cairn).
- [rowid reuse after checkpoint/vacuum] → SQLite never reuses a rowid unless the largest row is deleted; deletes are impossible (trigger), so rowids strictly increase. `VACUUM`, if ever introduced, renumbers — revisit before adding any maintenance job.
- [`ulid::Generator` overflow inside one millisecond] → documented `Overflow` handling with `commit_overflow_increment`: carries into the next ms, preserving order; no panic path (unlike the removed 1.x API); covered by a rapid-append monotonicity test.

## Open Questions

- Per-kind payload JSON shapes (`prompt`/`response` content parts) — deliberately deferred to the LLM-turn change; the store treats payloads as opaque well-formed JSON until a real producer exists.
