/** @vitest-environment jsdom */
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it } from "vitest";
import { __setBackend } from "@/ipc/client";
import { createMockBackend } from "@/ipc/backend-mock";
import { useNativeMenu } from "./useNativeMenu";

it("applies saved Performance state before readiness and serializes preset/language changes", async () => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  const root = createRoot(document.createElement("div"));
  const calls: { released: readonly string[]; importLabel: string; finish: () => void }[] = [];
  __setBackend({ ...createMockBackend(), setMenuLabels: (labels, released) => new Promise<void>(finish => {
    calls.push({ released, importLabel: labels.Import!, finish });
  }) });
  let ready = false;
  const english = (text: string) => text;
  const german = (text: string) => `de:${text}`;
  function Shell({ released, translate = english }: { released: string; translate?: typeof english }) {
    ready = useNativeMenu(translate, released); return null;
  }
  try {
    await act(async () => { root.render(<Shell released="import,layout-one" />); await Promise.resolve(); });
    expect(ready).toBe(false);
    expect(calls.map(call => call.released)).toEqual([["import", "layout-one"]]);
    // Old native update is still pending; newer choices cannot overtake it.
    await act(async () => { root.render(<Shell released="" />); await Promise.resolve(); });
    await act(async () => { root.render(<Shell released="import,layout-one" translate={german} />); await Promise.resolve(); });
    expect(calls).toHaveLength(1);
    await act(async () => { calls[0]!.finish(); await Promise.resolve(); });
    expect(ready).toBe(false);
    expect(calls.map(call => [call.released, call.importLabel])).toEqual([[["import", "layout-one"], "Import"], [["import", "layout-one"], "de:Import"]]);
    await act(async () => { calls[1]!.finish(); await Promise.resolve(); });
    expect(ready).toBe(true);
    await act(async () => { root.render(<Shell released="" translate={german} />); await Promise.resolve(); });
    expect(ready).toBe(false);
    await act(async () => { calls[2]!.finish(); await Promise.resolve(); });
    expect(ready).toBe(true);
    expect(calls[2]!.released).toEqual([]);
  } finally { act(() => root.unmount()); __setBackend(null); }
});

it("does not acknowledge a failed update and a later preset change can retry", async () => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  const root = createRoot(document.createElement("div"));
  let fail = true; let ready = false;
  const translate = (text: string) => text;
  __setBackend({ ...createMockBackend(), setMenuLabels: () => fail ? Promise.reject(new Error("unavailable")) : Promise.resolve() });
  function Shell({ released }: { released: string }) { ready = useNativeMenu(translate, released); return null; }
  try {
    await act(async () => { root.render(<Shell released="import" />); await Promise.resolve(); });
    expect(ready).toBe(false);
    fail = false;
    await act(async () => { root.render(<Shell released="" />); await Promise.resolve(); });
    expect(ready).toBe(true);
  } finally { act(() => root.unmount()); __setBackend(null); }
});
