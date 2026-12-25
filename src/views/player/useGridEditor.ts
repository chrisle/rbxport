/** Beat-grid controls recovered from rekordbox's BeatGridAdjustment/TapButton. */
import { randomUUID } from "@/compat/runtime";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import type { DeckId, DeviceTrackSource, GridEdit, GridEditOptions, GridState } from "@/ipc/types";
import { getBackend } from "@/ipc/client";
import { useTranslation } from "@/i18n";
import { errorMessage } from "@/lib/errorMessage";
import { gridSourceKey, SHIFT_MS, HELD_SHIFT_MS, MAX_STRETCH_MS, tapTempo, tapTimeout, withTap } from "@/lib/gridEdit";

export interface GridEditorDeck {
  trackId: string | null;
  deviceSource?: DeviceTrackSource | undefined;
  deck: DeckId;
  state: GridState | null;
  setState: (state: GridState) => void;
  positionMs: () => number;
  readOnly: boolean;
  durationMs?: number;
  isDynamicFrom?: (fromMs: number | null) => boolean;
  confirmDynamic?: () => boolean | Promise<boolean>;
  onError?: ((message: string | null) => void) | undefined;
  /**
   * Called on each shift press with its milliseconds, before the save. The
   * deck plays the shifted grid from here, so the shift sounds at once.
   */
  onNudge?: ((ms: number) => void) | undefined;
}
export interface GridEditorActions {
  state: GridState | null;
  /** True while a shift press is not saved yet. */
  nudging: boolean;
  hasGrid: boolean;
  canEdit: boolean;
  canToggleLock: boolean;
  fromMs: number | null;
  tapBpmX100: number | null;
  tap: () => void;
  mark: () => void;
  /** Set 1st Bar: the beat nearest the playhead starts bar 1. */
  firstBar: () => void;
  shift: (direction: -1 | 1, held?: boolean) => void;
  stretch: (direction: -1 | 1, held?: boolean) => void;
  double: () => void;
  halve: () => void;
  adjustAll: () => void;
  adjustFrom: () => void;
  align: () => void;
  setBpm: (value: string) => void;
  undo: () => void;
  redo: () => void;
  toggleLock: () => void;
}
export function useGridEditor(deck: GridEditorDeck): GridEditorActions {
  const { trackId, deviceSource, deck: deckId, state, setState, positionMs, readOnly, onError, isDynamicFrom, confirmDynamic, onNudge } = deck;
  const t = useTranslation();
  // The playhead can sit up to five seconds before the track starts, but the
  // grid has no time before zero and the command takes unsigned
  // milliseconds: a negative time was refused before it reached the backend,
  // so the edit failed with no reason. The start of the track is the nearest
  // time the grid has.
  const playheadMs = useCallback(() => Math.max(0, Math.round(positionMs())), [positionMs]);
  const hasGrid = trackId !== null && state !== null && state.beats > 0;
  const canEdit = hasGrid && !readOnly && !state.locked;
  const canToggleLock = trackId !== null && state !== null && state.lockable !== false && !deviceSource && !readOnly;
  const [fromMs, setFromMs] = useState<number | null>(null);
  const [taps, setTaps] = useState<number[]>([]);
  const tapsRef = useRef<number[]>([]);
  const tapAnchor = useRef(0);
  const tapRun = useRef(0);
  const session = useRef(randomUUID());
  const tapTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const queue = useRef(Promise.resolve());
  // The shift presses not saved yet. One save runs at a time and the presses
  // that come during it go out together in the next, so a held button never
  // queues more than one save behind the one in flight.
  const pendingNudge = useRef(0);
  const nudgeQueued = useRef(false);
  const [nudging, setNudging] = useState(false);
  // The stretch presses not saved yet, the same way: a stretch rewrites the
  // tempo, so each save is a database write and a library reload too, and a
  // held widen/narrow saving every repeat ran on for seconds after release
  // (#196). One batch waits behind the save in flight; its target is the
  // beat under the playhead at its first press.
  const pendingStretch = useRef<{ byMs: number; timeMs: number; fromMs: number | null } | null>(null);
  const target = gridSourceKey(trackId, deviceSource);
  const scope = useMemo(() => ({ target, readOnly, canEdit }), [target, readOnly, canEdit]);
  const current = useRef<typeof scope | null>(null);
  // Only a committed, permitted session owns queued work and replies. A
  // speculative render cannot retire it; returning to A or changing write
  // permission starts a fresh session without changing the grid's identity.
  useLayoutEffect(() => {
    current.current = scope;
    return () => { if (current.current === scope) current.current = null; };
  }, [scope]);
  const isCurrent = useCallback(() => current.current === scope, [scope]);
  const cancelTaps = useCallback(() => {
    if (tapTimer.current) clearTimeout(tapTimer.current);
    tapTimer.current = null;
    tapsRef.current = [];
    setTaps([]);
  }, []);
  useEffect(() => {
    cancelTaps();
    pendingNudge.current = 0;
    nudgeQueued.current = false;
    pendingStretch.current = null;
    setNudging(false);
  }, [scope, cancelTaps]);
  useEffect(() => { setFromMs(null); cancelTaps(); return () => { if (tapTimer.current) clearTimeout(tapTimer.current); }; }, [target, cancelTaps]);
  useEffect(() => { if (readOnly || state?.locked) cancelTaps(); }, [readOnly, state?.locked, cancelTaps]);

  // A null result is an action that had nothing to send.
  const run = useCallback((action: (edits: Awaited<ReturnType<typeof getBackend>>["edits"]) => Promise<GridState | null>,
    after?: () => void, done?: () => void) => {
    if (!isCurrent()) return;
    queue.current = queue.current.then(async () => {
      try {
        if (!isCurrent()) return;
        const backend = await getBackend();
        if (!isCurrent()) return;
        const next = await action(backend.edits);
        if (!isCurrent() || next === null) return;
        setState(next);
        after?.();
        onError?.(null);
      } catch (error) { if (isCurrent()) onError?.(errorMessage(error).trim() || errorMessage(null)); }
      finally { if (isCurrent()) done?.(); }
    });
  }, [isCurrent, setState, onError]);
  // `take` names the edit when its turn in the queue comes, so presses made
  // while it waited can still join it; null sends nothing.
  const send = useCallback((take: () => { change: GridEdit; transaction?: string | undefined } | null, boundary: number | null, after?: () => void) => {
    if (!isCurrent() || !canEdit || trackId === null) return;
    const options: GridEditOptions = { deck: deckId };
    if (deviceSource) options.deviceSource = deviceSource;
    if (deck.durationMs !== undefined) options.durationMs = deck.durationMs;
    if (boundary !== null) options.fromMs = boundary;
    run(async edits => {
      const taken = take();
      if (taken === null) return null;
      const { change, transaction } = taken;
      if (transaction) options.transaction = transaction;
      if ((change.kind === "stretch" || change.kind === "tempo") && isDynamicFrom?.(boundary)) {
        // The backend's dialog, not window.confirm. tauri-plugin-dialog's
        // init script replaces window.confirm with a call to a
        // `plugin:dialog|confirm` command that 2.7 no longer registers, so it
        // rejected with a bare string and no dialog was ever drawn: on Linux
        // every tempo edit over tempo changes failed with "could not be
        // saved" (#107; the macOS edit that did nothing in #86 fits too).
        const question = t("This section has tempo changes. Replace them with a constant tempo?");
        let allowed: boolean;
        if (confirmDynamic) allowed = await confirmDynamic();
        else {
          const backend = await getBackend();
          if (!isCurrent()) return null;
          allowed = await backend.confirm(question);
        }
        if (!isCurrent()) return null;
        if (!allowed) return state;
        options.allowDynamic = true;
      }
      return edits.gridEdit(trackId, change, options);
    }, after);
  }, [canEdit, trackId, deviceSource, deckId, run, isDynamicFrom, confirmDynamic, state, isCurrent, deck.durationMs, t]);
  const edit = useCallback((change: GridEdit, boundary = fromMs, transaction?: string, after?: () => void) => {
    send(() => ({ change, transaction }), boundary, after);
  }, [send, fromMs]);
  const mark = useCallback(() => { if (fromMs === null) edit({ kind: "downbeat", timeMs: playheadMs() }); }, [edit, fromMs, playheadMs]);
  const firstBar = useCallback(() => { if (fromMs === null) edit({ kind: "firstBar", timeMs: playheadMs() }); }, [edit, fromMs, playheadMs]);
  const shift = useCallback((direction: -1 | 1, held = false) => {
    if (!isCurrent() || fromMs !== null || !canEdit || trackId === null) return;
    const ms = direction * (held ? HELD_SHIFT_MS : SHIFT_MS);
    onNudge?.(ms);
    pendingNudge.current += ms;
    if (nudgeQueued.current) return;
    nudgeQueued.current = true;
    setNudging(true);
    // No deck: the deck already plays the shifted grid, and a save that ends
    // behind newer presses must not put an older grid on its metronome.
    const options: GridEditOptions = {};
    if (deviceSource) options.deviceSource = deviceSource;
    if (deck.durationMs !== undefined) options.durationMs = deck.durationMs;
    run(edits => {
      nudgeQueued.current = false;
      const sum = pendingNudge.current;
      pendingNudge.current = 0;
      return sum === 0 ? Promise.resolve(null) : edits.gridEdit(trackId, { kind: "nudge", ms: sum }, options);
    }, undefined, () => { if (!nudgeQueued.current) setNudging(false); });
  }, [fromMs, canEdit, trackId, deviceSource, onNudge, deck.durationMs, run, isCurrent]);
  const stretch = useCallback((direction: -1 | 1, held = false) => {
    if (!isCurrent() || !canEdit || trackId === null) return;
    const byMs = -direction * (held ? HELD_SHIFT_MS : SHIFT_MS);
    const open = pendingStretch.current;
    // The backend moves the target beat at most MAX_STRETCH_MS a save, so a
    // batch that would pass it starts the next one instead.
    if (open !== null && open.fromMs === fromMs && Math.abs(open.byMs + byMs) <= MAX_STRETCH_MS) {
      open.byMs += byMs;
      return;
    }
    const batch = { byMs, timeMs: playheadMs(), fromMs };
    pendingStretch.current = batch;
    send(() => {
      if (pendingStretch.current === batch) pendingStretch.current = null;
      return batch.byMs === 0 ? null : { change: { kind: "stretch", byMs: batch.byMs, timeMs: batch.timeMs } };
    }, fromMs);
  }, [canEdit, trackId, fromMs, playheadMs, send, isCurrent]);
  const double = useCallback(() => edit({ kind: "double" }), [edit]);
  const halve = useCallback(() => edit({ kind: "halve" }), [edit]);
  const adjustAll = useCallback(() => { if (isCurrent() && canEdit) { cancelTaps(); setFromMs(null); } }, [canEdit, cancelTaps, isCurrent]);
  const adjustFrom = useCallback(() => {
    if (!isCurrent() || !canEdit) return;
    cancelTaps();
    const at = playheadMs();
    edit({ kind: "align", timeMs: at }, at, undefined, () => setFromMs(at));
  }, [canEdit, cancelTaps, playheadMs, edit, isCurrent]);
  const align = useCallback(() => { if (fromMs === null) edit({ kind: "align", timeMs: playheadMs() }); }, [edit, fromMs, playheadMs]);
  const setBpm = useCallback((value: string) => {
    if (!isCurrent()) return;
    const bpm = Number(value);
    if (!value.trim() || !Number.isFinite(bpm) || bpm < 40 || bpm > 499) { onError?.("Enter a BPM from 40 to 499."); return; }
    edit({ kind: "tempo", bpmX100: Math.round(bpm * 100), anchorMs: fromMs ?? 0 });
  }, [edit, fromMs, onError, isCurrent]);
  const tap = useCallback(() => {
    if (!isCurrent() || !canEdit || fromMs !== null) return;
    const next = withTap(tapsRef.current, performance.now());
    if (next.length === 1) { tapAnchor.current = playheadMs(); tapRun.current++; }
    tapsRef.current = next;
    setTaps(next);
    if (tapTimer.current) clearTimeout(tapTimer.current);
    if (next.length) tapTimer.current = setTimeout(cancelTaps, tapTimeout(next));
    const bpmX100 = tapTempo(next);
    if (bpmX100 !== null) edit({ kind: "tap", bpm: 60_000 * (next.length - 1) / (next[next.length - 1]! - next[0]!), anchorMs: tapAnchor.current }, null, `${session.current}:${deckId}:${trackId}:${tapRun.current}`);
  }, [canEdit, fromMs, playheadMs, cancelTaps, edit, deckId, trackId, isCurrent]);
  const undo = useCallback(() => { if (isCurrent() && hasGrid && !readOnly && trackId !== null) { cancelTaps(); run(edits => deviceSource ? edits.gridUndo(trackId, deckId, deviceSource) : edits.gridUndo(trackId, deckId)); } }, [hasGrid, readOnly, trackId, deckId, deviceSource, run, cancelTaps, isCurrent]);
  const redo = useCallback(() => { if (isCurrent() && hasGrid && !readOnly && trackId !== null) { cancelTaps(); run(edits => deviceSource ? edits.gridRedo(trackId, deckId, deviceSource) : edits.gridRedo(trackId, deckId)); } }, [hasGrid, readOnly, trackId, deckId, deviceSource, run, cancelTaps, isCurrent]);
  const toggleLock = useCallback(() => {
    if (!isCurrent() || !canToggleLock) return;
    cancelTaps();
    run(edits => edits.gridLock(trackId, !state.locked));
  }, [canToggleLock, trackId, state, cancelTaps, run, isCurrent]);
  return { state, nudging, hasGrid, canEdit, canToggleLock, fromMs, tapBpmX100: tapTempo(taps), tap, mark, firstBar, shift, stretch, double, halve, adjustAll, adjustFrom, align, setBpm, undo, redo, toggleLock };
}
