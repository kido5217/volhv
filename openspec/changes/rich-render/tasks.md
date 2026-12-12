# Tasks: rich-render

## 1. Dependencies and skeleton

- [x] 1.1 Add the grounded deps (proposal list, current npm versions)
      via pnpm, plus devDep `jsdom`; scaffold `web/src/render/` with
      typed placeholder modules (wired by tasks 2–3); commit the
      lockfile; `tsc --noEmit && vite build` green; `pnpm why katex`
      shows a single version — the Context katex constraint. (Chunk
      splitting is verified in 3.1, where the dynamic-import registry
      first makes the engines reachable.)

## 2. Sanitization core

- [x] 2.1 `web/src/render/sanitize.ts`: `htmlProfile` + `svgProfile`
      per design D4 (shared hooks: `on*` attrs, `javascript:` URIs,
      and the fetch-channel URL scrub over both profiles — CSS
      anywhere, URL-bearing attributes everywhere, the one exception
      being `htmlProfile` anchors keeping their href); adversarial
      fixture suite (
      script tag, `img onerror`, SVG script + javascript href, MathML
      mutation probe, `<embed>`/`<object>` controls per profile, and
      the three content-empty svg shapes —
      rootless content-free (byte-empty after sanitize; probed),
      root-wrapped `foreignObject`/animate-family/`<set>`-only
      fences — the nested form written indented across lines as a
      model would emit it
      (`<svg>\n  <g>\n    <foreignObject>…</foreignObject>\n  </g>\n</svg>`
      → whitespace-laden `<svg><g></g></svg>` residue; probed) —
      pinning RECURSIVE emptiness AND that whitespace residue does
      not count — and the URL-emptied remnant: hook-stripped
      `<svg><image href="http://…"/></svg>` (no URL left) and the
      stripped-husk fragment
      (`<svg><defs><g id="i"><foreignObject>…</foreignObject></g>
      </defs><use href="#i"/></svg>` — target survives as a husk,
      paints nothing), and the mutually-referential `use` cycle
      (`<svg><g id="a"><use href="#b"/></g><g id="b"><use
      href="#a"/></g><use href="#a"/></svg>`; visited-set
      termination, paints nothing); all three shapes probed — the
      set pinning D2's content-emptiness triggers — plus the
      egress-channel set (CSS `@import url(http://…)`, style- and
      paint-attribute `url()`, `<set>` SMIL, svg `<a href>`, svg
      `<image href>`, markdown `img` with absolute src, and an
      absolute-URL `srcset` case; positive
      controls: markdown anchor with absolute href survives, `data:`
      img survives, `#fragment` refs survive, `xmlns` survives) —
      every fixture renders with
      zero executable trace, no fetch-triggering absolute or
      protocol-relative URL survives, and the positive controls are
      untouched, and the absolutely-sourced markdown `img` keeps its
      alt text). Gate: vitest.

## 3. Pipeline + router

- [x] 3.1 Build the unified pipeline (remark-parse + gfm + math +
      directive → router → `remark-rehype` bridge
      (`allowDangerousHtml` off) → `rehype-katex` (`output: "html"`)
      → highlight → stringify → `htmlProfile`); the router stamps
      `data-render-class`/`data-render-state` on every top-level block
      (D2), fence placeholders embedding the escaped source via the
      custom bridge handler; registry maps lang → lazy module import.
      Check: `vite build` output listing shows a per-renderer chunk
      for each engine (none bundled into the main chunk).
- [x] 3.2 Wire `main.ts`: committed blocks and the transient pane call
      `renderInto(el, text)` instead of `textContent` (the host
      becomes a `div` — block-level markdown is invalid inside the
      current `<p>`). Check: vitest routing tests — registered langs
      produce placeholders (stub renderers) and prose/table blocks
      carry the `markdown` class; a registered fence nested in a
      list item or blockquote produces a placeholder and hydrates
      (defeats a root.children-only router against the spec's
      "every fenced code block"; enclosing block keeps its
      `markdown` class); an unlabeled fence and a
      `brainfuck` fence render as plain code without throwing and
      trigger zero renderer imports (registry spy); a fence-free page
      shows zero renderer-module import calls (dynamic-import spy;
      chunk-level proof is the 6.2 manual pass); a `python` fence
      carries hljs token markup; raw HTML in markdown leaves no
      element or attribute trace in the DOM (text survives, tags
      dropped — probed); KaTeX math typesets with no `<math>`
      reaching the DOM; GFM table renders with header semantics +
      task checkboxes; a directive fixture pins the content-in-wrapper
      shape; a deferred stub renderer is observed `hydrating` before
      `rendered`; a mixed message (valid + throwing stub + prose)
      isolates to exactly one `fallback` block; a fixture throwing
      below block scope (spied pipeline stage) degrades that message
      to plain text with state `degraded` on its container and the
      other messages' cards rendered.

## 4. Fence renderers

