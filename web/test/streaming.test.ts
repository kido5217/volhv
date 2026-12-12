// @vitest-environment jsdom
// Task 5.1: streaming integration — fence-repair pre-pass (incl. the
// nested blockquote case with the `streaming` stamp and zero engine
// imports across batches), the per-fence-source engine cache surviving
// element replacement, the committed-path memo (zero pipeline stage
// re-runs on unchanged rebuilds), rAF coalescing of the transient pane,
// and the un-repaired stored bytes.
import { beforeEach, describe, expect, test, vi } from "vitest";

// Pipeline-stage spy: count every parse invocation (the memo test asserts
// ZERO after a memo hit) while passing everything else through.
const stage = vi.hoisted(() => ({ parseCount: 0 }));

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
          stage.parseCount++;
          return realParser.apply(self, pargs);
        };
      }
      return result;
    },
  };
});

import {
  graphicCache,
  htmlMemo,
  registerRenderer,
  renderMessage,
  rendererImportCount,
  resetRendererImportCount,
} from "../src/render/index";
import { paneRefreshCount, resetPaneCounters, schedulePane } from "../src/pane";
import { repairOpenFence } from "../src/render/repair";

const BENIGN = '<svg xmlns="http://www.w3.org/2000/svg"><text>ok</text></svg>';

let renderCalls = 0;

beforeEach(() => {
  graphicCache.clear();
  htmlMemo.clear();
  resetPaneCounters();
  resetRendererImportCount();
  renderCalls = 0;
  stage.parseCount = 0;
  registerRenderer("mermaid", async () => ({
    render: async (_s: string, el: HTMLElement) => {
      renderCalls++;
      const probe = document.createElement("div");
      probe.innerHTML = BENIGN;
      el.replaceChildren(probe);
    },
  }));
});

async function settle(el: HTMLElement): Promise<void> {
  await vi.waitFor(() => {
    for (const ph of el.querySelectorAll<HTMLElement>("[data-render-class='mermaid']")) {
      expect(ph.dataset.renderState).toBe("rendered");
    }
  });
}

function ph(el: HTMLElement): HTMLElement {
  const p = el.querySelector<HTMLElement>("[data-render-class='mermaid']");
  expect(p).not.toBeNull();
  return p!;
}

describe("repair pre-pass (unit)", () => {
  test("open fence gets a closer; closed text is untouched", () => {
    const open = repairOpenFence("```mermaid\ngraph TD;\na");
    expect(open.opened).toBe(true);
    expect(open.text).toBe("```mermaid\ngraph TD;\na\n```");
    const closed = repairOpenFence("```mermaid\ngraph TD;\n```\n");
    expect(closed.opened).toBe(false);
    expect(closed.text).toBe("```mermaid\ngraph TD;\n```\n");
  });

  test("blockquote-nested open fence: the closer carries the > prefix", () => {
    const r = repairOpenFence("> intro\n> ```mermaid\n> graph TD;");
    expect(r.opened).toBe(true);
    expect(r.text.endsWith("\n> ```")).toBe(true);
  });

  test("list-item open fence: a second marker line ENDS the container (round-7)", () => {
    // CodeRabbit 695 pinned the parser fact (marker line = new item, not
    // a closer); round-7 149 completed the mechanism: the new item also
    // ENDS the previous item's fence — the pinned parser closes the
    // fence at the marker line (probe: closed code node, remaining text
    // belongs to item two). Nothing is open at EOF, so nothing streams.
    const r = repairOpenFence("- ```mermaid\n- graph TD;");
    expect(r.opened).toBe(false);
    expect(r.openOffset).toBe(null);
  });

  test("container-like lines inside an open fence are literal content (688)", () => {
    // "> ```" mid-fence is fence text, not a closer (pinned parser keeps it
    // inside the code value) — so the fence is OPEN and stays streaming.
    const r = repairOpenFence("```mermaid\ngraph TD;\n> ```");
    expect(r.opened).toBe(true);
    expect(r.openOffset).toBe(0);
  });

  test("a tilde fence's info may contain tildes AND backticks (680, round-4 correction)", () => {
    // Pinned-parser truth (probe): CommonMark restricts only BACKTICKS in
    // a fence's info string; `~~~mermaid foo~bar` parses as an open fence
    // (code node at offset 0), so the old own-char rejection here was the
    // defect — it let that fence hydrate partial source (round-4 680).
    const tilde = repairOpenFence("~~~mermaid foo\ngraph TD;\n~more~ tail");
    expect(tilde.opened).toBe(true);
    expect(tilde.openOffset).toBe(0);
    expect(repairOpenFence("~~~mermaid foo~bar\nx").openOffset).toBe(0); // tilde in tilde-info: OPENS
    expect(repairOpenFence("~~~mermaid foo`bar\nx").openOffset).toBe(0); // backtick in tilde-info: OPENS
    // A backtick fence still rejects a backtick in its info (695):
    expect(repairOpenFence("```mermaid foo`bar\ngraph TD;").openOffset).toBeNull();
  });

  test("openOffset points at the open fence, even with earlier closed fences (639)", () => {
    const first = "```mermaid\ngraph TD; a-->b\n```\n\n<div>\n";
    const r = repairOpenFence(first + "```mermaid\ngraph LR;");
    expect(r.opened).toBe(true);
    expect(r.openOffset).toBe(first.length); // the SECOND opener (the first closed)
  });

  test("tilde fences pair with tildes; longer closers satisfy", () => {
    expect(repairOpenFence("~~~mermaid\ngraph").opened).toBe(true);
    expect(repairOpenFence("```mermaid\nx\n````").opened).toBe(false);
    expect(repairOpenFence("~~~\nx\n```").opened).toBe(true); // ``` is content inside ~~~
  });

  test("backtick-in-info opener is content, not a fence", () => {
    expect(repairOpenFence("```a`b").opened).toBe(false);
  });
});

