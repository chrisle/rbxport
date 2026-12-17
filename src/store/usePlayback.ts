/**
 * Playback for the preview player.
 *
 * The audio itself is in Rust — `crates/rbl-deck` — rather than on an
 * `<audio>` element. A media element has no primitive for phase-locked beat
 * sync, key sync or audible drag-scrub, which is what the 2-player view needs;
 * see `docs/pre-release/player-engine.md`.
 *
 * Position does not come back from a command. The engine emits one tick ten
 * times a second carrying both decks' frame counters, and every frame in
 * between is that anchor plus the time since it arrived. Sixty ticks a second
 * would be IPC churn and the interface would still have to interpolate.
 */
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";

import { confirmedLoads } from "./useLoadedTracks";
import { getBackend } from "@/ipc/client";
import type { LoadedTrack, AppErrorDto, Backend, DeckId, Tick } from "@/ipc/types";
import { canPlay } from "@/ipc/audio";
import { extrapolate, follow, NO_ANCHOR, pinned, SNAP_SECONDS, type Anchor } from "@/lib/clock";

let nextPlayOrder = 0;
type TickListener = (tick: Tick, order: number) => void;
const playbackTicks = new WeakMap<Backend, { listeners: Set<TickListener>; stop: () => void }>();

/** Both decks observe one native snapshot together, even if React batches multiple ticks. */
function observePlaybackTicks(backend: Backend, listener: TickListener): () => void {
  const existing = playbackTicks.get(backend);
  const listeners = existing?.listeners ?? new Set<TickListener>();
  listeners.add(listener);
  const stop = existing?.stop ?? backend.onDeckTick(tick => {
    const order = ++nextPlayOrder;
    for (const receive of listeners) receive(tick, order);
  });
  if (!existing) playbackTicks.set(backend, { listeners, stop });
  return () => {
    listeners.delete(listener);
    if (listeners.size === 0) {
      stop();
      playbackTicks.delete(backend);
    }
  };
}

export interface Playback {
  /** True while audio is actually running. */
  playing: boolean;
  /** Start order once the current engine load is audibly playing. */
  confirmedPlayOrder: number | null;
  /** The current request, including while its audio is still loading. */
  currentLoadId: () => number | null;
  /** Give PLAY promotion from CUE its own transport order. */
  promoteCuePlayback: () => void;
  /** Confirmed audio owner, independent of transport state. */
  loadedTrack: LoadedTrack | null;
  /** Requested transport state, including Play preserved while a track opens. */
  wantsPlaying: () => boolean;
  /**
   * Seconds elapsed, as React state — updated on each tick, ten times a
   * second, which is as fine as the readouts get and as often as the waveform
   * is worth redrawing.
   *
   * The playhead does not use this: see `subscribe`.
   */
  position: number;
  /** Seconds total, or 0 before the deck has said. */
  duration: number;
  /** Nothing to play: no track, or a build with no engine behind it. */
  idle: boolean;
  error: string | null;
  toggle: () => void;
  /** Starts temporary playback owned by the current load, or retargets its held cue. */
  startGatePreview: (prepare: () => void) => number | null;
  /** Pauses the matching preview without affecting a replacement load. */
  endGatePreview: (loadId: number) => boolean;
  /**
   * Starts a stopped deck after `delayMs` of silence: quantized play on a
   * synced deck, held for the master's next beat. The engine counts the wait
   * in its own output frames; the playhead here waits the same time.
   */
  playAfter: (delayMs: number) => void;
  seek: (seconds: number) => void;
  /**
   * Moves the head by `seconds` from where the engine has it. A seek worked
   * out from the drawn head lands late by the time the command takes; this
   * does not, so many small moves do not add up to an error.
   */
  moveBy: (seconds: number) => void;
  /** Seek by fraction, for clicking the waveform. */
  seekFraction: (fraction: number) => void;
  /** The deck's loop, as the engine reports it; null for none. */
  loop: DeckLoop | null;
  /** Latest commanded loop, including moves still waiting for an engine tick. */
  currentLoop: () => DeckLoop | null;
  /** Move the engine head by grid beats, mapped when the command arrives. */
  moveByGridBeats: (gridTimesMs: number[], beats: number) => void;
  /** Sets a loop between two points, in seconds, and turns it on. */
  setLoop: (inSeconds: number, outSeconds: number) => void;
  /** Move an active loop and the engine head by grid-derived distances. */
  moveLoop: (inSeconds: number, outSeconds: number, headBySeconds: number,
    gridTimesMs: number[], beats: number) => void;
  /** RELOOP (true) or EXIT (false). */
  setLoopActive: (on: boolean) => void;
  clearLoop: () => void;
  /**
   * Dragging a waveform, with the audio following the pointer.
   *
   * `scrubBegin` starts the deck if it was stopped and remembers that it was,
   * `scrubTo` moves it, and `scrubEnd` puts the transport back the way it was
   * found. Measured on the reference library: seeking sixty times a second
   * while playing leaves 2 % of buffers empty and thirty times a second none
   * at all, so the audio follows a drag without a cache behind it.
   */
  scrubBegin: () => void;
  scrubTo: (seconds: number) => void;
  /**
   * Ends a drag. `snap` can move the landing place: a synced deck lands in
   * phase with the master. It gets where the drag let go, in seconds.
   */
  scrubEnd: (snap?: (seconds: number) => number) => void;
  /**
   * Whether a drag holds the head, or its landing is not yet in the ticks.
   * The phase lock waits for this, so it does not fight the hand.
   */
  isScrubbing: () => boolean;
  /**
   * How fast the deck is playing, as a multiple of the file's own speed.
   *
   * 1 is the track as recorded. What BPM that comes to is the caller's to work
   * out from the track, because the deck does not know the track's.
   */
  tempo: number;
  /** Whether the pitch is held while the speed changes: rekordbox's MT. */
  masterTempo: boolean;
  /** Semitones from the track's own key: the KEY SHIFT buttons. */
  keyShift: number;
  /** Whether this build can shift a key at all (the Rubber Band backend). */
  shiftsKey: boolean;
  setKeyShift: (semitones: number) => void;
  setTempo: (tempo: number) => void;
  /** One step of the tempo control, up or down. */
  nudgeTempo: (direction: number) => void;
  setMasterTempo: (on: boolean) => void;
  /** Where playback is right now, without waiting for a render. */
  positionRef: React.RefObject<number>;
  /**
   * Where playback is at this instant, extrapolated from the last tick
   * rather than read from the last frame: `positionRef` moves with the
   * frame loop, which is up to a frame behind. Sync reads this, because a
   * beat is only a few frames.
   */
  positionNow: () => number;
  /**
   * Every frame while playing, and once on each seek.
   *
   * The playhead is driven from here rather than from `position`: state feeds
   * the whole player subtree, so a faster tick only re-renders it faster. A
   * listener writes a transform straight to its own element instead.
   *
   * Returns its own unsubscribe.
   */
  subscribe: (listener: (seconds: number) => void) => () => void;
}

