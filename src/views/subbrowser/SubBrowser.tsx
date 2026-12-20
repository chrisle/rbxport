/**
 * The sub-browser: a second, complete browser beside the main one.
 *
 * Not a variant of the main browser — a genuinely independent one, which is
 * how rekordbox stores it. `browseSetting.xml` keeps a whole second
 * `SubTreeLayout` with its own expand state and its own
 * `SubTreeLayoutSelectedPlaylistID`, distinct from the main
 * `TreeLayoutSelectedPlaylistID`. That is what it is for: comparing two
 * playlists, or dragging between them, without losing your place in either.
 *
 * The arrangement is the 2026-09-09 capture's (`docs/screenshots`,
 * `9.09.26 PM`) [OBS]: the main browser narrowed, and beside it a second
 * source rail, a second tree, and a second track list with its own header,
 * search and count, all at the browser's full height. A splitter stands
 * between the main list and the sub-browser's rail, and another between the
 * sub-browser's tree and its list, both clamped the way the main tree's is.
 * The widths are the capture's: 878pt for the whole panel and 298pt for its
 * rail and tree, in a 1798pt window.
 *
 * The capture also shows a Tree View / Column View toggle over both trees,
 * which this app leaves out on purpose — TODO.md records the column view's
 * removal as a choice — so neither tree draws one.
 *
 * The list is a second view in Rust (`specForNode` gives it its own
 * `ViewSpec`, so `useTrackView` opens its own `view_id`), never a copy of
 * the main list's rows; the two share nothing but the library.
 */
import type { TrackSearchField } from "@/lib/search";
import type { ArtworkMode, SubLayout } from "@/lib/session";

import { useEffect, memo, useCallback, useLayoutEffect, useMemo, useRef, useState } from "react";

import type { SortColumn, TreeNode, ViewSpec } from "@/ipc/types";
import { usePreferences } from "@/store/usePreferences";
import { TrackTable, type TrackTableProps } from "@/views/browser/TrackTable";
import { TreeView, type TreeViewProps } from "@/views/tree/TreeView";
import { useColumns } from "@/store/useColumns";
import { clampWidth, subBounds, subHeightBounds, subTreeBounds } from "@/lib/splitter";
import { nextSort, specForNode, type SortState, DEFAULT_SORT } from "@/lib/viewSpec";
import { deviceNodeId, parseDeviceNodeId } from "@/lib/deviceLibrary";
import styles from "./SubBrowser.module.css";

/** What the sub-browser's tree does that the shell has to do for it. */
export type SubTreeProps = Pick<
  TreeViewProps,
  "dragging" | "onDropTracks" | "canDropToDevicePlaylists" | "onDropDeviceTracks" | "draggingToDevice" | "onDropTracksOnDevice" | "onExport" | "exportDevices" | "onExportFile" | "onCreatePlaylist" | "onCreateFolder"
  | "onImportFolderPlaylist" | "onDeleteNode" | "onRenameNode" | "onMoveNode" | "onDropFiles" | "onExpand" | "showCounts"
  | "onOpenSync" | "onCreateSmartPlaylist" | "onEditSmartPlaylist" | "onAddArtwork"
  | "onAddToShortcut" | "onSortItems" | "onEjectDevice" | "ejectingDeviceId" | "deviceBusy"
  | "onDeviceCreate" | "onDeviceRename" | "onDeviceDelete" | "onDeviceImport" | "deviceLibraryErrors"
  | "readOnly" | "palette"
>;

/** Likewise for its list: dragging out, loading decks, the writes. */
export type SubListProps = Pick<
  TrackTableProps,
  "onDragTracks" | "onDragError" | "players" | "onLoadTrack" | "onShowInformation" | "onShowInFinder"
  | "onRate" | "onComment" | "onEditColor" | "onRenameColors" | "pendingEdits" | "readOnly" | "dragging" | "onDropTracks"
  | "onResetPlayCount" | "onConvertMemoryCues" | "onRemoveFromCollection" | "onImportToCollection"
  | "onAutoRelocate" | "onRelocate"
  | "onAnalysisLock" | "onAddToPlaylist" | "onAddToTagList" | "onRemoveFromTagList" | "onReloadTag"
  | "onExportTrack" | "playlists" | "devices" | "onEditField" | "onEditBlocked" | "onFocusedRow"
  | "onSelectedRow" | "onSelectedTracks" | "loadedTracks"
> & {
  /** Resolves true once removed; false when declined or refused. */
  onRemoveTracksFromPlaylist: (playlistId: string, ids: readonly string[], immediate?: boolean) => Promise<boolean>;
  onRemoveTracksFromHistory: (historyId: string, ids: readonly string[], immediate?: boolean) => Promise<boolean>;
  onReorderPlaylist: (playlistId: string, order: readonly string[]) => void;
  onDropFilesIntoPlaylist: (playlistId: string, files: File[]) => void;
  onAnalyseTracks: (tracks: readonly { id: string; title: string }[]) => void;
};

