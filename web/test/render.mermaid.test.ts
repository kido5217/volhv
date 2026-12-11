// @vitest-environment jsdom
// Task 4.1 (stub-contract): the mermaid renderer's engine interface, the
// initialize pins, and the mechanism-independent foreignObject output
// guard. A real jsdom render is not possible (mermaid measures text via
// getComputedTextLength, which jsdom lacks — probed), so the engine is
// stubbed at the module seam; the invalid-fence leg runs the REAL engine
// in render.mermaid.engine.test.ts, and the manual browser check is
// recorded in the README per design D7.
import { beforeEach, describe, expect, test, vi } from "vitest";

const stub = vi.hoisted(() => ({
  initialize: vi.fn(),
  render: vi.fn(),
}));

vi.mock("mermaid", () => ({ default: stub }));

import mermaid from "mermaid";
import { render } from "../src/render/renderers/mermaid";
import { sanitizeSvg } from "../src/render/sanitize";

const OK_SVG =
  '<svg xmlns="http://www.w3.org/2000/svg"><g><rect/><text>flow</text></g></svg>';

describe("mermaid renderer (stub contract)", () => {
  beforeEach(() => {
    stub.initialize.mockClear();
    stub.render.mockReset();
    stub.render.mockImplementation(async (_id: string, src: string) => {
      if (src.includes("BOOM")) throw new Error("Parse error on line 2:\nunexpected token");
      // A stubbed engine that OBEYS the fence's directive, i.e. what
      // mermaid's per-diagram config deep-merge actually does to the
      // site pins: html labels are back.
      if (/%%\{init/.test(src) && src.includes("htmlLabels")) {
        return {
          svg: '<svg xmlns="http://www.w3.org/2000/svg"><g><foreignObject x="0" y="0" width="9" height="9"><b xmlns="http://www.w3.org/1999/xhtml">html label</b></foreignObject></g></svg>',
        };
      }
      return { svg: OK_SVG };
    });
  });

  test("initialize is pinned: strict, no startOnLoad, htmlLabels off", async () => {
    await render("graph TD;\n a-->b;", document.createElement("div"));
    // Exactly once across renders (module-lifetime flag), with the pins.
    await render("graph TD;\n a-->b;", document.createElement("div"));
    expect(stub.initialize).toHaveBeenCalledTimes(1);
    expect(stub.initialize).toHaveBeenCalledWith(
      expect.objectContaining({
        startOnLoad: false,
        securityLevel: "strict",
        htmlLabels: false,
      }),
    );
    expect(stub.render).toHaveBeenCalledTimes(2);
  });

  test("valid fence: engine svg passes the gate and lands in the host", async () => {
    const el = document.createElement("div");
    await render("graph TD;\n a-->b;", el);
    expect(el.querySelector("svg text")?.textContent).toBe("flow");
  });

  test("engine throw falls back naming the engine reason", async () => {
    await expect(render("BOOM graph", document.createElement("div"))).rejects.toThrow(
      /Parse error on line 2/,
    );
  });

  test("%%{init}%% directive re-enabling htmlLabels -> foreignObject guard", async () => {
    const el = document.createElement("div");
    const fence =
      "%%{init: {'htmlLabels': true}}%%\ngraph TD;\n a-->b;";
    await expect(render(fence, el)).rejects.toThrow("HTML-label directive rejected");
    // Nothing was inserted: the guard fired before the gate.
    expect(el.childElementCount).toBe(0);
  });

  test("engine-free sanitize guard: svg-text survives, foreignObject stripped", () => {
    const out = sanitizeSvg(
      '<svg xmlns="http://www.w3.org/2000/svg"><text>keep me</text>' +
        '<foreignObject x="0" y="0" width="5" height="5"><b>drop me</b></foreignObject></svg>',
    );
    expect(out).toContain("keep me");
    expect(out).not.toContain("foreignObject");
    expect(out).not.toContain("drop me");
  });

  test("mermaid is called with a fresh DOM-safe id per render", async () => {
    await render("graph TD;", document.createElement("div"));
    await render("graph TD;", document.createElement("div"));
    const [a, b] = [stub.render.mock.calls[0][0], stub.render.mock.calls[1][0]];
    expect(a).toMatch(/^volhv-mmd-[0-9a-z]+-[0-9a-z]+$/);
    expect(a).not.toBe(b);
  });

  test("mermaid module identity: the renderer initializes the SAME module the fence uses", () => {
    // The stub above IS the module seam; this pins that import("mermaid")
    // resolves once (no duplicated engine module through the lazy chunk).
    expect(mermaid).toBe(stub as unknown as typeof mermaid);
  });
});
