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
`sqlx` (sqlite feature, runtime queries — no `sqlx::query!` compile-time macros, which would need a live `DATABASE_URL` at build time) + a `tokio` current-thread runtime (`#[tokio::main]` on `main`; clap flow stays sync-style, store calls are awaited). Chosen because sqlx emits tracing natively (`sqlx-core` 0.9.1 depends on `tracing` unconditionally) and because every later change (axum, WS) is async — a rusqlite/sync start means rewriting the data layer at change 2. Alternative considered: rusqlite + r2d2 (sync, mature) — rejected for the rewrite cost, not capability.

### D2: Connection discipline = the opencode quartet
On every connection: `PRAGMA journal_mode=WAL; synchronous=NORMAL; busy_timeout=5000; foreign_keys=ON`. WAL is what lets later read-heavy consumers (sync catch-up) run beside the single writer; `foreign_keys` is required for the parent-edge FK to mean anything. Pool concurrency stays as-is: multiple connections serialize writers through SQLite's locking plus `busy_timeout`, so "single writer" is an emergent property of the pragmas, not a pool-size constraint. Verified precedent: opencode v2 `packages/core/src/database/database.ts` runs the same four pragmas at open.

### D3: Schema — one STRICT `block` table, rowid carries history
```sql
CREATE TABLE block (
  id         TEXT NOT NULL PRIMARY KEY,
  parent_id  TEXT REFERENCES block(id),
  kind       TEXT NOT NULL,
  payload    TEXT NOT NULL,
  provenance TEXT,
  created    INTEGER NOT NULL               -- unix milliseconds, display only
) STRICT;
CREATE INDEX block_parent_idx ON block(parent_id);
CREATE TRIGGER block_no_update BEFORE UPDATE ON block
  BEGIN SELECT RAISE(ABORT, 'block is append-only'); END;
CREATE TRIGGER block_no_delete BEFORE DELETE ON block
  BEGIN SELECT RAISE(ABORT, 'block is append-only'); END;
CREATE TRIGGER block_no_overwrite BEFORE INSERT ON block
  BEGIN SELECT RAISE(ABORT, 'block is append-only') FROM block WHERE id = NEW.id; END;
```
- TEXT PK keeps the ULID as identity; SQLite still gives the table an implicit rowid, which is the commit-sequence truth (history reads `ORDER BY rowid`, never `created` — timestamps tie and go backwards). `WITHOUT ROWID` rejected: it optimizes PK lookups at the cost of the rowid ordering we depend on.
- Triggers enforce the spec's storage-layer guarantee against hand-edits and future code; the Rust API (D7) enforces it at the interface. Belt and braces per cairn's append-only spec pattern. The third trigger is load-bearing: `INSERT OR REPLACE` deletes the conflicting row via conflict resolution, and SQLite fires delete triggers for REPLACE-induced deletes **iff recursive triggers are enabled — default OFF** (sqlite.org/lang_conflict.html), so without it a hand-run `INSERT OR REPLACE` silently swaps a block's content and rowid past the UPDATE/DELETE triggers. A BEFORE INSERT trigger runs before conflict resolution, so duplicate-id inserts abort with the same message regardless of OR-clause.
- `STRICT` gives type discipline (sqlite.org STRICT docs); `kind` gets no CHECK constraint on purpose — kinds evolve through the Rust enum without migrations.
- Ancestor path = recursive CTE from the given id following `parent_id` to NULL, `UNION ALL` (SQLite rejects recursive CTEs with aggregates), ordered by a depth counter.
- `payload` is stored as the caller's exact JSON text; well-formedness is checked at append via `serde_json::from_str::<Value>` and the text is what gets persisted and returned — byte-exact round-trip, no normalization (deliberate: `serde_json::Value`'s `BTreeMap` would silently sort keys and normalize numbers, and the content log keeps the producer's bytes). `provenance` exists NULLABLE and stays NULL in this change (decided during exploration).

### D4: ULID ids via `ulid::Generator`, ordered by assignment — not the commit clock
The `ulid` crate (v3.x): `BlockStore` holds one `Mutex<ulid::Generator>`, whose `generate()` yields strictly increasing ids (random part incremented inside the same millisecond); the guard is acquired, one id taken, and released before any `await` — std's `MutexGuard` is explicitly `!Send` — unconditionally, independent of `T`'s auto-traits (std docs, `impl<T: ?Sized> !Send for MutexGuard`; `T: Sync` only ever makes the guard `Sync`, never `Send`), so a held guard makes any future holding it `!Send`, which would poison the Send-future requirement every later axum handler will carry; and a blocking-lock guard held across a yield is the `await_holding_lock` anti-pattern regardless. `Generator::generate()` needs `&mut`, so: take one id, release. Same-millisecond exhaustion surfaces as `Overflow` at the raw-generator boundary (exact v3 hand-off shape — caller-resolved `Err` vs construction-time policy — confirmed at pin time, task 3.2); the policy is `commit_overflow_increment` — carry into the next millisecond keeping monotonicity — so ids never regress and no panic path exists. (`MonotonicUlid` is the removed 1.x API — do not reference it; `Generator` is the v3 monotonic type.) Scope rule, stated once: **rowid/`history()` is the only commit-order authority**; ids are sortable assignment stamps that equal commit order only for sequential appends — concurrent appends may interleave assignment and commit, and nothing may sort by id (spec: "Unique sortable ids"). Content-hash ids rejected during exploration because grafts must mint *new* nodes for identical content (a hash-as-identity collides with that). `uuid` v7 rejected: ordering is only millisecond-granular, random inside the ms. Crate version pinned at task time against crates.io.

