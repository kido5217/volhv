// Sync module unit tests (task 7.2): D6 frame codec, err-code routing,
// fetch wiring, and the build-time version constant — all with fake
// transports, no network.

import { EphemeralStore, LoroDoc } from "loro-crdt";
import { describe, expect, test, vi } from "vitest";
import {
  ERR_TURN_FAILURE,
  ERR_VERSION_MISMATCH,
  LORO_VERSION,
  SyncClient,
  TAG_EPHEMERAL,
  TAG_ERR,
  TAG_HELLO,
  TAG_UPDATE,
  decodeErr,
  decodeFrame,
  encodeHello,
  SUBMIT_DEADLINE_MS,
  submitWithDeadline,
  type Deps,
  type SubmitResult,
} from "../src/sync";

const t = new TextEncoder();

function fakeSocket() {
  const ws = {
    binaryType: "",
    onopen: null as null | (() => void),
    onmessage: null as null | ((ev: { data: ArrayBuffer }) => void),
    onclose: null as null | (() => void),
    sent: [] as Uint8Array[],
    closed: false,
    send(data: Uint8Array) {
      this.sent.push(data);
    },
    close() {
      this.closed = true;
    },
  };
  return ws;
}

function harness(opts: { stale?: boolean } = {}) {
  const socket = fakeSocket();
  const calls: { url: string; init?: RequestInit }[] = [];
  let staleReason: string | null = null;
  let failurePrompt: string | null = null;
  let rejectedReason: string | null = null;
  let changes = 0;
  const deps: Deps = {
    fetch: async (input, init) => {
      calls.push({ url: String(input), init });
      if (String(input) === "/turn") {
        return new Response(JSON.stringify({ id: "P1" }), { status: 202 });
      }
      const body = JSON.stringify(
        String(input) === "/blocks"
          ? [
              {
                id: "B1",
                parent: null,
                kind: "prompt",
                payload: { text: "stored" },
                created: 1,
              },
            ]
          : { id: "B2", parent: "B1", kind: "response", payload: { text: "one" }, created: 2 },
      );
      return new Response(body, { status: 200 });
    },
    WebSocket: () => socket as unknown as WebSocket,
  };
  const client = new SyncClient(
    deps,
    {
      onChange: () => changes++,
      onStaleClient: (r) => (staleReason = r),
      onTurnFailure: (id) => (failurePrompt = id),
      onOpinionRejected: (r) => (rejectedReason = r),
    },
    "ws://test/ws",
  );
  return {
    client,
    socket,
    calls,
    get staleReason() {
      return staleReason;
    },
    get failurePrompt() {
      return failurePrompt;
    },
    get rejectedReason() {
      return rejectedReason;
    },
    get changes() {
      return changes;
    },
  };
}

describe("D6 wire codec", () => {
  test("hello payload layout", () => {
    const hello = encodeHello("1.19.1", t.encode("VV"));
    expect(hello[0]).toBe(6);
    expect(new TextDecoder().decode(hello.subarray(1, 7))).toBe("1.19.1");
    expect([...hello.subarray(7, 11)]).toEqual([0, 0, 0, 2]);
    expect(new TextDecoder().decode(hello.subarray(11))).toBe("VV");
  });
  test("tags split, err decodes", () => {
    expect(decodeFrame(new Uint8Array([TAG_UPDATE, 9, 9]).buffer).tag).toBe(TAG_UPDATE);
    const e = decodeErr(Uint8Array.from([ERR_TURN_FAILURE, ...t.encode("P1")]));
    expect(e.code).toBe(ERR_TURN_FAILURE);
    expect(e.reason).toBe("P1");
  });
  test("ephemeral tag exists", () => {
    expect(decodeFrame(new Uint8Array([TAG_EPHEMERAL]).buffer).tag).toBe(TAG_EPHEMERAL);
  });
});

describe("build-time version constant", () => {
  test("the pinned pair version is compiled in", () => {
    expect(LORO_VERSION).toBe("1.19.1");
  });
  test("the hello frame carries it", () => {
    const h = harness();
    h.client.start();
    h.socket.onopen!();
    const hello = h.socket.sent[0]!;
    expect(hello[0]).toBe(TAG_HELLO);
    expect(new TextDecoder().decode(hello.subarray(2, 8))).toBe(LORO_VERSION);
  });
});

