// The renderer contract (design Context): the seam is (source, element) →
// rendered — DOM-agnostic where it counts, framework-free, no globals. Each
// renderer module is the default export shape of a lazily `import()`ed chunk;
// the hydrator (hydrate.ts) owns placeholder state, the engine cache, and the
// fallback transition. A renderer either swaps the placeholder's content for
// its sanitized graphic (single gate: sanitize inside, before touching el) or
// throws — RenderFallback for the honest one-line-reason code view, any other
// throw is caught the same way.

/** Thrown by a renderer (or the emptiness gate) to route its block to the
 * `fallback` state. `.message` is the one-line human-readable reason shown
 * beside the source; keep it single-line. */
export class RenderFallback extends Error {}

/** The contract every lazily-loaded renderer module fulfils: render `source`
 * into `el` (the placeholder div, still showing its source `<pre>`), or throw.
 * On success el shows the sanitized output; on throw the hydrator restores
 * the source view and marks `data-render-state="fallback"`. */
export interface RendererModule {
  render(source: string, el: HTMLElement): Promise<void>;
}

/** A renderer loader: the `() => import(...)` thunk the registry holds.
 * Resolves to the renderer's module namespace (which structurally fulfils
 * RendererModule). */
export type RendererLoader = () => Promise<Pick<RendererModule, "render">>;

/** Collapse a caught error to a one-line reason string for the fallback row. */
export function reasonOf(e: unknown): string {
  const msg = e instanceof Error ? e.message : String(e);
  const first = msg.split("\n")[0]!.trim();
  return first === "" ? "render failed" : first.slice(0, 240);
}
