/**
 * Where a draggable splitter may sit.
 *
 * Separate from the component so the clamping is testable without a DOM, and
 * so the rule that the panel can never eat the window lives in one place.
 */

export interface SplitterBounds {
  /** Total width available to both panes. */
  available: number;
  /** Narrowest the panel may be dragged. */
  min: number;
  /** Widest, as a fraction of `available`, so a small window cannot be filled. */
  maxFraction: number;
  /** The pane on the other side never drops below this. */
  minOther: number;
}

export const TREE_BOUNDS: SplitterBounds = {
  available: 0,
  min: 140,
  maxFraction: 0.5,
  minOther: 360,
};

/**
 * Clamps a requested width to what the window can give.
 *
 * When the window is too narrow to satisfy both minimums the panel loses —
 * the track list is the point of the window, and a tree wider than the list it
 * is filtering helps nobody.
 */
export function clampWidth(requested: number, bounds: SplitterBounds): number {
  const { available, min, maxFraction, minOther } = bounds;
  if (!Number.isFinite(requested) || available <= 0) return min;

  const ceiling = Math.min(available * maxFraction, available - minOther);
  // A window narrower than both minimums together: give the panel the floor
  // and let the other pane scroll.
  if (ceiling <= min) return Math.min(min, Math.max(0, available));
  return Math.round(Math.min(Math.max(requested, min), ceiling));
}

/** Re-clamps a stored width after the window changes size. */
export function fit(current: number, bounds: SplitterBounds): number {
  return clampWidth(current, bounds);
}

/**
 * The sub-browser's outer splitter, between the main track list and the
 * sub-browser's own rail.
 *
 * `available` is what the two lists share: the row, less the main tree and
 * whatever other panels are open. The floor is a rail, a tree at its own
 * floor and a list with room for a title: below that the panel is two
 * scrollbars. The other side keeps the same floor the tree splitter keeps
 * for the main list, so opening the sub-browser in a narrow window shrinks
 * it rather than the list it sits beside.
 */
export function subBounds(available: number): SplitterBounds {
  return {
    available,
    min: 360,
    maxFraction: 0.65,
    minOther: TREE_BOUNDS.minOther,
  };
}

/**
 * The Horizontal Sub-Browser's splitter, between the main browser above and
 * the sub-browser below. `available` is the browser row's height. The same
 * clamp applies, vertically: the sub-browser keeps room for a header and a few
 * rows, and the main browser keeps the same floor, so a short window shrinks
 * the panel rather than the list it sits under.
 */
export function subHeightBounds(available: number): SplitterBounds {
  return { available, min: 160, maxFraction: 0.65, minOther: 200 };
}

/**
 * The Playlist Palette's splitter, under its track lists. `available` is the
 * browser row's height less the palette's names and, when the sub-browser is
 * below, that panel's floor. The lists keep two rows, and the main browser
 * the same floor `subHeightBounds` leaves it.
 */
export function paletteBounds(available: number): SplitterBounds {
  return { available, min: 50, maxFraction: 0.65, minOther: 200 };
}

/** The splitter inside the sub-browser, between its tree and its list. */
export function subTreeBounds(available: number): SplitterBounds {
  return { ...TREE_BOUNDS, available };
}

/** Existing CSS chrome: --s-right-rail-w (24) and --s-tree-gutter-w (4). */
const INFO_CHROME_RESERVE = 28;

/**
 * The Information panel's splitter, on its left edge.
 *
 * `body` is the browser row's width; `tree` the main tree's width, and
 * `subOpen` whether the sub-browser sits between. Rekordbox 7.2.19's
 * LowerContainer gives the Information pane a 1px minimum and a full-width
 * maximum. Preserve the browser's existing list/sub-browser floors within
 * that range; there is no separate half-row or 280px limit.
 */
export function infoBounds(body: number, tree: number, subOpen: boolean): SplitterBounds {
  return {
    available: body,
    min: 1,
    maxFraction: 1,
    minOther: tree + INFO_CHROME_RESERVE + (subOpen ? subBounds(body).min : 0) + TREE_BOUNDS.minOther,
  };
}

/** `--s-mytag-w`: My Tag's width until it is dragged. */
export const MYTAG_WIDTH = 322;

/** A narrow window does not squeeze the Information panel past this; a drag still may. */
const INFO_FLOOR = 240;

/**
 * The Information panel's width: what was asked for, within its bounds, but
 * never squeezed out of sight by a narrow window. Its 1px minimum is for
 * somebody who drags it there.
 */
export function fitInfo(requested: number, bounds: SplitterBounds): number {
  const clamped = clampWidth(requested, bounds);
  return Number.isFinite(requested) ? Math.max(clamped, Math.round(Math.min(requested, INFO_FLOOR))) : clamped;
}

/** The main list's floor when panels are open on its right and the window is narrow. */
const LIST_FLOOR = 200;

/**
 * The main tree's width as drawn. `right` is the least the panels open on the
 * other side of the list need: in a window too narrow for everything the tree
 * gives way first, so none of them is pushed out of it.
 */
export function fitTree(requested: number, body: number, right: number): number {
  if (body <= 0 || right <= 0) return requested;
  return clampWidth(requested, { ...TREE_BOUNDS, available: body, minOther: INFO_CHROME_RESERVE + right + LIST_FLOOR });
}

/** The least the open side panels need: the sub-browser beside the list, and Information or My Tag. */
export function sidePanels(body: number, subBeside: boolean, panel: "info" | "myTag" | null, infoWidth: number | null, myTagWidth: number | null = null): number {
  const info = infoWidth === null
    // The stylesheet's own width until it is dragged: --s-info-w, capped at a share of the row.
    ? Math.min(557, body * (subBeside ? 0.25 : 0.33))
    : Math.min(infoWidth, INFO_FLOOR);
  // My Tag starts at --s-mytag-w; once dragged it keeps the Information panel's floor.
  const myTag = myTagWidth === null ? MYTAG_WIDTH : Math.min(myTagWidth, INFO_FLOOR);
  return (subBeside ? subBounds(body).min : 0) + (panel === "myTag" ? myTag : panel === "info" ? info : 0);
}
