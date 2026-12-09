/** @vitest-environment jsdom */
/**
 * A wheel can cross the PCM/PWV7 boundary before the passive fetch effect
 * runs. The previous render's bytes must never be decoded by the new path in
 * that intervening layout frame.
 */
import { act, useLayoutEffect } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const drawn = vi.hoisted(() => ({ wave: vi.fn(), pcm: vi.fn(), clear: vi.fn(), translate: vi.fn() }));

vi.mock("@/canvas", () => ({
  drawWave: drawn.wave,
  drawPcmWave: drawn.pcm,
  strideOf: (palette: string, detail: boolean) => palette === "3band" ? 3 : palette === "blue" ? 1 : detail ? 2 : 6,
  waveformKindOf: (palette: string, detail: boolean) => ({
    "3band": detail ? "bandsDetail" : "bands",
    blue: detail ? "monoDetail" : "mono",
    rgb: detail ? "colourDetail" : "colour",
  })[palette],
}));

import { __setBackend as setIpcBackend } from "@/ipc/client";
import { createMockBackend } from "@/ipc/backend-mock";
import { watchDetailWaveforms } from "@/lib/detailWaveformCache";
import type { Backend } from "@/ipc/types";
import { Player } from "./Player";
import { WaveformDetail, type WaveformSourceOpening } from "./WaveformDetail";
import { PreferencesProvider } from "@/store/usePreferences";
import { DEFAULT_PREFERENCES } from "@/lib/preferences";

let stopCache: (() => void) | undefined;
// The app shell owns this subscription even when no deck is shown.
function __setBackend(backend: Backend | null) {
  stopCache?.();
  setIpcBackend(backend);
  stopCache = backend ? watchDetailWaveforms(backend) : undefined;
}

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean;
}

interface Deferred<T> {
  promise: Promise<T>;
  resolve(value: T): void;
}

function deferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => { resolve = done; });
  return { promise, resolve };
}

const settle = () => act(async () => {
  await Promise.resolve();
  await Promise.resolve();
  await Promise.resolve();
});

let host: HTMLDivElement;
let root: Root;
let pcm: Deferred<Uint8Array>;
let pwv7: Deferred<Uint8Array>;
let fetchPcm: ReturnType<typeof vi.fn>;

function render(pcmWindow?: { fromMs: number; toMs: number; drawFromMs: number; drawToMs: number }) {
  act(() => root.render(
    <WaveformDetail
      trackId="wheel-race-track"
      progress={0.5}
      span={0.02}
      width={400}
      height={80}
      detail
      pcmWindow={pcmWindow}
    />,
  ));
}

beforeEach(() => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  drawn.wave.mockReset();
  drawn.pcm.mockReset();
  drawn.clear.mockReset();
  drawn.translate.mockReset();
  pcm = deferred<Uint8Array>();
  pwv7 = deferred<Uint8Array>();
  fetchPcm = vi.fn(() => pcm.promise);
  __setBackend({
    trackPcmWaveform: fetchPcm,
    trackWaveform: () => pwv7.promise,
    onAnalysisChanged: () => () => {},
    onAnalysisProgress: () => () => {},
  } as unknown as Backend);
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue({
    clearRect: drawn.clear,
    save: vi.fn(),
    translate: drawn.translate,
    restore: vi.fn(),
  } as unknown as CanvasRenderingContext2D);
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  __setBackend(null);
});

function renderTaggedDetail(firstBeatMs: number, loadIntent = 0, trackId = "opening-leading-silence") {
  const grid = { firstBeatMs };
  act(() => root.render(<WaveformDetail {...grid} trackId={trackId} loadIntent={loadIntent} progress={0.05}
    span={0.2} durationMs={1000} width={400} height={80} detail />));
}

function openingAudio(attackColumn: number): Uint8Array {
  const bytes = new Uint8Array(120 * 8);
  const samples = new DataView(bytes.buffer);
  samples.setInt16(attackColumn * 8 + 2, 16_384, true);
  return bytes;
}

