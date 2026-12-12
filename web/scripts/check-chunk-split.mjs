// Build gate (task 3.1): the vite build listing must show a per-renderer
// chunk for each engine — mermaid, chart, svg, dot — and NONE of the four
// may reach the entry through a static import. The engines are lazy by
// contract (design D3: "first paint never waits on one"); a refactor that
// accidentally adds a top-level import of a renderer module would bundle
// megabytes into main and must fail this check.
//
// Method: resolve the entry modules from dist/index.html, walk the STATIC
// import graph (ESM `import … from "…"` / bare `import "…"` — dynamic
// imports always carry `import(` with a paren and are excluded), then
// assert (a) a named chunk exists per renderer and (b) none of those chunk
// files is in the static closure.
import { readFileSync, readdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const distDir = join(dirname(fileURLToPath(import.meta.url)), "..", "dist");
const assetsDir = join(distDir, "assets");

const html = readFileSync(join(distDir, "index.html"), "utf8");
const entries = [...html.matchAll(/<script[^>]*src="(\/assets\/[^"]+\.js)"/g)].map((m) => m[1]);
if (entries.length === 0) fail("no module <script> entry found in dist/index.html");

const STATIC = /(?:^|[\s;}])(?:import\s*(?:[\w${},*\s]+from\s*)?|export\s*(?:\*|\{[^}]*\}\s*)from\s*)"(\.\/[^"]+\.js)"/g;

function staticImports(file) {
  const src = readFileSync(join(assetsDir, file), "utf8");
  const found = [];
  for (const m of src.matchAll(STATIC)) found.push(m[1].replace(/^\.\//, ""));
  return found;
}

// Static closure of the entry graph. Paths normalized to bare filenames
// inside dist/assets.
const closure = new Set();
const queue = entries.map((e) => e.replace(/^\/assets\//, ""));
for (let i = 0; i < queue.length; i++) {
  const f = queue[i];
  if (closure.has(f)) continue;
  closure.add(f);
  if (!readdirSync(assetsDir).includes(f)) continue; // externalized/absent
  queue.push(...staticImports(f));
}

const chunkFiles = readdirSync(assetsDir).filter((f) => f.endsWith(".js"));
const RENDERERS = ["mermaid", "chart", "svg", "dot"];
// Engine fingerprint strings: a chunk carrying one of these IS (part of)
// an engine. The named-chunk check alone is weak — a regression that
// statically bundles, say, viz-js renames the chunk away from `dot-*.js`
// and would trivially pass a name-only gate; the closure must not contain
// any engine bytes.
const ENGINE_MARKERS = [
  ["mermaid", "mermaid.core"],
  ["chart", "vega-view"],
  ["dot", "viz-js"],
];
const problems = [];
for (const lang of RENDERERS) {
  const named = chunkFiles.filter((f) => new RegExp(`^${lang}-[\\w-]{6,}\\.js$`).test(f));
  if (named.length === 0) {
    problems.push(`no per-renderer chunk named "${lang}-*.js" in dist/assets`);
    continue;
  }
  for (const f of named) {
    if (closure.has(f)) problems.push(`renderer chunk ${f} is reachable by STATIC import from the entry`);
  }
  console.log(`chunk-split: ${lang} -> ${named.join(", ")} (lazy ✓)`);
}
for (const [engine, marker] of ENGINE_MARKERS) {
  const carriers = chunkFiles.filter((f) => readFileSync(join(assetsDir, f), "utf8").includes(marker));
  for (const f of carriers) {
    if (closure.has(f)) problems.push(`chunk ${f} carries ${engine} bytes ("${marker}") and sits in the entry's STATIC import closure`);
  }
}
if (problems.length > 0) fail(problems.join("; "));
console.log(`chunk-split: entry static closure = ${closure.size} chunks, engines all outside it`);

function fail(msg) {
  console.error(`chunk-split FAIL: ${msg}`);
  process.exit(1);
}
