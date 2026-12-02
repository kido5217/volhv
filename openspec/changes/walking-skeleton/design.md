# Design

## Context

The server crate today is a thin binary + lib over settings, logging, and the append-only block store (change 1). This change adds the first network surface. Constraints that shape the approach, most already frozen as project decisions:

- SQLite is the content log; Loro holds only mutable opinions (branch ordering, map entries). The block tree never lives in Loro (LoroTree corruption bugs upstream; no UndoManager either).
- Loro version skew is lethal: 1.19 binary updates hard-fail 1.18 readers, there is no compat policy, browsers cache WASM. Server must serve the runtime itself, handshake must be version-stamped, binary update format only.
- Loro `ImportStatus.pending` ops are excluded from snapshots — pending updates must be persisted or restart loses them.
- Ecosystem survey (2026-12-01): `loro-websocket-server` 0.1.0 is a day-old skeleton whose interval persistence hooks conflict with our transactional persistence rule; the Loro protocol (`loro-dev/protocol`) is the reference wire shape for a future adoption pass. `loro::awareness::EphemeralStore` exists in Rust (per-key LWW, TTL, `encode_all` snapshot, `subscribe_local_updates`; no auto-expiry timer on the Rust side).

## Goals / Non-Goals

**Goals:**
- One WS wire contract thin enough to survive change 3 and 4 without renegotiation, thick enough to be honest about semantics (version gate, vv catch-up, broadcast-only replicas).
- The stream-end commit (block row + Loro update + broadcast ordering) proven once, in integration tests, here.
- A repo layout where frontend work never blocks backend work.

**Non-Goals:**
- Any authn/z beyond the version stamp; multi-doc rooms; client→server CRDT writes (replicas are read-only until viewport work); canvas/Vue Flow; real provider; ephemeral persistence for late-joiner replay beyond the live window.

## Decisions

### D1 — Hand-rolled vv-exchange in Axum, not the official relay crate
One WS endpoint (`/ws`) over axum's WS support. Handshake frame (tag `hello`, payload layout in D6); server validates the declared version against `loro::LORO_VERSION`, replies `update` = `export(ExportMode::updates(peer_vv))`, then forwards every `subscribe_local_update` payload to all accepted peers. The per-peer broadcast subscription is registered **before** composing the catch-up export: an op landing between the two reaches the peer via live fan-out, and any overlap is harmless because Loro import is convergent. Peer frames other than `hello` close the connection (replicas are read-only in this slice).
*Why not `loro-websocket-server` 0.1.0:* published one day before planning, v0.1.0 single release, and its `onLoadDocument`/`onSaveDocument` interval model loses exactly the pending updates our persistence rule forbids losing; snapshot-on-join is redundant since vv catch-up is native. We copy the relay *shape* (join → catch-up → broadcast fan-out) without the dependency. *Why not the full Loro protocol now:* multiplexed rooms, acks, and fragmentation solve needs that don't exist yet; adopting `loro-websocket`/`loro-adaptors` on the client would widen the version-pinned surface before it pays off. Revisit at change 4.

### D2 — Ephemeral tokens via `EphemeralStore`, cumulative value per turn
Server keeps one `EphemeralStore` (60 s inactivity TTL); an in-flight turn writes one key `turn:<prompt-block-id>` whose value is the **cumulative** text so far, batched at ≥100 ms intervals aligned to token boundaries with an immediate flush at stream end or failure — so each LWW re-emit costs O(len) but total wire cost stays bounded for skeleton-length responses, and the final chunk is never held back by the batcher. Peers get entries via the ephemeral wire: `encode_all` on join (mid-stream joiners recover partial text free), incremental `subscribe_local_updates` bytes thereafter. `remove_outdated` runs on a server timer since Rust has no auto-expiry. The client decodes these raw bytes with the pinned `loro-crdt` build — its cross-language apply is guarded by task 7.2's first fixture test (update and ephemeral bytes captured by the 1.2/1.3 spikes) before any client module is written; if the pinned WASM cannot apply them, the fallback is a client-side decoder or a D2 renegotiation, decided at that gate, not improvised mid-sprint.
*Spike finding (task 1.3, loro 1.19.1):* entry timestamps are raw system millis with no monotonic bump, and remote `apply` keeps the existing entry on a same-millisecond tie — a delete issued in the last set's millisecond loses at the peer. The batched ≥100 ms cadence keeps sets apart, but the commit/abort clear can land in the final set's millisecond: group 5 must treat the clear as best-effort (peers still swap to the committed block via the update frame; the 60 s TTL bounds any stale-text residue), never as a guaranteed signal.
*Why not custom JSON token frames:* reinvents a second protocol and hand-rolls late-joiner replay. *Why not durable chunk logs (Ably/ChatGPT style):* we explicitly chose disposable replicas; the committed block is the durable artifact.
Cumulative values are O(n²) per turn by design — acceptable at skeleton scale, revisit only if real turns hurt.

