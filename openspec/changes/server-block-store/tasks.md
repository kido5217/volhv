# Tasks

## 1. Dependencies and crate structure

- [ ] 1.1 Pin and add dependencies to `server/Cargo.toml`: `sqlx` (features `sqlite`, `runtime-tokio`, no TLS — keep default features; if ever set to `default-features = false`, add `macros`, `migrate`, and `json` explicitly: `migrate!` needs the first two, `json` binds json types; `sqlite` stays bundled, never `sqlite-unbundled`), `tokio` (`rt`, `macros`, `time`), `ulid` (v3, `Generator` API), `serde_json`, dev-dep `tempfile` — verify each latest version against crates.io before pinning; `cargo check` passes
- [ ] 1.2 Introduce a lib target: `server/src/lib.rs` exposing `settings`, `logging`, `commands` (and later `store`); `main.rs` becomes a thin binary calling the lib — required because integration tests in `tests/` link the lib target and the crate is bin-only today; verify all existing unit tests still run and `cargo clippy` is clean
- [ ] 1.3 Convert `main` to `#[tokio::main(flavor = "current-thread")]` keeping the clap/settings/logging flow sync-style; verify `cargo run -- settings show` still prints resolved settings and existing tests pass
- [ ] 1.4 Run `git check-ignore -v dev.db dev.db-wal dev.db-shm` and confirm all three match the existing `.gitignore` `dev.db*` rule; add nothing unless a gap is found

## 2. Settings: [database] section

- [ ] 2.1 Add `database: DatabaseSettings { url }` to the resolved settings with compiled default `sqlite://./dev.db`, updated for the new field everywhere `Settings` is constructed (struct literals in `settings/mod.rs`, `commands/settings_show.rs`, `logging.rs` tests — `Settings` has no `Default`); unit tests: absent section yields default, file value overrides
- [ ] 2.2 Implement fail-fast shape validation joining the existing violation batch: non-string ("expected a string"), empty value, prefix-only `sqlite://` (empty path part), missing `sqlite://` prefix (error states the required prefix), unsupported scheme (error names `database.url` and the scheme token only — test `postgres://user:SENTINEL@h/db` asserting `SENTINEL` appears nowhere, mirroring the existing `llm.url` credential tests), control characters raw or escaped, leading/trailing whitespace raw or escaped; interior whitespace must resolve fine (test `sqlite:///home/me/My Projects/dev.db`); tests cover each named-key error and the multi-violation batch
- [ ] 2.3 Absolutize the supplied/default path part against the resolve-time cwd exactly like `log.path`, storing the reconstructed absolute `sqlite://<abs>` string; tests: `sqlite://./dev.db` resolves to a path under the resolution cwd; resolved value is passed to `SqliteConnectOptions::from_str` without further rewriting (assert the from_str round-trip keeps the filename)
- [ ] 2.4 Implement the usability probe for file-supplied values only (reuse the `log.path` create-and-write probe helper; the compiled default is never probed); tests: unwritable supplied location names `database.url`, and no-config resolution succeeds from a read-only directory
- [ ] 2.5 Add the `[database]` unknown-key `rest` scan alongside the existing top-level/`llm`/`log` scans; test that `database.<bogus>` in the config fails startup naming the dotted path
- [ ] 2.6 Add the `[database]` section to `volhv.example.toml` (default value, commented like sibling examples); test that resolving the example file succeeds; confirm `settings show` output is unchanged (golden test stays green — no display surface)

## 3. Store module: schema, open, append, query

- [ ] 3.1 Create `server/src/store/` and crate-root `server/migrations/0001_block.sql` (design D3 DDL: STRICT table, parent FK + index, no-update/no-delete triggers; write the file LF-only and add a `.gitattributes` rule `*.sql text eol=lf` — sqlx embeds a content hash and CRLF drift reruns/rejects migrations); implement `BlockStore::open(&Settings)` via `SqliteConnectOptions::from_str(url)` with `.create_if_missing(true)` (sqlx default is false) plus the pragma quartet (WAL, `synchronous=NORMAL`, `busy_timeout=5000`, `foreign_keys=ON`), running `sqlx::migrate!("./migrations")`; expose the module through the lib (1.2); tests: first open at a fresh temp path creates exactly that db file (assert nothing else appears in the temp root or cwd), `PRAGMA journal_mode` introspects `wal`, empty store lists no blocks
- [ ] 3.2 Implement `model.rs`: `BlockKind { Prompt, Response }` with string parse/serialize (unknown string fails), `Block`, `BlockDraft` carrying the payload as JSON text; ids from one `Mutex<ulid::Generator>` held by `BlockStore` with `commit_overflow_increment` policy, guard released before any await; tests: unknown kind string rejected, rapid consecutive appends yield strictly increasing ids
- [ ] 3.3 Implement `append(&self, BlockDraft) -> Result<Block>` (single txn; validates payload well-formedness via `serde_json::from_str` then persists the exact text; public form stamps `created` = now in unix ms; `append_at(BlockDraft, created_ms)` is `#[doc(hidden)] pub` so `tests/` can reach it — `pub(crate)` is invisible to integration tests) and `get(id) -> Result<Option<Block>>` (unknown id `Ok(None)`); FK violation on unknown parent maps to typed `StoreError::UnknownParent` from the failed insert itself (no pre-check); tests in `server/tests/block_store.rs` via the lib target: append/get round-trips payload text byte-identically (key-order-shuffled and number-formatting fixtures), unknown parent leaves nothing committed, unknown kind rejected at draft construction, malformed payload rejected
- [ ] 3.4 Implement `ancestors(id)` as a `UNION ALL` recursive CTE with depth ordering, nearest-first (`Vec<Block>`, empty for unknown id), and commit-ordered `history()`; tests: 3-block chain returns deepest-to-root, root path is itself, two independent root chains coexist, `append_at` with decreasing `created` values still yields append-order history

## 4. Immutability and durability proofs

- [ ] 4.1 Trigger enforcement tests: raw `UPDATE block ...` and `DELETE FROM block` executed through a pool connection both fail with an error, and the block remains retrievable with unchanged content
- [ ] 4.2 Restart durability test: commit blocks, drop the `BlockStore`, reopen at the same path, blocks retrievable, a further append gets a rowid strictly greater than all previous and `history()` still reads append order (rowid monotonicity is the invariant the whole ordering story rests on; only `VACUUM` can break it — design risk note), and the reopened store still refuses raw UPDATE/DELETE

## 5. Integration checks

- [ ] 5.1 Full gate: `cargo build`, `cargo clippy`, `cargo test` green; grep confirms no `env::var` and no `std::env::current_dir` outside the settings resolver; `openspec validate server-block-store --strict` reports no errors

## Workflow follow-up

- Review gate (fresh-subagent review pass over the working tree) before any commit; this repo lands units via PR — branch, push, PR, merge after review and approval
- Archive the change after implementation is applied and verified
