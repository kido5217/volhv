# Proposal

## Why

Every turn today replays canned text from `ScriptedProvider`; the harness is not a harness until a real completion flows through it. This is PLAN.md change 3: swap in a real LLM provider behind the seam the walking skeleton left, and land the usage/timing/provenance data the append-only log reserved a slot for — while the turn lifecycle, wire contract, and page stay exactly as they are.

## What Changes

- The `Provider` trait yields structured stream events — text delta, terminal completion carrying usage and timing, failure — instead of bare `String` deltas. `ScriptedProvider` re-implements the new shape with synthetic usage/timing so every existing lifecycle test stays honest.
- New HTTP provider speaking the **OpenAI Chat Completions dialect** (`POST {url}/chat/completions`) against `[llm] url`/`model_id`/`key`, with hand-rolled SSE parsing (no SDK crate, no SSE crate).
- Timeout/retry policy on the request path: bounded pre-stream retry honoring `Retry-After` on 429/503; never retry 4xx; a first-token budget; an idle read timeout mid-stream. A mid-stream failure is never retried — it lands on the existing code-3 failure path (the prompt block stays; the user resubmits).
- The response-block commit now writes a **provenance JSON envelope**: model, endpoint url, usage (input/output tokens), timing (time-to-first-token, total), `finish_reason`. No schema migration — the `provenance` column already exists.
- `POST /turn` with no `[llm] key` configured is **refused before the prompt commits** (a missing key is a refusal, not an orphaned prompt plus a failure broadcast).
- CI: contract tests drive a full turn against a fake OpenAI-compatible provider on loopback (`wiremock`) — canned SSE including the usage chunk and a forced mid-stream stall; the row must land with text equal to the streamed text **and** populated provenance. A live smoke test against the configured gateway is gated on key presence.
- Out of scope: context assembly from the block tree (change 5), Anthropic/Responses dialects, cost accounting or usage query surfaces, any web/ change.

## Capabilities

### New Capabilities

- `llm-provider`: the server's real completion client — request built from the prompt, OpenAI-compatible wire dialect, SSE stream parsing, usage/timing extraction, failure classification, timeout/retry policy, and the rule that an LLM call requires a configured key.

### Modified Capabilities

- `turn-streaming`: a turn is driven by the configured provider instead of a scripted response; a submission with no configured key is refused pre-commit; the successful commit carries the provenance envelope; provider transport failures flow through the existing no-commit failure path.
- `block-store`: the provenance slot is no longer reserved-unset — an append may carry provenance text, persisted and returned exactly like the payload.

## Impact

- Code: `server/src/provider.rs` (event-shaped trait + HTTP provider), `server/src/app.rs` (turn task accumulates usage/timing and commits provenance), `server/src/store/` (append accepts provenance). Settings resolution is unchanged — `[llm]` already exists.
- Wire: unchanged for replicas — ephemeral frames, commit updates, and failure codes are identical. `GET /blocks`/`GET /blocks/:id` keep their shape; `provenance` changes from `null` to the envelope on newly committed response blocks.
- Dependencies: `reqwest` (rustls-tls, streaming) as a runtime dep; `wiremock` as a dev-dep. Deliberately no OpenAI SDK crate and no SSE-parsing crate.
- Known risk: OpenAI-compatible dialects vary quietly across servers. First implementation task is a live smoke against the configured gateway (`ai.kido.ws/v1`, routes verified 2026-12-03: `GET /models` 200, `POST /v1/chat/completions` OpenAI-shaped 400) to confirm `stream_options.include_usage` support; contract tests must not silently assume it.
