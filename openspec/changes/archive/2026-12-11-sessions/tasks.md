# Tasks: sessions

## 1. Settings: projects roots

- [x] 1.1 Resolve `projects.roots` (default `[]`) through the single
      `resolve()`; fail-fast on wrong-typed, non-absolute, empty, or
      duplicate-after-normalization entries naming dotted key + index
      WITHOUT echoing the value (established message discipline,
      settings/mod.rs:456); surface in the `volhv settings` display.
      Check: settings unit tests (default startable, declared resolves,
      each refusal case incl. non-string) green.

## 2. Server: opinion write-back lane

- [x] 2.1 Define the four opinion containers (`projects`,
      `projects_order`, `sessions`, `sessions_order`) and the allow-list
      constant in `doc.rs`; canonical entry shape validators (required
      fields + types, `deleted` absent-or-true, entry ≤ 64 KiB, unknown
      fields ignored; `tip` null-or-existing-block via `store.get`;
      project path: component-wise containment (no `.`/`..`, exact-
      match-or-true-descendant — not string-prefix), uniqueness among
      live projects on
      normalized paths enforced on every write leaving a project live
      (create, re-point, undelete), no fs access); lane bounds (frame
      ≤ 1 MiB checked before the fork, per-connection token bucket).
- [x] 2.2 Gate path: on peer `0x02` frames, fork the doc, import with
      outcome inspection (touched containers, pending ops, rolled-back
      ops, applied count): undecodable/pending/rolled-back ⇒ sever,
      nothing persisted; zero applied ops ⇒ inert drop (no persist,
      no relay, no close); non-opinion or mixed ⇒ apply nothing +
      sever (reuse existing violation close); all-opinion ⇒ schema
      pass; shape failure ⇒ new err code 4 frame, connection stays;
      success ⇒ import live under the commits guard (serializes
      validate-then-import for path uniqueness), persist the BLOB via
      a new `BlockStore::persist_opinion_update` (update-only
      transaction
      on the existing table, no block row), broadcast to all peers.
      Check order: size bound → recovery entry check (mirror
      `commit_with`'s `recovery_ok()?` + the guard-side re-check;
      precedes every outcome, fork included) → fork outcome → inert →
      container gate → guard-held schema pass with the frame's entries
      projected on → import. Bound breach ⇒ sever. Double-failure sets
      the sticky `recovery_required` posture.
- [x] 2.3 Integration tests (`server/tests/opinion_writeback.rs`,
      doc-service + ws level): content-container write severed with
      nothing applied; mixed frame severed whole; garbage frame
      (undecodable / dependency-less / resend-with-gaps) severed and
      its bytes absent from `loro_update`; benign full duplicate frame
      inert (no row, no relay, connection open); clean opinion update
      applied, persisted (`loro_update` row, zero `block` rows), relayed
      to two peers INCLUDING the author's second connection; malformed
      entry → err-4, no apply, no sever; oversized entry → err-4;
      frame over bound → close before doc work; rate breach → close,
      other peers unaffected; nonexistent tip rejected; path outside
      roots, `..`-bearing, look-alike sibling, and live-path-colliding
      projects each rejected (create, rename/re-point, and undelete
      separately AND two same-path creates inside ONE frame — the
      projected-state check); path under a declared root that does not
      exist on disk ACCEPTED; dangling project ref and absurd-but-
      well-shaped title/name/tombstone values accepted and relayed
      verbatim; undelete into a since-claimed folder → err-4 (path
      `/a/b` equals `/a/b/`); path EXACTLY equal to a declared root
      accepted; opinion frame while recovery-required →
      severed (a benign duplicate frame during recovery also severs —
      recovery precedes inertness), nothing persisted; unknown extra
      field relayed verbatim; restart → fresh joiner's catch-up carries
      full entity state.

## 3. Context preview endpoint

- [x] 3.1 Call the change-4 assembler from `/debug/context?parent=<id>`
      (shared entry with `run_turn`), extending its return to
      `{messages, dropped: Option<usize>}` if needed — the truncation
      marker is formatted by `run_turn` at request build and is NOT
      part of the returned list; GET handler returns
      `{parent, truncated:{applied, dropped}, messages:[…]}`; unknown
      id 404; walk failure 500 opaque.
