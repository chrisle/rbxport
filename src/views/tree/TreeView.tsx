/**
 * Library tree: Collection, Playlists (folders and lists), Histories, Devices,
 * and the Explorer's folders.
 *
 * Flattened to a single array of visible nodes so it virtualizes the same way
 * the track table does; thousands of playlists cost the same as ten.
 */
import { SearchField } from "@/components/SearchField";
import { TREE_SEARCH_OPTIONS } from "@/lib/search";

import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { TREE_ROOT, type TreeNode } from "@/ipc/types";
import styles from "./TreeView.module.css";
import { DeviceIcon, EjectIcon, FolderIcon, HistoryIcon, ListIcon, NoteIcon, SmartListIcon } from "@/components/icons";
import { ContextMenu } from "@/components/ContextMenu";
import { deviceTreeMenu, treeMenu, type MenuTarget } from "@/lib/contextMenus";
import {
  branchIds, childrenOf, containerOf, emptySources, isHistorySession, newlyClosed, nodesForSource, sourceOf,
  subtreeIds, toggle, visibleNodes, searchTree, type TreeSearchScope, type Source,
} from "@/lib/tree";
import { SourceRail } from "./SourceRail";
import { browseListVars } from "@/lib/preferences";
import { usePreferences } from "@/store/usePreferences";
import type { TreeExpansion } from "@/lib/session";
import { runCommand } from "@/lib/commands";
import { useCommands } from "@/store/useCommands";
import { exportsToFile, publishTreeMenuState } from "@/lib/menuBar";
import { canEditDeviceNode, deviceDropPath, parseDeviceNodeId } from "@/lib/deviceLibrary";
import { useTranslation } from "@/i18n";

/**
 * The drag type a playlist or folder carries its id in while it is picked up,
 * so a stick in either browser's tree can tell it from tracks and take it.
 */
export const TREE_NODE_DRAG = "application/x-rbx-tree-node";

type MoveEdge = "above" | "below" | "into";

/**
 * The name, while it is being typed over.
 *
 * Opens with the whole name selected, as renaming in a file manager does, so
 * typing replaces it and a click puts the caret somewhere instead. Enter and
 * a click elsewhere commit; Escape puts the old name back.
 */
function RenameField({ name, onCommit, onCancel }: {
  name: string;
  onCommit: (name: string) => void;
  onCancel: () => void;
}) {
  const [text, setText] = useState(name);
  // Committed once: Enter moves the focus away, and the blur that follows
  // would otherwise write the same name a second time.
  const done = useRef(false);
  const finish = (commit: boolean) => {
    if (done.current) return;
    done.current = true;
    if (commit) onCommit(text.trim());
    else onCancel();
  };
  return (
    <input
      className={styles.rename}
      aria-label={`Rename ${name}`}
      value={text}
      autoFocus
      onFocus={(e) => e.currentTarget.select()}
      onChange={(e) => setText(e.target.value)}
      // The row beneath would otherwise select, drag or open its menu.
      onMouseDown={(e) => e.stopPropagation()}
      onContextMenu={(e) => e.stopPropagation()}
      onDragStart={(e) => e.preventDefault()}
      onBlur={() => finish(true)}
      onKeyDown={(e) => {
        if (e.key === "Enter") finish(true);
        else if (e.key === "Escape") finish(false);
        else return;
        e.preventDefault();
        e.stopPropagation();
      }}
    />
  );
}

