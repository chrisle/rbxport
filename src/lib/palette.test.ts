import { describe, expect, it } from "vitest";
import { assignSlot, clearSlot, DEFAULT_PALETTE, PALETTE_BANKS, PALETTE_SLOTS, sanitisePalette, setBank, toggleSlotList } from "./palette";

describe("playlist palette state", () => {
  it("offers four slots in each bank, all empty", () => {
    expect(DEFAULT_PALETTE.banks).toHaveLength(PALETTE_BANKS);
    for (const bank of DEFAULT_PALETTE.banks) {
      expect(bank).toHaveLength(PALETTE_SLOTS);
      expect(bank.every((s) => s.id === null)).toBe(true);
    }
  });

  it("assigning replaces the slot's prior playlist and shows its list", () => {
    const first = toggleSlotList(assignSlot(DEFAULT_PALETTE, 0, 1, "a"), 0, 1);
    expect(first.banks[0]![1]).toEqual({ id: "a", list: false });
    const second = assignSlot(first, 0, 1, "b");
    expect(second.banks[0]![1]).toEqual({ id: "b", list: true });
    expect(second.banks[0]!.filter((s) => s.id !== null)).toHaveLength(1);
  });

  it("keeps banks independent and switches between them", () => {
    const state = setBank(assignSlot(DEFAULT_PALETTE, 0, 0, "a"), 1);
    expect(state.bank).toBe(1);
    expect(state.banks[1]![0]!.id).toBeNull();
    expect(setBank(state, 0).banks[0]![0]!.id).toBe("a");
    expect(setBank(state, PALETTE_BANKS)).toBe(state);
    expect(setBank(state, -1)).toBe(state);
  });

  it("clears a slot and ignores out-of-range slots and empty-slot toggles", () => {
    const state = assignSlot(DEFAULT_PALETTE, 2, 3, "a");
    expect(clearSlot(state, 2, 3).banks[2]![3]!.id).toBeNull();
    expect(assignSlot(state, 0, PALETTE_SLOTS, "x")).toBe(state);
    expect(toggleSlotList(DEFAULT_PALETTE, 0, 0)).toBe(DEFAULT_PALETTE);
  });

  it("sanitises a stored value", () => {
    expect(sanitisePalette(null)).toBe(DEFAULT_PALETTE);
    const out = sanitisePalette({ bank: 9, banks: [[{ id: "a", list: false }, { id: 5 }, null, { id: "" }, { id: "extra" }]] });
    expect(out.bank).toBe(0);
    expect(out.banks).toHaveLength(PALETTE_BANKS);
    expect(out.banks[0]).toEqual([{ id: "a", list: false }, { id: null, list: true }, { id: null, list: true }, { id: null, list: true }]);
    expect(sanitisePalette({ bank: 2 }).bank).toBe(2);
  });
});
