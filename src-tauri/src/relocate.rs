//! Missing files: the `[!]` a track whose file is gone shows in the
//! Collection, the Missing File Manager's list, Auto Relocate and Delete.
//!
//! [OBS rekordbox 7.2.14, Windows, chris-win11 2026-10-08, issue #201]
//! File › Display All Missing Files opens the Missing File Manager: every
//! track whose file is not there (36,444 of the rig's 38,733), with a
//! "N Track" count and Auto Relocate, Relocate, Delete and OK. The browser
//! checks the working path of a row when it is selected
//! (`BrowseBasicView::updateMissingStatus` @0x100321010 in 7.2.19 macOS,
//! see `rbl_db::track_path` and [`track_missing`]); this reads the same
//! path, the index's resolved `folder_path`, each time a page of rows is
//! fetched and again when one row is selected.
//!
//! Auto Relocate ([`auto_relocate`]) is rekordbox's
//! (`MissingFileTable::relocateSelectedFiles` with `SearchMode` 2, the
//! Auto Relocate button: `MissingFileComponent::buttonClicked` @0x1012a8dac;
//! the per-track search is its `$_0` @0x1012a9b54). [OBS rekordbox 7.2.19
//! macOS arm64, static, issue #201] For each missing track, in order:
//!
//! 1. The file the track's `rb_file_id` names on the volume its old path was
//!    on ([`by_file_id`]): a file moved anywhere on the same drive keeps that
//!    number, so it is found wherever it went. macOS and Windows.
//! 2. Otherwise the track's `FileNameL`, matched exactly, in the folders
//!    below, each walked through every subfolder ([`Walks`]); the first
//!    folder holding a file of that name ends the search, its first such file
//!    the answer. The folders, in order: the folder of the file the run last
//!    relocated a track to, then the Specified user folders that exist (when
//!    that box is ticked, `isSelectedAutoRelocateUserFolder`, default off),
//!    the Music folder, Movies/Videos and the Desktop where ticked (defaults
//!    on; bytes 0x1037bbacc..acf read by `SettingIF::isSelectedAutoRelocate*Folder`).
//!
//! A file found that is already a track in the collection is not taken
//! (`DatabaseIF::isCollectionSong`); rekordbox lists such files under "Track
//! exists in the collection" when it is done.
//!
//! Relocate over several tracks is rekordbox's too
//! ([`relocate_by_location`]): once one file has been chosen, the rest can
//! be looked for "using the location of this track".

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU32, Ordering};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tauri::{Manager, State};

use rbl_index::Library;

use crate::commands::{announce_history, blocking, recorded_edit, write_error, MAX_ROWS, RELOCATE_LABEL};
use crate::dto::{MissingTrackDto, MissingTracksDto};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::commands::Touched;
use crate::state::{AppState, LibraryEdit};

#[cfg(test)]
mod scan_tests;
#[cfg(test)]
mod repair_tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileState {
    Present,
    Missing,
    /// A migrated or disconnected drive may be relocated, but its
    /// absence alone never authorizes deleting a collection record.
    Offline,
    /// A failed metadata probe (including permission denied) is inconclusive.
    Unknown,
}

/// [OBS 7.2.11 macOS arm64] `getMissingTrack` @0x101a04874 skips streaming
/// protocols and tests `File::existsAsFile`. Require an absolute local path
/// before probing, including an imported Windows drive on a Mac and vice versa.
fn file_state(path: &Path) -> FileState {
    let Some(raw) = path.to_str() else { return FileState::Unknown };
    let drive = windows_drive_of(raw).filter(|_| matches!(raw.as_bytes().get(2), Some(b'/' | b'\\')));
    let unc = raw.starts_with(r"\\") || raw.starts_with("//");
    if !raw.starts_with('/') && drive.is_none() && !unc {
        return FileState::Unknown;
    }
    // A POSIX path on Windows is relative to the current drive. A miss
    // there says nothing about the original volume on the other machine.
    if (!cfg!(windows) && (drive.is_some() || unc))
        || (cfg!(windows) && raw.starts_with('/') && !unc)
    {
        return FileState::Offline;
    }
    // perf-ok: stat only, never open the media or hydrate a cloud placeholder.
    match path.metadata() {
        Ok(meta) if meta.is_file() => FileState::Present,
        Ok(_) => FileState::Missing,
        Err(error) if matches!(error.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => {
            // [ASSUME] A missing /Volumes/<name> or drive root is a
            // disconnected volume. Such a track can still be moved.
            let volume = raw.get(.."/Volumes/".len())
                .filter(|prefix| prefix.eq_ignore_ascii_case("/Volumes/"))
                .and_then(|prefix| raw[prefix.len()..].split('/').next());
            if volume.is_some_and(|name| !Path::new("/Volumes").join(name).is_dir())
                || drive.is_some_and(|letter| !Path::new(&windows_volume_root(letter)).is_dir())
                || unc
            {
                FileState::Offline
            } else {
                FileState::Missing
            }
        }
        Err(_) => FileState::Unknown,
    }
}

pub fn is_missing(path: &str) -> bool {
    is_missing_path(Path::new(path))
}

/// Whether the file is absent, including a disconnected media volume.
pub fn is_missing_path(path: &Path) -> bool {
    matches!(file_state(path), FileState::Missing | FileState::Offline)
}

/// Common check for the browser, manual picker, Auto and Delete.
pub(crate) fn row_missing(library: &Library, row: u32) -> bool {
    library.expects_local_file(row) && is_missing(&library.effective_path(row))
}

/// Whether a track's file is gone, looked at now; `None` for an id the
/// library does not hold.
///
/// [OBS rekordbox 7.2.19 macOS arm64, static, issue #682] The browser's
/// `[!]` is a flag on the track (bit `0x20` of `RowDataTrack+0x3f8`, read by
/// `browse::Status::isMissing` @0x1018a2e04), not a look at the disk each
/// time a row is drawn. `BrowseBasicView::changedSelectedRows` @0x100321688
/// looks again when exactly one row is selected: it calls
/// `BrowseBasicView::updateMissingStatus` @0x100321010 on that row, which
/// sets or clears the flag (`DatabaseIF::changeFileExistence`) from
/// `juce::File::existsAsFile` on the working path, then repaints the row
/// (`CustomListBox::repaintRow`). So a file that goes missing, or comes
/// back, while the list is up is shown once its row is selected. The
/// browser asks this then, since the rows it holds were read when their page
/// was fetched.
fn track_missing_in(library: &Library, track: &str) -> Option<bool> {
    library.row_of(track).map(|row| row_missing(library, row))
}

/// See [`track_missing_in`].
#[tauri::command]
pub async fn track_missing(state: State<'_, Arc<AppState>>, track: String) -> AppResult<Option<bool>> {
    let library = state.library()?;
    blocking("track_missing", move || Ok(track_missing_in(&library, &track))).await
}

/// rekordbox's `kPlayerOperateErrorLoadMissingFile` (global 0x1056c6b00,
/// set @0x1004d4004 in 7.2.19): the status bar's word when a deck is asked to
/// load a track whose file is gone.
pub const LOAD_MISSING_FILE: &str = "Load error. The file could not be found.";

/// The rows of every missing track, in the index's order.
fn scan(library: &Library) -> Vec<u32> {
    (0..library.len())
        .filter_map(|index| u32::try_from(index).ok())
        .filter(|&row| row_missing(library, row))
        .collect()
}

/// Pages and Select All always refer to the same ordered list. A new scan
/// gets a new token. A reload after one manual repair can renumber rows, so
/// actions translate the original IDs into the current index before use.
#[derive(Clone)]
pub struct MissingScan {
    library: Arc<Library>,
    rows: Arc<Vec<u32>>,
    members: Arc<HashSet<u32>>,
    owner: Option<String>,
    token: String,
}

impl MissingScan {
    fn new(library: Arc<Library>, rows: Vec<u32>, owner: Option<String>) -> Self {
        let members = Arc::new(rows.iter().copied().collect());
        Self { library, rows: Arc::new(rows), members, owner, token: uuid::Uuid::new_v4().to_string() }
    }
}

fn stale_scan() -> AppError {
    AppError::new(ErrorKind::Conflict, "The library or missing file list changed. Open the list again.")
}

fn held_scan(state: &AppState, library: &Arc<Library>, snapshot: &str) -> AppResult<MissingScan> {
    let (live, owner) = state.playlist_tree_snapshot()?;
    let scan = state.missing_scan.lock().clone().ok_or_else(stale_scan)?;
    if !Arc::ptr_eq(&live, library) || scan.token != snapshot || scan.owner != owner
        || (owner.is_none() && !Arc::ptr_eq(&scan.library, library))
    {
        return Err(stale_scan());
    }
    Ok(scan)
}

/// The writer checks a real installation at the time of writing, since
/// rekordbox can start or quit while this window stays open. A fixture
/// keeps the protection state supplied when it was loaded.
fn check_editable(state: &AppState) -> AppResult<()> {
    if state.summary().0 && !state.location()?.is_real_install {
        return Err(AppError::new(ErrorKind::ReadOnly, "Editing is locked while rekordbox is running."));
    }
    Ok(())
}

/// Repeat after acquiring the edit gate. A picker may stay open across
/// another library load, and a replaced master can reuse the same IDs.
pub(crate) fn check_snapshot(state: &AppState, library: &Arc<Library>, snapshot: Option<&str>) -> AppResult<()> {
    if let Some(token) = snapshot {
        held_scan(state, library, token)?;
    } else if !Arc::ptr_eq(&state.library()?, library) {
        return Err(stale_scan());
    }
    Ok(())
}

/// Puts `rows`, of `library`, in the order `last` had the same tracks in,
/// by track id since a reload can renumber rows. Tracks `last` did not list
/// follow, in index order.
fn keep_order_of(last: &MissingScan, library: &Library, rows: &mut [u32]) {
    let at: HashMap<u64, usize> = last
        .rows
        .iter()
        .enumerate()
        .filter_map(|(at, &row)| last.library.ids.get(row as usize).map(|&id| (id, at)))
        .collect();
    rows.sort_by_key(|&row| library.ids.get(row as usize).and_then(|id| at.get(id)).copied().unwrap_or(usize::MAX));
}

fn missing_dto(library: &Library, row: u32) -> MissingTrackDto {
    let index = row as usize;
    MissingTrackDto {
        id: library.ids.get(index).copied().unwrap_or(0).to_string(),
        title: library.title.get(index).to_owned(),
        artist: library.artist_name(row).to_owned(),
        album: library.album_name(row).to_owned(),
        path: library.effective_path(row).into_owned(),
    }
}

/// A page of the Missing File Manager's list.
///
/// `rescan` checks every track's file again, as opening the manager does;
/// otherwise the page comes from the last scan. `keep_order` makes such a
/// check keep the list's sorted order, for the check after a change made
/// from the manager.
#[tauri::command]
pub async fn missing_tracks<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    offset: u32,
    limit: u32,
    rescan: bool,
    keep_order: Option<bool>,
    snapshot: Option<String>,
) -> AppResult<MissingTracksDto> {
    let (library, owner) = state.playlist_tree_snapshot()?;
    let state = Arc::clone(&state);
    let wanted = limit.min(MAX_ROWS) as usize;
    let serial = rescan.then(|| state.missing_scan_serial.fetch_add(1, Ordering::Relaxed).wrapping_add(1));
    blocking("missing_tracks", move || {
        let held = if let Some(serial) = serial {
            let mut rows = scan(&library);
            let _gate = state.edit_gate.lock();
            check_snapshot(&state, &library, None)?;
            if state.missing_scan_serial.load(Ordering::Relaxed) != serial {
                return Err(stale_scan());
            }
            if keep_order.unwrap_or(false) {
                if let Some(last) = state.missing_scan.lock().as_ref().filter(|scan| scan.owner == owner) {
                    keep_order_of(last, &library, &mut rows);
                }
            }
            let fresh = MissingScan::new(library, rows, owner);
            *state.missing_scan.lock() = Some(fresh.clone());
            // A scan changes no database rows or edit history. Drop cached
            // browser pages so both newly lost and restored icons update.
            let _ = tauri::Emitter::emit(&app, "library:changed", state.invalidate_views());
            fresh
        } else {
            held_scan(&state, &library, snapshot.as_deref().ok_or_else(stale_scan)?)?
        };
        let tracks = held.rows.iter().skip(offset as usize).take(wanted)
            .map(|&row| missing_dto(&held.library, row)).collect();
        Ok(MissingTracksDto {
            snapshot: held.token,
            total: count(held.rows.len()),
            tracks,
        })
    })
    .await
}

