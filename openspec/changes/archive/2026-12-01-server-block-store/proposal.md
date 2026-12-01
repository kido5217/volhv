# Proposal

## Why

Every capability after this one — LLM turns, Loro sync, the canvas — commits content as immutable blocks in a SQLite append-only log, the write side of the Loro/SQLite immutability line. That store is the spine of the whole build order (PLAN.md step 1) and nothing else can be proven until it exists.

## What Changes

- New `block-store` capability: an append-only block store in SQLite — blocks carry an opaque id, an optional parent edge, a kind, a JSON payload, and a creation time; commits can never be modified or deleted, enforced at both the Rust API surface and the database layer.
- Ancestor-path query over parent edges (iterative parent walk), forest roots, append-sequence ordering independent of wall-clock time.
- Modified `settings` capability: a new `[database]` section with one `url` setting (default `sqlite://./dev.db`), validated fail-fast like every other setting.
- New runtime dependencies: sqlx (SQLite), `serde_json`, `tokio`, and an id-generation crate (pinned at task time); migrations run automatically when the store opens.
- No HTTP surface, no user-facing CLI subcommand, no Loro table — this change is proven by integration tests only (scope decisions below).

## Capabilities

### New Capabilities

- `block-store`: immutable block persistence — append, ancestor path, forest roots, immutability enforcement, id generation, ordering semantics, schema bootstrap.

### Modified Capabilities

- `settings`: adds the `[database]` section (single `url` key, compiled default, sqlite-scheme validation, fail-fast with key-named errors). No existing requirement changes.

## Impact

- `server` gains a public lib target (`src/lib.rs` exposing `settings`, `logging`, `commands`, `store`; `main.rs` becomes a thin binary) — integration tests can only link a lib, and the current crate is bin-only.
- `tokio` (current-thread runtime) enters the binary; command flow stays sync-style.
- New module `server/src/store/` (schema, migrations, store API) in the `server` crate; migrations at crate-root `server/migrations/`.
- `server/src/settings/` gains the `[database]` section in the resolver; `volhv.example.toml` gains the section.
- `server/Cargo.toml` gains sqlx (runtime, no macros requiring a live DB at build time), `serde_json`, `tokio` (async runtime for sqlx), and the id crate — versions pinned against crates.io during implementation tasks.
- Database file defaults to `./dev.db` beside the current cwd; no changes to logging or LLM settings.
- Out of scope (deliberate, from explored decisions): Loro update-log table (lands with the sync change), `provenance` population and usage/timing columns (LLM-turn change), `workspace_id` scoping, sibling ordering (Loro's job), HTTP/WS endpoints.
