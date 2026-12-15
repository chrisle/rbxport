import type { MissingTrack, MissingTracks } from "@/ipc/types";

/**
 * Like JUCE's ListBox, selection belongs to row numbers in the current
 * sort order. Selecting everything stores only exceptions. Neither a
 * skipped virtual page nor a late page response changes the selection.
 */
export interface Selection {
  except: boolean;
  rows: ReadonlySet<number>;
  anchor: number | null;
  cursor: number | null;
}

export const NONE: Selection = { except: false, rows: new Set(), anchor: null, cursor: null };
export const EVERY: Selection = { ...NONE, except: true };

export const selected = (selection: Selection, index: number) => selection.rows.has(index) !== selection.except;
export const selectedCount = (selection: Selection, total: number) => selection.except ? total - selection.rows.size : selection.rows.size;

export function selectRow(selection: Selection, index: number, shift: boolean, toggle: boolean): Selection {
  if (shift && selection.anchor !== null) {
    const anchor = selection.anchor;
    const rows = new Set<number>();
    for (let i = Math.min(anchor, index); i <= Math.max(anchor, index); i++) rows.add(i);
    return { except: false, rows, anchor, cursor: index };
  }
  if (toggle) {
    const rows = new Set(selection.rows);
    if (!rows.delete(index)) rows.add(index);
    return { except: selection.except, rows, anchor: index, cursor: index };
  }
  return { except: false, rows: new Set([index]), anchor: index, cursor: index };
}

/**
 * Freeze IDs before the first chooser, confirmation or write. Only load
 * pages which hold selected rows. Unseen pages contribute IDs, never a
 * second copy of the collection in the view. Reject partial results.
 */
export async function selectedIds(
  selection: Selection,
  total: number,
  pageSize: number,
  pages: ReadonlyMap<number, readonly MissingTrack[]>,
  fetch: (offset: number, limit: number) => Promise<MissingTracks>,
  stale: string,
): Promise<string[]> {
  const ids: string[] = [];
  for (let index = 0; index < total;) {
    if (!selected(selection, index)) { index++; continue; }
    const page = Math.floor(index / pageSize);
    const start = page * pageSize;
    const end = Math.min(total, start + pageSize);
    let rows = pages.get(page);
    if (!rows) {
      const result = await fetch(start, pageSize);
      if (result.total !== total) throw new Error(stale);
      rows = result.tracks;
    }
    if (rows.length !== end - start) throw new Error(stale);
    for (; index < end; index++) {
      if (!selected(selection, index)) continue;
      const row = rows[index - start];
      if (!row) throw new Error(stale);
      ids.push(row.id);
    }
  }
  if (new Set(ids).size !== selectedCount(selection, total)) throw new Error(stale);
  return ids;
}
