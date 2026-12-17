/** @vitest-environment jsdom */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { __setBackend } from "@/ipc/client";
import type { Backend, CatalogInspection, Device, DeviceSettings } from "@/ipc/types";
import { referenceDeviceSettings } from "@/ipc/mock-device-settings";
import { DevicePanel } from "./DevicePanel";

let host: HTMLDivElement;
let root: Root;
const error = vi.fn();
const device = (path = "/generated-a"): Device => ({ path, name: path, totalBytes: 0, freeBytes: 0, removable: true, volumeId: path, export: null });
const settings = (column = 2) => Object.assign(referenceDeviceSettings("Generated", true), { subColumn: column, hasMenuSettings: true });
const settle = () => act(async () => { for (let i = 0; i < 10; i++) await Promise.resolve(); });
function pending() {
  let resolve!: (value: DeviceSettings) => void;
  let reject!: (value: Error) => void;
  const promise = new Promise<DeviceSettings>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}
function render(path = "/generated-a") {
  act(() => root.render(<DevicePanel device={device(path)} playlists={[]} onSync={vi.fn()} onRefresh={vi.fn()} onError={error} />));
}
function column() { return host.querySelector<HTMLSelectElement>('select[aria-label="Default right column"]')!; }
function tab(name: string) {
  act(() => Array.from(host.querySelectorAll<HTMLButtonElement>('[role="tab"]')).find(button => button.textContent === name)!.click());
}
function choose(value: number) {
  act(() => { column().value = String(value); column().dispatchEvent(new Event("change", { bubbles: true })); });
}
beforeEach(() => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  localStorage.clear(); error.mockReset();
  host = document.createElement("div"); document.body.append(host); root = createRoot(host);
});
afterEach(() => { act(() => root.unmount()); host.remove(); __setBackend(null); });

it("reports catalog differences for the selected volume and retries its inspection", async () => {
  const pending: CatalogInspection = {
    state: "pendingDifferences", files: [], oneLibrary: null, syncCore: null,
    differences: ["playerMyTagOwner", "syncCoreTracks", "syncCoreHotCueBanks", "syncCoreRecommendations", "syncCoreArtwork"], proposedRenames: [],
  };
  const inspect = vi.fn().mockResolvedValueOnce(pending)
    .mockResolvedValueOnce({ ...pending, state: "inSync", differences: [] });
  const writeDeviceDefaults = vi.fn();
  __setBackend({
    inspectDeviceCatalogs: inspect,
    jogImage: () => Promise.resolve({ mode: null, image: null }),
    deviceSettings: () => Promise.resolve(settings()),
    writeDeviceDefaults,
  } as unknown as Backend);
  render();
  await settle();
  expect(host.querySelector('[role="status"]')?.textContent).toBe("Device catalogs have pending differences");
  expect(host.textContent).toContain("SyncCore tracks differ from OneLibrary");
  expect(host.textContent).toContain("My Tag owners differ between Device Library and OneLibrary");
  expect(host.textContent).toContain("SyncCore Hot Cue Banks differ from OneLibrary");
  expect(host.textContent).toContain("SyncCore recommendations differ from OneLibrary");
  expect(host.textContent).toContain("SyncCore artwork differs from OneLibrary");
  act(() => [...host.querySelectorAll("button")].find((button) => button.textContent === "Check device catalogs again")?.click());
  await settle();
  expect(host.querySelector('[role="status"]')?.textContent).toBe("Device catalog check passed");
  expect(inspect.mock.calls).toEqual([["/generated-a"], ["/generated-a"]]);
  expect(writeDeviceDefaults).not.toHaveBeenCalled();
});

