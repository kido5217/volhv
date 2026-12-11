# Proposal: sessions

## Why

Volhv has one implicit conversation: turns are context-correct (change 4)
but everything shares a single flat order, and replicas cannot write
anything — the realtime-sync spec severs any peer that sends a document
update. The product needs the tree column (projects containing sessions,
each with its own context and tip) and the split gesture (fork a
tangential thread, share history to the split point, forever split).
None of that exists without two things: session/project entities and the
**opinion write-back lane** — the first channel through which a browser
may author state at all. This is the heaviest contract inversion in the
roadmap and everything visual (change 7's shell) is designed against it.

## What Changes

- **Session/project entities as Loro opinions**: projects (`{name,
  path}`, map-keyed by id) and sessions (`{project, title, tip}`) live
  in named root
  containers alongside a display order for each; the block tree stays
  the only server-side truth, and the server never interprets sessions —
  `POST /turn`'s existing `parent` field remains the whole session
  handoff.
- **Opinion write-back lane**: peers may now send document updates
  restricted to the opinion containers. The server gates on the
  speculative import's **outcome** (undecodable / pending / rolled-back
  frames sever and never persist; duplicate frames are inert; touched
  containers ⊆ allow-list) plus schema (path confinement and live-path
  uniqueness; entry shape and size), never by meaning; frames and write
  rates are size/rate bounded; accepted updates persist via a new
  updates-only call on the existing block-less `loro_update` table and
  relay to all peers — the relay echo is the commit ack (clients stage
  optimistic writes outside the syncing doc until ack). Writes touching
  any other container remain the protocol violation they are today:
  sever. (MODIFIES `realtime-sync` via REMOVED + ADDED.)
- **Split**: a client mints a new session whose tip is any committed
  block; history is physically shared up to that block (shared tree),
  forever split — no merge exists, and no block is copied. Rename and
  tip-move are opinion edits; **delete** tombstones the entity only,
  blocks are immortal.
- **Project folder anchor**: `projects.roots` (new settings section,
  list of absolute paths, default empty) authorizes where a project's
  path may live; validated at write time component-wise, never requiring
  path to exist — it is the live anchor the future fs plane (change 9)
  consumes. (ADDS to `settings`.)
- **Context preview debug endpoint**: `GET /debug/context?parent=<id>`
  runs the change-4 assembler in dry-run and returns its pre-prompt
  output for the chain ending at that block (a live turn's request is
  that list plus its new prompt) — the proof device for divergent
  session contexts. (ADDS to `web-client`'s read surfaces.)
- **Disposable sessions inspector** on the current vanilla page:
  projects▸sessions tree with tips, split button per message,
  per-message session badges, context preview pane. Deleted by change
  7's shell.

## Capabilities

### New Capabilities

- `session-registry`: projects and sessions as client-authored opinions —
  creation, rename, tip-move, split, tombstone, the project root
  allow-list rule, and the inspector surface that makes the model
  visible.
- `opinion-writeback`: the sync-plane lane that accepts, schema-gates,
  persists, and relays client-authored updates, with rejection semantics
  and the server-blindness guarantee.

### Modified Capabilities

- `realtime-sync`: "Replicas receive live updates and send none" is
  REMOVED, replaced by a gated-acceptance requirement (title truthful
  again); violation semantics preserved for every other container.
- `settings`: adds the `projects.roots` section — resolution, defaults,
  fail-fast validation.
- `web-client`: adds the context-preview read surface.

## Impact

- `server/src/sync.rs` — peer `update` frames route to the new gate
  instead of severing.
- `server/src/doc.rs` — speculative-apply validation path for opinion
  updates (mirrors `commit_with`); container allow-list constants.
- `server/src/store/mod.rs` — new updates-only persist call on the
  existing `loro_update` table (no schema change).
- `server/src/app.rs` — `/debug/context` route.
- `server/src/context.rs` — assembler return gains the structured
  dropped count; truncation-marker formatting moves to `run_turn`.
- `server/src/settings` — `projects.roots` resolution/validation.
- `web/src/*` — inspector UI (vanilla TS), write-back frame sending,
  session-tree derivation from the synced doc.
- `openspec/specs/realtime-sync` — requirement replaced on archive.
- No block-schema change, no `POST /turn` change, no migration.
