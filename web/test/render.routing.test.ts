// @vitest-environment jsdom
// Task 3.2 routing tests: renderMessage's block classification, state
// ladder, import discipline, and the degrade path — all against STUB
// renderers (design D7: the registry seam is the contract). The poison
// mock below drives the message-level guard.

// Spy a pipeline stage into throwing ONLY for texts carrying the poison
// marker — the message-level guard must degrade exactly that message.
// remark-parse is a PARSER-REGISTRATION plugin (sets `this.parser`,
// returns nothing — read in the pinned lib/index.js), so the wrapper
// intercepts the parser it registers.
vi.mock("remark-parse", async (importOriginal) => {
  const actual = await importOriginal<typeof import("remark-parse")>();
  const real = actual.default;
  return {
    ...actual,
    default: function (this: { parser?: unknown }, ...args: unknown[]) {
      const result = (real as (...a: unknown[]) => unknown).apply(this, args);
      const self = this;
      if (result === undefined && typeof self?.parser === "function") {
        const realParser = self.parser as (...a: unknown[]) => unknown;
        self.parser = function (...pargs: unknown[]) {
          const textish = pargs.find(
            (a) =>
              typeof a === "string" ||
              (typeof a === "object" && a !== null && typeof (a as { value?: unknown }).value === "string"),
          );
          const value = typeof textish === "string" ? textish : (textish as { value: string }).value;
          if (value.includes("POISON-STAGE-BOOM")) throw new Error("stage boom");
          return realParser.apply(self, pargs);
        };
      }
      return result;
    },
  };
});

import { beforeEach, describe, expect, test, vi } from "vitest";
import { graphicCache, registerRenderer, renderMessage, rendererImportCount } from "../src/render/index";

const BENIGN_SVG = '<svg xmlns="http://www.w3.org/2000/svg"><path d="M0 0h9v9z"/></svg>';

/** Stub that swaps benign SVG content in, honoring the renderer contract. */
function okStub(tag: string) {
  return {
    render: async (_source: string, el: HTMLElement): Promise<void> => {
      const probe = document.createElement("div");
      probe.innerHTML = BENIGN_SVG;
      el.replaceChildren(probe);
      el.dataset.stubTag = tag; // observable marker for assertions
    },
  };
}

function throwingStub(reason: string) {
  return {
    render: async (_source: string, _el: HTMLElement): Promise<void> => {
      throw new Error(reason);
    },
  };
}

async function settle(): Promise<void> {
  // The hydrator is fire-and-forget; drain its microtasks/macrotasks.
  await new Promise((r) => setTimeout(r, 0));
}

beforeEach(() => {
  graphicCache.clear(); // isolate: the engine cache is module-level on purpose
  registerRenderer("mermaid", async () => okStub("mermaid"));
  registerRenderer("chart", async () => okStub("chart"));
  registerRenderer("svg", async () => okStub("svg"));
  registerRenderer("dot", async () => okStub("dot"));
});

describe("block classification and stamps", () => {
  test("registered lang fences become placeholders with the embedded source", () => {
    const el = document.createElement("div");
    el.innerHTML = ""; // keep sync assertions pre-hydration
    renderMessage(el, "```mermaid\ngraph TD;\n```");
    const ph = el.querySelector<HTMLElement>("[data-render-class='mermaid']");
    expect(ph).not.toBeNull();
    expect(ph!.dataset.renderState).toBe("hydrating");
    expect(ph!.querySelector("pre > code")!.textContent).toBe("graph TD;");
  });

  test("prose and table blocks carry the markdown class", () => {
    const el = document.createElement("div");
    renderMessage(el, "hello *world*\n\n| a | b |\n|---|---|\n| 1 | 2 |");
    const blocks = Array.from(el.children);
    expect(blocks.map((b) => (b as HTMLElement).dataset.renderClass)).toEqual(["markdown", "markdown"]);
    expect(blocks.map((b) => (b as HTMLElement).dataset.renderState)).toEqual(["rendered", "rendered"]);
  });

  test("unregistered, labeled-by-grammar, and unlabeled fences render as code with zero renderer imports", async () => {
    const el = document.createElement("div");
    const before = rendererImportCount();
    renderMessage(el, "```brainfuck\n+++\n```\n\n```\nplain\n```");
    expect(el.querySelectorAll("pre").length).toBe(2);
    const blocks = Array.from(el.children) as HTMLElement[];
    for (const b of blocks) {
      expect(b.dataset.renderClass).toBe("code");
      expect(b.dataset.renderState).toBe("rendered");
    }
    expect(el.querySelector("[data-render-class='brainfuck']")).toBeNull();
    expect(rendererImportCount()).toBe(before); // registry untouched
    await settle();
  });

  test("a python fence carries hljs token markup", () => {
    const el = document.createElement("div");
    renderMessage(el, "```python\nx = 1\n```");
    expect(el.querySelector(".hljs-number")).not.toBeNull();
    expect(el.querySelector("code.language-python")).not.toBeNull();
  });

  test("a fence-free page triggers zero renderer-module imports", async () => {
    const el = document.createElement("div");
    const before = rendererImportCount();
    renderMessage(el, "just prose\n\n- a list\n\n> a quote");
    await settle();
    expect(rendererImportCount()).toBe(before);
  });
});

