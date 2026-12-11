// Post-build byte scan (walking-skeleton spec: "No external asset host is
// referenced") + task 4.5's generic URL detector. Mirrors the CI scan step
// and fails closed the same way: an empty scan set is a failure, not a
// pass, and any fetchable-looking URL that is not on the pinned allowlist
// fails the build. Run after `vite build` so a CDN URL never waits for a
// CI round-trip to surface.
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";

// decodeURIComponent: .pathname is percent-encoded; a checkout under a
// path with spaces or non-ASCII would otherwise ENOENT here.
const dist = decodeURIComponent(new URL("../dist", import.meta.url).pathname);
const ALLOW_IN_WASM = /docs\.rs|rust-lang\.org/; // benign Rust panic strings

function walk(dir) {
  return readdirSync(dir).flatMap((name) => {
    const p = join(dir, name);
    return statSync(p).isDirectory() ? walk(p) : [p];
  });
}

const files = walk(dist);
const textFiles = files.filter((f) => /\.(js|css|html)$/.test(f));
const wasmFiles = files.filter((f) => f.endsWith(".wasm"));
if (textFiles.length === 0 || wasmFiles.length === 0) {
  console.error("scan-dist: empty scan set — build output missing?");
  process.exit(1);
}

// Task 4.4 coverage pin: every engine's lazy chunk must be inside the
// JS-text scan set. A chunk missing from dist is a build failure to
// prove, not a pass — e.g. the wasm-embedded viz-js bundle (1.3MB of
// engine JS is exactly what a byte scan exists to look at).
for (const engine of ["mermaid", "chart", "svg", "dot"]) {
  if (!textFiles.some((f) => new RegExp(`/${engine}-[^/]+\\.js$`).test(f))) {
    console.error(`scan-dist: engine chunk "${engine}" absent from scan set`);
    process.exit(1);
  }
}

let failed = false;

// 1. Host-name tripwire (walking-skeleton, kept per task 4.5).
for (const f of textFiles) {
  const hits = readFileSync(f, "utf8").match(/unpkg|jsdelivr|cdn\./g);
  if (hits) {
    console.error(`scan-dist: ${f}: CDN reference: ${[...new Set(hits)].join(", ")}`);
    failed = true;
  }
}

