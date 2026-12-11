// `dot` fence renderer (design D3): @viz-js/viz 3.31 — Graphviz/WASM
// embedded in the engine's own JS (probed; no separate .wasm asset, so
// the engine fetches nothing at runtime — pinned by test).
// `renderString` throws on failed renders including invalid DOT syntax
// (read the pinned API — `render` deliberately does NOT, so we do not
// use it), which becomes a named fallback.
import { instance, type Viz } from "@viz-js/viz";
import { insertGraphic } from "../graphic";
import { RenderFallback } from "../types";

let vizPromise: Promise<Viz> | undefined;

function firstLine(e: unknown): string {
  const msg = e instanceof Error ? e.message : String(e);
  return msg.length > 200 ? `${msg.slice(0, 197)}…` : msg;
}

export async function render(source: string, el: HTMLElement): Promise<void> {
  vizPromise ??= instance();
  const viz = await vizPromise;
  let svg: string;
  try {
    svg = viz.renderString(source, { format: "svg" });
  } catch (e) {
    throw new RenderFallback(`dot: ${firstLine(e)}`);
  }
  insertGraphic(el, svg);
}
