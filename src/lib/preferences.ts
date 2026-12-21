/**
 * The Preferences window's choices, and how they are kept.
 *
 * Every field here drives something the application actually does; a choice
 * with nothing behind it is not stored, because a switch that changes nothing
 * is worse than no switch. The layout of rekordbox's window — which pane and
 * tab a choice sits under — is the window's business, not this module's.
 *
 * Stored in localStorage beside the session, and checked on the way back in
 * the same way: a hand-edited value, a value from a build that spelt a choice
 * differently, or nothing at all must each come back as a working set.
 */
import { legacyAnalysisOrder } from "./analysisChoice";
import { ANALYSIS_SLOTS, SLOTS } from "./queue";
import { KEY_PRESETS, type KeyPreset } from "./keyPresets";
import type { KeyChord } from "./shortcuts";
import { fromCamelot, toCamelot, type TrafficLightReach } from "./camelot";
import type {
  KeyDisplay, MenuSlot, OverviewWaveform, WaveformColor, WaveformPosition,
} from "@/ipc/types";

/** BEAT SYNC matches the tempo and the bar; BPM SYNC the tempo alone. */
export type SyncType = "beat" | "bpm";

/**
 * View › Color › HOT CUE color: the default colours of hot cues that have
 * none of their own, rekordbox's four tables (see `hotCueColours.ts`).
 */
export type HotCueColor = "cdj" | "cold1" | "cold2" | "colorful";

/**
 * View › Display Type › Beat Count Display: what the number beside the
 * playhead counts — bars into the track, or bars or beats to the next memory
 * cue, the way a CDJ's count-down does.
 */
export type BeatCount = "position" | "toMemoryBars" | "toMemoryBeats";

/** Audio › Sample Rate, in hertz; what the device is asked to run at. */
export type SampleRate = 44_100 | 48_000 | 88_200 | 96_000;
export const SAMPLE_RATES: readonly SampleRate[] = [44_100, 48_000, 88_200, 96_000];

/** Audio › Buffer size, in frames; the slider's stops. */
export const BUFFER_SIZES: readonly number[] = [64, 128, 256, 512, 1024, 2048];

/** Audio › Metronome: which click, and how loud. */
export type MetronomeSound = 1 | 2 | 3;
export type MetronomeVolume = "small" | "middle" | "large";

/** The fraction of a beat the quantized cue snaps to. */
export type QuantizeBeat = "1/1" | "1/2" | "1/4" | "1/8";

export const QUANTIZE_BEATS: readonly QuantizeBeat[] = ["1/1", "1/2", "1/4", "1/8"];

/** How many beats one quantize step is: `1/4` is a quarter of a beat. */
export function quantizeFraction(value: QuantizeBeat): number {
  switch (value) {
    case "1/2": return 0.5;
    case "1/4": return 0.25;
    case "1/8": return 0.125;
    default: return 1;
  }
}

/**
 * The five stops of the FontSize and Line Space sliders, as multiples of the
 * measured token. The middle stop is the measured size; the others are
 * [ASSUME] — rekordbox's own steps have not been measured, only that the
 * slider has a small end and a large one.
 */
export const BROWSE_SCALE_STEPS = 5;
export const BROWSE_SCALES: readonly number[] = [0.8, 0.9, 1, 1.15, 1.3];
export const BROWSE_SCALE_DEFAULT = 2;
export const BROWSE_ICON_SIZES = [12, 16, 20, 24, 32] as const;
const LEGACY_BROWSE_ICON_SIZES = [12, 12, 16, 24, 32] as const;

export function browseScale(step: number): number {
  return BROWSE_SCALES[step] ?? 1;
}

/**
 * Row pitch of the Browse track list per Font Size stop, in the physical
 * pixels a read-only Windows rig capture of rekordbox 7.2.14 measured (issue
 * #575, PR #1254) with Line Space on its smallest stop: stop 0 = 15, the
 * default stop 2 = 23, stop 4 = 43. Stops 1 and 3 were not captured and are
 * the midpoints of their neighbours [ASSUME]. Only ratios are used.
 * Glyph size keeps the separate `BROWSE_SCALES`; this table is the row
 * height's response to Font Size, which the capture found to be far steeper.
 */
export const BROWSE_ROW_FONT_PX: readonly number[] = [15, 19, 23, 33, 43];

/**
 * Line Space's own range at Font Size on its smallest stop: 15px at stop 0
 * and 22px at stop 4 (22/15 = 1.467 end to end). Only those two stops were
 * captured; the rest are spaced evenly about the default stop 2 [ASSUME],
 * which keeps the default at 1.0 and the stop 4 / stop 0 ratio at 22/15.
 */
export const BROWSE_ROW_LINE_SCALES: readonly number[] = [0.811, 0.905, 1, 1.095, 1.189];

/**
 * Multiplier on the measured default row height for a pair of Browse
 * sliders: Font Size relative to its default stop, times Line Space relative
 * to its default stop. That the two combine as a product is [ASSUME]; the
 * capture moved them one at a time.
 */
