// `mermaid` fence renderer (design D3): one-time initialize with the site
// pins, per-fence render, engine-output guard, then the shared gate.
//
// The config pins (securityLevel strict, htmlLabels false) are necessary
// but NOT sufficient: mermaid deep-merges per-diagram %%{init}%%/front-
// matter directives OVER the site config and its directive sanitize()
// scrubs entities only — model text can flip htmlLabels back on for its
// own fence (verified on the pinned 12.4.1 bundle). The load-bearing
// guard is therefore mechanism-independent: inspect the ENGINE OUTPUT
// for `<foreignObject` before sanitize and fall back when found — html
// labels always materialize as foreignObject, whichever route set them.
// (Memory #574; the svgProfile also strips any foreignObject that ever
// reaches it, so this is belt over suspenders, but the *fallback* is
// what the spec's scenario demands — not a silent label-less render.)
import mermaid from "mermaid";
import { withNetworkDenial } from "../netdeny";
import { insertGraphic } from "../graphic";
import { RenderFallback } from "../types";

let initialized = false;
let seq = 0;

function ensureInitialized(): void {
  if (initialized) return;
  mermaid.initialize({
    startOnLoad: false,
    securityLevel: "strict",
    htmlLabels: false,
  });
  initialized = true;
}

/** First line of an engine error, capped — the visible fallback reason. */
function engineReason(e: unknown): string {
  const msg = e instanceof Error ? e.message : String(e);
  const line = msg.split("\n")[0] ?? msg;
  return line.length > 160 ? `${line.slice(0, 157)}…` : line;
}

// Serialized: withNetworkDenial patches window globals for the duration of
// the engine call, so two renders must never overlap (mermaid rendering is
// CPU-bound anyway; the pane batches concurrent fences to one rAF).
let renderChain: Promise<void> = Promise.resolve();

export function render(source: string, el: HTMLElement): Promise<void> {
  const attempt = renderChain.then(() => renderLocked(source, el));
  // Keep the chain alive regardless of this attempt's outcome.
  renderChain = attempt.catch(() => undefined);
  return attempt;
}

async function renderLocked(source: string, el: HTMLElement): Promise<void> {
  ensureInitialized();
  // mermaid ids must be DOM-safe and unique per call (render transiently
  // mounts a container under the given id).
  const id = `volhv-mmd-${(++seq).toString(36)}-${Date.now().toString(36)}`;
  let svg: string;
  try {
    // Network channels are shut for the whole engine call: a flowchart
    // node's `@{ img: … }` runs `new Image().src` inside mermaid.render
    // itself (pinned 12.4.1 imageSquare), so output-side gates would run
    // strictly AFTER any egress. A denied reference rejects the render and
    // lands the visible fallback.
    ({ svg } = await withNetworkDenial(() => mermaid.render(id, source)));
  } catch (e) {
    // mermaid may leave its error-diagram container behind on rejection.
    for (const stale of [id, `d${id}`]) {
      document.getElementById(stale)?.remove();
    }
    throw new RenderFallback(`mermaid: ${engineReason(e)}`);
  }
  if (svg.includes("<foreignObject")) {
    throw new RenderFallback("HTML-label directive rejected");
  }
  insertGraphic(el, svg);
}
