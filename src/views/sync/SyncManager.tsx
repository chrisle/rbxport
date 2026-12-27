/**
 * The Sync Manager: which playlists go to which sticks.
 *
 * Three columns, as rekordbox's has — iTunes, rekordbox, Device — with a SYNC
 * button between each pair. The left SYNC imports the ticked iTunes playlists
 * into the library; the right SYNC writes the ticked library playlists to every
 * ticked device, so two sticks synced together are the same stick twice.
 *
 * SYNC to a device only writes to it. What a stick brings back — cues and
 * grids, play history, CDJ/mixer settings, ratings — comes back only when
 * Import is clicked, and which of those it brings is set in Preferences, as
 * rekordbox brings device edits back only through Update Collection (#199).
 *
 * The iTunes column reads the Music app's library — on macOS through Apple's
 * iTunesLibrary framework, else a `Library.xml` found at its usual place or
 * chosen from a file dialog — and imports only the playlists that are ticked.
 *
 * Nothing here holds the library: the tree is the same flat list the shell
 * fetches, and every count and name on a device comes from the backend
 * reading the stick.
 */
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ArrowLeft, ArrowRight, LoaderCircle, Search, Settings2, X } from "lucide-react";

import { EjectIcon, FolderIcon, ListIcon, SmartListIcon } from "@/components/icons";
import { getBackend } from "@/ipc/client";
import type { CatalogInspection, Device, DeviceSyncState, ExportReport, FormatLayout, ItunesLibrary, MissingExportFile, SyncDeviceReport, SyncEstimate, SyncMigrationBinding, TreeNode } from "@/ipc/types";
import { deviceCatalogStatus } from "@/lib/deviceCatalogStatus";
import { formatSpace } from "@/lib/devices";
import { errorMessage } from "@/lib/errorMessage";
import { detectPlatform } from "@/lib/shortcuts";
import { askToReplaceLists } from "@/lib/xmlImport";
import { nodesForSource, subtreeIds, toggle, visibleNodes } from "@/lib/tree";
import { startWindowDrag, toggleWindowMaximise } from "@/lib/windowDrag";
import { PreferencesProvider, usePreferences, usePreferencesContext, usePreferencesStore } from "@/store/usePreferences";
import { useShowWindowWhenReady } from "@/lib/windowReady";
import { useExportProgress } from "@/store/useExportProgress";
import { canStopExport, isExportActive } from "@/lib/exportProgress";
import { ExportProgressDetails } from "@/components/ExportProgressDetails";
import { FormatDeviceDialog } from "./FormatDeviceDialog";
import { MissingFilesDialog } from "./MissingFilesDialog";
import { PlaylistMigrationDialog } from "./PlaylistMigrationDialog";
import { useTranslation } from "@/i18n";
import styles from "./SyncManager.module.css";

const REPAIR_SELECTION = "rbl.sync.repairSelection";

interface RepairSelection {
  context: string;
  playlists: string[];
  devices: { path: string; volumeId: string }[];
  ejectAfterSync: boolean;
  catalogRevisions?: Record<string, string>;
}

function repairSelection(): RepairSelection | null {
  try {
    const saved = JSON.parse(localStorage.getItem(REPAIR_SELECTION) ?? "null") as RepairSelection | null;
    if (saved && typeof saved.context === "string" && typeof saved.ejectAfterSync === "boolean"
      && Array.isArray(saved.playlists) && saved.playlists.every(id => typeof id === "string")
      && Array.isArray(saved.devices) && saved.devices.every(device => device && typeof device.path === "string" && typeof device.volumeId === "string")
      && (saved.catalogRevisions === undefined || (saved.catalogRevisions && typeof saved.catalogRevisions === "object"
        && Object.values(saved.catalogRevisions).every(revision => typeof revision === "string")))) {
      return saved;
    }
  } catch { /* The manager still opens if browser storage is unavailable. */ }
  return null;
}

function storeRepairSelection(selection: RepairSelection | null) {
  try {
    if (selection) localStorage.setItem(REPAIR_SELECTION, JSON.stringify(selection));
    else localStorage.removeItem(REPAIR_SELECTION);
  } catch { /* Handoff can still open the missing-file manager. */ }
}

/** Where Sync Manager's settings buttons open Preferences: USB Export's Sync or Import section. */
export type UsbExportTarget = "usbExportSync" | "usbExportImport";

export interface SyncManagerProps {
  /** Drawn as a window of its own, so the shell's chrome is around it. */
  windowed?: boolean;
  onClose: () => void;
  /** A sync finished, so the shell can re-read what its devices hold. */
  onSynced?: () => void;
  /** The playlists, the devices and rekordbox's state have all been read once. */
  onReady?: () => void;
  /**
   * Opens Preferences on a pane where the shell has no Preferences window to
   * open (the browser build), so it is drawn over this one.
   */
  onOpenPreferences?: ((target: UsbExportTarget) => void) | undefined;
  /** Browser fallback: resolves after the main-owned manager is visible. */
  onOpenMissingFiles?: (() => Promise<void>) | undefined;
}

/** Ticked, not ticked, or a folder with some of its playlists ticked. */
type Tick = "on" | "off" | "some";

interface MountedVolume {
  volumeId: Device["volumeId"];
  /** The latest read token, or true if Refresh should retry the read. */
  read?: object | true;
}

/** What Import can bring back from a stick, in the order it does them. */
type ImportKind = "cues" | "history" | "settings" | "ratings";
/** How many left-out tracks the sync-finished dialog lists before pointing at the log. */
const MAX_FAILURES_SHOWN = 10;
/** What the backend says while the library is still being read, and how soon to ask again. */
const LIBRARY_LOADING = "has not finished loading";
const LIBRARY_RETRY_MS = 3000;

const IMPORT_KINDS: readonly { kind: ImportKind; noun: string }[] = [
  { kind: "cues", noun: "cues and beat grids" },
  { kind: "history", noun: "play history" },
  { kind: "settings", noun: "CDJ/mixer settings" },
  { kind: "ratings", noun: "track ratings" },
];

/**
 * The playlists and folders alone: no All Tracks, no Playlists heading,
 * because neither is a thing a stick can be given.
 */
function playlistNodes(tree: readonly TreeNode[]): TreeNode[] {
  return nodesForSource(tree, "playlists").filter(
    (n) => n.kind === "folder" || n.kind === "playlist" || n.kind === "smartPlaylist",
  );
}

/** A playlist that can be materialized onto a device, whether stored or rule-based. */
function isExportablePlaylist(node: TreeNode): boolean {
  return node.kind === "playlist" || node.kind === "smartPlaylist";
}

/** Every playlist under `folder`, itself excluded. */
function playlistsUnder(nodes: readonly TreeNode[], folder: TreeNode, byId: ReadonlyMap<string, TreeNode>): string[] {
  const out: string[] = [];
  for (const id of subtreeIds(nodes, folder)) {
    const node = byId.get(id);
    if (id !== folder.id && node && isExportablePlaylist(node)) out.push(id);
  }
  return out;
}

/**
 * A checkbox that can be part-way: a folder with some of its playlists
 * ticked. `indeterminate` is a property, not an attribute, so it is set by
 * hand after every render.
 */
function TickBox({
  state, label, disabled, onChange,
}: {
  state: Tick;
  label: string;
  disabled?: boolean;
  onChange: (on: boolean) => void;
}) {
  const box = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (box.current) box.current.indeterminate = state === "some";
  }, [state]);
  return (
    <input
      ref={box}
      type="checkbox"
      className={styles.tick}
      checked={state === "on"}
      aria-checked={state === "some" ? "mixed" : state === "on"}
      aria-label={label}
      disabled={disabled}
      onChange={(e) => onChange(e.currentTarget.checked)}
    />
  );
}

type UpdatePlaylistSet = (update: (current: ReadonlySet<string>) => ReadonlySet<string>) => void;

function playlistRows(
  visible: readonly TreeNode[], nodes: readonly TreeNode[], byId: ReadonlyMap<string, TreeNode>,
  selected: ReadonlySet<string>, collapsed: ReadonlySet<string>,
  setSelected: UpdatePlaylistSet, setCollapsed: UpdatePlaylistSet,
  busy: boolean, view: "itunes" | "tree" | "search",
) {
  return visible.map(node => {
    const folder = node.kind === "folder";
    const open = folder && !collapsed.has(node.id);
    const ids = folder ? playlistsUnder(nodes, node, byId) : [node.id];
    const checked = ids.filter(id => selected.has(id)).length;
    const state: Tick = checked === 0 ? "off" : checked === ids.length ? "on" : "some";
    const depth = view === "search" ? 0 : node.depth - (view === "itunes" ? 1 : 0);
    const Icon = folder ? FolderIcon : view !== "itunes" && node.kind === "smartPlaylist" ? SmartListIcon : ListIcon;
    return (
      <div key={node.id} className={styles.row} role="treeitem" aria-expanded={folder ? open : undefined}
        aria-selected={state === "on"} style={{ paddingLeft: `${8 + depth * 18}px` }}>
        <button type="button" className={styles.twisty} data-open={open ? "" : undefined}
          data-leaf={folder ? undefined : ""} aria-label={folder ? `${open ? "Collapse" : "Expand"} ${node.name}` : undefined}
          tabIndex={folder ? 0 : -1} onClick={() => folder && setCollapsed(current => toggle(current, node.id))} />
        <label className={styles.rowSelection} data-disabled={busy || undefined}>
          <Icon className={styles.icon} />
          <span className={styles.name}>{node.name}</span>
          <TickBox state={state} label={node.name} disabled={busy} onChange={on => setSelected(current => {
            const next = new Set(current);
            for (const id of ids) {
              if (on) next.add(id);
              else next.delete(id);
            }
            return next;
          })} />
        </label>
      </div>
    );
  });
}

