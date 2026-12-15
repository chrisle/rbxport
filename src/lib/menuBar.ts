import { NATIVE_COMMANDS } from "./nativeCommands";

/**
 * The native Track and Playlist menus: which item runs which command, and
 * which items are greyed right now.
 *
 * Every item runs the shared command (`commands.ts`) its context-menu entry
 * runs, registered by the track list or the tree that holds the selection.
 * Whether it is live follows rekordbox's own rules, `ListViewer::
 * isActiveCommand` @0x1003dc540 for the Track menu and `TreeViewer::
 * isActiveCommand` @0x10155c434 for the Playlist menu [OBS static, rekordbox
 * 7.2.19 macOS; checked against the Windows menu bar, issue #513], put in
 * terms of what the list and the tree here know. Where rbxport cannot do
 * what rekordbox would, the item stays greyed rather than doing nothing.
 */
import type { MenuTarget } from "./contextMenus";
import type { BrowserFocus, BrowserSide } from "./browserFocus";
import type { Action } from "./shortcuts";
import type { TrackSource, TreeNode } from "@/ipc/types";

/** What the track list on one side holds, as far as the menus care. */
export interface ListMenuState {
  source: TrackSource["kind"];
  /** How many rows are selected. */
  selected: number;
  /**
   * The selected rows that have been fetched. A selection spanning rows never
   * fetched has fewer, and what is not known is taken to be present.
   */
  rows: readonly { missing?: boolean }[];
  /** Includes rows outside the cache, once their status has been checked. */
  missingState?: "none" | "some" | "all" | null;
  readOnly?: boolean;
  /** Some of the selection is files on disk that are not in the collection. */
  loose: boolean;
  /** Authoritative selected master-row lock state; absent while pending. */
  anyAnalysisLocked?: boolean;
  /** Authoritative: some selected master row is not analysis-locked; absent while pending. */
  anyAnalysisUnlocked?: boolean;
  playlists?: readonly MenuTarget[] | undefined;
  devices?: readonly MenuTarget[] | undefined;
  busy?: boolean | undefined;
}

/** What the tree on one side has selected. */
export interface TreeMenuState {
  kind: TreeNode["kind"] | null;
  /** Whether the selected folder or Playlists heading has a child row. */
  hasChildren: boolean;
  /** The selected node is a History session rather than a year or month. */
  historySession?: boolean | undefined;
  devices?: readonly MenuTarget[] | undefined;
  busy?: boolean | undefined;
}

/** A native menu item that runs a shared command. */
export interface MenuBarItem {
  id: string;
  action: Action;
  /** The command belongs to the track list or to the tree. */
  owner: "list" | "tree";
  /** Writes the library: refused, with the reason, while it is read-only. */
  writes: boolean;
  target?: string;
  browserSide?: BrowserSide;
}

/** Ids as `src-tauri/src/menu.rs` gives them. */
export const MENU_BAR_ITEMS: readonly MenuBarItem[] = [
  ...NATIVE_COMMANDS.map(([action, , , group]): MenuBarItem => ({
    id: action.replace(/[A-Z]/g, letter => `-${letter.toLowerCase()}`), action,
    owner: group === "Track" ? "list" : "tree", writes: !action.startsWith("export"),
  })),
  // Analyze Track reports the same read-only refusal as the context menu.
  { id: "analyze-track", action: "analyseSelection", owner: "list", writes: false },
  { id: "add-to-playlist", action: "addToPlaylist", owner: "list", writes: true },
  { id: "export-track", action: "exportTrack", owner: "list", writes: false },
  { id: "export-playlist", action: "exportPlaylist", owner: "tree", writes: false },
  { id: "show-in-finder", action: "showInFinder", owner: "list", writes: false },
  { id: "sort-items", action: "sortItems", owner: "tree", writes: true },
  { id: "renumber-track-order", action: "renumberTrackOrder", owner: "list", writes: true },
];

