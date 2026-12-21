/**
 * @vitest-environment jsdom
 *
 * The Sync Manager's ticking and its SYNC: a folder ticks what is under it
 * and shows part-way when only some of that is ticked, a ticked stick brings
 * its last selection back, and SYNC sends the ticked playlists to every
 * ticked stick and reports on each.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { __setBackend, getBackend } from "@/ipc/client";
import type { Backend, Device, DeviceSyncState, ItunesLibrary, SyncDeviceReport, SyncProgress, TreeNode, ExportProgress } from "@/ipc/types";
import type { SyncEstimate } from "@/ipc/types";
import { SyncManager, type UsbExportTarget } from "./SyncManager";
import { PreferencesProvider } from "@/store/usePreferences";
import { DEFAULT_PREFERENCES } from "@/lib/preferences";

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean;
}
let exportProgress: ((progress: ExportProgress) => void) | undefined;
const cancelExport = vi.fn((_path: string) => Promise.resolve());

const TREE: TreeNode[] = [
  { id: "all", name: "All Tracks", kind: "allTracks", depth: 0 },
  { id: "playlists", name: "Playlists", kind: "collection", depth: 0, expanded: true },
  { id: "f1", name: "Sets", kind: "folder", depth: 1, expanded: true },
  { id: "p1", name: "Warm Up", kind: "playlist", depth: 2 },
  { id: "p2", name: "Main Set", kind: "playlist", depth: 2 },
  { id: "s1", name: "Peak Time", kind: "smartPlaylist", depth: 2 },
  { id: "p3", name: "Closing", kind: "playlist", depth: 1 },
  { id: "histories", name: "Histories", kind: "histories", depth: 0 },
];

const stick = (name: string): Device => ({
  name,
  path: `/Volumes/${name}`,
  totalBytes: 32 * 1024 ** 3,
  freeBytes: 24 * 1024 ** 3,
  fileSystem: "FAT32",
  removable: true,
  volumeId: "dev:1",
  export: null,
});
const DEVICES = [stick("USB A"), stick("USB B")];

// USB A was last synced with Closing; its record is given to it only by
// the tests about that record, since a stick with one is ticked on open.
const RECORDED_A: DeviceSyncState = { selected: [{ libraryId: "p3", name: "Closing" }], onDevice: ["Closing"], automatic: true };
const UNRECORDED: Record<string, DeviceSyncState> = {
  "/Volumes/USB A": { selected: [], onDevice: ["Closing"], automatic: false },
  "/Volumes/USB B": { selected: [], onDevice: [], automatic: false },
};
let STATES: Record<string, DeviceSyncState>;

const report = (path: string, tracks: number): SyncDeviceReport => ({
  path,
  report: { tracks, playlists: 1, bytesCopied: 0, analysisFiles: 0, reused: 0, removed: 0, tracksAdded: tracks, tracksUpdated: 0, playlistsAdded: 1, playlistsRemoved: 0, skipped: [], failed: [], verified: true },
});

let host: HTMLDivElement;
let root: Root;
let devicesChanged: (() => void) | undefined;
let libraryChanged: (() => void) | undefined;
let tree: TreeNode[];
let readTree: () => Promise<TreeNode[]>;
let listDevices: ReturnType<typeof vi.fn>;
let importUsb: ReturnType<typeof vi.fn>;
let syncDevices: ReturnType<typeof vi.fn>;
let tell: ReturnType<typeof vi.fn>;
let validateExportFiles: ReturnType<typeof vi.fn>;
let confirmExport: ReturnType<typeof vi.fn>;
let openPreferences: ReturnType<typeof vi.fn>;
let ejectDevice: ReturnType<typeof vi.fn>;
let formatDevice: ReturnType<typeof vi.fn>;
let estimateSync: ReturnType<typeof vi.fn>;
let platform: PropertyDescriptor | undefined;
let progress: ((p: SyncProgress) => void) | null;
let onClose: ReturnType<typeof vi.fn>;
let rekordboxOpen: boolean;
let itunesLibrary: ItunesLibrary | null;
let importItunesSelected: ReturnType<typeof vi.fn>;
let itunesDefault: ReturnType<typeof vi.fn>;

const settle = () =>
  act(async () => {
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
  });

const box = (label: string) => host.querySelector<HTMLInputElement>(`input[aria-label="${label}"]`);
/** Devices start closed; this opens one to show what it holds. */
const expand = async (name: string) => {
  act(() => { host.querySelector<HTMLButtonElement>(`button[aria-label="Expand ${name}"]`)?.click(); });
  await act(async () => { await Promise.resolve(); });
};
const click = (el: HTMLElement | null | undefined) => {
  if (!el) throw new Error("nothing to click");
  act(() => el.click());
};
const status = () => host.querySelector('[role="status"]')?.textContent ?? "";

beforeEach(async () => {
  // Formatting is offered on macOS only.
  platform = Object.getOwnPropertyDescriptor(navigator, "platform");
  Object.defineProperty(navigator, "platform", { configurable: true, value: "MacIntel" });
  HTMLDialogElement.prototype.showModal = vi.fn();
  HTMLDialogElement.prototype.close = vi.fn();
  cancelExport.mockClear();
  devicesChanged = undefined;
  libraryChanged = undefined;
  tree = TREE;
  STATES = { ...UNRECORDED };
  readTree = () => Promise.resolve(tree.map((n) => ({ ...n })));
  listDevices = vi.fn(() => Promise.resolve(DEVICES.map(d => ({ ...d }))));
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  progress = null;
  rekordboxOpen = false;
  onClose = vi.fn();
  importUsb = vi.fn(() => Promise.resolve({ tracks: 2, histories: 0, settings: 0, ratings: 0, skipped: 0 }));
  ejectDevice = vi.fn(() => Promise.resolve());
  formatDevice = vi.fn(() => Promise.resolve());
  estimateSync = vi.fn((_playlists: string[], destinations: string[]) => Promise.resolve(destinations.map((path) => ({
    path, copyBytes: 2 * 1024 ** 3, reuseBytes: 1024 ** 3, freeBytes: 0, tracksNew: 12, tracksChanged: 1,
    tracksKept: 30, tracksRemoved: 0, tracksMissing: 0, approximate: false,
  }))));
  syncDevices = vi.fn((playlists: string[], destinations: string[]) =>
    Promise.resolve(destinations.map((path) => report(path, playlists.length * 10))),
  );
  tell = vi.fn(() => Promise.resolve());
  validateExportFiles = vi.fn(() => Promise.resolve([]));
  confirmExport = vi.fn(() => Promise.resolve(true));
  openPreferences = vi.fn(() => Promise.resolve(true));
  itunesLibrary = null;
  itunesDefault = vi.fn(() => Promise.resolve(itunesLibrary));
  importItunesSelected = vi.fn(() => Promise.resolve({ imported: 5, existing: 0, skipped: [], playlists: 1, cues: 0, tracks: [] }));
  __setBackend({
    librarySummary: () => Promise.resolve({ trackCount: 3, playlistCount: 3, readOnly: rekordboxOpen, dbVersion: 6000 }),
    playlistTree: () => readTree(),
    onLibraryChanged: (listener: () => void) => {
      libraryChanged = listener;
      return () => { libraryChanged = undefined; };
    },
    itunesDefaultLibrary: itunesDefault,
    chooseItunesLibrary: () => Promise.resolve(null),
    importItunesSelected,
    listDevices,
    onDevicesChanged: (listener: () => void) => {
      devicesChanged = listener;
      return () => { devicesChanged = undefined; };
    },
    deviceSyncState: (path: string) => {
      const state = STATES[path];
      return state ? Promise.resolve(state) : Promise.reject(new Error("gone"));
    },
    syncDevices,
    tell,
    validateExportFiles,
    cancelExport,
    ejectDevice,
    formatDevice,
    estimateSync,
    onExportProgress: (listener: (progress: ExportProgress) => void) => {
      exportProgress = listener;
      return () => { exportProgress = undefined; };
    },
    exportProgress: () => Promise.resolve([]),
    importUsb,
    confirm: confirmExport,
    openPreferences,
    onSyncProgress: (listener: (p: SyncProgress) => void) => {
      progress = listener;
      return () => {
        progress = null;
      };
    },
  } as unknown as Backend);
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
  act(() => {
    const preferences = { ...DEFAULT_PREFERENCES, advanced: { ...DEFAULT_PREFERENCES.advanced, protectLibrary: false } };
    root.render(<PreferencesProvider value={{ preferences, update: vi.fn(), reset: vi.fn() }}><SyncManager onClose={onClose} /></PreferencesProvider>);
  });
  await settle();
});

afterEach(() => {
  if (platform) Object.defineProperty(navigator, "platform", platform);
  else Reflect.deleteProperty(navigator, "platform");
  vi.useRealTimers();
  act(() => root.unmount());
  host.remove();
  __setBackend(null);
});

