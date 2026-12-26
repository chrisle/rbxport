//! USB-to-library reads. Never infer track identity from a title or USB row id.
use std::{collections::{HashMap, HashSet}, io::Read, path::{Path, PathBuf}, sync::Arc};
use serde::Serialize;
use tauri::{State, Manager};
use crate::{commands::{announce_history, blocking, reload, write_error, wrote_outside_history}, dto::{DeviceLibraryTreeDto, DevicePlaylistNodeDto}, error::{AppError, AppResult, ErrorKind}, state::AppState};

mod ratings;
mod history;
mod mount_receipt;

fn err(e: impl std::fmt::Display) -> AppError {
    let detail = format!("USB import: {e}");
    AppError::new(ErrorKind::Internal, detail.clone()).with_detail(detail)
}
// ANLZ is rendered in memory by the parser and the journal. Refuse a single
// oversized file before reading it, so staging also has a per-track bound.
const MAX_IMPORT_ANLZ_BYTES: u64 = 64 * 1024 * 1024;
// Leave room on the staging volume for the journal and publication.
const STAGE_FREE_RESERVE: u64 = 256 * 1024 * 1024;

fn ensure_stage_space(free: Option<u64>, bytes: u64) -> AppResult<()> {
    if free.is_some_and(|free| bytes > free.saturating_sub(STAGE_FREE_RESERVE)) {
        return Err(err("USB import staging needs more free space on the library backup volume. Free some disk space and import again."));
    }
    Ok(())
}
const STAGE_PREFIX: &str = "usb-import-v1-";
const STAGE_MARKER: &str = "owner.lock";
const STAGE_MARKER_CONTENT: &str = "rbxport usb import stage v1";

// Read through the handle that holds the lock: Windows byte-range locks reject
// reads from a second handle on the same file. Bounded so a foreign file
// cannot be read whole.
fn marker_has_owner_content(marker: &mut std::fs::File) -> std::io::Result<bool> {
    use std::io::Seek;
    marker.rewind()?;
    let mut bytes = Vec::new();
    marker.by_ref().take(STAGE_MARKER_CONTENT.len() as u64 + 1).read_to_end(&mut bytes)?;
    Ok(bytes == STAGE_MARKER_CONTENT.as_bytes())
}

/// Removes one abandoned staging directory. Another import can finish and
/// delete its own stage at any step here, so each step may report `NotFound`.
fn recover_stage(path: &Path, root: &Path) -> std::io::Result<()> {
    if !std::fs::symlink_metadata(path)?.file_type().is_dir() || path.canonicalize()?.parent() != Some(root) { return Ok(()); }
    let marker_path = path.join(STAGE_MARKER);
    if !std::fs::symlink_metadata(&marker_path).is_ok_and(|m| m.file_type().is_file()) { return Ok(()); }
    let mut marker = std::fs::OpenOptions::new().read(true).write(true).open(&marker_path)?;
    if fs2::FileExt::try_lock_exclusive(&marker).is_err() { return Ok(()); }
    if !marker_has_owner_content(&mut marker)? { return Ok(()); }
    // Close the marker before removing its directory on Windows. The
    // exclusive lock proves another importer is not using this stage.
    drop(marker);
    std::fs::remove_dir_all(path)
}

/// Clears abandoned stages of earlier imports. A stage deleted by another
/// process (an importer finishing its own stage, or external cleanup) between
/// the directory listing and its examination is skipped rather than failing
/// the import. Whether this race explains the unnamed os error in #468 is a
/// hypothesis; it is one possible cause, not a confirmed one.
fn recover_stale_stages(backup_dir: &Path) -> AppResult<()> {
    recover_stale_stages_with(backup_dir, |_| {})
}

/// `listed` runs for each stage-named entry after listing and before it is
/// examined; tests use it to delete the entry at exactly that point.
fn recover_stale_stages_with(backup_dir: &Path, mut listed: impl FnMut(&Path)) -> AppResult<()> {
    let vanished = |e: &std::io::Error| e.kind() == std::io::ErrorKind::NotFound;
    let root = match backup_dir.canonicalize() {
        Ok(root) => root,
        Err(e) if vanished(&e) => return Ok(()),
        Err(e) => return Err(err(format!("{}: {e}", backup_dir.display()))),
    };
    let entries = match std::fs::read_dir(backup_dir) {
        Ok(entries) => entries,
        Err(e) if vanished(&e) => return Ok(()),
        Err(e) => return Err(err(format!("{}: {e}", backup_dir.display()))),
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) if vanished(&e) => continue,
            Err(e) => return Err(err(format!("{}: {e}", backup_dir.display()))),
        };
        if !entry.file_name().to_string_lossy().starts_with(STAGE_PREFIX) { continue; }
        listed(&entry.path());
        match recover_stage(&entry.path(), &root) {
            Err(e) if !vanished(&e) => return Err(err(format!("{}: {e}", entry.path().display()))),
            _ => {}
        }
    }
    Ok(())
}

fn read_import_anlz(path: &Path, stage: &str, extension: &str, id: &str) -> AppResult<rbl_anlz::Anlz> {
    let file = std::fs::File::open(path)
        .map_err(|e| err(format!("{stage} {extension} for track {id}: {e}")))?;
    read_import_anlz_file(file, stage, extension, id)
}

fn read_import_anlz_file(mut file: std::fs::File, stage: &str, extension: &str, id: &str) -> AppResult<rbl_anlz::Anlz> {
    let mut bytes = Vec::new();
    file.by_ref().take(MAX_IMPORT_ANLZ_BYTES + 1).read_to_end(&mut bytes)
        .map_err(|e| err(format!("{stage} {extension} for track {id}: {e}")))?;
    if bytes.len() as u64 > MAX_IMPORT_ANLZ_BYTES {
        return Err(err(format!("{stage} {extension} for track {id}: analysis file exceeds the 64 MiB import limit")));
    }
    rbl_anlz::parse(&bytes).map_err(|e| err(format!("{stage} {extension} for track {id}: {e}")))
}
// Identity is captured from the same handle whose bytes are parsed. A
// failed identity query is not a new failure for the existing full importer.
fn read_import_anlz_identified(path: &Path, stage: &str, extension: &str, id: &str)
    -> AppResult<(rbl_anlz::Anlz, Option<rbl_core::durable::FileIdentity>)> {
    let file = std::fs::File::open(path).map_err(|e| err(format!("{stage} {extension} for track {id}: {e}")))?;
    let identity = rbl_core::durable::file_identity(&file).ok();
    Ok((read_import_anlz_file(file, stage, extension, id)?, identity))
}

fn strict_import_grid(anlz: &rbl_anlz::Anlz) -> AppResult<Option<&rbl_anlz::Section>> {
    let mut grids = anlz.sections.iter().filter(|section| section.tag.0 == *b"PQTZ");
    let Some(grid) = grids.next() else { return Ok(None); };
    if grids.next().is_some() { return Err(err("USB DAT has ambiguous PQTZ sections")); }
    let count = grid.header.get(8..12).and_then(|bytes| <[u8; 4]>::try_from(bytes).ok())
        .map(u32::from_be_bytes).ok_or_else(|| err("USB DAT has an incomplete PQTZ header"))?;
    let bytes = usize::try_from(count).ok().and_then(|count| count.checked_mul(8))
        .ok_or_else(|| err("USB DAT PQTZ count exceeds the supported length"))?;
    if grid.payload.len() != bytes { return Err(err("USB DAT PQTZ count does not match its payload")); }
    Ok((count > 0).then_some(grid))
}

fn within(root: &Path, relative: &str) -> AppResult<PathBuf> {
    within_usb_path(root, &root.join(relative.trim_start_matches('/')))
}

fn within_usb_path(root: &Path, path: &Path) -> AppResult<PathBuf> {
    let path = path.canonicalize().map_err(err)?;
    if !path.starts_with(root.canonicalize().map_err(err)?) { return Err(err("File lies outside the USB device")); }
    Ok(path)
}

pub fn library_trees(root: &Path) -> AppResult<Vec<DeviceLibraryTreeDto>> {
    let name = rbl_export::export_root_name(root).map_err(|e| crate::device_library::device_error(&e))?;
    let export = root.join(name);
    let mut libraries = Vec::new();
    let pdb = export.join("rekordbox/export.pdb");
    if pdb.exists() {
        let bytes = std::fs::read(pdb).map_err(err)?;
        let parsed = rbl_pdb::Pdb::parse(&bytes).map_err(err)?;
        let mut nodes = parsed.table(rbl_pdb::PageType::PlaylistTree).map(|t| parsed.playlist_nodes(t)).unwrap_or_default();
        nodes.sort_by_key(|n| (n.parent_id, n.sort_order));
        libraries.push(DeviceLibraryTreeDto { name: "Device Library".into(), nodes: nodes.into_iter().map(|n| DevicePlaylistNodeDto {
            id: n.id.to_string(), parent_id: n.parent_id.to_string(), name: n.name, folder: n.is_folder,
        }).collect() });
    }
    let one = export.join("rekordbox/exportLibrary.db");
    if one.exists() {
        let copy = rbl_export::snapshot::open_catalog_copy(&one).map_err(err)?;
        let mut q = copy.database().connection().prepare("SELECT playlist_id, COALESCE(playlist_id_parent,0), name, attribute FROM playlist ORDER BY sequenceNo").map_err(err)?;
        let nodes = q.query_map([], |r| Ok(DevicePlaylistNodeDto { id: r.get::<_,i64>(0)?.to_string(), parent_id: r.get::<_,i64>(1)?.to_string(), name: r.get(2)?, folder: r.get::<_,i64>(3)? != 0 })).map_err(err)?.collect::<Result<Vec<_>,_>>().map_err(err)?;
        libraries.push(DeviceLibraryTreeDto { name: "OneLibrary".into(), nodes });
    }
    Ok(libraries)
}

/// Where My Settings imported from a stick are kept: beside the state
/// directory `state_dir` (the backups' recovery folder). Export reads the same
/// folder to give them to a stick that has none, so both sides must agree,
/// including under `RBXPORT_STATE_DIR`.
pub(crate) fn settings_stash(state_dir: &Path) -> PathBuf {
    state_dir.parent().unwrap_or(state_dir).join("usb-settings")
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all="camelCase")]
pub struct ImportReport {
    tracks: usize, histories: usize, settings: usize, ratings: usize, skipped: usize,
    /// Tracks whose available import data already matches the library.
    unchanged: usize,
    warnings: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    ambiguous_history_order: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    conflicting_histories: Vec<String>,
    /// Plays added to Histories from a USB without verified history
    /// tracking. Their DJ Play Count is left unchanged (#581).
    #[serde(skip_serializing_if = "is_zero")]
    uncounted_history_plays: usize,
    #[serde(skip)] changed: Vec<String>,
}

#[allow(clippy::trivially_copy_pass_by_ref, reason = "serde passes the field by reference")]
fn is_zero(value: &usize) -> bool { *value == 0 }

/// Explicit imports and Sync Manager imports share identity checks.
#[tauri::command]
#[allow(clippy::too_many_arguments, reason = "Tauri injects the app and state alongside the independent import choices")]
#[allow(clippy::fn_params_excessive_bools, reason = "independent import choices preserve the existing flat IPC contract")]
pub async fn import_usb<R: tauri::Runtime>(app: tauri::AppHandle<R>, state: State<'_, Arc<AppState>>, path: String, cues: bool, history: bool, settings: bool, ratings: bool) -> AppResult<ImportReport> {
    let state = Arc::clone(&state);
    let worker = Arc::clone(&state);
    // Captured before the connected-device check and before any recovery, so
    // the stick this import acts on is the one the check saw (#662).
    let volume = rbl_core::durable::VolumeIdentity::capture(Path::new(&path)).map_err(|_| err("Device is no longer connected"))?;
    if !rbl_devices::list().iter().any(|d| d.mount_point == Path::new(&path)) { return Err(err("Device is no longer connected")); }
    let editor = Arc::clone(&app.state::<Arc<crate::grid::GridEditor>>());
    let log_path = path.clone();
    let result = blocking("import_usb", move || import_reserved(&worker, &editor, Path::new(&path), &volume, cues, history, settings, ratings, rbl_devices::persistent_volume_id)).await;
    match result {
        Ok(result) => {
            if result.tracks > 0 || result.histories > 0 || result.ratings > 0 {
                // Cues, histories and ratings written outside the library
                // history: a Redo must not put back a rating this replaced.
                wrote_outside_history(&state, false);
                reload(app.clone(), Arc::clone(&state)).await?;
                announce_history(&app, &state);
            }
            for id in &result.changed {
                let _ = tauri::Emitter::emit(&app, "grid:changed", id);
                let _ = tauri::Emitter::emit(&app, "cues:changed", id);
            }
            Ok(result)
        }
        Err(e) => {
            tracing::error!(path = %log_path, cues, history, settings, ratings, error = %e, "USB import failed");
            // Part of it may have landed before the failure.
            wrote_outside_history(&state, false);
            let _ = reload(app.clone(), Arc::clone(&state)).await;
            announce_history(&app, &state);
            Err(e)
        }
    }
}

#[allow(clippy::fn_params_excessive_bools, reason = "the same independent choices as import_usb")]
#[cfg(test)]
fn import(state: &AppState, editor: &crate::grid::GridEditor, root: &Path, cues: bool, history: bool, settings: bool, ratings: bool) -> AppResult<ImportReport> {
    import_with_volume_probe(state, editor, root, cues, history, settings, ratings, rbl_devices::persistent_volume_id)
}

#[allow(clippy::fn_params_excessive_bools, reason = "the same independent choices as import_usb")]
#[allow(clippy::too_many_arguments, reason = "regression fixtures inject volume identity")]
#[cfg(test)]
fn import_with_volume_probe(state: &AppState, editor: &crate::grid::GridEditor, root: &Path, cues: bool, history: bool, settings: bool, ratings: bool, volume_probe: fn(&Path) -> Option<String>) -> AppResult<ImportReport> {
    let volume = rbl_core::durable::VolumeIdentity::capture(root).map_err(err)?;
    import_reserved(state, editor, root, &volume, cues, history, settings, ratings, volume_probe)
}

/// The import of the stick `volume` captured. Its recovery, and the history
/// check after it, refuse a `root` that vanished or now names another disk.
#[allow(clippy::fn_params_excessive_bools, reason = "the same independent choices as import_usb")]
#[allow(clippy::too_many_arguments, reason = "regression fixtures inject volume identity")]
fn import_reserved(state: &AppState, editor: &crate::grid::GridEditor, root: &Path, volume: &rbl_core::durable::VolumeIdentity, cues: bool, history: bool, settings: bool, ratings: bool, volume_probe: fn(&Path) -> Option<String>) -> AppResult<ImportReport> {
    import_steps(state, editor, root, volume, cues, history, settings, ratings, volume_probe)
}

/// What a failed import puts back: the ratings it replaced and the stored
/// settings files it overwrote.
///
/// Only what the import itself wrote is put back: a rating whose stars are
/// no longer the ones written, or a settings file whose bytes are no longer
/// the ones stored, was changed since and is kept (#1233).
#[derive(Default)]
struct Undo {
    ratings: Vec<rbl_db::write::RatingRestore>,
    settings: Vec<StoredSetting>,
    settings_dir_created: Option<PathBuf>,
}

/// A settings file the import stored.
struct StoredSetting {
    path: PathBuf,
    /// What the file held before (`None`: it did not exist).
    previous: Option<Vec<u8>>,
    written: Vec<u8>,
}

impl Undo {
    /// Runs every step, whatever an earlier one did, and names each that
    /// failed. The import must still hold the edit gate, the analysis-file
    /// guard and the stick's read lock: nothing else edits what is checked
    /// and then put back.
    fn run(&mut self, state: &AppState) -> Result<(), Vec<String>> {
        let mut failed = Vec::new();
        match ratings::restore(state, &self.ratings) {
            Ok(left) if !left.is_empty() => failed.push(format!("{} rating(s) were edited after the import wrote them and were left as they are", left.len())),
            Ok(_) => {}
            Err(e) => failed.push(format!("the library ratings were not put back ({})", e.message)),
        }
        self.ratings.clear();
        for stored in self.settings.drain(..).rev() {
            if let Err(e) = stored.restore() { failed.push(e); }
        }
        if let Some(dir) = self.settings_dir_created.take() {
            // Only an empty folder this import made; anything else stays.
            let _ = std::fs::remove_dir(dir);
        }
        if failed.is_empty() { Ok(()) } else { Err(failed) }
    }
}

impl StoredSetting {
    fn restore(&self) -> Result<(), String> {
        let path = self.path.display();
        match std::fs::read(&self.path) {
            Ok(current) if current == self.written => {}
            Ok(current) if self.previous.as_ref() == Some(&current) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && self.previous.is_none() => return Ok(()),
            Ok(_) => return Err(format!("{path} was changed after the import wrote it and was left as it is")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(format!("{path} was removed after the import wrote it and was left absent"));
            }
            Err(e) => return Err(format!("Could not check settings file {path} before putting it back: {e}")),
        }
        let restored = match &self.previous {
            Some(bytes) => crate::durable::write(&self.path, bytes),
            None => std::fs::remove_file(&self.path),
        };
        restored.map_err(|e| format!("Could not put back settings file {path}: {e}"))
    }
}

/// Puts back what a failed import wrote, while its guards are still held,
/// and returns the error to report: `error`, with each step that could not
/// be put back named.
fn roll_back(state: &AppState, undo: &mut Undo, error: AppError) -> AppError {
    #[cfg(test)]
    BEFORE_ROLLBACK.with(|hook| if let Some(hook) = hook.borrow_mut().take() { hook(state); });
    // Cue and history imports keep their own per-track recovery.
    match undo.run(state) {
        Ok(()) => error,
        Err(failed) => {
            tracing::error!(steps = %failed.join("; "), "could not put back what a failed USB import wrote");
            err(format!("{} Some imported ratings or settings could not be put back: {}", error.message, failed.join("; ")))
        }
    }
}

#[cfg(test)]
type RollbackHook = Box<dyn FnOnce(&AppState)>;
#[cfg(test)]
thread_local! {
    /// Runs on the importing thread when a rollback starts, with the import's guards still held.
    static BEFORE_ROLLBACK: std::cell::RefCell<Option<RollbackHook>> = const { std::cell::RefCell::new(None) };
}

/// Every settings file of the stick, read and checked before any is stored.
fn read_settings(root: &Path, export: &Path) -> AppResult<Vec<(&'static str, Vec<u8>)>> {
    let mut files = Vec::new();
    for name in ["MYSETTING.DAT", "MYSETTING2.DAT", "DJMMYSETTING.DAT"] {
        let source = export.join(name);
        if !source.exists() { continue; }
        let bytes = std::fs::read(within(root, &source.strip_prefix(root).map_err(err)?.to_string_lossy())?).map_err(err)?;
        validate_settings(name, &bytes)
            .map_err(|e| err(format!("Could not import {name}: {e}")))?;
        files.push((name, bytes));
    }
    Ok(files)
}

/// Stores the checked settings, recording in `undo` what each write replaces.
fn store_settings(destination: &Path, files: &[(&'static str, Vec<u8>)], undo: &mut Undo, report: &mut ImportReport) -> AppResult<()> {
    if files.is_empty() { return Ok(()); }
    if !destination.exists() { undo.settings_dir_created = Some(destination.to_path_buf()); }
    std::fs::create_dir_all(destination).map_err(err)?;
    for (name, bytes) in files {
        let path = destination.join(name);
        let previous = match std::fs::read(&path) {
            Ok(previous) => Some(previous),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(err(e)),
        };
        undo.settings.push(StoredSetting { path: path.clone(), previous, written: bytes.clone() });
        crate::durable::write(&path, bytes).map_err(err)?;
        report.settings += 1;
    }
    Ok(())
}

#[allow(clippy::fn_params_excessive_bools, reason = "the same independent choices as import_usb")]
#[allow(clippy::too_many_arguments, reason = "regression fixtures inject volume identity")]
#[allow(clippy::too_many_lines, reason = "the existing import sequence keeps its preflight and journal together")]
fn import_steps(state: &AppState, editor: &crate::grid::GridEditor, root: &Path, volume: &rbl_core::durable::VolumeIdentity, cues: bool, history: bool, settings: bool, ratings: bool, volume_probe: fn(&Path) -> Option<String>) -> AppResult<ImportReport> {
    // The stick first, the library after: an import waiting here for an
    // export to finish writing the stick must not hold the library's edit
    // gate, or every analysis and the next sync's preparation wait behind
    // it (#284). An export never asks for the gate while it holds the stick.
    rbl_devices::settings::recover_bound(root, volume)
        .map_err(|e| err(format!("Could not recover an interrupted export before importing: {e}")))?;
    let history_root = history.then_some(volume);
    let _device_read = rbl_core::durable::read_lock_bound(root, volume).map_err(err)?;
    let history_only = history && !cues && !ratings && !settings;
    let name = rbl_export::export_root_name(root).map_err(|e| {
        if history_only {
            err(format!("Could not read play history: {e}"))
        } else {
            crate::device_library::device_error(&e)
        }
    })?;
    let export = root.join(name);
    let _gate = state.edit_gate.lock();
    let _files = state.analysis_write.lock();
    // A failed import puts back its ratings and settings here, before the
    // guards above drop, so no edit can slip between the check and the write (#1233).
    let mut undo = Undo::default();
    let result = import_locked(state, editor, root, &export, cues, history, settings, ratings, volume_probe, history_only, history_root, &mut undo);
    result.map_err(|error| roll_back(state, &mut undo, error))
}

/// The steps of an import that run under its guards.
#[allow(clippy::fn_params_excessive_bools, reason = "the same independent choices as import_usb")]
#[allow(clippy::too_many_arguments, reason = "continues import_steps under its guards")]
#[allow(clippy::too_many_lines, reason = "the existing import sequence keeps its preflight and journal together")]
fn import_locked(state: &AppState, editor: &crate::grid::GridEditor, root: &Path, export: &Path, cues: bool, history: bool, settings: bool, ratings: bool, volume_probe: fn(&Path) -> Option<String>, history_only: bool, history_root: Option<&rbl_core::durable::VolumeIdentity>, undo: &mut Undo) -> AppResult<ImportReport> {
    let mut report = ImportReport::default();
    let location = state.location()?;
    crate::file_journal::recover(state.backup_dir(), &location)?;
    recover_stale_stages(state.backup_dir())?;
    let one_path = export.join("rekordbox/exportLibrary.db");
    let one = if !history_only && one_path.exists() {
        Some(rbl_export::snapshot::open_catalog_copy(&one_path).map_err(err)?)
    } else {
        None
    };
    let db_id = state.read_db(|db| rbl_db::export_info::db_id(db.connection())).map_err(write_error)?;
    // No id would match the stick's rows and manifest that carry none (#774).
    if db_id == 0 {
        return Err(AppError::new(ErrorKind::Conflict, "This library has no id, so nothing on a USB can be matched to it."));
    }
    // USB id -> master id, analysis path. masterDbId prevents importing another library's ids.
    let mut tracks: HashMap<u32, (String, String)> = HashMap::new();
    if let Some(copy) = &one {
        let mut q = copy.database().connection().prepare("SELECT content_id, masterContentId, COALESCE(analysisDataFilePath,'') FROM content WHERE masterDbId=?1 AND masterContentId>0").map_err(err)?;
        for entry in q.query_map([i64::try_from(db_id).unwrap_or(i64::MAX)], |r| Ok((r.get::<_,u32>(0)?, (r.get::<_,i64>(1)?.to_string(), r.get::<_,String>(2)?)))).map_err(err)? {
            let (id, value) = entry.map_err(err)?; tracks.insert(id, value);
        }
    }
    // Checked before the manifest's entries join: theirs are already checked.
    let gone = if history_only { 0 } else { retain_live(state, &mut tracks, db_id)? };
    // Our manifest also works on legacy-only exports; validate its source path against master.db.
    let manifest = rbl_export::Manifest::load(root).filter(|m| m.db_id == 0 || m.db_id == db_id);
    let rating_tracks = if let Some(manifest) = manifest.as_ref().filter(|_| !history_only) {
        state.read_db(|db| {
            Ok(match_manifest_sources(db.connection(), &db.track_paths(), &manifest.tracks, &mut tracks))
        }).map_err(write_error)?
    } else {
        HashMap::new()
    };
    // Resolve every rating and read every settings file before any requested
    // import writes: what fails here, or in the cue preflight, changes nothing.
    let mut rating_plan = if ratings { Some(ratings::plan(state, root, manifest.as_ref(), &rating_tracks, db_id, &mut report)?) } else { None };
    let mut settings_files = if settings { read_settings(root, export)? } else { Vec::new() };
    if cues && tracks.is_empty() { return Err(err("No tracks from this library were found on the device.")); }
    if cues {
        report.skipped += gone;
        resolve_duplicate_rows(&mut tracks, &rating_tracks, &mut report);
        // Open the guarded writer even for an empty device; read-only must not look like success.
        state.write(|_| Ok(())).map_err(write_error)?;
        // Parse every eligible ANLZ before publishing any cue/grid changes. A
        // later malformed track must not leave earlier tracks committed.
        // Use the library's on-disk backup volume: /tmp can be tmpfs and
        // would turn a large import back into an unbounded memory consumer.
        std::fs::create_dir_all(state.backup_dir()).map_err(err)?;
        let staging = tempfile::Builder::new().prefix(STAGE_PREFIX)
            .tempdir_in(state.backup_dir()).map_err(err)?;
        let marker_path = staging.path().join(STAGE_MARKER);
        std::fs::write(&marker_path, STAGE_MARKER_CONTENT).map_err(err)?;
        let marker = std::fs::OpenOptions::new().read(true).write(true).open(&marker_path).map_err(err)?;
        fs2::FileExt::lock_exclusive(&marker).map_err(err)?;
        let mut prepared = Vec::new();
        let mut grid_only_tracks = 0usize;
        let mut grid_images = HashMap::new();
        let mut ambiguous_grids = HashSet::new();
        let mut grid_noops = Vec::new();
        let mut full_paths = HashSet::new();
        let mut unknown_full_identity = false;
        let mut unavailable_grid_identity = 0usize;
        let mut ordered: Vec<_> = tracks.values().collect();
        ordered.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let mut stick_files = rbl_export::device_library::StickFiles::new(root);
        for (id, analysis) in ordered {
            // Read on the open handle. Opening the library, for the lock
            // bit here and the analysis path below, derives its key again:
            // about 155 ms each, two per track, so a stick of 20,000 tracks
            // held the library, and every analysis and sync, for well over
            // an hour (#284).
            if editor.is_locked(id) || state.read_db(|db| crate::grid::locked_in(db, id)).map_err(write_error)? { report.skipped += 1; continue; }
            if analysis.is_empty() { report.skipped += 1; continue; }
            let catalog_dat = root.join(analysis.trim_start_matches('/'));
            let (source_path, companion_dat) = match std::fs::metadata(&catalog_dat) {
                Ok(_) => (catalog_dat.clone(), catalog_dat),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    let indexed = crate::protocol::resolve_under(root, analysis);
                    let alternate = indexed.as_deref().and_then(Path::file_name).and_then(|name| {
                        let found = crate::device_library::find_plain_stick_file(root, analysis, &mut stick_files)?;
                        let companion_dat = found.with_file_name(name);
                        Some((found, companion_dat))
                    });
                    let Some(paths) = alternate else {
                        report.skipped += 1;
                        report.warnings.push(format!("Track {id}: USB analysis file is missing ({analysis}); cues and grid were left unchanged."));
                        continue;
                    };
                    paths
                }
                Err(e) => return Err(err(e)),
            };
            let source = within_usb_path(root, &source_path)?;
            let source_dat = read_import_anlz(&source, "USB", "DAT", id)?;
            // DAT cue sections are copied to the library even when EXT is the
            // authoritative cue source. Validate their framing as well.
            source_dat.strict_cue_entries().map_err(|e| err(format!("USB DAT for track {id}: {e}")))?;
            // Keep the catalog's leaf name for EXT, even when the DAT
            // resolves to another leaf or its parent differs in spelling.
            let exact_ext = companion_dat.with_extension("EXT");
            let companion = if exact_ext.is_file() {
                Some(exact_ext)
            } else {
                use crate::device_library::{browser_ext_sibling, BrowserExt};
                match browser_ext_sibling(&companion_dat) {
                    BrowserExt::Missing => None,
                    BrowserExt::Present(path) => Some(path),
                    BrowserExt::Refused => {
                        return Err(err(format!("USB EXT for track {id}: companion is unavailable or ambiguous")));
                    }
                }
            };
            let source_ext = companion.as_ref()
                .map(|path| read_import_anlz(&within_usb_path(root, path)?, "USB", "EXT", id))
                .transpose()?;
            let has_source_ext = source_ext.is_some();
            // rekordbox's Set 1st Bar (`Anlz::first_bar`). Only a stick EXT with
            // a `PQT2` speaks to it; without one the library's stays as it is.
            let source_bar = source_ext.as_ref().filter(|ext| ext.has_extended_grid()).map(rbl_anlz::Anlz::first_bar);
            let source_cues = source_ext.as_ref().unwrap_or(&source_dat);
            let grid_only = source_cues.section(b"PCO2").is_none();
            if grid_only {
                if let (Some(ext), Some(path)) = (&source_ext, &companion) {
                    // A known legacy EXT allows only a grid update. Keep
                    // refusing blank and malformed companions.
                    if ext.section(b"PCOB").is_none()
                        || crate::device_library::legacy_device_cues(&source_dat, ext).is_none()
                    {
                        report.skipped += 1;
                        continue;
                    }
                    if !std::fs::symlink_metadata(path).map_err(err)?.file_type().is_file() {
                        return Err(err("Legacy grid import requires a plain EXT file"));
                    }
                }
                if !std::fs::symlink_metadata(&source_path).map_err(err)?.file_type().is_file() {
                    return Err(err("Legacy grid import requires a plain DAT file"));
                }
            }
            let source_grid = strict_import_grid(&source_dat)?;
            if grid_only && source_grid.is_none() { report.skipped += 1; continue; }
            let entries = if grid_only { None } else { Some(source_cues.strict_cue_entries().map_err(|e| {
                let extension = if has_source_ext { "EXT" } else { "DAT" };
                err(format!("USB {extension} for track {id}: {e}"))
            })?) };
            if entries.iter().flatten().any(|c| c.hot_cue > 16 || !matches!(c.kind, 1 | 2) || (c.kind == 2 && c.loop_time_ms <= c.time_ms)) {
                let extension = if has_source_ext { "EXT" } else { "DAT" };
                return Err(err(format!("USB {extension} for track {id}: Invalid USB cue data")));
            }
            let beats = source_dat.beat_grid().unwrap_or_default();
            let previous_bpm = state.read_db(|db| Ok(db.connection().query_row("SELECT COALESCE(BPM,0) FROM djmdContent WHERE ID=?1 AND rb_local_deleted=0", [id], |r| r.get::<_,u32>(0))?)).map_err(write_error)?;
            let bpm = beats.first().map_or(previous_bpm, |b| u32::from(b.tempo_x100));
            // The writer preserves the row BPM for raw zero. Compare that
            // effective change while keeping the raw value for the writer.
            let bpm_changed = bpm > 0 && bpm != previous_bpm;
            let relative = state.read_db(|db| rbl_db::write::analysis_data_path(db.connection(), id)).map_err(write_error)?;
            // A stored path that escapes the share root is skipped and reported,
            // never read or written.
            let Ok(target) = rbl_anlz::resolve(&location.share_root, &relative) else { report.skipped += 1; continue; };
            let target_ext = target.with_extension("EXT");
            // The collection already names its DAT. Changing its spelling
            // can select a different file on a case-sensitive filesystem.
            let target_dat = if target.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("DAT")) {
                target
            } else {
                target.with_extension("DAT")
            };
            if grid_only && !target_dat.exists() { report.skipped += 1; continue; }
            let mut files = Vec::new();
            let mut identities = Vec::new();
            // A stick that carries the cues and grid the library already has
            // is not a change: rewriting it would bump the track's analysis,
            // drop its grid undo history and reload the whole library for
            // nothing, and the next sync would copy it all back (#134).
            let mut differs = false;
            let mut grid_changed = false;
            let mut grid_order_changed = false;
            let mut cues_changed = false;
            for (extension, target) in [("DAT", target_dat), ("EXT", target_ext)] {
                if !target.exists() { continue; }
                let (mut dest, identity) = read_import_anlz_identified(&target, "local library", extension, id)?;
                let src = if extension == "DAT" { &source_dat } else { source_cues };
                if !grid_only {
                    let changed = !dest.sections.iter().filter(|s| s.is_cue_list()).eq(src.sections.iter().filter(|s| s.is_cue_list()));
                    cues_changed |= changed;
                    differs |= changed;
                    if changed {
                        dest.sections.retain(|s| !s.is_cue_list());
                        dest.sections.extend(src.sections.iter().filter(|s| s.is_cue_list()).cloned());
                    }
                }
                if extension == "DAT" && !beats.is_empty() {
                    grid_changed = !dest.sections.iter().filter(|s| s.as_beat_grid().is_some()).eq(source_dat.section(b"PQTZ"));
                    differs |= grid_changed;
                }
                if extension == "DAT" && !beats.is_empty() {
                    let previous_slot = dest.sections.iter().position(|section| section.tag.0 == *b"PQTZ");
                    dest.sections.retain(|s| s.tag.0 != *b"PQTZ");
                    if let Some(grid) = source_grid {
                        // Stock DAT readers consume PQTZ before waveform and
                        // cue sections. Keep its raw bytes, including when
                        // repairing files reordered by an earlier import.
                        let slot = dest.sections.iter().take_while(|section| matches!(&section.tag.0, b"PPTH" | b"PVBR")).count();
                        grid_order_changed = !grid_changed && previous_slot != Some(slot);
                        dest.sections.insert(slot, grid.clone());
                    }
                    differs |= grid_order_changed;
                }
                let bar_changed = extension == "EXT" && source_bar.is_some_and(|bar| bar != dest.first_bar());
                differs |= bar_changed;
                let bytes = if extension == "EXT" && grid_only {
                    if !grid_changed && !bar_changed { continue; }
                    match dest.with_extended_grid_cleared() {
                        Some(cleared) => cleared,
                        None if bar_changed => dest.to_bytes(),
                        None => continue,
                    }
                } else if extension == "EXT" && !(grid_order_changed && !cues_changed && !bpm_changed) {
                    dest.with_extended_grid_cleared().unwrap_or_else(|| dest.to_bytes())
                } else { dest.to_bytes() };
                let bytes = match source_bar.filter(|_| bar_changed) {
                    Some(bar) => rbl_anlz::parse(&bytes).ok().and_then(|ext| ext.with_first_bar(bar)).unwrap_or(bytes),
                    None => bytes,
                };
                identities.push(identity);
                files.push((target, bytes));
            }
            if files.is_empty() { report.skipped += 1; continue; }
            let identities = identities.into_iter().collect::<Option<Vec<_>>>();
            if !grid_only {
                match &identities {
                    Some(keys) => full_paths.extend(keys.iter().copied()),
                    None => unknown_full_identity = true,
                }
            }
            if grid_only {
                grid_only_tracks += 1;
                let Some(keys) = &identities else {
                    unavailable_grid_identity += 1;
                    report.skipped += 1;
                    continue;
                };
                for (key, (_, bytes)) in keys.iter().zip(&files) {
                    let hash = blake3::hash(bytes);
                    if grid_images.insert(*key, hash).is_some_and(|old| old != hash) {
                        ambiguous_grids.insert(*key);
                    }
                }
            }
            let identities = identities.unwrap_or_default();
            let cues_match = match &entries { Some(entries) => database_cues_match(state, id, entries)?, None => true };
            if !differs && !bpm_changed && cues_match {
                if grid_only { grid_noops.push(identities); }
                report.unchanged += 1; continue;
            }
            // Keep only paths across tracks. The private temporary directory
            // holds validated output and cue input until every track passes.
            let slot = prepared.len();
            // A physical order repair does not replace accepted cue rows.
            let order_only = grid_order_changed && !grid_changed && !cues_changed && !bpm_changed && cues_match;
            let cue_bytes = (!grid_only && !order_only).then(|| source_cues.to_bytes());
            let staged_bytes = files.iter().map(|(_, bytes)| bytes.len() as u64).sum::<u64>()
                + cue_bytes.as_ref().map_or(0, |bytes| bytes.len() as u64);
            if staged_bytes != 0 {
                ensure_stage_space(fs2::available_space(staging.path()).ok(), staged_bytes)?;
            }
            let payload = if grid_only {
                ImportPayload::Grid { expected_bpm: previous_bpm, analysis_path: relative }
            } else if let Some(cue_bytes) = cue_bytes {
                let cue_path = staging.path().join(format!("{slot}.cues"));
                std::fs::write(&cue_path, cue_bytes).map_err(err)?;
                ImportPayload::Cues(cue_path)
            } else {
                ImportPayload::Order { expected_bpm: previous_bpm, analysis_path: relative }
            };
            let mut staged_files = Vec::new();
            for (index, (target, bytes)) in files.into_iter().enumerate() {
                let staged = staging.path().join(format!("{slot}.{index}"));
                std::fs::write(&staged, bytes).map_err(err)?;
                staged_files.push((target, staged));
            }
            prepared.push((id.clone(), payload, if (grid_only || order_only) && bpm == 0 { previous_bpm } else { bpm }, staged_files, identities));
        }
        // A complete cue import keeps its established authority. Never let
        // a grid-only image built from the old shared DAT undo its cue edit.
        // Conflicting grid-only images have no unique owner either.
        let blocked = |key: &rbl_core::durable::FileIdentity| unknown_full_identity || full_paths.contains(key) || ambiguous_grids.contains(key);
        let before = prepared.len();
        prepared.retain(|(_, payload, _, _, keys)| !matches!(payload, ImportPayload::Grid { .. }) || !keys.iter().any(&blocked));
        let rejected_noops = grid_noops.iter().filter(|paths| paths.iter().any(&blocked)).count();
        let rejected_grids = before - prepared.len() + rejected_noops;
        report.unchanged -= rejected_noops;
        report.skipped += rejected_grids;
        if rejected_grids > 0 {
            let reason = if unknown_full_identity { "complete cue-import file identity is unavailable" } else { "their local analysis files have conflicting import owners" };
            report.warnings.push(format!("Skipped {rejected_grids} DAT-only grid import(s) because {reason}. Complete cue imports were retained."));
        }
        if unavailable_grid_identity > 0 {
            report.warnings.push(format!("Skipped {unavailable_grid_identity} DAT-only grid import(s) because local file identity could not be established."));
        }
        if grid_only_tracks > 0 {
            report.warnings.push(format!("Considered DAT beat grids for {grid_only_tracks} track(s) without complete USB cue data. Local cues were kept."));
        }
        // All tracks passed preflight. Store the settings and ratings, which
        // a failure below puts back, before the first cue write.
        store_settings(&settings_stash(state.backup_dir()), &std::mem::take(&mut settings_files), undo, &mut report)?;
        if let Some(plan) = rating_plan.take() { undo.ratings = ratings::apply(state, &plan, &mut report)?; }
        // All tracks passed preflight before the first write. Reload only a
        // bounded batch of staged output, sharing its database writer (#794).
        let mut pending: Vec<PendingCues> = Vec::new();
        let mut pending_bytes = 0usize;
        for (id, payload, bpm, staged_files, identities) in prepared {
            let payload = match payload {
                ImportPayload::Cues(cue_path) => ImportPayload::Cues(read_import_anlz(&cue_path, "staged USB", "cue data", &id)?
                    .strict_cue_entries().map_err(|e| err(format!("staged USB cue data for track {id}: {e}")))?),
                ImportPayload::Grid { expected_bpm, analysis_path } => ImportPayload::Grid { expected_bpm, analysis_path },
                ImportPayload::Order { expected_bpm, analysis_path } => ImportPayload::Order { expected_bpm, analysis_path },
            };
            let files = staged_files.into_iter().map(|(target, staged)| {
                std::fs::read(staged).map(|bytes| (target, bytes)).map_err(err)
            }).collect::<AppResult<Vec<_>>>()?;
            let bytes = files.iter().map(|(_, bytes)| bytes.len()).sum::<usize>();
            let item = PendingCues { id, payload, bpm, files, identities };
            // Keep the captured preflight group after an atomic replacement
            // changes its inode. Full/full retains its established path rule.
            if pending_bytes.saturating_add(bytes) > CUE_BATCH_BYTES || pending_overlaps(&pending, &item) {
                apply_cue_batch(state, editor, &location, std::mem::take(&mut pending), &mut report)?;
                pending_bytes = 0;
            }
            pending_bytes += bytes;
            pending.push(item);
            if pending.len() >= CUE_BATCH_TRACKS || pending_bytes >= CUE_BATCH_BYTES {
                apply_cue_batch(state, editor, &location, std::mem::take(&mut pending), &mut report)?;
                pending_bytes = 0;
            }
        }
        apply_cue_batch(state, editor, &location, pending, &mut report)?;
        drop(marker);
    }
    // Without a cue import nothing preflights first: store them now.
    store_settings(&settings_stash(state.backup_dir()), &std::mem::take(&mut settings_files), undo, &mut report)?;
    if let Some(plan) = rating_plan.take() { undo.ratings = ratings::apply(state, &plan, &mut report)?; }
    if history {
        use rusqlite::OptionalExtension;
        let volume = rbl_devices::volume_id(root);
        let persistent_volume = if db_id != 0 { volume_probe(root) } else { None };
        let epoch = manifest.as_ref().and_then(|manifest| manifest.history_epoch(db_id));
        // A stock or older export has no sealed epoch. Its history lineage is
        // the stick's persistent volume, the history number and the ordered
        // rows (the name is outside it). Without that identity, or when a
        // rekordbox import record is on the stick, plays could be counted
        // twice, so those imports stay uncounted (#581).
        let unverified_epoch = epoch.is_none().then(|| {
            let volume = persistent_volume.as_deref()?;
            (db_id != 0 && !rekordbox_import_receipt_exists(root)).then(|| mount_receipt::unverified_epoch(volume))
        }).flatten();
        let mut store = epoch.map(str::to_owned).or(unverified_epoch.clone()).map(|epoch| {
            let store = mount_receipt::Store::new(state.backup_dir(), &location.master_db, db_id,
                persistent_volume.as_deref(), &epoch, volume.clone());
            if unverified_epoch.is_some() { store.unverified() } else { store }
        });
        let read_history = || rbl_export::snapshot::Snapshot::read_history_import_with_snapshot(root)
            .map_err(|e| err(format!("Could not read play history: {e}")));
        let (mut catalogs, mut histories) = read_history()?;
        let has_rewrite = manifest.as_ref().and_then(|m| m.generation.as_ref())
            .is_some_and(|g| g.history_ordinal_rewrite.is_some());
        if store.is_some() && (has_rewrite || histories.iter().any(|entry| entry.source.is_sparse())) {
            use rbl_export::history_witness::{CatalogImage, OrdinalRewrite};
            if let Some(image) = CatalogImage::read(root) {
                (catalogs, histories) = read_history()?;
                if CatalogImage::read(root).as_ref() != Some(&image) {
                    return Err(err("The USB history catalogs changed during import."));
                }
                let rewrite = manifest.as_ref().and_then(|m| OrdinalRewrite::verified(m, db_id, &image));
                store = store.map(|store| store.with_catalog_image(image, rewrite.cloned()));
            }
        }
        let recordings = store.as_ref().map(|_| history::Recordings::from_catalogs(&catalogs, manifest.as_ref(), db_id));
        if let Some((recordings, manifest)) = recordings.as_ref().zip(manifest.as_ref()).filter(|_| epoch.is_some()) {
            let (eligible, conflicts) = recordings.reconcile_owned_appends(histories, manifest);
            histories = eligible;
            for (name, plays) in conflicts {
                report.skipped += plays;
                report.conflicting_histories.push(name);
            }
        }
        let history_tracks = state.read_db(|db| {
            let paths = db.track_paths();
            let mut query = db.connection().prepare("SELECT FolderPath FROM djmdContent WHERE ID=?1 AND rb_local_deleted=0")?;
            let mut catalog_ids = LiveIds::new(db.connection(), db_id)?;
            history::match_tracks(&catalogs, &histories, manifest.as_ref(), db_id, |id, source| {
                let id = id.to_string();
                Ok::<_, rbl_db::DbError>(match source {
                    // The stick's own id: an `ID`, or the `MasterSongID` rekordbox exports for it (#1421).
                    None => catalog_ids.resolve(&id)?,
                    // Our manifest records the `ID` and the source path it had.
                    Some(source) => {
                        let row = query.query_row([&id], |r| r.get::<_, Option<String>>(0)).optional()?;
                        row.flatten().is_some_and(|path| {
                            history::matches_manifest_source(&paths.stored_to_local(&path), source)
                        }).then_some(id)
                    }
                })
            })
        }).map_err(write_error)?;
        if let Some(original) = history_root {
            original.check(root).map_err(|_| err("Device is no longer connected"))?;
        }
        if persistent_volume.is_some()
            && (rbl_devices::volume_id(root) != volume || volume_probe(root) != persistent_volume)
        {
            return Err(err("Device is no longer connected"));
        }
        // Resolve one session at a time; only an eligible nonempty session
        // opens a writer. Each import still owns its existing transaction.
        let mut sessions = histories.into_iter().filter_map(|entry| {
            let session = entry.history;
            let source = &entry.source;
            // Name and track order can group an alias for display. They do
            // not prove its positions belong to the selected source session.
            if !source.has_ordered_ordinals() || entry.aliases.iter().any(|alias| !alias.has_ordered_ordinals()) {
                report.skipped += source.plays.len();
                report.ambiguous_history_order.push(session.name);
                return None;
            }
            if !history_tracks.aliases_match(source, &entry.aliases, recordings.as_ref()) {
                report.skipped += source.plays.len();
                report.warnings.push(format!("History '{}' has disagreeing track associations across its USB catalogs; it was left on the USB.", session.name));
                return None;
            }
            let tracks = history_tracks.for_source(source);
            let source_recordings = recordings.as_ref().map(|recordings| recordings.for_source(source));
            let matched: Vec<Option<String>> = source.plays.iter().map(|play| {
                if source_recordings.is_some_and(|rows| !rows.contains_key(&play.content_id)) { return None; }
                tracks.get(&play.content_id).cloned()
            }).collect();
            let unavailable = matched.iter().filter(|track| track.is_none()).count();
            if unavailable != 0 {
                report.skipped += unavailable;
                if store.is_none() || unavailable == matched.len() {
                    report.warnings.push(format!("History '{}' contains tracks that could not be matched to this library; it was left on the USB.", session.name));
                    return None;
                }
                report.warnings.push(format!("History '{}' has plays that could not be matched to this library.", session.name));
            }
            if matched.is_empty() { return None; }
            Some((session, entry.source, entry.aliases, matched))
        });
        if let Some(first) = sessions.next() {
            let (imported, uncounted, skipped, warnings) = state.write(|w| {
                let mut imported = 0;
                // Without a sealed epoch or a persistent volume identity, a
                // history's name, number and ordered plays cannot tell a
                // replay from a new session, so those imports leave DJ Play
                // Count alone (#581).
                let mut uncounted = 0;
                let mut skipped = 0;
                let mut warnings = Vec::new();
                for (session, source, aliases, matched) in std::iter::once(first).chain(sessions) {
                    let result = if let Some((store, recordings)) = store.as_ref().zip(recordings.as_ref()) {
                        let aliases: Vec<_> = aliases.iter().map(|alias| (alias, recordings.for_source(alias))).collect();
                        store.import(w, &session, &source, recordings.for_source(&source), &aliases, &matched)
                    } else {
                        let tracks: Vec<_> = matched.iter().flatten().cloned().collect();
                        mount_receipt::import_legacy(w, state.backup_dir(), &location.master_db,
                            db_id, &volume, persistent_volume.as_deref(), &session, &source, &tracks)
                    };
                    match result {
                        Ok(count) => {
                            imported += count;
                            if store.is_none() { uncounted += count; }
                        }
                        Err(rbl_db::DbError::Conflict(reason)) => {
                            skipped += matched.iter().flatten().count();
                            warnings.push(format!("History '{}': {reason}", session.name));
                        }
                        Err(error) => return Err(error),
                    }
                }
                Ok((imported, uncounted, skipped, warnings))
            }).map_err(write_error)?;
            report.histories += imported;
            report.uncounted_history_plays += uncounted;
            report.skipped += skipped;
            report.warnings.extend(warnings);
        }
    }
    Ok(report)
}

