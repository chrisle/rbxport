/**
 * The panel a selected device opens: six tabs across the top — General,
 * Category, Sort, Column, Color, My Settings — and the tab's body beneath.
 *
 * Drawn from the captures docs/screenshots 9.08.22 to 9.08.41 PM (rekordbox
 * 7.2.11, the TEST stick). The strip and every measurement in the tabs come
 * from them; My Settings has no capture and says so.
 *
 * The settings are the stick's own files, read when the panel opens and
 * written on every change — there is no Apply button in the captures. Each
 * write resolves to what the stick now holds, which is what is shown, so a
 * write that did not take cannot leave the panel claiming it did.
 */
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";

import { useTranslation } from "@/i18n";
import { getBackend } from "@/ipc/client";
import type { CatalogChanges as CatalogDelta, CatalogDifference, CatalogInspection, CatalogPlaylistConflict, CatalogTrackChanges, CatalogTrackConflict, CatalogTrackField, Device, DeviceCatalogBackup, DeviceDuplicatePreview, DeviceSettings, MigrationChoice, MigrationConflict, TreeNode } from "@/ipc/types";
import { colorDot } from "@/lib/colorNames";
import { deviceCatalogStatus } from "@/lib/deviceCatalogStatus";
import { errorMessage } from "@/lib/errorMessage";
import { formatBpm } from "@/lib/format";
import { usePreferences } from "@/store/usePreferences";
import { ColorTab } from "./ColorTab";
import { ColumnTab } from "./ColumnTab";
import { DeviceBackupPanel } from "./DeviceBackupPanel";
import styles from "./DevicePanel.module.css";
import { GeneralTab } from "./GeneralTab";
import { ListPairTab } from "./ListPairTab";
import { MySettingsTab } from "./MySettingsTab";

/** The six, in the order and with the wording of the capture [OBS]. */
const TABS = [
  { id: "general", label: "General" },
  { id: "category", label: "Category" },
  { id: "sort", label: "Sort" },
  { id: "column", label: "Column" },
  { id: "color", label: "Color" },
  { id: "mySettings", label: "My Settings" },
] as const;

export type DeviceTab = (typeof TABS)[number]["id"];

const CATALOG_DIFFERENCES: Record<CatalogDifference, string> = {
  missingPlayerCatalog: "A player catalog is missing",
  playerTracks: "Tracks differ between the player catalogs",
  playerPlaylists: "Playlists differ between the player catalogs",
  playerHistory: "Play history differs between the player catalogs",
  playerMyTagOwner: "My Tag owners differ between Device Library and OneLibrary",
  syncCoreTracks: "SyncCore tracks differ from OneLibrary",
  syncCorePlaylists: "SyncCore playlists differ from OneLibrary",
  syncCoreHistory: "SyncCore history differs from OneLibrary",
  syncCoreCues: "SyncCore cues differ from OneLibrary",
  syncCoreHotCueBanks: "SyncCore Hot Cue Banks differ from OneLibrary",
  syncCoreMyTags: "SyncCore My Tags differ from OneLibrary",
  syncCoreRecommendations: "SyncCore recommendations differ from OneLibrary",
  syncCoreArtwork: "SyncCore artwork differs from OneLibrary",
  syncCoreSettings: "SyncCore device settings differ from OneLibrary",
};

