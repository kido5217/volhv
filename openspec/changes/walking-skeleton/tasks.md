# Tasks

## 1. Grounding spike — Loro in this build

- [ ] 1.1 Add `loro` (version-matched with npm `loro-crdt` 1.19.x per memory-verified lockstep) plus tokio/axum WS deps to the server crate and verify `cargo check` passes in the nix dev shell
- [ ] 1.2 Spike test: build a `LoroDoc`, write a map + movable list, export binary updates via `subscribe_local_update`, import into a second doc, assert convergence, and assert `loro::LORO_VERSION` is a usable `&str` — verify as a passing `#[tokio::test]`
- [ ] 1.3 Spike test: `loro::awareness::EphemeralStore` round-trip — `set` on store A, capture `subscribe_local_updates` bytes, `apply` on store B, assert value + LWW ordering, `encode_all` snapshot to a third store, and `remove_outdated` expiry after timeout — verify as a passing test; if the module deviates from docs, update the design's D2 section before group 4 builds on it

## 2. Settings — `[server]` section

- [ ] 2.1 Add `server.listen` to the settings schema with default `127.0.0.1:8765` resolved through `resolve()`, and verify with resolver tests mirroring the `[database]` section's absent/file cases (spec: Server section resolves with a safe default)
- [ ] 2.2 Implement fail-fast validation for `server.listen` (non-string, empty/whitespace, unparsable host-port, port `0`) joining the existing violation batch without echoing values, and verify with one test per rejection scenario
- [ ] 2.3 Document the section in `volhv.example.toml` and verify the example file parses through the real resolver in a test

## 3. Loro doc service + transactional persistence

- [ ] 3.1 Add a `loro_update` table migration (append-only BLOB + integer sequence, sqlx migration) and verify with `sqlx::migrate!` applying cleanly on a fresh database plus a test that rows are insert-only by API surface
- [ ] 3.2 Extend the store API so one SQL transaction can write a block row and its `loro_update` row together, and verify with a rollback test: aborted transaction leaves neither row; committed transaction leaves both
- [ ] 3.3 Implement the doc service: boot a `LoroDoc`, replay all stored `loro_update` rows in sequence at startup, expose commit-point integration (block + update written, then applied to the live doc) and a broadcast channel of binary update frames, and verify with a restart test: committed blocks replay to a document state equal to the pre-restart `state_frontiers`/`get_deep_value`
- [ ] 3.4 Document the update-replay debt (no compaction) in a doc comment on the replay function and verify it names the shallow-snapshot hazard from design D3

## 4. WebSocket sync endpoint

- [ ] 4.1 Implement `/ws` handshake: first frame must be `hello { loro_version, vv }` (binary envelope per design D6); mismatch or missing/late hello closes the connection with a typed `err` frame and no doc data sent; verify with protocol tests for accepted, mismatched, and versionless cases (spec: Sync handshake is version-gated)
- [ ] 4.2 Implement join catch-up: reply with `export(ExportMode::updates(peer_vv))` as one `update` frame; verify with tests for empty-peer (full state) and gap-reconnect (only missing range, converged `get_deep_value`) (spec: Joining peers converge by version vector)
- [ ] 4.3 Implement fan-out: forward every locally-produced update frame to all accepted peers via the broadcast channel; a lagged or oversized consumer is disconnected rather than blocking; peer-sent `update` frames close that connection; verify with tests: two fake peers converge on a server commit, update-carrying peer frame severs only that peer (spec: Replicas receive live updates and send none)

## 5. Ephemeral turn channel

- [ ] 5.1 Wire an `EphemeralStore` (60 s TTL) into the doc service with a `remove_outdated` timer and a periodic-task test showing expired keys are purged and broadcast as removals
- [ ] 5.2 Implement turn writes: `turn:<prompt-id>` key set to cumulative streamed text, batched at ~100 ms via a small batching sink, and clear-on-commit/clear-on-abort; verify with tests that final value equals full text, sets coalesce under burst, and no persistence of ephemeral bytes (no `loro_update` row, no block row references them)
- [ ] 5.3 Implement ephemeral fan-out: `ephemeral` frames carrying `encode_all` on join and `subscribe_local_updates` deltas thereafter; verify with a mid-stream-join test — a peer connecting during a scripted turn receives the cumulative-so-far then further growth (spec: Mid-stream joiners recover partial text)

## 6. Scripted provider + turn lifecycle

- [ ] 6.1 Define the `Provider` trait and a scripted impl (canned text, chunk delay, abort-at-N knob, chosen programmatically for tests) and verify with unit tests on the scripted stream: chunk sequence, abort point
- [ ] 6.2 Implement `POST /turn` (JSON: parent id + text): commits prompt block immediately (via group 3's transactional path), starts the turn, returns 202; second call while a turn runs returns 409 and commits nothing; verify with tests for both outcomes including the block-store side effects (spec: Prompt submission starts a turn; One turn in flight at a time)
- [ ] 6.3 Implement end-of-stream commit: response block (full text, parented to the prompt) + Loro placement update in one transaction, then apply-to-live-doc and broadcast, then ephemeral clear; verify with tests: exactly one response row, streamed final text equals row text, replica peers see the update only after commit (spec: Stream end commits one block atomically)
- [ ] 6.4 Implement failure path: abort/error commits no response, ephemeral growth stops (key removed or expires), submitter receives the error, prompt block remains; verify with the abort-at-N scripted provider end-to-end in a test (spec: Failed streams commit no response block)

## 7. Web client workspace

- [ ] 7.1 Scaffold `web/` pnpm workspace (Vite vanilla-TS, `loro-crdt` pinned), root README section describing `pnpm dev` proxying `/ws` + `/turn` to the server, and verify `pnpm build` produces `dist/` and the flake/dev-shell docs mention the pnpm requirement
- [ ] 7.2 Implement the client sync module (the single data-access seam): WS connect, `hello` with build-time-pinned loro version + local vv, apply `update`/`ephemeral` frames, render stale-client error banner on handshake rejection; verify with a Vitest (or equivalent) unit test over frame handling and a build-time constant appearing in the bundle
- [ ] 7.3 Implement the stub page: ordered committed-blocks list, transient in-flight turn rendering replaced by the committed block at stream end (no duplicate), prompt submit form hitting `/turn`; verify via a build + a scripted manual-check checklist committed at `web/README.md`
- [ ] 7.4 Serve `web/dist` from Axum (filesystem path, overridable; SPA fallback to `index.html`) and verify with tests: page and wasm fetched from the server origin, and a static scan of served JS/wasm asset references finds no third-party CDN URL (spec: Server serves the client and its CRDT runtime)

## 8. End-to-end integration

- [ ] 8.1 Add a lockstep guard: a script/test comparing the `loro` version in `Cargo.lock` with `loro-crdt` in `web/pnpm-lock.yaml`, failing on mismatch, wired into the repo's test suite
- [ ] 8.2 Add the skeleton's signature integration test: fresh server → two WS peers join → `POST /turn` → assert new SQLite response row with full text AND both peers converged to state containing it AND ephemeral partial seen mid-stream; restart server → fresh peer joins → same document state (the PLAN.md change-2 check that can fail alone)
- [ ] 8.3 Add the mismatched-peer integration test: peer with a wrong `loro_version` is rejected at handshake before any update frame (spec scenario end-to-end at protocol level)

## Workflow follow-up

- Sync delta specs into main specs before the merge gate certifies the final tree (project rule #320).
- Run the review gate (fresh-subagent pass until zero findings), then commit/PR per repo git rules; archive the change only after the PR merges.
