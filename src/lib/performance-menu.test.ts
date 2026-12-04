import { describe, expect, it } from "vitest";
import { keyMap, presetChord, releasedMenuIds } from "./keyPresets";
import { BINDINGS, matchBinding, menuAccelerator } from "./shortcuts";
import { rowsFor } from "@/views/settings/KeyboardPane";

const cases = [
  ["o", "jumpBack", "import", "2000", "File"],
  ["7", "beatLoop1", "layout-one", "b040", "View"],
  ["8", "beatLoop2", "layout-two", "b043", "View"],
  ["9", "beatLoop4", "layout-simple", "b041", "View"],
  ["0", "beatLoop8", "layout-browser", "b042", "View"],
] as const;

describe("Performance 1 owns its five Deck B keys before the menus (#412)", () => {
  it("restores a native menu key when its preset command moves, then releases it for an override", () => {
    // The actual Deck B id is looked up to keep this test bound to the catalog.
    const deck = BINDINGS.find(row => row.action === "jumpBack" && row.deck === "b")!;
    const movedChoice = { preset: "performance1" as const, overrides: { [deck.id]: { key: "p" } } };
    expect(releasedMenuIds(movedChoice)).not.toContain("import");
    expect(menuAccelerator({ key: "o", ctrlKey: true }, { mac: false }, releasedMenuIds(movedChoice))).toBe("import");
    const borrowed = { preset: "export" as const, overrides: { [deck.id]: { key: "o", metaKey: true } } };
    expect(releasedMenuIds(borrowed)).toContain("import");
    expect(menuAccelerator({ key: "o", ctrlKey: true }, { mac: false }, releasedMenuIds(borrowed))).toBeNull();
    expect(matchBinding({ key: "o", ctrlKey: true }, { mac: false }, keyMap(borrowed))).toMatchObject({ id: deck.id });
    const folderBorrowed = { preset: "export" as const, overrides: { [deck.id]: { key: "o", metaKey: true, shiftKey: true } } };
    expect(releasedMenuIds(folderBorrowed)).toContain("import-folder");
    expect(menuAccelerator({ key: "o", ctrlKey: true, shiftKey: true }, { mac: false }, releasedMenuIds(folderBorrowed))).toBeNull();
    expect(menuAccelerator({ key: "o", ctrlKey: true, shiftKey: true }, { mac: false })).toBe("import-folder");
  });
  for (const [key, action, menu, command, group] of cases) {
    it(`${key} reaches ${action} on both platforms and restores the Export menu`, () => {
      for (const mac of [true, false]) {
        const platform = { mac };
        const event = { key, ...(mac ? { metaKey: true } : { ctrlKey: true }) };
        expect(menuAccelerator(event, platform, releasedMenuIds({ preset: "performance1", overrides: {} }))).toBeNull();
        expect(matchBinding(event, platform, keyMap({ preset: "performance1", overrides: {} })))
          .toMatchObject({ action, deck: "b" });
        const nativeMenu = BINDINGS.find(row => row.command === command)!;
        expect(presetChord(nativeMenu, "performance1").chord.key).toBe("");
        expect(rowsFor(group, mac, {}, "performance1").find(row => row.id === command)?.key).toBeNull();
        for (const preset of ["export", "performance2", "none"] as const) {
          expect(presetChord(nativeMenu, preset).chord).toEqual(nativeMenu.chord);
          expect(menuAccelerator(event, platform, releasedMenuIds({ preset, overrides: {} }))).toBe(mac ? null : menu);
        }
      }
    });
  }
  it("retains text editing, preferences and other unaffected menu shortcuts", () => {
    for (const key of ["z", "i", "b", ","]) {
      expect(menuAccelerator({ key, ctrlKey: true }, { mac: false }, releasedMenuIds({ preset: "performance1", overrides: {} })))
        .toBe(menuAccelerator({ key, ctrlKey: true }, { mac: false }, releasedMenuIds({ preset: "export", overrides: {} })));
    }
  });
});