it("explains compatible and conflicting playlist changes without offering a SyncCore write", async () => {
  const empty = { additions: 0, deletions: 0, edits: 0 };
  const inspection: CatalogInspection = {
    state: "pendingDifferences", files: [], oneLibrary: null, syncCore: null,
    differences: ["playerPlaylists", "syncCorePlaylists"], proposedRenames: [],
    playlistChanges: {
      deviceLibraryOnly: { ...empty, additions: 1 }, oneLibraryOnly: empty, matching: empty,
      compatibleEdits: 1, divergent: 1, deleteVersusEdit: 1, ambiguous: 0,
      conflicts: [{
        id: 12, reason: "deleteVersusEdit",
        baseline: { parent: ["Sets"], name: "Friday", folder: false, position: 1, tracks: [] },
        deviceLibrary: { parent: ["Sets"], name: "Friday", folder: false, position: 1, tracks: [
          { title: "Opener", path: "/Opener.wav" }, { title: "Opener", path: "/Opener.wav" },
        ] },
        oneLibrary: null,
      }],
    },
  };
  __setBackend({
    inspectDeviceCatalogs: () => Promise.resolve(inspection),
    jogImage: () => Promise.resolve({ mode: null, image: null }),
    deviceSettings: () => Promise.resolve(settings()),
  } as unknown as Backend);
  render();
  await settle();
  expect(host.textContent).toContain("Playlist and folder changes compared with SyncCore");
  expect(host.textContent).toContain("Device Library only · 1 added, 0 deleted, 0 edited");
  expect(host.textContent).toContain("Compatible edits to different fields · 1");
  expect(host.textContent).toContain("Different changes to the same playlist or folder · 1");
  expect(host.textContent).toContain("Deleted in one catalog and edited in the other · 1");
  const details = [...host.querySelectorAll<HTMLDetailsElement>("details")]
    .find(element => element.querySelector("summary")?.textContent?.includes("Sets / Friday"));
  expect(details).toBeDefined();
  act(() => {
    if (!details) return;
    details.open = true;
    details.dispatchEvent(new Event("toggle"));
  });
  expect(details?.querySelectorAll("ol li")).toHaveLength(2);
  expect(details?.querySelector('section[aria-label="OneLibrary"]')?.textContent).toBe("OneLibraryDeleted");
  expect([...host.querySelectorAll("button")].map(button => button.textContent)).not.toContain("Apply playlist changes");
});

it("names each conflicting track with its value in every catalog", async () => {
  const empty = { additions: 0, deletions: 0, edits: 0 };
  const inspection: CatalogInspection = {
    state: "pendingDifferences", files: [], oneLibrary: null, syncCore: null,
    differences: ["playerTracks", "syncCoreTracks"], proposedRenames: [],
    trackChanges: {
      deviceLibraryOnly: empty, oneLibraryOnly: empty, matching: empty,
      divergent: 2, deleteVersusEdit: 1, ambiguous: 1,
      conflicts: [{
        reason: "differentEdits", title: "Opener", path: "/Contents/Opener.wav",
        fields: [
          { field: "bpm", baseline: 12800, deviceLibrary: 12850, oneLibrary: 0 },
          { field: "rating", baseline: 0, deviceLibrary: 3, oneLibrary: 4 },
          { field: "color", baseline: 0, deviceLibrary: 2, oneLibrary: 5 },
        ],
      }, {
        reason: "deleteVersusEdit", title: "", path: "/Contents/Closer.wav",
        fields: [{ field: "comment", baseline: "", deviceLibrary: "Last track", oneLibrary: null }],
      }],
      ambiguousPaths: [["/CONTENTS/Alias.wav", "/Contents/Alias.wav"]],
    },
  };
  __setBackend({
    inspectDeviceCatalogs: () => Promise.resolve(inspection),
    jogImage: () => Promise.resolve({ mode: null, image: null }),
    deviceSettings: () => Promise.resolve(settings()),
  } as unknown as Backend);
  render();
  await settle();
  const expand = (summary: string) => {
    const details = [...host.querySelectorAll<HTMLDetailsElement>("details")]
      .find(element => element.querySelector("summary")?.textContent === summary)!;
    act(() => { details.open = true; details.dispatchEvent(new Event("toggle")); });
    return details;
  };
  const values = (details: HTMLElement, field: string) =>
    [...details.querySelectorAll(`section[aria-label="${field}"] li`)].map(row => row.textContent);

  const edited = expand("Opener · Different edits");
  expect(edited.querySelector("p")?.textContent).toBe("/Contents/Opener.wav");
  expect(values(edited, "BPM")).toEqual(["SyncCore · 128.00", "Device Library · 128.50", "OneLibrary · No value"]);
  expect(values(edited, "Rating")).toEqual(["SyncCore · 0", "Device Library · 3", "OneLibrary · 4"]);
  expect(values(edited, "Color")).toEqual(["SyncCore · No value", "Device Library · Red", "OneLibrary · Green"]);
  const deleted = expand("/Contents/Closer.wav · Deletion and edit");
  expect(values(deleted, "Comments")).toEqual(["SyncCore · No value", "Device Library · Last track", "OneLibrary · Deleted"]);
  expect(expand("Track paths to review").querySelector("li")?.textContent).toBe("/CONTENTS/Alias.wav · /Contents/Alias.wav");
  expect(host.textContent).toContain("Showing 2 of 3 conflicting tracks.");
  expect(host.textContent).not.toContain("track paths.");
});

