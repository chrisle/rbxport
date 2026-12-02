/** @vitest-environment jsdom */
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";

import { createMockBackend } from "@/ipc/backend-mock";
import { __setBackend } from "@/ipc/client";
import type { DeckEvent, RowDto, Tick } from "@/ipc/types";
import { DEFAULT_PREFERENCES } from "@/lib/preferences";
import type { MasterPlayback } from "@/lib/syncMaster";
import { PreferencesProvider } from "@/store/usePreferences";
import { Player } from "./Player";

const rate = 44_100;
const emptyDeck = {
  frames: 0, totalFrames: 0, generation: 0, playing: false, loaded: false, loadId: 0,
  tempo: 1, masterTempo: false, keyShift: 0, startInFrames: 0,
  loopInFrames: 0, loopOutFrames: 0, looping: false,
};
const emptyTick: Tick = {
  a: emptyDeck, b: emptyDeck, sampleRate: rate,
  peakLeft: 0, peakRight: 0, master: 1, reduction: 0, shiftsKey: true,
};
const row: RowDto = {
  id: "10000", title: "CUE fixture", trackNo: 1, artist: "", album: "", genre: "", label: "", comment: "",
  bpmX100: 12_000, key: "", durationSec: 40, rating: 0, analysed: 1, dateAdded: "", releaseDate: "",
  hotCues: [], artworkHue: 0, hasArtwork: false,
};
const done = () => Promise.resolve();
function flush(update: () => void) {
  return act(() => { update(); return done(); });
}

it("scopes held and released CUE to the load and promotes it only with PLAY", async () => {
  const backend = createMockBackend({ trackCount: 4 });
  let loadId = 0;
  let onTick = (_tick: Tick) => {};
  let onLoad = (_event: DeckEvent) => {};
  const enginePlay = vi.fn(done);
  const enginePause = vi.fn(done);
  const onMasterPlayback = vi.fn<(playing: MasterPlayback | null) => void>();
  __setBackend({ ...backend,
    deckState: () => Promise.resolve(emptyTick),
    deckLoad: (_, _track, id) => { loadId = id; return done(); },
    deckPlay: enginePlay,
    deckPause: enginePause,
    deckSeek: done,
    deckTempo: done,
    deckMasterTempo: done,
    deckKeyShift: done,
    trackCues: () => Promise.resolve([]),
    onDeckTick: listener => { onTick = listener; return () => undefined; },
    onDeckEvent: listener => { onLoad = listener; return () => undefined; },
  });
  const host = document.body.appendChild(document.createElement("div"));
  const root = createRoot(host);
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} });
  vi.stubGlobal("requestAnimationFrame", () => 1);
  vi.stubGlobal("cancelAnimationFrame", () => undefined);
  const canvas = vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
  try {
    const render = (loadIntent = 0) => flush(() => root.render(
      <PreferencesProvider value={{ preferences: DEFAULT_PREFERENCES, update: vi.fn(), reset: vi.fn() }}>
        <Player track={row} loadIntent={loadIntent} onMasterPlayback={onMasterPlayback} />
      </PreferencesProvider>,
    ));
    await render();
    expect(loadId).toBeGreaterThan(0);
    await flush(() => onLoad({ deck: "a", loadId, totalFrames: rate * 40, sampleRate: rate, message: null }));
    const ready = { ...emptyDeck, loaded: true, loadId, generation: 3, totalFrames: rate * 40 };
    const running = { ...ready, playing: true, frames: 120 };
    await flush(() => onTick({ ...emptyTick, a: ready }));
    const cue = host.querySelector<HTMLButtonElement>('button[aria-label="Cue"]')!;
    const press = () => cue.dispatchEvent(new MouseEvent("mousedown", { bubbles: true }));
    const release = () => window.dispatchEvent(new MouseEvent("mouseup", { bubbles: true }));

    await flush(press);
    expect(enginePlay).toHaveBeenCalledTimes(1);
    await flush(() => onTick({ ...emptyTick, a: running }));
    expect(onMasterPlayback).toHaveBeenLastCalledWith(null);
    await flush(release);
    await flush(() => onTick({ ...emptyTick, a: running }));
    expect(onMasterPlayback).toHaveBeenLastCalledWith(null);
    await flush(() => onTick({ ...emptyTick, a: ready }));

    await flush(press);
    await flush(() => onTick({ ...emptyTick, a: running }));
    expect(onMasterPlayback).toHaveBeenLastCalledWith(null);
    expect(enginePlay).toHaveBeenCalledTimes(2);
    const play = host.querySelector<HTMLButtonElement>('button[aria-label="Pause"]')!;
    await flush(() => play.click());
    expect(enginePlay).toHaveBeenCalledTimes(2);
    const last = onMasterPlayback.mock.calls.at(-1)?.[0];
    expect(last?.order).toBeGreaterThan(0);
    await flush(release);
    expect(onMasterPlayback.mock.calls.at(-1)?.[0]).toBe(last);

    await flush(() => onTick({ ...emptyTick, a: ready }));
    await flush(press);
    await flush(() => onTick({ ...emptyTick, a: running }));
    expect(onMasterPlayback).toHaveBeenLastCalledWith(null);
    // The same track is explicitly loaded again while the prior CUE is held.
    await render(1);
    expect(loadId).not.toBe(ready.loadId);
    await flush(() => onLoad({ deck: "a", loadId, totalFrames: rate * 40, sampleRate: rate, message: null }));
    const rerun = { ...running, loadId, generation: 6 };
    await flush(() => onTick({ ...emptyTick, a: rerun }));
    expect(onMasterPlayback.mock.calls.at(-1)?.[0]?.order).toBeGreaterThan(last!.order);
    const pauses = enginePause.mock.calls.length;
    await flush(release);
    expect(enginePause).toHaveBeenCalledTimes(pauses);
  } finally {
    await flush(() => root.unmount());
    host.remove();
    canvas.mockRestore();
    vi.unstubAllGlobals();
    __setBackend(null);
  }
});
