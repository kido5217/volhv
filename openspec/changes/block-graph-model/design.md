# Design

## Context

Greenfield repo; see `proposal.md` for motivation. The behavioral requirements live in the `block-graph` and `state-sync` specs. Constraints that shape everything below: a browser can die and be replaced from a different host at any instant, including mid-LLM-stream; one operator, no accounts; the frontend is a pan/zoom Vue Flow canvas on which the whole block graph is visible at once — branches grow horizontally (git-graph geometry), nothing is drilled into.

## Goals / Non-Goals

**Goals:**
- One flat, immutable block store; all mutability confined to a small "opinion" surface (order, attachment, active form, focus).
- Context for every LLM call is derivable from the graph — no session-implicit state.
- Handoff/teleport is a property of the data model, not a feature.

**Non-Goals:**
- Multi-user collaboration, authn/z beyond a future single bearer token, billing/quota.
- Workflow authoring as graphs (the graph is conversation lineage, not an executable workflow editor).
- Prompt-engineering features (templates, tool schemas) — provider layer is deferred.

## Decisions

### D1 — Storage split at the immutability boundary
Blocks (prompt, response, model, usage, timing, provenance) are immutable once their stream completes → SQLite rows, an append-only event log. Mutables — branch order, block refs, fork edges, active-form pointers, viewport — are opinions, and opinions must merge → one Loro doc **per project**. Blocks are referenced by UUID.
*Commit ordering:* the block row lands in SQLite first, then the Loro insert. On restart the server reconciles any committed block rows missing from the doc projection (SQLite is the authority), so a crash between the two durable writes cannot silently drop a block.
*Rejected:* everything-in-Loro (token-level op churn, weak aggregate queries for echarts) · everything-in-SQL (reinvent sync/merge; no mid-edit convergence).
*Why per-project docs:* sync and handoff are per-project; the browser subscribes to exactly the doc it renders; project enumeration is trivial SQL rows.

### D2 — The graph stays a tree; graft is cherry-pick
Branching: any block may gain child branches (fork edge); the branch's seed appears in the branch as a **reference to the same block**. The tree invariant in exact form: **every block has exactly one parent edge**; membership of a seed in a branch listing is a reference, not a second parent. Grafting work from a branch into the trunk creates a **new block** (content mirroring the source's active form, `grafted_from: <block id>` in provenance) appended to the trunk list — only grafting mints new ids.
*Rejected:* shared-id graft (the source would gain a second parent — its fork position **and** a trunk position — making "ancestors of X" depend on which list asks: poisons D3); copy-on-fork at branch creation (duplicates content, severs lineage).
*Consequences accepted:* deleting a branch prunes its subtree of sub-branches (branch deletion cascades; seeds shared with surviving dialogs and grafted blocks are structurally outside the pruned subtree); grafted blocks carry no branch context — **only self-sufficient work survives promotion**, a discipline, not a defect.

### D3 — Context = ancestor path, active forms only
An LLM query at block X sees: blocks on the unique path root→X, each rendered as its active form, in order. Sibling branches and unselected alternatives contribute nothing (Finder's rule: unopened folders don't ride along).
*Rejected:* hermetic-per-branch (model forgets why you drilled); full-project dump into the prompt (token cost, relevance decay).
*Scope of the rule:* ancestor-path governs **conversational model context only**; analytics and export projections (echarts aggregates over every recorded call) read the full event log by design.
Explicit cross-branch citation is additive later — ids already exist, no schema support needed now.

### D4 — Streaming rides an ephemeral channel; stream-end is a single commit
Response tokens stream to connected browsers over a plain WebSocket channel (Loro awareness-style, ephemeral). At stream-end: block row inserted in SQLite + ref inserted into the Loro doc — one commit, ordered per D1. CRDT never sees per-token ops.
Mid-stream handoff: the server keeps the in-flight buffer, so a browser arriving mid-stream receives the partial response then subscribes to the tail.
*Rejected:* streaming into the Loro text tree (correct but ~1 CRDT op per token); REST-snapshot + poll resume (drifts from the live stream, reinvents version vectors).

