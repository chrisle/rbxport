//! Wire types.
//!
//! Field names are camelCase to match `src/ipc/types.ts`. Rows are kept flat
//! and small — a page of 64 is roughly 15 KB of JSON, well inside the 64 KB
//! response cap.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RowDto {
    pub id: String,
    pub track_no: u32,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub genre: String,
    pub label: String,
    pub comment: String,
    pub bpm_x100: u32,
    pub key: String,
    pub duration_sec: u32,
    pub rating: u8,
    pub analysed: u8,
    /// Analysis Lock (`djmdContent.Analysed` bit 0x80): rekordbox's lock icon
    /// in the status column. Left out when false, which is nearly every row.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub analysis_locked: bool,
    pub date_added: String,
    pub release_date: String,
    /// Native OS short-date labels for requested columns; raw dates stay intact.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub date_labels: std::collections::BTreeMap<String, String>,
    /// The track's hot cues, for the badges on the row's preview waveform.
    ///
    /// A tuple per cue rather than an object: `["A",46,"#3CEB50",false]` is
    /// 24 bytes against 58 with field names, and rekordbox 7 allows sixteen a
    /// track, so a page of 64 rows stays inside the 64 KB response cap even
    /// when every row is full.
    pub hot_cues: Vec<RowCueDto>,
    /// Saved memory-cue positions in milliseconds, including memory-loop starts.
    pub memory_cues: Vec<u32>,
    /// Each memory cue's own colour, in `memory_cues` order: `djmdCue.Color`
    /// 0 to 7, or 255 for none. Left out when none has a colour, which is
    /// nearly every row, so a page costs nothing it did not before.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub memory_cue_colours: Vec<u8>,
    /// Deterministic tint, drawn when a track has no artwork — a little under
    /// half the reference library.
    pub artwork_hue: u16,
    /// Whether `rbl://localhost/artwork/<id>` will serve anything for this track.
    pub has_artwork: bool,
    /// The file's own name, for the Explorer's File Name column.
    pub file_name: String,
    /// The file is not where the library says: rekordbox's `[!]` in the
    /// Attribute column. Left out when false, which is nearly every row.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub missing: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra: Option<serde_json::Map<String, serde_json::Value>>,
    /// Present only for rows from a selected Devices database.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_source: Option<DeviceTrackSourceDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceTrackSourceDto {
    pub path: String,
    pub format: String,
    pub track_id: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeNodeDto {
    pub id: String,
    pub name: String,
    pub kind: &'static str,
    pub depth: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expanded: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub child_count: Option<u32>,
}

/// Playlist rows and the opaque session of their loaded master.
#[derive(Debug, Serialize)]
pub struct PlaylistTreeSnapshotDto {
    pub nodes: Vec<TreeNodeDto>,
    pub context: Option<String>,
}

/// Library edit history after a reversible edit, undo, or redo.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EditHistoryDto {
    pub generation: u32,
    pub can_undo: bool,
    pub can_redo: bool,
    pub undo_label: Option<String>,
    pub redo_label: Option<String>,
    /// What an edit made with "Write metadata edits to the audio file's
    /// tags" on did with the files (#1238); absent for every other result.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag_write: Option<crate::tag_write::TagWriteReport>,
}

/// Exact row identity from an ordinary playlist creation.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatedPlaylistDto {
    pub id: String,
    pub generation: u32,
}

/// One output the audio could go to.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioDeviceDto {
    /// What to store and what to open by: stable across runs and reboots.
    pub id: String,
    /// What to show.
    pub name: String,
}

/// The outputs, and which of them is in use.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioDevicesDto {
    pub devices: Vec<AudioDeviceDto>,
    /// The system's own choice, so the interface can say which one that is.
    pub default: Option<String>,
    /// What this app has been told to use, or `None` for the system's.
    pub chosen: Option<String>,
}

