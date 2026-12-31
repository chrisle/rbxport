/**
 * IPC contract.
 *
 * These types will be generated from the Rust DTOs by specta once `rbl-app`
 * lands; until then they are hand-written and the mock backend is checked
 * against the Rust view tests. Field names are camelCase to match
 * `#[serde(rename_all = "camelCase")]` on the Rust side.
 */
import type { UpdateChannel } from "@/lib/preferences";

/** A confirmed decoder load, distinct from selection and transport state. */
export type LoadedTrack = readonly [id: string, loadId: number];

/** One row of the track table. Kept flat and small: ~200 bytes of JSON. */
export interface RowDto {
  id: string;
  trackNo: number;
  title: string;
  artist: string;
  album: string;
  genre: string;
  label: string;
  comment: string;
  /** BPM x100, as rekordbox stores it. */
  bpmX100: number;
  key: string;
  durationSec: number;
  rating: number;
  /** 0 = not analysed, 1 = analysed. */
  analysed: number;
  /**
   * Analysis Lock (`djmdContent.Analysed` bit 0x80): rekordbox's lock icon in
   * the status column. Left out when false, and for device and file rows,
   * which have no collection lock.
   */
  analysisLocked?: boolean;
  /** Native labels from the requested page; never replace stored dates. */
  dateLabels?: Readonly<Record<string, string>>;
  dateAdded: string;
  releaseDate: string;
  /**
   * The track's hot cues, in slot order A to P, for the badges on the row's
   * preview waveform. Tuples rather than objects so a page of 64 rows with
   * every slot set stays inside the 64 KB response cap.
   */
  hotCues: RowCue[];
  /** Memory-cue and memory-loop start positions, in milliseconds. */
  memoryCues?: number[];
  /**
   * Each memory cue's own colour, in `memoryCues` order: `djmdCue.Color` 0-7,
   * 255 for none. Absent when none has one.
   */
  memoryCueColours?: number[];
  artworkHue: number;
  /** Whether the backend can serve artwork for this track. */
  hasArtwork: boolean;
  /**
   * The file's own name, for the Explorer's File Name column.
   *
   * Optional only so a row built before the column existed still type-checks;
   * the backend always sends it.
   */
  fileName?: string;
  /**
   * The file is not where the library says: rekordbox's `[!]` in the
   * Attribute column. Sent only when true.
   */
  missing?: boolean;
  /**
   * Extra database fields requested for visible browser columns. With
   * `location` comes `locationMappedRoot`, the start of it that a path
   * mapping put there, only when one did.
   */
  extra?: Record<string, string | number | boolean | null>;
  /** Selected Devices database row; Explorer and collection rows omit this. */
  deviceSource?: DeviceTrackSource;
}

export type TrackSource =
  | { kind: "collection" }
  | { kind: "playlist"; id: string }
  | { kind: "playlistFolder"; id: string }
  | { kind: "history"; id: string }
  /** A folder on disk, for the Explorer. An empty path is the heading, which lists nothing. */
  | { kind: "folder"; path: string }
  /** Related Tracks: what goes with `track` under a criterion. An empty track lists nothing. */
  | { kind: "related"; track: string; criterion: RelatedCriterion }
  /** The Tag List, in its own order. */
  | { kind: "tagList" }
  /**
   * A library on a USB stick, as the Devices tree opens it: one of its
   * playlists, or all its tracks for playlist `"0"`. The rows come from the
   * stick's own database. `revision` changes after an edit to the stick so
   * the view is opened again; the backend does not read it.
   */
  | { kind: "device"; path: string; format: DeviceFormat; playlist: string; revision?: number };

/** The Related Tracks section's criteria: rekordbox's own three. */
export type RelatedCriterion = "bpmKey" | "genreRecent" | "artist" | "suggestion";

/**
 * The browser columns the backend can order by: every column rekordbox
 * 7.2.11's own list sorts (its `BrowseHeaderManager::isSortableColumn`),
 * except Hot Cue, whose rekordbox sort is by a field this column does not
 * show. Each name is the column's own key.
 */
export type SortColumn =
  | "trackNo" | "title" | "artist" | "album" | "genre" | "label"
  | "comment" | "bpm" | "key" | "duration" | "rating" | "djPlayCount"
  | "dateAdded" | "releaseDate" | "size" | "year" | "sampleRate" | "bitrate"
  | "color" | "fileName" | "location" | "composer" | "albumArtist" | "remixer"
  | "originalArtist" | "mixName" | "discNo" | "trackNumber" | "fileType"
  | "bitDepth" | "lyricist" | "dateCreated" | "publishTrackInfo" | "message"
  // RBXport-only (#308): when the file was created on the file system.
  | "fileCreated";

/**
 * What the backend sorts by. The columns, plus the key round the Camelot
 * wheel: the Key column sorts by what it shows, and with the alphanumeric
 * display that is `1A` to `12B`, not the classic names' alphabet.
 */
export type SortKey = SortColumn | "keyCamelot";

export interface ViewSpec {
  source: TrackSource;
  sort: SortKey;
  descending: boolean;
  /** Free-text search, matched the way the Rust index folds it. */
  query: string;
  searchField?: import("@/lib/search").TrackSearchField;
  /**
   * The track filter bar's picks, applied by Rust after the search. Absent
   * means no filter; the sub-browser never sends one.
   */
  filter?: TrackFilter;
}

export interface ViewHandle {
  viewId: number;
  /** Row count for this view. */
  len: number;
  /** Bumped whenever the underlying library changes; stale pages are dropped. */
  gen: number;
  /**
   * The open playlist's status-bar tally, before any search or filter;
   * absent for every other list, which rekordbox does not tally.
   */
  totals?: ListTotals;
}

/** `61 Tracks, 5 hours 2 minutes, 759.7 MB`, as numbers. */
export interface ListTotals {
  tracks: number;
  seconds: number;
  bytes: number;
}

export interface TreeNode {
  id: string;
  name: string;
  kind:
    | "collection" | "histories" | "folder" | "playlist" | "history" | "allTracks" | "device"
    /** An intelligent playlist: a rule, whose tracks are whatever it admits when opened. */
    | "smartPlaylist"
    /** The Explorer heading, and a folder on disk under it. */
    | "explorer" | "directory"
    /** The Related Tracks heading, and a criterion under it. */
    | "related" | "relatedCriterion"
    /** rekordbox's Tag List: its one temporary list, kept in the library. */
    | "tagList"
    /** A line of information in the tree, not a place: nothing opens when it is clicked. */
    | "note"
    /**
     * A USB stick's own library under its device row, as rekordbox's
     * Devices tree has it: the library's heading (Device Library or
     * OneLibrary), its All Tracks and Playlists headings, and its folders
     * and playlists.
     */
    | "deviceLibrary" | "deviceAllTracks" | "devicePlaylists" | "deviceFolder" | "devicePlaylist";
  depth: number;
  /** Undefined for leaves. */
  expanded?: boolean;
  childCount?: number;
  /**
   * Its children are read when it is opened, not before, so it is a branch
   * whether or not anything sits under it yet. The Explorer's folders.
   */
  lazy?: true;
  deviceAccess?: "editable" | "review" | "diagnostic";
  deviceEditRevision?: string;
}

/** A group of macOS privacy permissions asked for on the first launch. */
export type Permission = "folders" | "drives" | "network";
/** `unknown`: there was nothing to ask with, such as no network connection. */
export type PermissionAccess = "allowed" | "denied" | "unknown";

/** Why the library did not load at startup. */
export type LibraryProblem =
  /** No library configured anywhere; one can be made at `masterDb`. */
  | { kind: "missing"; masterDb: string }
  /**
   * A library is configured at `masterDb`, not the default folder, and is
   * not there, most often because its drive is not connected: rekordbox's
   * "Cannot find Master Database" question. Nothing is made in its place;
   * `useDefaultLibrary` switches to `defaultMasterDb`'s folder instead.
   */
  | { kind: "unavailable"; masterDb: string; defaultMasterDb: string }
  /** A library, or something in its place, that would not open. */
  | { kind: "failed"; message: string };

/** One entry of Database management's drive list. */
export interface DatabaseDrive {
  /** The drive's name: its volume label, as rekordbox shows it. */
  name: string;
  /** The library's `master.db` on that drive. */
  masterDb: string;
  /** Whether it is the library open now. */
  current: boolean;
}

export interface LibrarySummary {
  trackCount: number;
  playlistCount: number;
  /** True when rekordbox is running, i.e. writes are refused. */
  readOnly: boolean;
  /** rekordbox's own DB schema version, e.g. 6000. */
  dbVersion: number | null;
}

/** A log line's level, most severe first. */
export type LogLevel = "error" | "warn" | "info" | "debug" | "trace";

/** One line this process logged, for the Log window. */
export interface LogLine {
  /** Counts up from 1 for every line the process logs. */
  seq: number;
  /** Milliseconds since the Unix epoch. */
  timeMs: number;
  level: LogLevel;
  /** The module that logged it. */
  target: string;
  /** The message, then its fields as `name=value`. */
  message: string;
}

/** The lines after a given one, and the `seq` of the oldest still held. */
export interface LogPage {
  lines: LogLine[];
  oldest: number;
}

/** What the app is costing, for the title bar's readout. */
export interface Diagnostics {
  audioLoad: number;
  audioXruns: number;
  /** Percent of one core, as the OS accounts it. Over 100 on several cores. */
  cpu: number;
  memoryMb: number;
  /** `null` where the platform will not say. */
  threads: number | null;
  openFiles: number | null;
  /**
   * Always `null` on macOS: per-process GPU is behind `powermetrics`, which
   * needs root. Reported rather than dropped, so the readout can say it is
   * unavailable instead of implying the app uses none.
   */
  gpu: number | null;
}

/** Every command returns this shape on failure. */
export interface AppErrorDto {
  /**
   * `conflict`: an Undo or Redo was refused because what it would write was
   * changed since by something outside the history; nothing was written and
   * the entry is gone (#506).
   */
  kind: "readOnly" | "notFound" | "malformed" | "cancelled" | "busy" | "conflict" | "internal";
  message: string;
  detail?: string;
}

/** Which waveform to fetch for a track. */
/**
 * Which waveform tag to read, one pair per palette of View › Color:
 *
 * - `bands` / `bandsDetail`: the three-band `PWV6` / `PWV7`, three bytes a
 *   column, which 3Band draws — every track checked in the reference
 *   library has them.
 * - `mono` / `monoDetail`: `PWAV` / `PWV3`, one byte a column (five bits of
 *   height, three of whiteness), which BLUE draws.
 * - `colour` / `colourDetail`: `PWV4` / `PWV5`, six and two bytes a column,
 *   which RGB draws.
 */
export type WaveformKind = "bands" | "bandsDetail" | "mono" | "monoDetail" | "colour" | "colourDetail";

/**
 * rekordbox's View › Color as `rekordbox3.settings` stores it, `null` where
 * it has no value: `HotCueColorType` 1 CDJ, 2 COLD1, 3 COLD2, 4 COLORFUL;
 * `ColorTypeV600` 0 BLUE, 1 RGB, 3 3Band.
 */
export interface RekordboxViewColors {
  hotCueColorType: number | null;
  waveformColorType: number | null;
}

export interface Backend {
  /** The installed rekordbox browseSetting.xml, when present. Read-only. */
  rekordboxBrowseSettings(): Promise<string | null>;
  /** rekordbox's View › Color choices from rekordbox3.settings. Read-only. */
  rekordboxViewColors(): Promise<RekordboxViewColors>;
  /**
   * The HOT CUE color exports draw uncoloured hot cues in: `cdj`, `cold1`,
   * `cold2` or `colorful`, as View › HOT CUE color names them.
   */
  setHotCueColor(color: string): Promise<void>;
  librarySummary(): Promise<LibrarySummary>;
  /** Session-only escape hatch, available only when the native process opted in. */
  disableReadOnly(): Promise<void>;
  rememberScreenAssets(ids: string[], waveformKind: WaveformKind): Promise<void>;
  playlistTree(): Promise<TreeNode[]>;
  /** Playlist rows bound to their loaded master, for selection-owned edits. */
  playlistTreeSnapshot(): Promise<{ nodes: TreeNode[]; context: string | null }>;
  openView(spec: ViewSpec): Promise<ViewHandle>;
  fetchRows(viewId: number, offset: number, len: number, extraColumns?: readonly string[]): Promise<RowDto[]>;
  /** Ids between two row indices inclusive; used for shift-click across unfetched rows. */
  viewIdsInRange(viewId: number, from: number, to: number): Promise<string[]>;
  /**
   * Raw waveform bytes for a track, or an empty array when it has no analysis.
   * Sent as bytes rather than JSON: a colour waveform is several kilobytes of
   * numbers and JSON would multiply that and cost a parse on the UI thread.
   */
  trackWaveform(
    trackId: string,
    kind: WaveformKind,
    /** Window into the tag, in entries. The detail tag is far past the cap. */
    window?: { from: number; len: number },
  ): Promise<Uint8Array>;
  /**
   * A decoded stereo PCM peak envelope for a short window around the
   * playhead. Each point is left min/max then right min/max as i16 values.
   */
  trackPcmWaveform(trackId: string, fromMs: number, toMs: number, columns: number): Promise<Uint8Array>;

  /**
   * Editing. Plain edits return the library generation; reversible edits
   * return that generation together with the shared undo/redo state.
   *
   * All of these are refused while Rekordbox is running — it holds the
   * database — and the refusal arrives as an `AppError` of kind `readOnly`.
   */
  edits: Edits;