export function browseRowScale(fontStep: number, lineStep: number): number {
  const font = (BROWSE_ROW_FONT_PX[fontStep] ?? BROWSE_ROW_FONT_PX[BROWSE_SCALE_DEFAULT]!)
    / BROWSE_ROW_FONT_PX[BROWSE_SCALE_DEFAULT]!;
  return font * (BROWSE_ROW_LINE_SCALES[lineStep] ?? 1);
}

/**
 * Browse › FontSize, Bold and the tree's Line Space as the CSS custom
 * properties the tree draws with. `rowBase` is the measured row height in px
 * (`--s-row-height`).
 */
export function browseListVars(
  view: { browseFontSize: number; treeLineSpace: number; browseBold: boolean },
  rowBase: number,
): Record<string, string | number> {
  return {
    "--s-row-height": `${Math.round(rowBase * browseScale(view.treeLineSpace))}px`,
    "--f-size-ui": `calc(${browseScale(view.browseFontSize)} * var(--f-size-ui-base))`,
    "--browse-weight": view.browseBold ? 700 : 400,
  };
}

export type VuMeterMode = "normal" | "fabulous";

export const LOCALES = [
  "en", "fr", "de", "es", "it", "nl", "ru", "pt", "sv", "da", "tr", "el", "hu", "cs",
  "zh-CN", "zh-TW", "ko", "ja",
] as const;
export type Locale = (typeof LOCALES)[number];

export interface ViewPreferences {
  /** Language used by the application UI. */
  locale: Locale;
  /** Show BPM-change labels and ramps on player waveforms. */
  showBpmChanges: boolean;
  vuMeter: VuMeterMode;
  /** Media Player › Display Tempo slider. */
  tempoSlider: boolean;
  /** Show Tooltips. */
  tooltips: boolean;
  /** Browse › FontSize, as a slider stop 0 to 4. */
  browseFontSize: number;
  /** Browse › Bold. */
  browseBold: boolean;
  /** Browse › Line Space of the track list, as a slider stop 0 to 4. */
  browseLineSpace: number;
  /**
   * Browse › Line Space of the tree, as a slider stop 0 to 4. Ours:
   * rekordbox has one Line Space for both.
   */
  treeLineSpace: number;
  /** Scroll with the selection cursor around the middle of the track list. */
  centerSelectedTrack: boolean;
  resetLinkColorsOnExit: boolean;
  /** Browse › Sidebar Icon Size, in CSS pixels. */
  browseIconSize: (typeof BROWSE_ICON_SIZES)[number];
  /** Key display format: `Ebm` or `2A`. */
  keyDisplay: KeyDisplay;
  /** Use the stored key label for browser and local deck display. */
  databaseKeyDisplay: boolean;
  /** How the browser's Key column is ordered. */
  keySort: "alphabetical" | "musical";
  /** Full/Preview Waveform: the deck's overview, single-sided or mirrored. */
  overviewWaveform: OverviewWaveform;
  /** Media Browser › Explorer: the folders on disk in the tree. */
  explorer: boolean;
  /** Browser panel › Display Cue Markers on Preview. */
  previewCueMarkers: boolean;
  /** Browser panel › Display All Tracks in the Playlists. */
  allTracks: boolean;
  /** Browser panel › Display the number of tracks in a playlist on the Tree View. */
  playlistCounts: boolean;
  /**
   * The tree rail's shortcuts: playlists put there by Add To Shortcut, by
   * their ids, in the order they were added. Not a Preferences pane's
   * choice, but kept with them because it is the same kind of thing: how
   * this window is set up, for this person.
   */
  shortcuts: string[];
  /** Phrases › Phrase (Full Waveform): the phrase strip over the overview. */
  phraseFull: boolean;
  /** Phrases › Always show types of phrases: the labels in that strip. */
  phraseLabels: boolean;
  /** Vocal › Vocal (Full Waveform): the vocal strip under the overview. */
  vocalFull: boolean;
  /** Traffic Light: how far around the loaded track's key the browser lights. */
  trafficLight: TrafficLightReach;
  /** Color › Waveform color: the deck's palette — BLUE, RGB or 3Band. */
  waveformColor: WaveformColor;
  /** Color › HOT CUE color. */
  hotCueColor: HotCueColor;
  /** Display Type › Beat Count Display. */
  beatCount: BeatCount;
  /**
   * Display Type › Click on the waveform for PLAY and CUE. On, a click on
   * the enlarged waveform plays a stopped deck, and pauses a playing one
   * and takes the playhead as its cue point; the head does not move for a
   * click. The window's switch is "Disable", so this is stored the way
   * round the deck reads it.
   */
  waveformClick: boolean;
}

export interface AudioPreferences {
  /**
   * The output device's stable id, or `null` for the system default. It is
   * kept even while that device is unplugged: the engine falls back to the
   * default for the time being and uses it again when it returns.
   */
  outputDevice: string | null;
  sampleRate: SampleRate;
  /** Frames per device buffer; one of `BUFFER_SIZES`. */
  bufferSize: number;
  metronomeSound: MetronomeSound;
  metronomeVolume: MetronomeVolume;
}