describe("nested routed fences", () => {
  test("a registered fence inside a blockquote routes and hydrates; the blockquote stays markdown", async () => {
    const el = document.createElement("div");
    renderMessage(el, "> quoted prose\n>\n> ```mermaid\n> graph TD;\n> ```");
    const bq = el.querySelector("blockquote")!;
    expect(bq.dataset.renderClass).toBe("markdown");
    expect(bq.dataset.renderState).toBe("rendered");
    const ph = bq.querySelector<HTMLElement>("[data-render-class='mermaid']");
    expect(ph).not.toBeNull();
    expect(ph!.dataset.renderState).toBe("hydrating");
    await settle();
    await vi.waitFor(() => expect(ph!.dataset.renderState).toBe("rendered"));
    expect(ph!.dataset.stubTag).toBe("mermaid");
    // The enclosing block never loses its class or its rendered prose.
    expect(bq.querySelector("p")!.textContent).toContain("quoted prose");
  });

  test("a registered fence inside a list item routes and hydrates", async () => {
    const el = document.createElement("div");
    renderMessage(el, "- outer item\n\n  ```dot\n  digraph {a->b}\n  ```\n");
    const li = el.querySelector("li")!;
    expect(li.dataset.renderClass).toBeUndefined(); // nested: no stamp
    const list = el.children[0] as HTMLElement;
    expect(list.dataset.renderClass).toBe("markdown");
    const ph = li.querySelector<HTMLElement>("[data-render-class='dot']");
    expect(ph).not.toBeNull();
    await settle();
    await vi.waitFor(() => expect(ph!.dataset.renderState).toBe("rendered"));
    expect(ph!.dataset.stubTag).toBe("dot");
  });
});

describe("raw HTML leaves no trace", () => {
  test("inline raw HTML: tags dropped, interleaved text survives as text", () => {
    const el = document.createElement("div");
    renderMessage(el, 'x <b>bold</b> <script>alert(1)</script> <img src="e" onerror="boom()"> y');
    expect(el.querySelector("b, script, img")).toBeNull();
    expect(el.querySelector("[onerror], [src], [href]")).toBeNull();
    const text = el.textContent ?? "";
    expect(text).toContain("bold"); // text survives…
    expect(text).toContain("alert(1)"); // probed: inline interleaved text is markdown text
    expect(text).not.toContain("<b>");
  });

  test("block-level raw HTML is dropped wholesale by the bridge", () => {
    const el = document.createElement("div");
    renderMessage(el, '<div data-x="1"><b>gone</b></div>\n\ntail prose');
    expect(el.querySelector("[data-x], b")).toBeNull();
    expect(el.textContent).not.toContain("gone"); // dropped, not rendered
    expect(el.textContent).toContain("tail prose");
    expect(el.querySelector("[onerror], [onclick], script, img")).toBeNull();
  });
});