### D5 — Server is the only replica with authority; browsers are caches
The server holds the canonical Loro replica per project plus encoded checkpoints (`LoroDoc::encode`) + trailing changes for durability. Browser replicas sync via Loro's native version-vector protocol over WebSocket; a fresh browser announces the zero vector and receives the full doc. Disconnect/reconnect = gap diff, no bespoke resume protocol.
*Cache semantics:* browsers hold no unique durable data. The in-memory buffer of opinion edits made while disconnected is **best-effort** — it merges if it survives to reconnect, and dies with the browser; convergence guarantees apply to delivered state, buffering is not durability.
*Checkpoint policy:* encode a checkpoint when pending uncheckpointed changes exceed a configurable threshold (default 512) or on stream-idle, whichever comes first; recovery = newest checkpoint + replay of trailing changes, so replay cost is bounded by the threshold.

### D6 — Forms: new row + mutable pointer
A regeneration creates a new immutable **form** (a form row in the append-only store; the block keeps its id and lineage) and moves the active-form pointer in the Loro doc. "B3" means its active form. Pinning from one browser while another streams is a normal CRDT merge. Distinct from the other identity rules: forms belong to the same block; a branch seed is shared by reference (D2); only grafting mints a new block.
*Rejected:* mutating the block row (breaks D1 and the event-log semantics echarts reads).

### D7 — Viewport is a first-class mutable record
Camera (x, y, zoom), focused branch, and focused block live as a per-project slot in the Loro doc (awareness-style is acceptable for raw camera jitter; the *focus* record must be durable). Closing browser1 and opening browser2 restores content by sync and situation by this record — "teleport" costs no other machinery.

### D8 — Single-operator boundary
One namespace; no user table; doc ids are project ids. If exposed beyond localhost/LAN, a single static bearer token checked in Axum middleware gates API + WS identically. Deferred until exposure is real.

### D9 — Toolchain: single nixpkgs input
`flake.nix` pins nixos-unstable (lockfile); nixpkgs ships rustc/cargo/clippy/rustfmt/rust-analyzer 1.99.1, `sqlx-cli` 0.9.1 pre-built with sqlite features, nodejs 24.x (Nuxt 4 `engines` allows `^24.15.0`), pnpm 12, bun, just. pnpm is the frontend package manager (Nuxt-ecosystem default; lockfile authority), bun optional as script runner.
*Rejected:* rust-overlay/fenix (an extra input to re-achieve what nixpkgs already pins) · npm/corepack-managed pnpm (network-at-install, version thrash).

## Risks / Trade-offs

- [Two durable stores (SQLite rows + Loro checkpoints) commit one logical block] → write order and restart reconciliation per D1: SQLite first, doc projection repaired from the log; SQLite is authority, so the doc is a repairable projection, never a second truth.
- [Graft attempted while source block is still streaming] → graft is only legal on committed blocks; the commit of D4 is the atomic moment after which promotion is defined.
- [Deep ancestor chains overflow context windows] → truncation policy is an open question (below); the path rule itself stays stable, only the windowing will gain policy.
- [SQLite single writer vs. concurrent streams] → WAL mode; block inserts are end-of-stream single writes, well under any realistic contention.
- [Loro JS/Rust version skew between server and browser replicas] → both sides pinned by the same lockfile + one `package.json`/`Cargo.toml` bump task; protocol mismatch is loud at handshake.
- [Tree topology hides sibling comparisons users may want] → geometry already renders branches side by side; anything deeper is a UI concern, not a data-model change.

## Migration Plan

Greenfield: `sqlx migrate` baselines the block/branch/provenance tables; Loro docs are created per project on first write. No legacy state; rollback = drop `dev.db` + doc checkpoints.
Exposure change (only if the server ever leaves localhost/LAN, D8): one static bearer token from env/config, constant-time compare at the HTTP **and** WebSocket edges, 401/upgrade-refusal without it; documented as a shared secret, not identity.

## Open Questions

- Provider layer: which endpoints/models, streaming client, key custody (env var vs. file) — decided when the first provider call is built; nothing in D1–D8 depends on it.
- Context-window trimming policy for long paths (which ancestors collapse, how collapse is *shown* on canvas) — parameterizes D3, never changes it.
- Whether a branch's first rendered element is an echo of the seed block or the fork edge itself — canvas detail, no data impact.
