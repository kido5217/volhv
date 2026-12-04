# Proposal

## Why

Every turn today replays canned text from `ScriptedProvider`; the harness is not a harness until a real completion flows through it. This is PLAN.md change 3: swap in a real LLM provider behind the seam the walking skeleton left, and land the usage/timing/provenance data the append-only log reserved a slot for — while the turn lifecycle, wire contract, and page stay exactly as they are.

## What Changes

- The `Provider` trait yields structured stream events — text delta, terminal completion carrying usage and finish reason, failure — instead of bare `String` deltas. `ScriptedProvider` re-implements the new shape with synthetic usage and a synthetic finish reason so every existing lifecycle test stays honest.
- New HTTP provider speaking the **OpenAI Chat Completions dialect** (`POST {url}/chat/completions`) against `[llm] url`/`model_id`/`key`, with hand-rolled SSE parsing (no SDK crate, no SSE crate).
- Timeout/retry policy on the request path: bounded pre-stream retry honoring server-provided retry delays on rate-limit/timeout/server-error responses (429/408/5xx) and on connection failures; never retry other 4xx; a first-token budget per attempt; an idle read timeout mid-stream. A mid-stream failure is never retried — it lands on the existing code-3 failure path (the prompt block stays; the user resubmits).
- The response-block commit now writes a **provenance JSON envelope**: model, endpoint url, usage (input/output tokens), timing (time-to-first-token, total), `finish_reason`. No schema migration — the `provenance` column already exists. The HTTP read surface grows a `provenance` field carrying the exact stored text (`null` when unset).
- `POST /turn` with no `[llm] key` configured is **refused before the prompt commits** (a missing key is a refusal, not an orphaned prompt plus a failure broadcast).
- `volhv serve` boot swaps from the scripted demo provider to the HTTP provider built from resolved settings; `DEMO_TEXT` and the serve-level abort knob retire, leaving `ScriptedProvider` outside the serve runtime (tests and examples) only.
- CI: contract tests drive a full turn against a fake OpenAI-compatible provider on loopback — `wiremock` canned SSE including the usage chunk, plus a raw loopback socket fake for behaviors wiremock cannot express (a forced mid-stream stall); the row must land with text equal to the streamed text **and** populated provenance. A live smoke test against the configured gateway is gated on key presence.
- Out of scope: context assembly from the block tree (change 5), Anthropic/Responses dialects, cost accounting or usage query surfaces, any `web/` change — except the doc repairs 5.4 owes: `web/README.md` checklist step 3 moves off the retired `--abort-at` flag onto `server/examples/abort_turn`, and both READMEs' serve walks name the key prerequisite.

## Capabilities

### New Capabilities

- `llm-provider`: the server's real completion client — request built from the prompt, OpenAI-compatible wire dialect, SSE stream parsing, usage and finish-reason extraction (timing is measured by the turn task), failure classification, timeout/retry policy, and the rule that an LLM call requires a configured key.

### Modified Capabilities

- `turn-streaming`: a turn is driven by the configured provider instead of a scripted response; a submission with no configured key is refused pre-commit; the successful commit carries the provenance envelope. Provider transport failures flow through the existing no-commit failure path — its body is unchanged; its scenario WHEN generalizes off the scripted-abort configuration.
- `block-store`: the provenance slot is no longer reserved-unset — an append may carry provenance text, persisted and returned exactly like the payload.
- `web-client`: the committed-block read surface returns each block's stored provenance (`null` when unset, never interpreted); all other response fields are unchanged.

## Impact

- Code: `server/src/provider.rs` (event-shaped trait + HTTP provider), `server/src/app.rs` (turn task accumulates usage/timing and commits provenance; `BlockJson` read surface gains the field), `server/src/commands/serve.rs` (HTTP provider at boot, scripted demo path retires), `server/src/main.rs` (retired `--abort-at` flag — a user-visible help change), `server/src/store/` (append accepts provenance), `volhv.example.toml` (`[llm]` key-required comment), `web/README.md` and `README.md` (serve-walk docs: checklist step 3 re-pointed to `server/examples/abort_turn`; the key prerequisite named). Settings resolution is unchanged — `[llm]` already exists.
- Wire: ephemeral frames, commit updates, and failure codes are unchanged. `GET /blocks`/`GET /blocks/:id` gain one field, `provenance`: the exact stored envelope text on newly committed response blocks, `null` on prompt blocks and blocks committed before this change (additive).
- Dependencies: `reqwest` (rustls-tls, streaming) as a runtime dep; `wiremock` as a dev-dep. Deliberately no OpenAI SDK crate and no SSE-parsing crate.
- Known risk: OpenAI-compatible dialects vary quietly across servers. Task 6.1 runs a live smoke against the configured gateway (`ai.kido.ws/v1`, routes verified 2026-12-03: `GET /models` 200, `POST /v1/chat/completions` OpenAI-shaped 400) to confirm `stream_options.include_usage` support; contract tests must not silently assume it.