describe("detail waveform timing", () => {
  it("leaves genuine leading silence in place when a downbeat moves earlier than its attack", async () => {
    const tag = new Uint8Array(150 * 3);
    tag.set([7, 40, 103], 7 * 3); // The tag and audio both begin at about 50 ms.
    fetchPcm.mockResolvedValue(openingAudio(50));

    renderTaggedDetail(125);
    pwv7.resolve(tag);
    await settle();
    const before = drawn.translate.mock.lastCall;
    expect(before).toBeDefined();

    renderTaggedDetail(25);
    await settle();
    expect(drawn.translate.mock.lastCall).toEqual(before);
    expect(fetchPcm).toHaveBeenCalledExactlyOnceWith("opening-leading-silence", 0, 120, 120);
  });

  it("keeps source-confirmed delay correction when analysis refetches the same load", async () => {
    const tag = new Uint8Array(150 * 3);
    tag.set([7, 40, 103], 7 * 3);
    const read = vi.fn().mockResolvedValue(tag);
    let analysisUpdated: (trackId: string) => void = () => {};
    fetchPcm.mockResolvedValue(openingAudio(24));
    __setBackend({
      trackWaveform: read,
      trackPcmWaveform: fetchPcm,
      onAnalysisChanged: () => () => {},
      onAnalysisProgress: (listener: (trackId: string) => void) => {
        analysisUpdated = listener;
        return () => {};
      },
    } as unknown as Backend);

    renderTaggedDetail(25, 0, "opening-confirmed-delay");
    await settle();
    const translate = drawn.translate;
    expect(translate.mock.lastCall?.[0]).toBeCloseTo(49);

    translate.mockClear();
    act(() => analysisUpdated("opening-confirmed-delay"));
    await settle();
    expect(read).toHaveBeenCalledTimes(2);
    expect(fetchPcm).toHaveBeenCalledExactlyOnceWith("opening-confirmed-delay", 0, 120, 120);
    expect(translate.mock.calls.length).toBeGreaterThan(0);
    for (const [x] of translate.mock.calls) expect(x).toBeCloseTo(49);
  });

  it.each(["rgb", "blue"] as const)("uses height for a silent %s prefix", async waveformColor => {
    const tag = new Uint8Array(150 * (waveformColor === "rgb" ? 2 : 1));
    if (waveformColor === "rgb") {
      for (let at = 0; at < tag.length; at += 2) tag.set([0xff, 0x80], at);
      tag.set([0xff, 0xfc], 7 * 2); // PWV5 white: only the five height bits become nonzero.
    } else {
      tag.fill(0xe0); // PWV3 whiteness, zero height.
      tag[7] = 0xff;
    }
    fetchPcm.mockResolvedValue(openingAudio(24));
    act(() => root.render(
      <PreferencesProvider value={{
        preferences: { ...DEFAULT_PREFERENCES, view: { ...DEFAULT_PREFERENCES.view, waveformColor } },
        update: () => {}, reset: () => {},
      }}>
        <WaveformDetail trackId={`opening-${waveformColor}-prefix`} progress={0.05} span={0.2}
          durationMs={1000} width={400} height={80} detail />
      </PreferencesProvider>,
    ));
    pwv7.resolve(tag);
    await settle();
    expect(fetchPcm).toHaveBeenCalledExactlyOnceWith(`opening-${waveformColor}-prefix`, 0, 120, 120);
    expect(drawn.translate.mock.lastCall?.[0]).toBeCloseTo(49);
  });

  it("drops a late opening read from an older load of the same media", async () => {
    const tag = new Uint8Array(150 * 3);
    tag.set([7, 40, 103], 7 * 3);
    fetchPcm.mockReturnValueOnce(pcm.promise).mockResolvedValueOnce(openingAudio(50));
    renderTaggedDetail(25, 0, "device:usb-track");
    pwv7.resolve(tag);
    await settle();
    expect(fetchPcm).toHaveBeenCalledTimes(1);

    renderTaggedDetail(25, 1, "device:usb-track");
    await settle();
    expect(fetchPcm).toHaveBeenCalledTimes(2);
    const translate = drawn.translate;
    expect(translate.mock.lastCall?.[0]).toBeCloseTo(100);
    translate.mockClear();

    pcm.resolve(openingAudio(24));
    await settle();
    expect(translate).not.toHaveBeenCalled();
  });

  it.each([false, true])("reuses the deck's opening read across a tag renderer remount (pending=%s)", async pending => {
    const tag = new Uint8Array(150 * 3);
    tag.set([7, 40, 103], 7 * 3);
    fetchPcm.mockReturnValue(pcm.promise);
    const sourceOpening: { current: WaveformSourceOpening | null } = { current: null };
    const renderDetail = (key: string) => act(() => root.render(<WaveformDetail key={key}
      trackId={`opening-remount-${pending}`} sourceOpening={sourceOpening} progress={0.05} span={0.2}
      durationMs={1000} width={400} height={80} detail />));

    renderDetail("initial-tag-view");
    pwv7.resolve(tag);
    await settle();
    if (!pending) {
      pcm.resolve(openingAudio(24));
      await settle();
    }
    drawn.translate.mockClear();
    renderDetail("replacement-tag-view");
    await settle();
    expect(fetchPcm).toHaveBeenCalledExactlyOnceWith(`opening-remount-${pending}`, 0, 120, 120);
    if (pending) {
      expect(drawn.translate.mock.lastCall?.[0]).toBeCloseTo(100);
      pcm.resolve(openingAudio(24));
      await settle();
    } else {
      for (const [x] of drawn.translate.mock.calls) expect(x).toBeCloseTo(49);
    }
    expect(drawn.translate.mock.lastCall?.[0]).toBeCloseTo(49);
  });

  it("retains the unshifted tag if source PCM is unavailable", async () => {
    const tag = new Uint8Array(150 * 3);
    tag.set([7, 40, 103], 7 * 3);
    fetchPcm.mockRejectedValue(new Error("unsupported audio"));
    renderTaggedDetail(25, 0, "opening-unsupported-pcm");
    pwv7.resolve(tag);
    await settle();
    expect(drawn.translate.mock.lastCall?.[0]).toBeCloseTo(100);
    expect(drawn.wave).toHaveBeenCalled();
  });
});

describe("wheel crossing from PCM back to PWV7", () => {
  it("never gives the normal renderer the previous PCM byte layout", async () => {
    const pcmBytes = new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8]);
    const pwvBytes = new Uint8Array([90, 50, 20, 80, 40, 10]);

    render({ fromMs: 0, toMs: 4_000, drawFromMs: 1_000, drawToMs: 3_000 });
    await settle();
    pcm.resolve(pcmBytes);
    await settle();
    expect(drawn.pcm).toHaveBeenCalledWith(expect.anything(), pcmBytes, expect.any(Number), expect.any(Number), "3band", expect.anything(), expect.anything());

    // This is the render a wheel event produces on its first tick out of the
    // PCM range. Layout effects run before the normal PWV7 fetch can settle.
    drawn.wave.mockClear();
    render();
    expect(drawn.wave).not.toHaveBeenCalled();

    pwv7.resolve(pwvBytes);
    await settle();
    expect(drawn.wave).toHaveBeenLastCalledWith(
      expect.anything(), pwvBytes, expect.any(Number), expect.any(Number), "3band", true, false, expect.anything(),
    );
  });
});

