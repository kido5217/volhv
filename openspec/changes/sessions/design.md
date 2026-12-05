# Design

## Context

See proposal.md — Why. Current state: `sync.rs` severs any peer that
sends `TAG_UPDATE` (0x02); the doc's root containers today are `order`
(MovableList) and `parents` (Map) written only by `place_block`
(app.rs:435-437). `DocService::commit_with` (doc.rs:214) already runs the
speculative-apply-then-persist pattern with the sticky-recovery unwind
(#345). The `loro_update(payload)` table is seq-keyed with **no block
foreign key** — block-less updates already persist (store/mod.rs:177-211)
— so opinion persistence needs no migration. The change-4 assembler
(ancestor walk → `Vec<ChatMessage>`, cap + marker) is the function
`/debug/context` must share. Constraints: LoroTree and UndoManager are
banned (#361); ids are ULIDs, never content hashes (#299); settings
resolve only through `resolve()` (#263); server stays the sole content
authority (#248/#249).

## Goals / Non-Goals

**Goals:**
- First client-authored write lane, gated to opinion containers,
  schema-only validation, persisted, relayed, converged.
- Session/project entities with split-at-any-block, forever split,
  tombstone delete — client semantics only; server never interprets.
- Debug proof devices: `/debug/context` and the disposable inspector.

**Non-Goals:**
- fs-plane consumption of project paths (#9), shell UI (#7), retention
  policy for opinion-update growth, multi-user authentication (LAN
  zero-auth posture unchanged), viewport-in-Loro (stays out; camera is
  per-tab localStorage).

## Decisions

### D1 Four named root containers, JSON-string entries
`projects` (Map: id → entry JSON text), `projects_order` (MovableList of
ids), `sessions` (Map), `sessions_order` (MovableList). The opinion
allow-list is exactly these four names; `order`/`parents` and every
future container stay server-only by construction (new containers are
excluded until explicitly allow-listed). Map values are entry JSON text
— same shape as `parents` — so an update's effect is one string per
entity: minimal op churn, per-field convergence at entry granularity
(LWW last writer wins on the whole entry). Alternative: field-granular
nested Loro maps — rejected (entry = the unit a split/rename/tip-move
rewrites; nested maps multiply the corruption surface with no benefit).
Entity ids: client-minted ULIDs (monotonic per client; collision-free
without a server issuing step).

### D2 Gate = speculative fork apply + container-path diff, per frame
On a peer `0x02` frame: `fork()` the live doc, import the update into
the fork while observing events, collect touched root-container names.
Any touched name outside the allow-list ⇒ apply nothing, close (preserves
today's sever semantics verbatim for content writes, including mixed
frames — the whole frame is the unit). All inside ⇒ run the schema pass
(D3) on entries created/modified by this frame; failure ⇒ `err` frame,
connection stays open; success ⇒ import into the live doc under the
commits guard, persist via the existing `commit_prepared` lane (update
BLOB row, no block row), broadcast to all peers. Double-failure unwind
follows `commit_with`'s sticky `recovery_required` posture (#345).
Fork-per-frame replays full history: acceptable at LAN interactive rates
(hundreds of ops), and the same recovery-tested pattern; a future perf
pass may apply directly with a container watch (noted in Risks, no
pre-optimization now).

### D3 Entry shapes validated by required fields only
Project: `{name: string, path: string, deleted?: true}`;
session: `{project: string, title: string, tip: string|null,
deleted?: true}`. The gate checks: required fields present and correctly
typed; `deleted`, `name`-style content — never judged; unknown fields
ignored (forward-compatible schema evolution without a version
handshake). `tip`: `null` or an existing block id (existence via
`store.get` — structural, not semantic: the server still has no notion
of what a tip means). `project` on a session: id string only — dangling
ids are tolerated (meaning-blindness; the inspector renders unknown as
orphaned). Path check: `path` must equal or lie under one
`projects.roots` entry by normalized string prefix — no filesystem
access either way (existence is explicitly not required; symlinks that
escape a root are an operator-trust boundary, stated in Risks).

### D4 Client write flow: optimistic with compensating deletion
Clients apply opinion ops to their local doc immediately and send the
resulting update. Server acceptance returns as the ordinary relay echo
(including to the author); schema rejection returns `err` (new code
**4 = opinion-schema-violation**, extending the D6 byte table's error
codes; container-gate sever needs no code — the connection dies as
today). On `err`, the client removes the optimistic entry locally
(compensating delete). Orphan analysis: a rejected op exists only in
that peer's doc; the handshake state-vector means the server's catch-up
export simply skips ops the peer already has, and peers never pull from
peers — the orphan is inert for everyone, including the author's later
syncs.

### D5 Split is an ordinary create — the domain has no split primitive
`split(block)` = author a session entry `{project: current, title:
edited from source, tip: block}` plus its order insert. Sharing happens
by physics: both tips walk the same SQLite parents. No server call, no
block copy, forever split by absence of any merge-capable operation.
Tip-move = entry rewrite (one op). Any block is splittable — tip
validity is existence-only; "prompts-only" would be a UI filter, not a
domain rule.

### D6 `/debug/context?parent=<id>`
GET, no auth beyond the LAN posture, no side effects. Reuses the exact
change-4 assembly function; response
`{parent, truncated: {applied, dropped}, messages: [{role, content}]}`.
Unknown id → 404 like block reads; a walk failure → 500 with the same
opaque posture as other read-surface errors. It is deliberately named
`debug`: not a product API, expected to keep pace with the assembler but
free to change shape.

### D7 Inspector on the vanilla page, derived not stored
All tree/badge math derives client-side: a block belongs to session S
iff the block lies on S.tip's chain to root (walk the `parents` map
already synced in the doc). Per-message split button authors the D5
entry; context preview pane fetches `/debug/context` at the selected
tip; tombstoned entities render struck-through, un-deletable from UI but
allowed by protocol (D8 below). No new web deps; the inspector is TS in
the existing stub page, deleted by change 7.

### D8 Tombstone is a flag, order lists never churn
Delete sets `deleted: true` on the entry; the order lists stay as-is
(renderers filter). This keeps delete/re-undelete single-op and avoids
MovableList move/remove churn on shared containers. Blocks immortal;
`GET /blocks` unaffected.

## Risks / Trade-offs

- **Fork-per-frame cost**: full-history replay per opinion write. Fine
  at human rates; if a future UI streams opinion writes (collab
  typing), revisit with a direct-apply watch. Bounded, reversible.
- **Rejected-write orphans**: inert by handshake math (D4), but they do
  advance the author's version vector; harmless under disposable-replica
  sync.
- **Append-only opinion log**: every LWW entry rewrite persists one
  BLOB forever. LAN scale, negligible bytes; retention is the same
  future thread as block retention.
- **Path prefix is lexical**: symlinked project paths can escape the
  root on disk — the roots list guards against misconfiguration, not a
  hostile local user; zero-auth LAN posture already assumes local
  trust.
- **Entry-granular LWW races**: two clients editing the same session's
  title concurrently lose one rewrite silently — acceptable for
  opinions, matches pi's file-merge reality, no CRDT fairy dust promised.
- **Old clients**: a pre-change web client sends no updates (behavior
  subset) and never receives err-4 — fully compatible; no wire version
  bump needed (hello unchanged).

## Open Questions

None blocking. (Roots default-empty means a fresh install cannot create
projects until the operator declares roots — accepted: sessions still
work, and the inspector's refusal message names the settings key.)
