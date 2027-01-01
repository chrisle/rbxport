import { describe, expect, it } from "vitest";

import {
  actionFor, beatLoopLength, BINDINGS, chordFromEvent, describeChord, dispatch, FIXED_JUMPS, fixedJump, hotCuePad,
  isTyping, detectPlatform, eqKillBand, matchBinding, memoryCueNumber, menuAccelerator, platformLabel, sameChord, type Platform,
} from "./shortcuts";

const MAC: Platform = { mac: true };
const WIN: Platform = { mac: false };

describe("actionFor", () => {
  it("uses Command on macOS and Control elsewhere", () => {
    expect(actionFor({ key: "f", metaKey: true }, MAC)).toBe("focusSearch");
    expect(actionFor({ key: "f", ctrlKey: true }, WIN)).toBe("focusSearch");
  });

  it("reveals the selected file with the platform modifier and respects typing and overrides", () => {
    expect(dispatch({ key: "r", metaKey: true }, MAC, null)).toBe("showInFinder");
    expect(dispatch({ key: "r", ctrlKey: true }, WIN, null)).toBe("showInFinder");
    expect(dispatch({ key: "r", metaKey: true }, MAC, { tagName: "INPUT" })).toBeNull();
    expect(dispatch({ key: "r", metaKey: true }, MAC, null, { showInFinder: { key: "" } })).toBeNull();
    expect(dispatch({ key: "e", metaKey: true }, MAC, null, { showInFinder: { key: "e", metaKey: true } })).toBe("showInFinder");
    expect(actionFor({ key: "r" }, MAC)).toBe("reloop");
  });

  it("does not fire on the other platform's modifier", () => {
    // Control-A on a Mac moves the caret to the start of the line; taking it
    // over would break that everywhere in the app.
    expect(actionFor({ key: "a", ctrlKey: true }, MAC)).toBeNull();
    expect(actionFor({ key: "f", ctrlKey: true }, MAC)).toBeNull();
    expect(actionFor({ key: "a", metaKey: true }, WIN)).toBeNull();
  });

  it("does not fire when both modifiers are held", () => {
    expect(actionFor({ key: "a", metaKey: true, ctrlKey: true }, MAC)).toBeNull();
    expect(actionFor({ key: "a", metaKey: true, ctrlKey: true }, WIN)).toBeNull();
  });

  it("is not case sensitive about the letter", () => {
    // Shift is not held, but some layouts report an uppercase key anyway.
    expect(actionFor({ key: "F", metaKey: true }, MAC)).toBe("focusSearch");
    expect(actionFor({ key: "A", metaKey: true }, MAC)).toBe("selectAll");
  });

  it("maps the movement keys, and shift extends instead of moving", () => {
    expect(actionFor({ key: "ArrowUp" }, MAC)).toBe("moveUp");
    expect(actionFor({ key: "ArrowDown" }, MAC)).toBe("moveDown");
    expect(actionFor({ key: "ArrowUp", shiftKey: true }, MAC)).toBe("extendUp");
    expect(actionFor({ key: "ArrowDown", shiftKey: true }, MAC)).toBe("extendDown");
    expect(actionFor({ key: "PageUp" }, MAC)).toBe("pageUp");
    expect(actionFor({ key: "PageDown" }, MAC)).toBe("pageDown");
  });

  it("sends Home and End, and the modified arrows, to the ends of the list", () => {
    expect(actionFor({ key: "Home" }, MAC)).toBe("toTop");
    expect(actionFor({ key: "End" }, MAC)).toBe("toBottom");
    expect(actionFor({ key: "ArrowUp", metaKey: true }, MAC)).toBe("toTop");
    expect(actionFor({ key: "ArrowDown", metaKey: true }, MAC)).toBe("toBottom");
    expect(actionFor({ key: "ArrowUp", ctrlKey: true }, WIN)).toBe("toTop");
  });

  it("loads Player 1 on plain Enter and Player 2 on Shift+Enter, but leaves other modified Enter alone", () => {
    expect(actionFor({ key: "Enter" }, MAC)).toBe("loadPlayer1");
    expect(actionFor({ key: "Enter", shiftKey: true }, MAC)).toBe("loadPlayer2");
    expect(actionFor({ key: "Enter", metaKey: true }, MAC)).toBeNull();
    expect(actionFor({ key: "Enter", ctrlKey: true }, WIN)).toBeNull();
  });

  it("returns null for anything it does not claim", () => {
    // A claimed-but-unhandled key would be swallowed, and browser and OS
    // shortcuts would stop working inside the app. The arrows are claimed now
    // — rekordbox's Export map puts beat jump on them — so they are not here.
    for (const chord of [
      { key: "q", metaKey: true },
      { key: "Tab" },
      { key: "z" },
      { key: "F8" },
      { key: "a", metaKey: true, altKey: true },
    ]) {
      expect(actionFor(chord, MAC)).toBeNull();
    }
  });
});

