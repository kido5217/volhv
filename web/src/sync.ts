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
   * PR #21 round 23 (thread 4851849508): the entry text THIS span
   * physically carried (attributed at the ship). The delivery
   * judgment for a text-bearing span consults it when present; the
   * minted `text` keeps the legacy row-intent label.
   */
  sentText?: string;
  /**
   * Epoch-ms from which an uncovered stale-generation ghost may be
   * presumed lost; stamped when the live generation's catch-up
   * imports (round-10, thread 67356 — see `GHOST_GRACE_MS`).
   */
  decideAt?: number;
  /**
   * PR #21 round 23 (thread 4851849514): did the span's frame author
   * the ENTRY-TEXT op, or only the order push? PLACEMENT proves the
   * push op's bytes — nothing more. A text-bearing span whose text
   * never landed can still arrive and win the fold over a later
   * replacement, so its delivery is judged on its TEXT (coverage or
   * a content-equal doc), never on a placement a replacement frame
   * could have earned. `false` = push-only span: placement IS its
   * obligation. Undefined (legacy mint) = text-bearing (conservative).
   */
  carriesText?: boolean;
  /**
   * PR #21 round 26 (thread 4859593321): the LAMPORT rank of this
   * span's entry-text set op at the key (resolved from the staging
   * fork at the ship — `forkOpRank`). Loro folds concurrent map writes
   * by Lamport timestamp, so a late landing of this span can only
   * change the key while some rank ≤ this one can still win the fold.
   * `spanDelivered` retires a RETAINED span whose bytes the doc
   * already holds once the doc's max rank strictly exceeds this one —
   * the landing is then provably value-inert. Undefined (push-only
   * spans, unresolvable changes, legacy mints) = no rank exit;
   * coverage and the placement arm remain.
   */
  lamport?: number;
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
  sent: SentMark[];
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
   * PR #21 round 26 (thread 4859593321): the staging counter of the
   * row's LAST entry-text set op on the current fork (the set is the
   * first op `applyStaged` authors, at `stagedFrom + 1`). sendStaged
   * resolves it through `forkOpRank` into the op's Lamport rank — the
   * fold comparator the retained-span retirement consults. Cleared on
   * a re-fork until the fresh fork authors a new set.
   */
  textOpCounter?: number;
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
  pushThrough?: {
    peer: PeerID;
    through: number;
    gen: number;
    decideAt?: number;
    /** When the span was last SHIPPED (round 21: the same-generation
     * placement window is measured from the ship, which restamping
     * `firstSent` on unrelated forks cannot represent). */
    stampedAt?: number;
  };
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
  /** Round-17 (thread 4835445978): the ghost span this row owes —
   * set when a quiet-window presumption converted the row to unsynced
   * (or migrated onto it at a rewrite). While uncovered it (a) holds
   * the row out of every close, (b) marks the carrying send's span
   * undecidable (`markDecided`) so no later settle can close on the
   * presumed bytes, and (c) exempts the row from OTHER rows'
   * presumption gating (`presumeCloses`). Coverage of the span is the
   * only retirement. */
  debt?: GhostRecord;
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
  /**
   * Round 23 (thread 4851849514): has any op staged on the CURRENT
   * staging fork for this row authored an entry-TEXT set (not just a
   * push)? A frame's span carries every fork op above the doc floor,
   * so this sticky-per-fork flag says exactly what the shipped span
   * physically contains; a push-only ship carries no text and its
   * placement is judged as the full obligation (round-22 rule).
   */
  forkCarriesText?: boolean;
  /** The entry text on the staging fork at the last stage — the
   * content the fork's next frame physically carries (round 23,
   * thread 4851849508). */
  stagingText?: string;
}

/** Ship-time content snapshot carried on a send record (round 23,
 *  thread 4851849508): the ghost mint copies it instead of labeling
 *  old spans with the row's current intent. */