export type AnalysisMode = "rekordbox" | "rbxport";

/**
 * Rekordbox's BPM Range choices, in its order, 70–180 the default
 * (`analyzer::bpmRangeList` in rekordbox 7; the same ten in its Analysis
 * Setting dialog and Preferences > Analysis > Track Analysis [OBS]). The
 * tempo search stays inside the chosen range, so 180–200 BPM music needs
 * one that reaches past 180 or it is counted at half speed.
 */
export const BPM_RANGES = [
  "70-180", "48-95", "58-115", "68-135", "78-155", "88-175", "98-195", "108-215", "118-235", "128-255",
] as const;
export type BpmRange = (typeof BPM_RANGES)[number];

/** The lowest and highest tempo a BPM Range choice searches. */
export function bpmRangeLimits(range: BpmRange): { minBpm: number; maxBpm: number } {
  const [minBpm = 70, maxBpm = 180] = range.split("-").map(Number);
  return { minBpm, maxBpm };
}

export interface AnalysisPreferences {
  mode: AnalysisMode;
  concurrentTracks: number;
  /** Auto Analysis: analyse a track when it is added to the library. */
  auto: boolean;
  /** Add a memory cue on the first beat; also the Analysis Setting default. */
  firstBeatCue: boolean;
  /** The tempo range automatic analysis searches; also the Analysis Setting default. */
  bpmRange: BpmRange;
  /**
   * Key Analysis > "Write the value to the ID3 tag": a key analysis finds,
   * or an edited key, also goes into the track's audio file (MP3 and AIFF
   * `TKEY`, FLAC `INITIALKEY`), as rekordbox's `writeKeyInTag` does. Off by
   * default, as it is in rekordbox.
   */
  writeKeyTag: boolean;
  /**
   * Key Analysis > "Analyze key": off keeps the keys a track already has, such
   * as ones from Mixed In Key, for automatic analysis and as the default of
   * the Analysis Setting window's KEY box. On by default.
   */
  detectKey: boolean;
  /** Preferred order across built-in and registered analysis stages. */
  stageOrder?: string[];
}

/**
 * DJ System: what a stick gets on its first export. A stick that already
 * carries settings keeps its own, which its device panel edits.
 */
export interface DjSystemPreferences {
  waveformColor: WaveformColor;
  waveformPosition: WaveformPosition;
  overviewWaveform: OverviewWaveform;
  keyDisplay: KeyDisplay;
  /** Local jog display choice. USB image changes are explicit. */
  jogMode: "artwork" | "custom";
  /** The browse categories, or null for rekordbox's reference rows. */
  categories: MenuSlot[] | null;
  /** The sort options, or null for the reference rows. */
  sorts: MenuSlot[] | null;
  /** `menuItem` of the sort option shown beside the track name; null for none. */
  subColumn: number | null;
  /**
   * Whether a new USB drive gets its PIONEER folder structure when it is
   * synced for the first time. Before that first sync its device settings
   * remain read-only.
   */
  createDatabaseFolders: boolean;
  /**
   * The OS name of the network interface PRO DJ LINK runs on (`en0`,
   * `Ethernet 2`), or null to take the one the players are reached through.
   */
  linkInterface: string | null;
  /** Optional computer label advertised when starting LINK. */
  exportName: string | null;
  /** Start PRO DJ LINK when a player or mixer first appears on the network. */
  autoJoinLink: boolean;
  linkKeySort: "alphabetical" | "musical";
}

export const UPDATE_FREQUENCIES = ["start", "daily", "weekly"] as const;
export type UpdateFrequency = (typeof UPDATE_FREQUENCIES)[number];

/** Which releases updates come from: stable ones, or nightly builds too. */
export const UPDATE_CHANNELS = ["stable", "nightly"] as const;
export type UpdateChannel = (typeof UPDATE_CHANNELS)[number];

/** What adding a track a playlist already holds does: ask, leave it out, or add it again. */
export const DUPLICATE_TRACKS = ["ask", "skip", "add"] as const;
export type DuplicateTracks = (typeof DUPLICATE_TRACKS)[number];

/**
 * What Import Playlist does with the tracks of a device's playlist that the
 * collection does not have: copy them to `PioneerDJ/Imported from Device`
 * and import the whole playlist, ask first as rekordbox does, import only
 * the tracks the collection has, or import nothing.
 */
export const DEVICE_IMPORT_MISSING = ["copy", "ask", "matched", "cancel"] as const;
export type DeviceImportMissingPreference = (typeof DEVICE_IMPORT_MISSING)[number];

/**
 * What a folder dropped onto the playlist tree does when a list there already
 * has its name. rekordbox asks every time (`TreeViewer::showReplaceListAlert`);
 * rbxport imports it as a copy beside the old list unless told otherwise, and
 * only `ask` asks (#355, Chris's 2026-10-12 decision).
 */
export const FOLDER_DROP_CLASH = ["copy", "replace", "keep", "ask"] as const;
export type FolderDropClash = (typeof FOLDER_DROP_CLASH)[number];

