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
 * Abandonment is the hard half, because a repaint moves focus too:
 * - `focusout` ARMS a cancel rather than cancelling — `replaceChildren`
 *   detaches the focused node (focusout) BEFORE `renderTree` restores
 *   focus (focusin). An already-restored focus (identity re-checked at
 *   focusout time) skips the arming, so the guard holds on engines that
 *   order the two events the other way.
 * - `focusin` DISARMS only when the same identity regains focus: focus
 *   returning to a DIFFERENT control abandons the press.
 * - Any `pointerdown` abandons outright: a press interrupted by the
 *   mouse must never fire on release (the click itself already acted),
 *   covering "leave the tree, click back onto the same button, release".
 * - keyup still requires the identity to hold focus (final guard) and any
 *   non-Space keydown on the tree abandons (Tab et al.).
 */

type ClickTarget = { click(): void };

type HostEventKind = "keydown" | "keyup" | "focusout" | "focusin";

type PressHost = {
  addEventListener(type: HostEventKind, cb: (ev: unknown) => void): void;
  querySelector(sel: string): ClickTarget | null;
};

type PointerAbortSource = {
  addEventListener(type: "pointerdown", cb: () => void): void;
};

type KeyEventLike = {
  key: string;
  target: unknown;
  preventDefault(): void;
};

/** The focused element, for the repaint-ordering and keyup focus checks. */
type FocusedReader = () => unknown;

/** The BUTTON carrying the element's `data-focus-key` identity, or null
 * when it is not one of our row controls. */
function identityOf(target: unknown): string | null {
  if (typeof target !== "object" || target === null) return null;
  const el = target as { closest?(sel: string): unknown };
  if (typeof el.closest !== "function") return null;
  const control = el.closest("[data-focus-key]") as
    | { dataset?: Record<string, string | undefined>; tagName?: string }
    | null;
  if (!control || control.tagName !== "BUTTON") return null;
  return control.dataset?.focusKey ?? null;
}

/**
 * Wire Space-press re-pairing on a container hosting rebuilt rows. The
 * container marks focusable controls with `data-focus-key` identities
 * stable across repaints (see `wireRow`); `focused` reports the document's
 * currently focused element; `pointerAbort` (window) cancels presses
 * interrupted by any pointer interaction.
 */
export function wireSpaceActivation(
  host: PressHost,
  focused: FocusedReader,
  pointerAbort: PointerAbortSource,
): void {
  let pressedKey: string | null = null;
  // Focus left and has not come back to the same identity: abandoned,
  // unless the exit was the repaint's own detach-restore.
  let cancelArmed = false;

  const abandon = () => {
    pressedKey = null;
    cancelArmed = false;
  };

  host.addEventListener("keydown", (raw) => {
    const ev = raw as KeyEventLike;
    if (ev.key !== " ") {
      // Any other key (Tab, Enter, arrows) abandons an undecided press.
      abandon();
      return;
    }
    const key = identityOf(ev.target);
    if (key === null) return;
    // Stop the browser's own keyup activation on the (possibly stale)
    // keydown node; we deliver the click ourselves on keyup.
    ev.preventDefault();
    cancelArmed = false;
    pressedKey = key;
  });

  host.addEventListener("focusout", () => {
    if (pressedKey === null) return;
    // Repaint ordering guard: if focus already sits on the same identity
    // (a focusin beat this focusout), the excursion is over — no arm.
    if (focused() !== null && identityOf(focused()) === pressedKey) return;
    cancelArmed = true;
  });

  host.addEventListener("focusin", (raw) => {
    if (pressedKey === null) return;
    const key = identityOf((raw as { target: unknown }).target);
    if (key === pressedKey && cancelArmed) {
      cancelArmed = false; // the repaint's restored node: press survives
      return;
    }
    if (key !== pressedKey) abandon(); // focus landed on a different control
  });

  pointerAbort.addEventListener("pointerdown", () => abandon());

  host.addEventListener("keyup", (raw) => {
    const ev = raw as KeyEventLike;
    if (ev.key !== " ") return;
    const key = pressedKey;
    const armed = cancelArmed;
    abandon();
    if (key === null || armed) return;
    // The node currently holding this identity — the rebuild's replacement
    // if there was one, the original otherwise. It activates only while it
    // still holds focus: an identity that lost focus without arming (or
    // never regained it) must not fire.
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
