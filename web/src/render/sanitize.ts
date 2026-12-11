// The single security gate (design D4): two DOMPurify profiles in ONE
// module, plus the shared hook that closes every fetch-triggering channel
// the bare profiles leave open. Load-bearing, not belt-and-braces: probed on
// dompurify 3.5.1, profile-only sanitization leaves `@import url(http://…)`,
// style- and paint-attribute `url()`, `<image href>`, `<set>` targets, and
// svg `<a href>` intact — all of which fetch BEFORE any later gate sees
// anything. The shared rule: no `on*` attribute, no `javascript:` URI, and
// no absolute or protocol-relative URL survives in URL-bearing attributes or
// in any CSS under either profile. Survivors: `data:`, `#fragment`, relative
// URLs (same-origin), and namespace constants (`xmlns` et al.). The one
// exception is `<a href>` under htmlProfile: anchor activation is a user
// gesture, not render-path egress (accepted posture); an svg `<a href>` is a
// non-interactive graphic's URL and is dropped.

import DOMPurify from "dompurify";
import type { Config } from "dompurify";

// htmlProfile: DOMPurify's RAW default allows HTML, SVG and MathML (its own
// readme) — the html USE_PROFILE is what excludes the foreign namespaces
// from the Markdown/KaTeX surface; "defaults keep MathML off" is false.
const HTML_CONFIG: Config = {
  USE_PROFILES: { html: true },
};

// svgProfile: SVG-only surface; FORBID prunes vectors the profile still
// admits — SMIL survives the bare profile (probed) and can mutate `href`
// AFTER sanitize; foreignObject smuggles HTML; embed/object are plugin
// vectors.
const SVG_CONFIG: Config = {
  USE_PROFILES: { svg: true, svgFilters: true },
  // DOMPurify 3.5.1 drops <use> outright even under the svg profile (probed:
  // plain <use href="#i"> vanishes natively). Internal-fragment reuse must
  // survive for D2's use-resolution and task 4.3's positive fixtures —
  // mermaid emits <use> for icons/shapes — so use is re-admitted and the
  // hook owns its egress: absolute/protocol-relative hrefs are stripped, a
  // data: href is render-dead by the emptiness predicate, and only internal
  // #fragment targets can remain (inert by spec).
  ADD_TAGS: ["use"],
  FORBID_TAGS: [
    "script",
    "foreignObject",
    "animate",
    "animateTransform",
    "animateMotion",
    "set",
    "embed",
    "object",
  ],
};

// ---- the shared fetch-channel scrub --------------------------------------

// Attributes that bear URLs a browser may fetch/navigate on. Value-shaped
// detection below bounds what actually trips; `style` and the srcset family
// get token-level scrubs instead of whole-attribute removal.
const URL_ATTRS = new Set([
  "href",
  "src",
  "xlink:href",
  "action",
  "formaction",
  "poster",
  "background",
  "cite",
  "longdesc",
  "ping",
  "manifest",
  "profile",
  "usemap",
  "data",
  "dynsrc",
  "lowsrc",
  "content", // meta refresh: content="0;url=http://evil"
]);

// Paint/property attributes carry CSS url() values even in presentation
// form: fill="url(http://evil#g)" fetches. Scrub the token, keep fragments.
const PAINT_URL_ATTRS = new Set([
  "fill",
  "stroke",
  "filter",
  "clip-path",
  "mask",
  "marker",
  "marker-start",
  "marker-mid",
  "marker-end",
]);

const SRCSET_ATTRS = new Set(["srcset", "imagesrcset"]);

// Schemes that fetch or execute when a URL survives. `data:` and bare
// fragments/relative paths deliberately do NOT match (they survive);
// `javascript:` matches so the belt rides alongside DOMPurify's own check.
const FETCHABLE_SCHEME = /(?:^|[\s"'(=,])(?:https?|ftp|file|blob|view-source|javascript)\s*:/i;
// Protocol-relative: "//host.tld" — requires a dot so JS comments (`a//b`)
// and path noise don't trip inside values.
const PROTOCOL_RELATIVE = /(?:^|[\s"'(=,])\/\/[a-z0-9][a-z0-9-]*(?:\.[a-z0-9-]+)+/i;

function hasFetchableUrl(value: string): boolean {
  return FETCHABLE_SCHEME.test(value) || PROTOCOL_RELATIVE.test(value);
}

const URL_TOKEN = /url\(\s*(?:"([^"]*)"|'([^']*)'|([^'")]*))\s*\)/gi;

/** Strip url(...) tokens that name a fetchable target; keep `data:`,
 * `#fragment` and relative tokens (positive controls). */
