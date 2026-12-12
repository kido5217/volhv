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

// Vectors pruned under every profile: SMIL animators mutate attributes
// AFTER sanitize, foreignObject smuggles HTML, embed/object are plugin
// vectors. (Shared by both profiles since htmlProfile now admits the svg
// namespace for KaTeX.)
const SVG_VECTORS: string[] = [
  "script",
  "foreignObject",
  "animate",
  "animateTransform",
  "animateMotion",
  "set",
  "embed",
  "object",
];

// htmlProfile: DOMPurify's RAW default allows HTML, SVG and MathML (its own
// readme) — the html USE_PROFILE is what excludes the foreign namespaces
// from the Markdown/KaTeX surface; "defaults keep MathML off" is false.
// svg:true joins html:true because KaTeX's `output:"html"` draws radical,
// arrow and hat notation as inline `<svg><path d>` (probed 0.16.47): under
// html-only those elements are stripped and the formula silently loses its
// notation. This re-admits the svg NAMESPACE to the sanitizer, not to the
// model: raw model HTML never reaches this profile (block html is dropped
// wholesale by mdast-util-to-hast, memory — the real-input probe shows the
// empty-<p> result), so the only svg producer on this path is KaTeX itself.
const HTML_CONFIG: Config = {
  USE_PROFILES: { html: true, svg: true, svgFilters: true },
  // Belt for the widened namespace: the same vectors the svgProfile forbids
  // (SMIL mutates attributes post-sanitize; foreignObject smuggles HTML).
  // <use> is deliberately NOT re-admitted here (KaTeX emits none; probe:
  // svg descendants are `path` only): DOMPurify drops it natively under the
  // svg profile and the sanitizer test pins that for this profile.
  FORBID_TAGS: SVG_VECTORS,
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
  FORBID_TAGS: SVG_VECTORS,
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
// Protocol-relative. A dot is NOT required: `//intranet` resolves to
// another host just as well as `//example.com` (dotless hosts and short
// intranet names are exactly where this leaks). The boundary class keeps
// in-path doubles (`a//b`) from tripping: `//` must start the value or
// follow whitespace/quote/paren/comma.
const PROTOCOL_RELATIVE = /(?:^|[\s"'(=,])\/\/[a-z0-9]/i;

// A URL parser removes ASCII tabs and newlines ANYWHERE in a URL and trims
// C0 controls at the ends (WHATWG basic URL parse): "http\t://evil.invalid"
// fetches evil.invalid. Detection must see what the parser resolves.
function stripUrlWhitespace(value: string): string {
  return value.replace(/[\t\n\r]/g, "").replace(/^[\x00-\x20]+|[\x00-\x20]+$/g, "");
}

// CSS ident escapes: `\68 ttp` IS `http` to any CSS parser. Detection
// decodes them (leniently — an over-decode can only add detections, and
// scrubbing removes whole url() tokens / statements, never re-inserts
// decoded text) before matching.
function decodeCssEscapes(value: string): string {
  if (!value.includes("\\")) return value;
  return value.replace(
    /\\(?:([0-9a-fA-F]{1,6})[ \t\n\r]?|(.))/g,
    (whole: string, hex: string | undefined, ch: string | undefined) => {
      if (hex !== undefined) {
        const cp = parseInt(hex, 16);
        if (!Number.isFinite(cp) || cp === 0 || cp > 0x10ffff) return "\uFFFD";
        return String.fromCodePoint(cp);
      }
      return ch ?? whole;
    },
  );
}

// WHATWG host parsing percent-decodes: `//%65vil.invalid` IS
// `//evil.invalid` to the resolver (probed: Node URL sends it, and the
// single-slash `/%65vil.invalid` stays a path — so decoding only AFTER an
// authority-shaped `//` would be exact, and decoding everywhere is the
// fail-closed superset: over-rejection costs a rare `%2F%2F…` relative
// token, under-rejection is egress). Byte-level fold only.
function percentFold(s: string): string {
  return s.replace(/%([0-9a-fA-F]{2})/g, (_w: string, h: string) =>
    String.fromCharCode(parseInt(h, 16)),
  );
}

function hasFetchableUrl(value: string): boolean {
  const bare = stripUrlWhitespace(value);
  const decoded = decodeCssEscapes(bare);
  // A `data:` target carries NO network fetch: its payload (which may be
  // percent- or base64-encoded — an inline SVG's xmlns declaration is
  // `http%3A%2F%2Fwww.w3.org%2F2000%2Fsvg`, host-shaped after the folds
  // below) is data, not a URL. Judgement runs on the TARGET — the bytes
  // before the first raw comma — never on payload bytes (CodeRabbit
  // round-7 178: the fold exposed the encoded namespace inside a
  // data:image/svg+xml payload and the detector removed a benign
  // embedded image the design keeps, openspec design.md:226). A comma
  // manufactured by percent-decoding is not a data-URL separator, so
  // the cut is taken on the RAW value's comma.
  const rawTarget = (bare.includes(",") ? bare.slice(0, bare.indexOf(",")) : bare).trim();
  const decComma = decoded.indexOf(",");
  const decTarget = decComma === -1 ? decoded : decoded.slice(0, decComma);
  if (/^["']?data:/i.test(rawTarget) || /^["']?data:/i.test(decTarget)) return false;
  // WHATWG: special-scheme URL parsing treats BACKSLASH like `/` —
  // `/\evil.invalid/x` resolves to https://evil.invalid/x.png (probed on
  // Node's URL, which implements the same parser family browsers ship).
  // Fold backslashes to slashes and test that form too; the fold cannot
  // invent protocol-relative hits, because the boundary class still
  // requires the doubled slash to start the value or follow
  // whitespace/quote/paren/comma.
  const slashed = bare.replace(/\\/g, "/");
  const decSlashed = decoded.replace(/\\/g, "/");
  const variants = [bare, decoded, slashed, decSlashed];
  const seen = (v: string) => FETCHABLE_SCHEME.test(v) || PROTOCOL_RELATIVE.test(v);
  if (variants.some(seen)) return true;
  // CodeRabbit round-3: `/\%65vil.invalid/x` resolves off-origin although
  // neither the raw nor the slash-folded form matches `[a-z0-9]` after
  // `//` — the percent form must pass the same tests after byte decode.
  if (bare.includes("%") && variants.some((v) => seen(percentFold(v)))) return true;
  return false;
}

// Single-pass CSS scrubbing. The previous regex-replace forms were
// quadratic on adversarial input (`url(`×n with no closer re-scanned the
// whole suffix at every position — 492 ms measured at 32 KB INSIDE the
// synchronous sanitize path, before any emptiness budget could fire).
// The scanner below is linear per construct, and the shared SCAN_BUDGET
// fail-closes: a value that exhausts it never reaches token judgement
// at all and the WHOLE string is dropped (an empty scrub result removes
// the attribute / style element at the call sites).
const SCAN_BUDGET = 400_000;

class OverBudgetCss extends Error {}

const isWs = (c: string | undefined) => c === " " || c === "\t" || c === "\n" || c === "\r" || c === "\f";

/** Decode CSS escapes once, keeping a decoded→original index map. The
 *  scanner FINDS constructs (`url(`, `@import`, `image-set(`, …) in the
 *  decoded space — CSS tokenizes `image-\73 et(` as the function
 *  `image-set(`, so a literal search on raw text is bypassable
 *  (CodeRabbit round-3 F7). Judgement and output splicing stay in the
 *  original space via `map` / `diAt`; over-detection (an escaped `\28`
 *  read as `(`) only buys extra scrutiny, never smuggling. */
function decodeMap(css: string): { low: string; map: number[]; diAt: Int32Array } {
  const n = css.length;
  const text: string[] = [];
  const map: number[] = [];
  let i = 0;
  while (i < n) {
    const c = css[i]!;
    if (c !== "\\") {
      text.push(c);
      map.push(i);
      i += 1;
      continue;
    }
    let j = i + 1;
    let cp = 0;
    let hexd = 0;
    while (j < n && hexd < 6 && /[0-9a-fA-F]/.test(css[j]!)) {
      cp = cp * 16 + parseInt(css[j]!, 16);
      j += 1;
      hexd += 1;
    }
    if (hexd > 0) {
      if (j < n && isWs(css[j])) j += 1; // one optional ws terminates the escape
      const unit = cp === 0 || cp > 0x10ffff ? "\uFFFD" : String.fromCodePoint(cp);
      // ONE map entry per UTF-16 code unit (round-4 F7): a supplementary
      // escape decodes to a surrogate PAIR, and `low`/`map` must stay
      // index-parallel in code units — iterating the decoded string yields
      // CODE POINTS, so one entry per pair made every later decoded index
      // read one slot early per preceding astral escape, misplacing
      // construct boundaries in the original space.
      for (let k = 0; k < unit.length; k += 1) {
        text.push(unit[k]!);
        map.push(i);
      }
      i = j;
      continue;
    }
    if (j < n && css[j] !== "\n") {
      text.push(css[j]!);
      map.push(i);
      i = j + 1;
      continue;
    }
    text.push("\\"); // dangling backslash / backslash-newline: kept inert
    map.push(i);
    i = j;
  }
  // Length-preserving ASCII case fold, NOT toLowerCase(): the needles are
  // pure ASCII (`url(`, `@import`, `image-set(`, `cross-fade(`, `image(`),
  // while full Unicode folding EXPANDS some code units (`İ` → `i`+U+0307),
  // desynchronizing `low` from the code-unit-parallel `map` and sliding
  // every construct offset past an İ — the URL then survived the scrub
  // (round-6 probe, both style surfaces). Folding only A–Z keeps
  // low.length === map.length by construction; non-ASCII case pairs cannot
  // appear inside an ASCII needle anyway.
  const folded: string[] = new Array<string>(text.length);
  for (let k = 0; k < text.length; k += 1) {
    const ch = text[k]!;
    folded[k] = ch >= "A" && ch <= "Z" ? String.fromCharCode(ch.charCodeAt(0) + 32) : ch;
  }
  const low = folded.join("");
  const diAt = new Int32Array(n + 1);
  let di = 0;
  for (let o = 0; o <= n; o++) {
    while (di < map.length && map[di]! < o) di += 1;
    diAt[o] = di;
  }
  return { low, map, diAt };
}

/** One forward scan over a CSS-bearing string handling `@import`,
 *  `url()` tokens, and the string-taking image functions `image-set()`,
 *  `cross-fade()` and `image()` (with any vendor prefix): all can name a
 *  fetch target, the last ones taking QUOTED strings, which no url()-only
 *  scrub ever saw (CodeRabbit F7: `image-set("https://evil/p.png" 1x)`
 *  survived — and `background-image` FETCHES on elements with a box,
 *  including HTML spans through the shared html profile).
 *  CodeRabbit round-3: construct discovery runs on the escape-decoded
 *  lowercase text built ONCE (escaped names like `image-\73 et(` are the
 *  same constructs to the CSS parser, and per-iteration `slice().
 *  toLowerCase()` over the shrinking suffix was still quadratic —
 *  1.23 s measured at 149 KiB of repeated `url(#x)`).
 *  CodeRabbit round-14: declarations containing resource tokens are
 *  emitted through a pending buffer — ALL targets permitted ⇒ the
 *  declaration is preserved; ANY external target ⇒ the WHOLE
 *  declaration drops, retroactively covering text emitted before the
 *  hostile token was seen. */
function scrubCss(css: string): string {
  const n = css.length;
  let scanned = n + 1; // whole-string decode + lowercase count as one linear pass
  if (scanned > SCAN_BUDGET) throw new OverBudgetCss();
  const { low, map, diAt } = decodeMap(css);
  const tick = () => {
    scanned += 1;
    if (scanned > SCAN_BUDGET) throw new OverBudgetCss();
  };
  // A needle absent from the decoded text at cursor di stays absent for
  // every later (larger) di — memoize so a miss costs ONE suffix scan,
  // not one per construct occurrence. A FOUND match is cached too
  // (round-4 F6): `"url(#x)".repeat(n) + ";@import x;"` re-scan-found the
  // SAME later `@import` on every iteration — the absent memo never fired,
  // the searches were unbudgeted, 53 ms at 32k tokens. The cache serves
  // every cursor still behind the match; each served hit is charged to
  // the budget, so worst-case search work is both linear and paid.
  const absent = new Set<string>();
  const hit = new Map<string, number>();
  const nextFrom = (needle: string, di: number) => {
    if (absent.has(needle)) return Infinity;
    const cached = hit.get(needle);
    if (cached !== undefined && cached >= di) {
      tick();
      return cached;
    }
    const j = low.indexOf(needle, di);
    if (j === -1) {
      absent.add(needle);
      return Infinity;
    }
    hit.set(needle, j);
    return j;
  };
  let out = "";
  let i = 0;
  // Round-14 (7875 counter 2): a declaration that contains ANY resource
  // token is emitted through a pending buffer opened at its first one
  // (back to the `;`/`{`/`}` start). Hostile target ⇒ the whole buffer
  // drops at flush — "preserve a declaration when all targets are
  // permitted; drop the whole declaration if any target is external".
  // Resuming mid-declaration after a benign function (round 13) had made
  // the ALREADY-COPIED prefix unforgivable when a later function turned
  // out hostile; buffering makes the drop retroactive by construction.
  let pendActive = false;
  let pendHostile = false;
  let pend = "";
  let pendEnd = -1; // css index of the declaration's `;`/`}` (n at EOF)
  // Returns a css index the scan may jump to: a DROPPED declaration also
  // consumes its `;` separator (no `;;` residue — jsdom's @import rule
  // swallows a rule following an empty-statement `;`; a `}` terminator
  // must survive to close its block).
  const flushPend = () => {
    if (!pendActive) return -1;
    let skip = -1;
    if (pendHostile && css[pendEnd] === ";") skip = pendEnd + 1;
    if (!pendHostile) out += pend;
    pendActive = false;
    pendHostile = false;
    pend = "";
    pendEnd = -1;
    return skip;
  };
  const emitSlice = (from: number, to: number) => {
    if (to <= from) return;
    if (pendActive) {
      if (!pendHostile) pend += css.slice(from, to);
      return;
    }
    out += css.slice(from, to);
  };
  const emitStr = (s: string) => {
    if (pendActive) {
      if (!pendHostile) pend += s;
      return;
    }
    out += s;
  };
  // Open the pending region at this construct: commit pre-declaration
  // text, buffer the declaration head. Once per declaration.
  const openPend = (atPos: number, from: number) => {
    if (pendActive) {
      emitSlice(from, atPos);
      return;
    }
    let ps = atPos;
    while (ps > 0 && css[ps - 1] !== ";" && css[ps - 1] !== "{" && css[ps - 1] !== "}") {
      ps -= 1;
      tick();
    }
    if (ps > from) out += css.slice(from, ps);
    pendActive = true;
    pendHostile = false;
    pend = css.slice(ps, atPos);
  };
  // Forward declaration end: the first `;`/`}` at TOP LEVEL — outside
  // quoted strings and outside parenthesised targets. A `;` inside
  // `url("data:image/png;base64,…")` or inside the UNQUOTED token
  // `url(data:image/png;base64,…)` is a target byte, not a declaration
  // separator (round-15: stopping at it committed the pending prefix
  // before a later hostile target was judged). Jumps to significant
  // characters keep the common (quote-free) declaration native-cheap;
  // adversarial significant-char density costs native regex jumps only:
  // the scan runs ONCE per declaration and declarations are disjoint, so
  // total work is linear by construction — the upfront `n+1` per-string
  // charge already bounds it, and no per-jump budget fee is needed (the
  // same class as the upfront decode itself).
  const closePendScan = (fromIdx: number) => {
    if (pendEnd >= 0) return;
    const significant = /[;{}"'\\()]/g;
    let x = fromIdx;
    let depth = 0;
    let inStr = "";
    while (x < n) {
      significant.lastIndex = x;
      const m = significant.exec(css);
      if (!m) {
        x = n;
        break;
      }
      const c = m[0];
      x = m.index + 1;
      if (inStr) {
        if (c === "\\") x += 1; // escaped byte inside the string
        else if (c === inStr) inStr = "";
        continue;
      }
      if (c === '"' || c === "'") inStr = c;
      else if (c === "\\") x += 1; // CSS escape: consumes next char
      else if (c === "(") depth += 1;
      else if (c === ")") {
        if (depth > 0) depth -= 1;
      } else if (depth === 0 && (c === ";" || c === "}")) {
        x = m.index;
        break;
      }
    }
    pendEnd = Math.min(x, n);
    tick(); // one charge per declaration scan
  };
  scan: while (i < n) {
    const di = diAt[i]!;
    const jImport = nextFrom("@import", di);
    const jUrl = nextFrom("url(", di);
    const jImg = Math.min(
      nextFrom("image-set(", di),
      nextFrom("cross-fade(", di),
      // Round-5 (thread 575 carryover): CSS Images 4 `image()` also takes
      // a QUOTED string url — `image("http://evil/x")` survived the
      // construct set. `image-set(`/`cross-fade(` never contain `image(`
      // (there is always a `-` between), so no cross-matching; a
      // look-alike like `mask-image(` only forces an arg INSPECTION,
      // which is inert when the args hold no fetchable string.
      nextFrom("image(", di),
    );
    const jNext = Math.min(jImport, jUrl, jImg);
    if (jNext === Infinity) {
      const skip = flushPend();
      out += css.slice(Math.max(i, skip));
      break scan;
    }
    const at = map[jNext]!; // original-space construct start (>= i: diAt never maps backwards)
    tick();
    // Past the pending declaration's end, its verdict is final.
    if (pendActive && at >= pendEnd) {
      const skip = flushPend();
      if (skip > i) i = skip;
    }
    if (jNext === jImg) {
      // Resource-function construct. EVERY resource argument's TARGET is
      // judged (round-12 7875): a nested `url("data:…")` inside image-set
      // keeps the same data-URI exemption the plain url() branch grants —
      // the old whole-declaration scan read the encoded xmlns inside a
      // data:image/svg+xml PAYLOAD as an external target and dropped a
      // benign layer the design keeps. The declaration rides the pending
      // buffer: benign ⇒ the judged function is buffered and the scan
      // RESUMES at its end (round-13: a later function/`url()` gets its
      // own judgement); any hostile target ⇒ `pendHostile`, and the whole
      // declaration — including everything buffered BEFORE the hostile
      // token (round-14 7875 counter 2) — drops at flush.
      let d = at;
      let depth = 0;
      let fnClose = n; // index of the construct's matching ')' (walk breaks here)
      for (;;) {
        if (d >= n) break;
        const c = css[d];
        if (c === "(") depth += 1;
        else if (c === ")") {
          depth -= 1;
          if (depth === 0) {
            fnClose = d;
            d += 1;
            break;
          }
        } else if (c === '"' || c === "'") {
          const q = c;
          d += 1;
          while (d < n && css[d] !== q) {
            if (css[d] === "\\") d += 1; // \" is a string byte, not a terminator
            d += 1;
            tick();
          }
        }
        d += 1;
        tick();
      }
      // Per-argument target judgement (round-12 7875). Split at
      // top-level commas (quotes + nesting respected), then deep-scan
      // each argument: every QUOTED STRING is judged on its content,
      // every url(...) on the bytes inside its parens (quotes stripped —
      // so the data-URI exemption sees `data:…` at position 0), nested
      // non-url functions recurse, and everything NOT covered by a
      // string/url span (bare tokens, percent forms, layer descriptors)
      // is judged as a joined rest — so no shape hides behind a sibling.
      const unq = (s: string): string => {
        const t = s.trim();
        if (t.length >= 2 && (t[0] === '"' || t[0] === "'") && t[t.length - 1] === t[0]) return t.slice(1, -1);
        return t;
      };
      const splitArgs = (s: string): string[] => {
        const parts: string[] = [];
        let cur = "";
        let dp = 0;
        let q = "";
        for (let x = 0; x < s.length; x++) {
          const ch = s[x]!;
          if (q !== "") {
            cur += ch;
            if (ch === "\\" && x + 1 < s.length) cur += s[++x];
            else if (ch === q) q = "";
            continue;
          }
          if (ch === '"' || ch === "'") q = ch;
          if (ch === "(") dp += 1;
          else if (ch === ")") dp -= 1;
          if (ch === "," && dp === 0) {
            parts.push(cur);
            cur = "";
            continue;
          }
          cur += ch;
        }
        parts.push(cur);
        return parts;
      };
      const argHostile = (arg: string): boolean => {
        tick();
        let rest = "";
        for (let x = 0; x < arg.length; x++) {
          const ch = arg[x]!;
          if (ch === '"' || ch === "'") {
            const q = ch;
            let e = x + 1;
            while (e < arg.length && arg[e] !== q) {
              if (arg[e] === "\\") e += 1; // \" is a string byte, not a terminator
              e += 1;
              tick();
            }
            if (hasFetchableUrl(arg.slice(x + 1, e))) return true;
            x = e;
            continue;
          }
          if (ch === "(") {
            let s = x;
            while (s > 0 && /[a-zA-Z0-9_.\\%-]/.test(arg[s - 1]!)) s -= 1;
            const fname = arg.slice(s, x).toLowerCase();
            let dp = 0;
            let e = x;
            for (; e < arg.length; e++) {
              const c = arg[e]!;
              if (c === "(") dp += 1;
              else if (c === ")") {
                dp -= 1;
                if (dp === 0) break;
              }
              tick();
            }
            const inner = arg.slice(x + 1, Math.min(e, arg.length));
            if (fname === "url") {
              if (hasFetchableUrl(unq(inner))) return true;
            } else if (argHostile(inner)) return true;
            x = e;
            continue;
          }
          rest += ch;
        }
        return hasFetchableUrl(unq(rest));
      };
      const fnBody = css.slice(css.indexOf("(", at) + 1, fnClose);
      const hostile = splitArgs(fnBody).some(argHostile);
      openPend(at, i);
      closePendScan(d);
      if (hostile) pendHostile = true;
      if (pendHostile) {
        // Verdict already decided (this or an earlier token): skip the
        // rest of the declaration; the flush point finalizes the drop.
        i = pendEnd;
      } else {
        pend += css.slice(at, d);
        i = d;
      }
      continue scan;
    }
    if (jNext === jImport) {
      emitSlice(i, at);
      // statement scan starts after the decoded construct, at its raw
      // offset — escaped name bytes (`\40 mport`) make the raw span longer
      let e = jNext + 7 < map.length ? map[jNext + 7]! : n;
      while (e < n && css[e] !== ";" && css[e] !== "{" && css[e] !== "}") {
        e += 1;
        tick();
      }
      const stmt = css.slice(at, e);
      if (!hasFetchableUrl(stmt)) emitStr(stmt);
      else if (pendActive) pendHostile = true; // invalid-inside-declaration: fail the whole declaration closed
      i = e;
      continue scan;
    }
    // url( ws? (quoted | bare) ws? )  — rides the pending declaration
    // too (round-14): a hostile url() token now drops the WHOLE
    // declaration, matching the resource-function drop and the guidance
    // "any external target ⇒ the whole declaration drops".
    openPend(at, i);
    let k = jNext + 4 < map.length ? map[jNext + 4]! : n; // raw offset after the decoded `(`
    while (k < n && isWs(css[k])) {
      k += 1;
      tick();
    }
    let target = "";
    let end: number;
    if (css[k] === '"' || css[k] === "'") {
      const q = css[k]!;
      let e = k + 1;
      while (e < n && css[e] !== q) {
        if (css[e] === "\\") e += 1; // \" is a string byte, not a terminator
        e += 1;
        tick();
      }
      if (e >= n) {
        // unterminated string: browsers drop the declaration — but the
        // PARTIAL target is judged too (round-14), so no external URL
        // bytes are re-emitted as inert-looking text.
        if (hasFetchableUrl(css.slice(k + 1, e))) pendHostile = true;
        else emitStr(css.slice(at)); // round-3 pinned: benign unterminated tail survives
        flushPend();
        break scan;
      }
      target = css.slice(k + 1, e);
      let f = e + 1;
      while (f < n && isWs(css[f])) f += 1;
      end = f < n && css[f] === ")" ? f + 1 : e + 1;
    } else {
      let e = k;
      while (e < n && css[e] !== ")" && !isWs(css[e])) {
        if (css[e] === "\\") {
          // CSS escape: `\X` or `\<hex>{1,6}` + optional single ws is ONE
          // token character — `url(\68 ttp://evil)` is an unquoted token
          // whose text starts "http". Stop-on-whitespace alone would end
          // the token at the escape and smuggle the scheme past scrutiny.
          e += 1;
          let hex = 0;
          while (e < n && hex < 6 && /[0-9a-fA-F]/.test(css[e]!)) {
            e += 1;
            hex += 1;
          }
          if (hex > 0 && e < n && isWs(css[e])) e += 1;
          else if (e < n) e += 1;
          tick();
          continue;
        }
        e += 1;
        tick();
      }
      target = css.slice(k, e);
      end = e < n && css[e] === ")" ? e + 1 : e;
    }
    closePendScan(end);
    if (!hasFetchableUrl(target)) emitStr(css.slice(at, end));
    else pendHostile = true; // whole declaration drops at flush (round-14)
    i = Math.max(end, k); // always progress
  }
  flushPend();
  return out;
}

/** scrubCss with the fail-closed budget: over-budget CSS is hostile by
 *  construction (no real icon sheet scans 400k steps) and yields "". */
function scrubCssBounded(css: string): string {
  try {
    return scrubCss(css);
  } catch (e) {
    if (e instanceof OverBudgetCss) return "";
    throw e;
  }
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
    const clean = scrubCssBounded(value).trim();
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
    const clean = scrubCssBounded(value).trim();
    if (clean === "") el.removeAttribute(name);
    else el.setAttribute(name, clean);
    return;
  }
  if (!URL_ATTRS.has(lower)) return; // inert attribute bearing URL-ish text
  // The single exception: htmlProfile anchors keep their href — but never a
  // javascript: one (DOMPurify drops those natively; this is the belt).
  // Anchor ACTIVATION is a user gesture, not render-path egress (accepted
  // posture, module header); svgProfile <a> keeps nothing (flag).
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
    const clean = scrubCssBounded(el.textContent ?? "");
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