describe("streaming pane (renderMessage + repair)", () => {
  test("partial fence shows streaming code, closes into rendered", async () => {
    const el = document.createElement("div");
    renderMessage(el, "intro\n\n```mermaid\ngraph TD;\na-->b", { repair: true });
    const p = ph(el);
    expect(p.dataset.renderState).toBe("streaming");
    expect(p.querySelector("pre code")?.textContent).toContain("graph TD;");
    expect(renderCalls).toBe(0);
    // Same text, now closed (the commit-time shape, un-repaired):
    const el2 = document.createElement("div");
    renderMessage(el2, "intro\n\n```mermaid\ngraph TD;\na-->b\n```");
    await settle(el2);
    expect(ph(el2).dataset.renderState).toBe("rendered");
  });

  test("open fence with mixed-case lang streams, never hydrates (R3 split fix)", async () => {
    // The router used to match langs case-sensitively while the bridge
    // normalized — an open ```Mermaid fence could build a hydrating
    // placeholder and render PARTIAL source (spec-forbidden).
    const el = document.createElement("div");
    renderMessage(el, "intro\n\n```Mermaid\ngraph TD;\na--", { repair: true });
    const p = ph(el);
    expect(p.dataset.renderClass).toBe("mermaid"); // normalized stamp
    expect(p.dataset.renderState).toBe("streaming");
    expect(renderCalls).toBe(0);
    // Closed, still mixed-case: hydrates the final source exactly once.
    const el2 = document.createElement("div");
    renderMessage(el2, "intro\n\n```MERMAID\ngraph TD;\na-->b\n```");
    await settle(el2);
    expect(ph(el2).dataset.renderState).toBe("rendered");
    expect(renderCalls).toBe(1);
  });

  test("open mermaid fence INSIDE a blockquote: nested placeholder streams, blockquote stays rendered markdown, zero imports", async () => {
    const batches = [
      "> think\n> ```mermaid\n> gr",
      "> think\n> ```mermaid\n> graph TD;",
      "> think\n> ```mermaid\n> graph TD;\n> a-->b",
    ];
    for (const text of batches) {
      const el = document.createElement("div");
      renderMessage(el, text, { repair: true });
      const p = ph(el);
      expect(p.dataset.renderState).toBe("streaming");
      const bq = el.querySelector("blockquote")!;
      expect(bq.getAttribute("data-render-class")).toBe("markdown");
      expect(bq.getAttribute("data-render-state")).toBe("rendered");
    }
    expect(rendererImportCount()).toBe(0);
    expect(renderCalls).toBe(0);
    // Close: flips to hydrating -> rendered.
    const el = document.createElement("div");
    renderMessage(el, batches[2] + "\n> ```");
    expect(ph(el).dataset.renderState).toBe("hydrating");
    await settle(el);
    expect(renderCalls).toBe(1);
  });

  test("closed fence before an html-swallowed open suffix: closed hydrates, earlier-fence freeze impossible (639)", async () => {
    // The repair suffix lands inside a raw-HTML block; the parse has NO
    // code node at the scanner's offset. The EARLIER CLOSED fence must
    // hydrate normally — not freeze in `streaming` (the old "last code
    // node" selector picked it and skipped it until commit).
    const el = document.createElement("div");
    renderMessage(el, "```mermaid\ngraph TD; a-->b\n```\n\n<div>\n```mermaid\ngraph LR;", { repair: true });
    const first = el.querySelectorAll<HTMLElement>("[data-render-class='mermaid']")[0];
    expect(first.dataset.renderState).toBe("hydrating");
    await vi.waitFor(() => expect(renderCalls).toBeGreaterThan(0)); // engine RAN on the closed fence
    expect(first.dataset.renderState).toBe("rendered");
  });

  test("list-indented open fence: streaming wins even when the closer parses as a phantom block (645)", () => {
    // remark parses the appended closer as a sibling empty code block;
    // offset selection pins `streaming` to the REAL open fence, so the
    // partial mermaid source is visible as code and NO engine runs.
    const el = document.createElement("div");
    renderMessage(el, "- item\n\n  ```mermaid\n  graph TD;", { repair: true });
    const routed = el.querySelector<HTMLElement>("[data-render-class='mermaid']")!;
    expect(routed.dataset.renderState).toBe("streaming");
    expect(routed.textContent).toContain("graph TD;");
    expect(renderCalls).toBe(0);
  });

  test("four-space list fence stays streaming until its closer arrives (645 round-4 rebut)", () => {
    // Pinned-parser truth (probe): `- item\n\n    ```mermaid\n    graph TD;`
    // yields a code node at offset 12 whose end == end-of-input — an
    // UNTERMINATED fence at the list item's content column. My earlier
    // reading called this "closed" and hydrated it: the reviewer was
    // right. The scanner now tracks the open item's content column, this
    // fence is DETECTED open → streaming, and no engine sees partial
    // source.
    const src = "- item\n\n    ```mermaid\n    graph TD;";
    expect(repairOpenFence(src).openOffset).toBe(12);
    const el = document.createElement("div");
    renderMessage(el, src, { repair: true });
    const routed = el.querySelector<HTMLElement>("[data-render-class='mermaid']")!;
    expect(routed.dataset.renderState).toBe("streaming");
    expect(routed.textContent).toContain("graph TD;");
    expect(renderCalls).toBe(0);
  });

  test("a CLOSED list fence still hydrates — detection adds no over-suppression (645)", async () => {
    const src = "- item\n\n    ```mermaid\n    graph TD;\n    ```\n";
    expect(repairOpenFence(src).openOffset).toBeNull();
    const el = document.createElement("div");
    renderMessage(el, src, { repair: true });
    const routed = el.querySelector<HTMLElement>("[data-render-class='mermaid']")!;
    await vi.waitFor(() => expect(routed.dataset.renderState).toBe("rendered"));
  });

  test("a repaired pane never leaves fenced text as a raw paragraph", () => {
    const el = document.createElement("div");
    renderMessage(el, "```mermaid\ngraph TD;", { repair: true });
    expect(el.querySelector("p")?.textContent).toBeUndefined();
    expect(el.textContent).not.toContain("```");
  });

  test("per-fence-source cache survives element replacement: 3 repaints keep the call count at 1", async () => {
    const closed = "```mermaid\ngraph TD;\na-->b;\n```";
    const el = document.createElement("div");
    renderMessage(el, closed);
    await settle(el);
    expect(renderCalls).toBe(1);
    // Three further repaints with sibling text growing: new elements
    // every time, same fence source -> cache fills, engine never re-runs.
    for (let i = 1; i <= 3; i++) {
      const next = document.createElement("div");
      renderMessage(next, closed + "\n\nsibling " + "x".repeat(i));
      await settle(next);
      expect(ph(next).dataset.renderState).toBe("rendered");
    }
    expect(renderCalls).toBe(1);
    expect(rendererImportCount()).toBe(1);
  });
});

