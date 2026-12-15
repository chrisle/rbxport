import { expect, it, vi } from "vitest";
import { EVERY, NONE, selectedCount, selectedIds, selectRow } from "./MissingFileManager.selection";

const rows = Array.from({ length: 350 }, (_, i) => ({ id: String(i), title: "", album: "", artist: "", path: "" }));
const page = (offset: number, limit: number) => Promise.resolve({
  total: rows.length, tracks: rows.slice(offset, offset + limit), snapshot: "1",
});

it("includes skipped pages in sorted order, even for a backwards range with exclusions", async () => {
  const start = selectRow(NONE, 349, false, false);
  const range = selectRow(start, 25, true, false);
  const pick = selectRow(range, 302, false, true);
  const cached = new Map([[0, rows.slice(0, 100)], [3, rows.slice(300)]]);
  const fetch = vi.fn(page);
  expect(await selectedIds(pick, 350, 100, cached, fetch, "stale"))
    .toEqual(rows.slice(25).filter(row => row.id !== "302").map(row => row.id));
  expect(fetch.mock.calls).toEqual([[100, 100], [200, 100]]);
  expect(selectedCount(selectRow(pick, 302, false, true), 350)).toBe(325);
});

it("rejects a partial page or inconsistent ID list before any action", async () => {
  const fetch = () => Promise.resolve({ total: 350, tracks: rows.slice(0, 100), snapshot: "1" });
  await expect(selectedIds(EVERY, 349, 100, new Map(), fetch, "stale")).rejects.toThrow("stale");
  await expect(selectedIds(EVERY, 350, 100, new Map(), fetch, "stale")).rejects.toThrow("stale");
  await expect(selectedIds(EVERY, 350, 100, new Map([[1, rows.slice(0, 100)]]), page, "stale")).rejects.toThrow("stale");
});