describe("detectPlatform", () => {
  it("identifies Linux separately from macOS and Windows", () => {
    const originalPlatform = navigator.platform;
    const originalUserAgent = navigator.userAgent;
    Object.defineProperty(navigator, "platform", { configurable: true, value: "Linux armv8l" });
    Object.defineProperty(navigator, "userAgent", { configurable: true, value: "Mozilla/5.0 Linux" });
    expect(detectPlatform()).toEqual({ mac: false, linux: true, windows: false });
    Object.defineProperty(navigator, "platform", { configurable: true, value: originalPlatform });
    Object.defineProperty(navigator, "userAgent", { configurable: true, value: originalUserAgent });
  });
});

describe("platformLabel", () => {
  it("names Explorer on Windows and leaves Finder elsewhere", () => {
    expect(platformLabel("Show in Finder", { mac: false, windows: true })).toBe("Show in Explorer");
    expect(platformLabel("Show in Finder", { mac: true })).toBe("Show in Finder");
    expect(platformLabel("Show in Finder", { mac: false, linux: true })).toBe("Show in Finder");
  });

  it("leaves other labels alone", () => {
    expect(platformLabel("Reload Tag", { mac: false, windows: true })).toBe("Reload Tag");
  });
});

describe("dispatch", () => {
  const field = { tagName: "INPUT" };

  it("leaves Space and Enter to a focused control that keeps them for itself (#832)", () => {
    const rst = { tagName: "BUTTON", closest: (selector: string) => (selector === "[data-own-activation]" ? {} : null) };
    const plain = { tagName: "BUTTON", closest: () => null };
    expect(dispatch({ key: " " }, MAC, plain)).toBe("playPause");
    expect(dispatch({ key: " " }, MAC, rst)).toBeNull();
    expect(dispatch({ key: "Enter" }, MAC, rst)).toBeNull();
    // Only those two keys: the rest of the map still applies beside the zoom.
    expect(dispatch({ key: "q" }, MAC, rst)).toBe(dispatch({ key: "q" }, MAC, plain));
  });
  const list = { tagName: "DIV" };

  it("lets a field keep its own arrow keys and selection", () => {
    expect(dispatch({ key: "ArrowDown" }, MAC, field)).toBeNull();
    expect(dispatch({ key: "a", metaKey: true }, MAC, field)).toBeNull();
    // Enter in the search box is the box's, not a load of Player 1.
    expect(dispatch({ key: "Enter" }, MAC, field)).toBeNull();
  });

  it("still focuses and clears the search from inside a field", () => {
    expect(dispatch({ key: "f", metaKey: true }, MAC, field)).toBe("focusSearch");
    expect(dispatch({ key: "Escape" }, MAC, field)).toBe("clearSearch");
  });

  it("applies every action outside a field", () => {
    expect(dispatch({ key: "ArrowDown" }, MAC, list)).toBe("moveDown");
    expect(dispatch({ key: "a", metaKey: true }, MAC, null)).toBe("selectAll");
  });
});

describe("menuAccelerator", () => {
  it("routes Windows history keys, leaving macOS to the native menu", () => {
    expect(menuAccelerator({ key: "z", ctrlKey: true }, WIN)).toBe("undo");
    expect(menuAccelerator({ key: "Z", ctrlKey: true, shiftKey: true }, WIN)).toBe("redo");
    expect(menuAccelerator({ key: "y", ctrlKey: true }, WIN)).toBe("redo");
    expect(menuAccelerator({ key: "z", metaKey: true }, MAC)).toBeNull();
    expect(menuAccelerator({ key: "Z", metaKey: true, shiftKey: true }, MAC)).toBeNull();
  });
  it("names the menu item a Windows accelerator stands for", () => {
    expect(menuAccelerator({ key: ",", ctrlKey: true }, WIN)).toBe("settings");
    expect(menuAccelerator({ key: "o", ctrlKey: true }, WIN)).toBe("import");
    expect(menuAccelerator({ key: "i", ctrlKey: true }, WIN)).toBe("info");
    expect(menuAccelerator({ key: "b", ctrlKey: true }, WIN)).toBe("sub");
    expect(menuAccelerator({ key: "7", ctrlKey: true }, WIN)).toBe("layout-one");
    expect(menuAccelerator({ key: "8", ctrlKey: true }, WIN)).toBe("layout-two");
    expect(menuAccelerator({ key: "9", ctrlKey: true }, WIN)).toBe("layout-simple");
    expect(menuAccelerator({ key: "0", ctrlKey: true }, WIN)).toBe("layout-browser");
  });

  it("does nothing on macOS, where the menu handles its own key equivalents", () => {
    expect(menuAccelerator({ key: ",", metaKey: true }, MAC)).toBeNull();
    expect(menuAccelerator({ key: ",", ctrlKey: true }, MAC)).toBeNull();
  });

  it("leaves other chords alone, full screen included", () => {
    expect(menuAccelerator({ key: "f", ctrlKey: true, shiftKey: true }, WIN)).toBeNull();
    expect(menuAccelerator({ key: ",", ctrlKey: true, altKey: true }, WIN)).toBeNull();
    expect(menuAccelerator({ key: "," }, WIN)).toBeNull();
    expect(menuAccelerator({ key: "x", ctrlKey: true }, WIN)).toBeNull();
  });
});

