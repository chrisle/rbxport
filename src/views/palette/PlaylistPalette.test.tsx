/** @vitest-environment jsdom */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { TreeNode } from "@/ipc/types";
import { assignSlot, DEFAULT_PALETTE, setBank, sortSlot, toggleLists } from "@/lib/palette";
import { PaletteBar, PlaylistPalette, type PlaylistPaletteProps } from "./PlaylistPalette";

const seen = vi.hoisted(() => ({ table: [] as Record<string, unknown>[] }));
vi.mock("@/views/browser/TrackTable", () => ({
  TrackTable: (props: Record<string, unknown>) => { seen.table.push(props); return <div data-testid="list" data-title={String(props.title)} />; },
}));
vi.mock("@/store/usePreferences", () => ({
  usePreferences: () => ({ view: { keyDisplay: "classic", keySort: "classic" } }),
  useTooltip: () => (text: string | undefined) => text,
}));
vi.mock("@/i18n", () => ({ useTranslation: () => (text: string) => text }));
vi.mock("@/views/tree/TreeView", () => ({ TREE_NODE_DRAG: "application/x-rbx-tree-node" }));

const nodes: TreeNode[] = [
  { id: "folder", name: "Folder", kind: "folder", depth: 0 },
  { id: "a", name: "Warm up", kind: "playlist", depth: 1 },
  { id: "b", name: "Peak", kind: "playlist", depth: 1 },
  { id: "c", name: "Smart", kind: "smartPlaylist", depth: 1 },
  { id: "tagList", name: "Tag List", kind: "tagList", depth: 0 },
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
  const handlers = { onOpen: vi.fn(), onAssign: vi.fn(), onClear: vi.fn(), onSort: vi.fn(), onReverse: vi.fn() };
  act(() => {
    root.render(<PlaylistPalette nodes={nodes} libraryGeneration={0} state={state} list={list} listHeight={125} onResizeLists={vi.fn()} {...handlers} {...extra} />);
  });
  return handlers;
}

