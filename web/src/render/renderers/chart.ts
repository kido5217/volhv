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
  // channels — is fully implemented: every channel refuses AND records
  // (sanitize passes through so `load` is where the data path is
  // funnelled). The `*Async` variants are absent from the vega loader
  // surface (the typed `Loader` is exactly load/sanitize/http/file) —
  // nothing on the pinned surface calls them, and calling a missing
  // method throws (fail-closed), opening no fetch channel.
  let egress: string | undefined;
  const refuse = (href: string): never => {
    egress ??= String(href);
    throw new Error(`data URLs are not allowed: ${href}`);
  };
  const noEgress: vega.Loader = {
    load: async (href: string) => refuse(href),
    sanitize: async (uri: string) => ({ href: uri }),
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
    if (egress !== undefined) {
      throw new RenderFallback(`chart: data URLs are not allowed: ${egress}`);
    }
    insertGraphic(el, await view.toSVG());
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