describe("isTyping", () => {
  it("recognises the elements that own their own keys", () => {
    for (const tagName of ["INPUT", "TEXTAREA", "SELECT", "input"]) {
      expect(isTyping({ tagName })).toBe(true);
    }
    expect(isTyping({ tagName: "DIV" })).toBe(false);
    expect(isTyping(null)).toBe(false);
    expect(isTyping(undefined)).toBe(false);
    expect(isTyping({})).toBe(false);
  });

  it("recognises a contenteditable element whatever its tag", () => {
    expect(isTyping({ tagName: "DIV", isContentEditable: true })).toBe(true);
  });
});

describe("rekordbox's own Export key map", () => {
  // Transcribed from `KeyMappings/rekordbox_0000000000030.mappings`, the key
  // map rekordbox ships for the mode this clones. The keys are its, not ours.
  const mac = { mac: true };

  it("gives the deck the keys rekordbox gives it", () => {
    expect(actionFor({ key: " " }, mac)).toBe("playPause");
    expect(actionFor({ key: "c" }, mac)).toBe("cue");
    expect(actionFor({ key: "q" }, mac)).toBe("quantize");
    expect(actionFor({ key: "ArrowLeft" }, mac)).toBe("jumpBack");
    expect(actionFor({ key: "ArrowRight" }, mac)).toBe("jumpForward");
  });

  it("gives the MEMORY cluster M, B, N and X", () => {
    // `M` Memory Cue, `B` Call Previous Memory Cue, `N` Call Next Memory
    // Cue, `X` Delete Memory Cue — the Export preset's own bindings.
    expect(actionFor({ key: "m" }, mac)).toBe("memoryCue");
    expect(actionFor({ key: "b" }, mac)).toBe("previousMemoryCue");
    expect(actionFor({ key: "n" }, mac)).toBe("nextMemoryCue");
    expect(actionFor({ key: "x" }, mac)).toBe("deleteMemoryCue");
    // ⌘X is cut, and ⌘M minimises the window.
    expect(actionFor({ key: "x", metaKey: true }, mac)).not.toBe("deleteMemoryCue");
    expect(actionFor({ key: "m", metaKey: true }, mac)).not.toBe("memoryCue");
    expect(dispatch({ key: "x" }, mac, { tagName: "INPUT" })).toBeNull();
  });

  it("gives the first three pads 1, 2 and 3, and their clears the same with command", () => {
    // `Set Hot Cue A`-`C` on `1`-`3`, `Clear Hot Cue A`-`C` on `command + 1`-`3`.
    // The preset binds nothing past C: 4 is the first beat loop.
    expect(actionFor({ key: "1" }, mac)).toBe("hotCueA");
    expect(actionFor({ key: "2" }, mac)).toBe("hotCueB");
    expect(actionFor({ key: "3" }, mac)).toBe("hotCueC");
    expect(actionFor({ key: "1", metaKey: true }, mac)).toBe("clearHotCueA");
    expect(actionFor({ key: "3", metaKey: true }, mac)).toBe("clearHotCueC");
    expect(actionFor({ key: "3", ctrlKey: true }, { mac: false })).toBe("clearHotCueC");
    expect(actionFor({ key: "4" }, mac)).toBe("beatLoop1");
    expect(actionFor({ key: "4", metaKey: true }, mac)).toBeNull();
    // Typing a digit into the search box is typing.
    expect(dispatch({ key: "1" }, mac, { tagName: "INPUT" })).toBeNull();
    expect(hotCuePad("hotCueB")).toEqual({ letter: "B", clear: false });
    expect(hotCuePad("clearHotCueC")).toEqual({ letter: "C", clear: true });
    expect(hotCuePad("cue")).toBeNull();
  });

  it("lists hot cue pads D to H and every clear as unbound rows the pane can assign", () => {
    const pads = BINDINGS.filter((b) => hotCuePad(b.action ?? "cue") !== null && b.chord.key === "");
    const names = (deck: "a" | "b") => pads.filter((b) => b.deck === deck).map((b) => b.action).sort();
    const letters = ["D", "E", "F", "G", "H"];
    const setD2H = letters.map((l) => `hotCue${l}`);
    const clearD2H = letters.map((l) => `clearHotCue${l}`);
    expect(names("a")).toEqual([...clearD2H, ...setD2H].sort());
    // The preset gives Player B no clears at all, so A to C are unbound there too.
    expect(names("b")).toEqual([...clearD2H, ...setD2H, "clearHotCueA", "clearHotCueB", "clearHotCueC"].sort());
    // They are rekordbox's own commands, which the Export preset leaves
    // unbound [OBS static, rekordbox 7.2.19 EXPORT mode getAllCommands].
    const command = (id: string) => BINDINGS.find((b) => b.id === id)?.command;
    expect(["hotCueD", "hotCueE", "hotCueH", "clearHotCueD", "clearHotCueE", "clearHotCueH"].map(command))
      .toEqual(["3054", "307f", "3082", "3055", "308b", "308e"]);
    expect(["b.hotCueD", "b.clearHotCueA", "b.clearHotCueC", "b.clearHotCueH"].map(command))
      .toEqual(["3154", "3121", "3123", "318e"]);
    expect(new Set(BINDINGS.map((b) => b.id)).size).toBe(BINDINGS.length);
    expect(hotCuePad("hotCueH")).toEqual({ letter: "H", clear: false });
    expect(hotCuePad("clearHotCueF")).toEqual({ letter: "F", clear: true });
    // Nothing fires until a key is assigned.
    expect(actionFor({ key: "" }, mac)).toBeNull();
  });

  it("fires a pad D to H or a Player B clear once the person assigns a key", () => {
    const overrides = {
      hotCueH: { key: "8", altKey: true },
      "b.clearHotCueA": { key: "x", shiftKey: true, metaKey: true },
    };
    expect(matchBinding({ key: "8", altKey: true }, mac, overrides)).toMatchObject({ action: "hotCueH", deck: "a" });
    expect(matchBinding({ key: "x", shiftKey: true, metaKey: true }, mac, overrides))
      .toMatchObject({ action: "clearHotCueA", deck: "b" });
  });

  it("gives the loop I, O and R, the beat loops 4 to 9, and / and option + \\ the length", () => {
    expect(actionFor({ key: "i" }, mac)).toBe("loopIn");
    expect(actionFor({ key: "o" }, mac)).toBe("loopOut");
    expect(actionFor({ key: "r" }, mac)).toBe("reloop");
    expect(actionFor({ key: "9" }, mac)).toBe("beatLoop32");
    expect(beatLoopLength("beatLoop16")).toBe(16);
    expect(beatLoopLength("loopIn")).toBeNull();
    expect(actionFor({ key: "/" }, mac)).toBe("loopHalf");
    // Option + \\ on a US Mac reports « as the key; the code says which key it was.
    expect(actionFor({ key: "«", code: "Backslash", altKey: true }, mac)).toBe("loopDouble");
  });

  it("calls the first ten memory cues on A to ;, and gives the tempo the function keys", () => {
    expect(actionFor({ key: "a" }, mac)).toBe("callMemoryCue1");
    expect(actionFor({ key: ";" }, mac)).toBe("callMemoryCue10");
    expect(memoryCueNumber("callMemoryCue7")).toBe(7);
    expect(memoryCueNumber("cue")).toBeNull();
    expect(actionFor({ key: "F1" }, mac)).toBe("sync");
    expect(actionFor({ key: "F2" }, mac)).toBe("masterTempo");
    expect(actionFor({ key: "F3" }, mac)).toBe("tempoReset");
    expect(actionFor({ key: "F9" }, mac)).toBe("metronomeSound");
    // Pitch Bend + and - (#622): F5 and F4, with shift for Player B, as the
    // Export preset binds them.
    expect(matchBinding({ key: "F5" }, mac)).toMatchObject({ action: "pitchBendUp", deck: "a", command: "304f" });
    expect(matchBinding({ key: "F4" }, mac)).toMatchObject({ action: "pitchBendDown", deck: "a", command: "3050" });
    expect(matchBinding({ key: "F5", shiftKey: true }, mac)).toMatchObject({ action: "pitchBendUp", deck: "b", command: "314f" });
    expect(matchBinding({ key: "F4", shiftKey: true }, mac)).toMatchObject({ action: "pitchBendDown", deck: "b", command: "3150" });
    // Analysis moved off A to make room, to shift + command + A.
    expect(actionFor({ key: "a", metaKey: true, shiftKey: true }, mac)).toBe("analyseSelection");
  });

  it("is Player B's with shift, and shift + 1 is still 1", () => {
    expect(matchBinding({ key: " ", shiftKey: true }, mac)).toMatchObject({ action: "playPause", deck: "b" });
    expect(matchBinding({ key: " " }, mac)).toMatchObject({ action: "playPause", deck: "a" });
    expect(matchBinding({ key: "!", code: "Digit1", shiftKey: true }, mac)).toMatchObject({ action: "hotCueA", deck: "b" });
    // Shift + cursor up extends the browser's selection; it is not Player B's.
    expect(actionFor({ key: "ArrowUp", shiftKey: true }, mac)).toBe("extendUp");
    expect(matchBinding({ key: "ArrowRight", shiftKey: true }, mac)).toMatchObject({ action: "jumpForward", deck: "b" });
    // The master's keys.
    expect(actionFor({ key: "F12", metaKey: true }, mac)).toBe("volumeUp");
    expect(actionFor({ key: "F10", metaKey: true }, mac)).toBe("mute");
  });

  it("reads a key of the person's own in place of the preset's", () => {
    const overrides = { loopIn: { key: "l", shiftKey: true }, loopOut: { key: "" } };
    expect(actionFor({ key: "i" }, mac, overrides)).toBeNull();
    expect(actionFor({ key: "l", shiftKey: true }, mac, overrides)).toBe("loopIn");
    // A key taken away answers to nothing; Player B's shift + L is untouched.
    expect(actionFor({ key: "o" }, mac, overrides)).toBeNull();
    expect(matchBinding({ key: "l", shiftKey: true }, mac, {})).toMatchObject({ deck: "b" });
    expect(dispatch({ key: "l", shiftKey: true }, mac, { tagName: "INPUT" }, overrides)).toBeNull();
  });

  it("turns an event into a chord to store: the key the physical key stands for", () => {
    expect(chordFromEvent({ key: "!", code: "Digit1", shiftKey: true }, mac)).toEqual({ key: "1", shiftKey: true });
    expect(chordFromEvent({ key: "F", code: "KeyF", metaKey: true }, mac)).toEqual({ key: "f", metaKey: true });
    expect(chordFromEvent({ key: "f", code: "KeyF", ctrlKey: true }, { mac: false })).toEqual({ key: "f", metaKey: true });
    expect(chordFromEvent({ key: "Shift", shiftKey: true }, mac)).toBeNull();
    expect(chordFromEvent({ key: "f", ctrlKey: true }, mac)).toBeNull();
    expect(sameChord({ key: "F", metaKey: true }, { key: "f", metaKey: true, shiftKey: false })).toBe(true);
  });

  it("puts the three cue lists on F10, F11 and F12", () => {
    expect(actionFor({ key: "F10" }, mac)).toBe("showMemory");
    expect(actionFor({ key: "F11" }, mac)).toBe("showHotCues");
    expect(actionFor({ key: "F12" }, mac)).toBe("showInfo");
  });

  it("leaves the deck's letters alone when a modifier is held", () => {
    // ⌘C is copy, and ⌘Q quits. Taking either would be a bug people notice at
    // the worst moment.
    expect(actionFor({ key: "c", metaKey: true }, mac)).not.toBe("cue");
    expect(actionFor({ key: "q", metaKey: true }, mac)).not.toBe("quantize");
  });

  it("does not fire the deck's letters into a search box", () => {
    expect(dispatch({ key: "c" }, mac, { tagName: "INPUT" })).toBeNull();
    expect(dispatch({ key: " " }, mac, { tagName: "INPUT" })).toBeNull();
  });
});