describe("PCM read-ahead", () => {
  it("reuses guard audio and keeps correctly positioned samples visible during refresh", async () => {
    const first = new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8]);
    const next = new Uint8Array([9, 10, 11, 12, 13, 14, 15, 16]);
    render({ fromMs: 0, toMs: 6000, drawFromMs: 2000, drawToMs: 4000 });
    await settle();
    pcm.resolve(first);
    await settle();
    render({ fromMs: 100, toMs: 6100, drawFromMs: 2100, drawToMs: 4100 });
    await settle();
    expect(fetchPcm).toHaveBeenCalledTimes(1);

    pcm = deferred<Uint8Array>();
    drawn.pcm.mockClear();
    render({ fromMs: 1500, toMs: 7500, drawFromMs: 3500, drawToMs: 5500 });
    await settle();
    expect(fetchPcm).toHaveBeenCalledTimes(2);
    expect(fetchPcm).toHaveBeenLastCalledWith("wheel-race-track", 1500, 7500, 7500);
    expect(drawn.pcm).toHaveBeenLastCalledWith(expect.anything(), first, expect.any(Number), expect.any(Number), "3band", {
      from: 3500 / 6000, to: 5500 / 6000,
    }, expect.anything());
    render({ fromMs: 1600, toMs: 7600, drawFromMs: 3600, drawToMs: 5600 });
    await settle();
    expect(fetchPcm).toHaveBeenCalledTimes(2);
    expect(drawn.pcm.mock.calls.every(call => call[1] === first)).toBe(true);
    pcm.resolve(next);
    await settle();
    expect(drawn.pcm).toHaveBeenLastCalledWith(expect.anything(), next, expect.any(Number), expect.any(Number), "3band", {
      from: (3600 - 1500) / 6000, to: (5600 - 1500) / 6000,
    }, expect.anything());
  });

  it.each(["progress", "completion"] as const)("keeps both decks' PCM buffers during analysis %s", async event => {
    const deckA = new Uint8Array(8).fill(2);
    const deckB = new Uint8Array(8).fill(4);
    const reads = vi.fn((id: string) => Promise.resolve(id === "analysis-pcm-a" ? deckA : deckB));
    const progress = new Set<(id: string) => void>();
    let changed = (_id: string) => {};
    __setBackend({
      trackPcmWaveform: reads,
      onAnalysisChanged: (listener: (id: string) => void) => {
        changed = listener;
        return () => {};
      },
      onAnalysisProgress: (listener: (id: string) => void) => {
        progress.add(listener);
        return () => { progress.delete(listener); };
      },
    } as unknown as Backend);

    const show = (position: number) => act(() => root.render(<>
      {["analysis-pcm-a", "analysis-pcm-b"].map(trackId => (
        <WaveformDetail key={trackId} trackId={trackId} loadIntent={1} progress={position / 10_000}
          width={400} height={80} detail
          pcmWindow={{ fromMs: 0, toMs: 6000, drawFromMs: position, drawToMs: position + 1000 }} />
      ))}
    </>));
    const drawnBuffers = () => drawn.pcm.mock.calls.map(call => call[1] as Uint8Array);
    show(2000);
    await settle();
    expect(reads).toHaveBeenCalledTimes(2);
    expect(drawnBuffers().slice(-2)).toEqual([deckA, deckB]);
    drawn.pcm.mockClear();

    for (const [id, position] of [["analysis-pcm-a", 2050], ["analysis-pcm-b", 2100]] as const) {
      act(() => {
        if (event === "progress") progress.forEach(listener => listener(id));
        else changed(id);
      });
      expect(drawnBuffers().map(bytes => bytes.length)).not.toContain(0);
      show(position);
      await settle();
      expect(drawnBuffers().slice(-2)).toEqual([deckA, deckB]);
    }
    expect(drawnBuffers().every(bytes => bytes === deckA || bytes === deckB)).toBe(true);
    expect(reads).toHaveBeenCalledTimes(2);
  });

  it.each([
    { miss: "empty", timing: "after the miss" },
    { miss: "error", timing: "after the miss" },
    { miss: "empty", timing: "while the read is pending" },
    { miss: "error", timing: "while the read is pending" },
  ])("retries a stationary PCM viewport after an $miss result when analysis completes $timing", async ({ miss, timing }) => {
    const first = deferred<Uint8Array>();
    const recovered = new Uint8Array(8).fill(5);
    const reads = vi.fn()
      .mockImplementationOnce(async () => {
        const bytes = await first.promise;
        if (miss === "error") throw new Error("PCM unavailable");
        return bytes;
      })
      .mockResolvedValueOnce(recovered);
    let changed = (_id: string) => {};
    __setBackend({
      trackPcmWaveform: reads,
      onAnalysisChanged: (listener: (id: string) => void) => {
        changed = listener;
        return () => {};
      },
      onAnalysisProgress: () => () => {},
    } as unknown as Backend);

    render({ fromMs: 0, toMs: 6000, drawFromMs: 2000, drawToMs: 4000 });
    await settle();
    const completeAnalysis = () => act(() => changed("wheel-race-track"));
    if (timing === "while the read is pending") completeAnalysis();
    expect(reads).toHaveBeenCalledTimes(1);
    first.resolve(new Uint8Array());
    await settle();
    if (timing === "after the miss") {
      expect(reads).toHaveBeenCalledTimes(1);
      completeAnalysis();
      await settle();
    }

    expect(reads).toHaveBeenCalledTimes(2);
    expect(reads).toHaveBeenLastCalledWith("wheel-race-track", 0, 6000, 7500);
    expect(drawn.pcm.mock.lastCall?.[1]).toBe(recovered);
  });

  it("keeps a usable PCM buffer when its replacement returns empty", async () => {
    const first = new Uint8Array(8).fill(5);
    render({ fromMs: 0, toMs: 6000, drawFromMs: 2000, drawToMs: 4000 });
    await settle();
    pcm.resolve(first);
    await settle();

    pcm = deferred<Uint8Array>();
    drawn.pcm.mockClear();
    render({ fromMs: 1500, toMs: 7500, drawFromMs: 3500, drawToMs: 5500 });
    await settle();
    expect(fetchPcm).toHaveBeenCalledTimes(2);
    pcm.resolve(new Uint8Array());
    await settle();

    expect(fetchPcm).toHaveBeenCalledTimes(2);
    expect(drawn.pcm).toHaveBeenCalledTimes(1);
    expect(drawn.pcm.mock.lastCall?.[1]).toBe(first);
    render({ fromMs: 0, toMs: 6000, drawFromMs: 2000, drawToMs: 4000 });
    await settle();
    expect(fetchPcm).toHaveBeenCalledTimes(2);
    expect(drawn.pcm.mock.lastCall?.[1]).toBe(first);
  });

  it("uses the new PCM request after reloading the same track", async () => {
    const old = deferred<Uint8Array>();
    const latest = deferred<Uint8Array>();
    const reads = vi.fn().mockReturnValueOnce(old.promise).mockReturnValueOnce(latest.promise);
    __setBackend({
      trackPcmWaveform: reads,
      onAnalysisChanged: () => () => {},
      onAnalysisProgress: () => () => {},
    } as unknown as Backend);
    const show = (loadIntent: number) => act(() => root.render(
      <WaveformDetail trackId="reloaded-pcm-track" loadIntent={loadIntent} progress={0.5}
        width={400} height={80} detail
        pcmWindow={{ fromMs: 0, toMs: 6000, drawFromMs: 2000, drawToMs: 3000 }} />,
    ));

    show(1);
    await settle();
    show(2);
    await settle();
    expect(reads).toHaveBeenCalledTimes(2);

    drawn.pcm.mockClear();
    old.resolve(new Uint8Array(8).fill(9));
    await settle();
    expect(drawn.pcm).not.toHaveBeenCalled();
    const current = new Uint8Array(8).fill(5);
    latest.resolve(current);
    await settle();
    expect(drawn.pcm.mock.lastCall?.[1]).toBe(current);
  });

  it("ignores a late read after a seek outside its window", async () => {
    const stale = pcm;
    render({ fromMs: 0, toMs: 6000, drawFromMs: 2000, drawToMs: 4000 });
    await settle();
    pcm = deferred<Uint8Array>();
    render({ fromMs: 30000, toMs: 36000, drawFromMs: 32000, drawToMs: 34000 });
    await settle();
    const current = new Uint8Array(8).fill(5);
    pcm.resolve(current);
    await settle();
    drawn.pcm.mockClear();
    stale.resolve(new Uint8Array(8).fill(9));
    await settle();
    expect(drawn.pcm).not.toHaveBeenCalled();
    render({ fromMs: 30100, toMs: 36100, drawFromMs: 32100, drawToMs: 34100 });
    expect(drawn.pcm).toHaveBeenLastCalledWith(expect.anything(), current, expect.any(Number), expect.any(Number), "3band", {
      from: 2100 / 6000, to: 4100 / 6000,
    }, expect.anything());
  });
});