/// A Missing File Manager column, by its heading.
///
/// [OBS rekordbox 7.2.19 static] `MissingFileTable`'s ctor (@0x1012a5404)
/// adds four columns, ids 1 to 4, all sortable (flags 0x1f).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MissingColumn {
    Title,
    Artist,
    Album,
    Location,
}

/// The collator rekordbox sorts the list with.
///
/// [OBS rekordbox 7.2.19 static] `ListSorter::setLocale` (@0x1012a9930),
/// called with two empty strings from `MissingFileTable::sortOrderChanged`,
/// takes `icu::Collator::createInstance(Locale("en_US"))`: ICU's defaults,
/// tertiary strength, no numeric ordering. English has no tailoring, so
/// this is the CLDR root order.
fn collator() -> AppResult<icu_collator::CollatorBorrowed<'static>> {
    icu_collator::CollatorBorrowed::try_new(
        icu_locale_core::locale!("en-US").into(),
        icu_collator::options::CollatorOptions::default(),
    )
    .map_err(|error| AppError::internal(format!("the en-US collator for the Missing File Manager sort: {error}")))
}

/// `rows` sorted the way a click on `column`'s heading sorts rekordbox's
/// Missing File Manager.
///
/// [OBS rekordbox 7.2.19 static] `MissingFileTable::sortOrderChanged`
/// (@0x1012a7c3c) builds a `ListSorter` (@0x1012a94c4) and stable-sorts the
/// list **as it stands** (`OwnedArray::sort(sorter, true)`), so each sort
/// starts from the last. The sorter compares through a chain that stops at
/// the first non-zero answer:
///
/// | Column | Chain |
/// |---|---|
/// | Track Title | title |
/// | artist | artist, album, disc number, track number |
/// | album | album, disc number, track number |
/// | location | path |
///
/// Text goes through [`collator`]; the disc (`u16`) and track numbers are
/// subtracted. The chain ends in `compareEnd` (@0x1012a9618), which answers
/// -1, not 0, and the answer is multiplied by +1 forwards and -1 backwards
/// (`[sorter+0xa8]`, `mul` @0x1012aadf0). So rows equal on every key compare
/// as "the later is less" forwards, and libc++'s stable sort then reverses
/// them; backwards they compare "not less" and keep their order. That is
/// what this does, with each row's place as the last key.
fn sorted_rows(library: &Library, rows: &[u32], column: MissingColumn, forwards: bool) -> AppResult<Vec<u32>> {
    let collator = collator()?;
    let text = |a: &str, b: &str| collator.compare(a, b);
    let disc = |row: u32| library.disc_no.get(row as usize).copied().unwrap_or(0);
    let track = |row: u32| library.track_number.get(row as usize).copied().unwrap_or(0);
    let album = |a: u32, b: u32| {
        text(library.album_name(a), library.album_name(b))
            .then_with(|| disc(a).cmp(&disc(b)))
            .then_with(|| track(a).cmp(&track(b)))
    };
    let keys = |a: u32, b: u32| match column {
        MissingColumn::Title => text(library.title.get(a as usize), library.title.get(b as usize)),
        MissingColumn::Artist => text(library.artist_name(a), library.artist_name(b)).then_with(|| album(a, b)),
        MissingColumn::Album => album(a, b),
        MissingColumn::Location => text(library.folder_path.get(a as usize), library.folder_path.get(b as usize)),
    };
    let mut placed: Vec<(usize, u32)> = rows.iter().copied().enumerate().collect();
    placed.sort_by(|&(at_a, a), &(at_b, b)| {
        if forwards {
            keys(a, b).then(at_b.cmp(&at_a))
        } else {
            keys(b, a).then(at_a.cmp(&at_b))
        }
    });
    Ok(placed.into_iter().map(|(_, row)| row).collect())
}

/// A click on a Missing File Manager column heading: the list, as it
/// stands, sorted by that column, forwards or backwards. See [`sorted_rows`].
#[tauri::command]
pub async fn sort_missing_tracks(
    state: State<'_, Arc<AppState>>,
    column: MissingColumn,
    forwards: bool,
    snapshot: Option<String>,
) -> AppResult<()> {
    let library = state.library()?;
    let state = Arc::clone(&state);
    blocking("sort_missing_tracks", move || {
        let scan = held_scan(&state, &library, snapshot.as_deref().ok_or_else(stale_scan)?)?;
        let sorted = sorted_rows(&scan.library, &scan.rows, column, forwards)?;
        let mut held = state.missing_scan.lock();
        let current = held.as_mut().filter(|held| Arc::ptr_eq(&held.rows, &scan.rows)).ok_or_else(stale_scan)?;
        current.rows = Arc::new(sorted);
        Ok(())
    })
    .await
}

/// A browser selection can outlive a chooser or wait in the job queue.
/// Freeze just its missing members before showing dialogs. A newer scan
/// invalidates this one, exactly as reopening the manager would.
#[tauri::command]
pub async fn begin_browser_relocation(
    state: State<'_, Arc<AppState>>, tracks: Vec<String>, context: String,
) -> AppResult<String> {
    let (library, owner) = state.playlist_tree_snapshot()?;
    if owner.as_ref() != Some(&context) {
        return Err(stale_scan());
    }
    check_editable(&state)?;
    let state = Arc::clone(&state);
    let serial = state.missing_scan_serial.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    blocking("begin_browser_relocation", move || {
        let rows = chosen(&state, &library, Some(&tracks), None)?;
        let _gate = state.edit_gate.lock();
        check_snapshot(&state, &library, None)?;
        if state.missing_scan_serial.load(Ordering::Relaxed) != serial {
            return Err(stale_scan());
        }
        let scan = MissingScan::new(library, rows, owner);
        let token = scan.token.clone();
        *state.missing_scan.lock() = Some(scan);
        Ok(token)
    }).await
}

/// Only an existing snapshot can request Select All. Browsing commands
/// may also probe explicit IDs before creating a snapshot.
pub(crate) fn chosen(
    state: &AppState, library: &Arc<Library>, tracks: Option<&[String]>, snapshot: Option<&str>,
) -> AppResult<Vec<u32>> {
    let mut rows = selection(state, library, tracks, snapshot)?;
    rows.retain(|&row| row_missing(library, row));
    Ok(rows)
}

// Resolve the frozen IDs without touching the filesystem. The batch
// commands must be able to stop between potentially slow file checks.
fn selection(
    state: &AppState, library: &Arc<Library>, tracks: Option<&[String]>, snapshot: Option<&str>,
) -> AppResult<Vec<u32>> {
    let held = snapshot.map(|token| held_scan(state, library, token)).transpose()?;
    let mut seen = HashSet::new();
    let mut selected = Vec::new();
    let mut add = |id: u64| {
        if !seen.insert(id) { return; }
        let Some(row) = library.row_of_id(id) else { return };
        if let Some(scan) = &held {
            let Some(old) = scan.library.row_of_id(id) else { return };
            if !scan.members.contains(&old)
                || !scan.library.same_location_as(old, library, row)
            {
                return;
            }
        }
        selected.push(row);
    };
    if let Some(ids) = tracks {
        for id in ids.iter().filter_map(|id| id.parse().ok()) { add(id); }
    } else {
        let scan = held.as_ref().ok_or_else(stale_scan)?;
        for &row in scan.rows.iter() {
            if let Some(&id) = scan.library.ids.get(row as usize) { add(id); }
        }
    }
    Ok(selected)
}

fn search_rows(
    state: &AppState, library: &Arc<Library>, tracks: Option<&[String]>, snapshot: Option<&str>,
    walks: &mut Walks,
) -> AppResult<(Vec<u32>, usize)> {
    let rows = selection(state, library, tracks, snapshot)?;
    let mut pending = rows.len();
    let mut missing = Vec::with_capacity(pending);
    for row in rows {
        if walks.cancelled() { break; }
        let path = library.effective_path(row);
        walks.start_track(0, Path::new(path.as_ref()));
        if library.expects_local_file(row) && is_missing(&path) { missing.push(row); }
        pending -= 1;
    }
    let total = missing.len() + pending;
    Ok((missing, total))
}

/// Outcome of a picker, location or Auto repair.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RelocateReportDto {
    pub relocated: u32,
    pub cancelled: bool,
    pub unsearched: u32,
    pub inaccessible: u32,
    pub unsupported: Vec<String>,
    pub google_drive_notice: bool,
    /// Missing tracks for which nothing was found.
    pub unresolved: u32,
    /// Files found that are already tracks in the collection, so were not
    /// taken: rekordbox's "Track exists in the collection" list, its first
    /// [`IN_COLLECTION_LISTED`] paths.
    pub in_collection: Vec<String>,
    /// How many such files there were in all.
    pub in_collection_total: u32,
}

/// [OBS rekordbox 7.2.19 static, `relocateSelectedFiles` @0x1012a6e64] The
/// "Track exists in the collection" list shows the first 1000 paths, then
/// "and more...".
const IN_COLLECTION_LISTED: usize = 1000;

mod search;
use search::{Run, Walks};

