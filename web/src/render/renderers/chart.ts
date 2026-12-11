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

  // Per-render witness of any URL the spec asked the loader to fetch.
  // vega's async call surface — sanitize → load, plus the http/file
  // channels — is fully implemented: every channel refuses AND records.
  // `sanitize` is NOT a pass-through: SVG image rendering runs every
  // image URL through `loader.sanitize` and assigns the returned href to
  // an Image src (pinned vega-loader/src/loader.js — "Sanitize and load a
  // URL"; ImageLoader in the SVG renderer), so an `image` mark bypasses
  // `load`/`http`/`file` entirely and sanitize is the ONLY gate in front
  // of the request. It must reject, not filter (vega consumes the promise
  // value directly; returning null throws inside vega).
  // The `*Async` variants are absent from the vega loader surface (the
  // typed `Loader` is exactly load/sanitize/http/file) — nothing on the
  // pinned surface calls them, and calling a missing method throws
  // (fail-closed), opening no fetch channel.
  let egress: string | undefined;
  const refuse = (href: string): never => {
    egress ??= String(href);
    throw new Error(`data URLs are not allowed: ${href}`);
  };
  // Same-origin relatives, #fragments and data: pass; absolute and
  // protocol-relative URLs are what an image mark would fetch.
  const isLocalRef = (href: string): boolean =>
    href === "" ||
    href.startsWith("#") ||
    /^data:/i.test(href) ||
    !/^(?:[a-z][a-z0-9+.-]*:)?\/\//i.test(href);
  const noEgress: vega.Loader = {
    load: async (href: string) => refuse(href),
    sanitize: async (uri: string) => {
      const href = String(uri);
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
    await view.runAsync();
    // SVG export can itself initiate image loading, and vega catches
    // loader rejections internally — so the witness is re-checked AFTER
    // toSVG, before a single node is inserted.
    const svg = await view.toSVG();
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

