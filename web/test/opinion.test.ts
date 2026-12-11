// Staging write-back lane (sessions task 4.1/4.2): optimistic writes live
// only in the staging fork; the relay echo is the commit ack; err-4
// discards staged ops; the timeout marks writes unsynced; the tip-move is
// authored when a tracked turn's response block arrives. Fake WebSocket +
// fake fetch throughout — the real server is not needed (sync.test.ts
// precedent).

import { EphemeralStore, LoroDoc } from "loro-crdt";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import {
  ERR_OPINION_SCHEMA,
  ERR_TURN_FAILURE,
  GHOST_GRACE_MS,
  OPINION_PENDING_TIMEOUT_MS,
  SyncClient,
  TAG_EPHEMERAL,
  TAG_ERR,
  TAG_HELLO,
  TAG_UPDATE,
  decodeFrame,
  type Block,
  type Deps,
} from "../src/sync";

const t = new TextEncoder();

function fakeSocket() {
  const ws = {
    binaryType: "",
    // Mirrors native states: a CONNECTING socket THROWS on send (the
    // lane's readyState guard exists precisely for this); openSocket()
    // plays the OPEN transition (fires onopen, as the browser does).
    readyState: 0,
    onopen: null as null | (() => void),
    onmessage: null as null | ((ev: { data: ArrayBuffer }) => void),
    onclose: null as null | (() => void),
    sent: [] as Uint8Array[],
    closed: false,
    send(data: Uint8Array) {
      if (this.readyState !== 1) throw new Error("InvalidStateError");
      this.sent.push(data);
    },
    openSocket() {
      this.readyState = 1;
      this.onopen?.();
    },
    close() {
      this.closed = true;
      this.readyState = 3;
      // Natives fire onclose after close() (unless the handler was
      // nulled first — the stale-client path leans on exactly that).
      // Without this, the client's close→null→re-arm sequence is
      // unobservable here and reconnect behavior goes untested.
      this.onclose?.();
    },
  };
  return ws;
}

interface Harness {
  client: SyncClient;
  socket: ReturnType<typeof fakeSocket>;
  /** The fake server replica: imports what we send, like the real one. */
  server: LoroDoc;
  /** Deliver the newest sent 0x02 frame back (the relay echo = ack). */
  echo(): void;
  /** Deliver an arbitrary doc update as a 0x02 frame (a peer's write). */
  deliverPeer(update: Uint8Array): void;
  /**
   * PR #21 round 19 (Major): model the relay having IMPORTED every
   * 0x02 frame the socket delivered since frame `from` (the frames
   * whose echoes the fixture withheld still rode a live socket — the
   * server holds them), then replay the server's state to the client.
   * Ghost spans reaching the doc is the only coverage evidence a row
   * may close on; a foreign fork's coverage never carries a ghost.
   */
  deliverWire(from: number): void;
  updateFrames(): Uint8Array[];
  pending(): { key: string; state: string }[];
  rejected: string[];
  /** onChange notification count — tests assert the UI wake-up fires. */
  changes: { n: number };
  /** Factory-call count: proof `start()` was never reached again. */
  factories: { n: number };
}

function harness(blocks: Record<string, Block> = {}): Harness {
  const socket = fakeSocket();
  const server = new LoroDoc();
  const rejected: string[] = [];
  // Counts repaint notifications so tests can require the UI wake-up,
  // not just the state transition (Retry/Discard buttons render from it).
  const changes = { n: 0 };
  // A `closed` flag or an unset handler cannot distinguish "reconnect
  // never started" from "a new connection was already attempted": only
  // the factory call count proves the socket-construction boundary.
  const factories = { n: 0 };
  const deps: Deps = {
    fetch: async (input) => {
      const url = String(input);
      if (url === "/blocks") return new Response("[]", { status: 200 });
      if (url.startsWith("/blocks/")) {
        const block = blocks[url.slice("/blocks/".length)];
        return block
          ? new Response(JSON.stringify(block), { status: 200 })
          : new Response("no such block", { status: 404 });
      }
      throw new Error(`unexpected fetch: ${url}`);
    },
    WebSocket: () => {
      factories.n += 1;
      return socket as unknown as WebSocket;
    },
  };
  const client = new SyncClient(
    deps,
    {
      onChange: () => {
        changes.n += 1;
      },
      onStaleClient: () => {},
      onTurnFailure: () => {},
      onOpinionRejected: (r) => rejected.push(r),
    },
    "ws://test/ws",
  );
  function updateFrames(): Uint8Array[] {
    return socket.sent
      .map((f) => decodeFrame(f.slice().buffer as ArrayBuffer))
      .filter((f) => f.tag === TAG_UPDATE)
      .map((f) => f.body);
  }
  return {
    client,
    socket,
    server,
    changes,
    factories,
    updateFrames,
    echo() {
      const frames = updateFrames();
      const update = frames[frames.length - 1];
      if (!update) throw new Error("no 0x02 frame was sent");
      // No gate in this fake — the client-side lane under test is the
      // staging/ack machinery. The gate's acceptance of the EXACT entry
      // bytes these tests author is pinned cross-language: golden
      // `encodeEntry` output in test/sessions.test.ts is embedded
      // byte-for-byte in the server suite (opinion_writeback.rs
      // `01SESSIONRESTARTAAAAAAA`), which runs the real gate on them.
      server.import(update);
      socket.onmessage!({ data: Uint8Array.from([TAG_UPDATE, ...update]).buffer });
    },
    deliverPeer(update) {
      server.import(update);
      socket.onmessage!({ data: Uint8Array.from([TAG_UPDATE, ...update]).buffer });
    },
    deliverWire(from) {
      for (const f of updateFrames().slice(from)) server.import(f);
      const update = server.export({ mode: "update" });
      socket.onmessage!({ data: Uint8Array.from([TAG_UPDATE, ...update]).buffer });
    },
    pending: () => client.pendingOpinions().map((p) => ({ key: p.key, state: p.state })),
    rejected,
  };
}

const PROJECT_TEXT = '{"name":"proj","path":"/srv/work/proj"}';
/**
 * Place blocks on the trunk the way the server's commit does: push ids
 * onto the `order` movable list IN COMMIT ORDER — a block's position
 * there is its commit sequence, and it is the tip-move arbiter
 * (clock-free by construction).
 */
function placeBlocks(h: Harness, ...ids: string[]): void {
  const placer = new LoroDoc();
  const ml = placer.getMovableList<string>("order");
  for (const id of ids) ml.push(id);
  placer.commit();
  h.deliverPeer(placer.export({ mode: "update" }));
}

const SESSION_TEXT = '{"project":"P1","title":"chat","tip":null}';
const sessionText = (tip: string | null) =>
  `{"project":"","title":"s","tip":${tip === null ? "null" : JSON.stringify(tip)}}`;
const RESPONSE_EARLY = "01RESPONSEEARLYAAAAAAAAAAA"; // 26 chars, E < L
const RESPONSE_LATE = "01RESPONSELATEAAAAAAAAAAAA";
const CORRECTED = "01CORRECTEDAAAAAAAAAAAAAAA"; // 26 chars

beforeEach(() => {
  vi.useFakeTimers();
});
afterEach(() => {
  vi.useRealTimers();
});

describe("staging lane: writes never touch the syncing doc", () => {
  test("a staged create renders, sends 0x02, and leaves the syncing doc clean", () => {
    const h = harness();
    h.client.start();
    h.socket.openSocket();
    h.client.stageOpinion("projects", "P1", PROJECT_TEXT, { create: true });
    // Rendered view (doc ⊕ staging) shows it optimistically…
    expect(h.client.renderView().getMap("projects").get("P1")).toBe(PROJECT_TEXT);
    expect(h.client.renderView().getMovableList<string>("projects_order").toArray()).toEqual([
      "P1",
    ]);
    // …the syncing doc holds NOTHING of it (D4: no compensating delete,
    // because nothing was ever applied there).
    expect(h.client.doc.getMap("projects").get("P1")).toBeUndefined();
    expect(h.client.doc.getMovableList<string>("projects_order").toArray()).toEqual([]);
    // Wire: exactly one 0x02 frame carrying the staged bytes.
    expect(h.updateFrames().length).toBe(1);
    expect(h.pending()).toEqual([{ key: "projects:P1", state: "pending" }]);
  });

  test("staging without a connection queues; the resync hello is followed by a re-export", () => {
    const h = harness();
    h.client.stageOpinion("sessions", "S1", SESSION_TEXT, { create: true }); // no start()
    expect(h.updateFrames().length).toBe(0);
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    h.client.start();
    h.socket.openSocket();
    const hello = h.socket.sent[0]!;
    expect(decodeFrame(hello.slice().buffer as ArrayBuffer).tag).toBe(TAG_HELLO);
    expect(h.updateFrames().length).toBe(1); // retry re-export after resync
  });

  test("staging while the socket CONNECTS neither throws nor skips the send-on-open", async () => {
    // A native WebSocket in CONNECTING throws InvalidStateError on send;
    // the lane must skip the send (onopen resends) yet still track the
    // write and notify. A stage during connect that threw skipped the
    // write entirely.
    const h = harness();
    h.client.start(); // socket exists, still CONNECTING (readyState 0)
    h.client.stageOpinion("sessions", "S1", SESSION_TEXT, { create: true });
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    expect(h.updateFrames().length).toBe(0); // nothing sent pre-open
    // The open transition resends the deferred write (behind hello):
    // the guard deferred it, nothing was lost.
    h.socket.openSocket();
    await Promise.resolve();
    expect(h.updateFrames().length).toBe(1);
  });
});

describe("the relay echo is the commit ack", () => {
  test("ack applies the entry exactly once and re-forks staging", () => {
    const h = harness();
    h.client.start();
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S1", SESSION_TEXT, { create: true });
    h.echo();
    expect(h.pending()).toEqual([]);
    const order = h.client.doc.getMovableList<string>("sessions_order").toArray();
    expect(order).toEqual(["S1"]); // not ["S1","S1"]: one entry, one ack
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(SESSION_TEXT);
    // A replayed echo (server relays twice) stays inert.
    h.socket.onmessage!({
      data: Uint8Array.from([TAG_UPDATE, ...h.updateFrames().at(-1)!]).buffer,
    });
    expect(h.client.doc.getMovableList<string>("sessions_order").toArray()).toEqual(["S1"]);
    // The rendered view after ack also renders exactly once (re-forked
    // staging = doc + nothing pending).
    expect(h.client.renderView().getMovableList<string>("sessions_order").toArray()).toEqual([
      "S1",
    ]);
  });

  test("a re-staged create (no-op set, re-push guard) settles immediately after ack", () => {
    // Sequence that used to risk a double order entry and a dead marker:
    // stage, ack, then a follow-up write re-stages the pending order
    // insert. The id-guard makes the re-push a no-op, and an
    // export-nothing write is acked at once — no stuck "unsaved".
    const h = harness();
    h.client.start();
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S1", SESSION_TEXT, { create: true });
    h.echo();
    h.client.stageOpinion("sessions", "S1", SESSION_TEXT, { create: true });
    expect(h.pending()).toEqual([]); // settled, not pending-until-echo
    expect(h.client.renderView().getMovableList<string>("sessions_order").toArray()).toEqual([
      "S1",
    ]);
  });

  test("an echo of the FIRST send cannot ack a REWRITE", () => {
    // Ack records exist to match a send's echo. When the text changes
    // before the first echo lands, the old records must NOT survive:
    // the first frame's echo covers only the FIRST staging version and
    // would clear the rewrite, dropping it from reconnect resends.
    const h = harness();
    h.client.start();
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S1", SESSION_TEXT, { create: true });
    // Rewrite BEFORE any echo: the obligation changed, watermarks reset.
    const TEXT2 = '{"project":"P1","title":"chat","tip":null,"edited":true}';
    h.client.stageOpinion("sessions", "S1", TEXT2);
    // Deliver ONLY the first frame's echo.
    const first = h.updateFrames()[0]!;
    h.server.import(first);
    h.socket.onmessage!({ data: Uint8Array.from([TAG_UPDATE, ...first]).buffer });
    // The rewrite is still owed: pending, rendered, and its sweep armed.
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    expect(h.client.renderView().getMap("sessions").get("S1")).toBe(TEXT2);
    h.echo(); // the newest frame carries the rewrite
    // Round-19 doctrine: the rewrite's coverage alone does NOT close
    // the row — the first send rode a retired fork, and a foreign
    // fork's coverage never carries it (PR #21 Major). The close comes
    // when the server's next catch-up covers the old fork's span:
    // PR #21 round 19 (Major): a foreign fork's coverage never carries
    // the ghost. The close arrives when the server's catch-up covers
    // the abandoned fork's span — and the server only holds what the
    // wire actually delivered, so import every sent frame (as the real
    // relay does) before replaying its state.
    for (const f of h.updateFrames()) h.server.import(f);
    h.deliverPeer(h.server.export({ mode: "update" }));
    expect(h.pending()).toEqual([]);
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(TEXT2);
  });

  test("an already-synced re-stage settles offline (no socket, no watermark)", () => {
    // After an ack, disconnect and re-stage the identical entry with
    // create: the entry and the order insertion are no-ops against the
    // doc. With no socket the send records no watermark, so the only
    // honest settlement is comparing against the DOC — an offline compare
    // would wrongly mark synced content unsynced on the sweep.
    const h = harness();
    h.client.start();
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S1", SESSION_TEXT, { create: true });
    h.echo();
    h.socket.close();
    h.client.stageOpinion("sessions", "S1", SESSION_TEXT, { create: true });
    expect(h.pending()).toEqual([]);
    vi.advanceTimersByTime(OPINION_PENDING_TIMEOUT_MS);
    expect(h.pending()).toEqual([]); // never flapped to unsynced
  });

  test("un-acked writes survive a re-fork when an unrelated peer update lands", () => {
    const h = harness();
    h.client.start();
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S1", SESSION_TEXT, { create: true });
    // A peer's write arrives BEFORE our echo: staging re-forks from the
    // merged doc and our staged entry must still render, still pending.
    const peer = new LoroDoc();
    peer.getMap("projects").set("PP", '{"name":"peer","path":"/srv/work/peer"}');
    peer.getMovableList("projects_order").push("PP");
    peer.commit();
    h.deliverPeer(peer.export({ mode: "update" }));
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    expect(h.client.renderView().getMap("sessions").get("S1")).toBe(SESSION_TEXT);
    expect(h.client.renderView().getMap("projects").get("PP")).toBeDefined();
    // Our echo still lands fine afterwards: the re-export starts from the
    // doc's newer state, so the frame carries only our ops. The re-fork
    // above re-staged with the push gated (the first send is still
    // in flight), so the auto-resend frame carries the ENTRY only — its
    // coverage settles the text but cannot ack the placement obligation.
    // The doc-held text plus a still-pending row is the honest state
    // until a frame carrying the order position is covered.
    h.echo();
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(SESSION_TEXT);
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    // The create's push never left the client a second time: its
    // ORIGINAL frame is still decidable-incoming, so the restage holds
    // the push (no duplicate op) and the row waits for the evidence —
    // the frame that actually carries the placement. When its echo
    // lands, the row clears with exactly ONE placement.
    const createFrame = h.updateFrames()[0]!;
    h.socket.onmessage!({ data: Uint8Array.from([TAG_UPDATE, ...createFrame]).buffer });
    expect(h.pending()).toEqual([]);
    expect(
      h.client.doc.getMovableList<string>("sessions_order").toArray().map(String),
    ).toEqual(["S1"]);
  });
});

describe("err code 4 discards staged ops", () => {
  test("staged writes vanish, the syncing doc never held them, the page learns why", () => {
    const h = harness();
    h.client.start();
    h.socket.openSocket();
    h.client.stageOpinion("projects", "PX", '{"name":"x","path":"/etc/nope"}', {
      create: true,
    });
    h.socket.onmessage!({
      data: Uint8Array.from([TAG_ERR, ERR_OPINION_SCHEMA, ...t.encode("path outside roots")])
        .buffer,
    });
    expect(h.client.renderView().getMap("projects").get("PX")).toBeUndefined();
    expect(h.client.renderView().getMovableList<string>("projects_order").toArray()).toEqual([]);
    expect(h.client.doc.getMap("projects").get("PX")).toBeUndefined();
    expect(h.client.pendingOpinions()).toEqual([]);
    expect(h.rejected).toEqual(["path outside roots"]);
    // The connection is NOT closed (unlike codes 1/2).
    expect(h.socket.closed).toBe(false);
  });

  test("a discard re-fork drops the staged ops but keeps acked state", () => {
    const h = harness();
    h.client.start();
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S1", SESSION_TEXT, { create: true });
    h.echo(); // S1 lands
    h.client.stageOpinion("sessions", "S2", '{"project":"P1","title":"bad","tip":"GHOST"}', {
      create: true,
    });
    h.socket.onmessage!({
      data: Uint8Array.from([TAG_ERR, ERR_OPINION_SCHEMA, ...t.encode("no such block")]).buffer,
    });
    expect(h.client.renderView().getMap("sessions").get("S2")).toBeUndefined();
    expect(h.client.renderView().getMap("sessions").get("S1")).toBe(SESSION_TEXT); // acked stays
  });
});

