/** @vitest-environment jsdom */
import { act, startTransition, StrictMode, Suspense } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { __setBackend } from "@/ipc/client";
import type { Backend, GridState, GridEdit, GridEditOptions, DeviceTrackSource } from "@/ipc/types";
import { SHIFT_MS, HELD_SHIFT_MS, MAX_STRETCH_MS } from "@/lib/gridEdit";
import { useGridEditor, type GridEditorActions } from "./useGridEditor";

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean;
}

/** A grid the panel is happy with: 128.00 BPM over four hundred beats. */
const gridState = (patch: Partial<GridState> = {}): GridState => ({
  bpmX100: 12_800,
  beats: 400,
  canUndo: false,
  canRedo: false,
  locked: false,
  ...patch,
});

let host: HTMLDivElement;
let root: Root;
/** What the hook returned on the last render. */
let grid: GridEditorActions;
/** The playhead the panel reads when a button goes down, in milliseconds. */
let playhead: number;
/** `performance.now()`, moved by hand so a tap run is exact. */
let clock: number;
let setState: ReturnType<typeof vi.fn>;
let onError: ReturnType<typeof vi.fn>;
let confirm: ReturnType<typeof vi.fn>;
let onNudge: ReturnType<typeof vi.fn>;
let edits: {
  gridEdit: ReturnType<typeof vi.fn>;
  gridUndo: ReturnType<typeof vi.fn>;
  gridRedo: ReturnType<typeof vi.fn>;
  gridLock: ReturnType<typeof vi.fn>;
};

interface ProbeProps {
  deviceSource?: DeviceTrackSource | undefined;
  trackId: string | null;
  state: GridState | null;
  readOnly: boolean;
  dynamic?: boolean;
  suspend?: boolean;
}

/** Mounts the hook and hands the test what it returned. */
const never = new Promise<void>(() => {});

function Probe({ trackId, deviceSource, state, readOnly, dynamic = false, suspend = false }: ProbeProps) {
  grid = useGridEditor({
    trackId, deviceSource,
    deck: "a",
    state,
    setState,
    positionMs: () => playhead,
    readOnly,
    onError,
    isDynamicFrom: () => dynamic,
    onNudge,
  });
  // A speculative render reaches the hook before suspending.
  // eslint-disable-next-line @typescript-eslint/only-throw-error
  if (suspend) throw never;
  return null;
}

function mount(props: Partial<ProbeProps> = {}) {
  const full: ProbeProps = { trackId: "t1", state: gridState(), readOnly: false, ...props };
  act(() => {
    root.render(<Suspense fallback={null}><Probe {...full} /></Suspense>);
  });
}

/**
 * Lets the writes a button fires off reach the backend and come back. Every
 * step of `run` is a microtask — the backend is already resolved here — so a
 * few turns of the queue is the whole round trip.
 */
const settle = () =>
  act(async () => {
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
  });

/** Moves the clock and the timers together, the way time actually passes. */
function tick(ms: number) {
  clock += ms;
  act(() => {
    vi.advanceTimersByTime(ms);
  });
}

beforeEach(() => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  vi.useFakeTimers();
  clock = 1_000;
  vi.spyOn(performance, "now").mockImplementation(() => clock);
  playhead = 0;
  setState = vi.fn();
  onError = vi.fn();
  onNudge = vi.fn();
  edits = {
    gridEdit: vi.fn(() => Promise.resolve(gridState())),
    gridUndo: vi.fn(() => Promise.resolve(gridState())),
    gridRedo: vi.fn(() => Promise.resolve(gridState())),
    gridLock: vi.fn(() => Promise.resolve(gridState())),
  };
  confirm = vi.fn(() => Promise.resolve(true));
  __setBackend({ edits, confirm } as unknown as Backend);
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  __setBackend(null);
  vi.restoreAllMocks();
  vi.useRealTimers();
});

