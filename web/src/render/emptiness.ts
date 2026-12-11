// The content-emptiness predicate (design D2): a sanitized graphic whose
// surviving tree holds no non-whitespace text and nothing that can paint is
// `fallback` material, never a blank region. Counting follows actual SVG
// painting rules (painting geometry counts; content inside NON-rendering
// containers counts only once a live element renders that container; a
// retained URL counts only when self-contained (`data:`, except `use`), or,
// for `use`, resolvable to a target that is itself not content-empty — with
// per-`use` chain-scoped visited marking so reference cycles terminate and
// sibling chains stay independent). Implemented in task 2.1.

/** Is `root` (a sanitized graphic element) wholly content-empty? */
export function isContentEmpty(root: Element): boolean {
  void root;
  throw new Error("render/emptiness: implemented in task 2.1");
}