/// The master limiter, as the interface sets it and reads it back.
///
/// Both directions: what a command is given and what `master_limiter`
/// returns, so a value the engine clamped comes home clamped.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LimiterDto {
    /// Input gain in dB, −24 to +24. Missing in older clients means unity.
    #[serde(default)]
    pub input_gain_db: f32,
    pub enabled: bool,
    /// dBFS, −12 to 0.
    pub ceiling_db: f32,
    /// Milliseconds, 10 to 1000.
    pub release_ms: f32,
}

/// Why the library did not load at startup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum LibraryProblemDto {
    /// No library configured anywhere, and one can be made at `master_db`.
    Missing { master_db: String },
    /// A library is configured at `master_db`, not the default folder, and
    /// is not there — most often a drive that is not connected. rekordbox's
    /// "Cannot find Master Database" question: nothing is made in its place,
    /// and Yes sets the default folder's `default_master_db` instead.
    Unavailable { master_db: String, default_master_db: String },
    /// There is a library, or something in its place, and it would not open.
    Failed { message: String },
}

/// One entry of Database management's drive list.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseDriveDto {
    /// The drive's name: its volume label, as rekordbox shows it.
    pub name: String,
    /// The library's `master.db` on that drive.
    pub master_db: String,
    /// Whether it is the library open now.
    pub current: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LibrarySummaryDto {
    pub track_count: u32,
    pub playlist_count: u32,
    pub read_only: bool,
    pub db_version: Option<i64>,
    /// Milliseconds the library took to open and index; shown in diagnostics.
    pub load_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewHandleDto {
    pub view_id: u32,
    pub len: u32,
    pub gen: u32,
    /// The open playlist's status-bar tally; absent for any other list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub totals: Option<ListTotalsDto>,
}

/// `61 Tracks, 5 hours 2 minutes, 759.7 MB`, as numbers.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListTotalsDto {
    pub tracks: u32,
    pub seconds: u64,
    pub bytes: u64,
}

impl From<rbl_index::ListTotals> for ListTotalsDto {
    fn from(totals: rbl_index::ListTotals) -> Self {
        Self { tracks: totals.tracks, seconds: totals.seconds, bytes: totals.bytes }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum TrackSourceDto {
    #[serde(rename = "collection")]
    Collection,
    #[serde(rename = "playlist")]
    Playlist { id: String },
    #[serde(rename = "playlistFolder")]
    PlaylistFolder { id: String },
    #[serde(rename = "history")]
    History { id: String },
    /// A folder on disk, for the Explorer. Empty for the section heading,
    /// which lists nothing.
    #[serde(rename = "folder")]
    Folder { path: String },
    /// Related Tracks: the tracks that go with `track` under a criterion —
    /// `bpmKey`, `genreRecent` or `artist`. An empty track opens empty.
    #[serde(rename = "related")]
    Related { track: String, criterion: String },
    /// The Tag List.
    #[serde(rename = "tagList")]
    TagList,
    /// A library on a USB stick, as the Devices tree opens it: one of its
    /// playlists, or every track for playlist `"0"`. `format` is
    /// `deviceLibrary` or `oneLibrary`.
    #[serde(rename = "device")]
    Device { path: String, format: String, playlist: String },
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewSpecDto {
    pub source: TrackSourceDto,
    pub sort: String,
    pub descending: bool,
    pub query: String,
    #[serde(default)]
    pub search_field: rbl_index::SearchField,
    /// The track filter bar's picks. Absent on the wire means no filter, so a
    /// caller that predates the bar keeps working.
    #[serde(default)]
    pub filter: TrackFilterDto,
}

/// A track whose audio file is no longer where the library says.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MissingTrackDto {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    /// Where the library still expects it.
    pub path: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MissingTracksDto {
    /// Identifies this scan and its library, including pages not yet displayed.
    pub snapshot: String,
    /// Every missing track, not just the ones in this page.
    pub total: u32,
    pub tracks: Vec<MissingTrackDto>,
}

/// A track Auto Analysis would analyse.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnanalysedTrackDto {
    pub id: String,
    pub title: String,
}

/// One page of [`UnanalysedTrackDto`]s.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnanalysedTracksDto {
    pub tracks: Vec<UnanalysedTrackDto>,
    /// The row the next page starts from; `None` once the library is done.
    pub next: Option<u32>,
}

/// One copy in a group of duplicates.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateTrackDto {
    pub id: String,
    pub path: String,
    pub duration_sec: u32,
    /// Whether the file is where the library says.
    pub present: bool,
}