describe("SyncManager", () => {
  it.each(["continue", "cancel", "swapped"] as const)("revalidates the original export after playlist review (%s)", async (outcome) => {
    const path = "/Volumes/USB A";
    STATES[path] = { ...UNRECORDED[path]!, catalogState: "beforeSyncCore", catalogDifferences: ["playerPlaylists"] };
    const backend = await getBackend();
    const apply = vi.fn(() => {
      if (outcome === "swapped") {
        listDevices.mockResolvedValue([{ ...DEVICES[0], volumeId: "replacement" }, DEVICES[1]]);
      }
      return Promise.resolve("published-catalogs");
    });
    __setBackend({
      ...backend,
      playlistTreeSnapshot: () => Promise.resolve({ context: "fixture", nodes: TREE }),
      inspectDeviceCatalogs: () => Promise.resolve({
        state: "beforeSyncCore", files: [{ name: "export.pdb", bytes: 1, coordination: false }],
        syncCore: null,
        oneLibrary: { dbVersion: "1000", appName: null, appVersion: null, recognized73: false, tracks: 1, playlists: 1 },
        differences: ["playerPlaylists"], proposedRenames: [], migrationRevision: "reviewed",
        migrationConflicts: [{
          name: "Closing", parent: [], versions: [
            { catalog: "oneLibrary", id: 1, keepAllName: "Closing", tracks: [] },
            { catalog: "deviceLibrary", id: 3, keepAllName: "Closing (2)", tracks: [] },
          ],
        }],
      }),
      applyDevicePlaylistMigration: apply,
    });
    click(box("Closing"));
    click(box("USB A"));
    await settle();
    click(syncButton());
    await settle();
    const inReview = (label: string) => [...host.querySelectorAll<HTMLButtonElement>("dialog button")].find(button => button.textContent === label);
    expect(syncDevices).not.toHaveBeenCalled();
    if (outcome === "cancel") {
      click(inReview("Cancel export"));
      await settle();
      expect(apply).not.toHaveBeenCalled();
    } else {
      click(inReview("Preview selected playlists"));
      await settle();
      click(inReview("Apply playlist changes"));
      await settle();
      expect(apply).toHaveBeenCalledExactlyOnceWith(path, "dev:1", "reviewed", []);
    }
    if (outcome === "continue") {
      const call = syncDevices.mock.calls[0];
      expect(call?.[0]).toEqual(["p3"]);
      expect(call?.[1]).toEqual([path]);
      expect(call?.at(-2)).toEqual({ [path]: "dev:1" });
      expect(call?.at(-1)).toEqual({ libraryContext: "fixture", catalogRevisions: { [path]: "published-catalogs" } });
    } else {
      expect(syncDevices).not.toHaveBeenCalled();
    }
  });

  it("shows catalog differences and rechecks them on Refresh", async () => {
    const path = "/Volumes/USB A";
    STATES[path] = { ...STATES[path]!, catalogState: "beforeSyncCore", catalogDifferences: ["playerHistory"] };
    click(host.querySelector<HTMLButtonElement>('button[aria-label="Expand USB A"]'));
    await settle();
    expect(host.textContent).toContain("Device catalogs have pending differences");
    STATES[path] = { ...STATES[path], catalogState: "inSync", catalogDifferences: [] };
    click([...host.querySelectorAll("button")].find(button => button.textContent === "Refresh"));
    await settle();
    expect(host.textContent).toContain("Device catalog check passed");
    expect(host.textContent).not.toContain("Device catalogs have pending differences");
  });

  it.each(["missed", "received"] as const)("finds a newly mounted external SSD when the startup notification is %s", async (notification) => {
    const backend = await getBackend();
    let register!: () => void;
    const onDevicesChanged: Backend["onDevicesChanged"] = (listener) => Object.assign(
      () => { devicesChanged = undefined; },
      { ready: new Promise<void>(resolve => {
        register = () => {
          devicesChanged = listener;
          resolve();
        };
      }) },
    );
    const ssd = { ...stick("SanDisk SSD"), totalBytes: 10 ** 12, fileSystem: "exFAT", removable: false };
    let connected: Device[] = [];
    listDevices.mockClear().mockImplementation(() => Promise.resolve(connected));

    act(() => root.unmount());
    __setBackend({ ...backend, onDevicesChanged });
    root = createRoot(host);
    act(() => root.render(<SyncManager onClose={onClose} />));
    await settle();
    expect(listDevices).toHaveBeenCalledTimes(1);
    expect(host.textContent).toContain("Connect a USB device, then click Refresh.");

    connected = [ssd];
    let finishScan!: (devices: Device[]) => void;
    listDevices.mockImplementationOnce(() => new Promise<Device[]>(resolve => { finishScan = resolve; }));
    expect(devicesChanged).toBeUndefined();
    act(() => {
      register();
      if (notification === "received") devicesChanged?.();
    });
    await settle();
    expect(listDevices).toHaveBeenCalledTimes(2);
    if (notification === "missed") {
      expect([...host.querySelectorAll("button")].find(button => button.textContent === "Refresh")?.disabled).toBe(false);
    }
    act(() => finishScan(connected));
    await settle();
    expect(box("SanDisk SSD")).not.toBeNull();
    expect(listDevices).toHaveBeenCalledTimes(2);
  });

  it("disables sync while rekordbox is open and enables it after rekordbox closes", async () => {
    act(() => root.unmount());
    vi.useFakeTimers();
    rekordboxOpen = true;
    root = createRoot(host);
    act(() => root.render(<SyncManager onClose={onClose} />));
    await settle();
    click(box("Closing"));
    click(box("USB B"));
    await settle();
    const sync = host.querySelector<HTMLButtonElement>('button[aria-label="SYNC"]');
    expect(sync?.disabled).toBe(true);
    expect(sync?.title).toBe("Quit rekordbox to enable synchronization.");
    expect(status()).toContain("Quit rekordbox to enable synchronization.");

    rekordboxOpen = false;
    await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
    await settle();
    expect(sync?.disabled).toBe(false);
  });
  it("shows what the ticked playlists would add to a ticked stick, after the selection settles", async () => {
    vi.useFakeTimers();
    click(box("Closing"));
    click(box("USB B"));
    click(box("Warm Up"));
    await act(async () => { await vi.advanceTimersByTimeAsync(400); });
    await settle();
    expect(estimateSync).toHaveBeenCalledTimes(1);
    expect(estimateSync.mock.calls[0]?.[1]).toEqual(["/Volumes/USB B"]);
    expect(host.textContent).toContain("2.0 GB to add");
    // Used, then the blue segment for what would be added: 2 GB of 32 is 6.25%.
    const spans = host.querySelectorAll<HTMLElement>('[aria-label="USB B storage used"] > span');
    expect(spans).toHaveLength(2);
    expect(spans[1]?.style.width).toBe("6.25%");
  });
  it("shows nothing to add until a playlist and a stick are both ticked", async () => {
    vi.useFakeTimers();
    click(box("Closing"));
    await act(async () => { await vi.advanceTimersByTimeAsync(400); });
    await settle();
    expect(estimateSync).not.toHaveBeenCalled();
    expect(host.textContent).not.toContain("to add");
  });
  it("rechecks rekordbox when sync is clicked", async () => {
    click(box("Closing"));
    click(box("USB B"));
    await settle();
    const sync = host.querySelector<HTMLButtonElement>('button[aria-label="SYNC"]');
    expect(sync?.disabled).toBe(false);

    // rekordbox launches after the most recent background check but before
    // the user clicks the still-enabled button.
    rekordboxOpen = true;
    click(sync);
    await settle();
    expect(syncDevices).not.toHaveBeenCalled();
    expect(sync?.disabled).toBe(true);
    expect(status()).toContain("Quit rekordbox to enable synchronization.");
  });
  it("rechecks selected USB devices before importing or syncing", async () => {
    click(box("Closing"));
    click(box("USB B"));
    await settle();

    // The selected path disappeared after the last device refresh. SYNC must
    // not pass that stale mount point to either the import or export command.
    listDevices.mockResolvedValueOnce([stick("USB A")]);
    click(host.querySelector<HTMLButtonElement>('button[aria-label="SYNC"]'));
    await settle();

    expect(importUsb).not.toHaveBeenCalled();
    expect(syncDevices).not.toHaveBeenCalled();
    expect(status()).toContain("selected USB device is no longer connected");
  });
  it("lists missing source files in a dialog and requires confirmation before writing", async () => {
    validateExportFiles.mockResolvedValueOnce([
      { id: "100001", title: "Missing One", path: "/Music/missing-one.mp3", playlists: [{ id: "p3", path: "Closing" }] },
      { id: "100002", title: "Missing Two", path: "/Music/missing-two.wav", playlists: [{ id: "p3", path: "Closing" }] },
    ]);
    click(box("Closing"));
    click(box("USB B"));
    await settle();
    click(host.querySelector<HTMLButtonElement>('button[aria-label="SYNC"]'));
    await settle();
    expect(validateExportFiles).toHaveBeenCalledWith(["p3"]);
    const dialog = document.body.querySelector("dialog");
    expect(dialog?.textContent).toContain("2 selected tracks have missing audio files");
    expect(dialog?.textContent).toContain("Missing One");
    expect(dialog?.textContent).toContain("/Music/missing-one.mp3");
    expect(syncDevices).not.toHaveBeenCalled();
    click([...dialog?.querySelectorAll<HTMLButtonElement>("button") ?? []].find(b => b.textContent === "Cancel"));
    await settle();
    expect(document.body.querySelector("dialog")).toBeNull();
    expect(syncDevices).not.toHaveBeenCalled();
    expect(status()).toContain("Export cancelled because files are missing.");
  });
  it("syncs the rest when the missing files are skipped", async () => {
    validateExportFiles.mockResolvedValueOnce([{ id: "100001", title: "Missing One", path: "/Music/missing-one.mp3", playlists: [{ id: "p3", path: "Closing" }] }]);
    click(box("Closing"));
    click(box("USB B"));
    await settle();
    click(host.querySelector<HTMLButtonElement>('button[aria-label="SYNC"]'));
    await settle();
    expect(document.body.querySelector("dialog")?.textContent).toContain("1 selected track has a missing audio file");
    click([...document.body.querySelectorAll<HTMLButtonElement>("dialog button")].find(b => b.textContent === "Keep available copies and sync"));
    await settle();
    expect(syncDevices).toHaveBeenCalled();
  });
  it("waits for the main missing-file manager before stopping preflight, without syncing", async () => {
    const backend = await getBackend();
    let opened: ((value: boolean) => void) | undefined;
    const handoff = vi.fn(() => new Promise<boolean>(resolve => { opened = resolve; }));
    __setBackend({ ...backend, openMissingFiles: handoff });
    validateExportFiles.mockResolvedValueOnce([{ id: "100001", title: "Missing", path: "/missing.wav", playlists: [] }]);
    click(box("Closing")); click(box("USB B")); await settle();
    click(host.querySelector<HTMLButtonElement>('button[aria-label="SYNC"]')); await settle();
    const repair = [...host.querySelectorAll<HTMLButtonElement>("dialog button")].find(b => b.textContent === "Display All Missing Files");
    expect(repair).toBeDefined();
    click(repair); click(repair); await settle();
    expect(handoff).toHaveBeenCalledTimes(1);
    expect(document.body.querySelector("dialog")).not.toBeNull();
    expect(onClose).not.toHaveBeenCalled();
    expect(syncDevices).not.toHaveBeenCalled();
    expect([...host.querySelectorAll<HTMLButtonElement>("dialog button")].every(button => button.disabled)).toBe(true);
    act(() => opened?.(true)); await settle();
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(document.body.querySelector("dialog")).toBeNull();
    expect(syncDevices).not.toHaveBeenCalled();
  });
  it("keeps the missing prompt usable when its main-window handoff fails", async () => {
    const backend = await getBackend();
    const handoff = vi.fn(() => Promise.reject(new Error("main unavailable")));
    __setBackend({ ...backend, openMissingFiles: handoff });
    validateExportFiles.mockResolvedValueOnce([{ id: "100001", title: "Missing", path: "/missing.wav", playlists: [] }]);
    click(box("Closing")); click(box("USB B")); await settle();
    click(host.querySelector<HTMLButtonElement>('button[aria-label="SYNC"]')); await settle();
    const button = (name: string) => [...host.querySelectorAll<HTMLButtonElement>("dialog button")].find(b => b.textContent === name);
    click(button("Display All Missing Files")); await settle();
    expect(document.body.querySelector("dialog [role=alert]")?.textContent).toContain("Could not open Display All Missing Files");
    expect([...host.querySelectorAll<HTMLButtonElement>("dialog button")].every(b => !b.disabled)).toBe(true);
    expect(onClose).not.toHaveBeenCalled();
    expect(syncDevices).not.toHaveBeenCalled();
    click(button("Cancel")); await settle();
    expect(document.body.querySelector("dialog")).toBeNull();
    expect(syncDevices).not.toHaveBeenCalled();
  });
  it("uses the browser fallback only after native window support declines", async () => {
    const backend = await getBackend();
    const handoff = vi.fn(() => Promise.resolve(false));
    __setBackend({ ...backend, openMissingFiles: handoff });
    let visible: (() => void) | undefined;
    const fallback = vi.fn(() => new Promise<void>(resolve => { visible = resolve; }));
    act(() => {
      const preferences = { ...DEFAULT_PREFERENCES, advanced: { ...DEFAULT_PREFERENCES.advanced, protectLibrary: false } };
      root.render(<PreferencesProvider value={{ preferences, update: vi.fn(), reset: vi.fn() }}><SyncManager onClose={onClose} onOpenMissingFiles={fallback} /></PreferencesProvider>);
    });
    validateExportFiles.mockResolvedValueOnce([{ id: "100001", title: "Missing", path: "/missing.wav", playlists: [] }]);
    click(box("Closing")); click(box("USB B")); await settle();
    click(host.querySelector<HTMLButtonElement>('button[aria-label="SYNC"]')); await settle();
    click([...host.querySelectorAll<HTMLButtonElement>("dialog button")].find(b => b.textContent === "Display All Missing Files")); await settle();
    expect(fallback).toHaveBeenCalledTimes(1);
    expect(onClose).not.toHaveBeenCalled();
    act(() => visible?.()); await settle();
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(syncDevices).not.toHaveBeenCalled();
  });
  it("stops an export started outside Sync Manager", async () => {
    const job: ExportProgress = { path: "/Volumes/USB B", state: "copying", done: 3, total: 10, title: "Track" };
    act(() => exportProgress?.(job));
    click(host.querySelector<HTMLButtonElement>('button[aria-label="Stop export to /Volumes/USB B"]'));
    await settle();
    expect(cancelExport).toHaveBeenCalledWith(job.path);
    expect(host.textContent).toContain("Stopping…");
    act(() => exportProgress?.({ ...job, state: "cancelled" }));
    expect(host.textContent).toContain("Export stopped");
    expect(host.querySelector('button[aria-label="Stop export to /Volumes/USB B"]')).toBeNull();
  });
  it("ejects only the chosen drive and clears it from the sync selection", async () => {
    click(box("USB A"));
    await settle();
    let finish = () => {};
    ejectDevice.mockImplementationOnce(() => new Promise<void>(resolve => { finish = resolve; }));
    const eject = host.querySelector<HTMLButtonElement>('button[aria-label="Eject USB A"]');
    click(eject);
    await settle();
    expect(ejectDevice).toHaveBeenCalledWith("/Volumes/USB A", DEVICES[0]?.volumeId);
    expect(eject?.disabled).toBe(true);
    expect(status()).toBe("Ejecting USB A…");
    expect(host.querySelector('button[aria-label="SYNC"]')).toHaveProperty("disabled", true);
    act(() => finish());
    await settle();
    expect(box("USB A")).toBeNull();
    expect(box("USB B")).not.toBeNull();
    expect(box("USB B")?.checked).toBe(false);
    expect(host.textContent).toContain("0 of 1 selected");
    expect(status()).toBe("USB A: Safely ejected.");
  });

  it("keeps the drive available when safe ejection fails", async () => {
    ejectDevice.mockRejectedValueOnce({ kind: "internal", message: "Device is busy." });
    click(host.querySelector<HTMLButtonElement>('button[aria-label="Eject USB B"]'));
    await settle();
    expect(status()).toContain("Could not eject. Device is busy.");
    expect(box("USB B")).not.toBeNull();
    expect(host.querySelector('button[aria-label="Eject USB B"]')).toHaveProperty("disabled", false);
  });

  const rightClick = (el: Element | null) => {
    if (!el) throw new Error("nothing to right-click");
    act(() => { el.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX: 10, clientY: 10 })); });
  };
  const openFormat = async (name: string) => {
    if (!document.body.querySelector(`[aria-label="${name} library"]`)) {
      click(document.body.querySelector<HTMLElement>(`button[aria-label="Expand ${name}"]`));
      await settle();
    }
    click([...document.body.querySelectorAll<HTMLButtonElement>(`[aria-label="${name} library"] button`)]
      .find(b => b.textContent === "Format USB…"));
  };
  const dialog = () => document.body.querySelector("dialog");

  it("formats a drive from its expanded row after warning that everything is erased", async () => {
    await openFormat("USB A");
    expect(dialog()?.textContent).toContain("ALL DATA WILL BE ERASED");
    expect(dialog()?.textContent).toContain("USB A");
    expect(formatDevice).not.toHaveBeenCalled();
    click(box("USB A"));
    const choose = (text: string) => [...document.body.querySelectorAll<HTMLInputElement>('dialog input[type="radio"]')]
      .find(input => input.closest("label")?.textContent?.startsWith(text));
    click(choose("HFS+"));
    click([...document.body.querySelectorAll<HTMLButtonElement>("dialog button")].find(b => b.textContent === "Erase and Format"));
    await settle();
    expect(formatDevice).toHaveBeenCalledWith("/Volumes/USB A", "hfsPlus");
    expect(dialog()).toBeNull();
    expect(status()).toBe("USB A: Formatted.");
    expect(box("USB A")?.checked).toBe(false);
    // What it holds now is read again, not left at "Reading…".
    await settle();
    expect(host.querySelector('[aria-label="USB A library"]')?.textContent).toContain("Device Library");
  });

  it("formats a FAT32 drive as FAT32 by default and can be cancelled without touching the drive", async () => {
    await openFormat("USB B");
    click([...document.body.querySelectorAll<HTMLButtonElement>("dialog button")].find(b => b.textContent === "Cancel"));
    expect(dialog()).toBeNull();
    expect(formatDevice).not.toHaveBeenCalled();
    await openFormat("USB B");
    click([...document.body.querySelectorAll<HTMLButtonElement>("dialog button")].find(b => b.textContent === "Erase and Format"));
    await settle();
    expect(formatDevice).toHaveBeenCalledWith("/Volumes/USB B", "fat32");
  });

  it("keeps the dialog open and says why when formatting fails", async () => {
    formatDevice.mockRejectedValueOnce({ kind: "internal", message: "Device is busy." });
    await openFormat("USB B");
    click([...document.body.querySelectorAll<HTMLButtonElement>("dialog button")].find(b => b.textContent === "Erase and Format"));
    await settle();
    expect(dialog()?.textContent).toContain("Device is busy.");
    expect(status()).toContain("Could not format. Device is busy.");
    expect(box("USB B")).not.toBeNull();
  });

  it("has no right-click menu on a drive", () => {
    rightClick(box("USB B")?.closest("div") ?? null);
    expect(document.body.querySelector('[role="menu"]')).toBeNull();
  });

  it("prevents manual ejection while an export is running in the background", () => {
    act(() => exportProgress?.({ path: "/Volumes/USB B", state: "copying", done: 1, total: 10, title: "Track" }));
    const button = host.querySelector<HTMLButtonElement>('button[aria-label="Eject USB B"]');
    expect(button?.disabled).toBe(true);
    click(button);
    expect(ejectDevice).not.toHaveBeenCalled();
  });

  it("shows per-device progress and lets the window close while exporting", () => {
    const job: ExportProgress = { path: "/Volumes/USB B", state: "copying", done: 3, total: 10, title: "Track" };
    act(() => exportProgress?.(job));
    const meter = host.querySelector<HTMLProgressElement>('progress[aria-label="Exporting USB B"]');
    expect(meter?.value).toBe(30);
    expect(host.textContent).toContain("Copying audio30%Track");
    const background = [...host.querySelectorAll("button")].find(button => button.textContent === "Run in background");
    expect(background?.disabled).toBe(false);
    click(background ?? null);
    expect(onClose).toHaveBeenCalled();
    act(() => exportProgress?.({ ...job, done: 10 }));
    expect(meter?.value).toBe(100);
    act(() => exportProgress?.({ ...job, state: "done", done: 10 }));
    expect(meter?.value).toBe(100);
    expect(meter?.dataset.state).toBe("done");
    act(() => exportProgress?.({ ...job, state: "failed", title: "Device disconnected" }));
    expect(meter?.hasAttribute("value")).toBe(false);
    expect(meter?.dataset.state).toBe("failed");
    expect(host.querySelector('[role="alert"]')?.textContent).toBe("Device disconnected");
  });
  it("passes cleanup and the chosen compatibility format to sync", async () => {
    const preferences = { ...DEFAULT_PREFERENCES, advanced: { ...DEFAULT_PREFERENCES.advanced, protectLibrary: false }, usbExport: {
      ...DEFAULT_PREFERENCES.usbExport, deleteUnlistedMusic: true,
      maximumCompatibility: true, conversionFormat: "mp3" as const, xdjR1Support: true,
    } };
    act(() => root.render(<PreferencesProvider value={{ preferences, update: vi.fn(), reset: vi.fn() }}>
      <SyncManager onClose={onClose} />
    </PreferencesProvider>));
    await settle();
    click(box("Sets"));
    click(box("USB A"));
    await settle();
    click(host.querySelector<HTMLButtonElement>('button[aria-label="SYNC"]'));
    await settle();
    expect(syncDevices.mock.calls[0]?.slice(5)).toEqual([true, "mp3", false, true]);
  });

  it("lists the playlists and folders under rekordbox's [Playlists] row, not All Tracks", () => {
    const names = [...host.querySelectorAll('[aria-label="Playlists"] > [role="treeitem"]')].map((row) => row.textContent?.trim());
    expect(names).toEqual(["Playlists", "Sets", "Warm Up", "Main Set", "Peak Time", "Closing"]);
    expect(host.querySelector('button[aria-label="SYNC"]')).toHaveProperty("disabled", true);
  });

  it("selects an intelligent playlist and sends it to sync", async () => {
    click(box("Peak Time"));
    click(box("USB B"));
    await settle();
    click(host.querySelector<HTMLButtonElement>('button[aria-label="SYNC"]'));
    await settle();
    expect(validateExportFiles).toHaveBeenCalledWith(["s1"]);
    expect(syncDevices.mock.calls[0]?.[0]).toEqual(["s1"]);
  });

  it("sends an intelligent playlist with the folder it is in", async () => {
    click(box("Sets"));
    expect(box("Peak Time")?.checked).toBe(true);
    click(box("USB B"));
    await settle();
    click(host.querySelector<HTMLButtonElement>('button[aria-label="SYNC"]'));
    await settle();
    expect(syncDevices.mock.calls[0]?.[0]).toEqual(["p1", "p2", "s1"]);
  });

  it("follows library changes while open, keeping ticks on playlists still there", async () => {
    click(box("Warm Up"));
    click(box("Closing"));
    tree = [...TREE.filter((n) => n.id !== "p3").slice(0, 6), { id: "p4", name: "New Playlist", kind: "playlist", depth: 1 }, ...TREE.slice(7)];
    act(() => libraryChanged?.());
    await settle();

    const names = [...host.querySelectorAll('[aria-label="Playlists"] > [role="treeitem"]')].map((row) => row.textContent?.trim());
    expect(names).toEqual(["Playlists", "Sets", "Warm Up", "Main Set", "Peak Time", "New Playlist"]);
    expect(box("Warm Up")?.checked).toBe(true);
    expect(host.textContent).toContain("1 of 4 playlists selected");
  });

  it("keeps open and closed folders as they were across a re-read", async () => {
    act(() => root.unmount());
    const nested: TreeNode[] = [
      ...TREE.slice(0, 3),
      { id: "f2", name: "Archive", kind: "folder", depth: 2 },
      { id: "p5", name: "Old Set", kind: "playlist", depth: 3 },
      ...TREE.slice(3, 7),
      { id: "f3", name: "Gigs", kind: "folder", depth: 1 },
      { id: "p6", name: "Friday", kind: "playlist", depth: 2 },
      ...TREE.slice(7),
    ];
    tree = nested;
    root = createRoot(host);
    act(() => root.render(<SyncManager onClose={onClose} />));
    await settle();
    const names = () => [...host.querySelectorAll('[aria-label="Playlists"] > [role="treeitem"]')].map((row) => row.textContent?.trim());
    // Top folders open; deeper ones start closed.
    expect(names()).toEqual(["Playlists", "Sets", "Archive", "Warm Up", "Main Set", "Peak Time", "Closing", "Gigs", "Friday"]);

    click(host.querySelector<HTMLButtonElement>('button[aria-label="Expand Archive"]'));
    click(host.querySelector<HTMLButtonElement>('button[aria-label="Collapse Gigs"]'));
    expect(names()).toEqual(["Playlists", "Sets", "Archive", "Old Set", "Warm Up", "Main Set", "Peak Time", "Closing", "Gigs"]);

    // A new nested folder starts closed; the folders already seen stay as the user left them.
    tree = [
      ...nested.slice(0, 8),
      { id: "f4", name: "Later", kind: "folder", depth: 2 },
      { id: "p7", name: "Encore", kind: "playlist", depth: 3 },
      ...nested.slice(8),
    ];
    act(() => libraryChanged?.());
    await settle();
    expect(names()).toEqual(["Playlists", "Sets", "Archive", "Old Set", "Warm Up", "Main Set", "Peak Time", "Later", "Closing", "Gigs"]);
    expect(host.querySelector('[role="treeitem"][aria-expanded="true"] input[aria-label="Archive"]')).not.toBeNull();
    expect(host.querySelector('[role="treeitem"][aria-expanded="false"] input[aria-label="Gigs"]')).not.toBeNull();
    expect(host.querySelector('[role="treeitem"][aria-expanded="false"] input[aria-label="Later"]')).not.toBeNull();
  });

  it("ignores a playlist read that answers after a newer one", async () => {
    const held: { resolve: (tree: TreeNode[]) => void; reject: (error: Error) => void }[] = [];
    readTree = () => new Promise((resolve, reject) => { held.push({ resolve, reject }); });
    const stale = [...TREE.slice(0, 7), { id: "p4", name: "Stale Playlist", kind: "playlist" as const, depth: 1 }, ...TREE.slice(7)];
    const fresh = [...TREE.slice(0, 7), { id: "p5", name: "Fresh Playlist", kind: "playlist" as const, depth: 1 }, ...TREE.slice(7)];
    const names = () => [...host.querySelectorAll('[aria-label="Playlists"] > [role="treeitem"]')].map((row) => row.textContent?.trim());

    act(() => libraryChanged?.());
    await settle();
    act(() => libraryChanged?.());
    await settle();
    expect(held).toHaveLength(2);

    // The newer read answers first, then the older one: the older is dropped.
    act(() => { held[1]?.resolve(fresh); });
    await settle();
    act(() => { held[0]?.resolve(stale); });
    await settle();
    expect(names()).toEqual(["Playlists", "Sets", "Warm Up", "Main Set", "Peak Time", "Closing", "Fresh Playlist"]);

    // Nor does an older read that fails replace the list with an error.
    act(() => libraryChanged?.());
    await settle();
    act(() => libraryChanged?.());
    await settle();
    act(() => { held[3]?.resolve(fresh); });
    await settle();
    act(() => { held[2]?.reject(new Error("gone")); });
    await settle();
    expect(host.querySelector('[aria-label="Playlists"] [role="alert"]')).toBeNull();
    expect(names()).toEqual(["Playlists", "Sets", "Warm Up", "Main Set", "Peak Time", "Closing", "Fresh Playlist"]);
  });

  it("shows the iTunes column and its SYNC off Linux, and looks for the library", () => {
    expect(host.querySelector('section[aria-label="iTunes"]')).not.toBeNull();
    expect(host.querySelector('button[aria-label="Import selected iTunes playlists"]')).not.toBeNull();
    expect(itunesDefault).toHaveBeenCalledTimes(1);
    expect(host.querySelectorAll("section")).toHaveLength(3);
  });

  it("is two columns on Linux, with no iTunes column, SYNC or library lookup", async () => {
    act(() => root.unmount());
    itunesDefault.mockClear();
    Object.defineProperty(navigator, "platform", { configurable: true, value: "Linux x86_64" });
    root = createRoot(host);
    act(() => root.render(<SyncManager onClose={onClose} />));
    await settle();

    expect(host.querySelector('section[aria-label="iTunes"]')).toBeNull();
    expect(host.querySelector('button[aria-label="Import selected iTunes playlists"]')).toBeNull();
    expect(host.textContent).not.toContain("iTunes");
    expect(itunesDefault).not.toHaveBeenCalled();
    expect([...host.querySelectorAll("section")].map((c) => c.getAttribute("aria-label"))).toEqual(["rbxport", "Device"]);
  });

  it("says on macOS that the first read of the Music library can take a few minutes", async () => {
    const hint = "The first read of the Music library can take a few minutes.";
    act(() => root.unmount());
    let answer: (library: ItunesLibrary | null) => void = () => {};
    itunesDefault.mockImplementationOnce(() => new Promise((resolve) => { answer = resolve; }));
    root = createRoot(host);
    act(() => root.render(<SyncManager onClose={onClose} />));
    await settle();
    const column = () => host.querySelector('section[aria-label="iTunes"]')?.textContent ?? "";
    expect(column()).toContain("Reading iTunes library…");
    expect(column()).toContain(hint);
    act(() => { answer({ path: "music-app:library#1", tree: [{ id: "itunes:0", name: "From Music", kind: "playlist", depth: 1 }] }); });
    await settle();
    expect(column()).not.toContain(hint);
    expect(column()).toContain("From Music");

    // Not where there is no Music app to wait for.
    act(() => root.unmount());
    Object.defineProperty(navigator, "platform", { configurable: true, value: "Win32" });
    itunesDefault.mockImplementationOnce(() => new Promise(() => {}));
    root = createRoot(host);
    act(() => root.render(<SyncManager onClose={onClose} />));
    await settle();
    expect(column()).toContain("Reading iTunes library…");
    expect(column()).not.toContain(hint);
  });

  it("does not say the Music library read takes minutes while a chosen file is read", async () => {
    act(() => root.unmount());
    let answer: (library: ItunesLibrary | null) => void = () => {};
    __setBackend({ ...(await getBackend()), chooseItunesLibrary: () => new Promise((resolve) => { answer = resolve; }) });
    root = createRoot(host);
    act(() => root.render(<SyncManager onClose={onClose} />));
    await settle();
    const column = () => host.querySelector('section[aria-label="iTunes"]')?.textContent ?? "";
    click([...host.querySelectorAll<HTMLButtonElement>("button")].find((button) => button.textContent === "Choose…"));
    await settle();
    expect(column()).toContain("Reading iTunes library…");
    expect(column()).not.toContain("The first read of the Music library can take a few minutes.");
    act(() => { answer({ path: "/Users/dj/Music/Exported.xml", tree: [{ id: "itunes:0", name: "From File", kind: "playlist", depth: 1 }] }); });
    await settle();
    expect(column()).toContain("From File");
  });

  it("imports only the ticked iTunes playlists and refreshes the library column", async () => {
    act(() => root.unmount());
    itunesLibrary = {
      path: "/Users/dj/Music/Music/Library.xml",
      tree: [
        { id: "itunes:0", name: "Chill Folder", kind: "folder", depth: 1 },
        { id: "itunes:1", name: "Airplane Mix", kind: "playlist", depth: 2 },
        { id: "itunes:2", name: "Police Set", kind: "playlist", depth: 1 },
      ],
    };
    root = createRoot(host);
    act(() => root.render(<SyncManager onClose={onClose} />));
    await settle();

    const itunesSync = host.querySelector<HTMLButtonElement>('button[aria-label="Import selected iTunes playlists"]');
    expect(itunesSync?.disabled).toBe(true);
    // The iTunes column is its own tree, separate from the rekordbox one.
    expect(host.querySelector('[aria-label="iTunes playlists"]')?.textContent).toContain("Airplane Mix");

    click(box("Airplane Mix"));
    await settle();
    expect(host.textContent).toContain("1 of 2 playlists selected");
    expect(itunesSync?.disabled).toBe(false);

    click(itunesSync);
    await settle();
    expect(importItunesSelected).toHaveBeenCalledWith("/Users/dj/Music/Music/Library.xml", ["itunes:1"], expect.any(Function));
    expect(status()).toContain("Imported 1 playlists from iTunes");
  });

  it("asks rekordbox's question before replacing same-named lists and imports nothing on Cancel", async () => {
    act(() => root.unmount());
    itunesLibrary = {
      path: "/Users/dj/Music/Music/Library.xml",
      tree: [{ id: "itunes:0", name: "Police Set", kind: "playlist", depth: 1 }],
    };
    // The backend found "Police Set" already in the library: the import
    // writes nothing unless the question is answered OK.
    importItunesSelected = vi.fn(async (_path: string, _ids: string[], confirmReplace: (names: string[]) => Promise<boolean>) =>
      (await confirmReplace(["Police Set"])) ? { imported: 0, existing: 2, skipped: [], playlists: 0, cues: 0, tracks: [] } : null);
    __setBackend({ ...(await getBackend()), importItunesSelected });
    confirmExport.mockImplementation(() => Promise.resolve(false));
    root = createRoot(host);
    act(() => root.render(<SyncManager onClose={onClose} />));
    await settle();

    click(box("Police Set"));
    await settle();
    click(host.querySelector<HTMLButtonElement>('button[aria-label="Import selected iTunes playlists"]'));
    await settle();
    await settle();
    expect(confirmExport).toHaveBeenCalledWith(
      "One or several lists with the same name already exist.\nDo you want to replace them with the one you're importing?",
      { yes: "OK", no: "Cancel", title: "Import" },
    );
    expect(status()).not.toContain("Imported");
  });

  it("offers a file picker when no iTunes library is detected", () => {
    // macOS reads Music's library itself, so a miss there points at the
    // permission and Export Library…, not the shared XML Music no longer offers.
    expect(host.textContent).toContain("No Music library was found. Allow RBXport in System Settings > Privacy & Security > Media & Apple Music");
    expect(host.textContent).toContain("File > Library > Export Library…");
    expect(host.textContent).not.toContain("Share Library XML");
    const choose = [...host.querySelectorAll("button")].find((button) => button.textContent === "Choose…");
    expect(choose).toBeDefined();
    expect(host.querySelector('button[aria-label="Import selected iTunes playlists"]')).toHaveProperty("disabled", true);
  });

  it("still points iTunes for Windows at its shared library XML", async () => {
    act(() => root.unmount());
    Object.defineProperty(navigator, "platform", { configurable: true, value: "Win32" });
    root = createRoot(host);
    act(() => root.render(<SyncManager onClose={onClose} />));
    await settle();
    expect(host.textContent).toContain("No iTunes or Music library was found. Turn on “Share Library XML with other applications”");
  });

  it("imports from the Music app's own library when there is no XML", async () => {
    act(() => root.unmount());
    // What the backend names a library read through the iTunesLibrary
    // framework: not a file, passed back as is to import from.
    itunesLibrary = {
      path: "music-app:library#1",
      tree: [{ id: "itunes:0", name: "Peak Time", kind: "playlist", depth: 1 }],
    };
    root = createRoot(host);
    act(() => root.render(<SyncManager onClose={onClose} />));
    await settle();

    expect(host.textContent).not.toContain("No Music library was found");
    click(box("Peak Time"));
    await settle();
    click(host.querySelector<HTMLButtonElement>('button[aria-label="Import selected iTunes playlists"]'));
    await settle();
    expect(importItunesSelected).toHaveBeenCalledWith("music-app:library#1", ["itunes:0"], expect.any(Function));
  });

  it("shows used space as the filled portion and labels the remaining free space", () => {
    const meter = host.querySelector('[role="meter"][aria-label="USB A storage used"]');
    expect(meter?.getAttribute("aria-valuenow")).toBe("25");
    expect(meter?.getAttribute("aria-valuetext")).toBe("8.0 GB used; 24.0 GB free (75%)");
    expect(meter?.querySelector("span")?.style.width).toBe("25%");
  });

  it("does not warn about the filesystem of a USB stick", async () => {
    listDevices.mockResolvedValueOnce([{ ...stick("USB A"), fileSystem: "exFAT" }]);
    act(() => root.unmount());
    root = createRoot(host);
    act(() => root.render(<SyncManager onClose={onClose} />));
    await settle();

    expect(host.textContent).toContain("USB A");
    expect(host.querySelector(".filesystemWarning, [title*='FAT32']")).toBeNull();
  });

  it("says why a sync failed when the backend rejects with its error object", async () => {
    syncDevices.mockRejectedValueOnce({ kind: "internal", message: "The USB ran out of space." });
    click(box("Closing"));
    click(box("USB A"));
    click(box("USB B"));
    await settle();
    click(host.querySelector<HTMLButtonElement>('button[aria-label="SYNC"]'));
    await settle();
    expect(status()).toContain("The USB ran out of space.");
  });

  it("finishes the sync and lists the tracks that could not be written", async () => {
    syncDevices.mockResolvedValueOnce([
      { ...report("/Volumes/USB A", 5), report: { ...report("/Volumes/USB A", 5).report, failed: ["Move For Me: Could not copy it to the USB: unsupported audio"] } },
    ]);
    click(box("Closing"));
    click(box("USB A"));
    await settle();
    click(host.querySelector<HTMLButtonElement>('button[aria-label="SYNC"]'));
    await settle();
    expect(tell).toHaveBeenCalledTimes(1);
    expect(tell.mock.calls[0]?.[0]).toContain("Move For Me: Could not copy it to the USB: unsupported audio");
    expect(status()).toContain("Sync complete with warnings.");
  });

  it("requests post-sync ejection and distinguishes eject errors from sync errors", async () => {
    syncDevices.mockResolvedValueOnce([
      { ...report("/Volumes/USB A", 5), ejected: true },
      { ...report("/Volumes/USB B", 5), ejectError: "Device is busy." },
    ]);
    expect(box("Eject after syncing")?.checked).toBe(false);
    click(box("Closing"));
    click(box("USB A"));
    click(box("USB B"));
    click(box("Eject after syncing"));
    await settle();
    click(host.querySelector<HTMLButtonElement>('button[aria-label="SYNC"]'));
    expect(box("Eject after syncing")?.disabled).toBe(true);
    await settle();
    expect(syncDevices.mock.calls[0]?.[4]).toBe(true);
    expect(host.querySelector('[aria-label="USB A export report"]')?.textContent).toContain("5 tracks added");
    expect(status()).toContain("Safely ejected.");
    expect(host.querySelector('[aria-label="USB B export report"]')?.textContent).toContain("5 tracks added");
    expect(status()).toContain("Not ejected: Device is busy.");
  });

  it("ticking a folder ticks every playlist under it, and part of it shows as mixed", () => {
    click(box("Sets"));
    expect(box("Warm Up")?.checked).toBe(true);
    expect(box("Main Set")?.checked).toBe(true);
    expect(box("Peak Time")?.checked).toBe(true);
    expect(box("Closing")?.checked).toBe(false);
    expect(box("Sets")?.getAttribute("aria-checked")).toBe("true");

    click(box("Warm Up"));
    expect(box("Sets")?.checked).toBe(false);
    expect(box("Sets")?.indeterminate).toBe(true);
    expect(box("Sets")?.getAttribute("aria-checked")).toBe("mixed");

    // A mixed folder ticks the rest on a click, as a native tri-state box
    // does; the click after that clears it.
    click(box("Sets"));
    expect(box("Warm Up")?.checked).toBe(true);
    expect(box("Sets")?.indeterminate).toBe(false);
    click(box("Sets"));
    expect(box("Warm Up")?.checked).toBe(false);
    expect(box("Main Set")?.checked).toBe(false);
    expect(box("Peak Time")?.checked).toBe(false);
  });

  it("the [Playlists] row ticks and clears every playlist, and shows mixed when only some are ticked (#335)", () => {
    const all = box("Playlists");
    expect(all?.checked).toBe(false);
    expect(all?.getAttribute("aria-checked")).toBe("false");

    click(all);
    for (const name of ["Warm Up", "Main Set", "Peak Time", "Closing", "Sets"]) expect(box(name)?.checked, name).toBe(true);
    expect(all?.getAttribute("aria-checked")).toBe("true");
    expect(host.textContent).toContain("4 of 4 playlists selected");

    click(box("Closing"));
    expect(all?.checked).toBe(false);
    expect(all?.indeterminate).toBe(true);
    expect(all?.getAttribute("aria-checked")).toBe("mixed");

    // Mixed ticks the rest, as a folder's box does; the next click clears all.
    click(all);
    expect(box("Closing")?.checked).toBe(true);
    expect(all?.indeterminate).toBe(false);
    click(all);
    for (const name of ["Warm Up", "Main Set", "Peak Time", "Closing", "Sets"]) expect(box(name)?.checked, name).toBe(false);
    expect(host.textContent).toContain("0 of 4 playlists selected");
  });

  it("ticking a single playlist leaves the [Playlists] row mixed", () => {
    click(box("Warm Up"));
    expect(box("Playlists")?.getAttribute("aria-checked")).toBe("mixed");
  });

  it("closing the [Playlists] row hides the tree and keeps the ticks", () => {
    click(box("Playlists"));
    click(host.querySelector<HTMLButtonElement>('button[aria-label="Collapse Playlists"]'));
    const names = [...host.querySelectorAll('[aria-label="Playlists"] > [role="treeitem"]')].map((row) => row.textContent?.trim());
    expect(names).toEqual(["Playlists"]);
    expect(host.textContent).toContain("4 of 4 playlists selected");
    click(host.querySelector<HTMLButtonElement>('button[aria-label="Expand Playlists"]'));
    expect(box("Closing")?.checked).toBe(true);
  });

  it("a search lists matches without the [Playlists] row", () => {
    const search = host.querySelector<HTMLInputElement>('input[aria-label="Search playlists"]');
    if (!search) throw new Error("no search box");
    act(() => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set?.call(search, "set");
      search.dispatchEvent(new Event("input", { bubbles: true }));
    });
    const names = [...host.querySelectorAll('[aria-label="Playlists"] > [role="treeitem"]')].map((row) => row.textContent?.trim());
    expect(names).toEqual(["Main Set"]);
    expect(box("Playlists")).toBeNull();
  });

  it("SYNC with the [Playlists] row ticked sends every playlist in tree order (#335)", async () => {
    click(box("Playlists"));
    click(box("USB B"));
    await settle();
    click(host.querySelector<HTMLButtonElement>('button[aria-label="SYNC"]'));
    await settle();
    expect(validateExportFiles).toHaveBeenCalledWith(["p1", "p2", "s1", "p3"]);
    expect(syncDevices.mock.calls[0]?.[0]).toEqual(["p1", "p2", "s1", "p3"]);
  });

  it("ticking a device restores its selection, and a stick with no record ticks nothing", async () => {
    // The record is read again when the stick is ticked.
    STATES["/Volumes/USB A"] = RECORDED_A;
    expect(box("Closing")?.checked).toBe(false);
    click(box("USB A"));
    await settle();
    expect(box("Closing")?.checked).toBe(true);
    await expand("USB A");
    const library = host.querySelector('[aria-label="USB A library"]');
    expect(library?.textContent).toContain("Device Library");
    expect(library?.textContent).toContain("Closing");
    expect(host.textContent).toContain("24.0 GB free (75%)");
    // A stick with nothing on it says so, and ticks nothing.
    click(box("USB B"));
    await settle();
    await expand("USB B");
    expect(host.querySelector('[aria-label="USB B library"]')?.textContent).toContain("No playlists on this device yet.");
    expect(box("Warm Up")?.checked).toBe(false);
  });

  it("starts each stick closed, reads its playlists without ticking it, and guesses no selection (#178)", async () => {
    // Neither stick has a record from this library. USB A holds a playlist
    // named like one in the library; that does not tick it, or the stick.
    for (const name of ["USB A", "USB B"]) {
      expect(box(name)?.checked).toBe(false);
      expect(box(name)?.closest('[role="treeitem"]')?.getAttribute("aria-expanded")).toBe("false");
      expect(host.querySelector(`[aria-label="${name} library"]`)).toBeNull();
    }
    await expand("USB A");
    await expand("USB B");
    expect(host.querySelector('[aria-label="USB A library"]')?.textContent).toContain("Closing");
    expect(host.querySelector('[aria-label="USB B library"]')?.textContent).toContain("No playlists on this device yet.");
    expect(box("Closing")?.checked).toBe(false);
    expect(host.querySelector<HTMLButtonElement>('button[aria-label="SYNC"]')?.disabled).toBe(true);
  });

  it("opens on the first stick with a record from this library, with its selection ticked, as rekordbox does (#178)", async () => {
    act(() => root.unmount());
    STATES["/Volumes/USB B"] = { ...RECORDED_A, onDevice: [] };
    STATES["/Volumes/USB A"] = { selected: [{ libraryId: "gone", name: "Deleted" }], onDevice: ["Closing"], automatic: false };
    root = createRoot(host);
    act(() => root.render(<SyncManager onClose={onClose} />));
    await settle();
    await settle();
    // USB A's record names nothing this library has, so USB B is the one.
    expect(box("USB A")?.checked).toBe(false);
    expect(box("USB B")?.checked).toBe(true);
    expect(box("Closing")?.checked).toBe(true);
    expect(box("Warm Up")?.checked).toBe(false);
  });

  it("chooses a stick plugged in later only while no stick is ticked (#178)", async () => {
    STATES["/Volumes/USB C"] = RECORDED_A;
    click(box("USB B"));
    await settle();
    listDevices.mockResolvedValueOnce([...DEVICES, stick("USB C")]);
    act(() => { devicesChanged?.(); });
    await settle();
    await settle();
    await expand("USB C");
    expect(host.querySelector('[aria-label="USB C library"]')?.textContent).toContain("Closing");
    expect(box("USB C")?.checked).toBe(false);
    expect(box("Closing")?.checked).toBe(false);
    click(box("USB B"));
    STATES["/Volumes/USB D"] = RECORDED_A;
    listDevices.mockResolvedValueOnce([...DEVICES, stick("USB C"), stick("USB D")]);
    act(() => { devicesChanged?.(); });
    await settle();
    await settle();
    // The first stick in the list with a record, as rekordbox picks.
    expect(box("USB C")?.checked).toBe(true);
    expect(box("USB D")?.checked).toBe(false);
    expect(box("Closing")?.checked).toBe(true);
  });

  it("SYNC sends the ticked playlists to both ticked sticks and reports on each", async () => {
    // The write is held open so the line it shows while running can be read.
    let finish: (reports: SyncDeviceReport[]) => void = () => {};
    syncDevices.mockImplementationOnce(
      () =>
        new Promise<SyncDeviceReport[]>((resolve) => {
          finish = resolve;
        }),
    );
    click(box("Sets"));
    click(box("Closing"));
    click(box("USB A"));
    click(box("USB B"));
    await settle();
    const sync = host.querySelector<HTMLButtonElement>('button[aria-label="SYNC"]');
    expect(sync?.disabled).toBe(false);
    click(sync);
    await settle();
    expect(sync?.disabled).toBe(true);
    // The run is announced stick by stick while it is going.
    act(() => progress?.({ path: "/Volumes/USB A", state: "writing" }));
    expect(status()).toBe("Writing to USB A…");
    act(() => finish([report("/Volumes/USB A", 30), report("/Volumes/USB B", 30)]));
    await settle();
    expect(syncDevices).toHaveBeenCalledTimes(1);
    const [playlists, destinations, , automatic] = syncDevices.mock.calls[0] as [string[], string[], unknown, boolean | undefined];
    expect(playlists).toEqual(["p1", "p2", "s1", "p3"]);
    expect(destinations).toEqual(["/Volumes/USB A", "/Volumes/USB B"]);
    expect(automatic).toBeUndefined();
    expect(syncDevices.mock.calls[0]?.[4]).toBe(false);
    expect(box("Automatic synchronization for USB A")).toBeNull();
    expect(box("Automatic synchronization for USB B")).toBeNull();
    expect(host.querySelector('[aria-label="USB A export report"]')?.textContent).toContain("30 tracks added");
    expect(host.querySelector('[aria-label="USB B export report"]')?.textContent).toContain("30 tracks added");
    expect(sync?.disabled).toBe(false);
  });

  it("a stick that failed says why, beside the ones that were written", async () => {
    syncDevices.mockImplementationOnce(() => Promise.resolve([
      report("/Volumes/USB A", 5),
      { path: "/Volumes/USB B", error: "That device is no longer connected." },
    ]));
    click(box("Closing"));
    click(box("USB A"));
    click(box("USB B"));
    await settle();
    click(host.querySelector<HTMLButtonElement>('button[aria-label="SYNC"]'));
    await settle();
    expect(host.querySelector('[aria-label="USB A export report"]')?.textContent).toContain("5 tracks added");
    expect(status()).toContain("USB B: That device is no longer connected.");
  });

  it("Close and Escape both close it", () => {
    click([...host.querySelectorAll("button")].find((b) => b.textContent === "Close"));
    expect(onClose).toHaveBeenCalledTimes(1);
    act(() => {
      window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    });
    expect(onClose).toHaveBeenCalledTimes(2);
  });
});

