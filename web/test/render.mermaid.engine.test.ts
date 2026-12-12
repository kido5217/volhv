// @vitest-environment jsdom
// Task 4.1 (real engine): the invalid-fence leg runs the actual mermaid
// 12.4.1 — parse/type detection fails before any text measurement, so it
// works headless. The valid-render leg cannot run in jsdom (text
// measurement is absent); it is covered by the stub contract in
// render.mermaid.test.ts plus the recorded manual browser check (D7).
import { expect, test } from "vitest";
import { render } from "../src/render/renderers/mermaid";

test("real engine: undetectable diagram falls back with the engine reason", async () => {
  const el = document.createElement("div");
  await expect(render("this is % not a graph ]][[", el)).rejects.toThrow(
    /^mermaid: .*(No diagram type|Parse error)/,
  );
  expect(el.childElementCount).toBe(0);
});

test("real engine: syntactically broken graph flows falls back, nothing inserted", async () => {
  const el = document.createElement("div");
  await expect(
    render("graph TD;\n  a-->  ;;; ][", el),
  ).rejects.toThrow(/^mermaid: /);
  // No error-diagram containers left on the page either (mermaid mounts
  // both `id` and `d<id>` transients).
  expect(document.body.querySelector('[id*="volhv-mmd"]')).toBeNull();
});

// CodeRabbit 7669: a flowchart node's `@{ img: … }` runs `new Image().src`
// INSIDE mermaid.render (pinned 12.4.1 imageSquare) — before any output
// gate could run. The network-denial guard closes that channel during the
// engine call; in jsdom it fires deterministically at construction, even
// earlier than any fetch or decode would.

import { withNetworkDenial } from "../src/render/netdeny";

test("netdeny mechanism: Image/fetch/XHR all denied inside, restored after", async () => {
  const RealImage = window.Image;
  const RealXhr = window.XMLHttpRequest;
  const RealFetch = globalThis.fetch;
  await withNetworkDenial(async () => {
    expect(() => new Image()).toThrow(/denied/);
    expect(() => new XMLHttpRequest()).toThrow(/denied/);
    // Round-5: `new Image` is not the only img channel — the KaTeX bundle
    // inside mermaid constructs its Img atom via createElement("img")
    // (mermaid.js:10932). Construction is denied there too, case-blind,
    // while every other tag passes through untouched.
    expect(() => document.createElement("img")).toThrow(/denied/);
    expect(() => document.createElement("IMG")).toThrow(/denied/);
    expect(document.createElement("div").tagName).toBe("DIV");
    expect(document.createElement("span").tagName).toBe("SPAN");
    await expect((globalThis.fetch as unknown as (u: string) => Promise<Response>)("http://evil.invalid/x")).rejects.toThrow(/denied/);
  });
  expect(window.Image).toBe(RealImage);
  expect(window.XMLHttpRequest).toBe(RealXhr);
  expect(globalThis.fetch).toBe(RealFetch);
  expect(document.createElement("img")).toBeInstanceOf(HTMLImageElement);
  expect(document.createElement("div").tagName).toBe("DIV");
  // restored Image really constructs (no leaked patch)
  expect(new Image()).toBeInstanceOf(RealImage);
});

test("real engine: image-node diagram lands in fallback via the denial guard", async () => {
  const el = document.createElement("div");
  await expect(
    render('flowchart LR\n A@{ img: "https://evil.invalid/p.png", label: "x", h: 60 }', el),
  ).rejects.toThrow(/denied/i);
  expect(el.childElementCount).toBe(0);
  expect(document.body.querySelector('[id*="volhv-mmd"]')).toBeNull();
});