const slotAt = (i: number) => host.querySelector<HTMLElement>(`[data-slot="${i}"]`)!;
const nameAt = (i: number) => slotAt(i).querySelector<HTMLButtonElement>("button")!;
const openMenu = (i: number) => act(() => slotAt(i).querySelector<HTMLButtonElement>('button[aria-haspopup="menu"]')!.click());
const item = (text: string) => [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find((b) => b.textContent === text)!;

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
  it("shows four names, blank lists until one is assigned, and no track lists", () => {
    const h = render(assignSlot(assignSlot(DEFAULT_PALETTE, 0, "a"), 2, "c"));
    expect([0, 1, 2, 3].map((i) => nameAt(i).textContent?.trim())).toEqual(["Warm up", "blank list", "Smart", "blank list"]);
    expect(host.querySelectorAll("[data-testid=list]")).toHaveLength(0);
    act(() => nameAt(1).click());
    expect(h.onOpen).not.toHaveBeenCalled();
    act(() => nameAt(2).click());
    expect(h.onOpen).toHaveBeenCalledWith(nodes[3]);
  });

  it("assigns a dropped playlist to that slot, and ignores folders and unknown ids", () => {
    const h = render(assignSlot(DEFAULT_PALETTE, 1, "a"));
    dropOn(slotAt(1), "b");
    expect(h.onAssign).toHaveBeenCalledWith(1, "b");
    dropOn(slotAt(1), "folder");
    dropOn(slotAt(1), "missing");
    expect(h.onAssign).toHaveBeenCalledTimes(1);
  });

  it("offers rekordbox's menu: Sort by track order or title, and Remove from Palette", () => {
    const h = render(assignSlot(DEFAULT_PALETTE, 3, "a"));
    openMenu(3);
    act(() => item("Sort").click());
    expect([...document.querySelectorAll('[role="menuitem"]')].map((b) => b.textContent)).toEqual(["Sort", "Track Order", "Track Title", "Remove from Palette"]);
    act(() => item("Track Title").click());
    expect(h.onSort).toHaveBeenCalledWith(3, "title");
    openMenu(3);
    act(() => item("Remove from Palette").click());
    expect(h.onClear).toHaveBeenCalledWith(3);
  });

  it("greys the menu over a blank list", () => {
    render();
    openMenu(0);
    expect(item("Sort").disabled).toBe(true);
    expect(item("Remove from Palette").disabled).toBe(true);
  });

  it("offers the direction arrow only while sorted by title", () => {
    const assigned = assignSlot(DEFAULT_PALETTE, 0, "a");
    const arrow = () => host.querySelector<HTMLButtonElement>('button[aria-label*="Sorted"]');
    render(assigned);
    expect(arrow()).toBeNull();
    const h = render(sortSlot(assigned, 0, "title"));
    act(() => arrow()!.click());
    expect(h.onReverse).toHaveBeenCalledWith(0);
  });

  it("puts the Tag List in the four playlists' place", () => {
    const onDropOnTagList = vi.fn();
    const h = render(toggleLists(setBank(assignSlot(DEFAULT_PALETTE, 0, "a"), "tag")), { onDropOnTagList });
    expect(host.querySelectorAll("[data-slot]")).toHaveLength(0);
    act(() => host.querySelector<HTMLButtonElement>('section[aria-label="Tag List"] button')!.click());
    expect(h.onOpen).toHaveBeenCalledWith(nodes.at(-1));
    expect((seen.table.at(-1) as { spec: { source: unknown } }).spec.source).toEqual({ kind: "tagList" });
    expect(seen.table.at(-1)!.onDropTracks).toBe(onDropOnTagList);
  });

  it("hands each shown list the existing safe playlist operations and no writes of its own", () => {
    render(toggleLists(assignSlot(assignSlot(DEFAULT_PALETTE, 0, "a"), 1, "c")));
    const [plain, smart] = seen.table.slice(-2) as Record<string, ((...args: unknown[]) => unknown) | undefined>[];
    expect(plain!.onDropTracks).toBe(list.onDropTracks);
    expect(smart!.onDropTracks).toBeUndefined();
    expect(smart!.onReorder).toBeUndefined();
    expect(smart!.onRenumber).toBeUndefined();
    void plain!.onRemoveFromPlaylist!(["t1"], true);
    expect(list.onRemoveTracksFromPlaylist).toHaveBeenCalledWith("a", ["t1"], true);
    plain!.onReorder!(["t2", "t1"]);
    expect(list.onReorderPlaylist).toHaveBeenCalledWith("a", ["t2", "t1"]);
  });

  it("offers no drag-reorder when read-only or sorted by title", () => {
    const shown = toggleLists(assignSlot(DEFAULT_PALETTE, 0, "a"));
    render(shown, { list: { ...list, readOnly: true } });
    expect(seen.table.at(-1)!.onReorder).toBeUndefined();
    render(sortSlot(shown, 0, "title"));
    expect(seen.table.at(-1)!.onReorder).toBeUndefined();
    expect((seen.table.at(-1) as { spec: { sort: string } }).spec.sort).toBe("title");
  });

  it("says a playlist is gone but lets it be removed", () => {
    render(assignSlot(DEFAULT_PALETTE, 0, "gone"));
    expect(nameAt(0).textContent?.trim()).toBe("Playlist unavailable");
    openMenu(0);
    expect(item("Remove from Palette").disabled).toBe(false);
  });
});

describe("PaletteBar", () => {
  it("switches the split, the bank, the Tag List and the track lists", () => {
    const h = { onToggleSubBelow: vi.fn(), onBank: vi.fn(), onToggleLists: vi.fn() };
    act(() => { root.render(<PaletteBar state={setBank(DEFAULT_PALETTE, 1)} subBelow {...h} />); });
    const buttons = [...host.querySelectorAll("button")];
    expect(buttons.map((b) => b.getAttribute("aria-pressed"))).toEqual(["true", "false", "false", "true", "false", "false"]);
    act(() => { for (const b of buttons) b.click(); });
    expect(h.onToggleSubBelow).toHaveBeenCalledOnce();
    expect(h.onBank.mock.calls).toEqual([["tag"], [0], [1], [2]]);
    expect(h.onToggleLists).toHaveBeenCalledOnce();
  });
});
