import { NATIVE_COMMANDS } from "./nativeCommands";

/**
 * The keyboard map, as a pure function.
 *
 * Kept apart from the components so the whole map is testable without a DOM,
 * and so the platform difference lives in one place: macOS uses Command where
 * Windows uses Control, and getting that wrong makes every shortcut either
 * dead or triggered by accident.
 */

/** What a key press asks for. */
export type Action =
  | "focusSearch"
  | "clearSearch"
  // The selected tracks go to the analyser.
  | "analyseSelection"
  | "selectAll"
  | "clearSelection"
  | "moveUp"
  | "moveDown"
  | "extendUp"
  | "extendDown"
  | "pageUp"
  | "pageDown"
  | "toTop"
  | "toBottom"
  // Enter loads the highlighted track onto Player 1 (deck A), wherever the
  // focus is in the browser — the keyboard counterpart of double-clicking it.
  | "loadPlayer1"
  // Shift+Enter is the same, but onto Player 2 (deck B) — only meaningful in
  // two-player mode, where a second deck exists to load it onto.
  | "loadPlayer2"
  // Track > Locate track loaded on deck (command + L): scrolls the list to
  // the track a deck holds and highlights it.
  | "locateLoaded"
  // Playlist > Renumber Track Order: the open playlist's track numbers are
  // rewritten to the order the list shows. rekordbox's command 0x500e, which
  // no preset binds, so it waits for a key from the Keyboard pane.
  | "renumberTrackOrder"
  // The Track and Playlist menus' other items (#513), each the command its
  // context-menu entry runs: rekordbox's 400f, 4012, 4013, 4003, 400b, 400d,
  // 4014, 400e, 500a-500c, 5004-5006 and 5009. The Export preset leaves
  // them unbound; Performance presets retain their reference keys. Dynamic
  // destinations are selected in their menus, without invented picker keys.
  | "addToPlaylist"
  | "exportTrack"
  | "exportPlaylist"
  | "importPlaylist"
  | "importToCollection"
  | "analysisLockOn"
  | "analysisLockOff"
  | "reloadTag"
  | "removeFromCollection"
  | "showInFinder"
  | "autoRelocate"
  | "relocate"
  | "createPlaylist"
  | "createIntelligentPlaylist"
  | "createFolder"
  | "deletePlaylist"
  | "exportPlaylistTxt"
  | "exportPlaylistM3u8"
  // Playlist > Sort Items: the selected folder's children put in name
  // order. rekordbox's command 0x500d, which no preset binds either.
  | "sortItems"
  // The deck. Every key below is rekordbox's own, transcribed from the Export
  // preset in `KeyMappings/rekordbox_0000000000030.mappings` — the key map the
  // mode we clone ships with, not a guess at what feels natural. The same
  // actions with shift are Player B's.
  | "playPause"
  | "cue"
  | "quantize"
  | "jumpBack"
  | "jumpForward"
  | "showMemory"
  | "showHotCues"
  | "showInfo"
  // The MEMORY cluster: M stores the cue point as a memory cue, B and N call
  // the one before and after the playhead, X deletes the one it is on, and
  // A to ; call the first ten by number.
  | "memoryCue"
  | "previousMemoryCue"
  | "nextMemoryCue"
  | "deleteMemoryCue"
  | "callMemoryCue1"
  | "callMemoryCue2"
  | "callMemoryCue3"
  | "callMemoryCue4"
  | "callMemoryCue5"
  | "callMemoryCue6"
  | "callMemoryCue7"
  | "callMemoryCue8"
  | "callMemoryCue9"
  | "callMemoryCue10"
  // The loop: I and O mark it by hand, R leaves it or goes round again, 4 to
  // 9 are the beat loops, / and option + \ halve and double the length.
  | "loopIn"
  | "loopOut"
  | "reloop"
  | "beatLoop1"
  | "beatLoop2"
  | "beatLoop4"
  | "beatLoop8"
  | "beatLoop16"
  | "beatLoop32"
  | "loopHalf"
  | "loopDouble"
  // The transport and tempo commands the deck already has as controls (#412):
  // the skip buttons (Player A only, which owns the list continuation),
  // the head back to 0, and the GRID panel's Halve and Double.
  | "nextTrack"
  | "previousTrack"
  | "returnToStart"
  | "halveBpm"
  | "doubleBpm"
  // The waveform zoom cluster's three buttons, for every deck at once.
  | "zoomIn"
  | "zoomOut"
  | "zoomReset"
  // The hot cue pads: the Export preset binds `1`, `2` and `3` to `Set Hot
  // Cue A` to `C` and `command + 1`-`3` to `Clear Hot Cue A` to `C`, and
  // nothing to D onwards. rekordbox's command table does carry `Set Hot Cue
  // D`-`P` and `Clear Hot Cue D`-`P` labels [OBS: strings in the rekordbox 7
  // binary], so D to H are this app's own rows, unbound until the Keyboard
  // pane assigns them.
  | "hotCueA"
  | "hotCueB"
  | "hotCueC"
  | "hotCueD"
  | "hotCueE"
  | "hotCueF"
  | "hotCueG"
  | "hotCueH"
  | "clearHotCueA"
  | "clearHotCueB"
  | "clearHotCueC"
  | "clearHotCueD"
  | "clearHotCueE"
  | "clearHotCueF"
  | "clearHotCueG"
  | "clearHotCueH"
  // The tempo: F1 SYNC, F2 MASTER TEMPO, F3 resets the slider, F4 and F5
  // bend it while held (see `pitchBend.ts`), F6 and F7 step it, F9 changes
  // the metronome's sound.
  | "sync"
  | "masterTempo"
  | "tempoReset"
  | "pitchBendUp"
  | "pitchBendDown"
  | "bpmUp"
  | "bpmDown"
  | "metronomeSound"
  // The master: command + F12 and F11 turn it up and down, command + F10
  // mutes it.
  | "volumeUp"
  | "volumeDown"
  | "mute"
  // The GRID panel: `Adjust BPM/BeatGrid` (`command + G`) opens it, the
  // modified arrows are `Shift Beatgrid left/right`, and `Shift Beatgrid to
  // the center` (`option + command + \`) puts the nearest beat under the
  // playhead, which is the centre of the detail waveform.
  | "adjustGrid"
  | "shiftGridLeft"
  | "shiftGridRight"
  | "shiftGridToCenter"
  // App-owned shortcut for the existing GRID button; no stock ID/default established.
  | "markDownbeat"
  // The mixer's kill buttons, one per band and deck. rekordbox's Export preset
  // binds nothing to them [OBS: no EQ command in keymap.ts], so these rows are
  // this app's own and start unbound; the Keyboard pane assigns them.
  | "eqKillLow"
  | "eqKillMid"
  | "eqKillHigh"
  // PERFORMANCE mode's fixed-distance beat jumps: Forward and Backward by
  // 1/2, 1, 2, 4, 8 and 16 beats and 8 bars, one command each, moving by
  // that much whatever the jump menu says. The menu-driven `jumpBack` and
  // `jumpForward` are rekordbox's 3008/3009 and are not these. See
  // `FIXED_JUMPS` for the ids and their evidence. No preset this app knows
  // binds them, so they start unbound; the Keyboard pane assigns them.
  | "jumpForwardHalfBeat"
  | "jumpForward1Beat"
  | "jumpForward2Beats"
  | "jumpForward4Beats"
  | "jumpForward8Beats"
  | "jumpForward16Beats"
  | "jumpForward8Bars"
  | "jumpBackwardHalfBeat"
  | "jumpBackward1Beat"
  | "jumpBackward2Beats"
  | "jumpBackward4Beats"
  | "jumpBackward8Beats"
  | "jumpBackward16Beats"
  | "jumpBackward8Bars";

