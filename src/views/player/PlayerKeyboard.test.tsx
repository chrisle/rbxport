/** @vitest-environment jsdom */
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";

import { createMockBackend } from "@/ipc/backend-mock";
import { __setBackend } from "@/ipc/client";
import type { DeckEvent, RowDto, Tick } from "@/ipc/types";
import { DEFAULT_PREFERENCES } from "@/lib/preferences";
import { PreferencesProvider } from "@/store/usePreferences";
import { Player } from "./Player";

it("lets a focused control consume an arrow before the Player handles it", () => {
  const host = document.body.appendChild(document.createElement("div"));
  const root = createRoot(host);
  const preferences = {
    ...DEFAULT_PREFERENCES,
    keyboard: { ...DEFAULT_PREFERENCES.keyboard, overrides: { quantize: { key: "ArrowLeft" } } },
  };
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("ResizeObserver", class {
    observe() {}
    disconnect() {}
  });
  const canvas = vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
  try {
    act(() => root.render(
      <PreferencesProvider value={{ preferences, update: vi.fn(), reset: vi.fn() }}>
        <Player track={null} />
      </PreferencesProvider>,
    ));
    const button = host.querySelector<HTMLButtonElement>('button[aria-label="Quantize"]')!;
    const before = button.getAttribute("aria-pressed");
    button.focus();
    const pressArrow = () => button.dispatchEvent(
      new KeyboardEvent("keydown", { key: "ArrowLeft", bubbles: true, cancelable: true }),
    );
    button.addEventListener("keydown", (event) => event.preventDefault(), { once: true });
    act(() => { pressArrow(); });
    expect(button.getAttribute("aria-pressed")).toBe(before);
    act(() => { expect(pressArrow()).toBe(false); });
    expect(button.getAttribute("aria-pressed")).toBe(before === "true" ? "false" : "true");
  } finally {
    act(() => root.unmount());
    host.remove();
    canvas.mockRestore();
    vi.unstubAllGlobals();
  }
});

const row: RowDto = {
  id: "10000", title: "Keyboard fixture", trackNo: 1, artist: "", album: "", genre: "", label: "", comment: "",
  bpmX100: 12_000, key: "", durationSec: 40, rating: 0, analysed: 1, dateAdded: "", releaseDate: "",
  hotCues: [], artworkHue: 0, hasArtwork: false,
};
const emptyDeck = {
  frames: 0, totalFrames: 0, generation: 0, playing: false, loaded: false, loadId: 0,
  tempo: 1, masterTempo: false, keyShift: 0, startInFrames: 0,
  loopInFrames: 0, loopOutFrames: 0, looping: false,
};
const emptyTick: Tick = {
  a: emptyDeck, b: emptyDeck, sampleRate: 44_100,
  peakLeft: 0, peakRight: 0, master: 1, reduction: 0, shiftsKey: true,
};
const flush = (update: () => void) => act(() => { update(); return Promise.resolve(); });
const press = (key: string, repeat = false) => window.dispatchEvent(
  new KeyboardEvent("keydown", { key, repeat, bubbles: true, cancelable: true }),
);

