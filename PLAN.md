# volhv build plan

Roadmap from "settings + logging done" to a working multi-user block
harness. Each change is one OpenSpec change with its own stand-alone check.
Validated against ecosystem practice 2026-12-01; major pivot 2026-12-05 to
a chat-first web shell and a sessions/projects domain (survey notes at the
bottom).

## Where we are

Done: `settings` (defaults < file resolve ladder, fail-fast), `logging`
(tracing facade, stderr + opt-in file sink), CLI skeleton (`volhv` with
`settings` subcommand, `--config`), (1) `server-block-store` (append-only
SQLite spine, test-proven), (2) `walking-skeleton` (HTTP + WS sync,
pinned WASM serving, scripted turn end to end, one global busy slot,
ephemeral token channel, stub page), (3) `llm-turn` plus follow-ups
(real OpenAI-compatible streaming client, usage/timing/provenance
envelope, retry budgets, real provider tokens over the existing
ephemeral channel).

Not yet built: context assembly (change 4 — turns are stateless today,
`provider.rs` sends exactly one message), sessions/projects (change 5),
the render registry (change 6), the web shell (change 7).

## Design pivot (2026-12-05)

- **Canvas demoted; chat-first.** Old (4) `web-canvas` (Nuxt + Vue Flow,
  canvas-as-primary-workspace) is dead as a base. The workspace is three
  columns: project tree with sessions inside | chat (input bottom,
  streamed answers top) | a workspace column where fragments and
  visualizations live as tabs; the graph may return there later as one
  tab.
- **Web stack: React 19** on the existing Vite 8 + pnpm workspace;
  Tailwind 4; shadcn/ui vendored in-repo (copy-in, no registry fetch at
  build, no CDN); react-resizable-panels (3-column, collapse state
  persists in localStorage); react-virtuoso chat scroller. SolidJS
  rejected (near-zero chat ecosystem); vanilla demoted to "not yet".
- **Declarative-only rendering.** No model-authored code executes
  anywhere: parse, never run. No iframe sandboxes, no executable
  artifacts; DOMPurify on all rendered output is the only security gate;
  raw model HTML off by default in v1.
- **Sessions and projects.** Folder = project — a live anchor for the
  future fs plane, validated at creation against a settings-declared root
  allow-list, allowed to not exist yet. Sessions nest inside projects,
  each with its own context. Projects/sessions/tips are Loro opinions;
  the block tree stays the only server-side truth; **the server never
  interprets sessions** — `POST /turn`'s existing `parent` field is the
  whole session handoff. **Split** = a new session whose tip is the
  chosen block: history shared up to the split point, forever split
  (never merged, no copy variant — copying history is graft machinery,
  a different tool). **Delete** tombstones the opinion; blocks are
  immortal. Validated against pi (docs.pi.dev sessions + session-format:
  tree sessions feeding the model the active branch only, cwd-grouped
  project storage, forever-split forks, additive compaction) and
  opencode (folder-scoped session store; layout form only, not a stack
  basis).
- **Opinion write-back lane (prerequisite, lands with change 5).**
  Today replicas are read-only: the realtime-sync spec forbids peer-sent
  document updates (a writer is severed). The session model only works
  once the server accepts, relays, and persists client-authored Loro
  updates — restricted to opinion containers (projects, sessions, tips).
  Change 5 MODIFIES that requirement; its design.md must decide which
  containers clients may write, how opinion updates are validated
  (schema, not meaning — server stays session-blind), and how they
  persist when no block row accompanies them.
- **Tip contract.** Tip = a response block id (null = empty session).
  The client moves the tip when the turn's response commit arrives on
  the sync plane — the id is learned where it is already published; the
  202 body carries only the prompt id, and the prompt is not the tip
  (the next turn must parent under the response). A failed turn commits
  no response block (turn-streaming spec), so the tip never moved and no
  restore is needed: the orphaned prompt stays an off-path sibling whose
  text can never enter a context walk, and a retry parents under the
  unchanged tip. The global busy slot (change 2) serializes turns,
  confining multi-tab races to visible, recoverable sibling branches.
  A tip move is a client-authored Loro update — it rides the opinion
  write-back lane above.
- **No active-form pointer.** Context = the SQLite parent-walk from tip;
  branch alternatives are siblings, provably off-path. The tree itself
  encodes which form is active (the child the chain continued through).
  No Loro reads at query time.

## Sequence (series — one change lands fully before the next opens)

