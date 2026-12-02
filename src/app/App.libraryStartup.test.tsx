// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Backend, LibraryProblem, LibrarySummary, TreeNode } from "@/ipc/types";
import { PREFERENCES_KEY } from "@/lib/preferences";
import { loadSession, saveSession } from "@/lib/session";

const { held, pending, registered } = vi.hoisted(() => ({
  held: { backend: null as Backend | null },
  pending: new Map<string, (() => void)[]>(),
  registered: new Map<string, Set<(event: { payload: unknown }) => void>>(),
}));

vi.mock("@/ipc/client", async importOriginal => ({
  ...await importOriginal<typeof import("@/ipc/client")>(),
  getBackend: () => Promise.resolve(held.backend),
  subscribeNativeFileDrops: () => () => {},
}));

type EventListener = (event: { payload: unknown }) => void;
const callbacks = new Map<number, EventListener>();
let nextCallback = 0;

function stubNativeTransport() {
  vi.stubGlobal("__TAURI_INTERNALS__", {
    transformCallback(listener: EventListener) {
      const id = ++nextCallback;
      callbacks.set(id, listener);
      return id;
    },
    invoke(command: string, args: { event: string; handler: number }) {
      if (command !== "plugin:event|listen") return Promise.resolve(undefined);
      const { event, handler } = args;
      const listener = callbacks.get(handler);
      if (listener === undefined) throw new Error(`Unknown callback for ${event}`);
      return new Promise<number>((resolve) => {
        const registrations = pending.get(event) ?? [];
        registrations.push(() => {
          const listeners = registered.get(event) ?? new Set<EventListener>();
          listeners.add(listener);
          registered.set(event, listeners);
          resolve(handler);
        });
        pending.set(event, registrations);
      });
    },
  });
  vi.stubGlobal("__TAURI_EVENT_PLUGIN_INTERNALS__", {
    unregisterListener(event: string, id: number) {
      const listener = callbacks.get(id);
      if (listener !== undefined) registered.get(event)?.delete(listener);
      callbacks.delete(id);
    },
  });
}

// Use the real subscribe() and Tauri event adapter. Keep other shell
// consumers on an in-memory backend, including module-level subscriptions.
stubNativeTransport();
const { getBackend } = await vi.importActual<typeof import("@/ipc/client")>("@/ipc/client");
const native = await getBackend();
const { createMockBackend } = await import("@/ipc/backend-mock");
held.backend = createMockBackend({ trackCount: 1 });
const { App } = await import("./App");

let host: HTMLDivElement;
let root: Root;

function actAndFlush(update: () => void) {
  return act(() => {
    update();
    return Promise.resolve();
  });
}

beforeEach(() => {
  stubNativeTransport();
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("ResizeObserver", class {
    observe() {}
    unobserve() {}
    disconnect() {}
  });
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
  localStorage.clear();
  localStorage.setItem(PREFERENCES_KEY, JSON.stringify({ advanced: { protectLibrary: false } }));
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});

