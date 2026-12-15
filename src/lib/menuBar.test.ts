import { afterEach, describe, expect, it } from "vitest";

import type { BrowserFocus } from "./browserFocus";
import { hasCommand, registerCommand } from "./commands";
import {
  menuBarEnabled, menuBarTargets, menuBarItem, menuBarState, onMenuBarState, publishListMenuState, publishTreeMenuState,
  type ListMenuState, type TreeMenuState,
} from "./menuBar";

const LIST: BrowserFocus = { pane: "list", side: "main" };
const TREE: BrowserFocus = { pane: "tree", side: "main" };

function enabled(
  focus: BrowserFocus,
  list: Partial<ListMenuState> | null,
  tree: TreeMenuState["kind"],
  has: (action: string) => boolean = () => true,
): string[] {
  const state: ListMenuState = { source: "collection", selected: 0, rows: [], loose: false, ...list };
  const out = menuBarEnabled({
    focus,
    lists: list === null ? {} : { main: state },
    trees: { main: { kind: tree, hasChildren: true } },
    has,
  });
  return Object.entries(out).filter(([, on]) => on).map(([id]) => id).sort();
}

// The rekordbox column of each case is what the Windows menu bar showed
// (/Users/chrisle/code/rbxport-worktrees/parity/issue-513/rekordbox-*.png)
// or, where marked, what `ListViewer::isActiveCommand` / `TreeViewer::
// isActiveCommand` say [OBS static, rekordbox 7.2.19].
describe("menuBarEnabled", () => {
  it("greys every item until a list or the tree has the focus", () => {
    // rekordbox-playlist-menu-collection-noselection.png: a fresh start.
    expect(enabled(null, { selected: 1, rows: [{}] }, "allTracks")).toEqual([]);
  });

  it("greys the Track menu with nothing selected", () => {
    // rekordbox-track-menu-collection-noselection.png
    expect(enabled(LIST, { selected: 0 }, "allTracks")).toEqual([
      "create-folder", "create-intelligent-playlist", "create-playlist",
    ]);
  });

  it("offers a present track's items in the Collection", () => {
    // rekordbox-track-menu-collection-one-track-unreachable-path.png:
    // Analyze Track, Analysis Lock (On) and Remove from Collection live,
    // Import To Collection and the Relocate items greyed. That track's file
    // was on another machine, so Reload Tag and Show in Explorer were greyed
    // too; for a file that is there they are live [OBS static: 0x4003 and
    // 0x400d test `isValidMediaPath`].
    expect(enabled(LIST, { selected: 1, rows: [{ missing: false }], anyAnalysisUnlocked: true }, "allTracks")).toEqual([
      "analysis-lock", "analysis-lock-on", "analyze-track",
      "create-folder", "create-intelligent-playlist", "create-playlist",
      "reload-tag", "remove-from-collection", "show-in-finder",
    ]);
  });

  it("offers only removal and relocation for a missing track", () => {
    // rekordbox-track-menu-playlist-one-track.png and alphatheta-docs'
    // rekordbox-auto-relocate-win-track-menu.png. rekordbox greys Analysis
    // Lock Off unless a selected master track is known to be locked.
    expect(enabled(LIST, { selected: 1, rows: [{ missing: true }] }, "allTracks")).toEqual([
      "auto-relocate",
      "create-folder", "create-intelligent-playlist", "create-playlist",
      "relocate", "remove-from-collection",
    ]);
  });

  it("greys the Track menu while the tree has the focus", () => {
    // rekordbox-track-menu-playlist-tree-focused-noselection.png, and
    // [OBS static] the focused component must be the list box.
    expect(enabled(TREE, { selected: 1, rows: [{}] }, "playlist")).not.toContain("remove-from-collection");
  });

  it("shows only one file in the Finder", () => {
    const two = enabled(LIST, { selected: 2, rows: [{}, {}] }, "playlist");
    expect(two).not.toContain("show-in-finder");
    expect(two).toContain("reload-tag");
  });

  it("imports only loose files, and offers them nothing that needs a collection track", () => {
    expect(enabled(LIST, { source: "folder", selected: 1, rows: [{}], loose: true }, "explorer")).toEqual([
      "import-to-collection", "show-in-finder",
    ]);
  });

  it("does not reload tags in a history or the Tag List [OBS static: case 0x4003]", () => {
    expect(enabled(LIST, { source: "history", selected: 1, rows: [{}] }, "history")).not.toContain("reload-tag");
    expect(enabled(LIST, { source: "tagList", selected: 1, rows: [{}] }, "tagList")).not.toContain("reload-tag");
    expect(enabled(LIST, { source: "history", selected: 1, rows: [{}] }, "history")).toContain("remove-from-collection");
  });

  it("a missing row outside the cache enables repair only over a writable collection", () => {
    const mixed = { selected: 300, rows: [{}], missingState: "some" } as const;
    expect(enabled(LIST, mixed, "allTracks")).toEqual(expect.arrayContaining(["relocate", "auto-relocate"]));
    for (const constraint of [{ readOnly: true }, { source: "device" }, { missingState: null }] as const) {
      const menu = enabled(LIST, { ...mixed, ...constraint }, "allTracks");
      expect(menu).not.toContain("relocate");
      expect(menu).not.toContain("auto-relocate");
    }
    expect(enabled(LIST, { ...mixed, missingState: "all", rows: [{ missing: true }], anyAnalysisUnlocked: true },
      "allTracks")).not.toContain("analyze-track");
  });

  it("takes rows never fetched to be present", () => {
    expect(enabled(LIST, { selected: 3, rows: [{ missing: true }], anyAnalysisUnlocked: true }, "allTracks")).toContain("analyze-track");
  });

  it("offers Analyze Track in the focused sub-browser", () => {
    const out = menuBarEnabled({
      focus: { pane: "list", side: "sub" },
      lists: { sub: { source: "collection", selected: 1, rows: [{}], loose: false, anyAnalysisUnlocked: true } },
      trees: {},
      has: () => true,
    });
    expect(out["analyze-track"]).toBe(true);
    expect(out["remove-from-collection"]).toBe(true);
  });

  it("finds scoped Analyze Track and Sort Items in the real registry", () => {
    const releaseAnalyze = registerCommand("analyseSelection", () => true, "main");
    const releaseSort = registerCommand("sortItems", () => true, "main");
    const has = (action: Parameters<typeof hasCommand>[0], side?: Parameters<typeof hasCommand>[1]) =>
      side === undefined ? hasCommand(action) : hasCommand(action, side);
    try {
      const input = {
        focus: LIST,
        lists: { main: { source: "collection" as const, selected: 1, rows: [{}], loose: false, anyAnalysisUnlocked: true } },
        trees: { main: { kind: "folder" as const, hasChildren: true } },
        has,
      };
      expect(hasCommand("analyseSelection")).toBe(false);
      expect(menuBarEnabled(input)["analyze-track"]).toBe(true);
      expect(menuBarEnabled({
        ...input,
        focus: { pane: "list", side: "sub" },
        lists: { ...input.lists, sub: input.lists.main },
      })["analyze-track"]).toBe(false);
      expect(menuBarEnabled({ ...input, focus: TREE })["sort-items"]).toBe(true);
    } finally {
      releaseSort();
      releaseAnalyze();
    }
  });

  it("greys collection Track actions over a stick while allowing its playlist import", () => {
    expect(enabled(LIST, { source: "device", selected: 1, rows: [{}] }, "devicePlaylist")).toEqual(["import-playlist"]);
  });

  it("offers a playlist's items", () => {
    // rekordbox-playlist-menu-playlist.png: Create x3, Delete Playlist,
    // Renumber Track Order and Export a playlist to a file live; Sort Items
    // greyed.
    expect(enabled(TREE, null, "playlist")).toEqual([
      "create-folder", "create-intelligent-playlist", "create-playlist", "delete-playlist",
      "export-playlist-file", "export-playlist-m3u8", "export-playlist-txt", "renumber-track-order",
    ]);
  });

  it("offers a folder's items", () => {
    // rekordbox-playlist-menu-folder.png: Create x3, Delete Playlist, Sort
    // Items and Export a playlist to a file live; Renumber greyed.
    expect(enabled(TREE, null, "folder")).toEqual([
      "create-folder", "create-intelligent-playlist", "create-playlist", "delete-playlist",
      "export-playlist-file", "export-playlist-m3u8", "export-playlist-txt", "sort-items",
    ]);
  });

  it("enables Export Playlist on the Playlists heading only with a device and something under it", () => {
    const sticks = [{ id: "E:/", name: "USB" }];
    const on = (hasChildren: boolean, devices: typeof sticks) =>
      menuBarEnabled({ focus: TREE, lists: {}, trees: { main: { kind: "collection", hasChildren, devices } }, has: () => true })["export-playlist"];
    expect(on(true, sticks)).toBe(true);
    expect(on(true, [])).toBe(false);
    expect(on(false, sticks)).toBe(false);
    for (const kind of ["history", "histories", "devicePlaylist"] as const) {
      expect(menuBarEnabled({ focus: TREE, lists: {}, trees: { main: { kind, hasChildren: true, devices: sticks } }, has: () => true })["export-playlist"]).toBe(false);
    }
  });

  it("enables Export Playlist on a History session with a device, not on a year or month (#513)", () => {
    // Stock rekordbox enables it for a history list with a device connected
    // [OBS static, TreeViewer::isActiveCommand @0x10155c434, 7.2.19].
    // Physical-device behavior is UNKNOWN.
    const sticks = [{ id: "E:/", name: "USB" }];
    const on = (historySession: boolean | undefined, devices: typeof sticks, kind: "history" | "playlist" = "history") =>
      menuBarEnabled({ focus: TREE, lists: {}, trees: { main: { kind, hasChildren: false, historySession, devices } }, has: () => true })["export-playlist"];
    expect(on(true, sticks)).toBe(true);
    expect(on(true, [])).toBe(false);
    expect(on(false, sticks)).toBe(false);
    expect(on(undefined, sticks)).toBe(false);
    // Ordinary playlist behavior is unchanged, and the file exports stay off for a history.
    expect(on(undefined, sticks, "playlist")).toBe(true);
    const out = menuBarEnabled({ focus: TREE, lists: {}, trees: { main: { kind: "history", hasChildren: false, historySession: true, devices: sticks } }, has: () => true });
    expect(out["export-playlist-txt"]).toBe(false);
    expect(out["export-playlist-m3u8"]).toBe(false);
  });

  it("offers Sort Items on the Playlists heading", () => {
    // rekordbox-playlist-menu-playlists-root.png also has Delete Playlist and
    // Export live there; its root behavior remains outside this change.
    // rekordbox-playlist-menu-collection-list-focused.png: Create x3; the
    // Playlists heading's Sort Items command also has a selected root.
    const create = ["create-folder", "create-intelligent-playlist", "create-playlist"];
    expect(enabled(TREE, null, "collection")).toEqual([
      ...create, "delete-playlist", "export-playlist-file", "export-playlist-m3u8", "export-playlist-txt", "sort-items",
    ]);
    expect(enabled(LIST, { selected: 1, rows: [{}] }, "allTracks").filter((id) => id.startsWith("create"))).toEqual(create);
  });

  it("answers the Playlist menu from the tree while its list has the focus", () => {
    // rekordbox-playlist-menu-playlist-list-focused.png
    expect(enabled(LIST, { source: "playlist", selected: 1, rows: [{}] }, "playlist")).toContain("delete-playlist");
  });

  it("does not renumber an intelligent playlist", () => {
    expect(enabled(TREE, null, "smartPlaylist")).not.toContain("renumber-track-order");
  });

  it("greys Sort Items for an empty folder and without its scoped command", () => {
    const input = {
      focus: TREE,
      lists: {},
      trees: { main: { kind: "folder" as const, hasChildren: false } },
      has: () => true,
    };
    expect(menuBarEnabled(input)["sort-items"]).toBe(false);
    input.trees.main.hasChildren = true;
    expect(menuBarEnabled({ ...input, has: (action, side) => action !== "sortItems" || side === undefined })["sort-items"])
      .toBe(false);
    expect(menuBarEnabled(input)["sort-items"]).toBe(true);
    expect(menuBarEnabled({ ...input, focus: null })["sort-items"]).toBe(false);
    expect(menuBarEnabled({ ...input, focus: { pane: "tree", side: "sub" }, trees: { sub: input.trees.main } })["sort-items"])
      .toBe(true);
    expect(menuBarItem("sort-items")).toMatchObject({ action: "sortItems", owner: "tree", writes: true });
  });

  it("offers file export on a folder and the heading with or without children, never history or devices", () => {
    // [OBS static] TreeViewer::isActiveCommand @0x10155c434: isPlayList only.
    const exports = (kind: TreeMenuState["kind"], hasChildren: boolean) => {
      const out = menuBarEnabled({ focus: TREE, lists: {}, trees: { main: { kind, hasChildren } }, has: () => true });
      return [out["export-playlist-txt"], out["export-playlist-m3u8"], out["export-playlist-file"]];
    };
    for (const kind of ["playlist", "smartPlaylist", "folder", "collection"] as const) {
      expect(exports(kind, true)).toEqual([true, true, true]);
      expect(exports(kind, false)).toEqual([true, true, true]);
    }
    for (const kind of ["history", "histories", "device", "devicePlaylist", "deviceFolder", "allTracks", "explorer"] as const) {
      expect(exports(kind, true)).toEqual([false, false, false]);
    }
    expect(menuBarEnabled({ focus: TREE, lists: {}, trees: { main: { kind: "folder", hasChildren: false } }, has: (action) => action !== "exportPlaylistTxt" })["export-playlist-txt"]).toBe(false);
  });

  it("greys an item nothing on screen answers", () => {
    expect(enabled(TREE, null, "playlist", (action) => action !== "deletePlaylist")).not.toContain("delete-playlist");
  });

  it("names a command for every id it greys", () => {
    for (const id of ["relocate", "create-playlist", "export-playlist-txt", "renumber-track-order"]) {
      expect(menuBarItem(id)).not.toBeNull();
    }
    expect(menuBarItem("analysis-lock")).toBeNull();
  });
});

