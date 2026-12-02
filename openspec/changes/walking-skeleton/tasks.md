# Tasks

## 1. Grounding spike — Loro in this build

- [x] 1.1 Re-verify the current `loro` (crates.io) and `loro-crdt` (npm) release versions at task time, pin the identical release pair in `Cargo.toml` and (provisionally, as a recorded constant for group 7) the repo, add tokio/axum WS deps, and verify `cargo check` passes in the nix dev shell
- [x] 1.2 Spike test: build a `LoroDoc`, write a map + movable list, export binary updates via `subscribe_local_update`, import into a second doc, assert convergence; write the captured doc-update bytes to the committed fixture path (with 1.3's ephemeral fixtures, these feed 7.2's cross-language guard); assert `loro::LORO_VERSION` equals the pinned npm `loro-crdt` version string exactly (design D5 policy) — verify as a passing `#[tokio::test]`
- [x] 1.3 Spike test (scope: Rust↔Rust): `loro::awareness::EphemeralStore` round-trip — `set` on store A, capture `subscribe_local_updates` bytes, `apply` on store B, assert value + LWW ordering, `encode_all` snapshot to a third store, and `remove_outdated` expiry after timeout; write the captured byte fixtures to a committed test-fixture path for group 7's cross-language guard; verify as a passing test; if the module deviates from docs, update the design's D2 section before group 5 builds on it

## 2. Settings — `[server]` section

- [x] 2.1 Add `server.listen` to the settings schema with default `127.0.0.1:8765` resolved through `resolve()`, and verify with resolver tests mirroring the `[database]` section's absent/file cases (spec: Server section resolves with a safe default)
- [x] 2.2 Implement fail-fast validation for `server.listen` (non-string, empty/whitespace, unparsable host-port, port `0`) joining the existing violation batch without echoing values, and extend the unknown-key rest scan to `[server]` (mirroring the archived `[database]` scan task); verify with one test per rejection scenario plus `server.<bogus>` failing startup and naming the dotted path
- [x] 2.3 Document the section in `volhv.example.toml` and verify the example file parses through the real resolver in a test, and the settings display golden test stays green unchanged (no display surface for `listen`)

## 3. Loro doc service + transactional persistence

- [x] 3.1 Add a `loro_update` table migration (append-only BLOB + integer sequence) with no-update/no-delete DB triggers mirroring the block table's belt-and-braces standard, and verify with a test that migration applies on a fresh database and direct UPDATE/DELETE attempts against the table are rejected
- [x] 3.2 Extend the store API so one SQL transaction can write a block row and its `loro_update` row together, and verify with a rollback test: aborted transaction leaves neither row; committed transaction leaves both
- [x] 3.3 Implement the doc service: boot a `LoroDoc`, replay all stored `loro_update` rows in sequence order at startup, expose commit-point integration (block + update written, then applied to the live doc) and a broadcast channel of binary update frames, and verify with a restart test: committed blocks replay to a document state equal to the pre-restart `state_frontiers`/`get_deep_value`
- [x] 3.4 Document the update-replay debt (no compaction) in a doc comment on the replay function and verify it names the shallow-snapshot hazard from the design's Risks section

## 4. WebSocket sync endpoint

- [x] 4.1 Implement `/ws` handshake per the D6 framing contract (tag `0x01 hello`: `u8 ver_len` + UTF-8 version + `u32be vv_len` + vv bytes; `0x04 err` with code + reason): mismatched or missing/late hello closes the connection with a typed `err` frame and no doc data sent; verify with protocol tests for accepted, mismatched, and versionless cases (spec: Sync handshake is version-gated)
- [x] 4.2 Implement join catch-up: reply with `export(ExportMode::updates(peer_vv))` as one `update` frame; verify with tests for empty-peer (full state) and gap-reconnect (covers the missing range, no less; converged `get_deep_value`) (spec: Joining peers converge by version vector)
- [x] 4.3 Implement fan-out: forward every locally-produced update frame to all accepted peers via the broadcast channel; a lagged or oversized consumer is disconnected rather than blocking; peer-sent `update` frames close that connection; verify with tests: two fake peers converge on a server commit, update-carrying peer frame severs only that peer (spec: Replicas receive live updates and send none)

