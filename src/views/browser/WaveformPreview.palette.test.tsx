/** @vitest-environment jsdom */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { Backend, RowDto, ViewSpec, WaveformKind } from "@/ipc/types";

let root: Root;
let host: HTMLDivElement;
let drawn: number | null;
let drawnHeight: number | null;
let letters: string[];
let memoryTriangles: Array<Array<[number, number]>>;
let hotBadges: Array<[number, number, number, number]>;
let renderedHeights: number[];
let showHeights: (heights: readonly number[]) => void;
interface MarkerFixture {
  device?: boolean;
  enabled?: boolean;
  duration?: number;
  memoryPositions?: readonly number[];
  startupCache?: boolean;
}
let showMarkers: (id: string, letter: string, fixture?: MarkerFixture) => void;
let changed: (id: string) => void;
let show: (
  palette: "3band" | "blue", id?: string, height?: number, startupCache?: boolean,
) => void;
let resetBackend: () => void;
const read = vi.fn<(id: string, kind: WaveformKind) => Promise<Uint8Array>>();
const drain = () => act(async () => { await vi.advanceTimersByTimeAsync(100); });
function deferred() {
  let resolve!: (data: Uint8Array) => void;
  let reject!: (error: Error) => void;
  const promise = new Promise<Uint8Array>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}
beforeEach(async () => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  vi.useFakeTimers(); vi.resetModules();
  drawn = null;
  drawnHeight = null;
  letters = [];
  memoryTriangles = [];
  hotBadges = [];
  let path: Array<[number, number]> = [];
  renderedHeights = [];
  read.mockReset().mockImplementation((_id, kind) => Promise.resolve(new Uint8Array([kind === "bands" ? 11 : 22])));
  const bitmaps = new WeakMap<HTMLCanvasElement, number>();
  const heights = new WeakMap<HTMLCanvasElement, number>();
  vi.doMock("@/canvas", async importOriginal => ({
    ...await importOriginal<typeof import("@/canvas")>(),
    renderPreview: (bytes: Uint8Array, width: number, height: number) => {
      const bitmap = document.createElement("canvas"); bitmaps.set(bitmap, bytes[0]!);
      heights.set(bitmap, height);
      renderedHeights.push(height);
      return Promise.resolve({ bitmap, width, height });
    },
  }));
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue({
    clearRect: () => {
      drawn = null;
      letters = [];
      memoryTriangles = [];
      hotBadges = [];
    },
    drawImage: (bitmap: HTMLCanvasElement) => {
      drawn = bitmaps.get(bitmap)!;
      drawnHeight = heights.get(bitmap)!;
    },
    fillRect: (x: number, y: number, w: number, h: number) => { hotBadges.push([x, y, w, h]); },
    fillText: (letter: string) => { letters.push(letter); },
    beginPath: () => { path = []; },
    moveTo: (x: number, y: number) => { path.push([x, y]); },
    lineTo: (x: number, y: number) => { path.push([x, y]); },
    closePath: vi.fn(),
    fill: () => { memoryTriangles.push(path); },
  } as unknown as CanvasRenderingContext2D);
  const { __setBackend } = await import("@/ipc/client");
  __setBackend({ trackWaveform: read, onAnalysisChanged: (listener: (id: string) => void) => { changed = listener; return () => {}; } } as unknown as Backend);
  resetBackend = () => __setBackend(null);
  const { WaveformPreview } = await import("./WaveformPreview");
  const { PreferencesProvider } = await import("@/store/usePreferences");
  const { DEFAULT_PREFERENCES } = await import("@/lib/preferences");
  host = document.createElement("div"); root = createRoot(host);
  show = (waveformColor, id = "palette-fixture", height = 20, startupCache = false) => act(() => root.render(
    <PreferencesProvider value={{ preferences: { ...DEFAULT_PREFERENCES, view: { ...DEFAULT_PREFERENCES.view, waveformColor } }, update: vi.fn(), reset: vi.fn() }}>
      <WaveformPreview trackId={id} width={120} height={height} hotCues={[]} durationSec={300} startupCache={startupCache} />
    </PreferencesProvider>,
  ));
  showHeights = sizes => act(() => root.render(
    <PreferencesProvider value={{ preferences: DEFAULT_PREFERENCES, update: vi.fn(), reset: vi.fn() }}>
      {sizes.map((height, i) => <WaveformPreview key={i} trackId="same-source" width={120} height={height} hotCues={[]} durationSec={300} />)}
    </PreferencesProvider>,
  ));
  showMarkers = (id, letter, {
    device = true, enabled = true, duration = 300,
    memoryPositions = [4_000], startupCache = false,
  } = {}) => act(() => root.render(
    <PreferencesProvider value={{ preferences: { ...DEFAULT_PREFERENCES,
      view: { ...DEFAULT_PREFERENCES.view, waveformColor: "rgb" } }, update: vi.fn(), reset: vi.fn() }}>
      <WaveformPreview trackId={id} width={120} height={20} device={device} durationSec={duration} startupCache={startupCache}
        hotCues={enabled ? [[letter, 3_000, null]] : []} memoryCues={enabled ? memoryPositions : []} />
    </PreferencesProvider>,
  ));
});
afterEach(() => {
  act(() => root.unmount()); resetBackend(); vi.doUnmock("@/canvas"); vi.restoreAllMocks(); vi.unstubAllGlobals(); vi.useRealTimers();
});

