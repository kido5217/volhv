// Shared post-render graphic insertion for all four renderers: sanitize with
// the svg profile (the single gate stays literal), evaluate the content-
// emptiness predicate on the SANITIZED DOM tree (design D2), and only then
// swap the placeholder's content. A wholly content-empty result throws
// RenderFallback with the sanitizer reason — never a blank region.

import { EmptinessBudgetError, isContentEmpty } from "./emptiness";
import { sanitizeSvg } from "./sanitize";
import { RenderFallback } from "./types";

/** Sanitize `rawSvg` and insert it into `el`, or throw why not. */
export function insertGraphic(el: HTMLElement, rawSvg: string): void {
  const clean = sanitizeSvg(rawSvg);
  const probe = document.createElement("div");
  probe.innerHTML = clean;
  const graphic = probe.firstElementChild;
  let empty: boolean;
  try {
    empty = graphic === null || isContentEmpty(graphic);
  } catch (e) {
    if (e instanceof EmptinessBudgetError) {
      throw new RenderFallback("graphic too complex to evaluate — shown as source");
    }
    throw e;
  }
  if (empty) {
    throw new RenderFallback("graphic content removed by the sanitizer");
  }
  el.replaceChildren(probe);
}
