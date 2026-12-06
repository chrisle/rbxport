/**
 * The Playlist Palette: up to four playlists shown at once under the browser.
 *
 * rekordbox's palette (official manual: "Playlist Palette") keeps playlists in
 * numbered slots. A playlist dropped on a slot takes it over, replacing the
 * one it held; each slot's track list can be hidden, leaving its header; and
 * the slots come in banks that can be switched. A slot holds only the
 * playlist's id, so assigning or clearing one never touches the library.
 *
 * Adding and organising tracks reuses what the other lists do: each slot is a
 * `TrackTable` over its own view, whose drop target, reorder (by Track No.
 * only) and remove-from-playlist already carry the library-protection and
 * duplicate checks. Nothing here writes on its own.
 */
import type { TreeNode, ViewSpec } from "@/ipc/types";
import type { SortState } from "@/lib/viewSpec";
import type { SubListProps } from "@/views/subbrowser/SubBrowser";

import { memo, useCallback, useMemo, useState } from "react";

import { useTranslation } from "@/i18n";
import { PALETTE_SLOTS, type PaletteState } from "@/lib/palette";
import { nextSort, specForNode, DEFAULT_SORT } from "@/lib/viewSpec";
import { usePreferences } from "@/store/usePreferences";
import { useColumns } from "@/store/useColumns";
import { TrackTable } from "@/views/browser/TrackTable";
import { TREE_NODE_DRAG } from "@/views/tree/TreeView";
import styles from "./PlaylistPalette.module.css";

/** The height the palette takes under the browser. */
export const PALETTE_HEIGHT = 240;

export interface PlaylistPaletteProps {
  nodes: readonly TreeNode[];
  libraryGeneration: number;
  state: PaletteState;
  list: SubListProps;
  /** The grid row it sits in: 3 when the Horizontal Sub-Browser is above it. */
  row: 2 | 3;
  onAssign: (slot: number, id: string) => void;
  onClear: (slot: number) => void;
  onToggleList: (slot: number) => void;
  onBank: (bank: number) => void;
}

/** Playlists a slot can hold: a plain or intelligent playlist, not a folder or a root. */
const assignable = (node: TreeNode | undefined): node is TreeNode =>
  node !== undefined && (node.kind === "playlist" || node.kind === "smartPlaylist");

interface SlotProps {
  index: number;
  node: TreeNode | null;
  assigned: boolean;
  showList: boolean;
  nodes: readonly TreeNode[];
  libraryGeneration: number;
  list: SubListProps;
  onAssign: (slot: number, id: string) => void;
  onClear: (slot: number) => void;
  onToggleList: (slot: number) => void;
}

function SlotList({ node, libraryGeneration, list }: Pick<SlotProps, "libraryGeneration" | "list"> & { node: TreeNode }) {
  const [query, setQuery] = useState("");
  const [sort, setSort] = useState<SortState | null>(null);
  const cols = useColumns("subBrowser", "partial");
  const { keyDisplay, keySort } = usePreferences().view;
  const spec: ViewSpec = useMemo(() => specForNode(node, query, sort, keyDisplay, keySort), [node, query, sort, keyDisplay, keySort]);
  const onSortChange = useCallback((column: Parameters<typeof nextSort>[1], summary = false) => {
    setSort((current) => nextSort(current ?? DEFAULT_SORT, column, summary));
  }, []);
  const playlist = spec.source.kind === "playlist" ? spec.source.id : null;
  const removeFromPlaylist = useCallback(
    (ids: readonly string[], immediate?: boolean) =>
      playlist === null ? Promise.resolve(false) : list.onRemoveTracksFromPlaylist(playlist, ids, immediate),
    [list, playlist],
  );
  const reorder = useCallback((order: readonly string[]) => { if (playlist !== null) list.onReorderPlaylist(playlist, order); }, [list, playlist]);
  return (
    <TrackTable
      spec={spec}
      onSortChange={onSortChange}
      summarySort={sort?.summary === true}
      title={node.name}
      query={query}
      searchField="all"
      onSearchFieldChange={() => {}}
      onQueryChange={setQuery}
      columns={cols.columns}
      onColumnMove={cols.move}
      onColumnResize={cols.resize}
      onColumnToggle={cols.toggle}
      onColumnAutoSize={cols.autoSize}
      onColumnAutoSizeAll={cols.autoSizeEvery}
      libraryGeneration={libraryGeneration}
      {...list}
      onDropTracks={node.kind === "playlist" ? list.onDropTracks : undefined}
      onRemoveFromPlaylist={removeFromPlaylist}
      onReorder={!list.readOnly && playlist !== null && (sort ?? DEFAULT_SORT).column === "trackNo" && query === "" ? reorder : undefined}
      onRenumber={node.kind === "playlist" ? reorder : undefined}
      subBrowser
    />
  );
}

