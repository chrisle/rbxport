import { describe, expect, it } from "vitest";
import { resizeLists,
  assignSlot, clearSlot, DEFAULT_PALETTE, PALETTE_BANKS, PALETTE_SLOTS, reverseSlot, sanitisePalette, setBank, slotsOf, sortSlot, toggleLists,
} from "./palette";

const blank = { id: null, sort: "trackNo", descending: false };

describe("playlist palette state", () => {
  it("offers three banks of four blank slots, with the track lists hidden", () => {
    expect(DEFAULT_PALETTE.banks).toHaveLength(3);
    for (const bank of DEFAULT_PALETTE.banks) expect(bank).toEqual([blank, blank, blank, blank]);
    expect(DEFAULT_PALETTE.lists).toBe(false);
    expect(toggleLists(DEFAULT_PALETTE).lists).toBe(true);
  });

  it("assigning replaces the slot's playlist and its sort, and the same playlist changes nothing", () => {
    const first = sortSlot(assignSlot(DEFAULT_PALETTE, 1, "a"), 1, "title");
    expect(first.banks[0]![1]).toEqual({ id: "a", sort: "title", descending: false });
    expect(assignSlot(first, 1, "a")).toBe(first);
    expect(assignSlot(first, 1, "b").banks[0]![1]).toEqual({ ...blank, id: "b" });
  });

  it("keeps banks independent and works on the one on show", () => {
    const state = setBank(assignSlot(DEFAULT_PALETTE, 0, "a"), 1);
    expect(slotsOf(state)[0]!.id).toBeNull();
    const both = assignSlot(state, 0, "b");
    expect(slotsOf(both)[0]!.id).toBe("b");
    expect(slotsOf(setBank(both, 0))[0]!.id).toBe("a");
    for (const bank of [PALETTE_BANKS, -1, 0.5]) expect(setBank(state, bank)).toBe(state);
  });

  it("shows no slots, and changes none, while the Tag List is on show", () => {
    const state = setBank(assignSlot(DEFAULT_PALETTE, 0, "a"), "tag");
    expect(slotsOf(state)).toEqual([]);
    expect(assignSlot(state, 0, "b")).toBe(state);
    expect(clearSlot(state, 0)).toBe(state);
  });

  it("sorts ascending first, reverses a title sort only, and leaves a blank slot alone", () => {
    const title = sortSlot(assignSlot(DEFAULT_PALETTE, 0, "a"), 0, "title");
    const down = reverseSlot(title, 0);
    expect(slotsOf(down)[0]).toEqual({ id: "a", sort: "title", descending: true });
    expect(slotsOf(sortSlot(down, 0, "title"))[0]!.descending).toBe(false);
    const order = sortSlot(down, 0, "trackNo");
    expect(slotsOf(order)[0]).toEqual({ ...blank, id: "a" });
    expect(reverseSlot(order, 0)).toBe(order);
    expect(sortSlot(DEFAULT_PALETTE, 0, "title")).toBe(DEFAULT_PALETTE);
  });

  it("clears a slot and ignores out-of-range ones", () => {
    const state = assignSlot(DEFAULT_PALETTE, 3, "a");
    expect(slotsOf(clearSlot(state, 3))[3]).toEqual(blank);
    expect(clearSlot(DEFAULT_PALETTE, 3)).toBe(DEFAULT_PALETTE);
    expect(assignSlot(state, PALETTE_SLOTS, "x")).toBe(state);
  });

  it("sanitises a stored value, and keeps the playlists a session from before the row had", () => {
    expect(sanitisePalette(null)).toBe(DEFAULT_PALETTE);
    const out = sanitisePalette({ bank: 9, banks: [[{ id: "a", list: false }, { id: 5 }, null, { id: "b", sort: "title", descending: true }, { id: "extra" }]] });
    expect(out.bank).toBe(0);
    expect(out.lists).toBe(false);
    expect(out.banks).toHaveLength(PALETTE_BANKS);
    expect(out.banks[0]).toEqual([{ ...blank, id: "a" }, blank, blank, { id: "b", sort: "title", descending: true }]);
    expect(sanitisePalette({ bank: "tag" }).bank).toBe("tag");
  });

  it("opens, sizes and closes the track lists by the line under them", () => {
    const open = resizeLists(DEFAULT_PALETTE, 90.4);
    expect(open).toMatchObject({ lists: true, listHeight: 90 });
    expect(resizeLists(open, 90)).toBe(open);
    expect(resizeLists(open, 3)).toMatchObject({ lists: false, listHeight: 90 });
    expect(resizeLists(DEFAULT_PALETTE, -40)).toBe(DEFAULT_PALETTE);
    expect(sanitisePalette({ ...open }).listHeight).toBe(90);
    expect(sanitisePalette({ listHeight: "tall" }).listHeight).toBe(DEFAULT_PALETTE.listHeight);
  });
});