export function menuBarAction(action: Action): MenuBarItem | null {
  return MENU_BAR_ITEMS.find(item => item.action === action) ?? null;
}

export function menuBarItem(id: string): MenuBarItem | null {
  return MENU_BAR_ITEMS.find(item => item.id === id) ?? destinationChoices.get(id) ?? null;
}

/**
 * The side a menu item's command goes to: the one with the focus. The main
 * browser when nothing has it, which only matters to a command that was
 * never greyed.
 */
export function menuBarSide(focus: BrowserFocus): BrowserSide {
  return focus?.side ?? "main";
}

/** rekordbox's own database lists: Collection, playlists, histories, Related Tracks, Tag List. */
const LIBRARY_LISTS: ReadonlySet<TrackSource["kind"]> = new Set([
  "collection", "playlist", "playlistFolder", "history", "related", "tagList",
]);
/**
 * Where Reload Tag is offered: the library's lists less the histories and
 * the Tag List, plus the Explorer [OBS static: case 0x4003 accepts
 * `isNonList`, `isPlayList`, `isSamplerList`, `isRelatedList`, the cloud
 * lists, iTunes, `isFolderBrowse` and Inflyte].
 */
const RELOAD_LISTS: ReadonlySet<TrackSource["kind"]> = new Set([
  "collection", "playlist", "playlistFolder", "related", "folder",
]);
/** The Playlists tree's own nodes, the Collection with them for the Create items. */
const CREATE_NODES: ReadonlySet<TreeNode["kind"]> = new Set([
  "allTracks", "collection", "folder", "playlist", "smartPlaylist",
]);

/** The tree nodes whose displayed list Export a playlist to a file writes. */
export function exportsToFile(kind: TreeNode["kind"] | null): boolean {
  return kind === "playlist" || kind === "smartPlaylist" || kind === "folder" || kind === "collection";
}

export interface MenuBarInput {
  focus: BrowserFocus;
  lists: Partial<Record<BrowserSide, ListMenuState>>;
  trees: Partial<Record<BrowserSide, TreeMenuState>>;
  /** Whether something on screen answers a command for a side (`hasCommand`). */
  has: (action: Action, side?: BrowserSide) => boolean;
}

/**
 * Every Track and Playlist menu item's enabled state, keyed by item id,
 * the two submenus included.
 */
