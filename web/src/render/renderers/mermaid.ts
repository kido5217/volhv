// `mermaid` fence renderer (design D3): initialize(strict, no startOnLoad,
// htmlLabels:false) → render → engine-output guard → svgProfile sanitize →
// DOM. Implemented in task 4.1.
import { RenderFallback } from "../types";

export async function render(source: string, el: HTMLElement): Promise<void> {
  void source;
  void el;
  throw new RenderFallback("mermaid renderer not yet implemented (task 4.1)");
}
