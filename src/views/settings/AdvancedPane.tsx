/**
 * Advanced: Database, Browse and Others. Captures docs/screenshots 9.49.32
 * to 9.49.51 PM.
 *
 * Database holds the library's own facts and rekordbox's Database management
 * (the one place rekordbox chooses which library it works on). Browse holds
 * My Tag, Color (the eight track colours' names, `djmdColor.Commnt`),
 * Library Protection, Edit Library and the Playback time setting.
 * Others holds BEAT/BPM SYNC, the quantize beat value and play history.
 *
 * Database also holds iTunes' Library File, the XML the Sync Manager's
 * iTunes column reads (#1375).
 *
 * Not here: rekordbox xml (not read), Auto Export and
 * Database management's Move Database (neither is built), display
 * speed, the long-press menu and the Tag List (none exist here), the
 * export name (link export is not built), hot cue GATE, loop export,
 * Recordings, and every streaming service.
 */
import { useEffect, useRef, useState } from "react";

import { getBackend } from "@/ipc/client";
import type { DatabaseDrive, LibrarySummary } from "@/ipc/types";
import { useTranslation } from "@/i18n";
import { errorMessage } from "@/lib/errorMessage";
import { detectPlatform } from "@/lib/shortcuts";
import { PLAYBACK_TIME, QUANTIZE_BEATS } from "@/lib/preferences";
import { colorDot, colorNameOf, STOCK_COLOR_NAMES, useColorNames } from "@/store/useColorNames";
import { usePreferencesContext } from "@/store/usePreferences";
import styles from "./Preferences.module.css";
import { Button, Checkbox, Note, Radios, Section, Select, Separator, Slider, Sub, Toggle } from "./controls";

export type AdvancedTab = "database" | "browse" | "others";

/**
 * One track colour's row: its dot and its name, written on Enter or blur as
 * the device panel's Color tab writes a stick's. Empty puts the stock name
 * back, which the backend does.
 */
function ColorNameRow({ id, name, disabled, onRename }: {
  id: number;
  name: string;
  disabled: boolean;
  onRename: (name: string) => Promise<boolean>;
}) {
  const [draft, setDraft] = useState(name);
  const [saving, setSaving] = useState(false);
  useEffect(() => setDraft(name), [name]);
  const commit = async () => {
    if (disabled || saving) return;
    const trimmed = draft.trim();
    const accepted = trimmed === "" ? colorNameOf(STOCK_COLOR_NAMES, id) : trimmed;
    if (accepted === name) {
      setDraft(name);
      return;
    }
    setSaving(true);
    try {
      const saved = await onRename(trimmed);
      setDraft(saved ? accepted : name);
    } finally {
      setSaving(false);
    }
  };
  return (
    <label className={styles.colorRow}>
      <span className={styles.colorDot} data-color={colorDot(id)} aria-hidden />
      <input
        className={styles.colorName}
        value={draft}
        aria-label={`Color ${id}`}
        onChange={(e) => setDraft(e.target.value)}
        onBlur={() => { void commit(); }}
        onKeyDown={(e) => {
          if (e.key === "Enter") e.currentTarget.blur();
          if (e.key === "Escape") {
            e.stopPropagation();
            setDraft(name);
          }
        }}
        disabled={disabled || saving}
        maxLength={64}
      />
    </label>
  );
}

/** Sections Preferences can be opened at (`PreferencesTarget`). */
export const ADVANCED_SECTIONS = { color: "advanced-color" } as const;

export const ADVANCED_TABS: readonly { id: AdvancedTab; label: string }[] = [
  { id: "database", label: "Database" },
  { id: "browse", label: "Browse" },
  { id: "others", label: "Others" },
];