export interface AdvancedPreferences {
  /**
   * Database › iTunes › iTunes Library File (#1375): the iTunes / Music
   * `Library.xml` the Sync Manager's iTunes column reads, as rekordbox keeps
   * it under Preferences › Advanced › Database [OBS rekordbox FAQ,
   * `DetailiTunesLibraryFileComponent` in rekordbox 7]. Empty is the file at
   * its usual place, found when the column opens.
   */
  itunesLibrary: string;
  /** Auto Relocate Search Folders › Specified user folders: the list. */
  relocateFolders: string[];
  /**
   * Auto Relocate Search Folders' boxes [OBS rekordbox 7.2.19 static,
   * `DetailAutoRelocate` and `SettingIF::isSelectedAutoRelocate*Folder`]:
   * Music, Video and Desktop are searched by default; the Specified user
   * folders only once that box is ticked.
   */
  relocateMusic: boolean;
  relocateVideo: boolean;
  relocateDesktop: boolean;
  relocateUserFolders: boolean;
  /**
   * Browse › My Tag › Add "My Tag" to the "Comments" (#605): a track's My
   * Tags are written after its comment in a slash-star block
   * (`Comment /* Peak / Warm-up`, then a closing star-slash), as rekordbox's
   * `writeMytag` does. Off by default, as it is in rekordbox. The switch
   * rewrites every tagged track's comment before it changes.
   */
  myTagComments: boolean;
  /** Library Protection: refuse every edit, whatever rekordbox is doing. */
  protectLibrary: boolean;
  /**
   * Browse › "Write metadata edits to the audio file's tags" (#1238): an
   * edited title, artist, album, year, track or disc number, original artist,
   * composer, remixer, lyricist, genre, label or key is also written into the
   * track's file (MP3, AIFF and FLAC). RBXport's own opt-in, not
   * rekordbox's; it changes music files, so it is off by default, and off
   * for every existing user: a preference saved before it existed has none.
   */
  writeMetadataTags: boolean;
  /** Edit Library › Double-click to edit; off is a click on a selected row. */
  doubleClickToEdit: boolean;
  /** Adding tracks a playlist already holds: asked each time, or always skipped or added again. */
  duplicateTracks: DuplicateTracks;
  /** Import Playlist from a device: what happens to tracks the collection lacks. */
  deviceImportMissing: DeviceImportMissingPreference;
  /** A dropped folder whose name a list beside it already has: copy, replace, keep, or ask. */
  folderDropClash: FolderDropClash;
  syncType: SyncType;
  /** Allow BEAT/BPM SYNC with double/half BPM. */
  syncDoubleHalf: boolean;
  /** Calling a saved Hot Cue also changes the deck's temporary CUE point. */
  smartCue: boolean;
  gateCue: boolean;
  quantizeBeat: QuantizeBeat;
  /** Ask the download server for a newer version when the app starts. */
  checkUpdates: boolean;
  /** How often that automatic check runs: every start, once a day, once a week. */
  updateFrequency: UpdateFrequency;
  /** Stable unless chosen otherwise, for every existing user too. */
  updateChannel: UpdateChannel;
  /** A track played for `playbackTime` seconds goes on today's history and its count goes up. */
  recordHistory: boolean;
  /**
   * Browse › Playback time setting: how many seconds of a track playing on
   * the deck before it is added to history and coloured as played (#540).
   * rekordbox 7.2.19 keeps 1–60, 60 by default (`SettingIF::getCurrentPlayedTime`
   * @0x1015d43f8, `setPlayedTime` @0x1015d448c) [OBS static].
   */
  playbackTime: number;
}

/** Browse › Playback time setting's range in seconds, and its default. */
export const PLAYBACK_TIME = { min: 1, max: 60, default: 60 } as const;

/**
 * Keyboard: rekordbox's preset the keys start from (`keyPresets.ts`), and
 * the keys changed from it, by binding id (`shortcuts.ts`).
 */
export interface KeyboardPreferences {
  preset: KeyPreset;
  overrides: Record<string, KeyChord>;
}

export interface Preferences {
  rekordbox: {
    syncBrowseSettings: boolean;
    /** Follow rekordbox's View › Color: Waveform color and HOT CUE color. */
    syncColorSettings: boolean;
  };
  view: ViewPreferences;
  audio: AudioPreferences;
  analysis: AnalysisPreferences;
  djSystem: DjSystemPreferences;
  advanced: AdvancedPreferences;
  keyboard: KeyboardPreferences;
  usbExport: {
    xdjR1Support: boolean; deleteUnlistedMusic: boolean; maximumCompatibility: boolean; conversionFormat: "wav" | "aiff" | "mp3";
    /** After SYNC, compare every file on the stick with its source, not only what the sync changed. */
    verifyAllFiles: boolean;
    /** Sync Manager without its iTunes column; Linux never has one. */
    hideItunes: boolean;
    /**
     * What Sync Manager's Import brings back from a stick. SYNC never brings
     * anything back: device changes reach the library only through Import,
     * as rekordbox's reach its collection only through Update Collection.
     */
    importButtonCues: boolean; importButtonHistory: boolean; importButtonSettings: boolean; importButtonRatings: boolean;
  };
}

