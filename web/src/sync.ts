//! Client sync module — the single data-access seam between the page and
//! the volhv server (walking-skeleton design D6). Owns the Loro doc, the
//! EphemeralStore, the WS relay, and the block read surface. The page only
//! consumes this module; it never touches fetch/WebSocket/Loro directly.

import { EphemeralStore, LoroDoc } from "loro-crdt";

/** Baked at build time from package.json (vite.config define). */
declare const __LORO_VERSION__: string;
export const LORO_VERSION: string = __LORO_VERSION__;

/** D6 frame tags. */
export const TAG_HELLO = 0x01;
export const TAG_UPDATE = 0x02;
export const TAG_EPHEMERAL = 0x03;
export const TAG_ERR = 0x04;
export const ERR_VERSION_MISMATCH = 1;
export const ERR_PROTOCOL = 2;
export const ERR_TURN_FAILURE = 3;

export interface Block {
  id: string;
  parent: string | null;
  kind: string;
  payload: { text?: string } & Record<string, unknown>;
  created: number;
}

export interface Deps {
  fetch: typeof fetch;
  WebSocket: (url: string) => WebSocket;
}

export interface SyncHandlers {
  /** Any visible state changed (new frame applied) — re-render. */
  onChange: () => void;
  /** Code 1: server rejects our CRDT version — stale build banner. */
  onStaleClient: (serverReason: string) => void;
  /** Code 3: the named prompt's turn died — failed state for that card. */
  onTurnFailure: (promptId: string) => void;
}

/** D6 hello payload: u8 ver_len + UTF-8 version + u32be vv_len + vv bytes. */
export function encodeHello(version: string, vv: Uint8Array): Uint8Array {
  const ver = new TextEncoder().encode(version);
  if (ver.length > 255) throw new Error("version string too long");
  const out = new Uint8Array(1 + ver.length + 4 + vv.length);
  out[0] = ver.length;
  out.set(ver, 1);
  const vvLen = vv.length;
  out[1 + ver.length] = (vvLen >>> 24) & 0xff;
  out[1 + ver.length + 1] = (vvLen >>> 16) & 0xff;
  out[1 + ver.length + 2] = (vvLen >>> 8) & 0xff;
  out[1 + ver.length + 3] = vvLen & 0xff;
  out.set(vv, 1 + ver.length + 4);
  return out;
}

export interface Frame {
  tag: number;
  body: Uint8Array;
}

/** Split one binary WS message into (tag, body). */
export function decodeFrame(data: ArrayBuffer): Frame {
  const bytes = new Uint8Array(data);
  if (bytes.length === 0) return { tag: -1, body: new Uint8Array() };
  return { tag: bytes[0], body: bytes.subarray(1) };
}

/** Decode an err frame body: u8 code + UTF-8 reason. */
export function decodeErr(body: Uint8Array): { code: number; reason: string } {
  return {
    code: body[0] ?? 0,
    reason: new TextDecoder().decode(body.subarray(1)),
  };
}

/** The ephemeral wire key for an in-flight turn (server naming D6). */
export const turnKey = (promptId: string) => `turn:${promptId}`;
export const turnPromptId = (key: string) => key.slice("turn:".length);

export type SubmitResult =
  | { ok: true; id: string }
  | { ok: false; kind: "busy" | "invalid" | "unknown-parent" | "error"; detail: string };

export class SyncClient {
  readonly doc = new LoroDoc();
  // 60 s TTL matches the server's turn keys (design D2).
  readonly eph = new EphemeralStore(60_000);
  readonly blocks = new Map<string, Block>();
  private pendingFetches = new Map<string, Promise<void>>();
  /** Prompt ids whose turn died with a code-3 notification. */
  readonly failedTurns = new Set<string>();
  private ws: WebSocket | null = null;
  private order: string[] = [];
  // loro-crdt 1.19.1 exposes NO event surface for the ephemeral store
  // (EphemeralStoreWasm in web/node_modules/loro-crdt/browser/loro_wasm.d.ts
  // has no subscribe of any kind), so the TTL sweep's key removals cannot
  // be pushed to the page. If the server dies mid-turn the streaming card
  // would otherwise freeze past its key's expiry with nothing to repaint.
  // The poll below is the stand-in for the missing notification.
  private hadLiveEphemeral = false;
  private sweepTimer: ReturnType<typeof setInterval> | null = null;

  constructor(
    private deps: Deps,
    private handlers: SyncHandlers,
    private url = sameOriginWsUrl(),
  ) {}

  /** Committed trunk order straight from Loro (the placement opinion). */
  committedOrder(): string[] {
    return [...this.order];
  }

  /** Cumulative text streamed so far for an in-flight prompt, if any. */
  turnText(promptId: string): string | undefined {
    const value = this.eph.get(turnKey(promptId)) as string | undefined;
    return typeof value === "string" ? value : undefined;
  }

