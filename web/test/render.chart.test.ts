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
    // the witness names the URL...
    await expect(render(spec, el)).rejects.toThrow(/evil\.invalid/);
    // ...and NOTHING was inserted (the toSVG-side witness check ran first),
    // and no <image> with the hostile URL exists anywhere.
    expect(el.querySelector("image")).toBeNull();
    expect(el.innerHTML).not.toMatch(/evil\.invalid/);
    expect(fetchCalls).toHaveLength(0);
  });

  test("inline-data charts are unaffected by the sanitize gate (regression)", async () => {
    const el = document.createElement("div");
    await render(VALID, el);
    expect(el.querySelector("svg")).not.toBeNull();
  });
});
