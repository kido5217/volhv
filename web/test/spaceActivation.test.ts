// Space-activation re-pairing across repaints (#7298). The web test env
// is node-only (no jsdom), so these drive wireSpaceActivation through the
// same hand-built-facade style inspect.test.ts uses for the renderer.

import { describe, expect, it } from "vitest";

import { wireSpaceActivation } from "../src/spaceActivation";

type Listener = (ev: unknown) => void;
type HostKind = "keydown" | "keyup" | "focusout" | "focusin";

class FakeButton {
  readonly tagName = "BUTTON";
  readonly dataset: { focusKey: string };
  clicks = 0;

  constructor(focusKey: string) {
    this.dataset = { focusKey };
  }

  closest(sel: string): FakeButton | null {
    return sel === "[data-focus-key]" ? this : null;
  }

  click(): void {
    this.clicks += 1;
  }
}

class FakeHost {
  private readonly listeners = new Map<string, Listener[]>();
  /** The node currently carrying the identity under test. */
  current: FakeButton | null = null;

  addEventListener(type: HostKind, cb: Listener): void {
    const list = this.listeners.get(type) ?? [];
    list.push(cb);
    this.listeners.set(type, list);
  }

  contains(node: unknown): boolean {
    return node === this.current;
  }

  querySelector(sel: string): FakeButton | null {
    const m = /^\[data-focus-key="(.+)"\]$/.exec(sel);
    if (m === null) return null;
    return this.current !== null && this.current.dataset.focusKey === m[1] ? this.current : null;
  }

  dispatch(type: HostKind, ev: unknown): void {
    for (const cb of this.listeners.get(type) ?? []) cb(ev);
  }
}

class FakeWindow {
  private readonly listeners = new Map<string, Listener[]>();

  addEventListener(type: "pointerdown" | "keydown", cb: Listener): void {
    const list = this.listeners.get(type) ?? [];
    list.push(cb);
    this.listeners.set(type, list);
  }

  dispatch(type: "pointerdown" | "keydown", ev: unknown = {}): void {
    for (const cb of this.listeners.get(type) ?? []) cb(ev);
  }
}

function keyEvent(key: string, target: unknown): { key: string; target: unknown; prevented: boolean; preventDefault(): void } {
  return {
    key,
    target,
    prevented: false,
    preventDefault() {
      this.prevented = true;
    },
  };
}

function setup(): {
  host: FakeHost;
  win: FakeWindow;
  focused: { el: FakeButton | null };
  btn: FakeButton;
} {
  const host = new FakeHost();
  const win = new FakeWindow();
  const btn = new FakeButton("sessions:01 title");
  host.current = btn;
  const focused = { el: btn as FakeButton | null };
  wireSpaceActivation(host, () => focused.el, win);
  return { host, win, focused, btn };
}

/** The repaint's detach-restore focus excursion, in DOM order: focusout
 * for the detached node, focusin for a DIFFERENT node carrying the
 * identity (renderTree never reuses nodes). */
function repaint(host: FakeHost, focused: { el: FakeButton | null }, oldBtn: FakeButton): FakeButton {
  const fresh = new FakeButton(oldBtn.dataset.focusKey);
  host.current = fresh;
  focused.el = null; // focus sits on <body> by the time focusout dispatches
  host.dispatch("focusout", { target: oldBtn }); // arms the cancel
  focused.el = fresh; // renderTree restores focus by identity
  host.dispatch("focusin", { target: fresh }); // replacement must clear it
  return fresh;
}