```
 settings+logging > (1) store > (2) skeleton > (3) llm-turn   [done]
                                                          |
   (4) context-turns ..... ancestors walk assembles context;
                           messages-list provider trait; tip contract
                                                          |
   (5) sessions ........... projects+sessions entities, split, roots
                           + disposable stub-page inspector
                                                          |
   (6) rich-render ....... render registry on the vanilla page;
                           survives into the shell unchanged
                                                          |
   (7) web-shell ......... React 3-column shell; tree column replaces
                           the inspector; chat via the registry
                                                          |
   (8) fragments ......... content-as-reference; fragment tree beside
                           the doc tree
                                                          |
   (9) fs-plane .......... .streams/ mirror; files/ tools on the
                           project anchor
                                                          |
  (10) compaction ........ additive summaries; tip stays authoritative
```

| # | Change | Lands | Check that can fail alone |
|---|--------|-------|---------------------------|
| 4 | `context-turns` | Server assembles the ancestor path from the `parent` param (pure SQLite walk, no Loro read at query time); `Provider::generate` takes a messages list, not a string; ScriptedProvider follows; tip contract recorded in design.md | Witness: the 2nd turn's provider request carries turn 1's prompt+response; a split sibling's blocks are provably excluded from the walk |
| 5 | `sessions` | opinion write-back lane (server accepts/relays/persists client-authored Loro updates for opinion containers; MODIFIES realtime-sync's read-only-replica requirement); projects/sessions Loro containers (ordered list + side map, `{id, title, project, tip}`); split op (new session, tip pointer, shared history, forever-split); delete = tombstone, blocks stay; settings root allow-list, project path validated at creation (may not exist — future fs anchor); context-preview debug endpoint = the assembler in dry-run; disposable vanilla inspector (session tree, tips, split button, per-message session badges, context preview) | A client-authored split in one browser appears in a second browser (write-back relays); A and B preview divergent contexts; zero duplicate blocks created by the split; deleted session's blocks still readable; a path outside the roots is refused; a peer still cannot write block placement or content |
| 6 | `rich-render` | Renderer registry on the vanilla page: remark -> rehype -> directives -> fences -> custom -> math -> DOMPurify; fenced `mermaid`, `chart` (Vega-Lite), `svg`, `dot`; GFM tables + task lists; KaTeX on `$..$`; failed specs fall back to code view; lazy-loaded, fully self-hosted assets | Vanilla page renders fenced mermaid + vega + table + math with data-testid hooks; a broken vega spec shows the code, not an error; dist byte-scan finds zero CDN URLs |
| 7 | `web-shell` | React 19 + Tailwind 4 + vendored shadcn/ui replaces the stub; react-resizable-panels three columns (collapse state localStorage); react-virtuoso chat wired to the registry; column 1 = the real session tree with the split gesture; tabbed workspace shell | Two browsers: real session list syncs live, a split appears in both, collapse state persists; `pnpm build` + CDN scan green |
| 8 | `fragments` | Content-as-reference: a fragment is a block referencing doc blocks; fragment tree as a second Loro root container beside the doc tree; the LLM copies referenced content at commit; reference-jump semantics settled in design.md | A fragment grafted at another point still leaves every block with exactly one path to root; context assembly includes referenced content per the agreed rule |
| 9 | `fs-plane` | Project anchor consumed: `.streams/` mirror of active sessions' prompts/responses (rename-safe, never overwrite, atomic publish, mirror on change only, per-project opt-out); `files/` tools + editor affordance; context-file discovery (the AGENTS.md analogue) | Switching session A -> B shows both mirror files, none overwritten; the project's context file appears in assembled context |
| 10 | `compaction` | Additive compaction (pi pattern): a summary block kind + the walk stops at summary boundaries; originals immutable, tip stays authoritative | A long session stays in budget; originals remain readable; a failed compaction corrupts nothing |

Supersessions: old (4)/(5) (web-canvas / graph-depth) split into the
context assembly (now change 4 — the load-bearing server gap), the shell
(7) and fragment/graft semantics (8).

## Why this order

- **Context first** — a chat column without history is a demo, not a
  product; the gap is verified in code (single-message requests today).
  It also gives the tip contract something to mean.
- **Domain before shell** — the shell is the big opinionated investment;
  sessions are cheap metadata that will churn. Building 5 before 7 means
  the shell is designed against real data (the inspector, used daily),
  not stub guesses. Change 5 is also the first feature that exercises the
  multi-replica opinion-sync bet for real (shared live session list).
- **Registry before shell** — deliberately framework-agnostic: it lands
  on the vanilla page and survives into the shell unchanged.
- **Series** (decided 2026-12-05) — one tree, one gate at a time; after
  every change the running product strictly improves.
- Original validation still stands: skeleton-first (O'Reilly 97 Things
  ch. 60); scripted providers + key-gated smokes (purista.dev); event
  log authoritative + stream-end commit (suzent); CRDT-for-opinions
  hybrid (mechcrate.dev); standardized relay shape (scriptor,
  loro-websocket-server, y-sweet); FE/BE side-by-side processes
  (Open WebUI run-from-source).

## Invariants that hold across every change

- SQLite is the append-only content log (prompt, response, provenance,
  usage, timing). Loro holds only mutable opinions — order, project/
  session entities, tips. Pane width/collapse state is per-tab
  localStorage, not Loro. No active-form pointer: the tree encodes
  which form is active. The immutability boundary is the
  Loro/SQLite line.
- Block tree lives in SQLite parent edges; every block has exactly one
  path to root. Never an LoroTree, never a Loro UndoManager (upstream
  corruption in loro-dev/loro: #1055, #1182, #1361; #1308 is a missing
  feature, not corruption).
- Server is session-blind: `parent` is the whole handoff; split, rename,
  tip-move and delete are client Loro operations relayed (from change 5)
  through the opinion write-back lane, which the server validates by
  schema, never by meaning. Once split, forever split.
- Replicas write only opinions: from change 5, the sole client-authored
  Loro updates are project/session/tip entries; until then no
  client-authored update exists at all, and after it block placement,
  order, and all content stay server-authored. Peer writes outside
  opinion containers are, and remain, a protocol violation.
- Deleting a session tombstones an opinion and never deletes blocks;
  retention policy is a future thread, not a gap.
- Server serves the pinned loro-crdt WASM itself (never a CDN);
  version-stamped handshake; binary update format only. Same rule for
  all web assets: registry deps lazy-load, everything self-hosted, the
  dist byte-scan forbids CDN URLs.
- All rendered model output passes DOMPurify; declarative-only — parse,
  never run.
- Mid-stream content rides the ephemeral channel; the block commits to
  SQLite as one row at stream end; pending updates are persisted so
  restart loses nothing.
- Browsers are disposable replicas: full-state handoff via version
  vectors, no custom resume protocol.
- Frontend uses pnpm; React 19 + Tailwind 4 + vendored shadcn/ui.
- Provenance envelope on response blocks
  `{model, url, usage, timing, finish_reason}`; prompt blocks NULL
  (resolved with change 3).

## Open decisions

- RESOLVED 2026-12-05: provider wire format (OpenAI-compatible, built in
  3); repo layout (`server/` + `web/` workspaces); web framework
  (React 19); canvas-as-base (dead); session/project model and tip
  contract; declarative-only rendering.
- Open for change 4: ancestor truncation cap and marker form.
- Open for change 5: the write-back lane's validation model and the
  persistence path for opinion updates that accompany no block row;
  split from any block vs prompts-only; exact settings grammar for the
  roots list; debug endpoint shape. design.md items, not gaps — except
  the write-back lane, which is a real contract inversion and the
  heaviest thing change 5 carries.
- Open for change 7: none blocking — pane and collapse state is
  localStorage per tab; a Loro-synced camera, if multi-user sharing
  ever demands it, must enter as a named opinion container in the
  write-back lane's schema (it is not one today, and no client camera
  writes exist to grandfather).