## 5. Ephemeral turn channel

- [x] 5.1 Wire an `EphemeralStore` (60 s TTL) into the doc service with a `remove_outdated` timer and a periodic-task test showing expired keys are purged and broadcast as removals
- [x] 5.2 Implement turn writes: `turn:<prompt-id>` key set to cumulative streamed text, batched at ~100 ms via a small batching sink, prompt removal of the key on commit or abort (TTL is backstop only); verify with tests that final value equals full text, sets coalesce under burst, and no persistence of ephemeral bytes (no `loro_update` row, no block row references them)
- [x] 5.3 Implement ephemeral fan-out: `ephemeral` frames carrying `encode_all` on join and `subscribe_local_updates` deltas thereafter; ephemeral events enter the same per-peer single ordered writer queue as the doc-update frames (design D3), pushed in server order so commit-then-clear never interleaves; verify with a mid-stream-join test — a peer connecting during a scripted turn receives the cumulative-so-far then further growth (spec: Mid-stream joiners recover partial text)

## 6. Scripted provider + turn lifecycle + HTTP surface

- [x] 6.1 Define the `Provider` trait and a scripted impl (canned text, chunk delay, abort-at-N knob, chosen programmatically for tests) and verify with unit tests on the scripted stream: chunk sequence, abort point
- [x] 6.2 Implement `POST /turn` (JSON: optional parent id + text; null parent commits a root prompt): commits the prompt block immediately (via group 3's transactional path), starts the turn, returns 202; second call while a turn runs returns 409 committing nothing; unknown parent returns 404; empty or malformed body returns 400 — neither rejection nor busy commits anything; verify with tests for all outcomes including the parentless root case and block-store side effects (specs: Prompt submission starts a turn; Invalid submissions commit nothing; One turn in flight at a time)
- [x] 6.3 Implement end-of-stream commit: response block (full text, parented to the prompt) + Loro placement update in one transaction, then apply-to-live-doc and broadcast, then ephemeral clear (broadcast-before-clear per D3); verify with tests: exactly one response row, streamed final text equals row text, replica peers see the update only after commit and receive it before the ephemeral removal (spec: Stream end commits one block atomically)
- [x] 6.4 Implement failure path: abort/error commits no response, the turn's ephemeral key is promptly removed (peers stop seeing growth without waiting for TTL), a turn-failure `err` frame (D6 code `3`, prompt block id as reason) is broadcast to every connected peer, prompt block remains; verify with the abort-at-N scripted provider end-to-end in a test asserting the frame reaches connected fake peers (spec: Failed streams commit no response block)
- [x] 6.5 Implement `GET /blocks` (all blocks in history order) and `GET /blocks/:id` per D6, and verify with tests: payload returned byte-for-byte as appended and matching the D6 `{"text": …}` envelope for prompt/response, order equals append order, unknown id yields 404 (spec: Committed block content comes from a server read surface)
- [x] 6.6 Wire the `volhv serve` command: resolve settings, open the store, replay the doc, bind `server.listen`, mount `/ws`, the HTTP API, and asset serving; verify with a boot smoke test — process binds the configured port, a WS handshake succeeds, `GET /blocks` returns the current list, and an unusable database aborts startup with no port bound (spec: Server boots the sync surface from resolved settings)

## 7. Web client workspace

- [x] 7.1 Scaffold `web/` pnpm workspace (Vite vanilla-TS, `loro-crdt` pinned to the pair version from 1.1), root README section describing `pnpm dev` proxying `/ws`, `/turn`, and `/blocks` to the server, and verify `pnpm build` produces `dist/` and the flake/dev-shell docs mention the pnpm requirement
- [x] 7.2 Implement the client sync module (the single data-access seam), starting with the cross-language decode guard as its FIRST test: apply the Rust-captured doc-update (1.2) and ephemeral (1.3) byte fixtures with the pinned `loro-crdt` — if the pinned build cannot apply them, stop and renegotiate D2 before any client module is written. Then: WS connect, D6-encoded `hello` with build-time-pinned loro version + local vv, apply `update`/`ephemeral` frames, handle `err` frames (code 1 → stale-client banner; code 3 → failed state for the named prompt's turn), fetch block content via `GET /blocks` on load and `GET /blocks/:id` on observed commits; verify with a Vitest (or equivalent) unit test over the guard, frame handling, fetch wiring, err-code routing, and the build-time constant appearing in the bundle
- [x] 7.3 Implement the stub page: ordered committed-blocks list rendered from the read surface, transient in-flight turn rendering replaced by the committed block at stream end (no duplicate), failed state for turns killed by a code-3 notification, prompt submit form hitting `/turn` with busy/invalid feedback; verify via a build + a scripted manual-check checklist committed at `web/README.md` covering success, busy, abort-failure, and version-mismatch paths
- [x] 7.4 Serve `web/dist` from Axum (filesystem path, overridable; SPA fallback to `index.html`; entry point served with a no-store cache directive) and verify with tests: page and wasm fetched from the server origin, the entry-point response carries the cache-suppressing header, and a static scan of served JS/wasm asset references finds no third-party CDN URL (specs: Server serves the client and its CRDT runtime)

## 8. End-to-end integration

- [x] 8.1 Add a lockstep guard: a script comparing the `loro` version in `Cargo.lock` with `loro-crdt` in `web/pnpm-lock.yaml`, failing on mismatch; land it as a step of the CI workflow created in 8.4 — verify by a planted mismatch failing the check and the real pair passing
- [x] 8.2 Add the skeleton's signature integration test: fresh server → parentless `POST /turn` → assert new SQLite response row with full text AND both WS peers converged to state containing it AND ephemeral partial seen mid-stream AND block content retrievable from `GET /blocks/:id`; restart server → fresh peer joins → same document state (the PLAN.md change-2 check that can fail alone; the "live browser update" leg is here proven at protocol level with real WS peers — the actual-browser leg is task 7.3's manual checklist)
- [x] 8.3 Add the mismatched-peer integration test: peer with a wrong `loro_version` is rejected at handshake before any update frame (spec scenario end-to-end at protocol level)
- [x] 8.4 Create the repository's CI workflow (none exists today; GitHub Actions per the origin remote) and wire the full gate into it: `cargo build`, `cargo clippy -- -D warnings`, full `cargo test`, the 8.1 lockstep guard, `pnpm build` + web unit tests, and `openspec validate --changes --strict` (bulk-validates every active change, so the gate survives this change's own archiving; verified flag: `openspec validate --help` on 2026-12-02) — verify with one green workflow run on the final tree. Closeout: the step later also runs `openspec validate --specs --strict` so CI guards the synced live specs after archiving

## Review-gate follow-through

- [x] Round-10 finding (a turn failure during a peer's WS gap was unlearnable): record each code-3 broadcast in a bounded in-memory ring (32, deduped) and replay it after every join's catch-up update; verified with `ws_sync::failed_turn_fired_during_a_gap_is_replayed_on_join` and the ring dedup/eviction test in `doc_service` (spec: Turn failures during a peer's gap are replayed at join)

## Workflow follow-up

- Sync delta specs into main specs before the merge gate certifies the final tree — the change directory ships inside the PR, so archiving before the merge would fork the artifacts from what lands on main.
- Run the review gate (fresh-subagent pass until zero findings), then commit/PR per repo git rules; archive the change only after the PR merges.
