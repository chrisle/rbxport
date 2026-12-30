import { formatShortDate, formatEpochDate } from "@/lib/format";
/**
 * In-browser stand-in for the Rust backend.
 *
 * Deliberately mirrors the real contract's *shape*: it owns the ordering, hands
 * out view handles, and only ever returns a window of rows. That way the UI is
 * written against the real constraints from day one, and `pnpm dev:mock` runs
 * the actual components with no Tauri, no database and no rekordbox.
 *
 * Its sort and search semantics are checked against the Rust view tests by a
 * parity test once `rbl-index` lands.
 */
import { TRACK_SEARCH_OPTIONS, type TrackSearchField } from "@/lib/search";
import theme from "@/styles/theme";
import { rowMemoryCueColours } from "@/lib/memoryCueColours";
import { shiftByGridBeats } from "@/lib/player";

import type {
  AppErrorDto, Backend, JogImageState, Backup, BackupProgress, BackupSizes, Cue, DeckEvent, Device, DeviceSettings, Edits, ExplorerRoot, ExportReport,
  DatabaseDrive, EditHistoryState, FilterValues, GridState, LibraryProblem, LibrarySummary, Limiter, LinkPeerSeen, LinkStatus, Permission, PermissionAccess, RelatedCriterion, RowDto, SortKey,
  SelectionDetails, SmartRule, StickDefaults, SyncPlaylist, SyncProgress, Tick, TrackDetails, TrackField,
  PreferencesRequest, RelocateProgress, RelocateReport, RelocateSearch, UpdateCheck, UpdateProgress, UpdateReady, ExportProgress,
  DeckId, DeviceTrackSource, TrackFilter, TreeNode, ViewHandle, ViewSpec, WaveformKind, LogLine, LogLevel,
} from "./types";
import { TREE_ROOT } from "./types";
import { createMockPathMappings } from "./mock-path-mappings";
import { gridSourceKey, applyEditFrom, validateEdit, isDynamicFrom, tempoX100, type EditableBeat } from "@/lib/gridEdit";
import { toCamelot } from "@/lib/camelot";
import { wholeBpm } from "@/lib/trackFilter";
import { STOCK_COLOR_NAMES } from "@/lib/colorNames";
import { MY_TAG_LIMIT, newMyTagName } from "@/lib/myTags";
import { referenceDeviceSettings } from "./mock-device-settings";
import { createMockDeviceLibraries, type MockImportEntry } from "./mock-device-library";

const ARTISTS = [
  "MORTEN", "ARTBAT", "Meduza", "Vintage Culture", "Tujamo", "UMEK", "Kryder", "Joel Corry",
  "Carl Bee", "Pretty Pink", "Dommo", "Eric Prydz", "Sarah de Warren", "Timmy Trumpet",
  "Oliver Heldens", "The Temper Trap", "Wh0", "Benny Benassi", "Hayla", "Anyma",
];
const TITLES = [
  "Take Me Home", "The Abyss", "Love To Give", "Your Eyes", "Love is Gonna Save Us",
  "Sweet Disposition", "Edge Of The World", "Another World", "Something In The Air",
  "Daydream", "Up To My Head", "Walking On A Dream", "Safe With Me", "Renegade Master",
  "Gravity", "Airplane Mode", "Wasted Time", "Brighter Days", "Angels", "Goddess",
];
const MIXES = ["(Extended Mix)", "(Original Mix)", "(Extended Remix)", "(Radio Edit)", "(Club Mix)"];
const KEYS = ["Am", "Bm", "Cm", "Dm", "Em", "Fm", "Gm", "Abm", "Bbm", "Dbm", "Ebm", "F#m", "D", "A", "E"];
const GENRES = ["House", "Tech House", "Melodic House", "Techno", "Trance", "Progressive House", ""];
const LABELS = ["Spinnin'", "Musical Freedom", "Defected", "Armada", "Toolroom", "Drumcode", ""];

/**
 * The two hot-cue sets the reference playlist carries, in the colours
 * rekordbox draws them — the default green on A–D, and the E–H set one DJ
 * tool writes in teal, orange, blue and yellow — plus the coloured A–D set,
 * so every measured colour is on screen somewhere.
 */
const CUE_SETS: readonly (readonly (readonly [string, number, string | null])[])[] = [
  [["A", 0.12, theme.color.cueHot.value], ["B", 0.34, theme.color.cueHot.value], ["C", 0.61, theme.color.cueHot.value], ["D", 0.83, theme.color.cueHot.value]],
  [["E", 0.12, theme.color.cueTeal.value], ["F", 0.29, theme.color.cueOrange.value], ["G", 0.46, theme.color.cueBlue.value], ["H", 0.70, theme.color.cueYellow.value]],
  [["A", 0.12, theme.color.cuePink.value], ["B", 0.26, theme.color.cueAqua.value], ["C", 0.61, theme.color.cueLime.value], ["D", 0.79, theme.color.cuePurple.value]],
];

/**
 * A cue added here has no colour of its own, as the writer stores it: a hot
 * cue's `ColorTableIndex` is 0, as on rekordbox's deck, so it is drawn in the
 * HOT CUE color default for its slot rather than green (issue #593).
 */
const NO_COLOUR = null;

/**
 * How long the mock pretends analysis takes.
 *
 * Long enough that a queue can be watched and stopped, short enough that a
 * suite of them is not slow.
 */
const ANALYSIS_MS = 120;
/** Between the steps of a waveform drawn for a deck: eight of them, slow enough to watch. */
const DRAW_STEP_MS = 150;