  /** All in-flight turn ids currently growing on the ephemeral channel. */
  activeTurns(): string[] {
    return this.eph
      .keys()
      .filter((k) => k.startsWith("turn:"))
      .map(turnPromptId);
  }

  /** Connect, version-gated handshake, then keep the state converged. */
  start(): void {
    const ws = this.deps.WebSocket(this.url);
    ws.binaryType = "arraybuffer";
    ws.onopen = () => {
      const vv = this.doc.frontiersToVV(this.doc.frontiers());
      const payload = encodeHello(LORO_VERSION, vv.encode());
      const hello = new Uint8Array(1 + payload.length);
      hello[0] = TAG_HELLO;
      hello.set(payload, 1);
      ws.send(hello);
    };
    ws.onmessage = (ev) => this.onFrame(ev.data as ArrayBuffer);
    ws.onclose = () => {
      this.ws = null;
      // Skeleton-grade reconnect: retry shortly (replicas are disposable).
      setTimeout(() => this.start(), 500);
    };
    this.ws = ws;
  }

  private onFrame(data: ArrayBuffer): void {
    const { tag, body } = decodeFrame(data);
    switch (tag) {
      case TAG_UPDATE:
        this.doc.import(body.slice());
        this.refreshOrder();
        this.handlers.onChange();
        break;
      case TAG_EPHEMERAL:
        this.eph.apply(body.slice());
        this.hadLiveEphemeral = this.eph.keys().length > 0;
        if (this.hadLiveEphemeral) this.startExpirySweep();
        else this.stopExpirySweep();
        this.handlers.onChange();
        break;
      case TAG_ERR: {
        const err = decodeErr(body);
        if (err.code === ERR_VERSION_MISMATCH) {
          // Do not reconnect into the same wall: the build is stale.
          if (this.ws) this.ws.onclose = null;
          this.ws?.close();
          this.ws = null;
          this.handlers.onStaleClient(err.reason);
        } else if (err.code === ERR_TURN_FAILURE) {
          this.failedTurns.add(err.reason);
          this.eph.delete(turnKey(err.reason));
          if (!this.order.includes(err.reason)) {
            // A failure frame can land before the join catch-up carries the
            // prompt's order entry; register it now (the committed order
            // list accepts it idempotently later) so main.ts can render
            // the failed card right under its prompt card.
            this.order.push(err.reason);
            if (!this.blocks.has(err.reason)) void this.fetchBlock(err.reason);
          }
          this.handlers.onTurnFailure(err.reason);
          // A code 3 with no order change must still paint (the failed
          // card lives under the prompt card): notify explicitly.
          this.handlers.onChange();
        }
        // Code 2 (protocol) targets a misbehaving connection; the server
        // closes right after — the plain reconnect path covers it.
        break;
      }
      default:
      // Unknown tag: ignore (forward-compatible).
    }
  }

  private refreshOrder(): void {
    // The doc's movable list is authoritative whenever it carries
    // anything. While the doc is still empty — before the WS catch-up
    // lands, or if the upgrade never completes — the order seeded by
    // load() (SQLite history order, the same trunk sequence) keeps the
    // committed list renderable instead of blank.
    const docOrder = this.doc
      .getMovableList<string>("order")
      .toArray()
      .map(String);
    if (docOrder.length > 0) this.order = docOrder;
    // Pull committed content for ids we do not have yet (read surface is
    // SQLite, never the sync stream — D6).
    for (const id of this.order) {
      if (!this.blocks.has(id)) void this.fetchBlock(id);
    }
  }

  /** `GET /blocks` on load: the whole committed history, order included. */
  /**
   * Arm the expiry sweep on the first live ephemeral key; see the
   * `hadLiveEphemeral` field. Idempotent; disarming happens on either
   * repaint path — TTL loss inside the sweep, a normal clear frame in
   * the handler — so a page with no live turns holds no timer.
   */
  private startExpirySweep(): void {
    if (this.sweepTimer !== null) return;
    this.sweepTimer = setInterval(() => {
      if (this.hadLiveEphemeral && this.eph.keys().length === 0) {
        this.hadLiveEphemeral = false;
        this.stopExpirySweep();
        this.handlers.onChange();
      }
    }, 1000);
  }

  private stopExpirySweep(): void {
    if (this.sweepTimer !== null) {
      clearInterval(this.sweepTimer);
      this.sweepTimer = null;
    }
  }

