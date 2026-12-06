# Proposal: rich-render

## Why

The harness's whole reason to be a web app is rich model output, and
today the page renders response text as plain escaped strings: a
Mermaid diagram, a chart spec, a table, or math arrives as literal
backticks. The pivot locked **declarative-only** rendering — parse,
never run — and the multi-renderer architecture needs one load-bearing
seam: an AST-level fence router (interception at `code(lang=…)`) that
survives unchanged into the change-7 shell. Landing it on the current
vanilla page proves the pipeline against real streamed text before any
framework exists to hide behind.

## What Changes

- A **renderer registry** on the web client: model text is parsed as
  Markdown (GFM) into an AST; fenced blocks whose language is registered
  are routed to that renderer's lazily-loaded module; everything else
  follows the default path. Registered languages: `mermaid`, `chart`
  (Vega-Lite JSON), `svg`, `dot` (Graphviz).
- **Text formatting**: GFM tables and task lists as plain accessible
  HTML; KaTeX for `$…$`/`$$…$$`; syntax-highlighted fenced code for
  unregistered languages.
- **Security collapses to one gate**: every rendered artifact —
  Markdown HTML, Mermaid and Graphviz SVG, Vega chart SVG, sanitized
  `svg` fences, KaTeX HTML — passes DOMPurify before touching the DOM;
  raw model HTML stays off; no iframe, no eval of model code outside
  the renderers' whitelisted expression surface, no executable
  artifact surface (declarative-only invariant); model content never
  triggers a browser request beyond the application's own origin
  (chart data-URL loaders reject; markdown images and svg url()/href
  channels are scrubbed by the sanitizer hook).
- **Honest failure**: a renderer error (bad spec, bad SVG) swaps that
  one block to a code view of its source plus a one-line reason; the
  rest of the message renders; the page never crashes and never shows a
  blank pane.
- **Streaming parity**: ephemeral in-flight text renders through the
  same pipeline with fence repair (an unterminated fence shows as
  streaming code until closed); display-only repair never touches
  stored bytes.
- **Self-hosting holds**: all renderer engines, workers, and fonts ship
  from the app origin via Vite chunks; the existing dist byte-scan
  (zero CDN URLs, fail-closed) stays green as a gate.

## Capabilities

### New Capabilities

- `rich-render`: content-class routing for model output — the fence
  registry, per-class rendering guarantees, sanitization posture,
  failure fallback, streaming behavior, self-host and lazy-load
  constraints, and test hooks.

### Modified Capabilities

- `web-client`: none at requirement level — the in-flight/transient and
  committed-rendering requirements are rendering-agnostic; this change
  fulfills them with richer output, changing no stated contract.

## Impact

- `web/package.json` — new dependencies (versions grounded
  2026-12-06): `unified` 11, `remark-parse` 11 + `remark-gfm` 4 +
  `remark-math` 6 + `remark-directive` 4 + `remark-rehype` 11,
  `rehype-stringify` 10 + `rehype-katex` 7 + `rehype-highlight` 7
  (`highlight.js` 11), `katex` 0.16 (pinned to the line
  `rehype-katex`@7 hard-depends on; a 0.19.x pin forces a second
  KaTeX copy — typeset HTML and CSS from different releases),
  `dompurify` 3.5, `mermaid` 12 (supersedes the survey-era 11),
  `vega-lite` 6 + `vega` 6 (compile → `View#toSVG()`; no
  `vega-embed`), `@viz-js/viz` 3 (wasm embedded in its own JS — no
  `.wasm` asset); dev: `jsdom` 31 for vitest.
- `web/src/` — new `render/` module (pipeline + registry + four
  renderer modules, each a dynamic `import()`); `main.ts` routes both
  committed and ephemeral text through it.
- No server change of any kind: fence conventions live in model output,
  payloads stay opaque, provenance untouched.
- `web/scripts/scan-dist.mjs` — text pass keeps its host-name
  tripwire and gains a generic `http(s)://` + protocol-relative
  detector with a documented inert-string allowlist; it becomes the
  enforced gate for the new
  assets (KaTeX fonts, lazy renderer chunks, viz-js's embedded wasm
  bytes), with a PR-disclosed offline-LAN manual check as the runtime
  guarantee.
