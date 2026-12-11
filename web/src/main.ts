// Stub page (walking-skeleton task 7.3) extended with the sessions
// inspector (sessions task 4.3): the committed-blocks list with
// per-block session badges and split buttons, plus a projects▸sessions
// tree, project/session creation, tombstoning, and the /debug/context
// preview pane. The full web shell (change 7) replaces this page.
//
// Inertness rule (design D7): every piece of entity text is peer-authored
// opinion — names, titles, paths, preview messages reach the DOM ONLY
// through textContent/createTextNode (see src/inspect.ts). Nothing here
// ever assigns innerHTML. The one exception is model block text, which
// goes through renderMessage (src/render): its output is htmlProfile-
// sanitized by the shared gate, never raw.

import {
  renderInspector,
  renderPreview,
  type PendingMarker,
  type TreeRow,
  type Ui,
} from "./inspect";
import {
  encodeEntry,
  findSession,
  isDeleted,
  sessionBadges,
  splitTitle,
  type Entity,
  type SessionEntry,
} from "./sessions";
import { renderMessage } from "./render";
import { schedulePane } from "./pane";
import { wireSpaceActivation } from "./spaceActivation";
import { ulid } from "./ulid";
import {
  LORO_VERSION,
  SyncClient,
  submitWithDeadline,
  type SubmitResult,
} from "./sync";

const blocksEl = document.getElementById("blocks")!;
const bannerEl = document.getElementById("banner")!;
const formEl = document.getElementById("prompt-form") as HTMLFormElement;
const inputEl = document.getElementById("prompt-text") as HTMLInputElement;
const statusEl = document.getElementById("form-status")!;
const targetEl = document.getElementById("prompt-target")!;
const treeEl = document.getElementById("session-tree")!;
const previewEl = document.getElementById("context-preview")!;
const projectFormEl = document.getElementById("project-form") as HTMLFormElement;
const projectNameEl = document.getElementById("project-name") as HTMLInputElement;
const projectPathEl = document.getElementById("project-path") as HTMLInputElement;
const projectStatusEl = document.getElementById("project-status")!;
const sessionFormEl = document.getElementById("session-form") as HTMLFormElement;
const sessionTitleEl = document.getElementById("session-title") as HTMLInputElement;
const sessionStatusEl = document.getElementById("session-status")!;

// Space-press re-pairing across tree repaints: a peer write landing
// between keydown and keyup must not drop the activation (#7298). Any
// pointerdown abandons an undecided press.
wireSpaceActivation(treeEl, () => document.activeElement, window);
document.getElementById("crdt-version")!.textContent = `crdt ${LORO_VERSION}`;

// Real DOM elements satisfy the Ui facade structurally at runtime; the
// facade's append parameter type is narrower than the DOM's, hence the
// two casts (the builders only ever put facade nodes inside facade nodes).
const ui: Ui = {
  createElement: (tag) => document.createElement(tag) as unknown as ReturnType<Ui["createElement"]>,
  createTextNode: (text) => document.createTextNode(text),
};

// Selection drives everything: the prompt parent, the preview tip, the
// new-session project reference. Tombstoned entities clear their own
// selection on the next render and are never offered for new turns.
const selection: { projectId: string | null; sessionId: string | null } = {
  projectId: null,
  sessionId: null,
};

const client = new SyncClient(
  { fetch: (input, init) => fetch(input, init), WebSocket: (url) => new WebSocket(url) },
  {
    onChange: () => render(),
    onStaleClient: (reason) => {
      bannerEl.textContent = `Stale client build (CRDT version rejected: ${reason}). Reload.`;
      bannerEl.classList.remove("hidden");
    },
    onTurnFailure: () => render(),
    onOpinionRejected: (reason) => {
      projectStatusEl.textContent = `the server refused that write: ${reason}`;
      sessionStatusEl.textContent = `the server refused that write: ${reason}`;
      // An err-4 can outlive the selection that provoked it: the preview
      // may still show the refused tip's messages — repaint it now.
      refreshPreview();
    },
  },
);