describe("pending timeout → unsynced → retry / discard", () => {
  test("a write past the timeout flips to unsynced and repaints; retry re-exports", async () => {
    const h = harness();
    h.client.start();
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "ST", SESSION_TEXT, { create: true });
    const framesBefore = h.updateFrames().length;
    const changesBefore = h.changes.n;
    await vi.advanceTimersByTimeAsync(OPINION_PENDING_TIMEOUT_MS + 1_100);
    expect(h.pending()).toEqual([{ key: "sessions:ST", state: "unsynced" }]);
    // The sweep must NOTIFY the inspector — without it, Retry and
    // Discard do not appear until some unrelated render.
    expect(h.changes.n).toBeGreaterThan(changesBefore);
    h.client.retryOpinions();
    expect(h.pending()).toEqual([{ key: "sessions:ST", state: "pending" }]);
    expect(h.updateFrames().length).toBe(framesBefore + 1);
    // The retry's echo acks it (the fresh send recorded a new staging
    // peer/counter watermark).
    h.echo();
    expect(h.pending()).toEqual([]);
  });

  test("discard ends tracking and un-renders the optimistic entry", () => {
    const h = harness();
    h.client.start();
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "SD", SESSION_TEXT, { create: true });
    h.client.discardOpinion("sessions:SD");
    expect(h.client.pendingOpinions()).toEqual([]);
    expect(h.client.renderView().getMap("sessions").get("SD")).toBeUndefined();
  });

  test("a rewrite keeps the create's order-insert owed until it lands", () => {
    const h = harness();
    h.client.start();
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "SR", SESSION_TEXT, { create: true });
    h.client.stageOpinion("sessions", "SR", '{"project":"P1","title":"renamed","tip":null}');
    const [write] = h.client.pendingOpinions();
    expect(write.orderInsert).toBe(true); // create insert not lost
    expect(write.text).toContain("renamed"); // latest text won (LWW entry)
    h.echo(); // the newest echo carries BOTH ops → one ack clears
    expect(h.pending()).toEqual([]);
    expect(h.client.renderView().getMovableList<string>("sessions_order").toArray()).toEqual([
      "SR",
    ]);
    expect(JSON.parse(String(h.client.doc.getMap("sessions").get("SR"))).title).toBe("renamed");
  });
});

describe("tip-move authored on response commit (D5)", () => {
  const P1: Block = {
    id: "P1",
    parent: null,
    kind: "prompt",
    payload: { text: "q" },
    created: 1,
  };
  const R1: Block = {
    id: "R1",
    parent: "P1",
    kind: "response",
    payload: { text: "a" },
    created: 2,
  };

  async function docWithSession(): Promise<Harness> {
    const h = harness({ P1, R1 });
    h.client.start();
    h.socket.openSocket();
    // A synced session with a null tip (as if created earlier and acked).
    const peer = new LoroDoc();
    peer.getMap("sessions").set("S9", '{"project":"","title":"chat","tip":null}');
    peer.getMovableList("sessions_order").push("S9");
    peer.commit();
    h.deliverPeer(peer.export({ mode: "update" }));
    // Only the PROMPT sits on the trunk: each test places the response
    // at the moment its scenario calls for (placement arrival is itself
    // a tip-move trigger now, so the fixture must not pre-place it).
    placeBlocks(h, "P1");
    return h;
  }

  test("the response block arriving on the sync plane rewrites the tip — staged", async () => {
    const h = await docWithSession();
    h.client.trackTipMove("P1", "S9");
    await h.client.fetchBlock("P1"); // a prompt alone moves nothing
    expect(h.client.pendingOpinions()).toEqual([]);
    // The response's COMMIT lands now: placement push on the WS plane,
    // body read joining the orphan-repair fetch (refreshOrder fetches
    // newly placed children whose bodies are unknown — the read that
    // completes a tracked turn).
    placeBlocks(h, "R1");
    await h.client.fetchBlock("R1");
    const staged = h.client.pendingOpinions();
    expect(staged.length).toBe(1);
    expect(staged[0].key).toBe("sessions:S9");
    expect(JSON.parse(staged[0].text)).toEqual({ project: "", title: "chat", tip: "R1" });
    // Synced doc untouched until the echo…
    expect(JSON.parse(String(h.client.doc.getMap("sessions").get("S9"))).tip).toBeNull();
    h.echo(); // …and lands via the relay echo like any opinion write
    expect(JSON.parse(String(h.client.doc.getMap("sessions").get("S9"))).tip).toBe("R1");
    expect(h.client.pendingOpinions()).toEqual([]);
  });

  test("a block cached BEFORE the registration still moves the tip", async () => {
    // Stalled-202-body order: the response block reaches the cache via
    // the sync plane before `trackTipMove` runs; registration must
    // self-evaluate — fetchBlockNow will never fire for a cached id.
    const h = await docWithSession();
    placeBlocks(h, "R1"); // committed and placed before this client registers
    await h.client.fetchBlock("R1");
    h.client.trackTipMove("P1", "S9");
    const staged = h.client.pendingOpinions();
    expect(staged.length).toBe(1);
    expect(staged[0].key).toBe("sessions:S9");
    expect(JSON.parse(staged[0].text)).toEqual({ project: "", title: "chat", tip: "R1" });
  });

  test("a failed turn kills its tip-move registration", async () => {
    // code-3 means the response for that prompt never commits (D5:
    // THE TURN'S response moves the tip) — the pairing is dead and
    // must never fire, even on a later block arriving under that id.
    const h = await docWithSession();
    h.client.trackTipMove("P1", "S9");
    h.socket.onmessage!({
      data: Uint8Array.from([TAG_ERR, ERR_TURN_FAILURE, ...t.encode("P1")]).buffer,
    });
    // R1 is PLACED and readable: only the failure handling — never a
    // missing placement — can be what keeps the tip from moving.
    placeBlocks(h, "R1");
    await h.client.fetchBlock("R1"); // response-shaped block under P1
    expect(h.client.pendingOpinions()).toEqual([]);
    expect(JSON.parse(String(h.client.doc.getMap("sessions").get("S9"))).tip).toBeNull();
  });

  test("a registration arriving after its own code-3 never lands", async () => {
    // Pre-provider failure broadcasts code-3 before the client has
    // consumed the 202 body — `trackTipMove` runs last and must see
    // the turn already dead.
    const h = await docWithSession();
    h.socket.onmessage!({
      data: Uint8Array.from([TAG_ERR, ERR_TURN_FAILURE, ...t.encode("P1")]).buffer,
    });
    h.client.trackTipMove("P1", "S9");
    placeBlocks(h, "R1"); // move-capable: the dead-turn guards are the only blocker
    await h.client.fetchBlock("R1");
    expect(h.client.pendingOpinions()).toEqual([]);
    expect(JSON.parse(String(h.client.doc.getMap("sessions").get("S9"))).tip).toBeNull();
  });

  test("an untracked prompt's response moves nothing", async () => {
    const h = await docWithSession();
    await h.client.fetchBlock("R1"); // R1 exists but no turn was tracked
    expect(h.client.pendingOpinions()).toEqual([]);
    expect(JSON.parse(String(h.client.doc.getMap("sessions").get("S9"))).tip).toBeNull();
  });

  test("a tip-move for a vanished session is skipped, not staged", async () => {
    const h = harness({ P1, R1 });
    h.client.start();
    h.socket.openSocket();
    h.client.trackTipMove("P1", "GONE");
    await h.client.fetchBlock("R1");
    expect(h.client.pendingOpinions()).toEqual([]);
  });
});

