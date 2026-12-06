# Tasks: rich-render

## 1. Dependencies and skeleton

- [ ] 1.1 Add the grounded deps (proposal list, current npm versions)
      via pnpm, plus devDep `jsdom`; commit the lockfile; `tsc --noEmit
      && vite build` green with renderer chunks split (verify a
      per-renderer chunk appears in dist output listing; `pnpm why
      katex` shows a single version — the Context katex constraint).

## 2. Sanitization core

- [ ] 2.1 `web/src/render/sanitize.ts`: `htmlProfile` + `svgProfile`
      per design D4 (shared hooks for `on*` attrs and `javascript:`
      URIs; `svgProfile` also drops absolute/protocol-relative
      `href`/`src`); adversarial fixture suite (script tag, `img
      onerror`, SVG script + javascript href, MathML mutation probe,
      and a wholly forbidden `<foreignObject>` svg sanitizing to empty
      output — the trigger for D2's empty-output fallback) — every
      fixture renders with zero executable trace. Gate: vitest.

## 3. Pipeline + router

- [ ] 3.1 Build the unified pipeline (remark-parse + gfm + math +
      directive → router → `remark-rehype` bridge
      (`allowDangerousHtml` off) → `rehype-katex` (`output: "html"`)
      → highlight → stringify → `htmlProfile`); the router stamps
      `data-render-class`/`data-render-state` on every top-level block
      (D2), fence placeholders embedding the escaped source via the
      custom bridge handler; registry maps lang → lazy module import.
- [ ] 3.2 Wire `main.ts`: committed blocks and the transient pane call
      `renderInto(el, text)` instead of `textContent` (the host
      becomes a `div` — block-level markdown is invalid inside the
      current `<p>`). Check: vitest routing tests — registered langs
      produce placeholders (stub renderers) and prose/table blocks
      carry the `markdown` class; a `brainfuck` fence stays code and
      triggers zero renderer import calls (registry spy); a
      fence-free page shows zero renderer-module import calls
      (dynamic-import spy; chunk-level proof is the 6.2 manual pass);
      a `python` fence carries hljs token markup; raw HTML
      in
      markdown leaves no element or attribute trace in the DOM (text
      survives, tags dropped — probed); KaTeX math typesets with no
      `<math>` reaching the DOM; GFM table renders with header
      semantics + task checkboxes; a directive fixture pins the
      content-in-wrapper shape; an unknown-language (`brainfuck`) and
      an unlabeled fence render as plain code without throwing; a
      deferred stub renderer is observed `hydrating` before `rendered`;
      a mixed message (valid + throwing stub + prose) isolates to
      exactly one `fallback` block; a fixture throwing below block
      scope (spied pipeline stage) degrades that message to plain text
      with state `degraded` on its container and the other messages'
      cards rendered.

## 4. Fence renderers

- [ ] 4.1 `mermaid` (strict securityLevel, `htmlLabels: false`, render
      → svgProfile sanitize → DOM): valid diagram renders; invalid
      shows state `fallback` + reason; a labeled diagram's label text
      survives the sanitize round-trip (guards the foreignObject ban);
      stub-contract test for the engine interface.
- [ ] 4.2 `chart` (vegaLite.validate → `compile` → vega View, SVG
      renderer → `View#toSVG()` → `svgProfile` sanitize): valid spec
      renders; malformed JSON and invalid schema each fall back naming
      the reason.
- [ ] 4.3 `svg` fence: parse + svgProfile only; malicious-svg fixture
      renders stripped, benign renders whole.
- [ ] 4.4 `dot` via @viz-js/viz (wasm embedded in the engine's own JS
      — probed; no separate `.wasm` asset exists): valid digraph
      renders; garbage falls back. Check: the lazy `dot` chunk sits
      inside scan-dist's JS-text scan set and the byte-scan still
      fails closed and passes; the engine fetches no asset at runtime.
- [ ] 4.5 Extend `scan-dist.mjs`'s text pass: keep the host-name
      tripwire, add a generic detector for fetchable `http(s)://` and
      protocol-relative `//host/` URLs, with a per-reason allowlist
      for inert strings (XML namespace constants, engine attribution
      lines); keep the fail-closed empty-set rule; land green against
      the real vendor chunks.

## 5. Streaming integration

- [ ] 5.1 Transient pane renders through the pipeline each batch with
      rAF coalescing; fence-repair pre-pass marks the open final fence
      `streaming`; a module-level per-fence-source cache survives
      element replacement and skips renderer re-runs across repaints.
      Check: vitest — partial `mermaid` fence shows streaming code,
      closes into rendered; after a fence closes, three further pane
      repaints (sibling text growing) leave that renderer's call count
      at 1; the committed path re-renders a block only when its text
      changed; three synchronous `onChange` batches in one frame
      coalesce to ≤1 render pass (pass counter); commit replaces the
      pane and stores bytes untouched (client renders the string it
      was given, unrepaired).

## 6. Gates and disclosure

- [ ] 6.1 `pnpm -C web test`, `pnpm -C web build` (tsc + scan-dist)
      green; `openspec validate rich-render --strict` green;
      `nix flake check` unaffected.
- [ ] 6.2 Record the D7 coverage edge honestly: list which engine
      happy-paths run headless in vitest and which shipped as
      stub-contract + manual README check line; PR body carries the
      list and the manual offline-LAN verification (isolated host,
      every fence class renders, browser Network tab shows zero
      requests leaving the origin).
