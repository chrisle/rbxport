/** @vitest-environment jsdom */
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import { createMockBackend } from "@/ipc/backend-mock";
import { __setBackend } from "@/ipc/client";
import { DEFAULT_PREFERENCES } from "@/lib/preferences";
import { PreferencesProvider } from "@/store/usePreferences";
import { KeyboardPane } from "./KeyboardPane";

it("releases native menu keys before capturing an occupied macOS chord and restores them", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("navigator", { platform: "MacIntel", userAgent: "Macintosh" });
  const backend = createMockBackend();
  const capture = vi.fn((_active: boolean) => Promise.resolve());
  __setBackend({ ...backend, setKeyboardCapture: capture });
  const update = vi.fn();
  const host = document.body.appendChild(document.createElement("div"));
  const root = createRoot(host);
  try {
    act(() => root.render(
      <PreferencesProvider value={{ preferences: DEFAULT_PREFERENCES, update, reset: vi.fn() }}>
        <KeyboardPane />
      </PreferencesProvider>,
    ));
    act(() => {
      [...host.querySelectorAll<HTMLButtonElement>("button")].find(button => button.textContent?.includes("Player A"))!.click();
    });
    const badge = host.querySelector<HTMLButtonElement>('button[aria-label="Next Track key"]')!;
    await act(async () => { badge.click(); await Promise.resolve(); });
    expect(capture).toHaveBeenCalledWith(true);
    await act(async () => {
      window.dispatchEvent(new KeyboardEvent("keydown", { key: "o", code: "KeyO", metaKey: true, bubbles: true, cancelable: true }));
      await Promise.resolve();
    });
    expect(update).toHaveBeenCalledWith("keyboard", expect.objectContaining({
      overrides: expect.objectContaining({ nextTrack: expect.objectContaining({ key: "o", metaKey: true }) }),
    }));
    expect(capture).toHaveBeenLastCalledWith(false);
  } finally {
    act(() => root.unmount());
    host.remove();
    __setBackend(null);
    vi.unstubAllGlobals();
  }
});

it.each(["cancel", "unmount"])("restores native menu keys after in-flight capture on %s", async (exit) => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("navigator", { platform: "MacIntel", userAgent: "Macintosh" });
  const backend = createMockBackend();
  let finishRelease!: () => void;
  const release = new Promise<void>((resolve) => { finishRelease = resolve; });
  const capture = vi.fn((active: boolean) => active ? release : Promise.resolve());
  __setBackend({ ...backend, setKeyboardCapture: capture });
  const update = vi.fn();
  const host = document.body.appendChild(document.createElement("div"));
  const root = createRoot(host);
  let mounted = true;
  try {
    act(() => root.render(
      <PreferencesProvider value={{ preferences: DEFAULT_PREFERENCES, update, reset: vi.fn() }}>
        <KeyboardPane />
      </PreferencesProvider>,
    ));
    act(() => {
      [...host.querySelectorAll<HTMLButtonElement>("button")].find(button => button.textContent?.includes("Player A"))!.click();
    });
    const badge = host.querySelector<HTMLButtonElement>('button[aria-label="Next Track key"]')!;
    await act(async () => { badge.click(); await Promise.resolve(); });
    expect(capture).toHaveBeenCalledWith(true);
    if (exit === "cancel") {
      act(() => badge.click());
    } else {
      act(() => root.unmount());
      mounted = false;
    }
    expect(capture.mock.calls.map(([active]) => active)).toEqual([true]);
    await act(async () => { finishRelease(); await release; });
    expect(capture.mock.calls.map(([active]) => active)).toEqual([true, false]);
    expect(update).not.toHaveBeenCalled();
    if (mounted) expect(badge.hasAttribute("data-listening")).toBe(false);
  } finally {
    if (mounted) act(() => root.unmount());
    host.remove();
    __setBackend(null);
    vi.unstubAllGlobals();
  }
});

it("restores native menu keys when the preset changes during capture", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("navigator", { platform: "MacIntel", userAgent: "Macintosh" });
  const backend = createMockBackend();
  const capture = vi.fn((_active: boolean) => Promise.resolve());
  __setBackend({ ...backend, setKeyboardCapture: capture });
  const host = document.body.appendChild(document.createElement("div"));
  const root = createRoot(host);
  const update = vi.fn();
  try {
    act(() => root.render(
      <PreferencesProvider value={{ preferences: DEFAULT_PREFERENCES, update, reset: vi.fn() }}>
        <KeyboardPane />
      </PreferencesProvider>,
    ));
    act(() => {
      [...host.querySelectorAll<HTMLButtonElement>("button")].find(button => button.textContent?.includes("Player A"))!.click();
    });
    const badge = host.querySelector<HTMLButtonElement>('button[aria-label="Next Track key"]')!;
    await act(async () => { badge.click(); await Promise.resolve(); });
    const preset = host.querySelector<HTMLSelectElement>('select[aria-label="Keyboard preset"]')!;
    await act(async () => {
      preset.value = "performance1";
      preset.dispatchEvent(new Event("change", { bubbles: true }));
      await Promise.resolve();
    });
    expect(update).toHaveBeenCalledWith("keyboard", { preset: "performance1" });
    expect(capture.mock.calls.map(([active]) => active)).toEqual([true, false]);
    expect(badge.hasAttribute("data-listening")).toBe(false);
  } finally {
    act(() => root.unmount());
    host.remove();
    __setBackend(null);
    vi.unstubAllGlobals();
  }
});
