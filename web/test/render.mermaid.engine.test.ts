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
