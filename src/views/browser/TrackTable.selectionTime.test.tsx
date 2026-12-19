/**
 * @vitest-environment jsdom
 *
 * The status bar's `Selected: 3 Tracks, 14 minutes`. The list asks the
 * backend for the time of the tracks picked in it: it holds a few pages of
 * rows, and a selection can be the whole list.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

import type { ViewSpec } from "@/ipc/types";
import { __setBackend } from "@/ipc/client";
import { createMockBackend } from "@/ipc/backend-mock";
import { PreferencesProvider } from "@/store/usePreferences";
import { DEFAULT_PREFERENCES } from "@/lib/preferences";
import { defaultLayout, resolve } from "@/lib/columns";
import { TrackTable } from "./TrackTable";

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean;
}

let host: HTMLDivElement;
let root: Root;
let backend: ReturnType<typeof createMockBackend>;
const noop = () => {};
const columns = resolve(defaultLayout());
const spec: ViewSpec = { source: { kind: "collection" }, sort: "trackNo", descending: false, query: "" };
const seconds = vi.fn((_seconds: number | undefined) => {});
const settle = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 20)); });

async function render() {
  act(() => {
    root.render(
      <PreferencesProvider value={{ preferences: DEFAULT_PREFERENCES, update: noop, reset: noop }}>
        <TrackTable
          spec={spec}
          onSortChange={noop}
          title="List"
          query=""
          onQueryChange={noop}
          columns={columns}
          onColumnMove={noop}
          onColumnResize={noop}
          onColumnToggle={noop}
          onColumnAutoSize={noop}
          onColumnAutoSizeAll={noop}
          libraryGeneration={0}
          onSelectionSeconds={seconds}
        />
      </PreferencesProvider>,
    );
  });
  await settle();
  await settle();
}
const pick = async (row: number, init: MouseEventInit = {}) => {
  act(() => {
    host.querySelectorAll<HTMLElement>('[role="row"][aria-selected]')[row]?.firstElementChild
      ?.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, cancelable: true, button: 0, ...init }));
  });
  await settle();
};

beforeEach(() => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  Object.defineProperty(HTMLElement.prototype, "offsetHeight", { configurable: true, get: () => 600 });
  Object.defineProperty(HTMLElement.prototype, "offsetWidth", { configurable: true, get: () => 1200 });
  HTMLCanvasElement.prototype.getContext = (() => null) as typeof HTMLCanvasElement.prototype.getContext;
  backend = createMockBackend({ trackCount: 5, latencyMs: 0 });
  __setBackend(backend);
  seconds.mockClear();
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  __setBackend(null);
});

it("reports the time of two or more picked tracks, and of one not at all", async () => {
  const listed = await backend.fetchRows((await backend.openView(spec)).viewId, 0, 3);
  await render();
  await pick(0);
  // rekordbox counts one track picked as none: there is nothing to sum.
  expect(seconds).not.toHaveBeenCalled();
  await pick(2, { shiftKey: true });
  expect(seconds).toHaveBeenLastCalledWith(listed.reduce((sum, row) => sum + row.durationSec, 0));
  expect(listed.every((row) => row.durationSec > 0)).toBe(true);
});

it("reports no time when the backend cannot sum it", async () => {
  backend.selectionSeconds = () => Promise.reject(new Error("That list is no longer open."));
  await render();
  await pick(0);
  await pick(1, { shiftKey: true });
  expect(seconds).toHaveBeenLastCalledWith(undefined);
});