describe("review round-5 witnesses", () => {
  const responseBlock = (id: string, parent: string, created = 0): Block => ({
    id,
    parent,
    kind: "response",
    payload: { text: "x" },
    created,
  });

  test("A→B→A restage stays pending while B is un-acked (supersession ghost)", async () => {
    const h = harness();
    h.client.start();
    h.socket.openSocket();
    // A goes synced.
    h.client.stageOpinion("sessions", "S1", sessionText(null), { create: true });
    h.echo();
    expect(h.pending()).toEqual([]);
    // B leaves the client but is never acked…
    h.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_LATE));
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    // …then the value is written back to A. The doc already holds A, so
    // the syncedInDoc no-op settle WOULD drop the row — the ghost of the
    // un-acked B send must keep it pending until B's ack lands.
    h.client.stageOpinion("sessions", "S1", sessionText(null));
    // An unrelated inbound frame fires the settle pass; the ghost holds.
    const peer = new LoroDoc();
    peer.import(h.server.export({ mode: "snapshot" }));
    peer.getMovableList("sessions_order").push("S9");
    h.deliverPeer(peer.export({ mode: "update" }));
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    // The echo of the latest send carries B and A: it covers the ghost
    // and the write's own watermark; the final content survives.
    h.echo();
    expect(h.pending()).toEqual([]);
    expect(h.client.renderView().getMap("sessions").get("S1")).toBe(sessionText(null));
    h.server.import(h.updateFrames().at(-1)!);
    expect(h.server.getMap("sessions").get("S1")).toBe(sessionText(null));
  });

  test("A→B→A with B never sent settles immediately (nothing server-side)", () => {
    const h = harness();
    h.client.start();
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S1", sessionText(null), { create: true });
    h.echo();
    // Socket dies: B stages but never leaves the client (no watermark).
    h.socket.readyState = 3;
    h.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_LATE));
    h.client.stageOpinion("sessions", "S1", sessionText(null));
    // doc holds A, server never saw B — the no-op settle is sound here.
    expect(h.pending()).toEqual([]);
    expect(h.client.renderView().getMap("sessions").get("S1")).toBe(sessionText(null));
  });

  test("a late response block cannot move a session tip backward", () => {
    const h = harness();
    h.client.start();
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S0", sessionText(null), { create: true });
    h.echo();
    // Trunk placement reflects TRUE commit order (EARLY committed first)
    // regardless of the arrival scramble the reads perform below.
    placeBlocks(h, RESPONSE_EARLY, RESPONSE_LATE);
    // The LATER turn is authored and lands first: tip -> RESPONSE_LATE
    // (position 1).
    h.client.blocks.set(RESPONSE_LATE, responseBlock(RESPONSE_LATE, "P2", 200));
    h.client.trackTipMove("P2", "S0");
    expect(h.client.renderView().getMap("sessions").get("S0")).toBe(sessionText(RESPONSE_LATE));
    h.echo();
    // A slow read delivers the EARLIER turn's response: its position (0)
    // precedes the tip's (1), so the committed-order arbiter refuses —
    // ids and stamps are never consulted.
    h.client.blocks.set(RESPONSE_EARLY, responseBlock(RESPONSE_EARLY, "P1", 100));
    h.client.trackTipMove("P1", "S0");
    expect(h.client.renderView().getMap("sessions").get("S0")).toBe(sessionText(RESPONSE_LATE));
    expect(h.pending()).toEqual([]);
  });

  test("a post-restart clock rewind moves the tip by committed order, not id or created", () => {
    // The store mints a fresh ULID generator per open AND stamps
    // `created` from a wall clock (SystemTime): across a restart with a
    // backward clock the NEWER commit can carry BOTH the smaller id AND
    // the smaller stamp — every clock-derived arbiter sorts it the wrong
    // way. Position in the committed order is document content: it
    // cannot rewind, and it moves the tip.
    const SMALL_NEWER = "01AAAAAAAAAAAAAAAAAAAAAAAA"; // < RESPONSE_LATE
    const h = harness();
    h.client.start();
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S0", sessionText(null), { create: true });
    h.echo();
    placeBlocks(h, RESPONSE_LATE, SMALL_NEWER); // SMALL_NEWER committed LATER
    h.client.blocks.set(RESPONSE_LATE, responseBlock(RESPONSE_LATE, "P2", 100));
    h.client.trackTipMove("P2", "S0"); // tip -> RESPONSE_LATE (position 0)
    h.client.blocks.set(SMALL_NEWER, responseBlock(SMALL_NEWER, "P1", 50));
    h.client.trackTipMove("P1", "S0"); // smaller id AND stamp, later position -> moves
    expect(h.client.renderView().getMap("sessions").get("S0")).toBe(sessionText(SMALL_NEWER));
  });

  test("a re-read old response with a larger id cannot rewind the tip", () => {
    // Mirror case: the restart minted larger ids AND larger stamps; an
    // OLD block re-read after them out-sorts the current tip on BOTH
    // clock-derived orders. Its committed position (0) still precedes
    // the tip's (1): refused.
    const BIG_OLDER = "01ZZZZZZZZZZZZZZZZZZZZZZZZ"; // > RESPONSE_EARLY
    const h = harness();
    h.client.start();
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S0", sessionText(null), { create: true });
    h.echo();
    placeBlocks(h, BIG_OLDER, RESPONSE_EARLY); // BIG_OLDER committed FIRST
    h.client.blocks.set(RESPONSE_EARLY, responseBlock(RESPONSE_EARLY, "P1", 200));
    h.client.trackTipMove("P1", "S0"); // tip -> RESPONSE_EARLY (position 1)
    h.echo(); // the VALID move commits
    h.client.blocks.set(BIG_OLDER, responseBlock(BIG_OLDER, "P2", 300));
    h.client.trackTipMove("P2", "S0"); // larger id AND stamp, earlier position -> refused
    expect(h.client.renderView().getMap("sessions").get("S0")).toBe(sessionText(RESPONSE_EARLY));
    expect(h.pending()).toEqual([]);
  });

  test("a move whose response is not yet placed defers and lands when placement does", () => {
    // The HTTP body read can beat the WS placement push. The
    // registration must SURVIVE the undecided evaluation (the response
    // has no position yet) and fire when the update carrying the push
    // arrives — not be consumed by the first look.
    const h = harness();
    h.client.start();
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S0", sessionText(null), { create: true });
    h.echo();
    h.client.blocks.set(RESPONSE_LATE, responseBlock(RESPONSE_LATE, "P2", 7));
    h.client.trackTipMove("P2", "S0"); // body known, position unknown: defer
    expect(h.client.renderView().getMap("sessions").get("S0")).toBe(sessionText(null));
    expect(h.pending()).toEqual([]);
    placeBlocks(h, RESPONSE_LATE); // the placement push lands
    expect(h.client.renderView().getMap("sessions").get("S0")).toBe(sessionText(RESPONSE_LATE));
    expect(h.pending().length).toBe(1);
  });

  test("an unplaced tip takes the move with no block fetch at all", () => {
    // External/split tip (an imported or legacy id the server's trunk
    // never placed): nothing to move backward to, so any placed
    // response is legal. The old arbiter FETCHED the tip body here and
    // re-triggered authoring on every resolve (fetchBlock resolves
    // `void`, so the null-check was always true); the position arbiter
    // reads no block content — and the fake fetch, which 404s every
    // id, is never consulted.
    const EXTERNAL_TIP = "01EXTERNALTIPAAAAAAAAAAAAA"; // 26 chars
    const h = harness(); // no blocks served: any /blocks/:id read 404s
    h.client.start();
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S0", sessionText(EXTERNAL_TIP), { create: true });
    h.echo();
    placeBlocks(h, RESPONSE_EARLY);
    h.client.blocks.set(RESPONSE_EARLY, responseBlock(RESPONSE_EARLY, "P1", 0));
    h.client.trackTipMove("P1", "S0");
    expect(h.client.renderView().getMap("sessions").get("S0")).toBe(sessionText(RESPONSE_EARLY));
  });

  test("retryOpinions on an empty restage cannot ack with a zero watermark", () => {
    // Review round: A synced; B leaves un-acked; the value is rewritten
    // to A; an unrelated update re-forks staging, where restaging A is
    // a NO-OP — the fork carries zero ops. retryOpinions must NOT send
    // a frame or record a trivially-covered {newPeer, 0} watermark that
    // settlePending would read as an ack, clearing the row AND B's
    // supersession ghost while B's bytes are still in flight.
    const h = harness();
    h.client.start();
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S1", sessionText(null), { create: true });
    h.echo();
    h.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_LATE)); // B, un-acked
    h.client.stageOpinion("sessions", "S1", sessionText(null)); // A rewrite, sent
    const framesBefore = h.updateFrames().length;
    const peer = new LoroDoc();
    peer.import(h.server.export({ mode: "snapshot" }));
    peer.getMovableList("sessions_order").push("S9");
    h.deliverPeer(peer.export({ mode: "update" })); // re-forks staging
    h.client.retryOpinions(); // zero-op restage: must be silent
    expect(h.updateFrames().length).toBe(framesBefore); // no empty frame out
    // A second unrelated settle must still hold the row: the ghost of
    // the un-acked B send (and the rewrite watermark) keep it pending.
    const peer2 = new LoroDoc();
    peer2.import(h.server.export({ mode: "snapshot" }));
    peer2.getMovableList("sessions_order").push("S8");
    h.deliverPeer(peer2.export({ mode: "update" }));
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    // The real watermark's frame echoes: everything settles on coverage.
    h.echo();
    expect(h.pending()).toEqual([]);
    expect(h.client.renderView().getMap("sessions").get("S1")).toBe(sessionText(null));
  });

  test("a ghost whose bytes died with a dead socket cannot strand the row", () => {
    (globalThis as any).__VHV = true;
    (globalThis as any).__L = [];
    // Review round: send B over gen 1; rewrite to A (B becomes a
    // supersession ghost, A sent, un-acked); the server dies WITHOUT
    // having accepted either — those bytes can never echo, yet the old
    // gate demanded coverage the dead server can never deliver, so the
    // row stranded forever (Retry restages A as a no-op against the
    // converged doc: `through === 0`, silent). Peer C carries A through
    // the restarted server: the doc converges to exactly the staged
    // text. A mark from a DEAD generation is decided once the new
    // join's catch-up lands PLUS the quiet window elapses (round-10,
    // thread 67356: an unread buffered frame is absent from even a
    // drained snapshot yet can still land — the window bounds that
    // decision; a ghost that does land flips the doc while the row is
    // still gated, and the restage causally outranks it).
    const h = harness();
    h.client.start(); // gen 1
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S1", sessionText(null), { create: true });
    h.echo(); // the session exists, acked — not part of the loss
    h.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_LATE)); // B, lost
    h.client.stageOpinion("sessions", "S1", sessionText(null)); // A rewrite, lost
    h.socket.close(); // server dies holding NOTHING of either send
    vi.advanceTimersByTime(500); // reconnect fires: gen 2
    expect(h.factories.n).toBe(2);
    h.socket.openSocket();
    // onopen's resend went out over gen 2 un-acked (server died again);
    // the stale ghost from gen 1 rides on regardless.
    const c = new LoroDoc();
    c.getMap("sessions").set("S1", sessionText(null)); // C's identical A
    c.getMovableList("sessions_order").push("S1");
    c.commit();
    h.deliverPeer(c.export({ mode: "update" })); // catch-up: doc := A
    // Ghost gen1 < gen2 but inside the quiet window: NOT yet decided —
    // the bytes are absent from the snapshot yet a half-closed buffer
    // could still have delivered them (round-10, thread 67356).
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    // Past the window, silence decides the PRESUMPTION — the sweep
    // tick ends the gate, but a presumed-lost ghost never closes the
    // row silently (round-12, thread 4828309073): the row surfaces
    // unsynced — its own bytes were never server-acknowledged, even
    // though the content converged via a peer.
    vi.advanceTimersByTime(GHOST_GRACE_MS + 1_100);
    // Round-17 (thread 4835445978): the window retired the ghost on
    // the PRESUMPTION, not delivery — the row surfaces unsynced and
    // STAYS. A presumption is silence, not delivery: the owed span is
    // remembered for the key and no dead-bytes close deletes the row
    // while it stays uncovered — content "convergence" through a peer
    // never acks bytes the server only answered with silence (the
    // ghost's frame died with the socket; its content is in the doc
    // from PEER C, not from this send). The only exits are real
    // delivery of the owed span or a user Retry re-issuing causally
    // after any late bytes — the design-D4 posture, held across every
    // later sweep.
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "unsynced" }]);
    expect(h.client.renderView().getMap("sessions").get("S1")).toBe(sessionText(null));
    vi.advanceTimersByTime(OPINION_PENDING_TIMEOUT_MS + 1_100);
  });

  test("a correction auto-re-sends when catch-up leaves the doc behind it", () => {
    // Review round: B is committed and acked; the client's rewrite A
    // never reaches the (dead) server. After reconnect the doc still
    // holds B — restaging A on the fresh fork produces a REAL op, and
    // settlePending(refork) must push it immediately: the server sits
    // on the losing content until then otherwise (manual Retry only).
    const h = harness();
    h.client.start(); // gen 1
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_EARLY), { create: true });
    h.echo(); // B committed server-side
    h.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_LATE)); // A: never acked
    const framesBefore = h.updateFrames().length;
    h.socket.close();
    vi.advanceTimersByTime(500); // gen 2
    h.socket.openSocket();
    const framesOpen = h.updateFrames().length;
    expect(framesOpen).toBeGreaterThan(framesBefore); // onopen resend (un-acked)
    // The join delivers the server's state — still B (it never saw A).
    const server = new LoroDoc();
    server.getMap("sessions").set("S1", sessionText(RESPONSE_EARLY));
    server.getMovableList("sessions_order").push("S1");
    server.commit();
    h.deliverPeer(server.export({ mode: "update" }));
    // The row stays pending (doc lacks A) and the fresh fork carries a
    // real A op — pushed now, not waiting for Retry.
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    expect(h.updateFrames().length).toBeGreaterThan(framesOpen);
    h.echo(); // the server accepts the correction
    // PR #21 round 21 (thread 4845406592): the gen-1 rewrite ghost
    // carries THIS row's text and no placement obligation, so it is
    // content-inert by the round-19 doctrine — it must NOT delay the
    // close. Asserted immediately on the correction's echo, with no
    // timer advance: a regression that holds the row to grace expiry
    // fails here, not at a 30 s beat.
    expect(h.pending()).toEqual([]);
    expect(h.client.renderView().getMap("sessions").get("S1")).toBe(sessionText(RESPONSE_LATE));
  });

  test("a placement owed past the grace window re-stages without another update", () => {
    // PR #21 round 21 (thread 4845406562, Major): the create's ENTRY-only
    // resend lands (echoed) while its gen-1 placement push is still
    // inside the grace window — the settle re-fork therefore authors NO
    // push op (the applyStaged gate parks it). Past the deadline the
    // push is decided-dead and the doc still lacks the id: the sweep
    // tick itself must re-fork, re-author the push and ship it, with no
    // further inbound update and no manual Retry. Pre-fix this stranded
    // the create until some unrelated doc update re-forked staging.
    const h = harness();
    h.client.start(); // gen 1
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S1", sessionText(null), { create: true });
    h.socket.close(); // the create frame (entry+push) dies unread
    vi.advanceTimersByTime(500); // gen 2
    h.socket.openSocket();
    h.deliverPeer(h.server.export({ mode: "update" })); // empty catch-up: grace-stamps the gen-1 send and its push
    // The reopen restage ships ENTRY-ONLY (the push gate parks the
    // re-push inside the window) — and it is echoed BEFORE expiry.
    expect(h.updateFrames().length).toBeGreaterThan(1);
    h.echo();
    expect(h.client.renderView().getMap("sessions").get("S1")).toBe(sessionText(null));
    expect(
      h.client.renderView().getMovableList<string>("sessions_order").toArray().map(String),
    ).not.toContain("S1"); // placement still owed
    const framesAfterEcho = h.updateFrames().length;
    // PR #21 round 22 (thread 4851110314): pin the RELEASE POINT
    // between two bounds instead of a single unbounded advance.
    // The grace deadline is NOT this fixture's release point (the
    // measurement in the round-22 thread): the reopen's ENTRY-only
    // resend physically carried the fork's push op forward, so the
    // placement evidence spans the LIVE generation — and a
    // same-generation span can never take a grace stamp (no future
    // reconnect will age it out); its window is measured from the
    // push bytes' last SHIP (`stampedAt`) and closes with the pending
    // timeout. First bound: at grace expiry the gate must still be
    // parked (a premature release fails here). Second bound: by the
    // pending timeout the sweep itself must re-fork, re-author the
    // push and ship it, with no inbound update and no manual Retry
    // (a gate that never opens fails here).
    vi.advanceTimersByTime(GHOST_GRACE_MS + 1_100); // grace long past
    expect(h.updateFrames().length).toBe(framesAfterEcho); // no early release
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    vi.advanceTimersByTime(OPINION_PENDING_TIMEOUT_MS - GHOST_GRACE_MS);
    expect(h.updateFrames().length).toBeGreaterThan(framesAfterEcho);
    h.echo(); // the server accepts the placement
    expect(
      h.client.renderView().getMovableList<string>("sessions_order").toArray().map(String),
    ).toContain("S1");
    // The re-push discarded the earlier push span into the ghost
    // model (it can still echo a competing placement); the row
    // closes when that evidence decides — the window the lane uses
    // everywhere.
    vi.advanceTimersByTime(GHOST_GRACE_MS + 1_100);
    expect(h.pending()).toEqual([]);
  });

  test("catch-up over a dead rewrite resurfaces the intent — never a silent strand", () => {
    // Round-8 focused check (2771): the server ACCEPTED B without
    // echoing; the corrective A's bytes died with the socket; an
    // unrelated update (based on the A-only doc) re-forks staging, so
    // restaging A is a zero-op no-op and open is SILENT (a zero-counter
    // fork exports nothing — sending would stamp a trivially-covered
    // watermark and fake the ack). Then catch-up delivers B: dead bytes
    // decide the SEND, never the row's INTENT — a row closing here on
    // dead bytes while the doc holds B would strand the fleet on B with
    // no reissue. The row must survive the settle, the refork restages
    // A as a REAL op, and the auto-push reissues it without any manual
    // Retry.
    const h = harness();
    h.client.start(); // gen 1
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S1", sessionText(null), { create: true });
    h.echo(); // A synced — the doc holds A
    h.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_LATE)); // B
    const frames = h.updateFrames();
    const bFrame = frames[frames.length - 1];
    h.server.import(bFrame); // server ACCEPTED B... no echo follows
    h.client.stageOpinion("sessions", "S1", sessionText(null)); // correction A, sent
    // An unrelated update based on the A-only doc re-forks staging: the
    // restaged A is an equal-value no-op, the fresh fork carries zero
    // ops for the row (round-8's zero-op restage).
    const peer = new LoroDoc();
    peer.import(h.client.doc.export({ mode: "snapshot" })); // A-only base
    peer.getMovableList("sessions_order").push("S9");
    h.deliverPeer(peer.export({ mode: "update" }));
    const framesBeforeReconnect = h.updateFrames().length;
    h.socket.close(); // ...dies before the correction is accepted
    vi.advanceTimersByTime(500); // gen 2
    h.socket.openSocket();
    // Silence on open: the zero-counter fork exports NOTHING (a frame
    // here would carry no op for the row yet stamp an ackable watermark
    // — round-8's zero-watermark rule).
    const framesOpen = h.updateFrames().length;
    expect(framesOpen).toBe(framesBeforeReconnect);
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    // Catch-up delivers the server's accepted B. The row must NOT close
    // on its dead-generation watermark while the doc moved off A.
    h.socket.onmessage!({ data: Uint8Array.from([TAG_UPDATE, ...bFrame]).buffer });
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    // The fresh fork now restages A against B — a REAL op, pushed
    // automatically (no retryOpinions anywhere between open and here).
    expect(h.updateFrames().length).toBeGreaterThan(framesOpen);
    // The correction carries its OWN watermark on the NEW fork (the
    // migration stamp): its send record names the CURRENT staging fork's
    // peer. Without it an accepted correction never acks by coverage —
    // the old fork's attemptCounter vetoed the stamp (foreign counter
    // space) and the row sat pending until the next generation aged the
    // dead mark out (round-8 escalation).
    const recs = h.client
      .pendingOpinions()
      .find((o) => o.key === "sessions:S1")!.sent;
    expect(recs[recs.length - 1].peer).toBe(h.client.renderView().peerIdStr);
    // PR #21 round 19 (Major): coverage precedes every close — the
    // gen-2 re-push rode a live socket, replay it; the correction
    // died UNREAD with gen 1 (content-equal to the intent, so it
    // gates nothing), and the echo of the live re-push delivers the
    // close.
    h.deliverWire(framesOpen);
    const after = h.updateFrames();
    const correction = after[after.length - 1];
    h.socket.onmessage!({ data: Uint8Array.from([TAG_UPDATE, ...correction]).buffer });
    expect(h.pending()).toEqual([]);
    expect(h.client.renderView().getMap("sessions").get("S1")).toBe(sessionText(null));
  });

  test("an un-acked create push across a re-fork cannot fake the ack of a later value", () => {
    // Round-10 (thread 397): the sequence starts BEFORE the create is
    // acknowledged — its order push rides a frame the server never
    // echoed — and a re-fork replays the create under a fresh fork
    // (the replayed push counter belongs to a fork the rewrite never
    // entered). Then the correction frame is ACCEPTED by the server
    // without its echo; the socket dies; the user rewrites offline;
    // reconnect and catch-up must converge the fleet on the LATER
    // value — no counter inheritance anywhere may ack the row early.
    const h = harness();
    h.client.start(); // gen 1
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S1", sessionText(null), {
      create: true,
    });
    // (1) Un-acked create: its push sits on fork-1's counter space.
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    // (2) Re-fork + replay from an unrelated update: staging mints a
    // fresh fork; the replayed create op carries a counter on the NEW
    // fork, while the old push counter is foreign to it.
    const peer = new LoroDoc();
    peer.import(h.client.doc.export({ mode: "snapshot" })); // server-so-far base
    peer.getMovableList("sessions_order").push("S9");
    h.deliverPeer(peer.export({ mode: "update" })); // re-forks staging
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    // (3) The correction: rewrite under the replay, sent cumulative
    // (create + correction ride the same frame). The server ACCEPTS it
    // — no echo delivered.
    h.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_LATE)); // B
    const frames = h.updateFrames();
    const corrFrame = frames[frames.length - 1]!;
    h.server.import(corrFrame);
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    // (4) Socket dies; the user rewrites a LATER value offline.
    h.socket.close();
    vi.advanceTimersByTime(500); // gen 2
    h.client.stageOpinion("sessions", "S1", sessionText("C")); // C, offline
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    // (5) Reconnect: open resends whatever is provably new; then
    // catch-up delivers the server's state (B landed, C never did).
    h.socket.openSocket();
    h.deliverPeer(h.server.export({ mode: "update" }));
    // The doc moved to B — C is genuinely missing, so the row must
    // survive the settle (never a foreign-counter fake-ack) and
    // reissue automatically.
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(
      sessionText(RESPONSE_LATE),
    );
    // (6) PR #21 round 19 (Major): the withheld echoes still rode
    // live sockets — the relay imported every one of them. Replay the
    // wire so each owed ghost's span reaches the doc (coverage), then
    // drain: only covered ghosts may retire before a close.
    h.deliverWire(0);
    let guard = 0;
    while (h.pending().length > 0 && guard++ < 32) h.echo();
    expect(h.pending()).toEqual([]);
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(sessionText("C"));
    expect(h.server.getMap("sessions").get("S1")).toBe(sessionText("C"));
  });

  test("accepted un-echoed correction across a re-fork: matching rewrite holds, later write converges", () => {
    // Round-16 (thread 4834962695, their construction): the rewrite
    // MATCHES the syncing document. B is fully acked INTO the doc
    // first, the re-fork happens on the B-holding doc, and the
    // un-echoed accepted write is the CORRECTION — so at rewrite time
    // client.doc provably holds B (asserted below). The correction's
    // gate commit lands AFTER the next join snapshot exports (the
    // server/src/sync.rs::run_peer wait — round-11's learning), so the
    // reconnect's catch-up holds B only and MATCHES the row's content
    // exactly: the dead correction send's uncovered ghost is the only
    // thing between the row and a content-matching close, and the
    // rewrite's zero-op restage cannot produce delivery evidence. The
    // row must survive catch-up; the late correction then lands as a
    // live update, the refork restages B as a causal-after op, and the
    // fleet converges on B. Toggle probes (rule #589), both in THIS
    // test: (1) the ghost gate holds the row through the quiet window
    // — gate off deletes it at the first catch-up; (2) the round-16
    // RE-PUSH leg — once the window presumes the dead send lost, the
    // next reconnect's catch-up must reissue the row as a live op
    // instead of letting the settle delete it on the retired ghost
    // (leg below; without the re-push the row strands as post-window
    // unsynced). A final distinct write keeps the convergence
    // assertion non-vacuous for any early close anywhere in the
    // sequence (round-13's vacuity lesson).
    const h = harness();
    h.client.start(); // gen 1
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S1", sessionText(null), { create: true });
    h.echo(); // A synced — doc and server hold A
    h.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_LATE)); // B
    h.echo(); // B FULLY ACKED — doc and server hold B (the Line-831 start)
    // A re-fork from an unrelated update, based on the B-holding doc.
    const peer = new LoroDoc();
    peer.import(h.client.doc.export({ mode: "snapshot" })); // server-so-far base
    peer.getMovableList("sessions_order").push("S9");
    h.deliverPeer(peer.export({ mode: "update" })); // re-forks staging
    expect(h.pending()).toEqual([]);
    // The correction: staged on the re-forked lane and ACCEPTED by the
    // server with its echo withheld (the Line-889 echo replaced by a
    // direct server import) — the author's doc keeps B (apply-on-ack).
    h.client.stageOpinion("sessions", "S1", sessionText(CORRECTED));
    // Admitted, gate-committed AFTER the next join snapshot exports —
    // the server/src/sync.rs::run_peer wait (round-11's learning): the
    // correction is real server-side but MISSING from the catch-up the
    // reconnect receives. It lands later as a live update.
    const corrFrame = h.updateFrames().slice(-1)[0]!;
    h.socket.close();
    vi.advanceTimersByTime(500); // gen 2 (offline)
    // MATCHING-DOCUMENT condition, established by assertion: the
    // syncing doc provably holds B while the row owes the un-echoed
    // CORRECTION. The user's latest visible text is B again: an OFFLINE
    // rewrite whose content MATCHES the syncing document. What must
    // not happen is a silent close before the rewrite ships.
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(sessionText(RESPONSE_LATE));
    h.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_LATE));
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    h.socket.openSocket();
    // Silence on open: the B-holding fork restages the rewrite as a
    // zero-op no-op — nothing ships, no watermark is stamped.
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    // Catch-up: the snapshot holds B only — it MATCHES the row's
    // content exactly, so the dead correction send's uncovered ghost
    // is what keeps the row owed through the quiet window (the
    // demanded matching-document condition). Measured this session
    // (rule #589): forcing the ghost gate open does NOT delete the row
    // here — the close arm is itself off under a dead-generation
    // attempt (that close would strand content the send never carried,
    // sync.ts:688-691), so the row survives via the attempt-live path.
    // The silent-deletion the fix prevents is reproduced instead by
    // the reopen-hold and re-push toggles in the reconnect witness
    // below, which this row takes after the window presumes.
    h.deliverPeer(h.server.export({ mode: "update" }));
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    // The late commit lands as a LIVE update after the snapshot (the
    // run_peer gate race): the doc moves onto content the row does NOT
    // hold, the ghost is now covered, and the refork restages the
    // user's B as a causal-after op — new bytes on the live generation,
    // the normal ack path takes over.
    h.server.import(corrFrame);
    h.deliverPeer(corrFrame);
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(sessionText(CORRECTED));
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    // Drain owed echoes: the held rewrite reissues through the live
    // lane as a causal-after op over the late correction and the fleet
    // converges on the user's latest text (an early close anywhere
    // above would strand the server on CORRECTED instead).
    // PR #21 round 19 (Major): replay the live wire first — the ghosts
    // ride retired forks the later frames' coverage cannot carry.
    h.deliverWire(0);
    let guard = 0;
    while (h.pending().length > 0 && guard++ < 32) h.echo();
    expect(h.pending()).toEqual([]);
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(sessionText(RESPONSE_LATE));
    const verify = new LoroDoc();
    verify.import(h.server.export({ mode: "snapshot" }));
    expect(verify.getMap("sessions").get("S1")).toBe(sessionText(RESPONSE_LATE));
    // Final distinct write: content the server never held, so the
    // convergence assertion cannot pass under an early close anywhere
    // in the sequence above.
    h.client.stageOpinion("sessions", "S1", sessionText("final-distinct"));
    h.deliverWire(0); // round-19: coverage precedes every close
    guard = 0;
    while (h.pending().length > 0 && guard++ < 32) h.echo();
    expect(h.pending()).toEqual([]);
    const verify2 = new LoroDoc();
    verify2.import(h.server.export({ mode: "snapshot" }));
    expect(verify2.getMap("sessions").get("S1")).toBe(sessionText("final-distinct"));
  });

  test("a snapshot exported before a late admission holds the matching rewrite until the late commit lands", () => {
    // Round-11 (thread 4827767356) client half of the unread-frame
    // interleave: B sits unread in the old socket's kernel buffer while
    // the reconnecting snapshot exports the pre-B state, so the
    // content-matching rewrite must NOT settle — the quiet-window ghost
    // holds it. The old reader then admits B and it arrives as a LIVE
    // update: the held row restages against B and the fleet converges
    // on the user's A. Graceful-close TCP semantics guarantee the old
    // reader eventually reads every buffered frame (FIN follows the
    // bytes), so this leg — not the timeout — is the normal arrival
    // path for the interleave's bytes.
    const h = harness();
    h.client.start(); // gen 1
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S1", sessionText(null), { create: true });
    h.echo(); // A synced — server and doc hold A
    h.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_LATE)); // B sent, never read
    const bFrame = h.updateFrames().slice(-1)[0]!;
    // The doc-matching rewrite rides the SAME generation: its send dies
    // unread too, so the snapshot-time close check evaluates a DEAD
    // attempt whose content matches — the exact case the quiet-window
    // ghost gate exists to hold (non-vacuity: without the gate the row
    // closes here and nothing reissues when B lands below).
    h.client.stageOpinion("sessions", "S1", sessionText(null));
    h.socket.close(); // dies with B and the rewrite unread server-side
    vi.advanceTimersByTime(500); // gen 2 (offline)
    h.socket.openSocket();
    const gen2OpenFrames = h.updateFrames().length;
    // Snapshot exported BEFORE the old reader admitted B: state = A.
    h.deliverPeer(h.server.export({ mode: "snapshot" }));
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(sessionText(null));
    // Content matches — and the row must still be held: the dead-gen
    // send's quiet window is the retention (thread 69246's rule applied
    // to the snapshot case).
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    // The late admission lands: B arrives as a live update.
    h.server.import(bFrame);
    h.deliverPeer(bFrame);
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(sessionText(RESPONSE_LATE));
    // The held row survives to reissue the correction against B.
    // PR #21 round 19 (Major): the gen-1 rewrite died UNREAD (never
    // wire-delivered — its ghost resolves by the grace window, not
    // coverage); everything shipped since the reopen rode a live
    // socket, so replay that wire before draining.
    h.deliverWire(gen2OpenFrames);
    // The unread gen-1 rewrite retires through its grace window; the
    // sweeps that follow re-read the evidence and, with the content
    // delivered, close the row.
    vi.advanceTimersByTime(GHOST_GRACE_MS + 2_200);
    let guard = 0;
    while (h.pending().length > 0 && guard++ < 32) h.echo();
    expect(h.pending()).toEqual([]);
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(sessionText(null));
    expect(h.server.getMap("sessions").get("S1")).toBe(sessionText(null));
  });

  test("quiet-window expiry surfaces the matching rewrite as unsynced, never a silent loss", () => {
    // Round-12 (thread 4828309073): the residual the retention witness
    // leaves — B landing AFTER the quiet window. Grace expiry must not
    // silently discard the row (that would let B overwrite the user's
    // intent unannounced); the row surfaces in the design-D4 unsynced
    // state. B then lands, the row stays visibly unsynced, and Retry
    // re-issues it causally after B — the fleet converges with user
    // agency, never a silent overwrite.
    const h = harness();
    h.client.start(); // gen 1
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S1", sessionText(null), { create: true });
    h.echo(); // A synced
    h.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_LATE)); // B sent, unread
    const bFrame = h.updateFrames().slice(-1)[0]!;
    h.client.stageOpinion("sessions", "S1", sessionText(null)); // doc-matching rewrite, same gen
    h.socket.close();
    vi.advanceTimersByTime(500); // gen 2 (offline)
    h.socket.openSocket();
    h.deliverPeer(h.server.export({ mode: "snapshot" })); // pre-B state = A
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    // The quiet window elapses and the sweep tick observes it: the row
    // is retained in the unsynced state — visible, not discarded, and
    // the grace tick NOTIFIES the inspector (round-13: the conversion
    // changes no row count, so without the state-dirty notice the
    // marker would never render).
    const changesBefore = h.changes.n;
    vi.advanceTimersByTime(GHOST_GRACE_MS + 1_100);
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "unsynced" }]);
    expect(h.changes.n).toBeGreaterThan(changesBefore);
    // Round-13 (thread 4828309073): the conversion must survive EVERY
    // later sweep — the ghost is deleted at conversion, so the next
    // settle reads `presumedLost: false` and the pre-fix close deleted
    // the row on dead bytes. One more full sweep tick, still retained.
    vi.advanceTimersByTime(1_100);
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "unsynced" }]);
    // Round-17 (thread 4835438329): an UNRELATED live update runs the
    // re-push on EVERY TAG_UPDATE, not only catch-up. The flip must
    // not hand the row over as hold-less pending: the doc still holds
    // A, so the restage ships nothing, and a later settle over the
    // retired ghost would delete the row — B then lands over a
    // rowless lane (toggle probe, rule #589: without the flip-kept
    // hold the row was gone: `expected [] to have 1 element`). The
    // flip keeps the hold: the row stays visibly unsynced and the
    // silent flip ships nothing.
    const peerUnrelated = new LoroDoc();
    peerUnrelated.import(h.client.doc.export({ mode: "snapshot" }));
    peerUnrelated.getMovableList("sessions_order").push("S8");
    const framesUnrelated = h.updateFrames().length;
    h.deliverPeer(peerUnrelated.export({ mode: "update" }));
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "unsynced" }]);
    expect(h.updateFrames().length).toBe(framesUnrelated); // silent
    // Another full sweep tick over the retired ghost: still protected.
    vi.advanceTimersByTime(1_100);
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "unsynced" }]);
    // Round-17 (thread 4835445978): offline ghost retirement — the
    // grace is stamped at CATCH-UP import, so a window can expire
    // while the socket is still dead; the sweep retires it and the
    // row stays visible unsynced across the offline ticks. (The bot's
    // trace assumed openSocket-before-expiry, which lets the reopen
    // refresh the deadline and postpone retirement past the window
    // the trace then reads as retired.) The demanded re-fork trigger
    // then runs: the RECONNECT's catch-up — the thread-1373 rule
    // "after catch-up a row the doc lacks re-pushes immediately"
    // measured — restages S1 (the doc moved onto the fleet order the
    // row never acked) and ships it causally after the catch-up: the
    // row returns to `pending` with REAL bytes on the wire. A
    // rowless lane here strands the late B with no correction
    // (toggle, rule #589: pre-fix `expected [] to have 1 element`).
    h.socket.close();
    vi.advanceTimersByTime(GHOST_GRACE_MS + OPINION_PENDING_TIMEOUT_MS + 2_100);
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "unsynced" }]);
    h.socket.openSocket();
    const framesReconnect = h.updateFrames().length;
    h.deliverPeer(h.server.export({ mode: "snapshot" })); // fleet order
    // Round-17 (thread 4835445978, convergence): the re-push ships
    // REAL bytes only. Here the catch-up matches the row's intent on
    // BOTH channels (the server holds A and the placement — the
    // rewrite restages to a zero-op no-op, and a frame carrying no
    // ops would be an empty claim, inertly dropped server-side per
    // the resend rule). The reopen's CLAIM flip at `onopen` rides
    // pending until the catch-up's settle re-reads the evidence — no
    // delivery, owed presumption — and re-converts the row to the
    // VISIBLE unsynced state: the marker is honest, nothing shipped.
    // The row owes nothing until content gives it something to say:
    // the late B below moves the doc and the refork ships the real
    // correction (measured: no frame at catch-up, a real frame at B).
    expect(h.updateFrames().length).toBe(framesReconnect); // no-op: silence
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "unsynced" }]);
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "unsynced" }]);
    // B lands late (the demanded sequence): the doc moves onto
    // content the row does not hold; the refork tail restages the
    // user's A as a causal-after op and it converges.
    // B lands late: the doc moves onto content the row does NOT hold.
    // Round 16 (thread 4821790397): the re-push is AUTOMATIC — the
    // refork tail restages the user's A as a causal-after op over B
    // and pushes it on the live generation (like any row whose content
    // the doc lacks), so the row re-enters `pending` with fresh bytes
    // in flight rather than waiting unsynced for a manual Retry.
    // Nothing is silently overwritten either way: the row is visible
    // the whole time and its bytes are on the wire.
    h.server.import(bFrame);
    const framesBefore = h.updateFrames().length;
    h.deliverPeer(bFrame);
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(sessionText(RESPONSE_LATE));
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    expect(h.updateFrames().length).toBeGreaterThan(framesBefore); // the re-push
    // Drain converges the fleet on A — no Retry needed. PR #21 round
    // 19 (Major): replay the live wire first so the re-fork ghosts'
    // spans reach the doc — coverage precedes every close.
    h.deliverWire(framesBefore);
    let guard = 0;
    while (h.pending().length > 0 && guard++ < 32) h.echo();
    expect(h.pending()).toEqual([]);
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(sessionText(null));
    expect(h.server.getMap("sessions").get("S1")).toBe(sessionText(null));
  });

  test("a late old-fork create after grace + re-fork converges to ONE position", () => {
    // PR #21 round 20 (thread 4845314152) demanded: deliver the old
    // create AFTER the grace period and AFTER a re-fork, then check the
    // server has one position. MEASURED, the invariant holds on both
    // of the lane's layers, and the test pins each:
    //  1. A surviving create row never leaves an orphan behind: the
    //     catch-up re-fork RESTAGES the owed create on the live fork
    //     and the drain ships it, so the late arrival of the original
    //     frame is content-subsumed; and even standing alone, a
    //     same-value insert at the same anchor FOLDS to one MovableList
    //     element (Loro convergence, not luck) — no second position.
    //  2. The only way a duplicate can actually materialize is a
    //     distinct list element with the same id (e.g. a causally-
    //     later insert). The lane repairs that shape wherever it
    //     appears: the settle whose import shows a duplicate restages
    //     on a fresh fork, stages keep-first removes computed from the
    //     SHARED fold (all replicas target the same element; Loro
    //     merges the removes), and ships them. Non-vacuity: without
    //     the repair leg the doc and server keep two positions and the
    //     final asserts fail.
    const h = harness();
    h.client.start(); // gen 1
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S2", sessionText(null), { create: true });
    const staleCreate = h.updateFrames().slice(-1)[0]!; // entry+push, UNREAD
    h.socket.close(); // dies with the create unread server-side
    vi.advanceTimersByTime(500); // gen 2
    h.socket.openSocket();
    h.deliverPeer(h.server.export({ mode: "snapshot" })); // S2 absent
    // Drain until the row closes. The re-fork re-issues the owed
    // create on the live generation (frame 1+); the ghost of the dead
    // send ages through its window (an order ghost always gates while
    // live), and the presumption retires on DELIVERY of the live
    // span. Sweep re-sends accumulate frames a last-frame-only echo
    // would strand, so the drain replays the whole wire — skipping
    // frame 0, the stale create, which stays unread until the beat.
    let guard = 0;
    while (h.pending().length > 0 && guard++ < 32) {
      h.deliverWire(1);
      vi.advanceTimersByTime(1_100);
    }
    expect(h.pending()).toEqual([]);
    const order = (doc: typeof h.client.doc) =>
      doc.getMovableList<string>("sessions_order").toArray().map(String);
    expect(order(h.server)).toEqual(["S2"]); // ONE position server-side
    // The demanded beat: the stale create lands NOW — past the grace
    // window, past the re-fork, past the row's close. Measured: the
    // same-value same-anchor insert folds to the existing element on
    // every replica; NO repair frame ships (nothing to repair) and
    // every list still holds exactly one position for the id.
    const framesAtFold = h.updateFrames().length;
    h.server.import(staleCreate);
    h.deliverPeer(staleCreate);
    expect(h.updateFrames().length).toBe(framesAtFold); // nothing to repair
    expect(order(h.client.doc)).toEqual(["S2"]); // fold, measured
    expect(order(h.server)).toEqual(["S2"]); // same fold, byte-converged
    expect(h.pending()).toEqual([]); // the fold writes nothing the lane owes
    // The repair leg: a duplicate as a DISTINCT element — a causally-
    // later insert of the same id (what two replicas' uncoordinated
    // repairs or a foreign writer can produce). The settle this import
    // triggers computes the keep-first remove and ships it (no pending
    // rows ⇒ its own lane frame); the drain converges every replica on
    // one position per id.
    // A quiet lane runs no sweep at all (the timer stops with the
    // last row), so the periodic pass under test needs a live row:
    // K9 stays un-echoed, keeping the sweep armed without shipping
    // anything new on the next tick.
    h.client.stageOpinion("sessions", "K9", sessionText(null), { create: true });
    const foreign = h.client.doc.fork();
    foreign.getMovableList<string>("sessions_order").insert(0, "S2");
    foreign.commit();
    const dupFrame = foreign.export({
      mode: "update",
      from: h.client.doc.frontiersToVV(h.client.doc.frontiers()),
    });
    h.server.import(dupFrame);
    // Import WITHOUT the frame settle: this isolates the lane's own
    // periodic pass — the guarantee is that a duplicate never
    // outlives a sweep tick (`settlePending(false, …)`), the only
    // settle that does NOT re-fork by construction. Every TAG_UPDATE
    // re-fork repairs as a side effect; the `orderDuplicatesPresent`
    // hook is what makes the sweep arm repair (pre-fix the duplicate
    // sat until some unrelated re-fork — the framesBefore assert fails
    // there, measured).
    h.client.doc.import(dupFrame);
    expect(order(h.client.doc)).toEqual(["S2", "S2"]); // the duplicate, measured
    const framesBefore = h.updateFrames().length;
    vi.advanceTimersByTime(1_100); // sweep tick → plain settle → repair
    expect(h.updateFrames().length).toBeGreaterThan(framesBefore); // repair frame
    guard = 0;
    while (
      (order(h.client.doc).length > 2 || h.pending().length > 0) &&
      guard++ < 32
    ) {
      h.deliverWire(1);
      vi.advanceTimersByTime(1_100);
    }
    expect(guard).toBeLessThan(32);
    expect(order(h.client.doc)).toEqual(["S2", "K9"]);
    expect(order(h.server)).toEqual(["S2", "K9"]);
    expect(h.pending()).toEqual([]);
  });

  test("the duplicate-id repair keeps the FIRST position ([A,B,A] → [A,B])", () => {
    // PR #21 round 22 (thread 4851110297): the repair's reverse scan
    // kept the LAST occurrence — with another id BETWEEN the
    // duplicates the doc displayed [A, B] before repair, yet the old
    // repair persisted [B, A]. A forward pass records the duplicate
    // indices, deleted back-to-front; this pins that the displayed
    // order is what survives.
    const h = harness();
    h.client.start();
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S2", sessionText(null), { create: true });
    h.echo(); // order [S2]
    h.client.stageOpinion("sessions", "K9", sessionText(null), { create: true });
    h.echo(); // order [S2, K9]
    // A causally-later foreign insert of S2 AFTER K9: [S2, K9, S2].
    const foreign = h.client.doc.fork();
    foreign.getMovableList<string>("sessions_order").push("S2");
    foreign.commit();
    const dupFrame = foreign.export({
      mode: "update",
      from: h.client.doc.frontiersToVV(h.client.doc.frontiers()),
    });
    h.server.import(dupFrame);
    const order = (doc: typeof h.client.doc) =>
      doc.getMovableList<string>("sessions_order").toArray().map(String);
    const framesBefore = h.updateFrames().length;
    h.deliverPeer(dupFrame); // the importing settle repairs (refork arm)
    expect(order(h.client.doc)).toEqual(["S2", "K9", "S2"]); // duplicate, measured
    expect(h.updateFrames().length).toBeGreaterThan(framesBefore); // keep-first removes shipped
    let guard = 0;
    while (order(h.client.doc).length > 2 && guard++ < 32) h.echo();
    expect(order(h.client.doc)).toEqual(["S2", "K9"]); // FIRST kept
    expect(order(h.server)).toEqual(["S2", "K9"]); // same order server-side
    expect(h.pending()).toEqual([]); // rows were closed; repair owes nothing
  });

  test("a rewrite acknowledged on the CURRENT generation still owes the presumed span", () => {
    // PR #21 round 22 (thread 4851142181): round 21's fix was
    // verified only for a rewrite acknowledged on gen 1 — the
    // demanded variant acks the rewrite on gen 2. The old
    // `presumptionOwed` row-open arm retired the retained span on the
    // row's own live-send coverage, but the rewrite rode a fork that
    // never saw the presumed bytes: CONCURRENT, fold-undecided, still
    // outrankable. Pre-fix the span cleared at the ack's settle, a
    // later sweep deleted the row, and delivering the old send then
    // flipped the doc with no pending state anywhere. The predicate
    // now judges the span's OWN delivery (`spanDelivered`).
    const h = harness();
    h.client.start(); // gen 1
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_EARLY), {
      create: true,
    });
    h.echo();
    h.client.stageOpinion("sessions", "K1", sessionText(null), { create: true });
    h.client.stageOpinion("sessions", "K2", sessionText(null), { create: true });
    h.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_LATE)); // B @ F1 c5
    const bFrame = h.updateFrames().slice(-1)[0]!; // UNREAD; server never sees it
    h.client.discardOpinion("sessions:K1");
    h.client.discardOpinion("sessions:K2");
    h.socket.close(); // dies before any rewrite ships
    vi.advanceTimersByTime(500);
    h.socket.openSocket(); // gen 2
    h.deliverPeer(h.server.export({ mode: "snapshot" })); // EARLY only, no B
    // The rewrite is authored and ACKNOWLEDGED on gen 2 — the
    // unverified variant. F2 authors under B's counter (the pads keep
    // the rank deterministic), so B still outranks it if it lands.
    h.client.stageOpinion("sessions", "S1", sessionText(null)); // A @ F2
    h.echo(); // acknowledged on the LIVE generation
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(sessionText(null));
    // Past the ghost's grace window and a second sweep: pre-fix the
    // live-send coverage retired the presumption at the ack and the
    // row died on a later sweep. The owed span must hold it unsynced.
    vi.advanceTimersByTime(GHOST_GRACE_MS + 1_100);
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "unsynced" }]);
    vi.advanceTimersByTime(1_100);
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "unsynced" }]);
    // B lands: its span's own coverage resolves the presumption, the
    // fold moves the doc off the acked intent, and the correction
    // re-arms causally after B.
    h.server.import(bFrame);
    const framesBefore = h.updateFrames().length;
    h.deliverPeer(bFrame);
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(
      sessionText(RESPONSE_LATE),
    );
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    expect(h.updateFrames().length).toBeGreaterThan(framesBefore); // the correction
    h.deliverWire(framesBefore);
    let guard = 0;
    while (h.pending().length > 0 && guard++ < 32) {
      h.echo();
    }
    expect(h.pending()).toEqual([]);
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(sessionText(null));
    expect(h.server.getMap("sessions").get("S1")).toBe(sessionText(null));
  });

  test("an owed presumption survives grace and two sweeps, then auto-corrects the late overwrite", () => {
    // PR #21 round 20 (thread 4845317521) demanded: hold B past the
    // grace window and two sweeps, deliver it, and check A is
    // corrected. Their trace, verified: A is acknowledged while the
    // old-fork send B stays uncovered; the covering close destroyed the
    // key's presumption (coverage of A's frame says nothing about B's
    // FOREIGN-fork bytes), the next sweep deleted the row, and B then
    // overwrote the delivered A with no pending state anywhere. The
    // fix: the presumption outlives the ghost record (span cleared
    // only on delivery of the OWED bytes), the row holds `unsynced`
    // across every sweep, and B's arrival — the span's coverage —
    // re-arms the lane to ship the correction causally after B.
    const h = harness();
    h.client.start(); // gen 1
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_EARLY), {
      create: true,
    });
    h.echo(); // S1 = EARLY, acked; staging re-forks (F1)
    // Pad F1 so B's Lamport outranks the eventual rewrite (the rank
    // must be DETERMINISTIC: an equal-lamport tiebreak on random peers
    // would make the fold outcome a coin flip).
    h.client.stageOpinion("sessions", "K1", sessionText(null), { create: true });
    h.client.stageOpinion("sessions", "K2", sessionText(null), { create: true });
    h.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_LATE)); // B @ F1 c5
    const bFrame = h.updateFrames().slice(-1)[0]!; // superset, UNREAD
    // Discard the pad rows: their OPS stay on F1 (B keeps its high
    // counter) but no pad rows re-push after the reconnect, so the
    // rewrite authors its op at F2 c2 — under B's c5 (B wins the fold
    // for certain).
    h.client.discardOpinion("sessions:K1");
    h.client.discardOpinion("sessions:K2");
    // The final intent A ships and is ACKNOWLEDGED on the still-open
    // gen-1 socket while B remains uncovered (its ghost was minted by
    // the discard re-fork with a fresh window).
    h.client.stageOpinion("sessions", "S1", sessionText(null)); // A
    h.echo(); // A delivered: coverage of A's span
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(sessionText(null));
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    // Reconnect (gen 2): B's ghost ages on its window; A's coverage
    // does NOT retire it (foreign fork).
    h.socket.close();
    vi.advanceTimersByTime(500);
    h.socket.openSocket();
    h.deliverPeer(h.server.export({ mode: "snapshot" })); // holds A
    // Sweep 1: B retires on the window; the close converts to
    // UNSYNCED (the owed presumption holds the row — never a silent
    // delete over unproven bytes).
    vi.advanceTimersByTime(GHOST_GRACE_MS + 1_100);
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "unsynced" }]);
    // Sweep 2: their step 3 — the pre-fix sweep deleted the row here
    // (retained presumption, this assert is the non-vacuity).
    vi.advanceTimersByTime(1_100);
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "unsynced" }]);
    // B lands. Its Lamport (F1 c5) outranks A (F2 c2): the doc moves
    // OFF the delivered intent — exactly the overwrite their trace
    // ends on. The settle sees the span COVERED (the owed bytes
    // delivered) and the doc lacking the intent: the row re-arms and
    // the refork restage ships A causally AFTER B — the correction
    // they demanded, automatic.
    h.server.import(bFrame);
    const framesBefore = h.updateFrames().length;
    h.deliverPeer(bFrame);
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(sessionText(RESPONSE_LATE));
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    expect(h.updateFrames().length).toBeGreaterThan(framesBefore); // the correction
    h.deliverWire(framesBefore);
    let guard = 0;
    while (h.pending().length > 0 && guard++ < 32) h.echo();
    expect(h.pending()).toEqual([]);
    // A is corrected on every replica — no silent overwrite survived.
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(sessionText(null));
    expect(h.server.getMap("sessions").get("S1")).toBe(sessionText(null));
  });

  test("the pending->unsynced clock restarts at a correction's physical ship", () => {
    // PR #21 round 22 (thread 4851110308): the correction rides a frame
    // minutes after the user's stage; with the original stage stamp as
    // the timeout anchor, the fresh correction frame flips back to
    // Retry/unsynced long before its own window has run — racing an
    // echo that has not had a full window to arrive. The clock now
    // restarts at the physical ship of the row's bytes. The scaffold
    // below holds the stage clock at ~12.6 s (> the 10 s window) when
    // the correction ships: pre-fix the row flips UNSYNCED inside a
    // second of the correction; post-fix it stays PENDING for a full
    // fresh window and only then flips on the dead-server timeout.
    const h = harness();
    h.client.start(); // gen 1 @ t=0
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_EARLY), {
      create: true,
    });
    h.echo(); // EARLY acked; staging re-forks (F1)
    h.client.stageOpinion("sessions", "K1", sessionText(null), { create: true });
    h.client.stageOpinion("sessions", "K2", sessionText(null), { create: true });
    h.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_LATE)); // B @ F1 c5
    const bFrame = h.updateFrames().slice(-1)[0]!; // UNREAD ghost
    h.client.discardOpinion("sessions:K1");
    h.client.discardOpinion("sessions:K2");
    h.client.stageOpinion("sessions", "S1", sessionText(null)); // A
    h.echo(); // A acked on gen 1
    h.socket.close();
    vi.advanceTimersByTime(500);
    h.socket.openSocket(); // gen 2
    h.deliverPeer(h.server.export({ mode: "snapshot" })); // holds A, no B
    vi.advanceTimersByTime(GHOST_GRACE_MS + 1_100); // t = 6.6 s
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "unsynced" }]);
    // Let the STAGE clock run far past the pending window: the row is
    // unsynced (the owed presumption holds it), so nothing flips.
    vi.advanceTimersByTime(5_000); // t = 11.6 s
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "unsynced" }]);
    // B lands: the doc moves off the intent, the row re-arms, and the
    // correction SHIPS now — ~11.6 s after the original stage.
    h.server.import(bFrame);
    h.deliverPeer(bFrame);
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    // Do NOT echo the correction: it is owed a full fresh window from
    // its own ship, not the residue of a clock started minutes ago.
    vi.advanceTimersByTime(9_900); // t = 21.5 s: pre-fix flipped long ago
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    // Past the fresh window with no echo: the flip still fires (the
    // restart is a reset, not an amnesty).
    vi.advanceTimersByTime(1_100);
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "unsynced" }]);
  });

  test("a covered old-fork winner landing under the ack re-arms instead of a silent close", () => {
    // PR #21 round 22 (Major, thread 4851110303): the coverage close
    // assumed the acknowledged send OUTRANKS every decided ghost — it
    // does not. A ghost can be COVERED by the very import that also
    // moves the doc ONTO its value (it wins the fold against the
    // lower-ranked acked send), with its text differing from the
    // row's intent. A covered ghost gates nothing (round-21 doctrine),
    // so pre-fix this settle deleted the row with the doc on the
    // ghost's bytes and the intent was never reissued. The close is
    // now additionally gated on the doc HOLDING THE INTENT, and the
    // mismatched row re-arms as an automatic correction.
    const h = harness();
    h.client.start(); // gen 1
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_EARLY), {
      create: true,
    });
    h.echo();
    h.client.stageOpinion("sessions", "K1", sessionText(null), { create: true });
    h.client.stageOpinion("sessions", "K2", sessionText(null), { create: true });
    h.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_LATE)); // B @ F1 c5
    const bFrame = h.updateFrames().slice(-1)[0]!; // superset, UNREAD
    h.client.discardOpinion("sessions:K1");
    h.client.discardOpinion("sessions:K2");
    // A ships and is ACKNOWLEDGED after the discard re-fork (F2, its
    // counter UNDER B's c5 — the rank stays deterministic).
    h.client.stageOpinion("sessions", "S1", sessionText(null)); // A @ F2
    h.echo();
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(sessionText(null));
    h.socket.close();
    vi.advanceTimersByTime(500);
    h.socket.openSocket(); // gen 2
    h.deliverPeer(h.server.export({ mode: "snapshot" })); // holds A; never saw B
    // B lands IMMEDIATELY — no grace expiry, no presumption anywhere:
    // one import both covers B's ghost and moves the doc OFF the
    // intent (c5 beats F2's counter). Pre-fix, this settle's coverage
    // close deleted the row with the doc on B.
    h.server.import(bFrame);
    const framesBefore = h.updateFrames().length;
    h.deliverPeer(bFrame);
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(
      sessionText(RESPONSE_LATE),
    );
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    expect(h.updateFrames().length).toBeGreaterThan(framesBefore); // the correction
    h.deliverWire(framesBefore);
    let guard = 0;
    while (h.pending().length > 0 && guard++ < 32) h.echo();
    expect(h.pending()).toEqual([]);
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(sessionText(null));
    expect(h.server.getMap("sessions").get("S1")).toBe(sessionText(null));
  });

  test("an offline rewrite with NO send attempt survives grace sweeps and converges", () => {
    // Round-18 (thread 4842535897): the demanded ROWLESS case. The
    // rewrite is authored OFFLINE after the dead send, and staging it
    // onto a doc that already holds that exact value records NO op
    // (equal-value sets are skipped, Loro facade), so the row can
    // NEVER earn an `activeAttempt`. The sibling witness above stages
    // its rewrite while the socket is OPEN — its row always has an
    // attempt for the close path to decide. Here the close path can
    // only judge the RETAINED presumption: no attempt, no delivery.
    const h = harness();
    h.client.start(); // gen 1
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S1", sessionText(null), { create: true });
    h.echo(); // A synced
    h.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_LATE)); // B sent, unread
    const bFrame = h.updateFrames().slice(-1)[0]!;
    h.socket.close();
    // The rewrite is authored OFFLINE, matching the pre-B state the
    // server still holds. The re-fork trigger is the bot's own: a
    // live update settles with `refork`, staging restarts from the
    // doc (which holds A), and the equal-value rewrite restages as a
    // NO-OP — the row can never earn an `activeAttempt`.
    h.client.stageOpinion("sessions", "S1", sessionText(null));
    vi.advanceTimersByTime(500); // gen 2 (offline)
    const peerUnrelated = new LoroDoc();
    peerUnrelated.import(h.client.doc.export({ mode: "snapshot" }));
    peerUnrelated.getMovableList("sessions_order").push("S9");
    h.deliverPeer(peerUnrelated.export({ mode: "update" })); // refork
    h.socket.openSocket();
    const framesCatchup = h.updateFrames().length;
    h.deliverPeer(h.server.export({ mode: "snapshot" })); // pre-B state = A
    // Rowless: the row carries no activeAttempt. Its state is the
    // honest one for an un-sent offline intent — `pending` with
    // nothing in flight (the timeout sweep will surface it as
    // unsynced), and the matching catch-up ships nothing: a zero-op
    // restage is silence, so there is no bogus in-flight claim.
    const dump = JSON.parse(JSON.stringify(h.client.debugDump())) as {
      pending: Array<{ k: string; state: string; at?: unknown }>;
    };
    const row = dump.pending.find((r) => r.k === "sessions:S1")!;
    expect(row.at).toBeUndefined(); // the reported shape: NO attempt
    expect(h.updateFrames().length).toBe(framesCatchup); // matching: silence
    // The grace-expiry sweep runs over the retired-without-coverage
    // ghost: the sweep SKIPS no-op settlement, so pre-fix it recorded
    // nothing and deleted nothing — the hole stays latent until the
    // demanded next step.
    vi.advanceTimersByTime(GHOST_GRACE_MS + 1_100);
    expect(h.pending().length).toBe(1); // sweep skipped it: still there
    // The demanded step 4: ANOTHER document update arrives BEFORE the
    // timeout. This settle does NOT skip no-op settlement: the row is
    // rowless (no attempt to decide) and its content matches the doc,
    // so pre-fix the sweep's unrecorded presumption let this settle
    // DELETE the matching row — the late B then landed over a rowless
    // lane (toggle probe, rule #589: with the retire recording
    // nothing, the row is gone: `expected [] to have 1 element`).
    // With the unresolved-send uncertainty retained, the row instead
    // surfaces in the visible unsynced state and ships nothing.
    const peer2 = new LoroDoc();
    peer2.import(h.client.doc.export({ mode: "snapshot" }));
    peer2.getMovableList("sessions_order").push("S10");
    const framesPreB = h.updateFrames().length;
    h.deliverPeer(peer2.export({ mode: "update" }));
    expect(h.pending().length, "row survives the pre-timeout settle").toBe(1);
    expect(h.updateFrames().length).toBe(framesPreB); // ships nothing
    // The timeout sweep surfaces (or holds) the visible unsynced
    // state; one more full sweep still protects the row.
    vi.advanceTimersByTime(OPINION_PENDING_TIMEOUT_MS + 1_100);
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "unsynced" }]);
    vi.advanceTimersByTime(1_100); // another sweep: still protected
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "unsynced" }]);
    // B lands late: the doc moves onto content the row does NOT hold;
    // the refork tail restages the user's A as a REAL causal-after op
    // over B, and the drain converges the fleet on the author's intent
    // (A) — never a silent overwrite by the late bytes.
    h.server.import(bFrame);
    const framesB = h.updateFrames().length;
    h.deliverPeer(bFrame);
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    expect(h.updateFrames().length).toBeGreaterThan(framesB); // real bytes
    // PR #21 round 19 (Major): the re-push rode a live socket — the
    // relay imported it; replay so the restage ghosts are covered.
    h.deliverWire(framesB);
    let guard = 0;
    while (h.pending().length > 0 && guard++ < 32) h.echo();
    expect(h.pending()).toEqual([]);
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(sessionText(null));
    expect(h.server.getMap("sessions").get("S1")).toBe(sessionText(null));
  });

  test("Retry before the late bytes land keeps the row visible and still converges", () => {
    // Round-15 (thread 4831481147): grace expiry retired the ghost and
    // surfaced the row unsynced; the late B has NOT arrived yet. Retry
    // flips the state to pending — and the staged content matches the
    // doc, so the retry sends NOTHING. Pre-fix, settlePending then
    // closed the row on the undecided dead attempt (ghost gone ⇒ no
    // presumption), and B's later arrival overwrote the user's intent
    // with no row left to reissue. The fix arms a retry hold: it
    // survives until a live send carries REAL ops for this row, and a
    // late landing re-stages a causal-after op that reissues and
    // converges the fleet.
    const h = harness();
    h.client.start(); // gen 1
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S1", sessionText(null), { create: true });
    h.echo(); // A synced
    h.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_LATE)); // B sent, unread
    const bFrame = h.updateFrames().slice(-1)[0]!;
    h.client.stageOpinion("sessions", "S1", sessionText(null)); // doc-matching rewrite
    h.socket.close();
    vi.advanceTimersByTime(500); // gen 2 (offline)
    h.socket.openSocket();
    h.deliverPeer(h.server.export({ mode: "snapshot" })); // pre-B state = A
    vi.advanceTimersByTime(GHOST_GRACE_MS + 1_100); // grace elapses → unsynced
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "unsynced" }]);
    // RETRY BEFORE B ARRIVES. The retry cannot produce a correction
    // (content matches the doc), and the ghost is gone — the hold must
    // convert the row straight back to unsynced instead of closing it.
    // (Toggle probe, rule #589: without the hold the row silently
    // disappears here — `expected [] to have 1 element` — and the
    // convergence legs below fail on B-stranded state.)
    h.client.retryOpinions();
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "unsynced" }]);
    // B lands late: the doc moves onto content the row does NOT hold;
    // the refork restages the user's A as a causal-after op and the
    // auto-push reissues it on the live generation — new bytes, so the
    // hold retires and the normal ack path takes over.
    h.server.import(bFrame);
    const framesLate = h.updateFrames().length;
    h.deliverPeer(bFrame);
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(sessionText(RESPONSE_LATE));
    // PR #21 round 19 (Major): the re-push rode a live socket — the
    // relay imported it; replay so the restage ghosts retire on
    // coverage before any close.
    h.deliverWire(framesLate);
    vi.advanceTimersByTime(GHOST_GRACE_MS + 2_200);
    let guard = 0;
    while (h.pending().length > 0 && guard++ < 32) h.echo();
    expect(h.pending()).toEqual([]);
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(sessionText(null));
    expect(h.server.getMap("sessions").get("S1")).toBe(sessionText(null));
  });

  test("an automatic reconnect over a grace-retired unsynced row keeps it visible", () => {
    // Round-16 (thread 4834961059): grace expiry retired the ghost and
    // surfaced the row unsynced; the late B has NOT arrived. An
    // AUTOMATIC reconnect (no manual Retry anywhere) flips the row to
    // pending, and with the staged content matching the doc the open
    // is SILENT — no new bytes, so no delivery evidence exists to
    // decide the old send. The reopen must arm the same hold Retry
    // arms: when the reconnect's catch-up MATCHES the row's content,
    // the close condition reads fully-decided (ghost gone) and ONLY
    // the armed hold surfaces the row as unsynced. Pre-fix the reopen
    // demoted unsynced->pending un-stamped and this snapshot DELETED
    // the row (toggle probes, rule #589: hold off ⇒ the row is gone,
    // `expected [] to have 1 element`; re-push off ⇒ the row sits
    // unsynced where the assertion reads pending); B would then land
    // over a rowless lane and the fleet strands on B. Post-fix: the
    // row survives and the same catch-up re-pushes it; B lands late,
    // the refork restages the user's intent as a causal-after op, and
    // the fleet converges on it.
    const h = harness();
    h.client.start(); // gen 1
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S1", sessionText(null), { create: true });
    h.echo(); // A synced
    h.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_LATE)); // B sent, unread
    const bFrame = h.updateFrames().slice(-1)[0]!;
    h.client.stageOpinion("sessions", "S1", sessionText(null)); // doc-matching rewrite
    h.socket.close();
    vi.advanceTimersByTime(500); // gen 2 (offline)
    h.socket.openSocket();
    h.deliverPeer(h.server.export({ mode: "snapshot" })); // pre-B state = A
    vi.advanceTimersByTime(GHOST_GRACE_MS + 1_100); // grace elapses -> unsynced
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "unsynced" }]);
    // The automatic reconnect leg: die and reopen, NO retryOpinions
    // call anywhere near it.
    const framesReopen = h.updateFrames().length;
    h.socket.close();
    vi.advanceTimersByTime(500); // gen 3
    h.socket.openSocket();
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    // Silence on the new open: the doc-matching restage carries no
    // operation, so nothing ships and no watermark is stamped.
    expect(h.updateFrames().length).toBe(framesReopen);
    // Catch-up MATCHES the row's content — pre-fix (rule #589 toggle:
    // the reopen hold removed) this snapshot DELETED the row on the
    // fully-decided ghost: `expected [] to have 1 element`. Post-fix
    // the row survives the settle and the same frame AUTOMATICALLY
    // re-pushes it (thread 4821790397): the catch-up moment IS the
    // observation that the server stayed silent about B, so the debt
    // rides causally after the catch-up immediately — no 10 s sweep,
    // no manual Retry — but ONLY when the restage carries real bytes.
    // The catch-up MATCHES the doc here, so the restage is a zero-op
    // no-op: nothing ships, and the settle re-converts the row to the
    // VISIBLE unsynced state (the reopen's claim flip is undone by
    // the absence of delivery — the marker is the protection).
    h.deliverPeer(h.server.export({ mode: "snapshot" }));
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "unsynced" }]);
    const framesRpush = h.updateFrames().length;
    expect(h.updateFrames().length).toBe(framesRpush); // no-op: nothing shipped
    vi.advanceTimersByTime(1_000);
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "unsynced" }]);
    // B lands late: the doc moves onto content the row does NOT hold;
    // the refork restages the user's A as a causal-after op and the
    // auto-push reissues it on the live generation — new bytes, so the
    // hold retires and the normal ack path takes over.
    h.server.import(bFrame);
    const framesLate = h.updateFrames().length;
    h.deliverPeer(bFrame);
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(sessionText(RESPONSE_LATE));
    // PR #21 round 19 (Major): the re-push rode a live socket — the
    // relay imported it; replay so the restage ghosts retire on
    // coverage before any close.
    h.deliverWire(framesLate);
    let guard = 0;
    while (h.pending().length > 0 && guard++ < 32) h.echo();
    expect(h.pending()).toEqual([]);
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(sessionText(null));
    expect(h.server.getMap("sessions").get("S1")).toBe(sessionText(null));
  });

  test("a matching-document offline rewrite cannot settle before its accepted predecessor is decided", () => {
    // Round-10 (thread 69246): the same-value rewrite that RESTORES the
    // doc's current value reuses the row's send record (sameObligation)
    // — without ghosting the un-acked predecessor, the doc-equal row
    // no-op-settles with NO watermark at all. Then the predecessor B —
    // accepted by the server before the socket died, never echoed —
    // arrives via catch-up and nothing reissues the user's A. With the
    // predecessor ghosted, the settle is held; catch-up's B moves the
    // doc off the intent, the restage is a REAL causal-after op, and
    // the fleet converges on the doc's own current value — the server
    // ends holding it.
    const h = harness();
    h.client.start(); // gen 1
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S1", sessionText(null), { create: true });
    h.echo(); // A synced — the doc holds A
    h.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_LATE)); // B
    const frames = h.updateFrames();
    h.server.import(frames[frames.length - 1]!); // server ACCEPTED B — no echo
    h.client.stageOpinion("sessions", "S1", sessionText(null)); // correction A (sent, un-acked)
    h.socket.close(); // dies before the server sees the correction
    vi.advanceTimersByTime(500); // gen 2 (offline)
    // Stage the doc's CURRENT value offline: same obligation as the
    // correction, doc-equal — the no-op settle the fix must hold.
    h.client.stageOpinion("sessions", "S1", sessionText(null));
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    // Reconnect; catch-up delivers the server's state: B, correction
    // never arrived (the unread-buffer race of thread 67356 in the
    // client-visible half).
    h.socket.openSocket();
    const gen2Frames = h.updateFrames().length;
    h.deliverPeer(h.server.export({ mode: "update" }));
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(sessionText(RESPONSE_LATE));
    // The doc moved off the intent — the row survives and reissues.
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    // Drain every owed echo: the server ends holding the doc's own
    // current value — the user's A, not the lost predecessor B.
    // PR #21 round 19 (Major): replay the gen-2 live wire so the
    // reissue ghosts retire on coverage; the UNREAD gen-1 correction
    // retires through its grace window — silence decides it, visibly.
    h.deliverWire(gen2Frames);
    vi.advanceTimersByTime(GHOST_GRACE_MS + 2_200);
    let guard = 0;
    while (h.pending().length > 0 && guard++ < 32) h.echo();
    expect(h.pending()).toEqual([]);
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(sessionText(null));
    expect(h.server.getMap("sessions").get("S1")).toBe(sessionText(null));
  });

  test("an accepted un-echoed correction cannot strand a later offline rewrite", () => {
    // Round-9 escalation (thread 397): the server ACCEPTED the
    // correction A but its echo never arrived; the socket dies; the
    // user rewrites B offline while the syncing doc still holds B.
    // The B row must NOT clear as "already synced" while the
    // correction is still undecided — catch-up may deliver A and
    // silently outrank B. The row survives, catch-up delivers A, and
    // the reissue pushes B again: last user intent wins on the
    // fleet, not the lost-echo ghost of an earlier send.
    const h = harness();
    h.client.start(); // gen 1
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_LATE), {
      create: true,
    });
    h.echo(); // doc holds B
    h.client.stageOpinion("sessions", "S1", sessionText(null)); // correction A
    const frames = h.updateFrames();
    const aFrame = frames[frames.length - 1]!;
    h.server.import(aFrame); // server ACCEPTED A — no echo delivered
    h.socket.close();
    vi.advanceTimersByTime(500); // gen 2
    // Offline rewrite: the doc still shows B (no echo landed), so a
    // naive settle would call B "synced" and drop the row on a
    // dead-generation correction that catch-up WILL deliver.
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    h.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_LATE)); // B again
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    h.socket.openSocket();
    const gen2Frames = h.updateFrames().length;
    // Catch-up delivers the server's accepted A (its whole log). B is
    // now MISSING from the doc — the row must survive the settle and
    // reissue B as a real op without any manual Retry.
    h.deliverPeer(h.server.export({ mode: "update" }));
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    // The SYNCING DOC holds A (the accepted correction); the row's B
    // intent lives only in staging until reissued — reading the doc,
    // not renderView's overlay, is what proves B is genuinely missing.
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(sessionText(null));
    // The lane reissued B (onopen resend and/or the auto-push after
    // the settle): drain every owed echo, then the last intent holds.
    // PR #21 round 19 (Major): replay the gen-2 live wire first —
    // coverage precedes every close.
    h.deliverWire(gen2Frames);
    let guard = 0;
    while (h.pending().length > 0 && guard++ < 32) h.echo();
    expect(h.pending()).toEqual([]);
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(
      sessionText(RESPONSE_LATE),
    );
  });

  test("a commit that lands after the old socket dies is drained INTO catch-up, and the rewrite outranks it", () => {
    // Round-10 (thread 746), the reviewer's exact interleaving:
    // old socket sends B, whose commit is still queued; the user
    // rewrites B→A and that correction never reaches the server;
    // an unrelated update re-forks staging so restaging A is a no-op;
    // the socket dies. The server-side fix guarantees the queued B
    // commit DRAINS before the next join exports — so catch-up carries
    // B (not a snapshot lacking a committed B). The client still owes
    // A: the doc holding B ≠ intent A keeps the row owed across the
    // settle, and the lane reissues A — the fleet converges on A with
    // no manual retry. (The pre-fix server would have exported a
    // snapshot WITHOUT B and delivered B later as a live update —
    // `join_catch_up_drains_admitted_opinions_before_exporting` pins
    // that cannot happen.)
    const h = harness();
    h.client.start(); // gen 1
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S1", sessionText(null), {
      create: true,
    });
    h.echo(); // A synced — the doc holds A
    h.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_LATE)); // B sent
    const frames = h.updateFrames();
    const bFrame = frames[frames.length - 1]!;
    // B is on the wire: admitted, its commit still queued — the server
    // holds it, the client has no echo.
    h.server.import(bFrame);
    h.client.stageOpinion("sessions", "S1", sessionText(null)); // correction A
    // …which never reaches the server (old socket dies mid-flight).
    // (2) An unrelated update re-forks staging: the doc holds A, the
    // restaged A is a NO-OP (round-8's no-op-restage step of the
    // reviewer's sequence), and the correction bytes are dead.
    const peer = new LoroDoc();
    peer.import(h.client.doc.export({ mode: "snapshot" })); // A-only base
    peer.getMovableList("sessions_order").push("S9");
    h.deliverPeer(peer.export({ mode: "update" }));
    h.socket.close();
    vi.advanceTimersByTime(500); // gen 2
    h.socket.openSocket();
    const gen2Frames = h.updateFrames().length;
    // (3) Catch-up: the drained snapshot carries the queued B.
    h.deliverPeer(h.server.export({ mode: "update" }));
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(
      sessionText(RESPONSE_LATE),
    );
    // The doc moved to B while the intent is A — the row must survive
    // the settle (dead bytes decide the send, never the row's intent)
    // and reissue A automatically.
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    // PR #21 round 19 (Major): replay the gen-2 live wire (the dead
    // gen-1 correction resolves through its grace window, visibly),
    // then drain — coverage precedes every close.
    h.deliverWire(gen2Frames);
    vi.advanceTimersByTime(GHOST_GRACE_MS + 2_200);
    let guard = 0;
    while (h.pending().length > 0 && guard++ < 32) h.echo();
    expect(h.pending()).toEqual([]);
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(sessionText(null));
    expect(h.server.getMap("sessions").get("S1")).toBe(sessionText(null));
  });

  test("ephemeral before catch-up does not decide an earlier-generation send", () => {
    // Round-9 (thread 746): the join can deliver an EPHEMERAL frame
    // before the catch-up UPDATE. catchupPending clears ONLY on the
    // UPDATE import, so a dead-generation mark stays undecided — and
    // an accepted-but-late commit (the detached turn task can reach
    // the guard AFTER the join exported its snapshot) is outranked by
    // causality: the later rewrite op beats the earlier send once the
    // snapshot lands. Witness: rewrite A pending while B sits in the
    // old task; reconnect; ephemeral frame first, then the snapshot;
    // the row waits, then settles covered with the fleet holding A.
    const h = harness();
    h.client.start(); // gen 1
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S1", sessionText(null), { create: true });
    h.echo(); // A synced
    h.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_LATE)); // B sent
    const bFrame = h.updateFrames().slice(-1)[0]!;
    h.server.import(bFrame); // server took B — commit task delayed, no echo
    h.client.stageOpinion("sessions", "S1", sessionText(null)); // rewrite A, sent
    const aFrame = h.updateFrames().slice(-1)[0]!;
    h.server.import(aFrame); // server took A too — still no echoes
    h.socket.close();
    vi.advanceTimersByTime(500); // gen 2
    h.socket.openSocket();
    // EPHEMERAL first: a real EphemeralStore export (one live key)
    // delivered ahead of the catch-up UPDATE — it must not touch the
    // doc or clear the pending row (round-9 correction: catchupPending
    // clears only on the UPDATE import).
    const eph = new EphemeralStore(60_000);
    eph.set("turn:01BLOCK0000000000000000000X", "partial text");
    h.socket.onmessage!({
      data: Uint8Array.from([TAG_EPHEMERAL, ...eph.encodeAll()]).buffer,
    });
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    // PR #21 round 19 (Minor): the row count alone cannot detect an
    // early clear — an ephemeral branch that WRONGLY cleared
    // catchupPending would still leave the row pending HERE and only
    // mis-decide at the snapshot import. Demand the flag itself: catch-up
    // is still pending after the ephemeral frame, before the UPDATE.
    expect((h.client.debugDump() as { cp: boolean }).cp).toBe(true);
    // Catch-up UPDATE: the server log holds BOTH ops; A is causally
    // later, so the fold holds A. The late "commit" of B rides the
    // same causal order — it can never outrank A.
    h.socket.onmessage!({
      data: Uint8Array.from([TAG_UPDATE, ...h.server.export({ mode: "snapshot" })])
        .buffer,
    });
    let guard = 0;
    while (h.pending().length > 0 && guard++ < 32) h.echo();
    expect(h.pending()).toEqual([]);
    expect(h.client.renderView().getMap("sessions").get("S1")).toBe(
      sessionText(null),
    );
  });

  test("version-mismatch close is final: no reconnect follows the close", () => {
    const h = harness();
    h.client.start();
    h.socket.openSocket();
    // The fake socket now fires onclose on close() (the native contract);
    // the stale path nulls its handler before closing — the close must
    // therefore schedule NO reconnect: no new hello ever goes out.
    h.socket.onmessage!({
      data: Uint8Array.from([TAG_ERR, 1, ...t.encode("stale client")]).buffer,
    });
    expect(h.socket.closed).toBe(true);
    // The factory counter is the only unfakeable proof: a closed flag or
    // an unset handler cannot rule out a silently re-armed connection.
    expect(h.factories.n).toBe(1);
    const hellos = () =>
      h.socket.sent.filter(
        (f) => decodeFrame(f.slice().buffer as ArrayBuffer).tag === TAG_HELLO,
      ).length;
    const before = hellos();
    vi.advanceTimersByTime(60_000);
    expect(hellos()).toBe(before);
    expect(h.factories.n).toBe(1); // no new socket was ever constructed
  });
});

