// @vitest-environment jsdom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import type { Backend, TreeNode } from "@/ipc/types";
import { deviceNodeId } from "@/lib/deviceLibrary";
import { App } from "./App";

const mocks = vi.hoisted(() => ({
  importPlaylist: vi.fn<Backend["devicePlaylistImport"]>(),
}));

vi.mock("@/ipc/client", async (importOriginal) => {
  const original = await importOriginal<typeof import("@/ipc/client")>();
  const { createMockBackend } = await import("@/ipc/backend-mock");
  const backend = { ...createMockBackend({ trackCount: 1 }), devicePlaylistImport: mocks.importPlaylist };
  return { ...original, getBackend: () => Promise.resolve(backend) };
});

const playlist: TreeNode = {
  id: deviceNodeId({ path: "/Volumes/TEST", format: "deviceLibrary", role: "node", id: "1" }),
  kind: "devicePlaylist", name: "Test Set", depth: 0, childCount: 0,
};

vi.mock("@/views/tree/TreeView", () => ({
  TreeView: ({ onDeviceImport }: { onDeviceImport: (node: TreeNode) => void }) =>
    <button onClick={() => onDeviceImport(playlist)}>Import USB test playlist</button>,
}));

vi.mock("@/views/statusbar/StatusBar", () => ({
  StatusBar: ({ activity, error }: { activity: string; error: string | null }) =>
    <div role="status">{error ?? activity}</div>,
}));

it.each([0, 1, 2])("reports %i analysis failures without saying reused audio was left out", async (analysisFailed) => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("ResizeObserver", class {
    observe() {}
    unobserve() {}
    disconnect() {}
  });
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
  mocks.importPlaylist.mockResolvedValueOnce({
    id: "imported", name: "Test Set", renamed: false, tracks: 3, missing: 3, copied: 0,
    analysed: 3 - analysisFailed, analysisFailed, cancelled: false,
  });
  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  try {
    await act(async () => { root.render(<App />); await Promise.resolve(); });
    const button = Array.from(host.querySelectorAll("button")).find((item) => item.textContent === "Import USB test playlist");
    expect(button).toBeDefined();
    await act(async () => { button?.click(); await Promise.resolve(); });
    const failure = analysisFailed === 0 ? "" : ` Could not import analysis for ${analysisFailed} track${analysisFailed === 1 ? "" : "s"}.`;
    expect(host.querySelector('[role="status"]')?.textContent).toBe(`Imported Test Set.${failure}`);
  } finally {
    act(() => root.unmount());
    host.remove();
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  }
});
