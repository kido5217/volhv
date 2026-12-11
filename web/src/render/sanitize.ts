// The single security gate (design D4): two DOMPurify profiles in ONE module,
// plus the shared hook that closes every fetch-triggering channel the bare
// profiles leave open (probed on dompurify 3.5.1: `@import url(http://…)`,
// style- and paint-attribute `url()`, `<image href>`, svg `<a href>` all
// survive the profiles alone). Implemented in task 2.1.
import DOMPurify from "dompurify";
import type { Config } from "dompurify";

// htmlProfile: DOMPurify's RAW default allows HTML, SVG and MathML (its own
// readme) — the html USE_PROFILE is what excludes the foreign namespaces from
// the Markdown/KaTeX surface.
const HTML_CONFIG: Config = {
  USE_PROFILES: { html: true },
};

// svgProfile: SVG-only, plus FORBID prunes what the profile still admits:
// SMIL (`set`/animate*) survives the bare profile and can mutate `href`
// AFTER sanitize; foreignObject smuggles HTML; embed/object are plugin
// vectors.
const SVG_CONFIG: Config = {
  USE_PROFILES: { svg: true, svgFilters: true },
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

// Placeholder wiring — replaced by the hook implementation in task 2.1.
export function sanitizeHtml(html: string): string {
  return DOMPurify.sanitize(html, HTML_CONFIG);
}

export function sanitizeSvg(svg: string): string {
  return DOMPurify.sanitize(svg, SVG_CONFIG);
}