/// The file a track's `rb_file_id` names on the volume its old path was on,
/// or `None`.
///
/// [OBS rekordbox 7.2.19 macOS arm64, static] `common::getFilePathFromID`
/// @0x101e42610: nothing for id 0; climbs from the old path's folder to the
/// nearest one that exists, and gives up if that is `/Volumes` (the drive is
/// not there); asks that folder's file system type and goes on only for
/// `apfs` or `hfs`; then resolves `/.vol/<NSFileSystemNumber>/<id>`.
/// `$_0` @0x1012a9bac..0x1012a9c78 then refuses an answer still under
/// `/.vol/` or containing `/.Trash/`, or without a playable extension
/// (`hasFileExtension`).
///
/// [OBS rekordbox 7.2.14 Windows, static, issue #201] The step exists there
/// too, with the NTFS file index in place of the inode: the function at
/// 0x141d1e720 opens the drive of the old path, calls `OpenFileById`
/// (`FileIdType`) and reads `GetFileInformationByHandleEx(FileNameInfo)`; its
/// caller at 0x1419385a0 refuses `/$Recycle.Bin/` where macOS refuses
/// `/.Trash/`. See [`refused_by_id`] and `volfs::path_of`. Whether a file
/// moved and renamed on a real NTFS volume is found this way is not observed
/// here (native Windows acceptance outstanding).
fn by_file_id(old: &str, file_id: u64, playable: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let found = volfs::path_of(Path::new(old), file_id)?;
    if refused_by_id(&found.to_string_lossy()) {
        return None;
    }
    // perf-ok: one `stat`, under `blocking`.
    (playable(&found) && found.is_file()).then_some(found)
}

/// Whether an id lookup's answer is one rekordbox throws away: still under
/// volfs' `/.vol/`, or in the macOS trash or the Windows recycle bin
/// (`/.Trash/`, `/$Recycle.Bin/`).
///
/// [ASSUME] the Windows check is case-insensitive and sees `\` as `/`, as
/// NTFS does; the bin's folder is always spelled `$Recycle.Bin`.
fn refused_by_id(found: &str) -> bool {
    if found.starts_with("/.vol/") || found.contains("/.Trash/") {
        return true;
    }
    found.replace('\\', "/").to_lowercase().contains("/$recycle.bin/")
}

/// [OBS 7.2.19 macOS static, 0x105510d68] The ID filter includes video and rbsc.
fn playable(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else { return false };
    matches!(ext.to_ascii_lowercase().as_str(),
        "mp3" | "mp4" | "m4a" | "wav" | "aif" | "aiff" | "flac" | "fla" |
        "avi" | "mpg" | "mpeg" | "mov" | "m4v" | "rbsc")
}

#[cfg(target_os = "macos")]
#[allow(
    unsafe_code,
    reason = "statfs and F_GETPATH are only reachable through libc; buffers are sized for the calls and the descriptor is owned by a File"
)]
mod volfs {
    use std::ffi::{CStr, CString};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::io::AsRawFd;
    use std::path::{Path, PathBuf};

    pub(super) fn path_of(old: &Path, file_id: u64) -> Option<PathBuf> {
        if file_id == 0 {
            return None;
        }
        // perf-ok: a `stat` per folder climbed, under `blocking`.
        let mut dir = old.parent()?;
        while !dir.exists() {
            dir = dir.parent()?;
        }
        if dir == Path::new("/Volumes") {
            return None;
        }
        let kind = fs_type(dir)?;
        if kind != "apfs" && kind != "hfs" {
            return None;
        }
        let device = std::fs::metadata(dir).ok()?.dev();
        // `%lld/%lld` of two `long long`s, as rekordbox formats them.
        let id = i64::from_ne_bytes(file_id.to_ne_bytes());
        let vol = PathBuf::from(format!("/.vol/{device}/{id}"));
        real_path(&vol)
    }

    /// `f_fstypename` of the file system `dir` is on.
    fn fs_type(dir: &Path) -> Option<String> {
        let c = CString::new(dir.as_os_str().as_bytes()).ok()?;
        let mut info: libc::statfs = unsafe { std::mem::zeroed() };
        // SAFETY: `c` is a NUL-terminated path alive for the call and `info`
        // is a writable `statfs`.
        if unsafe { libc::statfs(c.as_ptr(), &raw mut info) } != 0 {
            return None;
        }
        // SAFETY: the kernel NUL-terminates `f_fstypename` within its array.
        let name = unsafe { CStr::from_ptr(info.f_fstypename.as_ptr()) };
        Some(name.to_string_lossy().into_owned())
    }

    /// Where a `/.vol` path really is: `F_GETPATH` on the opened file, as
    /// `NSURL URLByResolvingSymlinksInPath` finds it for rekordbox.
    /// [ASSUME] Foundation also drops a leading `/private`; music is not
    /// kept there, so that is not copied.
    fn real_path(vol: &Path) -> Option<PathBuf> {
        let file = std::fs::File::open(vol).ok()?;
        let mut buf = vec![0_u8; libc::PATH_MAX as usize];
        // SAFETY: the descriptor is open for the call and `buf` holds
        // MAXPATHLEN bytes, as F_GETPATH requires.
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, buf.as_mut_ptr()) } == -1 {
            return None;
        }
        let path = CStr::from_bytes_until_nul(&buf).ok()?;
        Some(PathBuf::from(std::ffi::OsStr::from_bytes(path.to_bytes())))
    }
}

/// The path a Windows `FILE_NAME_INFO` buffer names on `drive`.
///
/// `GetFileInformationByHandleEx(FileNameInfo)` fills a `u32` byte length and
/// then that many bytes of UTF-16 holding the name from the volume root, with
/// a leading `\\` and no drive letter.
#[cfg_attr(not(windows), allow(dead_code))]
fn windows_name_info_path(drive: char, buf: &[u8]) -> Option<PathBuf> {
    let len = u32::from_ne_bytes(buf.get(..4)?.try_into().ok()?) as usize;
    let bytes = buf.get(4..4usize.checked_add(len)?)?;
    if len == 0 || len % 2 != 0 {
        return None;
    }
    let units: Vec<u16> = bytes.chunks_exact(2).map(|b| u16::from_ne_bytes([b[0], b[1]])).collect();
    let name = String::from_utf16(&units).ok()?;
    name.starts_with('\\').then(|| PathBuf::from(format!("{drive}:{name}")))
}

/// The root directory of `drive` (`X:\`), the hint handle `OpenFileById`
/// needs.
///
/// Never the `\\.\X:` volume device: opening that with read-data access is
/// denied to a user who is not an administrator.
#[cfg_attr(not(windows), allow(dead_code))]
fn windows_volume_root(drive: char) -> String {
    format!("{}:\\", drive.to_ascii_uppercase())
}

/// The drive letter of a stored path, as rekordbox takes it: the text before
/// the first `:` (`0x141938624`), which must be one ASCII letter.
#[cfg_attr(not(windows), allow(dead_code))]
fn windows_drive_of(old: &str) -> Option<char> {
    let (drive, _) = old.split_once(':')?;
    let mut chars = drive.chars();
    let letter = chars.next().filter(char::is_ascii_alphabetic)?;
    chars.next().is_none().then(|| letter.to_ascii_uppercase())
}

#[cfg(windows)]
#[allow(
    unsafe_code,
    reason = "OpenFileById and GetFileInformationByHandleEx are only reachable through windows-sys; the handles are owned by Files and the buffer is sized for the call"
)]
mod volfs {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::path::{Path, PathBuf};
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        FileIdType, FileNameInfo, GetFileInformationByHandleEx, OpenFileById, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_ID_DESCRIPTOR, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    /// `FILE_READ_ATTRIBUTES | FILE_READ_DATA | FILE_READ_EA | SYNCHRONIZE | READ_CONTROL`,
    /// the access 0x120089 rekordbox asks for.
    const ACCESS: u32 = 0x0012_0089;

    /// `FILE_READ_ATTRIBUTES | SYNCHRONIZE`, all the hint handle is used for.
    const HINT_ACCESS: u32 = 0x0010_0080;

    /// [OBS rekordbox 7.2.14 Windows, static] nothing for id 0; opens the
    /// drive of the old path (`CreateFileW`, `OPEN_EXISTING`,
    /// `FILE_FLAG_BACKUP_SEMANTICS`), `OpenFileById` with the id as a
    /// `FileIdType` descriptor, then `FileNameInfo` into a 1024-byte buffer.
    /// [ASSUME] the drive is opened as its root directory `X:\`, not the
    /// `\\.\X:` volume device: rekordbox 7.2.14 builds the letter and `:` and
    /// opens it with `FILE_FLAG_BACKUP_SEMANTICS` (alphatheta-docs
    /// `platform/rekordbox-auto-relocate.md`, Windows), and `OpenFileById`
    /// takes any file or directory on the volume as its hint. The device open
    /// asks for `FILE_READ_DATA`, which a non-administrator is denied, so the
    /// lookup silently gave `None` (#433). The hint needs only
    /// [`HINT_ACCESS`]. Not observed on a real NTFS volume.
    pub(super) fn path_of(old: &Path, file_id: u64) -> Option<PathBuf> {
        if file_id == 0 {
            return None;
        }
        let drive = super::windows_drive_of(&old.to_string_lossy())?;
        // perf-ok: one volume open and one open by id per missing track, under `blocking`.
        let volume = std::fs::OpenOptions::new()
            .access_mode(HINT_ACCESS)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(super::windows_volume_root(drive))
            .ok()?;
        // SAFETY: an all-zero descriptor is valid; the fields set below are
        // the ones `FileIdType` reads.
        let mut descriptor: FILE_ID_DESCRIPTOR = unsafe { std::mem::zeroed() };
        descriptor.dwSize = std::mem::size_of::<FILE_ID_DESCRIPTOR>() as u32;
        descriptor.Type = FileIdType;
        descriptor.Anonymous.FileId = i64::from_ne_bytes(file_id.to_ne_bytes());
        // SAFETY: `volume` owns a valid handle and `descriptor` is a
        // properly filled structure, both alive for the call.
        let handle = unsafe {
            OpenFileById(
                volume.as_raw_handle(),
                &raw const descriptor,
                ACCESS,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                FILE_FLAG_BACKUP_SEMANTICS,
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            return None;
        }
        // SAFETY: `OpenFileById` returned a handle nothing else owns.
        let file = unsafe { std::fs::File::from_raw_handle(handle) };
        // u64 keeps the buffer 8-byte aligned for FILE_NAME_INFO.
        let mut buf = [0_u64; 128];
        // SAFETY: `file` owns a valid handle and `buf` is 1024 writable bytes.
        let ok = unsafe {
            GetFileInformationByHandleEx(file.as_raw_handle(), FileNameInfo, buf.as_mut_ptr().cast(), 1024)
        };
        if ok == 0 {
            return None;
        }
        // SAFETY: `buf` is initialised and 1024 bytes long.
        let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), 1024) };
        super::windows_name_info_path(drive, bytes)
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod volfs {
    use std::path::{Path, PathBuf};

    pub(super) fn path_of(_old: &Path, _file_id: u64) -> Option<PathBuf> {
        None
    }
}

/// The file name a library row's path ends in.
fn file_name(path: &str) -> Option<String> {
    // A collection imported from Windows can still contain backslashes.
    let normalized = path.replace('\\', "/");
    Path::new(&normalized).file_name().map(|n| n.to_string_lossy().into_owned())
}

/// Preferences › Advanced › Database › Auto Relocate Search Folders.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelocateSearch {
    /// Specified user folders: empty unless that box is ticked.
    pub folders: Vec<String>,
    pub music: bool,
    pub video: bool,
    pub desktop: bool,
}

