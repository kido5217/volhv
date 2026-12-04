# Design

## Context

The walking skeleton's provider seam is `Provider::generate(&prompt) -> Stream<Item = Result<String, ProviderError>>` (`server/src/provider.rs`); the turn task in `server/src/app.rs` owns accumulation, commit, failure broadcast, and the single-slot lifecycle. `ScriptedProvider` is the only implementation. The `block` table already carries a nullable `provenance` TEXT column, unset by every append so far (block-store spec: "reserved ... stays unset in this change"). `[llm] url`/`model_id`/`key` are resolved, validated, and redacted already; settings explicitly delegates key requirement to "the behavior of making an LLM call."

Wire-format evidence (read 2026-12-03): the configured gateway `ai.kido.ws/v1` answers `GET /models` with 200 and `POST /v1/chat/completions` with an OpenAI-shaped 400 (`"No messages provided."`) — routes exist, dialect matches. OpenAI's own docs recommend the Responses API for new projects; the Chat Completions dialect remains the de-facto interop surface of vLLM/Ollama/LiteLLM/OpenRouter.

## Goals / Non-Goals

**Goals:**

- A real completion drives a turn with zero changes to the turn lifecycle, sync wire contract, or web client.
- Every committed response block records who generated it, where, with what token usage, and how long it took.
- Provider failures map onto the existing failure path (no commit, ephemeral removal, code-3 broadcast) without special cases.

**Non-Goals:**

- No provider-selection knob in settings — the HTTP provider is the runtime provider; `ScriptedProvider` survives as a test/demo implementation only.
- No mid-stream resume or continuation logic; no second dialect; no cost accounting (see proposal).

## Decisions

### D1 — Wire format: OpenAI Chat Completions

Chosen over the alternatives after surveying the 2026 ecosystem:

- **OpenAI Responses API** — rejected. Its `store: true` / `previous_response_id` model moves conversation state into the provider, which collides with volhv's core invariant that the server is the sole context authority (ancestors are assembled at query time, change 5). volhv sends one self-contained request per turn; compat-server support for Responses is thin.
- **Anthropic Messages (native)** — deferred as a future *additive* impl behind the same trait; its typed SSE and `message_delta` usage are clean, but it locks to one vendor today and the configured gateway speaks OpenAI dialect.
- **Provider frameworks (rig 0.42.0, genai 0.6.x)** — rejected. volhv already owns the agent loop (the turn task); rig is an agent framework, genai is 0.x with API churn, and both add heavy dep trees. The existing `Provider` trait *is* the abstraction; one wire impl plus `ScriptedProvider` is the entire need.
- **Chat Completions** — chosen: stateless one-shot shape fits volhv exactly, and the dialect works against the default gateway and every local server (vLLM/Ollama/LiteLLM) an operator might point `[llm] url` at.

### D2 — Client mechanics: hand-rolled `reqwest` + SSE parse (~150–250 LOC)

Chosen over `async-openai` (typed structs, but a heavy dep tree; the retry/timeout policy is ours to write either way, and the usage-chunk quirk needs special-casing regardless) and over SSE-parsing crates (the subset to parse is small: `data:` lines, `[DONE]`, comment/keepalive lines). The hand-rolled parser is directly exercised by loopback contract tests (`wiremock`), so the "we own the edge cases" cost is covered by the change's own check. SSE chunk handling: ignore comment lines; treat `data: [DONE]` as end; accept the final `stream_options.include_usage` chunk whose `choices` is empty; deserialize tolerantly (unknown fields ignored, optional fields nullable).

### D3 — Trait shape: event stream, timing owned by the turn task

```rust
pub enum ProviderEvent {
    Delta(String),                       // text delta, as today
    Done(CompletionMeta),                // terminal, after the last delta
}
pub struct CompletionMeta {
    pub usage: Option<Usage>,            // Some{input,output} or None if the
                                         // server never sent a usage chunk
    pub finish_reason: Option<String>,   // "stop" | "length" | ... | None
}
// generate now yields Result<ProviderEvent, ProviderError>
```

