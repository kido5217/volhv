// lang → lazy renderer module (design D2/D3): one Map of dynamic-import
// thunks, so Vite splits each engine into its own self-hosted chunk and
// first paint never waits on one. The registry is mutable for tests (stub
// renderers register alongside the real four — design D7) and counts loader
// calls so tests can prove "a fence-free page loads zero renderer chunks".

import type { RendererLoader } from "./types";

export const RENDERED_LANGS = ["mermaid", "chart", "svg", "dot"] as const;
export type RenderedLang = (typeof RENDERED_LANGS)[number];

// Populated by pipeline.ts in task 3.1 (the dynamic `import()` thunks must
// be there for Vite to split them into per-renderer chunks).
const loaders = new Map<string, RendererLoader>();

// One loaded module per lang, plus an in-flight memo: concurrent first
// loads of the same lang (two mermaid fences in one message) share ONE
// loader call, so `rendererImportCount` counts real chunk fetches, not
// placeholder counts.
const loaded = new Map<string, RendererLoader | Pick<import("./types").RendererModule, "render">>();
const loading = new Map<string, Promise<Pick<import("./types").RendererModule, "render">>>();

let importCount = 0;

export function isRegisteredLang(lang: string | null | undefined): lang is string {
  return lang !== null && lang !== undefined && loaders.has(lang);
}

/** Test seam (D7): register/replace a lang's loader (pass null to remove).
 * Invalidates load memoization only — a seam test swapping a loader must
 * ALSO clear `graphicCache`, or negative/positive entries made by the old
 * loader keep serving (the routing suite's beforeEach does exactly this). */
export function registerRenderer(lang: string, loader: RendererLoader | null): void {
  if (loader === null) loaders.delete(lang);
  else loaders.set(lang, loader);
  loaded.delete(lang);
  loading.delete(lang);
}

export function rendererImportCount(): number {
  return importCount;
}

/** Test seam (D7): zero the chunk-fetch counter (registerRenderer per
 * test resets loaders but not the cumulative count). */
export function resetRendererImportCount(): void {
  importCount = 0;
}

/** Load the renderer module for `lang`, counting and memoizing loader calls.
 * Throws for unregistered langs (the hydrator only calls it for stamped
 * placeholders whose class IS registered). */
export async function loadRenderer(lang: string): Promise<Pick<import("./types").RendererModule, "render">> {
  const memo = loaded.get(lang);
  if (memo !== undefined && "render" in memo) return memo as Pick<import("./types").RendererModule, "render">;
  const loader = loaders.get(lang);
  if (loader === undefined) throw new Error(`no renderer registered for "${lang}"`);
  const inflight = loading.get(lang);
  if (inflight !== undefined) return inflight;
  importCount++;
  const p: Promise<Pick<import("./types").RendererModule, "render">> = loader().then(
    (mod) => {
      // Settle handlers belong to THIS load: if registerRenderer replaced
      // the loader mid-flight (test seam), the stale settlement must not
      // evict or shadow the newer in-flight/loaded entries.
      if (loading.get(lang) !== p) return mod;
      loading.delete(lang);
      loaded.set(lang, mod);
      return mod;
    },
    (e: unknown) => {
      if (loading.get(lang) === p) loading.delete(lang); // retryable next render
      throw e;
    },
  );
  loading.set(lang, p);
  return p;
}

/** pipeline.ts wires the four built-in langs (called once at module load). */
export function setBuiltinLoaders(entries: Record<RenderedLang, RendererLoader>): void {
  for (const lang of RENDERED_LANGS) loaders.set(lang, entries[lang]);
}
