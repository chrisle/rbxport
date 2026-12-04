/**
 * rekordbox's My Tag rules that the window needs as well as the backend.
 *
 * The backend's writer (`rbl_db::write`) keeps the same two, from the same
 * static analysis of rekordbox 7.2.19 for macOS (arm64).
 */

/**
 * The most tags one category holds. rekordbox greys a category's `+` at
 * this many: `BrowseMyTagView`'s constructor stores 50, and
 * `MyTagItemComponent::isActiveButton` @0x10066c940 compares the
 * category's tag count with it.
 */
export const MY_TAG_LIMIT = 50;

/**
 * The name Adding My Tag gives a new tag: "My Comment", or "My Comment (n)"
 * with the smallest n from 1 that no tag in the category already has,
 * compared exactly (`BrowseMyTagView::createNewItemName` @0x10066e770).
 */
export function newMyTagName(existing: readonly string[]): string {
  const base = "My Comment";
  let name = base;
  for (let n = 1; existing.includes(name); n += 1) name = `${base} (${n})`;
  return name;
}

/** Where a dragged tag was let go: on a tag's upper or lower half, or on a category's heading. */
export type MyTagDrop =
  | { readonly category: string; readonly over: string; readonly after: boolean }
  | { readonly category: string; readonly over: null };

/**
 * The 0-based place a dropped tag takes among its destination's other tags,
 * as `move_my_tag` counts it (`BrowseMyTagView::itemDroppedMyTag` hands
 * `moveMyTag(id, parent, seq)` the place). A heading drop is the top of its
 * category. Returns null for a drop that moves nothing (onto itself, or
 * where the tag already is) or that the backend would refuse (a full or
 * same-named destination, an unknown category).
 */
export function myTagDropIndex(
  categories: readonly { id: string; tags: readonly { id: string; name: string }[] }[],
  dragged: string,
  drop: MyTagDrop,
): number | null {
  const source = categories.find((c) => c.tags.some((t) => t.id === dragged));
  const destination = categories.find((c) => c.id === drop.category);
  const tag = source?.tags.find((t) => t.id === dragged);
  if (!source || !destination || !tag) return null;
  const others = destination.tags.filter((t) => t.id !== dragged);
  let index = 0;
  if (drop.over !== null) {
    if (drop.over === dragged) return null;
    const at = others.findIndex((t) => t.id === drop.over);
    if (at < 0) return null;
    index = drop.after ? at + 1 : at;
  }
  if (source.id === destination.id) {
    return destination.tags.findIndex((t) => t.id === dragged) === index ? null : index;
  }
  if (others.length >= MY_TAG_LIMIT || others.some((t) => t.name === tag.name)) return null;
  return index;
}