export type PreferencePane = keyof Preferences;

/**
 * rekordbox's own defaults, as the captures of a fresh window show them
 * [OBS], except where the application differs on purpose: the browse scale
 * is the measured size, and a stick's rows default to the reference rows.
 */
export const DEFAULT_PREFERENCES: Preferences = {
  rekordbox: { syncBrowseSettings: true, syncColorSettings: true },
  view: {
    locale: "en",
    showBpmChanges: true,
    vuMeter: "normal",
    tempoSlider: false,
    tooltips: false,
    browseFontSize: BROWSE_SCALE_DEFAULT,
    browseBold: false,
    browseLineSpace: BROWSE_SCALE_DEFAULT,
    treeLineSpace: BROWSE_SCALE_DEFAULT,
    centerSelectedTrack: false,
    resetLinkColorsOnExit: true,
    browseIconSize: 16,
    keyDisplay: "classic",
    databaseKeyDisplay: false,
    keySort: "alphabetical",
    overviewWaveform: "half",
    explorer: true,
    previewCueMarkers: true,
    allTracks: true,
    playlistCounts: false,
    shortcuts: [],
    phraseFull: true,
    phraseLabels: true,
    vocalFull: true,
    trafficLight: "related3",
    waveformColor: "3band",
    hotCueColor: "colorful",
    beatCount: "position",
    waveformClick: true,
  },
  audio: {
    outputDevice: null,
    // The capture shows 96000 Hz and 512 samples [OBS]; the rate is what
    // that machine's device ran at, and 48000 is what most do.
    sampleRate: 48_000,
    bufferSize: 512,
    metronomeSound: 2,
    metronomeVolume: "large",
  },
  analysis: {
    mode: "rbxport",
    concurrentTracks: SLOTS,
    auto: false,
    firstBeatCue: false,
    bpmRange: "70-180",
    writeKeyTag: false,
    detectKey: true,
    stageOrder: [],
  },
  djSystem: {
    waveformColor: "3band",
    waveformPosition: "center",
    overviewWaveform: "half",
    keyDisplay: "classic",
    jogMode: "artwork",
    categories: null,
    sorts: null,
    subColumn: null,
    createDatabaseFolders: true,
    linkInterface: null,
    exportName: null,
    autoJoinLink: false,
    linkKeySort: "musical",
  },
  usbExport: { xdjR1Support: false, deleteUnlistedMusic: false, maximumCompatibility: false, conversionFormat: "wav", verifyAllFiles: false, hideItunes: false, importButtonCues: true, importButtonHistory: true, importButtonSettings: false, importButtonRatings: true },
  advanced: {
    itunesLibrary: "",
    relocateFolders: [],
    relocateMusic: true,
    relocateVideo: true,
    relocateDesktop: true,
    relocateUserFolders: false,
    myTagComments: false,
    protectLibrary: true,
    writeMetadataTags: false,
    doubleClickToEdit: false,
    duplicateTracks: "ask",
    deviceImportMissing: "ask",
    folderDropClash: "copy",
    syncType: "beat",
    syncDoubleHalf: true,
    smartCue: false,
    gateCue: false,
    quantizeBeat: "1/1",
    checkUpdates: true,
    updateFrequency: "start",
    updateChannel: "stable",
    recordHistory: true,
    playbackTime: PLAYBACK_TIME.default,
  },
  keyboard: {
    preset: "export",
    overrides: {},
  },
};

export type BrowserKeyDisplay = KeyDisplay | "database";

/** UTF-16 units in the LINK identity reply, excluding its NUL terminator. */
export const LINK_EXPORT_NAME_LIMIT = 127;

function storedExportName(value: unknown): string | null {
  if (typeof value !== "string") return null;
  let name = "";
  for (const character of value.split("\0", 1)[0] ?? "") {
    if (name.length + character.length > LINK_EXPORT_NAME_LIMIT) break;
    name += character;
  }
  return name.trim() ? name : null;
}

export function browserKeyDisplay(view: Pick<ViewPreferences, "keyDisplay" | "databaseKeyDisplay">): BrowserKeyDisplay {
  return view.databaseKeyDisplay ? "database" : view.keyDisplay;
}

/** Show the stored label or convert it to the selected notation. */
export function formatKey(key: string, display: BrowserKeyDisplay): string {
  if (display === "database" || key === "") return key;
  if (display === "classic") return fromCamelot(key) || key;
  // A key the wheel does not know — a blank, "Unknown", a typo — is shown as
  // it is rather than hidden.
  return toCamelot(key) || key;
}

/** The stored key changes that are chords: a key, and booleans for the rest. */
function chords(value: unknown): Record<string, KeyChord> {
  const out: Record<string, KeyChord> = {};
  if (typeof value !== "object" || value === null) return out;
  for (const [id, raw] of Object.entries(value)) {
    if (typeof raw !== "object" || raw === null) continue;
    const chord = raw as Partial<KeyChord>;
    if (typeof chord.key !== "string" || chord.key.length > 32) continue;
    const kept: KeyChord = { key: chord.key };
    if (chord.metaKey === true) kept.metaKey = true;
    if (chord.shiftKey === true) kept.shiftKey = true;
    if (chord.altKey === true) kept.altKey = true;
    out[id] = kept;
  }
  return out;
}

