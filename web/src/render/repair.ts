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
// Container rules implemented (all verified against the pinned
// remark-parse 11.0.0 AST, round-7 probe suite):
//   • A closer is read at the open fence's container column: its
//     continuation prefix, then ≤3 spaces, then ≥ the opener's fence
//     run, then nothing. The ≤3 cap is RELATIVE to that column (a
//     relative-4 outdent is content, probed both directions).
//   • A list item's content column is a container column: a fence
//     opened at it reads closers there too, and a line below it ENDS
//     the item — closing the fence — while the line itself is
//     re-processed in the outer container, where it may open the NEXT
//     fence (two `- ` items each opening a fence = two code nodes).
//   • Blockquote `>` markers continue with an OPTIONAL trailing space
//     (`>``` closes a `> ` fence); a line without `>` ends the
//     blockquote, closing its fence.
//   • A line repeating the LIST marker (`- \`\`\``) is never an explicit
//     closer (it starts a new item — probed: two items, the closer
//     becomes an empty code block in item two); inside an open fence,
//     container-like text (`> `) at the wrong column is LITERAL fence
//     content (688).
//   • A BACKTICK fence's info string may not contain backticks; a tilde
//     fence's info may contain anything, tilde included (CommonMark
//     restricts only backticks; round-4 680 re-probed against the
//     pinned parser, which accepts `~~~mermaid foo~bar`).
//
// Acknowledged settled edge: a fence opened inside a container deeper
// than the single marker run this scanner tracks can be DETECTED but
// not REPAIRED (the closer's exact container prefix is unknowable
// without a full CommonMark stack); streaming still applies, so no
// engine ever renders partial source.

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
// Closer tails are matched dynamically (round-7): the ≤3 indent cap is
// relative to the fence's container column, so no flat `{0,3}` constant
// can express it.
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

interface OpenFence {
  fence: string;
  /** Column interpretations a closer may be read at: the opener's own
   * continuation prefix (blockquote space-flex), plus the active list
   * item's content column when the opener sits inside that item
   * (round-7 115: `- item\n\n  \`\`\`mermaid` opens at item column 2 —
   * its `    \`\`\`` closer is column-relative 2, while a relative-4
   * line is CONTENT: remark keeps it streaming, probed both ways). */
  closerCols: RegExp[];
  /** Width of the container column hosting the fence. A non-blank line
   * matching none of closerCols and indented BELOW it ENDS the
   * container (and the fence): the line is re-processed in the outer
   * container, where it may open a NEW fence (round-7 149: two `- `
   * items each opening a fence produce two code nodes; the marker line
   * itself is never an explicit closer — 695 pin). */
  containerCol: number;
  /** Prefix TEXT for the appended closer: the opener's continuation
   * prefix (list runs blank-filled, blockquote runs verbatim). */
  closerText: string;
  /** True when the fence's container is (partly) a BLOCKQUOTE: only `>`
   * continues a blockquote — spaces never do. A non-blank line without
   * the marker ENDS the container even when its indentation equals the
   * container column (round-12 7870: `  ``` after a `> ` fence is an
   * OUTER opener, not a continuation; the old numeric column test read
   * the two spaces as staying in the quote). */
  requiresMarker: boolean;
  offset: number;
}

