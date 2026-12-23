//! The Devices tree's libraries: a stick's own playlists, browsed and
//! edited where they are, as rekordbox's Devices tree does.
//!
//! Every read is of the stick, on a blocking thread, when asked; nothing here
//! touches the user's library. The edits go through
//! [`rbl_export::device_library`], which changes one of the stick's two
//! libraries at a time and publishes the file through the export journal.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rbl_export::device_library::{self as device, Edit, Format};
use rbl_index::device::{DeviceRow, DeviceView};
use serde::{Deserialize, Serialize};
use tauri::State;

use crate::commands::{blocking, MAX_ROWS};
use crate::dto::{cue_colour_css, CueDto, DeviceTrackSourceDto, RowCueDto, RowDto, ViewHandleDto, ViewSpecDto};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::state::{sort_from_wire, AppState};

#[path = "device_import_retry.rs"]
mod import_retry;

// The USB browser is opened on a blocking thread. Keep companion reads bounded
// even when a stick has corrupt file lengths or a very large playlist.
const MAX_BROWSER_EXT_BYTES: u64 = 8 * 1024 * 1024;
const MAX_BROWSER_EXT_VIEW_BYTES: u64 = 64 * 1024 * 1024;

/// One library on a stick, for the tree.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceLibraryDto {
    /// `deviceLibrary` or `oneLibrary`.
    pub format: &'static str,
    /// Tracks in the library, for All Tracks.
    pub tracks: u32,
    /// Playlists and folders in tree order.
    pub nodes: Vec<DeviceNodeDto>,
    pub logical: bool,
    pub edit_revision: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceNodeDto {
    pub id: String,
    /// `"0"` for the top level.
    pub parent_id: String,
    pub name: String,
    pub folder: bool,
    /// Under the Playlists heading: 0 for the top level.
    pub depth: u32,
    /// Tracks in a playlist; children of a folder.
    pub count: u32,
}

/// An edit to a stick's playlists, as the interface sends it. Tracks are
/// the rows' own ids: `file:` and the track's path on the stick.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum DeviceEditDto {
    #[serde(rename = "create")]
    Create { parent: String, name: String, folder: bool },
    #[serde(rename = "rename")]
    Rename { id: String, name: String },
    #[serde(rename = "move")]
    Move { id: String, parent: String, index: usize },
    #[serde(rename = "delete")]
    Delete { id: String },
    /// `duplicates` is the answer to rekordbox's question about tracks the
    /// playlist already holds: true for "Add", false for "Skip".
    #[serde(rename = "add")]
    Add {
        playlist: String,
        tracks: Vec<String>,
        #[serde(default)]
        duplicates: bool,
    },
    #[serde(rename = "remove")]
    Remove { playlist: String, tracks: Vec<String> },
    #[serde(rename = "reorder")]
    Reorder { playlist: String, tracks: Vec<String> },
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceEditResultDto {
    /// The playlist or folder the edit was about; the new one for a create.
    pub id: String,
    /// What changed; 0 when the edit had nothing to do.
    pub changed: u32,
}

/// What a stick's library names beside one of its tracks' audio, kept so the
/// track's waveforms, beat grid and artwork are read from the stick, as
/// rekordbox's Devices tree shows them (#319).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceAssets {
    /// The stick's mount point; the paths below are relative to it.
    pub mount: PathBuf,
    /// The audio the library names, volume-relative, as it spells it.
    pub audio: String,
    /// The `.DAT` the library names, volume-relative; empty for none.
    pub analysis: String,
    /// The artwork image the library names, volume-relative; empty for none.
    pub artwork: String,
    /// The library the row was browsed in and the track's id there, for a
    /// grid edit's write back to the stick (#660). `None` when not known.
    pub library: Option<(Format, u32)>,
}

impl DeviceAssets {
    /// The track's `.DAT` on the stick, or `None` when the library names
    /// none or the file is not there. The path comes from the stick's
    /// database, so it must stay under the stick's root.
    pub fn analysis_dat(&self) -> Option<PathBuf> {
        Self::on_stick(&self.mount, &self.analysis)
    }

    /// A waveform's selected companion, resolved with the stick's filename
    /// spelling. Keep the DAT prerequisite even for EXT and 2EX palettes.
    pub(crate) fn waveform_file(&self, extension: Option<&str>) -> Option<PathBuf> {
        let dat = self.analysis_dat()?;
        let Some(extension) = extension else { return Some(dat) };
        let sibling = rbl_anlz::sibling(&dat, extension);
        Self::on_stick(&self.mount, sibling.strip_prefix(&self.mount).ok()?.to_str()?)
    }

    /// The track's artwork on the stick, under the same rule.
    pub fn artwork_file(&self) -> Option<PathBuf> {
        Self::on_stick(&self.mount, &self.artwork)
    }

    /// The track's audio on the stick, under the same rule.
    pub fn audio_file(&self) -> Option<PathBuf> {
        Self::on_stick(&self.mount, &self.audio)
    }

    /// The file `relative` names under `mount`: the path as spelled when it
    /// is there, otherwise the one the stick's own file system would open
    /// for it, whatever its case (#334). The lookup by directory listing
    /// runs only when the spelling misses, so a stick whose names match
    /// costs nothing more.
    fn on_stick(mount: &Path, relative: &str) -> Option<PathBuf> {
        if relative.is_empty() {
            return None;
        }
        // `resolve_under` only joins (#271), so whether the file is there is
        // asked here: a miss is what sends the lookup to the listings.
        let there = |relative: &str| crate::protocol::resolve_under(mount, relative).filter(|path| plainly_under(mount, path));
        there(relative).or_else(|| find_plain_stick_file(mount, relative, &mut device::StickFiles::new(mount)))
    }
}

/// Resolve alternate device spellings only when every path component is
/// unambiguous and the resulting on-disk path contains no links.
pub(crate) fn find_plain_stick_file(mount: &Path, relative: &str, files: &mut device::StickFiles) -> Option<PathBuf> {
    let found = files.locate(relative);
    let within = found.strip_prefix(mount).ok()?.to_str()?;
    let path = crate::protocol::resolve_under(mount, within)?;
    plainly_under(mount, &path).then_some(path)
}

/// Whether `path` is there below `mount` with no link on the way down.
///
/// A stick is not the user's own data: HFS+, APFS and ext4 sticks can hold
/// symbolic links, and one named where the stick's library expects artwork,
/// a `.DAT` or a track could otherwise hand any file the app can read to the
/// webview, or have Import Playlist copy it into the Music folder. Each part
/// is looked at with `symlink_metadata`, as the backups do, rather than by
/// resolving the whole path: asking a volume for a file's final path fails
/// on some Windows volumes (#271). On Windows a junction counts as a link
/// too.
// perf-ok: one `lstat` per part (four or five for a stick file), only for a
// stick's own track.
pub(crate) fn plainly_under(mount: &Path, path: &Path) -> bool {
    let Ok(below) = path.strip_prefix(mount) else { return false };
    let mut at = mount.to_path_buf();
    let mut any = false;
    for part in below.components() {
        let std::path::Component::Normal(part) = part else { return false };
        at.push(part);
        any = true;
        match std::fs::symlink_metadata(&at) {
            Ok(meta) if !meta.file_type().is_symlink() => {}
            _ => return false,
        }
    }
    any
}

/// The file a deck, the preview or the waveform should open for `track`,
/// given the path its id names. That path is the stick's library spelling
/// joined to the mount; a stick track whose file is not there under that
/// spelling, as on a case-sensitive Linux mount (#334), is looked up as the
/// stick's own file system would find it. Anything else is left as it is,
/// so its own missing-file handling still applies.
pub(crate) fn openable(state: &AppState, track: &str, path: PathBuf) -> PathBuf {
    let Some(assets) = state.device_assets(track) else { return path };
    // perf-ok: one `stat` of the file about to be opened, as rekordbox's own
    // load does; the listings only when that misses.
    if path.exists() {
        return path;
    }
    assets.audio_file().unwrap_or(path)
}

const fn format_name(format: Format) -> &'static str {
    match format {
        Format::DeviceLibrary => "deviceLibrary",
        Format::OneLibrary => "oneLibrary",
    }
}

fn format_from(name: &str) -> AppResult<Format> {
    match name {
        "deviceLibrary" => Ok(Format::DeviceLibrary),
        "oneLibrary" => Ok(Format::OneLibrary),
        other => Err(AppError::new(ErrorKind::Malformed, "That is not a library on the device.").with_detail(format!("format {other:?}"))),
    }
}

fn connected(path: &str) -> AppResult<PathBuf> {
    let mount = PathBuf::from(path);
    if !mount.is_dir() {
        return Err(AppError::new(ErrorKind::NotFound, "That device is no longer connected."));
    }
    Ok(mount)
}

pub(crate) async fn color_names(path: String, format: String) -> AppResult<Vec<String>> {
    blocking("device_color_names", move || {
        let mount = connected(&path)?;
        let format = format_from(&format)?;
        device::color_names_without_recovery(&mount, format)
            .map(Vec::from).map_err(|error| device_error(&error))
    }).await
}

/// What a failed read or write of the stick says. A refused edit is the
/// user's to fix, not a bug.
pub(crate) fn device_error(e: &rbl_export::ExportError) -> AppError {
    match e {
        rbl_export::ExportError::Conflict(message) => AppError::new(ErrorKind::Malformed, message.clone()),
        rbl_export::ExportError::Publication(error) => AppError::new(ErrorKind::Malformed, error.to_string()),
        rbl_export::ExportError::DeviceGone => AppError::new(ErrorKind::NotFound, "That device is no longer connected."),
        other => AppError::new(ErrorKind::Internal, "The device library could not be read or written.").with_detail(other.to_string()),
    }
}

fn id_from(text: &str) -> AppResult<u32> {
    text.parse().map_err(|_| AppError::new(ErrorKind::Malformed, "That playlist is no longer on the device.").with_detail(format!("id {text:?}")))
}

/// The readable libraries on the stick at `path`, Device Library first.
/// A stick without any catalogs answers with none.
#[tauri::command]
pub async fn device_libraries(path: String) -> AppResult<Vec<DeviceLibraryDto>> {
    blocking("device_libraries", move || {
        let mount = connected(&path)?;
        readable_libraries(&mount).map_err(|error| device_error(&error))
    })
    .await
}

/// A damaged catalog must leave a readable sibling visible (#631). If none
/// of the detected catalogs can be read, return the first failure so the
/// Devices tree can distinguish a read error from a blank stick.
fn readable_libraries(mount: &Path) -> rbl_export::Result<Vec<DeviceLibraryDto>> {
    let mut libraries = Vec::new();
    let mut first_error = None;
    let formats = device::playlist_formats(mount)?;
    let initial = device::catalog_revision(mount).ok();
    for format in formats {
        match device::read_playlist(mount, format) {
            Ok(library) => libraries.push(library_dto(&library)),
            Err(error) => {
                tracing::warn!(device = %mount.display(), library = format_name(format), %error, "a library on the device cannot be read");
                first_error.get_or_insert(error);
            }
        }
    }
    if libraries.is_empty() {
        return first_error.map_or(Ok(libraries), Err);
    }
    let revision = first_error.is_none().then(|| device::logical_edit_revision(mount).ok().flatten()).flatten();
    if let Some(primary) = libraries.last_mut() {
        primary.logical = true;
        primary.edit_revision = revision.filter(|revision| Some(revision) == initial.as_ref());
    }
    Ok(libraries)
}

fn library_dto(library: &device::Library) -> DeviceLibraryDto {
    let count = |n: &device::Node| -> u32 {
        let count = if n.folder { library.nodes.iter().filter(|c| c.parent == n.id).count() } else { n.tracks.len() };
        u32::try_from(count).unwrap_or(u32::MAX)
    };
    DeviceLibraryDto {
        format: format_name(library.format),
        tracks: u32::try_from(library.tracks.len()).unwrap_or(u32::MAX),
        logical: false,
        edit_revision: None,
        nodes: library
            .nodes
            .iter()
            .map(|n| DeviceNodeDto {
                id: n.id.to_string(),
                parent_id: n.parent.to_string(),
                name: n.name.clone(),
                folder: n.folder,
                depth: u32::try_from(library.depth(n.id)).unwrap_or(0),
                count: count(n),
            })
            .collect(),
    }
}

/// Applies one edit to one library on the stick at `path`.
#[tauri::command]
pub async fn device_playlist_edit(path: String, format: String, edit: DeviceEditDto, revision: Option<String>) -> AppResult<DeviceEditResultDto> {
    blocking("device_playlist_edit", move || {
        let running = rbl_db::is_rekordbox_app_running();
        if let Some(revision) = revision.as_deref() {
            apply_edit_at_revision(&path, &format, edit, running, Some(revision))
        } else {
            apply_edit(&path, &format, edit, running)
        }
    }).await
}

/// Analyse loose audio already on this stick and add it to its playlist.
/// The exporter publishes the track, analysis and membership together.
#[tauri::command]
pub async fn device_playlist_add_files(
    path: String,
    format: String,
    playlist: String,
    tracks: Vec<String>,
    xdj_r1_support: Option<bool>,
    key_display: Option<crate::key_tag::KeyNotation>,
    revision: Option<String>,
) -> AppResult<DeviceEditResultDto> {
    let key_display = key_display.unwrap_or(crate::key_tag::KeyNotation::Classic);
    blocking("device_playlist_add_files", move || {
        if let Some(refused) = edit_refusal(rbl_db::is_rekordbox_app_running()) {
            return Err(refused);
        }
        let mount = connected(&path)?;
        let volume = rbl_core::durable::VolumeIdentity::capture(&mount)
            .map_err(|error| AppError::new(ErrorKind::NotFound, error.to_string()))?;
        let format = format_from(&format)?;
        let playlist_id = id_from(&playlist)?;
        let before = device::read(&mount, format).map_err(|error| device_error(&error))?;
        let before_count = before
            .node(playlist_id)
            .filter(|node| !node.folder)
            .ok_or_else(|| {
                AppError::new(
                    ErrorKind::NotFound,
                    "That playlist is no longer on the device.",
                )
            })?
            .tracks
            .len();
        let mut sources = Vec::with_capacity(tracks.len());
        for row in &tracks {
            let source = rbl_index::folder::loose_path(row)
                .filter(|source| plainly_under(&mount, source))
                .ok_or_else(|| {
                    AppError::new(
                        ErrorKind::Malformed,
                        "Only audio files on this device can go into its playlist.",
                    )
                })?;
            if !source.is_file() {
                return Err(AppError::new(
                    ErrorKind::NotFound,
                    "A file on this device is no longer there.",
                ));
            }
            let indexed = before
                .tracks
                .iter()
                .any(|track| audio_path(&mount, &track.path) == source);
            sources.push(if indexed {
                rbl_export::SourceTrack {
                    source_path: source.to_path_buf(),
                    ..rbl_export::SourceTrack::default()
                }
            } else {
                crate::analysis::usb_source(source, key_display)?
            });
        }
        volume.check(&mount).map_err(|error| AppError::new(ErrorKind::NotFound, error.to_string()))?;
        rbl_export::add_in_place_to_playlist_with_options(&mount, format, playlist_id, &sources, &rbl_export::ExportOptions {
            xdj_r1_support: xdj_r1_support.unwrap_or(false),
            expected_catalog_revision: revision.as_deref(),
            ..Default::default()
        })
            .map_err(|error| device_error(&error))?;
        let after = device::read(&mount, format).map_err(|error| device_error(&error))?;
        let after_count = after.node(playlist_id).map_or(0, |node| node.tracks.len());
        Ok(DeviceEditResultDto {
            id: playlist,
            changed: u32::try_from(after_count.saturating_sub(before_count)).unwrap_or(u32::MAX),
        })
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CollectionDropOptions {
    revision: String,
    duplicates: bool,
    compatibility_format: Option<rbl_export::CompatibilityFormat>,
    xdj_r1_support: bool,
}

/// Exports missing collection audio and updates both catalogs in one publication.
#[tauri::command]
pub async fn device_playlist_add_collection(
    state: State<'_, Arc<AppState>>,
    path: String,
    format: String,
    playlist: String,
    tracks: Vec<String>,
    options: CollectionDropOptions,
) -> AppResult<DeviceEditResultDto> {
    let state = Arc::clone(&state);
    blocking("device_playlist_add_collection", move || {
        if let Some(refused) = edit_refusal(rbl_db::is_rekordbox_app_running()) {
            return Err(refused);
        }
        let mount = connected(&path)?;
        let format = format_from(&format)?;
        let id = id_from(&playlist)?;
        let before = device::read_playlist(&mount, format).map_err(|error| device_error(&error))?;
        let before_count = before.node(id).filter(|node| !node.folder).map(|node| node.tracks.len())
            .ok_or_else(|| AppError::new(ErrorKind::NotFound, "That playlist is no longer on the device."))?;
        let track_ids = tracks.iter().map(|track| track.parse::<u64>()
            .map_err(|_| AppError::new(ErrorKind::Malformed, "A track is no longer in the collection.")))
            .collect::<AppResult<Vec<_>>>()?;
        let library = state.library()?;
        let share = state.share_root();
        let selection = crate::commands::ExportSelection::from_playlists_and_tracks(&state, &library, &share, &[], &track_ids, false)?;
        let by_id: std::collections::BTreeMap<_, _> = selection.tracks.into_iter().map(|track| (track.id, track)).collect();
        let sources = track_ids.iter().map(|id| by_id.get(id).cloned()
            .ok_or_else(|| AppError::new(ErrorKind::NotFound, "A track is no longer in the collection.")))
            .collect::<AppResult<Vec<_>>>()?;
        rbl_export::add_collection_to_device_playlist(&mount, format, id, &sources, selection.sync.db_id, options.duplicates, &rbl_export::ExportOptions {
            expected_catalog_revision: Some(&options.revision),
            compatibility: options.compatibility_format,
            xdj_r1_support: options.xdj_r1_support,
            ..Default::default()
        }).map_err(|error| device_error(&error))?;
        let after = device::read_playlist(&mount, format).map_err(|error| device_error(&error))?;
        let after_count = after.node(id).map_or(0, |node| node.tracks.len());
        Ok(DeviceEditResultDto {
            id: playlist,
            changed: u32::try_from(after_count.saturating_sub(before_count)).unwrap_or(u32::MAX),
        })
    }).await
}

/// Maps collection ids to their rows in one device library. Missing rows are
/// `None`; callers can export those tracks before asking for the mapping again.
#[tauri::command]
pub async fn device_playlist_collection_tracks(
    state: State<'_, Arc<AppState>>,
    path: String,
    format: String,
    tracks: Vec<String>,
) -> AppResult<Vec<Option<String>>> {
    let state = Arc::clone(&state);
    blocking("device_playlist_collection_tracks", move || {
        let mount = connected(&path)?;
        let format = format_from(&format)?;
        let library = device::read_playlist(&mount, format).map_err(|e| device_error(&e))?;
        let db_id = state
            .read_db(|db| rbl_db::export_info::db_id(db.connection()))
            .map_err(crate::commands::write_error)?;
        Ok(collection_track_rows(&mount, &library, db_id, &tracks))
    })
    .await
}

fn collection_track_rows(mount: &Path, library: &device::Library, db_id: u64, tracks: &[String]) -> Vec<Option<String>> {
    // A library with no id matches no row: a stick row written without a
    // `masterDbId` carries 0 and would read as this library's (#774).
    if db_id == 0 {
        return vec![None; tracks.len()];
    }
    let mut rows = std::collections::HashMap::new();
    for track in &library.tracks {
        if track.master_db_id == db_id && track.master_content_id != 0 {
            rows.entry(track.master_content_id).or_insert_with(|| rbl_index::folder::loose_id(&audio_path(mount, &track.path)));
        }
    }
    tracks.iter().map(|id| id.parse::<u64>().ok().and_then(|id| rows.get(&id).cloned())).collect()
}

/// The rows of `tracks` whose track `playlist` already holds, each once, so
/// the interface can ask rekordbox's Add or Skip question before adding.
/// Only reads the stick.
#[tauri::command]
pub async fn device_playlist_duplicates(path: String, format: String, playlist: String, tracks: Vec<String>) -> AppResult<Vec<String>> {
    blocking("device_playlist_duplicates", move || duplicates_of(&path, &format, &playlist, &tracks)).await
}

fn duplicates_of(path: &str, format: &str, playlist: &str, rows: &[String]) -> AppResult<Vec<String>> {
    let mount = connected(path)?;
    let format = format_from(format)?;
    let library = device::read_playlist(&mount, format).map_err(|e| device_error(&e))?;
    let playlist_id = id_from(playlist)?;
    if library.node(playlist_id).is_none_or(|node| node.folder) {
        return Err(AppError::new(ErrorKind::NotFound, "That playlist is no longer on the device."));
    }
    let ids = track_ids_in(&library, &mount, rows)?;
    let held: std::collections::BTreeSet<u32> = library.held(playlist_id, &ids).into_iter().collect();
    let mut named = std::collections::BTreeSet::new();
    Ok(rows.iter().zip(&ids).filter(|(_, id)| held.contains(id) && named.insert(**id)).map(|(row, _)| row.clone()).collect())
}

/// Why an edit to a stick must be refused, if it must.
///
/// rekordbox holds a connected stick's databases open and writes them on its
/// own (a Devices tree edit, a sync, an export), so this refuses whenever it
/// runs, as the USB export does. The interface greys the edits too, but from
/// a snapshot that can be out of date, and the unsafe-writes override that
/// lets the user's own library be written clears it; neither may decide for
/// a stick. Kept apart from [`apply_edit`] so the rule is tested without a
/// running rekordbox.
pub fn edit_refusal(rekordbox_running: bool) -> Option<AppError> {
    rekordbox_running.then(|| AppError::new(ErrorKind::ReadOnly, "Quit rekordbox before changing this USB's playlists so only one application writes its libraries."))
}

fn apply_edit(path: &str, format: &str, edit: DeviceEditDto, rekordbox_running: bool) -> AppResult<DeviceEditResultDto> {
    apply_edit_at_revision(path, format, edit, rekordbox_running, None)
}

fn apply_edit_at_revision(path: &str, format: &str, edit: DeviceEditDto, rekordbox_running: bool, revision: Option<&str>) -> AppResult<DeviceEditResultDto> {
    if let Some(refused) = edit_refusal(rekordbox_running) {
        return Err(refused);
    }
    let mount = connected(path)?;
    let format = format_from(format)?;
    let edit = match edit {
        DeviceEditDto::Create { parent, name, folder } => Edit::Create { parent: id_from(&parent)?, name, folder },
        DeviceEditDto::Rename { id, name } => Edit::Rename { id: id_from(&id)?, name },
        DeviceEditDto::Move { id, parent, index } => Edit::Move { id: id_from(&id)?, parent: id_from(&parent)?, index },
        DeviceEditDto::Delete { id } => Edit::Delete { id: id_from(&id)? },
        DeviceEditDto::Add { playlist, tracks, duplicates } => {
            Edit::Add { playlist: id_from(&playlist)?, tracks: track_ids(&mount, format, &tracks)?, duplicates }
        }
        DeviceEditDto::Remove { playlist, tracks } => Edit::Remove { playlist: id_from(&playlist)?, tracks: track_ids(&mount, format, &tracks)? },
        DeviceEditDto::Reorder { playlist, tracks } => Edit::Reorder { playlist: id_from(&playlist)?, tracks: track_ids(&mount, format, &tracks)? },
    };
    let applied = if let Some(revision) = revision.filter(|_| device::formats(&mount).len() > 1) {
        device::apply_paired(&mount, revision, &edit)
    } else {
        device::apply_checked(&mount, format, &edit, revision)
    }.map_err(|e| device_error(&e))?;
    tracing::info!(format = format_name(format), changed = applied.changed, "device playlist edit");
    Ok(DeviceEditResultDto { id: applied.id.to_string(), changed: u32::try_from(applied.changed).unwrap_or(u32::MAX) })
}

/// What Import Playlist does with a stick track the collection does not
/// have: the user's choice in Preferences, or the answer to the question
/// rekordbox asks (`importFromDeviceCopySettingWindow`, OK or Cancel).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MissingTracks {
    /// Copy it to `PioneerDJ/Imported from Device` and import it, as
    /// rekordbox's OK does.
    Copy,
    /// Leave it out and import the rest.
    Matched,
    /// Import nothing, as rekordbox's Cancel does.
    Cancel,
}

/// What Import Playlist did with one of a stick's playlists.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceImportResultDto {
    /// The collection playlist made; `None` when nothing was imported.
    pub id: Option<String>,
    /// The name it was given, or the device's name when nothing was made.
    pub name: String,
    /// The name differs from the device's because the top level already
    /// had one by that name.
    pub renamed: bool,
    /// Entries added, a track listed twice counted twice.
    pub tracks: u32,
    /// Entries whose track the collection did not have.
    pub missing: u32,
    /// Files copied to the computer and added to the collection.
    pub copied: u32,
    /// Of those, the tracks given the device's analysis (BPM, key, the
    /// analysis files and cues) and the ones it could not be given to.
    pub analysed: u32,
    pub analysis_failed: u32,
    /// Nothing was imported because a track was missing and the choice was
    /// to cancel.
    pub cancelled: bool,
}

/// What Import Playlist would do with one of a stick's playlists, for the
/// question rekordbox asks before it copies. Only reads.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceImportPlanDto {
    pub name: String,
    /// Entries the stick lists.
    pub listed: u32,
    /// Entries whose track the collection does not have.
    pub missing: u32,
    /// Files to copy for them, each once, and their size.
    pub files: u32,
    pub bytes: u64,
    /// Where they would be copied.
    pub destination: String,
    /// Free space there, when it can be read.
    pub free_bytes: Option<u64>,
}

/// The plan for Import Playlist over a stick's playlist, read-only: how many
/// of its tracks the collection lacks and what copying them takes, for the
/// question rekordbox asks (`import_from_d_ask_file_copy`, 7.2.19
/// @0x1001dc94c, counts the files and sums their sizes for
/// `showCopySetting` @0x1001d860c).
#[tauri::command]
pub async fn device_playlist_import_plan(
    state: State<'_, Arc<AppState>>,
    path: String,
    format: String,
    id: String,
    destination: Option<String>,
) -> AppResult<DeviceImportPlanDto> {
    let reading = Arc::clone(&state);
    blocking("device_playlist_import_plan", move || {
        let plan = read_plan(&reading, &path, &format, &id)?;
        let destination = copy_destination(destination.as_deref())?;
        let copies = plan.copies();
        let (_, pending) = copy_candidates(&plan, &copies, &destination)?;
        Ok(DeviceImportPlanDto {
            name: plan.name.clone(),
            listed: count(plan.entries.len()),
            missing: count(plan.missing()),
            files: count(copies.len()),
            bytes: pending_bytes(&pending),
            free_bytes: rbl_export::device_import::free_space(&destination).ok(),
            destination: destination.to_string_lossy().into_owned(),
        })
    })
    .await
}

/// Import Playlist over a stick's playlist: a playlist at the end of the
/// collection's top level holding the stick playlist's tracks, as
/// rekordbox's Devices tree does (see
/// [`rbl_db::write::Writer::import_device_playlist_entries`]).
///
/// A track the collection does not have is handled as `missing` says.
/// rekordbox asks, and on OK copies each such file to
/// `<Music>/PioneerDJ/Imported from Device` and imports it with the rest
/// [static, rekordbox 7.2.19: `importFromDeviceManager::start` @0x1001dc470,
/// `import_from_d_ask_file_copy` @0x1001dc94c, `importFromDeviceThread::
/// import_from_d_file_copy` @0x1001daa68]; on Cancel it imports nothing.
/// Its Change… picks another folder for the copies
/// (`importFromDeviceCopySettingWindow::buttonClicked` @0x1001d802c,
/// `FileChooser::browseForDirectory`): `destination`, when given.
///
/// Each track copied is given what the stick knows of it: its BPM and key,
/// the stick's analysis files (waveforms, beat grid, cues) and its cues,
/// as rekordbox's import thread does for each track it copies [static,
/// rekordbox 7.2.19 `importFromDeviceThread::run` @0x1001d9618] (see
/// [`prepare_stick_analysis`]). Tracks the collection already had are left
/// as they are, as rekordbox leaves them.
///
/// The stick is only read. The copies are made first, each checked against
/// the stick's file and never over an existing file (see
/// [`rbl_export::device_import`]); then the new tracks and the playlist are
/// written in one transaction. If that write fails, the copies this import
/// made are removed again.
#[tauri::command]
pub async fn device_playlist_import<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    path: String,
    format: String,
    id: String,
    missing: MissingTracks,
    destination: Option<String>,
) -> AppResult<DeviceImportResultDto> {
    let reading = Arc::clone(&state);
    let plan = blocking("device_playlist_import", move || read_plan(&reading, &path, &format, &id)).await?;
    let none = |cancelled: bool| DeviceImportResultDto {
        id: None,
        name: plan.name.clone(),
        renamed: false,
        tracks: 0,
        missing: count(plan.missing()),
        copied: 0,
        analysed: 0,
        analysis_failed: 0,
        cancelled,
    };
    let to_copy = plan.copies();
    let (entries, copies, carried, proofs) = match missing {
        _ if to_copy.is_empty() => (plan.matched_entries(), None, Vec::new(), HashMap::new()),
        MissingTracks::Cancel => return Ok(none(true)),
        MissingTracks::Matched => {
            let entries = plan.matched_entries();
            if entries.is_empty() {
                return Ok(none(false));
            }
            (entries, None, Vec::new(), HashMap::new())
        }
        MissingTracks::Copy => {
            let location = state.location()?;
            if location.is_real_install && rbl_db::is_rekordbox_running() {
                return Err(AppError::new(ErrorKind::ReadOnly, "rekordbox is running. Quit it before making changes."));
            }
            let (entries, copies, carried, proofs) = blocking("device_playlist_import_copy", {
                let plan = plan.clone();
                move || {
                    let destination = copy_destination(destination.as_deref())?;
                    let destination_owner = Arc::new(CopyDestination::capture(&destination).map_err(|error| {
                        AppError::new(ErrorKind::NotFound, "That folder could not be found.").with_detail(error.to_string())
                    })?);
                    let (entries, copies, carried) = copy_missing_at(&plan, &to_copy, &destination, &destination_owner)?;
                    let proofs = device_analysis_proofs(&plan, &carried);
                    let still_connected = check_import_volume(&plan.owner, &plan.mount).and_then(|()| {
                        destination_owner.check().map_err(|error| {
                            AppError::new(ErrorKind::NotFound, "That folder could not be found.").with_detail(error.to_string())
                        })
                    });
                    if let Err(error) = still_connected {
                        if let Err(left) = destination_owner.roll_back(copies) {
                            tracing::warn!(error = %left, "could not remove the copies of a failed device import");
                        }
                        return Err(error);
                    }
                    Ok((entries, (copies, destination_owner), carried, proofs))
                }
            })
            .await?;
            (entries, Some(copies), carried, proofs)
        }
    };

    let made: Arc<parking_lot::Mutex<Option<rbl_db::write::ImportedPlaylist>>> = Arc::default();
    let slot = Arc::clone(&made);
    let name = plan.name.clone();
    let backups = state.backup_dir().to_owned();
    let destination = copies.as_ref().map(|(_, owner)| Arc::clone(owner));
    let written = crate::commands::edit(app.clone(), state.clone(), "device_playlist_import", crate::commands::Touched::Playlists, move |w| {
        if let Some(destination) = destination {
            destination.check()?;
        }
        *slot.lock() = Some(write_device_playlist(w, &backups, &name, &entries, proofs)?);
        Ok(())
    })
    .await;
    let committed = made.lock().take();
    let made = if let Some(made) = committed {
        // A later index refresh can fail after the playlist committed.
        // Its tracks and pending analysis must keep their audio copies.
        written?;
        made
    } else {
        let error = written.err().unwrap_or_else(|| AppError::new(ErrorKind::Internal, "The playlist could not be imported."));
        if let Some((copies, owner)) = copies {
            let rolled_back = blocking("device_playlist_import_roll_back", move || {
                owner.roll_back(copies)
                    .map_err(|e| AppError::new(ErrorKind::Internal, "The music files could not be copied.").with_detail(e.to_string()))
            })
            .await;
            if let Err(left) = rolled_back {
                tracing::warn!(error = %left, "could not remove the copies of a failed device import");
            }
        }
        return Err(error);
    };
    let (mut analysed, mut analysis_failed) = (0_usize, 0_usize);
    if !carried.is_empty() {
        let added = made.added.clone();
        let reused = made.reused.clone();
        let mount = plan.mount.clone();
        let owner = Arc::clone(&plan.owner);
        let writing = Arc::clone(&state);
        (analysed, analysis_failed) = blocking("device_playlist_import_analysis", move || {
            Ok(carry_imported_analysis(&writing, &mount, &added, &reused, &carried, Some(&owner)))
        })
        .await?;
        if !made.added.is_empty() || analysed > 0 {
            // Newly added tracks or a repaired analysis also change the collection.
            crate::commands::reload(app, Arc::clone(&state)).await?;
        }
    }
    tracing::info!(tracks = made.tracks, missing = plan.missing(), copied = made.added.len(), analysed, analysis_failed, "imported a device playlist");
    Ok(DeviceImportResultDto {
        id: Some(made.id),
        renamed: made.name != plan.name,
        name: made.name,
        tracks: count(made.tracks),
        missing: count(plan.missing()),
        copied: count(made.added.len()),
        analysed: count(analysed),
        analysis_failed: count(analysis_failed),
        cancelled: false,
    })
}

