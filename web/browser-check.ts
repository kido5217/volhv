// Browser verification harness for the rich-render review threads (705
// notation wholeness, 669 img egress, 7659 image-mark, F7 css image()).
// Builds as a REAL production bundle (own vite config, own outDir) so the
// browser exercises the same lazy-chunk machinery as the app, served
// same-origin by a static server. Throwaway artifact: not part of the app.

import { renderMessage } from "./src/render/index";

type Fixture = { id: string; title: string; markdown: string };

const FIXTURES: Fixture[] = [
  {
    id: "katex",
    title: "705 — KaTeX notation battery (16 notations)",
    markdown: [
      "$\\sqrt{x}$", "$\\overrightarrow{AB}$", "$\\widehat{ABC}$",
      "$\\sqrt[3]{x}$", "$x \\rightarrow y$",
      "$$x \\xrightarrow{f} y$$", "$$\\hat{a}$$", "$$\\vec{v}$$",
      "$$\\overline{b}$$", "$$\\overbrace{a+b}^{c}$$", "$$\\underbrace{a}_{b}$$",
      "$$\\frac{a}{b}$$", "$$\\sum_{i=1}^{n} i$$",
      "$$\\begin{matrix}a&b\\\\c&d\\end{matrix}$$", "$$a \\ne b \\le c \\in D$$",
      "$$\\left( \\frac{x}{y} \\right)$$",
    ].join("\n\n"),
  },
  {
    id: "css-svg",
    title: "575/F7 — svg fence with image()/image-set()/url() external strings",
    markdown:
      "```svg\n<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"40\" height=\"40\">" +
      // `background-image` on BOTH declarations (round-7 30): an unknown
      // property (`background-image2`) makes its declaration invalid at
      // parse time, so the fixture's image-set() leg would never have
      // fetched even WITHOUT the sanitizer — a dead channel proves
      // nothing. The control() page holds the same valid declarations
      // unsanitized and MUST produce requests; this fixture must not.
      '<style>rect{background-image:image("http://evil.invalid/raster.png");background-image:image-set("http://evil.invalid/raster2.png" 1x);fill:url(http://evil.invalid/ext.svg#p)}</style>' +
      '<rect width="40" height="40" style="fill:#0a0"/><circle cx="20" cy="20" r="10" style="fill:url(#g)"/><defs><linearGradient id="g"><stop offset="1" stop-color="#00f"/></linearGradient></defs></svg>\n```',
  },
  {
    id: "mermaid-img",
    title: "669 — mermaid image node (must deny, not fetch)",
    markdown:
      "```mermaid\nflowchart LR\n A@{ img: \"http://evil.invalid/node.png\", label: \"x\", h: 60 }\n```",
  },
  {
    id: "mermaid-ok",
    title: "mermaid benign flowchart (must render)",
    markdown: "```mermaid\nflowchart LR\n  A[Start] --> B{Choice}\n  B -->|yes| C[Do]\n  B -->|no| A\n```",
  },
  {
    id: "chart-img",
    title: "7659 — vega-lite image mark with external url (must deny)",
    markdown:
      "```chart\n{\n  \"$schema\": \"https://vega.github.io/schema/vega-lite/v5.json\",\n  \"data\": { \"values\": [{\"a\": 1}] },\n  \"mark\": { \"type\": \"image\", \"url\": \"http://evil.invalid/mark.png\" },\n  \"encoding\": {}\n}\n```",
    },
  {
    id: "chart-ok",
    title: "vega-lite benign bar chart (must render)",
    markdown:
      "```chart\n{\n  \"$schema\": \"https://vega.github.io/schema/vega-lite/v5.json\",\n  \"data\": { \"values\": [{\"x\": \"a\", \"y\": 2}, {\"x\": \"b\", \"y\": 5}] },\n  \"mark\": \"bar\",\n  \"encoding\": { \"x\": { \"field\": \"x\", \"type\": \"nominal\" }, \"y\": { \"field\": \"y\", \"type\": \"quantitative\" } }\n}\n```",
  },
  {
    id: "svg-use",
    title: "D2 — svg fence with internal use refs (must render, not empty)",
    markdown:
      "```svg\n<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"40\" height=\"20\"><defs><circle id=\"c\" r=\"8\" fill=\"#0a0\"/></defs><use href=\"#c\" x=\"10\" y=\"10\"/><use href=\"#c\" x=\"30\" y=\"10\"/></svg>\n```",
  },
  {
    id: "dot",
    title: "dot/graphviz fence (must render)",
    markdown: "```dot\ndigraph G { a -> b; b -> c; c -> a }\n```",
  },
  {
    id: "proto-rel",
    title: "round-2 — protocol-relative markdown image",
    markdown: "![x](//evil.invalid/rel.png)",
  },
  {
    // Round-10 (4899004363): two graphics whose stylesheets carry the
    // SAME bare selector with CONFLICTING values. Computed fills must
    // stay per-graphic (A blue, B green) and a bare <rect> outside any
    // graphic must keep the UA default — proves per-insertion token
    // scoping with real computed styles, not rewritten text.
    id: "scope-a",
    title: "round-10 — graphic A: rect{fill:blue} must not paint B or the outside",
    markdown:
      "```svg\n<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"40\" height=\"40\"><style>rect{fill:blue}</style><rect width=\"40\" height=\"40\"/></svg>\n```",
  },
  {
    id: "scope-b",
    title: "round-10 — graphic B: rect{fill:green} wins its own rect only",
    markdown:
      "```svg\n<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"40\" height=\"40\"><style>rect{fill:green}</style><rect width=\"40\" height=\"40\"/></svg>\n```",
  },
  {
    // Round-11 (4899079494): an @font-face inside a graphic stylesheet
    // must not register into the document font set. The page text below
    // asks for the squatting family; the harness reports whether the
    // family is registered at all (document.fonts.check), and control()
    // performs the SAME registration unsanitized to prove the
    // instrumentation detects it when present.
    id: "scope-font",
    title: "round-11 — @font-face in a graphic must not register document-wide",
    markdown:
      "```svg\n<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"40\" height=\"20\"><style>@font-face{font-family:volhv-evil;src:local(\"Arial\")}text{font-family:volhv-evil}</style><text x=\"0\" y=\"14\">in</text></svg>\n```",
  },
  {
    // Round-12 7853: unwrapping @layer must keep the INNER rule live.
    // Computed fill rgb(255,165,0) proves the rule survived scoping —
    // absence of the wrapper text alone would also pass when the whole
    // layer (rule included) were dropped.
    id: "scope-layer",
    title: "round-12 — @layer inner rule still paints its own rect",
    markdown:
      "```svg\n<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"40\" height=\"20\"><style>@layer theme{rect{fill:orange}}</style><rect width=\"40\" height=\"20\"/></svg>\n```",
  },
];

