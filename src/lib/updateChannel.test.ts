import { describe, expect, it } from "vitest";

import { channelAllows, releaseNotesUrl } from "./updateChannel";

const NIGHTLY = "1.14.0-nightly.202612190300";

describe("update channels", () => {
  it("stable carries no nightly, and nightly carries both", () => {
    expect(channelAllows("stable", "1.14.0")).toBe(true);
    expect(channelAllows("stable", NIGHTLY)).toBe(false);
    expect(channelAllows("nightly", "1.14.0")).toBe(true);
    expect(channelAllows("nightly", NIGHTLY)).toBe(true);
  });

  it("a nightly's notes are on GitHub and a stable release's on the website", () => {
    expect(releaseNotesUrl("1.14.0")).toBe("https://rbxport.com/whats-new/#v1.14.0");
    expect(releaseNotesUrl(NIGHTLY)).toBe(`https://github.com/chrisle/rbxport/releases/tag/v${NIGHTLY}`);
    expect(releaseNotesUrl(null)).toBe("https://rbxport.com/whats-new/");
  });
});
