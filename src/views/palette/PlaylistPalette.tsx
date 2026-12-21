/**
 * The Playlist Palette: a row of four playlists between the player and the
 * browser, with its controls over the tree.
 *
 * Clicking a palette opens its playlist in the main browser; a playlist
 * dragged from a tree onto one is assigned to it, replacing what it held
 * [OBS rekordbox 7 manual, "Using Playlist Palette", p. 55]. A blank palette
 * is "blank list" (p. 56). The bank buttons change all four at once, TAG puts
 * the Tag List in their place, and the button after them shows or hides the
 * track lists under the names.
 *
 * Assigning or clearing a palette never touches the library. The track lists
 * are `TrackTable`s over views of their own, whose drop target, reorder and
 * remove-from-playlist already carry the library-protection and duplicate
 * checks. Nothing here writes on its own.
 */
import type { TreeNode, ViewSpec } from "@/ipc/types";
import type { MenuContext, MenuRow } from "@/lib/contextMenus";
import type { PaletteBank, PaletteSlot, PaletteSort, PaletteState } from "@/lib/palette";
import type { SubListProps } from "@/views/subbrowser/SubBrowser";

import { memo, useCallback, useMemo, useState } from "react";

import { ContextMenu } from "@/components/ContextMenu";
import { ListIcon, PaletteListIcon, PaletteMenuIcon, SortArrowIcon, SubBrowseBelowIcon } from "@/components/icons";
import { useTranslation } from "@/i18n";
import { specOf, type ColumnSpec } from "@/lib/columns";
import { PALETTE_BANKS, PALETTE_SLOTS, slotsOf } from "@/lib/palette";
import { useSplitterDrag } from "@/lib/useSplitterDrag";
import { specForNode } from "@/lib/viewSpec";
import { usePreferences, useTooltip } from "@/store/usePreferences";
import { TrackTable } from "@/views/browser/TrackTable";
import { TREE_NODE_DRAG } from "@/views/tree/TreeView";
import styles from "./PlaylistPalette.module.css";

/** Playlists a palette can hold: a plain or intelligent playlist, not a folder or a root. */
const assignable = (node: TreeNode | undefined): node is TreeNode =>
  node !== undefined && (node.kind === "playlist" || node.kind === "smartPlaylist");

/** The palette's lists draw the artwork and the title only [OBS manual, p. 56]. */
const COLUMNS: readonly ColumnSpec[] = (["artwork", "title"] as const).flatMap((key) => specOf(key) ?? []);

const nothing = () => {};

type PaletteAction = "trackOrder" | "trackTitle" | "remove";

/**
 * The menu behind a palette's button, entry for entry what
 * `BrowseListViewer::_showPlaylistPaletteMenu` @0x1007f4298 builds: Sort, with
 * Track Order and Track Title, and Remove from Palette, both greyed over a
 * blank list [OBS static, rekordbox 7.2.11.0342].
 */
export function paletteMenu(assigned: boolean): readonly MenuRow<PaletteAction>[] {
  return [
    assigned
      ? { label: "Sort", action: null, submenu: true, items: [
        { label: "Track Order", action: "trackOrder" },
        { label: "Track Title", action: "trackTitle" },
      ] }
      : { label: "Sort", action: null, submenu: true },
    { label: "Remove from Palette", action: assigned ? "remove" : null },
  ];
}

const MENU_CONTEXT: MenuContext = { inPlaylist: false, hasFile: false, readOnly: false };

export interface PaletteBarProps {
  state: PaletteState;
  /** The sub-browser is showing under the main browser rather than beside it. */
  subBelow: boolean;
  onToggleSubBelow: () => void;
  onBank: (bank: PaletteBank) => void;
  onToggleLists: () => void;
}

/** The palette's controls, over the tree. */
export const PaletteBar = memo(function PaletteBar({ state, subBelow, onToggleSubBelow, onBank, onToggleLists }: PaletteBarProps) {
  const t = useTranslation();
  const tip = useTooltip();
  return (
    <div className={styles.bar} role="toolbar" aria-label={t("Playlist Palette controls")} data-palette-part="bar">
      <button type="button" className={styles.split} aria-pressed={subBelow}
        aria-label={t("Split the sub-browser horizontally")} title={tip("Split the sub-browser horizontally")}
        onClick={onToggleSubBelow}>
        <SubBrowseBelowIcon className={styles.splitGlyph} />
      </button>
      <button type="button" className={styles.bank} aria-pressed={state.bank === "tag"} aria-label={t("Tag List")}
        title={tip("Tag List")} data-tag="" onClick={() => onBank("tag")}>TAG</button>
      {Array.from({ length: PALETTE_BANKS }, (_, bank) => (
        <button key={bank} type="button" className={styles.bank} aria-pressed={state.bank === bank}
          aria-label={`${t("Palette bank")} ${bank + 1}`} title={tip("Change the palette bank")}
          onClick={() => onBank(bank)} />
      ))}
      <button type="button" className={styles.lists} aria-pressed={state.lists}
        aria-label={t("Show the palette's tracks")} title={tip("Show the palette's tracks")} onClick={onToggleLists}>
        <PaletteListIcon className={styles.listsGlyph} />
      </button>
    </div>
  );
});

