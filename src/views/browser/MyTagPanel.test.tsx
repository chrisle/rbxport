/** @vitest-environment jsdom */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

import { __setBackend } from "@/ipc/client";
import type { Backend } from "@/ipc/types";
import { DEFAULT_PREFERENCES } from "@/lib/preferences";
import { PreferencesProvider } from "@/store/usePreferences";
import { MyTagPanel } from "./MyTagPanel";

let host: HTMLDivElement;
let root: Root;
let edits: { moveMyTag: ReturnType<typeof vi.fn>; putMyTag: ReturnType<typeof vi.fn>; renameMyTag: ReturnType<typeof vi.fn>; deleteMyTag: ReturnType<typeof vi.fn> };
let backend: Backend;

const CATEGORIES = [
  { id: "1", name: "Situation", tags: [{ id: "10", name: "Peak" }, { id: "11", name: "Warm-up" }, { id: "12", name: "Closer" }] },
  { id: "2", name: "Genre", tags: [{ id: "20", name: "House" }, { id: "21", name: "Peak" }] },
  { id: "3", name: "Empty", tags: [] },
];

beforeEach(() => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  edits = {
    moveMyTag: vi.fn().mockResolvedValue({}),
    putMyTag: vi.fn().mockResolvedValue({}),
    renameMyTag: vi.fn().mockResolvedValue(1),
    deleteMyTag: vi.fn().mockResolvedValue(1),
  };
  backend = {
    trackLookups: vi.fn().mockResolvedValue({ keys: [], genres: [], myTagCategories: CATEGORIES }),
    selectionMyTags: vi.fn().mockResolvedValue([]),
    edits,
  } as unknown as Backend;
  __setBackend(backend);
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  __setBackend(null);
});

async function mount(myTagComments: boolean, selection: string[] = ["t1", "t2"], onEdit?: (what: string, edit: (b: Backend) => Promise<unknown>) => Promise<void>) {
  const preferences = { ...DEFAULT_PREFERENCES, advanced: { ...DEFAULT_PREFERENCES.advanced, myTagComments } };
  const edit = onEdit ?? (async (_what: string, action: (b: Backend) => Promise<unknown>) => { await action(backend); });
  await act(async () => {
    root.render(
      <PreferencesProvider value={{ preferences, update: vi.fn(), reset: vi.fn() }}>
        <MyTagPanel selection={selection} readOnly={false} libraryReady libraryGeneration={0} onEdit={edit} />
      </PreferencesProvider>,
    );
    for (let i = 0; i < 6; i++) await Promise.resolve();
  });
}

it("does not reuse the previous selection's ticks while the next selection loads", async () => {
  let finish: ((tags: string[]) => void) | undefined;
  vi.spyOn(backend, "selectionMyTags")
    .mockResolvedValueOnce(["10"])
    .mockImplementationOnce(() => new Promise((resolve) => { finish = resolve; }));
  await mount(false, ["t1"]);
  const peak = host.querySelector<HTMLButtonElement>('button[role="checkbox"][aria-label="Peak"]');
  expect(peak?.getAttribute("aria-checked")).toBe("true");
  await mount(false, ["t1", "t2"]);
  expect(peak?.disabled).toBe(true);
  expect(peak?.getAttribute("aria-checked")).toBe("false");
  await act(async () => { finish?.([]); await Promise.resolve(); });
  expect(peak?.disabled).toBe(false);
  await tick("Peak");
  expect(edits.putMyTag).toHaveBeenCalledWith(["t1", "t2"], "10", true, false);
});

it("restores confirmed ticks after a refused bulk edit", async () => {
  const lookup = vi.spyOn(backend, "selectionMyTags").mockResolvedValue(["10"]);
  edits.putMyTag.mockRejectedValueOnce(new Error("library held"));
  await mount(false, ["t1", "t2"], async (_what, edit) => { try { await edit(backend); } catch { /* App reports the refusal. */ } });
  await tick("Peak");
  const peak = host.querySelector<HTMLButtonElement>('button[role="checkbox"][aria-label="Peak"]');
  expect(peak?.getAttribute("aria-checked")).toBe("true");
  expect(peak?.disabled).toBe(false);
  expect(lookup).toHaveBeenCalledTimes(2);
});

async function tick(name: string) {
  const box = host.querySelector<HTMLButtonElement>(`button[role="checkbox"][aria-label="${name}"]`);
  if (!box) throw new Error(`no box for ${name}`);
  await act(async () => { box.click(); await Promise.resolve(); });
}

async function rename(from: string, to: string) {
  const row = [...host.querySelectorAll<HTMLElement>('[role="listitem"]')].find((r) => r.textContent === from);
  if (!row) throw new Error(`no row ${from}`);
  await act(async () => { row.click(); await Promise.resolve(); });
  const input = host.querySelector<HTMLInputElement>('input[aria-label="Name"]');
  if (!input) throw new Error("no name box");
  input.value = to;
  await act(async () => { input.blur(); await Promise.resolve(); });
}

it("rewrites the selection's comments with a tick, a rename and a delete when the setting is on (#605)", async () => {
  await mount(true);
  await tick("Peak");
  expect(edits.putMyTag).toHaveBeenCalledWith(["t1", "t2"], "10", true, true);

  await rename("Warm-up", "Opener");
  expect(edits.renameMyTag).toHaveBeenCalledWith("11", "Opener", ["t1", "t2"]);

  const row = [...host.querySelectorAll<HTMLElement>('[role="listitem"]')].find((r) => r.textContent === "Peak");
  await act(async () => {
    row?.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, clientX: 5, clientY: 5 }));
    await Promise.resolve();
  });
  const del = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((item) => item.textContent?.includes("Delete"));
  if (!del) throw new Error("no Delete entry");
  await act(async () => { del.click(); await Promise.resolve(); });
  expect(edits.deleteMyTag).toHaveBeenCalledWith("10", ["t1", "t2"]);
});

