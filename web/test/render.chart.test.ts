// @vitest-environment jsdom
// Task 4.2: the chart fence renders real vega-lite -> vega -> SVG
// headlessly (no stub — the SVG path works in jsdom), and every egress
// channel ends in a named fallback with zero network attempts.
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { render } from "../src/render/renderers/chart";
import { renderMessage } from "../src/render/index";

const VALID = JSON.stringify({
  data: { values: [{ a: 1, b: 2 }, { a: 2, b: 3 }, { a: 3, b: 5 }] },
  mark: "bar",
  encoding: {
    x: { field: "a", type: "quantitative" },
    y: { field: "b", type: "quantitative" },
  },
});

let fetchCalls: string[] = [];
const realFetch = globalThis.fetch;

beforeEach(() => {
  fetchCalls = [];
  globalThis.fetch = (async (input: unknown) => {
    fetchCalls.push(String(typeof input === "string" ? input : (input as Request).url));
    throw new Error("network must not be attempted");
  }) as typeof fetch;
});

afterEach(() => {
  globalThis.fetch = realFetch;
});

describe("chart renderer", () => {
  test("valid spec renders a real vega SVG through the gate", async () => {
    const el = document.createElement("div");
    await render(VALID, el);
    const svg = el.querySelector("svg");
    expect(svg).not.toBeNull();
    // Real vega marks (not a stub): bars exist inside the sanitized tree.
    expect(el.querySelectorAll("path,rect").length).toBeGreaterThan(0);
  });

  test("malformed JSON falls back naming the parse reason", async () => {
    await expect(render("{ data: nope", document.createElement("div"))).rejects.toThrow(
      /^chart: malformed JSON — /,
    );
  });

  test("invalid schema falls back naming the schema reason", async () => {
    await expect(
      render(JSON.stringify({ hello: "world" }), document.createElement("div")),
    ).rejects.toThrow(/^chart: invalid schema — Invalid specification/);
  });

  test("data.url spec: rejecting loader names the URL, zero fetches", async () => {
    const spec = JSON.stringify({
      data: { url: "http://evil.invalid/data.json", format: { type: "json" } },
      mark: "bar",
      encoding: { x: { field: "a", type: "quantitative" } },
    });
    const el = document.createElement("div");
    await expect(render(spec, el)).rejects.toThrow(
      /data URLs are not allowed: http:\/\/evil\.invalid\/data\.json/,
    );
    expect(el.childElementCount).toBe(0);
    expect(fetchCalls).toEqual([]);
  });

  test("expression egress via calculate(fetch(...)) is refused at codegen, zero fetches", async () => {
    const spec = JSON.stringify({
      data: { values: [{ a: 1 }] },
      mark: "point",
      encoding: { x: { field: "a", type: "quantitative" } },
      transform: [{ calculate: "fetch('http://evil.invalid/x')", as: "u" }],
    });
    await expect(render(spec, document.createElement("div"))).rejects.toThrow(
      /Unrecognized function: fetch/,
    );
    expect(fetchCalls).toEqual([]);
  });

  test("pipeline landing (task 4.2 Check): data.url spec lands as chart/fallback in the DOM, zero fetches", async () => {
    // The named Check asks for the DOM landing, not just the throw: the
    // placeholder must carry class `chart` + state `fallback` with the
    // reason visible, and nothing may have hit the network.
    const spec = JSON.stringify({
      data: { url: "http://evil.invalid/pipeline.json", format: { type: "json" } },
      mark: "bar",
      encoding: { x: { field: "a", type: "quantitative" } },
    });
    const el = document.createElement("div");
    renderMessage(el, "```chart\n" + spec + "\n```");
    await vi.waitFor(() =>
      expect(
        el.querySelector<HTMLElement>('[data-render-class="chart"]')?.dataset.renderState,
      ).toBe("fallback"),
    );
    const ph = el.querySelector<HTMLElement>('[data-render-class="chart"]')!;
    expect(ph.querySelector(".render-note")?.textContent).toContain("evil.invalid/pipeline.json");
    expect(ph.querySelector("pre code")?.textContent).toContain("evil.invalid/pipeline.json"); // source stays visible
    expect(fetchCalls).toEqual([]);
  });

  test("no view timers survive a render (finalize runs on the happy path too)", async () => {
    const el = document.createElement("div");
    await render(VALID, el);
    // A finalized vega View cancels its run loop; the cheap proxy is that
    // re-entering render() twice leaves exactly two independent hosts.
    const el2 = document.createElement("div");
    await render(VALID, el2);
    expect(el.querySelectorAll("svg").length).toBe(1);
    expect(el2.querySelectorAll("svg").length).toBe(1);
  });
});