describe("round-8: per-row evidence, in-flight creates, catch-up-gated ghosts, tip-move rebase", () => {
  test("an unrelated frame's watermark cannot ack a row it did not carry", () => {
    // C6 (per-row stamping): a send stamps ONLY rows whose own ops sit
    // above the export floor. S1's rewrite is ghost-gated while its
    // content already sits in the doc (restage = no-op); the later Q
    // frame carries only Q, and Q's echo must not clear S1's row or
    // touch its send evidence.
    const h = harness();
    h.client.start();
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S1", sessionText(null), { create: true });
    h.echo(); // create acked
    h.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_LATE)); // B sent, un-acked
    h.client.stageOpinion("sessions", "S1", sessionText(null)); // rewrite A: B becomes a ghost
    // A peer delivers the same final text through the doc plane: the
    // doc now MATCHES the staged content, but the in-flight ghost of B
    // keeps the row undecided (a B echo landing could still overwrite).
    const peer = new LoroDoc();
    peer.import(h.server.export({ mode: "snapshot" }));
    peer.getMap("sessions").set("S1", sessionText(null));
    peer.commit();
    h.deliverPeer(peer.export({ mode: "update" })); // reforks staging
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    const evidenceBefore = h.client.pendingOpinions()[0].sent.length;
    // An unrelated create Q goes out over the SAME staging fork.
    h.client.stageOpinion("sessions", "S2", sessionText(null), { create: true });
    const frames = h.updateFrames();
    const qFrame = frames[frames.length - 1];
    h.server.import(qFrame);
    h.socket.onmessage!({ data: Uint8Array.from([TAG_UPDATE, ...qFrame]).buffer });
    // Q settled; S1 keeps BOTH its pending marker and its exact evidence
    // — batch-stamping would have appended Q's watermark here.
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    expect(h.client.pendingOpinions()[0].sent.length).toBe(evidenceBefore);
    // Flip-order leg (round-8 escalation): Q must advance the fork's
    // counter while STILL PENDING — a settled Q restages as a no-op and
    // proves nothing. Fresh harness, Q entering the pending map FIRST:
    const f = harness();
    f.client.start();
    f.socket.openSocket();
    f.client.stageOpinion("sessions", "S1", sessionText(null), { create: true });
    f.echo(); // S1's row settles and LEAVES the pending map
    f.client.stageOpinion("sessions", "S2", sessionText(null), { create: true }); // Q: sent, un-acked
    // S1 re-enters the map SECOND (map order [Q, S1]): rewrite B, then
    // correction A — the ghost-B-gated row rides Q's fork AFTER Q's ops.
    f.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_LATE)); // B
    f.client.stageOpinion("sessions", "S1", sessionText(null)); // correction A
    const s1Rec = f
      .client.pendingOpinions()
      .find((o) => o.key === "sessions:S1")!.sent
      .at(-1)!;
    // A third row R rides the SAME fork AFTER S1's correction, so the
    // joint frame's `through` sits strictly above S1's own span: a
    // batch stamp would overwrite S1's evidence with R's watermark.
    f.client.stageOpinion("sessions", "S3", sessionText(null), { create: true });
    expect(
      f.client.pendingOpinions().find((o) => o.key === "sessions:S1")!.sent.at(
        -1,
      )!.through,
    ).toBe(s1Rec.through);
    const framesFlip = f.updateFrames().length;
    // A peer update arrives. Every catch-up frame re-forks staging
    // (settlePending(true), sync.ts): the un-acked rows restage onto a
    // NEW fork peer, while their original order pushes stay IN FLIGHT
    // (pushThrough evidence uncovered), so the push-gate holds them —
    // the restage frame carries text only. On the OLD fork, Q's ops
    // sit below S1's and R's, so the joint frame watermark sat above
    // S1's own span: the batch-stamp hazard pinned below.
    const peer2 = new LoroDoc();
    peer2.import(f.client.doc.export({ mode: "snapshot" }));
    peer2.getMovableList("sessions_order").push("S8");
    f.deliverPeer(peer2.export({ mode: "update" }));
    const flipFrame = f.updateFrames().at(-1)!;
    expect(f.updateFrames().length).toBe(framesFlip + 1);
    // The restage send must NOT re-stamp S1 beyond its own span: the
    // frame-level batch stamp (pre-fix) would overwrite S1's evidence
    // with the frame's higher `through` — an ack claim about bytes the
    // row never authored, which becomes the fake ack on the advanced
    // counter. The row-local contribution proof keeps S1's evidence
    // exactly its own last stamp (same peer, same through).
    expect(
      f.client.pendingOpinions().find((o) => o.key === "sessions:S1")!.sent.at(
        -1,
      ),
    ).toEqual(s1Rec);
    // Echoing ONLY the restage frame settles nothing: the create rows
    // still owe their placements on the original frames, and the S1
    // restage is an equal-value no-op — the frame carries no bytes of
    // its own (round-9: advancing its attempt onto this span was the
    // fake-ack; S1 must stay pending until its OWN earlier frames are
    // covered by the echo loop below).
    f.socket.onmessage!({
      data: Uint8Array.from([TAG_UPDATE, ...flipFrame]).buffer,
    });
    expect(f.pending()).toEqual([
      { key: "sessions:S2", state: "pending" },
      { key: "sessions:S1", state: "pending" },
      { key: "sessions:S3", state: "pending" },
    ]);
    // Echo every frame the lane actually sent (the server acks each
    // accepted frame): the original placements land, coverage closes
    // every row, and the final fold holds the corrections' content.
    // Draining is ITERATIVE: each echo can re-fork staging and send
    // restage frames (a live socket always carries those), so the
    // drain follows the queue until both sides are quiet.
    let drained = 0;
    for (;;) {
      const rest = f.updateFrames().slice(1);
      if (rest.length <= drained) break;
      const fr = rest[drained]!;
      drained += 1;
      f.socket.onmessage!({
        data: Uint8Array.from([TAG_UPDATE, ...fr]).buffer,
      });
      if (drained > 64) throw new Error("echo drain did not converge");
    }
    expect(f.pending()).toEqual([]);
    expect(f.client.renderView().getMap("sessions").get("S1")).toBe(
      sessionText(null),
    );
  });

  test("an inherited fork counter on a no-op restage acks nothing (Q-before-S1)", () => {
    // Round-9 escalation on the flip-order finding: Q must be PENDING
    // and restage BEFORE the ghost-gated S1 on the same fresh fork, so
    // S1's staged counters are Q's advanced counter — `stagedFrom ==
    // stagedThrough`, nonzero, inherited not contributed. Echoing Q's
    // frame settles Q and must leave S1 pending with NO new
    // acknowledgement evidence.
    const h = harness();
    h.client.start();
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S1", sessionText(null), { create: true });
    h.echo(); // create acked: the doc and the fake server hold A (= null)
    // Q is a PLACED row whose rewrite goes out un-acked: its settle
    // then depends only on its entry op, not on an owed placement
    // (a create would stay pending for its push, per the flip witness
    // above). Its ops sit on the shared staging fork first.
    h.client.stageOpinion("sessions", "S2", sessionText(null), { create: true });
    h.echo(); // S2 placed
    h.client.stageOpinion("sessions", "S2", sessionText("q-late")); // Q: pending
    const s1bIndex = h.updateFrames().length; // S1's two frames start here
    // S1 rewrites to B (a real op on the fork), then corrects back to
    // A — the doc's value — so the next restage CONTRIBUTES nothing.
    h.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_LATE));
    h.client.stageOpinion("sessions", "S1", sessionText(null));
    // A peer update re-forks staging; the pending map order [S2, S1]
    // restages Q first, then S1 as an equal-value no-op sitting on Q's
    // advanced fork counter.
    const peer = new LoroDoc();
    peer.import(h.server.export({ mode: "snapshot" }));
    peer.getMovableList("sessions_order").push("S9");
    h.deliverPeer(peer.export({ mode: "update" }));
    const s1 = h.client
      .pendingOpinions()
      .find((o) => o.key === "sessions:S1")!;
    // Inheritance pinned: nonzero yet EQUAL counters — the row carried
    // nothing; any ack keyed on a nonzero counter here is another row's
    // ack wearing this row's badge.
    expect(s1.stagedFrom).toBeDefined();
    expect(s1.stagedThrough).toBeDefined();
    expect(s1.stagedThrough).toBe(s1.stagedFrom);
    expect(s1.stagedThrough!).toBeGreaterThan(0);
    // Echo Q's restage frame (the newest send: Q's entry op plus S1's
    // zero-op inheritance sits nowhere in it).
    const frames = h.updateFrames();
    const joint = frames[frames.length - 1]!;
    const evidenceBefore = s1.sent.length;
    h.server.import(joint);
    // PR #21 round 19 (Major): Q's frames rode live sockets — the
    // relay imported them; only S1's rewrite/correction pair is the
    // declared-undelivered one. Replay the rest so Q's ghost retires
    // on coverage; S1's ghost stays undecided and holds its row.
    for (const [i, f] of h.updateFrames().entries())
      if (i !== s1bIndex && i !== s1bIndex + 1) h.server.import(f);
    h.deliverPeer(h.server.export({ mode: "update" }));
    h.socket.onmessage!({
      data: Uint8Array.from([TAG_UPDATE, ...joint]).buffer,
    });
    // Q settled by its own contribution; S1 stays pending (its ghost
    // can still land) and carries no new ack evidence.
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    expect(
      h.client
        .pendingOpinions()
        .find((o) => o.key === "sessions:S1")!
        .sent.length,
    ).toBe(evidenceBefore);
  });

  test("a create's order id is not re-pushed while its first send is in flight", () => {
    // C7: the re-fork replay must not re-issue an un-acked create's
    // order push — the server counts every position against the 10k
    // length cap even though the inspector hides duplicates. The push
    // returns once the send is proven dead.
    const h = harness();
    h.client.start();
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S1", sessionText(null), { create: true });
    h.echo();
    h.client.stageOpinion("sessions", "S2", sessionText(null), { create: true }); // un-acked
    const orderS2 = () =>
      h.client
        .renderView()
        .getMovableList<string>("sessions_order")
        .toArray()
        .map(String)
        .filter((x) => x === "S2").length;
    expect(orderS2()).toBe(1);
    const peer = new LoroDoc();
    peer.import(h.server.export({ mode: "snapshot" }));
    peer.getMap("sessions").set("S9", sessionText(null));
    peer.commit();
    h.deliverPeer(peer.export({ mode: "update" })); // unrelated ack -> refork + replay
    // NO duplicate position: the gated replay holds the push until the
    // send's fate is known (the optimistic ENTRY stays visible; its row
    // carries a pending marker in the meantime).
    expect(orderS2()).toBe(0);
    // Round-8 (2742): the entry is REWRITTEN while the create's send is
    // un-acked. Push evidence must survive the rewrite — a re-fork
    // replay after it must still not re-issue the placement.
    h.client.stageOpinion("sessions", "S2", sessionText(RESPONSE_LATE));
    const peerR = new LoroDoc();
    peerR.import(h.server.export({ mode: "snapshot" }));
    peerR.getMap("sessions").set("S9R", sessionText(null));
    peerR.commit();
    h.deliverPeer(peerR.export({ mode: "update" })); // refork replay, still no echo
    // Fold every frame the client ever sent onto a copy of the server:
    // the placement id appears EXACTLY ONCE no matter how many frames
    // carried the entry (a re-pushed placement would duplicate it).
    const probe = new LoroDoc();
    probe.import(h.server.export({ mode: "snapshot" }));
    for (const f of h.updateFrames()) probe.import(f);
    expect(
      probe
        .getMovableList<string>("sessions_order")
        .toArray()
        .map(String)
        .filter((x) => x === "S2").length,
    ).toBe(1);
    expect(h.client.renderView().getMap("sessions").get("S2")).toBe(sessionText(RESPONSE_LATE));
    // Send DIES: reconnect, catch-up WITHOUT S2 — the placement was
    // never accepted. The push's own watermark is a dead-generation
    // mark now proven undeliverable, so the next restage re-issues the
    // push as a real op on the fresh fork and it auto-sends.
    h.socket.close();
    vi.advanceTimersByTime(500); // gen 2
    h.socket.openSocket();
    const server = new LoroDoc();
    server.getMap("sessions").set("S1", sessionText(null));
    server.getMovableList("sessions_order").push("S1");
    server.commit();
    h.deliverPeer(server.export({ mode: "update" })); // catch-up: no S2
    // The push ghost from gen 1 is uncovered in the snapshot — inside
    // the quiet window it stays undecided (round-10, thread 67356);
    // past it, silence proves the bytes lost with the socket.
    vi.advanceTimersByTime(GHOST_GRACE_MS + 1_100);
    // The entry rides along; the push may already ride THIS frame (its
    // counter sits inside the export span once the gate opens).
    // Either way: never two placements.
    const frames = h.updateFrames();
    // Echo the gate-released re-push: the placement LANDS, so the
    // per-sweep re-push cycle stops (a placed row never re-issues).
    h.echo();
    // The rolling same-generation push replacements each carry their
    // own quiet window (round-22 unconditional stamping); the key's
    // ghosts retire only once EVERY span is decided — the last
    // window plus a sweep tick.
    vi.advanceTimersByTime(OPINION_PENDING_TIMEOUT_MS + 1_100);
    h.echo();
    // PR #21 round 23 (thread 4851849514, Major): the gen-1 frame
    // carried the ENTRY TEXT (`sessionText(null)`), and the doc now
    // holds the REWRITTEN text — the retained span's content is not
    // the doc's content, so the re-pushed placement does NOT decide
    // it: the lost frame's text could still land and win the fold
    // over the delivered rewrite. Placement alone must never end a
    // presumed span whose text can still outrank the row's intent —
    // the row stays visibly owed instead of silently closing.
    expect(h.pending()).toEqual([{ key: "sessions:S2", state: "unsynced" }]);
    // The visible convergence path: the user's discard releases the
    // debt. The doc already holds the placement and the newer text;
    // a late gen-1 text flip would surface as a live update, and the
    // row ends only by this explicit release — never by placement
    // coverage alone.
    h.client.discardOpinion("sessions:S2");
    expect(h.pending()).toEqual([]);
  });

  test("a ship under a live presumption merges the live ghost list", () => {
    // PR #21 round 25 (thread 4852700810, Major): the send path under a
    // live presumption used `ghosts.set()` with only THIS write's send
    // records — silently dropping live ghosts the stage path had moved
    // in (a superseded obligation that no live `write.sent` re-carries).
    // Settlement then could not see a span whose bytes may still land.
    const h = harness();
    h.client.start();
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S1", sessionText(null), { create: true });
    h.echo();
    h.client.stageOpinion("sessions", "S8", sessionText(RESPONSE_LATE), {
      create: true,
    });
    h.updateFrames();
    h.socket.close();
    vi.advanceTimersByTime(500); // gen 2
    h.socket.openSocket();
    const server2 = new LoroDoc();
    server2.getMap("sessions").set("S1", sessionText(null));
    server2.getMovableList("sessions_order").push("S1");
    server2.commit();
    h.deliverPeer(server2.export({ mode: "update" })); // catch-up: no S8
    // The dead send's window expires: the span is retained under the
    // presumption, and the row surfaces.
    vi.advanceTimersByTime(GHOST_GRACE_MS + 1_100);
    // The user edits the row. The stage path moves the superseded
    // record into the LIVE ghost list; the EARLY write then ships
    // under the presumption. The ship's ghost update must MERGE — the
    // superseded record stays live. Capture exactly what the stage
    // added (identity diff — the sweep churns other ghosts too).
    type Dump = {
      ghosts: Array<{ k: string; g: Array<{ p: string; th: number }> }>;
    };
    const keyOf = (d: unknown) =>
      new Set(
        (
          (d as Dump).ghosts.find((x) => x.k === "sessions:S8")?.g ?? []
        ).map((r) => `${r.p}:${r.th}`),
      );
    const before = keyOf(h.client.debugDump());
    h.client.stageOpinion("sessions", "S8", sessionText(RESPONSE_EARLY));
    const added = [
      ...keyOf(h.client.debugDump()),
    ].filter((x) => !before.has(x));
    expect(added.length).toBeGreaterThan(0);
    // Pump the ship path until the EARLY write actually ships under
    // the presumption (its stamp is the ghost-list update under test).
    let shipped = false;
    // PR #21 round 26 (thread 4859593339, Minor): capture the ship's
    // OWN stamp when it ships, so the merge assertion covers the
    // record this ship mints — a ship that skipped minting its own
    // ghost record passed the `added`-only check. The stamp is the
    // row's `sent` record (`activeAttempt` may sit on a later
    // same-fork advance span, which coverage decides, not a ghost).
    let shipAt = "";
    for (let i = 0; i < 6 && !shipped; i++) {
      h.updateFrames();
      vi.advanceTimersByTime(1_100);
      const rows = (h.client.debugDump() as unknown as {
        pending: Array<{ k: string; sent?: Array<{ p: string; th: number }> }>;
      }).pending;
      const row = rows.find((p) => p.k === "sessions:S8");
      const stamp = row?.sent?.[row.sent.length - 1];
      if (stamp !== undefined && !added.includes(`${stamp.p}:${stamp.th}`)) {
        shipped = true;
        shipAt = `${stamp.p}:${stamp.th}`;
      }
    }
    expect(shipped).toBe(true);
    const live = keyOf(h.client.debugDump());
    expect(live.has(shipAt)).toBe(true); // the ship minted its own record
    for (const rec of added) {
      expect(live.has(rec)).toBe(true);
    }
    // And the row stays visible while that live ghost disagrees with
    // the doc: coverage of the newer intent must not close it over the
    // superseded span's open risk.
    expect(h.pending().some((p) => p.key === "sessions:S8")).toBe(true);
  });

  test("a same-connection rewrite ghosts the discarded span WITH a decision window", () => {
    // PR #21 round 26 (thread 4859593302, Minor): the stage path moved
    // the rewrite-dropped send record into the ghost model WITHOUT a
    // deadline. A ghost is by definition a DISCARDED span (round-19:
    // "a live attempt lives in `sent`/`activeAttempt`, never in this
    // map"), and an unstamped SAME-generation record has no exit —
    // `ghostOutcome`'s window arm requires `decideAt` and
    // `stampGhostGrace` only reaches dead generations — so the copy
    // stayed live forever, holding the settle's overwrite-risk gate
    // until the connection changed. The discard must mint with a
    // window (every other mint site does) and age out like any ghost.
    const h = harness();
    h.client.start(); // gen 1 — this connection NEVER changes
    h.socket.openSocket();
    h.deliverPeer(h.server.export({ mode: "snapshot" })); // join catch-up
    h.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_EARLY), {
      create: true,
    });
    h.updateFrames(); // on the wire, never delivered: the span is owed
    type Dump = {
      ghosts: Array<{
        k: string;
        g: Array<{ p: string; th: number; d?: number }>;
      }>;
    };
    const ghostsOf = () =>
      (h.client.debugDump() as unknown as Dump).ghosts.find(
        (x) => x.k === "sessions:S1",
      )?.g ?? [];
    // The rewrite CHANGES the obligation: the EARLY span is discarded
    // into the ghost model on the LIVE connection.
    h.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_LATE));
    const discarded = ghostsOf();
    expect(discarded.length).toBeGreaterThan(0);
    // Pre-fix: `d` was undefined — a same-generation discard with no
    // window never ages out (no coverage arrives, no generation change).
    expect(discarded.every((r) => r.d !== undefined)).toBe(true);
    const earlyId = `${discarded[0]!.p}:${discarded[0]!.th}`;
    // The window is an EXIT: past it the discarded span retires into
    // the presumption model instead of sitting on the gate for the
    // life of the connection.
    vi.advanceTimersByTime(GHOST_GRACE_MS + 1_100);
    expect(ghostsOf().some((r) => `${r.p}:${r.th}` === earlyId)).toBe(false);
    expect(h.pending().some((p) => p.key === "sessions:S1")).toBe(true);
  });

  test("a foreign write of the owed span's text does not retire the span", () => {
    // PR #21 round 26 (thread 4859593321, Major): the delivery
    // judgment for a RETAINED span accepted CONTENT EQUALITY at the
    // key. A different peer authoring the SAME TEXT at a LOWER Lamport
    // rank matched `s.text`, retired the retention, and ungated the
    // close: the client corrected over the foreign write and deleted
    // the row; the late landing of the original higher-ranked span
    // then overwrote the correction with no pending state anywhere.
    // Loro folds concurrent map writes by Lamport timestamp — matching
    // text does not identify the operation that wrote it. Coverage of
    // the span's own counters is the exit.
    const h = harness();
    h.client.start(); // gen 1
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_EARLY), {
      create: true,
    });
    h.echo(); // EARLY landed (F1 c1-c2); staging re-forks (F1)
    // Pad F1 so B's Lamport rank OUTRANKS the gen-2 rewrite, the
    // foreign write, and the correction reforked after it (the rank
    // must be deterministic; ranks land 4/5/6 vs B at 7, final
    // correction at 8).
    h.client.stageOpinion("sessions", "K1", sessionText(null), { create: true });
    h.client.stageOpinion("sessions", "K2", sessionText(null), { create: true });
    h.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_LATE)); // B @ F1 c5
    const bFrame = h.updateFrames().slice(-1)[0]!; // UNREAD by the server
    h.client.discardOpinion("sessions:K1");
    h.client.discardOpinion("sessions:K2");
    h.socket.close(); // dies before any rewrite ships
    vi.advanceTimersByTime(500);
    h.socket.openSocket(); // gen 2
    h.deliverPeer(h.server.export({ mode: "snapshot" })); // EARLY only, no B
    // The rewrite A is authored and ACKNOWLEDGED on gen 2 (rank 4).
    h.client.stageOpinion("sessions", "S1", sessionText(null)); // A @ F2
    h.echo();
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(sessionText(null));
    // B's window expires: retained and OWED, the row surfaces (the doc
    // holds A, not B's text — no content match anywhere).
    vi.advanceTimersByTime(GHOST_GRACE_MS + 1_100);
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "unsynced" }]);
    // A DIFFERENT peer now writes B's EXACT text at a lower rank
    // (forking the current doc: rank 5 — above A, below B at 7).
    const foreign = h.client.doc.fork();
    foreign.getMap("sessions").set("S1", sessionText(RESPONSE_LATE));
    foreign.commit();
    h.deliverPeer(
      foreign.export({
        mode: "update",
        from: h.client.doc.frontiersToVV(h.client.doc.frontiers()),
      }),
    );
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(
      sessionText(RESPONSE_LATE),
    );
    // The doc now MATCHES the owed span's bytes — that is not delivery
    // evidence. The span can still land and outrank any correction, so
    // the row stays owed and visible while it can still overwrite the
    // intent. Pre-fix: the match retired the retention, the correction
    // (rank 6) shipped, closed on its echo, and the row vanished.
    for (let i = 0; i < 4; i++) {
      vi.advanceTimersByTime(1_100); // sweep: the owed row corrects
      h.echo(); // the correction's echo = ack
    }
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "unsynced" }]);
    // B lands: its span's OWN coverage resolves the presumption, the
    // fold moves the doc to B (rank 7 > correction's 6), and the lane
    // auto-corrects causally after B (rank 8) to the user's intent.
    h.server.import(bFrame);
    const framesBefore = h.updateFrames().length;
    h.deliverPeer(bFrame);
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(
      sessionText(RESPONSE_LATE),
    );
    let guard = 0;
    while (h.pending().length > 0 && guard++ < 32) {
      vi.advanceTimersByTime(1_100);
      h.echo();
    }
    expect(h.pending()).toEqual([]);
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(sessionText(null));
    expect(h.server.getMap("sessions").get("S1")).toBe(sessionText(null));
    expect(h.updateFrames().length).toBeGreaterThan(framesBefore);
  });

  test("a key with two lost spans retains BOTH until each span is decided", () => {
    // PR #21 round 23 (thread 4851849508, Major): the old single-slot
    // presumption OVERWROTE the first lost span when the second one
    // retired, so the first span could land at a higher fold rank
    // with no evidence gating anything. Retention is now per-SPAN:
    // deciding one span must not release the other.
    const h = harness();
    h.client.start();
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S1", sessionText(null), { create: true });
    h.echo();
    // Span 1: a create shipped on gen 1; the socket dies BEFORE its
    // echo — those bytes may have died unread.
    h.client.stageOpinion("sessions", "S8", sessionText(RESPONSE_LATE), {
      create: true,
    });
    const frames = h.updateFrames();
    const createFrame = frames[frames.length - 1]!;
    // Span identities captured AT THE SHIP (thread 4852700822):
    // the (peer, through) the frame physically carried.
    type ShipDump = {
      pending: Array<{ k: string; sent: Array<{ p: string; th: number }> }>;
    };
    const shipOf = (d: unknown) => {
      const row = (d as ShipDump).pending.find((p) => p.k === "sessions:S8");
      const s = row?.sent.at(-1);
      return s ? `${s.p}:${s.th}` : "";
    };
    const createShip = shipOf(h.client.debugDump());
    h.socket.close();
    vi.advanceTimersByTime(500); // gen 2
    h.socket.openSocket();
    const server2 = new LoroDoc();
    server2.getMap("sessions").set("S1", sessionText(null));
    server2.getMovableList("sessions_order").push("S1");
    server2.commit();
    h.deliverPeer(server2.export({ mode: "update" })); // catch-up: no S8
    // Span 2: the rewrite ships on gen 2; that socket dies too.
    h.client.stageOpinion("sessions", "S8", sessionText(RESPONSE_EARLY));
    const wFrames = h.updateFrames();
    const rewriteFrame = wFrames[wFrames.length - 1]!;
    const rewriteShip = shipOf(h.client.debugDump());
    h.socket.close();
    vi.advanceTimersByTime(500); // gen 3
    h.socket.openSocket();
    const server3 = new LoroDoc();
    server3.import(server2.export({ mode: "snapshot" }));
    server3.commit();
    h.deliverPeer(server3.export({ mode: "update" })); // catch-up: no S8
    // Past both quiet windows the sweep retires the ghosts. EVERY
    // uncovered span must be retained — not just the newest.
    vi.advanceTimersByTime(GHOST_GRACE_MS + 1_100);
    type SpanDump = {
      spans: Array<{ k: string; g: Array<{ p: string; th: number; cv: boolean }> }>;
    };
    const spansOf = (d: unknown) =>
      (d as SpanDump).spans.find((x) => x.k === "sessions:S8")?.g ?? [];
    const g1 = spansOf(h.client.debugDump());
    // BOTH spans — by IDENTITY, not just a count.
    expect(g1.some((r) => `${r.p}:${r.th}` === createShip)).toBe(true);
    expect(g1.some((r) => `${r.p}:${r.th}` === rewriteShip)).toBe(true);
    // The row is VISIBLE while any span is undecided (thread
    // 4851849508 follow-up): pending or unsynced, never silently gone.
    expect(h.pending().some((p) => p.key === "sessions:S8")).toBe(true);
    // Span 2's bytes arrive: that span is decided — the FIRST span
    // still is not, so its retention must survive (the single-slot
    // bug kept at most one record and released it on the newest
    // span's delivery, closing the row over the first span's risk).
    h.server.import(rewriteFrame);
    h.socket.onmessage!({
      data: Uint8Array.from([TAG_UPDATE, ...rewriteFrame]).buffer,
    });
    vi.advanceTimersByTime(1_100);
    const g2 = spansOf(h.client.debugDump());
    // Identity-level (thread 4852700822): the DELIVERED rewrite record
    // is pruned, and the original create record survives UNCOVERED.
    expect(g2.some((r) => `${r.p}:${r.th}` === rewriteShip)).toBe(false);
    expect(g2.some((r) => `${r.p}:${r.th}` === createShip && !r.cv)).toBe(true);
    // One span decided, one still uncovered: the row stays visible —
    // the rewrite's delivery must not close it over span 1's risk.
    expect(h.pending().some((p) => p.key === "sessions:S8")).toBe(true);
    // Span 1's bytes arrive at last — placement and all. The row
    // resolves through the content paths and never vanishes silently
    // while a span was undecided.
    h.server.import(createFrame);
    h.socket.onmessage!({
      data: Uint8Array.from([TAG_UPDATE, ...createFrame]).buffer,
    });
    // The unsynced row keeps re-pushing its intent; every re-push is
    // itself a send that owes an ack. Drain every ship through the
    // SERVER (bounded — the round-20 drain-bound rule): import into
    // the fake server in send order, then relay/echo it back, so
    // convergence is proven on the authority, not only in staging
    // (thread 4852700829). Each retained span drains only when the
    // frame it physically carried is decided.
    for (let i = 0; i < 6; i++) {
      for (const f of h.updateFrames()) {
        h.server.import(f);
        h.socket.onmessage!({
          data: Uint8Array.from([TAG_UPDATE, ...f]).buffer,
        });
      }
      vi.advanceTimersByTime(OPINION_PENDING_TIMEOUT_MS + 1_100);
    }
    h.server.commit();
    expect(spansOf(h.client.debugDump()).length).toBe(0);
    // The row CLOSES — strictly, no unsynced acceptance.
    expect(h.pending().find((p) => p.key === "sessions:S8")).toBeUndefined();
    // And the final content holds on the fake server AND the client's
    // committed doc: intent text, exactly one placement each side.
    expect(h.server.getMap<string>("sessions").get("S8")).toBe(
      sessionText(RESPONSE_EARLY),
    );
    expect(h.client.doc.getMap<string>("sessions").get("S8")).toBe(
      sessionText(RESPONSE_EARLY),
    );
    expect(
      h.server
        .getMovableList<string>("sessions_order")
        .toArray()
        .filter((x) => x === "S8").length,
    ).toBe(1);
    expect(
      h.client.doc
        .getMovableList<string>("sessions_order")
        .toArray()
        .filter((x) => x === "S8").length,
    ).toBe(1);
    expect(
      h.client
        .renderView()
        .getMovableList<string>("sessions_order")
        .toArray()
        .map(String)
        .filter((x) => x === "S8").length,
    ).toBe(1);
    expect(frames.length).toBeGreaterThan(0);
  });

  test("an old-generation ghost is undecided until this generation's catch-up lands", () => {
    // C8: the server ACCEPTED B and died before the echo. After the
    // rewrite + reconnect, "stale generation" proves nothing until the
    // new join's catch-up has imported — B is still on its way, and a
    // pre-catch-up settle against the old doc would drop the correction.
    const h = harness();
    h.client.start(); // gen 1
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S1", sessionText(null), { create: true });
    h.echo(); // base acked
    h.client.stageOpinion("sessions", "S1", sessionText(RESPONSE_LATE)); // B
    const frames = h.updateFrames();
    const bFrame = frames[frames.length - 1];
    h.server.import(bFrame); // the server ACCEPTED B...
    h.client.stageOpinion("sessions", "S1", sessionText(null)); // rewrite A (sent, un-acked)
    // Retry in the hello window (pre-catch-up): the row must NOT
    // settle-on-content against the stale doc.
    h.client.retryOpinions();
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    const owedSent = h.client
      .pendingOpinions()
      .find((o) => o.key === "sessions:S1")!
      .sent.length;
    h.socket.close(); // ...died mid-echo
    vi.advanceTimersByTime(500); // gen 2
    const framesPreOpen = h.updateFrames().length;
    h.socket.openSocket();
    // The natural reconnect with a pending write resends at open WHEN
    // the fresh fork carries real ops: a refork mints a fresh peer id,
    // so re-staged rows are provably-new bytes (re-fork re-issues ops
    // as fresh — Loro 1.19.1). Silence at open has TWO arms: nothing
    // pending (pinned in the acked-write witness below), or a pending
    // row whose restage is a zero-op no-op (pinned by the dead-rewrite
    // strand witness — the zero-counter export gate, not emptiness of
    // `pending`, produces the silence). This leg: ops exist on the fork,
    // so the send is definite. The row stays PENDING either way, and
    // pre-close evidence survives the reopen.
    expect(h.updateFrames().length).toBeGreaterThan(framesPreOpen);
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    expect(
      h.client.pendingOpinions().find((o) => o.key === "sessions:S1")!.sent.length,
    ).toBeGreaterThanOrEqual(Math.min(owedSent, 1));
    // Catch-up delivers B: the rewrite stays pending AND auto-reissues —
    // no manual Retry between open and this point.
    const framesMid = h.updateFrames().length;
    h.socket.onmessage!({ data: Uint8Array.from([TAG_UPDATE, ...bFrame]).buffer });
    expect(h.pending()).toEqual([{ key: "sessions:S1", state: "pending" }]);
    expect(h.updateFrames().length).toBeGreaterThan(framesMid);
    // The correction's ack lands: the doc ends at the user's A.
    // PR #21 round 19 (Major): the server died MID-ECHO — it had
    // already imported every frame the live sockets carried. Replay
    // the wire so the rewrite ghost retires on coverage; a close may
    // not run ahead of it.
    h.deliverWire(0);
    const after = h.updateFrames();
    const correction = after[after.length - 1];
    h.socket.onmessage!({ data: Uint8Array.from([TAG_UPDATE, ...correction]).buffer });
    expect(h.pending()).toEqual([]);
    expect(h.client.renderView().getMap("sessions").get("S1")).toBe(sessionText(null));
  });

  test("a deferred tip-move cannot overwrite a newer tip arriving in the same catch-up", async () => {
    // C10: one frame places the tracked response R1, places a LATER
    // response N1, and sets the session tip to N1. Deciding the deferred
    // move BEFORE rebasing staging reads the PRE-import entry (tip null)
    // — the "unplaced tip" rule would then stage R1 over N1. Rebase
    // first: the current entry's tip N1 (position 2) succeeds R1
    // (position 1): the move is refused, nothing stages.
    const h = harness({
      P1: { id: "P1", parent: null, kind: "prompt", payload: { text: "q" }, created: 1 },
      R1: { id: "R1", parent: "P1", kind: "response", payload: { text: "a" }, created: 2 },
    });
    h.client.start();
    h.socket.openSocket();
    const seeded = new LoroDoc();
    seeded.getMap("sessions").set("S9", '{"project":"","title":"chat","tip":null}');
    seeded.getMovableList("sessions_order").push("S9");
    seeded.commit();
    h.deliverPeer(seeded.export({ mode: "update" }));
    placeBlocks(h, "P1"); // only the prompt on the trunk: R1 stays unplaced
    h.client.trackTipMove("P1", "S9"); // R1 unplaced: deferred
    h.client.blocks.set("R1", {
      id: "R1",
      parent: "P1",
      kind: "response",
      payload: { text: "a" },
      created: 2,
    });
    const peer = new LoroDoc();
    peer.import(h.server.export({ mode: "snapshot" }));
    const ml = peer.getMovableList<string>("order");
    ml.push("R1");
    ml.push("N1"); // later commit than R1
    peer.getMap("sessions").set("S9", '{"project":"","title":"chat","tip":"N1"}');
    peer.commit();
    h.deliverPeer(peer.export({ mode: "update" }));
    expect(h.pending()).toEqual([]);
    expect(JSON.parse(String(h.client.doc.getMap("sessions").get("S9"))).tip).toBe("N1");
  });

  test("a newer server-side write legitimately outranks the client's older acked edit", () => {
    // C11 posture witness: once A is ACKED the client holds no claim to
    // re-assert it — a B committed after that ack is the later word, and
    // no correction resurrects A on catch-up. (A B accepted BEFORE its
    // echo is indistinguishable and is handled by the pending-row path;
    // the lane cannot read server commit-vs-echo ordering and does not
    // pretend to.)
    const h = harness();
    h.client.start();
    h.socket.openSocket();
    h.client.stageOpinion("sessions", "S1", sessionText(null), { create: true });
    h.echo(); // A acked, row settled
    const framesBefore = h.updateFrames().length;
    const peer = new LoroDoc();
    peer.import(h.server.export({ mode: "snapshot" }));
    peer.getMap("sessions").set("S1", sessionText(RESPONSE_LATE));
    peer.commit();
    h.deliverPeer(peer.export({ mode: "update" }));
    expect(h.pending()).toEqual([]); // nothing owed
    expect(h.updateFrames().length).toBe(framesBefore); // and nothing sent
    expect(h.client.renderView().getMap("sessions").get("S1")).toBe(sessionText(RESPONSE_LATE));
    // The reconnect legs stay silent too — before catch-up nothing is
    // pending to resend, and the settled row is not resurrected. (An
    // acked write's obligation is PAID: re-asserting A against a newer
    // remote write would be resurrection, not correction. A B accepted
    // BEFORE its echo is the pending-row path — see the catch-up-gated
    // ghost witness — where the row genuinely stays owed.)
    h.socket.close();
    vi.advanceTimersByTime(500);
    h.socket.openSocket();
    expect(h.updateFrames().length).toBe(framesBefore);
    const late = new LoroDoc();
    late.import(h.server.export({ mode: "snapshot" }));
    late.getMap("sessions").set("S1", sessionText(RESPONSE_EARLY));
    late.commit();
    h.deliverPeer(late.export({ mode: "update" }));
    expect(h.updateFrames().length).toBe(framesBefore);
    expect(h.pending()).toEqual([]);
    expect(h.client.renderView().getMap("sessions").get("S1")).toBe(sessionText(RESPONSE_EARLY));
  });
});
