// `chart` fence renderer (design D3): model-authored vega-lite JSON,
// compiled and rasterized to SVG — never executed as JavaScript.
//
// Chain: JSON.parse -> structural validation -> vegaLite.compile ->
// vega View (rejecting loader, SVG renderer) -> runAsync -> toSVG ->
// shared svgProfile gate. Three reconciliations with the design text,
// all probed on the pinned 6.5.0/6.4.0:
//
// 1. `vegaLite.validate` no longer exists in vega-lite 6.x (removed from
//    src; only compile/normalize/util are exported — read the package).
//    `compile` itself is the structural gate: malformed specs throw
//    ("Invalid specification — …", "Invalid field type …") and the
//    reasons surface verbatim. (An ajv pass over the bundled schema was
//    rejected: a new dep + ~500KB schema + new Function codegen, for no
//    strictness compile doesn't already enforce on these fixtures.)
//
// 2. The rejecting loader is load-bearing, not ceremony: vega's default
//    ResourceLoader eagerly fetches any `data.url` in the compiled spec
//    the moment the view runs (memory #495), i.e. before any sanitizer
//    could ever see output.
//
// 3. A failed data load does NOT reject runAsync — the dataflow logs
//    "Loading failed" and continues with empty data (probed), which
//    would render a silent empty chart. So the loader also RECORDS the
//    attempted URL, and the renderer fails the fence on that witness
//    regardless of how the dataflow chooses to propagate the error.
//    Expression-level egress needs no runtime kill-switch: vega's
//    expression codegen rejects unknown functions at compile time
//    ("Unrecognized function: fetch") — probed, zero calls.
import * as vega from "vega";
import * as vegaLite from "vega-lite";
import { insertGraphic } from "../graphic";
import { RenderFallback } from "../types";

function firstLine(e: unknown): string {
  const msg = e instanceof Error ? e.message : String(e);
  return msg.length > 200 ? `${msg.slice(0, 197)}…` : msg;
}

// WHATWG-URL stripping semantics applied BEFORE any URL-shaped judgement
// (round-4 659 rebut, sanitize.ts has the same fold for CSS): URL parsing
// strips leading/trailing C0+space, removes NUL/TAB/LF/CR anywhere, and
// folds backslashes to `/` for special schemes — so a raw-text pattern
// alone is bypassable by `" https://host"`, `"h\ttps://host"`,
// `"https:\\host"`. An unparseable-after-strip string is just path text,
// which the non-absolute rule keeps local.
function normalizeRef(href: string): string {
  return href
    .replace(/^[\0-\x20]+|[\0-\x20]+$/g, "")
    .replace(/[\0\x09\x0a\x0d]/g, "")
    .replace(/\\/g, "/");
}

function isLocalRef(href: string): boolean {
  const u = normalizeRef(href);
  return (
    u === "" ||
    u.startsWith("#") ||
    /^data:/i.test(u) ||
    // `[/]{2}`, not `//`: the escaped pair `\/\//` leaves an adjacent
    // `//<flag>` in the minified bundle, which dist-scan's tokenizer can
    // leave visible as delimiter-pair noise (round-4). Same language.
    !/^(?:[a-z][a-z0-9+.-]*:)?[/]{2}/i.test(u)
  );
}

// Locate an egress surface in a compiled vega spec — at SCHEMA POSITIONS
// that can actually load resources, never as a blind key sweep (CodeRabbit
// round-7 101: a bar chart's DATA ROWS may legitimately carry fields named
// `type: "image"` or `url` — compile preserves values verbatim, and the
// old whole-tree key walk refused such a chart as "image mark").
// The loader-facing surfaces, per the pinned vega 6.4 renderer/loader:
//  - `marks[].type === "image"` (any nesting under group marks) — the
//    SVG renderer's ONLY fetching mark (Image.src, per vega-loader's
//    ImageLoader); refused outright, since even a refused image load
//    wedges toSVG (its load events never arrive — pinned by probe on
//    vega 6.4.1/jsdom). A bare string `mark: "image"` compiles to the
//    same type and is caught here too (the old key-sweep missed it).
//  - `marks[].encode.{enter,update}.href` / `properties.href` and
//    `title[].href` — the SVG renderer wraps a mark or title carrying
//    an href in an <a>, whose target fetches on activation.
//  - `data[].url` — eagerly fetched the moment the view runs (memory
//    #495); named in the message, mirroring the loader-side wording so
//    the fallback note is unchanged for data URLs.
// `data[].values` rows are NEVER scanned: a row field is data, not a
// directive. Local-ref data URLs stay on the loader path (the rejecting
// loader refuses them there with the same wording). Bounded node budget:
// a scan overflow refuses, never proceeds unchecked.
type SpecCtx = "spec" | "mark" | "data" | "title";

