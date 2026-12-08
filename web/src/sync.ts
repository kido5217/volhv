//! Client sync module — the single data-access seam between the page and
//! the volhv server (walking-skeleton design D6). Owns the Loro doc, the
//! EphemeralStore, the WS relay, and the block read surface. The page only
//! consumes this module; it never touches fetch/WebSocket/Loro directly.

import { EphemeralStore, LoroDoc, type PeerID } from "loro-crdt";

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
/** 4 = opinion-schema-violation: the frame failed the server's entry
 * gate; the connection stays open and the client discards its staged ops. */
export const ERR_OPINION_SCHEMA = 4;

/** Pending opinion write past this age renders "unsynced" (design D4). */
export const OPINION_PENDING_TIMEOUT_MS = 10_000;

/**
 * Quiet window for supersession ghosts after a generation's catch-up
 * lands (round-10, thread 67356). A dead-generation ghost was NOT
 * proven dead by a missing catch-up: the server's per-connection
 * reader serializes gate tasks, so a frame can sit UNREAD in a
 * half-closed socket's buffer when the next join's snapshot exports —
 * the join's drain only covers frames already ADMITTED (server-side
 * `opinion_arrived`), never unread ones. Such bytes can still land
 * LATER as a live update. The grace window bounds the decision: the
 * old reader's admission follows its buffer order within one gate
 * task of transport-death detection, so a covered-unchanged ghost
 * past the window is lost with overwhelming probability. The residual
 * (a reader stalled past the window) is documented in
 * `ghostsSettled`; the common case is proven: a ghost that DOES land
 * flips the doc while the gated row is still pending, and the refork
 * restage is causally AFTER the late bytes — a re-write that always
 * wins (no LWW coin flip). When the window expires over a row whose
 * only remaining proof was the presumption itself, the row surfaces
 * **unsynced** (design D4) rather than closing silently — the late-
 * landing residual is then a visible, retryable state, never a silent
 * overwrite (round-12, thread 4828309073).
 */
export const GHOST_GRACE_MS = 5_000;

/** The four client-writable containers pair by kind (design D1). */
export type OpinionKind = "projects" | "sessions";

/**
 * One optimistic opinion write held in the staging replica until the
 * relay echo acks it. `sent` records every send attempt as the staging
 * doc's peer id plus that peer's counter at send time: the write is
 * committed once the syncing doc's version vector covers one of them.
 */
/** One supersession ghost: a superseded send's watermark + obligation. */
export type GhostRecord = {
  peer: PeerID;
  through: number;
  gen: number;
  text: string;
  orderInsert: boolean;
  /**
   * Epoch-ms from which an uncovered stale-generation ghost may be
   * presumed lost; stamped when the live generation's catch-up
   * imports (round-10, thread 67356 — see `GHOST_GRACE_MS`).
   */
  decideAt?: number;
};

export interface PendingOpinion {
  key: string;
  kind: OpinionKind;
  id: string;
  /** Staged entry JSON text (the map value the server must receive). */
  text: string;
  /** Create writes also place the id in the kind's order list. */
  orderInsert: boolean;
  /** Date.now of the first send — the timeout anchor. */
  firstSent: number;
  state: "pending" | "unsynced";
  /**
   * Send watermarks: which staging-peer counter each send attempt
   * carried, and the connection GENERATION that carried it — a mark
   * from a dead generation can never echo (the server either accepted
   * those bytes — then the next join's catch-up covers the mark — or
   * it never received them), which is what makes supersession ghosts
   * decidable after a reconnect.
   */
  sent: { peer: PeerID; through: number; gen: number }[];
  /**
   * The staging peer and its fork-local counter right after THIS row's
   * own ops were applied last (applyStaged). sendStaged stamps a send
   * record only when this position sits above the export floor — i.e.
   * the frame really carries an op for this row.
   */
  stagedPeer?: PeerID;
  stagedThrough?: number;
  /**
   * The staging-peer counter right BEFORE this row's own ops were last
   * applied. `stagedThrough > stagedFrom` proves the row CONTRIBUTED an
   * op to the fork — the stamp pass only acks contributions, so a
   * no-op restage that merely inherits an earlier row's counter is
   * never cleared by that row's echo.
   */
  stagedFrom?: number;
  /**
   * The ORDER PUSH op's position (fork peer + counter; the push is the
   * row's last applied op where it was authored). The stamp pass
   * attaches it to a frame only when THAT frame really carries the push
   * (same fork, counter inside the span); from then on it is the push's
   * OWN in-flight evidence — preserved across entry-only send
   * replacements and text rewrites — until the doc covers it. While
   * uncovered and decidable-incoming, the push stays gated: it can
   * still land.
   */
  pushOp?: { peer: PeerID; through: number };
  pushThrough?: { peer: PeerID; through: number; gen: number };
  /**
   * The row's latest un-acked send ATTEMPT on a staging fork. A frame
   * exported from a fork carries EVERY op the fork holds above the
   * doc's floor — attribution decides who gets ACKED, but every send
   * while this row was un-acked delivered (or attempted) its bytes too.
   * A content-only settle must wait for this span to be covered: the
   * doc may match the row while the SERVER still does not (the server
   * holds a superseded value whose bytes echoed instead).
   */
  activeAttempt?: { peer: PeerID; through: number; gen: number };
  /**
   * Set by Retry on a row whose previous state was `unsynced` (round-15,
   * thread 4831481147): the retry flipped the state to `pending`, which
   * alone would drop the unsynced hold — and when the staged content
   * matches the doc the retry sends NO bytes, so no new evidence exists
   * to earn a close. The hold survives until a send on the live
   * generation restamps `activeAttempt` with real bytes for this row.
   */
  retryHeld?: boolean;
  /** Fork-local counter of `activeAttempt`'s last span end. */
  attemptCounter?: number;
  /** The fork `attemptCounter` counts within. A send whose attempt lives
   * on a DIFFERENT fork has a FOREIGN counter space: the new fork's
   * contribution must stamp even at a lower raw counter (round-8: the
   * old fork's higher attemptCounter vetoed the correction's watermark
   * forever). */
  attemptFork?: unknown;
  /** The staging fork `stagedPeer`/`stagedFrom`/`stagedThrough` refer to. */
  stagedFork?: unknown;
}