fn device_analysis_proofs(plan: &ImportPlan, carried: &[(PathBuf, MissingFile)]) -> HashMap<PathBuf, import_retry::Source> {
    carried.iter().filter_map(|(copy, stick)| {
        let proof = check_import_volume(&plan.owner, &plan.mount)
            .and_then(|()| prepare_stick_analysis(&plan.mount, "", copy, stick))
            .and_then(|analysis| check_copy_proof(stick, copy, &analysis));
        match proof {
            Ok(source) => Some((copy.clone(), source)),
            Err(error) => {
                tracing::warn!(track = %stick.device_id, %error, "could not record the device track's original analysis");
                None
            }
        }
    }).collect()
}

fn check_copy_proof(stick: &MissingFile, copy: &Path, analysis: &PreparedDeviceAnalysis) -> AppResult<import_retry::Source> {
    import_retry::Source::read(stick, copy, analysis)
        .map_err(|error| AppError::new(ErrorKind::Malformed, "The device import's files could not be checked.").with_detail(error.to_string()))
}

fn check_import_volume(owner: &rbl_core::durable::VolumeIdentity, mount: &Path) -> AppResult<()> {
    owner.check(mount).map_err(|error| {
        AppError::new(ErrorKind::NotFound, "That device is no longer connected.").with_detail(error.to_string())
    })
}

struct CopyDestination {
    anchor: PathBuf,
    owner: rbl_core::durable::VolumeIdentity,
}

impl CopyDestination {
    fn capture(destination: &Path) -> std::io::Result<Self> {
        let anchor = destination.ancestors().find(|path| path.is_dir()).ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::NotFound, "no parent folder for the imported audio")
        })?.to_owned();
        let owner = rbl_core::durable::VolumeIdentity::capture(&anchor)?;
        Ok(Self { anchor, owner })
    }

    fn check(&self) -> std::io::Result<()> {
        self.owner.check(&self.anchor)
    }

    fn roll_back(&self, copies: rbl_export::device_import::Copies) -> std::io::Result<()> {
        self.check()?;
        copies.roll_back()
    }
}

fn write_device_playlist(
    writer: &mut rbl_db::write::Writer,
    backups: &Path,
    name: &str,
    entries: &[rbl_db::write::DeviceEntry],
    mut proofs: HashMap<PathBuf, import_retry::Source>,
) -> rbl_db::Result<rbl_db::write::ImportedPlaylist> {
    let library = writer.library().location().master_db.clone();
    writer.import_device_playlist_with(name, entries, |conn, added| {
        for (content, copy) in added {
            if let Some(source) = proofs.remove(copy) {
                import_retry::Receipt::save(backups, &library, conn, content, copy, source)?;
            }
        }
        Ok(())
    })
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// `<Music>/PioneerDJ/Imported from Device`.
fn music_destination() -> AppResult<PathBuf> {
    dirs::audio_dir()
        .map(|music| rbl_export::device_import::destination(&music))
        .ok_or_else(|| AppError::new(ErrorKind::NotFound, "Your Music folder could not be found."))
}

/// Where the copies go: the folder picked with Change…, or
/// `<Music>/PioneerDJ/Imported from Device`. rekordbox only takes a folder
/// that exists (`buttonClicked` @0x1001d8194 checks `File::exists` on the
/// chooser's result), so a picked folder must be a folder already there.
fn copy_destination(chosen: Option<&str>) -> AppResult<PathBuf> {
    match chosen.map(str::trim).filter(|c| !c.is_empty()) {
        None => music_destination(),
        Some(chosen) => {
            let path = PathBuf::from(chosen);
            if path.is_absolute() && path.is_dir() {
                Ok(path)
            } else {
                Err(AppError::new(ErrorKind::NotFound, "That folder could not be found.").with_detail(chosen.to_owned()))
            }
        }
    }
}

/// Reads the stick and plans the import against the collection.
fn read_plan(state: &AppState, path: &str, format: &str, id: &str) -> AppResult<ImportPlan> {
    let mount = connected(path)?;
    let (format, id) = (format_from(format)?, id_from(id)?);
    let stick = StickTracks::read(&mount, format)?;
    let Some(node) = stick.library.node(id).filter(|n| !n.folder) else {
        return Err(AppError::new(ErrorKind::NotFound, "That playlist is no longer on the device."));
    };
    state.read_db(|db| plan_import(db, &stick, node)).map_err(crate::commands::write_error)
}

/// Copies every file in `to_copy` under `destination` (`<Music>/PioneerDJ/
/// Imported from Device`), and gives the plan's entries with each missing track replaced by
/// its copy, and each copy with the stick file it came from. On any failure
/// the copies made so far are removed.
#[cfg(test)]
fn copy_missing(plan: &ImportPlan, files: &[MissingFile], destination: &Path) -> AppResult<CopiedEntries> {
    let owner = CopyDestination::capture(destination).map_err(|error| {
        AppError::new(ErrorKind::NotFound, "That folder could not be found.").with_detail(error.to_string())
    })?;
    copy_missing_at(plan, files, destination, &owner)
}

fn copy_missing_at(
    plan: &ImportPlan,
    to_copy: &[MissingFile],
    destination: &Path,
    owner: &CopyDestination,
) -> AppResult<CopiedEntries> {
    owner.check().map_err(|error| AppError::new(ErrorKind::NotFound, "That folder could not be found.").with_detail(error.to_string()))?;
    let (mut copy_of, pending) = copy_candidates(plan, to_copy, destination)?;
    let bytes = pending_bytes(&pending);
    if bytes > 0 && rbl_export::device_import::free_space(destination).is_ok_and(|free| free < bytes) {
        return Err(AppError::new(ErrorKind::ReadOnly, "There is not enough free space to copy the music files."));
    }
    let mut copies = rbl_export::device_import::Copies::new();
    for (file, wanted) in pending {
        // Earlier files in this batch can have claimed the same name.
        if !copies.files().is_empty() {
            if let Ok(Some(copy)) = rbl_export::device_import::Copies::existing_copy_verified(&file.source, &wanted) {
                copy_of.insert(file.source.clone(), copy);
                continue;
            }
        }
        let transfer = owner.check().and_then(|()| plan.owner.check(&plan.mount))
            .and_then(|()| copies.copy_verified(&file.source, &wanted));
        match transfer {
            Ok(copy) => {
                copy_of.insert(file.source.clone(), copy);
            }
            Err(error) => {
                let detail = format!("{}: {error}", file.source.display());
                if let Err(left) = owner.roll_back(copies) {
                    tracing::warn!(error = %left, "could not remove the copies of a failed device import");
                }
                return Err(AppError::new(ErrorKind::Internal, "The music files could not be copied.").with_detail(detail));
            }
        }
    }
    let entries = plan
        .entries
        .iter()
        .filter_map(|entry| match entry {
            PlanEntry::Matched(content) => Some(rbl_db::write::DeviceEntry::Track(content.clone())),
            PlanEntry::Missing(file) => copy_of.get(&file.source).map(|(copy, _)| rbl_db::write::DeviceEntry::File(copy.clone())),
        })
        .collect();
    let mut seen_copies = std::collections::HashSet::new();
    let carried = to_copy.iter().filter_map(|file| {
        let (copy, verified) = copy_of.get(&file.source)?;
        if !seen_copies.insert(copy) {
            return None;
        }
        let mut file = file.clone();
        file.verified_copy = Some(Box::new(verified.clone()));
        Some((copy.clone(), file))
    }).collect();
    Ok((entries, copies, carried))
}

type CopyCandidates<'a> = (
    HashMap<PathBuf, (PathBuf, rbl_export::device_import::VerifiedAudio)>,
    Vec<(&'a MissingFile, PathBuf)>,
);

fn copy_candidates<'a>(plan: &ImportPlan, files: &'a [MissingFile], destination: &Path) -> AppResult<CopyCandidates<'a>> {
    check_import_volume(&plan.owner, &plan.mount)?;
    let mut existing = HashMap::new();
    let mut pending = Vec::new();
    for file in files {
        // Walk path components instead of canonicalizing on WinFsp mounts.
        if !plainly_under(&plan.mount, &file.source) {
            return Err(AppError::new(ErrorKind::NotFound, "The music files could not be copied.")
                .with_detail(format!("{} is not a file on the device", file.source.display())));
        }
        let wanted = rbl_export::device_import::candidate(destination, &file.artist, &file.album, &file.name);
        if let Ok(Some(copy)) = rbl_export::device_import::Copies::existing_copy_verified(&file.source, &wanted) {
            existing.insert(file.source.clone(), copy);
        } else {
            pending.push((file, wanted));
        }
    }
    Ok((existing, pending))
}

fn pending_bytes(pending: &[(&MissingFile, PathBuf)]) -> u64 {
    pending.iter().fold(0_u64, |bytes, (file, _)| bytes.saturating_add(file.bytes))
}

const DEVICE_IMPORT_BATCH_TRACKS: usize = 32;
const DEVICE_IMPORT_BATCH_BYTES: usize = 32 << 20;

struct ImportFileRevision {
    size: u64,
    modified: Option<std::time::SystemTime>,
    identity: Option<rbl_core::durable::FileIdentity>,
    changed: Option<(i64, i64)>,
}

impl ImportFileRevision {
    fn matches(&self, other: &Self) -> bool {
        self.size == other.size
            && self
                .modified
                .zip(other.modified)
                .is_none_or(|(a, b)| a == b)
            && self
                .identity
                .zip(other.identity)
                .is_none_or(|(a, b)| a == b)
            && self.changed.zip(other.changed).is_none_or(|(a, b)| a == b)
    }
}

fn same_import_source(
    left: Option<&(PathBuf, ImportFileRevision)>,
    right: Option<&(PathBuf, ImportFileRevision)>,
) -> bool {
    match (left, right) {
        (Some((a, before)), Some((b, after))) => a == b && before.matches(after),
        (None, None) => true,
        _ => false,
    }
}

type SourceRevision = (PathBuf, Option<(PathBuf, ImportFileRevision)>);

struct PreparedDeviceAnalysis {
    content: String,
    bpm: u32,
    key: String,
    files: Vec<(&'static str, Vec<u8>)>,
    cues: Vec<rbl_anlz::CueEntry>,
    source: Vec<SourceRevision>,
    recovery: Option<DeviceAnalysisRecovery>,
}

struct DeviceAnalysisRecovery {
    receipt: import_retry::Receipt,
    copy: PathBuf,
    verified: rbl_export::device_import::VerifiedAudio,
}

fn import_analysis_path(mount: &Path, relative: &Path) -> AppResult<Option<PathBuf>> {
    let relative = relative.to_string_lossy();
    let direct = audio_path(mount, &relative);
    let read_error = |error: std::io::Error| {
        AppError::new(ErrorKind::Malformed, "The device's analysis could not be read.")
            .with_detail(format!("{}: {error}", direct.display()))
    };
    let (at, metadata) = match direct.symlink_metadata() {
        Ok(metadata) => (direct, metadata),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let fallback = device::StickFiles::new(mount).locate(&relative);
            match fallback.symlink_metadata() {
                Ok(metadata) => (fallback, metadata),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(read_error(error)),
            }
        }
        Err(error) => return Err(read_error(error)),
    };
    Ok((metadata.is_file() && plainly_under(mount, &at)).then_some(at))
}

fn import_file_revision(file: &std::fs::File) -> AppResult<ImportFileRevision> {
    let metadata = file.metadata().map_err(|e| {
        AppError::new(
            ErrorKind::Malformed,
            "The device's analysis could not be read.",
        )
        .with_detail(e.to_string())
    })?;
    #[cfg(unix)]
    let changed = {
        use std::os::unix::fs::MetadataExt;
        Some((metadata.ctime(), metadata.ctime_nsec()))
    };
    #[cfg(not(unix))]
    let changed = None;
    Ok(ImportFileRevision {
        size: metadata.len(),
        modified: metadata.modified().ok(),
        identity: rbl_core::durable::file_identity(file).ok(),
        changed,
    })
}

fn import_analysis_revision(
    mount: &Path,
    relative: &Path,
) -> AppResult<Option<(PathBuf, ImportFileRevision)>> {
    let Some(at) = import_analysis_path(mount, relative)? else {
        return Ok(None);
    };
    let file = std::fs::File::open(&at).map_err(|e| {
        AppError::new(
            ErrorKind::Malformed,
            "The device's analysis could not be read.",
        )
        .with_detail(e.to_string())
    })?;
    Ok(Some((at, import_file_revision(&file)?)))
}

/// Gives `content`, a track Import Playlist just added from `copy` (a copy
/// of `stick`'s file), what the stick knows of it, as rekordbox does for
/// each track it copies [static, rekordbox 7.2.19 macOS arm64,
/// `importFromDeviceThread::run` @0x1001d9618]: `addTrackFromDevice` adds
/// the track from the device's row (its BPM and key), and
/// `import_device_analysis` @0x1001db460 copies the stick's `.DAT`, `.EXT`
/// and `.2EX` into the share tree and gives them the new file's path
/// (`CAnalyzerIF::initPathAndDeviceCue`), with the device's cues
/// (`getDeviceContentCueInfo`).
///
/// The files go where rekordbox keeps a track's analysis (the UUID-derived
/// path, see [`rbl_db::write::analysis_data_path`]), each `PPTH` the share
/// tree's `?/<file name>` ([`rbl_anlz::share_tree_ppth`]), every other
/// section byte for byte as on the stick. They and the row are one
/// journalled edit ([`crate::file_journal`]), so a failure or a crash
/// leaves neither. Any PCO2 in EXT retains the existing modern-list authority,
/// including empty lists. Without PCO2, validated legacy lists provide DAT
/// memory cues/A–C and EXT D–P; malformed legacy lists add no cue rows.
/// DAT-only exports keep their existing legacy-list handling.
/// [ASSUME: analysis cues agree with the device database; exports write both
/// from the same cues. First-copy import does not override them from SQL.]
/// The stick is only read, and only below its mount point.
/// Prepare only source images here: no collection writer or edit gate is held
/// while USB payloads are read. Resolve companions by the existing import policy.
fn prepare_stick_analysis(
    mount: &Path,
    content: &str,
    copy: &Path,
    stick: &MissingFile,
) -> AppResult<PreparedDeviceAnalysis> {
    let mut source = Vec::new();
    let mut read = |relative: &Path| -> AppResult<Option<rbl_anlz::Anlz>> {
        let Some(at) = import_analysis_path(mount, relative)? else {
            source.push((relative.to_path_buf(), None));
            return Ok(None);
        };
        let read_error = |e: std::io::Error| {
            AppError::new(
                ErrorKind::Malformed,
                "The device's analysis could not be read.",
            )
            .with_detail(format!("{}: {e}", at.display()))
        };
        let mut file = std::fs::File::open(&at).map_err(read_error)?;
        let before = import_file_revision(&file)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).map_err(read_error)?;
        if !before.matches(&import_file_revision(&file)?) {
            return Err(AppError::new(
                ErrorKind::Malformed,
                "The device's analysis changed during import.",
            ));
        }
        let anlz = rbl_anlz::parse(&bytes).map_err(|e| {
            AppError::new(
                ErrorKind::Malformed,
                "The device's analysis could not be read.",
            )
            .with_detail(format!("{}: {e}", at.display()))
        })?;
        source.push((relative.to_path_buf(), Some((at, before))));
        Ok(Some(anlz))
    };
    let dat_relative = Path::new(&stick.analysis);
    let dat = if stick.analysis.trim().is_empty() {
        None
    } else {
        read(dat_relative)?
    };
    let mut files = Vec::new();
    let mut cues = Vec::new();
    if let Some(dat) = dat {
        let ext = read(&dat_relative.with_extension("EXT"))?;
        let two_ex = read(&dat_relative.with_extension("2EX"))?;
        cues = match ext.as_ref() {
            None => dat.legacy_cue_entries(),
            Some(ext) if ext.section(b"PCO2").is_some() => ext.cue_entries(),
            Some(ext) => legacy_device_cues(&dat, ext).unwrap_or_default(),
        };
        let ppth = rbl_anlz::share_tree_ppth(&copy.to_string_lossy());
        files.push(("DAT", dat.with_path(&ppth)));
        for (extension, anlz) in [("EXT", ext), ("2EX", two_ex)] {
            if let Some(anlz) = anlz {
                files.push((extension, anlz.with_path(&ppth)));
            }
        }
    }
    Ok(PreparedDeviceAnalysis {
        content: content.into(),
        bpm: stick.bpm_x100,
        key: stick.key.clone(),
        files,
        cues,
        source,
        recovery: None,
    })
}

/// An EXT without modern cue lists still carries D–P in legacy PCOB;
/// DAT owns A–C and memory cues. Never use this fallback for an explicitly
/// empty PCO2. Stock first-copy loading reads these two legacy layers before
/// looking up optional extended cue details (`load_exported_info` @0x101620b50,
/// @0x101620bd8 and @0x1016216e0, rekordbox 7.2.19 macOS arm64).
pub(crate) fn legacy_device_cues(
    dat: &rbl_anlz::Anlz,
    ext: &rbl_anlz::Anlz,
) -> Option<Vec<rbl_anlz::CueEntry>> {
    let mut cues = Vec::new();
    let mut hot_slots = [false; 17];
    for (anlz, extended) in [(dat, false), (ext, true)] {
        for section in anlz
            .sections
            .iter()
            .filter(|s| s.tag == rbl_core::FourCc::new(b"PCOB"))
        {
            let header = section.header.get(..12)?;
            let list_type = u32::from_be_bytes(header[..4].try_into().ok()?);
            if list_type > 1 {
                return None;
            }
            let count = usize::from(u16::from_be_bytes([header[6], header[7]]));
            let entries = section.as_legacy_cue_entries()?;
            if entries.len() != count {
                return None;
            }
            // The tolerant display decoder must not authorize a partial list.
            let mut consumed = 0usize;
            for entry in &entries {
                let length = section.payload.get(consumed + 8..consumed + 12)?;
                let length = u32::from_be_bytes(length.try_into().ok()?) as usize;
                consumed = consumed.checked_add(length)?;
                if (list_type == 0) != (entry.hot_cue == 0) {
                    return None;
                }
            }
            if consumed != section.payload.len() {
                return None;
            }
            for cue in entries.into_iter().filter(|cue| {
                if extended {
                    (4..=16).contains(&cue.hot_cue)
                } else {
                    cue.hot_cue <= 3
                }
            }) {
                if cue.hot_cue != 0 {
                    let slot = &mut hot_slots[cue.hot_cue as usize];
                    if *slot {
                        return None;
                    }
                    *slot = true;
                }
                cues.push(cue);
            }
        }
    }
    Some(cues)
}

/// One track still owns one durable journal and one row transaction. A failed
/// row returns its journal so reconciliation can use persisted rows after the
/// batch writer is dropped, including a commit followed by a reported error.
fn write_stick_analysis(
    writer: &mut rbl_db::write::Writer,
    state: &AppState,
    location: &rbl_db::LibraryLocation,
    item: &mut PreparedDeviceAnalysis,
    reconcile: &mut Option<crate::file_journal::FileJournal>,
) -> AppResult<()> {
    let key = Some(item.key.as_str()).filter(|k| !k.is_empty());
    if item.files.is_empty() {
        let analysis = rbl_db::write::DeviceAnalysis {
            bpm_x100: item.bpm,
            key,
            analysis_data_path: None,
            cues: &[],
        };
        writer
            .import_device_analysis(&item.content, &analysis)
            .map_err(crate::commands::write_error)?;
        return Ok(());
    }
    let relative = writer
        .analysis_data_path_for(&item.content)
        .map_err(crate::commands::write_error)?;
    let target = rbl_anlz::resolve(&location.share_root, &relative)
        .map_err(|e| crate::analysis::unsafe_analysis_path(&e))?;
    let files: Vec<_> = std::mem::take(&mut item.files)
        .into_iter()
        .map(|(extension, bytes)| {
            (
                if extension == "DAT" {
                    target.clone()
                } else {
                    rbl_anlz::sibling(&target, extension)
                },
                bytes,
            )
        })
        .collect();
    if item.recovery.is_some() {
        // A DAT-only source must not associate the new row with a foreign companion.
        for path in [&target, &rbl_anlz::sibling(&target, "EXT"), &rbl_anlz::sibling(&target, "2EX")] {
            match path.symlink_metadata() {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Ok(_) => return Err(AppError::new(ErrorKind::Conflict, "The track already has files at its analysis destination.")),
                Err(error) => return Err(AppError::new(ErrorKind::Conflict, "The track's analysis destination could not be checked.").with_detail(error.to_string())),
            }
        }
    }
    let bpm_after = if item.bpm > 0 {
        item.bpm
    } else {
        writer
            .library()
            .connection()
            .query_row(
                "SELECT COALESCE(BPM,0) FROM djmdContent WHERE ID=?1",
                [&item.content],
                |r| r.get::<_, u32>(0),
            )
            .map_err(|e| crate::commands::write_error(e.into()))?
    };
    let journal = crate::file_journal::FileJournal::prepare_with(
        writer.library(),
        state.backup_dir(),
        location,
        &item.content,
        bpm_after,
        Some(relative.clone()),
        true,
        &files,
    )?;
    if let Err(error) = journal.publish() {
        journal.rollback()?;
        return Err(error);
    }
    let analysis = rbl_db::write::DeviceAnalysis {
        bpm_x100: item.bpm,
        key,
        analysis_data_path: Some(&relative),
        cues: &item.cues,
    };
    if let Err(error) = writer.import_device_analysis(&item.content, &analysis) {
        *reconcile = Some(journal);
        return Err(crate::commands::write_error(error));
    }
    journal.commit()
}

fn apply_stick_analysis_batch(
    state: &AppState,
    mount: &Path,
    owner: Option<&rbl_core::durable::VolumeIdentity>,
    mut batch: Vec<PreparedDeviceAnalysis>,
    counts: &mut (usize, usize),
) {
    if batch.is_empty() {
        return;
    }
    let _gate = state.edit_gate.lock();
    let _files = state.analysis_write.lock();
    let mut next = 0;
    while next < batch.len() {
        let mut outcomes = Vec::new();
        let mut reconcile = None;
        let prepared = state.location().and_then(|location| {
            crate::file_journal::recover(state.backup_dir(), &location)?;
            let written = state.write(|writer| {
                while next < batch.len() {
                    let item = &mut batch[next];
                    // Only metadata/identity checks here; USB payload reads
                    // happened before opening the bounded batch's writer.
                    let result = owner.map_or(Ok(()), |owner| check_import_volume(owner, mount))
                        .and_then(|()| item
                        .source
                        .iter()
                        .try_for_each(|(relative, expected)| {
                            if same_import_source(
                                expected.as_ref(),
                                import_analysis_revision(mount, relative)?.as_ref(),
                            ) {
                                Ok(())
                            } else {
                                Err(AppError::new(
                                    ErrorKind::Malformed,
                                    "The device's analysis changed during import.",
                                ))
                            }
                        }))
                        .and_then(|()| {
                            if let Some(recovery) = &item.recovery {
                                let fresh = recovery.receipt.still_fresh(
                                    writer.library().connection(), &location.master_db, &item.content,
                                ).map_err(crate::commands::write_error)?;
                                if !fresh {
                                    return Ok(false);
                                }
                                if !recovery.verified.still_at(&recovery.copy).unwrap_or(false) {
                                    return Err(AppError::new(ErrorKind::Malformed, "The copied audio changed during import."));
                                }
                            }
                            write_stick_analysis(writer, state, &location, item, &mut reconcile)?;
                            if item.recovery.is_some() {
                                if let Err(error) = import_retry::Receipt::remove(state.backup_dir(), &location.master_db, &item.content) {
                                    tracing::warn!(track = %item.content, %error, "could not retire a completed device import analysis receipt");
                                }
                            }
                            Ok(true)
                        });
                    let failed = result.is_err();
                    outcomes.push(result);
                    next += 1;
                    if failed {
                        break;
                    }
                }
                Ok(())
            });
            written.map_err(crate::commands::write_error)?;
            if let Some(journal) = reconcile {
                if let Err(error) = journal.reconcile(&location) {
                    // Original precedence: a reconciliation refusal replaces
                    // the row error and leaves its evidence for the next try.
                    if let Some(result) = outcomes.last_mut() {
                        *result = Err(error);
                    }
                }
            }
            Ok(())
        });
        if let Err(error) = prepared {
            outcomes.push(Err(error));
            next += 1;
        }
        let first = next - outcomes.len();
        for (item, result) in batch[first..next].iter().zip(outcomes) {
            match result {
                Ok(true) => counts.0 += 1,
                Ok(false) => {}
                Err(error) => {
                    counts.1 += 1;
                    tracing::warn!(track = %item.content, error = %error, "could not give an imported device track its analysis");
                }
            }
        }
    }
}

/// Source preparation is bounded independently of each track's transaction.
/// Per-track failures preserve the successful prefix and continue in order.
#[cfg(test)]
fn carry_all(
    state: &AppState,
    mount: &Path,
    added: &[(String, PathBuf)],
    carried: &[(PathBuf, MissingFile)],
) -> (usize, usize) {
    carry_imported_analysis(state, mount, added, &[], carried, None)
}

fn carry_imported_analysis(
    state: &AppState,
    mount: &Path,
    added: &[(String, PathBuf)],
    reused: &[(String, PathBuf)],
    carried: &[(PathBuf, MissingFile)],
    owner: Option<&rbl_core::durable::VolumeIdentity>,
) -> (usize, usize) {
    let mut counts = (0, 0);
    let mut batch = Vec::new();
    let mut bytes = 0_usize;
    let mut seen = std::collections::HashSet::new();
    let location = state.location();
    for ((content, file), is_new) in added.iter().map(|entry| (entry, true)).chain(reused.iter().map(|entry| (entry, false))) {
        if !seen.insert(content) {
            continue;
        }
        let Some((_, stick)) = carried.iter().find(|(copy, _)| copy == file) else {
            continue;
        };
        let prepared = location.as_ref().map_err(Clone::clone).and_then(|location| {
            let receipt = import_retry::Receipt::load(state.backup_dir(), &location.master_db, content)
                .map_err(|error| AppError::new(ErrorKind::Malformed, "The device import's pending analysis could not be read.").with_detail(error.to_string()))?;
            if !is_new && receipt.is_none() {
                return Ok(None);
            }
            if let Some(owner) = owner {
                check_import_volume(owner, mount)?;
                if receipt.is_none() {
                    return Err(AppError::new(ErrorKind::Malformed, "The device track's original analysis could not be verified."));
                }
            }
            let mut item = prepare_stick_analysis(mount, content, file, stick)?;
            if let Some(receipt) = receipt {
                let source = check_copy_proof(stick, file, &item)?;
                if !receipt.is_source(file, &source) {
                    return Err(AppError::new(ErrorKind::Malformed, "The source or copied audio changed since the device import."));
                }
                let verified = stick.verified_copy.as_deref().cloned().ok_or_else(|| AppError::new(ErrorKind::Malformed, "The copied audio could not be verified."))?;
                item.recovery = Some(DeviceAnalysisRecovery { receipt, copy: file.clone(), verified });
            }
            Ok(Some(item))
        });
        match prepared {
            Ok(Some(item)) => {
                let size = item
                    .files
                    .iter()
                    .map(|(_, bytes)| bytes.len())
                    .sum::<usize>();
                if !batch.is_empty() && bytes.saturating_add(size) > DEVICE_IMPORT_BATCH_BYTES {
                    apply_stick_analysis_batch(
                        state,
                        mount,
                        owner,
                        std::mem::take(&mut batch),
                        &mut counts,
                    );
                    bytes = 0;
                }
                bytes = bytes.saturating_add(size);
                batch.push(item);
                if batch.len() >= DEVICE_IMPORT_BATCH_TRACKS || bytes >= DEVICE_IMPORT_BATCH_BYTES {
                    apply_stick_analysis_batch(
                        state,
                        mount,
                        owner,
                        std::mem::take(&mut batch),
                        &mut counts,
                    );
                    bytes = 0;
                }
            }
            Ok(None) => {}
            Err(error) => {
                apply_stick_analysis_batch(state, mount, owner, std::mem::take(&mut batch), &mut counts);
                bytes = 0;
                counts.1 += 1;
                tracing::warn!(track = %content, error = %error, "could not give an imported device track its analysis");
            }
        }
    }
    apply_stick_analysis_batch(state, mount, owner, batch, &mut counts);
    counts
}

/// What [`copy_missing`] gives: the entries to write, the copies it made,
/// and each copy with the stick file it came from.
type CopiedEntries = (Vec<rbl_db::write::DeviceEntry>, rbl_export::device_import::Copies, Vec<(PathBuf, MissingFile)>);

/// One library of a stick, with what tells its tracks apart from the
/// collection's.
struct StickTracks {
    mount: PathBuf,
    owner: Arc<rbl_core::durable::VolumeIdentity>,
    format: Format,
    library: device::Library,
    /// For a Device Library track whose row does not say which desktop
    /// track it is (one written before rows carried it): the stick's
    /// `exportLibrary.db` rows by file, which do.
    masters_by_path: std::collections::HashMap<String, (u64, u64)>,
}

impl StickTracks {
    fn read(mount: &Path, format: Format) -> AppResult<Self> {
        let owner = Arc::new(rbl_core::durable::VolumeIdentity::capture(mount).map_err(|error| {
            AppError::new(ErrorKind::NotFound, "That device is no longer connected.").with_detail(error.to_string())
        })?);
        let library = device::read(mount, format).map_err(|e| device_error(&e))?;
        let mut masters_by_path = std::collections::HashMap::new();
        if format == Format::DeviceLibrary && device::formats(mount).contains(&Format::OneLibrary) {
            // Only a help for older rows: a OneLibrary that cannot be read
            // leaves the Device Library's own rows to say what they can (#631).
            match device::read(mount, Format::OneLibrary) {
                Ok(one) => masters_by_path = one.tracks.iter().map(|t| (t.path.clone(), (t.master_db_id, t.master_content_id))).collect(),
                Err(error) => tracing::warn!(device = %mount.display(), %error, "the device's OneLibrary cannot be read; Device Library tracks are matched by their own rows"),
            }
        }
        check_import_volume(&owner, mount)?;
        Ok(Self { mount: mount.to_path_buf(), owner, format, library, masters_by_path })
    }
}