describe("the Keyboard pane's bindings", () => {
  const mac: Platform = { mac: true };
  const windows: Platform = { mac: false };

  it("prints a chord the way rekordbox's badges do", () => {
    expect(describeChord({ key: " " }, mac)).toBe("spacebar");
    expect(describeChord({ key: "q" }, mac)).toBe("Q");
    expect(describeChord({ key: "ArrowDown", metaKey: true }, mac)).toBe("command + cursor down");
    expect(describeChord({ key: "ArrowDown", metaKey: true }, windows)).toBe("ctrl + cursor down");
    expect(describeChord({ key: "f", metaKey: true, shiftKey: true }, mac)).toBe("shift + command + F");
    expect(describeChord({ key: "F10" }, mac)).toBe("F10");
  });

  it("lists only chords the map actually answers to, under the deck and the browser", () => {
    // The menu accelerators are the shell's, and A is the track list's own
    // key for analysis; neither goes through the map.
    const mapped = BINDINGS.filter((b) => b.group !== "Menu" && b.chord.key !== "");
    for (const binding of mapped) {
      const chord = { ...binding.chord, metaKey: binding.chord.metaKey ?? false };
      expect(actionFor(chord, mac), binding.label).not.toBeNull();
    }
  });
});

describe("the GRID panel's keys", () => {
  it("opens the panel and shifts the grid with the modifier held, as the Export preset binds them", () => {
    expect(actionFor({ key: "g", metaKey: true }, MAC)).toBe("adjustGrid");
    expect(actionFor({ key: "g", ctrlKey: true }, WIN)).toBe("adjustGrid");
    expect(actionFor({ key: "ArrowLeft", metaKey: true }, MAC)).toBe("shiftGridLeft");
    expect(actionFor({ key: "ArrowRight", metaKey: true }, MAC)).toBe("shiftGridRight");
    expect(actionFor({ key: "ArrowRight", ctrlKey: true }, WIN)).toBe("shiftGridRight");
  });

  it("leaves the bare arrows to the deck's jumps and the browser's cursor", () => {
    expect(actionFor({ key: "ArrowLeft" }, MAC)).toBe("jumpBack");
    expect(actionFor({ key: "ArrowRight" }, MAC)).toBe("jumpForward");
    // With shift it is Player B's shift, as the preset binds it.
    expect(matchBinding({ key: "ArrowLeft", metaKey: true, shiftKey: true }, MAC)).toMatchObject({
      action: "shiftGridLeft", deck: "b",
    });
    expect(matchBinding({ key: "g", metaKey: true, shiftKey: true }, MAC)).toBeNull();
  });

  it("puts the nearest beat under the playhead on option + command + backslash, by key or by code", () => {
    expect(actionFor({ key: "\\", metaKey: true, altKey: true }, MAC)).toBe("shiftGridToCenter");
    // Option rewrites the character on some layouts; the physical key still says.
    expect(actionFor({ key: "«", code: "Backslash", metaKey: true, altKey: true }, MAC)).toBe("shiftGridToCenter");
    expect(actionFor({ key: "\\", ctrlKey: true, altKey: true }, WIN)).toBe("shiftGridToCenter");
    expect(actionFor({ key: "\\", metaKey: true }, MAC)).toBeNull();
    // Without the command it is the loop's doubling, from the same preset.
    expect(actionFor({ key: "\\", altKey: true }, MAC)).toBe("loopDouble");
  });

  it("lists the four under Player A with rekordbox's command ids", () => {
    const ids = BINDINGS.filter((b) => b.group === "Player A").map((b) => b.command);
    for (const id of ["303e", "3043", "3044", "3045"]) expect(ids).toContain(id);
    expect(describeChord({ key: "\\", metaKey: true, altKey: true }, MAC)).toBe("option + command + \\");
    expect(describeChord({ key: "ArrowLeft", metaKey: true }, WIN)).toBe("ctrl + cursor left");
  });
});

