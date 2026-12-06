# Tasks: context-turns

## 1. Provider layer: message list

- [x] 1.1 Add `ChatRole` (`User`/`Assistant`/`System`, serde wire names
      `user`/`assistant`/`system`) and `ChatMessage { role, content }`
      to `server/src/provider.rs`; unit test pins the wire names.
- [x] 1.2 Change `Provider::generate` to take `&[ChatMessage]`;
      `HttpProvider` serializes the list as the request `messages`
      array (model/stream/stream_options unchanged); adapt all in-tree
      call sites — `provider_http`/`provider_retry`/
      `provider_budgets` plus `lifecycle` (calls `generate` directly).
      Check: `cargo test -p server provider` green.
- [x] 1.3 `ScriptedProvider` replays exactly as before (byte-compatible
      deltas/Done) and records the last request
      (`Mutex<Option<Vec<ChatMessage>>>`, `last_messages()`);
      `provider_scripted` gains assert-old-behavior-unchanged +
      records-request cases.

## 2. Context assembly

- [x] 2.1 Implement assembly in a new public `server/src/context.rs`
      (public entry point — change 5's context-preview dry-run is its
      second consumer): `store.ancestors(prompt_id)` reversed;
      `Prompt → user`, `Response → assistant`; payload decoded as the
      `{"text": …}` envelope (missing/non-string `text` is an error);
      cap `MAX_CONTEXT_MESSAGES = 512` counting block-messages
      including the turn's prompt, marker additional; oldest-first drop
      with the D4 system marker (dropped count exact);
      walked chain must end parentless (a dangling-parent end is an
      error — the inherited walk (`ancestors` in `store/mod.rs`)
      stops there silently); walk/cycle/decode errors surface as one
      assembly error type.
- [x] 2.2 Integration tests (`server/tests/context_assembly.rs`):
      two-exchange chain maps to user/assistant/user root-first;
      sibling branches (two responses under one prompt, two prompts
      under one parent) provably absent; parentless prompt → exactly
      one user message; over-cap chain keeps the cap's worth of
      block-messages (prompt included) with leading marker naming the
      drop count; chain of exactly the cap has no marker; wrong-shape
      payload appended via the store's valid-JSON path (e.g.
      `{"nope":1}`) fails assembly, not silent skip; raw-planted
      non-JSON payload (out-of-band INSERT into the TEXT column,
      cycle-test precedent) also fails — guarding D3's
      store-unreachable-but-named invalid-JSON branch; FK-off plant
      whose `parent_id` names nothing fails assembly, not a
      shortened-chain success (dangling-parent guard); over-cap chain
      whose oldest ancestors carry wrong-shape payloads (blocks
      truncation would drop) still fails — D3 checks envelopes over the
      full walked path before truncation (reuses the over-cap fixture);
      planted-cycle
      chain under a committed prompt returns the assembly error (reuse
      the out-of-band planting pattern from `block_store.rs`'s
      `ancestors_reports_a_planted_cycle_instead_of_hanging`); content
      fidelity fixture — a prompt with leading/trailing whitespace,
      quotes, and non-ASCII (POST /turn commits the untrimmed text) —
      appears byte-equal as message content; `{"text":5}` (valid JSON,
      non-string `text`) as a second planted shape — the other branch of
      2.1's decode error; assembly stores nothing — calling assembly
      directly leaves `history()` zero-diff, including length.

## 3. Wire into the turn

- [x] 3.1 `run_turn` assembles at task start (detached task, before any
      provider call and before `t0` — the timing clock stays immediately
      before `generate` in `run_turn`) and calls `generate(&messages)`;
      on assembly error
      follow D5: `end_turn` + `broadcast_turn_failure(prompt_id)`, no
      response block, provider never called.
- [x] 3.2 Turn-level test: second scripted turn's `last_messages()`
      carries first turn's prompt+response and the new prompt last
      (keep the `Arc<ScriptedProvider>` and clone the Arc into
      `SharedProvider` so the recording stays reachable); a turn whose
      walk fails (wrong-shape payload fixture appended via the store)
      yields code-3 with no response block, ephemeral presence cleared,
      and the prompt orphan readable — and the provider recording stays
      `None` for the failed turn (pins the scenario's "the provider is
      never called" clause, not just its commit shape).

## 4. Wire-shape witness

- [x] 4.0 Extend the loopback fake-provider socket in `tests/common`
      to record each request's body (`read_request` in `tests/common`
      drained and discarded it), exposing captured bodies to
      tests without changing behavior the existing provider tests rely
      on.
- [x] 4.1 Process e2e over that socket (`signature_e2e` precedent):
      second turn's HTTP body `messages` array is exactly
      `[{"role":"user","content":P1},{"role":"assistant","content":R1},{"role":"user","content":P2}]`
      — byte-level proof of the assembled request. The literal is
      role-first, which requires serde field-order serialization of the
      `ChatMessage` struct (a `json!` map would alphabetize keys to
      `content`-first; see the repo's own hazard note on `Provenance`
      serialization in `app.rs`).

## 5. Gates and cleanup

- [x] 5.1 `cargo fmt`, `cargo clippy --all-targets -- -D warnings`,
      `cargo test -p server` green; `openspec validate context-turns
      --strict` green.
- [x] 5.2 Confirm no scope creep: `git diff` touches only
      `server/src/{lib.rs,provider.rs,app.rs,context.rs?}`
      (`lib.rs` carries the mandatory `pub mod context;`),
      `server/tests/*`,
      and this change directory; sync-plane, schema, and `POST /turn`
      contract untouched.
