import { expect, it, vi } from "vitest";
import { installRuntime, randomUUID } from "./runtime";

it("preserves built-ins and delegates to the native UUID generator", () => {
  const at = Array.prototype.at;
  const hasOwn = Object.hasOwn;
  installRuntime();
  expect(Array.prototype.at).toBe(at);
  expect(Object.hasOwn).toBe(hasOwn);
  const native = vi.fn(() => "native");
  expect(randomUUID({ randomUUID: native } as unknown as Crypto)).toBe("native");
  expect(native).toHaveBeenCalledOnce();
});

it("uses secure bytes with RFC 4122 version and variant bits", () => {
  const getRandomValues = vi.fn((bytes: Uint8Array) => bytes.fill(255));
  expect(randomUUID({ getRandomValues } as unknown as Crypto)).toBe("ffffffff-ffff-4fff-bfff-ffffffffffff");
  expect(getRandomValues).toHaveBeenCalledOnce();
  expect(() => randomUUID({} as Crypto)).toThrow();
});

it("installs nonenumerable methods on older engines", () => {
  const at = Object.getOwnPropertyDescriptor(Array.prototype, "at")!;
  const own = Object.getOwnPropertyDescriptor(Object, "hasOwn")!;
  try {
    Reflect.deleteProperty(Array.prototype, "at");
    Reflect.deleteProperty(Object, "hasOwn");
    installRuntime();
    const items = ["a", "b"];
    expect([items.at(-1), items.at(-2), items.at(-3), items.at(2)]).toEqual(["b", "a", undefined, undefined]);
    expect(items.at(1.9)).toBe("b");
    expect(items.at(NaN)).toBe("a");
    expect(Object.keys(Array.prototype)).not.toContain("at");
    expect(Object.hasOwn(Object.create({ a: 1 }) as object, "a")).toBe(false);
    expect(Object.hasOwn(Object.assign(Object.create(null) as object, { a: false }), "a")).toBe(true);
    expect(() => Object.hasOwn(null as unknown as object, "a")).toThrow();
  } finally {
    Object.defineProperty(Array.prototype, "at", at);
    Object.defineProperty(Object, "hasOwn", own);
  }
});