- Open for change 8: fragment reference-jump semantics in the context
  walk (query-time inlining, nesting, cycle guard over reference hops).
- Open for change 9: `.streams/` naming across sessions; context-file
  discovery rules; file tool set + root policy.
- Open for change 10: summary boundary selection and budget math (the
  per-response usage envelope is the data source); auto vs manual.

## Survey notes

- 2026-12-05 (pivot): pi docs — docs.pi.dev/latest/sessions and
  /session-format (entry trees via id/parentId; the model receives the
  active branch only; cwd-stamped, directory-grouped session storage;
  /tree tip-move, /fork forever-split, /clone copy; additive
  compaction). opencode sst/opencode — folder-scoped session store;
  layout-form reference only. Chat-harness stack survey — React 19 +
  shadcn/ui + Tailwind 4 consensus across LibreChat 0.8.9 and LobeChat;
  render pipelines scraped from LibreChat + Open WebUI 0.13.5
  dependency trees (remark/DOMPurify/KaTeX/Mermaid + chart lib +
  virtualized tables).
- 2026-12-01 (original): O'Reilly 97 Things ch. 60; purista.dev/harness/
  testing; suzent chat-log writeup; mechcrate.dev local-first sync
  engines; truespar/scriptor + loro-websocket-server + y-sweet relay
  shapes; Open WebUI run-from-source guide.
