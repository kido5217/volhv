//! Session/project model readers over the synced doc (sessions task 4.2).
//! The four opinion containers (design D1) hold JSON-string entries keyed
//! by entity id; everything the inspector shows derives from them plus the
//! server-written `parents` map — nothing here stores or interprets more
//! than that. Readers take a LoroDoc (the client's rendered view = syncing
//! doc merged with the staging overlay) and NEVER write.
//!
//! Entry canonical shapes (design D3) — the map key IS the id; entries
//! carry no id field:
//!   project: {"name": string, "path": string, "deleted"?: true}
//!   session: {"project": string, "title": string, "tip": string|null,
//!             "deleted"?: true}

import type { LoroDoc } from "loro-crdt";

export interface ProjectEntry {
  name: string;
  path: string;
  deleted?: true;
  // Unknown extra fields are tolerated (forward-compatible schema, D3);
  // entries are parsed as open objects so a rewrite relays them verbatim.
  [key: string]: unknown;
}

export interface SessionEntry {
  project: string;
  title: string;
  tip: string | null;
  deleted?: true;
  [key: string]: unknown;
}

export interface Entity<E> {
  id: string;
  entry: E;
}

/**
 * Encode an entry for the wire. `deleted` is absent-or-literal-true by
 * rule (D3) — any other value is dropped, so a code path that spread a
 * stale `deleted: false` can never send a shape violation.
 */
export function encodeEntry<E extends ProjectEntry | SessionEntry>(entry: E): string {
  const copy = { ...entry };
  if (copy.deleted !== true) delete copy.deleted;
  return JSON.stringify(copy);
}

function parseObject(raw: unknown): Record<string, unknown> | null {
  if (typeof raw !== "string") return null;
  try {
    const v: unknown = JSON.parse(raw);
    return v !== null && typeof v === "object" && !Array.isArray(v)
      ? (v as Record<string, unknown>)
      : null;
  } catch {
    return null;
  }
}

/** Required-fields check mirrors the server gate; anything else reads null. */
export function decodeProject(raw: unknown): ProjectEntry | null {
  const v = parseObject(raw);
  if (!v || typeof v.name !== "string" || typeof v.path !== "string") return null;
  return v as unknown as ProjectEntry;
}

export function decodeSession(raw: unknown): SessionEntry | null {
  const v = parseObject(raw);
  if (!v || typeof v.project !== "string" || typeof v.title !== "string") return null;
  if (v.tip !== null && v.tip !== undefined && typeof v.tip !== "string") return null;
  const entry = v as unknown as SessionEntry;
  if (entry.tip === undefined) entry.tip = null; // canonical form is explicit null
  return entry;
}

export function isDeleted(entry: ProjectEntry | SessionEntry): boolean {
  return entry.deleted === true;
}

/**
 * Display order straight from the MovableList. Ids may reference missing
 * or tombstoned entries (tolerated by design — callers filter), and the
 * same id can legitimately appear twice after a re-exported create (the
 * staging re-fork replays an order push under a fresh peer, D4); readers
 * keep the FIRST occurrence, which is where the entry was placed.
 */
export function orderIds(doc: LoroDoc, container: "projects_order" | "sessions_order"): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const value of doc.getMovableList<string>(container).toArray()) {
    const id = String(value);
    if (!seen.has(id)) {
      seen.add(id);
      out.push(id);
    }
  }
  return out;
}

function mapKeys(map: { keys(): unknown[] }): string[] {
  return map.keys().filter((k): k is string => typeof k === "string");
}