const importButton = () => [...host.querySelectorAll("button")].find(b => b.textContent?.trim() === "Import")!;
const importPreferencesButton = () => host.querySelector<HTMLButtonElement>('button[aria-label="Change import preferences"]');
const syncButton = () => host.querySelector<HTMLButtonElement>('button[aria-label="SYNC"]');
const renderWith = async (usbExport: Partial<typeof DEFAULT_PREFERENCES.usbExport>, protectLibrary = false, onOpenPreferences?: (target: UsbExportTarget) => void) => {
  const preferences = {
    ...DEFAULT_PREFERENCES,
    usbExport: { ...DEFAULT_PREFERENCES.usbExport, importButtonRatings: false, ...usbExport },
    advanced: { ...DEFAULT_PREFERENCES.advanced, protectLibrary },
  };
  act(() => root.render(<PreferencesProvider value={{ preferences, update: vi.fn(), reset: vi.fn() }}>
    <SyncManager onClose={onClose} onOpenPreferences={onOpenPreferences} />
  </PreferencesProvider>));
  await settle();
};
const ALL_IMPORTS = { importButtonCues: true, importButtonHistory: true, importButtonSettings: true, importButtonRatings: true };

it("imports cue/grid information from selected devices only", async () => {
  await renderWith({ importButtonCues: true, importButtonHistory: false, importButtonSettings: false });
  expect(importButton().disabled).toBe(true);
  click(box("USB A"));
  await settle();
  click(importButton());
  await settle();
  expect(importUsb).toHaveBeenCalledWith("/Volumes/USB A", true, false, false, false);
  expect(importUsb).toHaveBeenCalledTimes(1);
  expect(status()).toContain("updated 2 tracks");
});

