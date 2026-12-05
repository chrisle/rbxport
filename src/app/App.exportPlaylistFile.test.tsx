// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { Backend, TreeNode } from "@/ipc/types";
import { App } from "./App";

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean;
}

const held = vi.hoisted(() => ({
  backend: null as Backend | null,
  exportPlaylistFile: vi.fn(),
  exportFile: null as ((node: TreeNode, format: "m3u8" | "txt") => void) | null,
}));

vi.mock("@/ipc/client", async (importOriginal) => {
  const original = await importOriginal<typeof import("@/ipc/client")>();
  const { createMockBackend } = await import("@/ipc/backend-mock");
  held.backend = createMockBackend({ trackCount: 1 });
  return { ...original, getBackend: () => Promise.resolve(held.backend) };
});

vi.mock("@/views/tree/TreeView", () => ({
  TreeView: (props: { onExportFile: (node: TreeNode, format: "m3u8" | "txt") => void }) => {
    held.exportFile = props.onExportFile;
    return null;
  },
}));

vi.mock("@/views/statusbar/StatusBar", () => ({
  StatusBar: ({ activity, error }: { activity: string; error: string | null }) =>
    <div><span data-testid="activity">{activity}</span><span role="alert">{error}</span></div>,
}));

const folder: TreeNode = { id: "folder-1", name: "Sets", kind: "folder", depth: 0, childCount: 2 };
const heading: TreeNode = { id: "playlists", name: "Playlists", kind: "collection", depth: 0, childCount: 0 };

let host: HTMLDivElement;
let root: Root;

beforeEach(async () => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  vi.stubGlobal("ResizeObserver", class { observe() {} unobserve() {} disconnect() {} });
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
  vi.clearAllMocks();
  held.exportFile = null;
  const { createMockBackend } = await import("@/ipc/backend-mock");
  held.backend = { ...createMockBackend({ trackCount: 1 }), exportPlaylistFile: held.exportPlaylistFile };
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
  await act(async () => { root.render(<App />); await Promise.resolve(); });
  await act(async () => { await Promise.resolve(); });
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

const status = () => host.querySelector('[data-testid="activity"]')?.textContent ?? "";
const errorText = () => host.querySelector('[role="alert"]')?.textContent ?? "";

async function run(node: TreeNode, format: "m3u8" | "txt") {
  await act(async () => { held.exportFile?.(node, format); await Promise.resolve(); });
  await act(async () => { await Promise.resolve(); });
}

it("passes the node's kind so a folder or the heading exports what the browser shows", async () => {
  held.exportPlaylistFile.mockResolvedValue(3);
  await run(folder, "txt");
  expect(held.exportPlaylistFile).toHaveBeenLastCalledWith("folder-1", "Sets", "txt", "folder");
  expect(status()).toContain("Wrote Sets as txt: 3 tracks.");
  await run(heading, "m3u8");
  expect(held.exportPlaylistFile).toHaveBeenLastCalledWith("playlists", "Playlists", "m3u8", "collection");
  expect(status()).toContain("Wrote Playlists as m3u8: 3 tracks.");
});

it("an empty list is a header-only TXT and a silent no-op as M3U8", async () => {
  held.exportPlaylistFile.mockResolvedValue(0);
  await run(folder, "txt");
  expect(status()).toContain("Wrote Sets as txt: 0 tracks.");
  await run(folder, "m3u8");
  expect(status()).not.toContain("Wrote Sets as m3u8");
  expect(status()).not.toContain("Choosing");
  expect(errorText()).toBe("");
});