// The prompt's parent: the selected session's tip (null tip → a fresh
// root block, spec "Empty session tips null"). With no session selected
// the prompt continues the trunk tip like the plain skeleton did.
function parentForSubmit(): string | null {
  if (selection.sessionId !== null) {
    const session = findSession(client.renderView(), selection.sessionId);
    if (session && !isDeleted(session.entry)) {
      return typeof session.entry.tip === "string" ? session.entry.tip : null;
    }
  }
  if (selection.projectId !== null) return null;
  const order = client.committedOrder();
  return order.length > 0 ? order[order.length - 1]! : null;
}

function describeParent(parent: string | null): string {
  if (selection.sessionId !== null) {
    const session = findSession(client.renderView(), selection.sessionId);
    if (session && !isDeleted(session.entry)) {
      const where = parent === null ? "root" : parent;
      return `→ session "${session.entry.title}" @ ${where}`;
    }
  }
  if (selection.projectId !== null) return "→ new root (no session selected)";
  return parent === null ? "→ root" : `→ ${parent}`;
}

function blockCard(
  block: { id: string; kind: string; payload: { text?: string } },
  badges: string[],
): HTMLElement {
  const card = document.createElement("article");
  card.className = `block ${block.kind}`;
  const label = document.createElement("span");
  label.className = "kind";
  label.textContent = block.kind;
  // Committed model text renders through the shared pipeline (task 3.2):
  // the host is a div (block-level markdown is invalid inside <p>), and
  // {memo: true} lets a rebuild of unchanged text re-insert the memoized
  // sanitized HTML without re-running the pipeline (design D5).
  const text = document.createElement("div");
  text.className = "block-text";
  renderMessage(text, block.payload.text ?? JSON.stringify(block.payload), { memo: true });
  card.append(label, text);
  // Session badges: this block lies on those sessions' tip chains
  // (derived, never stored — design D7). Tombstoned sessions keep their
  // badges struck through: blocks outlive the opinion.
  // One stacking container, flex column: an earlier sibling-offset rule
  // gave EVERY badge after the first the same absolute top, so a third
  // session on the same block painted over the second.
  const badgesEl = document.createElement("div");
  badgesEl.className = "badges";
  for (const sessionId of badges) {
    const session = findSession(client.renderView(), sessionId);
    if (!session) continue;
    const badge = document.createElement("span");
    badge.className = "badge";
    badge.textContent = session.entry.title;
    if (isDeleted(session.entry)) badge.classList.add("tomb");
    badgesEl.append(badge);
  }
  if (badgesEl.childNodes.length > 0) card.append(badgesEl);
  const split = document.createElement("button");
  split.type = "button";
  split.className = "split-btn";
  // Identity across rebuilds for render()'s focus restore (see cardFocus).
  split.dataset.focusKey = `split ${block.id}`;
  split.textContent = "Split here";
  split.addEventListener("click", () => {
    // D5: a split is an ordinary create — mint an id, author the entry
    // with tip = this block, insert it in the order list. No block is
    // copied; sharing happens by physics (both tips walk one parent chain).
    const defaultTitle = splitTitle(selectionSession());
    const asked = window.prompt("New session title", defaultTitle);
    if (asked === null) return; // cancelled
    const title = asked.trim() !== "" ? asked.trim() : defaultTitle;
    // Project reference: the selected project, else the selected
    // session's project; "" is a dangling id — a tolerated orphan.
    const projectId = selection.projectId ?? selectionSession()?.entry.project ?? "";
    client.stageOpinion(
      "sessions",
      ulid(),
      encodeEntry<SessionEntry>({ project: projectId, title, tip: block.id }),
      { create: true },
    );
  });
  card.append(split);
  return card;
}

