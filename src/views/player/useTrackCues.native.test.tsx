/** @vitest-environment jsdom */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

import type { Cue, RowDto } from "@/ipc/types";

const { invoke, subscription } = vi.hoisted(() => ({
  invoke: vi.fn<(command: string, args?: unknown) => Promise<unknown>>(),
  subscription: {
    receive: undefined as ((event: { payload: string }) => void) | undefined,
    register: undefined as (() => void) | undefined,
    refuse: undefined as (() => void) | undefined,
  },
}));

vi.mock("@tauri-apps/api/core", () => ({ invoke }));
vi.mock("@tauri-apps/api/event", () => ({
  listen: (event: string, receive: (event: { payload: string }) => void) => {
    if (event !== "cues:changed") return Promise.resolve(() => {});
    return new Promise<() => void>((resolve, reject) => {
      subscription.refuse = () => { reject(new Error("listener unavailable")); };
      subscription.register = () => {
        subscription.receive = receive;
        resolve(() => { subscription.receive = undefined; });
      };
    });
  },
}));

vi.stubGlobal("__TAURI_INTERNALS__", {});
await import("@tauri-apps/api/event");
const { getBackend, __setBackend } = await import("@/ipc/client");
const native = await getBackend();
const { useTrackCues } = await import("./useTrackCues");
vi.unstubAllGlobals();

const track = { id: "42" } as RowDto;
const savedCue: Cue = {
  id: "765", positionMs: 4000, outMs: 0, letter: "A", memory: false, colour: null,
};

function Probe() {
  return <span>{useTrackCues(track).map((cue) => cue.id).join(",")}</span>;
}

let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  invoke.mockReset();
  __setBackend({ ...native, onLibraryChanged: () => () => {} });
  subscription.receive = undefined;
  subscription.register = undefined;
  subscription.refuse = undefined;
  host = document.createElement("div");
  root = createRoot(host);
});

afterEach(() => {
  act(() => { root.unmount(); });
  __setBackend(null);
  vi.unstubAllGlobals();
});

it.each(["add_cue", "delete_cue"] as const)("shows the result of %s when it commits while the native listener registers", async (edit) => {
  let cues = edit === "add_cue" ? [] : [savedCue];
  invoke.mockImplementation((command, args) => {
    if (command === "track_cues") {
      expect(args).toEqual({ track: track.id });
      return Promise.resolve(cues);
    }
    if (command === edit) {
      expect(args).toEqual(edit === "add_cue"
        ? { track: track.id, kind: { hot: "A" }, positionMs: 4000 }
        : { cue: savedCue.id });
      cues = edit === "add_cue" ? [savedCue] : [];
      subscription.receive?.({ payload: track.id });
      return Promise.resolve(edit === "add_cue" ? savedCue.id : undefined);
    }
    return Promise.reject(new Error(`Unexpected command ${command}`));
  });

  act(() => { root.render(<Probe />); });
  await act(async () => {
    await vi.waitFor(() => { expect(subscription.register).toBeDefined(); });
  });
  expect(subscription.receive).toBeUndefined();

  const backend = await getBackend();
  await act(async () => {
    if (edit === "add_cue") await backend.edits.addCue(track.id, { hot: "A" }, 4000);
    else await backend.edits.deleteCue(savedCue.id);
    subscription.register?.();
  });

  expect(host.textContent).toBe(edit === "add_cue" ? savedCue.id : "");
});

it("reads existing cues if native registration fails", async () => {
  invoke.mockResolvedValue([savedCue]);
  act(() => { root.render(<Probe />); });
  await act(async () => {
    await vi.waitFor(() => { expect(subscription.refuse).toBeDefined(); });
    subscription.refuse?.();
  });
  expect(invoke).toHaveBeenCalledExactlyOnceWith("track_cues", { track: track.id });
  expect(host.textContent).toBe(savedCue.id);
});

it("removes a delayed listener without reading cues after the deck unmounts", async () => {
  act(() => { root.render(<Probe />); });
  await act(async () => {
    await vi.waitFor(() => { expect(subscription.register).toBeDefined(); });
  });
  act(() => { root.render(null); });
  await act(async () => {
    subscription.register?.();
    await Promise.resolve();
  });
  expect(subscription.receive).toBeUndefined();
  expect(invoke).not.toHaveBeenCalled();
});
