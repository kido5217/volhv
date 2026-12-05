# Tasks: rich-render

## 1. Dependencies and skeleton

- [ ] 1.1 Add the grounded deps (proposal list, current npm versions)
      via pnpm; commit the lockfile; `tsc --noEmit && vite build` green
      with renderer chunks split (verify a per-renderer chunk appears
      in dist output listing).

## 2. Sanitization core

- [ ] 2.1 `web/src/render/sanitize.ts`: `htmlProfile` + `svgProfile`
      per design D4 (shared hooks for `on*` attrs and `javascript:`
      URIs); adversarial fixture suite (script tag, `img onerror`,
      SVG script + javascript href, MathML mutation probe) — every
      fixture renders with zero executable trace. Gate: vitest.

## 3. Pipeline + router

- [ ] 3.1 Build the unified pipeline (remark-parse + gfm + math +
      directive → router → highlight → stringify → `htmlProfile`);
      router emits `data-render-class`/`data-render-state`
      placeholders embedding the escaped source (D2); registry maps
      lang → lazy module import.
- [ ] 3.2 Wire `main.ts`: committed blocks and the transient pane call
      `renderInto(el, text)` instead of `textContent`. Check: vitest
      routing tests — registered langs produce placeholders (stub
      renderers), `brainfuck` stays highlighted code, raw HTML in
      markdown shows as text, KaTeX math typesets, GFM table renders
      with header semantics + task checkboxes.

## 4. Fence renderers

- [ ] 4.1 `mermaid` (strict securityLevel, render → svgProfile
      sanitize → DOM): valid diagram renders; invalid shows state
      `fallback` + reason; stub-contract test for the engine interface.
- [ ] 4.2 `chart` (vegaLite.validate → vega-embed svg, actions/tooltip
      off): valid spec renders; malformed JSON and invalid schema each
      fall back naming the reason.
- [ ] 4.3 `svg` fence: parse + svgProfile only; malicious-svg fixture
      renders stripped, benign renders whole.
- [ ] 4.4 `dot` via @viz-js/viz (WASM as same-origin Vite asset):
      valid digraph renders; garbage falls back. Check: dist byte-scan
      still fails closed and passes (new WASM included in scan set).

## 5. Streaming integration

- [ ] 5.1 Transient pane renders through the pipeline each batch with
      rAF coalescing; fence-repair pre-pass marks the open final fence
      `streaming`; per-fence source cache skips renderer re-runs.
      Check: vitest — partial `mermaid` fence shows streaming code,
      closes into rendered; cache proves single renderer call across
      three growth batches; commit path replaces the pane and stores
      bytes untouched (client renders the string it was given,
      unrepaired).

## 6. Gates and disclosure

- [ ] 6.1 `pnpm -C web test`, `pnpm -C web build` (tsc + scan-dist)
      green; `openspec validate rich-render --strict` green;
      `nix flake check` unaffected.
- [ ] 6.2 Record the D7 coverage edge honestly: list which engine
      happy-paths run headless in vitest and which shipped as
      stub-contract + manual README check line; PR body carries the
      list.