function CatalogChanges({ changes, playlists = false }: { changes: CatalogDelta; playlists?: boolean }) {
  const t = useTranslation();
  const sides = [
    { label: t("Device Library only"), counts: changes.deviceLibraryOnly },
    { label: t("OneLibrary only"), counts: changes.oneLibraryOnly },
    { label: t("Matching changes"), counts: changes.matching },
  ].filter(({ counts }) => counts.additions + counts.deletions + counts.edits > 0);
  const compatible = changes.compatibleEdits ?? 0;
  if (!sides.length && !changes.divergent && !changes.deleteVersusEdit && !changes.ambiguous && !compatible) return null;
  return (
    <div>
      <h3>{t(playlists ? "Playlist and folder changes compared with SyncCore" : "Track changes compared with SyncCore")}</h3>
      <ul>
        {sides.map(({ label, counts }) => (
          <li key={label}>{t("{catalog} · {additions} added, {deletions} deleted, {edits} edited", { catalog: label, ...counts })}</li>
        ))}
        {compatible > 0 && <li>{t("Compatible edits to different fields · {count}", { count: compatible })}</li>}
        {changes.divergent > 0 && <li>{t(playlists ? "Different changes to the same playlist or folder · {count}" : "Different changes to the same track · {count}", { count: changes.divergent })}</li>}
        {changes.deleteVersusEdit > 0 && <li>{t("Deleted in one catalog and edited in the other · {count}", { count: changes.deleteVersusEdit })}</li>}
        {changes.ambiguous > 0 && <li>{t(playlists ? "Playlists and folders that need review · {count}" : "Track paths that need review · {count}", { count: changes.ambiguous })}</li>}
      </ul>
    </div>
  );
}

const TRACK_FIELDS: Record<CatalogTrackField, string> = {
  artist: "Artist",
  album: "Album",
  genre: "Genre",
  label: "Label",
  key: "Key",
  title: "Track Title",
  analysis: "Analysis file",
  bpm: "BPM",
  rating: "Rating",
  color: "Color",
  comment: "Comments",
};

/** A colour shows its stock name, since each catalog can rename its colours. */
function trackFieldText(t: (text: string) => string, field: CatalogTrackField, value: string | number): string {
  if (typeof value === "string" || field === "rating") return String(value);
  if (field === "bpm") return formatBpm(value);
  return t(colorDot(value)) || (value ? String(value) : "");
}

function TrackConflictDetails({ conflict }: { conflict: CatalogTrackConflict }) {
  const t = useTranslation();
  const [open, setOpen] = useState(false);
  const deleted = conflict.reason === "deleteVersusEdit";
  return (
    <details onToggle={event => setOpen(event.currentTarget.open)}>
      <summary>{conflict.title || conflict.path} · {t(deleted ? "Deletion and edit" : "Different edits")}</summary>
      {open && (
        <>
          {conflict.title && <p>{conflict.path}</p>}
          {conflict.fields.map(({ field, baseline, deviceLibrary, oneLibrary }) => (
            <section key={field} aria-label={t(TRACK_FIELDS[field])}>
              <h4>{t(TRACK_FIELDS[field])}</h4>
              <ul>
                {[
                  { catalog: t("SyncCore"), value: baseline, absent: "Not in this catalog" },
                  { catalog: t("Device Library"), value: deviceLibrary, absent: "Deleted" },
                  { catalog: t("OneLibrary"), value: oneLibrary, absent: "Deleted" },
                ].map(({ catalog, value, absent }) => (
                  <li key={catalog}>{catalog} · {value === null ? t(absent) : trackFieldText(t, field, value) || t("No value")}</li>
                ))}
              </ul>
            </section>
          ))}
        </>
      )}
    </details>
  );
}

/** Every track the review can name, with a note when the device has more. */
function TrackReview({ changes }: { changes: CatalogTrackChanges }) {
  const t = useTranslation();
  const [open, setOpen] = useState(false);
  const { conflicts = [], ambiguousPaths = [] } = changes;
  const conflictCount = changes.divergent + changes.deleteVersusEdit;
  return (
    <>
      {conflicts.map(conflict => <TrackConflictDetails key={conflict.path} conflict={conflict} />)}
      {conflicts.length > 0 && conflicts.length < conflictCount && (
        <p>{t("Showing {shown} of {count} conflicting tracks.", { shown: conflicts.length, count: conflictCount })}</p>
      )}
      {ambiguousPaths.length > 0 && (
        <details onToggle={event => setOpen(event.currentTarget.open)}>
          <summary>{t("Track paths to review")}</summary>
          {open && (
            <>
              <ul>
                {ambiguousPaths.map((paths, index) => (
                  <li key={index}>{paths.map(path => path || t("No file path")).join(" · ")}</li>
                ))}
              </ul>
              {ambiguousPaths.length < changes.ambiguous && (
                <p>{t("Showing {shown} of {count} track paths.", { shown: ambiguousPaths.length, count: changes.ambiguous })}</p>
              )}
            </>
          )}
        </details>
      )}
    </>
  );
}

