// `svg` fence renderer (design D3): model-authored SVG text goes through
// parse + svgProfile — the shared gate — and nothing else. No engine, no
// second sanitizer; insertGraphic's emptiness check is what turns a
// wholly-stripped or wholly-emptied fence into a named fallback instead
// of a blank region (D2).
import { insertGraphic } from "../graphic";

export async function render(source: string, el: HTMLElement): Promise<void> {
  insertGraphic(el, source);
}
