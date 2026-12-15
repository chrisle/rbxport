/**
 * The Missing File Manager: File › Display All Missing Files.
 *
 * Laid out as rekordbox 7.2.14 lays out its own window [OBS Winrig
 * chris-win11 2026-10-08, issue #201]: a list of every track whose file is
 * gone, under Track Title, artist, album and location; the count as "N
 * Track" over the buttons; Auto Relocate, Relocate and Delete on the left
 * and OK on the right. Every row is selected when it opens [OBS], so the
 * buttons act on the whole list until a row is clicked.
 *
 * The list can run to tens of thousands of tracks, so it is drawn a
 * screenful at a time and fetched a page at a time from the backend's last
 * scan. Opening the manager, and every change made from it, scans again.
 *
 * The window resizes from any edge or corner, between 400 x 300 and
 * 1024 x 768 (`MissingFileDialog` @0x10190deac: `setResizable(true,
 * false)`, `setResizeLimits(400, 300, 1024, 768)`; on chris-win11 the limits
 * hold the whole window, title bar included [OBS issue #541]). Each column
 * resizes from its heading's right edge, 20 to 1000 px, and a click on a
 * heading sorts by it, again to turn it round (`MissingFileTable` ctor
 * @0x1012a5404: every column added with flags 0x1f). The columns keep their
 * widths when the window changes: the list scrolls sideways instead.
 *
 * The title bar drags the window (issue #869); its decompiled source has no
 * drag or screen-clamping logic to follow (`rekordbox-auto-relocate.md`
 * documents this dialog's sizing and modality but not movement), so whether
 * and how rekordbox's own window can be dragged is UNKNOWN. RBXport clamps
 * the drag so the title bar stays reachable rather than letting the window
 * go fully off-screen.
 */
import { useCallback, useEffect, useRef, useState } from "react";

import { ContextMenu } from "@/components/ContextMenu";
import { MISSING_TRACK_MENU, MISSING_TRACK_TITLE } from "@/lib/contextMenus";
import { errorMessage } from "@/lib/errorMessage";
import { contextPress } from "@/lib/selection";
import { useEventCallback } from "@/store/useEventCallback";
import { detectPlatform } from "@/lib/shortcuts";
import { EVERY, NONE, selected, selectedCount, selectedIds, selectRow } from "./MissingFileManager.selection";
import { SortDownIcon, SortUpIcon } from "@/components/icons";
import { getBackend } from "@/ipc/client";
import type { MissingColumn, MissingTrack, RelocateSearch } from "@/ipc/types";
import { autoRelocated, missingAmong, relocateSteps, relocateTracks } from "@/lib/relocate";
import { useTranslation } from "@/i18n";
import styles from "./MissingFileManager.module.css";

/** Rows per request: under the backend's 128-row cap. */
const PAGE = 100;
/** A row's height in CSS px, rekordbox's 25pt pitch. */
const ROW_H = 25;
/** Rows drawn beyond the visible ones, above and below. */
const OVERSCAN = 8;

/**
 * The columns, as `MissingFileTable`'s ctor adds them [OBS rekordbox 7.2.19
 * static @0x1012a5404]: `addColumn(name, id, width, 20, 1000, 0x1f)`. The
 * lower-case headings are rekordbox's own, shown that way on Windows.
 */
const COLUMNS: readonly { key: MissingColumn; label: string; width: number }[] = [
  { key: "title", label: "Track Title", width: 120 },
  { key: "artist", label: "artist", width: 120 },
  { key: "album", label: "album", width: 120 },
  { key: "location", label: "location", width: 240 },
];
const COLUMN_MIN = 20;
const COLUMN_MAX = 1000;
/** `setResizeLimits(400, 300, 1024, 768)`. */
const WINDOW_MIN = { width: 400, height: 300 };
const WINDOW_MAX = { width: 1024, height: 768 };
/** How much of the window a drag always leaves on screen, so the title bar stays reachable. */
const TITLE_MIN_VISIBLE = 40;
/** The window's edges and corners, each a resize handle. */
const EDGES = ["n", "s", "e", "w", "ne", "nw", "se", "sw"] as const;
type Edge = (typeof EDGES)[number];
type Box = { left: number; top: number; width: number; height: number };