function bool(value: unknown, fallback: boolean): boolean {
  return typeof value === "boolean" ? value : fallback;
}

function oneOf<T extends string>(value: unknown, choices: readonly T[], fallback: T): T {
  return choices.includes(value as T) ? (value as T) : fallback;
}

function step(value: unknown, fallback: number): number {
  return typeof value === "number" && Number.isInteger(value) && value >= 0 && value < BROWSE_SCALE_STEPS
    ? value
    : fallback;
}

function strings(value: unknown): string[] {
  if (!Array.isArray(value)) return [];
  return value.filter((item): item is string => typeof item === "string" && item !== "");
}

/** The stored rows, only if every one is a row; anything else is the reference. */
function slots(value: unknown): MenuSlot[] | null {
  if (!Array.isArray(value) || value.length === 0) return null;
  const ok = value.every(
    (s: unknown) =>
      typeof s === "object" && s !== null &&
      typeof (s as MenuSlot).id === "number" && typeof (s as MenuSlot).menuItem === "number" &&
      typeof (s as MenuSlot).name === "string" && typeof (s as MenuSlot).seq === "number" &&
      typeof (s as MenuSlot).visible === "boolean",
  );
  return ok ? (value as MenuSlot[]) : null;
}

const KEY_DISPLAYS: readonly KeyDisplay[] = ["classic", "alphanumeric"];
const OVERVIEWS: readonly OverviewWaveform[] = ["half", "full"];
const WAVEFORM_COLORS: readonly WaveformColor[] = ["blue", "rgb", "3band"];
const POSITIONS: readonly WaveformPosition[] = ["center", "left"];
const SYNC_TYPES: readonly SyncType[] = ["beat", "bpm"];
const HOT_CUE_COLORS: readonly HotCueColor[] = ["cdj", "cold1", "cold2", "colorful"];
const BEAT_COUNTS: readonly BeatCount[] = ["position", "toMemoryBars", "toMemoryBeats"];
const METRONOME_SOUNDS: readonly MetronomeSound[] = [1, 2, 3];
const METRONOME_VOLUMES: readonly MetronomeVolume[] = ["small", "middle", "large"];

function oneOfNumber<T extends number>(value: unknown, choices: readonly T[], fallback: T): T {
  return choices.includes(value as T) ? (value as T) : fallback;
}
const REACHES: readonly TrafficLightReach[] = ["same", "related1", "related2", "related3"];

type Raw<T> = Partial<Record<keyof T, unknown>>;

function part<T>(value: unknown): Raw<T> {
  return typeof value === "object" && value !== null ? value : {};
}