it.each(["empty", "rejected"] as const)("clears the previous palette while its replacement waits and after %s", async result => {
  show("3band"); await drain(); expect(drawn).toBe(11);
  const pending = deferred(); read.mockReturnValueOnce(pending.promise);
  show("blue"); expect(drawn).toBeNull(); await drain();
  if (result === "empty") pending.resolve(new Uint8Array());
  else pending.reject(new Error("missing selected tag"));
  await drain(); expect(drawn).toBeNull();
});

it.each([false, true])("an old palette result cannot erase or redraw the current palette (empty=%s)", async empty => {
  const old = deferred(); read.mockReturnValueOnce(old.promise);
  show("3band"); await drain();
  show("blue"); await drain(); expect(drawn).toBe(22);
  old.resolve(empty ? new Uint8Array() : new Uint8Array([11])); await drain();
  expect(drawn).toBe(22);
});

it.each(["empty", "rejected"] as const)("draws device cue markers without a bitmap after an RGB preview is %s", async result => {
  show("3band", "device-track"); await drain(); expect(drawn).toBe(11);
  const pending = deferred(); read.mockReturnValueOnce(pending.promise);
  showMarkers("device-track", "A"); expect(drawn).toBeNull(); await drain();
  expect(read).toHaveBeenLastCalledWith("device-track", "colour");
  if (result === "empty") pending.resolve(new Uint8Array());
  else pending.reject(new Error("missing RGB preview"));
  await drain();
  expect(drawn).toBeNull();
  expect(letters).toEqual(["A"]);
  expect(memoryTriangles.length).toBe(1);
});

it("preserves only the current device row's markers and respects the preference and duration", async () => {
  const pending = deferred(); read.mockReturnValueOnce(pending.promise);
  showMarkers("first-device", "A"); await drain();
  expect(letters).toEqual(["A"]);
  read.mockResolvedValueOnce(new Uint8Array());
  showMarkers("next-device", "B");
  expect(letters).toEqual(["B"]);
  await drain();
  pending.resolve(new Uint8Array()); await drain();
  expect(letters).toEqual(["B"]);
  expect(memoryTriangles.length).toBe(1);

  read.mockResolvedValueOnce(new Uint8Array());
  showMarkers("next-device", "B", { enabled: false }); await drain();
  expect(letters).toEqual([]);
  expect(memoryTriangles.length).toBe(0);

  for (const [id, fixture] of [["collection", { device: false }], ["unknown-length", { duration: 0 }],
    ["restored-device", { startupCache: true }]] as const) {
    read.mockResolvedValueOnce(new Uint8Array());
    showMarkers(id, "C", fixture); await drain();
    expect(letters).toEqual([]);
    expect(memoryTriangles.length).toBe(0);
  }
});

