/** @vitest-environment jsdom */
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";

import { DEFAULT_PREFERENCES } from "@/lib/preferences";
import { PreferencesProvider } from "@/store/usePreferences";
import { Player } from "./Player";

it("lets a focused control consume an arrow before the Player handles it", () => {
  const host = document.body.appendChild(document.createElement("div"));
  const root = createRoot(host);
  const preferences = {
    ...DEFAULT_PREFERENCES,
    keyboard: { ...DEFAULT_PREFERENCES.keyboard, overrides: { quantize: { key: "ArrowLeft" } } },
  };
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("ResizeObserver", class {
    observe() {}
    disconnect() {}
  });
  const canvas = vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
  try {
    act(() => root.render(
      <PreferencesProvider value={{ preferences, update: vi.fn(), reset: vi.fn() }}>
        <Player track={null} />
      </PreferencesProvider>,
    ));
    const button = host.querySelector<HTMLButtonElement>('button[aria-label="Quantize"]')!;
    const before = button.getAttribute("aria-pressed");
    button.focus();
    const pressArrow = () => button.dispatchEvent(
      new KeyboardEvent("keydown", { key: "ArrowLeft", bubbles: true, cancelable: true }),
    );
    button.addEventListener("keydown", (event) => event.preventDefault(), { once: true });
    act(() => { pressArrow(); });
    expect(button.getAttribute("aria-pressed")).toBe(before);
    act(() => { expect(pressArrow()).toBe(false); });
    expect(button.getAttribute("aria-pressed")).toBe(before === "true" ? "false" : "true");
  } finally {
    act(() => root.unmount());
    host.remove();
    canvas.mockRestore();
    vi.unstubAllGlobals();
  }
});
