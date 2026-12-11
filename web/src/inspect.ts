//! Inspector renderers (sessions task 4.3), written against a minimal
//! DOM facade so the node-side vitest suite can render them into a fake
//! tree and assert INERTNESS: all entity text — peer-authored names,
//! titles, paths, preview messages — reaches the page through
//! textContent/createTextNode and is never re-parsed as markup (design
//! D7: this is the first client→all-peers text channel). No builder here
//! touches innerHTML, and the fake DOM exposes no such property, so any
//! regression would throw in tests. Event wiring stays in main.ts (the
//! only place holding real elements).

import type { LoroDoc } from "loro-crdt";
import type { ContextPreview } from "./sync";
import {
  isDeleted,
  orderIds,
  readProjects,
  readSessions,
  type SessionEntry,
} from "./sessions";

/** Element facade: the subset real Elements satisfy at runtime. */
export interface UiElement {
  className: string;
  type?: string;
  textContent: string | null;
  append(...nodes: UiNode[]): void;
}
export interface UiText {
  textContent: string | null;
}
export type UiNode = UiElement | UiText;
export interface Ui {
  createElement(tag: string): UiElement;
  createTextNode(text: string): UiText;
}

function span(ui: Ui, className: string, text: string): UiElement {
  const el = ui.createElement("span");
  el.className = className;
  el.textContent = text; // assignment creates a text node; never parsed
  return el;
}

function button(ui: Ui, className: string, label: string): UiElement {
  const el = ui.createElement("button");
  el.className = className;
  el.type = "button"; // never an implicit submit: rows live outside forms anyway
  el.textContent = label;
  return el;
}

/** Marker kinds the tree shows next to a pending entity write. */
export type PendingMarker = "pending" | "unsynced";

export interface TreeRow {
  kind: "project" | "session";
  /** "" marks the synthetic orphan group (not a real entity). */
  id: string;
  /** Live entities only: selectable for the prompt parent. */
  selectable: boolean;
  deleted: boolean;
  el: UiElement;
  /** Native selection button (keyboard path; separate from actions). */
  titleBtn: UiElement | null;
  newSessionBtn: UiElement | null;
  tombstoneBtn: UiElement | null;
  retryBtn: UiElement | null;
  discardBtn: UiElement | null;
}

export interface InspectorInput {
  /** The rendered view (syncing doc + staging overlay). */
  doc: LoroDoc;
  pending: Map<string, PendingMarker>;
  selectedProjectId: string | null;
  selectedSessionId: string | null;
}

/**
 * projects ▸ sessions tree in display order, tips marked, tombstoned
 * entities struck-through and unselectable. Sessions whose project id
 * names no readable project render under a synthetic "orphaned" group
 * (a dangling project reference is a tolerated opinion, design D3).
 */
export function renderInspector(ui: Ui, input: InspectorInput): { root: UiElement; rows: TreeRow[] } {
  const root = ui.createElement("div");
  root.className = "tree";
  const rows: TreeRow[] = [];
  const projects = readProjects(input.doc);
  const sessions = readSessions(input.doc);
  const byProject = new Map<string, typeof sessions>();
  for (const s of sessions) {
    const list = byProject.get(s.entry.project) ?? [];
    list.push(s);
    byProject.set(s.entry.project, list);
  }
  for (const project of projects) {
    root.append(
      projectRow(ui, input, project.id, project.entry, rows, byProject.get(project.id) ?? []),
    );
  }
  const known = new Set(projects.map((p) => p.id));
  // Orphans in the `sessions` display order — that view is the order list
  // PLUS unlisted entries (ids referencing missing entries are kept by
  // design and land here). Rebuilding from the order list alone would
  // drop a server-accepted session that has no order-list entry, leaving
  // it with no tree row and no way to select it.
  const orphans = sessions.filter((s) => !known.has(s.entry.project));
  if (orphans.length > 0) {
    const group = ui.createElement("div");
    group.className = "row project orphan";
    group.append(span(ui, "name", "⚠ orphaned (no project)"));
    for (const s of orphans) group.append(sessionRow(ui, input, s.id, s.entry, rows));
    root.append(group);
  }
  return { root, rows };
}

function markerEl(ui: Ui, marker: PendingMarker | undefined): UiElement | null {
  if (marker === undefined) return null;
  return span(ui, `marker ${marker}`, marker === "pending" ? "unsaved" : "unsynced");
}

