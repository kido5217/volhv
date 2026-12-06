# rich-render Specification

## Purpose

Render model responses as typeset documents: GitHub-flavored
Markdown with highlighted code, fenced diagrams (Mermaid, Vega-Lite,
SVG, Graphviz) and KaTeX math, progressively during streaming —
passed through a single sanitization gate so model content never
executes code, never reaches the network beyond the application's
own origin, and never leaves a blank region, with every renderer
lazy-loaded and fully self-hosted.

## Requirements

### Requirement: Registered fence languages route to renderers
The client SHALL parse model text as GitHub-flavored Markdown and route
every fenced code block whose language is registered to that language's
renderer; `mermaid`, `chart` (Vega-Lite JSON), `svg`, and `dot`
(Graphviz) SHALL be registered. Renderer modules SHALL load only when
their fence type first appears.

#### Scenario: Diagram fence renders as graphic
- **WHEN** a response contains a `mermaid` fence with a valid diagram
- **THEN** the block displays the rendered diagram, not the source text

### Requirement: Code fences highlight or degrade honestly
Unregistered and unlabeled fences SHALL render as plain code when the
highlighter bundles no matching grammar, and an unbundled grammar SHALL
NOT fail the render. A fence naming a bundled grammar SHALL be
syntax-highlighted.

#### Scenario: Unknown language stays code
- **WHEN** a response contains a fence labeled `brainfuck`
- **THEN** the block displays its source as plain code (`brainfuck`
  names no bundled grammar) and no renderer module for any registered
  language is loaded by that block

#### Scenario: Unlabeled fence stays plain code
- **WHEN** a response contains a fence with no language label
- **THEN** the block renders as plain code with no language guessing

### Requirement: All rendered output passes the sanitization gate
Every artifact the pipeline produces — Markdown-generated HTML, Mermaid
or Graphviz SVG, Vega chart SVG, user-fenced SVG, KaTeX HTML — SHALL
pass DOMPurify before entering the DOM, with scripts, event-handler
attributes, and foreign content removed. Raw HTML inside model Markdown
SHALL NOT render as HTML. No model-authored script, eval, or
event-handler code SHALL execute in the client; engine evaluation stays
inside each renderer's declarative, whitelisted expression surface.

#### Scenario: Raw script HTML in markdown is inert
- **WHEN** model output contains raw `<script>` HTML or an
  `onerror=` attribute inside Markdown
- **THEN** the rendered block shows no executable trace and the page
  executes nothing

#### Scenario: Malicious svg fence is neutered
- **WHEN** an `svg` fence embeds a script element, an event handler, or
  an external `url()`/`href` reference
- **THEN** the displayed graphic omits them and the rest of the SVG
  renders

### Requirement: Text formatting arrives without extensions
Tables and task lists from GFM SHALL render as accessible HTML tables
with checkbox states, and `$…$` / `$$…$$` math SHALL render via KaTeX,
for both committed and in-flight text, with no fence or user action
required.

#### Scenario: Table and math render from plain markdown
- **WHEN** a response contains a GFM table and an inline math span
- **THEN** the table appears with header semantics and the math appears
  typeset, on first paint of that text

### Requirement: A failed render falls back to its source
When a registered renderer reports an error (invalid diagram, bad chart
spec, undecodable SVG), that single block SHALL swap to a code view of
its original fence source plus a one-line human-readable reason. Other
blocks in the same message SHALL render normally, and no render failure
SHALL break the page or leave a blank region.

#### Scenario: Broken chart shows code and reason
- **WHEN** a `chart` fence contains invalid Vega-Lite JSON
- **THEN** the block shows the raw spec text with a visible
  parse/validation reason, and a following table still renders

#### Scenario: One poison block cannot sink a message
- **WHEN** a message mixes a valid diagram, an invalid diagram, and
  prose
- **THEN** exactly one block shows the fallback and the rest renders

#### Scenario: Wholly stripped graphic shows its source
- **WHEN** sanitization leaves a rendered graphic content-empty — no
  text and nothing that can paint (e.g. an `svg` fence built entirely
  of forbidden elements, or of URL-bearing elements the sanitizer
  emptied)