describe("committed path (memo + single render)", () => {
  test("rebuild with unchanged text: zero pipeline stages, memoized HTML re-inserted", async () => {
    const text = "# Title\n\nsome prose\n\n```mermaid\ngraph TD;\n```";
    const el = document.createElement("div");
    renderMessage(el, text, { memo: true });
    const afterFirst = stage.parseCount;
    expect(afterFirst).toBe(1);
    await settle(el);
    const el2 = document.createElement("div");
    renderMessage(el2, text, { memo: true });
    expect(stage.parseCount).toBe(afterFirst); // zero stage re-runs
    // memoized HTML is the PRE-hydration shape, filled synchronously from
    // the engine cache: it is already rendered without a new engine call.
    expect(ph(el2).dataset.renderState).toBe("rendered");
    expect(renderCalls).toBe(1);
  });

  test("changed text renders exactly once", async () => {
    const el = document.createElement("div");
    renderMessage(el, "one", { memo: true });
    const el2 = document.createElement("div");
    renderMessage(el2, "two", { memo: true });
    expect(stage.parseCount).toBe(2);
  });

  test("stored bytes are never repaired: the input string is byte-identical after a repaired render", () => {
    const original = "```mermaid\ngraph TD;\nunclosed";
    const el = document.createElement("div");
    renderMessage(el, original, { repair: true });
    expect(original).toBe("```mermaid\ngraph TD;\nunclosed");
    // And the memo never ingests repaired bytes: a repaired pane render
    // stores nothing at all (no memo on the transient path).
    expect(htmlMemo.size).toBe(0);
  });
});