/// rekordbox is documented to keep an import record for a USB's history in
/// `rekordbox/ImportedHistory.xml` under the stick's `PIONEER` or `.PIONEER`
/// folder. This build cannot read it, so its presence means those plays may
/// already be counted. Names are matched without regard to case, because the
/// stick's file system may preserve a differently cased folder.
fn rekordbox_import_receipt_exists(root: &Path) -> bool {
    fn child(parent: &Path, name: &str) -> Vec<PathBuf> {
        std::fs::read_dir(parent).into_iter().flatten().flatten()
            .filter(|entry| entry.file_name().to_string_lossy().eq_ignore_ascii_case(name))
            .map(|entry| entry.path()).collect()
    }
    ["PIONEER", ".PIONEER"].iter()
        .flat_map(|folder| child(root, folder))
        .flat_map(|folder| child(&folder, "rekordbox"))
        .flat_map(|folder| child(&folder, "ImportedHistory.xml"))
        .any(|file| file.exists())
}

/// Most tracks whose cues one writer applies, and the most analysis-file
/// bytes held for them, before the batch is written.
const CUE_BATCH_TRACKS: usize = 32;
const CUE_BATCH_BYTES: usize = 32 << 20;

/// A validated cue or grid change and its analysis files, ready to apply.
enum ImportPayload<C> {
    Cues(C),
    Grid { expected_bpm: u32, analysis_path: String },
    // A full-cue source with matching accepted cues; keep full-source priority
    // while journaling only its physical DAT repair and analysis revision.
    Order { expected_bpm: u32, analysis_path: String },
}

struct PendingCues {
    id: String,
    payload: ImportPayload<Vec<rbl_anlz::CueEntry>>,
    bpm: u32,
    files: Vec<(std::path::PathBuf, Vec<u8>)>,
    identities: Vec<rbl_core::durable::FileIdentity>,
}

fn pending_overlaps(pending: &[PendingCues], incoming: &PendingCues) -> bool {
    pending.iter().any(|previous| {
        previous.files.iter().any(|(path, _)| incoming.files.iter().any(|(other, _)| other == path)) ||
        ((!matches!(previous.payload, ImportPayload::Cues(_)) || !matches!(incoming.payload, ImportPayload::Cues(_))) &&
            previous.identities.iter().any(|key| incoming.identities.contains(key)))
    })
}

/// Applies a batch of planned imports: every track's journal and files first,
/// then all the library edits on one writer, then the journals are committed.
/// The caller holds the edit gate and analysis-write lock, as `import` does,
/// so opening the writer cannot recover these not-yet-committed journals.
/// Each track keeps its own journal and its own database transaction, so a
/// failure part-way leaves each track either fully imported or put back, as
/// `file_journal::recover` decides from its row.
///
/// Every track is planned before any is published, so two tracks sharing one
/// analysis file are both planned against the disk as it was before the batch:
/// the later one can be counted unchanged and the earlier one's version stays.
fn apply_cue_batch(
    state: &AppState, editor: &crate::grid::GridEditor, location: &rbl_db::LibraryLocation,
    batch: Vec<PendingCues>, report: &mut ImportReport,
) -> AppResult<()> {
    if batch.is_empty() { return Ok(()); }
    let mut journals = Vec::with_capacity(batch.len());
    for item in &batch {
        let prepared = state.read_db(|db| Ok(match &item.payload {
            ImportPayload::Cues(_) => crate::file_journal::FileJournal::prepare_cue_import_with(db, state.backup_dir(), location, &item.id, item.bpm, &item.files),
            ImportPayload::Grid { analysis_path, .. } | ImportPayload::Order { analysis_path, .. } => crate::file_journal::FileJournal::prepare_grid_with(db, state.backup_dir(), location, &item.id, item.bpm, analysis_path, &item.files),
        }))
            .map_err(write_error)
            .and_then(|prepared| prepared);
        match prepared {
            Ok(journal) => journals.push(journal),
            Err(e) => { for journal in &journals { journal.rollback()?; } return Err(e); }
        }
    }
    for journal in &journals {
        if let Err(e) = journal.publish() { for journal in &journals { journal.rollback()?; } return Err(e); }
    }
    let written = state.write(|w| {
        for item in &batch {
            match &item.payload {
                ImportPayload::Cues(entries) => w.import_usb_cues(&item.id, entries, item.bpm)?,
                ImportPayload::Grid { expected_bpm, analysis_path } | ImportPayload::Order { expected_bpm, analysis_path } => w.save_grid_revision_if_current(&item.id, item.bpm, *expected_bpm, analysis_path)?,
            }
        }
        Ok(())
    });
    if let Err(e) = written {
        // Rows already edited keep their new files; the rest are put back.
        // Read the persisted USNs rather than guessing from the error: a
        // database call may report failure after its commit reached disk.
        let changed = state.read_db(|db| Ok(journals.iter().map(|journal| journal.row_changed(db)).collect::<AppResult<Vec<_>>>()))
            .map_err(write_error).and_then(|changed| changed)
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "could not inspect failed cue import rows; discarding batch grid history");
                vec![true; batch.len()]
            });
        let reconciled = journals.pop().map_or(Ok(()), |journal| journal.reconcile(location));
        for (item, changed) in batch.iter().zip(changed) {
            if changed { editor.forget_history(&item.id); }
        }
        reconciled?;
        return Err(write_error(e));
    }
    for (journal, item) in journals.into_iter().zip(batch) {
        journal.commit()?;
        editor.forget_history(&item.id);
        report.changed.push(item.id);
        report.tracks += 1;
    }
    Ok(())
}

/// Leaves one stick row for each library track the stick names more than
/// once, so cue application no longer depends on the order the rows are
/// visited in (each row carries its own analysis, and the one applied last
/// used to win, a different one from run to run).
///
/// A row the manifest recorded for the track, by the audio source it was
/// copied from, is the row this app wrote for it and is kept over any other
/// (`owned`, export id to library id, which must be this track's id). Without
/// that, rows that share one analysis file carry the same cues, so the lowest
/// id stands for them without a warning. Rows with different analysis and
/// no manifest record to tell them apart are all set aside with a warning:
/// importing either would be a guess, and the stick keeps them.
fn resolve_duplicate_rows(tracks: &mut HashMap<u32, (String, String)>, owned: &HashMap<u32, String>, report: &mut ImportReport) {
    let mut by_track: std::collections::BTreeMap<String, Vec<u32>> = std::collections::BTreeMap::new();
    for (row, (master, _)) in tracks.iter() { by_track.entry(master.clone()).or_default().push(*row); }
    let mut dropped = Vec::new();
    for (master, mut rows) in by_track {
        if rows.len() < 2 { continue; }
        rows.sort_unstable();
        // Owned means the manifest maps this export id to this very library
        // track. A row that kept another library id (rewritten or foreign)
        // has no claim from the export id alone.
        let mut candidates: Vec<u32> = rows.iter().copied().filter(|row| owned.get(row) == Some(&master)).collect();
        let owned_row = !candidates.is_empty();
        if !owned_row { candidates.clone_from(&rows); }
        let mut analyses: Vec<&str> = candidates.iter().map(|row| tracks[row].1.as_str()).collect();
        analyses.sort_unstable();
        analyses.dedup();
        // One exact, non-empty path is one file. Empty paths prove nothing
        // about each other, and paths are compared as written, never
        // normalised, so a near-miss is left out rather than assumed equal.
        let shared = !owned_row && analyses.len() == 1 && !analyses[0].is_empty();
        let keep = (candidates.len() == 1 || (analyses.len() == 1 && (owned_row || shared))).then(|| candidates[0]);
        if !shared {
            report.warnings.push(match keep {
                Some(row) => format!("Library track {master} is named by more than one USB track; only the cues of USB track {row} were imported."),
                None => format!("Library track {master} is named by more than one USB track and nothing says which is yours; their cues were left out of the import."),
            });
        }
        dropped.extend(rows.into_iter().filter(|row| Some(*row) != keep));
    }
    report.skipped += dropped.len();
    for row in dropped { tracks.remove(&row); }
}

/// Drops the stick's tracks whose library id names no live `djmdContent`
/// row, and says how many went.
///
/// A stick keeps naming a track by `masterContentId` after the track has
/// left the library: removed from the collection, or the stick written from
/// another copy of the same library (the same `masterDbId`). Such a track is
/// treated as one from another library: its cues are not imported, and a
/// history that plays it stays on the stick with a warning. Trusting the id
/// failed the whole import part-way, with "Query returned no rows" for cues
/// and "USB history contains an unknown track" for history, and so every
/// sync that imports history first (#138).
///
/// The id is the track's `ID` or, failing that, the `MasterSongID` that
/// rekordbox exports in its place (#1421); each kept entry is rewritten to
/// the `ID` it resolved to, which every later step looks the track up by.
fn retain_live(state: &AppState, tracks: &mut HashMap<u32, (String, String)>, db_id: u64) -> AppResult<usize> {
    if tracks.is_empty() { return Ok(0); }
    let before = tracks.len();
    let ids: Vec<String> = tracks.values().map(|(id, _)| id.clone()).collect();
    let live: HashMap<String, String> = state.read_db(|db| {
        let mut resolver = LiveIds::new(db.connection(), db_id)?;
        let mut live = HashMap::new();
        for id in ids {
            if let Some(resolved) = resolver.resolve(&id)? { live.insert(id, resolved); }
        }
        Ok(live)
    }).map_err(write_error)?;
    tracks.retain(|_, (id, _)| match live.get(id) {
        Some(resolved) => { id.clone_from(resolved); true }
        None => false,
    });
    Ok(before - tracks.len())
}

/// Finds the live `djmdContent.ID` a stick's `masterContentId` names: the
/// row with that `ID`, else the one row of this library whose
/// `MasterSongID` it is. rekordbox 7.2.19 `RowDataTrack::getMasterContentID`
/// exports the nonzero stored master song id in place of the row's id, so a
/// track merged or imported from an older library returns under that id
/// (#1421). An `ID` match wins; a song id two rows share names neither.
struct LiveIds<'c> {
    by_id: rusqlite::Statement<'c>,
    by_song: HashMap<u64, Option<String>>,
}

impl<'c> LiveIds<'c> {
    fn new(connection: &'c rusqlite::Connection, db_id: u64) -> rbl_db::Result<Self> {
        Ok(Self {
            by_id: connection.prepare("SELECT 1 FROM djmdContent WHERE ID=?1 AND rb_local_deleted=0")?,
            by_song: rbl_db::export_info::master_song_ids(connection, db_id)?,
        })
    }

    fn resolve(&mut self, id: &str) -> rbl_db::Result<Option<String>> {
        if self.by_id.exists([id])? { return Ok(Some(id.to_owned())); }
        Ok(id.parse::<u64>().ok().and_then(|song| self.by_song.get(&song).cloned().flatten()))
    }
}

/// Match the recorded source path against one live master-library reader.
/// A large manifest reuses its lookup instead of preparing SQL per track.
fn match_manifest_sources(
    connection: &rusqlite::Connection,
    paths: &rbl_db::TrackPaths,
    manifest_tracks: &[rbl_export::ManifestTrack],
    tracks: &mut HashMap<u32, (String, String)>,
) -> HashMap<u32, String> {
    let mut rating_tracks = HashMap::new();
    if manifest_tracks.is_empty() { return rating_tracks; }
    // An unavailable optional manifest lookup must leave existing device matches intact.
    let Ok(mut lookup) = connection.prepare("SELECT FolderPath FROM djmdContent WHERE ID=?1 AND rb_local_deleted=0") else {
        return rating_tracks;
    };
    for track in manifest_tracks {
        let id = track.library_id.to_string();
        let stored = lookup.query_row([&id], |row| row.get::<_, String>(0)).ok();
        // The manifest records the path as the index resolved it.
        let matched = stored.is_some_and(|path| paths.stored_to_local(&path) == track.source);
        if matched {
            rating_tracks.insert(track.export_id, id.clone());
            let analysis = if track.anlz_dir.is_empty() { String::new() } else { format!("{}/ANLZ0000.DAT", track.anlz_dir) };
            tracks.entry(track.export_id).or_insert((id, analysis));
        }
    }
    rating_tracks
}