describe("menu bar state", () => {
  afterEach(() => {
    publishListMenuState("main", null);
    publishListMenuState("sub", null);
    publishTreeMenuState("main", null);
  });

  it.each(["main", "sub"] as const)("updates Analysis Lock Off for a new lock result in the %s list", (side) => {
    const focus = { pane: "list", side } as const;
    const state: ListMenuState = { source: "playlist", selected: 1, rows: [{ missing: false }], loose: false };
    const enabled = () => menuBarEnabled({ focus, ...menuBarState(), has: () => true })["analysis-lock-off"];

    publishListMenuState(side, state);
    expect(enabled()).toBe(false);
    publishListMenuState(side, { ...state, anyAnalysisLocked: true });
    expect(enabled()).toBe(true);
    publishListMenuState(side, { ...state, anyAnalysisLocked: false });
    expect(enabled()).toBe(false);
  });

  it("tells its listeners only when a report changes", () => {
    let calls = 0;
    const off = onMenuBarState(() => { calls += 1; });
    const state: ListMenuState = { source: "playlist", selected: 1, rows: [{ missing: false }], loose: false };
    publishListMenuState("main", state);
    publishListMenuState("main", { ...state, rows: [{ missing: false }] });
    publishTreeMenuState("main", { kind: "playlist", hasChildren: false });
    publishTreeMenuState("main", { kind: "playlist", hasChildren: false });
    expect(calls).toBe(2);
    publishTreeMenuState("main", { kind: "playlist", hasChildren: true });
    expect(calls).toBe(3);
    expect(menuBarState().lists.main?.selected).toBe(1);
    publishListMenuState("main", null);
    expect(menuBarState().lists.main).toBeUndefined();
    off();
  });
});