  /**
   * Called when the library changes underneath us — after an edit, or when
   * Rekordbox itself writes. The argument is the new generation, which
   * invalidates every cached page.
   *
   * Returns an unsubscribe function.
   */
  onLibraryChanged(listener: (generation: number) => void): () => void;
  /**
   * Called when the Tag List changes, from this window or from a player
   * over LINK. No other list shows Tag List membership, so the generation
   * stays as it was and only a view of the Tag List has to reopen.
   *
   * Returns an unsubscribe function.
   */
  onTagListChanged(listener: () => void): () => void;
  /** The shared library undo stack changed, including its native-menu labels. */
  onEditHistory(listener: (history: EditHistoryState) => void): () => void;
  /**
   * Re-reads the library on request. What the analysis queue asks for once
   * it has drained: the rows drawn from each answer are then replaced by
   * the library's own, in one reload rather than one per track.
   */
  reloadLibrary(): Promise<number>;
  /**
   * A track's analysis files were rewritten, so a deck showing it redraws
   * its waveform. Returns its own unsubscribe.
   */
  onAnalysisChanged(listener: (trackId: string) => void): () => void;
  /**
   * An analysis asked to draw (`analyseTrack`'s `drawing`) has decoded more
   * of the track: `trackWaveform` now serves the waveform so far, laid out
   * over the whole track. Returns its own unsubscribe.
   */
  onAnalysisProgress(listener: (trackId: string) => void): () => void;

  /**
   * Fires when the backend has finished loading the library.
   *
   * The load runs on its own thread and takes as long as the collection is
   * big, so the first thing the interface asks for can easily arrive before
   * there is anything to answer with. Without this the window sat on
   * "Loading…" forever, because the failed first attempt was never retried.
   *
   * Returns an unsubscribe function. Native subscriptions also expose when
   * the listener has registered.
   */
  onLibraryReady(listener: () => void): (() => void) & { ready?: Promise<void> };

  /** Fires when the library could not be loaded, with the reason. */
  onLibraryProblem(listener: (problem: LibraryProblem) => void): (() => void) & { ready?: Promise<void> };

  /**
   * Why the library did not load, or null while it is loading or loaded.
   * Asked as well as listened for: with no library at all the backend gives
   * up before the window has subscribed.
   */
  libraryProblem(): Promise<LibraryProblem | null>;

  /** The macOS permissions to ask for on this computer; empty elsewhere. */
  permissionsWanted(): Promise<Permission[]>;
  /** Makes macOS ask, if it has not already, and waits for the answer. */
  requestPermission(permission: Permission): Promise<PermissionAccess>;
  /** Opens System Settings where the permission is changed. */
  openPermissionSettings(permission: Permission): Promise<void>;

  /**
   * Makes a new, empty library where rekordbox keeps one and loads it;
   * `onLibraryReady` fires when it is up. Only when `libraryProblem` said
   * `missing`; a library that has appeared since is loaded, not replaced.
   */
  createLibrary(): Promise<void>;

  /**
   * The Yes of "Cannot find Master Database", once confirmed: sets
   * rekordbox's library location to the default folder and loads what is
   * there, or reports `missing` when there is nothing to load.
   */
  useDefaultLibrary(): Promise<void>;

  /**
   * Database management's drive list: the default drive when it holds a
   * library, and every connected drive holding a rekordbox library.
   */
  databaseDrives(): Promise<DatabaseDrive[]>;

  /**
   * Switches to the library on a drive from `databaseDrives`, as choosing it
   * in rekordbox's Database management does, and starts the app again on
   * it. Rejects with the reason when it cannot.
   */
  switchLibrary(masterDb: string): Promise<void>;

  /**
   * Fires after a cue edit with the id of the track whose cues changed.
   * A deck showing that track refetches its cues; nothing else has to move.
   * Native registrations expose readiness so the initial read sees earlier edits.
   */
  onCuesChanged(listener: (trackId: string) => void): (() => void) & { ready?: Promise<void> };

  /**
   * Fires after a grid edit, undo or redo with the id of the track whose
   * grid changed. A deck showing that track refetches its beats and its
   * grid state. A tempo change also announces `onLibraryChanged`, because
   * the row's BPM column changed with it.
   */
  onGridChanged(listener: (trackId: string) => void): () => void;

  /**
   * Tracks whose file has gone. The count is exact; the list is a first page,
   * because a library can lose thousands when a drive is unplugged and a list
   * that long is neither useful nor small enough for the IPC cap.
   */
  /**
   * Analyses one track: tempo, beat grid, key and waveforms.
   *
   * Slow — a decode and a DSP pass — so callers run these one at a time.
   */
  /**
   * `keyTag` is "Write the value to the ID3 tag": the notation a key this
   * pass finds is written into the track's file in, or absent to leave the
   * file alone.
   *
   * `drawing` is for a track loaded on a deck: its waveform is served as it
   * decodes, and `onAnalysisProgress` says when there is more of it. That
   * costs a second waveform pass, so a batch leaves it off.
   */
  analysisStages(): Promise<AnalysisStageDescriptor[]>;
  analyseTrack(trackId: string, mode?: "rekordbox" | "rbxport", settings?: AnalysisSettings, keyTag?: KeyDisplay, drawing?: boolean, keyDisplay?: KeyDisplay): Promise<AnalysisResult>;

  /**
   * A track's whole beat grid, as raw bytes: seven per beat, a little-endian
   * `u32` of milliseconds, the beat's number in its bar, and a little-endian
   * `u16` of the tempo there x100.
   *
   * Whole and once per track rather than a window at a time. Windowing it
   * still re-read and re-parsed the entire analysis file on every fetch, which
   * is the expensive part; `parseBeatGrid` turns these bytes into typed arrays
   * and `beatsIn` slices the window being drawn.
   */
  trackBeats(trackId: string, deviceSource?: DeviceTrackSource): Promise<Uint8Array>;

  /**
   * The GRID panel's view of a track's grid: its tempo, how many beats,
   * whether there is anything to undo or redo, and whether it is locked.
   * Rejects as `notFound` for a track with no grid.
   */
  /** Lock metadata for selected master IDs; one read transaction, no analysis-file read. */
  anyAnalysisLocked(ids: readonly string[]): Promise<boolean>;
  /** Some selected master row is not analysis-locked (enables Analyze Track and Analysis Lock On). */
  anyAnalysisUnlocked(ids: readonly string[]): Promise<boolean>;
  gridState(trackId: string, deviceSource?: DeviceTrackSource): Promise<GridState>;

  /** A track's cue points, ordered by position. */
  trackCues(trackId: string, device?: { path: string; format: DeviceFormat; trackId: number }): Promise<Cue[]>;

  /**
   * Asks for files and adds them to the library.
   *
   * Resolves to what happened, or `null` if the picker was cancelled. Reports
   * per file rather than failing the batch: a folder with two unreadable
   * tracks should import the rest.
   */
  importFiles(): Promise<ImportReport | null>;
  /**
   * Add music from a folder: picks one or more directories and imports every
   * supported audio file under them, recursively through subfolders.
   *
   * Resolves to what happened, or `null` if the picker was cancelled. Reports
   * per file like {@link importFiles}, so a stray unreadable track in the tree
   * does not sink the rest.
   */
  importFolder(): Promise<ImportReport | null>;
  /** Adds these files to the library: the Explorer's Import To Collection. */
  importPaths(paths: string[]): Promise<ImportReport>;
  /** The audio files an import of these paths would take, folders walked, none imported. */
  listImportFiles(paths: string[]): Promise<string[]>;
  /**
   * One slice of a larger import. The library is not re-read afterwards, so
   * the caller calls {@link reloadLibrary} once after the last slice.
   */
  importPathsSlice(paths: string[]): Promise<ImportReport>;
  /**
   * A folder from Finder or Explorer dropped onto the Playlists root or a
   * playlist folder: one playlist under `parent` named after the folder,
   * holding every audio file under it with subfolders flattened, as
   * rekordbox does. A same-named sibling stops it with nothing written and
   * comes back as `conflict`; call again with `replace` set to that id to
   * replace it, or with `copy` to import the folder beside it under the next
   * free name (`"<name> (1)"`, reported in `renamed`). `copy` on the first
   * call does that without stopping. `at` is the drop's insert index under
   * `parent` (omitted: the end); rekordbox puts every folder of one drop at
   * the same index, so pass each folder the `at` the previous one returned.
   * Each folder is one transaction.
   */
  importFolderPlaylist(
    path: string, parent: string, replace?: string, at?: number | null, copy?: boolean,
  ): Promise<FolderPlaylistReport>;
  /**
   * Export Loop As WAV: asks where, then writes the loop's stretch of the
   * track as a WAV. Resolves to the frames written, or null when cancelled.
   */
  exportLoopWav(track: string, title: string, inMs: number, outMs: number): Promise<number | null>;
  /**
   * Export a playlist to a file, where the platform's save dialog says:
   * `m3u8`, or rekordbox's tab-separated `txt`. Resolves to how many tracks,
   * or null when cancelled.
   */
  exportPlaylistFile(playlistId: string, name: string, format: "m3u8" | "txt", kind?: TreeNode["kind"]): Promise<number | null>;
  /**
   * Imports a rekordbox XML collection chosen in the platform's file
   * dialog: its files into the library, its playlists, and the cues of each
   * track that landed. Null when the dialog is cancelled.
   *
   * When folders or playlists the file holds already stand in the library
   * under the same parent with the same name, `confirmReplace` is asked
   * first, as rekordbox asks: true replaces them with the file's, false
   * imports nothing at all and resolves to null.
   */
  importXml(confirmReplace: ConfirmReplace): Promise<XmlImportReport | null>;
  /**
   * Asks for Music.app's Library.xml and imports its tracks and playlists,
   * asking `confirmReplace` as {@link importXml} does.
   */
  importItunes(confirmReplace: ConfirmReplace): Promise<XmlImportReport | null>;
  /**
   * The iTunes / Music library at its usual place, for the Sync Manager's
   * iTunes column. Null when no shared `Library.xml` is found, so the column
   * can offer {@link chooseItunesLibrary} instead.
   */
  itunesDefaultLibrary(): Promise<ItunesLibrary | null>;
  /**
   * Picks an iTunes / Music `Library.xml` in the file dialog and reads its
   * playlist tree. Null when the dialog is cancelled.
   */
  chooseItunesLibrary(): Promise<ItunesLibrary | null>;
  /**
   * Reads the iTunes / Music `Library.xml` at `path`: the file saved as
   * Preferences › Advanced › Database › iTunes Library File, read again each
   * time the Sync Manager opens. Rejects when it is missing or not one.
   */
  itunesLibraryAt(path: string): Promise<ItunesLibrary>;
  /**
   * Imports the ticked iTunes playlists — `itunes:<index>` ids from an
   * {@link ItunesLibrary} tree — into the library, folders above them kept.
   */
  importItunesSelected(path: string, ids: readonly string[], confirmReplace: ConfirmReplace): Promise<XmlImportReport | null>;
  /**
   * Writes the collection as rekordbox's XML where the platform's save
   * dialog says; resolves to how many tracks, or null when cancelled.
   */
  exportXml(): Promise<number | null>;

  /**
   * Writes a playlist (or a folder's playlists) to the stick mounted at
   * `destination`, one of `listDevices`'s paths. rekordbox exports to a
   * connected device and never asks for a folder, and neither does this
   * (#142).
   *
   * Resolves to what was written. A destination that already holds one of
   * our exports is synced rather than rewritten.
   */
  exportPlaylist(
    playlistId: string,
    destination: string,
    /** What a stick with no settings of its own is given; see `StickDefaults`. */
    defaults?: StickDefaults,
    /** Remove RBXport-exported music outside the playlists being synced. */
    deleteUnlistedMusic?: boolean,
    /** Convert incompatible USB copies; undefined preserves the source format. */
    compatibilityFormat?: "wav" | "aiff" | "mp3",
    xdjR1Support?: boolean,
    binding?: DirectExportBinding,
  ): Promise<ExportReport>;

  /**
   * Export Track: puts tracks on a stick on their own, in no playlist,
   * beside what the stick already holds. A later sync keeps them unless
   * deleteUnlistedMusic is enabled.
   */
  exportTracksToDevice(tracks: string[], destination: string, defaults?: StickDefaults, compatibilityFormat?: "wav" | "aiff" | "mp3", xdjR1Support?: boolean, binding?: DirectExportBinding): Promise<ExportReport>;

  /**
   * rekordbox's reference browse categories and sort options: what a
   * fresh export writes when the Preferences window has not changed them.
   */
  referenceStickSettings(): Promise<ReferenceStickSettings>;

  /** A track's phrase structure, empty when it has no `PSSI` tag. */
  trackPhrases(trackId: string): Promise<Phrase[]>;
  /**
   * PHRASE EDIT: `cut` splits the phrase under `beat` (1-based, on the
   * track's grid), `clear` takes it out. Resolves to whether anything
   * changed; `onAnalysisChanged` says so as well.
   */
  editPhrase(trackId: string, beat: number, action: "cut" | "clear"): Promise<boolean>;

  /**
   * Per-column vocal presence, empty when the track has no `PVDI` tag.
   *
   * Raw bytes rather than JSON: this is one value per overview column.
   */
  trackVocals(trackId: string): Promise<Uint8Array>;