/** A deck's loop, in seconds. */
export interface DeckLoop {
  inSeconds: number;
  outSeconds: number;
  /** Inside it (RELOOP) or out of it with the range kept (EXIT). */
  active: boolean;
}

/** The preview player is deck A; the 2-player layout adds B. */
const DEFAULT_DECK: DeckId = "a";

/**
 * How long letting go waits for the seek it asked for before trusting ticks
 * again.
 *
 * Ticks arrive every 100 ms and the seek is one command behind them, so the
 * first tick or two after a drag still carries where the read head was
 * mid-drag. The wait normally ends on the tick that agrees with where the drag
 * ended; this is the bound, so a deck that never seeks — unloaded while being
 * dragged — cannot leave the playhead frozen.
 */
const LANDING_MS = 500;

/** What went wrong, in the words of whoever knows. */
const FALLBACK = "This track could not be played.";

/**
 * Which track each deck was last told to hold.
 *
 * Kept outside the hook because the hook does not outlive the deck's view:
 * FULL BROWSER unmounts the player, and 1 PLAYER puts deck B away. The engine
 * keeps playing through both, and a remount used to load the same track
 * again, which stopped it and put the head back at the start. A null is a
 * deck that was told to hold nothing, or whose load failed. The engine does
 * not report which track it holds, which is why this is remembered here
 * rather than asked.
 */
interface HeldLoad {
  trackId: string;
  loadId: number;
  intent: number;
}

const held = new Map<DeckId, HeldLoad | null>();
let nextLoadId = 0;

function allocateLoadId(): number {
  nextLoadId = nextLoadId >= Number.MAX_SAFE_INTEGER ? 1 : nextLoadId + 1;
  return nextLoadId;
}

/**
 * The reason, not a shrug.
 *
 * Every one of these failures arrives carrying why: a command rejects with an
 * `AppError` whose message says whether the file is missing or the audio
 * device would not open, and the deck's own error event carries what the
 * decoder said. Roughly one track in thirty of the reference library sits on a
 * volume that is not mounted, and "This track could not be played" leaves the
 * only useful fact — plug the drive in — on the floor.
 */
export function reasonFrom(error: unknown): string {
  if (typeof error === "object" && error !== null && "message" in error) {
    const message = (error as Partial<AppErrorDto>).message;
    if (typeof message === "string" && message.trim() !== "") return message;
  }
  return FALLBACK;
}

