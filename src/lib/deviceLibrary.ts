/**
 * Device views share one primary playlist tree and expose the two physical
 * catalogs under Diagnostics. Track reads still name a physical format.
 *
 * Pure functions over plain data, so the shape is testable without a backend.
 */
import type { DeviceFormat, DeviceLibrary, TreeNode, ViewSpec } from "@/ipc/types";
import { devicePath } from "./devices";

/** What a node under a stick is. */
export type DeviceNodeRole = "library" | "allTracks" | "playlists" | "node";

export interface DeviceNodeRef {
  /** The stick's mount point. */
  path: string;
  format: DeviceFormat;
  role: DeviceNodeRole;
  /** The playlist or folder's id in that library; `"0"` for the headings. */
  id: string;
  logical?: boolean;
}

const PREFIX = "devlib:";
const ROLES: Record<DeviceNodeRole, string> = { library: "lib", allTracks: "all", playlists: "root", node: "node" };
const FORMATS: Record<DeviceFormat, string> = { deviceLibrary: "pdb", oneLibrary: "one" };
const ID = /^devlib:(logical-)?(pdb|one):(lib|all|root|node):(\d+):([^]*)$/;
const DIAGNOSTICS = "device-diagnostics:";

/** A node's id: what it is, in which library, on which stick. The path goes last, since it may hold colons. */
export function deviceNodeId(ref: DeviceNodeRef): string {
  return `${PREFIX}${ref.logical ? "logical-" : ""}${FORMATS[ref.format]}:${ROLES[ref.role]}:${ref.id}:${ref.path}`;
}

/** The parts of a node id, or null for an id that is not one. */
export function parseDeviceNodeId(id: string): DeviceNodeRef | null {
  const match = ID.exec(id);
  if (!match) return null;
  const [, logical, format = "", role = "", node = "", path = ""] = match;
  return {
    path,
    format: format === "pdb" ? "deviceLibrary" : "oneLibrary",
    role: (Object.keys(ROLES) as DeviceNodeRole[]).find((r) => ROLES[r] === role) ?? "node",
    id: node,
    ...(logical ? { logical: true } : {}),
  };
}

/** The kinds the Devices tree draws under a stick. */
export function isDeviceLibraryKind(kind: TreeNode["kind"]): boolean {
  return kind === "deviceLibrary" || kind === "deviceAllTracks" || kind === "devicePlaylists" ||
    kind === "deviceFolder" || kind === "devicePlaylist";
}

/**
 * rekordbox's own questions before a stick's playlist, folder or entries go,
 * word for word [OBS 7.2.14, Winrig 2026-10-08: `rekordbox-19` for a
 * playlist, `rekordbox-13` for Remove from Playlist; the folder's is its
 * sibling in rekordbox's catalog, `[ASSUME]` shown the same way]. Kept as
 * they are so each language gets rekordbox's own translation from its
 * `.lang` catalog (`pnpm locales`).
 */
export const DEVICE_ASKS = {
  deletePlaylist: "Are you sure you want to delete this playlist?\nPlaylist will be deleted from all synced devices.",
  deleteFolder: "Are you sure you want to delete this folder?\nFolder will be deleted from all synced devices.",
  removeTracks: "Are you sure you want to remove the selected track(s) from the playlist?\nTrack(s) will be removed from the playlists of all synced devices.",
} as const;

/** A library's name in the tree, as rekordbox spells it. */
export const LIBRARY_NAMES: Record<DeviceFormat, string> = {
  deviceLibrary: "Device Library",
  oneLibrary: "OneLibrary",
};

/**
 * The Devices section: each stick, and under a stick that has been opened,
 * its libraries. A stick is a branch whether or not it has been read, so it
 * can be opened; what is under it is read then and not before.
 */
export function withDeviceLibraries(
  devices: readonly TreeNode[],
  loaded: ReadonlyMap<string, readonly DeviceLibrary[]>,
  t: (label: string) => string = (label) => label,
): TreeNode[] {
  const out: TreeNode[] = [];
  for (const device of devices) {
    out.push({ ...device, lazy: true, expanded: false });
    const path = devicePath(device.id);
    const libraries = path === null ? undefined : loaded.get(path);
    if (path === null || !libraries) continue;
    const mount = path;
    const primary = libraries.find((library) => library.logical);
    const pushLibrary = (library: DeviceLibrary, depth: number, logical: boolean, access: TreeNode["deviceAccess"]) => {
      const ref = (role: DeviceNodeRole, id = "0") => deviceNodeId({ path: mount, format: library.format, role, id, logical });
      const state = {
        ...(access ? { deviceAccess: access } : {}),
        ...(logical && library.editRevision ? { deviceEditRevision: library.editRevision } : {}),
      };
      if (!logical) {
        out.push({ id: ref("library"), name: t(LIBRARY_NAMES[library.format]), kind: "deviceLibrary", depth, ...state });
      }
      const headings = logical ? depth : depth + 1;
      out.push({ id: ref("allTracks"), name: t("All Tracks"), kind: "deviceAllTracks", depth: headings, childCount: library.tracks, ...state });
      out.push({ id: ref("playlists"), name: t("Playlists"), kind: "devicePlaylists", depth: headings, ...state });
      for (const node of library.nodes) {
        out.push({
          id: ref("node", node.id),
          name: node.name,
          kind: node.folder ? "deviceFolder" : "devicePlaylist",
          depth: headings + 1 + node.depth,
          childCount: node.count,
          ...state,
          // Folders arrive closed, as the collection's do in a fresh tree.
          ...(node.folder ? { expanded: false } : {}),
        });
      }
    };
    if (primary) {
      if (!primary.editRevision) out.push({
        id: `${DIAGNOSTICS}review:${path}`, name: t("Review device catalogs before editing"), kind: "note", depth: device.depth + 1,
      });
      pushLibrary(primary, device.depth + 1, true, primary.editRevision ? "editable" : "review");
      out.push({
        id: `${DIAGNOSTICS}${path}`, name: t("Catalog diagnostics"), kind: "deviceLibrary",
        depth: device.depth + 1, expanded: false, deviceAccess: "diagnostic",
      });
    }
    for (const library of libraries) {
      pushLibrary(library, device.depth + (primary ? 2 : 1), false, primary ? "diagnostic" : undefined);
    }
  }
  return out;
}