  /** Opens an https address in the person's browser. */
  openUrl(url: string): Promise<void>;
  /** The explicit cross-platform path mappings kept on this computer (#1057). */
  getPathMappings(): Promise<PathMappingsState>;
  /** Unresolved source roots; with `parent`, that root's child folders. */
  discoverPathRoots(parent?: string): Promise<PathRoot[]>;
  /** What a draft rule list would do, without saving or writing anything. */
  previewPathMappings(rules: PathRule[]): Promise<PathMappingPreview>;
  /** Keeps the rules on this computer and re-resolves the library; rejects an invalid or duplicate rule. */
  savePathMappings(rules: PathRule[]): Promise<PathMappingsState>;
  /** What writing the saved rules into the library would change; writes nothing. */
  planMappedPathWrite(): Promise<MappedPathWritePlan>;
  /** The only call that writes mapped paths into the library; refused unless `confirm` is true. */
  writeMappedPaths(request: { confirm: boolean; backup: boolean; expectedTracks: number }): Promise<MappedPathWriteReport>;
  /** The backups this app has taken, newest first. */
  listBackups(): Promise<Backup[]>;
  /** The configured directory, including before the first backup exists. */
  backupDirectory(): Promise<string>;
  /** Opens the configured backup folder in the system file manager. */
  openBackupDirectory(): Promise<void>;
  /** Logical sizes of the current library contents included in a backup. */
  backupSizes(refresh?: boolean): Promise<BackupSizes>;
  startBackup(): Promise<void>;
  cancelBackup(): Promise<void>;
  backupProgress(): Promise<BackupProgress>;
  /** Copies the library aside now; resolves to where the copy went. */
  backUpLibrary(): Promise<string>;
  /** Persist the default folder used for future backups. Existing files stay where they are. */
  setBackupDirectory(directory: string): Promise<string>;
  deleteBackup(path: string): Promise<void>;
  /**
   * Reports progress while an export runs and returns its own unsubscribe.
   * Native registration can finish asynchronously. Synchronous backends omit readiness.
   */
  onExportProgress(listener: (progress: ExportProgress) => void): (() => void) & { ready?: Promise<void> };
  exportProgress(): Promise<ExportProgress[]>;
  /** Called per track while an XML collection is being imported (done of total). */
  onImportProgress(listener: (progress: ExportProgress) => void): () => void;
  cancelExport(path: string): Promise<void>;
  /**
   * A yes-or-no question in the platform's own dialog; false when dismissed.
   * `title` heads the dialog where rekordbox gives its own a title.
   */
  confirm(message: string, labels?: { yes: string; no: string; title?: string }): Promise<boolean>;
  /** A message in the platform's own dialog, with one OK button. */
  tell(message: string, title: string): Promise<void>;
  /** The volumes an export could be written to, and what is on each. */
  listDevices(): Promise<Device[]>;
  /**
   * Called when a volume is mounted or unmounted, so the panel can refresh
   * without waiting for focus or a click. Returns its own unsubscribe.
   * Native registrations expose readiness so the initial scan can catch up.
   */
  onDevicesChanged(listener: () => void): (() => void) & { ready?: Promise<void> };

  /**
   * Native menu clicks, as the item's id.
   *
   * One subscription rather than one per item, so adding a menu item does not
   * mean adding another listener. Returns its own unsubscribe.
   */
  onMenu(listener: (id: string) => void): () => void;

  /** Rebuilds the native application menu with the active UI translations. */
  setMenuLabels(labels: Readonly<Record<string, string>>, released: readonly string[]): Promise<void>;
  setKeyboardCapture(active: boolean): Promise<void>;

  /** Current playlist/device destinations for native menu submenus. */
  setMenuTargets(targets: Readonly<Record<string, readonly { id: string; name: string }[]>>): Promise<void>;

  /** Greys or enables native menu items by id (the Track and Playlist menus). */
  setMenuEnabled(items: Readonly<Record<string, boolean>>): Promise<void>;

  /**
   * AppleScript's requests to the window: each is run with `handle` and its
   * reply sent back, and the backend is told once they can be heard.
   * Returns its own unsubscribe.
   */
  serveScripts(handle: (request: ScriptRequest) => Promise<ScriptReply>): () => void;
  /**
   * Keeps the backend's copy of the preferences current, for scripts to
   * read: the whole set, as `src/lib/preferences.ts` stores it.
   */
  mirrorPreferences(preferences: object): Promise<void>;

  /** LINK as it stands: on or off, on what, and who is listening. */
  linkStatus(): Promise<LinkStatus>;
  /** Players and mixers heard on the network, whether or not LINK is on. */
  linkPeers(): Promise<LinkPeerSeen[]>;
  /** Called as the set of devices heard on the network changes (from start). */
  onLinkPeers(listener: (peers: LinkPeerSeen[]) => void): () => void;
  /**
   * Turns LINK on: the app announces itself as `rekordbox` on the named
   * interface (the first one when none is given) and serves the library to
   * every player that asks. Refused, with the reason, while rekordbox runs.
   */
  startLinkExport(iface?: string, settings?: LinkDeviceSettings, keySort?: "alphabetical" | "musical", exportName?: string): Promise<LinkStatus>;
  stopLinkExport(): Promise<LinkStatus>;
  /** Tells a CDJ on the link to load a specific track from our library. */
  loadTrackOnLink(playerNumber: number, trackId: string): Promise<void>;
  /** Becomes the network's tempo master, or resigns; returns fresh status. */
  setLinkMaster(on: boolean): Promise<LinkStatus>;
  /** Nudges the master tempo by `deltaBpm` (rekordbox's −/+ is ±1). */
  nudgeLinkMaster(deltaBpm: number): Promise<LinkStatus>;
  /** Takes the current master player's tempo as the master tempo (⟳). */
  takeLinkMasterTempo(): Promise<LinkStatus>;
  /** Called as LINK turns on or off and as the players change. */
  onLinkStatus(listener: (status: LinkStatus) => void): () => void;
  /** Visible rows sharing a file with a confirmed loaded deck (bounded to128 rows,2 decks). */
  loadedRows(rows: readonly string[], tracks: readonly LoadedTrack[]): Promise<string[]>;
  /**
   * The tracks the track list colours as played, by id: those the deck
   * recorded a play of, and while LINK is on those a player added to its
   * history (#540).
   */
  playedTracks(): Promise<string[]>;
  /** Coloring of played tracks › RESET: nothing is coloured as played. */
  resetPlayedTracks(): Promise<void>;
  setResetLinkColorsOnExit(reset: boolean): Promise<void>;
  /** Called as the played tracks change; LINK turning on or off is `onLinkStatus`. */
  onPlayedChanged(listener: () => void): () => void;

  /**
   * The decks.
   *
   * Playback is in Rust — see `crates/rbl-deck`. The audio device is not
   * opened until one of these is called, so a window nobody has played
   * anything in holds no device at all.
   *
   * Position does not come back from any of these: it arrives on `onDeckTick`
   * ten times a second and the interface extrapolates between ticks.
   */
  deckLoad(deck: DeckId, trackId: string, loadId: number): Promise<void>;
  deckUnload(deck: DeckId): Promise<void>;
  deckPlay(deck: DeckId): Promise<void>;
  /**
   * Starts a deck after `delayMs` of silence, counted by the audio callback:
   * quantized play on a synced deck, held for the master's next beat.
   */
  deckPlayAfter(deck: DeckId, delayMs: number): Promise<void>;
  deckPause(deck: DeckId): Promise<void>;
  deckSeek(deck: DeckId, positionMs: number): Promise<void>;
  /** Moves the playhead by `byMs` from where the engine has it now. */
  deckMove(deck: DeckId, byMs: number): Promise<void>;
  /** Count grid beats from the engine's head when the command arrives. */
  deckMoveGrid(deck: DeckId, gridTimesMs: number[], beats: number): Promise<void>;
  /**
   * Sets a loop between two points and turns it on. A head already past
   * the out point goes back to the in point. The deck rounds at the out
   * point itself, on the frame, with nothing faded at the seam.
   */
  deckSetLoop(deck: DeckId, inMs: number, outMs: number): Promise<void>;
  /** Move loop bounds and the engine head together by grid-derived distances. */
  deckMoveLoop(deck: DeckId, inMs: number, outMs: number, headByMs: number,
    gridTimesMs: number[], beats: number): Promise<void>;
  /** Arm a saved Kind-4 memory loop, or pass nulls to run straight through. */
  deckSetActiveLoop(deck: DeckId, inMs: number | null, outMs: number | null): Promise<void>;
  /** RELOOP (on): back in from the in point. EXIT (off): out, the range kept. */
  deckLoopActive(deck: DeckId, on: boolean): Promise<void>;
  deckClearLoop(deck: DeckId): Promise<void>;
  /**
   * Dragging the waveform like a record.
   *
   * Between `deckScrubBegin` and `deckScrubEnd` the deck reads a decoded
   * window at the drag's own rate — forwards, backwards, and silent when the
   * pointer stops — rather than seeking. A seek per pointer move gives the
   * right place at the wrong speed: a burst of normal-speed audio each time.
   */
  deckScrubBegin(deck: DeckId): Promise<void>;
  deckScrubTo(deck: DeckId, positionMs: number): Promise<void>;
  deckScrubEnd(deck: DeckId): Promise<void>;
  /** The master output level, 0 to +2 dB. It arrives back on the next tick. */
  setMasterLevel(level: number): Promise<void>;
  /**
   * The outputs the audio could go to, and which is in use.
   *
   * Read on each call rather than cached: an interface is plugged in while the
   * app is open more often than not.
   */
  audioDevices(): Promise<AudioDevices>;
  /** Choose one, or `null` for the system's own. Takes effect on the next play. */
  setAudioDevice(device: string | null): Promise<void>;
  /**
   * Moves updates to `channel`, dropping a download it does not carry that is
   * not in place yet.
   */
  setUpdateChannel(channel: UpdateChannel): Promise<void>;
  /**
   * Asks the download server for the newest version on `channel`.
   *
   * `version` is null when this build is the newest; otherwise `changes`
   * holds the release notes between the two, newest first, and the update is
   * held for `downloadUpdate`. `ready` says when that version was already
   * downloaded this run, so there is nothing to fetch again.
   */
  checkForUpdate(channel: UpdateChannel): Promise<UpdateCheck>;
  /** A completed download held by this process, without asking the network. */
  readyUpdate(): Promise<UpdateReady | null>;
  /**
   * Downloads what the last check found and puts it in place: swapped on
   * disk where the app can be while it runs (macOS, an AppImage), so the
   * next launch is the new version; staged for the quit on Windows. Resolves
   * to what happened.
   */
  downloadUpdate(): Promise<UpdateReady>;
  /**
   * Runs the downloaded update now: a restart into one that is in place, or
   * the staged installer, which brings the app back itself. Resolves only
   * if that failed — a success ends the process.
   */
  restartToUpdate(): Promise<void>;
  /** The download's progress, about ten times a second while it runs. */
  onUpdateProgress(listener: (progress: UpdateProgress) => void): () => void;
  /** The master limiter as it stands. */
  masterLimiter(): Promise<Limiter>;
  /** Sets the master limiter; what comes back is what the engine could set. */
  setMasterLimiter(limiter: Limiter): Promise<Limiter>;
  /**
   * How fast a deck plays, as a multiple of the file's own speed.
   *
   * A ratio rather than a BPM: what BPM that comes to depends on the track,
   * and the deck does not need to know the track's to play it faster.
   */
  deckTempo(deck: DeckId, tempo: number): Promise<void>;
  /** Master Tempo: whether the pitch is held while the speed changes. */
  deckMasterTempo(deck: DeckId, on: boolean): Promise<void>;
  /** A click on every beat of the deck's grid while it plays. */
  deckMetronome(deck: DeckId, on: boolean): Promise<void>;
  /**
   * The grid the deck's metronome clicks on, as milliseconds and whether
   * each beat is a downbeat. Nothing is saved.
   */
  setMetronomeGrid(deck: DeckId, beats: [number, boolean][]): Promise<void>;
  /** The key, in semitones from the track's own; −12 to 12. */
  deckKeyShift(deck: DeckId, semitones: number): Promise<void>;
  /** Preferences › Audio › Metronome: which click (1 to 3) and how loud. */
  setMetronome(sound: 1 | 2 | 3, volume: "small" | "middle" | "large"): Promise<void>;
  /**
   * Preferences › Audio › Sample Rate and Buffer size, asked of the device
   * the next time a deck plays. Either may be left to the device.
   */
  setAudioConfig(sampleRate: number | null, bufferFrames: number | null): Promise<void>;
  /**
   * One deck's channel strip.
   *
   * Knob positions rather than decibels: what a position means is the mixer's
   * to decide and it changes with the EQ / ISOLATOR switch, so the interface
   * never has to know the curve. 0.5 is centre and 0.5 is unity.
   */
  setChannelBand(deck: DeckId, band: EqBand, position: number): Promise<void>;
  /** Kill a band: the knob at the bottom of whichever curve is in use. */
  setChannelKill(deck: DeckId, band: EqBand, killed: boolean): Promise<void>;
  /** The deck's gain, 0 to 2 — up to +6 dB, as a mixer's trim gives. */
  setChannelTrim(deck: DeckId, trim: number): Promise<void>;
  /** The crossfader: 0 is deck A alone, 1 is deck B alone, 0.5 is both. */
  setCrossfade(position: number): Promise<void>;
  /** EQ or ISOLATOR — the bottom of each band's travel, and nothing else. */
  setEqCurve(isolator: boolean): Promise<void>;
  /** Both decks now, to anchor the interface when it starts. */
  deckState(): Promise<Tick>;
  /**
   * The browser's preview player: a click on a row's waveform plays the track
   * from there without loading it onto a deck, and pauses the decks, as
   * rekordbox does outside PERFORMANCE mode. Its own player, so it has no
   * tick: the interface asks `previewState` while it plays.
   */
  previewPlay(trackId: string, positionMs: number): Promise<void>;
  previewStop(): Promise<void>;
  previewState(): Promise<PreviewState>;
  /** Both decks, ten times a second, and only while something is playing. */
  onDeckTick(listener: (tick: Tick) => void): () => void;
  /**
   * The master's meters, thirty times a second.
   *
   * Its own event because it is wanted three times as often as the decks and
   * is a twentieth of the size. The peaks are cleared as they are read, so
   * each one is the loudest sample since the last.
   */
  onMeters(listener: (meters: Meters) => void): () => void;
  /** A deck has finished loading a track, or could not. */
  onDeckEvent(listener: (event: DeckEvent) => void): () => void;
  /** The audio engine was replaced after its device or stream format changed. */
  onDeckReset(listener: () => void): () => void;

