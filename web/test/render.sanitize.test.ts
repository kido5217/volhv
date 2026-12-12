// Task 2.1 — sanitization core. The adversarial fixture set from the task
// text: executable traces, the three content-empty svg shapes (pinning D2's
// content-emptiness triggers, RECURSIVE and whitespace-blind), the egress
// channel set (probed open on bare dompurify 3.5.1 profiles), and the
// positive controls that must survive untouched.

// @vitest-environment jsdom
import katex from "katex";
import { describe, expect, test, vi } from "vitest";
import { sanitizeHtml, sanitizeSvg } from "../src/render/sanitize";
import { isContentEmpty } from "../src/render/emptiness";
import { pipelineToHtml } from "../src/render/pipeline";

function parse(html: string): Element {
  const host = document.createElement("div");
  host.innerHTML = html;
  const first = host.firstElementChild;
  if (first === null) throw new Error("fixture sanitized to nothing — expected an element");
  return first;
}

/** Walk the sanitized DOM: no event-handler attribute, no javascript: URI,
 * no absolute/protocol-relative URL anywhere a browser could fetch it from
 * (attribute values + CSS text), no script element. Anchor hrefs in
 * htmlProfile output are exempted by the caller passing `allowAnchors`. */
function assertInert(clean: string, opts: { allowAnchors?: boolean } = {}): void {
  const host = document.createElement("div");
  host.innerHTML = clean;
  for (const el of Array.from(host.querySelectorAll("*"))) {
    expect(el.tagName.toUpperCase()).not.toBe("SCRIPT");
    for (const attr of Array.from(el.attributes)) {
      const name = attr.name.toLowerCase();
      expect(name.startsWith("on")).toBe(false);
      expect(name).not.toBe("javascript");
      const value = attr.value;
      if (/^\s*javascript\s*:/i.test(value)) throw new Error(`javascript: URI survived on ${name}`);
      const exempt =
        (opts.allowAnchors === true && el.tagName === "A" && name === "href") ||
        name === "xmlns" ||
        name.startsWith("xmlns:") ||
        // data: targets and relative/# refs are allowed survivors; scan for
        // the FETCHABLE shapes only.
        /^(?:data:|#|\/(?!\/)|[^:/?#]*$)/i.test(value.trim());
      if (exempt) continue;
      const fetchable = value.match(/https?:\/\/|\/\/[a-z0-9-]+(?:\.[a-z0-9-]+)+/i);
      expect(fetchable, `attribute ${name}="${value}" on <${el.tagName.toLowerCase()}>`).toBeNull();
    }
    if (el.tagName.toUpperCase() === "STYLE") {
      const css = el.textContent ?? "";
      expect(css).not.toMatch(/https?:\/\//i);
      expect(css).not.toMatch(/\/\/[a-z0-9-]+(?:\.[a-z0-9-]+)+/i);
    }
  }
}

describe("executable trace is stripped (both profiles)", () => {
  test("script tag in html: element gone, text flattened, nothing executed", () => {
    const w = window as unknown as Record<string, unknown>;
    const clean = sanitizeHtml("<p>hi</p><script>window.__pwn1=1</script>");
    assertInert(clean, { allowAnchors: true });
    expect(clean).not.toContain("<script");
    const host = document.createElement("div");
    host.innerHTML = clean;
    expect(host.querySelector("script")).toBeNull();
    expect(host.textContent).toContain("hi");
    expect(w.__pwn1).toBeUndefined();
  });

  test("img onerror: handler dropped, data: src survives", () => {
    const w = window as unknown as Record<string, unknown>;
    const clean = sanitizeHtml('<img src="data:image/png;base64,AAA" alt="d" onerror="window.__pwn2=1">');
    assertInert(clean, { allowAnchors: true });
    const img = parse(clean);
    expect(img.getAttribute("onerror")).toBeNull();
    expect(img.getAttribute("src")).toBe("data:image/png;base64,AAA");
    expect(w.__pwn2).toBeUndefined();
  });

  test("SVG script + javascript: href dropped under svgProfile", () => {
    const clean = sanitizeSvg(
      '<svg xmlns="http://www.w3.org/2000/svg"><script>window.__pwn3=1</script>' +
        '<a href="javascript:window.__pwn3=1"><text>x</text></a></svg>',
    );
    assertInert(clean);
    expect(clean).not.toContain("__pwn3");
    const host = document.createElement("div");
    host.innerHTML = clean;
    expect(host.querySelector("script")).toBeNull();
    expect((window as unknown as Record<string, unknown>).__pwn3).toBeUndefined();
  });

  test("MathML mutation probe: foreign namespace gone under htmlProfile", () => {
    const clean = sanitizeHtml(
      '<p><math><mtext><table><mglyph><style><!--</style><img src=x onerror="window.__pwn4=1">',
    );
    assertInert(clean, { allowAnchors: true });
    const host = document.createElement("div");
    host.innerHTML = clean;
    expect(host.querySelector("math, mtext, mglyph")).toBeNull();
    expect(host.querySelector("[onerror]")).toBeNull();
    expect((window as unknown as Record<string, unknown>).__pwn4).toBeUndefined();
  });

  test("MathML never enters the svgProfile surface either", () => {
    const clean = sanitizeSvg('<svg><math><mtext>t</mtext></math><rect width="9" height="9"/></svg>');
    assertInert(clean);
    const host = document.createElement("div");
    host.innerHTML = clean;
    expect(host.querySelector("math, mtext")).toBeNull();
    expect(host.querySelector("rect")).not.toBeNull();
  });

  test("<embed>/<object> controls: gone under BOTH profiles", () => {
    const probe = '<embed src="//evil.example/e.swf"><object data="http://evil.example/o"></object>';
    for (const clean of [sanitizeHtml(probe), sanitizeSvg(probe)]) {
      const host = document.createElement("div");
      host.innerHTML = clean;
      expect(host.querySelector("embed, object")).toBeNull();
      expect(clean).not.toContain("evil.example");
    }
  });
});

describe("the three content-empty svg shapes (D2 triggers)", () => {
  // Shape 1 — rootless and content-free: byte-empty after sanitize (probed).
  test("rootless content-free fragment is byte-empty", () => {
    expect(sanitizeSvg("<script>evil()</script>")).toBe("");
    expect(sanitizeSvg("<foreignObject><b>hi</b></foreignObject>")).toBe("");
  });

  // Shape 2 — root-wrapped forbidden children always leave the root (probed);
  // the trigger is content-emptiness, never byte-emptiness alone.
  test("root-wrapped foreignObject / animate-family / set-only fences", () => {
    const shapes = [
      "<svg><foreignObject><b>hi</b></foreignObject></svg>",
      '<svg><animate attributeName="href" begin="0s" dur="1s" to="http://evil.example/e"/></svg>',
      '<svg><set attributeName="fill" to="red" begin="0s"/></svg>',
    ];
    for (const src of shapes) {
      const clean = sanitizeSvg(src);
      expect(clean).not.toContain("evil.example");
      expect(clean).toMatch(/^<svg>\s*<\/svg>$/); // root survives, children pruned
      expect(isContentEmpty(parse(clean))).toBe(true);
    }
  });

  test("nested indented foreignObject fence: whitespace residue does NOT count", () => {
    // Written as a model emits it — indented across lines. Probed residue on
    // dompurify 3.5.1: "<svg>\n  <g>\n    \n  </g>\n</svg>".
    const fence =
      "<svg>\n  <g>\n    <foreignObject><div>x</div></foreignObject>\n  </g>\n</svg>";
    const clean = sanitizeSvg(fence);
    // RECURSIVE emptiness: the <g> survives but is wholly unpaintable, and
    // the whitespace inside it must not count as text.
    expect(clean).toMatch(/^<svg>\s*<g>[\s]*<\/g>\s*<\/svg>$/);
    expect(clean.trim()).not.toBe(""); // NOT byte-empty — the trigger is content-emptiness
    expect(isContentEmpty(parse(clean))).toBe(true);
  });

  // Shape 3 — the URL-emptied remnant.
  test("hook-stripped <image> leaves no URL and paints nothing", () => {
    const clean = sanitizeSvg('<svg><image href="http://evil.example/x.png"/></svg>');
    expect(clean).not.toContain("evil.example");
    expect(isContentEmpty(parse(clean))).toBe(true);
  });

  test("stripped husk: use targets a g whose children were pruned", () => {
    const clean = sanitizeSvg(
      '<svg><defs><g id="i"><foreignObject><b>hi</b></foreignObject></g>\n</defs>' +
        '<use href="#i"/></svg>',
    );
    assertInert(clean);
    // Target survives as a husk (defs/g remain), yet resolves unpaintable.
    const root = parse(clean);
    expect(root.querySelector("#i")).not.toBeNull();
    expect(isContentEmpty(root)).toBe(true);
  });

  test("mutually-referential use cycle: termination, paints nothing", () => {
    const clean = sanitizeSvg(
      '<svg><g id="a"><use href="#b"/></g><g id="b"><use href="#a"/></g><use href="#a"/></svg>',
    );
    expect(isContentEmpty(parse(clean))).toBe(true);
  });

  test("dangling use href is empty", () => {
    expect(isContentEmpty(parse("<svg><use href=\"#nowhere\"/></svg>"))).toBe(true);
  });

  test("a dangling textPath renders nothing — its text does not count", () => {
    const src = '<svg><text><textPath href="#nope">abc</textPath></text></svg>';
    expect(isContentEmpty(parse(src))).toBe(true);
  });
});

describe("the emptiness predicate does not false-trigger", () => {
  test("text-free shape-only graphic is a whole render", () => {
    expect(isContentEmpty(parse("<svg><path d=\"M0 0 L10 10\"/>"))).toBe(false);
    expect(isContentEmpty(parse("<svg><path d=\"M0 0 L10 10\"/></svg>"))).toBe(false);
  });

  test("two live use refs to one paintable symbol both count", () => {
    const src =
      '<svg><defs><symbol id="icon"><path d="M0 0h8v8z"/></symbol></defs>' +
      '<g class="one"><use href="#icon"/></g><g class="two"><use href="#icon"/></g></svg>';
    const root = parse(src);
    // Each chain alone: neither sibling's walk may empty the other.
    expect(isContentEmpty(root.querySelector(".one")!)).toBe(false);
    expect(isContentEmpty(root.querySelector(".two")!)).toBe(false);
    expect(isContentEmpty(root)).toBe(false);
  });

  test("surviving text counts (title/desc settled edge: content-full)", () => {
    expect(isContentEmpty(parse("<svg><title>circle</title></svg>"))).toBe(false);
  });

  test("data: image counts as paintable", () => {
    expect(isContentEmpty(parse('<svg><image href="data:image/png;base64,AAA"/></svg>'))).toBe(false);
  });

  test("style text is not rendered text", () => {
    expect(isContentEmpty(parse("<svg><style>.a{fill:red}</style></svg>"))).toBe(true);
  });
});

describe("egress channels closed (probed open on the bare profiles)", () => {
  test("CSS @import url(http://…) in an svg <style>", () => {
    const clean = sanitizeSvg(
      '<svg><style>@import url(http://evil.example/x.css);</style><rect width="9" height="9"/></svg>',
    );
    expect(clean).not.toContain("evil.example");
    expect(clean).not.toMatch(/@import/i);
    expect(parse(clean).querySelector("rect")).not.toBeNull();
    assertInert(clean);
  });

  test("style-attribute url(): both profiles", () => {
    const s = sanitizeSvg('<svg><rect style="background-image:url(http://evil.example/a.png)" width="9" height="9"/></svg>');
    expect(s).not.toContain("evil.example");
    const h = sanitizeHtml('<p style="background:url(\'//evil.example/b.png\')">t</p>');
    expect(h).not.toContain("evil.example");
    expect(h).toContain(">t</p>");
    assertInert(s);
    assertInert(h, { allowAnchors: true });
  });

  test("paint-attribute url(): fill stripped, graphic survives", () => {
    const clean = sanitizeSvg('<svg><rect fill="url(http://evil.example/#g)" width="9" height="9"/></svg>');
    expect(clean).not.toContain("evil.example");
    expect(parse(clean).querySelector("rect")).not.toBeNull();
    assertInert(clean);
  });

  test("<set> SMIL targeting a URL", () => {
    const clean = sanitizeSvg(
      '<svg><set attributeName="href" to="http://evil.example" begin="0s"/><text>t</text></svg>',
    );
    expect(clean).not.toContain("evil.example");
    const host = document.createElement("div");
    host.innerHTML = clean;
    expect(host.querySelector("set")).toBeNull();
    expect(host.textContent).toContain("t");
  });

  test("svg <a href> absolute is dropped (the html-anchor exception is html-only)", () => {
    const clean = sanitizeSvg('<svg><a href="http://evil.example"><text>t</text></a></svg>');
    expect(clean).not.toContain("evil.example");
    const host = document.createElement("div");
    host.innerHTML = clean;
    const a = host.querySelector("a");
    expect(a?.getAttribute("href")).toBeNull();
    expect(host.textContent).toContain("t");
  });

  test("svg <image href> absolute stripped, element stands", () => {
    const clean = sanitizeSvg('<svg><image href="http://evil.example/x.png" width="9" height="9"/></svg>');
    expect(clean).not.toContain("evil.example");
    const img = parse(clean).querySelector("image");
    expect(img).not.toBeNull();
    expect(img!.getAttribute("href")).toBeNull();
    expect(img!.getAttribute("xlink:href")).toBeNull();
  });

  test("markdown img with absolute src: src gone, alt text stands", () => {
    const clean = sanitizeHtml('<p><img src="http://evil.example/p.png" alt="x"></p>');
    expect(clean).not.toContain("evil.example");
    const img = parse(clean).querySelector("img");
    expect(img).not.toBeNull();
    expect(img!.getAttribute("src")).toBeNull();
    expect(img!.getAttribute("alt")).toBe("x");
  });

  test("protocol-relative src stripped", () => {
    const clean = sanitizeHtml('<img src="//evil.example/p.png" alt="p">');
    expect(clean).not.toContain("evil.example");
  });

  test("srcset: absolute candidate dropped, data: candidate survives", () => {
    const clean = sanitizeHtml(
      '<img srcset="http://evil.example/a.png 1x, data:image/gif;base64,R0lGOD 2x" alt="s">',
    );
    expect(clean).not.toContain("evil.example");
    const img = parse(clean);
    expect(img.tagName.toUpperCase()).toBe("IMG");
    expect(img.getAttribute("srcset")).toContain("data:image/gif;base64,R0lGOD");
    expect(img.getAttribute("srcset")).toContain("2x");
  });

  test("meta refresh content is stripped", () => {
    const clean = sanitizeHtml('<meta http-equiv="refresh" content="0;url=http://evil.example">');
    expect(clean).not.toContain("evil.example");
  });
});

describe("positive controls survive untouched", () => {
  test("htmlProfile anchor keeps an absolute href; javascript: still dies", () => {
    const keep = sanitizeHtml('<a href="https://example.org/page">go</a>');
    expect(keep).toContain('href="https://example.org/page"');
    const die = sanitizeHtml('<a href="javascript:alert(1)">go</a>');
    expect(die).not.toContain("javascript:");
  });

  test("data: img survives", () => {
    const clean = sanitizeHtml('<img src="data:image/png;base64,AAA" alt="d">');
    expect(clean).toContain("data:image/png;base64,AAA");
  });

  test("#fragment refs survive in both profiles", () => {
    const svg = sanitizeSvg('<svg><defs><linearGradient id="g"><stop offset="0"/></linearGradient></defs><use href="#g" fill="url(#g)"/></svg>');
    expect(svg).toContain('href="#g"');
    expect(svg).toContain("url(#g)");
    const html = sanitizeHtml('<a href="#sec">jump</a>');
    expect(html).toContain('href="#sec"');
  });

  test("xmlns (namespace constants) survive the URL scrub", () => {
    const svg = sanitizeSvg(
      '<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink"><path d="M0 0"/></svg>',
    );
    expect(svg).toContain('xmlns="http://www.w3.org/2000/svg"');
    expect(svg).toContain("xlink");
    expect(svg).toContain("http://www.w3.org/1999/xlink");
  });

  test("relative same-origin src survives", () => {
    const clean = sanitizeHtml('<img src="/local/x.png" alt="l">');
    expect(clean).toContain('src="/local/x.png"');
  });

  test("benign svg renders whole through the full gate", () => {
    const src = '<svg xmlns="http://www.w3.org/2000/svg"><g><circle cx="5" cy="5" r="4" fill="red"/><text x="0" y="9">hi</text></g></svg>';
    const clean = sanitizeSvg(src);
    const root = parse(clean);
    expect(root.querySelectorAll("circle, text").length).toBe(2);
    expect(isContentEmpty(root)).toBe(false);
  });
});

describe("CodeRabbit round fixes: URL normalization, escapes, KaTeX notation", () => {
  test("protocol-relative URL with a DOTLESS host is stripped (7716)", () => {
    expect(sanitizeHtml('<img src="//intranet/p.png">')).not.toContain("intranet");
    expect(sanitizeHtml('<embed src="//intranet/x">')).not.toContain("intranet");
    // htmlProfile anchor exception stays as designed: activation is a user
    // gesture, kept for dotted AND dotless hosts (spec posture).
    expect(sanitizeHtml('<a href="//intranet/p">x</a>')).toContain('href="//intranet/p"');
    // positive controls: same-origin relative paths keep working
    expect(sanitizeHtml('<img src="/local/x.png" alt="l">')).toContain('src="/local/x.png"');
  });

  test("ASCII tabs inside a URL cannot smuggle it past the check (7729)", () => {
    // URL parsers remove tabs/newlines ANYWHERE before resolving: the
    // detector must see what the parser resolves.
    const smuggled = sanitizeSvg('<svg><image href="https://ea\x09vil.invalid/p" width="9" height="9"/></svg>');
    expect(smuggled).not.toMatch(/vil\.invalid/);
    expect(smuggled).not.toMatch(/https?:/);
    // a fragment paint reference still survives (positive control)
    expect(sanitizeSvg('<svg><rect width="9" height="9" fill="url(#p)"/></svg>')).toContain('fill="url(#p)"');
  });

  test("CSS ident escapes cannot smuggle a url() scheme (7722)", () => {
    // \\68 ttp:// is http:// to any CSS parser (and jsdom's style sheet
    // proves the parse decodes it); the scrub is literal-side, so
    // detection decodes first.
    const esc = sanitizeSvg('<svg><rect width="9" height="9" style="background-image:url(\\68 ttp://evil.example/x)"/></svg>');
    expect(esc).not.toMatch(/evil\.example/);
    // case 2: escaped colon
    const esc2 = sanitizeSvg('<svg><rect width="9" height="9" style="background-image:url(http\\3a //evil.example/y)"/></svg>');
    expect(esc2).not.toMatch(/evil\.example/);
    // positive control: escaped FRAGMENT reference survives
    const frag = sanitizeSvg('<svg><rect width="9" height="9" fill="url(#\x32 3)"/></svg>');
    expect(frag).toMatch(/url\(#/);
  });

  test("KaTeX radical/arrow notation survives the html profile (7705)", () => {
    // The pipeline-sanitized shape of \\sqrt{x}: an inline <svg><path d>.
    // Under the old html-only profile these were stripped SILENTLY.
    const katexMarkup =
      '<span class="katex"><span class="mord sqrt"><svg class="svg-align" viewBox="0 0 3 1" preserveAspectRatio="none" xmlns="http://www.w3.org/2000/svg" width="0.833em" height="1em"><path class="hide-tail" d="M95 63l-4 4c-30 27-51 57-64 90l-4-2C36 124 66 92 95 63z"></path></svg>x</span></span>';
    const clean = sanitizeHtml(katexMarkup);
    expect(clean).toContain("<svg");
    expect(clean).toContain("<path");
    expect(clean).toContain('d="M95 63');
  });

  test("KaTeX notation inventory survives whole — 16 notations, zero silent drops (7705 round-5/6)", () => {
    // The thread's verification ask is WHOLENESS, not one formula: for a
    // battery of radical/arrow/hat/brace/matrix notations, EVERY svg tag,
    // attribute NAME AND VALUE, element COUNT, and the text content must
    // survive the html profile (round-6 correction: the round-5 pin
    // compared NAME sets only - a value drop or a dropped duplicate
    // element was invisible to it). Includes the two formulas named in
    // the thread (overrightarrow, widehat) verbatim.
    const FORMULAS = [
      "\\sqrt{x}", "\\overrightarrow{AB}", "\\widehat{ABC}", "\\sqrt[3]{x}", "x \\rightarrow y", "x \\xrightarrow{f} y",
      "\\hat{a}", "\\vec{v}", "\\overline{b}", "\\overbrace{a+b}^{c}",
      "\\underbrace{a}_{b}", "\\frac{a}{b}", "\\sum_{i=1}^{n} i",
      "\\begin{matrix}a&b\\\\c&d\\end{matrix}", "a \\ne b \\le c \\in D",
      "\\left( \\frac{x}{y} \\right)",
    ];
    const inventory = (html: string): string[] => {
      const host = document.createElement("div");
      host.innerHTML = html;
      const inv: string[] = [];
      for (const el of Array.from(host.querySelectorAll("svg, svg *"))) {
        inv.push(`tag:${el.tagName.toLowerCase()}`);
        for (const a2 of Array.from(el.attributes)) {
          inv.push(`${el.tagName.toLowerCase()}@${a2.name}=${a2.value}`);
        }
      }
      return inv.sort();
    };
    const text = (html: string) => {
      const host = document.createElement("div");
      host.innerHTML = html;
      return (host.textContent ?? "").replace(/\s+/g, " ").trim();
    };
    for (const f of FORMULAS) {
      const raw = katex.renderToString(f, {
        output: "html",
        throwOnError: false,
        strict: false,
      });
      const clean = sanitizeHtml(raw);
      const rawInv = inventory(raw);
      const cleanInv = inventory(clean);
      // Multiset equality both directions: no dropped or ADDED entry,
      // and equal totals (a dropped duplicate element shifts counts).
      expect({ f, lost: rawInv.filter((e) => !cleanInv.includes(e)) }, f).toEqual({ f, lost: [] });
      expect({ f, added: cleanInv.filter((e) => !rawInv.includes(e)) }, f).toEqual({ f, added: [] });
      expect(cleanInv.length, f).toBe(rawInv.length);
      // Text parity (whitespace-collapsed: sanitization re-serializes).
      expect(text(clean), f).toBe(text(raw));
    }
  });

  test("\\includegraphics mints no img: trust stays off at both layers (669 round-5)", () => {
    // The engine bundles build KaTeX's Img atom via
    // document.createElement("img") — the ONLY way that atom is reachable
    // is \\includegraphics, which KaTeX refuses unless trust:true. The
    // shipped config never sets trust, at the direct call AND through the
    // pipeline; the output is the red error text, no img, no egress.
    const raw = katex.renderToString("\\includegraphics{http://evil.invalid/x}", {
      output: "html",
      throwOnError: false,
      strict: false,
    });
    expect(raw).not.toContain("<img");
    const through = pipelineToHtml("$$\\includegraphics{http://evil.invalid/x}$$");
    expect(through).not.toContain("<img");
    expect(through).not.toContain("evil.invalid");
  });

  test("the widened html profile still strips every svg egress vector", () => {
    // raw <svg> in MODEL text is inert anyway (block html is dropped by
    // the bridge); at the profile level the forbidden vectors die:
    for (const v of ["foreignObject", "animate", "set", "embed", "object", "script"]) {
      expect(sanitizeHtml(`<svg><${v}></${v}><rect width="9" height="9"/></svg>`), v).not.toContain(v);
    }
    // <use> is NOT re-admitted under the html profile (KaTeX emits none):
    expect(sanitizeHtml('<svg><use href="#i"/><rect width="9" height="9"/></svg>')).not.toContain("use");
    // and the svgProfile's own <use> survival is untouched (regression)
    expect(sanitizeSvg('<svg><use href="#i"/></svg>')).toContain("<use");
  });
});

describe("emptiness work budget (CodeRabbit 7630)", () => {
  test("recursive use fan-out throws the budget error, not a freeze", () => {
    // n_k references n_(k-1) TWICE: chain-scoped cycle detection cannot
    // bound the re-walk (2^20 steps measured pre-fix at depth 20).
    const parts: string[] = [];
    for (let i = 0; i < 20; i++)
      parts.push(`<g id="n${i}">${i === 0 ? "" : `<use href="#n${i - 1}"/><use href="#n${i - 1}"/>`}</g>`);
    const host = document.createElement("div");
    host.innerHTML = `<svg xmlns="http://www.w3.org/2000/svg">${parts.join("")}<use href="#n19"/></svg>`;
    expect(() => isContentEmpty(host.firstElementChild!)).toThrow(/budget/);
  });

  test("insertGraphic turns budget exhaustion into the visible fallback", async () => {
    const { insertGraphic } = await import("../src/render/graphic");
    const parts: string[] = [];
    for (let i = 0; i < 20; i++)
      parts.push(`<g id="n${i}">${i === 0 ? "" : `<use href="#n${i - 1}"/><use href="#n${i - 1}"/>`}</g>`);
    const el = document.createElement("div");
    expect(() =>
      insertGraphic(el, `<svg xmlns="http://www.w3.org/2000/svg">${parts.join("")}<use href="#n19"/></svg>`),
    ).toThrow(/too complex/);
    expect(el.childElementCount).toBe(0); // nothing blank inserted
  });

  test("ordinary repeated use of a paintable symbol stays well under budget", () => {
    const src =
      '<svg xmlns="http://www.w3.org/2000/svg"><defs><symbol id="s"><circle cx="2" cy="2" r="2"/></symbol></defs>' +
      Array.from({ length: 200 }, () => '<use href="#s" x="0"/>').join("") +
      "</svg>";
    const root = parse(src);
    expect(isContentEmpty(root)).toBe(false);
  });
});

describe("CodeRabbit round-2: backslash authorities, string-form CSS images, bounded scan", () => {
  test("backslash-form protocol-relative targets are scrubbed (7656/F5)", () => {
    const svg = (href: string) =>
      `<svg xmlns="http://www.w3.org/2000/svg"><rect width="9" height="9"/><image href="${href}" width="9" height="9"/></svg>`;
    expect(sanitizeSvg(svg("/\\evil.invalid/p.png"))).not.toContain("evil.invalid");
    expect(sanitizeSvg(svg("\\/evil.invalid/x"))).not.toContain("evil.invalid");
    expect(sanitizeSvg(svg("\\\\evil.invalid/x"))).not.toContain("evil.invalid");
    // WHATWG parity control — these DO resolve off-origin, exactly like the
    // scrubbed forms resolve https://evil.invalid/... on Node's URL parser.
    // Positive control: a plain relative path never matches.
    expect(sanitizeSvg(svg("local/p.png"))).toContain("local/p.png");
    // The documented anchor exception is untouched by the fold.
    expect(sanitizeHtml('<a href="/\\docs/x">t</a>')).toContain("href");
  });

  test("image-set()/cross-fade() string URLs are dropped, local layers kept (7661/F7)", () => {
    const evil = sanitizeHtml(
      `<span style="background-image:image-set('https://evil.invalid/c.png' 1x)">x</span>`,
    );
    expect(evil).not.toContain("evil.invalid");
    const sib = sanitizeHtml(
      `<span style='color:red;background-image:-webkit-image-set("https://evil.invalid/c.png" 1x);font-weight:bold'>x</span>`,
    );
    expect(sib).not.toContain("evil.invalid");
    expect(sib).toContain("color:red");
    expect(sib).toContain("font-weight:bold");
    const cf = sanitizeHtml(
      `<span style="background-image:cross-fade(url(https://evil.invalid/x) 50%, #fff)">x</span>`,
    );
    expect(cf).not.toContain("evil.invalid");
    const local = sanitizeHtml(
      `<span style="background-image:image-set('a.png' 1x, 'b.png' 2x)">x</span>`,
    );
    expect(local).toContain("image-set");
    expect(local).toContain("a.png");
    // The <style> ELEMENT text route takes the same scrub (svg fences):
    const styleEl = sanitizeSvg(
      `<svg xmlns="http://www.w3.org/2000/svg"><style>body{background-image:image-set("https://evil.invalid/b.png" 1x)}</style><rect width="9" height="9"/></svg>`,
    );
    expect(styleEl).not.toContain("evil.invalid");
    // data: and fragment layers stay legal (positive controls).
    const frag = sanitizeHtml(`<span style="background-image:image-set(url(#mask) 1x)">x</span>`);
    expect(frag).toContain("#mask");
  });

  test("image() string egress is the same construct (575 round-5)", () => {
    // CSS Images 4 image() takes a QUOTED string url; the round-2 construct
    // set covered image-set()/cross-fade() and missed it (probe on the
    // fixed tree: `image("http://evil.invalid/x.png")` survives only
    // because this scrub now names the function).
    const evil = sanitizeHtml(
      `<span style="background-image:image(&quot;http://evil.invalid/x.png&quot;)">x</span>`,
    );
    expect(evil).not.toContain("evil.invalid");
    const sib = sanitizeHtml(
      `<span style="color:red;background-image:image('https://evil.invalid/x.png' rgb(0 0 0 / 0.5));font-weight:bold">x</span>`,
    );
    expect(sib).not.toContain("evil.invalid");
    expect(sib).toContain("color:red");
    expect(sib).toContain("font-weight:bold");
    const styleEl = sanitizeSvg(
      `<svg xmlns="http://www.w3.org/2000/svg"><style>body{background:image("https://evil.invalid/y.png")}</style><rect width="9" height="9"/></svg>`,
    );
    expect(styleEl).not.toContain("evil.invalid");
    // Positive controls: local strings and fragment layers survive, and
    // property-name look-alikes are not collateral of the new needle.
    const local = sanitizeHtml(
      `<span style="background-image:image(&quot;/local.png&quot; red)">x</span>`,
    );
    expect(local).toContain("/local.png");
    const masky = sanitizeHtml(`<span style="mask-image:url(#m)">x</span>`);
    expect(masky).toContain("#m");
  });

  test("escaped @import and escaped-paren url( are the same constructs (722 round-5)", () => {
    // `\40 ` decodes to `@` and `\28 `/`\29 ` to the parens: to the CSS
    // parser these are plain @import/url — discovery runs on the decoded
    // text, so the external urls die while the decoded-name claim of the
    // thread holds for the LOCAL forms too.
    const imp = sanitizeHtml(
      '<p style="background:\\40 import(&quot;http://evil.invalid/a.css&quot;)">t</p>',
    );
    expect(imp).not.toContain("evil.invalid");
    const up = sanitizeHtml(
      '<p style="background:url\\28 &quot;http://evil.invalid/b.png&quot;\\29 ">t</p>',
    );
    expect(up).not.toContain("evil.invalid");
    const upLocal = sanitizeHtml('<p style="background:url\\28 &quot;/local.png&quot;\\29 ">t</p>');
    expect(upLocal).toContain("/local.png");
  });

  test("unterminated url( repetition stays linear; over-budget CSS fail-closes (7662/F6)", () => {
    const n = Math.floor((32 * 1024) / 4);
    const style = "background-image:" + "url(".repeat(n) + "}";
    const t0 = performance.now();
    sanitizeHtml(`<span style="${style}">x</span>`);
    const ms = performance.now() - t0;
    expect(ms).toBeLessThan(200); // pre-fix: 492 ms at 32 KB (probe-measured)
    // A single unterminated quoted token beyond the scan budget drops the
    // whole value (fail closed): no real icon sheet scans 400k steps.
    const huge = "background-image:url('" + "x".repeat(500_000);
    const clean = sanitizeHtml(`<span style="${huge}">x</span>`);
    expect(clean).not.toContain("background-image");
    const styleEl = sanitizeSvg(
      `<svg xmlns="http://www.w3.org/2000/svg"><style>a{background-image:${"url(".repeat(n)}}}</style><rect width="9" height="9"/></svg>`,
    );
    expect(styleEl).not.toContain("evil"); // untouched linear path carries no URL
  });
});

describe("CodeRabbit round-3: percent authorities, escaped function names, closed-token linearity", () => {
  test("percent-encoded backslash authority is rejected; same-origin % paths survive (7655)", () => {
    // `/\%65vil.invalid/x` resolves to https://evil.invalid/x (WHATWG host
    // percent-decode, probe-pinned) yet no textual `//`+alnum matches.
    const hostile = sanitizeSvg(
      `<svg xmlns="http://www.w3.org/2000/svg"><image href="/\\%65vil.invalid/x" width="9" height="9"/><rect width="9" height="9"/></svg>`,
    );
    expect(hostile.toLowerCase()).not.toContain("vil.invalid");
    // Positive controls: same-origin paths whose percents decode without
    // forming an authority must NOT be collateral damage.
    const keep1 = sanitizeSvg(
      `<svg xmlns="http://www.w3.org/2000/svg"><image href="/%41bc/x" width="9" height="9"/><rect width="9" height="9"/></svg>`,
    );
    expect(keep1).toContain("/%41bc/x");
    const keep2 = sanitizeSvg(
      `<svg xmlns="http://www.w3.org/2000/svg"><image href="local/%2F%2Fnot-a-host" width="9" height="9"/><rect width="9" height="9"/></svg>`,
    );
    expect(keep2).toContain("%2F%2F");
    // Their explicit ask: the html-anchor exception PRESERVED — an anchor
    // keeps its href (activation is a user gesture; accepted posture,
    // module header). Only javascript: is cut on anchors.
    expect(sanitizeHtml(`<a href="/\\%65vil.invalid/x">x</a>`)).toContain("href=");
    expect(sanitizeHtml(`<a href="javascript:alert(1)">x</a>`)).not.toContain("href=");
  });

  test("escaped function name image-\\73 et( is the same construct (7657)", () => {
    // (Attribute fixtures carry &quot;: a value with raw embedded quotes
    // ends at the quote in HTML parsing itself. <style> ELEMENT text is
    // rawtext — raw quotes there ride through to the scrubber whole,
    // exactly like engine-serialized SVG style content.)
    const css = `body{background-image:image-\\73 et("https://evil.invalid/p.png" 1x)}`;
    const styleEl = sanitizeSvg(
      `<svg xmlns="http://www.w3.org/2000/svg"><style>${css}</style><rect width="9" height="9"/></svg>`,
    );
    expect(styleEl).not.toContain("evil.invalid");
    const attr = sanitizeHtml(
      `<span style="background-image:image-\\73 et(&quot;https://evil.invalid/q.png&quot; 1x)">x</span>`,
    );
    expect(attr).not.toContain("evil.invalid");
    // The escaped NAME alone (no fetchable target) is no reason to drop:
    const benign = sanitizeHtml(
      `<span style="background-image:image-\\73 et(&quot;/local.png&quot; 1x)">x</span>`,
    );
    expect(benign).toContain("/local.png");
    expect(benign).toContain("image-\\73 et(");
  });

  test("repeated CLOSED url(#x) tokens scan linearly, not per-suffix (round-3 F6)", () => {
    // Pre-fix this shape was never budget-tripped (every token resolves)
    // yet cost a fresh lowercase+search of the shrinking suffix per
    // token: 1.23 s measured at 149 KiB.
    const style = "background-image:" + "url(#x)".repeat(21_845); // ~149 KiB
    const t0 = performance.now();
    const out = sanitizeHtml(`<span style="${style}">x</span>`);
    const ms = performance.now() - t0;
    expect(out).toContain("#x"); // value survives whole — nothing hostile
    expect(ms).toBeLessThan(150);
  });
});

describe("CodeRabbit round-4: astral map alignment, search caching, CSS-escape fragment", () => {
  test("escaped supplementary chars keep decoded indices aligned to source offsets (575)", () => {
    // Each `\1f600` escape decodes to a surrogate PAIR: the old map held
    // ONE entry per pair while `low` grew by two UTF-16 units, so every
    // construct after 60 such escapes resolved 60 slots early — the cut
    // boundaries ran into the wrong declarations. The reviewer's fixture:
    const css =
      "body{--x:" + String.raw`\1f600 `.repeat(60) +
      ';background-image:image-\\73 et("https://evil.invalid/p.png" 1x)' +
      ";color:red;--pad:" + "a".repeat(200) + "}";
    // The model-stylesheet surface is the SVG profile (the HTML profile
    // drops <style> wholesale — fail-closed there, so the alignment is
    // unobservable through it).
    const out = sanitizeSvg(
      `<svg xmlns="http://www.w3.org/2000/svg"><style>${css}</style><rect width="9" height="9"/></svg>`,
    );
    expect(out).not.toContain("evil.invalid");
    // Alignment is PROVEN by precision: only the hostile declaration is
    // cut. Pre-fix the boundary shift swallowed neighboring declarations
    // along with the URL (over-cut through the custom property).
    expect(out).toContain("--x:");
    expect(out).toContain("color:red");
    expect(out).toContain("--pad:");
  });

  test("repeated url tokens FOLLOWED by another construct: the search is cached and budget-charged (571)", () => {
    // The round-3 absent-memo only covered constructs that are ABSENT.
    // Here every iteration re-scan-found the SAME later `@import`
    // (reviewer's independent model: 53 ms at 32k tokens, unbudgeted).
    // The cached hit is charged per iteration, so the sweep stays linear
    // AND paid. (A URL-less `@import x;` is kept by design — no fetch
    // target — so the fixture ends with a FETCHABLE one and asserts its
    // removal too.)
    const css =
      "background-image:" + "url(#x)".repeat(32_768) + ';@import &quot;https://evil.invalid/x.css&quot;;';
    // &quot; not raw quotes (round-7 724): a raw `"` closes the style
    // ATTRIBUTE at `@import `, so the URL never reaches the CSS scrubber
    // and the absence assertion would only prove DOMPurify dropped the
    // malformed residue attribute.
    const t0 = performance.now();
    const out = sanitizeHtml(`<span style="${css}">x</span>`);
    const ms = performance.now() - t0;
    expect(out).not.toContain("evil.invalid");
    expect(out).toContain("#x"); // benign tokens survive whole
    expect(ms).toBeLessThan(150);
  });

  test("a CSS-escaped FRAGMENT url(#\\32 3) is a fragment and survives (7722 ask)", () => {
    // CSS `\32 ` is a digit: the decoded target is `#23` — same-origin
    // paint reference, must not be collateral of the escape scanner.
    const out = sanitizeSvg(
      `<svg xmlns="http://www.w3.org/2000/svg"><rect width="9" height="9" fill="url(#\\32 3)"/></svg>`,
    );
    expect(out).toContain("url(#\\32 3)");
  });

  test("the reviewer's escaped url literal on both style surfaces is scrubbed (7722 literal)", () => {
    const rect = sanitizeSvg(
      `<svg xmlns="http://www.w3.org/2000/svg"><rect width="9" height="9" style="background-image:url(\\68 ttp://evil.example/x)"/></svg>`,
    );
    expect(rect).not.toContain("evil.example");
    const attr = sanitizeHtml(
      `<span style="background-image:url(\\68 ttp://evil.example/x)">x</span>`,
    );
    expect(attr).not.toContain("evil.example");
  });

  test("an astral codepoint does not shift later cuts (575: map is per-UTF-16-unit)", () => {
    // 😀 occupies 2 UTF-16 units; the decode map indexes by code unit. A
    // scalar-indexed map shifted every cut by one per astral char and
    // garbled output (bite-proofed against the old map). Round 14: a
    // declaration with ANY external target drops whole, so the bite is
    // pinned in both directions: the hostile pair leaves NOTHING, while
    // the astral-prefixed benign path (WHATWG: `😀//x` is a path, no
    // authority) survives byte-exact — a shifted map would garble it.
    const out = sanitizeHtml(
      '<p style="background:url(&quot;😀\\/\\/evil.invalid/x&quot;),url(&quot;\\/\\/x.invalid/a&quot;)">t</p>',
    );
    expect(out).toBe("<p>t</p>"); // second token protocol-relative: whole declaration drops
    const benign = sanitizeHtml(
      '<p style="background:url(&quot;😀\\/\\/evil.invalid/x&quot;)">t</p>',
    );
    expect(benign).toBe('<p style="background:url(&quot;😀\\/\\/evil.invalid/x&quot;)">t</p>');
    // A supplementary char before a protocol-relative src stays a path
    // (WHATWG: no authority is parsed) — kept, host never resolvable.
    const pathy = sanitizeHtml('<img src="😀//evil.invalid/x">');
    expect(pathy).toBe('<img src="😀//evil.invalid/x">');
    // …while the bare protocol-relative src is stripped as before.
    expect(sanitizeHtml('<img src="//evil.invalid/x">')).toBe("<img>");
  });
});

describe("round 6 — length-preserving ASCII fold: İ cannot desync the offset map", () => {
  // `İ`.toLowerCase() yields `i` + COMBINING DOT ABOVE (2 UTF-16 units).
  // decodeMap previously built `low` with toLowerCase() over a map aligned
  // to the pre-fold text, so every construct offset past an İ slid one
  // unit per expansion — the escaped resource declaration escaped the
  // scrub with its external URL intact (round-6 probe: both surfaces,
  // before the ASCII-fold fix).
  const I = "\u0130";
  const pad = "--pad:" + "a".repeat(200);

  test("svg <style>: escaped-scheme url() behind İ padding is scrubbed", () => {
    const css =
      `body{--x:${I.repeat(60)};background-image:url(\\68 ttp://evil.invalid/x);color:red;${pad}}`;
    const out = sanitizeSvg(
      `<svg xmlns="http://www.w3.org/2000/svg"><style>${css}</style><rect width="9" height="9"/></svg>`,
    );
    expect(out).not.toContain("evil.invalid");
    expect(out).toContain("http://www.w3.org/2000/svg");
    expect(out).toContain("color:red");
  });

  test("inline style attribute: escaped image-set() behind İ padding is scrubbed", () => {
    // `&quot;` because the fixture lives in an HTML attribute (rawtext
    // rules: style ELEMENT text takes raw quotes, attributes take entities).
    const out = sanitizeHtml(
      `<span style="--x:${I.repeat(60)};background-image:image-\\73 et(&quot;https://evil.invalid/p.png&quot; 1x);color:red;${pad}">x</span>`,
    );
    expect(out).not.toContain("evil.invalid");
    expect(out).toContain("color:red");
  });

  test("reviewer 575 literal: image-set https fixture on the style-element surface", () => {
    const css =
      "body{--x:" + I.repeat(60) +
      ';background-image:image-\\73 et("https://evil.invalid/p.png" 1x)' +
      `;color:red;${pad}}`;
    const out = sanitizeSvg(
      `<svg xmlns="http://www.w3.org/2000/svg"><style>${css}</style><rect width="9" height="9"/></svg>`,
    );
    expect(out).not.toContain("evil.invalid");
  });

  test("a local image survives the same İ-padded scan (fold changes case, not content)", () => {
    const out = sanitizeSvg(
      `<svg xmlns="http://www.w3.org/2000/svg"><style>body{--x:${I.repeat(60)};background-image:url("/local.png");color:red}</style><rect width="9" height="9"/></svg>`,
    );
    expect(out).toContain("/local.png");
  });
});

// CodeRabbit round-7 178: percent-encoded host shapes inside a data-URI
// payload must not make a benign embedded image look fetchable, while
// genuinely external targets (encoded included) keep dying.
describe("round-7 data-URI payloads are data, not URLs", () => {
  const svgImage = (href: string) =>
    `<svg xmlns="http://www.w3.org/2000/svg" width="9" height="9"><image href="${href}" width="9" height="9"/></svg>`;
  const inlineImg = "data:image/svg+xml," +
    "%3Csvg xmlns='http://www.w3.org/2000/svg' width='2' height='2'%3E%3Crect width='2' height='2'/%3E%3C/svg%3E";

  test("percent-encoded xmlns inside a data:image/svg+xml payload survives", () => {
    // The payload holds `http%3A%2F%2Fwww.w3.org%2F2000%2Fsvg`: after the
    // percent-fold that is host-shaped text, but it sits AFTER the raw
    // comma — payload bytes, never a fetch target. Pre-fix the fold fed
    // it to the detector and the whole href was removed.
    const out = sanitizeSvg(svgImage(inlineImg));
    expect(out).toContain("data:image/svg+xml");
    expect(out).toContain("%3Csvg");
  });

  test("base64 data:image/png with host-shaped bytes after commas survives", () => {
    const out = sanitizeSvg(svgImage("data:image/png;base64,iVBORw0KGgo="));
    expect(out).toContain("data:image/png;base64,iVBORw0KGgo=");
  });

  test("percent-encoded EXTERNAL authorities are still refused (controls)", () => {
    for (const href of [
      "//%65vil.invalid/x.png",
      "http://%65vil.invalid/x.png",
    ]) {
      expect(sanitizeSvg(svgImage(href))).not.toContain("vil.invalid");
    }
    // A data: payload's script-looking text stays: SVG loaded as an
    // IMAGE runs in image mode (no scripts, no external resources); the
    // bytes never fetch and never execute — inert data, per the same
    // payload-is-not-a-URL judgement.
    expect(sanitizeSvg(svgImage("data:image/svg+xml,%3Csvg onload=fetch('//evil.invalid')%3E"))).toContain(
      "onload",
    );
  });

  // Round-8 follow-up (4898796602): the CSS surface for the same rule —
  // a data: URI with percent-encoded quotes/namespace inside url(), on
  // both style surfaces, quoted and unquoted. It is data: the external
  // authority INSIDE url() still dies.
  test("data: URIs inside CSS url() survive on both surfaces; externals die", () => {
    // The namespace URL itself percent-encoded (%68%74%74%70 = http),
    // not just the quotes — payload bytes must not be mistaken for a
    // fetchable authority in any encoding.
    const data = "data:image/svg+xml,%3Csvg xmlns=%27%68%74%74%70://www.w3.org/2000/svg%27/%3E";
    const inline = sanitizeHtml(`<div style="background-image:url('${data}');fill:red">x</div>`);
    expect(inline.toLowerCase()).toContain("data:image/svg");
    expect(inline.toLowerCase()).toContain("%68%74%74%70"); // payload kept byte-exact
    const unquoted = sanitizeHtml(`<div style="background:url(${data});color:red">y</div>`);
    expect(unquoted.toLowerCase()).toContain("data:image/svg");
    const styleEl = sanitizeSvg(
      `<svg xmlns="http://www.w3.org/2000/svg" width="9" height="9"><style>rect{background-image:url(&quot;${data}&quot;)}</style><rect width="9" height="9"/></svg>`,
    );
    expect(styleEl.toLowerCase()).toContain("data:image/svg");
    // Controls assert on the ENCODED bytes — the only form the input
    // contains — plus the decoded spelling, so the assertion cannot be
    // vacuous whichever representation the scan might emit.
    const gone = (s: string) => {
      expect(s.toLowerCase()).not.toContain("%31%32%37");
      expect(s).not.toContain("127.0.0.1");
      expect(s.toLowerCase()).not.toContain("%65vil");
      expect(s).not.toContain("evil.invalid");
    };
    gone(sanitizeHtml('<div style="background:url(//%31%32%37.0.0.1/x.png);color:red">z</div>'));
    gone(sanitizeHtml('<div style="background:url(//%65vil.invalid/x.png);color:red">z</div>'));
    gone(sanitizeHtml('<div style="background:url(http://%65vil.invalid/x.png);color:red">z</div>'));
    gone(sanitizeHtml('<div style="background-image:image-set(\'//%65vil.invalid/a.png\' 1x)">z</div>'));
    gone(
      sanitizeSvg(
        '<svg xmlns="http://www.w3.org/2000/svg"><style>rect{background:url(//%65vil.invalid/x.png)}</style><rect/></svg>',
      ),
    );
  });

  test("a data: TARGET spelling evasion still runs the detector", () => {
    // `\64 ata:` decodes to `data:` — a real data URI, kept; `d6ata:`
    // does not name data and its external body must die.
    expect(sanitizeSvg(svgImage("d\\61ta:image/png;base64,AAA"))).toContain("image/png");
    expect(sanitizeSvg(svgImage("//evil.invalid/x, y"))).not.toContain("evil.invalid");
  });
});

// CodeRabbit round-7 159: an SVG document's <style> applies to the whole
// app once the graphic is inserted — every selector must be rewritten to
// require a per-insertion scope token, that two graphics NEVER share a
// scope (including cache restores), and that no rule can match outside
// its own graphic.
describe("round-7/10 graphic stylesheet scoping (no document or cross-graphic leak)", () => {
  test("insertGraphic rewrites selectors to a per-insertion scope token", async () => {
    const { insertGraphic } = await import("../src/render/graphic");
    const el = document.createElement("div");
    insertGraphic(
      el,
      `<svg xmlns="http://www.w3.org/2000/svg" width="9" height="9"><style>rect{fill:red} @keyframes k{from{opacity:0}} @media screen{circle{fill:blue}}</style><rect width="9" height="9"/></svg>`,
    );
    const styleText = el.querySelector("style")?.textContent ?? "";
    const token = el.firstElementChild!.getAttribute("data-scoped-render");
    expect(token).toMatch(/^gs\d+$/); // a fresh non-empty token
    expect(styleText).toContain(`[data-scoped-render="${token}"] rect`);
    expect(styleText).toContain(`[data-scoped-render="${token}"] circle`);
    // No selector may lack the token-bearing scope prefix: a bare
    // `rect {` / `circle {` anywhere would leak.
    expect(styleText).not.toMatch(/(?<!\] )\brect\s*\{/);
    expect(styleText).not.toMatch(/(?<!\] )\bcircle\s*\{/);
    expect(styleText).not.toContain("@keyframes"); // unscopeable by selector: dropped
  });

  test("document-wide at-rules are dropped; @layer unwrapped; conditions kept", async () => {
    const { insertGraphic } = await import("../src/render/graphic");
    const el = document.createElement("div");
    insertGraphic(
      el,
      '<svg xmlns="http://www.w3.org/2000/svg" width="9" height="9"><style>' +
        '@font-face{font-family:volhv-evil;src:local("Arial")} @page{margin:9cm} @import "sheets.css"; @namespace svg url(http://www.w3.org/2000/svg);' +
        "@layer l { tspan{fill:red} } @media screen{ text{fill:blue} }</style>" +
        "<text>x<tspan>y</tspan></text></svg>",
    );
    const styleText = el.querySelector("style")?.textContent ?? "";
    for (const leak of ["volhv-evil", "@font-face", "@page", "9cm", "@import", "@namespace", "sheets.css", "@layer"]) {
      expect(styleText).not.toContain(leak);
    }
    // Nothing may survive as an EMPTY-selector rule (the @page shape in
    // CSSOM): every emitted rule must bind a real selector.
    expect(styleText).not.toMatch(/\]\s*\{/);
    const token = el.firstElementChild!.getAttribute("data-scoped-render")!;
    // conditional groups survive with their condition; @layer is now
    // RECOGNIZED by its CSSOM interface (type reports 0 — round-12 7853)
    // and unwrapped: the inner rule survives scoped, the global layer
    // slot is gone.
    expect(styleText).toContain("@media screen");
    expect(styleText).toContain(`[data-scoped-render="${token}"] text`);
    expect(styleText).toContain(`[data-scoped-render="${token}"] tspan`);
    // the font name never reaches the document's font registry (jsdom
    // has no FontFaceSet — the registry leg + its control run in the
    // browser harness, scope-font fixture in browser-check.ts;
    // document.fonts.check() is NOT the witness: it answers
    // "renders without download", TRUE for unregistered families)
    if (document.fonts) expect([...document.fonts].some((f) => (f.family ?? "").includes("volhv-evil"))).toBe(false);
  });

  test("two graphics get DIFFERENT tokens; neither's rules carry the other's", async () => {
    const { insertGraphic } = await import("../src/render/graphic");
    const a = document.createElement("div");
    const b = document.createElement("div");
    insertGraphic(
      a,
      '<svg xmlns="http://www.w3.org/2000/svg" width="9" height="9"><style>rect{fill:blue}</style><rect width="9" height="9"/></svg>',
    );
    insertGraphic(
      b,
      '<svg xmlns="http://www.w3.org/2000/svg" width="9" height="9"><style>rect{fill:green}</style><rect width="9" height="9"/></svg>',
    );
    const tokA = a.firstElementChild!.getAttribute("data-scoped-render")!;
    const tokB = b.firstElementChild!.getAttribute("data-scoped-render")!;
    expect(tokA).toMatch(/^gs\d+$/);
    expect(tokB).toMatch(/^gs\d+$/);
    expect(tokA).not.toBe(tokB);
    const cssA = a.querySelector("style")!.textContent!;
    const cssB = b.querySelector("style")!.textContent!;
    expect(cssA).toContain(`[data-scoped-render="${tokA}"] rect`);
    expect(cssA).not.toContain(tokB); // A's sheet cannot bind to B's wrapper
    expect(cssB).toContain(`[data-scoped-render="${tokB}"] rect`);
    expect(cssB).not.toContain(tokA);
  });

  test("payload-owned scope attributes are stripped, never trusted", async () => {
    const { insertGraphic } = await import("../src/render/graphic");
    const el = document.createElement("div");
    insertGraphic(
      el,
      '<svg xmlns="http://www.w3.org/2000/svg" width="9" height="9" data-scoped-render="gs1"><style>rect{fill:red}</style><g data-scoped-render="gs1"><rect width="9" height="9"/></g></svg>',
    );
    const root = el.firstElementChild!;
    const token = root.getAttribute("data-scoped-render")!;
    expect(token).toMatch(/^gs\d+$/);
    expect(token).not.toBe("gs1"); // spoofed value replaced by a fresh mint
    expect(el.querySelectorAll('[data-scoped-render="gs1"]').length).toBe(0);
  });

  test("cache restore re-tokenizes: distinct token, same structure", async () => {
    const { renderMessage } = await import("../src/render/index");
    const fence = '```svg\n<svg xmlns="http://www.w3.org/2000/svg" width="9" height="9"><style>rect{fill:red}</style><rect width="9" height="9"/></svg>\n```';
    const a = document.createElement("div");
    renderMessage(a, fence);
    const first = a.querySelector<HTMLElement>("[data-render-class='svg']");
    expect(first).not.toBeNull();
    await vi.waitFor(() => expect(first!.dataset.renderState).toBe("rendered"));
    const tokA = a.querySelector("[data-scoped-render]")!.getAttribute("data-scoped-render")!;
    expect(a.innerHTML).toContain(`[data-scoped-render="${tokA}"] rect`);
    const b = document.createElement("div");
    renderMessage(b, fence);
    const second = b.querySelector<HTMLElement>("[data-render-class='svg']");
    expect(second).not.toBeNull();
    await vi.waitFor(() => expect(second!.dataset.renderState).toBe("rendered"));
    const tokB = b.querySelector("[data-scoped-render]")!.getAttribute("data-scoped-render")!;
    expect(tokB).toMatch(/^gs\d+$/);
    expect(tokB).not.toBe(tokA); // the cached graphic gets its OWN scope
    expect(b.querySelector("style")!.textContent).toContain(`[data-scoped-render="${tokB}"] rect`);
    // Structural equality once the token is normalized: the restore lane
    // carries the identical render, re-keyed.
    expect(b.innerHTML.replace(/gs\d+/g, "gs#")).toBe(a.innerHTML.replace(/gs\d+/g, "gs#"));
  });

  test("round-12: re-token renames ONLY the scope plumbing, never payload content", async () => {
    // 7848: the old global string-replace renamed a payload label whose
    // text equalled a token literal — the node stayed "rendered" but the
    // diagram's visible text changed. DOM-precise re-tokenization leaves
    // payload text and attributes verbatim.
    const { insertGraphic, retokenScopedHtml } = await import("../src/render/graphic");
    const el = document.createElement("div");
    insertGraphic(
      el,
      '<svg xmlns="http://www.w3.org/2000/svg" width="9" height="9"><style>rect{fill:red}</style>' +
        '<text>gs1</text><rect width="9" height="9" data-tag="gs1"/></svg>',
    );
    const restored = retokenScopedHtml(el.innerHTML, "gs777");
    const probe = document.createElement("div");
    probe.innerHTML = restored;
    expect(probe.querySelector("text")!.textContent).toBe("gs1"); // label survives
    expect(probe.querySelector("rect")!.getAttribute("data-tag")).toBe("gs1"); // attrs survive
    // the plumbing DID move to the new token:
    expect(probe.querySelector("[data-scoped-render]")!.getAttribute("data-scoped-render")).toBe("gs777");
    expect(probe.querySelector("style")!.textContent).toContain(`[data-scoped-render="gs777"] rect`);
    expect(restored).not.toContain(`data-scoped-render="gs1"`);
  });

  test("round-12: @container scoped by interface, selector commas inside quotes survive", async () => {
    // 7853: CSSOM reports type 0 for post-CSS2.1 grouping rules — the
    // numeric constants stopped being updated. Recognition by interface
    // keeps the container condition and its (scoped) inner rules; the
    // old numeric test silently DROPPED them.
    // 7858: selector lists split only at TOP-LEVEL commas — a comma
    // inside a quoted attribute value must not splice the prefix in.
    const { insertGraphic } = await import("../src/render/graphic");
    const el = document.createElement("div");
    insertGraphic(
      el,
      '<svg xmlns="http://www.w3.org/2000/svg" width="9" height="9"><style>' +
        '@container (min-width:1px){ circle{fill:blue} } rect[data-label="A,B"]{fill:green}</style>' +
        "<circle r=\"4\"/><rect width=\"9\" height=\"9\"/></svg>",
    );
    const token = el.firstElementChild!.getAttribute("data-scoped-render")!;
    const styleText = el.querySelector("style")!.textContent ?? "";
    expect(styleText).toContain("@container");
    expect(styleText).toContain(`[data-scoped-render="${token}"] circle`);
    // the attribute value keeps its comma: ONE scoped selector carrying
    // the full `rect[data-label="A,B"]` (a split would have emitted two
    // fragments, neither containing the closing quote)
    expect(styleText).toContain(`[data-scoped-render="${token}"] rect[data-label="A,B"]`);
  });

  test("round-12: image-set keeps nested url(data:) layers, rejects any external layer", async () => {
    // 7875: whole-declaration scanning read the ENCODED xmlns inside a
    // data:image/svg+xml PAYLOAD as an external target and dropped the
    // benign layer image-set() is allowed to carry — while the same data
    // URI in a plain url() survived. Per-argument judgement: every target
    // gets the same exemption analysis; ANY external layer still drops
    // the whole declaration (fail-closed posture unchanged).
    const dataLayer =
      '<svg xmlns="http://www.w3.org/2000/svg" width="9" height="9"><style>rect{background-image:' +
      'image-set(url("data:image/svg+xml,%3Csvg xmlns=%27http://www.w3.org/2000/svg%27%3E%3C/svg%3E") 1x)}</style>' +
      "<rect width=\"9\" height=\"9\"/></svg>";
    const kept = sanitizeSvg(dataLayer);
    expect(kept).toContain("image-set");
    expect(kept).toContain("data:image/svg+xml");
    // external layer beside a data layer: the WHOLE declaration goes
    const mixed =
      '<svg xmlns="http://www.w3.org/2000/svg" width="9" height="9"><style>rect{background-image:' +
      'image-set(url("data:image/png;base64,AAA") 1x, url("http://evil.invalid/x.png") 2x)}</style><rect width="9" height="9"/></svg>';
    const dropped = sanitizeSvg(mixed);
    expect(dropped).not.toContain("evil.invalid");
    expect(dropped).not.toContain("data:image/png");
    // image() space-separated form: string URL + color stop (the exact
    // shape a comma-only arg splitter missed)
    const imgForm = sanitizeSvg(
      '<svg xmlns="http://www.w3.org/2000/svg" width="9" height="9"><style>rect{background-image:' +
      "image('https://evil.invalid/x.png' rgb(0 0 0 / 0.5))}</style><rect width=\"9\" height=\"9\"/></svg>",
    );
    expect(imgForm).not.toContain("evil.invalid");
    // Round-13 (7875 counter): a LATER function in the same declaration
    // must reach judgement too — the old benign path copied the whole
    // declaration once the FIRST construct passed.
    const laterUrl = sanitizeSvg(
      '<svg xmlns="http://www.w3.org/2000/svg" width="9" height="9"><style>rect{background-image:' +
      'image-set(url("data:image/png;base64,AAA") 1x), url("https://evil.invalid/x.png")}</style><rect width="9" height="9"/></svg>',
    );
    expect(laterUrl).not.toContain("evil.invalid");
    // Round-14 (7875 counter 2): the drop is the WHOLE declaration, not
    // a per-token scrub — the judged-benign data layer rides out with
    // the hostile tail instead of surviving as a half-declaration
    // (guidance: any external target ⇒ whole declaration absent).
    expect(laterUrl).not.toContain("data:image/png");
    expect(laterUrl).not.toContain("image-set");
    const laterImg = sanitizeSvg(
      '<svg xmlns="http://www.w3.org/2000/svg" width="9" height="9"><style>rect{background-image:' +
      'image-set(url("/a") 1x), image("http://evil.invalid/y" rgb(0 0 0 / 0.5))}</style><rect width="9" height="9"/></svg>',
    );
    expect(laterImg).not.toContain("evil.invalid");
    // The reviewer's exact demand: the declaration is ABSENT, not merely
    // URL-free — the previously copied `image-set(url("/a") 1x)` head
    // drops with the hostile `image()` tail (buffered verdict).
    expect(laterImg).not.toContain("image-set");
    expect(laterImg).not.toContain("/a");
    // The PERCENT-encoded namespace form from the original finding (the
    // round-12 fixture used the literal spelling — pin both): payload
    // bytes are never a fetch target, the layer survives.
    const pctNs = sanitizeSvg(
      '<svg xmlns="http://www.w3.org/2000/svg" width="9" height="9"><style>rect{background-image:' +
      'image-set(url("data:image/svg+xml,%3Csvg xmlns=%27%68%74%74%70%3A%2F%2Fwww.w3.org%2F2000%2Fsvg%27%3E%3C%2Fsvg%3E") 1x)}</style><rect width="9" height="9"/></svg>',
    );
    expect(pctNs).toContain("image-set");
    expect(pctNs).toContain("%68%74%74%70");
    // Control: two benign functions BOTH survive the resume path.
    const benign = sanitizeSvg(
      '<svg xmlns="http://www.w3.org/2000/svg" width="9" height="9"><style>rect{background-image:' +
      'image-set(url("/a") 1x), url("/b")}</style><rect width="9" height="9"/></svg>',
    );
    expect(benign).toContain("/a");
    expect(benign).toContain("/b");
  });
});

describe("round 14 — the whole-declaration drop is retroactive (buffered verdict)", () => {
  test("hostile tail drops the ALREADY-EMITTED benign head (reviewer 7875 counter 2)", () => {
    const out = sanitizeSvg(
      '<svg xmlns="http://www.w3.org/2000/svg" width="9" height="9"><style>rect{background-image:' +
      'image-set(url("/a") 1x), image("http://evil.invalid/y" rgb(0 0 0 / 0.5))}</style><rect width="9" height="9"/></svg>',
    );
    expect(out).not.toContain("image-set"); // WHOLE declaration absent, not merely URL-free
    expect(out).not.toContain("evil.invalid");
  });
  test("hostile url() token drops the whole declaration; benign sibling declarations survive", () => {
    const bad = sanitizeHtml('<p style="background:url(&quot;/a&quot;),url(&quot;http://evil.invalid/b&quot;)">t</p>');
    expect(bad).toBe("<p>t</p>");
    const ok = sanitizeHtml('<p style="background:url(&quot;/a&quot;),url(&quot;/b&quot;)">t</p>');
    expect(ok).toContain("/a");
    expect(ok).toContain("/b");
    const neighbours = sanitizeHtml('<p style="color:red;background:url(&quot;http://evil.invalid/x&quot;);font-weight:bold">t</p>');
    expect(neighbours).toContain("color:red");
    expect(neighbours).toContain("font-weight:bold");
    expect(neighbours).not.toContain("background");
  });
  test("a dropped declaration consumes its ';' — no ';;' residue swallows the next rule", () => {
    // jsdom's @import rule swallows a following `;@layer` pair, so the
    // drop must not leave an empty-statement boundary (cross-engine rule
    // amnesia: one engine dropping a whole scoped rule is the loud class).
    const out = sanitizeSvg(
      '<svg xmlns="http://www.w3.org/2000/svg" width="9" height="9"><style>' +
      '@import "sheets.css"; @namespace svg url("http://evil.invalid/x");@layer l { tspan{fill:red} }</style>' +
      "<text>x<tspan>y</tspan></text></svg>",
    );
    expect(out).not.toContain(";;");
    expect(out).not.toContain("evil.invalid");
    expect(out).toContain("@layer l");
  });
});

describe("round 15 — top-level declaration end: ';' inside a target is not a separator", () => {
  const wrapCss = (body: string) =>
    '<svg xmlns="http://www.w3.org/2000/svg" width="9" height="9"><style>rect{' +
    body +
    '</style><rect width="9" height="9"/></svg>';

  test("semicolon inside a QUOTED data-URI target cannot flush the buffer early (reviewer literal)", () => {
    const out = sanitizeSvg(
      wrapCss('background-image: image-set(url("/a") 1x), url("data:image/png;base64,AAA"), image("http://evil.invalid/y")'),
    );
    // The pendEnd scan used to stop at the `;` inside `base64;`,
    // committing `image-set(url("/a") 1x), url("data:…")` before the
    // hostile image() tail was reached. Whole declaration, absent.
    expect(out).not.toContain("evil.invalid");
    expect(out).not.toContain("image-set");
    expect(out).not.toContain("data:image/png");
  });
  test("semicolon inside an UNQUOTED url(data:…;base64,…) token: same drop", () => {
    // A `;` inside a url-token body is legal CSS (the construct parser
    // already reads the token whole); the declaration-end scan must
    // agree — paren depth, not byte position, decides the boundary.
    const out = sanitizeSvg(
      wrapCss('background-image: image-set(url("/a") 1x), url(data:image/png;base64,AAA), image("http://evil.invalid/y")'),
    );
    expect(out).not.toContain("evil.invalid");
    expect(out).not.toContain("image-set");
    expect(out).not.toContain("data:image/png");
  });
  test("control: benign declaration containing ';' inside a data URL survives byte-exact", () => {
    const out = sanitizeSvg(wrapCss('background-image: url("data:image/png;base64;abc")'));
    expect(out).toContain("data:image/png;base64;abc");
  });
  test("hostile FIRST, benign `;`-bearing tail: nothing of the declaration survives", () => {
    const out = sanitizeSvg(
      wrapCss('background-image: image("http://evil.invalid/x"), url("data:image/png;base64;AAA")'),
    );
    expect(out).not.toContain("evil.invalid");
    expect(out).not.toContain("data:image/png");
    expect(out).not.toContain("image(");
  });
});
