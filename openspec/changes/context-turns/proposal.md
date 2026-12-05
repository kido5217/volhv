# Proposal: context-turns

## Why

Turns are stateless today: `run_turn` hands the provider exactly the new
prompt text and nothing else (`provider.rs` builds a one-element
`messages` array), so the model never sees prior exchanges — chat
continuity, per-session context, and the split-with-shared-history model
all require ancestor assembly that nothing builds yet. This is the
load-bearing server gap blocking the sessions work (change 5) and any
useful chat UI (change 7).

## What Changes

- The server assembles each turn's context from the committed block
  tree: the pure-SQLite parent-walk from the new prompt block to root
  (`Store::ancestors`, already implemented), rendered root-first, with
  prompt blocks mapped to `user` messages and response blocks to
  `assistant` messages. No Loro read at query time; the tree itself
  excludes branch alternatives (they are off-path siblings).
- `Provider::generate` takes a message list instead of a bare prompt
  string; `HttpProvider` serializes that list as the chat-completions
  `messages` array; `ScriptedProvider` follows (and records the request
  it was given, for test assertion).
- A generous ancestor-count cap bounds the assembled context; when it
  drops oldest blocks, a synthetic system message marks the omission.
  Assembled pieces are query-time artifacts, never stored.
- A context-walk failure at turn time (DB error mid-walk, ancestry
  cycle, a chain ending at a parent no block commits, payload envelope
  with no text) fails the turn like any other
  pre-stream provider failure:
  code-3 notification, no response block; the committed prompt stays.
- The `llm-provider` dialect requirement is MODIFIED (its "Calls are
  stateless" scenario re-scoped):
  request content depends on the turn's assembled ancestor context and
  resolved settings — and never on provider-side stored state (that
  half of the invariant stands).
- The tip contract is recorded as a design decision (tip = response
  block id, client-owned, commit-driven move) to anchor changes 5 and
  7; this change ships no session or tip machinery.

## Capabilities

### New Capabilities

- `context-assembly`: how the server derives a turn's conversation
  context from the block tree — the walk, ordering, kind-to-role
  mapping, payload decoding, truncation rule, and failure semantics.

### Modified Capabilities

- `llm-provider`: "Provider call speaks the configured endpoint's
  chat-completions dialect" — the request carries the assembled message
  list (context), not only this turn's prompt text; statelessness is
  re-scoped to "no provider-side stored context".

## Impact

- `server/src/context.rs` (new; `pub mod context;` in `lib.rs`) — the
  assembler: ancestor walk, kind→role mapping, envelope decode, cap and
  truncation.
- `server/src/app.rs` — `run_turn` calls the assembler before starting
  its timing clock; walk-failure path joins the existing code-3 failure
  route.
- `server/src/provider.rs` — `Provider::generate` signature; new
  `ChatMessage`/role types; `HttpProvider` request body;
  `ScriptedProvider` request recording.
- The shared loopback fake socket in `server/tests/common` gains
  request-body capture (task 4.0) so the process witness can assert the
  `messages` array; the provider contract tests
  (`provider_http`/`_retry`/`_budgets`/`_scripted`) and `lifecycle`
  adapt to the trait-shape change.
- No wire-format change: `POST /turn`, the sync plane, the block schema,
  and the provenance envelope are untouched. No new settings.
