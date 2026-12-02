// @vitest-environment jsdom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ExportProgressDetails } from "@/components/ExportProgressDetails";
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

async function mountDuringListenerRegistration(showDetails = false) {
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
    const job = jobs.get(copying.path);
    if (!job) return null;
    return showDetails ? <ExportProgressDetails job={job} name="USB" /> : <>{job.state}</>;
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

it("replaces Copying 100% with the newer completion from the native snapshot", async () => {
  let snapshot!: (value: ExportProgress[]) => void;
  invoke.mockImplementation(() => new Promise<ExportProgress[]>(resolve => { snapshot = resolve; }));
  const { host, root, register, emit } = await mountDuringListenerRegistration(true);
  try {
    await act(async () => {
      register();
      await vi.waitFor(() => expect(invoke).toHaveBeenCalledTimes(1));
    });
    act(() => emit(copying));
    expect(host.textContent).toContain("Copying audio");
    expect(host.querySelector("progress")?.value).toBe(100);

    await act(async () => {
      snapshot([done]);
      await Promise.resolve();
    });
    expect(host.textContent).toContain("Export complete");
    expect(host.textContent).not.toContain("Copying audio");
  } finally {
    act(() => root.unmount());
  }
});

it("explains the local conversion cache and USB destination during conversion", () => {
  const host = document.createElement("div");
  const root = createRoot(host);
  const note = "Converted audio may be cached on this computer. The final files are saved on the USB drive when the export completes.";
  const render = (state: ExportProgress["state"]) => {
    act(() => root.render(<ExportProgressDetails job={{ ...copying, state }} name="USB" />));
  };
  try {
    render("converting");
    const noteId = host.querySelector("progress")?.getAttribute("aria-describedby");
    expect(noteId).toBeTruthy();
    expect([...host.querySelectorAll("[id]")].find(element => element.id === noteId)?.textContent).toBe(note);
    render("copying");
    expect(host.textContent).not.toContain(note);
    expect(host.querySelector("progress")?.hasAttribute("aria-describedby")).toBe(false);
  } finally {
    act(() => root.unmount());
  }
});

it("uses the newer completion even after receiving a preparing event", async () => {
  let snapshot!: (value: ExportProgress[]) => void;
  invoke.mockImplementation(() => new Promise<ExportProgress[]>(resolve => { snapshot = resolve; }));
  const { host, root, register, emit } = await mountDuringListenerRegistration();
  try {
    await act(async () => {
      register();
      await vi.waitFor(() => expect(invoke).toHaveBeenCalledTimes(1));
    });
    act(() => emit({ ...copying, state: "preparing", sequence: 1 }));
    expect(host.textContent).toBe("preparing");
    await act(async () => {
      snapshot([done]);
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

it("keeps reading while the snapshot shows Copying 100% after the native listener fails", async () => {
  let nativeJob = copying;
  invoke.mockImplementation(() => Promise.resolve([nativeJob]));
  const { host, root, failRegistration } = await mountDuringListenerRegistration(true);
  vi.useFakeTimers();
  try {
    await act(async () => {
      failRegistration(new Error("Listener unavailable"));
      await Promise.resolve();
    });
    expect(host.textContent).toContain("Copying audio");
    expect(host.querySelector("progress")?.value).toBe(100);

    invoke.mockRejectedValueOnce(new Error("Snapshot unavailable"));
    await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
    expect(host.textContent).toContain("Copying audio");

    nativeJob = { ...copying };
    await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
    expect(host.textContent).toContain("0:02 elapsed");

    nativeJob = done;
    await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
    expect(host.textContent).toContain("Export complete");

    await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
    expect(invoke).toHaveBeenCalledTimes(4);
  } finally {
    act(() => root.unmount());
    vi.useRealTimers();
  }
});

it("rechecks a visible export when the ready listener misses completion", async () => {
  invoke.mockResolvedValue([]);
  const { host, root, register, emit } = await mountDuringListenerRegistration(true);
  try {
    await act(async () => {
      register();
      await vi.waitFor(() => expect(invoke).toHaveBeenCalledTimes(1));
    });
    vi.useFakeTimers();
    act(() => emit(copying));
    expect(host.textContent).toContain("Copying audio");
    expect(host.querySelector("progress")?.value).toBe(100);

    invoke.mockRejectedValueOnce(new Error("Snapshot temporarily unavailable"));
    await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
    expect(host.textContent).toContain("Copying audio");
    expect(invoke).toHaveBeenCalledTimes(2);

    invoke.mockResolvedValue([{ ...done, warningsCount: 1 }]);
    await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
    expect(host.textContent).toContain("Export complete with warnings");
    await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
    expect(invoke).toHaveBeenCalledTimes(3);
  } finally {
    act(() => root.unmount());
    vi.useRealTimers();
  }
});

it("retires an absent active row when a later native batch replaces it", async () => {
  invoke.mockResolvedValue([]);
  const { host, root, register, emit } = await mountDuringListenerRegistration(true);
  try {
    await act(async () => {
      register();
      await vi.waitFor(() => expect(invoke).toHaveBeenCalledTimes(1));
    });
    vi.useFakeTimers();
    act(() => emit(copying));
    const later = { ...copying, path: "/Volumes/NEXT", jobId: "2" };
    act(() => emit({ ...later, state: "preparing", sequence: 1 }));

    invoke.mockResolvedValueOnce([]);
    await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
    expect(host.textContent).toContain("Copying audio");

    let resolvePrevious!: (snapshot: ExportProgress[]) => void;
    invoke.mockImplementationOnce(() => new Promise<ExportProgress[]>(resolve => { resolvePrevious = resolve; }));
    await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
    act(() => emit({ ...copying, sequence: 3 }));
    await act(async () => {
      resolvePrevious([later]);
      await Promise.resolve();
    });
    expect(host.textContent).toContain("Copying audio");

    invoke.mockResolvedValue([{ ...later, state: "done", sequence: 3 }]);
    await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
    expect(host.textContent).toBe("");
    await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
    expect(invoke).toHaveBeenCalledTimes(4);
  } finally {
    act(() => root.unmount());
    vi.useRealTimers();
  }
});

it("clears a pending fallback refresh when the view unmounts", async () => {
  invoke.mockResolvedValue([copying]);
  const { root, failRegistration } = await mountDuringListenerRegistration();
  vi.useFakeTimers();
  try {
    await act(async () => {
      failRegistration(new Error("Listener unavailable"));
      await Promise.resolve();
    });
    expect(invoke).toHaveBeenCalledTimes(1);
    act(() => root.unmount());

    await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
    expect(invoke).toHaveBeenCalledTimes(1);
    expect(vi.getTimerCount()).toBe(0);
  } finally {
    vi.useRealTimers();
  }
});