/// Whether the library's cue rows for `id` are the ones `import_usb_cues`
/// would write for `entries`. Compared as a set: the order rows were
/// inserted in carries no meaning.
fn database_cues_match(state: &AppState, id: &str, entries: &[rbl_anlz::CueEntry]) -> AppResult<bool> {
    // A memory cue's colour is its `Color`, 0-7; any other value is none,
    // as rekordbox reads it, so 255 and -1 compare as one.
    type Row = (i64, Option<i64>, i64, Option<i64>, i64, String);
    let mut wanted: Vec<Row> = entries.iter().map(|cue| {
        let end = (cue.kind == 2).then_some(i64::from(cue.loop_time_ms));
        let memory = Some(cue.library_color()).filter(|c| (0..=7).contains(c) && cue.hot_cue == 0);
        (i64::from(cue.time_ms), end, i64::from(cue.library_kind()), memory, i64::from(cue.library_color_table_index()), cue.comment.clone().unwrap_or_default())
    }).collect();
    let mut stored: Vec<Row> = state.read_db(|db| {
        let mut q = db.connection().prepare(
            "SELECT COALESCE(InMsec,0), OutMsec, COALESCE(Kind,0),
                    CASE WHEN Kind IN (0,4) AND Color BETWEEN 0 AND 7 THEN Color END,
                    COALESCE(ColorTableIndex,0), COALESCE(Comment,'')
             FROM djmdCue WHERE ContentID=?1 AND rb_local_deleted=0",
        )?;
        let rows = q.query_map([id], |r| Ok((r.get(0)?, r.get::<_, Option<i64>>(1)?.filter(|end| *end >= 0), r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?
            .collect::<Result<Vec<Row>, _>>()?;
        Ok(rows)
    }).map_err(write_error)?;
    wanted.sort();
    stored.sort();
    Ok(wanted == stored)
}

fn validate_settings(name: &str, bytes: &[u8]) -> Result<(), String> {
    if bytes.len() < 108 || bytes.len() > 4096 { return Err(format!("Invalid {name}")); }
    let size = u32::from_le_bytes(bytes[100..104].try_into().map_err(|e: std::array::TryFromSliceError| e.to_string())?) as usize;
    if size + 108 != bytes.len() || bytes[0..4] != [96, 0, 0, 0] { return Err(format!("Invalid {name} length")); }
    let end = 104 + size;
    let mut crc = 0u16;
    for byte in &bytes[if name == "DJMMYSETTING.DAT" { 0 } else { 104 }..end] {
        crc ^= u16::from(*byte) << 8;
        for _ in 0..8 { crc = if crc & 0x8000 == 0 { crc << 1 } else { (crc << 1) ^ 0x1021 }; }
    }
    let stored = u16::from_le_bytes([bytes[end], bytes[end+1]]);
    if stored != crc { return Err(format!("Invalid {name} checksum")); }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::io::Seek;
    #[test]
    fn manifest_sources_match_only_live_resolved_paths_and_preserve_device_matches() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE djmdContent (ID TEXT, FolderPath TEXT, rb_local_deleted INTEGER);
             INSERT INTO djmdContent VALUES ('1', '/old/a.wav', 0), ('2', '/old/b.wav', 0),
                 ('3', '/old/c.wav', 1), ('4', '/other/d.wav', 0);",
        ).unwrap();
        let track = |export_id, library_id, source| serde_json::from_value::<rbl_export::ManifestTrack>(serde_json::json!({
            "export_id": export_id, "library_id": library_id, "source": source,
            "audio": "", "anlz_dir": "PIONEER/ANLZ", "size": 0, "modified": 0, "analysis": 0,
        })).unwrap();
        let manifest = [track(10, 1, "/new/a.wav"), track(20, 2, "/new/b.wav"),
            track(30, 3, "/new/c.wav"), track(40, 4, "/new/d.wav"), track(50, 5, "/new/e.wav")];
        let drive = rbl_db::TrackPaths::new(rbl_db::DriveMapping::new("/old/", "/new/"), None, None);
        let device_match = ("6".to_owned(), "device.DAT".to_owned());
        let mut tracks = HashMap::from([(20, device_match.clone())]);
        let ratings = match_manifest_sources(&db, &drive, &manifest, &mut tracks);
        assert_eq!(ratings, HashMap::from([(10, "1".to_owned()), (20, "2".to_owned())]));
        assert_eq!(tracks, HashMap::from([(10, ("1".to_owned(), "PIONEER/ANLZ/ANLZ0000.DAT".to_owned())), (20, device_match)]));

        // An unavailable manifest lookup must not discard OneLibrary matches.
        let missing_table = rusqlite::Connection::open_in_memory().unwrap();
        let before = tracks.clone();
        let ratings = match_manifest_sources(&missing_table, &drive, &manifest, &mut tracks);
        assert_eq!(ratings.len(), 0);
        assert_eq!(tracks, before);
    }

    #[test]
    fn oversized_analysis_is_rejected_before_reading() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("ANLZ0000.DAT");
        std::fs::File::create(&file).unwrap().set_len(MAX_IMPORT_ANLZ_BYTES + 1).unwrap();
        let error = read_import_anlz(&file, "USB", "DAT", "123").unwrap_err().to_string();
        assert!(error.contains("USB DAT for track 123"), "{error}");
        assert!(error.contains("64 MiB"), "{error}");
    }
    #[cfg(unix)]
    #[test]
    fn open_handle_is_bounded_even_if_path_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ANLZ0000.DAT");
        let mut valid = rbl_anlz::write::AnlzBuilder::new();
        valid.path("/original.mp3");
        std::fs::write(&path, valid.finish()).unwrap();
        let handle = std::fs::File::open(&path).unwrap();
        // Renaming keeps the original handle on its inode while the path now
        // names an oversized replacement (on platforms allowing the rename).
        let original = dir.path().join("original.DAT");
        std::fs::rename(&path, &original).unwrap();
        std::fs::File::create(&path).unwrap().set_len(MAX_IMPORT_ANLZ_BYTES + 1).unwrap();
        assert_eq!(read_import_anlz_file(handle, "USB", "DAT", "123").unwrap().path().as_deref(), Some("/original.mp3"));
        assert!(read_import_anlz(&path, "USB", "DAT", "123").unwrap_err().to_string().contains("64 MiB"));
    }
    #[test]
    fn stage_recovery_only_removes_unlocked_owned_directories() {
        let dir = tempfile::tempdir().unwrap();
        let backup = dir.path();
        let stale = backup.join(format!("{STAGE_PREFIX}stale"));
        let active = backup.join(format!("{STAGE_PREFIX}active"));
        let lookalike = backup.join(format!("{STAGE_PREFIX}unmarked"));
        for path in [&stale, &active, &lookalike] { std::fs::create_dir(path).unwrap(); }
        for path in [&stale, &active] {
            std::fs::write(path.join(STAGE_MARKER), "rbxport usb import stage v1").unwrap();
        }
        let live = std::fs::OpenOptions::new().read(true).write(true).open(active.join(STAGE_MARKER)).unwrap();
        fs2::FileExt::lock_exclusive(&live).unwrap();
        recover_stale_stages(backup).unwrap();
        assert!(!stale.exists());
        assert!(active.exists());
        assert!(lookalike.exists());
        drop(live);
        recover_stale_stages(backup).unwrap();
        assert!(!active.exists());
    }
    #[test]
    fn stage_recovery_tolerates_stages_removed_by_their_owner() {
        let dir = tempfile::tempdir().unwrap();
        let backup = dir.path().canonicalize().unwrap();
        // A stage that is gone by the time it is examined is not an error.
        let gone = backup.join(format!("{STAGE_PREFIX}gone"));
        assert_eq!(recover_stage(&gone, &backup).unwrap_err().kind(), std::io::ErrorKind::NotFound);
        // A directory without its marker is left alone.
        let unmarked = backup.join(format!("{STAGE_PREFIX}unmarked"));
        std::fs::create_dir(&unmarked).unwrap();
        recover_stage(&unmarked, &backup).unwrap();
        assert!(unmarked.exists());
        // A backup directory that vanished has nothing to recover.
        recover_stale_stages(&backup.join("missing")).unwrap();
    }
    #[test]
    fn stage_recovery_skips_entry_deleted_after_listing() {
        let dir = tempfile::tempdir().unwrap();
        let backup = dir.path().canonicalize().unwrap();
        let vanishing = backup.join(format!("{STAGE_PREFIX}vanishing"));
        let kept = backup.join(format!("{STAGE_PREFIX}unmarked"));
        for path in [&vanishing, &kept] {
            std::fs::create_dir(path).unwrap();
        }
        let mut deleted = 0;
        recover_stale_stages_with(&backup, |path| {
            if path == vanishing {
                std::fs::remove_dir(path).unwrap();
                deleted += 1;
            }
        }).unwrap();
        assert_eq!(deleted, 1);
        assert!(!vanishing.exists());
        // The scan continued past the vanished entry.
        assert!(kept.exists());
    }
    #[test]
    fn stage_recovery_surfaces_entry_errors_with_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let backup = dir.path().canonicalize().unwrap();
        let stage = backup.join(format!("{STAGE_PREFIX}readonly-marker"));
        std::fs::create_dir(&stage).unwrap();
        let marker = stage.join(STAGE_MARKER);
        std::fs::write(&marker, STAGE_MARKER_CONTENT).unwrap();
        let mut permissions = std::fs::metadata(&marker).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&marker, permissions).unwrap();
        // Opening the marker for writing then fails with PermissionDenied,
        // not NotFound. A privileged user ignores the flag, so skip there.
        if std::fs::OpenOptions::new().write(true).open(&marker).is_ok() { return; }
        let message = recover_stale_stages(&backup).unwrap_err().to_string();
        assert!(message.contains(&stage.display().to_string()), "{message}");
        assert!(stage.exists());
    }
    #[test]
    fn stage_recovery_errors_name_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("not-a-directory");
        std::fs::write(&file, b"x").unwrap();
        let message = recover_stale_stages(&file).unwrap_err().to_string();
        assert!(message.contains("not-a-directory"), "{message}");
    }
    #[test]
    fn marker_content_is_read_through_the_locking_handle() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STAGE_MARKER);
        std::fs::write(&path, STAGE_MARKER_CONTENT).unwrap();
        let mut held = std::fs::OpenOptions::new().read(true).write(true).open(&path).unwrap();
        fs2::FileExt::lock_exclusive(&held).unwrap();
        // Position must not matter: the helper rewinds before reading.
        held.seek(std::io::SeekFrom::End(0)).unwrap();
        assert!(marker_has_owner_content(&mut held).unwrap());
        for bad in ["", "rbxport usb import stage v2", "rbxport usb import stage v1 trailing"] {
            held.set_len(0).unwrap();
            held.rewind().unwrap();
            std::io::Write::write_all(&mut held, bad.as_bytes()).unwrap();
            assert!(!marker_has_owner_content(&mut held).unwrap(), "{bad:?}");
        }
    }
    /// The staged analysis files live on disk, so only each file (64 MiB) and
    /// each applied batch (32 MiB) are bounded in memory. A library whose
    /// changed analysis files add up to more than 512 MiB must still import
    /// whole; the old aggregate cap refused it as "over 512 MiB" (#1214).
    /// Verified: 5 tracks, 560 MiB staged, all imported with kept bytes intact.
    #[test]
    #[ignore = "writes about 2 GiB and takes minutes in a debug build; run with --ignored"]
    fn staged_analysis_beyond_512_mib_in_total_still_imports_every_track() {
        const SECTION_BYTES: usize = 56 << 20;
        const TRACKS: usize = 5;
        assert!(u64::try_from(SECTION_BYTES).unwrap() < MAX_IMPORT_ANLZ_BYTES);
        let dir = tempfile::tempdir().unwrap();
        let (state, location, usb, _) = library_and_stick(dir.path());
        let mut targets = Vec::new();
        for index in 0..TRACKS {
            let id = rbl_db::fixture::track_id(index);
            let relative = state.write(|w| w.analysis_data_path_for(&id)).unwrap();
            state.write(|w| w.register_analysis(&id, &rbl_db::write::AnalysisRegistration {
                bpm_x100: 12000, key: None, analysis_data_path: &relative,
            })).unwrap();
            let target = rbl_anlz::resolve(&location.share_root, &relative).unwrap();
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            // Local DAT and EXT each carry a section the import keeps, so each
            // track stages about 2 * SECTION_BYTES.
            for (path, extended) in [(target.clone(), false), (target.with_extension("EXT"), true)] {
                let mut anlz = rbl_anlz::write::AnlzBuilder::new();
                anlz.path("/original.mp3").cue_lists(extended)
                    .raw(rbl_core::FourCc::new(b"PXXX"), Vec::new(), vec![u8::try_from(index).unwrap() + 1; SECTION_BYTES]);
                std::fs::write(path, anlz.finish()).unwrap();
            }
            targets.push(target);
        }
        let local_total: u64 = targets.iter().map(|t| std::fs::metadata(t).unwrap().len() + std::fs::metadata(t.with_extension("EXT")).unwrap().len()).sum();
        assert!(local_total > 512 << 20, "fixture must stage more than the old 512 MiB cap: {local_total}");
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        let report = import(&state, &editor, &usb, true, false, false, false).unwrap();
        assert_eq!(report.tracks, TRACKS);
        for (index, target) in targets.iter().enumerate() {
            for path in [target.clone(), target.with_extension("EXT")] {
                let anlz = rbl_anlz::Anlz::read(&path).unwrap();
                let kept = anlz.sections.iter().find(|s| s.tag.0 == *b"PXXX").unwrap();
                assert!(kept.payload.len() == SECTION_BYTES && kept.payload.iter().all(|b| *b == u8::try_from(index).unwrap() + 1), "{path:?} lost bytes");
                assert!(anlz.sections.iter().any(rbl_anlz::Section::is_cue_list), "{path:?} took no USB cues");
            }
        }
        assert!(!std::fs::read_dir(state.backup_dir()).unwrap().any(|entry| entry.unwrap().file_name().to_string_lossy().starts_with(STAGE_PREFIX)));
    }
    #[test]
    fn stage_limit_follows_free_space_rather_than_a_fixed_size() {
        const PAYLOAD: u64 = 600 * 1024 * 1024;
        assert!(ensure_stage_space(Some(STAGE_FREE_RESERVE + PAYLOAD), PAYLOAD).is_ok());
        assert!(ensure_stage_space(None, PAYLOAD).is_ok());
        assert!(ensure_stage_space(Some(STAGE_FREE_RESERVE - 1), 1).is_err());
        let error = ensure_stage_space(Some(STAGE_FREE_RESERVE + PAYLOAD - 1), PAYLOAD).unwrap_err();
        assert!(error.message.contains("Free some disk space"));
    }

    #[test]
    fn malformed_later_cue_frame_preserves_both_tracks() {
        for damage in ["marker", "short length", "overrun", "trailing", "count 1/0", "count 2/1", "DAT count 2/1"] {
            let dir = tempfile::tempdir().unwrap();
            let (state, location, usb, _) = library_and_stick(dir.path());
            let ids = [rbl_db::fixture::track_id(0), rbl_db::fixture::track_id(1)];
            let mut targets = Vec::new();
            for (index, id) in ids.iter().enumerate() {
                let relative = state.write(|w| w.analysis_data_path_for(id)).unwrap();
                state.write(|w| w.register_analysis(id, &rbl_db::write::AnalysisRegistration {
                    bpm_x100: 12000, key: None, analysis_data_path: &relative,
                })).unwrap();
                let target = rbl_anlz::resolve(&location.share_root, &relative).unwrap();
                std::fs::create_dir_all(target.parent().unwrap()).unwrap();
                let mut dat = rbl_anlz::write::AnlzBuilder::new();
                dat.path("/original.mp3").cue_lists(false);
                std::fs::write(&target, dat.finish()).unwrap();
                let mut ext = rbl_anlz::write::AnlzBuilder::new();
                ext.path("/original.mp3").cue_lists(true);
                std::fs::write(target.with_extension("EXT"), ext.finish()).unwrap();
                let stick = usb.join(format!("PIONEER/USBANLZ/P000/{:08}/", index + 1));
                write_stick(&stick, &[stick_cue(1, 1000, None, 22, "original")]);
                targets.push(target);
            }
            let editor = crate::grid::GridEditor::at(state.backup_dir());
            assert_eq!(import(&state, &editor, &usb, true, false, false, false).unwrap().tracks, 2);
            for index in 0..2 {
                let stick = usb.join(format!("PIONEER/USBANLZ/P000/{:08}/", index + 1));
                write_stick(&stick, &[stick_cue(1, 2000, None, 22, "changed")]);
            }
            let bad = usb.join("PIONEER/USBANLZ/P000/00000002/ANLZ0000.DAT")
                .with_extension(if damage == "DAT count 2/1" { "DAT" } else { "EXT" });
            let mut anlz = rbl_anlz::Anlz::read(&bad).unwrap();
            if damage == "DAT count 2/1" {
                let ext = rbl_anlz::Anlz::read(&bad.with_extension("EXT")).unwrap();
                anlz.sections.extend(ext.sections.into_iter().filter(|s| s.tag.0 == *b"PCO2"));
            }
            let cue = anlz.sections.iter_mut().find(|s| s.tag.0 == *b"PCO2" && !s.payload.is_empty()).unwrap();
            match damage {
                "marker" => cue.payload[..4].copy_from_slice(b"BAD!"),
                "short length" => cue.payload[8..12].copy_from_slice(&1_u32.to_be_bytes()),
                "overrun" => cue.payload[8..12].copy_from_slice(&u32::MAX.to_be_bytes()),
                "trailing" => cue.payload.push(0),
                "count 1/0" => cue.payload.clear(),
                "count 2/1" | "DAT count 2/1" => cue.header[4..6].copy_from_slice(&2_u16.to_be_bytes()),
                _ => unreachable!(),
            }
            std::fs::write(&bad, anlz.to_bytes()).unwrap();
            let snapshot = || ids.iter().zip(&targets).map(|(id, target)| {
                let db = state.read_db(|db| {
                    let track = db.connection().query_row("SELECT BPM, AnalysisUpdated, rb_local_usn FROM djmdContent WHERE ID=?1", [id],
                        |r| Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<i64>>(2)?)))?;
                    let mut q = db.connection().prepare("SELECT InMsec, OutMsec, Kind, ColorTableIndex, Comment FROM djmdCue WHERE ContentID=?1 AND rb_local_deleted=0 ORDER BY InMsec")?;
                    let cues = q.query_map([id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?, r.get::<_, Option<String>>(4)?)))?
                        .collect::<Result<Vec<_>, _>>()?;
                    Ok((track, cues))
                }).unwrap();
                (db, std::fs::read(target).unwrap(), std::fs::read(target.with_extension("EXT")).unwrap())
            }).collect::<Vec<_>>();
            let before = snapshot();
            assert!(before.iter().all(|(db, _, _)| !db.1.is_empty()), "fixture must hold real local cues");
            let error = import(&state, &editor, &usb, true, false, false, false).unwrap_err().to_string();
            let extension = if damage == "DAT count 2/1" { "DAT" } else { "EXT" };
            assert!(error.contains(&format!("USB {extension} for track {}", ids[1])), "{error}");
            assert_eq!(snapshot(), before, "{damage} changed local state");
            assert_eq!(std::fs::read(&bad).unwrap(), anlz.to_bytes());
        }
    }
    #[test]
    fn malformed_anlz_preflight_leaves_all_cues_and_grids_untouched() {
        // The valid lower-ID track precedes the malformed one in the sorted
        // write order. Without preflight, it would commit first.
        for (stage, extension) in [
            ("USB", "DAT"), ("USB", "EXT"),
            ("local library", "DAT"), ("local library", "EXT"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (state, location, usb, _) = library_and_stick(dir.path());
            let ids = [rbl_db::fixture::track_id(0), rbl_db::fixture::track_id(1)];
            let mut targets = Vec::new();
            for id in &ids {
                let relative = state.write(|w| w.analysis_data_path_for(id)).unwrap();
                state.write(|w| w.register_analysis(id, &rbl_db::write::AnalysisRegistration {
                    bpm_x100: 12000, key: None, analysis_data_path: &relative,
                })).unwrap();
                let target = rbl_anlz::resolve(&location.share_root, &relative).unwrap();
                std::fs::create_dir_all(target.parent().unwrap()).unwrap();
                let mut dat = rbl_anlz::write::AnlzBuilder::new();
                dat.path("/original.mp3").cue_lists(false);
                std::fs::write(&target, dat.finish()).unwrap();
                let mut ext = rbl_anlz::write::AnlzBuilder::new();
                ext.path("/original.mp3").cue_lists(true);
                std::fs::write(target.with_extension("EXT"), ext.finish()).unwrap();
                targets.push(target);
            }
            let bad = if stage == "USB" {
                usb.join("PIONEER/USBANLZ/P000/00000002/ANLZ0000.DAT").with_extension(extension)
            } else {
                targets[1].with_extension(extension)
            };
            std::fs::write(&bad, b"NOPE00000000").unwrap();
            let snapshot = || ids.iter().zip(&targets).map(|(id, target)| {
                let db = state.read_db(|db| {
                    let track = db.connection().query_row(
                        "SELECT BPM, AnalysisUpdated, rb_local_usn FROM djmdContent WHERE ID=?1", [id],
                        |r| Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<i64>>(2)?)),
                    )?;
                    let cues = db.connection().query_row(
                        "SELECT COUNT(*) FROM djmdCue WHERE ContentID=?1 AND rb_local_deleted=0", [id],
                        |r| r.get::<_, i64>(0),
                    )?;
                    Ok((track, cues))
                }).unwrap();
                (db, std::fs::read(target).unwrap(), std::fs::read(target.with_extension("EXT")).unwrap())
            }).collect::<Vec<_>>();
            let before = snapshot();
            let editor = crate::grid::GridEditor::at(state.backup_dir());
            let error = import(&state, &editor, &usb, true, false, false, false).unwrap_err().to_string();
            assert!(error.contains(&format!("{stage} {extension} for track {}", ids[1])), "{error}");
            assert!(error.contains("PMAI"), "{error}");
            assert!(!error.contains(&dir.path().to_string_lossy().to_string()), "path leaked: {error}");
            assert_eq!(snapshot(), before, "{stage} {extension} changed another track");
            assert_eq!(std::fs::read(&bad).unwrap(), b"NOPE00000000", "malformed input was rewritten");
        }
    }
    #[test]
    fn parseable_invalid_cues_prevent_a_prior_track_from_committing() {
        for (invalid_field, extension) in [
            ("kind", "EXT"), ("hot cue", "EXT"), ("loop end", "EXT"),
            ("kind", "DAT"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (state, location, usb, _) = library_and_stick(dir.path());
            let ids = [rbl_db::fixture::track_id(0), rbl_db::fixture::track_id(1)];
            let mut targets = Vec::new();
            for id in &ids {
                let relative = state.write(|w| w.analysis_data_path_for(id)).unwrap();
                state.write(|w| w.register_analysis(id, &rbl_db::write::AnalysisRegistration {
                    bpm_x100: 12000, key: None, analysis_data_path: &relative,
                })).unwrap();
                let target = rbl_anlz::resolve(&location.share_root, &relative).unwrap();
                std::fs::create_dir_all(target.parent().unwrap()).unwrap();
                let mut dat = rbl_anlz::write::AnlzBuilder::new();
                dat.path("/original.mp3").cue_lists(false);
                std::fs::write(&target, dat.finish()).unwrap();
                let mut ext = rbl_anlz::write::AnlzBuilder::new();
                ext.path("/original.mp3").cue_lists(true);
                std::fs::write(target.with_extension("EXT"), ext.finish()).unwrap();
                targets.push(target);
            }
            let bad = usb.join("PIONEER/USBANLZ/P000/00000002/ANLZ0000.DAT").with_extension(extension);
            let mut anlz = rbl_anlz::Anlz::read(&bad).unwrap();
            if extension == "DAT" {
                let ext = bad.with_extension("EXT");
                let extended = rbl_anlz::Anlz::read(&ext).unwrap();
                anlz.sections.extend(extended.sections.into_iter().filter(|s| s.tag.0 == *b"PCO2"));
                std::fs::remove_file(ext).unwrap();
            }
            let cue = anlz.sections.iter_mut().find(|s| s.tag.0 == *b"PCO2").unwrap();
            // PCP2: slot at 12, kind at 16, start at 20, end at 24.
            match invalid_field {
                "kind" => cue.payload[16] = 0,
                "hot cue" => cue.payload[12..16].copy_from_slice(&17_u32.to_be_bytes()),
                "loop end" => {
                    cue.payload[16] = 2;
                    cue.payload[24..28].copy_from_slice(&0_u32.to_be_bytes());
                }
                _ => unreachable!(),
            }
            std::fs::write(&bad, anlz.to_bytes()).unwrap();
            let parsed = rbl_anlz::Anlz::read(&bad).unwrap().cue_entries();
            assert!(!parsed.is_empty(), "invalid cue must be parseable");
            assert!(parsed.iter().any(|c| c.hot_cue > 16 || !matches!(c.kind, 1 | 2) || (c.kind == 2 && c.loop_time_ms <= c.time_ms)));
            let snapshot = || ids.iter().zip(&targets).map(|(id, target)| {
                let db = state.read_db(|db| {
                    let row = db.connection().query_row(
                        "SELECT BPM, AnalysisUpdated, rb_local_usn FROM djmdContent WHERE ID=?1", [id],
                        |r| Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<i64>>(2)?)),
                    )?;
                    let cues = db.connection().query_row(
                        "SELECT COUNT(*) FROM djmdCue WHERE ContentID=?1 AND rb_local_deleted=0", [id],
                        |r| r.get::<_, i64>(0),
                    )?;
                    Ok((row, cues))
                }).unwrap();
                (db, std::fs::read(target).unwrap(), std::fs::read(target.with_extension("EXT")).unwrap())
            }).collect::<Vec<_>>();
            let before = snapshot();
            let editor = crate::grid::GridEditor::at(state.backup_dir());
            let error = import(&state, &editor, &usb, true, false, false, false).unwrap_err().to_string();
            assert!(error.contains(&format!("USB {extension} for track {}", ids[1])), "{error}");
            assert!(error.contains("Invalid USB cue data"), "{error}");
            assert_eq!(snapshot(), before, "{invalid_field} in {extension} partially wrote cues or grid");
        }
    }
    #[test]
    fn many_changed_tracks_import_without_retaining_all_replacements() {
        let dir = tempfile::tempdir().unwrap();
        let (state, location, usb, tracks) = library_and_stick(dir.path());
        assert!(tracks >= 40);
        for index in 0..tracks {
            let id = rbl_db::fixture::track_id(index);
            let relative = state.write(|w| w.analysis_data_path_for(&id)).unwrap();
            state.write(|w| w.register_analysis(&id, &rbl_db::write::AnalysisRegistration {
                bpm_x100: 12000, key: None, analysis_data_path: &relative,
            })).unwrap();
            let target = rbl_anlz::resolve(&location.share_root, &relative).unwrap();
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            let mut dat = rbl_anlz::write::AnlzBuilder::new();
            dat.path("/original.mp3").waveform_preview(b"PWAV", &vec![0x55; 256 * 1024]).cue_lists(false);
            std::fs::write(&target, dat.finish()).unwrap();
            let mut ext = rbl_anlz::write::AnlzBuilder::new();
            ext.path("/original.mp3").cue_lists(true);
            std::fs::write(target.with_extension("EXT"), ext.finish()).unwrap();
        }
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        let first = import(&state, &editor, &usb, true, false, false, false).unwrap();
        assert_eq!(first.tracks, tracks);
        let again = import(&state, &editor, &usb, true, false, false, false).unwrap();
        assert_eq!((again.tracks, again.unchanged), (0, tracks));
        assert!(!std::fs::read_dir(state.backup_dir()).unwrap().any(|entry| {
            entry.unwrap().file_name().to_string_lossy().starts_with("usb-import-")
        }), "successful imports clean up disk staging");
    }
    #[test]
    fn imports_only_cues_and_grid_preserving_local_path_and_waveform() {
        let dir = tempfile::tempdir().unwrap();
        let location = rbl_db::fixture::build(dir.path(), rbl_db::fixture::Shape::default()).unwrap();
        let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
        let (library, _) = rbl_index::load(&db).unwrap();
        let state = AppState::with_backups(dir.path().join("backups"));
        state.set_library(library, false, db.schema().db_version, 0, location.clone());
        let id = rbl_db::fixture::track_id(0);
        let source_path: String = db.connection().query_row("SELECT FolderPath FROM djmdContent WHERE ID=?1", [&id], |r| r.get(0)).unwrap();
        drop(db);
        let relative = state.write(|w| w.analysis_data_path_for(&id)).unwrap();
        state.write(|w| w.register_analysis(&id, &rbl_db::write::AnalysisRegistration { bpm_x100: 12000, key: None, analysis_data_path: &relative })).unwrap();
        let target = rbl_anlz::resolve(&location.share_root, &relative).unwrap();
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        let mut original = rbl_anlz::write::AnlzBuilder::new();
        original.path("/original.mp3").waveform_preview(b"PWAV", &[1,2,3]).beat_grid(&[rbl_anlz::Beat { beat_number: 1, tempo_x100: 12000, time_ms: 0 }]).cue_lists(true);
        std::fs::write(&target, original.finish()).unwrap();
        let usb = dir.path().join("usb");
        let anlz = "PIONEER/USBANLZ/test";
        std::fs::create_dir_all(usb.join(anlz)).unwrap();
        let mut changed = rbl_anlz::write::AnlzBuilder::new();
        changed.path("/usb.mp3").beat_grid(&[rbl_anlz::Beat { beat_number: 1, tempo_x100: 12800, time_ms: 250 }]).cue_lists(true);
        std::fs::write(usb.join(anlz).join("ANLZ0000.DAT"), changed.finish()).unwrap();
        rbl_export::Manifest { generation: None, db_id: 0, baseline: None, version: 1, written: String::new(), playlists: vec![], loose: vec![], tracks: vec![rbl_export::manifest::ManifestTrack { analysis_hashes: std::collections::BTreeMap::new(), analysis_extensions: vec!["DAT".into()], audio_hash: 0,
            export_id: 1, library_id: id.parse().unwrap(), collection_rating: None, source: source_path, audio: "audio.mp3".into(), anlz_dir: anlz.into(), size: 0, modified: 0, analysis: 0, artwork: String::new(), conversion: String::new(), conversion_source_hash: 0, in_place: false, preserved: Some(false), copy_stamp: None,
        }] }.save(&usb).unwrap();
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        let report = import(&state, &editor, &usb, true, false, false, false).unwrap();
        assert_eq!(report.tracks, 1);
        let result = rbl_anlz::Anlz::read(&target).unwrap();
        assert_eq!(result.path().as_deref(), Some("/original.mp3"));
        assert_eq!(result.waveform(b"PWAV").unwrap().1, &[1,2,3]);
        assert_eq!(result.beat_grid().unwrap()[0].time_ms, 250);
        assert_eq!(result.beat_grid().unwrap()[0].tempo_x100, 12800);
        // The same stick again carries nothing new: no file, row or analysis
        // counter is touched, so nothing reloads and the next sync has nothing
        // to copy back (#134).
        let stamp = |state: &AppState| state.read_db(|db| Ok(db.connection().query_row(
            "SELECT AnalysisUpdated, rb_local_usn FROM djmdContent WHERE ID=?1", [&id],
            |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<i64>>(1)?)))?)).unwrap();
        let before = (stamp(&state), std::fs::read(&target).unwrap());
        let again = import(&state, &editor, &usb, true, false, false, false).unwrap();
        assert_eq!((again.tracks, again.unchanged, again.skipped), (0, 1, 0));
        assert_eq!(again.changed, Vec::<String>::new());
        assert_eq!((stamp(&state), std::fs::read(&target).unwrap()), before);
        editor.set_locked(&id, true).unwrap();
        assert_eq!(import(&state, &editor, &usb, true, false, false, false).unwrap().skipped, 1);
        editor.set_locked(&id, false).unwrap();
        // A USB database can still name an analysis file that has been
        // removed. Preserve the other USB bytes and the local library, then
        // make the same attempt twice: the missing track must not abort sync.
        let usb_dat = usb.join(anlz).join("ANLZ0000.DAT");
        std::fs::remove_file(&usb_dat).unwrap();
        let marker = usb.join("unrelated.bin");
        std::fs::write(&marker, b"keep this USB file").unwrap();
        let before = (stamp(&state), std::fs::read(&target).unwrap(), std::fs::read(&marker).unwrap());
        for _ in 0..2 {
            let missing = import(&state, &editor, &usb, true, false, false, false).unwrap();
            assert_eq!((missing.tracks, missing.skipped), (0, 1));
            assert_eq!(missing.warnings.len(), 1);
            assert!(missing.warnings[0].contains("analysis file is missing"));
            assert_eq!((stamp(&state), std::fs::read(&target).unwrap(), std::fs::read(&marker).unwrap()), before);
        }
        let mut manifest = rbl_export::Manifest::load(&usb).unwrap();
        let outside = dir.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("ANLZ0000.DAT"), std::fs::read(&target).unwrap()).unwrap();
        manifest.tracks[0].anlz_dir = "../outside".into();
        manifest.save(&usb).unwrap();
        assert!(import(&state, &editor, &usb, true, false, false, false).is_err(), "an analysis path outside the USB is rejected");
        assert_eq!((stamp(&state), std::fs::read(&target).unwrap(), std::fs::read(&marker).unwrap()), before, "failed import leaves library and unrelated USB bytes intact");
        manifest.tracks[0].anlz_dir.clear();
        manifest.save(&usb).unwrap();
        // Identity remains available for history even without cue analysis.
        assert_eq!(import(&state, &editor, &usb, true, false, false, false).unwrap().skipped, 1);
    }

    trait HasEntries { fn exists_with_entries(&self) -> bool; }
    impl HasEntries for std::path::PathBuf {
        fn exists_with_entries(&self) -> bool { std::fs::read_dir(self).is_ok_and(|mut entries| entries.next().is_some()) }
    }

    /// A cue as the master database holds it (`Kind` 0 memory, 1-3 A-C,
    /// 5-17 D-P), for the stick's analysis files.
    fn stick_cue(kind: u8, time_ms: u32, loop_end: Option<u32>, color_code: u8, comment: &str) -> rbl_anlz::cues::ExportCue {
        rbl_anlz::cues::ExportCue { kind, time_ms, loop_time_ms: loop_end, color_code, comment: comment.into(), ..Default::default() }
    }

    /// Writes a stick's `.DAT` and `.EXT` the way an export lays them out:
    /// memory cues and A-C in `PCOB`, D-P and the full lists in `PCO2`, over
    /// one fixed grid.
    fn write_stick(dir: &Path, cues: &[rbl_anlz::cues::ExportCue]) {
        let grid = [rbl_anlz::Beat { beat_number: 1, tempo_x100: 12800, time_ms: 250 }];
        let mut dat = rbl_anlz::write::AnlzBuilder::new();
        dat.path("/usb.mp3").beat_grid(&grid);
        for section in rbl_anlz::cues::sections(cues, false) { dat.copy_section(&section); }
        std::fs::write(dir.join("ANLZ0000.DAT"), dat.finish()).unwrap();
        let mut ext = rbl_anlz::write::AnlzBuilder::new();
        ext.path("/usb.mp3");
        for section in rbl_anlz::cues::sections(cues, true) { ext.copy_section(&section); }
        std::fs::write(dir.join("ANLZ0000.EXT"), ext.finish()).unwrap();
    }

    /// The "unchanged" check on a track with real cues: every mapping from a
    /// stick entry to a `djmdCue` row (slot E and later shifted by one, a
    /// cue's missing end, the colour index, an empty comment) has to agree,
    /// or every real track would be rewritten again on each import (#134);
    /// and a stick or library that differs only in its cues must still be
    /// written.
    #[test]
    fn unchanged_check_compares_real_cues_both_ways() {
        let dir = tempfile::tempdir().unwrap();
        let location = rbl_db::fixture::build(dir.path(), rbl_db::fixture::Shape::default()).unwrap();
        let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
        let (library, _) = rbl_index::load(&db).unwrap();
        let state = AppState::with_backups(dir.path().join("backups"));
        state.set_library(library, false, db.schema().db_version, 0, location.clone());
        let id = rbl_db::fixture::track_id(0);
        let source_path: String = db.connection().query_row("SELECT FolderPath FROM djmdContent WHERE ID=?1", [&id], |r| r.get(0)).unwrap();
        drop(db);
        let relative = state.write(|w| w.analysis_data_path_for(&id)).unwrap();
        state.write(|w| w.register_analysis(&id, &rbl_db::write::AnalysisRegistration { bpm_x100: 12800, key: None, analysis_data_path: &relative })).unwrap();
        let target = rbl_anlz::resolve(&location.share_root, &relative).unwrap();
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        let mut dat = rbl_anlz::write::AnlzBuilder::new();
        dat.path("/original.mp3").waveform_preview(b"PWAV", &[1, 2, 3]).beat_grid(&[rbl_anlz::Beat { beat_number: 1, tempo_x100: 12800, time_ms: 250 }]).cue_lists(false);
        std::fs::write(&target, dat.finish()).unwrap();
        let mut ext = rbl_anlz::write::AnlzBuilder::new();
        ext.path("/original.mp3").waveform_preview(b"PWV3", &[4, 5, 6]).cue_lists(true);
        std::fs::write(target.with_extension("EXT"), ext.finish()).unwrap();

        let usb = dir.path().join("usb");
        let anlz = "PIONEER/USBANLZ/test";
        std::fs::create_dir_all(usb.join(anlz)).unwrap();
        let mut cues = vec![
            stick_cue(0, 1000, None, 0, ""),               // a memory cue
            stick_cue(1, 2000, None, 22, "Drop"),          // hot cue A, coloured, with a comment
            stick_cue(6, 3000, None, 1, ""),               // hot cue E: Kind 6, slot 5
            stick_cue(0, 4000, Some(8000), 0, ""),         // a memory loop
        ];
        write_stick(&usb.join(anlz), &cues);
        rbl_export::Manifest { generation: None, db_id: 0, baseline: None, version: 1, written: String::new(), playlists: vec![], loose: vec![], tracks: vec![rbl_export::manifest::ManifestTrack { analysis_hashes: std::collections::BTreeMap::new(), analysis_extensions: vec!["DAT".into(), "EXT".into()], audio_hash: 0,
            export_id: 1, library_id: id.parse().unwrap(), collection_rating: None, source: source_path, audio: "audio.mp3".into(), anlz_dir: anlz.into(), size: 0, modified: 0, analysis: 0, artwork: String::new(), conversion: String::new(), conversion_source_hash: 0, in_place: false, preserved: Some(false), copy_stamp: None,
        }] }.save(&usb).unwrap();
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        let rows = |state: &AppState| state.read_db(|db| {
            let mut q = db.connection().prepare("SELECT InMsec, OutMsec, Kind, ColorTableIndex, Comment FROM djmdCue WHERE ContentID=?1 AND rb_local_deleted=0 ORDER BY InMsec")?;
            let rows = q.query_map([&id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?, r.get::<_, Option<String>>(4)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        }).unwrap();
        let snapshot = |state: &AppState| (
            state.read_db(|db| Ok(db.connection().query_row(
                "SELECT AnalysisUpdated, rb_local_usn FROM djmdContent WHERE ID=?1", [&id],
                |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<i64>>(1)?)))?)).unwrap(),
            std::fs::read(&target).unwrap(),
            std::fs::read(target.with_extension("EXT")).unwrap(),
            rows(state),
        );
        let import_cues = || import(&state, &editor, &usb, true, false, false, false).unwrap();
        // Imports once, then asserts the same stick is a no-op that touches
        // no file, row or counter.
        let import_then_unchanged = |why: &str| {
            let first = import_cues();
            assert_eq!((first.tracks, first.unchanged, first.skipped), (1, 0, 0), "{why}: the change is written");
            let before = snapshot(&state);
            let again = import_cues();
            assert_eq!((again.tracks, again.unchanged, again.skipped), (0, 1, 0), "{why}: the same stick again is unchanged");
            assert_eq!(again.changed, Vec::<String>::new());
            assert_eq!(snapshot(&state), before, "{why}: nothing is touched");
        };

        // (a) and (b): the first import writes the cues, the second is a no-op.
        import_then_unchanged("first import");
        assert_eq!(rows(&state), vec![
            (1000, None, 0, 0, Some(String::new())),
            (2000, None, 1, 22, Some("Drop".into())),
            (3000, None, 6, 1, Some(String::new())),
            (4000, Some(8000), 0, 0, Some(String::new())),
        ]);
        let written = rbl_anlz::Anlz::read(&target).unwrap();
        assert_eq!(written.waveform(b"PWAV").unwrap().1, &[1, 2, 3]);

        // (c): one cue's time, colour or comment changes on the stick, the
        // grid does not; each is written, and then settles.
        cues[2].time_ms = 3500;
        write_stick(&usb.join(anlz), &cues);
        import_then_unchanged("hot cue E moved");
        cues[1].color_code = 46;
        write_stick(&usb.join(anlz), &cues);
        import_then_unchanged("hot cue A recoloured");
        cues[1].comment = "Break".into();
        write_stick(&usb.join(anlz), &cues);
        import_then_unchanged("hot cue A renamed");
        // A memory cue's colour row is stored one down in `Color`, as
        // rekordbox reads it back (#617): row 3 is Orange, 2.
        let memory_colour = |state: &AppState| state.read_db(|db| Ok(db.connection().query_row(
            "SELECT Color FROM djmdCue WHERE ContentID=?1 AND rb_local_deleted=0 AND InMsec=1000", [&id], |r| r.get::<_, i64>(0))?)).unwrap();
        assert_eq!(memory_colour(&state), 255, "no colour row, no colour");
        cues[0].color_id = 3;
        write_stick(&usb.join(anlz), &cues);
        import_then_unchanged("memory cue colour row changed");
        assert_eq!(memory_colour(&state), 2, "colour row 3 is Orange");
        // The library's colour alone differing is a change too: the stick's
        // is written back.
        let memory: String = state.read_db(|db| Ok(db.connection().query_row(
            "SELECT ID FROM djmdCue WHERE ContentID=?1 AND rb_local_deleted=0 AND InMsec=1000", [&id], |r| r.get(0))?)).unwrap();
        state.write(|w| w.set_cue_colour(&memory, Some(6))).unwrap();
        import_then_unchanged("memory cue recoloured in the library");
        assert_eq!(memory_colour(&state), 2);
        assert!(rows(&state).contains(&(2000, None, 1, 46, Some("Break".into()))));
        assert!(rows(&state).contains(&(3500, None, 6, 1, Some(String::new()))));

        // A row rekordbox wrote keeps a cue's end as -1 and may leave its
        // comment NULL: that is the same cue, not a change.
        let writable = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadWrite).unwrap();
        assert_eq!(writable.connection().execute("UPDATE djmdCue SET OutMsec=-1 WHERE ContentID=?1 AND rb_local_deleted=0 AND OutMsec IS NULL", [&id]).unwrap(), 3);
        assert_eq!(writable.connection().execute("UPDATE djmdCue SET Comment=NULL WHERE ContentID=?1 AND rb_local_deleted=0 AND Comment=''", [&id]).unwrap(), 3);
        drop(writable);
        let again = import_cues();
        assert_eq!((again.tracks, again.unchanged), (0, 1), "rekordbox's -1 end and NULL comment match the stick");

        // (d): only the library's cue row changes, the analysis files are
        // identical; the stick's cue is written back.
        let memory: String = state.read_db(|db| Ok(db.connection().query_row(
            "SELECT ID FROM djmdCue WHERE ContentID=?1 AND rb_local_deleted=0 AND InMsec=1000", [&id], |r| r.get(0))?)).unwrap();
        state.write(|w| w.move_cue(&memory, 1200)).unwrap();
        let files = (std::fs::read(&target).unwrap(), std::fs::read(target.with_extension("EXT")).unwrap());
        import_then_unchanged("library cue moved");
        assert!(rows(&state).contains(&(1000, None, 0, 0, Some(String::new()))));
        assert_eq!((std::fs::read(&target).unwrap(), std::fs::read(target.with_extension("EXT")).unwrap()), files);

        // (e): a stick track whose bar 1 rekordbox moved (Set 1st Bar, in the
        // EXT's `PQT2`) brings it in; the same stick again is unchanged.
        let stick_ext = usb.join(anlz).join("ANLZ0000.EXT");
        let moved = rbl_anlz::Anlz::read(&stick_ext).unwrap().with_first_bar(3).unwrap();
        std::fs::write(&stick_ext, moved).unwrap();
        import_then_unchanged("bar 1 moved on the stick");
        assert_eq!(rbl_anlz::Anlz::read(&target.with_extension("EXT")).unwrap().first_bar(), 3);
        // A stick EXT without `PQT2` says nothing about bar 1: the library's stays.
        write_stick(&usb.join(anlz), &cues);
        let again = import_cues();
        assert_eq!((again.tracks, again.unchanged), (0, 1));
        assert_eq!(rbl_anlz::Anlz::read(&target.with_extension("EXT")).unwrap().first_bar(), 3);
    }

    /// A stick rekordbox wrote to an HFS+ drive (`.PIONEER`, `OneLibrary`
    /// identity only) still names tracks the library no longer has: one
    /// whose id is gone, one removed (`rb_local_deleted`). Both used to fail
    /// the whole import (#138); now they are skipped and the rest comes in.
    #[test]
    fn tracks_the_library_no_longer_has_are_skipped_not_fatal() {
        let dir = tempfile::tempdir().unwrap();
        let location = rbl_db::fixture::build(dir.path(), rbl_db::fixture::Shape::default()).unwrap();
        let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
        let (library, _) = rbl_index::load(&db).unwrap();
        let db_id = rbl_db::export_info::db_id(db.connection()).unwrap();
        let state = AppState::with_backups(dir.path().join("backups"));
        state.set_library(library, false, db.schema().db_version, 0, location.clone());
        drop(db);
        let live = rbl_db::fixture::track_id(0);
        let removed = rbl_db::fixture::track_id(1);
        let relative = state.write(|w| w.analysis_data_path_for(&live)).unwrap();
        state.write(|w| w.register_analysis(&live, &rbl_db::write::AnalysisRegistration { bpm_x100: 12800, key: None, analysis_data_path: &relative })).unwrap();
        let target = rbl_anlz::resolve(&location.share_root, &relative).unwrap();
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        let mut original = rbl_anlz::write::AnlzBuilder::new();
        original.path("/original.mp3").beat_grid(&[rbl_anlz::Beat { beat_number: 1, tempo_x100: 12800, time_ms: 250 }]).cue_lists(true);
        std::fs::write(&target, original.finish()).unwrap();
        let writable = rbl_db::Library::open(location, rbl_db::OpenMode::ReadWrite).unwrap();
        assert_eq!(writable.connection().execute("UPDATE djmdContent SET rb_local_deleted=1 WHERE ID=?1", [&removed]).unwrap(), 1);
        drop(writable);

        let usb = dir.path().join("usb");
        let one = usb.join(".PIONEER/rekordbox/exportLibrary.db");
        std::fs::create_dir_all(one.parent().unwrap()).unwrap();
        let mut builder = rbl_onelibrary::build::Builder::create(&one).unwrap();
        // Stick id 1 is in the library; 2 never was (or was deleted for
        // good); 3 is in it but removed.
        for (content_id, master) in [(1, live.as_str()), (2, "99999"), (3, removed.as_str())] {
            let analysis = format!("/.PIONEER/USBANLZ/P000/{content_id:08X}/ANLZ0000.DAT");
            std::fs::create_dir_all(usb.join(analysis.trim_start_matches('/')).parent().unwrap()).unwrap();
            write_stick(usb.join(analysis.trim_start_matches('/')).parent().unwrap(), &[stick_cue(1, 2000, None, 22, "")]);
            builder.add_track(&rbl_onelibrary::build::Track {
                content_id, master_db_id: i64::try_from(db_id).unwrap(), master_content_id: master.parse().unwrap(),
                title: format!("Track {content_id}"), path: format!("/Contents/{content_id}.mp3"), analysis_path: analysis,
                ..Default::default()
            }).unwrap();
        }
        builder.add_history(1, "Only ours", 0, 1, false).unwrap();
        builder.add_history_track(1, 1, 1).unwrap();
        builder.add_history(2, "With a gone track", 0, 2, false).unwrap();
        for (seq, content) in [1, 2, 3].into_iter().enumerate() {
            builder.add_history_track(2, content, i64::try_from(seq + 1).unwrap()).unwrap();
        }
        builder.finish("Playlist 1 HFS+", "2026-10-09", 0).unwrap();

        let editor = crate::grid::GridEditor::at(state.backup_dir());
        let cues = import(&state, &editor, &usb, true, false, false, false).unwrap();
        assert_eq!((cues.tracks, cues.skipped), (1, 2), "the live track's cues come in; the other two are skipped");
        let local_before = std::fs::read(&target).unwrap();
        let usb_db_before = std::fs::read(&one).unwrap();
        std::fs::remove_file(usb.join(".PIONEER/USBANLZ/P000/00000001/ANLZ0000.DAT")).unwrap();
        let missing = import(&state, &editor, &usb, true, false, false, false).unwrap();
        assert_eq!((missing.tracks, missing.skipped), (0, 3));
        assert_eq!(missing.warnings.len(), 1);
        assert!(missing.warnings[0].contains("analysis file is missing"));
        assert_eq!(std::fs::read(&target).unwrap(), local_before);
        assert_eq!(std::fs::read(&one).unwrap(), usb_db_before);
        let history = import(&state, &editor, &usb, false, true, false, false).unwrap();
        assert_eq!(history.histories, 1, "the session of library tracks comes in");
        assert_eq!(history.skipped, 2);
        assert_eq!(history.warnings, vec!["History 'With a gone track' contains tracks that could not be matched to this library; it was left on the USB.".to_owned()]);
        let imported: Vec<String> = state.read_db(|db| {
            let mut q = db.connection().prepare("SELECT s.ContentID FROM djmdSongHistory s JOIN djmdHistory h ON h.ID=s.HistoryID WHERE h.Name LIKE 'Only ours (USB %' AND s.rb_local_deleted=0")?;
            let rows = q.query_map([], |r| r.get(0))?.collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        }).unwrap();
        assert_eq!(imported, vec![live]);
    }

    /// #1421: rekordbox exports a track's nonzero `MasterSongID` as the
    /// stick's `masterContentId` (`RowDataTrack::getMasterContentID`), so a
    /// track merged or imported from an older library comes back under that
    /// short id rather than its `ID`. It is found by the `MasterSongID`; an
    /// `ID` match still wins over another row's `MasterSongID`, and a song
    /// id two rows share names neither.
    #[test]
    fn tracks_named_by_their_master_song_id_import_their_cues_and_history() {
        let dir = tempfile::tempdir().unwrap();
        let location = rbl_db::fixture::build(dir.path(), rbl_db::fixture::Shape::default()).unwrap();
        let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
        let (library, _) = rbl_index::load(&db).unwrap();
        let db_id = rbl_db::export_info::db_id(db.connection()).unwrap();
        let state = AppState::with_backups(dir.path().join("backups"));
        state.set_library(library, false, db.schema().db_version, 0, location.clone());
        drop(db);
        let song = rbl_db::fixture::track_id(0);
        let by_id = rbl_db::fixture::track_id(1);
        let collides = rbl_db::fixture::track_id(2);
        let shared = [rbl_db::fixture::track_id(3), rbl_db::fixture::track_id(4)];
        for id in [&song, &by_id, &collides, &shared[0], &shared[1]] {
            let relative = state.write(|w| w.analysis_data_path_for(id)).unwrap();
            state.write(|w| w.register_analysis(id, &rbl_db::write::AnalysisRegistration { bpm_x100: 12800, key: None, analysis_data_path: &relative })).unwrap();
            let target = rbl_anlz::resolve(&location.share_root, &relative).unwrap();
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            let mut original = rbl_anlz::write::AnlzBuilder::new();
            original.path("/original.mp3").beat_grid(&[rbl_anlz::Beat { beat_number: 1, tempo_x100: 12800, time_ms: 250 }]).cue_lists(true);
            std::fs::write(&target, original.finish()).unwrap();
        }
        let writable = rbl_db::Library::open(location, rbl_db::OpenMode::ReadWrite).unwrap();
        for (id, owner, master_song) in [
            (&song, db_id.to_string(), "970".to_owned()),
            // Another row's song id is track 1's own ID.
            (&collides, db_id.to_string(), by_id.clone()),
            (&shared[0], db_id.to_string(), "975".to_owned()),
            (&shared[1], String::new(), "975".to_owned()),
        ] {
            assert_eq!(writable.connection().execute("UPDATE djmdContent SET MasterDBID=?1, MasterSongID=?2 WHERE ID=?3", [&owner, &master_song, id]).unwrap(), 1);
        }
        drop(writable);

        let usb = dir.path().join("usb");
        let one = usb.join(".PIONEER/rekordbox/exportLibrary.db");
        std::fs::create_dir_all(one.parent().unwrap()).unwrap();
        let mut builder = rbl_onelibrary::build::Builder::create(&one).unwrap();
        for (content_id, master, at) in [(1, "970", 2000), (2, by_id.as_str(), 3000), (3, "975", 4000)] {
            let analysis = format!("/.PIONEER/USBANLZ/P000/{content_id:08X}/ANLZ0000.DAT");
            let parent = usb.join(analysis.trim_start_matches('/')).parent().unwrap().to_path_buf();
            std::fs::create_dir_all(&parent).unwrap();
            write_stick(&parent, &[stick_cue(1, at, None, 22, "")]);
            builder.add_track(&rbl_onelibrary::build::Track {
                content_id, master_db_id: i64::try_from(db_id).unwrap(), master_content_id: master.parse().unwrap(),
                title: format!("Track {content_id}"), path: format!("/Contents/{content_id}.mp3"), analysis_path: analysis,
                ..Default::default()
            }).unwrap();
        }
        builder.add_history(1, "Song ids", 0, 1, false).unwrap();
        builder.add_history_track(1, 1, 1).unwrap();
        builder.add_history_track(1, 2, 2).unwrap();
        builder.finish("Playlist 1 HFS+", "2026-12-25", 0).unwrap();

        let editor = crate::grid::GridEditor::at(state.backup_dir());
        let cues = import(&state, &editor, &usb, true, false, false, false).unwrap();
        assert_eq!((cues.tracks, cues.skipped), (2, 1), "song id 970 and ID {by_id} come in; the shared song id 975 is skipped: {:?}", cues.warnings);
        let hot_cues = |id: &str| state.read_db(|db| {
            let mut q = db.connection().prepare("SELECT InMsec FROM djmdCue WHERE ContentID=?1 AND rb_local_deleted=0 AND Kind=1")?;
            let rows = q.query_map([id], |r| r.get::<_, i64>(0))?.collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        }).unwrap();
        assert_eq!(hot_cues(&song), vec![2000], "found by its MasterSongID");
        assert_eq!(hot_cues(&by_id), vec![3000], "the ID match wins");
        assert!(hot_cues(&collides).is_empty(), "the row whose MasterSongID collides is left alone");
        assert!(hot_cues(&shared[0]).is_empty() && hot_cues(&shared[1]).is_empty(), "an ambiguous song id names neither row");

        let history = import(&state, &editor, &usb, false, true, false, false).unwrap();
        assert_eq!((history.histories, history.skipped), (2, 0), "both plays come in: {:?}", history.warnings);
        let imported: Vec<String> = state.read_db(|db| {
            let mut q = db.connection().prepare("SELECT s.ContentID FROM djmdSongHistory s JOIN djmdHistory h ON h.ID=s.HistoryID WHERE h.Name LIKE 'Song ids (USB %' AND s.rb_local_deleted=0 ORDER BY s.TrackNo")?;
            let rows = q.query_map([], |r| r.get(0))?.collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        }).unwrap();
        assert_eq!(imported, vec![song, by_id]);
    }

    /// Two stick rows can name one library track (rekordbox writes the
    /// collection ids back into a row it imported, and an export keeps a
    /// device-only row beside the library's own). Each carries its own
    /// analysis, so the cues that land in the library must not depend on
    /// which row the importer happens to visit last.
    struct DuplicateRows { _dir: tempfile::TempDir, state: AppState, usb: PathBuf, id: String }

    impl DuplicateRows {
        /// Stick rows 1 and 2 both name library track 0. `analysis` gives
        /// each row's analysis directory and `cues_at` the memory cue its
        /// files carry (an empty directory means the row has no analysis
        /// path); `owned` is the export id the manifest records and the
        /// library track (by fixture index) it says that row is.
        fn new(analysis: [&str; 2], cues_at: [u32; 2], owned: Option<(u32, usize)>) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let location = rbl_db::fixture::build(dir.path(), rbl_db::fixture::Shape::default()).unwrap();
            let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
            let (library, _) = rbl_index::load(&db).unwrap();
            let db_id = rbl_db::export_info::db_id(db.connection()).unwrap();
            let id = rbl_db::fixture::track_id(0);
            let manifest_id = rbl_db::fixture::track_id(owned.map_or(0, |(_, library)| library));
            let source: String = db.connection().query_row("SELECT FolderPath FROM djmdContent WHERE ID=?1", [&manifest_id], |r| r.get(0)).unwrap();
            let state = AppState::with_backups(dir.path().join("backups"));
            state.set_library(library, false, db.schema().db_version, 0, location.clone());
            drop(db);
            let relative = state.write(|w| w.analysis_data_path_for(&id)).unwrap();
            state.write(|w| w.register_analysis(&id, &rbl_db::write::AnalysisRegistration { bpm_x100: 12800, key: None, analysis_data_path: &relative })).unwrap();
            let target = rbl_anlz::resolve(&location.share_root, &relative).unwrap();
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            let mut original = rbl_anlz::write::AnlzBuilder::new();
            original.path("/original.mp3").beat_grid(&[rbl_anlz::Beat { beat_number: 1, tempo_x100: 12800, time_ms: 250 }]).cue_lists(true);
            std::fs::write(&target, original.finish()).unwrap();

            let usb = dir.path().join("usb");
            let one = usb.join(".PIONEER/rekordbox/exportLibrary.db");
            std::fs::create_dir_all(one.parent().unwrap()).unwrap();
            let mut builder = rbl_onelibrary::build::Builder::create(&one).unwrap();
            for (index, row) in [1_i64, 2].into_iter().enumerate() {
                let folder = format!("/.PIONEER/USBANLZ/{}", analysis[index]);
                let analysis_path = if analysis[index].is_empty() { String::new() } else { format!("{folder}/ANLZ0000.DAT") };
                if !analysis[index].is_empty() && !analysis[index].starts_with("missing") {
                    let files = usb.join(folder.trim_start_matches('/'));
                    std::fs::create_dir_all(&files).unwrap();
                    write_stick(&files, &[stick_cue(0, cues_at[index], None, 0, "")]);
                }
                builder.add_track(&rbl_onelibrary::build::Track {
                    content_id: row, master_db_id: i64::try_from(db_id).unwrap(), master_content_id: id.parse().unwrap(),
                    title: format!("Row {row}"), path: format!("/Contents/{row}.mp3"), analysis_path,
                    ..Default::default()
                }).unwrap();
            }
            builder.finish("Playlist 1 HFS+", "2026-10-09", 0).unwrap();
            if let Some((export_id, library)) = owned {
                rbl_export::Manifest { generation: None, db_id: 0, baseline: None, version: 1, written: String::new(), playlists: vec![], loose: vec![], tracks: vec![rbl_export::manifest::ManifestTrack {
                    analysis_hashes: std::collections::BTreeMap::new(), analysis_extensions: vec!["DAT".into(), "EXT".into()], audio_hash: 0,
                    export_id, library_id: rbl_db::fixture::track_id(library).parse().unwrap(), collection_rating: None, source, audio: "audio.mp3".into(), anlz_dir: String::new(), size: 0, modified: 0, analysis: 0,
                    artwork: String::new(), conversion: String::new(), conversion_source_hash: 0, in_place: false, preserved: Some(false), copy_stamp: None,
                }] }.save(&usb).unwrap();
            }
            Self { _dir: dir, state, usb, id }
        }

        fn import(&self) -> ImportReport {
            let editor = crate::grid::GridEditor::at(self.state.backup_dir());
            import(&self.state, &editor, &self.usb, true, false, false, false).unwrap()
        }

        fn memory_cues(&self) -> Vec<i64> {
            self.state.read_db(|db| {
                let mut q = db.connection().prepare("SELECT InMsec FROM djmdCue WHERE ContentID=?1 AND rb_local_deleted=0 ORDER BY InMsec")?;
                let rows = q.query_map([&self.id], |r| r.get(0))?.collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            }).unwrap()
        }
    }

    #[test]
    fn duplicate_rows_import_the_cues_of_the_row_the_manifest_owns() {
        // Whichever order the rows are visited in, the owned row wins, and
        // the other stays on the stick. Fresh state each time, so the
        // map's random seed differs.
        for owned in [1, 2] {
            for _ in 0..8 {
                let rows = DuplicateRows::new(["P000/00000001", "P000/00000002"], [1111, 2222], Some((owned, 0)));
                let first = rows.import();
                assert_eq!((first.tracks, first.skipped), (1, 1), "one library track is written once; the other row is set aside");
                assert_eq!(rows.memory_cues(), vec![if owned == 1 { 1111 } else { 2222 }]);
                assert!(first.warnings.iter().any(|w| w.contains("more than one USB track")), "{:?}", first.warnings);
                let again = rows.import();
                assert_eq!((again.tracks, again.unchanged), (0, 1), "a repeat import settles");
                assert_eq!(rows.memory_cues(), vec![if owned == 1 { 1111 } else { 2222 }]);
            }
        }
    }

    #[test]
    fn duplicate_rows_nobody_owns_with_different_analysis_are_left_unimported() {
        for _ in 0..8 {
            let rows = DuplicateRows::new(["P000/00000001", "P000/00000002"], [1111, 2222], None);
            let first = rows.import();
            assert_eq!((first.tracks, first.skipped), (0, 2), "{:?}", first.warnings);
            assert!(first.warnings.iter().any(|w| w.contains("more than one USB track")), "{:?}", first.warnings);
            assert_eq!(rows.memory_cues(), Vec::<i64>::new(), "no guess about which row's cues are right");
        }
    }

    #[test]
    fn duplicate_rows_sharing_one_analysis_import_once() {
        for _ in 0..8 {
            let rows = DuplicateRows::new(["P000/00000001", "P000/00000001"], [3333, 3333], None);
            let first = rows.import();
            assert_eq!(first.tracks, 1, "{:?}", first.warnings);
            assert_eq!(rows.memory_cues(), vec![3333]);
            let again = rows.import();
            assert_eq!((again.tracks, again.unchanged), (0, 1));
        }
    }

    fn duplicate_warnings(report: &ImportReport) -> Vec<&String> {
        report.warnings.iter().filter(|w| w.contains("more than one USB track")).collect()
    }

    fn cue_rows(rows: &DuplicateRows) -> i64 {
        rows.state.read_db(|db| Ok(db.connection().query_row("SELECT COUNT(*) FROM djmdCue WHERE rb_local_deleted=0", [], |r| r.get(0))?)).unwrap()
    }

    /// The manifest says export id 1 is library track B, but stick row 1
    /// still names A (rewritten or foreign), as does row 2. Export-id
    /// presence is no claim on A.
    #[test]
    fn duplicate_rows_a_manifest_naming_another_track_gives_no_ownership() {
        for _ in 0..8 {
            let rows = DuplicateRows::new(["P000/00000001", "P000/00000002"], [1111, 2222], Some((1, 1)));
            let first = rows.import();
            assert_eq!((first.tracks, first.skipped), (0, 2), "{:?}", first.warnings);
            let warnings = duplicate_warnings(&first);
            assert_eq!(warnings.len(), 1, "{:?}", first.warnings);
            assert!(warnings[0].contains("nothing says which is yours"), "{warnings:?}");
            assert_eq!(rows.memory_cues(), Vec::<i64>::new(), "the stale row's cues are not A's");
            assert_eq!(cue_rows(&rows), 0, "and nothing landed on B either");
            let again = rows.import();
            assert_eq!((again.tracks, again.skipped, again.unchanged), (0, 2, 0));
            assert_eq!(cue_rows(&rows), 0);
        }
    }

    #[test]
    fn duplicate_rows_a_stale_manifest_row_sharing_analysis_imports_once_quietly() {
        for _ in 0..8 {
            let rows = DuplicateRows::new(["P000/00000001", "P000/00000001"], [3333, 3333], Some((1, 1)));
            let first = rows.import();
            assert_eq!((first.tracks, first.skipped), (1, 1), "{:?}", first.warnings);
            assert!(duplicate_warnings(&first).is_empty(), "{:?}", first.warnings);
            assert_eq!(rows.memory_cues(), vec![3333]);
            assert_eq!(cue_rows(&rows), 1);
            let again = rows.import();
            assert_eq!((again.tracks, again.unchanged), (0, 1));
        }
    }

    #[test]
    fn duplicate_rows_without_a_usable_analysis_path_are_never_assumed_equal() {
        // Empty paths say nothing about each other, and paths are compared
        // exactly as written: a trailing-slash spelling is not the same path.
        for analysis in [["", ""], ["", "P000/00000002"], ["P000/00000001", "P000/00000001/"]] {
            let rows = DuplicateRows::new(analysis, [1111, 2222], None);
            let first = rows.import();
            assert_eq!((first.tracks, first.skipped), (0, 2), "{analysis:?} {:?}", first.warnings);
            assert_eq!(duplicate_warnings(&first).len(), 1, "{analysis:?} {:?}", first.warnings);
            assert_eq!(cue_rows(&rows), 0);
        }
        // One shared path whose file is absent is still one file: one row
        // stands, the missing analysis is reported once, nothing is written.
        let rows = DuplicateRows::new(["missing/1", "missing/1"], [1111, 2222], None);
        let first = rows.import();
        assert_eq!(first.tracks, 0, "{:?}", first.warnings);
        assert!(duplicate_warnings(&first).is_empty(), "{:?}", first.warnings);
        assert_eq!(first.warnings.iter().filter(|w| w.contains("analysis file is missing")).count(), 1, "{:?}", first.warnings);
        assert_eq!(cue_rows(&rows), 0);
    }

    fn history_import_fixture(dir: &Path) -> (AppState, std::path::PathBuf) {
        let location = rbl_db::fixture::build(dir, rbl_db::fixture::Shape {
            tracks: 3, playlists: 0, tracks_per_playlist: 0, history_sessions: 0,
            ..Default::default()
        }).unwrap();
        let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
        let (library, _) = rbl_index::load(&db).unwrap();
        let state = AppState::with_backups(dir.join("backups"));
        state.set_library(library, false, db.schema().db_version, 0, location);
        drop(db);
        (state, dir.join("usb"))
    }

    fn write_history_sessions(state: &AppState, usb: &Path, sessions: &[(i64, &str, &[i64])]) -> std::path::PathBuf {
        let db_id = state.read_db(|db| rbl_db::export_info::db_id(db.connection())).unwrap();
        let one = usb.join("PIONEER/rekordbox/exportLibrary.db");
        std::fs::create_dir_all(one.parent().unwrap()).unwrap();
        if one.exists() { std::fs::remove_file(&one).unwrap(); }
        let mut builder = rbl_onelibrary::build::Builder::create(&one).unwrap();
        for index in 0..4 {
            builder.add_track(&rbl_onelibrary::build::Track {
                content_id: i64::try_from(index + 1).unwrap(),
                master_db_id: i64::try_from(db_id).unwrap(),
                master_content_id: if index < 3 { rbl_db::fixture::track_id(index).parse().unwrap() } else { 99999 },
                title: format!("Track {index}"), path: format!("/Contents/{index}.mp3"),
                ..Default::default()
            }).unwrap();
        }
        builder.add_history(10000, "Folder", 0, 0, true).unwrap();
        for &(id, name, tracks) in sessions {
            builder.add_history(id, name, 0, id, false).unwrap();
            for (sequence, &content) in tracks.iter().enumerate() {
                builder.add_history_track(id, content, i64::try_from(sequence + 1).unwrap()).unwrap();
            }
        }
        builder.finish("Disposable history writer fixture", "2026-11-25", 0).unwrap();
        one
    }

    fn imported_history_rows(state: &AppState, name: &str) -> Vec<(String, String, i64, String, i64)> {
        state.read_db(|db| {
            let mut q = db.connection().prepare(
                "SELECT h.UUID, s.ContentID, s.TrackNo, s.UUID, s.rb_local_usn
                 FROM djmdSongHistory s JOIN djmdHistory h ON h.ID=s.HistoryID
                 WHERE h.Name LIKE ?1 AND s.rb_local_deleted=0
                 ORDER BY h.Name, s.TrackNo")?;
            let values = q.query_map([format!("{name} (USB %")], |r| Ok((r.get::<_,String>(0)?, r.get::<_,String>(1)?,
                r.get::<_,i64>(2)?, r.get::<_,String>(3)?, r.get::<_,i64>(4)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(values)
        }).unwrap()
    }

    #[test]
    fn history_import_counts_new_plays_after_saving_settings_on_a_blank_usb() {
        let dir = tempfile::tempdir().unwrap();
        let (state, usb) = history_import_fixture(dir.path());
        std::fs::create_dir(&usb).unwrap();
        rbl_devices::settings::edit(&usb, |current| -> Result<_, rbl_devices::settings::SettingsError> {
            let mut next = current.clone();
            let mut settings = next.dev.take().unwrap_or_default();
            settings.key_display = rbl_devices::settings::KeyDisplay::Alphanumeric;
            next.dev = Some(settings);
            Ok(next)
        }).unwrap();
        let settings = usb.join("PIONEER/DEVSETTING.DAT");
        let settings_bytes = std::fs::read(&settings).unwrap();
        assert!(!usb.join("PIONEER/rekordbox/exportLibrary.db").exists());

        let db_id = state.read_db(|db| rbl_db::export_info::db_id(db.connection())).unwrap();
        let content = rbl_db::fixture::track_id(0);
        let source = dir.path().join("Song.mp3");
        std::fs::write(&source, b"test track").unwrap();
        let track = rbl_export::SourceTrack {
            id: content.parse().unwrap(), source_path: source, title: "Song".into(),
            ..Default::default()
        };
        let sync = rbl_export::SyncSource { db_id, ..Default::default() };
        let options = rbl_export::ExportOptions { sync: Some(&sync), ..Default::default() };
        let exported = rbl_export::export_with_options(&usb, &[track], &[], &[], &options, &mut |_| {}).unwrap();
        assert!(exported.verified);
        assert_eq!(exported.tracks, 1);
        assert_eq!(std::fs::read(&settings).unwrap(), settings_bytes);

        let one = usb.join("PIONEER/rekordbox/exportLibrary.db");
        {
            let connection = rbl_onelibrary::playlists::open_read_write(&one).unwrap();
            connection.execute("INSERT INTO history VALUES (7, 1, 'New Play', 0, NULL)", []).unwrap();
            assert_eq!(connection.execute("INSERT INTO history_content SELECT 7, content_id, 1 FROM content", []).unwrap(), 1);
        }
        let play_count = || state.read_db(|db| {
            Ok(db.connection().query_row(
                "SELECT COALESCE(DJPlayCount, 0) FROM djmdContent WHERE ID=?1", [&content], |row| row.get::<_, i64>(0),
            )?)
        }).unwrap();
        let initial = play_count();
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        let run = || import(&state, &editor, &usb, false, true, false, false).unwrap();
        let first = run();
        assert_eq!((first.histories, first.uncounted_history_plays), (1, 0));
        assert_eq!(play_count(), initial + 1);
        assert_eq!(run().histories, 0);
        assert_eq!(play_count(), initial + 1);
    }

    /// #581: a USB with neither verified history tracking nor a persistent
    /// volume identity cannot tell a replayed or renamed session from a new
    /// one. Its plays go to Histories, DJ Play Count stays unchanged, and the
    /// report says how many plays that was.
    #[test]
    fn unverified_history_import_reports_plays_left_out_of_play_counts() {
        let dir = tempfile::tempdir().unwrap();
        let (state, usb) = history_import_fixture(dir.path());
        write_history_sessions(&state, &usb, &[(1, "Stock set", &[1, 2, 1]), (2, "Second set", &[2])]);
        let play_counts = || state.read_db(|db| {
            let mut rows = db.connection().prepare("SELECT DJPlayCount FROM djmdContent ORDER BY ID")?;
            let counts = rows.query_map([], |row| row.get::<_, Option<i64>>(0))?.collect::<Result<Vec<_>, _>>()?;
            Ok(counts)
        }).unwrap();
        let initial_counts = play_counts();
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        let run = || import_with_volume_probe(&state, &editor, &usb, false, true, false, false,
            |_| None).unwrap();

        let report = run();
        assert_eq!((report.histories, report.uncounted_history_plays, report.skipped), (4, 4, 0));
        assert_eq!(imported_history_rows(&state, "Stock set").len(), 3);
        assert_eq!(play_counts(), initial_counts);
        let wire = serde_json::to_value(&report).unwrap();
        assert_eq!(wire["uncountedHistoryPlays"], 4);

        let repeat = run();
        assert_eq!((repeat.histories, repeat.uncounted_history_plays), (0, 0));
        assert!(serde_json::to_value(&repeat).unwrap().get("uncountedHistoryPlays").is_none());
        assert_eq!(play_counts(), initial_counts);
    }

    fn stock_run<'a>(state: &'a AppState, usb: &'a Path) -> impl Fn() -> ImportReport + 'a {
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        move || import_with_volume_probe(state, &editor, usb, false, true, false, false,
            |_| Some("stock fixture volume".to_owned())).unwrap()
    }

    fn collection_play_counts(state: &AppState) -> Vec<i64> {
        state.read_db(|db| {
            let mut rows = db.connection().prepare("SELECT COALESCE(DJPlayCount, 0) FROM djmdContent ORDER BY ID")?;
            let counts = rows.query_map([], |row| row.get::<_, i64>(0))?.collect::<Result<Vec<_>, _>>()?;
            Ok(counts)
        }).unwrap()
    }

    fn history_play_total(state: &AppState) -> i64 {
        state.read_db(|db| Ok(db.connection().query_row(
            "SELECT COUNT(*) FROM djmdSongHistory WHERE rb_local_deleted=0", [], |row| row.get(0),
        )?)).unwrap()
    }

    /// #581: a stock or older export has no sealed epoch, but a persistent
    /// volume identity still lets Import count each play once. The name is
    /// outside the lineage; an unchanged or renamed repeat adds no history
    /// and no counts, and a reused history number with different rows is left
    /// on the USB instead of being counted over the old session.
    #[test]
    fn stock_history_import_counts_once_across_a_repeat_a_rename_and_a_reused_number() {
        let dir = tempfile::tempdir().unwrap();
        let (state, usb) = history_import_fixture(dir.path());
        assert!(rbl_export::Manifest::load(&usb).is_none_or(|manifest| manifest.generation.is_none()));
        let one = write_history_sessions(&state, &usb, &[(7, "Stock set", &[1, 2, 1])]);
        let original = std::fs::read(&one).unwrap();
        let run = stock_run(&state, &usb);
        let initial = collection_play_counts(&state);
        let bumped = |plays: [i64; 3]| initial.iter().zip(plays).map(|(count, plus)| count + plus).collect::<Vec<_>>();

        let first = run();
        assert_eq!((first.histories, first.uncounted_history_plays, first.skipped), (3, 0, 0));
        assert_eq!(collection_play_counts(&state), bumped([2, 1, 0]));
        let imported = imported_history_rows(&state, "Stock set");
        assert_eq!(imported.len(), 3);

        // Unchanged repeat.
        assert_eq!(run().histories, 0);
        assert_eq!(collection_play_counts(&state), bumped([2, 1, 0]));

        // Renamed repeat: only the history's name changes on the USB.
        write_history_sessions(&state, &usb, &[(7, "Renamed set", &[1, 2, 1])]);
        let renamed = run();
        assert_eq!((renamed.histories, renamed.skipped, renamed.warnings.len()), (0, 0, 0));
        assert_eq!(imported_history_rows(&state, "Renamed set").len(), 0);
        assert_eq!(imported_history_rows(&state, "Stock set"), imported);
        assert_eq!(collection_play_counts(&state), bumped([2, 1, 0]));

        // Reused number: another set takes number 7 with different rows. It
        // is not mistaken for the old one, and nothing is counted over it.
        write_history_sessions(&state, &usb, &[(7, "Next night", &[3, 3])]);
        let reused = run();
        assert_eq!((reused.histories, reused.skipped, reused.warnings.len()), (0, 2, 1));
        assert_eq!(imported_history_rows(&state, "Next night").len(), 0);
        assert_eq!(imported_history_rows(&state, "Stock set"), imported);
        assert_eq!(collection_play_counts(&state), bumped([2, 1, 0]));
        assert_eq!(history_play_total(&state), 3);
        std::fs::write(&one, original).unwrap();
    }

    /// #581: a play that could not be matched on the first import is counted
    /// once when it matches later, without disturbing the plays already counted.
    #[test]
    fn stock_history_import_counts_a_later_match_once() {
        let dir = tempfile::tempdir().unwrap();
        let (state, usb) = history_import_fixture(dir.path());
        write_history_sessions(&state, &usb, &[(7, "Stock set", &[1, 2, 1])]);
        let middle = rbl_db::fixture::track_id(1);
        let set_deleted = |value: i64| state.write(|writer| writer.library().connection().execute(
            "UPDATE djmdContent SET rb_local_deleted=?1 WHERE ID=?2", rusqlite::params![value, middle],
        ).map_err(Into::into)).unwrap();
        let run = stock_run(&state, &usb);
        let initial = collection_play_counts(&state);
        let bumped = |plays: [i64; 3]| initial.iter().zip(plays).map(|(count, plus)| count + plus).collect::<Vec<_>>();

        set_deleted(1);
        let partial = run();
        assert_eq!((partial.histories, partial.skipped, partial.warnings.len()), (2, 1, 1));
        assert_eq!(collection_play_counts(&state), bumped([2, 0, 0]));
        assert_eq!(run().histories, 0);
        assert_eq!(collection_play_counts(&state), bumped([2, 0, 0]));

        set_deleted(0);
        assert_eq!(run().histories, 1);
        assert_eq!(collection_play_counts(&state), bumped([2, 1, 0]));
        assert_eq!(imported_history_rows(&state, "Stock set").len(), 3);
        assert_eq!(run().histories, 0);
        assert_eq!(collection_play_counts(&state), bumped([2, 1, 0]));
        assert_eq!(history_play_total(&state), 3);
    }

    /// #581: rekordbox keeps its own import receipt on the stick and adds the
    /// counts first, and an older build may have imported the same session
    /// without one. Neither can be counted again.
    #[test]
    fn stock_history_import_leaves_counts_when_the_plays_may_already_be_counted() {
        let dir = tempfile::tempdir().unwrap();
        let (state, usb) = history_import_fixture(dir.path());
        write_history_sessions(&state, &usb, &[(7, "Stock set", &[1, 2, 1])]);
        let initial = collection_play_counts(&state);
        let run = stock_run(&state, &usb);

        let receipt = usb.join("PIONEER/rekordbox/ImportedHistory.xml");
        std::fs::write(&receipt, "<ImportedHistory/>").unwrap();
        let report = run();
        assert_eq!((report.histories, report.uncounted_history_plays), (3, 3));
        assert_eq!(collection_play_counts(&state), initial);
        std::fs::remove_file(&receipt).unwrap();

        let dir = tempfile::tempdir().unwrap();
        let (state, usb) = history_import_fixture(dir.path());
        write_history_sessions(&state, &usb, &[(7, "Stock set", &[1, 2, 1])]);
        let initial = collection_play_counts(&state);
        let earlier = rbl_db::fixture::track_id(0);
        state.write(|writer| writer.import_usb_history("Stock set (USB 00abcd)", "00000000-0000-4000-8000-0000000000ab", &[earlier])).unwrap();
        let report = stock_run(&state, &usb)();
        assert_eq!((report.histories, report.skipped, report.warnings.len()), (0, 3, 1));
        assert_eq!(collection_play_counts(&state), initial);
        assert_eq!(history_play_total(&state), 1);
    }

    /// #581: rekordbox's own import record is found under either folder and
    /// whatever case the stick's file system kept, and only by that name.
    #[test]
    fn rekordbox_import_record_is_found_in_either_layout_and_any_case() {
        for (expected, folder) in [(true, "PIONEER/rekordbox"), (true, ".PIONEER/rekordbox"),
            (true, "pioneer/REKORDBOX"), (true, ".pioneer/Rekordbox"), (false, "PIONEER/rekordbox/other"),
            (false, "Contents/rekordbox")] {
            let dir = tempfile::tempdir().unwrap();
            let folder = dir.path().join(folder);
            std::fs::create_dir_all(&folder).unwrap();
            assert!(!rekordbox_import_receipt_exists(dir.path()));
            std::fs::write(folder.join("importedhistory.XML"), "<x/>").unwrap();
            assert_eq!(rekordbox_import_receipt_exists(dir.path()), expected, "{}", folder.display());
        }
    }

    #[test]
    fn history_import_fills_an_unmatched_middle_play_and_keeps_removals() {
        let dir = tempfile::tempdir().unwrap();
        let (state, usb) = history_import_fixture(dir.path());
        let db_id = state.read_db(|db| rbl_db::export_info::db_id(db.connection())).unwrap();
        let sync = rbl_export::SyncSource { db_id, ..Default::default() };
        let options = rbl_export::ExportOptions { sync: Some(&sync), ..Default::default() };
        assert!(rbl_export::export_with_options(&usb, &[], &[], &[], &options, &mut |_| {}).unwrap().verified);
        assert!(rbl_export::Manifest::load(&usb).unwrap().history_epoch(db_id).is_some());
        let one = write_history_sessions(&state, &usb, &[(7, "Partial", &[1, 2, 1])]);
        let original_usb = std::fs::read(&one).unwrap();
        let first = rbl_db::fixture::track_id(0);
        let middle = rbl_db::fixture::track_id(1);
        let set_available = |value: i64| state.write(|writer| {
            writer.library().connection().execute(
                "UPDATE djmdContent SET rb_local_deleted=?1 WHERE ID=?2",
                rusqlite::params![value, middle],
            ).map_err(Into::into)
        }).unwrap();
        assert_eq!(set_available(1), 1);
        let play_count = |content: &str| state.read_db(|db| {
            Ok(db.connection().query_row(
                "SELECT DJPlayCount FROM djmdContent WHERE ID=?1", [content], |row| row.get::<_, Option<i64>>(0),
            )?.unwrap_or(0))
        }).unwrap();
        let initial_first_count = play_count(&first);
        let initial_middle_count = play_count(&middle);
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        let run = || import_with_volume_probe(&state, &editor, &usb, false, true, false, false,
            |_| Some("host fixture volume".to_owned())).unwrap();
        let partial = run();
        assert_eq!((partial.histories, partial.skipped, partial.warnings.len()), (2, 1, 1));
        let initial = imported_history_rows(&state, "Partial");
        assert_eq!(initial.len(), 2);
        assert_eq!(play_count(&first), initial_first_count + 2);
        assert_eq!(play_count(&middle), initial_middle_count);

        assert_eq!(set_available(0), 1);
        assert_eq!(run().histories, 1);
        assert_eq!(play_count(&first), initial_first_count + 2);
        assert_eq!(play_count(&middle), initial_middle_count + 1);
        let filled = imported_history_rows(&state, "Partial");
        assert_eq!(filled.iter().map(|row| (&row.1, row.2)).collect::<Vec<_>>(),
            [(&initial[0].1, 1), (&middle, 2), (&initial[1].1, 3)]);
        assert_eq!((&filled[0].3, &filled[2].3), (&initial[0].3, &initial[1].3));
        let session_id: String = state.read_db(|db| Ok(db.connection().query_row(
            "SELECT ID FROM djmdHistory WHERE UUID=?1", [&filled[0].0], |row| row.get(0),
        )?)).unwrap();
        assert_eq!(state.write(|writer| writer.remove_from_history(&session_id, std::slice::from_ref(&middle))).unwrap().rows, 1);
        let edited = imported_history_rows(&state, "Partial");
        assert_eq!(edited.len(), 2);
        assert_eq!(run().histories, 0);
        assert_eq!(imported_history_rows(&state, "Partial"), edited);
        assert_eq!(state.write(|writer| Ok(writer.library().connection().execute(
            "DELETE FROM djmdSongHistory WHERE UUID=?1", [&filled[1].3],
        )?)).unwrap(), 1);
        assert_eq!(run().histories, 0, "a previously issued play cannot be backfilled after purge");
        assert_eq!(imported_history_rows(&state, "Partial"), edited);
        assert_eq!(play_count(&first), initial_first_count + 2);
        assert_eq!(play_count(&middle), initial_middle_count + 1);
        assert_eq!(std::fs::read(one).unwrap(), original_usb);
    }

    #[test]
    fn history_import_sparse_positions_across_managed_resync() {
        verify_sparse_history_continuation(SparseHistoryRewrite::Managed);
    }

    #[test]
    fn history_import_sparse_unwitnessed_recreation_keeps_existing_rows() {
        verify_sparse_history_continuation(SparseHistoryRewrite::External);
    }

    #[test]
    fn history_import_sparse_stale_catalog_witness_keeps_existing_rows() {
        verify_sparse_history_continuation(SparseHistoryRewrite::Stale);
    }

    #[test]
    fn history_import_sparse_invalid_optional_witness_keeps_managed_epoch() {
        verify_sparse_history_continuation(SparseHistoryRewrite::Malformed);
    }

    #[derive(Clone, Copy)]
    enum SparseHistoryRewrite {
        Managed,
        External,
        Stale,
        Malformed,
    }

    fn verify_sparse_history_continuation(case: SparseHistoryRewrite) {
        use rbl_export::snapshot::Snapshot;

        let dir = tempfile::tempdir().unwrap();
        let (state, usb) = history_import_fixture(dir.path());
        let db_id = state.read_db(|db| rbl_db::export_info::db_id(db.connection())).unwrap();
        let contents = [rbl_db::fixture::track_id(0), rbl_db::fixture::track_id(1)];
        let tracks = contents.each_ref().map(|content| {
            let path = dir.path().join(format!("{content}.mp3"));
            std::fs::write(&path, [7_u8; 128]).unwrap();
            rbl_export::SourceTrack {
                id: content.parse().unwrap(),
                title: content.clone(),
                source_path: path,
                ..Default::default()
            }
        });
        let sync = rbl_export::SyncSource { db_id, ..Default::default() };
        let options = rbl_export::ExportOptions { sync: Some(&sync), ..Default::default() };
        let export = || rbl_export::export_with_options(&usb, &tracks, &[], &[], &options, &mut |_| {}).unwrap();
        assert!(export().verified);
        let manifest = rbl_export::Manifest::load(&usb).unwrap();
        let epoch = manifest.history_epoch(db_id).unwrap();
        let [a, b] = tracks.each_ref().map(|track| {
            manifest.tracks.iter().find(|item| item.library_id == track.id).unwrap().export_id
        });
        let one = usb.join("PIONEER/rekordbox/exportLibrary.db");
        let edit = |sql: &str| rbl_onelibrary::playlists::open_read_write(&one).unwrap().execute_batch(sql).unwrap();
        let session = format!(
            "BEGIN;
             INSERT INTO history VALUES (7, 1, 'Sparse', 0, NULL);
             INSERT INTO history_content VALUES (7,{a},2),(7,{b},4),(7,{a},6);
             COMMIT;"
        );
        edit(&session);
        let read_source = || Snapshot::read_history_import(&usb).unwrap().remove(0).source;
        let source = read_source();
        assert_eq!(source.plays.iter().map(|play| play.ordinal).collect::<Vec<_>>(), [Some(2), Some(4), Some(6)]);
        let make_b_available = |available: bool| {
            assert_eq!(state.write(|writer| Ok(writer.library().connection().execute(
                "UPDATE djmdContent SET rb_local_deleted=?1 WHERE ID=?2",
                rusqlite::params![!available, &contents[1]],
            )?)).unwrap(), 1);
        };
        let play_count = |id: &str| state.read_db(|db| Ok(db.connection().query_row(
            "SELECT COALESCE(DJPlayCount, 0) FROM djmdContent WHERE ID=?1", [id],
            |row| row.get::<_, i64>(0),
        )?)).unwrap();
        let [count_a, count_b] = contents.each_ref().map(|id| play_count(id));
        make_b_available(false);
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        let run = || import_with_volume_probe(&state, &editor, &usb, false, true, false, false,
            |_| Some("host fixture volume".to_owned())).unwrap();
        let report = run();
        assert_eq!((report.histories, report.skipped), (2, 1), "{:?}", report.warnings);
        let before = imported_history_rows(&state, "Sparse");
        assert_eq!(before.len(), 2);
        assert!(before.iter().all(|play| play.1 == contents[0]));

        if matches!(case, SparseHistoryRewrite::External) {
            edit("BEGIN; DELETE FROM history_content; DELETE FROM history; COMMIT;");
            let compact_session = format!(
                "BEGIN;
                 INSERT INTO history VALUES (7, 1, 'Sparse', 0, NULL);
                 INSERT INTO history_content VALUES (7,{a},1),(7,{b},2),(7,{a},3);
                 COMMIT;"
            );
            edit(&compact_session);
            make_b_available(true);
            let replay = run();
            assert_eq!(replay.histories, 0, "an unwitnessed rewrite must not backfill");
            assert_eq!(imported_history_rows(&state, "Sparse"), before);
            assert_eq!(contents.each_ref().map(|id| play_count(id)), [count_a + 2, count_b]);
        } else {
            use rbl_export::history_witness::{CatalogImage, OrdinalRewrite};
            let rewritten = export();
            assert!(rewritten.verified && !rewritten.up_to_date);
            let published = rbl_export::Manifest::load(&usb).unwrap();
            assert_eq!(published.history_epoch(db_id), Some(epoch));
            let image = CatalogImage::read(&usb).unwrap();
            assert!(OrdinalRewrite::verified(&published, db_id, &image).is_some());
            let compacted = read_source();
            assert_eq!(compacted.session_id, source.session_id);
            assert_eq!(compacted.plays.iter().map(|play| play.ordinal).collect::<Vec<_>>(), [Some(1), Some(2), Some(3)]);
            assert_eq!(compacted.plays.iter().map(|play| play.content_id).collect::<Vec<_>>(), [a, b, a]);

            if matches!(case, SparseHistoryRewrite::Stale) {
                edit("UPDATE history SET sequenceNo=sequenceNo+8 WHERE history_id=7;");
                assert_eq!(read_source(), compacted);
                let changed = CatalogImage::read(&usb).unwrap();
                assert_ne!(changed, image);
                assert!(OrdinalRewrite::verified(&published, db_id, &changed).is_none());
            }
            if matches!(case, SparseHistoryRewrite::Malformed) {
                let manifest_path = rbl_export::Manifest::path(&usb);
                let mut json: serde_json::Value = serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
                json["generation"]["history_ordinal_rewrite"] = serde_json::json!("malformed witness");
                std::fs::write(manifest_path, serde_json::to_vec(&json).unwrap()).unwrap();
                let reopened = rbl_export::Manifest::load(&usb).unwrap();
                assert_eq!(reopened.history_epoch(db_id), Some(epoch));
                assert!(OrdinalRewrite::verified(&reopened, db_id, &image).is_none());
            }
            let usb_before = std::fs::read(&one).unwrap();
            make_b_available(true);
            let filled = run();
            assert_eq!(std::fs::read(&one).unwrap(), usb_before);
            if !matches!(case, SparseHistoryRewrite::Managed) {
                assert_eq!(filled.histories, 0);
                assert_eq!(imported_history_rows(&state, "Sparse"), before);
                assert_eq!(contents.each_ref().map(|id| play_count(id)), [count_a + 2, count_b]);
                return;
            }
            assert_eq!(filled.histories, 1, "a witnessed resync should backfill only B: {:?}", filled.warnings);
            let rows = imported_history_rows(&state, "Sparse");
            assert_eq!(rows.iter().map(|play| (&play.1, play.2)).collect::<Vec<_>>(),
                [(&contents[0], 1), (&contents[1], 2), (&contents[0], 3)]);
            assert_eq!((&rows[0].0, &rows[0].3, &rows[2].3), (&before[0].0, &before[0].3, &before[1].3));
            assert_eq!(run().histories, 0);
            assert_eq!(imported_history_rows(&state, "Sparse"), rows);
            assert_eq!(contents.each_ref().map(|id| play_count(id)), [count_a + 2, count_b + 1]);
        }
    }

    #[test]
    fn unadmitted_history_keeps_an_old_mount_deletion_when_a_play_is_unmatched() {
        let dir = tempfile::tempdir().unwrap();
        let (state, usb) = history_import_fixture(dir.path());
        let one = write_history_sessions(&state, &usb, &[(7, "Legacy", &[1, 2, 1])]);
        let original = std::fs::read(&one).unwrap();
        let a = rbl_db::fixture::track_id(0);
        let b = rbl_db::fixture::track_id(1);
        let prior_uuid = "00000000-0000-4000-8000-000000000468";
        state.write(|writer| {
            assert_eq!(writer.import_usb_history("Legacy (USB earlier)", prior_uuid, &[a.clone(), b.clone(), a])?, 3);
            writer.library().connection().execute("UPDATE djmdHistory SET rb_local_deleted=1 WHERE UUID=?1", [prior_uuid])?;
            writer.library().connection().execute("UPDATE djmdContent SET rb_local_deleted=1 WHERE ID=?1", [&b])?;
            Ok(())
        }).unwrap();
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        let report = import_with_volume_probe(&state, &editor, &usb, false, true, false, false,
            |_| Some("same verified host volume".to_owned())).unwrap();
        // The earlier build's deleted import has no receipt, but its ordered
        // plays match this session (the unmatched play fits any), so it is
        // not brought back or counted; only the unmatched play is reported.
        assert_eq!((report.histories, report.skipped, report.warnings.len()), (0, 1, 1));
        let only = state.read_db(|db| Ok(db.connection().query_row(
            "SELECT COUNT(*), SUM(rb_local_deleted) FROM djmdHistory WHERE Attribute=0", [],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )?)).unwrap();
        assert_eq!(only, (1, 1));
        assert_eq!(std::fs::read(one).unwrap(), original);
    }

    #[test]
    fn earlier_receiptless_import_is_matched_by_live_or_full_rows() {
        // (earlier name, earlier tracks, removed TrackNo, fully deleted history,
        //  session name, session, expected histories on the first run, volume)
        type Case = (&'static str, [usize; 3], &'static [i64], bool, &'static str, &'static [i64], usize, &'static str);
        let cases: &[Case] = &[
            ("Legacy (USB 1)", [0, 1, 2], &[2], false, "Legacy", &[1, 2, 3], 0, "v"),
            ("Legacy (USB 1)", [0, 1, 2], &[1], false, "Legacy", &[1, 2, 3], 0, "v"),
            ("Legacy (USB 1)", [0, 1, 2], &[3], false, "Legacy", &[1, 2, 3], 0, "v"),
            ("Legacy (USB 1)", [0, 1, 2], &[1, 3], false, "Legacy", &[1, 2, 3], 0, "v"),
            ("Legacy (USB 1)", [0, 1, 2], &[2, 3], false, "Legacy", &[1, 2, 3], 0, "v"),
            ("Legacy (USB 1)", [0, 1, 2], &[1, 2, 3], false, "Legacy", &[1, 2, 3], 0, "v"),
            ("Legacy (USB 1)", [0, 1, 2], &[1, 2, 3], true, "Legacy", &[1, 2, 3], 0, "v"),
            // A rename and another persistent volume still match identical rows.
            ("Renamed (USB 1)", [0, 1, 2], &[2], false, "Legacy", &[1, 2, 3], 0, "other"),
            // The same name and number with different rows is another session.
            ("Legacy (USB 1)", [1, 2, 0], &[2], false, "Legacy", &[1, 2, 3], 3, "other"),
            ("Legacy (USB 1)", [2, 2, 2], &[], false, "Legacy", &[1, 2, 3], 3, "v"),
        ];
        for (index, &(earlier, tracks, removed, deleted, name, session, expected, volume)) in cases.iter().enumerate() {
            let dir = tempfile::tempdir().unwrap();
            let (state, usb) = history_import_fixture(dir.path());
            let one = write_history_sessions(&state, &usb, &[(7, name, session)]);
            let original = std::fs::read(&one).unwrap();
            let ids = tracks.map(rbl_db::fixture::track_id);
            state.write(|writer| {
                writer.import_usb_history(earlier, "00000000-0000-4000-8000-000000000581", &ids)?;
                let conn = writer.library().connection();
                for no in removed {
                    conn.execute("UPDATE djmdSongHistory SET rb_local_deleted=1 WHERE TrackNo=?1", [no])?;
                }
                if deleted {
                    conn.execute("UPDATE djmdHistory SET rb_local_deleted=1", [])?;
                }
                Ok(())
            }).unwrap();
            let snapshot = || state.read_db(|db| {
                let conn = db.connection();
                let counts = conn.prepare("SELECT DJPlayCount FROM djmdContent ORDER BY ID")?
                    .query_map([], |row| row.get::<_, Option<i64>>(0))?.collect::<Result<Vec<_>, _>>()?;
                let histories = conn.query_row("SELECT COUNT(*) FROM djmdHistory WHERE Attribute=0", [], |row| row.get::<_, i64>(0))?;
                let plays = conn.query_row("SELECT COUNT(*) FROM djmdSongHistory", [], |row| row.get::<_, i64>(0))?;
                Ok((counts, histories, plays))
            }).unwrap();
            let before = snapshot();
            let editor = crate::grid::GridEditor::at(state.backup_dir());
            let probe: fn(&Path) -> Option<String> = if volume == "v" { |_| Some("v".to_owned()) } else { |_| Some("other".to_owned()) };
            let run = || import_with_volume_probe(&state, &editor, &usb, false, true, false, false, probe).unwrap();
            let first = run();
            assert_eq!(first.histories, expected, "case {index}: {:?}", first.warnings);
            let after = snapshot();
            if expected == 0 {
                assert_eq!(after, before, "case {index}: nothing may be recounted or re-imported");
            } else {
                assert_eq!((after.1, after.2), (before.1 + 1, before.2 + 3), "case {index}");
            }
            // A committed retry changes nothing more.
            assert_eq!(run().histories, 0, "case {index}");
            assert_eq!(snapshot(), after, "case {index}");
            assert_eq!(std::fs::read(&one).unwrap(), original);
        }
    }

    fn legacy_history_catalog(one: &Path, owner: u32, content: u32, name: &str, audio: &str) -> PathBuf {
        let mut pdb = rbl_pdb::build::FileBuilder::new(4096);
        let track = rbl_pdb::rows::TrackInput {
            id: 1, master_db_id: owner, master_content_id: content,
            title: "Legacy track B".into(), file_path: audio.into(),
            analyze_path: "/PIONEER/USBANLZ/P000/00000001/ANLZ0001.DAT".into(),
            ..Default::default()
        };
        pdb.add_table(0, &[rbl_pdb::rows::track_row(&track)]);
        pdb.add_table(11, &[rbl_pdb::rows::simple_named_row(7, name)]);
        let mut play = 1_u32.to_le_bytes().to_vec();
        play.extend_from_slice(&7_u32.to_le_bytes());
        play.extend_from_slice(&1_u16.to_le_bytes());
        play.extend_from_slice(&[0, 0]);
        pdb.add_table(12, &[play]);
        let legacy = one.with_file_name("export.pdb");
        std::fs::write(&legacy, pdb.finish()).unwrap();
        legacy
    }

    #[test]
    fn history_import_uses_the_catalog_that_supplied_the_play() {
        let dir = tempfile::tempdir().unwrap();
        let (state, usb) = history_import_fixture(dir.path());
        let one = write_history_sessions(&state, &usb, &[]);
        let db_id = state.read_db(|db| rbl_db::export_info::db_id(db.connection())).unwrap();
        let wanted = rbl_db::fixture::track_id(1);
        let legacy = legacy_history_catalog(&one, u32::try_from(db_id).unwrap(), wanted.parse().unwrap(),
            "Legacy collision", "/Contents/legacy-B.mp3");
        let before = (std::fs::read(&one).unwrap(), std::fs::read(&legacy).unwrap());
        let source = rbl_export::snapshot::Snapshot::read_history_import(&usb).unwrap();
        assert_eq!(source.len(), 1);
        assert_eq!(source[0].source.format, rbl_export::snapshot::HistoryFormat::DeviceLibrary);
        assert_eq!(source[0].source.plays[0].content_id, 1);
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        assert_eq!(import(&state, &editor, &usb, false, true, false, false).unwrap().histories, 1);
        let imported = imported_history_rows(&state, "Legacy collision");
        assert_eq!(imported.len(), 1);
        assert_eq!(imported[0].1, wanted, "legacy play must not use OneLibrary's colliding track A");
        assert_eq!(import(&state, &editor, &usb, false, true, false, false).unwrap().histories, 0);
        assert_eq!(imported_history_rows(&state, "Legacy collision"), imported);
        assert_eq!((std::fs::read(one).unwrap(), std::fs::read(legacy).unwrap()), before);
    }

    #[test]
    fn history_import_never_appends_to_an_ordinary_same_named_session() {
        let dir = tempfile::tempdir().unwrap();
        let (state, usb) = history_import_fixture(dir.path());
        let one = write_history_sessions(&state, &usb, &[
            (7, "History 002", &[1, 2, 1]), (8, "Independent", &[3]),
        ]);
        let source_key = format!("{}:7:History 002", rbl_devices::volume_id(&usb));
        let hash = rbl_export::manifest::hash(source_key.as_bytes());
        let source_uuid = format!("00000000-0000-4000-8000-{:012x}", hash & 0xffff_ffff_ffff);
        let display_name = format!("History 002 (USB {:06x})", hash & 0xff_ffff);
        let ordinary_uuid = "398c05de-6b76-4089-a6a5-a08b684a924d";
        let baseline = "2026-11-25 00:00:00";
        state.write(|writer| {
            let conn = writer.library().connection();
            conn.execute(
                "INSERT INTO djmdHistory (ID, Seq, Name, Attribute, ParentID, UUID, created_at, updated_at)
                   VALUES ('900001', 1, ?1, 0, 'root', ?2, ?3, ?3)",
                rusqlite::params![display_name, ordinary_uuid, baseline],
            )?;
            conn.execute(
                "INSERT INTO djmdSongHistory (ID, HistoryID, ContentID, TrackNo, UUID, rb_local_usn, created_at, updated_at)
                   VALUES ('900002', '900001', ?1, 1, '62b2ca0c-0c18-4ecc-b2e6-eebb50e1579c', 0, ?2, ?2)",
                rusqlite::params![rbl_db::fixture::track_id(0), baseline],
            )?;
            Ok(())
        }).unwrap();
        let before = imported_history_rows(&state, "History 002");
        let usb_before = std::fs::read(&one).unwrap();
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        let result = import(&state, &editor, &usb, false, true, false, false);

        assert_eq!(
            imported_history_rows(&state, "History 002"), before,
            "the native writer appended plays to ordinary desktop history {ordinary_uuid} for a distinct USB receipt {source_uuid}; result={result:?}",
        );
        let receipts = state.read_db(|db| Ok(db.connection().query_row(
            "SELECT COUNT(*) FROM djmdHistory WHERE UUID=?1", [&source_uuid], |row| row.get::<_, i64>(0),
        )?)).unwrap();
        assert_eq!(receipts, 0);
        let report = result.unwrap();
        assert_eq!((report.histories, report.skipped), (1, 3));
        assert_eq!(report.warnings.len(), 1);
        assert!(report.warnings[0].starts_with("History 'History 002': "));
        let independent = imported_history_rows(&state, "Independent");
        assert_eq!(independent.len(), 1);
        assert_eq!(independent[0].1, rbl_db::fixture::track_id(2));

        // A legacy name-based import could have used an ordinary row and
        // left no USB receipt when the user subsequently deleted the row.
        state.write(|writer| {
            writer.library().connection().execute_batch(
                "UPDATE djmdHistory SET rb_local_deleted=1 WHERE ID='900001';
                 UPDATE djmdSongHistory SET rb_local_deleted=1 WHERE HistoryID='900001';",
            )?;
            Ok(())
        }).unwrap();
        let repeat = import(&state, &editor, &usb, false, true, false, false).unwrap();
        assert_eq!((repeat.histories, repeat.skipped), (0, 3));
        assert_eq!(repeat.warnings, report.warnings);
        assert_eq!(imported_history_rows(&state, "History 002").len(), 0);
        assert_eq!(imported_history_rows(&state, "Independent"), independent);
        assert_eq!(std::fs::read(one).unwrap(), usb_before);
    }

    #[test]
    fn history_import_leaves_a_deleted_desktop_session_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let (state, usb) = history_import_fixture(dir.path());
        let one = write_history_sessions(&state, &usb, &[(7, "History 002", &[1])]);
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        assert_eq!(import(&state, &editor, &usb, false, true, false, false).unwrap().histories, 1);
        let receipt = imported_history_rows(&state, "History 002")[0].0.clone();
        // Model the desktop collection's tombstone after deleting this session.
        state.write(|writer| {
            writer.library().connection().execute(
                "UPDATE djmdHistory SET rb_local_deleted=1 WHERE UUID=?1", [&receipt],
            )?;
            Ok(())
        }).unwrap();

        write_history_sessions(&state, &usb, &[(7, "History 002", &[1]), (8, "Other session", &[2])]);
        let usb_before = std::fs::read(&one).unwrap();
        let repeated = import(&state, &editor, &usb, false, true, false, false).unwrap();
        assert_eq!(repeated.histories, 1, "only the distinct incoming session is new");
        assert_eq!(imported_history_rows(&state, "Other session").len(), 1);
        let desktop = state.read_db(|db| {
            let rows = db.connection().query_row(
                "SELECT COUNT(*), sum(rb_local_deleted) FROM djmdHistory WHERE UUID=?1",
                [&receipt], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )?;
            let plays: i64 = db.connection().query_row(
                "SELECT COUNT(*) FROM djmdSongHistory s JOIN djmdHistory h ON h.ID=s.HistoryID WHERE h.UUID=?1",
                [&receipt], |row| row.get(0),
            )?;
            Ok((rows, plays))
        }).unwrap();
        assert_eq!(desktop, ((1, 1), 1));
        assert_eq!(std::fs::read(&one).unwrap(), usb_before);

        // Recreate the state older importers could leave: the same receipt
        // on a tombstone and on an already-imported live copy.
        state.write(|writer| {
            let conn = writer.library().connection();
            conn.execute(
                "INSERT INTO djmdHistory (ID, Name, Attribute, UUID, rb_local_deleted, rb_local_usn, created_at, updated_at)
                 SELECT '999999', Name, Attribute, UUID, 0, rb_local_usn, created_at, updated_at
                   FROM djmdHistory WHERE UUID=?1 AND rb_local_deleted=1", [&receipt],
            )?;
            conn.execute(
                "INSERT INTO djmdSongHistory (ID, HistoryID, ContentID, TrackNo, UUID, rb_local_usn, created_at, updated_at)
                 SELECT '999998', '999999', s.ContentID, s.TrackNo, 'fixture-live-play', s.rb_local_usn, s.created_at, s.updated_at
                   FROM djmdSongHistory s JOIN djmdHistory h ON h.ID=s.HistoryID
                  WHERE h.UUID=?1 AND h.rb_local_deleted=1", [&receipt],
            )?;
            Ok(())
        }).unwrap();
        write_history_sessions(&state, &usb, &[(7, "History 002", &[1]), (9, "Later session", &[2])]);
        let usb_before = std::fs::read(&one).unwrap();
        assert_eq!(import(&state, &editor, &usb, false, true, false, false).unwrap().histories, 1);
        assert_eq!(imported_history_rows(&state, "Later session").len(), 1);
        assert_eq!(imported_history_rows(&state, "History 002").len(), 2);
        assert_eq!(std::fs::read(one).unwrap(), usb_before);
    }

    #[test]
    fn history_import_does_not_restore_a_removed_trailing_play() {
        let dir = tempfile::tempdir().unwrap();
        let (state, usb) = history_import_fixture(dir.path());
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        write_history_sessions(&state, &usb, &[(7, "Edited", &[1, 2])]);
        assert_eq!(import(&state, &editor, &usb, false, true, false, false).unwrap().histories, 2);
        let (session_id, receipt): (String, String) = state.read_db(|db| Ok(db.connection().query_row(
            "SELECT ID, UUID FROM djmdHistory WHERE Name LIKE 'Edited (USB %'",
            [], |row| Ok((row.get(0)?, row.get(1)?)),
        )?)).unwrap();
        assert_eq!(state.write(|writer| writer.remove_from_history(&session_id, &[rbl_db::fixture::track_id(1)])).unwrap().rows, 1);
        let plays = || state.read_db(|db| {
            let mut query = db.connection().prepare(
                "SELECT ContentID, UUID, TrackNo, rb_local_deleted, rb_local_usn FROM djmdSongHistory
                 WHERE HistoryID=?1 ORDER BY TrackNo, UUID",
            )?;
            let rows = query.query_map([&session_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?, r.get::<_, i64>(3)?, r.get::<_, i64>(4)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        }).unwrap();
        let edited = plays();
        assert_eq!(edited.len(), 2);
        assert_eq!(edited[1].3, 1);

        let one = write_history_sessions(&state, &usb, &[(7, "Edited", &[1, 2]), (8, "Independent", &[3])]);
        let usb_before = std::fs::read(&one).unwrap();
        let repeated = import(&state, &editor, &usb, false, true, false, false).unwrap();
        assert_eq!(plays(), edited, "repeat import wrote to edited receipt {receipt}");
        assert_eq!(repeated.histories, 1);
        assert_eq!(repeated.warnings.len(), 1);
        assert!(repeated.warnings[0].starts_with("History 'Edited': "));
        let independent = imported_history_rows(&state, "Independent");
        assert_eq!(independent.len(), 1);
        assert_eq!(independent[0].1, rbl_db::fixture::track_id(2));
        assert_eq!(std::fs::read(one).unwrap(), usb_before);
    }

    #[test]
    fn history_import_preserves_counted_plays_when_both_owned_catalogs_renumber() {
        check_history_import_after_renumbering(false, false);
    }

    #[test]
    fn history_import_counts_an_owned_player_append_before_resync() {
        check_history_import_after_renumbering(true, false);
        check_history_import_after_renumbering(true, true);
    }

    #[test]
    fn first_history_import_refuses_divergent_appends_to_the_same_owned_session() {
        let dir = tempfile::tempdir().unwrap();
        let (state, usb) = history_import_fixture(dir.path());
        publish_history_fixture(dir.path(), &state, &usb);
        let classic = usb.join("PIONEER/rekordbox/export.pdb");
        let one = usb.join("PIONEER/rekordbox/exportLibrary.db");
        let bytes = std::fs::read(&classic).unwrap();
        std::fs::write(&classic, append_fixture_history_play(&bytes, 2)).unwrap();
        let writer = rbl_onelibrary::playlists::open_read_write(&one).unwrap();
        writer.execute("INSERT INTO history_content VALUES(7,3,4)", []).unwrap();
        drop(writer);

        let run = stock_run(&state, &usb);
        let before = [std::fs::read(&classic).unwrap(), std::fs::read(&one).unwrap()];
        let mut expected = collection_play_counts(&state);
        let opens = state.writer_opens();
        let imported = run();
        assert_eq!((imported.histories, imported.skipped), (0, 8), "{:?}", imported.warnings);
        assert_eq!(imported.conflicting_histories, ["Renumbered"]);
        assert_eq!(state.writer_opens(), opens);
        assert_eq!(collection_play_counts(&state), expected);
        assert_eq!([std::fs::read(&classic).unwrap(), std::fs::read(&one).unwrap()], before);

        let writer = rbl_onelibrary::playlists::open_read_write(&one).unwrap();
        writer.execute("UPDATE history_content SET content_id=2 WHERE history_id=7 AND sequenceNo=4", []).unwrap();
        drop(writer);
        let imported = run();
        assert_eq!((imported.histories, imported.skipped), (4, 0), "{:?}", imported.warnings);
        assert_eq!(imported.warnings, [] as [String; 0]);
        expected[0] += 2;
        expected[1] += 2;
        assert_eq!(collection_play_counts(&state), expected);
        assert_eq!(imported_history_rows(&state, "Renumbered").len(), 4);
        assert_eq!(run().histories, 0);
    }

    fn append_fixture_history_play(bytes: &[u8], track: u32) -> Vec<u8> {
        let pdb = rbl_pdb::Pdb::parse(bytes).unwrap();
        let mut plays: Vec<_> = pdb.rows(pdb.table(rbl_pdb::PageType::Other(12)).unwrap())
            .iter().map(|row| bytes[row.offset..row.offset + 12].to_vec()).collect();
        plays.push([track, 7, 4].into_iter().flat_map(u32::to_le_bytes).collect());
        rbl_pdb::build::replace_table(bytes, 12, &plays).unwrap()
    }

    fn publish_history_fixture(dir: &Path, state: &AppState, usb: &Path) -> Vec<rbl_export::SourceTrack> {
        let db_id = state.read_db(|db| rbl_db::export_info::db_id(db.connection())).unwrap();
        let owner = rbl_export::SyncSource { db_id, ..Default::default() };
        let options = rbl_export::ExportOptions { sync: Some(&owner), ..Default::default() };
        let tracks: Vec<_> = (0..3).map(|index| {
            let source_path = dir.join(format!("recording-{index}.mp3"));
            std::fs::write(&source_path, [u8::try_from(index).unwrap(); 1024]).unwrap();
            rbl_export::SourceTrack {
                id: rbl_db::fixture::track_id(index).parse().unwrap(),
                source_path,
                title: format!("Recording {index}"),
                ..Default::default()
            }
        }).collect();
        let publish = || rbl_export::export_with_options(usb, &tracks, &[], &[], &options, &mut |_| {}).unwrap();
        assert!(publish().verified);
        let one = usb.join("PIONEER/rekordbox/exportLibrary.db");
        let writer = rbl_onelibrary::playlists::open_read_write(&one).unwrap();
        writer.execute_batch(
            "INSERT INTO history VALUES(7,0,'Renumbered',0,0);
             INSERT INTO history_content VALUES(7,1,1),(7,2,2),(7,1,3);",
        ).unwrap();
        drop(writer);
        assert!(publish().verified);
        tracks
    }

    fn check_history_import_after_renumbering(import_before_resync: bool, append_to_legacy: bool) {
        use rbl_pdb::PageType;

        let dir = tempfile::tempdir().unwrap();
        let (state, usb) = history_import_fixture(dir.path());
        let tracks = publish_history_fixture(dir.path(), &state, &usb);
        let db_id = state.read_db(|db| rbl_db::export_info::db_id(db.connection())).unwrap();
        let owner = rbl_export::SyncSource { db_id, ..Default::default() };
        let options = rbl_export::ExportOptions { sync: Some(&owner), ..Default::default() };
        let publish = || rbl_export::export_with_options(&usb, &tracks, &[], &[], &options, &mut |_| {}).unwrap();
        let one = usb.join("PIONEER/rekordbox/exportLibrary.db");
        let run = stock_run(&state, &usb);
        let mut expected = collection_play_counts(&state);
        expected[0] += 2;
        expected[1] += 1;
        assert_eq!(run().histories, 3);
        assert_eq!(collection_play_counts(&state), expected);
        let original = imported_history_rows(&state, "Renumbered");

        let classic = usb.join("PIONEER/rekordbox/export.pdb");
        let mut bytes = std::fs::read(&classic).unwrap();
        let pdb = rbl_pdb::Pdb::parse(&bytes).unwrap();
        let track_id_offsets: Vec<_> = [(PageType::Tracks, 0x48), (PageType::Other(12), 0)]
            .into_iter()
            .flat_map(|(kind, field)| {
                pdb.rows(pdb.table(kind).unwrap()).into_iter().map(move |row| row.offset + field)
            })
            .collect();
        for offset in track_id_offsets {
            let id = u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap());
            bytes[offset..offset + 4].copy_from_slice(&(id + 100).to_le_bytes());
        }
        if append_to_legacy {
            bytes = append_fixture_history_play(&bytes, 101);
        }
        std::fs::write(&classic, bytes).unwrap();

        let writer = rbl_onelibrary::playlists::open_read_write(&one).unwrap();
        writer.execute_batch(
            "PRAGMA foreign_keys=OFF;
             UPDATE content SET content_id=content_id+200;
             UPDATE history_content SET content_id=content_id+200;",
        ).unwrap();
        if !append_to_legacy {
            writer.execute("INSERT INTO history_content VALUES(7,201,4)", []).unwrap();
        }
        drop(writer);
        if import_before_resync {
            if append_to_legacy {
                // The shorter catalog must still carry the published
                // ordinals, even when the recordings themselves agree.
                let writer = rbl_onelibrary::playlists::open_read_write(&one).unwrap();
                writer.execute("UPDATE history_content SET sequenceNo=5 WHERE sequenceNo=3", []).unwrap();
                drop(writer);
                let refused = run();
                assert_eq!(refused.histories, 0);
                assert_ne!(refused.warnings, [] as [String; 0]);
                assert_eq!(collection_play_counts(&state), expected);
                assert_eq!(imported_history_rows(&state, "Renumbered"), original);
                let writer = rbl_onelibrary::playlists::open_read_write(&one).unwrap();
                writer.execute("UPDATE history_content SET sequenceNo=3 WHERE sequenceNo=5", []).unwrap();
            }
            let before = [std::fs::read(&classic).unwrap(), std::fs::read(&one).unwrap()];
            let imported = run();
            assert_eq!((imported.histories, imported.skipped), (1, 0), "{:?}", imported.warnings);
            assert_eq!(imported.warnings, [] as [String; 0]);
            let repeat = run();
            assert_eq!((repeat.histories, repeat.skipped), (0, 0), "{:?}", repeat.warnings);
            assert_eq!([std::fs::read(&classic).unwrap(), std::fs::read(&one).unwrap()], before);
        }
        let report = publish();
        assert!(report.verified);
        assert_eq!(report.bytes_copied, 0);
        assert!(publish().up_to_date);
        let imported = run();
        assert_eq!(imported.histories, usize::from(!import_before_resync), "{:?}", imported.warnings);
        assert_eq!(imported.warnings, [] as [String; 0]);
        expected[0] += 1;
        assert_eq!(collection_play_counts(&state), expected);
        let updated = imported_history_rows(&state, "Renumbered");
        assert_eq!(updated.len(), 4);
        assert_eq!(&updated[..3], original.as_slice());
        assert_eq!(updated[3].1, rbl_db::fixture::track_id(0));
        assert_eq!(run().histories, 0);
        assert_eq!(collection_play_counts(&state), expected);

        let writer = rbl_onelibrary::playlists::open_read_write(&one).unwrap();
        writer.execute_batch(
            "DELETE FROM history_content WHERE history_id=7;
             DELETE FROM history WHERE history_id=7;",
        ).unwrap();
        drop(writer);
        let legacy_only = run();
        assert_eq!(legacy_only.histories, 0);
        assert_eq!(legacy_only.warnings, [] as [String; 0]);
        assert_eq!(imported_history_rows(&state, "Renumbered"), updated);
        assert_eq!(collection_play_counts(&state), expected);
    }

    #[test]
    fn history_import_counts_a_mirrored_play_once_across_independent_track_ids() {
        let dir = tempfile::tempdir().unwrap();
        let (state, usb) = history_import_fixture(dir.path());
        let one = write_history_sessions(&state, &usb, &[(8, "Mirrored", &[1])]);
        let writer = rbl_onelibrary::playlists::open_read_write(&one).unwrap();
        writer.execute_batch(
            "PRAGMA foreign_keys=OFF;
             UPDATE content SET content_id=101 WHERE content_id=1;
             UPDATE history_content SET content_id=101 WHERE history_id=8;",
        ).unwrap();
        drop(writer);
        let owner = state.read_db(|db| rbl_db::export_info::db_id(db.connection())).unwrap();
        let content = rbl_db::fixture::track_id(0);
        let legacy = legacy_history_catalog(
            &one, u32::try_from(owner).unwrap(), content.parse().unwrap(), "Mirrored", "/Contents/0.mp3",
        );
        let usb_catalogs = || [std::fs::read(&one).unwrap(), std::fs::read(&legacy).unwrap()];
        let before = usb_catalogs();
        let mut expected_counts = collection_play_counts(&state);
        expected_counts[0] += 1;

        let run = stock_run(&state, &usb);
        let imported = run();
        assert_eq!(imported.histories, 1, "{:?}", imported.warnings);
        assert_eq!(imported.warnings, [] as [String; 0]);
        let rows = imported_history_rows(&state, "Mirrored");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].1, content);
        assert_eq!(collection_play_counts(&state), expected_counts);
        assert_eq!(run().histories, 0);
        assert_eq!(usb_catalogs(), before);

        // The legacy alias must still identify the counted play by itself.
        let writer = rbl_onelibrary::playlists::open_read_write(&one).unwrap();
        writer.execute_batch("DELETE FROM history_content WHERE history_id=8; DELETE FROM history WHERE history_id=8;").unwrap();
        drop(writer);
        let switched = usb_catalogs();
        assert_eq!(run().histories, 0);
        assert_eq!(collection_play_counts(&state), expected_counts);
        assert_eq!(imported_history_rows(&state, "Mirrored"), rows);
        assert_eq!(usb_catalogs(), switched);
    }

    #[test]
    fn history_import_refuses_disagreeing_catalog_aliases() {
        let dir = tempfile::tempdir().unwrap();
        let (state, usb) = history_import_fixture(dir.path());
        let one = write_history_sessions(&state, &usb, &[(7, "Same name", &[1])]);
        let db_id = state.read_db(|db| rbl_db::export_info::db_id(db.connection())).unwrap();
        let legacy = legacy_history_catalog(&one, u32::try_from(db_id).unwrap(),
            rbl_db::fixture::track_id(1).parse().unwrap(), "Same name", "/Contents/legacy-B.mp3");
        let before = (std::fs::read(&one).unwrap(), std::fs::read(&legacy).unwrap());
        let sources = rbl_export::snapshot::Snapshot::read_history_import(&usb).unwrap();
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].aliases.len(), 1);
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        let opens = state.writer_opens();
        let report = import(&state, &editor, &usb, false, true, false, false).unwrap();
        assert_eq!((report.histories, report.skipped), (0, 1));
        assert_eq!(state.writer_opens(), opens);
        assert!(report.warnings[0].contains("disagreeing track associations"));
        assert_eq!(report.ambiguous_history_order.len(), 0);
        assert_eq!(imported_history_rows(&state, "%").len(), 0);
        assert_eq!((std::fs::read(&one).unwrap(), std::fs::read(&legacy).unwrap()), before);

        // The same raw IDs really are mirrored when both source catalogs
        // point to the same live collection track. Import once, not per alias.
        legacy_history_catalog(&one, u32::try_from(db_id).unwrap(),
            rbl_db::fixture::track_id(0).parse().unwrap(), "Same name", "/Contents/0.mp3");
        let corrected = (std::fs::read(&one).unwrap(), std::fs::read(&legacy).unwrap());
        let report = import(&state, &editor, &usb, false, true, false, false).unwrap();
        assert_eq!((report.histories, report.skipped), (1, 0));
        assert_eq!(report.warnings.len(), 0);
        let imported = imported_history_rows(&state, "Same name");
        assert_eq!(imported.len(), 1);
        assert_eq!(imported[0].1, rbl_db::fixture::track_id(0));
        assert_eq!(import(&state, &editor, &usb, false, true, false, false).unwrap().histories, 0);
        assert_eq!(imported_history_rows(&state, "Same name"), imported);
        assert_eq!((std::fs::read(one).unwrap(), std::fs::read(legacy).unwrap()), corrected);
    }

    #[test]
    fn history_import_keeps_verified_older_manifest_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let (state, usb) = history_import_fixture(dir.path());
        let one = write_history_sessions(&state, &usb, &[]);
        let wanted = rbl_db::fixture::track_id(1);
        let source = state.read_db(|db| Ok(db.connection().query_row(
            "SELECT FolderPath FROM djmdContent WHERE ID=?1", [&wanted], |row| row.get::<_, String>(0))?)).unwrap();
        let legacy = legacy_history_catalog(&one, 0, 0, "Older manifest", "/Contents/legacy-B.mp3");
        let manifest: rbl_export::Manifest = serde_json::from_value(serde_json::json!({
            "version": 2, "db_id": 0, "written": "generated", "tracks": [{
                "export_id": 1, "library_id": wanted.parse::<u64>().unwrap(), "source": source,
                "audio": "Contents/legacy-B.mp3", "anlz_dir": "", "size": 0, "modified": 0, "analysis": 0
            }]
        })).unwrap();
        manifest.save(&usb).unwrap();
        let before = (std::fs::read(&one).unwrap(), std::fs::read(&legacy).unwrap(),
            std::fs::read(rbl_export::Manifest::path(&usb)).unwrap());
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        assert_eq!(import(&state, &editor, &usb, false, true, false, false).unwrap().histories, 1);
        let imported = imported_history_rows(&state, "Older manifest");
        assert_eq!(imported[0].1, wanted);
        assert_eq!(import(&state, &editor, &usb, false, true, false, false).unwrap().histories, 0);
        assert_eq!(imported_history_rows(&state, "Older manifest"), imported);
        assert_eq!((std::fs::read(&one).unwrap(), std::fs::read(&legacy).unwrap(),
            std::fs::read(rbl_export::Manifest::path(&usb)).unwrap()), before);
        legacy_history_catalog(&one, 0, 0, "Changed catalog path", "/Contents/unrelated.mp3");
        let changed = std::fs::read(&legacy).unwrap();
        let report = import(&state, &editor, &usb, false, true, false, false).unwrap();
        assert_eq!((report.histories, report.skipped), (0, 1));
        assert_eq!(imported_history_rows(&state, "Changed catalog path").len(), 0);
        assert_eq!(std::fs::read(legacy).unwrap(), changed);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn history_import_matches_manifest_unicode_aliases_for_the_same_file() {
        let dir = tempfile::tempdir().unwrap();
        let (state, usb) = history_import_fixture(dir.path());
        let one = write_history_sessions(&state, &usb, &[]);
        let wanted = rbl_db::fixture::track_id(1);
        let native = dir.path().join("Café.mp3");
        let alias = dir.path().join("Cafe\u{301}.mp3");
        let other_name = dir.path().join("Other.mp3");
        std::fs::write(&native, b"fixture audio").unwrap();
        // Also exercise the real metadata check on normalization-sensitive
        // filesystems, where both names have to be created explicitly.
        if !alias.try_exists().unwrap() {
            std::fs::hard_link(&native, &alias).unwrap();
        }
        std::fs::hard_link(&native, &other_name).unwrap();

        let directory = dir.path().join("Café");
        let directory_alias = dir.path().join("Cafe\u{301}");
        std::fs::create_dir(&directory).unwrap();
        if !directory_alias.try_exists().unwrap() {
            std::os::unix::fs::symlink(&directory, &directory_alias).unwrap();
        }

        let editor = crate::grid::GridEditor::at(state.backup_dir());
        for (name, desktop_path, receipt_path, expected) in [
            ("Unicode alias", native.clone(), alias, 1),
            ("Unrelated name", native, other_name, 0),
            ("Missing file", dir.path().join("Résumé.mp3"), dir.path().join("Re\u{301}sume\u{301}.mp3"), 0),
            ("Directory alias", directory, directory_alias, 0),
        ] {
            let writable = rbl_db::Library::open(state.location().unwrap(), rbl_db::OpenMode::ReadWrite).unwrap();
            assert_eq!(writable.connection().execute(
                "UPDATE djmdContent SET FolderPath=?1 WHERE ID=?2",
                [desktop_path.to_str().unwrap(), &wanted],
            ).unwrap(), 1);
            drop(writable);
            let legacy = legacy_history_catalog(&one, 0, 0, name, "/Contents/legacy-B.mp3");
            let manifest: rbl_export::Manifest = serde_json::from_value(serde_json::json!({
                "version": 2, "db_id": 0, "written": "generated", "tracks": [{
                    "export_id": 1, "library_id": wanted.parse::<u64>().unwrap(), "source": receipt_path,
                    "audio": "Contents/legacy-B.mp3", "anlz_dir": "", "size": 0, "modified": 0, "analysis": 0
                }]
            })).unwrap();
            manifest.save(&usb).unwrap();
            let legacy_bytes = std::fs::read(&legacy).unwrap();
            let report = import(&state, &editor, &usb, false, true, false, false).unwrap();
            assert_eq!((report.histories, report.skipped), (expected, 1 - expected),
                "{name}: {:?}", report.warnings);
            let rows = imported_history_rows(&state, name);
            assert_eq!(rows.len(), expected);
            assert_eq!(std::fs::read(&legacy).unwrap(), legacy_bytes);
            if expected == 1 {
                assert_eq!(rows[0].1, wanted);
                assert_eq!(import(&state, &editor, &usb, false, true, false, false).unwrap().histories, 0);
                assert_eq!(imported_history_rows(&state, name), rows);
            }
        }
    }

    /// Connection lifetime must not scale with the number of history sessions.
    /// Each session keeps its existing transaction, order and repeated plays.
    #[test]
    fn history_import_reuses_one_writer_for_all_eligible_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let (state, usb) = history_import_fixture(dir.path());
        let names: Vec<String> = (1..=33).map(|id| format!("Writer probe {id:02}")).collect();
        let sessions: Vec<_> = names.iter().enumerate().map(|(index, name)|
            (i64::try_from(index + 1).unwrap(), name.as_str(), &[1, 2, 1][..])).collect();
        let one = write_history_sessions(&state, &usb, &sessions);
        let usb_before = std::fs::read(&one).unwrap();
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        let opens = state.writer_opens();
        let report = import(&state, &editor, &usb, false, true, false, false).unwrap();
        let first_opens = state.writer_opens() - opens;
        assert_eq!((report.histories, report.skipped), (99, 0));
        let rows = || imported_history_rows(&state, "Writer probe %");
        let before_repeat = rows();
        assert_eq!(before_repeat.len(), 99);
        for session in before_repeat.chunks_exact(3) {
            assert_eq!(session.iter().map(|r| (r.1.clone(), r.2)).collect::<Vec<_>>(),
                vec![(rbl_db::fixture::track_id(0), 1), (rbl_db::fixture::track_id(1), 2), (rbl_db::fixture::track_id(0), 3)]);
        }
        let opens = state.writer_opens();
        let repeat = import(&state, &editor, &usb, false, true, false, false).unwrap();
        let repeat_opens = state.writer_opens() - opens;
        assert_eq!((repeat.histories, repeat.skipped), (0, 0));
        assert_eq!(rows(), before_repeat, "exact repeat preserves row identities, order and USNs");
        assert_eq!(std::fs::read(&one).unwrap(), usb_before, "import never rewrites its source USB");
        assert!(first_opens <= 1 && repeat_opens <= 1,
            "33 eligible sessions opened {first_opens} writers on first import and {repeat_opens} on exact repeat");
    }

    #[test]
    fn history_import_with_no_eligible_session_opens_no_writer() {
        let dir = tempfile::tempdir().unwrap();
        let (state, usb) = history_import_fixture(dir.path());
        let one = write_history_sessions(&state, &usb, &[(1, "Empty", &[]), (2, "Mixed", &[1, 4])]);
        let before = std::fs::read(&one).unwrap();
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        let opens = state.writer_opens();
        let report = import(&state, &editor, &usb, false, true, false, false).unwrap();
        assert_eq!(state.writer_opens(), opens);
        assert_eq!((report.histories, report.skipped), (0, 1));
        assert_eq!(report.warnings, vec!["History 'Mixed' contains tracks that could not be matched to this library; it was left on the USB.".to_owned()]);
        assert_eq!(imported_history_rows(&state, "%"), []);
        assert_eq!(std::fs::read(one).unwrap(), before);
    }

    #[test]
    fn history_import_skips_ambiguous_play_positions_but_accepts_gaps_and_repeats() {
        let dir = tempfile::tempdir().unwrap();
        let (state, usb) = history_import_fixture(dir.path());
        let one = write_history_sessions(&state, &usb, &[
            (1, "Repeated position", &[1, 1]),
            (2, "Missing position", &[1]),
            (3, "Valid gap", &[1, 2, 1]),
        ]);
        let db = rbl_onelibrary::playlists::open_read_write(&one).unwrap();
        db.execute_batch("UPDATE history_content SET sequenceNo=1 WHERE history_id=1;
            UPDATE history_content SET sequenceNo=NULL WHERE history_id=2;
            UPDATE history_content SET sequenceNo=sequenceNo*2 WHERE history_id=3;").unwrap();
        drop(db);
        let mut legacy = rbl_pdb::build::FileBuilder::new(4096);
        legacy.add_table(11, &[rbl_pdb::rows::simple_named_row(40, "Repeated position")]);
        let rows = [1_u32, 2].map(|position| {
            [1_u32, 40, position].into_iter().flat_map(u32::to_le_bytes).collect()
        });
        legacy.add_table(12, &rows);
        let pdb = one.with_file_name("export.pdb");
        let legacy_bytes = legacy.finish();
        std::fs::write(&pdb, &legacy_bytes).unwrap();
        let before = std::fs::read(&one).unwrap();
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        let play_counts = || state.read_db(|db| {
            let mut rows = db.connection().prepare("SELECT DJPlayCount FROM djmdContent ORDER BY ID")?;
            let counts = rows.query_map([], |row| row.get::<_, Option<i64>>(0))?.collect::<Result<Vec<_>, _>>()?;
            Ok(counts)
        }).unwrap();
        let initial_counts = play_counts();

        let inputs = rbl_export::snapshot::Snapshot::read_history_import(&usb).unwrap();
        let mirrored = &inputs[0];
        assert_eq!(mirrored.history.name, "Repeated position");
        assert!(!mirrored.source.has_ordered_ordinals());
        assert_eq!(mirrored.aliases.len(), 1);
        assert_eq!(mirrored.aliases[0].session_id, 40);
        assert!(mirrored.aliases[0].has_ordered_ordinals());
        let report = import(&state, &editor, &usb, false, true, false, false).unwrap();
        assert_eq!((report.histories, report.skipped), (3, 3));
        assert_eq!(report.ambiguous_history_order, ["Repeated position", "Missing position"]);
        assert_eq!(imported_history_rows(&state, "Repeated position"), []);
        assert_eq!(imported_history_rows(&state, "Missing position"), []);
        let rows = imported_history_rows(&state, "Valid gap");
        assert_eq!(rows.iter().map(|r| (r.1.clone(), r.2)).collect::<Vec<_>>(),
            [(rbl_db::fixture::track_id(0), 1), (rbl_db::fixture::track_id(1), 2), (rbl_db::fixture::track_id(0), 3)]);
        let repeat = import(&state, &editor, &usb, false, true, false, false).unwrap();
        assert_eq!((repeat.histories, repeat.skipped), (0, 3));
        assert_eq!(imported_history_rows(&state, "Valid gap"), rows);
        assert_eq!(play_counts(), initial_counts);
        assert_eq!(std::fs::read(one).unwrap(), before);
        assert_eq!(std::fs::read(pdb).unwrap(), legacy_bytes);
    }

    #[test]
    fn shared_history_writer_continues_after_a_history_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let (state, usb) = history_import_fixture(dir.path());
        write_history_sessions(&state, &usb, &[(1, "Alpha", &[1, 2, 1]), (2, "Beta", &[2])]);
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        assert_eq!(import(&state, &editor, &usb, false, true, false, false).unwrap().histories, 4);
        let alpha_initial = imported_history_rows(&state, "Alpha");
        let beta_initial = imported_history_rows(&state, "Beta");
        let one = write_history_sessions(&state, &usb, &[(1, "Alpha", &[1, 2, 1, 3]), (2, "Beta", &[2, 3])]);
        let source_before = std::fs::read(&one).unwrap();
        let opens = state.writer_opens();
        assert_eq!(import(&state, &editor, &usb, false, true, false, false).unwrap().histories, 2);
        assert_eq!(state.writer_opens() - opens, 1);
        let alpha_appended = imported_history_rows(&state, "Alpha");
        let beta_appended = imported_history_rows(&state, "Beta");
        assert_eq!(&alpha_appended[..3], alpha_initial.as_slice());
        assert_eq!(&beta_appended[..1], beta_initial.as_slice());
        assert_eq!(import(&state, &editor, &usb, false, true, false, false).unwrap().histories, 0);
        assert_eq!(imported_history_rows(&state, "Alpha"), alpha_appended);
        assert_eq!(imported_history_rows(&state, "Beta"), beta_appended);
        assert_eq!(std::fs::read(&one).unwrap(), source_before);
        write_history_sessions(&state, &usb, &[
            (1, "Alpha", &[1, 2, 1, 3, 2]), (2, "Beta", &[1, 3]), (3, "Gamma", &[3]),
        ]);
        let source_before = std::fs::read(&one).unwrap();
        let opens = state.writer_opens();
        let report = import(&state, &editor, &usb, false, true, false, false).unwrap();
        assert_eq!((report.histories, report.skipped), (2, 2));
        assert_eq!(report.warnings.len(), 1);
        assert!(report.warnings[0].starts_with("History 'Beta': "));
        assert!(report.warnings[0].contains("history changed"));
        assert_eq!(state.writer_opens() - opens, 1);
        let alpha_after = imported_history_rows(&state, "Alpha");
        assert_eq!(alpha_after.len(), 5);
        assert_eq!(&alpha_after[..4], alpha_appended.as_slice());
        assert_eq!(alpha_after[4].1, rbl_db::fixture::track_id(1));
        assert_eq!(imported_history_rows(&state, "Beta"), beta_appended);
        assert_eq!(imported_history_rows(&state, "Gamma")[0].1, rbl_db::fixture::track_id(2));
        assert_eq!(std::fs::read(one).unwrap(), source_before);
    }

    /// A library and a stick rekordbox wrote from it: every fixture track on
    /// the stick, with cues, under `OneLibrary` identity.
    fn library_and_stick(dir: &Path) -> (AppState, rbl_db::LibraryLocation, std::path::PathBuf, usize) {
        library_and_stick_with_first_analysis_directory(dir, "P000")
    }

    fn library_and_stick_with_first_analysis_directory(dir: &Path, first_analysis_directory: &str)
        -> (AppState, rbl_db::LibraryLocation, PathBuf, usize) {
        let location = rbl_db::fixture::build(dir, rbl_db::fixture::Shape::default()).unwrap();
        let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
        let (library, _) = rbl_index::load(&db).unwrap();
        let db_id = rbl_db::export_info::db_id(db.connection()).unwrap();
        let tracks = library.len();
        let state = AppState::with_backups(dir.join("backups"));
        state.set_library(library, false, db.schema().db_version, 0, location.clone());
        drop(db);
        let usb = dir.join("usb");
        let one = usb.join("PIONEER/rekordbox/exportLibrary.db");
        std::fs::create_dir_all(one.parent().unwrap()).unwrap();
        let mut builder = rbl_onelibrary::build::Builder::create(&one).unwrap();
        for index in 0..tracks {
            let content_id = i64::try_from(index + 1).unwrap();
            let analysis_directory = if index == 0 { first_analysis_directory } else { "P000" };
            let analysis = format!("/PIONEER/USBANLZ/{analysis_directory}/{content_id:08X}/ANLZ0000.DAT");
            let folder = usb.join(analysis.trim_start_matches('/')).parent().unwrap().to_path_buf();
            std::fs::create_dir_all(&folder).unwrap();
            write_stick(&folder, &[stick_cue(1, 2000, None, 22, "")]);
            builder.add_track(&rbl_onelibrary::build::Track {
                content_id, master_db_id: i64::try_from(db_id).unwrap(),
                master_content_id: rbl_db::fixture::track_id(index).parse().unwrap(),
                title: format!("Track {content_id}"), path: format!("/Contents/{content_id}.mp3"), analysis_path: analysis,
                ..Default::default()
            }).unwrap();
        }
        builder.finish("Playlist 1 HFS+", "2026-10-09", 0).unwrap();
        (state, location, usb, tracks)
    }

    #[test]
    fn cue_import_preserves_the_stored_local_dat_spelling() {
        check_stored_local_dat_spelling(false);
    }

    #[test]
    fn legacy_grid_import_preserves_the_stored_local_dat_spelling() {
        check_stored_local_dat_spelling(true);
    }

    fn check_stored_local_dat_spelling(legacy: bool) {
        let dir = tempfile::tempdir().unwrap();
        let (state, location, usb, _) = library_and_stick(dir.path());
        let id = rbl_db::fixture::track_id(0);
        let relative = state.write(|writer| writer.analysis_data_path_for(&id)).unwrap();
        let relative = Path::new(&relative).with_extension("dat");
        let relative = relative.to_str().unwrap();
        state.write(|writer| writer.register_analysis(&id, &rbl_db::write::AnalysisRegistration {
            bpm_x100: 12000, key: None, analysis_data_path: relative,
        })).unwrap();
        let target = rbl_anlz::resolve(&location.share_root, relative).unwrap();
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        let mut dat = rbl_anlz::AnlzBuilder::new();
        dat.path("/local.mp3").beat_grid(&[rbl_anlz::Beat { beat_number: 1, tempo_x100: 12000, time_ms: 100 }]).cue_lists(false);
        std::fs::write(&target, dat.finish()).unwrap();
        let decoy = target.with_extension("DAT");
        let distinct_spelling = !decoy.exists();
        let bad = b"separate file without a PMAI header";
        if distinct_spelling { std::fs::write(&decoy, bad).unwrap(); }

        let source = usb.join("PIONEER/USBANLZ/P000/00000001/ANLZ0000.DAT");
        if legacy { std::fs::remove_file(source.with_extension("EXT")).unwrap(); }
        let source_bytes = std::fs::read(&source).unwrap();
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        let report = import(&state, &editor, &usb, true, false, false, false).unwrap();
        assert_eq!(report.tracks, 1, "legacy={legacy}");
        let updated = rbl_anlz::Anlz::read(&target).unwrap();
        assert_eq!(updated.beat_grid().unwrap()[0].time_ms, 250);
        assert_eq!(updated.path().as_deref(), Some("/local.mp3"));
        assert_eq!(updated.legacy_cue_entries().is_empty(), legacy);
        assert_eq!(std::fs::read(&source).unwrap(), source_bytes);
        if distinct_spelling { assert_eq!(std::fs::read(&decoy).unwrap(), bad); }
    }

    /// A tampered library can store any `AnalysisDataPath`. The import must
    /// skip and report that track instead of writing where the path points.
    #[test]
    fn import_skips_a_stored_analysis_path_that_escapes_the_share_root() {
        let dir = tempfile::tempdir().unwrap();
        let (state, location, usb, _) = library_and_stick(dir.path());
        let outside = location.share_root.parent().unwrap().join("escaped");
        let hostile = "/../escaped/ANLZ0000.DAT";
        // A real ANLZ file waits where the hostile path points, so an
        // unguarded import would find it and rewrite it.
        std::fs::create_dir_all(&outside).unwrap();
        let canary = outside.join("ANLZ0000.DAT");
        let mut dat = rbl_anlz::AnlzBuilder::new();
        dat.path("/local.mp3").beat_grid(&[rbl_anlz::Beat { beat_number: 1, tempo_x100: 12000, time_ms: 100 }]).cue_lists(false);
        std::fs::write(&canary, dat.finish()).unwrap();
        let canary_before = std::fs::read(&canary).unwrap();
        rbl_db::fixture::set_analysis_path(&location, 0, hostile).unwrap();
        state.write(|writer| {
            writer.register_analysis(&rbl_db::fixture::track_id(0), &rbl_db::write::AnalysisRegistration {
                bpm_x100: 12000, key: None, analysis_data_path: hostile,
            })
        }).unwrap();
        // Everything beside the share root except the app's own backup folder.
        let beside_root = || {
            let mut names: Vec<_> = std::fs::read_dir(location.share_root.parent().unwrap()).unwrap()
                .map(|e| e.unwrap().file_name()).filter(|n| n != "backups").collect();
            names.sort();
            names
        };
        let beside_before = beside_root();
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        let report = import(&state, &editor, &usb, true, false, false, false).unwrap();
        assert_eq!(report.tracks, 0);
        assert!(report.skipped >= 1);
        assert_eq!(std::fs::read(&canary).unwrap(), canary_before, "the file outside the share root was rewritten");
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1, "files were created outside the share root");
        assert_eq!(beside_root(), beside_before);
    }

    #[test]
    fn cue_import_refuses_two_populated_roots_before_opening_the_library_writer() {
        use rusqlite::OptionalExtension;

        let dir = tempfile::tempdir().unwrap();
        let (state, usb) = history_import_fixture(dir.path());
        let location = state.location().unwrap();
        let target = local_analysis_for(&state, &location, 1).remove(0);
        let id = rbl_db::fixture::track_id(0);
        let db_id = state.read_db(|db| rbl_db::export_info::db_id(db.connection())).unwrap();
        std::fs::create_dir(&usb).unwrap();
        assert_eq!(library_trees(&usb).unwrap().len(), 0);
        for (name, cue_ms, grid_ms) in [("PIONEER", 2000, 250_u32), (".PIONEER", 3000, 750)] {
            let catalog = usb.join(name).join("rekordbox/exportLibrary.db");
            let analysis = format!("/{name}/USBANLZ/P000/00000001/ANLZ0000.DAT");
            let dat = usb.join(analysis.trim_start_matches('/'));
            std::fs::create_dir_all(catalog.parent().unwrap()).unwrap();
            std::fs::create_dir_all(dat.parent().unwrap()).unwrap();
            write_stick(dat.parent().unwrap(), &[stick_cue(1, cue_ms, None, 22, "")]);
            let mut file = rbl_anlz::Anlz::read(&dat).unwrap();
            let grid = file.sections.iter_mut().find(|section| section.tag.0 == *b"PQTZ").unwrap();
            grid.payload[4..8].copy_from_slice(&grid_ms.to_be_bytes());
            std::fs::write(dat, file.to_bytes()).unwrap();
            let mut builder = rbl_onelibrary::build::Builder::create(&catalog).unwrap();
            builder.add_track(&rbl_onelibrary::build::Track {
                content_id: 1, master_db_id: i64::try_from(db_id).unwrap(), master_content_id: id.parse().unwrap(),
                title: "Same track".into(), path: "/Contents/a.mp3".into(), analysis_path: analysis,
                ..Default::default()
            }).unwrap();
            builder.finish(name, "2026-11-30", 0).unwrap();
        }

        let read_cue = || state.read_db(|db| Ok(db.connection().query_row(
            "SELECT InMsec FROM djmdCue WHERE ContentID=?1 AND Kind=1 AND rb_local_deleted=0",
            [&id], |row| row.get::<_, i64>(0),
        ).optional()?)).unwrap();
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        let before = (read_cue(), std::fs::read(&target).unwrap(), state.writer_opens());
        let refused = import(&state, &editor, &usb, true, false, false, false);
        let after = (read_cue(), std::fs::read(&target).unwrap(), state.writer_opens());
        let after_grid = rbl_anlz::Anlz::read(&target).unwrap().beat_grid().unwrap()[0].time_ms;
        assert!(refused.is_err() && after == before,
            "two populated roots must refuse before writing; success={}, cue={:?}, grid={after_grid}, writer opens {} -> {}",
            refused.is_ok(), after.0, before.2, after.2);
        let error = refused.err().unwrap();
        assert!(error.message.contains("Both PIONEER and .PIONEER contain libraries"), "{error}");
        let history_error = import(&state, &editor, &usb, false, true, false, false).err().unwrap();
        assert!(history_error.message.contains("Could not read play history")
            && history_error.message.contains("Both PIONEER and .PIONEER contain libraries"), "{history_error}");
        let tree_error = library_trees(&usb).err().unwrap();
        assert!(tree_error.message.contains("Both PIONEER and .PIONEER contain libraries"), "{tree_error}");

        std::fs::rename(usb.join("PIONEER"), usb.join("separate-standard")).unwrap();
        assert_eq!(library_trees(&usb).unwrap().len(), 1);
        let imported = import(&state, &editor, &usb, true, false, false, false).unwrap();
        assert_eq!((imported.tracks, read_cue()), (1, Some(3000)));
        assert_eq!(rbl_anlz::Anlz::read(&target).unwrap().beat_grid().unwrap()[0].time_ms, 750);
    }

    #[test]
    fn cue_and_grid_import_find_a_usb_analysis_directory_in_another_case() {
        let dir = tempfile::tempdir().unwrap();
        let probe = dir.path().join("spelling-probe");
        std::fs::create_dir(&probe).unwrap();
        // Linux commonly distinguishes ordinary ASCII case. HFS+ has an
        // older case table that also distinguishes these Deseret letters.
        let (catalog_name, disk_name) = [("P001", "p001"), ("𐐀", "𐐨")].into_iter()
            .find(|(catalog, disk)| {
                std::fs::create_dir(probe.join(disk)).unwrap();
                !probe.join(catalog).exists()
            })
            .unwrap_or(("Exact", "Exact"));
        let (state, location, usb, _) = library_and_stick_with_first_analysis_directory(dir.path(), catalog_name);
        let local = local_analysis_for(&state, &location, 1).remove(0);
        let analysis_root = usb.join("PIONEER/USBANLZ");
        if catalog_name == disk_name {
            eprintln!("USB cue/grid exact-path control: this temp filesystem folds both test case pairs");
        } else {
            std::fs::rename(analysis_root.join(catalog_name), analysis_root.join(disk_name)).unwrap();
            assert!(!analysis_root.join(catalog_name).exists(), "the exact catalog directory must miss");
            eprintln!("USB cue/grid spelling-miss fixture: catalog {catalog_name:?}, on disk {disk_name:?}");
        }
        let dat = analysis_root.join(disk_name).join("00000001/ANLZ0000.DAT");
        let ext = dat.with_extension("EXT");
        let catalog = usb.join("PIONEER/rekordbox/exportLibrary.db");
        let source_bytes = [&dat, &ext, &catalog].map(|p| std::fs::read(p).unwrap());
        let editor = crate::grid::GridEditor::at(state.backup_dir());

        let report = import(&state, &editor, &usb, true, false, false, false).unwrap();
        assert_eq!(report.tracks, 1, "{catalog_name:?} -> {disk_name:?}: {report:?}");
        assert_eq!(report.warnings.len(), 0);
        assert_eq!(rbl_anlz::Anlz::read(&local).unwrap().beat_grid().unwrap()[0].time_ms, 250);
        let id = rbl_db::fixture::track_id(0);
        let cues: u32 = state.read_db(|db| Ok(db.connection().query_row(
            "SELECT COUNT(*) FROM djmdCue WHERE ContentID=?1 AND InMsec=2000 AND Kind=1 AND rb_local_deleted=0",
            [&id], |row| row.get(0))?)).unwrap();
        assert_eq!(cues, 1);
        assert_eq!([&dat, &ext, &catalog].map(|p| std::fs::read(p).unwrap()), source_bytes);
        let repeat = import(&state, &editor, &usb, true, false, false, false).unwrap();
        assert_eq!((repeat.tracks, repeat.unchanged), (0, 1));
    }

    #[test]
    fn a_missing_usb_analysis_file_does_not_block_other_cue_imports() {
        let dir = tempfile::tempdir().unwrap();
        let (state, location, usb, tracks) = library_and_stick(dir.path());
        let mut local = Vec::new();
        for index in 0..2 {
            let id = rbl_db::fixture::track_id(index);
            let relative = state.write(|w| w.analysis_data_path_for(&id)).unwrap();
            state.write(|w| w.register_analysis(&id, &rbl_db::write::AnalysisRegistration {
                bpm_x100: 12000, key: None, analysis_data_path: &relative,
            })).unwrap();
            let target = rbl_anlz::resolve(&location.share_root, &relative).unwrap();
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            let mut original = rbl_anlz::write::AnlzBuilder::new();
            original.path("/original.mp3").beat_grid(&[rbl_anlz::Beat { beat_number: 1, tempo_x100: 12000, time_ms: 0 }]).cue_lists(true);
            std::fs::write(&target, original.finish()).unwrap();
            local.push(target);
        }
        let missing = usb.join("PIONEER/USBANLZ/P000/00000001/ANLZ0000.DAT");
        std::fs::remove_file(&missing).unwrap();
        let before_missing = std::fs::read(&local[0]).unwrap();
        let usb_db = usb.join("PIONEER/rekordbox/exportLibrary.db");
        let before_usb_db = std::fs::read(&usb_db).unwrap();
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        let report = import(&state, &editor, &usb, true, false, false, false).unwrap();
        assert_eq!((report.tracks, report.skipped), (1, tracks - 1));
        assert_eq!(report.warnings.len(), 1);
        assert!(report.warnings[0].contains("analysis file is missing"));
        assert_eq!(std::fs::read(&local[0]).unwrap(), before_missing);
        assert_eq!(rbl_anlz::Anlz::read(&local[1]).unwrap().beat_grid().unwrap()[0].time_ms, 250);
        assert_eq!(std::fs::read(&usb_db).unwrap(), before_usb_db);
        let repeat = import(&state, &editor, &usb, true, false, false, false).unwrap();
        assert_eq!((repeat.tracks, repeat.unchanged, repeat.skipped), (0, 1, tracks - 1));
    }

    /// Importing cues reads two things from the library for each track on
    /// the stick, its analysis lock and its analysis path. Each used to open
    /// the library again, deriving its key every time (about 155 ms), so a
    /// stick of 20,000 tracks held the library's edit gate, and with it
    /// every analysis and every sync's preparation, for well over an hour
    /// (#284). Measured against one open on this machine, the whole import
    /// of the stick must cost a fraction of an open per track.
    #[test]
    fn importing_cues_does_not_reopen_the_library_for_every_track() {
        let dir = tempfile::tempdir().unwrap();
        let (state, location, usb, tracks) = library_and_stick(dir.path());
        assert!(tracks >= 40);
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        // Warm the shared handle and the writer, as an app that has loaded
        // the library has.
        import(&state, &editor, &usb, true, false, false, false).unwrap();
        let started = std::time::Instant::now();
        for _ in 0..3 {
            drop(rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadOnly).unwrap());
        }
        let one_open = started.elapsed() / 3;
        let started = std::time::Instant::now();
        let report = import(&state, &editor, &usb, true, false, false, false).unwrap();
        let elapsed = started.elapsed();
        // No local analysis files: each track is looked up, then skipped.
        assert_eq!((report.tracks, report.skipped), (0, tracks));
        assert!(
            elapsed < one_open * u32::try_from(tracks / 4).unwrap(),
            "{tracks} tracks took {elapsed:?}; one open of the library takes {one_open:?}",
        );
    }

    /// Gives each of the first `count` fixture tracks a local analysis file
    /// whose cues differ from the stick's, so importing has to rewrite it.
    fn local_analysis_for(state: &AppState, location: &rbl_db::LibraryLocation, count: usize) -> Vec<std::path::PathBuf> {
        (0..count).map(|index| {
            let id = rbl_db::fixture::track_id(index);
            let relative = state.write(|w| w.analysis_data_path_for(&id)).unwrap();
            state.write(|w| w.register_analysis(&id, &rbl_db::write::AnalysisRegistration {
                bpm_x100: 12000, key: None, analysis_data_path: &relative,
            })).unwrap();
            let target = rbl_anlz::resolve(&location.share_root, &relative).unwrap();
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            let mut original = rbl_anlz::write::AnlzBuilder::new();
            original.path("/original.mp3").beat_grid(&[rbl_anlz::Beat { beat_number: 1, tempo_x100: 12000, time_ms: 0 }]).cue_lists(true);
            std::fs::write(&target, original.finish()).unwrap();
            target
        }).collect()
    }

    /// A stick whose tracks all differ from the library used to cost two
    /// key derivations each (the writer's open and the journal's read), at
    /// about 60 ms apiece, and a journal's fsyncs on top: a stick of 14,000
    /// such tracks held the library for most of an hour and an import never
    /// finished (#794). The writer is opened once for each batch instead,
    /// and every track is still imported through its own journal.
    #[test]
    fn importing_changed_cues_opens_the_writer_once_per_batch() {
        let dir = tempfile::tempdir().unwrap();
        let (state, location, usb, tracks) = library_and_stick(dir.path());
        assert!(tracks >= 40);
        let local = local_analysis_for(&state, &location, tracks);
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        let opens = state.writer_opens();
        let report = import(&state, &editor, &usb, true, false, false, false).unwrap();
        assert_eq!((report.tracks, report.skipped, report.unchanged), (tracks, 0, 0));
        let opened = state.writer_opens() - opens;
        // One to check the library is writable, then one for each batch.
        assert!(opened <= 1 + u64::try_from(tracks.div_ceil(CUE_BATCH_TRACKS)).unwrap(), "{tracks} tracks opened the writer {opened} times");
        for path in &local {
            assert_eq!(rbl_anlz::Anlz::read(path).unwrap().beat_grid().unwrap()[0].time_ms, 250);
        }
        assert!(!state.backup_dir().join("analysis-journal").exists_with_entries(), "every journal was committed");
        let repeat = import(&state, &editor, &usb, true, false, false, false).unwrap();
        assert_eq!((repeat.tracks, repeat.unchanged), (0, tracks), "what the batches wrote matches the stick");
    }

    /// A track the library refuses part-way through a batch leaves each
    /// track whole: those edited before it keep their new files, it and the
    /// rest are put back, and no journal is left behind.
    #[test]
    fn malformed_later_track_prevents_every_batch_from_writing() {
        let dir = tempfile::tempdir().unwrap();
        let (state, location, usb, tracks) = library_and_stick(dir.path());
        assert!(tracks >= 40);
        let local = local_analysis_for(&state, &location, tracks);
        // A loop that ends before it starts is data the library refuses.
        let invalid = tracks - 5;
        write_stick(
            &usb.join(format!("PIONEER/USBANLZ/P000/{:08X}", invalid + 1)),
            &[stick_cue(2, 3000, Some(1000), 22, "")],
        );
        let before: Vec<Vec<u8>> = local.iter().map(|p| std::fs::read(p).unwrap()).collect();
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        // Grid edits made before the import must survive a preflight refusal
        // because no batch has changed any track yet.
        for index in 0..tracks { editor.seed_history(&rbl_db::fixture::track_id(index)); }
        assert!(import(&state, &editor, &usb, true, false, false, false).is_err());
        let mut imported = 0;
        for (index, path) in local.iter().enumerate() {
            let now = std::fs::read(path).unwrap();
            let id = rbl_db::fixture::track_id(index);
            let stick_cues = rbl_anlz::Anlz::read(&usb.join(format!("PIONEER/USBANLZ/P000/{:08X}/ANLZ0000.EXT", index + 1))).unwrap().cue_entries();
            let in_library = database_cues_match(&state, &id, &stick_cues).unwrap();
            // The file and the row agree: both imported, or both as they were.
            assert_eq!(stick_cues.len(), 1);
            assert_eq!(now != before[index], in_library, "track {index} has its file and its cues from different sides");
            // An imported track holds the stick's grid, so Undo over it is gone;
            // one the import never reached keeps its history.
            if in_library { assert!(!editor.has_history(&id), "a failed batch leaves no Undo over imported track {index}'s grid"); }
            imported += usize::from(in_library);
        }
        assert_eq!(imported, 0, "all tracks must pass preflight before any batch writes");
        assert!(!state.backup_dir().join("analysis-journal").exists_with_entries(), "no journal is left behind");
    }

    #[test]
    fn a_database_refusal_reconciles_every_journal_in_a_batch() {
        let dir = tempfile::tempdir().unwrap();
        let (state, location, usb, _) = library_and_stick(dir.path());
        let local = local_analysis_for(&state, &location, 3);
        let before: Vec<_> = local.iter().map(|p| std::fs::read(p).unwrap()).collect();
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        // Match the import caller: the writer's automatic recovery must not
        // run between publishing these journals and committing their rows.
        let _gate = state.edit_gate.lock();
        let _files = state.analysis_write.lock();
        let mut batch = Vec::new();
        for (index, target) in local.iter().enumerate() {
            let id = rbl_db::fixture::track_id(index);
            editor.seed_history(&id);
            let source = usb.join(format!("PIONEER/USBANLZ/P000/{:08X}/ANLZ0000", index + 1));
            let mut entries = rbl_anlz::Anlz::read(&source.with_extension("EXT")).unwrap().cue_entries();
            if index == 1 {
                entries[0].kind = 2;
                entries[0].time_ms = 3000;
                entries[0].loop_time_ms = 1000;
            }
            batch.push(PendingCues { id, identities: Vec::new(), payload: ImportPayload::Cues(entries), bpm: 12800,
                files: vec![(target.clone(), std::fs::read(source.with_extension("DAT")).unwrap())] });
        }
        assert!(apply_cue_batch(&state, &editor, &location, batch, &mut ImportReport::default()).is_err());
        assert_ne!(std::fs::read(&local[0]).unwrap(), before[0]);
        for (path, bytes) in local.iter().zip(&before).skip(1) { assert_eq!(&std::fs::read(path).unwrap(), bytes); }
        assert!(!editor.has_history(&rbl_db::fixture::track_id(0)));
        for index in 1..3 {
            assert!(editor.has_history(&rbl_db::fixture::track_id(index)), "a refused or unreached track keeps its prior Undo");
        }
        assert!(!state.backup_dir().join("analysis-journal").exists_with_entries());
    }

    /// An import that has to wait for the stick, while an export holds it,
    /// waits without the library's edit gate or analysis lock, so analysis
    /// and the next sync's preparation go on (#284).
    #[test]
    fn an_import_waiting_for_the_stick_holds_no_library_lock() {
        let dir = tempfile::tempdir().unwrap();
        let (state, _location, usb, _tracks) = library_and_stick(dir.path());
        let state = std::sync::Arc::new(state);
        let editor = std::sync::Arc::new(crate::grid::GridEditor::at(state.backup_dir()));
        // What an export holds for its whole run: the stick's write lock.
        let export = rbl_core::durable::Publication::new(&usb, ".rbxport-publication-284").unwrap();
        let (sent, finished) = std::sync::mpsc::channel();
        let worker = {
            let (state, editor, usb) = (std::sync::Arc::clone(&state), std::sync::Arc::clone(&editor), usb.clone());
            std::thread::spawn(move || {
                let result = import(&state, &editor, &usb, false, true, false, false);
                sent.send(()).unwrap();
                result
            })
        };
        // Long enough for the import to have reached the stick's lock.
        assert!(finished.recv_timeout(std::time::Duration::from_millis(300)).is_err(), "the import waits for the export");
        let other = {
            let state = std::sync::Arc::clone(&state);
            std::thread::spawn(move || state.edit_gate.try_lock().is_some() && state.analysis_write.try_lock().is_some())
        };
        assert!(other.join().unwrap(), "an analysis can take the library's locks while the import waits");
        drop(export);
        finished.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
        worker.join().unwrap().unwrap();
    }

    /// A player's `MYSETTING.DAT`: the 104-byte header, a 40-byte body and
    /// CRC-16/XMODEM over the body, as a rekordbox stick carries it.
    fn my_setting(body_byte: u8) -> Vec<u8> {
        let mut bytes = vec![0u8; 104];
        bytes[0] = 96;
        bytes[4..14].copy_from_slice(b"PIONEER DJ");
        bytes[100] = 40;
        bytes.extend([body_byte; 40]);
        let mut crc = 0u16;
        for byte in &bytes[104..] {
            crc ^= u16::from(*byte) << 8;
            for _ in 0..8 { crc = if crc & 0x8000 == 0 { crc << 1 } else { (crc << 1) ^ 0x1021 }; }
        }
        bytes.extend(crc.to_le_bytes());
        bytes.extend([0, 0]);
        bytes
    }

    #[test]
    fn imported_settings_land_where_export_reads_them() {
        let dir = tempfile::tempdir().unwrap();
        let location = rbl_db::fixture::build(dir.path(), rbl_db::fixture::Shape::default()).unwrap();
        let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
        let (library, _) = rbl_index::load(&db).unwrap();
        drop(db);
        let state = AppState::with_backups(dir.path().join("state/backups"));
        state.set_library(library, false, None, 0, location);
        let usb = dir.path().join("usb");
        std::fs::create_dir_all(usb.join("PIONEER")).unwrap();
        let file = my_setting(7);
        std::fs::write(usb.join("PIONEER/MYSETTING.DAT"), &file).unwrap();
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        let report = import(&state, &editor, &usb, false, false, true, false).unwrap();
        assert_eq!(report.settings, 1);
        // The folder the export reads from, for the same state directory.
        assert_eq!(settings_stash(state.backup_dir()), dir.path().join("state/usb-settings"));
        assert_eq!(std::fs::read(settings_stash(state.backup_dir()).join("MYSETTING.DAT")).unwrap(), file);
    }

    #[test]
    fn onelibrary_tree_is_read_without_a_legacy_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("PIONEER/rekordbox/exportLibrary.db");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut builder = rbl_onelibrary::build::Builder::create(&path).unwrap();
        builder.add_playlist(1, "Set", 0, 0).unwrap();
        builder.finish("USB", "2026-09-21", 0).unwrap();
        let trees = library_trees(dir.path()).unwrap();
        assert_eq!(trees.len(), 1);
        assert_eq!(trees[0].name, "OneLibrary");
        assert_eq!(trees[0].nodes[0].name, "Set");
    }

    #[test]
    fn invalid_settings_and_escaped_paths_are_rejected() {
        assert!(validate_settings("MYSETTING.DAT", &[0; 148]).is_err());
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("usb")).unwrap();
        std::fs::write(dir.path().join("outside"), b"x").unwrap();
        assert!(within(&dir.path().join("usb"), "../outside").is_err());
    }

    #[test]
    fn import_explains_an_interrupted_export_that_cannot_be_recovered() {
        let dir = tempfile::tempdir().unwrap();
        let usb = dir.path().join("usb");
        let journal = usb.join(".rbxport-publication");
        std::fs::create_dir_all(&journal).unwrap();
        std::fs::write(
            journal.join("publication.json"),
            br#"[{"path":"missing-track.wav","present":true}]"#,
        )
        .unwrap();
        let state = AppState::with_backups(dir.path().join("backups"));
        let editor = crate::grid::GridEditor::at(state.backup_dir());

        let error = import(&state, &editor, &usb, false, true, false, false).unwrap_err();
        assert!(error.message.contains("Could not recover an interrupted export"));
        assert!(error.message.contains("missing-track.wav"));
    }

    /// The pre-import recovery runs against the stick the import reserved:
    /// another disk that took over its mount path, or an empty path, is
    /// refused untouched, and the reserved stick still recovers (#662).
    #[test]
    fn import_recovery_refuses_a_replaced_mount_and_recovers_the_reserved_one() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::with_backups(dir.path().join("backups"));
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        crate::test_stick::refuses_a_replaced_mount_and_recovers_the_reserved_one(true, &|usb, volume| {
            // `settings` writes nothing else to the stick, so its tree is the evidence.
            match import_reserved(&state, &editor, usb, volume, false, false, true, false, rbl_devices::persistent_volume_id) {
                Err(error) if error.message.contains("Could not recover an interrupted export") => Err(error.message),
                // Recovery passed; the library-less state refuses later.
                _ => Ok(()),
            }
        });
    }

    #[test]
    fn preserved_zero_bpm_recovers_a_committed_prefix_after_later_import_refusal() {
        for requested_bpm in [12800_u16, 0] {
            let dir = tempfile::tempdir().unwrap();
            let (state, location, usb, _) = library_and_stick(dir.path());
            let local = local_analysis_for(&state, &location, 3);
            let before: Vec<_> = local.iter().map(|p| std::fs::read(p).unwrap()).collect();
            let editor = crate::grid::GridEditor::at(state.backup_dir());
            let _gate = state.edit_gate.lock();
            let _files = state.analysis_write.lock();
            let mut batch = Vec::new();
            let mut source_images = Vec::new();
            for (index, target) in local.iter().enumerate() {
                let id = rbl_db::fixture::track_id(index);
                editor.seed_history(&id);
                let source = usb.join(format!("PIONEER/USBANLZ/P000/{:08X}/ANLZ0000", index + 1));
                let mut dat = rbl_anlz::Anlz::read(&source.with_extension("DAT")).unwrap();
                if index == 0 {
                    let grid = dat.sections.iter_mut().find(|section| section.tag.0 == *b"PQTZ").unwrap();
                    grid.payload[2..4].copy_from_slice(&requested_bpm.to_be_bytes());
                    std::fs::write(source.with_extension("DAT"), dat.to_bytes()).unwrap();
                }
                let entries_file = rbl_anlz::Anlz::read(&source.with_extension("EXT")).unwrap();
                let mut entries = entries_file.cue_entries();
                if index == 1 {
                    // The existing later-row refusal leaves the first row
                    // committed before the production caller reconciles.
                    entries[0].kind = 2;
                    entries[0].time_ms = 3000;
                    entries[0].loop_time_ms = 1000;
                }
                for extension in ["DAT", "EXT"] {
                    let path = source.with_extension(extension);
                    source_images.push((path.clone(), std::fs::read(path).unwrap()));
                }
                batch.push(PendingCues { id, identities: Vec::new(), payload: ImportPayload::Cues(entries),
                    bpm: u32::from(dat.beat_grid().unwrap()[0].tempo_x100),
                    files: vec![(target.clone(), dat.to_bytes())] });
            }
            let error = apply_cue_batch(&state, &editor, &location, batch, &mut ImportReport::default()).unwrap_err();
            assert!(!error.full_message().contains("row changed outside"), "raw BPM {requested_bpm}: {}", error.full_message());
            assert!(error.full_message().contains("Invalid USB cue data"), "the original later-row refusal is retained");
            assert!(!state.backup_dir().join("analysis-journal").exists_with_entries(), "raw BPM {requested_bpm}: a committed prefix must reconcile: {error}");
            crate::file_journal::recover(state.backup_dir(), &location).unwrap();
            let expected_bpm = if requested_bpm == 0 { 12000 } else { u32::from(requested_bpm) };
            let actual_bpm: u32 = state.read_db(|db| Ok(db.connection().query_row(
                "SELECT BPM FROM djmdContent WHERE ID=?1", [rbl_db::fixture::track_id(0)], |row| row.get(0))?)).unwrap();
            assert_eq!(actual_bpm, expected_bpm, "the writer's zero-preserve behavior is unchanged");
            let first_entries = rbl_anlz::Anlz::read(&usb.join("PIONEER/USBANLZ/P000/00000001/ANLZ0000.EXT")).unwrap().cue_entries();
            assert!(database_cues_match(&state, &rbl_db::fixture::track_id(0), &first_entries).unwrap());
            assert_ne!(std::fs::read(&local[0]).unwrap(), before[0]);
            assert_eq!(rbl_anlz::Anlz::read(&local[0]).unwrap().beat_grid().unwrap()[0].tempo_x100, requested_bpm);
            for (path, image) in local.iter().zip(&before).skip(1) { assert_eq!(&std::fs::read(path).unwrap(), image); }
            assert!(!editor.has_history(&rbl_db::fixture::track_id(0)));
            for index in 1..3 { assert!(editor.has_history(&rbl_db::fixture::track_id(index))); }
            for (path, image) in source_images { assert_eq!(std::fs::read(path).unwrap(), image); }
        }
    }

    #[test]
    fn identical_zero_tempo_import_preserves_row_revision_and_grid_undo() {
        let dir = tempfile::tempdir().unwrap();
        let (state, location, usb, _) = library_and_stick(dir.path());
        let local = local_analysis_for(&state, &location, 1);
        let id = rbl_db::fixture::track_id(0);
        let source = usb.join("PIONEER/USBANLZ/P000/00000001/ANLZ0000.DAT");
        let mut dat = rbl_anlz::Anlz::read(&source).unwrap();
        let grid = dat.sections.iter_mut().find(|section| section.tag.0 == *b"PQTZ").unwrap();
        grid.payload[2..4].copy_from_slice(&0_u16.to_be_bytes());
        std::fs::write(&source, dat.to_bytes()).unwrap();
        let source_images = [source.clone(), source.with_extension("EXT")]
            .map(|path| (path.clone(), std::fs::read(path).unwrap()));
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        let import_cues = || import(&state, &editor, &usb, true, false, false, false).unwrap();
        let first = import_cues();
        assert_eq!(first.tracks, 1, "a changed grid and cues still import");
        let snapshot = || state.read_db(|db| Ok(db.connection().query_row(
            "SELECT BPM, COALESCE(rb_local_usn,0), CAST(COALESCE(AnalysisUpdated,'') AS TEXT) FROM djmdContent WHERE ID=?1",
            [&id], |row| Ok((row.get::<_, u32>(0)?, row.get::<_, i64>(1)?, row.get::<_, String>(2)?)))?)).unwrap();
        let before = snapshot();
        assert_eq!(before.0, 12000, "raw zero retains the writer's existing positive BPM");
        assert_eq!(rbl_anlz::Anlz::read(&local[0]).unwrap().beat_grid().unwrap()[0].tempo_x100, 0,
            "accepted zero-tempo source data is unchanged by this comparison fix");
        let local_images = [local[0].clone(), local[0].with_extension("EXT")]
            .map(|path| (path.clone(), std::fs::read(path).ok()));
        editor.seed_history(&id);
        let repeated = import_cues();
        assert_eq!((repeated.tracks, repeated.unchanged), (0, 1),
            "identical source must be a no-op: before={before:?}, after={:?}, Undo kept={}, files unchanged={}",
            snapshot(), editor.has_history(&id), local_images.iter().all(|(path, image)| std::fs::read(path).ok() == *image));
        assert_eq!(repeated.changed, Vec::<String>::new());
        assert_eq!(snapshot(), before, "the retained BPM does not create a row change");
        assert!(editor.has_history(&id), "an unchanged import preserves grid Undo");
        for (path, image) in local_images { assert_eq!(std::fs::read(path).ok(), image); }
        for (path, image) in source_images { assert_eq!(std::fs::read(path).unwrap(), image); }

        // A real grid change still imports with raw zero, then settles again.
        let old_time = dat.beat_grid().unwrap()[0].time_ms;
        dat.sections.iter_mut().find(|section| section.tag.0 == *b"PQTZ").unwrap()
            .payload[4..8].copy_from_slice(&(old_time + 125).to_be_bytes());
        let changed_source = dat.to_bytes();
        std::fs::write(&source, &changed_source).unwrap();
        let changed = import_cues();
        assert_eq!(changed.tracks, 1);
        assert_eq!(snapshot().0, before.0, "the positive BPM is still retained");
        assert!(!editor.has_history(&id), "a changed grid still retires its old Undo");
        assert_eq!(rbl_anlz::Anlz::read(&local[0]).unwrap().beat_grid().unwrap()[0].time_ms, old_time + 125);
        let changed_row = snapshot();
        editor.seed_history(&id);
        let settled = import_cues();
        assert_eq!((settled.tracks, settled.unchanged), (0, 1));
        assert_eq!(snapshot(), changed_row);
        assert!(editor.has_history(&id));
        assert_eq!(std::fs::read(source).unwrap(), changed_source);
    }

    // A valid legacy DAT is independent grid authority, not authority to
    // delete or reconstruct richer local cues omitted from that projection.
    fn legacy_dat_grid_only_case(raw_tempo: u16, legacy_companion: bool) {
        let dir = tempfile::tempdir().unwrap();
        let (state, location, usb, tracks) = library_and_stick(dir.path());
        let id = rbl_db::fixture::track_id(0);
        let relative = state.write(|w| w.analysis_data_path_for(&id)).unwrap();
        state.write(|w| w.register_analysis(&id, &rbl_db::write::AnalysisRegistration {
            bpm_x100: 12800, key: None, analysis_data_path: &relative,
        })).unwrap();
        let target = rbl_anlz::resolve(&location.share_root, &relative).unwrap();
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        let mut dat = rbl_anlz::AnlzBuilder::new();
        dat.path("/local-fixture.mp3").waveform_preview(b"PWAV", &[1, 2, 3])
            .beat_grid(&[rbl_anlz::Beat { beat_number: 1, tempo_x100: 12800, time_ms: 0 }]).cue_lists(false);
        std::fs::write(&target, dat.finish()).unwrap();
        let mut ext = rbl_anlz::AnlzBuilder::new();
        ext.path("/local-fixture.mp3").waveform_preview(b"PWV3", &[4, 5, 6]).cue_lists(true);
        std::fs::write(target.with_extension("EXT"), ext.finish()).unwrap();
        let source = usb.join("PIONEER/USBANLZ/P000/00000001/ANLZ0000.DAT");
        write_stick(source.parent().unwrap(), &[
            stick_cue(0, 1000, None, 0, "memory label"),
            stick_cue(1, 2000, None, 22, "A label"),
            stick_cue(6, 5000, Some(9000), 46, "E loop label"),
        ]);
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        let full = import(&state, &editor, &usb, true, false, false, false).unwrap();
        assert_eq!((full.tracks, full.skipped), (1, tracks - 1));
        let cue_rows = || state.write(|w| w.cue_rows(&id)).unwrap();
        let cues_before = cue_rows();
        let dat_before = rbl_anlz::Anlz::read(&target).unwrap();
        let ext_before = std::fs::read(target.with_extension("EXT")).unwrap();
        let snapshot = || state.read_db(|db| Ok(db.connection().query_row(
            "SELECT BPM, COALESCE(rb_local_usn,0), CAST(COALESCE(AnalysisUpdated,'') AS TEXT) FROM djmdContent WHERE ID=?1",
            [&id], |row| Ok((row.get::<_, u32>(0)?, row.get::<_, i64>(1)?, row.get::<_, String>(2)?)))?)).unwrap();
        let row_before = snapshot();
        let companion = source.with_extension("EXT");
        let legacy_ext = if legacy_companion {
            let mut ext = rbl_anlz::Anlz::read(&companion).unwrap();
            ext.sections.retain(|section| section.tag.0 != *b"PCO2");
            assert_eq!(ext.legacy_cue_entries().iter().map(|entry| entry.hot_cue).collect::<Vec<_>>(), [5]);
            let bytes = ext.to_bytes();
            std::fs::write(&companion, &bytes).unwrap();
            Some(bytes)
        } else {
            std::fs::remove_file(&companion).unwrap();
            None
        };
        let mut legacy = rbl_anlz::Anlz::read(&source).unwrap();
        let grid = legacy.sections.iter_mut().find(|section| section.tag.0 == *b"PQTZ").unwrap();
        grid.payload[2..4].copy_from_slice(&raw_tempo.to_be_bytes());
        grid.payload[4..8].copy_from_slice(&500_u32.to_be_bytes());
        grid.header[6..8].copy_from_slice(&(-37_i16).to_be_bytes());
        let legacy_bytes = legacy.to_bytes();
        std::fs::write(&source, &legacy_bytes).unwrap();
        assert!(legacy.section(b"PCO2").is_none());
        assert_eq!(legacy.legacy_cue_entries().len(), 2);
        let usb_database = usb.join("PIONEER/rekordbox/exportLibrary.db");
        let database_before = std::fs::read(&usb_database).unwrap();
        editor.seed_history(&id);
        let imported = import(&state, &editor, &usb, true, false, false, false).unwrap();
        assert_eq!(cue_rows(), cues_before, "every local cue ID/value must survive grid-only import");
        assert_eq!((imported.tracks, imported.skipped), (1, tracks - 1),
            "valid legacy DAT grid must not be skipped without modern cues");
        let after = rbl_anlz::Anlz::read(&target).unwrap();
        assert_eq!(after.section(b"PQTZ"), legacy.section(b"PQTZ"), "copy the exact grid including its signed offset");
        assert_eq!(after.sections.iter().filter(|s| s.is_cue_list()).collect::<Vec<_>>(),
            dat_before.sections.iter().filter(|s| s.is_cue_list()).collect::<Vec<_>>());
        assert_eq!(std::fs::read(target.with_extension("EXT")).unwrap(), ext_before);
        assert_eq!(snapshot().0, if raw_tempo == 0 { row_before.0 } else { u32::from(raw_tempo) });
        assert!(!editor.has_history(&id), "a changed grid retires its old Undo");
        assert!(!imported.warnings.is_empty(), "partial cue availability must be explicit");
        let changed_row = snapshot();
        let changed_dat = std::fs::read(&target).unwrap();
        editor.seed_history(&id);
        let repeated = import(&state, &editor, &usb, true, false, false, false).unwrap();
        assert_eq!((repeated.tracks, repeated.unchanged), (0, 1));
        assert!(editor.has_history(&id), "an identical import preserves Undo");
        assert_eq!(snapshot(), changed_row);
        assert_eq!(cue_rows(), cues_before);
        assert_eq!(std::fs::read(&target).unwrap(), changed_dat);
        assert_eq!(std::fs::read(target.with_extension("EXT")).unwrap(), ext_before);
        assert_eq!(std::fs::read(&source).unwrap(), legacy_bytes);
        assert_eq!(std::fs::read(&usb_database).unwrap(), database_before);
        if let Some(bytes) = legacy_ext {
            assert_eq!(std::fs::read(companion).unwrap(), bytes);
        } else {
            assert!(!companion.exists(), "import never creates files on USB");
        }
    }

    #[test]
    fn legacy_dat_grid_only_preserves_all_cue_identity_and_offset() {
        legacy_dat_grid_only_case(13000, false);
    }

    #[test]
    fn legacy_dat_grid_only_preserves_zero_tempo_and_noop() {
        legacy_dat_grid_only_case(0, false);
    }

    #[test]
    fn legacy_dat_grid_only_accepts_present_legacy_cue_lists() {
        legacy_dat_grid_only_case(13000, true);
    }

    #[allow(clippy::too_many_lines, reason = "one generated import checks framing, ordered publication, repair and repeat on the same library")]
    fn modern_import_grid_framing_case(incomplete: bool, raw_tempo: u16) {
        let dir = tempfile::tempdir().unwrap();
        let (state, location, usb, _) = library_and_stick(dir.path());
        let id = rbl_db::fixture::track_id(0);
        let target = local_analysis_for(&state, &location, 1).remove(0);
        let relative = state.write(|writer| writer.analysis_data_path_for(&id)).unwrap();
        state
            .write(|writer| {
                writer.register_analysis(
                    &id,
                    &rbl_db::write::AnalysisRegistration {
                        bpm_x100: 10830,
                        key: None,
                        analysis_data_path: &relative,
                    },
                )?;
                writer.add_cue(&id, 0, 3000).map(|_| ())
            })
            .unwrap();
        let beats: Vec<_> = (0..4)
            .map(|index| rbl_anlz::Beat {
                beat_number: index + 1,
                tempo_x100: 10830,
                time_ms: u32::from(index) * 554,
            })
            .collect();
        let local_cues = [stick_cue(0, 3000, None, 1, "local memory")];
        let mut dat = rbl_anlz::AnlzBuilder::new();
        dat.path("/original.mp3")
            .copy_section(&rbl_anlz::write::vbr_table_zero_section())
            .beat_grid(&beats)
            .waveform_preview(b"PWAV", &[1, 2, 3, 4])
            .waveform_preview(b"PWV2", &[9, 10]);
        for section in rbl_anlz::cues::sections(&local_cues, false) {
            dat.copy_section(&section);
        }
        std::fs::write(&target, dat.finish()).unwrap();
        let mut ext = rbl_anlz::AnlzBuilder::new();
        ext.path("/original.mp3").waveform_scroll(b"PWV3", 1, &[5, 6, 7, 8]);
        for section in rbl_anlz::cues::sections(&local_cues, true) {
            ext.copy_section(&section);
        }
        std::fs::write(target.with_extension("EXT"), ext.finish()).unwrap();
        let before_dat = std::fs::read(&target).unwrap();
        let before_ext = std::fs::read(target.with_extension("EXT")).unwrap();
        let before_cues = state.write(|writer| writer.cue_rows(&id)).unwrap();
        let source = usb.join("PIONEER/USBANLZ/P000/00000001/ANLZ0000.DAT");
        let mut source_dat = rbl_anlz::Anlz::read(&source).unwrap();
        let grid = source_dat
            .sections
            .iter_mut()
            .find(|section| section.tag.0 == *b"PQTZ")
            .unwrap();
        grid.payload[2..4].copy_from_slice(&raw_tempo.to_be_bytes());
        if incomplete {
            grid.header[8..12].copy_from_slice(&2_u32.to_be_bytes());
        }
        std::fs::write(&source, source_dat.to_bytes()).unwrap();
        let source_bytes = std::fs::read(&source).unwrap();
        let source_ext = std::fs::read(source.with_extension("EXT")).unwrap();
        assert!(
            rbl_anlz::parse(&source_ext).unwrap().section(b"PCO2").is_some(),
            "exercise complete modern cue import, not DAT-only fallback"
        );
        assert_eq!(
            source_dat.beat_grid().unwrap().len(),
            1,
            "the tolerant reader still decodes one positive-tempo beat"
        );
        assert_eq!(strict_import_grid(&source_dat).is_err(), incomplete);
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        let result = import(&state, &editor, &usb, true, false, false, false);
        let after_dat = rbl_anlz::Anlz::read(&target).unwrap();
        let after_ext = rbl_anlz::Anlz::read(&target.with_extension("EXT")).unwrap();
        let bpm = state
            .read_db(|db| {
                Ok(db
                    .connection()
                    .query_row("SELECT BPM FROM djmdContent WHERE ID=?1", [&id], |row| {
                        row.get::<_, u32>(0)
                    })?)
            })
            .unwrap();
        assert_eq!(bpm, 10830, "the positive collection BPM is independent of file framing");
        assert_eq!(
            after_dat.section(b"PWAV"),
            rbl_anlz::parse(&before_dat).unwrap().section(b"PWAV")
        );
        assert_eq!(
            after_ext.section(b"PWV3"),
            rbl_anlz::parse(&before_ext).unwrap().section(b"PWV3")
        );
        assert_eq!(std::fs::read(&source).unwrap(), source_bytes);
        assert_eq!(std::fs::read(source.with_extension("EXT")).unwrap(), source_ext);
        let tags = |file: &rbl_anlz::Anlz| {
            file.sections
                .iter()
                .map(|section| String::from_utf8_lossy(&section.tag.0).into_owned())
                .collect::<Vec<_>>()
        };
        if incomplete {
            assert!(
                result.is_err(),
                "a structurally incomplete modern USB grid must refuse before replacing a valid local grid"
            );
            assert_eq!(std::fs::read(&target).unwrap(), before_dat);
            assert_eq!(std::fs::read(target.with_extension("EXT")).unwrap(), before_ext);
            assert_eq!(state.write(|writer| writer.cue_rows(&id)).unwrap(), before_cues);
        } else {
            assert_eq!(result.unwrap().tracks, 1);
            assert_eq!(
                tags(&after_dat),
                tags(&rbl_anlz::parse(&before_dat).unwrap()),
                "normal cue import must retain canonical DAT section order"
            );
            assert_eq!(after_dat.section(b"PQTZ"), source_dat.section(b"PQTZ"));
            assert_ne!(state.write(|writer| writer.cue_rows(&id)).unwrap(), [] as [rbl_db::write::CueRow; 0]);
            // Simulate a file emitted by the previous importer: only PQTZ is
            // out of place; all current source cues/grid already match.
            let mut reordered = after_dat.clone();
            let slot = reordered
                .sections
                .iter()
                .position(|section| section.tag.0 == *b"PQTZ")
                .unwrap();
            let grid = reordered.sections.remove(slot);
            reordered.sections.push(grid);
            std::fs::write(&target, reordered.to_bytes()).unwrap();
            let mut timing = rbl_anlz::write::extended_grid_empty_section();
            timing.header[12..16].copy_from_slice(&((1_u32 << 16) | 0x2a4e).to_be_bytes());
            timing.header[16..20].copy_from_slice(&250_u32.to_be_bytes());
            timing.header[20..24].copy_from_slice(&((1_u32 << 16) | 0x2a4e).to_be_bytes());
            timing.header[24..28].copy_from_slice(&250_u32.to_be_bytes());
            timing.header[28..32].copy_from_slice(&1_u32.to_be_bytes());
            timing.header[32..36].copy_from_slice(&13051_u32.to_be_bytes());
            timing.payload = vec![0x12, 0x34];
            let mut preserved_ext = after_ext;
            preserved_ext.sections.push(timing);
            let preserved_ext = preserved_ext.to_bytes();
            std::fs::write(target.with_extension("EXT"), &preserved_ext).unwrap();
            let rows = state.write(|writer| writer.cue_rows(&id)).unwrap();
            assert_eq!(
                import(&state, &editor, &usb, true, false, false, false).unwrap().tracks,
                1,
                "an otherwise identical reimport repairs the prior DAT order"
            );
            assert_eq!(std::fs::read(&target).unwrap(), after_dat.to_bytes());
            assert_eq!(
                std::fs::read(target.with_extension("EXT")).unwrap(),
                preserved_ext,
                "physical DAT order repair must retain existing extended timing"
            );
            assert_eq!(state.write(|writer| writer.cue_rows(&id)).unwrap(), rows);
            assert_eq!(
                state
                    .read_db(|db| Ok(db.connection().query_row(
                        "SELECT BPM FROM djmdContent WHERE ID=?1",
                        [&id],
                        |row| row.get::<_, u32>(0),
                    )?))
                    .unwrap(),
                10830
            );
            let repeated = import(&state, &editor, &usb, true, false, false, false).unwrap();
            assert_eq!((repeated.tracks, repeated.unchanged), (0, 1));
            assert_eq!(std::fs::read(&target).unwrap(), after_dat.to_bytes());
            assert_eq!(std::fs::read(target.with_extension("EXT")).unwrap(), preserved_ext);
            assert_eq!(std::fs::read(&source).unwrap(), source_bytes);
            assert_eq!(std::fs::read(source.with_extension("EXT")).unwrap(), source_ext);
        }
    }

    #[test]
    fn modern_import_grid_framing_rejects_incomplete_source_before_writes() {
        modern_import_grid_framing_case(true, 10830);
    }

    #[test]
    fn modern_import_grid_framing_complete_source_still_imports() {
        modern_import_grid_framing_case(false, 10830);
    }

    #[test]
    fn modern_import_grid_framing_zero_tempo_order_repair_keeps_collection_bpm() {
        modern_import_grid_framing_case(false, 0);
    }
    fn legacy_grid_control_fixture(dir: &Path) -> (AppState, rbl_db::LibraryLocation, PathBuf, PathBuf, PathBuf) {
        let (state, location, usb, _) = library_and_stick(dir);
        let local = local_analysis_for(&state, &location, 1).remove(0);
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        assert_eq!(import(&state, &editor, &usb, true, false, false, false).unwrap().tracks, 1);
        let source = usb.join("PIONEER/USBANLZ/P000/00000001/ANLZ0000.DAT");
        std::fs::remove_file(source.with_extension("EXT")).unwrap();
        let mut dat = rbl_anlz::Anlz::read(&source).unwrap();
        dat.sections.iter_mut().find(|section| section.tag.0 == *b"PQTZ").unwrap().payload[4..8].copy_from_slice(&500_u32.to_be_bytes());
        std::fs::write(&source, dat.to_bytes()).unwrap();
        (state, location, usb, local, source)
    }

    #[test]
    fn legacy_dat_grid_only_rejects_malformed_before_any_track_writes() {
        for malformed in ["short_header", "short_payload", "trailing_payload", "duplicate", "overflow"] {
            let dir = tempfile::tempdir().unwrap();
            let (state, location, usb, _) = library_and_stick(dir.path());
            let local = local_analysis_for(&state, &location, 2);
            let before: Vec<_> = local.iter().map(|path| std::fs::read(path).unwrap()).collect();
            let editor = crate::grid::GridEditor::at(state.backup_dir());
            for index in 0..2 {
                editor.seed_history(&rbl_db::fixture::track_id(index));
                let source = usb.join(format!("PIONEER/USBANLZ/P000/{:08X}/ANLZ0000.DAT", index + 1));
                std::fs::remove_file(source.with_extension("EXT")).unwrap();
                if index == 0 { continue; }
                let mut dat = rbl_anlz::Anlz::read(&source).unwrap();
                let grid = dat.sections.iter_mut().find(|section| section.tag.0 == *b"PQTZ").unwrap();
                match malformed {
                    "short_header" => grid.header.truncate(8),
                    "short_payload" => { grid.payload.pop(); },
                    "trailing_payload" => grid.payload.push(0),
                    "overflow" => grid.header[8..12].copy_from_slice(&u32::MAX.to_be_bytes()),
                    "duplicate" => { let duplicate = grid.clone(); dat.sections.push(duplicate); },
                    _ => unreachable!(),
                }
                std::fs::write(source, dat.to_bytes()).unwrap();
            }
            let cues: Vec<_> = (0..2).map(|index| state.write(|w| w.cue_rows(&rbl_db::fixture::track_id(index))).unwrap()).collect();
            assert!(import(&state, &editor, &usb, true, false, false, false).is_err(), "{malformed}");
            for (index, (path, bytes)) in local.iter().zip(&before).enumerate() {
                assert_eq!(&std::fs::read(path).unwrap(), bytes, "{malformed}");
                assert_eq!(state.write(|w| w.cue_rows(&rbl_db::fixture::track_id(index))).unwrap(), cues[index]);
                assert!(editor.has_history(&rbl_db::fixture::track_id(index)));
            }
            assert!(!state.backup_dir().join("analysis-journal").exists_with_entries());
        }
    }

    fn legacy_ext_fixture(malformed_count: bool) -> Vec<u8> {
        let mut ext = rbl_anlz::AnlzBuilder::new();
        ext.path("/usb.mp3");
        for mut section in rbl_anlz::cues::sections(&[stick_cue(6, 500, None, 0, "")], true) {
            if section.tag.0 != *b"PCOB" { continue; }
            if malformed_count && !section.payload.is_empty() {
                section.header[6..8].copy_from_slice(&2_u16.to_be_bytes());
            }
            ext.copy_section(&section);
        }
        ext.finish()
    }

    #[test]
    fn legacy_dat_grid_only_does_not_fallback_for_unrecognized_or_invalid_companions() {
        for companion in ["empty", "corrupt", "directory", "mixed_case", "ambiguous", "bad_legacy_count"] {
            let dir = tempfile::tempdir().unwrap();
            let (state, _location, usb, local, source) = legacy_grid_control_fixture(dir.path());
            let before = std::fs::read(&local).unwrap();
            let id = rbl_db::fixture::track_id(0);
            let cues = state.write(|w| w.cue_rows(&id)).unwrap();
            let mut empty = rbl_anlz::AnlzBuilder::new(); empty.path("/usb.mp3");
            let empty = empty.finish();
            match companion {
                "empty" => std::fs::write(source.with_extension("EXT"), &empty).unwrap(),
                "corrupt" => std::fs::write(source.with_extension("EXT"), b"invalid").unwrap(),
                "bad_legacy_count" => std::fs::write(source.with_extension("EXT"), legacy_ext_fixture(true)).unwrap(),
                "directory" => std::fs::create_dir(source.with_extension("EXT")).unwrap(),
                "mixed_case" => std::fs::write(source.with_extension("eXt"), &empty).unwrap(),
                "ambiguous" => {
                    std::fs::write(source.with_extension("ext"), &empty).unwrap();
                    std::fs::write(source.with_extension("eXt"), &empty).unwrap();
                },
                _ => unreachable!(),
            }
            let editor = crate::grid::GridEditor::at(state.backup_dir());
            let result = import(&state, &editor, &usb, true, false, false, false);
            assert!(result.is_err() || result.unwrap().tracks == 0, "{companion}");
            assert_eq!(std::fs::read(&local).unwrap(), before, "{companion}");
            assert_eq!(state.write(|w| w.cue_rows(&id)).unwrap(), cues);
        }
    }

    #[cfg(unix)]
    #[test]
    fn legacy_dat_grid_only_refuses_dat_and_ext_aliases() {
        for alias in ["dat", "missing_ext", "legacy_ext"] {
            let dir = tempfile::tempdir().unwrap();
            let (state, _location, usb, local, source) = legacy_grid_control_fixture(dir.path());
            let before = std::fs::read(&local).unwrap();
            if alias == "legacy_ext" {
                let actual = source.with_file_name("actual.EXT");
                std::fs::write(&actual, legacy_ext_fixture(false)).unwrap();
                std::os::unix::fs::symlink(&actual, source.with_extension("EXT")).unwrap();
            } else if alias == "dat" {
                let actual = source.with_file_name("actual.DAT");
                std::fs::rename(&source, &actual).unwrap();
                std::os::unix::fs::symlink(&actual, &source).unwrap();
                // The named source has a present companion, but the actual
                // target's sibling is absent. Never infer absence from it.
                let mut ext = rbl_anlz::AnlzBuilder::new(); ext.path("/usb.mp3");
                std::fs::write(source.with_extension("EXT"), ext.finish()).unwrap();
            } else {
                std::os::unix::fs::symlink(source.with_file_name("missing.EXT"), source.with_extension("EXT")).unwrap();
            }
            let editor = crate::grid::GridEditor::at(state.backup_dir());
            let result = import(&state, &editor, &usb, true, false, false, false);
            assert!(result.is_err() || result.unwrap().tracks == 0);
            assert_eq!(std::fs::read(&local).unwrap(), before);
        }
    }

    #[cfg(unix)]
    #[test]
    fn usb_cue_import_reads_the_indexed_ext_next_to_a_dat_alias() {
        let dir = tempfile::tempdir().unwrap();
        let (state, location, usb, _) = library_and_stick(dir.path());
        let local = local_analysis_for(&state, &location, 1).remove(0);
        let source = usb.join("PIONEER/USBANLZ/P000/00000001/ANLZ0000.DAT");
        let ext = source.with_extension("EXT");
        let actual = source.with_file_name("actual.DAT");
        std::fs::rename(&source, &actual).unwrap();
        std::os::unix::fs::symlink(&actual, &source).unwrap();
        let db = usb.join("PIONEER/rekordbox/exportLibrary.db");
        let usb_before = (std::fs::read(&actual).unwrap(), std::fs::read(&ext).unwrap(), std::fs::read(&db).unwrap());
        let editor = crate::grid::GridEditor::at(state.backup_dir());

        let imported = import(&state, &editor, &usb, true, false, false, false).unwrap();
        assert_eq!(imported.tracks, 1);
        assert_eq!(rbl_anlz::Anlz::read(&local).unwrap().beat_grid().unwrap()[0].time_ms, 250);
        let id = rbl_db::fixture::track_id(0);
        let count: u32 = state.read_db(|db| Ok(db.connection().query_row(
            "SELECT COUNT(*) FROM djmdCue WHERE ContentID=?1 AND InMsec=2000 AND Kind=1 AND rb_local_deleted=0",
            [&id], |row| row.get(0))?)).unwrap();
        assert_eq!(count, 1, "the indexed EXT supplied the cue");
        let imported_local = std::fs::read(&local).unwrap();

        // A case variant remains the companion and the target DAT's sibling
        // must never supply cues for this catalog entry.
        let variant = ext.with_file_name("anlz0000.ext");
        std::fs::rename(&ext, &variant).unwrap();
        std::fs::write(actual.with_extension("EXT"), b"not the indexed EXT").unwrap();
        let repeat = import(&state, &editor, &usb, true, false, false, false).unwrap();
        assert_eq!((repeat.tracks, repeat.unchanged), (0, 1));
        assert_eq!(std::fs::read(&local).unwrap(), imported_local);
        assert_eq!((std::fs::read(&actual).unwrap(), std::fs::read(&variant).unwrap(), std::fs::read(&db).unwrap()), usb_before);

        // The exact companion may resolve through a link, but it must stay
        // on this USB even when its bytes would otherwise be valid.
        let outside = dir.path().join("outside.EXT");
        std::fs::rename(&variant, &outside).unwrap();
        std::os::unix::fs::symlink(outside, &ext).unwrap();
        let refused = import(&state, &editor, &usb, true, false, false, false).unwrap_err();
        assert!(refused.message.contains("File lies outside the USB device"));
        assert_eq!(std::fs::read(&local).unwrap(), imported_local);
    }

    #[test]
    fn legacy_dat_grid_only_honors_lock() {
        let dir = tempfile::tempdir().unwrap();
        let (state, _location, usb, local, _source) = legacy_grid_control_fixture(dir.path());
        let id = rbl_db::fixture::track_id(0);
        let before = std::fs::read(&local).unwrap();
        let cues = state.write(|w| w.cue_rows(&id)).unwrap();
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        state.write(|w| w.set_analysis_lock(&id, true)).unwrap();
        assert_eq!(import(&state, &editor, &usb, true, false, false, false).unwrap().tracks, 0);
        assert_eq!(std::fs::read(&local).unwrap(), before);
        state.write(|w| w.set_analysis_lock(&id, false)).unwrap();
        let report = import(&state, &editor, &usb, true, false, false, false).unwrap();
        assert_eq!(report.tracks, 1);
        assert_eq!(state.write(|w| w.cue_rows(&id)).unwrap(), cues);
    }

    #[test]
    fn legacy_dat_grid_only_cue_changes_are_not_import_authority() {
        let dir = tempfile::tempdir().unwrap();
        let (state, _location, usb, local, source) = legacy_grid_control_fixture(dir.path());
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        assert_eq!(import(&state, &editor, &usb, true, false, false, false).unwrap().tracks, 1);
        let before = std::fs::read(&local).unwrap();
        let id = rbl_db::fixture::track_id(0);
        let cues = state.write(|w| w.cue_rows(&id)).unwrap();
        let grid = rbl_anlz::Anlz::read(&source).unwrap().section(b"PQTZ").unwrap().clone();
        write_stick(source.parent().unwrap(), &[stick_cue(1, 9000, None, 0, "ignored legacy cue")]);
        std::fs::remove_file(source.with_extension("EXT")).unwrap();
        let mut changed = rbl_anlz::Anlz::read(&source).unwrap();
        changed.sections.retain(|section| section.tag.0 != *b"PQTZ"); changed.sections.push(grid);
        std::fs::write(source, changed.to_bytes()).unwrap();
        editor.seed_history(&id);
        let report = import(&state, &editor, &usb, true, false, false, false).unwrap();
        assert_eq!((report.tracks, report.unchanged), (0, 1));
        assert_eq!(std::fs::read(&local).unwrap(), before);
        assert_eq!(state.write(|w| w.cue_rows(&id)).unwrap(), cues);
        assert!(editor.has_history(&id));
    }

    #[test]
    fn legacy_dat_grid_only_yields_shared_analysis_to_complete_cue_import() {
        for grid_index in 0..2 {
            for grid_changed in [false, true] {
              for full_changed in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let (state, location, usb, _) = library_and_stick(dir.path());
                let local = local_analysis_for(&state, &location, 2);
                let editor = crate::grid::GridEditor::at(state.backup_dir());
                assert_eq!(import(&state, &editor, &usb, true, false, false, false).unwrap().tracks, 2);
                let relative = state.write(|w| w.analysis_data_path_for(&rbl_db::fixture::track_id(0))).unwrap();
                state.write(|w| w.register_analysis(&rbl_db::fixture::track_id(1), &rbl_db::write::AnalysisRegistration {
                    bpm_x100: 12800, key: None, analysis_data_path: &relative,
                })).unwrap();
                let full_index = 1 - grid_index;
                let full_source = usb.join(format!("PIONEER/USBANLZ/P000/{:08X}/ANLZ0000.DAT", full_index + 1));
                if full_changed { write_stick(full_source.parent().unwrap(), &[stick_cue(1, 9000, None, 22, "full import wins")]); }
                let mut full = rbl_anlz::Anlz::read(&full_source).unwrap();
                if full_changed {
                    full.sections.iter_mut().find(|section| section.tag.0 == *b"PQTZ").unwrap().payload[4..8].copy_from_slice(&700_u32.to_be_bytes());
                    std::fs::write(&full_source, full.to_bytes()).unwrap();
                }
                let grid_source = usb.join(format!("PIONEER/USBANLZ/P000/{:08X}/ANLZ0000.DAT", grid_index + 1));
                std::fs::remove_file(grid_source.with_extension("EXT")).unwrap();
                if grid_changed {
                    let mut grid = rbl_anlz::Anlz::read(&grid_source).unwrap();
                    grid.sections.iter_mut().find(|section| section.tag.0 == *b"PQTZ").unwrap().payload[4..8].copy_from_slice(&500_u32.to_be_bytes());
                    std::fs::write(grid_source, grid.to_bytes()).unwrap();
                }
                let grid_id = rbl_db::fixture::track_id(grid_index);
                let cues = state.write(|w| w.cue_rows(&grid_id)).unwrap();
                let report = import(&state, &editor, &usb, true, false, false, false).unwrap();
                assert_eq!((report.tracks, report.unchanged), if full_changed { (1, 0) } else { (0, 1) });
                let shared = rbl_anlz::Anlz::read(&local[0]).unwrap();
                assert_eq!(shared.section(b"PQTZ"), full.section(b"PQTZ"));
                assert_eq!(shared.legacy_cue_entries(), full.legacy_cue_entries());
                assert_eq!(state.write(|w| w.cue_rows(&grid_id)).unwrap(), cues);
                assert!(report.warnings.iter().any(|warning| warning.contains("conflicting import owners")));
              }
            }
        }
    }

    #[test]
    fn legacy_dat_grid_only_shared_grids_require_identical_images() {
        for identical in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (state, location, usb, _) = library_and_stick(dir.path());
            let local = local_analysis_for(&state, &location, 2);
            let editor = crate::grid::GridEditor::at(state.backup_dir());
            assert_eq!(import(&state, &editor, &usb, true, false, false, false).unwrap().tracks, 2);
            let relative = state.write(|w| w.analysis_data_path_for(&rbl_db::fixture::track_id(0))).unwrap();
            state.write(|w| w.register_analysis(&rbl_db::fixture::track_id(1), &rbl_db::write::AnalysisRegistration {
                bpm_x100: 12800, key: None, analysis_data_path: &relative,
            })).unwrap();
            let before = std::fs::read(&local[0]).unwrap();
            let cues: Vec<_> = (0..2).map(|index| state.write(|w| w.cue_rows(&rbl_db::fixture::track_id(index))).unwrap()).collect();
            for index in 0..2 {
                let id = rbl_db::fixture::track_id(index);
                state.write(|w| w.save_grid_revision(&id, 12800)).unwrap();
                let source = usb.join(format!("PIONEER/USBANLZ/P000/{:08X}/ANLZ0000.DAT", index + 1));
                std::fs::remove_file(source.with_extension("EXT")).unwrap();
                let mut dat = rbl_anlz::Anlz::read(&source).unwrap();
                let grid = dat.sections.iter_mut().find(|section| section.tag.0 == *b"PQTZ").unwrap();
                grid.payload[2..4].copy_from_slice(&13000_u16.to_be_bytes());
                grid.payload[4..8].copy_from_slice(&(if identical || index == 0 {500_u32} else {700_u32}).to_be_bytes());
                std::fs::write(source, dat.to_bytes()).unwrap();
            }
            let revisions = || (0..2).map(|index| state.read_db(|db| Ok(db.connection().query_row(
                "SELECT CAST(AnalysisUpdated AS TEXT) FROM djmdContent WHERE ID=?1", [rbl_db::fixture::track_id(index)], |row| row.get::<_,String>(0))?)).unwrap()).collect::<Vec<_>>();
            let before_revisions = revisions();
            let report = import(&state, &editor, &usb, true, false, false, false).unwrap();
            assert_eq!(report.tracks, if identical {2} else {0});
            for (before, after) in before_revisions.iter().zip(revisions()) {
                if identical { assert_eq!(after.encode_utf16().next(), before.encode_utf16().next().map(|unit| unit.wrapping_add(1))); }
                else { assert_eq!(*before, after); }
            }
            for (index, cue) in cues.iter().enumerate() {
                let id = rbl_db::fixture::track_id(index);
                assert_eq!(state.write(|w| w.cue_rows(&id)).unwrap(), *cue);
                let bpm = state.read_db(|db| Ok(db.connection().query_row("SELECT BPM FROM djmdContent WHERE ID=?1", [&id], |row| row.get::<_,u32>(0))?)).unwrap();
                assert_eq!(bpm, if identical {13000} else {12800});
            }
            if !identical { assert_eq!(std::fs::read(&local[0]).unwrap(), before); }
            assert!(!state.backup_dir().join("analysis-journal").exists_with_entries());
        }
    }

    #[test]
    fn legacy_dat_grid_only_journal_preserves_committed_prefix_and_nonnumeric_revision() {
        let dir = tempfile::tempdir().unwrap();
        let (state, location, _, _) = library_and_stick(dir.path());
        let local = local_analysis_for(&state, &location, 2);
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        let _gate = state.edit_gate.lock();
        let _files = state.analysis_write.lock();
        let id = rbl_db::fixture::track_id(0);
        // The actual grid writer advances the UTF-16 revision, not a decimal.
        for _ in 0..12 { state.write(|w| w.save_grid_revision(&id, 12000)).unwrap(); }
        let revision = || state.read_db(|db| Ok(db.connection().query_row("SELECT AnalysisUpdated FROM djmdContent WHERE ID=?1", [&id], |row| row.get::<_,String>(0))?)).unwrap();
        let previous_revision = revision();
        assert!(previous_revision.parse::<u64>().is_err());
        let relative = state.write(|w| w.analysis_data_path_for(&id)).unwrap();
        let old = std::fs::read(&local[0]).unwrap();
        let mut image = rbl_anlz::Anlz::read(&local[0]).unwrap();
        image.sections.iter_mut().find(|section| section.tag.0 == *b"PQTZ").unwrap().payload[4..8].copy_from_slice(&500_u32.to_be_bytes());
        image.sections.iter_mut().find(|section| section.tag.0 == *b"PQTZ").unwrap().payload[2..4].copy_from_slice(&0_u16.to_be_bytes());
        let image = image.to_bytes();
        editor.seed_history(&id);
        let first = PendingCues { id: id.clone(), identities: Vec::new(), payload: ImportPayload::Grid { expected_bpm: 12000, analysis_path: relative.clone() }, bpm: 12000, files: vec![(local[0].clone(), image.clone())] };
        let bad = rbl_anlz::CueEntry { hot_cue: 1, active_loop: false, kind: 2, time_ms: 3000, loop_time_ms: 1000, color_id: 0, comment: None, color_code: None, rgb: None };
        let second_id = rbl_db::fixture::track_id(1);
        state.write(|w| w.register_analysis(&second_id, &rbl_db::write::AnalysisRegistration {
            bpm_x100: 12000, key: None, analysis_data_path: &relative,
        })).unwrap();
        editor.seed_history(&second_id);
        let second_before = std::fs::read(&local[1]).unwrap();
        let second = PendingCues { id: second_id.clone(), identities: Vec::new(), payload: ImportPayload::Cues(vec![bad]), bpm: 12800, files: vec![(local[1].clone(), image.clone())] };
        let mut report = ImportReport::default();
        assert!(apply_cue_batch(&state, &editor, &location, vec![first, second], &mut report).is_err());
        assert_ne!(old, image);
        assert_eq!(std::fs::read(&local[0]).unwrap(), image);
        assert_ne!(revision(), previous_revision);
        assert_eq!(rbl_anlz::Anlz::read(&local[0]).unwrap().beat_grid().unwrap()[0].tempo_x100, 0);
        assert_eq!(state.read_db(|db| Ok(db.connection().query_row("SELECT BPM FROM djmdContent WHERE ID=?1", [&id], |row| row.get::<_,u32>(0))?)).unwrap(), 12000);
        assert_eq!(std::fs::read(&local[1]).unwrap(), second_before);
        assert!(!editor.has_history(&id));
        assert!(editor.has_history(&second_id));
        // The next same-file journal starts AFTER the committed first image,
        // as the caller's shared-path batch flush does. A rejected row CAS
        // restores that image, never the earlier generation.
        let conflict = PendingCues { id: second_id, identities: Vec::new(), payload: ImportPayload::Grid { expected_bpm: 9999, analysis_path: relative }, bpm: 12000, files: vec![(local[0].clone(), image.clone())] };
        assert!(apply_cue_batch(&state, &editor, &location, vec![conflict], &mut report).is_err());
        assert_eq!(std::fs::read(&local[0]).unwrap(), image);
        assert!(!state.backup_dir().join("analysis-journal").exists_with_entries());
    }

    #[test]
    fn legacy_dat_grid_only_clears_stale_pqt2_but_keeps_noop_extended_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let (state, _location, usb, local, _source) = legacy_grid_control_fixture(dir.path());
        let mut builder = rbl_anlz::AnlzBuilder::new();
        builder.path("/original.mp3").extended_grid_empty();
        for section in rbl_anlz::cues::sections(&[stick_cue(1, 2000, None, 22, "")], true) { builder.copy_section(&section); }
        let mut ext = rbl_anlz::parse(&builder.finish()).unwrap();
        let grid = ext.sections.iter_mut().find(|section| section.tag.0 == *b"PQT2").unwrap();
        grid.header[12..16].copy_from_slice(&((1_u32 << 16) | 0x3200).to_be_bytes());
        grid.header[16..20].copy_from_slice(&250_u32.to_be_bytes());
        grid.header[20..24].copy_from_slice(&((1_u32 << 16) | 0x3200).to_be_bytes());
        grid.header[24..28].copy_from_slice(&250_u32.to_be_bytes());
        grid.header[28..32].copy_from_slice(&1_u32.to_be_bytes());
        grid.header[32..36].copy_from_slice(&13051_u32.to_be_bytes());
        grid.payload = vec![0x12, 0x34];
        let before = ext.to_bytes();
        let path = local.with_extension("EXT");
        std::fs::write(&path, &before).unwrap();
        let id = rbl_db::fixture::track_id(0);
        let cues = state.write(|w| w.cue_rows(&id)).unwrap();
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        assert_eq!(import(&state, &editor, &usb, true, false, false, false).unwrap().tracks, 1);
        let cleared = rbl_anlz::Anlz::read(&path).unwrap();
        assert_eq!(cleared.section(b"PQT2").unwrap().payload, [] as [u8; 0]);
        assert_eq!(cleared.sections.iter().filter(|section| section.is_cue_list()).collect::<Vec<_>>(),
            ext.sections.iter().filter(|section| section.is_cue_list()).collect::<Vec<_>>());
        assert_eq!(state.write(|w| w.cue_rows(&id)).unwrap(), cues);
        // An identical DAT never empties a subsequently present local PQT2.
        std::fs::write(&path, &before).unwrap();
        editor.seed_history(&id);
        let repeat = import(&state, &editor, &usb, true, false, false, false).unwrap();
        assert_eq!((repeat.tracks, repeat.unchanged), (0, 1));
        assert_eq!(std::fs::read(path).unwrap(), before);
        assert!(editor.has_history(&id));
    }

    #[cfg(unix)]
    #[test]
    fn legacy_dat_grid_only_shared_filesystem_alias_preserves_complete_cues() {
        use std::os::unix::fs::MetadataExt;
        for directory in [true, false] {
            for grid_index in [1, 0] {
              for full_changed in [true, false] {
                let dir = tempfile::tempdir().unwrap();
                let (state, location, usb, _) = library_and_stick(dir.path());
                let local = local_analysis_for(&state, &location, 2);
                let editor = crate::grid::GridEditor::at(state.backup_dir());
                assert_eq!(import(&state, &editor, &usb, true, false, false, false).unwrap().tracks, 2);
                let real_relative = state.write(|w| w.analysis_data_path_for(&rbl_db::fixture::track_id(0))).unwrap();
                let alias = if directory {
                    let parent = location.share_root.join("grid-alias");
                    std::os::unix::fs::symlink(local[0].parent().unwrap(), &parent).unwrap();
                    parent.join(local[0].file_name().unwrap())
                } else {
                    let alias = location.share_root.join("grid-alias.DAT");
                    std::fs::hard_link(&local[0], &alias).unwrap();
                    alias
                };
                assert!(alias.canonicalize().unwrap().starts_with(location.share_root.canonicalize().unwrap()));
                let real_meta = std::fs::metadata(&local[0]).unwrap();
                let alias_meta = std::fs::metadata(&alias).unwrap();
                assert_eq!((real_meta.dev(), real_meta.ino()), (alias_meta.dev(), alias_meta.ino()));
                let alias_relative = format!("/{}", alias.strip_prefix(&location.share_root).unwrap().to_str().unwrap());
                let full_index = 1 - grid_index;
                for (index, relative) in [(full_index, &real_relative), (grid_index, &alias_relative)] {
                    state.write(|w| w.register_analysis(&rbl_db::fixture::track_id(index), &rbl_db::write::AnalysisRegistration {
                        bpm_x100: 12800, key: None, analysis_data_path: relative,
                    })).unwrap();
                }
                let full_source = usb.join(format!("PIONEER/USBANLZ/P000/{:08X}/ANLZ0000.DAT", full_index + 1));
                if full_changed { write_stick(full_source.parent().unwrap(), &[stick_cue(1, 9000, None, 22, "complete cue owner")]); }
                let full = rbl_anlz::Anlz::read(&full_source).unwrap();
                let grid_source = usb.join(format!("PIONEER/USBANLZ/P000/{:08X}/ANLZ0000.DAT", grid_index + 1));
                std::fs::remove_file(grid_source.with_extension("EXT")).unwrap();
                let mut grid = rbl_anlz::Anlz::read(&grid_source).unwrap();
                grid.sections.iter_mut().find(|section| section.tag.0 == *b"PQTZ").unwrap().payload[4..8].copy_from_slice(&500_u32.to_be_bytes());
                std::fs::write(grid_source, grid.to_bytes()).unwrap();
                let report = import(&state, &editor, &usb, true, false, false, false).unwrap();
                let actual = rbl_anlz::Anlz::read(&local[0]).unwrap();
                assert_eq!(actual.legacy_cue_entries(), full.legacy_cue_entries(), "complete cues must win through filesystem aliases");
                assert_eq!(actual.section(b"PQTZ"), full.section(b"PQTZ"));
                assert_eq!((report.tracks, report.unchanged), if full_changed { (1, 0) } else { (0, 1) });
              }
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn legacy_dat_grid_only_alias_journals_flush_with_captured_preflight_identity() {
        let dir = tempfile::tempdir().unwrap();
        let (state, location, _, _) = library_and_stick(dir.path());
        let local = local_analysis_for(&state, &location, 2);
        let first_id = rbl_db::fixture::track_id(0);
        let second_id = rbl_db::fixture::track_id(1);
        let relative = state.write(|w| w.analysis_data_path_for(&first_id)).unwrap();
        let alias_parent = location.share_root.join("journal-alias");
        std::os::unix::fs::symlink(local[0].parent().unwrap(), &alias_parent).unwrap();
        let alias = alias_parent.join(local[0].file_name().unwrap());
        let alias_relative = format!("/{}", alias.strip_prefix(&location.share_root).unwrap().to_str().unwrap());
        state.write(|w| w.register_analysis(&second_id, &rbl_db::write::AnalysisRegistration {
            bpm_x100: 12000, key: None, analysis_data_path: &alias_relative,
        })).unwrap();
        let key = |path: &Path| rbl_core::durable::file_identity(&std::fs::File::open(path).unwrap()).unwrap();
        let first_key = key(&local[0]);
        let second_key = key(&alias);
        assert_eq!(first_key, second_key);
        let mut image = rbl_anlz::Anlz::read(&local[0]).unwrap();
        image.sections.iter_mut().find(|section| section.tag.0 == *b"PQTZ").unwrap().payload[4..8].copy_from_slice(&500_u32.to_be_bytes());
        let image = image.to_bytes();
        let editor = crate::grid::GridEditor::at(state.backup_dir());
        editor.seed_history(&first_id); editor.seed_history(&second_id);
        let _gate = state.edit_gate.lock();
        let _files = state.analysis_write.lock();
        let first = PendingCues { id: first_id.clone(), identities: vec![first_key], payload: ImportPayload::Grid { expected_bpm: 12000, analysis_path: relative }, bpm: 12000, files: vec![(local[0].clone(), image.clone())] };
        let second = PendingCues { id: second_id.clone(), identities: vec![second_key], payload: ImportPayload::Grid { expected_bpm: 9999, analysis_path: alias_relative }, bpm: 12000, files: vec![(alias.clone(), image.clone())] };
        let mut pending = vec![first];
        assert!(pending_overlaps(&pending, &second), "actual alias identity must trigger the caller's batch flush");
        let mut report = ImportReport::default();
        apply_cue_batch(&state, &editor, &location, std::mem::take(&mut pending), &mut report).unwrap();
        assert_ne!(key(&alias), first_key, "atomic replacement changes the inode; do not recapture it for grouping");
        pending.push(second);
        assert!(apply_cue_batch(&state, &editor, &location, pending, &mut report).is_err());
        assert_eq!(std::fs::read(&local[0]).unwrap(), image);
        assert_eq!(std::fs::read(&alias).unwrap(), image);
        assert_eq!(report.changed, vec![first_id.clone()]);
        assert!(!editor.has_history(&first_id));
        assert!(editor.has_history(&second_id));
        assert!(!state.backup_dir().join("analysis-journal").exists_with_entries());
    }

}