declare global {
  interface Window {
    __ready: boolean;
    __run: () => Promise<unknown>;
    __control: () => Promise<unknown>;
  }
}

async function run(): Promise<unknown> {
  const suite = document.getElementById("suite")!;
  // Round-7 92: a second __run() must not read the FIRST run's cards —
  // duplicate ids made querySelector return stale sections, so a
  // transient chunk failure recovered on run two still reported run
  // one's fallback. Start from a clean suite and keep THIS run's
  // references.
  suite.replaceChildren();
  const cards = new Map<string, HTMLElement>();
  for (const f of FIXTURES) {
    const sec = document.createElement("section");
    sec.id = `fx-${f.id}`;
    const h = document.createElement("h3");
    h.textContent = f.title;
    const card = document.createElement("div");
    card.className = "card";
    sec.append(h, card);
    suite.append(sec);
    cards.set(f.id, card);
    renderMessage(card, f.markdown);
  }
  // Wait for every lazy engine chunk + hydration to settle (30 s cap).
  const t0 = Date.now();
  for (;;) {
    let pending = 0;
    for (const card of cards.values()) pending += card.querySelectorAll('[data-render-state="hydrating"]').length;
    if (pending === 0) break;
    if (Date.now() - t0 > 30000) break;
    await new Promise((s) => setTimeout(s, 250));
  }
  await new Promise((s) => setTimeout(s, 500));
  // Round-10: a bare <rect> OUTSIDE any graphic must feel none of the
  // fixture rules (UA default fill) — computed-style control for the
  // scope-isolation pair.
  const out = document.createElement("div");
  out.innerHTML = '<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10"/></svg>';
  suite.append(out);
  const outsideFill = getComputedStyle(out.querySelector("rect")!).fill;
  return FIXTURES.map((f) => {
    const card = cards.get(f.id)!;
    const svgs = card.querySelectorAll("svg").length;
    const imgs = card.querySelectorAll("img").length;
    const state = (card.firstElementChild as HTMLElement)?.dataset?.renderState ?? "?";
    // Fallback is DOM STATE, not prose (round-7 109): hydrate marks the
    // block data-render-state="fallback" and appends a .render-note for
    // EVERY refusal, whatever the reason text says — reason-word regexes
    // go stale as fast as wording changes.
    const fallback =
      card.querySelector(".render-note") !== null ||
      card.querySelector('[data-render-state="fallback"]') !== null;
    const rect = card.querySelector("rect");
    return {
      id: f.id,
      state,
      svgs,
      imgs,
      fallbackVisible: fallback,
      textLen: (card.textContent ?? "").trim().length,
      // notation-bearing structure for the katex battery
      katexSpans: card.querySelectorAll(".katex").length,
      katexSvgs: card.querySelectorAll(".katex svg").length,
      // scope isolation (round-10): real computed paint per graphic
      rectFill: rect ? getComputedStyle(rect).fill : null,
      // round-12 7853: for scope-layer, the emitted sheet must carry the
      // UNWRAPPED scoped rule and no @layer wrapper — pair with
      // rectFill (orange = the inner rule is computed-live).
      layerSheetText:
        f.id === "scope-layer" ? (card.querySelector("style")?.textContent ?? null) : undefined,
      scopeToken: card.querySelector("[data-scoped-render]")?.getAttribute("data-scoped-render") ?? null,
      outsideFill,
      // round-11: document-wide font squatting. document.fonts.check()
      // is NOT the witness — it answers "renders without download",
      // TRUE for any unregistered family. The registry itself is:
      // iteration must never contain the fixture's squatting family
      // (control() proves registration IS visible when unsanitized).
      evilFontRegistered: [...document.fonts].some((f) => (f.family ?? "").includes("volhv-evil")),
    };
  });
}