/// Tracks that share a title and artist.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateGroupDto {
    pub title: String,
    pub artist: String,
    pub tracks: Vec<DuplicateTrackDto>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicatesDto {
    /// Every group, not just the ones listed.
    pub groups: u32,
    /// Copies beyond the first, over every group.
    pub extra: u32,
    pub shown: Vec<DuplicateGroupDto>,
}

/// One cue point, as the interface needs it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CueDto {
    pub comment: String,
    /// `djmdCue.ID`, which `move_cue` and `delete_cue` take. Empty for a cue
    /// whose id is not a number under 2^32 — none in the reference library —
    /// which the interface shows but cannot edit.
    pub id: String,
    pub position_ms: u32,
    /// Where a loop ends, or 0 for a plain cue.
    pub out_ms: u32,
    /// `A` to `P` for a hot cue, empty for a memory cue.
    pub letter: String,
    /// A MEMORY panel row: a memory cue or loop, `Kind` 0 or 4.
    pub memory: bool,
    /// The memory loop set as the Active Loop, `Kind` 4: rekordbox draws its
    /// row's loop icon red rather than orange.
    pub active_loop: bool,
    /// What rekordbox paints for the cue's `ColorTableIndex`, as `#RRGGBB`,
    /// or `None` when no colour is selected (or an index is invalid).
    pub colour: Option<String>,
}

/// A hot cue on a track-list row: letter, position in ms, drawn colour, and
/// whether it is a hot loop (an uncoloured one draws rekordbox's loop
/// default rather than its slot's).
///
/// Serialised as a JSON array, not an object — see [`RowDto::hot_cues`].
#[derive(Debug, Clone, Serialize)]
pub struct RowCueDto(pub char, pub u32, pub Option<String>, pub bool);

/// `#RRGGBB` for a cue's `ColorTableIndex`, where it has been measured.
///
/// Index 0 is a cue with no colour (a NULL column reads as 0), not the black
/// sentinel at 0 in rekordbox's palette table: it gets `None`, so the pad and
/// badge fall back to the default hot-cue green.
pub fn cue_colour_css(index: u8) -> Option<String> {
    if index == 0 {
        return None;
    }
    rbl_anlz::cue_colour_drawn(index)
        .map(|[r, g, b]| format!("#{r:02X}{g:02X}{b:02X}"))
}

/// What an import batch did.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportReportDto {
    pub imported: u32,
    /// One line per file that was not imported, saying why.
    pub skipped: Vec<String>,
    /// The tracks that landed, so they can be queued for analysis.
    pub tracks: Vec<ImportedTrackDto>,
    /// Files that were already in the library, with their existing track ids.
    /// Not counted as imported or skipped.
    pub existing: Vec<ImportedTrackDto>,
}

/// What dropping one folder onto the playlist tree did.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderPlaylistDto {
    /// The folder's name, which is the playlist's unless `renamed` says so.
    pub name: String,
    /// The name the playlist was given instead, when it was imported as a
    /// copy beside a same-named list (`"<name> (1)"`).
    pub renamed: Option<String>,
    /// What replacing a same-named list removed, when it was replaced.
    pub replaced: Option<ReplacedListDto>,
    /// The playlist made, or `None` when nothing was written.
    pub playlist: Option<String>,
    /// A same-named sibling the user must agree to replace; nothing was
    /// written. Call again with `replace` set to this id to replace it.
    pub conflict: Option<String>,
    /// False when the path was not a folder: rekordbox ignores loose files
    /// dropped onto the Playlists root or a folder.
    pub folder: bool,
    pub imported: u32,
    pub skipped: Vec<String>,
    /// The tracks that landed, so they can be queued for analysis.
    pub tracks: Vec<ImportedTrackDto>,
    /// How many of the folder's files the library already held.
    pub existing: u32,
    /// The drop's insert index under the target, to pass to the next folder
    /// of the same drop; `None` until one was worked out.
    pub at: Option<u32>,
}