/// The folders Auto Relocate walks, in rekordbox's order: the user's own
/// (including offline roots for the coverage report), then Music, Movies/Videos and the Desktop where ticked.
fn search_roots(
    search: &RelocateSearch,
    music: Option<PathBuf>,
    video: Option<PathBuf>,
    desktop: Option<PathBuf>,
) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    for folder in search.folders.iter().map(PathBuf::from) {
        if !folder.as_os_str().is_empty() && !roots.contains(&folder) {
            roots.push(folder);
        }
    }
    let system = [(search.music, music), (search.video, video), (search.desktop, desktop)];
    for (ticked, folder) in system {
        if let Some(folder) = folder.filter(|_| ticked) {
            if !roots.contains(&folder) {
                roots.push(folder);
            }
        }
    }
    roots
}

/// A missing track Auto Relocate looks for.
#[derive(Debug, Clone)]
pub struct Wanted {
    pub id: String,
    /// The path the library has for it.
    pub path: String,
    /// Its `FileNameL`, the name searched for.
    pub name: String,
    /// Its `rb_file_id`, 0 for none.
    pub file_id: u64,
}

/// A miss in the previous folder matters too. If that folder changes
/// during the write, a configured root may no longer be the first hit.
#[derive(Debug, PartialEq, Eq)]
struct Priority {
    folder: PathBuf,
    hit: bool,
}

impl Priority {
    fn valid(&self, previous: Option<&Path>) -> bool {
        match previous {
            Some(folder) => self.folder == folder,
            // With no earlier successful move, a configured-root fallback
            // is still valid. A hit relying on folder priority is not.
            None => !self.hit,
        }
    }
}

/// What a search decided, before anything is written.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// Track id and the file it is to point at, in the order searched.
    pub moves: Vec<(String, PathBuf)>,
    requires: HashMap<String, Priority>,
    /// Files found that already belong to a track.
    pub in_collection: Vec<PathBuf>,
    /// Tracks for which no file was found.
    pub unresolved: u32,
    /// The search was cancelled; `moves` holds what was found before.
    pub cancelled: bool,
}

#[derive(Default)]
struct Claims {
    keys: HashSet<String>,
    files: HashSet<rbl_core::durable::FileIdentity>,
}

impl Claims {
    fn reserve(&mut self, path: &Path) -> bool {
        let new = self.keys.insert(rbl_db::write::relocation_path_key(path));
        let fresh = rbl_db::write::relocation_identity(path).is_none_or(|id| self.files.insert(id));
        new && fresh
    }

    fn contains(&self, path: &Path) -> bool {
        self.keys.contains(&rbl_db::write::relocation_path_key(path))
            || rbl_db::write::relocation_identity(path).is_some_and(|id| self.files.contains(&id))
    }
}

/// Reject aliases before promoting their folders. Otherwise an owned
/// hard link in a lower-priority root can redirect the next track.
fn collection(library: &Library, run: &Run) -> Claims {
    let mut owned = Claims::default();
    for row in (0..library.len()).filter_map(|i| u32::try_from(i).ok()) {
        if run.flag.load(Ordering::Relaxed) { break; }
        let path = library.effective_path(row);
        if !path.is_empty() {
            owned.reserve(Path::new(path.as_ref()));
        }
    }
    owned
}

fn plan(
    wanted: &[Wanted],
    roots: &[PathBuf],
    walks: &mut Walks,
    by_id: impl Fn(&Wanted) -> Option<PathBuf>,
    taken: impl Fn(&Path) -> bool,
) -> Plan {
    let mut out = Plan::default();
    let mut claimed = Claims::default();
    let mut listed = HashSet::new();
    walks.prepare(wanted);
    // [OBS static] SearchMode 2 tries the parent of the last hit first.
    let mut last: Option<PathBuf> = None;
    for (at, track) in wanted.iter().enumerate() {
        if walks.cancelled() {
            out.cancelled = true;
            break;
        }
        walks.start_track(at, Path::new(&track.path));
        let mut priority = None;
        let found = by_id(track).or_else(|| {
            if let Some(folder) = &last {
                let hit = walks.find(folder, &track.name);
                priority = Some(Priority { folder: folder.clone(), hit: hit.is_some() });
                if hit.is_some() { return hit; }
            }
            roots.iter().find_map(|root| walks.find(root, &track.name))
        });
        if walks.cancelled() {
            out.cancelled = true;
            break;
        }
        walks.examined += 1;
        let Some(found) = found else {
            out.unresolved += 1;
            continue;
        };
        let owned = taken(&found);
        if walks.cancelled() {
            walks.examined -= 1;
            out.cancelled = true;
            break;
        }
        if owned || !claimed.reserve(&found) {
            if listed.insert(found.clone()) {
                out.in_collection.push(found);
            }
            continue;
        }
        if let Some(required) = priority {
            out.requires.insert(track.id.clone(), required);
        }
        if last.as_deref() != found.parent() {
            if let Some(previous) = last.take() {
                walks.release_previous(&previous, roots);
            }
            last = found.parent().map(Path::to_path_buf);
        }
        out.moves.push((track.id.clone(), found));
    }
    out
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// Every mode revalidates the library and uses the same writer. Refresh
/// before releasing the gate so Undo can never see a half-applied batch.
fn finish<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    state: &AppState,
    library: &Arc<Library>,
    snapshot: Option<&str>,
    mut plan: Plan,
    mut report: RelocateReportDto,
) -> AppResult<RelocateReportDto> {
    report.cancelled |= plan.cancelled;
    report.unresolved = plan.unresolved;
    let gate = state.edit_gate.lock();
    check_snapshot(state, library, snapshot)?;
    check_editable(state)?;
    plan.moves.retain(|(id, _)| library.row_of(id).is_some_and(|row| row_missing(library, row)));
    if !plan.moves.is_empty() {
        let folders: HashMap<_, _> = plan.moves.iter()
            .filter_map(|(id, path)| Some((id.as_str(), path.parent()?))).collect();
        let (generation, relocation) = state.write_history_then(
            |writer| writer.relocate_missing_checked(&plan.moves, |id, stored, effective, previous| {
                let last = previous.and_then(|key| folders.get(key).copied());
                if plan.requires.get(id).is_some_and(|required| !required.valid(last)) {
                    report.unresolved += 1;
                    return false;
                }
                library.row_of(id).is_some_and(|row| library.matches_location(row, stored, effective))
            }),
            |db, (_, edit)| {
                let generation = if edit.is_empty() { None } else {
                    Some(crate::commands::refresh_after_edit(state, db, Touched::Tracks)?)
                };
                Ok((generation, edit))
            },
        ).map_err(write_error)?;
        report.relocated = count(relocation.len());
        plan.in_collection.extend_from_slice(relocation.duplicates());
        report.unsupported = relocation.unsupported().iter().map(|p| p.to_string_lossy().into_owned()).collect();
        report.google_drive_notice = relocation.google_drive_notice();
        if let Some(generation) = generation {
            state.edit_history.lock().record(LibraryEdit::Relocate(relocation), RELOCATE_LABEL);
            drop(gate);
            let _ = tauri::Emitter::emit(app, Touched::Tracks.event(), generation);
            announce_history(app, state);
        }
    }
    let mut seen = HashSet::new();
    plan.in_collection.retain(|p| seen.insert(rbl_db::write::relocation_path_key(p)));
    report.in_collection_total = count(plan.in_collection.len());
    report.in_collection = plan.in_collection.into_iter().take(IN_COLLECTION_LISTED)
        .map(|p| p.to_string_lossy().into_owned()).collect();
    Ok(report)
}

#[tauri::command]
pub fn cancel_auto_relocate(id: &str) {
    search::cancel(id);
}

pub(crate) async fn relocate_one<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: Arc<AppState>,
    track: String,
    path: String,
    snapshot: Option<String>,
) -> AppResult<RelocateReportDto> {
    check_editable(&state)?;
    let library = state.library()?;
    blocking("relocate_track", move || {
        let rows = chosen(&state, &library, Some(std::slice::from_ref(&track)), snapshot.as_deref())?;
        let mut plan = Plan::default();
        if !rows.is_empty() {
            plan.moves.push((track, PathBuf::from(path)));
        }
        finish(&app, &state, &library, snapshot.as_deref(), plan, RelocateReportDto::default())
    }).await
}

fn stored_name(library: &Library, at: usize) -> String {
    let name = library.file_name.get(at);
    if name.is_empty() { file_name(library.folder_path.get(at)).unwrap_or_default() } else { name.to_owned() }
}

fn batch_result(walks: &mut Walks, total: usize) -> RelocateReportDto {
    walks.saving();
    RelocateReportDto {
        // Cancellation can leave the preflight with no rows to iterate.
        cancelled: walks.cancelled(),
        unsearched: count(total.saturating_sub(walks.examined)),
        inaccessible: count(walks.errors),
        ..RelocateReportDto::default()
    }
}

/// Search only the requested selection. A cancelled search writes the
/// completed matches in a single undoable transaction.
#[tauri::command]
pub async fn auto_relocate<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    search: RelocateSearch,
    tracks: Option<Vec<String>>,
    snapshot: Option<String>,
) -> AppResult<RelocateReportDto> {
    let paths = app.path();
    let (music, video, desktop) = (paths.audio_dir().ok(), paths.video_dir().ok(), paths.desktop_dir().ok());
    let library = state.library()?;
    check_editable(&state)?;
    let state = Arc::clone(&state);
    blocking("auto_relocate", move || {
        let run = Run::start();
        let mut walks = Walks::reporting(app.clone(), &run, tracks.as_ref().map_or(0, Vec::len));
        let (rows, total) = search_rows(&state, &library, tracks.as_deref(), snapshot.as_deref(), &mut walks)?;
        let mut wanted = Vec::with_capacity(total);
        for row in rows {
            if walks.cancelled() { break; }
            let at = row as usize;
            let id = library.ids[at].to_string();
            let path = library.effective_path(row).into_owned();
            let name = stored_name(&library, at);
            let file_id = state.read_db(|db| db.file_id(&id)).unwrap_or(0);
            wanted.push(Wanted { id, path, name, file_id });
        }
        let roots = search_roots(&search, music, video, desktop);
        let owned = std::cell::OnceCell::new();
        let plan = plan(&wanted, &roots, &mut walks,
            |track| by_file_id(&track.path, track.file_id, playable),
            |path| owned.get_or_init(|| collection(&library, &run)).contains(path),
        );
        let report = batch_result(&mut walks, total);
        drop(walks);
        finish(&app, &state, &library, snapshot.as_deref(), plan, report)
    }).await
}

