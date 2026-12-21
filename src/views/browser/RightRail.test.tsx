/** @vitest-environment jsdom */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { RightRail } from "./RightRail";

let host: HTMLDivElement;
let root: Root;
beforeEach(() => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});
afterEach(() => { act(() => root.unmount()); host.remove(); });

function render() {
  act(() => {
    root.render(
      <RightRail myTagOpen={false} onToggleMyTag={vi.fn()} infoOpen={false} onToggleInfo={vi.fn()}
        subOpen={false} onToggleSub={vi.fn()} />,
    );
  });
}

describe("RightRail Playlist Palette button", () => {
  it("toggles the palette independently of the sub-browser", () => {
    const onTogglePalette = vi.fn();
    act(() => {
      root.render(
        <RightRail myTagOpen={false} onToggleMyTag={vi.fn()} infoOpen={false} onToggleInfo={vi.fn()}
          subOpen={false} onToggleSub={vi.fn()} paletteOpen onTogglePalette={onTogglePalette} />,
      );
    });
    const button = host.querySelector<HTMLButtonElement>('[aria-label="Playlist Palette"]')!;
    expect(button.getAttribute("aria-pressed")).toBe("true");
    act(() => button.click());
    expect(onTogglePalette).toHaveBeenCalledOnce();
  });

  it("is absent unless the shell offers it", () => {
    render();
    expect(host.querySelector('[aria-label="Playlist Palette"]')).toBeNull();
  });
});