it("restores the selected dated backup only after confirming a fresh preview", async () => {
  const refresh = vi.fn();
  const confirm = vi.fn().mockResolvedValueOnce(true).mockResolvedValueOnce(false).mockResolvedValueOnce(true);
  const inspectDeviceCatalogs = vi.fn().mockResolvedValue({
    state: "beforeSyncCore", files: [], oneLibrary: null, syncCore: null,
    differences: [], proposedRenames: [],
  });
  const backupDeviceCatalogs = vi.fn().mockResolvedValue(undefined);
  const previewDeviceCatalogRestore = vi.fn().mockResolvedValueOnce("discarded").mockResolvedValueOnce("current");
  const restoreDeviceCatalogs = vi.fn().mockResolvedValue(undefined);
  __setBackend({
    inspectDeviceCatalogs, confirm, backupDeviceCatalogs, previewDeviceCatalogRestore, restoreDeviceCatalogs,
    deviceCatalogBackups: () => Promise.resolve([{ id: "catalog-selected", createdUnixSeconds: 1_800_000_000 }]),
    jogImage: () => Promise.resolve({ mode: null, image: null }),
    deviceSettings: () => Promise.resolve(settings()),
  } as unknown as Backend);
  act(() => root.render(<DevicePanel device={device()} playlists={[]} onSync={vi.fn()} onRefresh={refresh} onError={error} />));
  const click = async (label: string) => {
    act(() => [...host.querySelectorAll("button")].find((button) => button.textContent === label)!.click());
    await settle();
  };
  await settle();
  await click("Back up device catalogs");
  expect(backupDeviceCatalogs).toHaveBeenCalledExactlyOnceWith("/generated-a", "/generated-a");
  expect(host.querySelector<HTMLSelectElement>('[aria-label="Catalog backup"]')?.value).toBe("catalog-selected");
  await click("Restore catalog backup");
  expect(restoreDeviceCatalogs).not.toHaveBeenCalled();
  expect(refresh).not.toHaveBeenCalled();
  await click("Restore catalog backup");
  expect(restoreDeviceCatalogs).toHaveBeenCalledExactlyOnceWith("/generated-a", "/generated-a", "catalog-selected", "current");
  expect(refresh).toHaveBeenCalledOnce();
  expect(inspectDeviceCatalogs).toHaveBeenCalledTimes(2);
});