interface PaletteTracksProps {
  node: TreeNode;
  slot: Pick<PaletteSlot, "sort" | "descending">;
  libraryGeneration: number;
  list: SubListProps;
  /** The tracks in hand go to the Tag List; absent where they cannot. */
  onDropOnTagList?: (() => void) | undefined;
}

function PaletteTracks({ node, slot, libraryGeneration, list, onDropOnTagList }: PaletteTracksProps) {
  const { keyDisplay, keySort } = usePreferences().view;
  const { sort, descending } = slot;
  const spec: ViewSpec = useMemo(
    () => specForNode(node, "", { column: sort, descending }, keyDisplay, keySort),
    [node, sort, descending, keyDisplay, keySort],
  );
  const playlist = spec.source.kind === "playlist" ? spec.source.id : null;
  const removeFromPlaylist = useCallback(
    (ids: readonly string[], immediate?: boolean) =>
      playlist === null ? Promise.resolve(false) : list.onRemoveTracksFromPlaylist(playlist, ids, immediate),
    [list, playlist],
  );
  const reorder = useCallback((order: readonly string[]) => { if (playlist !== null) list.onReorderPlaylist(playlist, order); }, [list, playlist]);
  const plain = node.kind === "playlist";
  return (
    <TrackTable
      spec={spec}
      onSortChange={nothing}
      title={node.name}
      query=""
      onQueryChange={nothing}
      columns={COLUMNS}
      onColumnMove={nothing}
      onColumnResize={nothing}
      onColumnToggle={nothing}
      onColumnAutoSize={nothing}
      onColumnAutoSizeAll={nothing}
      libraryGeneration={libraryGeneration}
      {...list}
      onDropTracks={plain ? list.onDropTracks : onDropOnTagList}
      onRemoveFromPlaylist={removeFromPlaylist}
      // "The track order can be changed only if tracks are sorted by track
      // number" [OBS manual, p. 57].
      onReorder={plain && !list.readOnly && sort === "trackNo" ? reorder : undefined}
      onRenumber={plain ? reorder : undefined}
      subBrowser
      headless
    />
  );
}

interface SlotProps {
  index: number;
  slot: PaletteSlot;
  node: TreeNode | null;
  lists: boolean;
  nodes: readonly TreeNode[];
  libraryGeneration: number;
  list: SubListProps;
  onOpen: (node: TreeNode) => void;
  onAssign: (slot: number, id: string) => void;
  onClear: (slot: number) => void;
  onSort: (slot: number, sort: PaletteSort) => void;
  onReverse: (slot: number) => void;
}

function Slot({ index, slot, node, lists, nodes, libraryGeneration, list, onOpen, onAssign, onClear, onSort, onReverse }: SlotProps) {
  const t = useTranslation();
  const [over, setOver] = useState(false);
  const [menu, setMenu] = useState<{ x: number; y: number } | null>(null);
  const closeMenu = useCallback(() => setMenu(null), []);
  // A playlist picked up in either tree. Track drags carry no such type, so
  // they fall through to the list's own drop target.
  const takes = (e: React.DragEvent) => e.dataTransfer.types.includes(TREE_NODE_DRAG);
  const dragOver = (e: React.DragEvent) => {
    if (!takes(e)) return;
    e.preventDefault();
    e.dataTransfer.dropEffect = "copy";
    setOver(true);
  };
  const drop = (e: React.DragEvent) => {
    setOver(false);
    if (!takes(e)) return;
    e.preventDefault();
    e.stopPropagation();
    const found = nodes.find((n) => n.id === e.dataTransfer.getData(TREE_NODE_DRAG));
    if (assignable(found)) onAssign(index, found.id);
  };
  const assigned = slot.id !== null;
  const label = `${t("Palette")} ${index + 1}`;
  return (
    <section
      className={styles.slot}
      aria-label={label}
      data-slot={index}
      data-over={over || undefined}
      onDragEnter={dragOver}
      onDragOver={dragOver}
      onDragLeave={(e) => { if (!e.currentTarget.contains(e.relatedTarget as Node | null)) setOver(false); }}
      onDrop={drop}
    >
      <div className={styles.head} onContextMenu={(e) => { e.preventDefault(); setMenu({ x: e.clientX, y: e.clientY }); }}>
        <button type="button" className={styles.name} disabled={node === null}
          onClick={() => { if (node) onOpen(node); }}>
          <ListIcon className={styles.glyph} />
          <span className={styles.label} data-i18n-ignore={node ? "" : undefined}>
            {node ? node.name : assigned ? t("Playlist unavailable") : t("blank list")}
          </span>
        </button>
        {node && slot.sort === "title" ? (
          <button type="button" className={styles.sort} data-descending={slot.descending || undefined}
            aria-label={`${label}: ${slot.descending ? t("Sorted descending") : t("Sorted ascending")}`}
            onClick={() => onReverse(index)}>
            <SortArrowIcon className={styles.sortGlyph} />
          </button>
        ) : null}
        <button type="button" className={styles.menu} aria-label={`${label}: ${t("Menu")}`}
          aria-haspopup="menu" aria-expanded={menu !== null}
          onClick={(e) => {
            const box = e.currentTarget.getBoundingClientRect();
            setMenu({ x: box.left + box.width / 2, y: box.top + box.height / 2 });
          }}>
          <PaletteMenuIcon className={styles.menuGlyph} />
        </button>
      </div>
      {lists ? (
        <div className={styles.list}>
          {node ? <PaletteTracks key={node.id} node={node} slot={slot} libraryGeneration={libraryGeneration} list={list} /> : null}
        </div>
      ) : null}
      {menu ? (
        <ContextMenu x={menu.x} y={menu.y} rows={paletteMenu(assigned)} context={MENU_CONTEXT} label={label} onClose={closeMenu}
          onChoose={(action) => {
            if (action === "remove") onClear(index);
            else onSort(index, action === "trackTitle" ? "title" : "trackNo");
          }} />
      ) : null}
    </section>
  );
}

