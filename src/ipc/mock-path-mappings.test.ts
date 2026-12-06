import { describe, expect, it } from "vitest";
import { createMockBackend } from "./backend-mock";

describe("mock path mappings (#1057)", () => {
  it("starts with no rules and lists unresolved roots, then child folders", async () => {
    const backend = createMockBackend({ trackCount: 20, writable: true });
    expect(await backend.getPathMappings()).toEqual({ rules: [], overlaps: [], warning: null });
    const roots = await backend.discoverPathRoots();
    expect(roots.map((root) => root.source)).toEqual(["/Volumes/Old/Set", "E:/Music"]);
    expect(roots.find((root) => root.source === "E:/Music")).toMatchObject({ tracks: 4, missing: 4 });
    expect((await backend.discoverPathRoots("E:/Music")).map((root) => root.source)).toEqual(["E:/Music/House", "E:/Music/Techno"]);
  });

  it("previews counts before and after without saving", async () => {
    const backend = createMockBackend({ trackCount: 20, writable: true });
    const preview = await backend.previewPathMappings([{ source: "E:/Music", target: "/Users/mock/Music/E" }]);
    expect(preview).toMatchObject({ total: 7, mapped: 4, foundBefore: 1, missingBefore: 6 });
    expect(preview.samples[0]).toEqual({ stored: "E:/Music/House/Alpha.mp3", local: "/Users/mock/Music/E/House/Alpha.mp3", found: true });
    expect(preview.perRule).toEqual([{ tracks: 4, found: 4, missing: 0 }]);
    expect(await backend.getPathMappings()).toMatchObject({ rules: [] });
  });

  it("saves, returns rules and overlaps, and refuses a duplicate source", async () => {
    const backend = createMockBackend({ trackCount: 20, writable: true });
    const broad = { source: "E:/Music", target: "/Users/mock/Music" };
    const narrow = { source: "E:/Music/Techno", target: "/Users/mock/Imported" };
    const state = await backend.savePathMappings([broad, narrow]);
    expect(state.overlaps).toEqual([{ broad, narrow }]);
    expect(await backend.getPathMappings()).toEqual(state);
    await expect(backend.savePathMappings([broad, { ...broad, target: "/x" }])).rejects.toThrow("same source");
    expect(await backend.getPathMappings()).toEqual(state);
  });

  it("plans and writes only on explicit confirmation, reporting counts", async () => {
    const backend = createMockBackend({ trackCount: 20, writable: true });
    await backend.savePathMappings([{ source: "E:/Music", target: "/Users/mock/Music" }]);
    const plan = await backend.planMappedPathWrite();
    expect(plan).toMatchObject({ tracks: 3, skipped: { noFile: 0, cloudShared: 1, unstorable: 0 } });
    await expect(backend.writeMappedPaths({ confirm: false, backup: true, expectedTracks: plan.tracks })).rejects.toThrow("confirmation");
    await expect(backend.writeMappedPaths({ confirm: true, backup: true, expectedTracks: 99 })).rejects.toThrow("expected 99");
    const report = await backend.writeMappedPaths({ confirm: true, backup: false, expectedTracks: plan.tracks });
    expect(report).toMatchObject({ written: 3, skipped: 0, backup: null });
    expect((await backend.writeMappedPaths({ confirm: true, backup: true, expectedTracks: 3 })).backup).toMatch(/\.zip$/);
  });

  it("refuses to write while the library is read-only", async () => {
    const backend = createMockBackend({ trackCount: 20 });
    await backend.savePathMappings([{ source: "E:/Music", target: "/Users/mock/Music" }]);
    await expect(backend.writeMappedPaths({ confirm: true, backup: true, expectedTracks: 3 })).rejects.toMatchObject({ kind: "readOnly" });
  });
});
