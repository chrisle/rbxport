// @vitest-environment jsdom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import { createMockBackend } from "@/ipc/backend-mock";
import type { Backend, TreeNode } from "@/ipc/types";
import type { TrackTableProps } from "@/views/browser/TrackTable";
import { PREFERENCES_KEY } from "@/lib/preferences";
import { App } from "./App";

const held = vi.hoisted(() => ({
  backend: null as Backend | null,
  target: null as TreeNode | null,
  select: null as ((node: TreeNode) => void) | null,
  drop: null as ((playlist: string, files: File[]) => void) | null,
}));
vi.mock("@/ipc/client", async (importOriginal) => {
  const original = await importOriginal<typeof import("@/ipc/client")>();
  const { createMockBackend } = await import("@/ipc/backend-mock");
  held.backend = createMockBackend({ trackCount: 1 });
  return { ...original, getBackend: () => Promise.resolve(held.backend),
    droppedFilePaths: () => Promise.resolve(["/tmp/fresh-444.mp3"]) };
});
vi.mock("@/views/tree/TreeView", () => ({
  TreeView: (props: { nodes: readonly TreeNode[]; onSelect: (node: TreeNode) => void;
      onDropFiles?: (target: string, files: File[]) => void }) => {
    const target = props.nodes.find(node => node.name === "Unfiltered target 444");
    if (target) {
      held.target = target;
      held.select = props.onSelect;
      if (props.onDropFiles) held.drop = props.onDropFiles;
    }
    return null;
  },
}));
vi.mock("@/views/player/Player", () => ({ Player: () => null }));
vi.mock("@/views/browser/TrackTable", async () => {
  const { useEffect } = await import("react");
  const { useTrackView } = await import("@/store/useTrackView");
  return { TrackTable: ({ spec, libraryGeneration }: TrackTableProps) => {
    const view = useTrackView(spec, libraryGeneration);
    const { count, ensureRange } = view;
    useEffect(() => {
      if (count) ensureRange(0, 1);
    }, [count, ensureRange]);
    return <div data-testid="playlist444-view"
      data-source={spec.source.kind === "playlist" ? spec.source.id : spec.source.kind}
      data-query={spec.query} data-filter={JSON.stringify(spec.filter ?? null)}
      data-generation={libraryGeneration}
      data-count={view.loading ? "loading" : count}>{view.rowAt(0)?.id}</div>;
  }};
});
vi.mock("@/views/statusbar/StatusBar", () => ({
  StatusBar: ({ activity, error }: { activity: string; error: string | null }) =>
    <span data-testid="playlist444-status">{error || activity}</span>,
}));

it("uses the add response to show the first unfiltered playlist row before the native change listener finishes subscribing", async () => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  vi.stubGlobal("ResizeObserver", class { observe() {} unobserve() {} disconnect() {} });
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
  localStorage.setItem(PREFERENCES_KEY, JSON.stringify({
    advanced: { protectLibrary: false, duplicateTracks: "ask" }, analysis: { auto: false },
  }));
  window.history.replaceState(null, "", "/?dropFixture=1");
  const backend = createMockBackend({ trackCount: 1, writable: true });
  held.backend = backend;
  held.target = null;
  held.select = null;
  held.drop = null;
  backend.unanalysedTracks = () => Promise.resolve({ tracks: [], next: null });
  await backend.edits.createPlaylist("Unfiltered target 444", "root");
  const target = (await backend.playlistTree()).find(node => node.name === "Unfiltered target 444")!;
  const add = vi.spyOn(backend.edits, "addTracksToPlaylist");
  const duplicates = vi.spyOn(backend.edits, "playlistDuplicates");
  const onChanged = backend.onLibraryChanged.bind(backend);
  let attach: () => void = () => { throw new Error("The app did not register its listener."); };
  let dispatch: ((generation: number) => void) | undefined;
  backend.onLibraryChanged = listener => {
    let off: (() => void) | undefined;
    attach = () => {
      off = onChanged(listener);
      dispatch = listener;
    };
    return () => off?.();
  };

  const host = document.createElement("div");
  document.body.appendChild(host);
  const root = createRoot(host);
  const view = () => host.querySelector('[data-testid="playlist444-view"]');
  const status = () => host.querySelector('[data-testid="playlist444-status"]')?.textContent;
  const unfiltered = () => backend.openView({ source: { kind: "playlist", id: target.id }, sort: "trackNo",
    descending: false, query: "" });
  const flush = (action?: () => void) => act(async () => {
    action?.();
    await new Promise(resolve => setTimeout(resolve, 0));
  });

  try {
    await flush(() => { root.render(<App />); });
    await vi.waitFor(async () => {
      await flush();
      expect(held.target?.id).toBe(target.id);
      expect(held.drop).not.toBeNull();
    });
    await flush(() => { held.select?.(held.target!); });
    await vi.waitFor(async () => {
      await flush();
      expect(view()?.getAttribute("data-source")).toBe(target.id);
      expect(view()?.getAttribute("data-count")).toBe("0");
    });
    expect(view()?.getAttribute("data-query")).toBe("");
    expect(view()?.getAttribute("data-filter")).toBe("null");
    expect((await unfiltered()).len).toBe(0);

    await flush(() => { held.drop?.(target.id, [new File([], "fresh-444.mp3")]); });
    await vi.waitFor(async () => {
      await flush();
      expect(status()).toContain("Added 1 track to Unfiltered target 444.");
    });
    expect(dispatch).toBeUndefined();
    expect(duplicates).toHaveBeenCalledTimes(1);
    expect(await duplicates.mock.results[0]?.value).toEqual([]);
    expect(add).toHaveBeenCalledTimes(1);
    const receipt = await add.mock.results[0]!.value;
    expect(receipt.added).toBe(1);
    const persisted = await unfiltered();
    expect(persisted.len).toBe(1);
    const [member] = await backend.fetchRows(persisted.viewId, 0, 1, []);
    expect(member?.trackNo).toBe(1);
    expect(member?.title).toBe("fresh-444");

    await vi.waitFor(async () => {
      await flush();
      expect(view()?.getAttribute("data-count"), "the already-open unfiltered view must reconcile the committed reply").toBe("1");
      expect(view()?.textContent).toBe(member?.id);
    });
    expect(view()?.getAttribute("data-generation")).toBe(String(receipt.generation));

    await flush(() => { attach(); });
    expect(dispatch).toBeDefined();
    await flush(() => { dispatch?.(receipt.generation - 1); });
    expect(view()?.getAttribute("data-generation")).toBe(String(receipt.generation));
    expect(view()?.textContent).toBe(member?.id);

    let reloaded = 0;
    await act(async () => { reloaded = await backend.reloadLibrary(); });
    await vi.waitFor(async () => {
      await flush();
      expect(view()?.getAttribute("data-generation")).toBe(String(reloaded));
      expect(view()?.textContent).toBe(member?.id);
    });
  } finally {
    act(() => root.unmount());
    host.remove();
    localStorage.clear();
    window.history.replaceState(null, "", "/");
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  }
});