/**
 * The view a node under a stick opens: a playlist's tracks, or every track
 * of the library under All Tracks and under the Playlists heading, which
 * rekordbox fills with the library's tracks too [OBS 7.2.14, Winrig
 * 2026-10-08: "Playlists (4 Tracks)" on a four-track stick]. The library's
 * own heading and a folder open empty [UNKNOWN: not captured].
 */
export function deviceSource(node: TreeNode, revision = 0): ViewSpec["source"] | null {
  if (node.id.startsWith(DIAGNOSTICS)) return { kind: "folder", path: "" };
  const ref = parseDeviceNodeId(node.id);
  if (!ref) return null;
  const playlist = node.kind === "deviceAllTracks" || node.kind === "devicePlaylists" ? "0" : node.kind === "devicePlaylist" ? ref.id : null;
  if (playlist === null) return { kind: "folder", path: "" };
  return { kind: "device", path: ref.path, format: ref.format, playlist, revision };
}

/** A library's playlists, by node, for an Add To Playlist submenu. */
export function devicePlaylistsOf(
  nodes: readonly TreeNode[],
  path: string,
  format: DeviceFormat,
  logical = false,
): { id: string; name: string }[] {
  return nodes.flatMap((node) => {
    if (node.kind !== "devicePlaylist") return [];
    const ref = parseDeviceNodeId(node.id);
    return ref && ref.path === path && ref.format === format && Boolean(ref.logical) === logical ? [{ id: ref.id, name: node.name }] : [];
  });
}

export function canEditDeviceNode(node: TreeNode): boolean {
  return node.deviceAccess !== "diagnostic" && node.deviceAccess !== "review";
}

/**
 * Where a new playlist or folder made from `node`'s menu goes in its
 * library: inside a folder, under the Playlists heading for the heading
 * itself. `null` for a node no playlist can be made under.
 */
export function deviceParentFor(node: TreeNode): string | null {
  const ref = parseDeviceNodeId(node.id);
  if (!ref) return null;
  if (node.kind === "devicePlaylists") return "0";
  if (node.kind === "deviceFolder") return ref.id;
  return null;
}

/**
 * The stick a drag dropped on `node` exports to, by mount path, or `null`
 * where the Devices tree takes no such drop.
 *
 * rekordbox exports what is dragged onto a stick in its Devices tree
 * ("Drag tracks from [Collection] to [the device] in [Devices]" and "Drag a
 * playlist to [Devices]", rekordbox 7.2.18 manual p. 108). Which rows take
 * which drag is its own [static, rekordbox 7.2.19.0342 macOS arm64]:
 *
 * - Tracks: `BrowseTreeViewItem::getDragSourceActionFromList` @0x1002a2f4c
 *   sends a track list dropped on the stick's own row (`isDeviceName`), a
 *   library heading (`isDeviceLibraryName`) or its All Tracks
 *   (`isDeviceAllTracks`) to `getListActionAtDevAllTracks` @0x1002a3614,
 *   which exports tracks dragged from the collection's lists (action
 *   0x4003). A drop on one of the stick's playlists or folders adds to that
 *   playlist there (`getListActionAtDevPlaylistList` @0x1002a3854), which
 *   this export does not do, so those rows take no tracks here.
 * - Playlists and folders: `getTreeActionAtDevNameRoot` @0x1002a28dc takes
 *   them on the stick's own row only (action 0x4005, exported by
 *   `TreeViewer::treeMessageExportListByDragAndDrop` @0x10156b024).
 */
export function deviceDropPath(node: TreeNode, carrying: "tracks" | "playlist"): string | null {
  if (node.kind === "device") return devicePath(node.id);
  if (!canEditDeviceNode(node)) return null;
  if (carrying === "playlist") return null;
  if (node.kind !== "deviceLibrary" && node.kind !== "deviceAllTracks") return null;
  return parseDeviceNodeId(node.id)?.path ?? null;
}
