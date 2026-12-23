// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { Backend, Device, TreeNode } from "@/ipc/types";
import { App } from "./App";

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean;
}

const held = vi.hoisted(() => ({
  backend: null as Backend | null,
  devices: [] as Device[],
  devicesChanged: null as (() => void) | null,
  exportPlaylist: vi.fn<Backend["exportPlaylist"]>(),
  script: null as Parameters<Backend["serveScripts"]>[0] | null,
  menuKind: "playlist",
  historyNode: null as TreeNode | null,
  menuChoice: null as (() => void) | null,
  currentExport: null as ((node: TreeNode, path: string) => void) | null,
  menuDevices: [] as { id: string; name: string }[],
}));

vi.mock("@/ipc/client", async (importOriginal) => {
  const original = await importOriginal<typeof import("@/ipc/client")>();
  const { createMockBackend } = await import("@/ipc/backend-mock");
  held.backend = createMockBackend({ trackCount: 1 });
  return { ...original, getBackend: () => Promise.resolve(held.backend) };
});

// Keep the menu choice created before a device refresh. The real TreeView
// route from a clicked row to onExport is covered in TreeView.test.tsx.
vi.mock("@/views/tree/TreeView", () => ({
  TreeView: (props: {
    deviceBusy: boolean;
    onExport: (node: TreeNode, path: string) => void;
    exportDevices: { id: string; name: string }[];
  }) => {
    held.menuDevices = props.exportDevices;
    held.currentExport = props.onExport;
    return <button data-device-busy={props.deviceBusy} onClick={() => {
      const clicked: TreeNode = held.menuKind === "history" && held.historyNode ? held.historyNode : held.menuKind === "collection"
        ? { id: "playlists", name: "Playlists", kind: "collection", depth: 0 }
        : { id: "playlist-clicked", name: "Clicked", kind: held.menuKind === "folder" ? "folder" : "playlist", depth: 0, childCount: 1 };
      const path = props.exportDevices[0]?.id;
      if (path) held.menuChoice = () => held.currentExport?.(clicked, path);
    }}>Open playlist export menu</button>;
  },
}));

vi.mock("@/views/statusbar/StatusBar", () => ({
  StatusBar: ({ activity, error, onShowLog }: { activity: string; error: string | null; onShowLog: () => void }) =>
    <div><span data-testid="activity">{activity}</span><span role="alert">{error && <button onClick={onShowLog}>{error}</button>}</span></div>,
}));

// Exercise App's own translated strings, without the DOM text localizer.
vi.mock("@/i18n", async () => {
  const { translate } = await vi.importActual<typeof import("@/i18n")>("@/i18n");
  const de = (await import("../../public/locales/de.json")).default;
  return {
    useTranslation: () => (text: string, values: Readonly<Record<string, string | number>> = {}) => {
      let result = translate(text, de);
      for (const [name, value] of Object.entries(values)) result = result.replaceAll(`{${name}}`, String(value));
      return result;
    },
  };
});

const device: Device = {
  name: "USB Test", path: "/Volumes/TEST", totalBytes: 1_000_000,
  freeBytes: 900_000, removable: true, volumeId: "test", export: null,
};

let host: HTMLDivElement;
let root: Root;