  /** A reading of this process, sampled on demand. */
  appDiagnostics(): Promise<Diagnostics>;
  /** The version this build carries, for About; no network is asked. */
  appVersion(): Promise<string>;
  /** Opens the current application log with the OS default handler. */
  openLog(): Promise<void>;
  /**
   * Opens the Log window, or brings the open one to the front. False where
   * there are no windows — a browser — and the shell draws the log over itself.
   */
  openLogWindow(): Promise<boolean>;
  /** The lines this process has logged after line `after`; 0 for all held. */
  logLines(after: number): Promise<LogPage>;
  /** Opens the folder the daily log files are in. */
  openLogFolder(): Promise<void>;
  /** Asks where with the save dialog and writes `text` there; null when cancelled. */
  saveLogText(text: string): Promise<string | null>;
  /** Puts a status-bar message in the log, so it can be read after it is gone. */
  logStatusMessage(failed: boolean, text: string): Promise<void>;

  /** Shows a track's file in the Finder. */
  revealTrack(trackId: string): Promise<void>;

  /**
   * A page of the Missing File Manager's list, `limit` tracks from `offset`.
   * `rescan` checks every track's file again; otherwise the page comes from
   * the last check. `keepOrder` makes such a check keep the list's sorted
   * order, as rekordbox's list keeps it after a relocate or delete.
   */
  missingTracks(offset: number, limit: number, rescan: boolean, keepOrder?: boolean, snapshot?: string): Promise<MissingTracks>;
  /**
   * Whether a track's file is gone, looked at now: rekordbox looks again
   * at the one row selected (`BrowseBasicView::updateMissingStatus`).
   * `null` for an id that is not a collection track.
   */
  trackMissing(trackId: string): Promise<boolean | null>;
  /**
   * A click on a Missing File Manager column heading: the list, as it
   * stands, sorted by that column, forwards or backwards, rekordbox's way
   * (`relocate::sorted_rows`).
   */
  sortMissingTracks(column: MissingColumn, forwards: boolean, snapshot?: string): Promise<void>;
  /**
   * The Missing File Manager's Delete: the missing tracks named, or every
   * still-missing track in this scan when `tracks` is null, leave the collection and every
   * playlist. Resolves to how many went.
   */
  removeMissingTracks(tracks: string[] | null, snapshot?: string): Promise<number>;
  /**
   * Collection tracks that have never been analysed and whose file is there,
   * a page of at most `limit` (1 to 128) scanned from row `from`. Ask again
   * from `next` until it is null.
   */
  unanalysedTracks(from: number, limit: number): Promise<UnanalysedTracks>;
  /** Tracks that share a title and an artist, the first `limit` groups listed. */
  findDuplicates(limit: number): Promise<Duplicates>;

  /**
   * Relocate's file chooser for one track, under `title`, showing only
   * files of `fileName`'s extension, opened in `folder` when given.
   * Resolves to the chosen path, or `null` if they cancelled.
   */
  chooseRelocateFile(title: string, fileName: string, folder: string | null): Promise<string | null>;
  /**
   * Points a missing track at a free file and reports skipped destinations.
   */
  relocateTrack(trackId: string, path: string, snapshot?: string): Promise<RelocateReport>;
  /** Freeze missing members of a browser selection before any picker opens. */
  beginBrowserRelocation(tracks: string[], context: string): Promise<string>;
  /**
   * The named tracks whose file is missing, in the order named; at most 128
   * are looked at per call.
   */
  relocationTargets(tracks: string[], snapshot?: string): Promise<MissingTrack[]>;
  /**
   * Relocate's "find other missing file using the location of this track":
   * each named missing track found where it would be had it moved from
   * `from` to `to` is pointed there. Resolves to how many were found.
   */
  relocateByLocation(tracks: string[], from: string, to: string, snapshot?: string): Promise<RelocateReport>;

  /**
   * Points missing tracks at a file of the same name found under the search
   * folders, in rekordbox's order: the tracks named, or every missing track
   * when `tracks` is null. A track whose name is found nowhere is left
   * missing.
   */
  autoRelocate(search: RelocateSearch, tracks: string[] | null, snapshot?: string): Promise<RelocateReport>;
  onRelocateProgress(listener: (progress: RelocateProgress) => void): (() => void) & { ready?: Promise<void> };
  cancelAutoRelocate(id: string): Promise<void>;

  /** Opens a folder picker; null when it is cancelled. */
  pickFolder(title: string): Promise<string | null>;
  /** The platform's file dialog for one JPEG or PNG; null when cancelled. */
  pickImage(title: string): Promise<string | null>;

  /**
   * Opens the Preferences window on `pane`, or turns the open one to it.
   * False where there are no windows — a browser — and the shell draws the
   * Preferences over itself instead.
   */
  openPreferences(pane: string): Promise<boolean>;

  /**
   * The Preferences window asking the main one for something only it holds:
   * the browser's columns or the panes' widths put back, or a check for
   * updates, whose window belongs to the main one. Returns its own
   * unsubscribe.
   */
  onPreferencesReset(listener: (what: PreferencesRequest) => void): () => void;
  requestPreferencesReset(what: PreferencesRequest): Promise<void>;

  /** Closes the window this runs in; nothing in a browser. */
  closeWindow(): Promise<void>;

  /**
   * Opens the Sync Manager window, or brings the open one to the front.
   * False where there are no windows — a browser — and the shell draws the
   * manager over itself instead.
   */
  openSyncWindow(): Promise<boolean>;
  /** Opens the existing main-owned manager; true only after it is shown. False in a browser. */
  openMissingFiles(): Promise<boolean>;
  onMissingFilesRequested(listener: (id: string) => void): () => void;
  missingFilesReady(id: string, opened: boolean): Promise<boolean>;
  openReportWindow(): Promise<boolean>;
  reportAttachment(): Promise<string>;
  openReportAttachment(attachment: string): Promise<void>;

  /**
   * What `syncDevices` would use and give back on each stick, from the record
   * the stick holds. Writes nothing.
   */
  estimateSync(
    playlists: string[],
    destinations: string[],
    deleteUnlistedMusic?: boolean,
    compatibilityFormat?: "wav" | "aiff" | "mp3",
    xdjR1Support?: boolean,
  ): Promise<SyncEstimate[]>;

  /**
   * Writes the same playlists to every destination, one after another, and
   * says how each fared. A stick that fails does not stop the rest: its
   * entry carries the error and the others their reports.
   */
  syncDevices(
    playlists: string[],
    destinations: string[],
    /** What a stick with no settings of its own is given; see `StickDefaults`. */
    defaults: StickDefaults | undefined,
    /** Override the automatic sync flag on every destination. Omit it to keep each device's saved flag. */
    automatic?: boolean,
    ejectAfterSync?: boolean,
    /** Remove RBXport-exported music outside the playlists being synced. */
    deleteUnlistedMusic?: boolean,
    /** Convert incompatible USB copies; undefined preserves the source format. */
    compatibilityFormat?: "wav" | "aiff" | "mp3",
    /** Read every exported asset instead of trusting unchanged receipts. */
    verifyAll?: boolean,
    xdjR1Support?: boolean,
    expectedVolumeIds?: Record<string, string>,
    migration?: SyncMigrationBinding,
  ): Promise<SyncDeviceReport[]>;

  /** Missing source audio in the exact playlists selected for USB export. */
  validateExportFiles(playlists: string[]): Promise<MissingExportFile[]>;

  /** Safely eject a mounted USB device; fails if it is in use. */
  ejectDevice(path: string, volumeId?: string): Promise<void>;

  /**
   * Erases every partition on the stick, then formats it as one FAT32
   * partition, or a FAT32 and an HFS+ one, keeping its name. Fails if it is
   * in use.
   */
  formatDevice(path: string, layout: FormatLayout): Promise<void>;

  /** What a stick was last synced with, and what it holds now. */
  deviceSyncState(path: string): Promise<DeviceSyncState>;
  /**
   * Brings cues and grids, play history, CDJ/mixer settings and changed ratings
   * back from a stick. `unchanged` counts tracks whose cues and grid already
   * match the library; they are not rewritten. `uncountedHistoryPlays`
   * counts plays added to Histories from a stick without verified history
   * tracking, whose DJ Play Count was left unchanged.
   */
  importUsb(path: string, cues: boolean, history: boolean, settings: boolean, ratings: boolean): Promise<{ tracks: number; histories: number; settings: number; ratings: number; skipped: number; unchanged?: number; warnings?: string[]; ambiguousHistoryOrder?: string[]; conflictingHistories?: string[]; uncountedHistoryPlays?: number }>;

  /**
   * An intelligent playlist's rule, for the editor; an empty "all" for a
   * rule that does not parse. Rejects a rule that nests groups.
   */
  smartRule(playlist: string): Promise<SmartRule>;

  /**
   * Each stick as a sync reaches it and leaves it, so a run over several
   * sticks can say which one it is on. Returns its own unsubscribe.
   */
  onSyncProgress(listener: (progress: SyncProgress) => void): () => void;

  /**
   * The values the track filter bar can offer for a list: which whole BPMs
   * and which keys it holds, counted over the source and query alone so a
   * picked value never hides the others. Rust tallies them in one pass; the
   * frontend never scans rows for this.
   */
  filterValues(spec: ViewSpec): Promise<FilterValues>;

  /**
   * The eight track colours' names, 1 to 8 at indices 0 to 7: the library's
   * own (`djmdColor.Commnt`) where it renamed one, the stock name otherwise.
   * Read through `useColorNames`, which asks again on `onLibraryChanged`.
   */
  colorNames(source?: Pick<DeviceTrackSource, "path" | "format">): Promise<string[]>;

  /**
   * What a selected device's six tabs show: the display settings a player
   * reads from `DEVSETTING.DAT`, and the name, browse categories, sort
   * options, sub-column and colour comments in `exportLibrary.db`. A stick
   * that holds none of it still answers, with the defaults and the presence
   * flags clear.
   */
  deviceSettings(path: string): Promise<DeviceSettings>;
  inspectDeviceCatalogs(path: string, reviewMigration?: boolean, volumeId?: string): Promise<CatalogInspection>;
  applyDevicePlaylistMigration(path: string, volumeId: string, revision: string, excluded: MigrationChoice[]): Promise<string>;
  recoverDeviceCatalogs(path: string, volumeId: string): Promise<void>;
  reviewDeviceDuplicates(path: string, volumeId: string): Promise<DeviceDuplicatePreview>;
  removeDeviceDuplicates(path: string, volumeId: string, revision: string, selected: number[]): Promise<number>;
  deviceCatalogBackups(path: string, volumeId: string): Promise<DeviceCatalogBackup[]>;
  backupDeviceCatalogs(path: string, volumeId: string): Promise<void>;
  previewDeviceCatalogRestore(path: string, volumeId: string): Promise<string>;
  restoreDeviceCatalogs(path: string, volumeId: string, backupId: string, revision: string): Promise<void>;
  deviceLibraryBackups(path: string, volumeId: string): Promise<LocalDeviceBackups>;
  setDeviceLibraryBackupOnEject(path: string, volumeId: string, enabled: boolean): Promise<void>;
  backupDeviceLibrary(path: string, volumeId: string): Promise<void>;
  restoreDeviceLibrary(path: string, volumeId: string, backupId: string, revision: string, audioFolder: string | null): Promise<void>;
  /**
   * Gives a stick that holds an export but no DEVSETTING.DAT the DJ System
   * defaults, as rekordbox does when its device panel opens; a stick that
   * has one keeps it. Resolves to what the stick now holds.
   */
  writeDeviceDefaults(path: string, defaults: StickDefaults): Promise<DeviceSettings>;
  /** Writes them back and resolves to what the stick now holds. */
  saveDeviceSettings(path: string, settings: DeviceSettings, observed: DeviceSettings): Promise<DeviceSettings>;
  jogImage(path: string | null, volumeId: string | null, action: JogImageAction, source?: string): Promise<JogImageState>;
  /**
   * Gives a stick with no database the folders rekordbox creates on connect
   * (an empty database from `defaults`), and reads its settings back. A
   * stick that has one is only read.
   */
  ensureDeviceLibrary(path: string, defaults: StickDefaults | undefined): Promise<DeviceSettings>;

  /**
   * The Explorer.
   *
   * Where it starts, and one folder's subfolders when that folder is opened.
   * Nothing is read ahead: a volume costs one directory read of its top
   * level until somebody opens something under it. A folder that cannot be
   * read answers with no children rather than an error.
   */
  explorerRoots(): Promise<ExplorerRoot[]>;
  explorerChildren(path: string): Promise<ExplorerChildren>;

  /**
   * The libraries on a stick, Device Library first, each with its playlist
   * tree. A stick with neither answers with none.
   */
  deviceLibraries(path: string): Promise<DeviceLibrary[]>;
  /** Maps collection track ids to rows already in one of a stick's libraries. */
  devicePlaylistCollectionTracks(path: string, format: DeviceFormat, tracks: string[]): Promise<(string | null)[]>;
  /**
   * Changes a logical device playlist against its browser revision. The
   * format selects the physical catalog used for row lookups.
   */
  devicePlaylistEdit(path: string, format: DeviceFormat, edit: DevicePlaylistEdit, revision?: string): Promise<DevicePlaylistEditResult>;
  /** Analyse files already on this stick and add them to an existing device playlist in one publication. */
  devicePlaylistAddFiles(path: string, format: DeviceFormat, playlist: string, tracks: readonly string[], options?: { xdjR1Support: boolean; keyDisplay: KeyDisplay; revision?: string }): Promise<DevicePlaylistEditResult>;
  devicePlaylistAddCollection(path: string, format: DeviceFormat, playlist: string, tracks: readonly string[], options: {
    revision: string; duplicates: boolean; compatibilityFormat?: "wav" | "aiff" | "mp3" | undefined; xdjR1Support: boolean;
  }): Promise<DevicePlaylistEditResult>;
  /**
   * The rows of `tracks` whose track a stick playlist already holds, each
   * once: what rekordbox asks Add or Skip about before adding. Only reads.
   */
  devicePlaylistDuplicates(path: string, format: DeviceFormat, playlist: string, tracks: string[]): Promise<string[]>;
  /**
   * Import Playlist over one of a stick's playlists, as rekordbox's Devices
   * tree does: a playlist at the end of the collection's top level with the
   * stick playlist's tracks in its order. `missing` says what happens to a
   * track the collection does not have: `copy` copies its file to
   * `PioneerDJ/Imported from Device` in the Music folder and imports it
   * (never over an existing file), with the stick's BPM, key, analysis
   * files and cues, `matched` leaves it out, `cancel` imports nothing.
   * `destination` is the folder picked with Change… for the copies, an
   * existing folder; null or absent for `PioneerDJ/Imported from Device`.
   * Writes the user's library; the stick is only read.
   */
  devicePlaylistImport(path: string, format: DeviceFormat, id: string, missing: DeviceImportMissing, destination?: string | null): Promise<DevicePlaylistImportResult>;
  /**
   * What Import Playlist would copy for one of a stick's playlists, for the
   * question rekordbox asks first, copying to `destination` (see
   * `devicePlaylistImport`). Only reads.
   */
  devicePlaylistImportPlan(path: string, format: DeviceFormat, id: string, destination?: string | null): Promise<DevicePlaylistImportPlan>;