describe("the mixer's EQ kill keys", () => {
  it("are listed for both decks but start unbound, rekordbox's preset having none", () => {
    const kills = BINDINGS.filter((b) => eqKillBand(b.action ?? "cue") !== null);
    expect(kills.map((b) => `${b.deck}:${b.action}`).sort()).toEqual([
      "a:eqKillHigh", "a:eqKillLow", "a:eqKillMid", "b:eqKillHigh", "b:eqKillLow", "b:eqKillMid",
    ]);
    for (const kill of kills) expect(kill.chord.key).toBe("");
    // An unbound row matches no key, not even an empty one.
    expect(actionFor({ key: "" }, MAC)).toBeNull();
  });

  it("answer to the key the person gives them, for the deck it is filed under", () => {
    const overrides = { "b.eqKillMid": { key: "u", shiftKey: true } };
    expect(matchBinding({ key: "U", shiftKey: true }, MAC, overrides)).toMatchObject({ action: "eqKillMid", deck: "b" });
    expect(matchBinding({ key: "u", shiftKey: true }, MAC)).toBeNull();
  });

  it("names the band an action toggles", () => {
    expect(eqKillBand("eqKillLow")).toBe("low");
    expect(eqKillBand("eqKillMid")).toBe("mid");
    expect(eqKillBand("eqKillHigh")).toBe("high");
    expect(eqKillBand("cue")).toBeNull();
  });

  it("follows the letter the layout types, not the physical key (#360)", () => {
    const mac = { mac: true };
    // AZERTY: the physical A key types q, so command + it is Q, never Select All.
    expect(matchBinding({ key: "q", code: "KeyA", metaKey: true }, mac)).toBeNull();
    // ...and the physical Q key types a, which is Select All.
    expect(matchBinding({ key: "a", code: "KeyQ", metaKey: true }, mac)).toMatchObject({ action: "selectAll" });
    expect(chordFromEvent({ key: "q", code: "KeyA", metaKey: true }, mac)).toEqual({ key: "q", metaKey: true });
  });
});

