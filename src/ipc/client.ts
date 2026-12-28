import { randomUUID } from "@/compat/runtime";
/**
 * The only module that talks to Tauri.
 *
 * Views import the typed functions here; they never call `invoke` themselves,
 * so the IPC surface stays auditable and the mock can stand in wholesale.
 */
import { detectPlatform } from "@/lib/shortcuts";
import { confirmHandler } from "./confirmHost";
import type {
  CreatedPlaylist, AnalysisStageDescriptor, AnalysisResult, AudioDevices, Backend, Backup, BackupProgress, BackupSizes, ConfirmReplace, Cue, SyncEstimate, DeckEvent, Device, DeviceLibrary,
  CatalogInspection, DeviceCatalogBackup, LocalDeviceBackups, JogImageState, DevicePlaylistEditResult, DevicePlaylistImportPlan, DevicePlaylistImportResult, DeviceSettings, DeviceSyncState,
  Diagnostics, Duplicates, LogPage, GridState, Limiter, PreferencesRequest, SmartRule, SyncDeviceReport, SyncProgress, UpdateCheck,
  UpdateProgress, UpdateReady, XmlImportReport,
  ExportProgress, ExportReport, ExplorerChildren, ExplorerRoot, FilterValues, FolderPlaylistReport, Phrase, ImportReport,
  DatabaseDrive, EditHistoryState, ItunesLibrary, LibraryProblem, LibrarySummary, LinkPeerSeen, Meters,
  LinkStatus, MissingExportFile, MissingTrack, MissingTracks, PreviewState, UnanalysedTracks, ReferenceStickSettings, RelocateProgress, RelocateReport, RowDto, ScriptRequest, Tick,
  Permission, PermissionAccess, TreeNode, ViewHandle,
  MappedPathWritePlan, MappedPathWriteReport, PathMappingPreview, PathMappingsState, PathRoot, PathRule,
  SelectionDetails, TrackDetails, TrackLookups, RelatedPlaylist, RekordboxViewColors,
} from "./types";
import { tauriInvoke } from "./invoke";

const isTauri = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

/** Native file sources allow one track drag to land in Finder or in our webview. */
export function nativeTrackDragging(): boolean {
  return isTauri && detectPlatform().mac;
}

/** Resolves when the native drag finishes, including cancellation. */
export async function dragTracksToDesktop(ids: readonly string[]): Promise<void> {
  const invoke = await tauriInvoke();
  await invoke("drag_tracks", { ids: [...ids] });
}

/** Locations a drop's own `text/uri-list` named, by the `File` they belong to. */
const uriListPaths = new WeakMap<File, string>();

/**
 * The local path a `file:` URI names, or null for any other URI. A Windows
 * drive URI (`file:///C:/Music/a.mp3`) becomes `C:\Music\a.mp3`.
 */
function fileUriPath(uri: string): string | null {
  let url: URL;
  try {
    url = new URL(uri);
  } catch {
    return null;
  }
  if (url.protocol !== "file:" || (url.hostname !== "" && url.hostname !== "localhost")) return null;
  let path: string;
  try {
    path = decodeURIComponent(url.pathname);
  } catch {
    return null;
  }
  const drive = /^\/([A-Za-z]:)(\/.*)?$/.exec(path);
  if (drive) path = `${drive[1]}${(drive[2] ?? "\\").replace(/\//g, "\\")}`;
  return path.length > 1 ? path.replace(/[\\/]+$/, "") : null;
}

/**
 * Some drag sources hand the webview `File`s without a path, and no native
 * drop event follows (WebKitGTK from a source that does not offer the drag
 * to the host, #576), yet the same drop's `text/uri-list` names each file.
 * Call this from a capture-phase `drop` listener, while the data is readable,
 * so `droppedFilePaths` can use it later. Nothing is recorded unless every
 * dropped file is matched to exactly one `file:` URI of the same name.
 */
export function rememberDroppedFileLocations(data: Pick<DataTransfer, "files" | "getData"> | null | undefined): void {
  if (!data || data.files.length === 0) return;
  const files = Array.from(data.files);
  if (files.every((file) => Boolean((file as File & { path?: string }).path))) return;
  let list: string;
  try {
    list = data.getData("text/uri-list");
  } catch {
    return;
  }
  const nfc = (name: string) => name.normalize("NFC");
  const unclaimed: string[] = [];
  for (const line of list.split(/\r?\n/)) {
    const uri = line.trim();
    if (uri === "" || uri.startsWith("#")) continue;
    const path = fileUriPath(uri);
    if (path === null) return;
    unclaimed.push(path);
  }
  if (unclaimed.length !== files.length) return;
  const matched: string[] = [];
  for (const file of files) {
    const at = unclaimed.findIndex((path) => nfc(path.split(/[\\/]/).pop() ?? "") === nfc(file.name));
    const [path] = unclaimed.splice(at, 1);
    if (at < 0 || path === undefined) return;
    matched.push(path);
  }
  files.forEach((file, index) => uriListPaths.set(file, matched[index] as string));
}

/** Resolve a DOM file drop without intercepting the webview's internal drags. */
export async function droppedFilePaths(files: File[]): Promise<string[]> {
  if (files.length === 0) throw new Error("No files were dropped.");
  const paths = files.map((file) => (file as File & { path?: string }).path || (isTauri ? uriListPaths.get(file) : undefined));
  if (paths.every((path): path is string => Boolean(path))) return paths;
  if (!isTauri) throw new Error("Drop files in the desktop app to import them.");
  const webview2 = (window as { chrome?: { webview?: WebView2Bridge } }).chrome?.webview;
  if (webview2?.postMessageWithAdditionalObjects) return webview2FilePaths(webview2, files);
  const invoke = await tauriInvoke();
  try {
    return await invoke<string[]>("dropped_file_paths", { names: files.map((file) => file.name) });
  } catch (error) {
    if (error instanceof Error && error.message === DROP_UNAVAILABLE) throw dropUnavailable("native drop command");
    throw error;
  }
}

/** The host's own wording; the catalogs translate it, so the page matches it exactly. */
const DROP_UNAVAILABLE = "This platform did not provide the dropped files' locations.";

/** Names the operating system for a drop report, never a path or file name. */
function dropPlatform(): string {
  const { mac, linux } = detectPlatform();
  if (mac) return "macOS";
  if (linux) return "Linux";
  return typeof navigator !== "undefined" && /Win/.test(navigator.platform ?? "") ? "Windows" : "unknown OS";
}

/**
 * The refusal tagged with which path produced it and on which OS, so a
 * report of this message says whether the WebView2 host, its silence, or the
 * native command refused. `source` must not contain file names or paths.
 */
