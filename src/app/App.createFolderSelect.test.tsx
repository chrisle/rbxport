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

async function mount() {
  const backend = createMockBackend({ trackCount: 1, writable: true });
  held.backend = backend;
  await backend.edits.createPlaylist("Anchor", "root");
  const nodes = await backend.playlistTree();
  const anchor = nodes.find(n => n.name === "Anchor")!;
  localStorage.setItem("rbl.session", JSON.stringify({ ...DEFAULT_SESSION, selectedNodeId: anchor.id, tree: nodes }));
  await act(async () => { root.render(<App />); await new Promise(resolve => setTimeout(resolve, 50)); });
  await settle();
  return { backend };
}
const row = (name: string) => [...host.querySelectorAll<HTMLElement>('nav[data-browser-side="main"] [role="treeitem"]')]
  .find(n => n.textContent?.includes(name));

const rename = () => host.querySelector<HTMLInputElement>("input[aria-label='Rename New folder']");

it("Create New Folder selects the folder it made and opens its name for typing", async () => {
  const { backend } = await mount();
  const writes = vi.spyOn(backend.edits, "renamePlaylist");
  await vi.waitFor(() => expect(row("Anchor")).toBeDefined());
  act(() => { expect(runCommand("createFolder", { scope: "main" })).toBe(true); }); await settle();
  await vi.waitFor(async () => { await settle(); expect(rename()).not.toBeNull(); });
  expect(rename()?.closest("[role=treeitem]")?.getAttribute("aria-selected")).toBe("true");
  expect(row("Anchor")?.getAttribute("aria-selected")).not.toBe("true");
  expect(writes).not.toHaveBeenCalled();
});

it("leaves the selection alone when the user acts before the folder is saved", async () => {
  const { backend } = await mount();
  await vi.waitFor(() => expect(row("Anchor")).toBeDefined());
  const create = backend.edits.createFolder.bind(backend.edits);
  let release: () => void = () => {};
  const gate = new Promise<void>(resolve => { release = resolve; });
  vi.spyOn(backend.edits, "createFolder").mockImplementation(async (...args) => { await gate; return create(...args); });
  act(() => { runCommand("createFolder", { scope: "main" }); });
  act(() => { window.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowUp" })); });
  release();
  await vi.waitFor(async () => { await settle(); expect(row("New folder")).toBeDefined(); });
  expect(row("New folder")?.getAttribute("aria-selected")).not.toBe("true");
  expect(rename()).toBeNull();
});
