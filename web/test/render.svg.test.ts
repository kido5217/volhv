// @vitest-environment jsdom
// Task 4.3: the svg fence at the hydrator's stage — parse + svgProfile
// only. Covers the malicious/benign pair, all three D2 emptiness shapes
// (byte-empty, nested residue, URL-emptied remnant incl. stripped-husk
// and cyclic-use), the no-false-trigger shape-only pin, and the
// sibling-chain `use` pin — each asserted as the block's
// data-render-state, never as an empty region.
import { describe, expect, test, vi } from "vitest";
import { renderMessage } from "../src/render/index";

function hydrate(text: string): HTMLElement {
  const el = document.createElement("div");
  renderMessage(el, text);
  return el;
}

const fence = (body: string) => "```svg\n" + body + "\n```";

async function settled(ph: HTMLElement): Promise<HTMLElement> {
  await vi.waitFor(() =>
    expect(["rendered", "fallback"]).toContain(ph.dataset.renderState),
  );
  return ph;
}

function placeholder(el: HTMLElement): HTMLElement {
  const ph = el.querySelector<HTMLElement>("[data-render-class='svg']");
  expect(ph).not.toBeNull();
  return ph!;
}

describe("svg fence (hydrator stage)", () => {
  test("malicious svg renders benign: stripped, zero script elements, zero egress", async () => {
    const el = hydrate(
      fence(
        '<svg xmlns="http://www.w3.org/2000/svg" onload="alert(1)">' +
          "<script>alert(document.domain)</script>" +
          '<image href="http://evil.invalid/x.png" width="9" height="9"/>' +
          '<a href="http://evil.invalid"><text>click</text></a>' +
          "<text>kept</text></svg>",
      ),
    );
    const ph = await settled(placeholder(el));
    expect(ph.querySelectorAll("script").length).toBe(0);
    expect(ph.innerHTML).not.toMatch(/evil\.invalid/);
    expect(ph.innerHTML).not.toMatch(/onload/i);
    expect(ph.textContent).toContain("kept");
  });

  test("benign svg renders whole", async () => {
    const el = hydrate(
      fence('<svg xmlns="http://www.w3.org/2000/svg"><text>hello</text></svg>'),
    );
    const ph = await settled(placeholder(el));
    expect(ph.dataset.renderState).toBe("rendered");
    expect(ph.textContent).toContain("hello");
  });

  test("shape-only, text-free graphic renders whole (no false emptiness)", async () => {
    const el = hydrate(
      fence('<svg xmlns="http://www.w3.org/2000/svg"><path d="M0 0 L10 10" stroke="black" fill="none"/></svg>'),
    );
    const ph = await settled(placeholder(el));
    expect(ph.dataset.renderState).toBe("rendered");
    expect(ph.querySelector("path")).not.toBeNull();
  });

  test("byte-empty fence falls back with the sanitizer reason", async () => {
    const el = hydrate("```svg\n```");
    const ph = await settled(placeholder(el));
    expect(ph.dataset.renderState).toBe("fallback");
    expect(ph.querySelector(".render-note")?.textContent).toMatch(/content removed/);
  });

  test("nested whitespace residue (indented) falls back", async () => {
    const el = hydrate(fence("<svg>\n  <g>\n  </g>\n</svg>"));
    const ph = await settled(placeholder(el));
    expect(ph.dataset.renderState).toBe("fallback");
    expect(ph.querySelector(".render-note")).not.toBeNull();
  });

  test("URL-emptied remnant falls back: http-image husk", async () => {
    const el = hydrate(
      fence('<svg xmlns="http://www.w3.org/2000/svg"><image href="http://evil.invalid/x.png"/></svg>'),
    );
    const ph = await settled(placeholder(el));
    expect(ph.dataset.renderState).toBe("fallback");
  });

  test("stripped husk (script-only) falls back", async () => {
    const el = hydrate(
      fence('<svg xmlns="http://www.w3.org/2000/svg"><script>evil()</script>   </svg>'),
    );
    const ph = await settled(placeholder(el));
    expect(ph.dataset.renderState).toBe("fallback");
    expect(ph.querySelectorAll("script").length).toBe(0);
  });

  test("cyclic use residue falls back", async () => {
    const el = hydrate(
      fence(
        '<svg xmlns="http://www.w3.org/2000/svg"><use href="#a"/><g id="a"><use href="#a"/></g></svg>',
      ),
    );
    const ph = await settled(placeholder(el));
    expect(ph.dataset.renderState).toBe("fallback");
  });

  test("two live use refs to one paintable symbol both render (chain-scoped marking)", async () => {
    const el = hydrate(
      fence(
        '<svg xmlns="http://www.w3.org/2000/svg"><defs><symbol id="icon"><circle r="5"/></symbol></defs>' +
          '<use href="#icon"/><use href="#icon"/></svg>',
      ),
    );
    const ph = await settled(placeholder(el));
    expect(ph.dataset.renderState).toBe("rendered");
    expect(ph.querySelectorAll("use").length).toBe(2);
  });
});