describe("math, tables, directives", () => {
  test("KaTeX typesets with no <math> reaching the DOM", () => {
    const el = document.createElement("div");
    renderMessage(el, "inline $x^2$ end\n\n$$\\int_0^1 t\\,dt$$");
    expect(el.querySelectorAll(".katex").length).toBe(2);
    expect(el.querySelector("math")).toBeNull();
    expect(el.querySelector(".katex-html")).not.toBeNull();
  });

  test("stretchy KaTeX notation keeps its inline SVG through the sanitizer (7705)", () => {
    // \\sqrt, \\overrightarrow and \\widehat draw their radical / arrow /
    // hat as INLINE SVG paths — an html profile that dropped svg elements
    // kept the letters and silently deleted exactly the notation (x^2
    // looks fine, so the test above cannot see it).
    for (const src of ["$\\sqrt{x}$", "$\\overrightarrow{AB}$", "$\\widehat{ABC}$"]) {
      const el = document.createElement("div");
      renderMessage(el, src);
      expect(el.querySelector(".katex")).not.toBeNull();
      expect(el.querySelector(".katex-html svg")).not.toBeNull();
      expect(el.querySelector(".katex-html svg path")).not.toBeNull();
    }
  });

  test("GFM table renders with header semantics and task checkboxes", () => {
    const el = document.createElement("div");
    renderMessage(el, "| a | b |\n|---|---|\n| 1 | 2 |\n\n- [x] done\n- [ ] todo");
    expect(el.querySelector("thead th")).not.toBeNull();
    const boxes = Array.from(el.querySelectorAll<HTMLInputElement>('input[type="checkbox"]'));
    expect(boxes.length).toBe(2);
    expect(boxes[0]!.checked).toBe(true);
    expect(boxes[1]!.checked).toBe(false);
    for (const box of boxes) expect(box.disabled).toBe(true);
  });

  test("a directive renders content-in-wrapper, marker syntax gone", () => {
    const el = document.createElement("div");
    renderMessage(el, ":::note\nhello *world*\n:::");
    const wrapper = el.children[0] as HTMLElement;
    expect(wrapper.tagName).toBe("DIV");
    expect(wrapper.dataset.renderClass).toBe("markdown");
    expect(wrapper.querySelector("p em")?.textContent).toBe("world");
    expect(el.textContent).not.toContain(":::");
  });
});

describe("the hydrator's state ladder", () => {
  test("a deferred stub is observed hydrating before rendered", async () => {
    let open = () => {};
    const gate = new Promise<void>((r) => (open = r));
    registerRenderer("mermaid", async () => ({
      render: async (_s: string, el: HTMLElement) => {
        await gate;
        const probe = document.createElement("div");
        probe.innerHTML = BENIGN_SVG;
        el.replaceChildren(probe);
      },
    }));
    const el = document.createElement("div");
    renderMessage(el, "```mermaid\ngraph TD;\n```");
    const ph = el.querySelector<HTMLElement>("[data-render-class='mermaid']")!;
    await settle();
    expect(ph.dataset.renderState).toBe("hydrating"); // still gated
    open();
    await vi.waitFor(() => expect(ph.dataset.renderState).toBe("rendered"));
  });

  test("a mixed message isolates failure to exactly one fallback block", async () => {
    registerRenderer("chart", async () => throwingStub("chart stub refused"));
    const el = document.createElement("div");
    renderMessage(
      el,
      "intro prose\n\n```mermaid\ngraph TD;\n```\n\n```chart\n{bad json\n```\n\noutro prose",
    );
    await settle();
    await vi.waitFor(() =>
      expect(el.querySelectorAll('[data-render-state="fallback"]').length).toBe(1),
    );
    const failed = el.querySelector<HTMLElement>('[data-render-state="fallback"]')!;
    expect(failed.dataset.renderClass).toBe("chart");
    expect(failed.querySelector(".render-note")?.textContent).toBe("chart stub refused");
    expect(failed.querySelector("pre code")?.textContent).toBe("{bad json"); // trailing fence newline trimmed // source stays visible
    const ok = el.querySelector<HTMLElement>('[data-render-class="mermaid"]')!;
    expect(ok.dataset.renderState).toBe("rendered");
    const classes = Array.from(el.children).map((c) => (c as HTMLElement).dataset.renderClass);
    expect(classes).toEqual(["markdown", "mermaid", "chart", "markdown"]);
    expect(el.querySelectorAll('[data-render-state="degraded"]').length).toBe(0);
  });

  test("a failed fence is negatively cached: rebuilds never re-run the engine (D5)", async () => {
    // Review F1: main.ts rebuilds committed cards every sync tick (~100 ms
    // while any turn streams). A failed fence that re-ran on each rebuild
    // would re-execute the engine and strobe its note at ~10 Hz.
    const renderFn = vi.fn(async (_s: string, _el: HTMLElement): Promise<void> => {
      throw new Error("engine rejected the source");
    });
    registerRenderer("chart", async () => ({ render: renderFn }));
    const src = '```chart\n{"broken": true, "case": "neg-cache"}\n```';

    const el1 = document.createElement("div");
    renderMessage(el1, src);
    await vi.waitFor(() =>
      expect(
        el1.querySelector<HTMLElement>('[data-render-class="chart"]')?.dataset.renderState,
      ).toBe("fallback"),
    );
    expect(renderFn).toHaveBeenCalledTimes(1);

    // Rebuild, same text, fresh container (what onChange does per tick).
    const el2 = document.createElement("div");
    renderMessage(el2, src);
    await vi.waitFor(() =>
      expect(
        el2.querySelector<HTMLElement>('[data-render-class="chart"]')?.dataset.renderState,
      ).toBe("fallback"),
    );
    expect(renderFn).toHaveBeenCalledTimes(1); // zero re-runs, zero flashes
    expect(el2.querySelector(".render-note")?.textContent).toBe("engine rejected the source");

    // The hit is on the SYNC fast path: renderMessage alone (fire-and-
    // forget hydrator included) already lands fallback before any await.
    const el3 = document.createElement("div");
    renderMessage(el3, src);
    expect(
      el3.querySelector<HTMLElement>('[data-render-class="chart"]')?.dataset.renderState,
    ).toBe("fallback");
  });
});