const Row = memo(function Row({
  node, selected, branch, open, onSelect, onToggle, droppable, deviceDroppable, onDropTracks, onDropDeviceTracks,
  onDropFiles, onMenu, count,
  renaming, onRename, onRenameEnd, onRenameStart, doubleClickToEdit,
  movable, moveEdge, onMoveStart, onMoveOver, onMoveDrop, onMoveEnd,
  onEjectDevice, ejecting, deviceBusy, tracksToDevice, onDropTracksOnDevice, playlistToDevice, onDropNodeOnDevice,
  libraryError,
}: {
  node: TreeNode;
  selected: boolean;
  /** This row is being renamed, so its name is an input rather than a label. */
  renaming: boolean;
  onRename: ((node: TreeNode, name: string) => void) | undefined;
  onRenameEnd: (() => void) | undefined;
  onRenameStart: ((node: TreeNode) => void) | undefined;
  doubleClickToEdit: boolean;
  /** This node can be picked up and moved somewhere else in the tree. */
  movable: boolean;
  /**
   * How this row would take the drop: a line above or below it for a place
   * among its siblings, `into` for a folder that would swallow it.
   */
  moveEdge: MoveEdge | null;
  onMoveStart: ((node: TreeNode) => void) | undefined;
  onMoveOver: ((node: TreeNode, edge: MoveEdge) => boolean) | undefined;
  onMoveDrop: ((node: TreeNode, edge: MoveEdge) => boolean) | undefined;
  onMoveEnd: (() => void) | undefined;
  /** The playlist's track count, when Preferences asks for it on the tree. */
  count: number | undefined;
  /** Whether a track drag could land here. */
  droppable: boolean;
  /** Whether collection tracks can be exported into this device playlist. */
  deviceDroppable: boolean;
  onDropTracks: ((playlistId: string) => void) | undefined;
  onDropDeviceTracks: (() => void) | undefined;
  /**
   * Files dragged in from outside the app, dropped on this row: a playlist's
   * id, the All Tracks root (`"all"`), or the Playlists root's (`"playlists"`) or a playlist folder's, where
   * each dropped folder becomes a playlist, as in rekordbox.
   */
  onDropFiles: ((target: string, files: File[]) => void) | undefined;
  onMenu: ((node: TreeNode, at: { x: number; y: number }) => void) | undefined;
  /** Whether anything sits under this node, so it can be opened at all. */
  branch: boolean;
  open: boolean;
  onSelect: (node: TreeNode) => void;
  onToggle: (node: TreeNode) => void;
  onEjectDevice: ((node: TreeNode) => void) | undefined;
  ejecting: boolean;
  deviceBusy: boolean;
  /** The stick the tracks in hand would be exported to if dropped here. */
  tracksToDevice: string | null;
  onDropTracksOnDevice: ((path: string) => void) | undefined;
  /** The stick a playlist or folder dropped here would be exported to. */
  playlistToDevice: string | null;
  onDropNodeOnDevice: ((nodeId: string, path: string) => void) | undefined;
  libraryError: string | undefined;
}) {
  // A history node is a session, or the year or month one is filed under —
  // one kind, told apart by whether anything sits beneath it. A month whose
  // every session was deleted has nothing beneath it but is still a folder,
  // which the backend says by sending it an open/closed state.
  const historyFolder = node.kind === "history" && (branch || node.expanded !== undefined);
  const Icon =
    node.kind === "folder" || node.kind === "directory" || historyFolder ||
    node.kind === "devicePlaylists" || node.kind === "deviceFolder"
      ? FolderIcon
      : node.kind === "history"
        ? HistoryIcon
        : node.kind === "allTracks" || node.kind === "deviceAllTracks"
          ? NoteIcon
          : node.kind === "device" || node.kind === "deviceLibrary"
            ? DeviceIcon
            : node.kind === "smartPlaylist"
              ? SmartListIcon
              : ListIcon;
  // Whether the drag is over this row right now. Only the row under the
  // pointer is marked — every playlist lighting up for the whole drag read
  // as a grid of errors — and a drag that ends elsewhere clears it.
  const [over, setOver] = useState(false);
  const pressedOnSelected = useRef(false);
  // A file dragged in from Finder/Explorer never sets `dragging`/`droppable`
  // (nothing inside the app started that drag), so it is its own path: any
  // playlist or All Tracks row that was given `onDropFiles` takes one, gated on the
  // browser's own file-drag signal instead. So do the Playlists root and a
  // playlist folder, which make a playlist of each folder dropped there.
  const fileDroppable = Boolean(onDropFiles)
    && (node.kind === "playlist" || node.kind === "folder" || node.kind === "allTracks" || node.id === "playlists");
  useEffect(() => {
    if (!droppable && !deviceDroppable && !fileDroppable && tracksToDevice === null && playlistToDevice === null) setOver(false);
  }, [droppable, deviceDroppable, fileDroppable, tracksToDevice, playlistToDevice]);
  /** A playlist or folder from either tree is in hand, and this stick takes it. */
  const takesNode = (e: React.DragEvent<HTMLDivElement>) =>
    playlistToDevice !== null && e.dataTransfer.types.includes(TREE_NODE_DRAG);
  const moveEdgeAt = (e: React.DragEvent<HTMLDivElement>): MoveEdge => {
    const box = e.currentTarget.getBoundingClientRect();
    const y = e.clientY - box.top;
    // A folder's middle swallows the node; its edges place it alongside.
    if (node.kind === "devicePlaylists" ||
      ((node.kind === "folder" || node.kind === "deviceFolder") && y > box.height / 3 && y < box.height * 2 / 3)) return "into";
    return y > box.height / 2 ? "below" : "above";
  };
  const takeDrag = (e: React.DragEvent<HTMLDivElement>) => {
    // A stick exports what is dropped on it, as rekordbox's Devices tree
    // does; checked first, since a playlist picked up in this same tree is
    // also a move in hand, and a stick is no place in the playlists.
    if (takesNode(e) || tracksToDevice !== null) {
      e.preventDefault();
      e.dataTransfer.dropEffect = "copy";
      setOver(true);
      return;
    }
    // A node being moved takes precedence: the same row is both a place to
    // put tracks and a place in the tree, and only one of those is in hand.
    if (onMoveOver) {
      if (onMoveOver(node, moveEdgeAt(e))) {
        e.preventDefault();
        e.dataTransfer.dropEffect = "move";
      }
      return;
    }
    // A file drag from outside the app: `dataTransfer.files` is empty
    // until the drop, but `types` carries "Files" throughout, which is
    // the browser's own signal that this is worth taking.
    if (!droppable && !deviceDroppable && fileDroppable && e.dataTransfer.types.includes("Files")) {
      e.preventDefault();
      e.dataTransfer.dropEffect = "copy";
      setOver(true);
      return;
    }
    // Only a playlist takes tracks: a folder holds playlists, and dropping
    // into one would have to invent which.
    if (!droppable && !deviceDroppable) return;
    e.preventDefault();
    e.dataTransfer.dropEffect = "copy";
    setOver(true);
  };
  const item = (
    <div
      className={styles.node}
      data-selected={selected || undefined}
      data-kind={node.kind}
      data-file-drop-playlist={fileDroppable ? node.id : undefined}
      data-ejecting={ejecting || undefined}
      style={{ paddingLeft: `${14 + node.depth * 20}px` }}
      // A note is information, not a place: nothing to select.
      onMouseDown={() => node.kind !== "note" && onSelect(node)}
      draggable={movable && !renaming}
      onKeyDown={(e) => {
        if (e.key !== "F2" || renaming || !onRenameStart) return;
        e.preventDefault();
        onRenameStart(node);
      }}
      onDragStart={(e) => {
        if (!movable) return;
        // Stops the drag being read as a track drag by the rows' own handlers.
        e.stopPropagation();
        // Moved within the playlists, or copied onto a stick as an export.
        e.dataTransfer.effectAllowed = "copyMove";
        e.dataTransfer.setData("text/plain", node.id);
        e.dataTransfer.setData(TREE_NODE_DRAG, node.id);
        onMoveStart?.(node);
      }}
      onDragEnd={() => onMoveEnd?.()}
      // Taken on entering as well as over: a drop let go just after the
      // pointer reached a row can be decided by its `dragenter` alone, as
      // the track list's rows found (see `takeReorder` in TrackTable).
      onDragEnter={takeDrag}
      onDragOver={takeDrag}
      onDragLeave={(e) => {
        // Leaving for one of the row's own children is not leaving the row.
        if (e.currentTarget.contains(e.relatedTarget as Node | null)) return;
        setOver(false);
      }}
      onDrop={(e) => {
        setOver(false);
        if (takesNode(e) && playlistToDevice !== null) {
          e.preventDefault();
          const id = e.dataTransfer.getData(TREE_NODE_DRAG);
          // Not a move: the node stays where it is in the playlists.
          onMoveEnd?.();
          if (id !== "") onDropNodeOnDevice?.(id, playlistToDevice);
          return;
        }
        if (tracksToDevice !== null) {
          e.preventDefault();
          onDropTracksOnDevice?.(tracksToDevice);
          return;
        }
        if (onMoveDrop) {
          if (onMoveDrop(node, moveEdgeAt(e))) e.preventDefault();
          return;
        }
        if (!droppable && !deviceDroppable && fileDroppable && e.dataTransfer.files.length > 0) {
          e.preventDefault();
          onDropFiles?.(node.id, Array.from(e.dataTransfer.files));
          return;
        }
        if (!droppable && !deviceDroppable) return;
        e.preventDefault();
        if (deviceDroppable) onDropDeviceTracks?.();
        else onDropTracks?.(node.id);
      }}
      data-move={moveEdge ?? undefined}
      onContextMenu={(e) => {
        // Only kinds with an applicable tree menu.
        if (!MENU_KINDS.has(node.kind) || !onMenu) return;
        e.preventDefault();
        onMenu(node, { x: e.clientX, y: e.clientY });
      }}
      data-droppable={(droppable || deviceDroppable || fileDroppable || tracksToDevice !== null) || undefined}
      data-device-track-drop={deviceDroppable || undefined}
      data-over={((droppable || deviceDroppable || fileDroppable || tracksToDevice !== null || playlistToDevice !== null) && over) || undefined}
      role="treeitem"
      aria-selected={selected}
      aria-expanded={branch ? open : undefined}
      tabIndex={selected ? 0 : -1}
    >
      <div
        className={styles.twistyWrapper}
        data-open={(branch && open) || undefined}
        data-leaf={!branch || undefined}
        role={branch ? "button" : undefined}
        // Stops the row's own mousedown from also selecting: opening a folder
        // and moving to it are different intentions.
        onMouseDown={(e) => {
          if (!branch) return;
          e.stopPropagation();
          e.preventDefault();
          onToggle(node);
        }}
      >
        <span
          className={styles.twisty}
          aria-label={branch ? `${open ? "Collapse" : "Expand"} ${node.name}` : undefined}
        />
      </div>
      {node.kind === "collection" || node.kind === "histories" || node.kind === "explorer" ||
      node.kind === "note" ? null : (
        <Icon className={styles.icon} />
      )}
      {renaming ? (
        <RenameField
          name={node.name}
          onCommit={(name) => {
            // An unchanged or emptied name is a cancel: a playlist with no
            // name at all cannot be picked out of the tree again.
            if (name !== "" && name !== node.name) onRename?.(node, name);
            onRenameEnd?.();
          }}
          onCancel={() => onRenameEnd?.()}
        />
      ) : (
        <span className={styles.label}
          onMouseDown={(e) => {
            // Capture selection before the row's mousedown selects it.
            pressedOnSelected.current = selected && e.button === 0 && !e.shiftKey && !e.metaKey && !e.ctrlKey;
          }}
          onClick={() => {
            if (!doubleClickToEdit && pressedOnSelected.current) onRenameStart?.(node);
          }}
          onDoubleClick={(e) => {
            if (doubleClickToEdit && !e.shiftKey && !e.metaKey && !e.ctrlKey) onRenameStart?.(node);
          }}
        >{node.name}</span>
      )}
      {count !== undefined && !renaming ? (
        <span className={styles.count} aria-label={`${count} tracks`}>({count})</span>
      ) : null}
      {node.kind === "device" && onEjectDevice ? (
        <button
          type="button"
          className={styles.ejectButton}
          aria-label={`Eject ${node.name}`}
          title={`Safely eject ${node.name}`}
          disabled={deviceBusy}
          onMouseDown={(e) => e.stopPropagation()}
          onClick={(e) => {
            e.stopPropagation();
            onEjectDevice(node);
          }}
        >
          <EjectIcon />
        </button>
      ) : null}
    </div>
  );
  return (
    <>
      {item}
      {libraryError === undefined ? null : (
        <p className={styles.libraryError} role="alert" style={{ paddingLeft: `${34 + node.depth * 20}px` }}>
          {libraryError}
        </p>
      )}
    </>
  );
});