/** Projects in display order; malformed entry texts are skipped, tombstoned kept. */
export function readProjects(doc: LoroDoc): Entity<ProjectEntry>[] {
  const map = doc.getMap("projects");
  const out: Entity<ProjectEntry>[] = [];
  const listed = new Set<string>();
  for (const id of orderIds(doc, "projects_order")) {
    listed.add(id);
    const entry = decodeProject(map.get(id));
    if (entry) out.push({ id, entry });
  }
  // A key that never reached the order list still exists — append it after
  // the ordered ones so nothing authored is invisible.
  for (const id of mapKeys(map)) {
    if (listed.has(id)) continue;
    const entry = decodeProject(map.get(id));
    if (entry) out.push({ id, entry });
  }
  return out;
}

export function readSessions(doc: LoroDoc): Entity<SessionEntry>[] {
  const map = doc.getMap("sessions");
  const out: Entity<SessionEntry>[] = [];
  const listed = new Set<string>();
  for (const id of orderIds(doc, "sessions_order")) {
    listed.add(id);
    const entry = decodeSession(map.get(id));
    if (entry) out.push({ id, entry });
  }
  for (const id of mapKeys(map)) {
    if (listed.has(id)) continue;
    const entry = decodeSession(map.get(id));
    if (entry) out.push({ id, entry });
  }
  return out;
}

/** The selectable lists: order-filtered to untombstoned entities. */
export function liveProjects(doc: LoroDoc): Entity<ProjectEntry>[] {
  return readProjects(doc).filter((p) => !isDeleted(p.entry));
}

export function liveSessions(doc: LoroDoc): Entity<SessionEntry>[] {
  return readSessions(doc).filter((s) => !isDeleted(s.entry));
}

export function findSession(doc: LoroDoc, id: string): Entity<SessionEntry> | null {
  const entry = decodeSession(doc.getMap("sessions").get(id));
  return entry ? { id, entry } : null;
}

export function findProject(doc: LoroDoc, id: string): Entity<ProjectEntry> | null {
  const entry = decodeProject(doc.getMap("projects").get(id));
  return entry ? { id, entry } : null;
}

/** Parent lookup over the server-written `parents` map (D7): block → parent,
 * or null at/above the root (a root block carries no entry). */
export function parentsReader(doc: LoroDoc): (id: string) => string | null {
  const map = doc.getMap("parents");
  return (id: string) => {
    const v = map.get(id);
    return typeof v === "string" ? v : null;
  };
}

/**
 * The chain a tip identifies: the tip itself plus every ancestor up to
 * (and excluding) a repeat — a walk cap and a seen-set keep a corrupt
 * parent graph from looping forever.
 */
export function parentChain(
  tip: string,
  parents: (id: string) => string | null,
  limit = 100_000,
): string[] {
  const chain: string[] = [];
  const seen = new Set<string>();
  let current: string | null = tip;
  while (current !== null && chain.length < limit && !seen.has(current)) {
    seen.add(current);
    chain.push(current);
    current = parents(current);
  }
  return chain;
}

/**
 * Block → session badges (design D7): a block belongs to session S iff it
 * lies on S's tip chain to root (tip included — a split point carries the
 * new session's badge). A null tip contributes no badges. Tombstoned
 * sessions keep their badges (the blocks outlive the opinion, spec); the
 * UI renders them struck-through.
 */
export function sessionBadges(doc: LoroDoc): Map<string, string[]> {
  const parents = parentsReader(doc);
  const badges = new Map<string, string[]>();
  for (const session of readSessions(doc)) {
    const tip = session.entry.tip;
    if (typeof tip !== "string") continue; // null tip: no badges
    for (const blockId of parentChain(tip, parents)) {
      const list = badges.get(blockId) ?? [];
      list.push(session.id);
      badges.set(blockId, list);
    }
  }
  return badges;
}

/**
 * D5 split-title rule: the new session is titled from the source
 * session (or a generic base when splitting with none selected). The
 * create itself is ordinary — this is ONLY the naming rule; main.ts
 * composes the entry with `encodeEntry` like any other create.
 */
export function splitTitle(source: Entity<SessionEntry> | null): string {
  return `${source?.entry.title.trim() || "Session"} (split)`;
}