`ScriptedProvider` re-implements the shape with synthetic `Done` (usage `None` or synthetic counts, `finish_reason: Some("stop")`) so every lifecycle test still drives the same trait. **Timing is measured by the turn task, not the provider**: one monotonic clock (`tokio::time::Instant`) started at `generate` — so the recorded `ttft_ms` is accepted-turn-to-first-delta **including any pre-stream retry waits**, the whole turn as the client experienced it; first-delta arrival gives `ttft_ms`, `Done` arrival gives `total_ms`; `ttft_ms` is recorded as null when a turn completes without any delta (there was no first token to time), `total_ms` is always the measured value. (Distinct from D6's per-attempt watchdog, which is a failure detector, not a measurement.) Alternative rejected: the provider emitting its own timing — it would split the clock across implementations and force `ScriptedProvider` to fake wall-clock behavior that tests don't need. **Carrier ruling** (round-6): the envelope's `model`/`url` and the key-presence signal ride provider-trait accessors — the provider knows what it was built from, `AppState` stays settings-free, and `CompletionMeta` keeps its settled shape. `ScriptedProvider` answers ready (key present) and reports a fixed synthetic identity (`model: "scripted"`, `url: "scripted://test"`); scripted envelopes are test-only content, and the by-construction rule "no key ⇒ no request" still holds for the HTTP provider independently of the accessor.

A provider that ends the stream without `Done` is a transport failure (`ProviderError::Other`), not a zero-usage success.

### D4 — Provenance: one JSON envelope in the reserved column

```json
{"model": "...", "url": "...", "usage": {"input": 0, "output": 0},
 "timing": {"ttft_ms": 0, "total_ms": 0}, "finish_reason": "stop"}
```

Wire fields `prompt_tokens`/`completion_tokens` map to `input`/`output`; anything the dialect didn't send (usage chunk missing, absent `finish_reason`) is recorded as `null`, never guessed. The store persists the envelope as exact text under the same discipline as payload (no normalization, no key reordering). Chosen over column-per-field: nothing queries usage yet, and the envelope grows without migrations; when a query need appears, SQLite JSON functions reach into it. Prompt blocks keep `provenance: null` — provenance describes a generation, not a submission.

**Read surface**: `GET /blocks`/`GET /blocks/:id` gain a sixth field, `provenance`, embedded from the stored text through the same `Box<JsonRaw>` discipline as `payload` — a JSON object embedded verbatim, never an escaped string — and serialized as `null` when unset. The field is always present, so the response shape is stable (today it is absent for every block; this is additive). The `web-client` delta pins this behavior. Server-side tests cover the read (task 5.1); the web suite (task 6.2) runs as a no-regression guard — its fake transports never observe the real endpoint.

### D5 — Key enforcement: refuse `POST /turn` before the prompt commits

Missing `[llm].key` (absent or empty — settings already normalizes empty to absent) is a misconfiguration, so the submission is refused **before any commit**: no orphaned prompt, no failure broadcast, slot never claimed. HTTP shape: `503` with a body naming the missing key (`llm.key`) and nothing else — same key-names-never-values discipline as settings errors. `503` rather than `400`: the client cannot fix this; it is an operator action. Distinct from the shutdown refusal (which also indicates drain-window shutdown) by message. Alternative rejected: commit-then-code-3 — it burns the append-only log on a request that can never succeed and teaches replicas a failure that isn't a generation failure.

### D6 — Timeout/retry policy: bounded pre-stream retry, fail-always mid-stream

Per the 2026 client-discussion consensus (inferenceacademy.com, docs.gloo.com, tuna.ai retries):

| Phase | Condition | Policy |
|-------|-----------|--------|
| Connect | no connection | `connect_timeout` 10 s; retry ≤ 3 |
| Pre-stream | 429 / 5xx / 408 | retry ≤ 3: honor `Retry-After` when present (capped at 30 s), else exp backoff with jitter |
| Pre-stream | other 4xx (incl. 401) | never retry → `ProviderError` → code-3 path (429/408 are 4xx but retryable per the row above) |
| Waiting for first token | no delta within budget | TTFT budget 60 s **per attempt** → report failure; a breach is not a retryable status (a turn that starts three dead attempts is broken, not busy) → code-3 path |
| Mid-stream | idle > 120 s between stream events (any parsed stream event, including keepalive comments, resets the idle clock), or transport drop, or `error` payload | fail, **never retry** → code-3 path (partial deltas already fanned out; a retry would double-stream) |
| Terminal | `finish_reason: "length"` | not an error — record it in provenance |

Budgets are per-attempt timers, exactly like HTTP client timeouts conventionally are: the **per-attempt first-delta watchdog** starts when an attempt's request is sent and is **not charged** for time spent waiting between attempts (`Retry-After`/backoff sleeps) — it is a failure detector, distinct from the envelope's `ttft_ms` (D3). A stream that has surfaced a delta is never retried, so the retry loop cannot interact with the idle budget. Because the budgets are test-visible, the provider exposes them as builder overrides with the named constants as defaults — tests drive stall/idle behavior in milliseconds instead of waiting out real budgets.

The turn task's existing failure path handles every `Err` identically (no response block, ephemeral removal, code-3 broadcast naming the prompt). The slot is held through pre-stream retries; that is correct — the turn was accepted and is in flight. These five numbers are named constants in the provider module, not settings keys: no knob earns a settings slot until an operator asks for it.

## Risks / Trade-offs

- **Compat-server dialect variance** (some servers omit the usage chunk or send nonstandard `finish_reason`) → tolerant parsing; `null`-tolerant envelope; contract tests cover both usage-chunk-present and usage-chunk-absent streams so `null` usage is a tested state, not a surprise.
- **Gateway behavior unverified for streaming usage** (`include_usage` on `ai.kido.ws`) → task 6.1 runs the authenticated live smoke once a real client exists; nothing in CI depends on it.
- **Mid-stream double-delivery** if retry logic ever reached the streaming phase → structurally prevented: the retry loop is only entered before the response stream is handed to the turn task (same guarantee `ScriptedProvider`'s scan already enforces on the abort side).
- **`GET /blocks` response shape** — decided in D4: the `provenance` field grows from absent to present (embedded raw JSON, `null` when unset). Additive, pinned by the `web-client` delta; the read is covered server-side (task 5.1) and the web suite runs as a no-regression guard (task 6.2).
- **Busy-slot starvation under a slow provider** — retries happen while holding the slot. Worst case with the constants above is bounded by four attempts' connect (10 s) + TTFT (60 s) budgets plus three waits at the 30 s `Retry-After` cap with backoff — roughly six and a half minutes of held slot before the turn fails. Accepted: single-flight is already the invariant, and the client got a 202.
- **Ctrl-C during a real turn** — the 5 s drain window is far shorter than a real generation: a turn cut after the drain is indistinguishable from a crash-restart (prompt row, no response; the failure-replay ring is in-memory). This is the walking skeleton's accepted trade-off, not a new state this change introduces — but with scripted turns finishing under a second, real turns make it routine, so operators should expect it.

## Migration Plan

No database migration and no config change. Deploy = new binary; rollback = previous binary (committed envelopes are inert text the old code already reads as an opaque column). First run with a real key: one live smoke turn against `ai.kido.ws`, then the scripted demo path remains available outside the serve runtime (tests and examples, including `server/examples/abort_turn.rs` which the README checklist depends on) only.

## Open Questions

None. The one open question at design time (live-smoke gating) was resolved in tasks.md, simplified from the env-var lean recorded here originally: the smoke test self-skips when the resolved settings carry no key — key-presence gating with no new settings keys and no env-var contract.
