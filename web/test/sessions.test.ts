// Session model readers (sessions task 4.2): order-list readers with
// missing/tombstoned filtering, block→session badge derivation across a
// split, tombstone semantics, canonical entry encode/decode.

import { LoroDoc } from "loro-crdt";
import { describe, expect, test } from "vitest";
import {
  decodeProject,
  decodeSession,
  encodeEntry,
  findProject,
  findSession,
  isDeleted,
  liveProjects,
  liveSessions,
  orderIds,
  parentChain,
  parentsReader,
  readProjects,
  readSessions,
  sessionBadges,
  splitTitle,
  type ProjectEntry,
  type SessionEntry,
} from "../src/sessions";

function entry(e: SessionEntry): string {
  return encodeEntry(e);
}
function project(e: ProjectEntry): string {
  return encodeEntry(e);
}

/** A doc shaped exactly like the synced state: server containers
 * (order/parents) plus the four opinion containers. */
function buildDoc(opts: {
  projects?: [id: string, text: string][];
  projectsOrder?: string[];
  sessions?: [id: string, text: string][];
  sessionsOrder?: string[];
  parents?: [block: string, parent: string][];
}) {
  const doc = new LoroDoc();
  for (const [id, text] of opts.projects ?? []) doc.getMap("projects").set(id, text);
  for (const id of opts.projectsOrder ?? []) doc.getMovableList("projects_order").push(id);
  for (const [id, text] of opts.sessions ?? []) doc.getMap("sessions").set(id, text);
  for (const id of opts.sessionsOrder ?? []) doc.getMovableList("sessions_order").push(id);
  for (const [block, parent] of opts.parents ?? []) doc.getMap("parents").set(block, parent);
  doc.commit();
  return doc;
}

// Chain B1(root) ← B2 ← B3 — parents entries only for non-root blocks,
// exactly as the server's place_block writes them.
const CHAIN: [string, string][] = [
  ["B2", "B1"],
  ["B3", "B2"],
];

describe("order-list readers", () => {
  test("ids referencing missing entries are tolerated and filtered", () => {
    const doc = buildDoc({
      projects: [["P1", project({ name: "one", path: "/r/one" })]],
      projectsOrder: ["GHOST", "P1", "ALSO-GHOST"],
    });
    expect(orderIds(doc, "projects_order")).toEqual(["GHOST", "P1", "ALSO-GHOST"]);
    expect(readProjects(doc).map((p) => p.id)).toEqual(["P1"]);
  });

  test("a re-pushed id (staging re-fork replay) collapses to its first position", () => {
    // D4 mechanics: a pending create replayed after a re-fork CAN land
    // twice in the MovableList. Readers must render the entity once.
    const doc = buildDoc({
      projects: [
        ["P1", project({ name: "one", path: "/r/one" })],
        ["P2", project({ name: "two", path: "/r/two" })],
      ],
      projectsOrder: ["P1", "P2", "P1"],
    });
    expect(orderIds(doc, "projects_order")).toEqual(["P1", "P2"]);
    expect(readProjects(doc).map((p) => p.id)).toEqual(["P1", "P2"]);
  });

  test("a map key that never reached the order list still reads, appended", () => {
    const doc = buildDoc({
      projects: [
        ["P1", project({ name: "one", path: "/r/one" })],
        ["P9", project({ name: "late", path: "/r/late" })],
      ],
      projectsOrder: ["P1"],
    });
    expect(readProjects(doc).map((p) => p.id)).toEqual(["P1", "P9"]);
  });
});

describe("entry codec", () => {
  test("deleted:false never encodes; deleted:true survives", () => {
    const clean = encodeEntry({
      name: "n",
      path: "/r/n",
      deleted: false as unknown as true | undefined,
    });
    expect(clean).not.toContain("deleted");
    const tomb = encodeEntry({ name: "n", path: "/r/n", deleted: true });
    expect(JSON.parse(tomb).deleted).toBe(true);
  });

  test("golden wire shape — byte-exact entry text the server gate accepts", () => {
    // Cross-language contract witness for D3's canonical shapes: the
    // server's restart-replay test embeds these exact bytes
    // (server/tests/opinion_writeback.rs, `01SESSIONRESTARTAAAAAAA`).
    // Key order is JSON insertion order — change this encoding and the
    // server fixture must be re-embedded in the same commit.
    expect(
      encodeEntry({
        project: "01PARENT000000000000000000",
        title: "Persisted",
        tip: null,
      }),
    ).toBe('{"project":"01PARENT000000000000000000","title":"Persisted","tip":null}');
    expect(encodeEntry({ name: "Alpha", path: "/srv/alpha/notes" })).toBe(
      '{"name":"Alpha","path":"/srv/alpha/notes"}',
    );
  });

  test("unknown extra fields decode and re-encode verbatim", () => {
    const raw = '{"project":"","title":"t","tip":null,"future":42}';
    const s = decodeSession(raw)!;
    expect((s as Record<string, unknown>).future).toBe(42);
    expect(JSON.parse(encodeEntry(s)).future).toBe(42);
  });

  test("malformed entries read as null; missing tip canonicalizes to null", () => {
    expect(decodeSession("not json")).toBeNull();
    expect(decodeSession('{"title":1,"project":""}')).toBeNull(); // wrong type
    expect(decodeSession('{"project":"","title":"t","tip":7}')).toBeNull(); // tip type
    expect(decodeSession('{"project":"","title":"t"}')!.tip).toBeNull();
    expect(decodeProject('{"name":"n"}')).toBeNull(); // path missing
  });
});

