/**
 * The player's waveform: a window around the playhead.
 *
 * A `span` of 1 is the whole track, which is what the overview strip above the
 * detail wants — same component, same bytes, one fetch.
 *
 * Deliberately not the row preview's component. That one renders once per
 * track and caches a bitmap, which is right for a row that never changes and
 * wrong here — the window moves with playback, so a cached bitmap would be
 * stale on the next frame. This draws straight from the bytes instead, which
 * are a few hundred of them and cost nothing to redraw.
 */
import { memo, useEffect, useLayoutEffect, useMemo, useRef, useState, type RefObject } from "react";

import { drawPcmWave, drawWave, strideOf, waveformKindOf, type HalfWaveform, type WavePalette } from "@/canvas";
import { getBackend } from "@/ipc/client";
import { forgetDetailWaveform, loadDetailWaveform, subscribeDetailWaveform } from "@/lib/detailWaveformCache";
import { exactBackingSize } from "@/lib/canvasSize";
import { detailWaveAttackColumn } from "@/canvas/waveform";
import { DETAIL_WAVE_COLUMNS_PER_SECOND, detailWaveOriginMs, detailWaveWindow, pcmOpeningAttackMs, waveSlice } from "@/lib/player";
import { usePreferences } from "@/store/usePreferences";

/** Waveform bytes are not interchangeable: PCM is eight bytes per point and
 * PWV7 is three. Keep their format beside the response during a zoom switch. */
interface LoadedWaveform {
  trackId: string;
  bytes: Uint8Array;
}
/** Tag bytes with the palette whose layout they are in, which is not the
 * chosen palette when the overview fell back to the `.DAT`'s preview. */
interface LoadedTag extends LoadedWaveform {
  palette: WavePalette;
}
interface DrawnTag extends LoadedTag {
  requestedPalette: WavePalette;
  detail: boolean;
  loadIntent: number;
  originMs: number;
}
export interface WaveformSourceOpening {
  trackId: string;
  loadIntent: number;
  attack: Promise<number | null>;
  attackMs?: number | null;
}
interface PcmBuffer extends LoadedWaveform {
  loadIntent: number;
  fromMs: number;
  toMs: number;
}

/**
 * The bytes to draw for `palette`, and the palette they are in. A deck's
 * overview whose palette tag is missing (a 3Band `PWV6` on a track with no
 * `.2EX`, or an RGB `PWV4`) shows the `.DAT`'s 400-column `PWAV` in blue, as
 * rekordbox's deck does: `UiPlayer::updateTrackData` and
 * `UiPlayer::repaintWidgetPlayer` (7.2.19) use the 3-band or colour overview
 * only when it was loaded, and otherwise the `PWAV` one (#372). The detail
 * has no such fallback here.
 */
async function loadTag(trackId: string, palette: WavePalette, detail: boolean, retryPendingMiss?: () => boolean): Promise<LoadedTag> {
  const bytes = await loadDetailWaveform(trackId, waveformKindOf(palette, detail), retryPendingMiss);
  if (bytes.length > 0 || detail || palette === "blue") return { trackId, bytes, palette };
  return { trackId, bytes: await loadDetailWaveform(trackId, waveformKindOf("blue", false), retryPendingMiss), palette: "blue" };
}

export interface WaveformDetailProps {
  trackId: string;
  /** Accepted explicit deck loads retry missing tags without discarding good cached bytes. */
  loadIntent?: number;
  /** How far through the track playback is, 0 to 1. */
  progress: number;
  /** How much of the track the window spans, as a fraction. 1 is all of it. */
  span?: number;
  /** The space the canvas occupies, in CSS pixels. */
  width: number;
  height: number;
  /** Half height from the baseline: stacked for the overview, overlaid for the 2 PLAYER detail. */
  half?: HalfWaveform;
  /** Read the full-resolution `PWV7` rather than the 1,200-column `PWV6`. */
  detail?: boolean;
  /** Decoded audio duration, used to put fixed-rate detail columns on their millisecond clock. */
  durationMs?: number;
  /** The deck owns the source clock across PCM and tag renderer remounts. */
  sourceOpening?: RefObject<WaveformSourceOpening | null>;
  /** Rows to leave clear at the top and bottom, in CSS pixels. */
  inset?: { top: number; bottom: number };
  /** A source-audio window to draw as a stereo PCM envelope instead of PWV7. */
  pcmWindow?: { fromMs: number; toMs: number; drawFromMs: number; drawToMs: number } | undefined;
}