beforeEach(async () => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  vi.stubGlobal("ResizeObserver", class {
    observe() {}
    unobserve() {}
    disconnect() {}
  });
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
  vi.clearAllMocks();
  held.devices = [device];
  held.devicesChanged = null;
  held.menuKind = "playlist";
  held.menuChoice = null;
  held.currentExport = null;
  held.menuDevices = [];
  held.script = null;
  const { createMockBackend } = await import("@/ipc/backend-mock");
  held.backend = {
    ...createMockBackend({ trackCount: 1 }),
    listDevices: () => Promise.resolve(held.devices),
    onDevicesChanged: (listener) => { held.devicesChanged = listener; return () => { held.devicesChanged = null; }; },
    exportPlaylist: held.exportPlaylist,
    serveScripts: (handle) => { held.script = handle; return () => { held.script = null; }; },
  };
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

async function mountAndOpenMenu() {
  await act(async () => { root.render(<App />); await Promise.resolve(); });
  await act(async () => { await Promise.resolve(); });
  expect(held.menuDevices).toEqual([{ id: device.path, name: device.name }]);
  const open = [...host.querySelectorAll("button")].find((button) => button.textContent === "Open playlist export menu");
  expect(open).toBeDefined();
  act(() => { open?.click(); });
  expect(held.menuChoice).not.toBeNull();
}

it("refuses a destination removed after the playlist menu opens", async () => {
  await mountAndOpenMenu();
  held.devices = [];
  await act(async () => { held.devicesChanged?.(); await Promise.resolve(); });
  expect(held.menuDevices).toEqual([]);

  act(() => { held.menuChoice?.(); });
  expect(held.exportPlaylist).not.toHaveBeenCalled();
  expect(host.querySelector('[role="alert"]')?.textContent).toBe("Das Gerät ist nicht mehr verbunden.");
});

it("exports the clicked playlist to a current destination and reports translated progress", async () => {
  let finish: ((value: Awaited<ReturnType<Backend["exportPlaylist"]>>) => void) | undefined;
  held.exportPlaylist.mockImplementation(() => new Promise((resolve) => { finish = resolve; }));
  await mountAndOpenMenu();

  await act(async () => { held.menuChoice?.(); await Promise.resolve(); });
  expect(held.exportPlaylist).toHaveBeenCalledTimes(1);
  expect(held.exportPlaylist.mock.calls[0]?.slice(0, 2)).toEqual(["playlist-clicked", device.path]);
  expect(host.querySelector('[data-testid="activity"]')?.textContent).toBe("Ich schreibe an USB Test…");
  await act(async () => {
    finish?.({ tracks: 0, playlists: 1, bytesCopied: 0, analysisFiles: 0,
      reused: 0, removed: 0, tracksAdded: 0, tracksUpdated: 0,
      playlistsAdded: 1, playlistsRemoved: 0, skipped: [], failed: [], verified: true });
    await Promise.resolve();
  });
});


it.each(["same destination refused", "different destination succeeds"] as const)(
  "keeps device controls busy until the last direct export ends: %s",
  async (scenario) => {
    const success: Awaited<ReturnType<Backend["exportPlaylist"]>> = {
      tracks: 0, playlists: 1, bytesCopied: 0, analysisFiles: 0, reused: 0, removed: 0,
      tracksAdded: 0, tracksUpdated: 0, playlistsAdded: 1, playlistsRemoved: 0, skipped: [], failed: [], verified: true,
    };
    let finishFirst!: (report: typeof success) => void;
    held.exportPlaylist.mockImplementationOnce(() => new Promise<typeof success>((resolve) => { finishFirst = resolve; }));
    const second = scenario === "same destination refused" ? device : { ...device, path: "/Volumes/OTHER", name: "Other" };
    if (second === device) held.exportPlaylist.mockRejectedValueOnce(new Error("An export to this device is already running."));
    else held.exportPlaylist.mockResolvedValueOnce(success);
    await mountAndOpenMenu();
    const busy = () => host.querySelector("[data-device-busy]")?.getAttribute("data-device-busy");
    expect(busy()).toBe("false");

    await act(async () => { held.menuChoice?.(); await Promise.resolve(); });
    expect(held.exportPlaylist).toHaveBeenCalledTimes(1);
    expect(busy()).toBe("true");
    // Script requests are independent of the tree menu. Completing this
    // request must not re-enable eject/edit while the first is pending.
    await act(async () => {
      const reply = await held.script?.({ id: 2, action: "export", args: { playlist: "second", device: second } });
      if (second === device) expect(reply).toEqual({ error: "An export to this device is already running." });
      else expect(reply).not.toHaveProperty("error");
    });
    expect(held.exportPlaylist.mock.calls.map((c) => c[1])).toEqual([device.path, second.path]);
    expect(busy()).toBe("true");
    await act(async () => { finishFirst(success); await Promise.resolve(); });
    expect(busy()).toBe("false");
  },
);

it("exports the Playlists heading's top-level playlists and folders in turn through the folder path", async () => {
  held.menuKind = "collection";
  held.exportPlaylist.mockResolvedValue({ tracks: 0, playlists: 1, bytesCopied: 0, analysisFiles: 0,
    reused: 0, removed: 0, tracksAdded: 0, tracksUpdated: 0,
    playlistsAdded: 1, playlistsRemoved: 0, skipped: [], failed: [], verified: true });
  const tree = await held.backend!.playlistTree();
  const top = tree.slice(tree.findIndex((n) => n.kind === "collection") + 1).filter((n) => n.depth === 1 && ["playlist", "smartPlaylist", "folder"].includes(n.kind)).map((n) => n.id);
  expect(top.length).toBeGreaterThan(0);
  await mountAndOpenMenu();
  await act(async () => { held.menuChoice?.(); for (let i = 0; i < 10; i += 1) await Promise.resolve(); });
  expect(held.exportPlaylist.mock.calls.map((call: unknown[]) => call[0])).toEqual(top);
  expect(held.exportPlaylist.mock.calls.every((call) => call[1] === device.path)).toBe(true);
});

it("exports a History session under its own wire id, apart from library playlist ids (#513)", async () => {
  held.exportPlaylist.mockResolvedValue({ tracks: 1, playlists: 1, bytesCopied: 0, analysisFiles: 0,
    reused: 0, removed: 0, tracksAdded: 1, tracksUpdated: 0,
    playlistsAdded: 1, playlistsRemoved: 0, skipped: [], failed: [], verified: true });
  const tree = await held.backend!.playlistTree();
  held.historyNode = tree.find((n) => n.kind === "history" && n.expanded === undefined) ?? null;
  expect(held.historyNode).not.toBeNull();
  held.menuKind = "history";
  await mountAndOpenMenu();
  await act(async () => { held.menuChoice?.(); for (let i = 0; i < 10; i += 1) await Promise.resolve(); });
  expect(held.exportPlaylist).toHaveBeenCalledTimes(1);
  expect(held.exportPlaylist.mock.calls[0]?.slice(0, 2)).toEqual([`history:${held.historyNode?.id}`, device.path]);
});

it("never gives a History year or month the history wire id (#513)", async () => {
  const tree = await held.backend!.playlistTree();
  held.historyNode = tree.find((n) => n.kind === "history" && n.expanded !== undefined) ?? null;
  expect(held.historyNode).not.toBeNull();
  held.menuKind = "history";
  await mountAndOpenMenu();
  await act(async () => { held.menuChoice?.(); for (let i = 0; i < 10; i += 1) await Promise.resolve(); });
  expect(String(held.exportPlaylist.mock.calls[0]?.[0] ?? "")).not.toMatch(/^history:/);
});

it.each(["folder", "playlist"] as const)("retains %s export failure and log access until the next export action", async (kind) => {
  held.menuKind = kind;
  held.exportPlaylist.mockRejectedValueOnce(new Error("Owned USB export failure: Ànne / &"));
  await mountAndOpenMenu();
  vi.useFakeTimers();
  await act(async () => { held.menuChoice?.(); await Promise.resolve(); });
  expect(held.exportPlaylist).toHaveBeenCalledTimes(1);
  expect(held.exportPlaylist.mock.calls[0]?.slice(0, 2)).toEqual(["playlist-clicked", device.path]);
  expect(host.querySelector('[role="alert"]')?.textContent).toBe("Owned USB export failure: Ànne / &");
  await act(async () => { await vi.advanceTimersByTimeAsync(9999); });
  expect(host.querySelector('[role="alert"]')?.textContent).toBe("Owned USB export failure: Ànne / &");
  await act(async () => { await vi.advanceTimersByTimeAsync(60_000); });
  expect(host.querySelector('[role="alert"]')?.textContent).toBe("Owned USB export failure: Ànne / &");
  expect(held.exportPlaylist).toHaveBeenCalledTimes(1);
  const openLog = vi.spyOn(held.backend!, "openLogWindow").mockResolvedValue(true);
  await act(async () => { host.querySelector<HTMLButtonElement>('[role="alert"] button')?.click(); await Promise.resolve(); });
  expect(openLog).toHaveBeenCalledTimes(1);
  expect(host.querySelector('[role="alert"]')?.textContent).toBe("Owned USB export failure: Ànne / &");
  held.exportPlaylist.mockImplementationOnce(() => new Promise(() => {}));
  await act(async () => { held.menuChoice?.(); await Promise.resolve(); });
  expect(held.exportPlaylist).toHaveBeenCalledTimes(2);
  expect(host.querySelector('[role="alert"]')?.textContent).toBe("");
  expect(host.querySelector('[data-testid="activity"]')?.textContent).toBe("Ich schreibe an USB Test…");
});


it("keeps an ordinary refusal on its existing timeout", async () => {
  await mountAndOpenMenu();
  vi.useFakeTimers();
  held.devices = [];
  await act(async () => { held.devicesChanged?.(); await Promise.resolve(); });
  act(() => { held.menuChoice?.(); });
  expect(host.querySelector('[role="alert"]')?.textContent).toBe("Das Gerät ist nicht mehr verbunden.");
  await act(async () => { await vi.advanceTimersByTimeAsync(10_001); });
  expect(host.querySelector('[role="alert"]')?.textContent).toBe("");
});

it("keeps stopped exports on the existing success-note timeout", async () => {
  held.exportPlaylist.mockRejectedValueOnce({ kind: "cancelled" });
  await mountAndOpenMenu();
  vi.useFakeTimers();
  await act(async () => { held.menuChoice?.(); await Promise.resolve(); });
  expect(host.querySelector('[role="alert"]')?.textContent).toBe("");
  expect(host.querySelector('[data-testid="activity"]')?.textContent).toBe("Export stopped.");
  await act(async () => { await vi.advanceTimersByTimeAsync(4001); });
  expect(host.querySelector('[data-testid="activity"]')?.textContent).toBe("");
});

it("keeps AppleScript export errors and replies on their existing path", async () => {
  held.exportPlaylist.mockRejectedValueOnce(new Error("Script export refused"));
  await mountAndOpenMenu();
  vi.useFakeTimers();
  let reply: Awaited<ReturnType<Parameters<Backend["serveScripts"]>[0]>> | undefined;
  await act(async () => { reply = await held.script?.({ id: 1, action: "export", args: { playlist: "script-playlist", device } }); });
  expect(reply).toEqual({ error: "Script export refused" });
  expect(host.querySelector('[role="alert"]')?.textContent).toBe("Script export refused");
  await act(async () => { await vi.advanceTimersByTimeAsync(10_001); });
  expect(host.querySelector('[role="alert"]')?.textContent).toBe("");
});


it("does not retain a device refresh error after a successful direct export", async () => {
  held.exportPlaylist.mockResolvedValueOnce({ tracks: 0, playlists: 1, bytesCopied: 0, analysisFiles: 0,
    reused: 0, removed: 0, tracksAdded: 0, tracksUpdated: 0,
    playlistsAdded: 1, playlistsRemoved: 0, skipped: [], failed: [], verified: true });
  await mountAndOpenMenu();
  vi.spyOn(held.backend!, "listDevices").mockRejectedValueOnce(new Error("Refresh refused"));
  vi.useFakeTimers();
  await act(async () => { held.menuChoice?.(); await Promise.resolve(); });
  expect(host.querySelector('[role="alert"]')?.textContent).toBe("Refresh refused");
  await act(async () => { await vi.advanceTimersByTimeAsync(10_001); });
  expect(host.querySelector('[role="alert"]')?.textContent).toBe("");
});