// 2. Generic fetchable-URL detector (task 4.5): every absolute
//    http(s):// URL, and every protocol-relative //host/ path seen at a
//    string/call boundary (quote, backtick — a template literal is
//    fetchable too — paren, `=`, or whitespace — the shapes
//    a URL argument actually starts with; a bare `//x.y/` in minified JS
//    is usually a division followed by a comment, which no loader can
//    ever fetch). Each accepted string is pinned exactly, with its
//    reason; anything unlisted fails the build.
const ABS_URL = /https?:\/\/[^\s"'`)<>\\]{4,120}/g;
const REL_URL = /["'`(\s=]\/\/[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)+\/[^\s"'`)<>\\]{0,80}/g;

const ALLOWED = new Map(
  Object.entries({
    // XML/Namespace constants: identifiers that merely use URL syntax;
    // nothing in the pipeline resolves them over the network.
    "http:///org/eclipse/emf/ecore/util/ExtendedMetaData": "XML namespace constant",
    "http://www.eclipse.org/elk/ElkGraph": "XML namespace constant",
    "http://www.eclipse.org/emf/2002/Ecore": "XML namespace constant",
    "http://www.eclipse.org/emf/2003/XMLType": "XML namespace constant",
    "http://www.w3.org/1998/Math/MathML": "XML namespace constant",
    "http://www.w3.org/1999/xhtml": "XML namespace constant",
    "http://www.w3.org/1999/xlink": "XML namespace constant",
    "http://www.w3.org/2000/svg": "XML namespace constant",
    "http://www.w3.org/2000/xmlns/": "XML namespace constant",
    "http://www.w3.org/2001/XMLSchema#boolean": "XML namespace constant",
    "http://www.w3.org/2001/XMLSchema#byte": "XML namespace constant",
    "http://www.w3.org/2001/XMLSchema#decimal": "XML namespace constant",
    "http://www.w3.org/2001/XMLSchema#double": "XML namespace constant",
    "http://www.w3.org/2001/XMLSchema#float": "XML namespace constant",
    "http://www.w3.org/2001/XMLSchema#hexBinary": "XML namespace constant",
    "http://www.w3.org/2001/XMLSchema#int": "XML namespace constant",
    "http://www.w3.org/2001/XMLSchema#integer": "XML namespace constant",
    "http://www.w3.org/2001/XMLSchema#long": "XML namespace constant",
    "http://www.w3.org/2001/XMLSchema#short": "XML namespace constant",
    "http://www.w3.org/2001/XMLSchema#string": "XML namespace constant",
    "http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd": "XML namespace constant",
    "http://www.w3.org/XML/1998/namespace": "XML namespace constant",
    // Parser-library error-message doc links (chevrotain/langium inside
    // the mermaid chunk): shown in console diagnostics only, never fetched.
    "https://chevrotain.io/docs/FAQ.html#NUMERICAL_SUFFIXES": "engine error-message doc link",
    "https://chevrotain.io/docs/changes/BREAKING_CHANGES.html#_4-0-0": "engine error-message doc link",
    "https://chevrotain.io/docs/changes/BREAKING_CHANGES.html#_6-0-0": "engine error-message doc link",
    "https://chevrotain.io/docs/guide/internals.html#grammar-recording": "engine error-message doc link",
    "https://chevrotain.io/docs/guide/resolving_grammar_errors.html#AMBIGUOUS_ALTERNATIVES": "engine error-message doc link",
    "https://chevrotain.io/docs/guide/resolving_grammar_errors.html#COMMON_PREFIX": "engine error-message doc link",
    "https://chevrotain.io/docs/guide/resolving_grammar_errors.html#IGNORING_AMBIGUITIES": "engine error-message doc link",
    "https://chevrotain.io/docs/guide/resolving_lexer_errors.html#ANCHORS": "engine error-message doc link",
    "https://chevrotain.io/docs/guide/resolving_lexer_errors.html#COMPLEMENT": "engine error-message doc link",
    "https://chevrotain.io/docs/guide/resolving_lexer_errors.html#CUSTOM_LINE_BREAK": "engine error-message doc link",
    "https://chevrotain.io/docs/guide/resolving_lexer_errors.html#CUSTOM_OPTIMIZE": "engine error-message doc link",
    "https://chevrotain.io/docs/guide/resolving_lexer_errors.html#IDENTIFY_TERMINATOR": "engine error-message doc link",
    "https://chevrotain.io/docs/guide/resolving_lexer_errors.html#LINE_BREAKS": "engine error-message doc link",
    "https://chevrotain.io/docs/guide/resolving_lexer_errors.html#MISSING_LINE_TERM_CHARS": "engine error-message doc link",
    "https://chevrotain.io/docs/guide/resolving_lexer_errors.html#REGEXP_PARSING": "engine error-message doc link",
    "https://chevrotain.io/docs/guide/resolving_lexer_errors.html#UNICODE_OPTIMIZE": "engine error-message doc link",
    "https://chevrotain.io/docs/guide/resolving_lexer_errors.html#UNREACHABLE": "engine error-message doc link",
    "https://langium.org/docs/reference/configuration-services/#resolving-cyclic-dependencies": "engine error-message doc link",
    // Attribution / comment / release-note strings in vendor bundles.
    "https://en.wikipedia.org/wiki/LL_parser#Left_factoring.": "vendor comment link",
    "https://github.com/chevrotain/chevrotain/issues": "vendor attribution line",
    "https://github.com/chevrotain/chevrotain/issues/564#issuecomment-349062346": "vendor comment link",
    "https://github.com/highlightjs/highlight.js/issues/2277": "vendor comment link",
    "https://github.com/highlightjs/highlight.js/wiki/security": "vendor comment link",
    "https://github.com/markedjs/marked.": "vendor attribution line",
    "https://github.com/mermaid-js/mermaid/issues": "vendor attribution line",
    "https://github.com/mermaid-js/mermaid/issues.": "vendor attribution line",
    "https://github.com/mermaid-js/mermaid/releases/tag/v11.0.0": "vendor release-note string",
    "https://github.com/vega/vega-lite/issues/2415": "vendor comment link",
    "https://rolldown.rs/in-depth/bundling-cjs#require-external-modules": "bundler comment link",
    // vega schema id: a constant in compiled specs, never fetched (the
    // chart renderer's rejecting Loader proves the fetch channel closed).
    "https://vega.github.io/schema/vega/v6.json": "schema id constant",
  }),
);

function scanText(file, source) {
  const found = [
    ...source.matchAll(ABS_URL),
    ...source.matchAll(REL_URL),
  ].map((m) => m[0].replace(/^["'`(\s=]/, ""));
  for (const url of found) {
    if (ALLOWED.has(url)) continue;
    console.error(
      `scan-dist: ${file}: fetchable URL not on the allowlist: ${url.slice(0, 100)}`,
    );
    failed = true;
  }
}

for (const f of textFiles) {
  scanText(f, readFileSync(f, "utf8"));
}

for (const f of wasmFiles) {
  const runs = readFileSync(f)
    .toString("latin1")
    .match(/https?:\/\/[^\s"']+/g)
    ?.filter((u) => !ALLOW_IN_WASM.test(u));
  if (runs && runs.length > 0) {
    console.error(`scan-dist: ${f}: fetchable URL in wasm: ${runs[0].slice(0, 80)}`);
    failed = true;
  }
}
if (failed) process.exit(1);
console.log(
  `scan-dist: ${textFiles.length} text + ${wasmFiles.length} wasm assets, ` +
    `${ALLOWED.size} allowlisted inert strings, zero unlisted URLs`,
);