/// The Missing File Manager's Delete: the missing tracks named, or every
/// missing track when none are, leave the collection and every playlist, as
/// Remove from Collection does. Returns how many went.
///
/// A track whose file has come back since the list was drawn is left alone.
#[tauri::command]
pub async fn remove_missing_tracks<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    tracks: Option<Vec<String>>,
    snapshot: Option<String>,
) -> AppResult<u32> {
    let snapshot = snapshot.ok_or_else(stale_scan)?;
    let library = state.library()?;
    check_editable(&state)?;
    check_snapshot(&state, &library, Some(&snapshot))?;
    let checking = Arc::clone(&state);
    let removed = Arc::new(AtomicU32::new(0));
    let result = Arc::clone(&removed);
    recorded_edit(app, state, "remove_missing_tracks", Touched::Tracks, "Remove from Collection", move |writer| {
        let rows = chosen(&checking, &library, tracks.as_deref(), Some(&snapshot))
            .map_err(|err| rbl_db::DbError::Conflict(err.message))?;
        let ids: Vec<_> = rows.iter().filter_map(|&row| library.ids.get(row as usize).map(u64::to_string)).collect();
        let paths = writer.library().track_paths();
        let (_, edit) = writer.delete_tracks_with_undo_if(&ids, |id, stored, ext| {
            let Some(row) = library.row_of(id) else { return Ok(false) };
            if !paths.expects_local_file_now(stored, ext) { return Ok(false); }
            let path = paths.resolve(stored);
            if !library.matches_location(row, stored, &path) { return Ok(false); }
            match file_state(Path::new(&path)) {
                FileState::Offline => Err(rbl_db::DbError::Conflict(
                    "Reconnect the missing drive before removing tracks from the collection.".to_owned(),
                )),
                FileState::Missing => Ok(true),
                FileState::Present | FileState::Unknown => Ok(false),
            }
        })?;
        result.store(count(edit.tracks().len()), Ordering::Relaxed);
        Ok(LibraryEdit::DeleteTracks(edit))
    }).await?;
    Ok(removed.load(Ordering::Relaxed))
}

/// The tracks a Relocate over a selection asks about, in the order given:
/// the ones named whose file is missing. Paged by the caller, so a page
/// stays inside one response.
///
/// [OBS rekordbox 7.2.19 static] `MissingFileTable::relocateSelectedFiles`
/// @0x1012a6964..0x1012a69b0 passes over a selected track whose file is
/// there (`File::existsAsFile` on its working path).
#[tauri::command]
pub async fn relocation_targets(
    state: State<'_, Arc<AppState>>, mut tracks: Vec<String>, snapshot: Option<String>,
) -> AppResult<Vec<MissingTrackDto>> {
    let library = state.library()?;
    let state = Arc::clone(&state);
    tracks.truncate(MAX_ROWS as usize);
    blocking("relocation_targets", move || {
        Ok(chosen(&state, &library, Some(&tracks), snapshot.as_deref())?
            .into_iter().map(|row| missing_dto(&library, row)).collect())
    })
    .await
}

/// Whether two strings are equal ignoring case, char by char, as
/// `juce::String::equalsIgnoreCase` compares them.
fn same_char(a: char, b: char) -> bool {
    a == b || a.to_lowercase().eq(b.to_lowercase())
}

fn starts_with_ignoring_case(text: &[char], prefix: &[char]) -> bool {
    text.len() >= prefix.len() && text.iter().zip(prefix).all(|(&a, &b)| same_char(a, b))
}

/// `text` with every occurrence of `from` replaced by `to`, ignoring case:
/// `juce::String::replace(from, to, true)`.
fn replace_ignoring_case(text: &str, from: &str, to: &str) -> String {
    let text: Vec<char> = text.chars().collect();
    let from: Vec<char> = from.chars().collect();
    if from.is_empty() {
        return text.into_iter().collect();
    }
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while at < text.len() {
        if starts_with_ignoring_case(&text[at..], &from) {
            out.push_str(to);
            at += from.len();
        } else {
            out.push(text[at]);
            at += 1;
        }
    }
    out
}

/// Where a missing track's file would be if it moved the way the one just
/// relocated did, or `None`.
///
/// [OBS rekordbox 7.2.19 static, `relocateSelectedFiles` `$_2` @0x1012aa9d8]
/// First `to` + the track's file name (`File::getChildFile(FileNameL)`);
/// failing that, when `from` and `to` differ and the track's path (with `\`
/// as `/`) starts with `from`, the path with `from` replaced by `to`. `from`
/// and `to` are the old and new folders with the trailing folder names they
/// share taken off. Only a file that is there counts.
fn moved_like(path: &str, file_name: &str, from: &str, to: &str, mut exists: impl FnMut(&Path) -> bool) -> Option<PathBuf> {
    let target = if to.len() == 2 && to.ends_with(':') { format!("{to}/") } else { to.to_owned() };
    let child = Path::new(&target).join(file_name);
    if !file_name.contains(['/', '\\']) && Path::new(file_name).file_name().is_some() && exists(&child) {
        return Some(child);
    }
    let same = from.chars().count() == to.chars().count() && from.chars().zip(to.chars()).all(|(a, b)| same_char(a, b));
    if same {
        return None;
    }
    let path = path.replace('\\', "/");
    let chars: Vec<char> = path.chars().collect();
    let prefix: Vec<char> = from.chars().collect();
    if !starts_with_ignoring_case(&chars, &prefix) {
        return None;
    }
    let moved = PathBuf::from(replace_ignoring_case(&path, from, to));
    exists(&moved).then_some(moved)
}

/// A path in the form the library stores it.
///
/// [OBS rekordbox 7.2.14 Windows, issue #454] `FolderPath` holds forward
/// slashes and an uppercase drive letter, `C:/Users/…`, for a track Relocate
/// pointed somewhere, not Windows' backslashes. The index compares stored
/// paths as text, so a path looked up for "already in the collection" has to
/// be in that form too. A path without a drive letter is left as it is.
fn stored_form(path: &Path) -> PathBuf {
    PathBuf::from(rbl_db::write::rekordbox_folder_path(&path.to_string_lossy()))
}

