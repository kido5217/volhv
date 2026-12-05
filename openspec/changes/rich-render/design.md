# Design

## Context

See proposal.md — Why. Current state: `web/src/main.ts` renders block
text via `textContent` (a safe but featureless escape hatch); ephemeral
tokens arrive pre-batched on the ~100 ms server tick (#357) through
`sync.ts`; the page is plain TS on Vite 8 with a fail-closed dist
byte-scan (`web/scripts/scan-dist.mjs`) and the `scrubWasmSourceMaps`
precedent for asset-byte discipline. No framework until change 7 — the
registry must be DOM-agnostic where it counts: its seam is
(source, element) → rendered, not (source, component).

Versions grounded 2026-12-06 via npm: unified 11.0.5, remark-parse
11.0.0, remark-gfm 4.0.1, remark-math 6.0.0, remark-directive 4.0.0,
rehype-stringify 10.0.1, rehype-highlight 7.0.2 (highlight.js 11.12.0),
katex 0.19.1, dompurify 3.5.1, **mermaid 12.4.1** (supersedes the
survey-era "11" in PLAN.md's notes), vega-lite 6.5.0, vega 6.4.0,
vega-embed 7.4.0, @viz-js/viz 3.31.0.

## Goals / Non-Goals

**Goals:**
- One AST-level routing seam; four fence renderers; sanitization as the
  single security gate; fallback that always tells the truth.
- Streaming and committed text share the pipeline byte-for-byte at the
  parse level (repair is display-side only).
- The whole registry survives move-into-shell (change 7) as a module
  boundary: no globals, framework-free contract.

**Non-Goals:**
- Model-side prompting for these conventions (the harness's system
  prompt is change-5-adjacent product surface; renderers must degrade
  sanely to whatever models emit), executable artifacts (banned by the
  declarative-only lock), framework integration, table virtualization
  (datahub-era concern for huge tables; ordinary chat tables stay
  plain), print/export.

## Decisions

### D1 Pipeline: remark → router → rehype → stringify → DOMPurify
`unified()` + `remark-parse` (gfm, math, directive) → mdast router
plugin → `rehype-raw` **absent** (raw HTML stays text — the off-by-
default rule is structural: without the raw plugin, HTML nodes never
exist) → `rehype-highlight` on code nodes → `rehype-stringify` →
`DOMPurify.sanitize` → `innerHTML`. remark-directive is mounted so
`:::name` syntax parses to nodes; v1 has no directive handlers —
directives flatten to their content (the seam change 8's fragments will
use). Alternative: `marked` + per-token hooks (chosen by Open WebUI) —
rejected: no AST to route on; the fence-node interception is the point.

### D2 Router placeholders double as fallback
For a registered `code` node the router emits
`<div data-render-class=lang data-render-state="streaming|rendered|fallback">`
containing the **escaped source as a `<pre>`**. Renderers hydrate
placeholders after insertion (find `[data-render-state]` → dynamic
`import()` the module → `render(source, el)`; throw ⇒ set state
`fallback` + one-line reason, source was already visible). Consequences:
no-JS/failed-import still shows source; renderer crash cannot blank the
block; the code view is the fallback, not a second renderer path.
Registry: `Map<lang, () => import(...)>` — Vite splits each renderer
into its own self-hosted chunk.

### D3 Engines per class
- `mermaid`: `initialize({ startOnLoad: false, securityLevel: "strict" })`,
  `render(id, src)` → SVG string → D5 sanitizer profile → DOM.
- `chart`: `vegaLite.validate(spec)` first (errors ⇒ fallback with the
  validation messages); then `vega-embed` with `{ actions: false,
  renderer: "svg", tooltip: false }` (SVG renderer: no canvas
  dependency; embed without tooltips avoids the vega-tooltip peer).
- `dot`: `@viz-js/viz` (maintained WASM Graphviz; viz.js is abandoned)
  → SVG → same profile. Its `.wasm` rides Vite's asset pipeline as a
  URL import, served same-origin; scan-dist already walks `.wasm`.
- `svg`: parse-and-sanitize only (D5), never direct `innerHTML`.
All four lazy; none may touch `window` at import time beyond their own
init guard (keeps vitest able to import modules without a page).

### D4 Sanitizer profiles live in one module
`render/sanitize.ts` exports `htmlProfile` (DOMPurify defaults +
`ADD_TAGS` none + MathML kept off via default config minus KaTeX needs)
and `svgProfile` (SVG subset; FORBID `script, foreignObject, animate,
embed, object`; `on*` and `javascript:` URIs stripped by hook). KaTeX
output is sanitized with `htmlProfile` too (defense-in-depth: KaTeX
already rejects raw HTML — the gate stays uniform, no per-renderer
exemptions). Adversarial fixture file: `<script>`, `img onerror`,
SVG `<script>` + `href="javascript:"`, MathML mutation-XSS probe.

### D5 Streaming = same pipeline + repair pre-pass + block cache
Ephemeral onChange calls `renderInto(pane, text)` where `text` passes a
repair pre-pass: if the text ends inside an open fence, close it
display-side and mark that block `data-render-state="streaming"`.
Refresh coalescing: tokens already arrive batched (~100 ms); the pane
additionally coalesces via `requestAnimationFrame`. A per-element cache
keyed on fence-source string skips renderer re-runs while a diagram
fence keeps growing (flicker-free streaming). The committed path renders
unrepaired text; repair never round-trips anywhere (the store owns the
bytes; the transient pane is deleted at commit like today).

### D6 Test hooks are the contract, not conveniences
`data-render-class` + `data-render-state` are the change-7 shell's and
future e2e's stable selectors — specified in the spec delta precisely so
renaming them is a breaking change later.

### D7 Testing strategy under jsdom limits
Registry, router, sanitizer, fallback, repair, and cache logic are
pure-ish and fully unit-tested with stub renderers (fake modules
registered alongside the real four). Engine happy-paths get smoke tests
where jsdom allows (KaTeX fully; vega-lite SVG renderer largely;
mermaid/viz best-effort — if an engine needs real layout, its smoke
test asserts fallback-free completion via the data-render-state
attribute and, where impossible, the engine ships with contract tests
against a stubbed module plus a README manual-check line, stated as a
known coverage edge in the PR, not hidden).

## Risks / Trade-offs

- **Chunk weights**: mermaid ≈ 2–3 MB raw (lazy, only when a fence
  appears); vega trio similar. Accepted for an opt-in rich-output
  harness; the alternative (server-side pre-rendering) would leak
  renderer code paths into the content authority — worse.
- **jsdom smoke edges**: mermaid/viz happy-paths may not run headless;
  mitigated by D7's explicit disclosure and stub-contract coverage of
  everything except the engine's own drawing.
- **Mermaid 12 churn**: major-12-era APIs verified at implementation
  time against the pinned version's docs (the survey-era notes said 11;
  superseded, recorded above).
- **Directive mount without handlers**: tiny dead code now; buying the
  change-8 seam for one plugin.

## Open Questions

None blocking.
