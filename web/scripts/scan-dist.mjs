// Post-build byte scan (walking-skeleton spec: "No external asset host is
// referenced"). Mirrors the CI scan step and fails closed the same way:
// an empty scan set is a failure, not a pass. Run after `vite build` so a
// CDN URL never waits for a CI round-trip to surface.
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

let failed = false;
for (const f of textFiles) {
  const hits = readFileSync(f, "utf8").match(/unpkg|jsdelivr|cdn\./g);
  if (hits) {
    console.error(`scan-dist: ${f}: CDN reference: ${[...new Set(hits)].join(", ")}`);
    failed = true;
  }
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
console.log(`scan-dist: ${textFiles.length} text + ${wasmFiles.length} wasm assets, zero external hosts`);
