/** @vitest-environment jsdom */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { __setBackend } from "@/ipc/client";
import type { Backend, PathMappingPreview, PathMappingsState, PathRoot, PathRule } from "@/ipc/types";
import { PathMappings } from "./PathMappings";

const EMPTY: PathMappingsState = { rules: [], overlaps: [], warning: null };
const ROOTS: PathRoot[] = [
  { source: "E:/Music", tracks: 4, missing: 4, samples: ["E:/Music/House/Alpha.mp3"] },
  { source: "/Volumes/Old/Set", tracks: 2, missing: 2, samples: ["/Volumes/Old/Set/Echo.mp3"] },
];
const PREVIEW: PathMappingPreview = {
  total: 7, mapped: 4, mappedFound: 3, mappedMissing: 1,
  foundBefore: 1, missingBefore: 6, foundAfter: 4, missingAfter: 3,
  samples: [{ stored: "E:/Music/House/Alpha.mp3", local: "/home/me/Music/House/Alpha.mp3", found: true }],
  perRule: [{ tracks: 4, found: 3, missing: 1 }], overlaps: [],
};

let host: HTMLDivElement;
let root: Root;
let backend: Record<"getPathMappings" | "discoverPathRoots" | "previewPathMappings" | "savePathMappings" | "planMappedPathWrite" | "writeMappedPaths", ReturnType<typeof vi.fn>>;
let pickFolder: ReturnType<typeof vi.fn>;

const flush = () => act(async () => { await Promise.resolve(); await Promise.resolve(); });
const button = (name: string) => [...host.querySelectorAll("button")].find((b) => b.textContent === name);
const click = async (name: string) => {
  const target = button(name);
  if (!target) throw new Error(`No button ${name}`);
  await act(async () => { target.click(); await Promise.resolve(); });
  await flush();
};
const typeSource = (value: string) => {
  const input = host.querySelector<HTMLInputElement>('input[aria-label="Source folder"]');
  if (!input) throw new Error("No source input");
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set?.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
};

async function mount(props: { readOnly?: boolean; protectedLibrary?: boolean } = {}) {
  act(() => {
    root.render(<PathMappings readOnly={props.readOnly ?? false} protectedLibrary={props.protectedLibrary ?? false} pickFolder={pickFolder} />);
  });
  await flush();
}

beforeEach(() => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  pickFolder = vi.fn().mockResolvedValue("/home/me/Music");
  backend = {
    getPathMappings: vi.fn().mockResolvedValue(EMPTY),
    discoverPathRoots: vi.fn((parent?: string) => Promise.resolve(parent === "E:/Music"
      ? [{ source: "E:/Music/Techno", tracks: 1, missing: 1, samples: [] }] : ROOTS)),
    previewPathMappings: vi.fn().mockResolvedValue(PREVIEW),
    savePathMappings: vi.fn((rules: PathRule[]) => Promise.resolve({ rules, overlaps: [], warning: null })),
    planMappedPathWrite: vi.fn().mockResolvedValue({ tracks: 2, samples: [], skipped: { noFile: 0, cloudShared: 0, unstorable: 0 } }),
    writeMappedPaths: vi.fn(),
  };
  __setBackend(backend as unknown as Backend);
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  __setBackend(null);
});

/** Locates the first missing folder. */
const addRule = () => click("Locate…");
const rows = (label: string) => [...host.querySelectorAll(`ul[aria-label='${label}'] > li`)];
const addByPath = async (source: string) => {
  await click("Add by path…");
  typeSource(source);
  await click("Choose folder…");
  await click("Add");
};