function findImageSurface(root: unknown): string | undefined {
  let budget = 20_000;
  const checkHref = (v: unknown): string | undefined => {
    if (typeof v === "string") return isLocalRef(v) ? undefined : v;
    if (v !== null && typeof v === "object" && "value" in (v as { value: unknown })) {
      const inner = (v as { value: unknown }).value;
      if (typeof inner === "string") return isLocalRef(inner) ? undefined : inner;
    }
    return undefined;
  };
  const walk = (node: unknown, ctx: SpecCtx): string | undefined => {
    if (--budget < 0) return "data URLs are not allowed: spec exceeds the scan budget";
    if (Array.isArray(node)) {
      for (const el of node) {
        const r = walk(el, ctx);
        if (r !== undefined) return r;
      }
      return undefined;
    }
    if (node === null || typeof node !== "object") return undefined;
    const obj = node as Record<string, unknown>;
    if (ctx === "spec") {
      return walk(obj.marks, "mark") ?? walk(obj.data, "data") ?? walk(obj.title, "title");
    }
    if (ctx === "mark") {
      if (obj.type === "image") return "image mark is not supported";
      const encode = obj.encode as Record<string, unknown> | undefined;
      const props = obj.properties as Record<string, unknown> | undefined;
      const bad =
        checkHref((encode?.enter as Record<string, unknown> | undefined)?.href) ??
        checkHref((encode?.update as Record<string, unknown> | undefined)?.href) ??
        checkHref(props?.href);
      if (bad !== undefined) return `data URLs are not allowed: ${bad}`;
      return walk(obj.marks, "mark"); // group marks nest children
    }
    if (ctx === "data") {
      const u = obj.url;
      if (typeof u === "string" && !isLocalRef(u)) return `data URLs are not allowed: ${u}`;
      return undefined; // `values` rows are data, not directives (101)
    }
    const th = checkHref(obj.href);
    return th === undefined ? undefined : `data URLs are not allowed: ${th}`;
  };
  return walk(root, "spec");
}

// Engine watchdog: a wedged run/toSVG must reject, not spin the render
// loop (D5's no-re-run posture). The timer is cleared the moment the
// engine settles, so a healthy render leaves nothing pending.
const RENDER_DEADLINE_MS = 10_000;
function withDeadline<T>(p: Promise<T>, what: string): Promise<T> {
  let t: ReturnType<typeof setTimeout> | undefined;
  const deadline = new Promise<never>((_, reject) => {
    t = setTimeout(() => reject(new Error(`${what} timed out — engine wedged`)), RENDER_DEADLINE_MS);
  });
  return Promise.race([p, deadline]).finally(() => clearTimeout(t)) as Promise<T>;
}

