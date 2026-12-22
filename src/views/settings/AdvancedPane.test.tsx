/** @vitest-environment jsdom */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { __setBackend } from "@/ipc/client";
import type { Backend } from "@/ipc/types";
import { DEFAULT_PREFERENCES, type DeviceImportMissingPreference } from "@/lib/preferences";
import { PreferencesProvider } from "@/store/usePreferences";
import { AdvancedPane } from "./AdvancedPane";

let host: HTMLDivElement;
let root: Root;
let update: ReturnType<typeof vi.fn>;
let listBackups: ReturnType<typeof vi.fn>;

beforeEach(() => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  update = vi.fn();
  listBackups = vi.fn().mockResolvedValue([]);
  __setBackend({ listBackups } as unknown as Backend);
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  __setBackend(null);
});

function mount(protectLibrary = true, deviceImportMissing: DeviceImportMissingPreference = "copy") {
  const preferences = {
    ...DEFAULT_PREFERENCES,
    advanced: { ...DEFAULT_PREFERENCES.advanced, protectLibrary, deviceImportMissing },
  };
  act(() => root.render(
    <PreferencesProvider value={{ preferences, update, reset: vi.fn() }}>
      <AdvancedPane tab="browse" summary={null} />
    </PreferencesProvider>,
  ));
}

it("offers the requested device import choices with copy selected by default (#759)", () => {
  mount();
  const select = host.querySelector<HTMLSelectElement>('select[aria-label="When importing a playlist from a device"]');
  if (!select) throw new Error("device import choices missing");
  expect([...select.options].map(({ value, textContent }) => [value, textContent])).toEqual([
    ["copy", "Copy missing tracks"],
    ["matched", "Don't copy"],
    ["ask", "Ask each import"],
    ["cancel", "Cancel when any track is missing"],
  ]);
  expect(select.value).toBe("copy");
  expect(host.textContent).toContain("Files already there are never replaced.");

  act(() => {
    select.value = "matched";
    select.dispatchEvent(new Event("change", { bubbles: true }));
  });
  expect(update).toHaveBeenCalledWith("advanced", { deviceImportMissing: "matched" });
});

it.each([
  ["matched", "Unmatched tracks are left out; if none match, no playlist is created."],
  ["ask", "Cancel stops the import."],
  ["cancel", "If any track is missing from your collection, the playlist is not imported."],
] as const)("preserves and explains the saved %s device import choice (#759)", (choice, explanation) => {
  mount(true, choice);
  const select = host.querySelector<HTMLSelectElement>('select[aria-label="When importing a playlist from a device"]');
  expect(select?.value).toBe(choice);
  expect(host.textContent).toContain(explanation);
  expect(host.textContent).not.toContain("Files already there are never replaced.");
  expect(update).not.toHaveBeenCalled();
});

function switchLabelled(label: string) {
  return [...host.querySelectorAll<HTMLLabelElement>("label")]
    .find((row) => row.textContent === label)
    ?.querySelector<HTMLInputElement>('input[role="switch"]') ?? null;
}

async function toggleProtection() {
  const toggle = switchLabelled("Protect library edit.");
  if (!toggle) throw new Error("Library Protection toggle missing");
  await act(async () => { toggle.click(); await Promise.resolve(); await Promise.resolve(); });
}

it("unlocks immediately when a backup exists", async () => {
  listBackups.mockResolvedValue([{ path: "/backups/library.zip" }]);
  mount();

  await toggleProtection();

  expect(update).toHaveBeenCalledWith("advanced", { protectLibrary: false });
  expect(host.querySelector('[role="dialog"]')).toBeNull();
});

it("gently recommends a backup and offers Unlock anyway or Cancel", async () => {
  mount();

  await toggleProtection();

  const dialog = host.querySelector('[role="dialog"]');
  expect(dialog?.textContent).toContain("It looks like you haven’t made a backup yet. We strongly recommend creating one before using RBXport.");
  expect([...dialog!.querySelectorAll("button")].map(button => button.textContent)).toEqual([
    "Unlock anyway", "Cancel",
  ]);
  expect(update).not.toHaveBeenCalled();
  await act(async () => { [...dialog!.querySelectorAll("button")][1]?.click(); await Promise.resolve(); });
  expect(host.querySelector('[role="dialog"]')).toBeNull();
  expect(update).not.toHaveBeenCalled();
});