it("saves backup on eject and binds replacement restore to the selected backup and volume", async () => {
  const refresh = vi.fn();
  let onEject = false;
  const backup = { id: "usb-a/generation", deviceName: "USB A", createdUnixSeconds: 1_800_000_000, currentDevice: false };
  const deviceLibraryBackups = vi.fn(() => Promise.resolve({ onEject, backups: [backup] }));
  const setDeviceLibraryBackupOnEject = vi.fn((_path: string, _volume: string, enabled: boolean) => {
    onEject = enabled;
    return Promise.resolve();
  });
  const backupDeviceLibrary = vi.fn().mockResolvedValue(undefined);
  const restoreDeviceLibrary = vi.fn().mockResolvedValue(undefined);
  __setBackend({
    inspectDeviceCatalogs: vi.fn().mockResolvedValue({
      state: "empty", files: [], oneLibrary: null, syncCore: null, differences: [], proposedRenames: [],
    } satisfies CatalogInspection),
    deviceSettings: () => Promise.resolve(settings()),
    jogImage: () => Promise.resolve({ mode: null, image: null }),
    deviceLibraryBackups, setDeviceLibraryBackupOnEject, backupDeviceLibrary, restoreDeviceLibrary,
    previewDeviceCatalogRestore: vi.fn().mockResolvedValue("fresh-catalog"),
    pickFolder: vi.fn().mockResolvedValue("/original-device"),
    confirm: vi.fn().mockResolvedValueOnce(false).mockResolvedValueOnce(true),
  } as unknown as Backend);
  act(() => root.render(<DevicePanel device={device()} playlists={[]} onSync={vi.fn()} onRefresh={refresh} onError={error} />));
  const details = [...host.querySelectorAll("details")].find((element) => element.querySelector("summary")?.textContent === "Device library backup")!;
  act(() => {
    details.open = true;
    details.dispatchEvent(new Event("toggle"));
  });
  await settle();
  const toggle = details.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
  expect(toggle.checked).toBe(false);
  act(() => toggle.click());
  await settle();
  expect(setDeviceLibraryBackupOnEject).toHaveBeenCalledExactlyOnceWith("/generated-a", "/generated-a", true);
  expect(toggle.checked).toBe(true);
  const click = async (label: string) => {
    act(() => [...details.querySelectorAll("button")].find((button) => button.textContent === label)!.click());
    await settle();
  };
  await click("Back up device library");
  expect(backupDeviceLibrary).toHaveBeenCalledExactlyOnceWith("/generated-a", "/generated-a");
  await click("Choose audio folder");
  await click("Restore device library");
  expect(restoreDeviceLibrary).not.toHaveBeenCalled();
  await click("Restore device library");
  expect(restoreDeviceLibrary).toHaveBeenCalledExactlyOnceWith("/generated-a", "/generated-a", backup.id, "fresh-catalog", "/original-device");
  expect(refresh).toHaveBeenCalledOnce();
});

it("keeps both migration versions by default and rechecks the device when previewing or going back", async () => {
  const first: CatalogInspection = {
    state: "beforeSyncCore", syncCore: null,
    files: [{ name: "export.pdb", bytes: 123, coordination: false }],
    oneLibrary: { dbVersion: "1000", appName: null, appVersion: null, recognized73: false, tracks: 2, playlists: 1 },
    differences: ["playerPlaylists"], proposedRenames: [],
  };
  const review: CatalogInspection = {
    ...first,
    migrationConflicts: [{
      name: "Friday", parent: ["Sets"],
      versions: [
        { catalog: "deviceLibrary", id: 1, keepAllName: "Friday", tracks: [] },
        { catalog: "oneLibrary", id: 9, keepAllName: "Friday (3)", tracks: [{ id: 1, title: "Opener", path: "/Opener.wav" }] },
      ],
    }],
  };
  const inspectDeviceCatalogs = vi.fn().mockResolvedValueOnce(first)
    .mockResolvedValueOnce(review).mockResolvedValueOnce(review).mockResolvedValueOnce(review)
    .mockResolvedValueOnce(first);
  __setBackend({
    inspectDeviceCatalogs,
    jogImage: () => Promise.resolve({ mode: null, image: null }),
    deviceSettings: () => Promise.resolve(settings()),
  } as unknown as Backend);
  const click = async (label: string) => {
    act(() => [...host.querySelectorAll("button")].find((button) => button.textContent === label)!.click());
    await settle();
  };
  render();
  await settle();
  await click("Review playlist conflicts");
  expect(host.querySelector("legend")?.textContent).toBe("Sets / Friday");
  await click("Preview selected playlists");
  expect(host.textContent).toContain("Friday (3)");
  await click("Back");
  const options = [...host.querySelectorAll<HTMLInputElement>('fieldset input[type="checkbox"]')];
  expect(options.map((option) => option.checked)).toEqual([true, true]);
  act(() => options[0]!.click());
  expect(options[1]!.disabled).toBe(true);
  await click("Preview selected playlists");
  expect(host.textContent).not.toContain("Friday (3)");
  expect(host.querySelector('[role="alert"]')?.textContent).toBe("The device playlists changed. Open the review again.");
  expect(inspectDeviceCatalogs.mock.calls).toEqual([
    ["/generated-a"], ...Array.from({ length: 4 }, () => ["/generated-a", true, "/generated-a"]),
  ]);
});