it("puts a fractional USB memory cue inside the preview edge", async () => {
  read.mockResolvedValueOnce(new Uint8Array());
  showMarkers("fractional-usb", "A", { duration: 4, memoryPositions: [4_250] });
  await drain();
  expect(drawn).toBeNull();
  expect(memoryTriangles).toEqual([[[114, 0], [120, 0], [117, 4]]]);
});

it("rejects the next full second and keeps the collection duration bound", async () => {
  read.mockResolvedValueOnce(new Uint8Array());
  showMarkers("next-full-usb-second", "A", { duration: 4, memoryPositions: [5_000] });
  await drain();
  expect(letters).toEqual(["A"]);
  expect(memoryTriangles).toEqual([]);

  showMarkers("fractional-collection", "A", { device: false, duration: 4, memoryPositions: [4_250] });
  await drain();
  expect(drawn).not.toBeNull();
  expect(memoryTriangles).toEqual([]);
});

it.each([["deviceLibrary", 1], ["oneLibrary", 2]] as const)(
  "keeps both markers visible through the normal %s playlist preview", async (format, dpr) => {
    const { createMockBackend } = await import("@/ipc/backend-mock");
    const { __setBackend } = await import("@/ipc/client");
    const { PreferencesProvider } = await import("@/store/usePreferences");
    const { DEFAULT_PREFERENCES } = await import("@/lib/preferences");
    const { TrackTable } = await import("./TrackTable");
    const source = { path: "/generated-stick", format, trackId: 42 };
    const spec: ViewSpec = { source: { kind: "device", path: source.path, format, playlist: "18" },
      sort: "trackNo", descending: false, query: "" };
    const row: RowDto = {
      id: "file:/generated-stick/short.wav", trackNo: 1, title: "Fractional cue fixture",
      artist: "", album: "", genre: "", label: "", key: "", comment: "", bpmX100: 0,
      durationSec: 4, rating: 0, analysed: 1, dateAdded: "", releaseDate: "", artworkHue: 0,
      hasArtwork: false, hotCues: [["A", 3_950, null]], memoryCues: [4_250], deviceSource: source,
    };
    const openView = vi.fn(() => Promise.resolve({ viewId: 42, len: 1, gen: 1 }));
    const fetchRows = vi.fn(() => Promise.resolve([row]));
    __setBackend({ ...createMockBackend({ trackCount: 1, latencyMs: 0 }), openView, fetchRows, trackWaveform: read });
    vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockReturnValue(600);
    vi.spyOn(HTMLElement.prototype, "offsetWidth", "get").mockReturnValue(1200);
    vi.stubGlobal("devicePixelRatio", dpr);
    read.mockResolvedValue(new Uint8Array());
    const noop = () => {};
    act(() => root.render(
      <PreferencesProvider value={{ preferences: { ...DEFAULT_PREFERENCES, view: { ...DEFAULT_PREFERENCES.view,
        waveformColor: "rgb", browseLineSpace: 0, previewCueMarkers: true } }, update: noop, reset: noop }}>
        <TrackTable spec={spec} onSortChange={noop} title="USB playlist" query="" onQueryChange={noop}
          columns={[{ key: "preview", label: "Preview", width: 126, sortable: false }]}
          onColumnMove={noop} onColumnResize={noop} onColumnToggle={noop} onColumnAutoSize={noop}
          onColumnAutoSizeAll={noop} libraryGeneration={0} />
      </PreferencesProvider>,
    ));
    await drain(); await drain(); await drain();
    expect(openView).toHaveBeenCalledWith(spec);
    expect(fetchRows).toHaveBeenCalled();
    expect(host.querySelector<HTMLCanvasElement>("[data-preview-wave]")?.height).toBe(12 * dpr);
    expect(drawn).toBeNull();
    expect(letters).toEqual(["A"]);
    expect(hotBadges).toEqual([[113 * dpr, 0, 7 * dpr, 7 * dpr]]);
    expect(memoryTriangles).toEqual([[[114 * dpr, 7 * dpr], [120 * dpr, 7 * dpr], [117 * dpr, 11 * dpr]]]);
  },
);