/** Deterministic PRNG so every run, test and screenshot sees identical data. */
function mulberry32(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/**
 * Each row's `ColorID`, 0 for none and 1 to 8 for the colour comments.
 *
 * Beside the rows rather than on them: the row DTO carries no colour yet, and
 * the filter bar needs one to filter by. Roughly one row in six is coloured,
 * so a ticked colour narrows the list visibly without emptying it.
 */
function makeColors(count: number): Uint8Array {
  const rnd = mulberry32(20260909);
  const out = new Uint8Array(count);
  for (let i = 0; i < count; i++) {
    out[i] = rnd() > 0.85 ? 1 + Math.floor(rnd() * 8) : 0;
  }
  return out;
}

/**
 * The filter bar's semantics, as `rbl-index` has them.
 *
 * Whole BPMs at ±0% match by rounded bucket; a tolerance widens each picked
 * BPM into a band, or with `All` picked, a band around the master player —
 * and with no master player the BPM column matches everything. The other
 * columns are sets, and every ticked column has to agree. A My Tag column
 * names a category by position and the tags picked in it: AND is a track
 * holding all of them, OR any. A name the category lacks is held by no track,
 * so it fails AND and is ignored by OR, as in `rbl-index`.
 */
function passesFilter(
  row: RowDto,
  color: number,
  filter: TrackFilter,
  held: readonly string[],
  categories: readonly { tags: readonly { id: string; name: string }[] }[],
): boolean {
  if (filter.bpm) {
    const { values, tolerancePct, masterBpmX100 } = filter.bpm;
    const within = (centre: number) =>
      Math.abs(row.bpmX100 - centre) <= Math.floor((centre * tolerancePct) / 100);
    if (values.length > 0) {
      const hit =
        tolerancePct === 0
          ? values.includes(wholeBpm(row.bpmX100))
          : values.some((v) => within(v * 100));
      if (!hit) return false;
    } else if (masterBpmX100 !== null && masterBpmX100 > 0 && !within(masterBpmX100)) {
      return false;
    }
  }
  if (filter.keys && !filter.keys.includes(row.key)) return false;
  if (filter.ratings && !filter.ratings.includes(row.rating)) return false;
  if (filter.colors && !filter.colors.includes(color)) return false;
  for (const pick of filter.tags ?? []) {
    if (pick.tags.length === 0) continue;
    const carries = (name: string) =>
      (categories[pick.category]?.tags ?? []).some((t) => t.name === name && held.includes(t.id));
    if (!(pick.any ? pick.tags.some(carries) : pick.tags.every(carries))) return false;
  }
  return true;
}

/** Camelot number then letter, unknown names last: the order the bar lists keys in. */
function keyOrder(key: string): [number, number, string] {
  const code = toCamelot(key);
  if (!code) return [99, 2, key.toLowerCase()];
  return [Number(code.slice(0, -1)), code.endsWith("A") ? 0 : 1, ""];
}

function makeRows(count: number): RowDto[] {
  const rnd = mulberry32(20260907);
  const rows: RowDto[] = Array.from({ length: count });
  for (let i = 0; i < count; i++) {
    const analysed = rnd() > 0.12 ? 1 : 0;
    const artist = ARTISTS[Math.floor(rnd() * ARTISTS.length)] ?? "";
    const key = analysed ? (KEYS[Math.floor(rnd() * KEYS.length)] ?? "") : "";
    const bpmX100 = analysed ? (120 + Math.floor(rnd() * 20)) * 100 : 0;
    const month = 1 + Math.floor(rnd() * 12);
    const day = 1 + Math.floor(rnd() * 28);
    // The draws stay in this order: the e2e suite picks rows by index and
    // relies on which of them the seed makes analysed.
    const title = `${TITLES[Math.floor(rnd() * TITLES.length)]} ${MIXES[Math.floor(rnd() * MIXES.length)]}`;
    const album = rnd() > 0.6 ? "Single" : "";
    const genre = GENRES[Math.floor(rnd() * GENRES.length)] ?? "";
    const label = LABELS[Math.floor(rnd() * LABELS.length)] ?? "";
    const comment = analysed && rnd() > 0.5 ? `${1 + Math.floor(rnd() * 12)}A - ${key.slice(0, 1)} - ${bpmX100 / 100}` : "";
    const durationSec = 180 + Math.floor(rnd() * 240);
    const rating = Math.floor(rnd() * 6);
    const dateAdded = `2026-0${1 + Math.floor(rnd() * 9)}-${String(day).padStart(2, "0")}`;
    const releaseDate = rnd() > 0.3 ? `2026-${String(month).padStart(2, "0")}-${String(day).padStart(2, "0")}` : "";
    const defaultCueColours = readFlagFromUrl("defaultCueColours");
    const cueSet = analysed ? (CUE_SETS[Math.floor(rnd() * CUE_SETS.length)] ?? []) : [];
    rows[i] = {
      id: String(100000 + i),
      trackNo: i + 1,
      title,
      artist,
      album,
      genre,
      label,
      comment,
      bpmX100,
      key,
      durationSec,
      rating,
      analysed,
      dateAdded,
      releaseDate,
      memoryCues: analysed ? [Math.round(durationSec * 1000 * 0.02)] : [],
      // `?defaultCueColours`: hot cues with no colour of their own, as
      // rekordbox leaves the ones it colours by HOT CUE color (#442).
      hotCues: cueSet.map(([letter, at, colour]) =>
        [letter, Math.round(durationSec * 1000 * at), defaultCueColours ? null : colour]),
      artworkHue: Math.floor(rnd() * 360),
      // The mock has no files to serve, so every row falls back to the tint.
      hasArtwork: false,
      fileName: `${String(i + 1).padStart(2, "0")} ${artist} - track.mp3`,
      extra: {
        size: 8_000_000 + i * 1000,
        discNo: 1,
        albumArtist: artist,
        trackNumber: i % 12 + 1,
        composer: artist,
        lyricist: "",
        fileType: 1,
        year: 2026,
        mixName: MIXES[i % MIXES.length] ?? "",
        remixer: "",
        originalArtist: artist,
        sampleRate: 44100,
        bitrate: 320,
        bitDepth: 16,
        location: `/Users/mock/Music/${artist}/${i + 1}.mp3`,
        dateCreated: dateAdded,
        // Seconds since the epoch, and null, as the backend sends for a
        // file whose file system records no creation time.
        fileCreated: i % 10 === 9 ? null : Date.UTC(2025, 0, 1) / 1000 + i * 86_400,
        publishTrackInfo: false,
        message: "",
        color: i % 9,
        djPlayCount: i % 7,
        myTag: i % 3 === 0 ? "Peak Time" : "",
        cloud: false,
      },
    };
  }
  return rows;
}

/**
 * A fake disk for the Explorer.
 *
 * The shape of the capture: the music and home folders, the system volume,
 * one stick. The music folder's Downloads holds twelve files, the first six
 * of them library rows — so a folder view shows both kinds — and Sets holds
 * three loose files. Everything else is folders, and a folder not listed here
 * has nothing under it, which is what the real backend answers for a folder
 * it cannot read.
 */
const EXPLORER_ROOTS: readonly ExplorerRoot[] = [
  { name: "Music", path: "/Users/mock/Music" },
  { name: "mock", path: "/Users/mock" },
  { name: "Macintosh HD", path: "/" },
  { name: "SD", path: "/Volumes/SD" },
];
const EXPLORER_CHILDREN: ReadonlyMap<string, readonly string[]> = new Map([
  ["/Users/mock/Music", ["Downloads", "Rekordbox", "Sets"]],
  ["/Users/mock", ["Desktop", "Documents", "Music"]],
  ["/", ["Applications", "Library", "System", "Users"]],
  ["/Users", ["mock", "Shared"]],
  ["/Volumes/SD", ["Contents", "PIONEER"]],
  ["/Volumes/SD/PIONEER", ["rekordbox", "USBANLZ"]],
  ["/Volumes/TEST", ["Music"]],
]);
/** Files per folder: a library row index, or a loose file's name. */
const EXPLORER_FILES: ReadonlyMap<string, readonly (number | string)[]> = new Map([
  ["/Users/mock/Music/Downloads", [0, 1, 2, 3, 4, 5, "Untitled Bounce 1.wav", "Untitled Bounce 2.wav", "demo_128.aiff", "live edit.mp3", "promo (radio).mp3", "voice memo.m4a"]],
  ["/Users/mock/Music/Sets", ["Set 2026-08-30.mp3", "Set 2026-09-04.mp3", "Warmup.flac"]],
  ["/Volumes/TEST/Music", ["loose.mp3"]],
]);

/** A row for a file the library does not hold: its name, and nothing else. */
function looseRow(folder: string, name: string, position: number): RowDto {
  return {
    id: `file:${folder}/${name}`,
    trackNo: position,
    title: name.replace(/\.[^.]+$/, ""),
    artist: "",
    album: "",
    genre: "",
    label: "",
    comment: "",
    bpmX100: 0,
    key: "",
    durationSec: 0,
    rating: 0,
    analysed: 0,
    dateAdded: "",
    releaseDate: "",
    hotCues: [],
    artworkHue: 0,
    hasArtwork: false,
    fileName: name,
  };
}

const FOLDERS = ["CURRENT", "USB", "DOWNLOADS"];
const PLAYLISTS = [
  "Melodic Vox", "Hardstyle", "Drum and Bass", "Eurodance", "Latin", "Main", "Main: Vocal",
  "Melodic Techno", "Techno", "Trance", "Groovy", "Fun House", "House", "Tech House",
  "Special", "HOUSE CLASSIC", "TRIODE",
];

/** How many tracks a mock playlist holds, from its id, so every path agrees. */
function mockPlaylistSize(id: string): number {
  const seed = [...id].reduce((a, c) => a + c.charCodeAt(0), 0);
  return 14 + (seed % 30);
}

type PlaylistFixture = "default" | "empty" | "cueOnly";

function makeTree(playlistFixture: PlaylistFixture): TreeNode[] {
  const nodes: TreeNode[] = [
    { id: "all", name: "All Tracks", kind: "allTracks", depth: 0 },
    { id: "playlists", name: "Playlists", kind: "collection", depth: 0, expanded: true },
  ];
  if (playlistFixture === "cueOnly") {
    nodes.push({ id: "cue", name: "CUE", kind: "playlist", depth: 1, childCount: mockPlaylistSize("cue") });
  } else if (playlistFixture === "default") {
    let n = 0;
    for (const [fi, folder] of FOLDERS.entries()) {
      nodes.push({ id: `folder-${fi}`, name: folder, kind: "folder", depth: 1, expanded: fi < 2 });
      if (fi >= 2) continue;
      const take = fi === 0 ? 3 : PLAYLISTS.length - 3;
      for (let i = 0; i < take; i++) {
        const name = PLAYLISTS[n++ % PLAYLISTS.length] ?? "";
        const id = `pl-${fi}-${i}`;
        // The count the real tree carries, from the same seed `openView` uses.
        nodes.push({ id, name, kind: "playlist", depth: 2, childCount: mockPlaylistSize(id) });
      }
      // One intelligent playlist in the first folder, as a library with rules
      // shows: no count, since a rule's count is only known once it is opened.
      if (fi === 0) {
        nodes.push({ id: "smart-0", name: "Fresh 128s", kind: "smartPlaylist", depth: 2 });
      }
    }
  }
  // Histories, filed as rekordbox files them: a folder per year, one per month
  // inside it under the month's name, and the sessions under that. The year
  // open and the month closed, as the shell sends them.
  nodes.push({ id: "histories", name: "Histories", kind: "histories", depth: 0, expanded: true });
  nodes.push({ id: "hist-2026", name: "2026", kind: "history", depth: 1, expanded: true });
  nodes.push({ id: "hist-202609", name: "September", kind: "history", depth: 2, expanded: false });
  for (const day of ["2026-09-04", "2026-08-30", "2026-08-23"]) {
    nodes.push({ id: `hist-${day}`, name: `LINK HISTORY ${day}`, kind: "history", depth: 3 });
  }
  return nodes;
}

/** The iTunes column's library, wherever the mock is asked to read it. */
const MOCK_ITUNES_TREE: TreeNode[] = [
  { id: "itunes:0", name: "Chill", kind: "folder", depth: 1 },
  { id: "itunes:1", name: "Airplane x Coding", kind: "playlist", depth: 2 },
  { id: "itunes:2", name: "SHOWS", kind: "folder", depth: 1 },
  { id: "itunes:3", name: "Green Day Essentials", kind: "playlist", depth: 2 },
  { id: "itunes:4", name: "The Police Essentials", kind: "playlist", depth: 1 },
];

const collator = new Intl.Collator("en", { sensitivity: "base", numeric: true });

/** A detail field as a number, 0 when the row does not carry it. */
function extraNumber(row: RowDto, field: string): number {
  const value = row.extra?.[field];
  return typeof value === "number" ? value : 0;
}

/** A detail field as text, empty when the row does not carry it. */
function extraText(row: RowDto, field: string): string {
  const value = row.extra?.[field];
  return typeof value === "string" ? value : "";
}

function compare(a: RowDto, b: RowDto, col: SortKey): number {
  switch (col) {
    case "keyCamelot": {
      // Round the wheel, unknown keys last, as the index ranks them.
      const rank = (key: string) => {
        const code = toCamelot(key);
        if (code === "") return Number.MAX_SAFE_INTEGER;
        return Number(code.slice(0, -1)) * 2 + (code.endsWith("B") ? 1 : 0);
      };
      return rank(a.key) - rank(b.key) || collator.compare(a.key, b.key);
    }
    case "trackNo": return a.trackNo - b.trackNo;
    case "bpm": return a.bpmX100 - b.bpmX100;
    case "duration": return a.durationSec - b.durationSec;
    case "rating": return a.rating - b.rating;
    case "djPlayCount": case "size": case "year": case "sampleRate": case "bitrate": case "color":
    case "discNo": case "trackNumber": case "fileType": case "bitDepth": case "fileCreated":
      return extraNumber(a, col) - extraNumber(b, col);
    // Ticked first, as rekordbox's `comparePublic` orders the box.
    case "publishTrackInfo": return Number(b.extra?.publishTrackInfo === true) - Number(a.extra?.publishTrackInfo === true);
    case "fileName": return collator.compare(a.fileName ?? "", b.fileName ?? "");
    case "location": case "composer": case "albumArtist": case "remixer": case "originalArtist":
    case "mixName": case "lyricist": case "message": case "dateCreated":
      return collator.compare(extraText(a, col), extraText(b, col));
    case "title": return collator.compare(a.title, b.title);
    case "artist": return collator.compare(a.artist, b.artist);
    case "album": return collator.compare(a.album, b.album);
    case "genre": return collator.compare(a.genre, b.genre);
    case "label": return collator.compare(a.label, b.label);
    case "comment": return collator.compare(a.comment, b.comment);
    case "key": return collator.compare(a.key, b.key);
    case "dateAdded": return collator.compare(a.dateAdded, b.dateAdded);
    case "releaseDate": return collator.compare(a.releaseDate, b.releaseDate);
  }
}

/** Matches the folding the Rust index uses: lowercase, accents stripped. */
export function fold(s: string): string {
  return s.normalize("NFKD").replace(/[̀-ͯ]/g, "").toLowerCase();
}

export interface MockOptions {
  trackCount?: number;
  /** The playlist-tree fixture used by focused browser tests. */
  playlistFixture?: PlaylistFixture;
  /** Simulated IPC latency in ms; 0 keeps tests fast. */
  latencyMs?: number;
  /**
   * Whether the library reports itself writable. Off by default — the mock
   * stands in for a library rekordbox is holding, which is what the menus
   * and the deck's editing controls are tested against — and `?writable=1`
   * turns it on for the tests that exercise an edit.
   */
  writable?: boolean;
  /**
   * Every how-manyth track's file is gone, from `?missing=N`, starting with
   * the second: the Collection's `[!]` and the Missing File Manager need some.
   * Unset, nothing is missing, as the rest of the suite expects.
   */
  missingEvery?: number;
}

export function createMockBackend(options: MockOptions = {}): Backend {
  const trackCount = options.trackCount ?? readCountFromUrl() ?? 2000;
  const latency = options.latencyMs ?? readLatencyFromUrl() ?? 0;
  // What the Log window reads in a browser: a start-up line, then whatever
  // the status bar said.
  const mockLog: LogLine[] = [];
  let mockLogNext = 1;
  const mockLogLine = (level: LogLevel, target: string, message: string) => {
    mockLog.push({ seq: mockLogNext++, timeMs: Date.now(), level, target, message });
  };
  mockLogLine("debug", "rbxport_lib::logging", "logging to the browser preview");
  const playlistFixture = options.playlistFixture ?? readPlaylistFixtureFromUrl();
  const all = makeRows(trackCount);
  /** Copies a Merge took out of the collection. */
  const mergedAway = new Set<string>();
  // A disposable browser fixture for external file drops. It is opt-in and
  // survives a page reload so the collection view can verify the import.
  const dropFixture = readFlagFromUrl("dropFixture");
  const dropFixtureKey = "rbxport.mock.collectionDrop";
  const droppedPaths: string[] = dropFixture
    ? JSON.parse(localStorage.getItem(dropFixtureKey) ?? "[]") as string[]
    : [];
  if (dropFixture) {
    for (const path of droppedPaths) {
      const row = { ...makeRows(1)[0]!, id: `drop-${all.length}`, title: path.split(/[\\/]/).pop()!.replace(/\.[^.]+$/, ""),
        fileName: path.split(/[\\/]/).pop()!, trackNo: all.length + 1,
        extra: { ...makeRows(1)[0]!.extra, location: path } };
      all.push(row);
    }
  }
  // Hold a scan independently of the current filesystem. A remount or a
  // second lost file must never silently change Select All or a later page.
  let missingScan: { rows: RowDto[]; owner: string; snapshot: string } | undefined;
  let scanNumber = 0;
  const isFileMissing = (row: RowDto) => (fileMissing.get(row.id) ?? row.missing) === true;
  const checkedScan = (snapshot?: string) => {
    if (!missingScan || missingScan.owner !== playlistContext || snapshot !== missingScan.snapshot) {
      throw new Error("The missing file list has changed. Open it again.");
    }
    return missingScan;
  };
  const missingChosen = (tracks: readonly string[] | null, snapshot?: string): RowDto[] => {
    const scan = tracks === null || snapshot !== undefined ? checkedScan(snapshot) : undefined;
    const frozen = scan && new Map(scan.rows.map((row) => [row.id, row.extra?.location]));
    const current = new Map(all.map((row) => [row.id, row]));
    const chosen: RowDto[] = [];
    for (const id of new Set(tracks ?? scan?.rows.map((row) => row.id))) {
      const row = current.get(id);
      if (row && isFileMissing(row) && (!frozen || (frozen.has(id) && frozen.get(id) === row.extra?.location))) {
        chosen.push(row);
      }
    }
    return chosen;
  };
  const missingEvery = options.missingEvery ?? readMissingFromUrl();
  if (missingEvery !== null) {
    for (let i = 1; i < all.length; i += missingEvery) {
      const row = all[i];
      if (row) row.missing = true;
    }
  }
  // The browser fixture's current file state can change while a fetched row
  // still carries its old missing flag, as when an audio drive reconnects.
  const fileMissing = new Map<string, boolean>();
  const heldFileChecks = new Set<string>();
  const pendingFileChecks = new Map<string, Array<() => void>>();
  let completedFileChecks = 0;
  if (typeof window !== "undefined") {
    const hooks = window as unknown as {
      __setFileMissing: (id: string, missing: boolean) => void;
      __holdFileCheck: (id: string) => void;
      __releaseFileCheck: (id: string) => void;
      __pendingFileChecks: (id: string) => number;
      __completedFileChecks: () => number;
    };
    hooks.__setFileMissing = (id, missing) => { fileMissing.set(id, missing); };
    hooks.__holdFileCheck = (id) => { heldFileChecks.add(id); };
    hooks.__releaseFileCheck = (id) => {
      heldFileChecks.delete(id);
      for (const release of pendingFileChecks.get(id) ?? []) release();
      pendingFileChecks.delete(id);
    };
    hooks.__pendingFileChecks = (id) => pendingFileChecks.get(id)?.length ?? 0;
    hooks.__completedFileChecks = () => completedFileChecks;
  }
  const colors = makeColors(trackCount);
  const rowPositions = new Map(all.map((row, index) => [row.id, index]));
  // What the row DTO does not carry, made up per track and edited in place.
  const details = new Map<string, TrackDetails>();


  /** The rows a source and query leave, before sorting and before the filter. */
  // The mock owns the tree and the playlists' contents the same way Rust
  // does, so the edit flows can be driven end to end in `pnpm dev:mock` and
  // in Playwright without a database.
  let generation = 1;
  /**
   * What a playlist holds once anything has been done to it, as track ids in
   * playing order. A playlist nobody has touched is not here and shows its
   * seeded slice; one made here starts empty, as a new one does.
   */
  const membership = new Map<string, string[]>();
  /** The Tag List's track ids, in its order. */
  const tagList: string[] = [];
  /** Intelligent playlists' rules, by id. */
  const smartRules = new Map<string, SmartRule>();
  let nextId = 1;
  const indexOfId = new Map(all.map((row, i) => [row.id, i] as const));

  /** The deterministic slice a list shows before it is edited. */
  const seededMembers = (id: string): number[] => {
    const seed = [...id].reduce((a, c) => a + c.charCodeAt(0), 0);
    const size = 14 + (seed % 30);
    return Array.from({ length: size }, (_, i) => (seed * 37 + i * 101) % trackCount);
  };
  /** A playlist's tracks as ids, seeding the membership on first edit. */
  const membersOf = (playlist: string): string[] => {
    const held = membership.get(playlist);
    if (held) return held;
    const seeded = seededMembers(playlist).map((i) => all[i]?.id ?? "");
    membership.set(playlist, seeded);
    return seeded;
  };
  /** The count the tree and the export report carry. */
  const playlistSize = (id: string): number =>
    membership.get(id)?.length ?? mockPlaylistSize(id);

  /**
   * Related Tracks, as the index picks them: within five percent of the
   * track's BPM or of half or double it, and in its key or one beside it on
   * the wheel, the same
   * genre added in the last thirty days, or the same artist. The track
   * itself is left out. No track, no rows.
   */
  const relatedTo = (trackId: string, criterion: RelatedCriterion): number[] => {
    const at = indexOfId.get(trackId);
    const track = at === undefined ? undefined : all[at];
    if (!track) return [];
    const rank = (key: string) => {
      const code = toCamelot(key);
      return code === "" ? -1 : (Number(code.slice(0, -1)) - 1) * 2 + (code.endsWith("B") ? 1 : 0);
    };
    const together = (a: number, b: number) =>
      a >= 0 && b >= 0 && (a === b || (a ^ 1) === b || ((a & 1) === (b & 1) && ((a + 2) % 24 === b || (b + 2) % 24 === a)));
    // rekordbox's window: 5% either side, ends rounded ties to even, at the
    // track's tempo, half it and double it.
    const roundEven = (x: number) => {
      const r = Math.round(x);
      return Math.abs(x % 1) === 0.5 && r % 2 !== 0 ? r - 1 : r;
    };
    const within = (centre: number, bpm: number) =>
      bpm >= roundEven(Math.max(centre * (1 - 0.05), 0)) && bpm <= roundEven(centre * (0.05 + 1));
    const bpmMatches = (centre: number, bpm: number) =>
      within(centre, bpm) || within(roundEven(centre * 0.5), bpm) || within(centre * 2, bpm);
    const since = Date.parse("2026-09-18") - 30 * 86_400_000;
    return all.flatMap((row, i) => {
      if (i === at) return [];
      switch (criterion) {
        case "bpmKey": {
          if (track.bpmX100 === 0 && rank(track.key) < 0) return [];
          if (track.bpmX100 !== 0 && !bpmMatches(track.bpmX100, row.bpmX100)) return [];
          if (rank(track.key) >= 0 && !together(rank(track.key), rank(row.key))) return [];
          return [i];
        }
        case "genreRecent":
          return track.genre !== "" && row.genre === track.genre && Date.parse(row.dateAdded) >= since ? [i] : [];
        case "artist":
          return track.artist !== "" && row.artist === track.artist ? [i] : [];
        // The mock keeps no play history, so its suggestions are the BPM
        // and key matches, as the real backend's are without one.
        case "suggestion": {
          if (track.bpmX100 === 0 && rank(track.key) < 0) return [];
          if (track.bpmX100 !== 0 && !bpmMatches(track.bpmX100, row.bpmX100)) return [];
          if (rank(track.key) >= 0 && !together(rank(track.key), rank(row.key))) return [];
          return [i];
        }
        default:
          return [];
      }
    });
  };
  const candidatesFor = (spec: ViewSpec): number[] => {
    let candidates: number[];
    if (spec.source.kind === "playlist") {
      const held = membership.get(spec.source.id);
      candidates = held
        ? held.map((id) => indexOfId.get(id)).filter((i): i is number => i !== undefined)
        : seededMembers(spec.source.id);
    } else if (spec.source.kind === "playlistFolder") {
      const folderId = spec.source.id;
      const at = tree.findIndex((node) => node.id === folderId && node.kind === "folder");
      const depth = tree[at]?.depth ?? 0;
      const seen = new Set<number>();
      candidates = [];
      for (let i = at + 1; at >= 0 && i < tree.length && (tree[i]?.depth ?? 0) > depth; i += 1) {
        const node = tree[i];
        if (node?.kind !== "playlist" && node?.kind !== "smartPlaylist") continue;
        for (const id of membersOf(node.id)) {
          const row = indexOfId.get(id);
          if (row !== undefined && !seen.has(row)) {
            seen.add(row);
            candidates.push(row);
          }
        }
      }
    } else if (spec.source.kind === "history") {
      candidates = membersOf(spec.source.id).map((id) => indexOfId.get(id)).filter((i): i is number => i !== undefined);
    } else if (spec.source.kind === "tagList") {
      candidates = tagList.map((id) => indexOfId.get(id)).filter((i): i is number => i !== undefined);
    } else if (spec.source.kind === "related") {
      candidates = relatedTo(spec.source.track, spec.source.criterion);
    } else {
      candidates = Array.from({ length: all.length }, (_, i) => i);
    }
    const q = fold(spec.query.trim());
    if (q) candidates = candidates.filter((i) => all[i] && matchesSearch(all[i], q, spec.searchField ?? "all"));
    return candidates;
  };
  const tree = makeTree(playlistFixture);
  type MockEdit = {
    label: string; undo: () => void; redo: () => void;
    /** An Add Tracks to Playlist still open to its next slice (#499). */
    transaction?: string | undefined; playlist?: string; after?: string[];
  };
  const editUndo: MockEdit[] = [];
  const editRedo: MockEdit[] = [];

  const views = new Map<number, { order: Uint32Array; trackNos?: Uint32Array; gen: number }>();
  // A folder's rows, held whole: a folder is a few files here and a few
  // thousand at most on a disk, which is why the real backend keeps the list
  // and pages it out rather than sending it.
  const folderViews = new Map<number, RowDto[]>();
  let nextViewId = 1;

  const listeners = new Set<(generation: number) => void>();
  const historyListeners = new Set<(history: EditHistoryState) => void>();
  const tagListListeners = new Set<() => void>();
  // Played marks (#540): the deck's recorded plays, and `?played=` as the
  // tracks a player added to history over LINK, shown while LINK is on.
  const deckPlayed = new Set<string>();
  const linkPlayed = new Set<string>(readPlayedFromUrl());
  const playedListeners = new Set<() => void>();
  const playedChanged = () => {
    for (const listener of playedListeners) listener();
  };

  const historyState = (): EditHistoryState => ({
    generation,
    canUndo: editUndo.length > 0,
    canRedo: editRedo.length > 0,
    undoLabel: editUndo.at(-1)?.label ?? null,
    redoLabel: editRedo.at(-1)?.label ?? null,
  });
  const announceHistory = () => {
    const state = historyState();
    for (const listener of historyListeners) listener(state);
    return state;
  };

  /**
   * Every edit bumps the generation and tells anyone listening, exactly as a
   * real write does — the backend reloads and emits `library:changed`.
   */
  const bump = (clearEditRedo = true): Promise<number> => {
    if (clearEditRedo) editRedo.length = 0;
    generation += 1;
    // The counts the tree shows follow the edit, as the re-read tree does.
    for (const node of tree) {
      if (node.kind === "playlist") node.childCount = playlistSize(node.id);
    }
    for (const listener of listeners) listener(generation);
    if (clearEditRedo) announceHistory();
    return wait(generation);
  };

  /**
   * A Tag List edit, as the real backend answers one: the generation stays,
   * so the lists on screen keep their pages, and only the Tag List is told.
   */
  const tagListChanged = (): Promise<number> => {
    editRedo.length = 0;
    for (const listener of tagListListeners) listener();
    announceHistory();
    return wait(generation);
  };

  /**
   * Remove from Tag List or Clear Tag List (#508): keeps the tracks `keep`
   * passes, and records one entry whose Undo puts the list back as it was,
   * refused, as the real backend refuses it, once the list changed since.
   */
  const recordTagListRemoval = (label: string, keep: (track: string) => boolean): Promise<number> => {
    const before = [...tagList];
    const after = before.filter(keep);
    if (after.length === before.length) return wait(generation);
    const setFrom = (expected: readonly string[], next: readonly string[]) => {
      if (tagList.length !== expected.length || tagList.some((track, i) => track !== expected[i])) {
        throw new Error("the Tag List has changed since");
      }
      tagList.splice(0, tagList.length, ...next);
      for (const listener of tagListListeners) listener();
    };
    tagList.splice(0, tagList.length, ...after);
    editUndo.push({ label, undo: () => setFrom(after, before), redo: () => setFrom(before, after) });
    if (editUndo.length > 50) editUndo.shift();
    return tagListChanged();
  };

  // The library's My Tags. Edited in place by Adding My Tag, a rename and a
  // delete, as the real backend's table is.
  // The library's colour names, `djmdColor.Commnt` by id: stock until
  // renamed.
  const colorNames: string[] = [...STOCK_COLOR_NAMES];
  const libraryColors = () => colorNames.map((name, i) => ({ id: i + 1, name }));
  const myTagCategories: { id: string; name: string; tags: { id: string; name: string }[] }[] = [
    { id: "3", name: "Situation", tags: [{ id: "4294967295", name: "Peak" }, { id: "102", name: "Warm-up" }] },
    { id: "2", name: "Components", tags: [{ id: "103", name: "Synth" }, { id: "104", name: "Vocal" }] },
  ];
  let nextMyTag = 104;

  /**
   * An add's or a reorder's Undo or Redo (#499): refused, as the real
   * backend refuses it, unless the playlist holds exactly `expected`.
   */
  const setMembersFrom = (playlist: string, expected: readonly string[], next: readonly string[]) => {
    const now = membersOf(playlist);
    if (now.length !== expected.length || now.some((track, i) => track !== expected[i])) {
      throw new Error("the playlist's tracks have changed since");
    }
    membership.set(playlist, [...next]);
  };

  const recordEdit = async (edit: MockEdit): Promise<EditHistoryState> => {
    await bump(false);
    editUndo.push(edit);
    if (editUndo.length > 50) editUndo.shift();
    editRedo.length = 0;
    return announceHistory();
  };

  /**
   * One edit over several tracks, recorded as one step of history the way
   * the real backend records a multiple selection's edit.
   */
  const recordTrackEdits = (
    tracks: readonly string[],
    one: (track: string) => { undo: () => void; redo: () => void },
  ): Promise<EditHistoryState> => {
    const steps = tracks.map(one);
    return recordEdit({
      label: "Track Edit",
      undo: () => { for (const step of [...steps].reverse()) step.undo(); },
      redo: () => { for (const step of steps) step.redo(); },
    });
  };

  /**
   * One Relocate, Relocate by location or Auto Relocate run (#502): its
   * tracks stop being missing, and one "Relocate" entry puts them all back
   * (missing again) or forward, as the real backend records the run.
   */
  const recordRelocation = (rows: readonly RowDto[]): Promise<EditHistoryState> => {
    const relink = (missing: boolean) => {
      for (const row of rows) {
        fileMissing.delete(row.id);
        if (missing) row.missing = true;
        else delete row.missing;
      }
    };
    relink(false);
    return recordEdit({ label: "Relocate", undo: () => relink(true), redo: () => relink(false) });
  };

  const result = (over: Partial<RelocateReport>): RelocateReport => ({
    relocated: 0, unresolved: 0, inCollection: [], inCollectionTotal: 0,
    cancelled: false, unsearched: 0, inaccessible: 0, unsupported: [], googleDriveNotice: false, ...over,
  });
  const relocateListeners = new Set<(p: RelocateProgress) => void>();
  const pendingSearches = new Map<string, () => void>();
  let searchSequence = 0;
  const searchBatch = async (targets: string[] | null, snapshot: string | undefined, path: string,
    matches: (at: number) => boolean): Promise<RelocateReport> => {
    const rows = missingChosen(targets, snapshot);
    const page = window as unknown as { __relocateHeld?: boolean; __releaseRelocate?: () => void };
    const id = String(++searchSequence);
    const done = Math.min(1, rows.length);
    for (const listener of relocateListeners) listener({ id, path, done, total: rows.length, saving: false });
    let cancelled = false;
    if (page.__relocateHeld === true) {
      await new Promise<void>(resolve => {
        pendingSearches.set(id, () => { cancelled = true; resolve(); });
        page.__releaseRelocate = resolve;
      });
      pendingSearches.delete(id);
      delete page.__releaseRelocate;
    }
    const examined = cancelled ? rows.slice(0, done) : rows;
    const found = missingChosen(examined.filter((_, at) => matches(at)).map(row => row.id), snapshot);
    if (found.length) await recordRelocation(found);
    return result({ relocated: found.length, cancelled, unsearched: rows.length - examined.length,
      unresolved: examined.length - found.length });
  };

  const setHasArtwork = (track: string, value: boolean) => {
    const row = all.find((r) => r.id === track);
    const before = row?.hasArtwork ?? false;
    const apply = (has: boolean) => {
      if (row) row.hasArtwork = has;
      const detail = details.get(track);
      if (detail) detail.hasArtwork = has;
    };
    apply(value);
    return { undo: () => apply(before), redo: () => apply(value) };
  };

  const findNode = (id: string) => tree.find((n) => n.id === id);
  const treeSnapshot = () => tree.map((node) => ({ ...node }));
  const restoreTree = (snapshot: readonly TreeNode[]) => {
    tree.splice(0, tree.length, ...snapshot.map((node) => ({ ...node })));
  };
  const membershipSnapshot = () => new Map([...membership].map(([id, tracks]) => [id, [...tracks]]));
  const restoreMembership = (snapshot: ReadonlyMap<string, readonly string[]>) => {
    membership.clear();
    for (const [id, tracks] of snapshot) membership.set(id, [...tracks]);
  };

  /**
   * Puts a new node where the re-read tree would show it: last under its
   * parent, or last among the top-level playlists — before the Histories,
   * whose collapsed heading would otherwise hide anything appended after it.
   */
  const insertUnder = (parent: string, node: TreeNode, index?: number) => {
    let at: number;
    const before = index === undefined ? undefined : childrenOf(parent)[index];
    if (before !== undefined) {
      at = tree.findIndex((n) => n.id === before.id);
    } else if (parent === TREE_ROOT) {
      at = tree.findIndex((n) => n.depth === 0 && n.id !== "all" && n.id !== "playlists");
    } else {
      const start = tree.findIndex((n) => n.id === parent);
      const depth = tree[start]?.depth ?? 0;
      at = start + 1;
      while (at < tree.length && (tree[at]?.depth ?? 0) > depth) at += 1;
    }
    tree.splice(at < 0 ? tree.length : at, 0, node);
  };

  /**
   * A parent's children, as the flat tree encodes them.
   *
   * There is no parent field here: depth and array order are the structure, so
   * a child is a node one level down before the run returns to the parent's
   * own level.
   */
  const childrenOf = (parent: string): TreeNode[] => {
    const start = parent === TREE_ROOT ? -1 : tree.findIndex((n) => n.id === parent);
    if (parent !== TREE_ROOT && start < 0) return [];
    const depth = parent === TREE_ROOT ? 0 : (tree[start]?.depth ?? 0);
    const out: TreeNode[] = [];
    for (let i = start + 1; i < tree.length; i += 1) {
      const node = tree[i];
      if (!node) continue;
      if (parent !== TREE_ROOT && node.depth <= depth) break;
      if (node.depth === depth + 1) out.push(node);
    }
    return out;
  };

  /** How many nodes a node spans: itself and everything under it. */
  const subtreeLength = (at: number): number => {
    const depth = tree[at]?.depth ?? 0;
    let end = at + 1;
    while (end < tree.length && (tree[end]?.depth ?? 0) > depth) end += 1;
    return end - at;
  };

  /**
   * Whether the library has "finished loading".
   *
   * The mock answers instantly, which is exactly why the real app could sit on
   * "Loading…" forever without a test noticing: the backend loads on its own
   * thread and the first request can arrive before there is anything to answer
   * with. `?slow` holds the library back until `window.__libraryReady()` is
   * called, so that race can be driven deliberately.
   */
  /**
   * `?nolibrary` is a machine with no rekordbox library at all: nothing loads
   * until `createLibrary`, and `libraryProblem` says so.
   * `?libraryunavailable` is rekordbox set to a library on a drive that is
   * not connected; `useDefaultLibrary` then leaves the default folder, which
   * is empty, to be made. `?drivelibrary` puts a library on a connected
   * drive for Database management to list.
   */
  const defaultMasterDb = "/Users/you/Library/Pioneer/rekordbox/master.db";
  const databaseDrives: DatabaseDrive[] = [
    { name: "Macintosh HD", masterDb: defaultMasterDb, current: true },
    ...(readFlagFromUrl("drivelibrary")
      ? [{ name: "DJ SSD", masterDb: "/Volumes/DJ SSD/PIONEER/Master/master.db", current: false }]
      : []),
  ];
  let playlistContext = "mock-master-0";
  let playlistSession = 0;
  let problem: LibraryProblem | null = readFlagFromUrl("libraryunavailable")
    ? { kind: "unavailable", masterDb: "/Volumes/DJ SSD/PIONEER/Master/master.db", defaultMasterDb }
    : readFlagFromUrl("nolibrary")
      ? { kind: "missing", masterDb: defaultMasterDb }
      : null;
  let ready =
    problem === null && (typeof location === "undefined" || !new URLSearchParams(location.search).has("slow"));
  const readyListeners = new Set<() => void>();
  const problemListeners = new Set<(problem: LibraryProblem) => void>();
  /** The library is there now: the window loads it like any other start. */
  const libraryFound = () => {
    problem = null;
    ready = true;
    for (const listener of readyListeners) listener();
  };
  if (typeof window !== "undefined") {
    (window as unknown as { __libraryReady: () => void }).__libraryReady = () => {
      ready = true;
      for (const listener of readyListeners) listener();
    };
  }

  /** What the backend says before the library is up. */
  const notReady = () =>
    Promise.reject(new Error("The library has not finished loading yet."));

  // A browser cannot see a real volume, so the mock carries one. It is
  // mutable: exporting to it changes what a later `listDevices` reports, which
  // is what makes the difference between a first export and a sync visible.
  const devices: Device[] = [
    {
      name: "DJ STICK",
      path: "/Volumes/DJ STICK",
      totalBytes: 32 * 1024 ** 3,
      freeBytes: 24 * 1024 ** 3,
      removable: true,
      volumeId: "dev:1",
      export: null,
    },
    // A stick rekordbox wrote, as the device tabs' captures show one: the
    // real TEST stick's sizes and contents, so the panel can be checked
    // against them.
    {
      name: "TEST",
      path: "/Volumes/TEST",
      totalBytes: 1_535_800_000_000,
      freeBytes: 216_800_000_000,
      removable: true,
      volumeId: "dev:2",
      export: { tracks: 77, playlists: 3, ours: false, written: "" },
    },
  ];

  // What each stick's own libraries hold, for the Devices tree.
  const stickLibraries = createMockDeviceLibraries();

  // What each stick's tabs hold. DJ STICK starts empty and gains a library
  // when something is exported to it; TEST carries the rows read off the
  // real stick.
  const jogImages = new Map<string, JogImageState>();
  const jogPreview = "data:image/svg+xml," + encodeURIComponent('<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><rect width="64" height="64" fill="#c76b29"/></svg>');
  const deviceSettings = new Map<string, DeviceSettings>([
    ["/Volumes/TEST", referenceDeviceSettings("TEST", true)],
  ]);
  // Handed out by copy, as IPC would: a caller mutating its copy must not
  // reach into the "stick". A few dozen small rows, nothing like a page.
  const copySettings = (s: DeviceSettings): DeviceSettings => ({
    ...s,
    categories: s.categories.map((slot) => ({ ...slot })),
    sorts: s.sorts.map((slot) => ({ ...slot })),
    colors: s.colors.map((c) => ({ ...c })),
  });
  const settingsOf = (path: string): DeviceSettings => {
    const known = deviceSettings.get(path);
    if (known) return known;
    const device = devices.find((d) => d.path === path);
    const fresh = referenceDeviceSettings(device?.name ?? "", device?.export !== null);
    deviceSettings.set(path, fresh);
    return fresh;
  };

  // What the Sync Manager reads off a stick: the playlists our last export
  // was asked for, and the playlist names in its export. TEST is
  // rekordbox's, so it holds playlists but remembers no selection of ours;
  // DJ STICK holds nothing until something is written to it.
  const syncSelections = new Map<string, SyncPlaylist[]>();
  const formattedAs = new Map<string, string>();
  const looseTracks = new Map<string, Set<string>>();
  /** Sticks whose record asks to be synced again when plugged in. */
  const autoSync = new Set<string>();
  const deviceLibraries = new Map<string, string[]>([
    ["/Volumes/TEST", ["Main Set", "Warm Up", "Closing"]],
  ]);
  const syncProgressListeners = new Set<(progress: SyncProgress) => void>();
  const exportListeners = new Set<(progress: ExportProgress) => void>();
  const exportJobs = new Map<string, ExportProgress>();
  const cancelledExports = new Set<string>();
  const tellExport = (path: string, state: ExportProgress["state"], done = 0, total = 100) => {
    const progress: ExportProgress = { path, state, done, total, title: "" };
    exportJobs.set(path, progress);
    for (const listener of exportListeners) listener(progress);
  };
  const mockExport = async (path: string, write: () => ExportReport) => {
    cancelledExports.delete(path);
    tellExport(path, "copying");
    await wait(undefined);
    if (cancelledExports.has(path)) {
      tellExport(path, "cancelled");
      throw new Error("Export stopped.");
    }
    tellExport(path, "copying", 50);
    try {
      const report = write();
      await wait(undefined);
      tellExport(path, "done", 100);
      return report;
    } catch (error) {
      tellExport(path, "failed");
      throw error;
    }
  };

  /**
   * "Writes" playlists to a stick: no filesystem in a browser, so this is
   * the bookkeeping — what a later `listDevices`, `deviceSettings` and
   * `deviceSyncState` report — and the counts an export reports.
   */
  const writeTo = (device: Device, playlistIds: string[], defaults: StickDefaults | undefined, deleteUnlistedMusic = false): ExportReport => {
    // The union of the playlists, each track counted once however many
    // hold it, as the real selection is built.
    const union = new Set<string>();
    for (const id of playlistIds) for (const track of membersOf(id)) union.add(track);
    if (deleteUnlistedMusic) looseTracks.delete(device.path);
    else for (const track of looseTracks.get(device.path) ?? []) union.add(track);
    const tracks = union.size;
    const already = device.export;
    // Read before the export is recorded below: a stick seen for the first
    // time is otherwise born with a library of its own.
    const settings = settingsOf(device.path);
    const reused = already?.ours === true ? Math.min(already.tracks, tracks) : 0;
    const removed = already?.ours === true ? Math.max(0, already.tracks - tracks) : 0;
    const tracksAdded = tracks - reused;
    const playlistsAdded = Math.max(0, playlistIds.length - (already?.ours === true ? already.playlists : 0));
    const playlistsRemoved = Math.max(0, (already?.ours === true ? already.playlists : 0) - playlistIds.length);
    device.export = {
      tracks,
      playlists: playlistIds.length,
      ours: true,
      written: "2026-09-08 00:30:00.000 +00:00",
    };
    // The export writes a library, which is what the tabs need. A stick
    // that had none takes the Preferences window's defaults, as the
    // real export does; one that had its own keeps them.
    const fresh = !settings.hasLibrarySettings && defaults !== undefined;
    deviceSettings.set(device.path, {
      ...settings,
      ...(fresh
        ? {
            hasDevSetting: true,
            waveformColor: defaults.waveformColor,
            waveformPosition: defaults.waveformPosition,
            overviewWaveform: defaults.overviewWaveform,
            keyDisplay: defaults.keyDisplay,
            categories: defaults.categories ?? settings.categories,
            sorts: defaults.sorts ?? settings.sorts,
            subColumn: defaults.subColumn,
          }
        : {}),
      // The library's colour names go on a stick that had none of its own.
      ...(settings.hasLibrarySettings ? {} : { colors: libraryColors() }),
      hasDeviceLibrary: true,
      hasOneLibrary: true,
      hasLibrarySettings: true,
      hasMenuSettings: true,
      deviceName: settings.deviceName || "RBXPORT",
    });
    const names = playlistIds.map((id) => findNode(id)?.name ?? id);
    syncSelections.set(
      device.path,
      playlistIds.map((id, i) => ({ libraryId: id, name: names[i] ?? id })),
    );
    deviceLibraries.set(device.path, names);
    return {
      tracks,
      playlists: playlistIds.length,
      bytesCopied: (tracks - reused) * 8_000_000,
      analysisFiles: tracks - reused,
      reused,
      removed,
      tracksAdded,
      tracksUpdated: 0,
      playlistsAdded,
      playlistsRemoved,
      skipped: [], failed: [],
      verified: true,
    };
  };

  /**
   * A playlist, folder or intelligent playlist just made, as one Undo step
   * (#500). Undo takes the same node away unless something has been put in
   * it since, which it refuses, as the real backend does; Redo puts it back
   * in the place it had.
   */
  const recordCreation = async (id: string, parent: string, label: string): Promise<number> => {
    const made = findNode(id);
    // The flat tree's next node: what the made one goes back in front of.
    const next = tree[tree.findIndex((n) => n.id === id) + 1]?.id;
    const state = await recordEdit({
      label,
      undo: () => {
        const at = tree.findIndex((n) => n.id === id);
        if (at < 0) throw new Error("the playlist is no longer there");
        if (subtreeLength(at) > 1) throw new Error("playlists have been added to the folder since");
        if ((membership.get(id) ?? []).length > 0) throw new Error("tracks have been added to the playlist since");
        tree.splice(at, 1);
      },
      redo: () => {
        if (!made) return;
        const at = next === undefined ? -1 : tree.findIndex((n) => n.id === next);
        if (at < 0) insertUnder(parent, { ...made });
        else tree.splice(at, 0, { ...made });
      },
    });
    return state.generation;
  };

  const createPlaylist = async (name: string, parent: string, index?: number) => {
    const depth = parent === TREE_ROOT ? 1 : (findNode(parent)?.depth ?? 0) + 1;
    const id = `made-${nextId++}`;
    membership.set(id, []);
    insertUnder(parent, { id, name, kind: "playlist", depth, childCount: 0 }, index);
    return { id, generation: await recordCreation(id, parent, "Create Playlist") };
  };

  const edits: Edits = {
    createPlaylist: async (name, parent, index) => (await createPlaylist(name, parent, index)).generation,
    createPlaylistWithResult: async (name, parent, index, context) => {
      if (context !== playlistContext) throw new Error("the selected library has changed");
      return createPlaylist(name, parent, index);
    },
    createFolder: (name, parent, index) => {
      const depth = parent === TREE_ROOT ? 1 : (findNode(parent)?.depth ?? 0) + 1;
      const id = `made-${nextId++}`;
      insertUnder(parent, { id, name, kind: "folder", depth, expanded: true }, index);
      return recordCreation(id, parent, "Create Folder");
    },
    // The mock keeps the rule and answers it back; it does not evaluate
    // one, so a made intelligent playlist opens empty here.
    createSmartPlaylist: (name, parent, rule, index) => {
      const depth = parent === TREE_ROOT ? 1 : (findNode(parent)?.depth ?? 0) + 1;
      const id = `made-${nextId++}`;
      smartRules.set(id, rule);
      membership.set(id, []);
      insertUnder(parent, { id, name, kind: "smartPlaylist", depth, childCount: 0 }, index);
      return recordCreation(id, parent, "Create Intelligent Playlist");
    },
    setSmartRule: async (playlist, rule) => {
      const before = smartRules.get(playlist);
      smartRules.set(playlist, rule);
      const restore = (value: SmartRule | undefined) => {
        if (value === undefined) smartRules.delete(playlist);
        else smartRules.set(playlist, value);
      };
      const state = await recordEdit({
        label: "Edit Intelligent Playlist",
        undo: () => restore(before),
        redo: () => restore(rule),
      });
      return state.generation;
    },
    renamePlaylist: (id, name) => {
      const node = findNode(id);
      const before = node?.name ?? "";
      if (node) node.name = name;
      return recordEdit({
        label: "Rename Playlist",
        undo: () => { const target = findNode(id); if (target) target.name = before; },
        redo: () => { const target = findNode(id); if (target) target.name = name; },
      });
    },
    movePlaylist: (id, parent, index) => {
      const before = treeSnapshot();
      const from = tree.findIndex((n) => n.id === id);
      if (from < 0) return recordEdit({ label: "Move Playlist", undo: () => restoreTree(before), redo: () => restoreTree(before) });
      // A folder cannot be put inside itself: the subtree would be detached
      // from the tree and never seen again. The backend refuses it, so does this.
      const span = subtreeLength(from);
      const moving = tree.slice(from, from + span);
      if (moving.some((n) => n.id === parent)) {
        return Promise.reject(new Error("that would put a folder inside itself"));
      }

      // Where it is going, decided before the tree is disturbed.
      const siblings = childrenOf(parent).filter((n) => n.id !== id);
      const at = Math.min(index ?? siblings.length, siblings.length);
      const after = siblings[at];

      tree.splice(from, span);
      // Its new level, carried down through everything under it.
      const depth = parent === TREE_ROOT ? 1 : (findNode(parent)?.depth ?? 0) + 1;
      const shift = depth - (moving[0]?.depth ?? depth);
      for (const node of moving) node.depth += shift;

      let to: number;
      if (after) {
        to = tree.findIndex((n) => n.id === after.id);
      } else if (parent === TREE_ROOT) {
        const histories = tree.findIndex(
          (n) => n.depth === 0 && n.id !== "all" && n.id !== "playlists",
        );
        to = histories < 0 ? tree.length : histories;
      } else {
        const start = tree.findIndex((n) => n.id === parent);
        to = start < 0 ? tree.length : start + subtreeLength(start);
      }
      tree.splice(to < 0 ? tree.length : to, 0, ...moving);
      const afterTree = treeSnapshot();
      return recordEdit({
        label: "Move Playlist",
        undo: () => restoreTree(before),
        redo: () => restoreTree(afterTree),
      });
    },
    sortItems: async (folder, language) => {
      // The Playlists heading's run, or a folder's, one level down.
      const at = folder === TREE_ROOT ? tree.findIndex((n) => n.kind === "collection") : tree.findIndex((n) => n.id === folder);
      const head = tree[at];
      if (!head || (folder !== TREE_ROOT && head.kind !== "folder")) throw new Error(`${folder} is not a folder`);
      const blocks: TreeNode[][] = [];
      const end = at + subtreeLength(at);
      for (let i = at + 1; i < end; i += subtreeLength(i)) blocks.push(tree.slice(i, i + subtreeLength(i)));
      // The backend uses ICU4X; the webview's Intl.Collator is ICU too, with
      // the same defaults (tertiary, not numeric). The sort is stable.
      const collator = new Intl.Collator(language);
      const sorted = [...blocks].sort((a, b) => collator.compare(a[0]?.name ?? "", b[0]?.name ?? ""));
      if (sorted.every((block, i) => block === blocks[i])) return historyState();
      const before = treeSnapshot();
      tree.splice(at + 1, end - at - 1, ...sorted.flat());
      const afterTree = treeSnapshot();
      return recordEdit({ label: "Sort Items", undo: () => restoreTree(before), redo: () => restoreTree(afterTree) });
    },
    playlistDeletionContext: () => ready ? Promise.resolve(playlistContext) : notReady(),
    deletePlaylistChildren: async (roots, expected, context) => {
      if (context !== playlistContext) throw new Error("the confirmed library has changed");
      if (roots.length === 0 && expected.length === 0) return historyState();
      const spans = roots.map(id => {
        const at = tree.findIndex(node => node.id === id);
        if (at < 0 || tree[at]?.depth !== 1) throw new Error("the confirmed playlists have changed");
        return tree.slice(at, at + subtreeLength(at));
      });
      const actual = spans.flat();
      if (new Set(expected).size !== expected.length || actual.length !== expected.length ||
          actual.some(node => !expected.includes(node.id) || !["folder", "playlist", "smartPlaylist"].includes(node.kind))) {
        throw new Error("the confirmed playlists have changed");
      }
      const beforeTree = treeSnapshot();
      const beforeMembership = membershipSnapshot();
      const doomed = new Set(expected);
      for (let at = tree.length - 1; at >= 0; at -= 1) {
        const node = tree[at];
        if (node && doomed.has(node.id)) { tree.splice(at, 1); membership.delete(node.id); }
      }
      const afterTree = treeSnapshot();
      const afterMembership = membershipSnapshot();
      return recordEdit({ label: "Delete Playlist",
        undo: () => { restoreTree(beforeTree); restoreMembership(beforeMembership); },
        redo: () => { restoreTree(afterTree); restoreMembership(afterMembership); },
      });
    },
    deletePlaylist: async (id) => {
      const beforeTree = treeSnapshot();
      const beforeMembership = membershipSnapshot();
      const at = tree.findIndex((n) => n.id === id);
      if (at < 0) throw new Error(`no playlist or folder ${id}`);
      const nodes = tree.splice(at, subtreeLength(at));
      for (const node of nodes) {
        membership.delete(node.id);
      }
      const afterTree = treeSnapshot();
      const afterMembership = membershipSnapshot();
      return recordEdit({
        label: "Delete Playlist",
        undo: () => { restoreTree(beforeTree); restoreMembership(beforeMembership); },
        redo: () => { restoreTree(afterTree); restoreMembership(afterMembership); },
      });
    },
    undoEdit: async () => {
      const edit = editUndo.at(-1);
      if (!edit) throw new Error("There is no library edit to undo.");
      // A refused entry leaves the history and nothing else does, as in
      // the real backend (#506).
      try {
        edit.undo();
      } catch (e) {
        editUndo.pop();
        announceHistory();
        return historyConflict("undo", edit.label, e);
      }
      editUndo.pop();
      editRedo.push(edit);
      await bump(false);
      return announceHistory();
    },
    redoEdit: async () => {
      const edit = editRedo.at(-1);
      if (!edit) throw new Error("There is no library edit to redo.");
      try {
        edit.redo();
      } catch (e) {
        editRedo.pop();
        announceHistory();
        return historyConflict("redo", edit.label, e);
      }
      editRedo.pop();
      editUndo.push(edit);
      await bump(false);
      return announceHistory();
    },
    addTracksToPlaylist: async (playlist, tracks, allowDuplicates = false, transaction) => {
      // The real backend refuses while Rekordbox holds the database; the mock
      // never does, so the happy path is what `pnpm dev:mock` exercises.
      const before = [...membersOf(playlist)];
      const current = membersOf(playlist);
      for (const track of tracks) if (allowDuplicates || !current.includes(track)) current.push(track);
      membership.set(playlist, current);
      const after = [...current];
      if (after.length === before.length) return { generation: await bump(), added: 0 };
      // A slice of the same add joins the entry its first slice made, as
      // the real backend's history does (#499).
      const open = editUndo.at(-1);
      if (transaction && open?.transaction === transaction && open.playlist === playlist
        && open.after?.join() === before.join()) {
        open.after = after;
        return { generation: await bump(), added: after.length - before.length };
      }
      const opened: MockEdit = {
        label: "Add Tracks to Playlist", transaction, playlist, after,
        undo: () => setMembersFrom(playlist, opened.after ?? after, before),
        redo: () => setMembersFrom(playlist, before, opened.after ?? after),
      };
      return { generation: (await recordEdit(opened)).generation, added: after.length - before.length };
    },
    playlistDuplicates: (playlist, tracks) => {
      const current = new Set(membersOf(playlist));
      return Promise.resolve(tracks.filter((track) => current.has(track)));
    },
    // The mock's rows have no files to read tags from.
    reloadTags: () => bump(),
    addToTagList: (tracks) => {
      for (const track of tracks) if (!tagList.includes(track)) tagList.push(track);
      return tagListChanged();
    },
    // One Undo per removal or clear, as the real backend records them
    // (#508); a removal of nothing records nothing.
    removeFromTagList: (tracks) => recordTagListRemoval("Remove from Tag List", (t) => !tracks.includes(t)),
    clearTagList: () => recordTagListRemoval("Clear Tag List", () => false),
    // The mock's collection is fixed, so a merge puts the representative on
    // the end of each playlist that held a copy and not it (#1377), takes
    // the copies out of the playlists and out of the duplicate list; undo
    // puts all of it back.
    mergeDuplicates: (representative, others) => {
      if (others.length === 0 || others.includes(representative)) {
        return Promise.reject(new Error("Choose a representative and at least one other copy."));
      }
      const before = new Map([...membership].map(([playlist, members]) => [playlist, [...members]]));
      for (const [playlist, members] of membership) {
        const held = members.some((t) => others.includes(t)) && !members.includes(representative);
        const kept = members.filter((t) => !others.includes(t));
        membership.set(playlist, held ? [...kept, representative] : kept);
      }
      const after = new Map([...membership].map(([playlist, members]) => [playlist, [...members]]));
      for (const id of others) mergedAway.add(id);
      const put = (state: Map<string, string[]>, away: boolean) => {
        for (const [playlist, members] of state) membership.set(playlist, [...members]);
        for (const id of others) { if (away) mergedAway.add(id); else mergedAway.delete(id); }
      };
      return recordEdit({
        label: "Merge Duplicate Files",
        undo: () => put(before, false),
        redo: () => put(after, true),
      });
    },
    removeTracksFromPlaylist: (playlist, tracks) => {
      const before = [...membersOf(playlist)];
      const current = membersOf(playlist).filter((t) => !tracks.includes(t));
      membership.set(playlist, current);
      return recordEdit({
        label: "Remove Tracks from Playlist",
        undo: () => membership.set(playlist, [...before]),
        redo: () => membership.set(playlist, [...current]),
      });
    },
    resetPlayCount: (tracks) => {
      const before = tracks.map((id) => {
        const row = all.find((candidate) => candidate.id === id);
        return [id, details.get(id)?.playCount ?? (row ? detailsOf(row).playCount : 0)] as const;
      });
      const apply = (values: readonly (readonly [string, number])[]) => {
        for (const [id, count] of values) {
          const row = all.find((candidate) => candidate.id === id);
          const detail = details.get(id) ?? (row ? detailsOf(row) : undefined);
          if (detail) detail.playCount = count;
        }
      };
      const after = before.map(([id]) => [id, 0] as const);
      apply(after);
      return recordEdit({ label: "Track Edit", undo: () => apply(before), redo: () => apply(after) });
    },
    // The mock keeps no history sessions of its own to add to or take from.
    recordPlay: (track) => {
      if (!deckPlayed.has(track)) {
        deckPlayed.add(track);
        playedChanged();
      }
      return wait(generation);
    },
    removeFromHistory: (history, tracks) => {
      membership.set(history, membersOf(history).filter((t) => !tracks.includes(t)));
      return bump();
    },
    // The mock's rows are addressed by index, so a removal only takes the
    // tracks out of every playlist; the collection keeps its count.
    removeFromCollection: async (tracks) => {
      for (const [playlist, members] of membership) {
        membership.set(playlist, members.filter((t) => !tracks.includes(t)));
      }
      const next = await bump(false);
      editUndo.length = 0;
      editRedo.length = 0;
      announceHistory();
      return next;
    },
    reorderPlaylist: (playlist, tracks) => {
      const current = membersOf(playlist);
      // Mirrors the backend: tracks not named keep their place after the rest,
      // so a partial order cannot silently drop any.
      const named = tracks.filter((t) => current.includes(t));
      const after = [...named, ...current.filter((t) => !named.includes(t))];
      const before = [...current];
      membership.set(playlist, after);
      if (after.join() === before.join()) return bump();
      return recordEdit({
        label: "Reorder Playlist",
        undo: () => setMembersFrom(playlist, after, before),
        redo: () => setMembersFrom(playlist, before, after),
      }).then((history) => history.generation);
    },
    setTrackRating: (tracks, stars) => {
      const after = Math.max(0, Math.min(5, stars));
      return recordTrackEdits(tracks, (track) => {
        const row = all.find((r) => r.id === track);
        const before = row?.rating ?? 0;
        const apply = (value: number) => {
          if (row) row.rating = value;
          const detail = details.get(track);
          if (detail) detail.rating = value;
        };
        apply(after);
        return { undo: () => apply(before), redo: () => apply(after) };
      });
    },
    setTrackComment: (tracks, comment) =>
      recordTrackEdits(tracks, (track) => {
        const row = all.find((r) => r.id === track);
        const before = row?.comment ?? "";
        const apply = (value: string) => {
          if (row) row.comment = value;
          const detail = details.get(track);
          if (detail) detail.comment = value;
        };
        apply(comment);
        return { undo: () => apply(before), redo: () => apply(comment) };
      }),
    setTrackColor: (tracks, color) =>
      readFlagFromUrl("refuseColorWrite") ? refuse("That could not be saved.") : recordTrackEdits(tracks, (track) => {
        const at = all.findIndex((r) => r.id === track);
        const row = all[at];
        const before = details.get(track)?.color ?? String(colors[at] ?? 0);
        const apply = (value: string | null) => {
          const numeric = value === null ? 0 : Number.parseInt(value, 10);
          if (row) {
            row.artworkHue = numeric * 40;
            row.extra = { ...row.extra, color: numeric };
          }
          if (at >= 0) colors[at] = numeric;
          const detail = details.get(track);
          if (detail) detail.color = value ?? "0";
        };
        apply(color);
        return { undo: () => apply(before), redo: () => apply(color) };
      }),
    setMyTags: (track, tags) => {
      const row = all.find((r) => r.id === track);
      const detail = row ? detailsOf(row) : undefined;
      const before = [...(detail?.myTags ?? [])];
      const apply = (value: readonly string[]) => { if (detail) detail.myTags = [...value]; };
      apply(tags);
      return recordEdit({ label: "Track Edit", undo: () => apply(before), redo: () => apply(tags) });
    },
    putMyTag: (tracks, tag, on) =>
      recordTrackEdits(tracks, (track) => {
        const row = all.find((r) => r.id === track);
        const detail = row ? detailsOf(row) : undefined;
        const before = [...(detail?.myTags ?? [])];
        const after = on
          ? (before.includes(tag) ? before : [...before, tag])
          : before.filter((t) => t !== tag);
        const apply = (value: readonly string[]) => { if (detail) detail.myTags = [...value]; };
        apply(after);
        return { undo: () => apply(before), redo: () => apply(after) };
      }),
    // The mock keeps no comment text for My Tags (#605); the run is still a
    // step of history, as the real backend's is.
    writeMyTagComments: () => recordEdit({ label: "Track Edit", undo: () => {}, redo: () => {} }),
    createMyTag: async (category) => {
      const into = myTagCategories.find((c) => c.id === category);
      if (!into) throw new Error(`no My Tag category ${category}`);
      if (into.tags.length >= MY_TAG_LIMIT) throw new Error(`a My Tag category holds at most ${MY_TAG_LIMIT} tags`);
      const made = { id: String(nextMyTag += 1), name: newMyTagName(into.tags.map((t) => t.name)) };
      into.tags.push(made);
      await bump();
      return { ...made };
    },
    moveMyTag: (tag, category, index) => {
      const from = myTagCategories.find((c) => c.tags.some((t) => t.id === tag));
      const to = myTagCategories.find((c) => c.id === category);
      const item = from?.tags.find((t) => t.id === tag);
      if (!from || !item) return Promise.reject(new Error(`no My Tag ${tag}`));
      if (!to) return Promise.reject(new Error(`no My Tag category ${category}`));
      if (from !== to) {
        if (to.tags.length >= MY_TAG_LIMIT) return Promise.reject(new Error(`a My Tag category holds at most ${MY_TAG_LIMIT} tags`));
        if (to.tags.some((t) => t.name === item.name)) return Promise.reject(new Error("An item with the same name already exists!"));
      }
      const snapshot = () => myTagCategories.map((c) => [...c.tags]);
      const restore = (value: { id: string; name: string }[][]) => myTagCategories.forEach((c, i) => { c.tags = [...(value[i] ?? [])]; });
      const before = snapshot();
      from.tags = from.tags.filter((t) => t.id !== tag);
      const rest = from === to ? from.tags : to.tags;
      rest.splice(Math.min(index, rest.length), 0, item);
      to.tags = rest;
      const after = snapshot();
      return recordEdit({ label: "Move My Tag", undo: () => restore(before), redo: () => restore(after) });
    },
    renameMyTag: (id, name) => {
      if (name === "") return Promise.reject(new Error("a My Tag needs a name"));
      const category = myTagCategories.find((c) => c.id === id);
      const owner = myTagCategories.find((c) => c.tags.some((t) => t.id === id));
      const item = category ?? owner?.tags.find((t) => t.id === id);
      if (!item) return Promise.reject(new Error(`no My Tag ${id}`));
      const siblings: { id: string; name: string }[] = category ? myTagCategories : owner?.tags ?? [];
      if (siblings.some((s) => s.id !== id && s.name === name)) {
        return Promise.reject(new Error("An item with the same name already exists!"));
      }
      item.name = name;
      return bump();
    },
    setColorName: (id, name) => {
      const stock = STOCK_COLOR_NAMES[id - 1];
      if (stock === undefined) return Promise.reject(new Error(`no track colour ${id}`));
      colorNames[id - 1] = name.trim() || stock;
      return bump();
    },
    deleteMyTag: (id) => {
      const owner = myTagCategories.find((c) => c.tags.some((t) => t.id === id));
      if (!owner) return Promise.reject(new Error(`no My Tag ${id}`));
      owner.tags = owner.tags.filter((t) => t.id !== id);
      for (const detail of details.values()) detail.myTags = detail.myTags.filter((t) => t !== id);
      // As the real backend: the history goes, since an older tick names it.
      editUndo.length = 0;
      return bump();
    },
    // The mock keeps no playlist artwork; the step is in the history as the
    // real backend's is (#500).
    addPlaylistArtwork: async () =>
      (await recordEdit({ label: "Add Artwork", undo: () => {}, redo: () => {} })).generation,
    addArtwork: (tracks) => recordTrackEdits(tracks, (track) => setHasArtwork(track, true)),
    clearArtwork: (tracks) => recordTrackEdits(tracks, (track) => setHasArtwork(track, false)),
    setTrackField: (tracks, field, value) => {
      // The same refusals the writer makes: a number that is not one, a key
      // the library does not hold, and a title or BPM for several tracks.
      if (tracks.length > 1 && (field === "title" || field === "bpm")) {
        return Promise.reject(new Error(`${field} cannot be edited here.`));
      }
      const numeric: Partial<Record<TrackField, "year" | "trackNumber" | "discNumber" | "playCount">> = {
        year: "year", trackNumber: "trackNumber", discNumber: "discNumber", playCount: "playCount",
      };
      const which = numeric[field];
      // An emptied number box is 0, as the writer stores it (#279).
      const n = value.trim() === "" ? 0 : /^\s*\d+\s*$/.test(value) ? Number.parseInt(value, 10) : NaN;
      if (which && !Number.isFinite(n)) {
        return Promise.reject(new Error(`${JSON.stringify(value)} is not a whole number`));
      }
      if (field === "key" && value !== "" && !KEYS.includes(value)) {
        return Promise.reject(new Error(`${JSON.stringify(value)} is not a key the library knows`));
      }
      if (field === "bpm") {
        const bpm = Number.parseFloat(value.trim());
        if (!/^\s*\d+(\.\d+)?\s*$/.test(value) || !Number.isFinite(bpm) || (bpm !== 0 && (bpm < 40 || bpm > 499))) {
          return Promise.reject(new Error(`${JSON.stringify(value)} is not 0 or a BPM between 40 and 499`));
        }
        const row = all.find((r) => r.id === tracks[0]);
        const held = tracks[0] === undefined ? null : gridOf(tracks[0]);
        if (row && held) {
          // As the real backend (#505): the grid editor's Set Tempo over the
          // whole track, one entry in the track's grid history.
          if (held.locked) return refuse("The beat grid is locked. Unlock it to edit.");
          const next = bpm === 0 ? held.beats : applyEditFrom(held.beats, null, { kind: "tempo", bpmX100: Math.round(bpm * 100), anchorMs: 0 }, row.durationSec * 1000);
          if (!sameGrid(next, held.beats) || row.bpmX100 !== Math.round(bpm * 100)) {
            held.undo.push({ beats: held.beats, label: "Set Tempo", bpm: row.bpmX100 });
            held.transaction = undefined;
            held.redo = [];
            held.beats = next;
          }
          row.bpmX100 = Math.round(bpm * 100);
          detailsOf(row).bpmX100 = row.bpmX100;
          for (const listener of gridListeners) listener(row.id);
        } else if (row) {
          row.bpmX100 = Math.round(bpm * 100);
          detailsOf(row).bpmX100 = row.bpmX100;
        }
        return bump().then(historyState);
      }
      return recordTrackEdits(tracks, (track) => {
        const row = all.find((r) => r.id === track);
        if (!row) return { undo: () => {}, redo: () => {} };
        const d = detailsOf(row);
        const beforeRow = { ...row };
        const beforeDetails = { ...d, myTags: [...d.myTags] };
        if (which) {
          d[which] = n;
        } else {
          // Narrowed by hand: what is left after the numeric fields is text.
          const text = field as Exclude<TrackField, "year" | "trackNumber" | "discNumber" | "playCount" | "bpm">;
          d[text] = value.trim();
          // The row carries some of the same columns; keep the two in step
          // the way a reload of the index would.
          if (field === "title") row.title = d.title;
          else if (field === "artist") row.artist = d.artist;
          else if (field === "album") row.album = d.album;
          else if (field === "genre") row.genre = d.genre;
          else if (field === "label") row.label = d.label;
          else if (field === "key") row.key = d.key;
        }
        const afterRow = { ...row };
        const afterDetails = { ...d, myTags: [...d.myTags] };
        const apply = (rowValue: RowDto, detailValue: TrackDetails) => {
          Object.assign(row, rowValue);
          Object.assign(d, detailValue, { myTags: [...detailValue.myTags] });
        };
        return { undo: () => apply(beforeRow, beforeDetails), redo: () => apply(afterRow, afterDetails) };
      });
    },
    addCue: (track, kind, positionMs) => {
      if (!all.some((r) => r.id === track)) return refuse(`no track ${track}`);
      if (kind !== "memory" && !/^[A-P]$/.test(kind.hot)) {
        return refuse(`${JSON.stringify(kind.hot)} is not a hot cue slot rekordbox has`);
      }
      if (kind !== "memory" && cuesOf(track).some(cue => !cue.memory && cue.letter === kind.hot)) {
        return failed("conflict", `Hot Cue ${kind.hot} has been set since`);
      }
      const id = `cue-${nextCueId++}`;
      cuesOf(track).push({
        id, positionMs, outMs: 0, letter: kind === "memory" ? "" : kind.hot, memory: kind === "memory",
        colour: NO_COLOUR,
      });
      return cuesChanged(track, id);
    },
    addLoop: (track, kind, inMs, outMs) => {
      if (!all.some((r) => r.id === track)) return refuse(`no track ${track}`);
      if (outMs <= inMs) return refuse("a loop has to end after it starts");
      if (kind !== "memory" && cuesOf(track).some(cue => !cue.memory && cue.letter === kind.hot)) {
        return failed("conflict", `Hot Cue ${kind.hot} has been set since`);
      }
      const id = `cue-${nextCueId++}`;
      cuesOf(track).push({
        id, positionMs: inMs, outMs, letter: kind === "memory" ? "" : kind.hot, memory: kind === "memory",
        colour: NO_COLOUR,
      });
      return cuesChanged(track, id);
    },
    setCueColour: (cueId, colour) => {
      for (const [trackId, list] of cueStore) {
        const cue = list.find((item) => item.id === cueId);
        if (!cue) continue;
        const palette = ["#000000", "#305AFF", "#5073FF", "#508CFF", "#50A0FF", "#50B4FF", "#50B0F2", "#50AEE8", "#45ACDB", "#00E0FF", "#19DAF0", "#32D2E6", "#21B4B9", "#20AAA0", "#1FA392", "#19A08C", "#14A584", "#14AA7D", "#10B176", "#30D26E", "#37DE5A", "#3CEB50", "#28E214", "#7DC13D", "#8CC832", "#9BD723", "#A5E116", "#A5DC0A", "#AAD208", "#B4C805", "#B4BE04", "#BAB404", "#C3AF04", "#E1AA00", "#FFA000", "#FF9600", "#FF8C00", "#FF7500", "#E0641B", "#E0461E", "#E0301E", "#E02823", "#E62828", "#FF376F", "#FF2D6F", "#FF127B", "#F51E8C", "#EB2DA0", "#E637B4", "#DE44CF", "#DE448D", "#E630B4", "#E619DC", "#E600FF", "#DC00FF", "#CC00FF", "#B432FF", "#B93CFF", "#C542FF", "#AA5AFF", "#AA72FF", "#8272FF", "#6473FF", "#000000", "#FFFFFF"];
        const memoryPalette = ["#E778F1", "#E33122", "#EBA44A", "#F4E458", "#66DD42", "#56BDF3", "#204FEF", "#8B1EEF"];
        cue.colour = colour === null ? NO_COLOUR : (cue.memory ? memoryPalette : palette)[colour] ?? null;
        return cuesChanged(trackId, undefined);
      }
      return refuse(`no cue ${cueId}`);
    },
    setCueComment: (cueId, comment) => {
      for (const [trackId, list] of cueStore) {
        const cue = list.find((item) => item.id === cueId);
        if (!cue) continue;
        cue.comment = comment;
        return cuesChanged(trackId, undefined);
      }
      return refuse(`no cue ${cueId}`);
    },
    setActiveLoop: (cueId, on) => {
      for (const [trackId, list] of cueStore) {
        const cue = list.find((item) => item.id === cueId);
        if (!cue) continue;
        if (!cue.memory || cue.outMs <= cue.positionMs) return refuse("only a memory loop can be the Active Loop");
        // One Active Loop a track, as rekordbox's `MstSetActiveLoop` keeps.
        if (on) for (const other of list) other.activeLoop = false;
        cue.activeLoop = on;
        return cuesChanged(trackId, undefined);
      }
      return refuse(`no cue ${cueId}`);
    },
    convertMemoryCuesToHot: (track) => {
      const cues = cuesOf(track);
      const taken = new Set(cues.map((c) => c.letter));
      const free = [..."ABCDEFGHIJKLMNOP"].filter((letter) => !taken.has(letter));
      const memory = cues.filter((c) => c.memory).sort((a, b) => a.positionMs - b.positionMs);
      let made = 0;
      for (const cue of memory) {
        const letter = free.shift();
        if (letter === undefined) break;
        cues.push({
          id: `cue-${nextCueId++}`, positionMs: cue.positionMs, outMs: cue.outMs, letter, memory: false,
          colour: NO_COLOUR,
        });
        made += 1;
      }
      return cuesChanged(track, made);
    },
    moveCue: (cue, positionMs) => {
      const found = findCue(cue);
      if (!found) return notFound(`no cue ${cue}`);
      found.cue.positionMs = positionMs;
      return cuesChanged(found.track, undefined);
    },
    moveHotCue: (cue, letter) => {
      const found = findCue(cue);
      if (!found) return notFound(`no cue ${cue}`);
      if (found.cue.memory) return refuse("A memory cue has no hot cue slot.");
      // The cues between the two slots slide one toward the slot this one
      // leaves, as dragging a row in a list does.
      const from = found.cue.letter.charCodeAt(0);
      const to = letter.charCodeAt(0);
      for (const other of cuesOf(found.track)) {
        if (other.memory || other === found.cue) continue;
        const at = other.letter.charCodeAt(0);
        if (from < to && at > from && at <= to) other.letter = String.fromCharCode(at - 1);
        else if (from > to && at >= to && at < from) other.letter = String.fromCharCode(at + 1);
      }
      found.cue.letter = letter;
      return cuesChanged(found.track, undefined);
    },
    clearDuplicateHotCue: (track, letter, expected) => {
      const list = cuesOf(track);
      const slot = list.filter((cue) => !cue.memory && cue.letter === letter);
      const ids = slot.map((cue) => cue.id).sort();
      const requested = [...expected].sort();
      if (ids.length < 2 || ids.length !== requested.length || ids.some((id, index) => id !== requested[index])) {
        return failed("conflict", "the track's cues have changed since");
      }
      for (const cue of slot) list.splice(list.indexOf(cue), 1);
      return cuesChanged(track, undefined);
    },
    deleteCue: (cue) => {
      const found = findCue(cue);
      if (!found) return notFound(`no cue ${cue}`);
      const list = cuesOf(found.track);
      list.splice(list.indexOf(found.cue), 1);
      return cuesChanged(found.track, undefined);
    },
    gridEdit: (track, edit, options) => {
      if (track.startsWith("file:") && !options?.deviceSource) return refuse("Reload this track from its device library before editing its grid.");
      const held = gridOf(track, options?.deviceSource);
      if (!held) return notFound("That track has no beat grid to edit.");
      if (held.locked) return refuse("The beat grid is locked. Unlock it to edit.");
      const invalid = validateEdit(held.beats, options?.fromMs ?? null, edit);
      if (invalid) return refuse(invalid);
      if (["stretch", "tempo"].includes(edit.kind) && !options?.allowDynamic && isDynamicFrom(held.beats, options?.fromMs ?? null)) return refuse("Confirm replacing this section's tempo changes.");
      const duration = options?.durationMs ?? held.durationMs;
      const next = applyEditFrom(held.beats, options?.fromMs ?? null, edit, duration);
      if (next.length === 0) return failed("malformed", "That edit would leave the track without a beat.");
      // Set 1st Bar keeps the beat nearest the playhead as bar 1's start.
      const firstBarMs = edit.kind === "firstBar"
        ? next.reduce((best, b) => Math.abs(b.timeMs - edit.timeMs) < Math.abs(best - edit.timeMs) ? b.timeMs : best, next[0]!.timeMs)
        : held.firstBarMs;
      if (sameGrid(next, held.beats) && firstBarMs === held.firstBarMs) return wait(gridStateOf(held, track));
      const label = edit.kind === "nudge"
        ? (edit.ms < 0 ? "Shift Beat Grid Left" : "Shift Beat Grid Right")
        : { double: "Double Tempo", halve: "Halve Tempo", downbeat: "Set Downbeat",
          tempo: "Set Tempo", tap: "Tap Tempo", stretch: "Adjust Tempo", align: "Align Beat Grid", firstBar: "Set 1st Bar" }[edit.kind];
      if (!options?.transaction || held.transaction !== options.transaction) held.undo.push({ beats: held.beats, label, bpm: all.find((r) => r.id === track)?.bpmX100, firstBarMs: held.firstBarMs });
      held.transaction = edit.kind === "tap" ? options?.transaction : undefined;
      held.redo = [];
      held.beats = next;
      held.firstBarMs = firstBarMs;
      return gridChanged(track, held, options?.deviceSource);
    },
    gridUndo: (track, _deck, source) => {
      if (track.startsWith("file:") && !source) return refuse("Reload this track from its device library before editing its grid.");
      const held = gridOf(track, source);
      if (!held) return notFound("That track has no beat grid to edit.");
      held.transaction = undefined;
      const previous = held.undo.pop();
      if (!previous) return notFound("Nothing to undo.");
      held.redo.push({ beats: held.beats, label: previous.label, bpm: all.find((r) => r.id === track)?.bpmX100, firstBarMs: held.firstBarMs });
      held.beats = previous.beats;
      held.firstBarMs = previous.firstBarMs;
      return gridChanged(track, held, source, source ? undefined : previous.bpm);
    },
    gridRedo: (track, _deck, source) => {
      if (track.startsWith("file:") && !source) return refuse("Reload this track from its device library before editing its grid.");
      const held = gridOf(track, source);
      if (!held) return notFound("That track has no beat grid to edit.");
      held.transaction = undefined;
      const next = held.redo.pop();
      if (!next) return notFound("Nothing to redo.");
      held.undo.push({ beats: held.beats, label: next.label, bpm: all.find((r) => r.id === track)?.bpmX100, firstBarMs: held.firstBarMs });
      held.beats = next.beats;
      held.firstBarMs = next.firstBarMs;
      return gridChanged(track, held, source, source ? undefined : next.bpm);
    },
    gridLock: (track, on) => {
      if (track.startsWith("file:")) return refuse("Analysis Lock is set on a track in the collection, not on a device.");
      const row = all.find((r) => r.id === track);
      if (!row) return notFound("That track is not in the library.");
      if (on) analysisLocks.add(track);
      else analysisLocks.delete(track);
      // The real backend re-reads the row, so lists show the lock icon at once.
      if (on) row.analysisLocked = true;
      else delete row.analysisLocked;
      void bump(false);
      const held = gridOf(track);
      if (held) {
        held.locked = on;
        return gridChanged(track, held, undefined, row.bpmX100);
      }
      for (const listener of gridListeners) listener(track);
      return wait(analysisLockOnlyState(track));
    },
  };

  /*
   * Grids, per track: a steady grid at the row's own BPM, made on first ask
   * and held from then on so an edit sticks, with the session's undo and
   * redo stacks and the lock beside it — what the real backend keeps in
   * `GridEditor`. The listeners hear which track changed; a tempo change
   * also bumps the generation, because the row's BPM column changed.
   */
  interface HeldGrid {
    trackId: string;
    durationMs: number;
    beats: EditableBeat[];
    transaction?: string | undefined;
    undo: { beats: EditableBeat[]; label: string; bpm?: number | undefined; firstBarMs?: number | undefined }[];
    redo: { beats: EditableBeat[]; label: string; bpm?: number | undefined; firstBarMs?: number | undefined }[];
    locked: boolean;
    /** Set 1st Bar's beat, as the real backend reads it from the `.EXT`. */
    firstBarMs?: number | undefined;
  }
  const gridStore = new Map<string, HeldGrid>();
  const analysisLocks = new Set<string>();
  const analysisLockOnlyState = (trackId: string): GridState => ({
    bpmX100: 0, beats: 0, canUndo: false, canRedo: false, locked: analysisLocks.has(trackId), lockable: true,
  });
  const gridListeners = new Set<(trackId: string) => void>();
  const deviceListeners = new Set<() => void>();
  const analysisListeners = new Set<(trackId: string) => void>();
  const progressListeners = new Set<(trackId: string) => void>();
  // How far each drawing analysis has got through its track, 0 to 1.
  const drawn = new Map<string, number>();
  const gridOf = (trackId: string, source?: DeviceTrackSource): HeldGrid | null => {
    const deviceRow = source && stickLibraries.rows(source.path, source.format, "0").find(row => row.id === trackId && row.deviceSource?.trackId === source.trackId);
    if (source && !deviceRow) return null;
    const key = gridSourceKey(trackId, source);
    const held = gridStore.get(key);
    if (held) return held;
    // A Devices tree track's grid is the stick's (#660).
    const row = deviceRow || all[Number.parseInt(trackId, 10) - 100000] || stickLibraries.track(trackId);
    if (!row || ("analysed" in row && row.analysed === 0) || row.bpmX100 === 0) return null;
    const beatMs = (60 / (row.bpmX100 / 100)) * 1000;
    const count = Math.min(Math.floor((row.durationSec * 1000) / beatMs) + 1, 65536);
    const beats: EditableBeat[] = [];
    for (let n = 0; n < count; n++) {
      beats.push({ number: (n % 4) + 1, tempoX100: row.bpmX100, timeMs: Math.round(n * beatMs) });
    }
    const made = { trackId, beats, durationMs: row.durationSec * 1000, undo: [], redo: [], locked: !source && analysisLocks.has(trackId) };
    gridStore.set(key, made);
    return made;
  };
  const sameGrid = (a: readonly EditableBeat[], b: readonly EditableBeat[]) =>
    a.length === b.length
    && a.every((beat, i) => beat.timeMs === b[i]?.timeMs && beat.number === b[i]?.number && beat.tempoX100 === b[i]?.tempoX100);
  const gridStateOf = (held: HeldGrid, trackId?: string): GridState => ({
    ...(trackId !== undefined && trackId.startsWith("file:") ? { lockable: false } : {}),
    bpmX100: tempoX100(held.beats),
    beats: held.beats.length,
    canUndo: held.undo.length > 0,
    canRedo: held.redo.length > 0,
    undoLabel: held.undo.at(-1)?.label ?? null,
    redoLabel: held.redo.at(-1)?.label ?? null,
    locked: held.locked,
    firstBarMs: held.firstBarMs ?? null,
  });
  const gridChanged = async (trackId: string, held: HeldGrid, source?: DeviceTrackSource, metadataBpm = tempoX100(held.beats)): Promise<GridState> => {
    const row = all[Number.parseInt(trackId, 10) - 100000];
    const bpm = metadataBpm;
    if (source) {
      for (const other of gridStore.values()) if (other.trackId === trackId) other.beats = held.beats;
      if (stickLibraries.setTempo(trackId, bpm)) for (const listener of deviceListeners) listener();
    }
    for (const listener of gridListeners) listener(trackId);
    if (row && row.bpmX100 !== bpm) {
      row.bpmX100 = bpm;
      const d = details.get(trackId);
      if (d) d.bpmX100 = bpm;
      await bump();
    }
    return wait(gridStateOf(held, trackId));
  };

  /**
   * The rest of a track's record, invented once per track from its row.
   *
   * Deterministic so a test can name what it expects: the size follows the
   * duration at a constant bitrate, the sample rate is the common one, and
   * the path is where the mock says its files live.
   */
  const detailsOf = (row: RowDto): TrackDetails => {
    let d = details.get(row.id);
    if (d) return d;
    const seed = Number.parseInt(row.id, 10);
    const wav = seed % 7 === 0;
    const bitrate = wav ? 1411 : 320;
    d = {
      id: row.id,
      title: row.title,
      artist: row.artist,
      album: row.album,
      albumArtist: row.album ? row.artist : "",
      originalArtist: "",
      composer: seed % 5 === 0 ? row.artist : "",
      remixer: row.title.includes("Remix") ? "Someone" : "",
      lyricist: "",
      genre: row.genre,
      label: row.label,
      key: row.key,
      comment: row.comment,
      mixName: "",
      message: "",
      // The colour the filter bar matches this row by, so the deck's INFO
      // tab and the bar agree.
      color: String(colors[rowPositions.get(row.id) ?? -1] ?? 0),
      rating: row.rating,
      bpmX100: row.bpmX100,
      durationSec: row.durationSec,
      year: row.releaseDate ? Number.parseInt(row.releaseDate.slice(0, 4), 10) : 0,
      trackNumber: seed % 12,
      discNumber: 0,
      playCount: seed % 9,
      fileType: wav ? 11 : 1,
      fileSize: Math.round((row.durationSec * bitrate * 1000) / 8),
      bitrate,
      sampleRate: 44_100,
      bitDepth: wav ? 16 : 0,
      dateCreated: row.dateAdded.slice(0, 10),
      dateCreatedLabel: formatShortDate(row.dateAdded),
      releaseDate: row.releaseDate,
      path: `/Volumes/MUSIC/${row.artist || "Unknown Artist"}/${row.title}.${wav ? "wav" : "mp3"}`,
      hotCueAutoLoad: true,
      publish: false,
      hasArtwork: false,
      myTags: seed % 4 === 0 ? ["4294967295"] : [],
    };
    details.set(row.id, d);
    return d;
  };

  const matchesSearch = (row: RowDto, query: string, field: TrackSearchField): boolean => {
    const detail = detailsOf(row);
    const value = (key: Exclude<TrackSearchField, "all">): string => {
      if (key === "bpm") return row.bpmX100 ? (row.bpmX100 / 100).toFixed(2) : "";
      if (key === "year") return detail.year ? String(detail.year) : "";
      const raw = key in row ? (row as unknown as Record<string, unknown>)[key] : detail[key];
      return typeof raw === "string" ? raw : "";
    };
    const hay = fold(field === "all" ? TRACK_SEARCH_OPTIONS.filter(option => option.value !== "all")
      .map(option => value(option.value)).join(" ") : value(field));
    return query.split(/\s+/).every(token => hay.includes(token));
  };

  /*
   * Cues, per track, made up on first ask the way `trackCues` always did and
   * held from then on so an edit sticks. The same shape the real backend
   * keeps: the listeners hear which track changed, not a generation.
   */
  const cueStore = new Map<string, Cue[]>();
  let nextCueId = 1;
  const cueListeners = new Set<(trackId: string) => void>();
  const cuesOf = (trackId: string): Cue[] => {
    const held = cueStore.get(trackId);
    if (held) return held;
    const index = Number.parseInt(trackId, 10) - 100000;
    const row = all[index];
    // A memory cue at 2% and the row's own hot cues from 12% on, so the
    // detail's opening window holds exactly the one marker and the badges on
    // the row are the cues the deck shows.
    const made: Cue[] = [];
    if (row && row.analysed !== 0) {
      const total = row.durationSec * 1000;
      made.push(
        { id: `cue-${nextCueId++}`, positionMs: readFlagFromUrl("activeLoopNearStart") ? 0 : Math.round(total * 0.02), outMs: 0, letter: "", memory: true, colour: null, comment: "136 BPM" },
        ...row.hotCues.map(([letter, positionMs, colour]) => (
          { id: `cue-${nextCueId++}`, positionMs, outMs: 0, letter, memory: false, colour }
        )),
      );
      // `?memoryLoops`: a memory loop and the Active Loop (`Kind` 4) beside
      // the memory cue, four beats each at the mock's 136 BPM, for the
      // MEMORY list's loop icons (#345). Off by default, as the rest of the
      // suite counts one memory cue.
      if (readFlagFromUrl("memoryLoops")) {
        const fourBeats = Math.round((4 * 60_000) / 136);
        const loopAt = Math.round(total * 0.3);
        const activeAt = readFlagFromUrl("activeLoopNearStart") ? 2_000 : Math.round(total * 0.85);
        made.push(
          { id: `cue-${nextCueId++}`, positionMs: loopAt, outMs: loopAt + fourBeats, letter: "", memory: true, colour: null },
          { id: `cue-${nextCueId++}`, positionMs: activeAt, outMs: activeAt + fourBeats, letter: "", memory: true, activeLoop: true, colour: null },
        );
      }
    }
    cueStore.set(trackId, made);
    return made;
  };
  /** The row's badges follow its cues, in slot order as the backend sends them. */
  const syncRow = (trackId: string) => {
    const row = all[Number.parseInt(trackId, 10) - 100000];
    if (!row) return;
    const memory = cuesOf(trackId).filter(cue => cue.memory);
    row.memoryCues = memory.map(cue => cue.positionMs);
    // As the backend: each memory cue's `Color`, 255 for none, and nothing
    // when none has one.
    const colours = rowMemoryCueColours(memory.map((cue) => cue.colour));
    if (colours) row.memoryCueColours = colours;
    else delete row.memoryCueColours;
    row.hotCues = cuesOf(trackId)
      .filter((cue) => !cue.memory)
      .sort((a, b) => a.letter.localeCompare(b.letter))
      .map((cue) => [cue.letter, cue.positionMs, cue.colour, cue.outMs > cue.positionMs]);
  };
  const findCue = (id: string): { track: string; cue: Cue } | null => {
    for (const [track, list] of cueStore) {
      const cue = list.find((c) => c.id === id);
      if (cue) return { track, cue };
    }
    return null;
  };
  const cuesChanged = <T>(track: string, value: T): Promise<T> => {
    syncRow(track);
    for (const listener of cueListeners) listener(track);
    return wait(value);
  };
  // The shape a refused command arrives in: an `Error` whose `kind` is the
  // `AppErrorDto` kind, so a caller can tell a read-only refusal from a bug.
  const failed = (kind: AppErrorDto["kind"], message: string) =>
    Promise.reject(Object.assign(new Error(message), { kind }));
  const refuse = (message: string) => failed("readOnly", message);
  const pathMappings = createMockPathMappings();
  /** Runs a synchronous mock step, turning a throw into a rejection. */
  const settle = <T,>(step: () => T): Promise<T> => {
    try { return wait(step()); } catch (error) { return Promise.reject(error instanceof Error ? error : new Error(String(error))); }
  };
  // An Undo or Redo refused because what it would write changed since, in
  // the real backend's words.
  const historyConflict = (action: "undo" | "redo", label: string, reason: unknown) =>
    failed("conflict", `Can't ${action} ${label}: ${reason instanceof Error ? reason.message : String(reason)}. The newer change was kept.`);
  const notFound = (message: string) => failed("notFound", message);

  /*
   * The mock deck.
   *
   * `startClock` is a chain of timeouts rather than an interval: an interval
   * that outlives the page keeps firing, and the engine's own ticker likewise
   * stops the moment nothing is playing.
   */
  const SAMPLE_RATE = 44_100;
  const TICK_MS = 100;
  const deckA = {
    frames: 0, totalFrames: 0, generation: 0, playing: false, loaded: false, loadId: 0,
    tempo: 1, masterTempo: false, keyShift: 0, startInFrames: 0,
    loopInFrames: 0, loopOutFrames: 0, looping: false, startsAt: 0,
    activeInFrames: 0, activeOutFrames: 0, activeFired: false, autoLooping: false,
  };
  // Deck B holds its own tempo and key lock even though a browser has no
  // audio to apply them to: a control that snapped back on the next tick would
  // read as a broken one, and the deck it stands for does keep them.
  const deckB = {
    frames: 0, totalFrames: 0, generation: 0, playing: false, loaded: false, loadId: 0,
    tempo: 1, masterTempo: false, keyShift: 0, startInFrames: 0,
    loopInFrames: 0, loopOutFrames: 0, looping: false, startsAt: 0,
    activeInFrames: 0, activeOutFrames: 0, activeFired: false, autoLooping: false,
  };
  /** The deck that a command names. */
  const deckOf = (deck: DeckId) => (deck === "a" ? deckA : deckB);
  const loadedSources: Partial<Record<DeckId, { path: string; track: string; request: number }>> = {};
  /** The beat of the track on each deck, in seconds, or 0 for none. */
  const deckBeat = { a: 0, b: 0 };
  // Where each deck is, for an end-to-end test that compares the two.
  if (typeof window !== "undefined") {
    (window as unknown as {
      __deckSeconds: () => {
        a: number; aNow: number; aLoopIn: number; aLoopOut: number;
        b: number; beat: number; beatA: number; looping: boolean; loopingA: boolean; playingB: boolean;
      };
    }).__deckSeconds = () => ({
      a: deckA.frames / SAMPLE_RATE,
      aLoopIn: deckA.loopInFrames / SAMPLE_RATE,
      aLoopOut: deckA.loopOutFrames / SAMPLE_RATE,
      // A's head brought up to now rather than to the last tick, for a test
      // that times a jump against a busy runner's late ticks.
      aNow: (deckA.frames + (deckA.playing ? Math.max(0, performance.now() - Math.max(clockAt, deckA.startsAt)) / 1000 * SAMPLE_RATE : 0)) / SAMPLE_RATE,
      b: deckB.frames / SAMPLE_RATE,
      beat: deckBeat.b,
      beatA: deckBeat.a,
      looping: deckB.looping,
      loopingA: deckA.looping,
      playingB: deckB.playing,
    });
  }
  const deckTickListeners = new Set<(tick: Tick) => void>();
  const deckEventListeners = new Set<(event: DeckEvent) => void>();
  let clock: ReturnType<typeof setTimeout> | null = null;
  let clockAt = 0;

  /*
   * The preview player: its own clock, kept as a start time and an offset
   * rather than a ticking timer, because nothing listens to it — the
   * interface asks where it is.
   */
  const previewed = { track: null as string | null, playing: false, positionMs: 0, durationMs: 0, since: 0 };
  const previewNow = (): number => {
    if (!previewed.playing) return previewed.positionMs;
    const at = previewed.positionMs + (performance.now() - previewed.since);
    if (at < previewed.durationMs) return at;
    // Played to the end: it stops there, as the engine's deck does.
    previewed.playing = false;
    previewed.positionMs = previewed.durationMs;
    return previewed.positionMs;
  };
  /** Stops the preview where it is: `previewStop`, and what a deck's load or Play does. */
  const stopPreviewed = (): void => {
    previewed.positionMs = previewNow();
    previewed.playing = false;
  };

  /** The master level, which a browser can hold even with nothing to apply it to. */
  // −1 dB, the knob at 10: what the engine starts at.
  let master = 0.891_250_9;

  /** The master limiter, likewise. */
  let limiter: Limiter = { enabled: false, inputGainDb: -4, ceilingDb: 0, releaseMs: 250 };

  const preferencesRequestListeners = new Set<(what: PreferencesRequest) => void>();

  /** Who is told how the pretend download is going. */
  const updateProgressListeners = new Set<(progress: UpdateProgress) => void>();
  let updateReady: UpdateReady | null = null;

  // The mock's head stops exactly on the last frame, so standing there
  // stopped is having played to the end.
  const ended = (deck: typeof deckA): boolean =>
    !deck.playing && deck.loaded && deck.totalFrames > 0 && deck.frames >= deck.totalFrames;
  const tick = (): Tick => ({
    a: { ...deckA, ended: ended(deckA) },
    b: { ...deckB, ended: ended(deckB) },
    sampleRate: SAMPLE_RATE,
    // A browser has no audio callback, so there is nothing to meter. Zero is
    // the truth here rather than a placeholder: nothing is coming out.
    peakLeft: 0,
    peakRight: 0,
    master,
    reduction: 0,
    // The mock stands in for the build that ships, which carries Rubber Band.
    shiftsKey: true,
  });

  const sendTick = () => {
    const now = tick();
    for (const listener of deckTickListeners) listener(now);
  };

  const stopClock = () => {
    if (clock !== null) clearTimeout(clock);
    clock = null;
  };

  const startClock = () => {
    if (clock !== null) return;
    clockAt = performance.now();
    const step = () => {
      clock = null;
      const now = performance.now();
      for (const deck of [deckA, deckB]) {
        if (!deck.playing) continue;
        // A held start (see `deckPlayAfter`) or a move counts from then, not from the last step.
        const from = Math.max(clockAt, deck.startsAt);
        if (now <= from) continue;
        const previous = deck.frames;
        deck.frames = Math.min(deck.frames + Math.round(((now - from) / 1000) * SAMPLE_RATE), deck.totalFrames);
        if (!deck.looping && !deck.activeFired && deck.activeOutFrames > deck.activeInFrames &&
          previous <= deck.activeInFrames && deck.frames >= deck.activeInFrames) {
          deck.loopInFrames = deck.activeInFrames;
          deck.loopOutFrames = deck.activeOutFrames;
          deck.looping = true;
          deck.autoLooping = true;
          deck.activeFired = true;
        }
        // Inside a loop the head rounds at the out point, as the deck does.
        if (deck.looping && deck.loopOutFrames > deck.loopInFrames && deck.frames >= deck.loopOutFrames) {
          deck.frames = deck.loopInFrames + ((deck.frames - deck.loopOutFrames) % (deck.loopOutFrames - deck.loopInFrames));
        }
        if (deck.frames >= deck.totalFrames) deck.playing = false;
      }
      clockAt = now;
      sendTick();
      if (deckA.playing || deckB.playing) clock = setTimeout(step, TICK_MS);
    };
    clock = setTimeout(step, TICK_MS);
  };

  const importListeners = new Set<(progress: ExportProgress) => void>();
  const wait = <T>(value: T): Promise<T> =>
    latency > 0 ? new Promise((r) => setTimeout(() => r(value), latency)) : Promise.resolve(value);

  /** LINK in a browser: off, with nothing to run it on. */
  // The mock's tempo-master state, mutable so the master controls do
  // something in the browser.
  const mockMaster = { on: false, bpm: 120 };
  const linkOff = (): LinkStatus => ({
    on: false,
    problem: null,
    interface: null,
    players: [],
    interfaces: [
      { name: "en0", address: "192.168.1.14", adapter: "Wi-Fi", connection: "wireless" },
      { name: "en11", address: "192.168.2.14", adapter: "USB Ethernet", connection: "wired" },
    ],
    master: false,
    masterBpm: mockMaster.bpm,
    state: "off",
    number: null,
  });

  /** A network to look at, from `?link=`; null in a plain browser. */
  const linkMode = readLinkFromUrl();
  const mockPeers: LinkPeerSeen[] = [
    { number: 1, name: "CDJ-3000", kind: "player", address: "192.168.1.152" },
    { number: 2, name: "CDJ-3000", kind: "player", address: "192.168.1.153" },
    { number: 33, name: "DJM-V5", kind: "mixer", address: "192.168.1.155" },
  ];
  const mockLinkOn = (): LinkStatus => ({
    on: true,
    problem: null,
    interface: { name: "en0", address: "192.168.1.14" },
    interfaces: [{ name: "en0", address: "192.168.1.14" }],
    players: [
      {
        number: 1,
        name: "CDJ-3000",
        kind: "player",
        address: "192.168.1.152",
        loaded: { id: "1", title: "GIN AND TONIC (Extended Mix)", artist: "DONT BLINK" },
        playing: true,
        master: true,
        sync: false,
        cued: false,
        linkCue: false,
        mounted: true,
      },
      { number: 2, name: "CDJ-3000", kind: "player", address: "192.168.1.153", loaded: null, playing: false, master: false, sync: false, cued: false, linkCue: false, mounted: true },
      { number: 33, name: "DJM-V5", kind: "mixer", address: "192.168.1.155", loaded: null, playing: false, master: false, sync: false, cued: false, linkCue: false, mounted: false },
    ],
    master: mockMaster.on,
    masterBpm: mockMaster.bpm,
    state: "up",
    number: 17,
  });
  const mockLinkStatus = (): LinkStatus => {
    if (linkMode === "on") return mockLinkOn();
    if (linkMode === "blocked") {
      return { ...linkOff(), problem: "rekordbox is running and holds the link ports. Quit it to turn LINK on." };
    }
    return linkOff();
  };

  const backups = new Map<string, Backup>();
  let backupDirectory = "/mock/backups";
  let backupSizes: BackupSizes | null = null;
  let backupProgress: BackupProgress = { running: false, phase: "", copiedBytes: 0, totalBytes: 0, error: null, path: null };
  const saveBackup = () => {
    const createdAt = Date.now();
    const date = new Date(createdAt);
    const pad = (value: number) => String(value).padStart(2, "0");
    const name = `rbexport-${date.getFullYear()}${pad(date.getMonth() + 1)}${pad(date.getDate())}-${pad(date.getHours())}${pad(date.getMinutes())}.zip`;
    const path = `${backupDirectory}/${name}`;
    if (backups.has(path)) throw new Error("A backup for this minute already exists. Try again in the next minute.");
    backups.set(path, { path, name, createdAt, includesAnalysis: true, includesArtwork: true, bytes: new Blob([JSON.stringify(all)]).size });
    return path;
  };

  return {
    rekordboxBrowseSettings: () => Promise.resolve(null),
    rekordboxViewColors: () => Promise.resolve({ hotCueColorType: null, waveformColorType: null }),
    setHotCueColor: () => Promise.resolve(),
    librarySummary: () =>
      ready
        ? wait<LibrarySummary>({
            trackCount: all.length,
            playlistCount: tree.filter((n) => n.kind === "playlist").length,
            readOnly: !(options.writable ?? readFlagFromUrl("writable")),
            dbVersion: null,
          })
        : notReady(),
    disableReadOnly: () => Promise.reject(new Error("Set RBX_DISABLE_READ_ONLY before launching rbxport to enable this override.")),
    rememberScreenAssets: () => Promise.resolve(),

    // A copy, like the real backend: handing out the internal array lets a
    // caller mutate the backend's own state, and makes a list captured before
    // an edit appear to have changed by itself.
    playlistTree: () => (ready ? wait(tree.map((node) => ({ ...node }))) : notReady()),
    playlistTreeSnapshot: () => (ready ? wait({ nodes: tree.map((node) => ({ ...node })), context: playlistContext }) : notReady()),

    openView: (spec: ViewSpec) => {
      // Every real command goes through `state.library()?`, so none of them
      // answer before the library is up. A mock that served rows while the
      // summary was still failing would not be standing in for anything.
      if (!ready) return notReady();
      if (spec.source.kind === "device") {
        const q = fold(spec.query.trim());
        let rows: RowDto[];
        try {
          rows = stickLibraries.rows(spec.source.path, spec.source.format, spec.source.playlist)
            .filter((row) => q === "" || matchesSearch(row, q, spec.searchField ?? "all"));
        } catch (error) {
          return Promise.reject(error instanceof Error ? error : new Error(String(error)));
        }
        if (spec.sort !== "trackNo") {
          rows.sort((x, y) => {
            const c = compare(x, y, spec.sort);
            return spec.descending ? -c : c;
          });
        } else if (spec.descending) {
          rows.reverse();
        }
        const viewId = nextViewId++;
        folderViews.set(viewId, rows);
        return wait<ViewHandle>({ viewId, len: rows.length, gen: 1 });
      }
      if (spec.source.kind === "folder") {
        const folder = spec.source.path;
        const q = fold(spec.query.trim());
        const rows = (EXPLORER_FILES.get(folder) ?? [])
          .map((entry, at) =>
            typeof entry === "number"
              ? { ...(all[entry] ?? looseRow(folder, "", at + 1)), trackNo: at + 1 }
              : looseRow(folder, entry, at + 1),
          )
          .filter((row) => q === "" || matchesSearch(row, q, spec.searchField ?? "all"));
        if (spec.sort !== "trackNo") {
          rows.sort((x, y) => {
            const c = compare(x, y, spec.sort);
            return spec.descending ? -c : c;
          });
        } else if (spec.descending) {
          rows.reverse();
        }
        const viewId = nextViewId++;
        folderViews.set(viewId, rows);
        return wait<ViewHandle>({ viewId, len: rows.length, gen: 1 });
      }
      // Number playlist occurrences before narrowing them, as the native
      // index does: a search for entry 88 must still display 88, including
      // when the same track occurs more than once in the playlist.
      let order = candidatesFor({ ...spec, query: "" }).map((row, position) => ({ row, trackNo: position + 1 }));
      const query = fold(spec.query.trim());
      if (query) order = order.filter(({ row }) => all[row] && matchesSearch(all[row], query, spec.searchField ?? "all"));
      const filter = spec.filter;
      if (filter) {
        order = order.filter(({ row: i }) => {
          const row = all[i];
          return row ? passesFilter(row, colors[i] ?? 0, filter, detailsOf(row).myTags, myTagCategories) : false;
        });
      }

      const rows = all;
      // `trackNo` is not a column to rank by: it means "leave them in the
      // order this view produced them", which for a playlist is its
      // membership — the order somebody dragged them into. Ranking by the
      // row's own stored number put the collection's order back instead, so
      // a reordered playlist came out looking untouched.
      const sorted =
        spec.sort === "trackNo"
          ? (spec.descending ? order.reverse() : order)
          : order.sort((x, y) => {
              const rx = rows[x.row];
              const ry = rows[y.row];
              if (!rx || !ry) return 0;
              const c = compare(rx, ry, spec.sort);
              return spec.descending ? -c : c;
            });

      const viewId = nextViewId++;
      views.set(viewId, {
        order: Uint32Array.from(sorted.map(({ row }) => row)),
        ...(spec.source.kind === "playlist" ? { trackNos: Uint32Array.from(sorted.map(({ trackNo }) => trackNo)) } : {}),
        gen: 1,
      });
      // The whole playlist, as the backend tallies it: a search narrows the
      // rows, not the status bar's total.
      const totals = spec.source.kind === "playlist"
        ? candidatesFor({ ...spec, query: "" }).reduce((sum, i) => {
          const row = all[i];
          const size = row?.extra?.size;
          return {
            tracks: sum.tracks + 1,
            seconds: sum.seconds + (row?.durationSec ?? 0),
            bytes: sum.bytes + (typeof size === "number" ? size : 0),
          };
        }, { tracks: 0, seconds: 0, bytes: 0 })
        : undefined;
      return wait<ViewHandle>({ viewId, len: sorted.length, gen: 1, ...(totals ? { totals } : {}) });
    },

    fetchRows: (viewId, offset, len, extraColumns = []) => {
      const project = (row: RowDto): RowDto => {
        const { extra, ...base } = row;
        const dateLabels: Record<string, string> = {};
        for (const key of extraColumns) {
          if (key === "dateAdded" || key === "releaseDate") dateLabels[key] = formatShortDate(row[key]);
          else if (key === "dateCreated") dateLabels[key] = formatShortDate(typeof extra?.[key] === "string" ? extra[key] : "");
          else if (key === "fileCreated") dateLabels[key] = formatEpochDate(typeof extra?.[key] === "number" ? extra[key] : null);
        }
        base.dateLabels = dateLabels;
        if (extraColumns.length === 0) return base;
        const fields = Object.fromEntries(extraColumns.flatMap((key) =>
          extra?.[key] === undefined ? [] : [[key, extra[key]]]));
        if (typeof fields.location === "string" && !row.id.startsWith("file:")) {
          const shown = pathMappings.shown(fields.location);
          fields.location = shown.path;
          if (shown.mappedRoot) fields.locationMappedRoot = shown.mappedRoot;
        }
        return { ...base, extra: fields };
      };
      const folder = folderViews.get(viewId);
      if (folder) return wait(folder.slice(Math.max(0, offset), Math.max(0, offset) + len).map(project));
      const view = views.get(viewId);
      if (!view) return Promise.reject(new Error(`unknown view ${viewId}`));
      const out: RowDto[] = [];
      const end = Math.min(view.order.length, offset + len);
      for (let i = Math.max(0, offset); i < end; i++) {
        const row = all[view.order[i] ?? 0];
        // A playlist keeps its own stored track order when sorted or filtered;
        // every other view numbers the visible rows.
        if (row) out.push(project({ ...row, trackNo: view.trackNos?.[i] ?? i + 1 }));
      }
      return wait(out);
    },

    trackWaveform: (trackId: string, kind: WaveformKind, window) => {
      // Three bytes a column — low, mid, high band energy — which is what the
      // real backend serves from `PWV6` and `PWV7`. Synthesising the old
      // one-byte `PWAV` shape here drew the bands from garbage.
      const index = Number.parseInt(trackId, 10) - 100000;
      const row = all[index];
      const reached = drawn.get(trackId);
      if (!row || (row.analysed === 0 && reached === undefined)) return wait(new Uint8Array());
      const rnd = mulberry32(index + 1);
      // The overview tags are 1,200 columns for any track; the detail ones
      // are far denser.
      const detail = kind === "bandsDetail" || kind === "monoDetail" || kind === "colourDetail";
      const columns = detail ? 12_000 : 1200;
      // Each palette's tag in its own layout, from the same three bands, so
      // a palette switch shows the same track drawn another way.
      const stride = kind === "mono" || kind === "monoDetail" ? 1
        : kind === "colour" ? 6
          : kind === "colourDetail" ? 2
            : 3;
      const out = new Uint8Array(columns * stride);
      // A drawing has the columns it has decoded and silence after them.
      const heard = reached === undefined ? columns : Math.floor(reached * columns);
      for (let i = 0; i < heard; i++) {
        const at = i / columns;
        // A shape with quiet intros and outros, so the overview reads as a
        // track rather than a block.
        const envelope = Math.min(1, Math.min(at, 1 - at) * 6) * (0.55 + 0.45 * Math.abs(Math.sin(at * Math.PI * 5)));
        const jitter = 0.75 + rnd() * 0.25;
        const low = Math.round(envelope * jitter * 110);
        const mid = Math.round(envelope * jitter * 70);
        // Highs are sparse, which is what puts the bright core in the middle.
        const high = Math.round(envelope * (rnd() > 0.7 ? rnd() * 45 : rnd() * 8));
        const height = Math.max(low, mid, high);
        const base = i * stride;
        if (stride === 3) {
          out[base] = low;
          out[base + 1] = mid;
          out[base + 2] = high;
        } else if (stride === 1) {
          // Five bits of height, three of whiteness from how much is highs.
          out[base] = (Math.round((height / 127) * 31) & 0x1f) | (Math.min(7, Math.round((high / 45) * 7)) << 5);
        } else if (stride === 6) {
          // Height, then red green blue as mid high low.
          out[base] = height;
          out[base + 3] = mid;
          out[base + 4] = high;
          out[base + 5] = low;
        } else {
          const word = (Math.min(7, mid >> 4) << 13) | (Math.min(7, high >> 3) << 10) | (Math.min(7, low >> 4) << 7)
            | ((Math.round((height / 127) * 31) & 0x1f) << 2);
          out[base] = word >> 8;
          out[base + 1] = word & 0xff;
        }
      }
      if (!window) return wait(out);
      const first = Math.min(window.from, columns) * stride;
      const len = Math.min(window.len, columns - window.from) * stride;
      return wait(out.subarray(first, first + Math.max(0, len)));
    },

    viewIdsInRange: (viewId, from, to) => {
      const [lo, hi] = from <= to ? [from, to] : [to, from];
      const folder = folderViews.get(viewId);
      if (folder) return wait(folder.slice(Math.max(0, lo), hi + 1).map((row) => row.id));
      const view = views.get(viewId);
      if (!view) return Promise.reject(new Error(`unknown view ${viewId}`));
      const out: string[] = [];
      for (let i = Math.max(0, lo); i <= Math.min(view.order.length - 1, hi); i++) {
        const row = all[view.order[i] ?? 0];
        if (row) out.push(row.id);
      }
      return wait(out);
    },
    trackPcmWaveform: (_trackId: string, _fromMs: number, _toMs: number, columns: number) => {
      // A deterministic stereo peak envelope for the browser build. The real
      // backend seeks into the source file and returns min/max pairs.
      const count = Math.max(1, Math.min(columns, 7500));
      const out = new Uint8Array(count * 8);
      const view = new DataView(out.buffer);
      for (let i = 0; i < count; i++) {
        const left = Math.sin(i * 0.19) * (0.15 + 0.55 * Math.abs(Math.sin(i * 0.013)));
        const right = Math.sin(i * 0.23 + 0.7) * (0.13 + 0.52 * Math.abs(Math.sin(i * 0.011)));
        const spread = 0.08 + 0.11 * Math.abs(Math.sin(i * 0.071));
        const clamp = (value: number) => Math.max(-1, Math.min(value, 1));
        view.setInt16(i * 8, Math.round(clamp(left - spread) * 32767), true);
        view.setInt16(i * 8 + 2, Math.round(clamp(left + spread) * 32767), true);
        view.setInt16(i * 8 + 4, Math.round(clamp(right - spread) * 32767), true);
        view.setInt16(i * 8 + 6, Math.round(clamp(right + spread) * 32767), true);
      }
      return wait(out);
    },

    edits,

    // The track's grid as the store holds it — a steady grid at the row's
    // own BPM until the GRID panel edits it — so the detail waveform has
    // beats to draw without an analysis file behind it. Encoded as the
    // backend encodes it: seven bytes a beat, milliseconds, the beat's
    // number, then the tempo there x100.
    trackBeats: (trackId, source) => {
      const held = gridOf(trackId, source);
      if (!held) return wait(new Uint8Array());
      const bytes = new Uint8Array(held.beats.length * 7);
      const view = new DataView(bytes.buffer);
      held.beats.forEach((beat, n) => {
        view.setUint32(n * 7, beat.timeMs, true);
        view.setUint8(n * 7 + 4, beat.number);
        view.setUint16(n * 7 + 5, beat.tempoX100, true);
      });
      return wait(bytes);
    },
    anyAnalysisLocked: (ids) => wait(ids.some(id => analysisLocks.has(id))),
    anyAnalysisUnlocked: (ids) => wait(ids.some(id => all.some(row => row.id === id) && !analysisLocks.has(id))),
    gridState: (trackId, source) => {
      const held = gridOf(trackId, source);
      if (held) return wait(gridStateOf(held, trackId));
      if (!source && all.some(row => row.id === trackId)) return wait(analysisLockOnlyState(trackId));
      return notFound("That track has no beat grid.");
    },

    // The memory cue and the row's own hot cues, so the player's markers and
    // list agree with the badges on the row that was loaded. A copy, ordered
    // by position as the index orders them, so an edit cannot reach the store.
    trackCues: (trackId) =>
      wait(cuesOf(trackId).map((cue) => ({ ...cue })).sort((a, b) => a.positionMs - b.positionMs)),

    // A plausible structure, so the phrase bar can be driven without an
    // analysis file: a real track's phrases tile it end to end.
    trackPhrases: (trackId) => {
      const index = Number.parseInt(trackId, 10) - 100000;
      const row = all[index];
      if (!row || row.analysed === 0) return wait([]);
      const total = row.durationSec * 1000;
      const shape = [
        "INTRO 2", "CHORUS 1", "DOWN", "UP 1", "UP 3", "CHORUS 1",
        "DOWN", "UP 1", "CHORUS 1", "DOWN", "OUTRO",
      ];
      return wait(
        shape.map((label, i) => ({
          beat: i * 32,
          timeMs: Math.round((total * i) / shape.length),
          kind: i,
          label,
        })),
      );
    },

    // Vocals over the middle two thirds, so the strip has something to draw.
    trackVocals: (trackId) => {
      const index = Number.parseInt(trackId, 10) - 100000;
      const row = all[index];
      if (!row || row.analysed === 0) return wait(new Uint8Array());
      const out = new Uint8Array(1200);
      for (let i = 0; i < out.length; i++) {
        const at = i / out.length;
        out[i] = at > 0.25 && at < 0.85 && Math.floor(at * 40) % 3 !== 0
          ? 1 + Math.floor(at * 40) % 4 : 0;
      }
      return wait(out);
    },

    // No filesystem in a browser, so nothing is written — but the counts are
    // answered so the device panel's reporting can be driven end to end.
    exportPlaylist: (playlistId, destination, defaults, deleteUnlistedMusic) => {
      const device = devices.find((d) => d.path === destination);
      if (!device) {
        // The counts are still answered for a path no mock stick is at, so
        // a script's export can be driven end to end.
        const tracks = playlistSize(playlistId);
        return wait({
          tracks, playlists: 1, bytesCopied: tracks * 8_000_000, analysisFiles: tracks,
          reused: 0, removed: 0, tracksAdded: tracks, tracksUpdated: 0, playlistsAdded: 1, playlistsRemoved: 0, skipped: [], failed: [], verified: true,
        });
      }
      // Added beside what the stick holds, as rekordbox's Export Playlist
      // adds one (#304); only the Sync Manager's SYNC replaces the selection.
      const held = (syncSelections.get(destination) ?? []).map(p => p.libraryId);
      return mockExport(destination, () => writeTo(device, held.includes(playlistId) ? held : [...held, playlistId], defaults, deleteUnlistedMusic));
    },
    exportTracksToDevice: (tracks, destination, defaults) => {
      const device = devices.find((d) => d.path === destination);
      if (!device) return Promise.reject(new Error("That device is no longer connected."));
      const loose = looseTracks.get(destination) ?? new Set<string>();
      for (const track of tracks) loose.add(track);
      looseTracks.set(destination, loose);
      return mockExport(destination, () => writeTo(device, (syncSelections.get(destination) ?? []).map(p => p.libraryId), defaults));
    },

    // No windows in a browser: the shell draws the manager over itself.
    openReportWindow: () => wait(false),
    reportAttachment: () => wait("System information\nBrowser preview\n\nApplication log\nNo application log available.\n"),
    openReportAttachment: () => Promise.reject(new Error("Opening the text editor requires the desktop app.")),
    openSyncWindow: () => wait(false),
    openMissingFiles: () => wait(false),
    onMissingFilesRequested: () => () => {},
    missingFilesReady: () => wait(false),
    // Stick after stick, each announced before and after, as the real run
    // is. A destination that is not a mock device is a stick that was
    // pulled: its entry carries the error and the others their reports.
    syncDevices: async (playlists, destinations, defaults, automatic, ejectAfterSync, deleteUnlistedMusic) => {
      if (playlists.length === 0) throw new Error("That playlist has no tracks to export.");
      const reports = [];
      for (const path of destinations) {
        const tell = (state: SyncProgress["state"]) => {
          for (const listener of syncProgressListeners) listener({ path, state });
        };
        tell("writing");
        cancelledExports.delete(path);
        tellExport(path, "copying");
        await wait(undefined);
        tellExport(path, "copying", 50);
        await wait(undefined);
        const device = devices.find((d) => d.path === path);
        if (cancelledExports.has(path)) {
          tellExport(path, "cancelled");
          tell("failed");
          reports.push({ path, error: "Export stopped." });
          continue;
        }
        if (device) {
          const report = writeTo(device, playlists, defaults, deleteUnlistedMusic);
          const ejected = Boolean(ejectAfterSync && report.verified && report.skipped.length === 0 && report.failed.length === 0);
          if (ejected) {
            tell("ejecting");
            devices.splice(devices.indexOf(device), 1);
          }
          reports.push({ path, report, ejected });
          if (automatic) autoSync.add(path);
          else if (automatic === false) autoSync.delete(path);
          tell("done");
          tellExport(path, "done", 100);
        } else {
          reports.push({ path, error: "That device is no longer connected." });
          tell("failed");
          tellExport(path, "failed");
        }
      }
      return reports;
    },
    // Synthetic sizes, but the same deduplication and peak/net distinction.
    estimateSync: (playlists, destinations) => wait(destinations.map((path) => {
      const selected = new Set(playlists.flatMap(membersOf));
      const device = devices.find(d => d.path === path);
      const kept = device?.export?.ours ? Math.min(device.export.tracks, selected.size) : 0;
      const newTracks = selected.size - kept;
      const copyBytes = newTracks * 8_000_000;
      const databaseBytes = 256 * 1024;
      const netAdditionalBytes = copyBytes;
      const peakBytes = copyBytes + databaseBytes + 64 * 1024;
      return {
        path, copyBytes, reuseBytes: kept * 8_000_000, freeBytes: 0, tracksNew: newTracks, tracksChanged: 0,
        tracksKept: kept, tracksRemoved: 0, tracksMissing: 0, approximate: true,
        netAdditionalBytes, peakBytes, databaseBytes, assetBytes: 0,
        projectedFreeBytes: device ? Math.max(0, device.freeBytes - netAdditionalBytes) : null,
        enoughSpace: device ? device.freeBytes >= peakBytes : null,
        unknownSize: !device,
      };
    })),
    validateExportFiles: () => wait([]),
    smartRule: (playlist) => wait(smartRules.get(playlist) ?? { logic: "all", conditions: [] }),
    importUsb: () => Promise.resolve({ tracks: 0, histories: 0, settings: 0, ratings: 0, skipped: 0, unchanged: 0 }),
    ejectDevice: async (path, volumeId) => {
      const index = devices.findIndex(device => device.path === path && (!volumeId || device.volumeId === volumeId));
      if (index < 0) throw new Error("That device is no longer connected.");
      devices.splice(index, 1);
      await wait(undefined);
    },
    formatDevice: async (path, layout) => {
      const device = devices.find(d => d.path === path);
      if (!device) throw new Error("That device is no longer connected.");
      formattedAs.set(path, layout === "fat32" ? "FAT32" : "HFS+");
      device.freeBytes = device.totalBytes;
      device.export = null;
      deviceLibraries.delete(path);
      syncSelections.delete(path);
      await wait(undefined);
    },
    deviceSyncState: (path) => {
      if (!devices.some((d) => d.path === path)) {
        return Promise.reject(new Error("That device is no longer connected."));
      }
      return wait({
        selected: (syncSelections.get(path) ?? []).map((p) => ({ ...p })),
        onDevice: [...(deviceLibraries.get(path) ?? [])],
        libraries: ["Device Library", "OneLibrary"].map(name => ({ name, nodes: (deviceLibraries.get(path) ?? []).map((name, i) => ({ id: String(i+1), parentId: "0", name, folder: false })) })),
        automatic: autoSync.has(path),
      });
    },
    onSyncProgress: (listener) => {
      syncProgressListeners.add(listener);
      return () => {
        syncProgressListeners.delete(listener);
      };
    },

    // One device, so the panel has something to show. A browser cannot see a
    // real volume; the app asks the OS.
    listDevices: () => wait(devices.map((device) => ({ ...device, fileSystem: formattedAs.get(device.path) ?? "FAT32" }))),
    onImportProgress: (listener) => { importListeners.add(listener); return () => { importListeners.delete(listener); }; },
    onExportProgress: (listener) => { exportListeners.add(listener); return () => { exportListeners.delete(listener); }; },
    exportProgress: () => wait([...exportJobs.values()]),
    cancelExport: (path) => { cancelledExports.add(path); return Promise.resolve(); },
    // A browser opens the address itself.
    openUrl: (url) => {
      window.open(url, "_blank", "noopener");
      return wait(undefined);
    },
    backupDirectory: () => wait(backupDirectory),
    openBackupDirectory: () => wait(undefined),
    backupSizes: (refresh = false) => {
      if (!backupSizes || refresh || Date.now() - backupSizes.updatedAt >= 7 * 24 * 60 * 60 * 1000) backupSizes = { updatedAt: Date.now(), trackCount: all.length, artwork: 8 * 1024 ** 2, vocals: 2 * 1024 ** 2, database: 48 * 1024 ** 2, waveforms: 240 * 1024 ** 2,
        cues: 8 * 1024 ** 2, beatGrids: 16 * 1024 ** 2, phrases: 4 * 1024 ** 2, other: 2 * 1024 ** 2 };
      return wait({ ...backupSizes });
    },
    getPathMappings: () => wait(pathMappings.getPathMappings()),
    discoverPathRoots: (parent) => wait(pathMappings.discoverPathRoots(parent)),
    previewPathMappings: (rules) => wait(pathMappings.previewPathMappings(rules)),
    savePathMappings: (rules) => settle(() => pathMappings.savePathMappings(rules)),
    planMappedPathWrite: () => wait(pathMappings.planMappedPathWrite()),
    writeMappedPaths: (request) => settle(() => {
      // A read-only library refuses it, as the real command does.
      if (!(options.writable ?? readFlagFromUrl("writable"))) throw Object.assign(new Error("Editing is locked while rekordbox is running. Quit rekordbox to enable editing."), { kind: "readOnly" });
      return pathMappings.writeMappedPaths(request);
    }),
    listBackups: () => wait([...backups.values()].filter(backup => backup.path.startsWith(`${backupDirectory}/rbexport-`) && backup.name.endsWith(".zip")).map(backup => ({ ...backup })).sort((a, b) => b.createdAt - a.createdAt)),
    backUpLibrary: () => wait(saveBackup()),
    backupProgress: () => wait({ ...backupProgress }),
    cancelBackup: () => {
      if (backupProgress.running) backupProgress = { ...backupProgress, phase: "stopping" };
      return wait(undefined);
    },
    startBackup: () => {
      if (backupProgress.running) return refuse("A backup is already running.");
      backupProgress = { running: true, phase: "preparing", copiedBytes: 0, totalBytes: 100, error: null, path: null, currentItem: "Scanning analysis files" };
      setTimeout(() => { if (backupProgress.phase !== "stopping") backupProgress = { ...backupProgress, phase: "copying", copiedBytes: 50, currentItem: "Analysis files · USBANLZ/001/ANLZ0000.DAT" }; }, 300);
      setTimeout(() => {
        if (backupProgress.phase === "stopping") {
          backupProgress = { ...backupProgress, running: false, phase: "cancelled", currentItem: null };
          return;
        }
        try {
          const path = saveBackup();
          backupProgress = { ...backupProgress, running: false, phase: "complete", copiedBytes: 100, path, currentItem: null };
        } catch (e) {
          backupProgress = { ...backupProgress, running: false, phase: "failed", error: String(e), currentItem: null };
        }
      }, 1000);
      return wait(undefined);
    },
    setBackupDirectory: (directory) => {
      if (backupProgress.running) return refuse("Wait for the current backup to finish.");
      backupDirectory = directory;
      return wait(directory);
    },
    deleteBackup: (path) => {
      if (!backups.delete(path)) return notFound("Backup not found.");
      return wait(undefined);
    },
    // A browser cannot ask; the answer is yes, so the flow can be driven. A
    // test sets `window.__confirmAnswer = false` to answer Cancel instead, and
    // reads what was asked from `window.__confirmed`.
    // `window.__confirmTitles` keeps each question's title, and
    // `window.__confirmAnswers`, when set, answers question by question.
    confirm: (message, labels) => {
      const page = window as unknown as {
        __confirmAnswer?: boolean;
        __confirmAnswers?: boolean[];
        __confirmed?: string[];
        __confirmTitles?: (string | null)[];
        __confirmLabels?: (string | null)[];
      };
      (page.__confirmed ??= []).push(message);
      (page.__confirmTitles ??= []).push(labels?.title ?? null);
      (page.__confirmLabels ??= []).push(labels ? `${labels.yes}/${labels.no}` : null);
      const queued = page.__confirmAnswers?.shift();
      return Promise.resolve(queued ?? page.__confirmAnswer ?? true);
    },
    // A message box: what it said, in `window.__told`, as "title: text".
    tell: (message, title) => {
      const page = window as unknown as { __told?: string[] };
      (page.__told ??= []).push(`${title}: ${message}`);
      return wait(undefined);
    },

    // A deck that keeps time but makes no sound. The audio engine is Rust and
    // is not here, so this counts frames and emits the same ticks the engine
    // does; everything above it — the scrolling waveform, the cue point, the
    // readouts — then behaves in a browser exactly as it does in the app, and
    // can be tested. What a browser cannot do is make a noise.
    deckLoad: (deck, trackId, loadId) => {
      // A deck load stops the preview, as the app's does (#242).
      stopPreviewed();
      const d = deckOf(deck);
      const index = Number.parseInt(trackId, 10) - 100000;
      const row = all[index];
      // A missing file is refused before the deck changes, as the app's is.
      if ((fileMissing.get(trackId) ?? row?.missing) === true) return notFound("Load error. The file could not be found.");
      d.frames = 0;
      d.totalFrames = row ? row.durationSec * SAMPLE_RATE : 0;
      deckBeat[deck] = row && row.bpmX100 > 0 ? 6000 / row.bpmX100 : 0;
      d.playing = false;
      d.activeInFrames = 0;
      d.activeOutFrames = 0;
      d.activeFired = false;
      d.autoLooping = false;
      d.loaded = row !== undefined;
      d.loadId = row === undefined ? 0 : loadId;
      loadedSources[deck] = { path: String(row?.extra?.location ?? ""), track: trackId, request: loadId };
      d.generation += 1;
      if (!deckA.playing && !deckB.playing) stopClock();
      for (const listener of deckEventListeners) {
        listener({
          deck,
          loadId,
          totalFrames: d.totalFrames,
          sampleRate: SAMPLE_RATE,
          message: row ? null : "That track's file could not be found.",
        });
      }
      sendTick();
      return wait(undefined);
    },
    deckUnload: (deck) => {
      const d = deckOf(deck);
      d.loaded = false;
      d.playing = false;
      d.activeInFrames = 0;
      d.activeOutFrames = 0;
      d.activeFired = false;
      d.autoLooping = false;
      d.frames = 0;
      d.loadId = 0;
      if (!deckA.playing && !deckB.playing) stopClock();
      sendTick();
      return wait(undefined);
    },
    deckPlay: (deck) => {
      // A deck that plays stops the preview, as the app's does (#242).
      stopPreviewed();
      const d = deckOf(deck);
      if (!d.loaded) return wait(undefined);
      d.playing = true;
      // From now, not from the clock's last step: a deck that starts between
      // two steps has not been playing since the earlier one.
      d.startsAt = performance.now();
      startClock();
      return wait(undefined);
    },
    // The wait is a timer here rather than counted in output frames: a
    // browser has no callback to count them in, and the timing is only
    // ever judged by ear against a real device.
    deckPlayAfter: (deck, delayMs) => {
      stopPreviewed();
      const d = deckOf(deck);
      if (!d.loaded) return wait(undefined);
      d.playing = true;
      d.startsAt = performance.now() + Math.max(0, delayMs);
      startClock();
      return wait(undefined);
    },
    deckPause: (deck) => {
      const d = deckOf(deck);
      d.playing = false;
      if (!deckA.playing && !deckB.playing) stopClock();
      sendTick();
      return wait(undefined);
    },
    deckSeek: (deck, positionMs) => {
      const d = deckOf(deck);
      d.frames = Math.max(-5 * SAMPLE_RATE, Math.round((positionMs / 1000) * SAMPLE_RATE));
      if (d.frames < d.activeInFrames) d.activeFired = false;
      d.generation += 1;
      d.startsAt = Math.max(d.startsAt, performance.now());
      sendTick();
      return wait(undefined);
    },
    deckMove: (deck, byMs) => {
      const d = deckOf(deck);
      d.frames = Math.max(-5 * SAMPLE_RATE, d.frames + Math.round((byMs / 1000) * SAMPLE_RATE));
      d.generation += 1;
      sendTick();
      return wait(undefined);
    },
    deckMoveGrid: (deck, gridTimesMs, beats) => {
      const d = deckOf(deck);
      const grid = { times: Uint32Array.from(gridTimesMs), numbers: new Uint8Array(), tempos: new Uint16Array() };
      const targetMs = shiftByGridBeats(grid, d.frames / SAMPLE_RATE * 1000, beats);
      if (targetMs !== null) {
        d.frames = Math.round(targetMs / 1000 * SAMPLE_RATE);
        d.generation += 1;
        sendTick();
      }
      return wait(undefined);
    },
    deckSetLoop: (deck, inMs, outMs) => {
      const d = deckOf(deck);
      const from = Math.max(0, Math.round((inMs / 1000) * SAMPLE_RATE));
      const to = Math.max(0, Math.round((outMs / 1000) * SAMPLE_RATE));
      if (to <= from) return wait(undefined);
      d.loopInFrames = from;
      d.loopOutFrames = to;
      d.looping = true;
      d.autoLooping = false;
      if (d.frames >= to || d.frames < from) {
        d.frames = from;
        d.generation += 1;
        d.startsAt = Math.max(d.startsAt, performance.now());
      }
      sendTick();
      return wait(undefined);
    },
    deckMoveLoop: (deck, inMs, outMs, headByMs, gridTimesMs, beats) => {
      const d = deckOf(deck);
      const from = Math.max(0, Math.round((inMs / 1000) * SAMPLE_RATE));
      const to = Math.max(0, Math.round((outMs / 1000) * SAMPLE_RATE));
      const currentMs = d.frames / SAMPLE_RATE * 1000;
      const grid = { times: Uint32Array.from(gridTimesMs), numbers: new Uint8Array(), tempos: new Uint16Array() };
      const targetMs = shiftByGridBeats(grid, currentMs, beats) ?? currentMs + headByMs;
      const target = Math.round(targetMs / 1000 * SAMPLE_RATE);
      if (!d.looping || to <= from || to > d.totalFrames || target < from || target >= to) return wait(undefined);
      d.loopInFrames = from;
      d.loopOutFrames = to;
      d.looping = true;
      d.autoLooping = false;
      d.frames = target;
      d.generation += 1;
      d.startsAt = Math.max(d.startsAt, performance.now());
      sendTick();
      return wait(undefined);
    },
    deckSetActiveLoop: (deck, inMs, outMs) => {
      const d = deckOf(deck);
      const from = inMs === null ? 0 : Math.max(0, Math.round(inMs / 1000 * SAMPLE_RATE));
      const to = outMs === null ? 0 : Math.max(0, Math.round(outMs / 1000 * SAMPLE_RATE));
      if (d.activeInFrames === from && d.activeOutFrames === to) return wait(undefined);
      if (d.autoLooping) d.looping = false;
      d.autoLooping = false;
      d.activeInFrames = from;
      d.activeOutFrames = to > from ? to : 0;
      d.activeFired = false;
      sendTick();
      return wait(undefined);
    },
    deckLoopActive: (deck, on) => {
      const d = deckOf(deck);
      if (d.loopOutFrames <= d.loopInFrames) return wait(undefined);
      if (!on && d.looping && d.playing) {
        // The clock only steps ten times a second, but the deck wraps at the
        // out point the moment it gets there. Brought up to now first, so an
        // exit after the out point leaves the head where the deck had
        // wrapped it to, not past the end of the loop.
        const now = performance.now();
        const from = Math.max(clockAt, d.startsAt);
        if (now > from) {
          d.frames += Math.round(((now - from) / 1000) * SAMPLE_RATE);
          if (d.frames >= d.loopOutFrames) {
            d.frames = d.loopInFrames + ((d.frames - d.loopOutFrames) % (d.loopOutFrames - d.loopInFrames));
          }
          d.startsAt = now;
        }
      }
      d.looping = on;
      d.autoLooping = false;
      if (on) {
        d.frames = d.loopInFrames;
        d.generation += 1;
        d.startsAt = Math.max(d.startsAt, performance.now());
      }
      sendTick();
      return wait(undefined);
    },
    deckClearLoop: (deck) => {
      const d = deckOf(deck);
      d.loopInFrames = 0;
      d.loopOutFrames = 0;
      d.looping = false;
      d.autoLooping = false;
      sendTick();
      return wait(undefined);
    },
    // A browser has no audio, so a drag is a seek that follows the pointer:
    // the position moves, nothing is heard, and the visuals are the same.
    deckScrubBegin: () => wait(undefined),
    deckScrubTo: (deck, positionMs) => {
      const d = deckOf(deck);
      d.frames = Math.max(-5 * SAMPLE_RATE, Math.round((positionMs / 1000) * SAMPLE_RATE));
      d.startsAt = Math.max(d.startsAt, performance.now());
      sendTick();
      return wait(undefined);
    },
    setMasterLevel: (level) => {
      master = Math.min(Math.max(level, 0), 10 ** (2 / 20));
      sendTick();
      return wait(undefined);
    },
    // A browser has one output and no way to name it, so the list is empty
    // and the picker says so rather than inventing devices.
    audioDevices: () => wait({ devices: [], default: null, chosen: null }),
    setAudioDevice: () => wait(undefined),
    // Held and given back clamped as the engine would, so the controls in
    // Settings behave in a browser.
    // A browser has nothing to update, so this offers a pretend version two
    // releases on, with a changelog shaped like the real one, and its
    // download runs at a believable pace so the bar can be watched. Once
    // downloaded it stays downloaded, as the shell's does.
    setUpdateChannel: () => wait(undefined),
    checkForUpdate: () =>
      wait<UpdateCheck>({
        ready: updateReady,
        storeInstall: false,
        nixInstall: false,
        currentVersion: "0.4.0",
        version: "0.6.0",
        date: "2026-09-12T18:00:00Z",
        changes: [
          {
            version: "0.6.0",
            date: "2026-09-12",
            body:
              "## [0.6.0] — 2026-09-12\n\n### Added\n- The app checks for a newer version when it " +
              "starts, downloads it with a progress bar, and shows what changed since the version " +
              "running.\n\n### Fixed\n- A track dragged to a player carries a faded copy of its row.",
          },
          {
            version: "0.5.0",
            date: "2026-09-11",
            body:
              "## [0.5.0] — 2026-09-11\n\n### Added\n- The app icon is the rekordbox cube ring with a " +
              "feather in the middle.\n\n### Changed\n- The right-click menus list what rekordbox's do.",
          },
        ],
      }),
    readyUpdate: () => wait(updateReady),
    downloadUpdate: () =>
      new Promise<UpdateReady>((resolve) => {
        if (updateReady) {
          resolve(updateReady);
          return;
        }
        const total = 16_342_693;
        let downloaded = 0;
        const tick = () => {
          downloaded = Math.min(total, downloaded + 900_000 + Math.random() * 400_000);
          for (const listener of updateProgressListeners) listener({ downloaded, total });
          if (downloaded < total) {
            setTimeout(tick, 100);
          } else {
            // The swap on disk takes a moment on a real machine too.
            setTimeout(() => {
              updateReady = { version: "0.6.0", installed: true };
              resolve(updateReady);
            }, 800);
          }
        };
        setTimeout(tick, 300);
      }),
    // A real restart never comes back; a browser cannot restart, so the
    // manager is told what it would be told if the restart had failed —
    // which is the only way it ever hears back.
    restartToUpdate: () => wait(undefined).then(() => Promise.reject(new Error("A browser cannot restart into an update."))),
    onUpdateProgress: (listener) => {
      updateProgressListeners.add(listener);
      return () => {
        updateProgressListeners.delete(listener);
      };
    },
    // A browser is not an install; nothing is counted.
    masterLimiter: () => wait({ ...limiter }),
    setMasterLimiter: (wanted) => {
      limiter = {
        enabled: wanted.enabled,
        inputGainDb: Number.isFinite(wanted.inputGainDb) ? Math.min(Math.max(wanted.inputGainDb, -24), 24) : -4,
        ceilingDb: Number.isFinite(wanted.ceilingDb)
          ? Math.min(Math.max(wanted.ceilingDb, -12), 0)
          : -0.3,
        releaseMs: Number.isFinite(wanted.releaseMs)
          ? Math.min(Math.max(wanted.releaseMs, 10), 1000)
          : 100,
      };
      return wait({ ...limiter });
    },
    // The mixer is the engine's; a browser has no audio to apply it to, so
    // these are accepted and dropped rather than pretended at.
    // The tempo is the engine's, but the mock keeps it so the readout and the
    // MT button move: a browser has no audio to apply it to, and a control
    // that does not respond reads as a broken one.
    deckTempo: (deck, tempo) => {
      const on = deck === "b" ? deckB : deckA;
      on.tempo = Math.min(Math.max(tempo, 0.5), 2);
      sendTick();
      return wait(undefined);
    },
    deckMasterTempo: (deck, on) => {
      (deck === "b" ? deckB : deckA).masterTempo = on;
      sendTick();
      return wait(undefined);
    },
    deckMetronome: () => wait(undefined),
    setMetronomeGrid: () => wait(undefined),
    deckKeyShift: (deck, semitones) => {
      (deck === "b" ? deckB : deckA).keyShift = Math.max(-12, Math.min(12, Math.round(semitones)));
      sendTick();
      return wait(undefined);
    },
    setMetronome: () => wait(undefined),
    setAudioConfig: () => wait(undefined),
    setChannelBand: () => wait(undefined),
    setChannelKill: () => wait(undefined),
    setChannelTrim: () => wait(undefined),
    setCrossfade: () => wait(undefined),
    setEqCurve: () => wait(undefined),
    deckScrubEnd: (deck) => {
      deckOf(deck).generation += 1;
      sendTick();
      return wait(undefined);
    },
    // A browser cannot see its own process. Zeroes would read as an app that
    // costs nothing, so every figure the platform will not give is null.
    appVersion: () => wait("0.4.0"),
    openLog: () => wait(undefined),
    // The browser preview's own log: what the app said since the page loaded.
    openLogWindow: () => wait(false),
    logLines: (after) => {
      const oldest = mockLog[0]?.seq ?? mockLogNext;
      return wait({ lines: mockLog.filter(line => line.seq > after).map(line => ({ ...line })), oldest });
    },
    openLogFolder: () => Promise.reject(new Error("Opening the log folder requires the desktop app.")),
    saveLogText: () => wait(null),
    logStatusMessage: (failed, text) => {
      mockLogLine(failed ? "warn" : "info", "rbxport::status", text);
      return wait(undefined);
    },
    appDiagnostics: () =>
      wait({ audioLoad: 0, audioXruns: 0, cpu: 0, memoryMb: 0, threads: null, openFiles: null, gpu: null }),
    // A browser has no Finder to open. Refusing is the truth; succeeding
    // silently made the menu item look as if it had done something.
    revealTrack: () =>
      wait(undefined).then(() => {
        throw new Error("A browser cannot show a file in the Finder.");
      }),

    deckState: () => wait(tick()),
    previewPlay: (trackId, positionMs) => {
      const row = all[Number.parseInt(trackId, 10) - 100000];
      if (!row) return notFound("That track's file could not be found.");
      // rekordbox outside PERFORMANCE mode pauses the decks for a preview.
      if (deckA.playing || deckB.playing) {
        deckA.playing = false;
        deckB.playing = false;
        stopClock();
        sendTick();
      }
      previewed.track = trackId;
      previewed.durationMs = row.durationSec * 1000;
      previewed.positionMs = Math.min(Math.max(0, positionMs), previewed.durationMs);
      previewed.since = performance.now();
      previewed.playing = previewed.positionMs < previewed.durationMs;
      return wait(undefined);
    },
    previewStop: () => {
      stopPreviewed();
      return wait(undefined);
    },
    previewState: () => {
      const positionMs = previewNow();
      return wait({
        track: previewed.track, playing: previewed.playing, positionMs, durationMs: previewed.durationMs,
      });
    },
    onDeckTick: (listener) => {
      deckTickListeners.add(listener);
      return () => deckTickListeners.delete(listener);
    },
    // A browser has no audio callback, so there is nothing to meter and no
    // beat to send it on.
    onMeters: () => () => undefined,
    onDeckEvent: (listener) => {
      deckEventListeners.add(listener);
      return () => deckEventListeners.delete(listener);
    },
    onDeckReset: () => () => undefined,

    onLibraryReady: (listener) => {
      readyListeners.add(listener);
      return () => readyListeners.delete(listener);
    },
    onLibraryProblem: (listener) => {
      problemListeners.add(listener);
      return () => problemListeners.delete(listener);
    },
    libraryProblem: () => wait<LibraryProblem | null>(problem),
    // `?permissions` is a Mac that has not been asked; `?permissions=denied`
    // answers Don't Allow for the network.
    permissionsWanted: () => wait<Permission[]>(readFlagFromUrl("permissions") ? ["folders", "drives", "network"] : []),
    requestPermission: (permission) => wait<PermissionAccess>(
      permission === "network" && new URLSearchParams(location.search).get("permissions") === "denied" ? "denied" : "allowed"),
    openPermissionSettings: () => wait(undefined),
    createLibrary: async () => {
      await wait(undefined);
      libraryFound();
    },
    useDefaultLibrary: async () => {
      await wait(undefined);
      // The default folder is empty here, so it is offered to be made, as
      // the real backend's next look reports.
      problem = { kind: "missing", masterDb: defaultMasterDb };
      for (const listener of problemListeners) listener({ ...problem });
    },
    databaseDrives: () => wait(databaseDrives.map((drive) => ({ ...drive }))),
    switchLibrary: async (masterDb) => {
      await wait(undefined);
      if (!databaseDrives.some((drive) => drive.masterDb === masterDb)) {
        throw new Error(`${masterDb} is not a master.db`);
      }
      // The real app starts again on it; the mock marks it open.
      if (databaseDrives.find(drive => drive.current)?.masterDb !== masterDb) {
        playlistContext = `mock-master-${++playlistSession}`;
      }
      for (const drive of databaseDrives) drive.current = drive.masterDb === masterDb;
    },

    // A browser has no native menu bar. The mock exposes the listener so a
    // test can fire an item the way the shell would; this is the mock, which
    // exists to be driven, rather than a seam in the app.
    // The fake volumes never come or go.
    onDevicesChanged: (listener) => { deviceListeners.add(listener); return () => { deviceListeners.delete(listener); }; },

    // A browser has no AppleScript to ask anything of the window.
    serveScripts: () => () => undefined,
    mirrorPreferences: () => wait(undefined),

    onMenu: (listener) => {
      const w = window as unknown as { __menu?: (id: string) => void };
      w.__menu = listener;
      return () => {
        delete w.__menu;
      };
    },
    setMenuLabels: () => wait(undefined),
    setKeyboardCapture: () => wait(undefined),
    setMenuTargets: (targets) => {
      Object.assign(window, { __menuTargets: targets });
      return wait(undefined);
    },
    // Kept where a test can read which items the shell would grey.
    setMenuEnabled: (items) => {
      const w = window as unknown as { __menuEnabled?: Record<string, boolean> };
      w.__menuEnabled = { ...w.__menuEnabled, ...items };
      return wait(undefined);
    },

    // No network in a browser, so LINK cannot turn on. Saying why is better
    // than a switch that silently does nothing.
    linkStatus: () => wait(mockLinkStatus()),
    linkPeers: () => wait(linkMode === null || linkMode === "blocked" ? [] : mockPeers),
    onLinkPeers: () => () => undefined,
    startLinkExport: () =>
      wait(
        linkMode === null
          ? {
              ...linkOff(),
              problem: "LINK needs the desktop application; a browser has no access to the network.",
            }
          : mockLinkOn(),
      ),
    stopLinkExport: () => wait(linkOff()),
    loadTrackOnLink: () => wait(undefined),
    setLinkMaster: (on) => {
      mockMaster.on = on;
      return wait(mockLinkStatus());
    },
    nudgeLinkMaster: (deltaBpm) => {
      mockMaster.bpm = Math.min(300, Math.max(40, Math.round((mockMaster.bpm + deltaBpm) * 100) / 100));
      return wait(mockLinkStatus());
    },
    takeLinkMasterTempo: () => {
      // A mock master player runs at 128.00; take it.
      mockMaster.bpm = 128;
      return wait(mockLinkStatus());
    },
    onLinkStatus: () => () => undefined,
    loadedRows: (rows, tracks) => {
      const path = (id: string) => id.startsWith("file:") ? id.slice(5) : String(all.find(row => row.id === id)?.extra?.location ?? "");
      if (rows.length > 128 || tracks.length > 2) return Promise.reject(new Error("Too many loaded-track candidates."));
      const paths = (["a", "b"] as const).flatMap(deck => {
        const source = loadedSources[deck];
        return source && deckOf(deck).loaded && deckOf(deck).loadId === source.request &&
          tracks.some(([id, request]) => id === source.track && request === source.request) ? [source.path] : [];
      }).filter(Boolean);
      return wait(rows.filter(id => path(id) !== "" && paths.includes(path(id))));
    },
    playedTracks: () => wait([...new Set([...deckPlayed, ...(linkMode === "on" ? linkPlayed : [])])].sort()),
    resetPlayedTracks: () => {
      const had = linkPlayed.size > 0;
      linkPlayed.clear();
      if (had) playedChanged();
      return wait(undefined);
    },
    setResetLinkColorsOnExit: () => wait(undefined),
    onPlayedChanged: (listener) => {
      playedListeners.add(listener);
      return () => playedListeners.delete(listener);
    },

    // Analysis is real work in the app; here it just answers, so the queue's
    // sequencing and progress can be driven end to end without audio.
    analysisStages: () => wait([
      { id: "grid", label: "BPM / Grid", description: "", requires: ["core.audio"], produces: ["core.beat_grid"], defaultEnabled: true, requiresFullTrack: false, revision: "1" },
      { id: "key", label: "KEY", description: "", requires: ["core.audio"], produces: ["core.key"], defaultEnabled: true, requiresFullTrack: false, revision: "1" },
      { id: "waveform", label: "Waveform", description: "", requires: ["core.audio"], produces: ["core.waveform"], defaultEnabled: true, requiresFullTrack: false, revision: "1" },
    ]),
    analyseTrack: (trackId, _mode, settings, _keyTag, drawing, keyDisplay) => {
      const index = Number.parseInt(trackId, 10) - 100000;
      const row = all[index];
      if (!row) return Promise.reject(new Error("That track is not in the library."));
      if (analysisLocks.has(trackId)) return Promise.reject(new Error("This track's analysis is locked. Unlock it to analyze."));
      if (settings && !settings.bpmGrid && !settings.key) return Promise.reject(new Error("Select BPM / Grid or KEY to analyze."));
      // Every seventh track fails, so the failure path is exercised too.
      if (index % 7 === 6) {
        return Promise.reject(new Error("That file could not be decoded."));
      }
      // A deck watching: the waveform fills in from the left, in eighths, as
      // the shell's does while the file decodes, then the analysis answers.
      // Slower than a batch track, so the drawing can be seen in the browser.
      const drawSteps = drawing && settings?.bpmGrid !== false ? 8 : 0;
      if (drawSteps > 0) {
        drawn.set(trackId, 0);
        for (let step = 1; step <= drawSteps; step++) {
          setTimeout(() => {
            if (!drawn.has(trackId)) return;
            drawn.set(trackId, step / drawSteps);
            for (const listener of progressListeners) listener(trackId);
          }, DRAW_STEP_MS * step);
        }
      }
      // Deliberately not instant. Real analysis is a decode and a DSP pass —
      // seconds per track — and a mock that answers immediately makes the
      // queue's progress, cancellation and failure handling unobservable.
      return new Promise((resolve) =>
        setTimeout(
          () => {
            drawn.delete(trackId);
            if (settings?.bpmGrid !== false) {
              row.analysed = 1;
              row.bpmX100 ||= 12_800;
            }
            if (settings?.key !== false) row.key ||= keyDisplay === "alphanumeric" ? "8A" : "Am";
            // As the shell says it: a deck showing the track redraws.
            for (const listener of analysisListeners) listener(trackId);
            const firstBeatMs = settings?.bpmGrid !== false && settings?.firstBeatCue
              ? gridOf(trackId)?.beats[0]?.timeMs : undefined;
            const cues = cuesOf(trackId);
            if (firstBeatMs !== undefined && !cues.some(cue => cue.memory && Math.abs(cue.positionMs - firstBeatMs) <= 5)) {
              cues.push({ id: `cue-${nextCueId++}`, positionMs: firstBeatMs, outMs: 0, letter: "", memory: true, colour: null });
              void cuesChanged(trackId, null);
            }
            resolve({
            trackId,
            analysed: row.analysed,
            bpmX100: row.bpmX100,
            key: row.key,
            beats: Math.round((row.durationSec * (row.bpmX100 || 12_800)) / 6000),
            peak: 0.9,
            durationSec: row.durationSec,
            elapsedMs: ANALYSIS_MS,
            analysisPath: `/PIONEER/USBANLZ/P${String(index % 1000).padStart(3, "0")}/${index.toString(16).toUpperCase().padStart(8, "0")}/ANLZ0000.DAT`,
            });
          },
          DRAW_STEP_MS * drawSteps + ANALYSIS_MS,
        ),
      );
    },

    // No picker in a browser, so nothing can be chosen to import or written.
    importFiles: () => wait(null),
    importFolder: () => wait(null),
    importPaths: (paths) => wait({ imported: 0, skipped: paths.map((p) => `${p}: the mock library takes no files`), tracks: [], existing: [] }),
    // No file system in a browser: a path is its own one file.
    listImportFiles: (paths) => wait([...paths]),
    importPathsSlice: (paths) => {
      if (!dropFixture) return wait({ imported: 0, skipped: paths.map((p) => `${p}: the mock library takes no files`), tracks: [], existing: [] });
      const tracks: { id: string; title: string }[] = [];
      const existing: { id: string; title: string }[] = [];
      for (const path of paths) {
        const held = all.find((row) => row.extra?.location === path);
        if (held) {
          existing.push({ id: held.id, title: held.title });
          continue;
        }
        const fileName = path.split(/[\\/]/).pop() ?? path;
        const template = makeRows(1)[0]!;
        const row = { ...template, id: `drop-${all.length}`, title: fileName.replace(/\.[^.]+$/, ""),
          fileName, trackNo: all.length + 1, extra: { ...template.extra, location: path } };
        indexOfId.set(row.id, all.length);
        all.push(row);
        droppedPaths.push(path);
        tracks.push({ id: row.id, title: row.title });
      }
      localStorage.setItem(dropFixtureKey, JSON.stringify(droppedPaths));
      return wait({ imported: tracks.length, skipped: [], tracks, existing });
    },
    // Emits progress, then holds until `window.__finishImport()` so a test
    // can watch the status line while an import is still running. A test
    // sets `window.__xmlSameNamed` to the lists the file would replace: the
    // mock then asks first, as the real backend's caller does, and
    // `window.__xmlImportStarted` says whether anything was imported.
    importXml: async (confirmReplace) => {
      const page = window as unknown as { __xmlSameNamed?: string[]; __xmlImportStarted?: boolean };
      const sameNamed = page.__xmlSameNamed ?? [];
      if (sameNamed.length > 0 && !(await confirmReplace(sameNamed))) return null;
      page.__xmlImportStarted = true;
      const emit = (done: number) => importListeners.forEach((listener) =>
        listener({ path: "", state: "copying", done, total: 3, title: "" }));
      emit(0);
      emit(1);
      await new Promise<void>((resolve) => {
        (window as unknown as { __finishImport?: () => void }).__finishImport = resolve;
      });
      return null;
    },
    // No file system in a browser: a path without an extension stands for a
    // folder, which becomes an empty playlist the way a real drop names one.
    // Every folder of one drop goes to the drop's one insert index, as in
    // the real backend (rekordbox's createNewList), so a later folder lands
    // before an earlier one.
    // `copy` names it as the real backend does beside a clash: "<name> (1)".
    importFolderPlaylist: async (path, parent, replace, given, copy) => {
      const name = path.split(/[\\/]/).filter(Boolean).pop() ?? "";
      const report = {
        name, renamed: null, replaced: null, playlist: null, conflict: null, folder: false, imported: 0, skipped: [],
        tracks: [],
        existing: 0, at: given ?? null,
      };
      if (!name || /\.[a-z0-9]+$/i.test(name)) return wait(report);
      const siblings = childrenOf(parent);
      let at = given ?? siblings.length;
      const clash = siblings.find((n) => n.name === name);
      if (clash && clash.id !== replace && !copy) return wait({ ...report, folder: true, conflict: clash.id, at });
      let listName = name;
      let replaced: { lists: number; tracks: number } | null = null;
      let replacing: {
        nodes: TreeNode[]; members: Map<string, string[] | undefined>; before: string[];
      } | null = null;
      // A folder import is not in the history (the real backend only
      // clears redo); the delete and move below record entries of their
      // own, taken out again after.
      const history = [...editUndo];
      if (clash && clash.id === replace) {
        if (siblings.indexOf(clash) < at) at -= 1;
        const start = tree.findIndex((n) => n.id === clash.id);
        const doomed = tree.slice(start, start + subtreeLength(start));
        replacing = {
          nodes: doomed.map((n) => ({ ...n })),
          members: new Map(doomed.map((n) => {
            const held = membership.get(n.id);
            return [n.id, held && [...held]];
          })),
          before: siblings.map((n) => n.id),
        };
        replaced = {
          lists: doomed.length,
          tracks: doomed.reduce((sum, n) => sum + (membership.get(n.id)?.length ?? 0), 0),
        };
        await edits.deletePlaylist(clash.id);
      } else if (clash) {
        for (let n = 1; siblings.some((sibling) => sibling.name === listName); n += 1) listName = `${name} (${n})`;
      }
      const before = new Set(tree.map((n) => n.id));
      await edits.createPlaylist(listName, parent);
      const made = tree.find((n) => !before.has(n.id))?.id ?? null;
      if (made && childrenOf(parent).findIndex((n) => n.id === made) !== at) await edits.movePlaylist(made, parent, at);
      editUndo.splice(0, editUndo.length, ...history);
      if (replacing) {
        // One step of history, as the real backend records it (#426).
        // Like the real backend, Undo and Redo touch only the replaced and
        // made lists: siblings added or removed since (the drop's other
        // folders, a playlist made later) stay, and each list goes back in
        // its place among the siblings it had. They refuse once those lists
        // hold something else.
        const { nodes, members } = replacing;
        const beforeIds = replacing.before.filter((id) => findNode(id)?.kind !== "history");
        const madeNode = made ? findNode(made) : undefined;
        if (made && madeNode) {
          const madeCopy = { ...madeNode };
          const madeMembers = [...membersOf(made)];
          // The flat tree counts the Histories' year folders as top-level;
          // they are not playlists, so they are left out.
          const listsUnder = () => childrenOf(parent).filter((n) => n.kind !== "history").map((n) => n.id);
          const afterIds = listsUnder();
          const root = nodes[0]?.id ?? "";
          const refuse = (_undo: boolean) => new Error("the playlists have changed since");
          const sameList = (a: readonly string[], b: readonly string[]) =>
            a.length === b.length && a.every((value, i) => value === b[i]);
          // `entering` (a node and what is under it) put back right after the
          // nearest sibling before it in `recorded` still under `parent`, or
          // else right before the nearest one after it, or else last.
          const placeAmong = (entering: TreeNode[], recorded: readonly string[]) => {
            const staying = listsUnder();
            const place = recorded.indexOf(entering[0]?.id ?? "");
            let index: number | undefined;
            const earlier = recorded.slice(0, Math.max(place, 0)).reverse().find((id) => staying.includes(id));
            const later = recorded.slice(place + 1).find((id) => staying.includes(id));
            if (place >= 0 && earlier !== undefined) index = staying.indexOf(earlier) + 1;
            else if (place >= 0 && later !== undefined) index = staying.indexOf(later);
            const depth = parent === TREE_ROOT ? 1 : (findNode(parent)?.depth ?? 0) + 1;
            const shift = depth - (entering[0]?.depth ?? depth);
            const copies = entering.map((n) => ({ ...n, depth: n.depth + shift }));
            const [head, ...rest] = copies;
            if (!head) return;
            // Last goes before the Histories, as `insertUnder` puts it.
            insertUnder(parent, head, index !== undefined && index < staying.length ? index : undefined);
            tree.splice(tree.indexOf(head) + 1, 0, ...rest);
          };
          await recordEdit({
            label: "Replace Playlist",
            undo: () => {
              if (!childrenOf(parent).some((n) => n.id === made) || findNode(root)
                || !sameList(membersOf(made), madeMembers)) throw refuse(true);
              tree.splice(tree.findIndex((n) => n.id === made), 1);
              membership.delete(made);
              placeAmong(nodes, beforeIds);
              for (const [id, tracks] of members) {
                if (tracks) membership.set(id, [...tracks]);
                else membership.delete(id);
              }
            },
            redo: () => {
              const start = tree.findIndex((n) => n.id === root);
              const live = start < 0 || !childrenOf(parent).some((n) => n.id === root)
                ? [] : tree.slice(start, start + subtreeLength(start));
              const unchanged = live.length === nodes.length
                && live.every((n, i) => n.id === nodes[i]?.id && sameList(membersOf(n.id), members.get(n.id) ?? membersOf(n.id)));
              if (!unchanged || findNode(made)) throw refuse(false);
              tree.splice(start, live.length);
              for (const n of live) membership.delete(n.id);
              placeAmong([madeCopy], afterIds);
              membership.set(made, [...madeMembers]);
            },
          });
        }
      }
      return wait({ ...report, folder: true, playlist: made, at, renamed: listName === name ? null : listName, replaced });
    },
    exportLoopWav: () => wait(null),
    importItunes: () => wait(null),
    itunesDefaultLibrary: () => wait({ path: "/Users/dj/Music/Music/Library.xml", tree: MOCK_ITUNES_TREE }),
    chooseItunesLibrary: () => wait(null),
    itunesLibraryAt: (path) => wait({ path, tree: MOCK_ITUNES_TREE }),
    importItunesSelected: (_path, ids) => wait({ imported: ids.length, existing: 0, skipped: [], playlists: ids.length, cues: 0, tracks: [] }),
    // The mock's phrases are drawn from a table, not a file: nothing to cut.
    editPhrase: () => wait(false),
    exportPlaylistFile: () => wait(null),
    exportXml: () => wait(null),

    // The tracks `?missing=N` took the files of, in collection order until
    // a heading sorts them; a check after a change keeps that order.
    missingTracks: async (offset, limit, rescan, keepOrder, snapshot) => {
      if (rescan) {
        const order = keepOrder && missingScan?.owner === playlistContext
          ? new Map(missingScan.rows.map((row, at) => [row.id, at]))
          : null;
        const rows: RowDto[] = [];
        let changed = false;
        for (const row of all) {
          const missing = isFileMissing(row);
          if (missing !== (row.missing === true)) {
            changed = true;
            if (missing) row.missing = true;
            else delete row.missing;
          }
          if (missing) rows.push({ ...row });
        }
        if (order) rows.sort((a, b) => (order.get(a.id) ?? Infinity) - (order.get(b.id) ?? Infinity));
        missingScan = { rows, owner: playlistContext, snapshot: String(++scanNumber) };
        if (changed) void bump(false);
      }
      const scan = checkedScan(rescan ? missingScan?.snapshot : snapshot);
      const gone = scan.rows;
      return wait({
        snapshot: scan.snapshot,
        total: gone.length,
        tracks: gone.slice(offset, offset + limit).map((row) => ({
          id: row.id,
          title: row.title,
          artist: row.artist,
          album: row.album,
          path: String(row.extra?.location ?? ""),
        })),
      });
    },
    trackMissing: (trackId) => {
      const row = all.find((r) => r.id === trackId);
      const missing = row ? (fileMissing.get(trackId) ?? row.missing) === true : null;
      if (heldFileChecks.has(trackId)) {
        return new Promise<boolean | null>((resolve) => {
          const pending = pendingFileChecks.get(trackId) ?? [];
          pending.push(() => { completedFileChecks++; resolve(missing); });
          pendingFileChecks.set(trackId, pending);
        });
      }
      return wait(missing);
    },
    sortMissingTracks: async (column, forwards, snapshot) => {
      // `relocate::sorted_rows`, over the list as it stands: ICU's en-US
      // order, then the row's place, reversed forwards (rekordbox's
      // `compareEnd` answers -1).
      const collator = new Intl.Collator("en-US");
      const text = (a: string, b: string) => collator.compare(a, b);
      const disc = (row: RowDto) => Number(row.extra?.discNo ?? 0);
      const track = (row: RowDto) => Number(row.extra?.trackNumber ?? 0);
      const album = (a: RowDto, b: RowDto) => text(a.album, b.album) || disc(a) - disc(b) || track(a) - track(b);
      const keys = (a: RowDto, b: RowDto) => {
        switch (column) {
          case "title": return text(a.title, b.title);
          case "artist": return text(a.artist, b.artist) || album(a, b);
          case "album": return album(a, b);
          case "location": return text(String(a.extra?.location ?? ""), String(b.extra?.location ?? ""));
        }
      };
      const scan = checkedScan(snapshot);
      const placed = scan.rows.map((row, at) => ({ row, at }));
      placed.sort((a, b) => forwards
        ? Math.sign(keys(a.row, b.row)) || b.at - a.at
        : Math.sign(keys(b.row, a.row)) || a.at - b.at);
      scan.rows = placed.map(({ row }) => row);
      return wait(undefined);
    },
    removeMissingTracks: async (tracks, snapshot) => {
      if (!(options.writable ?? readFlagFromUrl("writable"))) {
        throw Object.assign(new Error("Editing is locked while rekordbox is running."), { kind: "readOnly" });
      }
      const gone = new Set(missingChosen(tracks, checkedScan(snapshot).snapshot).map((row) => row.id));
      if (gone.size === 0) return 0;
      const before = [...all];
      const members = membershipSnapshot();
      const remove = () => {
        const kept = all.filter((row) => !gone.has(row.id));
        all.length = 0;
        for (const row of kept) all.push(row);
        for (const [playlist, ids] of membership) membership.set(playlist, ids.filter((id) => !gone.has(id)));
      };
      remove();
      await recordEdit({
        label: "Remove from Collection",
        undo: () => {
          all.length = 0;
          for (const row of before) all.push(row);
          restoreMembership(members);
        },
        redo: remove,
      });
      return gone.size;
    },
    // The unanalysed rows whose file is there; `?missing=N` takes files away.
    unanalysedTracks: (from, limit) => {
      const tracks: { id: string; title: string }[] = [];
      for (let index = from; index < all.length; index += 1) {
        const row = all[index];
        if (!row || row.analysed !== 0 || row.missing === true) continue;
        if (tracks.length === limit) return wait({ tracks, next: index });
        tracks.push({ id: row.id, title: row.title });
      }
      return wait({ tracks, next: null });
    },
    // The mock's titles are drawn from a short list, so the same title under
    // the same artist comes up as it does in a real library.
    findDuplicates: (limit) => {
      const groups = new Map<string, RowDto[]>();
      for (const row of all) {
        if (mergedAway.has(row.id)) continue;
        const key = `${row.title.toLowerCase()}\u0000${row.artist.toLowerCase()}`;
        groups.set(key, [...(groups.get(key) ?? []), row]);
      }
      const found = [...groups.values()].filter((rows) => rows.length > 1);
      return wait({
        groups: found.length,
        extra: found.reduce((n, rows) => n + rows.length - 1, 0),
        shown: found.slice(0, limit).map((rows) => ({
          title: rows[0]?.title ?? "",
          artist: rows[0]?.artist ?? "",
          tracks: rows.map((row) => ({ id: row.id, path: `/Music/${row.title}.mp3`, durationSec: row.durationSec, present: true })),
        })),
      });
    },
    // No picker in a browser: the chooser answers with the track's own file
    // name under a fixed folder, or with `window.__relocatePicks` in turn
    // (null is a cancel). What it was asked is kept in
    // `window.__relocateChooser` as "title | folder".
    chooseRelocateFile: (title, fileName, folder) => {
      const page = window as unknown as { __relocatePicks?: (string | null)[]; __relocateChooser?: string[] };
      (page.__relocateChooser ??= []).push(`${title} | ${folder ?? ""}`);
      const queued = page.__relocatePicks?.shift();
      return wait(queued !== undefined ? queued : `/Users/mock/Music/Moved/${fileName}`);
    },
    // A file another row of the collection already has is refused, as
    // rekordbox refuses it; anything else stops the track being missing.
    relocateTrack: async (trackId, path, snapshot) => {
      const rows = missingChosen([trackId], snapshot);
      const taken = all.some(r => r.id !== trackId && !isFileMissing(r) && r.extra?.location === path);
      if (taken) return result({ inCollection: [path], inCollectionTotal: 1 });
      if (rows.length) await recordRelocation(rows);
      return result({ relocated: rows.length });
    },
    beginBrowserRelocation: (tracks, context) => {
      if (context !== playlistContext) return Promise.reject(new Error("The missing file list has changed. Open it again."));
      const rows = missingChosen(tracks).map(row => ({ ...row }));
      missingScan = { rows, owner: playlistContext, snapshot: String(++scanNumber) };
      return Promise.resolve(missingScan.snapshot);
    },
    relocationTargets: async (tracks, snapshot) => {
      return wait(missingChosen(tracks.slice(0, 128), snapshot)
        .map((row) => ({
          id: row.id,
          title: row.title,
          artist: row.artist,
          album: row.album,
          path: String(row.extra?.location ?? ""),
        })));
    },
    // The new folder holds every missing file named: each is found.
    // `window.__relocatedBy` keeps "from -> to".
    relocateByLocation: (tracks, from, to, snapshot) => {
      const page = window as unknown as { __relocatedBy?: string[] };
      (page.__relocatedBy ??= []).push(`${from} -> ${to}`);
      return searchBatch(tracks, snapshot, to, () => true);
    },
    // Every other file exists under the enabled roots. Holding either search
    // simulates a slow disk after the first track has been examined.
    autoRelocate: (search, tracks, snapshot) => {
      const page = window as unknown as { __relocateSearch?: RelocateSearch[] };
      (page.__relocateSearch ??= []).push(search);
      const searched = search.folders.length > 0 || search.music || search.video || search.desktop;
      return searchBatch(tracks, snapshot, search.folders[0] ?? "/Users/mock/Music", at => searched && at % 2 === 0);
    },
    onRelocateProgress: listener => {
      relocateListeners.add(listener);
      return () => { relocateListeners.delete(listener); };
    },
    cancelAutoRelocate: id => { pendingSearches.get(id)?.(); return Promise.resolve(); },
    // No dialogs in a browser: the folder is a fixed one, so the search
    // folders list can be driven end to end.
    pickFolder: () => wait((typeof window !== "undefined"
      ? (window as unknown as { __mockPickedFolder?: string }).__mockPickedFolder
      : undefined) ?? "/Users/mock/Music/Moved"),
    pickImage: () => wait("/Users/mock/Pictures/cover.jpg"),
    // No windows in a browser: the shell draws the Preferences over itself,
    // and its resets are its own to do.
    openPreferences: () => wait(false),
    // In a browser the Preferences overlay and the shell share a page, so a
    // request is handed straight to whoever is listening.
    onPreferencesReset: (listener) => {
      preferencesRequestListeners.add(listener);
      return () => {
        preferencesRequestListeners.delete(listener);
      };
    },
    requestPreferencesReset: (what) => {
      for (const listener of preferencesRequestListeners) listener(what);
      return wait(undefined);
    },
    closeWindow: () => wait(undefined),
    referenceStickSettings: () => {
      const reference = referenceDeviceSettings("", false);
      return wait({ categories: reference.categories, sorts: reference.sorts });
    },

    // The device tabs. Held per stick so a change survives switching tabs
    // and devices, the way a written file would.
    deviceSettings: (path) => wait(copySettings(settingsOf(path))),
    inspectDeviceCatalogs: (path) => wait({
      state: settingsOf(path).hasDeviceLibrary || settingsOf(path).hasOneLibrary ? "beforeSyncCore" : "empty",
      files: [],
      oneLibrary: null,
      syncCore: null,
      differences: [],
      proposedRenames: [],
    }),
    recoverDeviceCatalogs: () => wait(undefined),
    applyDevicePlaylistMigration: () => Promise.reject(new Error("Device catalog writes require the desktop app.")),
    reviewDeviceDuplicates: () => wait({ revision: "", canRemove: false, groups: [] }),
    removeDeviceDuplicates: () => Promise.reject(new Error("Device catalog writes require the desktop app.")),
    deviceCatalogBackups: () => wait([]),
    backupDeviceCatalogs: () => Promise.reject(new Error("Device catalog backups require the desktop app.")),
    previewDeviceCatalogRestore: () => Promise.reject(new Error("Device catalog restore requires the desktop app.")),
    restoreDeviceCatalogs: () => Promise.reject(new Error("Device catalog restore requires the desktop app.")),
    deviceLibraryBackups: () => wait({ onEject: false, backups: [] }),
    setDeviceLibraryBackupOnEject: () => Promise.reject(new Error("Automatic device backup requires the desktop app.")),
    backupDeviceLibrary: () => Promise.reject(new Error("Device library backups require the desktop app.")),
    restoreDeviceLibrary: () => Promise.reject(new Error("Device library restore requires the desktop app.")),
    jogImage: (path, volumeId, action, source) => {
      if (path !== null && !devices.some(device => device.path === path && device.volumeId === volumeId)) {
        return Promise.reject(new Error("That device is no longer connected."));
      }
      if (path === null && action !== "read" && action !== "import" && action !== "delete") {
        return Promise.reject(new Error("Choose an image action."));
      }
      const key = path === null ? "preference" : JSON.stringify([path, volumeId]);
      const next = { ...(jogImages.get(key) ?? { mode: null, image: null }) };
      if (action === "artwork" || action === "custom") next.mode = action;
      if (action === "import") {
        if (!source) return Promise.reject(new Error("Choose an image file."));
        next.image = jogPreview;
      }
      if (action === "copy") {
        const image = jogImages.get("preference")?.image;
        if (!image) return Promise.reject(new Error("Import an image in Preferences first."));
        next.image = image;
      }
      if (action === "delete") next.image = null;
      jogImages.set(key, next);
      return wait({ ...next });
    },
    ensureDeviceLibrary: (path, defaults) => {
      const current = settingsOf(path);
      if (current.hasDeviceLibrary) return wait(copySettings(current));
      // The empty database a blank stick gets: the reference rows, the
      // pane's display choices, nothing exported yet.
      const next: DeviceSettings = {
        ...current,
        hasDeviceLibrary: true,
        hasOneLibrary: true,
        hasLibrarySettings: true,
        hasMenuSettings: true,
        hasDevSetting: true,
        deviceLibraryBackgroundColorType: current.deviceLibraryBackgroundColorType ?? 0,
        waveformColor: defaults?.waveformColor ?? current.waveformColor,
        waveformPosition: defaults?.waveformPosition ?? current.waveformPosition,
        overviewWaveform: defaults?.overviewWaveform ?? current.overviewWaveform,
        keyDisplay: defaults?.keyDisplay ?? current.keyDisplay,
        categories: defaults?.categories ?? current.categories,
        sorts: defaults?.sorts ?? current.sorts,
        subColumn: defaults?.subColumn ?? current.subColumn,
        colors: libraryColors(),
      };
      deviceSettings.set(path, next);
      const device = devices.find((d) => d.path === path);
      if (device && device.export === null) device.export = { tracks: 0, playlists: 0, ours: true, written: "" };
      return wait(copySettings(next));
    },
    // The mock's sticks carry their settings from the start, so there is
    // nothing to give; what the stick holds comes back.
    writeDeviceDefaults: (path) => wait(copySettings(settingsOf(path))),
    saveDeviceSettings: (path, settings, observed) => {
      const current = settingsOf(path);
      const display = ["waveformColor", "waveformPosition", "overviewWaveform", "keyDisplay"] as const;
      const menus = ["categories", "sorts", "subColumn"] as const;
      const library = ["deviceName", "backgroundColorType", "colors"] as const;
      const changed = (field: keyof DeviceSettings) => JSON.stringify(observed[field]) !== JSON.stringify(settings[field]);
      const conflict = () => Promise.reject(Object.assign(
        new Error("The device settings changed. Reopen the device and try again."),
        { kind: "conflict" },
      ));
      if ((menus.some(changed) && (!current.hasMenuSettings || current.hasOneLibrary !== observed.hasOneLibrary))
        || (library.some(changed) && !current.hasLibrarySettings)
        || (changed("deviceLibraryBackgroundColorType") && current.deviceLibraryBackgroundColorType == null)) return conflict();

      const next = copySettings(current);
      for (const field of [...display, ...menus, ...library, "deviceLibraryBackgroundColorType"] as const) {
        if (!changed(field)) continue;
        const latest = JSON.stringify(current[field]);
        if (latest !== JSON.stringify(observed[field]) && latest !== JSON.stringify(settings[field])) return conflict();
        Object.assign(next, { [field]: settings[field] });
      }
      next.hasDevSetting ||= display.some(changed);
      deviceSettings.set(path, next);
      return wait(copySettings(next));
    },

    onLibraryChanged: (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    onTagListChanged: (listener) => {
      tagListListeners.add(listener);
      return () => tagListListeners.delete(listener);
    },
    onEditHistory: (listener) => {
      historyListeners.add(listener);
      return () => historyListeners.delete(listener);
    },
    reloadLibrary: () => bump(),
    // The mock's analysis rewrites no files, so nothing redraws.

    colorNames: (source) => source ? wait(settingsOf(source.path).colors.map(color => color.name)) : (ready ? wait([...colorNames]) : notReady()),
    filterValues: (spec) => {
      if (!ready) return notReady();
      // Over the source and query alone, never the filter's own result.
      const bpms = new Map<number, number>();
      const keys = new Map<string, number>();
      for (const i of candidatesFor(spec)) {
        const row = all[i];
        if (!row) continue;
        const whole = wholeBpm(row.bpmX100);
        if (whole > 0) bpms.set(whole, (bpms.get(whole) ?? 0) + 1);
        if (row.key !== "") keys.set(row.key, (keys.get(row.key) ?? 0) + 1);
      }
      const values: FilterValues = {
        bpms: [...bpms].map(([value, count]) => ({ value, count })).sort((x, y) => x.value - y.value),
        keys: [...keys]
          .map(([value, count]) => ({ value, count }))
          .sort((x, y) => {
            const [nx, lx, sx] = keyOrder(x.value);
            const [ny, ly, sy] = keyOrder(y.value);
            return nx - ny || lx - ly || sx.localeCompare(sy);
          }),
        // The library's categories, in the order the filter's picks name them by.
        tags: myTagCategories.map((c) => ({ name: c.name, tags: c.tags.map((t) => t.name) })),
      };
      return wait(values);
    },

    onCuesChanged: (listener) => {
      cueListeners.add(listener);
      return () => cueListeners.delete(listener);
    },
    onGridChanged: (listener) => {
      gridListeners.add(listener);
      return () => gridListeners.delete(listener);
    },
    onAnalysisChanged: (listener) => {
      analysisListeners.add(listener);
      return () => analysisListeners.delete(listener);
    },
    onAnalysisProgress: (listener) => {
      progressListeners.add(listener);
      return () => progressListeners.delete(listener);
    },
    // The fake disk above. Copies, as with the tree: the map is the mock's.
    deviceLibraries: (path) => readFlagFromUrl("deviceConflictFixture")
      ? Promise.reject(new Error("Both PIONEER and .PIONEER contain libraries. Reconcile them before syncing."))
      : wait(stickLibraries.libraries(path)),
    devicePlaylistCollectionTracks: (path, format, tracks) =>
      wait(stickLibraries.collectionTracks(path, format, tracks, [...(looseTracks.get(path) ?? [])])),
    devicePlaylistEdit: (path, format, edit) => {
      try {
        return wait(stickLibraries.edit(path, format, edit));
      } catch (error) {
        return Promise.reject(error instanceof Error ? error : new Error(String(error)));
      }
    },
    devicePlaylistAddFiles: (path, format, playlist, tracks) => {
      try {
        return wait(stickLibraries.addFiles(path, format, playlist, tracks));
      } catch (error) {
        return Promise.reject(error instanceof Error ? error : new Error(String(error)));
      }
    },
    devicePlaylistAddCollection: (path, format, playlist, tracks, { duplicates }) => {
      try {
        const rows = stickLibraries.collectionTracks(path, format, [...tracks], tracks);
        if (rows.some((row) => row === null)) throw new Error("A track is no longer in the collection.");
        const edit = { kind: "add" as const, playlist, tracks: rows as string[], duplicates };
        const result = stickLibraries.edit(path, format, edit);
        for (const library of stickLibraries.libraries(path)) {
          if (library.format !== format) stickLibraries.edit(path, library.format, edit);
        }
        return wait(result);
      } catch (error) {
        return Promise.reject(error instanceof Error ? error : new Error(String(error)));
      }
    },
    devicePlaylistDuplicates: (path, format, playlist, tracks) => {
      try {
        return wait(stickLibraries.duplicates(path, format, playlist, tracks));
      } catch (error) {
        return Promise.reject(error instanceof Error ? error : new Error(String(error)));
      }
    },
    // Import Playlist, as the real backend does it: a new playlist at the
    // end of the top level, numbered " (1)", " (2)"… when the name is taken
    // there, with the stick's entries in its order. An entry whose track
    // the collection lacks is copied in as a new track (one per stick
    // file), left out, or stops the import, as `missing` says.
    devicePlaylistImport: (path, format, id, missing, destination) => {
      if (!ready) return notReady();
      // Where the copies would go, for the spec of rekordbox's Change….
      if (typeof window !== "undefined") {
        (window as unknown as { __deviceImportDestination?: string | null }).__deviceImportDestination = destination ?? null;
      }
      let source: { name: string; entries: MockImportEntry[] };
      try {
        source = stickLibraries.playlist(path, format, id);
      } catch (error) {
        return Promise.reject(error instanceof Error ? error : new Error(String(error)));
      }
      const held = (entry: MockImportEntry) => entry.master !== null && all.some((r) => r.id === entry.master);
      const lacking = source.entries.filter((entry) => !held(entry)).length;
      const none = (cancelled: boolean) => wait({ id: null, name: source.name, renamed: false, tracks: 0, missing: lacking, copied: 0, analysed: 0, analysisFailed: 0, cancelled });
      if (lacking > 0 && missing === "cancel") return none(true);
      const copiedFrom = new Map<string, string>();
      const contents: string[] = [];
      for (const entry of source.entries) {
        if (held(entry) && entry.master !== null) {
          contents.push(entry.master);
        } else if (missing === "copy") {
          let copy = copiedFrom.get(entry.row.id);
          if (copy === undefined) {
            copy = String(100000 + all.length);
            all.push({ ...entry.row, id: copy, trackNo: all.length + 1, dateAdded: "2026-10-12" });
            indexOfId.set(copy, all.length - 1);
            rowPositions.set(copy, all.length - 1);
            copiedFrom.set(entry.row.id, copy);
          }
          contents.push(copy);
        }
      }
      if (contents.length === 0 && source.entries.length > 0) return none(false);
      const taken = new Set(childrenOf(TREE_ROOT).map((n) => n.name));
      let name = source.name;
      for (let n = 1; taken.has(name); n += 1) name = `${source.name} (${n})`;
      const made = `made-${nextId++}`;
      membership.set(made, contents);
      insertUnder(TREE_ROOT, { id: made, name, kind: "playlist", depth: 1, childCount: contents.length });
      return bump().then(() => ({
        // The copies keep the stick row's BPM, key and cues, as the real
        // backend gives them the stick's analysis.
        id: made, name, renamed: name !== source.name, tracks: contents.length, missing: lacking, copied: copiedFrom.size,
        analysed: copiedFrom.size, analysisFailed: 0, cancelled: false,
      }));
    },
    devicePlaylistImportPlan: (path, format, id, destination) => {
      let source: { name: string; entries: MockImportEntry[] };
      try {
        source = stickLibraries.playlist(path, format, id);
      } catch (error) {
        return Promise.reject(error instanceof Error ? error : new Error(String(error)));
      }
      const lacking = source.entries.filter((entry) => entry.master === null || !all.some((r) => r.id === entry.master));
      const files = new Set(lacking.map((entry) => entry.row.id)).size;
      return wait({
        name: source.name, listed: source.entries.length, missing: lacking.length, files,
        bytes: files * 9_437_184, destination: destination ?? "/Users/dj/Music/PioneerDJ/Imported from Device",
        // A spec can make a picked folder's drive too small, for the OK
        // rekordbox greys out when the files do not fit.
        freeBytes: (destination && typeof window !== "undefined"
          ? (window as unknown as { __mockPickedFreeBytes?: number }).__mockPickedFreeBytes
          : undefined) ?? 128 * 1024 ** 3,
      });
    },
    explorerRoots: () => wait([
      ...EXPLORER_ROOTS.map((root) => ({ ...root })),
      ...(readFlagFromUrl("usbOnlyFixture") ? [{ name: "TEST USB", path: "/Volumes/TEST" }] : []),
    ]),
    explorerChildren: (path) => {
      const names = [...(EXPLORER_CHILDREN.get(path) ?? [])];
      // The stick's PIONEER folder stands in for one the cap cut: the real
      // backend keeps the first two thousand of a 14,503-folder card.
      return wait({ names, total: path === "/Volumes/SD/PIONEER" ? 14_503 : names.length });
    },
    trackDetails: (trackId) => {
      if (!ready) return notReady();
      // Counted for the deck's test: its INFO tab must not fetch a record
      // for every load when the tab is not showing.
      if (typeof window !== "undefined") {
        const w = window as unknown as { __detailsFetches?: number };
        w.__detailsFetches = (w.__detailsFetches ?? 0) + 1;
      }
      const row = all.find((r) => r.id === trackId);
      if (!row) return Promise.reject(new Error("That track is no longer in the library."));
      // A copy: the panel must not be able to edit the backend's own record.
      const detail = detailsOf(row);
      return wait({ ...detail, ...pathMappings.shown(detail.path), dateCreatedLabel: formatShortDate(detail.dateCreated) });
    },
    trackPlaylists: (trackId) => {
      if (!ready) return notReady();
      // Folder names above a playlist, as the real command's `path` holds
      // them: ancestors walked back up the flat tree, joined and not named.
      const pathOf = (id: string): string => {
        let at = tree.findIndex((node) => node.id === id);
        if (at < 0) return "";
        let depth = tree[at]?.depth ?? 0;
        const parents: string[] = [];
        while (depth > 1) {
          let holder = -1;
          for (let i = at - 1; i >= 0; i -= 1) {
            if ((tree[i]?.depth ?? 0) < depth) { holder = i; break; }
          }
          const parent = holder < 0 ? undefined : tree[holder];
          if (parent?.kind !== "folder") break;
          parents.push(parent.name);
          at = holder;
          depth = parent.depth;
        }
        return parents.reverse().join(" / ");
      };
      const seen = new Set<string>();
      const result: { id: string; name: string; path: string }[] = [];
      const add = (id: string) => {
        if (seen.has(id)) return;
        const node = tree.find((n) => n.id === id);
        if (!node || (node.kind !== "playlist" && node.kind !== "smartPlaylist")) return;
        seen.add(id);
        result.push({ id, name: node.name, path: pathOf(id) });
      };
      for (const [id, members] of membership) {
        if (members.includes(trackId)) add(id);
      }
      for (const node of tree) {
        if (node.kind !== "playlist" && node.kind !== "smartPlaylist") continue;
        if (membership.has(node.id)) continue;
        const seeded = seededMembers(node.id).map((i) => all[i]?.id ?? "");
        if (seeded.includes(trackId)) add(node.id);
      }
      // The real command's order the row repeats: path first, name second.
      return wait(result.sort((a, b) => a.path.localeCompare(b.path) || a.name.localeCompare(b.name)));
    },
    trackHistories: (trackId) => {
      if (!ready) return notReady();
      // A session is a leaf of the history tree; the year and month above it
      // are its path, as the real command's `path` holds them.
      const sessions: { id: string; name: string; path: string; kind: "history" }[] = [];
      for (const node of tree) {
        if (node.kind !== "history" || node.depth < 3) continue;
        if (seededMembers(node.id).some((i) => all[i]?.id === trackId)) {
          sessions.push({ id: node.id, name: node.name, path: "2026 / September", kind: "history" });
        }
      }
      return wait(sessions.sort((a, b) => a.path.localeCompare(b.path) || a.name.localeCompare(b.name)));
    },
    selectionDetails: (trackIds) => {
      if (!ready) return notReady();
      const rows = trackIds.flatMap((id) => all.filter((r) => r.id === id));
      const [head] = rows;
      if (!head) return Promise.reject(new Error("That track is no longer in the library."));
      const first = detailsOf(head);
      const others = rows.slice(1).map(detailsOf);
      // Every field but the id and the My Tags, as the real backend compares.
      const compared = (Object.keys(first) as (keyof TrackDetails)[])
        .filter((key) => key !== "id" && key !== "myTags" && key !== "hasArtwork");
      const mixed: SelectionDetails["mixed"] = compared.filter((key) =>
        others.some((other) => other[key] !== first[key]),
      );
      // The mock serves a different picture for each track that has one.
      if (rows.length > 1 && rows.some((r) => r.hasArtwork)) mixed.push("artwork");
      return wait({ first: { ...first, myTags: [...first.myTags] }, count: rows.length, mixed });
    },
    trackLookups: () =>
      wait({
        keys: [...KEYS],
        genres: GENRES.filter((g) => g !== ""),
        myTagCategories: myTagCategories.map((c) => ({ ...c, tags: c.tags.map((t) => ({ ...t })) })),
      }),
    selectionMyTags: (trackIds) => {
      if (!ready) return notReady();
      const rows = trackIds.flatMap((id) => all.filter((r) => r.id === id));
      const [head, ...rest] = rows.map(detailsOf);
      if (!head) return wait([]);
      return wait(head.myTags.filter((tag) => rest.every((d) => d.myTags.includes(tag))));
    },
  };
}

/** A bare `?name` flag in the URL. */
function readFlagFromUrl(name: string): boolean {
  if (typeof location === "undefined") return false;
  return new URLSearchParams(location.search).has(name);
}

/** Focused tree fixtures for browser regressions; ordinary mock use stays full. */
function readPlaylistFixtureFromUrl(): PlaylistFixture {
  if (typeof location === "undefined") return "default";
  const fixture = new URLSearchParams(location.search).get("playlistFixture");
  return fixture === "empty" || fixture === "cueOnly" ? fixture : "default";
}

/**
 * `?link=detected|on|blocked` puts the mock on a Pro DJ LINK network, which a
 * browser has no way to be on. `detected` hears two players and a mixer with
 * LINK off, `on` serves them, `blocked` reports the ports held.
 */
/** `?played=1,2` marks those tracks as added to history by a player over LINK. */
function readPlayedFromUrl(): string[] {
  if (typeof location === "undefined") return [];
  const raw = new URLSearchParams(location.search).get("played");
  return raw ? raw.split(",").filter((id) => id !== "") : [];
}

function readLinkFromUrl(): "detected" | "on" | "blocked" | null {
  if (typeof location === "undefined") return null;
  const raw = new URLSearchParams(location.search).get("link");
  return raw === "detected" || raw === "on" || raw === "blocked" ? raw : null;
}

/** `?tracks=40000` lets the perf spec load a full-size library into the mock. */
function readMissingFromUrl(): number | null {
  if (typeof location === "undefined") return null;
  const raw = new URLSearchParams(location.search).get("missing");
  const n = raw ? Number.parseInt(raw, 10) : NaN;
  return Number.isFinite(n) && n > 0 ? n : null;
}

function readCountFromUrl(): number | null {
  if (typeof location === "undefined") return null;
  const raw = new URLSearchParams(location.search).get("tracks");
  const n = raw ? Number.parseInt(raw, 10) : NaN;
  return Number.isFinite(n) && n > 0 && n <= 200000 ? n : null;
}

/**
 * Simulated IPC latency, from `?latency=25`.
 *
 * The real backend answers `fetch_rows` in single-digit milliseconds and the
 * mock answers in zero, and the difference is not cosmetic: a race between a
 * moving window and a landing page cannot happen at zero. This is how a scroll
 * is tested against a backend that takes any time at all.
 */
function readLatencyFromUrl(): number | null {
  if (typeof location === "undefined") return null;
  const raw = new URLSearchParams(location.search).get("latency");
  const n = raw ? Number.parseInt(raw, 10) : NaN;
  return Number.isFinite(n) && n >= 0 && n <= 2000 ? n : null;
}