// Control: the SAME channels WITHOUT the sanitizer — proves the browser
// really would fetch (live channels), so "zero requests from the fixtures"
// is a sanitizer result, not a dead-channel artifact.
async function control(): Promise<unknown> {
  const box = document.createElement("section");
  box.id = "fx-control";
  box.innerHTML =
    '<h3>CONTROL — unsanitized, same page (must PRODUCE fetch attempts)</h3>' +
    '<img src="http://evil.invalid/ctrl.gif" alt="" width="1" height="1">' +
    '<div style="width:20px;height:20px;background-image:image-set(\'http://evil.invalid/iset.png\' 1x)"></div>' +
    '<div style="width:20px;height:20px;background-image:image(\'http://evil.invalid/iimg.png\')"></div>' +
    // SAME SURFACE as the css-svg fixture: image-set() applied to an SVG
    // <rect> through a <style> element, unsanitized. Distinct URL
    // (raster2svg) so the census attributes the leg to THIS control;
    // selector qualified to the control box so the bare rule cannot
    // repaint the fixtures (specificity is irrelevant to url loading).
    '<svg width="9" height="9"><style>#fx-control rect{background-image:image-set(\'http://evil.invalid/raster2svg.png\' 1x)}</style><rect width="9" height="9"/></svg>';
  document.body.append(box);
  await fetch("http://evil.invalid/fetch-probe").catch(() => undefined);
  // Font-registration control (round-11): the SAME @font-face shape
  // WITHOUT the sanitizer must make document.fonts.check() TRUE — so
  // the fixture-side FALSE is a sanitizer result, not a blind probe.
  // Distinct family name; own <style> in <head>, never through render.
  const face = document.createElement("style");
  face.textContent = '@font-face{font-family:volhv-ctrl;src:local("Arial")}';
  document.head.append(face);
  await document.fonts.ready;
  const ctrlFontRegistered = [...document.fonts].some((f) => (f.family ?? "").includes("volhv-ctrl"));
  await new Promise((s) => setTimeout(s, 1200));
  return { injected: true, ctrlFontRegistered };
}

window.__ready = true;
window.__run = run;
window.__control = control;