function Slot({ index, node, assigned, showList, nodes, libraryGeneration, list, onAssign, onClear, onToggleList }: SlotProps) {
  const t = useTranslation();
  const [over, setOver] = useState(false);
  const candidates = useMemo(() => nodes.filter((n) => assignable(n)), [nodes]);
  // A playlist picked up in either tree. Track drags carry no such type, so
  // they fall through to the list's own drop target.
  const takes = (e: React.DragEvent) => e.dataTransfer.types.includes(TREE_NODE_DRAG);
  const drop = (e: React.DragEvent) => {
    setOver(false);
    if (!takes(e)) return;
    e.preventDefault();
    e.stopPropagation();
    const found = nodes.find((n) => n.id === e.dataTransfer.getData(TREE_NODE_DRAG));
    if (assignable(found)) onAssign(index, found.id);
  };
  const label = `${t("Playlist Palette slot")} ${index + 1}`;
  return (
    <section
      className={styles.slot}
      aria-label={label}
      data-slot={index}
      data-over={over || undefined}
      onDragOver={(e) => { if (takes(e)) { e.preventDefault(); e.dataTransfer.dropEffect = "copy"; setOver(true); } }}
      onDragLeave={(e) => { if (!e.currentTarget.contains(e.relatedTarget as Node | null)) setOver(false); }}
      onDrop={drop}
    >
      <div className={styles.head}>
        <span className={node ? styles.name : `${styles.name} ${styles.empty}`}>
          {node ? node.name : assigned ? t("Playlist unavailable") : t("Drop a playlist here")}
        </span>
        <select
          className={styles.pick}
          aria-label={`${label}: ${t("Choose playlist")}`}
          value={node?.id ?? ""}
          onChange={(e) => { if (e.target.value !== "") onAssign(index, e.target.value); }}
        >
          <option value="" disabled>{t("Choose playlist")}</option>
          {candidates.map((n) => <option key={n.id} value={n.id}>{n.name}</option>)}
        </select>
        <button type="button" className={styles.action} aria-label={`${label}: ${showList ? t("Hide track list") : t("Show track list")}`}
          aria-pressed={showList} disabled={!node} onClick={() => onToggleList(index)}>
          {showList ? "▾" : "▸"}
        </button>
        <button type="button" className={styles.action} aria-label={`${label}: ${t("Remove from Palette")}`}
          disabled={!assigned} onClick={() => onClear(index)}>×</button>
      </div>
      <div className={styles.list}>
        {node && showList ? <SlotList key={node.id} node={node} libraryGeneration={libraryGeneration} list={list} /> : null}
      </div>
    </section>
  );
}

export const PlaylistPalette = memo(function PlaylistPalette({
  nodes, libraryGeneration, state, list, row, onAssign, onClear, onToggleList, onBank,
}: PlaylistPaletteProps) {
  const t = useTranslation();
  const slots = state.banks[state.bank] ?? [];
  const byId = useMemo(() => new Map(nodes.map((n) => [n.id, n] as const)), [nodes]);
  return (
    <section className={styles.palette} aria-label="Playlist Palette" data-row={row} style={{ height: `${PALETTE_HEIGHT}px` }}>
      <div className={styles.banks} role="toolbar" aria-label={t("Palette banks")}>
        {state.banks.map((_, bank) => (
          <button key={bank} type="button" className={styles.bank} aria-pressed={bank === state.bank}
            aria-label={`${t("Palette bank")} ${bank + 1}`} onClick={() => onBank(bank)}>
            {bank + 1}
          </button>
        ))}
      </div>
      <div className={styles.slots}>
        {Array.from({ length: PALETTE_SLOTS }, (_, i) => {
          const slot = slots[i];
          const found = slot?.id ? byId.get(slot.id) : undefined;
          return (
            <Slot key={`${state.bank}:${i}`} index={i} node={assignable(found) ? found : null} assigned={slot?.id != null}
              showList={slot?.list ?? true} nodes={nodes} libraryGeneration={libraryGeneration} list={list}
              onAssign={onAssign} onClear={onClear} onToggleList={onToggleList} />
          );
        })}
      </div>
    </section>
  );
});
