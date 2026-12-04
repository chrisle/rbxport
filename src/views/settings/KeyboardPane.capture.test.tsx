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