/** Turns whatever was stored into a set the application can run on. */
export function sanitisePreferences(value: unknown): Preferences {
  const raw = part<Preferences>(value);
  const hasStoredSection = Object.values(raw).some(section =>
    typeof section === "object" && section !== null && !Array.isArray(section)
  );
  const view = part<ViewPreferences>(raw.view);
  const audio = part<AudioPreferences>(raw.audio);
  const analysis = part<AnalysisPreferences>(raw.analysis);
  const dj = part<DjSystemPreferences>(raw.djSystem);
  const advanced = part<AdvancedPreferences>(raw.advanced);
  const keyboard = part<KeyboardPreferences>(raw.keyboard);
  const usb = part<Preferences["usbExport"]>(raw.usbExport);
  const rekordbox = part<Preferences["rekordbox"]>(raw.rekordbox);
  const d = DEFAULT_PREFERENCES;
  return {
    rekordbox: {
      syncBrowseSettings: bool(rekordbox.syncBrowseSettings, true),
      syncColorSettings: bool(rekordbox.syncColorSettings, true),
    },
    usbExport: { xdjR1Support: bool(usb.xdjR1Support, false), deleteUnlistedMusic: bool(usb.deleteUnlistedMusic, false), maximumCompatibility: bool(usb.maximumCompatibility, false), conversionFormat: oneOf(usb.conversionFormat, ["wav", "aiff", "mp3"] as const, "wav"), verifyAllFiles: bool(usb.verifyAllFiles, false), hideItunes: bool(usb.hideItunes, false), importButtonCues: bool(usb.importButtonCues, true), importButtonHistory: bool(usb.importButtonHistory, true), importButtonSettings: bool(usb.importButtonSettings, false), importButtonRatings: bool(usb.importButtonRatings, true) },
    view: {
      locale: oneOf(view.locale, LOCALES, d.view.locale),
      showBpmChanges: bool(view.showBpmChanges, d.view.showBpmChanges),
      vuMeter: oneOf(view.vuMeter, ["normal", "fabulous"] as const, d.view.vuMeter),
      tempoSlider: bool(view.tempoSlider, d.view.tempoSlider),
      tooltips: bool(view.tooltips, d.view.tooltips),
      browseFontSize: step(view.browseFontSize, d.view.browseFontSize),
      browseBold: bool(view.browseBold, d.view.browseBold),
      browseLineSpace: step(view.browseLineSpace, d.view.browseLineSpace),
      // Stored before the tree had its own: one Line Space sized both.
      treeLineSpace: step(view.treeLineSpace, step(view.browseLineSpace, d.view.treeLineSpace)),
      centerSelectedTrack: bool(view.centerSelectedTrack, d.view.centerSelectedTrack),
      resetLinkColorsOnExit: bool(view.resetLinkColorsOnExit, d.view.resetLinkColorsOnExit),
      browseIconSize: BROWSE_ICON_SIZES.find((size) => size === view.browseIconSize)
        ?? LEGACY_BROWSE_ICON_SIZES[step(view.browseIconSize, -1)]
        ?? d.view.browseIconSize,
      keyDisplay: oneOf(view.keyDisplay, KEY_DISPLAYS, d.view.keyDisplay),
      databaseKeyDisplay: bool(view.databaseKeyDisplay, d.view.databaseKeyDisplay),
      keySort: oneOf(
        view.keySort,
        ["alphabetical", "musical"] as const,
        view.keyDisplay === "alphanumeric" ? "musical" : d.view.keySort,
      ),
      overviewWaveform: oneOf(view.overviewWaveform, OVERVIEWS, d.view.overviewWaveform),
      explorer: bool(view.explorer, d.view.explorer),
      previewCueMarkers: bool(view.previewCueMarkers, d.view.previewCueMarkers),
      allTracks: bool(view.allTracks, d.view.allTracks),
      playlistCounts: bool(view.playlistCounts, d.view.playlistCounts),
      shortcuts: strings(view.shortcuts),
      phraseFull: bool(view.phraseFull, d.view.phraseFull),
      phraseLabels: bool(view.phraseLabels, d.view.phraseLabels),
      vocalFull: bool(view.vocalFull, d.view.vocalFull),
      trafficLight: oneOf(view.trafficLight, REACHES, d.view.trafficLight),
      waveformColor: oneOf(view.waveformColor, WAVEFORM_COLORS, d.view.waveformColor),
      hotCueColor: oneOf(view.hotCueColor, HOT_CUE_COLORS, d.view.hotCueColor),
      beatCount: oneOf(view.beatCount, BEAT_COUNTS, d.view.beatCount),
      waveformClick: bool(view.waveformClick, d.view.waveformClick),
    },
    audio: {
      outputDevice: typeof audio.outputDevice === "string" && audio.outputDevice !== "" ? audio.outputDevice : null,
      sampleRate: oneOfNumber(audio.sampleRate, SAMPLE_RATES, d.audio.sampleRate),
      bufferSize: oneOfNumber(audio.bufferSize, BUFFER_SIZES, d.audio.bufferSize),
      metronomeSound: oneOfNumber(audio.metronomeSound, METRONOME_SOUNDS, d.audio.metronomeSound),
      metronomeVolume: oneOf(audio.metronomeVolume, METRONOME_VOLUMES, d.audio.metronomeVolume),
    },
    analysis: {
      mode: oneOf(analysis.mode, ["rekordbox", "rbxport"], d.analysis.mode),
      concurrentTracks: oneOfNumber(analysis.concurrentTracks, ANALYSIS_SLOTS, SLOTS),
      auto: bool(analysis.auto, d.analysis.auto),
      firstBeatCue: bool(analysis.firstBeatCue, d.analysis.firstBeatCue),
      bpmRange: oneOf(analysis.bpmRange, BPM_RANGES, d.analysis.bpmRange),
      writeKeyTag: bool(analysis.writeKeyTag, d.analysis.writeKeyTag),
      detectKey: bool(analysis.detectKey, d.analysis.detectKey),
      stageOrder: [...new Set(strings(analysis.stageOrder))],
    },
    djSystem: {
      waveformColor: oneOf(dj.waveformColor, WAVEFORM_COLORS, d.djSystem.waveformColor),
      waveformPosition: oneOf(dj.waveformPosition, POSITIONS, d.djSystem.waveformPosition),
      overviewWaveform: oneOf(dj.overviewWaveform, OVERVIEWS, d.djSystem.overviewWaveform),
      keyDisplay: oneOf(dj.keyDisplay, KEY_DISPLAYS, d.djSystem.keyDisplay),
      jogMode: oneOf(dj.jogMode, ["artwork", "custom"] as const, d.djSystem.jogMode),
      categories: slots(dj.categories),
      sorts: slots(dj.sorts),
      subColumn: typeof dj.subColumn === "number" && Number.isInteger(dj.subColumn)
        ? dj.subColumn
        : null,
      createDatabaseFolders: bool(dj.createDatabaseFolders, d.djSystem.createDatabaseFolders),
      autoJoinLink: bool(dj.autoJoinLink, d.djSystem.autoJoinLink),
      linkKeySort: oneOf(dj.linkKeySort, ["alphabetical", "musical"] as const, d.djSystem.linkKeySort),
      linkInterface: typeof dj.linkInterface === "string" && dj.linkInterface !== "" ? dj.linkInterface : null,
      exportName: storedExportName(dj.exportName),
    },
    advanced: {
      itunesLibrary: typeof advanced.itunesLibrary === "string" ? advanced.itunesLibrary.trim() : d.advanced.itunesLibrary,
      relocateFolders: [...new Set(strings(advanced.relocateFolders))],
      relocateMusic: bool(advanced.relocateMusic, d.advanced.relocateMusic),
      relocateVideo: bool(advanced.relocateVideo, d.advanced.relocateVideo),
      relocateDesktop: bool(advanced.relocateDesktop, d.advanced.relocateDesktop),
      // Folders saved before the box existed were being searched: keep them so.
      relocateUserFolders: bool(
        advanced.relocateUserFolders,
        strings(advanced.relocateFolders).length > 0 || d.advanced.relocateUserFolders,
      ),
      recordHistory: bool(advanced.recordHistory, d.advanced.recordHistory),
      // Out of range is the default, as rekordbox reads a stored value.
      playbackTime: typeof advanced.playbackTime === "number" && Number.isInteger(advanced.playbackTime) &&
        advanced.playbackTime >= PLAYBACK_TIME.min && advanced.playbackTime <= PLAYBACK_TIME.max
        ? advanced.playbackTime
        : d.advanced.playbackTime,
      // A stored object predates this switch when the key is absent. Preserve
      // that user's writable library; only a truly empty store gets defaults.
      protectLibrary: bool(advanced.protectLibrary, hasStoredSection ? false : d.advanced.protectLibrary),
      // Never inherited: anything but a stored `true` is off (#1238).
      writeMetadataTags: bool(advanced.writeMetadataTags, false),
      doubleClickToEdit: bool(advanced.doubleClickToEdit, d.advanced.doubleClickToEdit),
      myTagComments: bool(advanced.myTagComments, d.advanced.myTagComments),
      duplicateTracks: oneOf(advanced.duplicateTracks, DUPLICATE_TRACKS, d.advanced.duplicateTracks),
      deviceImportMissing: oneOf(advanced.deviceImportMissing, DEVICE_IMPORT_MISSING, d.advanced.deviceImportMissing),
      folderDropClash: oneOf(advanced.folderDropClash, FOLDER_DROP_CLASH, d.advanced.folderDropClash),
      syncType: oneOf(advanced.syncType, SYNC_TYPES, d.advanced.syncType),
      syncDoubleHalf: bool(advanced.syncDoubleHalf, d.advanced.syncDoubleHalf),
      smartCue: bool(advanced.smartCue, d.advanced.smartCue),
      gateCue: bool(advanced.gateCue, d.advanced.gateCue),
      quantizeBeat: oneOf(advanced.quantizeBeat, QUANTIZE_BEATS, d.advanced.quantizeBeat),
      checkUpdates: bool(advanced.checkUpdates, d.advanced.checkUpdates),
      updateFrequency: oneOf(advanced.updateFrequency, UPDATE_FREQUENCIES, d.advanced.updateFrequency),
      updateChannel: oneOf(advanced.updateChannel, UPDATE_CHANNELS, d.advanced.updateChannel),
    },
    keyboard: {
      preset: oneOf(keyboard.preset, KEY_PRESETS, d.keyboard.preset),
      overrides: chords(keyboard.overrides),
    },
  };
}