it("leaves comments alone when the setting is off", async () => {
  await mount(false);
  await tick("Peak");
  expect(edits.putMyTag).toHaveBeenCalledWith(["t1", "t2"], "10", true, false);
  await rename("Warm-up", "Opener");
  expect(edits.renameMyTag).toHaveBeenCalledWith("11", "Opener", undefined);
});

/** A drag over `row` with the pointer on its upper or lower half. */
function dragOver(row: HTMLElement, lower: boolean) {
  row.getBoundingClientRect = () => ({ top: 100, height: 20, bottom: 120, left: 0, right: 50, width: 50, x: 0, y: 100, toJSON: () => ({}) });
  const event = new Event("dragover", { bubbles: true, cancelable: true }) as Event & { clientY: number; dataTransfer: object };
  event.clientY = lower ? 115 : 105;
  event.dataTransfer = {};
  act(() => { row.dispatchEvent(event); });
  return event;
}

function dragEvent(type: string, row: HTMLElement) {
  const event = new Event(type, { bubbles: true, cancelable: true }) as Event & { dataTransfer: object };
  event.dataTransfer = { setData: vi.fn(), effectAllowed: "", dropEffect: "" };
  act(() => { row.dispatchEvent(event); });
  return event;
}

function rowOf(name: string, index = 0): HTMLElement {
  const rows = [...host.querySelectorAll<HTMLElement>('[role="listitem"]')].filter((r) => r.textContent === name);
  const row = rows[index];
  if (!row) throw new Error(`no row ${name}`);
  return row;
}

it("drags a tag down its category, to the place under the lower half of the row it is dropped on (#1053)", async () => {
  await mount(false);
  dragEvent("dragstart", rowOf("Peak"));
  const over = dragOver(rowOf("Closer"), true);
  expect(over.defaultPrevented).toBe(true);
  expect(rowOf("Closer").getAttribute("data-drop")).toBe("after");
  await act(async () => { dragEvent("drop", rowOf("Closer")); await Promise.resolve(); });
  expect(edits.moveMyTag).toHaveBeenCalledWith("10", "1", 2);
});

it("drags a tag up its category: the upper half puts it before the row (#1053)", async () => {
  await mount(false);
  dragEvent("dragstart", rowOf("Closer"));
  dragOver(rowOf("Peak"), false);
  expect(rowOf("Peak").getAttribute("data-drop")).toBe("before");
  await act(async () => { dragEvent("drop", rowOf("Peak")); await Promise.resolve(); });
  expect(edits.moveMyTag).toHaveBeenCalledWith("12", "1", 0);
});

it("drags a tag into another category, onto a row or onto a heading, and into an empty one (#1053)", async () => {
  await mount(false);
  dragEvent("dragstart", rowOf("Warm-up"));
  dragOver(rowOf("House"), true);
  await act(async () => { dragEvent("drop", rowOf("House")); await Promise.resolve(); });
  expect(edits.moveMyTag).toHaveBeenLastCalledWith("11", "2", 1);

  dragEvent("dragstart", rowOf("Closer"));
  dragOver(rowOf("Genre"), true);
  expect(rowOf("Genre").getAttribute("data-drop")).toBe("into");
  await act(async () => { dragEvent("drop", rowOf("Genre")); await Promise.resolve(); });
  expect(edits.moveMyTag).toHaveBeenLastCalledWith("12", "2", 0);

  dragEvent("dragstart", rowOf("Closer"));
  dragOver(rowOf("Empty"), true);
  await act(async () => { dragEvent("drop", rowOf("Empty")); await Promise.resolve(); });
  expect(edits.moveMyTag).toHaveBeenLastCalledWith("12", "3", 0);
});

it("does not accept a drop that moves nothing or that the library would refuse (#1053)", async () => {
  await mount(false);
  // Onto itself, and to the place it already holds.
  dragEvent("dragstart", rowOf("Warm-up"));
  expect(dragOver(rowOf("Warm-up"), true).defaultPrevented).toBe(false);
  expect(dragOver(rowOf("Closer"), false).defaultPrevented).toBe(false);
  await act(async () => { dragEvent("drop", rowOf("Closer")); await Promise.resolve(); });
  // Into a category that already has a tag of that name (Peak is in Genre).
  dragEvent("dragstart", rowOf("Peak", 0));
  expect(dragOver(rowOf("House"), true).defaultPrevented).toBe(false);
  await act(async () => { dragEvent("drop", rowOf("House")); await Promise.resolve(); });
  expect(edits.moveMyTag).not.toHaveBeenCalled();
});

it("does not drag when the library is read-only or the name is being edited (#1053)", async () => {
  const preferences = { ...DEFAULT_PREFERENCES };
  await act(async () => {
    root.render(
      <PreferencesProvider value={{ preferences, update: vi.fn(), reset: vi.fn() }}>
        <MyTagPanel selection={["t1"]} readOnly libraryReady libraryGeneration={0} onEdit={async () => {}} />
      </PreferencesProvider>,
    );
    for (let i = 0; i < 6; i++) await Promise.resolve();
  });
  expect(rowOf("Peak").getAttribute("draggable")).toBe("false");
  expect(dragEvent("dragstart", rowOf("Peak")).defaultPrevented).toBe(true);
  dragOver(rowOf("Closer"), true);
  await act(async () => { dragEvent("drop", rowOf("Closer")); await Promise.resolve(); });
  expect(edits.moveMyTag).not.toHaveBeenCalled();
});

it("a category heading is not draggable (#1053)", async () => {
  await mount(false);
  expect(rowOf("Genre").getAttribute("draggable")).toBeNull();
});