### D3 — Atomic stream-end commit, broadcast strictly after commit
Turn lifecycle: on submit, append the prompt block through the normal path (block row + its Loro ordering update, one SQL transaction — same as any commit). At stream end: one transaction writes the response block row **and** its Loro update BLOB row; only after commit does the server apply the update to the live document and let `subscribe_local_update` broadcast it, then delete the turn's ephemeral key — broadcast-before-clear, so a live page swaps streamed text for the committed block without ever seeing a gap. Failure/abort: commit nothing, promptly remove the ephemeral key (TTL expiry is the backstop, not the mechanism), broadcast a turn-failure notification (D6 `err` code `3`) naming the prompt block to every connected peer; the prompt row stays (append-only). Single in-flight turn — a second submit gets 409-busy. Ordering mechanism: each peer's connection owns one writer task fed by a single ordered queue that merges the doc-update and ephemeral fan-out streams in push order — broadcast-before-clear is then trivially preserved on the wire, with no cross-channel interleaving to race.
*Why strict post-commit broadcast:* replicas must never learn about a block from a transaction that can still roll back; the ephemeral view is the only pre-commit surface, which is exactly why it is non-durable.
Unwind failure: if persisting a commit fails, the live doc is rewound by replaying the log (`reload_locked`); if THAT replay also fails, the doc demonstrably may hold placements no row backs, so the service enters a sticky recovery-required state — further commits and joins are refused for the life of the process and the only recovery is a restart, which replays the (authoritative) log. Partial success is worse than a frozen surface: peers must never converge on an unpersisted placement.
Persistence shape: a `loro_update` table (append-only BLOB + integer sequence) carrying the same no-update/no-delete DB triggers as the block table — change 1's belt-and-braces standard applies equally here, since a hand-edited update row replays corruption into every future replica. At boot the server replays all stored updates in sequence order into a fresh `LoroDoc`, then serves. Replay-on-boot is fine at skeleton scale; compaction to a snapshot is future work.

### D4 — `Provider` trait with scripted impl behind it
`trait Provider { fn stream(&self, prompt_ctx) -> BoxStream<Token> }` (shape decided by use, exact signature at implementation). Scripted impl replays a canned string chunked with configurable delay and an optional abort-at-N; chosen by settings/CLI at test time, not user-facing config. Change 3 implements the same trait with the real client, so the turn lifecycle, ephemeral plumbing, and commit path stay untouched.
*Why now:* the trait boundary is the walking skeleton's whole point — change 3 must be a swap, not a refactor.

### D5 — `web/` pnpm + Vite (vanilla-TS), server serves the build
Root layout: `server/` crate + `web/` pnpm workspace. `loro-crdt` pinned in `web/pnpm-lock.yaml`; the client bundle embeds the npm version string it uses and sends it in `hello`. Dev: Vite dev server proxies `/ws` and API to the server. Prod-ish: `pnpm build` output (JS + wasm) served by Axum from a filesystem path (`web/dist`, overridable for tests); the wasm never comes from a CDN. Mismatch → server closes handshake → page shows a stale-client error banner.
*Why not hand-extracted wasm:* the lockfile is the pin, and Vite already handles esm+wasm packaging; a no-build-step variant just reinvents half of a bundler.
Server-side stamp is `loro::LORO_VERSION`; the equality check couples the two artifacts, and CI fails if `Cargo.lock`'s loro and `pnpm-lock.yaml`'s loro-crdt disagree. Version policy: only *identical* release strings are ever pinned pair-wide — a one-sided bump waits for its partner (cross-version sync is unsupported by the binary format, so "close enough" is not a thing); the group-1 spike asserts the exact string equality before anything builds on it.