function PlaylistConflictDetails({ conflict }: { conflict: CatalogPlaylistConflict }) {
  const t = useTranslation();
  const [open, setOpen] = useState(false);
  const versions = [
    { label: t("SyncCore"), playlist: conflict.baseline },
    { label: t("Device Library"), playlist: conflict.deviceLibrary },
    { label: t("OneLibrary"), playlist: conflict.oneLibrary },
  ];
  return (
    <details onToggle={event => setOpen(event.currentTarget.open)}>
      <summary>{[...conflict.baseline.parent, conflict.baseline.name].join(" / ")} · {t(conflict.reason === "deleteVersusEdit" ? "Deletion and edit" : "Different edits")}</summary>
      {open && versions.map(({ label, playlist }) => (
        <section key={label} aria-label={label}>
          <h4>{label}</h4>
          {playlist ? (
            <>
              <p>{[...playlist.parent, playlist.name].join(" / ")} · {t("Position {position}", { position: playlist.position })}</p>
              {playlist.tracks.length > 0 ? (
                <ol>
                  {playlist.tracks.map((track, index) => (
                    <li key={index}>{track.title || track.path}{track.title && <small> · {track.path}</small>}</li>
                  ))}
                </ol>
              ) : !playlist.folder && <p>{t("Empty playlist")}</p>}
            </>
          ) : <p>{t("Deleted")}</p>}
        </section>
      ))}
    </details>
  );
}

function MigrationReview({ conflicts, preview, onPreview, onBack, onClose, onApply, disabled }: {
  conflicts: MigrationConflict[];
  preview: boolean;
  onPreview: () => void;
  onBack: () => void;
  onClose: () => void;
  onApply: ((excluded: MigrationChoice[]) => void) | undefined;
  disabled: boolean;
}) {
  const t = useTranslation();
  const [excluded, setExcluded] = useState<Set<string>>(() => new Set());
  return (
    <section aria-label={t("Playlist migration review")}>
      {conflicts.length ? (
        <>
          <h3>{t(preview ? "Proposed playlists" : "Choose the playlist versions to keep")}</h3>
          {conflicts.map((conflict) => {
            const group = JSON.stringify([conflict.parent, conflict.name]);
            const keyFor = (version: MigrationConflict["versions"][number]) => JSON.stringify([group, version.catalog, version.id]);
            const kept = conflict.versions.filter((version) => !excluded.has(keyFor(version)));
            return (
              <fieldset key={group} disabled={disabled}>
                <legend>{[...conflict.parent, conflict.name].join(" / ")}</legend>
                {(preview ? kept : conflict.versions).map((version) => {
                  const key = keyFor(version);
                  const catalog = t(version.catalog === "oneLibrary" ? "OneLibrary" : "Device Library");
                  return (
                    <div key={key}>
                      {preview ? <p>{kept.length === 1 ? conflict.name : version.keepAllName}</p> : (
                        <label>
                          <input type="checkbox" checked={!excluded.has(key)} disabled={kept.length === 1 && !excluded.has(key)}
                            onChange={(event) => {
                              const checked = event.currentTarget.checked;
                              setExcluded((current) => {
                                const next = new Set(current);
                                if (checked) next.delete(key);
                                else next.add(key);
                                return next;
                              });
                            }} />
                          {catalog}
                        </label>
                      )}
                      <details>
                        <summary>{t("{catalog} · {count} tracks", { catalog, count: version.tracks.length })}</summary>
                        <ol>
                          {version.tracks.map((track, occurrence) => (
                            <li key={occurrence}>
                              {track.title || track.path || t("Unavailable track {id}", { id: track.id })}
                              {track.path && track.title && <small> · {track.path}</small>}
                            </li>
                          ))}
                        </ol>
                      </details>
                    </div>
                  );
                })}
              </fieldset>
            );
          })}
        </>
      ) : <p>{t("No same-name playlist conflicts were found.")}</p>}
      {preview
        ? <>
            <button type="button" className={styles.button} disabled={disabled} onClick={onBack}>{t("Back")}</button>
            {onApply && <button type="button" className={styles.button} disabled={disabled} onClick={() => {
              const choices = conflicts.flatMap((conflict) => {
                const group = JSON.stringify([conflict.parent, conflict.name]);
                return conflict.versions.filter((version) => excluded.has(JSON.stringify([group, version.catalog, version.id])))
                  .map(({ catalog, id }) => ({ catalog, id }));
              });
              onApply(choices);
            }}>{t("Apply playlist changes")}</button>}
          </>
        : (conflicts.length > 0 || onApply) && <button type="button" className={styles.button} disabled={disabled} onClick={onPreview}>{t("Preview selected playlists")}</button>}
      <button type="button" className={styles.button} disabled={disabled} onClick={onClose}>{t("Close review")}</button>
    </section>
  );
}