describe("backing store (#346)", () => {
  it("is exactly the device pixels of the strip, so the bars are not squeezed onto it", async () => {
    const ratio = Object.getOwnPropertyDescriptor(window, "devicePixelRatio");
    Object.defineProperty(window, "devicePixelRatio", { value: 2, configurable: true });
    try {
      // The 1 PLAYER detail on a 1470pt window: 1,177pt wide, drawn two spans across.
      act(() => root.render(
        <WaveformDetail trackId="wheel-race-track" progress={0.5} span={0.02} width={2354} height={133} detail />,
      ));
      pwv7.resolve(new Uint8Array(3 * 2000).fill(40));
      await settle();
      const canvas = host.querySelector("canvas");
      // A 16pt-quantised store was 2,368pt (4,736 px) squeezed onto 4,708.
      expect(canvas?.width).toBe(4708);
      expect(canvas?.height).toBe(266);
    } finally {
      if (ratio) Object.defineProperty(window, "devicePixelRatio", ratio);
      else Reflect.deleteProperty(window, "devicePixelRatio");
    }
  });
});

function serveTags(tags: Partial<Record<string, Uint8Array>>) {
  const asked: string[] = [];
  __setBackend({
    trackPcmWaveform: fetchPcm,
    trackWaveform: (_track: string, kind: string) => {
      asked.push(kind);
      return Promise.resolve(tags[kind] ?? new Uint8Array());
    },
    onAnalysisChanged: () => () => {},
    onAnalysisProgress: () => () => {},
  } as unknown as Backend);
  return asked;
}

describe("overview without the palette's tag (#372)", () => {
  // A stick exported before 3Band data existed has no .2EX: rekordbox's deck
  // overview then shows the .DAT's PWAV in blue (UiPlayer::updateTrackData).
  const pwav = new Uint8Array(400).fill(0x35);

  it("draws the .DAT's PWAV in blue when the 3Band PWV6 is missing", async () => {
    const asked = serveTags({ mono: pwav });
    act(() => root.render(<WaveformDetail trackId="no-2ex-track" progress={0.5} span={1} width={400} height={40} />));
    await settle();
    expect(asked).toEqual(["bands", "mono"]);
    expect(drawn.wave).toHaveBeenLastCalledWith(
      expect.anything(), pwav, expect.any(Number), expect.any(Number), "blue", false, false, expect.anything(),
    );
  });

  it("draws the PWV6 when it is there, without asking for the PWAV", async () => {
    const pwv6 = new Uint8Array(1_200 * 3).fill(20);
    const asked = serveTags({ bands: pwv6, mono: pwav });
    act(() => root.render(<WaveformDetail trackId="with-2ex-track" progress={0.5} span={1} width={400} height={40} />));
    await settle();
    expect(asked).toEqual(["bands"]);
    expect(drawn.wave).toHaveBeenLastCalledWith(
      expect.anything(), pwv6, expect.any(Number), expect.any(Number), "3band", false, false, expect.anything(),
    );
  });

  it("keeps detail blank when only the overview PWAV exists", async () => {
    const asked = serveTags({ mono: pwav });
    act(() => root.render(<WaveformDetail trackId="no-2ex-detail" progress={0.5} span={0.02} width={400} height={80} detail />));
    await settle();
    expect(asked).toEqual(["bandsDetail", "monoDetail"]);
    expect(drawn.wave).not.toHaveBeenCalled();
  });
});

it("draws Classic detail with Three Band selected and automatic analysis off", async () => {
  const pwv3 = new Uint8Array(150).fill(0x35);
  const asked = serveTags({ monoDetail: pwv3 });
  const preferences = {
    ...DEFAULT_PREFERENCES,
    view: { ...DEFAULT_PREFERENCES.view, waveformColor: "3band" as const },
    analysis: { ...DEFAULT_PREFERENCES.analysis, auto: false },
  };
  act(() => root.render(
    <PreferencesProvider value={{ preferences, update: () => {}, reset: () => {} }}>
      <WaveformDetail trackId="classic-only-detail" progress={0.5} span={1}
        durationMs={1000} width={400} height={80} detail />
    </PreferencesProvider>,
  ));
  await settle();
  expect(asked).toEqual(["bandsDetail", "monoDetail"]);
  expect(drawn.wave).toHaveBeenLastCalledWith(
    expect.anything(), pwv3, 400, 80, "blue", true, false, expect.anything(),
  );
  expect(fetchPcm).not.toHaveBeenCalled();
});

