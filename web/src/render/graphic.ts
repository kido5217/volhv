// Shared post-render graphic insertion for all four renderers: sanitize with
// the svg profile (the single gate stays literal), evaluate the content-
// emptiness predicate on the SANITIZED DOM tree (design D2), scope any
// stylesheets so they cannot reach outside the graphic, and only then swap
// the placeholder's content. A wholly content-empty result throws
// RenderFallback with the sanitizer reason — never a blank region.

import { EmptinessBudgetError, isContentEmpty } from "./emptiness";
import { sanitizeSvg } from "./sanitize";
import { RenderFallback } from "./types";

/** Attribute marking a graphic's wrapper as a style-scope boundary. */
const SCOPE_ATTR = "data-scoped-render";
const KEYFRAMES_RULE = 7; // CSSRule.KEYFRAMES_RULE (+namespaced variants)

/** Per-insertion scope tokens: EVERY graphic (first insert, cache restore,
 *  in-flight follower) gets its own token, so scoped rules cannot reach
 *  even other rendered graphics. Tokens are alphanumeric (no CSS/HTML
 *  escaping in attribute values or selectors) and payload-owned instances
 *  of the attribute are stripped before minting, so the token namespace
 *  belongs to us alone. */
let scopeSeq = 0;
export function newScopeToken(): string {
  return `gs${++scopeSeq}`;
}

/** Re-key a cached graphic's scoped markup to `token` before insertion.
 *  String-level replaceAll over the cached HTML: a payload that carries a
 *  token literal gets OVER-scoped by the rename (its rule merely binds to
 *  this graphic) — the substitution can never un-scope anything. */
export function retokenScopedHtml(html: string, token: string): string {
  const m = new RegExp(`${SCOPE_ATTR}="([^"]+)"`).exec(html);
  return m && m[1] !== token ? html.split(m[1]).join(token) : html;
}

/** Rewrite a parsed rule set so every selector is descendant-prefixed
 *  with the scope attribute; @media/@supports keep their condition and
 *  scope their nested rules; @keyframes cannot be scoped by selector and
 *  are dropped (animations are visual-only; leaking a name into the
 *  document is not). The rules arrive URL-free: the sanitizer's CSS
 *  scrub already ran on this element's text (afterSanitizeElements). */
function scopeRules(rules: CSSRuleList, token: string): string {
  const prefix = `[${SCOPE_ATTR}="${token}"]`;
  let out = "";
  for (const rule of Array.from(rules)) {
    const style = rule as CSSStyleRule;
    if (typeof style.selectorText === "string") {
      const sel = style.selectorText
        .split(",")
        .map((s) => `${prefix} ${s.trim()}`)
        .join(", ");
      out += `${sel} { ${style.style.cssText} }\n`;
      continue;
    }
    const group = rule as CSSGroupingRule;
    if (group.type === KEYFRAMES_RULE || rule.constructor.name.startsWith("CSSKeyframes")) continue;
    if (group.cssRules !== undefined) {
      const inner = scopeRules(group.cssRules, token);
      if (inner.trim() === "") continue;
      const text = group.cssText;
      out += `${text.slice(0, text.indexOf("{") + 1)}\n${inner}}\n`;
      continue;
    }
    out += `${rule.cssText}\n`; // @font-face etc. (URLs already scrubbed)
  }
  return out;
}

/** Neutralize inline <style> leakage: an SVG stylesheet inserted into the
 *  application document is DOCUMENT-scoped (SVG2 styling), so a diagram
 *  rule like `rect{...}` would restyle every other message. Parsing via
 *  a constructable stylesheet and re-emitting with the scope attribute
 *  prefixed onto each selector confines the rules to this graphic's
 *  wrapper — and the per-insertion token value confines them to THIS
 *  graphic: two graphics never share a scope, cached restores are
 *  re-tokenized by applyResult (hydrate.ts). An engine without
 *  constructable stylesheets loses the sheet (fail-closed). */
function scopeGraphicStyles(root: Element, token: string): void {
  root.removeAttribute(SCOPE_ATTR); // payload-owned scope attr is ours now
  for (const stale of Array.from(root.querySelectorAll(`[${SCOPE_ATTR}]`))) stale.removeAttribute(SCOPE_ATTR);
  for (const st of Array.from(root.querySelectorAll("style"))) {
    const css = st.textContent ?? "";
    st.textContent = "";
    let scoped = "";
    try {
      const sheet = new CSSStyleSheet();
      sheet.replaceSync(css);
      scoped = scopeRules(sheet.cssRules, token);
    } catch {
      scoped = ""; // no CSSOM: sheet dropped rather than leaked
    }
    if (scoped.trim() !== "") {
      st.textContent = scoped;
      root.setAttribute(SCOPE_ATTR, token);
    }
  }
}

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
  scopeGraphicStyles(probe, newScopeToken());
  el.replaceChildren(probe);
}
