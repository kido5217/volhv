// Space-activation re-pairing across repaints (#7298). The web test env
// is node-only (no jsdom), so these drive wireSpaceActivation through the
// same hand-built-facade style inspect.test.ts uses for the renderer.

import { describe, expect, it } from "vitest";

import { wireSpaceActivation } from "../src/spaceActivation";

type Listener = (ev: unknown) => void;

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

  addEventListener(type: "keydown" | "keyup", cb: Listener): void {
    const list = this.listeners.get(type) ?? [];
    list.push(cb);
    this.listeners.set(type, list);
  }

  querySelector(sel: string): FakeButton | null {
    const m = /^\[data-focus-key="(.+)"\]$/.exec(sel);
    if (m === null) return null;
    return this.current !== null && this.current.dataset.focusKey === m[1] ? this.current : null;
  }

  dispatch(type: "keydown" | "keyup", ev: unknown): void {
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

function setup(): { host: FakeHost; focused: { el: FakeButton | null }; btn: FakeButton } {
  const host = new FakeHost();
  const btn = new FakeButton("sessions:01 title");
  host.current = btn;
  const focused = { el: btn as FakeButton | null };
  wireSpaceActivation(host, () => focused.el);
  return { host, focused, btn };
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

  it("lands the activation on the REPLACEMENT node when a repaint swaps it mid-press", () => {
    const { host, focused, btn } = setup();
    host.dispatch("keydown", keyEvent(" ", btn));
    // renderTree(): old node detached, fresh node carries the identity,
    // focus restored to the fresh node — all before the release.
    const fresh = new FakeButton("sessions:01 title");
    host.current = fresh;
    focused.el = fresh;
    host.dispatch("keyup", keyEvent(" ", fresh));
    expect(btn.clicks).toBe(0); // the detached original never fires
    expect(fresh.clicks).toBe(1); // the press lands on its replacement
  });

  it("cancels the press when focus moved elsewhere by release", () => {
    const { host, focused, btn } = setup();
    host.dispatch("keydown", keyEvent(" ", btn));
    focused.el = null; // focus left the tree (e.g. a mouse click elsewhere)
    host.dispatch("keyup", keyEvent(" ", btn));
    expect(btn.clicks).toBe(0);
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
