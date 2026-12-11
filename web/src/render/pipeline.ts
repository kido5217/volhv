// The unified pipeline (design D1): remark-parse (+gfm, +math, +directive)
// → router plugin (D2 class/state stamps) → remark-rehype bridge (raw-
// persistence OFF: raw model HTML flattens to text at the bridge, probed)
// → rehype-katex (output: "html" — no <math> reaches the DOM) →
// rehype-highlight (default common subset, detect off: an unbundled fence
// language renders plain code keeping its class, probed on v7) → stringify
// → htmlProfile sanitize. The dynamic-import thunks for the four renderer
// engines live HERE (setBuiltinLoaders below) so Vite splits each engine
// into its own self-hosted chunk; the main bundle carries only the thunks.
//
// Stamping rides mdast `data.hProperties`. NOTE (read in the pinned
// mdast-util-to-hast@13.2.2 source): applyData runs only inside the BUILT-IN
// handlers — a custom handler receives the raw node and must merge
// data.hProperties itself (codeHandler does; the element handlers set their
// own props). Stamps survive the bridge for code fences only via that
// explicit merge, not by any generic patch step.
//
// The placeholder shape for a routed fence is built here (D2): the stamp on
// the fenced node decides streaming vs
// hydrating. Every top-level block carries data-render-class
// (`markdown` / `code` / registered lang) + data-render-state; a routed
// fence nested in a list item or blockquote gets its own placeholder
// attributes while the enclosing block keeps `markdown`/`rendered`; a
// non-routed nested node carries no stamp — it is part of the block's
// markdown body.

import rehypeKatex from "rehype-katex";
import rehypeStringify from "rehype-stringify";
import rehypeHighlight from "rehype-highlight";
import remarkDirective from "remark-directive";
import remarkGfm from "remark-gfm";
import remarkMath from "remark-math";
import remarkParse from "remark-parse";
import remarkRehype from "remark-rehype";
import { unified, type Plugin } from "unified";
import type { Code, Parent, Root } from "mdast";
import type { Element as HastElement, Text as HastText } from "hast";

import "katex/dist/katex.min.css";

import { isRegisteredLang, setBuiltinLoaders } from "./registry";
import { repairOpenFence } from "./repair";
import { sanitizeHtml } from "./sanitize";

// The renderer chunk boundary (design D3): one dynamic import per engine.
// Vite emits a per-renderer chunk for each; none may statically reach the
// entry graph (build gate: scripts/check-chunk-split.mjs).
setBuiltinLoaders({
  mermaid: () => import("./renderers/mermaid"),
  chart: () => import("./renderers/chart"),
  svg: () => import("./renderers/svg"),
  dot: () => import("./renderers/dot"),
});

export interface PipelineOptions {
  /** The text arrived through display-side fence repair, which closed a
   * still-open final fence. When that fence is a routed one, ITS
   * placeholder carries data-render-state="streaming" (nested included —
   * the enclosing block stays `rendered`); the hydrator's selector skips
   * streaming, so no engine ever renders partial source (D2/D5). */
  repaired?: boolean;
}

interface Stamped {
  data?: { hProperties?: Record<string, string | number | boolean> };
}

/** Last `code` node in document order — the one fence repair closes. */
function lastCodeNode(tree: Root | Parent): Code | null {
  let found: Code | null = null;
  const offset = (n: { position?: { start?: { offset?: number } } }): number =>
    n.position?.start?.offset ?? 0;
  const walk = (n: Parent): void => {
    for (const child of n.children) {
      if (child.type === "code") {
        if (found === null || offset(child) >= offset(found)) found = child as Code;
      } else if ("children" in child) {
        walk(child as Parent);
      }
    }
  };
  walk(tree);
  return found;
}

function stamp(node: Stamped, cls: string, state: string): void {
  node.data = node.data ?? {};
  node.data.hProperties = {
    ...(node.data.hProperties ?? {}),
    "data-render-class": cls,
    "data-render-state": state,
  };
}

/** D2 block-granular stamping: every top-level node carries
 * data-render-class/data-render-state; a repaired open fence, when routed,
 * is marked `streaming` wherever it sits — nested included (the enclosing
 * block stays `rendered`, D5). Nested placeholders are built by
 * `codeHandler` at the bridge, which consults `streamingNode`: the router
 * (an mdast transform) runs before the bridge (remark-rehype) in the same
 * synchronous `processSync`, one message at a time, so a module slot is
 * the honest channel (no concurrent pipeline runs exist). */
let streamingNode: Code | null = null;

/** One normalization point for fence langs (review R3 observation): the
 * router's routing decision and the stamped class must agree with the
 * bridge codeHandler, which lowercases/trims. Without this, a still-open
 * ` ```Mermaid ` fence in a streaming message would slip the `streaming`
 * stamp yet build a `hydrating` placeholder — an engine rendering partial
 * source, which the spec forbids. */