export interface SubBrowserProps {
  initialSummarySort?: SortState | null;
  onSummarySortChange?: (sort: SortState | null) => void;
  nodes: readonly TreeNode[];
  /** Bumped when the library changes, so cached pages are dropped. */
  libraryGeneration: number;
  /**
   * Its width and its tree's, as last dragged, before clamping. The shell
   * keeps both across runs; the panel clamps them to the window it is in.
   */
  width: number;
  treeWidth: number;
  onWidthChange: (width: number) => void;
  onTreeWidthChange: (width: number) => void;
  tree: SubTreeProps;
  list: SubListProps;
  deviceRevision?: number;
  deviceMenuFor?: (node: TreeNode | null) => TrackTableProps["deviceMenu"];
  onReorderDevice?: (node: TreeNode, order: readonly string[]) => void;
  /**
   * `side` (the default) puts it beside the main list; `below` is the
   * Horizontal Sub-Browser: it spans the main browser's width under it, and
   * `height` and `onHeightChange` replace the width pair for the outer
   * splitter. Selection, lists and drag-and-drop are the same either way.
   */
  layout?: SubLayout;
  height?: number;
  /** Height the Playlist Palette takes above both browsers. */
  reserved?: number;
  onHeightChange?: (height: number) => void;
  /**
   * Its own artwork display pattern and the two buttons for it, which
   * rekordbox's sub-browser header has after the list's name
   * (`SubTrackListHeader::resized` places them before the search box)
   * [OBS static, rekordbox 7.2.19].
   */
  artworkMode?: ArtworkMode;
  onArtworkMode?: (mode: ArtworkMode) => void;
}

/**
 * The width the panel shares with the main list: its parent's, less every
 * other pane in the row — the main tree and its gutter, the information
 * panel when it is open, and the icon column always. The main list is the
 * one immediately before it.
 *
 * Read from the panel's own element rather than a ref handed down from the
 * shell: a child's layout effect runs before the shell's ref is attached, so
 * on a run that opens with the panel already showing that ref is still empty
 * at the moment it is read. Observe sibling sizes and additions/removals so
 * a memoized panel still responds when the shell opens or resizes a pane.
 */
function useSharedWidth(ref: React.RefObject<HTMLElement | null>): number {
  const [width, setWidth] = useState(0);
  const measure = useCallback(() => {
    const el = ref.current;
    const parent = el?.parentElement;
    if (!el || !parent) return;
    const shared = el.previousElementSibling;
    let taken = 0;
    for (const sibling of parent.children) {
      // The palette lies above the row rather than in it.
      if (sibling === el || sibling === shared || (sibling as HTMLElement).dataset.palettePart !== undefined) continue;
      taken += sibling.getBoundingClientRect().width;
    }
    setWidth(Math.round(parent.clientWidth - taken));
  }, [ref]);
  // Before the first paint, so the panel opens at its clamped width rather
  // than at the floor and then jumping.
  useLayoutEffect(measure, [measure]);
  useLayoutEffect(() => {
    const parent = ref.current?.parentElement;
    if (!parent || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure);
    const observe = () => {
      observer.disconnect();
      observer.observe(parent);
      const el = ref.current;
      for (const sibling of parent.children) {
        if (sibling !== el && sibling !== el?.previousElementSibling) observer.observe(sibling);
      }
      measure();
    };
    // Opening Info or resizing the tree changes the available space even
    // when this memoized component's props and parent's width stay equal.
    const children = new MutationObserver(observe);
    children.observe(parent, { childList: true });
    observe();
    return () => {
      observer.disconnect();
      children.disconnect();
    };
  }, [ref, measure]);
  return width;
}

/**
 * A pointer drag on a splitter, reported as the width it asks for.
 *
 * `sign` is which way the pane grows: +1 when the handle is on the pane's
 * right edge, -1 when it is on the left, as the sub-browser's outer one is.
 */
function useSplitterDrag(width: number, sign: 1 | -1, onChange: (width: number) => void, axis: "x" | "y" = "x") {
  const from = useRef<{ x: number; width: number } | null>(null);
  const onPointerDown = useCallback(
    (event: React.PointerEvent<HTMLDivElement>) => {
      from.current = { x: axis === "x" ? event.clientX : event.clientY, width };
      // Capture, so the drag survives the pointer leaving the handle.
      event.currentTarget.setPointerCapture(event.pointerId);
      event.preventDefault();
    },
    [width, axis],
  );
  const onPointerMove = useCallback(
    (event: React.PointerEvent<HTMLDivElement>) => {
      const start = from.current;
      if (!start) return;
      onChange(start.width + sign * ((axis === "x" ? event.clientX : event.clientY) - start.x));
    },
    [onChange, sign, axis],
  );
  const onPointerUp = useCallback((event: React.PointerEvent<HTMLDivElement>) => {
    from.current = null;
    event.currentTarget.releasePointerCapture(event.pointerId);
  }, []);
  return { onPointerDown, onPointerMove, onPointerUp };
}

