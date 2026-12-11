// The hydrator (design D2): after insertion, sweep
// [data-render-state="hydrating"] at ANY depth, consult the engine cache
// BEFORE loading a renderer (task 5.1's call-count discipline: a hit never
// re-runs an engine and never re-imports a module), call render(source, el)
// — which either swaps the placeholder's content or throws — and follow
// the state ladder: rendered on success, fallback + one-line reason on
// throw. `streaming` placeholders (repaired open fences) are skipped by the
// selector itself, so no engine ever renders partial source. Reason lines
// and chrome are createElement + textContent only — no raw-HTML strings in
// this path.
//
// The engine cache is module-level, keyed "lang\u0000source" (NUL keeps
// composite keys unaliased) and bounded at 64 with oldest-first eviction —
// hydrated SVGs are heavy; an evicted diagram may re-run its engine, the
// spec's named exception (D5). Module-level beats element-keyed because
// main.ts rebuilds cards via replaceChildren every tick: an element cache
// would die each batch and re-run every finished diagram ~100 ms.

import { BoundedMap } from "./bounded";
import { loadRenderer } from "./registry";
import { reasonOf } from "./types";

export const graphicCache = new BoundedMap<string>(64);

/** Sweep `root` for hydrating placeholders and fill them. Fire-and-forget
 * at the call site: each placeholder resolves independently, and one
 * throwing renderer cannot blank anything (the source <pre> is already
 * visible in the placeholder). */
export async function hydrateGraphics(root: HTMLElement): Promise<void> {
  const nodes = Array.from(root.querySelectorAll<HTMLElement>('[data-render-state="hydrating"]'));
  await Promise.all(nodes.map((node) => hydrateOne(node)));
}

async function hydrateOne(node: HTMLElement): Promise<void> {
  const lang = node.dataset.renderClass ?? node.dataset.lang ?? "";
  const source = node.querySelector("code")?.textContent ?? "";
  const key = `${lang}\u0000${source}`;
  const cached = graphicCache.get(key);
  if (cached !== undefined) {
    // Sync fast path (runs before any await): an unchanged diagram
    // re-inserted by a rebuild never flashes its source <pre>.
    fillFromCache(node, cached);
    return;
  }
  try {
    const mod = await loadRenderer(lang);
    await mod.render(source, node);
    // No isConnected gate: cards hydrate while detached during build and
    // are appended right after (main.ts), so a connection check here
    // would abort every legitimate render. A result landing on a node
    // that was since replaced is inert — the engine cache already keeps
    // the replacement from re-running.
    graphicCache.set(key, node.innerHTML);
    node.dataset.renderState = "rendered";
  } catch (e) {
    node.dataset.renderState = "fallback";
    const note = document.createElement("p");
    note.className = "render-note";
    note.textContent = reasonOf(e);
    node.append(note);
  }
}

function fillFromCache(node: HTMLElement, cachedHtml: string): void {
  node.innerHTML = cachedHtml; // sanitized bytes captured at first success
  node.dataset.renderState = "rendered";
}
