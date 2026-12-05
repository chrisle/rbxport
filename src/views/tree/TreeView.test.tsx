/** @vitest-environment jsdom */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { TreeNode } from "@/ipc/types";
import { runCommand } from "@/lib/commands";
import { TreeView } from "./TreeView";

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean;
}

let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
});

const playlist: TreeNode = {
  id: "devlib:pdb:node:7:/Volumes/TEST", name: "Set", kind: "devicePlaylist", depth: 0, childCount: 1,
};

function render(canDropToDevicePlaylists: boolean, onDropDeviceTracks: (node: TreeNode) => void) {
  act(() => root.render(<TreeView
    nodes={[playlist]}
    selectedId={playlist.id}
    onSelect={() => {}}
    dragging
    canDropToDevicePlaylists={canDropToDevicePlaylists}
    onDropDeviceTracks={onDropDeviceTracks}
  />));
}

describe("TreeView device playlist drops", () => {
  it("accepts a collection track drag and routes the exact device playlist", () => {
    const dropped = vi.fn();
    render(true, dropped);
    const row = host.querySelector("[data-device-track-drop]");
    expect(row).not.toBeNull();

    const over = new Event("dragover", { bubbles: true, cancelable: true });
    Object.defineProperty(over, "dataTransfer", { value: { dropEffect: "none", types: [] } });
    act(() => { row?.dispatchEvent(over); });
    expect(over.defaultPrevented).toBe(true);
    expect((over as DragEvent).dataTransfer?.dropEffect).toBe("copy");

    act(() => { row?.dispatchEvent(new Event("drop", { bubbles: true, cancelable: true })); });
    expect(dropped).toHaveBeenCalledWith(playlist);
  });

  it("does not expose a device playlist as a target for device row ids", () => {
    const dropped = vi.fn();
    act(() => root.render(<TreeView
      nodes={[playlist]}
      selectedId={playlist.id}
      onSelect={() => {}}
      dragging
      canDropToDevicePlaylists={false}
      onDropDeviceTracks={dropped}
    />));
    const row = host.querySelector("[data-kind='devicePlaylist']");
    expect(row?.hasAttribute("data-device-track-drop")).toBe(false);
    const over = new Event("dragover", { bubbles: true, cancelable: true });
    Object.defineProperty(over, "dataTransfer", { value: { dropEffect: "none", types: [] } });
    act(() => { row?.dispatchEvent(over); });
    expect(over.defaultPrevented).toBe(false);
    act(() => { row?.dispatchEvent(new Event("drop", { bubbles: true, cancelable: true })); });
    expect(dropped).not.toHaveBeenCalled();
  });
});

describe("TreeView playlist context export", () => {
  const selected: TreeNode = { id: "playlist-selected", name: "Selected", kind: "playlist", depth: 0, childCount: 1 };
  const clicked: TreeNode = { id: "playlist-clicked", name: "Clicked", kind: "playlist", depth: 0, childCount: 1 };

  it("passes the right-clicked playlist and chosen USB path to export", () => {
    const onExport = vi.fn();
    act(() => root.render(<TreeView
      nodes={[selected, clicked]}
      selectedId={selected.id}
      onSelect={() => {}}
      onExport={onExport}
      exportDevices={[{ id: "/Volumes/DJ STICK", name: "DJ STICK" }]}
    />));

    const row = host.querySelector('[role="treeitem"][data-kind="playlist"]:nth-child(2)');
    expect(row).not.toBeNull();
    act(() => { row?.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true })); });
    const exportItem = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')]
      .find((item) => item.textContent === "Export Playlist");
    expect(exportItem).toBeDefined();
    act(() => { exportItem?.dispatchEvent(new MouseEvent("mouseover", { bubbles: true })); });
    const stick = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')]
      .find((item) => item.textContent === "DJ STICK");
    expect(stick).toBeDefined();
    act(() => { stick?.click(); });
    expect(onExport).toHaveBeenCalledExactlyOnceWith(clicked, "/Volumes/DJ STICK");
  });
});