### D5: `sqlite://` URL handling — prefix rule, reject parser-reinterpreted characters, absolutize at resolve
The resolver validates `database.url` as a string: reject non-string ("expected a string", existing convention), empty (including the prefix-only `sqlite://`), missing the literal `sqlite://` prefix (error names the scheme token alone when one is present, never echoes the value's remainder — mirroring the `llm.url` credential-no-echo tests), control characters raw or escaped, leading/trailing whitespace raw or escaped, and path parts containing `?`, `#`, or `%` or equal to `:memory:`. Rationale for the last set: sqlx 0.9.1's `from_str` does not WHATWG-parse (spaces genuinely survive — verified in `sqlx-sqlite/src/options/parse.rs`), but it **percent-decodes the filename** and **splits the query at `?`** (`?mode=ro` would silently open read-only; `%20` would open a different path; `:memory:` is special-cased only as the exact undecoded string and absolutization would break that), so those characters are silent-path-substitution channels — exactly the class the hand-rolled rule exists to exclude. With them rejected, every accepted value survives the verbatim handoff to `from_str` unchanged, and the spec's "literal path" promise holds at the open boundary. Interior whitespace stays legal (paths like `My Projects` are legitimate; the `llm.url` blanket whitespace ban exists because WHATWG URL parsing silently relocates hosts, a hazard absent here). Resolution then absolutizes the path part against the resolve-time cwd — the `log.path` join rule plus dropping `.` (CurDir) components, so the default `./dev.db` resolves to exactly `<cwd>/dev.db` — and stores the reconstructed absolute `sqlite://<abs>` string, **re-checked against the same `?`/`#`/`%`/`:memory:` denylist**: the cwd itself can introduce those characters, and only a post-absolutization check keeps the "no accepted value can be reinterpreted at open" promise true (a violating cwd fails startup naming `database.url`). The stored string is then passed verbatim to `SqliteConnectOptions::from_str`. A parent-directory create-and-write-probe (reusing the `log.path` helper) runs **only for values actually supplied in the config file**; the compiled default is never probed, mirroring `log.path` — otherwise a read-only cwd would kill `settings show` on a store nothing opens yet. Until a change actually opens the store, `BlockStore::open`'s error is the only backstop for an unusable default location — that obligation is handed to the change that opens it. The scheme prefix is the future engine seam (if another engine ever arrives, a new prefix validates through the same resolver with no schema or API change); only `sqlite` is accepted.

### D6: Migrations — sqlx embedded migrator, crate-root directory
`sqlx::migrate!("./migrations")` — the macro path is relative to the crate root (`server/`), so migrations live at `server/migrations/0001_block.sql` (one file now), run inside `BlockStore::open()`. Tooling story pinned: the embedded migrator is the only migration mechanism at runtime; the dev shell's `sqlx-cli` and its exported `DATABASE_URL` are dev conveniences — run any `sqlx migrate` command from `server/` so it finds `server/migrations/`, never from the repo root (it would create a stray root `migrations/`). Keep sqlx's bundled SQLite (`sqlite` feature, never `sqlite-unbundled`): the Nix sqlite stays out of the build graph. Idempotent reopen satisfies the bootstrap/durability spec without any CLI migration command. Rollback story: none needed — the store is greenfield, deleting the dev DB file is the revert.

### D7: Lib target, module and API shape
`server` is a bin-only crate today (`Cargo.toml` has only `[[bin]]`), and integration tests link a package's lib target — so this change first introduces `server/src/lib.rs` exposing `settings`, `logging`, `commands`, and the new `store`; `main.rs` becomes a thin binary calling into the lib. Without this, nothing in `server/tests/` can import anything and the entire proof surface is un-buildable; as a side benefit the store API is `pub` in the lib, so no `dead_code` noise reaches the clippy gate.
`server/src/store/`: `mod.rs` (open, options, migrator), `model.rs` (`Block`, `BlockKind {Prompt, Response}`, `BlockDraft { parent_id: Option<BlockId>, kind, payload: String }` — payload text per D3); migrations at crate-root `server/migrations/` (D6). `BlockStore::open(&Settings)` takes the resolved url string, `SqliteConnectOptions::from_str`s it (D5), applies `.create_if_missing(true)` — sqlx's default is `false` ("a new file will not be created if one is not found"), so without the flag the bootstrap spec fails at the first open — plus the pragma quartet on the same options, then runs the migrator; it holds a `SqlitePool` and a `Mutex<ulid::Generator>`. API, all `async`, receiver `&self` throughout (pool and Mutex are interior-mutable): `open(&Settings) -> Result<Self>`, `append(BlockDraft) -> Result<Block>`, `get(id) -> Result<Option<Block>>` (unknown id is `Ok(None)`, not an error), `ancestors(id) -> Result<Vec<Block>>` (empty vec for an unknown id, ordered nearest-first, depth-capped by chain length), `history() -> Result<Vec<Block>>` (commit order) — read paths return `Result` so a store failure is never silent-empty; `Ok(empty)` is reserved for the unknown-id/empty-store cases, and every `Err` names a store failure, and `#[doc(hidden)] pub append_at(BlockDraft, created_ms)` — reachable from integration tests (a `pub(crate)` item is invisible to `tests/`), hidden from rustdoc, the only way to produce clock-skew history. No `update*`/`delete*` methods exist — the append-only contract is partly a compile-time fact. `append` with an unknown parent fails on the FK, which the API maps to a typed `StoreError::UnknownParent` (single round trip: insert catches FK violation rather than pre-checking, avoiding TOCTOU).

### D8: Settings integration
`Settings` gains `database: DatabaseSettings { url: String }`; the new validation rules join the existing batch-listing-every-violation behavior. Unknown-key detection is a manual per-section `rest` scan (top level, `[llm]`, `[log]` in `settings/mod.rs`) — this change must add the matching `[database]` scan so `database.<bogus>` reports by dotted path like every other section; it does not come for free. `volhv.example.toml` gains the section. `main` gains no new subcommand; nothing else consumes the store in this change (later changes wire it).

### D9: Proof surface = integration tests only
Tests in `server/tests/block_store.rs`, linking the lib target per D7 (`use server::store::…`): happy-path append/get/ancestors/history, unknown kind, malformed payload, FK rejection, restart reopen (including: after reopen, a further append's rowid strictly exceeds all previous and `history()` still reads append order), clock-skew ordering (inject an old `created` via `#[doc(hidden)]` `append_at`, assert rowid order), rapid-append monotonic id ordering, byte-exact payload text round-trip, and trigger enforcement by firing raw `UPDATE`/`DELETE` and an `INSERT OR REPLACE` on an existing id through the pool's own connection — proving the DB refuses what the API never offers. `tempfile` for per-test databases (dev-dep). WAL siblings (`-wal`/`-shm`) are already covered by the existing `.gitignore` `dev.db*` entry — confirm, don't re-add.

## Risks / Trade-offs

- [tokio arrives early for a CLI with one command] → confined: current-thread runtime, all command code stays sync-style; cost is compile time, not shape.
- [`sqlite://` prefix rule is a hand-rolled validator] → the rule rejects every character sqlx's parser reinterprets (`?`, `#`, `%`, exact `:memory:`; D5, verified against sqlx 0.9.1 `parse.rs`), plus the shape rules, all with named-key errors; absolutizing at resolve time removes the relative-path disagreement. What a future sqlx version adds to its parser is mitigated by the denylist being derived from the substitution *class*, not one vendor version.
- [Unprobed compiled default fails only at first real open] → deliberate (keeps `settings show` alive in a read-only cwd); the obligation transfers to the change that opens the store (D5).
- [Id order can diverge from commit order under concurrency] → declared in the spec and D4: rowid/`history()` is the only commit-order authority; ids are assignment stamps. Anyone tempted to sort by id is reading against the contract.
- [Triggers can't stop someone dropping the table] → out of threat model: the operator owns the file; the spec's guarantee is about app paths and accidental misuse, matching every surveyed precedent (cairn).
- [rowid reuse after checkpoint/vacuum] → SQLite never reuses a rowid unless the largest row is deleted; deletes are impossible (trigger), so rowids strictly increase. `VACUUM`, if ever introduced, renumbers — revisit before adding any maintenance job.
- [`ulid::Generator` overflow inside one millisecond] → documented `Overflow` handling with `commit_overflow_increment`: carries into the next ms, preserving order; no panic path (unlike the removed 1.x API); covered by a rapid-append monotonicity test.

## Open Questions

- Per-kind payload JSON shapes (`prompt`/`response` content parts) — deliberately deferred to the LLM-turn change; the store treats payloads as opaque well-formed JSON text until a real producer exists.
