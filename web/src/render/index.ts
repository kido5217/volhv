// Public seam of the render module (design D2/D5): `renderMessage(el, text,
// opts)` renders one message's model text into `el` through the shared
// pipeline — committed blocks and the transient pane both call it. The
// message-level guard (D2): a throw anywhere below block scope in the
// shared pipeline (parser, router, bridge, serializer, sanitizer) lands
// the whole message in its plain textContent view with the container
// marked data-render-state="degraded" — a container-level value, not a
// block state; other messages' cards are never touched.
//
// opts.repair: display-side fence repair for in-flight text (task 5.1 adds
// the pre-pass; the flag already routes the `streaming` stamp through the
// router). opts.memo: committed cards rebuild every tick with unchanged
// text — a bounded text→HTML memo skips the pipeline re-run (the hydrator
// sweep still runs, engine-cache hits resolve synchronously, D5). The
// memo stores PRE-HYDRATION HTML.

import { hydrateGraphics } from "./hydrate";
import { pipelineToHtml } from "./pipeline";
import { BoundedMap } from "./bounded";

export interface RenderMessageOptions {
  /** Display-side fence repair for in-flight text (never touches stored
   * bytes, never round-trips anywhere). */
  repair?: boolean;
  /** Memoize the sanitized pre-hydration HTML by text (committed path). */
  memo?: boolean;
}

// Same bounded-eviction discipline as the engine cache: unchanged cards
// re-insert cached HTML; evicted cards just re-run the pipeline.
const htmlMemo = new BoundedMap<string>(64);

export function renderMessage(el: HTMLElement, text: string, opts: RenderMessageOptions = {}): void {
  try {
    let html = opts.memo === true ? htmlMemo.get(text) : undefined;
    if (html === undefined) {
      html = pipelineToHtml(text, { streaming: opts.repair === true });
      if (opts.memo === true) htmlMemo.set(text, html);
    }
    el.removeAttribute("data-render-state"); // a stale degraded must not linger
    el.innerHTML = html;
  } catch {
    // D2 degrade: the plain text view is the honest floor.
    el.textContent = text;
    el.dataset.renderState = "degraded";
    return;
  }
  void hydrateGraphics(el);
}

export { registerRenderer, rendererImportCount, resetRendererImportCount, isRegisteredLang } from "./registry";
export { graphicCache } from "./hydrate";
// Test seams (D7): both caches are module-level singletons by design; tests
// clear them to isolate cases.
export { htmlMemo };
export { sanitizeHtml, sanitizeSvg } from "./sanitize";
export { isContentEmpty } from "./emptiness";
export type { RendererModule, RendererLoader } from "./types";
export { RenderFallback } from "./types";
