// Staging write-back lane (sessions task 4.1/4.2): optimistic writes live
// only in the staging fork; the relay echo is the commit ack; err-4
// discards staged ops; the timeout marks writes unsynced; the tip-move is
// authored when a tracked turn's response block arrives. Fake WebSocket +
// fake fetch throughout — the real server is not needed (sync.test.ts
// precedent).

import { LoroDoc } from "loro-crdt";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import {
  ERR_OPINION_SCHEMA,
  ERR_TURN_FAILURE,
  OPINION_PENDING_TIMEOUT_MS,
  SyncClient,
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
    // doc's newer state, so the frame carries only our ops.
    h.echo();
    expect(h.pending()).toEqual([]);
    expect(h.client.doc.getMap("sessions").get("S1")).toBe(SESSION_TEXT);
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
  const sessionText = (tip: string | null) =>
    `{"project":"","title":"s","tip":${tip === null ? "null" : JSON.stringify(tip)}}`;
  const RESPONSE_EARLY = "01RESPONSEEARLYAAAAAAAAAAA"; // 26 chars, E < L
  const RESPONSE_LATE = "01RESPONSELATEAAAAAAAAAAAA";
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
    // Review round: send B over gen 1; rewrite to A (B becomes a
    // supersession ghost, A sent, un-acked); the server dies WITHOUT
    // having accepted either — those bytes can never echo, yet the old
    // gate demanded coverage the dead server can never deliver, so the
    // row stranded forever (Retry restages A as a no-op against the
    // converged doc: `through === 0`, silent). Peer C carries A through
    // the restarted server: the doc converges to exactly the staged
    // text. A mark from a DEAD generation is decided once the new join
    // is live: the join's catch-up delivers everything the server ever
    // accepted, so an uncovered old mark means the bytes died.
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
    // Ghost gen1 < gen2: decided; doc text == staged text: settled.
    expect(h.pending()).toEqual([]);
    expect(h.client.renderView().getMap("sessions").get("S1")).toBe(sessionText(null));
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
    expect(h.pending()).toEqual([]);
    expect(h.client.renderView().getMap("sessions").get("S1")).toBe(sessionText(RESPONSE_LATE));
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