export function repairOpenFence(text: string): RepairResult {
  let open: OpenFence | null = null;
  // Content column of the innermost list item currently open (lines after
  // an item marker, blank lines included, until a non-blank line dedents
  // below it). A fence opener inside the item may be indented up to
  // itemCol+3 and the container-prefix scan sees no marker on its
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
  // A continuation-prefix matcher from literal prefix text. EVERY `>`
  // run gets an optional trailing space (`> ?`), matching the parser in
  // BOTH directions (round-7 149-probe: `>``` closes a `> ` quote;
  // round-12 7861: `>    ``` closes a `>```-opened quote — the first
  // space after a spaceless marker is the marker's optional space, the
  // ≤3 fence indent is counted AFTER it). Round-16 7875-thread: EVERY
  // `>` run also admits 0-3 spaces of marker indent BEFORE it — a
  // blockquote continuation line may start with up to 3 spaces before
  // each marker (parser-pinned: `  > graph TD;` keeps a `> ``` fence
  // open, `   > ``` closes it, and a col-0 marker continues a quote
  // opened at `  > `). Space runs NOT followed by a marker are
  // blank-filled LIST columns and stay exact (round-12 7868: the item
  // column is a fixed indentation, not a flexible one).
  const flexOf = (prefixText: string): RegExp => {
    let src = "^";
    let i = 0;
    while (i < prefixText.length) {
      const sp = /^ +/.exec(prefixText.slice(i))?.[0].length ?? 0;
      if (prefixText[i + sp] === ">") {
        src += " {0,3}> ?"; // permitted marker indent, marker, optional space
        i += sp + 1;
        if (prefixText[i] === " ") i += 1; // the marker's own space is consumed
      } else if (sp > 0) {
        src += ` {${sp}}`; // list content column: exact, not flexible
        i += sp;
      } else {
        src += prefixText[i].replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
        i += 1;
      }
    }
    return new RegExp(src);
  };
  const indentOf = (s: string): number => /^ */.exec(s)![0].length;
  // Closer test at one column: continuation prefix, then ≤3 spaces, then
  // 3+ fence chars of the opener's char and length, then nothing. The
  // ≤3 cap is CommonMark's, measured RELATIVE to the container column
  // the fence lives at (round-7 104/115 probes).
  const isCloserAt = (line: string, col: RegExp, fence: string): boolean => {
    const fm = col.exec(line);
    if (fm === null) return false;
    const rest = line.slice(fm[0].length);
    const lead = indentOf(rest);
    if (lead > 3) return false;
    const tail = /^(`{3,}|~{3,})[ \t]*$/.exec(rest.slice(lead));
    return tail !== null && tail[1][0] === fence[0] && tail[1].length >= fence.length;
  };
  // Process a line with NO fence open: maintain the item-column state,
  // then look for an opener at the container prefix or at the open
  // item's content column. RETURNS the newly opened fence (all `open`
  // assignments stay visible to control-flow analysis in the loop).
  const closedLine = (line: string, prefix: string, continuation: string, at: number): OpenFence | null => {
    if (/[-+*]|\d[.)]/.test(prefix)) itemCol = prefix.length;
    else if (itemCol !== null && line.trim() !== "" && indentOf(line) < itemCol) itemCol = null;
    const m = OPEN_FENCE.exec(line.slice(prefix.length));
    if (m !== null && !infoAllowed(m)) return null; // opener-shaped, info-banned
    if (m !== null) {
      let containerCol = prefix.length; // 0 when the line carries no marker
      let closerCols = [flexOf(continuation)];
      let closerText = continuation;
      if (containerCol === 0 && itemCol !== null && m[1].length >= itemCol) {
        // The opener sits inside the open item at its content column:
        // closers read there too, and that column bounds the container
        // for dedent-termination (E10-probe: `  \`\`\`m` under `- x`
        // closes when a later line dedents below column 2). The item
        // continuation REPLACES the empty prefix (round-12 7868): `^`
        // matches every line, so keeping it alongside meant the second
        // fence's column-0 opener never terminated the first — and the
        // appended closer must use the same continuation, or a column-0
        // repair suffix lands inside the still-open item.
        closerCols = [flexOf(" ".repeat(itemCol))];
        closerText = " ".repeat(itemCol);
        containerCol = itemCol;
      }
      return {
        fence: m[2],
        closerCols,
        containerCol,
        closerText,
        requiresMarker: closerText.includes(">"),
        offset: at + prefix.length + m[1].length,
      };
    }
    if (itemCol !== null && line.startsWith(" ".repeat(itemCol))) {
      // No line-start opener: retry at the open item's content column
      // (round-4 645: `- item\n\n    ```mermaid` opens at itemCol+3).
      const m2 = OPEN_FENCE.exec(line.slice(itemCol));
      if (m2 !== null && infoAllowed(m2)) {
        return {
          fence: m2[2],
          closerCols: [flexOf(" ".repeat(itemCol))],
          containerCol: itemCol,
          closerText: " ".repeat(itemCol),
          requiresMarker: false, // list continuation: spaces keep the container
          offset: at + itemCol + m2[1].length,
        };
      }
    }
    return null;
  };
  let offset = 0; // start index of the current line within `text`
  for (const rawLine of text.split("\n")) {
    // CRLF streams (CodeRabbit round-7 104): the pinned parser accepts a
    // fence opener on `\r\n` input; matching runs on the line body (a
    // `\r` tail breaks dot-matches-no-\r patterns), while offsets keep
    // the RAW width — mdast offsets count UTF-16 code units, and CRLF
    // contributes two of them.
    const line = rawLine.endsWith("\r") ? rawLine.slice(0, -1) : rawLine;
    const { text: prefix, continuation } = splitContainerPrefix(line);
    if (open !== null) {
      const o = open;
      const continues = o.closerCols.some((c) => c.exec(line) !== null);
      if (!continues && line.trim() !== "" && (o.requiresMarker || indentOf(line) < o.containerCol)) {
        // The container holding the fence ends HERE: the fence closes
        // and this line belongs to the outer container (where it may
        // itself open the next fence). For a BLOCKQUOTE container the
        // missing marker alone proves the exit — spaces cannot continue
        // a quote at any column (round-12 7870); for list/top-level
        // containers the numeric dedent test applies.
        open = closedLine(line, prefix, continuation, offset);
      } else if (o.closerCols.some((c) => isCloserAt(line, c, o.fence))) {
        open = null;
      }
    } else {
      open = closedLine(line, prefix, continuation, offset);
    }
    offset += rawLine.length + 1;
  }
  if (open === null) return { text, opened: false, openOffset: null };
  const closer = open.closerText + open.fence;
  return {
    text: text.endsWith("\n") ? text + closer : `${text}\n${closer}`,
    opened: true,
    openOffset: open.offset,
  };
}