describe("Three Band detail fallback reads by kind (#766)", () => {
  const classic = new Uint8Array(150).fill(0x35);
  const bands = new Uint8Array(300).fill(20);
  const withColor = (color: "3band" | "rgb" | "blue", trackId: string, loadIntent = 0) => act(() => root.render(
    <PreferencesProvider value={{ preferences: { ...DEFAULT_PREFERENCES, view: { ...DEFAULT_PREFERENCES.view, waveformColor: color } }, update: () => {}, reset: () => {} }}>
      <WaveformDetail trackId={trackId} loadIntent={loadIntent} progress={0.5} span={1} width={400} height={80} detail />
    </PreferencesProvider>,
  ));
  const quiet = { onAnalysisChanged: () => () => {}, onAnalysisProgress: () => () => {} };

  it("does not read Classic when the Three Band detail is present", async () => {
    const asked = serveTags({ bandsDetail: bands, monoDetail: classic });
    withColor("3band", "fallback-bands-present");
    await settle();
    expect(asked).toEqual(["bandsDetail"]);
    expect(drawn.wave).toHaveBeenLastCalledWith(expect.anything(), bands, expect.any(Number), expect.any(Number), "3band", true, false, expect.anything());
  });

  it("reads each kind once and stays blank when both are absent", async () => {
    const asked = serveTags({});
    withColor("3band", "fallback-both-absent");
    await settle();
    expect(asked).toEqual(["bandsDetail", "monoDetail"]);
    expect(drawn.wave).not.toHaveBeenCalled();
  });

  it.each([["rgb", "colourDetail"], ["blue", "monoDetail"]] as const)("%s reads only its own detail kind", async (color, kind) => {
    const asked = serveTags({ bandsDetail: bands, monoDetail: classic, colourDetail: new Uint8Array(200) });
    withColor(color, `fallback-${color}`);
    await settle();
    expect(asked).toEqual([kind]);
  });

  it("an explicit reload re-reads both kinds once, then Three Band wins without a Classic read", async () => {
    const tags: Partial<Record<string, Uint8Array>> = {};
    const asked: string[] = [];
    __setBackend({
      trackWaveform: (_t: string, kind: string) => { asked.push(kind); return Promise.resolve(tags[kind] ?? new Uint8Array()); },
      ...quiet,
    } as unknown as Backend);
    withColor("3band", "fallback-reload", 1); await settle();
    expect(asked).toEqual(["bandsDetail", "monoDetail"]);
    withColor("3band", "fallback-reload", 2); await settle();
    expect(asked).toEqual(["bandsDetail", "monoDetail", "bandsDetail", "monoDetail"]);
    tags.bandsDetail = bands;
    withColor("3band", "fallback-reload", 3); await settle();
    expect(asked.slice(4)).toEqual(["bandsDetail"]);
    expect(drawn.wave).toHaveBeenLastCalledWith(expect.anything(), bands, expect.any(Number), expect.any(Number), "3band", true, false, expect.anything());
  });

  it("spends the pending-miss retry once across the Three Band read and its Classic fallback", async () => {
    const oldBands = deferred<Uint8Array>();
    const oldMono = deferred<Uint8Array>();
    const asked: string[] = [];
    let bandReads = 0;
    let monoReads = 0;
    __setBackend({
      trackWaveform: (_t: string, kind: string) => {
        asked.push(kind);
        if (kind === "bandsDetail" && ++bandReads === 1) return oldBands.promise;
        // The sibling's first Classic read stays pending, so a fallback retry would be a visible second read.
        if (kind === "monoDetail" && ++monoReads === 1) return oldMono.promise;
        return Promise.resolve(new Uint8Array());
      },
      ...quiet,
    } as unknown as Backend);
    const render = (loadIntent: number) => act(() => root.render(
      <>
        <PreferencesProvider value={{ preferences: { ...DEFAULT_PREFERENCES, view: { ...DEFAULT_PREFERENCES.view, waveformColor: "blue" } }, update: () => {}, reset: () => {} }}>
          <WaveformDetail trackId="fallback-pending" progress={0.5} span={1} width={400} height={80} detail />
        </PreferencesProvider>
        <PreferencesProvider value={{ preferences: { ...DEFAULT_PREFERENCES, view: { ...DEFAULT_PREFERENCES.view, waveformColor: "3band" } }, update: () => {}, reset: () => {} }}>
          <WaveformDetail trackId="fallback-pending" loadIntent={loadIntent} progress={0.5} span={1} width={400} height={80} detail />
        </PreferencesProvider>
      </>,
    ));
    try {
      render(1); await settle();
      render(2); await settle();
      oldBands.resolve(new Uint8Array()); await settle();
      oldMono.resolve(new Uint8Array()); await settle();
      expect(asked.filter(k => k === "bandsDetail")).toHaveLength(2);
      expect(asked.filter(k => k === "monoDetail")).toHaveLength(1);
      expect(drawn.wave).not.toHaveBeenCalled();
    } finally {
      oldBands.resolve(new Uint8Array());
      oldMono.resolve(new Uint8Array());
    }
  });

  it.each([
    ["track", "fallback-stale-track-b", "bandsDetail"],
    ["palette", "fallback-stale-palette-a", "colourDetail"],
  ] as const)("a %s change while Three Band is pending never starts the old Classic fallback", async (change, newId, newKind) => {
    const oldId = change === "track" ? "fallback-stale-track-a" : "fallback-stale-palette-a";
    const old = deferred<Uint8Array>();
    const asked: Array<[string, string]> = [];
    __setBackend({
      trackWaveform: (id: string, kind: string) => {
        asked.push([id, kind]);
        return id === oldId && kind === "bandsDetail" ? old.promise : Promise.resolve(new Uint8Array());
      },
      ...quiet,
    } as unknown as Backend);
    try {
      withColor("3band", oldId); await settle();
      expect(asked).toEqual([[oldId, "bandsDetail"]]);
      if (change === "track") withColor("3band", newId);
      else withColor("rgb", newId);
      await settle();
      expect(asked).toContainEqual([newId, newKind]);
      old.resolve(new Uint8Array()); await settle();
      expect(asked.filter(([id, kind]) => id === oldId && kind === "monoDetail")).toEqual([]);
    } finally {
      old.resolve(new Uint8Array());
    }
  });
});

describe("a waveform being drawn by an analysis", () => {
  it("fetches again at each step and keeps the part already drawn until the next arrives", async () => {
    let step: (trackId: string) => void = () => {};
    const fetches: Deferred<Uint8Array>[] = [];
    __setBackend({
      trackWaveform: () => {
        const next = deferred<Uint8Array>();
        fetches.push(next);
        return next.promise;
      },
      onAnalysisChanged: () => () => {},
      onAnalysisProgress: (listener: (trackId: string) => void) => {
        step = listener;
        return () => {};
      },
    } as unknown as Backend);
    act(() => root.render(<WaveformDetail trackId="drawing-track" progress={0.5} span={1} width={400} height={40} />));
    await settle();
    const quarter = new Uint8Array(1_200 * 3).fill(30, 0, 300 * 3);
    fetches[0]?.resolve(quarter);
    await settle();
    expect(drawn.wave).toHaveBeenLastCalledWith(
      expect.anything(), quarter, expect.any(Number), expect.any(Number), "3band", false, false, expect.anything(),
    );

    // Another track's progress is not this deck's.
    act(() => step("another-track"));
    await settle();
    expect(fetches).toHaveLength(1);

    drawn.wave.mockClear();
    act(() => step("drawing-track"));
    await settle();
    expect(fetches).toHaveLength(2);
    // Redrawn meanwhile only from the quarter it had, never blank.
    expect(drawn.wave.mock.calls.length).toBeGreaterThan(0);
    for (const call of drawn.wave.mock.calls) expect(call[1]).toEqual(quarter);

    const half = new Uint8Array(1_200 * 3).fill(30, 0, 600 * 3);
    fetches[1]?.resolve(half);
    await settle();
    expect(drawn.wave).toHaveBeenLastCalledWith(
      expect.anything(), half, expect.any(Number), expect.any(Number), "3band", false, false, expect.anything(),
    );
  });
});


