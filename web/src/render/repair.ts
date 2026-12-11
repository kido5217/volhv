// Display-side fence repair (design D5): in-flight model text that ends
// inside an open code fence is display-repaired — for PARSING ONLY — by
// appending the closing fence the CommonMark container rules demand, so
// the partial fence arrives as a `code` node the router can mark
// `streaming` (code view, no engine call) instead of raw fence-syntax
// text. Stored bytes are never touched: this runs on the display copy
// before parse, and the repaired flag only turns true when a closer was
// actually appended (a pane whose last fence already closed hydrates
// normally). Nested case included: the scanner re-reads each line's
// container prefix (blockquotes, single-level list markers), so the
// appended closer carries the `> ` / `- ` prefix the open fence sits in.
//
// Acknowledged settled edge: a fence open inside a nested list continuation
// (deeper indentation than the marker prefix) is not detected; the worst
// outcome is one transient batch showing fence text, self-healing on the
// next token — repair is display-only and never persists.

export interface RepairResult {
  /** Text to parse: `text`, or `text` plus an appended closing fence. */
  readonly text: string;
  /** True iff a closer was appended — only then may the last routed fence
   * carry data-render-state="streaming". */
  readonly opened: boolean;
}

const OPEN_FENCE = /^(?: {0,3})(`{3,}|~{3,})(.*)$/;
const CLOSE_FENCE = /^(?: {0,3})(`{3,}|~{3,})[ \t]*$/;
// One CommonMark container-marker run: blockquote markers and simple
// (unordered or ordered) list-item markers, with their canonical spacing.
const MARKER = /(?: {0,3}> ?| {0,3}[-+*] | {0,3}\d{1,3}[.)] )/;

function splitContainerPrefix(line: string): { prefix: string; body: string } {
  let i = 0;
  for (;;) {
    const rest = MARKER.exec(line.slice(i));
    if (rest === null || rest.index !== 0) break;
    i += rest[0].length;
  }
  return { prefix: line.slice(0, i), body: line.slice(i) };
}

export function repairOpenFence(text: string): RepairResult {
  let open: { fence: string; prefix: string } | null = null;
  for (const line of text.split("\n")) {
    const { prefix, body } = splitContainerPrefix(line);
    if (open === null) {
      const m = OPEN_FENCE.exec(body);
      // A backtick fence's info string may not contain a backtick; a
      // tilde fence's may not contain a tilde (else it is content).
      if (m !== null && !m[2].includes(m[1][0] as string)) {
        open = { fence: m[1], prefix };
      }
    } else {
      const m = CLOSE_FENCE.exec(body);
      if (m !== null && m[1][0] === open.fence[0] && m[1].length >= open.fence.length) {
        open = null;
      }
    }
  }
  if (open === null) return { text, opened: false };
  const closer = open.prefix + open.fence;
  return {
    text: text.endsWith("\n") ? text + closer : `${text}\n${closer}`,
    opened: true,
  };
}