it("says a stick whose cues already match changed nothing, rather than counting them as updated (#134)", async () => {
  await renderWith({ importButtonCues: true, importButtonHistory: false, importButtonSettings: false });
  importUsb.mockResolvedValueOnce({ tracks: 0, histories: 0, settings: 0, ratings: 0, skipped: 0, unchanged: 5 });
  click(box("USB A"));
  await settle();
  click(importButton());
  await settle();
  expect(status()).toContain("USB A: cues and beat grids already match your library; nothing was changed.");
  expect(status()).not.toContain("updated");
});

it("reports changed and already-matching tracks apart", async () => {
  await renderWith({ importButtonCues: true, importButtonHistory: false, importButtonSettings: false });
  importUsb.mockResolvedValueOnce({ tracks: 2, histories: 0, settings: 0, ratings: 0, skipped: 1, unchanged: 3 });
  click(box("USB A"));
  await settle();
  click(importButton());
  await settle();
  expect(status()).toContain("USB A: updated 2 tracks; 3 already up to date; skipped 1.");
});

it("says where imported CDJ/mixer settings go", async () => {
  await renderWith({ importButtonCues: false, importButtonHistory: false, importButtonSettings: true });
  importUsb.mockResolvedValueOnce({ tracks: 0, histories: 0, settings: 3, ratings: 0, skipped: 0 });
  click(box("USB A"));
  await settle();
  click(importButton());
  await settle();
  expect(status()).toContain("USB A: imported 3 CDJ/mixer settings files. Sync gives them to USB devices that have no settings of their own.");
});

it("counts one updated track, history entry or settings file in the singular", async () => {
  await renderWith({ importButtonCues: true, importButtonHistory: true, importButtonSettings: true });
  importUsb
    .mockResolvedValueOnce({ tracks: 1, histories: 0, settings: 0, ratings: 0, skipped: 0, unchanged: 0 })
    .mockResolvedValueOnce({ tracks: 0, histories: 1, settings: 0, ratings: 0, skipped: 0 })
    .mockResolvedValueOnce({ tracks: 0, histories: 0, settings: 1, ratings: 0, skipped: 0 });
  click(box("USB A"));
  await settle();
  click(importButton());
  await settle();
  expect(status()).toContain("USB A: updated 1 track.");
  expect(status()).toContain("USB A: imported 1 play-history entry.");
  expect(status()).toContain("USB A: imported 1 CDJ/mixer settings file. Sync gives it to USB devices that have no settings of their own.");
});

it("says when a stick has no history or settings to import", async () => {
  await renderWith({ importButtonCues: false, importButtonHistory: true, importButtonSettings: true });
  importUsb
    .mockResolvedValueOnce({ tracks: 0, histories: 0, settings: 0, ratings: 0, skipped: 0 })
    .mockResolvedValueOnce({ tracks: 0, histories: 0, settings: 0, ratings: 0, skipped: 0 });
  click(box("USB A"));
  await settle();
  click(importButton());
  await settle();
  expect(status()).toContain("USB A: no new play-history entries.");
  expect(status()).toContain("USB A: no CDJ/mixer settings files found.");
});

it("has only SYNC and Import: no import ticks in the window (#199)", async () => {
  await renderWith(ALL_IMPORTS);
  for (const label of ["Cues and beat grids", "Play history", "CDJ/mixer settings", "Track ratings"]) {
    expect([...host.querySelectorAll("label")].some(l => l.textContent?.trim() === label), label).toBe(false);
  }
  expect(host.querySelector("fieldset")).toBeNull();
  expect(syncButton()).not.toBeNull();
  expect(importButton()).toBeTruthy();
});

