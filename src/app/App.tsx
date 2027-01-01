import { randomUUID } from "@/compat/runtime";
import { useLoadedTracks } from "@/store/useLoadedTracks";
import type { LoadedTrack } from "@/ipc/types";
import { ImportSkipsDialog } from "@/components/ImportSkipsDialog";
import { ConfirmHost } from "@/components/ConfirmDialog";
import type { ColorOwner } from "@/store/useColorNames";
import type { DuplicateAnswer } from "@/components/DuplicateTracksDialog";
import { dropFolders, type FolderClashAnswer } from "@/lib/folderDrop";
import { importCollection } from "@/lib/xmlImport";
import { JobQueue, slices, type JobView } from "@/lib/jobQueue";
import { importInSlices, removeInSlices } from "@/lib/bulkJobs";
import { INITIAL_SYNC, deckStartedPlaying, isFollowing, masterOutputOnAir, pressMaster, selectSyncMaster, toggleBeatSync, type MasterPlayback, type SyncState } from "@/lib/syncMaster";
import { skippedTail } from "@/lib/importSkips";
import { useBackupProgress } from "@/store/useBackupProgress";
import { useExportProgress } from "@/store/useExportProgress";
import { isExportActive } from "@/lib/exportProgress";
import { reportStartupPaint } from "@/lib/startup";
import { tagWriteNotice, tagWriteOptions } from "@/lib/tagWrite";
import { useShowWindowWhenReady } from "@/lib/windowReady";
import { waveformKindOf } from "@/canvas";
import { useAutoJoinLink } from "@/store/useAutoJoinLink";
import { useEventCallback } from "@/store/useEventCallback";
import { useCommands } from "@/store/useCommands";
import { useReportWindow } from "@/store/useReportWindow";
/**
 * Export-mode shell.
 *
 * Composes the measured regions: top bar, library tree, track browser, status
 * bar. The preview player region is reserved but not yet implemented (it lands
 * with `rbl-audio` in Milestone 1).
 */
import type { TrackSearchField } from "@/lib/search";

