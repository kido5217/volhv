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
remark-rehype 11.1.2, rehype-stringify 10.0.1, rehype-katex 7.0.1,
rehype-highlight 7.0.2 (highlight.js 11.12.0), katex **0.16.47**,
dompurify 3.5.1, **mermaid 12.4.1** (supersedes the survey-era "11";
PLAN.md pins no version), vega-lite 6.5.0, vega 6.4.0, @viz-js/viz
3.31.0; dev: jsdom 31.0.1. Two entries are ecosystem-forced, probed in
a throwaway install the same day: katex rides the 0.16 line because
`rehype-katex@7` and micromark-extension-math hard-depend on
`katex ^0.16.0` — a top-level 0.19.x yields two KaTeX versions (one
typesets the HTML, the other ships the CSS); 0.16.47 aligns the tree
to a single version. `vega-embed` is not a dependency (D3 renders the
Vega View directly).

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
  prompt is a later context-files lane's product surface; renderers
  must degrade sanely to whatever models emit), executable artifacts
  (banned by the
  declarative-only lock), framework integration, table virtualization
  (survey-era concern for huge tables; ordinary chat tables stay
  plain), print/export.

## Decisions

### D1 Pipeline: remark → router → bridge → rehype → stringify → DOMPurify
`unified()` + `remark-parse` (gfm, math, directive) → mdast router
plugin → `remark-rehype` bridge (`allowDangerousHtml` **off**) →
`rehype-katex` (option `output: "html"`, see D4) → `rehype-highlight`
on code nodes (default `common` subset — 37 grammars — with `detect:
false`; a fence naming an unbundled language does not throw: v7 renders
plain code keeping the language class, probed on the pinned version,
which exposes no `ignoreMissing`-style option) → `rehype-stringify` → `DOMPurify.sanitize` →
`innerHTML`. `rehype-raw` is **absent** and the bridge's raw-
persistence stays off — one structural rule: probed on the installed
pipeline, raw model HTML is flattened at the bridge, tags and
attributes dropped while inner text survives as text
(`<script>alert(1)</script>` arrives as the string "alert(1)") — the
sanitizer never receives raw elements and no HTML parser can execute
them. remark-directive is mounted so `:::name` syntax parses to nodes;
v1 has no directive handlers — directive content renders inside the
bridge's default wrapper with the marker syntax gone (probed; task 3.2's
fixture pins today's flatten behavior; the seam change 8's fragments
will use is remark-directive's *node parse*, not the wrapper shape —
the v1 default handler owns that geometry). remark-math keeps `singleDollarTextMath` at its
default `true` because the spec mandates `$…$` inline math; the
accepted cost (probed) is currency prose — "a $5 and $10 bill"
typesets as math — matching mainstream chat renderers, with a one-flag
retreat if it ever misfires on users. Alternative: `marked` +
per-token hooks (chosen by Open WebUI) — rejected: no AST to route on;
the fence-node interception is the point. PLAN's "remark → rehype →
directives → … → math → DOMPurify" enumerates components, not strict
order: gfm/math/directive extend the remark side; katex and highlight
run on hast; PLAN's "custom" slot is this change's fence registry
(D2).