export function usePlayback(trackId: string | null, DECK: DeckId = DEFAULT_DECK, renderPosition = true, loadIntent = 0): Playback {
  const [playing, setPlaying] = useState(false);
  const [confirmedPlayOrder, setConfirmedPlayOrder] = useState<number | null>(null);
  const enginePlaying = useRef(false);
  const [loadedTrack, setLoadedTrack] = useState<LoadedTrack | null>(confirmedLoads.get(DECK) ?? null);
  const publishOwner = useCallback((owner: LoadedTrack | null) => {
    confirmedLoads.set(DECK, owner);
    setLoadedTrack(previous => previous?.[0] === owner?.[0] && previous?.[1] === owner?.[1] ? previous : owner);
  }, [DECK]);
  const [tempo, setTempoState] = useState(1);
  const [masterTempo, setMasterTempoState] = useState(false);
  const [keyShift, setKeyShiftState] = useState(0);
  const [shiftsKey, setShiftsKey] = useState(true);
  const [loop, setLoopState] = useState<DeckLoop | null>(null);
  const [position, setPositionState] = useState(0);
  // The deck opts out: its small time readout subscribes to the frame clock.
  // Other callers retain the tick-driven position API.
  const setPosition = useCallback((seconds: number) => {
    if (renderPosition) setPositionState(seconds);
  }, [renderPosition]);
  const [duration, setDuration] = useState(0);
  const [error, setError] = useState<string | null>(null);

  // The live position, and who wants it every frame.
  const positionRef = useRef(0);
  const listeners = useRef(new Set<(seconds: number) => void>());
  // The last tick, which every frame in between is measured from.
  const anchor = useRef<Anchor>(NO_ANCHOR);
  /** The generation the playhead last snapped to. */
  const shownGeneration = useRef(0);
  /** The selected load, and the one whose audio is actually ready. */
  const selectedLoad = useRef<{ trackId: string | null; intent: number; deck: DeckId } | null>(null);
  // Engine rebuilds follow the committed selection. A concurrent render may
  // suspend or be abandoned without changing the track the user still sees.
  useLayoutEffect(() => {
    const selected = { trackId, intent: loadIntent, deck: DECK };
    selectedLoad.current = selected;
    return () => { if (selectedLoad.current === selected) selectedLoad.current = null; };
  }, [trackId, loadIntent, DECK]);
  const targetLoad = useRef<HeldLoad | null>(held.get(DECK) ?? null);
  const currentLoadId = useCallback(() => targetLoad.current?.loadId ?? null, []);
  const readyLoad = useRef(0);
  const loadPending = useRef(false);
  const applyingLoad = useRef(0);
  /** Transport/settings intent survives a load and an audio-engine rebuild. */
  const desiredPlaying = useRef(false);
  const desiredDelay = useRef<number | null>(null);
  const gatePreviewLoad = useRef<number | null>(null);
  /** A queued start must wait for frames from the deck, not the load event. */
  const awaitingLoadedStart = useRef<number | null>(null);
  /** The fresh load and first authoritative generation of an ordinary ready start. */
  const readyStart = useRef<{ loadId: number; generation: number | null; waiting: boolean } | null>(null);
  const transportVersion = useRef(0);
  const confirmEnginePlaying = useCallback((order: number | null) => {
    const next = order !== null;
    if (enginePlaying.current === next) return;
    enginePlaying.current = next;
    setConfirmedPlayOrder(order);
  }, []);
  const promoteCuePlayback = useCallback(() => {
    if (enginePlaying.current) setConfirmedPlayOrder(++nextPlayOrder);
  }, []);
  const deferredSeek = useRef<number | null>(null);
  const engineTempo = useRef(1);
  // Ticks still describe the audio clock while a new tempo is in flight.
  // Keep the requested tempo for the display and the next load until it lands.
  const tempoIntent = useRef<{ value: number; sent: boolean } | null>(null);
  const desiredMasterTempo = useRef(false);
  const desiredKeyShift = useRef(0);
  const desiredLoop = useRef<DeckLoop | null>(null);
  const pendingLoop = useRef<DeckLoop | null>(null);
  const loopGeneration = useRef(0);
  /** Whether a drag is running, so a move is aimed rather than seeked. */
  const scrubbing = useRef(false);
  /** When a drag let go, until the seek that ends it comes back. */
  const landing = useRef<number | null>(null);
  /** The seek a drag is waiting to send, coalesced to one a frame. */
  const pending = useRef<number | null>(null);
  const flushing = useRef(0);

  const emit = useCallback((seconds: number) => {
    positionRef.current = seconds;
    for (const listener of listeners.current) listener(seconds);
  }, []);

  const subscribe = useCallback((listener: (seconds: number) => void) => {
    listeners.current.add(listener);
    return () => {
      listeners.current.delete(listener);
    };
  }, []);

  const currentLoad = useCallback((request: HeldLoad) => {
    const current = targetLoad.current;
    return current?.loadId === request.loadId && current.trackId === request.trackId;
  }, []);

  /** Applies everything pressed while this load was still opening. */
  const completeLoad = useCallback((request: HeldLoad) => {
    if (!currentLoad(request) || !loadPending.current || readyLoad.current === request.loadId) return;
    readyLoad.current = request.loadId;
    publishOwner([request.trackId, request.loadId]);
    loadPending.current = false;
    applyingLoad.current = request.loadId;
    setError(null);
    void (async () => {
      try {
        const backend = await getBackend();
        if (!currentLoad(request)) return;
        const intent = tempoIntent.current;
        await Promise.all([
          backend.deckTempo(DECK, intent?.value ?? engineTempo.current).then(() => {
            if (intent) intent.sent = true;
          }),
          backend.deckMasterTempo(DECK, desiredMasterTempo.current),
          backend.deckKeyShift(DECK, desiredKeyShift.current),
        ]);
        if (!currentLoad(request)) return;
        const seekTo = deferredSeek.current;
        deferredSeek.current = null;
        if (seekTo !== null) await backend.deckSeek(DECK, seekTo * 1000);
        const wantedLoop = desiredLoop.current;
        if (wantedLoop !== null) {
          await backend.deckSetLoop(DECK, wantedLoop.inSeconds * 1000, wantedLoop.outSeconds * 1000);
          if (!wantedLoop.active) await backend.deckLoopActive(DECK, false);
        }
        if (!currentLoad(request)) return;
        if (desiredPlaying.current) {
          const wait = desiredDelay.current;
          desiredDelay.current = null;
          setPlaying(true);
          awaitingLoadedStart.current = positionRef.current;
          anchor.current = pinned(anchor.current, positionRef.current, performance.now());
          if (wait !== null && wait > 0) await backend.deckPlayAfter(DECK, wait);
          else await backend.deckPlay(DECK);
        } else {
          awaitingLoadedStart.current = null;
          setPlaying(false);
        }
      } catch (failure) {
        if (currentLoad(request)) {
          desiredPlaying.current = false;
          awaitingLoadedStart.current = null;
          setPlaying(false);
          setError(reasonFrom(failure));
        }
      } finally {
        if (applyingLoad.current === request.loadId) applyingLoad.current = 0;
      }
    })();
  }, [currentLoad, DECK, publishOwner]);

  /** Starts a uniquely identified load; stale completions cannot satisfy it. */
  const beginLoad = useCallback((nextTrack: string, restore: boolean) => {
    const selected = selectedLoad.current;
    if (selected === null || selected.deck !== DECK || selected.trackId !== nextTrack) return;
    const previousOwner = confirmedLoads.get(DECK) ?? null;
    const request = { trackId: nextTrack, loadId: allocateLoadId(), intent: selected.intent };
    publishOwner(null);
    confirmEnginePlaying(null);
    if (gatePreviewLoad.current !== null) {
      gatePreviewLoad.current = null;
      desiredPlaying.current = false;
      desiredDelay.current = null;
    }
    targetLoad.current = request;
    held.set(DECK, request);
    readyLoad.current = 0;
    loadPending.current = true;
    applyingLoad.current = 0;
    awaitingLoadedStart.current = null;
    readyStart.current = { loadId: request.loadId, generation: null, waiting: false };
    scrubbing.current = false;
    landing.current = null;
    pending.current = null;
    if (restore) deferredSeek.current = positionRef.current;
    else deferredSeek.current = null;
    const at = restore ? positionRef.current : 0;
    anchor.current = pinned(anchor.current, at, performance.now());
    setPosition(at);
    setPlaying(false);
    setError(null);
    if (!restore) {
      setDuration(0);
      setLoopState(null);
      desiredLoop.current = null;
      pendingLoop.current = null;
      loopGeneration.current = 0;
    }
    emit(at);
    void (async () => {
      try {
        const backend = await getBackend();
        if (currentLoad(request)) await backend.deckLoad(DECK, nextTrack, request.loadId);
      } catch (failure) {
        if (currentLoad(request) && held.get(DECK)?.loadId === request.loadId) {
          held.set(DECK, null);
          publishOwner(confirmedLoads.has(DECK) ? previousOwner : null);
          targetLoad.current = null;
          loadPending.current = false;
          readyStart.current = null;
          desiredPlaying.current = false;
          setPlaying(false);
          setError(reasonFrom(failure));
        }
      }
    })();
  }, [currentLoad, DECK, emit, setPosition, publishOwner, confirmEnginePlaying]);

  /** Takes a tick as the truth about where the deck is. */
  const anchorOn = useCallback(
    (tick: Tick, order = ++nextPlayOrder) => {
      const deck = DECK === "b" ? tick.b : tick.a;
      const target = targetLoad.current;
      if (target !== null && deck.loadId !== undefined && deck.loadId !== target.loadId) return;
      if (deck.generation < loopGeneration.current) return;
      const rate = tick.sampleRate;
      const reportedLoop = rate > 0 && deck.loopOutFrames > deck.loopInFrames
        ? { inSeconds: deck.loopInFrames / rate, outSeconds: deck.loopOutFrames / rate, active: deck.looping }
        : null;
      const pendingRange = pendingLoop.current;
      if (pendingRange !== null) {
        // Ignore the whole tick, including its old head. A second press must
        // calculate both the bounds and head from the first queued move.
        if (reportedLoop === null || Math.abs(reportedLoop.inSeconds - pendingRange.inSeconds) > 1 / rate ||
            Math.abs(reportedLoop.outSeconds - pendingRange.outSeconds) > 1 / rate ||
            reportedLoop.active !== pendingRange.active) return;
        pendingLoop.current = null;
      }
      if (target !== null && loadPending.current) completeLoad(target);
      if (target !== null && applyingLoad.current === target.loadId) return;
      if (target !== null) readyLoad.current = target.loadId;
      if (!deck.loaded || (target === null && deck.loadId !== undefined && confirmedLoads.get(DECK)?.[1] !== deck.loadId)) publishOwner(null);
      else if (target !== null) publishOwner([target.trackId, target.loadId]);
      const now = performance.now();
      // A load completion can precede the first audible output buffer. An
      // older stopped or zero-frame tick cannot override queued Play intent.
      const first = readyStart.current;
      if (first !== null) {
        if (!deck.loaded || first.loadId !== target?.loadId) readyStart.current = null;
        else if (first.generation === null) first.generation = deck.generation;
        else if (first.generation !== deck.generation) readyStart.current = null;
      }
      const start = awaitingLoadedStart.current ?? (readyStart.current?.waiting ? 0 : null);
      if (start !== null && (!deck.playing || rate <= 0 || deck.frames <= start * rate)) {
        anchor.current = pinned({ ...anchor.current, sampleRate: rate }, positionRef.current, now);
        return;
      }
      awaitingLoadedStart.current = null;
      if (deck.frames !== 0 || deck.playing) readyStart.current = null;
      setPlaying(deck.playing);
      desiredPlaying.current = deck.playing;
      if (!scrubbing.current && landing.current === null) {
        const sounding = target !== null && deck.loaded && deck.playing && deck.startInFrames === 0 && !deck.ended;
        confirmEnginePlaying(sounding ? order : null);
      }
      setDuration(rate > 0 ? deck.totalFrames / rate : 0);
      // Follow the engine's display once it reflects this request. The
      // deck's tempo is f32, so compare the requested value at that precision.
      engineTempo.current = deck.tempo > 0 ? deck.tempo : 1;
      const intent = tempoIntent.current;
      if (intent?.sent && Math.fround(intent.value) === Math.fround(engineTempo.current)) tempoIntent.current = null;
      setTempoState(tempoIntent.current?.value ?? engineTempo.current);
      setMasterTempoState(deck.masterTempo);
      desiredMasterTempo.current = deck.masterTempo;
      setKeyShiftState(deck.keyShift);
      desiredKeyShift.current = deck.keyShift;
      setShiftsKey(tick.shiftsKey);
      setLoopState((current) => {
        const next = reportedLoop;
        // Same loop, same object: a tick must not re-render every reader.
        if (
          current === next ||
          (current !== null && next !== null && current.inSeconds === next.inSeconds &&
            current.outSeconds === next.outSeconds && current.active === next.active)
        ) {
          return current;
        }
        desiredLoop.current = next;
        return next;
      });
      // A drag owns the playhead, and the deck's head is not under the
      // pointer: it is rate-limited so the drag stays audible, so it trails a
      // fast hand and rests a block past a still one. Taking it as the anchor
      // jerked the waveform back ten times a second while the hand held
      // steady, and the frame loop then ran it forward again at playback
      // speed. Pinned instead, at whatever the pointer last said.
      const hold = () => {
        anchor.current = pinned({ ...anchor.current, sampleRate: rate }, positionRef.current, now);
        // The drag bumps a generation at each end. Swallowed here, or the
        // playhead would later snap to a head it was deliberately pinned off.
        shownGeneration.current = deck.generation;
      };
      if (scrubbing.current) {
        hold();
        return;
      }
      if (landing.current !== null) {
        // Let go, but the seek that ends the drag is a command behind the
        // ticks, so the next one or two still carry the mid-drag head. What
        // says the seek has landed is the tick agreeing with where the drag
        // ended — not a generation, because the drag bumps one of those at
        // each end and a drag shorter than a tick has both still in flight.
        // A tick that already agrees is taken, because taking it moves
        // nothing.
        const reported = rate > 0 ? deck.frames / rate : 0;
        const waiting =
          Math.abs(reported - positionRef.current) > SNAP_SECONDS &&
          now - landing.current < LANDING_MS;
        if (waiting) {
          hold();
          return;
        }
        landing.current = null;
      }
      anchor.current = {
        frames: deck.frames,
        // A start held for the beat: the engine's frames say how much of the
        // wait is left, and the head stands still for that long from now.
        at: rate > 0 && deck.startInFrames > 0 ? now + (deck.startInFrames / rate) * 1000 : now,
        startsAt: rate > 0 && deck.startInFrames > 0 ? now + (deck.startInFrames / rate) * 1000 : undefined,
        sampleRate: rate,
        playing: deck.playing,
        generation: deck.generation,
        rate: deck.tempo > 0 ? deck.tempo : 1,
      };
      const at = extrapolate(anchor.current, performance.now());
      setPosition(at);
      // A load or a seek moves the playhead deliberately; anything else is
      // drift, and is eased in rather than jumped.
      if (!deck.playing || deck.generation !== shownGeneration.current) {
        shownGeneration.current = deck.generation;
        emit(at);
      }
    },
    [completeLoad, emit, DECK, setPosition, publishOwner, confirmEnginePlaying],
  );

  // The deck reports itself loaded, or says why it could not be.
  useEffect(() => {
    if (!canPlay) return;
    let live = true;
    let stop: (() => void) | undefined;
    void (async () => {
      const backend = await getBackend();
      const unlistenTick = observePlaybackTicks(backend, (tick, order) => {
        if (live) anchorOn(tick, order);
      });
      const unlistenEvent = backend.onDeckEvent((event) => {
        if (!live || event.deck !== DECK) return;
        const target = targetLoad.current;
        if (target === null || event.loadId !== target.loadId) return;
        if (event.message !== null) {
          // A deck that could not open the file holds nothing, so the next
          // mount asks again rather than trusting a load that never landed.
          held.set(DECK, null);
          publishOwner(null);
          targetLoad.current = null;
          loadPending.current = false;
          applyingLoad.current = 0;
          readyStart.current = null;
          desiredPlaying.current = false;
          setPlaying(false);
          confirmEnginePlaying(null);
          setError(event.message.trim() === "" ? FALLBACK : event.message);
          return;
        }
        setError(null);
        if (event.sampleRate > 0) setDuration(event.totalFrames / event.sampleRate);
        completeLoad(target);
      });
      const unlistenReset = backend.onDeckReset?.(() => {
        if (!live) return;
        const selected = selectedLoad.current;
        if (selected === null || selected.deck !== DECK) return;
        publishOwner(null);
        if (selected.trackId !== null) beginLoad(selected.trackId, true);
      }) ?? (() => undefined);
      if (!live) {
        unlistenTick();
        unlistenEvent();
        unlistenReset();
        return;
      }
      stop = () => {
        unlistenTick();
        unlistenEvent();
        unlistenReset();
      };
      // What the deck holds right now, so a reload does not start at zero.
      const requested = targetLoad.current;
      const ready = readyLoad.current;
      const state = await backend.deckState();
      // A newer request or completion outranks this initial snapshot.
      if (!live || targetLoad.current !== requested || readyLoad.current !== ready) return;
      const deck = DECK === "b" ? state.b : state.a;
      const target = targetLoad.current;
      if (target !== null && deck.loadId !== undefined && deck.loadId !== target.loadId && !loadPending.current) {
        beginLoad(target.trackId, true);
      } else {
        anchorOn(state);
      }
    })();
    return () => {
      live = false;
      stop?.();
    };
  }, [anchorOn, beginLoad, completeLoad, DECK, publishOwner, confirmEnginePlaying]);

  // Point the deck at the selected track. Loading does not start playback:
  // choosing a track in the browser should not make noise.
  useEffect(() => {
    if (!canPlay) return;
    // The deck already holds this track: the view was put away and brought
    // back around it, and the engine never stopped. A new explicit load intent
    // still reloads the same file. Asking again on remount would stop it. Where
    // it has got to arrives with `deckState` above, and with the next tick.
    const current = held.get(DECK);
    if ((current?.trackId ?? null) === trackId && (trackId === null || current?.intent === loadIntent)) return;
    if (trackId !== null) {
      // PLAY/PAUSE belongs to the deck, not to the file. Loading another
      // track while PLAY is engaged starts that track as soon as it is ready;
      // loading on a stopped deck leaves it cued.
      desiredDelay.current = null;
      beginLoad(trackId, false);
      return;
    }
    held.set(DECK, null);
    publishOwner(null);
    targetLoad.current = null;
    readyLoad.current = 0;
    loadPending.current = false;
    applyingLoad.current = 0;
    desiredPlaying.current = false;
    gatePreviewLoad.current = null;
    awaitingLoadedStart.current = null;
    readyStart.current = null;
    desiredDelay.current = null;
    deferredSeek.current = null;
    desiredLoop.current = null;
    pendingLoop.current = null;
    loopGeneration.current = 0;
    anchor.current = NO_ANCHOR;
    setPosition(0);
    setDuration(0);
    setPlaying(false);
    confirmEnginePlaying(null);
    setLoopState(null);
    setError(null);
    emit(0);
    void getBackend().then((backend) => backend.deckUnload(DECK)).catch((failure) => setError(reasonFrom(failure)));
  }, [trackId, loadIntent, beginLoad, emit, DECK, setPosition, publishOwner, confirmEnginePlaying]);

  // One frame loop for the whole player, running only while audio is, so an
  // idle window schedules nothing.
  useEffect(() => {
    if (!playing) return;
    let frame = 0;
    let last = performance.now();
    const tick = () => {
      frame = requestAnimationFrame(tick);
      const now = performance.now();
      const target = extrapolate(anchor.current, now);
      // Ordinary tick arrivals must not reset this frame's elapsed motion.
      // Only a scheduled start or a pinned scrub head pauses that motion.
      const advance = anchor.current.playing
        ? Math.max(0, now - Math.max(last, anchor.current.startsAt ?? last)) * anchor.current.rate / 1000
        : 0;
      const next = follow(positionRef.current, target, now - last, advance);
      last = now;
      emit(next);
    };
    frame = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(frame);
  }, [playing, emit]);

  const wantsPlaying = useCallback(() => desiredPlaying.current, []);
  const idle = !canPlay || trackId === null;
  const isLoaded = useCallback(() => {
    const target = targetLoad.current;
    return target !== null && readyLoad.current === target.loadId;
  }, []);
  const isReady = useCallback(() => {
    return isLoaded() && applyingLoad.current === 0;
  }, [isLoaded]);

  const requestTransport = useCallback((wanted: boolean) => {
    if (idle) return;
    desiredPlaying.current = wanted;
    if (!wanted) {
      awaitingLoadedStart.current = null;
      readyStart.current = null;
    }
    desiredDelay.current = null;
    const version = ++transportVersion.current;
    const request = targetLoad.current;
    // The button follows at once rather than on the next tick, which is up to
    // a tenth of a second away.
    if (!isReady()) {
      // Keep the transport intent visible (and cancellable by CUE release),
      // while the pinned anchor prevents the playhead from running early.
      setPlaying(wanted);
      anchor.current = pinned(anchor.current, positionRef.current, performance.now());
      return;
    }
    setPlaying(wanted);
    if (wanted && readyStart.current !== null && positionRef.current === 0 &&
        anchor.current.frames === 0 && !desiredLoop.current?.active) {
      readyStart.current.waiting = true;
    }
    // Preserve the interpolated head when toggling between native ticks. A
    // new timestamp around the old frame counter would rewind it on resume.
    // An ordinary transport press cancels any previously scheduled start.
    anchor.current = { ...pinned(anchor.current, positionRef.current, performance.now()), playing: wanted && !readyStart.current?.waiting, startsAt: undefined };
    void (async () => {
      try {
        const backend = await getBackend();
        if (version !== transportVersion.current || request !== targetLoad.current || !isReady()) return;
        if (wanted) await backend.deckPlay(DECK);
        else await backend.deckPause(DECK);
      } catch (failure) {
        if (version !== transportVersion.current || request !== targetLoad.current) return;
        desiredPlaying.current = false;
        readyStart.current = null;
        setPlaying(false);
        setError(reasonFrom(failure));
      }
    })();
  }, [idle, isReady, DECK]);

  const toggle = useCallback(() => {
    // While a load is pending a second press cancels any queued play.
    requestTransport(isReady() ? !playing : !desiredPlaying.current);
  }, [requestTransport, isReady, playing]);

  const startGatePreview = useCallback((prepare: () => void) => {
    const load = currentLoadId();
    if (idle || load === null || (desiredPlaying.current && gatePreviewLoad.current !== load)) return null;
    gatePreviewLoad.current = load;
    prepare();
    if (!desiredPlaying.current) requestTransport(true);
    return load;
  }, [currentLoadId, idle, requestTransport]);

  const endGatePreview = useCallback((load: number) => {
    if (load !== gatePreviewLoad.current) return false;
    gatePreviewLoad.current = null;
    if (currentLoadId() !== load) return false;
    requestTransport(false);
    return true;
  }, [currentLoadId, requestTransport]);

  const playAfter = useCallback(
    (delayMs: number) => {
      if (idle || playing) return;
      readyStart.current = null;
      const wait = Number.isFinite(delayMs) ? Math.max(0, delayMs) : 0;
      desiredPlaying.current = true;
      desiredDelay.current = wait;
      const version = ++transportVersion.current;
      const request = targetLoad.current;
      if (!isReady()) {
        setPlaying(true);
        anchor.current = pinned(anchor.current, positionRef.current, performance.now());
        return;
      }
      setPlaying(true);
      // Anchored in the future: `extrapolate` holds the head still until then.
      const startsAt = performance.now() + wait;
      anchor.current = { ...anchor.current, playing: true, at: startsAt, startsAt };
      void (async () => {
        try {
          const backend = await getBackend();
          if (version !== transportVersion.current || request !== targetLoad.current || !isReady()) return;
          await backend.deckPlayAfter(DECK, wait);
        } catch (failure) {
          if (version !== transportVersion.current || request !== targetLoad.current) return;
          desiredPlaying.current = false;
          setPlaying(false);
          setError(reasonFrom(failure));
        }
      })();
    },
    [idle, isReady, playing, DECK],
  );

  const seek = useCallback(
    (seconds: number) => {
      if (idle || !Number.isFinite(seconds)) return;
      readyStart.current = null;
      const at = Math.max(-5, seconds);
      // Locally first: the head must move under the pointer, not a tick later.
      anchor.current = {
        ...anchor.current,
        frames: anchor.current.sampleRate > 0 ? at * anchor.current.sampleRate : 0,
        at: performance.now(),
      };
      setPosition(at);
      emit(at);
      if (!isLoaded()) {
        deferredSeek.current = at;
        return;
      }
      void (async () => {
        try {
          const backend = await getBackend();
          // Not rounded: a whole millisecond is 44 frames at 44.1 kHz and
          // 96 at 96, and a cue point is a place in the music rather
          // than a rounded one.
          await backend.deckSeek(DECK, at * 1000);
        } catch (failure) {
          setError(reasonFrom(failure));
        }
      })();
    },
    [idle, emit, isLoaded, DECK, setPosition],
  );

  const moveBy = useCallback(
    (seconds: number) => {
      if (idle || !Number.isFinite(seconds) || !isLoaded()) return;
      readyStart.current = null;
      anchor.current = {
        ...anchor.current,
        frames: anchor.current.frames + seconds * anchor.current.sampleRate,
      };
      void (async () => {
        try {
          await (await getBackend()).deckMove(DECK, seconds * 1000);
        } catch (failure) {
          setError(reasonFrom(failure));
        }
      })();
    },
    [idle, isLoaded, DECK],
  );
  const moveByGridBeats = useCallback((gridTimesMs: number[], beats: number) => {
    if (idle || !isLoaded() || gridTimesMs.length < 2 || !Number.isFinite(beats)) return;
    readyStart.current = null;
    void (async () => {
      try {
        await (await getBackend()).deckMoveGrid(DECK, gridTimesMs, beats);
      } catch (failure) {
        setError(reasonFrom(failure));
      }
    })();
  }, [idle, isLoaded, DECK]);

  /**
   * Audio follows the pointer while a waveform is dragged.
   *
   * The engine does the work — see `crates/rbl-deck/src/scrub.rs`. It reads a
   * decoded window at the drag's own rate, so the pitch follows the hand and
   * pulling backwards plays backwards, which is what a record does. The
   * transport is not touched: a drag sounds whether or not the deck was
   * playing, and letting go leaves it as it was found.
   */
  const scrubBegin = useCallback(() => {
    if (idle || scrubbing.current || !isReady()) return;
    readyStart.current = null;
    scrubbing.current = true;
    landing.current = null;
    // The head stops running the moment it is grabbed. A playing deck keeps
    // its transport — the drag is not a pause — but what is drawn is the hand,
    // and the hand has not moved yet.
    anchor.current = pinned(anchor.current, positionRef.current, performance.now());
    void (async () => {
      try {
        const backend = await getBackend();
        await backend.deckScrubBegin(DECK);
      } catch (failure) {
        setError(reasonFrom(failure));
      }
    })();
  }, [idle, isReady, DECK]);

  /**
   * Where the drag is now.
   *
   * The playhead and the waveform move on the spot; the message behind them is
   * coalesced to one a frame, because a trackpad emits pointer moves faster
   * than the screen refreshes and the engine only needs the latest.
   */
  const scrubTo = useCallback(
    (seconds: number) => {
      if (idle || !Number.isFinite(seconds)) return;
      // A click on the overview while the track is still opening is where it
      // should start: a seek, kept until the load is ready as a cue's is.
      // Dropped, the head stayed at the top and PLAY started it from there.
      if (!isReady()) {
        seek(seconds);
        return;
      }
      const at = Math.max(seconds, -5);
      // Pinned, not merely moved: a drag on a playing deck must not carry on
      // running forward between pointer moves, which is what made a steady
      // hand look like a shaking one.
      anchor.current = pinned(anchor.current, at, performance.now());
      setPosition(at);
      emit(at);
      pending.current = at;
      if (flushing.current) return;
      flushing.current = requestAnimationFrame(() => {
        flushing.current = 0;
        const target = pending.current;
        pending.current = null;
        if (target === null) return;
        void (async () => {
          try {
            const backend = await getBackend();
            // Not rounded: the engine works the head's speed out from how far
            // this moved since the last one, and a whole millisecond is 44
            // frames — enough to quantise a slow drag's speed into a stall and
            // a lurch.
            if (scrubbing.current) await backend.deckScrubTo(DECK, target * 1000);
            else await backend.deckSeek(DECK, target * 1000);
          } catch (failure) {
            setError(reasonFrom(failure));
          }
        })();
      });
    },
    [idle, emit, isReady, seek, DECK, setPosition],
  );

  /** Lets go. The playhead stays where the drag left it. */
  /**
   * One press of the tempo control, as a fraction of the file's speed.
   *
   * A tenth of a percent, which is what a CDJ's ± buttons move by on the
   * finest setting: it is the step somebody uses to hold a beat, and a coarser
   * one would be a control for changing key rather than for mixing.
   */
  const TEMPO_STEP = 0.001;

  const setTempo = useCallback(
    (next: number) => {
      if (idle || !Number.isFinite(next)) return;
      const safe = Math.min(Math.max(next, 0.5), 2);
      const intent = { value: safe, sent: false };
      tempoIntent.current = intent;
      // Shown at once rather than on the next tick: a fader that answers a
      // tenth of a second later is a fader people press twice.
      setTempoState(safe);
      const request = targetLoad.current;
      if (request === null || !isLoaded()) return;
      void (async () => {
        try {
          const backend = await getBackend();
          if (tempoIntent.current !== intent || !currentLoad(request)) return;
          await backend.deckTempo(DECK, safe);
          intent.sent = true;
        } catch (failure) {
          if (tempoIntent.current !== intent || !currentLoad(request)) return;
          tempoIntent.current = null;
          setTempoState(engineTempo.current);
          setError(reasonFrom(failure));
        }
      })();
    },
    [idle, isLoaded, currentLoad, DECK],
  );

  const nudgeTempo = useCallback(
    (direction: number) => setTempo(tempo + TEMPO_STEP * Math.sign(direction)),
    [setTempo, tempo],
  );

  const setKeyShift = useCallback(
    (semitones: number) => {
      if (idle || !Number.isFinite(semitones)) return;
      const safe = Math.max(-12, Math.min(12, Math.round(semitones)));
      desiredKeyShift.current = safe;
      setKeyShiftState(safe);
      if (!isLoaded()) return;
      void (async () => {
        try {
          const backend = await getBackend();
          await backend.deckKeyShift(DECK, safe);
        } catch (failure) {
          setError(reasonFrom(failure));
        }
      })();
    },
    [idle, isLoaded, DECK],
  );

  const setMasterTempo = useCallback(
    (on: boolean) => {
      if (idle) return;
      desiredMasterTempo.current = on;
      setMasterTempoState(on);
      if (!isLoaded()) return;
      void (async () => {
        try {
          const backend = await getBackend();
          await backend.deckMasterTempo(DECK, on);
        } catch (failure) {
          setError(reasonFrom(failure));
        }
      })();
    },
    [idle, isLoaded, DECK],
  );

  const scrubEnd = useCallback((snap?: (seconds: number) => number) => {
    if (!scrubbing.current) return;
    scrubbing.current = false;
    // Still pinned: the seek is a command behind the ticks, so the next one or
    // two still carry where the head was mid-drag. See `LANDING_MS`.
    landing.current = performance.now();
    // Where the drag last aimed has to reach the deck before the drag ends,
    // because that is what the deck lands on. A click is over well inside one
    // frame, so the rAF that coalesces moves would still be holding the only
    // position anybody asked for when the end arrived, and the press would
    // land back where it started.
    if (flushing.current) {
      cancelAnimationFrame(flushing.current);
      flushing.current = 0;
    }
    let target = pending.current;
    pending.current = null;
    if (snap) {
      const at = target ?? positionRef.current;
      const snapped = snap(at);
      if (Number.isFinite(snapped) && Math.abs(snapped - at) > 0.001) {
        target = Math.max(snapped, -5);
        anchor.current = pinned(anchor.current, target, performance.now());
        setPosition(target);
        emit(target);
      }
    }
    void (async () => {
      try {
        const backend = await getBackend();
        if (target !== null) await backend.deckScrubTo(DECK, Math.round(target * 1000));
        await backend.deckScrubEnd(DECK);
      } catch (failure) {
        setError(reasonFrom(failure));
      }
    })();
  }, [DECK, emit, setPosition]);

  // A drag that is still pending when the player goes away must not fire.
  useEffect(
    () => () => {
      if (flushing.current) cancelAnimationFrame(flushing.current);
    },
    [],
  );

  const seekFraction = useCallback(
    (fraction: number) => {
      if (duration <= 0) return;
      seek(Math.min(Math.max(fraction, 0), 1) * duration);
    },
    [duration, seek],
  );

  const isScrubbing = useCallback(() => scrubbing.current || landing.current !== null, []);
  const currentLoop = useCallback(() => desiredLoop.current, []);

  const positionNow = useCallback(
    () => (anchor.current.playing ? extrapolate(anchor.current, performance.now()) : positionRef.current),
    [],
  );

  // The loop is the engine's: shown from the tick, so what is drawn is what
  // sounds. A failure is reported as a deck error, like a seek's.
  const loopQueue = useRef<Promise<void>>(Promise.resolve());
  const loopCall = useCallback(
    (call: (backend: Backend) => Promise<void>) => {
      if (idle || !isLoaded()) return;
      loopQueue.current = loopQueue.current.then(async () => {
        await call(await getBackend());
      }).catch((failure: unknown) => {
        setError(failure instanceof Error ? failure.message : FALLBACK);
      });
    },
    [idle, isLoaded],
  );
  const setLoop = useCallback(
    (inSeconds: number, outSeconds: number) => {
      if (!Number.isFinite(inSeconds) || !Number.isFinite(outSeconds) || outSeconds <= inSeconds) return;
      readyStart.current = null;
      const next = { inSeconds: Math.max(0, inSeconds), outSeconds, active: true };
      desiredLoop.current = next;
      pendingLoop.current = next;
      setLoopState(next);
      loopCall((b) => b.deckSetLoop(DECK, next.inSeconds * 1000, next.outSeconds * 1000));
    },
    [loopCall, DECK],
  );
  const moveLoop = useCallback((inSeconds: number, outSeconds: number, headBySeconds: number,
    gridTimesMs: number[], beats: number) => {
    if (idle || !isLoaded() || !desiredLoop.current?.active ||
        !Number.isFinite(inSeconds) || !Number.isFinite(outSeconds) ||
        !Number.isFinite(headBySeconds) || inSeconds < 0 || outSeconds <= inSeconds) return;
    const next = { inSeconds, outSeconds, active: true };
    desiredLoop.current = next;
    pendingLoop.current = next;
    setLoopState(next);
    const at = positionNow() + headBySeconds;
    anchor.current = pinned(anchor.current, at, performance.now());
    setPosition(at);
    emit(at);
    // Rapid presses and the loop's initial set must reach the engine in order.
    loopCall(async (b) => {
      await b.deckMoveLoop(DECK, inSeconds * 1000, outSeconds * 1000,
        headBySeconds * 1000, gridTimesMs, beats);
      const snapshot = await b.deckState();
      // A later press owns the desired range. Only the latest command may
      // reconcile it, including when the engine rejected an out-of-track move.
      if (pendingLoop.current !== next) return;
      pendingLoop.current = null;
      loopGeneration.current = (DECK === "b" ? snapshot.b : snapshot.a).generation;
      anchorOn(snapshot);
    });
  }, [idle, isLoaded, positionNow, emit, loopCall, DECK, setPosition, anchorOn]);
  const setLoopActive = useCallback((on: boolean) => {
    readyStart.current = null;
    if (desiredLoop.current !== null) {
      desiredLoop.current = { ...desiredLoop.current, active: on };
      pendingLoop.current = desiredLoop.current;
      setLoopState(desiredLoop.current);
    }
    loopCall((b) => b.deckLoopActive(DECK, on));
  }, [loopCall, DECK]);
  const clearLoop = useCallback(() => {
    desiredLoop.current = null;
    pendingLoop.current = null;
    setLoopState(null);
    loopCall((b) => b.deckClearLoop(DECK));
  }, [loopCall, DECK]);

  return useMemo(() => ({
    playing, confirmedPlayOrder, currentLoadId, promoteCuePlayback, loadedTrack, wantsPlaying, position, duration, idle, error, toggle, playAfter, seek, moveBy, moveByGridBeats, seekFraction,
    startGatePreview, endGatePreview, scrubBegin, scrubTo, scrubEnd, isScrubbing, positionRef, positionNow, subscribe,
    tempo, masterTempo, keyShift, shiftsKey, setKeyShift, setTempo, nudgeTempo, setMasterTempo,
    loop, currentLoop, setLoop, moveLoop, setLoopActive, clearLoop,
  }), [playing, confirmedPlayOrder, currentLoadId, promoteCuePlayback, loadedTrack, wantsPlaying, position, duration, idle, error, toggle, playAfter, seek, moveBy, moveByGridBeats, seekFraction,
    startGatePreview, endGatePreview, scrubBegin, scrubTo, scrubEnd, isScrubbing, positionNow, subscribe, tempo, masterTempo, keyShift, shiftsKey,
    setKeyShift, setTempo, nudgeTempo, setMasterTempo, loop, currentLoop, setLoop, moveLoop, setLoopActive, clearLoop]);
}