describe("PathMappings", () => {
  it("lists the missing folders, most tracks first, with no mappings by default", async () => {
    backend.discoverPathRoots.mockResolvedValue([ROOTS[1], { ...ROOTS[0], missing: 1290 }, { source: "D:/One", tracks: 1, missing: 1, samples: [] }]);
    await mount();
    expect(rows("Missing folders").map((row) => row.querySelector("span[title]")?.textContent)).toEqual(["E:/Music", "/Volumes/Old/Set", "D:/One"]);
    expect(rows("Missing folders").map((row) => row.textContent)).toEqual([
      expect.stringContaining("1,290 tracks missing"), expect.stringContaining("2 tracks missing"), expect.stringContaining("1 track missing"),
    ]);
    expect(host.textContent).toContain("No mappings yet.");
    expect(host.textContent).toContain("Folders without a mapping are still matched automatically.");
    expect(host.querySelector("[aria-label='Unsaved changes']")).toBeNull();
    expect(button("Write mapped paths to library…")).toBeUndefined();
    expect(backend.previewPathMappings).not.toHaveBeenCalled();
  });

  it("shows the first eight missing folders until asked for the rest", async () => {
    backend.discoverPathRoots.mockResolvedValue(Array.from({ length: 11 }, (_, i) => ({ source: `E:/${i}`, tracks: 1, missing: 1, samples: [] })));
    await mount();
    expect(rows("Missing folders")).toHaveLength(8);
    await click("Show all 11");
    expect(rows("Missing folders")).toHaveLength(11);
    await click("Show fewer");
    expect(rows("Missing folders")).toHaveLength(8);
  });

  it("shows the backend's warning about an unreadable file", async () => {
    backend.getPathMappings.mockResolvedValue({ ...EMPTY, warning: "The saved mappings file could not be read and was ignored." });
    await mount();
    expect(host.textContent).toContain("The saved mappings file could not be read and was ignored.");
  });

  it("maps a missing folder by picking where it is, and takes it off the missing list", async () => {
    await mount();
    expect(backend.discoverPathRoots).toHaveBeenCalledWith();
    await addRule();
    expect(pickFolder).toHaveBeenCalledWith("Choose the local folder");
    expect(rows("Path mappings")).toHaveLength(1);
    expect(rows("Path mappings")[0]?.textContent).toContain("E:/Music/home/me/Music3 tracks found · 1 track missing");
    expect(rows("Missing folders")).toHaveLength(1);
    expect(backend.savePathMappings).not.toHaveBeenCalled();
  });

  it("adds nothing when the folder dialog is cancelled", async () => {
    pickFolder.mockResolvedValue(null);
    await mount();
    await addRule();
    expect(host.textContent).toContain("No mappings yet.");
  });

  it("opens a missing folder to locate one inside it", async () => {
    await mount();
    await act(async () => { host.querySelector<HTMLButtonElement>("button[aria-label='Folders in E:/Music']")?.click(); await Promise.resolve(); });
    await flush();
    expect(backend.discoverPathRoots).toHaveBeenCalledWith("E:/Music");
    const inner = rows("Missing folders")[0]?.querySelector("ul li");
    expect(inner?.querySelector("span[title]")?.textContent).toBe("Techno");
    await act(async () => { inner?.querySelectorAll("button")[1]?.click(); await Promise.resolve(); });
    await flush();
    expect(backend.previewPathMappings).toHaveBeenLastCalledWith([{ source: "E:/Music/Techno", target: "/home/me/Music" }]);
  });

  it("adds a typed source, edits it and removes it", async () => {
    await mount();
    await addByPath("D:/Typed");
    expect(rows("Path mappings")[0]?.textContent).toContain("D:/Typed");
    await click("Edit");
    typeSource("D:/Other");
    pickFolder.mockResolvedValue("/home/me/Other");
    await click("Choose folder…");
    await click("Update");
    expect(backend.previewPathMappings).toHaveBeenLastCalledWith([{ source: "D:/Other", target: "/home/me/Other" }]);
    await click("Remove");
    expect(host.textContent).toContain("No mappings yet.");
  });

  it("refuses a duplicate source", async () => {
    await mount();
    await addRule();
    await addByPath("e:\\music\\");
    expect(host.textContent).toContain("A mapping for this source folder already exists.");
    expect(rows("Path mappings")).toHaveLength(1);
  });

  it("shows overlaps and says the more specific mapping is used", async () => {
    const broad = { source: "E:/Music", target: "/a" };
    const narrow = { source: "E:/Music/Techno", target: "/b" };
    backend.getPathMappings.mockResolvedValue({ rules: [broad, narrow], overlaps: [{ broad, narrow }], warning: null });
    backend.previewPathMappings.mockResolvedValue({ ...PREVIEW, perRule: [PREVIEW.perRule[0]!, PREVIEW.perRule[0]!], overlaps: [{ broad, narrow }] });
    await mount();
    expect(host.textContent).toContain("The more specific folder is used for its own tracks.");
    expect(host.textContent).toContain("E:/Music/Techno is used before E:/Music");
  });

  it("says what saving would do before it is done, and discards", async () => {
    await mount();
    await addRule();
    expect(backend.previewPathMappings).toHaveBeenLastCalledWith([{ source: "E:/Music", target: "/home/me/Music" }]);
    const pending = host.querySelector("[aria-label='Unsaved changes']");
    expect(pending?.textContent).toContain("Tracks found: 1 now, 4 after saving");
    expect(pending?.textContent).toContain("/home/me/Music/House/Alpha.mp3");
    await click("Discard");
    expect(host.textContent).toContain("No mappings yet.");
    expect(backend.savePathMappings).not.toHaveBeenCalled();
    expect(backend.writeMappedPaths).not.toHaveBeenCalled();
  });

  it("saves with Save and apply, then reads the missing folders again and offers the library write", async () => {
    await mount();
    await addRule();
    expect(button("Write mapped paths to library…")).toBeUndefined();
    backend.discoverPathRoots.mockResolvedValue([ROOTS[1]]);
    await click("Save and apply");
    expect(backend.savePathMappings).toHaveBeenCalledWith([{ source: "E:/Music", target: "/home/me/Music" }]);
    expect(backend.discoverPathRoots).toHaveBeenCalledTimes(2);
    expect(host.textContent).toContain("Your library was not changed.");
    expect(button("Write mapped paths to library…")?.disabled).toBe(false);
    await click("Remove");
    expect(button("Write mapped paths to library…")?.disabled).toBe(true);
    expect(backend.writeMappedPaths).not.toHaveBeenCalled();
  });

  it("shows a refused save as the backend said it", async () => {
    backend.savePathMappings.mockRejectedValue({ kind: "invalid", message: "Two mappings use the same source." });
    await mount();
    await addRule();
    await click("Save and apply");
    expect(host.textContent).toContain("Two mappings use the same source.");
  });

  it("disables the library write and says why when read-only or protected", async () => {
    backend.getPathMappings.mockResolvedValue({ rules: [{ source: "E:/Music", target: "/a" }], overlaps: [], warning: null });
    await mount({ readOnly: true, protectedLibrary: true });
    expect(button("Write mapped paths to library…")?.disabled).toBe(true);
    expect(host.textContent).toContain("Editing is locked by Library Protection.");
    act(() => root.unmount());
    root = createRoot(host);
    await mount({ readOnly: true });
    expect(host.textContent).toContain("Editing is locked while rekordbox is running.");
  });
});
