/** @vitest-environment jsdom */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { TreeNode } from "@/ipc/types";
import { runCommand } from "@/lib/commands";
import { createdNode } from "@/lib/tree";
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

const folder: TreeNode = { id: "f1", name: "Folder", kind: "folder", depth: 1, expanded: true, childCount: 0 };
const made: TreeNode = { id: "n1", name: "New folder", kind: "folder", depth: 2, expanded: true, childCount: 0 };
const madeList: TreeNode = { id: "p1", name: "New playlist", kind: "playlist", depth: 2, childCount: 0 };

type Create = (node: TreeNode, onCreated?: (created: TreeNode) => void) => void;

function mount(props: {
  nodes: TreeNode[];
  selectedId: string | null;
  onSelect?: (n: TreeNode) => void;
  onCreateFolder?: Create;
  onCreatePlaylist?: Create;
  onRenameNode?: (n: TreeNode, name: string) => void;
}) {
  act(() => root.render(<TreeView {...props} onSelect={props.onSelect ?? (() => {})} />));
}

const renameField = () => host.querySelector<HTMLInputElement>("input[aria-label^='Rename']");

describe("TreeView selection and rename after create", () => {
  it.each([
    ["createFolder", made, "onCreateFolder"],
    ["createPlaylist", madeList, "onCreatePlaylist"],
  ] as const)("%s selects the made node and opens its name for typing", (command, node, prop) => {
    const onSelect = vi.fn();
    let done: ((n: TreeNode) => void) | undefined;
    const create: Create = (_n, cb) => { done = cb; };
    mount({ nodes: [folder], selectedId: folder.id, onSelect, onRenameNode: vi.fn(), [prop]: create });
    act(() => { expect(runCommand(command, { scope: "main" })).toBe(true); });
    expect(renameField()).toBeNull();
    // The created node arrives with the saved tree.
    mount({ nodes: [folder, node], selectedId: folder.id, onSelect, onRenameNode: vi.fn(), [prop]: create });
    act(() => done?.(node));
    expect(onSelect).toHaveBeenCalledExactlyOnceWith(node);
    mount({ nodes: [folder, node], selectedId: node.id, onSelect, onRenameNode: vi.fn(), [prop]: create });
    expect(renameField()?.value).toBe(node.name);
  });

  it("writes nothing when the new name is left as it is", () => {
    const rename = vi.fn();
    let done: ((n: TreeNode) => void) | undefined;
    const create: Create = (_n, cb) => { done = cb; };
    mount({ nodes: [folder, made], selectedId: folder.id, onCreateFolder: create, onRenameNode: rename });
    act(() => { runCommand("createFolder", { scope: "main" }); });
    act(() => done?.(made));
    const input = renameField();
    expect(input).not.toBeNull();
    act(() => { input?.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true })); });
    expect(rename).not.toHaveBeenCalled();
    expect(renameField()).toBeNull();
  });

  it("does not select or rename once the user has moved on (stale version)", () => {
    const onSelect = vi.fn();
    let done: ((n: TreeNode) => void) | undefined;
    const create: Create = (_n, cb) => { done = cb; };
    mount({ nodes: [folder, made], selectedId: folder.id, onSelect, onCreateFolder: create, onRenameNode: vi.fn() });
    act(() => { runCommand("createFolder", { scope: "main" }); });
    act(() => { window.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown" })); });
    act(() => done?.(made));
    expect(onSelect).not.toHaveBeenCalled();
    expect(renameField()).toBeNull();
  });

  it("does not select or rename after the pane is closed", () => {
    const onSelect = vi.fn();
    let done: ((n: TreeNode) => void) | undefined;
    const create: Create = (_n, cb) => { done = cb; };
    mount({ nodes: [folder, made], selectedId: folder.id, onSelect, onCreateFolder: create, onRenameNode: vi.fn() });
    act(() => { runCommand("createFolder", { scope: "main" }); });
    act(() => root.unmount());
    root = createRoot(host);
    act(() => done?.(made));
    expect(onSelect).not.toHaveBeenCalled();
  });

  it("does not open a rename in a read-only tree", () => {
    const onSelect = vi.fn();
    let done: ((n: TreeNode) => void) | undefined;
    const create: Create = (_n, cb) => { done = cb; };
    act(() => root.render(<TreeView nodes={[folder, made]} selectedId={made.id} onSelect={onSelect}
      onCreateFolder={create} onRenameNode={vi.fn()} readOnly />));
    act(() => { runCommand("createFolder", { scope: "main" }); });
    act(() => done?.(made));
    expect(renameField()).toBeNull();
  });
});

describe("createdNode", () => {
  it("answers the single new node of that kind, never a guess", () => {
    const before = [folder];
    expect(createdNode(before, [folder, made], "folder")).toEqual(made);
    expect(createdNode(before, [folder, made], "playlist")).toBeUndefined();
    expect(createdNode(before, [folder, made, { ...made, id: "n2" }], "folder")).toBeUndefined();
    expect(createdNode([folder, made], [folder, made], "folder")).toBeUndefined();
  });
});
