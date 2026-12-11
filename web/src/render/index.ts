// Public seam of the render module (design D2/D5): `renderMessage(el, text,
// opts)` renders one message's model text into `el` through the shared
// pipeline — committed blocks and the transient pane both call it; the pane
// passes {repair: true} for fence repair. Implemented in tasks 3.1–3.2.
export interface RenderMessageOptions {
  /** Display-side fence repair for in-flight text (never touches stored
   * bytes, never round-trips anywhere). */
  repair?: boolean;
}

export function renderMessage(el: HTMLElement, text: string, opts?: RenderMessageOptions): void {
  void el;
  void text;
  void opts;
  throw new Error("render: pipeline implemented in tasks 3.1–3.2");
}
