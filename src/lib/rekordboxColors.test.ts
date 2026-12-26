// @vitest-environment jsdom
import { beforeEach, describe, expect, it } from "vitest";
import { applyRekordboxColours, rekordboxViewColours } from "./rekordboxColors";
import { hotCueColour } from "./hotCueColours";
import { loadPreferences, savePreferences } from "./preferences";

describe("rekordbox view colours", () => {
  beforeEach(() => localStorage.clear());

  it("reads rekordbox3.settings' numbers and leaves unknown ones alone", () => {
    expect(rekordboxViewColours({ hotCueColorType: 1, waveformColorType: 1 })).toEqual({ hotCueColor: "cdj", waveformColor: "rgb" });
    expect(rekordboxViewColours({ hotCueColorType: 4, waveformColorType: 3 })).toEqual({ hotCueColor: "colorful", waveformColor: "3band" });
    expect(rekordboxViewColours({ hotCueColorType: 2, waveformColorType: 0 })).toEqual({ hotCueColor: "cold1", waveformColor: "blue" });
    expect(rekordboxViewColours({ hotCueColorType: 9, waveformColorType: 2 })).toEqual({});
    expect(rekordboxViewColours({ hotCueColorType: null, waveformColorType: null })).toEqual({});
  });

  it("takes rekordbox's colours, then keeps RBXport's own choice until rekordbox's changes", () => {
    applyRekordboxColours({ hotCueColorType: 1, waveformColorType: 0 });
    expect(loadPreferences().view).toMatchObject({ hotCueColor: "cdj", waveformColor: "blue" });

    const chosen = loadPreferences();
    savePreferences({ ...chosen, view: { ...chosen.view, hotCueColor: "cold2" } });
    applyRekordboxColours({ hotCueColorType: 1, waveformColorType: 0 });
    expect(loadPreferences().view.hotCueColor).toBe("cold2");

    applyRekordboxColours({ hotCueColorType: 4, waveformColorType: 0 });
    expect(loadPreferences().view).toMatchObject({ hotCueColor: "colorful", waveformColor: "blue" });
  });

  it("starts a COLORFUL install in rekordbox's CDJ, so uncoloured cues are green (#1374)", () => {
    expect(loadPreferences().view.hotCueColor).toBe("colorful");
    applyRekordboxColours({ hotCueColorType: 1, waveformColorType: null });
    const mode = loadPreferences().view.hotCueColor;
    expect(mode).toBe("cdj");
    expect(["A", "B", "C", "F"].map((letter) => hotCueColour(null, letter, false, mode)))
      .toEqual(Array<string>(4).fill("#28E214"));
  });

  it("keeps other preferences as they are", () => {
    const before = loadPreferences();
    savePreferences({ ...before, rekordbox: { ...before.rekordbox, syncBrowseSettings: false, syncColorSettings: true } });
    applyRekordboxColours({ hotCueColorType: 1, waveformColorType: null });
    const after = loadPreferences();
    expect(after.rekordbox.syncBrowseSettings).toBe(false);
    expect(after.view.waveformColor).toBe(before.view.waveformColor);
  });
});