/** The mixer band an EQ kill action toggles, or `null` for any other action. */
export function eqKillBand(action: Action): "low" | "mid" | "high" | null {
  switch (action) {
    case "eqKillLow": return "low";
    case "eqKillMid": return "mid";
    case "eqKillHigh": return "high";
    default: return null;
  }
}

/** One of PERFORMANCE mode's fixed-distance beat jumps. */
export interface FixedJump {
  action: Action;
  /** rekordbox's description of the command, as its mapping file spells it. */
  label: string;
  /** How far it moves: 8 bars is 32 beats, 1/2 beat is 0.5. */
  beats: number;
  /** Forward is 1, Backward -1. */
  direction: 1 | -1;
  /** rekordbox's command id for Deck 1; Deck 2's is the same with `31` for `30`. */
  command: string;
}

/**
 * PERFORMANCE mode's fixed-distance beat jumps, in rekordbox's order: the
 * seven Forward commands then the seven Backward ones, 1/2 beat to 8 bars.
 *
 * [OBS] `KeyMappings/rekordbox_0000000000000.mappings` (Performance 1,
 * edited by its owner: `basedOnDefaults="0"`, so the keys in it are theirs
 * and are not transcribed here) names six of the fourteen for Deck 1, and
 * their Deck 2 twins: `Forward 4 beats` 309a/319a, `Forward 16 beats`
 * 309c/319c, `Forward 8 bars` 309d/319d, `Backward 4 beats` 30a1/31a1,
 * `Backward 16 beats` 30a3/31a3 and `Backward 8 bars` 30a4/31a4. The labels
 * are the file's spelling.
 *
 * [ASSUME] the other eight: the six observed ids leave exactly the gaps a
 * contiguous run fills, Forward 3097-309d and Backward 309e-30a4, in the
 * order the beat loops' ids run (1/2, 1, 2, 4, 8, 16 beats, then 8 bars),
 * so `Forward 1/2 beat` is 3097, `Forward 1 beat` 3098, `Forward 2 beats`
 * 3099, `Forward 8 beats` 309b, `Backward 1/2 beat` 309e, `Backward 1 beat`
 * 309f, `Backward 2 beats` 30a0 and `Backward 8 beats` 30a2. 30a5 is `Auto
 * Beat Loop ON/OFF` [OBS: the same file], so the Backward run ends at 30a4.
 * None of the eight has been read from rekordbox itself.
 *
 * [UNKNOWN] what key, if any, rekordbox's Performance 1 and 2 presets give
 * any of these: this app's Performance preset table lists them with none.
 */
const FIXED_JUMP_SIZES = [
  ["HalfBeat", "1/2 beat", 0.5],
  ["1Beat", "1 beat", 1],
  ["2Beats", "2 beats", 2],
  ["4Beats", "4 beats", 4],
  ["8Beats", "8 beats", 8],
  ["16Beats", "16 beats", 16],
  ["8Bars", "8 bars", 32],
] as const;

export const FIXED_JUMPS: readonly FixedJump[] = (["Forward", "Backward"] as const).flatMap((way) =>
  FIXED_JUMP_SIZES.map(([suffix, size, beats], index): FixedJump => ({
    action: `jump${way}${suffix}` as Action,
    label: `${way} ${size}`,
    beats,
    direction: way === "Forward" ? 1 : -1,
    command: (0x3097 + (way === "Forward" ? 0 : FIXED_JUMP_SIZES.length) + index).toString(16),
  })));