export const PREFERENCES_KEY = "rbl.preferences";
const KEY = PREFERENCES_KEY;

/** Reads the stored preferences, falling back to the defaults on anything odd. */
export function loadPreferences(): Preferences {
  const stored = storedPreferences();
  if (stored) return stored;
  const stageOrder = legacyAnalysisOrder();
  return stageOrder.length ? { ...DEFAULT_PREFERENCES, analysis: { ...DEFAULT_PREFERENCES.analysis, stageOrder } } : DEFAULT_PREFERENCES;
}

/**
 * The stored preferences, or `null` when nothing readable is stored.
 *
 * Main, Preferences and Sync Manager are separate windows over one store. A
 * change is applied to what is stored at that moment rather than to the
 * window's own copy, so a window that missed another's `storage` event
 * cannot write that window's choice back to what it was (#343).
 */
export function storedPreferences(): Preferences | null {
  try {
    const raw = localStorage.getItem(KEY);
    if (raw === null) return null;
    const parsed: unknown = JSON.parse(raw);
    const preferences = sanitisePreferences(parsed);
    if (!Array.isArray(part<AnalysisPreferences>(part<Preferences>(parsed).analysis).stageOrder)) {
      preferences.analysis.stageOrder = legacyAnalysisOrder();
    }
    return preferences;
  } catch {
    // A private window, cleared storage, or a browser that refuses it: the
    // caller's own set is a working window, so there is nothing to report.
    return null;
  }
}

export function savePreferences(preferences: Preferences): void {
  try {
    localStorage.setItem(KEY, JSON.stringify(preferences));
  } catch {
    // Not being able to remember a preference is not worth interrupting anyone.
  }
}
