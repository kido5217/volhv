// @vitest-environment jsdom
// Task 4.4: the dot fence on the real @viz-js/viz engine — valid digraph
// renders through the gate, garbage falls back with the engine reason,
// and the engine proves it fetches no asset at runtime (the wasm lives
// inside its own JS bundle).
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { renderMessage } from "../src/render/index";

let fetchCalls: string[] = [];
const realFetch = globalThis.fetch;

beforeEach(() => {
  fetchCalls = [];
  globalThis.fetch = (async (input: unknown) => {
    fetchCalls.push(String(input));
    throw new Error("network must not be attempted");
  }) as typeof fetch;
});

afterEach(() => {
  globalThis.fetch = realFetch;
});

async function hydrate(text: string): Promise<HTMLElement> {
  const el = document.createElement("div");
  renderMessage(el, text);
  const ph = el.querySelector<HTMLElement>("[data-render-class='dot']");
  expect(ph).not.toBeNull();
  await vi.waitFor(() =>
    expect(["rendered", "fallback"]).toContain(ph!.dataset.renderState),
  );
  return ph!;
}

describe("dot fence", () => {
  test("valid digraph renders a real Graphviz SVG with zero runtime fetches", async () => {
    const ph = await hydrate("```dot\ndigraph { a -> b; b -> c; }\n```");
    expect(ph.dataset.renderState).toBe("rendered");
    // Real layout output: three node labels and edge paths survived the gate.
    expect(ph.textContent).toContain("a");
    expect(ph.textContent).toContain("c");
    expect(ph.querySelectorAll("path,ellipse,polygon").length).toBeGreaterThan(0);
    expect(fetchCalls).toEqual([]);
  });

  test("garbage falls back naming the engine reason", async () => {
    const ph = await hydrate("```dot\nthis is ]not dot[[\n```");
    expect(ph.dataset.renderState).toBe("fallback");
    expect(ph.querySelector(".render-note")?.textContent).toMatch(/dot: /);
    expect(fetchCalls).toEqual([]);
  });

  test("engine output is sanitized: no live URL-bearing nodes survive", async () => {
    // A label trying to smuggle markup: graphviz escapes non-HTML labels
    // to text (text may legitimately CONTAIN the string), and anything
    // markup-shaped must not survive the gate as a URL-bearing node.
    const ph = await hydrate(
      '```dot\ndigraph { a [label=<evil <image xlink:href="http://evil.invalid/x.png"/> >] }\n```',
    );
    expect(ph.querySelector("image")).toBeNull();
    for (const a of Array.from(ph.querySelectorAll("*"))) {
      for (const name of ["href", "xlink:href", "src"]) {
        expect(a.getAttribute(name) ?? "").not.toMatch(/evil\.invalid/);
      }
    }
  });
});
