/** @vitest-environment jsdom */
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import { PREFERENCES_KEY } from "@/lib/preferences";
import { DEFAULT_SESSION } from "@/lib/session";
import { App } from "./App";

const zoom = vi.hoisted(() => vi.fn());
vi.mock("@/ipc/client", async (importOriginal) => {
  const original = await importOriginal<typeof import("@/ipc/client")>();
  const { createMockBackend } = await import("@/ipc/backend-mock");
  return { ...original, getBackend: () => Promise.resolve(createMockBackend({ trackCount: 1 })) };
});
vi.mock("@/views/player/Player", () => ({
  Player: ({ publishZoom }: { publishZoom?: (callback: (by: number) => void) => void }) => {
    publishZoom?.(zoom);
    return null;
  },
}));

it("dispatches bound zoom keys through the mounted App", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("ResizeObserver", class { observe() {} unobserve() {} disconnect() {} });
  const canvas = vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
  localStorage.setItem(PREFERENCES_KEY, JSON.stringify({ keyboard: { preset: "export", overrides: {
    zoomIn: { key: "z" }, zoomOut: { key: "x" }, zoomReset: { key: "c" },
  } } }));
  localStorage.setItem("rbl.session", JSON.stringify({ ...DEFAULT_SESSION, layout: "two" }));
  const host = document.body.appendChild(document.createElement("div"));
  const root = createRoot(host);
  try {
    await act(async () => { root.render(<App />); await new Promise(resolve => setTimeout(resolve, 50)); });
    for (const [key, step] of [["z", -1], ["x", 1]] as const) {
      const event = new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true });
      act(() => { window.dispatchEvent(event); });
      expect(event.defaultPrevented).toBe(true);
      expect(zoom).toHaveBeenLastCalledWith(step);
    }
    const reset = new KeyboardEvent("keydown", { key: "c", bubbles: true, cancelable: true });
    act(() => { window.dispatchEvent(reset); });
    expect(reset.defaultPrevented).toBe(true);
  } finally {
    act(() => root.unmount());
    host.remove();
    localStorage.clear();
    canvas.mockRestore();
    vi.unstubAllGlobals();
  }
});
