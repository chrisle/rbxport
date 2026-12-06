/** @vitest-environment jsdom */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { TreeNode } from "@/ipc/types";
import { assignSlot, DEFAULT_PALETTE, setBank, toggleSlotList } from "@/lib/palette";
import { PlaylistPalette, type PlaylistPaletteProps } from "./PlaylistPalette";

const seen = vi.hoisted(() => ({ table: [] as Record<string, unknown>[] }));
vi.mock("@/views/browser/TrackTable", () => ({
  TrackTable: (props: Record<string, unknown>) => { seen.table.push(props); return <div data-testid="list" data-title={String(props.title)} />; },
}));
vi.mock("@/store/useColumns", () => ({
  useColumns: () => ({ columns: [], move: vi.fn(), resize: vi.fn(), toggle: vi.fn(), autoSize: vi.fn(), autoSizeEvery: vi.fn() }),
}));
vi.mock("@/store/usePreferences", () => ({
  usePreferences: () => ({ view: { keyDisplay: "classic", keySort: "classic" } }),
}));
vi.mock("@/i18n", () => ({ useTranslation: () => (text: string) => text }));
vi.mock("@/views/tree/TreeView", () => ({ TREE_NODE_DRAG: "application/x-rbx-tree-node" }));

const nodes: TreeNode[] = [
  { id: "folder", name: "Folder", kind: "folder", depth: 0 },
  { id: "a", name: "Warm up", kind: "playlist", depth: 1 },
  { id: "b", name: "Peak", kind: "playlist", depth: 1 },
  { id: "c", name: "Smart", kind: "smartPlaylist", depth: 1 },
] as TreeNode[];

let host: HTMLDivElement;
let root: Root;
beforeEach(() => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  seen.table.length = 0;
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});
afterEach(() => { act(() => root.unmount()); host.remove(); });

const list = {
  readOnly: false, onDropTracks: vi.fn(), onRemoveTracksFromPlaylist: vi.fn(() => Promise.resolve(true)),
  onReorderPlaylist: vi.fn(),
} as unknown as PlaylistPaletteProps["list"];

function render(state = DEFAULT_PALETTE, extra: Partial<PlaylistPaletteProps> = {}) {
  const handlers = { onAssign: vi.fn(), onClear: vi.fn(), onToggleList: vi.fn(), onBank: vi.fn() };
  act(() => {
    root.render(<PlaylistPalette nodes={nodes} libraryGeneration={0} state={state} list={list} row={2} {...handlers} {...extra} />);
  });
  return handlers;
}

function dropOn(slot: Element, id: string) {
  const data: Record<string, string> = { "application/x-rbx-tree-node": id };
  const make = (type: string) => {
    const e = new Event(type, { bubbles: true, cancelable: true });
    Object.assign(e, { dataTransfer: { types: Object.keys(data), getData: (k: string) => data[k] ?? "", dropEffect: "" } });
    return e;
  };
  act(() => { slot.dispatchEvent(make("dragover")); slot.dispatchEvent(make("drop")); });
}

