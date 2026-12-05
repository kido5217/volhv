# Design

## Context

See proposal.md — Why. Current state: `run_turn` (app.rs) calls
`provider.generate(&prompt_text)` with only the new prompt's text;
`HttpProvider` builds a one-element `messages` array; `ScriptedProvider`
replays canned text ignoring input. `Store::ancestors` (store/mod.rs) is
already the cycle-guarded parent-walk (#319: iterative visited-set, not
a recursive CTE), returning nearest-first `Vec<Block>` with `payload` as
the caller's exact stored JSON text (#313 — both prompt and response
payloads encode a JSON string). Block kinds are exactly `Prompt` and
`Response` today (Rust enum, no SQL CHECK, #300).

Constraints in force: content never rides the sync stream; the store is
append-only and the server is the sole context authority (no
provider-side conversation state — Responses API rejected, #381);
pieces are query-time artifacts, never stored (#251).

## Goals / Non-Goals

**Goals:**
- Provider requests carry the assembled ancestor chain, root-first,
  ending with the turn's prompt.
- Assembly is pure read: SQLite walk only, zero Loro, zero writes.
- Failure and truncation semantics that degrade honestly (fail or mark;
  never silently shrink or fabricate).

**Non-Goals:**
- Sessions, projects, tips, split — change 5 (this change only records
  the tip contract below as the anchor it implies).
- Token-budget compaction (#10), system prompts / context files (#9),
  any change to `POST /turn`, the sync plane, or the block schema.

## Decisions

### D1 Assemble from the existing `ancestors` walk, reversed
`store.ancestors(prompt_id)` starts at the just-committed prompt and
runs to root nearest-first; reverse it and map kinds:
`Prompt → user`, `Response → assistant`. The prompt itself becomes the
final message. Alternative considered: a new SQL recursive query —
rejected; `ancestors` already carries the cycle guard and one-hop-per-
depth cost is fine for trees that are shallow by construction.

### D2 Message type lives in the provider layer
`ChatMessage { role: ChatRole, content: String }` with
`ChatRole::{User, Assistant, System}` serializing to `"user"`,
`"assistant"`, `"system"`; the trait becomes
`generate(&self, messages: &[ChatMessage]) -> ProviderStream<'_>`.
Alternatives: passing `Vec<Block>` to providers (leaks storage into the
provider contract) or raw `serde_json::Value` (throws away type safety).
App.rs owns assembly; providers own wire serialization.

### D3 Payload decode failure fails the turn
Prompt and response payloads are stored as JSON-encoded strings;
assembly decodes with `serde_json::from_slice::<String>`. A payload
that fails to decode is a store-integrity violation — the turn fails on
the same route as a walk error (D5). Silent skipping would fabricate
context by omission, which is the worst failure mode for a context
authority.

### D4 Count cap with marked oldest-first truncation
`MAX_CONTEXT_MESSAGES = 512` blocks (≈256 exchanges). On overflow, drop
oldest, prepend `system` message
`"Earlier context omitted: {N} blocks (context truncated)."`. A count
cap over a byte cap: bytes would need provider-specific tokenization
(the usage envelope each response carries is the honest budget input,
and it belongs to change 10, not here). The constant is code, not
settings — one knob, no config surface until there is a second user.

### D5 Walk failures ride the existing turn-failure route
Assembly runs at the top of `run_turn` (the task detached from the
connection, #344). Walk error, cycle, or payload-decode error ⇒ provider
never called, no response block committed, `end_turn` releases the slot,
`broadcast_turn_failure(prompt_id)` notifies replicas (code-3) —
identical to pre-stream provider failure semantics. The committed prompt
stays as an off-path orphan.

### D6 ScriptedProvider records its request
`ScriptedProvider` gains a `Mutex<Option<Vec<ChatMessage>>>` storing the
last request (accessor `last_messages()`), so contract tests assert
assembly through the scripted lane while its replay behavior stays
byte-compatible. The process-e2e witness asserts the real wire shape via
the existing loopback fake-provider socket (`tests/common`), reading the
request body's `messages` array.

### D7 Tip contract (recorded here; machinery is change 5)
Tip = a response block id (`null` = empty session); the client moves it
when the turn's response commit arrives on the sync plane — the 202 body
carries only the prompt id, and the prompt is not the tip because the
next turn must parent under the response. A failed turn commits no
response, so the tip never moved; the orphaned prompt is an off-path
sibling this change's walk provably cannot reach. Multi-tab races are
confined by the global busy slot. This is the contract change 5's
session entity stores and change 7's shell renders.

## Risks / Trade-offs

- **Request growth**: a 512-block chain is far beyond ordinary sessions
  but well within provider limits; the cap is the backstop, exact token
  budgets are change 10's job with real usage data.
- **Orphan accumulation**: failed turns and abandoned branches make
  trees wider, never deeper on the walked path — walk cost is
  path-length, unaffected by sibling count.
- **Role-name coupling to OpenAI-compatible dialects**: `user`/
  `assistant`/`system` is what the configured dialect already expects;
  a future native-Anthropic provider maps the same `ChatRole` enum
  inside its own impl — the assembly layer stays dialect-free.
- **`generate` signature churn**: all in-tree implementors
  (`HttpProvider`, `ScriptedProvider`) and test harnesses adapt in this
  change; there is no external plugin surface.

## Open Questions

None blocking; `MAX_CONTEXT_MESSAGES` may be tuned by later evidence
from change 10's budgets.