function DuplicateReview({ review, disabled, onRemove, onClose }: {
  review: DeviceDuplicatePreview;
  disabled: boolean;
  onRemove: (selected: number[]) => void;
  onClose: () => void;
}) {
  const t = useTranslation();
  const [selected, setSelected] = useState<Set<number>>(() => new Set());
  return (
    <section aria-label={t("Duplicate playlists")}>
      {review.groups.length ? (
        <>
          <h3>{t("Duplicate playlists")}</h3>
          {review.groups.map((group) => (
            <fieldset key={group.playlists[0]?.id} disabled={disabled}>
              <legend>{[...group.parent, group.name].join(" / ")}</legend>
              {group.playlists.map(({ id, position }) => {
                const checked = selected.has(id);
                const remaining = group.playlists.filter((item) => !selected.has(item.id)).length;
                return review.canRemove ? (
                  <div key={id}>
                    <label>
                      <input type="checkbox" checked={checked} disabled={!checked && remaining === 1}
                        onChange={() => setSelected((current) => {
                          const next = new Set(current);
                          if (checked) next.delete(id);
                          else next.add(id);
                          return next;
                        })} />
                      {t("Remove playlist at position {position}", { position })}
                    </label>
                  </div>
                ) : <p key={id}>{t("Playlist at position {position}", { position })}</p>;
              })}
              <details>
                <summary>{t("Track order")}</summary>
                <ol>{group.tracks.map((track, index) => <li key={index}>{track}</li>)}</ol>
              </details>
            </fieldset>
          ))}
          {review.canRemove
            ? <button type="button" className={styles.button} disabled={disabled || !selected.size}
              onClick={() => onRemove([...selected])}>{t("Remove selected playlists")}</button>
            : <p>{t("Removal is unavailable for this rekordbox 7.3 device.")}</p>}
        </>
      ) : <p>{t("No duplicate playlists were found in the same folder.")}</p>}
      <button type="button" className={styles.button} disabled={disabled} onClick={onClose}>{t("Close duplicate review")}</button>
    </section>
  );
}