const clamp = (value: number, min: number, max: number) => Math.min(Math.max(value, min), Math.max(min, max));

/**
 * The window dragged by `edge` from `start` by (dx, dy): the edges not held
 * stay put, and the size keeps within rekordbox's limits and the app's
 * window.
 */
export function resizedBox(start: Box, edge: Edge, dx: number, dy: number, view: { width: number; height: number }): Box {
  const maxWidth = Math.min(WINDOW_MAX.width, view.width);
  const maxHeight = Math.min(WINDOW_MAX.height, view.height);
  let { left, top, width, height } = start;
  if (edge.includes("e")) width = clamp(start.width + dx, WINDOW_MIN.width, Math.min(maxWidth, view.width - start.left));
  if (edge.includes("w")) {
    width = clamp(start.width - dx, WINDOW_MIN.width, Math.min(maxWidth, start.left + start.width));
    left = start.left + start.width - width;
  }
  if (edge.includes("s")) height = clamp(start.height + dy, WINDOW_MIN.height, Math.min(maxHeight, view.height - start.top));
  if (edge.startsWith("n")) {
    height = clamp(start.height - dy, WINDOW_MIN.height, Math.min(maxHeight, start.top + start.height));
    top = start.top + start.height - height;
  }
  return { left, top, width, height };
}

/**
 * The window dragged by its title bar from `start` by (dx, dy). The size is
 * unchanged; the position is clamped so at least `TITLE_MIN_VISIBLE` px of
 * the window, title bar included, stays inside the viewport on every side.
 */
export function draggedBox(start: Box, dx: number, dy: number, view: { width: number; height: number }): Box {
  const left = clamp(start.left + dx, TITLE_MIN_VISIBLE - start.width, view.width - TITLE_MIN_VISIBLE);
  const top = clamp(start.top + dy, 0, view.height - TITLE_MIN_VISIBLE);
  return { left, top, width: start.width, height: start.height };
}

/** Runs the work straight away, for when no job queue is given. */
const now = <T,>(work: () => Promise<T>): Promise<T> => work();