describe("PlaylistPalette", () => {
  it("shows four slots and a track list only for assigned playlists", () => {
    render(assignSlot(assignSlot(DEFAULT_PALETTE, 0, 0, "a"), 0, 2, "c"));
    expect(host.querySelectorAll("[data-slot]")).toHaveLength(4);
    expect([...host.querySelectorAll("[data-testid=list]")].map((e) => e.getAttribute("data-title"))).toEqual(["Warm up", "Smart"]);
  });

  it("assigns a dropped playlist to that slot, and ignores folders and track drags", () => {
    const h = render();
    const slot = host.querySelector('[data-slot="1"]')!;
    dropOn(slot, "b");
    expect(h.onAssign).toHaveBeenCalledWith(1, "b");
    dropOn(slot, "folder");
    dropOn(slot, "missing");
    expect(h.onAssign).toHaveBeenCalledTimes(1);
  });

  it("replaces the prior assignment through the chooser too", () => {
    const h = render(assignSlot(DEFAULT_PALETTE, 0, 0, "a"));
    const select = host.querySelector<HTMLSelectElement>('select[aria-label^="Playlist Palette slot 1"]')!;
    expect([...select.options].map((o) => o.value)).toEqual(["", "a", "b", "c"]);
    act(() => { select.value = "b"; select.dispatchEvent(new Event("change", { bubbles: true })); });
    expect(h.onAssign).toHaveBeenCalledWith(0, "b");
  });

  it("hides and shows a slot's track list", () => {
    const h = render(toggleSlotList(assignSlot(DEFAULT_PALETTE, 0, 0, "a"), 0, 0));
    expect(host.querySelectorAll("[data-testid=list]")).toHaveLength(0);
    act(() => host.querySelector<HTMLButtonElement>('button[aria-label$="Show track list"]')!.click());
    expect(h.onToggleList).toHaveBeenCalledWith(0);
    expect(host.querySelector('[data-slot="0"]')!.textContent).toContain("Warm up");
  });

  it("clears an assigned slot and disables clearing an empty one", () => {
    const h = render(assignSlot(DEFAULT_PALETTE, 0, 3, "a"));
    const clears = [...host.querySelectorAll<HTMLButtonElement>('button[aria-label$="Remove from Palette"]')];
    expect(clears.map((b) => b.disabled)).toEqual([true, true, true, false]);
    act(() => clears[3]!.click());
    expect(h.onClear).toHaveBeenCalledWith(3);
  });

  it("switches banks and shows each bank's own slots", () => {
    const state = setBank(assignSlot(assignSlot(DEFAULT_PALETTE, 0, 0, "a"), 1, 0, "b"), 1);
    const h = render(state);
    expect(host.querySelector('[data-testid=list]')!.getAttribute("data-title")).toBe("Peak");
    const buttons = [...host.querySelectorAll<HTMLButtonElement>('button[aria-label^="Palette bank"]')];
    expect(buttons.map((b) => b.getAttribute("aria-pressed"))).toEqual(["false", "true", "false"]);
    act(() => buttons[0]!.click());
    expect(h.onBank).toHaveBeenCalledWith(0);
  });

  it("hands each list the existing safe playlist operations and no writes of its own", () => {
    render(assignSlot(assignSlot(DEFAULT_PALETTE, 0, 0, "a"), 0, 1, "c"));
    const [plain, smart] = seen.table.slice(-2) as Record<string, ((...args: unknown[]) => unknown) | undefined>[];
    expect(plain!.onDropTracks).toBe(list.onDropTracks);
    expect(plain!.onRenumber).toBeTypeOf("function");
    expect(smart!.onDropTracks).toBeUndefined();
    expect(smart!.onRenumber).toBeUndefined();
    void plain!.onRemoveFromPlaylist!(["t1"], true);
    expect(list.onRemoveTracksFromPlaylist).toHaveBeenCalledWith("a", ["t1"], true);
    plain!.onRenumber!(["t2", "t1"]);
    expect(list.onReorderPlaylist).toHaveBeenCalledWith("a", ["t2", "t1"]);
  });

  it("offers no drag-reorder when the library is read-only", () => {
    render(assignSlot(DEFAULT_PALETTE, 0, 0, "a"), { list: { ...list, readOnly: true } });
    expect((seen.table.at(-1) as Record<string, unknown>).onReorder).toBeUndefined();
  });

  it("drops a slot whose playlist no longer exists but lets it be cleared", () => {
    render(assignSlot(DEFAULT_PALETTE, 0, 0, "gone"));
    expect(host.querySelector('[data-slot="0"]')!.textContent).toContain("Playlist unavailable");
    expect(host.querySelectorAll("[data-testid=list]")).toHaveLength(0);
  });
});
