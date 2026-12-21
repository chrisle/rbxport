import { describe, expect, it, vi } from "vitest";

import {
  BPM_RANGES,
  bpmRangeLimits,
  browseListVars,
  browseScale,
  browseRowScale,
  browserKeyDisplay,
  BROWSE_SCALE_DEFAULT,
  DEFAULT_PREFERENCES,
  formatKey,
  quantizeFraction,
  sanitisePreferences,
  savePreferences,
  loadPreferences,
} from "./preferences";

describe("path mappings (#1057)", () => {
  it("keeps rules out of preferences: stored JSON written before them loads exactly as before", () => {
    const stored: Record<string, unknown> = { ...DEFAULT_PREFERENCES, advanced: { ...DEFAULT_PREFERENCES.advanced, protectLibrary: false } };
    const loaded = sanitisePreferences(stored);
    expect(sanitisePreferences(stored)).toEqual(loaded);
    expect(loaded).toEqual({ ...DEFAULT_PREFERENCES, advanced: { ...DEFAULT_PREFERENCES.advanced, protectLibrary: false } });
    expect(loaded.advanced.protectLibrary).toBe(false);
    expect(JSON.stringify(loaded)).not.toMatch(/pathMapping|pathRules/i);
    expect(Object.keys(sanitisePreferences({})).sort()).toEqual(Object.keys(DEFAULT_PREFERENCES).sort());
    expect(Object.keys(loaded).sort()).toEqual(Object.keys(DEFAULT_PREFERENCES).sort());
  });
});

