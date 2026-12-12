// Post-build byte scan (walking-skeleton spec: "No external asset host is
// referenced") + task 4.5's generic URL detector. Mirrors the CI scan step
// and fails closed the same way: an empty scan set is a failure, not a
// pass, and any fetchable-looking URL that is not on the pinned allowlist
// fails the build. Run after `vite build` so a CDN URL never waits for a
// CI round-trip to surface.
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";

// decodeURIComponent: .pathname is percent-encoded; a checkout under a
// path with spaces or non-ASCII would otherwise ENOENT here.
const dist = decodeURIComponent(new URL("../dist", import.meta.url).pathname);
const ALLOW_IN_WASM = /docs\.rs|rust-lang\.org/; // benign Rust panic strings

function walk(dir) {
  return readdirSync(dir).flatMap((name) => {
    const p = join(dir, name);
    return statSync(p).isDirectory() ? walk(p) : [p];
  });
}

const files = walk(dist);
const textFiles = files.filter((f) => /\.(js|css|html)$/.test(f));
const wasmFiles = files.filter((f) => f.endsWith(".wasm"));
if (textFiles.length === 0 || wasmFiles.length === 0) {
  console.error("scan-dist: empty scan set — build output missing?");
  process.exit(1);
}

// Task 4.4 coverage pin: every engine's lazy chunk must be inside the
// JS-text scan set. A chunk missing from dist is a build failure to
// prove, not a pass — e.g. the wasm-embedded viz-js bundle (1.3MB of
// engine JS is exactly what a byte scan exists to look at).
for (const engine of ["mermaid", "chart", "svg", "dot"]) {
  if (!textFiles.some((f) => new RegExp(`/${engine}-[^/]+\\.js$`).test(f))) {
    console.error(`scan-dist: engine chunk "${engine}" absent from scan set`);
    process.exit(1);
  }
}

let failed = false;

// 1. Host-name tripwire (walking-skeleton, kept per task 4.5).
for (const f of textFiles) {
  const hits = readFileSync(f, "utf8").match(/unpkg|jsdelivr|cdn\./g);
  if (hits) {
    console.error(`scan-dist: ${f}: CDN reference: ${[...new Set(hits)].join(", ")}`);
    failed = true;
  }
}

