/** @vitest-environment jsdom */
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";

import { createMockBackend } from "@/ipc/backend-mock";
import { __setBackend } from "@/ipc/client";
import type { DeckEvent, DeckId, RowDto, Tick } from "@/ipc/types";
import { PITCH_BEND } from "@/lib/pitchBend";
import { DEFAULT_PREFERENCES } from "@/lib/preferences";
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
  id: "10000", title: "Bend fixture", trackNo: 1, artist: "", album: "", genre: "", label: "", comment: "",
  bpmX100: 12_000, key: "", durationSec: 40, rating: 0, analysed: 1, dateAdded: "", releaseDate: "",
  hotCues: [], artworkHue: 0, hasArtwork: false,
};
const done = () => Promise.resolve();
const flush = (update: () => void) => act(() => { update(); return done(); });
const key = (type: "keydown" | "keyup", init: KeyboardEventInit) =>
  flush(() => window.dispatchEvent(new KeyboardEvent(type, { bubbles: true, cancelable: true, ...init })));

async function withDeck(
  deck: DeckId,
  run: (tempo: ReturnType<typeof vi.fn>, playingBpm: ReturnType<typeof vi.fn>) => Promise<void>,
) {
  const backend = createMockBackend({ trackCount: 4 });
  let loadId = 0;
  let onLoad = (_event: DeckEvent) => {};
  let onTick = (_tick: Tick) => {};
  const deckTempo = vi.fn((_deck: DeckId, _tempo: number) => done());
  const playingBpm = vi.fn();
  __setBackend({ ...backend,
    deckState: () => Promise.resolve(emptyTick),
    deckLoad: (_, _track, id) => { loadId = id; return done(); },
    deckPlay: done, deckPause: done, deckSeek: done, deckMasterTempo: done, deckKeyShift: done,
    deckTempo,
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
    await flush(() => root.render(
      <PreferencesProvider value={{ preferences: DEFAULT_PREFERENCES, update: vi.fn(), reset: vi.fn() }}>
        <Player deck={deck} track={row} onPlayingBpm={playingBpm} />
      </PreferencesProvider>,
    ));
    expect(loadId).toBeGreaterThan(0);
    await flush(() => onLoad({ deck, loadId, totalFrames: rate * 40, sampleRate: rate, message: null }));
    const ready = { ...emptyDeck, loaded: true, loadId, generation: 3, totalFrames: rate * 40 };
    await flush(() => onTick({ ...emptyTick, [deck]: ready }));
    deckTempo.mockClear();
    await run(deckTempo, playingBpm);
  } finally {
    await flush(() => root.unmount());
    host.remove();
    canvas.mockRestore();
    vi.unstubAllGlobals();
    __setBackend(null);
  }
}

it("bends Player A's speed while F5 or F4 is held and restores it on release (#622)", async () => {
  await withDeck("a", async (deckTempo, playingBpm) => {
    await key("keydown", { key: "F5", code: "F5" });
    expect(deckTempo).toHaveBeenLastCalledWith("a", 1 + PITCH_BEND);
    // The deck still reports its unbent BPM, so a synced deck does not follow the bend.
    expect(playingBpm).toHaveBeenLastCalledWith(12_000);

    // A held key's auto-repeat does not bend again.
    await key("keydown", { key: "F5", code: "F5", repeat: true });
    expect(deckTempo).toHaveBeenCalledTimes(1);

    await key("keyup", { key: "F5", code: "F5" });
    expect(deckTempo).toHaveBeenLastCalledWith("a", 1);

    await key("keydown", { key: "F4", code: "F4" });
    expect(deckTempo).toHaveBeenLastCalledWith("a", 1 - PITCH_BEND);
    await key("keyup", { key: "F4", code: "F4" });
    expect(deckTempo).toHaveBeenLastCalledWith("a", 1);

    // Player B's keys, shift + F5, are not Player A's.
    deckTempo.mockClear();
    await key("keydown", { key: "F5", code: "F5", shiftKey: true });
    await key("keyup", { key: "F5", code: "F5", shiftKey: true });
    expect(deckTempo).not.toHaveBeenCalled();
  });
});

it("ends Player B's bend when shift is let go before F5 (#622)", async () => {
  await withDeck("b", async (deckTempo) => {
    await key("keydown", { key: "F5", code: "F5", shiftKey: true });
    expect(deckTempo).toHaveBeenLastCalledWith("b", 1 + PITCH_BEND);
    await key("keyup", { key: "Shift", code: "ShiftLeft" });
    expect(deckTempo).toHaveBeenCalledTimes(1);
    await key("keyup", { key: "F5", code: "F5" });
    expect(deckTempo).toHaveBeenLastCalledWith("b", 1);
  });
});
