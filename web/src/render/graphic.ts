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
 *  DOM-precise (round-12 7848): ONLY the scope attribute values and the
 *  generated selector prefixes inside <style> text are renamed — a
 *  payload label or data value that happens to equal the old token
 *  ("gs1" as visible SVG text) survives verbatim. Renaming inside
 *  <style> text is the selector surface itself; visible content never
 *  lives there. */
export function retokenScopedHtml(html: string, token: string): string {
  const probe = document.createElement("div");
  probe.innerHTML = html;
  let changed = false;
  for (const el of Array.from(probe.querySelectorAll(`[${SCOPE_ATTR}]`))) {
    const old = el.getAttribute(SCOPE_ATTR);
    if (old === null || old === token) continue;
    el.setAttribute(SCOPE_ATTR, token);
    const needle = `[${SCOPE_ATTR}="${old}"]`;
    for (const st of Array.from(el.matches("style") ? [] : el.querySelectorAll("style"))) {
      const t = st.textContent ?? "";
      if (t.includes(needle)) st.textContent = t.split(needle).join(`[${SCOPE_ATTR}="${token}"]`);
    }
    changed = true;
  }
  return changed ? probe.innerHTML : html;
}

/** Rewrite a parsed rule set so every selector is descendant-prefixed
 *  with the scope attribute; @media/@supports/@container keep their
 *  condition and scope their nested rules; @layer loses its (global)
 *  layer slot but its rules are kept, scoped. EVERYTHING ELSE IS DROPPED
 *  (fail-closed): @keyframes and @font-face/@page/@import/@namespace
 *  cannot be scoped by selector — they register document-wide names
 *  (animation names, font families, margin boxes) — so a diagram sheet
 *  can squat them. Dropping @font-face costs model-authored fonts
 *  (rare); page text must not be styleable from graphic markup. The
 *  rules arrive URL-free: the sanitizer's CSS scrub already ran on this
 *  element's text (afterSanitizeElements). Rule `type` constants are
 *  legacy but fixed by spec and emitted by every engine (minification-
 *  proof, unlike class names). */
const TYPE_MEDIA = 4;
const TYPE_FONT_FACE = 5;
const TYPE_KEYFRAMES = 7;
const TYPE_SUPPORTS = 12;

/** Split a selector list at TOP-LEVEL commas only (round-12 7858):
 *  `rect[data-label="A,B"]` carries a comma inside a quoted attribute
 *  value; a naive split would splice the prefix into the attribute and
 *  break the match. Quotes (with backslash escapes) and bracket/paren
 *  nesting are respected. */
function splitSelectors(sel: string): string[] {
  const parts: string[] = [];
  let cur = "";
  let depth = 0;
  let q = "";
  for (let i = 0; i < sel.length; i++) {
    const ch = sel[i];
    if (q !== "") {
      cur += ch;
      if (ch === "\\" && i + 1 < sel.length) cur += sel[++i];
      else if (ch === q) q = "";
      continue;
    }
    if (ch === '"' || ch === "'") {
      q = ch;
      cur += ch;
      continue;
    }
    if (ch === "(" || ch === "[") depth++;
    else if (ch === ")" || ch === "]") depth--;
    if (ch === "," && depth === 0) {
      parts.push(cur);
      cur = "";
      continue;
    }
    cur += ch;
  }
  parts.push(cur);
  return parts;
}

function scopeRules(rules: CSSRuleList, token: string): string {
  const prefix = `[${SCOPE_ATTR}="${token}"]`;
  let out = "";
  for (const rule of Array.from(rules)) {
    // Type guards FIRST: engines expose CSSPageRule as a style rule with
    // an EMPTY selectorText, so name-squatters must be screened before
    // the selector branch, and an empty selector is never an element rule.
    const group = rule as CSSGroupingRule;
    if (group.type === TYPE_FONT_FACE || group.type === TYPE_KEYFRAMES) continue; // name squatters
    // Modern grouping rules report type 0 (the numeric constants were
    // dropped for post-CSS2.1 rules, round-12 7853) — identify them by
    // their CSSOM interfaces, guarded for engines lacking them.
    if (typeof CSSLayerBlockRule !== "undefined" && rule instanceof CSSLayerBlockRule) {
      if (group.cssRules) out += scopeRules(group.cssRules, token); // unwrap: keep rules, drop global slot
      continue;
    }
    if (typeof CSSContainerRule !== "undefined" && rule instanceof CSSContainerRule && group.cssRules) {
      const inner = scopeRules(group.cssRules, token);
      if (inner.trim() === "") continue;
      const text = group.cssText;
      out += `${text.slice(0, text.indexOf("{") + 1)}\n${inner}}\n`;
      continue;
    }
    const style = rule as CSSStyleRule;
    if (typeof style.selectorText === "string") {
      if (style.selectorText.trim() === "") continue; // @page in CSSOM shape
      const sel = splitSelectors(style.selectorText)
        .map((s) => `${prefix} ${s.trim()}`)
        .join(", ");
      out += `${sel} { ${style.style.cssText} }\n`;
      continue;
    }
    if (
      group.cssRules !== undefined &&
      (group.type === TYPE_MEDIA || group.type === TYPE_SUPPORTS)
    ) {
      const inner = scopeRules(group.cssRules, token);
      if (inner.trim() === "") continue;
      const text = group.cssText;
      out += `${text.slice(0, text.indexOf("{") + 1)}\n${inner}}\n`;
      continue;
    }
    // @import, @page/@namespace shapes, unknown or exotic at-rules:
    // dropped rather than trusted.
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