export function MissingFileManager({ readOnly, search, searching = now, onWrote, onFailed, onClose, onReady }: {
  /** rekordbox holds the library, or Library Protection is on: nothing is written. */
  readOnly: boolean;
  /** The stored Auto Relocate Search Folders. */
  search: RelocateSearch;
  /**
   * Runs Auto Relocate's search as the app's "Searching..." job, so the
   * status bar shows it and analysis waits for it, as it does from the
   * track menu.
   */
  searching?: <T>(work: () => Promise<T>) => Promise<T>;
  /** A change was saved: the status line says so and the tree is re-read. */
  onWrote: (said: string) => void;
  onFailed: (said: string) => void;
  onClose: () => void;
  onReady?: () => void;
}) {
  const t = useTranslation();
  const describeError = useEventCallback((error: unknown) => t(errorMessage(error)));
  const dialog = useRef<HTMLDialogElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const [total, setTotal] = useState<number | null>(null);
  const [pages, setPages] = useState<ReadonlyMap<number, readonly MissingTrack[]>>(new Map());
  const [selection, setSelection] = useState(EVERY);
  const [snapshot, setSnapshot] = useState<string>();
  const [clean, setClean] = useState(false);
  const [menu, setMenu] = useState<{ x: number; y: number } | null>(null);
  const grid = useRef<HTMLDivElement>(null);
  const ok = useRef<HTMLButtonElement>(null);
  useEffect(() => { if (clean) ok.current?.focus(); }, [clean]);
  const [busy, setBusy] = useState(false);
  const [note, setNote] = useState<string | null>(null);
  const [scroll, setScroll] = useState({ top: 0, height: 0 });
  const [widths, setWidths] = useState<readonly number[]>(() => COLUMNS.map((column) => column.width));
  /** The sorted column; none until a heading is clicked, as in rekordbox. */
  const [sort, setSort] = useState<{ column: MissingColumn; forwards: boolean } | null>(null);
  /** Where the window is once it has been resized; centred until then. */
  const [box, setBox] = useState<Box | null>(null);
  /** Bumped by every rescan, so a page that lands after one is dropped. */
  const scanId = useRef(0);
  const requested = useRef(new Set<number>());

  useEffect(() => {
    const element = dialog.current;
    const previous = document.activeElement;
    element?.showModal();
    if (element?.open) onReady?.();
    return () => {
      element?.close();
      if (previous instanceof HTMLElement && previous.isConnected) previous.focus();
    };
  }, [onReady]);

  /**
   * Checks every file again. After a change made from the manager the list
   * keeps its sorted order (`keepOrder`), as rekordbox's only loses the
   * rows the change took away.
   */
  const rescan = useCallback(async (keepOrder: boolean) => {
    const id = ++scanId.current;
    requested.current = new Set([0]);
    const backend = await getBackend();
    const first = await backend.missingTracks(0, PAGE, true, keepOrder);
    if (id !== scanId.current) return;
    setTotal(first.total);
    setSnapshot(first.snapshot);
    setClean(!keepOrder && first.total === 0);
    setPages(new Map([[0, first.tracks]]));
    setSelection(keepOrder ? NONE : EVERY);
    list.current?.scrollTo({ top: 0 });
  }, []);

  useEffect(() => {
    void rescan(false).catch((error: unknown) => {
      const message = describeError(error);
      setNote(message);
      onFailed(message);
    });
  }, [rescan, onFailed, describeError]);

  // The pages the visible rows fall in, fetched once each per scan.
  const first = Math.max(0, Math.floor(scroll.top / ROW_H) - OVERSCAN);
  const last = Math.min(total ?? 0, Math.ceil((scroll.top + scroll.height) / ROW_H) + OVERSCAN);
  useEffect(() => {
    // A scroll while a sort is in flight must not reinsert a page from
    // the old order under the next scan ID.
    if (busy || total === null || !snapshot) return;
    const id = scanId.current;
    for (let page = Math.floor(first / PAGE); page * PAGE < last; page++) {
      if (requested.current.has(page)) continue;
      requested.current.add(page);
      void (async () => {
        const backend = await getBackend();
        const got = await backend.missingTracks(page * PAGE, PAGE, false, undefined, snapshot);
        if (id !== scanId.current) return;
        setPages((current) => new Map(current).set(page, got.tracks));
      })().catch((error: unknown) => {
        if (id !== scanId.current) return;
        requested.current.delete(page);
        setNote(describeError(error));
      });
    }
  }, [first, last, total, snapshot, pages, busy, describeError]);

  useEffect(() => {
    const element = list.current;
    if (!element) return;
    const measure = () => setScroll({ top: element.scrollTop, height: element.clientHeight });
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    return () => observer.disconnect();
  }, []);

  const rowAt = useCallback(
    (index: number): MissingTrack | undefined => pages.get(Math.floor(index / PAGE))?.[index % PAGE],
    [pages],
  );

  const chosen = selectedCount(selection, total ?? 0);
  const blocked = readOnly || busy || chosen === 0 || !snapshot;
  const canWrite = useEventCallback(() => !readOnly);

  // [OBS rekordbox 7.2.14, issue #541] Sorting preserves row positions
  // (including the selection and scroll), while the tracks at them change.
  // Block commands until the backend and visible rows agree on their order.
  const sortBy = (column: MissingColumn) => {
    if (busy || !total || !snapshot) return;
    const forwards = sort?.column === column ? !sort.forwards : true;
    setBusy(true);
    const id = ++scanId.current;
    void (async () => {
      const backend = await getBackend();
      await backend.sortMissingTracks(column, forwards, snapshot);
      const fetched = new Map<number, readonly MissingTrack[]>();
      for (let page = Math.floor(first / PAGE); page * PAGE < Math.max(last, 1); page++) {
        fetched.set(page, (await backend.missingTracks(page * PAGE, PAGE, false, undefined, snapshot)).tracks);
      }
      if (id !== scanId.current) return;
      requested.current = new Set(fetched.keys());
      setPages(fetched);
      setSort({ column, forwards });
    })().catch((error: unknown) => {
      // A sort may have succeeded before fetching the new page failed.
      // Never leave a clickable list of IDs from the previous order.
      setPages(new Map());
      requested.current.clear();
      setSelection(NONE);
      setNote(describeError(error));
    }).finally(() => setBusy(false));
  };

  /** Drags a heading's right edge: that column alone changes width. */
  const resizeColumn = (index: number, event: React.PointerEvent) => {
    event.preventDefault();
    event.stopPropagation();
    const from = event.clientX;
    const start = widths[index] ?? COLUMN_MIN;
    const move = (e: PointerEvent) => {
      const width = clamp(start + e.clientX - from, COLUMN_MIN, COLUMN_MAX);
      setWidths((current) => current.map((w, at) => (at === index ? width : w)));
    };
    const up = () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
  };

  /** Drags the window by its title bar. A control inside it, if any, is left clickable. */
  const dragWindow = (event: React.PointerEvent) => {
    if (event.target instanceof Element && event.target.closest("button, a, input, select, [role=\"button\"]")) return;
    const element = dialog.current;
    if (!element) return;
    event.preventDefault();
    const rect = element.getBoundingClientRect();
    const start: Box = { left: rect.left, top: rect.top, width: rect.width, height: rect.height };
    const from = { x: event.clientX, y: event.clientY };
    const move = (e: PointerEvent) => {
      const view = { width: document.documentElement.clientWidth, height: document.documentElement.clientHeight };
      setBox(draggedBox(start, e.clientX - from.x, e.clientY - from.y, view));
    };
    const up = () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
  };

  /** Drags an edge or corner of the window. */
  const resizeWindow = (edge: Edge, event: React.PointerEvent) => {
    const element = dialog.current;
    if (!element) return;
    event.preventDefault();
    const rect = element.getBoundingClientRect();
    const start: Box = { left: rect.left, top: rect.top, width: rect.width, height: rect.height };
    const from = { x: event.clientX, y: event.clientY };
    const move = (e: PointerEvent) => {
      const view = { width: document.documentElement.clientWidth, height: document.documentElement.clientHeight };
      setBox(resizedBox(start, edge, e.clientX - from.x, e.clientY - from.y, view));
    };
    const up = () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
  };

  const columnsTemplate = widths.map((width) => `${width}px`).join(" ");
  const tableWidth = widths.reduce((sum, width) => sum + width, 0);

  // Freeze the IDs in display order before any write. The snapshot belongs
  // to this scan and library, even if a drive disappears during confirmation.
  const run = (action: (targets: string[]) => Promise<string | null>, confirm = false) => {
    if (blocked || total === null) return;
    setBusy(true);
    setNote(null);
    void (async () => {
      try {
        const backend = await getBackend();
        const targets = await selectedIds(selection, total, PAGE, pages,
          (offset, limit) => backend.missingTracks(offset, limit, false, undefined, snapshot),
          t("The library changed. Try this edit again."));
        if (!canWrite()) return;
        if (confirm && !(await backend.confirm(
          [t("Are you sure you want to remove the selected tracks?"), detectPlatform().mac
            ? t("Press Command + Delete to remove immediately")
            : t("Press Ctrl + Delete to remove immediately")].join("\n"),
          { yes: t("OK"), no: t("Cancel"), title: t("Remove") },
        ))) return;
        if (!canWrite()) return;
        // [OBS MissingFileTable::relocateSelectedFiles @0x1012a6754]
        // No failed match, partial repair or chooser cancel should leave
        // Delete targeting the rest of the list.
        setSelection(NONE);
        const said = await action(targets);
        if (said !== null) onWrote(said);
        await rescan(true);
      } catch (error) {
        // A manual run can have written earlier links before a later error.
        setSelection(NONE);
        const message = describeError(error);
        setNote(message);
        onFailed(message);
        await rescan(true).catch(() => {});
      } finally {
        setBusy(false);
        grid.current?.focus({ preventScroll: true });
      }
    })();
  };

  const autoRelocate = () => run(async (targets) => {
    const backend = await getBackend();
    setNote(t("Searching..."));
    const report = await searching(() => backend.autoRelocate(search, targets, snapshot));
    const said = await autoRelocated(report, backend, t);
    setNote(said);
    return report.relocated > 0 ? said : null;
  });

  const relocate = () => run(async (targets) => {
    const backend = await getBackend();
    const tracks = missingAmong(targets, page => backend.relocationTargets(page, snapshot));
    const moved = await relocateTracks(tracks, relocateSteps(backend, t, searching, snapshot));
    return moved > 0 ? "" : null;
  });

  const remove = (immediate = false) => run(async (targets) => {
    const backend = await getBackend();
    const removed = await backend.removeMissingTracks(targets, snapshot);
    return removed === 1
      ? t("Removed {count} track.", { count: removed })
      : t("Removed {count} tracks.", { count: removed });
  }, !immediate);

  const onKey = (event: React.KeyboardEvent) => {
    if (busy || !total || menu) return;
    const key = event.key;
    if (key === "Delete" || key === "Backspace") {
      event.preventDefault();
      if (!event.repeat && !blocked) remove(detectPlatform().mac ? event.metaKey : event.ctrlKey);
      return;
    }
    if ((event.metaKey || event.ctrlKey) && key.toLowerCase() === "a") {
      event.preventDefault();
      setSelection(EVERY);
      return;
    }
    const top = Math.floor(scroll.top / ROW_H);
    const height = Math.max(1, Math.floor(scroll.height / ROW_H) - 1);
    const cursor = selection.cursor ?? top;
    let index: number;
    switch (key) {
      case "Home": index = 0; break;
      case "End": index = total - 1; break;
      case "ArrowUp": index = cursor - 1; break;
      case "ArrowDown": index = selection.cursor === null ? top : cursor + 1; break;
      case "PageUp": index = cursor - height; break;
      case "PageDown": index = cursor + height; break;
      case " ": index = cursor; break;
      default: return;
    }
    event.preventDefault();
    index = clamp(index, 0, total - 1);
    setSelection(selectRow(selection, index, event.shiftKey, key === " "));
    if (list.current && (index < top || index >= top + height)) {
      list.current.scrollTop = (index < top ? index : index - height + 1) * ROW_H;
    }
  };

  const rows = [];
  for (let index = first; index < last; index++) {
    const track = rowAt(index);
    rows.push(
      <div
        key={index}
        className={styles.row}
        role="row"
        aria-rowindex={index + 1}
        aria-selected={selected(selection, index)}
        data-selected={selected(selection, index) || undefined}
        data-even={index % 2 === 1 || undefined}
        style={{ top: index * ROW_H, gridTemplateColumns: columnsTemplate, width: tableWidth }}
        onClick={(event) => {
          if (!track || busy || contextPress(event, detectPlatform().mac)) return;
          grid.current?.focus({ preventScroll: true });
          setSelection(selectRow(selection, index, event.shiftKey, event.metaKey || event.ctrlKey));
        }}
        onContextMenu={(event) => {
          event.preventDefault();
          if (!track || busy) return;
          grid.current?.focus({ preventScroll: true });
          if (!selected(selection, index)) setSelection(selectRow(selection, index, false, false));
          setMenu({ x: event.clientX, y: event.clientY });
        }}
      >
        <span className={styles.cell} role="gridcell" data-i18n-ignore>{track?.title ?? ""}</span>
        <span className={styles.cell} role="gridcell" data-i18n-ignore>{track?.artist ?? ""}</span>
        <span className={styles.cell} role="gridcell" data-i18n-ignore>{track?.album ?? ""}</span>
        <span className={styles.cell} role="gridcell" data-i18n-ignore>{track?.path ?? ""}</span>
      </div>,
    );
  }

  return (
    <dialog
      ref={dialog}
      className={styles.dialog}
      data-clean={clean || undefined}
      style={box ? { inset: "auto", margin: 0, left: box.left, top: box.top, width: box.width, height: box.height } : undefined}
      aria-labelledby="missing-file-manager-title"
      onCancel={(event) => { event.preventDefault(); setMenu(null); }}
      onKeyDown={(event) => {
        event.stopPropagation();
        if (event.key === "Escape") { event.preventDefault(); setMenu(null); }
      }}
    >
      {EDGES.map((edge) => (
        <span key={edge} className={styles.edge} data-edge={edge} aria-hidden onPointerDown={(event) => resizeWindow(edge, event)} />
      ))}
      <h2 id="missing-file-manager-title" className={styles.title} onPointerDown={dragWindow}>{t("Missing File Manager")}</h2>
      {clean ? <p role="status">{t("All files exist.")}</p> : null}
      <div
        ref={grid}
        className={styles.table}
        hidden={clean}
        role="grid"
        aria-label={t("Missing files")}
        aria-multiselectable
        aria-rowcount={total ?? 0}
        aria-busy={busy || total === null}
        tabIndex={0}
        onKeyDown={onKey}
      >
        <div
          ref={list}
          onClick={(event) => {
            if (!busy && event.target === event.currentTarget) {
              setSelection(NONE);
              grid.current?.focus({ preventScroll: true });
            }
          }}
          className={styles.list}
          onScroll={(event) => setScroll({ top: event.currentTarget.scrollTop, height: event.currentTarget.clientHeight })}
        >
          <div className={styles.header} role="row" style={{ gridTemplateColumns: columnsTemplate, width: tableWidth }}>
            {COLUMNS.map((column, index) => {
              const sorted = sort?.column === column.key ? sort : null;
              return (
                <span
                  key={column.key}
                  className={`${styles.cell} ${styles.heading}`}
                  role="columnheader"
                  aria-sort={sorted ? (sorted.forwards ? "ascending" : "descending") : "none"}
                  data-sorted={sorted ? true : undefined}
                  onClick={() => sortBy(column.key)}
                >
                  <span className={styles.label}>{t(column.label)}</span>
                  {sorted ? (sorted.forwards
                    ? <SortUpIcon className={styles.sortArrow} />
                    : <SortDownIcon className={styles.sortArrow} />) : null}
                  <span
                    className={styles.grip}
                    role="separator"
                    aria-orientation="vertical"
                    aria-label={t("Resize {column}", { column: t(column.label) })}
                    onPointerDown={(event) => resizeColumn(index, event)}
                    onClick={(event) => event.stopPropagation()}
                  />
                </span>
              );
            })}
          </div>
          <div className={styles.rows} style={{ height: (total ?? 0) * ROW_H, width: tableWidth }}>{rows}</div>
        </div>
      </div>
      <div className={styles.count} aria-live="polite" hidden={clean}>
        {/* rekordbox's own "36444 Track", the word apart so it is translated alone. */}
        {total === null ? t("Checking…") : <><span>{total}</span> <span>{t("Track")}</span></>}
      </div>
      {note !== null ? <p className={styles.note} role="status">{note}</p> : null}
      <div className={styles.buttons}>
        {!clean ? <>
          <button type="button" disabled={blocked} onClick={autoRelocate}>{t("Auto Relocate")}</button>
          <button type="button" disabled={blocked} onClick={relocate}>{t("Relocate")}</button>
          <button type="button" disabled={blocked} onClick={() => remove()}>{t("Delete")}</button>
        </> : null}
        <span className={styles.spacer} />
        <button ref={ok} type="button" disabled={busy} onClick={onClose}>{t("OK")}</button>
      </div>
      {menu ? (
        <ContextMenu
          {...menu}
          container={dialog.current}
          rows={MISSING_TRACK_MENU}
          title={t(MISSING_TRACK_TITLE)}
          label={t("Track")}
          context={{ inPlaylist: false, hasFile: false, readOnly: blocked }}
          onChoose={action => {
            if (action === "autoRelocate") autoRelocate();
            if (action === "relocate") relocate();
            if (action === "removeFromCollection") remove();
          }}
          onClose={() => setMenu(null)}
        />
      ) : null}
    </dialog>
  );
}
