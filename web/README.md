# volhv web client

The stub workspace page: committed blocks in trunk order, live streaming
turns, failed-turn states, and the prompt form. The chat-first web shell
replaces this page in change 7 (PLAN.md) — everything here is the
walking skeleton proving the sync plane end to end.

## Dev loop

```sh
pnpm install     # node deps (loro-crdt pinned to LORO_PAIR_VERSION)
pnpm dev         # Vite on :5173, proxying /ws /turn /blocks to 127.0.0.1:8765
pnpm test        # vitest: cross-language decode guard + sync module units
pnpm build       # tsc + vite build + chunk-split proof + dist byte-scan (served by `volhv serve`)
```

The server side of the loop is `cargo run -p server -- serve` from the repo
root (run the `web/dist` build with `volhv serve --dist web/dist`). Before
starting it, copy `volhv.example.toml` to `volhv.toml` and set a real
`[llm]` key — submissions 503 without one.

## Manual check checklist (task 7.3)

Run the server and open **two** browser tabs at `http://127.0.0.1:8765/`.

1. **Happy path** — type a prompt in tab A, Send. Expect: prompt card
   appears immediately (kind `prompt`), a yellow `streaming` card grows
   under it, then a green `response` card replaces it. Tab B shows the
   same three phases without touching anything. Reload either tab: cards
   persist identically (read surface), no duplicate of the streamed answer.
2. **Busy** — submit again while an answer streams. Expect the amber
   notice "one turn at a time — wait for the answer"; no new card, no
   error toast.
3. **Abort failure** — the scripted mid-stream abort flag is retired
   (llm-turn 5.4): `volhv serve` speaks only the HTTP provider. Boot the
   standalone demo instead: `cargo run -p server --example abort_turn` —
   a scripted provider that dies mid-stream, serving the built page on
   `http://127.0.0.1:8765/` (no key needed; every turn fails on purpose).
   Open the page, submit. Expect: the streaming card is replaced by a red
   `failed` card under the prompt in BOTH tabs (code-3 broadcast); the
   prompt itself stays. (A reload at any point after the failure shows the
   failed card too: the server replays its last 32 turn failures at join.
   The replay window is in-memory only — after a restart it is empty, and
   a reloaded tab repaints the prompt with no failed marker. Unlike the
   old flag, this demo fails EVERY turn; the old "a new submit works"
   beat belongs to the real server and is covered by the test suite.)
4. **Version mismatch** — tamper the build-time constant: edit
   `web/package.json` -> `loro-crdt` to any other version string,
   `pnpm install && pnpm build`, restore package.json, serve the tampered
   dist with `volhv serve --dist web/dist`. Expect: red banner
   "Stale client build", no endless reconnect (WS stays closed).
5. **Mid-stream join** — start a long prompt in tab A, open tab B after
   the stream began. Tab B shows the partial text already streamed, then
   keeps growing (ephemeral `encode_all` on join).

## Rich render — headless coverage & the browser-only edge (design D7)

The render pipeline (`src/render/`) keeps a coverage split honest: what
vitest proves headlessly vs what ships as stub-contract + manual check.

**Proven headless in vitest (real engines, no stubs):** the sanitize gate
and both profiles end to end; the unified pipeline routing, raw-HTML
flattening, KaTeX, GFM, directives; `chart` fences on real vega-lite ->
vega -> SVG including the rejecting-loader and expression-egress legs;
`dot` fences on real @viz-js/viz; `svg` fences fully.

**Stub-contract + manual browser line (jsdom cannot run them):** the
mermaid HAPPY path — mermaid measures text through
`SVGTextElement.getComputedTextLength`, which jsdom does not implement
(probed; shims do not reach it). The engine interface, the
`initialize` pins, the `%%{init}%%`/foreignObject output guard, and the
invalid-fence fallback run against a contract stub — except the invalid
leg, which uses the real engine (it rejects before measurement).

**Manual offline-LAN verification (run before merging a rich-render
change; isolated host, server + browser on one machine, NIC unplugged):**

The fixtures below render with NO working provider: prompts commit and
echo through the same `renderMessage` path (main.ts), so pasting a
complete fence into the prompt box exercises rendering with the NIC
unplugged. Paste each into a prompt card and submit:

