import { describe, expect, it } from "vitest";

import { DEFAULT_PREFERENCES, sanitisePreferences } from "@/lib/preferences";
import { tagWriteNotice, tagWriteOptions } from "./tagWrite";

const t = (text: string, values: Readonly<Record<string, string | number>> = {}) =>
  Object.entries(values).reduce((out, [name, value]) => out.replaceAll(`{${name}}`, String(value)), text);

describe("tagWriteOptions", () => {
  const selected = sanitisePreferences({ rekordbox: { audioTagFields: ["title", "key"] } });

  it("sends nothing to the files by default", () => {
    expect(tagWriteOptions(DEFAULT_PREFERENCES, "title")).toEqual({ writeMetadataTags: false });
  });

  it("sends writeback only for the selected field", () => {
    expect(tagWriteOptions(selected, "title").writeMetadataTags).toBe(true);
    expect(tagWriteOptions(selected, "key").writeMetadataTags).toBe(true);
    expect(tagWriteOptions(selected, "genre").writeMetadataTags).toBe(false);
  });

  it("never sends writeback while Library Protection is on", () => {
    const protectedLibrary = { ...selected, advanced: { ...selected.advanced, protectLibrary: true } };
    expect(tagWriteOptions(protectedLibrary, "title").writeMetadataTags).toBe(false);
  });

  it("keeps detected-key writeback independent of manual key edits", () => {
    const detectedOnly = sanitisePreferences({ rekordbox: { writeDetectedKey: true } });
    expect(tagWriteOptions(detectedOnly, "key").writeMetadataTags).toBe(false);
  });
});

describe("tagWriteNotice", () => {
  it("says nothing when every file was written, or the setting was off", () => {
    expect(tagWriteNotice(undefined, t)).toBe("");
    expect(tagWriteNotice({ generation: 1, tagWrite: { written: 2, unchanged: 0, skipped: [] } }, t)).toBe("");
  });

  it("names the files whose tags were not written, and does not claim them", () => {
    const skipped = [
      { name: "a.wav", reason: "its format has no tag writer here, so only the library has the change" },
      { name: "b.m4a", reason: "its format has no tag writer here, so only the library has the change" },
    ];
    const notice = tagWriteNotice({ tagWrite: { written: 1, unchanged: 0, skipped } }, t);
    expect(notice).toContain("Not written to the file's tags: a.wav (");
    expect(notice).toContain("b.m4a");
  });

  it("shortens a long list", () => {
    const skipped = Array.from({ length: 6 }, (_, i) => ({ name: `f${i}.wav`, reason: "r" }));
    const notice = tagWriteNotice({ tagWrite: { written: 0, unchanged: 0, skipped } }, t);
    expect(notice).toContain("f2.wav (r); and 3 more");
    expect(notice).not.toContain("f3.wav");
  });
});