describe("tip chain membership", () => {
  test("a tip's chain covers the tip and every ancestor to root", () => {
    const doc = buildDoc({ parents: CHAIN });
    expect(parentChain("B3", parentsReader(doc))).toEqual(["B3", "B2", "B1"]);
  });
  test("a root tip yields just itself (roots carry no parents entry)", () => {
    const doc = buildDoc({ parents: CHAIN });
    expect(parentChain("B1", parentsReader(doc))).toEqual(["B1"]);
  });
  test("a corrupt parent cycle terminates instead of looping", () => {
    const doc = buildDoc({
      parents: [
        ["X", "Y"],
        ["Y", "X"],
      ],
    });
    expect(parentChain("X", parentsReader(doc))).toEqual(["X", "Y"]);
  });
});

describe("block→session badges", () => {
  const splitDoc = () =>
    buildDoc({
      sessions: [
        ["S1", entry({ project: "", title: "orig", tip: "B3" })],
        ["S2", entry({ project: "", title: "fork", tip: "B2" })],
      ],
      sessionsOrder: ["S1", "S2"],
      parents: CHAIN,
    });

  test("a split shares history: both badges up to and including the split point", () => {
    const badges = sessionBadges(splitDoc());
    expect(badges.get("B1")).toEqual(["S1", "S2"]);
    expect(badges.get("B2")).toEqual(["S1", "S2"]); // split point inclusive
    expect(badges.get("B3")).toEqual(["S1"]); // divergent tail: own badge only
  });

  test("a null tip contributes no badges", () => {
    const doc = buildDoc({
      sessions: [["S1", entry({ project: "", title: "empty", tip: null })]],
      sessionsOrder: ["S1"],
      parents: CHAIN,
    });
    expect(sessionBadges(doc).size).toBe(0);
  });

  test("tombstoned sessions keep their badges (blocks outlive the opinion)", () => {
    const doc = buildDoc({
      sessions: [
        ["S1", entry({ project: "", title: "gone", tip: "B3", deleted: true })],
        ["S2", entry({ project: "", title: "live", tip: "B2" })],
      ],
      sessionsOrder: ["S1", "S2"],
      parents: CHAIN,
    });
    expect(badges0(sessionBadges(doc).get("B1"))).toContain("S1");
    expect(badges0(sessionBadges(doc).get("B1"))).toContain("S2");
  });
});

function badges0(list: string[] | undefined): string[] {
  return list ?? [];
}

describe("tombstone filtering", () => {
  const doc = buildDoc({
    projects: [
      ["P1", project({ name: "live", path: "/r/live" })],
      ["P2", project({ name: "dead", path: "/r/dead", deleted: true })],
    ],
    projectsOrder: ["P1", "P2"],
    sessions: [
      ["S1", entry({ project: "P1", title: "live", tip: null })],
      ["S2", entry({ project: "P1", title: "dead", tip: "B9", deleted: true })],
    ],
    sessionsOrder: ["S1", "S2"],
  });

  test("full readers keep tombstones (renderers strike them), live readers filter", () => {
    expect(readProjects(doc).length).toBe(2);
    expect(liveProjects(doc).map((p) => p.id)).toEqual(["P1"]);
    expect(readSessions(doc).length).toBe(2);
    expect(liveSessions(doc).map((s) => s.id)).toEqual(["S1"]);
  });

  test("isDeleted is true only for the literal flag", () => {
    expect(isDeleted({ project: "", title: "t", tip: null })).toBe(false);
    expect(isDeleted({ project: "", title: "t", tip: null, deleted: true })).toBe(true);
  });

  test("findSession/findProject round-trip synced entries", () => {
    const s = findSession(doc, "S1")!;
    expect(s.entry.title).toBe("live");
    expect(findSession(doc, "NOPE")).toBeNull();
    expect(findProject(doc, "P2")!.entry.deleted).toBe(true); // tombstones still findable
    expect(findProject(doc, "NOPE")).toBeNull();
  });
});

describe("split-title rule (D5)", () => {
  // The rule alone — main.ts composes the create with `encodeEntry`
  // like any other, so only the naming rule lives in src.
  test("the split is titled from the trimmed source title", () => {
    const source = { id: "S1", entry: { project: "PX", title: "  Chat  ", tip: "B3" } };
    expect(splitTitle(source)).toBe("Chat (split)");
  });
  test("blank or absent source yields the generic base title", () => {
    expect(splitTitle(null)).toBe("Session (split)");
    expect(splitTitle({ id: "S1", entry: { project: "P", title: "   ", tip: null } })).toBe(
      "Session (split)",
    );
  });
});