/// A stick file to copy for a track the collection does not have.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MissingFile {
    /// The file on the stick.
    source: PathBuf,
    device_id: u32,
    device_path: String,
    format: &'static str,
    verified_copy: Option<Box<rbl_export::device_import::VerifiedAudio>>,
    /// Its file name, artist and album, for where the copy goes.
    name: String,
    artist: String,
    album: String,
    bytes: u64,
    /// What the stick knows of the track, for the collection track the copy
    /// becomes: its BPM x100, its key by name, and its analysis `.DAT`,
    /// volume-relative (empty for none).
    bpm_x100: u32,
    key: String,
    analysis: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PlanEntry {
    /// The collection's track.
    Matched(String),
    Missing(MissingFile),
}

/// What Import Playlist will write for one of a stick's playlists.
#[derive(Clone)]
struct ImportPlan {
    /// Where the stick is mounted.
    mount: PathBuf,
    owner: Arc<rbl_core::durable::VolumeIdentity>,
    /// The playlist's name on the stick.
    name: String,
    /// Its entries, in the stick's order.
    entries: Vec<PlanEntry>,
}

impl ImportPlan {
    /// The collection's ids for the entries it has, in the stick's order.
    fn contents(&self) -> Vec<String> {
        self.entries
            .iter()
            .filter_map(|e| match e {
                PlanEntry::Matched(content) => Some(content.clone()),
                PlanEntry::Missing(_) => None,
            })
            .collect()
    }

    fn matched_entries(&self) -> Vec<rbl_db::write::DeviceEntry> {
        self.contents().into_iter().map(rbl_db::write::DeviceEntry::Track).collect()
    }

    fn missing(&self) -> usize {
        self.entries.iter().filter(|e| matches!(e, PlanEntry::Missing(_))).count()
    }

    /// The files to copy, each once, in the order the playlist first
    /// lists them.
    fn copies(&self) -> Vec<MissingFile> {
        let mut seen = std::collections::HashSet::new();
        self.entries
            .iter()
            .filter_map(|e| match e {
                PlanEntry::Missing(file) if seen.insert(file.source.clone()) => Some(file.clone()),
                _ => None,
            })
            .collect()
    }
}

/// Works out which collection track each entry of `node` is, in
/// rekordbox's order [static, rekordbox 7.2.19,
/// `importFromDeviceManager::start` @0x1001dc470; 7.2.11 macOS
/// `getMainTrackByDeviceTrack` @0x100464c00]: first a collection track at
/// the same file (`rekordboxDBController::isCollectionSong`, the file on the
/// stick), then the track the entry was exported from, when the stick names
/// this library (the row's `masterDbId` equal to this library's `DBID`,
/// then its `masterContentId`). Read-only.
///
/// A Device Library row written without those ids takes the ids of the
/// stick's `OneLibrary` row for the same file [ASSUME: both libraries of
/// one stick describe the same files].
fn plan_import(db: &rbl_db::Library, stick: &StickTracks, node: &device::Node) -> Result<ImportPlan, rbl_db::DbError> {
    let conn = db.connection();
    let db_id = rbl_db::export_info::db_id(conn)?;
    let live = |content: &str| -> Result<bool, rbl_db::DbError> {
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM djmdContent WHERE ID = ?1 AND rb_local_deleted = 0",
            [content],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    };
    let mut entries = Vec::with_capacity(node.tracks.len());
    for entry in &node.tracks {
        let Some(track) = stick.library.track(*entry) else { continue };
        let file = audio_path(&stick.mount, &track.path);
        let at_file: Option<String> = conn
            .prepare("SELECT ID FROM djmdContent WHERE FolderPath = ?1 AND rb_local_deleted = 0 ORDER BY ID LIMIT 1")?
            .query_map([file.to_string_lossy().as_ref()], |r| r.get(0))?
            .next()
            .transpose()?;
        if let Some(found) = at_file {
            entries.push(PlanEntry::Matched(found));
            continue;
        }
        let (master_db, master_content) = match (track.master_db_id, track.master_content_id) {
            (0, _) | (_, 0) => stick.masters_by_path.get(&track.path).copied().unwrap_or((0, 0)),
            ids => ids,
        };
        if db_id != 0 && master_db == db_id && master_content != 0 {
            let content = master_content.to_string();
            if live(&content)? {
                entries.push(PlanEntry::Matched(content));
                continue;
            }
        }
        // A file the stick's own file system finds under another spelling
        // (#334) is the one to copy.
        // perf-ok: a `stat` or two per missing track, for the size the
        // question shows; the stick's listings only when the spelling misses.
        let source = if file.exists() { file } else { device::StickFiles::new(&stick.mount).locate(&track.path) };
        // A link on the stick is never copied (see `copy_missing`), so its
        // target's size is not asked for either.
        let bytes = if plainly_under(&stick.mount, &source) { std::fs::metadata(&source).map_or(0, |m| m.len()) } else { 0 };
        let name = Path::new(&track.path.replace('\\', "/"))
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        entries.push(PlanEntry::Missing(MissingFile {
            source,
            device_id: track.id,
            device_path: track.path.clone(),
            format: format_name(stick.format),
            verified_copy: None,
            name,
            artist: track.artist.clone(),
            album: track.album.clone(),
            bytes,
            bpm_x100: track.bpm_x100,
            key: track.key.clone(),
            analysis: track.analysis_path.clone(),
        }));
    }
    Ok(ImportPlan { mount: stick.mount.clone(), owner: Arc::clone(&stick.owner), name: node.name.clone(), entries })
}

/// Where a track of the stick plays from: its mount point and the library's
/// volume-relative path. The row id and the edit both come from here, so
/// the two always agree.
fn audio_path(mount: &Path, relative: &str) -> PathBuf {
    mount.join(relative.trim_start_matches(['/', '\\']))
}

/// The stick's track ids behind rows' `file:` ids, in the rows' order.
/// A row that is not a track of this library is refused.
fn track_ids(mount: &Path, format: Format, rows: &[String]) -> AppResult<Vec<u32>> {
    let library = device::read_playlist(mount, format).map_err(|e| device_error(&e))?;
    track_ids_in(&library, mount, rows)
}

fn track_ids_in(library: &device::Library, mount: &Path, rows: &[String]) -> AppResult<Vec<u32>> {
    let mut by_path = HashMap::with_capacity(library.tracks.len());
    for track in &library.tracks {
        by_path.entry(audio_path(mount, &track.path)).and_modify(|id| *id = None).or_insert(Some(track.id));
    }
    let mut aliases = None;
    let mut resolved = HashMap::new();
    let mut files = device::StickFiles::new(mount);
    rows.iter()
        .map(|row| {
            let lookup = || {
                let path = Path::new(row.strip_prefix(rbl_index::folder::LOOSE_PREFIX)?);
                let relative = path.strip_prefix(mount).ok()?.to_str()?;
                crate::protocol::resolve_under(mount, relative)?;
                if let Some(id) = by_path.get(path) {
                    return *id;
                }
                let key = audio_alias_key(mount, relative)?;
                let aliases = aliases.get_or_insert_with(|| {
                    let mut by_alias = HashMap::new();
                    for track in &library.tracks {
                        if let Some(key) = audio_alias_key(mount, &track.path) {
                            by_alias.entry(key).and_modify(|entry| *entry = None).or_insert(Some((track.path.as_str(), track.id)));
                        }
                    }
                    by_alias
                });
                let (catalog_path, id) = aliases.get(&key).copied().flatten()?;
                // A similar name is only a candidate. Both spellings must
                // open the same plain audio file below this mount.
                let on_disk = files.plain_file_identity(relative)?;
                (files.plain_file_identity(catalog_path) == Some(on_disk)).then_some(id)
            };
            (*resolved.entry(row).or_insert_with(lookup))
                .ok_or_else(|| {
                    AppError::new(ErrorKind::Malformed, "Only tracks of this library on the device can go into its playlists.")
                        .with_detail(format!("row {row:?}"))
                })
        })
        .collect()
}

fn audio_alias_key(mount: &Path, relative: &str) -> Option<String> {
    let path = crate::protocol::resolve_under(mount, relative)?;
    let below = path.strip_prefix(mount).ok()?;
    rbl_core::durable::nfc_path(below).to_str().filter(|path| !path.is_empty()).map(str::to_lowercase)
}

/// Opens a library on a stick as a view: one playlist's tracks in its
/// order, or with playlist `0`, every track.
pub async fn open_view(state: &State<'_, Arc<AppState>>, path: String, format: String, playlist: String, spec: &ViewSpecDto) -> AppResult<ViewHandleDto> {
    let handle = Arc::clone(state);
    let parsed = rbl_index::ViewSpec {
        source: rbl_index::TrackSource::Collection,
        sort: sort_from_wire(&spec.sort),
        descending: spec.descending,
        query: spec.query.clone(),
        filter: rbl_index::TrackFilter::default(),
    };
    let field = spec.search_field;
    blocking("open_view", move || {
        let mount = connected(&path)?;
        let format = format_from(&format)?;
        let playlist = id_from(&playlist)?;
        let library = device::read_playlist(&mount, format).map_err(|e| device_error(&e))?;
        let ids: Vec<u32> = if playlist == 0 {
            library.tracks.iter().map(|t| t.id).collect()
        } else {
            library.node(playlist).map(|n| n.tracks.clone()).unwrap_or_default()
        };
        let one_cues = if format == Format::OneLibrary { one_library_cues(&mount) } else { HashMap::new() };
        let rows: Vec<DeviceRow> = ids
            .iter()
            .enumerate()
            .filter_map(|(at, id)| library.track(*id).map(|t| device_row(&mount, t, at)))
            .collect();
        handle.remember_device_assets(&mount, library.tracks.iter().map(|t| assets_of(&mount, format, t)));
        let mut view = DeviceView::open(rows, &parsed, field).with_source(mount.clone(), format_name(format).to_owned());
        let mut remaining = MAX_BROWSER_EXT_VIEW_BYTES;
        let mut cue_rows = HashMap::<u32, usize>::new();
        for at in 0..view.rows.len() {
            let id = view.rows[at].id;
            if let Some(&first) = cue_rows.get(&id) {
                // Playlist occurrences share this exact device row's cues,
                // not another ID that happens to name the same audio path.
                view.rows[at].cues = view.rows[first].cues.clone();
            } else if let Some(track) = library.track(id) {
                view.rows[at].cues = device_cues(&mount, track, format, &one_cues, &mut remaining).into();
                cue_rows.insert(id, at);
            }
        }
        let (view_id, len, generation) = handle.open_device_view(view);
        Ok(ViewHandleDto { view_id, len, gen: generation, totals: None })
    })
    .await
}

#[cfg(test)]
pub(crate) fn browsed_row_id_for_test(mount: &Path, track: &device::Track) -> String {
    row_dto(&device_row(mount, track, 0)).id
}

fn device_row(mount: &Path, track: &device::Track, at: usize) -> DeviceRow {
    DeviceRow {
        id: track.id,
        position: u32::try_from(at + 1).unwrap_or(u32::MAX),
        path: audio_path(mount, &track.path),
        title: track.title.clone(),
        artist: track.artist.clone(),
        album: track.album.clone(),
        genre: track.genre.clone(),
        label: track.label.clone(),
        key: track.key.clone(),
        comment: track.comment.clone(),
        date_added: track.date_added.clone(),
        bpm_x100: track.bpm_x100,
        duration_sec: track.duration_sec,
        rating: track.rating,
        color: track.color,
        analysed: !track.analysis_path.is_empty(),
        has_artwork: !track.artwork_path.is_empty(),
        cues: Arc::default(),
    }
}

/// Read the format's cue source while the view is opened on a blocking thread.
/// A damaged analysis companion cannot make its track disappear from the browser.
fn device_cues(
    mount: &Path,
    track: &device::Track,
    format: Format,
    one_cues: &HashMap<u32, Vec<rbl_index::Cue>>,
    remaining: &mut u64,
) -> Vec<rbl_index::Cue> {
    let mut cues = if format == Format::OneLibrary {
        one_cues.get(&track.id).cloned().unwrap_or_default()
    } else {
        Vec::new()
    };
    // OneLibrary's table owns cue timing and identity. EXT is only needed to
    // supplement memory-cue colors, so most rows need no companion read.
    if *remaining == 0 || (format == Format::OneLibrary && !cues.iter().any(rbl_index::Cue::is_memory)) {
        cues.sort_by_key(|cue| (cue.position_ms, cue.kind));
        return cues;
    }
    let analysis = assets_of(mount, format, track)
        .1
        .analysis_dat()
        .and_then(|dat| match browser_ext_sibling(&dat) {
            // A present EXT owns the cues, even when empty or unreadable.
            BrowserExt::Present(ext) => read_browser_ext(&ext, remaining).map(|file| file.cue_entries()),
            BrowserExt::Missing if format == Format::DeviceLibrary => {
                // DAT-only exports keep legacy PCOB/PCPT cues, under the
                // same bounded reader and view budget as an EXT companion.
                read_browser_ext(&dat, remaining).map(|file| file.legacy_cue_entries())
            }
            BrowserExt::Missing | BrowserExt::Refused => None,
        })
        .unwrap_or_default();
    cues = match format {
        Format::DeviceLibrary => analysis.iter().filter_map(cue_from_analysis).collect(),
        Format::OneLibrary => {
            for cue in &mut cues {
                if cue.is_memory() {
                    cue.memory_colour = analysis
                        .iter()
                        .find(|entry| {
                            entry.hot_cue == 0
                                && entry.time_ms == cue.position_ms
                                && if cue.out_ms > cue.position_ms {
                                    entry.kind == 2 && entry.loop_time_ms == cue.out_ms
                                } else {
                                    entry.kind == 1
                                }
                        })
                        .and_then(|entry| {
                            u8::try_from(entry.library_color())
                                .ok()
                                .filter(|color| *color < 8)
                        });
                }
            }
            cues
        }
    };
    cues.sort_by_key(|cue| (cue.position_ms, cue.kind));
    cues
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BrowserExt {
    Missing,
    Present(PathBuf),
    Refused,
}

/// The DAT already has a validated, plain parent. Resolve only its sibling:
/// an exact-path fast path, or one strict leaf listing for case variants.
/// Refused and ambiguous entries must not be mistaken for genuine absence.
pub(crate) fn browser_ext_sibling(dat: &Path) -> BrowserExt {
    use unicode_normalization::UnicodeNormalization;
    let ext = dat.with_extension("EXT");
    match std::fs::symlink_metadata(&ext) {
        Ok(meta) => return if meta.file_type().is_file() { BrowserExt::Present(ext) } else { BrowserExt::Refused },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return BrowserExt::Refused,
    }
    let Some(parent) = ext.parent() else { return BrowserExt::Refused };
    let Some(name) = ext.file_name().and_then(|name| name.to_str()) else { return BrowserExt::Refused };
    let wanted = name.nfc().collect::<String>().to_lowercase();
    let Ok(entries) = std::fs::read_dir(parent) else { return BrowserExt::Refused };
    let mut found = None;
    for entry in entries {
        let Ok(entry) = entry else { return BrowserExt::Refused };
        if entry.file_name().to_str().is_some_and(|name| name.nfc().collect::<String>().to_lowercase() == wanted) {
            if found.is_some() { return BrowserExt::Refused; }
            found = Some(entry.path());
        }
    }
    let Some(path) = found else { return BrowserExt::Missing };
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_file() => BrowserExt::Present(path),
        _ => BrowserExt::Refused,
    }
}

/// The cue lists of one analysis companion, bounded two ways: a file over
/// [`MAX_BROWSER_EXT_BYTES`] is not opened for reading, and only the bytes
/// actually read count against the view's budget. Waveform sections make up
/// nearly all of a real EXT, so charging the whole file ran a large playlist's
/// budget dry after a few hundred tracks and left every later row without
/// cues. The section frames are still walked to the end of the file with the
/// same checks as [`rbl_anlz::parse`], so a damaged companion is refused as
/// before; only the cue sections' bytes are kept.
fn read_browser_ext(path: &Path, remaining: &mut u64) -> Option<rbl_anlz::Anlz> {
    use std::io::{Seek, SeekFrom};
    const FRAME: u64 = rbl_anlz::SECTION_FRAME as u64;
    if *remaining == 0 {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    if length > MAX_BROWSER_EXT_BYTES {
        return None;
    }
    let mut read_at = |at: u64, len: u64| -> Option<Vec<u8>> {
        if len > *remaining {
            return None;
        }
        file.seek(SeekFrom::Start(at)).ok()?;
        let mut bytes = vec![0; usize::try_from(len).ok()?];
        let read = file.read_exact(&mut bytes);
        *remaining -= len;
        read.ok()?;
        Some(bytes)
    };
    let be32 = |bytes: &[u8], at: usize| u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
    let frame = read_at(0, FRAME.min(length))?;
    if frame.len() < rbl_anlz::SECTION_FRAME || &frame[..4] != b"PMAI" {
        return None;
    }
    let (header_len, file_len) = (u64::from(be32(&frame, 4)), u64::from(be32(&frame, 8)));
    if header_len < FRAME || header_len > length || file_len != length {
        return None;
    }
    let mut sections = Vec::new();
    let mut at = header_len;
    // No section-count cap, to match `rbl_anlz::parse`: the 8 MiB file limit
    // and the view budget (each frame read is charged) already bound the walk.
    while at + FRAME <= length {
        let frame = read_at(at, FRAME)?;
        let (section_header, section_len) = (u64::from(be32(&frame, 4)), u64::from(be32(&frame, 8)));
        if section_len < FRAME || at + section_len > length || section_header < FRAME || section_header > section_len {
            return None;
        }
        if matches!(&frame[..4], b"PCOB" | b"PCO2") {
            let whole = read_at(at, section_len)?;
            let header_end = usize::try_from(section_header).ok()?;
            sections.push(rbl_anlz::Section {
                tag: rbl_core::FourCc::new(&[whole[0], whole[1], whole[2], whole[3]]),
                header: whole[rbl_anlz::SECTION_FRAME..header_end].to_vec(),
                payload: whole[header_end..].to_vec(),
            });
        }
        at += section_len;
    }
    // One to eleven bytes after the last section are not a frame: refuse them
    // as `rbl_anlz::parse` does.
    if at != length {
        return None;
    }
    Some(rbl_anlz::Anlz { header_extra: Vec::new(), sections })
}

fn cue_from_analysis(entry: &rbl_anlz::CueEntry) -> Option<rbl_index::Cue> {
    let kind = u8::try_from(entry.library_kind()).ok()?;
    if !matches!(kind, 0..=3 | 5..=17) || !matches!(entry.kind, 1 | 2) {
        return None;
    }
    Some(rbl_index::Cue {
        kind,
        position_ms: entry.time_ms,
        out_ms: if entry.kind == 2 {
            entry.loop_time_ms
        } else {
            0
        },
        colour: entry.library_color_table_index(),
        memory_colour: u8::try_from(entry.library_color())
            .ok()
            .filter(|color| *color < 8),
        ..Default::default()
    })
}

/// `OneLibrary`'s cue table supplies its own cue identity and timing. The
/// connection is explicitly read-only; malformed individual rows are ignored.
fn one_library_cues(mount: &Path) -> HashMap<u32, Vec<rbl_index::Cue>> {
    let read = || -> rbl_onelibrary::Result<HashMap<u32, Vec<rbl_index::Cue>>> {
        let path = device::playlist_catalog_path(mount, Format::OneLibrary)
            .map_err(|error| rbl_onelibrary::Error::Io(std::io::Error::other(error)))?;
        let copy = rbl_export::snapshot::open_catalog_copy(&path).map_err(std::io::Error::other)?;
        let mut stmt = copy.database().connection().prepare(
            "SELECT content_id, kind, colorTableIndex, inUsec, outUsec FROM cue ORDER BY cue_id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, Option<i64>>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, Option<i64>>(4)?,
            ))
        })?;
        let mut cues: HashMap<u32, Vec<rbl_index::Cue>> = HashMap::new();
        for row in rows {
            let Ok((track, kind, colour, start, end)) = row else {
                continue;
            };
            let (Ok(track), Ok(kind), Ok(position_ms)) = (
                u32::try_from(track),
                u8::try_from(kind),
                u32::try_from(start / 1000),
            ) else {
                continue;
            };
            if start < 0 || !matches!(kind, 0..=17) {
                continue;
            }
            let out_ms = end
                .filter(|end| *end >= 0)
                .and_then(|end| u32::try_from(end / 1000).ok())
                .unwrap_or(0);
            cues.entry(track).or_default().push(rbl_index::Cue {
                kind,
                position_ms,
                out_ms,
                colour: colour
                    .and_then(|value| u8::try_from(value).ok())
                    .unwrap_or(0),
                ..Default::default()
            });
        }
        Ok(cues)
    };
    match read() {
        Ok(cues) => cues,
        Err(error) => {
            tracing::warn!(device = %mount.display(), %error, "OneLibrary cues could not be read");
            HashMap::new()
        }
    }
}

/// A stick track's row id with what its library names beside the audio.
/// Resolve the exact loaded Devices row, rather than the last library
/// browsed for an audio path shared by two databases.
pub(crate) fn grid_assets(source: &DeviceTrackSourceDto, track: &str) -> AppResult<DeviceAssets> {
    let mount = connected(&source.path)?;
    let format = format_from(&source.format)?;
    let row = device::read_grid_track(&mount, format, source.track_id).map_err(|e| device_error(&e))?;
    if rbl_index::folder::loose_id(&audio_path(&mount, &row.path)) != track {
        return Err(AppError::new(ErrorKind::Malformed, "That device row no longer names the loaded audio. Reload it from the device."));
    }
    Ok(assets_of(&mount, format, &row).1)
}

fn assets_of(mount: &Path, format: Format, track: &device::Track) -> (String, DeviceAssets) {
    (
        rbl_index::folder::loose_id(&audio_path(mount, &track.path)),
        DeviceAssets {
            mount: mount.to_path_buf(),
            audio: track.path.clone(),
            analysis: track.analysis_path.clone(),
            artwork: track.artwork_path.clone(),
            library: Some((format, track.id)),
        },
    )
}

/// A window of a device view's rows. Each is a track the deck can play from
/// its file, as an Explorer file is.
pub fn fetch_rows(view: &DeviceView, offset: u32, len: u32) -> AppResult<Vec<RowDto>> {
    if len > MAX_ROWS {
        return Err(AppError::new(ErrorKind::Malformed, "Too many rows requested at once.")
            .with_detail(format!("len {len} exceeds the {MAX_ROWS}-row cap")));
    }
    Ok(view.window(offset as usize, len as usize).iter().map(|row| {
        let mut dto = row_dto(row);
        if let Some((mount, format)) = &view.source {
            dto.device_source = Some(DeviceTrackSourceDto {
                path: mount.to_string_lossy().into_owned(),
                format: format.clone(),
                track_id: row.id,
            });
        }
        dto
    }).collect())
}

/// Cues from the exact on-stick row selected in the Devices tree. Explorer
/// files never carry this source identity and retain the collection route.
#[tauri::command]
pub async fn device_track_cues(path: String, format: String, device_track_id: u32, track: String) -> AppResult<Vec<CueDto>> {
    blocking("device_track_cues", move || {
        const MEMORY_CSS: [&str; 8] = ["#E778F1", "#E33122", "#EBA44A", "#F4E458", "#66DD42", "#56BDF3", "#204FEF", "#8B1EEF"];
        let mount = connected(&path)?;
        let format = format_from(&format)?;
        let library = device::read_without_recovery(&mount, format).map_err(|e| device_error(&e))?;
        let Some(row) = library.track(device_track_id) else { return Ok(Vec::new()) };
        if rbl_index::folder::loose_id(&audio_path(&mount, &row.path)) != track {
            return Ok(Vec::new());
        }
        let assets = assets_of(&mount, format, row).1;
        let Some(dat) = assets.analysis_dat() else { return Ok(Vec::new()) };
        let ext = rbl_anlz::sibling(Path::new(&row.analysis_path), "EXT");
        let ext = ext.to_str().and_then(|relative| DeviceAssets::on_stick(&mount, relative));
        let cue_file = ext.as_deref().unwrap_or(&dat);
        let analysis = rbl_anlz::Anlz::read(cue_file).map_err(|e| AppError::new(ErrorKind::Internal, "The device cues could not be read.").with_detail(e.to_string()))?;
        let entries = if ext.is_some() { analysis.cue_entries() } else { analysis.legacy_cue_entries() };
        Ok(entries.into_iter().map(|cue| {
            let memory = cue.hot_cue == 0;
            let colour = if memory {
                rbl_anlz::cues::memory_colour_of_row(cue.color_id)
                    .and_then(|index| MEMORY_CSS.get(usize::from(index)).map(|css| (*css).to_owned()))
            } else { crate::dto::cue_colour_css(cue.library_color_table_index()) };
            CueDto {
                comment: cue.comment.unwrap_or_default(),
                id: String::new(), // On-stick cues have no collection djmdCue ID.
                position_ms: cue.time_ms,
                out_ms: if cue.kind == 2 { cue.loop_time_ms } else { 0 },
                letter: if (1..=16).contains(&cue.hot_cue) { char::from_u32(u32::from(b'A') + cue.hot_cue - 1).map(|c| c.to_string()).unwrap_or_default() } else { String::new() },
                memory,
                active_loop: cue.active_loop,
                colour,
            }
        }).collect())
    }).await
}

/// The row ids between two positions of a device view, for a shift-click.
pub fn ids_in_range(view: &DeviceView, from: u32, to: u32) -> Vec<String> {
    let (lo, hi) = if from <= to { (from, to) } else { (to, from) };
    let (lo, hi) = (lo as usize, (hi as usize).min(view.len().saturating_sub(1)));
    view.rows.get(lo..=hi).unwrap_or(&[]).iter().map(|r| rbl_index::folder::loose_id(&r.path)).collect()
}

