// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { createMockBackend } from "@/ipc/backend-mock";
import type { Backend } from "@/ipc/types";
import { runCommand } from "@/lib/commands";
import { DEFAULT_SESSION } from "@/lib/session";
import { App } from "./App";

const held = vi.hoisted(() => ({ backend: null as Backend | null }));
vi.mock("@/ipc/client", async importOriginal => {
  const original = await importOriginal<typeof import("@/ipc/client")>();
  const { createMockBackend } = await import("@/ipc/backend-mock");
  held.backend = createMockBackend({ trackCount: 1 });
  return { ...original, getBackend: () => Promise.resolve(held.backend) };
});
vi.mock("@/views/player/Player", () => ({ Player: () => null }));
vi.mock("@/views/browser/TrackTable", () => ({ TrackTable: () => null }));
vi.mock("@/views/statusbar/StatusBar", () => ({ StatusBar: () => null }));

let host: HTMLDivElement;
let root: Root;
beforeEach(() => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  vi.stubGlobal("ResizeObserver", class { observe() {} unobserve() {} disconnect() {} });
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
  localStorage.setItem("rbl.preferences", JSON.stringify({ advanced: { protectLibrary: false }, analysis: { auto: false } }));
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  localStorage.clear();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});
const settle = () => act(async () => { await new Promise(resolve => setTimeout(resolve, 40)); });

async function mount(subOpen = false, setup?: (b: Backend) => Promise<unknown>) {
  const backend = createMockBackend({ trackCount: 1, writable: true });
  held.backend = backend;
  await backend.edits.createPlaylist("Anchor", "root");
  await setup?.(backend);
  const nodes = await backend.playlistTree();
  const anchor = nodes.find(n => n.name === "Anchor")!;
  localStorage.setItem("rbl.session", JSON.stringify({ ...DEFAULT_SESSION, selectedNodeId: anchor.id, tree: nodes, subOpen }));
  await act(async () => { root.render(<App />); await new Promise(resolve => setTimeout(resolve, 50)); });
  await settle();
  return { backend };
}
const rowIn = (side: "main" | "sub", name: string) =>
  [...host.querySelectorAll<HTMLElement>(`nav[data-browser-side="${side}"] [role="treeitem"]`)]
    .find(n => n.textContent?.includes(name));
const row = (name: string) => rowIn("main", name);
const dialog = () => host.querySelector<HTMLElement>('[data-smart-editor]');
const nameField = () => dialog()?.querySelector<HTMLInputElement>('[aria-label="List name"]');
const button = (text: string) => [...(dialog()?.querySelectorAll("button") ?? [])].find(b => b.textContent?.trim() === text);
const rename = () => host.querySelector<HTMLInputElement>("input[aria-label^='Rename']");
const type = (name: string) => {
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set?.call(nameField(), name);
  act(() => { nameField()?.dispatchEvent(new Event("input", { bubbles: true })); });
  fill();
};
const fill = () => {
  const value = dialog()?.querySelector<HTMLInputElement>('[aria-label="Condition 1"] [aria-label="Value"]');
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set?.call(value, "x");
  act(() => { value?.dispatchEvent(new Event("input", { bubbles: true })); });
};
const saveDialog = async () => {
  act(() => { button("OK")?.dispatchEvent(new MouseEvent("click", { bubbles: true })); });
  await settle();
};
const selected = (side: "main" | "sub", name: string) =>
  rowIn(side, name)?.getAttribute("aria-selected") === "true";

it("a confirmed Create New Intelligent Playlist selects the made node, with no rename", async () => {
  const { backend } = await mount();
  const renames = vi.spyOn(backend.edits, "renamePlaylist");
  await vi.waitFor(() => expect(row("Anchor")).toBeDefined());
  act(() => { expect(runCommand("createIntelligentPlaylist", { scope: "main" })).toBe(true); }); await settle();
  await vi.waitFor(() => expect(dialog()).not.toBeNull());
  type("Fresh Smart");
  // Typing and clicking inside the dialog answers the command; it is not moving on.
  act(() => { nameField()?.dispatchEvent(new KeyboardEvent("keydown", { key: "a", bubbles: true })); });
  act(() => { dialog()?.dispatchEvent(new MouseEvent("mousedown", { bubbles: true })); });
  await saveDialog();
  await vi.waitFor(async () => { await settle(); expect(row("Fresh Smart")).toBeDefined(); });
  expect(row("Fresh Smart")?.dataset.kind).toBe("smartPlaylist");
  expect(selected("main", "Fresh Smart")).toBe(true);
  expect(selected("main", "Anchor")).toBe(false);
  expect(rename()).toBeNull();
  expect(renames).not.toHaveBeenCalled();
});