function selectionSession(): Entity<SessionEntry> | null {
  if (selection.sessionId === null) return null;
  const s = findSession(client.renderView(), selection.sessionId);
  return s && !isDeleted(s.entry) ? s : null;
}

function liveCard(partial: string): HTMLElement {
  const card = document.createElement("article");
  card.className = "block live";
  const label = document.createElement("span");
  label.className = "kind";
  label.textContent = "streaming";
  // The transient pane (design D5): pipeline render at most once per
  // frame, latest text winning (pane.ts); repair closes an open final
  // fence on the display copy only; no memo — the text moves every batch.
  // Until the first flush, the plain partial text is the honest floor.
  const text = document.createElement("div");
  text.className = "block-text";
  text.textContent = partial;
  schedulePane(text, partial);
  const dot = document.createElement("span");
  dot.className = "pulse";
  card.append(label, text, dot);
  return card;
}

function failedCard(promptId: string): HTMLElement {
  const card = document.createElement("article");
  card.className = "block failed";
  card.dataset.promptId = promptId;
  const label = document.createElement("span");
  label.className = "kind";
  label.textContent = "failed";
  const text = document.createElement("p");
  text.textContent = "The model's turn died. The prompt stands; resubmit to retry.";
  card.append(label, text);
  return card;
}

function render(): void {
  const view = client.renderView();
  const badges = sessionBadges(view);
  // Same identity discipline as renderTree: the card list is rebuilt in
  // full on every stream tick, so a focused card control (Split-here)
  // would drop to <body> mid-stream. Record before the swap, restore the
  // same-identity control after it.
  const cardFocus = focusKeyOf(document.activeElement);
  blocksEl.replaceChildren();
  // A failed card describes that prompt's dead turn: once the branch
  // continues below the prompt — any committed child, the retry's prompt
  // block or a response — the failure is superseded and the card hides.
  const continued = new Set<string>();
  for (const block of client.blocks.values()) {
    if (block.parent !== null) continued.add(block.parent);
  }
  for (const id of client.committedOrder()) {
    const block = client.blocks.get(id);
    if (!block) continue;
    blocksEl.append(blockCard(block, badges.get(id) ?? []));
    // A turn killed by code 3 shows its failed state under the prompt.
    if (client.failedTurns.has(id) && !continued.has(id)) blocksEl.append(failedCard(id));
    // In-flight turn answering this prompt: transient. Presence of the
    // ephemeral key IS the in-flight signal — but the end-of-turn clear can
    // lose a same-millisecond LWW tie (design D2), leaving the key until
    // the TTL sweep. The render settles independently of the key: once the
    // prompt has a committed child, its turn is over and the live card
    // hides, so a duplicate never renders regardless of the tie.
    const partial = client.turnText(id);
    if (partial !== undefined && !continued.has(id)) blocksEl.append(liveCard(partial));
  }
  if (cardFocus !== null) {
    const next = blocksEl.querySelector<HTMLElement>(`[data-focus-key="${CSS.escape(cardFocus)}"]`);
    next?.focus();
  }
  renderTree();
  renderTargetLabel();
  // The preview follows the EFFECTIVE selected-session/tip pair: a D5 tip
  // move, a peer rewrite, or a tombstone can change it with no click, and
  // streaming repaints must not re-fetch. Gating on the pair covers both
  // directions — refresh only on change, never on every repaint. The
  // render()'s own `view` above can serve this too; the re-read keeps
  // the block self-contained against tree repaints.
  const pview = client.renderView();
  const sel = selection.sessionId !== null ? findSession(pview, selection.sessionId) : null;
  const tip = sel && !isDeleted(sel.entry) ? sel.entry.tip : null;
  const pair = `${selection.sessionId ?? ""}|${typeof tip === "string" ? tip : ""}`;
  if (pair !== previewKey) {
    previewKey = pair;
    refreshPreview();
  }
}

function renderTargetLabel(): void {
  targetEl.textContent = describeParent(parentForSubmit());
}