describe("frame handling", () => {
  test("ephemeral frame grows the turn text", () => {
    const h = harness();
    h.client.start();
    // Real cross-store bytes: capture from a separate store exactly as a
    // peer/server would, then deliver as a tag-0x03 frame.
    const local = new EphemeralStore(60_000);
    const snapshot: Uint8Array[] = [];
    local.subscribeLocalUpdates((data) => snapshot.push(data));
    local.set("turn:P1", "hel");
    local.destroy();
    const h2 = harness();
    h2.client.start();
    h2.socket.onmessage!({
      data: Uint8Array.from([TAG_EPHEMERAL, ...snapshot[0]!]).buffer,
    });
    expect(h2.client.turnText("P1")).toBe("hel");
    expect(h2.client.activeTurns()).toEqual(["P1"]);
    expect(h2.changes).toBe(1);
  });

  test("expiry sweep arms on the first live key, repaints once at TTL loss, disarms", async () => {
    // The page gets NO notification when the ephemeral store drops a key
    // on TTL (the wasm binding has no event surface), so the streaming
    // card would freeze without the poll. Regression pin: the sweep's
    // start used to sit behind a `return` and never ran at all.
    // Real timers: expiry only fires from the store's own internal timer
    // (probed: faking Date/performance does not move it), so the client's
    // store is swapped for a 100 ms-TTL twin — same mechanics, short clock.
    const h = harness();
    (h.client as unknown as { eph: EphemeralStore }).eph = new EphemeralStore(100);
    h.client.start();
    const local = new EphemeralStore(60_000);
    const snapshot: Uint8Array[] = [];
    local.subscribeLocalUpdates((data) => snapshot.push(data));
    local.set("turn:P1", "half-streamed");
    local.destroy();
    h.socket.onmessage!({
      data: Uint8Array.from([TAG_EPHEMERAL, ...snapshot[0]!]).buffer,
    });
    expect(h.changes).toBe(1);
    const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
    await sleep(300); // TTL (100 ms) elapsed; sweep tick (1 s) has not fired
    expect(h.client.activeTurns()).toEqual([]);
    expect(h.changes).toBe(1); // nothing repaints on the expiry itself
    await sleep(1_200); // past the first sweep tick
    expect(h.changes).toBe(2); // the sweep repaints the dead card
    await sleep(1_500);
    expect(h.changes).toBe(2); // ...exactly once: the timer disarms
  });

  test("a normal clear frame disarms the sweep; only TTL loss leaves it armed", () => {
    // The sweep must not outlive its purpose: a clear frame already
    // repainted via the handler, so the poll has nothing left to detect.
    // (onChange fires either way — the disarm invariant is the timer.)
    // The store stamps entry timestamps from Date.now at set/delete,
    // and wall time — even with a pause — cannot guarantee a strictly
    // newer tombstone stamp (a clock step can move it backward; same
    // hazard doc.rs documents), so the test supplies a strictly
    // increasing clock for exactly the two stamping calls. The stub is
    // restored before the client applies the frames, and every entry
    // here carries a 60 s TTL, so TTL expiry math never sees the fake
    // stamps: the sweep's own keys() check runs on real time and real
    // empty-ness.
    const realNow = Date.now;
    let fake = realNow.call(Date);
    Date.now = () => ++fake;
    const h = harness();
    const local = new EphemeralStore(60_000);
    const snapshot: Uint8Array[] = [];
    local.subscribeLocalUpdates((data) => snapshot.push(data));
    local.set("turn:P1", "streamed");
    local.delete("turn:P1");
    Date.now = realNow;
    local.destroy();
    const timer = () => (h.client as unknown as { sweepTimer: unknown }).sweepTimer;
    h.client.start();
    h.socket.onmessage!({
      data: Uint8Array.from([TAG_EPHEMERAL, ...snapshot[0]!]).buffer,
    });
    expect(timer()).not.toBeNull(); // armed while the key is live
    h.socket.onmessage!({
      data: Uint8Array.from([TAG_EPHEMERAL, ...snapshot[1]!]).buffer,
    });
    expect(timer()).toBeNull(); // clear frame disarms: no poll survives the turn
  });

  test("concurrent fetchBlock reads for the same id share one request", async () => {
    const h = harness();
    await Promise.all([h.client.fetchBlock("B9"), h.client.fetchBlock("B9")]);
    expect(h.calls.filter((c) => c.url === "/blocks/B9").length).toBe(1);
    expect(h.client.blocks.has("B9")).toBe(true);
  });

  test("err code 3 marks the failed turn and clears its key", () => {
    const h = harness();
    h.client.start();
    h.client.eph.set("turn:P9", "partial");
    h.socket.onmessage!({
      data: Uint8Array.from([TAG_ERR, ERR_TURN_FAILURE, ...t.encode("P9")]).buffer,
    });
    expect(h.failurePrompt).toBe("P9");
    expect(h.client.failedTurns.has("P9").toString()).toBe("true");
    expect(h.client.turnText("P9")).toBeUndefined();
  });

  test("err code 3 before the prompt's order entry still surfaces the prompt", () => {
    const h = harness();
    h.client.start();
    const changesBefore = h.changes;
    // The race the browser smoke caught: code 3 lands before the join
    // catch-up carries the prompt's order entry — the failed card needs
    // the prompt registered in committed order or main.ts drops it.
    h.socket.onmessage!({
      data: Uint8Array.from([TAG_ERR, ERR_TURN_FAILURE, ...t.encode("PX")]).buffer,
    });
    expect(h.client.committedOrder()).toContain("PX");
    // And it must paint immediately: an onChange is fired even though no
    // Loro update moved the order list.
    expect(h.changes).toBeGreaterThan(changesBefore);
  });

  test("err code 1 stops reconnecting and reports stale client", () => {
    const h = harness();
    h.client.start();
    h.socket.onmessage!({
      data: Uint8Array.from([TAG_ERR, ERR_VERSION_MISMATCH, ...t.encode("server=2.0.0")]).buffer,
    });
    expect(h.staleReason).toContain("server=2.0.0");
    expect(h.socket.closed).toBe(true);
    // onclose must not schedule a reconnect:
    h.socket.onclose?.();
    expect(h.socket.closed).toBe(true);
  });

  test("doc update frame refreshes order and fetches missing content", async () => {
    const h = harness();
    h.client.start();
    // Build a doc update with the shape the server places: order list ids.
    const source = new LoroDoc();
    source.getMovableList<string>("order").push("B2");
    source.commit();
    const update = source.export({ mode: "update" });
    h.socket.onmessage!({
      data: Uint8Array.from([TAG_UPDATE, ...update]).buffer,
    });
    expect(h.client.committedOrder()).toEqual(["B2"]);
    // fetchBlock resolves on a later microtask turn than the frame handler.
    await new Promise((r) => setTimeout(r, 0));
    expect(h.calls.some((c) => c.url === "/blocks/B2")).toBe(true);
    expect(h.client.blocks.get("B2")?.payload.text).toBe("one");
  });
});