  async load(): Promise<void> {
    const res = await this.deps.fetch("/blocks");
    if (!res.ok) throw new Error(`GET /blocks -> ${res.status}`);
    const list = (await res.json()) as Block[];
    for (const block of list) this.blocks.set(block.id, block);
    // The HTTP list is the content source; the doc's order (WS catch-up)
    // is the authoritative sequence. Seed the render order with the SQLite
    // history order here so the committed list paints before any catch-up
    // frame lands — refreshOrder() replaces the seed as soon as the doc
    // carries an order of its own.
    this.order = list.map((b) => b.id);
    this.refreshOrder();
    this.handlers.onChange();
  }

  /**
   * Best-effort block read with a small bounded retry. Callers
   * fire-and-forget (`void this.fetchBlock(id)`), so this must never
   * reject, and a transient 5xx or transport blip must not leave the
   * block uncached until the next unrelated doc update. Concurrent
   * requests for the same id join the in-flight read instead of
   * stacking parallel retry loops onto one blip.
   */
  fetchBlock(id: string): Promise<void> {
    if (this.blocks.has(id)) return Promise.resolve();
    const running = this.pendingFetches.get(id);
    if (running) return running;
    const read = this.fetchBlockNow(id).finally(() => this.pendingFetches.delete(id));
    this.pendingFetches.set(id, read);
    return read;
  }

  private async fetchBlockNow(id: string): Promise<void> {
    for (let attempt = 0; attempt < 4; attempt++) {
      if (attempt > 0) await this.retryWait(attempt);
      try {
        const res = await this.deps.fetch(`/blocks/${id}`);
        if (res.ok) {
          this.blocks.set(id, (await res.json()) as Block);
          this.handlers.onChange();
          return;
        }
        // A genuine 404 is not a transient state — no retry can fix it.
        if (res.status === 404) return;
      } catch {
        // transport blip: fall through to the retry
      }
    }
    // Quiet give-up: refreshOrder on the next doc update retries.
  }

  private retryWait(attempt: number): Promise<void> {
    return new Promise((resolve) => setTimeout(resolve, 250 * attempt));
  }

  /** `POST /turn` with the D6 JSON shape; every rejection is surfaced. */
  async submit(text: string, parent: string | null): Promise<SubmitResult> {
    let res: Response;
    try {
      res = await this.deps.fetch("/turn", {
        method: "POST",
        // The server's CSRF gate requires application/json explicitly:
        // a string body would otherwise default to text/plain and 400.
        headers: { "content-type": "application/json" },
        body: JSON.stringify(parent === null ? { text } : { parent, text }),
      });
    } catch (e) {
      return { ok: false, kind: "error", detail: String(e) };
    }
    if (res.status === 202) {
      try {
        const v = (await res.json()) as { id: string };
        return { ok: true, id: v.id };
      } catch (e) {
        // The server ACCEPTED (the turn may well be running): report the
        // unreadable body as an error but never tempt a resend.
        return { ok: false, kind: "error", detail: `accepted, unreadable: ${String(e)}` };
      }
    }
    let body = "";
    try {
      body = await res.text();
    } catch {
      // Body-less failure: the status alone still classifies below.
    }
    if (res.status === 409) return { ok: false, kind: "busy", detail: body };
    if (res.status === 404) return { ok: false, kind: "unknown-parent", detail: body };
    if (res.status === 400) return { ok: false, kind: "invalid", detail: body };
    return { ok: false, kind: "error", detail: `${res.status} ${body}` };
  }
}

function sameOriginWsUrl(): string {
  const proto = location.protocol === "https:" ? "wss:" : "ws:";
  return `${proto}//${location.host}/ws`;
}

/** Whole-submit deadline (headers AND body): a hung request must not
 * pin the one-submit-in-flight guard forever. */
export const SUBMIT_DEADLINE_MS = 30_000;

/**
 * Run a submit with a hard deadline. On expiry the promise rejects with
 * a `submit-timeout` Error — the caller must NOT auto-resend (the turn
 * may already be accepted server-side). Unlike a bare `Promise.race`,
 * the timer is cleared once the submit settles, so nothing stays armed
 * past the outcome (a bare race leaves its timeout timer running for
 * the full deadline after the submit wins). The timer arms only after
 * `submit()` returns, so even a synchronous throw cannot leak one.
 */
export function submitWithDeadline(
  submit: () => Promise<SubmitResult>,
  timeoutMs: number = SUBMIT_DEADLINE_MS,
): Promise<SubmitResult> {
  return new Promise<SubmitResult>((resolve, reject) => {
    let started: Promise<SubmitResult>;
    try {
      started = submit();
    } catch (e) {
      reject(e as Error); // never armed the timer — nothing to clear
      return;
    }
    const timer = setTimeout(
      () => reject(new Error("submit-timeout")),
      timeoutMs,
    );
    started.then(
      (r) => {
        clearTimeout(timer);
        resolve(r);
      },
      (e) => {
        clearTimeout(timer);
        reject(e);
      },
    );
  });
}