function renderTree(): void {
  const view = client.renderView();
  const pending = new Map<string, PendingMarker>();
  for (const write of client.pendingOpinions()) {
    pending.set(write.key, write.state === "pending" ? "pending" : "unsynced");
  }
  // Tombstones the UI cannot undo clear a selection that died.
  if (selection.sessionId !== null) {
    const s = findSession(view, selection.sessionId);
    if (!s || isDeleted(s.entry)) selection.sessionId = null;
  }
  if (selection.projectId !== null) {
    const p = view.getMap("projects").get(selection.projectId);
    let gone = p === undefined;
    if (!gone) {
      try {
        const parsed: unknown = JSON.parse(String(p));
        gone = parsed !== null && typeof parsed === "object" && (parsed as Record<string, unknown>).deleted === true;
      } catch {
        gone = true;
      }
    }
    if (gone) selection.projectId = null;
  }
  // A full rebuild replaces every node, so keyboard focus on a row
  // button would land on <body> after any streaming repaint — Tab/Enter/
  // Space navigation would die mid-stream. Record the focused row's
  // identity (kind + entity id + control part) BEFORE the swap and
  // restore the same control after it; a row that genuinely disappeared
  // (tombstone, orphan) legitimately drops focus.
  const focusKey = focusKeyOf(document.activeElement);
  const { root, rows } = renderInspector(ui, {
    doc: view,
    pending,
    selectedProjectId: selection.projectId,
    selectedSessionId: selection.sessionId,
  });
  for (const row of rows) wireRow(row);
  treeEl.replaceChildren(root as unknown as Node);
  if (focusKey !== null) {
    const next = treeEl.querySelector<HTMLElement>(`[data-focus-key="${CSS.escape(focusKey)}"]`);
    next?.focus();
  }
}

/** The `data-focus-key` of the focused tree control (the tree lives in
 * the light DOM, so `activeElement` is the control itself). */
function focusKeyOf(el: Element | null): string | null {
  if (!(el instanceof Element)) return null;
  const control = el.closest<HTMLElement>("[data-focus-key]");
  return control?.dataset.focusKey ?? null;
}

// The row builders speak the minimal Ui facade (fake-renderable); event
// wiring needs the real Element behind it.
function asElement(el: TreeRow["el"]): HTMLElement {
  return el as unknown as HTMLElement;
}

