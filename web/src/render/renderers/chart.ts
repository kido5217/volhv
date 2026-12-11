// `chart` fence renderer (design D3): vegaLite.validate → compile → vega
// View (SVG renderer, rejecting loader) → toSVG() → svgProfile sanitize →
// DOM. Implemented in task 4.2.
import { RenderFallback } from "../types";

export async function render(source: string, el: HTMLElement): Promise<void> {
  void source;
  void el;
  throw new RenderFallback("chart renderer not yet implemented (task 4.2)");
}