  /**
   * One track's full record: what the information panel's Summary and Info
   * tabs show and the row DTO does not carry.
   *
   * A point read by id, not a widening of the index — the twenty-odd columns
   * are wanted for one track at a time. About 1 KB.
   */
  trackDetails(trackId: string): Promise<TrackDetails>;
  trackPlaylists(trackId: string): Promise<RelatedPlaylist[]>;
  /** The history sessions that played a track, for the browser header's path list. */
  trackHistories(trackId: string): Promise<RelatedPlaylist[]>;

  /**
   * Several tracks for the information panel's multiple selection: the
   * first one's record and which fields differ. `trackIds` in the order the
   * list reports the selection.
   */
  selectionDetails(trackIds: readonly string[]): Promise<SelectionDetails>;

  /** What the Info tab's Key and Genre dropdowns offer: what the library holds. */
  trackLookups(): Promise<TrackLookups>;

  /**
   * The My Tags every one of `trackIds` has: what the My Tag panel ticks.
   * rekordbox ticks a tag only when all the selected tracks carry it.
   */
  selectionMyTags(trackIds: readonly string[]): Promise<string[]>;
}

/** Which deck. Two, named rather than indexed, as the mixer is. */
export type DeckId = "a" | "b";

/** The browser's preview player. */
export interface PreviewState {
  /** The track it holds, or null before anything was previewed. */
  track: string | null;
  playing: boolean;
  positionMs: number;
  durationMs: number;
}

/** Something an AppleScript asks of the window; see `src/lib/scripting.ts`. */
export interface ScriptRequest {
  id: number;
  action: string;
  args: Record<string, unknown>;
}

/** What goes back to the script: the value, or why it could not be done. */
export type ScriptReply = { value: unknown; error?: undefined } | { value?: undefined; error: string };

/** One deck in a tick. */
/** One output the audio could go to. */
export interface AudioDevice {
  /** What to store and open by: stable across runs and reboots. */
  id: string;
  /** What to show. */
  name: string;
}

export interface AudioDevices {
  devices: AudioDevice[];
  /** The system's own choice, so the list can say which that is. */
  default: string | null;
  /** What this app has been told to use, or `null` for the system's. */
  chosen: string | null;
}

/** What the Preferences window can ask the main window to do. */
export type PreferencesRequest = "columns" | "layout";

/** One release's section of the published release notes. */
export interface UpdateChange {
  version: string;
  /** `2026-09-10`, when the heading carries one. */
  date: string | null;
  /** The section's markdown, its heading included. */
  body: string;
}

/** What a check for updates found. */
export interface UpdateCheck {
  currentVersion: string;
  /** The version on offer, or null when this build is the newest. */
  version: string | null;
  /** RFC 3339, when the feed says when it was published. */
  date: string | null;
  /** The release notes between the two versions, newest first. */
  changes: UpdateChange[];
  /** Set when the version on offer is already downloaded this run. */
  ready: UpdateReady | null;
  /**
   * This copy was installed by the Microsoft Store, which installs its
   * updates. The check did not ask the download server; `version` is null.
   */
  storeInstall: boolean;
  /**
   * This copy was installed through Nix, whose channel brings its updates;
   * the built-in updater is unavailable. The check did not ask the download
   * server; `version` is null.
   */
  nixInstall: boolean;
  /**
   * Why the last update, installed after the app quit, did not install.
   * Given once, by the first check after the launch that found it.
   */
  previousFailure?: string | null;
}

/** A downloaded update, and whether it is already in the app's place. */
export interface UpdateReady {
  version: string;
  /**
   * true when the next launch runs it as things stand; false when an
   * installer still has to run, at the quit or from Restart Now.
   */
  installed: boolean;
}

export interface UpdateProgress {
  downloaded: number;
  /** null when the server did not say how big the file is. */
  total: number | null;
}

/**
 * The master limiter, which keeps two decks summed from clipping.
 *
 * Both directions: what is sent, and what the engine says it set — it clamps
 * the numbers to what it can do, and the interface shows that.
 */
export interface Limiter {
  /** Input gain in dB, −24 to +24. */
  inputGainDb: number;
  enabled: boolean;
  /** dBFS, −12 to 0. */
  ceilingDb: number;
  /** Milliseconds, 10 to 1000. */
  releaseMs: number;
}

/** The three bands of a channel strip, high to low as the strip is drawn. */
export type EqBand = "high" | "mid" | "low";

export interface DeckTick {
  /** The engine's frame counter, in device-rate frames. */
  frames: number;
  /** The track's length in the same frames, or 0 when it is not known. */
  totalFrames: number;
  /** Bumped on every load and seek; a new one means snap, not slide. */
  generation: number;
  playing: boolean;
  loaded: boolean;
  /** The load request whose audio is installed; zero means no track. */
  loadId?: number;
  /** A multiple of the file's own speed: 1 is the track as recorded. */
  tempo: number;
  /** Whether the pitch is held while that speed changes. */
  masterTempo: boolean;
  /** Semitones from the track's own key: a CDJ's key shift. */
  keyShift: number;
  /** Output frames until a started deck sounds: a play held for the beat. */
  startInFrames: number;
  /** The loop's in and out points in the same frames; both 0 for none. */
  loopInFrames: number;
  loopOutFrames: number;
  /** Whether the deck is inside the loop: RELOOP on, EXIT off. */
  looping: boolean;
  /**
   * Stopped because the track ran out rather than being paused: what deck 1
   * goes on to the next row of its playlist from. Absent from a build that
   * does not say.
   */
  ended?: boolean;
}

/** Both decks at one instant. About 200 bytes, well inside the event cap. */
export interface Tick {
  a: DeckTick;
  b: DeckTick;
  /** The device's rate, which is what every frame count here is in. */
  sampleRate: number;
  /** The loudest sample the device was given last callback, per channel. */
  peakLeft: number;
  peakRight: number;
  /** The master level, 0 to +2 dB. */
  master: number;
  /** How far the limiter turned the sum down since the last tick, in dB. */
  reduction: number;
  /**
   * Whether this build can shift a key without moving the tempo. Only the
   * Rubber Band backend holds a pitch to within a cent; without it the
   * semitone buttons are drawn greyed rather than offer a wrong key.
   */
  shiftsKey: boolean;
}

/** The master's meters and level, on their own faster beat. */
export interface Meters {
  /** Unweighted 400 ms RMS amplitudes from the audio callback. */
  rmsLeft?: number;
  rmsRight?: number;
  peakLeft: number;
  peakRight: number;
  master: number;
  /** How far the limiter turned the sum down since the last tick, in dB. */
  reduction: number;
}

/** A deck finishing a load, or failing one. */
export interface DeckEvent {
  deck: DeckId;
  /** The request this completion belongs to, so superseded loads are ignored. */
  loadId: number;
  totalFrames: number;
  sampleRate: number;
  /** Set when the load failed, and says why. */
  message: string | null;
}

/**
 * One cue point.
 *
 * The colour is what rekordbox paints for the cue's `ColorTableIndex`, from
 * the palette; a memory cue carries its named colour or `null` for No Color.
 */
export interface Cue {
  /** Saved cue note; older backends may omit it. */
  comment?: string;
  /**
   * `djmdCue.ID`, which `moveCue` and `deleteCue` take. Empty for a cue the
   * backend cannot edit — one whose id is not a number under 2^32, of which
   * the reference library has none — and the interface offers no ✕ for it.
   */
  id: string;
  positionMs: number;
  /** Where a loop ends, or 0 for a plain cue. */
  outMs: number;
  /** `A` to `P` for a hot cue, empty for a memory cue. */
  letter: string;
  /** A MEMORY panel row: a memory cue or loop, `djmdCue.Kind` 0 or 4. */
  memory: boolean;
  /**
   * The memory loop set as the track's Active Loop, `djmdCue.Kind` 4: its
   * MEMORY row's loop icon is red rather than orange. Older backends omit it.
   */
  activeLoop?: boolean;
  /** `#RRGGBB`, or `null` where unmeasured. */
  colour: string | null;
}

/** Which slot a new cue goes in: a memory cue, or a hot cue by its letter. */
export type CueKind = "memory" | { hot: string };

/**
 * A hot cue on a track-list row: letter, position in ms, drawn colour (`null`
 * for none of its own), and whether it is a hot loop.
 */
export type RowCue = readonly [letter: string, positionMs: number, colour: string | null, loop?: boolean];

/** A volume an export could be written to. */
export interface Device {
  name: string;
  /** Where it is mounted; this is what an export is written to. */
  path: string;
  totalBytes: number;
  freeBytes: number;
  fileSystem?: string;
  /** Whether the OS calls it removable. External SSDs often say no. */
  removable: boolean;
  /**
   * Names the medium across a rename. On macOS a rename moves the mount
   * point, so `path` goes stale while this stays the same.
   */
  volumeId: string;
  /** What is already on it, null when it holds no export. */
  export: DeviceExport | null;
  /** An export is writing to it, so what it holds could not be read. */
  busy?: boolean;
  /**
   * The OS lists the drive but refuses this app its contents (on macOS, the
   * Removable Volumes permission), so it only looks empty.
   */
  accessDenied?: boolean;
  /** Reading the drive failed for a reason other than a refusal, so what it holds is unknown. */
  unreadable?: boolean;
}

/** A direct export resumed after confirming a catalog review. */
export interface DirectExportBinding {
  volumeId: string;
  libraryContext: string;
  catalogRevision: string;
}

export interface SyncMigrationBinding {
  libraryContext: string;
  catalogRevisions: Record<string, string>;
}

/** One of the two libraries a stick can hold: `export.pdb` or `exportLibrary.db`. */
export type DeviceFormat = "deviceLibrary" | "oneLibrary";

export interface DeviceTrackSource { path: string; format: DeviceFormat; trackId: number }

/** A library on a stick, for the Devices tree. */
export interface DeviceLibrary {
  format: DeviceFormat;
  /** Tracks in the library, for All Tracks. */
  tracks: number;
  /** Playlists and folders in tree order. */
  nodes: DeviceLibraryNode[];
  logical?: boolean;
  editRevision?: string | null;
}

export interface DeviceLibraryNode {
  id: string;
  /** `"0"` for the top level. */
  parentId: string;
  name: string;
  folder: boolean;
  /** Under the Playlists heading: 0 for the top level. */
  depth: number;
  /** Tracks in a playlist; children of a folder. */
  count: number;
}

/**
 * An edit to a stick's playlists. `parent` `"0"` is the Playlists heading.
 * Tracks are the rows' own ids, as a device view lists them.
 */
export type DevicePlaylistEdit =
  | { kind: "create"; parent: string; name: string; folder: boolean }
  | { kind: "rename"; id: string; name: string }
  | { kind: "move"; id: string; parent: string; index: number }
  | { kind: "delete"; id: string }
  /** `duplicates`: rekordbox's "Add" (true) or "Skip" (false, the default). */
  | { kind: "add"; playlist: string; tracks: string[]; duplicates?: boolean }
  | { kind: "remove"; playlist: string; tracks: string[] }
  | { kind: "reorder"; playlist: string; tracks: string[] };

export interface DevicePlaylistEditResult {
  id: string;
  /** What changed; 0 when there was nothing to do. */
  changed: number;
}

/** What Import Playlist does with a stick track the collection does not have. */
export type DeviceImportMissing = "copy" | "matched" | "cancel";

/** What Import Playlist did with a stick's playlist. */
export interface DevicePlaylistImportResult {
  /** The collection playlist made, or null when nothing was imported. */
  id: string | null;
  /** The name it was given (the stick's name when nothing was made). */
  name: string;
  /** The collection's top level already had that name, so it was numbered. */
  renamed: boolean;
  /** Entries added; a track listed twice counts twice. */
  tracks: number;
  /** Entries whose track the collection did not have. */
  missing: number;
  /** Files copied to the computer and added to the collection. */
  copied: number;
  /** Tracks given the stick's BPM, key, analysis files and cues on this attempt. */
  analysed: number;
  /** Tracks whose analysis import failed on this attempt. */
  analysisFailed: number;
  /** Nothing was imported because a track was missing and the choice was to cancel. */
  cancelled: boolean;
}

/** What copying a stick playlist's missing tracks would take. */
export interface DevicePlaylistImportPlan {
  name: string;
  /** Entries the stick lists. */
  listed: number;
  /** Entries whose track the collection does not have. */
  missing: number;
  /** Files to copy for them, each once, and their total size in bytes. */
  files: number;
  bytes: number;
  /** Where they would be copied. */
  destination: string;
  /** Free space there in bytes, or null when it cannot be read. */
  freeBytes: number | null;
}

/** What a device already holds. */
export interface DeviceExport {
  tracks: number;
  playlists: number;
  /** True when we wrote it, which is what makes the next export a sync. */
  ours: boolean;
  /** When our own export last ran; empty when this is not one of ours. */
  written: string;
}