afterEach(async () => {
  await actAndFlush(() => { root.unmount(); });
  host.remove();
  held.backend = null;
  localStorage.clear();
  pending.clear();
  registered.clear();
  callbacks.clear();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

const playlist: TreeNode = { id: "startup-playlist", name: "Recovered startup playlist", kind: "playlist", depth: 0 };
const summary: LibrarySummary = { trackCount: 1, playlistCount: 1, readOnly: true, dbVersion: 6000 };
const problem: LibraryProblem = { kind: "failed", message: "The library could not be read" };

async function mountLibrary(backend: Pick<Backend, "playlistTreeSnapshot" | "librarySummary" | "libraryProblem"> & Partial<Pick<Backend, "trackLookups">>) {
  held.backend = {
    ...createMockBackend({ trackCount: 1 }),
    onLibraryReady: (listener) => native.onLibraryReady(listener),
    onLibraryProblem: (listener) => native.onLibraryProblem(listener),
    ...backend,
  };
  await actAndFlush(() => { root.render(<App />); });
  await act(() => vi.waitFor(() => {
    expect([...pending.keys()]).toEqual(expect.arrayContaining(["library:ready", "library:problem"]));
  }));
}

function register(event: string) {
  pending.get(event)?.forEach((complete) => complete());
  pending.delete(event);
}

function registerAll() {
  for (const event of pending.keys()) register(event);
}

function emit(event: string, payload?: LibraryProblem) {
  registered.get(event)?.forEach((listener) => listener({ payload }));
}

describe("native library startup", () => {
  it("populates a restored My Tag panel when the library becomes ready", async () => {
    saveSession({ ...loadSession(), myTagOpen: true });
    let libraryReady = false;
    const read = <T,>(data: T) => libraryReady
      ? Promise.resolve(data)
      : Promise.reject(new Error("library is still loading"));
    const trackLookups = vi.fn(() => read({
      keys: [],
      genres: [],
      myTagCategories: [{ id: "1", name: "Situation", tags: [
        { id: "10", name: "Peak" },
        { id: "11", name: "Warm-up" },
      ] }],
    }));
    await mountLibrary({
      playlistTreeSnapshot: () => read({ nodes: [playlist], context: "startup" }),
      librarySummary: () => read(summary),
      libraryProblem: () => Promise.resolve(null),
      trackLookups,
    });
    const panel = host.querySelector('section[aria-label="My Tag"]');
    expect(panel).not.toBeNull();
    expect(panel?.querySelector('[role="checkbox"]')).toBeNull();
    const putMyTag = vi.spyOn(held.backend!.edits, "putMyTag");

    await actAndFlush(() => {
      registerAll();
      libraryReady = true;
      emit("library:ready");
    });

    const tags = [...panel!.querySelectorAll<HTMLButtonElement>('button[role="checkbox"]')];
    expect(tags.map(tag => tag.getAttribute("aria-label"))).toEqual(["Peak", "Warm-up"]);
    expect(tags.every(tag => tag.disabled)).toBe(true);
    await actAndFlush(() => { tags[0]?.click(); });
    expect(putMyTag).not.toHaveBeenCalled();
  });

  it.each([false, true])("takes a current snapshot after a missed ready event (problem first: %s)", async (problemFirst) => {
    let libraryReady = false;
    const read = <T,>(data: T) => libraryReady
      ? Promise.resolve(data)
      : Promise.reject(new Error("library is still loading"));
    await mountLibrary({
      playlistTreeSnapshot: () => read({ nodes: [playlist], context: "startup" }),
      librarySummary: () => read(summary),
      libraryProblem: () => Promise.resolve(null),
    });
    const status = host.querySelector("footer");
    expect(status?.textContent).toContain("Loading the library…");

    if (problemFirst) {
      await actAndFlush(() => {
        register("library:problem");
        emit("library:problem", problem);
      });
    }
    await actAndFlush(() => {
      libraryReady = true;
      expect(registered.get("library:ready")?.size ?? 0).toBe(0);
      emit("library:ready");
      registerAll();
    });

    expect(host.textContent).toContain(playlist.name);
    expect(status?.textContent).toContain("Library read-only");
    expect(status?.textContent).not.toContain("Loading the library…");
    expect(status?.textContent).not.toContain(problem.message);
  });

  it("recovers a missed ready event after a delayed initial problem read", async () => {
    let libraryReady = false;
    let completeProblem = () => {};
    const pendingProblem = new Promise<LibraryProblem>((resolve) => {
      completeProblem = () => resolve(problem);
    });
    const readProblem = vi.fn(() => pendingProblem);
    const read = <T,>(data: T) => libraryReady
      ? Promise.resolve(data)
      : Promise.reject(new Error("library is still loading"));
    await mountLibrary({
      playlistTreeSnapshot: () => read({ nodes: [playlist], context: "startup" }),
      librarySummary: () => read(summary),
      libraryProblem: readProblem,
    });
    expect(readProblem).toHaveBeenCalledTimes(1);

    await actAndFlush(() => {
      libraryReady = true;
      expect(registered.get("library:ready")?.size ?? 0).toBe(0);
      emit("library:ready");
      registerAll();
    });
    await actAndFlush(() => { completeProblem(); });

    expect(host.textContent).toContain(playlist.name);
    expect(host.querySelector("footer")?.textContent).toContain("Library read-only");
    expect(host.querySelector("footer")?.textContent).not.toContain(problem.message);
  });

  it("opens an already readable library before native listener registration completes", async () => {
    const readSummary = vi.fn().mockResolvedValue(summary);
    await mountLibrary({
      playlistTreeSnapshot: () => Promise.resolve({ nodes: [playlist], context: "startup" }),
      librarySummary: readSummary,
      libraryProblem: () => Promise.resolve(null),
    });
    expect(registered.get("library:ready")?.size ?? 0).toBe(0);
    expect(host.textContent).toContain(playlist.name);
    expect(readSummary).toHaveBeenCalledTimes(1);
    await actAndFlush(() => { registerAll(); });
    expect(readSummary).toHaveBeenCalledTimes(1);
  });

  it("shares the pending ready-event snapshot when listener registration completes", async () => {
    let completeSnapshot = () => {};
    const pendingSummary = new Promise<LibrarySummary>((resolve) => {
      completeSnapshot = () => resolve(summary);
    });
    const readSummary = vi.fn()
      .mockRejectedValueOnce(new Error("library is still loading"))
      .mockImplementation(() => pendingSummary);
    await mountLibrary({
      playlistTreeSnapshot: () => Promise.resolve({ nodes: [playlist], context: "startup" }),
      librarySummary: readSummary,
      libraryProblem: () => Promise.resolve(null),
    });
    expect(readSummary).toHaveBeenCalledTimes(1);

    await actAndFlush(() => {
      register("library:ready");
      emit("library:ready");
      registerAll();
    });
    expect(readSummary).toHaveBeenCalledTimes(2);
    await actAndFlush(() => { completeSnapshot(); });
    expect(host.textContent).toContain(playlist.name);
    expect(readSummary).toHaveBeenCalledTimes(2);
  });

  it("keeps a newer library problem when an older startup snapshot arrives", async () => {
    let completeSnapshot = () => {};
    const pendingSummary = new Promise<LibrarySummary>((resolve) => {
      completeSnapshot = () => resolve(summary);
    });
    const readSummary = vi.fn(() => pendingSummary);
    await mountLibrary({
      playlistTreeSnapshot: () => Promise.resolve({ nodes: [playlist], context: "startup" }),
      librarySummary: readSummary,
      libraryProblem: () => Promise.resolve(null),
    });
    await actAndFlush(() => { registerAll(); });
    expect(readSummary).toHaveBeenCalled();
    await actAndFlush(() => { emit("library:problem", problem); });
    expect(host.querySelector("footer")?.textContent).toContain(problem.message);
    await actAndFlush(() => { completeSnapshot(); });

    expect(host.querySelector("footer")?.textContent).toContain(problem.message);
    expect(host.textContent).not.toContain(playlist.name);
  });
});