export function DeviceCatalogStatus({ device, busy, onRestored, initialReview, onMigrationApplied, onWorking, duplicateReviewRequest }: {
  device: Device;
  busy: boolean;
  onRestored: () => void;
  initialReview?: CatalogInspection;
  onMigrationApplied?: (catalogRevision: string) => void;
  onWorking?: (working: boolean) => void;
  duplicateReviewRequest?: (() => void) | undefined;
}) {
  const t = useTranslation();
  const { path, volumeId } = device;
  const disabled = busy || !!device.busy || !!device.accessDenied;
  const [report, setReport] = useState<CatalogInspection | null>(initialReview ?? null);
  const [failed, setFailed] = useState(false);
  const [revision, setRevision] = useState(0);
  const [backups, setBackups] = useState<DeviceCatalogBackup[] | null>(null);
  const [backupId, setBackupId] = useState("");
  const [working, setWorking] = useState(false);
  const [message, setMessage] = useState<string | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  const [conflicts, setConflicts] = useState<MigrationConflict[] | null>(initialReview ? initialReview.migrationConflicts ?? [] : null);
  const [preview, setPreview] = useState(false);
  const [duplicates, setDuplicates] = useState<DeviceDuplicatePreview | null>(null);
  const active = useRef(false);
  const details = useRef<HTMLDetailsElement>(null);
  const consumedDuplicateRequest = useRef(false);
  useLayoutEffect(() => {
    active.current = true;
    return () => { active.current = false; };
  }, []);
  useEffect(() => {
    if (initialReview && revision === 0) return;
    let current = true;
    void getBackend()
      .then((backend) => backend.inspectDeviceCatalogs(path))
      .then((next) => { if (current) setReport(next); })
      .catch(() => { if (current) setFailed(true); });
    return () => { current = false; };
  }, [initialReview, path, revision]);
  useEffect(() => { onWorking?.(working); }, [onWorking, working]);
  const reviewDuplicates = useCallback(async () => {
    setWorking(true);
    setMessage(null);
    setProblem(null);
    try {
      const backend = await getBackend();
      if (!active.current) return;
      const review = await backend.reviewDeviceDuplicates(path, volumeId);
      if (active.current) {
        setConflicts(null);
        setDuplicates(review);
      }
    } catch (error) {
      if (active.current) setProblem(errorMessage(error));
    } finally {
      if (active.current) setWorking(false);
    }
  }, [path, volumeId]);
  useEffect(() => {
    if (!duplicateReviewRequest) {
      consumedDuplicateRequest.current = false;
      return;
    }
    if (consumedDuplicateRequest.current) return;
    consumedDuplicateRequest.current = true;
    duplicateReviewRequest();
    if (disabled || working) return;
    if (details.current) details.current.open = true;
    void reviewDuplicates();
  }, [disabled, duplicateReviewRequest, reviewDuplicates, working]);
  const status = report?.state ?? (failed ? "unreadable" : null);
  const refresh = () => {
    setReport(null);
    setFailed(false);
    setConflicts(null);
    setPreview(false);
    setDuplicates(null);
    setRevision((previous) => previous + 1);
  };
  const publishMigration = async (excluded: MigrationChoice[]) => {
    const reviewed = report?.migrationRevision;
    if (!preview || !reviewed) return;
    setWorking(true);
    setProblem(null);
    try {
      const backend = await getBackend();
      if (!active.current || !await backend.confirm(t("Apply these playlists to both catalogs on {device}? A catalog backup will be saved first.", { device: device.name }), {
        yes: t("Apply"), no: t("Cancel"),
      }) || !active.current) return;
      const catalogRevision = await backend.applyDevicePlaylistMigration(path, volumeId, reviewed, excluded);
      if (!active.current) return;
      setMessage(t("The reviewed playlists were saved to both player catalogs."));
      refresh();
      onRestored();
      onMigrationApplied?.(catalogRevision);
    } catch (error) {
      if (active.current) {
        refresh();
        setProblem(errorMessage(error));
      }
    } finally {
      if (active.current) setWorking(false);
    }
  };
  const perform = async (action: "backup" | "list" | "restore" | "migration" | "preview" | "back" | "recover" | "removeDuplicates", selected: number[] = []) => {
    setWorking(true);
    setMessage(null);
    setProblem(null);
    try {
      const backend = await getBackend();
      if (!active.current) return;
      if (action === "removeDuplicates" && duplicates) {
        if (!await backend.confirm(t("Remove the selected duplicate playlists from {device}?", { device: device.name }), {
          yes: t("Remove"), no: t("Cancel"),
        }) || !active.current) return;
        await backend.removeDeviceDuplicates(path, volumeId, duplicates.revision, selected);
        if (!active.current) return;
        setMessage(t("Selected duplicate playlists removed."));
        refresh();
        onRestored();
        return;
      }
      if (action === "recover") {
        if (!await backend.confirm(t("Recover the interrupted device update? Close other apps using the device first."), {
          yes: t("Recover"), no: t("Cancel"),
        }) || !active.current) return;
        await backend.recoverDeviceCatalogs(path, volumeId);
        if (!active.current) return;
        setMessage(t("Interrupted device publication recovered."));
        refresh();
        onRestored();
        return;
      }
      if (action === "migration" || action === "preview" || action === "back") {
        const checked = await backend.inspectDeviceCatalogs(path, true, volumeId);
        if (!active.current) return;
        setReport(checked);
        if (checked.state !== "beforeSyncCore") {
          setConflicts(null);
          setPreview(false);
          setProblem(t("The device changed. Check its catalogs again before reviewing playlists."));
          return;
        }
        const latest = checked.migrationConflicts ?? [];
        if (action !== "migration" && (checked.migrationRevision !== report?.migrationRevision || JSON.stringify(latest) !== JSON.stringify(conflicts))) {
          setConflicts(null);
          setPreview(false);
          setProblem(t("The device playlists changed. Open the review again."));
          return;
        }
        setDuplicates(null);
        setConflicts(latest);
        setPreview(action === "preview");
        return;
      }
      if (action === "backup") {
        if (!await backend.confirm(t("Close other apps using the device before creating the catalog backup."), {
          yes: t("Back up"), no: t("Cancel"),
        }) || !active.current) return;
        await backend.backupDeviceCatalogs(path, volumeId);
        if (active.current) setMessage(t("Device catalog backup saved."));
      }
      if (action === "restore") {
        const revision = await backend.previewDeviceCatalogRestore(path, volumeId);
        if (!active.current || !await backend.confirm(t("Restore this backup on {device}? The current catalogs will be backed up first.", { device: device.name }), {
          yes: t("Restore"), no: t("Cancel"),
        }) || !active.current) return;
        await backend.restoreDeviceCatalogs(path, volumeId, backupId, revision);
        if (!active.current) return;
        setMessage(t("Device catalogs restored."));
        refresh();
        onRestored();
      }
      const entries = await backend.deviceCatalogBackups(path, volumeId);
      if (active.current) {
        setBackups(entries);
        setBackupId((current) => entries.some((entry) => entry.id === current) ? current : entries[0]?.id ?? "");
      }
    } catch (error) {
      if (active.current) {
        if (action === "recover" || action === "removeDuplicates") refresh();
        setProblem(errorMessage(error));
      }
    } finally {
      if (active.current) setWorking(false);
    }
  };
  return (
    <details ref={details} className={styles.catalogStatus} open={initialReview ? true : undefined}>
      <summary><span role="status">{t(status ? deviceCatalogStatus(status, Boolean(report?.differences.length)) : "Checking device catalogs…")}</span></summary>
      {report?.syncCore?.recognized73 && <p>{t("Recognized rekordbox 7.3 SyncCore layout. SyncCore inspection is read-only.")}</p>}
      {report?.differences.length ? (
        <ul>
          {report.differences.map((difference) => <li key={difference}>{t(CATALOG_DIFFERENCES[difference])}</li>)}
        </ul>
      ) : null}
      {report?.trackChanges && <CatalogChanges changes={report.trackChanges} />}
      {report?.trackChanges && <TrackReview changes={report.trackChanges} />}
      {report?.playlistChanges && <CatalogChanges changes={report.playlistChanges} playlists />}
      {report?.playlistChanges?.conflicts?.map(conflict => <PlaylistConflictDetails key={conflict.id} conflict={conflict} />)}
      {report?.proposedRenames.length ? (
        <ul>
          {report.proposedRenames.map((rename) => (
            <li key={rename.id}>{t("Suggested playlist name for {previous}: {next}", {
              previous: rename.syncCoreName,
              next: rename.proposedName,
            })}</li>
          ))}
        </ul>
      ) : null}
      {report?.files.length ? (
        <ul>
          {report.files.map((file) => <li key={file.name}>{file.name}</li>)}
        </ul>
      ) : null}
      <button type="button" className={styles.button} disabled={working} onClick={refresh}>{t("Check device catalogs again")}</button>
      {!initialReview && report?.publicationPending && (
        <button type="button" className={styles.button} disabled={busy || !!device.accessDenied || working}
          onClick={() => void perform("recover")}>{t("Recover interrupted device update")}</button>
      )}
      {report?.state === "beforeSyncCore" && report.files.some((file) => file.name === "export.pdb") && report.oneLibrary && conflicts === null && (
        <button type="button" className={styles.button} disabled={disabled || working}
          onClick={() => void perform("migration")}>{t("Review playlist conflicts")}</button>
      )}
      {conflicts && (
        <MigrationReview conflicts={conflicts} disabled={disabled || working} preview={preview}
          onPreview={() => void perform("preview")} onBack={() => void perform("back")}
          onApply={report?.migrationRevision && report.differences.includes("playerPlaylists") ? (excluded) => void publishMigration(excluded) : undefined}
          onClose={() => { setConflicts(null); setPreview(false); }} />
      )}
      {!initialReview && report?.files.some((file) => file.name === "export.pdb") && report.oneLibrary && !duplicates && (
        <button type="button" className={styles.button} disabled={disabled || working || (status !== "beforeSyncCore" && status !== "inSync")}
          onClick={() => void reviewDuplicates()}>{t("Find duplicate playlists")}</button>
      )}
      {duplicates && (
        <DuplicateReview review={duplicates} disabled={disabled || working}
          onRemove={(selected) => void perform("removeDuplicates", selected)} onClose={() => setDuplicates(null)} />
      )}
      {!initialReview && <>
      <button type="button" className={styles.button} disabled={disabled || working || status === "empty" || status === "unreadable" || status === "busy" || status === null}
        onClick={() => void perform("backup")}>{t("Back up device catalogs")}</button>
      <button type="button" className={styles.button} disabled={disabled || working} onClick={() => void perform("list")}>{t("Find catalog backups")}</button>
      {backups?.length ? (
        <div>
          <select aria-label={t("Catalog backup")} value={backupId} onChange={(event) => setBackupId(event.target.value)} disabled={working}>
            {backups.map((backup) => <option key={backup.id} value={backup.id}>{new Date(backup.createdUnixSeconds * 1_000).toLocaleString()}</option>)}
          </select>
          <button type="button" className={styles.button} disabled={disabled || working || !backupId || status === "busy"}
            onClick={() => void perform("restore")}>{t("Restore catalog backup")}</button>
        </div>
      ) : backups ? <p>{t("No catalog backups for this device.")}</p> : null}
      </>}
      {working && <p>{t("Working with device catalogs…")}</p>}
      {message && <p>{message}</p>}
      {problem && <p role="alert">{problem}</p>}
    </details>
  );
}

