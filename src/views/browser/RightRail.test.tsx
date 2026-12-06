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

function render(extra: { subOpen?: boolean; subBelow?: boolean; onToggleSubBelow?: (() => void) | undefined } = {}) {
  const onToggleSub = vi.fn();
  act(() => {
    root.render(
      <RightRail myTagOpen={false} onToggleMyTag={vi.fn()} infoOpen={false} onToggleInfo={vi.fn()}
        subOpen={extra.subOpen ?? false} onToggleSub={onToggleSub}
        {...(extra.subBelow === undefined ? {} : { subBelow: extra.subBelow })}
        {...(extra.onToggleSubBelow ? { onToggleSubBelow: extra.onToggleSubBelow } : {})} />,
    );
  });
  return { onToggleSub, below: host.querySelector<HTMLButtonElement>('[aria-label="Horizontal Sub-Browser"]') };
}

describe("RightRail Horizontal Sub-Browser button", () => {
  it("is offered beside the Sub-Browser button and reports the orientation", () => {
    const onToggleSubBelow = vi.fn();
    const { below, onToggleSub } = render({ subOpen: true, subBelow: true, onToggleSubBelow });
    expect(below?.getAttribute("aria-pressed")).toBe("true");
    act(() => below!.click());
    expect(onToggleSubBelow).toHaveBeenCalledOnce();
    expect(onToggleSub).not.toHaveBeenCalled();
  });

  it("is not lit while the sub-browser is closed or sits beside the list", () => {
    expect(render({ subOpen: false, subBelow: true, onToggleSubBelow: vi.fn() }).below?.getAttribute("aria-pressed")).toBe("false");
    expect(render({ subOpen: true, subBelow: false, onToggleSubBelow: vi.fn() }).below?.getAttribute("aria-pressed")).toBe("false");
  });
});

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