it.each(["empty", "rejected", "valid"] as const)("waveform remount recovery: %s first read", async (first) => {
  const bytes = new Uint8Array([90, 50, 20, 80, 40, 10]);
  const read = vi.fn<() => Promise<Uint8Array>>().mockResolvedValue(bytes);
  if (first === "empty") read.mockResolvedValueOnce(new Uint8Array());
  else if (first === "rejected") read.mockRejectedValueOnce(new Error("temporary read failure"));
  __setBackend({
    trackWaveform: (_id: string, kind: string) => kind === "bandsDetail" ? read() : Promise.resolve(new Uint8Array()),
    onAnalysisChanged: () => () => {},
    onAnalysisProgress: () => () => {},
  } as unknown as Backend);
  const show = () => act(() => root.render(<WaveformDetail trackId={`generated-recovery-${first}`} progress={0.5} span={1} width={400} height={80} detail />));
  show();
  await settle();
  expect(read).toHaveBeenCalledTimes(1);
  act(() => root.render(null));
  show();
  await settle();
  expect(read).toHaveBeenCalledTimes(first === "valid" ? 1 : 2);
  expect(drawn.wave).toHaveBeenLastCalledWith(expect.anything(), bytes, expect.any(Number), expect.any(Number), "3band", true, false, expect.anything());
});

it("keeps an unavailable waveform blank without retrying on ordinary renders", async () => {
  const asked = serveTags({});
  const show = (progress: number) => act(() => root.render(<WaveformDetail trackId="generated-still-missing" progress={progress} span={1} width={400} height={80} detail />));
  show(0.5);
  await settle();
  show(0.6);
  await settle();
  expect(asked).toEqual(["bandsDetail", "monoDetail"]);
  expect(drawn.wave).not.toHaveBeenCalled();
});

it("shares a pending waveform read across a remount", async () => {
  const pending = deferred<Uint8Array>();
  const bytes = new Uint8Array([90, 50, 20, 80, 40, 10]);
  const read = vi.fn(() => pending.promise);
  __setBackend({ trackWaveform: read, onAnalysisChanged: () => () => {}, onAnalysisProgress: () => () => {} } as unknown as Backend);
  const show = () => act(() => root.render(<WaveformDetail trackId="generated-pending-recovery" progress={0.5} span={1} width={400} height={80} detail />));
  show();
  await settle();
  act(() => root.render(null));
  show();
  await settle();
  expect(read).toHaveBeenCalledTimes(1);
  pending.resolve(bytes);
  await settle();
  expect(drawn.wave).toHaveBeenLastCalledWith(expect.anything(), bytes, expect.any(Number), expect.any(Number), "3band", true, false, expect.anything());
});

it.each([false, true])("an invalidated old read cannot replace newer cached bytes (empty=%s)", async (empty) => {
  const old = deferred<Uint8Array>();
  const next = deferred<Uint8Array>();
  const bytes = new Uint8Array([90, 50, 20, 80, 40, 10]);
  const read = vi.fn().mockReturnValueOnce(old.promise).mockReturnValueOnce(next.promise);
  let changed = (_id: string) => {};
  __setBackend({ trackWaveform: read,
    onAnalysisChanged: (listener: (id: string) => void) => { changed = listener; return () => {}; },
    onAnalysisProgress: () => () => {},
  } as unknown as Backend);
  const id = `generated-edition-recovery-${empty}`;
  const show = () => act(() => root.render(<WaveformDetail trackId={id} progress={0.5} span={1} width={400} height={80} detail />));
  show();
  await settle();
  act(() => changed(id));
  await settle();
  expect(read).toHaveBeenCalledTimes(2);
  next.resolve(bytes);
  await settle();
  old.resolve(empty ? new Uint8Array() : new Uint8Array([1, 1, 1]));
  await settle();
  act(() => root.render(null));
  show();
  await settle();
  expect(read).toHaveBeenCalledTimes(2);
  expect(drawn.wave).toHaveBeenLastCalledWith(expect.anything(), bytes, expect.any(Number), expect.any(Number), "3band", true, false, expect.anything());
});


it.each([false, true])("refreshes a previously loaded track after analysis changes while not shown (all hidden=%s)", async hidden => {
  const a = `generated-unloaded-A-${hidden}`;
  const b = `generated-unloaded-B-${hidden}`;
  const before = new Uint8Array([1, 1, 1, 1, 1, 1]);
  const after = new Uint8Array([90, 50, 20, 80, 40, 10]);
  let updated = false;
  const listeners = new Set<(id: string) => void>();
  const read = vi.fn((id: string) => Promise.resolve(id === a && updated ? after : before));
  __setBackend({ trackWaveform: read,
    onAnalysisChanged: (listener: (id: string) => void) => { listeners.add(listener); return () => { listeners.delete(listener); }; },
    onAnalysisProgress: () => () => {},
  } as unknown as Backend);
  const show = (id: string) => act(() => root.render(<WaveformDetail trackId={id} progress={0.5} span={1} width={400} height={80} detail />));
  show(a); await settle();
  expect(drawn.wave).toHaveBeenLastCalledWith(expect.anything(), before, expect.any(Number), expect.any(Number), "3band", true, false, expect.anything());
  if (hidden) act(() => root.render(null));
  else show(b);
  await settle();
  updated = true;
  act(() => { for (const listener of listeners) listener(a); }); await settle();
  show(a); await settle();
  expect(read.mock.calls.filter(([id]) => id === a)).toHaveLength(2);
  expect(drawn.wave).toHaveBeenLastCalledWith(expect.anything(), after, expect.any(Number), expect.any(Number), "3band", true, false, expect.anything());
});