describe("read + submit wiring", () => {
  test("load() seeds the render order so history paints before catch-up", async () => {
    const h = harness();
    await h.client.load();
    // No WS frame ever arrived: the SQLite history order keeps the list
    // renderable while the doc stays empty (catch-up never landed, or the
    // upgrade never completes).
    expect(h.client.committedOrder()).toEqual(["B1"]);
    expect(h.client.blocks.get("B1")?.payload.text).toBe("stored");
  });
  test("load() fetches the history into the block cache", async () => {
    const h = harness();
    await h.client.load();
    expect(h.calls.some((c) => c.url === "/blocks" && !c.init)).toBe(true);
    expect(h.client.blocks.get("B1")?.payload.text).toBe("stored");
  });

  test("submit posts the D6 JSON shape", async () => {
    const h = harness();
    const r = await h.client.submit("hi", "B1");
    expect(r.ok).toBe(true);
    const call = h.calls.find((c) => c.url === "/turn")!;
    expect(call.init?.method).toBe("POST");
    // The server's CSRF gate rejects anything but an explicit json type;
    // a regression here silently breaks every browser submit.
    expect(String((call.init?.headers as Record<string, string>)?.["content-type"])).toBe(
      "application/json",
    );
    expect(JSON.parse(String(call.init?.body))).toEqual({ parent: "B1", text: "hi" });
    const root = await h.client.submit("hi", null);
    expect(root.ok).toBe(true);
    const rootCall = h.calls.filter((c) => c.url === "/turn")[1]!;
    expect(JSON.parse(String(rootCall.init?.body))).toEqual({ text: "hi" });
  });

  test("busy maps to a typed rejection", async () => {
    const h = harness();
    const client = new SyncClient(
      {
        fetch: async () => new Response('{"error":"a turn is already in flight"}', { status: 409 }),
        WebSocket: () => fakeSocket() as unknown as WebSocket,
      },
      {
        onChange: () => {},
        onStaleClient: () => {},
        onTurnFailure: () => {},
        onOpinionRejected: () => {},
      },
      "ws://test/ws",
    );
    const r = (await client.submit("x", null)) as Extract<
      SubmitResult,
      { ok: false }
    >;
    expect(r.ok).toBe(false);
    expect(r.kind).toBe("busy");
  });
});

