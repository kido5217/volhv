// Inspector renderers (sessions task 4.2/4.3) over a fake DOM: badge
// markers, tombstone strike-through and non-selection, unsynced retry/
// discard affordances, and — the load-bearing one — INERTNESS: peer-
// authored entity text (HTML markup in names/titles/preview messages)
// must reach text nodes, never elements (design D7). The fake exposes no
// innerHTML at all, so any builder regression throws here.

import { LoroDoc } from "loro-crdt";
import { describe, expect, test } from "vitest";
import {
  renderInspector,
  renderPreview,
  type PendingMarker,
  type Ui,
  type UiElement,
} from "../src/inspect";

class FakeText {
  constructor(public text: string) {}
  get textContent(): string {
    return this.text;
  }
}

class FakeEl {
  className = "";
  type: string | undefined;
  childNodes: Array<FakeEl | FakeText> = [];
  private own: string | null = null;
  constructor(public tag: string) {}
  get textContent(): string | null {
    if (this.own !== null) return this.own;
    return this.childNodes.map((c) => c.textContent).join("");
  }
  set textContent(value: string | null) {
    this.own = value;
    if (value !== null) this.childNodes = []; // matches DOM: setting text wipes children
  }
  append(...nodes: Array<FakeEl | FakeText>): void {
    this.own = null;
    this.childNodes.push(...nodes);
  }
  descendants(): FakeEl[] {
    const out: FakeEl[] = [];
    for (const child of this.childNodes) {
      if (child instanceof FakeEl) {
        out.push(child, ...child.descendants());
      }
    }
    return out;
  }
  textLeaves(): FakeText[] {
    const out: FakeText[] = [];
    for (const child of this.childNodes) {
      if (child instanceof FakeText) out.push(child);
      else if (child instanceof FakeEl) out.push(...child.textLeaves());
    }
    return out;
  }
}

const ui: Ui = {
  createElement: (tag) => new FakeEl(tag) as unknown as ReturnType<Ui["createElement"]>,
  createTextNode: (text) => new FakeText(text) as unknown as ReturnType<Ui["createTextNode"]>,
};

const MARKUP = '<img src=x onerror="alert(1)">';

function docWith(opts: {
  projects?: [id: string, text: string][];
  projectsOrder?: string[];
  sessions?: [id: string, text: string][];
  sessionsOrder?: string[];
}) {
  const doc = new LoroDoc();
  for (const [id, text] of opts.projects ?? []) doc.getMap("projects").set(id, text);
  for (const id of opts.projectsOrder ?? []) doc.getMovableList("projects_order").push(id);
  for (const [id, text] of opts.sessions ?? []) doc.getMap("sessions").set(id, text);
  for (const id of opts.sessionsOrder ?? []) doc.getMovableList("sessions_order").push(id);
  doc.commit();
  return doc;
}

function tree(doc: LoroDoc, pending = new Map<string, PendingMarker>()) {
  const out = renderInspector(ui, {
    doc,
    pending,
    selectedProjectId: null,
    selectedSessionId: null,
  });
  return { ...out, root: out.root as unknown as FakeEl };
}

// Builders hand back facade nodes; tests judge the fake behind them.
function fake(el: UiElement): FakeEl {
  return el as unknown as FakeEl;
}

