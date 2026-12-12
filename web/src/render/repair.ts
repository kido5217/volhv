// Display-side fence repair (design D5): in-flight model text that ends
// inside an open code fence is display-repaired — for PARSING ONLY — by
// appending the closing fence the CommonMark container rules demand, so
// the partial fence arrives as a `code` node the router can mark
// `streaming` (code view, no engine call) instead of raw fence-syntax
// text. Stored bytes are never touched: this runs on the display copy
// before parse.
//
// Two independent jobs, deliberately separated (CodeRabbit 645):
//   • DETECTION (openOffset): where is the fence the final line's stream
//     left unterminated, if any? The router uses this to pin the
//     `streaming` state to the exact parsed code node — by source offset,
//     not "last code node" — so neither an earlier CLOSED fence (639) nor
//     a phantom block manufactured by the appended closer (645) can be
//     mistaken for it, and a fence the closer can't fix (deep-indented
//     list content) still gets `streaming` instead of `hydrating`.
//   • REPAIR (text): the appended closer, best-effort. When it parses the
//     way CommonMark demands, the fence closes cleanly mid-stream; when
//     it doesn't (containers deeper than one marker run), detection still
//     holds and the worst outcome is a transient raw-text display,
//     self-healing on the next token — repair never persists.
//
// Container rules implemented (verified against the pinned remark-parse
// 11.0.0 AST): closer lines carry the open fence's container prefix with
// LIST markers converted to same-length continuation indentation (a line
// repeating the `- ` marker starts a NEW list item — probed: two items,
// the closer becomes an empty code block in item two); blockquote `>`
// markers are NOT convertible (spaces cannot continue a blockquote).
// Inside an open fence, container-like text (`> `) is LITERAL fence
// content — a closer only counts when the line's container prefix is the
// open fence's own closer-prefix (688). A BACKTICK fence's info string may
// not contain backticks; a tilde fence's info may contain anything, tilde
// included (CommonMark restricts only backticks; round-4 680 re-probed
// against the pinned parser, which accepts `~~~mermaid foo~bar`).
//
// Acknowledged settled edge: a fence opened inside a container deeper than
// the single marker run this scanner tracks can be DETECTED but not
// REPAIRED (the closer's exact container prefix is unknowable without a
// full CommonMark stack); streaming still applies, so no engine ever
// renders partial source.

export interface RepairResult {
  /** Text to parse: `text`, or `text` plus an appended closing fence. */
  readonly text: string;
  /** True iff a closer was appended — display hygiene only; the streaming
   * stamp no longer depends on it. */
  readonly opened: boolean;
  /** Source offset of the unterminated fence's opening backtick/tilde, or
   * null when no fence is open at end-of-text. A code node whose
   * position.start.offset equals this IS the open fence. */
  readonly openOffset: number | null;
}

// A fence opener line: up to 3 spaces, 3+ fence chars, info string.
const OPEN_FENCE = /^( {0,3})(`{3,}|~{3,})(.*)$/;
// A fence closer candidate: up to 3 spaces, 3+ fence chars, nothing after.
const CLOSE_FENCE = /^( {0,3})(`{3,}|~{3,})[ \t]*$/;
// One CommonMark container-marker run: blockquote markers and simple
// (unordered or ordered) list-item markers, with their canonical spacing.
const MARKER = /(?: {0,3}> ?| {0,3}[-+*] | {0,3}\d{1,3}[.)] )/;

interface Prefix {
  /** The marker text consumed from the line start. */
  readonly text: string;
  /** `text` with every LIST marker run replaced by same-length spaces;
   * blockquote runs kept verbatim (only `>` continues a blockquote). A
   * closer inside the open fence must sit at this exact prefix. */
  readonly continuation: string;
}

function splitContainerPrefix(line: string): Prefix {
  let i = 0;
  for (;;) {
    const rest = MARKER.exec(line.slice(i));
    if (rest === null || rest.index !== 0) break;
    i += rest[0].length;
  }
  const text = line.slice(0, i);
  // Blank-fill list markers: `- ` → `  `, `1. ` → `   `; `> ` stays.
  const continuation = text.replace(/(?: {0,3}[-+*] | {0,3}\d{1,3}[.)] )/g, (run) => " ".repeat(run.length));
  return { text, continuation };
}