/** The tree kinds a right-click opens a menu over. */
const MENU_KINDS: ReadonlySet<TreeNode["kind"]> = new Set([
  "directory", "collection", "playlist", "smartPlaylist", "folder", "device", "devicePlaylists", "deviceFolder", "devicePlaylist",
]);

/** A stick's own playlists and folders, which its menus and renames act on. */
function isDeviceMenuKind(kind: TreeNode["kind"]): kind is "devicePlaylists" | "deviceFolder" | "devicePlaylist" {
  return kind === "devicePlaylists" || kind === "deviceFolder" || kind === "devicePlaylist";
}

/** The measured row pitch, `--s-row-height`. */
const TREE_ROW_H = 25;

export interface TreeViewProps {
  nodes: readonly TreeNode[];
  /** Failures to read the current device library, keyed by device tree node ID. */
  deviceLibraryErrors?: ReadonlyMap<string, string>;
  selectedId: string | null;
  /** The main browser's tree or the sub-browser's: whose commands it registers. */
  side?: "main" | "sub";
  onSelect: (node: TreeNode) => void;
  /** Write a playlist or folder to the stick mounted at `path`. */
  onExport?: (node: TreeNode, path: string) => void;
  /** The sticks Export Playlist and Export Folder list, by mount path. */
  exportDevices?: readonly MenuTarget[];
  /** Export a playlist to a file: an m3u8 or rekordbox's tab-separated txt. */
  onExportFile?: (node: TreeNode, format: "m3u8" | "txt") => void;
  /** Import an Explorer folder as a named playlist under Playlists. */
  onImportFolderPlaylist?: (node: TreeNode) => void;
  /** Create, delete and rename, which the shell owns because they write. */
  onCreatePlaylist?: (parent: TreeNode, onCreated?: (created: TreeNode) => void) => void;
  onCreateFolder?: (parent: TreeNode, onCreated?: (created: TreeNode) => void) => void;
  onDeleteNode?: (node: TreeNode) => void;
  onRenameNode?: (node: TreeNode, name: string) => void;
  /**
   * Put `node` under `parent` at `index` among that parent's children.
   *
   * `parent` is `TREE_ROOT` for the top of the playlists. Absent where the
   * tree cannot be rearranged, which is what makes the rows undraggable.
   */
  onMoveNode?: ((node: TreeNode, parent: string, index: number) => void) | undefined;
  /**
   * The Playlist Palette is showing, so a playlist can be dragged to it. That
   * writes nothing, so it is offered over a locked library too.
   */
  palette?: boolean;
  /** rekordbox is running, so every write is greyed rather than raced. */
  readOnly?: boolean;
  /** Preferences: the number of tracks after each playlist's name. */
  showCounts?: boolean;
  /** True while tracks are being dragged, so playlists can offer themselves. */
  dragging?: boolean;
  /** Collection track ids can be exported into a USB playlist. */
  canDropToDevicePlaylists?: boolean;
  /** Drop the dragged tracks onto a playlist. */
  onDropTracks?: (playlistId: string) => void;
  /** Export collection tracks to the stick, then add them to this playlist. */
  onDropDeviceTracks?: (node: TreeNode) => void;
  /**
   * The tracks in hand are the collection's, so a stick in the Devices tree
   * can take them; files the library does not hold, and a stick's own
   * tracks, are not.
   */
  draggingToDevice?: boolean;
  /** Export the dragged tracks to the stick mounted at `path`. */
  onDropTracksOnDevice?: (path: string) => void;
  /**
   * Files dragged in from outside the app (Finder, Explorer), dropped onto a
   * playlist, or onto the Playlists root (`"playlists"`) or a playlist folder.
   */
  onDropFiles?: ((target: string, files: File[]) => void) | undefined;
  /**
   * A lazy node was opened: read what is under it. The Explorer's folders,
   * whose children are not known until somebody looks.
   */
  onExpand?: (node: TreeNode, openedByUser?: boolean) => void;
  /** Main-tree folder choices restored from the previous app session. */
  initialExpansion?: TreeExpansion;
  /** Keeps main-tree folder choices current for the next app session. */
  onExpansionChange?: (expansion: TreeExpansion) => void;
  /** Opens the Sync Manager from the foot of the rail; the sub-browser has no Sync button. */
  onOpenSync?: () => void;
  /** Create New Intelligent Playlist under the node, and Edit the Intelligent Playlist. */
  onCreateSmartPlaylist?: (parent: TreeNode, onCreated?: (created: TreeNode) => void) => void;
  onEditSmartPlaylist?: (node: TreeNode) => void;
  /** Add Artwork on a playlist or folder. */
  onAddArtwork?: (node: TreeNode) => void;
  /**
   * Sort Items: a folder's, or the Playlists heading's, children put in name
   * order. `searching` is true when it was asked for over the tree's search
   * results, which rekordbox refuses.
   */
  onSortItems?: (folder: TreeNode, searching?: boolean) => void;
  /** Add To Shortcut: the rail takes the node as a button of its own. */
  onAddToShortcut?: (node: TreeNode) => void;
  /** The rail's shortcut buttons, what opens one, and what deletes one. */
  railShortcuts?: readonly { id: string; name: string; selected: boolean }[];
  onOpenShortcut?: (id: string) => void;
  onDeleteShortcut?: (id: string) => void;
  /** Safely eject a connected volume from its row in the Devices tree. */
  onEjectDevice?: (node: TreeNode) => void;
  onFindDeviceDuplicates?: (node: TreeNode) => void;
  /**
   * A stick's own playlists: create under its Playlists heading or a folder,
   * rename and delete. Each acts on the library the node belongs to.
   */
  onDeviceCreate?: (parent: TreeNode, folder: boolean) => void;
  onDeviceRename?: (node: TreeNode, name: string) => void;
  onDeviceDelete?: (node: TreeNode) => void;
  /** Import Playlist: a stick's playlist copied into the collection. */
  onDeviceImport?: (node: TreeNode) => void;
  ejectingDeviceId?: string | null;
  deviceBusy?: boolean;
}