- [x] 3.2 Test: preview at X (chain-ending-at-X, pre-marker form) plus
      the new prompt as a final user message reproduces the exact
      ancestor messages a real turn at parent X sends (marker included
      in the live request only when its dropped count is non-null),
      run through the same assembler so cap interplay matches (shared
      fixture with the change-4 witnesses); UPDATE the change-4
      witnesses in `server/tests/context_assembly.rs` to the re-shaped
      assembler (marker asserted at request-build via `last_messages`,
      not in the assembler return) — green; previews leave store+doc
      byte-unchanged; unknown id 404.

## 4. Web: disposable inspector

- [x] 4.1 `web/src` staging write lane: optimistic opinion writes apply
      to a staging replica (fork of the syncing doc), render behind a
      pending marker, and export `staging.export({ mode: "update",
      from: syncDoc.frontiersToVV(syncDoc.frontiers()) })` over `0x02`; the relay echo is the commit ack (apply-on-ack, restage
      from the synced doc); err-4 discards staged ops (nothing to
      compensate in the syncing doc — never stage into it); pending
      marker past timeout → unsynced state, retry re-exports after
      resync or user discards; ids minted by the 4.2 hand-rolled
      module; tip-move authored here: when a turn's
      response commit arrives on the sync plane, rewrite the session
      entry `tip` to that response id (one op, staged like any write).
- [x] 4.2 Session model client-side: entity map + order list readers
      (order-list ids may reference missing/tombstoned entries —
      filter); block→session badge derivation (block on tip's `parents`
      chain); hand-rolled ULID module (26-char Crockford, same-ms
      monotonic increment) in `web/src/` — no npm dep; vitest units in
      `web/test/` for chain membership, badges across a split,
      tombstone filtering, inert text rendering (markup in names/titles
      yields text nodes, not elements), id uniqueness (two mints in one
      ms differ and sort, N rapid mints unique), ack-applies-once (a
      staged entry already in the synced doc renders once after
      re-fork).
- [x] 4.3 Inspector UI on the stub page: projects▸sessions tree with
      tips and pending/unsaved markers, per-message split button
      (authors session entry + order insert), project-creation form
      (path input; refusal message names `projects.roots`), tombstone +
      render-struck-through, context-preview pane via `/debug/context`
      at the selected tip (empty state on null tip). `pnpm build` +
      scan-dist green.

## 5. Two-client end-to-end

- [x] 5.1 Process test (ws_sync precedent): client A creates
      project+session, splits at a committed block, renames; client B's
      doc converges with exactly one new session entry per split; a
      blocked-store assertion proves splits created zero block rows;
      B's `/debug/context` at each tip shows the shared prefix and the
      divergent tails; after a turn completes, A's staged tip-move lands
      and B observes the session tip equal to the new response id; the
      null-tip session's first prompt commits as a root block; after a
      tombstone, `GET /blocks` still serves that session's full history;
      a write touching `order` from a client still severs.

## 6. Gates and scope

- [x] 6.1 `cargo fmt`, `cargo clippy --all-targets -- -D warnings`,
      `cargo test -p server`, `pnpm -C web build`, `pnpm -C web test`,
      `openspec validate sessions --strict` green.
- [x] 6.2 `git diff --stat` confined to `server/src/{doc,sync,app,
      settings*,store/mod,context}`, `server/tests/*`, `web/{src,test}/*`,
      migrations untouched, and this change directory — verified, with
      the transitive closures the task list itself forces named here:
      `server/src/commands/settings_show.rs` (1.1 display requirement),
      `server/src/commands/serve.rs` + `server/src/logging.rs` +
      `server/examples/abort_turn.rs` (the new `Settings` field's
      construction sites — compile closure), and
      `web/{index.html,vite.config.ts}` (4.3 stub page + build wiring),
      and `.github/workflows/ci.yml` (the new web suites must be gated
      there: `pnpm test <file>` is a filter, so the step gained an
      unfiltered full-suite run); migrations byte-unchanged;
      realtime-sync
      requirement text replaced at archive (REMOVED + ADDED delta), not
      edited in place now — and at that archive step, update the live
      realtime-sync Purpose line's "read-only replicas" wording (delta
      format carries no Purpose op; leaving it would contradict the
      lane).