it("unlocks without a backup only after explicit confirmation", async () => {
  mount();

  await toggleProtection();
  const unlock = [...host.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')]
    .find(button => button.textContent === "Unlock anyway");
  await act(async () => { unlock?.click(); await Promise.resolve(); });

  expect(update).toHaveBeenCalledWith("advanced", { protectLibrary: false });
});

it("turns protection on without checking backups", async () => {
  mount(false);

  await toggleProtection();

  expect(update).toHaveBeenCalledWith("advanced", { protectLibrary: true });
  expect(listBackups).not.toHaveBeenCalled();
});

it("offers the four same-name folder choices, Import as a copy first and chosen by default (#355)", () => {
  mount();
  const select = host.querySelector<HTMLSelectElement>('select[aria-label="When a dropped folder has the same name as a list"]');
  if (!select) throw new Error("same-name folder choices missing");
  const options = [...select.options];
  expect(options.map((option) => option.value)).toEqual(["copy", "replace", "keep", "ask"]);
  expect(options.map((option) => option.textContent))
    .toEqual(["Import as a copy", "Replace existing", "Keep existing", "Ask me"]);
  expect(select.value).toBe("copy");
  expect(host.textContent).toContain(
    "Replace existing deletes the list with that name, and every list inside it if it is a folder, without asking. " +
      "Edit > Undo puts it back.",
  );

  act(() => {
    select.value = "ask";
    select.dispatchEvent(new Event("change", { bubbles: true }));
  });
  expect(update).toHaveBeenCalledWith("advanced", { folderDropClash: "ask" });
});

describe("Audio file tags (#1238)", () => {
  const LABEL = "Write metadata edits to the audio file's tags";

  function mountTags(writeMetadataTags: boolean) {
    const preferences = { ...DEFAULT_PREFERENCES, advanced: { ...DEFAULT_PREFERENCES.advanced, writeMetadataTags } };
    act(() => root.render(
      <PreferencesProvider value={{ preferences, update, reset: vi.fn() }}>
        <AdvancedPane tab="browse" summary={null} />
      </PreferencesProvider>,
    ));
  }

  it("is off by default and says that turning it on modifies music files", () => {
    mountTags(DEFAULT_PREFERENCES.advanced.writeMetadataTags);
    expect(switchLabelled(LABEL)?.checked).toBe(false);
    expect(host.textContent).toContain("Turning this on modifies your music files.");
    expect(host.textContent).toContain("Only MP3, AIFF and FLAC files can be written");
  });

  it("stores the choice only when the switch is flipped", () => {
    mountTags(false);
    expect(update).not.toHaveBeenCalled();
    act(() => switchLabelled(LABEL)?.click());
    expect(update).toHaveBeenCalledWith("advanced", { writeMetadataTags: true });
  });

  it("shows the switch on when the setting is stored on", () => {
    mountTags(true);
    expect(switchLabelled(LABEL)?.checked).toBe(true);
  });
});

describe("My Tag", () => {
  const LABEL = 'Add "My Tag" to the "Comments"';

  function mountMyTag(backend: Partial<Backend>, myTagComments = false) {
    __setBackend({ listBackups, ...backend } as unknown as Backend);
    const preferences = { ...DEFAULT_PREFERENCES, advanced: { ...DEFAULT_PREFERENCES.advanced, myTagComments } };
    act(() => root.render(
      <PreferencesProvider value={{ preferences, update, reset: vi.fn() }}>
        <AdvancedPane tab="browse" summary={null} />
      </PreferencesProvider>,
    ));
  }

  async function flip() {
    const toggle = switchLabelled(LABEL);
    if (!toggle) throw new Error("My Tag toggle missing");
    await act(async () => { toggle.click(); for (let i = 0; i < 6; i++) await Promise.resolve(); });
  }

  it("is the first section of the Browse tab, off by default, as in rekordbox (#605)", () => {
    mountMyTag({});
    expect(host.querySelector("section h3")?.textContent).toBe("My Tag");
    expect(switchLabelled(LABEL)?.checked).toBe(false);
  });

  it("asks first, and writes nothing and keeps the setting on Cancel", async () => {
    const confirm = vi.fn().mockResolvedValue(false);
    const writeMyTagComments = vi.fn();
    mountMyTag({ confirm, edits: { writeMyTagComments } as unknown as Backend["edits"] });
    await flip();
    expect(confirm).toHaveBeenCalledWith("This operation can take few minutes.", { yes: "OK", no: "Cancel" });
    expect(writeMyTagComments).not.toHaveBeenCalled();
    expect(update).not.toHaveBeenCalled();
  });

  it("writes every tagged track's comment on OK, then stores the setting", async () => {
    const writeMyTagComments = vi.fn().mockResolvedValue({ generation: 2, canUndo: true, canRedo: false });
    mountMyTag({ confirm: vi.fn().mockResolvedValue(true), edits: { writeMyTagComments } as unknown as Backend["edits"] });
    await flip();
    expect(writeMyTagComments).toHaveBeenCalledWith(true);
    expect(update).toHaveBeenCalledWith("advanced", { myTagComments: true });
  });

  it("takes the tags off on the way back, and keeps the setting when the library refuses", async () => {
    const writeMyTagComments = vi.fn().mockRejectedValue({ kind: "readOnly", message: "Library Protection is on." });
    mountMyTag({ confirm: vi.fn().mockResolvedValue(true), edits: { writeMyTagComments } as unknown as Backend["edits"] }, true);
    await flip();
    expect(writeMyTagComments).toHaveBeenCalledWith(false);
    expect(update).not.toHaveBeenCalled();
    expect(host.textContent).toContain("Library Protection is on.");
  });
});

describe("Database management", () => {
  const local = { name: "Macintosh HD", masterDb: "/Users/x/Library/Pioneer/rekordbox/master.db", current: true };
  const drive = { name: "DJ SSD", masterDb: "/Volumes/DJ SSD/PIONEER/Master/master.db", current: false };
  const drives = [local, drive];

  async function mountDatabase(backend: Partial<Backend>, readOnly = false, loaded = true) {
    __setBackend({ listBackups, findDuplicates: vi.fn(), onDevicesChanged: () => () => {}, ...backend } as unknown as Backend);
    act(() => root.render(
      <PreferencesProvider value={{ preferences: DEFAULT_PREFERENCES, update, reset: vi.fn() }}>
        <AdvancedPane tab="database" summary={loaded ? { trackCount: 1, playlistCount: 1, dbVersion: "6000", readOnly } as never : null} />
      </PreferencesProvider>,
    ));
    await act(async () => { for (let i = 0; i < 4; i++) await Promise.resolve(); });
    return host.querySelector<HTMLSelectElement>('select[aria-label="Select a drive"]');
  }

  async function choose(select: HTMLSelectElement, value: string) {
    await act(async () => {
      select.value = value;
      select.dispatchEvent(new Event("change", { bubbles: true }));
      for (let i = 0; i < 4; i++) await Promise.resolve();
    });
  }

  it("lists the drives by name with the open library selected, as rekordbox does", async () => {
    const select = await mountDatabase({ databaseDrives: vi.fn().mockResolvedValue(drives) });
    expect(host.textContent).toContain("Database management");
    expect(host.textContent).toContain("Select a drive");
    expect([...select!.options].map((option) => option.textContent)).toEqual(["Macintosh HD", "DJ SSD"]);
    expect(select!.value).toBe(local.masterDb);
    expect(select!.disabled).toBe(false);
  });

  it("is greyed out with only one drive, and while rekordbox runs", async () => {
    expect((await mountDatabase({ databaseDrives: vi.fn().mockResolvedValue(drives.slice(0, 1)) }))!.disabled).toBe(true);
    expect((await mountDatabase({ databaseDrives: vi.fn().mockResolvedValue(drives) }, true))!.disabled).toBe(true);
  });

  it.each([false, true])("refreshes mounted and removed database targets without reopening Preferences (read-only=%s)", async (readOnly) => {
    let changed = () => {};
    const stop = vi.fn();
    const databaseDrives = vi.fn().mockResolvedValueOnce([local]).mockResolvedValueOnce(drives).mockResolvedValueOnce([local]);
    const switchLibrary = vi.fn();
    const select = await mountDatabase({ databaseDrives, switchLibrary,
      onDevicesChanged: listener => { changed = listener; return stop; } }, readOnly);
    expect(select!.disabled).toBe(true);
    await act(async () => { changed(); await Promise.resolve(); });
    expect([...select!.options].map(option => option.value)).toEqual(drives.map(drive => drive.masterDb));
    expect(select!.disabled).toBe(readOnly);
    expect(select!.value).toBe(local.masterDb);
    await act(async () => { changed(); await Promise.resolve(); });
    expect([...select!.options].map(option => option.value)).toEqual([local.masterDb]);
    expect(select!.disabled).toBe(true);
    expect(switchLibrary).not.toHaveBeenCalled();
    act(() => root.render(null));
    expect(stop).toHaveBeenCalledOnce();
  });

  it("refreshes drive choices on focus when the mount watcher emits nothing", async () => {
    const share = { name: "Music", masterDb: "/mnt/music/PIONEER/Master/master.db", current: false };
    const databaseDrives = vi.fn().mockResolvedValueOnce([local])
      .mockResolvedValueOnce([local, share]).mockResolvedValueOnce([local]);
    const switchLibrary = vi.fn();
    const select = await mountDatabase({ databaseDrives, switchLibrary });
    expect(select!.disabled).toBe(true);

    await act(async () => {
      window.dispatchEvent(new Event("focus"));
      await Promise.resolve();
    });
    expect([...select!.options].map(option => option.value)).toEqual([local.masterDb, share.masterDb]);
    expect(select!.value).toBe(local.masterDb);
    expect(select!.disabled).toBe(false);

    await act(async () => {
      window.dispatchEvent(new Event("focus"));
      await Promise.resolve();
    });
    expect([...select!.options].map(option => option.value)).toEqual([local.masterDb]);
    expect(select!.disabled).toBe(true);
    expect(switchLibrary).not.toHaveBeenCalled();

    act(() => root.render(null));
    act(() => { window.dispatchEvent(new Event("focus")); });
    expect(databaseDrives).toHaveBeenCalledTimes(3);
  });

  it.each([false, true])("ignores older drive scans and replies after the pane is disposed (failure=%s)", async (failure) => {
    let changed = () => {};
    let old = () => {};
    let late: (value: typeof drives) => void = () => {};
    const databaseDrives = vi.fn().mockImplementationOnce(() => new Promise((resolve, reject) => { old = () => failure ? reject(new Error("old scan failed")) : resolve(drives); }))
      .mockResolvedValueOnce([local]).mockImplementationOnce(() => new Promise(resolve => { late = resolve; }));
    const select = await mountDatabase({ databaseDrives,
      onDevicesChanged: listener => { changed = listener; return () => {}; } });
    await act(async () => { changed(); await Promise.resolve(); });
    await act(async () => { old(); await Promise.resolve(); });
    expect([...select!.options].map(option => option.value)).toEqual([local.masterDb]);
    expect(select!.disabled).toBe(true);
    await act(async () => { changed(); await Promise.resolve(); });
    act(() => root.render(null));
    await act(async () => { late(drives); await Promise.resolve(); });
    expect(host.textContent).toBe("");
    act(() => changed());
    expect(databaseDrives).toHaveBeenCalledTimes(3);
  });

  it("does not undo a confirmed switch with a scan started before it completed", async () => {
    let changed = () => {};
    let stale: (value: typeof drives) => void = () => {};
    const databaseDrives = vi.fn().mockResolvedValueOnce(drives)
      .mockImplementationOnce(() => new Promise(resolve => { stale = resolve; }));
    const switchLibrary = vi.fn().mockResolvedValue(undefined);
    const select = await mountDatabase({ databaseDrives, switchLibrary, confirm: vi.fn().mockResolvedValue(true),
      onDevicesChanged: listener => { changed = listener; return () => {}; } });
    await act(async () => { changed(); await Promise.resolve(); });
    await choose(select!, drive.masterDb);
    expect(select!.value).toBe(drive.masterDb);
    await act(async () => { stale(drives); await Promise.resolve(); });
    expect(select!.value).toBe(drive.masterDb);
    expect(switchLibrary).toHaveBeenCalledExactlyOnceWith(drive.masterDb);
  });

  it("can choose the sole available library when no library is currently open", async () => {
    const switchLibrary = vi.fn().mockResolvedValue(undefined);
    const confirm = vi.fn().mockResolvedValueOnce(false).mockResolvedValueOnce(true);
    const select = await mountDatabase({ databaseDrives: vi.fn().mockResolvedValue([drive]), confirm, switchLibrary }, false, false);
    expect(select!.disabled).toBe(false);
    expect(select!.value).toBe("");
    expect(select!.selectedOptions[0]?.textContent).toBe("Select a drive");

    await choose(select!, drive.masterDb);
    expect(confirm).toHaveBeenCalledTimes(1);
    expect(switchLibrary).not.toHaveBeenCalled();
    expect(select!.value).toBe("");
    await choose(select!, drive.masterDb);
    expect(switchLibrary).toHaveBeenCalledExactlyOnceWith(drive.masterDb);
    expect(select!.value).toBe(drive.masterDb);
    expect(select!.disabled).toBe(true);
  });

  it("asks before switching, and switches only on OK", async () => {
    const switchLibrary = vi.fn().mockResolvedValue(undefined);
    const confirm = vi.fn().mockResolvedValueOnce(false).mockResolvedValueOnce(true);
    const select = await mountDatabase({ databaseDrives: vi.fn().mockResolvedValue(drives), confirm, switchLibrary });

    await choose(select!, drive.masterDb);
    expect(confirm).toHaveBeenCalledWith(
      "Are you sure you want to switch Master Database?\nThis operation may require long time.",
      { yes: "OK", no: "Cancel" },
    );
    expect(switchLibrary).not.toHaveBeenCalled();
    expect(select!.value).toBe(local.masterDb);

    await choose(select!, drive.masterDb);
    expect(switchLibrary).toHaveBeenCalledWith(drive.masterDb);
  });

  it("says rekordbox's words when the switch fails", async () => {
    const select = await mountDatabase({
      databaseDrives: vi.fn().mockResolvedValue(drives),
      confirm: vi.fn().mockResolvedValue(true),
      switchLibrary: vi.fn().mockRejectedValue({ kind: "internal", message: "Failed to switch Master Database." }),
    });
    await choose(select!, drive.masterDb);
    expect(host.textContent).toContain("Failed to switch Master Database.");
    expect(select!.value).toBe(local.masterDb);
  });
});

it("renames a track colour on Enter, and an emptied name is the stock one again", async () => {
  const setColorName = vi.fn().mockResolvedValue(1);
  __setBackend({
    listBackups,
    colorNames: () => Promise.resolve(["Pink", "Red", "Orange", "Yellow", "Green", "Peak", "Blue", "Purple"]),
    onLibraryChanged: () => () => {},
    onLibraryReady: () => () => {},
    edits: { setColorName },
  } as unknown as Backend);
  mount(false);
  await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });
  const section = host.querySelector('section[aria-label="Color"]');
  const inputs = [...(section?.querySelectorAll<HTMLInputElement>("input") ?? [])];
  expect(inputs.map((i) => i.value)).toEqual(["Pink", "Red", "Orange", "Yellow", "Green", "Peak", "Blue", "Purple"]);
  expect(inputs[5]?.previousElementSibling?.getAttribute("data-color")).toBe("Aqua");

  const type = (input: HTMLInputElement, text: string) => act(() => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set?.call(input, text);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
  const enter = async (input: HTMLInputElement) => {
    act(() => {
      input.focus();
      input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
    });
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });
  };
  const first = inputs[0]!;
  act(() => first.focus());
  type(first, "  Opener ");
  await enter(first);
  expect(setColorName).toHaveBeenLastCalledWith(1, "Opener");

  const peak = inputs[5]!;
  act(() => peak.focus());
  type(peak, "");
  await enter(peak);
  expect(setColorName).toHaveBeenLastCalledWith(6, "");
  expect(peak.value).toBe("Aqua");
});