/** What an export wrote. */
export interface ExportReport {
  upToDate?: boolean;
  keptExisting?: number;
  converted?: number;
  warnings?: { trackId: number; title: string; reason: string; detail?: string | null }[];
  tracks: number;
  playlists: number;
  bytesCopied: number;
  analysisFiles: number;
  /** Tracks already on the stick, unchanged, that did not need copying again. */
  reused: number;
  /** Tracks taken off the stick because the playlist no longer holds them. */
  removed: number;
  /** Tracks the stick did not hold before this export. */
  tracksAdded: number;
  /** Tracks already on the stick that were written again because they changed. */
  tracksUpdated: number;
  /** Playlists newly added to this USB during the export. */
  playlistsAdded: number;
  /** Playlists removed from this USB during the export. */
  playlistsRemoved: number;
  /** Tracks left out because their audio was missing or unreadable. */
  skipped: string[];
  /** Tracks left out because they could not be read, converted or copied, as "title: reason". The sync carried on without them. */
  failed: string[];
  /** Whether the export read back correctly with the independent parser. */
  verified: boolean;
}

/** What one destination got out of a sync: its report, or why it got none. */
/** How a stick is laid out by `formatDevice`. */
export type FormatLayout = "fat32" | "hfsPlus";

export interface SyncDeviceReport {
  ejected?: boolean;
  ejectError?: string;
  /** The mount point it was written to. */
  path: string;
  report?: ExportReport;
  error?: string;
}

export interface MissingExportFile {
  /** Collection identity; distinct tracks may have the same title and path. */
  id: string;
  title: string;
  path: string;
  /** Only containing playlists in the requested export, in tree order. */
  playlists: { id: string; path: string }[];
}

/** One playlist a stick was last synced with. */
export interface SyncPlaylist {
  /** The tree's node id for the playlist, so it can be ticked again. */
  libraryId: string;
  name: string;
}

/** What a sync would do to one stick's space, before it runs. */
export interface SyncEstimate {
  netAdditionalBytes?: number;
  peakBytes?: number;
  databaseBytes?: number;
  assetBytes?: number;
  projectedFreeBytes?: number | null;
  enoughSpace?: boolean | null;
  unknownSize?: boolean;
  keptExisting?: number;
  error?: string | null;
  path: string;
  /** Bytes of tracks that would be copied: new, or changed since written. */
  copyBytes: number;
  /** Bytes of tracks the stick already holds and the sync leaves alone. */
  reuseBytes: number;
  /** Bytes of audio the sync would remove from the stick. */
  freeBytes: number;
  tracksNew: number;
  tracksChanged: number;
  tracksKept: number;
  tracksRemoved: number;
  tracksMissing: number;
  /** Some copied tracks would be converted, so their size is a guess. */
  approximate: boolean;
}

/** What a stick was last synced with, and what it holds now. */
export interface DeviceSyncState {
  /** Our last export's playlists; empty when the stick is not ours. */
  selected: SyncPlaylist[];
  /** The playlist names in its export, folders left out; empty without one. */
  onDevice: string[];
  libraries?: { name: string; nodes: { id: string; parentId: string; name: string; folder: boolean }[] }[];
  catalogState?: CatalogInspection["state"];
  catalogDifferences?: CatalogDifference[];
  /**
   * The stick asks to be synced again when it is plugged in — its sync
   * record's Automatic synchronization, and the record is this library's.
   */
  automatic: boolean;
}

/** One step of a sync: a stick being written, then done or failed. */
export interface SyncProgress {
  path: string;
  state: "writing" | "ejecting" | "done" | "failed";
}

/**
 * One phrase of a track's structure, from the `PSSI` analysis tag.
 *
 * `label` is what rekordbox prints in the phrase bar — "INTRO 2", "CHORUS 1",
 * "UP 1" — and `kind` is the raw numeric value it came from, kept so a label
 * we do not recognise can still be traced back.
 */
export interface Phrase {
  /** Beat the phrase starts on, 1-based. */
  beat: number;
  /**
   * Milliseconds from the start, resolved against the beat grid.
   *
   * Absent when the grid does not reach the phrase, which happens on a track
   * whose analysis is older than its length. The strip falls back to the beat.
   */
  timeMs: number | null;
  kind: number;
  label: string;
}

/** One beat of the grid. */
export interface Beat {
  timeMs: number;
  /** The first beat of a bar, drawn heavier than the rest. */
  downbeat: boolean;
}

/** A device heard on the network before LINK is on. */
export interface LinkPeerSeen {
  number: number;
  name: string;
  /** `player`, `mixer`, `rekordbox` or `device`. */
  kind: string;
  address: string;
}

/** A network interface LINK can run on. */
export interface LinkInterface {
  /** The OS name: `en0`, `Ethernet 2`. */
  name: string;
  address: string;
  adapter?: string | null;
  connection?: "wired" | "wireless" | null;
}

/** A player on the link, and what it has loaded from us. */
export interface LinkPlayer {
  number: number;
  name: string;
  /** `player`, `mixer`, `rekordbox` or `device`. */
  kind: string;
  address: string;
  loaded: { id: string; title: string; artist: string } | null;
  playing: boolean;
  master: boolean;
  /** The player has SYNC on. */
  sync: boolean;
  /** The player is sitting at its cue point (play state Cued or Cuing). */
  cued: boolean;
  /** The mixer's Link Cue button. Always false; the backend cannot reach it yet. */
  linkCue: boolean;
  /** The player has mounted the library, so a track can be sent to it. */
  mounted: boolean;
}

export interface LinkStatus {
  on: boolean;
  /** Why it could not be turned on, when it could not. */
  problem: string | null;
  /** What it runs on, while on. */
  interface: LinkInterface | null;
  players: LinkPlayer[];
  /** What it could run on, for the picker. */
  interfaces: LinkInterface[];
  /** We are the network's tempo master, driving the tempo the players sync to. */
  master: boolean;
  /** The master tempo we would drive, in BPM; shown whether or not we are master. */
  masterBpm: number;
  /**
   * Where the join is while on: `waiting` (nothing announced until a player
   * or mixer is heard, as rekordbox does), `joining` (probing for a device
   * number), `up`, or `down` (with `problem`). `off` while off.
   */
  state: "off" | "waiting" | "joining" | "up" | "down";
  /** The device number the join settled on — 17, or 18 when another rekordbox holds 17. */
  number: number | null;
}

/** One backup of the library. */
export interface BackupSizes {
  updatedAt: number;
  trackCount: number;
  artwork: number;
  vocals: number;
  database: number;
  waveforms: number;
  cues: number;
  beatGrids: number;
  phrases: number;
  other: number;
}

export interface BackupProgress {
  running: boolean;
  /** Periodically sampled section / relative file path; cleared when the job finishes. */
  currentItem?: string | null;
  phase: "" | "preparing" | "copying" | "compressing" | "validating" | "complete" | "failed" | "stopping" | "cancelled";
  copiedBytes: number;
  totalBytes: number;
  error: string | null;
  path: string | null;
}

/** One stored source root and the local folder it stands for. */
export interface PathRule { source: string; target: string }
/** `narrow` lies inside `broad`; the narrower rule wins for its tracks. */
export interface PathOverlap { broad: PathRule; narrow: PathRule }
export interface PathMappingsState { rules: PathRule[]; overlaps: PathOverlap[]; warning: string | null }
export interface PathRoot { source: string; tracks: number; missing: number; samples: string[] }
export interface PathTranslation { stored: string; local: string; found: boolean }
export interface PathRuleCount { tracks: number; found: number; missing: number }
export interface PathMappingPreview {
  total: number; mapped: number; mappedFound: number; mappedMissing: number;
  foundBefore: number; missingBefore: number; foundAfter: number; missingAfter: number;
  samples: PathTranslation[];
  /** Parallel to the draft rules array. */
  perRule: PathRuleCount[];
  overlaps: PathOverlap[];
}
export interface MappedPathChange { id: string; before: string; after: string }
export interface MappedPathSkipCounts { noFile: number; cloudShared: number; unstorable: number }
export interface MappedPathWritePlan { tracks: number; samples: MappedPathChange[]; skipped: MappedPathSkipCounts }
export interface MappedPathWriteReport {
  written: number;
  skipped: number;
  skippedBy: MappedPathSkipCounts & { changed: number };
  /** The backup taken first; null when none was requested. */
  backup: string | null;
}

export interface Backup {
  createdAt: number;
  includesAnalysis: boolean;
  includesArtwork?: boolean;
  path: string;
  /** The file's name, which carries when it was taken. */
  name: string;
  bytes: number;
}

/** Per-device progress; done counts tracks processed before the current one. */
export interface ExportProgress {
  bytesPerSecond?: number;
  jobId?: string;
  sequence?: number;
  /** `files` counts the files a publication has flushed and moved into place. */
  unit?: "tracks" | "bytes" | "milliseconds" | "files" | "";
  bytesDone?: number;
  bytesTotal?: number;
  /** With a bytes or milliseconds event: tracks before this one, and in the stage. */
  tracksDone?: number;
  tracksTotal?: number;
  reused?: number;
  copied?: number;
  converted?: number;
  elapsedMs?: number;
  canCancel?: boolean;
  upToDate?: boolean;
  path: string;
  warningsCount?: number;
  state: "preparing" | "planning" | "recovering" | "checking" | "converting" | "copying" | "database" | "verifying-all" | "verifying" | "publishing" | "finalizing" | "ejecting" | "done" | "failed" | "cancelled";
  done: number;
  total: number;
  title: string;
}

/** Results selected for replacement, and timing options for this batch. */
export interface AnalysisStageDescriptor {
  id: string;
  label: string;
  description: string;
  requires: string[];
  produces: string[];
  defaultEnabled: boolean;
  requiresFullTrack: boolean;
  revision: string;
}

export interface AnalysisSettings {
  bpmGrid: boolean;
  key: boolean;
  highPrecision: boolean;
  minBpm: number;
  maxBpm: number;
  /** Add a memory cue on the new grid's first beat unless one is there. */
  firstBeatCue: boolean;
  /** Explicit selected stage order; omitted callers retain the legacy preset. */
  stageOrder?: string[];
  extensionStages?: string[];
  stageSettings?: Record<string, unknown>;
}

/** What analysing one track found, now written to the library. */
export interface AnalysisResult {
  analysisArtifacts?: Record<string, unknown>;
  completedStages?: string[];
  trackId: string;
  /** Key-only analysis preserves the existing analysed marker. */
  analysed?: number;
  bpmX100: number;
  key: string;
  beats: number;
  /** Peak sample magnitude, 0 to 1. */
  peak: number;
  durationSec: number;
  /** How long the analysis took, for the progress readout. */
  elapsedMs: number;
  /** Where the analysis files went, share-relative. */
  analysisPath: string;
}

/** What an import batch did. */
export interface ImportReport {
  imported: number;
  /** One line per file that was not imported, saying why. */
  skipped: string[];
  /** The tracks that landed, so they can be queued for analysis. */
  tracks: { id: string; title: string }[];
  /** Files that were already in the library, with their existing track ids. */
  existing: { id: string; title: string }[];
}

/** What dropping one folder onto the playlist tree did. */
export interface FolderPlaylistReport {
  /** The folder's name, which is the playlist's unless `renamed` says so. */
  name: string;
  /** The name the playlist took instead, as a copy beside a same-named list. */
  renamed: string | null;
  /**
   * What replacing a same-named list removed: the lists (it and everything
   * inside it) and the track entries in them. The tracks stay in the
   * collection. Null when nothing was replaced.
   */
  replaced: { lists: number; tracks: number } | null;
  /** The playlist made, or null when nothing was written. */
  playlist: string | null;
  /** A same-named sibling awaiting the user's answer; nothing was written. */
  conflict: string | null;
  /** False for a loose file: rekordbox ignores those on a folder drop. */
  folder: boolean;
  imported: number;
  skipped: string[];
  /** The tracks that landed, so they can be queued for analysis. */
  tracks: { id: string; title: string }[];
  /** How many of the folder's files the library already held. */
  existing: number;
  /** The drop's insert index under the target, for its next folder. */
  at: number | null;
}

/** What importing a rekordbox XML collection did. */
/**
 * An iTunes / Music library read for the Sync Manager's iTunes column: where
 * its XML is, and its playlist tree to tick from. Nothing is imported yet.
 */
export interface ItunesLibrary {
  path: string;
  /** Folders and playlists only, ids `itunes:<index>`, top level at depth 1. */
  tree: TreeNode[];
}

export interface XmlImportReport {
  imported: number;
  /** Tracks whose file was already in the library, reused as they are. */
  existing: number;
  skipped: string[];
  playlists: number;
  cues: number;
  tracks: { id: string; title: string }[];
  /**
   * Folders and playlists already in the library under the same parent with
   * the same name, which the import would replace. When not empty nothing
   * was imported: the backend waits to be asked again with `replace`.
   */
  sameNamed?: string[];
}

/**
 * Asked before an import replaces folders or playlists already in the
 * library (their names given); true to replace them.
 */
export type ConfirmReplace = (names: readonly string[]) => Promise<boolean>;

/**
 * The enabled Auto Relocate Search Folders in Preferences: the
 * user's folders (empty unless Specified user folders is ticked), then the
 * Music, Movies/Videos and Desktop folders where ticked.
 */
export interface RelocateSearch {
  folders: string[];
  music: boolean;
  video: boolean;
  desktop: boolean;
}

export interface RelocateProgress {
  id: string;
  done: number;
  total: number;
  path: string;
  saving: boolean;
}

/** Outcome shared by the picker, same-location search and Auto Relocate. */
export interface RelocateReport {
  cancelled: boolean;
  unsearched: number;
  inaccessible: number;
  unsupported: string[];
  googleDriveNotice: boolean;
  relocated: number;
  /** Missing tracks for which nothing was found. */
  unresolved: number;
  /**
   * Files found that are already tracks in the collection, so were not
   * taken: the first 1000 paths of rekordbox's "Track exists in the
   * collection" list.
   */
  inCollection: string[];
  /** How many such files there were in all. */
  inCollectionTotal: number;
}