export function AdvancedPane({ tab, summary }: {
  tab: AdvancedTab;
  summary: LibrarySummary | null;
}) {
  const t = useTranslation();
  const { preferences, update } = usePreferencesContext();
  const advanced = preferences.advanced;
  const set = (patch: Partial<typeof advanced>) => update("advanced", patch);
  const [checkingBackup, setCheckingBackup] = useState(false);
  const [writingMyTags, setWritingMyTags] = useState(false);
  const [myTagFailure, setMyTagFailure] = useState<string | null>(null);
  const [unlockWarning, setUnlockWarning] = useState(false);
  const [colorFailure, setColorFailure] = useState<string | null>(null);
  const colorNames = useColorNames();
  const warningDialog = useRef<HTMLElement>(null);

  useEffect(() => {
    if (unlockWarning) warningDialog.current?.focus();
  }, [unlockWarning]);

  const setLibraryProtection = async (protectLibrary: boolean) => {
    if (protectLibrary) {
      set({ protectLibrary: true });
      return;
    }
    setCheckingBackup(true);
    try {
      const backend = await getBackend();
      const backups = await backend.listBackups().catch(() => null);
      if (backups && backups.length > 0) {
        set({ protectLibrary: false });
        return;
      }
      setUnlockWarning(true);
    } finally {
      setCheckingBackup(false);
    }
  };

  /**
   * rekordbox's `DetailMyTag::buttonClicked` (7.2.x arm64, static, #605):
   * "This operation can take few minutes." with OK and Cancel; Cancel
   * leaves the switch as it was, OK writes the tags into every tagged
   * track's comment, or takes them off, under "Please wait for a while".
   * rekordbox stores the setting before it writes; here it is stored once
   * the write succeeds, since a protected library refuses it.
   */
  const setMyTagComments = async (on: boolean) => {
    const backend = await getBackend();
    const sure = await backend.confirm(t("This operation can take few minutes."), { yes: t("OK"), no: t("Cancel") });
    if (!sure) return;
    setWritingMyTags(true);
    setMyTagFailure(null);
    try {
      await backend.edits.writeMyTagComments(on);
      set({ myTagComments: on });
    } catch (error) {
      setMyTagFailure(errorMessage(error));
    } finally {
      setWritingMyTags(false);
    }
  };

  const renameColor = async (id: number, name: string) => {
    setColorFailure(null);
    try {
      const backend = await getBackend();
      await backend.edits.setColorName(id, name);
      return true;
    } catch (error) {
      setColorFailure(errorMessage(error));
      return false;
    }
  };

  if (tab === "browse") {
    return (
      <>
        {/* First on rekordbox's Browse tab (`setPageName`: My Tag, Color,
            ..., Library Protection, Edit Library, Playback time). */}
        <Section title="My Tag">
          <Toggle
            label={'Add "My Tag" to the "Comments"'}
            checked={advanced.myTagComments}
            disabled={writingMyTags}
            onChange={(on) => { void setMyTagComments(on); }}
          />
          {writingMyTags ? <Note>{t("Please wait for a while")}</Note> : null}
          {myTagFailure ? <Note failed>{myTagFailure}</Note> : null}
        </Section>
        <Section title="Color" id={ADVANCED_SECTIONS.color}>
          <div className={styles.colorNames}>
            {colorNames.map((name, at) => (
              <ColorNameRow
                key={at}
                id={at + 1}
                name={name}
                disabled={advanced.protectLibrary || summary?.readOnly === true}
                onRename={(next) => renameColor(at + 1, next)}
              />
            ))}
          </div>
          {colorFailure ? <Note failed>{colorFailure}</Note> : null}
        </Section>
        <Section title="Library Protection">
          <Toggle
            label="Protect library edit."
            checked={advanced.protectLibrary}
            disabled={checkingBackup}
            onChange={(protectLibrary) => { void setLibraryProtection(protectLibrary); }}
          />
        </Section>
        {/* RBXport's own opt-in (#1238), not on rekordbox's Browse tab. */}
        <Section title="Audio file tags">
          <Toggle
            label={t("Write metadata edits to the audio file's tags")}
            checked={advanced.writeMetadataTags}
            onChange={(writeMetadataTags) => set({ writeMetadataTags })}
          />
          <Note failed={advanced.writeMetadataTags}>
            {t("Turning this on modifies your music files. Editing a track's title, artist, album, year, track or disc number, original artist, composer, remixer, lyricist, genre, label or key also rewrites that file's tags, keeping artwork and other tags. Only MP3, AIFF and FLAC files can be written; a read-only or unreadable file stops the edit and nothing is saved, and other formats are reported. Off by default, and Library Protection still blocks every edit.")}
          </Note>
        </Section>
        <Section title="Edit Library">
          <Toggle
            label="Double-click to edit"
            checked={advanced.doubleClickToEdit}
            onChange={(doubleClickToEdit) => set({ doubleClickToEdit })}
          />
        </Section>
        {/* rekordbox 7.2.19's DetailPlaybackTime: a 1–60 slider with the
            value in seconds beside it, under these two lines. PERFORMANCE
            mode there; here, the deck's plays (#540). */}
        <Section title="Playback time setting">
          <Note>{t("The length of time before a track is added to Histories")}</Note>
          <Note>{t("(Length of time before played tracks are displayed in color)")}</Note>
          <Slider
            label="Playback time setting"
            value={advanced.playbackTime}
            range={{ min: PLAYBACK_TIME.min, max: PLAYBACK_TIME.max, step: 1 }}
            ends={[String(PLAYBACK_TIME.min), String(PLAYBACK_TIME.max)]}
            onChange={(playbackTime) => set({ playbackTime })}
          />
          <Sub>{`${advanced.playbackTime} ${t("seconds")}`}</Sub>
        </Section>
        <Section title="Playlists">
          <Sub>When a track is already in the playlist</Sub>
          <Select
            label="When a track is already in the playlist"
            value={advanced.duplicateTracks}
            choices={[
              { value: "ask", label: "Ask every time" },
              { value: "skip", label: "Skip the duplicates" },
              { value: "add", label: "Add the duplicates" },
            ]}
            onChange={(duplicateTracks) => set({ duplicateTracks })}
          />
          <Separator />
          <Sub>{t("When importing a playlist from a device")}</Sub>
          <Select
            label={t("When importing a playlist from a device")}
            value={advanced.deviceImportMissing}
            choices={[
              { value: "copy", label: t("Copy missing tracks") },
              { value: "matched", label: t("Don't copy") },
              { value: "ask", label: t("Ask each import") },
              { value: "cancel", label: t("Cancel when any track is missing") },
            ]}
            onChange={(deviceImportMissing) => set({ deviceImportMissing })}
          />
          {advanced.deviceImportMissing === "copy" ?
            <Note>{t("Tracks the collection does not have are copied to PioneerDJ/Imported from Device in your Music folder. Files already there are never replaced.")}</Note> : null}
          {advanced.deviceImportMissing === "matched" ?
            <Note>{t("Only tracks already in your collection are imported. Unmatched tracks are left out; if none match, no playlist is created.")}</Note> : null}
          {advanced.deviceImportMissing === "ask" ?
            <Note>{t("When tracks are missing, choose whether to copy them and where to save them. Cancel stops the import.")}</Note> : null}
          {advanced.deviceImportMissing === "cancel" ?
            <Note>{t("If any track is missing from your collection, the playlist is not imported.")}</Note> : null}
          <Separator />
          <Sub>{t("When a dropped folder has the same name as a list")}</Sub>
          <Select
            label={t("When a dropped folder has the same name as a list")}
            value={advanced.folderDropClash}
            choices={[
              { value: "copy", label: t("Import as a copy") },
              { value: "replace", label: t("Replace existing") },
              { value: "keep", label: t("Keep existing") },
              { value: "ask", label: t("Ask me") },
            ]}
            onChange={(folderDropClash) => set({ folderDropClash })}
          />
          <Note>{t("Replace existing deletes the list with that name, and every list inside it if it is a folder, without asking. Edit > Undo puts it back.")}</Note>
        </Section>
        {unlockWarning ? <div className={styles.warningBackdrop} role="presentation">
          <section
            ref={warningDialog}
            className={styles.warningDialog}
            role="dialog"
            aria-modal="true"
            aria-label={t("Library Protection")}
            tabIndex={-1}
            onKeyDown={(event) => {
              if (event.key === "Escape") {
                event.stopPropagation();
                setUnlockWarning(false);
              }
            }}
          >
            <h3>{t("Library Protection")}</h3>
            <p>{t("It looks like you haven’t made a backup yet. We strongly recommend creating one before using RBXport.")}</p>
            <div className={styles.warningActions}>
              <Button onClick={() => {
                setUnlockWarning(false);
                set({ protectLibrary: false });
              }}>{t("Unlock anyway")}</Button>
              <Button onClick={() => setUnlockWarning(false)}>{t("Cancel")}</Button>
            </div>
          </section>
        </div> : null}
      </>
    );
  }

  if (tab === "others") {
    return (
      <>
        <Section title="History">
          <Toggle
            label="Record play history"
            checked={advanced.recordHistory}
            onChange={(recordHistory) => set({ recordHistory })}
          />
        </Section>
        <Section title={t("Hot Cue")}>
          <Toggle
            label={t("Overwrite the current Cue with a Hot Cue (Smart Cue)")}
            checked={advanced.smartCue}
            onChange={(smartCue) => set({ smartCue })}
          />
          <Toggle
            label={t("Gate playback during Pause (Gate Cue)")}
            checked={advanced.gateCue}
            onChange={(gateCue) => set({ gateCue })}
          />
        </Section>
        <Section title="QUANTIZE BEAT VALUE">
          <Select
            label="Quantize beat value"
            value={advanced.quantizeBeat}
            choices={QUANTIZE_BEATS.map((value) => ({ value, label: value }))}
            onChange={(quantizeBeat) => set({ quantizeBeat })}
          />
        </Section>
        <Section title="BEAT/BPM SYNC">
          <Sub>Sync Type</Sub>
          <Radios
            label="Sync Type"
            nested
            value={advanced.syncType}
            choices={[
              { value: "beat", label: "BEAT SYNC" },
              { value: "bpm", label: "BPM SYNC" },
            ]}
            onChange={(syncType) => set({ syncType })}
          />
          <Toggle
            label="Allow BEAT/BPM SYNC with double/half BPM."
            nested
            checked={advanced.syncDoubleHalf}
            onChange={(syncDoubleHalf) => set({ syncDoubleHalf })}
          />
        </Section>
      </>
    );
  }

  return (
    <>
      <Section title="Library">
        <dl className={styles.facts}>
          <dt>Tracks</dt>
          <dd>{summary ? summary.trackCount.toLocaleString() : "—"}</dd>
          <dt>Playlists</dt>
          <dd>{summary ? summary.playlistCount.toLocaleString() : "—"}</dd>
          <dt>Database version</dt>
          <dd>{summary?.dbVersion ?? "—"}</dd>
          <dt>Editing</dt>
          <dd>
            {summary?.readOnly
              ? "Read-only — rekordbox is running"
              : advanced.protectLibrary
                ? "Protected — see Browse"
                : "Available"}
          </dd>
        </dl>
      </Section>
      {detectPlatform().linux ? null : <ItunesSection />}
      <DatabaseManagementSection readOnly={summary?.readOnly ?? false} />
      <RelocateSection />
    </>
  );
}

