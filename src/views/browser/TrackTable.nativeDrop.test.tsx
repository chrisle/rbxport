/** @vitest-environment jsdom */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { __setBackend } from "@/ipc/client";
import { createMockBackend } from "@/ipc/backend-mock";
import { defaultLayout, resolve } from "@/lib/columns";
import { TrackTable, type TrackDrag } from "./TrackTable";

const native = vi.hoisted(() => ({ calls: [] as string[][], finish: (): void => {}, fail: (_: Error): void => {} }));
vi.mock("@/ipc/client", async importOriginal => {
  const original = await importOriginal<typeof import("@/ipc/client")>();
  return {
    ...original,
    nativeTrackDragging: () => true,
    dragTracksToDesktop: (ids: readonly string[]) => new Promise<void>((done, fail) => { native.calls.push([...ids]); native.finish = done; native.fail = fail; }),
  };
});

let host: HTMLDivElement;
let root: Root;
const noop = () => {};
const columns = resolve(defaultLayout());
const settle = () => act(async () => { await new Promise(resolve => setTimeout(resolve, 15)); });
beforeEach(() => {
  native.calls.length = 0;
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  Object.defineProperty(HTMLElement.prototype, "offsetHeight", { configurable: true, get: () => 600 });
  Object.defineProperty(HTMLElement.prototype, "offsetWidth", { configurable: true, get: () => 1200 });
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
  host = document.createElement("div"); document.body.append(host); root = createRoot(host);
});
afterEach(() => { vi.useRealTimers(); act(() => root.unmount()); host.remove(); __setBackend(null); vi.restoreAllMocks(); });

async function beginNativeDrag(): Promise<() => TrackDrag | null> {
  __setBackend(createMockBackend({ trackCount: 20, writable: true, latencyMs: 0 }));
  let payload: TrackDrag | null = null;
  act(() => root.render(<TrackTable
    spec={{ source: { kind: "collection" }, sort: "title", descending: false, query: "" }}
    onSortChange={noop} title="Collection" query="" onQueryChange={noop} columns={columns}
    onColumnMove={noop} onColumnResize={noop} onColumnToggle={noop} onColumnAutoSize={noop} onColumnAutoSizeAll={noop}
    onDragTracks={drag => { payload = drag; }} />));
  await settle(); await settle();
  const row = host.querySelector('[role="row"][aria-selected]');
  if (!row) throw new Error("fixture row missing");
  const pointer = (type: string, x: number, y: number) =>
    new MouseEvent(type, { bubbles: true, cancelable: true, button: 0, clientX: x, clientY: y });
  act(() => { row.dispatchEvent(pointer("pointerdown", 10, 10)); });
  act(() => { window.dispatchEvent(pointer("pointermove", 40, 40)); });
  expect(payload).not.toBeNull();
  return () => payload;
}

it("keeps the track payload for a WKWebView drop that arrives well after AppKit finished", async () => {
  const payload = await beginNativeDrag();
  act(() => { native.finish(); });
  await act(async () => { await new Promise(resolve => setTimeout(resolve, 600)); });
  // The DOM drop of the same gesture is only now dispatched into the page.
  expect(payload()).not.toBeNull();
  act(() => { window.dispatchEvent(new Event("drop", { bubbles: true })); });
  await act(async () => { await new Promise(resolve => setTimeout(resolve, 20)); });
  expect(payload()).toBeNull();
});

it("still retires a native drag that was cancelled and never produced a drop", async () => {
  const payload = await beginNativeDrag();
  act(() => { native.fail(new Error("cancelled")); });
  await act(async () => { await new Promise(resolve => setTimeout(resolve, 2300)); });
  expect(payload()).toBeNull();
});

it("keeps the payload when the source row's dragend lands inside the grace, before the delayed drop", async () => {
  const payload = await beginNativeDrag();
  const row = host.querySelector('[role="row"][aria-selected]');
  if (!row) throw new Error("fixture row missing");
  act(() => { native.finish(); });
  await act(async () => { await new Promise(resolve => setTimeout(resolve, 100)); });
  act(() => { row.dispatchEvent(new Event("dragend", { bubbles: true })); });
  await act(async () => { await new Promise(resolve => setTimeout(resolve, 100)); });
  expect(payload()).not.toBeNull();
  act(() => { window.dispatchEvent(new Event("drop", { bubbles: true })); });
  await act(async () => { await new Promise(resolve => setTimeout(resolve, 20)); });
  expect(payload()).toBeNull();
});

it("still retires after a dragend inside the grace when no drop ever comes", async () => {
  const payload = await beginNativeDrag();
  const row = host.querySelector('[role="row"][aria-selected]');
  if (!row) throw new Error("fixture row missing");
  act(() => { native.finish(); });
  act(() => { row.dispatchEvent(new Event("dragend", { bubbles: true })); });
  expect(payload()).not.toBeNull();
  await act(async () => { await new Promise(resolve => setTimeout(resolve, 2300)); });
  expect(payload()).toBeNull();
});

it("hands the native drag exactly one id list, in the same task as the 5px threshold crossing", async () => {
  const payload = await beginNativeDrag();
  expect(native.calls).toHaveLength(1);
  expect(native.calls[0]).toEqual(payload()?.ids);
  expect(new Set(native.calls[0]).size).toBe(native.calls[0]?.length);
  const row = host.querySelector('[role="row"][aria-selected]');
  // More pointer travel in the same press must not start a second session.
  act(() => { window.dispatchEvent(new MouseEvent("pointermove", { bubbles: true, clientX: 90, clientY: 90 })); });
  expect(native.calls).toHaveLength(1);
  expect(row).not.toBeNull();
});

it("refuses any HTML5 drag a row's contents begin, so only the native source exists", async () => {
  await beginNativeDrag();
  const row = host.querySelector('[role="row"][aria-selected]');
  if (!row) throw new Error("fixture row missing");
  const inner = document.createElement("img");
  row.append(inner);
  const event = new Event("dragstart", { bubbles: true, cancelable: true });
  act(() => { inner.dispatchEvent(event); });
  expect(event.defaultPrevented).toBe(true);
  const outside = new Event("dragstart", { bubbles: true, cancelable: true });
  act(() => { host.dispatchEvent(outside); });
  expect(outside.defaultPrevented).toBe(false);
});