describe("explicit deck load waveform reads", () => {
  it("retries a missing simple preview overview on an explicit reload of the same track", async () => {
    vi.stubGlobal("ResizeObserver", class {
      constructor(private notify: ResizeObserverCallback) {}
      observe() {
        this.notify([{ contentRect: new DOMRect(0, 0, 400, 80) } as ResizeObserverEntry], this as unknown as ResizeObserver);
      }
      disconnect() {}
    });
    const backend = createMockBackend({ trackCount: 1 });
    const view = await backend.openView({ source: { kind: "collection" }, sort: "title", descending: false, query: "" });
    const [row] = await backend.fetchRows(view.viewId, 0, 1);
    if (!row) throw new Error("Expected one fixture track");
    const track = { ...row, analysed: 1, hasArtwork: false };
    const bytes = new Uint8Array([90, 50, 20, 80, 40, 10]);
    const read = vi.fn().mockResolvedValue(new Uint8Array());
    backend.trackWaveform = read;
    __setBackend(backend);

    const show = (loadIntent: number, title = track.title) => act(async () => {
      root.render(<Player simple track={{ ...track, title }} loadIntent={loadIntent} />);
      await Promise.resolve();
    });
    const previewReads = () => read.mock.calls.filter(([id, kind]) => id === track.id && kind === "bands");
    await show(1);
    expect(host.querySelector('[data-testid="simple-player-overview"] canvas')).not.toBeNull();
    expect(previewReads()).toHaveLength(1);
    expect(drawn.wave).not.toHaveBeenCalled();

    read.mockResolvedValue(bytes);
    await show(1, "Updated metadata");
    expect(previewReads()).toHaveLength(1);
    await show(2, "Updated metadata");
    expect(previewReads()).toHaveLength(2);
    expect(drawn.wave).toHaveBeenLastCalledWith(expect.anything(), bytes, 400, 80, "3band", false, true, expect.anything());
  });

  it.each(["empty", "rejected", "positive"] as const)("retries %s only when explicitly loaded again", async first => {
    const bytes = new Uint8Array([90, 50, 20, 80, 40, 10]);
    const read = vi.fn<() => Promise<Uint8Array>>().mockResolvedValue(bytes);
    if (first === "empty") read.mockResolvedValueOnce(new Uint8Array());
    else if (first === "rejected") read.mockRejectedValueOnce(new Error("companion unavailable"));
    __setBackend({
      trackWaveform: (_id: string, kind: string) => kind === "bandsDetail" ? read() : Promise.resolve(new Uint8Array()),
      onAnalysisChanged: () => () => {},
      onAnalysisProgress: () => () => {},
    } as unknown as Backend);
    const show = (loadIntent: number, progress = 0.5) => act(() => root.render(
      <WaveformDetail trackId={`explicit-reload-${first}`} loadIntent={loadIntent} progress={progress} span={1} width={400} height={80} detail />,
    ));
    show(1); await settle();
    show(1, 0.6); await settle();
    expect(read).toHaveBeenCalledTimes(1);
    show(2); await settle();
    expect(read).toHaveBeenCalledTimes(first === "positive" ? 1 : 2);
    expect(drawn.wave).toHaveBeenLastCalledWith(expect.anything(), bytes, expect.any(Number), expect.any(Number), "3band", true, false, expect.anything());
  });

  it.each([false, true])("shares a pending load then retries its miss once for the newer intent (empty=%s)", async empty => {
    const pending = deferred<Uint8Array>();
    const bytes = new Uint8Array([90, 50, 20, 80, 40, 10]);
    const read = vi.fn().mockReturnValueOnce(pending.promise).mockResolvedValue(bytes);
    __setBackend({ trackWaveform: read, onAnalysisChanged: () => () => {}, onAnalysisProgress: () => () => {} } as unknown as Backend);
    const show = (loadIntent: number) => act(() => root.render(
      <WaveformDetail trackId={`explicit-pending-${empty}`} loadIntent={loadIntent} progress={0.5} span={1} width={400} height={80} detail />,
    ));
    show(1); await settle();
    show(2); await settle();
    expect(read).toHaveBeenCalledTimes(1);
    pending.resolve(empty ? new Uint8Array() : bytes); await settle();
    expect(read).toHaveBeenCalledTimes(empty ? 2 : 1);
    expect(drawn.wave).toHaveBeenCalledTimes(1);
    show(3); await settle();
    expect(read).toHaveBeenCalledTimes(empty ? 2 : 1);
    expect(drawn.wave).toHaveBeenLastCalledWith(expect.anything(), bytes, expect.any(Number), expect.any(Number), "3band", true, false, expect.anything());
  });

  it.each([false, true])("ignores a retired track reply after a new load commits (empty=%s)", async empty => {
    const old = deferred<Uint8Array>();
    const bytes = new Uint8Array([90, 50, 20, 80, 40, 10]);
    const read = vi.fn().mockReturnValueOnce(old.promise).mockResolvedValue(bytes);
    __setBackend({ trackWaveform: read, onAnalysisChanged: () => () => {}, onAnalysisProgress: () => () => {} } as unknown as Backend);
    const show = (id: string, loadIntent: number) => act(() => root.render(
      <WaveformDetail trackId={id} loadIntent={loadIntent} progress={0.5} span={1} width={400} height={80} detail />,
    ));
    show(`explicit-retired-A-${empty}`, 1); await settle();
    show(`explicit-retired-A-${empty}`, 2); await settle();
    show(`explicit-retired-B-${empty}`, 3); await settle();
    drawn.wave.mockClear();
    old.resolve(empty ? new Uint8Array() : new Uint8Array([1, 1, 1])); await settle();
    expect(drawn.wave).not.toHaveBeenCalled();
    show(`explicit-retired-B-${empty}`, 4); await settle();
    expect(read).toHaveBeenCalledTimes(2);
    expect(drawn.wave).toHaveBeenLastCalledWith(expect.anything(), bytes, expect.any(Number), expect.any(Number), "3band", true, false, expect.anything());
  });
});


it.each([false, true])("two visible views share one bounded retry (still missing=%s)", async missing => {
  const old = deferred<Uint8Array>();
  const fresh = deferred<Uint8Array>();
  const bytes = new Uint8Array([90, 50, 20, 80, 40, 10]);
  const read = vi.fn<() => Promise<Uint8Array>>().mockReturnValueOnce(old.promise).mockReturnValueOnce(fresh.promise).mockResolvedValue(new Uint8Array());
  __setBackend({
    trackWaveform: (_id: string, kind: string) => kind === "bandsDetail" ? read() : Promise.resolve(new Uint8Array()),
    onAnalysisChanged: () => () => {},
    onAnalysisProgress: () => () => {},
  } as unknown as Backend);
  const show = (loadIntent: number) => act(() => root.render(<>
    {["a", "b"].map(deck => <WaveformDetail key={deck} trackId={`pending-two-views-${missing}`} loadIntent={loadIntent} progress={0.5} span={1} width={400} height={80} detail />)}
  </>));
  show(1); await settle();
  show(2); await settle();
  show(3); await settle(); // Only the most recent committed intents may retry.
  expect(read).toHaveBeenCalledTimes(1);
  old.resolve(new Uint8Array()); await settle();
  expect(read).toHaveBeenCalledTimes(2);
  fresh.resolve(missing ? new Uint8Array() : bytes); await settle();
  show(3); await settle();
  expect(read).toHaveBeenCalledTimes(2);
  if (missing) expect(drawn.wave).not.toHaveBeenCalled();
  else expect(drawn.wave).toHaveBeenCalledTimes(2);
});