it("native device import uses the selected browser row and refuses stale context rows", () => {
  const imported = vi.fn();
  act(() => root.render(<TreeView nodes={[playlist]} selectedId={playlist.id} onSelect={() => {}} onDeviceImport={imported} side="sub" />));
  act(() => { expect(runCommand("importPlaylist", { scope: "sub" })).toBe(true); });
  expect(imported).toHaveBeenCalledExactlyOnceWith(playlist);
  act(() => { expect(runCommand("importPlaylist", { scope: "sub", subject: "deleted-row" })).toBe(false); });
  expect(imported).toHaveBeenCalledTimes(1);
});

it("refuses device import while library protection or a device job blocks the same context action", () => {
  const imported = vi.fn();
  for (const guard of [{ readOnly: true }, { deviceBusy: true }]) {
    act(() => root.render(<TreeView nodes={[playlist]} selectedId={playlist.id} onSelect={() => {}} onDeviceImport={imported} {...guard} />));
    act(() => { expect(runCommand("importPlaylist", { scope: "main" })).toBe(false); });
  }
  expect(imported).not.toHaveBeenCalled();
});


it("native playlist export on the Playlists heading dispatches the heading only with a device and something under it", () => {
  const heading: TreeNode = { id: "playlists", name: "Playlists", kind: "collection", depth: 0 };
  const child: TreeNode = { id: "p1", name: "One", kind: "playlist", depth: 1, childCount: 1 };
  const devices = [{ id: "E:/", name: "USB" }];
  const exported = vi.fn();
  const mount = (nodes: TreeNode[], exportDevices: typeof devices) =>
    act(() => root.render(<TreeView nodes={nodes} selectedId={heading.id} onSelect={() => {}} onExport={exported} exportDevices={exportDevices} />));
  mount([heading, child], devices);
  act(() => { expect(runCommand("exportPlaylist", { scope: "main", target: "E:/" })).toBe(true); });
  expect(exported).toHaveBeenCalledExactlyOnceWith(heading, "E:/");
  mount([heading, child], []);
  act(() => { expect(runCommand("exportPlaylist", { scope: "main", target: "E:/" })).toBe(false); });
  mount([heading], devices);
  act(() => { expect(runCommand("exportPlaylist", { scope: "main", target: "E:/" })).toBe(false); });
  expect(exported).toHaveBeenCalledTimes(1);
});

it("native playlist export uses the selected row and refuses a removed device destination", () => {
  const node: TreeNode = { id: "selected", name: "Selected", kind: "playlist", depth: 0, childCount: 1 };
  const exported = vi.fn();
  act(() => root.render(<TreeView nodes={[node]} selectedId={node.id} onSelect={() => {}} onExport={exported} exportDevices={[{ id: "C:\\USB : α", name: "USB" }]} />));
  act(() => { expect(runCommand("exportPlaylist", { scope: "main", target: "C:\\USB : α" })).toBe(true); });
  expect(exported).toHaveBeenCalledExactlyOnceWith(node, "C:\\USB : α");
  act(() => root.render(<TreeView nodes={[node]} selectedId={node.id} onSelect={() => {}} onExport={exported} exportDevices={[]} />));
  act(() => { expect(runCommand("exportPlaylist", { scope: "main", target: "C:\\USB : α" })).toBe(false); });
  expect(exported).toHaveBeenCalledTimes(1);
});

it("native playlist export dispatches a selected History session, not a year or month (#513)", () => {
  const year: TreeNode = { id: "y", name: "2026", kind: "history", depth: 1, expanded: true };
  const month: TreeNode = { id: "m", name: "September", kind: "history", depth: 2, expanded: false };
  const session: TreeNode = { id: "s", name: "HISTORY 2026-09-01", kind: "history", depth: 3 };
  const nodes = [year, month, session];
  const devices = [{ id: "E:/", name: "USB" }];
  const exported = vi.fn();
  const run = (selected: TreeNode, exportDevices = devices) => {
    act(() => root.render(<TreeView nodes={nodes} selectedId={selected.id} onSelect={() => {}} onExport={exported} exportDevices={exportDevices} />));
    let result = false;
    act(() => { result = runCommand("exportPlaylist", { scope: "main", target: "E:/" }); });
    return result;
  };
  expect(run(session)).toBe(true);
  expect(exported).toHaveBeenCalledExactlyOnceWith(session, "E:/");
  expect(run(year)).toBe(false);
  expect(run(month)).toBe(false);
  expect(run(session, [])).toBe(false);
  expect(exported).toHaveBeenCalledTimes(1);
});