describe("recovered grid control behavior", () => {
  it("sends click and held shifts and stretches with the playhead", async () => {
    mount(); playhead = 2500;
    act(() => grid.shift(-1)); await settle();
    act(() => grid.shift(1, true)); await settle();
    act(() => grid.stretch(1)); await settle();
    expect(edits.gridEdit.mock.calls.map(call => call[1] as GridEdit)).toEqual([
      { kind: "nudge", ms: -SHIFT_MS }, { kind: "nudge", ms: HELD_SHIFT_MS },
      { kind: "stretch", byMs: -1, timeMs: 2500 },
    ]);
  });
  it("plays each shift at once and saves the presses made during a save as one", async () => {
    let finish: (state: GridState) => void = () => {};
    edits.gridEdit.mockImplementationOnce(() => new Promise<GridState>(resolve => { finish = resolve; }));
    mount();
    act(() => grid.shift(1)); await settle();
    expect(grid.nudging).toBe(true);
    act(() => { grid.shift(1, true); grid.shift(1, true); grid.shift(-1); });
    expect(onNudge.mock.calls.map(call => call[0] as number)).toEqual([SHIFT_MS, HELD_SHIFT_MS, HELD_SHIFT_MS, -SHIFT_MS]);
    await settle();
    expect(edits.gridEdit).toHaveBeenCalledTimes(1);
    act(() => finish(gridState())); await settle();
    expect(edits.gridEdit.mock.calls.map(call => call[1] as GridEdit)).toEqual([
      { kind: "nudge", ms: SHIFT_MS }, { kind: "nudge", ms: 2 * HELD_SHIFT_MS - SHIFT_MS },
    ]);
    expect(edits.gridEdit.mock.calls.every(call => (call[2] as { deck?: string }).deck === undefined)).toBe(true);
    expect(grid.nudging).toBe(false);
  });
  it("stops saving a held stretch soon after release, however slow the save (#196)", async () => {
    // A stretch save rewrites both analysis files and the tempo row, then
    // re-reads the library; on Linux that took longer than a repeat, so each
    // held repeat queued one more save and the grid went on widening for
    // seconds after the button was let go.
    const SAVE_MS = 350;
    edits.gridEdit.mockImplementation(() => new Promise<GridState>(resolve => { setTimeout(() => resolve(gridState()), SAVE_MS); }));
    mount(); playhead = 2500;
    act(() => grid.stretch(1));
    const repeats = 20;
    for (let i = 0; i < repeats; i++) {
      await act(async () => { await vi.advanceTimersByTimeAsync(100); });
      playhead += 100;
      act(() => grid.stretch(1, true));
    }
    const atRelease = edits.gridEdit.mock.calls.length;
    await act(async () => { await vi.advanceTimersByTimeAsync(SAVE_MS * 30); });
    const sent = edits.gridEdit.mock.calls.map(call => call[1] as Extract<GridEdit, { kind: "stretch" }>);
    // One save in flight and one batch behind it, at most, at release.
    expect(sent.length - atRelease).toBeLessThanOrEqual(2);
    expect(sent.length).toBeLessThan(repeats / 2);
    // Every press counted, against the beat that was under the playhead.
    expect(sent.reduce((sum, edit) => sum + edit.byMs, 0)).toBe(-(SHIFT_MS + repeats * HELD_SHIFT_MS));
    expect(sent[0]).toEqual({ kind: "stretch", byMs: -SHIFT_MS, timeMs: 2500 });
    // Undo is unchanged: like a held shift, the saves carry no transaction.
    expect(edits.gridEdit.mock.calls.every(call => (call[2] as GridEditOptions).transaction === undefined)).toBe(true);
  });
  it("starts a new stretch batch past the most one save moves a beat", async () => {
    let finish: (state: GridState) => void = () => {};
    edits.gridEdit.mockImplementationOnce(() => new Promise<GridState>(resolve => { finish = resolve; }));
    mount();
    act(() => grid.stretch(-1)); await settle();
    act(() => { for (let i = 0; i < 15; i++) grid.stretch(-1, true); });
    act(() => finish(gridState())); await settle(); await settle(); await settle();
    expect(edits.gridEdit.mock.calls.map(call => (call[1] as Extract<GridEdit, { kind: "stretch" }>).byMs)).toEqual([SHIFT_MS, MAX_STRETCH_MS, 30]);
  });
  it("saves nothing when the presses cancel out", async () => {
    mount();
    act(() => { grid.shift(1); grid.shift(-1); }); await settle();
    expect(edits.gridEdit).not.toHaveBeenCalled();
    expect(grid.nudging).toBe(false);
  });
  it("aligns from here, suppresses whole-grid controls, and clears scope without a write", async () => {
    mount(); playhead = 2400;
    act(() => grid.adjustFrom()); await settle();
    expect(grid.fromMs).toBe(2400);
    expect(edits.gridEdit).toHaveBeenLastCalledWith("t1", { kind: "align", timeMs: 2400 }, { deck: "a", fromMs: 2400 });
    act(() => { grid.mark(); grid.shift(1); grid.tap(); }); await settle();
    expect(edits.gridEdit).toHaveBeenCalledTimes(1);
    act(() => grid.adjustAll()); await settle();
    expect(grid.fromMs).toBeNull();
    expect(edits.gridEdit).toHaveBeenCalledTimes(1);
  });
  it("applies the second tap immediately and groups subsequent taps", async () => {
    mount(); playhead = 1300;
    act(() => grid.tap()); await settle();
    expect(edits.gridEdit).not.toHaveBeenCalled();
    tick(500); act(() => grid.tap()); await settle();
    expect(edits.gridEdit.mock.calls[0]?.[1]).toEqual({ kind: "tap", bpm: 120, anchorMs: 1300 });
    tick(500); act(() => grid.tap()); await settle();
    expect(edits.gridEdit.mock.calls[1]?.[2].transaction).toBe(edits.gridEdit.mock.calls[0]?.[2].transaction);
    tick(751); await settle();
    expect(grid.tapBpmX100).toBeNull();
    expect(edits.gridEdit).toHaveBeenCalledTimes(2);
  });
  it("validates typed BPM and sends a tempo edit", async () => {
    mount(); act(() => { grid.setBpm("0"); grid.setBpm("20"); grid.setBpm("500"); }); await settle();
    expect(edits.gridEdit).not.toHaveBeenCalled();
    act(() => grid.setBpm("128.5")); await settle();
    expect(edits.gridEdit.mock.calls[0]?.[1]).toEqual({ kind: "tempo", bpmX100: 12850, anchorMs: 0 });
  });
  it("refuses edits and lock changes in a read-only library", async () => {
    mount({readOnly: true});
    act(() => { grid.double(); grid.mark(); grid.tap(); grid.toggleLock(); }); await settle();
    expect(edits.gridEdit).not.toHaveBeenCalled(); expect(edits.gridLock).not.toHaveBeenCalled();
  });
  it("allows unlocking a locked grid but refuses edits", async () => {
    mount({state: gridState({locked: true})});
    act(() => { grid.double(); grid.mark(); grid.toggleLock(); }); await settle();
    expect(edits.gridEdit).not.toHaveBeenCalled(); expect(edits.gridLock).toHaveBeenCalledWith("t1", false);
  });
  it("edits a Devices tree track's grid but never sets its lock (#660)", async () => {
    mount({ trackId: "file:/Volumes/TEST/Contents/a.mp3", state: gridState({ lockable: false }) });
    expect(grid.canEdit).toBe(true);
    act(() => { grid.double(); grid.toggleLock(); }); await settle();
    expect(edits.gridEdit.mock.calls[0]?.[0]).toBe("file:/Volumes/TEST/Contents/a.mp3");
    expect(edits.gridLock).not.toHaveBeenCalled();
  });
  it("the downbeat button keeps its existing edit and loaded device source", async () => {
    const source: DeviceTrackSource = { path: "/Volumes/TEST", format: "oneLibrary", trackId: 7 };
    const id = "file:/Volumes/TEST/Contents/a.mp3";
    mount({ trackId: id, deviceSource: source, state: gridState({ lockable: false }) });
    playhead = 1600;
    act(() => grid.mark()); await settle();
    expect(edits.gridEdit).toHaveBeenCalledWith(id, { kind: "downbeat", timeMs: 1600 }, { deck: "a", deviceSource: source });
  });
  it("the 1st bar button sends Set 1st Bar at the playhead, and not while adjusting from a beat", async () => {
    mount();
    playhead = 2100;
    act(() => grid.firstBar()); await settle();
    expect(edits.gridEdit).toHaveBeenCalledWith("t1", { kind: "firstBar", timeMs: 2100 }, { deck: "a" });
    edits.gridEdit.mockClear();
    act(() => grid.adjustFrom()); await settle();
    edits.gridEdit.mockClear();
    act(() => grid.firstBar()); await settle();
    expect(edits.gridEdit).not.toHaveBeenCalled();
  });
  it("binds edit, undo and redo to the loaded device row", async () => {
    const source: DeviceTrackSource = { path: "/Volumes/TEST", format: "oneLibrary", trackId: 7 };
    mount({ trackId: "file:/Volumes/TEST/Contents/a.mp3", deviceSource: source, state: gridState({ lockable: false }) });
    act(() => grid.double()); await settle();
    expect(edits.gridEdit.mock.calls[0]?.[2]).toMatchObject({ deviceSource: source });
    act(() => grid.undo()); await settle();
    act(() => grid.redo()); await settle();
    expect(edits.gridUndo).toHaveBeenCalledWith("file:/Volumes/TEST/Contents/a.mp3", "a", source);
    expect(edits.gridRedo).toHaveBeenCalledWith("file:/Volumes/TEST/Contents/a.mp3", "a", source);
  });

  it("drops a queued edit when the same audio switches device libraries", async () => {
    const path = "/Volumes/TEST";
    const id = "file:/Volumes/TEST/Contents/a.mp3";
    mount({ trackId: id, deviceSource: { path, format: "deviceLibrary", trackId: 1 } });
    act(() => grid.double());
    mount({ trackId: id, deviceSource: { path, format: "oneLibrary", trackId: 9 } });
    await settle();
    expect(edits.gridEdit).not.toHaveBeenCalled();
  });

  it("binds a held device-grid shift to the loaded row without a stale deck reset", async () => {
    const source: DeviceTrackSource = { path: "/Volumes/TEST", format: "oneLibrary", trackId: 7 };
    mount({ trackId: "file:/Volumes/TEST/Contents/a.mp3", deviceSource: source });
    act(() => grid.shift(1, true)); await settle();
    expect(edits.gridEdit).toHaveBeenCalledWith("file:/Volumes/TEST/Contents/a.mp3",
      { kind: "nudge", ms: HELD_SHIFT_MS }, { deviceSource: source });
    expect((edits.gridEdit.mock.calls[0]?.[2] as GridEditOptions).deck).toBeUndefined();
  });

  it("does not send a queued device-grid shift after switching libraries", async () => {
    const path = "/Volumes/TEST", id = "file:/Volumes/TEST/Contents/a.mp3";
    mount({ trackId: id, deviceSource: { path, format: "deviceLibrary", trackId: 1 } });
    act(() => grid.shift(1));
    mount({ trackId: id, deviceSource: { path, format: "oneLibrary", trackId: 9 } });
    await settle();
    expect(edits.gridEdit).not.toHaveBeenCalled();
    expect(grid.nudging).toBe(false);
  });

  it("clears scope when loading another track", async () => {
    mount(); act(() => grid.adjustFrom()); await settle();
    mount({trackId: "t2"}); expect(grid.fromMs).toBeNull();
  });
  it("asks through the backend's dialog before flattening tempo changes", async () => {
    // window.confirm is answered Cancel by WKWebView on macOS (issue #86).
    const native = vi.spyOn(window, "confirm").mockReturnValue(false);
    mount({ dynamic: true });
    act(() => grid.setBpm("128")); await settle(); await settle();
    expect(native).not.toHaveBeenCalled();
    expect(confirm).toHaveBeenCalledWith("This section has tempo changes. Replace them with a constant tempo?");
    expect(edits.gridEdit).toHaveBeenLastCalledWith("t1", { kind: "tempo", bpmX100: 12800, anchorMs: 0 }, { deck: "a", allowDynamic: true });
    confirm.mockResolvedValue(false);
    act(() => grid.stretch(1)); await settle(); await settle();
    expect(edits.gridEdit).toHaveBeenCalledTimes(1);
  });
  it("sends a playhead before the track's start as its start", async () => {
    // The deck can sit up to five seconds before zero; the command takes
    // unsigned milliseconds (#107: "set 1st beat" there failed to save).
    mount(); playhead = -1234.4;
    act(() => { grid.mark(); grid.align(); grid.stretch(1); }); await settle(); await settle(); await settle();
    expect(edits.gridEdit.mock.calls.map(call => call[1] as GridEdit)).toEqual([
      { kind: "downbeat", timeMs: 0 }, { kind: "align", timeMs: 0 }, { kind: "stretch", byMs: -1, timeMs: 0 },
    ]);
    act(() => grid.adjustFrom()); await settle();
    expect(edits.gridEdit).toHaveBeenLastCalledWith("t1", { kind: "align", timeMs: 0 }, { deck: "a", fromMs: 0 });
    act(() => grid.adjustAll());
    act(() => grid.tap()); tick(500); act(() => grid.tap()); await settle();
    expect(edits.gridEdit.mock.calls.at(-1)?.[1]).toEqual({ kind: "tap", bpm: 120, anchorMs: 0 });
  });
  it("says why a call Tauri refused before any command ran", async () => {
    // Tauri rejects with a bare string, e.g. for a plugin command it does not
    // register; that used to read as "The beat grid could not be saved." (#107).
    edits.gridEdit.mockRejectedValue("Command confirm not found"); mount();
    act(() => grid.double()); await settle(); expect(onError).toHaveBeenCalledWith("Command confirm not found");
  });
  it("reports failed writes", async () => {
    edits.gridEdit.mockRejectedValue({message: "write failed"}); mount();
    act(() => grid.double()); await settle(); expect(onError).toHaveBeenCalledWith("write failed");
  });
  it("retains the native reason when a grid publication is refused", async () => {
    edits.gridEdit.mockRejectedValue({ message: "Could not update USB.", detail: "The paired row changed." }); mount();
    act(() => grid.double()); await settle();
    expect(onError).toHaveBeenCalledWith("Could not update USB. The paired row changed.");
  });
});


