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
import { newScopeToken, retokenScopedHtml } from "./graphic";
import { loadRenderer } from "./registry";
import { reasonOf } from "./types";

export const graphicCache = new BoundedMap<string>(64);

// Negative marker stored for FAILED engine attempts (deterministic given
// lang+source). Without it a committed broken fence re-ran its engine and
// strobed its note on every ~100 ms rebuild — D5 names this exact harm,
// and the spec forbids an unchanged block re-running its renderer.
// Chunk-load failures are deliberately not cached (transient network):
// the pending entry settles, the error reaches each waiter's fallback,
// and nothing is recorded — the next render tries the import again.
const NEGATIVE = "\u0000fb\u0000";

// In-flight render attempts by key. Two identical open fences in one
// message (and card rebuilds racing the first attempt) share ONE engine
// run: the first call registers, later calls await the same attempt and
// apply its VERDICT (the leader's own node was filled inside the
// attempt). Unrelated fences run independently — except that all MERMAID
// renders self-serialize in their module (the network-denial guard
// patches globals for an engine call), which composes with this map
// without deadlocking: a shared pending entry is awaited, never
// re-entered.
type Verdict =
  | { readonly kind: "ok"; readonly html: string }
  | { readonly kind: "fail"; readonly reason: string }
  | { readonly kind: "transient"; readonly reason: string };
const pendingRenders = new Map<string, Promise<Verdict>>();

/** Sweep `root` for hydrating placeholders and fill them. Fire-and-forget
 * at the call site: each placeholder resolves independently, and one
 * throwing renderer cannot blank anything (the source <pre> is already
 * visible in the placeholder). */
export async function hydrateGraphics(root: HTMLElement): Promise<void> {
  const nodes = Array.from(root.querySelectorAll<HTMLElement>('[data-render-state="hydrating"]'));
  await Promise.all(nodes.map((node) => hydrateOne(node)));
}

/** Clear a node's placeholder and land `html` + rendered state. A cached
 *  or followed graphic's scoped markup is re-keyed to a FRESH per-
 *  insertion token: graphics never share a style scope, restores
 *  included (CodeRabbit 4899004363). */
function applyResult(node: HTMLElement, html: string): void {
  node.innerHTML = retokenScopedHtml(html, newScopeToken());
  node.dataset.renderState = "rendered";
}

/** Clear a node's placeholder and land the fallback chrome + reason. */
function applyFallback(node: HTMLElement, reason: string): void {
  node.dataset.renderState = "fallback";
  const note = document.createElement("p");
  note.className = "render-note";
  note.textContent = reason;
  node.append(note);
}

async function hydrateOne(node: HTMLElement): Promise<void> {
  const lang = node.dataset.renderClass ?? node.dataset.lang ?? "";
  const source = node.querySelector("code")?.textContent ?? "";
  const key = `${lang}\u0000${source}`;
  const cached = graphicCache.get(key);
  if (cached !== undefined) {
    // Sync fast path (runs before any await): an unchanged diagram
    // re-inserted by a rebuild never flashes its source <pre> — and a
    // known-broken fence lands straight in `fallback` without touching
    // an engine.
    if (cached.startsWith(NEGATIVE)) {
      applyFallback(node, cached.slice(NEGATIVE.length));
      return;
    }
    applyResult(node, cached);
    return;
  }
  const inflight = pendingRenders.get(key);
  if (inflight !== undefined) {
    const verdict = await inflight;
    if (verdict.kind === "ok") applyResult(node, verdict.html);
    else applyFallback(node, verdict.reason);
    return;
  }
  const attempt = (async (): Promise<Verdict> => {
    let mod: Pick<import("./types").RendererModule, "render">;
    try {
      mod = await loadRenderer(lang);
    } catch (e) {
      // Chunk load failed (offline, 404): transient — never negatively
      // cached, the next render tries the import again.
      const reason = reasonOf(e);
      applyFallback(node, reason);
      return { kind: "transient", reason };
    }
    try {
      await mod.render(source, node);
      // No isConnected gate: cards hydrate while detached during build and
      // are appended right after (main.ts), so a connection check here
      // would abort every legitimate render. A result landing on a node
      // that was since replaced is inert — the engine cache already keeps
      // the replacement from re-running.
      const html = node.innerHTML;
      graphicCache.set(key, html);
      node.dataset.renderState = "rendered";
      return { kind: "ok", html };
    } catch (e) {
      // Deterministic failure for this lang+source: remember it.
      const reason = reasonOf(e);
      graphicCache.set(key, NEGATIVE + reason);
      applyFallback(node, reason);
      return { kind: "fail", reason };
    }
  })();
  pendingRenders.set(key, attempt);
  try {
    await attempt;
  } finally {
    pendingRenders.delete(key);
  }
}