it.each(["unmount", "pcm"] as const)("retires a pending retry on %s", async change => {
  const old = deferred<Uint8Array>();
  const read = vi.fn(() => old.promise);
  __setBackend({ trackWaveform: read, trackPcmWaveform: fetchPcm, onAnalysisChanged: () => () => {}, onAnalysisProgress: () => () => {} } as unknown as Backend);
  const show = (loadIntent: number, pcmMode = false) => act(() => root.render(
    <WaveformDetail trackId={`pending-retired-${change}`} loadIntent={loadIntent} progress={0.5} span={1} width={400} height={80} detail
      pcmWindow={pcmMode ? { fromMs: 0, toMs: 1000, drawFromMs: 0, drawToMs: 1000 } : undefined} />,
  ));
  show(1); await settle();
  show(2); await settle();
  if (change === "unmount") act(() => root.render(null));
  else { show(2, true); await settle(); }
  old.resolve(new Uint8Array()); await settle();
  expect(read).toHaveBeenCalledTimes(1);
  expect(drawn.wave).not.toHaveBeenCalled();
});

it("retires a pending retry when a newer analysis edition starts", async () => {
  const old = deferred<Uint8Array>();
  const fresh = deferred<Uint8Array>();
  const bytes = new Uint8Array([90, 50, 20, 80, 40, 10]);
  const read = vi.fn().mockReturnValueOnce(old.promise).mockReturnValueOnce(fresh.promise);
  let changed = (_id: string) => {};
  __setBackend({ trackWaveform: read,
    onAnalysisChanged: (listener: (id: string) => void) => { changed = listener; return () => {}; },
    onAnalysisProgress: () => () => {},
  } as unknown as Backend);
  const id = "pending-retired-edition";
  const show = (loadIntent: number) => act(() => root.render(
    <WaveformDetail trackId={id} loadIntent={loadIntent} progress={0.5} span={1} width={400} height={80} detail />,
  ));
  show(1); await settle();
  show(2); await settle();
  act(() => changed(id)); await settle();
  expect(read).toHaveBeenCalledTimes(2);
  old.resolve(new Uint8Array()); await settle();
  expect(read).toHaveBeenCalledTimes(2);
  fresh.resolve(bytes); await settle();
  expect(drawn.wave).toHaveBeenLastCalledWith(expect.anything(), bytes, expect.any(Number), expect.any(Number), "3band", true, false, expect.anything());
});


it("retires a queued retry when the palette changes", async () => {
  const old = deferred<Uint8Array>();
  const bytes = new Uint8Array([0xff, 0xff, 0xff, 0xff]);
  const read = vi.fn((_id: string, kind: string) => kind === "bandsDetail" ? old.promise : Promise.resolve(bytes));
  __setBackend({ trackWaveform: read, onAnalysisChanged: () => () => {}, onAnalysisProgress: () => () => {} } as unknown as Backend);
  const show = (loadIntent: number, color: "3band" | "rgb") => act(() => root.render(
    <PreferencesProvider value={{ preferences: { ...DEFAULT_PREFERENCES, view: { ...DEFAULT_PREFERENCES.view, waveformColor: color } }, update: () => {}, reset: () => {} }}>
      <WaveformDetail trackId="pending-palette-change" loadIntent={loadIntent} progress={0.5} span={1} width={400} height={80} detail />
    </PreferencesProvider>,
  ));
  show(1, "3band"); await settle();
  show(2, "3band"); await settle();
  show(2, "rgb"); await settle();
  drawn.wave.mockClear();
  old.resolve(new Uint8Array()); await settle();
  expect(read.mock.calls.map(([, kind]) => kind)).toEqual(["bandsDetail", "colourDetail"]);
  expect(drawn.wave).not.toHaveBeenCalled();
});


it("clears the old detail palette in the layout commit while the new tag loads", async () => {
  const bands = new Uint8Array(300).fill(0xff);
  const colour = new Uint8Array(200).fill(0xff);
  const pending = deferred<Uint8Array>();
  const read = vi.fn((_id: string, kind: string) => kind === "bandsDetail" ? Promise.resolve(bands) : pending.promise);
  __setBackend({
    trackWaveform: read,
    trackPcmWaveform: () => Promise.resolve(new Uint8Array()),
    onAnalysisChanged: () => () => {},
    onAnalysisProgress: () => () => {},
  } as unknown as Backend);

  let pixels: unknown = null;
  const layoutPixels: unknown[] = [];
  drawn.clear.mockImplementation(() => { pixels = null; });
  drawn.wave.mockImplementation((_ctx, _bytes, _width, _height, palette) => { pixels = palette; });
  function Deck({ color }: { color: "3band" | "rgb" }) {
    // The child has drawn into the canvas before the parent's layout effect.
    useLayoutEffect(() => { layoutPixels.push(pixels); }, [color]);
    return (
      <PreferencesProvider value={{ preferences: { ...DEFAULT_PREFERENCES, view: { ...DEFAULT_PREFERENCES.view, waveformColor: color } }, update: () => {}, reset: () => {} }}>
        <WaveformDetail trackId="loaded-palette-change" progress={0.5} span={1} width={400} height={80} detail />
      </PreferencesProvider>
    );
  }
  act(() => root.render(<Deck color="3band" />));
  await settle();
  expect(pixels).toBe("3band");

  drawn.wave.mockClear();
  act(() => root.render(<Deck color="rgb" />));
  await settle();
  expect(read.mock.calls.map(([, kind]) => kind)).toEqual(["bandsDetail", "colourDetail"]);
  expect(layoutPixels).toEqual([null, null]);
  expect(drawn.wave).not.toHaveBeenCalled();
  pending.resolve(colour);
  await settle();
  expect(pixels).toBe("rgb");
});