### D2 Router placeholders double as fallback
The router walks the whole tree, so a registered fence nested in a
list item or blockquote routes too — the spec says *every* fenced
block; class stamping stays block-granular: for every top-level node
it stamps a `data-render-class` (registered lang / `code` for
unregistered & unlabeled fences / `markdown` for everything else,
nested ROUTED fences inheriting their enclosing block's class —
non-routed nested content carries no stamp, it is part of the
block's markdown body) and a `data-render-state` (`streaming`
reserved for the block that IS the repaired open fence — the
enclosing block of a nested open fence is NOT marked streaming, it
stays `rendered` while its prose body renders and the nested
placeholder reads `streaming`; finished blocks above
stay rendered; `hydrating` for a placeholder awaiting its renderer;
`rendered`; `fallback`) — a routed fence carries its own
`data-render-state` at any nesting depth, following the same
ladder: while its fence is the display-side-repaired OPEN fence it
is `streaming`, not `hydrating` (the hydrator's selector skips it,
so no engine ever renders partial source), flipping to `hydrating`
when the fence closes; a closed nested fence is a completed render
mid-stream and hydrates. For a fence node with a registered language the
placeholder carries the **source as a `<pre>`**, built as real hast nodes through a
custom bridge handler — no raw-HTML strings in the tree, the
serializer escapes the text. Renderers hydrate placeholders after
insertion: find `[data-render-state="hydrating"]` → dynamic `import()`
the module → `render(source, el)`; throw ⇒ `fallback` + one-line
reason (reason line and any chrome built via `createElement` +
`textContent` — no raw-HTML strings in this path either); the source
was already visible. A sanitized graphic whose output is
**content-empty** lands in `fallback` with a "content removed by the
sanitizer" reason. The predicate is evaluated on the sanitized DOM
tree, not the serialized string — a walk with a chain-scoped visited
set over the id-reference graph `use` targets create — and
content-empty means no
**non-whitespace** text node survives (whitespace residue from a
formatted fence survives sanitize and does not count; probed on
dompurify 3.5.1: an indented nested-`foreignObject` fence comes back
as `"<svg>\n  <g>\n    \n  </g>\n</svg>"`) and no descendant can
paint. Counting follows actual SVG painting rules: painting geometry
counts (a text-free `<path>`-only icon is a whole render, not
emptiness), but geometry or text inside a NON-rendering container
(`defs`, `symbol`, `clipPath`, `mask`, `pattern`, `marker`) counts
only once a live element renders that container — and a dangling
`textPath href` renders nothing, its text not counting. A retained
URL counts only when self-contained (`data:`) — the `data:` branch
EXCLUDING `use`, whose external and `data:` hrefs no browser paints
(SVG 2 removed them) — or, for element types that paint from
fragments (only `use`, via `href`/`xlink:href`), resolvable to a
target that is itself not content-empty under this predicate (a
`<use>` into a `<g id>` husk whose children were stripped paints
nothing); a `use` whose resolution re-enters a target already on
the CURRENT `use` resolution chain counts as empty — SVG defines
`use` cycles as inoperative, so a cycle paints nothing and the
chain marking terminates the recursion. Chains are per-`use` (each
top-level `use` starts a fresh one) and the walk short-circuits on
the first paintable node, so two live `<use>` references to one
paintable `<symbol>` both paint — a target merely seen in a
sibling chain is not 'visited'. Dangling fragment references, fragment
URLs on elements that cannot paint from them (`image href="#…"`),
and `use href="data:…"` likewise count as empty; an `image`/`use`
reduced to no URL by the shared hook paints nothing and counts as
empty, recursively. Acknowledged settled edge: a graphic whose only
survivor is `<title>`/`<desc>` text is content-full by the text
clause and renders near-invisibly (tooltip only) — the spec's
"no text" criterion agrees; not a fallback. Also probed on dompurify
3.5.1: root-wrapped forbidden children always leave the root
(`<svg><foreignObject>…</foreignObject></svg>` → `<svg></svg>`,
nested → `<svg><g></g></svg>`), so byte-emptiness (the rootless case)
alone misses them — the trigger is content-emptiness, never
byte-emptiness alone; blank silence is banned. A message-level guard
wraps each block's render: a throw below block scope anywhere in the
shared pipeline (parser, router, bridge, serializer, sanitizer) lands
the whole message in its plain `textContent` view with the container
marked `data-render-state="degraded"` (a container-level value, not a
block state) — a shared-pipeline failure degrades like a renderer
failure, and the page never loses already-rendered blocks. Consequences: failed
import still shows source; renderer crash cannot blank the block; the
code view is the fallback, not a second renderer path.
Registry: `Map<lang, () => import(...)>` — Vite splits each renderer
into its own self-hosted chunk.

### D3 Engines per class
- `mermaid`: `initialize({ startOnLoad: false, securityLevel: "strict",
  htmlLabels: false })` → `render(id, src)` → SVG string → D4
  sanitizer profile → DOM. `htmlLabels: false` is load-bearing,
  verified in the pinned 12.4.1 bundle: the effective default is
  **true** (`config.htmlLabels ?? flowchart?.htmlLabels ?? true`; the
  old per-flowchart slot is deprecated in favor of the global one),
  and htmlLabels renders every label inside `<foreignObject>` — which
  `svgProfile` forbids — so leaving the default would strip all label
  text and render "successfully". Per-diagram directives
  (`%%{init}%%` / YAML frontmatter) then deep-merge **over** the
  site config at render time (pinned-bundle `updateCurrentConfig`;
  directive `sanitize()` only scrubs entities), so model text can
  flip `htmlLabels` back on for its own fence — the initialize pin is
  necessary but not sufficient. The load-bearing guard inspects the
  engine's output **before** sanitize: an SVG containing
  `<foreignObject` routes that block to `fallback` with an
  "HTML-label directive rejected" reason (mechanism-independent —
  holds whatever config surface directives reach). `securityLevel`
  is directive-overridable the same way and grants nothing: `on*`
  attributes are stripped, absolute URLs (svg `<a href>` included)
  are dropped, and foreign content is refused regardless. Tradeoff:
  SVG-text labels instead of HTML labels; fixtures pin label
  survival and the directive override (task 4.1).