export function repairOpenFence(text: string): RepairResult {
  let open: { fence: string; closerPrefix: string; offset: number } | null = null;
  // Content column of the innermost list item currently open (lines after
  // an item marker, blank lines included, until a non-blank line dedents
  // below it). A fence opener inside the item may be indented up to
  // itemCol+3 and the container-prefix scan above sees no marker on its
  // line — round-4 645 rebut: `- item\n\n    ```mermaid` is an OPEN fence
  // at the item's content column (parser-pinned: code node at offset 12,
  // end = end-of-input = unterminated). Tracked only while no fence is
  // open: container parsing is suspended inside fences.
  let itemCol: number | null = null;
  // Info-string rule: a BACKTICK fence's info may not contain a backtick
  // (the line is then content, not an opener — 695 pinned); a TILDE
  // fence's info may contain tildes freely (CommonMark restricts only
  // backticks, and the pinned parser accepts `~~~mermaid foo~bar` as an
  // open fence — round-4 680, this replaces the own-char rule that
  // rejected it and let partial source hydrate).
  const infoAllowed = (m: RegExpExecArray): boolean =>
    m[2][0] !== "`" || !m[3].includes("`");
  let offset = 0; // start index of the current line within `text`
  for (const line of text.split("\n")) {
    const { text: prefix, continuation } = splitContainerPrefix(line);
    const body = line.slice(prefix.length);
    if (open === null) {
      // maintain the list-continuation state on parser-visible lines
      if (/[-+*]|\d[.)]/.test(prefix)) itemCol = prefix.length;
      else if (itemCol !== null && line.trim() !== "" && line.length - line.trimStart().length < itemCol)
        itemCol = null;
      const m = OPEN_FENCE.exec(body);
      if (m !== null && !infoAllowed(m)) {
        // opener-shaped but info-banned: content line (backtick-in-info)
      } else if (m !== null) {
        open = {
          fence: m[2],
          closerPrefix: continuation,
          // offset of the fence characters = line start + container
          // prefix + the opener's own up-to-3-space indent (m[1]);
          // matches the mdast code node's position.start.offset.
          offset: offset + prefix.length + m[1].length,
        };
      } else if (itemCol !== null && line.startsWith(" ".repeat(itemCol))) {
        // No line-start opener: retry at the open item's content column.
        const m2 = OPEN_FENCE.exec(line.slice(itemCol));
        if (m2 !== null && infoAllowed(m2)) {
          open = {
            fence: m2[2],
            closerPrefix: " ".repeat(itemCol),
            offset: offset + itemCol + m2[1].length,
          };
        }
      }
    } else {
      // A closer counts only in the open fence's own continuation context.
      // A remark-parse 11.0.0 probe (CodeRabbit F4, second round) found
      // the real list-item closer: a `  \`\`\`` line — its leading spaces
      // are LINE TEXT, not a container prefix, so the old rule comparing
      // `prefix === closerPrefix` rejected it (prefix came out ""),
      // fabricating a phantom empty code block and pinning `streaming` on
      // a completed node. The line must equal the blank-filled
      // continuation plus a plain closer tail. The marker form `- \`\`\``
      // is NOT a closer (695 round pinned: it opens a new list item), and
      // `> \`\`\`` inside a plain fence stays literal content (688) —
      // neither passes this test.
      const rest = line.startsWith(open.closerPrefix) ? line.slice(open.closerPrefix.length) : null;
      const m = rest === null ? null : CLOSE_FENCE.exec(rest);
      if (m !== null && m[2][0] === open.fence[0] && m[2].length >= open.fence.length) {
        open = null;
      }
    }
    offset += line.length + 1;
  }
  if (open === null) return { text, opened: false, openOffset: null };
  const closer = open.closerPrefix + open.fence;
  return {
    text: text.endsWith("\n") ? text + closer : `${text}\n${closer}`,
    opened: true,
    openOffset: open.offset,
  };
}
