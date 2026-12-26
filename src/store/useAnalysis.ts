/**
 * Drives the analysis queue against the backend.
 *
 * A few tracks at a time (`SLOTS` in the queue): each is a decode and a DSP
 * pass, and three in flight finish a batch nearly three times sooner than one
 * while the progress still reads as a count.
 */
import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import { getBackend } from "@/ipc/client";
import { usePreferences } from "./usePreferences";
import type { AnalysisResult } from "@/ipc/types";
import { BUILTIN_ANALYSIS_STAGES, selectedStageOrder } from "@/lib/analysisStages";
import { bpmRangeLimits, type Preferences } from "@/lib/preferences";
import {
  cancel as cancelQueue,
  emptyQueue,
  enqueue,
  fail,
  isRunning,
  isWaiting,
  prioritise,
  reset,
  start,
  succeed,
  total,
  type QueueItem,
  type QueueState,
} from "@/lib/queue";

export interface Analysis {
  state: QueueState;
  running: boolean;
  /** Tracks are waiting and none is being analysed: a library job holds the run. */
  waiting: boolean;
  total: number;
  add: (items: readonly QueueItem[], settings?: QueueItem["analysis"]) => void;
  /**
   * Analyses a track a deck has just loaded, ahead of anything waiting, with
   * its waveform drawn as the file decodes.
   */
  draw: (item: QueueItem) => void;
  cancel: () => void;
  clear: () => void;
}

export function useAnalysis(
  onAnalysed?: (trackId: string, result: AnalysisResult) => void,
  /** Called once when a run ends, whether it finished, failed or was stopped. */
  onDrained?: () => void,
  preferences?: Pick<Preferences, "analysis" | "rekordbox" | "view">,
  /**
   * A library job that moves files (Auto Relocate) is running: no track
   * starts until it ends, so none is read from where its file used to be.
   */
  held = false,
): Analysis {
  const stored = usePreferences();
  const { analysis, rekordbox, view } = preferences ?? stored;
  const { mode, concurrentTracks, firstBeatCue, bpmRange, detectKey, stageOrder } = analysis;
  // The detected-key writeback preference is read when a track's analysis is
  // sent, not when it was queued: rekordbox reads `writeKeyInTag` as each
  // analysis completes. The key display format decides the notation.
  const keyTag = useRef<"classic" | "alphanumeric" | undefined>(undefined);
  const keyDisplay = view.keyDisplay;
  const { writeDetectedKey } = rekordbox;
  const keyDisplayRef = useRef(keyDisplay);
  useEffect(() => {
    keyTag.current = writeDetectedKey ? keyDisplay : undefined;
    keyDisplayRef.current = keyDisplay;
  }, [writeDetectedKey, keyDisplay]);
  const [state, setState] = useState<QueueState>(emptyQueue);
  // The tracks whose request is in flight, so the effect below never sends
  // one twice.
  const inFlight = useRef(new Set<string>());
  // Whether a run has been going, so the drain fires once at its end.
  const ran = useRef(false);
  const running = isRunning(state);
  useEffect(() => {
    if (running) {
      ran.current = true;
    } else if (ran.current) {
      ran.current = false;
      onDrained?.();
    }
  }, [running, onDrained]);

  useEffect(() => {
    // Fill the free slots first, if the run has not been cancelled; the
    // effect runs again on the new state and sends the requests.
    const next = start(state, concurrentTracks, held);
    if (next !== state) {
      setState(next);
      return;
    }
    for (const track of state.running) {
      if (inFlight.current.has(track.id)) continue;
      inFlight.current.add(track.id);
      void (async () => {
        try {
          const backend = await getBackend();
          const trackMode = track.analysis?.mode ?? mode;
          const result = keyDisplayRef.current === "alphanumeric"
            ? await backend.analyseTrack(track.id, trackMode, track.analysis, keyTag.current, track.drawing || undefined, keyDisplayRef.current)
            : track.drawing
            ? await backend.analyseTrack(track.id, trackMode, track.analysis, keyTag.current, true)
            : keyTag.current
              ? await backend.analyseTrack(track.id, trackMode, track.analysis, keyTag.current)
              : await backend.analyseTrack(track.id, trackMode, track.analysis);
          setState((s) => succeed(s, track.id));
          onAnalysed?.(track.id, result);
        } catch (e) {
          setState((s) => fail(s, track.id, e instanceof Error ? e.message : String(e)));
        } finally {
          inFlight.current.delete(track.id);
        }
      })();
    }
  }, [state, onAnalysed, mode, concurrentTracks, held]);

  // The preferred settings, for a track queued without the dialog.
  const preferred = useCallback(
    (): NonNullable<QueueItem["analysis"]> => {
      const settings = { mode, bpmGrid: true, key: detectKey, highPrecision: true, ...bpmRangeLimits(bpmRange), firstBeatCue };
      if (!stageOrder?.length) return settings;
      const order = selectedStageOrder({ ...settings, stageOrder }, BUILTIN_ANALYSIS_STAGES);
      const defaultOrder = selectedStageOrder(settings, BUILTIN_ANALYSIS_STAGES);
      return order.every((id, index) => id === defaultOrder[index]) ? settings : { ...settings, stageOrder: order };
    },
    [mode, firstBeatCue, bpmRange, detectKey, stageOrder],
  );
  const add = useCallback((items: readonly QueueItem[], settings?: QueueItem["analysis"]) => {
    // Capture settings at enqueue time, including automatic imports. Later
    // preference changes must not alter tracks still waiting in this batch.
    const chosen = settings ?? preferred();
    setState((s) => enqueue(reset(s), items.map(item => ({ ...item, analysis: { ...chosen } }))));
  }, [preferred]);
  const draw = useCallback((item: QueueItem) => {
    setState((s) => prioritise(reset(s), { ...item, analysis: preferred() }));
  }, [preferred]);
  const cancel = useCallback(() => setState(cancelQueue), []);
  const clear = useCallback(() => setState(reset), []);

  // Memoised as a whole: see the note in `useColumns`.
  const waiting = isWaiting(state, held);
  return useMemo(
    () => ({ state, running, waiting, total: total(state), add, draw, cancel, clear }),
    [state, running, waiting, add, draw, cancel, clear],
  );
}