/**
 * The size of the browser row the panel sits in, and its own width, for the
 * below-main layout, where the panel spans the row and the splitter is
 * vertical. Zero until measured, as `useSharedWidth` is.
 */
function useRowSize(ref: React.RefObject<HTMLElement | null>, enabled: boolean): { height: number; width: number } {
  const [size, setSize] = useState({ height: 0, width: 0 });
  useLayoutEffect(() => {
    const el = ref.current;
    const parent = el?.parentElement;
    if (!enabled || !el || !parent) return;
    const measure = () => setSize((now) => {
      const next = { height: Math.round(parent.clientHeight), width: Math.round(el.clientWidth) };
      return now.height === next.height && now.width === next.width ? now : next;
    });
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure);
    observer.observe(parent);
    observer.observe(el);
    return () => observer.disconnect();
  }, [ref, enabled]);
  return size;
}

export const SubBrowser = memo(function SubBrowser({
  nodes, libraryGeneration, width, treeWidth, onWidthChange, onTreeWidthChange, tree, list,
  artworkMode = "partial", onArtworkMode, initialSummarySort = null, onSummarySortChange,
  layout = "side", height = 0, reserved = 0, onHeightChange,
  deviceRevision = 0, deviceMenuFor, onReorderDevice,
}: SubBrowserProps) {
  const below = layout === "below";
  const self = useRef<HTMLElement>(null);
  // Its own selection, deliberately not shared with the main browser. Held as
  // an id and looked up, so a playlist deleted from either tree drops out of
  // the selection rather than lingering as a node the tree no longer has.
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const selected = useMemo(
    () => nodes.find((node) => node.id === selectedId) ?? null,
    [nodes, selectedId],
  );
  const onSelect = useCallback((node: TreeNode) => setSelectedId(node.id), []);
  useEffect(() => {
    if (selected || !selectedId) return;
    const ref = parseDeviceNodeId(selectedId);
    if (!ref?.logical) return;
    const parent = deviceNodeId({ ...ref, role: "playlists", id: "0" });
    setSelectedId(nodes.some((node) => node.id === parent) ? parent : null);
  }, [nodes, selected, selectedId]);
  const [query, setQuery] = useState("");
  const [searchField, setSearchField] = useState<TrackSearchField>("all");
  const [sort, setSort] = useState<SortState | null>(initialSummarySort);
  const [selectedTracks, setSelectedTracks] = useState<{ id: string; title: string }[]>([]);
  // Kept here for its own Analyze Track, and told to the shell, whose
  // information panel follows whichever list was selected in last.
  const reportSelection = list.onSelectedTracks;
  const onSelectedTracks = useCallback((tracks: { id: string; title: string }[], source?: ViewSpec["source"]) => {
    setSelectedTracks(tracks);
    reportSelection?.(tracks, source);
  }, [reportSelection]);
  // Its own columns too: a sub-browser is usually kept narrow, and forcing it
  // to share the main table's widths would make it useless.
  // And one per artwork mode, as rekordbox keeps `-sub-FullArtwork` apart.
  const cols = useColumns("subBrowser", artworkMode);

  const { keyDisplay, keySort } = usePreferences().view;
  const spec: ViewSpec = useMemo(
    () => ({ ...specForNode(selected, query, sort, keyDisplay, keySort, null, deviceRevision), searchField }),
    [selected, query, sort, keyDisplay, keySort, searchField, deviceRevision],
  );

  const onSortChange = useCallback((column: SortColumn, summary = false) => {
    setSort((current) => nextSort(current ?? DEFAULT_SORT, column, summary));
  }, []);
  useEffect(() => { onSummarySortChange?.(sort?.summary ? sort : null); }, [sort, onSummarySortChange]);
  const removeFromPlaylist = useCallback(
    (ids: readonly string[], immediate?: boolean): Promise<boolean> =>
      spec.source.kind === "playlist" ? list.onRemoveTracksFromPlaylist(spec.source.id, ids, immediate) : Promise.resolve(false),
    [list, spec.source],
  );
  const removeFromHistory = useCallback(
    (ids: readonly string[], immediate?: boolean): Promise<boolean> =>
      spec.source.kind === "history" ? list.onRemoveTracksFromHistory(spec.source.id, ids, immediate) : Promise.resolve(false),
    [list, spec.source],
  );
  const reorderPlaylist = useCallback(
    (order: readonly string[]) => {
      if (spec.source.kind === "playlist") list.onReorderPlaylist(spec.source.id, order);
      else if (selected?.kind === "devicePlaylist") onReorderDevice?.(selected, order);
    },
    [list, spec.source, selected, onReorderDevice],
  );
  const dropFilesIntoPlaylist = useCallback(
    (files: File[]) => {
      if (spec.source.kind === "playlist") list.onDropFilesIntoPlaylist(spec.source.id, files);
      else if (spec.source.kind === "collection") list.onDropFilesIntoPlaylist("all", files);
    },
    [list, spec.source],
  );
  const analyseSelection = useCallback(
    () => list.onAnalyseTracks(selectedTracks),
    [list, selectedTracks],
  );

  // The stored widths are what was asked for; what is drawn is what the
  // window allows. Deriving it here rather than writing it back means a
  // window that shrinks and grows again gives the panel its width back.
  const available = useSharedWidth(self);
  const row = useRowSize(self, below);
  const shown = clampWidth(width, subBounds(available));
  const heightShown = clampWidth(height, subHeightBounds(row.height - reserved));
  const treeShown = clampWidth(treeWidth, subTreeBounds(below ? row.width : shown));

  const noop = useCallback(() => {}, []);
  const outer = useSplitterDrag(below ? heightShown : shown, -1, below ? (onHeightChange ?? noop) : onWidthChange, below ? "y" : "x");
  const inner = useSplitterDrag(treeShown, 1, onTreeWidthChange);

  return (
    <section
      ref={self}
      className={styles.sub}
      aria-label="Sub-Browser"
      data-layout={layout}
      style={{
        ...(below ? { height: `${heightShown}px` } : { width: `${shown}px` }),
        ["--sub-tree-w" as string]: `${treeShown}px`,
      }}
    >
      {/* On the panel's left edge, between the main list and this rail. The
          capture draws no gap there at all, so the handle has no width of its
          own and is caught through the few points either side of the edge. */}
      <div
        className={styles.edge}
        {...outer}
        role="separator"
        aria-orientation={below ? "horizontal" : "vertical"}
        aria-label="Resize the sub-browser"
        aria-valuenow={below ? heightShown : shown}
      />
      <TreeView
        nodes={nodes}
        selectedId={selectedId}
        side="sub"
        onSelect={onSelect}
        {...tree}
      />
      <div
        className={styles.splitter}
        {...inner}
        role="separator"
        aria-orientation="vertical"
        aria-label="Resize the sub-browser's tree"
        aria-valuenow={treeShown}
      />
      <TrackTable
        onOpenPlaylist={(id, kind) => {
          const node = id === null ? nodes.find(item => item.kind === "allTracks") ?? nodes.find(item => item.kind === "collection")
            : kind === "history" ? nodes.find(item => item.id === id && item.kind === "history")
            : nodes.find(item => item.id === id && (item.kind === "playlist" || item.kind === "smartPlaylist"));
          if (!node) return false;
          setSelectedId(node.id);
          return true;
        }}
        spec={spec}
        onSortChange={onSortChange}
        summarySort={sort?.summary === true}
        title={selected?.name ?? "Collection"}
        query={query}
        searchField={searchField}
        onSearchFieldChange={setSearchField}
        onQueryChange={setQuery}
        columns={cols.columns}
        onColumnMove={cols.move}
        onColumnResize={cols.resize}
        onColumnToggle={cols.toggle}
        onColumnAutoSize={cols.autoSize}
        onColumnAutoSizeAll={cols.autoSizeEvery}
        libraryGeneration={libraryGeneration}
        {...list}
        deviceMenu={deviceMenuFor?.(selected)}
        onDropTracks={selected?.kind === "playlist" ? list.onDropTracks : undefined}
        onDropFiles={
          tree.onDropFiles && !list.readOnly &&
          (selected === null || spec.source.kind === "playlist" || selected.kind === "allTracks" || selected.kind === "collection")
            ? dropFilesIntoPlaylist : undefined
        }
        onRemoveFromPlaylist={removeFromPlaylist}
        onRemoveFromHistory={removeFromHistory}
        onReorder={
          !list.readOnly && (spec.source.kind === "playlist" ||
            (selected?.kind === "devicePlaylist" && selected.deviceAccess === "editable" && !tree.deviceBusy && !(sort ?? DEFAULT_SORT).descending)) &&
          (sort ?? DEFAULT_SORT).column === "trackNo" && query === ""
            ? reorderPlaylist
            : undefined
        }
        onRenumber={selected?.kind === "playlist" ? reorderPlaylist : undefined}
        subBrowser
        artworkMode={artworkMode}
        {...(onArtworkMode ? { onArtworkMode } : {})}
        onSelectedTracks={onSelectedTracks}
        onAnalyse={analyseSelection}
      />
    </section>
  );
});