export interface DevicePanelProps {
  device: Device;
  /** Every playlist in the library, so one can be chosen to write. */
  playlists: readonly TreeNode[];
  /** Writes `playlistId` to the device. */
  onSync: (playlistId: string) => Promise<void>;
  /** Re-reads the connected volumes. */
  onRefresh: () => void;
  /** Something the stick refused; shown in the status bar. */
  onError?: (message: string) => void;
  busy?: boolean;
  duplicateReviewRequest?: (() => void) | undefined;
}

export function DevicePanel({
  device,
  playlists,
  onSync,
  onRefresh,
  onError,
  busy = false,
  duplicateReviewRequest,
}: DevicePanelProps) {
  const t = useTranslation();
  const [tab, setTab] = useState<DeviceTab>("general");
  const [settings, setSettings] = useState<DeviceSettings | null>(null);
  const [restoreGeneration, setRestoreGeneration] = useState(0);
  useEffect(() => {
    if (duplicateReviewRequest) setTab("general");
  }, [duplicateReviewRequest]);

  // Read when the device changes, and again after a sync: an export writes a
  // library, and with it the rows the Category, Sort and Color tabs edit.
  const exportStamp = device.export?.written ?? "";
  // Opening the panel on a stick that holds an export but no DEVSETTING.DAT
  // gives it the DJ System defaults, which is when rekordbox writes one too;
  // an export on its own leaves the stick without.
  const stickDefaults = usePreferences().djSystem;
  const hasExport = device.export !== null;
  const owner = useMemo(() => ({ path: device.path, volumeId: device.volumeId, exportStamp, hasExport, restoreGeneration, version: 0, confirmed: null as DeviceSettings | null, tail: Promise.resolve() }), [device.path, device.volumeId, exportStamp, hasExport, restoreGeneration]);
  const active = useRef<typeof owner | null>(null);
  useLayoutEffect(() => {
    active.current = owner;
    return () => { if (active.current === owner) active.current = null; };
  }, [owner]);
  useEffect(() => {
    let cancelled = false;
    setSettings(null);
    void getBackend()
      .then(async (backend) => {
        const read = await backend.deviceSettings(device.path);
        // A stick with an export but no DEVSETTING.DAT gets the defaults.
        if (cancelled || active.current !== owner || read.hasDevSetting || !hasExport) return read;
        return backend.writeDeviceDefaults(device.path, stickDefaults);
      })
      .then((read) => {
        if (!cancelled && active.current === owner) { owner.confirmed = read; setSettings(read); }
      })
      .catch((e: unknown) => {
        if (!cancelled && active.current === owner) onError?.(errorMessage(e));
      });
    return () => {
      cancelled = true;
    };
    // The defaults change with every keystroke in Preferences; the stick is
    // read again only when the device or its export changes. A preference
    // changed while the panel is open is for the next stick.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [device.path, exportStamp, hasExport, onError, owner]);

  // Every change is written at once and the panel shows what came back.
  const save = useCallback(
    (next: DeviceSettings) => {
      if (active.current !== owner || owner.confirmed === null || settings === null) return;
      const observed = settings;
      const version = ++owner.version;
      setSettings(next);
      const current = () => active.current === owner && owner.version === version;
      owner.tail = owner.tail.then(async () => {
        try {
          const backend = await getBackend();
          if (active.current !== owner || owner.confirmed === null) return;
          const saved = await backend.saveDeviceSettings(device.path, next, observed);
          owner.confirmed = saved;
          if (current()) setSettings(saved);
        } catch (e: unknown) {
          if (current()) {
            setSettings(owner.confirmed);
            onError?.(typeof e === "object" && e !== null && "kind" in e && e.kind === "conflict"
              ? t("The device settings changed. Reopen the device and try again.")
              : errorMessage(e));
          }
        }
      });
    },
    [device.path, onError, owner, settings, t],
  );
  const refreshRestoredLibrary = useCallback(() => {
    setRestoreGeneration((previous) => previous + 1);
    onRefresh();
  }, [onRefresh]);

  return (
    <section className={styles.panel} aria-label={`Device ${device.name}`}>
      <div className={styles.strip} role="tablist" aria-label="Device settings">
        {TABS.map((t) => (
          <button
            key={t.id}
            type="button"
            role="tab"
            id={`device-tab-${t.id}`}
            aria-selected={tab === t.id}
            aria-controls={`device-tabpanel-${t.id}`}
            className={styles.tab}
            data-on={tab === t.id || undefined}
            onClick={() => setTab(t.id)}
          >
            {t.label}
          </button>
        ))}
      </div>

      <div
        className={styles.body}
        role="tabpanel"
        id={`device-tabpanel-${tab}`}
        aria-labelledby={`device-tab-${tab}`}
      >
        {tab === "general" && (
          <>
            <DeviceCatalogStatus key={JSON.stringify([device.volumeId, device.path, exportStamp, busy, restoreGeneration])} device={device}
              busy={busy} onRestored={onRefresh} duplicateReviewRequest={duplicateReviewRequest} />
            <DeviceBackupPanel key={JSON.stringify([device.volumeId, device.path])} device={device}
              busy={busy} onRestored={refreshRestoredLibrary} />
          </>
        )}
        {settings === null ? null : tab === "general" ? (
          <GeneralTab
            device={device}
            settings={settings}
            onChange={save}
            playlists={playlists}
            onSync={onSync}
            onRefresh={onRefresh}
            busy={busy}
            onError={onError}
          />
        ) : tab === "category" ? (
          <ListPairTab
            kind="category"
            slots={settings.categories}
            disabled={!settings.hasMenuSettings}
            onChange={(categories) => save({ ...settings, categories })}
          />
        ) : tab === "sort" ? (
          <ListPairTab
            kind="sort"
            slots={settings.sorts}
            disabled={!settings.hasMenuSettings}
            onChange={(sorts) => save({ ...settings, sorts })}
          />
        ) : tab === "column" ? (
          <ColumnTab settings={settings} onChange={save} />
        ) : tab === "color" ? (
          <ColorTab settings={settings} onChange={save} />
        ) : (
          <MySettingsTab />
        )}
      </div>
    </section>
  );
}