export function menuBarEnabled({ focus, lists, trees, has }: MenuBarInput): Record<string, boolean> {
  const out: Record<string, boolean> = {};
  const side = menuBarSide(focus);
  // The Track menu answers the focused list only [OBS static: the focused
  // component is cast to a ListViewer, 0x1003154a0].
  const list = focus?.pane === "list" ? lists[side] : undefined;
  // The Playlist menu answers the tree on the focused side, whether the
  // focus is in it or in its list [OBS: the Playlist menu with the list
  // focused and the Playlists heading selected].
  const tree = focus !== null ? trees[side] : undefined;
  const live = (id: string, rule: boolean) => {
    const item = menuBarItem(id);
    out[id] = rule && (item === null || has(item.action, side));
  };

  const n = list?.selected ?? 0;
  const rows = list?.rows ?? [];
  const onStick = list?.source === "device";
  const anyMissing = list?.missingState === undefined
    ? rows.some((row) => row.missing === true)
    : list.missingState === "some" || list.missingState === "all";
  const anyPresent = list?.missingState !== "all" && (rows.length < n || rows.some((row) => row.missing !== true));
  const library = list !== undefined && LIBRARY_LISTS.has(list.source);
  const tracks = list !== undefined && n > 0 && !onStick && !list.loose;
  live("add-to-playlist", n > 0 && anyPresent && !list?.busy && (list?.playlists?.length ?? 0) > 0);
  live("export-track", n > 0 && anyPresent && !onStick && !list?.loose && (list?.devices?.length ?? 0) > 0);

  // Import To Collection, 0x400f: a selection in a browse of files outside
  // the collection. rbxport imports the loose files of the selection.
  live("import-to-collection", list !== undefined && n > 0 && list.loose);
  // Analyze Track 0x4000 and Analysis Lock On 0x4012 share one predicate: a
  // selected track that is not missing AND some selected row that is not
  // analysis-locked, so both grey when every row is locked [OBS static:
  // ListViewer::isActiveCommand 0x1003dc540, loop 0x1003dccd8..0x1003dce10,
  // RowDataTrack::isAnalysisEnabled 0x100ce3f00]. Explorer keeps the folder
  // fallback it has for Lock Off, where the lock state is not read.
  const anyUnlocked = list?.source === "folder" || list?.anyAnalysisUnlocked === true;
  live("analyze-track", tracks && anyPresent && anyUnlocked);
  // Analysis Lock Off needs a locked master row. Explorer preserves its
  // independently established folder-browse fallback (stock 0x4013).
  live("analysis-lock-on", tracks && anyPresent && anyUnlocked);
  live("analysis-lock-off", tracks && (list.source === "folder" || list.anyAnalysisLocked === true));
  out["analysis-lock"] = out["analysis-lock-on"] === true || out["analysis-lock-off"] === true;
  // Reload Tag, 0x4003: a present file, not in a history or the Tag List.
  live("reload-tag", tracks && list !== undefined && RELOAD_LISTS.has(list.source) && anyPresent);
  // Remove from Collection, 0x400b: any selection in a library list.
  live("remove-from-collection", tracks && library);
  // Show in Finder, 0x400d: exactly one row, whose file is there.
  live("show-in-finder", list !== undefined && !onStick && n === 1 && rows.length === 1 && rows[0]?.missing !== true);
  // Auto Relocate 0x4014 and Relocate 0x400e: any selected row missing.
  live("auto-relocate", tracks && anyMissing && !list.readOnly);
  live("relocate", tracks && anyMissing && !list.readOnly);

  const kind = tree?.kind ?? null;
  // The Playlists heading exports what is under it, so it needs something there.
  // A history list too, with a device connected [OBS static, rekordbox
  // 7.2.19 `TreeViewer::isActiveCommand` @0x10155c434]; a year or month holds
  // no tracks and stays greyed.
  live("export-playlist", (kind === "playlist" || kind === "smartPlaylist" || kind === "folder" || (kind === "collection" && tree?.hasChildren === true) || (kind === "history" && tree?.historySession === true)) && (tree?.devices?.length ?? 0) > 0);
  live("import-playlist", kind === "devicePlaylist" && !tree?.busy);
  // Create New Playlist / Intelligent Playlist / Folder, 0x500a-0x500c: the
  // Collection or anything in the Playlists tree.
  const create = kind !== null && CREATE_NODES.has(kind);
  live("create-playlist", create);
  live("create-intelligent-playlist", create);
  live("create-folder", create);
  // The local Playlists heading confirms deletion of its captured children.
  live("delete-playlist", kind === "folder" || kind === "playlist" || kind === "smartPlaylist" ||
    (kind === "collection" && tree?.hasChildren === true));
  // Sort Items, 0x500d: the selected folder or Playlists heading with
  // children, as the tree context menu offers it. The shared command owns
  // the search refusal for every entry point.
  live("sort-items", (kind === "folder" || kind === "collection") && tree?.hasChildren === true);
  // Renumber Track Order, 0x500e: a playlist that is not intelligent, whose
  // list is the one that renumbers.
  live("renumber-track-order", kind === "playlist");
  // Export a playlist to a file, 0x5005/0x5006: any node that shows a list
  // of the Playlists tree, the folder and the Playlists heading included,
  // with or without children [OBS static: `TreeViewer::isActiveCommand`
  // @0x10155c434 enables both on `isPlayList`, kind 2]. History and device
  // nodes stay greyed: the menu never enables them.
  live("export-playlist-txt", exportsToFile(kind));
  live("export-playlist-m3u8", exportsToFile(kind));
  out["export-playlist-file"] = out["export-playlist-txt"] === true || out["export-playlist-m3u8"] === true;
  return out;
}

