# Proposal

## Why

volhv is an LLM harness where work on a project happens through queries to an LLM and must survive across machines, reloads, and interrupted streams. Today nothing exists: we need to fix the core data model — what a project is, what is stored, what is mutable — before any schema, API, or UI can be built, because every downstream choice (SQLite tables, Loro document surface, context assembly, the Vue Flow canvas) falls out of it.

## What Changes

- Establish **project state as a block graph**: a project's main dialog (the trunk) and any number of branches are ordered lists of immutable blocks; any block can fork a new branch; work done on a branch can be promoted ("grafted") into the trunk as a new block.
- Establish the **block as the atom of work**: one query + one streamed response + provenance, immutable once complete; a block may accumulate **forms** (regenerations) with one active form picked by opinion.
- Establish **context assembly**: an LLM query sees exactly the ancestor chain from the root to the source block, using each block's active form ("what does the next query see" is a graph walk, never an ad-hoc decision).
- Establish **server-authoritative state with disposable clients**: the server holds the canonical Loro replica and the SQLite event log; browsers sync over WebSocket with version-vector catch-up and can be replaced mid-stream from any host without losing any committed state ("teleport").
- Establish the **single-operator** model: no accounts; state is one namespace.
- Dev environment as a side effect: `flake.nix` / `.envrc` / `.gitignore` (pinned nixos-unstable toolchain: Rust, Node 24 + pnpm, sqlx-cli, just) — infrastructure, not spec-bearing behavior.

## Capabilities

### New Capabilities

- `block-graph`: project state as blocks, branches, forking, forms, grafting, and the ancestor-path rule for LLM context.
- `state-sync`: server-held canonical state, browser replicas over WebSocket, version-vector catch-up, mid-stream continuity, viewport/focus as shared mutable state, single-operator access.

### Modified Capabilities

(none — no specs exist yet)

## Impact

- New SQLite schema (block table as append-only event log: prompts, responses, usage, provenance) and new Loro document surface (branch ordering, block refs, active-form pointers, fork edges, viewport).
- Axum backend gains the sync endpoint (Loro WebSocket sync + ephemeral stream channel) and the LLM provider call path.
- Nuxt frontend is a Vue Flow canvas consuming replicas only; no browser-authoritative state anywhere.
- Dependencies: `loro` (Rust + JS), `sqlx` (sqlite), `axum`, `comrak`, `vue-flow`, `streamdown-vue`; dev toolchain pinned in `flake.nix`.
- No breaking changes — greenfield.
