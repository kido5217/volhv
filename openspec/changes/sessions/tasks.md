# Tasks: sessions

## 1. Settings: projects roots

- [ ] 1.1 Resolve `projects.roots` (default `[]`) through the single
      `resolve()`; fail-fast on non-absolute, empty, or
      duplicate-after-normalization entries with key-and-index-named
      errors; surface in the `volhv settings` display. Check: settings
      unit tests (default startable, declared resolves, each refusal
      case) green.

## 2. Server: opinion write-back lane

- [ ] 2.1 Define the four opinion containers (`projects`,
      `projects_order`, `sessions`, `sessions_order`) and the allow-list
      constant in `doc.rs`; entry shape validators (required fields +
      types; unknown fields ignored; `tip` null-or-existing-block via
      `store.get`; project path under a resolved root by normalized
      prefix, no fs access).
- [ ] 2.2 Gate path: on peer `0x02` frames, fork the doc, import with an
      observing subscription, collect touched root containers;
      non-opinion or mixed ⇒ apply nothing + sever (reuse existing
      violation close); all-opinion ⇒ schema pass; shape failure ⇒ new
      err code 4 frame, connection stays; success ⇒ import live under
      the commits guard, persist update BLOB via the existing
      prepared-commit lane (no block row), broadcast to all peers.
      Double-failure keeps the sticky `recovery_required` posture.
- [ ] 2.3 Integration tests (`server/tests/opinion_writeback.rs`,
      doc-service + ws level): content-container write severed with
      nothing applied; mixed frame severed whole; clean opinion update
      applied, persisted (`loro_update` row, zero `block` rows), relayed
      to two peers; malformed entry → err-4, no apply, no sever;
      nonexistent tip rejected; path outside roots rejected; unknown
      extra field relayed verbatim; restart → fresh joiner's catch-up
      carries full entity state.

## 3. Context preview endpoint

- [ ] 3.1 Extract the change-4 assembler so `/debug/context?parent=<id>`
      and `run_turn` call the same function; GET handler returns
      `{parent, truncated:{applied, dropped}, messages:[…]}`; unknown id
      404; walk failure 500 opaque.
- [ ] 3.2 Test: preview at a block equals the messages a real turn at
      that parent sends (shared fixture with the change-4 witnesses);
      previews leave store+doc byte-unchanged; unknown id 404.

## 4. Web: disposable inspector

- [ ] 4.1 `web/src`: send locally-produced doc updates over `0x02`;
      handle err-4 with compensating deletion of the optimistic entry;
      treat the relay echo as commit ack (pending style until echo).
- [ ] 4.2 Session model client-side: entity map + order list readers;
      block→session badge derivation (block on tip's `parents` chain);
      vitest units for chain membership, badges across a split,
      tombstone filtering.
- [ ] 4.3 Inspector UI on the stub page: projects▸sessions tree with
      tips and pending/unsaved markers, per-message split button
      (authors session entry + order insert), project-creation form
      (path input; refusal message names `projects.roots`), tombstone +
      render-struck-through, context-preview pane via `/debug/context`
      at the selected tip. `pnpm build` + scan-dist green.

## 5. Two-client end-to-end

- [ ] 5.1 Process test (ws_sync precedent): client A creates
      project+session, splits at a committed block, renames; client B's
      doc converges with exactly one new session entry per split; a
      blocked-store assertion proves splits created zero block rows;
      B's `/debug/context` at each tip shows the shared prefix and the
      divergent tails; a write touching `order` from a client still
      severs.

## 6. Gates and scope

- [ ] 6.1 `cargo fmt`, `cargo clippy --all-targets -- -D warnings`,
      `cargo test -p server`, `pnpm -C web build`, `pnpm -C web test`,
      `openspec validate sessions --strict` green.
- [ ] 6.2 `git diff --stat` confined to `server/src/{doc,sync,app,settings*}`,
      `server/tests/*`, `web/src/*`, migrations untouched, and this
      change directory; realtime-sync requirement text replaced at
      archive, not edited in place now.