export async function render(source: string, el: HTMLElement): Promise<void> {
  let spec: unknown;
  try {
    spec = JSON.parse(source);
  } catch (e) {
    throw new RenderFallback(`chart: malformed JSON — ${firstLine(e)}`);
  }

  let compiled: unknown;
  try {
    compiled = vegaLite.compile(spec as never).spec;
  } catch (e) {
    throw new RenderFallback(`chart: invalid schema — ${firstLine(e)}`);
  }

  // Round-4 (659): image surfaces are refused STATICALLY, before the
  // View is ever constructed. Two reasons the loader-side gate alone is
  // not enough:
  //  1. The SVG renderer assigns a sanitized href to `Image.src` and
  //     awaits its load events; when the loader refuses, no load event
  //     ever arrives and toSVG never settles (probed on the pinned
  //     vega 6.4.1 under jsdom: runAsync resolves, toSVG hangs forever —
  //     a wedged render loop that re-runs the engine, the exact posture
  //     D5 forbids).
  //  2. vl-compile hands the loader the raw channel OBJECT
  //     (`{"value":"https://…"}`) for some encodings — stringified it
  //     would reach isLocalRef as "[object Object]" and the witness
  //     would name the object, not the URL.
  // Any `url` property or `type:"image"` in the compiled spec falls back
  // to source view; local-ref data URLs still ride the loader gate below.
  const imageSurface = findImageSurface(compiled);
  if (imageSurface !== undefined) {
    throw new RenderFallback(`chart: ${imageSurface}`);
  }

  // Per-render witness of any URL the spec asked the loader to fetch.
  // vega's async call surface — sanitize → load, plus the http/file
  // channels — is fully implemented: every channel refuses AND records.
  // `sanitize` is NOT a pass-through: SVG image rendering runs every
  // image URL through `loader.sanitize` and assigns the returned href to
  // an Image src (pinned vega-loader/src/loader.js — "Sanitize and load a
  // URL"; ImageLoader in the SVG renderer), so an `image` mark bypasses
  // `load`/`http`/`file` entirely and sanitize is the gate in front of
  // the request. It must reject, not filter (vega consumes the promise
  // value directly; returning null throws inside vega). Since round-4
  // the image surface is refused STATICALLY above, so this gate is the
  // runtime backstop for data-URL loads (which legitimately reach the
  // loader as strings).
  // The `*Async` variants are absent from the vega loader surface (the
  // typed `Loader` is exactly load/sanitize/http/file) — nothing on the
  // pinned surface calls them, and calling a missing method throws
  // (fail-closed), opening no fetch channel.
  let egress: string | undefined;
  const refuse = (href: string): never => {
    egress ??= String(href);
    throw new Error(`data URLs are not allowed: ${href}`);
  };
  const asHref = (uri: unknown): string =>
    uri !== null && typeof uri === "object" && "value" in (uri as { value: unknown })
      ? String((uri as { value: unknown }).value) // vl-compile can hand the loader a {value} channel object
      : String(uri);
  // Same-origin relatives, #fragments and data: pass the SANITIZE gate;
  // absolute and protocol-relative URLs refuse. The judgement runs on
  // the WHATWG-normalized form (module-level normalizeRef, round-4 659).
  // Note `load` refuses everything (charts never fetch, local or not):
  // sanitize passing a relative ref only means the SVG-image path's
  // sanitize call does not throw — the subsequent Image load is refused
  // statically above, so no load is ever attempted.
  const noEgress: vega.Loader = {
    load: async (href: string) => refuse(asHref(href)),
    sanitize: async (uri: string) => {
      const href = asHref(uri);
      if (!isLocalRef(href)) refuse(href);
      return { href };
    },
    http: () => refuse("(http channel)"),
    file: () => refuse("(file channel)"),
  };

  let view: vega.View;
  try {
    view = new vega.View(vega.parse(compiled as never), {
      loader: noEgress,
      renderer: "svg",
      logLevel: vega.None, // failures are reported as fallbacks, not console noise
    });
  } catch (e) {
    throw new RenderFallback(`chart: compile failed — ${firstLine(e)}`);
  }

  try {
    await withDeadline(view.runAsync(), "chart runAsync");
    // SVG export can itself initiate image loading, and vega catches
    // loader rejections internally — so the witness is re-checked AFTER
    // toSVG, before a single node is inserted. The deadline bounds any
    // engine wedge (image loads whose events never arrive, spin loops).
    const svg = await withDeadline(view.toSVG(), "chart toSVG");
    if (egress !== undefined) {
      throw new RenderFallback(`chart: data URLs are not allowed: ${egress}`);
    }
    insertGraphic(el, svg);
  } catch (e) {
    if (e instanceof RenderFallback) throw e;
    throw new RenderFallback(`chart: ${firstLine(e)}`);
  } finally {
    try {
      view.finalize();
    } catch {
      /* finalize is best-effort cleanup of timers/listeners */
    }
  }
}

