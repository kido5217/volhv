// Engine-render network denial (CodeRabbit 7669 class): a window-scoped
// guard that makes the render-path network channels FAIL during an engine
// call, then restores. Mechanism-independent by construction — it does not
// enumerate engine features, it closes the channels any of them would use:
//   • `new Image()` — mermaid's `imageSquare` shape runs
//     `img.src = node.img` with no securityLevel filtering (pinned 12.4.1
//     chunk-57UP3UTE.mjs:2865), and the node's `@{ img: … }` source is
//     model text the strict policy never rewrites;
//   • `fetch` / `XMLHttpRequest` — mermaid iconPacks (deep-mergeable via a
//     `%%{init}%%` directive, memory #574) fetch pack JSON at render time.
// A denied attempt THROWS (loud): the engine call rejects and the renderer
// turns it into a visible RenderFallback — never a silently image-less
// render, per D2's ban on blank silence.
//
// The patch replaces the LIVE globals for the duration of `fn`. Renderers
// that use this MUST serialize engine calls against it (a second
// concurrent render would see the restored globals mid-flight).

// Denied at CONSTRUCTION, not at `.src`: an engine cannot reach a denied
// channel through any path without first constructing it, and the failure
// is deterministic in every environment (a `.src`-setter guard cannot be
// proven headlessly — jsdom's Image dies at `decode()` before any browser
// fetch would happen; probe-verified).
// Round-5 probe: `new Image` is NOT the only JS img-construction channel —
// the KaTeX bundle inside mermaid builds its `Img` atom via
// `document.createElement("img")` (mermaid.js:10932, katex mjs:890). That
// atom is unreachable under the shipped config (`\includegraphics` needs
// `trust:true`; pinned), but the guard is the choke point, so `img`
// construction is denied through BOTH channels regardless of engine
// configuration drift.
class DeniedImage {
  constructor() {
    throw new Error("network reference denied (Image)");
  }
}

class DeniedXHR {
  constructor() {
    throw new Error("network reference denied (XMLHttpRequest)");
  }
}

export async function withNetworkDenial<T>(fn: () => Promise<T>): Promise<T> {
  const w = globalThis as unknown as Record<string, unknown>;
  const doc = w.document as { createElement: Document["createElement"] } | undefined;
  const savedImage = w.Image;
  const savedFetch = w.fetch;
  const savedXhr = w.XMLHttpRequest;
  const savedCreateElement = doc ? doc.createElement : undefined;
  w.Image = DeniedImage;
  w.fetch = (): Promise<never> =>
    Promise.reject(new Error("network reference denied (fetch)"));
  w.XMLHttpRequest = DeniedXHR;
  if (doc) {
    // `createElement` is called as a method — bind the real one first so
    // the delegating stub keeps the document receiver (jsdom requires it).
    const real = doc.createElement.bind(doc);
    doc.createElement = (<T extends keyof HTMLElementTagNameMap>(
      tag: T,
      options?: ElementCreationOptions,
    ): HTMLElement => {
      if (typeof tag === "string" && tag.toLowerCase() === "img") {
        throw new Error("network reference denied (img element)");
      }
      return real(tag as never, options);
    }) as Document["createElement"];
  }
  try {
    return await fn();
  } finally {
    w.Image = savedImage;
    w.fetch = savedFetch;
    w.XMLHttpRequest = savedXhr;
    if (doc && savedCreateElement) doc.createElement = savedCreateElement;
  }
}
