# Tasks: context-turns

## 1. Provider layer: message list

- [ ] 1.1 Add `ChatRole` (`User`/`Assistant`/`System`, serde wire names
      `user`/`assistant`/`system`) and `ChatMessage { role, content }`
      to `server/src/provider.rs`; unit test pins the wire names.
- [ ] 1.2 Change `Provider::generate` to take `&[ChatMessage]`;
      `HttpProvider` serializes the list as the request `messages`
      array (model/stream/stream_options unchanged); adapt
      `provider_http`/`provider_retry`/`provider_budgets` call sites.
      Check: `cargo test -p server provider` green.
- [ ] 1.3 `ScriptedProvider` replays exactly as before (byte-compatible
      deltas/Done) and records the last request
      (`Mutex<Option<Vec<ChatMessage>>>`, `last_messages()`);
      `provider_scripted` gains assert-old-behavior-unchanged +
      records-request cases.

## 2. Context assembly

- [ ] 2.1 Implement assembly (app.rs or `server/src/context.rs`):
      `store.ancestors(prompt_id)` reversed; `Prompt → user`,
      `Response → assistant`; payload decoded via
      `serde_json::from_slice::<String>`; cap `MAX_CONTEXT_MESSAGES =
      512` with oldest-first drop and the D4 system marker (dropped
      count exact); walk/cycle/decode errors surface as one assembly
      error type.
- [ ] 2.2 Integration tests (`server/tests/context_assembly.rs`):
      two-exchange chain maps to user/assistant/user root-first;
      sibling branches (two responses under one prompt, two prompts
      under one parent) provably absent; parentless prompt → exactly
      one user message; over-cap chain keeps nearest 512 with leading
      marker naming the drop count; under-cap chain has no system
      message; hand-corrupted payload fails assembly, not silent skip.

## 3. Wire into the turn

- [ ] 3.1 `run_turn` assembles at task start (detached task, before any
      provider call) and calls `generate(&messages)`; on assembly error
      follow D5: `end_turn` + `broadcast_turn_failure(prompt_id)`, no
      response block, provider never called.
- [ ] 3.2 Turn-level test: second scripted turn's
      `last_messages()` carries first turn's prompt+response and the
      new prompt last; a turn whose walk is forced to fail (deleted-
      out-of-band parent fixture or decode-failure payload fixture)
      yields code-3 with no response block and the prompt orphan
      readable.

## 4. Wire-shape witness

- [ ] 4.1 Process e2e over the loopback fake-provider socket
      (`tests/common`, `signature_e2e` precedent): second turn's HTTP
      body `messages` array is exactly
      `[{"role":"user","content":P1},{"role":"assistant","content":R1},{"role":"user","content":P2}]`
      — byte-level proof of the assembled request.

## 5. Gates and cleanup

- [ ] 5.1 `cargo fmt`, `cargo clippy --all-targets -- -D warnings`,
      `cargo test -p server` green; `openspec validate context-turns
      --strict` green.
- [ ] 5.2 Confirm no scope creep: `git diff` touches only
      `server/src/{provider.rs,app.rs,context.rs?}`, `server/tests/*`,
      and this change directory; sync-plane, schema, and `POST /turn`
      contract untouched.