fn row_dto(row: &DeviceRow) -> RowDto {
    let mut hot: Vec<_> = row.cues.iter().filter_map(|cue| cue.hot_letter().map(|letter| (cue.kind, RowCueDto(letter, cue.position_ms, cue_colour_css(cue.colour), cue.out_ms > cue.position_ms)))).collect();
    hot.sort_by_key(|(kind, _)| *kind);
    let memory: Vec<_> = row.cues.iter().filter(|cue| cue.is_memory()).collect();
    let memory_cue_colours = if memory.iter().all(|cue| cue.memory_colour.is_none()) { Vec::new() } else { memory.iter().map(|cue| cue.memory_colour.unwrap_or(u8::MAX)).collect() };
    RowDto {
        id: rbl_index::folder::loose_id(&row.path),
        track_no: row.position,
        title: row.title.clone(),
        artist: row.artist.clone(),
        album: row.album.clone(),
        genre: row.genre.clone(),
        label: row.label.clone(),
        comment: row.comment.clone(),
        bpm_x100: row.bpm_x100,
        key: row.key.clone(),
        duration_sec: row.duration_sec,
        rating: row.rating,
        analysed: u8::from(row.analysed),
        analysis_locked: false,
        date_added: row.date_added.clone(),
        release_date: String::new(),
        date_labels: std::collections::BTreeMap::new(),
        hot_cues: hot.into_iter().map(|(_, cue)| cue).collect(),
        memory_cues: memory.iter().map(|cue| cue.position_ms).collect(),
        memory_cue_colours,
        artwork_hue: 0,
        has_artwork: row.has_artwork,
        file_name: row.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        extra: Some(serde_json::Map::from_iter([("color".to_owned(), serde_json::json!(row.color))])),
        device_source: None,
        // A stick's own row: its file is on the stick, not a collection
        // file that rekordbox could mark missing.
        missing: false,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    /// Runs the public command against a disposable stick and decoded audio,
    /// through analysis and both device database writers.
    #[test]
    fn loose_wav_is_analysed_and_added_without_a_collection_entry_or_audio_copy() {
        let (_src, dest) = stick();
        let local = tempfile::tempdir().unwrap();
        let location = rbl_db::fixture::build(local.path(), rbl_db::fixture::Shape::default()).unwrap();
        let collection_count = || {
            let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
            db.connection().query_row("SELECT COUNT(*) FROM djmdContent", [], |row| row.get::<_, i64>(0)).unwrap()
        };
        let before_collection = collection_count();
        let root = dest.path();
        let original = device::read(root, Format::DeviceLibrary).unwrap();
        let playlist = original.nodes.iter().find(|node| node.name == "Friday").unwrap();
        let existing_ids = playlist.tracks.clone();
        let music = root.join("Music");
        std::fs::create_dir_all(&music).unwrap();
        let wav = music.join("click.wav");
        write_test_wav(&wav);
        let audio = std::fs::read(&wav).unwrap();
        let path = root.to_str().unwrap().to_owned();
        let id = playlist.id.to_string();
        let row = rbl_index::folder::loose_id(&wav);
        let add = || tauri::async_runtime::block_on(device_playlist_add_files(path.clone(), "deviceLibrary".into(), id.clone(), vec![row.clone()], None, None, None));
        assert_eq!(add().unwrap().changed, 1);
        let legacy = device::read(root, Format::DeviceLibrary).unwrap();
        let one = device::read(root, Format::OneLibrary).unwrap();
        assert_eq!(legacy.nodes, one.nodes);
        assert_eq!(legacy.tracks, one.tracks);
        let entries = &legacy.node(playlist.id).unwrap().tracks;
        assert_eq!(&entries[..existing_ids.len()], existing_ids);
        assert_eq!(entries.len(), existing_ids.len() + 1);
        let added = legacy.track(*entries.last().unwrap()).unwrap();
        assert_eq!(added.path, "/Music/click.wav");
        assert_ne!(added.analysis_path, "");
        let dat = root.join(added.analysis_path.trim_start_matches('/'));
        for file in [&dat, &rbl_anlz::sibling(&dat, "EXT"), &rbl_anlz::sibling(&dat, "2EX")] {
            let parsed = rbl_anlz::Anlz::read(file).unwrap();
            assert_eq!(parsed.path().as_deref(), Some("/Music/click.wav"));
        }
        let ext = rbl_anlz::Anlz::read(&rbl_anlz::sibling(&dat, "EXT")).unwrap();
        let preview = ext.section(b"PWV4").unwrap();
        assert_eq!(u32::from_be_bytes(preview.header[0..4].try_into().unwrap()), 6);
        assert_eq!(u32::from_be_bytes(preview.header[4..8].try_into().unwrap()), 1200);
        assert_eq!(preview.payload.len(), 1200 * 6);
        let pdb_bytes = std::fs::read(root.join("PIONEER/rekordbox/export.pdb")).unwrap();
        let pdb = rbl_pdb::Pdb::parse(&pdb_bytes).unwrap();
        let pdb_track = pdb.tables.iter().filter(|table| table.page_type == rbl_pdb::PageType::Tracks)
            .flat_map(|table| pdb.track_rows(table))
            .find(|track| track.id == added.id).unwrap();
        let one_db = rbl_onelibrary::ExportLibrary::open_read_only(
            &root.join("PIONEER/rekordbox/exportLibrary.db"),
        ).unwrap();
        let one_link: Option<u32> = one_db.connection().query_row(
            "SELECT contentLink FROM content WHERE content_id = ?1", [added.id], |row| row.get(0),
        ).unwrap();
        // Stock's Devices preview checks this registration before opening EXT,
        // even for Blue; valid PWV4 bytes alone cannot make it available.
        assert_eq!(pdb_track.content_link, 0x000c_0700);
        assert_eq!(one_link, Some(pdb_track.content_link));
        drop(one_db);
        assert!(rbl_export::verify(root).unwrap().is_ok());
        assert_eq!(std::fs::read(&wav).unwrap(), audio);
        assert!(!root.join("Contents").join("click.wav").exists());
        assert_eq!(collection_count(), before_collection, "the local collection remains unchanged");
        assert_eq!(add().unwrap().changed, 0);
        assert_eq!(device::read(root, Format::DeviceLibrary).unwrap(), legacy);
        assert_eq!(device::read(root, Format::OneLibrary).unwrap(), one);
        assert_eq!(std::fs::read(&wav).unwrap(), audio);
        assert_eq!(collection_count(), before_collection);
    }

    #[cfg(unix)]
    #[test]
    fn owned_loose_preview_registration_is_repaired_without_changing_files() {
        let mut normal_repeat = None;
        for (owned, initial_link) in [(true, 0xc0700), (true, 0), (false, 0)] {
            let (_src, dest) = stick();
            let root = dest.path();
            let initial = device::read(root, Format::DeviceLibrary).unwrap();
            let playlist = initial.nodes.iter().find(|node| node.name == "Friday").unwrap().id;
            let wav = root.join("historical.wav");
            write_test_wav(&wav);
            let mut source = crate::analysis::usb_source(&wav, crate::key_tag::KeyNotation::Classic).unwrap();
            // The historical production add route omitted this metadata only.
            source.metadata.content_link = initial_link;
            rbl_export::add_in_place_to_playlist(root, Format::DeviceLibrary, playlist, &[source]).unwrap();
            let manifest = rbl_export::Manifest::load(root).unwrap();
            let entry = manifest.tracks.iter().find(|track| track.audio == "/historical.wav").unwrap();
            assert_eq!(entry.library_id, 0);
            assert!(entry.in_place);
            assert_eq!(entry.preserved, Some(false));
            assert_eq!(entry.analysis_extensions.len(), 3);
            assert_eq!(entry.analysis_hashes.len(), 3);
            assert_eq!(manifest.generation.as_ref().unwrap().device_sources[&entry.export_id].metadata.content_link, initial_link);
            let track_id = entry.export_id;
            let generation = manifest.generation.as_ref().unwrap();
            let cached = &generation.device_sources[&track_id];
            assert_eq!(cached.source_path, Path::new("historical.wav"));
            let input = generation.inputs.get(&entry.source).unwrap().as_ref().unwrap();
            assert!(input.identity.is_some());
            assert_eq!(Some(input), rbl_export::incremental::revision_fresh(&wav).unwrap().as_ref());
            for extension in ["DAT", "EXT", "2EX"] {
                let relative = format!("{}/ANLZ0000.{extension}", entry.anlz_dir.trim_start_matches('/'));
                let file = root.join(&relative);
                assert_eq!(generation.outputs.get(&relative), Some(&rbl_export::incremental::copy_revision_fresh(&file).unwrap()));
                assert_eq!(entry.analysis_hashes.get(extension), Some(&rbl_export::manifest::hash(&std::fs::read(file).unwrap())));
            }
            let before = device::read(root, Format::DeviceLibrary).unwrap();
            let dat = root.join(before.track(track_id).unwrap().analysis_path.trim_start_matches('/'));
            let files = [wav.clone(), dat.clone(), rbl_anlz::sibling(&dat, "EXT"), rbl_anlz::sibling(&dat, "2EX")];
            let bytes: Vec<_> = files.iter().map(|path| std::fs::read(path).unwrap()).collect();
            if !owned {
                std::fs::remove_file(rbl_export::Manifest::path(root)).unwrap();
            }
            let catalog_links = || {
                let bytes = std::fs::read(root.join("PIONEER/rekordbox/export.pdb")).unwrap();
                let pdb = rbl_pdb::Pdb::parse(&bytes).unwrap();
                let legacy = pdb.track_rows(pdb.table(rbl_pdb::PageType::Tracks).unwrap()).into_iter().find(|track| track.id == track_id).unwrap().content_link;
                let db = rbl_onelibrary::ExportLibrary::open_read_only(&root.join("PIONEER/rekordbox/exportLibrary.db")).unwrap();
                let one: Option<u32> = db.connection().query_row("SELECT contentLink FROM content WHERE content_id = ?1", [track_id], |row| row.get(0)).unwrap();
                (legacy, one)
            };
            assert_eq!(catalog_links(), (initial_link, (initial_link != 0).then_some(initial_link)));
            let add = || tauri::async_runtime::block_on(device_playlist_add_files(
                root.to_str().unwrap().into(), "deviceLibrary".into(), playlist.to_string(),
                vec![rbl_index::folder::loose_id(&wav)], None, None, None,
            ));
            assert_eq!(add().unwrap().changed, 0);
            assert_eq!(catalog_links(), if owned { (0xc0700, Some(0xc0700)) } else { (0, None) });
            assert_eq!(device::read(root, Format::DeviceLibrary).unwrap(), before);
            let one = device::read(root, Format::OneLibrary).unwrap();
            assert_eq!(one.nodes, before.nodes);
            assert_eq!(one.tracks, before.tracks);
            assert_eq!(files.iter().map(|path| std::fs::read(path).unwrap()).collect::<Vec<_>>(), bytes);
            if !owned { continue; } // Adoption without receipts retains the existing zero registration.
            let catalogs = ["export.pdb", "exportLibrary.db"].map(|name| std::fs::read(root.join("PIONEER/rekordbox").join(name)).unwrap());
            let repeat = rbl_export::add_in_place_to_playlist(root, Format::DeviceLibrary, playlist, &[
                rbl_export::SourceTrack { source_path: wav.clone(), ..Default::default() },
            ]).unwrap();
            eprintln!("owned={owned} initial_link={initial_link:x} repeat_up_to_date={} builds={} copied={}", repeat.up_to_date, repeat.metrics.database_builds, repeat.bytes_copied);
            assert!(repeat.up_to_date);
            assert_eq!(repeat.metrics.database_builds, 0);
            if initial_link != 0 {
                normal_repeat = Some((repeat.up_to_date, repeat.metrics.database_builds));
            } else {
                assert_eq!((repeat.up_to_date, repeat.metrics.database_builds), normal_repeat.unwrap(), "repair adds no rebuild beyond the ordinary nonzero-row repeat");
            }
            assert_eq!(repeat.bytes_copied, 0);
            assert_eq!(["export.pdb", "exportLibrary.db"].map(|name| std::fs::read(root.join("PIONEER/rekordbox").join(name)).unwrap()), catalogs);
        }
    }

    #[test]
    fn loose_wav_r1_option_defaults_off_and_enables_additional_library() {
        for enabled in [None, Some(true)] {
            let dest = tempfile::tempdir().unwrap();
            let root = dest.path();
            rbl_export::export(root, &[], &[rbl_export::SourcePlaylist {
                id: 1, name: "Generated R1 test".into(), ..Default::default()
            }]).unwrap();
            let playlist = device::read(root, Format::DeviceLibrary).unwrap().nodes[0].id;
            let wav = root.join("generated.wav");
            write_test_wav(&wav);
            let before = std::fs::read(&wav).unwrap();
            let result = tauri::async_runtime::block_on(device_playlist_add_files(
                root.to_str().unwrap().into(), "deviceLibrary".into(), playlist.to_string(),
                vec![rbl_index::folder::loose_id(&wav)], enabled, None, None,
            )).unwrap();
            assert_eq!(result.changed, 1);
            for name in rbl_export::cbm::FILES {
                assert_eq!(root.join("PIONEER/DBH").join(name).exists(), enabled.unwrap_or(false));
            }
            assert_eq!(std::fs::read(&wav).unwrap(), before);
            assert!(rbl_export::verify(root).unwrap().is_ok());
        }
    }

    fn write_test_wav(path: &Path) {
        let rate = 22_050_u32;
        let frames = rate * 4;
        let mut data = Vec::with_capacity(usize::try_from(frames * 2).unwrap());
        for i in 0..frames {
            let since = i % (rate / 2);
            let sample: i16 = if since < 400 { i16::try_from(20_000 * (400 - since) / 400).unwrap() } else { 0 };
            data.extend_from_slice(&sample.to_le_bytes());
        }
        let len = u32::try_from(data.len()).unwrap();
        let mut wav = Vec::with_capacity(44 + data.len());
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + len).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16_u32.to_le_bytes());
        wav.extend_from_slice(&1_u16.to_le_bytes());
        wav.extend_from_slice(&1_u16.to_le_bytes());
        wav.extend_from_slice(&rate.to_le_bytes());
        wav.extend_from_slice(&(rate * 2).to_le_bytes());
        wav.extend_from_slice(&2_u16.to_le_bytes());
        wav.extend_from_slice(&16_u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&len.to_le_bytes());
        wav.extend_from_slice(&data);
        std::fs::write(path, wav).unwrap();
    }

    /// A stick written by the export pipeline: a folder with a list, and a
    /// list at the top level.
    fn stick() -> (tempfile::TempDir, tempfile::TempDir) {
        let (src, dest) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let tracks: Vec<rbl_export::SourceTrack> = (1..=3_u8)
            .map(|i| {
                let path = src.path().join(format!("t{i}.mp3"));
                std::fs::write(&path, vec![i; 512]).unwrap();
                rbl_export::SourceTrack { id: u64::from(i), source_path: path, title: format!("Track {i}"), artist: "TRIODE".into(), ..Default::default() }
            })
            .collect();
        let playlists = vec![
            rbl_export::SourcePlaylist { id: 10, name: "Sets".into(), folder: true, ..Default::default() },
            rbl_export::SourcePlaylist { id: 11, name: "Friday".into(), parent_id: 10, track_indices: vec![0, 1], ..Default::default() },
            rbl_export::SourcePlaylist { id: 12, name: "Warm Up".into(), track_indices: vec![2], ..Default::default() },
        ];
        rbl_export::export(dest.path(), &tracks, &playlists).unwrap();
        (src, dest)
    }

    fn libraries(mount: &Path) -> Vec<DeviceLibraryDto> {
        device::formats(mount).into_iter().map(|f| library_dto(&device::read(mount, f).unwrap())).collect()
    }

    #[test]
    fn a_stick_lists_both_libraries_with_their_trees() {
        let (_src, dest) = stick();
        let found = libraries(dest.path());
        assert_eq!(found.iter().map(|l| l.format).collect::<Vec<_>>(), ["deviceLibrary", "oneLibrary"]);
        let tree: Vec<(&str, u32, u32, bool)> = found[0].nodes.iter().map(|n| (n.name.as_str(), n.depth, n.count, n.folder)).collect();
        assert_eq!(tree, [("Sets", 0, 1, true), ("Friday", 1, 2, false), ("Warm Up", 0, 1, false)]);
        assert_eq!(found[0].tracks, 3);
    }

    #[test]
    fn outward_drag_uses_a_device_rows_guarded_audio_path() {
        let root = tempfile::tempdir().unwrap();
        let location = rbl_db::fixture::build(&root.path().join("collection"), rbl_db::fixture::Shape {
            tracks: 1, playlists: 0, history_sessions: 0, ..Default::default()
        }).unwrap();
        let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadWrite).unwrap();
        let collection_file = root.path().join("collection.wav");
        std::fs::write(&collection_file, b"collection source").unwrap();
        db.connection().execute("UPDATE djmdContent SET FolderPath = ?1", [collection_file.to_str().unwrap()]).unwrap();
        let (library, _) = rbl_index::load(&db).unwrap();
        let state = AppState::with_backups(root.path().join("backups"));
        state.set_library(library, false, db.schema().db_version, 0, location);
        let mount = root.path().join("device");
        std::fs::create_dir_all(mount.join("Contents")).unwrap();
        let original = mount.join("Contents/MiXeD.wav");
        let variant = mount.join("Contents/mixed.wav");
        let held = mount.join("Contents/held");
        let loose = root.path().join("loose.wav");
        std::fs::write(&loose, b"loose source").unwrap();
        let collection = rbl_db::fixture::track_id(0);
        let track = device::Track { id: 42, path: "/Contents/MiXeD.wav".into(), ..Default::default() };
        let row = row_dto(&device_row(&mount, &track, 0));
        assert_eq!(row.id, rbl_index::folder::loose_id(&original));
        for format in [Format::DeviceLibrary, Format::OneLibrary] {
            std::fs::write(&original, b"device source").unwrap();
            state.remember_device_assets(&mount, [assets_of(&mount, format, &track)]);
            let selection = vec![collection.clone(), rbl_index::folder::loose_id(&loose), row.id.clone(), row.id.clone()];
            let paths = crate::file_drag::track_paths(&state, &selection).unwrap();
            assert_eq!(paths.len(), 3, "device and ordinary sources retain selection deduplication");
            assert_eq!(paths[0], collection_file);
            assert_eq!(paths[1], loose);
            assert_eq!(std::fs::read(&paths[2]).unwrap(), b"device source");
            std::fs::rename(&original, &held).unwrap();
            std::fs::rename(&held, &variant).unwrap();
            let case_sensitive = !original.exists();
            let paths = crate::file_drag::track_paths(&state, &selection).unwrap();
            assert_eq!(std::fs::read(&paths[2]).unwrap(), b"device source");
            if case_sensitive {
                assert_eq!(paths[2], variant, "the native drag receives the actual filename");
                let other = mount.join("Contents/MIXED.wav");
                std::fs::write(&other, b"ambiguous").unwrap();
                assert!(crate::file_drag::track_paths(&state, &selection).is_err(), "the whole selection refuses ambiguous device paths");
                std::fs::remove_file(&other).unwrap();
            }
            std::fs::remove_file(&variant).unwrap();
            assert!(crate::file_drag::track_paths(&state, &selection).is_err(), "a missing device file refuses the whole drag");
            #[cfg(unix)]
            {
                // The raw ID is a real file through a link, but a registered
                // device source must keep the device resolver's containment.
                std::os::unix::fs::symlink(&loose, &original).unwrap();
                assert!(crate::file_drag::track_paths(&state, &selection).is_err(), "a linked device file must not fall back to the raw ID");
                std::fs::remove_file(&original).unwrap();
            }
        }
        assert_eq!(std::fs::read(&loose).unwrap(), b"loose source");
        assert_eq!(std::fs::read(&collection_file).unwrap(), b"collection source");
        let unready = AppState::with_backups(root.path().join("unready-backups"));
        assert!(crate::file_drag::track_paths(&unready, &[rbl_index::folder::loose_id(&loose)]).is_err(), "loose IDs still require the existing library readiness policy");
    }

    /// Overwrites one of the stick's databases with bytes neither reader
    /// takes, as a damaged or half-written file would be.
    fn damage(mount: &Path, format: Format) {
        std::fs::write(mount.join("PIONEER/rekordbox").join(format.file_name()), b"not a database").unwrap();
    }

    #[test]
    fn a_library_that_cannot_be_read_leaves_the_other_in_the_tree() {
        // #631: one unreadable library emptied the whole stick in the tree.
        let (_src, dest) = stick();
        damage(dest.path(), Format::OneLibrary);
        let found = readable_libraries(dest.path()).unwrap();
        assert_eq!(found.iter().map(|l| l.format).collect::<Vec<_>>(), ["deviceLibrary"]);
        let tree: Vec<&str> = found[0].nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(tree, ["Sets", "Friday", "Warm Up"]);

        let (_src, dest) = stick();
        damage(dest.path(), Format::DeviceLibrary);
        let found = readable_libraries(dest.path()).unwrap();
        assert_eq!(found.iter().map(|l| l.format).collect::<Vec<_>>(), ["oneLibrary"]);
        assert_eq!(found[0].tracks, 3);
    }

    #[test]
    fn an_unreadable_catalog_is_not_an_empty_device() {
        let blank = tempfile::tempdir().unwrap();
        let list = || tauri::async_runtime::block_on(device_libraries(blank.path().to_string_lossy().into_owned()));
        assert_eq!(list().unwrap().len(), 0);
        assert!(std::fs::read_dir(blank.path()).unwrap().next().is_none());

        let dir = blank.path().join("PIONEER/rekordbox");
        std::fs::create_dir_all(&dir).unwrap();
        damage(blank.path(), Format::DeviceLibrary);
        let first = list().unwrap_err();
        assert_eq!(first.kind, ErrorKind::Malformed);
        assert!(first.message.starts_with("Cannot read the device library: "));

        damage(blank.path(), Format::OneLibrary);
        let all = list().unwrap_err();
        assert_eq!(all.kind, first.kind);
        assert_eq!(all.message, first.message);
    }

    #[test]
    fn device_browser_identifies_one_logical_tree_and_binds_its_edits() {
        let (_sources, stick) = stick();
        let mount = stick.path();
        let path = mount.to_str().unwrap();
        let found = readable_libraries(mount).unwrap();
        assert_eq!(found.len(), 2);
        assert!(!found[0].logical);
        assert!(found[1].logical);
        let revision = found[1].edit_revision.as_deref().unwrap();
        let friday = found[1].nodes.iter().find(|node| node.name == "Friday").unwrap();
        let edit = |name: &str| DeviceEditDto::Rename { id: friday.id.clone(), name: name.into() };
        assert_eq!(apply_edit_at_revision(path, "oneLibrary", edit("Sunday"), false, Some(revision)).unwrap().changed, 1);
        assert!(apply_edit_at_revision(path, "oneLibrary", edit("Stale"), false, Some(revision)).is_err());
        let reopened = readable_libraries(mount).unwrap();
        assert!(reopened.iter().all(|library| library.nodes.iter().any(|node| node.id == friday.id && node.name == "Sunday")));
        let dir = mount.join("PIONEER/rekordbox");
        std::fs::copy(dir.join("exportLibrary.db"), dir.join("exportSyncCore.db")).unwrap();
        let migrated = readable_libraries(mount).unwrap();
        assert!(migrated[1].logical);
        assert!(migrated[1].edit_revision.is_none());
    }

    fn interrupted_classic_publication() -> (tempfile::TempDir, Vec<u8>) {
        let (_src, dest) = stick();
        let mount = dest.path();
        let catalog = Path::new("PIONEER/rekordbox/export.pdb");
        let target = mount.join(catalog);
        std::fs::remove_file(mount.join("PIONEER/rekordbox/exportLibrary.db")).unwrap();
        let prior = std::fs::read(&target).unwrap();
        rbl_devices::settings::edit::<rbl_devices::settings::SettingsError>(mount, |settings| {
            let mut settings = settings.clone();
            settings.device_library_background = Some(3);
            Ok(settings)
        }).unwrap();
        let next = std::fs::read(&target).unwrap();
        assert_ne!(prior, next, "the normal settings writer produced the replacement catalog");
        let journal = mount.join(".rbxport-publication");
        let staged = journal.join(catalog);
        let previous = journal.join(".previous").join(catalog);
        std::fs::create_dir_all(staged.parent().unwrap()).unwrap();
        std::fs::create_dir_all(previous.parent().unwrap()).unwrap();
        // This is the durable state after moving the old image aside and
        // before publishing its replacement. No scheduling race is needed.
        std::fs::rename(&target, &staged).unwrap();
        std::fs::write(&target, prior).unwrap();
        std::fs::write(journal.join("publication.json"), serde_json::to_vec(&serde_json::json!([{
            "path": catalog, "present": true, "had_target": true, "exact": true
        }])).unwrap()).unwrap();
        std::fs::rename(&target, previous).unwrap();
        assert!(!target.exists());
        (dest, next)
    }

    #[test]
    fn devices_recovers_a_missing_sole_catalog_before_listing_formats() {
        let (dest, expected) = interrupted_classic_publication();
        let mount = dest.path();
        std::fs::create_dir(mount.join(".PIONEER")).unwrap();
        let list = || tauri::async_runtime::block_on(device_libraries(mount.to_string_lossy().into_owned()));
        let first = list().unwrap();
        let journal_after_first = mount.join(".rbxport-publication").exists();
        // General independently reads Orange from the recovered classic PDB.
        let settings = rbl_devices::settings::read(mount);
        assert_eq!(settings.device_library_background, Some(3));
        assert!(!settings.has_one_library);
        assert_eq!(std::fs::read(mount.join("PIONEER/rekordbox/export.pdb")).unwrap(), expected);
        assert_eq!(first.len(), 1, "Devices must not cache the recoverable USB as blank");
        assert!(!journal_after_first, "the tree's first read recovered the publication");
        assert!(first[0].nodes.iter().any(|node| node.name == "Friday" && node.count == 2));
        let clean = contents_under(mount);
        assert_eq!(list().unwrap().len(), 1);
        assert_eq!(contents_under(mount), clean);
    }

    #[test]
    fn devices_leaves_a_split_settings_publication_pending_even_if_the_catalog_is_hidden() {
        for catalog_visible in [true, false] {
            let (dest, _) = interrupted_classic_publication();
            let mount = dest.path();
            let catalog = "PIONEER/rekordbox/export.pdb";
            if catalog_visible {
                // Earlier interruption, before the existing catalog moved aside.
                std::fs::rename(mount.join(".rbxport-publication/.previous").join(catalog), mount.join(catalog)).unwrap();
            }
            let hidden = mount.join(".PIONEER");
            std::fs::create_dir(&hidden).unwrap();
            std::fs::write(hidden.join("DEVSETTING.DAT"), rbl_devices::settings::DevSetting::default().encode()).unwrap();
            let before = contents_under(mount);
            let result = readable_libraries(mount).unwrap_err();
            assert!(result.to_string().contains("Resolve the interrupted USB publication"));
            assert_eq!(contents_under(mount), before);
        }
    }

    #[cfg(unix)]
    #[test]
    fn devices_does_not_recover_through_a_linked_publication_record() {
        let (dest, _) = interrupted_classic_publication();
        let mount = dest.path();
        let record = mount.join(".rbxport-publication/publication.json");
        let external = tempfile::tempdir().unwrap();
        let real_record = external.path().join("publication.json");
        let original = std::fs::read(&record).unwrap();
        std::fs::rename(&record, &real_record).unwrap();
        std::os::unix::fs::symlink(&real_record, &record).unwrap();
        let result = readable_libraries(mount).unwrap_err();
        assert!(result.to_string().contains("unexpected type"));
        assert!(!mount.join("PIONEER/rekordbox/export.pdb").exists());
        assert_eq!(std::fs::read_link(&record).unwrap(), real_record);
        assert_eq!(std::fs::read(&real_record).unwrap(), original);
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_device_read_lease_is_not_an_empty_device() {
        let (_src, dest) = stick();
        let path = dest.path().to_string_lossy().into_owned();
        assert_eq!(tauri::async_runtime::block_on(device_libraries(path.clone())).unwrap().len(), 2);
        let lock = dest.path().join(".rbxport-write.lock");
        if lock.exists() {
            std::fs::remove_file(&lock).unwrap();
        }
        std::os::unix::fs::symlink(&lock, &lock).unwrap();
        let lease_error = rbl_core::durable::read_lease(dest.path()).unwrap_err().to_string();
        let error = tauri::async_runtime::block_on(device_libraries(path)).unwrap_err();
        assert_eq!(error.message, "The device library could not be read or written.");
        assert_eq!(error.detail.as_deref(), Some(lease_error.as_str()));
        assert!(std::fs::symlink_metadata(&lock).unwrap().file_type().is_symlink());
    }

    #[test]
    fn a_settings_only_sibling_does_not_hide_the_device_playlist() {
        use tauri::Manager;

        let (src, dest) = stick();
        let mount = dest.path();
        let path = mount.to_str().unwrap();
        let catalog = "PIONEER/rekordbox/export.pdb";
        std::fs::remove_file(mount.join("PIONEER/rekordbox/exportLibrary.db")).unwrap();
        rbl_devices::settings::edit::<rbl_devices::settings::SettingsError>(mount, |settings| {
            let mut settings = settings.clone();
            settings.device_library_background = Some(3);
            Ok(settings)
        }).unwrap();
        std::fs::create_dir(mount.join(".PIONEER")).unwrap();
        let settings = rbl_devices::settings::DevSetting::default().encode();
        std::fs::write(mount.join(".PIONEER/DEVSETTING.DAT"), &settings).unwrap();

        let mut before = contents_under(mount);
        assert_eq!(rbl_devices::settings::read(mount).device_library_background, Some(3));
        assert!(rbl_export::create_library(mount, None, &[], None).is_err());
        assert!(rbl_devices::settings::edit::<rbl_devices::settings::SettingsError>(mount, |value| {
            let mut settings = value.clone();
            settings.device_library_background = Some(4);
            Ok(settings)
        }).is_err());
        assert_eq!(contents_under(mount), before);

        let list = || tauri::async_runtime::block_on(device_libraries(path.to_owned()));
        let found = list().unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].format, "deviceLibrary");
        let friday = found[0].nodes.iter().find(|node| node.name == "Friday").unwrap();
        assert_eq!(friday.count, 2);

        let app = tauri::test::mock_app();
        app.manage(Arc::new(AppState::with_backups(src.path().join("backups"))));
        let state = app.state::<Arc<AppState>>();
        let spec = serde_json::from_value(serde_json::json!({
            "source": {"kind":"collection"}, "sort":"trackNo", "descending":false, "query":""
        })).unwrap();
        let row_ids = |playlist: &str| {
            let view = tauri::async_runtime::block_on(open_view(
                &state, path.to_owned(), "deviceLibrary".into(), playlist.to_owned(), &spec,
            )).unwrap();
            let rows = state.device_view(view.view_id).unwrap();
            rows.rows.iter().map(|row| row.id).collect::<Vec<_>>()
        };
        let original_rows = row_ids(&friday.id);
        assert_eq!(original_rows, [1, 2]);

        let rename = |name: &str| apply_edit(path, "deviceLibrary", DeviceEditDto::Rename {
            id: friday.id.clone(), name: name.to_owned(),
        }, false);
        assert_eq!(rename("Friday night").unwrap().changed, 1);
        let renamed = list().unwrap();
        let friday = renamed[0].nodes.iter().find(|node| node.id == friday.id).unwrap();
        assert_eq!((friday.name.as_str(), friday.count), ("Friday night", 2));
        assert_eq!(row_ids(&friday.id), original_rows);
        assert_eq!(rbl_devices::settings::read(mount).device_library_background, Some(3));
        let after_catalog = std::fs::read(mount.join(catalog)).unwrap();
        let before_catalog = &mut before.iter_mut().find(|(name, _)| Path::new(name) == Path::new(catalog)).unwrap().1;
        assert_ne!(*before_catalog, after_catalog);
        *before_catalog = after_catalog;
        assert_eq!(contents_under(mount), before);

        std::fs::create_dir(mount.join(".PIONEER/rekordbox")).unwrap();
        std::fs::copy(mount.join(catalog), mount.join(".PIONEER/rekordbox/export.pdb")).unwrap();
        let conflicting = contents_under(mount);
        assert!(list().unwrap_err().message.contains("Both PIONEER and .PIONEER"));
        assert!(rename("Must not write").unwrap_err().message.contains("Both PIONEER and .PIONEER"));
        assert_eq!(contents_under(mount), conflicting);
    }

    #[cfg(unix)]
    #[test]
    fn a_settings_only_sibling_must_have_plain_catalog_paths() {
        let (_src, dest) = stick();
        let mount = dest.path();
        let path = mount.to_str().unwrap();
        let hidden = mount.join(".PIONEER");
        std::fs::create_dir(&hidden).unwrap();
        std::fs::write(hidden.join("DEVSETTING.DAT"), rbl_devices::settings::DevSetting::default().encode()).unwrap();

        let outside = tempfile::tempdir().unwrap();
        let linked = hidden.join("rekordbox");
        std::os::unix::fs::symlink(outside.path(), &linked).unwrap();
        assert!(readable_libraries(mount).unwrap_err().to_string().contains("unexpected type"));
        let edit = DeviceEditDto::Create { parent: "0".into(), name: "Must not write".into(), folder: false };
        assert!(apply_edit(path, "deviceLibrary", edit, false).unwrap_err().message.contains("unexpected type"));
        assert!(std::fs::read_dir(outside.path()).unwrap().next().is_none());

        std::fs::remove_file(&linked).unwrap();
        std::fs::create_dir(&linked).unwrap();
        std::os::unix::fs::symlink(outside.path().join("missing"), linked.join("exportLibrary.db")).unwrap();
        assert!(readable_libraries(mount).unwrap_err().to_string().contains("unexpected type"));
    }

    #[test]
    fn conflicting_library_roots_report_the_reason_without_changing_any_file() {
        let (_src, dest) = stick();
        std::fs::create_dir_all(dest.path().join(".PIONEER/rekordbox")).unwrap();
        std::fs::copy(dest.path().join("PIONEER/rekordbox/export.pdb"), dest.path().join(".PIONEER/rekordbox/export.pdb")).unwrap();
        let snapshot = || files_under(dest.path()).into_iter().map(|name| {
            let bytes = std::fs::read(dest.path().join(&name)).unwrap();
            (name, bytes)
        }).collect::<std::collections::BTreeMap<_, _>>();
        let before = snapshot();
        let error = tauri::async_runtime::block_on(device_libraries(dest.path().to_string_lossy().into_owned())).unwrap_err();
        assert_eq!(error.message, "Both PIONEER and .PIONEER contain libraries. Reconcile them before syncing.");
        assert_eq!(snapshot(), before);
    }

    #[test]
    fn a_device_library_playlist_is_read_for_import_when_the_onelibrary_cannot_be() {
        let (_src, dest) = stick();
        damage(dest.path(), Format::OneLibrary);
        let stick = StickTracks::read(dest.path(), Format::DeviceLibrary).unwrap();
        assert_eq!(stick.library.tracks.len(), 3);
        assert_eq!(stick.masters_by_path.len(), 0);
    }

    #[test]
    fn rows_name_tracks_by_their_file_and_edits_find_them_again() {
        let (_src, dest) = stick();
        let mount = dest.path();
        let library = device::read(mount, Format::OneLibrary).unwrap();
        let rows: Vec<RowDto> = library.tracks.iter().enumerate().map(|(at, t)| row_dto(&device_row(mount, t, at))).collect();
        assert!(rows.iter().all(|r| r.id.starts_with("file:") && Path::new(&r.id["file:".len()..]).is_file()));
        let ids = track_ids(mount, Format::OneLibrary, &[rows[2].id.clone(), rows[0].id.clone()]).unwrap();
        assert_eq!(ids, vec![library.tracks[2].id, library.tracks[0].id]);
        assert!(track_ids(mount, Format::OneLibrary, &["file:/elsewhere/x.mp3".into()]).is_err());
        assert!(track_ids(mount, Format::OneLibrary, &["7".into()]).is_err(), "a library track id is not a device track");
    }

    #[test]
    fn device_playlist_rows_resolve_verified_audio_aliases_and_refuse_ambiguous_rows() {
        let (_src, dest) = stick();
        let mount = dest.path();
        let mut catalog = device::read_playlist(mount, Format::OneLibrary).unwrap();
        let track = catalog.tracks[0].clone();
        let row = rbl_index::folder::loose_id(&audio_path(mount, &track.path));
        catalog.tracks[0].path = track.path.to_uppercase();
        catalog.tracks[0].id = 101;
        assert_eq!(
            track_ids_in(&catalog, mount, &[row.clone(), row.clone()]).unwrap(),
            [101, 101],
        );

        let mut duplicate = catalog.tracks[0].clone();
        duplicate.id = 102;
        let catalog_row = rbl_index::folder::loose_id(&audio_path(mount, &duplicate.path));
        catalog.tracks.push(duplicate);
        for ambiguous in [row, catalog_row] {
            assert!(track_ids_in(&catalog, mount, &[ambiguous]).is_err());
        }
    }

    #[test]
    fn paired_playlist_add_resolves_a_diagnostic_row_by_its_audio_file() {
        let (_src, dest) = stick();
        let mount = dest.path();
        let path = mount.to_str().unwrap();
        let classic = device::read_playlist(mount, Format::DeviceLibrary).unwrap();
        let source = &classic.tracks[0];
        let row = rbl_index::folder::loose_id(&audio_path(mount, &source.path));
        let db = mount.join("PIONEER/rekordbox/exportLibrary.db");
        let conn = rbl_onelibrary::playlists::open_read_write(&db).unwrap();
        conn.execute_batch("PRAGMA foreign_keys=OFF;").unwrap();
        conn.execute(
            "UPDATE content SET path=upper(path), content_id=101 WHERE content_id=?1",
            [source.id],
        ).unwrap();
        conn.execute(
            "UPDATE playlist_content SET content_id=101 WHERE content_id=?1",
            [source.id],
        ).unwrap();
        drop(conn);

        let libraries = readable_libraries(mount).unwrap();
        let logical = libraries.iter().find(|library| library.logical).unwrap();
        let revision = logical.edit_revision.as_deref().unwrap();
        let friday = classic.nodes.iter().find(|node| node.name == "Friday").unwrap();
        let edit = DeviceEditDto::Add {
            playlist: friday.id.to_string(), tracks: vec![row.clone(), row], duplicates: true,
        };
        let applied = apply_edit_at_revision(path, "oneLibrary", edit, false, Some(revision)).unwrap();
        assert_eq!(applied.changed, 2);
        let classic = device::read_playlist(mount, Format::DeviceLibrary).unwrap();
        let one = device::read_playlist(mount, Format::OneLibrary).unwrap();
        assert!(classic.node(friday.id).unwrap().tracks.ends_with(&[source.id, source.id]));
        assert!(one.node(friday.id).unwrap().tracks.ends_with(&[101, 101]));
    }

    #[test]
    fn collection_track_ids_map_only_to_rows_owned_by_this_library() {
        let (_src, dest) = stick();
        let mut library = device::read(dest.path(), Format::OneLibrary).unwrap();
        library.tracks[0].master_db_id = 77;
        library.tracks[0].master_content_id = 101;
        library.tracks[1].master_db_id = 77;
        library.tracks[1].master_content_id = 102;

        assert_eq!(collection_track_rows(dest.path(), &library, 77, &["102".into(), "999".into(), "not-an-id".into()]),
            [Some(rbl_index::folder::loose_id(&audio_path(dest.path(), &library.tracks[1].path))), None, None]);
        assert_eq!(collection_track_rows(dest.path(), &library, 78, &["101".into()]), [None]);
        // A library with no id owns no row, including one a stick wrote with
        // no `masterDbId` (#774).
        library.tracks[2].master_db_id = 0;
        library.tracks[2].master_content_id = 103;
        assert_eq!(collection_track_rows(dest.path(), &library, 0, &["103".into(), "101".into()]), [None, None]);
    }

    #[test]
    fn an_edit_from_the_interface_changes_the_library_it_names() {
        let (_src, dest) = stick();
        let path = dest.path().to_str().unwrap();
        let made = apply_edit(path, "deviceLibrary", DeviceEditDto::Create { parent: "0".into(), name: "Opening".into(), folder: false }, false).unwrap();
        assert_eq!(made.changed, 1);
        let rows: Vec<String> = device::read(dest.path(), Format::DeviceLibrary)
            .unwrap()
            .tracks
            .iter()
            .map(|t| rbl_index::folder::loose_id(&audio_path(dest.path(), &t.path)))
            .collect();
        apply_edit(path, "deviceLibrary", DeviceEditDto::Add { playlist: made.id.clone(), tracks: rows, duplicates: false }, false).unwrap();
        let found = libraries(dest.path());
        let opening = found[0].nodes.iter().find(|n| n.name == "Opening").unwrap();
        assert_eq!(opening.count, 3);
        assert!(!found[1].nodes.iter().any(|n| n.name == "Opening"), "OneLibrary is left as it was");
        let refused = apply_edit(path, "deviceLibrary", DeviceEditDto::Rename { id: made.id, name: "   ".into() }, false).unwrap_err();
        assert!(matches!(refused.kind, ErrorKind::Malformed));
        assert!(apply_edit(path, "elsewhere", DeviceEditDto::Delete { id: "1".into() }, false).is_err());
    }

    #[test]
    fn the_interface_learns_which_rows_a_playlist_holds_and_adds_them_again_only_when_told() {
        let (_src, dest) = stick();
        let path = dest.path().to_str().unwrap();
        for format in ["deviceLibrary", "oneLibrary"] {
            let library = device::read(dest.path(), format_from(format).unwrap()).unwrap();
            let row = |id: u32| rbl_index::folder::loose_id(&audio_path(dest.path(), &library.track(id).unwrap().path));
            let friday = library.nodes.iter().find(|n| n.name == "Friday").unwrap();
            let (inside, outside) = (friday.tracks[0], library.tracks.iter().map(|t| t.id).find(|t| !friday.tracks.contains(t)).unwrap());
            let picked = vec![row(outside), row(inside), row(inside)];
            let held = duplicates_of(path, format, &friday.id.to_string(), &picked).unwrap();
            assert_eq!(held, vec![row(inside)], "{format}: each held row once, the new one not at all");

            let add = |duplicates| {
                apply_edit(path, format, DeviceEditDto::Add { playlist: friday.id.to_string(), tracks: vec![row(outside), row(inside)], duplicates }, false).unwrap()
            };
            assert_eq!(add(false).changed, 1, "{format}: Skip adds only the new track");
            assert_eq!(add(true).changed, 2, "{format}: Add puts both on the end again");
            let after = device::read(dest.path(), format_from(format).unwrap()).unwrap();
            let mut expected = friday.tracks.clone();
            expected.extend([outside, outside, inside]);
            assert_eq!(after.node(friday.id).unwrap().tracks, expected, "{format}");
        }
        // An add the interface sends without the answer skips, as before.
        let edit: DeviceEditDto = serde_json::from_str(r#"{"kind":"add","playlist":"1","tracks":[]}"#).unwrap();
        assert!(matches!(edit, DeviceEditDto::Add { duplicates: false, .. }));
        let edit: DeviceEditDto = serde_json::from_str(r#"{"kind":"add","playlist":"1","tracks":[],"duplicates":true}"#).unwrap();
        assert!(matches!(edit, DeviceEditDto::Add { duplicates: true, .. }));
        assert!(duplicates_of(path, "deviceLibrary", "1", &["file:/elsewhere/x.mp3".into()]).is_err());
        assert!(duplicates_of(path, "deviceLibrary", "999", &[]).is_err(), "a missing target is refused before an export starts");
    }

    #[test]
    fn an_edit_is_refused_while_rekordbox_runs_and_leaves_the_stick_alone() {
        assert!(edit_refusal(false).is_none());
        // The export's own refusal, in the same words but for the edit.
        let refusal = edit_refusal(true).unwrap();
        assert!(matches!(refusal.kind, ErrorKind::ReadOnly));
        assert_eq!(refusal.message, "Quit rekordbox before changing this USB's playlists so only one application writes its libraries.");
        let (_src, dest) = stick();
        let path = dest.path().to_str().unwrap();
        let db = dest.path().join("PIONEER/rekordbox");
        let files = || ["export.pdb", "exportLibrary.db"].map(|f| std::fs::read(db.join(f)).unwrap());
        let before = files();
        for format in ["deviceLibrary", "oneLibrary"] {
            let refused = apply_edit(path, format, DeviceEditDto::Create { parent: "0".into(), name: "Opening".into(), folder: false }, true).unwrap_err();
            assert!(matches!(refused.kind, ErrorKind::ReadOnly));
            assert_eq!(refused.message, refusal.message);
        }
        assert!(files() == before, "a refused edit writes nothing");
        assert!(!dest.path().join(".rbxport-publication").exists());
    }

    /// A collection, and a stick exported from it whose `OneLibrary` names it
    /// as rekordbox's export does (`masterDbId` its `DBID`,
    /// `masterContentId` the track's id). The stick's tracks 1-4 are the
    /// collection's first four, real WAV files so a copy can be imported.
    /// Then, as an XDJ-AZ saves a TAG LIST, a playlist the player wrote:
    /// `TAG LIST` with the fourth, the second and the fourth track again.
    struct Rig {
        dir: tempfile::TempDir,
        _src: tempfile::TempDir,
        stick: tempfile::TempDir,
        location: rbl_db::LibraryLocation,
    }

    const TAG_LIST: i64 = 9001;

    /// A minimal but genuine WAV, `samples` long, so the tag reader opens it.
    fn wav(samples: u32) -> Vec<u8> {
        let data_len = samples * 2;
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16_u32.to_le_bytes());
        out.extend_from_slice(&1_u16.to_le_bytes());
        out.extend_from_slice(&1_u16.to_le_bytes());
        out.extend_from_slice(&44_100_u32.to_le_bytes());
        out.extend_from_slice(&88_200_u32.to_le_bytes());
        out.extend_from_slice(&2_u16.to_le_bytes());
        out.extend_from_slice(&16_u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        out.resize(44 + data_len as usize, 0);
        out
    }

    fn rig() -> Rig {
        rig_with(|_, _| {})
    }

    /// [`rig`] with each stick track as `edit` leaves it before the export.
    fn rig_with(edit: impl Fn(usize, &mut rbl_export::SourceTrack)) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let location = rbl_db::fixture::build(dir.path(), rbl_db::fixture::Shape::default()).unwrap();
        let (src, stick) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let tracks: Vec<rbl_export::SourceTrack> = (0..4_usize)
            .map(|i| {
                let path = src.path().join(format!("t{i}.wav"));
                std::fs::write(&path, wav(4410 * (u32::try_from(i).unwrap() + 1))).unwrap();
                let mut track = rbl_export::SourceTrack {
                    id: rbl_db::fixture::track_id(i).parse().unwrap(),
                    source_path: path,
                    title: format!("Track {i}"),
                    artist: "TRIODE".into(),
                    ..Default::default()
                };
                edit(i, &mut track);
                track
            })
            .collect();
        let playlists = vec![rbl_export::SourcePlaylist { id: 11, name: "Friday".into(), track_indices: vec![0, 1], ..Default::default() }];
        rbl_export::export(stick.path(), &tracks, &playlists).unwrap();
        let one = stick.path().join("PIONEER/rekordbox/exportLibrary.db");
        let conn = rbl_onelibrary::playlists::open_read_write(&one).unwrap();
        conn.execute("UPDATE content SET masterDbId = 1000000001", []).unwrap();
        drop(conn);
        let library = device::read(stick.path(), Format::OneLibrary).unwrap();
        let stick_id = |i: usize| -> i64 {
            let master: u64 = rbl_db::fixture::track_id(i).parse().unwrap();
            i64::from(library.tracks.iter().find(|t| t.master_content_id == master).unwrap().id)
        };
        let change = rbl_onelibrary::playlists::Change {
            create: vec![rbl_onelibrary::playlists::PlaylistRow { id: TAG_LIST, parent: 0, name: "TAG LIST".into(), attribute: 0, sequence: 5 }],
            contents: vec![(TAG_LIST, vec![stick_id(3), stick_id(1), stick_id(3)])],
            ..Default::default()
        };
        rbl_onelibrary::playlists::apply(&one, &change).unwrap();
        Rig { dir, _src: src, stick, location }
    }

    impl Rig {
        fn plan(&self, format: Format, name: &str) -> ImportPlan {
            let stick = StickTracks::read(self.stick.path(), format).unwrap();
            let node = stick.library.nodes.iter().find(|n| n.name == name).unwrap().clone();
            let db = rbl_db::Library::open(self.location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
            plan_import(&db, &stick, &node).unwrap()
        }

        fn writer(&self) -> rbl_db::write::Writer {
            rbl_db::write::Writer::open(self.location.clone(), self.dir.path().join("backups")).unwrap()
        }

        /// Makes the stick say track `i` came from another library, so the
        /// collection does not have it.
        fn came_from_elsewhere(&self, i: usize) {
            let one = self.stick.path().join("PIONEER/rekordbox/exportLibrary.db");
            let conn = rbl_onelibrary::playlists::open_read_write(&one).unwrap();
            conn.execute("UPDATE content SET masterDbId = 42 WHERE masterContentId = ?1", [rbl_db::fixture::track_id(i)]).unwrap();
        }

        fn entries(&self, playlist: &str) -> Vec<String> {
            let db = rbl_db::Library::open(self.location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
            let mut stmt = db
                .connection()
                .prepare("SELECT ContentID FROM djmdSongPlaylist WHERE PlaylistID = ?1 AND rb_local_deleted = 0 ORDER BY TrackNo")
                .unwrap();
            stmt.query_map([playlist], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
        }

        fn sticks_file(&self, i: usize) -> PathBuf {
            let library = device::read(self.stick.path(), Format::OneLibrary).unwrap();
            let master: u64 = rbl_db::fixture::track_id(i).parse().unwrap();
            audio_path(self.stick.path(), &library.tracks.iter().find(|t| t.master_content_id == master).unwrap().path)
        }
    }

    fn ids(indices: &[usize]) -> Vec<String> {
        indices.iter().map(|&i| rbl_db::fixture::track_id(i)).collect()
    }

    /// Every file under `dir`, relative to it.
    fn files_under(dir: &Path) -> Vec<String> {
        fn walk(dir: &Path, root: &Path, out: &mut Vec<String>) {
            let Ok(entries) = std::fs::read_dir(dir) else { return };
            for entry in entries {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, root, out);
                } else {
                    out.push(path.strip_prefix(root).unwrap().to_string_lossy().into_owned());
                }
            }
        }
        let mut out = Vec::new();
        walk(dir, dir, &mut out);
        out.sort();
        out
    }

    #[test]
    fn a_tag_list_the_player_saved_finds_its_tracks_in_the_collection() {
        let rig = rig();
        let plan = rig.plan(Format::OneLibrary, "TAG LIST");
        assert_eq!((plan.name.as_str(), plan.contents(), plan.missing()), ("TAG LIST", ids(&[3, 1, 3]), 0));
        assert_eq!(plan.copies(), []);
        // And it lands as rekordbox's Import Playlist leaves it: at the end
        // of the top level (the fixture has Playlist 0-2 at Seq 0-2), in
        // the player's order, the repeated track twice.
        let made = rig.writer().import_device_playlist_entries(&plan.name, &plan.matched_entries()).unwrap();
        let db = rbl_db::Library::open(rig.location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
        let (seq, parent): (i64, String) = db
            .connection()
            .query_row("SELECT Seq, ParentID FROM djmdPlaylist WHERE ID = ?1", [&made.id], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!((made.name.as_str(), seq, parent.as_str()), ("TAG LIST", 3, "root"));
        assert_eq!(rig.entries(&made.id), ids(&[3, 1, 3]));
    }

    #[test]
    fn the_device_library_finds_its_tracks_through_the_sticks_onelibrary() {
        // This export left export.pdb's MASTERDBID blank, so the stick's
        // OneLibrary row for the same file says where the track came from.
        let rig = rig();
        assert_eq!(rig.plan(Format::DeviceLibrary, "Friday").contents(), ids(&[0, 1]));
    }

    #[test]
    fn a_track_from_another_library_or_gone_from_this_one_is_missing() {
        let rig = rig();
        rig.came_from_elsewhere(1);
        let plan = rig.plan(Format::OneLibrary, "TAG LIST");
        assert_eq!((plan.contents(), plan.missing()), (ids(&[3, 3]), 1));
        let copies = plan.copies();
        assert_eq!(copies.len(), 1);
        assert_eq!(copies[0].source, rig.sticks_file(1));
        assert_eq!((copies[0].artist.as_str(), copies[0].bytes), ("TRIODE", 44 + 4410 * 2 * 2));
        rig.writer().delete_track(&rbl_db::fixture::track_id(3)).unwrap();
        let plan = rig.plan(Format::OneLibrary, "TAG LIST");
        assert_eq!((plan.contents().len(), plan.entries.len(), plan.missing()), (0, 3, 3));
        // Track 3 is listed twice but copied once.
        assert_eq!(plan.copies().len(), 2);
    }

    #[test]
    fn a_collection_track_at_the_sticks_own_file_comes_first() {
        // rekordbox looks for the file before the exported-from id.
        let rig = rig();
        let file = rig.sticks_file(1);
        rbl_db::fixture::point_at_audio(&rig.location, 20, &file.to_string_lossy(), 300).unwrap();
        assert_eq!(rig.plan(Format::OneLibrary, "TAG LIST").contents(), ids(&[3, 20, 3]));
    }

    #[test]
    fn copying_the_missing_tracks_imports_the_whole_playlist() {
        // rekordbox's OK: the tracks the collection lacks are copied to
        // PioneerDJ/Imported from Device/Contents/<Artist>/<Album>/ and the
        // playlist is imported complete, in the device's order.
        let rig = rig();
        rig.came_from_elsewhere(3);
        let plan = rig.plan(Format::OneLibrary, "TAG LIST");
        assert_eq!(plan.missing(), 2);
        let music = tempfile::tempdir().unwrap();
        let destination = rbl_export::device_import::destination(music.path());
        let stick_file = rig.sticks_file(3);
        let stick_bytes = std::fs::read(&stick_file).unwrap();
        let (entries, copies, _) = copy_missing(&plan, &plan.copies(), &destination).unwrap();
        let copy = destination.join("Contents/TRIODE/UnknownAlbum").join(stick_file.file_name().unwrap());
        assert_eq!(copies.files(), std::slice::from_ref(&copy), "the track listed twice is copied once");
        assert_eq!(std::fs::read(&copy).unwrap(), stick_bytes);
        let made = rig.writer().import_device_playlist_entries(&plan.name, &entries).unwrap();
        assert_eq!(made.added.len(), 1);
        let new_track = made.added[0].0.clone();
        assert_eq!(made.added[0].1, copy);
        assert_eq!(rig.entries(&made.id), vec![new_track.clone(), rbl_db::fixture::track_id(1), new_track]);
        assert_eq!(std::fs::read(&stick_file).unwrap(), stick_bytes, "the stick is only read");
    }

    #[test]
    fn importing_the_same_playlist_again_uses_the_earlier_copies() {
        // rekordbox's second import of the playlist asked nothing and made no
        // copy: "P186 (1)" held the two tracks the first import made [OBS
        // rekordbox 7.2.14, chris-win11, #198].
        let rig = rig();
        rig.came_from_elsewhere(3);
        let music = tempfile::tempdir().unwrap();
        let destination = rbl_export::device_import::destination(music.path());
        let plan = rig.plan(Format::OneLibrary, "TAG LIST");
        let (entries, _, _) = copy_missing(&plan, &plan.copies(), &destination).unwrap();
        let first = rig.writer().import_device_playlist_entries(&plan.name, &entries).unwrap();
        let plan = rig.plan(Format::OneLibrary, "TAG LIST");
        let (entries, copies, _) = copy_missing(&plan, &plan.copies(), &destination).unwrap();
        assert_eq!(copies.files(), Vec::<PathBuf>::new(), "no second copy");
        let second = rig.writer().import_device_playlist_entries(&plan.name, &entries).unwrap();
        assert_eq!(second.name, "TAG LIST (1)");
        assert_eq!(second.added, vec![]);
        assert_eq!(rig.entries(&second.id), rig.entries(&first.id));
        assert_eq!(files_under(music.path()).len(), 1);
    }

    #[test]
    fn a_copy_never_replaces_a_file_already_in_the_music_folder() {
        let rig = rig();
        rig.came_from_elsewhere(1);
        let plan = rig.plan(Format::OneLibrary, "TAG LIST");
        let music = tempfile::tempdir().unwrap();
        let destination = rbl_export::device_import::destination(music.path());
        let name = rig.sticks_file(1).file_name().unwrap().to_owned();
        let theirs = destination.join("Contents/TRIODE/UnknownAlbum").join(&name);
        std::fs::create_dir_all(theirs.parent().unwrap()).unwrap();
        std::fs::write(&theirs, b"the user's own file").unwrap();
        let (_, copies, _) = copy_missing(&plan, &plan.copies(), &destination).unwrap();
        assert_eq!(std::fs::read(&theirs).unwrap(), b"the user's own file");
        let made = copies.files()[0].clone();
        assert_ne!(made, theirs);
        assert!(made.file_name().unwrap().to_string_lossy().contains("-1."), "{made:?}");
    }

    /// An app state over `rig`'s collection, for the steps that write
    /// through it.
    fn state_over(rig: &Rig) -> AppState {
        let db = rbl_db::Library::open(rig.location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
        let (library, _) = rbl_index::load(&db).unwrap();
        let state = AppState::with_backups(rig.dir.path().join("backups"));
        state.set_library(library, false, db.schema().db_version, 0, rig.location.clone());
        state
    }

    /// Every file under `dir` with its bytes.
    fn contents_under(dir: &Path) -> Vec<(String, Vec<u8>)> {
        files_under(dir).into_iter().map(|f| { let bytes = std::fs::read(dir.join(&f)).unwrap(); (f, bytes) }).collect()
    }

    /// A stick track 0 that rekordbox analysed: 128 BPM in F minor, a grid,
    /// waveforms, a hot cue A and a memory loop.
    fn analysed_on_the_stick(i: usize, track: &mut rbl_export::SourceTrack) {
        if i != 0 {
            return;
        }
        track.bpm_x100 = 12_800;
        track.key = "Fm".into();
        let beats = [rbl_anlz::Beat { beat_number: 1, tempo_x100: 12_800, time_ms: 25 }, rbl_anlz::Beat { beat_number: 2, tempo_x100: 12_800, time_ms: 494 }];
        let mut dat = rbl_anlz::write::AnlzBuilder::new();
        dat.path("/Contents/TRIODE/UnknownAlbum/t0.wav").beat_grid(&beats).waveform_preview(b"PWAV", &[7; 400]).cue_lists(false);
        let mut ext = rbl_anlz::write::AnlzBuilder::new();
        ext.path("/Contents/TRIODE/UnknownAlbum/t0.wav").waveform_preview(b"PWV3", &[9; 30]).cue_lists(true);
        track.analysis = vec![("DAT".into(), dat.finish()), ("EXT".into(), ext.finish())];
        let cue = |kind: u8, time_ms: u32, loop_time_ms: Option<u32>| rbl_anlz::cues::ExportCue {
            kind,
            time_ms,
            loop_time_ms,
            color_id: 0,
            color_code: u8::from(kind != 0),
            comment: String::new(),
            active_loop: false,
            loop_numerator: 0,
            loop_denominator: 0,
            default_colour: None,
        };
        track.cues = Some(vec![cue(1, 25, None), cue(0, 494, Some(2369))]);
    }

    #[test]
    fn issue_608_fixture_cues_exist_but_device_and_explorer_file_ids_miss_collection_lookup() {
        use tauri::Manager;

        let rig = rig_with(analysed_on_the_stick);
        let collection = state_over(&rig);
        let app = tauri::test::mock_app();
        app.manage(Arc::new(collection));
        let state = app.state::<Arc<AppState>>();
        let index = state.library().unwrap();
        let collection_id = rbl_db::fixture::track_id(0);
        assert!(index.row_of(&collection_id).is_some());
        let collection_path = PathBuf::from(index.audio_path_of(&collection_id).unwrap());
        let spec = rbl_index::ViewSpec {
            source: rbl_index::TrackSource::Collection,
            sort: rbl_index::SortColumn::TrackNo,
            descending: false,
            query: String::new(),
            filter: rbl_index::TrackFilter::default(),
        };
        let matched = index.open_folder(vec![("collection.wav".into(), collection_path)], &spec);
        assert!(
            matches!(
                matched.window(0, 1),
                [rbl_index::folder::FolderEntry::Track(_)]
            ),
            "Explorer returns a numeric collection row when its path matches the library"
        );

        for format in [Format::DeviceLibrary, Format::OneLibrary] {
            let usb = device::read(rig.stick.path(), format).unwrap();
            let track = usb.tracks.iter().find(|t| t.title == "Track 0").unwrap();
            let row = row_dto(&device_row(rig.stick.path(), track, 0));
            let view = DeviceView::open(vec![device_row(rig.stick.path(), track, 0)], &spec, rbl_index::SearchField::All)
                .with_source(rig.stick.path().to_path_buf(), format_name(format).to_owned());
            let fetched = fetch_rows(&view, 0, 1).unwrap();
            let provenance = fetched[0].device_source.as_ref().unwrap();
            assert_eq!(provenance.format, format_name(format));
            assert_eq!(provenance.track_id, track.id);
            assert_eq!(provenance.path, rig.stick.path().to_string_lossy().as_ref());
            let audio = audio_path(rig.stick.path(), &track.path);
            let dat =
                rbl_anlz::Anlz::read(&audio_path(rig.stick.path(), &track.analysis_path)).unwrap();
            let ext = rbl_anlz::Anlz::read(&rbl_anlz::sibling(
                &audio_path(rig.stick.path(), &track.analysis_path),
                "EXT",
            ))
            .unwrap();
            assert!(audio.is_file() && dat.section(b"PCOB").is_some());
            assert_eq!(
                ext.cue_entries().len(),
                2,
                "{format:?}: USB has a hot and memory cue"
            );
            assert_eq!(row.id, rbl_index::folder::loose_id(&audio));
            assert!(
                index.row_of(&row.id).is_none(),
                "{format:?}: device ID does not name a collection row"
            );
            assert!(
                tauri::async_runtime::block_on(crate::commands::track_cues(
                    state.clone(),
                    row.id.clone()
                ))
                .unwrap()
                .is_empty(),
                "{format:?}: current command does not read USB cues"
            );

            let cues = tauri::async_runtime::block_on(device_track_cues(
                rig.stick.path().to_string_lossy().into_owned(),
                format_name(format).to_owned(),
                track.id,
                row.id.clone(),
            )).unwrap();
            assert_eq!(cues.len(), 2, "{format:?}: read both on-stick cues");
            assert!(cues.iter().any(|cue| cue.letter == "A" && cue.position_ms == 25 && !cue.memory && cue.id.is_empty()));
            assert!(cues.iter().any(|cue| cue.memory && !cue.active_loop && cue.position_ms == 494 && cue.out_ms == 2369 && cue.id.is_empty()));
            assert!(tauri::async_runtime::block_on(device_track_cues(
                rig.stick.path().to_string_lossy().into_owned(),
                format_name(format).to_owned(),
                track.id,
                "file:/run/media/tester/other.wav".to_owned(),
            )).unwrap().is_empty());

            let folder = index.open_folder(vec![("t0.wav".into(), audio)], &spec);
            assert!(
                matches!(
                    folder.window(0, 1),
                    [rbl_index::folder::FolderEntry::File(_)]
                ),
                "{format:?}: unmatched Explorer file has the same file: namespace"
            );
        }
    }

    #[test]
    fn issue_608_cue_read_refuses_pending_export_without_changing_stick() {
        let rig = rig_with(analysed_on_the_stick);
        let mount = rig.stick.path();
        let selected: Vec<_> = [Format::DeviceLibrary, Format::OneLibrary]
            .into_iter()
            .map(|format| {
                let library = device::read(mount, format).unwrap();
                let track = library.tracks.iter().find(|t| t.title == "Track 0").unwrap();
                (format, track.id, assets_of(mount, format, track).0)
            })
            .collect();

        // A staged replacement is a real interrupted publication, not just
        // an empty marker. Recovery would publish it and remove this journal.
        let manifest = "PIONEER/rbxport/manifest.json";
        let journal = mount.join(".rbxport-publication");
        let staged = journal.join(manifest);
        std::fs::create_dir_all(staged.parent().unwrap()).unwrap();
        std::fs::write(&staged, b"staged replacement").unwrap();
        std::fs::write(
            journal.join("publication.json"),
            serde_json::to_vec(&serde_json::json!([
                {"path": manifest, "present": true, "had_target": true, "exact": true}
            ])).unwrap(),
        ).unwrap();
        let before = contents_under(mount);

        for (format, id, track) in selected {
            let error = tauri::async_runtime::block_on(device_track_cues(
                mount.to_string_lossy().into_owned(),
                format_name(format).to_owned(),
                id,
                track,
            )).unwrap_err();
            assert!(error.message.contains("interrupted export"), "{format:?}: {error}");
            assert_eq!(contents_under(mount), before, "{format:?}: cue read changed the stick");
        }
    }

    #[test]
    fn issue_608_dat_only_cues_map_for_both_device_databases() {
        let rig = rig_with(|i, track| {
            analysed_on_the_stick(i, track);
            if i == 0 {
                let loop_cue = &mut track.cues.as_mut().unwrap()[1];
                loop_cue.kind = 4;
                loop_cue.active_loop = true;
            }
        });
        let mount = rig.stick.path();
        let first = device::read(mount, Format::DeviceLibrary).unwrap();
        let track = first.tracks.iter().find(|t| t.title == "Track 0").unwrap();
        let dat_path = audio_path(mount, &track.analysis_path);
        let ext_path = rbl_anlz::sibling(&dat_path, "EXT");
        std::fs::remove_file(&ext_path).unwrap();
        assert!(!ext_path.exists(), "fixture has no EXT cue source");
        let dat = rbl_anlz::Anlz::read(&dat_path).unwrap();
        assert_eq!(dat.legacy_cue_entries().len(), 2, "DAT has hot and memory PCPT cues");

        for format in [Format::DeviceLibrary, Format::OneLibrary] {
            let library = device::read(mount, format).unwrap();
            let track = library.tracks.iter().find(|t| t.title == "Track 0").unwrap();
            let row = row_dto(&device_row(mount, track, 0));
            let cues = tauri::async_runtime::block_on(device_track_cues(
                mount.to_string_lossy().into_owned(),
                format_name(format).to_owned(),
                track.id,
                row.id,
            )).unwrap();
            assert_eq!(cues.len(), 2, "{format:?}: DAT-only cue count");
            assert!(cues.iter().any(|cue| cue.letter == "A" && !cue.memory && !cue.active_loop && cue.position_ms == 25 && cue.out_ms == 0 && cue.id.is_empty() && cue.colour.is_none()), "{format:?}: hot A mapping");
            assert!(cues.iter().any(|cue| cue.letter.is_empty() && cue.memory && cue.active_loop && cue.position_ms == 494 && cue.out_ms == 2369 && cue.id.is_empty() && cue.colour.is_none()), "{format:?}: active memory loop mapping");
        }
    }

    #[test]
    fn dat_only_browser_cues_match_the_existing_loaded_route_without_writes() {
        let rig = rig_with(analysed_on_the_stick);
        let mount = rig.stick.path();
        let legacy = device::read(mount, Format::DeviceLibrary).unwrap();
        let track = legacy.tracks.iter().find(|track| track.title == "Track 0").unwrap();
        let dat = assets_of(mount, Format::DeviceLibrary, track).1.analysis_dat().unwrap();
        std::fs::remove_file(dat.with_extension("EXT")).unwrap();
        assert_eq!(rbl_anlz::Anlz::read(&dat).unwrap().legacy_cue_entries().len(), 2);
        let before = contents_under(mount);
        for format in [Format::DeviceLibrary, Format::OneLibrary] {
            let library = device::read(mount, format).unwrap();
            let track = library.tracks.iter().find(|track| track.title == "Track 0").unwrap();
            let mut row = device_row(mount, track, 0);
            let loaded = tauri::async_runtime::block_on(device_track_cues(
                mount.to_string_lossy().into_owned(), format_name(format).into(), track.id,
                rbl_index::folder::loose_id(&row.path),
            )).unwrap();
            assert_eq!(loaded.len(), 2, "{format:?}: existing loaded route reads DAT");
            let one_cues = if format == Format::OneLibrary { one_library_cues(mount) } else { HashMap::new() };
            let mut remaining = MAX_BROWSER_EXT_VIEW_BYTES;
            row.cues = device_cues(mount, track, format, &one_cues, &mut remaining).into();
            let view = DeviceView::open(vec![row], &rbl_index::ViewSpec {
                source: rbl_index::TrackSource::Collection, sort: rbl_index::SortColumn::TrackNo,
                descending: false, query: String::new(), filter: rbl_index::TrackFilter::default(),
            }, rbl_index::SearchField::All);
            let fetched = fetch_rows(&view, 0, 1).unwrap();
            assert_eq!(fetched[0].hot_cues.iter().map(|cue| (cue.0, cue.1)).collect::<Vec<_>>(), [('A', 25)], "{format:?}: browser hot cue");
            assert_eq!(fetched[0].memory_cues, [494], "{format:?}: browser memory loop");
            if format == Format::DeviceLibrary {
                assert!(remaining < MAX_BROWSER_EXT_VIEW_BYTES && remaining >= MAX_BROWSER_EXT_VIEW_BYTES - std::fs::metadata(&dat).unwrap().len());
            }
        }
        assert_eq!(contents_under(mount), before, "browsing and loading leave device bytes unchanged");
    }

    #[test]
    fn browser_ext_sibling_resolves_only_unique_plain_case_variants() {
        let root = tempfile::tempdir().unwrap();
        let dat = root.path().join("ANLZ0000.DAT");
        std::fs::write(&dat, b"fixture DAT").unwrap();
        assert_eq!(browser_ext_sibling(&dat), BrowserExt::Missing);
        let exact = dat.with_extension("EXT");
        std::fs::write(&exact, b"exact sibling").unwrap();
        assert_eq!(browser_ext_sibling(&dat), BrowserExt::Present(exact.clone()));
        let lower = dat.with_file_name("anlz0000.ext");
        std::fs::rename(&exact, &lower).unwrap();
        let BrowserExt::Present(found) = browser_ext_sibling(&dat) else { panic!("unique case variant was not resolved") };
        assert_eq!(std::fs::read(found).unwrap(), b"exact sibling");
        // Case-insensitive hosts answer the exact spelling already. A
        // case-sensitive host must refuse two non-exact folded matches.
        if std::fs::symlink_metadata(&exact).is_err() {
            let other = dat.with_file_name("Anlz0000.Ext");
            std::fs::write(&other, b"ambiguous sibling").unwrap();
            assert_eq!(browser_ext_sibling(&dat), BrowserExt::Refused);
            std::fs::remove_file(other).unwrap();
        }
        std::fs::remove_file(lower).unwrap();
        std::fs::create_dir(&exact).unwrap();
        assert_eq!(browser_ext_sibling(&dat), BrowserExt::Refused);
    }

    #[test]
    fn dat_only_browser_reads_respect_file_and_shared_view_limits() {
        let rig = rig_with(analysed_on_the_stick);
        let mount = rig.stick.path();
        let library = device::read(mount, Format::DeviceLibrary).unwrap();
        let track = library.tracks.iter().find(|track| track.title == "Track 0").unwrap();
        let dat = assets_of(mount, Format::DeviceLibrary, track).1.analysis_dat().unwrap();
        std::fs::remove_file(dat.with_extension("EXT")).unwrap();
        let mut spent = MAX_BROWSER_EXT_VIEW_BYTES;
        assert_eq!(device_cues(mount, track, Format::DeviceLibrary, &HashMap::new(), &mut spent).len(), 2);
        let size = MAX_BROWSER_EXT_VIEW_BYTES - spent;
        assert!(size > 0 && size <= std::fs::metadata(&dat).unwrap().len(), "only bytes read are charged");
        for limit in [0, size - 1] {
            let mut remaining = limit;
            assert_eq!(device_cues(mount, track, Format::DeviceLibrary, &HashMap::new(), &mut remaining), [] as [rbl_index::Cue; 0]);
            assert!(remaining <= limit, "an over-budget DAT yields no cues");
        }
        let mut remaining = size * 2;
        for _ in 0..2 {
            assert_eq!(device_cues(mount, track, Format::DeviceLibrary, &HashMap::new(), &mut remaining).len(), 2);
        }
        assert_eq!(remaining, 0);
        assert_eq!(device_cues(mount, track, Format::DeviceLibrary, &HashMap::new(), &mut remaining), [] as [rbl_index::Cue; 0]);
        let mut oversized = rbl_anlz::Anlz::read(&dat).unwrap();
        oversized.sections.push(rbl_anlz::Section::new(b"JUNK", Vec::new(), vec![0; usize::try_from(MAX_BROWSER_EXT_BYTES).unwrap()]));
        std::fs::write(&dat, oversized.to_bytes()).unwrap();
        let mut remaining = MAX_BROWSER_EXT_VIEW_BYTES;
        assert_eq!(device_cues(mount, track, Format::DeviceLibrary, &HashMap::new(), &mut remaining), [] as [rbl_index::Cue; 0]);
        assert_eq!(remaining, MAX_BROWSER_EXT_VIEW_BYTES, "oversized DAT is not read");
    }

    #[test]
    fn dat_browser_fallback_never_overrides_a_present_ext() {
        let rig = rig_with(analysed_on_the_stick);
        let mount = rig.stick.path();
        let library = device::read(mount, Format::DeviceLibrary).unwrap();
        let track = library.tracks.iter().find(|track| track.title == "Track 0").unwrap();
        let dat = assets_of(mount, Format::DeviceLibrary, track).1.analysis_dat().unwrap();
        let ext = dat.with_extension("EXT");
        let empty = rbl_anlz::AnlzBuilder::new().finish();
        for bytes in [empty.as_slice(), b"invalid present EXT"] {
            std::fs::write(&ext, bytes).unwrap();
            let before = contents_under(mount);
            let mut remaining = MAX_BROWSER_EXT_VIEW_BYTES;
            assert_eq!(device_cues(mount, track, Format::DeviceLibrary, &HashMap::new(), &mut remaining), [] as [rbl_index::Cue; 0]);
            assert_eq!(remaining, MAX_BROWSER_EXT_VIEW_BYTES - (bytes.len() as u64).min(12), "only the header bytes read are charged");
            assert_eq!(contents_under(mount), before);
        }
        std::fs::write(&ext, empty).unwrap();
        let lower = ext.with_file_name("anlz0000.ext");
        std::fs::rename(&ext, &lower).unwrap();
        let mut remaining = MAX_BROWSER_EXT_VIEW_BYTES;
        assert!(device_cues(mount, track, Format::DeviceLibrary, &HashMap::new(), &mut remaining).is_empty(), "case-variant empty EXT remains authoritative");
        std::fs::remove_file(&lower).unwrap();
        std::fs::create_dir(&ext).unwrap();
        let mut remaining = MAX_BROWSER_EXT_VIEW_BYTES;
        assert!(device_cues(mount, track, Format::DeviceLibrary, &HashMap::new(), &mut remaining).is_empty(), "present non-file EXT is not absence");
        std::fs::remove_dir(&ext).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::write(&ext, rbl_anlz::AnlzBuilder::new().finish()).unwrap();
            std::fs::set_permissions(&ext, std::fs::Permissions::from_mode(0o0)).unwrap();
            // Privileged runners can still read a mode-000 file. Match the
            // actual access result rather than assuming the runner's UID.
            let denied = std::fs::File::open(&ext).is_err();
            let length = std::fs::metadata(&ext).unwrap().len();
            let mut remaining = MAX_BROWSER_EXT_VIEW_BYTES;
            let unreadable = device_cues(mount, track, Format::DeviceLibrary, &HashMap::new(), &mut remaining);
            std::fs::set_permissions(&ext, std::fs::Permissions::from_mode(0o600)).unwrap();
            assert_eq!(unreadable, [] as [rbl_index::Cue; 0], "present EXT is not absence");
            assert_eq!(remaining, MAX_BROWSER_EXT_VIEW_BYTES - if denied { 0 } else { length.min(12) });
            std::fs::remove_file(&ext).unwrap();
            let outside = tempfile::tempdir().unwrap();
            let target = outside.path().join("ANLZ0000.EXT");
            std::fs::write(&target, rbl_anlz::Anlz::read(&dat).unwrap().to_bytes()).unwrap();
            for link in [&ext, &lower] {
                std::os::unix::fs::symlink(&target, link).unwrap();
                let mut remaining = MAX_BROWSER_EXT_VIEW_BYTES;
                assert!(device_cues(mount, track, Format::DeviceLibrary, &HashMap::new(), &mut remaining).is_empty(), "outside EXT link is not absence");
                assert_eq!(remaining, MAX_BROWSER_EXT_VIEW_BYTES);
                std::fs::remove_file(link).unwrap();
            }
            std::os::unix::fs::symlink(outside.path().join("missing"), &ext).unwrap();
            let mut remaining = MAX_BROWSER_EXT_VIEW_BYTES;
            assert!(device_cues(mount, track, Format::DeviceLibrary, &HashMap::new(), &mut remaining).is_empty(), "dangling EXT is present");
        }
    }

    #[test]
    fn a_copied_track_brings_the_sticks_bpm_key_waveform_grid_and_cues() {
        // #568: the copy came in as a bare file, its BPM, waveform, cues and
        // key lost. rekordbox gives each track it copies the device's row,
        // analysis files and cues [static, rekordbox 7.2.19
        // importFromDeviceThread::run @0x1001d9618].
        for format in [Format::OneLibrary, Format::DeviceLibrary] {
            copied_track_brings_the_sticks_analysis(format);
        }
    }

    #[test]
    fn issue_568_retry_recovers_valid_analysis_after_a_temporary_destination_failure() {
        let mut observed = Vec::new();
        for format in [Format::OneLibrary, Format::DeviceLibrary] {
            let rig = rig_with(analysed_on_the_stick);
            rig.came_from_elsewhere(0);
            let state = state_over(&rig);
            let music = tempfile::tempdir().unwrap();
            let destination = rbl_export::device_import::destination(music.path());
            let stick_before = contents_under(rig.stick.path());
            let plan = rig.plan(format, "Friday");
            let (entries, copies, carried) = copy_missing(&plan, &plan.copies(), &destination).unwrap();
            let proofs = device_analysis_proofs(&plan, &carried);
            let first = state.write(|w| write_device_playlist(w, state.backup_dir(), &plan.name, &entries, proofs)).unwrap();
            let (content, copy) = &first.added[0];
            assert_eq!(copies.files(), std::slice::from_ref(copy));
            let relative = rig.writer().analysis_data_path_for(content).unwrap();
            let dat = rbl_anlz::resolve(&rig.location.share_root, &relative).unwrap();
            std::fs::create_dir_all(&dat).unwrap();
            assert_eq!(carry_imported_analysis(&state, rig.stick.path(), &first.added, &first.reused, &carried, Some(&plan.owner)), (0, 1), "{format:?}: valid source could not publish to the local DAT leaf");
            assert!(import_retry::Receipt::load(state.backup_dir(), &rig.location.master_db, content).unwrap().is_some());
            std::fs::remove_dir(&dat).unwrap();
            assert!(copy.is_file(), "{format:?}: the first import committed its copied audio");
            assert!(rig.entries(&first.id).contains(content), "{format:?}: the first import committed its playlist row");

            drop(state);
            let state = state_over(&rig);
            let plan = rig.plan(format, "Friday");
            let (entries, copies, carried) = copy_missing(&plan, &plan.copies(), &destination).unwrap();
            let proofs = device_analysis_proofs(&plan, &carried);
            let second = state.write(|w| write_device_playlist(w, state.backup_dir(), &plan.name, &entries, proofs)).unwrap();
            assert!(copies.files().is_empty(), "{format:?}: retry reuses the installed audio");
            assert_eq!(rig.entries(&second.id), rig.entries(&first.id));
            assert!(second.added.is_empty(), "{format:?}: retry leaves the earlier row ID alone");
            assert_eq!(carry_imported_analysis(&state, rig.stick.path(), &second.added, &second.reused, &carried, Some(&plan.owner)), (1, 0), "{format:?}: the publication conflict was removed");
            assert!(import_retry::Receipt::load(state.backup_dir(), &rig.location.master_db, content).unwrap().is_none());
            assert_eq!(carry_imported_analysis(&state, rig.stick.path(), &second.added, &second.reused, &carried, Some(&plan.owner)), (0, 0), "{format:?}: a completed receipt never applies twice");
            assert_eq!(contents_under(rig.stick.path()), stick_before, "{format:?}: valid source is untouched");
            let db = rbl_db::Library::open(rig.location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
            let (bpm, path): (Option<i64>, Option<String>) = db.connection().query_row(
                "SELECT BPM, AnalysisDataPath FROM djmdContent WHERE ID = ?1",
                [content],
                |r| Ok((r.get(0)?, r.get(1)?)),
            ).unwrap();
            observed.push((format, second.added.len(), bpm, path, dat.is_file()));
        }
        assert!(
            observed.iter().all(|(_, _, bpm, path, has_dat)| *bpm == Some(12_800) && path.as_deref().is_some_and(|p| !p.is_empty()) && *has_dat),
            "a newly copied track should regain its original BPM and DAT on a retry after the temporary destination error: {observed:?}"
        );
    }

    #[test]
    fn issue_568_retry_leaves_existing_tracks_and_new_user_cues_alone() {
        for had_receipt in [false, true] {
            let rig = rig_with(analysed_on_the_stick);
            rig.came_from_elsewhere(0);
            let state = state_over(&rig);
            let music = tempfile::tempdir().unwrap();
            let plan = rig.plan(Format::OneLibrary, "Friday");
            let (entries, _, carried) = copy_missing(&plan, &plan.copies(), music.path()).unwrap();
            let proofs = if had_receipt { device_analysis_proofs(&plan, &carried) } else { HashMap::new() };
            let first = state.write(|w| write_device_playlist(w, state.backup_dir(), &plan.name, &entries, proofs)).unwrap();
            let (content, _) = &first.added[0];
            // An older same-audio track cannot be adopted for analysis. A
            // newly added cue also invalidates a genuinely new track's receipt.
            if had_receipt {
                rig.writer().add_cue(content, 0, 125).unwrap();
            }
            let (entries, copies, carried) = copy_missing(&plan, &plan.copies(), music.path()).unwrap();
            let proofs = device_analysis_proofs(&plan, &carried);
            let second = state.write(|w| write_device_playlist(w, state.backup_dir(), &plan.name, &entries, proofs)).unwrap();
            assert_eq!(copies.files().len(), 0);
            assert_eq!(carry_imported_analysis(&state, rig.stick.path(), &second.added, &second.reused, &carried, Some(&plan.owner)), (0, 0));
            let db = rbl_db::Library::open(rig.location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
            let (path, cue): (Option<String>, Option<i64>) = db.connection().query_row(
                "SELECT AnalysisDataPath, (SELECT MAX(InMsec) FROM djmdCue WHERE ContentID=?1) FROM djmdContent WHERE ID=?1",
                [content], |r| Ok((r.get(0)?, r.get(1)?)),
            ).unwrap();
            assert!(path.as_deref().is_none_or(str::is_empty));
            assert_eq!(cue, had_receipt.then_some(125));
        }
    }

    #[test]
    fn issue_568_retry_keeps_successful_analysis_and_requires_the_original_bundle() {
        let rig = rig_with(|index, track| {
            if index < 2 {
                analysed_on_the_stick(0, track);
            }
        });
        rig.came_from_elsewhere(0);
        rig.came_from_elsewhere(1);
        let state = state_over(&rig);
        let music = tempfile::tempdir().unwrap();
        let plan = rig.plan(Format::OneLibrary, "Friday");
        let (entries, _, carried) = copy_missing(&plan, &plan.copies(), music.path()).unwrap();
        let proofs = device_analysis_proofs(&plan, &carried);
        assert_eq!(proofs.len(), 2);
        let first = state.write(|w| write_device_playlist(w, state.backup_dir(), &plan.name, &entries, proofs)).unwrap();
        let source_dat = audio_path(rig.stick.path(), &carried[0].1.analysis);
        let before = std::fs::read(&source_dat).unwrap();
        let mut modified = rbl_anlz::parse(&before).unwrap();
        let waveform = modified.sections.iter_mut().find(|section| &section.tag.0 == b"PWAV").unwrap();
        waveform.payload[0] ^= 1;
        std::fs::write(&source_dat, modified.to_bytes()).unwrap();
        assert_eq!(carry_imported_analysis(&state, rig.stick.path(), &first.added, &first.reused, &carried, Some(&plan.owner)), (1, 1));

        let (entries, copies, carried) = copy_missing(&plan, &plan.copies(), music.path()).unwrap();
        assert_eq!(copies.files().len(), 0);
        let retry = state.write(|w| write_device_playlist(w, state.backup_dir(), &plan.name, &entries, HashMap::new())).unwrap();
        std::fs::remove_file(&source_dat).unwrap();
        assert_eq!(carry_imported_analysis(&state, rig.stick.path(), &retry.added, &retry.reused, &carried, Some(&plan.owner)), (0, 1));
        std::fs::write(&source_dat, before).unwrap();
        assert_eq!(carry_imported_analysis(&state, rig.stick.path(), &retry.added, &retry.reused, &carried, Some(&plan.owner)), (1, 0));

        let db = rbl_db::Library::open(rig.location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
        for (content, _) in first.added {
            let (bpm, cues): (i64, i64) = db.connection().query_row(
                "SELECT BPM, (SELECT COUNT(*) FROM djmdCue WHERE ContentID=?1 AND rb_local_deleted=0) FROM djmdContent WHERE ID=?1",
                [&content], |row| Ok((row.get(0)?, row.get(1)?)),
            ).unwrap();
            assert_eq!((bpm, cues), (12_800, 2), "each imported cue was applied once");
        }
    }

    #[test]
    fn issue_568_retry_does_not_require_space_for_verified_existing_audio() {
        let rig = rig_with(analysed_on_the_stick);
        rig.came_from_elsewhere(0);
        let music = tempfile::tempdir().unwrap();
        let no_room = tempfile::tempdir().unwrap();
        let plan = rig.plan(Format::OneLibrary, "Friday");
        let (_, first, _) = copy_missing(&plan, &plan.copies(), music.path()).unwrap();
        assert_eq!(first.files().len(), 1);
        let mut files = plan.copies();
        files[0].bytes = u64::MAX;
        let (_, pending) = copy_candidates(&plan, &files, music.path()).unwrap();
        assert_eq!(pending_bytes(&pending), 0);
        let (_, reused, _) = copy_missing(&plan, &files, music.path()).unwrap();
        assert_eq!(reused.files().len(), 0);
        assert!(copy_missing(&plan, &files, no_room.path()).is_err());
        assert_eq!(contents_under(no_room.path()).len(), 0);
    }

    #[test]
    #[cfg(unix)]
    fn issue_568_rollback_preserves_a_replacement_destination() {
        let root = tempfile::tempdir().unwrap();
        let destination = root.path().join("destination");
        let removed = root.path().join("removed");
        let source = root.path().join("source.wav");
        std::fs::write(&source, b"original audio").unwrap();
        std::fs::create_dir(&destination).unwrap();
        let owner = CopyDestination::capture(&destination).unwrap();
        let mut copies = rbl_export::device_import::Copies::new();
        let target = destination.join("song.wav");
        copies.copy(&source, &target).unwrap();
        std::fs::rename(&destination, &removed).unwrap();
        std::fs::create_dir(&destination).unwrap();
        std::fs::write(&target, b"replacement volume audio").unwrap();
        assert!(owner.roll_back(copies).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"replacement volume audio");
        assert_eq!(std::fs::read(removed.join("song.wav")).unwrap(), b"original audio");
    }

    #[test]
    fn matched_collection_cues_are_unchanged_by_playlist_import() {
        for format in [Format::OneLibrary, Format::DeviceLibrary] {
            let rig = rig_with(analysed_on_the_stick);
            let content = rbl_db::fixture::track_id(0);
            rig.writer().add_cue(&content, 1, 1000).unwrap();
            rig.writer().add_cue(&content, 0, 2000).unwrap();
            let cues = || {
                let db = rbl_db::Library::open(rig.location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
                let mut stmt = db.connection().prepare("SELECT InMsec, Kind FROM djmdCue WHERE ContentID = ?1 AND rb_local_deleted = 0 ORDER BY InMsec").unwrap();
                stmt.query_map([&content], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))).unwrap().map(Result::unwrap).collect::<Vec<_>>()
            };
            let before = cues();
            assert_eq!(before, vec![(1000, 1), (2000, 0)]);
            let stick_before = contents_under(rig.stick.path());
            let plan = rig.plan(format, "Friday");
            assert_eq!(plan.missing(), 0, "{format:?}");
            let made = rig.writer().import_device_playlist_entries(&plan.name, &plan.matched_entries()).unwrap();
            assert!(made.added.is_empty(), "{format:?}");
            assert_eq!(rig.entries(&made.id), ids(&[0, 1]));
            assert_eq!(cues(), before, "{format:?}: matched collection cues remain untouched");
            assert_eq!(contents_under(rig.stick.path()), stick_before, "USB fixture is read only");
        }
    }

    #[test]
    fn dat_only_stick_analysis_imports_cues_for_copied_tracks() {
        for format in [Format::OneLibrary, Format::DeviceLibrary] {
            for active_loop in [false, true] {
                let rig = rig_with(|i, track| {
                    analysed_on_the_stick(i, track);
                    if i == 0 {
                        track.analysis.retain(|(extension, _)| extension == "DAT");
                        if active_loop {
                            let loop_cue = &mut track.cues.as_mut().unwrap()[1];
                            loop_cue.kind = 4;
                            loop_cue.active_loop = true;
                        }
                    }
                });
                rig.came_from_elsewhere(0);
                let library = device::read(rig.stick.path(), format).unwrap();
                let track = library.tracks.iter().find(|t| t.title == "Track 0").unwrap();
                let dat = rbl_anlz::Anlz::read(&audio_path(rig.stick.path(), &track.analysis_path)).unwrap();
                assert!(dat.section(b"PCOB").is_some_and(|s| s.payload.starts_with(b"PCPT")), "DAT contains a hot cue entry");
                assert!(!audio_path(rig.stick.path(), &track.analysis_path).with_extension("EXT").exists());
                let stick_before = contents_under(rig.stick.path());
                let state = state_over(&rig);
                let plan = rig.plan(format, "Friday");
                let music = tempfile::tempdir().unwrap();
                let destination = rbl_export::device_import::destination(music.path());
                let (entries, _, carried) = copy_missing(&plan, &plan.copies(), &destination).unwrap();
                let made = state.write(|w| w.import_device_playlist_entries(&plan.name, &entries)).unwrap();
                assert_eq!(carry_all(&state, rig.stick.path(), &made.added, &carried), (1, 0));
                let db = rbl_db::Library::open(rig.location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
                let mut stmt = db.connection().prepare("SELECT InMsec, OutMsec, Kind FROM djmdCue WHERE ContentID = ?1 AND rb_local_deleted = 0 ORDER BY InMsec").unwrap();
                let cues: Vec<(i64, Option<i64>, i64)> = stmt.query_map([&made.added[0].0], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect();
                assert_eq!(cues, vec![(25, None, 1), (494, Some(2369), if active_loop { 4 } else { 0 })], "{format:?}: DAT-only hot cue and memory loop, active={active_loop}");
                assert_eq!(contents_under(rig.stick.path()), stick_before, "USB fixture is read only");
                assert!(files_under(&rig.dir.path().join("backups/analysis-journal")).is_empty(), "journal is closed");
            }
        }
    }

    fn copied_track_brings_the_sticks_analysis(format: Format) {
        let rig = rig_with(analysed_on_the_stick);
        rig.came_from_elsewhere(0);
        let library = device::read(rig.stick.path(), format).unwrap();
        let track = library.tracks.iter().find(|t| t.title == "Track 0").unwrap();
        let stick_dat_path = audio_path(rig.stick.path(), &track.analysis_path);
        let mut divergent_dat = rbl_anlz::Anlz::read(&stick_dat_path).unwrap();
        let hot_list = divergent_dat.sections.iter_mut().find(|s| &s.tag.0 == b"PCOB" && s.header.get(..4) == Some(&[0, 0, 0, 1])).unwrap();
        hot_list.payload[32..36].copy_from_slice(&125_u32.to_be_bytes());
        std::fs::write(&stick_dat_path, divergent_dat.to_bytes()).unwrap();
        assert_eq!(divergent_dat.legacy_cue_entries()[0].time_ms, 125, "DAT fixture differs from EXT");
        let stick_ext = rbl_anlz::Anlz::read(&stick_dat_path.with_extension("EXT")).unwrap();
        assert_eq!(stick_ext.cue_entries()[0].time_ms, 25, "EXT retains its own cue");
        rbl_db::Library::open(rig.location.clone(), rbl_db::OpenMode::ReadWrite)
            .unwrap()
            .connection()
            .execute("INSERT INTO djmdKey (ID, ScaleName, Seq, created_at, updated_at) VALUES ('12', 'Fm', 7, '2026-01-01', '2026-01-01')", [])
            .unwrap();
        let state = state_over(&rig);
        let stick_before = contents_under(rig.stick.path());
        let stick_dat = {
            let library = device::read(rig.stick.path(), format).unwrap();
            let track = library.tracks.iter().find(|t| t.title == "Track 0").unwrap();
            rbl_anlz::Anlz::read(&audio_path(rig.stick.path(), &track.analysis_path)).unwrap()
        };
        let plan = rig.plan(format, "Friday");
        assert_eq!(plan.missing(), 1, "{format:?}");
        let music = tempfile::tempdir().unwrap();
        let destination = rbl_export::device_import::destination(music.path());
        let (entries, _, carried) = copy_missing(&plan, &plan.copies(), &destination).unwrap();
        let made = state.write(|w| w.import_device_playlist_entries(&plan.name, &entries)).unwrap();
        assert_eq!(carry_all(&state, rig.stick.path(), &made.added, &carried), (1, 0));

        let (content, copy) = made.added[0].clone();
        let db = rbl_db::Library::open(rig.location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
        let (bpm, key, path, analysed): (i64, String, String, i64) = db
            .connection()
            .query_row("SELECT BPM, KeyID, AnalysisDataPath, Analysed FROM djmdContent WHERE ID = ?1", [&content], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .unwrap();
        assert_eq!((bpm, key.as_str(), analysed), (12_800, "12", rbl_db::write::ANALYSED_FULL), "{format:?}");
        let dat_path = rbl_anlz::resolve(&rig.location.share_root, &path).unwrap();
        let dat = rbl_anlz::Anlz::read(&dat_path).unwrap();
        let ext = rbl_anlz::Anlz::read(&rbl_anlz::sibling(&dat_path, "EXT")).unwrap();
        let named = rbl_anlz::share_tree_ppth(&copy.to_string_lossy());
        assert_eq!((dat.path(), ext.path()), (Some(named.clone()), Some(named)), "the share tree's ?/<file name>");
        assert_eq!(dat.beat_grid(), stick_dat.beat_grid());
        assert_eq!(dat.section(b"PWAV"), stick_dat.section(b"PWAV"), "the waveform as the stick has it");
        assert_eq!(ext.section(b"PWV3").map(|s| s.payload.len()), Some(30));
        let mut stmt = db
            .connection()
            .prepare("SELECT InMsec, OutMsec, Kind FROM djmdCue WHERE ContentID = ?1 AND rb_local_deleted = 0 ORDER BY InMsec")
            .unwrap();
        let cues: Vec<(i64, Option<i64>, i64)> = stmt.query_map([&content], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect();
        assert_eq!(cues, vec![(25, None, 1), (494, Some(2369), 0)]);
        assert_eq!(contents_under(rig.stick.path()), stick_before, "the stick is only read");
        assert!(files_under(&rig.dir.path().join("backups/analysis-journal")).is_empty(), "the journal is closed");
    }

    #[test]
    fn a_copied_track_the_stick_never_analysed_still_takes_its_bpm() {
        let rig = rig_with(|i, track| if i == 1 { track.bpm_x100 = 9_950 });
        rig.came_from_elsewhere(1);
        let state = state_over(&rig);
        let plan = rig.plan(Format::OneLibrary, "Friday");
        let music = tempfile::tempdir().unwrap();
        let destination = rbl_export::device_import::destination(music.path());
        let (entries, _, carried) = copy_missing(&plan, &plan.copies(), &destination).unwrap();
        let made = state.write(|w| w.import_device_playlist_entries(&plan.name, &entries)).unwrap();
        assert_eq!(carry_all(&state, rig.stick.path(), &made.added, &carried), (1, 0));
        let db = rbl_db::Library::open(rig.location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
        let (bpm, path): (i64, Option<String>) = db
            .connection()
            .query_row("SELECT BPM, AnalysisDataPath FROM djmdContent WHERE ID = ?1", [&made.added[0].0], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!(bpm, 9_950);
        assert!(path.unwrap_or_default().is_empty(), "no analysis files, no path");
    }

    #[test]
    fn a_picked_folder_takes_the_copies_and_one_that_is_not_there_is_refused() {
        // rekordbox's Change… takes a folder that exists
        // (importFromDeviceCopySettingWindow::buttonClicked @0x1001d802c).
        let picked = tempfile::tempdir().unwrap();
        let at = copy_destination(Some(&picked.path().to_string_lossy())).unwrap();
        assert_eq!(at, picked.path());
        assert!(copy_destination(Some(&picked.path().join("not there").to_string_lossy())).is_err());
        assert!(copy_destination(Some("relative/folder")).is_err());
        let rig = rig();
        rig.came_from_elsewhere(3);
        let plan = rig.plan(Format::OneLibrary, "TAG LIST");
        let (_, copies, _) = copy_missing(&plan, &plan.copies(), &at).unwrap();
        let name = rig.sticks_file(3).file_name().unwrap().to_owned();
        assert_eq!(copies.files(), [picked.path().join("Contents/TRIODE/UnknownAlbum").join(name)]);
    }

    #[test]
    fn a_failed_import_leaves_neither_tracks_nor_copies() {
        // The copies are made, then the write refuses (a matched track was
        // deleted in between): what the command does, roll the copies back.
        let rig = rig();
        rig.came_from_elsewhere(3);
        let plan = rig.plan(Format::OneLibrary, "TAG LIST");
        let music = tempfile::tempdir().unwrap();
        let destination = rbl_export::device_import::destination(music.path());
        let (entries, copies, _) = copy_missing(&plan, &plan.copies(), &destination).unwrap();
        let mut writer = rig.writer();
        writer.delete_track(&rbl_db::fixture::track_id(1)).unwrap();
        let count = |w: &rbl_db::write::Writer, sql: &str| -> i64 { w.library().connection().query_row(sql, [], |r| r.get(0)).unwrap() };
        let before = (count(&writer, "SELECT COUNT(*) FROM djmdContent"), count(&writer, "SELECT COUNT(*) FROM djmdPlaylist"));
        assert!(writer.import_device_playlist_entries(&plan.name, &entries).is_err());
        copies.roll_back().unwrap();
        assert_eq!((count(&writer, "SELECT COUNT(*) FROM djmdContent"), count(&writer, "SELECT COUNT(*) FROM djmdPlaylist")), before);
        assert_eq!(files_under(music.path()), Vec::<String>::new());
    }

    #[test]
    fn a_path_that_climbs_out_of_the_stick_is_not_copied() {
        let rig = rig();
        rig.came_from_elsewhere(1);
        let mut plan = rig.plan(Format::OneLibrary, "TAG LIST");
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("secret.wav");
        std::fs::write(&secret, wav(10)).unwrap();
        for entry in &mut plan.entries {
            if let PlanEntry::Missing(file) = entry {
                file.source = rig.stick.path().join("..").join(outside.path().file_name().unwrap()).join("secret.wav");
            }
        }
        let music = tempfile::tempdir().unwrap();
        let destination = rbl_export::device_import::destination(music.path());
        assert!(copy_missing(&plan, &plan.copies(), &destination).is_err());
        assert_eq!(files_under(music.path()), Vec::<String>::new());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_on_the_stick_to_a_file_elsewhere_is_not_copied() {
        // #248 review: a stick (ext4, APFS, HFS+) can hold a symbolic link
        // where its library names a track. Import Playlist must not copy
        // the file it leads to into the Music folder or the collection.
        let rig = rig();
        rig.came_from_elsewhere(1);
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("secret.wav");
        std::fs::write(&secret, wav(10)).unwrap();
        let tracks = || -> i64 {
            let db = rbl_db::Library::open(rig.location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
            db.connection().query_row("SELECT COUNT(*) FROM djmdContent", [], |r| r.get(0)).unwrap()
        };
        let before = tracks();
        let on_stick = rig.sticks_file(1);
        std::fs::remove_file(&on_stick).unwrap();
        std::os::unix::fs::symlink(&secret, &on_stick).unwrap();

        let plan = rig.plan(Format::OneLibrary, "TAG LIST");
        let copies = plan.copies();
        assert_eq!((copies.len(), copies[0].bytes), (1, 0), "the linked file's size is not asked for");
        let music = tempfile::tempdir().unwrap();
        let destination = rbl_export::device_import::destination(music.path());
        assert!(copy_missing(&plan, &copies, &destination).is_err());
        assert_eq!(files_under(music.path()), Vec::<String>::new());
        assert_eq!(tracks(), before, "nothing added to the collection");
    }

    #[test]
    fn only_a_plain_file_below_the_mount_counts_as_the_sticks() {
        // The check is made without canonicalizing, which fails on
        // WinFsp-style mounts, so it must see `..`, other volumes and
        // missing files by itself.
        let dir = tempfile::tempdir().unwrap();
        let (stick, outside) = (dir.path().join("STICK"), dir.path().join("outside"));
        std::fs::create_dir_all(stick.join("Contents/A")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(stick.join("Contents/A/t.wav"), b"wav").unwrap();
        std::fs::write(outside.join("secret.wav"), b"secret").unwrap();

        assert!(plainly_under(&stick, &stick.join("Contents/A/t.wav")));
        assert!(!plainly_under(&stick, &stick.join("Contents/A/../../../outside/secret.wav")), "climbs out");
        assert!(!plainly_under(&stick, &stick.join("Contents/../Contents/A/t.wav")), "any `..` is refused");
        assert!(!plainly_under(&stick, &outside.join("secret.wav")), "not under the mount");
        assert!(!plainly_under(&stick, &stick.join("Contents/A/gone.wav")), "not there");
        assert!(!plainly_under(&stick, &stick), "the mount itself is not a file of it");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, stick.join("Contents/B")).unwrap();
            std::os::unix::fs::symlink(outside.join("secret.wav"), stick.join("Contents/A/u.wav")).unwrap();
            assert!(!plainly_under(&stick, &stick.join("Contents/B/secret.wav")), "a linked folder on the way");
            assert!(!plainly_under(&stick, &stick.join("Contents/A/u.wav")), "a linked file");
        }
    }

    #[test]
    fn a_sticks_tracks_draw_their_waveform_and_artwork_from_the_stick() {
        // #319: a Devices list showed no preview, no artwork and an empty
        // deck, because its rows said "not analysed, no artwork" and nothing
        // read the stick's own ANLZ files or artwork.
        let (src, dest) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let image = src.path().join("cover.jpg");
        let jpeg = b"\xff\xd8sleeve\xff\xd9".to_vec();
        std::fs::write(&image, &jpeg).unwrap();
        let preview: Vec<u8> = (0..400_u16).map(|i| u8::try_from(i % 30 + 2).unwrap()).collect();
        let mut tracks: Vec<rbl_export::SourceTrack> = (1..=2_u8)
            .map(|i| {
                let path = src.path().join(format!("t{i}.mp3"));
                std::fs::write(&path, vec![i; 512]).unwrap();
                rbl_export::SourceTrack { id: u64::from(i), source_path: path, title: format!("Track {i}"), ..Default::default() }
            })
            .collect();
        tracks[0].analysis = vec![("DAT".into(), rbl_anlz::AnlzBuilder::new().path("/t1.mp3").waveform_preview(b"PWAV", &preview).finish())];
        tracks[0].artwork = Some(image);
        rbl_export::export(dest.path(), &tracks, &[]).unwrap();
        let mount = dest.path();
        // As the page's `encodeURIComponent` sends a `file:` id.
        let encoded = |id: &str| -> String { id.bytes().map(|b| if b.is_ascii_alphanumeric() { char::from(b).to_string() } else { format!("%{b:02X}") }).collect() };
        let artwork = |state: &Arc<AppState>, id: &str| {
            let request = tauri::http::Request::builder().uri(format!("rbl://localhost/artwork/{}", encoded(id))).body(Vec::new()).unwrap();
            crate::protocol::handle(state, &request)
        };

        for format in [Format::DeviceLibrary, Format::OneLibrary] {
            let library = device::read(mount, format).unwrap();
            let state = Arc::new(AppState::new());
            state.remember_device_assets(mount, library.tracks.iter().map(|t| assets_of(mount, format, t)));
            let rows: Vec<RowDto> = library.tracks.iter().enumerate().map(|(at, t)| row_dto(&device_row(mount, t, at))).collect();
            let (full, bare) = (rows.iter().find(|r| r.title == "Track 1").unwrap(), rows.iter().find(|r| r.title == "Track 2").unwrap());
            assert_eq!((full.analysed, full.has_artwork), (1, true), "{format:?}");
            assert_eq!((bare.analysed, bare.has_artwork), (0, false), "{format:?}");

            let dat = state.device_assets(&full.id).unwrap().analysis_dat().unwrap();
            assert!(dat.starts_with(mount) && dat.is_file(), "{format:?}: {}", dat.display());
            assert_eq!(crate::commands::waveform_of(&dat, "preview", None, None), preview, "{format:?}");
            assert_eq!(state.device_assets(&bare.id).unwrap().analysis_dat(), None, "{format:?}: a stick track without analysis draws nothing");
            assert_eq!(state.device_assets("12345"), None, "{format:?}: a library id falls through to the library");

            // The artwork, through the `rbl://` handler, with no library open.
            let response = artwork(&state, &full.id);
            assert_eq!(response.status(), tauri::http::StatusCode::OK, "{format:?}");
            assert_eq!(response.body(), &jpeg, "{format:?}");
            assert_eq!(artwork(&state, &bare.id).status(), tauri::http::StatusCode::NOT_FOUND, "{format:?}");
        }
    }

    /// #334: the library names `/Contents/...` and `/PIONEER/USBANLZ/...`,
    /// but the stick spells those folders in lower case, which a
    /// case-sensitive Linux mount does not take for the same names. Rows
    /// keep the library's spelling, joined with no file I/O; the deck, the
    /// preview, the waveform and the artwork find the files on opening.
    /// (On a case-insensitive temp dir, as macOS's and Windows's usually
    /// are, the spelling is found directly; Linux CI exercises the fallback.)
    #[test]
    fn a_stick_track_opens_when_the_stick_spells_its_folders_in_another_case() {
        let (src, dest) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let image = src.path().join("cover.jpg");
        std::fs::write(&image, b"\xff\xd8sleeve\xff\xd9").unwrap();
        let mut tracks: Vec<rbl_export::SourceTrack> = (1..=2_u8)
            .map(|i| {
                let path = src.path().join(format!("t{i}.mp3"));
                std::fs::write(&path, vec![i; 512]).unwrap();
                rbl_export::SourceTrack { id: u64::from(i), source_path: path, title: format!("Track {i}"), ..Default::default() }
            })
            .collect();
        tracks[0].analysis = vec![
            ("DAT".into(), rbl_anlz::AnlzBuilder::new().path("/t1.mp3").finish()),
            ("EXT".into(), rbl_anlz::AnlzBuilder::new().path("/t1.mp3").cue_lists(true).finish()),
        ];
        tracks[0].cues = Some(vec![rbl_anlz::cues::ExportCue { kind: 1, time_ms: 25, ..Default::default() }]);
        tracks[0].artwork = Some(image);
        rbl_export::export(dest.path(), &tracks, &[]).unwrap();
        let mount = dest.path();
        let respell = |dir: &Path, name: &str| {
            let lower = name.to_lowercase();
            std::fs::rename(dir.join(name), dir.join(format!("{lower}.issue-334"))).unwrap();
            std::fs::rename(dir.join(format!("{lower}.issue-334")), dir.join(&lower)).unwrap();
        };
        respell(mount, "Contents");
        let pioneer = mount.join("PIONEER");
        for entry in std::fs::read_dir(&pioneer).unwrap() {
            let name = entry.unwrap().file_name().into_string().unwrap();
            if name != "rekordbox" && name != name.to_lowercase() {
                respell(&pioneer, &name);
            }
        }

        // Keep the database's `.EXT` spelling while the file uses lower case.
        let first = device::read(mount, Format::DeviceLibrary).unwrap();
        let analysis = &first.tracks[0].analysis_path;
        let actual_dat = DeviceAssets::on_stick(mount, analysis).unwrap();
        let actual_ext = rbl_anlz::sibling(&actual_dat, "EXT");
        std::fs::rename(&actual_ext, actual_ext.with_extension("ext")).unwrap();

        for format in [Format::DeviceLibrary, Format::OneLibrary] {
            let library = device::read(mount, format).unwrap();
            assert!(library.tracks.iter().all(|t| t.path.starts_with("/Contents/")), "{:?}", library.tracks);
            let state = AppState::new();
            state.remember_device_assets(mount, library.tracks.iter().map(|t| assets_of(mount, format, t)));
            let rows: Vec<RowDto> = library.tracks.iter().enumerate().map(|(at, t)| row_dto(&device_row(mount, t, at))).collect();
            for (row, track) in rows.iter().zip(&library.tracks) {
                let spelled = mount.join(track.path.trim_start_matches('/'));
                assert_eq!(row.id, rbl_index::folder::loose_id(&spelled), "{format:?}: the row keeps the library's spelling");
                let opened = openable(&state, &row.id, spelled);
                assert_eq!(std::fs::read(&opened).unwrap().len(), 512, "{format:?}: {}", opened.display());
            }
            let full = state.device_assets(&rows[0].id).unwrap();
            assert!(full.analysis_dat().is_some_and(|dat| dat.is_file()), "{format:?}: {full:?}");
            assert!(full.artwork_file().is_some_and(|art| art.is_file()), "{format:?}: {full:?}");
            let cues = tauri::async_runtime::block_on(device_track_cues(
                mount.to_string_lossy().into_owned(), format_name(format).to_owned(),
                library.tracks[0].id, rows[0].id.clone(),
            )).unwrap();
            assert!(cues.iter().any(|cue| cue.letter == "A" && cue.position_ms == 25), "{format:?}: cue read resolves case-spelled EXT");
            assert_eq!(track_ids(mount, format, &[rows[1].id.clone()]).unwrap(), vec![library.tracks[1].id], "{format:?}");
        }
        // Anything that is not a stick's track is handed back as it came.
        let elsewhere = mount.join("contents/elsewhere.mp3");
        assert_eq!(openable(&AppState::new(), &rbl_index::folder::loose_id(&elsewhere), elsewhere.clone()), elsewhere);
    }

    #[test]
    fn a_sticks_track_draws_every_palettes_waveforms_from_the_stick() {
        // #372: a track loaded from a USB's library showed no waveform. The
        // deck asks for the palette's overview and detail (3Band by default:
        // PWV6/PWV7 in the .2EX), not the .DAT's PWAV that the #319 test
        // checks, so each kind is pinned here as the deck and the browser ask
        // for it, from the files an export puts on the stick.
        let (src, dest) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        // Seeds of 2 and up: the export raises a preview column lower than
        // that (#278), which would not compare.
        let bytes = |len: usize, seed: u8| -> Vec<u8> { (0..len).map(|i| u8::try_from(i % 29).unwrap() + seed).collect() };
        let (pwav, pwv3, pwv4, pwv5, pwv6, pwv7) = (bytes(400, 2), bytes(300, 2), bytes(1_200 * 6, 3), bytes(300 * 2, 4), bytes(1_200 * 3, 5), bytes(300 * 3, 6));
        let path = src.path().join("t1.mp3");
        std::fs::write(&path, vec![1; 512]).unwrap();
        let track = rbl_export::SourceTrack {
            id: 1,
            source_path: path,
            title: "Track 1".into(),
            analysis: vec![
                ("DAT".into(), rbl_anlz::AnlzBuilder::new().path("/t1.mp3").waveform_preview(b"PWAV", &pwav).finish()),
                (
                    "EXT".into(),
                    rbl_anlz::AnlzBuilder::new()
                        .path("/t1.mp3")
                        .waveform_scroll(b"PWV3", 1, &pwv3)
                        .waveform_scroll(b"PWV4", 6, &pwv4)
                        .waveform_scroll(b"PWV5", 2, &pwv5)
                        .finish(),
                ),
                ("2EX".into(), rbl_anlz::AnlzBuilder::new().path("/t1.mp3").waveform_scroll(b"PWV6", 3, &pwv6).waveform_scroll(b"PWV7", 3, &pwv7).finish()),
            ],
            ..Default::default()
        };
        rbl_export::export(dest.path(), &[track], &[]).unwrap();
        // USB export replaces the collection's two PWV4 summary fields;
        // height and RGB are still the source bytes read back by the deck.
        let mut device_pwv4 = pwv4.clone();
        for column in device_pwv4.chunks_exact_mut(6) {
            column[1] = 255;
            column[2] = 127;
        }
        let mount = dest.path();

        for format in [Format::DeviceLibrary, Format::OneLibrary] {
            let library = device::read(mount, format).unwrap();
            let state = Arc::new(AppState::new());
            state.remember_device_assets(mount, library.tracks.iter().map(|t| assets_of(mount, format, t)));
            let row = row_dto(&device_row(mount, &library.tracks[0], 0));
            assert_eq!(row.analysed, 1, "{format:?}: the deck draws only an analysed row's waveform");
            let assets = state.device_assets(&row.id).unwrap();
            let dat = assets.analysis_dat().unwrap();
            // Each palette's pair, as `waveformKindOf` names them.
            for (kind, want) in [
                ("bands", &pwv6),
                ("bandsDetail", &pwv7),
                ("colour", &device_pwv4),
                ("colourDetail", &pwv5),
                ("mono", &pwav),
                ("monoDetail", &pwv3),
            ] {
                assert_eq!(&crate::commands::waveform_of(&dat, kind, None, None), want, "{format:?} {kind}");
                assert_eq!(&crate::commands::device_waveform_of(&assets, kind, None, None), want, "{format:?} {kind}");
            }
            for (extension, mixed, kinds) in [
                ("EXT", "eXt", vec![("colour", &device_pwv4, 6), ("colourDetail", &pwv5, 2), ("monoDetail", &pwv3, 1)]),
                ("2EX", "2eX", vec![("bands", &pwv6, 3), ("bandsDetail", &pwv7, 3)]),
            ] {
                let exact = dat.with_extension(extension);
                let variant = dat.with_extension(mixed);
                let held = dat.with_extension("held");
                // Two-step rename also changes spelling on case-insensitive hosts.
                std::fs::rename(&exact, &held).unwrap();
                std::fs::rename(&held, &variant).unwrap();
                let case_sensitive = !exact.exists();
                for (kind, want, stride) in &kinds {
                    assert_eq!(&crate::commands::device_waveform_of(&assets, kind, None, None), *want, "{format:?} mixed {kind}");
                    assert_eq!(&crate::commands::device_waveform_of(&assets, kind, Some(2), Some(3)), &want[2 * stride..5 * stride], "{format:?} window {kind}");
                    if case_sensitive {
                        assert!(crate::commands::waveform_of(&dat, kind, None, None).is_empty(), "unchanged collection route stays exact-spelled");
                    }
                }
                if case_sensitive {
                    let second = dat.with_extension(extension.to_lowercase());
                    std::fs::copy(&variant, &second).unwrap();
                    for (kind, _, _) in &kinds {
                        assert!(crate::commands::device_waveform_of(&assets, kind, None, None).is_empty(), "ambiguous {kind}");
                    }
                    // An exact name is authoritative even beside ambiguous variants.
                    std::fs::write(&exact, rbl_anlz::AnlzBuilder::new().path("/empty").finish()).unwrap();
                    for (kind, _, _) in &kinds {
                        assert!(crate::commands::device_waveform_of(&assets, kind, None, None).is_empty(), "exact empty {kind} must not fall back");
                    }
                    std::fs::remove_file(&exact).unwrap();
                    std::fs::remove_file(&second).unwrap();
                }
                std::fs::rename(&variant, &held).unwrap();
                for (kind, _, _) in &kinds {
                    assert!(crate::commands::device_waveform_of(&assets, kind, None, None).is_empty(), "missing {kind}");
                }
                assert_eq!(crate::commands::device_waveform_of(&assets, "mono", None, None), pwav, "missing companion preserves DAT preview");
                std::fs::rename(&held, &exact).unwrap();
            }
            let held_dat = dat.with_extension("held-dat");
            std::fs::rename(&dat, &held_dat).unwrap();
            assert!(crate::commands::device_waveform_of(&assets, "colour", None, None).is_empty(), "DAT remains required");
            std::fs::rename(&held_dat, &dat).unwrap();
        }
    }

    #[test]
    fn a_sticks_track_without_a_2ex_has_no_bands_but_keeps_its_dat_preview() {
        // #372: a stick exported before 3Band data existed carries only the
        // .DAT and .EXT. The 3Band kinds are then empty, which is what sends
        // the deck's overview to the .DAT's PWAV, as rekordbox's does; that
        // PWAV, and the .EXT's colour tags, must still come from the stick.
        let (src, dest) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let bytes = |len: usize, seed: u8| -> Vec<u8> { (0..len).map(|i| u8::try_from(i % 29).unwrap() + seed).collect() };
        let (pwav, pwv4) = (bytes(400, 2), bytes(1_200 * 6, 3));
        let path = src.path().join("t1.mp3");
        std::fs::write(&path, vec![1; 512]).unwrap();
        let track = rbl_export::SourceTrack {
            id: 1,
            source_path: path,
            title: "Track 1".into(),
            analysis: vec![
                ("DAT".into(), rbl_anlz::AnlzBuilder::new().path("/t1.mp3").waveform_preview(b"PWAV", &pwav).finish()),
                ("EXT".into(), rbl_anlz::AnlzBuilder::new().path("/t1.mp3").waveform_scroll(b"PWV4", 6, &pwv4).finish()),
            ],
            ..Default::default()
        };
        rbl_export::export(dest.path(), &[track], &[]).unwrap();
        // USB export replaces the collection's two PWV4 summary fields;
        // height and RGB are still the source bytes read back by the deck.
        let mut device_pwv4 = pwv4.clone();
        for column in device_pwv4.chunks_exact_mut(6) {
            column[1] = 255;
            column[2] = 127;
        }
        let mount = dest.path();

        for format in [Format::DeviceLibrary, Format::OneLibrary] {
            let library = device::read(mount, format).unwrap();
            let state = Arc::new(AppState::new());
            state.remember_device_assets(mount, library.tracks.iter().map(|t| assets_of(mount, format, t)));
            let row = row_dto(&device_row(mount, &library.tracks[0], 0));
            assert_eq!(row.analysed, 1, "{format:?}");
            let dat = state.device_assets(&row.id).unwrap().analysis_dat().unwrap();
            assert!(!rbl_anlz::sibling(&dat, "2EX").exists(), "{format:?}: the export wrote no .2EX");
            for kind in ["bands", "bandsDetail"] {
                assert!(crate::commands::waveform_of(&dat, kind, None, None).is_empty(), "{format:?} {kind}");
            }
            assert_eq!(crate::commands::waveform_of(&dat, "mono", None, None), pwav, "{format:?}");
            assert_eq!(crate::commands::waveform_of(&dat, "colour", None, None), device_pwv4, "{format:?}");
        }
    }

    #[test]
    fn a_stick_path_that_climbs_out_is_not_read() {
        let stick = crate::test_stick::stick();
        std::fs::create_dir_all(stick.path().join("PIONEER")).unwrap();
        let assets = DeviceAssets { mount: stick.path().join("PIONEER"), audio: String::new(), analysis: "/../outside.DAT".into(), artwork: "../x.jpg".into(), library: None };
        std::fs::write(stick.path().join("outside.DAT"), b"x").unwrap();
        assert_eq!((assets.analysis_dat(), assets.artwork_file()), (None, None));
    }

    #[test]
    fn a_stick_file_that_is_not_there_is_not_named() {
        // The join no longer asks the file system (#271), so a missing file
        // must still come back as nothing rather than as a path to open.
        let stick = crate::test_stick::stick();
        std::fs::create_dir_all(stick.path().join("PIONEER/Artwork/00001")).unwrap();
        std::fs::write(stick.path().join("PIONEER/Artwork/00001/a1.jpg"), b"jpeg").unwrap();
        let assets = DeviceAssets {
            mount: stick.path().to_path_buf(),
            audio: "/Contents/missing.mp3".into(),
            analysis: "/PIONEER/USBANLZ/P000/00000001/ANLZ0000.DAT".into(),
            artwork: "/PIONEER/Artwork/00001/a1.jpg".into(),
            library: None,
        };
        assert_eq!((assets.audio_file(), assets.analysis_dat()), (None, None));
        assert_eq!(assets.artwork_file(), Some(stick.path().join("PIONEER/Artwork/00001/a1.jpg")));
    }

    #[cfg(unix)]
    #[test]
    fn a_stick_file_reached_through_a_link_is_not_named() {
        // A stick's library is untrusted: a link where it names a `.DAT` or
        // artwork, or a linked folder on the way, must not lead out of the
        // stick to another file (#271 review).
        let dir = tempfile::tempdir().unwrap();
        let (stick, outside) = (dir.path().join("STICK"), dir.path().join("outside"));
        std::fs::create_dir_all(stick.join("PIONEER/Artwork/00001")).unwrap();
        std::fs::create_dir_all(stick.join("PIONEER/USBANLZ")).unwrap();
        std::fs::create_dir_all(outside.join("00000001")).unwrap();
        std::fs::write(outside.join("00000001/ANLZ0000.DAT"), b"dat").unwrap();
        std::fs::write(outside.join("secret"), b"secret").unwrap();
        std::os::unix::fs::symlink(outside.join("secret"), stick.join("PIONEER/Artwork/00001/a1.jpg")).unwrap();
        std::os::unix::fs::symlink(&outside, stick.join("PIONEER/USBANLZ/P000")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret"), stick.join("Contents.mp3")).unwrap();

        let assets = DeviceAssets {
            mount: stick.clone(),
            audio: "/Contents.mp3".into(),
            analysis: "/PIONEER/USBANLZ/P000/00000001/ANLZ0000.DAT".into(),
            artwork: "/PIONEER/Artwork/00001/a1.jpg".into(),
            library: None,
        };
        assert_eq!((assets.audio_file(), assets.analysis_dat(), assets.artwork_file()), (None, None, None));
        // The case-insensitive fallback (#334) does not get round it either.
        let shouted = DeviceAssets { analysis: assets.analysis.to_uppercase(), artwork: assets.artwork.to_uppercase(), ..assets };
        assert_eq!((shouted.analysis_dat(), shouted.artwork_file()), (None, None));
    }

    #[test]
    fn a_reread_or_ejected_stick_forgets_its_earlier_tracks() {
        let (first, other) = (Path::new("/Volumes/STICK"), Path::new("/Volumes/OTHER"));
        let at = |mount: &Path, analysis: &str| DeviceAssets { mount: mount.to_path_buf(), audio: String::new(), analysis: analysis.into(), artwork: String::new(), library: None };
        let state = AppState::new();
        state.remember_device_assets(first, [("file:/Volumes/STICK/a.mp3".to_string(), at(first, "/a.DAT"))]);
        state.remember_device_assets(other, [("file:/Volumes/OTHER/o.mp3".to_string(), at(other, "/o.DAT"))]);

        // A different stick read at the same mount replaces the first one's tracks.
        state.remember_device_assets(first, [("file:/Volumes/STICK/b.mp3".to_string(), at(first, "/b.DAT"))]);
        assert_eq!(state.device_assets("file:/Volumes/STICK/a.mp3"), None);
        assert_eq!(state.device_assets("file:/Volumes/STICK/b.mp3"), Some(at(first, "/b.DAT")));
        assert_eq!(state.device_assets("file:/Volumes/OTHER/o.mp3"), Some(at(other, "/o.DAT")), "another mount is untouched");

        state.forget_device_assets(first);
        assert_eq!(state.device_assets("file:/Volumes/STICK/b.mp3"), None);
        assert_eq!(state.device_assets("file:/Volumes/OTHER/o.mp3"), Some(at(other, "/o.DAT")));
    }

    #[test]
    fn a_view_orders_a_playlist_and_pages_it() {
        let (_src, dest) = stick();
        let library = device::read(dest.path(), Format::DeviceLibrary).unwrap();
        let friday = library.nodes.iter().find(|n| n.name == "Friday").unwrap();
        let rows: Vec<DeviceRow> = friday.tracks.iter().enumerate().map(|(at, id)| device_row(dest.path(), library.track(*id).unwrap(), at)).collect();
        let spec = rbl_index::ViewSpec {
            source: rbl_index::TrackSource::Collection,
            sort: rbl_index::SortColumn::Title,
            descending: true,
            query: String::new(),
            filter: rbl_index::TrackFilter::default(),
        };
        let view = DeviceView::open(rows, &spec, rbl_index::SearchField::All);
        let page = fetch_rows(&view, 0, 10).unwrap();
        assert_eq!(page.iter().map(|r| (r.title.as_str(), r.track_no)).collect::<Vec<_>>(), [("Track 2", 2), ("Track 1", 1)]);
        assert_eq!(ids_in_range(&view, 1, 0), vec![page[0].id.clone(), page[1].id.clone()]);
        assert!(fetch_rows(&view, 0, MAX_ROWS + 1).is_err());
    }
    #[test]
    fn coincident_memory_point_created_after_loop_keeps_both_colours() {
        coincident_memory_colours(true);
    }

    #[test]
    fn coincident_memory_loop_created_after_point_keeps_both_colours() {
        coincident_memory_colours(false);
    }

    fn coincident_memory_colours(loop_first: bool) {
        let collection = tempfile::tempdir().unwrap();
        let location = rbl_db::fixture::build(collection.path(), rbl_db::fixture::Shape::default()).unwrap();
        let content = rbl_db::fixture::track_id(0);
        let audio = collection.path().join("generated.wav");
        let bytes = wav(441_000);
        std::fs::write(&audio, &bytes).unwrap();
        rbl_db::fixture::point_at_audio(&location, 0, &audio.to_string_lossy(), 10).unwrap();
        let mut writer = rbl_db::write::Writer::open(location.clone(), collection.path().join("backups")).unwrap();
        let relative = writer.analysis_data_path_for(&content).unwrap();
        let dat = location.share_root.join(relative.trim_start_matches('/'));
        std::fs::create_dir_all(dat.parent().unwrap()).unwrap();
        let analysis = rbl_anlz::AnlzBuilder::new().path(&audio.to_string_lossy()).finish();
        for extension in ["DAT", "EXT"] { std::fs::write(dat.with_extension(extension), &analysis).unwrap(); }
        writer.set_analysis(&content, &rbl_db::write::AnalysisWrite {
            bpm_x100: 12_800, key: None, analysis_path: &relative, length_sec: Some(10),
        }).unwrap();
        // Normal memory additions distinguish a point from a loop at the
        // same start. Use actual collection writes and normal export extras.
        for is_loop in [loop_first, !loop_first] {
            let cue = if is_loop { writer.add_loop(&content, 0, 3_000, 5_000, 0).unwrap() }
                else { writer.add_cue(&content, 0, 3_000).unwrap() };
            writer.set_cue_colour(&cue, Some(if is_loop { 2 } else { 1 })).unwrap();
        }
        drop(writer);
        let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
        let (library, _) = rbl_index::load(&db).unwrap();
        let state = AppState::with_backups(collection.path().join("backups"));
        state.set_library(library, false, db.schema().db_version, 0, location.clone());
        let library = state.library().unwrap();
        let selection = crate::commands::ExportSelection::from_playlists_and_tracks(
            &state, &library, &state.share_root(), &[], &[content.parse().unwrap()], false).unwrap();
        assert_eq!(selection.tracks[0].cues.as_ref().unwrap().len(), 2);
        let stick = tempfile::tempdir().unwrap();
        assert!(rbl_export::export(stick.path(), &selection.tracks, &selection.playlists).unwrap().verified);
        let before = contents_under(stick.path());
        let master_before = std::fs::read(&location.master_db).unwrap();
        for format in [Format::DeviceLibrary, Format::OneLibrary] {
            let device = device::read(stick.path(), format).unwrap();
            let track = &device.tracks[0];
            let sql = if format == Format::OneLibrary { one_library_cues(stick.path()) } else { HashMap::new() };
            let mut remaining = MAX_BROWSER_EXT_VIEW_BYTES;
            let cues = device_cues(stick.path(), track, format, &sql, &mut remaining);
            let memory: Vec<_> = cues.iter().filter(|cue| cue.is_memory()).collect();
            assert_eq!(memory.len(), 2, "{format:?}, loop_first={loop_first}");
            let point = memory.iter().find(|cue| cue.out_ms <= cue.position_ms).unwrap();
            let loop_cue = memory.iter().find(|cue| cue.out_ms > cue.position_ms).unwrap();
            assert_eq!((point.position_ms, point.memory_colour), (3_000, Some(1)), "{format:?}, loop_first={loop_first}");
            assert_eq!((loop_cue.position_ms, loop_cue.out_ms, loop_cue.memory_colour), (3_000, 5_000, Some(2)), "{format:?}, loop_first={loop_first}");
        }
        assert_eq!(contents_under(stick.path()), before);
        let device = device::read(stick.path(), Format::OneLibrary).unwrap();
        let track = &device.tracks[0];
        let sql = one_library_cues(stick.path());
        let ext = assets_of(stick.path(), Format::OneLibrary, track).1.analysis_dat().unwrap().with_extension("EXT");
        for only in ["point", "loop", "wrong_loop_end"] {
            let mut companion = rbl_anlz::Anlz::read(&ext).unwrap();
            companion.sections.retain(|section| !section.is_cue_list());
            let mut kept: Vec<_> = selection.tracks[0].cues.as_ref().unwrap().iter()
                .filter(|cue| cue.loop_time_ms.is_some() == (only != "point")).cloned().collect();
            if only == "wrong_loop_end" { kept[0].loop_time_ms = Some(6_000); }
            companion.sections.extend(rbl_anlz::cues::sections(&kept, true));
            std::fs::write(&ext, companion.to_bytes()).unwrap();
            let edited = contents_under(stick.path());
            let mut remaining = MAX_BROWSER_EXT_VIEW_BYTES;
            let cues = device_cues(stick.path(), track, Format::OneLibrary, &sql, &mut remaining);
            assert_eq!(cues.len(), 2, "SQL timing/identity remains authoritative: {only}");
            for cue in cues {
                let expected = if cue.out_ms > cue.position_ms {
                    (only == "loop").then_some(2)
                } else { (only == "point").then_some(1) };
                assert_eq!(cue.position_ms, 3_000);
                assert_eq!(cue.memory_colour, expected, "{only}, out={}", cue.out_ms);
            }
            assert_eq!(contents_under(stick.path()), edited);
        }
        assert_eq!(std::fs::read(&location.master_db).unwrap(), master_before);
        assert_eq!(std::fs::read(audio).unwrap(), bytes);
        for extension in ["DAT", "EXT"] { assert_eq!(std::fs::read(dat.with_extension(extension)).unwrap(), analysis); }
    }

    #[test]
    fn browsing_both_device_formats_reads_cues_without_changing_a_clean_stick() {
        let rig = rig_with(|index, track| {
            analysed_on_the_stick(index, track);
            if index == 0 {
                track.cues = Some(vec![
                    rbl_anlz::cues::ExportCue {
                        kind: 1,
                        time_ms: 1_000,
                        color_code: 46,
                        ..Default::default()
                    },
                    rbl_anlz::cues::ExportCue {
                        kind: 5,
                        time_ms: 2_000,
                        ..Default::default()
                    },
                    rbl_anlz::cues::ExportCue {
                        time_ms: 3_000,
                        loop_time_ms: Some(5_000),
                        color_id: 3,
                        ..Default::default()
                    },
                ]);
            }
        });
        let mount = rig.stick.path();
        let one_path = mount.join("PIONEER/rekordbox/exportLibrary.db");
        let writer = rbl_onelibrary::playlists::open_read_write(&one_path).unwrap();
        let mode: String = writer.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0)).unwrap();
        assert_eq!(mode, "wal");
        drop(writer);
        assert!(!one_path.with_extension("db-wal").exists());
        assert!(!one_path.with_extension("db-shm").exists());
        let before = contents_under(mount);
        let import_libraries = crate::usb_import::library_trees(mount).unwrap();
        assert!(import_libraries.iter().any(|library| library.name == "OneLibrary" && !library.nodes.is_empty()));
        let probe = device::read(mount, Format::DeviceLibrary).unwrap();
        let probe_track = probe.tracks.iter().find(|track| track.title == "Track 0").unwrap();
        let probe_ext = assets_of(mount, Format::DeviceLibrary, probe_track).1.analysis_dat().unwrap().with_extension("EXT");
        assert!(probe_ext.is_file(), "{}", probe_ext.display());
        assert_ne!(rbl_anlz::Anlz::read(&probe_ext).unwrap().cue_entries().len(), 0);
        #[cfg(unix)]
        let original_ext = std::fs::read(&probe_ext).unwrap();
        for format in [Format::DeviceLibrary, Format::OneLibrary] {
            let library = device::read(mount, format).unwrap();
            let one_cues = if format == Format::OneLibrary {
                one_library_cues(mount)
            } else {
                HashMap::new()
            };
            let mut remaining = MAX_BROWSER_EXT_VIEW_BYTES;
            let rows: Vec<_> = library
                .tracks
                .iter()
                .enumerate()
                .map(|(at, track)| {
                    let mut row = device_row(mount, track, at);
                    row.cues = device_cues(mount, track, format, &one_cues, &mut remaining).into();
                    row
                })
                .collect();
            let cued_row = rows.iter().find(|row| row.title == "Track 0").unwrap();
            assert!(cued_row.cues.iter().any(|cue| cue.is_memory() && cue.position_ms == 3_000 && cue.out_ms == 5_000), "{format:?}");
            let view = DeviceView::open(
                rows,
                &rbl_index::ViewSpec {
                    source: rbl_index::TrackSource::Collection,
                    sort: rbl_index::SortColumn::TrackNo,
                    descending: false,
                    query: String::new(),
                    filter: rbl_index::TrackFilter::default(),
                },
                rbl_index::SearchField::All,
            );
            let found = fetch_rows(&view, 0, 10).unwrap();
            let cued = found.iter().find(|row| row.title == "Track 0").unwrap();
            assert_eq!(
                cued.hot_cues
                    .iter()
                    .map(|cue| (cue.0, cue.1, cue.3))
                    .collect::<Vec<_>>(),
                [('A', 1_000, false), ('D', 2_000, false)],
                "{format:?}"
            );
            assert_eq!(cued.hot_cues[0].2, cue_colour_css(46), "{format:?}");
            assert_eq!(cued.memory_cues, [3_000], "{format:?}");
            assert_eq!(cued.memory_cue_colours, [2], "{format:?}");
            assert!(
                found
                    .iter()
                    .filter(|row| row.title != "Track 0")
                    .all(|row| row.hot_cues.is_empty() && row.memory_cues.is_empty()),
                "{format:?}"
            );
        }
        assert_eq!(
            contents_under(mount),
            before,
            "browsing a clean stick must not write to it"
        );

        let library = device::read(mount, Format::DeviceLibrary).unwrap();
        let track = library
            .tracks
            .iter()
            .find(|track| track.title == "Track 0")
            .unwrap();
        let ext = assets_of(mount, Format::DeviceLibrary, track)
            .1
            .analysis_dat()
            .unwrap()
            .with_extension("EXT");
        std::fs::write(&ext, b"malformed analysis").unwrap();
        let mut remaining = MAX_BROWSER_EXT_VIEW_BYTES;
        let mut damaged = device_row(mount, track, 0);
        damaged.cues = device_cues(mount, track, Format::DeviceLibrary, &HashMap::new(), &mut remaining).into();
        assert_eq!(row_dto(&damaged).hot_cues.len(), 0);
        let one_cues = one_library_cues(mount);
        let mut still_in_database = device_row(mount, track, 0);
        still_in_database.cues = device_cues(mount, track, Format::OneLibrary, &one_cues, &mut remaining).into();
        assert_eq!(row_dto(&still_in_database).memory_cues, [3_000]);
        #[cfg(unix)]
        {
            let outside = tempfile::tempdir().unwrap();
            let target = outside.path().join("ANLZ0000.EXT");
            std::fs::write(&target, original_ext).unwrap();
            std::fs::remove_file(&ext).unwrap();
            std::os::unix::fs::symlink(&target, &ext).unwrap();
            let mut linked = device_row(mount, track, 0);
            linked.cues = device_cues(mount, track, Format::DeviceLibrary, &HashMap::new(), &mut remaining).into();
            assert!(row_dto(&linked).hot_cues.is_empty(), "analysis symlinks outside the stick are not followed");
        }
    }

    #[test]
    fn oversized_browser_ext_is_nonfatal_and_bounded() {
        let rig = rig_with(|index, track| {
            analysed_on_the_stick(index, track);
            if index == 0 {
                track.cues = Some(vec![rbl_anlz::cues::ExportCue {
                    kind: 1,
                    time_ms: 1_000,
                    ..Default::default()
                }, rbl_anlz::cues::ExportCue {
                    time_ms: 3_000,
                    loop_time_ms: Some(5_000),
                    ..Default::default()
                }]);
            }
        });
        let mount = rig.stick.path();
        let library = device::read(mount, Format::DeviceLibrary).unwrap();
        let track = library.tracks.iter().find(|track| track.title == "Track 0").unwrap();
        let ext = assets_of(mount, Format::DeviceLibrary, track).1.analysis_dat().unwrap().with_extension("EXT");
        let mut analysis = rbl_anlz::Anlz::read(&ext).unwrap();
        analysis.sections.push(rbl_anlz::Section::new(b"JUNK", Vec::new(), vec![0; usize::try_from(MAX_BROWSER_EXT_BYTES).unwrap()]));
        std::fs::write(&ext, analysis.to_bytes()).unwrap();
        assert_ne!(rbl_anlz::Anlz::read(&ext).unwrap().cue_entries(), [] as [rbl_anlz::CueEntry; 0]);
        let before = contents_under(mount);
        for format in [Format::DeviceLibrary, Format::OneLibrary] {
            let one_cues = if format == Format::OneLibrary { one_library_cues(mount) } else { HashMap::new() };
            let mut remaining = MAX_BROWSER_EXT_VIEW_BYTES;
            let cues = device_cues(mount, track, format, &one_cues, &mut remaining);
            assert_eq!(remaining, MAX_BROWSER_EXT_VIEW_BYTES, "oversized file should not be read");
            let mut row = device_row(mount, track, 0);
            row.cues = cues.into();
            let dto = row_dto(&row);
            if format == Format::DeviceLibrary {
                assert_eq!(dto.hot_cues.len(), 0);
            } else {
                assert_eq!(dto.hot_cues[0].0, 'A');
                assert_eq!(dto.memory_cues, [3_000]);
            }
        }
        assert_eq!(contents_under(mount), before, "browsing must not write to the stick");
        std::fs::remove_file(&ext).unwrap();
        let mut remaining = MAX_BROWSER_EXT_VIEW_BYTES;
        assert_eq!(device_cues(mount, track, Format::DeviceLibrary, &HashMap::new(), &mut remaining).len(), 2, "absent EXT permits the bounded DAT fallback");
        assert_ne!(device_cues(mount, track, Format::OneLibrary, &one_library_cues(mount), &mut remaining), [] as [rbl_index::Cue; 0]);
    }

    /// A real EXT is waveform data around the cue lists (a few hundred KB for
    /// a normal track). A large playlist must not run its view budget dry
    /// before the later rows, which would show them with no cues at all.
    fn large_playlist_keeps_cues_on_every_row(format: Format) {
        use tauri::Manager;
        const TRACKS: u64 = 300;
        const PADDING: usize = 256 * 1024;
        let source = tempfile::tempdir().unwrap();
        let stick = tempfile::tempdir().unwrap();
        let mut seed = rbl_export::SourceTrack::default();
        analysed_on_the_stick(0, &mut seed);
        let (_, bytes) = seed.analysis.iter_mut().find(|(extension, _)| extension == "EXT").unwrap();
        let mut rich = rbl_anlz::parse(bytes).unwrap();
        rich.sections.insert(1, rbl_anlz::Section::new(b"JUNK", Vec::new(), vec![0; PADDING]));
        *bytes = rich.to_bytes();
        assert!(u64::from(u32::try_from(bytes.len()).unwrap()) * TRACKS > MAX_BROWSER_EXT_VIEW_BYTES, "the fixture outgrows the view budget");
        let tracks: Vec<_> = (1..=TRACKS)
            .map(|id| {
                let path = source.path().join(format!("t{id}.mp3"));
                std::fs::write(&path, [0_u8; 512]).unwrap();
                rbl_export::SourceTrack {
                    id, source_path: path, title: format!("Track {id}"),
                    analysis: seed.analysis.clone(), cues: seed.cues.clone(), ..Default::default()
                }
            })
            .collect();
        let playlists = [rbl_export::SourcePlaylist { id: 10, name: "Big".into(), track_indices: (0..tracks.len()).collect(), ..Default::default() }];
        rbl_export::export(stick.path(), &tracks, &playlists).unwrap();
        let before = contents_under(stick.path());
        let app = tauri::test::mock_app();
        app.manage(Arc::new(AppState::with_backups(source.path().join("backups"))));
        let state = app.state::<Arc<AppState>>();
        let spec: ViewSpecDto = serde_json::from_value(serde_json::json!({
            "source": {"kind":"collection"}, "sort":"trackNo", "descending":false, "query":""
        })).unwrap();
        let library = device::read(stick.path(), format).unwrap();
        let big = library.nodes.iter().find(|node| node.name == "Big").unwrap().id;
        let handle = tauri::async_runtime::block_on(open_view(
            &state, stick.path().to_string_lossy().into_owned(), format_name(format).into(), big.to_string(), &spec)).unwrap();
        let view = state.device_view(handle.view_id).unwrap();
        assert_eq!(view.rows.len(), 300);
        let bare: Vec<_> = view.rows.iter().enumerate().filter(|(_, row)| row.cues.is_empty()).map(|(at, _)| at).take(3).collect();
        assert!(bare.is_empty(), "{format:?}: rows without cues start at {bare:?}");
        assert_eq!(contents_under(stick.path()), before, "browsing must not write to the stick");
    }

    #[test]
    fn browser_ext_reads_charge_only_cue_sections_and_still_refuse_damage() {
        let rig = rig_with(analysed_on_the_stick);
        let mount = rig.stick.path();
        let library = device::read(mount, Format::DeviceLibrary).unwrap();
        let track = library.tracks.iter().find(|track| track.title == "Track 0").unwrap();
        let ext = assets_of(mount, Format::DeviceLibrary, track).1.analysis_dat().unwrap().with_extension("EXT");
        let mut padded = rbl_anlz::Anlz::read(&ext).unwrap();
        padded.sections.insert(0, rbl_anlz::Section::new(b"JUNK", Vec::new(), vec![0; 1024 * 1024]));
        padded.sections.push(rbl_anlz::Section::new(b"JUNK", Vec::new(), vec![0; 1024 * 1024]));
        let good = padded.to_bytes();
        std::fs::write(&ext, &good).unwrap();
        let mut remaining = MAX_BROWSER_EXT_VIEW_BYTES;
        let cues = device_cues(mount, track, Format::DeviceLibrary, &HashMap::new(), &mut remaining);
        assert_eq!(cues.len(), 2, "cue lists around two megabytes of waveform data");
        assert!(MAX_BROWSER_EXT_VIEW_BYTES - remaining < 16 * 1024, "the waveform bytes are skipped, not charged");
        // A bad frame after the cue lists still makes the companion unreadable.
        let mut damaged = good.clone();
        let tail = damaged.len() - (1024 * 1024 + 12);
        damaged[tail + 8..tail + 12].copy_from_slice(&0_u32.to_be_bytes());
        std::fs::write(&ext, &damaged).unwrap();
        assert!(rbl_anlz::parse(&damaged).is_err());
        let mut remaining = MAX_BROWSER_EXT_VIEW_BYTES;
        assert_eq!(device_cues(mount, track, Format::DeviceLibrary, &HashMap::new(), &mut remaining).len(), 0);
        // As does a declared file length that is not the file's.
        let mut resized = good.clone();
        resized.extend_from_slice(&[0; 4]);
        std::fs::write(&ext, &resized).unwrap();
        let mut remaining = MAX_BROWSER_EXT_VIEW_BYTES;
        assert_eq!(device_cues(mount, track, Format::DeviceLibrary, &HashMap::new(), &mut remaining).len(), 0);
    }

    #[test]
    fn browser_ext_refuses_one_to_eleven_stray_bytes_after_the_last_section() {
        let rig = rig_with(analysed_on_the_stick);
        let mount = rig.stick.path();
        let library = device::read(mount, Format::DeviceLibrary).unwrap();
        let track = library.tracks.iter().find(|track| track.title == "Track 0").unwrap();
        let dat = assets_of(mount, Format::DeviceLibrary, track).1.analysis_dat().unwrap();
        let ext = dat.with_extension("EXT");
        let (good_ext, good_dat) = (std::fs::read(&ext).unwrap(), std::fs::read(&dat).unwrap());
        let mut remaining = MAX_BROWSER_EXT_VIEW_BYTES;
        assert!(!device_cues(mount, track, Format::DeviceLibrary, &HashMap::new(), &mut remaining).is_empty(), "the intact companion is read");
        for stray in 1..=11_usize {
            // The header's file length is made to match the longer file, so only
            // the unframed remainder is wrong.
            let mut bytes = good_ext.clone();
            bytes.extend(std::iter::repeat_n(0xAB, stray));
            let declared = u32::try_from(bytes.len()).unwrap();
            bytes[8..12].copy_from_slice(&declared.to_be_bytes());
            assert!(rbl_anlz::parse(&bytes).is_err(), "{stray}: the reference parser refuses it");
            std::fs::write(&ext, &bytes).unwrap();
            let mut remaining = MAX_BROWSER_EXT_VIEW_BYTES;
            assert!(read_browser_ext(&ext, &mut remaining).is_none(), "{stray}: EXT");
            let mut remaining = MAX_BROWSER_EXT_VIEW_BYTES;
            assert!(device_cues(mount, track, Format::DeviceLibrary, &HashMap::new(), &mut remaining).is_empty(), "{stray}: EXT cues");
        }
        // The same remainder on a DAT-only export is refused too.
        std::fs::remove_file(&ext).unwrap();
        for stray in 1..=11_usize {
            let mut bytes = good_dat.clone();
            bytes.extend(std::iter::repeat_n(0xAB, stray));
            let declared = u32::try_from(bytes.len()).unwrap();
            bytes[8..12].copy_from_slice(&declared.to_be_bytes());
            assert!(rbl_anlz::parse(&bytes).is_err());
            std::fs::write(&dat, &bytes).unwrap();
            let mut remaining = MAX_BROWSER_EXT_VIEW_BYTES;
            assert!(read_browser_ext(&dat, &mut remaining).is_none(), "{stray}: DAT");
            let mut remaining = MAX_BROWSER_EXT_VIEW_BYTES;
            assert!(device_cues(mount, track, Format::DeviceLibrary, &HashMap::new(), &mut remaining).is_empty(), "{stray}: DAT cues");
        }
    }

    #[test]
    fn large_device_library_playlist_keeps_cues_on_every_row() {
        large_playlist_keeps_cues_on_every_row(Format::DeviceLibrary);
    }

    #[test]
    fn duplicate_device_library_occurrences_keep_browser_cues() {
        duplicate_browser_cues(Format::DeviceLibrary);
    }

    #[test]
    fn duplicate_onelibrary_occurrences_keep_browser_memory_colours() {
        duplicate_browser_cues(Format::OneLibrary);
    }

    fn duplicate_browser_cues(format: Format) {
        use tauri::Manager;
        let source = tempfile::tempdir().unwrap();
        let stick = tempfile::tempdir().unwrap();
        let mut tracks = Vec::new();
        for id in 1..=2_u64 {
            let path = source.path().join(format!("generated-{id}.wav"));
            std::fs::write(&path, wav(44_100)).unwrap();
            let mut track = rbl_export::SourceTrack { id, source_path: path, title: format!("Track {id}"), ..Default::default() };
            analysed_on_the_stick(0, &mut track);
            let (_, bytes) = track.analysis.iter_mut().find(|(extension, _)| extension == "EXT").unwrap();
            let mut rich = rbl_anlz::parse(bytes).unwrap();
            rich.sections.push(rbl_anlz::Section::new(b"JUNK", Vec::new(), vec![0; 1024 * 1024]));
            *bytes = rich.to_bytes();
            // Different rows must keep their own cue source, even when the
            // collection originally selected identical audio metadata.
            track.cues.as_mut().unwrap()[1].color_id = if id == 1 { 3 } else { 5 };
            tracks.push(track);
        }
        let playlists = [
            rbl_export::SourcePlaylist { id: 10, name: "Repeated".into(), track_indices: [vec![0; 65], vec![1]].concat(), ..Default::default() },
            rbl_export::SourcePlaylist { id: 20, name: "Independent".into(), track_indices: vec![1], ..Default::default() },
        ];
        rbl_export::export(stick.path(), &tracks, &playlists).unwrap();
        let before = contents_under(stick.path());
        let source_before = contents_under(source.path());
        let app = tauri::test::mock_app();
        app.manage(Arc::new(AppState::with_backups(source.path().join("backups"))));
        let state = app.state::<Arc<AppState>>();
        let spec: ViewSpecDto = serde_json::from_value(serde_json::json!({
            "source": {"kind":"collection"}, "sort":"trackNo", "descending":false, "query":""
        })).unwrap();
        let library = device::read(stick.path(), format).unwrap();
        let repeated = library.nodes.iter().find(|node| node.name == "Repeated").unwrap().id;
        let independent = library.nodes.iter().find(|node| node.name == "Independent").unwrap().id;
        let open = |playlist: u32| tauri::async_runtime::block_on(open_view(
            &state, stick.path().to_string_lossy().into_owned(), format_name(format).into(), playlist.to_string(), &spec)).unwrap();
        let handle = open(repeated);
        let view = state.device_view(handle.view_id).unwrap();
        assert_eq!(view.rows.len(), 66);
        let other = open(independent);
        let other = state.device_view(other.view_id).unwrap();
        assert_eq!(other.rows[0].cues.iter().find(|cue| cue.is_memory()).unwrap().memory_colour, Some(4));
        let first = &view.rows[0];
        assert!(!first.cues.is_empty());
        for (index, row) in view.rows.iter().take(65).enumerate() {
            assert_eq!(row.cues.len(), first.cues.len(), "{format:?}, occurrence {index}");
            assert!(Arc::ptr_eq(&row.cues, &first.cues), "one allocation per exact device ID");
            assert_eq!(row.cues.iter().find(|cue| cue.is_memory()).unwrap().memory_colour, Some(2), "{format:?}, occurrence {index}");
        }
        assert_eq!(view.rows[65].cues.iter().find(|cue| cue.is_memory()).unwrap().memory_colour, Some(4));
        assert_eq!(contents_under(stick.path()), before);
        let track = library.track(first.id).unwrap();
        let ext = assets_of(stick.path(), format, track).1.analysis_dat().unwrap().with_extension("EXT");
        let original_ext = std::fs::read(&ext).unwrap();
        // Two different device IDs may refer to the same audio while keeping
        // distinct analysis records. Do not key reuse by that shared path.
        let other_track = &library.tracks[1];
        assert_ne!(track.analysis_path, other_track.analysis_path);
        let pdb = stick.path().join("PIONEER/rekordbox/export.pdb");
        let mut pdb_bytes = std::fs::read(&pdb).unwrap();
        let from = rbl_pdb::build::device_sql_string(&other_track.path);
        let to = rbl_pdb::build::device_sql_string(&track.path);
        assert_eq!(from.len(), to.len());
        let at = pdb_bytes.windows(from.len()).position(|bytes| bytes == from).unwrap();
        pdb_bytes[at..at + to.len()].copy_from_slice(&to);
        std::fs::write(&pdb, pdb_bytes).unwrap();
        let database = rbl_onelibrary::playlists::open_read_write(&stick.path().join("PIONEER/rekordbox/exportLibrary.db")).unwrap();
        database.execute("UPDATE content SET path=?1 WHERE content_id=?2", rusqlite::params![track.path, other_track.id]).unwrap();
        drop(database);
        let aliased = device::read(stick.path(), format).unwrap();
        assert_eq!(aliased.track(track.id).unwrap().path, aliased.track(other_track.id).unwrap().path);
        let aliases_before = contents_under(stick.path());
        let same_path = open(repeated);
        let same_path = state.device_view(same_path.view_id).unwrap();
        assert_eq!(same_path.rows[0].cues.iter().find(|cue| cue.is_memory()).unwrap().memory_colour, Some(2));
        assert_eq!(same_path.rows[65].cues.iter().find(|cue| cue.is_memory()).unwrap().memory_colour, Some(4));
        assert!(!Arc::ptr_eq(&same_path.rows[0].cues, &same_path.rows[65].cues));
        assert_eq!(contents_under(stick.path()), aliases_before);
        // A cached refusal is local to that ID, not to another audio alias.
        std::fs::write(&ext, b"invalid generated analysis").unwrap();
        let refused_before = contents_under(stick.path());
        let refused = open(repeated);
        let refused = state.device_view(refused.view_id).unwrap();
        for row in refused.rows.iter().take(65) {
            if format == Format::DeviceLibrary { assert!(row.cues.is_empty()); }
            else { assert_eq!(row.cues.iter().find(|cue| cue.is_memory()).unwrap().memory_colour, None); }
        }
        assert_eq!(refused.rows[65].cues.iter().find(|cue| cue.is_memory()).unwrap().memory_colour, Some(4));
        assert_eq!(contents_under(stick.path()), refused_before);
        let mut changed = rbl_anlz::parse(&original_ext).unwrap();
        changed.sections.retain(|section| !section.is_cue_list());
        let mut changed_cues = tracks[0].cues.clone().unwrap();
        changed_cues[1].color_id = 5;
        changed.sections.extend(rbl_anlz::cues::sections(&changed_cues, true));
        std::fs::write(&ext, changed.to_bytes()).unwrap();
        let rebuilt_before = contents_under(stick.path());
        let rebuilt = open(repeated);
        let rebuilt = state.device_view(rebuilt.view_id).unwrap();
        assert_eq!(rebuilt.rows[0].cues.iter().find(|cue| cue.is_memory()).unwrap().memory_colour, Some(4));
        assert_eq!(view.rows[0].cues.iter().find(|cue| cue.is_memory()).unwrap().memory_colour, Some(2));
        assert!(!Arc::ptr_eq(&rebuilt.rows[0].cues, &view.rows[0].cues), "rebuild owns a fresh snapshot");
        assert_eq!(rebuilt.rows.iter().map(|row| (row.id, row.position)).collect::<Vec<_>>(),
            view.rows.iter().map(|row| (row.id, row.position)).collect::<Vec<_>>());
        assert_eq!(contents_under(stick.path()), rebuilt_before);
        assert_eq!(contents_under(source.path()), source_before);
    }

    #[test]
    fn unique_device_rows_still_share_the_real_view_budget() {
        use tauri::Manager;
        let source = tempfile::tempdir().unwrap();
        let stick = tempfile::tempdir().unwrap();
        let tracks: Vec<_> = (1..=17_u64).map(|id| {
            let path = source.path().join(format!("generated-{id}.wav"));
            std::fs::write(&path, wav(44_100)).unwrap();
            let mut track = rbl_export::SourceTrack { id, source_path: path, title: format!("Track {id}"), ..Default::default() };
            analysed_on_the_stick(0, &mut track);
            track.cues.as_mut().unwrap()[1].color_id = 3;
            track
        }).collect();
        let playlists = [rbl_export::SourcePlaylist { id: 10, name: "Unique then repeat".into(),
            track_indices: [(0..17).collect::<Vec<_>>(), vec![0]].concat(), ..Default::default() }];
        rbl_export::export(stick.path(), &tracks, &playlists).unwrap();
        // Only cue sections count against the view budget, so give every
        // companion a 4 MiB legacy cue list (ignored beside PCO2) after export.
        let mut padded = 0;
        for relative in files_under(stick.path()).into_iter().filter(|file| Path::new(file).extension().is_some_and(|ext| ext.eq_ignore_ascii_case("EXT"))) {
            let path = stick.path().join(relative);
            let mut rich = rbl_anlz::parse(&std::fs::read(&path).unwrap()).unwrap();
            rich.sections.push(rbl_anlz::Section::new(b"PCOB", Vec::new(), vec![0; 4 * 1024 * 1024]));
            std::fs::write(&path, rich.to_bytes()).unwrap();
            padded += 1;
        }
        assert_eq!(padded, 17);
        let app = tauri::test::mock_app();
        app.manage(Arc::new(AppState::with_backups(source.path().join("backups"))));
        let state = app.state::<Arc<AppState>>();
        let spec: ViewSpecDto = serde_json::from_value(serde_json::json!({
            "source": {"kind":"collection"}, "sort":"trackNo", "descending":false, "query":""
        })).unwrap();
        for format in [Format::DeviceLibrary, Format::OneLibrary] {
            let library = device::read(stick.path(), format).unwrap();
            let playlist = library.nodes.iter().find(|node| !node.folder).unwrap().id;
            let handle = tauri::async_runtime::block_on(open_view(&state,
                stick.path().to_string_lossy().into_owned(), format_name(format).into(), playlist.to_string(), &spec)).unwrap();
            let view = state.device_view(handle.view_id).unwrap();
            assert_eq!(view.rows.len(), 18);
            for (index, row) in view.rows.iter().take(17).enumerate() {
                if format == Format::DeviceLibrary { assert_eq!(row.cues.len(), if index < 15 { 2 } else { 0 }); }
                else { assert_eq!(row.cues.iter().find(|cue| cue.is_memory()).unwrap().memory_colour,
                    (index < 15).then_some(2)); }
            }
            assert_eq!(view.rows[17].id, view.rows[0].id);
            assert_eq!(view.rows[17].cues.len(), 2);
            assert_eq!(view.rows[17].cues.iter().find(|cue| cue.is_memory()).unwrap().memory_colour, Some(2));
        }
    }

    #[test]
    fn browser_ext_reads_share_a_view_budget() {
        let rig = rig_with(|index, track| {
            analysed_on_the_stick(index, track);
        });
        let mount = rig.stick.path();
        let library = device::read(mount, Format::DeviceLibrary).unwrap();
        let track = library.tracks.iter().find(|track| track.title == "Track 0").unwrap();
        let ext = assets_of(mount, Format::DeviceLibrary, track).1.analysis_dat().unwrap().with_extension("EXT");
        let mut spent = MAX_BROWSER_EXT_VIEW_BYTES;
        assert_ne!(device_cues(mount, track, Format::DeviceLibrary, &HashMap::new(), &mut spent), [] as [rbl_index::Cue; 0]);
        let size = MAX_BROWSER_EXT_VIEW_BYTES - spent;
        assert!(size > 0 && size <= std::fs::metadata(ext).unwrap().len(), "only bytes read are charged");
        let mut remaining = size * 2;
        for _ in 0..2 {
            assert_ne!(device_cues(mount, track, Format::DeviceLibrary, &HashMap::new(), &mut remaining), [] as [rbl_index::Cue; 0]);
        }
        assert_eq!(remaining, 0);
        assert_eq!(device_cues(mount, track, Format::DeviceLibrary, &HashMap::new(), &mut remaining), [] as [rbl_index::Cue; 0]);
    }

    #[test]
    fn browser_open_many_tracks_records_fixture_latency() {
        let (src, stick) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let mut seed = rbl_export::SourceTrack::default();
        analysed_on_the_stick(0, &mut seed);
        let tracks: Vec<_> = (0..600_u64)
            .map(|id| {
                let path = src.path().join(format!("t{id}.mp3"));
                std::fs::write(&path, [0_u8; 512]).unwrap();
                rbl_export::SourceTrack {
                    id: id + 1,
                    source_path: path,
                    title: format!("Track {id}"),
                    analysis: seed.analysis.clone(),
                    cues: seed.cues.clone(),
                    ..Default::default()
                }
            })
            .collect();
        rbl_export::export(stick.path(), &tracks, &[]).unwrap();
        for format in [Format::DeviceLibrary, Format::OneLibrary] {
            let started = std::time::Instant::now();
            let library = device::read(stick.path(), format).unwrap();
            let one_cues = if format == Format::OneLibrary { one_library_cues(stick.path()) } else { HashMap::new() };
            let rows = library.tracks.iter().enumerate().map(|(at, track)| device_row(stick.path(), track, at)).collect();
            let mut view = DeviceView::open(rows, &rbl_index::ViewSpec {
                source: rbl_index::TrackSource::Collection,
                sort: rbl_index::SortColumn::Title,
                descending: false,
                query: String::new(),
                filter: rbl_index::TrackFilter::default(),
            }, rbl_index::SearchField::All);
            let mut remaining = MAX_BROWSER_EXT_VIEW_BYTES;
            for row in &mut view.rows {
                let track = library.track(row.id).unwrap();
                row.cues = device_cues(stick.path(), track, format, &one_cues, &mut remaining).into();
            }
            assert_eq!(view.len(), 600);
            assert!(view.rows.iter().all(|row| !row.cues.is_empty()));
            let elapsed = started.elapsed();
            assert!(elapsed < std::time::Duration::from_secs(10), "{format:?}: 600-track browser fixture took {elapsed:?}");
        }
    }
    mod copied_analysis_tests {
        include!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/copied_device_analysis_tests.rs"));
    }

}