it("publishes the confirmed playlist choices against the reviewed device revision", async () => {
  const inspected: CatalogInspection = {
    state: "beforeSyncCore", syncCore: null,
    files: [{ name: "export.pdb", bytes: 123, coordination: false }],
    oneLibrary: { dbVersion: "1000", appName: null, appVersion: null, recognized73: false, tracks: 2, playlists: 1 },
    differences: ["playerPlaylists"], proposedRenames: [],
    migrationRevision: "reviewed",
    migrationConflicts: [{
      name: "Friday", parent: [],
      versions: [
        { catalog: "deviceLibrary", id: 1, keepAllName: "Friday", tracks: [] },
        { catalog: "oneLibrary", id: 9, keepAllName: "Friday (2)", tracks: [{ id: 1, title: "Opener", path: null }] },
      ],
    }],
  };
  const applyDevicePlaylistMigration = vi.fn().mockResolvedValue("published-catalogs");
  __setBackend({
    applyDevicePlaylistMigration,
    confirm: vi.fn().mockResolvedValueOnce(false).mockResolvedValueOnce(true),
    inspectDeviceCatalogs: () => Promise.resolve(inspected),
    jogImage: () => Promise.resolve({ mode: null, image: null }),
    deviceSettings: () => Promise.resolve(settings()),
  } as unknown as Backend);
  const click = async (label: string) => {
    act(() => [...host.querySelectorAll("button")].find((button) => button.textContent === label)!.click());
    await settle();
  };
  render();
  await settle();
  await click("Review playlist conflicts");
  act(() => host.querySelector<HTMLInputElement>('fieldset input[type="checkbox"]')!.click());
  await click("Preview selected playlists");
  await click("Apply playlist changes");
  expect(applyDevicePlaylistMigration).not.toHaveBeenCalled();
  await click("Apply playlist changes");
  expect(applyDevicePlaylistMigration).toHaveBeenCalledExactlyOnceWith(
    "/generated-a", "/generated-a", "reviewed", [{ catalog: "deviceLibrary", id: 1 }],
  );
  expect(host.textContent).toContain("The reviewed playlists were saved to both player catalogs.");
});

it("submits a confirmed duplicate deletion with the reviewed catalog revision", async () => {
  const confirm = vi.fn().mockResolvedValueOnce(false).mockResolvedValueOnce(true);
  const removeDeviceDuplicates = vi.fn().mockResolvedValue(1);
  const inspectDeviceCatalogs = vi.fn().mockResolvedValue({
    state: "beforeSyncCore", syncCore: null,
    files: [{ name: "export.pdb", bytes: 123, coordination: false }],
    oneLibrary: { dbVersion: "1000", appName: null, appVersion: null, recognized73: false, tracks: 1, playlists: 2 },
    differences: [], proposedRenames: [],
  });
  __setBackend({
    confirm, removeDeviceDuplicates, inspectDeviceCatalogs,
    reviewDeviceDuplicates: () => Promise.resolve({
      revision: "preview-revision", canRemove: true, groups: [{
        name: "Set", parent: [], tracks: ["Opener", "Opener"], playlists: [{ id: 10, position: 1 }, { id: 17, position: 2 }],
      }],
    }),
    jogImage: () => Promise.resolve({ mode: null, image: null }),
    deviceSettings: () => Promise.resolve(settings()),
  } as unknown as Backend);
  const click = async (label: string) => {
    act(() => [...host.querySelectorAll("button")].find((button) => button.textContent === label)!.click());
    await settle();
  };
  render();
  await settle();
  await click("Find duplicate playlists");
  const options = [...host.querySelectorAll<HTMLInputElement>('fieldset input[type="checkbox"]')];
  expect(options.map((option) => option.checked)).toEqual([false, false]);
  act(() => options[1]!.click());
  expect(options[0]!.disabled).toBe(true);
  await click("Remove selected playlists");
  expect(removeDeviceDuplicates).not.toHaveBeenCalled();
  await click("Remove selected playlists");
  expect(removeDeviceDuplicates).toHaveBeenCalledExactlyOnceWith("/generated-a", "/generated-a", "preview-revision", [17]);
  expect(inspectDeviceCatalogs).toHaveBeenCalledTimes(2);
});