/**
 * Database › iTunes › iTunes Library File (#1375). rekordbox 7's
 * `DetailiTunesLibraryFileComponent` is a combo box of the file in use,
 * "(no recently selected files)" when none is set, and a "Browse" button
 * [OBS static, macOS 7.x: ctor literals and `SettingIF::getCurrentitunesLibraryFile`];
 * its FAQ sends a DJ whose iTunes library does not show here to choose the
 * XML. The file chosen is read once to check it is an iTunes library, then
 * kept, and the Sync Manager reads it each time it opens. Empty is the
 * library at its usual place: on macOS the Music app's own, read through the
 * iTunesLibrary framework. Clear File empties it again, which rekordbox has
 * no button for, so a file once chosen does not hide the Music library for
 * good.
 */
function ItunesSection() {
  const t = useTranslation();
  const { preferences: { advanced }, update } = usePreferencesContext();
  const [choosing, setChoosing] = useState(false);
  const [error, setError] = useState("");
  const browse = async () => {
    setChoosing(true);
    setError("");
    try {
      const backend = await getBackend();
      const library = await backend.chooseItunesLibrary();
      if (library) update("advanced", { itunesLibrary: library.path });
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setChoosing(false);
    }
  };
  return (
    <Section title="iTunes">
      <Sub>{t("iTunes Library File")}</Sub>
      <div className={styles.actions}>
        <select className={styles.select} data-plain aria-label={t("iTunes Library File")} title={advanced.itunesLibrary}
          value={advanced.itunesLibrary} disabled>
          <option value={advanced.itunesLibrary}>{advanced.itunesLibrary || t("(no recently selected files)")}</option>
        </select>
        <Button disabled={choosing} onClick={() => void browse()}>{t("Browse")}</Button>
        <Button disabled={choosing || advanced.itunesLibrary === ""}
          onClick={() => { setError(""); update("advanced", { itunesLibrary: "" }); }}>{t("Clear File")}</Button>
      </div>
      {error && <Note failed>{error}</Note>}
    </Section>
  );
}