describe("submit deadline", () => {
  test("a hung submit rejects at exactly the 30 s deadline", async () => {
    vi.useFakeTimers();
    try {
      const p = submitWithDeadline(() => new Promise<SubmitResult>(() => {}));
      const settled = vi.fn();
      p.catch(() => settled("rejected"));
      await vi.advanceTimersByTimeAsync(SUBMIT_DEADLINE_MS - 1);
      expect(settled).not.toHaveBeenCalled(); // not early
      await vi.advanceTimersByTimeAsync(1);
      await expect(p).rejects.toThrow(/submit-timeout/);
      expect(settled).toHaveBeenCalledWith("rejected");
    } finally {
      vi.useRealTimers();
    }
  });

  test("a resolved submit wins the race and the timer cannot bite after", async () => {
    vi.useFakeTimers();
    try {
      const later: { r?: SubmitResult } = {};
      const p = submitWithDeadline(async () => {
        await new Promise((r) => setTimeout(r, 10_000));
        return (later.r ??= { ok: true, id: "P1" });
      });
      await vi.advanceTimersByTimeAsync(10_000);
      await expect(p).resolves.toEqual({ ok: true, id: "P1" });
      // A settled submit stays settled far past the deadline, and the
      // timer is cleared at settlement instead of staying armed for the
      // rest of the deadline as a bare Promise.race would (race attaches
      // its own handlers to the timeout input, so its stray rejection
      // is suppressed — the leak there is the armed timer, not noise).
      // The listener below is belt-and-braces: nothing should reject.
      const unhandled = vi.fn();
      process.on("unhandledRejection", unhandled);
      try {
        await vi.advanceTimersByTimeAsync(SUBMIT_DEADLINE_MS * 3);
      } finally {
        process.off("unhandledRejection", unhandled);
      }
      expect(unhandled).not.toHaveBeenCalled();
    } finally {
      vi.useRealTimers();
    }
  });

  test("a submit that itself rejects propagates unchanged, timer cleared", async () => {
    vi.useFakeTimers();
    try {
      const p = submitWithDeadline(async () => {
        throw new Error("network down");
      });
      await expect(p).rejects.toThrow("network down");
      const unhandled = vi.fn();
      process.on("unhandledRejection", unhandled);
      try {
        await vi.advanceTimersByTimeAsync(SUBMIT_DEADLINE_MS * 2);
      } finally {
        process.off("unhandledRejection", unhandled);
      }
      expect(unhandled).not.toHaveBeenCalled();
    } finally {
      vi.useRealTimers();
    }
  });

  test("a synchronous throw rejects without ever arming the deadline", async () => {
    vi.useFakeTimers();
    try {
      const p = submitWithDeadline((() => {
        throw new Error("boom");
      }) as () => Promise<SubmitResult>);
      await expect(p).rejects.toThrow("boom");
      // The timer arms only after submit() returns, so nothing was left
      // running: advancing past the deadline changes no outcome and
      // surfaces no rejection.
      const unhandled = vi.fn();
      process.on("unhandledRejection", unhandled);
      try {
        await vi.advanceTimersByTimeAsync(SUBMIT_DEADLINE_MS * 2);
      } finally {
        process.off("unhandledRejection", unhandled);
      }
      expect(unhandled).not.toHaveBeenCalled();
    } finally {
      vi.useRealTimers();
    }
  });

  test("an explicit timeoutMs overrides the default deadline", async () => {
    vi.useFakeTimers();
    try {
      const p = submitWithDeadline(() => new Promise<SubmitResult>(() => {}), 5);
      const settled = vi.fn();
      p.catch(() => settled("rejected"));
      await vi.advanceTimersByTimeAsync(4);
      expect(settled).not.toHaveBeenCalled();
      await vi.advanceTimersByTimeAsync(1);
      await expect(p).rejects.toThrow(/submit-timeout/);
    } finally {
      vi.useRealTimers();
    }
  });
});