it("leaves the colour names alone while the library is protected", () => {
  __setBackend({
    listBackups,
    colorNames: () => Promise.resolve(["Pink", "Red", "Orange", "Yellow", "Green", "Aqua", "Blue", "Purple"]),
    onLibraryChanged: () => () => {},
    onLibraryReady: () => () => {},
  } as unknown as Backend);
  mount(true);
  const inputs = [...host.querySelectorAll<HTMLInputElement>('section[aria-label="Color"] input')];
  expect(inputs).toHaveLength(8);
  expect(inputs.every((i) => i.disabled)).toBe(true);
});

it("rejected rename restores the persisted name", async () => {
  const setColorName = vi.fn().mockRejectedValue(new Error("write refused"));
  __setBackend({listBackups, colorNames: () => Promise.resolve(["Pink", "Red", "Orange", "Yellow", "Green", "Aqua", "Blue", "Purple"]), onLibraryChanged: () => () => {}, onLibraryReady: () => () => {}, edits: {setColorName}} as unknown as Backend);
  mount(false);
  await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });
  const input = host.querySelector<HTMLInputElement>('input[aria-label="Color 1"]')!;
  act(() => { input.focus(); Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set?.call(input, "Not saved"); input.dispatchEvent(new Event("input", {bubbles: true})); });
  await act(async () => { input.blur(); await new Promise((resolve) => setTimeout(resolve, 0)); });
  expect(host.textContent).toContain("write refused");
  expect(input.value).toBe("Pink");
});

