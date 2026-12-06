/** @vitest-environment jsdom */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { TreeNode } from "@/ipc/types";
import { SubBrowser, type SubBrowserProps } from "./SubBrowser";

// The two children are the main browser's own components, which this panel
// reuses; what matters here is what the panel hands them.
const seen = vi.hoisted(() => ({ tree: [] as Record<string, unknown>[], table: [] as Record<string, unknown>[] }));
vi.mock("@/views/tree/TreeView", () => ({
  TreeView: (props: Record<string, unknown>) => { seen.tree.push(props); return <div data-testid="sub-tree" />; },
}));
vi.mock("@/views/browser/TrackTable", () => ({
  TrackTable: (props: Record<string, unknown>) => { seen.table.push(props); return <div data-testid="sub-list" />; },
}));
vi.mock("@/store/useColumns", () => ({
  useColumns: () => ({ columns: [], move: vi.fn(), resize: vi.fn(), toggle: vi.fn(), autoSize: vi.fn(), autoSizeEvery: vi.fn() }),
}));
vi.mock("@/store/usePreferences", () => ({
  usePreferences: () => ({ view: { keyDisplay: "classic", keySort: "classic" } }),
}));

const ROW_HEIGHT = 800;
const ROW_WIDTH = 1400;

let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  seen.tree.length = 0;
  seen.table.length = 0;
  // jsdom lays nothing out: the panel's parent is the browser row, and the
  // panel itself spans it when it sits below.
  vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockImplementation(function (this: HTMLElement) {
    return this.tagName === "SECTION" ? 0 : ROW_HEIGHT;
  });
  vi.spyOn(HTMLElement.prototype, "clientWidth", "get").mockImplementation(() => ROW_WIDTH);
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(
    () => ({ width: 0, height: 0, top: 0, left: 0, right: 0, bottom: 0, x: 0, y: 0, toJSON: () => ({}) }),
  );
  HTMLElement.prototype.setPointerCapture = vi.fn();
  HTMLElement.prototype.releasePointerCapture = vi.fn();
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.restoreAllMocks();
});

const nodes: TreeNode[] = [];

function props(extra: Partial<SubBrowserProps> = {}): SubBrowserProps {
  return {
    nodes,
    libraryGeneration: 0,
    width: 878,
    treeWidth: 298,
    onWidthChange: vi.fn(),
    onTreeWidthChange: vi.fn(),
    tree: { onDropTracks: vi.fn(), dragging: false },
    list: { onDropTracks: vi.fn(), onDragTracks: vi.fn() } as unknown as SubBrowserProps["list"],
    ...extra,
  };
}

function render(p: SubBrowserProps) {
  act(() => { root.render(<SubBrowser {...p} />); });
  return host.querySelector("section")!;
}

function fire(el: Element, type: string, init: { clientX?: number; clientY?: number } = {}) {
  act(() => { el.dispatchEvent(new MouseEvent(type, { bubbles: true, cancelable: true, ...init })); });
}

describe("SubBrowser orientation", () => {
  it("stays beside the main list, sized by width, unless below is chosen", () => {
    const section = render(props());
    expect(section.dataset.layout).toBe("side");
    expect(section.style.width).not.toBe("");
    expect(section.style.height).toBe("");
    const handle = section.querySelector('[role="separator"]')!;
    expect(handle.getAttribute("aria-orientation")).toBe("vertical");
  });

  it("below the main browser it is sized by height, clamped to the row", () => {
    const section = render(props({ layout: "below", height: 320, onHeightChange: vi.fn() }));
    expect(section.dataset.layout).toBe("below");
    expect(section.style.height).toBe("320px");
    expect(section.style.width).toBe("");
    // A stored height taller than the row allows leaves the main browser its floor.
    const tall = render(props({ layout: "below", height: 5000, onHeightChange: vi.fn() }));
    const shown = parseInt(tall.style.height, 10);
    expect(shown).toBeLessThan(ROW_HEIGHT);
    expect(ROW_HEIGHT - shown).toBeGreaterThanOrEqual(200);
    // And a stored width never applies to the panel's tree beyond the row.
    expect(tall.style.getPropertyValue("--sub-tree-w")).toBe("298px");
  });

  it("drags its top edge vertically, growing the panel as the pointer moves up", () => {
    const onHeightChange = vi.fn();
    const onWidthChange = vi.fn();
    const section = render(props({ layout: "below", height: 320, onHeightChange, onWidthChange }));
    const handle = section.querySelector('[aria-label="Resize the sub-browser"]')!;
    expect(handle.getAttribute("aria-orientation")).toBe("horizontal");
    fire(handle, "pointerdown", { clientY: 500, clientX: 100 });
    fire(handle, "pointermove", { clientY: 450, clientX: 160 });
    expect(onHeightChange).toHaveBeenLastCalledWith(370);
    expect(onWidthChange).not.toHaveBeenCalled();
  });

  it("keeps the side-by-side drag on the horizontal axis", () => {
    const onHeightChange = vi.fn();
    const onWidthChange = vi.fn();
    const section = render(props({ onHeightChange, onWidthChange }));
    const shown = parseInt(section.style.width, 10);
    const handle = section.querySelector('[aria-label="Resize the sub-browser"]')!;
    fire(handle, "pointerdown", { clientX: 500, clientY: 100 });
    fire(handle, "pointermove", { clientX: 460, clientY: 300 });
    expect(onWidthChange).toHaveBeenLastCalledWith(shown + 40);
    expect(onHeightChange).not.toHaveBeenCalled();
  });

  it("hands its tree and list the same drag-and-drop wiring in either orientation", () => {
    const p = props();
    render(p);
    const side = { tree: seen.tree.at(-1)!, table: seen.table.at(-1)! };
    render({ ...p, layout: "below", height: 320, onHeightChange: vi.fn() });
    const below = { tree: seen.tree.at(-1)!, table: seen.table.at(-1)! };
    for (const key of ["onDropTracks", "dragging", "side"]) {
      expect(below.tree[key]).toBe(side.tree[key]);
    }
    expect(side.tree.side).toBe("sub");
    // The list takes drops only for a playlist, and reports drags through the shell.
    expect(below.table.onDragTracks).toBe(p.list.onDragTracks);
    expect(below.table.subBrowser).toBe(true);
    expect(side.table.onDragTracks).toBe(below.table.onDragTracks);
    // No playlist is selected, so neither orientation accepts track drops.
    expect(side.table.onDropTracks).toBeUndefined();
    expect(below.table.onDropTracks).toBeUndefined();
  });

  it("keeps its own playlist selection when the orientation changes", () => {
    const playlist = { id: "p1", name: "P1", kind: "playlist" } as unknown as TreeNode;
    const p = props({ nodes: [playlist] });
    render(p);
    act(() => { (seen.tree.at(-1)!.onSelect as (n: TreeNode) => void)(playlist); });
    expect((seen.table.at(-1)!.spec as { source: { id: string } }).source.id).toBe("p1");
    render({ ...p, layout: "below", height: 320, onHeightChange: vi.fn() });
    expect(seen.tree.at(-1)!.selectedId).toBe("p1");
    expect((seen.table.at(-1)!.spec as { source: { id: string } }).source.id).toBe("p1");
  });
});