export interface PlaylistPaletteProps {
  nodes: readonly TreeNode[];
  libraryGeneration: number;
  state: PaletteState;
  list: SubListProps;
  /** Show a palette's playlist, or the Tag List, in the main browser. */
  onOpen: (node: TreeNode) => void;
  onAssign: (slot: number, id: string) => void;
  onClear: (slot: number) => void;
  onSort: (slot: number, sort: PaletteSort) => void;
  onReverse: (slot: number) => void;
  onDropOnTagList?: (() => void) | undefined;
  /** How tall the track lists are drawn: what was dragged, as the window allows. */
  listHeight: number;
  /** The line under the palette dragged, to leave this much for the lists. */
  onResizeLists: (height: number) => void;
}

const TAG_LIST_ORDER = { sort: "trackNo", descending: false } as const;

export const PlaylistPalette = memo(function PlaylistPalette({
  nodes, libraryGeneration, state, list, onOpen, onAssign, onClear, onSort, onReverse, onDropOnTagList,
  listHeight, onResizeLists,
}: PlaylistPaletteProps) {
  const t = useTranslation();
  const slots = slotsOf(state);
  const shown = state.lists ? listHeight : 0;
  const splitter = useSplitterDrag(shown, 1, onResizeLists, "y");
  const byId = useMemo(() => new Map(nodes.map((n) => [n.id, n] as const)), [nodes]);
  const tagList = useMemo(() => nodes.find((n) => n.kind === "tagList") ?? null, [nodes]);
  return (
    <section className={styles.palette} aria-label="Playlist Palette" data-palette-part="row"
      data-lists={state.lists || undefined} data-tag={state.bank === "tag" || undefined}
      style={{ ["--palette-list-h" as string]: `${listHeight}px` }}>
      {state.bank === "tag" ? (
        <section className={styles.slot} aria-label={t("Tag List")}>
          <div className={styles.head}>
            <button type="button" className={styles.name} disabled={tagList === null}
              onClick={() => { if (tagList) onOpen(tagList); }}>
              <ListIcon className={styles.glyph} />
              <span className={styles.label}>{t("Tag List")}</span>
            </button>
          </div>
          {state.lists ? (
            <div className={styles.list}>
              {tagList ? <PaletteTracks node={tagList} slot={TAG_LIST_ORDER} libraryGeneration={libraryGeneration} list={list}
                onDropOnTagList={onDropOnTagList} /> : null}
            </div>
          ) : null}
        </section>
      ) : Array.from({ length: PALETTE_SLOTS }, (_, i) => {
        const slot = slots[i];
        if (!slot) return null;
        const found = slot.id === null ? undefined : byId.get(slot.id);
        return (
          <Slot key={`${state.bank}:${i}`} index={i} slot={slot} node={assignable(found) ? found : null} lists={state.lists}
            nodes={nodes} libraryGeneration={libraryGeneration} list={list}
            onOpen={onOpen} onAssign={onAssign} onClear={onClear} onSort={onSort} onReverse={onReverse} />
        );
      })}
      <div className={styles.splitter} {...splitter} role="separator" aria-orientation="horizontal"
        aria-label={t("Resize the palette")} aria-valuenow={shown} />
    </section>
  );
});
