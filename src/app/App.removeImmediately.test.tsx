// @vitest-environment jsdom
/**
 * #1054: rekordbox's removal alert ends "Press Command + Delete to remove
 * immediately". The modifier held with Delete (TrackTable passes
 * `immediate`) skips the question for a playlist, a history and the Tag List;
 * without it the question is asked and says so; the Collection always asks,
 * its removal being permanent. [OBS] static analysis of rekordbox's
 * `deleteKeyPressed`; [UNKNOWN] the main list's handler and the Windows
 * modifier ([ASSUME] Ctrl). No physical or rekordbox-live check.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi, type MockInstance } from "vitest";
import { createMockBackend } from "@/ipc/backend-mock";
import type { Backend, TreeNode } from "@/ipc/types";
import { PREFERENCES_KEY } from "@/lib/preferences";
import { App } from "./App";

type Remove = (ids: readonly string[], immediate?: boolean) => Promise<boolean>;
const held = vi.hoisted(() => ({
  backend: null as Backend | null,
  select: null as ((node: TreeNode) => void) | null,
  nodes: [] as TreeNode[],
  table: null as null | {
    onRemoveFromPlaylist?: Remove;
    onRemoveFromHistory?: Remove;
    onRemoveFromTagList?: Remove;
    onRemoveFromCollection?: Remove;
  },
}));
vi.mock("@/ipc/client", async (importOriginal) => {
  const original = await importOriginal<typeof import("@/ipc/client")>();
  const { createMockBackend } = await import("@/ipc/backend-mock");
  held.backend = createMockBackend({ trackCount: 3 });
  return { ...original, getBackend: () => Promise.resolve(held.backend) };
});
vi.mock("@/views/tree/TreeView", () => ({
  TreeView: (props: { nodes: TreeNode[]; onSelect: (node: TreeNode) => void }) => {
    held.select = props.onSelect;
    held.nodes = props.nodes;
    return null;
  },
}));
vi.mock("@/views/player/Player", () => ({ Player: () => null }));
vi.mock("@/views/browser/TrackTable", () => ({
  TrackTable: (props: NonNullable<typeof held.table>) => {
    held.table = props;
    return null;
  },
}));
vi.mock("@/views/statusbar/StatusBar", () => ({ StatusBar: () => null }));

let host: HTMLDivElement;
let root: Root;
let backend: Backend;
let confirm: MockInstance<Backend["confirm"]>;
const idle = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 30)); });

beforeEach(async () => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  vi.stubGlobal("ResizeObserver", class { observe() {} unobserve() {} disconnect() {} });
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
  localStorage.setItem(PREFERENCES_KEY, JSON.stringify({ advanced: { protectLibrary: false } }));
  backend = createMockBackend({ trackCount: 3, writable: true });
  held.backend = backend;
  held.table = null;
  await backend.edits.createPlaylist("Fixture list", "root");
  confirm = vi.spyOn(backend, "confirm").mockResolvedValue(true);
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
  await act(async () => { root.render(<App />); await new Promise((resolve) => setTimeout(resolve, 50)); });
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  localStorage.clear();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

const open = async (node: TreeNode) => {
  act(() => { held.select?.(node); });
  await idle();
};
const sources = {
  playlist: async () => {
    const node = (await backend.playlistTree()).find((n) => n.name === "Fixture list")!;
    const spy = vi.spyOn(backend.edits, "removeTracksFromPlaylist");
    return { node, remove: () => held.table!.onRemoveFromPlaylist!, spy, ask: "from the playlist?" };
  },
  history: () => {
    const node = held.nodes.find((n) => n.id === "hist-2026-09-04")!;
    const spy = vi.spyOn(backend.edits, "removeFromHistory");
    return Promise.resolve({ node, remove: () => held.table!.onRemoveFromHistory!, spy, ask: "remove the selected tracks?" });
  },
  tagList: () => {
    const node: TreeNode = { id: "tag-list", name: "Tag List", kind: "tagList", depth: 0 };
    const spy = vi.spyOn(backend.edits, "removeFromTagList");
    return Promise.resolve({ node, remove: () => held.table!.onRemoveFromTagList!, spy, ask: "from the Tag List?" });
  },
};

describe.each(Object.entries(sources))("Delete in a %s", (_name, make) => {
  it("removes at once with the modifier, and does not ask", async () => {
    const { node, remove, spy } = await make();
    await open(node);
    await act(async () => { expect(await remove()(["t1"], true)).toBe(true); });
    expect(confirm).not.toHaveBeenCalled();
    expect(spy).toHaveBeenCalledTimes(1);
  });

  it("asks without it, naming the modifier, and removes nothing when declined", async () => {
    const { node, remove, spy, ask } = await make();
    await open(node);
    confirm.mockResolvedValueOnce(false);
    await act(async () => { expect(await remove()(["t1"])).toBe(false); });
    expect(confirm).toHaveBeenCalledTimes(1);
    const message = confirm.mock.calls[0]![0];
    expect(message).toContain(ask);
    expect(message).toMatch(/\nPress (Command|Ctrl) \+ Delete to remove immediately$/);
    expect(spy).not.toHaveBeenCalled();
    await act(async () => { expect(await remove()(["t1"], false)).toBe(true); });
    expect(spy).toHaveBeenCalledTimes(1);
  });
});

it("Remove from Collection is not given the modifier path by App: its handler takes ids only", async () => {
  const collection = held.nodes.find((n) => n.kind === "collection");
  expect(collection).toBeDefined();
  await open(collection!);
  expect(held.table?.onRemoveFromCollection).toBeDefined();
  expect(held.table!.onRemoveFromCollection!.length).toBeLessThanOrEqual(1);
});