describe("native destination menus", () => {
  const collection = [{ id: "7", name: "Collection list" }];
  const device = [{ id: "7", name: "Device list" }];
  const sticks = [{ id: "C:\\USB : α", name: "USB" }];
  it("binds colliding target IDs to their browser/source and retires old choices", () => {
    const lists = { main: { source: "collection" as const, selected: 1, rows: [], loose: false, playlists: collection, devices: sticks },
      sub: { source: "device" as const, selected: 1, rows: [], loose: false, playlists: device } };
    const trees = { main: { kind: "playlist" as const, hasChildren: false, devices: sticks } };
    const first = menuBarTargets({ focus: LIST, lists, trees });
    const old = `add-to-playlist:${first["add-to-playlist"]?.[0]?.id}`;
    const originalChoice = menuBarItem(old);
    const second = menuBarTargets({ focus: { pane: "list", side: "sub" }, lists, trees });
    expect(menuBarItem(old)).toBeNull();
    expect(originalChoice).toMatchObject({ action: "addToPlaylist", target: "7", browserSide: "main" });
    expect(menuBarItem(`add-to-playlist:${second["add-to-playlist"]?.[0]?.id}`)).toMatchObject({ target: "7", browserSide: "sub" });
    expect(second["export-track"]).toEqual([]);
  });
  it("retains exact path values and ignores unknown or empty native tokens", () => {
    const targets = menuBarTargets({ focus: LIST, lists: { main: { source: "collection", selected: 1, rows: [], loose: false, devices: sticks } }, trees: {} });
    expect(menuBarItem(`export-track:${targets["export-track"]?.[0]?.id}`)).toMatchObject({ action: "exportTrack", target: "C:\\USB : α" });
    expect(menuBarItem("export-track:C:\\USB : α")).toBeNull();
    expect(menuBarItem("export-track:")).toBeNull();
  });
  it("keeps unchanged destinations across tree/text focus without rebuilding rows", () => {
    const lists = { main: { source: "collection" as const, selected: 1, rows: [], loose: false, playlists: collection } };
    const first = menuBarTargets({ focus: LIST, lists, trees: {} });
    expect(menuBarTargets({ focus: TREE, lists, trees: {} })["add-to-playlist"]).toBe(first["add-to-playlist"]);
    expect(menuBarTargets({ focus: null, lists, trees: {} })["add-to-playlist"]).toBe(first["add-to-playlist"]);
  });
  it("greys absent, missing, busy and unsupported destinations", () => {
    expect(enabled(LIST, { selected: 1, rows: [{}], playlists: collection, devices: sticks }, "playlist")).toContain("export-track");
    expect(enabled(LIST, { selected: 1, rows: [{ missing: true }], playlists: collection, devices: sticks }, "playlist")).not.toContain("export-track");
    expect(enabled(LIST, { selected: 1, loose: true, playlists: collection, devices: sticks }, "playlist")).toContain("add-to-playlist");
    expect(enabled(LIST, { selected: 1, loose: true, playlists: collection, devices: sticks }, "playlist")).not.toContain("export-track");
    expect(enabled(LIST, { source: "device", selected: 1, playlists: device, busy: true }, "devicePlaylist")).not.toContain("add-to-playlist");
    expect(enabled(TREE, null, "devicePlaylist")).toContain("import-playlist");
    expect(enabled(TREE, null, "deviceFolder")).not.toContain("import-playlist");
  });
});