describe("Locate track loaded on deck (#338)", () => {
  it("is command + L on a Mac, rekordbox's b139", () => {
    expect(actionFor({ key: "l", metaKey: true }, MAC)).toBe("locateLoaded");
    expect(actionFor({ key: "l" }, MAC)).toBe("callMemoryCue9");
  });
});

describe("Renumber Track Order (#413)", () => {
  const binding = BINDINGS.find((b) => b.action === "renumberTrackOrder");

  it("is rekordbox's Playlist command 0x500e, which no preset binds", () => {
    expect(binding).toMatchObject({ group: "Playlist", label: "Renumber Track Order", command: "500e" });
    expect(binding?.chord.key).toBe("");
    // Unbound, it answers no key at all.
    for (const chord of [{ key: "r" }, { key: "r", metaKey: true }, { key: "Enter" }]) {
      expect(actionFor(chord, MAC)).not.toBe("renumberTrackOrder");
      expect(actionFor(chord, WIN)).not.toBe("renumberTrackOrder");
    }
  });

  it("answers the key the Keyboard pane gives it, on either platform", () => {
    const overrides = { renumberTrackOrder: { key: "r", metaKey: true, altKey: true } };
    expect(actionFor({ key: "r", metaKey: true, altKey: true }, MAC, overrides)).toBe("renumberTrackOrder");
    expect(actionFor({ key: "r", ctrlKey: true, altKey: true }, WIN, overrides)).toBe("renumberTrackOrder");
    // Not while typing into a field.
    expect(dispatch({ key: "r", metaKey: true, altKey: true }, MAC, { tagName: "INPUT" }, overrides)).toBeNull();
  });
});