it("dispatches track skip once per press, refuses held repeats and an empty deck, and seeks to the start", async () => {
  const backend = createMockBackend({ trackCount: 2 });
  let loadId = 0;
  let onLoad = (_event: DeckEvent) => {};
  const seek = vi.fn(() => Promise.resolve());
  __setBackend({ ...backend, deckState: () => Promise.resolve(emptyTick),
    deckLoad: (_, _track, id) => { loadId = id; return Promise.resolve(); },
    deckSeek: seek,
    onDeckEvent: listener => { onLoad = listener; return () => undefined; },
  });
  const skips = vi.fn<(direction: "previous" | "next", playing: boolean) => void>();
  const preferences = { ...DEFAULT_PREFERENCES, keyboard: {
    ...DEFAULT_PREFERENCES.keyboard, overrides: {
      nextTrack: { key: "n" }, previousTrack: { key: "p" }, returnToStart: { key: "r" },
    },
  } };
  const host = document.body.appendChild(document.createElement("div"));
  const root = createRoot(host);
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} });
  vi.stubGlobal("requestAnimationFrame", () => 1);
  vi.stubGlobal("cancelAnimationFrame", () => undefined);
  const canvas = vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
  try {
    const render = (track: RowDto | null) => flush(() => root.render(
      <PreferencesProvider value={{ preferences, update: vi.fn(), reset: vi.fn() }}>
        <Player track={track} onSkipTrack={skips} />
      </PreferencesProvider>,
    ));
    await render(null);
    await flush(() => { press("n"); press("p"); });
    expect(skips).not.toHaveBeenCalled();
    await render(row);
    await flush(() => onLoad({ deck: "a", loadId, totalFrames: 44_100 * 40, sampleRate: 44_100, message: null }));
    await flush(() => { press("n"); press("n", true); press("p"); press("p", true); });
    expect(skips.mock.calls.map(([direction]) => direction)).toEqual(["next", "previous"]);
    await flush(() => { press("r"); press("r", true); });
    expect(seek).toHaveBeenCalledTimes(1);
    expect(seek).toHaveBeenCalledWith("a", 0);
  } finally {
    await flush(() => root.unmount());
    host.remove(); canvas.mockRestore(); vi.unstubAllGlobals(); __setBackend(null);
  }
});

it("dispatches GRID edits only while the loaded grid is editable", async () => {
  const backend = createMockBackend({ trackCount: 32, writable: true });
  const { viewId } = await backend.openView({ source: { kind: "collection" }, sort: "trackNo", descending: false, query: "" });
  const gridTrack = (await backend.fetchRows(viewId, 0, 32)).find(track => track.analysed !== 0);
  if (!gridTrack) throw new Error("The mock collection needs an analysed track");
  const gridEdit = vi.spyOn(backend.edits, "gridEdit");
  let loadId = 0;
  let onLoad = (_event: DeckEvent) => {};
  __setBackend({ ...backend, deckState: () => Promise.resolve(emptyTick),
    deckLoad: (_, _track, id) => { loadId = id; return Promise.resolve(); },
    onDeckEvent: listener => { onLoad = listener; return () => undefined; },
  });
  const preferences = { ...DEFAULT_PREFERENCES, keyboard: {
    ...DEFAULT_PREFERENCES.keyboard, overrides: { halveBpm: { key: "h" }, doubleBpm: { key: "j" } },
  } };
  const host = document.body.appendChild(document.createElement("div"));
  const root = createRoot(host);
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} });
  vi.stubGlobal("requestAnimationFrame", () => 1);
  vi.stubGlobal("cancelAnimationFrame", () => undefined);
  const canvas = vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
  try {
    const render = (readOnly: boolean) => flush(() => root.render(
      <PreferencesProvider value={{ preferences, update: vi.fn(), reset: vi.fn() }}>
        <Player track={gridTrack} readOnly={readOnly} />
      </PreferencesProvider>,
    ));
    await render(false);
    await flush(() => onLoad({ deck: "a", loadId, totalFrames: 44_100 * 40, sampleRate: 44_100, message: null }));
    await flush(() => { press("h"); press("j"); });
    expect(gridEdit).toHaveBeenCalledTimes(2);
    await act(async () => { await backend.edits.gridLock(gridTrack.id, true); });
    await flush(() => { press("h"); press("j"); });
    expect(gridEdit).toHaveBeenCalledTimes(2);
    await render(true);
    await flush(() => { press("h"); press("j"); });
    expect(gridEdit).toHaveBeenCalledTimes(2);
  } finally {
    await flush(() => root.unmount());
    host.remove(); canvas.mockRestore(); vi.unstubAllGlobals(); __setBackend(null);
  }
});