it("an Explorer directory imports its own node and greys the action without write access", () => {
  const directory: TreeNode = { id: "dir:0:/Music/A Set", name: "A Set", kind: "directory", depth: 1 };
  const imported = vi.fn();
  for (const readOnly of [false, true]) {
    act(() => root.render(<TreeView nodes={[directory]} selectedId={directory.id} onSelect={() => {}}
      onImportFolderPlaylist={imported} readOnly={readOnly} />));
    const row = host.querySelector('[data-kind="directory"]');
    act(() => { row?.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true })); });
    const item = document.body.querySelector<HTMLButtonElement>('[role="menuitem"]');
    expect(item?.textContent).toBe("Import as Playlist");
    expect(item?.disabled).toBe(readOnly);
    act(() => item?.click());
    expect(imported).toHaveBeenCalledTimes(1);
    expect(imported).toHaveBeenCalledWith(directory);
    act(() => { window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" })); });
  }
});


describe("TreeView scoped Sort Items", () => {
  const folder: TreeNode = { id: "folder", name: "Folder", kind: "folder", depth: 0, childCount: 2 };
  const child: TreeNode = { id: "child", name: "Child", kind: "playlist", depth: 1, childCount: 0 };

  it("routes each browser command to its selected folder", () => {
    const main = vi.fn();
    const sub = vi.fn();
    act(() => root.render(<>
      <TreeView nodes={[folder, child]} selectedId={folder.id} onSelect={() => {}} onSortItems={main} />
      <TreeView nodes={[folder, child]} selectedId={folder.id} onSelect={() => {}} onSortItems={sub} side="sub" />
    </>));
    act(() => { expect(runCommand("sortItems", { scope: "sub" })).toBe(true); });
    expect(sub).toHaveBeenCalledExactlyOnceWith(folder, false);
    expect(main).not.toHaveBeenCalled();
    act(() => { expect(runCommand("sortItems", { scope: "main" })).toBe(true); });
    expect(main).toHaveBeenCalledExactlyOnceWith(folder, false);
    expect(runCommand("sortItems")).toBe(false);
  });

  it("does not sort a selected playlist or device folder", () => {
    const sort = vi.fn();
    for (const kind of ["playlist", "deviceFolder"] as const) {
      const node = { ...folder, kind };
      act(() => root.render(<TreeView nodes={[node]} selectedId={node.id} onSelect={() => {}} onSortItems={sort} side="sub" />));
      act(() => { expect(runCommand("sortItems", { scope: "sub" })).toBe(false); });
    }
    expect(sort).not.toHaveBeenCalled();
  });
});