describe("image-mark egress (CodeRabbit 7659)", () => {
  test("image mark with an external URL: sanitize rejects, fallback, nothing inserted", async () => {
    const spec = JSON.stringify({
      data: { values: [{}] },
      mark: "image",
      encoding: { url: { value: "https://evil.invalid/p.png" } },
    });
    const el = document.createElement("div");
    await expect(render(spec, el)).rejects.toThrow(/^chart: /);
    // Round-4: the static compiled-spec scan names the SURFACE (an image
    // mark is refused outright — its URL never needs to be quoted, and
    // the wedged-Image leg below can never start). Data-URL naming lives
    // on the data.url leg, pinned in the evasion test below.
    await expect(render(spec, el)).rejects.toThrow(/image mark is not supported/);
    // ...and NOTHING was inserted (the toSVG-side witness check ran first),
    // and no <image> with the hostile URL exists anywhere.
    expect(el.querySelector("image")).toBeNull();
    expect(el.innerHTML).not.toMatch(/evil\.invalid/);
    expect(fetchCalls).toHaveLength(0);
  });

  test("image-mark URL evasion shapes die BEFORE the View; no Image is ever built (659 round-4)", async () => {
    // The reviewer's rebut: `isLocalRef` ran its authority pattern on the
    // RAW value, so `" https://evil.invalid/p.png"` passed while the URL
    // parser inside Image.src strips the space. Probing the pinned vega
    // 6.4.1 under jsdom showed the runtime leg cannot even be observed:
    // ANY valid image-mark spec wedges `toSVG` forever (the refused
    // image's load events never arrive) — which is precisely a render
    // loop re-running the engine, the posture D5 forbids. The fix is
    // double: normalizeRef before the loader judgement, AND a static
    // compiled-spec scan that refuses image surfaces before the View is
    // constructed. Watch `Image.src` itself (a `fetch` spy cannot see
    // it): the setter must NEVER fire, and each render must settle
    // quickly (no wedge).
    const observed: string[] = [];
    const desc = Object.getOwnPropertyDescriptor(HTMLImageElement.prototype, "src")!;
    Object.defineProperty(HTMLImageElement.prototype, "src", {
      configurable: true,
      get: desc.get,
      set(v: string) {
        observed.push(String(v));
        desc.set!.call(this, v);
      },
    });
    try {
      for (const bad of [
        " https://evil.invalid/p.png", // round-4 659 literal
        "h\ttps://evil.invalid/p.png", // internal TAB removed by URL parsing
        "https:\\evil.invalid\\p.png", // backslashes fold to `/`
      ]) {
        const spec = JSON.stringify({
          width: 100, // valid on purpose: compile must NOT be the reason
          height: 50, // of rejection — the static scan must be
          data: { values: [{}] },
          mark: { type: "image", url: { value: bad }, width: 20, height: 20 },
        });
        const el = document.createElement("div");
        const t0 = Date.now();
        await expect(render(spec, el)).rejects.toThrow(/image mark is not supported|evil\.invalid/);
        expect(Date.now() - t0).toBeLessThan(1000); // settled, not a deadline race
        expect(el.querySelector("image")).toBeNull();
        expect(el.innerHTML).not.toMatch(/evil\.invalid/);
      }
      expect(observed).toEqual([]); // zero image loads, on any leg
    } finally {
      Object.defineProperty(HTMLImageElement.prototype, "src", desc);
    }
  });

  test("absolute data.url strings are refused by name pre-View; evasion shapes included (659)", async () => {
    for (const [bad, name] of [
      [" https://evil.invalid/x.json", "leading space folds away"],
      ["https:\\\\evil.invalid\\x.json", "backslashes fold"],
    ] as const) {
      const spec = JSON.stringify({
        width: 100,
        height: 50,
        data: { url: bad, format: { type: "json" } },
        mark: "bar",
        encoding: {
          x: { field: "a", type: "quantitative" },
          y: { field: "b", type: "quantitative" },
        },
      });
      const el = document.createElement("div");
      await expect(render(spec, el), name).rejects.toThrow(/evil\.invalid/);
      expect(el.innerHTML).toBe("");
      expect(fetchCalls).toEqual([]);
    }
  });

  test("inline-data charts are unaffected by the sanitize gate (regression)", async () => {
    const el = document.createElement("div");
    await render(VALID, el);
    expect(el.querySelector("svg")).not.toBeNull();
  });
});