/**
 * The beats a fixed-distance jump action moves by, and which way, or
 * `null` for any other action, the menu-driven jumps included.
 */
export function fixedJump(action: Action): { beats: number; direction: 1 | -1 } | null {
  const jump = FIXED_JUMPS.find((row) => row.action === action);
  return jump ? { beats: jump.beats, direction: jump.direction } : null;
}

/**
 * The pad a hot cue action names, and whether it clears rather than sets.
 * `null` for any other action.
 */
export function hotCuePad(action: Action): { letter: string; clear: boolean } | null {
  const set = /^hotCue([A-H])$/.exec(action);
  if (set) return { letter: set[1] ?? "", clear: false };
  const clear = /^clearHotCue([A-H])$/.exec(action);
  if (clear) return { letter: clear[1] ?? "", clear: true };
  return null;
}

/** The memory cue a call action names, one-based, or `null`. */
export function memoryCueNumber(action: Action): number | null {
  const call = /^callMemoryCue(\d+)$/.exec(action);
  return call ? Number(call[1]) : null;
}

/** The beats a beat-loop action asks for, or `null`. */
export function beatLoopLength(action: Action): number | null {
  const loop = /^beatLoop(\d+)$/.exec(action);
  return loop ? Number(loop[1]) : null;
}

/** The parts of a keyboard event the map reads. */
export interface KeyChord {
  /** `KeyboardEvent.key`; empty for a binding with its key taken away. */
  key: string;
  /** `KeyboardEvent.code`, when the event has one: how shift + 1 is still 1. */
  code?: string;
  /** Command on macOS. */
  metaKey?: boolean;
  ctrlKey?: boolean;
  shiftKey?: boolean;
  altKey?: boolean;
}

export interface Platform {
  /** True on macOS, where Command is the modifier rather than Control. */
  mac: boolean;
  /** True on Linux, where the window manager owns the title bar. */
  linux?: boolean;
  /** True on Windows, where the file manager is Explorer. */
  windows?: boolean;
}

/** Whether the platform's primary modifier is held, and only it. */
function primary(chord: KeyChord, platform: Platform): boolean {
  return platform.mac ? chord.metaKey === true : chord.ctrlKey === true;
}

/** Native menu keys reclaimed by the existing Deck B Performance 1 commands. */
export const PERFORMANCE_DECK_MENU_KEYS: readonly string[] = ["o", "7", "8", "9", "0"];

/**
 * The native menu item a chord is the accelerator of, on a platform where
 * the webview eats it — or `null`. `released` is derived from the effective
 * preset and saved action overrides, just like the native menu's keys.
 *
 * On macOS the menu's key equivalents are handled by the application before
 * the webview sees a keystroke, so nothing is needed and nothing is
 * returned: a fallback there would fire the item twice. On Windows the
 * accelerators are bound too, but a keystroke that lands in the focused
 * webview never reaches them (Ctrl+, and Ctrl+8 did nothing on 0.5.1 while
 * typing into the search field proved the keys arrived), so the shell's ids
 * are produced here and handled exactly as a menu click is. Full screen is
 * left out: the shell does that one itself, on the native event.
 */
export function menuAccelerator(chord: KeyChord, platform: Platform, released: readonly string[] = []): string | null {
  if (platform.mac || chord.ctrlKey !== true || chord.metaKey === true || chord.altKey === true) {
    return null;
  }
  if (chord.key.toLowerCase() === "z") return chord.shiftKey === true ? "redo" : "undo";
  if (chord.key.toLowerCase() === "o" && chord.shiftKey === true) {
    return released.includes("import-folder") ? null : "import-folder";
  }
  if (chord.shiftKey === true) return null;
  const available = (id: string) => released.includes(id) ? null : id;
  switch (chord.key.toLowerCase()) {
    case "y":
      return "redo";
    case ",":
      return available("settings");
    case "o":
      return available("import");
    case "i":
      return available("info");
    case "b":
      return available("sub");
    case "7":
      return available("layout-one");
    case "8":
      return available("layout-two");
    case "9":
      return available("layout-simple");
    case "0":
      return available("layout-browser");
    default:
      return null;
  }
}

/**
 * The key a physical key stands for whatever shift or option made of it:
 * shift + 1 reports `!` and option + \ reports `«` on a US Mac, and both
 * are still the 1 and the \ the preset names. Letters and digits come back
 * as themselves; the punctuation the preset uses is named; anything else is
 * `null` and the event's own `key` is what there is.
 */
export function keyFromCode(code: string | undefined): string | null {
  if (!code) return null;
  const digit = /^Digit(\d)$/.exec(code);
  if (digit) return digit[1] ?? null;
  const letter = /^Key([A-Z])$/.exec(code);
  if (letter) return (letter[1] ?? "").toLowerCase();
  switch (code) {
    case "Slash": return "/";
    case "Backslash": return "\\";
    case "Semicolon": return ";";
    case "Comma": return ",";
    case "Period": return ".";
    case "BracketLeft": return "[";
    case "BracketRight": return "]";
    case "Minus": return "-";
    case "Equal": return "=";
    case "Quote": return "'";
    case "Backquote": return "`";
    default: return null;
  }
}

function isAsciiLetter(key: string): boolean {
  return /^[a-zA-Z]$/.test(key);
}