describe("sanitisePreferences", () => {
  it("keeps the chosen output device and treats anything else as the system default (#799)", () => {
    expect(DEFAULT_PREFERENCES.audio.outputDevice).toBeNull();
    expect(sanitisePreferences({ audio: {} }).audio.outputDevice).toBeNull();
    expect(sanitisePreferences({ audio: { outputDevice: "alsa:hw:M4" } }).audio.outputDevice).toBe("alsa:hw:M4");
    for (const bad of ["", 3, {}, false, undefined]) {
      expect(sanitisePreferences({ audio: { outputDevice: bad } }).audio.outputDevice).toBeNull();
    }
  });
  it("enables rating imports for older settings and remembers explicit off choices", () => {
    expect(DEFAULT_PREFERENCES.usbExport).toMatchObject({ importButtonRatings: true });
    expect(sanitisePreferences({ usbExport: {} }).usbExport).toMatchObject({ importButtonRatings: true });
    expect(sanitisePreferences({ usbExport: { importButtonRatings: false } }).usbExport).toMatchObject({ importButtonRatings: false });
  });
  it("drops the old import-when-syncing choices: SYNC never imports (#199)", () => {
    const usb = sanitisePreferences({ usbExport: { importSettings: true, importHistory: true, importRatings: true } }).usbExport;
    expect(usb).not.toHaveProperty("importSettings");
    expect(usb).not.toHaveProperty("importHistory");
    expect(usb).not.toHaveProperty("importRatings");
  });
  it("enables rekordbox browse sync by default and remembers an explicit off choice", () => {
    expect(DEFAULT_PREFERENCES.rekordbox.syncBrowseSettings).toBe(true);
    expect(sanitisePreferences({ view: {} }).rekordbox.syncBrowseSettings).toBe(true);
    expect(sanitisePreferences({ rekordbox: { syncBrowseSettings: "no" } }).rekordbox.syncBrowseSettings).toBe(true);
    expect(sanitisePreferences({ rekordbox: { syncBrowseSettings: false } }).rekordbox.syncBrowseSettings).toBe(false);
  });
  it("protects a new library without making existing users read-only", () => {
    expect(DEFAULT_PREFERENCES.advanced.protectLibrary).toBe(true);
    expect(sanitisePreferences({ view: { tooltips: true } }).advanced.protectLibrary).toBe(false);
    expect(sanitisePreferences({ advanced: { protectLibrary: false } }).advanced.protectLibrary).toBe(false);
    expect(sanitisePreferences({ advanced: { protectLibrary: true } }).advanced.protectLibrary).toBe(true);
  });

  it("preserves the BPM-change visibility preference and enables it for older settings", () => {
    expect(sanitisePreferences({view: {showBpmChanges: false}}).view.showBpmChanges).toBe(false);
    expect(sanitisePreferences({view: {}}).view.showBpmChanges).toBe(true);
  });
  it("keeps a supported locale and rejects unknown ones", () => {
    expect(sanitisePreferences({ view: { locale: "ja" } }).view.locale).toBe("ja");
    expect(sanitisePreferences({ view: { locale: "xx" } }).view.locale).toBe("en");
  });
  it("keeps the LINK key-sort choice and defaults invalid or older settings to musical", () => {
    expect(sanitisePreferences({djSystem: {linkKeySort: "alphabetical"}}).djSystem.linkKeySort).toBe("alphabetical");
    expect(sanitisePreferences({djSystem: {linkKeySort: "invalid"}}).djSystem.linkKeySort).toBe("musical");
  });
  it("leaves automatic LINK joining off unless it is explicitly enabled", () => {
    expect(DEFAULT_PREFERENCES.djSystem.autoJoinLink).toBe(false);
    expect(sanitisePreferences({ djSystem: {} }).djSystem.autoJoinLink).toBe(false);
    expect(sanitisePreferences({ djSystem: { autoJoinLink: "yes" } }).djSystem.autoJoinLink).toBe(false);
    expect(sanitisePreferences({ djSystem: { autoJoinLink: true } }).djSystem.autoJoinLink).toBe(true);
  });
  it("leaves automatic analysis off unless it is explicitly enabled", () => {
    expect(DEFAULT_PREFERENCES.analysis.auto).toBe(false);
    expect(sanitisePreferences({ analysis: {} }).analysis.auto).toBe(false);
    expect(sanitisePreferences({ analysis: { auto: "yes" } }).analysis.auto).toBe(false);
    expect(sanitisePreferences({ analysis: { auto: true } }).analysis.auto).toBe(true);
  });

  it("leaves the first-beat memory cue off unless it is explicitly enabled", () => {
    expect(DEFAULT_PREFERENCES.analysis.firstBeatCue).toBe(false);
    expect(sanitisePreferences({ analysis: { firstBeatCue: "yes" } }).analysis.firstBeatCue).toBe(false);
    expect(sanitisePreferences({ analysis: { firstBeatCue: true } }).analysis.firstBeatCue).toBe(true);
    // "Write the value to the ID3 tag" is off until asked for, as rekordbox's
    // `writeKeyInTag` is (#204).
    expect(DEFAULT_PREFERENCES.analysis.writeKeyTag).toBe(false);
    expect(sanitisePreferences({ analysis: { writeKeyTag: "yes" } }).analysis.writeKeyTag).toBe(false);
    expect(sanitisePreferences({ analysis: { writeKeyTag: true } }).analysis.writeKeyTag).toBe(true);
  });

  it("leaves Add My Tag to the Comments off until it is switched on", () => {
    // rekordbox's `writeMytag` defaults to off (#605).
    expect(DEFAULT_PREFERENCES.advanced.myTagComments).toBe(false);
    expect(sanitisePreferences({ advanced: { myTagComments: "yes" } }).advanced.myTagComments).toBe(false);
    expect(sanitisePreferences({ advanced: { myTagComments: true } }).advanced.myTagComments).toBe(true);
  });

  it("leaves audio-file tag writing off for fresh and existing users until it is switched on (#1238)", () => {
    expect(DEFAULT_PREFERENCES.advanced.writeMetadataTags).toBe(false);
    // Nothing stored: a fresh user.
    expect(sanitisePreferences({}).advanced.writeMetadataTags).toBe(false);
    // Preferences saved by a version without the setting: the section is
    // there, the key is not, and the user stays off after the upgrade.
    const upgraded = sanitisePreferences({ advanced: { protectLibrary: false, myTagComments: true, doubleClickToEdit: true } });
    expect(upgraded.advanced.writeMetadataTags).toBe(false);
    expect(upgraded.advanced.myTagComments).toBe(true);
    // Anything but a stored true is off.
    for (const stored of ["yes", 1, null, "true", {}]) {
      expect(sanitisePreferences({ advanced: { writeMetadataTags: stored } }).advanced.writeMetadataTags).toBe(false);
    }
    expect(sanitisePreferences({ advanced: { writeMetadataTags: true } }).advanced.writeMetadataTags).toBe(true);
    // And it survives a save and load.
    const on = sanitisePreferences({ advanced: { writeMetadataTags: true } });
    expect(sanitisePreferences({ ...on }).advanced.writeMetadataTags).toBe(true);
  });

  it("analyses the key unless Analyze key is switched off", () => {
    expect(DEFAULT_PREFERENCES.analysis.detectKey).toBe(true);
    expect(sanitisePreferences({ analysis: { detectKey: "no" } }).analysis.detectKey).toBe(true);
    expect(sanitisePreferences({ analysis: { detectKey: false } }).analysis.detectKey).toBe(false);
  });

  it("offers rekordbox's ten BPM ranges with 70-180 the default", () => {
    expect(BPM_RANGES).toEqual(["70-180", "48-95", "58-115", "68-135", "78-155", "88-175", "98-195", "108-215", "118-235", "128-255"]);
    expect(DEFAULT_PREFERENCES.analysis.bpmRange).toBe("70-180");
    expect(sanitisePreferences({ analysis: { bpmRange: "118-236" } }).analysis.bpmRange).toBe("70-180");
    expect(sanitisePreferences({ analysis: { bpmRange: "108-215" } }).analysis.bpmRange).toBe("108-215");
    expect(bpmRangeLimits("128-255")).toEqual({ minBpm: 128, maxBpm: 255 });
  });

  it("keeps the browser key-sort choice and preserves the old display-based ordering", () => {
    expect(sanitisePreferences({view: {keySort: "musical"}}).view.keySort).toBe("musical");
    expect(sanitisePreferences({view: {keySort: "invalid"}}).view.keySort).toBe("alphabetical");
    expect(sanitisePreferences({view: {keyDisplay: "classic"}}).view.keySort).toBe("alphabetical");
    expect(sanitisePreferences({view: {keyDisplay: "alphanumeric"}}).view.keySort).toBe("musical");
  });
  it("gives the defaults for nothing, garbage, and a wrong shape", () => {
    expect(sanitisePreferences(undefined)).toEqual(DEFAULT_PREFERENCES);
    expect(sanitisePreferences("view")).toEqual(DEFAULT_PREFERENCES);
    expect(sanitisePreferences({ view: 3, advanced: [] })).toEqual(DEFAULT_PREFERENCES);
  });

  it.each([[0, 12], [1, 12], [2, 16], [3, 24], [4, 32], [20, 20]])(
    "reads stored sidebar icon size %i as %i px",
    (stored, pixels) => {
      expect(sanitisePreferences({ view: { browseIconSize: stored } }).view.browseIconSize).toBe(pixels);
    },
  );

  it("gives the tree the stored Line Space until it has its own", () => {
    const lineSpaces = (view: unknown) => {
      const out = sanitisePreferences({ view }).view;
      return [out.treeLineSpace, out.browseLineSpace];
    };
    expect(lineSpaces({ browseLineSpace: 4 })).toEqual([4, 4]);
    expect(lineSpaces({ browseLineSpace: 4, treeLineSpace: 0 })).toEqual([0, 4]);
    expect(lineSpaces({ treeLineSpace: 0 })).toEqual([0, BROWSE_SCALE_DEFAULT]);
    expect(lineSpaces({})).toEqual([BROWSE_SCALE_DEFAULT, BROWSE_SCALE_DEFAULT]);
  });

  it("keeps every valid choice and replaces each bad one on its own", () => {
    const stored = {
      view: {
        tooltips: false,
        browseFontSize: 4,
        browseLineSpace: 9,
        keyDisplay: "alphanumeric",
        keySort: "alphabetical",
        overviewWaveform: "full",
        explorer: "yes",
      },
      analysis: { auto: false },
      djSystem: { waveformColor: "rgb", subColumn: 5.5, categories: [{ id: 1 }], linkInterface: "" },
      advanced: {
        relocateFolders: ["/a", "", 3, "/b"],
        syncType: "bpm",
        quantizeBeat: "1/16",
        protectLibrary: true,
      },
    };
    const out = sanitisePreferences(stored);
    expect(out.view.tooltips).toBe(false);
    expect(out.view.browseFontSize).toBe(4);
    expect(out.view.browseLineSpace).toBe(BROWSE_SCALE_DEFAULT);
    expect(out.view.keyDisplay).toBe("alphanumeric");
    expect(out.view.keySort).toBe("alphabetical");
    expect(out.view.overviewWaveform).toBe("full");
    expect(out.view.explorer).toBe(true);
    expect(out.analysis.auto).toBe(false);
    expect(out.djSystem.waveformColor).toBe("rgb");
    expect(out.djSystem.subColumn).toBeNull();
    // A row that is not a row means the reference rows, not a broken list.
    expect(out.djSystem.categories).toBeNull();
    // An empty interface name is no choice: LINK picks for itself.
    expect(out.djSystem.linkInterface).toBeNull();
    expect(sanitisePreferences({ djSystem: { linkInterface: "en11" } }).djSystem.linkInterface).toBe("en11");
    expect(out.advanced.relocateFolders).toEqual(["/a", "/b"]);
    expect(out.advanced.syncType).toBe("bpm");
    expect(out.advanced.quantizeBeat).toBe("1/1");
    expect(out.advanced.protectLibrary).toBe(true);
  });

  it("searches Music, Video and Desktop by default, as rekordbox does", () => {
    // [OBS rekordbox 7.2.19 static] defaults 1, 1, 1 and 0 at 0x1037bbacc.
    const fresh = sanitisePreferences({ advanced: {} }).advanced;
    expect([fresh.relocateMusic, fresh.relocateVideo, fresh.relocateDesktop, fresh.relocateUserFolders])
      .toEqual([true, true, true, false]);
    const kept = sanitisePreferences({
      advanced: { relocateMusic: false, relocateVideo: false, relocateDesktop: false, relocateUserFolders: true },
    }).advanced;
    expect([kept.relocateMusic, kept.relocateVideo, kept.relocateDesktop, kept.relocateUserFolders])
      .toEqual([false, false, false, true]);
    // Folders saved before the box existed stay searched.
    expect(sanitisePreferences({ advanced: { relocateFolders: ["/a"] } }).advanced.relocateUserFolders).toBe(true);
  });

  it("keeps the iTunes Library File across restarts, and only a path (#1375)", () => {
    const path = "D:/Music/iTunes/iTunes Music Library.xml";
    expect(sanitisePreferences({ advanced: { itunesLibrary: ` ${path} ` } }).advanced.itunesLibrary).toBe(path);
    expect(sanitisePreferences({ advanced: { itunesLibrary: 7 } }).advanced.itunesLibrary).toBe("");
    expect(sanitisePreferences({}).advanced.itunesLibrary).toBe("");
    let saved: string | null = null;
    vi.stubGlobal("localStorage", { getItem: () => saved, setItem: (_key: string, value: string) => { saved = value; } });
    try {
      savePreferences({ ...DEFAULT_PREFERENCES, advanced: { ...DEFAULT_PREFERENCES.advanced, itunesLibrary: path } });
      expect(loadPreferences().advanced.itunesLibrary).toBe(path);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("keeps the search-folder list as a list, so a folder with a semicolon stays one folder (#454)", () => {
    // [OBS rekordbox 7.2.19 static] rekordbox joins `AutoRelocateSearchPaths`
    // with `;` and splits it back, so such a name becomes two entries
    // [hypothesis]. rbxport stores a JSON array and is not subject to that.
    const folders = ["/Volumes/a;b/Music", "/Volumes/c"];
    const saved = JSON.stringify({ advanced: { relocateFolders: folders } });
    const out = sanitisePreferences(JSON.parse(saved));
    expect(out.advanced.relocateFolders).toEqual(folders);
  });

  it("restoring the four boxes' defaults leaves the folder list alone (#454)", () => {
    // [OBS rekordbox 7.2.19 static, `DetailAutoRelocate::reset`] reset sets
    // the four toggles to 1, 1, 1, 0 and does not clear the folder list.
    // The Advanced reset stores the resulting object with the
    // four defaults and a folder list, which must read back with both intact.
    const out = sanitisePreferences({
      advanced: {
        relocateFolders: ["/Volumes/Tunes"],
        relocateMusic: true,
        relocateVideo: true,
        relocateDesktop: true,
        relocateUserFolders: false,
      },
    }).advanced;
    expect([out.relocateMusic, out.relocateVideo, out.relocateDesktop, out.relocateUserFolders])
      .toEqual([true, true, true, false]);
    expect(out.relocateFolders).toEqual(["/Volumes/Tunes"]);
  });

  it("checks for updates unless the store plainly says not to", () => {
    // A store written before the switch existed has no such key.
    expect(sanitisePreferences({ advanced: {} }).advanced.checkUpdates).toBe(true);
    expect(sanitisePreferences({ advanced: { checkUpdates: "no" } }).advanced.checkUpdates).toBe(true);
    expect(sanitisePreferences({ advanced: { checkUpdates: 0 } }).advanced.checkUpdates).toBe(true);
    expect(sanitisePreferences({ advanced: { checkUpdates: false } }).advanced.checkUpdates).toBe(false);
    expect(sanitisePreferences({ advanced: {} }).advanced.updateFrequency).toBe("start");
  });

  it("keeps everyone on stable updates unless nightly was chosen", () => {
    expect(sanitisePreferences({ advanced: { checkUpdates: true } }).advanced.updateChannel).toBe("stable");
    expect(sanitisePreferences({ advanced: { updateChannel: "beta" } }).advanced.updateChannel).toBe("stable");
    expect(sanitisePreferences({ advanced: { updateChannel: "nightly" } }).advanced.updateChannel).toBe("nightly");
  });



  it("asks before copying a device playlist's missing tracks by default and keeps each stored choice (#568)", () => {
    expect(DEFAULT_PREFERENCES.advanced.deviceImportMissing).toBe("ask");
    expect(sanitisePreferences({ advanced: {} }).advanced.deviceImportMissing).toBe("ask");
    expect(sanitisePreferences({ advanced: { deviceImportMissing: "skip" } }).advanced.deviceImportMissing).toBe("ask");
    expect(sanitisePreferences({ advanced: { deviceImportMissing: "copy" } }).advanced.deviceImportMissing).toBe("copy");
    for (const choice of ["copy", "ask", "matched", "cancel"] as const) {
      expect(sanitisePreferences({ advanced: { deviceImportMissing: choice } }).advanced.deviceImportMissing).toBe(choice);
    }
  });

  it("imports a same-named dropped folder as a copy by default and keeps each other choice (#355)", () => {
    expect(DEFAULT_PREFERENCES.advanced.folderDropClash).toBe("copy");
    expect(sanitisePreferences({ advanced: {} }).advanced.folderDropClash).toBe("copy");
    expect(sanitisePreferences({ advanced: { folderDropClash: "merge" } }).advanced.folderDropClash).toBe("copy");
    for (const choice of ["copy", "replace", "keep", "ask"] as const) {
      expect(sanitisePreferences({ advanced: { folderDropClash: choice } }).advanced.folderDropClash).toBe(choice);
    }
  });

  it("creates database folders on a blank drive unless the store plainly says not to", () => {
    expect(sanitisePreferences({ djSystem: {} }).djSystem.createDatabaseFolders).toBe(true);
    expect(sanitisePreferences({ djSystem: { createDatabaseFolders: "no" } }).djSystem.createDatabaseFolders).toBe(true);
    expect(sanitisePreferences({ djSystem: { createDatabaseFolders: false } }).djSystem.createDatabaseFolders).toBe(false);
  });

  it("keeps stored rows when every one is a row", () => {
    const rows = [{ id: 1, menuItem: 1, name: "GENRE", seq: 1, visible: true }];
    expect(sanitisePreferences({ djSystem: { categories: rows } }).djSystem.categories).toEqual(rows);
  });
});

describe("formatKey", () => {
  it("shows the library's name, or the Camelot code when asked", () => {
    expect(formatKey("Ebm", "classic")).toBe("Ebm");
    expect(formatKey("Ebm", "alphanumeric")).toBe("2A");
    expect(formatKey("C", "alphanumeric")).toBe("8B");
    expect(formatKey("12A", "classic")).toBe("Dbm");
    expect(formatKey("12A", "alphanumeric")).toBe("12A");
    // A key the wheel does not know is shown as it is, not hidden.
    expect(formatKey("Unknown", "alphanumeric")).toBe("Unknown");
    expect(formatKey("", "alphanumeric")).toBe("");
  });

  it("preserves the stored label and remembers the notation when the override is disabled", () => {
    const view = sanitisePreferences({ view: { keyDisplay: "alphanumeric", databaseKeyDisplay: true } }).view;
    for (const key of ["Ebm", "2A", "Unrecognized Label", ""]) {
      expect(formatKey(key, browserKeyDisplay(view))).toBe(key);
    }
    expect(formatKey("Ebm", browserKeyDisplay({ ...view, databaseKeyDisplay: false }))).toBe("2A");
    expect(sanitisePreferences({}).view.databaseKeyDisplay).toBe(false);
  });
});

describe("the sliders and the quantize value", () => {
  it("scale from the measured size in the middle", () => {
    expect(browseScale(BROWSE_SCALE_DEFAULT)).toBe(1);
    expect(browseScale(0)).toBeLessThan(1);
    expect(browseScale(4)).toBeGreaterThan(1);
    expect(browseScale(99)).toBe(1);
  });

  it("turn a beat value into a fraction of a beat", () => {
    expect(quantizeFraction("1/1")).toBe(1);
    expect(quantizeFraction("1/2")).toBe(0.5);
    expect(quantizeFraction("1/8")).toBe(0.125);
  });
});

 it("defaults Import to cues, history and ratings and preserves saved choices", () => {
  expect(sanitisePreferences({}).usbExport).toEqual({ xdjR1Support: false, deleteUnlistedMusic: false, maximumCompatibility: false, conversionFormat: "wav", verifyAllFiles: false, hideItunes: false, importButtonCues: true, importButtonHistory: true, importButtonSettings: false, importButtonRatings: true });
  expect(sanitisePreferences({ usbExport: { importButtonHistory: false, importButtonRatings: false } }).usbExport).toEqual({ xdjR1Support: false, deleteUnlistedMusic: false, maximumCompatibility: false, conversionFormat: "wav", verifyAllFiles: false, hideItunes: false, importButtonCues: true, importButtonHistory: false, importButtonSettings: false, importButtonRatings: false });
  expect(sanitisePreferences({ usbExport: { importButtonCues: false, importButtonSettings: true } }).usbExport).toMatchObject({ importButtonCues: false, importButtonHistory: true, importButtonSettings: true });
});

it("requires an explicit boolean to enable USB music cleanup", () => {
  expect(sanitisePreferences({ usbExport: { deleteUnlistedMusic: true } }).usbExport.deleteUnlistedMusic).toBe(true);
  expect(sanitisePreferences({ usbExport: { deleteUnlistedMusic: "true" } }).usbExport.deleteUnlistedMusic).toBe(false);
});

it("defaults compatibility conversion to off and WAV, and preserves AIFF and MP3 selections", () => {
  const defaults = sanitisePreferences({}).usbExport;
  expect(defaults.maximumCompatibility).toBe(false);
  expect(defaults.conversionFormat).toBe("wav");
  expect(sanitisePreferences({ usbExport: { maximumCompatibility: true, conversionFormat: "mp3" } }).usbExport)
    .toMatchObject({ maximumCompatibility: true, conversionFormat: "mp3" });
  expect(sanitisePreferences({ usbExport: { maximumCompatibility: true, conversionFormat: "aiff" } }).usbExport)
    .toMatchObject({ maximumCompatibility: true, conversionFormat: "aiff" });
  expect(sanitisePreferences({ usbExport: { maximumCompatibility: "yes", conversionFormat: "flac" } }).usbExport)
    .toMatchObject({ maximumCompatibility: false, conversionFormat: "wav", importButtonCues: true, importButtonHistory: true, importButtonSettings: false, importButtonRatings: true });
});

describe("browseListVars", () => {
  it("scales row height and font size from the Browse sliders", () => {
    const v = { browseFontSize: 4, treeLineSpace: 0, browseBold: true };
    const vars = browseListVars(v, 25);
    expect(vars["--s-row-height"]).toBe("20px");
    expect(vars["--f-size-ui"]).toBe("calc(1.3 * var(--f-size-ui-base))");
    expect(vars["--browse-weight"]).toBe(700);
  });
  it("is the measured size at the default stops", () => {
    const vars = browseListVars(
      { browseFontSize: BROWSE_SCALE_DEFAULT, treeLineSpace: BROWSE_SCALE_DEFAULT, browseBold: false },
      25,
    );
    expect(vars["--s-row-height"]).toBe("25px");
    expect(vars["--browse-weight"]).toBe(400);
  });
});

// Issue 540: rekordbox 7.2.19 keeps the Playback time setting in 1–60
// seconds, 60 by default, and reads anything else as the default
// (`SettingIF::getCurrentPlayedTime` @0x1015d43f8).
it("keeps the Playback time setting in rekordbox's 1 to 60 seconds, 60 by default", () => {
  expect(DEFAULT_PREFERENCES.advanced.playbackTime).toBe(60);
  expect(sanitisePreferences({}).advanced.playbackTime).toBe(60);
  expect(sanitisePreferences({ advanced: { playbackTime: 1 } }).advanced.playbackTime).toBe(1);
  expect(sanitisePreferences({ advanced: { playbackTime: 30 } }).advanced.playbackTime).toBe(30);
  for (const stored of [0, 61, 12.5, "30", null]) {
    expect(sanitisePreferences({ advanced: { playbackTime: stored } }).advanced.playbackTime).toBe(60);
  }
});

it("persists the global R1 preference and defaults old settings to off", () => {
  expect(sanitisePreferences({}).usbExport.xdjR1Support).toBe(false);
  expect(sanitisePreferences({ usbExport: { xdjR1Support: true } }).usbExport.xdjR1Support).toBe(true);
  expect(sanitisePreferences({ usbExport: { xdjR1Support: "true" } }).usbExport.xdjR1Support).toBe(false);
  let saved: string | null = null;
  vi.stubGlobal("localStorage", { getItem: () => saved, setItem: (_key: string, value: string) => { saved = value; } });
  try {
    savePreferences(sanitisePreferences({ usbExport: { xdjR1Support: true } }));
    expect(loadPreferences().usbExport.xdjR1Support).toBe(true);
    savePreferences(sanitisePreferences({ usbExport: { xdjR1Support: false } }));
    expect(loadPreferences().usbExport.xdjR1Support).toBe(false);
  } finally {
    vi.unstubAllGlobals();
  }

});

describe("browseRowScale (#575 rig capture of rekordbox 7.2.14)", () => {
  it("is 1 at both default stops and matches the captured pixel ratios within 0.02", () => {
    expect(browseRowScale(BROWSE_SCALE_DEFAULT, BROWSE_SCALE_DEFAULT)).toBe(1);
    // Font Size 4 vs default at smallest Line Space: 43px / 23px.
    expect(browseRowScale(4, BROWSE_SCALE_DEFAULT)).toBeCloseTo(43 / 23, 1);
    expect(Math.abs(browseRowScale(4, 2) - 43 / 23)).toBeLessThan(0.02);
    expect(Math.abs(browseRowScale(0, 2) - 15 / 23)).toBeLessThan(0.02);
    // Line Space 4 vs 0: 22px / 15px.
    expect(Math.abs(browseRowScale(2, 4) / browseRowScale(2, 0) - 22 / 15)).toBeLessThan(0.02);
    expect(browseRowScale(99, 99)).toBe(1);
  });
});
