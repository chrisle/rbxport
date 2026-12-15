import { expect, it, vi } from "vitest";
import { classifySelection } from "./TrackTable.missing";

const ids = new Set(Array.from({ length: 301 }, (_, i) => String(i)));

it("checks all uncached IDs before offering the short menu", async () => {
  const cached = new Map([["0", { missing: true }]]);
  const fetch = vi.fn((page: string[]) => Promise.resolve(page));
  expect(await classifySelection(ids, cached, fetch, () => true)).toBe("all");
  expect(fetch.mock.calls.map(([page]) => page.length)).toEqual([128, 128, 44]);
  expect(await classifySelection(ids, cached, page => Promise.resolve(page.filter(id => id !== "300")), () => true)).toBe("some");
});

it("finds a missing file beyond the first page and stops as soon as a mixed selection is known", async () => {
  const fetch = vi.fn((page: string[]) => Promise.resolve(page.filter(id => id === "200")));
  expect(await classifySelection(ids, new Map([["0", {}]]), fetch, () => true)).toBe("some");
  expect(fetch).toHaveBeenCalledTimes(2);
  expect(await classifySelection(ids, new Map(), () => Promise.resolve([]), () => true)).toBe("none");
});

it("stops reading once this selection has gone away", async () => {
  let live = true;
  const fetch = vi.fn(() => { live = false; return Promise.resolve([]); });
  expect(await classifySelection(ids, new Map(), fetch, () => live)).toBeNull();
  expect(fetch).toHaveBeenCalledTimes(1);
});
