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
 * A press abandoned by moving focus elsewhere never fires: at keyup the
 * replacement only activates while it actually holds focus. (A focusout
 * listener cannot express this — a repaint detaches the focused node and
 * fires focusout BEFORE `renderTree` restores focus to the replacement.)
 */

type ClickTarget = { click(): void };

type PressHost = {
  addEventListener(type: "keydown" | "keyup", cb: (ev: unknown) => void): void;
  querySelector(sel: string): ClickTarget | null;
};

type KeyEventLike = {
  key: string;
  target: unknown;
  preventDefault(): void;
};

/** The focused element, for the keyup focus check. */
type FocusedReader = () => unknown;

/** The BUTTON carrying the event target's `data-focus-key` identity, or
 * null when the press did not land on one of our row controls. */
function pressedIdentity(target: unknown): string | null {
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
 * currently focused element.
 */
export function wireSpaceActivation(host: PressHost, focused: FocusedReader): void {
  let pressedKey: string | null = null;

  host.addEventListener("keydown", (raw) => {
    const ev = raw as KeyEventLike;
    if (ev.key !== " ") {
      // Any other key (Tab, Enter, arrows) abandons an undecided press.
      pressedKey = null;
      return;
    }
    const key = pressedIdentity(ev.target);
    if (key === null) return;
    // Stop the browser's own keyup activation on the (possibly stale)
    // keydown node; we deliver the click ourselves on keyup.
    ev.preventDefault();
    pressedKey = key;
  });

  host.addEventListener("keyup", (raw) => {
    const ev = raw as KeyEventLike;
    if (ev.key !== " ") return;
    const key = pressedKey;
    pressedKey = null;
    if (key === null) return;
    // The node currently holding this identity — the rebuild's replacement
    // if there was one, the original otherwise. It activates only while it
    // still holds focus: focus moved elsewhere cancels the press (ARIA's
    // blur-cancel), which a focusout listener cannot express mid-repaint.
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
