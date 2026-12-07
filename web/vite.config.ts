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
      // decodeURIComponent: .pathname is percent-encoded; a checkout under
      // a path with spaces or non-ASCII would otherwise ENOENT here.
      const assets = decodeURIComponent(new URL(distDir + "/assets/", import.meta.url).pathname);
      for (const f of readdirSync(assets)) {
        if (!f.endsWith(".wasm")) continue;
        const path = `${assets}/${f}`;
        const buf = readFileSync(path);
        // Dash out every embedded http(s) URL in place (length-preserving):
        // the wasm custom section carries a sourceMappingURL pointing at
        // unpkg. The scan is generic so any embedded URL is scrubbed, and
        // the CI CDN scan stays fail-closed on any https?:// bytes.
        let scrubbed = 0;
        for (let i = 0; i + 6 < buf.length; i++) {
          const isHttp =
            buf[i] === 0x68 /* h */ &&
            buf[i + 1] === 0x74 /* t */ &&
            buf[i + 2] === 0x74 /* t */ &&
            buf[i + 3] === 0x70 /* p */ &&
            ((buf[i + 4] === 0x73 /* s */ &&
              buf[i + 5] === 0x3a /* : */ &&
              buf[i + 6] === 0x2f /* / */) ||
              (buf[i + 4] === 0x3a /* : */ && buf[i + 5] === 0x2f /* / */));
          if (!isHttp) continue;
          let end = i;
          while (end < buf.length && buf[end] >= 0x21 && buf[end] <= 0x7e) end++;
          buf.fill(0x2d, i, end);
          scrubbed++;
          i = end - 1; // loop i++ lands past the run
        }
        if (scrubbed > 0) writeFileSync(path, buf);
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
      // Sessions inspector context preview (design D6) — dev proxy only;
      // production is same-origin (the server serves dist/).
      "/debug": "http://127.0.0.1:8765",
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
