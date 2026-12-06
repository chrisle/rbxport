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

async function addRule(source = "E:/Music") {
  await click("Add mapping…");
  await click(`Use this source`); // first discovered root
  if (source !== "E:/Music") typeSource(source);
  await click("Choose folder…");
  await click("Add");
}

describe("PathMappings", () => {
  it("has no rules by default and says mappings are local and non-destructive", async () => {
    await mount();
    expect(host.textContent).toContain("No mappings. Automatic mapping is used for every track.");
    expect(host.textContent).toContain("Stored library paths are not changed, and mappings apply only on this computer.");
    expect(host.textContent).toContain("Automatic mapping keeps working for everything a mapping does not cover.");
    expect(backend.previewPathMappings).not.toHaveBeenCalled();
  });

  it("shows the backend's warning about an unreadable file", async () => {
    backend.getPathMappings.mockResolvedValue({ ...EMPTY, warning: "The saved mappings file could not be read and was ignored." });
    await mount();
    expect(host.textContent).toContain("The saved mappings file could not be read and was ignored.");
  });

  it("pre-populates Add from the discovered roots and takes the local folder from the picker", async () => {
    await mount();
    await click("Add mapping…");
    expect(backend.discoverPathRoots).toHaveBeenCalledWith();
    const listed = [...host.querySelectorAll("li strong")].map((el) => el.textContent);
    expect(listed).toEqual(["E:/Music", "/Volumes/Old/Set"]);
    expect(host.textContent).toContain("4 tracks, 4 missing");
    expect(host.textContent).toContain("E:/Music/House/Alpha.mp3");
    await click("Use this source");
    expect(host.querySelector<HTMLInputElement>('input[aria-label="Source folder"]')?.value).toBe("E:/Music");
    await click("Choose folder…");
    expect(pickFolder).toHaveBeenCalledWith("Choose the local folder");
    expect(host.querySelector<HTMLInputElement>('input[aria-label="Local folder"]')?.value).toBe("/home/me/Music");
    await click("Add");
    expect(host.textContent).toContain("E:/Music");
    expect(host.textContent).toContain("/home/me/Music");
    expect(backend.savePathMappings).not.toHaveBeenCalled();
  });

  it("lets a typed source be added and expands a root to add a narrower rule", async () => {
    await mount();
    await addRule();
    await click("Add mapping…");
    await click("Show folders");
    expect(backend.discoverPathRoots).toHaveBeenCalledWith("E:/Music");
    const uses = [...host.querySelectorAll("button")].filter((b) => b.textContent === "Use this source");
    await act(async () => { uses[1]?.click(); await Promise.resolve(); });
    expect(host.querySelector<HTMLInputElement>('input[aria-label="Source folder"]')?.value).toBe("E:/Music/Techno");
    typeSource("D:/Typed");
    expect(host.querySelector<HTMLInputElement>('input[aria-label="Source folder"]')?.value).toBe("D:/Typed");
  });

  it("edits and removes rules", async () => {
    await mount();
    await addRule();
    await click("Edit");
    typeSource("E:/Other");
    pickFolder.mockResolvedValue("/home/me/Other");
    await click("Choose folder…");
    await click("Update");
    expect(host.textContent).toContain("E:/Other");
    expect(host.textContent).not.toContain("E:/Music");
    await click("Remove");
    expect(host.textContent).toContain("No mappings.");
  });

  it("refuses a duplicate source", async () => {
    await mount();
    await addRule();
    await click("Add mapping…");
    typeSource("e:\\music\\");
    await click("Choose folder…");
    await click("Add");
    expect(host.textContent).toContain("A mapping for this source folder already exists.");
    expect(host.querySelectorAll("ul[aria-label='Path mappings'] > li")).toHaveLength(1);
  });

  it("shows overlaps and says the narrower mapping wins", async () => {
    const broad = { source: "E:/Music", target: "/a" };
    const narrow = { source: "E:/Music/Techno", target: "/b" };
    backend.getPathMappings.mockResolvedValue({ rules: [broad, narrow], overlaps: [{ broad, narrow }], warning: null });
    backend.previewPathMappings.mockResolvedValue({ ...PREVIEW, perRule: [PREVIEW.perRule[0]!, PREVIEW.perRule[0]!], overlaps: [{ broad, narrow }] });
    await mount();
    expect(host.textContent).toContain("the more specific (narrower) mapping wins for its tracks");
    expect(host.textContent).toContain("E:/Music/Techno → /b wins over E:/Music → /a");
  });

  it("previews the draft before saving and does not save", async () => {
    await mount();
    await addRule();
    expect(backend.previewPathMappings).toHaveBeenLastCalledWith([{ source: "E:/Music", target: "/home/me/Music" }]);
    await click("Preview");
    const panel = host.querySelector("section[aria-label='Preview']");
    expect(panel?.textContent).toContain("/home/me/Music/House/Alpha.mp3");
    expect(panel?.textContent).toContain("4 of 7 tracks are covered by a mapping: 3 found, 1 missing.");
    expect(panel?.textContent).toMatch(/Found\s*14/);
    expect(panel?.textContent).toMatch(/Missing\s*63/);
    expect(backend.savePathMappings).not.toHaveBeenCalled();
    expect(backend.writeMappedPaths).not.toHaveBeenCalled();
  });

  it("saves the rules with Save and apply, a different button from the library write", async () => {
    await mount();
    await addRule();
    expect(button("Write mapped paths to library…")?.disabled).toBe(true);
    await click("Save and apply");
    expect(backend.savePathMappings).toHaveBeenCalledWith([{ source: "E:/Music", target: "/home/me/Music" }]);
    expect(host.textContent).toContain("Stored library paths were not changed.");
    const write = button("Write mapped paths to library…");
    expect(write).not.toBe(button("Save and apply"));
    expect(write?.disabled).toBe(false);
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
