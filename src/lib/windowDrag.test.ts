/** @vitest-environment jsdom */
import { expect, it, vi } from "vitest";

const startDragging = vi.fn();
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => ({ startDragging }) }));

it("drags through a modal backdrop only over the exposed title bar", async () => {
  vi.stubGlobal("__TAURI_INTERNALS__", {});
  const { dragCoveredTitleBar } = await import("./windowDrag");
  const bar = document.createElement("header");
  bar.dataset.windowTitlebar = "";
  bar.getBoundingClientRect = () => new DOMRect(0, 0, 500, 30);
  const dialog = document.createElement("dialog");
  dialog.open = true;
  dialog.getBoundingClientRect = () => new DOMRect(100, 10, 300, 200);
  document.body.append(bar, dialog);
  window.addEventListener("mousedown", dragCoveredTitleBar, true);
  const press = (clientX: number, clientY: number) =>
    dialog.dispatchEvent(new MouseEvent("mousedown", { clientX, clientY, bubbles: true, cancelable: true }));
  try {
    expect(press(50, 15)).toBe(false);
    expect(press(150, 15)).toBe(true);
    expect(press(50, 45)).toBe(true);
    await vi.waitFor(() => expect(startDragging).toHaveBeenCalledOnce());
  } finally {
    window.removeEventListener("mousedown", dragCoveredTitleBar, true);
    bar.remove();
    dialog.remove();
    vi.unstubAllGlobals();
  }
});