/// What replacing a same-named list removed: the lists (it and everything
/// inside it) and the track entries in them. The tracks stay in the
/// collection.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplacedListDto {
    pub lists: u32,
    pub tracks: u32,
}

/// One track an import added.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportedTrackDto {
    pub id: String,
    /// The file's name, for the analysis queue's readout.
    pub title: String,
}

/// A volume an export could be written to.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
#[allow(clippy::struct_excessive_bools, reason = "independent device capabilities and status flags cross IPC")]
pub struct DeviceDto {
    pub name: String,
    /// Where it is mounted; this is what an export is written to.
    pub path: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub file_system: String,
    pub removable: bool,
    /// Names the medium across a rename; `rbl_devices::volume_id`.
    pub volume_id: String,
    /// What is already on it, absent when it holds no export.
    pub export: Option<DeviceExportDto>,
    /// An export is writing to it, so what it holds could not be read.
    pub busy: bool,
    /// The operating system refuses this app the drive's contents (on macOS,
    /// the Removable Volumes permission), so it only looks empty (#803).
    pub access_denied: bool,
    /// Reading the drive failed for a reason other than a refusal, so whether
    /// it holds an export is unknown rather than "none".
    pub unreadable: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceExportDto {
    pub tracks: u32,
    pub playlists: u32,
    /// True when we wrote it, which is what makes the next export a sync.
    pub ours: bool,
    /// When our own export last ran; empty when this is not one of ours.
    pub written: String,
}

/// What an export wrote.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportReportDto {
    pub up_to_date: bool,
    pub kept_existing: u32,
    pub converted: u32,
    pub warnings: Vec<rbl_export::ExportWarning>,
    pub tracks: u32,
    pub playlists: u32,
    pub bytes_copied: u64,
    pub analysis_files: u32,
    /// Tracks already on the stick, unchanged, that did not need copying again.
    pub reused: u32,
    /// Tracks taken off the stick because the playlist no longer holds them.
    pub removed: u32,
    /// Tracks the stick did not hold before.
    pub tracks_added: u32,
    /// Tracks already on the stick that were written again because they changed.
    pub tracks_updated: u32,
    pub playlists_added: u32,
    pub playlists_removed: u32,
    /// Tracks left out because their audio was missing or unreadable.
    pub skipped: Vec<String>,
    /// Tracks left out because they could not be read, converted or copied,
    /// as "title: reason". The sync carried on without them.
    pub failed: Vec<String>,
    /// Whether the export read back correctly with the independent parser.
    pub verified: bool,
}

/// What one destination got out of a sync: its report, or why it got none.
///
/// What a sync would use and give back on one stick, before it is run.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncEstimateDto {
    pub net_additional_bytes: i64,
    pub peak_bytes: u64,
    pub database_bytes: u64,
    pub asset_bytes: u64,
    pub projected_free_bytes: Option<u64>,
    pub enough_space: Option<bool>,
    pub unknown_size: bool,
    pub kept_existing: u32,
    pub error: Option<String>,
    pub path: String,
    /// Bytes of tracks that would be copied: new, or changed since written.
    pub copy_bytes: u64,
    /// Bytes of tracks the stick already holds and the sync leaves alone.
    pub reuse_bytes: u64,
    /// Bytes of audio the sync would remove from the stick.
    pub free_bytes: u64,
    pub tracks_new: usize,
    pub tracks_changed: usize,
    pub tracks_kept: usize,
    pub tracks_removed: usize,
    pub tracks_missing: usize,
    /// Some copied tracks would be converted, so their size is a guess.
    pub approximate: bool,
}