describe("rAF coalescing (pane.ts)", () => {
  test("three synchronous schedulePane calls in one frame -> one refresh, latest text", async () => {
    const frames: FrameRequestCallback[] = [];
    vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => frames.push(cb) && 1);
    try {
      const el = document.createElement("div");
      schedulePane(el, "a");
      schedulePane(el, "ab");
      schedulePane(el, "abc");
      expect(frames.length).toBe(1);
      frames[0](0);
      expect(paneRefreshCount()).toBe(1);
      expect(el.textContent).toContain("abc");
    } finally {
      vi.unstubAllGlobals();
    }
  });

  test("a replaced pane element still receives the pending text", async () => {
    const frames: FrameRequestCallback[] = [];
    vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => frames.push(cb) && 1);
    try {
      const stale = document.createElement("div");
      schedulePane(stale, "old");
      const fresh = document.createElement("div");
      schedulePane(fresh, "new"); // the rebuild swapped the element
      frames[0](0);
      expect(stale.textContent).toBe("");
      expect(fresh.textContent).toContain("new");
    } finally {
      vi.unstubAllGlobals();
    }
  });
});

describe("CodeRabbit round-2 F4: closed list-item fence recognizes the continuation closer", () => {
  test("- fence closed by `  ``` is CLOSED: no repair, no phantom block", () => {
    const src = "- ```mermaid\n  graph TD;\n  ```";
    const r = repairOpenFence(src);
    expect(r.opened).toBe(false);
    expect(r.openOffset).toBeNull();
    expect(r.text).toBe(src);
  });

  test("the marker form `- \`\`\`` still opens a NEW item, not a closer (695 pin intact)", () => {
    // Round-7 refinement, parser-pinned: the marker line is not a closer
    // — it ENDS item one (closing its fence as a completed node) and
    // OPENS item two, whose own fence is the open one. openOffset moves
    // to the SECOND fence's backticks, so the finished first diagram
    // hydrates while the partial second streams.
    const r = repairOpenFence("- ```mermaid\n  graph TD;\n- ```");
    expect(r.opened).toBe(true);
    expect(r.openOffset).toBe(27);
    expect(r.text.endsWith("\n  ```")).toBe(true);
  });

  test("closed list fence under repair:true hydrates exactly once", async () => {
    const el = document.createElement("div");
    renderMessage(el, "- ```mermaid\n  graph TD;\n  ```", { repair: true });
    await settle(el);
    expect(ph(el).dataset.renderState).toBe("rendered");
    expect(renderCalls).toBe(1);
  });

  test("blockquote fence closed with its `> ` marker still closes (688 shapes intact)", () => {
    const r = repairOpenFence("> ```mermaid\n> graph TD;\n> ```");
    expect(r.opened).toBe(false);
    expect(r.text).toBe("> ```mermaid\n> graph TD;\n> ```");
  });
});