1. EVERY fence class paints (paste the fenced block verbatim):

   ````text
   ```mermaid
   graph TD; a-->b
   ```
   ````

   ````text
   ```chart
   {"data":{"values":[{"x":1,"y":2},{"x":2,"y":3}]},"mark":"point","encoding":{"x":{"field":"x","type":"quantitative"},"y":{"field":"y","type":"quantitative"}}}
   ```
   ````

   ````text
   ```svg
   <svg width="40" height="40"><rect width="40" height="40" fill="#0a5"/></svg>
   ```
   ````

   ````text
   ```dot
   digraph G { a -> b }
   ```
   ````

   None shows a `fallback` state it shouldn't.
2. Submit a markdown `![x](http://example.invalid/x.png)` and an `svg`
   fence containing `<image href="http://example.invalid/x.png"/>` and a
   `fill="url(http://example.invalid/#p)"` paint URL. ALSO a mermaid
   fence
   ````
   ```mermaid
   flowchart LR
    A@{ img: "http://example.invalid/p.png", label: "x", h: 60 }
   ```
   ````
   — the `flowchart LR` header is REQUIRED: without it the engine
   rejects the diagram before it ever reaches the image path (round-4
   669 rebut). Flowchart asset images fetch INSIDE the engine, before
   any output gate exists — the network-denial guard must land it in
   `fallback`. ALSO a chart fence
   ````
   ```chart
   {"data":{"values":[{}]},"mark":"image","encoding":{"url":{"value":" https://evil.invalid/p.png"}}}
   ```
   ````
   — the LEADING SPACE in the URL is the round-4 659 rebut: the
   rejection must happen at the loader `sanitize`, so no `<image>`
   node is ever inserted and the fence lands in `fallback`.
   Browser Network tab with EVERY request type enabled (Fetch/XHR **and
   Img** and Other — image loads are not fetches): ZERO requests leave
   the origin (the sanitizer strips them; the render-path denial throws;
   nothing fetches).
3. Watch the Network tab on a FRESH load of a fence-free page: zero
   requests for `mermaid-*.js` / `chart-*.js` / `svg-*.js` / `dot-*.js`
   — the chunk-level proof of lazy loading (the vitest import spy
   covers the same claim at module level).
4. A mermaid diagram with a `%%{init: {'htmlLabels': true}}%%` first
   line lands in `fallback` with "HTML-label directive rejected".
5. Math notation renders: `$\sqrt{x}$`, `$\overrightarrow{AB}$` and
   `$\widehat{ABC}$` show the radical / arrow / hat — these stretchy
   notations are KaTeX inline SVG (round-4 705: an html profile that
   dropped `svg`/`path` silently lost exactly these while `x^2` kept
   looking fine); KaTeX inline SVG survives the html profile.

## Browser verification harness (real Chromium, production chunks)

A checked-in harness drives checklist items 1–3 and 5 (and the egress
fixtures of 2) in a real browser against real production chunks — it
complements, never replaces, the unplugged-NIC ritual:

```sh
cd web
pnpm exec vite build --config vite.browsercheck.config.ts   # -> dist-browser/
python3 -m http.server 8791 --bind 127.0.0.1 --directory dist-browser &
```

Open <http://127.0.0.1:8791/browser-check.html>, then from the console
(or Playwright `browser_evaluate`): `await window.__run()` renders the
fixture battery (all fence classes, KaTeX notations, the denied egress
shapes) and returns per-fixture `{state, svgs, …}`; `await
window.__control()` injects the SAME channels without the sanitizer —
an unsanitized `img`, `image-set("http://evil.invalid/…")` and a raw
`fetch()`. Expected: every request from the fixture path goes to
`127.0.0.1` only (lazy chunks + self-hosted KaTeX woff2 included); the
ONLY external attempts belong to the control (DNS-failed
`ERR_NAME_NOT_RESOLVED` on the reserved `.invalid` TLD); the denied
fixtures show visible fallback notes, never silent blanks. If the
control shows no attempts, the browser is not observing network — the
run proves nothing. The current evidence shot of the KaTeX battery (16
notations incl. `\overrightarrow{AB}` / `\widehat{ABC}`, Chromium 156,
element capture) is checked in at
`docs/browser-check/katex-705.png` — regenerate and commit it whenever
the notation surface or the sanitizer changes. The `mermaid-ok` fixture
is the text-only flowchart that checklist item 1 asks for; its
`state:"rendered"` result and the zero-external network census belong
in the PR record alongside the shot.