/// A stick that fails must not stop the others, so the outcome is per stick
/// rather than one error for the run.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncDeviceReportDto {
    /// The mount point it was written to.
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report: Option<ExportReportDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub ejected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eject_error: Option<String>,
}

/// A selected track whose source audio cannot be read before USB export.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MissingExportFileDto {
    pub id: String,
    pub title: String,
    pub path: String,
    pub playlists: Vec<MissingExportPlaylistDto>,
}

/// A containing playlist in this export selection, with its folder breadcrumb.
#[derive(Debug, Clone, Serialize)]
pub struct MissingExportPlaylistDto {
    pub id: String,
    pub path: String,
}

/// One playlist a stick was last synced with.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncPlaylistDto {
    /// `djmdPlaylist.ID` in decimal: the tree's node id, so the window can
    /// tick the same rows again.
    pub library_id: String,
    pub name: String,
}

/// What a stick was last synced with, and what it holds now.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceSyncStateDto {
    /// The playlists our last export was asked for; empty when the stick
    /// is not ours.
    pub selected: Vec<SyncPlaylistDto>,
    /// The playlist names in its `export.pdb`, folders left out; empty
    /// when it holds no export.
    pub on_device: Vec<String>,
    pub libraries: Vec<DeviceLibraryTreeDto>,
    pub catalog_state: rbl_export::catalogs::CatalogState,
    pub catalog_differences: Vec<rbl_export::catalogs::CatalogDifference>,
    /// The stick's sync record asks to be synced again when it is plugged
    /// in, and the record is this library's.
    pub automatic: bool,
}

/// One step of a sync, as the `sync:progress` event carries it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncProgressDto {
    pub path: String,
    /// `writing`, then `done` or `failed`.
    pub state: &'static str,
}

/// What importing a rekordbox XML document did.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct XmlImportReportDto {
    pub imported: u32,
    pub existing: u32,
    pub skipped: Vec<String>,
    pub playlists: u32,
    pub cues: u32,
    /// The tracks that landed, so they can be queued for analysis.
    pub tracks: Vec<ImportedTrackDto>,
    /// Folders and playlists already in the library under the same parent
    /// with the same name, which the import would replace. When not empty,
    /// nothing was imported: ask, as rekordbox does, then import again with
    /// `replace`.
    pub same_named: Vec<String>,
}

/// An iTunes / Music library read for the Sync Manager's iTunes column: where
/// it came from, and its playlist tree to tick from. Nothing is imported yet.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ItunesLibraryDto {
    /// The `Library.xml` the tree was read from, or `music-app:library#<n>`
    /// when it came from the Music app through the iTunesLibrary framework,
    /// naming the library the backend kept from that read — to pass back with
    /// the chosen playlists.
    pub path: String,
    /// Folders and playlists only, flattened with a 1-based depth, ids
    /// `itunes:<index>` so the chosen ones can be named for a selective import.
    pub tree: Vec<TreeNodeDto>,
}

/// One explicit library backup, for Preferences › Backups.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupDto {
    pub created_at: u64,
    pub includes_analysis: bool,
    pub includes_artwork: bool,
    pub path: String,
    /// The file's name, which carries when it was taken.
    pub name: String,
    pub bytes: u64,
}

/// Per-device progress, including verified completion or failure.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportProgressDto {
    pub bytes_per_second: u64,
    pub job_id: String,
    pub sequence: u64,
    pub unit: &'static str,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub tracks_done: u32,
    pub tracks_total: u32,
    pub reused: u32,
    pub copied: u32,
    pub converted: u32,
    pub elapsed_ms: u64,
    pub can_cancel: bool,
    pub up_to_date: bool,
    pub path: String,
    pub warnings_count: u32,
    pub state: &'static str,
    pub done: u32,
    pub total: u32,
    pub title: String,
}

