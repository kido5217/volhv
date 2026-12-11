// `dot` fence renderer (design D3): @viz-js/viz (wasm embedded in the
// engine's own JS — no separate asset) → SVG → svgProfile sanitize → DOM.
// Implemented in task 4.4.
import { RenderFallback } from "../types";

export async function render(source: string, el: HTMLElement): Promise<void> {
  void source;
  void el;
  throw new RenderFallback("dot renderer not yet implemented (task 4.4)");
}
