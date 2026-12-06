// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from "vitest";

const invoke = vi.fn<(command: string, args?: unknown) => Promise<unknown>>();
vi.mock("./invoke", () => ({ tauriInvoke: () => Promise.resolve(invoke) }));

beforeEach(() => {
  vi.resetModules();
  invoke.mockReset();
  invoke.mockResolvedValue(null);
  Object.defineProperty(window, "__TAURI_INTERNALS__", { value: {}, configurable: true });
});
afterEach(() => { Reflect.deleteProperty(window, "__TAURI_INTERNALS__"); });

it("calls the path mapping commands with their documented names and arguments", async () => {
  const { getBackend } = await import("./client");
  const backend = await getBackend();
  const rules = [{ source: "E:/Music", target: "/Users/me/Music" }];
  await backend.getPathMappings();
  await backend.discoverPathRoots();
  await backend.discoverPathRoots("E:/Music");
  await backend.previewPathMappings(rules);
  await backend.savePathMappings(rules);
  await backend.planMappedPathWrite();
  await backend.writeMappedPaths({ confirm: true, backup: false, expectedTracks: 3 });
  expect(invoke.mock.calls).toEqual([
    ["get_path_mappings"],
    ["discover_path_roots", { parent: null }],
    ["discover_path_roots", { parent: "E:/Music" }],
    ["preview_path_mappings", { rules }],
    ["save_path_mappings", { rules }],
    ["plan_mapped_path_write"],
    ["write_mapped_paths", { confirm: true, backup: false, expectedTracks: 3 }],
  ]);
});