describe("grid edit session ownership", () => {
  it("retires queued edits and returned state across A to B to A", async () => {
    let finish: (state: GridState) => void = () => {};
    edits.gridEdit.mockImplementationOnce(() => new Promise<GridState>(resolve => { finish = resolve; }));
    mount(); act(() => grid.double()); await settle();
    act(() => grid.halve());
    mount({ trackId: "t2" }); mount();
    setState.mockClear(); onError.mockClear();
    await act(async () => { finish(gridState({ bpmX100: 25600 })); await Promise.resolve(); }); await settle();
    expect(edits.gridEdit).toHaveBeenCalledTimes(1);
    expect(setState).not.toHaveBeenCalled();
    expect(onError).not.toHaveBeenCalled();
    act(() => grid.halve()); await settle();
    expect(edits.gridEdit).toHaveBeenCalledTimes(2);
    expect(setState).toHaveBeenCalledTimes(1);
  });

  it("does not report an old failure to the returned A session", async () => {
    let fail: (error: Error) => void = () => {};
    edits.gridEdit.mockImplementationOnce(() => new Promise<GridState>((_resolve, reject) => { fail = reject; }));
    mount(); act(() => grid.double()); await settle();
    mount({ trackId: "t2" }); mount(); onError.mockClear();
    await act(async () => { fail(new Error("old grid failure")); await Promise.resolve(); }); await settle();
    expect(onError).not.toHaveBeenCalled();
  });

  it("keeps committed A active when a B render is abandoned", async () => {
    mount();
    const committed = grid;
    await act(async () => {
      startTransition(() => root.render(<Suspense fallback={null}><Probe
        trackId="t2" state={gridState()} readOnly={false} suspend
      /></Suspense>));
      await Promise.resolve();
    });
    act(() => committed.double()); await settle();
    expect(edits.gridEdit).toHaveBeenCalledWith("t1", { kind: "double" }, { deck: "a" });
    expect(setState).toHaveBeenCalledTimes(1);
  });

  it("does not notify after unmount", async () => {
    let finish: (state: GridState) => void = () => {};
    edits.gridEdit.mockImplementationOnce(() => new Promise<GridState>(resolve => { finish = resolve; }));
    mount(); act(() => grid.double()); await settle();
    act(() => root.render(null)); setState.mockClear(); onError.mockClear();
    await act(async () => { finish(gridState()); await Promise.resolve(); }); await settle();
    expect(setState).not.toHaveBeenCalled();
    expect(onError).not.toHaveBeenCalled();
  });
  it("does not clear a newer session's validation error when an old edit succeeds", async () => {
    let finish: (state: GridState) => void = () => {};
    edits.gridEdit.mockImplementationOnce(() => new Promise<GridState>(resolve => { finish = resolve; }));
    mount(); act(() => grid.double()); await settle();
    mount({ trackId: "t2" }); mount();
    act(() => grid.setBpm("wrong"));
    expect(onError).toHaveBeenLastCalledWith("Enter a BPM from 40 to 499.");
    onError.mockClear();
    await act(async () => { finish(gridState()); await Promise.resolve(); }); await settle();
    expect(onError).not.toHaveBeenCalled();
  });

  it("retires retained callbacks across A to B to A", async () => {
    mount(); const old = grid.double;
    mount({ trackId: "t2" }); mount();
    act(() => old()); await settle();
    expect(edits.gridEdit).not.toHaveBeenCalled();
    act(() => grid.double()); await settle();
    expect(edits.gridEdit).toHaveBeenCalledTimes(1);
  });

  it("does not dispatch after the old session's delayed confirmation", async () => {
    let finish: (allowed: boolean) => void = () => {};
    confirm.mockImplementationOnce(() => new Promise<boolean>(resolve => { finish = resolve; }));
    mount({ dynamic: true }); act(() => grid.setBpm("128")); await settle();
    expect(confirm).toHaveBeenCalledTimes(1);
    mount({ trackId: "t2" }); mount({ dynamic: true });
    await act(async () => { finish(true); await Promise.resolve(); }); await settle();
    expect(edits.gridEdit).not.toHaveBeenCalled();
  });

  it("keeps the committed session usable through StrictMode setup and cleanup", async () => {
    act(() => root.render(<StrictMode><Suspense fallback={null}><Probe
      trackId="t1" state={gridState()} readOnly={false}
    /></Suspense></StrictMode>));
    act(() => grid.double()); await settle();
    expect(edits.gridEdit).toHaveBeenCalledTimes(1);
    expect(setState).toHaveBeenCalledTimes(1);
    expect(onError).toHaveBeenLastCalledWith(null);
  });

  it("retired local controls cannot nudge, validate, tap, or change scope on fresh A", async () => {
    mount(); const old = grid;
    mount({ trackId: "t2" }); mount();
    playhead = 1400;
    act(() => grid.adjustFrom()); await settle();
    expect(grid.fromMs).toBe(1400);
    setState.mockClear(); onError.mockClear(); onNudge.mockClear(); edits.gridEdit.mockClear();
    act(() => { old.shift(1); old.setBpm("bad"); old.tap(); old.adjustAll(); });
    await settle();
    expect(onNudge).not.toHaveBeenCalled();
    expect(onError).not.toHaveBeenCalled();
    expect(grid.nudging).toBe(false);
    expect(grid.fromMs).toBe(1400);
    expect(edits.gridEdit).not.toHaveBeenCalled();
    act(() => grid.adjustAll());
    act(() => grid.tap()); tick(500); act(() => grid.tap()); await settle();
    expect(grid.tapBpmX100).toBe(12000);
  });

  it("a retired stretch cannot join the fresh session's waiting batch", async () => {
    mount(); const old = grid;
    mount({ trackId: "t2" }); mount();
    let finish: (state: GridState) => void = () => {};
    edits.gridEdit.mockImplementationOnce(() => new Promise<GridState>(resolve => { finish = resolve; }));
    act(() => grid.double()); await settle();
    act(() => { grid.stretch(1); old.stretch(1); });
    await act(async () => { finish(gridState()); await Promise.resolve(); }); await settle();
    expect(edits.gridEdit.mock.calls.map(call => call[1] as GridEdit)).toEqual([
      { kind: "double" }, { kind: "stretch", byMs: -1, timeMs: 0 },
    ]);
  });

  it.each(["protection", "lock"] as const)("rechecks current %s before a delayed tempo confirmation writes", async restriction => {
    let finish: (allowed: boolean) => void = () => {};
    confirm.mockImplementationOnce(() => new Promise<boolean>(resolve => { finish = resolve; }));
    mount({ dynamic: true }); act(() => grid.setBpm("128")); await settle();
    mount({ dynamic: true, readOnly: restriction === "protection", state: gridState({ locked: restriction === "lock" }) });
    await act(async () => { finish(true); await Promise.resolve(); }); await settle();
    expect(edits.gridEdit).not.toHaveBeenCalled();
  });

  it("retires a protected queue and allows fresh nudge and stretch after unprotecting", async () => {
    let finish: (state: GridState) => void = () => {};
    edits.gridEdit.mockImplementationOnce(() => new Promise<GridState>(resolve => { finish = resolve; }));
    mount(); act(() => grid.shift(1)); await settle();
    act(() => { grid.shift(1); grid.stretch(1); });
    mount({ readOnly: true });
    expect(grid.nudging).toBe(false);
    mount();
    await act(async () => { finish(gridState()); await Promise.resolve(); }); await settle();
    expect(edits.gridEdit).toHaveBeenCalledTimes(1);
    act(() => grid.shift(-1)); await settle();
    expect(grid.nudging).toBe(false);
    act(() => grid.stretch(-1)); await settle();
    expect(edits.gridEdit.mock.calls.map(call => call[1] as GridEdit)).toEqual([
      { kind: "nudge", ms: SHIFT_MS }, { kind: "nudge", ms: -SHIFT_MS },
      { kind: "stretch", byMs: 1, timeMs: 0 },
    ]);
  });

  it("retains Adjust from scope across protection changes and allows unlocking", async () => {
    mount(); playhead = 900; act(() => grid.adjustFrom()); await settle();
    mount({ readOnly: true }); mount();
    expect(grid.fromMs).toBe(900);
    mount({ state: gridState({ locked: true }) });
    act(() => grid.toggleLock()); await settle();
    expect(edits.gridLock).toHaveBeenCalledWith("t1", false);
  });

});