import { lazy, Suspense, useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { droppedFilePaths, getBackend, rememberDroppedFileLocations, subscribeNativeFileDrops } from "@/ipc/client";
import type {
  Backend, CatalogInspection, DeckId, DeckTick, Device, DirectExportBinding, ImportReport, LibraryProblem, LibrarySummary, RowDto, SortColumn, TrackField, TreeNode, ViewSpec,
} from "@/ipc/types";
import { TREE_ROOT } from "@/ipc/types";
import { TrackTable, type TrackDrag } from "@/views/browser/TrackTable";
import { watchDetailWaveforms } from "@/lib/detailWaveformCache";
import { clearWaveformPreviewCache } from "@/views/browser/WaveformPreview";
import { TreeView } from "@/views/tree/TreeView";
import { ConnectedTopBar } from "@/views/topbar/TopBar";
import { StatusBar } from "@/views/statusbar/StatusBar";
import { LinkDeckStrip } from "@/views/statusbar/LinkDeckStrip";
import styles from "./App.module.css";
import { locateLoadedTrack } from "@/lib/locateLoaded";
import { keyMap, releasedMenuIds } from "@/lib/keyPresets";
import { detectPlatform, dispatch, isTyping, menuAccelerator, type Action } from "@/lib/shortcuts";
import { hasCommand, runCommand } from "@/lib/commands";
import { useMissingFilesManager } from "@/views/library/useMissingFilesManager";
import { browserFocus, followBrowserFocus, onBrowserFocus, setBrowserFocus, type BrowserFocus } from "@/lib/browserFocus";
import { menuBarEnabled, menuBarAction, menuBarTargets, menuBarSide, menuBarState, onMenuBarState } from "@/lib/menuBar";
import { hasEditHistory, runEditHistory, setLibraryEditHistory } from "@/lib/editHistory";
import { transposeKey } from "@/lib/camelot";
import { stepMasterGain, toggleMute } from "@/lib/volume";
import { clampWidth, fitInfo, fitTree, infoBounds, paletteBounds, sidePanels, subHeightBounds, TREE_BOUNDS } from "@/lib/splitter";
import { exportSummary } from "@/lib/exportSummary";
import { prepareDevicePlaylistDrop } from "@/lib/devicePlaylistDrop";
import { deviceId, devicePath, renamedDevice } from "@/lib/devices";
import { canEditDeviceNode, DEVICE_ASKS, deviceNodeId, deviceParentFor, devicePlaylistsOf, isDeviceLibraryKind, parseDeviceNodeId } from "@/lib/deviceLibrary";
import { useDeviceLibraries } from "@/store/useDeviceLibraries";
import { refusal, resolveMenu } from "@/lib/menu";
import { assignSlot, clearSlot, PALETTE_ROW_HEIGHT, resizeLists, reverseSlot, setBank, sortSlot, toggleLists, type PaletteBank, type PaletteSort } from "@/lib/palette";
import { nextSort, specForNode, type SortState } from "@/lib/viewSpec";
import {
  DEFAULT_SUB_HEIGHT, DEFAULT_SUB_TREE_WIDTH, DEFAULT_SUB_WIDTH, loadSession, saveSession, SEEDED_NODES, SEEDED_ROWS,
  type TrafficLightSource,
  type ArtworkMode,
} from "@/lib/session";
import { startWindowDrag, toggleWindowMaximise } from "@/lib/windowDrag";
import { AppCost } from "@/views/topbar/AppCost";
import { useAudioOutput } from "@/store/useAudioOutput";
import { useLimiter } from "@/store/useLimiter";
import { onPreviewError, stopPreview } from "@/store/usePreview";
import { releaseNotesUrl } from "@/lib/updateChannel";
import { useUpdater } from "@/store/useUpdater";
import { UpdateReadyNotice } from "@/views/update/UpdateReadyNotice";
import { MasterOutputProvider, MasterOutputConnection, useMasterControls, useMasterDisplay } from "@/store/MasterOutput";
import { asLayout, deckCount, hidesSecondDeck, isFullDeck, type PlayerLayout } from "@/lib/layout";
import { errorMessage } from "@/lib/errorMessage";
import { FIELD_LABEL } from "@/views/info/fieldLabel";
import { SubBrowser } from "@/views/subbrowser/SubBrowser";
import { PaletteBar, PlaylistPalette } from "@/views/palette/PlaylistPalette";
import { RightRail } from "@/views/browser/RightRail";
import { InfoSlot } from "@/views/info/InfoSlot";
import { MyTagPanel } from "@/views/browser/MyTagPanel";
import { columnContextFor, useColumns, type ColumnContext } from "@/store/useColumns";
import { useExplorer } from "@/store/useExplorer";
import { explorerPath, hasLooseId, importLoose, isLooseId } from "@/lib/explorer";
import { childrenOf, containerOf, createdNode, HISTORY_EXPORT_PREFIX, insertionFor, isHistorySession, subtreeIds, withSources } from "@/lib/tree";
import { DETAIL_BARS } from "@/lib/player";
import type { Deck as SyncDeck } from "@/lib/sync";
import { LayoutDualIcon } from "@/components/icons";
import { Player } from "@/views/player/Player";
import { MixerStrip } from "@/views/player/MixerStrip";
import { DualZoom } from "@/views/player/DualDeck";
import type { PreferencesTarget } from "@/views/settings/Preferences";
import { PreferencesProvider, usePreferencesStore } from "@/store/usePreferences";
import { storedPreferences, type PreferencePane } from "@/lib/preferences";
import { answer, deckNumber, setPlaying, whenLoaded, withSetting, type ScriptHandler } from "@/lib/scripting";
import { continuesFrom, playedToEnd, skipRowIndex, type ListPosition } from "@/lib/continuousPlay";
import { useAnalysis } from "@/store/useAnalysis";
import type { AnalysisChoice } from "@/views/analysis/AnalysisDialog";
import { autoAnalysisOffer, takeRemainingPages } from "@/lib/autoAnalysis";
import { usePermissions } from "@/store/usePermissions";
import type { LibraryQuestion } from "@/views/library/NewLibraryDialog";
import type { QueueItem } from "@/lib/queue";
import { TrackFilter } from "@/views/browser/TrackFilter";
import { EMPTY_FILTER, toSpecFilter, type FilterState } from "@/lib/trackFilter";
import type { AnalysisResult, DeviceImportMissing, DevicePlaylistEdit, DevicePlaylistImportPlan, FilterValues, LinkPeerSeen, LinkStatus, ListTotals, RelocateSearch, SmartRule, TrackLookups, UnanalysedTracks } from "@/ipc/types";
import { statusBarListText } from "@/lib/format";
import { RelocateWindow, type Search } from "@/views/library/RelocateProgress";
import { autoRelocated, missingAmong, relocateSteps, relocateTracks } from "@/lib/relocate";
import { useTooltip } from "@/store/usePreferences";
import { useTranslation } from "@/i18n";
import { useNativeMenu } from "@/store/useNativeMenu";

interface PlaylistTree {
  nodes: readonly TreeNode[];
  context: string | null;
  epoch: number;
}

/** The commands the shell itself registers, and so the keys it runs. */
const SHELL_COMMANDS: ReadonlySet<Action> = new Set<Action>([
  "volumeUp", "volumeDown", "mute", "focusSearch", "clearSearch",
  "zoomIn", "zoomOut", "zoomReset",
]);

/**
 * The metadata fields a row already carries, so an edit to one can be shown
 * before the backend has answered. The others live only in the information
 * panel's record, which is re-read anyway.
 */
const ROW_FIELDS: ReadonlySet<TrackField> = new Set<TrackField>([
  "title", "artist", "album", "genre", "label", "key",
]);

const DuplicateTracksDialog = lazy(() => import("@/components/DuplicateTracksDialog").then(m => ({ default: m.DuplicateTracksDialog })));
const FolderClashDialog = lazy(() => import("@/components/FolderClashDialog").then(m => ({ default: m.FolderClashDialog })));
const DeviceImportCopyDialog = lazy(() => import("@/components/DeviceImportCopyDialog").then(m => ({ default: m.DeviceImportCopyDialog })));
const AnalysisDialog = lazy(() => import("@/views/analysis/AnalysisDialog").then(m => ({ default: m.AnalysisDialog })));
const PermissionsDialog = lazy(() => import("@/views/library/PermissionsDialog").then(m => ({ default: m.PermissionsDialog })));
const NewLibraryDialog = lazy(() => import("@/views/library/NewLibraryDialog").then(m => ({ default: m.NewLibraryDialog })));
const DevicePanel = lazy(() => import("@/views/devices/DevicePanel").then(m => ({ default: m.DevicePanel })));
const InfoPanel = lazy(() => import("@/views/info/InfoPanel").then(m => ({ default: m.InfoPanel })));
const ReportBug = lazy(() => import("@/views/report/ReportBug").then(m => ({ default: m.ReportBug })));
const LogView = lazy(() => import("@/views/log/LogView").then(m => ({ default: m.LogView })));
const UpdateManager = lazy(() => import("@/views/update/UpdateManager").then(m => ({ default: m.UpdateManager })));
const Preferences = lazy(() => import("@/views/settings/Preferences").then(m => ({ default: m.Preferences })));
const SyncManager = lazy(() => import("@/views/sync/SyncManager").then(m => ({ default: m.SyncManager })));
const PlaylistMigrationDialog = lazy(() => import("@/views/sync/PlaylistMigrationDialog").then(m => ({ default: m.PlaylistMigrationDialog })));
const SmartPlaylistEditor = lazy(() => import("@/views/tree/SmartPlaylistEditor").then(m => ({ default: m.SmartPlaylistEditor })));
const prepareMissingFiles = () => import("@/views/library/MissingFileManager").then(m => ({ default: m.MissingFileManager }));
const MissingFileManager = lazy(prepareMissingFiles);
const DuplicatedFileManager = lazy(() => import("@/views/library/DuplicatedFileManager").then(m => ({ default: m.DuplicatedFileManager })));

const SHOW_MAIN_SUPPORT = true;

/**
 * How many tracks one backend call handles in a long operation. Each call is
 * one database write, so a slice is the unit the status bar's progress moves
 * in and the longest a Stop waits.
 */
const ADD_SLICE = 100;

function ConnectedPreferences(props: Omit<React.ComponentProps<typeof Preferences>, "reduction" | "vu" | "peakLeft" | "peakRight">) {
  const master = useMasterDisplay();
  return <Preferences {...props} reduction={master.reduction} vu={master.vu}
    peakLeft={master.peakLeft} peakRight={master.peakRight} />;
}

function useClock(): string {
  const [now, setNow] = useState(() => new Date());
  useEffect(() => {
    // Tick on the minute boundary rather than polling: idle CPU budget is 0.5%.
    let timer: ReturnType<typeof setTimeout>;
    const schedule = () => {
      timer = setTimeout(() => {
        setNow(new Date());
        schedule();
      }, 60_000 - (Date.now() % 60_000));
    };
    schedule();
    return () => clearTimeout(timer);
  }, []);
  return `${now.getHours() % 12 || 12}:${String(now.getMinutes()).padStart(2, "0")}`;
}

export function App() {
  return <MasterOutputProvider><AppBody /></MasterOutputProvider>;
}

function AppBody() {
  const t = useTranslation();
  const prefs = usePreferencesStore();
  const releasedMenus = useMemo(() => releasedMenuIds(prefs.preferences.keyboard), [prefs.preferences.keyboard]);
  const releasedMenusKey = releasedMenus.join(",");
  const menuReady = useNativeMenu(t, releasedMenusKey);
  useShowWindowWhenReady(menuReady);
  useEffect(() => { reportStartupPaint("shell-painted"); }, []);
  useEffect(() => {
    // Native file drags can land anywhere, including outside a drop target.
    // Cancel WebKit's file navigation without stopping playlist/deck handlers.
    const preventFileNavigation = (event: DragEvent) => {
      if (event.type === "drop") rememberDroppedFileLocations(event.dataTransfer);
      if (event.dataTransfer?.types.includes("Files") || event.dataTransfer?.files.length) {
        event.preventDefault();
      }
    };
    // Accept file drags first so WebKit dispatches a DOM drop instead of
    // falling back to native navigation before a drop handler can run.
    document.addEventListener("dragover", preventFileNavigation, true);
    document.addEventListener("drop", preventFileNavigation, true);
    return () => {
      document.removeEventListener("dragover", preventFileNavigation, true);
      document.removeEventListener("drop", preventFileNavigation, true);
    };
  }, []);
  // Read once, synchronously, so the first render is already the layout the
  // window closed with rather than the default that then jumps.
  const [restored] = useState(loadSession);

  // Startup/replacement ownership, independent of ordinary edit generations.
  const libraryReadyEpoch = useRef(0);
  const [playlistTree, setPlaylistTree] = useState<PlaylistTree>({ nodes: restored.tree, context: null, epoch: -1 });
  const tree = playlistTree.nodes;
  const refreshPlaylistTree = useCallback(async (backend: Backend) => {
    const epoch = libraryReadyEpoch.current;
    const { nodes, context } = await backend.playlistTreeSnapshot();
    if (libraryReadyEpoch.current !== epoch) return null;
    const snapshot = { nodes: withSources(nodes), context, epoch };
    setPlaylistTree(snapshot);
    return snapshot;
  }, []);
  const [treeExpansion, setTreeExpansion] = useState(restored.treeExpansion);
  const [editHistory, setEditHistory] = useState({
    canUndo: false, canRedo: false, undoLabel: null as string | null, redoLabel: null as string | null,
  });
  // Connected volumes. Asked for, never polled: a 1 Hz scan of every mount
  // point is exactly the kind of idle work the budgets forbid.
  const [devices, setDevices] = useState<readonly Device[]>([]);
  // Track, playlist, and device-edit writes can overlap. One request
  // finishing (or being refused) must not re-enable controls for another.
  const [pendingDeviceWrites, setPendingDeviceWrites] = useState(0);
  const syncing = pendingDeviceWrites > 0;
  const [directMigration, setDirectMigration] = useState<{ device: Device; inspection: CatalogInspection; resolve: (catalogRevision: string | null) => void } | null>(null);
  const reviewingDirectExport = useRef(false);
  const [ejectingDeviceId, setEjectingDeviceId] = useState<string | null>(null);
  const ejectingDeviceRef = useRef(false);
  // Closed by default, which is what browseSetting.xml records for the user's
  // own rekordbox (`ListInfo open="0"`).
  const [infoOpen, setInfoOpen] = useState(restored.infoOpen);
  // The My Tag window takes the information window's place: opening one
  // closes the other, as rekordbox's icon column does [OBS 7.2.14, #539].
  const [myTagOpen, setMyTagOpen] = useState(restored.myTagOpen);
  // Closed unless it was open at exit; browseSetting.xml records
  // `SubBrowse open="0"` for a first run.
  const [subOpen, setSubOpen] = useState(restored.subOpen);
  // The sub-browser's width and its tree's, as last dragged. Clamped to the
  // window by the panel itself, so these are what was asked for.
  const [subWidth, setSubWidth] = useState(restored.subWidth);
  const [subTreeWidth, setSubTreeWidth] = useState(restored.subTreeWidth);
  const [subLayout, setSubLayout] = useState(restored.subLayout);
  const [subHeight, setSubHeight] = useState(restored.subHeight);
  const subBelow = subLayout === "below";
  // The Playlist Palette: its slots hold playlist ids only, kept in the session.
  const [paletteOpen, setPaletteOpen] = useState(restored.paletteOpen);
  const [palette, setPalette] = useState(restored.palette);
  // What the palette's row takes off the browser's height.
  const [bodyHeight, setBodyHeight] = useState(0);
  const paletteRoom = paletteBounds(bodyHeight - PALETTE_ROW_HEIGHT - (subOpen && subBelow ? subHeightBounds(0).min : 0));
  const paletteListHeight = bodyHeight <= 0 ? palette.listHeight : clampWidth(palette.listHeight, paletteRoom);
  const paletteHeight = !paletteOpen ? 0 : palette.lists ? PALETTE_ROW_HEIGHT + paletteListHeight : PALETTE_ROW_HEIGHT;
  const resizePaletteLists = useCallback((height: number) => setPalette((p) => resizeLists(p, height)), []);
  const spanRows = paletteOpen || (subOpen && subBelow);
  const assignPalette = useCallback((slot: number, id: string) => setPalette((p) => assignSlot(p, slot, id)), []);
  const clearPalette = useCallback((slot: number) => setPalette((p) => clearSlot(p, slot)), []);
  const sortPalette = useCallback((slot: number, sort: PaletteSort) => setPalette((p) => sortSlot(p, slot, sort)), []);
  const reversePalette = useCallback((slot: number) => setPalette((p) => reverseSlot(p, slot)), []);
  const switchPaletteBank = useCallback((bank: PaletteBank) => setPalette((p) => setBank(p, bank)), []);
  const togglePaletteLists = useCallback(() => setPalette(toggleLists), []);
  // Choosing the below-main orientation also shows the sub-browser, as a
  // toggle for a panel that is not there would otherwise do nothing visible.
  const toggleSubBelow = useCallback(() => {
    if (!subOpen) { setSubLayout("below"); setSubOpen(true); return; }
    setSubLayout((layout) => (layout === "below" ? "side" : "below"));
  }, [subOpen]);
  // The Information panel's width once dragged; null leaves it at its measured default.
  const [infoWidth, setInfoWidth] = useState<number | null>(restored.infoWidth);
  const [myTagWidth, setMyTagWidth] = useState<number | null>(restored.myTagWidth);
  // The Track Filter bar. Its open state is kept across runs, its picks are
  // not: a library that comes back already narrowed reads as a broken one.
  const [filterOpen, setFilterOpen] = useState(restored.filterOpen);
  const [filterState, setFilterState] = useState<FilterState>(EMPTY_FILTER);
  const [filterValues, setFilterValues] = useState<FilterValues | null>(null);
  // Why the library is not there, when it is not. Shown instead of "Loading…",
  // which is a lie once the load has failed.
  const [loadError, setLoadError] = useState<string | null>(null);
  // What to ask when there is no library to load: none anywhere, or one
  // configured on a drive that is not connected.
  const [missingLibrary, setMissingLibrary] = useState<LibraryQuestion | null>(null);
  // macOS's permissions, asked for before LINK or a library question needs one.
  const permissions = usePermissions();
  /** File › Display All Missing Files: the Missing File Manager is open. */
  /** File › Display All Duplicated Files: the Duplicated File Manager is open. */
  const [duplicatesOpen, setDuplicatesOpen] = useState(false);
  const { open: missingFilesOpen, show: showMissingFiles, close: closeMissingFiles, ready: missingFilesReady } = useMissingFilesManager(prepareMissingFiles);
  const [summary, setSummary] = useState<LibrarySummary | null>(null);
  // Do not write the empty bootstrap selection over the session while the
  // backend is still restoring the node that was open at exit. WebKit gets
  // to the effect before the mock backend answers, which exposed the same
  // race a slower real library can hit.
  const [sessionReady, setSessionReady] = useState(false);
  const [version, setVersion] = useState<string | null>(null);
  // Seed the selected node along with the cached tree. Besides avoiding an
  // unnecessary blank title, this keeps the restored view coherent until the
  // backend replaces both with current data.
  const [selectedNode, setSelectedNode] = useState<TreeNode | null>(() =>
    restored.tree.find((node) => node.id === restored.selectedNodeId) ?? null,
  );
  // One piece of state, not two: updating `descending` from inside a `setSort`
  // updater made the toggle a side effect, and StrictMode's double invocation
  // cancelled it out.
  // Opens in the view's own order: a playlist's is the order somebody put it
  // in, and the collection has no more meaningful default.
  const [sortState, setSortState] = useState<SortState>(restored.sort);
  const [subSummarySort, setSubSummarySort] = useState(restored.subSummarySort ?? null);
  const [selectedCount, setSelectedCount] = useState(0);
  const [listTotals, setListTotals] = useState<ListTotals | undefined>(undefined);
  // Whether the tracks were picked in the list now open; see `TrackTable`.
  const [barShowsSelection, setBarShowsSelection] = useState(false);
  const changeSelectedCount = useCallback((count: number, picked: boolean) => {
    setSelectedCount(count);
    setBarShowsSelection(picked);
  }, []);
  // The rows behind the selection, so they can be queued for analysis.
  const [selectedTracks, setSelectedTracks] = useState<{ id: string; title: string }[]>([]);
  // The row the player is showing. Set by the browser as the selection moves,
  // so the player reflects what is highlighted rather than nothing. It starts
  // empty on every run: a track restored from the last session would be loaded
  // before the library is read, which fails, and the deck would open on an
  // error over something nobody asked to hear.
  const [playerTrack, setPlayerTrack] = useState<RowDto | null>(null);
  // Deck B, which only exists in the two-player layouts. Loaded by dropping a
  // track on it: the browser's selection drives deck A alone, or picking
  // through a playlist would keep replacing whatever B was cued to.
  const [playerTrackB, setPlayerTrackB] = useState<RowDto | null>(null);
  const [loadIntents, setLoadIntents] = useState({ a: 0, b: 0 });
  // The one row the browser has selected, so an empty deck can be clicked to
  // take it. Selecting still loads nothing by itself.
  const [selectedRow, setSelectedRow] = useState<RowDto | null>(null);
  // The track ids the information panel follows: the selection of whichever
  // browser list changed last, in the order that list reports it. More than
  // one is a multiple selection, which the panel edits as a whole.
  const [[infoSelection, infoColorOwner], setInfoSelection] = useState<readonly [readonly string[], ColorOwner | null | undefined]>([[], undefined]);
  // Where each deck's transport is drawn in the two-deck layouts. State rather
  // than a ref, because the players have to re-render once the slots exist.
  const [transportA, setTransportA] = useState<HTMLDivElement | null>(null);
  const [transportB, setTransportB] = useState<HTMLDivElement | null>(null);
  /**
   * DUAL CONTROL: one zoom and one beat-jump size for both decks.
   *
   * Off, each deck keeps its own; on, the shell holds them and hands the same
   * value to both, so a wheel over one waveform moves the other with it.
   */
  /**
   * Which deck the other syncs to, and each deck's BEAT SYNC.
   *
   * Two-deck selection follows playback and On Air eligibility. BEAT SYNC
   * is each deck's own toggle, including the master's. A lit deck follows
   * only while the other deck is master.
   */
  const [sync, setSync] = useState<SyncState>(INITIAL_SYNC);
  const syncMaster = sync.master;
  const setSyncMaster = useCallback((deck: DeckId) => setSync((s) => pressMaster(s, deck)), []);
  const toggleSync = useMemo(
    () => ({
      a: () => setSync((s) => toggleBeatSync(s, "a")),
      b: () => setSync((s) => toggleBeatSync(s, "b")),
    }),
    [],
  );
  const startedPlayingA = useCallback(() => setSync((s) => deckStartedPlaying(s, "a")), []);
  const [masterPlaybackA, setMasterPlaybackA] = useState<MasterPlayback | null>(null);
  const [masterPlaybackB, setMasterPlaybackB] = useState<MasterPlayback | null>(null);
  const [trimMuted, setTrimMuted] = useState({ a: false, b: false });
  const reportTrimMute = useCallback((deck: DeckId, muted: boolean) => {
    setTrimMuted(current => current[deck] === muted ? current : { ...current, [deck]: muted });
  }, []);
  const [offAir, setOffAir] = useState<DeckId | null>(null);
  /**
   * What each deck is playing at — its file's BPM times its tempo — so the
   * synced deck can be handed the master's and re-match when it moves.
   */
  const [playingBpm, setPlayingBpm] = useState<Record<DeckId, number | null>>({ a: null, b: null });
  const reportPlayingBpm = useMemo(
    () => ({
      a: (bpm: number | null) => setPlayingBpm((p) => (p.a === bpm ? p : { ...p, a: bpm })),
      b: (bpm: number | null) => setPlayingBpm((p) => (p.b === bpm ? p : { ...p, b: bpm })),
    }),
    [],
  );
  const leaderBpmX100 = syncMaster === null ? null : playingBpm[syncMaster];
  /** Each deck's key shift in semitones, so the Traffic Light reads the key the deck sounds in. */
  const [keyShift, setKeyShift] = useState<Record<DeckId, number>>({ a: 0, b: 0 });
  const reportKeyShift = useMemo(
    () => ({
      a: (semitones: number) => setKeyShift((k) => (k.a === semitones ? k : { ...k, a: semitones })),
      b: (semitones: number) => setKeyShift((k) => (k.b === semitones ? k : { ...k, b: semitones })),
    }),
    [],
  );
  /**
   * How each deck reads the other for sync.
   *
   * Getters rather than state: a deck's position moves every frame and sync
   * reads it once, when the button goes down. Holding it as state would
   * re-render the shell sixty times a second for a number nobody is looking
   * at.
   */
  const syncA = useRef<() => SyncDeck | null>(() => null);
  const syncB = useRef<() => SyncDeck | null>(() => null);
  const publishSync = useMemo(
    () => ({
      a: (get: () => SyncDeck | null) => {
        syncA.current = get;
      },
      b: (get: () => SyncDeck | null) => {
        syncB.current = get;
      },
    }),
    [],
  );
  const peerSync = useMemo(
    () => ({ a: () => syncB.current(), b: () => syncA.current() }),
    [],
  );
  /**
   * A grid shift on one deck, handed to the other: a deck synced to the
   * shifted one moves with it. Each deck decides by its own BEAT SYNC
   * whether it moves.
   */
  const followA = useRef<(ms: number) => void>(() => {});
  const followB = useRef<(ms: number) => void>(() => {});
  const publishGridFollow = useMemo(
    () => ({
      a: (follow: (ms: number) => void) => {
        followA.current = follow;
      },
      b: (follow: (ms: number) => void) => {
        followB.current = follow;
      },
    }),
    [],
  );
  const gridNudged = useMemo(
    () => ({ a: (ms: number) => followB.current(ms), b: (ms: number) => followA.current(ms) }),
    [],
  );
  /**
   * The zoom cluster the two-deck layout shares, registered the same way:
   * one + RST − over the line where the two details meet, and a press
   * zooms both decks. The wheel over either detail is the same press, as
   * rekordbox's is (#602). DUAL CONTROL off, each deck still holds its own
   * zoom, and a step moves each from where it is; RST brings both back to
   * the default.
   */
  const zoomA = useRef<(by: number) => void>(() => {});
  const zoomB = useRef<(by: number) => void>(() => {});
  const publishZoom = useMemo(
    () => ({
      a: (zoom: (by: number) => void) => {
        zoomA.current = zoom;
      },
      b: (zoom: (by: number) => void) => {
        zoomB.current = zoom;
      },
    }),
    [],
  );
  const zoomBoth = useCallback((by: number) => {
    zoomA.current(by);
    zoomB.current(by);
  }, []);
  // Remembered across runs: a DUAL CONTROL left on comes back on.
  const [dual, setDual] = useState(restored.dualControl);
  const [waveformZoom, setWaveformZoom] = useState(restored.waveformZoom);
  const setZoomA = useCallback((bars: number) => {
    setWaveformZoom((zoom) => zoom.a === bars ? zoom : { ...zoom, a: bars });
  }, []);
  const setZoomB = useCallback((bars: number) => {
    setWaveformZoom((zoom) => zoom.b === bars ? zoom : { ...zoom, b: bars });
  }, []);
  const [dualBars, setDualBars] = useState(restored.waveformZoom.a);
  const setLinkedZoom = useCallback((bars: number) => {
    setDualBars(bars);
    setWaveformZoom({ a: bars, b: bars });
  }, []);
  // RST: both decks back to the default zoom, linked or not (#602).
  const resetZoom = useCallback(() => setLinkedZoom(DETAIL_BARS), [setLinkedZoom]);
  // Remembered across runs the same way: each deck's beat-jump size. Linked,
  // both decks read deck A's and a pick is written to both, so what is shown
  // is always what is stored and comes back the same after a restart.
  const [jumpSize, setJumpSize] = useState(restored.jumpSize);
  const setJumpA = useCallback((id: string) => {
    setJumpSize((size) => size.a === id ? size : { ...size, a: id });
  }, []);
  const setJumpB = useCallback((id: string) => {
    setJumpSize((size) => size.b === id ? size : { ...size, b: id });
  }, []);
  const setLinkedJump = useCallback((id: string) => {
    setJumpSize({ a: id, b: id });
  }, []);
  const [query, setQuery] = useState("");
  const [searchField, setSearchField] = useState<TrackSearchField>("all");
  // The tree's width, dragged by the splitter. Held here because the grid that
  // sizes both panes lives here.
  const [treeWidth, setTreeWidth] = useState(restored.treeWidth);
  const bodyRef = useRef<HTMLDivElement>(null);
  const dragFrom = useRef<{ x: number; width: number } | null>(null);
  const [bodyWidth, setBodyWidth] = useState(0);
  const searchRef = useRef<HTMLInputElement | null>(null);
  const clock = useClock();
  // The table's layout follows the kind of thing being browsed, as
  // browseSetting.xml does, rather than each individual playlist.
  const columnContext: ColumnContext = columnContextFor(selectedNode?.kind);
  /**
   * The artwork display pattern, the two buttons beside MASTER. The main
   * browser and the sub-browser each have their own pair and their own mode
   * (rekordbox's `ListViewer` holds an `ArtworkStatus` each), and both keep
   * the last one chosen under one name, `ArtworkStatus-TrackList`, which both
   * start from [OBS static, rekordbox 7.2.19: `SubTrackListHeader` makes both
   * buttons and its `getHeaderType` is 0, the main list's].
   */
  const [artworkMode, chooseArtworkMode] = useState<ArtworkMode>(restored.artworkMode);
  const [subArtworkMode, chooseSubArtworkMode] = useState<ArtworkMode>(restored.artworkMode);
  const [savedArtworkMode, setSavedArtworkMode] = useState<ArtworkMode>(restored.artworkMode);
  const setArtworkMode = useCallback((mode: ArtworkMode) => {
    chooseArtworkMode(mode);
    setSavedArtworkMode(mode);
  }, []);
  const setSubArtworkMode = useCallback((mode: ArtworkMode) => {
    chooseSubArtworkMode(mode);
    setSavedArtworkMode(mode);
  }, []);
  // Each mode has its own columns, as rekordbox keeps a `-FullArtwork`
  // layout beside each table's.
  const cols = useColumns(columnContext, artworkMode);
  // The Preferences window, and the pane it opens on: the missing-file
  // manager lives under Advanced, so the File menu opens it there. In the
  // shell it is a window of its own; in a browser, which has no windows to
  // open, it is drawn over this one.
  const [settingsOpen, setSettingsOpen] = useState<PreferencesTarget | null>(null);
  const openPreferences = useCallback((pane: PreferencesTarget) => {
    void getBackend().then(async (backend) => {
      const opened = await backend.openPreferences(pane).catch(() => false);
      if (!opened) setSettingsOpen(pane);
    });
  }, []);
  // The Sync Manager, the same way: a window of its own in the shell, and
  // drawn over this one in a browser.
  const [syncOpen, setSyncOpen] = useState(false);
  const openSyncManager = useCallback(() => {
    void getBackend().then(async (backend) => {
      const opened = await backend.openSyncWindow().catch(() => false);
      if (!opened) setSyncOpen(true);
    });
  }, []);
  const { reportOpen, openReport, closeReport } = useReportWindow();
  // The Log window, the same way again: clicking the status bar's message
  // opens it, or brings the open one to the front.
  const [logOpen, setLogOpen] = useState(false);
  const openLogWindow = useCallback(() => {
    void getBackend().then(backend => backend.openLogWindow()).then(opened => { if (!opened) setLogOpen(true); })
      .catch(() => setLogOpen(true));
  }, []);
  const openSupport = useCallback(() => {
    void getBackend().then(backend => backend.openUrl("https://www.paypal.com/donate/?hosted_button_id=H6GGU8PHP8CJE")).catch(() => {});
  }, []);
  const { view: viewPrefs, advanced: advancedPrefs, analysis: analysisPrefs, rekordbox: rekordboxPrefs } = prefs.preferences;
  // Every write path reads this one flag: rekordbox holding the database,
  // or Library Protection in Preferences, refuse the same way.
  const backupJob = useBackupProgress();
  const exportJobs = useExportProgress();
  const exportBatch = [...exportJobs.values()];
  const exportRunning = exportBatch.some(isExportActive);
  const readOnly = (summary?.readOnly ?? false) || advancedPrefs.protectLibrary;
  const canDropCollectionFiles = sessionReady && !readOnly;
  useEffect(() => {
    let live = true;
    let timer: ReturnType<typeof setTimeout>;
    const refresh = async () => {
      try {
        const backend = await getBackend();
        if (!live) return;
        const info = await backend.librarySummary();
        if (live) {
          setSummary((current) => current && current.readOnly !== info.readOnly
            ? { ...current, readOnly: info.readOnly }
            : current);
        }
      } catch {
        // Keep the last known lock state if the library is temporarily unavailable.
      } finally {
        if (live) timer = setTimeout(() => void refresh(), 2000);
      }
    };
    timer = setTimeout(() => void refresh(), 2000);
    return () => {
      live = false;
      clearTimeout(timer);
    };
  }, []);

  useEffect(() => {
    let stop: (() => void) | undefined;
    let live = true;
    void (async () => {
      const backend = await getBackend();
      if (!live) return;
      stop = backend.onEditHistory((history) => {
        setEditHistory(history);
        setLibraryEditHistory(history.undoLabel, history.redoLabel);
      });
    })();
    return () => {
      live = false;
      stop?.();
      setLibraryEditHistory(null, null);
    };
  }, []);
  // Checks on its own a while after launch when Preferences says so; the
  // menu and Preferences ask by hand.
  const updater = useUpdater(advancedPrefs.checkUpdates, advancedPrefs.updateFrequency, advancedPrefs.updateChannel);
  const checkForUpdates = updater.check;
  const openWhatsNew = useCallback(() => {
    const url = releaseNotesUrl(updater.state.phase === "ready" ? updater.state.ready.version : null);
    void getBackend()
      .then((backend) => backend.openUrl(url))
      .catch(() => {});
  }, [updater.state]);
  const [updateNoticeVisible, setUpdateNoticeVisible] = useState(false);
  useEffect(() => {
    setUpdateNoticeVisible(updater.state.phase === "ready");
  }, [updater.state.phase]);
  const updateNotice = updater.state.phase === "ready" && updateNoticeVisible ? updater.state : null;
  // DJ System in Preferences is what a stick with no settings of its own
  // gets on export; the same shape goes with every export call.
  const stickDefaults = prefs.preferences.djSystem;
  const deleteUnlistedMusic = prefs.preferences.usbExport.deleteUnlistedMusic;
  const xdjR1Support = prefs.preferences.usbExport.xdjR1Support;
  const compatibilityFormat = prefs.preferences.usbExport.maximumCompatibility ? prefs.preferences.usbExport.conversionFormat : undefined;
  /** How much of the window the deck takes, kept across restarts. */
  const [layout, setLayout] = useState<PlayerLayout>(restored.layout);
  /**
   * The Traffic Light: which deck's key the browser lights rows against —
   * the MASTER menu above the track list. The key itself is that deck's
   * loaded track's, so it follows the master when the master moves.
   */
  const [trafficLight, setTrafficLight] = useState<TrafficLightSource>(restored.trafficLight);
  const activeTrafficLight = trafficLight === "b" && deckCount(layout) < 2 ? "a" : trafficLight;
  const trafficDeck: DeckId = deckCount(layout) < 2 ? "a" : activeTrafficLight === "master" ? (syncMaster ?? "a") : activeTrafficLight;
  /*
   * A new track on the master deck, or none, hands MASTER to the other deck
   * when that one holds a track, as rekordbox does: the deck that was
   * following keeps the tempo it was playing at, rather than jumping to the
   * new track's BPM [OBS rekordbox 7 Export, chris-win11, parity/issue-128;
   * manual p.168 "When changing or unloading a track on the deck of the sync
   * master the sync master is switched to the other deck"]. Its BEAT SYNC is
   * left as it was, so it follows again if MASTER comes back.
   */
  const masterTrackId = (syncMaster === "b" ? playerTrackB : playerTrack)?.id ?? null;
  const otherTrackId = (syncMaster === "b" ? playerTrack : playerTrackB)?.id ?? null;
  const twoDecks = deckCount(layout) >= 2;
  const masterHeld = useRef({ deck: syncMaster, track: masterTrackId });
  useEffect(() => {
    const held = masterHeld.current;
    masterHeld.current = { deck: syncMaster, track: masterTrackId };
    if (syncMaster === null || held.deck !== syncMaster || held.track === null || held.track === masterTrackId) return;
    if (!twoDecks || otherTrackId === null) return;
    setSyncMaster(syncMaster === "a" ? "b" : "a");
  }, [syncMaster, masterTrackId, otherTrackId, twoDecks, setSyncMaster]);
  const trafficTrack = trafficDeck === "b" ? playerTrackB : playerTrack;
  const trafficKey = trafficTrack ? transposeKey(trafficTrack.key, keyShift[trafficDeck]) : null;
  const master = useMasterControls();
  const outputOnAir = masterOutputOnAir(master.level);
  useEffect(() => {
    if (!twoDecks) return;
    setSync(state => selectSyncMaster(state, { a: masterPlaybackA, b: masterPlaybackB }, {
      a: outputOnAir && !trimMuted.a && offAir !== "a",
      b: outputOnAir && !trimMuted.b && offAir !== "b",
    }));
  }, [twoDecks, masterPlaybackA, masterPlaybackB, offAir, outputOnAir, trimMuted]);
  // Read at start so the remembered setting reaches the engine before the
  // first thing plays, not when Settings is next opened.
  const limiter = useLimiter();

  // Preferences › Audio, handed to the engine: the rate and buffer the
  // device is opened with, and the metronome's click. On start and on every
  // change, from this window or the Preferences window's storage event.
  const audioPrefs = prefs.preferences.audio;
  useAudioOutput(audioPrefs.outputDevice);
  useEffect(() => {
    void (async () => {
      const backend = await getBackend();
      try {
        await backend.setAudioConfig(audioPrefs.sampleRate, audioPrefs.bufferSize);
        await backend.setMetronome(audioPrefs.metronomeSound, audioPrefs.metronomeVolume);
      } catch (e) {
        console.warn("the audio settings did not reach the engine", e);
      }
    })();
  }, [audioPrefs]);
  useEffect(() => {
    let live = true;
    void getBackend()
      .then((backend) => backend.appVersion())
      .then((found) => {
        if (live) setVersion(found);
      })
      .catch(() => {
        // A build with no shell behind it has no version; the strip just
        // shows the name.
      });
    return () => {
      live = false;
    };
  }, []);
  // Long library operations wait their turn here, shown in the status bar.
  const jobError = useRef<(job: JobView, error: unknown) => void>(() => undefined);
  const [jobs] = useState(() => new JobQueue((job, error) => jobError.current(job, error)));
  const jobList = useSyncExternalStore(jobs.subscribe, jobs.getSnapshot);
  // An analysed track's BPM, key and waveform change: its row is drawn from
  // the answer at once, and the library is re-read once the run is over so
  // every view holds what was written. A running job that moves files (Auto
  // Relocate) holds the run: the status bar says it is queued, and no track
  // is read from where its file used to be (#286).
  const analysisHeld = jobList.some((job) => job.holdsAnalysis && job.state !== "queued");
  const analysis = useAnalysis(
    useCallback((id: string, result: AnalysisResult) => {
      const found = {
        analysed: result.analysed ?? 1,
        bpmX100: result.bpmX100,
        key: result.key,
        durationSec: result.durationSec,
      };
      setPendingEdits((edits) => new Map(edits).set(id, found));
      // A deck holds the row it was loaded with: one holding this track
      // takes the answer too, so it keeps the waveform it was drawing and
      // gains the tempo and key.
      const update = (row: RowDto | null) => (row?.id === id ? { ...row, ...found } : row);
      setPlayerTrack(update);
      setPlayerTrackB(update);
    }, []),
    useCallback(() => {
      void getBackend().then((backend) => backend.reloadLibrary());
    }, []),
    prefs.preferences,
    analysisHeld,
  );
  // What is in flight out of the browser: a playlist takes the ids, a deck
  // takes the one row under the hand.
  const [draggedTracks, setDraggedTracks] = useState<TrackDrag | null>(null);
  const receiveTrackDrag = useCallback((drag: TrackDrag | null, expected?: TrackDrag) => {
    setDraggedTracks(current => drag === null && current !== expected ? current : drag);
  }, []);
  /**
   * The last thing the app has to say, and whether it went wrong.
   *
   * One channel, two colours: "Added 3 tracks" and "rekordbox is running, so
   * the library is open read-only" arrive the same way and are not the same
   * kind of news.
   */
  const [note, setNote] = useState<{ text: string; failed: boolean; busy?: boolean; persistent?: boolean } | null>(null);
  const [playerError, setPlayerError] = useState<string | null>(null);
  const report = useCallback((text: string) => setNote({ text, failed: false }), []);
  const refuse = useCallback((text: string) => setNote({ text, failed: true }), []);
  const linkColorPreference = useRef(Promise.resolve());
  useEffect(() => {
    let current = true;
    linkColorPreference.current = linkColorPreference.current.then(async () => {
      const backend = await getBackend();
      if (current) await backend.setResetLinkColorsOnExit(viewPrefs.resetLinkColorsOnExit);
    }).catch((error: unknown) => {
      if (current) refuse(errorMessage(error));
    });
    return () => { current = false; };
  }, [viewPrefs.resetLinkColorsOnExit, refuse]);
  const changeLayout = useCallback((next: PlayerLayout) => {
    if (hidesSecondDeck(layout, next)) {
      // Pausing in the engine retains deck B's track and position while its
      // view is hidden. See docs/reference/layout-hidden-decks.md.
      void getBackend().then(backend => backend.deckPause("b")).catch(error => refuse(errorMessage(error)));
    }
    setLayout(next);
  }, [layout, refuse]);
  const deviceLibraryError = useEventCallback((text: string) => refuse(t(text)));
  const deviceLibraries = useDeviceLibraries(devices, deviceLibraryError);
  const stopJob = useCallback((id: number) => jobs.stop(id), [jobs]);
  jobError.current = (job, error) => refuse(error instanceof Error ? error.message : `${job.label} failed.`);
  // A waveform click whose track could not be previewed says why.
  useEffect(() => onPreviewError(refuse), [refuse]);
  // Choosing another playlist in the tree stops the preview, as rekordbox's
  // `BrowseListViewer::currentBrowseChanged` does when the tree's selected
  // item changed. The row with its stop button is gone with the old list,
  // and a preview left playing had nothing left to stop it (#242).
  const previewedNode = useRef(selectedNode?.id ?? null);
  useEffect(() => {
    const id = selectedNode?.id ?? null;
    if (id === previewedNode.current) return;
    previewedNode.current = id;
    void stopPreview();
  }, [selectedNode?.id]);
  const openLog = useCallback(() => {
    void getBackend()
      .then((backend) => backend.openLog())
      .catch((error) => refuse(error instanceof Error ? error.message : String(error)));
  }, [refuse]);
  useEffect(() => {
    setNote((current) => {
      if (!current?.failed) return current;
      if (summary?.readOnly === false && current.text === refusal(false)) return null;
      if (!advancedPrefs.protectLibrary && current.text === refusal(true)) return null;
      return current;
    });
  }, [summary?.readOnly, advancedPrefs.protectLibrary]);
  const explainEditLock = useCallback(() => {
    refuse(refusal(advancedPrefs.protectLibrary));
  }, [refuse, advancedPrefs.protectLibrary]);
  // Bumped whenever the library changes underneath us, which drops cached
  // pages. Without it an edit's effect never reached the table.
  const [libraryGeneration, setLibraryGeneration] = useState(0);
  const observeLibraryGeneration = useCallback((generation: number) => {
    // A command reply can arrive before its event, or before Tauri finishes
    // attaching the event listener. Both carry the same backend counter.
    // Compare it as a wrapping u32 so a late event cannot move the view back.
    setLibraryGeneration(current =>
      current === 0 || ((generation - current) >>> 0) < 0x80000000 ? generation : current);
  }, []);
  // Tag List edits keep the generation, so the filter bar over the Tag List
  // follows this instead.
  const [tagListRevision, setTagListRevision] = useState(0);
  // Edits shown at once, dropped when the backend's reload lands. A write
  // makes the backend re-read the library — 243 ms on the real collection —
  // and waiting for that before a star fills in feels broken.
  const [pendingEdits, setPendingEdits] = useState<Map<string, Partial<RowDto>>>(
    () => new Map(),
  );
  // Read once: the platform cannot change while the window is open, and
  // deciding it per key press would run a regex on every stroke.
  const platform = useMemo(detectPlatform, []);

  useEffect(() => {
    let cancelled = false;
    let stopReady: ReturnType<Backend["onLibraryReady"]> | undefined;
    let stopProblem: ReturnType<Backend["onLibraryProblem"]> | undefined;
    let stopWaveforms: (() => void) | undefined;
    let revision = 0;
    let latestNativeRevision = 0;
    let loadedRevision: number | undefined;
    let pendingSnapshot: { revision: number; result: Promise<boolean> } | undefined;

    /** One attempt at the first load. False means the library is not up yet. */
    const readSnapshot = async (backend: Backend, current: number) => {
      try {
        // Devices are deliberately not in here. A stick that cannot be read
        // must not stop the collection from appearing, and it used to: this
        // was one `Promise.all`, so any of the three failing left the window
        // on "Loading…" with nothing said.
        const epoch = libraryReadyEpoch.current;
        const [{ nodes, context }, info] = await Promise.all([
          backend.playlistTreeSnapshot(),
          backend.librarySummary(),
        ]);
        if (cancelled || current !== revision) return true;
        loadedRevision = current;
        setPlaylistTree({ nodes: withSources(nodes), context, epoch });
        setSummary(info);
        setLoadError(null);
        setMissingLibrary(null);
        // The playlist that was open at exit, when it is still there — it can
        // have been deleted between runs, so this is a lookup, not a promise.
        const remembered = nodes.find((n) => n.id === restored.selectedNodeId);
        setSelectedNode(remembered ?? nodes.find((n) => n.kind === "playlist") ?? nodes[0] ?? null);
        setSessionReady(true);
        void backend
          .listDevices()
          .then((volumes) => {
            if (!cancelled) setDevices(volumes);
          })
          .catch(() => {
            // Nothing to say: no devices is the normal case.
          });
        return true;
      } catch {
        // The usual reason is that the backend is still reading the library,
        // which the ready event below will tell us about.
        return false;
      }
    };

    const attempt = (backend: Backend) => {
      const current = revision;
      if (pendingSnapshot?.revision === current) return pendingSnapshot.result;
      const result = readSnapshot(backend, current);
      pendingSnapshot = { revision: current, result };
      void result.then(() => {
        if (pendingSnapshot?.result === result) pendingSnapshot = undefined;
      });
      return result;
    };

    void (async () => {
      const backend = await getBackend();
      if (cancelled) return;
      stopWaveforms = watchDetailWaveforms(backend);
      stopReady = backend.onLibraryReady(() => {
        revision += 1;
        latestNativeRevision = revision;
        libraryReadyEpoch.current++;
        void attempt(backend);
      });
      const applyProblem = (problem: LibraryProblem | null, nativeEvent = false) => {
        if (cancelled || problem === null) return;
        revision += 1;
        if (nativeEvent) latestNativeRevision = revision;
        libraryReadyEpoch.current++;
        if (problem.kind === "failed") {
          // A library that is there and would not open is reported, not asked about.
          setMissingLibrary(null);
          setLoadError(problem.message);
        } else {
          setMissingLibrary(problem);
        }
      };
      stopProblem = backend.onLibraryProblem((problem) => applyProblem(problem, true));
      const registered = stopReady.ready || stopProblem.ready
        ? Promise.allSettled([stopReady.ready, stopProblem.ready])
        : undefined;
      const readCurrentState = async () => {
        const current = revision;
        if (!(await attempt(backend)) && current === revision) {
          const problem = await backend.libraryProblem().catch(() => null);
          // A ready/problem event outranks an older startup snapshot.
          if (current === revision) applyProblem(problem);
        }
      };
      // Load an already readable library without waiting on the transport.
      const initialRevision = revision;
      const initialRead = readCurrentState();
      if (registered === undefined) {
        await initialRead;
        return;
      }
      await registered;
      const registeredNativeRevision = latestNativeRevision;
      if (revision === initialRevision) await initialRead;
      // An event delivered after registration outranks recovery. The initial
      // read's own problem snapshot can be stale if a ready event was missed.
      if (!cancelled && registeredNativeRevision === latestNativeRevision && loadedRevision !== revision) {
        await readCurrentState();
      }
    })();

    return () => {
      cancelled = true;
      stopReady?.();
      stopProblem?.();
      stopWaveforms?.();
    };
    // `restored` is read once and never changes, but the rule cannot know that
    // and the id is genuinely read here.
  }, [restored.selectedNodeId]);

  // LINK, for the status bar: on or off and how many players are on it.
  // Read once and then by event, so the strip follows Preferences' switch
  // without owning it.
  const [link, setLink] = useState<LinkStatus | null>(null);
  const [linkPeers, setLinkPeers] = useState<LinkPeerSeen[]>([]);
  const [linkBusy, setLinkBusy] = useState(false);
  useEffect(() => {
    let live = true;
    const stops: Array<() => void> = [];
    void (async () => {
      const backend = await getBackend();
      if (!live) return;
      stops.push(backend.onLinkStatus((status) => live && setLink(status)));
      stops.push(backend.onLinkPeers((peers) => live && setLinkPeers(peers)));
      const [status, peers] = await Promise.all([backend.linkStatus(), backend.linkPeers()]);
      if (live) {
        setLink(status);
        setLinkPeers(peers);
      }
      // Re-check why LINK is off when the window regains focus: quitting
      // rekordbox frees the ports, and the "unavailable" warning should clear
      // without a restart rather than lingering after the reason is gone.
      const refresh = () => {
        void backend.linkStatus().then((s) => live && setLink(s));
      };
      window.addEventListener("focus", refresh);
      stops.push(() => window.removeEventListener("focus", refresh));
    })();
    return () => {
      live = false;
      stops.forEach((stop) => stop());
    };
  }, []);

  // On the interface chosen under DJ System, or the one the players are
  // reached through when none is.
  const linkInterface = stickDefaults.linkInterface;
  /** Turns LINK on or off and shows what came of it; the status says why not. */
  const setLinkOn = useCallback(async (on: boolean): Promise<LinkStatus> => {
    setLinkBusy(true);
    const backend = await getBackend();
    try {
      const status = on ? await backend.startLinkExport(
        linkInterface ?? undefined,
        {
          waveformColor: stickDefaults.waveformColor,
          waveformPosition: stickDefaults.waveformPosition,
          overviewWaveform: stickDefaults.overviewWaveform,
          keyDisplay: stickDefaults.keyDisplay,
        },
        stickDefaults.linkKeySort,
        stickDefaults.exportName ?? undefined,
      ) : await backend.stopLinkExport();
      setLink(status);
      return status;
    } finally {
      setLinkBusy(false);
    }
  }, [linkInterface, stickDefaults.exportName, stickDefaults.keyDisplay, stickDefaults.linkKeySort,
    stickDefaults.overviewWaveform, stickDefaults.waveformColor, stickDefaults.waveformPosition]);
  const toggleLink = useCallback(() => {
    void setLinkOn(!link?.on);
  }, [link?.on, setLinkOn]);
  const autoStartLink = useCallback(() => setLinkOn(true), [setLinkOn]);

  useAutoJoinLink(
    stickDefaults.autoJoinLink && permissions.settled,
    linkPeers,
    link,
    linkBusy,
    autoStartLink,
  );

  // The tempo-master controls: each returns LINK's fresh status.
  const setLinkMaster = useCallback((on: boolean) => {
    void (async () => setLink(await (await getBackend()).setLinkMaster(on)))();
  }, []);
  const nudgeLinkMaster = useCallback((deltaBpm: number) => {
    void (async () => setLink(await (await getBackend()).nudgeLinkMaster(deltaBpm)))();
  }, []);
  const takeLinkMasterTempo = useCallback(() => {
    void (async () => setLink(await (await getBackend()).takeLinkMasterTempo()))();
  }, []);

  // The master player's BPM for the filter's `MASTER PLAYER ±` list: the
  // track on whichever deck is MASTER. `[ASSUME]` the track's own BPM, not
  // the deck's tempo-adjusted one — the tempo lives in the player and the
  // capture cannot say which rekordbox uses.
  // What each deck holds, Deck 1 first, for Track › Locate track loaded on
  // deck; and All Tracks, where it looks for a track the open list lacks
  // (rekordbox selects Collection).
  const [loadedTracks, setLoadedTracks] = useLoadedTracks();
  const reportLoaded = useMemo(() => ({
    a: (id: LoadedTrack | null) => setLoadedTracks(ids => ids[0] === id ? ids : [id, ids[1] ?? null]),
    b: (id: LoadedTrack | null) => setLoadedTracks(ids => ids[1] === id ? ids : [ids[0] ?? null, id]),
  }), [setLoadedTracks]);
  const deckTrackIds = useMemo(() => [playerTrack?.id ?? null, playerTrackB?.id ?? null], [playerTrack?.id, playerTrackB?.id]);
  // With All Tracks hidden from the tree (View › Layout), the Playlists
  // heading lists the same collection.
  const openContainingPlaylist = useCallback((id: string | null) => {
    const node = id === null ? (viewPrefs.allTracks ? tree.find(item => item.kind === "allTracks") : undefined) ?? tree.find(item => item.kind === "collection")
      : tree.find(item => item.id === id && (item.kind === "playlist" || item.kind === "smartPlaylist"));
    if (!node) return false;
    setSelectedNode(node);
    return true;
  }, [tree, viewPrefs.allTracks]);
  const showCollection = useCallback(() => {
    const target = (viewPrefs.allTracks ? tree.find((item) => item.kind === "allTracks") : undefined)
      ?? tree.find((item) => item.kind === "collection");
    if (target) setSelectedNode(target);
  }, [tree, viewPrefs.allTracks]);
  const masterBpmX100 = (syncMaster === "b" ? playerTrackB : playerTrack)?.bpmX100 ?? null;
  // Related Tracks relate to the track on Player 1, as rekordbox's do.
  const relatedTo = playerTrack?.id ?? null;
  const spec: ViewSpec = useMemo(() => {
    const base = { ...specForNode(selectedNode, query, sortState, viewPrefs.keyDisplay, viewPrefs.keySort, relatedTo, deviceLibraries.revision), searchField };
    // Only while the bar is showing: hiding it puts the whole list back,
    // so a closed bar can never be silently narrowing the library.
    const filter = filterOpen ? toSpecFilter(filterState, masterBpmX100) : undefined;
    return filter ? { ...base, filter } : base;
  }, [selectedNode, sortState, query, searchField, filterOpen, filterState, masterBpmX100, viewPrefs.keyDisplay, viewPrefs.keySort, relatedTo, deviceLibraries.revision]);

  // What the bar's lists offer, from Rust, for the source and query alone.
  // Re-asked when either changes or the library does, and only while the bar
  // is open — a closed bar costs nothing.
  const tagListKey = selectedNode?.kind === "tagList" ? tagListRevision : 0;
  useEffect(() => {
    if (!filterOpen) return;
    let live = true;
    void (async () => {
      const backend = await getBackend();
      try {
        const values = await backend.filterValues({ ...specForNode(selectedNode, query, null, "classic", "alphabetical", relatedTo), searchField });
        if (live) setFilterValues(values);
      } catch {
        // The library is not up yet; the ready event re-runs this through
        // `libraryGeneration`.
      }
    })();
    return () => {
      live = false;
    };
  }, [filterOpen, selectedNode, query, searchField, libraryGeneration, relatedTo, tagListKey]);

  const handleSort = useCallback((column: SortColumn, summary = false) => {
    setSortState((s) => nextSort(s, column, summary));
  }, []);

  useEffect(() => {
    let stop: (() => void) | undefined;
    let stopTagList: (() => void) | undefined;
    let live = true;
    void (async () => {
      const backend = await getBackend();
      if (!live) return;
      stopTagList = backend.onTagListChanged(() => setTagListRevision((n) => n + 1));
      stop = backend.onLibraryChanged((generation) => {
        observeLibraryGeneration(generation);
        // The reload carries the edits, so the overlay has done its job.
        setPendingEdits(new Map());
        // The tree can change too — a playlist gained tracks, or one was
        // deleted — so it is re-read rather than assumed still right.
        void refreshPlaylistTree(backend);
      });
    })();
    return () => {
      live = false;
      stop?.();
      stopTagList?.();
    };
  }, [observeLibraryGeneration, refreshPlaylistTree]);

  const bounds = useCallback(
    () => ({ ...TREE_BOUNDS, available: bodyRef.current?.clientWidth ?? 0 }),
    [],
  );

  // What was dragged is what was asked for; what is drawn is what the window
  // allows, so a window that shrinks and grows again gives the width back.
  const subBeside = subOpen && !subBelow;
  const treeShown = fitTree(treeWidth, bodyWidth, sidePanels(bodyWidth, subBeside, myTagOpen ? "myTag" : infoOpen ? "info" : null, infoWidth, myTagWidth));
  const infoBoundsNow = infoBounds(bodyWidth, treeShown, subBeside);
  const infoShown = infoWidth === null || bodyWidth <= 0 ? null : fitInfo(infoWidth, infoBoundsNow);
  const myTagShown = myTagWidth === null || bodyWidth <= 0 ? null : fitInfo(myTagWidth, infoBoundsNow);

  // Re-clamp when the window changes: a width that fitted a wide window can
  // leave the track list with nothing in a narrow one.
  useEffect(() => {
    const body = bodyRef.current;
    if (!body || typeof ResizeObserver === "undefined") return;
    setBodyWidth(body.clientWidth);
    setBodyHeight(body.clientHeight);
    const observer = new ResizeObserver(() => {
      setBodyWidth(body.clientWidth);
      setBodyHeight(body.clientHeight);
      setTreeWidth((w) => clampWidth(w, bounds()));
    });
    observer.observe(body);
    return () => {
      observer.disconnect();
    };
  }, [bounds]);

  const onSplitterDown = useCallback(
    (event: React.PointerEvent<HTMLDivElement>) => {
      dragFrom.current = { x: event.clientX, width: treeShown };
      // Capture, so the drag survives the pointer leaving the 4px handle.
      event.currentTarget.setPointerCapture(event.pointerId);
      event.preventDefault();
    },
    [treeShown],
  );

  const onSplitterMove = useCallback(
    (event: React.PointerEvent<HTMLDivElement>) => {
      const from = dragFrom.current;
      if (!from) return;
      setTreeWidth(clampWidth(from.width + (event.clientX - from.x), bounds()));
    },
    [bounds],
  );

  const onSplitterUp = useCallback((event: React.PointerEvent<HTMLDivElement>) => {
    dragFrom.current = null;
    event.currentTarget.releasePointerCapture(event.pointerId);
  }, []);

  /** Runs one edit and reports what happened, refusals included. */
  const runEdit = useCallback(
    async (what: string, edit: (b: Awaited<ReturnType<typeof getBackend>>) => Promise<unknown>) => {
      // Library Protection is a choice the backend cannot see, so it is
      // refused here, with the same words the menu uses. rekordbox holding
      // the database is the backend's to refuse, checked as the write starts.
      if (advancedPrefs.protectLibrary) {
        refuse(refusal(true));
        return;
      }
      const backend = await getBackend();
      try {
        const result = await edit(backend);
        // An edit the files could not all take says so, rather than "saved".
        const unwritten = tagWriteNotice(result, t);
        if (unwritten) refuse(`${t(what)}${unwritten}`);
        else report(what);
      } catch (e) {
        refuse(e instanceof Error ? e.message : "That could not be saved.");
      }
    },
    [report, refuse, advancedPrefs.protectLibrary, t],
  );

  /** Shows an edit at once, so the interface does not wait on the reload. */
  const showPending = useCallback((id: string, patch: Partial<RowDto>) => {
    setPendingEdits((edits) => new Map(edits).set(id, { ...edits.get(id), ...patch }));
  }, []);

  /**
   * A file the Explorer lists that the library does not hold cannot be
   * edited: the write would match no row. Said once, here, for every edit.
   */
  const refuseLoose = useCallback(
    (id: string) => {
      if (!isLooseId(id)) return false;
      refuse("That file is not in the collection. Import it first.");
      return true;
    },
    [refuse],
  );

  /** Rates one track from the list, or the information panel's whole selection. */
  const rateTracks = useCallback(
    (ids: readonly string[], stars: number) => {
      if (ids.some(refuseLoose)) return;
      for (const id of ids) showPending(id, { rating: stars });
      void runEdit(stars === 0 ? "Rating cleared." : `Rated ${stars} of 5.`, (b) =>
        b.edits.setTrackRating(ids, stars),
      );
    },
    [runEdit, showPending, refuseLoose],
  );
  const rateTrack = useCallback((id: string, stars: number) => rateTracks([id], stars), [rateTracks]);

  const commentTracks = useCallback(
    (ids: readonly string[], comment: string) => {
      if (ids.some(refuseLoose)) return;
      for (const id of ids) showPending(id, { comment });
      void runEdit("Comment saved.", (b) => b.edits.setTrackComment(ids, comment));
    },
    [runEdit, showPending, refuseLoose],
  );
  const commentTrack = useCallback((id: string, comment: string) => commentTracks([id], comment), [commentTracks]);

  const renameColors = useCallback(() => openPreferences("colorNames"), [openPreferences]);
  const editTrackColor = useCallback((id: string, color: string) => {
    if (refuseLoose(id)) return;
    // Let the library-changed event update the table and Info panel only after
    // the write succeeds. A refused write must leave the previous color visible.
    void runEdit(t(color === "0" ? "Color cleared." : "Color saved."), (b) =>
      b.edits.setTrackColor([id], color));
  }, [refuseLoose, runEdit, t]);

  const editTrackField = useCallback(
    (id: string, field: TrackField, value: string) => {
      if (refuseLoose(id)) return;
      // Shown before the round trip for the fields a row carries; the rest
      // belong to the information panel and arrive with the re-read.
      if (ROW_FIELDS.has(field)) showPending(id, { [field]: value });
      void runEdit(`${FIELD_LABEL[field]} saved.`, (b) =>
        b.edits.setTrackField([id], field, value, tagWriteOptions({ advanced: advancedPrefs, rekordbox: rekordboxPrefs }, field)),
      );
    },
    [runEdit, showPending, refuseLoose, rekordboxPrefs, advancedPrefs],
  );

  // Tracks a playlist already holds: left out, added again, or asked about
  // per Preferences. Null when the question was cancelled, which stops the add.
  const [duplicatePrompt, setDuplicatePrompt] = useState<{
    playlist: string; duplicates: number; total: number; settle: (answer: DuplicateAnswer | null) => void;
  } | null>(null);
  const askDuplicates = useCallback(
    async (held: number, total: number, name: string): Promise<boolean | null> => {
      if (held === 0) return false;
      const policy = advancedPrefs.duplicateTracks;
      if (policy !== "ask") return policy === "add";
      const answer = await new Promise<DuplicateAnswer | null>((settle) =>
        setDuplicatePrompt({ playlist: name, duplicates: held, total, settle }));
      setDuplicatePrompt(null);
      if (!answer) return null;
      if (answer.remember) prefs.update("advanced", { duplicateTracks: answer.choice });
      return answer.choice === "add";
    },
    [advancedPrefs.duplicateTracks, prefs],
  );
  // Every file an import left out and why. The status line names only the
  // first; with several, the rest would go unexplained (#800).
  const [skipNotice, setSkipNotice] = useState<readonly string[] | null>(null);
  const noteSkips = useCallback((skipped: readonly string[]) => {
    if (skipped.length > 1) setSkipNotice(skipped);
  }, []);

  const resolveDuplicates = useCallback(
    async (playlistId: string, trackIds: string[], name: string, signal: AbortSignal): Promise<boolean | null> => {
      const backend = await getBackend();
      const held = await backend.edits.playlistDuplicates(playlistId, trackIds);
      // Stop can arrive while this read is pending. The job's existing
      // cancellation path must finish instead of waiting for a new question.
      if (signal.aborted) return false;
      return askDuplicates(held.length, trackIds.length, name);
    },
    [askDuplicates],
  );

  /**
   * Tracks (or Explorer files, imported on the way in) added to a playlist
   * as a status-bar job, a slice at a time, so a few hundred show how far
   * along they are and can be stopped between slices. Both a drag onto a
   * playlist and the Add To Playlist menu come here (#291).
   */
  const addTracksTo = useCallback(
    (playlistId: string, ids: readonly string[], orderedIds?: Promise<readonly string[]>) => {
      const name = tree.find((n) => n.id === playlistId)?.name ?? t("the playlist");
      jobs.add({
        label: t("Adding {count} to {name}", { count: ids.length, name }),
        total: ids.length,
        target: playlistId,
        pendingRows: ids.length,
        run: async ({ signal, update }) => {
          const backend = await getBackend();
          // Rows out of the Explorer that the library does not hold are
          // imported on the way in, as rekordbox's Add To Playlist does with
          // them [OBS 7, Winrig 2026-10-08].
          const { ids: trackIds, report: imported } = await importLoose(orderedIds ? await orderedIds : ids, (paths) => backend.importPaths(paths));
          if (imported && analysisPrefs.auto && imported.tracks.length > 0) analysis.add(imported.tracks);
          const tail = skippedTail(imported?.skipped ?? []);
          noteSkips(imported?.skipped ?? []);
          if (trackIds.length === 0) {
            refuse(`Nothing added to ${name}${tail}.`);
            return;
          }
          const allowDuplicates = await resolveDuplicates(playlistId, trackIds, name, signal);
          if (allowDuplicates === null) {
            report(`Nothing added to ${name}${tail}.`);
            return;
          }
          update({ total: trackIds.length, pendingRows: trackIds.length });
          let added = 0;
          let processed = 0;
          // Every slice of this add is one step of Edit › Undo (#499).
          const transaction = randomUUID();
          try {
            for (const slice of slices(trackIds, ADD_SLICE)) {
              if (signal.aborted) break;
              const result = await backend.edits.addTracksToPlaylist(playlistId, slice, allowDuplicates, transaction);
              observeLibraryGeneration(result.generation);
              added += result.added;
              processed += slice.length;
              update({ done: processed, pendingRows: trackIds.length - processed });
            }
          } finally {
            if (processed > 0) await refreshPlaylistTree(backend);
          }
          const noun = (n: number) => `${n} track${n === 1 ? "" : "s"}`;
          report(processed < trackIds.length
            ? `Stopped: added ${added} of ${noun(trackIds.length)} to ${name}${tail}.`
            : added <= 0
              ? `Already in ${name}${tail}.`
              : `Added ${noun(added)} to ${name}${tail}.`);
        },
      });
    },
    [tree, report, refuse, analysisPrefs.auto, analysis, jobs, t, resolveDuplicates, noteSkips, observeLibraryGeneration, refreshPlaylistTree],
  );

  const addDraggedTo = useCallback(
    (playlistId: string) => {
      const ids = draggedTracks?.ids;
      setDraggedTracks(null);
      if (!ids || ids.length === 0) return;
      if (advancedPrefs.protectLibrary) {
        refuse(refusal(true));
        return;
      }
      addTracksTo(playlistId, ids, draggedTracks?.orderedIds);
    },
    [draggedTracks, refuse, advancedPrefs.protectLibrary, addTracksTo],
  );

  // Preferences › Playlists' Ask me for a dropped folder whose name a list
  // beside it has (#355): the question for one folder at a time.
  const [folderClashPrompt, setFolderClashPrompt] = useState<{
    name: string; settle: (answer: FolderClashAnswer) => void;
  } | null>(null);
  const askFolderClash = useCallback(async (name: string): Promise<FolderClashAnswer> => {
    const answer = await new Promise<FolderClashAnswer>((settle) => setFolderClashPrompt({ name, settle }));
    setFolderClashPrompt(null);
    return answer;
  }, []);

  const requireImportReady = useCallback(() => {
    if (sessionReady) return true;
    refuse(t("The library has not finished loading yet."));
    return false;
  }, [sessionReady, refuse, t]);

  /**
   * Files dragged in from outside the app (Finder, Explorer) and dropped on
   * a playlist: imported, then added to that playlist, the way a dragged
   * track already is. Dropped on the Playlists root or a playlist folder,
   * each folder becomes a playlist there instead (see `dropFolders`).
   */
  const importDroppedPathsTo = useCallback(
    (playlistId: string, paths: string[]) => {
      if (!requireImportReady()) return;
      if (advancedPrefs.protectLibrary) {
        refuse(refusal(true));
        return;
      }
      const target = tree.find((n) => n.id === playlistId);
      if (playlistId === "playlists" || target?.kind === "folder") {
        // Queued and shown in the status bar like any long import; each
        // folder is one transaction, so Stop lands between folders (#291).
        jobs.add({
          label: paths.length === 1 ? t("Importing 1 folder…") : t("Importing {count} folders…", { count: paths.length }),
          total: paths.length,
          stoppable: paths.length > 1,
          run: async ({ signal, update }) => {
            await dropFolders(playlistId, paths, t, report, refuse, refreshPlaylistTree, analysisPrefs.auto ? analysis.add : undefined,
              { mode: advancedPrefs.folderDropClash, ask: askFolderClash }, signal, (done) => update({ done }));
          },
        });
        return;
      }
      const name = target?.name ?? t("the playlist");
      jobs.add({
        label: t("Finding tracks for {name}", { name }),
        target: playlistId,
        run: async ({ signal, update }) => {
          const backend = await getBackend();
          // The folder is walked first, so every file is known before any is
          // imported and the bar can say how far along it is.
          const files = await backend.listImportFiles(paths);
          if (signal.aborted) return;
          if (files.length === 0) {
            refuse(`No tracks found to add to ${name}.`);
            return;
          }
          const total = files.length;
          const noun = (n: number) => `${n} track${n === 1 ? "" : "s"}`;
          // Importing is the first half of the bar and adding the second.
          update({ total: total * 2, done: 0, pendingRows: total, label: t("Importing {count} into {name}", { count: total, name }) });
          // One re-read of the library for the whole import, not one a
          // slice, and one even when a slice fails, so the slices that
          // landed are shown.
          let landed = 0;
          let fresh: ImportReport["tracks"] = [];
          let refreshed = false;
          try {
            let sliced;
            try {
              sliced = await importInSlices(files, (slice) => backend.importPathsSlice(slice), signal, (reached, sofar) => {
                landed = sofar.imported;
                fresh = sofar.tracks;
                update({ done: reached });
              });
            } finally {
              if (landed > 0) {
                await backend.reloadLibrary();
                refreshed = true;
              }
            }
            // Files the library already held still belong in the playlist.
            const { ids: toAdd, skipped, existing } = sliced;
            update({ label: t("Adding {count} to {name}", { count: total, name }) });
            const allowDuplicates = signal.aborted ? false : await resolveDuplicates(playlistId, toAdd, name, signal);
            let added = 0;
            let processed = 0;
            // Every slice of this add is one step of Edit › Undo (#499); the
            // import before it is not in the history.
            const transaction = randomUUID();
            for (const slice of slices(toAdd, ADD_SLICE)) {
              if (signal.aborted || allowDuplicates === null) break;
              const result = await backend.edits.addTracksToPlaylist(playlistId, slice, allowDuplicates, transaction);
              observeLibraryGeneration(result.generation);
              added += result.added;
              processed += slice.length;
              update({ done: total + processed, pendingRows: toAdd.length - processed });
            }
            await refreshPlaylistTree(backend);
            const already = existing > 0 ? `; ${existing} already in the library` : "";
            const left = skippedTail(skipped);
            noteSkips(skipped);
            report(signal.aborted
              ? `Stopped: ${noun(added)} added to ${name}${left}${already}.`
              : allowDuplicates === null
                ? `Nothing added to ${name}${left}${already}.`
                : added === 0 && toAdd.length > 0
                  ? `Already in ${name}${left}${already}.`
                  : `Added ${noun(added)} to ${name}${left}${already}.`);
          } finally {
            // Preserve the duplicate-choice timing, including failures after
            // a committed import or an earlier successful import slice.
            if (refreshed && analysisPrefs.auto && fresh.length > 0) analysis.add(fresh);
          }
        },
      });
    },
    [tree, report, refuse, advancedPrefs.protectLibrary, analysisPrefs.auto, analysis, jobs, t, resolveDuplicates,
      advancedPrefs.folderDropClash, askFolderClash, noteSkips, observeLibraryGeneration, requireImportReady, refreshPlaylistTree],
  );

  const importExplorerFolder = useCallback((node: TreeNode) => {
    const path = node.kind === "directory" ? explorerPath(node.id) : null;
    if (path === null || readOnly) return;
    importDroppedPathsTo("playlists", [path]);
  }, [readOnly, importDroppedPathsTo]);

  const importDroppedPathsToCollection = useCallback((paths: string[]) => {
    if (!requireImportReady()) return;
    if (readOnly) {
      refuse(refusal(advancedPrefs.protectLibrary));
      return;
    }
    jobs.add({
      label: t("Adding track data to the Collection"),
      run: async ({ signal, update }) => {
        const backend = await getBackend();
        const files = await backend.listImportFiles(paths);
        if (signal.aborted) return;
        if (files.length === 0) {
          refuse(t("No tracks found to import."));
          return;
        }
        update({ total: files.length });
        let landed = 0;
        let imported;
        try {
          imported = await importInSlices(files, (slice) => backend.importPathsSlice(slice), signal, (reached, sofar) => {
            landed = sofar.imported;
            update({ done: reached });
          });
        } finally {
          if (landed > 0) await backend.reloadLibrary();
        }
        if (analysisPrefs.auto && imported.tracks.length > 0) analysis.add(imported.tracks);
        const already = imported.existing > 0 ? `; ${imported.existing} already in the library` : "";
        noteSkips(imported.skipped);
        report(`Imported ${imported.imported} of ${files.length} files${skippedTail(imported.skipped)}${already}.`);
      },
    });
  }, [readOnly, advancedPrefs.protectLibrary, refuse, jobs, t, analysisPrefs.auto, analysis, report, noteSkips, requireImportReady]);

  const importDroppedPaths = useCallback((target: string, paths: string[]) => {
    if (target === "all") importDroppedPathsToCollection(paths);
    else importDroppedPathsTo(target, paths);
  }, [importDroppedPathsToCollection, importDroppedPathsTo]);

  const importDroppedFilesTo = useCallback(
    (target: string, files: File[]) => {
      if (!requireImportReady()) return;
      // Resolve immediately: macOS's drag pasteboard belongs to the current
      // OS drag, not to the File object retained by this callback.
      void droppedFilePaths(files)
        .then((paths) => importDroppedPaths(target, paths))
        .catch((e: unknown) => refuse(e instanceof Error ? e.message : "Those files could not be imported."));
    },
    [importDroppedPaths, refuse, requireImportReady],
  );

  useEffect(() => subscribeNativeFileDrops((drop) => {
    if (!requireImportReady()) return;
    const target = document.elementFromPoint(drop.x, drop.y);
    const dropTarget = target?.closest<HTMLElement>("[data-file-drop-playlist]")?.dataset.fileDropPlaylist;
    if (dropTarget) importDroppedPaths(dropTarget, drop.paths);
    else refuse(t("Drop files or folders onto All Tracks or a playlist to import them."));
  }), [importDroppedPaths, refuse, t, requireImportReady]);

  /**
   * The Playlists heading also displays the Collection. A drop into that
   * open list imports into the Collection, as it does in All Tracks. A null
   * selection displays the Collection too, for example after deleting a playlist.
   */
  const importDroppedFilesIntoOpen = useMemo(
    () =>
      !canDropCollectionFiles || (selectedNode !== null && selectedNode.kind !== "playlist" && selectedNode.kind !== "allTracks" && selectedNode.kind !== "collection")
        ? undefined
        : (files: File[]) => importDroppedFilesTo(selectedNode?.kind === "playlist" ? selectedNode.id : "all", files),
    [canDropCollectionFiles, selectedNode, importDroppedFilesTo],
  );

  /**
   * What loading a track onto a deck goes through: a track whose file is
   * missing is not loaded, the deck keeps what it had, and the status bar
   * says so in rekordbox's words [OBS rekordbox 7.2.19 static:
   * `UiPlayer::handleMessageDragAndDrop` @0x101abadc4 opens only a file that
   * is there, else shows `kPlayerOperateErrorLoadMissingFile`, "Load error.
   * The file could not be found.", @0x101abb0f4 and returns].
   */
  const loadRequest = useRef({ a: 0, b: 0 });
  const loadOnto = useEventCallback(async (deck: DeckId, set: (row: RowDto | null) => void, row: RowDto | null): Promise<boolean> => {
    const request = ++loadRequest.current[deck];
    if (row && /^\d+$/.test(row.id)) {
      // A fetched collection row is only a snapshot. Its audio drive may have
      // disconnected or returned at the same path since the row was fetched.
      try {
        const backend = await getBackend();
        const missing = await backend.trackMissing(row.id);
        if (request !== loadRequest.current[deck]) return false;
        if (missing === true || (missing === null && row.missing === true)) {
          refuse(t("Load error. The file could not be found."));
          return false;
        }
      } catch (error) {
        if (request === loadRequest.current[deck]) {
          refuse(error instanceof Error ? error.message : t("Load error. The file could not be found."));
        }
        return false;
      }
    } else if (row?.missing === true) {
      // Loose/device rows are not addressed by trackMissing.
      refuse(t("Load error. The file could not be found."));
      return false;
    }
    // What this session has written to the row since the list read it, an
    // analysis among it: the library is re-read only once a run is over.
    const edits = row ? pendingEdits.get(row.id) : undefined;
    const current = row && edits ? { ...row, ...edits } : row;
    set(current);
    if (current) setLoadIntents(intents => ({ ...intents, [deck]: intents[deck] + 1 }));
    // A track loaded without analysis is analysed now, ahead of anything
    // waiting, and its waveform drawn on the deck from left to right as the
    // file decodes. [UNKNOWN] whether rekordbox analyses a track on load;
    // this is the behaviour the maintainer asked for. Only the library's own
    // tracks (numeric ids): a stick's or a folder's file has no row for the
    // analysis to be written to, and nothing is written to a read-only or
    // protected library.
    if (current && !(current.analysed > 0) && !readOnly && /^\d+$/.test(current.id)) {
      analysis.draw({ id: current.id, title: current.title });
    }
    return true;
  });
  const deckLoaders = useMemo(() => ({
    a: (row: RowDto | null) => { void loadOnto("a", setPlayerTrack, row); },
    b: (row: RowDto | null) => { void loadOnto("b", setPlayerTrackB, row); },
  }), [loadOnto]);
  /**
   * Where deck 1's track was opened from. Whether that list goes on into its
   * next row is asked when the track ends, as rekordbox does, since it turns
   * on the layout shown then: see `src/lib/continuousPlay.ts`. A load from
   * anywhere else leaves a stale entry behind, which the track id no longer
   * matches.
   */
  const continuation = useRef<{ position: ListPosition; trackId: string } | null>(null);
  const openInDeckA = useCallback(async (row: RowDto | null, from?: ListPosition) => {
    if (!await loadOnto("a", setPlayerTrack, row)) return false;
    continuation.current = row && from ? { position: from, trackId: row.id } : null;
    return true;
  }, [loadOnto]);
  // The tracks an analysis is drawing for a deck, so the deck shows the
  // waveform before the analysis is over.
  const drawingIds = useMemo(
    () => new Set([...analysis.state.running, ...analysis.state.pending].filter((item) => item.drawing).map((item) => item.id)),
    [analysis.state],
  );

  /**
   * Loading a dragged track into a deck.
   *
   * A pair of stable callbacks rather than one taking a deck id: `Player` is
   * memoized, and a closure built during render would give it a new prop every
   * frame the app draws.
   */
  const loadDroppedInto = useMemo(() => {
    const into = (put: (row: RowDto, position: ListPosition) => void) => () => {
      const dragged = draggedTracks;
      setDraggedTracks(null);
      // Nothing is written: which track a deck is holding is not part of the
      // library, so this is the one drop that cannot be refused.
      if (dragged) put(dragged.row, dragged.position);
    };
    return { a: into((row, position) => { void openInDeckA(row, position); }), b: into((row) => deckLoaders.b(row)) };
  }, [draggedTracks, deckLoaders, openInDeckA]);

  // Dropping a track onto a CDJ row in the LINK strip tells that player to
  // load it from us over Pro DJ Link.
  const loadDroppedOnLink = useCallback(
    (playerNumber: number) => {
      const id = draggedTracks?.row.id;
      setDraggedTracks(null);
      if (!id) return;
      void (async () => {
        const backend = await getBackend();
        try {
          await backend.loadTrackOnLink(playerNumber, id);
        } catch (e) {
          refuse(e instanceof Error ? e.message : "That track could not be sent to the player.");
        }
      })();
    },
    [draggedTracks, refuse],
  );

  /** The same three decks, loaded from the track menu or from a click. */
  const loadInto = deckLoaders;
  const loadTrack = useCallback(
    (deck: DeckId, row: RowDto) => loadInto[deck === "b" ? "b" : "a"](row),
    [loadInto],
  );
  const loadSelectedInto = useMemo(() => {
    if (!selectedRow) return { a: undefined, b: undefined };
    return {
      a: () => deckLoaders.a(selectedRow),
      b: () => deckLoaders.b(selectedRow),
    };
  }, [selectedRow, deckLoaders]);

  /**
   * Loads the row after (or before) deck 1's track in the list it came
   * from, and plays it if `play`: the end of a track (`continuePlaylist`) and
   * the track skip buttons, which rekordbox runs through the same
   * `ListViewer::loadNextTrack` @0x10040f570. A track that did not come from
   * a list has no row to move from, and nothing happens.
   */
  const loadAdjacentRow = useEventCallback(async (direction: "previous" | "next", play: boolean) => {
    const from = continuation.current;
    const loaded = playerTrack;
    if (!from || !loaded || from.trackId !== loaded.id) return;
    // rekordbox reads the next row off the list as the browser shows it now,
    // so a re-sort or a search since the load counts; a browser that has
    // moved on to another list leaves the list as it was opened.
    const shown = JSON.stringify(spec.source) === JSON.stringify(from.position.spec.source);
    const listed = shown ? spec : from.position.spec;
    try {
      const backend = await getBackend();
      const handle = await backend.openView(listed);
      if (handle.len === 0) return;
      const ids = await backend.viewIdsInRange(handle.viewId, 0, handle.len - 1);
      const remembered = JSON.stringify(listed) === JSON.stringify(from.position.spec) ? from.position.index : -1;
      const index = skipRowIndex(ids, loaded.id, remembered, direction);
      if (index < 0) return;
      const [row] = await backend.fetchRows(handle.viewId, index, 1);
      // Something else was loaded while the list was read.
      if (!row || continuation.current !== from) return;
      if (!await openInDeckA(row, { spec: listed, index }) || !play) return;
      await whenLoaded("a", row.id);
      setPlaying("a", true);
    } catch {
      // The deck says why a track would not open; a list that could not be
      // read leaves the deck where it was.
    }
  });

  /**
   * Deck 1 played its track to the end: load the next row of its list and
   * play it, where rekordbox would (`continuesFrom`). Its 2 PLAYER stops at
   * the end, and FULL BROWSER has no deck on screen here to load it.
   */
  const continuePlaylist = useEventCallback(async () => {
    const from = continuation.current;
    if (!from || !continuesFrom(from.position.spec.source, layout)) return;
    await loadAdjacentRow("next", true);
  });

  /**
   * The track skip buttons on deck 1. rekordbox loads the row with the deck's
   * play state carried over: `ListViewer::loadTrack` @0x100412500 takes it
   * from `DjEngineIF::isPlaying` for a button, where the end of a track
   * always plays [OBS rekordbox 7.2.19 static].
   */
  const skipTrackA = useCallback((direction: "previous" | "next", playing: boolean) => {
    void loadAdjacentRow(direction, playing);
  }, [loadAdjacentRow]);

  useEffect(() => {
    let live = true;
    let stop: (() => void) | undefined;
    let before: DeckTick | null = null;
    void getBackend().then((backend) => {
      const off = backend.onDeckTick((tick) => {
        const ended = playedToEnd(before, tick.a);
        before = tick.a;
        if (ended) void continuePlaylist();
      });
      if (live) stop = off;
      else off();
    });
    return () => {
      live = false;
      stop?.();
    };
  }, [continuePlaylist]);

  /**
   * The tree's context menu, and the track's.
   *
   * Every one of these writes, so each says why it could not rather than
   * looking as if it worked — the same rule the drop handler above follows.
   */
  const afterWrite = useCallback(
    async (said: string) => {
      const backend = await getBackend();
      // The tree now, so the node that was made is there when the note says
      // so. The generation is the backend's alone, announced as
      // `library:changed` after every write: a count bumped here as well
      // could land on the number the backend announces for the next edit,
      // and a generation that does not change is a page that is not
      // refetched — a rating lit for a moment and went out.
      const snapshot = await refreshPlaylistTree(backend);
      report(said);
      return snapshot;
    },
    [report, refreshPlaylistTree],
  );

  // A write, awaited: true once it is saved and reported, false if refused.
  const writeNow = useCallback(
    async (run: (backend: Backend) => Promise<string>, saved?: (snapshot: PlaylistTree) => void): Promise<boolean> => {
      const backend = await getBackend();
      try {
        const said = await run(backend);
        const snapshot = await afterWrite(said);
        if (snapshot) saved?.(snapshot);
        return true;
      } catch (e) {
        refuse(e instanceof Error ? e.message : "That could not be saved.");
        return false;
      }
    },
    [afterWrite, refuse],
  );
  const write = useCallback(
    (run: (backend: Backend) => Promise<string>) => {
      void writeNow(run);
    },
    [writeNow],
  );

  // rekordbox asks OK/Cancel ("Remove") before a track leaves a playlist, a
  // history or the Tag List, from the track menu and from the Delete key
  // [OBS static, rekordbox 7.2.19 arm64: `ListViewer::showPopupMenu`
  // @0x100407278/0x1004073a8/0x10040748c and `ListViewer::deleteKeyPressed`
  // @0x100405eb8 call `BrowseAlertWindow::showOkCancelBox` before
  // `deleteFromTagList` / `removeTrackOrderFromList`]. The message is passed
  // already translated.
  const confirmRemoval = useCallback(async (message: string): Promise<boolean> => {
    const backend = await getBackend();
    return backend.confirm(message, { yes: t("OK"), no: t("Cancel") });
  }, [t]);
  // rekordbox's undoable removals end their question with "Press Command +
  // Delete to remove immediately" (`strAlertMessageRemoveImmediately`,
  // #1054); the modifier held with Delete skips the question. The Windows
  // modifier is Ctrl [ASSUME].
  const confirmListRemoval = useCallback(
    (message: string, immediate: boolean): Promise<boolean> =>
      immediate
        ? Promise.resolve(true)
        : confirmRemoval(`${message}\n${platform.mac
          ? t("Press Command + Delete to remove immediately")
          : t("Press Ctrl + Delete to remove immediately")}`),
    [confirmRemoval, platform.mac, t],
  );

  const createPlaylistIn = useCallback(
    (node: TreeNode, onCreated?: (created: TreeNode) => void) => {
      const { context, epoch } = playlistTree;
      const changed = t("The library changed. Try this edit again.");
      if (context === null || epoch !== libraryReadyEpoch.current || !tree.includes(node)) { refuse(changed); return; }
      // Last inside a folder or the Playlists heading, directly below a playlist.
      const { parent, index } = insertionFor(tree, node);
      let createdId: string | undefined;
      void writeNow(async (backend) => {
        if (epoch !== libraryReadyEpoch.current) throw new Error(changed);
        const made = await backend.edits.createPlaylistWithResult("New playlist", parent, index, context);
        createdId = made.id;
        return "Created New playlist.";
      }, (snapshot) => {
        if (snapshot.context !== context || epoch !== libraryReadyEpoch.current) return;
        const made = snapshot.nodes.find((item) => item.id === createdId);
        if (made) onCreated?.(made);
      });
    },
    [writeNow, tree, playlistTree, t, refuse],
  );

  const createFolderIn = useCallback(
    (node: TreeNode, onCreated?: (created: TreeNode) => void) => {
      const { context, epoch } = playlistTree;
      const { parent, index } = insertionFor(tree, node);
      const before = tree;
      void writeNow(async (backend) => {
        await backend.edits.createFolder("New folder", parent, index);
        return "Created New folder.";
      }, (snapshot) => {
        // Same stale-owner rule as a new playlist: a library or epoch change
        // since the request leaves the selection where it is.
        if (context === null || snapshot.context !== context || epoch !== libraryReadyEpoch.current) return;
        const made = createdNode(before, snapshot.nodes, "folder");
        if (made) onCreated?.(made);
      });
    },
    [writeNow, tree, playlistTree],
  );

  // The intelligent playlist editor: over a new rule under a node, or over
  // an existing playlist's, read from the backend first.
  const [smartEditor, setSmartEditor] = useState<
    {
      mode: "create"; parent: string; index: number | undefined; name: string; rule: SmartRule;
      // Who asked, and in which library: a confirmed save selects the made
      // node there, never in a library that has since been replaced.
      onCreated: ((created: TreeNode) => void) | undefined; context: string | null; epoch: number;
    } | { mode: "edit"; id: string; name: string; rule: SmartRule } | null
  >(null);
  // The My Tags a rule can name, read each time the editor opens so a tag
  // made since is there to pick.
  const [smartTags, setSmartTags] = useState<TrackLookups["myTagCategories"]>([]);
  const smartEditorOpen = smartEditor !== null;
  useEffect(() => {
    if (!smartEditorOpen) return;
    let live = true;
    void getBackend()
      .then((b) => b.trackLookups())
      .then((l) => {
        if (live) setSmartTags(l.myTagCategories);
      })
      .catch(() => {});
    return () => {
      live = false;
    };
  }, [smartEditorOpen]);
  const createSmartPlaylistIn = useCallback(
    (node: TreeNode, onCreated?: (created: TreeNode) => void) => {
      setSmartEditor({
        mode: "create",
        ...insertionFor(tree, node),
        name: "Untitled Intelligent List",
        rule: { logic: "all", conditions: [] },
        onCreated,
        context: playlistTree.context,
        epoch: libraryReadyEpoch.current,
      });
    },
    [tree, playlistTree.context],
  );
  const editSmartPlaylist = useCallback(
    (node: TreeNode) => {
      void (async () => {
        const backend = await getBackend();
        try {
          const rule = await backend.smartRule(node.id);
          setSmartEditor({ mode: "edit", id: node.id, name: node.name, rule });
        } catch (e) {
          refuse(e instanceof Error ? e.message : "That rule could not be read.");
        }
      })();
    },
    [refuse],
  );
  const saveSmartPlaylist = useCallback(
    (name: string, rule: SmartRule) => {
      const editing = smartEditor;
      setSmartEditor(null);
      if (editing === null) return;
      if (editing.mode === "create") {
        const before = tree;
        const { context, epoch, onCreated } = editing;
        // Confirmed in the editor, so the new node is selected in the tree
        // that asked [OBS static, rekordbox 7.2.19 arm64:
        // `CriteriaCallback::willHideWindow` @0x101588b54 ->
        // `TreeViewer::setSelectItem` @0x10155d2b4]; no rename, no focus.
        // The one node that was not there before, never a name match.
        void writeNow(async (backend) => {
          await backend.edits.createSmartPlaylist(name, editing.parent, rule, editing.index);
          return `Created ${name}.`;
        }, (snapshot) => {
          if (context === null || snapshot.context !== context || epoch !== libraryReadyEpoch.current) return;
          const made = createdNode(before, snapshot.nodes, "smartPlaylist");
          if (made) onCreated?.(made);
        });
        return;
      }
      write(async (backend) => {
        await backend.edits.setSmartRule(editing.id, rule);
        if (name !== editing.name) await backend.edits.renamePlaylist(editing.id, name);
        return `Saved ${name}.`;
      });
    },
    [smartEditor, write, writeNow, tree],
  );

  // Add Artwork on a playlist: pick a picture, file it with the playlist.
  const addPlaylistArtwork = useCallback(
    (node: TreeNode) => {
      void (async () => {
        const backend = await getBackend();
        const image = await backend.pickImage("Choose the artwork");
        if (image === null) return;
        write(async (b) => {
          await b.edits.addPlaylistArtwork(node.id, image);
          return `Artwork added to ${node.name}.`;
        });
      })();
    },
    [write],
  );

  // Sort Items on a folder or the Playlists heading: its children in name
  // order, one level, folders and playlists together, by the ICU collation
  // rekordbox uses for the UI's language — all decided and written by the
  // backend as one Undo step [OBS static, rekordbox 7.2.19:
  // `TreeViewer::treeMessageSortItem` @0x10156621c]. While the tree is
  // searched rekordbox refuses it with its own message (the check at
  // @0x101566324).
  const sortItems = useCallback(
    (folder: TreeNode, searching = false) => {
      if (searching) {
        refuse(t("Playlist cannot be edited or deleted while searching."));
        return;
      }
      if (readOnly) {
        explainEditLock();
        return;
      }
      const parent = folder.kind === "collection" ? TREE_ROOT : folder.id;
      if (childrenOf(tree, parent).length < 2) return;
      write(async (backend) => {
        const history = await backend.edits.sortItems(parent, viewPrefs.locale);
        setEditHistory(history);
        setLibraryEditHistory(history.undoLabel, history.redoLabel);
        return t("Sorted {name}.", { name: folder.kind === "collection" ? t("Playlists") : folder.name });
      });
    },
    [tree, write, refuse, t, viewPrefs.locale, readOnly, explainEditLock],
  );
  // Add To Shortcut: the rail takes the playlist as a button of its own.
  // rekordbox 7.2.11 takes the same playlist twice; a second button that
  // opens the same thing is nothing to a user, so this keeps one.
  const addToShortcut = useCallback(
    (node: TreeNode) => {
      if (viewPrefs.shortcuts.includes(node.id)) return;
      prefs.update("view", { shortcuts: [...viewPrefs.shortcuts, node.id] });
    },
    [prefs, viewPrefs.shortcuts],
  );
  const deleteShortcut = useCallback(
    (id: string) => {
      prefs.update("view", { shortcuts: viewPrefs.shortcuts.filter((other) => other !== id) });
    },
    [prefs, viewPrefs.shortcuts],
  );
  const railShortcuts = useMemo(
    () =>
      viewPrefs.shortcuts.flatMap((id) => {
        // A playlist deleted since it was made a shortcut is not drawn; it
        // is dropped from the list the next time one is added or removed.
        const node = tree.find((n) => n.id === id);
        return node ? [{ id, name: node.name, selected: selectedNode?.id === id }] : [];
      }),
    [viewPrefs.shortcuts, tree, selectedNode],
  );
  const openShortcut = useCallback(
    (id: string) => {
      const node = tree.find((n) => n.id === id);
      if (node) setSelectedNode(node);
    },
    [tree],
  );

  const headingDeletionRefusal = useEventCallback(() => readOnly ? refusal(advancedPrefs.protectLibrary) : null);
  const deleteNode = useCallback(
    (node: TreeNode) => {
      if (node.kind === "collection") {
        if (readOnly) { explainEditLock(); return; }
        const { context, epoch } = playlistTree;
        const changed = t("The library changed. Try this edit again.");
        if (context === null || epoch !== libraryReadyEpoch.current || !tree.includes(node)) { refuse(changed); return; }
        const roots = childrenOf(tree, TREE_ROOT);
        if (roots.length === 0) return;
        const requireOwner = () => {
          if (epoch !== libraryReadyEpoch.current) throw new Error(changed);
        };
        const expected = roots.flatMap(root => [...subtreeIds(tree, root)]);
        void (async () => {
          const backend = await getBackend();
          requireOwner();
          if (await backend.edits.playlistDeletionContext() !== context) throw new Error(changed);
          requireOwner();
          return confirmRemoval(t("Delete all local playlists and folders? Tracks and their files will remain in the Collection."));
        })().then((confirmed) => {
            if (!confirmed) return;
            requireOwner();
            const blocked = headingDeletionRefusal();
            if (blocked) { refuse(blocked); return; }
            write(async backend => {
              requireOwner();
              const blocked = headingDeletionRefusal();
              if (blocked) throw new Error(blocked);
              const history = await backend.edits.deletePlaylistChildren(roots.map(root => root.id), expected, context);
              if (epoch === libraryReadyEpoch.current) {
                setEditHistory(history);
                setLibraryEditHistory(history.undoLabel, history.redoLabel);
              }
              return t("Deleted local playlists and folders.");
            });
          }).catch(error => refuse(error instanceof Error ? error.message : "That could not be saved."));
        return;
      }
      write(async (backend) => {
        const history = await backend.edits.deletePlaylist(node.id);
        setEditHistory(history);
        setLibraryEditHistory(history.undoLabel, history.redoLabel);
        if (selectedNode?.id === node.id) setSelectedNode(null);
        return `Deleted ${node.name}.`;
      });
    },
    [write, selectedNode, tree, playlistTree, readOnly, explainEditLock, confirmRemoval, t, refuse, headingDeletionRefusal],
  );

  const runLibraryHistory = useCallback(
    (action: "undo" | "redo") => {
      write(async (backend) => {
        const history = action === "undo"
          ? await backend.edits.undoEdit()
          : await backend.edits.redoEdit();
        setEditHistory(history);
        setLibraryEditHistory(history.undoLabel, history.redoLabel);
        return action === "undo" ? "Edit undone." : "Edit redone.";
      });
    },
    [write],
  );

  const renameNode = useCallback(
    (node: TreeNode, name: string) => {
      write(async (backend) => {
        await backend.edits.renamePlaylist(node.id, name);
        return `Renamed to ${name}.`;
      });
    },
    [write],
  );

  const moveNode = useCallback(
    (node: TreeNode, parent: string, index: number) => {
      write(async (backend) => {
        await backend.edits.movePlaylist(node.id, parent, index);
        return `Moved ${node.name}.`;
      });
    },
    [write],
  );

  const reorderPlaylist = useCallback(
    (playlist: string, order: readonly string[]) => {
      if (order.length === 0) return;
      write(async (backend) => {
        await backend.edits.reorderPlaylist(playlist, [...order]);
        return "Playlist reordered.";
      });
    },
    [write],
  );
  const reorderPlaylistTracks = useCallback(
    (order: readonly string[]) => {
      if (spec.source.kind === "playlist") reorderPlaylist(spec.source.id, order);
    },
    [reorderPlaylist, spec.source],
  );

  /**
   * Whether the rows can be dragged into a new order.
   *
   * Only a playlist has an order of its own to change. It also has to be the
   * order on screen: sorted by a column, or narrowed by the search or the
   * filter, the rows are a rearrangement or a subset of the playlist, and
   * writing what is visible as the whole order would scramble the rest.
   */
  const canReorder =
    spec.source.kind === "playlist" &&
    selectedNode?.kind !== "smartPlaylist" &&
    !readOnly &&
    sortState.column === "trackNo" &&
    query === "" &&
    spec.filter === undefined;

  // Asked first, as rekordbox asks (its history wording). One Undo entry
  // for the whole selection; play counts stay as they are (#508).
  const removeTracksFromHistory = useCallback(
    async (history: string, ids: readonly string[], immediate = false): Promise<boolean> => {
      if (ids.length === 0) return false;
      if (!(await confirmListRemoval(t("Are you sure you want to remove the selected tracks?"), immediate))) return false;
      return writeNow(async (backend) => {
        await backend.edits.removeFromHistory(history, [...ids]);
        return `Removed ${ids.length} play${ids.length === 1 ? "" : "s"} from the history.`;
      });
    },
    [confirmListRemoval, t, writeNow],
  );
  const removeFromHistory = useCallback(
    (ids: readonly string[], immediate?: boolean): Promise<boolean> => {
      if (spec.source.kind !== "history") return Promise.resolve(false);
      return removeTracksFromHistory(spec.source.id, ids, immediate);
    },
    [removeTracksFromHistory, spec.source],
  );

  const resetPlayCount = useCallback(
    (ids: readonly string[]) => {
      if (ids.length === 0) return;
      write(async (backend) => {
        await backend.edits.resetPlayCount([...ids]);
        return `DJ Play Count reset on ${ids.length} track${ids.length === 1 ? "" : "s"}.`;
      });
    },
    [write],
  );

  const convertMemoryCues = useCallback(
    (row: RowDto) => {
      void (async () => {
        const backend = await getBackend();
        try {
          const made = await backend.edits.convertMemoryCuesToHot(row.id);
          report(
            made === 0
              ? "No memory cue to convert, or every hot cue slot is taken."
              : `${made} memory cue${made === 1 ? "" : "s"} converted to hot cues.`,
          );
        } catch (e) {
          refuse(e instanceof Error ? e.message : "The cues could not be converted.");
        }
      })();
    },
    [report, refuse],
  );

  // Asked first, as rekordbox asks: the tracks leave every playlist as well
  // as the collection, and there is no undo in the window.
  const removeFromCollection = useCallback(
    async (ids: readonly string[]): Promise<boolean> => {
      if (ids.length === 0) return false;
      const backend = await getBackend();
      const count = `${ids.length} track${ids.length === 1 ? "" : "s"}`;
      const sure = await backend.confirm(
        `Remove ${count} from the collection? This can’t be undone. The files stay where they are.`,
      );
      if (!sure) return false;
      jobs.add({
        label: t("Removing {count} from the collection", { count: ids.length }),
        total: ids.length,
        run: async ({ signal, update }) => {
          // Each slice is one transaction: a Stop, or a slice that fails,
          // leaves the slices before it removed whole and the rest untouched.
          let removed = 0;
          try {
            await removeInSlices(ids, (slice) => backend.edits.removeFromCollection(slice), signal, (count) => {
              removed = count;
              update({ done: count });
            });
          } finally {
            if (removed > 0) await refreshPlaylistTree(backend);
          }
          const noun = `${removed} track${removed === 1 ? "" : "s"}`;
          report(removed < ids.length ? `Stopped: removed ${noun} from the collection.` : `Removed ${noun} from the collection.`);
        },
      });
      return true;
    },
    [jobs, report, t, refreshPlaylistTree],
  );

  // A missing track's menu [OBS rekordbox 7.2.14, issue #201]. Auto
  // Relocate searches the enabled folders in Preferences (Music, Movies
  // and Desktop by default) for each selected
  // track's file name; Relocate asks for each selected track's file
  // in turn, as rekordbox's `relocateSelectedFiles` does (src/lib/relocate.ts).
  const relocateSearch = useMemo((): RelocateSearch => ({
    folders: advancedPrefs.relocateUserFolders ? [...advancedPrefs.relocateFolders] : [],
    music: advancedPrefs.relocateMusic,
    video: advancedPrefs.relocateVideo,
    desktop: advancedPrefs.relocateDesktop,
  }), [
    advancedPrefs.relocateUserFolders, advancedPrefs.relocateFolders, advancedPrefs.relocateMusic,
    advancedPrefs.relocateVideo, advancedPrefs.relocateDesktop,
  ]);
  // A picker or a queued search can outlive the setting it started with.
  // Check storage too, in case the other window's change event is pending.
  const requireRepairWritable = useEventCallback(() => {
    const locked = advancedPrefs.protectLibrary || storedPreferences()?.advanced.protectLibrary === true;
    if (readOnly || locked) throw new Error(t(refusal(locked)));
  });
  // [OBS rekordbox 7.2.19 static] rekordbox runs the search under a
  // "Searching..." progress window (`UpdateMissingFiles`, a
  // `ThreadWithProgressWindow` built @0x1012a760c, run from
  // `relocateSelectedFiles` @0x1012a6bd0). Hold analysis until the
  // command has saved all accepted matches, including on cancellation.
  const searchWindow = useRef<Search>(null);
  const searching = useCallback(
    <T,>(work: () => Promise<T>): Promise<T> => {
      const start = () => {
        requireRepairWritable();
        return work();
      };
      return jobs.perform({ label: t("Searching..."), holdsAnalysis: true }, () => searchWindow.current?.(start) ?? start());
    },
    [jobs, t, requireRepairWritable],
  );
  const repairingFromBrowser = useRef(false);
  const browserRelocation = useCallback(
    (ids: readonly string[], automatic: boolean) => {
      if (ids.length === 0 || repairingFromBrowser.current) return;
      const context = playlistTree.context;
      if (context === null) return refuse(t("The library changed. Try this edit again."));
      const tracks = [...ids];
      repairingFromBrowser.current = true;
      void writeNow(async (b) => {
        requireRepairWritable();
        const snapshot = await b.beginBrowserRelocation(tracks, context);
        if (automatic) {
          const done = await searching(() => b.autoRelocate(relocateSearch, tracks, snapshot));
          return autoRelocated(done, b, t);
        }
        await relocateTracks(missingAmong(tracks, page => b.relocationTargets(page, snapshot)),
          relocateSteps(b, t, searching, snapshot, requireRepairWritable));
        return "";
      }).finally(() => { repairingFromBrowser.current = false; });
    },
    [writeNow, searching, relocateSearch, playlistTree.context, refuse, t, requireRepairWritable],
  );
  const autoRelocate = useCallback((ids: readonly string[]) => browserRelocation(ids, true), [browserRelocation]);
  const relocate = useCallback((ids: readonly string[]) => browserRelocation(ids, false), [browserRelocation]);

  // Import To Collection, over the Explorer's files: their ids are their
  // paths behind `file:`.
  const importToCollection = useCallback(
    (ids: readonly string[]) => {
      const paths = ids.filter(isLooseId).map((id) => id.slice("file:".length));
      if (paths.length === 0) return;
      // [OBS rekordbox 7.2.19 static] rekordbox adds files to the
      // collection under a progress window titled "Adding track data to the
      // Collection" (english.lang). Here it is a status-bar job of that name,
      // in slices of one transaction each, so a few hundred files show how
      // far along they are and Stop keeps the slices already imported (#291).
      jobs.add({
        label: t("Adding track data to the Collection"),
        total: paths.length,
        run: async ({ signal, update }) => {
          const backend = await getBackend();
          let landed = 0;
          let imported;
          try {
            imported = await importInSlices(paths, (slice) => backend.importPathsSlice(slice), signal, (reached, sofar) => {
              landed = sofar.imported;
              update({ done: reached });
            });
          } finally {
            // One re-read for the whole import, and one after a failed slice
            // too, so the slices that landed are shown.
            if (landed > 0) await backend.reloadLibrary();
          }
          if (analysisPrefs.auto && imported.tracks.length > 0) analysis.add(imported.tracks);
          const values = {
            imported: imported.imported, total: imported.imported + imported.skipped.length,
            existing: imported.existing, count: paths.length,
          };
          const said = signal.aborted
            ? t("Stopped: imported {imported} of {count} files.", values)
            : `Imported ${values.imported} of ${values.total} files${skippedTail(imported.skipped)}`;
          noteSkips(imported.skipped);
          const already = imported.existing > 0 ? `; ${imported.existing} already in the library` : "";
          await afterWrite(signal.aborted ? said : `${said}${already}.`);
        },
      });
    },
    [afterWrite, analysisPrefs.auto, analysis, jobs, t, noteSkips],
  );

  // Analysis Lock: the GRID panel's lock, set from the list on every
  // selected track.
  const analysisLock = useCallback(
    (ids: readonly string[], on: boolean) => {
      if (ids.length === 0) return;
      void (async () => {
        const backend = await getBackend();
        try {
          for (const id of ids) await backend.edits.gridLock(id, on);
          report(`${on ? "Locked" : "Unlocked"} the analysis of ${ids.length} track${ids.length === 1 ? "" : "s"}.`);
        } catch (e) {
          refuse(e instanceof Error ? e.message : "The lock could not be set.");
        }
      })();
    },
    [report, refuse],
  );

  // Add To Playlist. Files the Explorer lists that the library does not hold
  // are imported first, as rekordbox's menu offers it over them [OBS 7,
  // Winrig 2026-10-08] and as a file dropped on a playlist already is.
  const addToPlaylist = useCallback(
    (playlist: string, ids: readonly string[]) => {
      if (ids.length === 0) return;
      addTracksTo(playlist, ids);
    },
    [addTracksTo],
  );

  const addToTagList = useCallback(
    (ids: readonly string[]) => {
      if (ids.length === 0) return;
      write(async (backend) => {
        await backend.edits.addToTagList([...ids]);
        return `Added ${ids.length} track${ids.length === 1 ? "" : "s"} to the Tag List.`;
      });
    },
    [write],
  );

  // Tracks of this library only: a stick's ids are its own, and a file the
  // Explorer lists is not a track yet.
  const canDropOnTagList = !readOnly && draggedTracks !== null && draggedTracks.sourceKind !== "device" && !hasLooseId(draggedTracks.ids);
  const addDraggedToTagList = useCallback(() => {
    const ids = draggedTracks?.ids;
    setDraggedTracks(null);
    if (ids) addToTagList(ids);
  }, [draggedTracks, addToTagList]);

  const reloadTag = useCallback(
    (ids: readonly string[]) => {
      if (ids.length === 0) return;
      write(async (backend) => {
        await backend.edits.reloadTags([...ids]);
        return `Tags reloaded on ${ids.length} track${ids.length === 1 ? "" : "s"}.`;
      });
    },
    [write],
  );

  // Asked first, as rekordbox asks. One Undo entry for the whole selection
  // (#508).
  const removeFromTagList = useCallback(
    async (ids: readonly string[], immediate = false): Promise<boolean> => {
      if (ids.length === 0) return false;
      const sure = await confirmListRemoval(t(
        "Are you sure you want to remove the selected track(s) from the Tag List?\nTrack(s) will be removed from the Tag Lists of all synced devices.",
      ), immediate);
      if (!sure) return false;
      return writeNow(async (backend) => {
        await backend.edits.removeFromTagList([...ids]);
        return `Removed ${ids.length} track${ids.length === 1 ? "" : "s"} from the Tag List.`;
      });
    },
    [confirmListRemoval, t, writeNow],
  );

  const reviewDirectExport = useCallback(async (backend: Backend, device: Device, selectedPlaylists: readonly string[] = []): Promise<DirectExportBinding | undefined> => {
    if (reviewingDirectExport.current) throw new Error(t("A device playlist review is already open."));
    reviewingDirectExport.current = true;
    try {
      const inspection = await backend.inspectDeviceCatalogs(device.path, true, device.volumeId);
      if (!inspection.migrationRevision || !inspection.migrationConflicts?.length) return undefined;
      const capture = await backend.playlistTreeSnapshot();
      const stillSelected = (nodes: readonly TreeNode[]) => selectedPlaylists.every(id => {
        const sourceId = id.startsWith(HISTORY_EXPORT_PREFIX) ? id.slice(HISTORY_EXPORT_PREFIX.length) : id;
        return nodes.some(node => node.id === sourceId);
      });
      const changed = () => new Error(t("The library changed while this export was waiting."));
      if (!capture.context || !stillSelected(capture.nodes)) throw changed();
      const catalogRevision = await new Promise<string | null>(resolve => setDirectMigration({ device, inspection, resolve }));
      setDirectMigration(null);
      if (catalogRevision === null) throw Object.assign(new Error(t("Export stopped.")), { kind: "cancelled" });
      const connected = await backend.listDevices();
      setDevices(connected);
      if (!connected.some(current => current.path === device.path && current.volumeId === device.volumeId)) {
        throw new Error(t("The selected USB device changed. Select it again."));
      }
      const snapshot = await backend.playlistTreeSnapshot();
      if (snapshot.context !== capture.context || !stillSelected(snapshot.nodes)) throw changed();
      return { volumeId: device.volumeId, libraryContext: capture.context, catalogRevision };
    } finally {
      reviewingDirectExport.current = false;
    }
  }, [t]);

  // Export Track: onto a connected stick, in no playlist.
  const exportTrackTo = useCallback(
    (path: string, ids: readonly string[]) => {
      if (ids.length === 0) return;
      const device = devices.find((d) => d.path === path);
      if (!device) {
        refuse(t("That device is no longer connected."));
        return;
      }
      const tracks = [...ids];
      const name = device.name;
      setPendingDeviceWrites((count) => count + 1);
      report(`Writing ${ids.length} track${ids.length === 1 ? "" : "s"} to ${name}…`);
      void (async () => {
        try {
          const backend = await getBackend();
          const binding = await reviewDirectExport(backend, device);
          const args = binding ? [binding] as const : [] as const;
          const written = await backend.exportTracksToDevice(tracks, path, stickDefaults, compatibilityFormat, xdjR1Support, ...args);
          report(exportSummary(name, written, t));
          setDevices(await backend.listDevices());
        } catch (e) {
          if (e && typeof e === "object" && "kind" in e && e.kind === "cancelled" || e instanceof Error && e.message === "Export stopped.") report("Export stopped.");
          else refuse(e instanceof Error ? e.message : "That export could not be written.");
        } finally {
          setPendingDeviceWrites((count) => count - 1);
        }
      })();
    },
    [devices, report, refuse, stickDefaults, compatibilityFormat, xdjR1Support, reviewDirectExport, t],
  );

  // Tracks dropped on a stick in the Devices tree: Export Track to it, as
  // rekordbox exports what is dragged there (manual 7.2.18 p. 108).
  const exportDraggedTo = useCallback(
    (path: string) => {
      const ids = draggedTracks?.ids;
      setDraggedTracks(null);
      if (ids && !hasLooseId(ids)) exportTrackTo(path, ids);
    },
    [draggedTracks, exportTrackTo],
  );

  // Export Loop As WAV: where to, then the loop's stretch of the track.
  const exportLoop = useCallback(
    (trackId: string, title: string, inMs: number, outMs: number) => {
      void (async () => {
        const backend = await getBackend();
        try {
          const frames = await backend.exportLoopWav(trackId, title, inMs, outMs);
          if (frames === null) return;
          report(`Loop written: ${((outMs - inMs) / 1000).toFixed(2)} s of ${title}.`);
        } catch (e) {
          refuse(e instanceof Error ? e.message : "The loop could not be written.");
        }
      })();
    },
    [report, refuse],
  );

  // What the track menu's Add To Playlist and Export Track offer: the
  // playlists under their folders, and the connected sticks.
  const menuPlaylists = useMemo(() => {
    // Folders' names accumulate down the tree, which is in order, so a
    // playlist's container has been named by the time it is reached.
    const names = new Map<string, string>();
    const out: { id: string; name: string }[] = [];
    for (const node of tree) {
      if (node.kind !== "playlist" && node.kind !== "folder") continue;
      const above = names.get(containerOf(tree, node)) ?? "";
      const name = above === "" ? node.name : `${above} › ${node.name}`;
      names.set(node.id, name);
      if (node.kind === "playlist") out.push({ id: node.id, name });
    }
    return out;
  }, [tree]);
  const menuDevices = useMemo(() => devices.map((d) => ({ id: d.path, name: d.name })), [devices]);

  // Asked first, as rekordbox asks, though Edit › Undo can bring them back.
  const removeTracksFromPlaylist = useCallback(
    async (playlist: string, ids: readonly string[], immediate = false): Promise<boolean> => {
      if (ids.length === 0) return false;
      const sure = await confirmListRemoval(t(
        "Are you sure you want to remove the selected track(s) from the playlist?\nTrack(s) will be removed from the playlists of all synced devices.",
      ), immediate);
      if (!sure) return false;
      return writeNow(async (backend) => {
        await backend.edits.removeTracksFromPlaylist(playlist, [...ids]);
        return `Removed ${ids.length} track${ids.length === 1 ? "" : "s"}.`;
      });
    },
    [confirmListRemoval, t, writeNow],
  );
  const removeFromPlaylist = useCallback(
    (ids: readonly string[], immediate?: boolean): Promise<boolean> => {
      if (spec.source.kind !== "playlist") return Promise.resolve(false);
      return removeTracksFromPlaylist(spec.source.id, ids, immediate);
    },
    [removeTracksFromPlaylist, spec.source],
  );

  const revealTrack = useCallback((row: RowDto) => {
    void (async () => {
      const backend = await getBackend();
      try {
        await backend.revealTrack(row.id);
      } catch (e) {
        refuse(e instanceof Error ? e.message : "That file could not be shown.");
      }
    })();
  }, [refuse]);

  // Ordinary action notes expire. A direct export failure stays readable
  // until another action replaces it, with its existing link to the log.
  useEffect(() => {
    if (note === null || note.busy || note.persistent) return;
    const timer = setTimeout(() => setNote(null), note.failed ? 10000 : 4000);
    return () => {
      clearTimeout(timer);
    };
  }, [note]);

  // Analysis writes the result to the library, so it is refused the way any
  // other write is while rekordbox holds the file or the library is protected.
  // The message names the real cause, as every other write refusal does.
  const refuseAnalysis = useEventCallback(() => refuse(refusal(advancedPrefs.protectLibrary)));
  const [analysisSelection, setAnalysisSelection] = useState<{
    tracks: readonly QueueItem[];
    focus: BrowserFocus;
  } | null>(null);
  const closeAnalysis = () => {
    if (browserFocus() === null && analysisSelection !== null) setBrowserFocus(analysisSelection.focus);
    setAnalysisSelection(null);
  };
  /** Capture either browser's selection before opening the settings dialog. */
  const analyseTracks = useEventCallback((tracks: readonly { id: string; title: string }[]) => {
    if (tracks.length === 0) return;
    if (readOnly) {
      refuseAnalysis();
      return;
    }
    const selection = { tracks: tracks.map(({ id, title }) => ({ id, title })), focus: browserFocus() };
    setAnalysisSelection(current => current ?? selection);
  });
  const analyseSelection = useEventCallback(() => analyseTracks(selectedTracks));
  const reportSubSelection = useCallback((tracks: { id: string; title: string }[], source?: ViewSpec["source"]) => {
    setInfoSelection([tracks.map((t) => t.id), source?.kind === "device" ? source : tracks.some(track => track.id.startsWith("file:")) ? null : undefined]);
  }, []);
  const reportMainSelection = useCallback((tracks: { id: string; title: string }[], source?: ViewSpec["source"]) => {
    setSelectedTracks(tracks);
    reportSubSelection(tracks, source);
  }, [reportSubSelection]);
  /** Configure one track: the deck's own, from its menu. */
  const analyseOne = useCallback(
    (id: string, title: string) => {
      if (readOnly) {
        refuseAnalysis();
        return;
      }
      setAnalysisSelection({ tracks: [{ id, title }], focus: browserFocus() });
    },
    [readOnly, refuseAnalysis],
  );
  // Once, at launch, with Auto Analysis on: rekordbox asks "Auto Analysis is
  // starting." before it analyses the Collection tracks it never analysed.
  const [autoAnalysis, setAutoAnalysis] = useState<UnanalysedTracks | null>(null);
  const autoAnalysisAsked = useRef(false);
  useEffect(() => {
    if (autoAnalysisAsked.current || !sessionReady || summary === null) return;
    autoAnalysisAsked.current = true;
    void getBackend()
      .then(backend => autoAnalysisOffer(backend, { auto: analysisPrefs.auto, readOnly }))
      .then(setAutoAnalysis)
      .catch(() => {
        // No prompt is the quiet outcome; analysis is still there on demand.
      });
  }, [sessionReady, summary, analysisPrefs.auto, readOnly]);
  const startAutoAnalysis = useEventCallback(async (offer: UnanalysedTracks, settings: AnalysisChoice) => {
    setAutoAnalysis(null);
    if (readOnly) {
      refuseAnalysis();
      return;
    }
    // Gathered before queueing, so stopping the run cannot be undone by a
    // page arriving after it.
    const tracks = [...offer.tracks];
    try {
      await takeRemainingPages(await getBackend(), offer.next, page => tracks.push(...page));
    } catch {
      // Analyse what was found; the rest is offered again at the next launch.
    }
    analysis.add(tracks, settings);
  });

  // Import from a picker: files (Import) or whole folders (Import Folder). Both
  // land the same way — pick, import, refresh the tree, queue Auto Analysis —
  // so the only difference is which native picker opens and the status wording.
  const runImport = useCallback(
    async (choosing: string, pick: (backend: Backend) => Promise<ImportReport | null>) => {
      report(choosing);
      try {
        const backend = await getBackend();
        const imported = await pick(backend);
        if (imported === null) {
          setNote(null);
          return;
        }
        const total = imported.imported + imported.skipped.length;
        const already = imported.existing.length > 0 ? `; ${imported.existing.length} already in the library` : "";
        noteSkips(imported.skipped);
        report(`Imported ${imported.imported} of ${total} files${skippedTail(imported.skipped)}${already}.`);
        await refreshPlaylistTree(backend);
        // Auto Analysis in Preferences: what just landed goes straight into
        // the queue, as rekordbox does unless told not to.
        if (analysisPrefs.auto && imported.tracks.length > 0) analysis.add(imported.tracks);
      } catch (e) {
        refuse(e instanceof Error ? e.message : "Those files could not be imported.");
      }
    },
    [report, refuse, analysisPrefs.auto, analysis, noteSkips, refreshPlaylistTree],
  );

  const importFromMenu = useCallback(
    () => runImport("Choosing files to import…", (backend) => backend.importFiles()),
    [runImport],
  );

  const importFolderFromMenu = useCallback(
    () => runImport("Choosing a folder to import…", (backend) => backend.importFolder()),
    [runImport],
  );

  // File > Import rekordbox xml / iTunes Library. The small import helpers
  // share the already lazy main window chunk to avoid separate wrappers.
  const importXmlFromMenu = useCallback(async (source: "rekordbox" | "itunes" = "rekordbox") => {
    await importCollection(source, t, setNote, async (backend, imported) => {
      await refreshPlaylistTree(backend);
      if (analysisPrefs.auto && imported.tracks.length > 0) analysis.add(imported.tracks);
    });
  }, [t, analysisPrefs.auto, analysis, refreshPlaylistTree]);

  const exportXmlFromMenu = useCallback(async () => {
    report("Choosing where to write the XML…");
    try {
      const backend = await getBackend();
      const written = await backend.exportXml();
      if (written === null) {
        setNote(null);
        return;
      }
      report(`Wrote ${written.toLocaleString()} tracks and the playlists as XML.`);
    } catch (e) {
      refuse(e instanceof Error ? e.message : "The XML could not be written.");
    }
  }, [report, refuse]);

  // A menu item, by id. The shell sends the id and nothing else; what it
  // means, and whether it is allowed right now, is decided in one place —
  // and the keyboard reaches it the same way on the platforms where the
  // webview keeps the accelerators from the native menu.
  const analysisDialogOpen = useEventCallback(() => analysisSelection !== null || autoAnalysis !== null);
  const runMenu = useCallback((id: string) => {
    // Native menus can still dispatch while the browser is inert under a dialog.
    if (missingFilesOpen || document.querySelector("dialog[data-relocate-progress][open]")) return;
    if (id === "missing" && repairingFromBrowser.current) return;
    if (id === "undo" || id === "redo") {
      const action = id;
      const canRunLibrary = action === "undo" ? editHistory.canUndo : editHistory.canRedo;
      // Text fields keep WebKit's own history, and an armed grid editor owns
      // its labelled history. Otherwise the latest reversible library edit is
      // the app-level action.
      if (!isTyping(document.activeElement) && !hasEditHistory(action) && canRunLibrary) {
        runLibraryHistory(action);
        return;
      }
      runEditHistory(id);
      return;
    }
    // Retire choices when their owning library/browser changed before delivery.
    const menuState = { focus: browserFocus(), ...menuBarState() };
    menuBarTargets(menuState);
    const outcome = resolveMenu(id, readOnly, advancedPrefs.protectLibrary);
    if (!outcome) return;
    if ("refused" in outcome) {
      refuse(outcome.refused);
      return;
    }
    if (outcome.action === "import") {
      void importFromMenu();
      return;
    }
    if (outcome.action === "import-folder") {
      void importFolderFromMenu();
      return;
    }
    if (outcome.action === "import-xml") {
      void importXmlFromMenu();
      return;
    }
    if (outcome.action === "import-itunes") {
      void importXmlFromMenu("itunes");
      return;
    }
    if (outcome.action === "export-xml") {
      void exportXmlFromMenu();
      return;
    }
    if (outcome.action === "info") {
      setInfoOpen((open) => !open);
      setMyTagOpen(false);
      return;
    }
    if (outcome.action === "locate-loaded") {
      locateLoadedTrack();
      return;
    }
    if (outcome.action === "bar-command" && outcome.item) {
      // Track and Playlist items use the same command as their other entry
      // points, scoped to the tree or list on the focused browser side.
      const analyze = outcome.item.action === "analyseSelection";
      if (analyze && analysisDialogOpen()) return;
      if ((analyze || outcome.item.browserSide !== undefined) && !menuBarEnabled({ ...menuState, has: hasCommand })[outcome.item.id]) return;
      runCommand(outcome.item.action, { scope: outcome.item.browserSide ?? menuBarSide(menuState.focus), ...(outcome.item.target === undefined ? {} : { target: outcome.item.target }) });
      return;
    }
    if (outcome.action === "sub") {
      setSubOpen((open) => !open);
      return;
    }
    if (outcome.action === "report-bug") { openReport(); return; }
    if (outcome.action === "tempo-slider") {
      prefs.update("view", { tempoSlider: !viewPrefs.tempoSlider });
      return;
    }
    if (outcome.action === "updates") {
      checkForUpdates(true);
      return;
    }
    if (outcome.action.startsWith("layout-")) {
      changeLayout(asLayout(outcome.action.slice("layout-".length)));
      return;
    }
    if (outcome.action === "missing") {
      void showMissingFiles().catch(() => {});
      return;
    }
    if (outcome.action === "duplicates") {
      setDuplicatesOpen(true);
      return;
    }
    openPreferences("view");
  }, [
    readOnly, advancedPrefs.protectLibrary, importFromMenu, importFolderFromMenu, importXmlFromMenu, exportXmlFromMenu, refuse,
    openPreferences, checkForUpdates, prefs, viewPrefs.tempoSlider, openReport,
    editHistory, runLibraryHistory, missingFilesOpen, showMissingFiles, analysisDialogOpen, changeLayout,
  ]);

  // The Track and Playlist menus' greyed items, worked out from the focus
  // and what the lists and trees report, and sent on whenever they change.
  useEffect(() => {
    const sent: Record<string, boolean> = {};
    let sentTargets: ReturnType<typeof menuBarTargets> | undefined;
    let queued = false;
    const push = () => {
      queued = false;
      const state = { focus: browserFocus(), ...menuBarState() };
      const targets = menuBarTargets(state);
      if (!sentTargets || Object.keys(targets).some(id => sentTargets?.[id] !== targets[id])) {
        sentTargets = targets;
        void getBackend().then(backend => backend.setMenuTargets(targets)).catch(() => { sentTargets = undefined; });
      }
      const enabled = menuBarEnabled({
        focus: browserFocus(),
        ...menuBarState(),
        has: hasCommand,
      });
      const changed: Record<string, boolean> = {};
      for (const [id, on] of Object.entries(enabled)) {
        if (sent[id] !== on) changed[id] = on;
      }
      if (Object.keys(changed).length === 0) return;
      Object.assign(sent, changed);
      void getBackend().then((backend) => backend.setMenuEnabled(changed)).catch(() => undefined);
    };
    const schedule = () => {
      if (queued) return;
      queued = true;
      queueMicrotask(push);
    };
    const stopFollowing = followBrowserFocus(window);
    const stopFocus = onBrowserFocus(schedule);
    const stopState = onMenuBarState(schedule);
    schedule();
    return () => {
      stopFollowing();
      stopFocus();
      stopState();
    };
  }, []);

  // Native menu clicks. Subscribe once with a stable callback: re-subscribing
  // whenever runMenu changed (every edit-history update) left a gap between
  // unsubscribing and the async resubscribe in which a click was dropped.
  const onMenuItem = useEventCallback(runMenu);
  useEffect(() => {
    let stop: (() => void) | undefined;
    let cancelled = false;
    void (async () => {
      const backend = await getBackend();
      if (!cancelled) stop = backend.onMenu(onMenuItem);
    })();
    return () => {
      cancelled = true;
      stop?.();
    };
  }, [onMenuItem]);

  // The keyboard: the shell's own shortcuts, and the menu accelerators the
  // webview keeps from the native menu on Windows.
  const keyOverrides = keyMap(prefs.preferences.keyboard);
  /** The level Mute took the master down from, while it is muted. */
  const mutedFrom = useRef<number | null>(null);
  // The shell's own commands (see `src/lib/commands.ts`), shared with its shortcuts.
  useCommands({
    // A knob reading a step: rekordbox's command + F12 and F11.
    volumeUp: () => {
      const gain = stepMasterGain(master.level, 1);
      if (gain > 0) mutedFrom.current = null;
      master.setLevel(gain);
      return true;
    },
    volumeDown: () => {
      const gain = stepMasterGain(master.level, -1);
      if (gain > 0) mutedFrom.current = null;
      master.setLevel(gain);
      return true;
    },
    // Mute remembers where the knob was, and a second press puts it back.
    mute: ({ repeat }) => {
      if (repeat) return true;
      const next = toggleMute(master.level, mutedFrom.current);
      const changed = next.gain !== master.level || next.mutedFrom !== mutedFrom.current;
      mutedFrom.current = next.mutedFrom;
      if (changed) master.setLevel(next.gain);
      return true;
    },
    // The zoom cluster's buttons, for every deck on screen: none when the
    // layout is the full browser, which has no waveform to zoom.
    zoomIn: () => { if (deckCount(layout) === 0) return false; zoomBoth(-1); return true; },
    zoomOut: () => { if (deckCount(layout) === 0) return false; zoomBoth(1); return true; },
    zoomReset: () => { if (deckCount(layout) === 0) return false; resetZoom(); return true; },
    focusSearch: () => {
      searchRef.current?.focus();
      searchRef.current?.select();
      return true;
    },
    // Escape in an empty box should blur rather than do nothing, so the next
    // arrow key reaches the track list.
    clearSearch: () => {
      if (query === "") searchRef.current?.blur();
      else setQuery("");
      return true;
    },
  });
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      // The native menu's accelerators, on the platforms where a keystroke
      // in the webview never reaches them (see `menuAccelerator`).
      const item = menuAccelerator(event, platform, releasedMenus);
      if (item !== null) {
        // Let the webview keep its own text history for keyboard commands.
        if ((item === "undo" || item === "redo") && isTyping(event.target as HTMLElement | null)) return;
        event.preventDefault();
        runMenu(item);
        return;
      }
      const action = dispatch(event, platform, event.target as HTMLElement | null, keyOverrides);
      // Only the shell's own commands are run and swallowed here; movement
      // and selection live in the table and the deck keys in the decks, which
      // listen for themselves, and everything else falls through to the
      // browser and the OS.
      if (action === null || event.defaultPrevented) return;
      const bar = menuBarAction(action);
      if (bar) {
        const live = menuBarEnabled({ focus: browserFocus(), ...menuBarState(), has: hasCommand });
        if (!live[bar.id]) return;
        runMenu(bar.id);
        event.preventDefault();
        return;
      }
      if (!SHELL_COMMANDS.has(action)) return;
      if (!runCommand(action, { repeat: event.repeat })) return;
      // Escape keeps its default, so whatever else it closes still closes.
      if (action !== "clearSearch") event.preventDefault();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [platform, runMenu, keyOverrides, releasedMenus]);

  // The Preferences window asking for what only this window holds.
  useEffect(() => {
    let stop: (() => void) | undefined;
    let live = true;
    void getBackend().then((backend) => {
      if (!live) return;
      stop = backend.onPreferencesReset((what) => {
        if (what === "columns") {
          cols.reset();
        } else {
          setTreeWidth(clampWidth(305, bounds()));
          setSubWidth(DEFAULT_SUB_WIDTH);
          setSubTreeWidth(DEFAULT_SUB_TREE_WIDTH);
          setSubHeight(DEFAULT_SUB_HEIGHT);
          setInfoWidth(null);
          setMyTagWidth(null);
        }
      });
    });
    return () => {
      live = false;
      stop?.();
    };
  }, [cols, bounds]);

  const refreshDevices = useCallback(() => {
    void (async () => {
      const backend = await getBackend();
      setDevices(await backend.listDevices());
    })();
  }, []);

  const ejectDeviceFromTree = useCallback(async (node: TreeNode) => {
    const path = devicePath(node.id);
    if (!path || ejectingDeviceRef.current || syncing || exportRunning) return;
    ejectingDeviceRef.current = true;
    setEjectingDeviceId(node.id);
    try {
      const backend = await getBackend();
      const device = devices.find((candidate) => candidate.path === path);
      if (!device) return;
      await backend.ejectDevice(path, device.volumeId);
      // Leave the device view before removing the row. This also keeps the
      // disconnect watcher from reporting an intentional eject as a loss.
      setSelectedNode((current) => current?.id === node.id
        ? tree.find((item) => item.kind === "allTracks") ?? tree[0] ?? null
        : current);
      setDevices((current) => current.filter((device) => device.path !== path));
      report(`${node.name} safely ejected.`);
    } catch (error) {
      refuse(error instanceof Error ? error.message : `${node.name} could not be ejected.`);
    } finally {
      ejectingDeviceRef.current = false;
      setEjectingDeviceId(null);
    }
  }, [devices, syncing, exportRunning, tree, report, refuse]);

  // A stick renamed while the panel is open moves to another mount point on
  // macOS, so the node that was selected names a path that no longer
  // exists. The medium is still the same volume, so the selection follows it
  // to its new name rather than dropping back to the track list, and the
  // status bar says what happened. Checked when the window regains focus —
  // the rename happened in the Finder, so focus is the moment it can have
  // changed — and never on a timer.
  useEffect(() => {
    let live = true;
    const onFocus = () => {
      void getBackend()
        .then((backend) => backend.listDevices())
        .then((volumes) => {
          if (live) setDevices(volumes);
        })
        .catch(() => {
          // A failed listing leaves the last one standing.
        });
    };
    window.addEventListener("focus", onFocus);
    return () => {
      live = false;
      window.removeEventListener("focus", onFocus);
    };
  }, []);
  const previousDevices = useRef<readonly Device[]>([]);
  useEffect(() => {
    const before = previousDevices.current;
    previousDevices.current = devices;
    const path = selectedNode ? devicePath(selectedNode.id) : null;
    if (path === null || devices.some((device) => device.path === path)) return;
    // Only a stick this session has seen can be said to have moved or gone;
    // a device id restored from a previous run just falls back quietly.
    if (!before.some((device) => device.path === path)) return;
    const moved = renamedDevice(devices, path, before);
    if (moved) {
      setSelectedNode({ id: deviceId(moved.device), name: moved.device.name, kind: "device", depth: 0 });
      report(`${moved.oldName} is now ${moved.device.name}.`);
    } else {
      report(`${selectedNode?.name ?? "The device"} is no longer connected.`);
    }
    // Only the device list changing can move a selected device; the node
    // itself is what is being corrected here.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [devices]);

  // Refresh connected devices without starting an export.
  useEffect(() => {
    let stop: (() => void) | undefined;
    let live = true;
    void (async () => {
      const backend = await getBackend();
      if (!live) return;
      stop = backend.onDevicesChanged(() => {
        void (async () => {
          const after = await backend.listDevices().catch(() => null);
          if (after === null || !live) return;
          setDevices(after);
        })();
      });
    })();
    return () => {
      live = false;
      stop?.();
    };
  }, []);

  // Devices join the tree as nodes so the Devices section renders through the
  // same path as every other section, and the Explorer's folders after them.
  const explorer = useExplorer();
  // View › Layout in Preferences decides whether All Tracks heads the
  // playlists and whether the Explorer is there at all; the rail dims a
  // section with nothing in it, so a hidden Explorer reads as empty.
  const treeNodes = useMemo(
    () => [
      ...(viewPrefs.allTracks ? tree : tree.filter((node) => node.kind !== "allTracks")),
      ...deviceLibraries.nodes,
      ...(viewPrefs.explorer ? explorer.nodes : []),
    ],
    [tree, deviceLibraries.nodes, explorer.nodes, viewPrefs.allTracks, viewPrefs.explorer],
  );
  // A lazy row was opened: a stick reads its libraries, a folder on disk
  // its subfolders.
  const expandNode = useCallback(
    (node: TreeNode, openedByUser?: boolean) => (node.kind === "device" ? deviceLibraries.expand(node, openedByUser) : explorer.expand(node)),
    [deviceLibraries, explorer],
  );

  const deviceBusy = syncing || exportRunning || ejectingDeviceId !== null;
  useEffect(() => {
    setSelectedNode((selected) => {
      const ref = selected && parseDeviceNodeId(selected.id);
      if (!ref) return selected;
      const current = deviceLibraries.nodes.find((node) => node.id === selected.id);
      if (current) return current;
      // A successful read can confirm deletion. A missing row during a
      // failed read or a volume change cannot make that decision.
      if (!deviceLibraries.loadedPaths.has(ref.path)) return selected;
      const heading = deviceNodeId({ ...ref, role: "playlists", id: "0" });
      return deviceLibraries.nodes.find((node) => node.id === heading)
        ?? deviceLibraries.nodes.find((node) => devicePath(node.id) === ref.path)
        ?? selected;
    });
  }, [deviceLibraries.nodes, deviceLibraries.loadedPaths]);
  // `said` is the note once it is done, from how many entries changed.
  const editDevice = useCallback(
    async (node: TreeNode, edit: DevicePlaylistEdit, said: (changed: number) => string) => {
      const ref = parseDeviceNodeId(node.id);
      if (!ref) return;
      const liveNode = treeNodes.find((candidate) => candidate.id === node.id);
      if (!liveNode || !canEditDeviceNode(liveNode) || !canEditDeviceNode(node)) {
        refuse(t("Review the device catalogs before editing its playlists."));
        return;
      }
      if (deviceBusy) {
        refuse(t("Wait for the device to finish before changing its playlists."));
        return;
      }
      try {
        const result = await deviceLibraries.edit(ref.path, ref.format, edit, node.deviceEditRevision);
        if (result.changed > 0) report(said(result.changed));
        return result.changed > 0;
      } catch (e) {
        refuse(t(errorMessage(e)));
      }
    },
    [deviceLibraries, deviceBusy, report, refuse, t, treeNodes],
  );
  const moveBrowserNode = useCallback((node: TreeNode, parent: string, index: number) => {
    const source = parseDeviceNodeId(node.id);
    if (!source) {
      moveNode(node, parent, index);
      return;
    }
    const target = parseDeviceNodeId(parent);
    if (!source.logical || !target?.logical || target.path !== source.path || target.format !== source.format) return;
    void editDevice(node, { kind: "move", id: source.id, parent: target.id, index }, () => t("Moved {name}.", { name: node.name }));
  }, [editDevice, moveNode, t]);
  const addDraggedToDevice = useEventCallback((node: TreeNode) => {
    const drag = draggedTracks;
    setDraggedTracks(null);
    const ref = parseDeviceNodeId(node.id);
    if (!drag || node.kind !== "devicePlaylist" || !ref) return;
    if (!canEditDeviceNode(node)) {
      refuse(t("Review the device catalogs before editing its playlists."));
      return;
    }
    if (deviceBusy) {
      refuse(t("Wait for the device to finish before changing its playlists."));
      return;
    }
    setPendingDeviceWrites((count) => count + 1);
    void (async () => {
      try {
        // Resolve off-screen selections and repeated rows before checking
        // duplicates or sending any write to the stick.
        const ids = await (drag.orderedIds ?? drag.ids);
        const backend = await getBackend();
        if (drag.sourceKind === "folder" && ids.some((id) => id.startsWith("file:"))) {
          const result = await backend.devicePlaylistAddFiles(ref.path, ref.format, ref.id, ids, {
            xdjR1Support, keyDisplay: viewPrefs.keyDisplay,
            ...(node.deviceEditRevision ? { revision: node.deviceEditRevision } : {}),
          });
          if (result.changed > 0) report(t("Added to {name}.", { name: node.name }));
          await deviceLibraries.refresh(ref.path);
          setDevices(await backend.listDevices());
          return;
        }
        const edit = drag.sourceKind === "device"
          ? await (async () => {
            const tracks = [...ids];
            const held = await backend.devicePlaylistDuplicates(ref.path, ref.format, ref.id, tracks);
            const duplicates = await askDuplicates(held.length, tracks.length, node.name);
            return duplicates === null ? null : { kind: "add" as const, playlist: ref.id, tracks, duplicates };
          })()
          : await prepareDevicePlaylistDrop(
            backend, ref.path, ref.format, ref.id, ids, stickDefaults, compatibilityFormat,
            askDuplicates, node.name, xdjR1Support,
            node.deviceEditRevision ? async (duplicates) => {
              const revision = node.deviceEditRevision;
              if (!revision) return;
              const result = await backend.devicePlaylistAddCollection(ref.path, ref.format, ref.id, ids, {
                revision, duplicates, compatibilityFormat, xdjR1Support,
              });
              if (result.changed > 0) report(t("Added to {name}.", { name: node.name }));
              await deviceLibraries.refresh(ref.path);
              setDevices(await backend.listDevices());
            } : undefined,
          );
        if (edit === null) return;
        if (edit.tracks.length === 0) return;
        const result = await deviceLibraries.edit(ref.path, ref.format, edit, node.deviceEditRevision);
        if (result.changed > 0) report(t("Added to {name}.", { name: node.name }));
        // Export Track can add loose files before the playlist edit. Re-read
        // both the volume list and the playlist tree after the full operation.
        setDevices(await backend.listDevices());
      } catch (error) {
        refuse(error instanceof Error ? t(error.message) : t("The device library could not be changed."));
      } finally {
        setPendingDeviceWrites((count) => count - 1);
      }
    })();
  });
  const createOnDevice = useCallback(
    (parent: TreeNode, folder: boolean) => {
      const at = deviceParentFor(parent);
      if (at === null) return;
      // rekordbox's own names for a new one [OBS 7.2.14, Winrig 2026-10-08],
      // in the interface's language as rekordbox's are.
      const name = folder ? t("Untitled Folder") : t("Untitled Playlist");
      void editDevice(parent, { kind: "create", parent: at, name, folder }, () => t("Created {name}.", { name }));
    },
    [editDevice, t],
  );
  const renameOnDevice = useCallback(
    (node: TreeNode, name: string) => {
      const ref = parseDeviceNodeId(node.id);
      if (ref) void editDevice(node, { kind: "rename", id: ref.id, name }, () => t("Renamed to {name}.", { name }));
    },
    [editDevice, t],
  );
  // Asked first, in rekordbox's own words [OBS 7.2.14, `rekordbox-19`]: a
  // stick's playlists have no undo here. The tracks stay on the stick.
  const deleteOnDevice = useCallback(
    (node: TreeNode) => {
      const ref = parseDeviceNodeId(node.id);
      if (!ref) return;
      void (async () => {
        const folder = node.kind === "deviceFolder";
        const ask = ref.logical
          ? t(folder ? "Delete {name} and its playlists from this device?" : "Delete {name} from this device?", { name: node.name })
          : `${t(folder ? DEVICE_ASKS.deleteFolder : DEVICE_ASKS.deletePlaylist)}\n\n'${node.name}'`;
        if (!(await confirmRemoval(ask))) return;
        // The selection stays in the Devices tree, on the library's
        // Playlists heading, rather than leaving the section.
        if (await editDevice(node, { kind: "delete", id: ref.id }, () => t("Deleted {name}.", { name: node.name }))) {
          const heading = deviceNodeId({ ...ref, role: "playlists", id: "0" });
          setSelectedNode((current) => current?.id === node.id ? treeNodes.find((n) => n.id === heading) ?? null : current);
        }
      })();
    },
    [editDevice, treeNodes, t, confirmRemoval],
  );
  // Import Playlist over a stick's playlist: a playlist at the end of the
  // collection's top level with the stick's entries, as rekordbox's Devices
  // tree imports one. The stick is only read. A track the collection does
  // not have is handled as Preferences › Advanced says: copied to
  // PioneerDJ/Imported from Device (the default), asked about with
  // rekordbox's own question [static, rekordbox 7.2.19
  // `import_from_d_ask_file_copy` @0x1001dc94c], left out, or the import
  // is cancelled. The notes are rekordbox's own where it has one: its
  // report when the name was taken [static, rekordbox 7.2.11 macOS,
  // `importFromDeviceReportWindow` @0x10018b1ec] and its older device
  // import's refusal when no track is in the collection
  // (`importDevicePlaylistLegacy` @0x1016689bc).
  // Change… in the question picks another folder for the copies, as
  // rekordbox's does [static, 7.2.19 `importFromDeviceCopySettingWindow::
  // buttonClicked` @0x1001d802c]: the plan is asked again for that folder's
  // free space, and OK copies there.
  const [copyPrompt, setCopyPrompt] = useState<{
    id: number;
    plan: DevicePlaylistImportPlan;
    choose: (signal: AbortSignal) => Promise<{ plan: DevicePlaylistImportPlan; destination: string } | null>;
    settle: (destination: string | null | false) => void;
  } | null>(null);
  const askImportActive = useRef(false);
  const copyPromptId = useRef(0);
  const importFromDevice = useCallback(
    (node: TreeNode) => {
      const ref = parseDeviceNodeId(node.id);
      if (!ref) return;
      const preference = advancedPrefs.deviceImportMissing;
      const ask = preference === "ask";
      // The first plan can be pending before a dialog blocks another click.
      if (ask && askImportActive.current) return;
      if (ask) askImportActive.current = true;
      void (async () => {
        try {
          const backend = await getBackend();
          const missing: DeviceImportMissing = ask ? "copy" : preference;
          let destination: string | null = null;
          if (ask) {
            const plan = await backend.devicePlaylistImportPlan(ref.path, ref.format, ref.id);
            if (plan.files > 0) {
              const choose = async (signal: AbortSignal) => {
                const picked = await backend.pickFolder(t("Music file copy destination:"));
                if (!picked || signal.aborted) return null;
                const plan = await backend.devicePlaylistImportPlan(ref.path, ref.format, ref.id, picked);
                return { plan, destination: picked };
              };
              const id = ++copyPromptId.current;
              const answer = await new Promise<string | null | false>((settle) => setCopyPrompt({ id, plan, choose, settle }));
              setCopyPrompt(null);
              if (answer === false) return;
              destination = answer;
            }
          }
          const result = await backend.devicePlaylistImport(ref.path, ref.format, ref.id, missing, destination);
          if (result.cancelled) {
            refuse(`${t("Cannot import the playlist:")} ${result.name} ${result.missing === 1
              ? t("{count} track is not in the collection.", { count: result.missing })
              : t("{count} tracks are not in the collection.", { count: result.missing })}`);
            return;
          }
          if (result.id === null) {
            refuse(`${t("Cannot import the playlist:")} ${result.name} ${t("All songs in the list do not exist in Collection or the list is empty.")}`);
            return;
          }
          const said = [
            result.renamed
              ? `${t("Playlist name was changed because there was a playlist with the same name in your collection.")} "${result.name}"`
              : t("Imported {name}.", { name: result.name }),
          ];
          if (result.copied > 0 && destination !== null) {
            said.push(result.copied === 1
              ? t("Copied {count} music file to {folder}.", { count: result.copied, folder: destination })
              : t("Copied {count} music files to {folder}.", { count: result.copied, folder: destination }));
          } else if (result.copied > 0) {
            said.push(result.copied === 1
              ? t("Copied {count} music file to PioneerDJ/Imported from Device.", { count: result.copied })
              : t("Copied {count} music files to PioneerDJ/Imported from Device.", { count: result.copied }));
          } else if (missing === "matched" && result.missing > 0) {
            said.push(result.missing === 1
              ? t("{count} track is not in the collection and was left out.", { count: result.missing })
              : t("{count} tracks are not in the collection and were left out.", { count: result.missing }));
          }
          if (result.analysisFailed > 0) {
            said.push(result.analysisFailed === 1
              ? t("Could not import analysis for {count} track.", { count: result.analysisFailed })
              : t("Could not import analysis for {count} tracks.", { count: result.analysisFailed }));
          }
          await afterWrite(said.join(" "));
        } catch (e) {
          refuse(e instanceof Error ? t(e.message) : t("The playlist could not be imported."));
        } finally {
          if (ask) askImportActive.current = false;
        }
      })();
    },
    [afterWrite, refuse, t, advancedPrefs.deviceImportMissing],
  );
  // Tracks of the selected stick library, into one of its playlists or out
  // of the one open.
  const selectedDeviceRef = useMemo(
    () => (selectedNode && isDeviceLibraryKind(selectedNode.kind) ? parseDeviceNodeId(selectedNode.id) : null),
    [selectedNode],
  );
  const canReorderDevice = selectedNode?.kind === "devicePlaylist" && selectedNode.deviceAccess === "editable"
    && !readOnly && !deviceBusy && sortState.column === "trackNo" && !sortState.descending && query === "" && spec.filter === undefined;
  const reorderDeviceTracks = useCallback((node: TreeNode, order: readonly string[]) => {
    const ref = parseDeviceNodeId(node.id);
    if (!ref?.logical) return;
    void editDevice(node, { kind: "reorder", playlist: ref.id, tracks: [...order] }, () => t("Reordered {name}.", { name: node.name }));
  }, [editDevice, t]);
  // A stick's library open in the browser goes with the stick when it is
  // unplugged or ejected; the tree falls back as it does for the stick's row.
  // Only a stick this session has listed can be said to have gone: at
  // startup the list is still empty.
  const listedSticks = useRef<ReadonlyMap<string, string>>(new Map());
  useEffect(() => {
    const before = listedSticks.current;
    listedSticks.current = new Map(devices.map((device) => [device.path, device.volumeId]));
    if (selectedDeviceRef && before.has(selectedDeviceRef.path)
      && before.get(selectedDeviceRef.path) !== listedSticks.current.get(selectedDeviceRef.path)) {
      setSelectedNode(tree.find((item) => item.kind === "allTracks") ?? tree[0] ?? null);
    }
    // Only the device list going is a reason; the selection is what changes.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [devices]);
  const deviceMenuFor = useCallback((node: TreeNode | null) => {
    const ref = node ? parseDeviceNodeId(node.id) : null;
    if (!node || !ref) return undefined;
    const inPlaylist = node.kind === "devicePlaylist";
    const playlists = devicePlaylistsOf(treeNodes, ref.path, ref.format, !!ref.logical);
    return {
      playlists,
      inPlaylist,
      // Greyed while the stick is synced, exported or ejected, as the tree's
      // own edits are, rather than refused on the click.
      busy: deviceBusy || !canEditDeviceNode(node),
      // A track the playlist already holds is asked about first, as
      // rekordbox's Devices tree asks Add or Skip [OBS 7.2.14, Winrig
      // 2026-10-12, parity/issue-186 `rekordbox-11`]; the same question and
      // Preferences choice as the collection's playlists.
      onAdd: (playlist: string, ids: readonly string[]) => {
        const target = playlists.find((p) => p.id === playlist);
        const name = target?.name ?? "";
        const tracks = [...ids];
        void (async () => {
          try {
            const backend = await getBackend();
            const held = await backend.devicePlaylistDuplicates(ref.path, ref.format, playlist, tracks);
            const duplicates = await askDuplicates(held.length, tracks.length, name);
            if (duplicates === null) return;
            await editDevice(node, { kind: "add", playlist, tracks, duplicates }, () => t("Added to {name}.", { name }));
          } catch (error) {
            refuse(error instanceof Error ? error.message : t("The device library could not be changed."));
          }
        })();
      },
      // rekordbox's question names no count [OBS 7.2.14, `rekordbox-13`];
      // the note after it counts the entries that went. A track listed
      // twice is one row id here, so both copies are selected and go
      // together, as in the collection's playlists.
      onRemove: (ids: readonly string[]) => {
        if (!inPlaylist || ids.length === 0) return;
        void (async () => {
          const ask = ref.logical ? t("Remove the selected tracks from this device playlist?") : t(DEVICE_ASKS.removeTracks);
          if (!(await confirmRemoval(ask))) return;
          await editDevice(node, { kind: "remove", playlist: ref.id, tracks: [...ids] }, (changed) =>
            changed === 1 ? t("Removed {count} track.", { count: changed }) : t("Removed {count} tracks.", { count: changed }));
        })();
      },
    };
  }, [treeNodes, editDevice, deviceBusy, t, confirmRemoval, askDuplicates, refuse]);
  const deviceMenu = useMemo(() => deviceMenuFor(selectedNode), [deviceMenuFor, selectedNode]);
  const selectedDevice = useMemo(
    () => devices.find((device) => deviceId(device) === selectedNode?.id) ?? null,
    [devices, selectedNode],
  );
  const [duplicateDeviceRequest, setDuplicateDeviceRequest] = useState<Device | null>(null);
  const openDeviceDuplicateReview = useCallback((node: TreeNode) => {
    if (deviceBusy) return;
    const device = devices.find((current) => deviceId(current) === node.id);
    if (!device) return;
    setSelectedNode(node);
    setDuplicateDeviceRequest(device);
  }, [deviceBusy, devices]);
  const consumeDeviceDuplicateReview = useCallback(() => setDuplicateDeviceRequest(null), []);

  /**
   * Writes a playlist to a stick and says how it went, in the note and as
   * the returned summary; throws what went wrong, having said it. Shared by
   * the device panel and AppleScript's `export`.
   */
  const writeToDevice = useCallback(
    async (playlistIds: readonly string[], device: { name: string; path: string }, options: { retainFailure?: boolean; review?: Device } = {}): Promise<string> => {
      if (!playlistIds.length) return "";
      setPendingDeviceWrites((count) => count + 1);
      report(t("Writing to {device}…", { device: device.name }));
      let writeCompleted = false;
      try {
        const backend = await getBackend();
        const binding = options.review ? await reviewDirectExport(backend, options.review, playlistIds) : undefined;
        const args = binding ? [binding] as const : [] as const;
        let said = "";
        for (const playlistId of playlistIds) {
          writeCompleted = false;
          const written = await backend.exportPlaylist(playlistId, device.path, stickDefaults, deleteUnlistedMusic, compatibilityFormat, xdjR1Support, ...args);
          writeCompleted = true;
          said = exportSummary(device.name, written, t);
          report(said);
          setDevices(await backend.listDevices());
        }
        return said;
      } catch (e) {
        const said = e && typeof e === "object" && "kind" in e && e.kind === "cancelled" || e instanceof Error && e.message === "Export stopped."
          ? "Export stopped."
          : e instanceof Error ? e.message : "That export could not be written.";
        if (said === "Export stopped.") report(said);
        else if (options.retainFailure && !writeCompleted) setNote({ text: said, failed: true, persistent: true });
        else refuse(said);
        throw new Error(said, { cause: e });
      } finally {
        setPendingDeviceWrites((count) => count - 1);
      }
    },
    [report, refuse, stickDefaults, deleteUnlistedMusic, compatibilityFormat, xdjR1Support, reviewDirectExport, t],
  );

  const syncToDevice = useCallback(
    async (playlistId: string) => {
      if (!selectedDevice) return;
      // Said in the note already; nothing else to do with it here.
      await writeToDevice([playlistId], selectedDevice, { review: selectedDevice }).catch(() => undefined);
    },
    [selectedDevice, writeToDevice],
  );

  // AppleScript. The backend answers a script's reads itself; what it asks
  // of the window comes here and runs through the same callbacks the
  // controls use. See `src/lib/scripting.ts`.
  const scriptHandlers = useEventCallback((): Readonly<Record<string, ScriptHandler>> => ({
    "deck.load": async ({ deck, row }) => {
      const id: DeckId = deck === "b" ? "b" : "a";
      if (deckCount(layout) < deckNumber(id)) {
        throw new Error(`Deck ${deckNumber(id)} is not in this layout. Choose a layout with ${deckNumber(id)} players from the View menu.`);
      }
      const track = row as RowDto;
      loadTrack(id, track);
      await whenLoaded(id, track.id);
    },
    "deck.play": ({ deck }) => setPlaying(deck === "b" ? "b" : "a", true),
    "deck.pause": ({ deck }) => setPlaying(deck === "b" ? "b" : "a", false),
    "link.set": async ({ on }) => {
      const status = await setLinkOn(on === true);
      if (on === true && !status.on) throw new Error(status.problem ?? "LINK could not be turned on.");
    },
    "preferences.set": ({ path, value }) => {
      const next = withSetting(prefs.preferences, String(path), value);
      const [pane, field] = String(path).split(".") as [PreferencePane, string];
      prefs.update(pane, { [field]: (next[pane] as unknown as Record<string, unknown>)[field] });
      return next;
    },
    export: ({ playlist, device }) => {
      const to = device as { name: string; path: string };
      return writeToDevice([String(playlist)], to);
    },
    "library.importFolder": ({ path }) => {
      if (readOnly) throw new Error(refusal(advancedPrefs.protectLibrary));
      importDroppedPathsTo("playlists", [String(path)]);
    },
  }));
  useEffect(() => {
    let stop: (() => void) | undefined;
    let live = true;
    void getBackend().then((backend) => {
      if (live) stop = backend.serveScripts((request) => answer(scriptHandlers(), request));
    });
    return () => {
      live = false;
      stop?.();
    };
  }, [scriptHandlers]);
  // A script reads the preferences from the backend's copy, kept current here.
  useEffect(() => {
    void getBackend().then((backend) => backend.mirrorPreferences(prefs.preferences)).catch(() => undefined);
  }, [prefs.preferences]);
  // Exports draw uncoloured hot cues in this, as rekordbox's do.
  const hotCueColor = prefs.preferences.view.hotCueColor;
  useEffect(() => {
    void getBackend().then((backend) => backend.setHotCueColor(hotCueColor)).catch(() => undefined);
  }, [hotCueColor]);

  const exportPlaylistFile = useCallback((node: TreeNode, format: "m3u8" | "txt") => {
    void (async () => {
      const backend = await getBackend();
      report(`Choosing where to write ${node.name}…`);
      try {
        const written = await backend.exportPlaylistFile(node.id, node.name, format, node.kind);
        // Cancelled, or an empty list as M3U8: rekordbox writes no file for
        // zero rows [OBS static: `savePlaylistAsText` @0x1003144ec] and says nothing.
        if (written === null || (format === "m3u8" && written === 0)) {
          setNote(null);
          return;
        }
        report(`Wrote ${node.name} as ${format}: ${written} track${written === 1 ? "" : "s"}.`);
      } catch (e) {
        refuse(e instanceof Error ? e.message : "That file could not be written.");
      }
    })();
  }, [report, refuse]);

  // Export Playlist / Export Folder › a stick: the tree menu lists the
  // connected sticks, so the export goes straight to the one chosen.
  const exportPlaylist = useCallback((node: TreeNode, path: string) => {
    const device = devices.find((d) => d.path === path);
    if (!device) {
      refuse(t("That device is no longer connected."));
      return;
    }
    // The Playlists heading exports each top-level playlist and folder in
    // turn, through the same path as Export Folder; a failure stops the rest.
    const ids = node.kind === "collection"
      ? childrenOf(tree, TREE_ROOT).filter((n) => n.kind === "playlist" || n.kind === "smartPlaylist" || n.kind === "folder").map((n) => n.id)
      : [isHistorySession(tree, node) ? `${HISTORY_EXPORT_PREFIX}${node.id}` : node.id];
    // Said in the note already; nothing else to do with it here.
    void writeToDevice(ids, device, { retainFailure: true, review: device }).catch(() => undefined);
  }, [devices, refuse, t, tree, writeToDevice]);

  // The top of the current view, kept only to write the next start's opening
  // screen. The library itself still lives entirely in Rust.
  const [screen, setScreen] = useState<{ rows: RowDto[]; count: number }>({
    rows: restored.rows,
    count: restored.count,
  });
  const onFirstRows = useCallback((rows: RowDto[], count: number) => {
    setScreen({ rows, count });
  }, []);

  useEffect(() => {
    if (sessionReady) clearWaveformPreviewCache();
  }, [sessionReady]);

  useEffect(() => {
    if (!sessionReady || screen.rows.length === 0) return;
    void getBackend().then(backend => backend.rememberScreenAssets(
      screen.rows.map(row => row.id),
      waveformKindOf(viewPrefs.waveformColor, false),
    ));
  }, [sessionReady, screen.rows, viewPrefs.waveformColor]);

  // Written on every change rather than on exit: a window that is force-quit,
  // or a machine that loses power, still comes back where it was. It is a few
  // hundred bytes to localStorage, not something worth batching.
  useEffect(() => {
    if (!sessionReady) return;
    saveSession({
      treeWidth,
      selectedNodeId: selectedNode?.id ?? null,
      treeExpansion,
      sort: sortState,
      subSummarySort,
      infoOpen,
      myTagOpen,
      subOpen,
      filterOpen,
      // Only once the real library is up: storing the seed back over itself
      // would keep the first run's rows alive forever.
      tree: [...tree].slice(0, SEEDED_NODES),
      rows: screen.rows.slice(0, SEEDED_ROWS),
      count: screen.count,
      layout,
      subLayout,
      paletteOpen,
      palette,
      subWidth,
      subTreeWidth,
      subHeight,
      infoWidth,
      myTagWidth,
      trafficLight,
      artworkMode: savedArtworkMode,
      waveformZoom,
      jumpSize,
      dualControl: dual,
    });
  }, [sessionReady, treeWidth, selectedNode, treeExpansion, sortState, subSummarySort, infoOpen, myTagOpen, subOpen, filterOpen, tree, screen, layout, subLayout, paletteOpen, palette, subWidth, subTreeWidth, subHeight, infoWidth, myTagWidth, trafficLight, savedArtworkMode, waveformZoom, jumpSize, dual]);

  // The last screen, handed to the table until the backend answers. Dropped as
  // soon as the library is up, so a stale row cannot outlive its replacement —
  // and dropped when the library has failed, since a window that says the
  // library could not be opened must not go on showing last week's tracks
  // under that message (seen on a machine with no rekordbox at all).
  const seed = useMemo(
    () =>
      summary === null && loadError === null && missingLibrary === null && restored.rows.length > 0
        ? { count: restored.count, rows: restored.rows }
        : undefined,
    [summary, loadError, missingLibrary, restored.count, restored.rows],
  );

  // One place on the bar, written by whichever changed last, as in
  // rekordbox: the tracks picked in the open list, else its tally.
  const selectionText = statusBarListText(
    { picked: barShowsSelection, selected: selectedCount, totals: listTotals },
    t,
    viewPrefs.locale,
  );

  const tip = useTooltip();
  const openViewSettings = useCallback(() => openPreferences("view"), [openPreferences]);
  const ejectA = useCallback(() => { loadRequest.current.a++; setPlayerTrack(null); }, []);
  const ejectB = useCallback(() => { loadRequest.current.b++; setPlayerTrackB(null); }, []);
  const ejectDevice = useCallback((node: TreeNode) => { void ejectDeviceFromTree(node); }, [ejectDeviceFromTree]);
  const masterA = useCallback(() => setSyncMaster("a"), [setSyncMaster]);
  const masterB = useCallback(() => setSyncMaster("b"), [setSyncMaster]);
  const exportDeckTrack = useCallback((device: string, id: string) => exportTrackTo(device, [id]), [exportTrackTo]);
  const showInformation = useCallback((row: RowDto) => { loadRequest.current.a++; setPlayerTrack(row); setInfoOpen(true); setMyTagOpen(false); }, []);
  const toggleFilter = useCallback(() => setFilterOpen(was => !was), []);
  const filterBar = useMemo(() => <TrackFilter state={filterState} onChange={setFilterState}
    values={filterValues} masterBpmX100={masterBpmX100} owner={spec.source.kind === "device" ? spec.source : undefined} />, [filterState, filterValues, masterBpmX100, spec.source]);
  const subTree = useMemo(() => ({
    dragging: draggedTracks !== null, onDropTracks: addDraggedTo,
    canDropToDevicePlaylists: Boolean(draggedTracks), onDropDeviceTracks: addDraggedToDevice,
    draggingToDevice: draggedTracks !== null && !hasLooseId(draggedTracks.ids), onDropTracksOnDevice: exportDraggedTo,
    onImportFolderPlaylist: importExplorerFolder,
    onDropFiles: canDropCollectionFiles ? importDroppedFilesTo : undefined,
    onExport: exportPlaylist, exportDevices: menuDevices, onExportFile: exportPlaylistFile, onCreatePlaylist: createPlaylistIn,
    onCreateFolder: createFolderIn, onDeleteNode: deleteNode, onRenameNode: renameNode,
    onMoveNode: readOnly ? undefined : moveBrowserNode, onExpand: expandNode,
    deviceLibraryErrors: deviceLibraries.errors,
    showCounts: viewPrefs.playlistCounts,
    onCreateSmartPlaylist: createSmartPlaylistIn, onEditSmartPlaylist: editSmartPlaylist,
    onAddArtwork: addPlaylistArtwork, onAddToShortcut: addToShortcut, onSortItems: sortItems, palette: paletteOpen,
    onDeviceCreate: createOnDevice, onDeviceRename: renameOnDevice,
    onDeviceDelete: deleteOnDevice, onDeviceImport: importFromDevice,
    onEjectDevice: ejectDevice, onFindDeviceDuplicates: openDeviceDuplicateReview,
    ejectingDeviceId, deviceBusy: syncing || exportRunning || ejectingDeviceId !== null, readOnly,
  }), [
    draggedTracks, addDraggedTo, addDraggedToDevice, exportDraggedTo, readOnly, canDropCollectionFiles, importDroppedFilesTo, importExplorerFolder, exportPlaylist, menuDevices, exportPlaylistFile,
    createPlaylistIn, createFolderIn, deleteNode, renameNode, moveBrowserNode, expandNode, deviceLibraries.errors,
    viewPrefs.playlistCounts, createSmartPlaylistIn, editSmartPlaylist,
    addPlaylistArtwork, addToShortcut, sortItems, createOnDevice, renameOnDevice, deleteOnDevice,
    importFromDevice, ejectDevice, openDeviceDuplicateReview, ejectingDeviceId, syncing,
    exportRunning, paletteOpen,
  ]);
  const subList = useMemo(() => ({
    loadedTracks, onDragTracks: receiveTrackDrag, onDragError: refuse, players: deckCount(layout), onLoadTrack: loadTrack,
    onShowInformation: showInformation, onShowInFinder: revealTrack, onRate: rateTrack,
    onComment: commentTrack, onEditColor: editTrackColor, onRenameColors: renameColors, onResetPlayCount: resetPlayCount, onConvertMemoryCues: convertMemoryCues,
    onRemoveFromCollection: removeFromCollection, onImportToCollection: importToCollection,
    onAutoRelocate: autoRelocate, onRelocate: relocate,
    onAnalysisLock: analysisLock, onAddToPlaylist: addToPlaylist, onAddToTagList: addToTagList,
    onRemoveFromTagList: removeFromTagList, onReloadTag: reloadTag, onExportTrack: exportTrackTo,
    playlists: menuPlaylists, devices: menuDevices, onEditField: editTrackField,
    onEditBlocked: readOnly ? explainEditLock : undefined, onFocusedRow: openInDeckA,
    onSelectedRow: setSelectedRow, onSelectedTracks: reportSubSelection, pendingEdits, readOnly,
    dragging: draggedTracks !== null,
    onDropTracks: addDraggedTo, onRemoveTracksFromPlaylist: removeTracksFromPlaylist,
    onRemoveTracksFromHistory: removeTracksFromHistory, onReorderPlaylist: reorderPlaylist,
    onDropFilesIntoPlaylist: importDroppedFilesTo, onAnalyseTracks: analyseTracks,
  }), [
    loadedTracks, receiveTrackDrag, layout, loadTrack, openInDeckA, showInformation, revealTrack, rateTrack, commentTrack, editTrackColor, renameColors, resetPlayCount,
    convertMemoryCues, removeFromCollection, importToCollection, autoRelocate, relocate, analysisLock, addToPlaylist,
    addToTagList, removeFromTagList, reloadTag, exportTrackTo, menuPlaylists, menuDevices,
    editTrackField, readOnly, explainEditLock, pendingEdits, draggedTracks, addDraggedTo,
    removeTracksFromPlaylist, removeTracksFromHistory, reorderPlaylist, importDroppedFilesTo,
    analyseTracks, refuse, reportSubSelection,
  ]);
  // What the status bar says, and the error in red over it. Each goes in the
  // log as it appears, so the Log window still has it once the bar moves on;
  // a running job's changing progress text is left out.
  const statusActivity = note !== null && !note.failed ? note.text : "";
  const statusError = playerError ?? loadError ?? [...exportJobs.values()].find(job => job.state === "failed")?.title
    ?? (note?.failed === true ? note.text : null);
  const loggedActivity = note?.busy === true ? "" : statusActivity;
  useEffect(() => {
    if (statusError) void getBackend().then(backend => backend.logStatusMessage(true, statusError)).catch(() => {});
  }, [statusError]);
  useEffect(() => {
    if (loggedActivity) void getBackend().then(backend => backend.logStatusMessage(false, loggedActivity)).catch(() => {});
  }, [loggedActivity]);
  return (
    <PreferencesProvider value={prefs}>
    <MasterOutputConnection mode={viewPrefs.vuMeter} />
    <ConfirmHost />
    <div className={styles.window} data-platform={platform.linux ? "linux" : platform.mac ? "mac" : "windows"}>
      <div
        className={styles.titleBar}
        data-testid="title-bar"
        data-window-titlebar=""
        onMouseDown={startWindowDrag}
        onDoubleClick={toggleWindowMaximise}
      >
        {/* What the app is costing, in the corner: its own component, so a
            reading does not re-render the window around it. */}
        <AppCost className={styles.cost} />
        <span className={styles.appName}>rbxport</span>
      </div>
      <ConnectedTopBar
        clock={clock}
        onOpenSettings={openViewSettings}
        layout={layout}
        onLayoutChange={changeLayout}
      />
      {/* Full Browser draws no deck at all, and no gutter under one. */}
      {deckCount(layout) > 0 ? (
        <div
          className={styles.decks}
          data-mixer={deckCount(layout) > 1 ? "" : undefined}
        >
          {/* One transport column for the pair, as rekordbox draws it: deck A
              down from the top, deck B up from the bottom, and the mixer strip
              beside it. Each deck still owns its own transport — it is
              portalled into the half of the column that belongs to it. */}
          {deckCount(layout) > 1 ? (
            <div className={styles.deckRail}>
              <div className={styles.transportSlot} ref={setTransportA} />
              {/* DUAL CONTROL, on the centre line where the capture has it:
                  it links what the two decks are showing rather than what
                  they are playing, so it belongs between them. */}
              <button
                type="button"
                className={styles.dual}
                aria-label="Dual control"
                aria-pressed={dual}
                title={tip("Link the waveform controls and beat jump across both decks.")}
                data-on={dual || undefined}
                onClick={() => setDual((was) => !was)}
              >
                <LayoutDualIcon className={styles.dualGlyph} />
              </button>
              <div className={styles.transportSlot} ref={setTransportB} />
            </div>
          ) : null}
          {/* Only with two decks. The one-player layout has no mixer and no
              crossfader, which is what rekordbox does — and what keeps a deck
              nobody has touched a fader for playing at the level of its file. */}
          {deckCount(layout) > 1 ? <MixerStrip onOffAirChange={setOffAir} onTrimMute={reportTrimMute} /> : null}
          <Player
            track={playerTrack}
            loadIntent={loadIntents.a}
            drawing={playerTrack !== null && drawingIds.has(playerTrack.id)}
            onEject={ejectA}
            onError={setPlayerError}
            onAnalyse={analyseOne}
            onExportTrack={exportDeckTrack}
            devices={menuDevices}
            onExportLoop={exportLoop}
            simple={!isFullDeck(layout)}
            dragging={draggedTracks !== null}
            onDropTrack={loadDroppedInto.a}
            onLoadSelected={loadSelectedInto.a}
            onSkipTrack={skipTrackA}
            selectedTrackId={selectedRow?.id ?? null}
            transportSlot={deckCount(layout) > 1 ? transportA : null}
            dual={deckCount(layout) > 1}
            publishZoom={deckCount(layout) > 1 ? publishZoom.a : undefined}
            onWheelZoom={deckCount(layout) > 1 ? zoomBoth : undefined}
            bars={deckCount(layout) > 1 && dual ? dualBars : waveformZoom.a}
            onBars={deckCount(layout) > 1 && dual ? setLinkedZoom : setZoomA}
            jumpSize={jumpSize.a}
            onJumpSize={deckCount(layout) > 1 && dual ? setLinkedJump : setJumpA}
            publishSync={publishSync.a}
            {...(deckCount(layout) > 1 ? { peerSync: peerSync.a } : {})}
            isMaster={syncMaster === "a"}
            onMaster={masterA}
            synced={isFollowing(sync, "a")}
            syncOn={sync.on.a}
            onLoadedTrack={reportLoaded.a}
            onStartPlaying={twoDecks ? undefined : startedPlayingA}
            onMasterPlayback={twoDecks ? setMasterPlaybackA : undefined}
            onSyncToggle={deckCount(layout) > 1 ? toggleSync.a : undefined}
            leaderBpmX100={syncMaster === "a" ? null : leaderBpmX100}
            onPlayingBpm={reportPlayingBpm.a}
            publishGridFollow={publishGridFollow.a}
            onGridNudge={gridNudged.a}
            onKeyShift={reportKeyShift.a}
            readOnly={readOnly}
          />
          {deckCount(layout) > 1 ? (
            <Player
              deck="b"
              track={playerTrackB}
              loadIntent={loadIntents.b}
              drawing={playerTrackB !== null && drawingIds.has(playerTrackB.id)}
              onEject={ejectB}
              onAnalyse={analyseOne}
              onExportTrack={exportDeckTrack}
              devices={menuDevices}
              onExportLoop={exportLoop}
              onError={setPlayerError}
              simple={!isFullDeck(layout)}
              dragging={draggedTracks !== null}
              onDropTrack={loadDroppedInto.b}
              onLoadSelected={loadSelectedInto.b}
              selectedTrackId={selectedRow?.id ?? null}
              transportSlot={transportB}
              flipped
              dual
              publishZoom={publishZoom.b}
              onWheelZoom={zoomBoth}
              bars={dual ? dualBars : waveformZoom.b}
              onBars={dual ? setLinkedZoom : setZoomB}
              jumpSize={dual ? jumpSize.a : jumpSize.b}
              onJumpSize={dual ? setLinkedJump : setJumpB}
              publishSync={publishSync.b}
              peerSync={peerSync.b}
              isMaster={syncMaster === "b"}
              onMaster={masterB}
              synced={isFollowing(sync, "b")}
              syncOn={sync.on.b}
              onLoadedTrack={reportLoaded.b}
              onMasterPlayback={setMasterPlaybackB}
              onSyncToggle={toggleSync.b}
              leaderBpmX100={syncMaster === "b" ? null : leaderBpmX100}
              onPlayingBpm={reportPlayingBpm.b}
              publishGridFollow={publishGridFollow.b}
              onGridNudge={gridNudged.b}
              onKeyShift={reportKeyShift.b}
              readOnly={readOnly}
            />
          ) : null}
          {/* Over the line between the decks, where the capture floats it.
              After the decks, so it paints over both. */}
          {deckCount(layout) > 1 ? (
            <div className={styles.zoomSlot}>
              <DualZoom onZoom={zoomBoth} onReset={resetZoom} />
            </div>
          ) : null}
          <div className={styles.playerGutter} aria-hidden />
        </div>
      ) : null}
      <div
        data-testid="body"
        className={styles.body}
        ref={bodyRef}
        style={{
          ["--tree-w" as string]: `${treeShown}px`,
          ...(infoShown === null ? {} : { ["--info-w" as string]: `${infoShown}px` }),
          ...(myTagShown === null ? {} : { ["--mytag-w" as string]: `${myTagShown}px` }),
        }}
        data-info={infoOpen || myTagOpen ? "" : undefined}
        data-mytag={myTagOpen ? "" : undefined}
        data-sub={subOpen ? "" : undefined}
        data-sub-below={subOpen && subBelow ? "" : undefined}
        data-palette={paletteOpen ? "" : undefined}
      >
        {paletteOpen ? (
          <>
            <PlaylistPalette
              nodes={treeNodes}
              libraryGeneration={libraryGeneration}
              state={palette}
              list={subList}
              onOpen={setSelectedNode}
              onAssign={assignPalette}
              onClear={clearPalette}
              onSort={sortPalette}
              onReverse={reversePalette}
              onDropOnTagList={canDropOnTagList ? addDraggedToTagList : undefined}
              listHeight={paletteListHeight}
              onResizeLists={resizePaletteLists}
            />
            <PaletteBar
              state={palette}
              subBelow={subOpen && subBelow}
              onToggleSubBelow={toggleSubBelow}
              onBank={switchPaletteBank}
              onToggleLists={togglePaletteLists}
            />
          </>
        ) : null}
        <TreeView
          palette={paletteOpen}
          nodes={treeNodes}
          deviceLibraryErrors={deviceLibraries.errors}
          selectedId={selectedNode?.id ?? null}
          onSelect={setSelectedNode}
          dragging={draggedTracks !== null}
          canDropToDevicePlaylists={Boolean(draggedTracks)}
          onDropDeviceTracks={addDraggedToDevice}
          onDropTracks={addDraggedTo}
          draggingToDevice={draggedTracks !== null && !hasLooseId(draggedTracks.ids)}
          onDropTracksOnDevice={exportDraggedTo}
          onImportFolderPlaylist={importExplorerFolder}
          onDropFiles={canDropCollectionFiles ? importDroppedFilesTo : undefined}
          onExport={exportPlaylist}
          exportDevices={menuDevices}
          onExportFile={exportPlaylistFile}
          onCreatePlaylist={createPlaylistIn}
          onCreateFolder={createFolderIn}
          onDeleteNode={deleteNode}
          onRenameNode={renameNode}
          onMoveNode={readOnly ? undefined : moveBrowserNode}
          readOnly={readOnly}
          onExpand={expandNode}
          initialExpansion={restored.treeExpansion}
          onExpansionChange={setTreeExpansion}
          showCounts={viewPrefs.playlistCounts}
          onOpenSync={openSyncManager}
          onCreateSmartPlaylist={createSmartPlaylistIn}
          onEditSmartPlaylist={editSmartPlaylist}
          onAddArtwork={addPlaylistArtwork}
          onAddToShortcut={addToShortcut}
          onSortItems={sortItems}
          railShortcuts={railShortcuts}
          onOpenShortcut={openShortcut}
          onDeleteShortcut={deleteShortcut}
          onEjectDevice={ejectDevice}
          onFindDeviceDuplicates={openDeviceDuplicateReview}
          ejectingDeviceId={ejectingDeviceId}
          deviceBusy={deviceBusy}
          onDeviceCreate={createOnDevice}
          onDeviceRename={renameOnDevice}
          onDeviceDelete={deleteOnDevice}
          onDeviceImport={importFromDevice}
        />
        <div
          className={styles.splitter}
          onPointerDown={onSplitterDown}
          onPointerMove={onSplitterMove}
          onPointerUp={onSplitterUp}
          role="separator"
          aria-orientation="vertical"
          aria-label="Resize the library tree"
          aria-valuenow={treeShown}
        />
        {selectedDevice ? (
          <Suspense fallback={<div aria-hidden />}><DevicePanel
            device={selectedDevice}
            playlists={tree}
            onSync={syncToDevice}
            onRefresh={refreshDevices}
            onError={refuse}
            busy={deviceBusy}
            duplicateReviewRequest={duplicateDeviceRequest?.volumeId === selectedDevice.volumeId && duplicateDeviceRequest.path === selectedDevice.path
              ? consumeDeviceDuplicateReview : undefined}
          /></Suspense>
        ) : (
        <TrackTable
          // The cached screen may mount before the backend exists. Remount
          // once restoration completes so a cancelled bootstrap view cannot
          // leave the real source permanently in its loading state.
          key={sessionReady ? "library-ready" : "library-loading"}
          spec={spec}
          loadedTracks={loadedTracks}
          deckTrackIds={deckTrackIds}
          onShowCollection={showCollection}
          onOpenPlaylist={openContainingPlaylist}
          onSortChange={handleSort}
          summarySort={sortState.summary === true}
          onSelectionChange={changeSelectedCount}
          onTotalsChange={setListTotals}
          onSelectedTracks={reportMainSelection}
          onAnalyse={analyseSelection}
          onShowInformation={showInformation}
          onShowInFinder={revealTrack}
          onRemoveFromPlaylist={removeFromPlaylist}
          onRemoveFromHistory={removeFromHistory}
          onResetPlayCount={resetPlayCount}
          onConvertMemoryCues={convertMemoryCues}
          onRemoveFromCollection={removeFromCollection}
          onAutoRelocate={autoRelocate}
          onRelocate={relocate}
          onImportToCollection={importToCollection}
          onAnalysisLock={analysisLock}
          onAddToPlaylist={addToPlaylist}
          onAddToTagList={addToTagList}
          onRemoveFromTagList={removeFromTagList}
          onReloadTag={reloadTag}
          onExportTrack={exportTrackTo}
          playlists={menuPlaylists}
          devices={menuDevices}
          deviceMenu={deviceMenu}
          readOnly={readOnly}
          trafficLight={activeTrafficLight}
          onTrafficLight={setTrafficLight}
          trafficKey={trafficKey}
          artworkMode={artworkMode}
          onArtworkMode={setArtworkMode}
          onFocusedRow={(row, from) => { void openInDeckA(row, from); }}
          onSelectedRow={setSelectedRow}
          onDragTracks={receiveTrackDrag}
          dragging={draggedTracks !== null}
          onDropTracks={selectedNode?.kind === "playlist" ? addDraggedTo : undefined}
          onDragError={refuse}
          onDropFiles={importDroppedFilesIntoOpen}
          players={deckCount(layout)}
          onLoadTrack={loadTrack}
          onRate={rateTrack}
          onComment={commentTrack}
          onEditColor={editTrackColor}
          onRenameColors={renameColors}
          // The sub-browser's list is left out on purpose: it has a source and
          // a sort of its own, which this gate does not describe.
          onReorder={canReorderDevice && selectedNode ? (order) => reorderDeviceTracks(selectedNode, order) : canReorder ? reorderPlaylistTracks : undefined}
          // An intelligent playlist's order is its rule's, not a track number.
          onRenumber={selectedNode?.kind === "playlist" ? reorderPlaylistTracks : undefined}
          onEditField={editTrackField}
          onEditBlocked={readOnly ? explainEditLock : undefined}
          libraryGeneration={libraryGeneration}
          pendingEdits={pendingEdits}
          pendingRows={jobList
            .filter((job) => job.target !== null && job.target === selectedNode?.id)
            .reduce((sum, job) => sum + job.pendingRows, 0)}
          title={selectedNode?.name ?? "Collection"}
          query={query}
          searchField={searchField}
          onSearchFieldChange={setSearchField}
          onQueryChange={setQuery}
          searchRef={searchRef}
          columns={cols.columns}
          onColumnMove={cols.move}
          onColumnResize={cols.resize}
          onColumnToggle={cols.toggle}
          onColumnAutoSize={cols.autoSize}
          onColumnAutoSizeAll={cols.autoSizeEvery}
          seed={seed}
          onFirstRows={onFirstRows}
          filterOpen={filterOpen}
          onToggleFilter={toggleFilter}
          filterBar={filterBar}
        />
        )}
        {subOpen ? (
          <SubBrowser
            initialSummarySort={subSummarySort}
            onSummarySortChange={setSubSummarySort}
            nodes={treeNodes}
            libraryGeneration={libraryGeneration}
            width={subWidth}
            treeWidth={subTreeWidth}
            layout={subLayout}
            height={subHeight}
            reserved={paletteHeight}
            onHeightChange={setSubHeight}
            onWidthChange={setSubWidth}
            onTreeWidthChange={setSubTreeWidth}
            // Its tree and list take part in everything the main pair does:
            // a drag from either list lands on either tree, and its rows
            // load decks and take edits the same way.
            tree={subTree}
            list={subList}
            deviceRevision={deviceLibraries.revision}
            deviceMenuFor={deviceMenuFor}
            onReorderDevice={reorderDeviceTracks}
            artworkMode={subArtworkMode}
            onArtworkMode={setSubArtworkMode}
          />
        ) : null}
        {infoOpen ? (
          <InfoSlot className={spanRows ? styles.belowSpan : undefined} width={infoShown} bounds={infoBoundsNow} onWidthChange={setInfoWidth}>
          <Suspense fallback={null}><InfoPanel
            // The browser's selection, as rekordbox's Information Window
            // follows it; the deck's track only when nothing is selected —
            // never for a multiple selection, which the panel shows as one.
            track={infoSelection.length > 1 ? null : selectedRow ?? playerTrack}
            selection={infoSelection}
            selectionOwner={infoColorOwner}
            readOnly={readOnly}
            libraryGeneration={libraryGeneration}
            onRate={rateTracks}
            onComment={commentTracks}
            onEdit={runEdit}
            onOpenPlaylist={(id) => {
              const node = tree.find((n) => n.id === id);
              if (node) setSelectedNode(node);
            }}
          /></Suspense>
          </InfoSlot>
        ) : null}
        {myTagOpen ? (
          <InfoSlot className={spanRows ? styles.belowSpan : undefined} width={myTagShown} bounds={infoBoundsNow} onWidthChange={setMyTagWidth} label={t("Resize the My Tag panel")}>
            <MyTagPanel
              selection={infoSelection}
              readOnly={readOnly}
              libraryReady={sessionReady}
              libraryGeneration={libraryGeneration}
              onEdit={runEdit}
            />
          </InfoSlot>
        ) : null}
        <RightRail
          className={styles.rightRail}
          myTagOpen={myTagOpen}
          onToggleMyTag={() => { setMyTagOpen((open) => !open); setInfoOpen(false); }}
          infoOpen={infoOpen}
          onToggleInfo={() => { setInfoOpen((open) => !open); setMyTagOpen(false); }}
          subOpen={subOpen}
          onToggleSub={() => setSubOpen((open) => !open)}
          paletteOpen={paletteOpen}
          onTogglePalette={() => setPaletteOpen((open) => !open)}
        />

      </div>
      <Suspense fallback={null}>
      {updater.open ? (
        <UpdateManager
          state={updater.state}
          channel={advancedPrefs.updateChannel}
          onCheck={() => updater.check(true)}
          onRetry={updater.retry}
          onRestart={updater.restart}
          onClose={updater.dismiss}
        />
      ) : null}
      {duplicatePrompt ? (
        <DuplicateTracksDialog playlist={duplicatePrompt.playlist} duplicates={duplicatePrompt.duplicates}
          total={duplicatePrompt.total} onAnswer={duplicatePrompt.settle} />
      ) : null}
      {skipNotice ? <ImportSkipsDialog skipped={skipNotice} onClose={() => setSkipNotice(null)} /> : null}
      {folderClashPrompt ? <FolderClashDialog name={folderClashPrompt.name} onAnswer={folderClashPrompt.settle} /> : null}
      {copyPrompt ? (
        <DeviceImportCopyDialog key={copyPrompt.id} plan={copyPrompt.plan}
          onChange={copyPrompt.choose} onAnswer={copyPrompt.settle}
          onError={(error) => refuse(error instanceof Error ? t(error.message) : t("That folder could not be found."))}
        />
      ) : null}
      {permissions.wanted.length > 0 ? (
        <Suspense fallback={null}><PermissionsDialog wanted={permissions.wanted}
          onRequest={async (permission) => (await getBackend()).requestPermission(permission)}
          onOpenSettings={async (permission) => (await getBackend()).openPermissionSettings(permission)}
          onDone={permissions.finish} /></Suspense>
      ) : null}
      {missingLibrary !== null && permissions.settled ? (
        <NewLibraryDialog key={missingLibrary.kind} problem={missingLibrary}
          // The command schedules loading. The ready or problem event owns
          // the dialog after that, regardless of when the command replies.
          onCreate={async () => (await getBackend()).createLibrary()}
          // Closed by the ready event when the default folder has a library,
          // or asked again by the problem event when it is empty.
          onUseDefault={async () => (await getBackend()).useDefaultLibrary()}
          onConfirm={async (message, labels) => (await getBackend()).confirm(message, labels)}
          onQuit={() => { void getBackend().then(backend => backend.closeWindow()); }} />
      ) : null}
      <RelocateWindow ref={searchWindow} />
      {missingFilesOpen ? (
        <Suspense fallback={null}><MissingFileManager
          readOnly={readOnly}
          requireWritable={requireRepairWritable}
          search={relocateSearch}
          searching={searching}
          onWrote={(said) => { void afterWrite(said); }}
          onFailed={refuse}
          onClose={closeMissingFiles}
          onReady={missingFilesReady}
        /></Suspense>
      ) : null}
      {duplicatesOpen ? (
        <Suspense fallback={null}><DuplicatedFileManager
          readOnly={readOnly}
          onWrote={(said) => { void afterWrite(said); }}
          onFailed={refuse}
          onClose={() => setDuplicatesOpen(false)}
        /></Suspense>
      ) : null}
      {analysisSelection !== null ? (
        <AnalysisDialog count={analysisSelection.tracks.length} initialMode={analysisPrefs.mode}
          initialBpmRange={analysisPrefs.bpmRange}
          initialFirstBeatCue={analysisPrefs.firstBeatCue}
          stageOrder={analysisPrefs.stageOrder}
          initialKey={analysisPrefs.detectKey}
          onCancel={closeAnalysis}
          onConfirm={settings => {
            if (readOnly) { refuseAnalysis(); return; }
            analysis.add(analysisSelection.tracks, settings);
            closeAnalysis();
          }} />
      ) : null}
      {autoAnalysis !== null ? (
        <AnalysisDialog auto count={autoAnalysis.tracks.length} initialMode={analysisPrefs.mode}
          initialBpmRange={analysisPrefs.bpmRange}
          initialFirstBeatCue={analysisPrefs.firstBeatCue}
          stageOrder={analysisPrefs.stageOrder}
          initialKey={analysisPrefs.detectKey}
          onCancel={() => setAutoAnalysis(null)}
          onConfirm={settings => void startAutoAnalysis(autoAnalysis, settings)} />
      ) : null}
      {/* Before Preferences, so the import preferences it opens are drawn over it. */}
      {syncOpen ? (
        <SyncManager onClose={() => setSyncOpen(false)} onSynced={refreshDevices} onOpenPreferences={setSettingsOpen} onOpenMissingFiles={showMissingFiles} />
      ) : null}
      {directMigration ? (
        <PlaylistMigrationDialog device={directMigration.device} inspection={directMigration.inspection} onChoose={directMigration.resolve} />
      ) : null}
      {settingsOpen !== null ? (
        <ConnectedPreferences
          summary={summary}
          limiter={limiter.limiter}
          onLimiterChange={limiter.set}
          initialPane={settingsOpen}
          onResetColumns={cols.reset}
          onResetLayout={() => {
            setTreeWidth(clampWidth(305, bounds()));
            setSubWidth(DEFAULT_SUB_WIDTH);
            setSubTreeWidth(DEFAULT_SUB_TREE_WIDTH);
            setInfoWidth(null);
            setMyTagWidth(null);
          }}
          onClose={() => setSettingsOpen(null)}
        />
      ) : null}
      {reportOpen ? <ReportBug onClose={closeReport} /> : null}
      {logOpen ? <LogView onClose={() => setLogOpen(false)} /> : null}
      {smartEditor ? (
        <SmartPlaylistEditor
          title={smartEditor.mode === "create" ? "Create New Intelligent Playlist" : "Edit the Intelligent Playlist"}
          name={smartEditor.name}
          rule={smartEditor.rule}
          myTags={smartTags}
          onSave={saveSmartPlaylist}
          onCancel={() => setSmartEditor(null)}
        />
      ) : null}

      </Suspense>
      {/* The LINK strip: present from the moment a player or mixer is heard,
          and the whole LINK interface from then on. It draws nothing at all
          before that, so the row it sits in collapses. */}
      <div className={styles.linkStrip}>
        <LinkDeckStrip
          peers={linkPeers}
          link={link}
          busy={linkBusy}
          onToggle={toggleLink}
          dragging={draggedTracks !== null}
          onDropToPlayer={loadDroppedOnLink}
          onSetMaster={setLinkMaster}
          onNudgeMaster={nudgeLinkMaster}
          onTakeMasterTempo={takeLinkMasterTempo}
        />
      </div>

      <StatusBar
        jobs={jobList}
        onStopJob={stopJob}
        exports={(exportRunning ? exportBatch : []).map(job => ({
          ...job, name: devices.find(device => device.path === job.path)?.name ?? job.path.split(/[\\/]/).filter(Boolean).at(-1) ?? job.path,
        }))}
        onReportBug={openReport}
        onSupport={SHOW_MAIN_SUPPORT ? openSupport : undefined}
        onOpenLog={openLog}
        onShowLog={openLogWindow}
        updateNotice={updateNotice ? (
          <UpdateReadyNotice
            state={updateNotice}
            onRestart={updater.restart}
            onWhatsNew={openWhatsNew}
            onDismiss={() => setUpdateNoticeVisible(false)}
          />
        ) : null}
        backupActivity={backupJob.error || backupJob.text}
        backupProgress={backupJob.progress.running ? backupJob.progress : undefined}
        version={version}
        analysisProgress={analysis.running ? {
          completed: analysis.state.done + analysis.state.failed.length,
          total: analysis.total,
          waiting: analysis.waiting,
        } : undefined}
        activity={statusActivity || (summary === null && loadError === null ? t("Loading the library…") : "")}
        // Everything that went wrong, in one place and in red: the deck's
        // refusals, a library that would not open, and a write the library
        // turned down.
        error={statusError}
        onOpenProtection={!playerError && !loadError && note?.failed && note.text === refusal(true) && advancedPrefs.protectLibrary
          ? () => openPreferences("libraryProtection") : undefined}
        onCancelAnalysis={analysis.running ? analysis.cancel : undefined}
        analysisFailures={analysis.state.failed.length}
        analysisFailed={analysis.state.failed}
        selection={selectionText}
        readOnly={readOnly}
        protectedLibrary={advancedPrefs.protectLibrary}
        onExplainReadOnly={() => { setPlayerError(null); explainEditLock(); }}
        onDisableReadOnly={() => {
          if (advancedPrefs.protectLibrary) {
            explainEditLock();
            return;
          }
          void getBackend().then(backend => backend.disableReadOnly()).then(() => {
            setSummary(current => current ? { ...current, readOnly: false } : current);
            setNote({ text: "Read-only mode disabled for this session.", failed: false });
          }).catch(error => refuse(error instanceof Error ? error.message : String(error)));
        }}
      />
    </div>
    </PreferencesProvider>
  );
}
