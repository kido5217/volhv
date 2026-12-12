// Transient-pane refresh scheduler (design D5): the live pane renders
// through the pipeline at MOST once per animation frame, latest text
// winning. Token batches that arrive synchronously inside one frame
// coalesce into a single pipeline pass; the committed-card DOM rebuild
// is a separate concern and stays per-change. The pane element handed in
// is whatever the current rebuild produced — a replaced element simply
// gets the next flush's text (the pending text is the truth, the element
// is a slot).

import { renderMessage } from "./render";

interface PendingPane {
  el: HTMLElement;
  text: string;
}

let pending: PendingPane | null = null;
let frameQueued = false;
let refreshCount = 0; // test seam: pipeline-backed pane refreshes

function flush(): void {
  frameQueued = false;
  const pane = pending;
  pending = null;
  if (pane === null) return;
  refreshCount++;
  renderMessage(pane.el, pane.text, { repair: true });
}

/** Queue `text` for `el`'s next refresh (coalesced, latest wins). */
export function schedulePane(el: HTMLElement, text: string): void {
  pending = { el, text };
  if (!frameQueued) {
    frameQueued = true;
    requestAnimationFrame(flush);
  }
}

/** Test seams (D7). */
export function paneRefreshCount(): number {
  return refreshCount;
}

export function resetPaneCounters(): void {
  refreshCount = 0;
  pending = null;
  frameQueued = false;
}