describe("iTunes Library File (#1375)", () => {
  async function mountItunes(itunesLibrary: string, backend: Partial<Backend>) {
    __setBackend({ listBackups, databaseDrives: vi.fn().mockResolvedValue([]), onDevicesChanged: () => () => {}, ...backend } as unknown as Backend);
    const preferences = { ...DEFAULT_PREFERENCES, advanced: { ...DEFAULT_PREFERENCES.advanced, itunesLibrary } };
    act(() => root.render(
      <PreferencesProvider value={{ preferences, update, reset: vi.fn() }}>
        <AdvancedPane tab="database" summary={null} />
      </PreferencesProvider>,
    ));
    await act(async () => { for (let i = 0; i < 4; i++) await Promise.resolve(); });
    const section = host.querySelector('section[aria-label="iTunes"]');
    if (!section) throw new Error("iTunes section missing");
    return section;
  }

  it("shows the file kept, or rekordbox's empty text, beside Browse", async () => {
    let section = await mountItunes("", {});
    expect(section.querySelector<HTMLSelectElement>('select[aria-label="iTunes Library File"]')?.textContent).toBe("(no recently selected files)");
    section = await mountItunes("C:/Users/dj/Music/iTunes/iTunes Library.xml", {});
    expect(section.querySelector<HTMLSelectElement>('select[aria-label="iTunes Library File"]')?.value).toBe("C:/Users/dj/Music/iTunes/iTunes Library.xml");
  });

  it("keeps the iTunes library chosen with Browse", async () => {
    const path = "D:/iTunes/iTunes Music Library.xml";
    const chooseItunesLibrary = vi.fn().mockResolvedValue({ path, tree: [] });
    const section = await mountItunes("", { chooseItunesLibrary });
    const browse = [...section.querySelectorAll("button")].find((button) => button.textContent === "Browse");
    await act(async () => {
      browse?.click();
      for (let i = 0; i < 4; i++) await Promise.resolve();
    });
    expect(chooseItunesLibrary).toHaveBeenCalledTimes(1);
    expect(update).toHaveBeenCalledWith("advanced", { itunesLibrary: path });
  });

  it("empties the kept file with Clear File, and offers it only while one is kept", async () => {
    const clearButton = (section: Element) =>
      [...section.querySelectorAll<HTMLButtonElement>("button")].find((button) => button.textContent === "Clear File");
    expect(clearButton(await mountItunes("", {}))?.disabled).toBe(true);
    const section = await mountItunes("D:/iTunes/iTunes Music Library.xml", {});
    expect(clearButton(section)?.disabled).toBe(false);
    act(() => clearButton(section)?.click());
    expect(update).toHaveBeenCalledWith("advanced", { itunesLibrary: "" });
  });

  it("leaves the file as it was when Browse is cancelled or the file is not a library", async () => {
    const section = await mountItunes("", { chooseItunesLibrary: vi.fn().mockRejectedValue(new Error("That is not an iTunes or Music library file.")) });
    await act(async () => {
      [...section.querySelectorAll("button")].find((button) => button.textContent === "Browse")?.click();
      for (let i = 0; i < 4; i++) await Promise.resolve();
    });
    expect(update).not.toHaveBeenCalled();
    expect(section.textContent).toContain("That is not an iTunes or Music library file.");
  });
});