describe("wireSpaceActivation", () => {
  it("activates a plain Space press on keyup, exactly once", () => {
    const { host, btn } = setup();
    const down = keyEvent(" ", btn);
    host.dispatch("keydown", down);
    expect(down.prevented).toBe(true); // native keyup activation suppressed
    host.dispatch("keyup", keyEvent(" ", btn));
    expect(btn.clicks).toBe(1);
  });

  it("lands the activation on the REPLACEMENT node across a repaint mid-press", () => {
    const { host, focused, btn } = setup();
    host.dispatch("keydown", keyEvent(" ", btn));
    const fresh = repaint(host, focused, btn);
    host.dispatch("keyup", keyEvent(" ", fresh));
    expect(btn.clicks).toBe(0); // the detached original never fires
    expect(fresh.clicks).toBe(1); // the press lands on its replacement
  });

  it("survives a repaint that orders focusin before focusout", () => {
    const { host, focused, btn } = setup();
    host.dispatch("keydown", keyEvent(" ", btn));
    const fresh = new FakeButton(btn.dataset.focusKey);
    host.current = fresh;
    focused.el = fresh; // focus restored first (deferred focusout order)
    host.dispatch("focusin", { target: fresh }); // different node, same identity
    host.dispatch("focusout", { target: btn }); // late event for the old node
    host.dispatch("keyup", keyEvent(" ", fresh));
    expect(fresh.clicks).toBe(1);
  });

  it("cancels a focus excursion without a pointer event: code moves focus to an input and back to the SAME node", () => {
    const { host, focused, btn } = setup();
    host.dispatch("keydown", keyEvent(" ", btn));
    focused.el = null; // inputEl.focus() — input focused when focusout dispatches
    host.dispatch("focusout", { target: btn }); // arms the cancel
    focused.el = btn;
    host.dispatch("focusin", { target: btn }); // SAME node back — no rebuild happened
    host.dispatch("keyup", keyEvent(" ", btn));
    expect(btn.clicks).toBe(0); // only a replacement NODE can prove a rebuild
  });

  it("cancels when focus leaves the tree and never returns", () => {
    const { host, focused, btn } = setup();
    host.dispatch("keydown", keyEvent(" ", btn));
    focused.el = null; // focus moved outside before focusout dispatches
    host.dispatch("focusout", { target: btn }); // arms the cancel
    host.dispatch("keyup", keyEvent(" ", btn));
    expect(btn.clicks).toBe(0);
  });

  it("cancels a press interrupted by any pointer interaction", () => {
    const { host, win, btn } = setup();
    host.dispatch("keydown", keyEvent(" ", btn));
    win.dispatch("pointerdown"); // a mouse click anywhere while Space is held
    host.dispatch("keyup", keyEvent(" ", btn));
    expect(btn.clicks).toBe(0);
  });

  it("cancels the reviewer case: leave the tree, click back onto the same button, release", () => {
    const { host, win, focused, btn } = setup();
    host.dispatch("keydown", keyEvent(" ", btn));
    focused.el = null; // a click moved focus to an input before focusout
    host.dispatch("focusout", { target: btn });
    win.dispatch("pointerdown"); // the click that returns focus is a pointer event
    focused.el = btn;
    host.dispatch("focusin", { target: btn });
    host.dispatch("keyup", keyEvent(" ", btn));
    expect(btn.clicks).toBe(0); // the click already acted; release must not double-fire
  });

  it("the outside-tree keystroke is the cancel: identical sequences differ only by the keydown", () => {
    const returnOnReplacement = (withOutsideKey: boolean): number => {
      const { host, win, focused, btn } = setup();
      host.dispatch("keydown", keyEvent(" ", btn));
      focused.el = null; // focus parks on an input before focusout dispatches
      host.dispatch("focusout", { target: btn });
      if (withOutsideKey) win.dispatch("keydown", keyEvent("x", { closest: () => null }));
      const fresh = new FakeButton(btn.dataset.focusKey); // focus returns to a REPLACEMENT node
      host.current = fresh;
      focused.el = fresh;
      host.dispatch("focusin", { target: fresh }); // replacement identity alone keeps the press
      host.dispatch("keyup", keyEvent(" ", fresh));
      return fresh.clicks;
    };
    expect(returnOnReplacement(false)).toBe(1); // rebuild-return keeps it…
    expect(returnOnReplacement(true)).toBe(0); // …the outside keypress kills it
  });

  it("auto-repeat of a CANCELED press cannot silently re-arm it", () => {
    const { host, win, btn } = setup();
    host.dispatch("keydown", keyEvent(" ", btn)); // takes ownership
    win.dispatch("pointerdown"); // mouse round-trip cancels
    const rep = keyEvent(" ", btn);
    (rep as { repeat?: boolean }).repeat = true; // browser auto-repeat while held
    host.dispatch("keydown", rep);
    expect(rep.prevented).toBe(true); // repeat stays suppressed…
    host.dispatch("keyup", keyEvent(" ", btn));
    expect(btn.clicks).toBe(0); // …and must never re-own the press
  });

  it("does not abandon on window keydowns from INSIDE the tree (containment)", () => {
    const { host, win, btn } = setup();
    host.dispatch("keydown", keyEvent(" ", btn));
    win.dispatch("keydown", keyEvent(" ", btn)); // the tree's own repeat event
    host.dispatch("keyup", keyEvent(" ", btn));
    expect(btn.clicks).toBe(1);
  });

  it("cancels when focus returns to a DIFFERENT control", () => {
    const { host, focused, btn } = setup();
    host.dispatch("keydown", keyEvent(" ", btn));
    const other = new FakeButton("sessions:02 title");
    focused.el = null;
    host.dispatch("focusout", { target: btn });
    focused.el = other;
    host.dispatch("focusin", { target: other });
    host.dispatch("keyup", keyEvent(" ", other));
    expect(btn.clicks).toBe(0);
    expect(other.clicks).toBe(0);
  });

  it("abandons an undecided press when another key lands mid-press", () => {
    const { host, btn } = setup();
    host.dispatch("keydown", keyEvent(" ", btn));
    host.dispatch("keydown", keyEvent("Tab", btn));
    host.dispatch("keyup", keyEvent(" ", btn));
    expect(btn.clicks).toBe(0);
  });

  it("never fires a press twice across repeated releases", () => {
    const { host, btn } = setup();
    host.dispatch("keydown", keyEvent(" ", btn));
    host.dispatch("keyup", keyEvent(" ", btn));
    host.dispatch("keyup", keyEvent(" ", btn)); // stray repeat release
    expect(btn.clicks).toBe(1);
  });

  it("leaves presses outside row controls to native behavior", () => {
    const { host, btn } = setup();
    const input = { closest: () => null }; // not a row control
    const down = keyEvent(" ", input);
    host.dispatch("keydown", down);
    expect(down.prevented).toBe(false);
    host.dispatch("keyup", keyEvent(" ", input));
    expect(btn.clicks).toBe(0);
  });

  it("does not intercept Enter (native keydown activation)", () => {
    const { host, btn } = setup();
    const down = keyEvent("Enter", btn);
    host.dispatch("keydown", down);
    expect(down.prevented).toBe(false);
    host.dispatch("keyup", keyEvent("Enter", btn));
    expect(btn.clicks).toBe(0);
  });

  it("ignores presses on non-button controls (rows are not focusable)", () => {
    const { host, btn } = setup();
    const row = {
      tagName: "DIV",
      dataset: { focusKey: "sessions:01 row" },
      closest: (sel: string) => (sel === "[data-focus-key]" ? row : null),
    };
    const down = keyEvent(" ", row);
    host.dispatch("keydown", down);
    expect(down.prevented).toBe(false);
    host.dispatch("keyup", keyEvent(" ", row));
    expect(btn.clicks).toBe(0);
  });
});
