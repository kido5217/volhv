/**
 * Space-activation repair across tree repaints (#7298).
 *
 * A native button pairs its Space keyup click with the node that took the
 * keydown. `renderTree()` replaces every node on each doc change, so a peer
 * write landing between keydown and keyup detaches the pressed button and
 * the activation vanishes — the press is silently dropped. This re-pairs
 * the press by identity: keydown records the control's `data-focus-key`
 * (and stops the native activation with preventDefault); keyup clicks the
 * node CURRENTLY carrying that identity. Release semantics stay native
 * (activation on keyup, Enter untouched); only a mid-press replacement
 * changes outcome, and it changes to "activation lands".
 *
 * Abandonment is the hard half, because a repaint moves focus too. The
 * discriminator between a repaint and a programmatic focus excursion is
 * the NODE OBJECT: `renderTree` never reuses nodes — focus returning to a
 * DIFFERENT element carrying the SAME identity can only be the repaint's
 * restored replacement; the same node object regaining focus means code
 * (or the user) left and came back, which abandons the press.
 * - `focusout` ARMS a cancel; `replaceChildren` detaches the focused node
 *   (focusout) BEFORE `renderTree` restores focus (focusin). An
 *   already-restored focus (identity re-checked at focusout time) skips
 *   arming, so the guard holds on engines that order the two events back
 *   to front.
 * - `focusin` DISARMS only for a different node with the same identity
 *   (the replacement, adopted as the new pressed node); the same object
 *   or any other control abandons.
 * - Any window `pointerdown` abandons: a release after a mouse round-trip
 *   must not double-fire behind the click that already acted.
 * - Any window `keydown` outside the tree abandons: focus parked on an
 *   input while Space is held means the user is typing elsewhere, and the
 *   tree's container listener cannot see those keys.
 * - keyup still requires the identity to hold focus (final guard).
 */

type ClickTarget = { click(): void };

type HostEventKind = "keydown" | "keyup" | "focusout" | "focusin";

type PressHost = {
  addEventListener(type: HostEventKind, cb: (ev: unknown) => void): void;
  querySelector(sel: string): ClickTarget | null;
  contains(node: unknown): boolean;
};

type AbortSource = {
  addEventListener(type: "pointerdown" | "keydown", cb: (ev: unknown) => void): void;
};

type KeyEventLike = {
  key: string;
  target: unknown;
  repeat?: boolean;
  preventDefault(): void;
};

/** The focused element, for the repaint-ordering and keyup focus checks. */
type FocusedReader = () => unknown;

interface Control {
  key: string;
  el: unknown;
}

/** The BUTTON carrying a `data-focus-key` identity for this element (or
 * its nearest such ancestor), or null when it is not one of our controls. */
function controlOf(target: unknown): Control | null {
  if (typeof target !== "object" || target === null) return null;
  const el = target as { closest?(sel: string): unknown };
  if (typeof el.closest !== "function") return null;
  const control = el.closest("[data-focus-key]") as
    | { dataset?: Record<string, string | undefined>; tagName?: string }
    | null;
  if (!control || control.tagName !== "BUTTON") return null;
  const key = control.dataset?.focusKey;
  return key === undefined ? null : { key, el: control };
}

/**
 * Wire Space-press re-pairing on a container hosting rebuilt rows. The
 * container marks focusable controls with `data-focus-key` identities
 * stable across repaints (see `wireRow`); `focused` reports the document's
 * currently focused element; `aborts` (the window) delivers pointer and
 * key events from anywhere in the page.
 */
export function wireSpaceActivation(
  host: PressHost,
  focused: FocusedReader,
  aborts: AbortSource,
): void {
  let pressedKey: string | null = null;
  let pressedNode: unknown = null;
  // Focus left and has not come back on a replacement of the same
  // identity: abandoned, unless the exit was the repaint's detach-restore.
  let cancelArmed = false;

  const abandon = () => {
    pressedKey = null;
    pressedNode = null;
    cancelArmed = false;
  };

  host.addEventListener("keydown", (raw) => {
    const ev = raw as KeyEventLike;
    if (ev.key !== " ") {
      // Any other key (Tab, Enter, arrows) abandons an undecided press.
      abandon();
      return;
    }
    const control = controlOf(ev.target);
    if (control === null) return;
    // Stop the browser's own keyup activation on the (possibly stale)
    // keydown node; we deliver the click ourselves on keyup.
    ev.preventDefault();
    if (ev.repeat) {
      // Auto-repeat re-issues keydown while Space is held. Suppression is
      // above, but STATE IS NOT: a press already decided (owned, or
      // canceled and cleared) must survive every repeat untouched.
      // Re-recording here would re-take ownership of a press that a
      // pointer round-trip just canceled, and re-clearing `cancelArmed`
      // would un-arm a live cancellation — releasing Space would then
      // click a control whose press the user aborted.
      return;
    }
    pressedKey = control.key;
    pressedNode = control.el;
    cancelArmed = false;
  });

  host.addEventListener("focusout", () => {
    if (pressedKey === null) return;
    // Repaint ordering guard: if focus already sits on the pressed
    // identity (a focusin beat this focusout), the excursion is over —
    // no arm; the focusin already judged or adopted the node.
    const f = focused();
    if (f !== null && controlOf(f)?.key === pressedKey) return;
    cancelArmed = true;
  });

  host.addEventListener("focusin", (raw) => {
    if (pressedKey === null) return;
    const control = controlOf((raw as { target: unknown }).target);
    if (control !== null && control.key === pressedKey && control.el !== pressedNode) {
      // A DIFFERENT node with the same identity: only renderTree's
      // replacement can present that. The press survives; the
      // replacement becomes the pressed node.
      cancelArmed = false;
      pressedNode = control.el;
      return;
    }
    // Same object back (a focus round-trip with no rebuild), a different
    // control, or a non-control: abandoned.
    abandon();
  });

  aborts.addEventListener("pointerdown", () => abandon());

  aborts.addEventListener("keydown", (raw) => {
    if (pressedKey === null) return;
    const target = (raw as { target: unknown }).target;
    if (!host.contains(target)) abandon(); // typing outside the tree
  });

  host.addEventListener("keyup", (raw) => {
    const ev = raw as KeyEventLike;
    if (ev.key !== " ") return;
    const key = pressedKey;
    const armed = cancelArmed;
    abandon();
    if (key === null || armed) return;
    // The node currently holding this identity — the rebuild's replacement
    // if there was one, the original otherwise. It activates only while it
    // still holds focus.
    const next = host.querySelector(`[data-focus-key="${cssEscape(key)}"]`);
    if (next !== null && focused() === next) next.click();
  });
}

/** CSS.escape without assuming the global in non-browser hosts (tests). */
function cssEscape(value: string): string {
  const css = (globalThis as { CSS?: { escape?(v: string): string } }).CSS;
  if (css?.escape) return css.escape(value);
  return value.replace(/["\\]/g, "\\$&");
}
