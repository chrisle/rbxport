import { describe, expect, it } from "vitest";

import { DEFAULT_PREFERENCES, sanitisePreferences } from "@/lib/preferences";
import { tagWriteNotice, tagWriteOptions } from "./tagWrite";

const t = (text: string, values: Readonly<Record<string, string | number>> = {}) =>
  Object.entries(values).reduce((out, [name, value]) => out.replaceAll(`{${name}}`, String(value)), text);

describe("tagWriteOptions", () => {
  const on = sanitisePreferences({ advanced: { writeMetadataTags: true, protectLibrary: false } });

  it("sends nothing to the files by default", () => {
    expect(tagWriteOptions(DEFAULT_PREFERENCES, "title")).toEqual({ writeKeyTag: false, writeMetadataTags: false });
  });

  it("sends the metadata setting for every field once it is on", () => {
    expect(tagWriteOptions(on, "title").writeMetadataTags).toBe(true);
    expect(tagWriteOptions(on, "genre").writeMetadataTags).toBe(true);
  });

  it("never sends it while Library Protection is on, whatever is stored", () => {
    const protectedLibrary = sanitisePreferences({ advanced: { writeMetadataTags: true, protectLibrary: true } });
    expect(tagWriteOptions(protectedLibrary, "title").writeMetadataTags).toBe(false);
  });

  it("keeps the key's own setting to the key field", () => {
    const keyOnly = sanitisePreferences({ analysis: { writeKeyTag: true } });
    expect(tagWriteOptions(keyOnly, "key")).toEqual({ writeKeyTag: true, writeMetadataTags: false });
    expect(tagWriteOptions(keyOnly, "title").writeKeyTag).toBe(false);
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