it("selects the made node, not a same-name node elsewhere", async () => {
  const { backend } = await mount(false, b => b.edits.createPlaylist("Twin", "root"));
  await vi.waitFor(() => expect(row("Anchor")).toBeDefined());
  act(() => { runCommand("createIntelligentPlaylist", { scope: "main" }); }); await settle();
  type("Twin");
  await saveDialog();
  const smart = await vi.waitFor(async () => {
    await settle();
    const found = (await backend.playlistTree()).find(n => n.kind === "smartPlaylist" && n.name === "Twin");
    expect(found).toBeDefined();
    return found!;
  });
  await vi.waitFor(() => expect(selected("main", "Twin") || true).toBe(true));
  const rows = [...host.querySelectorAll<HTMLElement>('nav[data-browser-side="main"] [role="treeitem"]')]
    .filter(n => n.textContent?.includes("Twin"));
  expect(rows).toHaveLength(2);
  const picked = rows.filter(n => n.getAttribute("aria-selected") === "true");
  expect(picked).toHaveLength(1);
  expect(picked[0]?.dataset.kind).toBe("smartPlaylist");
  expect(smart.name).toBe("Twin");
});

it("cancelling the dialog selects nothing and writes nothing", async () => {
  const { backend } = await mount();
  const write = vi.spyOn(backend.edits, "createSmartPlaylist");
  await vi.waitFor(() => expect(row("Anchor")).toBeDefined());
  act(() => { runCommand("createIntelligentPlaylist", { scope: "main" }); }); await settle();
  type("Never");
  act(() => { button("Cancel")?.dispatchEvent(new MouseEvent("click", { bubbles: true })); });
  await settle();
  expect(dialog()).toBeNull();
  expect(write).not.toHaveBeenCalled();
  expect(row("Never")).toBeUndefined();
  expect(selected("main", "Anchor")).toBe(true);
});

it("a failed write selects nothing", async () => {
  const { backend } = await mount();
  vi.spyOn(backend.edits, "createSmartPlaylist").mockRejectedValue(new Error("refused"));
  await vi.waitFor(() => expect(row("Anchor")).toBeDefined());
  act(() => { runCommand("createIntelligentPlaylist", { scope: "main" }); }); await settle();
  type("Nope");
  await saveDialog();
  await settle();
  expect(row("Nope")).toBeUndefined();
  expect(selected("main", "Anchor")).toBe(true);
});

it("the sub-browser's command selects in the sub tree and leaves the main selection", async () => {
  await mount(true);
  await vi.waitFor(async () => { await settle(); expect(host.querySelector('nav[data-browser-side="sub"]')).not.toBeNull(); });
  await vi.waitFor(() => expect(rowIn("sub", "Anchor")).toBeDefined());
  await act(async () => { rowIn("sub", "Anchor")?.dispatchEvent(new MouseEvent("mousedown", { bubbles: true })); await Promise.resolve(); });
  act(() => { expect(runCommand("createIntelligentPlaylist", { scope: "sub" })).toBe(true); }); await settle();
  type("Sub Smart");
  await saveDialog();
  await vi.waitFor(async () => { await settle(); expect(rowIn("sub", "Sub Smart")).toBeDefined(); });
  expect(selected("sub", "Sub Smart")).toBe(true);
  expect(selected("main", "Sub Smart")).toBe(false);
  expect(selected("main", "Anchor")).toBe(true);
});

it("leaves the selection alone when the user moves on before the save lands", async () => {
  const { backend } = await mount();
  await vi.waitFor(() => expect(row("Anchor")).toBeDefined());
  const create = backend.edits.createSmartPlaylist.bind(backend.edits);
  let release: () => void = () => {};
  const gate = new Promise<void>(resolve => { release = resolve; });
  vi.spyOn(backend.edits, "createSmartPlaylist").mockImplementation(async (...args) => { await gate; return create(...args); });
  act(() => { runCommand("createIntelligentPlaylist", { scope: "main" }); }); await settle();
  type("Late");
  await saveDialog();
  act(() => { window.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowUp" })); });
  release();
  await vi.waitFor(async () => { await settle(); expect(row("Late")).toBeDefined(); });
  expect(selected("main", "Late")).toBe(false);
});

it("editing an intelligent playlist does not change the selection", async () => {
  const { backend } = await mount(false, b => b.edits.createSmartPlaylist("Existing", "root", { logic: "all", conditions: [] }));
  await vi.waitFor(async () => { await settle(); expect(row("Anchor")).toBeDefined(); });
  const smart = (await backend.playlistTree()).find(n => n.kind === "smartPlaylist")!;
  const set = vi.spyOn(backend.edits, "setSmartRule");
  act(() => {
    row("Existing")?.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX: 5, clientY: 5 }));
  });
  const item = [...document.querySelectorAll<HTMLElement>("[role=menuitem]")].find(n => n.textContent?.includes("Edit"));
  expect(smart.kind).toBe("smartPlaylist");
  if (!item) throw new Error("no edit item");
  act(() => { item.click(); });
  await vi.waitFor(async () => { await settle(); expect(dialog()).not.toBeNull(); });
  const before = selected("main", "Anchor");
  fill();
  await saveDialog();
  await settle();
  expect(set).toHaveBeenCalled();
  expect(selected("main", "Anchor")).toBe(before);
  expect(selected("main", "Existing")).toBe(false);
  expect(rename()).toBeNull();
});