/** Whether an event's key is a binding's, letter case and shift aside. */
function keyMatches(bound: string, chord: KeyChord): boolean {
  if (bound === "") return false;
  if (bound.length === 1) {
    if (chord.key.toLowerCase() === bound.toLowerCase()) return true;
    // A letter the layout produced is that letter: on AZERTY the physical Q
    // key (code KeyQ) types `a`, and command + the physical A key (code KeyA)
    // types `q`, which is Quit, not Select All. The physical key only stands
    // in when shift or option turned the key into something else.
    if (isAsciiLetter(chord.key)) return false;
    return keyFromCode(chord.code) === bound.toLowerCase();
  }
  return chord.key === bound;
}

/**
 * Whether an event is a binding's chord. `metaKey` in a binding means the
 * platform's primary modifier; shift and option have to agree exactly, so
 * shift + cursor up is not cursor up.
 */
function chordMatches(bound: KeyChord, chord: KeyChord, platform: Platform): boolean {
  if (!keyMatches(bound.key, chord)) return false;
  if ((bound.metaKey === true) !== primary(chord, platform)) return false;
  if ((bound.shiftKey === true) !== (chord.shiftKey === true)) return false;
  if ((bound.altKey === true) !== (chord.altKey === true)) return false;
  return true;
}

/** A key taken away from a binding, or changed: the Keyboard pane's edits. */
export type KeyOverrides = Readonly<Record<string, KeyChord>>;

/**
 * The binding a chord asks for, with the person's own keys applied, or
 * `null`. The first binding in the table that matches wins, which is how
 * shift + cursor up extends the selection rather than jumping Player B.
 */
export function matchBinding(chord: KeyChord, platform: Platform, overrides: KeyOverrides = {}): Binding | null {
  // The other platform's modifier must not also trigger it, or Control-A on a
  // Mac would select all *and* move the caret to the start of the line.
  const wrongMod = platform.mac ? chord.ctrlKey === true : chord.metaKey === true;
  if (wrongMod) return null;
  for (const binding of BINDINGS) {
    if (binding.action === undefined) continue;
    const bound = overrides[binding.id] ?? binding.chord;
    if (chordMatches(bound, chord, platform)) return binding;
  }
  return null;
}

/**
 * The action a chord asks for, or `null`.
 *
 * `null` means "not ours" — the caller must let the event through rather than
 * swallow it, or browser and OS shortcuts stop working inside the app.
 */
export function actionFor(chord: KeyChord, platform: Platform, overrides: KeyOverrides = {}): Action | null {
  return matchBinding(chord, platform, overrides)?.action ?? null;
}

/**
 * Just enough of an element to decide whether it owns the keyboard.
 *
 * Structural rather than `HTMLElement`, so this module needs no DOM and stays
 * testable in the same plain-node environment as the rest of `src/lib`.
 */
export interface FocusTarget {
  tagName?: string;
  isContentEditable?: boolean;
  closest?: (selector: string) => unknown;
}

/** Marks a control that keeps Space and Enter for its own activation (#832). */
export const OWN_ACTIVATION = "data-own-activation";

/**
 * Whether a key press should be ignored because the user is typing into a
 * field.
 *
 * Arrow keys and Escape inside the search box belong to the box, not to the
 * track list — except the shortcut that focuses the box, which must still work
 * from anywhere.
 */
export function isTyping(target: FocusTarget | null | undefined): boolean {
  if (!target) return false;
  if (target.isContentEditable === true) return true;
  switch (target.tagName?.toUpperCase()) {
    case "INPUT":
    case "TEXTAREA":
    case "SELECT":
      return true;
    default:
      return false;
  }
}

/** Actions that still apply while a field has focus. */
const WHILE_TYPING: ReadonlySet<Action> = new Set<Action>([
  "focusSearch",
  "clearSearch",
]);

/** The action to run for an event, accounting for where the focus is. */
export function dispatch(
  chord: KeyChord,
  platform: Platform,
  target: FocusTarget | null | undefined,
  overrides: KeyOverrides = {},
): Action | null {
  return dispatchBinding(chord, platform, target, overrides)?.action ?? null;
}

/** As `dispatch`, but the whole binding: which deck it is for, and its id. */
export function dispatchBinding(
  chord: KeyChord,
  platform: Platform,
  target: FocusTarget | null | undefined,
  overrides: KeyOverrides = {},
): Binding | null {
  const binding = matchBinding(chord, platform, overrides);
  if (binding?.action === undefined) return null;
  if (isTyping(target) && !WHILE_TYPING.has(binding.action)) return null;
  // Space is Play/Pause and Enter loads a track, but on a focused control that
  // marks itself (the zoom buttons) they press that control, not the deck.
  if ((chord.key === " " || chord.key === "Enter") && target?.closest?.(`[${OWN_ACTIVATION}]`)) return null;
  return binding;
}

/**
 * The bindings: the map itself, one row each.
 *
 * `actionFor` walks this table, so what the Keyboard pane lists is what the
 * keys do, and a key changed there changes both. The rows are rekordbox's
 * own from the Export preset, in its wording and grouping (Browse, Player
 * A, Player B), plus this app's own few and the menu accelerators the shell
 * binds. A binding's `id` is what a changed key is filed under.
 */
export interface Binding {
  /** Stable, for the person's own key to be stored against. */
  id: string;
  group: "Track" | "Browse" | "Player A" | "Player B" | "General" | "Playlist" | "Menu";
  /** rekordbox's description of the command. */
  label: string;
  chord: KeyChord;
  /**
   * What the key does. A menu accelerator has none: the native menu answers
   * it, and the row is listed so the map is complete.
   */
  action?: Action;
  /** The deck a Player row drives; a browse or menu row has none. */
  deck?: "a" | "b";
  /**
   * rekordbox's command id, used to look up its preset keys and draw the
   * Keyboard row. A binding without one is this app's own.
   */
  command?: string;
  /** Where the Keyboard pane files a binding outside the Export tree. */
  pane?: "Browse" | "View" | "Track" | "File" | "General" | "Player A" | "Player B";
  /** A second chord for the same thing, not listed in the pane. */
  alias?: true;
}

