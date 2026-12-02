# volhv build plan

Roadmap from "settings + logging done" to a working multi-user block harness.
Each change is one OpenSpec change with its own stand-alone check. Validated
against ecosystem practice 2026-12-01 (survey notes at the bottom).

## Where we are

Done: `settings` (defaults < file resolve ladder, fail-fast), `logging`
(tracing facade, stderr + opt-in file sink), CLI skeleton (`volhv` with
`settings` subcommand, `--config`), (1) `server-block-store` (append-only
SQLite spine, test-proven), (2) `walking-skeleton` (HTTP + WS sync, pinned
WASM serving, scripted turn end to end, stub page).

Not yet built: real LLM provider (change 3), Vue Flow canvas (change 4),
branching/graft depth (change 5).

## Sequence

```
 settings + logging (done)
        |
 (1) server-block-store (done) .. SQLite spine, test-proven, no HTTP
        |
 (2) walking-skeleton (done) .... one thin line through every component
        |
        +------------------------+
        v                        v
 (3) llm-turn             (4) web-canvas
 real provider            Vue Flow replaces stub
 ephemeral stream         viewport in Loro
        \                  /
         +-------+--------+
                 v
 (5) graph-depth ......... branching, graft, context assembly
```

| # | Change | Lands | Check that can fail alone |
|---|--------|-------|---------------------------|
| 1 | `server-block-store` | sqlx + migrations; lib-target refactor (tests need a lib; main becomes a thin binary); `block` table (id, parent edge, payload, reserved provenance column — NULL in 1); append-only enforcement; ancestor-path query | Integration tests: append a chain, path query returns it in order; UPDATE/DELETE/INSERT-OR-REPLACE attempts rejected; no user-facing CLI |
| 2 | `walking-skeleton` | Scripted provider streams fake tokens over ephemeral WS channel -> one row committed at stream end. Server hosts Loro doc (branch ordering + map entries), WS version-vector handshake with version stamp. Server serves the pinned `loro-crdt` WASM. Stub page (plain list, no canvas yet) shows a block appear live | Scripted prompt yields: new SQLite row AND live browser update; peer with mismatched version stamp is rejected at handshake |
| 3 | `llm-turn` | Real provider client (wire format decided here); streaming over the ephemeral channel; usage/timing/full provenance columns; settings `key` enforced at first LLM call | CI: fake provider contract tests drive a full turn, row lands with usage+timing; live smoke test gated on key presence |
| 4 | `web-canvas` | Nuxt + Vue Flow workspace replacing the stub page; viewport (camera + focus) in Loro with `merge_interval` for cursor churn | Block appended server-side renders as a node in the graph; two browsers share camera state |
| 5 | `graph-depth` | Branch/graft semantics (graft = *new* block in trunk with `grafted_from` pointer, tree stays a tree); context assembly = ancestors to root, active forms only | Graft two branches, each block still has exactly one path to root; assembled context excludes inactive forms |

After change 2 the wire contract is fixed, so 3 and 4 are independent —
parallel terminals, no coordination cost.

## Why this order (ecosystem validation gate)

- **Walking skeleton first** — thinnest end-to-end slice through all
  components beats horizontal layering; it forces the riskiest paths (Loro
  sync, WASM pinning, stream-end commit ordering) while they are cheap to
  redo. (O'Reilly, 97 Things Every Software Architect Should Know, ch. 60)
- **Fake/scripted provider everywhere; real provider key-gated** —
  contract-test the store, assert streaming sequences, live smoke nightly
  only. (purista.dev/harness/testing)
- **Event log authoritative; in-flight stream in overlay/journal; one row
  committed at stream end** — known production pattern, not a lonely bet.
  (suzent chat-log architecture writeup)
- **Hybrid authority: CRDT for mergeable opinions, transactional store for
  content** — corroborates the SQLite/Loro split.
  (mechcrate.dev, local-first sync engines in practice)
- **Relay shape is standardized** — per-doc room actor, snapshot-on-join,
  broadcast, persistence trait, checkpoint worker; copy it, don't invent it.
  (truespar/scriptor; `simple-server` example of the `loro-websocket-server`
  crate; y-sweet how-it-works)
- **FE and BE run side-by-side as separate processes behind a proxy** —
  the canvas never blocks on backend work.
  (Open WebUI run-from-source guide; scriptor playground+relay split)
- **UI-first against mocks is only justified while the schema is a draft.**
  volhv's schema is frozen, so it does not apply — but the discipline it
  implies (one data-access seam in the FE so mock->WS swaps touch one
  module) is adopted anyway for 4.

## Invariants that hold across every change

- SQLite is the append-only content log (prompt, response, provenance,
  usage, timing). Loro holds only mutable opinions (order, active-form
  pointers, viewport). The immutability boundary is the Loro/SQLite line.
- Block tree lives in SQLite parent edges; every block has exactly one path
  to root. Never an LoroTree, never a Loro UndoManager (upstream tree
  corruption in `loro-dev/loro`: #1055 undo deletes pre-existing TreeIDs,
  #1182 concurrent moves empty the tree, #1361 undo duplicates descendants
  and replicates corruption; loro-dev/loro#1308 is a missing caller-supplied
  fractional-index feature, not corruption).
- Server serves the pinned loro-crdt WASM itself (never a CDN); sync
  handshake is version-stamped and rejects mismatched peers; binary update
  format only.
- Mid-stream content rides an ephemeral channel; the block commits to
  SQLite as one row at stream end; pending updates are persisted so restart
  loses nothing.
- Browsers are disposable replicas: full-state handoff via version vectors,
  no custom resume protocol.
- Frontend uses pnpm.
- Change-1 schema stays thin (RESOLVED with server-block-store): provenance
  is a reserved column, NULL in change 1; usage/timing land in the LLM-turn
  change.

## Open decisions

- Provider wire format for change 3 (OpenAI-compatible vs native Anthropic
  vs other) — must be settled before change 3 starts.
- Repo layout when the frontend arrives at change 2 — RESOLVED as built:
  `server/` crate + `web/` pnpm workspace at root, Vite dev proxy.