it("edits legacy menus without enabling OneLibrary-owned name or colour settings", async () => {
  const legacy = { ...settings(), hasOneLibrary: false, hasLibrarySettings: false };
  const save = vi.fn((_path: string, next: DeviceSettings) => Promise.resolve(next));
  __setBackend({ jogImage: () => Promise.resolve({ mode: null, image: null }), deviceSettings: () => Promise.resolve(legacy), saveDeviceSettings: save } as unknown as Backend);
  render(); await settle(); tab("Column");
  expect(column().disabled).toBe(false);
  expect(column().value).toBe("2");
  choose(5); await settle();
  expect(save).toHaveBeenCalledExactlyOnceWith("/generated-a", { ...legacy, subColumn: 5 }, legacy);
  for (const name of ["Category", "Sort"]) {
    tab(name);
    expect(host.querySelector('[role="listbox"]')?.getAttribute("aria-disabled")).toBeNull();
  }
  tab("Color");
  expect(Array.from(host.querySelectorAll<HTMLInputElement>("input")).every(input => input.disabled)).toBe(true);
  tab("General"); await settle();
  expect(host.querySelector<HTMLInputElement>('input[maxlength="64"]')?.disabled).toBe(true);
});

it("reverts the current failed save to confirmed settings", async () => {
  __setBackend({ jogImage: () => Promise.resolve({ mode: null, image: null }), deviceSettings: () => Promise.resolve(settings()), saveDeviceSettings: () => Promise.reject(new Error("generated refusal")) } as unknown as Backend);
  render(); await settle(); tab("Column"); choose(5); await settle();
  expect(column().value).toBe("2"); expect(error).toHaveBeenCalledOnce();
});

it("does not let an older successful save overwrite a newer choice", async () => {
  const older = pending(), newer = pending();
  const save = vi.fn().mockReturnValueOnce(older.promise).mockReturnValueOnce(newer.promise);
  __setBackend({ jogImage: () => Promise.resolve({ mode: null, image: null }), deviceSettings: () => Promise.resolve(settings()), saveDeviceSettings: save } as unknown as Backend);
  render(); await settle(); tab("Column"); choose(5); await settle(); choose(6); await settle();
  newer.resolve(settings(6)); await settle(); older.resolve(settings(5)); await settle();
  expect(column().value).toBe("6"); expect(error).not.toHaveBeenCalled();
});

it.each(["superseded", "another device", "unmounted"] as const)("retires a failed save after %s", async retired => {
  const older = pending();
  const save = vi.fn().mockReturnValueOnce(older.promise).mockResolvedValue(settings(6));
  __setBackend({ jogImage: () => Promise.resolve({ mode: null, image: null }), deviceSettings: (path: string) => Promise.resolve(settings(path === "/generated-b" ? 6 : 2)), saveDeviceSettings: save } as unknown as Backend);
  render(); await settle(); tab("Column"); choose(5); await settle();
  if (retired === "superseded") choose(6);
  else if (retired === "another device") render("/generated-b");
  else act(() => root.render(<div>another pane</div>));
  await settle(); older.reject(new Error("old refusal")); await settle();
  expect(error).not.toHaveBeenCalled();
  if (retired !== "unmounted") expect(column().value).toBe("6");
});