it("replaces and clears marker-only pixels before a same-key waveform read settles", async () => {
  const pending = deferred(); read.mockReturnValueOnce(pending.promise);
  showMarkers("pending-device", "A"); await drain();
  expect(drawn).toBeNull();
  expect(letters).toEqual(["A"]);
  expect(memoryTriangles.length).toBe(1);

  showMarkers("pending-device", "B"); await drain();
  expect(letters).toEqual(["B"]);
  showMarkers("pending-device", "B", { enabled: false }); await drain();
  expect(letters).toEqual([]);
  expect(memoryTriangles.length).toBe(0);
  expect(read).toHaveBeenCalledTimes(1);

  pending.resolve(new Uint8Array()); await drain();
  expect(letters).toEqual([]);
  expect(memoryTriangles.length).toBe(0);
});

it("clears a completed same-format miss and can reuse the unaffected palette", async () => {
  show("blue"); await drain(); expect(drawn).toBe(22);
  show("3band"); await drain(); expect(drawn).toBe(11);
  read.mockResolvedValueOnce(new Uint8Array());
  act(() => changed("palette-fixture")); await drain(); expect(drawn).toBeNull();
  show("3band", "other-fixture"); await drain(); expect(drawn).toBe(11);
  show("blue", "other-fixture"); await drain(); expect(drawn).toBe(22);
  const calls = read.mock.calls.length;
  show("3band", "other-fixture"); await drain(); expect(drawn).toBe(11);
  expect(read).toHaveBeenCalledTimes(calls);
});

it("does not borrow a previous track's pixels while the new track is unavailable", async () => {
  show("3band", "first-track"); await drain(); expect(drawn).toBe(11);
  const pending = deferred(); read.mockReturnValueOnce(pending.promise);
  show("3band", "second-track"); expect(drawn).toBeNull(); await drain();
  pending.resolve(new Uint8Array()); await drain(); expect(drawn).toBeNull();
});

it.each([false, true])("retains same-key pixels during incidental rerenders until the refreshed result (missing=%s)", async missing => {
  show("3band"); await drain(); expect(drawn).toBe(11);
  const pending = deferred(); read.mockReturnValueOnce(pending.promise);
  act(() => changed("palette-fixture")); await drain();
  expect(drawn).toBe(11);
  // New cue-prop array, same track/palette/size: do not blank while joining
  // the refresh that has already invalidated its cached bitmap.
  show("3band"); expect(drawn).toBe(11); await drain();
  expect(read).toHaveBeenCalledTimes(2);
  pending.resolve(missing ? new Uint8Array() : new Uint8Array([33])); await drain();
  expect(drawn).toBe(missing ? null : 33);
});


it.each([false, true])("keeps native-height bitmaps and return hits for each height (startup=%s)", async startup => {
  show("3band", "height-source", 20, startup);
  await drain();
  expect(drawnHeight).toBe(20);
  show("3band", "height-source", 40, startup);
  await drain();
  expect(drawnHeight).toBe(40);
  expect(renderedHeights).toEqual([20, 40]);
  show("3band", "height-source", 20, startup);
  await drain();
  expect(drawnHeight).toBe(20);
  expect(read).toHaveBeenCalledTimes(2);
});

it("deduplicates equal-height pending requests without merging different heights", async () => {
  const pending = deferred();
  read.mockReturnValue(pending.promise);
  showHeights([20, 40, 20]);
  await drain();
  expect(read).toHaveBeenCalledTimes(2);
  pending.resolve(new Uint8Array([11]));
  await drain();
  expect(renderedHeights).toEqual([20, 40]);
});

it("separates startup and live sizes and invalidates all heights for a changed track", async () => {
  for (const startup of [true, false]) {
    for (const height of [20, 40]) {
      show("3band", "height-source", height, startup);
      await drain();
    }
  }
  expect(read).toHaveBeenCalledTimes(4);
  expect(renderedHeights).toEqual([20, 40, 20, 40]);
  show("3band", "height-source", 20, true);
  await drain();
  expect(read).toHaveBeenCalledTimes(4);
  act(() => changed("height-source"));
  await drain();
  expect(read).toHaveBeenCalledTimes(5);
  show("3band", "height-source", 40, false);
  await drain();
  expect(read).toHaveBeenCalledTimes(6);
  expect(drawnHeight).toBe(40);
});