const NO_TARGETS: readonly MenuTarget[] = [];
const destinationChoices = new Map<string, MenuBarItem>();
const destinations = new Map<string, { source: readonly MenuTarget[]; side: BrowserSide; rows: readonly MenuTarget[] }>();
let nextDestination = 0;

function destinationRows(id: string, source: readonly MenuTarget[], side: BrowserSide): readonly MenuTarget[] {
  const previous = destinations.get(id);
  if (previous?.source === source && previous.side === side) return previous.rows;
  for (const row of previous?.rows ?? []) destinationChoices.delete(`${id}:${row.id}`);
  const item = MENU_BAR_ITEMS.find(entry => entry.id === id);
  if (!item) return NO_TARGETS;
  const rows = source.map(target => {
    const token = String(++nextDestination);
    destinationChoices.set(`${id}:${token}`, { ...item, target: target.id, browserSide: side });
    return { id: token, name: target.name };
  });
  destinations.set(id, { source, side, rows });
  return rows;
}

/** Choice tokens bind a destination to its current owner, including device library. */
export function menuBarTargets({ focus, lists, trees }: Pick<MenuBarInput, "focus" | "lists" | "trees">): Record<string, readonly MenuTarget[]> {
  // Disabled parents can keep their rows: text/tree focus need not rebuild
  // thousands of native playlist entries just to grey them.
  if (focus === null) return Object.fromEntries([...destinations].map(([id, entry]) => [id, entry.rows]));
  const side = menuBarSide(focus);
  const list = lists[side], tree = trees[side];
  return {
    "add-to-playlist": destinationRows("add-to-playlist", list?.playlists ?? NO_TARGETS, side),
    "export-track": destinationRows("export-track", list?.devices ?? NO_TARGETS, side),
    "export-playlist": destinationRows("export-playlist", tree?.devices ?? NO_TARGETS, side),
  };
}

/** What the lists and trees on screen last reported. */
const lists: Partial<Record<BrowserSide, ListMenuState>> = {};
const trees: Partial<Record<BrowserSide, TreeMenuState>> = {};
const listeners = new Set<() => void>();

function changed(): void {
  for (const listener of [...listeners]) listener();
}

function sameList(a: ListMenuState | undefined, b: ListMenuState | undefined): boolean {
  if (a === undefined || b === undefined) return a === b;
  return a.source === b.source && a.selected === b.selected && a.loose === b.loose &&
    a.missingState === b.missingState && a.readOnly === b.readOnly &&
    a.anyAnalysisLocked === b.anyAnalysisLocked && a.anyAnalysisUnlocked === b.anyAnalysisUnlocked &&
    a.playlists === b.playlists && a.devices === b.devices && a.busy === b.busy &&
    a.rows.length === b.rows.length && a.rows.every((row, i) => row.missing === b.rows[i]?.missing);
}

/** A track list's report; null when it goes away. */
export function publishListMenuState(side: BrowserSide, state: ListMenuState | null): void {
  const next = state ?? undefined;
  if (sameList(lists[side], next)) return;
  if (next === undefined) delete lists[side];
  else lists[side] = next;
  changed();
}

/** A tree's report; null when it goes away. */
export function publishTreeMenuState(side: BrowserSide, state: TreeMenuState | null): void {
  const next = state ?? undefined;
  if (trees[side]?.kind === next?.kind && trees[side]?.hasChildren === next?.hasChildren && trees[side]?.historySession === next?.historySession &&
    trees[side]?.devices === next?.devices && trees[side]?.busy === next?.busy &&
    (trees[side] === undefined) === (next === undefined)) return;
  if (next === undefined) delete trees[side];
  else trees[side] = next;
  changed();
}

export function menuBarState(): Pick<MenuBarInput, "lists" | "trees"> {
  return { lists: { ...lists }, trees: { ...trees } };
}

/** Calls `listener` whenever a list or a tree reports something new. */
export function onMenuBarState(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}