function dropUnavailable(source: string): Error {
  return new Error(`${DROP_UNAVAILABLE} (${source}; ${dropPlatform()})`);
}

/** The part of WebView2's `window.chrome.webview` used for dropped files. */
interface WebView2Bridge {
  postMessageWithAdditionalObjects?: (message: unknown, objects: File[]) => void;
  addEventListener: (type: "message", listener: (event: { data: unknown }) => void) => void;
  removeEventListener: (type: "message", listener: (event: { data: unknown }) => void) => void;
}

/** Must match `REQUEST_KEY` in `src-tauri/src/file_drop.rs`. */
const WEBVIEW2_DROP_KEY = "rbxportDroppedFiles";
const WEBVIEW2_DROP_TIMEOUT_MS = 10_000;

/**
 * Windows: WebView2 gives a dropped `File` no path, but hands the host one
 * for each `File` posted with `postMessageWithAdditionalObjects`. The host
 * answers with the paths in the same order, tagged with this request's id.
 */
function webview2FilePaths(webview: WebView2Bridge, files: File[]): Promise<string[]> {
  const id = randomUUID();
  return new Promise<string[]>((resolve, reject) => {
    const finish = () => {
      clearTimeout(timer);
      webview.removeEventListener("message", onMessage);
    };
    const onMessage = (event: { data: unknown }) => {
      const reply = event.data as { [WEBVIEW2_DROP_KEY]?: unknown; paths?: unknown; error?: unknown } | null;
      if (typeof reply !== "object" || reply === null || reply[WEBVIEW2_DROP_KEY] !== id) return;
      finish();
      const paths = reply.paths;
      if (
        Array.isArray(paths)
        && paths.length === files.length
        && paths.every((path) => typeof path === "string" && path.length > 0)
      ) {
        resolve(paths as string[]);
      } else if (typeof reply.error === "string" && reply.error !== DROP_UNAVAILABLE) {
        reject(new Error(reply.error));
      } else if (Array.isArray(paths)) {
        reject(dropUnavailable(`WebView2 returned ${paths.length} paths for ${files.length} files`));
      } else {
        reject(dropUnavailable("WebView2 host reported no paths"));
      }
    };
    const timer = setTimeout(() => {
      finish();
      reject(dropUnavailable("WebView2 host did not answer"));
    }, WEBVIEW2_DROP_TIMEOUT_MS);
    webview.addEventListener("message", onMessage);
    try {
      webview.postMessageWithAdditionalObjects?.({ [WEBVIEW2_DROP_KEY]: id }, files);
    } catch {
      finish();
      reject(dropUnavailable("WebView2 refused the drop request"));
    }
  });
}

export interface NativeFileDrop {
  paths: string[];
  /** Drop position in CSS pixels, relative to the webview. */
  x: number;
  y: number;
}

/**
 * Receives native OS file drops on platforms whose webview does not expose
 * filesystem paths through DOM `File` objects (notably Linux WebKitGTK).
 */
export function subscribeNativeFileDrops(listener: (drop: NativeFileDrop) => void): () => void {
  if (!isTauri) return () => {};
  let live = true;
  let stop: (() => void) | undefined;
  void Promise.all([
    import("@tauri-apps/api/webview"),
    import("@tauri-apps/api/window"),
  ]).then(async ([{ getCurrentWebview }, { getCurrentWindow }]) => {
    // GTK passes widget-local logical coordinates through pinned Wry unchanged,
    // despite Tauri's PhysicalPosition label. Scaling them again misses the row.
    const scale = detectPlatform().linux ? 1 : await getCurrentWindow().scaleFactor();
    const unlisten = await getCurrentWebview().onDragDropEvent((event) => {
      if (event.payload.type !== "drop" || event.payload.paths.length === 0) return;
      listener({
        paths: event.payload.paths,
        x: event.payload.position.x / scale,
        y: event.payload.position.y / scale,
      });
    });
    if (live) stop = unlisten;
    else unlisten();
  });
  return () => {
    live = false;
    stop?.();
  };
}

/**
 * Runs a collection import, which replaces nothing unasked: when the file
 * holds folders or playlists already standing in the library under the same
 * name, the backend writes nothing and names them. Ask, as rekordbox does,
 * and import again with `replace` only on OK. Null when declined.
 */
export async function importReplacing(
  command: string,
  args: Record<string, unknown>,
  confirmReplace: ConfirmReplace,
): Promise<XmlImportReport | null> {
  const invoke = await tauriInvoke();
  const first = await invoke<XmlImportReport>(command, args);
  return !first.sameNamed?.length ? first
    : await confirmReplace(first.sameNamed) ? invoke<XmlImportReport>(command, { ...args, replace: true }) : null;
}

/** Keep the native Edit menu in sync with the focused editor's history. */
export async function setHistoryMenu(undo: string | null, redo: string | null): Promise<void> {
  if (!isTauri) return;
  const invoke = await tauriInvoke();
  await invoke("set_history_menu", { undo, redo });
}

/**
 * Subscribes to a backend event, returning its own unsubscribe.
 *
 * The event module is imported lazily, so a caller can unsubscribe before the
 * import lands; that case has to be handled or the listener outlives its
 * component.
 */
function subscribe<T>(event: string, listener: (payload: T) => void): (() => void) & { ready: Promise<void> } {
  let live = true;
  let stop: (() => void) | undefined;
  const ready = import("@tauri-apps/api/event").then(async ({ listen }) => {
    const unlisten = await listen<T>(event, (e) => listener(e.payload));
    if (live) stop = unlisten;
    else unlisten();
  });
  const unsubscribe = () => {
    live = false;
    stop?.();
  };
  return Object.assign(unsubscribe, { ready });
}