/** Shape of GET /debug/context?parent=<id> (design D6). */
export interface ContextPreview {
  parent: string | null;
  truncated: { applied: boolean; dropped: number | null };
  messages: { role: string; content: string }[];
}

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
  /** Code 4: an opinion write failed the server's schema gate; the
   * staged ops have been discarded and the page shows the reason. */
  onOpinionRejected: (reason: string) => void;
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
  /**
   * Staging replica (design D4): a fork of the syncing doc that carries
   * every un-acked optimistic opinion write. Its ops NEVER enter `doc`
   * directly — Loro ops form a causal chain, so a compensating delete
   * in the syncing doc would hang every later local op behind the
   * rejected op the server never imported. The syncing doc therefore
   * never contains an unaccepted opinion op, and rejection costs no
   * compensation: the staged ops simply stop existing with the fork.
   */
  private staging = this.doc.fork();
  private pending = new Map<string, PendingOpinion>();
  private pendingSweepTimer: ReturnType<typeof setInterval> | null = null;
  /** prompt id → session id for turns whose tip-move is owed (D5). */
  private tipMoves = new Map<string, string>();
  /**
   * Per-key supersession ghosts: send watermarks of content a rewrite
   * replaced before its echo landed. A no-op settle (syncedInDoc) must
   * not fire while ghosts stay uncovered — those bytes may still reach
   * the server and echo back LATER, overwriting the rewrite the ghost
   * was carried from (A synced → B sent, socket dies → rewrite back to
   * A: A equals the doc, but the server may hold B).
   */
  private ghosts = new Map<string, GhostRecord[]>();
  /** A settle converted a close to the unsynced state (notify once). */
  private stateDirty = false;
  /**
   * Connection generation, bumped on every `start()`. Send marks stamp
   * it; ghosts older than the live generation are decided once this
   * generation's catch-up landed PLUS the ghost quiet window (see
   * `ghostsSettled` and `GHOST_GRACE_MS`). Marks still at the live
   * generation are in flight and stay gated.
   */
  private connGen = 0;
  /**
   * True from `start()` until the first inbound frame of this
   * generation lands. While set, a previous generation's watermarks are
   * NOT yet decided: only the join's catch-up import proves those bytes
   * were never accepted (coverage decides the ones that were).
   */
  private catchupPending = true;

  constructor(
    private deps: Deps,
    private handlers: SyncHandlers,
    private url = sameOriginWsUrl(),
  ) {}

  /** Committed trunk order straight from Loro (the placement opinion). */
  committedOrder(): string[] {
    return [...this.order];
  }

  /**
   * The document the page renders: the syncing doc merged with the
   * staging overlay, so optimistic entries appear immediately (behind
   * pending markers) and a staged entry already synced renders exactly
   * once — the map holds one value per key.
   */
  renderView(): LoroDoc {
    return this.staging;
  }

  /**
   * Stage an optimistic opinion entry write: apply to the staging fork
   * ONLY, track it as pending, and send the staging delta as a 0x02
   * frame. `create` additionally places the id in the kind's order list.
   */
  stageOpinion(
    kind: OpinionKind,
    id: string,
    text: string,
    opts: { create?: boolean } = {},
  ): void {
    const key = `${kind}:${id}`;
    const prev = this.pending.get(key);
    const orderInsert = opts.create === true || prev?.orderInsert === true;
    // Ack records survive a rewrite ONLY when the obligation is
    // unchanged. Records prove a send whose echo could still land; an
    // echo of an EARLIER text/order state must not clear the rewrite —
    // that would silently drop the rewrite from reconnect resends. Reset
    // the records whenever text or order obligation changes; the rewrite
    // earns its own send watermark now. A rewrite that RESTORES the
    // superseded obligation ghosts the old marks too (round-10, thread
    // 69246): the reused record carries only the NEWEST send, so without
    // a ghost nothing gates the no-op settle against the earlier
    // still-in-flight send (B sent → rewrite back to A → A equals the
    // doc → no-op settle while B's bytes may still land).
    const sameObligation =
      prev !== undefined && prev.text === text && prev.orderInsert === orderInsert;
    if (prev !== undefined && prev.sent.length > 0) {
      // A rewrite drops prev's records (an old echo must not clear it),
      // but un-acked ones still owe: their bytes can land and echo after
      // this rewrite settles against the doc. Carry them as a ghost until
      // the doc proves coverage.
      const g = this.ghosts.get(key) ?? [];
      // Ghosts carry the SUPERSEDED obligation, not just the mark: an
      // echo that lands the rewriting row's own text/order makes the
      // ghost moot regardless of its watermark (LWW — the ghost's ops
      // are causally earlier than the rewrite that replaced them).
      this.ghosts.set(
        key,
        g.concat(
          prev.sent.map((r) => ({ ...r, text: prev.text, orderInsert: prev.orderInsert })),
        ),
      );
    }
    const write: PendingOpinion = {
      key,
      kind,
      id,
      text,
      // A create's order insert stays owed until it lands: a follow-up
      // rewrite of the same entity must not silently drop it.
      orderInsert,
      firstSent: prev?.firstSent ?? Date.now(),
      state: "pending",
      sent: sameObligation ? prev.sent : [],
      // Push evidence survives every rewrite (round-8 2742): it proves
      // the PLACEMENT's bytes are in flight, and no text rewrite can
      // retire them — only doc coverage or a dead generation does. A
      // rewrite that dropped it left sendInFlight consulting only the
      // reset `sent`, so a re-fork replay re-issued the order push and
      // the server folded a DUPLICATE placement (measured: 2).
      pushThrough: prev?.pushThrough,
    };
    this.pending.set(key, write);
    this.applyStaged(write);
    this.staging.commit();
    this.sendStaged();
    // A no-op write (identical text, id already placed) exports nothing
    // and is acked by definition — settle now so its marker does not sit
    // pending until the next unrelated inbound frame.
    this.settlePending(false);
    if (this.pending.size > 0) this.startPendingSweep();
    this.handlers.onChange();
  }

  retryOpinions(keys?: string[]): void {
    for (const write of this.pending.values()) {
      if (keys !== undefined && !keys.includes(write.key)) continue;
      // Round-15 (thread 4831481147): an unsynced row's bytes are
      // UNRESOLVED — grace presumed them lost, or the timeout never saw
      // an ack. Flipping the state to "pending" removes the unsynced
      // hold, and if the staged content matches the doc this retry
      // sends nothing: settlePending would then close the row on the
      // undecided dead attempt before late bytes can land (the exact
      // silent strand the unsynced state exists to prevent). Arm the
      // hold; a live-generation send carrying real bytes for THIS row
      // clears it in sendStaged.
      if (write.state === "unsynced") write.retryHeld = true;
      write.state = "pending";
      write.firstSent = Date.now();
      // Send evidence is NOT cleared here. When the socket is down a
      // retry sends NOTHING, and dropping the watermark then would strand
      // an accepted-never-echoed write: a later rewrite would settle
      // against the doc with no correction pending, and a reconnect's
      // catch-up would leave the server's newer content in place silently
      // (round-8). Records are retired exactly when the stamp replacement
      // in sendStaged attaches NEW bytes for THAT row.
    }
    this.sendStaged();
    // A retry while the socket is down settles nothing but repaints the
    // states; the sweep keeps the unsynced clock honest either way.
    this.settlePending(false);
    this.handlers.onChange();
  }

  /**
   * User discard: end client tracking of a write. If the server had
   * already accepted the frame whose echo never arrived, the entry will
   * still show up synced later — CRDT reality; the discard cannot
   * un-send bytes and needs no un-stage beyond the re-fork.
   */
  discardOpinion(key: string): void {
    this.ghosts.delete(key);
    if (!this.pending.delete(key)) return;
    this.staging = this.doc.fork();
    this.restageAll();
    if (this.pending.size === 0) this.stopPendingSweep();
    this.handlers.onChange();
  }

  pendingOpinions(): PendingOpinion[] {
    return [...this.pending.values()];
  }

  private applyStaged(write: PendingOpinion): void {
    // Floor BEFORE any mutation of this call: the contribution proof
    // compares the fork's own-peer counter around THIS row's ops.
    const peer0 = this.staging.peerIdStr;
    const floor =
      this.staging.frontiersToVV(this.staging.frontiers()).get(peer0) ?? 0;
    // A set of the value the fork already holds records no op (Loro
    // no-ops equal sets), so re-staging after a re-fork stays byte-cheap
    // for entries whose text did not change.
    this.staging.getMap(write.kind).set(write.id, write.text);
    let pushed = false;
    if (write.orderInsert && !this.sendInFlight(write)) {
      // A create's order push is SKIPPED while its first send is still
      // decidable-incoming: a re-fork replay (triggered by an unrelated
      // ack) would otherwise re-push the same id under the fresh fork's
      // peer, and the server counts every position against the
      // order-length cap even though the inspector hides duplicates.
      // Once the send is proven dead (generation aged out, catch-up
      // imported, id still absent) the next restage re-pushes.
      const list = this.staging.getMovableList<string>(
        write.kind === "projects" ? "projects_order" : "sessions_order",
      );
      pushed = !list.toArray().map(String).includes(write.id);
      if (pushed) list.push(write.id);
    }
    // Remember WHERE this row sits on the current fork: the counter
    // right after its own ops, over the floor captured above.
    // sendStaged stamps ONLY rows the exported frame actually carries.
    const peer = peer0;
    write.stagedFork = this.staging;
    write.stagedPeer = peer;
    write.stagedFrom = floor;
    const after = this.staging.frontiersToVV(this.staging.frontiers());
    write.stagedThrough = after.get(peer) ?? 0;
    if (pushed) write.pushOp = { peer, through: write.stagedThrough };
  }

  /** Could one of this row's sends still echo? Current generation, or a
   * previous one whose catch-up has not imported yet. */
  private sendInFlight(write: PendingOpinion): boolean {
    const vv = this.doc.frontiersToVV(this.doc.frontiers());
    const live = (s: { peer: PeerID; through: number; gen: number }) =>
      (vv.get(s.peer) ?? 0) < s.through && (s.gen === this.connGen || this.catchupPending);
    // The order push carries its OWN in-flight evidence: it survives
    // entry-only send replacements and text rewrites, so a create whose
    // placement frame can still land is never re-pushed even while the
    // row's entry records have moved on (ghosted or restamped).
    return (write.pushThrough !== undefined && live(write.pushThrough)) || write.sent.some(live);
  }

  private restageAll(): void {
    if (this.pending.size === 0) return;
    for (const write of this.pending.values()) this.applyStaged(write);
    this.staging.commit();
  }

  private sendStaged(): void {
    // OPEN only: a native socket still CONNECTING throws
    // InvalidStateError on send, and a stage during connect must not
    // skip the sweep/notify that follow this call. onopen re-sends the
    // pending writes (behind hello), so a deferred write loses nothing.
    if (this.ws === null || this.ws.readyState !== WebSocket.OPEN || this.pending.size === 0)
      return;
    // Dependencies are always satisfied at the server: the export
    // starts at the version vector of what the syncing doc already has
    // (the repo vv idiom) — the server holds at least that state.
    const from = this.doc.frontiersToVV(this.doc.frontiers());
    const update = this.staging.export({ mode: "update", from });
    const vv = this.staging.frontiersToVV(this.staging.frontiers());
    const peer = this.staging.peerIdStr;
    const through = vv.get(peer) ?? 0;
    // A VV value of 0 means the fork's peer carries NO op: the export is
    // empty (every restaged write was an equal-value no-op on this fork),
    // nothing leaves the client, and recording the watermark would record
    // a trivially-covered {peer, 0} — settlePending would clear the row
    // and its supersession ghosts as "acked" while genuinely un-acked
    // bytes of an earlier send are still in flight. Skip: the row keeps
    // its real watermark (or none) and settles on true coverage.
    if (through === 0) return;
    // Stamp ONLY rows whose own ops ride THIS frame: the row's staged
    // counter must sit above the export floor (the doc's VV) — ops
    // between floor and frame are exactly what the server will see.
    // An unrelated row keeps its earlier evidence: another write's echo
    // must never ack it (an ack is a claim about the bytes that left,
    // per row, not per socket).
    const docPeerFloor = from.get(peer) ?? 0;
    for (const write of this.pending.values()) {
      const t = write.stagedThrough ?? 0;
      // CONTRIBUTION proof: the row's counter must advance across its
      // own ops AND sit inside the frame's span. A no-op restage
      // inherits the fork's counter unchanged (`t === stagedFrom`) —
      // stamping it would ack the row off another row's echo, the
      // exact hole when a ghost-gated row restages after an unrelated
      // row's op. (Ghost marks inside the span are NOT a guard: a
      // same-fork export physically carries those bytes — covering
      // them by this frame is honest delivery, not inheritance.)
      if (write.stagedPeer !== peer || t <= docPeerFloor || t > through) continue;
      // Same-fork test is BY FORK IDENTITY: re-forks assign fresh
      // random peers, so counters only mean anything within their own
      // fork. On the SAME fork a row's contribution is stamped once (a
      // later superset frame must not re-stamp it — `t >
      // attemptCounter`). After a re-fork the counters live in a
      // FOREIGN space: the restaged ops ARE the owed bytes again, so a
      // fresh-fork contribution always stamps. Comparing a new fork's
      // `t` against the old fork's attemptCounter silently dropped a
      // correction's watermark — the accepted correction could then
      // never ack by coverage and the row sat pending until the next
      // generation aged the dead mark out (round-8).
      const sameFork = write.stagedFork === this.staging;
      // After a re-fork, migration re-stamping is sound only while the
      // row's content is still MISSING from the doc: the restaged ops
      // ARE the owed bytes again. If a concurrent update already moved
      // the doc to this row's content, the equal-value re-write is NOT
      // the owed bytes — echoing it would fake-ack the row off the
      // concurrent author's fold (and overwrite the real send's
      // evidence with a span that never carried it). The old send stays
      // in flight on the dead fork until generation/catch-up decides it
      // (strand posture: bytes decide, never intent).
      const migrates =
        write.attemptFork !== this.staging && !this.syncedInDoc(write);
      if (t > (write.stagedFrom ?? 0) && (migrates || t > (write.attemptCounter ?? 0))) {
        // The row contributed an op to this frame: stamp its own
        // evidence. On a foreign fork with content still owed, an
        // uncovered attempt MIGRATES with the restaged ops.
        write.sent = [{ peer, through: t, gen: this.connGen }];
        write.attemptCounter =
          write.attemptFork === this.staging
            ? Math.max(t, write.attemptCounter ?? 0)
            : t;
        write.attemptFork = this.staging;
        write.activeAttempt = { peer, through: t, gen: this.connGen };
        // Round-15: a live send carrying REAL ops for this row is new
        // evidence — the retry hold retires; the attempt decides
        // itself. sendStaged is OPEN-only and stamps the current
        // generation, so reaching here proves bytes went out now.
        write.retryHeld = undefined;
      } else if (
        sameFork &&
        write.attemptFork === this.staging &&
        write.attemptCounter !== undefined &&
        write.activeAttempt !== undefined &&
        write.activeAttempt.gen === this.connGen &&
        !this.docCovered(write.activeAttempt)
      ) {
        // Attempt-span bookkeeping (same fork only): a later export
        // from THIS fork is a strict superset — it carries the owed
        // bytes again — so while uncovered, the attempt advances with
        // the frame. The attempt must sit ON THIS FORK: a no-op
        // restage inherits the fork's counter but authors NO op here,
        // so this frame physically carries none of its bytes —
        // advancing that attempt onto this span would let an unrelated
        // row's echo fake-ack it and delete its ghosts (round-9,
        // Q-before-S1 witness).
        write.attemptCounter = through;
        write.attemptFork = this.staging;
        write.activeAttempt = { peer, through, gen: this.connGen };
      }
      // Attempt-span bookkeeping (attribution-independent): while the
      // row's last attempt is uncovered ON THE SAME FORK, this send's
      // span is a strict superset of it — every later same-fork export
      // carries the row's bytes too, so the attempt advances with the
      // frame. A covered or foreign-fork attempt is not extended: an
      // inherited no-op restage after the coverage must not resurrect
      // a delivered obligation onto an unrelated frame.
      if (write.activeAttempt?.peer === peer && !this.docCovered(write.activeAttempt)) {
        write.activeAttempt = { peer, through, gen: this.connGen };
      }
      // The push's own watermark attaches only when THIS fork's push op
      // rides this frame (same fork peer, counter inside the span). An
      // old fork's push position never rides a new frame by number —
      // it keeps its own evidence until covered or proven dead.
      const po = write.pushOp;
      if (
        po !== undefined &&
        po.peer === peer &&
        po.through > docPeerFloor &&
        po.through <= through
      ) {
        const keepOld =
          write.pushThrough !== undefined &&
          (write.pushThrough.gen === this.connGen || this.catchupPending);
        const fresh =
          write.pushThrough?.peer === peer && write.pushThrough.through === po.through;
        if (fresh || !keepOld)
          write.pushThrough = { peer, through: po.through, gen: this.connGen };
      }
    }
    const frame = new Uint8Array(1 + update.length);
    frame[0] = TAG_UPDATE;
    frame.set(update, 1);
    this.ws.send(frame);
  }

  /**
   * The relay echo IS the commit ack: a pending write clears once the
   * syncing doc's version vector covers the staging peer counters it
   * was sent with (our staging peers' counters only ever advance via
   * our own accepted ops). With `refork`, staging restarts from the
   * updated doc and un-acked writes replay onto the fresh fork.
   */
  private settlePending(refork: boolean, skipNoOpSettle = false): void {
    const vv = this.doc.frontiersToVV(this.doc.frontiers());
    for (const [key, write] of this.pending) {
      // Coverage acks — UNLESS the row still owes its order-insert and
      // the doc has no position for it: the push-gate can make a sent
      // frame carry the entry without the order op, and acking that
      // frame would silently drop the placement obligation. The row
      // stays pending; the next restage (no send in flight) re-issues
      // the push as a real op and the correction acks normally.
      const attemptDead =
        write.activeAttempt !== undefined &&
        write.activeAttempt.gen === this.connGen &&
        !this.catchupPending &&
        this.doc.getMap(write.kind).get(write.id) === write.text &&
        !this.sendInFlight(write);
      // A dead-generation mark decides the SEND (those bytes can never
      // echo) — it does NOT decide the row's INTENT. Closing the row on
      // dead bytes while the doc holds something else strands the write:
      // catch-up delivered the server's accepted B, the rewrite-A's
      // bytes died with the old socket, and deleting the row here would
      // leave the fleet on B with no reissue (round-8, functional
      // consequence). Dead bytes close the row only when the doc
      // already holds the content anyway; otherwise the row survives
      // this settle, the refork restages it as a REAL op, and the
      // auto-push below reissues it. Coverage (bytes landed) closes
      // unconditionally — the ack-contract posture: a landed write that
      // a later remote overwrote is legitimately outranked.
      const attempt = write.activeAttempt;
      const bytesLanded = attempt !== undefined && (vv.get(attempt.peer) ?? 0) >= attempt.through;
      const diedWithIntentHeld =
        attempt !== undefined &&
        attempt.gen < this.connGen &&
        !this.catchupPending &&
        this.syncedInDoc(write);
      // Ghost gating applies to the CONTENT-MATCHING closes only
      // (round-10, thread 67356): a doc-equal row may close on dead
      // bytes while an un-acked ghost's content still sits server-side
      // or in a half-closed buffer, and the doc's equal value can be
      // causally EARLIER than the ghost — the late bytes would win the
      // merge under the closed row. A COVERAGE close needs no gate: it
      // acks a send strictly LATER than every dead-generation ghost,
      // so a late-landing ghost loses the LWW fold by construction and
      // cannot strand content the acked write doesn't already hold.
      const ghostVerdict = this.ghostOutcome(key, (s) =>
        (vv.get(s.peer) ?? 0) >= s.through,
      );
      const ghostGateHolds = ghostVerdict.settled;
      // Round-13 (thread 4828309073): an UNSYNCED row survives every
      // later settle — the converting close also deletes the ghost, so
      // from the NEXT settle on `presumedLost` reads false and the old
      // dead-bytes close deleted the row silently on the next sweep.
      // Only DELIVERY evidence (the row's own bytes covered) closes an
      // unsynced row; the user's Retry re-arms the normal paths.
      const unsyncedHold =
        (write.state === "unsynced" || write.retryHeld === true) && !bytesLanded;
      if (
        write.activeAttempt !== undefined &&
        (bytesLanded || ((diedWithIntentHeld || attemptDead) && ghostGateHolds)) &&
        this.orderPlacedInDoc(write)
      ) {
        // The row's last send attempt is DECIDED — its span (which
        // carried the row's owed bytes) either reached the doc or died
        // with a socket whose replacement already caught up. A
        // text-only row's attempt span physically cannot carry an
        // order push (no such op was authored), so the placement
        // obligation only gates rows that ever authored one.
        if ((ghostVerdict.presumedLost || unsyncedHold) && !bytesLanded) {
          // Round-12 (thread 4828309073): the ghost retired on the
          // quiet-window PRESUMPTION, not on delivery evidence — a
          // late frame can still land and flip the doc. The row does
          // not vanish; it surfaces unsynced (design D4), where
          // Retry re-issues it causally after any late bytes.
          // Round 16 (thread 4821790397): the debt is also re-pushed
          // AUTOMATICALLY at the next reconnect's catch-up
          // (`repushPresumedLostAfterCatchup`) — B-unanswered is the
          // general case; a late-landing correction is a sub-case of
          // it — so the row need not wait for the sweep or a manual
          // Retry.
          write.state = "unsynced";
          this.stateDirty = true;
        } else {
          this.pending.delete(key);
        }
      }
      // Already-synced no-ops settle without an ack or a socket: a
      // re-staged write whose text AND order obligation the syncing doc
      // already holds produces no exportable op — if its send happened
      // while offline (no watermark recorded), the unsynced sweep would
      // otherwise fire on content that is fully synced. The comparison
      // is against the DOC, so a genuine offline change (doc lacks it)
      // correctly stays pending until the reconnect resend — UNLESS
      // superseded bytes of this key are still undecided: their echo
      // may land and overwrite, so the write waits until
      // `ghostsSettled` proves the ghosts inert (coverage, or a dead
      // generation that can never echo).
      else if (
        !skipNoOpSettle &&
        ghostVerdict.settled &&
        (write.activeAttempt === undefined || this.markDecided(write.activeAttempt, vv)) &&
        this.syncedInDoc(write)
      ) {
        // Same honesty rule as the close above: a no-op row whose ghost
        // retired on the quiet-window presumption (its earlier bytes
        // were PRESUMED lost, never proven) stays visible as unsynced
        // rather than silently vanishing under a possible late flip.
        if (ghostVerdict.presumedLost || unsyncedHold) {
          write.state = "unsynced";
          this.stateDirty = true;
        } else this.pending.delete(key);
      }
    }
    if (refork) {
      this.staging = this.doc.fork();
      this.restageAll();
      // A restaged row whose content the doc LACKS (e.g. catch-up left
      // the key at a superseded state that beat this client's rewrite)
      // now carries a real op on the fresh fork — push it immediately
      // instead of waiting for the next manual write or Retry: the
      // server otherwise sits on the losing content until then.
      // Terminates: a send records a watermark, so the next restage of
      // unchanged content re-exports from the doc's VV floor and carries
      // no op for that row (`through === 0` skip on an empty export).
      this.sendStaged();
    }
    if (this.pending.size === 0) this.stopPendingSweep();
  }

  /**
   * Are this key's supersession ghosts proven inert? Coverage by the
   * doc's version vector means the echoed bytes landed — the doc's
   * current content already absorbed them (or the reconnect resend made
   * them moot under a fresh watermark, proven by their absence).
   */
  /**
   * Are this key's supersession ghosts proven inert? Two proofs:
   *
   * * COVERED — the doc's version vector includes the watermark: the
   *   echoed bytes landed and their content is absorbed.
   * * STALE GENERATION + QUIET WINDOW — the bytes rode a dead
   *   connection, this generation's catch-up has imported, and the
   *   grace stamped at that import has elapsed. Catch-up alone is NOT
   *   the proof it used to be (round-10, thread 67356): the server's
   *   per-connection reader serializes gate tasks, so a frame left
   *   UNREAD in a half-closed socket's buffer is absent even from a
   *   fully drained snapshot (the drain covers ADMITTED frames —
   *   server `opinion_arrived`) and can still land later as a live
   *   update. The window bounds that decision; see [`GHOST_GRACE_MS`]
   *   for the delivery-latency argument and the residual. Bytes that
   *   do land inside the window flip the doc while the gated row is
   *   still pending — the refork restage is causally after them, so
   *   the re-write always outranks the late bytes (no LWW coin flip).
   *   Ghosts at the live generation are in flight (their echo can
   *   still land and overwrite) and stay gated.
   */
  private ghostsSettled(
    key: string,
    covered: (s: { peer: PeerID; through: number; gen: number }) => boolean,
  ): boolean {
    return this.ghostOutcome(key, covered).settled;
  }

  /**
   * Same proof as [`ghostsSettled`], plus whether settling rested on the
   * quiet-window PRESUMPTION rather than delivery evidence
   * (`presumedLost`). A row closing while `presumedLost` must not
   * vanish silently (round-12, thread 4828309073): bytes presumed dead
   * can still land past the window (a reader stalled that long is the
   * documented residual), and a silent close would let the late frame
   * overwrite the user's intent unannounced. Those rows surface in the
   * design-D4 **unsynced** state instead — visible, retryable, and a
   * retry re-issues causally AFTER any late bytes.
   */
  private ghostOutcome(
    key: string,
    covered: (s: { peer: PeerID; through: number; gen: number }) => boolean,
  ): {
    settled: boolean;
    presumedLost: boolean;
  } {
    const g = this.ghosts.get(key);
    if (g === undefined || g.length === 0) return { settled: true, presumedLost: false };
    // A ghost is inert only when its BYTES are decided: COVERED by the
    // doc (its frame echoed), or a DEAD GENERATION past this
    // generation's catch-up AND past its quiet window (an uncovered
    // old mark that stays silent through the window is presumed lost
    // with its socket). No content-based proof: concluding "synced"
    // from a frame the server has not acked risks leaving the SERVER
    // on a superseded value — delivery evidence the server actually
    // saw is the only thing the client may trust.
    const now = Date.now();
    if (
      g.every(
        (s) =>
          covered(s) ||
          (s.gen < this.connGen &&
            !this.catchupPending &&
            s.decideAt !== undefined &&
            now >= s.decideAt),
      )
    ) {
      this.ghosts.delete(key);
      return {
        settled: true,
        // At least one record retired WITHOUT coverage evidence ⇒ the
        // quiet-window presumption decided it.
        presumedLost: g.some((s) => !covered(s)),
      };
    }
    return { settled: false, presumedLost: false };
  }

  /**
   * Re-push rows whose dead-generation send was PRESUMED lost when the
   * reconnect's catch-up decided them (thread 4821790397, round 16):
   * the server answered the frame with nothing — B never came — and a
   * ghost retired WITHOUT coverage is exactly that answer observed.
   * Such a row must re-push its intent causally AFTER the catch-up,
   * like any row whose content the doc lacks (the refork tail's rule),
   * instead of waiting for the unsynced sweep or a manual Retry.
   *
   * Only RETIRED ghosts qualify. A ghost still inside its quiet window
   * has not been presumed lost yet: a later frame of the same dead
   * generation can still echo, and re-pushing now would race the very
   * ambiguity the window exists to resolve — those rows stay gated by
   * `ghostOutcome` until the window decides them. A ghost retired on
   * COVERAGE needs nothing: the doc already absorbed those bytes.
   *
   * The re-push is a real staging op precisely when the doc moved onto
   * content the row does not hold (the late accepted correction): the
   * fresh fork restages the row's text as a causal-after op,
   * `sendStaged` stamps it with a live-generation watermark, and the
   * hold retires — after that the normal ack path owns the row. When
   * the doc still matches the row's content the restage is a zero-op
   * no-op: nothing ships and the row keeps holding its evidence debt
   * (`sendStaged` stamps only real contributions, so an unsynced row
   * is never stamp-cleared off a zero-op export).
   */
  /**
   * Round 16 (thread 4821790397): the ghost the settle retired on the
   * quiet-window PRESUMPTION, recorded per key during the last settle.
   * A presumed ghost is the server's silence observed — B never came —
   * and the row it stood for still owes delivery of the user's visible
   * intent. `repushPresumedLostAfterCatchup` re-pushes it at the next
   * reconnect instead of letting it rot unsynced until the sweep or a
   * manual Retry.
   */

  /**
   * Round 16 (thread 4821790397): re-push rows whose dead-generation
   * send the quiet window PRESUMED lost — the ghost's records fell
   * silent for the whole window (the server answered the frame with
   * nothing, B never came) and the settle closed on PRESUMPTION, never
   * on delivery evidence. The ghost retired, but the obligation (its
   * text/order records, carried by the close paths into
   * `presumedGhosts`) stays owed until a DELIVERY ack lands:
   *
   * * Row still PENDING (survived the settle — surfaced unsynced by
   *   the grace tick): flip it back to pending; the restage/push below
   *   re-issues it — the refork tail's rule for any row whose content
   *   the doc lacks, reached automatically instead of via the 10 s
   *   sweep or a manual Retry.
   * * Row CLOSED by the settle: restore it from the carried obligation
   *   (the only surviving copy of the user's visible intent) and
   *   re-issue identically.
   * * Ghost records still INSIDE their window (undecided): hold —
   *   those bytes are decidable-incoming and a fresh push could be
   *   outranked by the late echo; park such rows through the refork.
   *
   * The re-push is causally AFTER the catch-up (forked from the
   * current doc): a late correction already landed is deterministically
   * outranked by the re-write — never an LWW coin flip. A row the doc
   * already matches restages as a zero-op no-op: nothing ships, the
   * row keeps its debt visibly pending for the next window.
   */
  /**
   * Round 16 (thread 4821790397): the quiet window expiring over a
   * dead-generation send IS the server's silence about B observed —
   * the general case, whether or not a late correction ever lands. A
   * row whose close/surface rested on that PRESUMPTION stays owed
   * until DELIVERY evidence decides it, so at the next reconnect's
   * catch-up (this hook, called right after `catchupPending = false`)
   * it re-pushes its intent causally AFTER the catch-up — exactly the
   * refork tail's rule for a row whose content the doc lacks —
   * instead of waiting for the 10 s sweep or a manual Retry:
   *
   * * Row still PENDING (surfaced unsynced by the grace tick): flip
   *   it back to pending; the restage/push below ships it (a real op
   *   when the doc lacks the content, the normal re-issue path).
   * * Ghost records still INSIDE their window (undecided): the row is
   *   held out of the restage — the late bytes are decidable-incoming
   *   and could outrank a fresh push; the window decides it later.
   *
   * A row the doc already matches restages as a zero-op no-op:
   * nothing ships and the row keeps its debt visibly pending — the
   * honest posture (the server never confirmed; the user sees why).
   */
  /**
   * Round 16 (thread 4821790397): the quiet window expiring over a
   * dead-generation send IS the server's silence about B observed —
   * the general case, whether or not a late correction ever lands. A
   * row whose unsynced surface rested on that PRESUMPTION stays owed
   * until DELIVERY evidence decides it: at the next reconnect's
   * catch-up (this hook, called right after `catchupPending = false`)
   * it re-pushes its intent causally AFTER the catch-up — like any
   * row whose content the doc lacks — instead of waiting for the 10 s
   * sweep or a manual Retry.
   *
   * Proof of "presumed, still owed": the key's ghost records are gone
   * (a settled verdict retired them) while the row is still pending
   * and unsynced. The presumption conversion is the only settle path
   * that leaves that pairing — it stamps `retryHeld`, so a row
   * surfaced here always still owes; delivery closes the row outright.
   * Ghosts still inside their window mean the bytes are
   * decidable-incoming: those rows are held out of the re-push — a
   * fresh push could be outranked by the late echo; the window decides
   * them and the next reconnect ships them.
   *
   * A row the doc already matches restages as a zero-op no-op:
   * nothing ships and the row keeps its debt visibly — the honest
   * posture (the server never confirmed; the user sees why).
   */
  private repushPresumedLostAfterCatchup(): void {
    if (this.pending.size === 0) return;
    // Rows with ghosts STILL INSIDE their window (undecided late
    // bytes) must not be restaged on the live generation — the late
    // echo could outrank a fresh push. Park them through the refork;
    // their window decides them, the next reconnect ships them.
    let any = false;
    for (const [key, write] of this.pending) {
      if (write.state !== "unsynced") continue;
      // Ghost records still present ⇒ the bytes are NOT yet decided
      // (inside the quiet window): a fresh push could be outranked by
      // the late echo. The window decides it; the row stays visible.
      if (this.ghosts.has(key)) continue;
      any = true;
      write.state = "pending";
    }
    if (!any) return;
    // Restage on the post-catch-up doc so any real op rides causally
    // after everything the catch-up landed, then push: `applyStaged`
    // re-applies each pending row's entry onto the fresh fork — a
    // real op precisely when the doc's current value differs from the
    // row's intent, a zero-op no-op when they match — and `sendStaged`
    // stamps/ships exactly the rows that contributed ops, with fresh
    // live-generation evidence.
    this.staging = this.doc.fork();
    this.restageAll();
    this.sendStaged();
    if (this.stateDirty) {
      this.stateDirty = false;
      this.handlers.onChange();
    }
  }

  /**
   * Stamp the quiet-window deadline onto every stale-generation ghost
   * the moment this generation's catch-up imports: from there, an
   * uncovered old mark either lands (coverage decides) or falls
   * silent past `decideAt` (presumed lost — see [`GHOST_GRACE_MS`]).
   */
  private stampGhostGrace(): void {
    const decideAt = Date.now() + GHOST_GRACE_MS;
    for (const list of this.ghosts.values())
      for (const s of list)
        if (s.gen < this.connGen && s.decideAt === undefined) s.decideAt = decideAt;
  }

  private docCovered(s: { peer: PeerID; through: number }): boolean {
    const vv = this.doc.frontiersToVV(this.doc.frontiers());
    return (vv.get(s.peer) ?? 0) >= s.through;
  }

  /**
   * Is a send mark no longer owed? COVERED (the server took those bytes
   * and the echo reached the doc) or a DEAD GENERATION past this
   * generation's catch-up — the join snapshot delivers everything the
   * server ever accepted, so an uncovered mark from a dead connection
   * means those bytes died with its socket and can never echo.
   */
  private markDecided(
    s: { peer: PeerID; through: number; gen: number },
    vv: { get(peer: PeerID): number | undefined },
  ): boolean {
    return (
      (vv.get(s.peer) ?? 0) >= s.through ||
      (s.gen < this.connGen && !this.catchupPending)
    );
  }

  /** For a create row: does the SYNCING DOC's order list place the id? */
  private orderPlacedInDoc(write: PendingOpinion): boolean {
    if (!write.orderInsert) return true;
    const list = this.doc.getMovableList<string>(
      write.kind === "projects" ? "projects_order" : "sessions_order",
    );
    return list
      .toArray()
      .map(String)
      .includes(write.id);
  }

  /** Does the SYNCING DOC already hold this write's full intent? */
  private syncedInDoc(write: PendingOpinion): boolean {
    if (this.doc.getMap(write.kind).get(write.id) !== write.text) return false;
    if (!write.orderInsert) return true;
    const list = this.doc.getMovableList<string>(
      write.kind === "projects" ? "projects_order" : "sessions_order",
    );
    return list
      .toArray()
      .map(String)
      .includes(write.id);
  }

  private startPendingSweep(): void {
    if (this.pendingSweepTimer !== null) return;
    this.pendingSweepTimer = setInterval(() => {
      let flipped = false;
      for (const write of this.pending.values()) {
        if (
          write.state === "pending" &&
          Date.now() - write.firstSent > OPINION_PENDING_TIMEOUT_MS
        ) {
          write.state = "unsynced";
          flipped = true;
        }
      }
      // A pure timeout transition repaints (the marker changes state with
      // no doc update) — same posture as the ephemeral expiry sweep.
      if (flipped) this.handlers.onChange();
      // Ghost-gated rows hold their close until a stale-generation
      // ghost's quiet window elapses (round-10, thread 67356) — only
      // wall-clock advance decides them, and only this tick observes
      // it. Sweep-settle skips the no-op branch: closing a
      // zero-watermark row on doc-equal content belongs to the open
      // path AFTER its resend (settling before the resend deletes the
      // row before it re-earned an evidence-bearing send — the
      // fake-ack the zero-watermark rule exists to prevent).
      const sizeBefore = this.pending.size;
      this.settlePending(false, true);
      // Round-13 (thread 4828309073): the grace-expiry conversion to
      // unsynced neither closes a row nor flips the timeout branch —
      // without `stateDirty` the inspector would never render the
      // marker for a ghost-presume close.
      if (this.stateDirty || this.pending.size !== sizeBefore) {
        this.stateDirty = false;
        this.handlers.onChange();
      }
    }, 1000);
  }

  private stopPendingSweep(): void {
    if (this.pendingSweepTimer !== null) {
      clearInterval(this.pendingSweepTimer);
      this.pendingSweepTimer = null;
    }
  }

  /**
   * D5 tip-move registration: main.ts records the session a submitted
   * turn was started from; when that turn's response block lands on the
   * sync plane the session entry's tip is rewritten to it — one op,
   * staged like any other write.
   *
   * A turn already known failed is never registered: its code-3 can
   * beat the 202 body to the client (pre-provider failures broadcast
   * within ms), and the prune in `onFrame` would otherwise fire before
   * this call could re-add the dead pairing.
   */
  trackTipMove(promptId: string, sessionId: string): void {
    if (this.failedTurns.has(promptId)) return;
    this.tipMoves.set(promptId, sessionId);
    // Evaluate immediately too: the response block can land on the sync
    // plane BEFORE this registration (a stalled 202 body racing a fast
    // committed turn), and `fetchBlockNow` — the other trigger — then
    // never runs again for an already-cached block. Idempotent: a match
    // is consumed once decided; an undecided match (response not yet
    // placed) defers to the next doc update instead of being consumed.
    this.checkTipMoves();
  }

  private checkTipMoves(): void {
    if (this.tipMoves.size === 0) return;
    for (const [promptId, sessionId] of this.tipMoves) {
      for (const block of this.blocks.values()) {
        if (block.parent === promptId && block.kind === "response") {
          // A `false` verdict is a DEFERRAL (the response is not yet
          // placed in the committed order): the registration survives
          // and the next doc update re-evaluates it.
          if (this.authorTipMove(sessionId, block.id)) this.tipMoves.delete(promptId);
          break;
        }
      }
    }
  }

  /**
   * Author one tip-move. Returns true when the registration is consumed
   * (move staged, refusal decided, or the entry is gone); false defers
   * the registration to the next trigger (see `checkTipMoves`).
   *
   * The backward-move arbiter is COMMIT ORDER, and the client's only
   * commit-order witness is position in the committed `order` list:
   * every placement push is made inside the server's commits guard at
   * commit time, so a block's position IS its commit sequence. Ids
   * (fresh ULID generator per store open) and `created` (wall-clock
   * stamp) are clock-derived and can both sort backward across a clock
   * rewind at restart — positions are document content and immune.
   *
   * `respIdx >= 0` with `tipIdx < 0` means the tip was never placed:
   * every tip this lane authors is placed at authoring time (and
   * placement ops sync in causal order), so an unplaced tip can only be
   * externally authored — a split onto an imported/legacy id, or a
   * manual edit. There is no commit to move backward to: any placed
   * response is a legal move (generalizes the old ULID-shape rule, and
   * retires the tip-body fetch that used to sit here — the arbiter no
   * longer reads block content at all, so a failed block read can no
   * longer re-trigger anything).
   */
  private authorTipMove(sessionId: string, responseId: string): boolean {
    const raw = this.staging.getMap("sessions").get(sessionId);
    if (typeof raw !== "string") return true; // entry gone (or never accepted)
    let entry: Record<string, unknown>;
    try {
      const parsed: unknown = JSON.parse(raw);
      if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) return true;
      entry = parsed as Record<string, unknown>;
    } catch {
      return true;
    }
    if (entry.tip === responseId) return true;
    const respIdx = this.order.indexOf(responseId);
    if (respIdx < 0) {
      // The response's body (an HTTP read) can beat its placement op on
      // the WS plane; the push always arrives, so deferring terminates.
      return false;
    }
    if (typeof entry.tip === "string" && entry.tip !== "") {
      const tipIdx = this.order.indexOf(entry.tip);
      // Both placed: position decides, nothing else is consulted.
      if (tipIdx >= 0 && respIdx < tipIdx) return true; // older commit: refuse
    }
    // Rewrite from the rendered (staged) text: unknown extra fields ride
    // along verbatim and a concurrent local rename is preserved.
    entry.tip = responseId;
    this.stageOpinion("sessions", sessionId, JSON.stringify(entry));
    return true;
  }

  /** Context preview (design D6): the server's assembler over a tip. */
  async fetchContext(parent: string): Promise<ContextPreview> {
    const res = await this.deps.fetch(`/debug/context?parent=${encodeURIComponent(parent)}`);
    if (!res.ok) throw new Error(`GET /debug/context -> ${res.status}`);
    return (await res.json()) as ContextPreview;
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
    this.connGen += 1; // every connection attempt is a new generation
    this.catchupPending = true; // old generations are undecided until catch-up
    const ws = this.deps.WebSocket(this.url);
    ws.binaryType = "arraybuffer";
    ws.onopen = () => {
      const vv = this.doc.frontiersToVV(this.doc.frontiers());
      const payload = encodeHello(LORO_VERSION, vv.encode());
      const hello = new Uint8Array(1 + payload.length);
      hello[0] = TAG_HELLO;
      hello.set(payload, 1);
      ws.send(hello);
      // Resync retry (D4): un-acked staged writes re-export over the new
      // connection with a fresh grace window instead of rotting unsynced.
      // The automatic resync is the SAME unresolved-send transition as a
      // manual Retry (round-15, thread 4834961059): an unsynced row
      // whose grace retired its ghost keeps its hold — if the restage
      // carries no bytes, no delivery evidence exists to earn a close.
      if (this.pending.size > 0) {
        for (const write of this.pending.values()) {
          if (write.state === "unsynced") write.retryHeld = true;
          write.state = "pending";
          write.firstSent = Date.now();
        }
        this.sendStaged();
      }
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
        // The catch-up UPDATE import — not merely the first frame of
        // the generation — is what decides previous generations'
        // watermarks: the server may lead the join with an EPHEMERAL
        // snapshot (sync.rs sends it first), and a watermark is only
        // proven undeliverable once the doc holds everything the
        // server could still deliver — and the ghost quiet window
        // starts here (round-10, thread 67356).
        if (this.catchupPending) this.stampGhostGrace();
        this.catchupPending = false;
        this.refreshOrder();
        // Rebase BEFORE deciding tip moves: a catch-up frame can place
        // the response AND carry a newer session tip in one import, and
        // checkTipMoves compares the session entry on the staging fork —
        // against the pre-import fork its newer tip is invisible and the
        // deferred move would stage the older block over it (round-8).
        // Settle first: clear covered writes, re-fork, replay un-acked
        // (D4) — then the comparison sees the current entry and order.
        // Round-16 (thread 4821790397): B-unanswered is the general
        // rule — a row whose dead send was PRESUMED lost (quiet
        // window, retired WITHOUT coverage) owes the same re-push as a
        // row the doc LACKS; the grace window only decides *when*
        // presumed, not *whether* to reissue. Rows still inside the
        // window are untouched here (their ghost gates the settle).
        // Without this leg the matching rewrite sat on a dead
        // watermark while the late correction moved the doc, invisible
        // and unpushed until the 10 s sweep or a manual Retry. Runs
        // AFTER the settle: on a MATCHING catch-up the settle deletes
        // the row on the fully-decided ghost, and a deleted row
        // carries no ghosts — the re-push must see them.
        this.settlePending(true);
        this.repushPresumedLostAfterCatchup();

        // Placement arrival is a tip-move trigger: a move deferred
        // because its response had no committed-order position yet is
        // re-evaluated here the moment the placement push lands.
        this.checkTipMoves();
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
          // D5 moves the tip when THE TURN'S response commit arrives —
          // a failed turn's response never commits, so its tip-move
          // registration is dead: prune it instead of letting it
          // linger (and match speculatively on any later block that
          // arrives parented to the failed prompt).
          this.tipMoves.delete(err.reason);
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
        } else if (err.code === ERR_OPINION_SCHEMA) {
          // The whole frame failed the entry gate (path outside roots,
          // nonexistent tip, bad shape). Staged ops existed only in the
          // fork — discarding them is a plain re-fork, nothing in the
          // syncing doc needs compensating away.
          this.pending.clear();
          this.ghosts.clear();
          this.staging = this.doc.fork();
          this.stopPendingSweep();
          this.handlers.onOpinionRejected(err.reason);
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
          // A fetched block may complete a tracked turn: the response
          // block arriving here IS the tip-move trigger (before painting,
          // so the tree already shows the moved tip).
          this.checkTipMoves();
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
