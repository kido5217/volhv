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

/** Rewrite a parsed rule set so every selector is descendant-prefixed
 *  with the scope attribute; @media/@supports keep their condition and
 *  scope their nested rules; @keyframes cannot be scoped by selector and
 *  are dropped (animations are visual-only; leaking a name into the
 *  document is not). The rules arrive URL-free: the sanitizer's CSS
 *  scrub already ran on this element's text (afterSanitizeElements). */
function scopeRules(rules: CSSRuleList): string {
  let out = "";
  for (const rule of Array.from(rules)) {
    const style = rule as CSSStyleRule;
    if (typeof style.selectorText === "string") {
      const sel = style.selectorText
        .split(",")
        .map((s) => `[${SCOPE_ATTR}] ${s.trim()}`)
        .join(", ");
      out += `${sel} { ${style.style.cssText} }\n`;
      continue;
    }
    const group = rule as CSSGroupingRule;
    if (group.type === KEYFRAMES_RULE || rule.constructor.name.startsWith("CSSKeyframes")) continue;
    if (group.cssRules !== undefined) {
      const inner = scopeRules(group.cssRules);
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
 *  wrapper. The attribute + rewritten text ride the hydration cache
 *  verbatim, so restored graphics are scoped identically. An engine
 *  without constructable stylesheets loses the sheet (fail-closed). */
function scopeGraphicStyles(root: Element): void {
  for (const st of Array.from(root.querySelectorAll("style"))) {
    const css = st.textContent ?? "";
    st.textContent = "";
    let scoped = "";
    try {
      const sheet = new CSSStyleSheet();
      sheet.replaceSync(css);
      scoped = scopeRules(sheet.cssRules);
    } catch {
      scoped = ""; // no CSSOM: sheet dropped rather than leaked
    }
    if (scoped.trim() !== "") {
      st.textContent = scoped;
      root.setAttribute(SCOPE_ATTR, "");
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
  scopeGraphicStyles(probe);
  el.replaceChildren(probe);
}
