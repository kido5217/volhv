// `svg` fence renderer (design D3): parse + svgProfile only, never direct
// innerHTML. Implemented in task 4.3.
import { RenderFallback } from "../types";

export async function render(source: string, el: HTMLElement): Promise<void> {
  void source;
  void el;
  throw new RenderFallback("svg renderer not yet implemented (task 4.3)");
}