export const WaveformDetail = memo(function WaveformDetail({
  trackId, loadIntent = 0, progress, span = 0.08, width, height, half = false, detail = false,
  durationMs = 0, sourceOpening: deckOpening, inset = { top: 0, bottom: 0 }, pcmWindow: requestedPcmWindow,
}: WaveformDetailProps) {
  const ref = useRef<HTMLCanvasElement>(null);
  const [data, setData] = useState<DrawnTag | null>(null);
  // Like the PCM window, bind the clock probe to the accepted media load.
  // Grid edits, palette changes and tag updates reuse the same source read.
  const localOpening = useRef<WaveformSourceOpening | null>(null);
  const sourceOpening = deckOpening ?? localOpening;
  const [pcmData, setPcmData] = useState<PcmBuffer | null>(null);
  const [pcmRetry, setPcmRetry] = useState(0);
  const pendingPcm = useRef<Omit<PcmBuffer, "bytes"> | null>(null);
  const pcmMode = requestedPcmWindow !== undefined;
  // Bumped when the track is re-analysed, so the bytes are fetched again.
  const [revision, setRevision] = useState(0);
  // View › Color › Waveform color: each palette reads its own tags.
  const palette = usePreferences().view.waveformColor;
  const pcmFromMs = requestedPcmWindow?.fromMs;
  const pcmToMs = requestedPcmWindow?.toMs;
  const pcmDrawFromMs = requestedPcmWindow?.drawFromMs;
  const pcmDrawToMs = requestedPcmWindow?.drawToMs;
  // Player constructs this object while rendering. Keep it stable while its
  // bounds stay the same, otherwise an unrelated deck render would re-decode.
  const pcmWindow = useMemo(() => (
    pcmFromMs === undefined || pcmToMs === undefined || pcmDrawFromMs === undefined || pcmDrawToMs === undefined
      ? undefined
      : { fromMs: pcmFromMs, toMs: pcmToMs, drawFromMs: pcmDrawFromMs, drawToMs: pcmDrawToMs }
  ), [pcmFromMs, pcmToMs, pcmDrawFromMs, pcmDrawToMs]);

  // What the bytes on screen are for. A new revision of the same track keeps
  // them up until its own arrive, so a waveform being drawn grows rather
  // than blinking out at every step.
  const shown = useRef("");
  const request = useMemo(() => ({ trackId, loadIntent, detail, palette, revision, pcmMode }),
    [trackId, loadIntent, detail, palette, revision, pcmMode]);
  const committed = useRef<typeof request | null>(null);
  const requested = useRef<typeof request | null>(null);
  useLayoutEffect(() => {
    committed.current = request;
    return () => { committed.current = null; };
  }, [request]);
  useEffect(() => {
    const { trackId, loadIntent, detail, palette, revision, pcmMode } = request;
    const previous = requested.current;
    requested.current = request;
    if (pcmMode) return;
    let live = true;
    let retry = previous !== null && previous.trackId === trackId && previous.loadIntent !== loadIntent
      && previous.detail === detail && previous.palette === palette && previous.revision === revision && !previous.pcmMode;
    const retryPendingMiss = () => {
      if (!live || committed.current !== request || !retry) return false;
      retry = false;
      return true;
    };
    const what = `${trackId}:${detail}:${palette}`;
    if (shown.current !== what) setData(null);
    shown.current = what;
    void loadTag(trackId, palette, detail, retryPendingMiss).then(async (loaded) => {
      if (!live || committed.current !== request) return;
      const tag = { ...loaded, requestedPalette: palette, detail, loadIntent };
      const attackColumn = detail ? detailWaveAttackColumn(loaded.bytes, loaded.palette) : null;
      if (attackColumn === null) {
        setData({ ...tag, originMs: 0 });
        return;
      }
      let opening = sourceOpening.current;
      if (opening?.trackId !== trackId || opening.loadIntent !== loadIntent) {
        // The opening probe is one 960-byte response, even on long tracks.
        const attack = getBackend().then(backend => backend.trackPcmWaveform(trackId, 0, 120, 120))
          .then(pcmOpeningAttackMs).catch(() => null);
        const next: WaveformSourceOpening = { trackId, loadIntent, attack };
        sourceOpening.current = next;
        opening = next;
        void attack.then(attackMs => { next.attackMs = attackMs; });
      }
      const tagAttack = (attackColumn + 0.5) * 1000 / DETAIL_WAVE_COLUMNS_PER_SECOND;
      if (opening.attackMs !== undefined) {
        setData({ ...tag, originMs: detailWaveOriginMs(tagAttack, opening.attackMs) });
        return;
      }
      // A new or remounted renderer can show the tag before PCM is ready.
      setData({ ...tag, originMs: 0 });
      const attackMs = await opening.attack;
      if (live && committed.current === request) setData({ ...tag, originMs: detailWaveOriginMs(tagAttack, attackMs) });
    });
    return () => { live = false; };
  }, [request, sourceOpening]);

  // PCM is decoded from the loaded audio file. Analysis updates its tags,
  // but do not retire a source-audio buffer or its in-flight replacement.
  useLayoutEffect(() => () => { pendingPcm.current = null; }, [trackId, loadIntent, pcmMode]);

  useEffect(() => {
    if (!pcmWindow) return;
    // The player requests two seconds of guard audio on either side. Reuse
    // that buffer, and decode its replacement with 750 ms still in reserve.
    // A render/palette change must never clear a usable PCM envelope.
    const from = Math.max(pcmWindow.fromMs, pcmWindow.drawFromMs - 750);
    const to = Math.min(pcmWindow.toMs, pcmWindow.drawToMs + 750);
    if (pcmData?.trackId === trackId && pcmData.loadIntent === loadIntent
      && pcmData.fromMs <= from && pcmData.toMs >= to) {
      // A seek back into the cached window supersedes its pending successor.
      pendingPcm.current = null;
      return;
    }
    const pending = pendingPcm.current;
    if (pending?.trackId === trackId && pending.loadIntent === loadIntent
      && pending.fromMs <= Math.max(pcmWindow.fromMs, pcmWindow.drawFromMs)
      && pending.toMs >= Math.min(pcmWindow.toMs, pcmWindow.drawToMs)) return;
    const request = { trackId, loadIntent, fromMs: pcmWindow.fromMs, toMs: pcmWindow.toMs };
    pendingPcm.current = request;
    const finish = (bytes?: Uint8Array) => {
      if (pendingPcm.current !== request) return;
      pendingPcm.current = null;
      if (bytes?.length) {
        setPcmData({ ...request, bytes });
      } else if ((committed.current?.revision ?? revision) > revision) {
        // A revision while this read was pending did not start a new read.
        // Retry that revision on a miss, retaining the last good buffer.
        setPcmRetry(retry => retry + 1);
      }
    };
    void getBackend().then(backend => backend.trackPcmWaveform(trackId, request.fromMs, request.toMs, 7_500))
      .then(finish, () => finish());
  }, [trackId, loadIntent, pcmWindow, pcmData, revision, pcmRetry]);

  useEffect(() => {
    let live = true;
    let stop: (() => void) | undefined;
    const stopChanged = subscribeDetailWaveform(trackId, () => setRevision(r => r + 1));
    void (async () => {
      const backend = await getBackend();
      if (!live) return;
      const refetch = (changed: string) => {
        if (changed !== trackId) return;
        forgetDetailWaveform(trackId);
        setRevision((r) => r + 1);
      };
      // An analysis drawing the track for a deck has decoded more of it.
      const stopProgress = backend.onAnalysisProgress(refetch);
      stop = stopProgress;
    })();
    return () => {
      live = false;
      stopChanged();
      stop?.();
    };
  }, [trackId]);

  // A layout effect, so the redraw lands before the frame that shows it. The
  // strip that holds this is slid by a transform written in the parent's own
  // layout effect, and children run first: the two stay in step only because
  // the canvas is already new by the time the slide is written.
  useLayoutEffect(() => {
    const canvas = ref.current;
    if (!canvas) return;
    // Exactly the device pixels the strip covers: this redraws on every size
    // change anyway, and a quantised store squeezed onto the strip resamples
    // every bar differently after each redraw — a flicker while playing (#346).
    const { width: w, height: h } = exactBackingSize(width, height);
    // Assigning either clears the canvas, so only when it actually changed.
    if (canvas.width !== w) canvas.width = w;
    if (canvas.height !== h) canvas.height = h;
    const ctx = canvas.getContext("2d");
    if (!ctx) return;

    if (pcmWindow) {
      const loaded = pcmData?.trackId === trackId && pcmData.loadIntent === loadIntent ? pcmData : null;
      const fromMs = loaded?.fromMs ?? pcmWindow.fromMs;
      const toMs = loaded?.toMs ?? pcmWindow.toMs;
      const duration = Math.max(toMs - fromMs, 1);
      // Always map samples with their own decoded bounds, not the bounds of
      // an in-flight replacement: otherwise transients jump during read-ahead.
      const pcmScale = h / Math.max(height, 1);
      drawPcmWave(ctx, loaded?.bytes ?? new Uint8Array(), w, h, palette, {
        from: (pcmWindow.drawFromMs - fromMs) / duration,
        to: (pcmWindow.drawToMs - fromMs) / duration,
      }, { top: inset.top * pcmScale, bottom: inset.bottom * pcmScale });
      return;
    }
    // A palette or format change commits before the next tag read starts.
    if (!data || data.trackId !== trackId || data.requestedPalette !== palette || data.detail !== detail) {
      ctx.clearRect(0, 0, w, h);
      return;
    }

    // Centred on the playhead and *not* pinned: the head stays in the middle
    // and the track moves under it, so at either end the window hangs off the
    // edge. The overhang is drawn as nothing rather than as a stretched copy
    // of the first bar. Both tags cover the whole track, so a window into one
    // is a slice of its columns rather than a second fetch.
    // The bytes' own palette: the chosen one, or blue for the overview's
    // `PWAV` fallback, whose layout differs.
    const stride = strideOf(data.palette, detail);
    const originMs = data.loadIntent === loadIntent ? data.originMs : 0;
    const timed = detailWaveWindow(progress, span, durationMs, Math.floor(data.bytes.length / stride), originMs);
    const { first, last, x0, width: span_ } = waveSlice(timed.progress, timed.span, data.bytes.length, w, stride);
    // The inset is given in CSS pixels; the canvas is in device pixels.
    const scale = h / Math.max(height, 1);
    ctx.clearRect(0, 0, w, h);
    if (last <= first || span_ < 1) return;
    ctx.save();
    ctx.translate(x0, 0);
    drawWave(ctx, data.bytes.subarray(first, last), span_, h, data.palette, detail, half, {
      top: inset.top * scale,
      bottom: inset.bottom * scale,
    });
    ctx.restore();
  }, [data, pcmData, trackId, loadIntent, revision, progress, span, durationMs, width, height, half, detail, palette, inset.top, inset.bottom, pcmWindow]);

  return <canvas ref={ref} style={{ width: "100%", height: "100%", display: "block" }} />;
});