export function SyncManager({ windowed = false, onClose, onSynced, onReady, onOpenPreferences, onOpenMissingFiles }: SyncManagerProps) {
  const t = useTranslation();
  const exportJobs = useExportProgress();
  const window_ = useRef<HTMLDivElement>(null);
  const [tree, setTree] = useState<readonly TreeNode[]>([]);
  const [devices, setDevices] = useState<readonly Device[]>([]);
  const [collapsed, setCollapsed] = useState<ReadonlySet<string>>(new Set());
  // rekordbox's column is one tree under a [Playlists] row that can be
  // closed like any folder; it opens open.
  const [allOpen, setAllOpen] = useState(true);
  const [ticked, setTicked] = useState<ReadonlySet<string>>(new Set());
  const [tickedDevices, setTickedDevices] = useState<ReadonlySet<string>>(new Set());
  // Every stick starts closed, so several fit without scrolling; what it
  // holds is still read as soon as it is listed (#178). These are the ones
  // opened by hand.
  const [expandedDevices, setExpandedDevices] = useState<ReadonlySet<string>>(new Set());
  const choosePending = useRef<readonly Device[] | null>(null);
  const [deviceReads, setDeviceReads] = useState<ReadonlyMap<string, { state?: DeviceSyncState; error?: string }>>(new Map());
  const [estimates, setEstimates] = useState<ReadonlyMap<string, { estimate: SyncEstimate; volumeId: string | undefined }>>(new Map());
  const [estimatesLoading, setEstimatesLoading] = useState(false);
  const [estimateRefresh, setEstimateRefresh] = useState(0);
  const [query, setQuery] = useState("");
  const [loadingTree, setLoadingTree] = useState(true);
  // Sync Manager can open before the library has finished loading; the tree is
  // asked for again every few seconds until it can answer.
  const [libraryLoading, setLibraryLoading] = useState(false);
  const [treeError, setTreeError] = useState("");
  // True from the start: the first scan begins on mount, and nothing may
  // offer SYNC or say "no devices" before it has answered.
  const [loadingDevices, setLoadingDevices] = useState(true);
  const [devicesError, setDevicesError] = useState("");
  // This window may live in its own webview, so it keeps its own live view
  // of rekordbox's process lock instead of relying on the main window.
  // Unknown is locked: do not briefly enable SYNC before the first check.
  const [rekordboxOpen, setRekordboxOpen] = useState<boolean | null>(null);
  const [operation, setOperation] = useState<"sync" | "sync-refresh" | "import" | "eject" | "format" | "itunes" | null>(null);
  // The iTunes / Music library shown in the left column, its ticks, and which
  // of its folders are closed. Null until the auto-detect answers, or when no
  // shared Library.xml is found and the DJ has not chosen one.
  const [itunes, setItunes] = useState<ItunesLibrary | null>(null);
  const [itunesTicked, setItunesTicked] = useState<ReadonlySet<string>>(new Set());
  const [itunesCollapsed, setItunesCollapsed] = useState<ReadonlySet<string>>(new Set());
  // iTunes and Music.app do not exist on Linux, so there the manager is two
  // columns (rbxport, Device) and never looks for an iTunes library. Hide
  // iTunes panel in Preferences makes it the same anywhere.
  const hasItunes = useMemo(() => !detectPlatform().linux, []);
  const { hideItunes } = usePreferences().usbExport;
  const showItunes = hasItunes && !hideItunes;
  // macOS reads Music's library itself and no longer offers a shared XML, so
  // a miss there is the Media & Apple Music permission or an export to pick;
  // iTunes for Windows still has "Share iTunes Library XML".
  const itunesOnMac = useMemo(() => detectPlatform().mac, []);
  const [itunesLoading, setItunesLoading] = useState(showItunes);
  // Whether that loading is the read of the usual library — on macOS the
  // Music app's, which can take minutes — rather than a chosen file.
  const [itunesReadingUsual, setItunesReadingUsual] = useState(showItunes);
  const [itunesError, setItunesError] = useState("");
  const [ejectingPath, setEjectingPath] = useState<string | null>(null);
  const [missingPrompt, setMissingPrompt] = useState<{ files: MissingExportFile[]; resolve: (proceed: boolean) => void; resume: RepairSelection | null } | null>(null);
  const [migrationPrompt, setMigrationPrompt] = useState<{ device: Device; inspection: CatalogInspection; resolve: (catalogRevision: string | null) => void } | null>(null);
  const [pendingRepair, setPendingRepair] = useState(repairSelection);
  const resumedRepair = useRef<RepairSelection | null>(null);
  const [formatTarget, setFormatTarget] = useState<Device | null>(null);
  const busy = operation !== null || [...exportJobs.values()].some(isExportActive);
  const [ejectAfterSync, setEjectAfterSync] = useState(false);
  /** What is happening now, or what happened: one line, or one per stick. */
  const [status, setStatus] = useState<string[]>([]);
  const [showStatusDetails, setShowStatusDetails] = useState(false);
  // What the status line summarises: the tracks left out, one to a line.
  const [statusDetail, setStatusDetail] = useState<string[]>([]);
  const [lastImport, setLastImport] = useState<readonly ImportKind[] | null>(null);
  const [importFailed, setImportFailed] = useState(false);
  const [completedReports, setCompletedReports] = useState<ReadonlyMap<string, ExportReport>>(new Map());
  // DJ System in Preferences is what a stick with no settings of its own
  // gets, as it is on every export from the shell.
  const preferences = usePreferences();
  const stickDefaults = preferences.djSystem;
  // What Import brings back is set in Preferences, not here: no ticks to
  // set and no question to answer each time (#199).
  const importChosen: Record<ImportKind, boolean> = {
    cues: preferences.usbExport.importButtonCues,
    history: preferences.usbExport.importButtonHistory,
    settings: preferences.usbExport.importButtonSettings,
    ratings: preferences.usbExport.importButtonRatings,
  };
  /** Why a kind cannot be imported right now, or null when it can. */
  const importBlocked = (kind: ImportKind): string | null =>
    kind === "cues" && preferences.advanced.protectLibrary ? t("Turn off Library Protection to import cues and grids.")
    : kind === "history" && preferences.advanced.protectLibrary ? t("Turn off Library Protection to import play history.")
    : kind === "history" && rekordboxOpen !== false ? t("Quit rekordbox to import play history.")
    : kind === "ratings" && preferences.advanced.protectLibrary ? t("Turn off Library Protection to import track ratings.")
    : kind === "ratings" && rekordboxOpen !== false ? t("Quit rekordbox to import track ratings.")
    : null;
  const chosenKinds = IMPORT_KINDS.filter(({ kind }) => importChosen[kind]);
  const importKinds = chosenKinds.map(({ kind }) => kind).filter(kind => !importBlocked(kind));
  // Why each chosen kind is left out, said on the button and after an Import.
  const importBlockedNotes = [...new Set(chosenKinds.flatMap(({ kind }) => importBlocked(kind) ?? []))];
  // Import has nothing it may bring back: say why beside the button, where it
  // can be read without hovering, rather than leave it greyed (#790).
  const importDeadReason = chosenKinds.length > 0 && importKinds.length === 0 ? importBlockedNotes.join(" ") : null;
  const importTitle = chosenKinds.length === 0 ? t("Nothing is set to import. Choose what Import brings back in Preferences.")
    : importKinds.length === 0 ? importBlockedNotes.join(" ")
    : t("Import {kinds} from the selected USB devices.", { kinds: IMPORT_KINDS.filter(({ kind }) => importKinds.includes(kind)).map(({ noun }) => t(noun)).join(", ") });

  const deleteUnlistedMusic = preferences.usbExport.deleteUnlistedMusic;
  const xdjR1Support = preferences.usbExport.xdjR1Support;
  const compatibilityFormat = preferences.usbExport.maximumCompatibility ? preferences.usbExport.conversionFormat : undefined;
  const verifyAll = preferences.usbExport.verifyAllFiles;

  const nodes = useMemo(() => playlistNodes(tree), [tree]);
  const playlists = useMemo(() => nodes.filter(isExportablePlaylist), [nodes]);
  const byId = useMemo(() => new Map(nodes.map((n) => [n.id, n] as const)), [nodes]);
  const search = query.trim().toLocaleLowerCase();
  const visible = useMemo(() => search
    ? playlists.filter(node => node.name.toLocaleLowerCase().includes(search))
    : allOpen ? visibleNodes(nodes, collapsed) : [], [nodes, playlists, collapsed, search, allOpen]);
  const selectedCount = playlists.filter(node => ticked.has(node.id)).length;
  // The [Playlists] row's box, as rekordbox's: every playlist, some, or none.
  const allState: Tick = selectedCount === 0 ? "off" : selectedCount === playlists.length ? "on" : "some";
  // What the selection would use on each ticked stick, asked for once the
  // ticking has settled. A key rather than the device list: that is re-read
  // on a timer and would restart the estimate every time.
  const estimateDevices = [...tickedDevices].sort().join("\n");
  const capacityRevision = JSON.stringify(devices.map(d => [d.path, d.volumeId, d.totalBytes, d.freeBytes, d.fileSystem]));
  const reported = completedReports.size;
  useEffect(() => {
    const ids = nodes.filter((n) => isExportablePlaylist(n) && ticked.has(n.id)).map((n) => n.id);
    const destinations = estimateDevices === "" ? [] : estimateDevices.split("\n");
    if (ids.length === 0 || destinations.length === 0) {
      setEstimates(new Map());
      setEstimatesLoading(false);
      return;
    }
    // Capture the exact owners represented by this revision, not a later
    // render's device list. The estimate and its owner publish together.
    const owners = new Map((JSON.parse(capacityRevision) as [string, string, ...unknown[]][]).map(([path, volumeId]) => [path, volumeId]));
    setEstimates(new Map());
    setEstimatesLoading(true);
    let live = true;
    const timer = window.setTimeout(() => {
      void getBackend()
        .then((backend) => backend.estimateSync(ids, destinations, deleteUnlistedMusic, compatibilityFormat, xdjR1Support))
        .then((found) => { if (live) { setEstimates(new Map(found.map((e) => [e.path, { estimate: e, volumeId: owners.get(e.path) }] as const))); setEstimatesLoading(false); } })
        .catch((error: unknown) => {
          if (!live) return;
          const loading = error !== null && typeof error === "object"
            && "kind" in error && error.kind === "notFound"
            && "message" in error && error.message === "The library has not finished loading yet.";
          // Only this known native contract is user guidance; arbitrary error
          // messages and details can contain private paths or developer data.
          // The error's kind alone is logged so a failure is diagnosable (#774).
          if (!loading) console.warn("sync estimate rejected", error !== null && typeof error === "object" && "kind" in error ? String(error.kind) : typeof error);
          const message = t(loading ? "The library has not finished loading yet."
            : "Could not calculate space. Refresh the device and try again.");
          setEstimates(new Map(destinations.map(path => [path, { volumeId: owners.get(path), estimate: { path, copyBytes: 0, freeBytes: 0, reuseBytes: 0, tracksNew: 0, tracksChanged: 0, tracksKept: 0, tracksRemoved: 0, tracksMissing: 0, approximate: true, unknownSize: true, error: message } }])));
          setEstimatesLoading(false);
        });
    }, 200);
    return () => { live = false; window.clearTimeout(timer); };
  }, [nodes, ticked, estimateDevices, capacityRevision, estimateRefresh, deleteUnlistedMusic, compatibilityFormat, xdjR1Support, reported, t]);
  const playlistCount = selectedCount === 1 ? t("{count} playlist", { count: selectedCount }) : t("{count} playlists", { count: selectedCount });
  const deviceCount = tickedDevices.size === 1 ? t("{count} USB device", { count: tickedDevices.size }) : t("{count} USB devices", { count: tickedDevices.size });
  const selectionSummary = t("{playlists} → {devices}", { playlists: playlistCount, devices: deviceCount });
  const selectionHint = selectedCount === 0 && tickedDevices.size === 0 ? t("Select playlists and a USB device.")
    : selectedCount === 0 ? t("Select playlists to sync.")
    : tickedDevices.size === 0 ? t("Select a USB device to sync to.")
    : t("Selected playlists will sync to each selected device.");
  const syncHint = rekordboxOpen
    ? t("Quit rekordbox to enable synchronization.")
    : rekordboxOpen === null
      ? t("Checking whether rekordbox is running…")
      : selectionHint;

  useEffect(() => {
    let live = true;
    let timer: ReturnType<typeof setTimeout>;
    const refresh = async () => {
      try {
        const backend = await getBackend();
        const summary = await backend.librarySummary();
        if (live) setRekordboxOpen(summary.readOnly);
      } catch {
        // Preserve the last known state during a temporary backend failure.
      } finally {
        if (live) timer = setTimeout(() => void refresh(), 2000);
      }
    };
    void refresh();
    return () => {
      live = false;
      clearTimeout(timer);
    };
  }, []);

  // The same tree the shell fetches, on open and again whenever the library
  // changes, so a playlist made while this is open can be ticked. Its
  // folders open one level deep, as rekordbox's manager opens them: the top
  // folders show, and what is inside them waits to be asked for. A re-read
  // keeps the folders as they were opened or closed; only folders it has
  // not seen before start closed.
  useEffect(() => {
    let live = true;
    let stop: (() => void) | undefined;
    const seen = new Set<string>();
    // Each read is numbered so a slow one cannot overwrite a newer one.
    let latest = 0;
    let retry: ReturnType<typeof setTimeout> | undefined;
    const read = async () => {
      const mine = ++latest;
      clearTimeout(retry);
      let waiting = false;
      try {
        const backend = await getBackend();
        const tree = await backend.playlistTree();
        if (!live || mine !== latest) return;
        const nodes = playlistNodes(tree);
        const fresh = nodes.filter((n) => n.kind === "folder" && n.depth > 1 && !seen.has(n.id)).map((n) => n.id);
        for (const node of nodes) seen.add(node.id);
        const present = new Set(nodes.map((n) => n.id));
        setTree(tree);
        setTreeError("");
        setLibraryLoading(false);
        setCollapsed((current) => new Set([...[...current].filter((id) => present.has(id)), ...fresh]));
        // A deleted playlist is not something SYNC can be asked for.
        setTicked((current) => {
          const kept = [...current].filter((id) => present.has(id));
          return kept.length === current.size ? current : new Set(kept);
        });
      } catch (e) {
        if (live && mine === latest) {
          waiting = errorMessage(e).includes(LIBRARY_LOADING);
          setLibraryLoading(waiting);
          if (waiting) retry = setTimeout(() => void read(), LIBRARY_RETRY_MS);
          else setTreeError("Couldn’t load playlists. Reopen Sync Manager to try again.");
        }
      } finally {
        if (live && mine === latest && !waiting) setLoadingTree(false);
      }
    };
    void read();
    void getBackend().then((backend) => {
      if (!live) return;
      stop = backend.onLibraryChanged(() => { void read(); });
    });
    return () => {
      live = false;
      clearTimeout(retry);
      stop?.();
    };
  }, []);

  const deviceScan = useRef({ generation: 0, retryEstimate: false, mounts: new Map<string, MountedVolume>() });
  const invalidateDeviceRead = (path: string) => {
    deviceScan.current.mounts.delete(path);
    setDeviceReads(current => new Map([...current].filter(([name]) => name !== path)));
    setTickedDevices(current => new Set([...current].filter(name => name !== path)));
  };
  useEffect(() => () => {
    deviceScan.current.generation++;
    deviceScan.current.retryEstimate = false;
    deviceScan.current.mounts.clear();
  }, []);
  /** Reads a particular mount's contents, optionally restoring its selection. */
  const readDevice = useCallback(async (path: string, onRead?: (state: DeviceSyncState) => void, showError = true) => {
    const owner = deviceScan.current.mounts.get(path);
    if (!owner) return;
    const request = {};
    owner.read = request;
    const isCurrent = () => deviceScan.current.mounts.get(path) === owner;
    try {
      const backend = await getBackend();
      if (!isCurrent()) return;
      const read = await backend.deviceSyncState(path);
      if (!isCurrent()) return;
      if (owner.read === request) {
        if (read.catalogState === "busy" || read.catalogState === "unreadable" || read.catalogState === "pendingDifferences" || read.catalogDifferences?.length) {
          owner.read = true;
        }
        setDeviceReads(current => new Map(current).set(path, { state: read }));
      }
      onRead?.(read);
    } catch (error) {
      if (!isCurrent() || owner.read !== request) return;
      owner.read = true;
      if (!showError) return;
      const message = error instanceof Error ? error.message : t("Could not read this USB device.");
      setDeviceReads(current => new Map(current).set(path, { ...current.get(path), error: message }));
    }
  }, [t]);

  const refreshDevices = useCallback(async ({ retryEstimate = false, background = false } = {}) => {
    const scan = deviceScan.current;
    const generation = ++scan.generation;
    scan.retryEstimate ||= retryEstimate;
    if (!background) setLoadingDevices(true);
    setDevicesError("");
    try {
      const backend = await getBackend();
      const found = await backend.listDevices();
      if (generation !== scan.generation) return found;
      // Retain the exact owner only while that volume is continuously listed.
      // A replacement at this path and a known disconnect both retire it.
      const previous = scan.mounts;
      const next = new Map(found.map(({ path, volumeId }) => {
        const owner = previous.get(path);
        return [path, owner && owner.volumeId === volumeId ? owner : { volumeId }] as const;
      }));
      scan.mounts = next;
      setDeviceReads(current => new Map([...current].filter(([path]) => previous.get(path) === next.get(path))));
      setDevices(found);
      // A chooser can consume only the accepted list its render sees.
      if (choosePending.current) choosePending.current = found;
      // Manual Refresh retries catalog reads that need another check.
      for (const [path, owner] of next) {
        if (previous.get(path) === owner) {
          if (!scan.retryEstimate || owner.read !== true) continue;
        } else choosePending.current = found;
        void readDevice(path);
      }
      // A newer device notification may take over a manual refresh. Keep its
      // estimate retry paired with the winning device snapshot.
      if (scan.retryEstimate) setEstimateRefresh(revision => revision + 1);
      scan.retryEstimate = false;
      // A stick that was pulled is not a destination any more.
      setTickedDevices(current => new Set([...current].filter(path => next.has(path))));
      return found;
    } catch (e) {
      if (generation === scan.generation) {
        scan.retryEstimate = false;
        setDevicesError("Couldn’t read USB devices. Click Refresh to try again.");
      }
      throw e;
    } finally {
      if (generation === scan.generation) setLoadingDevices(false);
    }
  }, [readDevice]);
  useEffect(() => {
    let live = true;
    let stop: (() => void) | undefined;
    let scanFromNotification = false;
    const firstScan = refreshDevices().catch(() => {});
    void getBackend().then(async backend => {
      if (!live) return;
      const subscription = backend.onDevicesChanged(() => {
        if (!live) return;
        scanFromNotification = true;
        void refreshDevices().catch(() => {});
      });
      stop = subscription;
      if (!subscription.ready) return;
      // A mount can arrive after the first scan while listening starts.
      // Keep the initial list visible and reconcile that gap just once.
      await Promise.all([firstScan, subscription.ready]);
      if (live && !scanFromNotification) await refreshDevices({ background: true });
    }).catch(() => {});
    return () => { live = false; stop?.(); };
  }, [refreshDevices]);

  const firstReadDone = !loadingTree && !loadingDevices && rekordboxOpen !== null;
  useEffect(() => {
    if (firstReadDone) onReady?.();
  }, [firstReadDone, onReady]);

  useEffect(() => {
    window_.current?.focus();
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  /** Ticks a stick's recorded selection back on, adding to what is ticked. */
  const restoreSelection = useCallback((read: DeviceSyncState) => {
    if (read.selected.length === 0) return;
    setTicked((current) => {
      const next = new Set(current);
      for (const playlist of read.selected) if (byId.has(playlist.libraryId)) next.add(playlist.libraryId);
      return next;
    });
  }, [byId]);

  const tickDevice = useCallback((path: string, on: boolean) => {
    resumedRepair.current = null;
    setTickedDevices((current) => {
      const next = new Set(current);
      if (on) next.add(path);
      else next.delete(path);
      return next;
    });
    // Ticking a stick brings its last selection back: the union across
    // ticked sticks, so a second stick adds to the first's rather than
    // replacing it. Unticking takes nothing away.
    if (on) void readDevice(path, restoreSelection);
  }, [readDevice, restoreSelection]);

  // rekordbox's Sync Manager opens on a device, choosing the first one whose
  // sync record it finds, and shows that record's selection ticked
  // (PlaylistSyncManager's constructor and handleCommonMessage, rekordbox
  // 7.2.19). Here the first stick with a record from this library is ticked
  // and its selection comes back, as ticking it by hand does. A stick with no
  // record is left unticked: nothing is guessed from names or paths, and
  // ticking it would only make it a destination. Nothing is chosen once a
  // stick is already ticked.
  useEffect(() => {
    if (!pendingRepair || loadingTree || loadingDevices || treeError || devicesError) return;
    let active = true;
    void getBackend().then(backend => backend.playlistTreeSnapshot()).then(({ context }) => {
      if (!active) return;
      const complete = context === pendingRepair.context
        && pendingRepair.playlists.every(id => byId.has(id))
        && pendingRepair.devices.every(saved => devices.some(device => device.path === saved.path && device.volumeId === saved.volumeId));
      choosePending.current = null;
      if (complete) {
        resumedRepair.current = pendingRepair;
        setTicked(new Set(pendingRepair.playlists));
        setTickedDevices(new Set(pendingRepair.devices.map(device => device.path)));
        setEjectAfterSync(pendingRepair.ejectAfterSync);
        setStatus([t("Your export selection was restored. Select SYNC to check the files again.")]);
      } else {
        setStatus([t("The library or a selected USB device changed. Select your playlists and devices again.")]);
      }
    }).catch(() => {
      if (!active) return;
      choosePending.current = null;
      setStatus([t("Could not restore the export selection. Select your playlists and devices again.")]);
    }).finally(() => {
      if (!active) return;
      storeRepairSelection(null);
      setPendingRepair(null);
    });
    return () => { active = false; };
  }, [pendingRepair, loadingTree, loadingDevices, treeError, devicesError, byId, devices, t]);

  useEffect(() => {
    if (pendingRepair) return;
    if (choosePending.current !== devices || loadingTree || loadingDevices || busy) return;
    if (devices.some((d) => !deviceReads.has(d.path))) return;
    choosePending.current = null;
    if (tickedDevices.size > 0) return;
    for (const { path } of devices) {
      const read = deviceReads.get(path)?.state;
      if (!read?.selected.some(p => byId.has(p.libraryId))) continue;
      setTickedDevices(new Set([path]));
      restoreSelection(read);
      break;
    }
  }, [pendingRepair, loadingTree, loadingDevices, busy, devices, deviceReads, tickedDevices, byId, restoreSelection]);

  // The iTunes column: the same tree machinery as the rekordbox column, over
  // its own flat list of folders and playlists.
  const itunesNodes = useMemo<readonly TreeNode[]>(() => itunes?.tree ?? [], [itunes]);
  const itunesById = useMemo(() => new Map(itunesNodes.map((n) => [n.id, n] as const)), [itunesNodes]);
  const itunesPlaylists = useMemo(() => itunesNodes.filter((n) => n.kind === "playlist"), [itunesNodes]);
  const itunesVisible = useMemo(() => visibleNodes(itunesNodes, itunesCollapsed), [itunesNodes, itunesCollapsed]);
  const itunesSelectedCount = itunesPlaylists.filter((n) => itunesTicked.has(n.id)).length;

  // A library's folders open one level deep, as the rekordbox column's do.
  const seedItunesCollapsed = (tree: readonly TreeNode[]) =>
    new Set(tree.filter((n) => n.kind === "folder" && n.depth > 1).map((n) => n.id));

  // The library is read afresh each time the manager opens: the file kept as
  // Preferences › Advanced › Database › iTunes Library File when one is
  // (#1375), otherwise the usual library — on macOS the Music app's own,
  // read through the iTunesLibrary framework, else the XML at its usual
  // place. A miss there is normal — the Media & Apple Music permission
  // denied, or no shared XML where the framework is not — and leaves the
  // column offering a file picker rather than showing an error. A kept file
  // that cannot be read says so, with the picker beside it. A file chosen
  // here is kept, so it is the one read next time; choosing it in
  // Preferences reads it here.
  const { update: updatePreferences } = usePreferencesContext();
  const savedItunes = preferences.advanced.itunesLibrary;
  const loadedItunesPath = useRef<string | null>(null);
  useEffect(() => {
    if (!showItunes) return;
    if (savedItunes !== "" && savedItunes === loadedItunesPath.current) return;
    let live = true;
    setItunesLoading(true);
    setItunesReadingUsual(savedItunes === "");
    setItunesError("");
    void getBackend()
      .then((backend) => savedItunes !== "" ? backend.itunesLibraryAt(savedItunes) : backend.itunesDefaultLibrary())
      .then((library) => {
        if (!live) return;
        if (!library) {
          // Nothing at the usual place, after a kept file was cleared with
          // the manager open: drop its tree so Import cannot read it.
          loadedItunesPath.current = null;
          setItunes(null);
          setItunesTicked(new Set());
          return;
        }
        loadedItunesPath.current = library.path;
        setItunes(library);
        setItunesTicked(new Set());
        setItunesCollapsed(seedItunesCollapsed(library.tree));
      })
      .catch((e: unknown) => {
        if (!live) return;
        setItunes(null);
        setItunesError(savedItunes !== ""
          ? t("Couldn’t read the iTunes library at {path}: {reason}", { path: savedItunes, reason: errorMessage(e) })
          : t("Couldn’t read the iTunes library."));
      })
      .finally(() => { if (live) setItunesLoading(false); });
    return () => { live = false; };
  }, [showItunes, savedItunes, t]);

  const chooseItunes = useCallback(() => {
    if (busy) return;
    setItunesError("");
    setItunesLoading(true);
    setItunesReadingUsual(false);
    void (async () => {
      try {
        const backend = await getBackend();
        const library = await backend.chooseItunesLibrary();
        if (!library) return;
        loadedItunesPath.current = library.path;
        setItunes(library);
        setItunesTicked(new Set());
        setItunesCollapsed(seedItunesCollapsed(library.tree));
        updatePreferences("advanced", { itunesLibrary: library.path });
      } catch (e) {
        setItunesError(errorMessage(e));
      } finally {
        setItunesLoading(false);
      }
    })();
  }, [busy, updatePreferences]);

  const canImportItunes = rekordboxOpen === false && itunes !== null && itunesSelectedCount > 0 && !busy;

  const importItunes = useCallback(() => {
    if (!itunes || !canImportItunes) return;
    // In tree order, so the playlists land filed as they are in iTunes.
    const ids = itunesNodes.filter((n) => isExportablePlaylist(n) && itunesTicked.has(n.id)).map((n) => n.id);
    setOperation("itunes");
    setImportFailed(false);
    setShowStatusDetails(false);
    setStatus([t("Importing from iTunes…")]);
    void (async () => {
      try {
        const backend = await getBackend();
        // Close the gap between the last poll and the click: rekordbox holds
        // the database, and importing writes to it.
        const summary = await backend.librarySummary();
        setRekordboxOpen(summary.readOnly);
        if (summary.readOnly) {
          setStatus([t("Quit rekordbox to import from iTunes.")]);
          return;
        }
        // rekordbox asks before replacing same-named lists (#152); Cancel
        // imports nothing.
        const report = await backend.importItunesSelected(itunes.path, ids, () => askToReplaceLists(backend, t));
        if (report === null) {
          setStatus([]);
          return;
        }
        // Show the imported playlists in the rekordbox column at once.
        setTree(await backend.playlistTree());
        setItunesTicked(new Set());
        const added = report.imported + report.existing;
        const lines = [`Imported ${report.playlists} playlists from iTunes (${added} tracks, ${report.imported} new).`];
        if (report.skipped.length > 0) lines.push(`Skipped ${report.skipped.length} tracks.`, ...report.skipped);
        setStatus(lines);
      } catch (e) {
        setImportFailed(true);
        setStatus([errorMessage(e)]);
      } finally {
        setOperation(null);
      }
    })();
  }, [itunes, canImportItunes, itunesNodes, itunesTicked, t]);

  const canSync = rekordboxOpen === false && selectedCount > 0 && tickedDevices.size > 0 && !busy && !loadingDevices && !pendingRepair;

  /** Formatting needs diskutil, so only macOS offers it. */
  const canFormat = useMemo(() => detectPlatform().mac, []);

  /** Rejects with the failure, so the dialog that asked can show it. */
  const formatDevice = async (device: Device, layout: FormatLayout) => {
    setOperation("format");
    setStatus([t("Formatting {device}…", { device: device.name })]);
    try {
      const backend = await getBackend();
      await backend.formatDevice(device.path, layout);
      // A FAT volume comes back upper-cased, so it may mount somewhere new:
      // what was read from the old path is gone either way.
      const forget = <T,>(current: ReadonlyMap<string, T>) => { const next = new Map(current); next.delete(device.path); return next; };
      // It stays open, as it was to reach Format, so what it holds now shows.
      // Read again when it is listed, even if the format keeps its path.
      invalidateDeviceRead(device.path);
      setCompletedReports(forget);
      await refreshDevices().catch(() => {});
      setStatus([t("{device}: Formatted.", { device: device.name })]);
      onSynced?.();
    } catch (e) {
      setStatus([t("{device}: Could not format. {reason}", { device: device.name, reason: errorMessage(e) })]);
      throw e;
    } finally {
      setOperation(null);
    }
  };

  const ejectDevice = async (device: Device) => {
    if (busy || loadingDevices) return;
    setOperation("eject");
    setEjectingPath(device.path);
    setStatus([`Ejecting ${device.name}…`]);
    try {
      const backend = await getBackend();
      await backend.ejectDevice(device.path, device.volumeId);
      setDevices(current => current.filter(d => d.path !== device.path));
      setExpandedDevices(current => new Set([...current].filter(path => path !== device.path)));
      invalidateDeviceRead(device.path);
      setStatus([`${device.name}: Safely ejected.`]);
      onSynced?.();
    } catch (e) {
      setStatus([`${device.name}: Could not eject. ${errorMessage(e)}`]);
    } finally {
      setEjectingPath(null);
      setOperation(null);
    }
  };

  const sync = useCallback(() => {
    if (!canSync) return;
    // In tree order, so the playlists land on the stick as they are filed.
    const playlists = nodes.filter((n) => isExportablePlaylist(n) && ticked.has(n.id)).map((n) => n.id);
    const resumed = resumedRepair.current;
    setOperation("sync");
    setCompletedReports(new Map());
    setStatus([t("Preparing for export…")]);
    setStatusDetail([]);
    void (async () => {
      try {
        const backend = await getBackend();
        // The device list can go stale between the last mount notification and
        // this click. Read it immediately before any import or export so a
        // stale /Volumes/name path cannot be handed to the sync workers.
        const currentDevices = await refreshDevices();
        const selectedDevices = currentDevices.filter(device => tickedDevices.has(device.path));
        const destinations = selectedDevices.map(device => device.path);
        if (resumed && resumed.devices.some(saved => !selectedDevices.some(current =>
          current.path === saved.path && current.volumeId === saved.volumeId))) {
          setStatus([t("The selected USB device changed. Select it again.")]);
          return;
        }
        const nameOf = (path: string) => currentDevices.find((d) => d.path === path)?.name ?? path;
        if (destinations.length === 0) {
          setStatus(["The selected USB device is no longer connected. Refresh and select it again."]);
          return;
        }
        // Close the interval between the last poll and the click: rekordbox
        // may have launched while the button was still visibly enabled.
        const summary = await backend.librarySummary();
        setRekordboxOpen(summary.readOnly);
        if (summary.readOnly) {
          setStatus([t("Quit rekordbox to enable synchronization.")]);
          return;
        }
        if (resumed && (await backend.playlistTreeSnapshot()).context !== resumed.context) {
          setStatus([t("The library changed. Reopen Sync Manager and select your playlists again.")]);
          return;
        }
        const catalogRevisions = new Map(Object.entries(resumed?.catalogRevisions ?? {}));
        let migrationContext = catalogRevisions.size ? resumed?.context : undefined;
        for (const device of selectedDevices) {
          if (catalogRevisions.has(device.path)) continue;
          const catalog = deviceReads.get(device.path)?.state;
          if (catalog?.catalogState !== "beforeSyncCore" || !catalog.catalogDifferences?.includes("playerPlaylists")) continue;
          const inspection = await backend.inspectDeviceCatalogs(device.path, true, device.volumeId);
          if (!inspection.migrationRevision || !inspection.migrationConflicts?.length) continue;
          const snapshot = await backend.playlistTreeSnapshot();
          if (!snapshot.context || !playlists.every(id => snapshot.nodes.some(node => node.id === id))
            || (migrationContext !== undefined && migrationContext !== snapshot.context)) {
            setStatus([t("The library changed. Reopen Sync Manager and select your playlists again.")]);
            return;
          }
          migrationContext = snapshot.context;
          const catalogRevision = await new Promise<string | null>(resolve => setMigrationPrompt({ device, inspection, resolve }));
          setMigrationPrompt(null);
          if (catalogRevision === null) {
            setStatus([t("Export cancelled during playlist review.")]);
            return;
          }
          catalogRevisions.set(device.path, catalogRevision);
          const connected = await refreshDevices();
          if (selectedDevices.some(saved => !connected.some(current => current.path === saved.path && current.volumeId === saved.volumeId))) {
            setStatus([t("The selected USB device changed. Refresh and select it again.")]);
            return;
          }
        }
        const missing = await backend.validateExportFiles(playlists);
        if (missing.length > 0) {
          const snapshot = await Promise.resolve().then(() => backend.playlistTreeSnapshot()).catch(() => null);
          const resume = snapshot?.context && playlists.every(id => snapshot.nodes.some(node => node.id === id)) ? {
            context: snapshot.context, playlists, ejectAfterSync,
            devices: selectedDevices.filter(device => destinations.includes(device.path)).map(({ path, volumeId }) => ({ path, volumeId })),
            ...(catalogRevisions.size ? { catalogRevisions: Object.fromEntries(catalogRevisions) } : {}),
          } : null;
          const proceed = await new Promise<boolean>(resolve => setMissingPrompt({ files: missing, resolve, resume }));
          setMissingPrompt(null);
          if (!proceed) {
            setStatus([t("Export cancelled because files are missing.")]);
            return;
          }
          const connected = await refreshDevices();
          if (selectedDevices.some(saved => destinations.includes(saved.path) && !connected.some(current =>
            current.path === saved.path && current.volumeId === saved.volumeId))) {
            setStatus([t("The selected USB device changed. Refresh and select it again.")]);
            return;
          }
        }
        if (migrationContext !== undefined) {
          const currentLibrary = await backend.librarySummary();
          setRekordboxOpen(currentLibrary.readOnly);
          if (currentLibrary.readOnly) {
            setStatus([t("Quit rekordbox to enable synchronization.")]);
            return;
          }
          const snapshot = await backend.playlistTreeSnapshot();
          if (snapshot.context !== migrationContext || !playlists.every(id => snapshot.nodes.some(node => node.id === id))) {
            setStatus([t("The library changed. Reopen Sync Manager and select your playlists again.")]);
            return;
          }
        }
        // SYNC only writes to the sticks; nothing on them comes back into the
        // library unless Import is clicked (#199).
        const ineligible = new Map<string, string>();
        for (const path of destinations) {
          const measured = estimates.get(path);
          const current = currentDevices.find(device => device.path === path);
          const peakBytes = measured?.estimate.peakBytes;
          // The estimate samples capacity separately from device discovery.
          // Confirm its refusal against the free space observed at preflight.
          if (measured && current && measured.volumeId === current.volumeId && !measured.estimate.unknownSize
            && measured.estimate.enoughSpace === false && peakBytes !== undefined
            && current.totalBytes > 0 && current.freeBytes < peakBytes) {
            ineligible.set(path, t("Not enough temporary space to sync safely"));
          }
        }
        const eligible = destinations.filter(path => !ineligible.has(path));
        if (eligible.length === 0) {
          setStatus([...ineligible].map(([path, message]) => `${nameOf(path)}: ${message}`));
          return;
        }
        let acceptingProgress = true;
        const stop = backend.onSyncProgress((progress) => {
          if (!acceptingProgress) return;
          if (progress.state === "writing") setStatus([t("Writing to {device}…", { device: nameOf(progress.path) })]);
          if (progress.state === "ejecting") setStatus([t("Ejecting {device}…", { device: nameOf(progress.path) })]);
        });
        let writtenReports: SyncDeviceReport[];
        try {
          const boundDevices = resumed?.devices ?? (migrationContext !== undefined ? selectedDevices : null);
          const expectedVolumes = boundDevices ? Object.fromEntries(boundDevices.map(device => [device.path, device.volumeId])) : undefined;
          const binding: [expectedVolumes?: Record<string, string> | undefined, migration?: SyncMigrationBinding] = migrationContext !== undefined
            ? [expectedVolumes, { libraryContext: migrationContext, catalogRevisions: Object.fromEntries(catalogRevisions) }]
            : expectedVolumes ? [expectedVolumes] : [];
          writtenReports = await backend.syncDevices(playlists, eligible, stickDefaults, undefined, ejectAfterSync, deleteUnlistedMusic, compatibilityFormat, verifyAll, xdjR1Support, ...binding);
        } finally {
          // A queued notification can arrive even after unsubscribing.
          acceptingProgress = false;
          stop();
        }
        const reports: SyncDeviceReport[] = [
          ...writtenReports,
          ...[...ineligible].map(([path, error]) => ({ path, error })),
        ];
        setCompletedReports(new Map(reports.flatMap(r => r.report ? [[r.path, r.report] as const] : [])));
        const outcomes = reports.flatMap(r => r.error
          ? [`${nameOf(r.path)}: ${r.error}`]
          : r.ejected ? [`${nameOf(r.path)}: Safely ejected.`]
          : r.ejectError ? [`${nameOf(r.path)}: Not ejected: ${r.ejectError}`] : []);
        const hasWarnings = reports.some(r => r.report && ((r.report.warnings?.length ?? 0) + r.report.skipped.length + r.report.failed.length > 0));
        setStatus(outcomes.length > 0 ? outcomes : [hasWarnings ? t("Sync complete with warnings.") : t("Sync complete.")]);
        setStatusDetail(reports.flatMap(r => [
          ...(r.report?.skipped ?? []).map(track => `${nameOf(r.path)}: ${t("Missing or unreadable")}: ${track}`),
          ...(r.report?.failed ?? []).map(track => `${nameOf(r.path)}: ${t("Could not be written")}: ${track}`),
          ...(r.report?.warnings ?? []).map(warning => `${nameOf(r.path)}: ${warning.reason === "source-unavailable"
            ? t("{track}: source unavailable; existing USB version kept", { track: warning.title })
            : warning.reason === "r1-format-excluded" ? t("{track}: format excluded from XDJ-R1", { track: warning.title })
            : warning.reason === "analysis-kept" ? t("{track}: source analysis unavailable; existing USB analysis kept", { track: warning.title })
            : warning.reason === "analysis-unavailable" ? t("{track}: exported without analysis", { track: warning.title })
            : warning.reason === "analysis-partial" ? t("{track}: exported with incomplete analysis", { track: warning.title })
            : warning.reason === "analysis-stale" ? t("{track}: audio changed; reanalyze it before exporting waveforms and cues", { track: warning.title })
            : t("{track}: could not update; existing USB version kept", { track: warning.title })}${warning.detail ? ` · ${warning.detail}` : ""}`),
          ...(r.report && !r.report.verified ? [`${nameOf(r.path)}: ${t("The written library did not read back correctly.")}`] : []),
        ]));
        // A track that could not be written does not stop the sync; tell the
        // user which ones were left out and why.
        const failures = reports.flatMap(r => (r.report?.failed ?? []).map(f => `${nameOf(r.path)}: ${f}`));
        if (failures.length > 0) {
          const shown = failures.slice(0, MAX_FAILURES_SHOWN);
          const more = failures.length - shown.length;
          void backend.tell(
            [t("The sync finished, but these tracks could not be written and were left out:"), ...shown,
              ...(more > 0 ? [t("…and {count} more. See the log for the full list.", { count: more })] : [])].join("\n\n"),
            t("Some tracks were left out"),
          );
        }
        // The write is complete. Keep the same operation lock until the
        // device list and contents have caught up, without calling it syncing.
        setOperation("sync-refresh");
        // What the sticks hold now, without touching the ticks.
        await refreshDevices().catch(() => {});
        await Promise.all(reports.filter(r => !r.ejected).map(({ path }) => readDevice(path, undefined, false)));
        onSynced?.();
      } catch (e) {
        setStatus([e instanceof Error || (e && typeof e === "object" && "message" in e) || typeof e === "string" ? errorMessage(e) : t("The sync could not be written.")]);
      } finally {
        setOperation(null);
      }
    })();
  }, [canSync, nodes, ticked, tickedDevices, deviceReads, estimates, stickDefaults, ejectAfterSync, deleteUnlistedMusic, compatibilityFormat, verifyAll, xdjR1Support, refreshDevices, readDevice, onSynced, t]);

  /** One line for a cue import: what changed, and what already matched. */
  const cuesResult = (device: string, result: { tracks: number; skipped: number; unchanged?: number; warnings?: string[] }) => {
    const unchanged = result.unchanged ?? 0;
    if (result.tracks === 0 && unchanged > 0 && result.skipped === 0 && !result.warnings?.length) {
      return t("{device}: cues and beat grids already match your library; nothing was changed.", { device });
    }
    const parts = [result.tracks === 1
      ? t("{device}: updated {count} track", { device, count: result.tracks })
      : t("{device}: updated {count} tracks", { device, count: result.tracks })];
    if (unchanged > 0) parts.push(t("{count} already up to date", { count: unchanged }));
    if (result.skipped > 0) parts.push(t("skipped {count}", { count: result.skipped }));
    return `${parts.join("; ")}.`;
  };

  const runUsbImport = (kinds: readonly ImportKind[], notes: readonly string[] = []) => {
    if (busy || tickedDevices.size === 0 || kinds.length === 0) return;
    setOperation("import");
    setLastImport(kinds);
    setImportFailed(false);
    setShowStatusDetails(false);
    setStatus([]);
    void (async () => {
      try {
        const backend = await getBackend();
        // No question first: clicking Import is the request, and what it
        // brings back was chosen in Preferences. rekordbox may have opened
        // since the last poll, though, and it holds the database.
        if (kinds.includes("ratings") && (await backend.librarySummary()).readOnly) throw new Error(t("Quit rekordbox to import track ratings."));
        // What was chosen but cannot be imported now, and why.
        const results: string[] = [...notes];
        for (const device of devices.filter(d => tickedDevices.has(d.path))) {
          // One kind at a time, so each is reported on its own and one that
          // fails does not keep the others from being brought in.
          for (const { kind, noun } of IMPORT_KINDS.filter(({ kind }) => kinds.includes(kind))) {
            setStatus([t("Waiting for USB activity to finish, then importing {kind} from {device}…", { kind: t(noun), device: device.name })]);
            try {
              const result = await backend.importUsb(device.path, kind === "cues", kind === "history", kind === "settings", kind === "ratings");
              if (kind === "cues") results.push(cuesResult(device.name, result));
              else if (kind === "history") {
                if (result.histories || !result.conflictingHistories?.length) results.push(result.histories === 1
                  ? t("{device}: imported {count} play-history entry.", { device: device.name, count: result.histories })
                  : result.histories
                    ? t("{device}: imported {count} play-history entries.", { device: device.name, count: result.histories })
                    : t("{device}: no new play-history entries.", { device: device.name }));
              }
              else if (kind === "ratings") {
                if (result.ratings || !result.warnings?.length) results.push(result.ratings === 1
                  ? t("{device}: imported {count} track rating.", { device: device.name, count: result.ratings })
                  : result.ratings
                    ? t("{device}: imported {count} track ratings.", { device: device.name, count: result.ratings })
                    : t("{device}: no new track ratings.", { device: device.name }));
              }
              // Kept as RBXport's My Settings: a stick synced later that has
              // none of its own is given them, as rekordbox's imported My
              // Settings go to the sticks it writes. Nothing in the library
              // changes, so say where they went rather than imply an update.
              else results.push(result.settings === 1
                ? t("{device}: imported {count} CDJ/mixer settings file. Sync gives it to USB devices that have no settings of their own.", { device: device.name, count: result.settings })
                : result.settings
                  ? t("{device}: imported {count} CDJ/mixer settings files. Sync gives them to USB devices that have no settings of their own.", { device: device.name, count: result.settings })
                  : t("{device}: no CDJ/mixer settings files found.", { device: device.name }));
              // So a history that arrived without its plays counted does not
              // look like a lost play count (#581).
              if (result.uncountedHistoryPlays) results.push(t("{device}: DJ Play Count was not changed for these entries because this USB has no verified history tracking.", { device: device.name }));
              if (result.warnings?.length) results.push(...result.warnings.map(warning => `${device.name}: ${warning}`));
              for (const history of result.ambiguousHistoryOrder ?? []) {
                results.push(t("{device}: History ‘{history}’ was left on the USB because the selected USB database has invalid play positions.", { device: device.name, history }));
              }
              for (const history of result.conflictingHistories ?? []) {
                results.push(t("{device}: History ‘{history}’ was left on the USB because Device Library and OneLibrary contain different new plays.", { device: device.name, history }));
              }
            } catch (e) {
              setImportFailed(true);
              results.push(`${device.name}: Couldn’t import ${noun}. ${errorMessage(e)}`);
            }
          }
        }
        setStatus(results);
        onSynced?.();
      } catch (e) {
        setImportFailed(true);
        setStatus([errorMessage(e)]);
      }
      finally { setOperation(null); }
    })();
  };

  /** The USB Export pane, where what Import brings back is chosen. */
  /** Opens Preferences › USB Export at the section a settings button is beside. */
  const openUsbExportPreferences = (target: UsbExportTarget) => {
    void getBackend()
      .then(backend => backend.openPreferences(target))
      .catch(() => false)
      .then(opened => { if (!opened) onOpenPreferences?.(target); });
  };

  const stoppableExports = [...exportJobs.values()].filter(job => isExportActive(job) && canStopExport(job));
  const body = (
    <div
      ref={window_}
      className={styles.window}
      data-windowed={windowed || undefined}
      // The backdrop closes on click; the window must not pass its own through.
      onMouseDown={(e) => e.stopPropagation()}
      role="dialog"
      aria-modal={windowed ? undefined : "true"}
      aria-label="Sync Manager"
      tabIndex={-1}
    >
      <header
        className={styles.titlebar}
        onMouseDown={windowed ? startWindowDrag : undefined}
        onDoubleClick={windowed ? toggleWindowMaximise : undefined}
      >
        {windowed ? null : (
          <button type="button" className={styles.close} onClick={onClose} aria-label="Close">
            ✕
          </button>
        )}
        Sync Manager
      </header>
      <div className={styles.body}>
        {showItunes ? <>
        <section className={styles.column} aria-label="iTunes">
          <div className={styles.headingRow}>
            <div>
              <h2 className={styles.heading}>iTunes</h2>
              <p className={styles.columnNote}>
                {itunes ? `${itunesSelectedCount} of ${itunesPlaylists.length} playlists selected` : "No iTunes library"}
              </p>
            </div>
            <button type="button" className={styles.refresh} disabled={busy || itunesLoading} onClick={chooseItunes}>
              {itunes ? "Change…" : "Choose…"}
            </button>
          </div>
          <div className={styles.list} role="tree" aria-label="iTunes playlists">
            {playlistRows(itunesVisible, itunesNodes, itunesById, itunesTicked, itunesCollapsed,
              setItunesTicked, setItunesCollapsed, busy, "itunes")}
            {itunesLoading ? <>
                <p className={styles.empty}>Reading iTunes library…</p>
                {/* macOS's Music library agent can hold a read back for minutes (rbl_db::itunes::framework). */}
                {itunesOnMac && itunesReadingUsual ? <p className={styles.empty}>The first read of the Music library can take a few minutes.</p> : null}
              </>
              : itunesError ? <p className={styles.empty} role="alert">{itunesError}</p>
              : !itunes ? <p className={styles.empty}>{itunesOnMac
                ? "No Music library was found. Allow RBXport in System Settings > Privacy & Security > Media & Apple Music, or export the library in Music with File > Library > Export Library… and choose the file."
                : "No iTunes or Music library was found. Turn on “Share Library XML with other applications” in Music, then choose the file."}</p>
              : itunesNodes.length === 0 ? <p className={styles.empty}>This iTunes library has no playlists.</p> : null}
          </div>
        </section>

        <div className={styles.middleSlim}>
          <button
            type="button"
            className={styles.sync}
            onClick={importItunes}
            disabled={!canImportItunes}
            title={rekordboxOpen ? "Quit rekordbox to import from iTunes." : undefined}
            aria-label="Import selected iTunes playlists"
            aria-busy={operation === "itunes" || undefined}
          >
            {operation === "itunes" ? <><LoaderCircle size={16} className={styles.spinner} aria-hidden="true" /> Importing…</> : <><span>SYNC</span><ArrowRight size={16} aria-hidden="true" /></>}
          </button>
        </div>
        </> : null}

        <section className={styles.column} aria-label="rbxport">
          <div className={styles.headingRow}>
            <div><h2 className={styles.heading}>rbxport</h2><p className={styles.columnNote}>{selectedCount} of {playlists.length} playlists selected</p></div>
            <button type="button" className={styles.textButton} disabled={busy || selectedCount === 0}
              onClick={() => setTicked(new Set())}>Clear selection</button>
          </div>
          <div className={styles.search}>
            <Search size={14} aria-hidden="true" />
            <input type="search" aria-label="Search playlists" placeholder="Search playlists" value={query} onChange={e => setQuery(e.currentTarget.value)} />
            {query ? <button type="button" aria-label="Clear playlist search" onClick={() => setQuery("")}><X size={14} aria-hidden="true" /></button> : null}
          </div>
          <div className={styles.list} role="tree" aria-label="Playlists">
            {/* rekordbox roots this column at [Playlists], whose box ticks or
                clears every playlist at once. A search lists matches flat,
                so the root is not shown then. */}
            {!search && nodes.length > 0 ? (
              <div
                className={styles.row}
                role="treeitem"
                aria-expanded={allOpen}
                aria-selected={allState === "on"}
                style={{ paddingLeft: "8px" }}
              >
                <button
                  type="button"
                  className={styles.twisty}
                  data-open={allOpen ? "" : undefined}
                  aria-label={allOpen ? `Collapse ${t("Playlists")}` : `Expand ${t("Playlists")}`}
                  onClick={() => setAllOpen((open) => !open)}
                />
                <label className={styles.rowSelection} data-disabled={busy || playlists.length === 0 || undefined}>
                  <FolderIcon className={styles.icon} />
                  <span className={styles.name}>{t("Playlists")}</span>
                  <TickBox state={allState} label={t("Playlists")} disabled={busy || playlists.length === 0}
                    onChange={(on) => setTicked(on ? new Set(playlists.map((n) => n.id)) : new Set())} />
                </label>
              </div>
            ) : null}
            {playlistRows(visible, nodes, byId, ticked, collapsed, setTicked, setCollapsed, busy, search ? "search" : "tree")}
            {libraryLoading ? <p className={styles.empty} role="status">{t("Please wait (loading database)…")}</p>
              : loadingTree ? <p className={styles.empty}>Loading playlists…</p>
              : treeError ? <p className={styles.empty} role="alert">{treeError}</p>
              : nodes.length === 0 ? <p className={styles.empty}>No playlists yet. Create a playlist in your library to get started.</p>
              : visible.length === 0 ? <p className={styles.empty}>No playlists match “{query.trim()}”.</p> : null}
          </div>
        </section>

        <div className={styles.middle}>
          <div className={styles.syncActions}>
          <div className={styles.actionRow}>
          <button
            type="button"
            className={`${styles.sync} ${styles.actionButton}`}
            onClick={sync}
            disabled={!canSync}
            title={rekordboxOpen ? "Quit rekordbox to enable synchronization." : undefined}
            aria-label="SYNC"
            aria-busy={busy || undefined}
            aria-describedby="sync-selection-hint"
          >
            {operation === "sync" || operation === "sync-refresh" ? <><LoaderCircle size={16} className={styles.spinner} aria-hidden="true" /><span>{operation === "sync-refresh" ? t("Refreshing…") : "Syncing…"}</span></> : <><span>SYNC</span><ArrowRight size={16} aria-hidden="true" /></>}
          </button>
          <button type="button" className={`${styles.button} ${styles.actionPreferences}`} onClick={() => openUsbExportPreferences("usbExportSync")}
            aria-label={t("Change sync preferences")} title={t("Change sync preferences")}>
            <Settings2 size={14} aria-hidden="true" />
          </button>
          </div>
          <label className={styles.option} data-disabled={busy || undefined}>
            <input type="checkbox" className={styles.tick} checked={ejectAfterSync} disabled={busy}
              aria-label="Eject after syncing" onChange={e => setEjectAfterSync(e.currentTarget.checked)} />
            <span>Eject after syncing</span>
          </label>
          </div>
          <div className={styles.importActions}>
          <div className={styles.actionRow}>
          <button type="button" className={`${styles.sync} ${styles.actionButton}`} onClick={() => runUsbImport(importKinds, importBlockedNotes)}
            disabled={busy || tickedDevices.size === 0 || importKinds.length === 0}
            aria-describedby={importDeadReason ? "import-blocked-hint" : undefined}
            title={importTitle}>
            {operation === "import" ? <><LoaderCircle size={16} className={styles.spinner} aria-hidden="true" /><span>{t("Importing…")}</span></> : <><ArrowLeft size={16} aria-hidden="true" /><span>{t("Import")}</span></>}
          </button>
          <button type="button" className={`${styles.button} ${styles.actionPreferences}`} onClick={() => openUsbExportPreferences("usbExportImport")}
            aria-label={t("Change import preferences")} title={t("Change import preferences")}>
            <Settings2 size={14} aria-hidden="true" />
          </button>
          </div>
          {importDeadReason ? (
            <p id="import-blocked-hint" className={styles.importHint}>
              {importDeadReason}{" "}
              <button type="button" className={styles.linkButton} onClick={() => openUsbExportPreferences("usbExportImport")}>{t("Open Preferences")}</button>
            </p>
          ) : null}
          {importFailed && lastImport ? <button type="button" className={styles.button} onClick={() => runUsbImport(lastImport)} disabled={busy || tickedDevices.size === 0}>
            Retry import
          </button> : null}
          </div>
        </div>

        <section className={styles.column} aria-label="Device">
          <div className={styles.headingRow}>
            <div><h2 className={styles.heading}>Device</h2><p className={styles.columnNote}>{tickedDevices.size} of {devices.length} selected</p></div>
            <button
              type="button"
              className={styles.refresh}
              onClick={() => void refreshDevices({ retryEstimate: true }).catch(() => {})}
              disabled={busy || loadingDevices}
            >
              {loadingDevices ? "Refreshing…" : "Refresh"}
            </button>
          </div>
          {devicesError ? <p className={styles.empty} role="alert">{devicesError}</p> : null}
          <div className={styles.list} role="tree" aria-label="Devices">
            {devices.map((device) => {
              const on = tickedDevices.has(device.path);
              const expanded = expandedDevices.has(device.path);
              const { state: read, error: readError } = deviceReads.get(device.path) ?? {};
              const job = exportJobs.get(device.path);
              const report = completedReports.get(device.path);
              const readAlert = readError === undefined ? null : <p className={expanded ? undefined : styles.capacity} role="alert">{readError}</p>;
              const fileSystem = device.fileSystem?.toUpperCase().replace(/^VFAT$|^MSDOS$/, "FAT") || "Unknown filesystem";
              const free = device.totalBytes > 0 ? `${device.freeBytes === 0 ? "0.0 GB" : formatSpace(device.freeBytes)} free (${Math.round(device.freeBytes / device.totalBytes * 100)}%)` : "Space unknown";
              const freePercent = device.totalBytes > 0 ? Math.max(0, Math.min(100, device.freeBytes / device.totalBytes * 100)) : null;
              const usedPercent = freePercent === null ? null : 100 - freePercent;
              const used = device.totalBytes > 0 ? formatSpace(Math.max(0, device.totalBytes - device.freeBytes)) || "0.0 GB" : "";
              // What the ticked playlists would add, net of what the sync
              // takes off: the stick's own copies are already in "used".
              const measured = on ? estimates.get(device.path) : undefined;
              const estimate = measured?.volumeId === device.volumeId ? measured?.estimate : undefined;
              const calculating = on && estimatesLoading;
              const knownSize = estimate !== undefined && !estimate.unknownSize;
              const net = knownSize ? (estimate.netAdditionalBytes ?? estimate.copyBytes - estimate.freeBytes) : 0;
              const adding = Math.max(0, net);
              const freeing = Math.max(0, -net);
              const projectedFree = estimate?.projectedFreeBytes ?? Math.max(0, device.freeBytes - net);
              const retainedPercent = usedPercent === null ? null : Math.max(0, usedPercent - freeing / device.totalBytes * 100);
              const addPercent = usedPercent !== null && device.totalBytes > 0 ? Math.min(100 - usedPercent, adding / device.totalBytes * 100) : 0;
              const overBy = adding - device.freeBytes;
              const approx = estimate?.approximate ? "~" : "";
              const spaceAfterSync = knownSize ? `${approx}${formatSpace(projectedFree) || "0 MB"}` : "";
              const estimateTitle = knownSize ? [
                t("{count} tracks to copy ({size})", { count: estimate.tracksNew + estimate.tracksChanged, size: formatSpace(estimate.copyBytes) || "0 MB" }),
                t("{count} already on the stick ({size})", { count: estimate.tracksKept, size: formatSpace(estimate.reuseBytes) || "0 MB" }),
                t("{count} to remove ({size})", { count: estimate.tracksRemoved, size: formatSpace(estimate.freeBytes) || "0 MB" }),
              ].join("\n") : undefined;
              return <div key={device.path} className={styles.device} role="treeitem" aria-expanded={expanded} data-ticked={on || undefined}>
                <div className={styles.row}>
                  <button type="button" className={styles.twisty} data-open={expanded ? "" : undefined}
                    aria-label={`${expanded ? "Collapse" : "Expand"} ${device.name}`} disabled={busy} onClick={() => {
                      setExpandedDevices(current => toggle(current, device.path));
                      if (!expanded) void readDevice(device.path);
                    }} />
                  <label className={styles.rowSelection} data-disabled={busy || undefined}>
                  <span className={styles.name} title={device.path}>{device.name}</span>
                  <TickBox state={on ? "on" : "off"} label={device.name} disabled={busy} onChange={(next) => tickDevice(device.path, next)} />
                  </label>
                  <button type="button" className={styles.ejectButton}
                    aria-label={`Eject ${device.name}`} title={`Safely eject ${device.name}`}
                    disabled={busy || loadingDevices} aria-busy={ejectingPath === device.path || undefined}
                    onClick={() => void ejectDevice(device)}>
                    {ejectingPath === device.path
                      ? <LoaderCircle size={14} className={styles.spinner} aria-hidden="true" />
                      : <EjectIcon />}
                  </button>
                </div>
                <div className={styles.storage}>
                  <p className={styles.capacity}>{fileSystem}{device.totalBytes > 0 ? ` · ${formatSpace(device.totalBytes)} total` : ""}</p>
                  {read?.catalogState && !readError && !busy ? <p className={styles.capacity} role="status">
                    {t(deviceCatalogStatus(read.catalogState, Boolean(read.catalogDifferences?.length)))}
                  </p> : null}
                  <div className={styles.spaceBar} role={freePercent === null ? "img" : "meter"}
                    aria-label={`${device.name} storage used`} aria-valuemin={usedPercent === null ? undefined : 0}
                    aria-valuemax={usedPercent === null ? undefined : 100} aria-valuenow={retainedPercent === null ? undefined : Math.min(100, retainedPercent + addPercent)}
                    aria-valuetext={usedPercent === null ? t("Space unknown") : knownSize ? t("{used} used now; {free} left after sync", { used, free: spaceAfterSync }) : t("{used} used; {free}", { used, free })} title={estimateTitle ? `${free}\n${estimateTitle}` : free}>
                    {retainedPercent !== null ? <span style={{ width: `${retainedPercent}%` }} /> : null}
                    {addPercent > 0 ? <span className={styles.pending} data-over={overBy > 0 || undefined} style={{ width: `${addPercent}%` }} /> : null}
                  </div>
                  <div className={styles.storageLabels}>
                    {usedPercent !== null ? <span><i aria-hidden="true" /><span>{used} used</span></span> : null}
                    {adding > 0 ? <span className={styles.pendingLabel} data-over={overBy > 0 || undefined}><i aria-hidden="true" /><span>{overBy > 0
                      ? t("{size} to add, {over} more than fits", { size: `${approx}${formatSpace(adding)}`, over: formatSpace(overBy) })
                      : t("{size} to add", { size: `${approx}${formatSpace(adding)}` })}</span></span> : null}
                    {adding === 0 && freeing > 0 ? <span>{t("Frees {size}", { size: formatSpace(freeing) })}</span> : null}
                    <span>{free}</span>
                  </div>
                  {device.accessDenied ? <p className={styles.exportError} role="alert">
                    {detectPlatform().mac
                      ? t("macOS did not let RBXport open this drive. In System Settings > Privacy & Security > Files & Folders (or Full Disk Access), allow RBXport to use Removable Volumes, then click Refresh.")
                      : t("RBXport was not allowed to open this drive. Check that your account can read and write it, then click Refresh.")}
                  </p> : null}
                  {device.unreadable ? <p className={styles.exportError} role="alert">
                    {t("RBXport could not read this drive, so what is on it is unknown. Reconnect it and click Refresh.")}
                  </p> : null}
                  {calculating || estimate ? <p className={styles.estimate} aria-live="polite">
                    {calculating ? t("Calculating space…") : estimate?.error || (estimate && <>
                      {estimate.unknownSize ? t("Space estimate is incomplete") : t("{space} left after sync", { space: spaceAfterSync })}
                      {knownSize && estimate.peakBytes !== undefined ? ` · ${t("Needs {space} free while syncing", { space: `${approx}${formatSpace(estimate.peakBytes) || "0 MB"}` })}` : ""}
                      {knownSize && estimate.enoughSpace === false ? <span role="alert"> · {t("Not enough temporary space to sync safely")}</span> : null}
                      {(estimate.keptExisting ?? 0) > 0 ? ` · ${t("{count} existing tracks kept because their sources are unavailable", { count: estimate.keptExisting ?? 0 })}` : ""}
                    </>)}
                  </p> : null}
                  {job ? <div className={styles.exportProgress} data-state={job.state}>
                    <ExportProgressDetails job={job} name={device.name} buttonClass={styles.button} />
                    {job.state === "failed" ? <span className={styles.exportError} role="alert">
                      {job.title || "The export failed before the device could be verified. Check that it is connected, writable, and has enough free space."}
                    </span> : null}
                  </div> : null}
                  {report ? <div className={styles.exportReport} aria-label={`${device.name} export report`}>
                      <span><strong>{report.tracksAdded}</strong> tracks added</span>
                      <span><strong>{report.removed}</strong> tracks removed</span>
                      <span><strong>{report.tracksUpdated}</strong> tracks updated</span>
                      <span><strong>{Math.max(0, report.tracks - report.tracksAdded - report.tracksUpdated)}</strong> unchanged</span>
                      {report.skipped.length > 0 ? <span className={styles.exportWarning}><strong>{report.skipped.length}</strong> missing</span> : null}
                      {(report.keptExisting ?? 0) > 0 ? <span className={styles.exportWarning}>{t("{count} existing versions kept", { count: report.keptExisting ?? 0 })}</span> : null}
                      {(report.converted ?? 0) > 0 ? <span>{t("{count} tracks converted", { count: report.converted ?? 0 })}</span> : null}
                      {report.upToDate ? <span>{t("Already up to date")}</span> : null}
                  </div> : null}
                </div>
                {expanded ? <div className={styles.library} role="group" aria-label={`${device.name} library`}>
                  {readAlert ?? (read === undefined ? <div className={styles.libraryNote}>Reading…</div>
                    : <DeviceLibraries libraries={read.libraries ?? [{ name: "Device Library", nodes: read.onDevice.map((name, i) => ({ id: String(i+1), parentId: "0", name, folder: false })) }]} />)}
                  {canFormat ? <button type="button" className={`${styles.button} ${styles.formatButton}`} disabled={busy}
                    onClick={() => setFormatTarget(device)}>{t("Format USB…")}</button> : null}
                </div> : readAlert}
              </div>;
            })}
            {devices.length === 0 ? <p className={styles.empty}>{loadingDevices ? "Looking for USB devices…" : "Connect a USB device, then click Refresh."}</p> : null}
          </div>
        </section>
      </div>
      <footer className={styles.footer}>
        <div className={styles.status} data-error={importFailed || undefined} role={importFailed ? "alert" : "status"} aria-live="polite">
          {busy ? <LoaderCircle size={16} className={styles.spinner} aria-hidden="true" /> : null}
          <div className={showStatusDetails ? styles.statusDetails : undefined} title={status.join("\n")}>
          {status.length > 0 ? status.join(" · ") : null}
          {showStatusDetails && statusDetail.length > 0
            ? <ul className={styles.statusList}>{statusDetail.map((line, i) => <li key={i}>{line}</li>)}</ul> : null}
          {status.length === 0 ? <span className={styles.selectionSummary}>{selectionSummary}</span> : null}
          {status.length === 0 ? <span id="sync-selection-hint" className={styles.idleStatus} data-warn={rekordboxOpen || undefined}>{syncHint}</span> : null}
          </div>
          {status.length > 1 || importFailed || statusDetail.length > 0 ? <button type="button" className={styles.detailsButton} onClick={() => setShowStatusDetails(open => !open)}>
            {showStatusDetails ? "Hide details" : "Show details"}
          </button> : null}
        </div>
        {status.length > 0 ? <span id="sync-selection-hint" hidden>{syncHint}</span> : null}
        {stoppableExports.length > 1 ? <button type="button" className={styles.button}
          onClick={() => void getBackend().then(backend => Promise.all(stoppableExports.map(job => backend.cancelExport(job.path))))
            .catch(() => setStatus([t("Could not stop the export. Try again.")]))}>
          {t("Stop all exports")}
        </button> : null}
        <button type="button" className={styles.button} onClick={onClose}>
          {busy ? "Run in background" : "Close"}
        </button>
      </footer>
    </div>
  );

  const dialogs = <>
    {migrationPrompt ? <PlaylistMigrationDialog
      key={migrationPrompt.device.volumeId}
      device={migrationPrompt.device} inspection={migrationPrompt.inspection} onChoose={migrationPrompt.resolve} /> : null}
    {missingPrompt ? <MissingFilesDialog files={missingPrompt.files} onChoose={missingPrompt.resolve} onRepair={async () => {
      const backend = await getBackend();
      if (!await backend.openMissingFiles()) {
        if (!onOpenMissingFiles) throw new Error("No main window available");
        await onOpenMissingFiles();
      }
      if (!window_.current) return;
      storeRepairSelection(missingPrompt.resume);
      missingPrompt.resolve(false);
      onClose();
    }} /> : null}
    {formatTarget ? <FormatDeviceDialog
      device={formatTarget}
      onFormat={layout => formatDevice(formatTarget, layout)}
      onClose={() => setFormatTarget(null)}
    /> : null}
  </>;

  if (windowed) return <>{body}{dialogs}</>;
  return (
    <>
      <div className={styles.backdrop} onMouseDown={onClose} role="presentation">
        {body}
      </div>
      {dialogs}
    </>
  );
}

function DeviceLibraries({ libraries }: { libraries: NonNullable<DeviceSyncState["libraries"]> }) {
  if (libraries.length === 0) return <p className={styles.libraryNote}>No libraries on this device yet.</p>;
  return <>{libraries.map(library => {
    const children = (parent: string, ancestors: Set<string>): React.ReactNode => library.nodes
      .filter(node => node.parentId === parent && !ancestors.has(node.id))
      .map(node => node.folder ? <details key={node.id} open role="treeitem">
        <summary><FolderIcon className={styles.icon} /> {node.name}</summary>
        <div role="group">{children(node.id, new Set([...ancestors, node.id]))}</div>
      </details> : <div key={node.id} className={styles.playlistLeaf} role="treeitem"><ListIcon className={styles.icon} /> {node.name}</div>);
    return <details key={library.name} open role="treeitem">
      <summary>{library.name}</summary>
      <div role="group"><details open role="treeitem">
        <summary><FolderIcon className={styles.icon} /> Playlists</summary>
        <div role="group">{library.nodes.length ? children("0", new Set()) : <p className={styles.libraryNote}>No playlists on this device yet.</p>}</div>
      </details></div>
    </details>;
  })}</>;
}

/** The standalone webview mounts the same manager with shared preferences. */
export function SyncWindow() {
  const [ready, setReady] = useState(false);
  useShowWindowWhenReady(ready);
  const markReady = useCallback(() => setReady(true), []);
  const store = usePreferencesStore();
  const close = useCallback(() => {
    void getBackend().then((backend) => backend.closeWindow());
  }, []);
  return (
    <PreferencesProvider value={store}>
      <SyncManager windowed onClose={close} onReady={markReady} />
    </PreferencesProvider>
  );
}