describe("inert rendering (the peer-text XSS gate)", () => {
  test("HTML markup in a project name/title/path yields text nodes, not elements", () => {
    const doc = docWith({
      projects: [[`P1`, JSON.stringify({ name: MARKUP, path: `dir/${MARKUP}` })]],
      projectsOrder: ["P1"],
      sessions: [
        [
          "S1",
          JSON.stringify({ project: "P1", title: `<script>alert("t")</script>`, tip: null }),
        ],
      ],
      sessionsOrder: ["S1"],
    });
    const { root, rows } = tree(doc);
    // Nothing parsed: every element in the tree is one the builder made.
    for (const el of root.descendants()) {
      expect(["div", "span", "button"]).toContain(el.tag);
    }
    // The markup survives as literal text.
    expect(rows[0].el.textContent).toContain(MARKUP);
    const sessionRow = rows.find((r) => r.kind === "session")!;
    expect(sessionRow.el.textContent).toContain('<script>alert("t")</script>');
  });

  test("preview messages reach createTextNode and never become markup", () => {
    const pane = fake(
      renderPreview(ui, {
        kind: "data",
        data: {
          parent: "T1",
          truncated: { applied: true, dropped: 3 },
          messages: [
            { role: "user", content: MARKUP },
            { role: "assistant", content: "plain" },
          ],
        },
      }),
    );
    const leaves = pane.textLeaves(); // only createTextNode leaves exist here
    expect(leaves.map((l) => l.text)).toEqual([`user: ${MARKUP}`, "assistant: plain"]);
    for (const el of pane.descendants()) expect(["div", "span"]).toContain(el.tag);
    expect(pane.textContent).toContain("older messages dropped: 3");
  });

  test("preview empty and error states are plain text", () => {
    const empty = fake(
      renderPreview(ui, {
        kind: "empty",
        note: "no tip yet — this session has no context",
      }),
    );
    expect(empty.className).toContain("empty");
    expect(empty.textContent).toBe("no tip yet — this session has no context");
    const err = fake(renderPreview(ui, { kind: "error", text: "context preview failed" }));
    expect(err.className).toContain("error");
    expect(err.textContent).toBe("context preview failed");
  });

  test("hostile preview payloads (null role, non-array messages) render as text, not throw", () => {
    const pane = fake(
      renderPreview(ui, {
        kind: "data",
        data: {
          parent: null,
          truncated: { applied: false, dropped: null },
          messages: [{ role: "weird", content: MARKUP }] as unknown as never,
        } as never,
      }),
    );
    expect(pane.textLeaves()[0]!.text).toBe(`weird: ${MARKUP}`);
  });
});

describe("tree structure and markers", () => {
  const baseDoc = () =>
    docWith({
      projects: [
        ["P1", JSON.stringify({ name: "alpha", path: "/srv/alpha" })],
        ["P2", JSON.stringify({ name: "dead", path: "/srv/dead", deleted: true })],
      ],
      projectsOrder: ["P1", "P2"],
      sessions: [
        ["S1", JSON.stringify({ project: "P1", title: "live", tip: "B7" })],
        ["S2", JSON.stringify({ project: "P1", title: "gone", tip: null, deleted: true })],
        ["S3", JSON.stringify({ project: "P9", title: "orphan", tip: null })],
      ],
      sessionsOrder: ["S1", "S2", "S3"],
    });

  test("projects nest their sessions in display order; tips marked; null tip reads 'no tip'", () => {
    const { root, rows } = tree(baseDoc());
    expect(rows.map((r) => `${r.kind}:${r.id}`)).toEqual([
      "project:P1",
      "session:S1",
      "session:S2",
      "project:P2",
      "session:S3",
    ]);
    const s1 = rows.find((r) => r.id === "S1")!;
    expect(s1.el.textContent).toContain("tip B7");
    const s2 = rows.find((r) => r.id === "S2")!;
    expect(s2.el.textContent).toContain("no tip");
    // S3 (project P9 missing) lands in the orphan group, last.
    expect(root.textContent).toContain("orphaned");
  });

  test("tombstoned rows are struck through, unselectable, and button-less", () => {
    const { rows } = tree(baseDoc());
    const dead = rows.find((r) => r.id === "P2")!;
    expect(dead.deleted).toBe(true);
    expect(dead.selectable).toBe(false);
    expect(dead.el.className).toContain("tomb");
    expect(dead.tombstoneBtn).toBeNull();
    expect(dead.newSessionBtn).toBeNull();
    const gone = rows.find((r) => r.id === "S2")!;
    expect(gone.selectable).toBe(false);
    expect(gone.el.className).toContain("tomb");
    expect(gone.tombstoneBtn).toBeNull();
  });

  test("pending writes carry the 'unsaved' marker; timed-out ones get Retry and Discard", () => {
    const pending = new Map<string, PendingMarker>([
      ["sessions:S1", "pending"],
      ["projects:P1", "unsynced"],
    ]);
    const { rows } = tree(baseDoc(), pending);
    const s1 = rows.find((r) => r.id === "S1")!;
    expect(s1.el.textContent).toContain("unsaved");
    expect(s1.retryBtn).toBeNull(); // pending, not yet timed out
    const p1 = rows.find((r) => r.id === "P1")!;
    expect(p1.el.textContent).toContain("unsynced");
    expect(p1.retryBtn).not.toBeNull();
    expect(p1.discardBtn).not.toBeNull();
  });
});