it("imports exactly the kinds turned on in Preferences, in order, without asking (#199)", async () => {
  await renderWith({ importButtonCues: false, importButtonHistory: true, importButtonSettings: true, importButtonRatings: true });
  importUsb
    .mockResolvedValueOnce({ tracks: 0, histories: 2, settings: 0, ratings: 0, skipped: 0 })
    .mockResolvedValueOnce({ tracks: 0, histories: 0, settings: 1, ratings: 0, skipped: 0 })
    .mockResolvedValueOnce({ tracks: 0, histories: 0, settings: 0, ratings: 3, skipped: 0 });
  click(box("USB A"));
  await settle();
  expect(importButton().title).toBe("Import play history, CDJ/mixer settings, track ratings from the selected USB devices.");
  click(importButton());
  await settle();
  expect(confirmExport).not.toHaveBeenCalled();
  expect(importUsb.mock.calls).toEqual([
    ["/Volumes/USB A", false, true, false, false],
    ["/Volumes/USB A", false, false, true, false],
    ["/Volumes/USB A", false, false, false, true],
  ]);
  expect(status()).toContain("USB A: imported 3 track ratings.");
});

it("Import cannot be pressed when nothing is turned on in Preferences, and says where to choose", async () => {
  await renderWith({ importButtonCues: false, importButtonHistory: false, importButtonSettings: false, importButtonRatings: false });
  click(box("USB A"));
  await settle();
  expect(importButton().disabled).toBe(true);
  expect(importButton().title).toBe("Nothing is set to import. Choose what Import brings back in Preferences.");
});

it("Change import preferences opens USB Export at its Import section", async () => {
  const fallback = vi.fn();
  await renderWith(ALL_IMPORTS, false, fallback);
  const open = importPreferencesButton();
  expect(open).not.toBeNull();
  expect(open?.title).toBe("Change import preferences");
  click(open);
  await settle();
  expect(openPreferences).toHaveBeenCalledExactlyOnceWith("usbExportImport");
  expect(fallback).not.toHaveBeenCalled();
  expect(importUsb).not.toHaveBeenCalled();
});

it("Change sync preferences beside SYNC opens USB Export at its Sync section", async () => {
  const fallback = vi.fn();
  await renderWith(ALL_IMPORTS, false, fallback);
  const open = host.querySelector<HTMLButtonElement>('button[aria-label="Change sync preferences"]');
  expect(open?.title).toBe("Change sync preferences");
  click(open);
  await settle();
  expect(openPreferences).toHaveBeenCalledExactlyOnceWith("usbExportSync");
  expect(fallback).not.toHaveBeenCalled();
  expect(syncDevices).not.toHaveBeenCalled();
});

it("Import is drawn as SYNC is", async () => {
  await renderWith(ALL_IMPORTS);
  const sync = host.querySelector<HTMLButtonElement>('button[aria-label="SYNC"]')!;
  expect(importButton().className).toBe(sync.className);
});

it("Change import preferences draws Preferences over the window where none can open", async () => {
  const fallback = vi.fn();
  openPreferences.mockResolvedValueOnce(false);
  await renderWith(ALL_IMPORTS, false, fallback);
  click(importPreferencesButton());
  await settle();
  expect(fallback).toHaveBeenCalledExactlyOnceWith("usbExportImport");
});

it("library protection leaves only settings to import, and says why the rest were left out", async () => {
  await renderWith(ALL_IMPORTS, true);
  click(box("USB A"));
  await settle();
  click(importButton());
  await settle();
  expect(importUsb).toHaveBeenCalledExactlyOnceWith("/Volumes/USB A", false, false, true, false);
  expect(status()).toContain("Turn off Library Protection to import cues and grids.");
  expect(status()).toContain("Turn off Library Protection to import track ratings.");
});

it("imports history explicitly and offers details and retry after a failure", async () => {
  await renderWith({ importButtonCues: false, importButtonHistory: true, importButtonSettings: false });
  click(box("USB A"));
  await settle();
  importUsb.mockRejectedValueOnce(new Error("Could not read play history: damaged database"));
  click(importButton());
  await settle();
  expect(importUsb).toHaveBeenCalledWith("/Volumes/USB A", false, true, false, false);
  expect(host.querySelector('[role="alert"]')?.textContent).toContain("damaged database");
  expect([...host.querySelectorAll("button")].some(button => button.textContent?.includes("Show details"))).toBe(true);
  const retry = [...host.querySelectorAll("button")].find(button => button.textContent?.includes("Retry import"));
  expect(retry).toBeTruthy();
  click(retry);
  await settle();
  expect(importUsb).toHaveBeenCalledTimes(2);
  expect(importUsb).toHaveBeenLastCalledWith("/Volumes/USB A", false, true, false, false);
});

it("names a USB history skipped for ambiguous play order", async () => {
  await renderWith({ importButtonCues: false, importButtonHistory: true, importButtonSettings: false });
  click(box("USB A"));
  await settle();
  importUsb.mockResolvedValueOnce({
    tracks: 0, histories: 2, settings: 0, ratings: 0, skipped: 3,
    ambiguousHistoryOrder: ["Damaged history"],
  });
  click(importButton());
  await settle();
  expect(status()).toContain("USB A: imported 2 play-history entries.");
  expect(status()).toContain("USB A: History ‘Damaged history’ was left on the USB because the selected USB database has invalid play positions.");
});

it("names a USB history with different new plays in each catalog", async () => {
  await renderWith({ importButtonCues: false, importButtonHistory: true, importButtonSettings: false });
  click(box("USB A"));
  await settle();
  importUsb.mockResolvedValueOnce({
    tracks: 0, histories: 0, settings: 0, ratings: 0, skipped: 8,
    conflictingHistories: ["Friday set"],
  });
  click(importButton());
  await settle();
  expect(status()).toContain("USB A: History ‘Friday set’ was left on the USB because Device Library and OneLibrary contain different new plays.");
  expect(status()).not.toContain("no new play-history entries");
});

it("says when imported USB history left DJ Play Count unchanged", async () => {
  await renderWith({ importButtonCues: false, importButtonHistory: true, importButtonSettings: false });
  click(box("USB A"));
  await settle();
  const note = "USB A: DJ Play Count was not changed for these entries because this USB has no verified history tracking.";
  importUsb.mockResolvedValueOnce({ tracks: 0, histories: 3, settings: 0, ratings: 0, skipped: 0, uncountedHistoryPlays: 3 });
  click(importButton());
  await settle();
  expect(status()).toContain("USB A: imported 3 play-history entries.");
  expect(status()).toContain(note);
  importUsb.mockResolvedValueOnce({ tracks: 0, histories: 1, settings: 0, ratings: 0, skipped: 0 });
  click(importButton());
  await settle();
  expect(status()).toContain("USB A: imported 1 play-history entry.");
  expect(status()).not.toContain(note);
});

it("reports cleared ratings and a stick with no rating changes", async () => {
  await renderWith({ importButtonCues: false, importButtonHistory: false, importButtonSettings: false, importButtonRatings: true });
  click(box("USB A"));
  await settle();
  importUsb.mockResolvedValueOnce({ tracks: 0, histories: 0, settings: 0, ratings: 1, skipped: 0 });
  click(importButton());
  await settle();
  expect(importUsb).toHaveBeenCalledExactlyOnceWith("/Volumes/USB A", false, false, false, true);
  expect(status()).toContain("USB A: imported 1 track rating.");
  importUsb.mockResolvedValueOnce({ tracks: 0, histories: 0, settings: 0, ratings: 0, skipped: 0 });
  click(importButton());
  await settle();
  expect(status()).toContain("USB A: no new track ratings.");
});

it("reports that ratings were skipped when the USB has no verified baseline", async () => {
  await renderWith({ importButtonCues: false, importButtonHistory: false, importButtonSettings: false, importButtonRatings: true });
  click(box("USB A"));
  await settle();
  const warning = "Track ratings were not imported: no export baseline for this library was found. Sync this USB to create one.";
  importUsb.mockResolvedValueOnce({ tracks: 0, histories: 0, settings: 0, ratings: 0, skipped: 0, warnings: [warning] });
  click(importButton());
  await settle();
  expect(status()).toContain(`USB A: ${warning}`);
  expect(status()).not.toContain("USB A: no new track ratings.");
});

it("reports the desktop ratings a device rating replaced", async () => {
  await renderWith({ importButtonCues: false, importButtonHistory: false, importButtonSettings: false, importButtonRatings: true });
  click(box("USB A"));
  await settle();
  importUsb.mockResolvedValueOnce({ tracks: 0, histories: 0, settings: 0, ratings: 2, skipped: 0, warnings: ["Device ratings replaced 1 rating also edited in your library."] });
  click(importButton());
  await settle();
  expect(status()).toContain("USB A: imported 2 track ratings.");
  expect(status()).toContain("USB A: Device ratings replaced 1 rating also edited in your library.");
});

it("blocks rating imports under Library Protection and while rekordbox is open", async () => {
  const options = { importButtonCues: false, importButtonHistory: false, importButtonSettings: false, importButtonRatings: true };
  await renderWith(options, true);
  click(box("USB A"));
  await settle();
  expect(importButton().disabled).toBe(true);
  expect(importButton().title).toBe("Turn off Library Protection to import track ratings.");
  rekordboxOpen = true;
  act(() => root.unmount());
  root = createRoot(host);
  await renderWith(options);
  click(box("USB A"));
  await settle();
  expect(importButton().disabled).toBe(true);
  expect(importButton().title).toBe("Quit rekordbox to import track ratings.");
  expect(importUsb).not.toHaveBeenCalled();
});

it("says beside Import why it is greyed under Library Protection, without hovering, and offers Preferences (#790)", async () => {
  await renderWith({ importButtonCues: true, importButtonHistory: true, importButtonSettings: false, importButtonRatings: true }, true);
  click(box("USB A"));
  await settle();
  expect(importButton().disabled).toBe(true);
  const hint = host.querySelector("#import-blocked-hint");
  expect(hint?.textContent).toContain("Turn off Library Protection to import cues and grids.");
  expect(hint?.textContent).toContain("Turn off Library Protection to import play history.");
  expect(hint?.textContent).toContain("Turn off Library Protection to import track ratings.");
  expect(importButton().getAttribute("aria-describedby")).toBe("import-blocked-hint");
  click([...hint?.querySelectorAll("button") ?? []].find(b => b.textContent === "Open Preferences"));
  await settle();
  expect(openPreferences).toHaveBeenCalledExactlyOnceWith("usbExportImport");
  expect(importUsb).not.toHaveBeenCalled();
});

it("shows no import hint when Import can run", async () => {
  await renderWith({ importButtonCues: true, importButtonHistory: false, importButtonSettings: false, importButtonRatings: false });
  click(box("USB A"));
  await settle();
  expect(host.querySelector("#import-blocked-hint")).toBeNull();
});

it("rechecks rekordbox when Import is clicked", async () => {
  await renderWith({ importButtonCues: false, importButtonHistory: false, importButtonSettings: false, importButtonRatings: true });
  click(box("USB A"));
  await settle();
  rekordboxOpen = true;
  click(importButton());
  await settle();
  expect(importUsb).not.toHaveBeenCalled();
  expect(host.querySelector('[role="alert"]')?.textContent).toContain("Quit rekordbox to import track ratings.");
});

it("opening and closing a USB does not select it for synchronization", async () => {
  expect(host.querySelector('[aria-label="USB A library"]')).toBeNull();
  click(host.querySelector<HTMLButtonElement>('button[aria-label="Expand USB A"]'));
  await settle();
  expect(host.querySelector('[aria-label="USB A library"]')?.textContent).toContain("Closing");
  click(host.querySelector<HTMLButtonElement>('button[aria-label="Collapse USB A"]'));
  await settle();
  expect(host.querySelector('[aria-label="USB A library"]')).toBeNull();
  expect(box("USB A")?.checked).toBe(false);
});


it("keeps devices and conversion progress visible while a stick's library read waits (#798)", async () => {
  const backend = await getBackend();
  let finishRead: ((state: DeviceSyncState) => void) | undefined;
  const waiting = new Promise<DeviceSyncState>(resolve => { finishRead = resolve; });
  const converting = { ...stick("USB C"), busy: true };
  listDevices.mockResolvedValue([...DEVICES, converting]);
  __setBackend({ ...backend, deviceSyncState: path => path === converting.path ? waiting : backend.deviceSyncState(path) });
  act(() => {
    exportProgress?.({ path: converting.path, state: "converting", done: 1, total: 4, title: "Converting track" });
    devicesChanged?.();
  });
  await settle();
  for (const name of ["USB A", "USB B", "USB C"]) expect(box(name)).not.toBeNull();
  expect(host.querySelector('progress[aria-label="Exporting USB C"]')?.getAttribute("value")).toBe("25");
  expect(host.textContent).toContain("Converting track");
  // No device-library reply has been needed to render the device or its job.
  act(() => { finishRead?.({ selected: [], onDevice: ["Converted playlist"], automatic: false }); });
  await settle();
  act(() => { exportProgress?.({ path: converting.path, state: "done", done: 4, total: 4, title: "" }); });
  click(host.querySelector<HTMLButtonElement>('button[aria-label="Expand USB C"]'));
  await settle();
  expect(host.querySelector('[aria-label="USB C library"]')?.textContent).toContain("Converted playlist");
});

it("says why a listed drive the OS refuses RBXport looks empty and cannot be read (#803)", async () => {
  const refused = { ...stick("USB C"), accessDenied: true };
  listDevices.mockResolvedValue([...DEVICES, refused]);
  act(() => { devicesChanged?.(); });
  await settle();
  expect(box("USB C")).not.toBeNull();
  const alert = [...host.querySelectorAll('[role="alert"]')].find(node => node.textContent?.includes("Removable Volumes"));
  expect(alert?.textContent).toContain("macOS did not let RBXport open this drive");
  expect(alert?.textContent).toContain("Files & Folders");
  // Only the refused drive carries it.
  expect(host.textContent?.match(/Removable Volumes/g)).toHaveLength(1);
});

it("says a drive that failed to read is unknown, not empty or refused", async () => {
  listDevices.mockResolvedValue([...DEVICES, { ...stick("USB C"), unreadable: true }]);
  act(() => { devicesChanged?.(); });
  await settle();
  const alert = [...host.querySelectorAll('[role="alert"]')].find(node => node.textContent?.includes("could not read this drive"));
  expect(alert?.textContent).toContain("what is on it is unknown");
  expect(host.textContent).not.toContain("Removable Volumes");
  expect(host.textContent).not.toContain("was not allowed to open this drive");
});

it("does not send a non-Mac user to a macOS privacy setting for a refused drive (#803)", async () => {
  Object.defineProperty(navigator, "platform", { configurable: true, value: "Win32" });
  act(() => root.unmount());
  root = createRoot(host);
  act(() => root.render(<SyncManager onClose={onClose} />));
  await settle();
  listDevices.mockResolvedValue([...DEVICES, { ...stick("USB C"), accessDenied: true }]);
  act(() => { devicesChanged?.(); });
  await settle();
  const alert = [...host.querySelectorAll('[role="alert"]')].find(node => node.textContent?.includes("was not allowed to open this drive"));
  expect(alert?.textContent).toContain("Check that your account can read and write it");
  expect(host.textContent).not.toContain("Removable Volumes");
  expect(host.textContent).not.toContain("macOS");
});

it("connection changes refresh only the device list; SYNC never imports (#199)", async () => {
  expect(importUsb).not.toHaveBeenCalled();
  listDevices.mockResolvedValueOnce([...DEVICES, stick("USB C")]);
  act(() => { devicesChanged?.(); });
  await settle();
  listDevices.mockResolvedValue([...DEVICES, stick("USB C")]);
  expect(box("USB C")).not.toBeNull();
  expect(importUsb).not.toHaveBeenCalled();
  expect(syncDevices).not.toHaveBeenCalled();
  click(box("Closing"));
  click(box("USB C"));
  await settle();
  click(syncButton());
  await settle();
  expect(syncDevices).toHaveBeenCalledTimes(1);
  expect(importUsb).not.toHaveBeenCalled();
});