type SentMark = {
  peer: PeerID;
  through: number;
  gen: number;
  decideAt?: number;
  carriesText?: boolean;
  sentText?: string;
  /** PR #21 round 26 (thread 4859593321): Lamport rank of the row's
   *  entry-text set op the span carries (see `GhostRecord.lamport`). */
  lamport?: number;
};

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
  /** Round-17 (thread 4835445978): per-key quiet-window presumptions
   * kept AFTER the ghost retires. A retired span is an UNRESOLVED
   * send — the server answered it with silence, never delivery — so
   * `markDecided` treats that span as undecidable: no later settle
   * may close a row on it ("retain the unresolved-send uncertainty
   * across the sweep"). Coverage of the span is the only dismissal;
   * a newer presumption under the key replaces it. */
  private presumedSpans = new Map<string, GhostRecord[]>();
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
    if (prev !== undefined && prev.sent.length > 0 && !sameObligation) {
      // A rewrite drops prev's records (an old echo must not clear it),
      // but un-acked ones still owe: their bytes can land and echo after
      // this rewrite settles against the doc. Carry them as a ghost until
      // the doc proves coverage.
      // PR #21 round 26 (thread 4859593302): ONLY an obligation CHANGE
      // discards records — under `sameObligation` the records ride on in
      // `write.sent` (below), and a live send is by definition not a
      // ghost (round-19: "a live attempt lives in `sent`/`activeAttempt`,
      // never in this map"). Ghosting a still-live record minted a second
      // copy of the span whose verdict could diverge from the live one.
      const g = this.ghosts.get(key) ?? [];
      // PR #21 round 26 (thread 4859593302): a ghost is a DISCARDED span
      // and must carry a decision window. `ghostOutcome`'s window arm
      // requires `decideAt` and `stampGhostGrace` only stamps records of a
      // DEAD generation, so an unstamped same-generation discard had NO
      // exit: it never aged out and held the settle's overwrite-risk gate
      // for the life of the connection. Every other mint site (the
      // ship-path strays, the push-evidence advance) stamps the window;
      // this mint inherits an already-stamped deadline when present.
      const gd = Date.now() + GHOST_GRACE_MS;
      // Ghosts carry the SUPERSEDED obligation, not just the mark: an
      // echo that lands the rewriting row's own text/order makes the
      // ghost moot regardless of its watermark (LWW — the ghost's ops
      // are causally earlier than the rewrite that replaced them).
      this.ghosts.set(
        key,
        g.concat(
          prev.sent.map((r) => ({
            ...r,
            // Round 23 doctrine, applied here (thread 4852700810
            // family): the ghost carries the span's OWN shipped
            // bytes when known — `prev.text` is the superseded
            // row intent, not what this record physically
            // carried. Same rule as the send- and catch-up mints.
            text: r.sentText ?? prev.text,
            orderInsert: prev.orderInsert,
            decideAt: r.decideAt ?? gd,
          })),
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
      // Round-17: the owed span survives a rewrite — the bytes still
      // left the machine whether or not the text moved on.
      debt: prev?.debt,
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
      // Round-17 (threads 4834281849 / 4835445978): a row standing
      // under a live PRESUMPTION is a live obligation — a Retry
      // re-issues it (the flip runs; the restage re-applies the row's
      // entry on the live fork, and `sendStaged` ships exactly the
      // rows whose bytes are new to the doc). The hold rides the
      // flip: a zero-op (doc-equal) restage stamps nothing and the
      // sweep re-surfaces the row at its timeout; a real re-issue
      // retires hold AND presumption in `sendStaged`. Pressing Retry
      // never silences an owed row.
      if (write.state === "unsynced" || this.presumedSpans.has(`${write.kind}:${write.id}`))
        write.retryHeld = true;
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
    // PR #21 round 21 (thread 4845406562): Retry must RE-EVALUATE the
    // placement gate, not just re-export the fork it already holds — a
    // fork refreshed while the push was parked carries no push op, and
    // exporting it again ships the same empty placement forever. When
    // a placement is owed, restage on a fresh fork first; `applyStaged`
    // keeps the no-push path for rows the doc already placed.
    if (this.placementOwedPresent()) {
      this.staging = this.doc.fork();
      this.restageAll();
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
  debugDump(): unknown {
    return {
      pending: [...this.pending.entries()].map(([k, w]) => ({
        k,
        state: w.state,
        at: w.activeAttempt && { p: w.activeAttempt.peer, th: w.activeAttempt.through, g: w.activeAttempt.gen },
        sent: w.sent.map((x) => ({ p: x.peer, th: x.through, g: x.gen, lm: x.lamport })),
        debt: w.debt && { p: w.debt.peer, th: w.debt.through, g: w.debt.gen },
        rh: w.retryHeld === true,
      })),
      ghosts: [...this.ghosts.entries()].map(([k, g]) => ({ k, g: g.map((x) => ({ p: x.peer, th: x.through, g: x.gen, d: x.decideAt })) })),
      spans: (() => {
        const vvd = this.doc.frontiersToVV(this.doc.frontiers());
        return [...this.presumedSpans.entries()].map(([k, g]) => ({
          k,
          g: g.map((x) => ({
            p: x.peer,
            th: x.through,
            g: x.gen,
            ct: x.carriesText,
            st: x.sentText,
            lm: x.lamport,
            oi: x.orderInsert,
            cv: (vvd.get(x.peer) ?? 0) >= x.through,
          })),
        }));
      })(),
      gen: this.connGen,
      cp: this.catchupPending,
      now: Date.now(),
    };
  }

  discardOpinion(key: string): void {
    this.ghosts.delete(key);
    // Round-17: discard is the user's release of the debt itself.
    const w = this.pending.get(key);
    if (w !== undefined) {
      w.debt = undefined;
      this.presumedSpans.delete(`${w.kind}:${w.id}`);
    }
    this.presumedSpans.delete(key);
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
    // Round 23 (thread 4851849514): capture BEFORE the set — an
    // unequal set is the op the span will physically carry.
    const textOp = this.staging.getMap(write.kind).get(write.id) !== write.text;
    write.stagingText = write.text;
    this.staging.getMap(write.kind).set(write.id, write.text);
    let pushed = false;
    if (write.orderInsert && !this.placementDecidableIn(write)) {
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
    // Round 23 (thread 4851849514): what the FORK physically holds
    // above the doc floor decides what its future frames carry. A
    // fresh fork starts empty; on the same fork any text-set is
    // sticky (the span covers every staged counter since the floor).
    if (write.stagedFork !== this.staging) {
      write.forkCarriesText = false;
      write.textOpCounter = undefined;
    }
    if (textOp) {
      write.forkCarriesText = true;
      // PR #21 round 26 (thread 4859593321): the set is the FIRST op
      // this call authors. Loro counters start at 0, so the next op
      // sits AT the floor (the own-peer op count), not above it.
      write.textOpCounter = floor;
    }
    write.stagedFork = this.staging;
    write.stagedPeer = peer;
    write.stagedFrom = floor;
    const after = this.staging.frontiersToVV(this.staging.frontiers());
    write.stagedThrough = after.get(peer) ?? 0;
    if (pushed) write.pushOp = { peer, through: write.stagedThrough };
  }

  /** Could one of this row's sends still echo? Current generation, a
   * previous one whose catch-up has not imported yet, or a stale-
   * generation mark still inside the ghost grace window — catch-up
   * completion alone is NOT proof of death (a frame left unread on the
   * dead socket's buffer is admitted late server-side and lands live
   * after the catch-up; `ghostOutcome`'s round-10 doctrine, and the
 * (PR #21 round-19) server drain boundary: the drain covers frames the
 * server READER ADMITTED, nothing more). */
  private genLive(s: { gen: number; decideAt?: number }): boolean {
    return (
      s.gen === this.connGen ||
      this.catchupPending ||
      (s.decideAt === undefined || Date.now() < s.decideAt)
    );
  }

  /** Could one of this row's sends still echo? See [`genLive`]. */
  private sendInFlight(write: PendingOpinion): boolean {
    const vv = this.doc.frontiersToVV(this.doc.frontiers());
    const live = (s: { peer: PeerID; through: number; gen: number }) =>
      (vv.get(s.peer) ?? 0) < s.through && this.genLive(s);
    // The order push carries its OWN in-flight evidence: it survives
    // entry-only send replacements and text rewrites, so a create whose
    // placement frame can still land is never re-pushed even while the
    // row's entry records have moved on (ghosted or restamped).
    return (write.pushThrough !== undefined && live(write.pushThrough)) || write.sent.some(live);
  }

  /**
   * Does some pending row owe a PLACEMENT that nothing can still
   * deliver? (PR #21 round 21, thread 4845406562.) A create whose
   * order push rode a send that died unread has the push recorded in
   * `pushThrough` but absent from the doc; while the carrying send is
   * decidable-incoming the `applyStaged` gate parks the re-push, and a
   * re-fork inside that window authors NO push op — leaving staging
   * permanently empty of the placement. Past the deadline nothing in
   * flight can deliver it any more, so the row's placement is owed
   * NOW: the next settle must re-fork (the `applyStaged` gate has
   * opened) and Retry must re-evaluate the same gate before exporting.
   * The no-push path is preserved by `applyStaged` itself: a row whose
   * placement the doc already holds stages nothing.
   */
  private placementOwedPresent(): boolean {
    for (const write of this.pending.values()) {
      if (!write.orderInsert) continue;
      if (this.orderPlacedInDoc(write)) continue;
      if (this.placementDecidableIn(write)) continue;
      return true;
    }
    return false;
  }

  /**
   * Could THIS ROW'S PLACEMENT still echo from bytes already on the
   * wire? The placement's own evidence, not the entry's: an echoed
   * entry with a silent push must not be parked forever behind the
   * entry lane's live-generation rule (PR #21 round 21, thread
   * 4845406562 — the stuck create). A recorded push span is decidable
   * while uncovered AND (its quiet window is open for a stale
   * generation, or — same generation, where no reconnect will ever
   * stamp one — the pending timeout it shares with every other send
   * has not elapsed). No span recorded at all: any in-flight send of
   * the row may still carry the push.
   */
  private placementDecidableIn(write: PendingOpinion): boolean {
    const p = write.pushThrough;
    if (p === undefined) return this.sendInFlight(write);
    const vv = this.doc.frontiersToVV(this.doc.frontiers());
    if ((vv.get(p.peer) ?? 0) >= p.through) return false;
    if (this.catchupPending) return true;
    if (p.gen < this.connGen)
      return p.decideAt === undefined || Date.now() < p.decideAt;
    // Same generation: the pending timeout is the window, measured
    // from the span's own SHIP (`stampedAt`, written only when the
    // push bytes physically rode a frame). `firstSent` is re-stamped
    // by unrelated fork refreshes and cannot clock the placement;
    // an unspanned stamp predates the field — treat as decidable and
    // let the next real ship arm the clock.
    if (p.stampedAt === undefined) return true;
    return Date.now() - p.stampedAt <= OPINION_PENDING_TIMEOUT_MS;
  }

  private restageAll(): void {
    if (this.pending.size === 0) return;
    for (const write of this.pending.values()) this.applyStaged(write);
    this.staging.commit();
  }

  /** Does the SYNCED doc hold a duplicate id in either order list?
   *  Cheap presence probe for the settle hot path — the repair block
   *  only restages when this says yes (or a refork is already owed). */
  private orderDuplicatesPresent(): boolean {
    for (const listName of ["projects_order", "sessions_order"] as const) {
      const ids = this.doc.getMovableList<string>(listName).toArray().map(String);
      if (new Set(ids).size !== ids.length) return true;
    }
    return false;
  }

  /**
   * Stage removes for every duplicate occurrence in the staging order
   * lists, keeping the FIRST position of each id (PR #21 round 20,
   * thread 4845314152). Duplicates arise only from the D4-legalized
   * dead-fork landing race — `applyStaged` never re-pushes an id the
   * list already holds — so the repair is a no-op on every healthy
   * state and terminates: once the removes land, every replica
   * computes the same unique list and stages nothing.
   */
  private repairOrderDuplicates(): boolean {
    let removed = false;
    for (const listName of ["projects_order", "sessions_order"] as const) {
      const list = this.staging.getMovableList<string>(listName);
      const ids = list.toArray().map(String);
      // Round 22 (thread 4851110297): collect duplicates in a FORWARD
      // pass (keeping every id's FIRST position — the synced doc's
      // displayed order is built from the same forward order, so the
      // repair must agree with what the user saw), then delete the
      // recorded indices back-to-front so earlier removals never shift
      // a later recorded index. The old reverse scan kept the LAST
      // occurrence: [A, B, A] repaired to [B, A], not [A, B].
      const seen = new Set<string>();
      const dupIdx: number[] = [];
      for (let i = 0; i < ids.length; i++) {
        if (seen.has(ids[i])) dupIdx.push(i);
        else seen.add(ids[i]);
      }
      for (let k = dupIdx.length - 1; k >= 0; k--) {
        list.delete(dupIdx[k], 1);
        removed = true;
      }
    }
    if (removed) this.staging.commit();
    return removed;
  }

  /** A staged order-repair with no pending rows cannot ride
   *  `sendStaged` (row frames only) — send the staging-vs-doc diff as
   *  a plain lane frame. No watermark is recorded: the repair is
   *  idempotent and recomputed on every settle, so a lost frame
   *  re-issues at the next import. */
  private sendRepair(): void {
    if (this.ws === null || this.ws.readyState !== WebSocket.OPEN) return;
    const from = this.doc.frontiersToVV(this.doc.frontiers());
    const update = this.staging.export({ mode: "update", from });
    if (update.length === 0) return;
    const frame = new Uint8Array(1 + update.length);
    frame[0] = TAG_UPDATE;
    frame.set(update, 1);
    this.ws.send(frame);
  }

  private sendStaged(keys?: ReadonlySet<string>): void {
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
      if (keys !== undefined && !keys.has(write.key)) continue;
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
      // Round-17 (thread 4835438329): a row holding its presumed-lost
      // DEBT (or a Retry hold) is owed regardless of the doc's
      // content — convergence by a peer's equal value is not a
      // delivery of the server-ack that the unsynced state demands.
      // Its restaged ops are the owed bytes again on the fresh fork
      // (the server never saw the original frame), so migration
      // re-stamping is sound even when the doc already matches; the
      // real send then earns its own echo and the row closes on true
      // ack. Debt/hold rows skip the `attemptCounter` ceiling too:
      // their evidence lives on the retired span, not on this fork.
      // Round-17 (thread 4835438329): a row under a live PRESUMPTION
      // (its dead send the quiet window decided lost) migrates even
      // doc-equal: the flip must re-stamp the attempt lineage on the
      // fresh fork so a REAL re-issue is ackable; the presumption
      // retires only when the row CONSTITUTES a real contribution
      // (sendStaged's stamp branch — a zero-op restage authoring
      // nothing never clears it), so a silent flip keeps the row
      // visibly unsynced. The server never saw the presumed frame, so
      // re-stamping its bytes on the new fork is sound.
      // Round-17 (thread 4835445978): a row under a live PRESUMPTION
      // is owed regardless of debt/hold state — its entry must ride
      // the next export so a real send can carry it (an entry-equal
      // restage exports zero ops; the frame's physical span still
      // carries the entry, and the stamp is the honest delivery
      // claim: this row's bytes on a live-generation frame).
      const owedRow =
        write.debt !== undefined ||
        write.retryHeld === true ||
        this.presumedSpans.has(`${write.kind}:${write.id}`);
      const migrates =
        (write.attemptFork !== this.staging || owedRow) &&
        (owedRow || !this.syncedInDoc(write));
      if (
        t > (write.stagedFrom ?? 0) &&
        (migrates || owedRow || t > (write.attemptCounter ?? 0))
      ) {
        // The row contributed an op to this frame: stamp its own
        // evidence. On a foreign fork with content still owed, an
        // uncovered attempt MIGRATES with the restaged ops.
        // Round-17 (thread 4835438329): a row under a live PRESUMPTION
        // keeps its earlier dead-send records as live ghosts. Those
        // bytes are genuinely unproven — the server's silence decided
        // the span lost, and a late frame of that generation could
        // still flip the doc under any close. They re-enter the ghost
        // model with their ORIGINAL stamps: the window ages them out
        // (the settle's `s.gen < connGen` arms), a late echo covering
        // them retires them with coverage — and while live they hold
        // every close (the same gate that protected the pre-presumption
        // row), which is what keeps the unsynced conversion standing
        // after a flip converted the debt into a send attempt.
        if (this.presumedSpans.has(`${write.kind}:${write.id}`)) {
          const gd = Date.now() + GHOST_GRACE_MS;
          // PR #21 round 26 (thread 4859593339, Minor): EVERY live
          // record this frame does not restamp becomes a ghost here —
          // not just the old `sent` stamps. The same-fork attempt
          // ADVANCE (below) moves `activeAttempt` to a strictly later
          // span without touching `sent`, and re-forking mints fresh
          // peers: a ship under a presumption whose own stamped span
          // is superseded by the next frame would otherwise vanish
          // silently — the presumption kept gating while nothing
          // tracked those bytes any more.
          const records: SentMark[] = [...write.sent];
          const a = write.activeAttempt;
          if (
            a !== undefined &&
            !write.sent.some((r) => r.peer === a.peer && r.through === a.through)
          ) {
            records.push({
              peer: a.peer,
              through: a.through,
              gen: a.gen,
              // Gate round-27 (Low): NO text/rank attribution — the
              // site cannot prove what that span physically carried
              // (the row's CURRENT staging state is not its snapshot).
              // `carriesText: true` is the conservative polarity: the
              // push-only placement arm never retires it, and with no
              // `sentText`/`lamport` the rank-ceiling arm cannot fire
              // either — the span exits on its own coverage or its
              // window, never on attribution it cannot prove. Any
              // span that DID carry a row op is stamped into `sent`
              // and never reaches this arm; the guard makes that
              // invariant structural instead of accidental.
              carriesText: true,
            });
          }
          // Round 23 (thread 4851849508): `text` is the span's
          // CONTENT SNAPSHOT — what the frame physically carried,
          // attributed per record (`sentText` from the ship), never
          // the row's CURRENT intent. Copying `write.text` onto old
          // spans mislabels a lost text-A frame as text-B: the
          // delivery judgment then compares B against B and releases
          // a span whose bytes never landed (measured: the residual
          // retention of the two-lost-spans witness).
          const fresh: GhostRecord[] = [
            ...records.map((x) => ({
              ...x,
              text: x.sentText ?? write.text,
              orderInsert: write.orderInsert,
              sentText: x.sentText,
              carriesText: x.carriesText,
              decideAt: gd,
            })),
            {
              peer,
              through: t,
              gen: this.connGen,
              text: write.text,
              orderInsert: write.orderInsert,
              sentText: write.stagingText,
              carriesText: write.forkCarriesText === true,
              lamport: this.forkOpRank(peer, write.textOpCounter),
              decideAt: gd,
            },
          ];
          // PR #21 round 25 (thread 4852700810, Major): MERGE, never
          // replace. Per-record retirement can leave one span retained
          // while a SECOND live ghost still ages its own window — and
          // ghosts can also hold records moved here by the stage path
          // (line 416's concat), which no live `write.sent` re-carries.
          // A blind `set()` of this ship's records silently dropped
          // them: settlement stopped seeing a span whose bytes could
          // still land at a higher fold rank. Existing records this
          // ship re-mints (same peer+through) are replaced by their
          // freshly-stamped copies; every other live ghost survives.
          const existing = this.ghosts.get(`${write.kind}:${write.id}`) ?? [];
          const reminted = new Set(
            fresh.map((r) => `${r.peer}:${r.through}`),
          );
          // PR #21 round 26 (thread 4859593302, Minor): coalesce copies
          // of the SAME span (`peer:through`) before the merge — if a
          // timed copy of a span exists, a lingering undated copy of it
          // would survive its window expiry and hold the settle gate
          // forever (an undated same-generation record has no exit).
          // The timed copy's verdict governs the span; distinct endpoints
          // keep their own ghosts untouched.
          const timedSpans = new Set(
            [...existing, ...fresh]
              .filter((r) => r.decideAt !== undefined)
              .map((r) => `${r.peer}:${r.through}`),
          );
          this.ghosts.set(`${write.kind}:${write.id}`, [
            ...existing.filter(
              (r) =>
                !reminted.has(`${r.peer}:${r.through}`) &&
                !(
                  r.decideAt === undefined &&
                  timedSpans.has(`${r.peer}:${r.through}`)
                ),
            ),
            ...fresh,
          ]);
        } else {
          // PR #21 round 19 (Major): when the contribution rides a FRESH
          // fork, an OLD fork's send records do NOT physically ride this
          // frame — a re-fork's export carries only the new fork's ops —
          // so the replacement below must not drop them silently: an
          // uncovered old-fork send can still land, and its fold rank
          // can outrank the rewrite whose coverage would otherwise close
          // this row (an older value replacing the delivered newer one,
          // with no pending state anywhere). Move every uncovered
          // FOREIGN-fork record into the ghost model; the settle's ghost
          // gate then holds every close until those bytes are covered
          // or a stale-generation window proves them dead. Same-fork
          // records need no ghost: this frame's span carries them and
          // its coverage decides them, so same-fork rows close exactly
          // as before.
          const vvc = this.doc.frontiersToVV(this.doc.frontiers());
          const stray = write.sent.filter(
            (r) => r.peer !== peer && (vvc.get(r.peer) ?? 0) < r.through,
          );
          if (stray.length > 0) {
            const g = this.ghosts.get(`${write.kind}:${write.id}`) ?? [];
            // PR #21 round 19 (Major): a span discarded by the
            // re-fork loses its ack path — only a late echo can
            // still cover it — so it enters the ghost model WITH
            // its decision window stamped. An unstamped discard
            // blocks every close with no expiry, in-generation or
            // across generations.
            const gd = Date.now() + GHOST_GRACE_MS;
            this.ghosts.set(
              `${write.kind}:${write.id}`,
              g.concat(
                stray.map((r) => ({
                  ...r,
                  // Round 23 (thread 4851849508): per-record content
                  // attribution — no current-intent mislabelling.
                  text: r.sentText ?? write.text,
                  orderInsert: write.orderInsert,
                  sentText: r.sentText,
                  carriesText: r.carriesText,
                  decideAt: gd,
                })),
              ),
            );
          }
        }
        write.sent = [
          {
            peer,
            through: t,
            gen: this.connGen,
            // Round 23 (thread 4851849514): the span's honest content
            // claim — a text-bearing ship owes its TEXT to the doc,
            // a push-only ship owes only placement.
            carriesText: write.forkCarriesText === true,
            // Round 23 (thread 4851849508): the entry text the FORK
            // physically held at ship — the span's content snapshot
            // for later ghost attribution.
            sentText: write.stagingText,
            // PR #21 round 26 (thread 4859593321): the Lamport rank of
            // the row's entry-set op on this fork — the fold comparator
            // the retained-span rank-ceiling retirement consults.
            lamport: this.forkOpRank(peer, write.textOpCounter),
          },
        ];
        // Round 22 (thread 4851110308): the pending→unsynced timeout
        // clock restarts at the PHYSICAL SHIP of this row's bytes, not
        // at the original stage. An auto-correction rides a frame
        // minutes after the user's write; flipping it back to Retry
        // one second after its fresh frame went out races a send that
        // has not had a full window to echo. Rows that never
        // contribute bytes keep their original clock (a flip still
        // fires on the dead-server timeout).
        write.firstSent = Date.now();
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
        // Round-17 (thread 4835438329): the same rule retires the
        // presumed-lost DEBT — real bytes of this row went out on a
        // live socket; the debt is owed no more than the hold. A
        // zero-op flip authoring no op never reaches this site, so a
        // silent flip keeps its hold (the row stays visibly unsynced).
        // Round-17 (thread 4835445978): the presumption retires when
        // the row's CONTENT ships — this branch stamps only rows that
        // contributed a REAL op this frame (migrates or advanced the
        // counter past the fork's staging), so the owed intent is on
        // the wire. `attempt`-span-advance rows (the else-if below)
        // keep the presumption: their export can be zero-op, and the
        // span only carries the owed CONTENT when the fork still holds
        // it (same-fork); a fresh fork's span carries nothing.
        write.retryHeld = undefined;
        // Round-17 (threads 4835438329 / 4835445978): a REAL
        // contribution on a live send is a delivery attempt with
        // this row's entry physically in the frame — the honest
        // retirement of the presumption (the server's silence is
        // answered by bytes that carry the content). Honest bound:
        // a zero-op flip never reaches this branch; a frame the
        // server later rejects leaves the settle's undelivered rule
        // to re-convert the row.
        // Round 23 (thread 4851849508): retired PER SPAN. This frame
        // physically carries only spans of ITS fork up to its own
        // counter — a FOREIGN-fork span whose bytes never landed is
        // not replaced by these bytes and stays retained until its
        // own delivery is decided (the blanket delete released
        // exactly that danger: a late foreign flip could overwrite a
        // closed row with no evidence left to gate it).
        {
          const k = `${write.kind}:${write.id}`;
          const retainedShip = this.presumedSpans.get(k);
          if (retainedShip !== undefined) {
            const left = retainedShip.filter(
              (p) => !(p.peer === peer && p.through <= t),
            );
            if (left.length === 0) this.presumedSpans.delete(k);
            else this.presumedSpans.set(k, left);
          }
        }
      } else if (
        sameFork &&
        write.attemptFork === this.staging &&
        write.attemptCounter !== undefined &&
        write.activeAttempt !== undefined &&
        write.activeAttempt.gen === this.connGen &&
        !this.docCovered(write.activeAttempt)
      ) {
        // (branch body below) a same-fork span rides the frame; the
        // presumption is NOT retired here — the export may carry no
        // op for the row and the fork's content may already differ
        // from the row's intent.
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
        // PR #21 round 26 (thread 4859593339, Minor): the advance
        // REPLACES the attempt's tracked span. When the superseded
        // attempt is not one of this row's `sent` stamps (it was
        // minted by an earlier advance, or the stamp predates it),
        // those bytes would otherwise vanish untracked — the
        // presumption keeps gating while nothing consults them. A
        // same-fork supersession may be a no-op restage carrying no
        // op, so the discarded span enters the ghost model with its
        // window, exactly as every other discard.
        const a = write.activeAttempt;
        if (
          a.through !== through &&
          !write.sent.some((r) => r.peer === peer && r.through === a.through) &&
          (this.ghosts.get(`${write.kind}:${write.id}`) ?? []).every(
            (g) => !(g.peer === peer && g.through === a.through),
          )
        ) {
          this.ghosts.set(`${write.kind}:${write.id}`, [
            ...(this.ghosts.get(`${write.kind}:${write.id}`) ?? []),
            {
              peer,
              through: a.through,
              gen: a.gen,
              // Gate round-27 (Low): the supersession site holds no
              // snapshot of what the superseded span physically
              // carried — round-23 attribution doctrine means this
              // span must get NO text/rank claim it cannot prove.
              // `text` takes the row's intent (the overwrite-risk gate
              // then compares equal and HOLDS: conservative), while
              // absent `sentText`/`lamport` keep the rank-ceiling arm
              // off it and `carriesText: true` keeps the push-only
              // placement arm off it: coverage or the window decide.
              // A span that carried a row op is stamped into `sent`
              // and never reaches this arm — now structurally so.
              text: write.text,
              orderInsert: write.orderInsert,
              carriesText: true,
              decideAt: Date.now() + GHOST_GRACE_MS,
            },
          ]);
        }
        write.activeAttempt = { peer, through, gen: this.connGen };
      }
      // The push's own watermark attaches only when THIS fork's push op
      // rides this frame (same fork peer, counter inside the span). An
      // old fork's push position never rides a new frame by number —
      // it keeps its own evidence until covered or proven dead.
      // PR #21 round 22 (thread 4851110314): the already-landed test
      // asks whether the RECEIVING DOC holds this push op — its
      // version vector for the FORK's peer plus the placement itself.
      // The old `po.through > docPeerFloor` compared the export's
      // floor for the ship's own peer, meaningless once the fork
      // rides another peer's history (a re-fork inherits the server's
      // counter): a freshly-authored re-push op sat ABOVE that floor,
      // so evidence advanced onto a span the inherited counter
      // already counted covered while the id was nowhere in the doc —
      // parking the placement gate forever (the stuck in-flight-push
      // fixture). An id the doc does not place is never "already
      // delivered".
      const po = write.pushOp;
      const poLanded =
        po !== undefined &&
        this.orderPlacedInDoc(write) &&
        (this.doc.frontiersToVV(this.doc.frontiers()).get(peer) ?? 0) >=
          po.through;
      if (
        po !== undefined &&
        po.peer === peer &&
        !poLanded &&
        po.through <= through
      ) {
        // PR #21 round 21 (thread 4845406562): this frame physically
        // carries a push op, so placement evidence ADVANCES to this
        // span — unconditionally. The old `keepOld` skip let a dead
        // fork's span outlive every re-push: the row kept consulting
        // superseded evidence (never covered, never window-decided)
        // while the bytes actually on the wire went unrecorded. An
        // uncovered OLD push span can still echo late, so it enters
        // the ghost model with its window stamped — order ghosts gate
        // closes there exactly as everywhere else, and the D4 landing
        // race's visible effect (a duplicate id) is closed by the
        // order-list repair.
        const prev = write.pushThrough;
        if (
          prev !== undefined &&
          (prev.peer !== peer || prev.through !== po.through) &&
          !this.docCovered(prev)
        ) {
          const gd = Date.now() + GHOST_GRACE_MS;
          const gkey = `${write.kind}:${write.id}`;
          const g = this.ghosts.get(gkey) ?? [];
          this.ghosts.set(
            gkey,
            g.concat({
              peer: prev.peer,
              through: prev.through,
              gen: prev.gen,
              text: write.text,
              orderInsert: true,
              // The pushThrough evidence record is the PLACEMENT's own
              // span: the push op is all it ever authored (round 23,
              // thread 4851849514 — placement may decide it).
              carriesText: false,
              decideAt: gd,
            }),
          );
        }
        write.pushThrough = {
          peer,
          through: po.through,
          gen: this.connGen,
          stampedAt: Date.now(),
        };
      }
    }
    // A scoped send carries the OTHER rows' staged ops as frame payload
    // regardless of the stamp filter — delivering them without letting
    // them stamp would fake-ack them; their own path re-sends (round-17,
    // thread 4835445978: the re-push must never ack a different row).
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
      // Round-17 (thread 4835445978): the row's PRESUMED-LOST debt
      // (its ghost retired on the quiet-window silence, never on
      // delivery) holds the row visible until the owed bytes'
      // equivalent actually ships. Retirement requires the span to be
      // covered on the doc AND a LIVE-generation send of this row to
      // have covered too: the re-issued write's echo — or the same
      // staging fork's superset reaching the doc, which physically
      // carries everything the fork ever staged, the owed bytes
      // included.
      if (write.debt !== undefined) {
        // The doc's coverage of the retired span is NOT delivery: a
        // span covers by LAMPORT ORDER, so a peer's causally-LATER op
        // at the same key (the late B landing as a live update) makes
        // the doc's VV span-cover the owed range while the server
        // never saw the presumed frame. Retirement requires THIS ROW's
        // own live-generation send to reach the doc — the real
        // re-issue's stamped span (which physically carries the owed
        // content on a fresh fork) — or, impossibly-late-but-honest,
        // the debt's own fork delivering. Either way the stamp must
        // be REAL (set by sendStaged's contribution gate, gen live).
        // A stamp earned by a REAL contribution (sendStaged's gate
        // stamps only rows whose own ops rode the frame) on the LIVE
        // generation, delivered. `stagedFrom` marks real authorship,
        // so a zero-op restage's inherited span never qualifies.
        // Round-17 fix: retirement requires THIS ROW's own
        // live-generation send (stamped by a REAL contribution —
        // sendStaged stamps migration/contribution rows only) to have
        // LANDED in the doc. Coverage of the row's current attempt is
        // the honest evidence: the attempt's span physically carries
        // the row's content (the fork staged it) and reaching the doc
        // means the server imported the frame that carried it.
        // Round 22 (thread 4851142181): a real live send clears the
        // debt only when the DEBT SPAN itself is decided — its bytes
        // covered the doc, or the attempt's fork physically carried it
        // (`debtSelfLanded` below). The rewrite rides a re-fork that
        // never saw the debt bytes: concurrent, fold-undecided, still
        // outrankable — same correction as `presumptionOwed`.
        const debtRealSend =
          write.activeAttempt !== undefined &&
          write.activeAttempt.gen === this.connGen &&
          this.syncedInDoc(write) &&
          this.docCovered(write.debt) &&
          (vv.get(write.activeAttempt.peer) ?? 0) >= write.activeAttempt.through;
        const debtSelfLanded =
          (vv.get(write.debt.peer) ?? 0) >= write.debt.through &&
          write.activeAttempt !== undefined &&
          write.activeAttempt.peer === write.debt.peer &&
          write.activeAttempt.through >= write.debt.through &&
          write.activeAttempt.gen === this.connGen;
        if (debtRealSend || debtSelfLanded) {
          write.debt = undefined;
          this.pruneResolvedRetained(key);
        }
      }
      // Round-17: the retained-span consultation runs BEFORE the
      // retire — `ghostOutcome` deletes the ghost record, and once
      // deleted `presumedLost` reads false forever, so a row standing
      // over an UNDELIVERED presumption must be judged against the
      // retained span first, or the settle closes it silently (the
      // exact strand the conversion exists to prevent).
      // Round-17 (thread 4835445978): an owed presumption is a live
      // obligation on the key — retired only on delivery evidence
      // (see `presumptionOwed`). Consulted BEFORE `ghostOutcome`
      // retires the ghost record: once deleted, `presumedLost` reads
      // false forever, so a row standing over an owed presumption
      // must be judged against the retained span first, or the
      // settle closes it silently — the exact strand the conversion
      // exists to prevent.
      // Round 23 (thread 4851849508): PRUNE, not blanket-delete —
      // `pruneResolvedRetained` already retires every span whose own
      // bytes are decided and keeps the rest owed; the old unconditional
      // delete destroyed the other spans' evidence here.
      const hadRetained = this.presumedSpans.has(key);
      const owedBefore = this.pruneResolvedRetained(key);
      const undeliveredBefore = owedBefore.length > 0;
      // PR #21 round 21 (thread 4845406575): one shared coverage
      // predicate for the ghost verdict AND the overwrite-risk gate
      // below — a covered ghost's span is IN the doc, so it is not a
      // late-arrival risk no matter what text it carries.
      const covered = (s: { peer: PeerID; through: number }) =>
        (vv.get(s.peer) ?? 0) >= s.through;
      let ghostVerdict = this.ghostOutcome(key, covered);
      // The retained presumption supplies the CONVERSION evidence
      // (`presumedLost`/`presumed`) — a row standing over an
      // undelivered presumption surfaces unsynced instead of closing.
      // It does NOT touch `settled`: after the window the presumption
      // is RETIRED (no live ghost), so the dead-bytes gate is open and
      // the row's closes stay reachable; the unsyncedHold is what
      // keeps it from deleting itself (measured: overriding `settled`
      // to true froze every later close of the row — the row stranded
      // unsynced for good).
      if (
        undeliveredBefore &&
        !ghostVerdict.presumedLost &&
        ghostVerdict.presumed === undefined
      ) {
        ghostVerdict = {
          settled: ghostVerdict.settled,
          presumedLost: true,
          presumed: owedBefore[0],
        };
      }
      // Round-17 (thread 4835438329): the presumption is a KEY-level
      // fact that OUTLIVES its ghost record — after the convert (or
      // any retire), a later settle re-reads the retained span so the
      // unsynced row's `presumedLost` holds and the row cannot close
      // silently over a late frame. Delivery retires the span (the
      // coverage close and the real-send clear below).
      if (
        ghostVerdict.settled &&
        ghostVerdict.presumed === undefined &&
        !ghostVerdict.presumedLost
      ) {
        const retained = this.pruneResolvedRetained(key);
        // Round-17 (thread 4835445978): LAMPORT coverage is NOT
        // delivery of the owed bytes. A span covers a range when the
        // doc contains an op at that counter OR any LATER one — a
        // peer's causally-later write at the same key (the late B
        // landing as a live update) makes the doc's VV "cover" the
        // presumed span while the server never saw the presumed
        // frame at all. The presumption re-publishes on UNDELIVERED
        // spans only, judged on the CONTENT: the doc holds the key's
        // presumed value (the entry the owed frame carried), or the
        // span's op content is unknown to the doc (a value the doc
        // never held — conservatively publish: silence + absent means
        // unproven).
        const owed = retained;
        if (owed.length > 0) {
          ghostVerdict = {
            settled: true,
            presumedLost: true,
            presumed: owed[0],
          };
        }
      }
      // A coverage close clears the key's presumption outright: the
      // lane state absorbs the late bytes and the owed content is
      // proven delivered — nothing unresolved remains under the key.
      // Only a FRESH presumption opens the gate; an inert retire
      // clears it. (Refresh-per-settle would let a later no-ghost
      // settle re-publish the span and re-open a closed debt —
      // measured: the ghost-dead-socket close regressed.)
      // The gate (an UNCOVERED presumption, whatever its row) blocks
      // other rows' dead-bytes closes under this key; a COVERED
      // presumption gates nothing — delivery happened. Debt clearing
      // must clear the gate too: an unsynced row closed by a real
      // send's coverage keeps the key's span published otherwise,
      // dead-locking sibling rows' dead-bytes closes forever.
      if (
        ghostVerdict.presumed &&
        !(this.presumedSpans.get(key) ?? []).some(
          (p) =>
            p.peer === ghostVerdict.presumed!.peer &&
            p.through === ghostVerdict.presumed!.through,
        )
      )
        this.presumedSpans.set(key, [
          ...(this.presumedSpans.get(key) ?? []),
          ghostVerdict.presumed,
        ]);
      // Round 22 (thread 4851142181): a published presumption resolves
      // on its OWN delivery evidence, at any settle — not only inside
      // a coverage close (whose extra gates can leave a delivered,
      // content-outranked span published forever while the correction
      // waits for a close that never opens).
      const spanHere = this.presumedSpans.get(key);
      const spanResolved =
        ghostVerdict.presumed === undefined &&
        spanHere !== undefined &&
        spanHere.length > 0 &&
        this.pruneResolvedRetained(key).length === 0;
      // PR #21 round 19 (Major): a ghost whose BYTES DIFFER from the
      // content this row would close on gates EVERY close, coverage
      // included — a foreign-fork covering frame does not physically
      // carry the ghost's bytes, so they can still land, outrank the
      // covering op under the Lamport fold, and replace the delivered
      // value after a silent close (finding #11's rewrite-lost order).
      // A ghost carrying the row's OWN current text can only ever
      // write that same text: its late arrival is content-inert what-
      // ever the fold rank, so it does not gate (round-5/round-12
      // doctrine: a coverage close must stay reachable while the
      // supersession bytes equal the intent). Order ghosts always
      // gate — a late insert churns placement, not just text. An
      // ungated text-equal ghost still ages out through the window
      // arm, and its coverage remains the delivery record.
      // PR #21 round 21 (thread 4845406575): a ghost the doc already
      // COVERS (same predicate `ghostOutcome` receives) physically
      // cannot land late — its span reached the doc, so it carries no
      // overwrite risk even when its text differs from the row's
      // intent; ghostOutcome keeps covered records in the list until
      // every sibling is decided, and counting them gated closes on
      // settled history. Only UNCOVERED ghosts gate.
      const overwriteRisk = (this.ghosts.get(key) ?? []).some(
        (s) => !covered(s) && (s.orderInsert === true || s.text !== write.text),
      );
      const ghostGateHolds = ghostVerdict.settled || !overwriteRisk;
      // Round-13 (thread 4828309073): an UNSYNCED row survives every
      // later settle — the converting close also deletes the ghost, so
      // from the NEXT settle on `presumedLost` reads false and the old
      // dead-bytes close deleted the row silently on the next sweep.
      // Only DELIVERY evidence (the row's own bytes covered) closes an
      // unsynced row; the user's Retry re-arms the normal paths.
      const unsyncedHold =
        (write.state === "unsynced" ||
          write.retryHeld === true ||
          // Round-17 (thread 4835438329): a flipped-back unsynced row
          // (repush / Retry transitions clear the state for the
          // restage) keeps its presumed-lost debt as a hold — a flip
          // is an intention to send, not delivery evidence. The hold
          // retires with a real live send (sendStaged) or coverage.
          write.debt !== undefined) &&
        !bytesLanded;
      if (
        write.activeAttempt !== undefined &&
        (bytesLanded || diedWithIntentHeld || attemptDead) &&
        // Round 22 (thread 4851110303, Major): a COVERAGE close must
        // additionally find the doc holding the row's intent. Coverage
        // proves the acked frame's bytes reached the doc; it does NOT
        // prove they WON the fold — a concurrent, higher-ranked send
        // can have landed under the ack, leaving the doc on the loser
        // while the old close deleted the row and the intent was
        // never reissued. A doc that does not match keeps the row
        // pending: the refork tail (restage + `sendStaged`) authors
        // the intent causally AFTER the landed winner and ships it as
        // an automatic correction — never a silent vanish.
        (!bytesLanded || this.syncedInDoc(write)) &&
        ghostGateHolds &&
        this.orderPlacedInDoc(write)
      ) {
        // The row's last send attempt is DECIDED — its span (which
        // carried the row's owed bytes) either reached the doc or died
        // with a socket whose replacement already caught up. A
        // text-only row's attempt span physically cannot carry an
        // order push (no such op was authored), so the placement
        // obligation only gates rows that ever authored one.
        // PR #21 round 19 (Major): the ghost gate above holds every
        // close whose content a differing ghost could still replace,
        // coverage included. Coverage proves the COVERING frame's
        // bytes; a ghost on a FOREIGN fork's span is not physically
        // carried by that frame (a re-fork's export starts on the new
        // fork), so a ghost whose text differs can still land and —
        // ranked above the covering op — replace the delivered value
        // after the row closed. Text-equal ghosts write the closing
        // content itself and ghosts on the covering fork retire on
        // coverage in this very settle, so those rows close exactly
        // as they did before.
        const owed = ghostVerdict.presumed;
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
          // PR #21 round 19: a row already surfaced as unsynced can
          // re-enter this branch on every later sweep tick; setting
          // stateDirty each pass repaints the tree every second with
          // nothing changed. The dirty flag belongs to the TRANSITION.
          if (write.state !== "unsynced") {
            write.state = "unsynced";
            this.stateDirty = true;
          }
        } else {
          // DELIVERY evidence closed this row (coverage, or the dead
          // attempt's span physically carried the bytes and the doc
          // holds the content). A debt of the row's OWN retired
          // presumption retires with the delivery — the user's intent
          // shipped. The ghost gate lives in the branch condition and
          // holds only LIVE ghosts; a RETIRED presumption leaves no
          // ghost-map record (round-16: its debt is held on the row),
          // so it never blocks this close.
          // PR #21 round 20 (thread 4845317521): coverage of the
          // CURRENT attempt proves THIS frame's bytes — it says nothing
          // about an owed presumption on a FOREIGN fork, whose bytes
          // are different content the doc never held. Clearing an OWED
          // span on A's coverage destroyed the only evidence that a
          // late B could still land and outrank the delivered A, and
          // the next sweep deleted the row silently (their steps 2-3,
          // verified against the branch nesting). The span now clears
          // only when nothing is owed under the key: an owed
          // presumption keeps the row visibly unsynced until delivery
          // resolves it — coverage of the owed bytes themselves, or a
          // real re-send's contribution (both below and in the debt
          // arm above) — never on the rewrite's coverage alone.
          if (bytesLanded && !ghostVerdict.presumedLost)
            this.pruneResolvedRetained(key);
          if (
            (write.state === "unsynced" || write.debt !== undefined) &&
            !this.syncedInDoc(write) &&
            hadRetained &&
            !undeliveredBefore &&
            (this.presumedSpans.get(key) ?? []).length === 0
          ) {
            // Round-20 correction arm: an UNSYNCED row whose OWED
            // presumption was UNDELIVERED at this settle's entry and is
            // no longer owed — the late bytes LANDED and their fold
            // rank beat the delivered rewrite — is not settled; it is
            // an owed CORRECTION. Re-arm it: the refork restage sees
            // the doc lacking the intent, authors a REAL op causally
            // AFTER the landed ghost bytes, and `sendStaged` ships the
            // correction immediately — the user's last intent wins the
            // merge the way a Retry would, without waiting for the
            // button. Narrowed to the SPAN-COVERED event on purpose:
            // a fresh timeout presumption (span just minted,
            // `undeliveredBefore` false at entry) and an unanswered
            // owed span must NOT fire it — firing there would
            // auto-retry every timeout sweep and loop the row
            // pending↔unsynced against a server that is not answering
            // (round-17 reserved that decision for the user's Retry
            // and the catch-up re-push). A doc-MATCHING unsynced row
            // (the silent-flip case) never reaches this branch's
            // effect either: `syncedInDoc` excludes it.
            write.state = "pending";
            write.debt = undefined;
            this.stateDirty = true;
          } else if (ghostVerdict.presumedLost || unsyncedHold) {
            if (write.state !== "unsynced") {
              write.state = "unsynced";
              this.stateDirty = true;
            }
          } else this.pending.delete(key);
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
        (ghostVerdict.settled || !overwriteRisk) &&
        (write.activeAttempt === undefined ||
          this.markDecided(key, write.activeAttempt, vv)) &&
        this.syncedInDoc(write)
      ) {
        // Same honesty rule as the close above: a no-op row whose ghost
        // retired on the quiet-window presumption (its earlier bytes
        // were PRESUMED lost, never proven) stays visible as unsynced
        // rather than silently vanishing under a possible late flip.
        if (ghostVerdict.presumedLost || unsyncedHold) {
          // Round-17 (thread 4835438329): an unsynced/hold/debt row
          // whose restage ships NOTHING stays visibly unsynced — B's
          // silent flip must not delete owed intent (the fleet would
          // sit on the late value with no correction pending).
          if (write.state !== "unsynced") {
            write.state = "unsynced";
            this.stateDirty = true;
          }
          write.debt = ghostVerdict.presumed ?? write.debt;
        } else this.pending.delete(key);
      }
    }
    // Order-list uniqueness repair (PR #21 round 20, thread
    // 4845314152): a create whose push rode a DEAD fork can land
    // AFTER the grace window and the re-push — the D4 doctrine
    // legalizes the race (catch-up cannot prove a dead send's
    // undeliverability, and holding the placement obligation forever
    // silently DROPS the placement when the bytes really died). The
    // repair closes the race's visible effect instead: on a quiet
    // doc, remove every LATER duplicate occurrence, keeping the
    // first position. The rule is computed from the shared synced
    // state, so concurrent repairing clients target the same element
    // and Loro merges their removes into one. The repair must fire on
    // the settle whose IMPORT created the duplicate — a plain live
    // frame, not only a catch-up re-fork — so a duplicate in the doc
    // triggers its own staging restage (the same fresh-fork machinery
    // `refork` runs; a clean doc never takes it). Deletes must be
    // authored against the CURRENT doc state, which is why the fork
    // refresh and the repair share one block. After catch-up import
    // the doc alone is authoritative, so the hook runs once
    // `catchupPending` has cleared.
    const dupes = !this.catchupPending && this.orderDuplicatesPresent();
    // Round 21 (thread 4845406562): a deadline that just closed can
    // open a parked placement — re-fork on that evidence too, so the
    // sweep tick itself restages and ships the missing push (no
    // external doc update may ever arrive to trigger a later refork).
    const owed = !this.catchupPending && this.placementOwedPresent();
    if (refork || dupes || owed) {
      this.staging = this.doc.fork();
      this.restageAll();
      const repaired = !this.catchupPending && this.repairOrderDuplicates();
      // A restaged row whose content the doc LACKS (e.g. catch-up left
      // the key at a superseded state that beat this client's rewrite)
      // now carries a real op on the fresh fork — push it immediately
      // instead of waiting for the next manual write or Retry: the
      // server otherwise sits on the losing content until then.
      // Terminates: a send records a watermark, so the next restage of
      // unchanged content re-exports from the doc's VV floor and carries
      // no op for that row (`through === 0` skip on an empty export).
      this.sendStaged();
      // A repair with no pending rows to stamp leaves `sendStaged`
      // unreachable (it sends only row frames); ship it as its own
      // lane frame — the server gate accepts order removes like any
      // all-opinion update.
      if (repaired && this.pending.size === 0) this.sendRepair();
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
    /** The ghost retired WITHOUT coverage — its span stays owed
     * under that key until its bytes land (round-17). */
    presumed?: GhostRecord;
  } {
    const g = this.ghosts.get(key);
    // Round-17 (thread 4835445978): a retired WITHOUT-coverage ghost
    // is an UNRESOLVED send — the server answered the frame with
    // silence, never with delivery. Record the presumption on the
    // ghost's own span: `markDecided` then treats that span as
    // undecidable forever, so no later settle can close a row on the
    // retired mark ("retain the unresolved-send uncertainty across
    // the sweep"). Coverage of the span remains the ONLY exit — the
    // ghost itself is deleted by the retire, so this does not hold
    // the gate; it holds the ROW.
    if (g === undefined || g.length === 0)
      return { settled: true, presumedLost: false };
    // A ghost is inert only when its BYTES are decided: COVERED by the
    // doc (its frame echoed), or a DEAD GENERATION past this
    // generation's catch-up AND past its quiet window (an uncovered
    // old mark that stays silent through the window is presumed lost
    // with its socket). No content-based proof: concluding "synced"
    // from a frame the server has not acked risks leaving the SERVER
    // on a superseded value — delivery evidence the server actually
    // saw is the only thing the client may trust.
    // PR #21 round 19 (Major): the window arm must NOT additionally
    // demand `gen < connGen`. A ghost record is by definition a
    // DISCARDED span (a live attempt lives in `sent`/`activeAttempt`,
    // never in this map), and a re-fork discards spans INSIDE the
    // live generation — requiring a generation change gave such a
    // discard no exit at all (neither coverage: the bytes died
    // unread; nor the window: the arm never opened), gating every
    // close forever. Catch-up stamping already made the window
    // reachable (decideAt) for every ghost alive at a catch-up.
    const now = Date.now();
    // PR #21 round 23 (thread 4851849508, Major): retirement is
    // PER-RECORD, not key-wide. The old `every()` gate demanded that
    // EVERY span be decided before ANY could retire — so a rolling
    // same-generation replacement (each new push mint carries a fresh
    // quiet window) held the older dead spans' retirement hostage
    // forever: their presumption was never published, and the row
    // closed silently while those bytes could still land. Each record
    // now decides its own fate on its own evidence — coverage, or its
    // own window elapsed; UNDECIDED records stay live ghosts, and the
    // settle's overwrite-risk gate keeps consulting them.
    const retired: GhostRecord[] = [];
    const live = g.filter((s) => {
      const decided =
        covered(s) ||
        (!this.catchupPending && s.decideAt !== undefined && now >= s.decideAt);
      if (decided) retired.push(s);
      return !decided;
    });
    if (retired.length === 0) return { settled: false, presumedLost: false };
    // PR #21 round 23: EVERY uncovered retired span survives as a
    // retention, not just the first. A key can accumulate several
    // unacknowledged sends (an unread create, then a rewrite whose
    // send also died); the old single-slot `set` OVERWROTE the first
    // retention with the second, so the lost span could still land at
    // a higher fold rank with no evidence anywhere gating a close.
    // Retentions merge per key until each span's own bytes are
    // decided (pruneResolvedRetained).
    const uncovered = retired.filter((s) => !covered(s));
    if (live.length === 0) this.ghosts.delete(key);
    else this.ghosts.set(key, live);
    if (uncovered.length > 0) {
      // Round-17: the presumption's ghost carries the row's INTENT
      // (ghosts are built from the superseded row), so the
      // delivery judgment can ask the content question even when
      // the row closed in the same settle.
      const prior = this.presumedSpans.get(key) ?? [];
      const merged = [...prior];
      for (const s of uncovered) {
        if (
          !merged.some(
            (m) => m.peer === s.peer && m.through === s.through && m.gen === s.gen,
          )
        )
          merged.push(s);
      }
      this.presumedSpans.set(key, merged);
    }
    return {
      // KEY-level honesty: once a send under this key was presumed
      // lost and never proven delivered, no settle under the key
      // may close a row silently — a late frame can still flip the
      // doc. The presumption ends with DELIVERY evidence (the span
      // covered by a real send, see the settle's retire) or the
      // user's discard/Retry. `settled` reports the ghost LIST being
      // empty; the overwrite-risk gate still consults live records.
      settled: live.length === 0,
      presumedLost: uncovered.length > 0,
      presumed: uncovered[0],
    };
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
    const flips = new Set<string>();
    for (const [key, write] of this.pending) {
      // Round-17: the reopen now flips held rows to `pending` with
      // their hold armed (the reopen is the automatic Retry — the
      // claim, not the evidence), so the owed set here is unsynced
      // rows PLUS rows whose hold/debt/presumption rides the flip:
      // those still owe a real re-issue. A plainly-pending row owes
      // nothing and is left alone.
      if (
        write.state !== "unsynced" &&
        write.retryHeld !== true &&
        write.debt === undefined &&
        !this.presumedSpans.has(key)
      )
        continue;
      // Ghost records still present ⇒ the bytes are NOT yet decided
      // (inside the quiet window): a fresh push could be outranked by
      // the late echo. The window decides it; the row stays visible.
      // Round-17 (thread 4835445978): release when every ghost under
      // the key carried the row's CURRENT intent — a late echo of
      // those bytes loses nothing to the identical re-issue (same
      // content, the higher Lamport of the fresh push simply wins the
      // fold), while the doc moving OFF that content means the
      // correction must ride now; a ghost of a DIFFERENT intent stays
      // parked (the outrank race is real there).
      const g = this.ghosts.get(key);
      if (g !== undefined && !g.every((r) => r.text === write.text)) continue;
      if (write.pushThrough !== undefined && this.sendInFlight(write)) {
        // The row's placement push is STILL in flight: restaging on
        // the fresh fork re-authors the order push (the `applyStaged`
        // push gate cannot see the op — it was authored by the
        // superseded send, not by the doc) and the replayed frame
        // makes the server fold a DUPLICATE placement. Park the row
        // through the refork like an undecided ghost; its own ack
        // settles it and the next window re-pushes it (round-17,
        // thread 4835445978 step 1 — the discard re-fork IS the
        // trigger).
        continue;
      }
      // Round-17 (threads 4835438329 / 4835445978): a row under a
      // RETIRED PRESUMPTION whose CONTENT still sits in the doc (the
      // server never saw the frame; our own bytes are what the
      // catch-up matched) re-pushes SILENTLY: re-enter the ghost
      // model as a live send of the CURRENT generation with a fresh
      // quiet window — the same protection a dead send gets inside
      // its window (close-holds, no fake send). No flip, no stamp: a
      // doc-matching restage would export zero ops and its stamp
      // would retire the presumption on a frame that carries nothing
      // — a fake answer to the server's silence (measured: exactly
      // what stranded the row). The row stays VISIBLE unsynced; the
      // presumption retires on the first evidence that actually
      // speaks: coverage (the late echo of the original send, or the
      // delivery of a real re-issue), or the window re-presuming.
      // A presumption whose CONTENT the doc no longer holds (the
      // late B landed) flips instead: the restage is a REAL op and
      // ships through the normal path.
      // Round-17 (thread 4835445978, convergence): the flip pays only
      // when the restage has REAL bytes to ship — the doc no longer
      // holds the row's intent (the late B landed, or the catch-up
      // moved placement the row never acked). When the doc still
      // MATCHES the row, the restage is a zero-op no-op: a flip would
      // spend the visible unsynced marker on a claim that ships
      // nothing (measured: unrelated updates churned owed rows into
      // hold-less-looking pending), so the row keeps its unsynced
      // visibility and owes the real re-issue; it flips the moment
      // content gives it something to say.
      // Round-17 (thread 4835445978, convergence): the flip claims a
      // live re-push, so it pays when the restage has REAL bytes (the
      // doc no longer holds the row's intent — the late correction
      // landed) OR the frame is this generation's CATCH-UP (the
      // observation that the server stayed silent; the reopen claim
      // then rides `pending` with the hold until the timeout sweep
      // re-surfaces it). A mid-stream unrelated update over a
      // content-matching unsynced row flips nothing: the row keeps
      // its visible marker and owes nothing new (measured: unrelated
      // churn flipped owed rows into plain-looking pending).
      // Round-17 (thread 4835445978, convergence): the flip claims a
      // live re-push and pays ONLY with real bytes — the doc no
      // longer holds the row's intent (the late correction moved it).
      // A content-matching restage exports no op (the VV floor makes
      // that exact), so flipping it would spend the visible unsynced
      // marker on an empty claim; such rows keep their visibility and
      // owe nothing until content changes. The reopen's own flip at
      // `onopen` (the retry CLAIM, hold-armed) covers the catch-up
      // moment; the timeout sweep re-surfaces anything unanswered.
      any = true;
      write.retryHeld = true;
      if (!this.syncedInDoc(write)) {
        flips.add(key);
        write.state = "pending";
      }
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
    // Round-17 (thread 4835445978): send the flipped rows ONLY. Their
    // real re-issue stamps normally (an eligible row whose content the
    // doc lacks exports a REAL op over the doc-VV floor — the late-B
    // legs re-push this way); an ineligible row's zero-op restage ships
    // nothing and keeps its hold visible.
    this.sendStaged(flips);
    // Round-17 (thread 4835438329): a flip is a CLAIM to retry, not
    // evidence. When the restage was a zero-op no-op nothing shipped
    // and `sendStaged` stamped nothing — the hold (armed by Retry or
    // reopen) survives, so the row goes back to VISIBLE unsynced.
    // Flipping it to hold-less pending exposed it to every later
    // settle: an UNRELATED update's settle deleted the row on the
    // retired ghost, and the late B then overwrote the lane with no
    // correction — the strand re-opened through the re-push itself.
    // A real re-issue clears the hold in `sendStaged` (new bytes on a
    // live generation — stamped or span-advanced), and the normal ack
    // path owns that row from there: the flip to `pending` STICKS and
    // the timeout sweep re-surfaces it if the bytes go unanswered.
    // (A doc-equal restage exports no op — the VV floor makes that
    // exact — but its span still physically carries every earlier
    // same-fork op, so an attempt rides the frame legitimately; the
    // silent case keeps its evidence through the span-advance or the
    // earlier held stamp.)
    for (const key of flips) {
      const write = this.pending.get(key);
      if (write !== undefined && write.state === "pending" && write.retryHeld === true)
        write.firstSent = Date.now();
    }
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
    // Row-level marks consult the SAME per-record deadline through
    // [`genLive`]: a stale-generation send or placement stays
    // decidable-incoming until its own window decides it, never
    // decided early by the catch-up import alone (PR #21 round 19 —
    // the same proof `ghostOutcome` runs on ghost-map records).
    for (const write of this.pending.values()) {
      for (const r of write.sent)
        if (r.gen < this.connGen && r.decideAt === undefined) r.decideAt = decideAt;
      const p = write.pushThrough;
      if (p !== undefined && p.gen < this.connGen && p.decideAt === undefined) p.decideAt = decideAt;
    }
  }

  /**
   * Is a retained PRESUMPTION still OWED? (Round 17, thread
   * 4835445978.) LAMPORT coverage (`vv >= through`) is no evidence of
   * delivery — any causally-later op at the same key makes the doc's
   * VV cover the presumed counters while the server may never have
   * seen the presumed frame. The honest evidence is the SPAN's own
   * delivery (`spanDelivered`).
   *
   * Round 22 (thread 4851142181): the old row-OPEN arm retired the
   * span on the ROW's own live-send coverage — but a rewrite authored
   * on a re-fork that never saw the presumed bytes is CONCURRENT with
   * them, not causally after: its coverage says nothing about the
   * fold, and the presumed frame can still land and outrank it (the
   * round-20 learning at 732-738 in those very terms). A rewrite's
   * coverage is therefore not span evidence; the span's own bytes are.
   */
  private presumptionOwed(key: string, s: GhostRecord): boolean {
    return !this.spanDelivered(key, s);
  }

  /**
   * Drop every RETAINED span whose own bytes are decided and return
   * those still owed (round 23, thread 4851849508: the presumption is
   * per-SPAN now — retiring one span must not delete the others).
   */
  private pruneResolvedRetained(key: string): GhostRecord[] {
    const retained = this.presumedSpans.get(key);
    if (retained === undefined || retained.length === 0) return [];
    const owed = retained.filter((p) => this.presumptionOwed(key, p));
    if (owed.length === 0) this.presumedSpans.delete(key);
    else if (owed.length !== retained.length) this.presumedSpans.set(key, owed);
    return owed;
  }

  /** Did a send mark's OWN bytes reach the syncing doc — its span
   *  covered (the doc holds that counter or a later one from the same
   *  fork)? Row state is irrelevant: only the span's own delivery
   *  decides it.
   *
   *  PR #21 round 26 (thread 4859593321, Major): CONTENT EQUALITY IS
   *  NOT delivery evidence for a text-bearing span. A peer (or the
   *  row's own re-issue on a re-fork) can author the SAME TEXT at a
   *  LOWER Lamport rank than the owed span: Loro folds concurrent map
   *  writes by Lamport timestamp, and a matching value does not
   *  identify the op that wrote it (loro.dev version deep dive). The
   *  old `doc.get(id) === s.text` arm retired the retention on that
   *  foreign write, ungated the close, and a late landing of the
   *  higher-ranked span then overwrote the correction under a deleted
   *  row — the silent intent loss every retire-gate exists to
   *  prevent. The span's exits are now: its OWN coverage, the
   *  push-only placement arm, and the RANK-CEILING arm (below) —
   *  value-identical bytes plus a fold ceiling that dominates the
   *  span's set-op rank, which makes any late landing inert. */
  private spanDelivered(key: string, s: GhostRecord): boolean {
    if (this.docCovered(s)) return true;
    if (s.orderInsert && s.carriesText === false) {
      const [kind, id] = key.split(":") as ["projects" | "sessions", string];
      // The span's OWN obligation is the placement: later rewrites of
      // the entry text do not retroactively change what the dead frame
      // owed, so a placed id IS the ack of those bytes even though the
      // CURRENT entry text differs from the span's snapshot (found by
      // the round-22 in-flight-push fixture: a push span minted at
      // `tip:null` under a later `tip:<block>` rewrite would otherwise
      // stay owed forever over a fully converged doc).
      const list = this.doc.getMovableList<string>(
        kind === "projects" ? "projects_order" : "sessions_order",
      );
      return list.toArray().map(String).includes(id);
    }
    // PR #21 round 26 (thread 4859593321, Major): the RANK-CEILING
    // exit — the sound form of the retired content-equality arm. Two
    // facts TOGETHER decide the span without its own coverage:
    //   (a) the doc already holds the span's exact bytes at the key,
    //       so a late landing re-writes at most the value that is
    //       already there — fold-idempotent for the winner; and
    //   (b) the doc's max Lamport rank reaches the span's set-op rank,
    //       so every op any client authors from a fork of THIS doc —
    //       every correction the row (or anyone) can still issue —
    //       ranks STRICTLY above the span and wins the fold.
    // Content equality ALONE (the arm this replaces) provided
    // neither: a foreign equal write at a LOWER rank retired the
    // retention, the row closed, and the higher-ranked span then
    // overwrote every later correction under a deleted row — the
    // silent intent loss the retention exists to prevent.
    if (s.carriesText !== true || s.lamport === undefined) return false;
    const [kind, id] = key.split(":") as ["projects" | "sessions", string];
    if (this.doc.getMap(kind).get(id) !== (s.sentText ?? s.text)) {
      return false;
    }
    const ceiling = this.docMaxRank();
    if (ceiling === undefined || ceiling < s.lamport) return false;
    if (!s.orderInsert) return true;
    // A push+text span owes BOTH obligations: the ceiling exit above
    // retires the text half (value-identical, fold-dominated); the
    // placement half decides exactly as the push-only arm does.
    const list = this.doc.getMovableList<string>(
      kind === "projects" ? "projects_order" : "sessions_order",
    );
    return list.toArray().map(String).includes(id);
  }

  /** The LAMPORT rank of one of the staging fork's own ops — the
   *  comparator Loro uses to fold concurrent map writes (higher
   *  Lamport wins; ties break on peer identity). Resolved from the
   *  fork's committed history at the ship (the stamp pass runs after
   *  the staging export, which flushes the commit). Undefined when
   *  the counter is unknown or the change cannot be resolved — the
   *  span then keeps the conservative coverage-only exit.
   *  PR #21 round 26 (thread 4859593321). */
  private forkOpRank(
    peer: PeerID,
    counter: number | undefined,
  ): number | undefined {
    if (counter === undefined) return undefined;
    try {
      const ch = this.staging.getChangeAt({ peer, counter });
      return ch.lamport + (counter - ch.counter);
    } catch {
      return undefined;
    }
  }

  /** The highest LAMPORT rank present in the syncing doc. Every op
   *  authored from a fork of THIS doc (any later correction, this
   *  lane's or another client's) ranks STRICTLY above it: the Lamport
   *  clock is monotone along causality, and the max-rank op of any
   *  history always sits on its frontier, so the scan is one
   *  `getChangeAt` per frontier entry. Undefined for an empty doc or
   *  an unresolvable frontier op (PR #21 round 26, thread
   *  4859593321). */
  private docMaxRank(): number | undefined {
    let max: number | undefined;
    for (const id of this.doc.frontiers()) {
      try {
        const ch = this.doc.getChangeAt(id);
        const rank = ch.lamport + (id.counter - ch.counter);
        if (max === undefined || rank > max) max = rank;
      } catch {
        return undefined;
      }
    }
    return max;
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
    key: string,
    s: { peer: PeerID; through: number; gen: number },
    vv: { get(peer: PeerID): number | undefined },
  ): boolean {
    // Round-17 (thread 4835445978): a send the quiet window PRESUMED
    // lost is not decided by the generation aging out — silence is
    // not delivery, and the presumption stands until the span's own
    // bytes land in the doc.
    // Round-17 (thread 4835445978): same content rule — a presumed
    // span is decided by DELIVERY of its bytes, not by generation
    // age or a LAMPORT-later op at the key covering the counter.
    const presumed = this.presumedSpans.get(key);
    if (
      presumed !== undefined &&
      presumed.some(
        (p) =>
          p.peer === s.peer && p.through === s.through && this.presumptionOwed(key, p),
      )
    )
      return false;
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
        for (const [key, write] of this.pending) {
          // Round-17 (threads 4835438329 / 4835445978 / 4834281849):
          // the reopen is the automatic Retry. The hold (armed here,
          // retired only by a live-generation REAL send in
          // `sendStaged`) protects rows whose bytes are unproven:
          // unsynced rows, rows carrying a presumed-lost debt, and
          // rows standing under a live PRESUMPTION (the quiet window
          // answered the server's frame with silence). The flip to
          // `pending` runs for every row — the reopen is a retry
          // CLAIM, and the visible states ride the hold: an owed row
          // that ships nothing re-surfaces unsynced at the timeout
          // sweep (never silently closed: the settle converts
          // dead-bytes closes to the unsynced posture while the
          // presumption or hold stands).
          if (
            write.state === "unsynced" ||
            write.debt !== undefined ||
            this.presumedSpans.has(`${write.kind}:${write.id}`)
          )
            write.retryHeld = true;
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
        const wasCatchup = this.catchupPending;
        if (wasCatchup) this.stampGhostGrace();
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