- [x] 4.1 `mermaid` (render → svgProfile sanitize → DOM): valid
      diagram renders; invalid shows state `fallback` + reason;
      engine-free guard for the foreignObject ban: sanitize a
      synthetic labeled SVG (svg-text labels survive, a
      `foreignObject` control is stripped) and assert the
      stub-contract captures `securityLevel: "strict"`,
      `startOnLoad: false`, `htmlLabels: false` on the `initialize`
      call; a fence carrying a `%%{init}%%`/frontmatter directive that
      re-enables HTML labels lands in `fallback` via the
      engine-output `<foreignObject` guard (not a silent
      label-less `rendered`); stub-contract test for the engine
      interface.
- [x] 4.2 `chart` (vegaLite.validate → `compile` → vega View with
      rejecting loader, SVG renderer → `View#toSVG()` → `svgProfile`
      sanitize): valid spec renders; malformed JSON and invalid schema
      each fall back naming the reason; a `data.url` fixture and a
      signal-expression fixture (`fetch('http://evil')`) each land
      with `data-render-class="chart"` and
      `data-render-state="fallback"` plus the rejection reason — the
      fetch spy shows zero requests.
- [x] 4.3 `svg` fence: parse + svgProfile only; malicious-svg fixture
      renders stripped, benign renders whole. Check: vitest — the
      malicious fixture renders benign with zero `script` elements;
      wholly content-empty `svg` fences of all three 2.1 shapes
      (byte-empty, nested (`<svg><g></g></svg>` residue, indented
      input), URL-emptied remnant incl. stripped-husk and
      cyclic-`use` sub-cases) land with
      `data-render-state="fallback"` and the
      sanitizer reason — never an empty region (asserts D2's
      content-emptiness fallback here, at the hydrator's stage); a
      benign text-free shape-only `<svg><path …/></svg>` renders
      whole — the predicate must not false-trigger on text-free
      graphics; two live `<use href="#icon">` references to one
      paintable `<symbol>` render — chain-scoped marking must not
      let a sibling chain's walk empty the second reference.
- [x] 4.4 `dot` via @viz-js/viz (wasm embedded in the engine's own JS
      — probed; no separate `.wasm` asset exists): valid digraph
      renders; garbage falls back. Check: the lazy `dot` chunk sits
      inside scan-dist's JS-text scan set and the byte-scan still
      fails closed and passes; the engine fetches no asset at runtime.
- [x] 4.5 Extend `scan-dist.mjs`'s text pass: keep the host-name
      tripwire, add a generic detector for fetchable `http(s)://` and
      protocol-relative `//host/` URLs, with a per-reason allowlist
      for inert strings (XML namespace constants, engine attribution
      lines), each entry pinning the exact accepted string plus its
      reason; keep the fail-closed empty-set rule; land green against
      the real vendor chunks.

## 5. Streaming integration

- [x] 5.1 Transient pane renders through the pipeline each batch with
      rAF coalescing; fence-repair pre-pass marks the open final
      fence, nested case included — ephemeral text ending inside an
      open `mermaid` fence in a blockquote leaves the nested
      placeholder `streaming` (and the enclosing blockquote
      `rendered`, `markdown` class) with the stub renderer's
      import/call count at 0 across batches, flipping
      `hydrating`→`rendered` on close; a module-level
      per-fence-source cache survives
      element replacement and skips renderer re-runs across repaints.
      Check: vitest — partial `mermaid` fence shows streaming code,
      closes into rendered; after a fence closes, three further pane
      repaints (sibling text growing) leave that renderer's call count
      at 1; rebuilding a committed card with unchanged text re-runs
      zero pipeline stages (stage spy) and re-inserts the memoized
      HTML; a committed block whose text changed renders exactly
      once; three synchronous `onChange` batches in one frame
      coalesce to ≤1 pane refresh (refresh counter; the full
      committed-card DOM rebuild is counted separately); commit
      replaces the pane and stores bytes untouched (client renders the
      string it was given, unrepaired).

## 6. Gates and disclosure

- [x] 6.1 `pnpm -C web test`, `pnpm -C web build` (tsc + scan-dist)
      green; `openspec validate rich-render --strict` green;
      `nix flake check` unaffected.
- [x] 6.2 Record the D7 coverage edge honestly: list which engine
      happy-paths run headless in vitest and which shipped as
      stub-contract + manual README check line; PR body carries the
      list and the manual offline-LAN verification (isolated host,
      every fence class renders, plus a markdown image and a
      CSS/paint-URL svg fixture attempted, browser Network tab shows
      zero requests leaving the origin, and a fresh fence-free page
      load paints with zero renderer-chunk requests — the
      chunk-level proof of lazy loading that 3.2 import spy cannot
      make). RUN 2026-12-12 on the isolated host (WAN down at the
      router, DNS unresolved): all four legs pass; record in PR #23
      body ("Offline-LAN verification — RUN").
