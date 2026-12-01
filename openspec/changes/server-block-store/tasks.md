# Tasks

## 1. Dependencies and crate structure

- [ ] 1.1 Pin and add dependencies to `server/Cargo.toml`: `sqlx` (features `sqlite`, `runtime-tokio`, no TLS — keep default features, or add `macros` and `migrate` explicitly: `sqlx::migrate!` needs both and sqlx's "pick a runtime" examples invite `default-features = false`), `tokio` (`rt`, `macros`, `time`), `ulid` (v3, `Generator` API), `serde_json`, dev-dep `tempfile` — verify each latest version against crates.io before pinning; `cargo check` passes
- [ ] 1.2 Introduce a lib target: `server/src/lib.rs` exposing `settings`, `logging`, `commands` (and later `store`); `main.rs` becomes a thin binary calling the lib — required because integration tests in `tests/` link the lib target and the crate is bin-only today; verify all existing unit tests still run and `cargo clippy` is clean
- [ ] 1.3 Convert `main` to `#[tokio::main(flavor = "current-thread")]` keeping the clap/settings/logging flow sync-style; verify `cargo run -- settings show` still prints resolved settings and existing tests pass
- [ ] 1.4 Confirm the existing `.gitignore` entry `dev.db*` already covers the WAL siblings (`-wal`/`-shm`); add nothing unless a gap is found; verify `git status` stays clean after a store-creating test run

## 2. Settings: [database] section

- [ ] 2.1 Add `database: DatabaseSettings { url }` to the resolved settings with compiled default `sqlite://./dev.db`; unit tests: absent section yields default, file value overrides
- [ ] 2.2 Implement fail-fast shape validation joining the existing violation batch: empty value, prefix-only `sqlite://` (empty path part), missing `sqlite://` prefix (error names `database.url` and states the scheme name only — test `postgres://user:SENTINEL@h/db` and assert `SENTINEL` never appears, mirroring the existing `llm.url` credential tests), raw/escaped whitespace or control characters; tests cover each named-key error and the multi-violation batch
- [ ] 2.3 Implement the usability probe for file-supplied values only (reuse the `log.path` create-and-write probe helper; the compiled default is never probed); tests: unwritable supplied location names `database.url`, and no-config resolution succeeds from a read-only directory
- [ ] 2.4 Add the `[database]` unknown-key `rest` scan alongside the existing top-level/`llm`/`log` scans; test that `database.<bogus>` in the config fails startup naming the dotted path
- [ ] 2.5 Add the `[database]` section to `volhv.example.toml` (default value, commented like sibling examples); test that resolving the example file succeeds

## 3. Store module: schema, open, append, query

- [ ] 3.1 Create `server/src/store/` and crate-root `server/migrations/0001_block.sql` (design D3 DDL: STRICT table, parent FK + index, no-update/no-delete triggers; write the file LF-only and add a `.gitattributes` rule `*.sql text eol=lf` — sqlx embeds a content hash and CRLF drift reruns/rejects migrations); implement `BlockStore::open(&Settings)` on `SqliteConnectOptions` with `.create_if_missing(true)` (sqlx default is false) plus the pragma quartet (WAL, `synchronous=NORMAL`, `busy_timeout=5000`, `foreign_keys=ON`), running `sqlx::migrate!("./migrations")`; expose the module through the lib (1.2); tests: first open at a fresh temp path creates the db file, `PRAGMA journal_mode` introspects `wal`, empty store lists no blocks
- [ ] 3.2 Implement `model.rs`: `BlockKind { Prompt, Response }` with string parse/serialize (unknown string fails), `Block`, `BlockDraft` with a `serde_json::Value` payload; ids from one `ulid::Generator` held by `BlockStore` with `commit_overflow_increment` policy; tests: unknown kind string rejected, rapid consecutive appends yield strictly increasing ids
- [ ] 3.3 Implement `append` (single txn; public form stamps `created` = now; `append_at` takes an explicit time and is `#[doc(hidden)] pub` so `tests/` can reach it — `pub(crate)` is invisible to integration tests) and `get`; FK violation on unknown parent maps to typed `StoreError::UnknownParent` from the failed insert itself (no pre-check); tests in `server/tests/block_store.rs` via the lib target: append/get round-trips payload exactly, unknown parent leaves nothing committed, unknown kind rejected at draft construction
- [ ] 3.4 Implement `ancestors(id)` as a `UNION ALL` recursive CTE with depth ordering, nearest-first, and commit-ordered `history()`; tests: 3-block chain returns deepest-to-root, root path is itself, two independent root chains coexist, `append_at` with decreasing `created` values still yields append-order history

## 4. Immutability and durability proofs

- [ ] 4.1 Trigger enforcement tests: raw `UPDATE block ...` and `DELETE FROM block` executed through a pool connection both fail with an error, and the block remains retrievable with unchanged content
- [ ] 4.2 Restart durability test: commit blocks, drop the `BlockStore`, reopen at the same path, blocks retrievable, appends continue (id ordering across reopen needs no guarantee beyond uniqueness), and the reopened store still refuses raw UPDATE/DELETE

## 5. Integration checks

- [ ] 5.1 Full gate: `cargo build`, `cargo clippy`, `cargo test` green; grep confirms no `env::var` outside the settings resolver; `openspec validate server-block-store --strict` reports no errors

## Workflow follow-up

- Review gate (fresh-subagent review pass over the working tree) before any commit; this repo lands units via PR — branch, push, PR, merge after review and approval
- Archive the change after implementation is applied and verified
