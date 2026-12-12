// The content-emptiness predicate (design D2): a sanitized graphic whose
// surviving tree holds no non-whitespace text and nothing that can paint is
// `fallback` material — never a blank region ("blank silence is banned").
// Counting follows actual SVG painting rules:
//   • painting geometry counts (a text-free <path>-only icon is a whole
//     render, not emptiness);
//   • content inside a NON-rendering container (defs, symbol, clipPath,
//     mask, pattern, marker) counts only once a live element renders that
//     container (via `use`, or as the resolution target below);
//   • a retained URL counts only when self-contained (`data:`) — the data:
//     branch EXCLUDING `use`, whose external and data: hrefs no browser
//     paints (SVG 2 removed them) — or, for `use`, resolvable to a target
//     that is itself not content-empty under this predicate;
//   • a `use` whose resolution re-enters a target already on the CURRENT
//     use-resolution chain counts as empty (SVG defines use cycles as
//     inoperative), so the chain-scoped visited marking terminates the
//     recursion. Chains are per-`use` (each top-level `use` starts a fresh
//     one) and the walk short-circuits on the first paintable node — two
//     live `<use>` refs to one paintable `<symbol>` both paint; a target
//     merely seen in a sibling chain is not "visited";
//   • dangling `textPath href` renders nothing, its text not counting; an
//     `image`/`use` reduced to no URL by the sanitizer hook paints nothing.
// Acknowledged settled edge: a graphic whose only survivor is <title>/<desc>
// text is content-full by the text clause and renders near-invisibly — the
// spec's "no text" criterion agrees; not a fallback. Whitespace residue
// from a formatted fence survives sanitize and does NOT count. A tree that
// exceeds the total-work budget (recursive `use` fan-out) THROWS
// EmptinessBudgetError — insertGraphic turns that into the same visible
// fallback as emptiness.

const PAINT_GEOMETRY = new Set([
  "path",
  "rect",
  "circle",
  "ellipse",
  "line",
  "polyline",
  "polygon",
]);

const NON_RENDERING = new Set([
  "defs",
  "symbol",
  "clipPath",
  "mask",
  "pattern",
  "marker",
]);

// Never paints text or geometry; its character data is CSS/script source,
// not rendered text.
const SILENT = new Set(["style", "script"]);

interface Walk {
  readonly root: Element;
  // id-resolution scope: a subtree call (a <g> inside a fence svg) must
  // still reach ids defined in the surrounding svg, matching SVG rendering.
  readonly scope: Element;
  // ids of use targets currently being resolved up this chain
  readonly chain: ReadonlySet<string>;
  // TOTAL-work budget, mutable and shared across the one isContentEmpty
  // call. Chain-scoped cycle detection does NOT bound repeated
  // resolution: n_k referencing n_(k-1) twice re-walks the whole (k-1)
  // subgraph each time — an empty 16-deep doubling chain costs ~393k
  // steps (probe) and would freeze the first render synchronously. The
  // budget is the hard stop; exhaustion throws so insertGraphic lands the
  // visible fallback (D2: no blank silence, no page freeze). Generous
  // enough that ordinary reused-symbol graphics never approach it.
  readonly budget: { left: number };
}

/** Budget exhausted: `isContentEmpty` throws this instead of answering. */
export class EmptinessBudgetError extends Error {
  constructor() {
    super("emptiness check exceeded its work budget");
  }
}

const WORK_BUDGET = 20000;

/** Is `root` (a sanitized graphic element) wholly content-empty?
 * Throws EmptinessBudgetError when the tree demands more than the
 * shared work budget (adversarially recursive `use` graphs). */
export function isContentEmpty(root: Element): boolean {
  const scope = (typeof root.closest === "function" ? root.closest("svg") : null) ?? root;
  return !paintable(root, { root, scope, chain: new Set(), budget: { left: WORK_BUDGET } }, true);
}

function paintable(el: Element, walk: Walk, isUseTarget: boolean): boolean {
  if (--walk.budget.left <= 0) throw new EmptinessBudgetError();
  const tag = el.tagName;
  if (SILENT.has(tag)) return false;
  if (!isUseTarget && NON_RENDERING.has(tag)) return false;

  switch (tag) {
    case "use": {
      const href = refHref(el);
      if (href === null || href.trim() === "") return false; // hook-emptied
      if (!href.startsWith("#")) return false; // external/data: — paints nothing
      const id = href.slice(1);
      if (walk.chain.has(id)) return false; // cycle: inoperative, terminate
      const target = findById(walk.scope, id);
      if (target === null) return false; // dangling
      return paintable(target, { ...walk, chain: new Set([...walk.chain, id]) }, true);
    }
    case "image": {
      const href = refHref(el);
      // Only a self-contained data: URL paints; a hook-emptied or dangling
      // image paints nothing. (image href="#…" cannot paint from fragments.)
      return href !== null && /^data:/i.test(href);
    }
    case "textPath": {
      const href = refHref(el);
      if (href === null || !href.startsWith("#")) return false;
      if (findById(walk.scope, href.slice(1)) === null) return false; // dangling
      break; // resolves: fall through to the container walk for its text
    }
    case "foreignObject":
      return false; // banned by svgProfile; inert wherever it appears
    default:
      if (PAINT_GEOMETRY.has(tag)) return true;
  }

  for (const node of Array.from(el.childNodes)) {
    if (node.nodeType === 3 || node.nodeType === 4) {
      // The text clause: any non-whitespace character data renders.
      if (/\S/.test(node.textContent ?? "")) return true;
    } else if (node.nodeType === 1) {
      if (paintable(node as Element, walk, false)) return true;
    }
  }
  return false;
}

function refHref(el: Element): string | null {
  return (
    el.getAttribute("href") ??
    el.getAttribute("xlink:href") ??
    el.getAttribute("src")
  );
}

function findById(root: Element, id: string): Element | null {
  try {
    return root.querySelector(`#${CSS.escape(id)}`);
  } catch {
    return null; // malformed id — treat as dangling
  }
}