// CodeRabbit round-7 101: the pre-View scan is position-aware. A bar
// chart's DATA ROWS may legitimately carry fields named `type`/`url` —
// only schema positions that actually load resources (mark types,
// href/url channels, data[].url) refuse. Rejections stay coexisting in
// this same tree: the benign-rows test proves the gate is not simply
// widened or narrowed as a side effect.
describe("round-7 schema-position scan (data is data, not directives)", () => {
  test("benign bar chart whose rows contain type:\"image\" and url fields RENDERS", async () => {
    const spec = JSON.stringify({
      data: {
        values: [
          { category: "A", amount: 4, type: "image", url: "https://example.com/img.png" },
          { category: "B", amount: 6, type: "bar", url: "https://cdn.example.net/b.png" },
        ],
      },
      mark: "bar",
      encoding: {
        x: { field: "category", type: "nominal" },
        y: { field: "amount", type: "quantitative" },
      },
    });
    const el = document.createElement("div");
    await render(spec, el);
    expect(el.querySelector("svg")).not.toBeNull(); // compile + View succeed
    expect(el.innerHTML).not.toMatch(/example\.(com|net)/); // row text never serializes
    expect(fetchCalls).toEqual([]);
  });

  test("the same rows with an actual image mark STILL refuse", async () => {
    const spec = JSON.stringify({
      data: { values: [{ type: "image", url: "https://example.com/img.png" }] },
      mark: { type: "image", url: { value: "https://evil.invalid/p.png" }, width: 20, height: 20 },
      encoding: {},
    });
    await expect(render(spec, document.createElement("div"))).rejects.toThrow(/image mark is not supported/);
  });

  test("the same rows with an actual remote data.url STILL refuse", async () => {
    const spec = JSON.stringify({
      data: { values: [{ type: "image", url: "x.png" }] },
      datasets: { other: [{ a: 1 }] },
      mark: "bar",
      encoding: { x: { field: "a", type: "quantitative" } },
    });
    // sanity: the benign sibling of the fixture above
    await render(spec, document.createElement("div"));
    const remote = JSON.stringify({
      data: { url: "https://evil.invalid/rows.json" },
      mark: "bar",
      encoding: { x: { field: "a", type: "quantitative" } },
    });
    await expect(render(remote, document.createElement("div"))).rejects.toThrow(
      /data URLs are not allowed: https:\/\/evil\.invalid\/rows\.json/,
    );
  });

  test("bare-string image mark (`mark: \"image\"`) is caught via the compiled type", async () => {
    // The old key sweep only matched object-shaped marks ({type:"image"});
    // vega-lite compiles the string form to the same type, and the
    // position walker reads the COMPILED spec — both forms now refuse.
    const spec = JSON.stringify({
      data: { values: [{}] },
      mark: "image",
      encoding: { url: { value: "https://evil.invalid/str.png" } },
    });
    await expect(render(spec, document.createElement("div"))).rejects.toThrow(/image mark is not supported/);
  });
});