export const TreeView = memo(function TreeView({
  nodes, selectedId, side = "main", onSelect, dragging, canDropToDevicePlaylists, onDropTracks, onDropDeviceTracks,
  onDropFiles, onExport, exportDevices, onExportFile, onImportFolderPlaylist,
  draggingToDevice = false, onDropTracksOnDevice,
  onCreatePlaylist, onCreateFolder, onDeleteNode, onRenameNode, onMoveNode, palette = false, readOnly = false,
  onExpand, showCounts = false, onOpenSync,
  initialExpansion, onExpansionChange,
  onCreateSmartPlaylist, onEditSmartPlaylist, onAddArtwork, onAddToShortcut, onSortItems,
  railShortcuts, onOpenShortcut, onDeleteShortcut,
  onEjectDevice, onFindDeviceDuplicates, ejectingDeviceId, deviceBusy = false,
  onDeviceCreate, onDeviceRename, onDeviceDelete, onDeviceImport, deviceLibraryErrors,
}: TreeViewProps) {
  const t = useTranslation();
  const { advanced: { doubleClickToEdit }, view } = usePreferences();
  // Browse › FontSize is shared with the track list; Line Space is the tree's own.
  const listVars = browseListVars(view, TREE_ROW_H);
  const [query, setQuery] = useState("");
  const [scope, setScope] = useState<TreeSearchScope>("all");
  const searched = query.trim() !== "";
  /** The tree menu: where it is, and which node it was opened on. */
  const [menu, setMenu] = useState<{ x: number; y: number; node: TreeNode } | null>(null);

  // The Playlist menu's commands (see `src/lib/commands.ts`), on the selected
  // node: the native menu's items run these, and the tree menu runs the same
  // handlers on the node it was opened on.
  const selectedNode = useMemo(() => nodes.find((n) => n.id === selectedId) ?? null, [nodes, selectedId]);
  // Selection belongs to this pane's request. Later input/navigation or a
  // closed/reopened sub-browser must not be displaced by a delayed create.
  const [creationOwner] = useState(() => ({ live: false, version: 0 }));
  useLayoutEffect(() => {
    creationOwner.live = true;
    // Typing and clicking in the intelligent playlist dialog is the command
    // being answered, not the user moving on.
    const retire = (e: Event) => {
      if (e.target instanceof Element && e.target.closest("[data-smart-editor]")) return;
      creationOwner.version++;
    };
    window.addEventListener("mousedown", retire, true);
    window.addEventListener("keydown", retire, true);
    return () => {
      creationOwner.live = false;
      creationOwner.version++;
      window.removeEventListener("mousedown", retire, true);
      window.removeEventListener("keydown", retire, true);
    };
  }, [creationOwner]);
  useLayoutEffect(() => { creationOwner.version++; }, [creationOwner, selectedId, query, scope]);
  // A made playlist or folder is selected and its name opened for typing, as
  // rekordbox's `treeMessageAddItem` does [OBS static, 7.2.19 arm64: selects
  // the new item, then the inline name editor; live behavior not observed].
  // The rename commits through the ordinary rename, and only if the name changed.
  const beginRenameRef = useRef<(node: TreeNode) => void>(() => {});
  // An intelligent playlist is named in its own dialog, so it is selected and
  // nothing more [OBS static: `CriteriaCallback::willHideWindow` @0x101588b54
  // calls `TreeViewer::setSelectItem` @0x10155d2b4, no edit, no focus grab].
  const createdBy = (create: ((node: TreeNode, onCreated?: (created: TreeNode) => void) => void) | undefined, rename = true) =>
    (node: TreeNode) => {
      if (!create) return;
      const version = ++creationOwner.version;
      create(node, (made) => {
        if (!creationOwner.live || creationOwner.version !== version) return;
        onSelect(made);
        if (rename) beginRenameRef.current(made);
      });
    };
  const createPlaylist = createdBy(onCreatePlaylist);
  const createFolder = createdBy(onCreateFolder);
  const createSmartPlaylist = createdBy(onCreateSmartPlaylist, false);
  const onSelected = (run: ((node: TreeNode) => void) | undefined) => () => {
    if (!run || selectedNode === null) return false;
    run(selectedNode);
    return true;
  };
  const onFileExport = onExportFile && ((format: "m3u8" | "txt") => {
    if (selectedNode === null || !exportsToFile(selectedNode.kind)) return false;
    onExportFile(selectedNode, format);
    return true;
  });
  useCommands({
    // Menu and key dispatch follow the focused tree or its paired list.
    // Keep search ownership here even when its results are no longer focused.
    sortItems: () => {
      if (!onSortItems || (selectedNode?.kind !== "folder" && selectedNode?.kind !== "collection")) return false;
      onSortItems(selectedNode, searched);
      return true;
    },
    exportPlaylist: ({ target, subject }) => {
      const node = subject === undefined ? selectedNode : nodes.find(item => item.id === subject);
      if (!target || !onExport || !node || !(["playlist", "smartPlaylist", "folder", "collection"].includes(node.kind) || isHistorySession(nodes, node)) || (node.kind === "collection" && childrenOf(nodes, TREE_ROOT).length === 0) || !exportDevices?.some(item => item.id === target)) return false;
      onExport(node, target);
      return true;
    },
    importPlaylist: ({ subject }) => {
      const node = subject === undefined ? selectedNode : nodes.find(item => item.id === subject);
      if (!onDeviceImport || node?.kind !== "devicePlaylist" || readOnly || deviceBusy) return false;
      onDeviceImport(node);
      return true;
    },
    createPlaylist: onSelected(onCreatePlaylist && createPlaylist),
    createIntelligentPlaylist: onSelected(onCreateSmartPlaylist && createSmartPlaylist),
    createFolder: onSelected(onCreateFolder && createFolder),
    deletePlaylist: onSelected(onDeleteNode),
    exportPlaylistTxt: () => onFileExport?.("txt") ?? false,
    exportPlaylistM3u8: () => onFileExport?.("m3u8") ?? false,
  }, side);
  useEffect(() => {
    const parent = selectedNode?.kind === "collection" ? TREE_ROOT : selectedNode?.id;
    publishTreeMenuState(side, {
      kind: selectedNode?.kind ?? null,
      hasChildren: parent !== undefined && childrenOf(nodes, parent).length > 0,
      historySession: selectedNode !== null && isHistorySession(nodes, selectedNode),
      devices: exportDevices, busy: deviceBusy,
    });
  }, [side, selectedNode, nodes, exportDevices, deviceBusy]);
  useEffect(() => () => publishTreeMenuState(side, null), [side]);
  /** The row whose name is being typed over, if any. */
  const [renamingId, setRenamingId] = useState<string | null>(null);
  const endRename = useCallback(() => setRenamingId(null), []);
  const beginRename = useCallback((node: TreeNode) => {
    if (!readOnly && onRenameNode &&
        (node.kind === "playlist" || node.kind === "smartPlaylist" || node.kind === "folder")) {
      setRenamingId(node.id);
    }
    // A stick's playlist or folder renames in place, as rekordbox's does
    // [OBS 7.2.14: a click on the selected row]; not while it is busy.
    if (!readOnly && !deviceBusy && canEditDeviceNode(node) && onDeviceRename && (node.kind === "devicePlaylist" || node.kind === "deviceFolder")) {
      setRenamingId(node.id);
    }
  }, [readOnly, onRenameNode, deviceBusy, onDeviceRename]);
  beginRenameRef.current = beginRename;
  const renameNode = useCallback((node: TreeNode, name: string) => {
    if (node.kind === "devicePlaylist" || node.kind === "deviceFolder") onDeviceRename?.(node, name);
    else onRenameNode?.(node, name);
  }, [onRenameNode, onDeviceRename]);
  const canRename = Boolean(onRenameNode) || Boolean(onDeviceRename);
  useEffect(() => {
    if (readOnly) endRename();
  }, [readOnly, endRename]);

  /** The node in hand while it is being dragged somewhere else in the tree. */
  const [moving, setMoving] = useState<TreeNode | null>(null);
  const [moveTo, setMoveTo] = useState<
    { node: TreeNode; edge: MoveEdge } | null
  >(null);
  const endMove = useCallback(() => {
    setMoving(null);
    setMoveTo(null);
  }, []);

  // The row that started a node drag can go away mid-drag, and then its
  // `dragend` never arrives: the stale move would take the next drop, so a
  // track drag that begins (or any drag that ends) puts the node down.
  useEffect(() => {
    if (dragging) endMove();
  }, [dragging, endMove]);
  useEffect(() => {
    if (!moving) return;
    window.addEventListener("dragend", endMove);
    window.addEventListener("drop", endMove);
    return () => {
      window.removeEventListener("dragend", endMove);
      window.removeEventListener("drop", endMove);
    };
  }, [moving, endMove]);

  /** Everything the node in hand would take with it, which it cannot land in. */
  const carriedIds = useMemo(
    () => (moving ? subtreeIds(nodes, moving) : null),
    [moving, nodes],
  );

  const canMoveTo = useCallback((node: TreeNode) => {
    if (!moving || !carriedIds || carriedIds.has(node.id)) return false;
    if (moving.kind === "devicePlaylist" || moving.kind === "deviceFolder") {
      if (deviceBusy || !canEditDeviceNode(node) || !isDeviceMenuKind(node.kind)) return false;
      const source = parseDeviceNodeId(moving.id);
      const target = parseDeviceNodeId(node.id);
      return source?.logical === true && target?.logical === true && source.path === target.path && source.format === target.format;
    }
    return node.kind === "playlist" || node.kind === "smartPlaylist" || node.kind === "folder";
  }, [moving, carriedIds, deviceBusy]);

  const onMoveOver = useCallback(
    (node: TreeNode, edge: MoveEdge) => {
      if (!canMoveTo(node)) {
        setMoveTo(null);
        return false;
      }
      setMoveTo((at) => (at?.node.id === node.id && at.edge === edge ? at : { node, edge }));
      return true;
    },
    [canMoveTo],
  );

  const onMoveDrop = useCallback((target: TreeNode, edge: MoveEdge) => {
    const node = moving;
    endMove();
    if (!onMoveNode || !node || !canMoveTo(target)) return false;
    if (edge === "into") {
      // A folder's middle says "in here", not where in here, so it appends.
      onMoveNode(node, target.id, childrenOf(nodes, target.id).length);
      return true;
    }
    const parent = containerOf(nodes, target);
    // Counted with the node lifted out, which is how the backend reads it.
    const siblings = childrenOf(nodes, parent).filter((n) => n.id !== node.id);
    const at = siblings.findIndex((n) => n.id === target.id);
    if (at < 0) return false;
    onMoveNode(node, parent, edge === "below" ? at + 1 : at);
    return true;
  }, [moving, canMoveTo, endMove, onMoveNode, nodes]);

  // A playlist or folder dropped on a stick: Export Playlist / Export Folder
  // to it. Found by id in this tree's nodes, which hold the playlists
  // whichever tree it was picked up in.
  const exportDropped = useCallback((nodeId: string, path: string) => {
    const node = nodes.find((n) => n.id === nodeId);
    if (!node || (node.kind !== "playlist" && node.kind !== "smartPlaylist" && node.kind !== "folder")) return;
    onExport?.(node, path);
  }, [nodes, onExport]);
  // Which nodes are closed. Seeded from the tree the backend sent — it marks
  // what should open, and 187 history sessions filed by year and month would
  // otherwise arrive on top of the playlists — and the user's own toggles take
  // over from there.
  const [expansion, setExpansion] = useState(() => ({
    collapsed: new Set(initialExpansion?.collapsed ?? []),
    expanded: new Set(initialExpansion?.expanded ?? []),
  }));
  const collapsed = expansion.collapsed;
  // Every id seeded so far. Only a node the tree has never seen is seeded:
  // re-seeding on every later tree would shut whatever the user had opened
  // each time a playlist changed, and the Explorer's folders arrive a level
  // at a time, each level closed, long after the first tree.
  const seen = useRef<Set<string>>(new Set([
    ...(initialExpansion?.collapsed ?? []),
    ...(initialExpansion?.expanded ?? []),
  ]));
  useEffect(() => {
    const fresh = newlyClosed(nodes, seen.current);
    for (const node of nodes) seen.current.add(node.id);
    if (fresh.length === 0) return;
    setExpansion((current) => {
      const next = new Set(current.collapsed);
      for (const id of fresh) next.add(id);
      return { collapsed: next, expanded: current.expanded };
    });
  }, [nodes]);

  // Persist explicit choices after every toggle (and after newly discovered
  // default-closed nodes are seeded). The parent owns storage so this view is
  // still reusable by the independently stateful Sub-Browser.
  useEffect(() => {
    onExpansionChange?.({
      collapsed: [...expansion.collapsed],
      expanded: [...expansion.expanded],
    });
  }, [expansion, onExpansionChange]);

  // Restoring an open Explorer folder has to read it before its remembered
  // descendants can appear. As each level arrives this effect runs again;
  // useExplorer de-duplicates folders that are loaded or already pending.
  useEffect(() => {
    if (!onExpand) return;
    for (const node of nodes) {
      if (node.lazy === true && expansion.expanded.has(node.id)) onExpand(node);
    }
  }, [nodes, expansion.expanded, onExpand]);

  const onToggle = useCallback(
    (node: TreeNode) => {
      const wasCollapsed = collapsed.has(node.id);
      setExpansion((current) => {
        const nextCollapsed = toggle(current.collapsed, node.id);
        const nextExpanded = new Set(current.expanded);
        if (wasCollapsed) nextExpanded.add(node.id);
        else nextExpanded.delete(node.id);
        return { collapsed: nextCollapsed, expanded: nextExpanded };
      });
      // An explicit open lets the owner refresh its cached children.
      if (node.lazy === true && wasCollapsed) onExpand?.(node, true);
    },
    [collapsed, onExpand],
  );

  const empty = useMemo(() => emptySources(nodes), [nodes]);
  // Both derived in one pass each; per-row lookups would scan the array.
  const branches = useMemo(() => branchIds(nodes), [nodes]);

  // The rail filters: the tree shows one section at a time, the one the
  // selection is in, which is what rekordbox does [OBS 7.2.11] — Histories
  // lit shows the sessions and nothing else. Where you are is read from the
  // selection rather than kept apart from it, so the two cannot disagree.
  const source = useMemo(() => sourceOf(nodes, selectedId), [nodes, selectedId]);
  const visible = useMemo(
    () => query.trim() ? searchTree(nodes, query, scope) : visibleNodes(nodesForSource(nodes, source), collapsed),
    [nodes, source, collapsed, query, scope],
  );
  // Set by a rail click, read once the selection has moved: the section's
  // heading is scrolled to the top, or as near it as the list's end allows;
  // the list ends at its last row, so the bottom of the scroll is the last
  // playlist at the bottom of the pane. A click on a node scrolls nothing;
  // it was in view to be clicked.
  const list = useRef<HTMLDivElement>(null);
  const jumped = useRef(false);
  const jumpTo = useCallback(
    (wanted: Source) => {
      const first = nodesForSource(nodes, wanted)[0];
      if (!first) return;
      jumped.current = true;
      onSelect(first);
    },
    [nodes, onSelect],
  );
  useEffect(() => {
    if (!jumped.current) return;
    jumped.current = false;
    const row = list.current?.querySelector<HTMLElement>("[data-selected]");
    row?.scrollIntoView({ block: "start" });
  }, [selectedId]);

  return (
    <nav className={styles.tree} aria-label="Library" data-browser-pane="tree" data-browser-side={side}>
      <SourceRail
        selected={source}
        onSelect={jumpTo}
        empty={empty}
        onOpenSync={onOpenSync}
        shortcuts={railShortcuts}
        onOpenShortcut={onOpenShortcut}
        onDeleteShortcut={onDeleteShortcut}
      />
      <div className={styles.content}>
      <SearchField className={styles.search} value={query} onChange={setQuery} scope={scope} onScopeChange={setScope}
        options={TREE_SEARCH_OPTIONS} menuWidth={154} label="Search library tree" scopeLabel="Tree search scope" />
      <div className={styles.nodes} role="tree" ref={list} style={listVars}>
        {visible.map((node) => {
          const libraryError = expansion.expanded.has(node.id) ? deviceLibraryErrors?.get(node.id) : undefined;
          return <Row
            key={node.id}
            node={node}
            selected={node.id === selectedId}
            branch={branches.has(node.id)}
            open={!collapsed.has(node.id)}
            onSelect={onSelect}
            onToggle={onToggle}
            droppable={Boolean(dragging) && node.kind === "playlist"}
            deviceDroppable={Boolean(dragging && canDropToDevicePlaylists && onDropDeviceTracks) && node.kind === "devicePlaylist" && canEditDeviceNode(node)}
            onDropTracks={onDropTracks}
            onDropDeviceTracks={onDropDeviceTracks ? () => onDropDeviceTracks(node) : undefined}
            onDropFiles={onDropFiles}
            onMenu={(node, at) => {
              if (node.kind !== "device" || onFindDeviceDuplicates) setMenu({ ...at, node });
            }}
            count={showCounts && (node.kind === "playlist" || node.kind === "devicePlaylist") ? node.childCount : undefined}
            renaming={!readOnly && node.id === renamingId}
            onRename={readOnly ? undefined : renameNode}
            onRenameEnd={endRename}
            onRenameStart={readOnly || !canRename ? undefined : beginRename}
            doubleClickToEdit={doubleClickToEdit}
            movable={
              (palette && (node.kind === "playlist" || node.kind === "smartPlaylist")) ||
              Boolean(onMoveNode) &&
              (node.kind === "playlist" || node.kind === "smartPlaylist" || node.kind === "folder" ||
                (!deviceBusy && node.deviceAccess === "editable" && (node.kind === "devicePlaylist" || node.kind === "deviceFolder")))
            }
            moveEdge={moveTo?.node.id === node.id ? moveTo.edge : null}
            onMoveStart={onMoveNode ? setMoving : undefined}
            onMoveOver={moving ? onMoveOver : undefined}
            onMoveDrop={moving ? onMoveDrop : undefined}
            onMoveEnd={endMove}
            onEjectDevice={onEjectDevice}
            ejecting={node.id === ejectingDeviceId}
            deviceBusy={deviceBusy}
            // Not while a stick is being synced, exported or ejected, as its
            // Eject and its menu are greyed then: a second write would race
            // the one running.
            tracksToDevice={!deviceBusy && Boolean(dragging) && draggingToDevice && onDropTracksOnDevice ? deviceDropPath(node, "tracks") : null}
            onDropTracksOnDevice={onDropTracksOnDevice}
            playlistToDevice={!deviceBusy && onExport ? deviceDropPath(node, "playlist") : null}
            onDropNodeOnDevice={exportDropped}
            libraryError={libraryError === undefined ? undefined : t(libraryError)}
          />;
        })}
        {visible.length === 0 ? (
          <p className={styles.emptyNote}>Nothing here yet.</p>
        ) : null}
      </div>

      </div>

      {menu?.node.kind === "device" ? (
        <ContextMenu
          x={menu.x}
          y={menu.y}
          rows={[{ label: t("Find duplicate playlists"), action: deviceBusy ? null : "findDeviceDuplicates" }]}
          label={t("Device")}
          context={{ inPlaylist: false, hasFile: false, readOnly: false }}
          onChoose={() => onFindDeviceDuplicates?.(menu.node)}
          onClose={() => setMenu(null)}
        />
      ) : menu && isDeviceMenuKind(menu.node.kind) ? (
        <ContextMenu
          x={menu.x}
          y={menu.y}
          rows={deviceTreeMenu(menu.node.kind).map((row) => typeof row !== "string" && !canEditDeviceNode(menu.node) && "action" in row && row.action !== "deviceImportPlaylist" ? { ...row, action: null } : row)}
          label={menu.node.kind === "deviceFolder" ? "Folder" : menu.node.kind === "devicePlaylists" ? "Playlists" : "Playlist"}
          context={{ inPlaylist: false, hasFile: false, readOnly: readOnly || deviceBusy }}
          onChoose={(action) => {
            switch (action) {
              case "deviceCreatePlaylist":
                onDeviceCreate?.(menu.node, false);
                break;
              case "deviceCreateFolder":
                onDeviceCreate?.(menu.node, true);
                break;
              case "deviceDelete":
                onDeviceDelete?.(menu.node);
                break;
              case "deviceImportPlaylist":
                runCommand("importPlaylist", { scope: side, subject: menu.node.id });
                break;
            }
          }}
          onClose={() => setMenu(null)}
        />
      ) : menu ? (
        <ContextMenu
          x={menu.x}
          y={menu.y}
          rows={treeMenu(
            menu.node.kind === "directory" ? "directory" : menu.node.kind === "collection" ? "collection" : menu.node.kind === "folder" ? "folder" : menu.node.kind === "smartPlaylist" ? "smartPlaylist" : "playlist",
            exportDevices,
            childrenOf(nodes, menu.node.kind === "collection" ? TREE_ROOT : menu.node.id).length > 0,
          )}
          label={menu.node.kind === "directory" || menu.node.kind === "folder" ? "Folder" : menu.node.kind === "collection" ? "Playlists" : "Playlist"}
          context={{ inPlaylist: true, hasFile: true, readOnly: readOnly || (menu.node.kind === "directory" && !onImportFolderPlaylist) }}
          onChoose={(action) => {
            if (action.startsWith("exportTo:")) {
              runCommand("exportPlaylist", { scope: side, target: action.slice("exportTo:".length), subject: menu.node.id });
              return;
            }
            switch (action) {
              case "exportM3u8":
                onExportFile?.(menu.node, "m3u8");
                break;
              case "exportTxt":
                onExportFile?.(menu.node, "txt");
                break;
              case "importFolderPlaylist":
                if (!readOnly && menu.node.kind === "directory") onImportFolderPlaylist?.(menu.node);
                break;
              case "createPlaylist":
                createPlaylist(menu.node);
                break;
              case "createFolder":
                createFolder(menu.node);
                break;
              case "createSmartPlaylist":
                createSmartPlaylist(menu.node);
                break;
              case "editSmartPlaylist":
                onEditSmartPlaylist?.(menu.node);
                break;
              case "addArtwork":
                onAddArtwork?.(menu.node);
                break;
              case "addToShortcut":
                onAddToShortcut?.(menu.node);
                break;
              case "sortItems":
                onSortItems?.(menu.node, searched);
                break;
              case "rename":
                beginRename(menu.node);
                break;
              case "delete":
                onDeleteNode?.(menu.node);
                break;
              default:
                break;
            }
          }}
          onClose={() => setMenu(null)}
        />
      ) : null}
    </nav>
  );
});