it("retires same-number destinations when the same browser changes device library", () => {
  const firstList = { source: "device" as const, selected: 1, rows: [], loose: false, playlists: [{ id: "7", name: "Library A" }] };
  const first = menuBarTargets({ focus: LIST, lists: { main: firstList }, trees: {} });
  const oldToken = first["add-to-playlist"]?.[0]?.id;
  const secondList = { ...firstList, playlists: [{ id: "7", name: "Library B" }] };
  const second = menuBarTargets({ focus: LIST, lists: { main: secondList }, trees: {} });
  expect(second["add-to-playlist"]?.[0]?.id).not.toBe(oldToken);
  expect(menuBarItem(`add-to-playlist:${oldToken}`)).toBeNull();
  expect(menuBarItem(`add-to-playlist:${second["add-to-playlist"]?.[0]?.id}`)).toMatchObject({ target: "7", browserSide: "main" });
});


it("enables native Off only for a known selected master lock, including a missing locked file", () => {
  for (const missing of [false, true]) {
    expect(enabled(LIST, { selected: 1, rows: [{ missing }], anyAnalysisLocked: true }, "allTracks")).toContain("analysis-lock-off");
    expect(enabled(LIST, { selected: 1, rows: [{ missing }], anyAnalysisLocked: false }, "allTracks")).not.toContain("analysis-lock-off");
  }
  expect(enabled(LIST, { source: "device", selected: 1, anyAnalysisLocked: true }, "allTracks")).not.toContain("analysis-lock-off");
  expect(enabled(LIST, { source: "folder", selected: 1, rows: [{}] }, "allTracks")).toContain("analysis-lock-off");
});