/** [OBS] DetailAutoRelocate puts the most recently added root first. */
function RelocateSection() {
  const t = useTranslation();
  const { preferences: { advanced }, update } = usePreferencesContext();
  const { relocateFolders: folders, relocateUserFolders: enabled } = advanced;
  const [selected, setSelected] = useState("");
  const [choosing, setChoosing] = useState(false);
  const [error, setError] = useState("");
  const current = folders.includes(selected) ? selected : folders[0] ?? "";
  const add = async () => {
    setChoosing(true);
    setError("");
    try {
      const backend = await getBackend();
      const folder = await backend.pickFolder(t("Choose a new fullpath for"));
      if (!folder) return;
      if (!folders.includes(folder)) update("advanced", { relocateFolders: [folder, ...folders] });
      setSelected(folder);
    } catch (e) {
      setError(t(errorMessage(e)));
    } finally {
      setChoosing(false);
    }
  };
  return (
    <Section title={t("Auto Relocate Search Folders")}>
      <Checkbox label={t("Music")} checked={advanced.relocateMusic} onChange={relocateMusic => update("advanced", { relocateMusic })} />
      <Checkbox label={detectPlatform().mac ? t("Movies") : t("Video")} checked={advanced.relocateVideo} onChange={relocateVideo => update("advanced", { relocateVideo })} />
      <Checkbox label={t("Desktop")} checked={advanced.relocateDesktop} onChange={relocateDesktop => update("advanced", { relocateDesktop })} />
      <Checkbox label={t("Specified user folders")} checked={enabled} onChange={relocateUserFolders => update("advanced", { relocateUserFolders })} />
      <div className={styles.actions}>
        <select className={styles.select} data-plain aria-label={t("Search folders")} title={current}
          value={current} disabled={!enabled || choosing} onChange={e => setSelected(e.target.value)}>
          {folders.length === 0 && <option value="">{t("(no choices)")}</option>}
          {folders.map(folder => <option key={folder} value={folder}>{folder}</option>)}
        </select>
        <Button disabled={!enabled || choosing} onClick={() => void add()}>{t("Add")}</Button>
        <Button disabled={!enabled || choosing || !current} onClick={() => {
          update("advanced", { relocateFolders: folders.filter(path => path !== current) });
          setSelected("");
        }}>{t("Del")}</Button>
      </div>
      {error && <Note failed>{error}</Note>}
    </Section>
  );
}