/** Player A's rows: Player B's are the same with shift, `31xx` for `30xx`. */
const PLAYER_A: readonly Omit<Binding, "id" | "group" | "deck">[] = [
  { label: "Play/Pause", chord: { key: " " }, action: "playPause", command: "3006" },
  { label: "Quantize", chord: { key: "q" }, action: "quantize", command: "301c" },
  { label: "Cue", chord: { key: "c" }, action: "cue", command: "3007" },
  { label: "Memory Cue", chord: { key: "m" }, action: "memoryCue", command: "3024" },
  { label: "Loop In", chord: { key: "i" }, action: "loopIn", command: "300a" },
  { label: "Loop Out", chord: { key: "o" }, action: "loopOut", command: "300b" },
  { label: "Exit/Reloop", chord: { key: "r" }, action: "reloop", command: "300c" },
  { label: "1 Beat Loop", chord: { key: "4" }, action: "beatLoop1", command: "3012" },
  { label: "2 Beat Loop", chord: { key: "5" }, action: "beatLoop2", command: "3013" },
  { label: "4 Beat Loop", chord: { key: "6" }, action: "beatLoop4", command: "3014" },
  { label: "8 Beat Loop", chord: { key: "7" }, action: "beatLoop8", command: "3015" },
  { label: "16 Beat Loop", chord: { key: "8" }, action: "beatLoop16", command: "3016" },
  { label: "32 Beat Loop", chord: { key: "9" }, action: "beatLoop32", command: "3017" },
  { label: "Loop /2", chord: { key: "/" }, action: "loopHalf", command: "3018" },
  { label: "Loop x2", chord: { key: "\\", altKey: true }, action: "loopDouble", command: "3019" },
  { label: "Set Hot Cue A", chord: { key: "1" }, action: "hotCueA", command: "301e" },
  { label: "Set Hot Cue B", chord: { key: "2" }, action: "hotCueB", command: "301f" },
  { label: "Set Hot Cue C", chord: { key: "3" }, action: "hotCueC", command: "3020" },
  { label: "Clear Hot Cue A", chord: { key: "1", metaKey: true }, action: "clearHotCueA", command: "3021" },
  { label: "Clear Hot Cue B", chord: { key: "2", metaKey: true }, action: "clearHotCueB", command: "3022" },
  { label: "Clear Hot Cue C", chord: { key: "3", metaKey: true }, action: "clearHotCueC", command: "3023" },
  { label: "Call Next Memory Cue", chord: { key: "n" }, action: "nextMemoryCue", command: "3039" },
  { label: "Call Previous Memory Cue", chord: { key: "b" }, action: "previousMemoryCue", command: "303a" },
  { label: "Delete Memory Cue", chord: { key: "x" }, action: "deleteMemoryCue", command: "303b" },
  { label: "Jump Forward", chord: { key: "ArrowRight" }, action: "jumpForward", command: "3008" },
  { label: "Jump Reverse", chord: { key: "ArrowLeft" }, action: "jumpBack", command: "3009" },
  { label: "Memory Cue 1", chord: { key: "a" }, action: "callMemoryCue1", command: "3025" },
  { label: "Memory Cue 2", chord: { key: "s" }, action: "callMemoryCue2", command: "3026" },
  { label: "Memory Cue 3", chord: { key: "d" }, action: "callMemoryCue3", command: "3027" },
  { label: "Memory Cue 4", chord: { key: "f" }, action: "callMemoryCue4", command: "3028" },
  { label: "Memory Cue 5", chord: { key: "g" }, action: "callMemoryCue5", command: "3029" },
  { label: "Memory Cue 6", chord: { key: "h" }, action: "callMemoryCue6", command: "302a" },
  { label: "Memory Cue 7", chord: { key: "j" }, action: "callMemoryCue7", command: "302b" },
  { label: "Memory Cue 8", chord: { key: "k" }, action: "callMemoryCue8", command: "302c" },
  { label: "Memory Cue 9", chord: { key: "l" }, action: "callMemoryCue9", command: "302d" },
  { label: "Memory Cue 10", chord: { key: ";" }, action: "callMemoryCue10", command: "302e" },
  { label: "Show Memory Cues", chord: { key: "F10" }, action: "showMemory", command: "303f" },
  { label: "Show Hot Cues", chord: { key: "F11" }, action: "showHotCues", command: "3040" },
  { label: "Show Information", chord: { key: "F12" }, action: "showInfo", command: "3041" },
  { label: "Change Metronome sound", chord: { key: "F9" }, action: "metronomeSound", command: "3042" },
  { label: "SYNC", chord: { key: "F1" }, action: "sync", command: "304b" },
  { label: "Master Tempo", chord: { key: "F2" }, action: "masterTempo", command: "304d" },
  { label: "Tempo Reset", chord: { key: "F3" }, action: "tempoReset", command: "304e" },
  { label: "Pitch Bend +", chord: { key: "F5" }, action: "pitchBendUp", command: "304f" },
  { label: "Pitch Bend -", chord: { key: "F4" }, action: "pitchBendDown", command: "3050" },
  { label: "BPM +", chord: { key: "F7" }, action: "bpmUp", command: "3051" },
  { label: "BPM -", chord: { key: "F6" }, action: "bpmDown", command: "3052" },
  { label: "Adjust BPM/BeatGrid", chord: { key: "g", metaKey: true }, action: "adjustGrid", command: "303e" },
  { label: "Shift Beatgrid left", chord: { key: "ArrowLeft", metaKey: true }, action: "shiftGridLeft", command: "3044" },
  { label: "Shift Beatgrid right", chord: { key: "ArrowRight", metaKey: true }, action: "shiftGridRight", command: "3043" },
  { label: "Shift Beatgrid to the center", chord: { key: "\\", metaKey: true, altKey: true }, action: "shiftGridToCenter", command: "3045" },
];