function projectRow(
  ui: Ui,
  input: InspectorInput,
  id: string,
  entry: { name: string; path: string },
  rows: TreeRow[],
  children: { id: string; entry: SessionEntry }[],
): UiElement {
  const deleted = isDeleted(entry as never);
  const row = ui.createElement("div");
  row.className = `row project${deleted ? " tomb" : ""}${
    !deleted && input.selectedProjectId === id ? " selected" : ""
  }`;
  // The title is a NATIVE button whenever the row is selectable: a bare
  // div click listener is mouse-only, and keyboard users must be able to
  // select a project (and sessions) to continue from its tip. Action
  // buttons stay separate elements beside it.
  const selectable = !deleted;
  const titleBtn = selectable ? button(ui, "name title-btn", entry.name) : null;
  if (titleBtn) row.append(titleBtn);
  else row.append(span(ui, "name", entry.name));
  row.append(span(ui, "path", entry.path));
  const marker = markerEl(ui, input.pending.get(`projects:${id}`));
  if (marker) row.append(marker);
  let newSessionBtn: UiElement | null = null;
  let tombstoneBtn: UiElement | null = null;
  if (!deleted) {
    newSessionBtn = button(ui, "row-btn new-session", "New session");
    tombstoneBtn = button(ui, "row-btn tombstone", "Delete");
    row.append(newSessionBtn, tombstoneBtn);
  }
  const { retryBtn, discardBtn } = addRetryDiscard(ui, input, row, `projects:${id}`);
  rows.push({
    kind: "project",
    id,
    selectable,
    deleted,
    el: row,
    titleBtn,
    newSessionBtn,
    tombstoneBtn,
    retryBtn,
    discardBtn,
  });
  const kids = ui.createElement("div");
  kids.className = "children";
  for (const s of children) kids.append(sessionRow(ui, input, s.id, s.entry, rows));
  row.append(kids);
  return row;
}

function sessionRow(
  ui: Ui,
  input: InspectorInput,
  id: string,
  entry: SessionEntry,
  rows: TreeRow[],
): UiElement {
  const deleted = isDeleted(entry);
  const row = ui.createElement("div");
  row.className = `row session${deleted ? " tomb" : ""}${
    !deleted && input.selectedSessionId === id ? " selected" : ""
  }`;
  // Native selection button, same keyboard contract as project rows
  // (see projectRow); the synthetic orphan group's inert id "" stays a
  // plain label — it is not a real entity.
  const selectable = !deleted && id !== "";
  const titleBtn = selectable ? button(ui, "name title-btn", entry.title) : null;
  if (titleBtn) row.append(titleBtn);
  else row.append(span(ui, "name", entry.title));
  row.append(span(ui, "tip", typeof entry.tip === "string" ? `tip ${entry.tip}` : "no tip"));
  const marker = markerEl(ui, input.pending.get(`sessions:${id}`));
  if (marker) row.append(marker);
  let tombstoneBtn: UiElement | null = null;
  if (!deleted) {
    tombstoneBtn = button(ui, "row-btn tombstone", "Delete");
    row.append(tombstoneBtn);
  }
  const { retryBtn, discardBtn } = addRetryDiscard(ui, input, row, `sessions:${id}`);
  rows.push({
    kind: "session",
    id,
    selectable,
    deleted,
    el: row,
    titleBtn,
    newSessionBtn: null,
    tombstoneBtn,
    retryBtn,
    discardBtn,
  });
  return row;
}

function addRetryDiscard(
  ui: Ui,
  input: InspectorInput,
  row: UiElement,
  key: string,
): { retryBtn: UiElement | null; discardBtn: UiElement | null } {
  if (input.pending.get(key) !== "unsynced") return { retryBtn: null, discardBtn: null };
  const retryBtn = button(ui, "row-btn retry", "Retry");
  const discardBtn = button(ui, "row-btn discard", "Discard");
  row.append(retryBtn, discardBtn);
  return { retryBtn, discardBtn };
}

export type PreviewInput =
  | { kind: "empty"; note: string }
  | { kind: "error"; text: string }
  | { kind: "data"; data: ContextPreview };

/** Context preview pane for the selected tip (empty state on null tip). */
export function renderPreview(ui: Ui, input: PreviewInput): UiElement {
  const root = ui.createElement("div");
  root.className = "preview";
  if (input.kind === "empty") {
    root.className = "preview empty";
    root.textContent = input.note;
    return root;
  }
  if (input.kind === "error") {
    root.className = "preview error";
    root.textContent = input.text;
    return root;
  }
  const d = input.data;
  root.append(span(ui, "preview-parent", `parent ${String(d.parent ?? "")}`));
  const dropped = typeof d.truncated?.dropped === "number" ? d.truncated.dropped : null;
  const applied = d.truncated?.applied === true;
  root.append(
    span(ui, "preview-truncated", applied ? `older messages dropped: ${dropped ?? "?"}` : "not truncated"),
  );
  const list = ui.createElement("div");
  list.className = "preview-messages";
  const messages = Array.isArray(d.messages) ? d.messages : [];
  if (messages.length === 0) {
    list.append(span(ui, "preview-messages-empty", "empty context"));
  }
  for (const m of messages) {
    const msg = ui.createElement("div");
    msg.className = "preview-message";
    // createTextNode for the peer-shaped content: the strongest inertness
    // assertion available (the fake records it as a text node, full stop).
    msg.append(ui.createTextNode(`${String(m.role ?? "")}: ${String(m.content ?? "")}`));
    list.append(msg);
  }
  root.append(list);
  return root;
}