describe("Sort Items (#443)", () => {
  const binding = BINDINGS.find((b) => b.action === "sortItems");

  it("is rekordbox's Playlist command 0x500d, which no preset binds", () => {
    expect(binding).toMatchObject({ group: "Playlist", label: "Sort Items", command: "500d" });
    expect(binding?.chord.key).toBe("");
    for (const chord of [{ key: "s" }, { key: "s", metaKey: true }]) {
      expect(actionFor(chord, MAC)).not.toBe("sortItems");
      expect(actionFor(chord, WIN)).not.toBe("sortItems");
    }
  });

  it("answers the key the Keyboard pane gives it", () => {
    const overrides = { sortItems: { key: "s", metaKey: true, altKey: true } };
    expect(actionFor({ key: "s", metaKey: true, altKey: true }, MAC, overrides)).toBe("sortItems");
    expect(actionFor({ key: "s", ctrlKey: true, altKey: true }, WIN, overrides)).toBe("sortItems");
  });
});

describe("PERFORMANCE mode's fixed-distance beat jumps", () => {
  const LABELS = [
    "Forward 1/2 beat", "Forward 1 beat", "Forward 2 beats", "Forward 4 beats", "Forward 8 beats",
    "Forward 16 beats", "Forward 8 bars", "Backward 1/2 beat", "Backward 1 beat", "Backward 2 beats",
    "Backward 4 beats", "Backward 8 beats", "Backward 16 beats", "Backward 8 bars",
  ];

  it("names the beats and the direction an action moves by", () => {
    expect(fixedJump("jumpForwardHalfBeat")).toEqual({ beats: 0.5, direction: 1 });
    expect(fixedJump("jumpForward1Beat")).toEqual({ beats: 1, direction: 1 });
    expect(fixedJump("jumpForward4Beats")).toEqual({ beats: 4, direction: 1 });
    // 8 bars is 32 beats, as the jump menu's 8Bars is.
    expect(fixedJump("jumpForward8Bars")).toEqual({ beats: 32, direction: 1 });
    expect(fixedJump("jumpBackwardHalfBeat")).toEqual({ beats: 0.5, direction: -1 });
    expect(fixedJump("jumpBackward16Beats")).toEqual({ beats: 16, direction: -1 });
    expect(fixedJump("jumpBackward8Bars")).toEqual({ beats: 32, direction: -1 });
    // The menu-driven jumps are not fixed ones.
    expect(fixedJump("jumpForward")).toBeNull();
    expect(fixedJump("jumpBack")).toBeNull();
    expect(fixedJump("cue")).toBeNull();
    expect(FIXED_JUMPS.map((jump) => jump.label)).toEqual(LABELS);
  });

  it("lists all fourteen under each deck, in the file's wording, unbound", () => {
    for (const deck of ["a", "b"] as const) {
      const rows = BINDINGS.filter((b) => b.deck === deck && fixedJump(b.action ?? "cue") !== null);
      expect(rows.map((b) => b.label)).toEqual(LABELS);
      expect(rows.map((b) => b.group)).toEqual(LABELS.map(() => deck === "a" ? "Player A" : "Player B"));
      for (const row of rows) expect(row.chord.key, row.label).toBe("");
    }
    expect(new Set(BINDINGS.map((b) => b.id)).size).toBe(BINDINGS.length);
    // Nothing fires until the Keyboard pane gives one a key: the arrows are
    // still the menu-driven jumps, and command + arrow still the beatgrid.
    expect(actionFor({ key: "ArrowRight" }, MAC)).toBe("jumpForward");
    expect(actionFor({ key: "ArrowRight", metaKey: true }, MAC)).toBe("shiftGridRight");
    expect(actionFor({ key: "ArrowRight", altKey: true }, MAC)).toBeNull();
    expect(BINDINGS.some((b) => fixedJump(b.action ?? "cue") !== null && b.chord.key !== "")).toBe(false);
  });

  it("carries rekordbox's command ids: six read from the mapping file, the rest in the same run", () => {
    const command = (id: string) => BINDINGS.find((b) => b.id === id)?.command;
    // [OBS] rekordbox_0000000000000.mappings: 309a, 309c, 309d, 30a1, 30a3, 30a4 and their 31xx twins.
    expect(command("jumpForward4Beats")).toBe("309a");
    expect(command("jumpForward16Beats")).toBe("309c");
    expect(command("jumpForward8Bars")).toBe("309d");
    expect(command("jumpBackward4Beats")).toBe("30a1");
    expect(command("jumpBackward16Beats")).toBe("30a3");
    expect(command("jumpBackward8Bars")).toBe("30a4");
    expect(command("b.jumpForward4Beats")).toBe("319a");
    expect(command("b.jumpBackward8Bars")).toBe("31a4");
    // [ASSUME] the gaps: 1/2, 1, 2 and 8 beats fill the run 3097-309d and 309e-30a4.
    expect(command("jumpForwardHalfBeat")).toBe("3097");
    expect(command("jumpForward8Beats")).toBe("309b");
    expect(command("jumpBackwardHalfBeat")).toBe("309e");
    expect(command("jumpBackward8Beats")).toBe("30a2");
    expect(command("b.jumpBackward1Beat")).toBe("319f");
  });

  it("answer the key the person gives them, for the deck it is filed under, on either platform", () => {
    const overrides = {
      jumpForward4Beats: { key: "ArrowRight", metaKey: true, altKey: true },
      "b.jumpBackward8Bars": { key: "ArrowLeft", shiftKey: true, altKey: true },
    };
    expect(matchBinding({ key: "ArrowRight", metaKey: true, altKey: true }, MAC, overrides))
      .toMatchObject({ action: "jumpForward4Beats", deck: "a" });
    expect(matchBinding({ key: "ArrowRight", ctrlKey: true, altKey: true }, WIN, overrides))
      .toMatchObject({ action: "jumpForward4Beats", deck: "a" });
    expect(matchBinding({ key: "ArrowLeft", shiftKey: true, altKey: true }, MAC, overrides))
      .toMatchObject({ action: "jumpBackward8Bars", deck: "b" });
    // Plain cursor right is still the menu's jump, for Player A.
    expect(matchBinding({ key: "ArrowRight" }, MAC, overrides)).toMatchObject({ action: "jumpForward", deck: "a" });
    expect(matchBinding({ key: "ArrowRight", metaKey: true, altKey: true }, MAC)).toBeNull();
    // Not while typing into a field.
    expect(dispatch({ key: "ArrowRight", metaKey: true, altKey: true }, MAC, { tagName: "INPUT" }, overrides)).toBeNull();
  });
});