function normalizedLang(lang: string | null | undefined): string {
  return typeof lang === "string" ? lang.trim().toLowerCase() : "";
}

const router: Plugin<[PipelineOptions?], Root> = (opts) => (tree) => {
  let streaming: Code | null = opts?.repaired === true ? lastCodeNode(tree) : null;
  if (streaming !== null && !isRegisteredLang(normalizedLang(streaming.lang))) streaming = null;
  streamingNode = streaming;
  for (const node of tree.children) {
    if (node.type === "code") {
      const code = node as Code & Stamped;
      const lang = normalizedLang(code.lang);
      if (isRegisteredLang(lang)) {
        stamp(code, lang, streaming === code ? "streaming" : "hydrating");
      } else {
        // Unregistered & unlabeled fences: plain code, class `code`
        // (highlight keeps or skips the language class by itself).
        stamp(code, "code", "rendered");
      }
      continue;
    }
    stamp(node as Stamped, "markdown", "rendered");
  }
};

function el(
  tagName: string,
  properties: Record<string, string | string[]>,
  children: Array<HastElement | HastText>,
): HastElement {
  return { type: "element", tagName, properties, children };
}

function textNode(value: string): HastText {
  return { type: "text", value };
}

/** The placeholder for a routed fence (D2): built as REAL hast nodes
 * through the bridge — no raw-HTML strings in the tree; the serializer
 * escapes the embedded source text. The visible code view IS the fallback
 * floor under the graphic. */
function fencePlaceholder(lang: string, state: string, source: string): HastElement {
  const langClass = `language-${lang}`;
  return el(
    "div",
    {
      "data-render-class": lang,
      "data-render-state": state,
      "data-lang": lang,
      className: ["fence-render", langClass],
    },
    [el("pre", {}, [el("code", { className: [langClass] }, [textNode(source)])])],
  );
}

/** Routed fences become placeholders at ANY depth; everything else keeps
 * the default conversion (children arriving already-hast is what proves
 * it). Unregistered/unlabeled fences build the same pre>code shape the
 * default would, so rehype-highlight still finds and processes them;
 * custom handlers get NO generic hProperties patch (pinned 13.2.2), so
 * this handler merges the router's stamps itself — see below. */
function codeHandler(_state: unknown, node: Code): HastElement {
  const norm = normalizedLang(node.lang);
  const lang = norm === "" ? null : norm;
  if (lang !== null && isRegisteredLang(lang)) {
    const state = node === streamingNode ? "streaming" : "hydrating";
    return fencePlaceholder(lang, state, node.value);
  }
  const codeEl =
    lang === null ? el("code", {}, [textNode(node.value)]) : el("code", { className: [`language-${lang}`] }, [textNode(node.value)]);
  const pre = el("pre", {}, [codeEl]);
  // Pinned mdast-util-to-hast behavior (probed §139): a CUSTOM handler's
  // return bypasses the patch step that applies `data.hProperties` — the
  // router's stamps must be merged here explicitly (the routed branch
  // already carries its own attributes from the stamp it read).
  const props = node.data?.hProperties;
  if (props !== undefined) Object.assign(pre.properties, props);
  return pre;
}

function buildPipeline(opts: PipelineOptions) {
  return unified()
    .use(remarkParse)
    .use(remarkGfm)
    .use(remarkMath)
    .use(remarkDirective)
    .use(router, opts)
    .use(remarkRehype, {
      allowDangerousHtml: false,
      handlers: { code: codeHandler as never },
    })
    .use(rehypeKatex, { output: "html" })
    .use(rehypeHighlight, { detect: false })
    .use(rehypeStringify);
}

/** Markdown text → sanitized (pre-hydration) HTML. Routed fences arrive as
 * placeholders in data-render-state="hydrating" (or "streaming"); the
 * hydrator (hydrate.ts) fills them after insertion. A throw here is a
 * shared-pipeline failure: the caller's message-level guard degrades the
 * message (D2), so keep this function honest — throw loudly. */
export function pipelineToHtml(text: string, opts: PipelineOptions = {}): string {
  // D5 repair pre-pass: append the missing closing fence to the DISPLAY
  // copy only; `repaired` then reflects whether a closer was truly added,
  // so a pane whose last fence already closed hydrates instead of
  // streaming forever.
  const rep = opts.repaired === true ? repairOpenFence(text) : { text, opened: false };
  streamingNode = null; // one message at a time; cleared before AND after
  try {
    const file = buildPipeline({ ...opts, repaired: rep.opened }).processSync({ value: rep.text });
    return sanitizeHtml(String(file));
  } finally {
    streamingNode = null;
  }
}