it("serializes accepted writes and reverts only the newest failure to the preceding committed save", async () => {
  const older = pending(), newer = pending();
  const save = vi.fn().mockReturnValueOnce(older.promise).mockReturnValueOnce(newer.promise);
  __setBackend({ jogImage: () => Promise.resolve({ mode: null, image: null }), deviceSettings: () => Promise.resolve(settings()), saveDeviceSettings: save } as unknown as Backend);
  render(); await settle(); tab("Column"); choose(5); await settle(); choose(6); await settle();
  expect(save).toHaveBeenCalledTimes(1);
  older.resolve(settings(5)); await settle();
  expect(column().value).toBe("6"); expect(save).toHaveBeenCalledTimes(2);
  expect(save.mock.calls[1]).toEqual(["/generated-a", settings(6), settings(5)]);
  newer.reject(new Error("current refusal")); await settle();
  expect(column().value).toBe("5"); expect(error).toHaveBeenCalledExactlyOnceWith("current refusal");
});

it("retires queued writes when the same path is remounted and waits for the new owner's read", async () => {
  const dispatched = pending(), newRead = pending();
  const save = vi.fn().mockReturnValueOnce(dispatched.promise).mockResolvedValue(settings(6));
  const read = vi.fn().mockResolvedValueOnce(settings()).mockReturnValueOnce(newRead.promise);
  __setBackend({ jogImage: () => Promise.resolve({ mode: null, image: null }), deviceSettings: read, saveDeviceSettings: save } as unknown as Backend);
  render(); await settle(); tab("Column"); choose(5); await settle(); choose(6); await settle();
  expect(save).toHaveBeenCalledTimes(1);
  act(() => root.render(<div>removed device</div>));
  render(); await settle(); tab("Column");
  expect(column()).toBeNull();
  dispatched.resolve(settings(5)); await settle();
  expect(save).toHaveBeenCalledTimes(1);
  newRead.resolve(settings(2)); await settle();
  expect(column().value).toBe("2");
  choose(6); await settle();
  expect(save).toHaveBeenCalledTimes(2);
  expect(save.mock.calls[1]).toEqual(["/generated-a", settings(6), settings(2)]);
});


function renderVolume(volumeId: string) {
  const mounted = { ...device(), volumeId, export: { tracks: 1, playlists: 1, ours: true, written: "same-export-stamp" } };
  act(() => root.render(<DevicePanel device={mounted} playlists={[]} onSync={vi.fn()} onRefresh={vi.fn()} onError={error} />));
}

it("retains confirmed settings and accepted queued edits for the same mounted identity", async () => {
  const first = pending();
  const read = vi.fn().mockResolvedValue(settings());
  const save = vi.fn().mockReturnValueOnce(first.promise).mockResolvedValue(settings(6));
  __setBackend({ jogImage: () => Promise.resolve({ mode: null, image: null }), deviceSettings: read, saveDeviceSettings: save } as unknown as Backend);
  renderVolume("volume-a"); await settle(); tab("Column"); choose(5); await settle(); choose(6); await settle();
  renderVolume("volume-a"); await settle();
  expect(read).toHaveBeenCalledTimes(1);
  expect(column().value).toBe("6");
  first.resolve(settings(5)); await settle();
  expect(save).toHaveBeenCalledTimes(2);
  expect(column().value).toBe("6"); expect(error).not.toHaveBeenCalled();
});

it("re-reads replacement identity with the same path and export stamp before offering edits", async () => {
  const replacement = pending();
  const read = vi.fn().mockResolvedValueOnce(settings()).mockReturnValueOnce(replacement.promise);
  const save = vi.fn();
  __setBackend({ jogImage: () => Promise.resolve({ mode: null, image: null }), deviceSettings: read, saveDeviceSettings: save } as unknown as Backend);
  renderVolume("volume-a"); await settle(); tab("Column");
  renderVolume("volume-b"); await settle();
  const pendingControl = column();
  replacement.resolve(settings(3)); await settle();
  expect(pendingControl).toBeNull();
  expect(read).toHaveBeenCalledTimes(2);
  expect(column().value).toBe("3");
  expect(save).not.toHaveBeenCalled();
});