describe("Analyze Track and Analysis Lock On need an unlocked row [OBS static 0x1003dc540]", () => {
  const both = ["analyze-track", "analysis-lock-on"];
  const on = (list: Partial<ListMenuState>) => enabled(LIST, { selected: 1, rows: [{ missing: false }], ...list }, "allTracks");

  it("greys both when every selected row is analysis-locked", () => {
    const out = on({ anyAnalysisUnlocked: false, anyAnalysisLocked: true });
    for (const id of both) expect(out).not.toContain(id);
    expect(out).toContain("analysis-lock-off");
  });

  it("enables both for a mixed or an unlocked selection", () => {
    for (const locked of [true, false]) {
      const out = on({ selected: 2, rows: [{}, {}], anyAnalysisUnlocked: true, anyAnalysisLocked: locked });
      for (const id of both) expect(out).toContain(id);
    }
  });

  it("greys both while the lock state is pending", () => {
    const out = on({});
    for (const id of both) expect(out).not.toContain(id);
  });

  it("still greys both for a missing-only selection", () => {
    const out = on({ rows: [{ missing: true }], anyAnalysisUnlocked: true });
    for (const id of both) expect(out).not.toContain(id);
  });

  it("keeps the Explorer fallback and greys devices", () => {
    const out = enabled(LIST, { source: "folder", selected: 1, rows: [{}] }, "allTracks");
    for (const id of both) expect(out).toContain(id);
    const stick = enabled(LIST, { source: "device", selected: 1, anyAnalysisUnlocked: true }, "allTracks");
    for (const id of both) expect(stick).not.toContain(id);
  });

  it.each(["main", "sub"] as const)("answers the focused %s list", (side) => {
    const state: ListMenuState = { source: "collection", selected: 1, rows: [{}], loose: false, anyAnalysisUnlocked: false };
    const run = (anyAnalysisUnlocked: boolean) => menuBarEnabled({
      focus: { pane: "list", side },
      lists: { [side]: { ...state, anyAnalysisUnlocked } },
      trees: {},
      has: () => true,
    });
    expect(run(false)["analyze-track"]).toBe(false);
    expect(run(false)["analysis-lock-on"]).toBe(false);
    expect(run(true)["analyze-track"]).toBe(true);
    expect(run(true)["analysis-lock-on"]).toBe(true);
  });
});