/** Player B's row for one of Player A's: shift, and the `31xx` command. */
function playerB(row: Omit<Binding, "id" | "group" | "deck">): Binding {
  // The metronome's sound is the engine's, not a deck's: Player B has no row.
  const shifted: Binding = {
    ...row,
    id: `b.${row.action ?? row.label}`,
    group: "Player B",
    deck: "b",
    chord: { ...row.chord, shiftKey: true },
  };
  if (row.command !== undefined) shifted.command = row.command.replace(/^30/, "31");
  return shifted;
}

/**
 * rekordbox's command for a hot cue pad: Set A to C are `301e`-`3020` and
 * Clear `3021`-`3023`; D is `3054` and `3055`; E to P run from `307f` (Set)
 * and `308b` (Clear). Player B's are the same plus `0x100`.
 */
function hotCueCommand(kind: "hotCue" | "clearHotCue", letter: string, deck: "a" | "b"): string {
  const index = letter.charCodeAt(0) - 65;
  const set = kind === "hotCue";
  let id: number;
  if (index < 3) id = (set ? 0x301e : 0x3021) + index;
  else if (index === 3) id = set ? 0x3054 : 0x3055;
  else id = (set ? 0x307f : 0x308b) + index - 4;
  return (id + (deck === "b" ? 0x100 : 0)).toString(16);
}