/** A track whose audio file is no longer where the library says. */
export interface MissingTrack {
  id: string;
  title: string;
  artist: string;
  album: string;
  /** Where the library still expects it. */
  path: string;
}

export interface DuplicateTrack {
  id: string;
  path: string;
  durationSec: number;
  /** Whether the file is where the library says. */
  present: boolean;
}

export interface DuplicateGroup {
  title: string;
  artist: string;
  tracks: DuplicateTrack[];
}

export interface Duplicates {
  /** Every group, not just the ones listed. */
  groups: number;
  /** Copies beyond the first, over every group. */
  extra: number;
  shown: DuplicateGroup[];
}

/** One page of the tracks Auto Analysis would analyse. */
export interface UnanalysedTracks {
  tracks: { id: string; title: string }[];
  /** The row the next page starts from; null once the library is done. */
  next: number | null;
}

/** A Missing File Manager column, by its heading. */
export type MissingColumn = "title" | "artist" | "album" | "location";

export interface MissingTracks {
  /** Identifies this scan and its library, including pages not yet displayed. */
  snapshot: string;
  /** Every missing track, not just the ones in this page. */
  total: number;
  tracks: MissingTrack[];
}

/**
 * An intelligent playlist's rule, flat as rekordbox's editor has it: one
 * group of conditions, all of them or any of them, in rekordbox's own
 * vocabulary (see `SmartCondition`).
 */
export interface SmartRule {
  logic: "all" | "any";
  conditions: SmartCondition[];
}

/** One line of a rule: rekordbox's internal property name (`artist`, `name` for the title, `stockDate` for the date added…) and operator number (1 is … 11 ends with). */
export interface SmartCondition {
  property: string;
  operator: string;
  left: string;
  right: string;
  /** `day`, `week`, `month` or `year` for "is in the last"; empty otherwise. */
  unit: string;
}

/** Shared library history after an edit, undo, or redo. */
export interface EditHistoryState {
  generation: number;
  canUndo: boolean;
  canRedo: boolean;
  undoLabel: string | null;
  redoLabel: string | null;
  /** Only an edit made with "Write metadata edits to the audio file's tags" on. */
  tagWrite?: TagWriteReport;
}

/** What an edit did with the audio files' tags (#1238). */
export interface TagWriteReport {
  /** Files that now hold the edit. */
  written: number;
  /** Files that already held it, and were left alone. */
  unchanged: number;
  /** Files whose tag was not written, though the library was edited. */
  skipped: { name: string; reason: string }[];
}

export interface CreatedPlaylist {
  id: string;
  generation: number;
}

export interface Edits {
  /** `index` is the place among `parent`'s children; omitted, it goes last. */
  createPlaylist(name: string, parent: string, index?: number): Promise<number>;
  /** Same ordinary create, with the exact saved row for pane-local selection. */
  createPlaylistWithResult(name: string, parent: string, index: number | undefined, context: string): Promise<CreatedPlaylist>;
  /** Create New Intelligent Playlist: a rule under `parent`, at `index` among its children (omitted, last). */
  createSmartPlaylist(name: string, parent: string, rule: SmartRule, index?: number): Promise<number>;
  /** Replaces an intelligent playlist's rule. */
  setSmartRule(playlist: string, rule: SmartRule): Promise<number>;
  /** `index` is the place among `parent`'s children; omitted, it goes last. */
  createFolder(name: string, parent: string, index?: number): Promise<number>;
  renamePlaylist(id: string, name: string): Promise<EditHistoryState>;
  /**
   * Moves a playlist or folder under `parent`.
   *
   * `index` is the place to take among that parent's children, counted once
   * the node has been lifted out of wherever it was. Omitted, it is appended.
   */
  movePlaylist(id: string, parent: string, index?: number): Promise<EditHistoryState>;
  /**
   * Sort Items: the children of `folder` (`TREE_ROOT` for the Playlists
   * heading) put in name order, one level, playlists and folders together,
   * by the ICU collation rekordbox uses for `language` (a BCP 47 tag, the
   * UI's language). One Undo step; a folder already in order is not written
   * and records nothing.
   */
  sortItems(folder: string, language?: string): Promise<EditHistoryState>;
  deletePlaylist(id: string): Promise<EditHistoryState>;
  /** Exact confirmed local forest under the Playlists heading. */
  playlistDeletionContext(): Promise<string>;
  deletePlaylistChildren(roots: string[], expected: string[], context: string): Promise<EditHistoryState>;
  undoEdit(): Promise<EditHistoryState>;
  redoEdit(): Promise<EditHistoryState>;
  /**
   * Adds tracks to the end of a playlist. A track the playlist already holds
   * is left out unless `allowDuplicates` is true, which adds it again.
   * One add is one step of Edit › Undo: the slices of one drop or menu
   * choice share a `transaction` and join one entry (#499).
   */
  addTracksToPlaylist(playlist: string, tracks: string[], allowDuplicates?: boolean, transaction?: string): Promise<{ generation: number; added: number }>;
  /** The ones of `tracks` the playlist already holds. */
  playlistDuplicates(playlist: string, tracks: string[]): Promise<string[]>;
  /** Reload Tag: the files' tags read again over the rows. */
  reloadTags(tracks: string[]): Promise<number>;
  /** The Tag List: tracks go on the end, come off, or it is emptied. */
  addToTagList(tracks: string[]): Promise<number>;
  removeFromTagList(tracks: string[]): Promise<number>;
  clearTagList(): Promise<number>;
  removeTracksFromPlaylist(playlist: string, tracks: string[]): Promise<EditHistoryState>;
  /** Reset DJ Play Count: back to zero on each track. */
  resetPlayCount(tracks: string[]): Promise<EditHistoryState>;
  /** A play: the track goes on today's history session and its count goes up. */
  recordPlay(track: string): Promise<number>;
  /** Remove from History: the tracks' plays leave the session. */
  removeFromHistory(history: string, tracks: string[]): Promise<number>;
  /** Remove from Collection: the tracks leave the library and every playlist. The files stay. */
  removeFromCollection(tracks: string[]): Promise<number>;
  /**
   * Merge in the Duplicated File Manager: `representative` stays, `others`
   * leave the collection and every playlist as one step of Edit › Undo. The
   * music files stay on disk.
   */
  mergeDuplicates(representative: string, others: string[]): Promise<EditHistoryState>;
  /** A new order, or Renumber Track Order: one step of Edit › Undo (#499). */
  reorderPlaylist(playlist: string, tracks: string[]): Promise<number>;
  /**
   * The edits below take every track they apply to — one from the list, or
   * the information panel's whole selection — and record them as one step
   * of history.
   */
  setTrackRating(tracks: readonly string[], stars: number): Promise<EditHistoryState>;
  setTrackComment(tracks: readonly string[], comment: string): Promise<EditHistoryState>;
  setTrackColor(tracks: readonly string[], color: string | null): Promise<EditHistoryState>;
  /**
   * One of the Info tab's editable fields, by wire name. The backend keeps
   * the list of what may be written; a name it does not know is refused as
   * `readOnly` rather than mapped onto a guess. The title is refused for
   * more than one track because rekordbox greys its Track Title box for a
   * multiple selection. The BPM is refused for more than one track as well,
   * but not on rekordbox evidence: a BPM write retimes one track's beat grid,
   * and the panel's BPM box is locked anyway, so the refusal only guards
   * other callers.
   */
  /**
   * `writeKeyTag`: an edited key also goes into each track's file.
   * `writeMetadataTags` (#1238): the edit also goes into each track's file's
   * tags. The result's `tagWrite` says what happened to the files; a file that
   * could not be written refuses the whole edit instead.
   */
  setTrackField(
    tracks: readonly string[], field: TrackField, value: string,
    options?: { writeKeyTag?: boolean; writeMetadataTags?: boolean },
  ): Promise<EditHistoryState>;
  /**
   * Sets the My Tags on a track to exactly these ids. `comments` (Add "My
   * Tag" to the "Comments" on, #605) rewrites its comment in the same step.
   */
  setMyTags(track: string, tags: string[], comments?: boolean): Promise<EditHistoryState>;
  /**
   * A tick in the My Tag panel: `tag` goes on every one of `tracks` (`on`)
   * or comes off them, as one step of history. `comments` as for `setMyTags`,
   * for every one of `tracks`.
   */
  putMyTag(tracks: readonly string[], tag: string, on: boolean, comments?: boolean): Promise<EditHistoryState>;
  /**
   * Add "My Tag" to the "Comments" turned on or off (#605): every track with
   * a My Tag gets its tags written after its comment, or taken off, as one
   * step of history.
   */
  writeMyTagComments(on: boolean): Promise<EditHistoryState>;
  /**
   * Adding My Tag: a new tag at the end of a category, named "My Comment"
   * or the first "My Comment (n)" the category lacks. Refused once the
   * category holds 50, where rekordbox greys its `+`.
   */
  createMyTag(category: string): Promise<{ id: string; name: string }>;
  /**
   * Drags a My Tag to `index` (from 0, among the destination's other tags;
   * past the end is the end) of `category`, its own or another. Both
   * categories are renumbered, memberships stay on the tag, and the move is
   * one step of history. Refused for a category, a full category or one
   * already holding a tag of that name.
   */
  moveMyTag(tag: string, category: string, index: number): Promise<EditHistoryState>;
  /**
   * Renames a My Tag or a category. Refused with "An item with the same
   * name already exists!" when another under the same parent has it.
   */
  renameMyTag(id: string, name: string, comments?: readonly string[]): Promise<number>;
  /**
   * Deletes a My Tag and takes it off every track. Not undoable; categories
   * are refused. `comments`, for both: the selected tracks whose comments
   * Add "My Tag" to the "Comments" rewrites (#605).
   */
  deleteMyTag(id: string, comments?: readonly string[]): Promise<number>;
  /**
   * Renames track colour `id` (1 to 8); an empty name puts the stock one
   * back. Not undoable, as a My Tag rename is not; announces
   * `onLibraryChanged`.
   */
  setColorName(id: number, name: string): Promise<number>;
  /** Add Artwork: the image is filed in the share tree and the track points at it. */
  addArtwork(tracks: readonly string[], image: string): Promise<EditHistoryState>;
  /** Add Artwork on a playlist or folder, from the tree menu. */
  addPlaylistArtwork(playlist: string, image: string): Promise<number>;
  /** Delete Artwork: the track points at no image; the file stays. */
  clearArtwork(tracks: readonly string[]): Promise<EditHistoryState>;

  /**
   * Cues. Unlike the edits above these do not return a generation: a cue
   * edit changes one track's cues and nothing else, so the backend re-reads
   * only that track and says so through `onCuesChanged` rather than
   * reloading the library and dropping every cached page.
   */
  /** Adds a cue and resolves to its id. */
  addCue(track: string, kind: CueKind, positionMs: number): Promise<string>;
  /**
   * Adds a loop: a cue with an out point. `beats` is the loop's length in
   * beats when known — a whole number, or 1/2 to 1/64 for a short Auto Beat
   * Loop; left out, In and Out are all that is recorded, which is what most
   * of the library's loops do.
   */
  addLoop(track: string, kind: CueKind, inMs: number, outMs: number, beats?: number): Promise<string>;
  moveCue(cue: string, positionMs: number): Promise<void>;
  /**
   * Moves a hot cue to another pad slot, `A` to `P`. A cue already in that
   * slot takes this one's old slot, so nothing is lost.
   */
  moveHotCue(cue: string, letter: string): Promise<void>;
  /** Changes a cue's palette entry; null resets it to its default. */
  setCueColour(cue: string, colour: number | null): Promise<void>;
  /** Names a cue; an empty name leaves it unnamed. */
  setCueComment(cue: string, comment: string): Promise<void>;
  /**
   * Sets a memory loop as its track's Active Loop (`djmdCue.Kind` 4), the
   * loop a CDJ engages by itself, or clears it; setting one clears the
   * track's previous Active Loop. rekordbox's MEMORY row loop button.
   */
  setActiveLoop(cue: string, on: boolean): Promise<void>;
  clearDuplicateHotCue(track: string, letter: string, expected: string[]): Promise<void>;
  deleteCue(cue: string): Promise<void>;
  /**
   * Convert Memory Cues to Hot Cues: each memory cue, by position, into the
   * next free slot from A. Resolves to how many were made.
   */
  convertMemoryCuesToHot(track: string): Promise<number>;

  /**
   * The beat grid. Like the cues, these change one track's analysis and say
   * so through `onGridChanged`; an edit that changes the tempo also writes
   * the row's BPM and reloads the library.
   *
   * `fromMs` applies the edit from the beat nearest that time on — the scope
   * point, or the playhead for the from-here buttons — and `deck` names the
   * deck the track is loaded on, so its metronome follows the new grid.
   * Every one resolves to the grid's state afterwards.
   */
  gridEdit(track: string, edit: GridEdit, options?: GridEditOptions): Promise<GridState>;
  gridUndo(track: string, deck?: DeckId, deviceSource?: DeviceTrackSource): Promise<GridState>;
  gridRedo(track: string, deck?: DeckId, deviceSource?: DeviceTrackSource): Promise<GridState>;
  /** Locks or unlocks the grid against editing. */
  gridLock(track: string, on: boolean): Promise<GridState>;
}

/** One change to a beat grid, as `rbl_anlz::grid::Edit` spells them. */
export type GridEdit =
  /** Shift every beat by `ms`; positive is later. */
  | { kind: "nudge"; ms: number }
  /** Twice the tempo: a beat between every pair. */
  | { kind: "double" }
  /** Half the tempo: every other beat dropped. */
  | { kind: "halve" }
  /** Make the beat nearest `timeMs` the downbeat. */
  | { kind: "downbeat"; timeMs: number }
  /** Re-space the grid at `bpmX100`, a beat held at `anchorMs`. */
  | { kind: "tempo"; bpmX100: number; anchorMs: number }
  /** Move the target beat by milliseconds, holding the first editable beat. */
  | { kind: "stretch"; byMs: number; timeMs: number }
  | { kind: "tap"; bpm: number; anchorMs: number }
  /** Move the grid so the beat nearest `timeMs` lands on it. */
  | { kind: "align"; timeMs: number }
  /** rekordbox's Set 1st Bar: the beat nearest `timeMs` starts bar 1, no beat moves. */
  | { kind: "firstBar"; timeMs: number };

