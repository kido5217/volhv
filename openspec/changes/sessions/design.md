# Design

## Context

See proposal.md — Why. Current state: `sync.rs` severs any peer that
sends `TAG_UPDATE` (0x02); the doc's root containers today are `order`
(MovableList) and `parents` (Map) written only by `place_block`
(app.rs:435-437). `DocService::commit_with` (doc.rs:214) already runs the
speculative-apply-then-persist pattern with the sticky-recovery unwind
(#345). The `loro_update` table is seq-keyed with **no block foreign
key** (`0002_loro_update.sql`), so it already admits block-less rows —
no migration needed; the update-only persist call is new (the existing
`commit_prepared` always inserts its block row, store/mod.rs:191-205).
The change-4 assembler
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
Entity ids: client-minted ULIDs — collision-free within a client
(same-ms monotonic increment); across clients the 80-bit random suffix
carries it; no server issuing step.

### D2 Gate = speculative fork import with outcome inspection, per frame
On a peer `0x02` frame: first the size bound (D3) — over-cap frame ⇒
protocol violation, closed before any fork work. Then the recovery
entry check: while the document requires recovery, close as a protocol
violation before ANY fork — recovery precedes every other outcome, so
no frame is dropped inertly or answered with an error frame while the
doc is untrusted (the flag can flip mid-queue, so it is re-checked
under the commits guard too, mirroring `join_snapshot`). Within cap and
trusted: `fork()` the live doc, import the update into the fork while
observing events,
recording touched root-container names, pending/rolled-back ops, and
applied-op count. The **import outcome** gates, not just observed
touches: import failure, leftover pending ops, or rolled-back ops ⇒
protocol violation (close, persist nothing, relay nothing) — an
undecodable or dependency-less BLOB is exactly the "hand-edited update
row would replay corruption into every future replica" hazard the
`loro_update` migration comment names, so it must never reach the
append-only log or peer pending stores. A valid frame applying **zero**
ops (all ops already known — benign resend) ⇒ inert drop: no persist,
no relay, no close. Touched containers outside the allow-list (mixed
included — the whole frame is the unit) ⇒ apply nothing, close
(preserves today's sever semantics verbatim for content writes).
**Zero-effect operations take the merge-loser posture (contract
decision, review rounds 11–12):** a fully-applied operation with no
observable effect — zero-effect AGAINST THE STATE IT MERGES INTO (a
same-value write; NOT "no effect in any causal order": the recorded
op holds its (lamport, peer) fold rank, so a CONCURRENT write ranked
below it can lose to it — Loro derives lamport from causal depth and
tie-breaks by peer id, never by wall-clock, so "later in time" does
not mean "later in fold order" — exactly as a persisted lane loser
can; round-13 verdict, and the controlled third-write witness pins
fold-equality for a causally-later third write), materializes
nothing, removes nothing — is
indistinguishable from a merge loser at Loro 1.19.1's public surface:
`ImportStatus` reports peer counter spans, never container targets
(op-level targets are `pub(crate)` inside loro-internal). What the
gate CAN read is two observation channels, described separately
because they see different things (PR #21 round 19): the DIFF-EVENT
channel fires for insert/update ops whose value takes effect at the
import's checkout — deletions are the one suppressed container event —
so it reports even a TRANSIENT off-lane insertion whose net-zero pair
leaves the final value untouched (the existing-root witness pins this)
and an insertion that WINS a concurrent fold; what it cannot report is
an insert the fold ERASES (its value never takes effect — measured,
the smuggle-twin witness pins the tolerance); the DEEP-VALUE channel compares
each root's inventory and value before/after the import, catching
what the diff channel cannot — deletions (no event) and
materialized-but-valueless roots (inventory moves, no diff). A
write whose value matches the MERGE TARGET (a same-value write from an
author whose fork held an older base — PR #21 round 20, thread
4843202362: "same value" is measured against the target, not the
author's page; writing the value the author's own replica already
holds is a TRUE no-op that records nothing anywhere) and a
fold-erased insertion are the two RECORDED op classes NEITHER channel
reports, and they are one posture — an op with no effect at merge
time. The true no-op has no record at all (nothing to report: no diff
event, no value or inventory delta); a probe fork
pre-cleared of off-allow-list content still cannot see a recorded
target-matching op — the clear
commits at a later Lamport and wins the fold, erasing the op from the
probe's state too (measured, PR #21 round 11). A fold-erased insert
likewise records its op but the fold denies it effect (measured, PR #21
round 19). Severing either class is not implementable at the surface
the gate reads; tolerating it is safe:
the operation carries no state delta at merge time, its value is one
the system already accepted, and its persisted record is behaviorally
identical to a lane merge loser's — which the spec mandates persisting
(#581: severing would pend the author's causal chain). The contract decision is recorded in
the spec delta; the tested posture is the spec, not a deviation from it.
All-clean-and-inside (the fork phase is the transport/container
prefilter — no state-dependent checks) ⇒ take the commits guard (with
the recovery re-check) and run the schema pass (D3) against the live
doc **with the frame's entry changes projected on** (guard-held live
state ⊕ this frame, excluding an entry's own id), so the
state-dependent check sees exactly the post-import state — and two
entries inside ONE frame claiming one path cannot both pass;
failure ⇒ `err` frame, connection stays open; success ⇒ import within
the same guard hold, persist the BLOB via a new
`BlockStore::persist_opinion_update` (one-statement transaction on the
existing `loro_update` table — update-only, no block row; triggers and
boot replay unchanged), broadcast to all peers. Validating under the
guard is what makes two concurrent same-path creates impossible to both
pass (D3): the loser's uniqueness check sees the winner's entry. Double-failure unwind follows `commit_with`'s
sticky `recovery_required` posture (#345). Fork-per-frame replays full
history: acceptable at LAN interactive rates (hundreds of ops), and the
same recovery-tested pattern; a future perf pass may apply directly with
a container watch (noted in Risks, no pre-optimization now).

### D3 Canonical entry shapes; shape, existence, and size checks only
Canonical shapes — the map key **is** the entity id; entries carry no
`id` field:
- project: `{"name": string, "path": string, "deleted"?: true}`
- session: `{"project": string, "title": string, "tip": string|null,
  "deleted"?: true}`
- order lists: MovableList of id strings; ids pointing at missing or
tombstoned entries are tolerated (renderers filter).
Gate checks: required fields present and correctly typed; `deleted`
absent or the literal `true` only — `deleted: false` is a shape
violation; unknown fields ignored (forward-compatible schema evolution
without a version handshake); serialized entry ≤ 64 KiB, else shape
violation (err-4). `tip`: `null` or an existing block id (existence via
`store.get` — structural, not semantic: the server still has no notion
of what a tip means). `project` on a session: id string only — dangling
ids are tolerated (meaning-blindness; the inspector renders unknown as
orphaned). Path check — component-wise, no filesystem access: reject any
`.`/`..` component; accept iff the path's components **strictly
continue** one `projects.roots` entry's components (exact match or true
descendant — `/srv/workx` is not under `/srv/work`, which a naive
string-prefix check would accept); and the path must be unique among
live (untombstoned) projects — enforced on ANY accepted write that
leaves a project live (create, re-point, or flipping `deleted` away),
compared on normalized component-wise paths (`/a/b` = `/a/b/`) against
the guard-held live state projected with the frame's own entry changes
(excluding an entry's own id), so one frame can never land two live
projects on one folder: re-pointing onto a sibling's folder would collapse
PLAN's "folder = project"; tombstoning releases the path, undeleting
contends for it again. Existence is explicitly not
required; symlinks that escape a root are an operator-trust boundary,
stated in Risks. Lane bounds ride the same frame path: frame ≤ 1 MiB
(check before the fork), token-bucket rate per connection (constants;
LAN-interactive scale) — breach closes the connection as a protocol
violation.

### D4 Client write flow: staging replica, apply-on-ack
The syncing doc never contains an unaccepted opinion op. Compensating
delete in the syncing doc itself is unimplementable: Loro ops form a
causal chain, so the delete and every later local op would depend on
the rejected op the server never imported — those updates land in
`ImportStatus.pending` forever and the author's lane silently dies
(#478; #267 covers the snapshot-exclusion half). Instead: the client keeps a **staging replica** (fork of the
current syncing doc), applies optimistic writes there, renders them
immediately behind a pending marker, and sends
`staging.export({ mode: "update", from:
syncDoc.frontiersToVV(syncDoc.frontiers()) })` per frame (the repo's
vv idiom, sync.ts) — dependencies always
satisfied at the server. The ordinary relay echo (the author receives
it like every peer) is the commit ack: applied to the syncing doc,
staging re-forks from it. Schema rejection returns `err` (new code
**4 = opinion-schema-violation**, extending the walking-skeleton frame
byte table's error codes (sync.rs); container-gate sever needs no code
— the connection dies as
today); the client discards the staged ops — they existed only in
staging, so nothing needs compensating away. A pending marker past its
timeout marks the entry unsynced (retry re-exports staging after
resync; the user can discard). Nothing rejected ever entered a synced
doc: no orphans, no version-vector advance for rejected writes, no
poison path.

### D5 Split is an ordinary create — the domain has no split primitive
`split(block)` = author a session entry `{project: current, title:
edited from source, tip: block}` plus its order insert. Sharing happens
by physics: both tips walk the same SQLite parents. No server call, no
block copy, forever split by absence of any merge-capable operation.
Tip-move = entry rewrite (one op). Any block is splittable — tip
validity is existence-only; "prompts-only" would be a UI filter, not a
domain rule.

### D6 `/debug/context?parent=<id>`
GET, no auth beyond the LAN posture, no side effects. Calls the change-4
assembler (its second consumer, named in context-turns task 2.1),
extending the assembler's return shape to `{messages,
dropped: Option<usize>}` if change 4's landed form lacks the structured
count — the truncation marker stays a REQUEST-formatting concern
(run_turn builds it from `dropped`; change 4's spec: markers never
count against the 512 cap), never part of the returned `messages`.
Response `{parent, truncated: {applied, dropped}, messages:
[{role, content}]}` — messages pre-prompt, pre-marker. Unknown id →
404 like block reads; a walk failure → 500 with the same opaque posture
as other read-surface errors. A live turn's ancestor list is the same
assembler over `preview.messages ++ [user: prompt]` — the +1 can shift
truncation by one dropped ancestor near the cap, and the marker appears
iff the LIVE dropped count is non-null. Deliberately named `debug`: not
a product API, expected to keep pace with the assembler but free to
change shape.

### D7 Inspector on the vanilla page, derived not stored
All tree/badge math derives client-side: a block belongs to session S
iff the block lies on S.tip's chain to root (walk the `parents` map
already synced in the doc). Per-message split button authors the D5
entry; context preview pane fetches `/debug/context` at the selected
tip (a null tip renders the pane as an empty context); tombstoned
entities render struck-through, un-deletable from UI but allowed by
protocol (D8 below). All entity text — names, titles, paths — renders
inertly (plain text nodes, never HTML-interpreted): opinion entries are
peer-authored and this is the first client→all-peers text channel.
No new web deps — client-minted ULIDs (D1) come from a small hand-rolled
module in `web/src`, not an npm package; the inspector is TS in the
existing stub page, deleted by change 7.

### D8 Tombstone is a flag, order lists never churn
Delete sets `deleted: true` on the entry; the order lists stay as-is
(renderers filter). This keeps delete/re-undelete single-op and avoids
MovableList move/remove churn on shared containers. Blocks immortal;
`GET /blocks` unaffected.

## Risks / Trade-offs

- **Fork-per-frame cost**: full-history replay per opinion write. Fine
  at human rates; if a future UI streams opinion writes (collab
  typing), revisit with a direct-apply watch. Bounded, reversible.
- **Staged-op loss on disconnect**: unacked optimistic writes live only
  in the staging replica; after resync they are re-exported or dropped
  (D4) — nothing server-side can diverge from them.
- **Append-only opinion log**: every LWW entry rewrite persists one
  BLOB forever. LAN scale, negligible bytes; retention is the same
  future thread as block retention.
- **Path check is lexical** (component-wise, `..`-rejecting): symlinked
  project paths can still escape the root on disk — the roots list
  guards against misconfiguration, not a hostile local user; zero-auth
  LAN posture already assumes local trust.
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
