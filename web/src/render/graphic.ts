// Shared post-render graphic insertion for all four renderers: sanitize with
// the svg profile (the single gate stays literal), evaluate the content-
// emptiness predicate on the SANITIZED DOM tree (design D2), and only then
// swap the placeholder's content. A wholly content-empty result throws
// RenderFallback with the sanitizer reason — never a blank region.

import { isContentEmpty } from "./emptiness";
import { sanitizeSvg } from "./sanitize";
import { RenderFallback } from "./types";

/** Sanitize `rawSvg` and insert it into `el`, or throw why not. */
export function insertGraphic(el: HTMLElement, rawSvg: string): void {
  const clean = sanitizeSvg(rawSvg);
  const probe = document.createElement("div");
  probe.innerHTML = clean;
  const graphic = probe.firstElementChild;
  if (graphic === null || isContentEmpty(graphic)) {
    throw new RenderFallback("graphic content removed by the sanitizer");
  }
  el.replaceChildren(probe);
}