/// Relocate's "find other missing file using the location of this track":
/// each named track still missing whose file turns up where
/// [`moved_like`] looks, and is not already another track in the
/// collection, is pointed at it. Returns how many were.
///
/// [OBS rekordbox 7.2.19 static] `$_2` skips a found file the collection
/// already holds (`DatabaseIF::isCollectionSong`) and relocates the rest
/// (`DatabaseIF::relocateTrack`); the count is what "rekordbox found N
/// files." reports.
#[tauri::command]
pub async fn relocate_by_location<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    tracks: Vec<String>,
    from: String,
    to: String,
    snapshot: Option<String>,
) -> AppResult<RelocateReportDto> {
    let library = state.library()?;
    check_editable(&state)?;
    let state = Arc::clone(&state);
    blocking("relocate_by_location", move || {
        let run = Run::start();
        let mut walks = Walks::reporting(app.clone(), &run, tracks.len());
        let (rows, total) = search_rows(&state, &library, Some(&tracks), snapshot.as_deref(), &mut walks)?;
        let mut plan = Plan::default();
        let mut claims = Claims::default();
        for (at, row) in rows.into_iter().enumerate() {
            if walks.cancelled() { plan.cancelled = true; break; }
            let path = library.effective_path(row);
            let path = path.as_ref();
            let row = row as usize;
            walks.start_track(at, Path::new(path));
            let name = stored_name(&library, row);
            let found = moved_like(path, &name, &from, &to, |candidate| {
                // perf-ok: check at most two candidates in a blocking task.
                match candidate.metadata() {
                    Ok(meta) => meta.is_file(),
                    Err(error) => {
                        if error.kind() != std::io::ErrorKind::NotFound { walks.errors += 1; }
                        false
                    }
                }
            });
            if walks.cancelled() { plan.cancelled = true; break; }
            walks.examined += 1;
            if let Some(found) = found {
                let moved = stored_form(&found);
                if claims.reserve(&moved) {
                    plan.moves.push((library.ids[row].to_string(), moved));
                } else {
                    plan.in_collection.push(moved);
                }
            } else {
                plan.unresolved += 1;
            }
        }
        let report = batch_result(&mut walks, total);
        finish(&app, &state, &library, snapshot.as_deref(), plan, report)
    }).await
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    use std::sync::atomic::{AtomicBool, Ordering};

    pub(super) fn touch(path: &Path) {
        // perf-ok: a test's fixture, not a command.
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"x").unwrap();
    }

    /// #454: a looked-up path is in the form the index stores, so "already
    /// in the collection" compares like with like; a path without a drive
    /// letter is left alone on every host.
    #[test]
    fn a_looked_up_path_takes_the_stored_windows_form() {
        let stored = |path: &str| stored_form(Path::new(path));
        assert_eq!(stored("d:\\Music\\Set\\a.wav"), PathBuf::from("D:/Music/Set/a.wav"));
        assert_eq!(stored("C:/Users/dj/a.wav"), PathBuf::from("C:/Users/dj/a.wav"));
        assert_eq!(stored("/Volumes/X/a.wav"), PathBuf::from("/Volumes/X/a.wav"));
        assert_eq!(stored("rel\\a.wav"), PathBuf::from("rel\\a.wav"));
    }

    fn wanted(id: &str, name: &str) -> Wanted {
        Wanted { id: id.to_owned(), path: format!("/gone/{name}"), name: name.to_owned(), file_id: 0 }
    }

    fn no_id(_: &Wanted) -> Option<PathBuf> {
        None
    }

    fn untaken(_: &Path) -> bool {
        false
    }

    #[test]
    fn a_file_moved_anywhere_below_a_search_folder_is_found() {
        // The reporter's case (#201, 2026-10-10): the file went elsewhere in
        // the same tree. rekordbox's iterator has no depth limit.
        let dir = tempfile::tempdir().unwrap();
        let mut deep = dir.path().join("Music");
        for level in 0..24 {
            deep = deep.join(format!("level {level}"));
        }
        touch(&deep.join("Track.mp3"));
        let plan = plan(&[wanted("1", "Track.mp3")], &[dir.path().join("Music")], &mut Walks::new(), no_id, untaken);
        assert_eq!(plan.moves, [("1".to_owned(), deep.join("Track.mp3"))]);
        assert_eq!(plan.unresolved, 0);
    }

    #[test]
    fn the_name_must_match_exactly() {
        // `juce::operator==`: case counts.
        let dir = tempfile::tempdir().unwrap();
        touch(&dir.path().join("a/track.MP3"));
        let plan = plan(&[wanted("1", "track.mp3")], &[dir.path().to_path_buf()], &mut Walks::new(), no_id, untaken);
        assert_eq!(plan.moves, []);
        assert_eq!(plan.unresolved, 1);
    }

    #[test]
    fn hidden_folders_are_searched_and_folder_links_followed_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        touch(&root.join(".hidden/In Hidden.mp3"));
        touch(&dir.path().join("elsewhere/Through Link.mp3"));
        std::fs::create_dir_all(&root).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.path().join("elsewhere"), root.join("link")).unwrap();
            // A link back up the tree must not be walked forever.
            std::os::unix::fs::symlink(&root, root.join("loop")).unwrap();
        }
        let mut walks = Walks::new();
        assert_eq!(walks.find(&root, "In Hidden.mp3"), Some(root.join(".hidden/In Hidden.mp3")));
        #[cfg(unix)]
        assert_eq!(walks.find(&root, "Through Link.mp3"), Some(root.join("link/Through Link.mp3")));
    }

    #[test]
    fn the_first_folder_with_the_name_ends_the_search() {
        let dir = tempfile::tempdir().unwrap();
        let mine = dir.path().join("mine");
        let music = dir.path().join("Music");
        touch(&mine.join("deep/down/Song.mp3"));
        touch(&music.join("Song.mp3"));
        let plan = plan(&[wanted("1", "Song.mp3")], &[mine.clone(), music.clone()], &mut Walks::new(), no_id, untaken);
        assert_eq!(plan.moves, [("1".to_owned(), mine.join("deep/down/Song.mp3"))]);
    }

    #[test]
    fn the_folder_of_the_last_file_found_is_searched_first() {
        // [OBS static] `$_0` puts the parent of the file it last relocated to
        // ahead of the search folders (`SearchMode` 2).
        let dir = tempfile::tempdir().unwrap();
        let mine = dir.path().join("mine");
        let music = dir.path().join("Music");
        touch(&mine.join("B.mp3"));
        touch(&music.join("Moved/A.mp3"));
        touch(&music.join("Moved/B.mp3"));
        let tracks = [wanted("1", "A.mp3"), wanted("2", "B.mp3")];
        let plan = plan(&tracks, &[mine.clone(), music.clone()], &mut Walks::new(), no_id, untaken);
        assert_eq!(
            plan.moves,
            [("1".to_owned(), music.join("Moved/A.mp3")), ("2".to_owned(), music.join("Moved/B.mp3"))]
        );
        // Taken alone, B is found in the earlier folder.
        let alone = super::plan(&tracks[1..], &[mine.clone(), music], &mut Walks::new(), no_id, untaken);
        assert_eq!(alone.moves, [("2".to_owned(), mine.join("B.mp3"))]);
    }

    /// A `FILE_NAME_INFO` as `GetFileInformationByHandleEx` fills it.
    fn name_info(name: &str) -> Vec<u8> {
        let units: Vec<u16> = name.encode_utf16().collect();
        let mut buf = u32::try_from(units.len() * 2).unwrap().to_ne_bytes().to_vec();
        for unit in units {
            buf.extend_from_slice(&unit.to_ne_bytes());
        }
        // The call's buffer is larger than the name.
        buf.resize(1024, 0);
        buf
    }

    #[test]
    fn a_windows_file_name_info_becomes_a_path_on_the_stored_drive() {
        let buf = name_info(r"\Music\New\Renamed.mp3");
        assert_eq!(windows_name_info_path('D', &buf), Some(PathBuf::from(r"D:\Music\New\Renamed.mp3")));
        let buf = name_info("\\Müsik\\Ünï ✓.flac");
        assert_eq!(windows_name_info_path('c', &buf), Some(PathBuf::from("c:\\Müsik\\Ünï ✓.flac")));
    }

    #[test]
    fn a_windows_file_name_info_that_cannot_be_read_gives_nothing() {
        assert_eq!(windows_name_info_path('D', &[]), None);
        assert_eq!(windows_name_info_path('D', &[1, 0]), None);
        // Zero length, odd length, a length past the buffer, no leading `\`.
        assert_eq!(windows_name_info_path('D', &0_u32.to_ne_bytes()), None);
        let mut odd = 3_u32.to_ne_bytes().to_vec();
        odd.extend_from_slice(&[b'\\', 0, b'a']);
        assert_eq!(windows_name_info_path('D', &odd), None);
        let mut long = name_info(r"\a.mp3");
        long.truncate(8);
        assert_eq!(windows_name_info_path('D', &long), None);
        assert_eq!(windows_name_info_path('D', &name_info("a.mp3")), None);
        // An unpaired surrogate is not a name.
        let mut bad = 2_u32.to_ne_bytes().to_vec();
        bad.extend_from_slice(&0xD800_u16.to_ne_bytes());
        assert_eq!(windows_name_info_path('D', &bad), None);
    }

    #[test]
    fn the_volume_is_the_letter_before_the_first_colon() {
        assert_eq!(windows_drive_of("D:/Music/a.mp3"), Some('D'));
        assert_eq!(windows_drive_of(r"c:\Music\a:b.mp3"), Some('C'));
        assert_eq!(windows_drive_of("/Users/me/a.mp3"), None);
        assert_eq!(windows_drive_of("Music/a.mp3"), None);
        assert_eq!(windows_drive_of("DD:/a.mp3"), None);
        assert_eq!(windows_drive_of(":/a.mp3"), None);
        assert_eq!(windows_drive_of("1:/a.mp3"), None);
    }

    #[test]
    fn the_volume_hint_is_the_drive_root_never_a_device() {
        assert_eq!(windows_volume_root('D'), "D:\\");
        assert_eq!(windows_volume_root('c'), "C:\\");
        for old in ["D:/Music/a.mp3", r"c:\Music\a.mp3"] {
            let root = windows_volume_root(windows_drive_of(old).unwrap());
            assert!(!root.starts_with(r"\\.\") && !root.starts_with(r"\\?\"), "{root}");
            assert_eq!(root.len(), 3);
            assert!(root.ends_with(":\\"));
        }
    }

    #[test]
    fn an_id_answer_in_a_trash_or_recycle_bin_is_refused() {
        assert!(refused_by_id("/.vol/16777234/42"));
        assert!(refused_by_id("/Users/me/.Trash/a.mp3"));
        assert!(refused_by_id(r"D:\$Recycle.Bin\S-1-5-21\$R1A2B3.mp3"));
        assert!(refused_by_id("D:/$RECYCLE.BIN/S-1-5-21/a.mp3"));
        assert!(!refused_by_id(r"D:\Music\Recycle Bin mixes\a.mp3"));
        assert!(!refused_by_id("/Users/me/Music/a.mp3"));
    }

    #[test]
    fn the_file_id_is_tried_before_any_folder() {
        let dir = tempfile::tempdir().unwrap();
        let music = dir.path().join("Music");
        touch(&music.join("Song.mp3"));
        let by_id_file = dir.path().join("Other Drive Folder/Song.mp3");
        touch(&by_id_file);
        let target = by_id_file.clone();
        let plan = plan(&[wanted("1", "Song.mp3")], &[music], &mut Walks::new(), move |_| Some(target.clone()), untaken);
        assert_eq!(plan.moves, [("1".to_owned(), by_id_file)]);
    }

    #[test]
    fn a_file_that_is_already_a_track_is_listed_not_taken() {
        let dir = tempfile::tempdir().unwrap();
        let music = dir.path().join("Music");
        touch(&music.join("Owned.mp3"));
        touch(&music.join("Shared.mp3"));
        let owned = music.join("Owned.mp3");
        let tracks = [wanted("1", "Owned.mp3"), wanted("2", "Shared.mp3"), wanted("3", "Shared.mp3")];
        let plan = plan(&tracks, std::slice::from_ref(&music), &mut Walks::new(), no_id, |file| file == owned);
        // One file never ends up behind two tracks.
        assert_eq!(plan.moves, [("2".to_owned(), music.join("Shared.mp3"))]);
        assert_eq!(plan.in_collection, [music.join("Owned.mp3"), music.join("Shared.mp3")]);
        assert_eq!(plan.unresolved, 0);
    }

    #[test]
    fn a_walk_pauses_at_the_first_hit_and_resumes_without_losing_a_name() {
        let dir = tempfile::tempdir().unwrap();
        for at in 0..10 {
            touch(&dir.path().join(format!("{at}.mp3")));
        }
        let first = std::fs::read_dir(dir.path()).unwrap().next().unwrap().unwrap().file_name();
        let mut walks = Walks::new();
        let mut entries = 0;
        assert!(walks.find_with_entry(dir.path(), first.to_str().unwrap(), || entries += 1).is_some());
        assert_eq!(entries, 1);
        for at in 0..10 {
            assert!(walks.find_with_entry(dir.path(), &format!("{at}.mp3"), || entries += 1).is_some());
        }
        assert_eq!(entries, 10);
        assert!(walks.find(&dir.path().join("offline"), "lost.mp3").is_none());
        assert_eq!(walks.errors, 1);
    }

    #[test]
    fn a_cancelled_search_keeps_what_it_found_and_looks_no_further() {
        let dir = tempfile::tempdir().unwrap();
        touch(&dir.path().join("a.mp3"));
        touch(&dir.path().join("b.mp3"));
        let cancel = Arc::new(AtomicBool::new(false));
        let mut walks = Walks::new().with_cancel(Arc::clone(&cancel));
        let roots = [dir.path().to_path_buf()];
        let seen = std::cell::Cell::new(0);
        let plan = plan(
            &[wanted("1", "a.mp3"), wanted("2", "b.mp3")],
            &roots,
            &mut walks,
            |_| {
                // The first track's lookup is answered; Cancel arrives before the second.
                seen.set(seen.get() + 1);
                if seen.get() == 2 {
                    cancel.store(true, Ordering::Relaxed);
                }
                None
            },
            untaken,
        );
        assert!(plan.cancelled);
        assert_eq!(plan.moves, vec![("1".to_owned(), dir.path().join("a.mp3"))]);
        assert_eq!(plan.unresolved, 0);
    }

    #[test]
    fn a_search_cancelled_before_it_starts_finds_nothing() {
        let dir = tempfile::tempdir().unwrap();
        touch(&dir.path().join("a.mp3"));
        let mut walks = Walks::new().with_cancel(Arc::new(AtomicBool::new(true)));
        let roots = [dir.path().to_path_buf()];
        let plan = plan(&[wanted("1", "a.mp3")], &roots, &mut walks, no_id, untaken);
        assert!(plan.cancelled);
        assert_eq!(plan.moves.len(), 0);
        assert_eq!(plan.unresolved, 0);
    }

    #[test]
    fn cancel_is_scoped_to_one_live_search() {
        let first = Run::start();
        let second = Run::start();
        cancel_auto_relocate(&first.id);
        assert!(first.flag.load(Ordering::Relaxed));
        assert!(!second.flag.load(Ordering::Relaxed));
        let stale = first.id.clone();
        drop(first);
        cancel_auto_relocate(&stale);
        assert!(!second.flag.load(Ordering::Relaxed));
        cancel_auto_relocate(&second.id);
        assert!(second.flag.load(Ordering::Relaxed));
        assert!(!Run::start().flag.load(Ordering::Relaxed));
    }

    #[test]
    fn cancel_during_a_walk_does_not_cache_an_incomplete_folder() {
        let dir = tempfile::tempdir().unwrap();
        let deep = dir.path().join("a/b/c/d/e/f/g/h/late.mp3");
        touch(&deep);
        let cancel = Arc::new(AtomicBool::new(false));
        let mut walks = Walks::new().with_cancel(Arc::clone(&cancel));
        let mut entries = 0;
        let found = walks.find_with_entry(dir.path(), "late.mp3", || {
            entries += 1;
            if entries == 7 {
                cancel.store(true, Ordering::Relaxed);
            }
        });
        assert_eq!(entries, 7);
        assert_eq!(found, None);
        cancel.store(false, Ordering::Relaxed);
        assert_eq!(walks.find(dir.path(), "late.mp3"), Some(deep));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_file_moved_on_the_same_volume_is_found_by_its_number() {
        // [OBS static] `common::getFilePathFromID`: `/.vol/<device>/<id>` on
        // the old path's APFS or HFS+ volume. The temporary folder is on the
        // system's APFS volume.
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("Crate/Track.mp3");
        touch(&old);
        let id = rbl_db::file_id::of(&old);
        let new = dir.path().join("Elsewhere/Deeper/Track.mp3");
        std::fs::create_dir_all(new.parent().unwrap()).unwrap();
        std::fs::rename(&old, &new).unwrap();
        // The old folder is gone too: the climb finds the nearest one left.
        std::fs::remove_dir(dir.path().join("Crate")).unwrap();

        let old = old.to_string_lossy().into_owned();
        let found = by_file_id(&old, id, playable).unwrap();
        assert_eq!(found.canonicalize().unwrap(), new.canonicalize().unwrap());
        // No number, or a file rekordbox would not play: not found.
        assert_eq!(by_file_id(&old, 0, playable), None);
        assert_eq!(by_file_id(&old, id, |_: &Path| false), None);
    }

    #[test]
    fn file_id_matches_use_the_media_extension_filter() {
        for ext in ["mov", "M4V", "avi", "rbsc", "fla"] {
            assert!(playable(Path::new(&format!("renamed.{ext}"))));
        }
        assert!(playable(Path::new("/x/song.mp3")));
        assert!(playable(Path::new("/x/song.AIFF")));
        assert!(playable(Path::new("/x/clip.mp4")));
        assert!(!playable(Path::new("/x/notes.txt")));
        assert!(!playable(Path::new("/x/no-extension")));
    }

    #[test]
    fn a_track_is_missing_only_when_it_has_a_path_and_nothing_is_there() {
        let dir = tempfile::tempdir().unwrap();
        let here = dir.path().join("here.mp3");
        std::fs::write(&here, b"x").unwrap();
        assert!(!is_missing(here.to_str().unwrap()));
        assert!(is_missing(dir.path().join("gone.mp3").to_str().unwrap()));
        // No path is a track that never had a file, which is not this.
        assert!(!is_missing(""));
    }

    /// #682: a file that goes missing after its row was read is found
    /// missing when the row is looked at again, and found again when it
    /// comes back, as rekordbox's `updateMissingStatus` sets and clears its
    /// flag on selection.
    #[test]
    fn a_track_is_looked_at_again_when_asked() {
        use rbl_index::testing::{library_from, TestTrack};
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("track.mp3");
        std::fs::write(&file, b"x").unwrap();
        let path: &'static str = Box::leak(file.to_string_lossy().into_owned().into_boxed_str());
        let library = library_from(&[
            TestTrack { id: 1, title: "Here, then gone", path, ..TestTrack::default() },
            TestTrack { id: 2, title: "Never had one", path: "", ..TestTrack::default() },
        ]);
        assert_eq!(track_missing_in(&library, "1"), Some(false));
        std::fs::remove_file(&file).unwrap();
        assert_eq!(track_missing_in(&library, "1"), Some(true), "gone since the row was read");
        std::fs::write(&file, b"x").unwrap();
        assert_eq!(track_missing_in(&library, "1"), Some(false), "back again");
        assert_eq!(track_missing_in(&library, "2"), Some(false));
        assert_eq!(track_missing_in(&library, "99"), None, "not in the library");
        assert_eq!(track_missing_in(&library, "/loose/file.mp3"), None);
    }

    /// #644: a cached missing row cannot decide a later deck load. The
    /// library keeps the same audio path while the disposable file goes away
    /// and returns; the load guard must look at that path again.
    #[test]
    fn a_restored_audio_file_is_not_missing_at_load_time() {
        use rbl_index::testing::{library_from, TestTrack};
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("track.wav");
        let path: &'static str = Box::leak(file.to_string_lossy().into_owned().into_boxed_str());
        let library = library_from(&[TestTrack {
            id: 1, title: "Returned audio", path, ..TestTrack::default()
        }]);
        assert_eq!(track_missing_in(&library, "1"), Some(true));
        let resolved = library.audio_path_of("1").unwrap();
        assert!(is_missing_path(Path::new(&resolved)));

        // A short, valid empty PCM WAV; the test never touches a real library.
        let mut wav = b"RIFF".to_vec();
        wav.extend_from_slice(&36_u32.to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16_u32.to_le_bytes());
        wav.extend_from_slice(&1_u16.to_le_bytes());
        wav.extend_from_slice(&1_u16.to_le_bytes());
        wav.extend_from_slice(&44_100_u32.to_le_bytes());
        wav.extend_from_slice(&88_200_u32.to_le_bytes());
        wav.extend_from_slice(&2_u16.to_le_bytes());
        wav.extend_from_slice(&16_u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&0_u32.to_le_bytes());
        std::fs::write(&file, wav).unwrap();
        assert_eq!(track_missing_in(&library, "1"), Some(false));
        assert!(!is_missing_path(Path::new(&resolved)));
        assert!(std::fs::File::open(&file).is_ok());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
            assert!(!is_missing_path(Path::new(&resolved)), "unreadable is not missing");
            if let Err(error) = std::fs::File::open(&file) {
                assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
            }
        }
    }

    #[test]
    fn the_scan_lists_the_missing_tracks_in_index_order() {
        use rbl_index::testing::{library_from, TestTrack};
        let dir = tempfile::tempdir().unwrap();
        let here = dir.path().join("here.mp3");
        std::fs::write(&here, b"x").unwrap();
        let here: &'static str = Box::leak(here.to_string_lossy().into_owned().into_boxed_str());
        let gone: &'static str = Box::leak(dir.path().join("gone.mp3").to_string_lossy().into_owned().into_boxed_str());
        let also: &'static str = Box::leak(dir.path().join("also.mp3").to_string_lossy().into_owned().into_boxed_str());
        let library = library_from(&[
            TestTrack { id: 1, title: "Gone", path: gone, ..TestTrack::default() },
            TestTrack { id: 2, title: "Here", path: here, ..TestTrack::default() },
            TestTrack { id: 3, title: "Never had one", path: "", ..TestTrack::default() },
            TestTrack { id: 4, title: "Also gone", album: "Lost", path: also, ..TestTrack::default() },
        ]);
        let rows = scan(&library);
        let listed: Vec<MissingTrackDto> = rows.iter().map(|&row| missing_dto(&library, row)).collect();
        let titles: Vec<&str> = listed.iter().map(|t| t.title.as_str()).collect();
        assert_eq!(titles, ["Gone", "Also gone"]);
        assert_eq!(listed[1].album, "Lost");
        assert_eq!(listed[1].path, also);
    }

    fn titles_of(library: &Library, rows: &[u32]) -> Vec<String> {
        rows.iter().map(|&row| library.title.get(row as usize).to_owned()).collect()
    }

    #[test]
    fn a_heading_sorts_the_list_as_rekordboxs_list_sorter_does() {
        use rbl_index::testing::{library_from, TestTrack};
        let library = library_from(&[
            TestTrack { id: 1, title: "b", artist: "Zed", album: "One", disc_no: 1, track_number: 2, path: "/m/c.mp3", ..TestTrack::default() },
            TestTrack { id: 2, title: "B", artist: "Zed", album: "One", disc_no: 1, track_number: 1, path: "/m/B.mp3", ..TestTrack::default() },
            TestTrack { id: 3, title: "a", artist: "ann", album: "Two", path: "/m/a.mp3", ..TestTrack::default() },
            TestTrack { id: 4, title: "b", artist: "Zed", album: "One", disc_no: 0, track_number: 9, path: "/m/b.mp3", ..TestTrack::default() },
            TestTrack { id: 5, title: "Ä", artist: "Ann", album: "", path: "/m/A.mp3", ..TestTrack::default() },
        ]);
        let rows: Vec<u32> = (0..5).collect();
        // ICU's en_US order: accents and case only break ties, lower case
        // first. The two "b" rows tie on every key: forwards they come out
        // reversed (compareEnd answers -1), backwards in the order they had.
        let forwards = sorted_rows(&library, &rows, MissingColumn::Title, true).unwrap();
        assert_eq!(titles_of(&library, &forwards), ["a", "Ä", "b", "b", "B"]);
        assert_eq!(forwards[2..4], [3, 0]);
        let backwards = sorted_rows(&library, &rows, MissingColumn::Title, false).unwrap();
        assert_eq!(titles_of(&library, &backwards), ["B", "b", "b", "Ä", "a"]);
        assert_eq!(backwards[1..3], [0, 3]);
        // Each sort starts from the list as it stands.
        let again = sorted_rows(&library, &forwards, MissingColumn::Title, true).unwrap();
        assert_eq!(again[2..4], [0, 3]);

        // artist, then album, then disc and track number, as numbers.
        let by_artist = sorted_rows(&library, &rows, MissingColumn::Artist, true).unwrap();
        assert_eq!(by_artist, [2, 4, 3, 1, 0]);
        // album, then disc and track number.
        let by_album = sorted_rows(&library, &rows, MissingColumn::Album, true).unwrap();
        assert_eq!(by_album, [4, 3, 1, 0, 2]);
        let by_path = sorted_rows(&library, &rows, MissingColumn::Location, true).unwrap();
        assert_eq!(by_path, [2, 4, 3, 1, 0]);
    }

    #[test]
    fn album_forwards_then_backwards_leaves_rekordboxs_observed_tail() {
        // [OBS rekordbox 7.2.14, chris-win11, issue #541,
        // parity/issue-541/rekordbox-mfm-03-album-2.png] The list opened
        // with these album-less tracks first, in this order; "album" clicked
        // twice (forwards, then backwards) ended the list with them reversed.
        use rbl_index::testing::{library_from, TestTrack};
        let opened = ["It Feels So Good", "Castles In The Sky", "Castles In The Sky (Extended)", "Bring Me Back to Life",
            "Around the World", "YES BITCH SAMBA", "Language (Same)", "174 to 128 - Switch"];
        let mut tracks: Vec<TestTrack> = opened
            .iter()
            .enumerate()
            .map(|(at, &title)| TestTrack { id: u64::try_from(at).unwrap() + 1, title, ..TestTrack::default() })
            .collect();
        tracks.insert(0, TestTrack { id: 100, title: "Go Back", album: "Go Back", ..TestTrack::default() });
        tracks.insert(5, TestTrack { id: 101, title: "BATTERY OPERATED", album: "BATTERY OPERATED", ..TestTrack::default() });
        let library = library_from(&tracks);
        let rows: Vec<u32> = (0..u32::try_from(tracks.len()).unwrap()).collect();
        let forwards = sorted_rows(&library, &rows, MissingColumn::Album, true).unwrap();
        let backwards = sorted_rows(&library, &forwards, MissingColumn::Album, false).unwrap();
        let tail: Vec<String> = titles_of(&library, &backwards).into_iter().skip(2).collect();
        let reversed: Vec<&str> = opened.iter().rev().copied().collect();
        assert_eq!(tail, reversed);
        assert_eq!(titles_of(&library, &backwards)[..2], ["Go Back", "BATTERY OPERATED"]);
    }

    #[test]
    fn a_rescan_after_a_change_keeps_the_sorted_order() {
        use rbl_index::testing::{library_from, TestTrack};
        let dir = tempfile::tempdir().unwrap();
        let gone = |name: &str| -> &'static str {
            Box::leak(dir.path().join(name).to_string_lossy().into_owned().into_boxed_str())
        };
        let before = Arc::new(library_from(&[
            TestTrack { id: 10, title: "c", path: gone("c.mp3"), ..TestTrack::default() },
            TestTrack { id: 11, title: "a", path: gone("a.mp3"), ..TestTrack::default() },
            TestTrack { id: 12, title: "b", path: gone("b.mp3"), ..TestTrack::default() },
        ]));
        let last = MissingScan::new(Arc::clone(&before), vec![1, 2, 0], None);
        // Reloaded without "a", with a new missing track and rows renumbered.
        let after = library_from(&[
            TestTrack { id: 13, title: "new", path: gone("new.mp3"), ..TestTrack::default() },
            TestTrack { id: 10, title: "c", path: gone("c.mp3"), ..TestTrack::default() },
            TestTrack { id: 12, title: "b", path: gone("b.mp3"), ..TestTrack::default() },
        ]);
        let mut rows = scan(&after);
        keep_order_of(&last, &after, &mut rows);
        assert_eq!(titles_of(&after, &rows), ["b", "c", "new"]);
    }

    #[test]
    fn a_file_name_is_the_last_segment_of_a_row_path() {
        assert_eq!(file_name("/Users/x/Music/Track.aiff").as_deref(), Some("Track.aiff"));
        assert_eq!(file_name(r"D:\Music\Song.mp3").as_deref(), Some("Song.mp3"));
        assert_eq!(file_name(""), None);
    }
    #[test]
    fn the_search_folders_come_in_rekordboxs_order() {
        let dir = tempfile::tempdir().unwrap();
        let mine = dir.path().join("mine");
        std::fs::create_dir_all(&mine).unwrap();
        let gone = dir.path().join("gone");
        let music = Some(PathBuf::from("/m/Music"));
        let video = Some(PathBuf::from("/m/Movies"));
        let desktop = Some(PathBuf::from("/m/Desktop"));
        let every = RelocateSearch {
            folders: vec![gone.to_string_lossy().into_owned(), mine.to_string_lossy().into_owned()],
            music: true,
            video: true,
            desktop: true,
        };
        assert_eq!(
            search_roots(&every, music.clone(), video.clone(), desktop.clone()),
            [gone, mine.clone(), PathBuf::from("/m/Music"), PathBuf::from("/m/Movies"), PathBuf::from("/m/Desktop")]
        );
        let only_desktop = RelocateSearch { desktop: true, ..RelocateSearch::default() };
        assert_eq!(search_roots(&only_desktop, music, video, desktop), [PathBuf::from("/m/Desktop")]);
        assert_eq!(search_roots(&RelocateSearch::default(), None, None, None), Vec::<PathBuf>::new());
    }

    #[test]
    fn a_folder_listed_twice_is_searched_once() {
        // rekordbox does not de-duplicate (static audit, #454); a repeat can
        // only walk the same tree again for the same first match, so rbx
        // keeps one. Deliberate, see docs/reference/auto-relocate-parity.md.
        let dir = tempfile::tempdir().unwrap();
        let mine = dir.path().join("mine");
        std::fs::create_dir_all(&mine).unwrap();
        let mine_text = mine.to_string_lossy().into_owned();
        let search = RelocateSearch {
            folders: vec![mine_text.clone(), mine_text],
            music: true,
            video: false,
            desktop: false,
        };
        // The user's folder is the Music folder too: walked once, in the user's slot.
        assert_eq!(search_roots(&search, Some(mine.clone()), None, None), [mine]);
    }

    #[test]
    fn a_track_moved_like_the_relocated_one_is_found() {
        let there = |paths: &'static [&'static str]| move |p: &Path| paths.iter().any(|q| Path::new(q) == p);
        // The same file name in the new folder comes first.
        assert_eq!(
            moved_like("/old/A/x.mp3", "x.mp3", "/old", "/new", there(&["/new/x.mp3", "/new/A/x.mp3"])),
            Some(PathBuf::from("/new/x.mp3"))
        );
        // Then the old folder swapped for the new, ignoring case.
        assert_eq!(
            moved_like("/OLD/A/x.mp3", "x.mp3", "/old", "/new", there(&["/new/A/x.mp3"])),
            Some(PathBuf::from("/new/A/x.mp3"))
        );
        // A Windows path is compared with its separators as `/`.
        assert_eq!(
            moved_like("C:\\Music\\A\\x.mp3", "x.mp3", "C:/Music", "D:/Music", there(&["D:/Music/A/x.mp3"])),
            Some(PathBuf::from("D:/Music/A/x.mp3"))
        );
        // Nothing there, or a path outside the old folder: not found.
        assert_eq!(moved_like("/old/A/x.mp3", "x.mp3", "/old", "/new", there(&[])), None);
        assert_eq!(moved_like("/else/A/x.mp3", "x.mp3", "/old", "/new", there(&["/new/A/x.mp3"])), None);
        // The same folder both ways is only the child-file look.
        assert_eq!(moved_like("/old/A/x.mp3", "x.mp3", "/old", "/OLD", there(&["/OLD/A/x.mp3"])), None);
    }

    #[test]
    fn replacing_ignores_case_and_takes_every_occurrence() {
        assert_eq!(replace_ignoring_case("/Old/a/old/b", "/old", "/new"), "/new/a/new/b");
        assert_eq!(replace_ignoring_case("abc", "", "x"), "abc");
    }

    /// An app over a fresh fixture library, as the window drives it, and the
    /// folder the fixture lives in.
    fn app_over_fixture() -> (tempfile::TempDir, tauri::App<tauri::test::MockRuntime>) {
        let dir = tempfile::tempdir().unwrap();
        let location = rbl_db::fixture::build(dir.path(), rbl_db::fixture::Shape::default()).unwrap();
        let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
        let (library, _) = rbl_index::load(&db).unwrap();
        let state = Arc::new(AppState::with_backups(dir.path().join("backups")));
        state.set_library(library, false, db.schema().db_version, 0, location);
        crate::backups::create(&state).unwrap();
        let app = tauri::test::mock_app();
        app.manage(state);
        (dir, app)
    }

    pub(super) fn run<T>(future: impl std::future::Future<Output = T>) -> T {
        tauri::async_runtime::block_on(future)
    }

    /// `FolderPath`, `FileNameL` and `rb_file_id` as stored.
    pub(super) fn link_of(app: &tauri::App<tauri::test::MockRuntime>, id: &str) -> (Option<String>, Option<String>, Option<String>) {
        app.state::<Arc<AppState>>()
            .read_db(|db| {
                Ok(db.connection().query_row(
                    "SELECT FolderPath, FileNameL, rb_file_id FROM djmdContent WHERE ID = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?)
            })
            .unwrap()
    }

    fn undo_label(app: &tauri::App<tauri::test::MockRuntime>) -> Option<String> {
        crate::commands::current_history(&app.state::<Arc<AppState>>()).undo_label
    }

    /// #502: a Relocate by location over two tracks is one "Relocate" entry;
    /// Undo puts both links back (the old files are still missing), Redo
    /// the run's, and the index the lists read follows.
    #[test]
    fn a_relocate_by_location_is_one_undo_for_every_track_it_found() {
        let (dir, app) = app_over_fixture();
        let state = || app.state::<Arc<AppState>>();
        let moved = dir.path().join("moved");
        let tracks: Vec<String> = (1..=2).map(rbl_db::fixture::track_id).collect();
        for at in 1..=2 {
            touch(&moved.join(format!("track{at:03}.mp3")));
        }
        let before: Vec<_> = tracks.iter().map(|t| link_of(&app, t)).collect();
        run(crate::commands::rename_playlist(app.handle().clone(), state(), rbl_db::fixture::playlist_id(0), "Earlier 502".into())).unwrap();

        let found = run(relocate_by_location(
            app.handle().clone(),
            state(),
            tracks.clone(),
            "/fixture/audio".into(),
            moved.to_string_lossy().into_owned(),
            None,
        ))
        .unwrap();
        assert_eq!(found.relocated, 2);
        let after: Vec<_> = tracks.iter().map(|t| link_of(&app, t)).collect();
        assert_ne!(after, before);
        assert!(after.iter().zip(&before).all(|(new, old)| new.1 == old.1), "manual batch preserves stored filenames");
        assert_eq!(undo_label(&app).as_deref(), Some("Relocate"));

        let undone = run(crate::commands::undo_edit(app.handle().clone(), state())).unwrap();
        assert_eq!(tracks.iter().map(|t| link_of(&app, t)).collect::<Vec<_>>(), before, "both tracks in one step");
        assert_eq!(undone.undo_label.as_deref(), Some("Rename Playlist"), "the earlier entry stays below it");
        assert_eq!(undone.redo_label.as_deref(), Some("Relocate"));
        let library = state().library().unwrap();
        let row = library.row_of(&tracks[0]).unwrap();
        assert!(is_missing(library.folder_path.get(row as usize)), "missing again, to relocate anew");

        run(crate::commands::redo_edit(app.handle().clone(), state())).unwrap();
        assert_eq!(tracks.iter().map(|t| link_of(&app, t)).collect::<Vec<_>>(), after);
        let library = state().library().unwrap();
        let row = library.row_of(&tracks[1]).unwrap();
        assert!(!is_missing(library.folder_path.get(row as usize)));
    }

    /// #502: an Auto Relocate run is one "Relocate" entry too, and a run
    /// that found nothing records nothing.
    #[test]
    fn an_auto_relocate_run_is_one_undo() {
        let (dir, app) = app_over_fixture();
        let state = || app.state::<Arc<AppState>>();
        let search = dir.path().join("search");
        std::fs::create_dir_all(&search).unwrap();
        let only = |folders: Vec<String>| RelocateSearch { folders, music: false, video: false, desktop: false };
        let tracks: Vec<String> = (3..=5).map(rbl_db::fixture::track_id).collect();

        let report = run(auto_relocate(app.handle().clone(), state(), only(vec![search.to_string_lossy().into_owned()]), Some(tracks.clone()), None)).unwrap();
        assert_eq!(report.relocated, 0);
        assert_eq!(undo_label(&app), None, "nothing found, nothing recorded");

        touch(&search.join("a/track003.mp3"));
        touch(&search.join("b/track004.mp3"));
        let before: Vec<_> = tracks.iter().map(|t| link_of(&app, t)).collect();
        let report = run(auto_relocate(app.handle().clone(), state(), only(vec![search.to_string_lossy().into_owned()]), Some(tracks.clone()), None)).unwrap();
        assert_eq!((report.relocated, report.unresolved), (2, 1));
        let after: Vec<_> = tracks.iter().map(|t| link_of(&app, t)).collect();
        assert_eq!(after[2], before[2], "the track not found is untouched");
        assert_eq!(after[0].2, Some(rbl_db::file_id::column(&search.join("a/track003.mp3"))), "the file number follows the file");

        let undone = run(crate::commands::undo_edit(app.handle().clone(), state())).unwrap();
        assert!(!undone.can_undo, "one entry for the whole run");
        assert_eq!(tracks.iter().map(|t| link_of(&app, t)).collect::<Vec<_>>(), before);
        run(crate::commands::redo_edit(app.handle().clone(), state())).unwrap();
        assert_eq!(tracks.iter().map(|t| link_of(&app, t)).collect::<Vec<_>>(), after);
    }
}