it("SYNC imports nothing whatever Import is set to bring back, even under Library Protection (#199)", async () => {
  for (const protectLibrary of [false, true]) {
    importUsb.mockClear();
    syncDevices.mockClear();
    await renderWith(ALL_IMPORTS, protectLibrary);
    click(box("Closing"));
    click(box("USB B"));
    await settle();
    click(syncButton());
    await settle();
    expect(importUsb, `protectLibrary=${protectLibrary}`).not.toHaveBeenCalled();
    expect(syncDevices, `protectLibrary=${protectLibrary}`).toHaveBeenCalledTimes(1);
    expect(status()).not.toContain("import");
    act(() => root.unmount());
    root = createRoot(host);
  }
});

it("does not paint a late preview for an older playlist selection", async () => {
  vi.useFakeTimers();
  let old: ((value: SyncEstimate[]) => void) | undefined;
  estimateSync.mockImplementationOnce(() => new Promise<SyncEstimate[]>(resolve => { old = resolve; }));
  click(box("Closing")); click(box("USB B"));
  await act(async () => { await vi.advanceTimersByTimeAsync(250); });
  click(box("Warm Up"));
  await act(async () => { await vi.advanceTimersByTimeAsync(250); });
  expect(host.textContent).toContain("2.0 GB to add");
  act(() => { old?.([{ path: "/Volumes/USB B", copyBytes: 10 * 1024 ** 3, reuseBytes: 0, freeBytes: 0, tracksNew: 100, tracksChanged: 0, tracksKept: 0, tracksRemoved: 0, tracksMissing: 0, approximate: false }]); });
  await settle();
  expect(host.textContent).toContain("2.0 GB to add"); expect(host.textContent).not.toContain("10.0 GB to add");
});

it("does not apply older progress sequences or jobs to an active export", () => {
  const job: ExportProgress = { path: "/Volumes/USB B", state: "copying", done: 2, total: 10, title: "Current", jobId: "20", sequence: 5 };
  act(() => exportProgress?.(job));
  act(() => exportProgress?.({ ...job, state: "failed", title: "Late event", sequence: 4 }));
  act(() => exportProgress?.({ ...job, state: "done", jobId: "19", sequence: 100 }));
  expect(host.textContent).toContain("Copying audio20%Current"); expect(host.textContent).not.toContain("Late event");
});

it("stops each cancellable stick but leaves publication alone", async () => {
  act(() => {
    exportProgress?.({ path: "/Volumes/USB A", state: "copying", done: 0, total: 1, title: "A", canCancel: true });
    exportProgress?.({ path: "/Volumes/USB B", state: "converting", done: 0, total: 1, title: "B", canCancel: true });
    exportProgress?.({ path: "/Volumes/Other", state: "publishing", done: 0, total: 0, title: "", canCancel: false });
  });
  click([...host.querySelectorAll("button")].find(b => b.textContent === "Stop all exports")); await settle();
  expect(cancelExport.mock.calls.map(call => call[0]).sort()).toEqual(["/Volumes/USB A", "/Volumes/USB B"]);
});

it("passes the full integrity check set in Preferences to the backend", async () => {
  await renderWith({ verifyAllFiles: true });
  click(box("Closing")); click(box("USB B")); await settle();
  expect(box("Verify all files (slower)")).toBeNull();
  click(host.querySelector<HTMLButtonElement>('button[aria-label="SYNC"]')); await settle();
  expect(syncDevices.mock.calls[0]?.[7]).toBe(true);
});

it("keeps an incomplete conversion estimate out of capacity projections and allows sync", async () => {
  vi.useFakeTimers();
  estimateSync.mockResolvedValueOnce([{
    path: "/Volumes/USB B", copyBytes: 40 * 1024 ** 3, reuseBytes: 0, freeBytes: 0,
    tracksNew: 1, tracksChanged: 0, tracksKept: 0, tracksRemoved: 0, tracksMissing: 0,
    approximate: true, unknownSize: true, peakBytes: 40 * 1024 ** 3, enoughSpace: false,
  }]);
  click(box("Closing")); click(box("USB B")); await settle();
  const storage = host.querySelector('[aria-label="USB B storage used"]');
  const measured = storage?.getAttribute("aria-valuenow");
  await act(async () => { await vi.advanceTimersByTimeAsync(250); });
  expect(host.textContent).toContain("Space estimate is incomplete");
  expect(host.textContent).not.toContain("more than fits");
  expect(host.textContent).not.toContain("to add");
  expect(host.textContent).not.toContain("Needs ");
  expect(host.textContent).not.toContain("left after sync");
  expect(host.textContent).not.toContain("Not enough temporary space");
  expect(storage?.getAttribute("aria-valuenow")).toBe(measured);
  expect(storage?.getAttribute("aria-valuetext")).not.toContain("left after sync");
  expect(storage?.querySelectorAll("span")).toHaveLength(1);
  expect(syncButton()?.disabled).toBe(false);
  click(syncButton()); await settle();
  expect(syncDevices.mock.calls[0]?.[1]).toEqual(["/Volumes/USB B"]);
});

it("excludes only a stick without enough temporary space, even when the final files fit", async () => {
  vi.useFakeTimers();
  estimateSync.mockImplementation((_playlists: string[], destinations: string[]) => Promise.resolve(destinations.map(path => ({
    path, copyBytes: 1024 ** 3, reuseBytes: 0, freeBytes: 2 * 1024 ** 3,
    tracksNew: 1, tracksChanged: 0, tracksKept: 0, tracksRemoved: 2, tracksMissing: 0, approximate: false,
    netAdditionalBytes: -(1024 ** 3), peakBytes: 26 * 1024 ** 3,
    availableBytes: 24 * 1024 ** 3, enoughSpace: path.endsWith("USB B"),
  }))));
  click(box("Closing")); click(box("USB A")); click(box("USB B")); await settle();
  await act(async () => { await vi.advanceTimersByTimeAsync(250); });
  expect(host.textContent).toContain("Needs 26.0 GB free while syncing");
  click(host.querySelector<HTMLButtonElement>('button[aria-label="SYNC"]')); await settle();
  expect(syncDevices.mock.calls[0]?.[1]).toEqual(["/Volumes/USB B"]);
  expect(status()).toContain("USB A: Not enough temporary space to sync safely");
});


it("shows a resolved per-stick estimate error beside only the affected drive", async () => {
  vi.useFakeTimers();
  const message = "USB sync conflict: That playlist is not in the library.";
  estimateSync.mockImplementation((_playlists: string[], destinations: string[]) => Promise.resolve(destinations.map(path => path.endsWith("USB A")
    ? { path, copyBytes: 0, reuseBytes: 0, freeBytes: 0, tracksNew: 0, tracksChanged: 0, tracksKept: 0, tracksRemoved: 0, tracksMissing: 0, approximate: true, unknownSize: true, error: message }
    : { path, copyBytes: 1024 ** 3, reuseBytes: 0, freeBytes: 2 * 1024 ** 3, tracksNew: 1, tracksChanged: 0, tracksKept: 0, tracksRemoved: 0, tracksMissing: 0, approximate: false, netAdditionalBytes: 1024 ** 3, peakBytes: 1024 ** 3, enoughSpace: true })));
  click(box("Closing")); click(box("USB A")); click(box("USB B")); await settle();
  await act(async () => { await vi.advanceTimersByTimeAsync(250); });
  const row = (name: string) => host.querySelector(`[aria-label="${name} storage used"]`)?.parentElement?.textContent ?? "";
  expect(row("USB A")).toContain(message);
  expect(row("USB B")).not.toContain(message);
  expect(row("USB B")).toContain("1.0 GB to add");
  expect(host.textContent).not.toContain("Could not calculate space.");
});

describe("whole-command estimate failures", () => {
  const loading = { kind: "notFound", message: "The library has not finished loading yet.", detail: "/private/estimate-sentinel" };

  it("explains an unfinished library without changing measured space or sync preflight", async () => {
    vi.useFakeTimers();
    estimateSync.mockRejectedValueOnce(loading);
    click(box("Closing")); click(box("USB B")); await settle();
    const storage = host.querySelector('[aria-label="USB B storage used"]');
    const measured = storage?.getAttribute("aria-valuenow");
    await act(async () => { await vi.advanceTimersByTimeAsync(250); });
    expect(host.textContent).toContain(loading.message);
    expect(host.textContent).not.toContain("estimate-sentinel");
    expect(host.textContent).not.toContain("Not enough temporary space");
    expect(host.textContent).not.toContain("Calculating space…");
    expect(storage?.getAttribute("aria-valuenow")).toBe(measured);
    expect(host.textContent).toContain("24.0 GB free (75%)");
    const sync = host.querySelector<HTMLButtonElement>('button[aria-label="SYNC"]');
    expect(sync?.disabled).toBe(false);
    click(sync); await settle();
    expect(validateExportFiles).toHaveBeenCalledWith(["p3"]);
    expect(syncDevices).toHaveBeenCalledTimes(1);
  });

  it.each([
    { kind: "internal", message: "The library has not finished loading yet.", detail: "/private/estimate-sentinel" },
    { kind: "notFound", message: "/private/estimate-sentinel" },
    new Error("/private/estimate-sentinel"),
    "/private/estimate-sentinel",
  ])("keeps unknown and internal errors generic without exposing details (%#)", async (error) => {
    vi.useFakeTimers();
    estimateSync.mockRejectedValueOnce(error);
    click(box("Closing")); click(box("USB B")); await settle();
    await act(async () => { await vi.advanceTimersByTimeAsync(250); });
    expect(host.textContent).toContain("Could not calculate space. Refresh the device and try again.");
    expect(host.textContent).not.toContain("estimate-sentinel");
    expect(host.textContent).not.toContain(loading.message);
  });

  it("logs only the kind of an unknown whole-command rejection", async () => {
    vi.useFakeTimers();
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    estimateSync.mockRejectedValueOnce({ kind: "internal", message: "/private/estimate-sentinel", detail: "/private/estimate-sentinel" });
    click(box("Closing")); click(box("USB B")); await settle();
    await act(async () => { await vi.advanceTimersByTimeAsync(250); });
    expect(warn).toHaveBeenCalledWith("sync estimate rejected", "internal");
    expect(JSON.stringify(warn.mock.calls)).not.toContain("estimate-sentinel");
    expect(host.textContent).toContain("Could not calculate space. Refresh the device and try again.");
    warn.mockRestore();
  });

  it("replaces loading guidance when the normal library-change retry succeeds", async () => {
    vi.useFakeTimers();
    estimateSync.mockRejectedValueOnce(loading);
    click(box("Closing")); click(box("USB B")); await settle();
    await act(async () => { await vi.advanceTimersByTimeAsync(250); });
    expect(host.textContent).toContain(loading.message);
    act(() => libraryChanged?.()); await settle();
    await act(async () => { await vi.advanceTimersByTimeAsync(250); });
    expect(estimateSync).toHaveBeenCalledTimes(2);
    expect(host.textContent).toContain("2.0 GB to add");
    expect(host.textContent).not.toContain(loading.message);
  });

  it("ignores a rejection from a retired playlist selection", async () => {
    vi.useFakeTimers();
    let rejectOld: ((error: unknown) => void) | undefined;
    estimateSync.mockImplementationOnce(() => new Promise<SyncEstimate[]>((_resolve, reject) => { rejectOld = reject; }));
    click(box("Closing")); click(box("USB B")); await settle();
    await act(async () => { await vi.advanceTimersByTimeAsync(250); });
    click(box("Warm Up")); await settle();
    await act(async () => { await vi.advanceTimersByTimeAsync(250); });
    act(() => rejectOld?.(loading)); await settle();
    expect(host.textContent).toContain("2.0 GB to add");
    expect(host.textContent).not.toContain(loading.message);
    expect(host.textContent).not.toContain("Could not calculate space.");
  });
  it("ignores a whole-command rejection after unmount", async () => {
    vi.useFakeTimers();
    let rejectOld: ((error: unknown) => void) | undefined;
    estimateSync.mockImplementationOnce(() => new Promise<SyncEstimate[]>((_resolve, reject) => { rejectOld = reject; }));
    click(box("Closing")); click(box("USB B")); await settle();
    await act(async () => { await vi.advanceTimersByTimeAsync(250); });
    act(() => root.unmount()); root = createRoot(host);
    act(() => rejectOld?.(loading)); await settle();
    expect(host.textContent).toBe("");
  });

});

it("retries a failed estimate on explicit Refresh even when device capacity is unchanged", async () => {
  vi.useFakeTimers();
  estimateSync.mockRejectedValueOnce(new Error("temporary estimate failure"));
  click(box("Closing")); click(box("USB B")); await settle();
  await act(async () => { await vi.advanceTimersByTimeAsync(250); });
  expect(estimateSync).toHaveBeenCalledTimes(1);
  expect(host.textContent).toContain("Could not calculate space. Refresh the device and try again.");
  const reads = listDevices.mock.calls.length;
  click([...host.querySelectorAll("button")].find(button => button.textContent === "Refresh"));
  await settle();
  expect(listDevices.mock.calls.length).toBe(reads + 1);
  await act(async () => { await vi.advanceTimersByTimeAsync(250); });
  expect(estimateSync).toHaveBeenCalledTimes(2);
  expect(host.textContent).toContain("2.0 GB to add");
  expect(host.textContent).not.toContain("Could not calculate space.");
});


it("does not retry unchanged estimates on background device notifications", async () => {
  vi.useFakeTimers();
  click(box("Closing")); click(box("USB B")); await settle();
  await act(async () => { await vi.advanceTimersByTimeAsync(250); });
  expect(estimateSync).toHaveBeenCalledTimes(1);
  act(() => devicesChanged?.()); await settle();
  await act(async () => { await vi.advanceTimersByTimeAsync(250); });
  expect(estimateSync).toHaveBeenCalledTimes(1);
  expect(host.textContent).toContain("2.0 GB to add");
});


it("combines changed capacity and explicit Refresh into one fresh estimate", async () => {
  vi.useFakeTimers();
  let old: ((value: SyncEstimate[]) => void) | undefined;
  estimateSync.mockImplementationOnce(() => new Promise<SyncEstimate[]>(resolve => { old = resolve; }));
  click(box("Closing")); click(box("USB B")); await settle();
  await act(async () => { await vi.advanceTimersByTimeAsync(250); });
  expect(estimateSync).toHaveBeenCalledTimes(1);
  listDevices.mockResolvedValueOnce(DEVICES.map(device => ({ ...device, freeBytes: 12 * 1024 ** 3 })));
  click([...host.querySelectorAll("button")].find(button => button.textContent === "Refresh"));
  await settle();
  await act(async () => { await vi.advanceTimersByTimeAsync(250); });
  expect(estimateSync).toHaveBeenCalledTimes(2);
  expect(host.textContent).toContain("2.0 GB to add");
  act(() => old?.([{ path: "/Volumes/USB B", copyBytes: 0, reuseBytes: 0, freeBytes: 0, tracksNew: 0, tracksChanged: 0, tracksKept: 0, tracksRemoved: 0, tracksMissing: 0, approximate: true, error: "retired estimate" }]));
  await settle();
  expect(host.textContent).not.toContain("retired estimate");
  expect(host.textContent).toContain("2.0 GB to add");
});

it("retains an estimate failure if explicit device Refresh itself fails", async () => {
  vi.useFakeTimers();
  estimateSync.mockRejectedValueOnce(new Error("temporary estimate failure"));
  click(box("Closing")); click(box("USB B")); await settle();
  await act(async () => { await vi.advanceTimersByTimeAsync(250); });
  listDevices.mockRejectedValueOnce(new Error("temporary enumeration failure"));
  click([...host.querySelectorAll("button")].find(button => button.textContent === "Refresh"));
  await settle();
  await act(async () => { await vi.advanceTimersByTimeAsync(250); });
  expect(estimateSync).toHaveBeenCalledTimes(1);
  expect(host.textContent).toContain("Could not calculate space.");
  expect(host.textContent).toContain("Couldn’t read USB devices.");
});