function scrubUrlTokens(css: string): string {
  return css.replace(URL_TOKEN, (whole, dq: string | undefined, sq: string | undefined, bare: string | undefined) => {
    const target = (dq ?? sq ?? bare ?? "").trim();
    return hasFetchableUrl(target) ? "" : whole;
  });
}

/** Scrub a CSS-bearing string: drop `@import` statements that fetch, then
 * the offending url() tokens anywhere. */
function scrubCss(css: string): string {
  let out = css;
  out = out.replace(/@import\b[^;{}]*(?:;|$)/gi, (stmt) => (hasFetchableUrl(stmt) ? "" : stmt));
  out = scrubUrlTokens(out);
  return out;
}

/** Scrub a srcset candidate list. Parsed per the HTML srcset algorithm: a
 * candidate's URL runs to the first ASCII WHITESPACE (commas inside data:
 * URLs are part of the URL), its descriptors run to the next comma. */
function scrubSrcset(value: string): string {
  const kept: string[] = [];
  let i = 0;
  const n = value.length;
  while (i < n) {
    while (i < n && /[\s,]/.test(value[i]!)) i += 1;
    if (i >= n) break;
    const urlStart = i;
    while (i < n && !/\s/.test(value[i]!)) i += 1;
    const url = value.slice(urlStart, i);
    const descStart = i;
    while (i < n && value[i] !== ",") i += 1;
    const descriptors = value.slice(descStart, i).trim();
    if (hasFetchableUrl(url)) continue;
    kept.push(descriptors === "" ? url : `${url} ${descriptors}`);
  }
  return kept.join(", ");
}

function scrubAttr(el: Element, name: string, value: string): void {
  const lower = name.toLowerCase();
  // Belt over DOMPurify's own default: `on*` handler attributes never ride.
  if (lower.startsWith("on")) {
    el.removeAttribute(name);
    return;
  }
  // Namespace constants (xmlns, xmlns:xlink, …) are absolute URIs by spec —
  // they identify, they never fetch. Positive control: they survive.
  if (lower === "xmlns" || lower.startsWith("xmlns:")) return;

  if (lower === "style") {
    const clean = scrubCss(value).trim();
    if (clean === "") el.removeAttribute(name);
    else if (clean !== value) el.setAttribute(name, clean);
    return;
  }
  if (SRCSET_ATTRS.has(lower)) {
    const clean = scrubSrcset(value);
    if (clean === "") el.removeAttribute(name);
    else if (clean !== value) el.setAttribute(name, clean);
    return;
  }
  if (!hasFetchableUrl(value)) return; // fragments, data:, relative — keep
  if (PAINT_URL_ATTRS.has(lower)) {
    const clean = scrubUrlTokens(value).trim();
    if (clean === "") el.removeAttribute(name);
    else el.setAttribute(name, clean);
    return;
  }
  if (!URL_ATTRS.has(lower)) return; // inert attribute bearing URL-ish text
  // The single exception: htmlProfile anchors keep their href — but never a
  // javascript: one (DOMPurify drops those natively; this is the belt).
  const isJavascript = /^\s*javascript\s*:/i.test(value);
  if (!isJavascript && allowHtmlAnchorHref && lower === "href" && el.tagName === "A") return;
  el.removeAttribute(name);
}

// DOMPurify's hooks are instance-global and sanitize() is synchronous, so a
// module flag marks which profile is running for the anchor exception.
let allowHtmlAnchorHref = false;

DOMPurify.addHook("afterSanitizeAttributes", (node) => {
  if (node.nodeType !== 1) return;
  const el = node as Element;
  for (const attr of Array.from(el.attributes)) scrubAttr(el, attr.name, attr.value);
});

DOMPurify.addHook("afterSanitizeElements", (node) => {
  if (node.nodeType !== 1) return;
  const el = node as Element;
  if (el.tagName.toUpperCase() === "STYLE") {
    const clean = scrubCss(el.textContent ?? "");
    if (clean.trim() === "") el.remove();
    else el.textContent = clean;
  }
});

// ---- the two profiles -----------------------------------------------------

/** Markdown-generated HTML and KaTeX HTML (D4 htmlProfile). */
export function sanitizeHtml(html: string): string {
  allowHtmlAnchorHref = true;
  try {
    return DOMPurify.sanitize(html, HTML_CONFIG);
  } finally {
    allowHtmlAnchorHref = false;
  }
}

/** Mermaid/Graphviz/Vega SVG output and `svg` fences (D4 svgProfile). */
export function sanitizeSvg(svg: string): string {
  return DOMPurify.sanitize(svg, SVG_CONFIG);
}