// CodeRabbit round-7: the scanner's container rules re-derived from the
// pinned parser (11.0.0). Every expectation here is AST ground truth
// (probe suite: closed code node + surviving paragraph, or unterminated
// node at the exact offset): closed fences report NO open fence;
// container-relative closer depths close; content-depth lines stay open.
describe("round-7 repair container rules (parser-pinned)", () => {
  test("CRLF opener is detected; CRLF-closed text is not", () => {
    // The pinned parser accepts ```mermaid + \r\n as an open fence; the
    // old dot-matches-no-\r patterns saw nothing and let raw fence text
    // paint while the stream ran.
    const open = repairOpenFence("```mermaid\r\ngraph TD;");
    expect(open.opened).toBe(true);
    expect(open.openOffset).toBe(0);
    const closed = repairOpenFence("```mermaid\r\ngraph TD;\r\n```\r\n");
    expect(closed.opened).toBe(false);
    expect(closed.openOffset).toBe(null);
  });

  test("closers deeper than 3 absolute spaces close when container-relative ≤3", () => {
    // `- item` + blank + `  \`\`\`mermaid` opener: its `    \`\`\``
    // closer is relative-2 (closes — parser-pinned), while relative-6 is
    // CONTENT (stays open — parser-pinned the other way).
    expect(repairOpenFence("- item\n\n  ```mermaid\n  graph TD;\n    ```\n").openOffset).toBe(null);
    const content = repairOpenFence("- item\n\n  ```mermaid\n  graph TD;\n      ```\n");
    expect(content.openOffset).toBe(10); // fence still open: deeper line is content
  });

  test("blockquote closer without the marker space closes; `>`-less lines end the fence", () => {
    expect(repairOpenFence("> ```mermaid\n> graph TD;\n>```\n").openOffset).toBe(null);
    expect(repairOpenFence("> > ```mermaid\n> > x\n> >```\n").openOffset).toBe(null);
    // A line without `>` ends the blockquote — closing the fence — and
    // only OPENS a new one if that line itself carries a fence.
    expect(repairOpenFence("> ```mermaid\n> graph TD;\nfoo\n").openOffset).toBe(null);
    expect(repairOpenFence("> ```mermaid\n> graph TD;\n```mermaid\n").openOffset).toBe(25);
  });

  test("two `- ` items each opening a fence: the SECOND fence is the open one", () => {
    // The marker line ends item one (closing its completed diagram — it
    // may hydrate) and opens item two; streaming pins to the partial one.
    const r = repairOpenFence("- ```mermaid\n  graph TD;\n- ```mermaid\n  graph LR;\n");
    expect(r.opened).toBe(true);
    expect(r.openOffset).toBe(27);
    expect(r.text.endsWith("  ```")).toBe(true);
  });

  test("closer indent is capped at 3 RELATIVE to the fence's container column", () => {
    // CommonMark's closer cap is block-relative, not opener-relative
    // (probe: `   ` opener + `      ` closer stays OPEN — the 6-space
    // line is content; `   ` + `   ` closes). At column 0 that reads as
    // the classic absolute ≤3; inside a column-2 item it is relative ≤3
    // (the two-item pins above cover that face).
    expect(repairOpenFence("   ```mermaid\ngraph TD;\n   ```\n").openOffset).toBe(null); // relative 3 closes
    expect(repairOpenFence("   ```mermaid\ngraph TD;\n      ```\n").openOffset).toBe(3); // relative 6: content
    expect(repairOpenFence("```mermaid\ngraph TD;\n      ```\n").openOffset).toBe(0); // content
    expect(repairOpenFence("```mermaid\ngraph TD;\n    ```\n").openOffset).toBe(0); // content
  });

  test("round-12: blockquote marker-space both ways, quote exit by marker, list-only prefix", () => {
    // 7861: the marker space is OPTIONAL AFTER EACH `>` RUN, in both
    // directions — a `>``` (spaceless) opener still reads the first
    // space of `>    ``` as the marker's, leaving relative indent 3:
    // CLOSED (old code made the space optional only when the opener had
    // one, counting all four spaces as indent → stranded streaming).
    expect(repairOpenFence(">```mermaid\n> graph TD;\n>    ```\n").openOffset).toBe(null);
    // round-7 control, unchanged: `>``` closes a `> ` quote.
    expect(repairOpenFence("> ```mermaid\n> graph TD;\n>```\n").openOffset).toBe(null);
    // 7868: a list item's continuation REPLACES the empty prefix — `^`
    // matched every line, so a column-0 opener never terminated the
    // item's fence. Parser (remark-parse 11.0.0, probed): two code nodes
    // at 10 and 33 — the scanner must land on 33, and the appended
    // closer must use the item continuation (a column-0 suffix would
    // land back inside the open item as a second code block).
    const p6 = "- item\n\n  ```mermaid\n  graph TD;\n```mermaid\ngraph LR;";
    const r6 = repairOpenFence(p6);
    expect(r6.openOffset).toBe(33);
    // the appended closer belongs to the SECOND fence (the first closed at
    // the column-0 dedent): column-0 opener, column-0 closer — no suffix
    // can land back inside the closed item as an empty code block.
    expect(r6.text.endsWith("\n```")).toBe(true);
    // 7870: a BLOCKQUOTE is continued ONLY by `>` — spaces cannot hold a
    // quote at any column. `  ``` after a `> ` fence is an OUTER opener
    // (parser: nodes at 2 and 27), not a continuation the numeric column
    // test could satisfy.
    const p7 = "> ```mermaid\n> graph TD;\n  ```mermaid\n  graph LR;";
    const r7 = repairOpenFence(p7);
    expect(r7.openOffset).toBe(27);
    // the reopened fence lives in the OUTER container (empty flex): a
    // column-0 closer is relative-indent 0 — a valid close for the
    // column-2 opener; no quote marker can be fabricated onto it.
    expect(r7.text.endsWith("\n```")).toBe(true);
  });
  test("round-16: up to 3 spaces of marker INDENT before each `>` continues (and closes) the quote", () => {
    // 7875-thread: the continuation matcher pinned the quote marker to
    // column 0, so a legally indented `  > graph TD;` was read as a
    // container exit and the pipeline hydrated the partial fence instead
    // of streaming it. Parser (remark-parse 11.0.0, probed): the fence
    // stays OPEN to EOF — code node 2-26, value "graph TD;" (marker
    // stripped). CommonMark admits 0-3 spaces before EACH blockquote
    // marker; the numeric `indentOf < containerCol` test cannot express
    // that a marker at column 0..3 continues a quote OPENED at column 2.
    const p1 = "> ```mermaid\n  > graph TD;";
    expect(repairOpenFence(p1).openOffset).toBe(2);
    // reverse shape: opener's marker at column 2, continuation's at 0 —
    // the OPENED side is equally flexible (parser: code 4-26, same value).
    expect(repairOpenFence("  > ```mermaid\n> graph TD;").openOffset).toBe(4);
    // closer side (parser-probed the other way): `   > ``` at marker
    // indent 3 CLOSES the quote's fence — value ends before the line,
    // node 2-33 — so nothing may be appended, and the line must NOT be
    // re-read as a fresh outer opener (pre-fix made it one).
    expect(repairOpenFence("> ```mermaid\n> graph TD;\n   > ```").openOffset).toBe(null);
    // nested quote: indent applies before EVERY marker (parser: 4-19,
    // value "x").
    expect(repairOpenFence("> > ```m\n   >   > x").openOffset).toBe(4);
    // 7870 control, unchanged: a non-blank line WITHOUT a marker still
    // ends the quote at any indentation — `  ```mermaid` reopens OUTER
    // (parser: second code node at 27).
    expect(repairOpenFence("> ```mermaid\n> graph TD;\n  ```mermaid\n  graph LR;").openOffset).toBe(27);
  });
});
