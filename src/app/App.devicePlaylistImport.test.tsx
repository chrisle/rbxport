// @vitest-environment jsdom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import type { Backend, DevicePlaylistImportPlan, TreeNode } from "@/ipc/types";
import { deviceNodeId } from "@/lib/deviceLibrary";
import { loadPreferences, savePreferences } from "@/lib/preferences";
import { App } from "./App";

const mocks = vi.hoisted(() => ({
  importPlaylist: vi.fn<Backend["devicePlaylistImport"]>(),
  importPlan: vi.fn<Backend["devicePlaylistImportPlan"]>(),
  pickFolder: vi.fn<Backend["pickFolder"]>(),
}));

vi.mock("@/ipc/client", async (importOriginal) => {
  const original = await importOriginal<typeof import("@/ipc/client")>();
  const { createMockBackend } = await import("@/ipc/backend-mock");
  const backend = {
    ...createMockBackend({ trackCount: 1 }),
    devicePlaylistImport: mocks.importPlaylist,
    devicePlaylistImportPlan: mocks.importPlan,
    pickFolder: mocks.pickFolder,
  };
  return { ...original, getBackend: () => Promise.resolve(backend) };
});

const playlist: TreeNode = {
  id: deviceNodeId({ path: "/Volumes/TEST", format: "deviceLibrary", role: "node", id: "1" }),
  kind: "devicePlaylist", name: "Test Set", depth: 0, childCount: 0,
};

vi.mock("@/views/tree/TreeView", () => ({
  TreeView: ({ onDeviceImport }: { onDeviceImport: (node: TreeNode) => void }) =>
    <button onClick={() => onDeviceImport(playlist)}>Import USB test playlist</button>,
}));

vi.mock("@/views/statusbar/StatusBar", () => ({
  StatusBar: ({ activity, error }: { activity: string; error: string | null }) =>
    <div role="status">{error ?? activity}</div>,
}));

it.each([0, 1, 2])("reports %i analysis failures without saying reused audio was left out", async (analysisFailed) => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("ResizeObserver", class {
    observe() {}
    unobserve() {}
    disconnect() {}
  });
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
  const originalPrefs = loadPreferences();
  savePreferences({ ...originalPrefs, advanced: { ...originalPrefs.advanced, deviceImportMissing: "copy" } });
  mocks.importPlaylist.mockResolvedValueOnce({
    id: "imported", name: "Test Set", renamed: false, tracks: 3, missing: 3, copied: 0,
    analysed: 3 - analysisFailed, analysisFailed, cancelled: false,
  });
  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  try {
    await act(async () => { root.render(<App />); await Promise.resolve(); });
    const button = Array.from(host.querySelectorAll("button")).find((item) => item.textContent === "Import USB test playlist");
    expect(button).toBeDefined();
    await act(async () => { button?.click(); await Promise.resolve(); });
    const failure = analysisFailed === 0 ? "" : ` Could not import analysis for ${analysisFailed} track${analysisFailed === 1 ? "" : "s"}.`;
    expect(host.querySelector('[role="status"]')?.textContent).toBe(`Imported Test Set.${failure}`);
  } finally {
    act(() => root.unmount());
    host.remove();
    savePreferences(originalPrefs);
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  }
});

const PLAN: DevicePlaylistImportPlan = {
  name: "Test Set", listed: 1, missing: 1, files: 1, bytes: 1024,
  destination: "/Music/Default", freeBytes: 4096,
};
const PICKED = "/Music/Chosen";

async function withAskImport(check: (host: HTMLElement) => Promise<void>) {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("ResizeObserver", class {
    observe() {}
    unobserve() {}
    disconnect() {}
  });
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
  const originalPrefs = loadPreferences();
  savePreferences({ ...originalPrefs, advanced: { ...originalPrefs.advanced, deviceImportMissing: "ask" } });
  mocks.importPlaylist.mockReset();
  mocks.importPlaylist.mockResolvedValue({
    id: "imported", name: "Test Set", renamed: false, tracks: 1, missing: 1, copied: 1,
    analysed: 1, analysisFailed: 0, cancelled: false,
  });
  mocks.pickFolder.mockResolvedValue(PICKED);
  mocks.importPlan.mockReset();
  mocks.importPlan.mockResolvedValue(PLAN);
  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  try {
    await import("@/components/DeviceImportCopyDialog");
    await act(async () => { root.render(<App />); await Promise.resolve(); });
    await check(host);
  } finally {
    act(() => root.unmount());
    host.remove();
    savePreferences(originalPrefs);
    vi.clearAllMocks();
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  }
}

