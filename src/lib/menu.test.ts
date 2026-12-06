import { describe, expect, it } from "vitest";

import { menuCommand, resolveMenu } from "./menu";

describe("menu", () => {
  it("ignores an id that is not ours", () => {
    expect(menuCommand("quit")).toBeNull();
    expect(resolveMenu("quit", false)).toBeNull();
  });

  it("locates the loaded track from the Track menu, whatever the library state", () => {
    expect(menuCommand("locate-loaded")?.writes).toBe(false);
    expect(resolveMenu("locate-loaded", true)).toEqual({ action: "locate-loaded" });
  });

  it("leaves Track › Analyze Track to the command, which refuses a read-only library itself", () => {
    expect(resolveMenu("analyze-track", true)).toMatchObject({
      action: "bar-command", item: { action: "analyseSelection", owner: "list", writes: false },
    });
  });

  it("hands a Track or Playlist menu item to its shared command", () => {
    expect(resolveMenu("relocate", false)).toEqual({
      action: "bar-command",
      item: { id: "relocate", action: "relocate", owner: "list", writes: true },
    });
    expect(resolveMenu("export-playlist-m3u8", true)).toMatchObject({
      action: "bar-command",
      item: { action: "exportPlaylistM3u8" },
    });
  });

  it("refuses a Track or Playlist menu write on a protected library, as rekordbox does", () => {
    expect(resolveMenu("sort-items", false)).toMatchObject({
      action: "bar-command", item: { action: "sortItems", owner: "tree" },
    });
    expect(resolveMenu("sort-items", true, true)).toEqual({
      refused: "Editing is locked by Library Protection. Turn it off in Preferences to edit.",
    });
    expect(resolveMenu("delete-playlist", true, true)).toEqual({
      refused: "Editing is locked by Library Protection. Turn it off in Preferences to edit.",
    });
    expect(resolveMenu("remove-from-collection", true)).toEqual({
      refused: "Editing is locked while rekordbox is running. Quit rekordbox to enable editing.",
    });
  });

  it("runs an action that only reads", () => {
    expect(resolveMenu("settings", true)).toEqual({ action: "settings" });
  });

  it("refuses a write while rekordbox holds the library", () => {
    expect(resolveMenu("import", true)).toEqual({
      refused: "Editing is locked while rekordbox is running. Quit rekordbox to enable editing.",
    });
    expect(resolveMenu("import", false)).toEqual({ action: "import" });
  });

  it("treats importing a folder as the write it is", () => {
    expect(menuCommand("import-folder")?.writes).toBe(true);
    expect(resolveMenu("import-folder", true)).toEqual({
      refused: "Editing is locked while rekordbox is running. Quit rekordbox to enable editing.",
    });
    expect(resolveMenu("import-folder", false)).toEqual({ action: "import-folder" });
  });

  it("checks for updates whatever state the library is in", () => {
    // An update touches nothing in the library, so a read-only one is no
    // reason to refuse — whichever of the two reasons made it read-only.
    expect(resolveMenu("updates", true)).toEqual({ action: "updates" });
    expect(resolveMenu("updates", true, true)).toEqual({ action: "updates" });
    expect(resolveMenu("updates", false)).toEqual({ action: "updates" });
    expect(menuCommand("updates")?.writes).toBe(false);
  });

  it("opens the Missing File Manager on a read-only library", () => {
    // Its list only reads; Auto Relocate, Relocate and Delete are greyed.
    expect(resolveMenu("missing", true)).toEqual({ action: "missing" });
  });

  it("opens the Duplicated File Manager on a read-only library", () => {
    // Its list only reads; Merge is greyed.
    expect(resolveMenu("duplicates", true)).toEqual({ action: "duplicates" });
    expect(menuCommand("duplicates")?.writes).toBe(false);
  });

  it("says why rather than doing nothing", () => {
    const outcome = resolveMenu("import", true);
    expect(outcome).not.toBeNull();
    expect(outcome).toHaveProperty("refused");
  });
});


it("guards library writes and ignores an unregistered native destination", () => {
  expect(resolveMenu("add-to-playlist", true)).toHaveProperty("refused");
  expect(resolveMenu("import-playlist", true)).toHaveProperty("refused");
  expect(resolveMenu("export-track:unregistered", true)).toBeNull();
});