function wireRow(row: TreeRow): void {
  const kind: "projects" | "sessions" = row.kind === "project" ? "projects" : "sessions";
  const key = `${kind}:${row.id}`;
  // Focus-restoration identities (renderTree): each focusable control of
  // the row carries kind + id + part so a rebuild can re-find the very
  // control the user had focused.
  asElement(row.el).dataset.focusKey = `${key} row`;
  if (row.titleBtn) asElement(row.titleBtn).dataset.focusKey = `${key} title`;
  if (row.retryBtn) asElement(row.retryBtn).dataset.focusKey = `${key} retry`;
  if (row.discardBtn) asElement(row.discardBtn).dataset.focusKey = `${key} discard`;
  if (row.newSessionBtn) asElement(row.newSessionBtn).dataset.focusKey = `${key} new-session`;
  if (row.tombstoneBtn) asElement(row.tombstoneBtn).dataset.focusKey = `${key} tombstone`;
  // Tombstone/retry/discard work on any LIVE row; tombstoned rows have
  // no buttons at all, and stay inert: render-struck, never selectable,
  // never offered for new turns.
  const retryBtn = row.retryBtn ? asElement(row.retryBtn) : null;
  retryBtn?.addEventListener("click", (ev) => {
    ev.stopPropagation();
    client.retryOpinions([key]);
  });
  const discardBtn = row.discardBtn ? asElement(row.discardBtn) : null;
  discardBtn?.addEventListener("click", (ev) => {
    ev.stopPropagation();
    client.discardOpinion(key);
  });
  if (!row.selectable) return;
  const select = (ev: Event) => {
    // Session rows nest inside their project row: without stopPropagation
    // the click bubbles into the project's toggle and clears the
    // selection.projectId the add-session form needs. Stopping also makes
    // the native title button (whose click bubbles here) select exactly
    // once — an un-stopped double toggle would cancel itself.
    ev.stopPropagation();
    if (row.kind === "project") {
      selection.projectId = selection.projectId === row.id ? null : row.id;
    } else {
      selection.sessionId = selection.sessionId === row.id ? null : row.id;
    }
    // renderTree's focus preservation covers keyboard activation too:
    // at render() entry the old button is still active, so its identity
    // is captured before the swap and restored on the fresh one.
    render();
  };
  asElement(row.el).addEventListener("click", select);
  if (row.titleBtn) asElement(row.titleBtn).addEventListener("click", select);
  const newSessionBtn = row.newSessionBtn ? asElement(row.newSessionBtn) : null;
  newSessionBtn?.addEventListener("click", (ev) => {
    ev.stopPropagation();
    selection.projectId = row.id;
    sessionTitleEl.value = sessionTitleEl.value || "New session";
    sessionStatusEl.textContent = "name the new session (under the selected project)";
    sessionTitleEl.focus();
    render();
  });
  const tombstoneBtn = row.tombstoneBtn ? asElement(row.tombstoneBtn) : null;
  tombstoneBtn?.addEventListener("click", (ev) => {
    ev.stopPropagation();
    const view = client.renderView();
    const raw = view.getMap(kind).get(row.id);
    if (typeof raw !== "string") return;
    let entry: Record<string, unknown>;
    try {
      const parsed: unknown = JSON.parse(raw);
      // Objects only — a JSON array is `typeof "object"` too, and
      // stamping `deleted` on one would stringify back unchanged (the
      // flag would silently vanish from the staged write).
      if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) return;
      entry = parsed as Record<string, unknown>;
    } catch {
      return;
    }
    // Tombstone = flag flip, order lists never churn (D8).
    entry.deleted = true;
    client.stageOpinion(kind, row.id, JSON.stringify(entry));
  });
}

// ---- context preview ----------------------------------------------------

// A refused or superseded response must not paint over a newer selection.
let previewSeq = 0;

// "session|tip" the preview currently shows: render() re-fetches only
// when the effective pair moves (tip moves, peer rewrites, tombstones),
// never on streaming repaints.
let previewKey = "";

function refreshPreview(): void {
  const view = client.renderView();
  const selected =
    selection.sessionId !== null ? findSession(view, selection.sessionId) : null;
  const tip = selected && !isDeleted(selected.entry) ? selected.entry.tip : null;
  const seq = ++previewSeq;
  if (typeof tip !== "string") {
    previewEl.replaceChildren(
      renderPreview(ui, {
        kind: "empty",
        note:
          selection.sessionId === null
            ? "select a session to preview its context"
            : "no tip yet — this session has no context",
      }) as unknown as Node,
    );
    return;
  }
  previewEl.replaceChildren(
    renderPreview(ui, { kind: "empty", note: "loading context…" }) as unknown as Node,
  );
  client
    .fetchContext(tip)
    .then((data) => {
      if (seq !== previewSeq) return;
      previewEl.replaceChildren(renderPreview(ui, { kind: "data", data }) as unknown as Node);
    })
    .catch(() => {
      if (seq !== previewSeq) return;
      previewEl.replaceChildren(
        renderPreview(ui, { kind: "error", text: "context preview failed" }) as unknown as Node,
      );
    });
}

// ---- prompt form ----------------------------------------------------------