describe("TreeView folder moves", () => {
  const rootNode: TreeNode = { id: "playlists", name: "Playlists", kind: "collection", depth: 0 };
  const source: TreeNode = { id: "source", name: "Source", kind: "folder", depth: 1 };
  const carried: TreeNode = { id: "carried", name: "Carried", kind: "playlist", depth: 2 };
  const target: TreeNode = { id: "target", name: "Target", kind: "folder", depth: 1 };
  const existing: TreeNode = { id: "existing", name: "Existing", kind: "playlist", depth: 2 };

  function row(name: string) {
    const item = [...host.querySelectorAll('[role="treeitem"]')].find(candidate => candidate.textContent?.trim() === name);
    if (!item) throw new Error(`Missing tree row ${name}`);
    vi.spyOn(item, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 150, 30));
    return item;
  }

  function drag(item: Element, type: string, clientY = 15) {
    const event = new MouseEvent(type, { bubbles: true, cancelable: true, clientY });
    Object.defineProperty(event, "dataTransfer", { value: { types: [], setData: vi.fn(), dropEffect: "none" } });
    act(() => { item.dispatchEvent(event); });
    return event;
  }

  function startMove() {
    const move = vi.fn();
    act(() => root.render(<TreeView nodes={[rootNode, source, carried, target, existing]} selectedId={source.id}
      onSelect={() => {}} onMoveNode={move} initialExpansion={{ expanded: [rootNode.id, source.id, target.id], collapsed: [] }} />));
    drag(row(source.name), "dragstart");
    return move;
  }

  it.each([rootNode, carried])("does not move a folder to a previously hovered row after dropping on $name", (unsupported) => {
    const move = startMove();
    const destination = row(target.name);
    const ignored = row(unsupported.name);
    drag(destination, "dragover");
    expect(destination.getAttribute("data-move")).toBe("into");
    const refused = drag(ignored, "dragover");
    drag(ignored, "drop");
    expect(move).not.toHaveBeenCalled();
    expect(refused.defaultPrevented).toBe(false);
    expect(destination.hasAttribute("data-move")).toBe(false);
  });

  it("uses the row and insertion edge at release", () => {
    const move = startMove();
    const destination = row(target.name);
    drag(destination, "dragover", 15);
    expect(destination.getAttribute("data-move")).toBe("into");
    drag(destination, "drop", 28);
    expect(move).toHaveBeenCalledExactlyOnceWith(source, "root", 1);
  });

  it("appends to a destination folder when dropped onto its middle", () => {
    const move = startMove();
    const destination = row(target.name);
    drag(destination, "dragenter");
    drag(destination, "drop");
    expect(move).toHaveBeenCalledExactlyOnceWith(source, target.id, 1);
  });

  it("drops tracks on a playlist after a folder drag whose dragend never arrived", () => {
    const move = startMove();
    const dropTracks = vi.fn();
    // The folder drag is over without a `dragend` (its row can go away mid-drag); a track drag then begins.
    act(() => root.render(<TreeView nodes={[rootNode, source, carried, target, existing]} selectedId={source.id}
      onSelect={() => {}} onMoveNode={move} dragging onDropTracks={dropTracks}
      initialExpansion={{ expanded: [rootNode.id, source.id, target.id], collapsed: [] }} />));
    const destination = row(existing.name);
    const over = drag(destination, "dragover");
    drag(destination, "drop");
    expect(over.defaultPrevented).toBe(true);
    expect(move).not.toHaveBeenCalled();
    expect(dropTracks).toHaveBeenCalledExactlyOnceWith(existing.id);
  });

  it("puts the folder down when the drag ends away from its row", () => {
    const move = startMove();
    act(() => { document.body.dispatchEvent(new Event("dragend", { bubbles: true })); });
    const destination = row(target.name);
    drag(destination, "dragover");
    drag(destination, "drop");
    expect(destination.hasAttribute("data-move")).toBe(false);
    expect(move).not.toHaveBeenCalled();
  });
});

it("native file export runs on a playlist, folder and the heading, and refuses history and device nodes", () => {
  const nodes = (kind: TreeNode["kind"]): TreeNode => ({ id: `n-${kind}`, name: kind, kind, depth: 0, childCount: 0 });
  const exported = vi.fn();
  for (const kind of ["playlist", "smartPlaylist", "folder", "collection"] as const) {
    const node = nodes(kind);
    act(() => root.render(<TreeView nodes={[node]} selectedId={node.id} onSelect={() => {}} onExportFile={exported} />));
    act(() => { expect(runCommand("exportPlaylistTxt", { scope: "main" })).toBe(true); });
    act(() => { expect(runCommand("exportPlaylistM3u8", { scope: "main" })).toBe(true); });
    expect(exported).toHaveBeenNthCalledWith(exported.mock.calls.length - 1, node, "txt");
    expect(exported).toHaveBeenLastCalledWith(node, "m3u8");
  }
  expect(exported).toHaveBeenCalledTimes(8);
  for (const kind of ["history", "device", "devicePlaylist"] as const) {
    const node = nodes(kind);
    act(() => root.render(<TreeView nodes={[node]} selectedId={node.id} onSelect={() => {}} onExportFile={exported} />));
    act(() => { expect(runCommand("exportPlaylistTxt", { scope: "main" })).toBe(false); });
    act(() => { expect(runCommand("exportPlaylistM3u8", { scope: "main" })).toBe(false); });
  }
  expect(exported).toHaveBeenCalledTimes(8);
});