- **THEN** the block falls back to its fence source with a sanitizer
  reason instead of an empty region

### Requirement: Pipeline failure degrades the message to plain text
If rendering a message throws below block scope — parser, router,
bridge, serializer, or sanitizer — the whole message SHALL degrade to
its plain text with its container marked `data-render-state="degraded"`;
a shared-pipeline fault SHALL NOT blank or erase the page's
message-card list.

#### Scenario: Pipeline failure degrades to text
- **WHEN** rendering a message throws below block scope (a parser,
  router, or sanitizer fault)
- **THEN** the message shows as plain text, its container reads state
  `degraded`, and other messages' cards render normally

### Requirement: Model content never triggers network egress
Rendering model-authored content SHALL NOT issue network requests
beyond the application's own origin: chart data URLs, markdown image
sources, svg `url()`/`href`/`xlink:href` references (including inside
CSS and paint attributes), and theme or map lookups all get no
off-origin fetch from the render path.

#### Scenario: Chart with remote data URL fetches nothing
- **WHEN** a `chart` fence embeds a `data.url` pointing at an external
  host
- **THEN** the block falls back to its source with a load-rejection
  reason and the network layer shows zero requests to that host

#### Scenario: Markdown image with absolute URL fetches nothing
- **WHEN** model text contains `![x](http://evil.example/pixel.png)`
- **THEN** the network layer shows zero requests and the image renders
  its alt text instead of a fetched bitmap

### Requirement: In-flight text renders progressively with fence repair
Streaming text SHALL render through the same pipeline as committed text.
While a fence is unterminated it SHALL display as streaming code; on
fence close it SHALL switch to its routed rendering. Repair exists only
in the display path; committed payload bytes SHALL never be altered by
it. Render refreshes SHALL be coalesced so token batches do not thrash
the DOM, and an unchanged rendered block SHALL NOT re-run its renderer,
except when its cached output has been evicted.

#### Scenario: Partial fence streams as code
- **WHEN** an ephemeral turn's text ends inside an open `mermaid` fence
- **THEN** that block shows the partial source as code and the finished
  blocks above it render normally

#### Scenario: Commit changes nothing about display bytes
- **WHEN** a streamed turn commits
- **THEN** the committed block's stored bytes equal what the model sent,
  and the transient pane's repaired display text is gone with it

### Requirement: Every render asset is self-hosted and lazy
All engine code, workers, WASM, styles, and fonts the renderers need
SHALL be served from the application's own origin through the build;
the built output SHALL reference no external asset host. First paint
SHALL NOT wait on chart, diagram, or graphviz engines.

#### Scenario: First paint skips the engines
- **WHEN** a fresh page loads and no response contains a registered
  fence
- **THEN** paint completes without fetching any renderer chunk

### Requirement: The self-host rule is enforced at build and release
The fail-closed dist byte-scan SHALL flag, in built JS/CSS/HTML
bytes, every fetchable `http(s)://` or protocol-relative (`//host/`)
URL plus its host-name tripwire patterns, except a documented
allowlist of inert strings (XML namespace constants, named
attribution lines); each release's PR SHALL record a manual
offline-LAN verification whose browser Network tab shows zero
requests leaving the origin.

#### Scenario: Offline LAN renders everything
- **WHEN** the server and clients run on an isolated LAN and a response
  mixes every registered renderer
- **THEN** all graphics render and the dist byte-scan finds zero CDN
  references

### Requirement: Rendered classes are test-addressable
Every top-level block of a rendered message — plain prose and code
blocks included — SHALL carry the attributes `data-render-class` (one
of `markdown`, `mermaid`, `chart`, `svg`, `dot`, `code`) and
`data-render-state` (one of `rendered`, `hydrating`, `streaming`,
`fallback`). `degraded` is the message-container value defined by the
pipeline-degrade requirement, not a block state.

#### Scenario: Fallback state is machine-visible
- **WHEN** a chart fence fails to render
- **THEN** the block carries the `chart` class identifier with state
  `fallback`, discoverable without scraping text
