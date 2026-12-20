/**
 * @vitest-environment jsdom
 *
 * What closes a context menu, and what does not.
 *
 * A scroll event arrives a frame after the scroll itself. A list that brings
 * a row into view on the very press that opens its menu — the narrow
 * sub-browser does, for a cell past its right edge — would otherwise close
 * the menu the moment it opened.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

import type { MenuContext, MenuRow } from "@/lib/contextMenus";
import { ContextMenu } from "./ContextMenu";

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean;
}

let host: HTMLDivElement;
let outside: HTMLDivElement;
let root: Root;
let onClose: () => void;
/** The callbacks waiting on the next frame, run by `nextFrame`. */
let frames: FrameRequestCallback[] = [];

const ROWS: readonly MenuRow<"remove">[] = [{ label: "Remove from Playlist", action: "remove" }];
const CONTEXT: MenuContext = { inPlaylist: true, hasFile: true, readOnly: false };

const nextFrame = () => {
  const due = frames;
  frames = [];
  act(() => { for (const frame of due) frame(0); });
};
const menu = () => document.querySelector('[role="menu"]');
const scrollOn = (target: EventTarget) => act(() => { target.dispatchEvent(new Event("scroll")); });

beforeEach(() => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  frames = [];
  vi.stubGlobal("requestAnimationFrame", (frame: FrameRequestCallback) => frames.push(frame));
  vi.stubGlobal("cancelAnimationFrame", vi.fn());
  onClose = vi.fn();
  host = document.createElement("div");
  outside = document.createElement("div");
  document.body.append(host, outside);
  root = createRoot(host);
  act(() => {
    root.render(
      <ContextMenu x={10} y={10} rows={ROWS} context={CONTEXT} label="Track" onChoose={() => {}} onClose={onClose} />,
    );
  });
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  outside.remove();
  vi.unstubAllGlobals();
});

it("stays open through a scroll that was already on its way when it opened", () => {
  expect(menu()).not.toBeNull();
  scrollOn(outside);
  expect(onClose).not.toHaveBeenCalled();
});

it("closes on a scroll made once it is open, unless the scroll is its own", () => {
  nextFrame();
  scrollOn(menu()!);
  expect(onClose).not.toHaveBeenCalled();
  scrollOn(outside);
  expect(onClose).toHaveBeenCalledTimes(1);
});

it("closes on a press outside and on Escape, as before", () => {
  act(() => { outside.dispatchEvent(new MouseEvent("mousedown", { bubbles: true })); });
  expect(onClose).toHaveBeenCalledTimes(1);
  act(() => { window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" })); });
  expect(onClose).toHaveBeenCalledTimes(2);
});
