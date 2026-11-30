// @vitest-environment jsdom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { ExportProgress } from "@/ipc/types";

const { invoke, listen } = vi.hoisted(() => ({ invoke: vi.fn(), listen: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen }));

const copying: ExportProgress = {
  path: "/Volumes/TEST", state: "copying", done: 1, total: 1, title: "Track", jobId: "1", sequence: 2,
};
const done: ExportProgress = { ...copying, state: "done", title: "", sequence: 3 };

beforeEach(() => {
  vi.resetModules();
  invoke.mockReset();
  listen.mockReset();
  vi.stubGlobal("__TAURI_INTERNALS__", {});
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
});

afterEach(() => vi.unstubAllGlobals());

async function mountDuringListenerRegistration() {
  type Handler = (event: { payload: ExportProgress }) => void;
  let active: Handler | undefined;
  let register!: () => void;
  let failRegistration!: (error: Error) => void;
  const unlisten = vi.fn(() => { active = undefined; });
  listen.mockImplementation((_event: string, handle: Handler) => new Promise<() => void>((resolve, reject) => {
    failRegistration = reject;
    register = () => {
      active = handle;
      resolve(unlisten);
    };
  }));

  const { useExportProgress } = await import("./useExportProgress");
  const host = document.createElement("div");
  const root = createRoot(host);
  function Probe() {
    const jobs = useExportProgress();
    return <>{jobs.get(copying.path)?.state}</>;
  }
  await act(async () => {
    root.render(<Probe />);
    await Promise.resolve();
  });
  await act(async () => {
    await vi.waitFor(() => expect(listen).toHaveBeenCalledWith("export:progress", expect.any(Function)));
  });
  return { host, root, register, failRegistration, unlisten, emit: (payload: ExportProgress) => active?.({ payload }) };
}

it("shows completion when a job finishes before the native listener is registered", async () => {
  let nativeJob = copying;
  invoke.mockImplementation(() => Promise.resolve([nativeJob]));
  const { host, root, register, emit } = await mountDuringListenerRegistration();
  try {
    await act(async () => {
      nativeJob = done;
      emit(done);
      register();
      await Promise.resolve();
    });
    expect(invoke).toHaveBeenCalledExactlyOnceWith("export_progress", undefined);
    expect(host.textContent).toBe("done");
  } finally {
    act(() => root.unmount());
  }
});

it("keeps a received completion when the snapshot and an older event arrive late", async () => {
  let snapshot!: (value: ExportProgress[]) => void;
  invoke.mockImplementation(() => new Promise<ExportProgress[]>(resolve => { snapshot = resolve; }));
  const { host, root, register, emit } = await mountDuringListenerRegistration();
  try {
    await act(async () => {
      register();
      await vi.waitFor(() => expect(invoke).toHaveBeenCalled());
    });
    act(() => emit(done));
    await act(async () => {
      emit(copying);
      snapshot([copying]);
      await Promise.resolve();
    });
    expect(host.textContent).toBe("done");
  } finally {
    act(() => root.unmount());
  }
});

it("unregisters a native listener that became ready after its view unmounted", async () => {
  invoke.mockResolvedValue([done]);
  const { host, root, register, unlisten, emit } = await mountDuringListenerRegistration();
  act(() => root.unmount());
  await act(async () => {
    register();
    await Promise.resolve();
  });
  expect(unlisten).toHaveBeenCalledTimes(1);
  expect(invoke).not.toHaveBeenCalled();
  act(() => emit(done));
  expect(host.textContent).toBe("");
});

it("reads the native snapshot when listener registration fails", async () => {
  invoke.mockResolvedValue([done]);
  const { host, root, failRegistration } = await mountDuringListenerRegistration();
  try {
    await act(async () => {
      failRegistration(new Error("Listener unavailable"));
      await Promise.resolve();
    });
    expect(invoke).toHaveBeenCalledExactlyOnceWith("export_progress", undefined);
    expect(host.textContent).toBe("done");
  } finally {
    act(() => root.unmount());
  }
});
