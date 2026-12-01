/** @vitest-environment jsdom */
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import type { Device, DeviceLibrary } from "@/ipc/types";
import { TreeView } from "@/views/tree/TreeView";
import { useDeviceLibraries, type DeviceLibraries } from "./useDeviceLibraries";

const backend = vi.hoisted(() => ({ deviceLibraries: vi.fn() }));
vi.mock("@/ipc/client", () => ({ getBackend: () => Promise.resolve(backend) }));

it("reports a failed library read instead of silently showing an empty stick", async () => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  const message = "Both PIONEER and .PIONEER contain libraries. Reconcile them before syncing.";
  backend.deviceLibraries.mockRejectedValue(new Error(message));
  const report = vi.fn();
  const devices = [{ path: "/fixture", name: "TEST" }] as Device[];
  let libraries: DeviceLibraries;
  function Probe() { libraries = useDeviceLibraries(devices, report); return null; }
  const root = createRoot(document.createElement("div"));
  try {
    await act(async () => { root.render(<Probe />); await Promise.resolve(); });
    await act(async () => { libraries.expand({ id: "device:/fixture", name: "TEST", kind: "device", depth: 0 }); await Promise.resolve(); });
    expect(report).toHaveBeenCalledExactlyOnceWith(message);
    expect(libraries!.nodes).toHaveLength(1);
  } finally { act(() => root.unmount()); }
});


it.each([
  { result: [] as DeviceLibrary[], label: "a blank stick" },
  { result: [{ format: "deviceLibrary", tracks: 0, nodes: [] }] as DeviceLibrary[], label: "a readable catalog" },
])("retries a failed read when the user reopens $label", async ({ result }) => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  backend.deviceLibraries.mockReset();
  backend.deviceLibraries.mockRejectedValue(new Error("The device library could not be read or written."));
  const report = vi.fn();
  const devices = [{ path: "/fixture", name: "TEST", volumeId: "fixture" }] as Device[];
  function Probe() {
    const libraries = useDeviceLibraries(devices, report);
    return <TreeView nodes={libraries.nodes} selectedId="device:/fixture" onSelect={() => {}}
      onExpand={libraries.expand} deviceLibraryErrors={libraries.errors}
      initialExpansion={{ collapsed: [], expanded: ["device:/fixture"] }} />;
  }
  const host = document.createElement("div");
  const root = createRoot(host);
  const click = async (label: string) => {
    const toggle = host.querySelector(`[aria-label="${label} TEST"]`);
    expect(toggle).not.toBeNull();
    await act(() => {
      toggle?.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, cancelable: true }));
      return Promise.resolve();
    });
  };
  vi.useFakeTimers();
  try {
    await act(() => { root.render(<Probe />); return Promise.resolve(); });
    expect(report).toHaveBeenCalled();
    await act(() => vi.advanceTimersByTimeAsync(11_000));
    const readError = () => host.querySelector('[role="alert"]');
    expect(readError()?.textContent).toBe("The device library could not be read or written.");
    expect(host.querySelectorAll('[role="treeitem"]')).toHaveLength(1);
    const initialCalls = backend.deviceLibraries.mock.calls.length;
    let finish!: (value: DeviceLibrary[]) => void;
    backend.deviceLibraries.mockImplementation(() => new Promise<DeviceLibrary[]>(resolve => { finish = resolve; }));

    await click("Collapse");
    expect(readError()).toBeNull();
    await click("Expand");
    expect(readError()?.textContent).toBe("The device library could not be read or written.");
    await act(async () => {
      finish(result);
      await Promise.resolve();
    });
    expect(backend.deviceLibraries).toHaveBeenCalledTimes(initialCalls + 1);
    expect(host.querySelectorAll('[data-kind="deviceLibrary"]')).toHaveLength(result.length);

    await click("Collapse");
    await click("Expand");
    expect(backend.deviceLibraries).toHaveBeenCalledTimes(initialCalls + 1);
    expect(initialCalls).toBe(1);
    expect(report).toHaveBeenCalledTimes(1);
    expect(readError()).toBeNull();
  } finally {
    act(() => root.unmount());
    vi.useRealTimers();
  }
});
