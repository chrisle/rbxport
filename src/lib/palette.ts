/**
 * Playlist Palette state: a row of four playlists, in three banks that can be
 * switched, and the Tag List in their place. Pure and free of the library: a
 * slot holds only a playlist's id, so assigning one is a shortcut and never
 * writes the library.
 *
 * Four slots, three banks and the Tag List are rekordbox's own: its manual
 * (7.x, "Using Playlist Palette", p. 55) numbers TAG LIST, the bank buttons
 * and the four palettes, and its shortcuts are `Select palette bank 1` to
 * `3` [OBS rekordbox 7.2.11.0342]. The Request Catalog button beside TAG is
 * left out on purpose. `browseSetting.xml` keeps one sort per slot per bank
 * (`PALETTESORT`), so a slot keeps its sort here too.
 */
export const PALETTE_SLOTS = 4;
export const PALETTE_BANKS = 3;

/** The row and the black under it, `--s-palette-row-h` and `--s-palette-gap`. */
export const PALETTE_ROW_HEIGHT = 31;
/** What showing the track lists adds until it is dragged, `--s-palette-list-h`. */
export const PALETTE_LIST_HEIGHT = 125;

/** Which row the palette shows: one of the three banks, or the Tag List. */
export type PaletteBank = number | "tag";

/** rekordbox's palette sorts by these two and no others (`_showPlaylistPaletteMenu`). */
export type PaletteSort = "trackNo" | "title";

export interface PaletteSlot {
  /** The assigned playlist's node id, or null for a blank list. */
  id: string | null;
  sort: PaletteSort;
  descending: boolean;
}

export interface PaletteState {
  bank: PaletteBank;
  /** Whether the slots' track lists show under their names. */
  lists: boolean;
  /** How tall those lists are, as last dragged, before the window clamps it. */
  listHeight: number;
  banks: PaletteSlot[][];
}

const empty = (): PaletteSlot => ({ id: null, sort: "trackNo", descending: false });

export const DEFAULT_PALETTE: PaletteState = {
  bank: 0,
  lists: false,
  listHeight: PALETTE_LIST_HEIGHT,
  banks: Array.from({ length: PALETTE_BANKS }, () => Array.from({ length: PALETTE_SLOTS }, empty)),
};

/** The slots on show; none while the Tag List is. */
export function slotsOf(state: PaletteState): readonly PaletteSlot[] {
  return state.bank === "tag" ? [] : state.banks[state.bank] ?? [];
}

function withSlot(state: PaletteState, slot: number, next: (was: PaletteSlot) => PaletteSlot): PaletteState {
  const { bank } = state;
  if (bank === "tag") return state;
  const current = state.banks[bank]?.[slot];
  if (!current) return state;
  const changed = next(current);
  if (changed === current) return state;
  return {
    ...state,
    banks: state.banks.map((slots, b) => (b === bank ? slots.map((s, i) => (i === slot ? changed : s)) : slots)),
  };
}

/** Assign a playlist to a slot of the bank on show, replacing whatever it held. */
export function assignSlot(state: PaletteState, slot: number, id: string): PaletteState {
  return withSlot(state, slot, (s) => (s.id === id ? s : { ...empty(), id }));
}

export function clearSlot(state: PaletteState, slot: number): PaletteState {
  return withSlot(state, slot, (s) => (s.id === null ? s : empty()));
}

/** Sort › Track Order or Track Title. Either starts ascending, as rekordbox's menu does. */
export function sortSlot(state: PaletteState, slot: number, sort: PaletteSort): PaletteState {
  return withSlot(state, slot, (s) =>
    s.id === null || (s.sort === sort && !s.descending) ? s : { ...s, sort, descending: false });
}

/** The arrow beside a sorted list's name: ascending or descending. */
export function reverseSlot(state: PaletteState, slot: number): PaletteState {
  return withSlot(state, slot, (s) => (s.id === null || s.sort === "trackNo" ? s : { ...s, descending: !s.descending }));
}

const isBank = (bank: unknown): bank is PaletteBank =>
  bank === "tag" || (typeof bank === "number" && Number.isInteger(bank) && bank >= 0 && bank < PALETTE_BANKS);

export function setBank(state: PaletteState, bank: PaletteBank): PaletteState {
  return isBank(bank) && bank !== state.bank ? { ...state, bank } : state;
}

export function toggleLists(state: PaletteState): PaletteState {
  return { ...state, lists: !state.lists };
}

/** Dragged shorter than this, the track lists close. */
const CLOSE_BELOW = 25;

/**
 * The line under the palette dragged to leave `height` for the track lists.
 * Dragging it down from the names opens them, and back up to the names
 * closes them, keeping the last height for the button that shows them.
 */
export function resizeLists(state: PaletteState, height: number): PaletteState {
  if (!Number.isFinite(height)) return state;
  if (height < CLOSE_BELOW) return state.lists ? { ...state, lists: false } : state;
  const listHeight = Math.round(height);
  return state.lists && state.listHeight === listHeight ? state : { ...state, lists: true, listHeight };
}

/** Restored state from the session, whatever it holds. */
export function sanitisePalette(value: unknown): PaletteState {
  if (typeof value !== "object" || value === null) return DEFAULT_PALETTE;
  const raw = value as { bank?: unknown; lists?: unknown; listHeight?: unknown; banks?: unknown };
  const banks = Array.from({ length: PALETTE_BANKS }, (_, b) => {
    const saved = Array.isArray(raw.banks) && Array.isArray(raw.banks[b]) ? (raw.banks[b] as unknown[]) : [];
    return Array.from({ length: PALETTE_SLOTS }, (_, i): PaletteSlot => {
      const slot = saved[i] as { id?: unknown; sort?: unknown; descending?: unknown } | null | undefined;
      if (typeof slot?.id !== "string" || slot.id === "") return empty();
      const sort = slot.sort === "title" ? "title" : "trackNo";
      return { id: slot.id, sort, descending: sort === "title" && slot.descending === true };
    });
  });
  const listHeight = typeof raw.listHeight === "number" && Number.isFinite(raw.listHeight) && raw.listHeight >= CLOSE_BELOW
    ? raw.listHeight : PALETTE_LIST_HEIGHT;
  return { bank: isBank(raw.bank) ? raw.bank : 0, lists: raw.lists === true, listHeight, banks };
}
