import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.fn((..._args: unknown[]) => Promise.resolve());
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

async function load() {
  vi.resetModules();
  return import("./startup");
}
const settle = async () => { await vi.dynamicImportSettled(); for (let i = 0; i < 5; i++) await Promise.resolve(); };

describe("first-rows stall diagnostic (#486)", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    invoke.mockClear();
    vi.stubGlobal("window", { __TAURI_INTERNALS__: {} });
    vi.stubGlobal("performance", { mark: () => undefined });
    vi.stubGlobal("requestAnimationFrame", (cb: () => void) => { cb(); return 0; });
  });
  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it("names the gate still closed when the first rows are late", async () => {
    const s = await load();
    s.reportStartupPaint("shell-painted");
    s.setFirstRowsGate("loading");
    await vi.advanceTimersByTimeAsync(s.FIRST_ROWS_STALL_MS + 1);
    await settle();
    expect(invoke).toHaveBeenCalledWith("startup_milestone", { phase: "first-rows-stalled", detail: "loading" });
  });

  it("says nothing when the first rows painted in time", async () => {
    const s = await load();
    s.reportStartupPaint("shell-painted");
    s.reportStartupPaint("first-rows-painted");
    await vi.advanceTimersByTimeAsync(s.FIRST_ROWS_STALL_MS + 1);
    await settle();
    expect(JSON.stringify(invoke.mock.calls)).not.toContain("first-rows-stalled");
  });

  it("reports an unmounted table when nothing ever set a gate", async () => {
    const s = await load();
    s.reportStartupPaint("shell-painted");
    await vi.advanceTimersByTimeAsync(s.FIRST_ROWS_STALL_MS + 1);
    await settle();
    expect(invoke).toHaveBeenCalledWith("startup_milestone", { phase: "first-rows-stalled", detail: "table-not-mounted" });
  });
});
