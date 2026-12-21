/** @vitest-environment jsdom */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

import { DEFAULT_PREFERENCES } from "@/lib/preferences";
import { PreferencesProvider } from "@/store/usePreferences";
import { UsbExportPane } from "./UsbExportPane";
import styles from "./UsbExportPane.module.css";

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean;
}

let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
});

it("keeps the blank-drive database option in USB Export and updates its existing preference", () => {
  const update = vi.fn();
  act(() => root.render(
    <PreferencesProvider value={{ preferences: DEFAULT_PREFERENCES, update, reset: vi.fn() }}>
      <UsbExportPane />
    </PreferencesProvider>,
  ));

  const option = host.querySelector<HTMLInputElement>('input[aria-labelledby$="-database-folders"]');
  expect(host.textContent).toContain("Setup PIONEER folder on USB drives");
  expect(host.textContent).toContain("when a new USB drive is synced for the first time");
  expect(option?.checked).toBe(true);
  act(() => option?.click());
  expect(update).toHaveBeenCalledWith("djSystem", { createDatabaseFolders: false });
});

it("explains the import and sync options and shows their defaults", () => {
  act(() => root.render(
    <PreferencesProvider value={{ preferences: DEFAULT_PREFERENCES, update: vi.fn(), reset: vi.fn() }}>
      <UsbExportPane />
    </PreferencesProvider>,
  ));

  expect(host.textContent).toContain("Import in Sync Manager brings back what is turned on here. SYNC only writes to USB devices and never imports.");
  expect(host.textContent).toContain("Device ratings win when a track was also rated in your library.");
  expect(host.textContent).toContain("Free space on your USB stick by removing songs that aren't in any playlist.");
  expect([...host.querySelectorAll(`.${styles.default}`)].map(node => node.textContent)).toEqual([
    "Default: On", "Default: Off", "Default: Off", "Default: Off", "Default: Off", "Default: On", "Default: On", "Default: Off", "Default: On",
  ]);
  const sections = [...host.querySelectorAll("section")];
  expect(sections.map(section => section.getAttribute("aria-label"))).toEqual(["Sync", "Import"]);
  expect(sections.map(section => section.id)).toEqual(["usb-export-sync", "usb-export-import"]);
  // Everything SYNC does is set in its own section.
  for (const option of ["Setup PIONEER folder on USB drives", "Delete music not in any playlist", "Maximum CDJ compatibility", "Verify all files (slower)", "Hide iTunes panel"]) {
    expect(sections[0]?.textContent).toContain(option);
  }
  expect(host.textContent).toContain("compare every file on the USB device with its original");
});

it("has no option that imports when syncing (#199)", () => {
  act(() => root.render(
    <PreferencesProvider value={{ preferences: DEFAULT_PREFERENCES, update: vi.fn(), reset: vi.fn() }}>
      <UsbExportPane />
    </PreferencesProvider>,
  ));
  expect(host.textContent).not.toMatch(/when syncing/i);
  expect(host.textContent).not.toContain("when you click SYNC");
});

it("sets what Sync Manager's Import brings back", () => {
  const update = vi.fn();
  act(() => root.render(
    <PreferencesProvider value={{ preferences: DEFAULT_PREFERENCES, update, reset: vi.fn() }}>
      <UsbExportPane />
    </PreferencesProvider>,
  ));
  const toggle = (name: string) => [...host.querySelectorAll<HTMLInputElement>('input[role="switch"]')]
    .find(input => document.getElementById(input.getAttribute("aria-labelledby") ?? "")?.textContent === name)!;
  expect(toggle("Import cues and beat grids").checked).toBe(true);
  expect(toggle("Import play history").checked).toBe(true);
  expect(toggle("Import CDJ/mixer settings").checked).toBe(false);
  expect(toggle("Import track ratings").checked).toBe(true);
  act(() => toggle("Import cues and beat grids").click());
  expect(update).toHaveBeenCalledWith("usbExport", { importButtonCues: false });
  act(() => toggle("Import play history").click());
  expect(update).toHaveBeenCalledWith("usbExport", { importButtonHistory: false });
  act(() => toggle("Import CDJ/mixer settings").click());
  expect(update).toHaveBeenCalledWith("usbExport", { importButtonSettings: true });
  act(() => toggle("Import track ratings").click());
  expect(update).toHaveBeenCalledWith("usbExport", { importButtonRatings: false });
});

it("sets whether SYNC verifies every file", () => {
  const update = vi.fn();
  act(() => root.render(
    <PreferencesProvider value={{ preferences: DEFAULT_PREFERENCES, update, reset: vi.fn() }}>
      <UsbExportPane />
    </PreferencesProvider>,
  ));
  const toggle = [...host.querySelectorAll<HTMLInputElement>('input[role="switch"]')]
    .find(input => document.getElementById(input.getAttribute("aria-labelledby") ?? "")?.textContent === "Verify all files (slower)")!;
  expect(toggle.checked).toBe(false);
  act(() => toggle.click());
  expect(update).toHaveBeenCalledWith("usbExport", { verifyAllFiles: true });
});

it("offers AIFF as a compatibility conversion target", () => {
  const update = vi.fn();
  const preferences = {
    ...DEFAULT_PREFERENCES,
    usbExport: { ...DEFAULT_PREFERENCES.usbExport, maximumCompatibility: true },
  };
  act(() => root.render(
    <PreferencesProvider value={{ preferences, update, reset: vi.fn() }}>
      <UsbExportPane />
    </PreferencesProvider>,
  ));
  const select = host.querySelector<HTMLSelectElement>('select[id$="-format"]')!;
  expect([...select.options].map(option => [option.value, option.textContent])).toContainEqual(["aiff", "AIFF — larger files"]);
  act(() => {
    select.value = "aiff";
    select.dispatchEvent(new Event("change", { bubbles: true }));
  });
  expect(update).toHaveBeenCalledWith("usbExport", { conversionFormat: "aiff" });
});

it("says Maximum CDJ compatibility also converts low-sample-rate MP3s", () => {
  act(() => root.render(
    <PreferencesProvider value={{ preferences: DEFAULT_PREFERENCES, update: vi.fn(), reset: vi.fn() }}>
      <UsbExportPane />
    </PreferencesProvider>,
  ));

  const help = host.querySelector('[id$="-compatibility-help"]');
  expect(help?.textContent).toContain("FLAC and M4A");
  expect(help?.textContent).toContain("low-sample-rate MP3s (16, 22.05 or 24 kHz) that some players play too fast");
});

it("labels experimental R1 support, defaults it off and updates the global preference", () => {
  const update = vi.fn();
  act(() => root.render(<PreferencesProvider value={{ preferences: DEFAULT_PREFERENCES, update, reset: vi.fn() }}><UsbExportPane /></PreferencesProvider>));
  const toggle = host.querySelector<HTMLInputElement>('input[aria-labelledby$="-r1"]')!;
  expect(toggle.checked).toBe(false);
  expect(host.textContent).toContain("XDJ-R1 support (experimental)");
  expect(host.textContent).toContain("Playback on an XDJ-R1 has not yet been verified.");
  expect(host.textContent).toContain("Create an additional legacy XDJ-R1 database on USB exports.");
  act(() => toggle.click());
  expect(update).toHaveBeenCalledWith("usbExport", { xdjR1Support: true });
});