// 2. Generic fetchable-URL detector (task 4.5): every absolute
//    http(s):// URL, and every protocol-relative //host path — including
//    dotless hosts (`//localhost/x` resolves on every LAN), optional
//    :ports, and host-only URLs with no path. The boundary rule: `//`
//    must not be preceded by a word/URL char, so a bare `//x.y/` in
//    minified JS (division then comment: `a//comment`) can't trip, while
//    any string/call boundary (quote, backtick — a template literal is
//    fetchable too — paren, colon, comma, whitespace) does. Each accepted
//    string is pinned exactly, with its reason; anything unlisted fails
//    the build.
const ABS_URL = /https?:\/\/[^\s"'`)<>\\]{4,120}/g;
// Host chars exclude quotes/parens/brackets/whitespace/backslash (URL
// terminators in code); the dot is NOT required — `//intranet` is exactly
// as fetchable as `//intranet.com`: on the LAN deployment `//intranet`
// resolves through OS/DNS search domains and leaves the machine. A
// preceding COLON is not a boundary: `https://…` is the ABS_URL
// detector's job (its allowlist holds the exact strings; re-matching a
// mid-string tail would invent `//host/…` rows for already-adjudicated
// absolute URLs). Ports and the (optional) path are in scope:
// `//example.com:8443/x` and host-only `//localhost` are as fetchable as
// anything path-carrying.
//
// The minified-JS noise of dotless hosts — comment bodies, regex
// literals (`/\/\//g`) — is handled STRUCTURALLY, not by narrowing hosts
// fail-open: stripJsComments consumes whole tokens (strings and regex
// literals included) so a `//` INSIDE a string can never masquerade as a
// comment opener and a real URL string survives detection; regex-literal
// bodies are slash-blanked (matchers never fetch). What still survives
// and is NOT a host — POV-Ray object names (`//mist` in viz-js's style
// strings), CSS comment remnants in theme templates (`//stroke:`) — is
// excluded by HOST REALITY: a dotless protocol-relative URL is only
// ever fetchable if the "host" is a valid DNS name; anything else
// (punctuation, underscores, colons, invalid label chars) resolves
// nowhere and fetches nothing, while every real-world name form
// (`//intranet`, `//localhost:8443/x`, …) stays fully detected. The
// shapes are pinned in the self-test at the bottom.
const REL_CHAR = "[^\\s\"'`()<>\\[\\]{}\\\\$\\u3000\\uff08\\uff09/]";
const REL_PATH = "[^\\s\"'`()<>\\[\\]{}\\\\$\\u3000\\uff08\\uff09]*";
// The colon group admits a port OR userinfo (`:p@socks`, CodeRabbit F2):
// relHost then extracts the real host after the last `@`. A colon-only
// noise tail (`//,end:`) needs the token shapes the regex-blanking pass
// already guarantees in JS; CSS/HTML forms carry URLs, not object literals.
const REL_URL = new RegExp(
  `(?:^|[^A-Za-z0-9+.:-])\\/\\/${REL_CHAR}+(?::[^\\s"'()\`<>\\[\\]{}\\\\$]*)?(?:\\/${REL_PATH})?`,
  "gi",
);
const ABS_URL_TAIL = /https?:\/{2,}/gi;
// DNS-safe forms: any dotted host, or a dotless name that is a valid
// single DNS label (RFC1123 letters/digits/hyphen).
const FETCHABLE_HOST = /^[A-Za-z0-9]([A-Za-z0-9-]*[A-Za-z0-9])?(\.[A-Za-z0-9]([A-Za-z0-9-]*[A-Za-z0-9])?)*\.?$/;

const ALLOWED = new Map(
  Object.entries({
    // XML/Namespace constants: identifiers that merely use URL syntax;
    // nothing in the pipeline resolves them over the network.
    "http:///org/eclipse/emf/ecore/util/ExtendedMetaData": "XML namespace constant",
    // Vendor style-string remnants: POV-Ray scene object names in the
    // viz-js bundle and a commented-out CSS line in mermaid's theme
    // template. All three live in strings the pipeline never renders or
    // fetches (scene text / style text); `//mist`/`//gnd`/`//stroke:`
    // are host-SHAPED (a bare label resolves via LAN search domains),
    // so they are allowlisted-by-adjudication, not exempted by shape —
    // the same posture as the vendor comment links above.
    "//mist": "viz-js POV-Ray scene object name (style string, never fetched)",
    "//gnd": "viz-js POV-Ray scene object name (style string, never fetched)",
    "//stroke:": "mermaid theme template CSS comment text (style string, never fetched)",
    "http://www.eclipse.org/elk/ElkGraph": "XML namespace constant",
    "http://www.eclipse.org/emf/2002/Ecore": "XML namespace constant",
    "http://www.eclipse.org/emf/2003/XMLType": "XML namespace constant",
    "http://www.w3.org/1998/Math/MathML": "XML namespace constant",
    "http://www.w3.org/1999/xhtml": "XML namespace constant",
    "http://www.w3.org/1999/xlink": "XML namespace constant",
    "http://www.w3.org/2000/svg": "XML namespace constant",
    "http://www.w3.org/2000/xmlns/": "XML namespace constant",
    "http://www.w3.org/2001/XMLSchema#boolean": "XML namespace constant",
    "http://www.w3.org/2001/XMLSchema#byte": "XML namespace constant",
    "http://www.w3.org/2001/XMLSchema#decimal": "XML namespace constant",
    "http://www.w3.org/2001/XMLSchema#double": "XML namespace constant",
    "http://www.w3.org/2001/XMLSchema#float": "XML namespace constant",
    "http://www.w3.org/2001/XMLSchema#hexBinary": "XML namespace constant",
    "http://www.w3.org/2001/XMLSchema#int": "XML namespace constant",
    "http://www.w3.org/2001/XMLSchema#integer": "XML namespace constant",
    "http://www.w3.org/2001/XMLSchema#long": "XML namespace constant",
    "http://www.w3.org/2001/XMLSchema#short": "XML namespace constant",
    "http://www.w3.org/2001/XMLSchema#string": "XML namespace constant",
    "http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd": "XML namespace constant",
    "http://www.w3.org/XML/1998/namespace": "XML namespace constant",
    // Parser-library error-message doc links (chevrotain/langium inside
    // the mermaid chunk): shown in console diagnostics only, never fetched.
    "https://chevrotain.io/docs/FAQ.html#NUMERICAL_SUFFIXES": "engine error-message doc link",
    "https://chevrotain.io/docs/changes/BREAKING_CHANGES.html#_4-0-0": "engine error-message doc link",
    "https://chevrotain.io/docs/changes/BREAKING_CHANGES.html#_6-0-0": "engine error-message doc link",
    "https://chevrotain.io/docs/guide/internals.html#grammar-recording": "engine error-message doc link",
    "https://chevrotain.io/docs/guide/resolving_grammar_errors.html#AMBIGUOUS_ALTERNATIVES": "engine error-message doc link",
    "https://chevrotain.io/docs/guide/resolving_grammar_errors.html#COMMON_PREFIX": "engine error-message doc link",
    "https://chevrotain.io/docs/guide/resolving_grammar_errors.html#IGNORING_AMBIGUITIES": "engine error-message doc link",
    "https://chevrotain.io/docs/guide/resolving_lexer_errors.html#ANCHORS": "engine error-message doc link",
    "https://chevrotain.io/docs/guide/resolving_lexer_errors.html#COMPLEMENT": "engine error-message doc link",
    "https://chevrotain.io/docs/guide/resolving_lexer_errors.html#CUSTOM_LINE_BREAK": "engine error-message doc link",
    "https://chevrotain.io/docs/guide/resolving_lexer_errors.html#CUSTOM_OPTIMIZE": "engine error-message doc link",
    "https://chevrotain.io/docs/guide/resolving_lexer_errors.html#IDENTIFY_TERMINATOR": "engine error-message doc link",
    "https://chevrotain.io/docs/guide/resolving_lexer_errors.html#LINE_BREAKS": "engine error-message doc link",
    "https://chevrotain.io/docs/guide/resolving_lexer_errors.html#MISSING_LINE_TERM_CHARS": "engine error-message doc link",
    "https://chevrotain.io/docs/guide/resolving_lexer_errors.html#REGEXP_PARSING": "engine error-message doc link",
    "https://chevrotain.io/docs/guide/resolving_lexer_errors.html#UNICODE_OPTIMIZE": "engine error-message doc link",
    "https://chevrotain.io/docs/guide/resolving_lexer_errors.html#UNREACHABLE": "engine error-message doc link",
    "https://langium.org/docs/reference/configuration-services/#resolving-cyclic-dependencies": "engine error-message doc link",
    // Attribution / comment / release-note strings in vendor bundles.
    "https://en.wikipedia.org/wiki/LL_parser#Left_factoring.": "vendor comment link",
    "https://github.com/chevrotain/chevrotain/issues": "vendor attribution line",
    "https://github.com/chevrotain/chevrotain/issues/564#issuecomment-349062346": "vendor comment link",
    "https://github.com/highlightjs/highlight.js/issues/2277": "vendor comment link",
    "https://github.com/highlightjs/highlight.js/wiki/security": "vendor comment link",
    "https://github.com/markedjs/marked.": "vendor attribution line",
    "https://github.com/mermaid-js/mermaid/issues": "vendor attribution line",
    "https://github.com/mermaid-js/mermaid/issues.": "vendor attribution line",
    "https://github.com/mermaid-js/mermaid/releases/tag/v11.0.0": "vendor release-note string",
    "https://github.com/vega/vega-lite/issues/2415": "vendor comment link",
    "https://rolldown.rs/in-depth/bundling-cjs#require-external-modules": "bundler comment link",
    // vega schema id: a constant in compiled specs, never fetched (the
    // chart renderer's rejecting Loader proves the fetch channel closed).
    "https://vega.github.io/schema/vega/v6.json": "schema id constant",
  }),
);

// Token-aware comment stripper: removes // and /* */ comment BODIES while
// preserving string literals and regex-literal text, so a `//` inside a
// string ("1 // 2") can never masquerade as a comment opener and a real
// URL string survives detection. Regex literals are kept verbatim (their
// text can contain `//` that no code ever fetches; the inert-host rule
// below plus the self-test pin the residual shapes).
// `)` is a regex position as often as a division one: `if(a)/re/.test(x)`
// (CodeRabbit F1) must be recognized as a regex or its trailing slash
// pair fakes a line-comment and erases the rest of the line, hiding real
// URL strings. Bare quotes CAN live in real minified regexes (CSV
// splitters like `/(,(?=(?:(?:[^"]*"){2})*[^"]*$)/`), so NO single
// quote-policy tokenizes vendor JS correctly (round-3: quote-blind alone
// misread `f(a)/"2/3";fetch("//evil…")` as regex+comment and erased the
// fetch; quote-stopping alone misreads the CSV splitter). The scanner
// runs BOTH tokenizations and merges per character: text drops only if
// BOTH readings call it a comment (a URL after ordinary division
// survives the quote-blind reading's false line-comment — CodeRabbit F1),
// and regex-body slash noise blanks only when BOTH readings recognize
// the regex (round-4 545: the quote-blind reading misreads
// `(1)/[fetch("//evil…")]/2` as a regex whose "body" is a string;
// blanking on either reading erased that URL — a string claim under ANY
// reading now survives). The residual cost is quote-broken regexes with
// literal `/` keeping host-shaped noise — a LOUD build failure to
// adjudicate, never a silent miss.
// URL slashes made of two regex DELIMITERS stay visible even to the
// misreading mode — only body bytes blank.
const REGEX_OK_AFTER = new Set(["", "(", ",", "=", ":", "[", "!", "&", "|", "?", "{", "}", ";", "+", "-", "*", "%", "<", ">", "~", "^", "/", ")"]);

/** Tokenizer actions over `src`: 0 = keep, 1 = blank (regex-body
 *  slash), 2 = drop (comment body). `quoteAware` stops the regex
 *  close-scan at a quote/backtick (a regex with a bare quote then reads
 *  as division + strings instead). */
function jsTokenActions(src, quoteAware) {
  const n = src.length;
  const act = new Uint8Array(n);
  let i = 0;
  let prev = "";
  while (i < n) {
    const c = src[i];
    if (c === "/" && src[i + 1] === "/") {
      while (i < n && src[i] !== "\n") {
        act[i] = 2;
        i += 1;
      }
      continue;
    }
    if (c === "/" && src[i + 1] === "*") {
      const end = src.indexOf("*/", i + 2);
      const stop = end === -1 ? n : end + 2;
      for (let k = i; k < stop; k += 1) act[k] = 1;
      i = stop;
      continue;
    }
    if (c === '"' || c === "'" || c === "`") {
      i += 1; // strings are KEPT (their URLs fetch); just find the end
      while (i < n) {
        if (src[i] === "\\") {
          i += 2;
          continue;
        }
        const d = src[i];
        i += 1;
        if (d === c) break;
        if (c !== "`" && d === "\n") break; // unterminated-string safety
      }
      prev = c;
      continue;
    }
    if (c === "/" && REGEX_OK_AFTER.has(prev)) {
      let j = i + 1;
      let cls = false;
      let ok = false;
      while (j < n) {
        const d = src[j];
        if (d === "\\") {
          j += 2;
          continue;
        }
        if (d === "\n") break;
        if (quoteAware && (d === '"' || d === "'" || d === "`")) break;
        if (d === "[") cls = true;
        else if (d === "]") cls = false;
        else if (d === "/" && !cls) {
          ok = true;
          break;
        }
        j += 1;
      }
      if (ok) {
        // ALL body slashes blank, escaped or not: `\/` kept verbatim forms
        // an adjacent `//` against the closing delimiter (old stripper
        // deleted the escaped slash for the same reason). Body slashes
        // are matcher bytes, never fetch targets.
        for (let k = i + 1; k < j; k += 1) {
          if (src[k] === "/") act[k] = 1; // regex-body slash -> `_`
        }
        j += 1;
        while (j < n && /[a-z]/i.test(src[j])) j += 1;
        i = j;
        prev = "/";
        continue;
      }
    }
    if (!/\s/.test(c)) prev = c;
    i += 1;
  }
  return act;
}

function stripJsComments(src) {
  const a = jsTokenActions(src, false);
  const b = jsTokenActions(src, true);
  let out = "";
  for (let i = 0; i < src.length; i += 1) {
    const x = a[i];
    const y = b[i];
    if (x === 2 && y === 2) continue; // comment under BOTH readings
    if (x === 1 && y === 1) {
      out += "_"; // regex-body noise under BOTH readings. Round-4 545: the
      continue; // merge demands AGREEMENT — a lone misread may not blank a
    } // span the other reading claims as string. `(1)/[fetch("//evil…")]/2`
    out += src[i]; // is read as a regex by the quote-blind pass (the class
    // is balanced, the string's quotes never stop it) but as division +
    // string by the quote-aware one; blank-on-EITHER silently erased the
    // URL. Uncontested regexes blank under both passes anyway; the shapes
    // that now keep their slashes are quote-broken regexes containing
    // literal `/` — host-shaped NOISE that fails the build LOUDLY for
    // allowlist adjudication, never a silent miss.
  }
  return out;
}

/** WHATWG host parsing percent-decodes (and lowercases): `//%31%32%37.0.0.1`
 *  IS `//127.0.0.1` to the resolver, so host/port VALIDATION must run on
 *  the decoded authority (CodeRabbit round-7 346: the literal-only host
 *  regex rejected the encoded form and the URL vanished unflagged). The
 *  exact-string ALLOWED check keeps running on the ORIGINAL text: an
 *  encoded look-alike never slips onto the allowlist by inheritance. */
function decodeAuthChars(auth) {
  return auth
    .replace(/%([0-9a-fA-F]{2})/g, (_w, h) => String.fromCharCode(parseInt(h, 16)))
    .toLowerCase();
}

/** Protocol-relative AUTHORITY per WHATWG: run to the first `/ ? #`,
 *  userinfo ends at the LAST `@`, port after the first `:` (CodeRabbit
 *  F2: `//assets.example#icon` is host `assets.example` — a fragment
 *  does not unmake an authority; the old cut on `[#]`-less search let
 *  `#`/userinfo ride into the host filter and the URL vanished). */
function relHost(url) {
  const rest = url.slice(2);
  const cut = rest.search(/[/?#]/);
  let auth = cut === -1 ? rest : rest.slice(0, cut);
  const at = auth.lastIndexOf("@");
  if (at !== -1) auth = auth.slice(at + 1);
  const port = auth.indexOf(":");
  return decodeAuthChars(port === -1 ? auth : auth.slice(0, port));
}

/** Text after the first `:` of the authority (userinfo-aware), i.e. the
 *  candidate port. Empty string when the authority carries no colon.
 *  Percent-decoded like the host: `%38383` is port 8080 to the resolver. */
function relPort(url) {
  const rest = url.slice(2);
  const cut = rest.search(/[/?#]/);
  let auth = cut === -1 ? rest : rest.slice(0, cut);
  const at = auth.lastIndexOf("@");
  if (at !== -1) auth = auth.slice(at + 1);
  const colon = auth.indexOf(":");
  return colon === -1 ? "" : decodeAuthChars(auth.slice(colon + 1));
}

/** Fetchable iff the authority has a NUMERIC port, or the host parses as
 *  a DNS name (bare labels included — LAN search domains). The former
 *  blanket `url.includes(":")` bypass treated ANY colon — a keyword
 *  fragment's trailing colon (`//,keywords:`), a path colon — as a port:
 *  round-4 detector review found it admitting tokenizer noise while a
 *  WHATWG port is only ever digits. A non-numeric port (`//,contains:S`)
 *  rescinds the bypass and falls back to the host rule. */
function fetchableRel(url) {
  const port = relPort(url);
  if (/^\d+$/.test(port)) return true;
  return FETCHABLE_HOST.test(relHost(url));
}

/** CSS comment stripper: block-comment bodies only (string-aware — quotes
 *  may contain block openers), no line-comment rule (CSS has no `//`;
 *  CodeRabbit F3: applying the JS rule deleted `url(//evil.invalid/x.png)`
 *  as a "comment"). */
function stripCssComments(src) {
  let out = "";
  let i = 0;
  const n = src.length;
  while (i < n) {
    const c = src[i];
    if (c === "/" && src[i + 1] === "*") {
      const end = src.indexOf("*/", i + 2);
      i = end === -1 ? n : end + 2;
      out += " ";
      continue;
    }
    if (c === '"' || c === "'") {
      out += c;
      i += 1;
      while (i < n) {
        if (src[i] === "\\") {
          out += src.slice(i, i + 2);
          i += 2;
          continue;
        }
        out += src[i];
        if (src[i] === c) {
          i += 1;
          break;
        }
        i += 1;
      }
      continue;
    }
    out += c;
    i += 1;
  }
  return out;
}

/** HTML preprocessing: drop `<!-- -->` outside script/style; route
 *  <script> bodies through the JS stripper and <style> bodies through the
 *  CSS stripper; tag text (attribute URLs!) is kept whole (CodeRabbit F3:
 *  `<img src=https://evil>` must stay visible; the JS line-comment rule
 *  applied to HTML deleted it). Comment detection is TAG-AWARE (round-7
 *  399): `<!--` inside a quoted attribute value is attribute text, not a
 *  comment opener — a regex strip let `<div title="<!--"><img
 *  src="//live.invalid/x">` erase the image URL. Real comments (in data
 *  state, between tags) still drop. */
function stripHtmlComments(src) {
  let out = "";
  let i = 0;
  const re = /<(script|style)\b[^>]*>([\s\S]*?)<\/\1\s*>/gi;
  let m;
  const clean = (seg) => {
    let s = "";
    let k = 0;
    const n = seg.length;
    while (k < n) {
      const lt = seg.indexOf("<", k);
      if (lt === -1) {
        s += seg.slice(k);
        break;
      }
      s += seg.slice(k, lt); // data text before the marker
      if (seg.startsWith("<!--", lt)) {
        const end = seg.indexOf("-->", lt + 4);
        k = end === -1 ? n : end + 3;
        s += " ";
        continue;
      }
      if (seg.startsWith("<!", lt)) {
        const end = seg.indexOf(">", lt); // doctype-ish: drop to '>'
        k = end === -1 ? n : end + 1;
        s += " ";
        continue;
      }
      let j = lt + 1; // inside a tag: run to the first UNQUOTED '>'
      let q = "";
      while (j < n) {
        const c = seg[j];
        if (q !== "") {
          if (c === q) q = "";
        } else if (c === '"' || c === "'") q = c;
        else if (c === ">") break;
        j += 1;
      }
      s += seg.slice(lt, Math.min(j, n)); // tag kept whole, URLs visible
      // The '>' itself must leave a boundary character: eating it fuses
      // an unquoted attribute's tail with following text (round-12 7844:
      // `<img src=//evil.invalid>!` became `//evil.invalid!`, a host the
      // fetchability gate rejects, silently hiding the URL). '>' is not
      // a host character, so including it ends the URL match cleanly.
      if (j < n) s += ">";
      k = j + 1;
    }
    return s;
  };
  while ((m = re.exec(src)) !== null) {
    out += clean(src.slice(i, m.index));
    out += clean(m[0].slice(0, m[0].indexOf(">") + 1));
    out += m[1].toLowerCase() === "script" ? stripJsComments(m[2]) : stripCssComments(m[2]);
    i = m.index + m[0].length;
  }
  out += clean(src.slice(i));
  return out;
}

/** Comment preprocessing selected BY ASSET LANGUAGE (CodeRabbit F3). */
function preprocessFor(file, raw) {
  if (/\.m?js$/.test(file) || /\.js$/.test(file)) return stripJsComments(raw);
  if (/\.css$/.test(file)) return stripCssComments(raw);
  if (/\.html?$/.test(file)) return stripHtmlComments(raw);
  return raw;
}

function scanText(file, raw) {
  const source = preprocessFor(file, raw);
  const found = [...source.matchAll(ABS_URL)].map((m) => m[0]);
  // Blank ABSOLUTE forms before the REL pass (the ABS detector has
  // already adjudicated them; malformed empty-authority `http:///x` is
  // un-fetchable but its `//x` tail must not invent a protocol-relative
  // row for text the ABS pass saw whole).
  const relSource = source
    .replace(ABS_URL, " ABS ")
    .replace(/https?:\/{2,}/gi, " ABS ");
  const rels = [...relSource.matchAll(REL_URL)].map((m) =>
    m[0].replace(/^[^A-Za-z0-9+.-]|^:/, ""),
  );
  for (const url of [...found, ...rels]) {
    // A protocol-relative URL is fetchable only if its host is a real
    // DNS name or its authority carries a numeric port; punctuation-
    // shaped strings (`//$`, object names like `//mist` minus the
    // adjudicated residue) resolve nowhere. See fetchableRel.
    if (!fetchableRel(url)) continue;
    if (ALLOWED.has(url)) continue;
    console.error(
      `scan-dist: ${file}: fetchable URL not on the allowlist: ${url.slice(0, 100)}`,
    );
    failed = true;
  }
}

for (const f of textFiles) {
  scanText(f, readFileSync(f, "utf8"));
}

// ---- detector self-test (fail closed, CodeRabbit 623) ---------------------
// The shapes the dotless/port/host-only widening exists to catch, pinned
// against BOTH regressions: silent misses (fail open) and the comment/
// string noise the naive matcher used to drown in. A miss here fails the
// build even if the shipped dist happens to be clean.
{
  const scan = (s) => {
    const stripped = stripJsComments(s)
      .replace(ABS_URL, " ABS ")
      .replace(ABS_URL_TAIL, " ABS ");
    return [...stripped.matchAll(REL_URL)]
      .map((m) => m[0].replace(/^[^A-Za-z0-9+.-]|^:/, ""))
      .filter(fetchableRel);
  };
  const mustHit = [
    ['x="//example.com:8443/x"', "//example.com:8443/x"],
    ['fetch("//localhost/x")', "//localhost/x"],
    ['s="//intranet"', "//intranet"],
    ["`//evil.io/p`", "//evil.io/p"],
    ['x="//EXAMPLE.COM/x"', "//EXAMPLE.COM/x"],
    ["v=`//evil.host${p}`", "//evil.host"], // template-literal URL still trips
    ['s="//evil:8443"', "//evil:8443"], // port form, dotless
    // Round-4 545: quote-blind reads the array as a regex class, the
    // quote-aware pass claims division + string — the string claim wins,
    // the URL must stay visible.
    ['(1)/[fetch("//evil.invalid/x")]/2;', "//evil.invalid/x"],
    // Round-7 346: the resolver percent-decodes the authority; host
    // validation must see what the resolver sees.
    ['fetch("//%31%32%37.0.0.1/probe:x")', "//%31%32%37.0.0.1/probe:x"],
    ['fetch("//%65vil.invalid/x")', "//%65vil.invalid/x"],
  ];
  for (const [src, want] of mustHit) {
    if (!scan(src).includes(want)) {
      console.error(`scan-dist self-test: MISSED ${want} in ${src}`);
      failed = true;
    }
  }
  if (scan("a//b").length !== 0) {
    console.error("scan-dist self-test: false positive on `a//b`");
    failed = true;
  }
  // Round-4: a colon only counts as a port when digits follow it (WHATWG).
  // Keyword/fragment-shaped residue from the tokenizer (`//,keywords:`) and
  // non-numeric port tails must not ride the old blanket colon bypass...
  if (scan("illegal:/[{}]|<\\//,keywords:{a:1}").length !== 0) {
    console.error("scan-dist self-test: regex-delimiter residue `//,keywords:` must not trip");
    failed = true;
  }
  if (scan('"x",contains:S//,contains:Sq').length !== 0) {
    console.error("scan-dist self-test: non-numeric port tail must not trip");
    failed = true;
  }
  // ...while every real port/host form still trips, dotless included.
  if (!scan('x="//ho_st:8443/p"').includes("//ho_st:8443/p")) {
    console.error("scan-dist self-test: numeric port on a host-rule-exempt authority must trip");
    failed = true;
  }
  if (!scan('x="//stroke:"').includes("//stroke:")) {
    console.error("scan-dist self-test: dotless label with empty port must still trip (allowlist decides)");
    failed = true;
  }
  if (scan('"x=http:///org/eclipse/MetaData"').length !== 0) {
    console.error("scan-dist self-test: empty-authority ABS must not invent a REL row");
    failed = true;
  }
  if (scan("COMMENT(`///`,`$`)").length !== 0) {
    console.error("scan-dist self-test: `///` must not match");
    failed = true;
  }
  if (scan('/* //comment.invalid/x */ "ok"').length !== 0) {
    console.error("scan-dist self-test: comment body must not trip");
    failed = true;
  }
  if (scan('t = "x=1 // stroke:"; s = "//$"').length !== 0) {
    console.error("scan-dist self-test: string-internal comment-like text must not trip");
    failed = true;
  }
  if (!scan('q = "1 // 2"; fetch("//caught.invalid")').includes("//caught.invalid")) {
    console.error("scan-dist self-test: a string containing // must not blind the scan");
    failed = true;
  }
  if (!scan('s = "$"; t = fetch("//evil")').includes("//evil")) {
    console.error("scan-dist self-test: an inert host must not blind the scan");
    failed = true;
  }
  if (scan('x = /\\/\\//g; y = "http://ok.example/p" // tail').length !== 0) {
    console.error("scan-dist self-test: regex literals and allowed URLs must not trip");
    failed = true;
  }
  // Round-2 pins (CodeRabbit F1/F2/F3).
  const scanAs = (file, s) => {
    const stripped = preprocessFor(file, s)
      .replace(ABS_URL, " ABS ")
      .replace(ABS_URL_TAIL, " ABS ");
    return [...stripped.matchAll(REL_URL)]
      .map((m) => m[0].replace(/^[^A-Za-z0-9+.-]|^:/, ""))
      .filter(fetchableRel);
  };
  if (!scan("if(a)/\\/\\//.test(s);fetch(\"//evil.invalid/x\")").includes("//evil.invalid/x")) {
    console.error("scan-dist self-test: regex after control-flow paren must not eat the fetch");
    failed = true;
  }
  if (scan('f(a)/"//evil.invalid"').length === 0) {
    console.error("scan-dist self-test: division before a URL string must stay detected");
    failed = true;
  }
  if (scan('x = /["\']/; fetch("//quote.invalid")').length === 0) {
    console.error("scan-dist self-test: URL after a quote-bearing regex must survive");
    failed = true;
  }
  // Round-3 pins (CodeRabbit F1 residual): URLs after ORDINARY division
  // must survive — a character drops only when BOTH tokenizations read it
  // as a comment, so the quote-blind false line-comment after a division
  // cannot erase the fetch, while regex-body noise still blanks when
  // EITHER tokenization recognizes the regex.
  if (!scan('f(a)/"2/3";fetch("//evil.invalid/x")').includes("//evil.invalid/x")) {
    console.error("scan-dist self-test: division-then-string must not erase a later fetch");
    failed = true;
  }
  if (!scan('a(b)/2;fetch("//evil.invalid/x")').includes("//evil.invalid/x")) {
    console.error("scan-dist self-test: division must not swallow a fetch via far-slash regex");
    failed = true;
  }
  if (scan('x = s.split(/(,(?=(?:(?:[^"]*"){2})*[^"]*$)/);y=1').length !== 0) {
    console.error("scan-dist self-test: the bare-quote CSV splitter regex must not produce a hit");
    failed = true;
  }
  if (!scan('if(a)/"x"/.test(s)&&fetch("//evil.invalid")').includes("//evil.invalid")) {
    console.error("scan-dist self-test: regex containing a quoted slash must still let a fetch through");
    failed = true;
  }
  if (!scan('fetch("//assets.example#icon")').some((u) => u.startsWith("//assets.example"))) {
    console.error("scan-dist self-test: fragment must not hide the REL host");
    failed = true;
  }
  if (!scan('fetch("//u:p@socks.invalid/x")').some((u) => u.startsWith("//u:p@socks.invalid"))) {
    console.error("scan-dist self-test: userinfo must not hide the REL host");
    failed = true;
  }
  if (scanAs("a.css", ".x{background:url(//evil.invalid/x.png)}").length === 0) {
    console.error("scan-dist self-test: CSS url(//…) must survive CSS preprocessing");
    failed = true;
  }
  if (scanAs("a.css", "/* background:url(//commented.invalid) */ .x{color:red}").length !== 0) {
    console.error("scan-dist self-test: CSS comment bodies must still be stripped");
    failed = true;
  }
  if (scanAs("a.html", '<!-- <img src="//commented.invalid"> --><img src="//live.invalid/x">').length === 0) {
    console.error("scan-dist self-test: live HTML attribute URL must survive comment stripping");
    failed = true;
  }
  if (scanAs("a.html", "<style>.x{background:url(//css-in-html.invalid)}</style>").length === 0) {
    console.error("scan-dist self-test: <style> URL must survive HTML preprocessing");
    failed = true;
  }
  if (scanAs("a.html", '<script>if(a)/\\/\\//.test(s);fetch("//js-in-html.invalid")</script>').length === 0) {
    console.error("scan-dist self-test: inline <script> must get JS handling inside HTML");
    failed = true;
  }
  // Round-7 399: `<!--` INSIDE a quoted attribute is attribute text, not
  // a comment opener — it must not erase a later real URL. A real
  // comment still drops.
  if (scanAs("a.html", '<div title="<!--"><img src="//live.invalid/x"></div>').length === 0) {
    console.error("scan-dist self-test: comment-like attribute text must not hide a live URL");
    failed = true;
  }
  if (scanAs("a.html", '<div><!-- <img src="//commented.invalid"> --><p>x</p></div>').length !== 0) {
    console.error("scan-dist self-test: real HTML comments must still be removable");
    failed = true;
  }
  // Round-12 7844: an UNQUOTED attribute's '>' must survive tag stripping
  // as a delimiter. Eating it fused the tail text into the tag
  // (`<img src=//evil.invalid>!` -> `//evil.invalid!`), a host the
  // fetchability gate rejects — the URL vanished silently.
  if (scanAs("a.html", "<img src=//evil.invalid>!").length === 0) {
    console.error("scan-dist self-test: '>' delimiter must survive unquoted-attribute tag stripping");
    failed = true;
  }
  // Backslash forms (`/\\evil`) are deliberately NOT added to the file
  // scanner: `"[\\s\\S]"` regex sources are dense in vendor bundles and the
  // backslash pair misreads as a host opener — the live-path defense for
  // that class is the sanitizer (sanitize.ts folds backslashes before the
  // PROTOCOL_RELATIVE test); a file that literally ships fetch("/\\evil")
  // would also ship the `//` sibling in minified form.
}

for (const f of wasmFiles) {
  const runs = readFileSync(f)
    .toString("latin1")
    .match(/https?:\/\/[^\s"']+/g)
    ?.filter((u) => !ALLOW_IN_WASM.test(u));
  if (runs && runs.length > 0) {
    console.error(`scan-dist: ${f}: fetchable URL in wasm: ${runs[0].slice(0, 80)}`);
    failed = true;
  }
}
if (failed) process.exit(1);
console.log(
  `scan-dist: ${textFiles.length} text + ${wasmFiles.length} wasm assets, ` +
    `${ALLOWED.size} allowlisted inert strings, zero unlisted URLs`,
);