describe("the message-level guard (degrade)", () => {
  test("a stage throw below block scope degrades that message only", () => {
    const poison = document.createElement("div");
    renderMessage(poison, "POISON-STAGE-BOOM text");
    expect(poison.textContent).toBe("POISON-STAGE-BOOM text"); // plain view
    expect(poison.dataset.renderState).toBe("degraded"); // container-level
    expect(poison.querySelector("[data-render-class]")).toBeNull();

    const other = document.createElement("div");
    renderMessage(other, "healthy *prose*");
    expect(other.dataset.renderState).toBeUndefined();
    expect(other.querySelector("[data-render-class='markdown']")).not.toBeNull();
  });
});

describe("in-flight render sharing (CodeRabbit nitpick)", () => {
  test("two identical open fences share ONE engine run; both fill", async () => {
    let opens = 0;
    let release = () => {};
    const gate = new Promise<void>((r) => (release = r));
    registerRenderer("mermaid", async () => ({
      render: async (_s: string, el: HTMLElement) => {
        opens++;
        await gate;
        const probe = document.createElement("div");
        probe.innerHTML = BENIGN_SVG;
        el.replaceChildren(probe);
      },
    }));
    const el = document.createElement("div");
    renderMessage(el, "```mermaid\ngraph TD;\n```\n\n```mermaid\ngraph TD;\n```");
    const placeholders = Array.from(el.querySelectorAll<HTMLElement>("[data-render-class='mermaid']"));
    expect(placeholders).toHaveLength(2);
    await vi.waitFor(() => expect(opens).toBe(1)); // ONE engine call for both
    release();
    await vi.waitFor(() =>
      expect(placeholders.every((p) => p.dataset.renderState === "rendered")).toBe(true),
    );
    expect(opens).toBe(1);
  });

  test("a shared failed run lands BOTH nodes in fallback (negative shared)", async () => {
    let opens = 0;
    registerRenderer("mermaid", async () => ({
      render: async (_s: string, _el: HTMLElement) => {
        opens++;
        await Promise.resolve();
        throw new Error("stub refused twice-at-once");
      },
    }));
    const el = document.createElement("div");
    renderMessage(el, "```mermaid\ngraph TD;\n```\n\n```mermaid\ngraph TD;\n```");
    await settle();
    const placeholders = Array.from(el.querySelectorAll<HTMLElement>("[data-render-class='mermaid']"));
    expect(placeholders.every((p) => p.dataset.renderState === "fallback")).toBe(true);
    expect(opens).toBe(1);
  });

  test("distinct sources do NOT share: two engines, two renders", async () => {
    let opens = 0;
    registerRenderer("mermaid", async () => ({
      render: async (s: string, el: HTMLElement) => {
        opens++;
        void s;
        const probe = document.createElement("div");
        probe.innerHTML = BENIGN_SVG;
        el.replaceChildren(probe);
      },
    }));
    const el = document.createElement("div");
    renderMessage(el, "```mermaid\ngraph TD;\n```\n\n```mermaid\ngraph LR;\n```");
    await settle();
    expect(opens).toBe(2);
  });
});