/**
 * rekordbox's Database management: which drive's Master Database the
 * library is. The list is the default drive when it holds a library, then
 * every connected drive holding `PIONEER/Master/master.db` (or
 * `.PIONEER/Master` on HFS), named by volume label (`C:BOOTCAMP` on
 * Windows), and it is greyed out with only the current library; choosing one asks
 * "Are you sure you want to switch Master Database?" and switches
 * (`DetailDatabaseManagement::setup`, `comboBoxChanged`, `selectDrive`)
 * [OBS rekordbox 7.2.11, static analysis; Windows layout observed on
 * chris-win11 2026-10-08]. Its "?" help and Move Database are not built.
 * Here the switch sets rekordbox's
 * own `masterDbDirectory` and the app starts again on the chosen library.
 * Not while rekordbox runs: it puts its own setting back when it quits.
 */
function DatabaseManagementSection({ readOnly }: { readOnly: boolean }) {
  const t = useTranslation();
  const [drives, setDrives] = useState<DatabaseDrive[]>([]);
  const [switching, setSwitching] = useState(false);
  const [failed, setFailed] = useState<string | null>(null);

  const scan = useRef(0);
  useEffect(() => {
    let live = true;
    let stop: (() => void) | undefined;
    void getBackend().then((backend) => {
      if (!live) return;
      const refresh = () => {
        if (!live) return;
        const request = ++scan.current;
        void backend.databaseDrives()
          .then((found) => { if (live && request === scan.current) setDrives(found); })
          .catch(() => { if (live && request === scan.current) setDrives([]); });
      };
      const stopDevices = backend.onDevicesChanged(refresh);
      // Library discovery can see network mounts that the device watcher skips.
      window.addEventListener("focus", refresh);
      stop = () => {
        window.removeEventListener("focus", refresh);
        stopDevices();
      };
      refresh();
    }).catch(() => {});
    return () => { live = false; stop?.(); };
  }, []);

  const current = drives.find((drive) => drive.current)?.masterDb ?? "";
  const choose = async (masterDb: string) => {
    if (masterDb === current) return;
    const backend = await getBackend();
    const sure = await backend.confirm(
      [t("Are you sure you want to switch Master Database?"), t("This operation may require long time.")].join("\n"),
      { yes: t("OK"), no: t("Cancel") },
    );
    if (!sure) return;
    setSwitching(true);
    setFailed(null);
    try {
      await backend.switchLibrary(masterDb);
      // A scan begun before the switch must not restore its old current flag.
      scan.current++;
      setDrives((all) => all.map((drive) => ({ ...drive, current: drive.masterDb === masterDb })));
    } catch {
      // rekordbox says only this; the reason is in the log.
      setFailed(t("Failed to switch Master Database."));
    } finally {
      setSwitching(false);
    }
  };

  return (
    <Section title="Database management">
      <Sub>Select a drive</Sub>
      <Select
        label="Select a drive"
        nested
        value={current}
        choices={[...(!current ? [{ value: "", label: t("Select a drive") }] : []), ...drives.map((drive) => ({ value: drive.masterDb, label: drive.name }))]}
        preserveChoiceLabels
        disabled={readOnly || switching || drives.every((drive) => drive.current)}
        onChange={(masterDb) => { void choose(masterDb); }}
      />
      {failed ? <Note failed>{failed}</Note> : null}
    </Section>
  );
}