export interface GridEditOptions {
  deviceSource?: DeviceTrackSource;
  durationMs?: number;
  /** Apply from the beat nearest this time on; omitted, the whole grid. */
  fromMs?: number;
  /** Explicit confirmation before flattening a variable-tempo section. */
  allowDynamic?: boolean;
  /** Consecutive TAP updates in this run share one undo transaction. */
  transaction?: string;
  /** The deck the track is loaded on, whose metronome follows. */
  deck?: DeckId;
}

/** What the GRID panel shows and enables. */
export interface GridState {
  /** The grid's tempo x100, from its first beat. */
  bpmX100: number;
  beats: number;
  canUndo: boolean;
  canRedo: boolean;
  /** The next action in each history stack, when supplied by the backend. */
  undoLabel?: string | null;
  redoLabel?: string | null;
  locked: boolean;
  /**
   * Whether the GRID panel's lock can be set: false for a Devices tree
   * track, whose grid is edited on the stick (#660). Absent means true.
   */
  lockable?: boolean;
  /** Where bar 1 starts when Set 1st Bar moved it; absent or null otherwise. */
  firstBarMs?: number | null;
}

/** One of the folders the Explorer starts from. */
export interface ExplorerRoot {
  /** What to show: `Music`, the user's name, `Macintosh HD`, a stick's name. */
  name: string;
  path: string;
}

/** The folders directly under one folder, by name. */
export interface ExplorerChildren {
  /** The first of them by name, up to the backend's cap. */
  names: string[];
  /** How many there were: more than `names` holds when the cap cut it. */
  total: number;
}

/** `ParentID` of a playlist or folder at the top of the tree. */
export const TREE_ROOT = "root";

/**
 * One track, in full — the information panel's record.
 *
 * Numbers the library leaves NULL arrive as 0 and text as empty, so nothing
 * here is optional; rekordbox's own Info tab prints 0 in an empty Year box.
 */
export interface TrackDetails {
  id: string;
  title: string;
  artist: string;
  album: string;
  albumArtist: string;
  originalArtist: string;
  composer: string;
  remixer: string;
  lyricist: string;
  genre: string;
  label: string;
  key: string;
  comment: string;
  mixName: string;
  message: string;
  /** `"0"` or empty for none, `"1"` to `"8"` for rekordbox's eight colours. */
  color: string;
  rating: number;
  bpmX100: number;
  durationSec: number;
  year: number;
  trackNumber: number;
  discNumber: number;
  playCount: number;
  /** rekordbox's own code: 1 MP3, 4 M4A, 5 FLAC, 11 WAV, 12 AIFF. */
  fileType: number;
  fileSize: number;
  /** kbps. */
  bitrate: number;
  /** Hz. */
  sampleRate: number;
  bitDepth: number;
  /** `YYYY-MM-DD`. */
  dateCreated: string;
  dateCreatedLabel?: string;
  releaseDate: string;
  /** The audio file's absolute path. */
  path: string;
  /** The start of `path` that a path mapping put there. Sent only then. */
  mappedRoot?: string;
  hotCueAutoLoad: boolean;
  publish: boolean;
  hasArtwork: boolean;
  /** The ids of the My Tags on the track. */
  myTags: string[];
}

export interface RelatedPlaylist {
  id: string;
  name: string;
  /** Parent playlist/folder names, joined by " / "; empty at the root. */
  path: string;
  /** Absent for a playlist; "history" for a history session. */
  kind?: "history";
}

/**
 * Several selected tracks, as the information panel shows them.
 *
 * rekordbox reads each field from the first selected track and leaves a
 * field the tracks do not all share blank (7.2.11,
 * `TrackInfoConcreteMediator::getTrackProp`).
 */
export interface SelectionDetails {
  /** The first selected track that is still in the library. */
  first: TrackDetails;
  /** How many of the selected tracks are still in the library. */
  count: number;
  /**
   * The `TrackDetails` fields that differ between the tracks, plus
   * `"artwork"` when they do not all show the same image.
   */
  mixed: (keyof TrackDetails | "artwork")[];
}

export interface TrackLookups {
  keys: string[];
  genres: string[];
  /** The library's My Tags by category, with the ids the toggles set. */
  myTagCategories: { id: string; name: string; tags: { id: string; name: string }[] }[];
}

/** The fields the backend will write. Everything else on the Info tab is shown read-only. */
export type TrackField =
  | "title" | "artist" | "album" | "year" | "trackNumber" | "discNumber"
  | "originalArtist" | "composer" | "remixer" | "lyricist" | "playCount"
  | "genre" | "label" | "key" | "bpm";

/**
 * The BPM column of the track filter bar.
 *
 * `values` are whole BPMs picked from the list, empty for `All`. With values
 * picked, `tolerancePct` widens each into a band; with none, it is a band
 * around the master player's BPM — and with no master player it is inert.
 */
export interface BpmFilter {
  values: number[];
  /** 0 to 6, the `MASTER PLAYER ± n%` list. */
  tolerancePct: number;
  /** The master player's BPM x100, or `null` when no deck is loaded. */
  masterBpmX100: number | null;
}

/**
 * The track filter bar's picks: one entry per ticked column, combined with
 * AND. Keys travel by name, which is what the bar shows; colours by
 * `ColorID` (1 to 8), since the library can rename them.
 */
export interface TrackFilter {
  bpm?: BpmFilter;
  keys?: string[];
  ratings?: number[];
  colors?: number[];
  /** One entry per ticked My Tag column with tags picked. */
  tags?: TagPick[];
}

/**
 * A My Tag column's picks. `category` is the column's position in
 * `FilterValues.tags`; `tags` are names within it. `any` is OR (a track
 * carrying any picked tag); otherwise AND (all of them).
 */
export interface TagPick {
  category: number;
  any: boolean;
  tags: string[];
}

/** A value the bar can offer, with how many tracks of the list carry it. */
export interface Counted<T> {
  value: T;
  count: number;
}

/** A My Tag category and the tags under it, by name. */
export interface TagCategory {
  name: string;
  tags: string[];
}

export interface FilterValues {
  /** Whole BPMs present, ascending. */
  bpms: Counted<number>[];
  /** Keys present, in Camelot order. */
  keys: Counted<string>[];
  tags: TagCategory[];
}

export interface DeviceCatalogBackup {
  id: string;
  createdUnixSeconds: number;
}

export interface LocalDeviceBackups {
  onEject: boolean;
  backups: { id: string; deviceName: string; createdUnixSeconds: number; currentDevice: boolean }[];
}

export interface DeviceDuplicatePreview {
  revision: string;
  canRemove: boolean;
  groups: { name: string; parent: string[]; playlists: { id: number; position: number }[]; tracks: string[] }[];
}

export interface CatalogInspection {
  state: "empty" | "beforeSyncCore" | "inSync" | "pendingDifferences" | "unreadable" | "busy";
  files: { name: string; bytes: number; coordination: boolean }[];
  oneLibrary: SqliteCatalog | null;
  syncCore: SqliteCatalog | null;
  differences: CatalogDifference[];
  proposedRenames: PlaylistRename[];
  publicationPending?: boolean;
  trackChanges?: CatalogTrackChanges;
  playlistChanges?: CatalogChanges & { conflicts?: CatalogPlaylistConflict[] };
  migrationConflicts?: MigrationConflict[];
  migrationRevision?: string;
}

export interface CatalogChanges {
  deviceLibraryOnly: CatalogChangeCounts;
  oneLibraryOnly: CatalogChangeCounts;
  matching: CatalogChangeCounts;
  compatibleEdits?: number;
  divergent: number;
  deleteVersusEdit: number;
  ambiguous: number;
}

interface CatalogChangeCounts {
  additions: number;
  deletions: number;
  edits: number;
}

/** The listed rows can be fewer than the counts on a large device. */
export interface CatalogTrackChanges extends CatalogChanges {
  conflicts?: CatalogTrackConflict[];
  /** Each ambiguous recording's path spellings. */
  ambiguousPaths?: string[][];
}

export interface CatalogTrackConflict {
  reason: "differentEdits" | "deleteVersusEdit";
  title: string;
  path: string;
  fields: CatalogTrackFieldConflict[];
}

export type CatalogTrackField = "artist" | "album" | "genre" | "label" | "key" | "title" | "analysis" | "bpm" | "rating" | "color" | "comment";

/** A value is null in a catalog that does not have the track. */
export interface CatalogTrackFieldConflict {
  field: CatalogTrackField;
  baseline: string | number | null;
  deviceLibrary: string | number | null;
  oneLibrary: string | number | null;
}

export interface CatalogPlaylistConflict {
  id: number;
  reason: "differentEdits" | "deleteVersusEdit";
  baseline: CatalogPlaylistVersion;
  deviceLibrary: CatalogPlaylistVersion | null;
  oneLibrary: CatalogPlaylistVersion | null;
}

interface CatalogPlaylistVersion {
  name: string;
  parent: string[];
  folder: boolean;
  position: number;
  tracks: { title: string; path: string }[];
}

export interface MigrationChoice {
  catalog: "deviceLibrary" | "oneLibrary";
  id: number;
}

export interface MigrationConflict {
  name: string;
  parent: string[];
  versions: (MigrationChoice & {
    keepAllName: string;
    tracks: { id: number; title: string | null; path: string | null }[];
  })[];
}

export type CatalogDifference = "missingPlayerCatalog" | "playerTracks" | "playerPlaylists" | "playerHistory" | "playerMyTagOwner"
  | "syncCoreTracks" | "syncCorePlaylists" | "syncCoreHistory" | "syncCoreCues" | "syncCoreHotCueBanks" | "syncCoreMyTags" | "syncCoreRecommendations" | "syncCoreArtwork" | "syncCoreSettings";

export interface PlaylistRename {
  id: number;
  syncCoreName: string;
  deviceLibraryName: string;
  oneLibraryName: string;
  proposedName: string;
  decision: "deviceLibrary" | "oneLibrary" | "both" | "oneLibraryConflict";
}

export interface SqliteCatalog {
  dbVersion: string | null;
  appName: string | null;
  appVersion: string | null;
  recognized73: boolean;
  tracks: number | null;
  playlists: number | null;
}

/** One browse category or sort option on a stick: a row of `category` or `sort`. */
export interface MenuSlot {
  /** The row's own key, stable across exports. */
  id: number;
  /** Which menu item it is; `MENU_ITEM.*` in `src/lib/deviceSettings.ts`. */
  menuItem: number;
  /** As the player shows it: `ARTIST`, `DATE ADDED`. */
  name: string;
  /** Position among the visible rows, 1-based; 0 when hidden. */
  seq: number;
  visible: boolean;
}

export interface ColorName {
  /** 1 to 8, in rekordbox's order Pink to Purple. */
  id: number;
  name: string;
}

export type WaveformColor = "blue" | "rgb" | "3band";
export type WaveformPosition = "center" | "left";
export type OverviewWaveform = "half" | "full";
export type KeyDisplay = "classic" | "alphanumeric";

/** DJ System display settings advertised to players over LINK. */
export interface LinkDeviceSettings {
  waveformColor: WaveformColor;
  waveformPosition: WaveformPosition;
  overviewWaveform: OverviewWaveform;
  keyDisplay: KeyDisplay;
}

/** The reference rows a fresh stick's `exportLibrary.db` starts from. */
export interface ReferenceStickSettings {
  categories: MenuSlot[];
  sorts: MenuSlot[];
}

/**
 * What a stick gets on its first export: the Preferences window's DJ System
 * pane. `categories` and `sorts` replace the reference rows; `subColumn`
 * is the sort option shown beside the track name, or null for none.
 */
export interface StickDefaults {
  waveformColor: WaveformColor;
  waveformPosition: WaveformPosition;
  overviewWaveform: OverviewWaveform;
  keyDisplay: KeyDisplay;
  categories: MenuSlot[] | null;
  sorts: MenuSlot[] | null;
  subColumn: number | null;
}

/** Everything the device tabs read and write. A few kilobytes. */
export interface DeviceSettings {
  /** `export.pdb` is on the stick — "Device Library" in rekordbox's words. */
  hasDeviceLibrary: boolean;
  /** `exportLibrary.db` is on the stick — "OneLibrary". */
  hasOneLibrary: boolean;
  /** `DEVSETTING.DAT` was read; when false the four below are defaults. */
  hasDevSetting: boolean;
  waveformColor: WaveformColor;
  waveformPosition: WaveformPosition;
  overviewWaveform: OverviewWaveform;
  keyDisplay: KeyDisplay;
  /** The library rows were read; when false they are the reference rows and are not written. */
  hasLibrarySettings: boolean;
  hasMenuSettings: boolean;
  deviceName: string;
  /** Background Color : OneLibrary — `property.backGroundColorType`, 0 Default, 1 Pink … 8 Purple. */
  backgroundColorType: number;
  /** Background Color : Device Library — `export.pdb`'s `property` row, same values; null without one. */
  deviceLibraryBackgroundColorType: number | null;
  categories: MenuSlot[];
  sorts: MenuSlot[];
  /** `menuItem` of the sort option shown beside the track name, or null for Not Specified. */
  subColumn: number | null;
  colors: ColorName[];
}

/** Explicit USB or app-owned Preferences jog image action. */
export type JogImageMode = "artwork" | "custom";
export type JogImageAction = "read" | "import" | "copy" | "delete" | JogImageMode;
export interface JogImageState { mode: JogImageMode | null; image: string | null; imagePresent?: boolean; imageError?: string | null; }