function copyDialog(host: HTMLElement) {
  return host.querySelector('[role="alertdialog"][aria-label="Import Playlist from Device"]');
}

function button(host: HTMLElement, label: string) {
  const container = label === "Import USB test playlist" ? host : copyDialog(host);
  const found = [...(container?.querySelectorAll("button") ?? [])].find((item) => item.textContent === label);
  if (!found) throw new Error(`Missing test button: ${label}`);
  return found;
}

async function click(host: HTMLElement, label: string) {
  await act(async () => { button(host, label).click(); await Promise.resolve(); });
}

async function withPendingDestination(check: (host: HTMLElement, finish: () => void) => Promise<void>) {
  await withAskImport(async (host) => {
    let resolve!: (plan: DevicePlaylistImportPlan) => void;
    const promise = new Promise<DevicePlaylistImportPlan>((finish) => { resolve = finish; });
    mocks.importPlan.mockImplementation((_path, _format, _id, destination) =>
      destination === PICKED ? promise : Promise.resolve(PLAN));
    await click(host, "Import USB test playlist");
    await click(host, "Change…");
    expect(mocks.importPlan).toHaveBeenCalledWith("/Volumes/TEST", "deviceLibrary", "1", PICKED);
    await check(host, () => resolve({ ...PLAN, destination: PICKED }));
  });
}

it("waits for the selected folder before copying a USB playlist", async () => {
  await withPendingDestination(async (host, finish) => {
    await click(host, "OK");
    expect(mocks.importPlaylist).not.toHaveBeenCalled();
    expect(button(host, "Change…").disabled).toBe(true);
    await act(async () => { finish(); await Promise.resolve(); });
    expect(copyDialog(host)?.textContent).toContain(PICKED);
    await click(host, "OK");
    expect(mocks.importPlaylist).toHaveBeenCalledExactlyOnceWith("/Volumes/TEST", "deviceLibrary", "1", "copy", PICKED);
  });
});

it("keeps a cancelled folder check out of a later import prompt", async () => {
  await withPendingDestination(async (host, finish) => {
    await click(host, "Cancel");
    expect(mocks.importPlaylist).not.toHaveBeenCalled();
    await click(host, "Import USB test playlist");
    await act(async () => { finish(); await Promise.resolve(); });
    const prompt = copyDialog(host);
    expect(prompt?.textContent).toContain(PLAN.destination);
    expect(prompt?.textContent).not.toContain(PICKED);
    await click(host, "OK");
    expect(mocks.importPlaylist).toHaveBeenCalledExactlyOnceWith("/Volumes/TEST", "deviceLibrary", "1", "copy", null);
  });
});


it("keeps one import request while opening the destination prompt", async () => {
  await withAskImport(async (host) => {
    let resolve!: (plan: DevicePlaylistImportPlan) => void;
    const promise = new Promise<DevicePlaylistImportPlan>((finish) => { resolve = finish; });
    mocks.importPlan.mockReturnValueOnce(promise);
    await click(host, "Import USB test playlist");
    await click(host, "Import USB test playlist");
    expect(mocks.importPlan).toHaveBeenCalledTimes(1);
    await act(async () => { resolve(PLAN); await Promise.resolve(); });
    await click(host, "OK");
    expect(mocks.importPlaylist).toHaveBeenCalledExactlyOnceWith("/Volumes/TEST", "deviceLibrary", "1", "copy", null);
  });
});


it("discards a folder picker result after cancelling the USB import", async () => {
  await withAskImport(async (host) => {
    let finish!: (destination: string) => void;
    mocks.pickFolder.mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
    await click(host, "Import USB test playlist");
    await click(host, "Change…");
    expect(mocks.pickFolder).toHaveBeenCalledOnce();
    await click(host, "Cancel");
    await act(async () => { finish(PICKED); await Promise.resolve(); });
    expect(mocks.importPlan).toHaveBeenCalledOnce();
    expect(mocks.importPlaylist).not.toHaveBeenCalled();
  });
});