it("retires an older background device scan after an explicit Refresh", async () => {
  vi.useFakeTimers();
  click(box("Closing")); click(box("USB B")); await settle();
  await act(async () => { await vi.advanceTimersByTimeAsync(250); });
  let old: ((devices: Device[]) => void) | undefined;
  listDevices.mockImplementationOnce(() => new Promise<Device[]>(resolve => { old = resolve; }));
  act(() => devicesChanged?.()); await settle();
  act(() => devicesChanged?.()); await settle();
  click([...host.querySelectorAll("button")].find(button => button.textContent === "Refresh"));
  await settle();
  await act(async () => { await vi.advanceTimersByTimeAsync(250); });
  expect(estimateSync).toHaveBeenCalledTimes(2);
  act(() => old?.([])); await settle();
  expect(box("USB B")?.checked).toBe(true);
  expect(host.textContent).toContain("2.0 GB to add");
  expect(estimateSync).toHaveBeenCalledTimes(2);
});


it.each([[false, false], [false, true], [true, false], [true, true]])("carries explicit estimate retry to a newer device scan (newer finishes first=%s, capacity changes=%s)", async (newerFirst, capacityChanges) => {
  vi.useFakeTimers();
  click(box("Closing")); click(box("USB B")); await settle();
  await act(async () => { await vi.advanceTimersByTimeAsync(250); });
  let manual: ((devices: Device[]) => void) | undefined;
  let newer: ((devices: Device[]) => void) | undefined;
  listDevices.mockImplementationOnce(() => new Promise<Device[]>(resolve => { manual = resolve; }));
  click([...host.querySelectorAll("button")].find(button => button.textContent === "Refresh")); await settle();
  listDevices.mockImplementationOnce(() => new Promise<Device[]>(resolve => { newer = resolve; }));
  act(() => devicesChanged?.()); await settle();
  const changed = DEVICES.map(device => ({ ...device, freeBytes: (capacityChanges ? 12 : 24) * 1024 ** 3 }));
  if (!newerFirst) {
    act(() => manual?.(DEVICES)); await settle();
    await act(async () => { await vi.advanceTimersByTimeAsync(250); });
    expect(estimateSync).toHaveBeenCalledTimes(1);
    expect([...host.querySelectorAll("button")].find(button => button.textContent === "Refreshing…")?.disabled).toBe(true);
  }
  act(() => newer?.(changed)); await settle();
  await act(async () => { await vi.advanceTimersByTimeAsync(250); });
  expect(estimateSync).toHaveBeenCalledTimes(2);
  expect(estimateSync.mock.calls[1]?.slice(0, 2)).toEqual([["p3"], ["/Volumes/USB B"]]);
  if (newerFirst) { act(() => manual?.([])); await settle(); }
  await act(async () => { await vi.advanceTimersByTimeAsync(250); });
  expect(estimateSync).toHaveBeenCalledTimes(2);
  expect(box("USB B")?.checked).toBe(true);
  expect(host.textContent).toContain(capacityChanges ? "12.0 GB free" : "24.0 GB free");
  expect(host.textContent).toContain("2.0 GB to add");
});

it("ignores an older device scan rejection after successful manual Refresh", async () => {
  vi.useFakeTimers();
  click(box("Closing")); click(box("USB B")); await settle();
  await act(async () => { await vi.advanceTimersByTimeAsync(250); });
  let rejectOld: ((error: Error) => void) | undefined;
  listDevices.mockImplementationOnce(() => new Promise<Device[]>((_resolve, reject) => { rejectOld = reject; }));
  act(() => devicesChanged?.()); await settle();
  act(() => devicesChanged?.()); await settle();
  click([...host.querySelectorAll("button")].find(button => button.textContent === "Refresh")); await settle();
  await act(async () => { await vi.advanceTimersByTimeAsync(250); });
  act(() => rejectOld?.(new Error("retired enumeration failure"))); await settle();
  expect(host.textContent).not.toContain("Couldn’t read USB devices.");
  expect(box("USB B")?.checked).toBe(true);
  expect(estimateSync).toHaveBeenCalledTimes(2);
});

it("preserves current device removal and retires a failed winning refresh", async () => {
  vi.useFakeTimers();
  click(box("Closing")); click(box("USB B")); await settle();
  await act(async () => { await vi.advanceTimersByTimeAsync(250); });
  let manual: ((devices: Device[]) => void) | undefined;
  listDevices.mockImplementationOnce(() => new Promise<Device[]>(resolve => { manual = resolve; }));
  click([...host.querySelectorAll("button")].find(button => button.textContent === "Refresh")); await settle();
  listDevices.mockRejectedValueOnce(new Error("current enumeration failure"));
  act(() => devicesChanged?.()); await settle();
  expect(host.textContent).toContain("Couldn’t read USB devices.");
  act(() => manual?.(DEVICES)); await settle();
  await act(async () => { await vi.advanceTimersByTimeAsync(250); });
  expect(estimateSync).toHaveBeenCalledTimes(1);
  expect(host.textContent).toContain("Couldn’t read USB devices.");
  listDevices.mockResolvedValueOnce([]);
  act(() => devicesChanged?.()); await settle();
  expect(box("USB B")).toBeNull();
  expect(syncButton()?.disabled).toBe(true);
  expect(host.textContent).not.toContain("Couldn’t read USB devices.");
});


describe("post-sync device refresh ownership", () => {
  it.each(["discovery", "contents"] as const)("distinguishes a completed export from pending %s refresh", async (stage) => {
    click(box("Closing"));
    click(box("USB B"));
    await settle();
    const backend = await getBackend();
    let finish!: () => void;
    const pending = new Promise<void>(resolve => { finish = resolve; });
    const readState = vi.spyOn(backend, "deviceSyncState");
    syncDevices.mockImplementationOnce(() => {
      if (stage === "discovery") listDevices.mockImplementationOnce(async () => { await pending; return DEVICES; });
      else readState.mockImplementationOnce(async () => { await pending; return UNRECORDED["/Volumes/USB B"]!; });
      exportProgress?.({ path: "/Volumes/USB B", state: "done", done: 10, total: 10, title: "", jobId: "1", sequence: 2 });
      return Promise.resolve([report("/Volumes/USB B", 10)]);
    });
    const sync = syncButton()!;
    click(sync);
    await settle();
    await settle();
    const meter = host.querySelector<HTMLProgressElement>('progress[aria-label="Exporting USB B"]');
    expect(status()).toBe("Sync complete.");
    expect(meter?.dataset.state).toBe("done");
    expect(meter?.value).toBe(100);
    expect(host.querySelector('[aria-label="USB B export report"]')?.textContent).toContain("10 tracks added");
    expect(sync.disabled).toBe(true);
    expect(sync.getAttribute("aria-busy")).toBe("true");
    expect(host.querySelector<HTMLButtonElement>('button[aria-label="Eject USB B"]')?.disabled).toBe(true);
    expect(box("Eject after syncing")?.disabled).toBe(true);
    click(sync);
    expect(syncDevices).toHaveBeenCalledTimes(1);
    const pendingLabel = sync.textContent;
    act(() => finish());
    await settle();
    await settle();
    expect(sync.disabled).toBe(false);
    expect(sync.hasAttribute("aria-busy")).toBe(false);
    expect(status()).toBe("Sync complete.");
    // Export is terminal: the remaining work must not still be called syncing.
    expect(pendingLabel?.trim()).toBe("Refreshing…");
  });

  it("keeps a final sync error visible when queued progress arrives during refresh", async () => {
    click(box("Closing"));
    click(box("USB B"));
    await settle();
    let finishRefresh!: () => void;
    const pendingRefresh = new Promise<void>(resolve => { finishRefresh = resolve; });
    let deliverQueuedProgress: (() => void) | undefined;
    const message = "USB B: Could not write the playlist.";
    syncDevices.mockImplementationOnce(() => {
      const listener = progress!;
      deliverQueuedProgress = () => listener({ path: "/Volumes/USB B", state: "writing" });
      listDevices.mockImplementationOnce(async () => { await pendingRefresh; return DEVICES; });
      return Promise.resolve([{ path: "/Volumes/USB B", error: "Could not write the playlist." }]);
    });
    click(syncButton());
    await settle();
    await settle();
    expect(syncButton()?.textContent?.trim()).toBe("Refreshing…");
    expect(status()).toBe(message);
    expect(progress).toBeNull();
    act(() => deliverQueuedProgress!());
    expect(status()).toBe(message);
    act(() => finishRefresh());
    await settle();
    expect(status()).toBe(message);
    expect(syncButton()?.disabled).toBe(false);
  });

  it.each(["discovery", "contents"] as const)("retains the completed report and releases controls when post-sync %s fails", async (stage) => {
    click(box("Closing")); click(box("USB B")); await settle();
    const backend = await getBackend();
    syncDevices.mockImplementationOnce(() => {
      if (stage === "discovery") listDevices.mockRejectedValueOnce(new Error("read failed"));
      else vi.spyOn(backend, "deviceSyncState").mockRejectedValueOnce(new Error("read failed"));
      return Promise.resolve([report("/Volumes/USB B", 10)]);
    });
    click(syncButton()); await settle(); await settle();
    expect(status()).toBe("Sync complete.");
    if (stage === "discovery") expect(host.textContent).toContain("Couldn’t read USB devices. Click Refresh to try again.");
    expect(host.querySelector('[aria-label="USB B export report"]')?.textContent).toContain("10 tracks added");
    expect(syncButton()?.disabled).toBe(false);
    expect(syncButton()?.hasAttribute("aria-busy")).toBe(false);
  });

  it("reports a rejected sync without entering post-result refresh", async () => {
    click(box("Closing")); click(box("USB B")); await settle();
    const calls = listDevices.mock.calls.length;
    syncDevices.mockRejectedValueOnce(new Error("export refused"));
    click(syncButton()); await settle(); await settle();
    expect(status()).toBe("export refused");
    expect(listDevices).toHaveBeenCalledTimes(calls + 1); // preflight discovery only
    expect(host.querySelector('[aria-label="USB B export report"]')).toBeNull();
    expect(syncButton()?.disabled).toBe(false);
    expect(syncButton()?.hasAttribute("aria-busy")).toBe(false);
  });
});


describe("mounted-volume catalog identity", () => {
  const first = stick("USB A");
  const original = stick("USB B");
  const path = original.path;
  const replacement = { ...original, volumeId: "dev:replacement", totalBytes: 10 ** 12, fileSystem: "exFAT", removable: false };
  const state = (name: string, selected: DeviceSyncState["selected"] = []): DeviceSyncState => ({ selected, onDevice: [name], automatic: false });
  const rescan = async (devices: Device[]) => {
    listDevices.mockResolvedValue(devices);
    act(() => devicesChanged?.());
    await settle();
  };
  const refresh = async () => {
    click([...host.querySelectorAll("button")].find(button => button.textContent === "Refresh"));
    await settle();
  };

  it("retries only failed catalog reads on Refresh without duplicating a pending retry", async () => {
    const backend = await getBackend();
    const read = vi.spyOn(backend, "deviceSyncState");
    let finish!: (value: DeviceSyncState) => void;
    read.mockRejectedValueOnce(new Error("USB temporarily unreadable"))
      .mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
    await expand("USB B");
    expect(host.textContent).toContain("USB temporarily unreadable");

    await refresh();
    expect(read.mock.calls).toEqual([[path], [path]]);
    await refresh();
    expect(read.mock.calls).toEqual([[path], [path]]);
    act(() => finish(state("Recovered USB contents")));
    await settle();
    expect(host.textContent).toContain("Recovered USB contents");
    expect(host.textContent).not.toContain("USB temporarily unreadable");

    await refresh();
    expect(read.mock.calls).toEqual([[path], [path]]);
  });

  it("keeps a newer read of the same volume when a Refresh retry finishes late", async () => {
    const backend = await getBackend();
    const read = vi.spyOn(backend, "deviceSyncState");
    let finish!: (value: DeviceSyncState) => void;
    read.mockRejectedValueOnce(new Error("USB temporarily unreadable"))
      .mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }))
      .mockResolvedValueOnce(state("Newer USB contents", [{ libraryId: "p2", name: "Main Set" }]));
    await expand("USB B");

    await refresh();
    expect(read).toHaveBeenCalledTimes(2);
    click(box("USB B"));
    await settle();
    expect(box("Main Set")?.checked).toBe(true);
    act(() => finish(state("Older USB contents")));
    await settle();
    expect(host.textContent).toContain("Newer USB contents");
    expect(host.textContent).not.toContain("Older USB contents");
  });

  it("keeps the explicit tick action separate from later catalog reads on the same volume", async () => {
    const backend = await getBackend();
    const read = vi.spyOn(backend, "deviceSyncState");
    let finish!: (value: DeviceSyncState) => void;
    read.mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }))
      .mockResolvedValueOnce(state("Newer USB contents"));
    click(box("USB B"));
    await settle();

    await expand("USB B");
    expect(box("Main Set")?.checked).toBe(false);
    act(() => finish(state("Older USB contents", [{ libraryId: "p2", name: "Main Set" }])));
    await settle();
    expect(box("Main Set")?.checked).toBe(true);
    expect(host.textContent).toContain("Newer USB contents");
    expect(host.textContent).not.toContain("Older USB contents");
  });

  it.each(["contents", "error"] as const)("retires the prior volume's %s and reads the replacement at the same path", async (before) => {
    const backend = await getBackend();
    const read = vi.spyOn(backend, "deviceSyncState");
    if (before === "contents") read.mockResolvedValueOnce(state("Previous USB contents"));
    else read.mockRejectedValueOnce(new Error("Previous USB read error"));
    await expand("USB B");
    expect(host.textContent).toContain(before === "contents" ? "Previous USB contents" : "Previous USB read error");

    let finish: ((value: DeviceSyncState) => void) | undefined;
    read.mockClear().mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
    await rescan([first, replacement]);
    expect(host.querySelector('button[aria-label="Collapse USB B"]')).not.toBeNull();
    expect(host.textContent).not.toContain("Previous USB");
    expect(host.textContent).toContain("Reading…");
    expect(read).toHaveBeenCalledExactlyOnceWith(path);
    act(() => finish?.(state("SanDisk replacement contents")));
    await settle();
    expect(host.textContent).toContain("SanDisk replacement contents");
  });

  it.each([
    ["replacement", "success"],
    ["replacement", "error"],
    ["reconnected volume", "success"],
    ["reconnected volume", "error"],
  ] as const)("ignores an old read's late %s %s", async (change, outcome) => {
    const backend = await getBackend();
    const read = vi.spyOn(backend, "deviceSyncState");
    let finish!: (value: DeviceSyncState) => void;
    let fail!: (error: Error) => void;
    read.mockImplementationOnce(() => new Promise((resolve, reject) => { finish = resolve; fail = reject; }));
    click(box("USB B")); // This read would restore selection from the old volume.
    await settle();
    expect(read).toHaveBeenCalledWith(path);

    STATES[path] = state("Current USB contents");
    if (change === "reconnected volume") await rescan([first]);
    await rescan([first, change === "replacement" ? replacement : original]);
    act(() => {
      if (outcome === "error") fail(new Error("Retired USB read error"));
      else finish(state("Retired USB contents", [{ libraryId: "p2", name: "Main Set" }]));
    });
    await settle();
    expect(box("USB B")?.checked).toBe(change === "replacement");
    expect(box("Main Set")?.checked).toBe(false);
    expect(host.textContent).not.toContain("Retired USB");
    expect(read).toHaveBeenCalledTimes(2);
    await expand("USB B");
    expect(host.textContent).toContain("Current USB contents");
  });
});