it("retires not-yet-dispatched edits when a replacement keeps the path and export stamp", async () => {
  const dispatched = pending(), replacement = pending();
  const read = vi.fn().mockResolvedValueOnce(settings()).mockReturnValueOnce(replacement.promise);
  const save = vi.fn().mockReturnValueOnce(dispatched.promise).mockResolvedValue(settings(5));
  __setBackend({ jogImage: () => Promise.resolve({ mode: null, image: null }), deviceSettings: read, saveDeviceSettings: save } as unknown as Backend);
  renderVolume("volume-a"); await settle(); tab("Column"); choose(5); await settle(); choose(6); await settle();
  expect(save).toHaveBeenCalledTimes(1);
  renderVolume("volume-b"); await settle();
  dispatched.resolve(settings(5)); await settle();
  const callsBeforeReplacementRead = save.mock.calls.length;
  replacement.resolve(settings(3)); await settle();
  expect(callsBeforeReplacementRead).toBe(1);
  expect(read).toHaveBeenCalledTimes(2);
  expect(column().value).toBe("3");
  choose(5); await settle();
  expect(save).toHaveBeenCalledTimes(2);
  expect(save.mock.calls[1]).toEqual(["/generated-a", settings(5), settings(3)]);
  expect(error).not.toHaveBeenCalled();
});

it.each(["success", "failure"] as const)("retires an initial read's late %s after same-path identity replacement", async outcome => {
  const initial = pending(), replacement = pending();
  const read = vi.fn().mockReturnValueOnce(initial.promise).mockReturnValueOnce(replacement.promise);
  __setBackend({ jogImage: () => Promise.resolve({ mode: null, image: null }), deviceSettings: read } as unknown as Backend);
  renderVolume("volume-a"); await settle(); tab("Column");
  renderVolume("volume-b"); await settle();
  replacement.resolve(settings(3)); await settle();
  if (outcome === "success") initial.resolve(settings(2));
  else initial.reject(new Error("retired volume refusal"));
  await settle();
  expect(error).not.toHaveBeenCalled();
  expect(read).toHaveBeenCalledTimes(2);
  expect(column().value).toBe("3");
});

it("does not seed defaults from an old pending read after same-path identity replacement", async () => {
  const initial = pending();
  const read = vi.fn().mockReturnValueOnce(initial.promise).mockResolvedValue(settings(3));
  const defaults = vi.fn().mockResolvedValue(settings(2));
  __setBackend({ jogImage: () => Promise.resolve({ mode: null, image: null }), deviceSettings: read, writeDeviceDefaults: defaults } as unknown as Backend);
  renderVolume("volume-a"); await settle();
  renderVolume("volume-b"); await settle();
  initial.resolve({ ...settings(2), hasDevSetting: false }); await settle();
  expect(defaults).not.toHaveBeenCalled();
  expect(read).toHaveBeenCalledTimes(2);
});


it("seeds the replacement owner's missing DEVSETTING and retains its current tab", async () => {
  const initial = pending(), seeded = pending();
  const read = vi.fn().mockReturnValueOnce(initial.promise).mockResolvedValueOnce({ ...settings(3), hasDevSetting: false });
  const defaults = vi.fn().mockReturnValueOnce(seeded.promise);
  __setBackend({ jogImage: () => Promise.resolve({ mode: null, image: null }), deviceSettings: read, writeDeviceDefaults: defaults } as unknown as Backend);
  renderVolume("volume-a"); await settle(); tab("Column");
  renderVolume("volume-b"); await settle();
  expect(read).toHaveBeenCalledTimes(2);
  expect(defaults).toHaveBeenCalledTimes(1);
  expect(defaults.mock.calls[0]?.[0]).toBe("/generated-a");
  expect(column()).toBeNull();
  initial.resolve({ ...settings(2), hasDevSetting: false }); await settle();
  expect(defaults).toHaveBeenCalledTimes(1);
  seeded.resolve(settings(3)); await settle();
  expect(host.querySelector('[role="tab"][aria-selected="true"]')?.textContent).toBe("Column");
  expect(column().value).toBe("3");
  expect(error).not.toHaveBeenCalled();
});