### D6 — Wire framing and HTTP surface
WS frames: binary, 1-byte tag + payload. Tags: `0x01 hello`, `0x02 update`, `0x03 ephemeral`, `0x04 err`. `hello` payload: `u8 ver_len` + UTF-8 version bytes + `u32be vv_len` + version-vector bytes (Loro's state-vector export). `update` payload: raw Loro update export bytes; `ephemeral` payload: raw EphemeralStore encode bytes — neither re-framed. `err` payload: `u8 code` + UTF-8 reason; codes: `1` version-mismatch, `2` protocol-violation, `3` turn-failure (reason = failed turn's prompt block id) — codes 1–2 are pre-close signals sent as the connection is severed, code 3 is a broadcast every accepted peer receives — and it is additionally REPLAYED: the server keeps the 32 most recent distinct failures in memory (cleared by restart, no persistence) and sends each as a code-3 frame immediately after a joining peer's catch-up update, so a reconnecting replica learns failures that fired during its connection gap. This section is the complete handshake contract: the Rust and TypeScript sides implement it from here alone, no inference.
HTTP surface (JSON): `POST /turn` (optional parent — null commits a root; 202 accepted, 409 busy, 400 empty/malformed body, 404 unknown parent); `GET /blocks` → `[{id, parent, kind, payload, created}]` in history order; `GET /blocks/:id` → one block, 404 if unknown. Block payload envelope for this slice: `prompt` and `response` blocks carry `{"text": "<content>"}` and nothing else — every "text equals" assertion in the specs reads that `text` field; the response's `text` byte-for-byte equals the final cumulative ephemeral value. Committed block *content* rides these HTTP reads, never the sync stream: Loro carries placement (ids and order — mutable opinions), SQLite answers "what does block X say". The immutability boundary stays exactly on the Loro/SQLite line; the read surface is a plain window onto the append-only log. `POST /turn` cancellation: once the single-slot check passes, commit-and-turn run in a task detached from the connection (the slot guard is created inside that task before its first await; the handler only awaits the prompt id over a oneshot). axum drops handler futures on client disconnect, and neither the prompt commit nor the slot release may live on a path that drop can reach — an accepted turn is a server-side commitment, and the response is a convenience, not the transaction.
Keeping the WS path binary-only per the version-skew rule is unaffected.

## Risks / Trade-offs

- [loro 1.19.x `awareness` module may differ from docs.rs expectations] → task 1.3 is a compile spike exercising `EphemeralStore` round-trip on the Rust side before anything else builds on it; the Rust↔WASM decode is guarded by task 7.2's first fixture test before any client module is written.
- [Client and server version constants can drift silently between lockfiles] → CI check comparing `Cargo.lock` loro version with `web/pnpm-lock.yaml` loro-crdt version; handshake rejection is the runtime backstop.
- [`subscribe_local_update` closure needs to reach all peers] → payload goes through a `tokio::sync::broadcast` channel; slow consumers are disconnected on lag rather than blocking the doc (replicas are disposable by doctrine).
- [Replay-on-boot grows unbounded] → acceptable for skeleton; record as known debt, compaction is a later change (shallow-snapshot path has a known wasm trap bug upstream — another reason not to touch it now).
- [O(n²) cumulative ephemeral wire cost] → bounded by scripted response length in CI; batching keeps localhost WS comfortable; documented revisit trigger.
- [Broadcast channel capacity vs token burst from a real provider in change 3] → channel size is a constant chosen for skeleton; change 3's backpressure work is out of scope but the design note flags it.

## Migration Plan

Additive: new settings section (default keeps behavior for existing commands), new tables via sqlx migration, new bin startup path (`volhv serve` subcommand; existing `settings` subcommand unchanged), new `web/` workspace. Rollback = revert the commit; no existing data shape changes, new tables are append-only additions.

## Open Questions

- Whether prompt-submission stays HTTP or becomes a WS frame once change 3 adds cancel semantics — irrelevant to this slice's contract.
- Whether a turn that failed leaves a durable marker (a prompt with no response is currently indistinguishable from an in-flight one on a fresh load) — deferred to change 3; the live code-3 notification is this slice's only failure signal.