describe("mounted-volume estimate identity", () => {
  const path = "/Volumes/USB B";
  const replaced = DEVICES.map(device => ({ ...device, volumeId: device.path === path ? "dev:replacement" : device.volumeId }));
  const estimate = (enoughSpace: boolean, bytes = 2 * 1024 ** 3): SyncEstimate => ({
    path, copyBytes: bytes, reuseBytes: 0, freeBytes: 0, tracksNew: 1, tracksChanged: 0,
    tracksKept: 0, tracksRemoved: 0, tracksMissing: 0, approximate: false,
    netAdditionalBytes: bytes, peakBytes: enoughSpace ? bytes : 28 * 1024 ** 3, enoughSpace,
  });
  const select = async () => {
    vi.useFakeTimers();
    click(box("Closing")); click(box("USB B")); await settle();
    await act(async () => { await vi.advanceTimersByTimeAsync(250); });
  };
  const replace = async () => {
    listDevices.mockResolvedValue(replaced);
    act(() => devicesChanged?.()); await settle();
    await act(async () => { await vi.advanceTimersByTimeAsync(250); });
  };

  it.each(["error", "insufficient", "sufficient"] as const)("retires the old %s estimate while the new volume estimate is pending", async (previous) => {
    estimateSync.mockResolvedValueOnce([{ ...estimate(previous !== "insufficient"), ...(previous === "error" ? { error: "previous volume estimate failed" } : {}) }]);
    await select();
    let finish!: (value: SyncEstimate[]) => void;
    estimateSync.mockImplementationOnce(() => new Promise<SyncEstimate[]>(resolve => { finish = resolve; }));
    await replace();
    const during = host.textContent ?? "";
    const requests = estimateSync.mock.calls.length;
    expect(box("USB B")?.checked).toBe(true);
    // Preserve normal unknown/pending-estimate policy; native sync checks space itself.
    expect(syncButton()?.disabled).toBe(false);
    if (finish) act(() => finish([estimate(true, 1024 ** 3)]));
    await settle();
    expect(during).not.toContain("previous volume estimate failed");
    expect(during).not.toContain("Not enough temporary space to sync safely");
    expect(during).not.toContain("2.0 GB to add");
    expect(during).toContain("Calculating space…");
    expect(requests).toBe(2);
    expect(host.textContent).toContain("1.0 GB to add");
  });

  it.each([false, true])("does not reuse prior enoughSpace=%s for pending replacement sync eligibility", async (enoughSpace) => {
    estimateSync.mockResolvedValueOnce([estimate(enoughSpace)]);
    await select();
    let finish: ((value: SyncEstimate[]) => void) | undefined;
    estimateSync.mockImplementationOnce(() => new Promise<SyncEstimate[]>(resolve => { finish = resolve; }));
    await replace();
    expect(syncButton()?.disabled).toBe(false);
    click(syncButton()); await settle(); await settle();
    act(() => finish?.([estimate(true)]));
    await settle();
    expect(syncDevices).toHaveBeenCalledTimes(1);
    expect(syncDevices.mock.calls[0]?.[1]).toEqual([path]);
    expect(status()).not.toContain("Not enough temporary space");
  });

  it.each(["success", "error", "reject"] as const)("retires a pending old-volume %s after replacement", async (outcome) => {
    let finishOld!: (value: SyncEstimate[]) => void;
    let rejectOld!: (error: Error) => void;
    estimateSync.mockImplementationOnce(() => new Promise<SyncEstimate[]>((resolve, reject) => { finishOld = resolve; rejectOld = reject; }));
    await select();
    let finishNew: ((value: SyncEstimate[]) => void) | undefined;
    estimateSync.mockImplementationOnce(() => new Promise<SyncEstimate[]>(resolve => { finishNew = resolve; }));
    await replace();
    if (outcome === "reject") act(() => rejectOld(new Error("retired request")));
    else act(() => finishOld([{ ...estimate(false, 9 * 1024 ** 3), ...(outcome === "error" ? { error: "retired volume error" } : {}) }]));
    await settle();
    const during = host.textContent ?? "";
    act(() => finishNew?.([estimate(true, 1024 ** 3)]));
    await settle();
    expect(during).not.toContain("9.0 GB to add");
    expect(during).not.toContain("retired volume error");
    expect(during).not.toContain("Could not calculate space.");
    expect(during).toContain("Calculating space…");
    expect(estimateSync).toHaveBeenCalledTimes(2);
    expect(host.textContent).toContain("1.0 GB to add");
  });

  it("uses the fresh replacement's insufficient-space result after pending work settles", async () => {
    estimateSync.mockResolvedValueOnce([estimate(true)]);
    await select();
    let finish: ((value: SyncEstimate[]) => void) | undefined;
    estimateSync.mockImplementationOnce(() => new Promise<SyncEstimate[]>(resolve => { finish = resolve; }));
    await replace();
    expect(syncButton()?.disabled).toBe(false);
    act(() => finish?.([estimate(false, 1024 ** 3)])); await settle();
    expect(host.textContent).toContain("1.0 GB to add");
    expect(host.textContent).toContain("Not enough temporary space to sync safely");
    click(syncButton()); await settle();
    expect(syncDevices).not.toHaveBeenCalled();
    expect(status()).toContain("USB B: Not enough temporary space to sync safely");
  });

  it.each([false, true])("checks fresh preflight identity before consuming an insufficient estimate (replacement=%s)", async (replacement) => {
    estimateSync.mockResolvedValueOnce([estimate(false)]);
    await select();
    listDevices.mockResolvedValue(replacement ? replaced : DEVICES.map(device => ({ ...device })));
    // No device notification: SYNC itself first discovers the new mounted volume.
    click(syncButton()); await settle(); await settle();
    expect(syncDevices).toHaveBeenCalledTimes(replacement ? 1 : 0);
    if (replacement) {
      expect(syncDevices.mock.calls[0]?.[1]).toEqual([path]);
      expect(status()).not.toContain("Not enough temporary space");
    } else expect(status()).toContain("USB B: Not enough temporary space to sync safely");
  });

  it.each([24, 30])("lets native sync check current free space after an insufficient estimate (listed %s GiB)", async (listedGiB) => {
    const devicesWithFreeSpace = (freeGiB: number) => DEVICES.map(device => device.path === path
      ? { ...device, freeBytes: freeGiB * 1024 ** 3 }
      : { ...device });
    listDevices.mockResolvedValue(devicesWithFreeSpace(listedGiB));
    click([...host.querySelectorAll("button")].find(button => button.textContent === "Refresh"));
    await settle();
    expect(host.textContent).toContain(`${listedGiB}.0 GB free`);
    // Native measured 24 GiB independently and needed 28 GiB at its peak.
    estimateSync.mockResolvedValueOnce([{ ...estimate(false), projectedFreeBytes: 22 * 1024 ** 3 }]);
    await select();
    expect(host.textContent).toContain("Not enough temporary space to sync safely");
    listDevices.mockResolvedValue(devicesWithFreeSpace(30));
    click(syncButton());
    await settle();
    expect(syncDevices).toHaveBeenCalledTimes(1);
    expect(syncDevices.mock.calls[0]?.[1]).toEqual([path]);
  });

  it("ignores only the replaced volume's old insufficiency during fresh multi-device preflight", async () => {
    estimateSync.mockResolvedValueOnce([estimate(false), { ...estimate(false), path: "/Volumes/USB A" }]);
    vi.useFakeTimers();
    click(box("Closing")); click(box("USB A")); click(box("USB B")); await settle();
    await act(async () => { await vi.advanceTimersByTimeAsync(250); });
    listDevices.mockResolvedValue(replaced);
    click(syncButton()); await settle(); await settle();
    expect(syncDevices).toHaveBeenCalledTimes(1);
    expect(syncDevices.mock.calls[0]?.[1]).toEqual([path]);
    expect(status()).toContain("USB A: Not enough temporary space to sync safely");
    expect(status()).not.toContain("USB B: Not enough temporary space");
  });

  it("does not repeat the estimate for an unchanged-owner notification with equal geometry", async () => {
    await select();
    listDevices.mockResolvedValue(DEVICES.map(device => ({ ...device })));
    act(() => devicesChanged?.()); await settle();
    await act(async () => { await vi.advanceTimersByTimeAsync(250); });
    expect(estimateSync).toHaveBeenCalledTimes(1);
    expect(host.textContent).toContain("2.0 GB to add");
  });
});

it("does not claim unavailable cue data matches after a grid-only no-op", async () => {
  await renderWith({ importButtonCues: true, importButtonHistory: false, importButtonSettings: false });
  const warning = "USB EXT is missing for 1 track(s); their DAT beat grids were considered without importing legacy cue data.";
  importUsb.mockResolvedValueOnce({ tracks: 0, histories: 0, settings: 0, ratings: 0, skipped: 0, unchanged: 1, warnings: [warning] });
  click(box("USB A"));
  await settle();
  click(importButton());
  await settle();
  expect(status()).toContain(warning);
  expect(status()).not.toContain("cues and beat grids already match");
});

describe("SyncManager with Hide iTunes panel on", () => {
  it("has no iTunes column, SYNC or library lookup", async () => {
    act(() => root.unmount());
    itunesDefault.mockClear();
    root = createRoot(host);
    const preferences = { ...DEFAULT_PREFERENCES, usbExport: { ...DEFAULT_PREFERENCES.usbExport, hideItunes: true } };
    act(() => {
      root.render(<PreferencesProvider value={{ preferences, update: vi.fn(), reset: vi.fn() }}><SyncManager onClose={onClose} /></PreferencesProvider>);
    });
    await settle();
    expect(host.querySelector('button[aria-label="Import selected iTunes playlists"]')).toBeNull();
    expect(itunesDefault).not.toHaveBeenCalled();
    expect([...host.querySelectorAll("section")].map((c) => c.getAttribute("aria-label"))).toEqual(["rbxport", "Device"]);
  });

  it("does not read the Music library or a kept file on macOS until the panel is shown again", async () => {
    const hint = "The first read of the Music library can take a few minutes.";
    act(() => root.unmount());
    itunesDefault.mockClear();
    const itunesLibraryAt = vi.fn(() => new Promise<ItunesLibrary>(() => {}));
    __setBackend({ ...(await getBackend()), itunesLibraryAt });
    root = createRoot(host);
    const shown = { ...DEFAULT_PREFERENCES, advanced: { ...DEFAULT_PREFERENCES.advanced, protectLibrary: false } };
    const render = (preferences: typeof shown) => act(() => {
      root.render(<PreferencesProvider value={{ preferences, update: vi.fn(), reset: vi.fn() }}><SyncManager onClose={onClose} /></PreferencesProvider>);
    });
    render({ ...shown, usbExport: { ...shown.usbExport, hideItunes: true }, advanced: { ...shown.advanced, itunesLibrary: "/Users/dj/Music/Exported.xml" } });
    await settle();
    render({ ...shown, usbExport: { ...shown.usbExport, hideItunes: true } });
    await settle();
    expect(itunesDefault).not.toHaveBeenCalled();
    expect(itunesLibraryAt).not.toHaveBeenCalled();
    expect(host.textContent).not.toContain(hint);

    // Shown again, the column reads the Music library and says it may take a while.
    itunesDefault.mockImplementationOnce(() => new Promise(() => {}));
    render(shown);
    await settle();
    expect(itunesDefault).toHaveBeenCalledTimes(1);
    expect(host.querySelector('section[aria-label="iTunes"]')?.textContent).toContain(hint);
  });
});

describe("SyncManager's iTunes Library File (#1375)", () => {
  const KEPT = "D:/Music/iTunes/iTunes Music Library.xml";
  const kept: ItunesLibrary = { path: KEPT, tree: [{ id: "itunes:0", name: "Warm up", kind: "playlist", depth: 1 }] };

  /** The manager again, opened with `itunesLibrary` kept in Preferences. */
  const reopen = async (itunesLibrary: string, backend: Partial<Backend>, update = vi.fn()) => {
    __setBackend({ ...(await getBackend()), ...backend });
    act(() => root.unmount());
    root = createRoot(host);
    const preferences = { ...DEFAULT_PREFERENCES, advanced: { ...DEFAULT_PREFERENCES.advanced, protectLibrary: false, itunesLibrary } };
    act(() => {
      root.render(<PreferencesProvider value={{ preferences, update, reset: vi.fn() }}><SyncManager onClose={onClose} /></PreferencesProvider>);
    });
    await settle();
    return update;
  };

  it("reads the kept file each time it opens, rather than looking in the usual place", async () => {
    const itunesLibraryAt = vi.fn(() => Promise.resolve(kept));
    itunesDefault.mockClear();
    await reopen(KEPT, { itunesLibraryAt });
    expect(itunesLibraryAt).toHaveBeenCalledWith(KEPT);
    expect(itunesDefault).not.toHaveBeenCalled();
    expect(host.querySelector('[aria-label="iTunes playlists"]')?.textContent).toContain("Warm up");
    expect(host.textContent).not.toContain("No iTunes library");
  });

  it("says the kept file could not be read and still offers the picker", async () => {
    const itunesLibraryAt = vi.fn(() => Promise.reject(new Error("That file could not be read.")));
    await reopen(KEPT, { itunesLibraryAt });
    const alert = host.querySelector('section[aria-label="iTunes"] [role="alert"]');
    expect(alert?.textContent).toContain(KEPT);
    expect(alert?.textContent).toContain("That file could not be read.");
    expect([...host.querySelectorAll("button")].some((button) => button.textContent === "Choose…")).toBe(true);
  });

  it("reads the Music library again once the kept file is cleared", async () => {
    const itunesLibraryAt = vi.fn(() => Promise.resolve(kept));
    await reopen(KEPT, { itunesLibraryAt });
    expect(host.querySelector('[aria-label="iTunes playlists"]')?.textContent).toContain("Warm up");
    itunesDefault.mockClear();
    itunesLibrary = { path: "music-app:library#1", tree: [{ id: "itunes:0", name: "From Music", kind: "playlist", depth: 1 }] };
    // Clear File in Preferences: the same manager, the setting now empty.
    const preferences = { ...DEFAULT_PREFERENCES, advanced: { ...DEFAULT_PREFERENCES.advanced, protectLibrary: false, itunesLibrary: "" } };
    act(() => {
      root.render(<PreferencesProvider value={{ preferences, update: vi.fn(), reset: vi.fn() }}><SyncManager onClose={onClose} /></PreferencesProvider>);
    });
    await settle();
    expect(itunesDefault).toHaveBeenCalledTimes(1);
    const playlists = host.querySelector('[aria-label="iTunes playlists"]')?.textContent;
    expect(playlists).toContain("From Music");
    expect(playlists).not.toContain("Warm up");
  });

  it("drops the kept file's playlists when it is cleared and no library is at the usual place", async () => {
    const itunesLibraryAt = vi.fn(() => Promise.resolve(kept));
    await reopen(KEPT, { itunesLibraryAt });
    expect(host.querySelector('[aria-label="iTunes playlists"]')?.textContent).toContain("Warm up");
    itunesDefault.mockClear();
    itunesLibrary = null;
    const preferences = { ...DEFAULT_PREFERENCES, advanced: { ...DEFAULT_PREFERENCES.advanced, protectLibrary: false, itunesLibrary: "" } };
    act(() => {
      root.render(<PreferencesProvider value={{ preferences, update: vi.fn(), reset: vi.fn() }}><SyncManager onClose={onClose} /></PreferencesProvider>);
    });
    await settle();
    expect(itunesDefault).toHaveBeenCalledTimes(1);
    const column = host.querySelector('section[aria-label="iTunes"]')?.textContent;
    expect(column).toMatch(/No (iTunes or )?Music library was found/);
    expect(column).not.toContain("Warm up");
    expect(column).toContain("No iTunes library");
  });

  it("keeps a file chosen in the column as the iTunes Library File", async () => {
    const update = await reopen("", { chooseItunesLibrary: () => Promise.resolve(kept) });
    click([...host.querySelectorAll<HTMLButtonElement>("button")].find((button) => button.textContent === "Choose…"));
    await settle();
    expect(update).toHaveBeenCalledWith("advanced", { itunesLibrary: KEPT });
    expect(host.querySelector('[aria-label="iTunes playlists"]')?.textContent).toContain("Warm up");
  });
});