- `chart`: `vegaLite.validate(spec)` first (errors ⇒ fallback with the
  validation messages); then `vegaLite.compile(spec).spec` into a
  `vega.View` (SVG renderer, no page container, and an explicit
  **rejecting loader**) → `View#toSVG()` (a documented string export)
  → `svgProfile` → DOM. The loader pin is load-bearing, verified in
  the pinned 6.4.0 build: View's default context runs `this._loader =
  loader()` and ResourceLoader falls back to the same, so a
  model-authored `data.url` would fetch a model-chosen URL **before
  any sanitizer sees the output** — rejection fails the load into
  `fallback`. Signal expressions are whitelist-compiled — probed on
  the pinned build: unknown functions throw `Unrecognized function:
  fetch` at parse (⇒ `fallback`), assignments fail to parse, and
  unknown identifiers never resolve to JS globals (`parseInt` →
  `undefined`) — so expressions add no execution or egress channel
  beyond the declarative DSL; no `exprGlobalScope` pin is needed
  (probed: no difference), and a signal-fetch fixture holds the claim
  under the fetch spy (task 4.2). The single-gate rule
  stays literal: chart output passes the sanitizer like every other
  class — PLAN.md names DOMPurify the only security gate.
  `vega-embed` is deliberately NOT used or installed: with actions and
  tooltips off it adds only weight (it drags vega-tooltip,
  vega-themes) plus a DOM-insertion path that bypasses the gate.
- `dot`: `@viz-js/viz` (maintained Emscripten Graphviz; viz.js is
  abandoned) → SVG → same profile. Packaging probed from the 3.31.0
  npm tarball: the Graphviz wasm ships embedded as a binary string
  literal inside the engine's own JS (the package contains no `.wasm`
  file; the runtime fetches nothing). Vite bundles it inside the lazy
  `dot` chunk and scan-dist's JS-text scan covers those bytes;
  `scrubWasmSourceMaps` processes `dist/assets/*.wasm`, so it is moot
  for this engine — by construction no `.wasm` asset exists.
- `svg`: parse-and-sanitize only (D4), never direct `innerHTML`.
All four lazy; none may touch `window` at import time beyond their own
init guard (keeps vitest able to import modules without a page).

### D4 Sanitizer profiles live in one module
`render/sanitize.ts` exports both profiles; one table, no prose drift:

| surface | setting | why |
|---|---|---|
| Markdown HTML, KaTeX HTML | `htmlProfile`: `USE_PROFILES: { html: true }` | DOMPurify's raw **default allows HTML, SVG and MathML** (its own readme) — the html profile is what excludes the foreign namespaces; "defaults keep MathML off" is false and must not be relied on |
| mermaid / vega / graphviz SVG, `svg` fences | `svgProfile`: `USE_PROFILES: { svg: true, svgFilters: true }` + `FORBID_TAGS: [script, foreignObject, animate, animateTransform, animateMotion, set, embed, object]` | SVG-only surface; FORBID prunes vectors the profile still admits — SMIL survives the bare profile (probed), and it can mutate `href` after sanitize |
| both profiles | shared hook: strip `on*` attributes and `javascript:` URIs; then close every **fetch-triggering** channel — no absolute or protocol-relative URL survives in `src`/`srcset`/`href`/`xlink:href`/`action`-family values **under either profile**, nor in any CSS (`<style>`, style-attribute, `url(...)`, `@import`); the single exception is `<a href>` under `htmlProfile` (anchor activation is a user gesture, not render-path egress — accepted posture; svg `<a href>` is a non-interactive graphic's URL and is dropped). Survivors otherwise: `data:`, `#fragment`, namespace constants (`xmlns` et al.) | load-bearing, not belt-and-braces: probed on pinned dompurify 3.5.1, profile-only sanitization leaves `@import url(http://…)`, style- and paint-attribute `url()`, `<image href>`, `<set>` targets, and svg `<a href>` intact. Markdown `<img src>` is fetch-triggering under either profile: absolute src dropped, alt text stands |
| KaTeX engine | option `output: "html"` (its default is `htmlAndMathml`) | MathML is dropped at the generator, so the html-profile gate never fights it; recorded tradeoff: the MathML branch's screen-reader semantics go away, visual HTML is unchanged — deliberate v1 posture under the single-gate model |

Every class passes `htmlProfile` or `svgProfile` — no exemptions,
including `chart` (D3 renders through `svgProfile` now). Adversarial
fixture file: `<script>`, `img onerror`, SVG `<script>` +
`href="javascript:"`, MathML mutation-XSS probe, and three wholly-
content-empty svg shapes — a rootless content-free fragment
(sanitizes byte-empty; probed), a foreignObject/animate-family/set-
only fence under an allowed root (sanitizes to `<svg></svg>`, or
whitespace-laden `<svg><g></g></svg>` when nested and indented;
probed), and a URL-emptied remnant (the hook strips the only
element's URL, or a `use` targets a stripped husk or a reference
cycle). Task 2.1 pins all three D2 content-emptiness
triggers; task 4.3 asserts the `fallback` landing at the hydrator's
stage, not a blank block (D2).

### D5 Streaming = same pipeline + repair pre-pass + block cache
Ephemeral onChange calls `renderInto(pane, text)` where `text` passes a
repair pre-pass: if the text ends inside an open fence, close it
display-side and mark that block
`data-render-state="streaming"` — when the open fence is nested,
the mark lands on the fence's own placeholder at that depth, not on
the enclosing block (D2), so the enclosing blockquote still renders
its finished prose above.
Refresh coalescing: tokens already arrive batched (~100 ms); the pane
additionally coalesces via `requestAnimationFrame`. Hydrated renderer
output is cached in a module-level `Map<"lang\u0000source", output>`
(NUL-delimited composite key — bare concatenation would alias
`a`+`bc` with `ab`+`c`), bounded at 64 entries with oldest-first
eviction — rendered SVGs are heavy and a long session must not grow
it (an evicted block may re-run its engine; the spec allows exactly
this exception) — and it survives element replacement. The hydrator
consults the cache **before** invoking a renderer, so a hit never
re-runs an engine (task 5.1's call-count check depends on this): `main.ts`'s `render()` rebuilds the whole
block list via `replaceChildren` every tick, so an element-keyed cache
dies each batch and a finished diagram would re-run its engine every
~100 ms. Terminology: *rebuild* = DOM re-insertion (`main.ts` rebuilds every
card each tick via `replaceChildren` — unavoidable today); *re-run* =
executing the pipeline (parse → sanitize) or an engine. Committed
cards rebuild each tick, but a second module-level memo — text key →
serialized sanitized HTML, same bounded-eviction discipline — lets a
rebuild of unchanged text re-insert cached HTML without re-running the
pipeline (KaTeX and the parser otherwise re-execute for every
committed card every ~100 ms tick). *Refresh* (= *repaint*) = one
re-run of the pane pipeline. The memo stores **pre-hydration** HTML;
the hydrator sweep runs on every re-insertion, committed cards
included, and engine-cache hits resolve synchronously — an unchanged
diagram never flashes its source `<pre>` between ticks. Only the
transient pane refreshes per batch; unchanged committed content
re-runs only on cache eviction. The committed path renders unrepaired
text (an unterminated fence that reaches COMMIT renders as-is: one
engine attempt on the truncated source, `fallback` if the engine
refuses — the streaming-skips-the-hydrator guarantee is transient-
pane only); repair never
round-trips anywhere (the store owns the bytes; the transient pane is
deleted at commit like today).

### D6 Test hooks are the contract, not conveniences
`data-render-class` + `data-render-state` are the change-7 shell's and
future e2e's stable selectors — the spec delta names both attributes
verbatim so renaming them is a breaking change later. PLAN.md's acceptance line
calls them "data-testid hooks" — this pair IS that hook; no separate
`data-testid` attribute is minted.

### D7 Testing strategy under jsdom limits
Registry, router, sanitizer, fallback, repair, and cache logic are
pure-ish and fully unit-tested with stub renderers (fake modules
registered alongside the real four; `jsdom` joins devDeps — vitest's
`environment: "jsdom"` needs the package installed). Engine happy-paths get smoke tests
where jsdom allows (KaTeX fully; vega-lite SVG renderer largely;
mermaid/viz best-effort — if an engine needs real layout, its smoke
test asserts fallback-free completion via the data-render-state
attribute and, where impossible, the engine ships with contract tests
against a stubbed module plus a README manual-check line, stated as a
known coverage edge in the PR, not hidden).

## Risks / Trade-offs

- **Chunk weights**: mermaid ≈ 2–3 MB raw (lazy, only when a fence
  appears); the two vega packages plus transitive utils similar. Accepted for an opt-in rich-output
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
