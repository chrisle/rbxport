/**
 * Playlist Palette state: up to four playlists shown side by side, in banks
 * that can be switched. Pure and free of the library: a slot holds only a
 * playlist's id, so assigning one is a shortcut and never writes the library.
 *
 * rekordbox's manual documents four slots, dropping a playlist on a slot to
 * assign it (replacing what was there), and a per-playlist show/hide of the
 * track list. The bank count is [ASSUME] 3, from a third-party description of
 * rekordbox's palette; the official 7.x text was not machine-readable here.
 */
export const PALETTE_SLOTS = 4;
export const PALETTE_BANKS = 3;

export interface PaletteSlot {
  /** The assigned playlist's node id, or null for an empty slot. */
  id: string | null;
  /** Whether its track list is showing; the header always is. */
  list: boolean;
}

export interface PaletteState {
  bank: number;
  banks: PaletteSlot[][];
}

const empty = (): PaletteSlot => ({ id: null, list: true });

export const DEFAULT_PALETTE: PaletteState = {
  bank: 0,
  banks: Array.from({ length: PALETTE_BANKS }, () => Array.from({ length: PALETTE_SLOTS }, empty)),
};

function withSlot(state: PaletteState, bank: number, slot: number, next: (was: PaletteSlot) => PaletteSlot): PaletteState {
  const current = state.banks[bank]?.[slot];
  if (!current) return state;
  if (next(current) === current) return state;
  return {
    ...state,
    banks: state.banks.map((slots, b) => (b === bank ? slots.map((s, i) => (i === slot ? next(s) : s)) : slots)),
  };
}

/** Assign a playlist to a slot, replacing whatever it held; its list shows. */
export function assignSlot(state: PaletteState, bank: number, slot: number, id: string): PaletteState {
  return withSlot(state, bank, slot, () => ({ id, list: true }));
}

export function clearSlot(state: PaletteState, bank: number, slot: number): PaletteState {
  return withSlot(state, bank, slot, empty);
}

export function toggleSlotList(state: PaletteState, bank: number, slot: number): PaletteState {
  return withSlot(state, bank, slot, (s) => (s.id === null ? s : { ...s, list: !s.list }));
}

export function setBank(state: PaletteState, bank: number): PaletteState {
  return Number.isInteger(bank) && bank >= 0 && bank < state.banks.length && bank !== state.bank ? { ...state, bank } : state;
}

/** Restored state from the session, whatever it holds. */
export function sanitisePalette(value: unknown): PaletteState {
  if (typeof value !== "object" || value === null) return DEFAULT_PALETTE;
  const raw = value as { bank?: unknown; banks?: unknown };
  const banks = Array.from({ length: PALETTE_BANKS }, (_, b) => {
    const saved = Array.isArray(raw.banks) && Array.isArray(raw.banks[b]) ? (raw.banks[b] as unknown[]) : [];
    return Array.from({ length: PALETTE_SLOTS }, (_, i): PaletteSlot => {
      const slot = saved[i] as { id?: unknown; list?: unknown } | null | undefined;
      const id = typeof slot?.id === "string" && slot.id !== "" ? slot.id : null;
      return { id, list: id === null || slot?.list !== false };
    });
  });
  const bank = typeof raw.bank === "number" && Number.isInteger(raw.bank) && raw.bank >= 0 && raw.bank < PALETTE_BANKS ? raw.bank : 0;
  return { bank, banks };
}