/// One phrase of the song structure, as the phrase strip needs it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PhraseDto {
    /// The beat the phrase starts on, 1-based.
    pub beat: u32,
    /// What rekordbox draws: `INTRO 2`, `UP 3`, `VERSE 1`, and so on. Empty
    /// for a phrase kind no mood defines.
    pub label: String,
    /// The raw kind byte, which only means anything alongside the mood.
    pub kind: u16,
    /// Where that beat falls, from the `PQTZ` grid. `None` when the grid does
    /// not reach the phrase — a phrase strip can still be drawn by beat.
    pub time_ms: Option<u32>,
}

/// The track filter bar's BPM column: picked whole BPMs (empty is `All`),
/// the `MASTER PLAYER ± n%` pick, and the master player's BPM if a deck is
/// loaded.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BpmFilterDto {
    #[serde(default)]
    pub values: Vec<u32>,
    #[serde(default)]
    pub tolerance_pct: u8,
    #[serde(default)]
    pub master_bpm_x100: Option<u32>,
}

/// One entry per column of the track filter bar; `None` is an unticked column.
///
/// Keys travel as names — what the bar shows — and are resolved to ids
/// against the library on the way in. Colours travel as `ColorID`s, 1 to 8,
/// since the library can rename them.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackFilterDto {
    #[serde(default)]
    pub bpm: Option<BpmFilterDto>,
    #[serde(default)]
    pub keys: Option<Vec<String>>,
    #[serde(default)]
    pub ratings: Option<Vec<u8>>,
    #[serde(default)]
    pub colors: Option<Vec<u8>>,
    /// One entry per ticked My Tag column with tags picked.
    #[serde(default)]
    pub tags: Vec<TagPickDto>,
}

/// A My Tag column's picks: the category by its position in the list the bar
/// was drawn from, the tags by name, and the column's AND / OR switch.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TagPickDto {
    pub category: usize,
    #[serde(default)]
    pub any: bool,
    #[serde(default)]
    pub tags: Vec<String>,
}

/// A value the filter bar can offer, and how many tracks of the list carry it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CountedDto<T> {
    pub value: T,
    pub count: u32,
}

/// A My Tag category and the tags under it, by name.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TagCategoryDto {
    pub name: String,
    pub tags: Vec<String>,
}

/// What the filter bar's lists hold for a source and query.
///
/// A few kilobytes: the reference library has 133 whole BPMs, 28 keys and 99
/// tags. The BPM list is capped in `rbl-index` so it cannot reach the cap.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FilterValuesDto {
    pub bpms: Vec<CountedDto<u32>>,
    pub keys: Vec<CountedDto<String>>,
    pub tags: Vec<TagCategoryDto>,
}

/// One of the folders the Explorer starts from.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExplorerRootDto {
    /// What to show: `Music`, the user's name, `Macintosh HD`, a stick's name.
    pub name: String,
    pub path: String,
}

/// The folders directly under one folder.
///
/// Names only: the caller has the parent's path, and a thousand paths of a
/// hundred bytes each would be past the response cap where a thousand names
/// are not.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExplorerChildrenDto {
    /// The first of them by name, up to the cap.
    pub names: Vec<String>,
    /// How many there were: more than `names` holds when the cap cut it.
    pub total: u32,
}

/// An intelligent playlist's rule as the editor shows it: one group of
/// conditions, all of them or any of them. rekordbox's own editor is flat
/// too; a rule with groups inside it (which the reader keeps) is not
/// offered for editing.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmartRuleDto {
    /// `all` or `any`.
    pub logic: String,
    pub conditions: Vec<SmartConditionDto>,
}

/// One line of a rule, in rekordbox's own vocabulary: the property's
/// internal name (`artist`, `name` for the title, `stockDate` for the date
/// added…) and the operator's number (1 equal … 11 ends with).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmartConditionDto {
    pub property: String,
    pub operator: String,
    pub left: String,
    pub right: String,
    /// `day`, `week`, `month` or `year` for "in the last"; empty otherwise.
    pub unit: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceLibraryTreeDto {
    pub name: String,
    pub nodes: Vec<DevicePlaylistNodeDto>,
}
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicePlaylistNodeDto {
    pub id: String,
    pub parent_id: String,
    pub name: String,
    pub folder: bool,
}