export const BINDINGS: readonly Binding[] = [
  { id: "focusSearch", group: "Browse", label: "Search", chord: { key: "f", metaKey: true }, action: "focusSearch", command: "7003" },
  { id: "clearSearch", group: "Browse", label: "Clear Search", chord: { key: "Escape" }, action: "clearSearch", pane: "Browse" },
  { id: "selectAll", group: "Browse", label: "Select All", chord: { key: "a", metaKey: true }, action: "selectAll", pane: "Browse" },
  { id: "moveUp", group: "Browse", label: "Cursor Up", chord: { key: "ArrowUp" }, action: "moveUp", pane: "Browse" },
  { id: "moveDown", group: "Browse", label: "Cursor Down", chord: { key: "ArrowDown" }, action: "moveDown", pane: "Browse" },
  { id: "extendUp", group: "Browse", label: "Extend Selection Up", chord: { key: "ArrowUp", shiftKey: true }, action: "extendUp", pane: "Browse" },
  { id: "extendDown", group: "Browse", label: "Extend Selection Down", chord: { key: "ArrowDown", shiftKey: true }, action: "extendDown", pane: "Browse" },
  { id: "pageUp", group: "Browse", label: "Page Up", chord: { key: "PageUp" }, action: "pageUp", pane: "Browse" },
  { id: "pageDown", group: "Browse", label: "Page Down", chord: { key: "PageDown" }, action: "pageDown", pane: "Browse" },
  { id: "toTop", group: "Browse", label: "Cursor to Top", chord: { key: "Home" }, action: "toTop", pane: "Browse" },
  { id: "toBottom", group: "Browse", label: "Cursor to Bottom", chord: { key: "End" }, action: "toBottom", pane: "Browse" },
  { id: "toTop.arrow", group: "Browse", label: "Cursor to Top", chord: { key: "ArrowUp", metaKey: true }, action: "toTop", alias: true },
  { id: "toBottom.arrow", group: "Browse", label: "Cursor to Bottom", chord: { key: "ArrowDown", metaKey: true }, action: "toBottom", alias: true },
  { id: "analyseSelection", group: "Browse", label: "Analyze Track", chord: { key: "a", metaKey: true, shiftKey: true }, action: "analyseSelection", pane: "Browse" },
  { id: "loadPlayer1", group: "Browse", label: "Load on Player 1", chord: { key: "Enter" }, action: "loadPlayer1", pane: "Browse" },
  { id: "loadPlayer2", group: "Browse", label: "Load on Player 2", chord: { key: "Enter", shiftKey: true }, action: "loadPlayer2", pane: "Browse" },
  { id: "loadDeck1", group: "Browse", label: "Load track to Deck 1", chord: { key: "" }, action: "loadPlayer1", command: "b129", pane: "Browse" },
  { id: "loadDeck2", group: "Browse", label: "Load track to Deck 2", chord: { key: "" }, action: "loadPlayer2", command: "b12a", pane: "Browse" },
  { id: "loadLeftDeck", group: "Browse", label: "Load track to Left Deck", chord: { key: "" }, action: "loadPlayer1", command: "b12d", pane: "Browse" },
  { id: "loadRightDeck", group: "Browse", label: "Load track to Right Deck", chord: { key: "" }, action: "loadPlayer2", command: "b12e", pane: "Browse" },
  { id: "locateLoaded", group: "Browse", label: "Locate track loaded on deck", chord: { key: "l", metaKey: true }, action: "locateLoaded", command: "b139" },
  // App default: reveal the selected file; configurable under Track.
  { id: "showInFinder", group: "Browse", label: "Show in Finder", chord: { key: "r", metaKey: true }, action: "showInFinder", command: "400d" },
  // Native command rows have no default chord in the Export preset.
  ...NATIVE_COMMANDS.map(([action, command, label, group]) => ({ id: action, action, command, label, group, chord: { key: "" } })),
  { id: "sortItems", group: "Playlist", label: "Sort Items", chord: { key: "" }, action: "sortItems", command: "500d" },
  { id: "renumberTrackOrder", group: "Playlist", label: "Renumber Track Order", chord: { key: "" }, action: "renumberTrackOrder", command: "500e" },
  ...PLAYER_A.map((row): Binding => ({ ...row, id: row.action ?? row.label, group: "Player A", deck: "a" })),
  // The preset gives Player B no clears for its pads, no `Adjust
  // BPM/BeatGrid`, and the metronome's sound is the engine's: none of those
  // rows exists there.
  ...PLAYER_A.filter((row) =>
    row.action !== "metronomeSound" && row.action !== "adjustGrid" && hotCuePad(row.action ?? "cue")?.clear !== true)
    .map(playerB),
  // The existing GRID button, requested as an assignable action (#858).
  // App-owned: no native command ID or preset key is asserted.
  ...(["a", "b"] as const).map((deck): Binding => ({
    id: `${deck}.markDownbeat`, group: deck === "a" ? "Player A" : "Player B",
    pane: deck === "a" ? "Player A" : "Player B", deck,
    label: "Mark the downbeat here", chord: { key: "" }, action: "markDownbeat",
  })),
  // The mixer's kill buttons: this app's own, unbound until the person picks a
  // key (an empty chord matches nothing).
  ...(["a", "b"] as const).flatMap((deck): Binding[] =>
    ([["Low", "eqKillLow"], ["Mid", "eqKillMid"], ["High", "eqKillHigh"]] as const).map(([band, action]) => ({
      id: `${deck}.${action}`,
      group: deck === "a" ? "Player A" : "Player B",
      label: `${band} Kill`,
      chord: { key: "" },
      action,
      deck,
      pane: deck === "a" ? "Player A" : "Player B",
    }))),
  // Hot cue pads D to H, and Player B's clears: unbound, since the Export
  // preset binds nothing to them, but rekordbox's own commands [OBS static:
  // `djplay::UiPlayer::getAllCommands` lists them in EXPORT mode, rekordbox
  // 7.2.19], which the Performance presets do give keys.
  ...(["a", "b"] as const).flatMap((deck): Binding[] => {
    const group = deck === "a" ? "Player A" : "Player B";
    const own = (kind: "hotCue" | "clearHotCue", letter: string): Binding => ({
      id: `${deck === "a" ? "" : "b."}${kind}${letter}`,
      group,
      label: `${kind === "hotCue" ? "Set" : "Clear"} Hot Cue ${letter}`,
      chord: { key: "" },
      action: `${kind}${letter}` as Action,
      deck,
      command: hotCueCommand(kind, letter, deck),
    });
    const letters = ["D", "E", "F", "G", "H"];
    return [
      ...letters.map((letter) => own("hotCue", letter)),
      ...(deck === "b" ? ["A", "B", "C"] : []).map((letter) => own("clearHotCue", letter)),
      ...letters.map((letter) => own("clearHotCue", letter)),
    ];
  }),
  // PERFORMANCE mode's fixed-distance beat jumps, for each deck: rekordbox's
  // own commands (see `FIXED_JUMPS`), unbound until the Keyboard pane gives
  // one a key.
  ...(["a", "b"] as const).flatMap((deck): Binding[] => FIXED_JUMPS.map((jump): Binding => ({
    id: `${deck === "a" ? "" : "b."}${jump.action}`,
    group: deck === "a" ? "Player A" : "Player B",
    label: jump.label,
    chord: { key: "" },
    action: jump.action,
    deck,
    command: deck === "a" ? jump.command : jump.command.replace(/^30/, "31"),
  }))),
  // Next and Previous Track run the skip buttons, which load along the list
  // deck 1's track came from: Player A has them, Player B has no list to
  // continue. rekordbox's Export key for both is command + cursor down/up
  // [OBS], which this app already gives Cursor to Bottom/Top (`toBottom.arrow`),
  // so they stay unbound in Export; the Performance presets give them keys.
  { id: "nextTrack", group: "Player A", label: "Next Track", chord: { key: "" }, action: "nextTrack", deck: "a", command: "301a" },
  { id: "previousTrack", group: "Player A", label: "Previous Track", chord: { key: "" }, action: "previousTrack", deck: "a", command: "301b" },
  // Performance-only deck commands, unbound in Export as rekordbox leaves
  // them: the Performance presets give them their keys.
  ...(["a", "b"] as const).flatMap((deck): Binding[] => ([
    ["returnToStart", "Return to the beginning of the track", "3057"],
    ["halveBpm", "Halve the BPM value", "30ac"],
    ["doubleBpm", "Double the BPM value", "30ad"],
  ] as const).map(([action, label, command]): Binding => ({
    id: `${deck === "a" ? "" : "b."}${action}`,
    group: deck === "a" ? "Player A" : "Player B",
    label,
    chord: { key: "" },
    action,
    deck,
    pane: deck === "a" ? "Player A" : "Player B",
    // The capture's Deck 2 group mirrors Deck 1's except for Halve/Double the
    // BPM value [OBS static, rekordbox 7.2.19], so those two have no Deck 2
    // command id; Player B's rows stay app-owned and unbound.
    ...(deck === "a" ? { command } : action === "returnToStart" ? { command: "3157" } : {}),
  }))),
  // The zoom cluster's buttons as keys. Performance presets only: the Export
  // tree has no zoom command.
  ...([
    ["zoomIn", "Zoom In", "3000"],
    ["zoomOut", "Zoom Out", "3001"],
    ["zoomReset", "Reset Zoom", "3002"],
  ] as const).map(([action, label, command]): Binding => ({
    id: action, group: "General", label, chord: { key: "" }, action, command, pane: "General",
  })),
  { id: "volumeUp", group: "General", label: "Volume", chord: { key: "F12", metaKey: true }, action: "volumeUp", command: "3003" },
  { id: "volumeDown", group: "General", label: "Volume Down", chord: { key: "F11", metaKey: true }, action: "volumeDown", command: "3004" },
  { id: "mute", group: "General", label: "Mute", chord: { key: "F10", metaKey: true }, action: "mute", command: "3005" },
  { id: "menu.import", group: "Menu", label: "Import File", chord: { key: "o", metaKey: true }, command: "2000" },
  { id: "menu.settings", group: "Menu", label: "Preferences", chord: { key: ",", metaKey: true }, command: "200a" },
  { id: "menu.info", group: "Menu", label: "Information Window", chord: { key: "i", metaKey: true }, command: "b103" },
  { id: "menu.sub", group: "Menu", label: "Sub Browser", chord: { key: "b", metaKey: true }, pane: "View" },
  { id: "menu.layout-one", group: "Menu", label: "1 Player", chord: { key: "7", metaKey: true }, command: "b040" },
  { id: "menu.layout-two", group: "Menu", label: "2 Players", chord: { key: "8", metaKey: true }, command: "b043" },
  { id: "menu.layout-simple", group: "Menu", label: "Simple Player", chord: { key: "9", metaKey: true }, command: "b041" },
  { id: "menu.layout-browser", group: "Menu", label: "Full Browser", chord: { key: "0", metaKey: true }, command: "b042" },
  { id: "menu.fullscreen", group: "Menu", label: "Full Screen", chord: { key: "f", metaKey: true, shiftKey: true }, command: "b04e" },
];

