# Tasks

Design's one open question (live-smoke gating) is resolved here, simplified from its env-var lean: the smoke test self-skips when the resolved settings carry no key — key-presence gating with no new settings keys and no env-var contract.

## 1. Store provenance slot

- [ ] 1.1 Extend the block append path to carry an optional provenance text (draft/store API), persist exact text, return it unchanged, and unset reads back as unset; verify with store integration tests for both delta scenarios plus the existing block-store suite green (`cargo test -p server`).

## 2. Provider trait to events

- [ ] 2.1 Reshape `Provider::generate` to yield `ProviderEvent::{Delta, Done(CompletionMeta)}` (`usage`/`finish_reason` Options), re-implement `ScriptedProvider` with synthetic `Done`, and adapt the turn task's accumulation loop minimally; verify the existing suite passes after mechanical adaptation — type fixes plus event-shape assertion rewrites in `server/tests/provider_scripted.rs` (its `collect` helper gathers `Result<String, _>`) — the lifecycle tests are the regression net here.

## 3. HTTP provider (dialect + SSE)

- [ ] 3.1 Add `reqwest` (rustls, streaming) and build the request from resolved settings: `POST {url}/chat/completions`, configured model, prompt as message content, bearer key, `stream: true` + `stream_options.include_usage`; verify with a `wiremock` test asserting outgoing path, `Authorization` header, and JSON body fields; also verify the key-missing guard: a provider built without a key issues zero wiremock requests and fails naming `llm.key` and nothing else.
- [ ] 3.2 Hand-roll the SSE parse: ordered deltas, `data: [DONE]`, comment/keepalive lines ignored, usage-only final chunk yields no text delta, tolerant deserialization (unknown fields, nullables); verify with canned-stream tests covering usage-chunk-present and usage-chunk-absent providers.
- [ ] 3.3 Terminal-event handling: `Done` carries reported usage/finish reason (never guessed); end-of-stream without finish, transport drop, or an in-stream error payload all yield `ProviderError`; verify canned full-body SSE shapes (complete, usage-only final chunk, no finish, embedded error payload) with wiremock, and connection-drop-mid-body with a raw loopback fake (a `tokio::net::TcpListener` writing chunked bytes then hanging up — timing scenarios cannot use wiremock, whose responses are fixed bodies delivered at once).

## 4. Retry and stall policy

- [ ] 4.1 Pre-stream retry: 429 (honor `Retry-After`, capped 30 s), 408/5xx retried ≤ 3 with exp backoff + jitter; other 4xx never retried; exhaustion fails; verify with wiremock request-count and timing-floor assertions (429→200 succeeds; 401 makes exactly one request), with the retry ceiling overridable in tests the same way budgets are (proving the 30 s cap without a 30 s wait).
- [ ] 4.2 First-token budget (60 s) and mid-stream idle budget (120 s) as named constants in the provider module with builder overrides for tests (defaults unchanged); a stream that surfaced any delta is never re-requested; verify with the raw loopback fake from 3.3 — a fake that drips one event then goes silent, with the idle budget overridden to milliseconds — asserting failure and exactly one request against the fake; confirm the busy slot is held, not leaked, across a stalled-turn failure.

## 5. Turn wiring, provenance commit, key gate

- [ ] 5.1 Turn task owns the monotonic clock: start at `generate`, `ttft_ms` at first delta, `total_ms` at `Done`; serialize the provenance envelope (model, url, usage, timing, finish_reason, nulls for unreported) and commit it on the response block only (prompt blocks stay unset); also grow the `GET /blocks`/`GET /blocks/:id` read surface with the sixth `provenance` field per design D4 (`Box<JsonRaw>` embedding of the stored text, `null` when unset); verify with an end-to-end test (wiremock provider) asserting the committed row's text equals streamed text, the `GET /blocks/:id` provenance field is byte-equal to the committed row's stored text with `usage`/`finish_reason` matching what the fake provider reported and `ttft_ms`/`total_ms` carrying measured values (non-null `ttft_ms` when deltas streamed), the `GET /blocks` list carries the same field on each element, and a prompt block reads `provenance: null` — including a null-usage provider variant, and a covenant-violation check: plant a non-JSON provenance through the store append path (1.1 accepts unvalidated text) and assert the HTTP read fails rather than serving escaped output.
- [ ] 5.2 Refuse `POST /turn` with a 503 naming `llm.key` (never a value) before commit/slot/broadcast when no key is configured, and update the `volhv.example.toml` `[llm]` comment to say the key is required to serve turns; verify with HTTP tests: keyless submission leaves the store untouched and replicas silent, and a later submission on a server whose configuration carries the key is accepted.
- [ ] 5.3 Prove the real-provider failure path: a stream that stalls or errors mid-flight (raw loopback fake from 3.3 — wiremock cannot stall) commits no response block, clears the turn's ephemeral entries, and broadcasts the code-3 failure naming the prompt — same assertions as the scripted abort test but driving `HttpProvider`.
- [ ] 5.4 Swap the runtime: `commands/serve.rs` boots the `HttpProvider` built from resolved settings; retire `DEMO_TEXT`, the scripted boot path, and the serve-level `abort_at` knob (abort scenarios live in tests). Named test rework this entails — not collateral: parameterize `spawn_server_with` in `signature_e2e.rs` so each test's written `[llm]` config carries url/key (today it writes url `x.test` with no key — post-5.2 every turn would 503); rewrite `signature_full_loop_two_peers_and_restart` onto a raw loopback fake provider (3.3's harness) whose text the test controls, replacing its `DEMO_TEXT` expectations (signature_e2e.rs:121 and its partial-completion/restart assertions); replace `serve::DEMO_TEXT` uses in `http_api.rs:514,572` and `serve_e2e.rs:114,137` with test-local text; update the `serve::run` call sites for the new arity (`main.rs:96`, `http_api.rs:481`, `serve_e2e.rs:51`); rewrite `serve_abort_at_flag_broadcasts_code_three_over_the_process` onto the same fake pointed at by `[llm] url`/`key`, keeping the process-level code-3 coverage that flag test was created for (Round-7 F7). Verify with `grep -rn "ScriptedProvider\|DEMO_TEXT" server/src/commands/` finding nothing, the full suite green, and the CLI help no longer offering the retired knob.

## 6. Live smoke and repo gates

- [ ] 6.1 Add an `#[ignore]`d live smoke test driving one turn against the resolved `[llm]` endpoint; it self-skips cleanly when resolved settings carry no key (key-presence gating without an env-var contract); run `cargo test -p server -- --ignored` with a key present and record in the test docs whether the gateway sends the usage chunk (settles the null-tolerance assumption against the real dialect).
- [ ] 6.2 Run the repo gates on the final tree: `cargo fmt --check`, `cargo clippy -p server -- -D warnings`, `cargo test -p server`, and the web suite (`pnpm test` in `web/`) as a no-regression guard (its fake transports never see the real endpoint; the widened read itself is covered server-side by 5.1); confirm `git diff` touches nothing under `web/` (no frontend change in this unit).

## Workflow follow-up

- Sync the delta specs into the main specs before the merge gate certifies the final tree.
- Fresh-subagent review gate passes until a round returns zero findings (repo convention).
- Open the PR; archive the change only after the PR merges.
