import { describe, expect, it } from "vitest";
import { MY_TAG_LIMIT, myTagDropIndex, newMyTagName } from "./myTags";

describe("newMyTagName", () => {
  it("names a new tag as rekordbox's createNewItemName does", () => {
    expect(newMyTagName([])).toBe("My Comment");
    expect(newMyTagName(["Peak"])).toBe("My Comment");
    expect(newMyTagName(["My Comment"])).toBe("My Comment (1)");
    expect(newMyTagName(["My Comment (1)", "My Comment"])).toBe("My Comment (2)");
    expect(newMyTagName(["My Comment", "My Comment (2)"])).toBe("My Comment (1)");
    expect(newMyTagName(["my comment"])).toBe("My Comment");
  });

  it("caps a category at rekordbox's fifty", () => {
    expect(MY_TAG_LIMIT).toBe(50);
  });
});

describe("myTagDropIndex", () => {
  const categories = [
    { id: "1", tags: [{ id: "a", name: "A" }, { id: "b", name: "B" }, { id: "c", name: "C" }] },
    { id: "2", tags: [{ id: "x", name: "X" }, { id: "b2", name: "B" }] },
    { id: "3", tags: [] },
  ];
  it("counts the place among the destination's other tags", () => {
    expect(myTagDropIndex(categories, "a", { category: "1", over: "c", after: true })).toBe(2);
    expect(myTagDropIndex(categories, "c", { category: "1", over: "a", after: false })).toBe(0);
    expect(myTagDropIndex(categories, "a", { category: "1", over: "c", after: false })).toBe(1);
    expect(myTagDropIndex(categories, "a", { category: "2", over: "x", after: true })).toBe(1);
    expect(myTagDropIndex(categories, "a", { category: "2", over: null })).toBe(0);
    expect(myTagDropIndex(categories, "a", { category: "3", over: null })).toBe(0);
  });
  it("is null for a drop that moves nothing", () => {
    expect(myTagDropIndex(categories, "b", { category: "1", over: "b", after: true })).toBeNull();
    expect(myTagDropIndex(categories, "b", { category: "1", over: "a", after: true })).toBeNull();
    expect(myTagDropIndex(categories, "b", { category: "1", over: "c", after: false })).toBeNull();
    expect(myTagDropIndex(categories, "a", { category: "1", over: null })).toBeNull();
  });
  it("is null for a drop the library refuses", () => {
    expect(myTagDropIndex(categories, "b", { category: "2", over: "x", after: true })).toBeNull();
    expect(myTagDropIndex(categories, "zz", { category: "1", over: "a", after: true })).toBeNull();
    expect(myTagDropIndex(categories, "a", { category: "9", over: null })).toBeNull();
    const full = [categories[0]!, { id: "f", tags: Array.from({ length: MY_TAG_LIMIT }, (_, i) => ({ id: `f${i}`, name: `F${i}` })) }];
    expect(myTagDropIndex(full, "a", { category: "f", over: null })).toBeNull();
  });
});
