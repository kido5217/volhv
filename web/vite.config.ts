import { readFileSync, readdirSync, writeFileSync } from "node:fs";
import { defineConfig, type Plugin } from "vitest/config";

// The pair version (design D5): the SAME string the Rust server stamps in
// the handshake. It comes from package.json — one source of truth — and is
// baked into the bundle as a literal (the client refuses to sync without
// it; the 8.1 CI guard keeps it equal to the Cargo.lock `loro`).
const pkg = JSON.parse(readFileSync(new URL("./package.json", import.meta.url), "utf8"));
const LORO_VERSION: string = pkg.dependencies["loro-crdt"];

// The loro-crdt wasm binary ends with a sourceMappingURL custom section
// pointing at unpkg.com. The server's asset scan (task 7.4) must find zero
// third-party CDN URLs in served bytes — neutralize the pointer in place;
// the section stays parseable (URL text is opaque, no fetch follows it).
function scrubWasmSourceMaps(distDir: string): Plugin {
  return {
    name: "volhv-scrub-wasm-sourcemaps",
    apply: "build",
    closeBundle() {
      const assets = new URL(distDir + "/assets/", import.meta.url).pathname;
      for (const f of readdirSync(assets)) {
        if (!f.endsWith(".wasm")) continue;
        const path = `${assets}/${f}`;
        const buf = readFileSync(path);
        const needle = Buffer.from("unpkg.com");
        const at = buf.indexOf(needle);
        if (at >= 0) {
          buf.fill(0x2d, at, at + needle.length); // dashes: same length
          writeFileSync(path, buf);
        }
      }
    },
  };
}

export default defineConfig({
  define: {
    __LORO_VERSION__: JSON.stringify(LORO_VERSION),
  },
  server: {
    // `pnpm dev` proxies every server route so the page is same-origin in
    // development exactly as in production (the server serves dist/).
    proxy: {
      "/ws": { target: "ws://127.0.0.1:8765", ws: true },
      "/turn": "http://127.0.0.1:8765",
      "/blocks": "http://127.0.0.1:8765",
    },
  },
  build: {
    outDir: "dist",
  },
  plugins: [scrubWasmSourceMaps("dist")],
  test: {
    include: ["test/**/*.test.ts"],
  },
});