// One in-flight submission: without this, a queued second click lands
// AFTER the first turn ends, reuses the click-time parent, and the
// server — no longer busy — commits a duplicate sibling prompt.
let submitting = false;
formEl.addEventListener("submit", async (ev) => {
  ev.preventDefault();
  if (submitting) return;
  const text = inputEl.value.trim();
  if (text === "") {
    statusEl.textContent = "empty";
    return;
  }
  submitting = true;
  let result: SubmitResult;
  const parent = parentForSubmit();
  const sessionForTurn = selection.sessionId;
  try {
    // Hard deadline on the WHOLE submit (response headers and body).
    // Without it a hung request pins the guard forever and the form is
    // dead. On timeout the guard releases, but the server may already
    // have accepted the turn — say so, and never auto-resend (the
    // one-turn-at-a-time rule makes a blind resend a 409 or a duplicate).
    result = await submitWithDeadline(() => client.submit(text, parent));
  } catch {
    statusEl.textContent =
      "no answer from the server — it may have accepted this prompt; check before resending";
    return;
  } finally {
    submitting = false;
  }
  if (result.ok) {
    // Tip-move bookkeeping (D5): remember which session this turn
    // started from; when its response block commits and arrives on the
    // sync plane, sync.ts auto-authors the one-op tip rewrite.
    if (sessionForTurn !== null) client.trackTipMove(result.id, sessionForTurn);
    // Clear only what was actually sent: a second prompt typed while the
    // request was in flight must survive the first one's success.
    if (inputEl.value.trim() === text) inputEl.value = "";
    statusEl.textContent = "";
    render();
    return;
  }
  statusEl.textContent =
    result.kind === "busy"
      ? "one turn at a time — wait for the answer"
      : result.kind === "invalid"
        ? "the server rejected that prompt"
        : result.kind === "unknown-parent"
          ? "stale branch point — reload"
          : `error: ${result.detail}`;
});

// ---- project + session creation forms -------------------------------------

projectFormEl.addEventListener("submit", (ev) => {
  ev.preventDefault();
  const name = projectNameEl.value.trim();
  const path = projectPathEl.value.trim();
  if (name === "" || path === "") {
    projectStatusEl.textContent = "name and path are both required";
    return;
  }
  // The server gates paths against `projects.roots` (component-wise,
  // D3); the entry may reference a not-yet-existing folder.
  client.stageOpinion(
    "projects",
    ulid(),
    encodeEntry({ name, path }),
    { create: true },
  );
  projectNameEl.value = "";
  projectPathEl.value = "";
  projectStatusEl.textContent = "staged — waiting for the server ack";
});

sessionFormEl.addEventListener("submit", (ev) => {
  ev.preventDefault();
  const title = sessionTitleEl.value.trim();
  if (title === "") {
    sessionStatusEl.textContent = "a title is required";
    return;
  }
  if (selection.projectId === null) {
    sessionStatusEl.textContent = "select a project first (or split a session)";
    return;
  }
  // A new session tips null: its first prompt commits as a root block.
  client.stageOpinion(
    "sessions",
    ulid(),
    encodeEntry<SessionEntry>({ project: selection.projectId, title, tip: null }),
    { create: true },
  );
  sessionTitleEl.value = "";
  sessionStatusEl.textContent = "staged — waiting for the server ack";
});

// ---- boot ------------------------------------------------------------------

// The trunk tip is unknown until the first load resolves — submitting in
// that window would silently commit a root block detached from the branch
// it visually followed. The form waits for the first successful load.
inputEl.disabled = true;

// Initial load can fail (server restarting under an open tab, transient
// error). The WS side already retries; the read surface must not die on an
// unhandled rejection instead of booting.
async function boot(): Promise<void> {
  let retrying = false;
  for (;;) {
    try {
      await client.load();
      if (retrying) bannerEl.classList.add("hidden");
      inputEl.disabled = false;
      client.start();
      render();
      refreshPreview();
      return;
    } catch {
      retrying = true;
      bannerEl.textContent = "cannot reach the server — retrying…";
      bannerEl.classList.remove("hidden");
      await new Promise((resolve) => setTimeout(resolve, 1000));
    }
  }
}
void boot();