async function realBackend(): Promise<Backend> {
  const invoke = await tauriInvoke();
  return {
    rekordboxBrowseSettings: () => invoke<string | null>("rekordbox_browse_settings"),
    rekordboxViewColors: () => invoke<RekordboxViewColors>("rekordbox_view_colours"),
    setHotCueColor: (colour) => invoke<void>("set_hot_cue_colour", { colour }),
    librarySummary: () => invoke<LibrarySummary>("library_summary"),
    disableReadOnly: () => invoke<void>("disable_read_only"),
    rememberScreenAssets: (ids, waveformKind) => invoke<void>("remember_screen_assets", { ids, waveformKind }),
    playlistTree: () => invoke<TreeNode[]>("playlist_tree"),
    playlistTreeSnapshot: () => invoke("playlist_tree_snapshot"),
    openView: (spec) => invoke<ViewHandle>("open_view", { spec }),
    fetchRows: (viewId, offset, len, extraColumns) => invoke<RowDto[]>("fetch_rows", { viewId, offset, len, extraColumns }),
    viewIdsInRange: (viewId, from, to) => invoke<string[]>("view_ids_in_range", { viewId, from, to }),
    trackWaveform: async (trackId, kind, window) => {
      // Raw bytes rather than a JSON number array: the three-band detail tag
      // is 158 KB on a five-minute track and JSON would multiply that.
      const bytes = await invoke<ArrayBuffer | number[] | Uint8Array>("track_waveform", {
        trackId,
        kind,
        from: window?.from,
        len: window?.len,
      });
      if (bytes instanceof ArrayBuffer) return new Uint8Array(bytes);
      return bytes instanceof Uint8Array ? bytes : Uint8Array.from(bytes);
    },
    trackPcmWaveform: async (trackId, fromMs, toMs, columns) => {
      const bytes = await invoke<ArrayBuffer | number[] | Uint8Array>("track_pcm_waveform", {
        trackId, fromMs, toMs, columns,
      });
      if (bytes instanceof ArrayBuffer) return new Uint8Array(bytes);
      return bytes instanceof Uint8Array ? bytes : Uint8Array.from(bytes);
    },
    analysisStages: () => invoke<AnalysisStageDescriptor[]>("analysis_stages"),
    analyseTrack: (trackId, mode = "rbxport", settings, keyTag, drawing, keyDisplay) =>
      invoke<AnalysisResult>("analyse_track", { trackId, mode, settings, keyTag: keyTag ?? null, drawing: drawing ?? false, keyDisplay: keyDisplay ?? null }),
    trackBeats: async (trackId, deviceSource) => {
      // Raw bytes rather than a JSON array of objects: a long mix has tens of
      // thousands of beats, and `{"timeMs":123,"downbeat":true}` each is an
      // order of magnitude more to send and to parse.
      const bytes = await invoke<ArrayBuffer | number[] | Uint8Array>("track_beats", {
        track: trackId, deviceSource: deviceSource ?? null,
      });
      if (bytes instanceof ArrayBuffer) return new Uint8Array(bytes);
      return bytes instanceof Uint8Array ? bytes : Uint8Array.from(bytes);
    },
    anyAnalysisLocked: (ids) => invoke<boolean>("any_analysis_locked", { tracks: [...ids] }),
    anyAnalysisUnlocked: (ids) => invoke<boolean>("any_analysis_unlocked", { tracks: [...ids] }),
    gridState: (trackId, deviceSource) => invoke<GridState>("grid_state", { track: trackId, deviceSource: deviceSource ?? null }),
    trackCues: (trackId, device) => device
      ? invoke<Cue[]>("device_track_cues", { track: trackId, path: device.path, format: device.format, deviceTrackId: device.trackId })
      : invoke<Cue[]>("track_cues", { track: trackId }),
    trackPhrases: (trackId) => invoke<Phrase[]>("track_phrases", { track: trackId }),
    editPhrase: (trackId, beat, action) => invoke<boolean>("edit_phrase", { trackId, beat, action }),
    trackVocals: async (trackId) => {
      const bytes = await invoke<ArrayBuffer | number[] | Uint8Array>("track_vocals", {
        track: trackId,
      });
      if (bytes instanceof ArrayBuffer) return new Uint8Array(bytes);
      return bytes instanceof Uint8Array ? bytes : Uint8Array.from(bytes);
    },
    importFiles: async () => {
      const { open } = await import("@tauri-apps/plugin-dialog");
      const picked = await open({
        multiple: true,
        directory: false,
        title: "Add music to the library",
        filters: [
          {
            name: "Audio",
            extensions: ["mp3", "m4a", "aac", "flac", "wav", "aiff", "aif", "ogg", "opus"],
          },
        ],
      });
      // Cancelling is a normal outcome, not an error.
      if (!Array.isArray(picked) || picked.length === 0) return null;
      return invoke<ImportReport>("import_files", { paths: picked });
    },
    importFolder: async () => {
      const { open } = await import("@tauri-apps/plugin-dialog");
      // A folder picker: the native panel cannot offer files and folders at
      // once, so choosing a folder is its own action alongside Import. The
      // backend walks each folder recursively for the audio it recognises.
      const picked = await open({
        multiple: true,
        directory: true,
        title: "Add a folder of music to the library",
      });
      // Cancelling is a normal outcome, not an error.
      if (!Array.isArray(picked) || picked.length === 0) return null;
      return invoke<ImportReport>("import_files", { paths: picked });
    },
    importPaths: (paths) => invoke<ImportReport>("import_files", { paths }),
    listImportFiles: (paths) => invoke<string[]>("list_import_files", { paths }),
    importPathsSlice: (paths) => invoke<ImportReport>("import_files_slice", { paths }),
    importFolderPlaylist: (path, parent, replace, at, copy) =>
      invoke<FolderPlaylistReport>("import_folder_playlist", {
        path, parent, replace: replace ?? null, at: at ?? null, copy: copy ?? null,
      }),
    exportLoopWav: async (track, title, inMs, outMs) => {
      const { save } = await import("@tauri-apps/plugin-dialog");
      const picked = await save({
        title: "Export the loop as WAV",
        defaultPath: `${title} loop.wav`,
        filters: [{ name: "WAV", extensions: ["wav"] }],
      });
      if (typeof picked !== "string") return null;
      return invoke<number>("export_loop_wav", { track, inMs, outMs, path: picked });
    },
    exportPlaylistFile: async (playlistId, name, format, kind) => {
      const { save } = await import("@tauri-apps/plugin-dialog");
      const picked = await save({
        title: `Export ${name} as ${format}`,
        defaultPath: `${name}.${format}`,
        filters: [{ name: format === "txt" ? "Text" : "M3U playlist", extensions: [format] }],
      });
      if (typeof picked !== "string") return null;
      return invoke<number>("export_playlist_file", { playlist: playlistId, path: picked, format, kind: kind ?? null });
    },
    importXml: async (confirmReplace) => {
      const { open } = await import("@tauri-apps/plugin-dialog");
      const picked = await open({
        multiple: false,
        directory: false,
        title: "Choose a rekordbox XML collection",
        filters: [{ name: "rekordbox XML", extensions: ["xml"] }],
      });
      if (typeof picked !== "string") return null;
      return importReplacing("import_xml", { path: picked }, confirmReplace);
    },
    importItunes: async (confirmReplace) => {
      const { open } = await import("@tauri-apps/plugin-dialog");
      const picked = await open({
        multiple: false,
        directory: false,
        title: "Choose the iTunes or Music Library.xml",
        filters: [{ name: "iTunes Library XML", extensions: ["xml"] }],
      });
      if (typeof picked !== "string") return null;
      return importReplacing("import_itunes", { path: picked }, confirmReplace);
    },
    itunesDefaultLibrary: () => invoke<ItunesLibrary | null>("itunes_default_library"),
    chooseItunesLibrary: async () => {
      const { open } = await import("@tauri-apps/plugin-dialog");
      const picked = await open({
        multiple: false,
        directory: false,
        title: "Choose the iTunes or Music Library.xml",
        filters: [{ name: "iTunes Library XML", extensions: ["xml"] }],
      });
      if (typeof picked !== "string") return null;
      return invoke<ItunesLibrary>("itunes_library_at", { path: picked });
    },
    itunesLibraryAt: (path) => invoke<ItunesLibrary>("itunes_library_at", { path }),
    importItunesSelected: (path, ids, confirmReplace) =>
      importReplacing("import_itunes_selected", { path, ids: [...ids] }, confirmReplace),
    exportXml: async () => {
      const { save } = await import("@tauri-apps/plugin-dialog");
      const picked = await save({
        title: "Export the collection as rekordbox XML",
        defaultPath: "rekordbox.xml",
        filters: [{ name: "rekordbox XML", extensions: ["xml"] }],
      });
      if (typeof picked !== "string") return null;
      return invoke<number>("export_xml", { path: picked });
    },
    exportPlaylist: (playlistId, destination, defaults, deleteUnlistedMusic, compatibilityFormat, xdjR1Support, binding) =>
      invoke<ExportReport>("export_playlist", {
        playlist: playlistId,
        destination,
        defaults: defaults ?? null,
        deleteUnlistedMusic: deleteUnlistedMusic ?? false,
        compatibilityFormat: compatibilityFormat ?? null,
        xdjR1Support: xdjR1Support ?? false,
        binding,
      }),
    exportTracksToDevice: (tracks, destination, defaults, compatibilityFormat, xdjR1Support, binding) =>
      invoke<ExportReport>("export_tracks_to_device", { tracks, destination, defaults: defaults ?? null, compatibilityFormat: compatibilityFormat ?? null, xdjR1Support: xdjR1Support ?? false, binding }),
    referenceStickSettings: () => invoke<ReferenceStickSettings>("reference_stick_settings"),
    listDevices: () => invoke<Device[]>("list_devices"),
    onExportProgress: (listener) => subscribe<ExportProgress>("export:progress", listener),
    onImportProgress: (listener) => subscribe<ExportProgress>("import:progress", listener),
    exportProgress: () => invoke<ExportProgress[]>("export_progress"),
    cancelExport: (path) => invoke<void>("cancel_export", { path }),
    getPathMappings: () => invoke<PathMappingsState>("get_path_mappings"),
    discoverPathRoots: (parent) => invoke<PathRoot[]>("discover_path_roots", { parent: parent ?? null }),
    previewPathMappings: (rules: PathRule[]) => invoke<PathMappingPreview>("preview_path_mappings", { rules }),
    savePathMappings: (rules: PathRule[]) => invoke<PathMappingsState>("save_path_mappings", { rules }),
    planMappedPathWrite: () => invoke<MappedPathWritePlan>("plan_mapped_path_write"),
    writeMappedPaths: ({ confirm, backup, expectedTracks }) =>
      invoke<MappedPathWriteReport>("write_mapped_paths", { confirm, backup, expectedTracks }),
    listBackups: () => invoke<Backup[]>("list_backups"),
    backupDirectory: () => invoke<string>("backup_directory"),
    openBackupDirectory: () => invoke<void>("open_backup_directory"),
    backupSizes: (refresh = false) => invoke<BackupSizes>("backup_sizes", { refresh }),
    startBackup: () => invoke<void>("start_backup"),
    cancelBackup: () => invoke<void>("cancel_backup"),
    backupProgress: () => invoke<BackupProgress>("backup_progress"),
    openUrl: (url) => invoke<void>("open_url", { url }),
    backUpLibrary: () => invoke<string>("back_up_library"),
    setBackupDirectory: (directory) => invoke<string>("set_backup_directory", { directory }),
    deleteBackup: (path) => invoke<void>("delete_backup", { path }),
    confirm: async (message, labels) => {
      const inApp = confirmHandler();
      if (inApp) return inApp(message, labels);
      const { ask } = await import("@tauri-apps/plugin-dialog");
      return ask(message, {
        kind: "warning",
        ...(labels ? { okLabel: labels.yes, cancelLabel: labels.no } : {}),
        ...(labels?.title ? { title: labels.title } : {}),
      });
    },
    tell: async (text, title) => {
      const { message } = await import("@tauri-apps/plugin-dialog");
      await message(text, { title, kind: "info" });
    },
    deckLoad: (deck, trackId, loadId) => invoke<void>("deck_load", { deck, track: trackId, loadId }),
    deckUnload: (deck) => invoke<void>("deck_unload", { deck }),
    deckPlay: (deck) => invoke<void>("deck_play", { deck }),
    deckPlayAfter: (deck, delayMs) => invoke<void>("deck_play_after", { deck, delayMs }),
    deckPause: (deck) => invoke<void>("deck_pause", { deck }),
    deckSeek: (deck, positionMs) => invoke<void>("deck_seek", { deck, positionMs }),
    deckMove: (deck, byMs) => invoke<void>("deck_move", { deck, byMs }),
    deckMoveGrid: (deck, gridTimesMs, beats) => invoke<void>("deck_move_grid", { deck, gridTimesMs, beats }),
    previewPlay: (track, positionMs) => invoke<void>("preview_play", { track, positionMs }),
    previewStop: () => invoke<void>("preview_stop"),
    previewState: () => invoke<PreviewState>("preview_state"),
    deckSetLoop: (deck, inMs, outMs) => invoke<void>("deck_set_loop", { deck, inMs, outMs }),
    deckMoveLoop: (deck, inMs, outMs, headByMs, gridTimesMs, beats) =>
      invoke<void>("deck_move_loop", { deck, inMs, outMs, headByMs, gridTimesMs, beats }),
    deckSetActiveLoop: (deck, inMs, outMs) => invoke<void>("deck_set_active_loop", { deck, inMs, outMs }),
    deckLoopActive: (deck, on) => invoke<void>("deck_loop_active", { deck, on }),
    deckClearLoop: (deck) => invoke<void>("deck_clear_loop", { deck }),
    deckScrubBegin: (deck) => invoke<void>("deck_scrub_begin", { deck }),
    deckScrubTo: (deck, positionMs) => invoke<void>("deck_scrub_to", { deck, positionMs }),
    deckScrubEnd: (deck) => invoke<void>("deck_scrub_end", { deck }),
    setMasterLevel: (level) => invoke<void>("set_master_level", { level }),
    audioDevices: () => invoke<AudioDevices>("audio_devices"),
    setAudioDevice: (device) => invoke<void>("set_audio_device", { device }),
    setUpdateChannel: (channel) => invoke<void>("set_update_channel", { channel }),
    checkForUpdate: (channel) => invoke<UpdateCheck>("check_for_update", { channel }),
    readyUpdate: () => invoke<UpdateReady | null>("ready_update"),
    downloadUpdate: () => invoke<UpdateReady>("download_update"),
    restartToUpdate: () => invoke<void>("restart_to_update"),
    onUpdateProgress: (listener) => subscribe<UpdateProgress>("update:progress", listener),
    masterLimiter: () => invoke<Limiter>("master_limiter"),
    setMasterLimiter: (limiter) => invoke<Limiter>("set_master_limiter", { limiter }),
    deckTempo: (deck, tempo) => invoke<void>("deck_tempo", { deck, tempo }),
    deckMasterTempo: (deck, on) => invoke<void>("deck_master_tempo", { deck, on }),
    deckMetronome: (deck, on) => invoke<void>("deck_metronome", { deck, on }),
    setMetronomeGrid: (deck, beats) => invoke<void>("deck_metronome_grid", { deck, beats }),
    deckKeyShift: (deck, semitones) => invoke<void>("deck_key_shift", { deck, semitones }),
    setMetronome: (sound, volume) => invoke<void>("set_metronome", { sound, volume }),
    setAudioConfig: (sampleRate, bufferFrames) =>
      invoke<void>("set_audio_config", { sampleRate, bufferFrames }),
    setChannelBand: (deck, band, position) =>
      invoke<void>("set_channel_band", { deck, band, position }),
    setChannelKill: (deck, band, killed) =>
      invoke<void>("set_channel_kill", { deck, band, killed }),
    setChannelTrim: (deck, trim) => invoke<void>("set_channel_trim", { deck, trim }),
    setCrossfade: (position) => invoke<void>("set_crossfade", { position }),
    setEqCurve: (isolator) => invoke<void>("set_eq_curve", { isolator }),
    appDiagnostics: () => invoke<Diagnostics>("app_diagnostics"),
    appVersion: () => invoke<string>("app_version"),
    openLog: () => invoke<void>("open_log"),
    openLogWindow: async () => { await invoke<void>("open_log_window"); return true; },
    logLines: (after) => invoke<LogPage>("log_lines", { after }),
    openLogFolder: () => invoke<void>("open_log_folder"),
    saveLogText: async (text) => {
      const { save } = await import("@tauri-apps/plugin-dialog");
      const picked = await save({
        title: "Save the log",
        defaultPath: "rbxport log.txt",
        filters: [{ name: "Text", extensions: ["txt", "log"] }],
      });
      if (typeof picked !== "string") return null;
      await invoke<void>("save_log_text", { path: picked, text });
      return picked;
    },
    logStatusMessage: (failed, text) => invoke<void>("log_status_message", { failed, text }),
    revealTrack: (trackId) => invoke<void>("reveal_track", { track: trackId }),
    deckState: () => invoke<Tick>("deck_state"),
    onDeckTick: (listener) => subscribe<Tick>("deck:tick", listener),
    onMeters: (listener) => subscribe<Meters>("deck:meters", listener),
    onDeckEvent: (listener) => {
      // Loaded and failed are the same shape and the same subscription; the
      // message is what tells them apart.
      const stopLoaded = subscribe<DeckEvent>("deck:loaded", listener);
      const stopError = subscribe<DeckEvent>("deck:error", listener);
      return () => {
        stopLoaded();
        stopError();
      };
    },
    onDeckReset: (listener) => subscribe<void>("deck:reset", listener),
    onLibraryReady: (listener) => subscribe("library:ready", () => listener()),
    onLibraryProblem: (listener) => subscribe<LibraryProblem>("library:problem", listener),
    libraryProblem: () => invoke<LibraryProblem | null>("library_problem"),
    permissionsWanted: () => invoke<Permission[]>("permissions_wanted"),
    requestPermission: (permission) => invoke<PermissionAccess>("request_permission", { permission }),
    openPermissionSettings: (permission) => invoke<void>("open_permission_settings", { permission }),
    createLibrary: () => invoke<void>("create_library"),
    useDefaultLibrary: () => invoke<void>("use_default_library"),
    databaseDrives: () => invoke<DatabaseDrive[]>("database_drives"),
    switchLibrary: (masterDb) => invoke<void>("switch_library", { masterDb }),
    onCuesChanged: (listener) => subscribe<string>("cues:changed", listener),
    onGridChanged: (listener) => subscribe<string>("grid:changed", listener),
    onAnalysisChanged: (listener) => subscribe<string>("analysis:changed", listener),
    onAnalysisProgress: (listener) => subscribe<string>("analysis:progress", listener),
    reloadLibrary: () => invoke<number>("reload_library"),
    onMenu: (listener) => subscribe<string>("menu", listener),
    setMenuLabels: (labels, released) => invoke<void>("set_menu_labels", { labels, released }),
    setKeyboardCapture: (active) => invoke<void>("set_keyboard_capture", { active }),
    setMenuTargets: (targets) => invoke<void>("set_menu_targets", { targets }),
    setMenuEnabled: (items) => invoke<void>("set_menu_enabled", { items }),
    serveScripts: (handle) => {
      // Ready only once the listener is in: a request sent before then would
      // reach nobody and wait out its timeout.
      let live = true;
      let stop: (() => void) | undefined;
      void import("@tauri-apps/api/event").then(async ({ listen }) => {
        const unlisten = await listen<ScriptRequest>("script:request", (e) => {
          void handle(e.payload).then((reply) =>
            invoke<void>("script_reply", { id: e.payload.id, value: reply.value ?? null, error: reply.error ?? null }),
          );
        });
        if (!live) {
          unlisten();
          return;
        }
        stop = unlisten;
        await invoke<void>("script_ready");
      });
      return () => {
        live = false;
        stop?.();
      };
    },
    mirrorPreferences: (preferences) => invoke<void>("script_preferences", { preferences }),
    onDevicesChanged: (listener) => subscribe("devices:changed", () => listener()),
    linkStatus: () => invoke<LinkStatus>("link_status"),
    linkPeers: () => invoke<LinkPeerSeen[]>("link_peers"),
    onLinkPeers: (listener) => subscribe<LinkPeerSeen[]>("link:peers", listener),
    startLinkExport: (iface, settings, keySort, exportName) => invoke<LinkStatus>("start_link_export", {
      interface: iface ?? null,
      deviceSettings: settings ?? null,
      alphabeticalKeys: keySort === "alphabetical",
      exportName: exportName ?? null,
    }),
    stopLinkExport: () => invoke<LinkStatus>("stop_link_export"),
    loadTrackOnLink: (playerNumber, trackId) => invoke<void>("link_load_track", { playerNumber, trackId }),
    setLinkMaster: (on) => invoke<LinkStatus>("link_set_master", { on }),
    nudgeLinkMaster: (deltaBpm) => invoke<LinkStatus>("link_nudge_master", { deltaBpm }),
    takeLinkMasterTempo: () => invoke<LinkStatus>("link_take_master_tempo"),
    onLinkStatus: (listener) => subscribe<LinkStatus>("link:status", listener),
    loadedRows: (rows, tracks) => invoke<string[]>("loaded_rows", { rows, tracks }),
    playedTracks: () => invoke<string[]>("played_tracks"),
    resetPlayedTracks: () => invoke<void>("reset_played_tracks"),
    setResetLinkColorsOnExit: (reset) => invoke<void>("set_reset_link_colors_on_exit", { reset }),
    onPlayedChanged: (listener) => subscribe("played:changed", () => listener()),
    missingTracks: (offset, limit, rescan, keepOrder, snapshot) => invoke<MissingTracks>("missing_tracks", { offset, limit, rescan, keepOrder, snapshot }),
    trackMissing: (trackId) => invoke<boolean | null>("track_missing", { track: trackId }),
    sortMissingTracks: (column, forwards, snapshot) => invoke<void>("sort_missing_tracks", { column, forwards, snapshot }),
    removeMissingTracks: (tracks, snapshot) => invoke<number>("remove_missing_tracks", { tracks, snapshot }),
    unanalysedTracks: (from, limit) => invoke<UnanalysedTracks>("unanalysed_tracks", { from, limit }),
    findDuplicates: (limit) => invoke<Duplicates>("find_duplicates", { limit }),
    // rekordbox's chooser [OBS 7.2.19 static, `MissingFileTable::showFileChooser`
    // @0x1012a82c0]: "Choose a new fullpath for : <file name>", only files of
    // the track's own extension ("*" + `getFileExtension()`), opened where the
    // last Relocate found its file, and the first time in the Music folder
    // (`getSpecialLocation(userMusicDirectory)` @0x1012a6a14).
    chooseRelocateFile: async (title, fileName, folder) => {
      const { open } = await import("@tauri-apps/plugin-dialog");
      const { audioDir } = await import("@tauri-apps/api/path");
      const defaultPath = folder ?? (await audioDir().catch(() => null));
      const dot = fileName.lastIndexOf(".");
      const extension = dot > 0 ? fileName.slice(dot + 1) : "";
      const picked = await open({
        multiple: false,
        directory: false,
        title,
        ...(extension !== "" ? { filters: [{ name: `*.${extension}`, extensions: [extension] }] } : {}),
        ...(defaultPath !== null ? { defaultPath } : {}),
      });
      // Cancelling is a normal outcome, not an error.
      return typeof picked === "string" ? picked : null;
    },
    relocateTrack: (trackId, path, snapshot) => invoke<RelocateReport>("relocate_track", { track: trackId, path, snapshot }),
    beginBrowserRelocation: (tracks, context) => invoke<string>("begin_browser_relocation", { tracks, context }),
    relocationTargets: (tracks, snapshot) => invoke<MissingTrack[]>("relocation_targets", { tracks, snapshot }),
    relocateByLocation: (tracks, from, to, snapshot) => invoke<RelocateReport>("relocate_by_location", { tracks, from, to, snapshot }),
    autoRelocate: (search, tracks, snapshot) => invoke<RelocateReport>("auto_relocate", { search, tracks, snapshot }),
    onRelocateProgress: listener => subscribe<RelocateProgress>("relocate:progress", listener),
    cancelAutoRelocate: id => invoke<void>("cancel_auto_relocate", { id }),
    pickImage: async (title) => {
      const { open } = await import("@tauri-apps/plugin-dialog");
      const picked = await open({
        multiple: false,
        directory: false,
        title,
        filters: [{ name: "Image", extensions: ["jpg", "jpeg", "png"] }],
      });
      return typeof picked === "string" ? picked : null;
    },
    pickFolder: async (title) => {
      const { open } = await import("@tauri-apps/plugin-dialog");
      const picked = await open({ multiple: false, directory: true, title });
      // Cancelling is a normal outcome, not an error.
      return typeof picked === "string" ? picked : null;
    },
    openPreferences: async (pane) => {
      await invoke<void>("open_preferences", { pane });
      return true;
    },
    onPreferencesReset: (listener) => subscribe<PreferencesRequest>("preferences:reset", listener),
    requestPreferencesReset: async (what) => {
      const { emit } = await import("@tauri-apps/api/event");
      await emit("preferences:reset", what);
    },
    closeWindow: async () => {
      const { getCurrentWindow } = await import("@tauri-apps/api/window");
      await getCurrentWindow().close();
    },
    openReportWindow: async () => { await invoke("open_report_window"); return true; },
    reportAttachment: () => invoke<string>("report_attachment"),
    openReportAttachment: (attachment) => invoke<void>("open_report_attachment", { attachment }),
    openSyncWindow: async () => {
      await invoke<void>("open_sync_window");
      return true;
    },
    openMissingFiles: async () => { await invoke<void>("open_missing_files"); return true; },
    onMissingFilesRequested: (listener) => subscribe<string>("missing-files:open", listener),
    missingFilesReady: (id, opened) => invoke<boolean>("missing_files_ready", { id, opened }),
    syncDevices: (playlists, destinations, defaults, automatic, ejectAfterSync, deleteUnlistedMusic, compatibilityFormat, verifyAll, xdjR1Support, expectedVolumeIds, migration) =>
      invoke<SyncDeviceReport[]>("sync_devices", {
        playlists,
        destinations,
        defaults: defaults ?? null,
        automatic: automatic ?? null,
        ejectAfterSync: ejectAfterSync ?? false,
        deleteUnlistedMusic: deleteUnlistedMusic ?? false,
        compatibilityFormat: compatibilityFormat ?? null,
        xdjR1Support: xdjR1Support ?? false,
        verifyAll: verifyAll ?? false,
        expectedVolumeIds,
        migration,
      }),
    estimateSync: (playlists, destinations, deleteUnlistedMusic, compatibilityFormat, xdjR1Support) =>
      invoke<SyncEstimate[]>("estimate_sync", {
        playlists,
        destinations,
        deleteUnlistedMusic: deleteUnlistedMusic ?? false,
        compatibilityFormat: compatibilityFormat ?? null,
        xdjR1Support: xdjR1Support ?? false,
      }),
    validateExportFiles: (playlists) => invoke<MissingExportFile[]>("validate_export_files", { playlists }),
    importUsb: (path, cues, history, settings, ratings) => invoke("import_usb", { path, cues, history, settings, ratings }),
    ejectDevice: (path, volumeId) => invoke<void>("eject_device", { path, volumeId }),
    formatDevice: (path, layout) => invoke<void>("format_device", { path, layout }),
    deviceSyncState: (path) => invoke<DeviceSyncState>("device_sync_state", { path }),
    smartRule: (playlist) => invoke<SmartRule>("smart_rule", { playlist }),
    onSyncProgress: (listener) => subscribe<SyncProgress>("sync:progress", listener),
    deviceSettings: (path) => invoke<DeviceSettings>("device_settings", { path }),
    inspectDeviceCatalogs: (path, reviewMigration, volumeId) => invoke<CatalogInspection>("inspect_device_catalogs", { path, reviewMigration, volumeId }),
    applyDevicePlaylistMigration: (path, volumeId, revision, excluded) => invoke("apply_device_playlist_migration", { path, volumeId, revision, excluded }),
    recoverDeviceCatalogs: (path, volumeId) => invoke<void>("recover_device_catalogs", { path, volumeId }),
    reviewDeviceDuplicates: (path, volumeId) => invoke("review_device_duplicates", { path, volumeId }),
    removeDeviceDuplicates: (path, volumeId, revision, selected) => invoke("remove_device_duplicates", { path, volumeId, revision, selected }),
    deviceCatalogBackups: (path, volumeId) => invoke<DeviceCatalogBackup[]>("device_catalog_backups", { path, volumeId }),
    backupDeviceCatalogs: (path, volumeId) => invoke<void>("backup_device_catalogs", { path, volumeId }),
    previewDeviceCatalogRestore: (path, volumeId) => invoke<string>("preview_device_catalog_restore", { path, volumeId }),
    restoreDeviceCatalogs: (path, volumeId, backupId, revision) => invoke<void>("restore_device_catalogs", { path, volumeId, backupId, revision }),
    deviceLibraryBackups: (path, volumeId) => invoke<LocalDeviceBackups>("device_library_backups", { path, volumeId }),
    setDeviceLibraryBackupOnEject: (path, volumeId, enabled) => invoke<void>("set_device_library_backup_on_eject", { path, volumeId, enabled }),
    backupDeviceLibrary: (path, volumeId) => invoke<void>("backup_device_library", { path, volumeId }),
    restoreDeviceLibrary: (path, volumeId, backupId, revision, audioFolder) => invoke<void>("restore_device_library", { path, volumeId, backupId, revision, audioFolder }),
    jogImage: (path, volumeId, action, source) => invoke<JogImageState>("jog_image", { path, volumeId, action, source: source ?? null }),
    writeDeviceDefaults: (path, defaults) => invoke<DeviceSettings>("write_device_defaults", { path, defaults }),
    saveDeviceSettings: (path, settings, observed) =>
      invoke<DeviceSettings>("save_device_settings", { path, settings, observed }),
    ensureDeviceLibrary: (path, defaults) =>
      invoke<DeviceSettings>("ensure_device_library", { path, defaults: defaults ?? null }),
    explorerRoots: () => invoke<ExplorerRoot[]>("explorer_roots"),
    explorerChildren: (path) => invoke<ExplorerChildren>("explorer_children", { path }),
    deviceLibraries: (path) => invoke<DeviceLibrary[]>("device_libraries", { path }),
    devicePlaylistCollectionTracks: (path, format, tracks) =>
      invoke<(string | null)[]>("device_playlist_collection_tracks", { path, format, tracks }),
    devicePlaylistEdit: (path, format, edit, revision) =>
      invoke<DevicePlaylistEditResult>("device_playlist_edit", { path, format, edit, revision }),
    devicePlaylistAddFiles: (path, format, playlist, tracks, options) =>
      invoke<DevicePlaylistEditResult>("device_playlist_add_files", { path, format, playlist, tracks, ...options }),
    devicePlaylistAddCollection: (path, format, playlist, tracks, options) =>
      invoke<DevicePlaylistEditResult>("device_playlist_add_collection", { path, format, playlist, tracks, options }),
    devicePlaylistDuplicates: (path, format, playlist, tracks) =>
      invoke<string[]>("device_playlist_duplicates", { path, format, playlist, tracks }),
    devicePlaylistImport: (path, format, id, missing, destination) =>
      invoke<DevicePlaylistImportResult>("device_playlist_import", { path, format, id, missing, destination: destination ?? null }),
    devicePlaylistImportPlan: (path, format, id, destination) =>
      invoke<DevicePlaylistImportPlan>("device_playlist_import_plan", { path, format, id, destination: destination ?? null }),
    onLibraryChanged: (listener) => {
      // Tauri's listen resolves asynchronously; unsubscribing before it does
      // has to still work, so the flag is checked when it lands.
      let live = true;
      let stop: (() => void) | undefined;
      void import("@tauri-apps/api/event").then(async ({ listen }) => {
        const unlisten = await listen<number>("library:changed", (e) => listener(e.payload));
        if (live) stop = unlisten;
        else unlisten();
      });
      return () => {
        live = false;
        stop?.();
      };
    },
    onTagListChanged: (listener) => subscribe("tag-list:changed", () => listener()),
    onEditHistory: (listener) => subscribe<EditHistoryState>("edit-history:changed", listener),
    edits: {
      createPlaylist: (name, parent, index) => invoke<number>("create_playlist", { name, parent, index }),
      createPlaylistWithResult: (name, parent, index, context) => invoke<CreatedPlaylist>("create_playlist_with_result", { name, parent, index, context }),
      createSmartPlaylist: (name, parent, rule, index) => invoke<number>("create_smart_playlist", { name, parent, rule, index }),
      setSmartRule: (playlist, rule) => invoke<number>("set_smart_rule", { playlist, rule }),
      createFolder: (name, parent, index) => invoke<number>("create_folder", { name, parent, index }),
      renamePlaylist: (id, name) => invoke<EditHistoryState>("rename_playlist", { id, name }),
      movePlaylist: (id, parent, index) => invoke<EditHistoryState>("move_playlist", { id, parent, index }),
      sortItems: (folder, language) => invoke<EditHistoryState>("sort_playlist_items", { folder, language }),
      deletePlaylist: (id) => invoke<EditHistoryState>("delete_playlist", { id }),
      playlistDeletionContext: () => invoke<string>("playlist_deletion_context"),
      deletePlaylistChildren: (roots, expected, context) => invoke<EditHistoryState>("delete_playlist_children", { roots, expected, context }),
      undoEdit: () => invoke<EditHistoryState>("undo_edit"),
      redoEdit: () => invoke<EditHistoryState>("redo_edit"),
      addTracksToPlaylist: (playlist, tracks, allowDuplicates, transaction) =>
        invoke<{ generation: number; added: number }>("add_tracks_to_playlist", { playlist, tracks, allowDuplicates, transaction }),
      playlistDuplicates: (playlist, tracks) =>
        invoke<string[]>("playlist_duplicates", { playlist, tracks }),
      reloadTags: (tracks) => invoke<number>("reload_tags", { tracks }),
      addToTagList: (tracks) => invoke<number>("add_to_tag_list", { tracks }),
      removeFromTagList: (tracks) => invoke<number>("remove_from_tag_list", { tracks }),
      clearTagList: () => invoke<number>("clear_tag_list"),
      removeTracksFromPlaylist: (playlist, tracks) =>
        invoke<EditHistoryState>("remove_tracks_from_playlist", { playlist, tracks }),
      resetPlayCount: (tracks) => invoke<EditHistoryState>("reset_play_count", { tracks }),
      recordPlay: (track) => invoke<number>("record_play", { track }),
      removeFromHistory: (history, tracks) => invoke<number>("remove_from_history", { history, tracks }),
      removeFromCollection: (tracks) => invoke<number>("remove_from_collection", { tracks }),
      mergeDuplicates: (representative, others) =>
        invoke<EditHistoryState>("merge_duplicates", { representative, others }),
      reorderPlaylist: (playlist, tracks) =>
        invoke<number>("reorder_playlist", { playlist, tracks }),
      setTrackRating: (tracks, stars) => invoke<EditHistoryState>("set_track_rating", { tracks, stars }),
      setTrackComment: (tracks, comment) => invoke<EditHistoryState>("set_track_comment", { tracks, comment }),
      setTrackColor: (tracks, color) => invoke<EditHistoryState>("set_track_color", { tracks, color }),
      addCue: (track, kind, positionMs) => invoke<string>("add_cue", { track, kind, positionMs }),
      addLoop: (track, kind, inMs, outMs, beats) =>
        invoke<string>("add_loop", { track, kind, inMs, outMs, beats: beats ?? null }),
      moveCue: (cue, positionMs) => invoke<void>("move_cue", { cue, positionMs }),
      moveHotCue: (cue, letter) => invoke<void>("move_hot_cue", { cue, kind: { hot: letter } }),
      setCueColour: (cue, colour) => invoke<void>("set_cue_colour", { cue, colour }),
      setCueComment: (cue, comment) => invoke<void>("set_cue_comment", { cue, comment }),
      setActiveLoop: (cue, on) => invoke<void>("set_active_loop", { cue, on }),
      clearDuplicateHotCue: (track, letter, expected) => invoke<void>("clear_duplicate_hot_cue", { track, letter, expected }),
      deleteCue: (cue) => invoke<void>("delete_cue", { cue }),
      gridEdit: (track, edit, options) =>
        invoke<GridState>("grid_edit", {
          track, edit, fromMs: options?.fromMs ?? null, deck: options?.deck ?? null, options,
        }),
      gridUndo: (track, deck, deviceSource) => invoke<GridState>("grid_undo", { track, deck: deck ?? null, deviceSource: deviceSource ?? null }),
      gridRedo: (track, deck, deviceSource) => invoke<GridState>("grid_redo", { track, deck: deck ?? null, deviceSource: deviceSource ?? null }),
      gridLock: (track, on) => invoke<GridState>("grid_lock", { track, on }),
      convertMemoryCuesToHot: (track) => invoke<number>("convert_memory_cues_to_hot", { track }),
      setTrackField: (tracks, field, value, options) =>
        invoke<EditHistoryState>("set_track_field", {
          tracks, field, value,
          writeKeyTag: options?.writeKeyTag ?? false,
          writeMetadataTags: options?.writeMetadataTags ?? false,
        }),
      addArtwork: (tracks, image) => invoke<EditHistoryState>("add_artwork", { tracks, image }),
      addPlaylistArtwork: (playlist, image) => invoke<number>("add_playlist_artwork", { playlist, image }),
      setMyTags: (track, tags, comments) => invoke<EditHistoryState>("set_my_tags", { track, tags, comments: comments ?? false }),
      putMyTag: (tracks, tag, on, comments) =>
        invoke<EditHistoryState>("put_my_tag", { tracks, tag, on, comments: comments ?? false }),
      writeMyTagComments: (on) => invoke<EditHistoryState>("write_my_tag_comments", { on }),
      createMyTag: (category) => invoke<{ id: string; name: string }>("create_my_tag", { category }),
      moveMyTag: (tag, category, index) => invoke<EditHistoryState>("move_my_tag", { tag, category, index }),
      renameMyTag: (id, name, comments) => invoke<number>("rename_my_tag", { id, name, comments: comments ?? null }),
      deleteMyTag: (id, comments) => invoke<number>("delete_my_tag", { id, comments: comments ?? null }),
      setColorName: (id, name) => invoke<number>("set_color_name", { id, name }),
      clearArtwork: (tracks) => invoke<EditHistoryState>("clear_artwork", { tracks }),
    },
    filterValues: (spec) => invoke<FilterValues>("filter_values", { spec }),
    colorNames: (source) => invoke<string[]>("color_names", { path: source?.path ?? null, format: source?.format ?? null }),
    trackDetails: (trackId) => invoke<TrackDetails>("track_details", { track: trackId }),
    trackPlaylists: (trackId) => invoke<RelatedPlaylist[]>("track_playlists", { track: trackId }),
    trackHistories: (trackId) => invoke<RelatedPlaylist[]>("track_histories", { track: trackId }),
    selectionDetails: (trackIds) => invoke<SelectionDetails>("selection_details", { tracks: trackIds }),
    trackLookups: () => invoke<TrackLookups>("track_lookups"),
    selectionMyTags: (trackIds) => invoke<string[]>("selection_my_tags", { tracks: trackIds }),
  };
}

let backendPromise: Promise<Backend> | null = null;

export function getBackend(): Promise<Backend> {
  const mockBackendEnabled = import.meta.env.MODE === "test"
    || (typeof __RBL_MOCK_BACKEND__ !== "undefined" && __RBL_MOCK_BACKEND__);
  backendPromise ??= isTauri
    ? realBackend()
    : mockBackendEnabled
      ? import("./backend-mock").then((m) => m.createMockBackend())
      : Promise.reject(new Error("The browser mock backend is not included in this build."));
  return backendPromise;
}

/** Test seam: lets e2e and unit tests substitute a backend. */
export function __setBackend(b: Backend | null): void {
  backendPromise = b ? Promise.resolve(b) : null;
}
