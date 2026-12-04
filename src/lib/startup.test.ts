import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const sent: Array<[string, string | undefined]> = [];

async function load() {
  vi.resetModules();
  const mod = await import("./startup");
  mod.setStartupSender((phase, detail) => { sent.push([phase, detail]); });
  return mod;
}

describe("first-rows stall diagnostic (#486)", () => {
  beforeEach(() => {
    sent.length = 0;
    vi.useFakeTimers();
    vi.stubGlobal("requestAnimationFrame", (cb: () => void) => { cb(); return 0; });
    vi.stubGlobal("performance", { mark: () => undefined });
  });
  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it("names the gate still closed when the first rows are late", async () => {
    const s = await load();
    s.reportStartupPaint("shell-painted");
    s.setFirstRowsGate("loading");
    vi.advanceTimersByTime(s.FIRST_ROWS_STALL_MS + 1);
    expect(sent).toContainEqual(["first-rows-stalled", "loading"]);
  });

  it("says nothing when the first rows painted in time", async () => {
    const s = await load();
    s.reportStartupPaint("shell-painted");
    s.reportStartupPaint("first-rows-painted");
    vi.advanceTimersByTime(s.FIRST_ROWS_STALL_MS + 1);
    expect(sent.map(([phase]) => phase)).toEqual(["shell-painted", "first-rows-painted"]);
  });

  it("reports an unmounted table when nothing ever set a gate", async () => {
    const s = await load();
    s.reportStartupPaint("shell-painted");
    vi.advanceTimersByTime(s.FIRST_ROWS_STALL_MS + 1);
    expect(sent).toContainEqual(["first-rows-stalled", "table-not-mounted"]);
  });
});