/** Whether two chords are the same keys. */
export function sameChord(a: KeyChord, b: KeyChord): boolean {
  return a.key.toLowerCase() === b.key.toLowerCase()
    && (a.metaKey === true) === (b.metaKey === true)
    && (a.shiftKey === true) === (b.shiftKey === true)
    && (a.altKey === true) === (b.altKey === true);
}

/**
 * The chord an event is, for the Keyboard pane to store: the key the
 * physical key stands for, and the platform's own modifier as `metaKey`.
 * A modifier on its own, or the other platform's, is not a chord: `null`.
 */
export function chordFromEvent(event: KeyChord, platform: Platform): KeyChord | null {
  if (["Shift", "Meta", "Control", "Alt", "Dead", "Unidentified", ""].includes(event.key)) return null;
  if (platform.mac ? event.ctrlKey === true : event.metaKey === true) return null;
  const chord: KeyChord = {
    key: isAsciiLetter(event.key) ? event.key.toLowerCase() : (keyFromCode(event.code) ?? event.key),
  };
  if (primary(event, platform)) chord.metaKey = true;
  if (event.shiftKey === true) chord.shiftKey = true;
  if (event.altKey === true) chord.altKey = true;
  return chord;
}

/** The names rekordbox prints in a key badge for keys that are not letters. */
const KEY_NAMES: Record<string, string> = {
  " ": "spacebar",
  Enter: "enter",
  ArrowLeft: "cursor left",
  ArrowRight: "cursor right",
  ArrowUp: "cursor up",
  ArrowDown: "cursor down",
  Home: "home",
  End: "end",
  Escape: "esc",
  PageUp: "page up",
  PageDown: "page down",
  Backspace: "backspace",
  Delete: "delete",
  Tab: "tab",
};

/**
 * A chord as rekordbox's Keyboard pane prints it: `spacebar`,
 * `command + cursor down`, `shift + command + F`. `metaKey` in a binding
 * means the platform's primary modifier, so it reads `ctrl` on Windows.
 */
export function describeChord(chord: KeyChord, platform: Platform): string {
  const parts: string[] = [];
  if (chord.shiftKey) parts.push("shift");
  if (chord.altKey) parts.push(platform.mac ? "option" : "alt");
  if (chord.metaKey || chord.ctrlKey) parts.push(platform.mac ? "command" : "ctrl");
  const name = KEY_NAMES[chord.key] ?? (chord.key.length === 1 ? chord.key.toUpperCase() : chord.key);
  parts.push(name);
  return parts.join(" + ");
}

/** The running platform, read once. */
export function detectPlatform(): Platform {
  if (typeof navigator === "undefined") return { mac: false };
  // `platform` is deprecated but is the only reliable signal in WKWebView;
  // userAgent carries "Macintosh" there too, so either answers.
  const hint = `${navigator.platform ?? ""} ${navigator.userAgent}`;
  const mac = /Mac|iPhone|iPad/.test(hint);
  const linux = /Linux/.test(hint);
  // A Linux or Mac browser can send a Windows user agent (Playwright's
  // "Desktop Chrome" does), so the host's own name wins.
  return { mac, linux, windows: !mac && !linux && /Windows|Win32|Win64/.test(hint) };
}

/**
 * A menu label as this platform words it. "Show in Finder" stays the name the
 * menus are keyed and translated by; Windows reads it as "Show in Explorer".
 */
export function platformLabel(label: string, platform: Platform = detectPlatform()): string {
  return label === "Show in Finder" && platform.windows === true ? "Show in Explorer" : label;
}
