# Tasks

Design's one open question (live-smoke gating) is resolved here, per its lean: the smoke test is an `#[ignore]`d Rust test run explicitly with a real key — no new settings keys, no env-var contract.

## 1. Store provenance slot

- [ ] 1.1 Extend the block append path to carry an optional provenance text (draft/store API), persist exact text, return it unchanged, and unset reads back as unset; verify with store integration tests for both delta scenarios plus the existing block-store suite green (`cargo test -p server`).

## 2. Provider trait to events

- [ ] 2.1 Reshape `Provider::generate` to yield `ProviderEvent::{Delta, Done(CompletionMeta)}` (`usage`/`finish_reason` Options), re-implement `ScriptedProvider` with synthetic `Done`, and adapt the turn task's accumulation loop minimally; verify the entire existing test suite passes unmodified except mechanical type fixes — the lifecycle tests are the regression net here.

## 3. HTTP provider (dialect + SSE)

- [ ] 3.1 Add `reqwest` (rustls, streaming) and build the request from resolved settings: `POST {url}/chat/completions`, configured model, prompt as message content, bearer key, `stream: true` + `stream_options.include_usage`; verify with a `wiremock` test asserting outgoing path, `Authorization` header, and JSON body fields.
- [ ] 3.2 Hand-roll the SSE parse: ordered deltas, `data: [DONE]`, comment/keepalive lines ignored, usage-only final chunk yields no text delta, tolerant deserialization (unknown fields, nullables); verify with canned-stream tests covering usage-chunk-present and usage-chunk-absent providers.
- [ ] 3.3 Terminal-event handling: `Done` carries reported usage/finish reason (never guessed); end-of-stream without finish, transport drop, or an in-stream error payload all yield `ProviderError`; verify with wiremock scenarios for each termination shape.

## 4. Retry and stall policy

- [ ] 4.1 Pre-stream retry: 429 (honor `Retry-After`, capped 30 s), 408/5xx retried ≤ 3 with exp backoff + jitter; 4xx never retried; exhaustion fails; verify with wiremock request-count and timing-floor assertions (429→200 succeeds; 401 makes exactly one request).
- [ ] 4.2 First-token budget (60 s) and mid-stream idle budget (120 s) as named constants in the provider module; a stream that surfaced any delta is never re-requested; verify with a wiremock slow-drip route asserting failure and exactly one request; confirm the busy slot is held, not leaked, across a stalled-turn failure.

## 5. Turn wiring, provenance commit, key gate

- [ ] 5.1 Turn task owns the monotonic clock: start at `generate`, `ttft_ms` at first delta, `total_ms` at `Done`; serialize the provenance envelope (model, url, usage, timing, finish_reason, nulls for unreported) and commit it on the response block only (prompt blocks stay unset); verify with an end-to-end test (wiremock provider) asserting the committed row's text equals streamed text and its provenance fields equal what the fake reported, including a null-usage provider variant.
- [ ] 5.2 Refuse `POST /turn` with a 503 naming `llm.key` (never a value) before commit/slot/broadcast when no key is configured, and update the `volhv.example.toml` `[llm]` comment to say the key is required to serve turns; verify with HTTP tests: keyless submission leaves the store untouched and replicas silent, and a later submission (key configured) is accepted.
- [ ] 5.3 Prove the real-provider failure path: a wiremock stream that stalls or errors mid-stream commits no response block, clears the turn's ephemeral entries, and broadcasts the code-3 failure naming the prompt — same assertions as the scripted abort test but driving `HttpProvider`.

## 6. Live smoke and repo gates

- [ ] 6.1 Add an `#[ignore]`d live smoke test driving one turn against the resolved `[llm]` endpoint with a real key; run `cargo test -p server -- --ignored` with a key present and record in the test docs whether the gateway sends the usage chunk (settles the null-tolerance assumption against the real dialect).
- [ ] 6.2 Run the repo gates on the final tree: `cargo fmt --check`, `cargo clippy -p server -- -D warnings`, `cargo test -p server`; confirm `git diff` touches nothing under `web/` (no frontend change in this unit).

## Workflow follow-up

- Sync the delta specs into the main specs before the merge gate certifies the final tree.
- Fresh-subagent review gate passes until a round returns zero findings (repo convention).
- Open the PR; archive the change only after the PR merges.
