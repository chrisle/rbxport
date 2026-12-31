//! Writes a rekordbox USB export.
//!
//! An export is a directory tree a CDJ can browse:
//!
//! ```text
//!   Contents/<Artist>/<Album>/<file>       the audio
//!   PIONEER/USBANLZ/<P###>/<8-hex>/…       the analysis
//!   PIONEER/rekordbox/export.pdb           the database
//! ```
//!
//! Nothing here touches the user's library: it reads from an already-loaded
//! index and writes only under the destination directory.

pub mod cbm;
mod r1;
pub mod device_import;
pub mod device_library;
pub mod estimate;
pub mod ext_pdb;
pub mod flac_seek;
pub mod manifest;
pub mod incremental;
pub mod cache;
pub mod plan;
pub mod sync_record;
pub mod catalogs;
pub mod snapshot;
pub mod history_witness;
mod playlist_order;
mod fat_limit;
mod prepared_audio;
mod legacy_menus;
mod legacy_recovery;
mod recovery_dry_run;
mod loose_preview;
pub use legacy_menus::{DeviceMenus, read_owned as read_device_menus};
mod reconcile;
mod rating_sync;
mod analysis_cues;
mod verification;
mod sync_core_write;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub use manifest::{track_key, Manifest, ManifestPlaylist, ManifestTrack};
pub use sync_record::{SyncNode, SyncRecord, SyncSource};

use rbl_pdb::build::FileBuilder;
use rbl_pdb::rows::{
    artwork_row,
    album_row, artist_row, color_row, key_row, playlist_entry_row, playlist_row,
    simple_named_row, track_row, TrackInput,
};

#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    #[error("Export stopped.")]
    Cancelled,
    #[error("the destination is not a directory: {0}")]
    NotADirectory(PathBuf),
    #[error("the device went away during the export")]
    DeviceGone,
    #[error("USB sync conflict: {0}")]
    Conflict(String),
    #[error("USB sync conflict: {0}")]
    Publication(#[from] PublicationError),
    #[error("nothing to export")]
    Empty,
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("Could not prepare audio for export: {0}")]
    AudioSourceIo(#[source] std::io::Error),
    /// [`Self::AudioSourceIo`] for a failure known to belong to one selected
    /// track: the sync stops, and says which track and file and why (#774,
    /// #834). Nothing on the stick was touched when the size check raises it.
    #[error("Could not prepare audio for export: '{title}' ({path}): {source}")]
    TrackSourceIo { title: String, path: String, source: std::io::Error },
    #[error(transparent)]
    AudioProbe(rbl_audio::AudioError),
    #[error("could not write exportLibrary.db: {0}")]
    OneLibrary(String),
    /// Reading a device's `exportLibrary.db` failed. Nothing was written.
    #[error("could not read exportLibrary.db: {0}")]
    OneLibraryRead(String),
}

/// `text` with each control character (a NUL, a line break) replaced, so a
/// file or track name cannot break the one-line message that names it.
fn printable(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { '\u{FFFD}' } else { c }).collect()
}

fn audio_probe_error(error: rbl_audio::AudioError) -> ExportError {
    match error {
        rbl_audio::AudioError::Io(error) => ExportError::Io(error),
        error => ExportError::AudioProbe(error),
    }
}

/// A save failure together with the outcome of restoring the old library.
#[derive(Debug, thiserror::Error)]
pub enum PublicationError {
    #[error("Publication failed: {cause}; recovery required: {rollback}")]
    CommitRecoveryRequired {
        #[source]
        cause: std::io::Error,
        rollback: std::io::Error,
    },
    #[error("{cause}; recovery required: {rollback}")]
    VerificationRecoveryRequired {
        #[source]
        cause: Box<ExportError>,
        rollback: std::io::Error,
    },
    #[error("{0}; the previous library was restored")]
    PreviousLibraryRestored(#[source] Box<ExportError>),
}

// Keep actual filesystem failures typed until the app classifies them. SQL,
// key and schema errors retain their own category rather than matching text.
impl From<rbl_onelibrary::Error> for ExportError {
    fn from(error: rbl_onelibrary::Error) -> Self {
        match error {
            rbl_onelibrary::Error::Io(error) => Self::Io(context("could not write exportLibrary.db".into())(error)),
            error => Self::OneLibrary(error.to_string()),
        }
    }
}

impl ExportError {
    /// A source file of `track` that could not be read, with the track and the
    /// file named. The operating system's error alone never says which.
    pub(crate) fn unreadable_source(track: &SourceTrack, error: std::io::Error) -> Self {
        Self::TrackSourceIo { title: printable(&track.title), path: printable(&track.source_path.display().to_string()), source: error }
    }

    /// `'title' (path)`, as an error names a track: one line, whatever the
    /// library holds in either.
    pub(crate) fn track_label(track: &SourceTrack) -> String {
        format!("'{}' ({})", printable(&track.title), printable(&track.source_path.display().to_string()))
    }

    /// `error` with `track` named when it is a source read failure that does
    /// not yet say which track; any other error is unchanged.
    pub(crate) fn naming_source(error: Self, track: &SourceTrack) -> Self {
        match error {
            Self::AudioSourceIo(io) => Self::unreadable_source(track, io),
            error => error,
        }
    }

    /// The operating system's error behind a failed read of a source file,
    /// whether or not the track is named.
    pub fn source_io(&self) -> Option<&std::io::Error> {
        match self {
            Self::AudioSourceIo(error) | Self::TrackSourceIo { source: error, .. } => Some(error),
            _ => None,
        }
    }

    /// Map a failure while reading a device's `exportLibrary.db`. Nothing was
    /// written, so the message must not say so; an I/O failure stays typed.
    pub(crate) fn one_library_read(error: rbl_onelibrary::Error) -> Self {
        match error {
            rbl_onelibrary::Error::Io(error) => Self::Io(context("could not read exportLibrary.db".into())(error)),
            error => Self::OneLibraryRead(error.to_string()),
        }
    }
}

pub type Result<T> = std::result::Result<T, ExportError>;

/// Which rekordbox library root a fresh volume should use.
///
/// Existing exports always keep their spelling; this preference only decides
/// the root when neither library exists yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportRoot {
    Standard,
    Hidden,
}

impl ExportRoot {
    const fn name(self) -> &'static str {
        match self {
            Self::Standard => "PIONEER",
            Self::Hidden => ".PIONEER",
        }
    }

    /// Rekordbox uses the hidden root on HFS+ volumes [OBS]. Filesystem names
    /// differ by OS and API, so accept the forms returned by sysinfo, Disk
    /// Utility and common mount tools.
    #[must_use]
    pub fn for_file_system(file_system: &str) -> Option<Self> {
        let normalized: String = file_system
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '+')
            .flat_map(char::to_uppercase)
            .collect();
        matches!(normalized.as_str(), "HFS" | "HFS+" | "HFSPLUS")
            .then_some(Self::Hidden)
            .or_else(|| normalized.starts_with("MACOSEXTENDED").then_some(Self::Hidden))
    }
}

/// `DeviceSQL` page size rekordbox uses.
const PAGE_SIZE: usize = 4096;

/// One track to export.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct SourceTrack {
    pub metadata: rbl_core::ExportMetadata,
    /// None preserves analysis cue lists; Some replaces them with library cues.
    pub cues: Option<Vec<rbl_anlz::cues::ExportCue>>,
    /// Existing device identity, supplied by reconciliation rather than callers.
    pub device: Option<DeviceTrack>,
    /// Original collection IDs used in the exported catalog rows. A zero field
    /// uses its local value. Reconciliation uses `id` and the device receipt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub master_origin: Option<(u32, u32)>,
    /// `djmdContent.ID`, or 0 for a file that is not in the library. This is
    /// how a sync recognises a track it has already written.
    pub id: u64,
    /// Where the audio currently lives.
    pub source_path: PathBuf,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub genre: String,
    pub label: String,
    pub key: String,
    pub comment: String,
    pub date_added: String,
    pub release_date: String,
    pub bpm_x100: u32,
    pub duration_sec: u16,
    pub rating: u8,
    pub color_id: u8,
    pub year: u16,
    pub bitrate: u32,
    pub sample_rate: u32,
    /// `djmdContent.FileSize`, what rekordbox writes into the stick's
    /// database whether or not the file on disk still measures that; 0
    /// means unknown, and the copied file's size is written instead.
    pub file_size: u64,
    /// Analysis to copy alongside, as (extension, bytes).
    pub analysis: Vec<(String, Vec<u8>)>,
    /// Exact stored pathname of the primary DAT, including its spelling.
    /// EXT/2EX sibling extensions are derived from it. Loading is deferred;
    /// selection and estimates do not read the file contents.
    #[serde(default)]
    pub analysis_source: Option<PathBuf>,
    /// Reconciliation kept the device version because its source was unavailable.
    #[serde(default)]
    pub source_unavailable: bool,
    #[serde(skip)]
    pub fallback: Option<Box<SourceTrack>>,
    #[serde(skip)]
    pub prepared_audio: Option<PathBuf>,
    #[serde(skip)]
    pub preparation_error: Option<String>,
    #[serde(skip)]
    pub retained_reason: Option<String>,
    #[serde(skip)]
    pub cache_bypass: bool,
    /// The track's artwork, where the library keeps it; `None` for none.
    pub artwork: Option<PathBuf>,
    /// The library's ids of the My Tags on the track.
    pub my_tags: Vec<u64>,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct DeviceTrack {
    pub id: u32,
    pub master_db_id: u64,
    pub master_content_id: u64,
    pub audio: String,
    pub analysis_dir: String,
    pub preserve: bool,
    /// Carried (`preserve`) only because a device playlist or the play
    /// history still names it, though an earlier export put it there itself.
    /// It stays the export's: once nothing names it, a later sync takes it
    /// off like any track no longer selected.
    pub exported: bool,
}

/// One My Tag of the library, to be listed on the stick: a category
/// (`attribute` 1, `parent` 0) or a tag under one (`attribute` 0).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SourceMyTag {
    pub id: u64,
    pub seq: u32,
    pub name: String,
    pub attribute: u8,
    pub parent: u64,
}

/// A playlist to include.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct SourcePlaylist {
    pub device_id: u32,
    pub device_only: bool,
    /// `djmdPlaylist.ID`, or 0 for a playlist that is not in the library.
    /// Recorded on the stick so the next sync can start from the same
    /// selection.
    pub id: u64,
    /// `djmdHistory.ID` of the History session this playlist was written
    /// from, or 0 when it is not one. A session has no library playlist id
    /// (`id` is 0), and its name is neither unique nor stable, so this is
    /// what finds the same session again on the stick (#513).
    pub history_id: u64,
    pub name: String,
    /// Master-library parent folder id; 0 for the root.
    pub parent_id: u64,
    pub folder: bool,
    /// Indices into the track slice.
    pub track_indices: Vec<usize>,
    /// When the library playlist's entries last changed, in milliseconds
    /// since the epoch (`rbl_db::export_info::playlist_entries_changed`):
    /// the value rekordbox's sync record keeps as its `Timestamp`. On a
    /// stick rekordbox synced, it tells whether the library's playlist
    /// changed since (#471). `None` when not known.
    pub entries_changed_ms: Option<u64>,
}

/// Where an export has got to, reported after each track.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExportProgress {
    /// For a per-file event (bytes or milliseconds), the tracks before this
    /// one and the tracks in the stage, so the stage's overall progress can
    /// be drawn rather than only this file's. Zero when not known.
    pub tracks_done: usize,
    pub tracks_total: usize,
    pub unit: &'static str,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub reused: usize,
    pub copied: usize,
    pub converted: usize,
    /// `checking`, `copying`, `database`, `verifying`, or `publishing`.
    pub stage: &'static str,
    /// Tracks dealt with so far, copied, reused or skipped.
    pub done: usize,
    pub total: usize,
    /// The track just dealt with.
    pub title: String,
}

#[derive(Debug, Clone, Default)]
pub struct ExportReport {
    pub verified: bool,
    pub up_to_date: bool,
    pub kept_existing: usize,
    pub converted: usize,
    pub warnings: Vec<ExportWarning>,
    pub elapsed_ms: u64,
    pub metrics: incremental::Metrics,
    pub tracks: usize,
    pub playlists: usize,
    pub bytes_copied: u64,
    pub analysis_files: usize,
    /// Artwork files written this run; four per image, as rekordbox writes.
    pub artwork_files: usize,
    pub pdb_bytes: usize,
    /// Tracks skipped because their audio was missing or unreadable.
    pub skipped: Vec<String>,
    /// Tracks left out because their audio could not be read, converted or
    /// copied, as "title: reason". The rest of the export carries on without
    /// them.
    pub failed: Vec<String>,
    /// Tracks whose audio was already on the stick, unchanged, and left alone.
    pub reused: usize,
    /// What not copying them saved.
    pub bytes_reused: u64,
    /// Of `reused`, tracks whose library file already lives on the stick
    /// itself: the databases point at it where it is and nothing is copied,
    /// as rekordbox does.
    pub in_place: usize,
    /// Tracks taken off the stick because the selection no longer holds them.
    pub removed: usize,
    /// Tracks the stick did not hold before this export.
    pub tracks_added: usize,
    /// Tracks the stick already held whose audio was written again because
    /// it changed.
    pub tracks_updated: usize,
    /// Playlists newly present in this generation (folders excluded).
    pub playlists_added: usize,
    /// Playlists removed from this generation (folders excluded).
    pub playlists_removed: usize,
    /// Whether `exportLibrary.db` was written.
    pub one_library: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportWarning {
    pub track_id: u64,
    pub title: String,
    pub reason: String,
    pub detail: Option<String>,
}

/// The eight colour labels rekordbox writes to every export.
const COLORS: [&str; 8] =
    ["Pink", "Red", "Orange", "Yellow", "Green", "Aqua", "Blue", "Purple"];

/// The longest directory name rekordbox writes under `Contents/`: an artist
/// or album longer than this is cut, not the file name [OBS 7.2.11, four
/// albums cut at exactly 48 on the reference export].
const DIR_NAME_MAX: usize = 48;
const FILE_NAME_MAX: usize = 120;

/// A directory component under `Contents/`: FAT-safe and cut to rekordbox's
/// length, trailing spaces and dots dropped after the cut too.
fn dir_name(name: &str) -> String {
    let safe = fat_safe(name);
    if safe.chars().count() <= DIR_NAME_MAX {
        return safe;
    }
    let cut: String = safe.chars().take(DIR_NAME_MAX).collect();
    // The cut can turn a longer, ordinary name into a reserved basename.
    fat_safe(&cut)
}

/// Makes a name safe for FAT32, which is what a DJ stick is formatted as.
fn fat_safe(name: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let mut out: String = name
        .nfc()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if (c as u32) < 0x20 => '_',
            c => c,
        })
        .collect();
    // Trailing dots and spaces are not addressable on FAT.
    while out.ends_with('.') || out.ends_with(' ') {
        out.pop();
    }
    if out.is_empty() {
        out.push_str("Unknown");
    }
    // Windows reserves these names for legacy devices (case-insensitively,
    // up to the first dot) and `CreateFile`/`CreateDirectory` refuse them
    // with `ERROR_INVALID_NAME` even written as e.g. `Con.mp3` (#844), so an
    // artist, album or track named exactly one of these would fail every
    // sync. Prefixing keeps the sync going with a name close to the original.
    if is_reserved_device_name(out.split('.').next().unwrap_or(&out)) {
        out.insert(0, '_');
    }
    out
}

fn is_reserved_device_name(stem: &str) -> bool {
    // Win32 skips spaces between a device name and its extension, so
    // `CON .mp3` is the console too (#1225).
    matches!(
        stem.trim_end_matches(' ').to_ascii_uppercase().as_str(),
        "CON" | "PRN" | "AUX" | "NUL"
            // Win32 also recognizes these console devices (CreateFileW,
            // Consoles; RtlIsDosDeviceName_U). Apply the same portable
            // basename/extension rule as for the other reserved devices.
            | "CONIN$" | "CONOUT$"
            | "COM0" | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9"
            | "LPT0" | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9"
            // Win32 also treats the Latin-1 superscript digits as device
            // numbers, including when the basename has an extension.
            | "COM¹" | "COM²" | "COM³" | "LPT¹" | "LPT²" | "LPT³"
    )
}

/// A rekordbox-style audio filename: FAT-safe and short enough for the player,
/// while retaining the extension that identifies the audio format [OBS: the
/// RBX-21 reporter's rekordbox export shortened the stem and kept `.aiff`].
/// macOS can expose decomposed Unicode names, so `fat_safe` normalizes before
/// the byte limit is applied and staged and published paths stay identical.
fn fat_file_name(name: &str) -> String {
    let safe = fat_safe(name);
    if safe.len() <= FILE_NAME_MAX {
        return safe;
    }
    let (stem, suffix) = safe
        .rsplit_once('.')
        .filter(|(stem, extension)| !stem.is_empty() && !extension.is_empty() && extension.len() < FILE_NAME_MAX)
        .map_or((safe.as_str(), String::new()), |(stem, extension)| (stem, format!(".{extension}")));
    let mut end = stem.len().min(FILE_NAME_MAX.saturating_sub(suffix.len()));
    while !stem.is_char_boundary(end) { end -= 1; }
    let mut shortened = stem[..end].trim_end_matches(['.', ' ']).to_owned();
    if shortened.is_empty() { shortened.push_str("Unknown"); }
    shortened.push_str(&suffix);
    if is_reserved_device_name(shortened.split('.').next().unwrap_or(&shortened)) {
        // Budget the escape prefix before cutting, rather than adding a byte
        // beyond the limit. The leading underscore makes this a single retry.
        return fat_file_name(&format!("_{safe}"));
    }
    shortened
}

/// The lookup tables an export builds as it walks the tracks.
struct Interns<'a> {
    artists: &'a mut Intern,
    albums: &'a mut Intern,
    genres: &'a mut Intern,
    labels: &'a mut Intern,
    keys: &'a mut Intern,
}

/// Interns names into ids starting at 1, preserving first-seen order. A
/// name can [`keep`](Intern::keep) an id it had before; new names then take
/// the lowest free ids, so a slot a removed name left is used again.
#[derive(Default)]
struct Intern {
    ids: BTreeMap<String, u32>,
    names: BTreeMap<u32, String>,
    /// Every id up to here is taken: ids are only ever added, so the search
    /// for a free one never has to look back.
    taken_through: u32,
}

impl Intern {
    fn id(&mut self, name: &str) -> u32 {
        if name.is_empty() {
            return 0;
        }
        if let Some(&id) = self.ids.get(name) {
            return id;
        }
        let mut id = self.taken_through + 1;
        while self.names.contains_key(&id) {
            id += 1;
        }
        self.taken_through = id;
        self.ids.insert(name.to_owned(), id);
        self.names.insert(id, name.to_owned());
        id
    }

    /// Gives `name` the id `id`, unless either is already taken or empty.
    fn keep(&mut self, name: &str, id: u32) {
        if name.is_empty() || id == 0 || self.ids.contains_key(name) || self.names.contains_key(&id) {
            return;
        }
        self.ids.insert(name.to_owned(), id);
        self.names.insert(id, name.to_owned());
    }

    /// Every id and its name, in id order.
    fn entries(&self) -> impl Iterator<Item = (u32, &str)> {
        self.names.iter().map(|(id, name)| (*id, name.as_str()))
    }
}

/// Where one track's files land on the stick.
///
/// Derived from the track and its export id alone, so the same track lands in
/// the same place on every sync and a second export can tell "already there"
/// from "moved".
#[derive(Clone)]
struct Layout {
    /// Relative to the stick root, with the leading slash a pdb row carries.
    audio: String,
    /// The analysis directory, relative to the stick root.
    anlz_dir: String,
    /// The analysis files' name in that directory, without extension.
    anlz_name: String,
    file_name: String,
}

/// The analysis name every track this export places gets.
const ANLZ_NAME: &str = "ANLZ0000";

/// Whether `name` is an analysis name a stick's track can have: rekordbox
/// puts a second track whose path hashes to a directory already in use in
/// `ANLZ0001`, and so on, and a player tries `ANLZ0000` to `ANLZ0010` in
/// that directory and takes the one whose `PPTH` names the track [OBS
/// static: XDJ-R1 native reader, alphatheta-docs
/// `platform/rekordbox-xdj-r1-native-reader.md`; a rekordbox stick in #616
/// held `ANLZ0001` beside `ANLZ0000` in four directories] (#599).
pub(crate) fn anlz_slot(name: &str) -> bool {
    name.strip_prefix("ANLZ").is_some_and(|n| n.len() == 4 && n.bytes().all(|b| b.is_ascii_digit()))
}

/// One analysis file set on the stick, `ANLZ` name included, compared as
/// the stick's file system compares paths.
fn analysis_slot_key(dir: &str, name: &str) -> String {
    path_key(&format!("{dir}/{name}"))
}

/// CDJ-3000 firmware 3.20, `sub_12f3f28`: UTF-16 path hash and shard.
/// Matches all 61 independently exported rekordbox reference tracks.
fn analysis_directory(audio: &str, root: &str) -> String {
    let hash = audio.encode_utf16().take_while(|c| *c != 0)
        .fold(0_u32, |h, c| h.wrapping_mul(0x34f5_501d).wrapping_add(u32::from(c) * 0x93b6)) % 0x0003_0d43;
    let shard = [0, 2, 6, 7, 9, 13, 16].iter().enumerate()
        .fold(0_u32, |shard, (i, bit)| shard | ((hash >> bit) & 1) << i);
    format!("/{root}/USBANLZ/P{shard:03X}/{hash:08X}")
}

fn layout(track: &SourceTrack, export_id: u32) -> Layout {
    let on_disk = track
        .source_path
        .file_name()
        .map_or_else(|| format!("track-{export_id}.mp3"), |n| n.to_string_lossy().into_owned());
    let file_name = fat_file_name(&on_disk);
    let artist_dir = dir_name(if track.artist.is_empty() { "UnknownArtist" } else { &track.artist });
    let album_dir = dir_name(if track.album.is_empty() { "UnknownAlbum" } else { &track.album });
    Layout {
        audio: format!("/Contents/{artist_dir}/{album_dir}/{file_name}"),
        // The two levels are how rekordbox spreads analysis across the tree
        // rather than putting a quarter of a million files in one directory.
        anlz_dir: format!("/PIONEER/USBANLZ/P{:03}/{export_id:08X}", export_id / 1000),
        anlz_name: ANLZ_NAME.to_owned(),
        file_name,
    }
}

/// Resolve both layouts without creating a second, competing library.
pub fn export_root_name(root: &Path) -> Result<&'static str> {
    export_root_name_with(root, None)
}

/// Resolve an existing library first, then use `preferred` for a blank volume.
pub fn export_root_name_with(root: &Path, preferred: Option<ExportRoot>) -> Result<&'static str> {
    let present = |name: &str| {
        let p = root.join(name);
        p.join("rekordbox/export.pdb").exists()
            || p.join("rekordbox/exportLibrary.db").exists()
            || p.join("rekordbox/exportSyncCore.db").exists()
            || p.join("DEVSETTING.DAT").exists()
    };
    match (present("PIONEER"), present(".PIONEER")) {
        (true, true) => Err(ExportError::Conflict("Both PIONEER and .PIONEER contain libraries. Reconcile them before syncing.".into())),
        (false, true) => Ok(".PIONEER"),
        (true, false) => Ok("PIONEER"),
        (false, false) => Ok(preferred.unwrap_or(ExportRoot::Standard).name()),
    }
}
pub fn export_root(root: &Path) -> PathBuf {
    root.join(export_root_name(root).unwrap_or("PIONEER"))
}

pub(crate) fn checked_under(root: &Path, relative: &str) -> Result<PathBuf> {
    let relative = Path::new(relative.trim_start_matches('/'));
    if relative.as_os_str().is_empty() || relative.components().any(|c| !matches!(c, std::path::Component::Normal(_))) {
        return Err(ExportError::Conflict("Invalid device-relative path".into()));
    }
    let path = root.join(relative);
    if path.exists() && !path.canonicalize()?.starts_with(root.canonicalize()?) {
        return Err(ExportError::Conflict("A device file points outside the USB".into()));
    }
    Ok(path)
}

pub(crate) fn path_key(path: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    path.nfc().collect::<String>().to_lowercase()
}

/// Where a track's audio already sits on the stick, when the library keeps the
/// file there: the stick-relative path the databases can name as it is.
///
/// rekordbox does not copy such a file. `DatabaseMediator::
/// get_device_file_path_candidate` (7.2.19 arm64 @0x1009ba39c) keeps the
/// on-device path when the track's path starts with the device root and
/// `hasSpecialCharInFilePath` (@0x1009baeb8) finds no component a stick cannot
/// carry; `export_track_data` (@0x1009b8ca4) then copies the file onto itself,
/// which `juce::File::copyFileTo` treats as done [OBS static]. A path with
/// such a component is copied under `Contents/` like any other, as there.
fn on_stick(destination: &Path, source: &Path) -> Option<String> {
    use unicode_normalization::UnicodeNormalization;
    let root = destination.canonicalize().ok()?;
    let file = source.canonicalize().ok().filter(|f| f.is_file())?;
    let relative = file.strip_prefix(&root).ok()?;
    let mut parts = Vec::new();
    for component in relative.components() {
        let std::path::Component::Normal(name) = component else { return None };
        let name = name.to_str()?;
        // `fat_safe` changes nothing but the characters a stick cannot carry
        // (and the normal form, which a lookup on the stick ignores).
        if fat_safe(name) != name.nfc().collect::<String>() { return None; }
        parts.push(name);
    }
    // Never adopt our own staging area or the rekordbox folders as music.
    let first = parts.first()?;
    if ["PIONEER", ".PIONEER", PUBLICATION].iter().any(|r| first.eq_ignore_ascii_case(r)) { return None; }
    Some(format!("/{}", parts.join("/")))
}

/// Whether a previous export's entry names the library's own file, where the
/// library keeps it on the stick, rather than a copy the export made. Such a
/// file is never the export's to delete, replace, or rename.
///
/// The `in_place` flag says so for entries this version wrote. An entry from
/// an older version has no flag, yet its library file may sit exactly where
/// the export would have copied it (`Contents/<Artist>/<Album>/<file>`), and
/// that export then copied it onto itself: a library track whose source is the
/// very file its audio path names is the library's too.
fn owns_library_file(destination: &Path, entry: &ManifestTrack) -> bool {
    entry.in_place
        || (entry.library_id != 0 && same_file(Path::new(&entry.source), &under(destination, &entry.audio)))
}

/// Whether a previous export's entry is a device track it only carried, as
/// the stick had it, rather than one it exported (#317). Such a track is the
/// stick's: a later sync keeps carrying it and never deletes its files.
///
/// The `preserved` flag says so for entries this version wrote, `false`
/// included. An older version did not record it: it listed a carried track as
/// if it had exported it, always with no library id and with the stick's own
/// file at its audio path as the source. The path is also compared as
/// written, for a carried track whose audio is already gone.
///
/// Known limit of that inference: an older version wrote exactly the same
/// entry for a track it had exported itself and carried only because a device
/// playlist or history still named it after it was deselected. Nothing left
/// on the stick tells the two apart (the device row's master ids match the
/// library's either way when rekordbox exported from the same collection), so
/// such a track reads as carried and stays on the stick. That errs towards
/// keeping a file rather than deleting another writer's; the record says
/// which it is from then on.
pub(crate) fn carried_entry(destination: &Path, entry: &ManifestTrack) -> bool {
    if let Some(preserved) = entry.preserved { return preserved; }
    if entry.library_id != 0 || entry.audio.is_empty() { return false; }
    let on_stick = under(destination, &entry.audio);
    Path::new(&entry.source) == on_stick || same_file(Path::new(&entry.source), &on_stick)
}

/// The audio paths, by [`path_key`], of every library file a previous export
/// left in place (see [`owns_library_file`]).
fn previous_in_place(destination: &Path, previous: Option<&Manifest>) -> BTreeSet<String> {
    previous.into_iter().flat_map(|m| &m.tracks)
        .filter(|t| owns_library_file(destination, t))
        .map(|t| path_key(&t.audio))
        .collect()
}

/// [`on_stick`] for each track the selection names; `None` for a track that
/// is copied. Only one track can own a file: a second library entry for the
/// same file is copied beside it rather than sharing its analysis.
///
/// A device track kept only because the stick still lists it (its history or
/// a playlist made on the player) stays in place too when it is a library
/// file an earlier export left there: it keeps its path, nothing copies over
/// it, and the record keeps saying the file is not the export's.
fn in_place_paths(destination: &Path, tracks: &[SourceTrack], previous: &BTreeSet<String>) -> Vec<Option<String>> {
    let mut claimed = BTreeSet::new();
    tracks.iter().map(|track| {
        if let Some(device) = track.device.as_ref().filter(|d| d.preserve) {
            return (previous.contains(&path_key(&device.audio))
                && same_file(&track.source_path, &under(destination, &device.audio))
                && claimed.insert(path_key(&device.audio)))
                .then(|| device.audio.clone());
        }
        on_stick(destination, &track.source_path).filter(|path| claimed.insert(path_key(path)))
    }).collect()
}

/// For each selected track, the stick's own copy of it that the sync keeps
/// rather than copies again; `None` for a track that is copied.
///
/// That is a track the stick's database already holds for this library
/// track (reconciliation tied it to the device row by its master ids), whose
/// file is at that row's path with the source's size, and that no earlier
/// export from here recorded: typically a stick rekordbox exported, synced
/// from here for the first time. rekordbox's export looks such a track up by
/// the same ids (`rekordboxDBController::isCollectionSongForDuplicateSongId`)
/// and updates its row in place without copying the audio again
/// (`DatabaseMediator::overwrite_export`, #331). Copying it would need the
/// stick's free space for every track it already holds.
///
/// A sync that names no library (`db_id` 0) adopts nothing: rows whose
/// master DB id is 0 do not say which library they came from.
#[allow(clippy::too_many_arguments, reason = "cold adoption progress and cancellation")]
fn adopted_paths(destination: &Path, tracks: &[SourceTrack], previous: Option<&Manifest>, in_place: &[Option<String>], db_id: u64, progress: &mut dyn FnMut(&ExportProgress), cancelled: &dyn Fn() -> bool) -> Result<Vec<Option<String>>> {
    if db_id == 0 { return Ok(vec![None; tracks.len()]); }
    let recorded: BTreeSet<String> = previous.into_iter().flat_map(|m| &m.tracks).map(ManifestTrack::key).collect();
    let mut claimed: BTreeSet<String> = in_place.iter().flatten().map(|path| path_key(path)).collect();
    tracks.iter().zip(in_place).enumerate().map(|(index, (track, in_place))| -> Result<Option<String>> {
        let candidate = (|| {
        let device = track.device.as_ref().filter(|d| !d.preserve && !d.audio.is_empty())?;
        if in_place.is_some() || recorded.contains(&track_key(track.id, &track.source_path.to_string_lossy())) { return None; }
        let source = std::fs::metadata(&track.source_path).ok()?;
        let copy = std::fs::metadata(under(destination, &device.audio)).ok()?;
        (copy.is_file() && copy.len() == source.len()).then(|| device.audio.clone())
        })();
        match candidate {
            Some(audio) if files_equal_observed(&track.source_path, &under(destination, &audio), &mut |done, total| {
                progress(&ExportProgress { stage: "checking", done: index, total: tracks.len(), unit: "bytes", bytes_done: done, bytes_total: total, title: track.title.clone(), tracks_done: index, tracks_total: tracks.len(), ..Default::default() });
                !cancelled()
            }).map_err(|e| if cancelled() { ExportError::Cancelled } else { e.into() })? && claimed.insert(path_key(&audio)) => Ok(Some(audio)),
            _ => Ok(None),
        }
    }).collect()
}

/// `name` beside `audio` on the stick. A stick path is always `/`-separated:
/// `Path::join` would put a `\` before `name` on a Windows host, which a
/// player on any other system reads as part of the file name (#788).
fn sibling(audio: &str, name: &str) -> String {
    let parent = audio.rsplit_once('/').map_or("/Contents", |(parent, _)| parent);
    format!("{parent}/{name}")
}

fn collision_audio_name(original: &Path, id: u32, serial: u32) -> String {
    let stem = original.file_stem().unwrap_or_default().to_string_lossy();
    let extension = original.extension().map_or(String::new(), |ext| format!(".{}", ext.to_string_lossy()));
    let suffix = if serial == 0 { format!("-{id}") } else { format!("-{id}-{serial}") };
    format!("{stem}{suffix}{extension}")
}

/// The shape the former Windows collision writer produced. Do not interpret
/// arbitrary backslashes (including literal Unix filenames) as separators.
fn historical_audio_spelling(audio: &str) -> Option<String> {
    let (parent, name) = audio.split_once('\\')?;
    let folders: Vec<_> = parent.strip_prefix("/Contents/")?.split('/').collect();
    let safe = |part: &str| part != "." && part != ".." && fat_safe(part) == part;
    if folders.len() != 2 || !folders.iter().all(|part| safe(part)) || !safe(name) {
        return None;
    }
    Some(format!("{parent}/{name}"))
}

fn historical_audio_alias(destination: &Path, audio: &str) -> Option<String> {
    if !cfg!(windows) { return None; }
    let portable = historical_audio_spelling(audio)?;
    let old = checked_under(destination, audio).ok()?;
    let new = checked_under(destination, &portable).ok()?;
    (new.is_file() && same_file(&old, &new)).then_some(portable)
}

fn requested_audio_migration(destination: &Path, tracks: &[SourceTrack], previous: Option<&Manifest>) -> bool {
    if !cfg!(windows) { return false; }
    let Some(previous) = previous else { return false };
    // Well-formed generations need no filesystem work beyond their existing
    // receipts. Only requested, owned entries may force a metadata rebuild.
    let candidates: BTreeMap<_, _> = previous.tracks.iter()
        .filter(|old| !old.in_place && old.preserved != Some(true) && old.conversion.is_empty()
            && historical_audio_spelling(&old.audio).is_some())
        .map(|old| (old.key(), old)).collect();
    if candidates.is_empty() { return false; }
    tracks.iter().filter(|track| !track.device.as_ref().is_some_and(|device| device.preserve))
        .any(|track| candidates.get(&track_key(track.id, &track.source_path.to_string_lossy()))
            .is_some_and(|old| historical_audio_alias(destination, &old.audio).is_some()))
}

// exFAT's upcase table can identify names that Unicode lowercase still
// distinguishes (for example σ and ς). Apply both when reserving new names.
fn audio_reservation_key(path: &str) -> String {
    path_key(path).to_uppercase()
}

fn upcase_conflicts<'a>(paths: impl IntoIterator<Item = &'a str>) -> BTreeSet<String> {
    let mut lower_spelling = BTreeMap::new();
    let mut conflicts = BTreeSet::new();
    for path in paths {
        let lower = path_key(path);
        let upper = lower.to_uppercase();
        if lower_spelling.insert(upper.clone(), lower.clone()).is_some_and(|old| old != lower) {
            conflicts.insert(upper);
        }
    }
    conflicts
}

fn existing_audio_file(destination: &Path, audio: &str) -> Option<PathBuf> {
    let path = checked_under(destination, audio).ok()?;
    path.symlink_metadata().ok()?.is_file().then_some(path)
}

struct AudioWitness {
    lower: String,
    file: PathBuf,
    managed: bool,
}

fn distinct_audio(
    group: &[AudioWitness],
    candidate: &AudioWitness,
) -> Result<bool> {
    let mut distinct = true;
    for prior in group {
        if prior.lower == candidate.lower {
            distinct = false;
            continue;
        }
        if (prior.managed || candidate.managed)
            && rbl_core::durable::same_root(&prior.file, &candidate.file)?
        {
            return Err(ExportError::Conflict(
                "Two exported audio paths point to the same file. The device was left unchanged.".into(),
            ));
        }
    }
    Ok(distinct)
}

fn reject_aliased_managed_audio(destination: &Path, manifest: &Manifest) -> Result<()> {
    let conflicts = upcase_conflicts(manifest.tracks.iter().map(|track| track.audio.as_str()));
    let mut files: BTreeMap<String, Vec<AudioWitness>> = BTreeMap::new();
    for track in &manifest.tracks {
        let lower = path_key(&track.audio);
        let upper = lower.to_uppercase();
        if !conflicts.contains(&upper) { continue; }
        let Some(file) = existing_audio_file(destination, &track.audio) else { continue; };
        let group = files.entry(upper).or_default();
        let candidate = AudioWitness { lower, file, managed: !track.in_place && track.preserved != Some(true) };
        distinct_audio(group, &candidate)?;
        group.push(candidate);
    }
    Ok(())
}

fn layouts(destination: &Path, tracks: &[SourceTrack], ids: &[u32], root: &str, previous: Option<&Manifest>, in_place: &[Option<String>], previous_in_place: &BTreeSet<String>) -> Result<Vec<Layout>> {
    let recorded: BTreeMap<_, _> = previous.into_iter().flat_map(|m| &m.tracks).map(|t| (t.key(), t)).collect();
    // Library files on the stick keep their names, and nothing copied may land
    // on one: not this run's, nor one an earlier run pointed at and left.
    // Nor on a file the stick keeps as it has it: that track's rows, and the
    // analysis whose PPTH names its path, stay as they are, so a selected
    // track laid out on the same path is the one numbered. rekordbox never
    // replaces a file already at a track's device path either:
    // `DatabaseMediator::calc_device_file_path` (7.2.19 arm64 @0x1009b6e0c)
    // tries `<name>-1.<ext>`, `<name>-2.<ext>`, … until one is free
    // (@0x1009b6eb0..0x1009b70cc; see `device_import`) (#599).
    let fixed_paths: Vec<_> = in_place.iter().flatten().map(String::as_str)
        .chain(tracks.iter().filter_map(|t| t.device.as_ref().filter(|d| d.preserve)).map(|d| d.audio.as_str()))
        .collect();
    let mut unverified_keys: BTreeSet<_> = previous_in_place.iter().map(|key| key.to_uppercase()).collect();
    let mut used = unverified_keys.clone();
    used.extend(fixed_paths.iter().map(|path| audio_reservation_key(path)));
    let mut placements: Vec<_> = tracks.iter().zip(ids).zip(in_place).map(|((track, id), in_place)| {
        let mut place = layout(track, *id);
        if let Some(device) = track.device.as_ref().filter(|d| d.preserve) {
            place.audio.clone_from(&device.audio);
            place.file_name = Path::new(&place.audio).file_name().unwrap_or_default().to_string_lossy().into_owned();
            place.anlz_dir = device.analysis_dir.replacen("/PIONEER/", &format!("/{root}/"), 1);
            // In the slot rekordbox gave it, not over the track in `ANLZ0000`.
            if let Some(name) = track.analysis_source.as_deref().and_then(Path::file_stem).and_then(|n| n.to_str()).filter(|n| anlz_slot(n)) {
                name.clone_into(&mut place.anlz_name);
            }
            // Kept where the stick has it, never renamed: renaming the
            // audio alone left its analysis under the old path's directory,
            // which a player no longer finds.
            return (place, true, false);
        } else if let Some(audio) = in_place {
            place.audio.clone_from(audio);
            audio.rsplit('/').next().unwrap_or_default().clone_into(&mut place.file_name);
        }
        place.anlz_dir = place.anlz_dir.replacen("/PIONEER/", &format!("/{root}/"), 1);
        // A file left in place is where the library keeps it: never renamed.
        if in_place.is_some() { return (place, true, false); }
        // Keep a previous collision suffix when another colliding track goes away.
        let previous = recorded.get(&track_key(track.id, &track.source_path.to_string_lossy())).filter(|old|
            old.conversion.is_empty() && Path::new(&old.audio).parent() == Path::new(&place.audio).parent()
                && old.source == track.source_path.to_string_lossy());
        let mut managed = false;
        if let Some(old) = previous {
            managed = !old.in_place && old.preserved != Some(true);
            place.audio = if managed {
                historical_audio_alias(destination, &old.audio).unwrap_or_else(|| old.audio.clone())
            } else { old.audio.clone() };
            place.file_name = Path::new(&old.audio).file_name().map_or_else(|| place.file_name.clone(), |f| f.to_string_lossy().into_owned());
        }
        (place, false, managed)
    }).collect();
    // Give verified existing managed files priority only where the extra
    // upcase comparison finds a collision. Normal layouts need no disk probe.
    let conflicts = upcase_conflicts(
        fixed_paths.iter().copied().chain(placements.iter().map(|(place, _, _)| place.audio.as_str())),
    );
    let mut verified_files: BTreeMap<String, Vec<AudioWitness>> = BTreeMap::new();
    for path in fixed_paths {
        let lower = path_key(path);
        let upper = lower.to_uppercase();
        if !conflicts.contains(&upper) { continue; }
        if let Some(file) = existing_audio_file(destination, path) {
            verified_files.entry(upper).or_default().push(AudioWitness { lower, file, managed: false });
        } else {
            unverified_keys.insert(upper);
        }
    }
    for (place, fixed, managed) in &mut placements {
        if *fixed || !*managed { continue; }
        let lower = path_key(&place.audio);
        let upper = lower.to_uppercase();
        if !conflicts.contains(&upper) { continue; }
        let Some(file) = existing_audio_file(destination, &place.audio) else { continue; };
        let existing = verified_files.entry(upper.clone()).or_default();
        let candidate = AudioWitness { lower, file, managed: true };
        if distinct_audio(existing, &candidate)? && !unverified_keys.contains(&upper) {
            used.insert(upper);
            *fixed = true;
        }
        existing.push(candidate);
    }
    Ok(placements.into_iter().zip(ids).map(|((mut place, fixed, _), id)| {
        if fixed { return place; }
        if !used.insert(audio_reservation_key(&place.audio)) {
            let original = Path::new(&place.audio);
            let mut serial = 0_u32;
            loop {
                let name = collision_audio_name(original, *id, serial);
                let audio = sibling(&place.audio, &name);
                if used.insert(audio_reservation_key(&audio)) { place.audio = audio; place.file_name = name; break; }
                serial += 1;
            }
        }
        place
    }).collect())
}

/// Compare bytes, not merely size/mtime: removable media may have been edited.
fn files_equal(a: &Path, b: &Path) -> std::io::Result<bool> {
    files_equal_observed(a, b, &mut |_, _| true)
}

fn files_equal_observed(a_path: &Path, b_path: &Path, progress: &mut dyn FnMut(u64, u64) -> bool) -> std::io::Result<bool> {
    use std::io::Read;
    let mut a = std::fs::File::open(a_path)?;
    let mut b = match std::fs::File::open(b_path) { Ok(f) => f, Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false), Err(e) => return Err(e) };
    if a.metadata()?.len() != b.metadata()?.len() { return Ok(false); }
    let total = a.metadata()?.len(); let mut done = 0;
    let mut left = vec![0_u8; 65536]; let mut right = vec![0_u8; 65536];
    loop {
        if !progress(done, total) { return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "Export stopped")); }
        let n = a.read(&mut left)?;
        if n == 0 { return Ok(true); }
        b.read_exact(&mut right[..n])?;
        incremental::read_bytes(a_path, n as u64); incremental::read_bytes(b_path, n as u64);
        done += n as u64;
        if left[..n] != right[..n] { return Ok(false); }
    }
}

fn file_hash(path: &Path) -> std::io::Result<u64> {
    file_hash_cancellable(path, &|| false)
}

fn file_hash_cancellable(path: &Path, cancelled: &dyn Fn() -> bool) -> std::io::Result<u64> {
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    let mut buffer = vec![0_u8; 65536];
    loop {
        if cancelled() { return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "Export stopped.")); }
        let n = f.read(&mut buffer)?;
        if n == 0 { break; }
        incremental::read_bytes(path, n as u64);
        for b in &buffer[..n] { h = (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3); }
    }
    Ok(h)
}

fn playlist_ids(playlists: &[SourcePlaylist], previous: Option<&Manifest>) -> Result<Vec<u32>> {
    let mut used: BTreeSet<u32> = previous.into_iter().flat_map(|m| &m.playlists).map(|p| p.export_id).filter(|id| *id != 0).collect();
    used.extend(playlists.iter().map(|p| p.device_id).filter(|id| *id != 0));
    let mut result = Vec::new();
    let mut keys = BTreeSet::new();
    for (position, p) in playlists.iter().enumerate() {
        if p.id != 0 && !keys.insert(p.id) { return Err(ExportError::Conflict("Duplicate source playlist ID".into())); }
        let known = previous.and_then(|m| m.playlists.iter().enumerate().find(|(_, old)| if p.id != 0 { p.id == old.library_id } else if p.history_id != 0 { p.history_id == old.history_id } else { old.history_id == 0 && p.name == old.name && p.folder == old.folder })).map(|(i, old)| if old.export_id == 0 { u32::try_from(i + 1).unwrap_or(0) } else { old.export_id });
        let id = (p.device_id != 0).then_some(p.device_id).or(known).unwrap_or_else(|| {
            let mut id = u32::try_from(position + 1).unwrap_or(1);
            while used.contains(&id) { id = id.saturating_add(1); }
            id
        });
        if result.contains(&id) { return Err(ExportError::Conflict("Ambiguous playlist identity".into())); }
        used.insert(id); result.push(id);
    }
    for p in playlists {
        if p.parent_id != 0 && !playlists.iter().any(|n| n.id == p.parent_id && n.folder) { return Err(ExportError::Conflict(format!("Missing parent folder for '{}'", p.name))); }
    }
    Ok(result)
}

/// The position of each playlist and folder among those that share its
/// parent on the stick, from 0 and in the order given, which is the order
/// both databases carry as `sort_order` and `sequenceNo`.
///
/// rekordbox numbers the children of each folder, and the root, from 0 with
/// no gaps [OBS: a stick rekordbox 7 wrote has its three root playlists at
/// 0, 1 and 2; the one playlist of the 7.2.11 reference export is at 0;
/// rekordbox 7.2.14 renumbers a folder's remaining children from 0 after a
/// delete, `parity/issue-186`]. rbxport used to number every playlist on
/// the stick in one run from 1 (#182).
fn sibling_positions(playlists: &[SourcePlaylist]) -> Vec<u32> {
    let mut next: BTreeMap<Option<usize>, u32> = BTreeMap::new();
    playlists
        .iter()
        .map(|playlist| {
            let parent = playlists.iter().position(|p| p.id != 0 && p.id == playlist.parent_id);
            let slot = next.entry(parent).or_default();
            let position = *slot;
            *slot = slot.saturating_add(1);
            position
        })
        .collect()
}

/// Gives every track the id it had on this stick last time, and a fresh one
/// otherwise.
///
/// Ids must not shift between syncs: a deck caches artwork and waveforms
/// against them, and every playlist entry names one. Reassigning by position
/// would silently repoint half the stick after a single track was removed.
fn assign_ids(tracks: &[SourceTrack], previous: Option<&Manifest>) -> Vec<u32> {
    let mut known: BTreeMap<String, u32> = BTreeMap::new();
    let mut used: BTreeSet<u32> = BTreeSet::new();
    if let Some(manifest) = previous {
        for entry in &manifest.tracks {
            known.insert(entry.key(), entry.export_id);
            used.insert(entry.export_id);
        }
    }

    used.extend(tracks.iter().filter_map(|t| t.device.as_ref().map(|d| d.id)));
    let mut ids = Vec::with_capacity(tracks.len());
    let mut next: u32 = 1;
    for track in tracks {
        let key = track_key(track.id, &track.source_path.to_string_lossy());
        let id = track.device.as_ref().map(|d| d.id).or_else(|| known.get(&key).copied()).unwrap_or_else(|| {
            while used.contains(&next) {
                next = next.saturating_add(1);
            }
            next
        });
        used.insert(id);
        // The same track listed twice keeps one id rather than taking two.
        known.insert(key, id);
        ids.push(id);
    }
    ids
}

/// Resolves a stick-relative path against the destination.
fn under(destination: &Path, relative: &str) -> PathBuf {
    destination.join(relative.trim_start_matches('/'))
}

/// The source's size and modification time, which together decide whether a
/// copy can be skipped.
fn source_stamp(meta: &std::fs::Metadata) -> (u64, i64) {
    // Nanoseconds, not seconds: a re-encode that happens to land on the same
    // byte count within the same second would otherwise read as unchanged.
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|d| i64::try_from(d.as_nanos()).ok())
        .unwrap_or(0);
    (meta.len(), modified)
}

/// The size and modification time of a file on the stick, or `None` when
/// there is no file there.
fn copy_stamp(path: &Path) -> Result<Option<(u64, i64)>> {
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => Ok(Some(source_stamp(&meta))),
        Ok(_) => Ok(None),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) if is_device_gone(&e) => Err(ExportError::DeviceGone),
        Err(e) => Err(e.into()),
    }
}

/// Whether the copy on the stick is the one the manifest recorded: the same
/// size and the same modification time, to the resolution the file system
/// reports. A copy rewritten in place, by rekordbox exporting over it or by
/// anything else, gets the time of that write. A file system that reports a
/// finer time straight after a write than after a remount, or a stick moved
/// to a computer in another time zone (FAT keeps local time), reads as
/// changed: that costs one hashing pass, after which the new time is
/// recorded, and never a wrong reuse.
fn same_copy(recorded: Option<(u64, i64)>, now: Option<(u64, i64)>) -> bool {
    matches!((recorded, now), (Some(recorded), Some(now)) if recorded == now && recorded.1 != 0)
}

/// Whether two paths name the same file on disk.
///
/// A stick is FAT32 and a Mac's disk is case-insensitive by default, so
/// renaming an artist from TRIODE to Triode changes the path we write without
/// changing the file. Deleting "the old path" afterwards would delete the copy
/// just made, and the stick would name audio that is no longer there.
fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Writes an export into `destination`.
///
/// Exporting to a stick that already holds one of ours is a sync, not a
/// rewrite: the manifest left by the previous run says what is already there,
/// and only what changed is copied. Tracks that have left the selection are
/// removed. Without a manifest — a fresh stick, or one rekordbox wrote —
/// everything is written.
pub fn export(
    destination: &Path,
    tracks: &[SourceTrack],
    playlists: &[SourcePlaylist],
) -> Result<ExportReport> {
    export_with(destination, tracks, playlists, None)
}

/// [`export`], with what a stick that holds no `exportLibrary.db` yet
/// starts from in place of the reference rows: the Preferences window's
/// DJ System choices. A stick that already has a library keeps its own
/// settings, and `defaults` is not looked at.
pub fn export_with(
    destination: &Path,
    tracks: &[SourceTrack],
    playlists: &[SourcePlaylist],
    defaults: Option<&rbl_onelibrary::settings::StickSettings>,
) -> Result<ExportReport> {
    export_full(destination, tracks, playlists, &[], defaults, None, &mut |_| {})
}

/// [`export_with`], with the library's My Tags listed on the stick as well.
///
/// The categories and tags go to `exportLibrary.db` whole, as rekordbox
/// writes them (every live row of `djmdMyTag`, 99 on the reference library),
/// and each track's memberships with them; `export.pdb` has no My Tag
/// table, so a player filters by them only through the library file.
#[allow(clippy::too_many_lines, reason = "one linear pipeline; splitting it would hide the order writes happen in")]
pub fn export_full(
    destination: &Path,
    tracks: &[SourceTrack],
    playlists: &[SourcePlaylist],
    my_tags: &[SourceMyTag],
    defaults: Option<&rbl_onelibrary::settings::StickSettings>,
    sync: Option<&SyncSource>,
    progress: &mut dyn FnMut(&ExportProgress),
) -> Result<ExportReport> {
    export_with_options(destination, tracks, playlists, my_tags, &ExportOptions { defaults, sync, ..Default::default() }, progress)
}

/// Add files already on a device to an existing device playlist without a
/// desktop-library row or a second audio copy. A full export writes both
/// database formats, so this operation refuses a device whose two libraries
/// differ rather than overwrite edits held by only one of them.
pub fn add_in_place_to_playlist(
    root: &Path,
    format: device_library::Format,
    playlist_id: u32,
    sources: &[SourceTrack],
) -> Result<ExportReport> {
    add_in_place_to_playlist_with_options(root, format, playlist_id, sources, &ExportOptions::default())
}

/// Add USB-resident files with the same immutable options as other exports.
/// Device ownership and volume identity remain bound to this existing stick.
pub fn add_in_place_to_playlist_with_options(
    root: &Path,
    format: device_library::Format,
    playlist_id: u32,
    sources: &[SourceTrack],
    options: &ExportOptions<'_>,
) -> Result<ExportReport> {
    add_sources_to_device_playlist(root, format, playlist_id, sources, None, options)
}

/// Adds collection tracks and their playlist occurrences through one export publication.
pub fn add_collection_to_device_playlist(
    root: &Path,
    format: device_library::Format,
    playlist_id: u32,
    sources: &[SourceTrack],
    collection_db_id: u64,
    duplicates: bool,
    options: &ExportOptions<'_>,
) -> Result<ExportReport> {
    if collection_db_id == 0 || options.expected_catalog_revision.is_none() {
        return Err(ExportError::Conflict("Select a device and a collection before exporting tracks to its playlist.".into()));
    }
    add_sources_to_device_playlist(root, format, playlist_id, sources, Some((collection_db_id, duplicates)), options)
}

fn add_sources_to_device_playlist(
    root: &Path,
    format: device_library::Format,
    playlist_id: u32,
    sources: &[SourceTrack],
    collection: Option<(u64, bool)>,
    options: &ExportOptions<'_>,
) -> Result<ExportReport> {
    use device_library::Format;
    if let Some(expected) = options.expected_catalog_revision {
        if device_library::logical_edit_revision(root)?.as_deref() != Some(expected) {
            return Err(ExportError::Conflict("The device catalogs changed. Reopen the device and try again.".into()));
        }
    }
    let volume = rbl_core::durable::VolumeIdentity::capture(root)?;
    let selected = if options.expected_catalog_revision.is_some() {
        device_library::read_playlist(root, format)?
    } else {
        let legacy = device_library::read(root, Format::DeviceLibrary)?;
        let one = device_library::read(root, Format::OneLibrary)?;
        if legacy.nodes != one.nodes || legacy.tracks != one.tracks {
            return Err(ExportError::Conflict("This device's two libraries differ; a full export would overwrite a device-only edit. Nothing was changed.".into()));
        }
        match format {
            Format::DeviceLibrary => legacy,
            Format::OneLibrary => one,
        }
    };
    if selected.node(playlist_id).is_none_or(|node| node.folder) {
        return Err(ExportError::Conflict(
            "That playlist is no longer on the device.".into(),
        ));
    }
    if collection.is_none() && sources
        .iter().any(|source| source.id != 0 || on_stick(root, &source.source_path).is_none())
    {
        return Err(ExportError::Conflict(
            "Only files already on this device can be added in place.".into(),
        ));
    }
    let before = snapshot::Snapshot::read(root)?;
    let manifest = Manifest::load(root);
    let record = sync_record::read(root);
    if manifest.as_ref().is_some_and(|manifest| manifest.db_id != 0)
        && record.as_ref().is_some_and(|record| record.db_id != 0 && Some(record.db_id) != manifest.as_ref().map(|manifest| manifest.db_id)) {
        return Err(ExportError::Conflict("The device's sync owner differs from its last export. Nothing was changed.".into()));
    }
    let db_id = record.as_ref().map(|record| record.db_id).filter(|id| *id != 0)
        .or_else(|| manifest.as_ref().map(|manifest| manifest.db_id)).unwrap_or(0);
    if collection.is_some_and(|(owner, _)| db_id != 0 && db_id != owner) {
        return Err(ExportError::Conflict("This device belongs to a different collection.".into()));
    }
    let tag_id = before.my_tag_owner.unwrap_or_default();
    let (mut tracks, mut playlists) = reconcile::all(root, &before, manifest.as_ref())?;
    let playlist = playlists
        .iter_mut()
        .find(|node| node.device_id == playlist_id && !node.folder)
        .ok_or_else(|| ExportError::Conflict("That playlist is no longer on the device.".into()))?;
    let mut known: BTreeMap<String, usize> = tracks
        .iter()
        .enumerate()
        .filter_map(|(index, track)| {
            on_stick(root, &track.source_path).map(|path| (path_key(&path), index))
        })
        .collect();
    let mut collection_tracks = BTreeMap::new();
    if let Some((owner, _)) = collection {
        for (index, track) in tracks.iter().enumerate() {
            if let Some(device) = track.device.as_ref().filter(|device| device.master_db_id == owner && device.master_content_id != 0) {
                if collection_tracks.insert(device.master_content_id, index).is_some() {
                    return Err(ExportError::Conflict("The device contains ambiguous copies of collection tracks.".into()));
                }
            }
        }
    }
    let original_count = playlist.track_indices.len();
    for source in sources {
        let index = if collection.is_some() {
            if source.id == 0 {
                return Err(ExportError::Conflict("A track is no longer in the collection.".into()));
            }
            if let Some(&index) = collection_tracks.get(&source.id) {
                index
            } else {
                if !source.source_path.is_file() {
                    return Err(ExportError::Conflict("A selected track's audio is missing.".into()));
                }
                let index = tracks.len();
                tracks.push(source.clone());
                collection_tracks.insert(source.id, index);
                index
            }
        } else {
            let path = on_stick(root, &source.source_path)
                .ok_or_else(|| ExportError::Conflict("A source file left this device.".into()))?;
            *known.entry(path_key(&path)).or_insert_with(|| {
                let index = tracks.len();
                tracks.push(source.clone());
                index
            })
        };
        if collection.is_some_and(|(_, duplicates)| duplicates) || !playlist.track_indices.contains(&index) {
            playlist.track_indices.push(index);
        }
    }
    if options.expected_catalog_revision.is_some() && original_count == playlist.track_indices.len() {
        return Ok(ExportReport { up_to_date: true, ..Default::default() });
    }
    export_with_options(
        root,
        &tracks,
        &playlists,
        &[],
        &ExportOptions {
            keep_unlisted: true,
            request_source: RequestSource::DeviceContents,
            expected_volume: Some(&volume),
            db_id_override: Some(collection.map_or(db_id, |(owner, _)| owner)),
            my_tag_master_db_id_override: Some(tag_id),
            ..*options
        },
        &mut |_| {},
    )
}

#[derive(Clone, Copy, Debug, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CompatibilityFormat { Wav, Aiff, Mp3 }
impl CompatibilityFormat {
    fn audio(self) -> rbl_audio::compatibility::Format {
        match self {
            Self::Wav => rbl_audio::compatibility::Format::Wav,
            Self::Aiff => rbl_audio::compatibility::Format::Aiff,
            Self::Mp3 => rbl_audio::compatibility::Format::Mp3,
        }
    }
}

/// What an export request describes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RequestSource {
    /// The library's tracks and playlists, as a sync sends them.
    #[default]
    Collection,
    /// What the stick already holds (`reconcile::all`), with any tracks
    /// added to it. What the last sync recorded of the library then stays
    /// in the record.
    DeviceContents,
}

#[derive(Default)]
pub struct ExportOptions<'a> {
    /// Immutable global preference captured when this job starts.
    pub xdj_r1_support: bool,
    pub defaults: Option<&'a rbl_onelibrary::settings::StickSettings>,
    pub sync: Option<&'a SyncSource>,
    pub compatibility: Option<CompatibilityFormat>,
    pub root: Option<ExportRoot>,
    /// Additional settings images, relative to the export root, staged together.
    pub settings_files: &'a [(String, Vec<u8>)],
    pub cache: Option<&'a cache::PreparationCache>,
    pub expected_volume: Option<&'a rbl_core::durable::VolumeIdentity>,
    /// Exact catalog state seen by a logical device playlist operation.
    pub expected_catalog_revision: Option<&'a str>,
    /// Catalog generation published by a playlist review before this export.
    pub migration_catalog_revision: Option<&'a str>,
    /// Explicit integrity check bypasses receipt-only verification (slow).
    pub verify_all: bool,
    /// Add the selection to what the stick holds rather than make the stick
    /// hold exactly it: playlists and folders an earlier export put there
    /// that the selection does not name stay as the stick has them, and in
    /// their place, instead of being taken off. Export Playlist and Export
    /// Track add to a device as rekordbox's do; a SYNC leaves this off.
    pub keep_unlisted: bool,
    /// Where the tracks and playlists of this request were read from.
    pub request_source: RequestSource,
    /// Selected master playlists whose entry timestamps have invalid SQLite storage.
    pub invalid_playlist_timestamps: Option<&'a BTreeSet<u64>>,
    pub db_id_override: Option<u64>,
    pub my_tag_master_db_id_override: Option<u32>,
}

/// Aggregate diagnostic boundaries only: never log paths, titles or errors here.
/// A begin record also identifies the owning call when it has not returned.
fn save_phase<T, E>(phase: &'static str, operation: impl FnOnce() -> std::result::Result<T, E>) -> std::result::Result<T, E> {
    tracing::info!(phase, "USB save phase started");
    let started = std::time::Instant::now();
    let result = operation();
    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    tracing::info!(phase, elapsed_ms, ok = result.is_ok(), "USB save phase finished");
    result
}

/// Export with optional conversion of audio outside the common CDJ formats.
/// Conversion shares the export's staging/publication and never edits sources.
/// Check that an export still targets the device catalog it was prepared for.
pub fn check_catalog_revision(destination: &Path, expected: Option<&str>) -> Result<()> {
    match expected {
        Some(revision) if device_library::catalog_revision(destination)? != revision =>
            Err(ExportError::Conflict("The device catalogs changed. Reopen the device and try again.".into())),
        _ => Ok(()),
    }
}

#[allow(clippy::too_many_lines, reason = "ordered export publication pipeline")]
pub fn export_with_options(
    destination: &Path,
    tracks: &[SourceTrack],
    playlists: &[SourcePlaylist],
    my_tags: &[SourceMyTag],
    options: &ExportOptions<'_>,
    progress: &mut dyn FnMut(&ExportProgress),
) -> Result<ExportReport> {
    export_cancellable(destination, tracks, playlists, my_tags, options, progress, &|| false)
}

/// Cancellation is checked during streaming work and before publication.
/// Publication is non-cancellable and journaled, not a filesystem-wide atomic operation.
#[allow(clippy::too_many_lines, reason = "ordered export publication pipeline")]
pub fn export_cancellable(
    destination: &Path,
    tracks: &[SourceTrack],
    playlists: &[SourcePlaylist],
    my_tags: &[SourceMyTag],
    options: &ExportOptions<'_>,
    progress: &mut dyn FnMut(&ExportProgress),
    cancelled: &dyn Fn() -> bool,
) -> Result<ExportReport> {
    export_cancellable_inner(destination, tracks, playlists, my_tags, options, progress, cancelled)
        .map_err(|error| if cancelled() { ExportError::Cancelled } else { error })
}

fn render_export_analysis(
    track: &SourceTrack,
    audio_path: &str,
    converted: bool,
    extension: &str,
    bytes: &[u8],
) -> std::io::Result<Vec<u8>> {
    let mut parsed = rbl_anlz::parse(bytes).map_err(|e| std::io::Error::other(e.to_string()))?;
    let path_bytes = rbl_anlz::AnlzBuilder::new().path(audio_path).finish();
    let path = rbl_anlz::parse(&path_bytes).map_err(|e| std::io::Error::other(e.to_string()))?;
    // A DAT/EXT/2EX has one PPTH. Drop it by tag rather than by
    // decoded value, so a malformed legacy path cannot survive
    // alongside the replacement path.
    parsed.sections.retain(|s| s.tag != rbl_core::FourCc::new(b"PPTH"));
    parsed.sections.splice(0..0, path.sections);
    // Older RBXport analysis files predate the PVBR section. A
    // freshly initialized Pioneer DAT always writes it between
    // PPTH and PQTZ, even when there are no VBR frames. Repair
    // those stale files while exporting rather than asking the
    // user to re-analyse every affected track.
    if extension.eq_ignore_ascii_case("DAT") && (converted || parsed.section(b"PVBR").is_none()) {
        // Seek offsets from the source must never point into a
        // different encoding. Compatibility outputs are PCM or
        // CBR MP3, so they need no source VBR seek table.
        parsed.sections.retain(|s| s.tag != rbl_core::FourCc::new(b"PVBR"));
        parsed.sections.insert(1, rbl_anlz::write::vbr_table_zero_section());
    }
    // Earlier RBXport analysis wrote the zero table for every MP3, where
    // rekordbox writes a real one. [OBS static] XDJ-XZ 1.26 builds the
    // frame map of a VBR MP3 with no Xing/VBRI header from this table,
    // and ignores a table whose final word is zero. [ASSUME] That is
    // the remaining-time symptom of #1373. The copy is byte-for-byte the
    // source, and the offsets count from its first frame, so index the
    // source.
    if extension.eq_ignore_ascii_case("DAT") && !converted {
        if let Some(at) = parsed.sections.iter().position(rbl_anlz::pvbr::is_empty_table) {
            if let Some(table) = rbl_anlz::pvbr::from_path(&track.source_path) {
                parsed.sections[at] = table;
            }
        }
    }
    parsed.sections = parsed.sections.iter().map(rbl_anlz::Section::with_export_phrase_mask).collect();
    // Analysis written before issue #278 put whiteness bits in
    // `PWV2` and zero-height preview columns, neither of which
    // rekordbox writes; a Nexus player (XDJ-1000MK2) then rejects
    // the track's whole preview, and with it the detail waveform
    // and hot-cue markers on load. rekordbox-written `PWAV` and
    // `PWV2` pass through unchanged.
    parsed.sections = parsed.sections.iter().map(rbl_anlz::encode::with_device_preview).collect();
    if let Some(cues) = &track.cues {
        if extension == "DAT" || extension == "EXT" {
            // The lists go where the file's own were, as
            // rekordbox orders them (an EXT is `PWV3`, the
            // cue lists, then `PWV5` and `PWV4`), not after
            // the last waveform (#822). Nothing before the
            // first list is removed, so its index still holds.
            let at = parsed.sections.iter().position(rbl_anlz::Section::is_cue_list).unwrap_or(parsed.sections.len());
            parsed.sections.retain(|s| !s.is_cue_list());
            parsed.sections.splice(at..at, rbl_anlz::cues::sections(cues, extension == "EXT"));
        }
    }
    // Add a missing FLAC seek index to the EXT. A converted
    // track is no longer that FLAC, so its offsets cannot stay.
    if extension.eq_ignore_ascii_case("EXT") {
        let pvb2 = rbl_core::FourCc::new(b"PVB2");
        let flac = !converted && audio_path.to_ascii_lowercase().ends_with(".flac");
        if !flac {
            parsed.sections.retain(|s| s.tag != pvb2);
        } else if parsed.section(b"PVB2").is_none() {
            if let Some(seek) = flac_seek::section(&track.source_path).ok().flatten() {
                parsed.sections.push(seek);
            }
        }
    }
    Ok(parsed.to_bytes())
}

fn recopy_duration(frames: u64, rate: u32, recorded: u16, mp3_gapless: Option<bool>, converted: bool) -> u16 {
    let rate = u64::from(rate);
    let whole = frames / rate;
    // Desktop analysis rounds to the nearest second. Keep that recorded
    // length for a direct gapless MP3 when the probe agrees, so a tag edit
    // does not change what rekordbox uses for duplicate recognition.
    if !converted && mp3_gapless == Some(true)
        && whole + u64::from(frames % rate >= rate.div_ceil(2)) == u64::from(recorded)
    {
        return recorded;
    }
    u16::try_from(whole).unwrap_or(u16::MAX)
}

fn empty_history_export_tree(destination: &Path, root_name: &str) -> std::io::Result<bool> {
    // Devices can save general settings before the first export. This file
    // carries neither a catalog nor playback history.
    let settings = destination.join(root_name).join("DEVSETTING.DAT");
    let mut roots: Vec<_> = ["PIONEER", ".PIONEER", "Contents"].into_iter()
        .map(|name| destination.join(name)).collect();
    while let Some(root) = roots.pop() {
        match std::fs::symlink_metadata(&root) {
            Ok(metadata) if metadata.is_dir() => (),
            Ok(_) => return Ok(false),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        }
        for entry in std::fs::read_dir(root)? {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            if path == settings {
                if !kind.is_file() {
                    return Ok(false);
                }
            } else if kind.is_dir() {
                roots.push(path);
            } else {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// The one My Tag gate every sync route runs before it recovers, locks,
/// creates or writes anything on `destination`.
///
/// It refuses a sync whose catalog would carry a My Tag that exportExt.pdb
/// cannot describe: first a name in `my_tags`, then, when the stick already
/// holds the catalog, the library's tags merged with the stick's. With an
/// interrupted publication pending, the catalog checked is the one recovery
/// would leave, worked out by running recovery itself on a private copy (see
/// `recovery_dry_run`), so a replay, rollback, set-aside or a verification
/// that fails is judged by the code that would do it. The device is only
/// read. A catalog or journal that cannot be read refuses too, rather than
/// letting recovery start unchecked.
///
/// `bound` is the volume a job reserved; it is confirmed before anything is
/// read, as recovery confirms it before anything is written.
///
/// # Errors
/// `Conflict` naming the tag, or saying why the stick could not be checked.
pub fn check_my_tags_before_recovery(
    destination: &Path,
    my_tags: &[SourceMyTag],
    bound: Option<&rbl_core::durable::VolumeIdentity>,
) -> Result<()> {
    if let Some(volume) = bound { volume.check(destination)?; }
    ext_pdb::check(my_tags).map_err(ExportError::Conflict)?;
    check_settled_my_tags(destination, my_tags)
}

/// The part of [`check_my_tags_before_recovery`] that reads the stick: the
/// catalog recovery would leave, merged with `my_tags`, must be describable.
fn check_settled_my_tags(destination: &Path, my_tags: &[SourceMyTag]) -> Result<()> {
    let pending = destination.join(PUBLICATION).symlink_metadata().is_ok();
    let device = recovery_dry_run::settled_my_tags(destination).map_err(|error| {
        ExportError::Conflict(format!(
            "This USB's library could not be checked for My Tag names that fit before anything was changed ({error}). Nothing on the USB was changed{}.",
            if pending { "; its interrupted sync was not settled" } else { "" },
        ))
    })?;
    let Some(device) = device else { return Ok(()); };
    let merged = snapshot::merge_my_tags(&device, my_tags);
    // `check_merged` already says that nothing on the USB was changed.
    ext_pdb::check_merged(&merged, my_tags).map_err(|message| {
        let pending = if pending {
            " An interrupted sync is still waiting on this USB and would leave this tag in the catalog, so it was not settled and stays exactly as it was. Once the tag is shortened or deleted, the next sync recovers it first as usual."
        } else {
            ""
        };
        ExportError::Conflict(format!("{message}{pending}"))
    })
}

#[allow(clippy::too_many_lines, reason = "ordered export publication pipeline")]
fn export_cancellable_inner(
    destination: &Path,
    tracks: &[SourceTrack],
    playlists: &[SourcePlaylist],
    my_tags: &[SourceMyTag],
    options: &ExportOptions<'_>,
    progress: &mut dyn FnMut(&ExportProgress),
    cancelled: &dyn Fn() -> bool,
) -> Result<ExportReport> {
    if cancelled() { return Err(ExportError::Cancelled); }
    // First, before a directory, recovery, lock, progress report or copy: a
    // My Tag name exportExt.pdb cannot describe, in the library or in the
    // catalog recovery would leave, stops the sync with nothing written.
    check_my_tags_before_recovery(destination, my_tags, options.expected_volume)?;
    incremental::reset_metrics();
    let _inspection = incremental::Inspection::new();
    let started = std::time::Instant::now();
    let requested_tracks = tracks;
    let &ExportOptions { defaults, sync, compatibility, root, settings_files, cache, expected_volume, verify_all, db_id_override, my_tag_master_db_id_override, xdj_r1_support, .. } = options;
    if let Some(volume) = expected_volume { volume.check(destination)?; }
    if destination.exists() && !destination.is_dir() {
        return Err(ExportError::NotADirectory(destination.to_owned()));
    }

    // A file a FAT stick cannot hold is refused here, before anything on the
    // stick is made, recovered, locked or reported.
    fat_limit::check(destination, tracks, options, cancelled)?;

    let expected = options.expected_catalog_revision.or(options.migration_catalog_revision);
    check_catalog_revision(destination, expected)?;
    let root_name = export_root_name_with(destination, root)?;
    // Everything below creates folders by path: confirm the volume again just
    // before the first one rather than trust the check at the top.
    if let Some(volume) = expected_volume { volume.check(destination)?; }
    let db_dir = destination.join(root_name).join("rekordbox");
    catalogs::require_no_catalog_rollback_journal(&db_dir)?;
    if expected.is_none() {
        rbl_core::durable::create_dir_all(destination.join("Contents"))?;
        rbl_core::durable::create_dir_all(destination.join(root_name).join("USBANLZ"))?;
        rbl_core::durable::create_dir_all(&db_dir)?;
    }

    if destination.join(PUBLICATION).exists() {
        progress(&ExportProgress { stage: "recovering", ..Default::default() });
    }
    let publication = if expected.is_some() {
        let volume = expected_volume.ok_or(ExportError::DeviceGone)?;
        let publication = rbl_core::durable::Publication::new_checked(destination, PUBLICATION, volume)?;
        check_catalog_revision(destination, expected)?;
        publication
    } else {
        recover_checked(destination, expected_volume)?;
        rbl_core::durable::Publication::new_bound(destination, PUBLICATION, expected_volume)?
    };
    if let Some(volume) = expected_volume { volume.check(destination)?; }
    let db_id = db_id_override.unwrap_or_else(|| sync.map_or(0, |s| s.db_id));
    let mut previous = Manifest::load(destination).filter(|m| !m.superseded_by(destination, db_id));
    let managed_owner = sync.is_some_and(|source| db_id != 0 && source.db_id == db_id);
    let history_epoch = previous.as_ref()
        .and_then(|manifest| manifest.history_epoch(db_id)).map(str::to_owned);
    let seed_history = managed_owner && previous.is_none()
        && empty_history_export_tree(destination, root_name).unwrap_or(false);
    if let Some(previous) = &previous {
        reject_aliased_managed_audio(destination, previous)?;
    }
    r1::protect(destination, previous.as_ref())?;
    let mut full_source_hashes = BTreeMap::new();
    let verify_existing = verify_all && previous.is_some();
    if verify_existing {
        progress(&ExportProgress { stage: "verifying-all", ..Default::default() });
        let check = verification::verify_content(destination)?;
        if !check.is_ok() { return Err(ExportError::Conflict(format!("Full integrity check failed: {}", verification_failure(&check)))); }
        if let Some(manifest) = &mut previous {
            let recorded: BTreeMap<_, _> = manifest.tracks.iter().map(|track| (track.key(), track)).collect();
            for (index, track) in tracks.iter().enumerate() {
                if cancelled() { return Err(ExportError::Cancelled); }
                if !track.source_path.is_file() { continue; }
                progress(&ExportProgress { stage: "checking", done: index, total: tracks.len(), unit: "tracks", title: track.title.clone(), ..Default::default() });
                let hash = file_hash_cancellable(&track.source_path, cancelled)?;
                full_source_hashes.insert(track.source_path.clone(), hash);
                if let Some(old) = recorded.get(&track_key(track.id, &track.source_path.to_string_lossy())) {
                    let expected = if old.conversion.is_empty() { old.audio_hash } else { old.conversion_source_hash };
                    if expected != hash {
                        if let Some(cache) = cache { let _ = cache.invalidate(&track.source_path); }
                        if let Some(generation) = &mut manifest.generation { generation.inputs.insert(track.source_path.to_string_lossy().into_owned(), None); }
                    }
                }
            }
        }
    }
    // An explicit full check must not reuse a same-stamp local conversion or
    // probe. Ordinary sync continues to use shared preparation.
    let cache = cache.filter(|_| !verify_all);
    let database_signatures = incremental::databases_at(destination, root_name)?;
    check_catalog_revision(destination, options.migration_catalog_revision)?;
    let pre_sync_core = incremental::pre_sync_core(&database_signatures);
    let generation_matches = incremental::generation_matches(previous.as_ref(), &database_signatures);
    let preview_repairs = loose_preview::candidates(destination, previous.as_ref().filter(|_| generation_matches), cancelled);
    if cancelled() { return Err(ExportError::Cancelled); }
    let mut repaired_request = None;
    if !preview_repairs.is_empty() {
        let mut corrected = tracks.to_vec();
        let _ = loose_preview::apply(destination, &mut corrected, &preview_repairs);
        repaired_request = Some(corrected);
    }
    let source_revisions = incremental::inputs(tracks)?;
    let request_tracks = repaired_request.as_deref().unwrap_or(tracks);
    let request = incremental::request_for_sources(request_tracks, playlists, my_tags, options, &source_revisions)?;
    if let Some(old) = previous.as_ref().filter(|_| generation_matches) {
        if old.generation.as_ref().is_some_and(|g| g.request == request && g.inputs_match(&source_revisions)
            && !g.needs_source_analysis_recovery())
            && preview_repairs.is_empty()
            && settings_files.is_empty() && !requested_audio_migration(destination, tracks, previous.as_ref())
            && incremental::receipts_match(destination, old.generation.as_ref().ok_or_else(|| ExportError::Conflict("Missing generation receipt".into()))?)? {
            check_catalog_revision(destination, options.migration_catalog_revision)?;
            return Ok(ExportReport {
                verified: true, up_to_date: true, tracks: old.tracks.len(), playlists: old.playlists.len(),
                kept_existing: old.generation.as_ref().map_or(0, |g| g.kept_existing),
                warnings: old.generation.as_ref().map_or_else(Vec::new, |g| g.warnings.clone()),
                elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX), metrics: incremental::metrics(),
                reused: old.tracks.len(), bytes_reused: old.tracks.iter().filter_map(|t| t.copy_stamp.map(|s| s.0)).sum(),
                in_place: old.tracks.iter().filter(|t| t.in_place).count(),
                one_library: true, ..Default::default()
            });
        }
    }
    let one_library = format!("{root_name}/rekordbox/exportLibrary.db");
    let wal = format!("{one_library}-wal");
    let checkpoint = incremental::checkpointed_digest(destination, &one_library, &wal, &database_signatures, cancelled);
    if cancelled() { return Err(ExportError::Cancelled); }
    let requested_ratings = rating_sync::requested(requested_tracks, db_id);
    let mut before = snapshot::Snapshot::read_for_export(
        destination, previous.as_mut(), db_id, generation_matches, pre_sync_core, &requested_ratings,
    )?;
    // The same check on the catalog as recovery left it, for a stick that
    // changed since the read-only preflight; still before anything is staged.
    ext_pdb::check_merged(&snapshot::merge_my_tags(&before.my_tags, my_tags), my_tags).map_err(ExportError::Conflict)?;
    let history_source = history_epoch.as_ref().and_then(|_| {
        if generation_matches || before.history.is_empty() { return None; }
        let image = history_witness::CatalogImage::from_signatures(root_name, &database_signatures)?;
        let source = snapshot::Snapshot::read_history_import_with_snapshot(destination).ok()?;
        source.1.iter().any(|entry| entry.source.is_sparse())
            .then_some((image, source))
    });
    let trusted = incremental::trusted_paths(destination, previous.as_ref())?;
    if let Some(old) = &mut previous {
        old.verify_legacy_owner(destination, db_id);
    }
    let playlist_record = reconcile::playlist_namespace(destination, &mut before, previous.as_ref(), db_id);
    let rewritten = reconcile::rewritten(playlist_record.as_ref(), &before, previous.as_ref(), tracks, playlists, db_id);
    before.check_baseline_except_at(previous.as_ref(), db_id, &rewritten, Some(destination))?;
    let player_ratings = rating_sync::reconcile(
        &before, previous.as_ref(), db_id, &requested_ratings, generation_matches, pre_sync_core,
    )?;
    // Read every analysis file the stick names only once the sync is going
    // ahead: on a large stick that is most of what preparing takes, and a
    // refused sync should say so at once (#331).
    let analysis_before = snapshot::analysis_stamp(destination, &before)?;
    // What the library's playlists hold now, for the record: the next sync
    // tells by it whether each changed since (#429).
    let library_entries: BTreeMap<u64, Vec<String>> = playlists
        .iter()
        .filter(|p| !p.folder && !p.device_only && p.id != 0 && p.id < reconcile::DEVICE_PLAYLIST_ID_BASE)
        .map(|p| (p.id, p.track_indices.iter().filter_map(|i| tracks.get(*i)).map(|t| track_key(t.id, &t.source_path.to_string_lossy())).collect()))
        .collect();
    let plan = plan::from_baseline(destination, &before, previous.as_ref(), tracks, playlists, options, playlist_record.as_ref())?;
    if !plan.unknown_size && fs2::available_space(destination)? < plan.peak_bytes {
        return Err(ExportError::Conflict(format!("Not enough temporary space to sync safely: approximately {} bytes required while the previous library is retained", plan.peak_bytes)));
    }
    let (mut tracks, playlists, device_additions) = (plan.tracks, plan.playlists, plan.device_additions);
    let applied_preview_repairs = loose_preview::apply(destination, &mut tracks, &preview_repairs);
    let mut source_contents_unchanged = BTreeSet::new();
    let mut inspected_source_hashes = BTreeMap::new();
    let recorded_sources: BTreeMap<_, _> = previous.as_ref().into_iter().flat_map(|m| &m.tracks).map(|t| (t.key(), t)).collect();
    for (index, track) in tracks.iter().enumerate() {
        if cancelled() { return Err(ExportError::Cancelled); }
        let key = track_key(track.id, &track.source_path.to_string_lossy());
        let Some(old) = recorded_sources.get(&key) else { continue; };
        let revision_changed = previous.as_ref().and_then(|m| m.generation.as_ref()).is_some_and(|g| {
            g.inputs.get(&track.source_path.to_string_lossy().into_owned()).is_some_and(|old| incremental::revision(&track.source_path).is_ok_and(|now| now != *old))
        });
        if !revision_changed || track.source_unavailable || track.device.as_ref().is_some_and(|d| d.preserve) { continue; }
        progress(&ExportProgress { stage: "planning", done: index, total: tracks.len(), title: track.title.clone(), unit: "tracks", ..Default::default() });
        let hash = cache.map_or_else(|| file_hash_cancellable(&track.source_path, cancelled), |cache| cache.source_hash(&track.source_path, cancelled).map_err(std::io::Error::other));
        if let Ok(hash) = hash {
            let expected = if old.conversion.is_empty() { old.audio_hash } else { old.conversion_source_hash };
            if expected != 0 && hash == expected { source_contents_unchanged.insert(key.clone()); }
            inspected_source_hashes.insert(key, hash);
        }
    }
    if cache.is_some() || (verify_existing && compatibility.is_some()) {
        let recorded: BTreeMap<_, _> = previous.as_ref().into_iter().flat_map(|m| &m.tracks).map(|t| (t.key(), t)).collect();
        for track in &mut tracks {
            if cancelled() { return Err(ExportError::Cancelled); }
            if !track.source_path.is_file() || track.device.as_ref().is_some_and(|d| d.preserve) || on_stick(destination, &track.source_path).is_some() { continue; }
            let old = recorded.get(&track_key(track.id, &track.source_path.to_string_lossy())).copied();
            if cache.is_none() {
                // The same-owner receipt must identify the exact fallback whose
                // audio Verify All already checked. Live catalog identity alone
                // does not prove those bytes have been verified.
                let verified_fallback = old
                    .filter(|old| !old.in_place && old.audio_hash != 0)
                    .zip(track.fallback.as_deref())
                    .is_some_and(|(old, fallback)| {
                        fallback.device.as_ref().is_some_and(|device| {
                            device.id == old.export_id && device.audio == old.audio
                        }) && fallback.source_path == under(destination, &old.audio)
                            && std::fs::symlink_metadata(&fallback.source_path).is_ok_and(|metadata| metadata.is_file())
                    });
                if !verified_fallback { continue; }
            }
            let prepared = (|| -> Result<Option<PathBuf>> {
                let Some(cache) = cache else {
                    rbl_audio::compatibility::needs_conversion(&track.source_path)
                        .map_err(audio_probe_error)?;
                    return Ok(track.prepared_audio.clone());
                };
                let same_source = old.is_some_and(|old| std::fs::metadata(&track.source_path).is_ok_and(|m| source_stamp(&m) == (old.size, old.modified)))
                    && previous.as_ref().and_then(|m| m.generation.as_ref()).is_none_or(|g| g.inputs.get(&track.source_path.to_string_lossy().into_owned()).is_none_or(|r| incremental::revision(&track.source_path).is_ok_and(|now| now == *r)));
                let conversion = if let Some(target) = compatibility {
                    let properties = cache.properties(&track.source_path)?;
                    (!properties.compatible).then(|| properties.target(target.audio()))
                } else { None };
                if old.is_some() && !same_source { let _ = cache.properties(&track.source_path)?; }
                let same_profile = old.is_some_and(|old| old.conversion == conversion.map_or_else(String::new, rbl_audio::compatibility::Target::profile));
                if (same_source || source_contents_unchanged.contains(&track_key(track.id, &track.source_path.to_string_lossy()))) && same_profile { return Ok(None); }
                // Preparation only determines the profile. Conversion happens
                // while staging this track, so the cache never holds a whole
                // selected batch of converted audio awaiting publication.
                Ok(None)
            })();
            match prepared {
                Ok(path) => track.prepared_audio = path,
                Err(ExportError::Cancelled) => return Err(ExportError::Cancelled),
                Err(ExportError::Io(error)) if matches!(error.kind(), std::io::ErrorKind::StorageFull | std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem | std::io::ErrorKind::NotADirectory | std::io::ErrorKind::AlreadyExists) && std::fs::File::open(&track.source_path).is_ok() => {
                    track.cache_bypass = true;
                }
                Err(error) => {
                    if let Some(fallback) = track.fallback.take().filter(|t| t.source_path.is_file()) {
                        if let Some(receipt) = old.filter(|_| cache.is_none()) {
                            full_source_hashes.insert(fallback.source_path.clone(), receipt.audio_hash);
                        }
                        let id = track.id;
                        let master_origin = track.master_origin;
                        *track = *fallback;
                        track.id = id;
                        track.master_origin = master_origin;
                        track.source_unavailable = true;
                        track.retained_reason = Some(error.to_string());
                        if let Some(device) = &mut track.device { device.preserve = true; device.master_db_id = db_id; device.master_content_id = id; device.exported = old.is_some_and(|c| c.preserved != Some(true)); }
                    } else {
                        match error {
                            ExportError::Io(error) => {
                                let on_destination = prepared_audio::source_is_destination(destination, &track.source_path);
                                if old.is_some() || (on_destination && (is_usb_media_io(&error) || is_device_gone(&error))) {
                                    return Err(prepared_audio::source_io_error(error, on_destination));
                                }
                                track.preparation_error = Some(error.to_string());
                            }
                            error @ ExportError::Conflict(_) if old.is_some() => return Err(error),
                            error => track.preparation_error = Some(error.to_string()),
                        }
                    }
                }
            }
        }
    }
    let tracks = tracks.as_slice();
    let has_source_owner = sync.is_some_and(|source| source.db_id != 0 || source.cloud_db_id != 0);
    let carry_device_my_tags = my_tags.is_empty() && !has_source_owner && my_tag_master_db_id_override.is_none();
    let master_db_id = my_tag_master_db_id_override.unwrap_or_else(|| {
        if carry_device_my_tags {
            before.my_tag_owner.unwrap_or_default()
        } else {
            my_tag_master_db_id(sync)
        }
    });
    let merged_tags = snapshot::merge_my_tags(&before.my_tags, my_tags);
    let my_tags = merged_tags.as_slice();
    let playlists = playlists.as_slice();
    let playlist_ids = playlist_ids(playlists, previous.as_ref())?;
    let ids = assign_ids(tracks, previous.as_ref());
    if ids.iter().collect::<BTreeSet<_>>().len() != ids.len() || playlists.iter().any(|p| p.track_indices.iter().any(|i| *i >= tracks.len()) || (p.folder && !p.track_indices.is_empty())) {
        return Err(ExportError::Conflict("Duplicate tracks or invalid playlist membership".into()));
    }
    // Before anything is copied: a player's cue on a track this sync takes
    // off the stick stops it, and should at once rather than after every
    // copy. The same check runs again on what was written.
    let planned_ids = ids.iter().copied().collect();
    before.check_removed_cues(previous.as_ref(), &planned_ids, &[])?;
    analysis_cues::check_removed(destination, previous.as_ref(), &before, &planned_ids, &trusted)?;
    // Entries are taken out as they are matched; whatever is left at the end
    // is what the selection no longer holds.
    let mut stale: BTreeMap<String, &ManifestTrack> = previous
        .as_ref()
        .map(|m| m.tracks.iter().map(|entry| (entry.key(), entry)).collect())
        .unwrap_or_default();
    // A request read back from the stick names a library track by its file
    // there, so its entry is found by the stick's row instead.
    let recorded_rows: BTreeMap<u32, String> = previous.iter().filter(|_| options.request_source == RequestSource::DeviceContents)
        .flat_map(|m| &m.tracks).filter(|entry| entry.library_id != 0)
        .map(|entry| (entry.export_id, entry.key())).collect();

    let mut report = ExportReport::default();
    // Tracks this sync goes on without. Their sources are not published, so a
    // later change to one cannot make the published generation stale.
    let mut left_out: BTreeSet<usize> = BTreeSet::new();
    let mut analysis_recipes = BTreeMap::new();
    let mut analysis_cue_receipts = BTreeMap::new();
    let mut artwork_recipes = BTreeMap::new();
    let mut obsolete = Vec::new();
    let mut moved_audio = Vec::new();
    let mut relocated_sources = BTreeSet::new();
    let mut artists = Intern::default();
    let mut albums = Intern::default();
    let mut genres = Intern::default();
    let mut labels = Intern::default();
    let mut keys = Intern::default();
    // Artwork by where it comes from: two tracks of one album share one
    // image, and the stick carries it once.
    let mut retained_artwork = RetainedArtwork {
        playlists: retained_playlist_artwork(destination, &before, playlists, &mut report.warnings)?,
        albums: retained_album_artwork(destination, &before, tracks, &ids, &mut report.warnings)?,
        banks: retained_bank_artwork(destination, &before.hot_cue_banks)?,
    };
    let mut artwork = Intern::default();
    let mut protected_artwork = BTreeSet::new();
    for path in retained_artwork.paths() {
        let id = artwork_id_from_path(path);
        if id != 0 && artwork_names(id).iter().any(|(name, _)| {
            let generated = name.replacen("/PIONEER/", &format!("/{root_name}/"), 1);
            path_key(generated.trim_start_matches('/')) == path_key(path.trim_start_matches('/'))
        }) {
            artwork.keep(&under(destination, path).to_string_lossy(), id);
            protected_artwork.insert(id);
        }
    }
    // Reconciled tracks may still refer to all four files of an existing
    // cover even when the stick has no prior sync receipt.
    let mut carried_artwork = BTreeMap::new();
    for track in tracks.iter().filter(|t| t.device.as_ref().is_some_and(|d| d.preserve)) {
        if let Some(image) = track.artwork.as_deref().filter(|p| p.is_file()) {
            if let Some(id) = device_artwork_id(destination, root_name, image) {
                artwork.keep(&image.to_string_lossy(), id);
                carried_artwork.insert(image, id);
            }
        }
    }
    let mut shared_artwork = BTreeMap::new();
    for track in tracks.iter().filter(|t| t.device.as_ref().is_some_and(|d| !d.preserve)) {
        let Some(image) = track.artwork.as_deref().filter(|p| p.is_file()) else { continue };
        if shared_artwork.contains_key(image) { continue; }
        let Some(carried) = track.fallback.as_ref().and_then(|t| t.artwork.as_deref()) else { continue };
        let Some(&id) = carried_artwork.get(carried) else { continue };
        if cancelled() { return Err(ExportError::Cancelled); }
        if artwork_matches(destination, root_name, id, image)? {
            shared_artwork.insert(image, id);
        }
    }
    // A cover keeps the id it had on the stick. Numbered afresh, one new
    // cover early in the selection moved every later one to another file,
    // and a sync of a few tracks rewrote the whole library's artwork (#626).
    for track in tracks {
        let key = track_key(track.id, &track.source_path.to_string_lossy());
        // Only an image the loop below will write, or its id stays held by a
        // cover the stick no longer gets.
        if let (Some(image), Some(entry)) = (track.artwork.as_deref().filter(|p| p.is_file()), stale.get(&key)) {
            if !shared_artwork.contains_key(image) && !carried_artwork.contains_key(image) {
                artwork.keep(&image.to_string_lossy(), artwork_id_from_path(&entry.artwork));
            }
        }
    }

    let mut track_rows: Vec<Vec<u8>> = Vec::with_capacity(tracks.len());
    let mut one_library_tracks: Vec<OneLibraryTrack> = Vec::with_capacity(tracks.len());
    // Indexed by position in `tracks`, so a skipped track does not shift the
    // ones after it out from under the playlists.
    let mut export_ids: Vec<Option<u32>> = vec![None; tracks.len()];
    let mut recorded: Vec<ManifestTrack> = Vec::with_capacity(tracks.len());
    let interns = Interns {
        artists: &mut artists,
        albums: &mut albums,
        genres: &mut genres,
        labels: &mut labels,
        keys: &mut keys,
    };

    let previous_in_place = previous_in_place(destination, previous.as_ref());
    let in_place_paths = in_place_paths(destination, tracks, &previous_in_place);
    let adopted_paths = adopted_paths(destination, tracks, previous.as_ref(), &in_place_paths, db_id, progress, cancelled)?;
    // An adopted copy keeps its place as a library file on the stick does:
    // never renamed, and nothing else copied over it.
    let kept_paths: Vec<Option<String>> = in_place_paths.iter().zip(&adopted_paths).map(|(a, b)| a.clone().or_else(|| b.clone())).collect();
    let layouts = layouts(destination, tracks, &ids, root_name, previous.as_ref(), &kept_paths, &previous_in_place)?;
    // Losing access to a selected source must never delete its good USB copy.
    // A track only carried from the stick has no other source; its missing
    // audio is the stick's own state, kept below as it is.
    let mut deletions = Vec::new();
    // Audio a carried track names that was already missing from the stick
    // before this export: the databases keep naming it, as they did.
    let mut absent_audio: BTreeSet<String> = BTreeSet::new();
    let audio_plan = prepared_audio::batch(destination, tracks, &ids, layouts, &previous_in_place, previous.as_ref(), root_name,
        &in_place_paths, &adopted_paths, compatibility, cache, &source_contents_unchanged, &inspected_source_hashes,
        xdj_r1_support, cancelled, &mut |index, track| {
            publication.check_root()?;
            progress(&ExportProgress { stage: "planning", done: index, total: tracks.len(), title: track.title.clone(), unit: "tracks", ..Default::default() });
            Ok(())
        }, false)?;
    publication.check_root()?;
    if cancelled() { return Err(ExportError::Cancelled); }
    // Copies accepted outside a trusted generation keep their observed stamp
    // bound across upfront preparation, including a relocation's original.
    let mut inspected_copies = Vec::new();
    let mut required_absent = BTreeSet::new();
    for entry in &audio_plan {
        if let Ok(prepared_audio::AudioPreparation::Ready(audio)) = entry {
            let moved_from = stale.get(&audio.key).map_or("", |old| old.audio.as_str());
            for (path, stamp) in [(audio.placement.place.audio.as_str(), audio.inspected_copy_stamp), (moved_from, audio.moved_copy_stamp)] {
                if let Some(stamp) = stamp.filter(|_| !trusted.contains(path.trim_start_matches('/'))) {
                    inspected_copies.push((path.to_owned(), stamp));
                }
            }
        }
    }
    let allocation_unit = plan::allocation_unit(destination);
    let overlap_space = prepared_audio::overlap_space(destination, previous.as_ref(), &audio_plan, &trusted, allocation_unit)?;
    prepared_audio::preflight(&audio_plan, plan.peak_bytes, plan.overlap_bytes, overlap_space, plan.unknown_size, allocation_unit,
        || fs2::available_space(destination))?;
    for (index, (track, audio)) in tracks.iter().zip(audio_plan).enumerate() {
        // Reported before the track is dealt with, so a skip reports too:
        // whatever happens below, the count moves on by one.
        publication.check_root()?;
        progress(&ExportProgress { stage: "checking", done: index, total: tracks.len(), title: track.title.clone(), unit: "tracks", reused: report.reused, copied: report.tracks_added + report.tracks_updated, converted: report.converted, ..Default::default() });
        if cancelled() { return Err(ExportError::Cancelled); }
        if let Some(error) = &track.preparation_error {
            fail_track(&mut report, track, error);
            left_out.insert(index);
            continue;
        }
        if track.source_unavailable {
            report.kept_existing += 1;
            report.warnings.push(ExportWarning { track_id: track.id, title: track.title.clone(), reason: if track.retained_reason.is_some() { "update-failed" } else { "source-unavailable" }.into(), detail: track.retained_reason.clone() });
        }
        let export_id = ids.get(index).copied().unwrap_or(0);
        let source = track.source_path.to_string_lossy().into_owned();
        let key = track_key(track.id, &source);
        let prepared_audio::ReadyAudio { placement: prepared_audio::PreparedAudio { place, size, modified, absent, conversion, expected_absent },
            in_place, adopted, retained_audio, moved, moved_copy_stamp, source_receipt_matches, copy_now, source_hash,
            existing_audio_hash, unchanged, .. } = match audio? {
            prepared_audio::AudioPreparation::Missing => { report.skipped.push(track.title.clone()); continue; }
            prepared_audio::AudioPreparation::Failed(error) => { fail_track(&mut report, track, &error); left_out.insert(index); continue; }
            prepared_audio::AudioPreparation::Ready(ready) => ready,
        };
        let preserved = track.device.as_ref().is_some_and(|d| d.preserve);
        if absent { absent_audio.insert(path_key(&place.audio)); }
        let profile = conversion.map_or_else(String::new, rbl_audio::compatibility::Target::profile);
        let audio_dest = under(destination, &place.audio);
        let moved = stale.get(&key).copied().filter(|_| moved);
        if let Some(old) = moved {
            let from = PathBuf::from(old.audio.trim_start_matches('/'));
            let to = PathBuf::from(place.audio.trim_start_matches('/'));
            publication.stage_move(&from, &to)?;
            relocated_sources.insert(from.to_string_lossy().into_owned());
            moved_audio.push(to);
        }
        let recorded_row = recorded_rows.get(&export_id).filter(|row| preserved
            && stale.get(*row).is_some_and(|old| path_key(&old.audio) == path_key(&place.audio)));
        let carried = stale.remove(&key).or_else(|| stale.remove(recorded_row?));
        if carried.is_none() && !absent && !adopted { report.tracks_added += 1; }

        let output_size;
        let copied_hash = std::cell::Cell::new(None);
        if absent {
            output_size = size;
        } else if retained_audio || moved.is_some() {
            // A relocated compatibility copy has the size we verified on
            // the device, which may differ from its input file.
            output_size = moved.and(moved_copy_stamp).map_or(size, |stamp| stamp.0);
            report.reused += 1;
            report.bytes_reused += output_size;
        } else if in_place {
            output_size = size;
            report.reused += 1;
            report.in_place += 1;
            report.bytes_reused += size;
        } else if adopted {
            output_size = size;
            report.reused += 1;
            report.bytes_reused += size;
        } else if unchanged {
            output_size = std::fs::metadata(&audio_dest)?.len();
            report.reused += 1;
            report.bytes_reused += output_size;
        } else {
            if carried.is_some() { report.tracks_updated += 1; }
            progress(&ExportProgress { stage: "copying", done: index, total: tracks.len(), title: track.title.clone(), unit: "tracks", ..Default::default() });
            let audio_dest = under(publication.stage(), &place.audio);
            if let Some(parent) = audio_dest.parent() {
                std::fs::create_dir_all(parent).map_err(context(format!("Could not create the folder for '{}'", track.title)))?;
            }
            let written = if let Some(target) = conversion {
                report.converted += 1;
                let write_direct = |progress: &mut dyn FnMut(&ExportProgress)| {
                    stage_direct_conversion(track, destination, &audio_dest, target, carried.is_some(), &mut |done, total| {
                        progress(&ExportProgress { stage: "converting", done: usize::try_from(done).unwrap_or(usize::MAX), total: total.and_then(|n| usize::try_from(n).ok()).unwrap_or(usize::from(track.duration_sec) * 1000), title: track.title.clone(), unit: "milliseconds", reused: report.reused, converted: report.converted, tracks_done: index, tracks_total: tracks.len(), ..Default::default() });
                        !cancelled()
                    })
                };
                if let Some(cache) = cache.filter(|_| !track.cache_bypass) {
                    let shared_progress = std::cell::RefCell::new(&mut *progress);
                    let fat_refusal = std::cell::Cell::new(None);
                    let prepared = cache.with_converted(&track.source_path, target, &mut |done, total| {
                        (*shared_progress.borrow_mut())(&ExportProgress { stage: "converting", done: usize::try_from(done).unwrap_or(usize::MAX), total: total.and_then(|n| usize::try_from(n).ok()).unwrap_or(usize::from(track.duration_sec) * 1000), title: track.title.clone(), unit: "milliseconds", reused: report.reused, converted: report.converted, tracks_done: index, tracks_total: tracks.len(), ..Default::default() });
                    }, cancelled, |path, size, _| {
                        // Shown to fit before the sync began; a conversion
                        // remade since stops the sync before it is copied.
                        let size = std::fs::metadata(path).map_or(size, |meta| meta.len());
                        if let Err(error) = fat_limit::refuse_converted(destination, &track.title, size) {
                            fat_refusal.set(Some(error));
                            return Ok(Err(CopyIoError::Destination(std::io::Error::other("over the destination's file size limit"))));
                        }
                        Ok(copy_data_observed(path, &audio_dest, false, &mut |done, total| {
                            (*shared_progress.borrow_mut())(&ExportProgress { stage: "copying", done: 0, total: 0, title: track.title.clone(), unit: "bytes", bytes_done: done, bytes_total: total, reused: report.reused, copied: report.tracks_added + report.tracks_updated, converted: report.converted, tracks_done: index, tracks_total: tracks.len() });
                            !cancelled()
                        }))
                    });
                    // A file the stick cannot hold stops the sync; it is
                    // never a track to leave out.
                    if let Some(refusal) = fat_refusal.take() { return Err(refusal); }
                    // Cache preparation can read the original from this stick.
                    // Reading the prepared cache file is a separate operation.
                    let copied = match prepared {
                        Ok(Ok((bytes, hash))) => {
                            copied_hash.set(Some(hash));
                            Ok(bytes)
                        }
                        Ok(Err(CopyIoError::Destination(error))) if is_usb_media_io(&error) => return Err(error.into()),
                        Ok(Err(CopyIoError::Destination(error))) if is_device_gone(&error) => return Err(ExportError::DeviceGone),
                        Err(ExportError::AudioSourceIo(error)) if destination_audio_read_failed(destination, &track.source_path, &error) => {
                            return Err(prepared_audio::source_io_error(error, true));
                        }
                        Ok(Err(CopyIoError::Source(error))) | Err(ExportError::Io(error)) => Err(ExportError::AudioSourceIo(error)),
                        Ok(Err(error)) => Err(error.into_io().into()),
                        Err(error) => Err(error),
                    };
                    match copied {
                        Ok(bytes) => Ok(bytes),
                        Err(ExportError::Cancelled) => return Err(ExportError::Cancelled),
                        Err(ExportError::Io(error) | ExportError::AudioSourceIo(error)) if !audio_dest.exists() && matches!(error.kind(), std::io::ErrorKind::StorageFull | std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem | std::io::ErrorKind::NotADirectory | std::io::ErrorKind::AlreadyExists) => {
                            // An unwritable/full internal cache or a single
                            // conversion above its 2 GiB cap uses the
                            // destination stage instead.
                            write_direct(progress)?
                        }
                        Err(error @ ExportError::AudioSourceIo(_)) if carried.is_some() => return Err(ExportError::naming_source(error, track)),
                        Err(ExportError::Io(error) | ExportError::AudioSourceIo(error)) if error.kind() == std::io::ErrorKind::StorageFull => Err(error),
                        Err(e) => Err(std::io::Error::other(e.to_string())),
                    }
                } else {
                    write_direct(progress)?
                }
            } else {
                let copied = copy_data_observed(&track.source_path, &audio_dest, false, &mut |done, total| {
                    progress(&ExportProgress { stage: "copying", done: 0, total: 0, title: track.title.clone(), unit: "bytes", bytes_done: done, bytes_total: total, reused: report.reused, copied: report.tracks_added + report.tracks_updated, converted: report.converted, tracks_done: index, tracks_total: tracks.len() });
                    !cancelled()
                });
                match copied {
                    Ok((bytes, hash)) => {
                        copied_hash.set(Some(hash));
                        Ok(bytes)
                    }
                    Err(_) if cancelled() => return Err(ExportError::Cancelled),
                    Err(CopyIoError::Destination(error)) if is_usb_media_io(&error) => return Err(error.into()),
                    Err(CopyIoError::Destination(error)) if is_device_gone(&error) => return Err(ExportError::DeviceGone),
                    Err(CopyIoError::Source(error)) if destination_audio_read_failed(destination, &track.source_path, &error) => {
                        return Err(prepared_audio::source_io_error(error, true));
                    }
                    Err(CopyIoError::Source(error)) if carried.is_some()
                        || error.kind() == std::io::ErrorKind::StorageFull => return Err(ExportError::unreadable_source(track, error)),
                    Err(error) => Err(error.into_io()),
                }
            };
            match written {
                Ok(bytes) => {
                    if expected_absent {
                        required_absent.insert(PathBuf::from(place.audio.trim_start_matches('/')));
                    }
                    output_size = bytes;
                    report.bytes_copied += bytes;
                }
                Err(_) if cancelled() => return Err(ExportError::Cancelled),
                Err(e) if e.kind() == std::io::ErrorKind::StorageFull || carried.is_some() => return Err(e.into()),
                Err(e) => {
                    if conversion.is_some() { report.converted = report.converted.saturating_sub(1); }
                    // One bad file must not stop the sync. Take back what this
                    // track had counted, leave any earlier copy to be handled
                    // as for a track that is no longer selected, and go on.
                    let _ = std::fs::remove_file(&audio_dest);
                    if carried.is_some() { report.tracks_updated -= 1; } else { report.tracks_added -= 1; }
                    if let Some(c) = carried { stale.insert(key, c); }
                    fail_track(&mut report, track, &format!("Could not copy it to the USB: {e}"));
                    left_out.insert(index);
                    continue;
                }
            }
        }

        // Renaming an artist moves the file; the copy under the old name would
        // otherwise sit on the stick forever, unreferenced.
        if let Some(c) = carried {
            // A file that was the library's own is never ours to delete.
            if c.audio != place.audio && !owns_library_file(destination, c) && !same_file(&under(destination, &c.audio), &audio_dest) {
                obsolete.push((c.audio.clone(), false));
            }
            if c.anlz_dir != place.anlz_dir {
                obsolete.push((c.anlz_dir.clone(), true));
            }
        }

        let recipe = incremental::analysis_recipe(track, &place.audio)?;
        analysis_recipes.insert(key.clone(), recipe.clone());
        let comparison_recipe = if source_contents_unchanged.contains(&key) {
            previous.as_ref().and_then(|m| m.generation.as_ref()).and_then(|g| g.inputs.get(&source))
                .map_or_else(|| Ok(recipe.clone()), |revision| incremental::analysis_recipe_with_revision(track, &place.audio, revision))?
        } else { recipe.clone() };
        let mut analysis_reused = carried.filter(|c| c.anlz_dir == place.anlz_dir)
            .filter(|c| previous.as_ref().and_then(|m| m.generation.as_ref())
                .is_some_and(|g| g.transform_version == incremental::TRANSFORM_VERSION
                    && !g.has_source_analysis_warning(track.id)
                    && g.analysis_recipes.get(&key) == Some(&comparison_recipe))
                && c.analysis_extensions.iter().all(|e| trusted.contains(&format!("{}/ANLZ0000.{e}", c.anlz_dir.trim_start_matches('/')))));
        let mut hydrated = track.clone();
        let source_changed = !source_receipt_matches && !source_contents_unchanged.contains(&key) && !track.source_unavailable && !preserved;
        let content_hashes = carried.map(|c| {
            let old_hash = if c.conversion.is_empty() { c.audio_hash } else { c.conversion_source_hash };
            let now = if conversion.is_some() { Some(source_hash) } else { copied_hash.get() };
            (old_hash, now)
        });
        let content_changed = source_changed && content_hashes.is_some_and(|(old, now)| now.is_none_or(|now| old == 0 || old != now));
        let proven_content_change = source_changed && content_hashes.is_some_and(|(old, now)| old != 0 && now.is_some_and(|now| old != now));
        // Only a rebuilt database needs codec refinement. The receipt no-op
        // returned before this loop; conversion's final filename stays authoritative.
        let classify_mp4 = rbl_pdb::rows::audio_file_type(&place.file_name) == 4
            && !track.source_unavailable && (source_changed || track.metadata.audio_file_type != Some(6));
        let properties = if content_changed || classify_mp4 {
            match cache.map_or_else(|| rbl_audio::compatibility::inspect(&track.source_path).map_err(|e| std::io::Error::other(e.to_string()).into()), |cache| cache.properties(&track.source_path)) {
                Ok(properties) => Some(properties),
                Err(error @ ExportError::Conflict(_)) => return Err(error),
                Err(_) => None, // Keep the existing metadata fallback for unreadable properties.
            }
        } else { None };
        if classify_mp4 {
            match properties.as_ref().and_then(|properties| properties.mp4_file_type) {
                Some(6) => hydrated.metadata.audio_file_type = Some(6),
                Some(4) => hydrated.metadata.audio_file_type = None,
                // An uncertain read cannot attach an obsolete codec to proven
                // replacement bytes. Unknown/equal content keeps its known type.
                _ if proven_content_change => hydrated.metadata.audio_file_type = None,
                _ => {}
            }
        }
        if let Some(properties) = properties.filter(|_| content_changed) {
            if let Some(rate) = properties.sample_rate.filter(|r| *r > 0) {
                hydrated.sample_rate = rate;
                if let Some(frames) = properties.frames {
                    hydrated.duration_sec = recopy_duration(frames, rate, track.duration_sec, properties.mp3_gapless, conversion.is_some());
                }
            }
            if let Some(depth) = properties.bit_depth { hydrated.metadata.bit_depth = u16::try_from(depth).unwrap_or(0); }
        }
        let analysis_not_updated = track.analysis_source.as_ref().is_some_and(|base| previous.as_ref().and_then(|m| m.generation.as_ref()).is_some_and(|g| {
            incremental::analysis_paths(base).iter().all(|(_, path)| {
                g.inputs.get(&path.to_string_lossy().into_owned()).is_some_and(|old| incremental::revision(path).is_ok_and(|now| now == *old))
            })
        }));
        if content_changed && analysis_not_updated { analysis_reused = None; }
        hydrated.analysis = if content_changed && analysis_not_updated {
            report.warnings.push(ExportWarning { track_id: track.id, title: track.title.clone(), reason: "analysis-stale".into(), detail: None });
            hydrated.cues = Some(Vec::new());
            hydrated.metadata.analysed = 0;
            Vec::new()
        } else if let Some(c) = analysis_reused {
            c.analysis_extensions.iter().map(|e| (e.clone(), Vec::new())).collect()
        } else {
            let loaded = incremental::load_source_analysis(track);
            let missing = track.analysis_source.as_ref().is_some_and(|p| !p.is_file());
            let partial = loaded.as_ref().is_ok_and(incremental::SourceAnalysis::is_partial);
            if missing || partial || loaded.is_err() {
                let retained = carried.filter(|c| (unchanged || retained_audio || in_place || adopted || moved.is_some())
                    && (!partial || !content_changed) && !c.anlz_dir.is_empty())
                    .map(|c| {
                        let has_receipts = c.analysis_extensions.iter().all(|e| {
                            trusted.contains(&format!("{}/ANLZ0000.{e}", c.anlz_dir.trim_start_matches('/')))
                        });
                        (c, has_receipts)
                    });
                let (kept, is_kept) = match retained {
                    Some((c, has_receipts)) if !partial || (has_receipts && !c.analysis_extensions.is_empty()) => {
                        // A retained manifest can name an analysis directory
                        // that is not the database's current one. Validate
                        // every companion before load_analysis reads any of
                        // them, including optional EXT and 2EX files.
                        let fallback_base = checked_under(destination, &format!("{}/ANLZ0000.DAT", c.anlz_dir))?;
                        for extension in ["EXT", "2EX"] {
                            checked_under(destination, &format!("{}/ANLZ0000.{extension}", c.anlz_dir))?;
                        }
                        let fallback = SourceTrack { analysis_source: Some(fallback_base), ..Default::default() };
                        if has_receipts {
                            let loaded = incremental::load_analysis(&fallback);
                            let kept = if partial { loaded.unwrap_or_default() } else { loaded? };
                            if partial && kept.iter().any(|(ext, _)| !c.analysis_extensions.contains(ext)) {
                                (Vec::new(), false)
                            } else {
                                (kept, true)
                            }
                        } else {
                            // Changed since the last sync, most likely by a
                            // player's cue or grid edit. The library has no
                            // analysis to replace it with, so dropping it
                            // would delete the track's waveforms, beat grid
                            // and cues from the stick for nothing (#522).
                            // Keep it whenever it still reads as analysis;
                            // the library's cues, if any, still go over it
                            // below.
                            let kept = incremental::load_analysis(&fallback).unwrap_or_default();
                            let is_kept = !kept.is_empty();
                            (kept, is_kept)
                        }
                    }
                    _ => (Vec::new(), false),
                };
                let detail = match &loaded {
                    Ok(analysis) => analysis.diagnostic(),
                    Err(error) => Some(error.to_string()),
                };
                // The same audio can be reanalyzed. An old complete bundle
                // may stand in only when all readable, newly rendered source
                // files match. Never mix incompatible revisions or use edits
                // that cannot be tied to our published bytes.
                let (files, reason) = match loaded {
                    Ok(analysis) if partial && !missing => {
                        let matches = analysis.fallback_has_all_extensions(&kept)
                            && analysis.files.iter().try_fold(true, |matches, (ext, bytes)| {
                                if !matches { return Ok::<_, std::io::Error>(false); }
                                let expected = render_export_analysis(track, &place.audio, conversion.is_some(), ext, bytes)?;
                                Ok(kept.iter().any(|(old_ext, old_bytes)| old_ext == ext && old_bytes == &expected))
                            })?;
                        if matches { (kept, "analysis-kept") } else { (analysis.files, "analysis-partial") }
                    }
                    _ if is_kept => (kept, "analysis-kept"),
                    _ => (kept, "analysis-unavailable"),
                };
                report.warnings.push(ExportWarning { track_id: track.id, title: track.title.clone(),
                    reason: reason.into(), detail });
                files
            } else { loaded?.files }
        };
        let track = &hydrated;
        // The DAT is required for a verified analysis reference. Clearing a
        // carried reference with an unusable DAT would delete its remaining
        // files. Keep the existing generation instead.
        if let Some(dat) = track.analysis_source.as_ref().filter(|path| {
            preserved && path.starts_with(destination) && track.analysis.iter().all(|(extension, _)| extension != "DAT")
        }) {
            let refusal = |reason| ExportError::Conflict(format!(
                "USB track '{}' {reason}. Restore its analysis files or re-analyze the track in rekordbox before retrying. The USB was left unchanged.",
                track.title,
            ));
            match std::fs::symlink_metadata(dat) {
                Ok(_) => return Err(refusal("has analysis files that could not be read safely")),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            for extension in ["EXT", "2EX"] {
                match std::fs::symlink_metadata(dat.with_extension(extension)) {
                    Ok(_) => return Err(refusal("is missing its analysis DAT but still has companion files")),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error.into()),
                }
            }
        }
        let exported_analysis = if analysis_reused.is_some() || track.device.as_ref().is_some_and(|d| d.preserve) { None } else {
            Some(track.analysis.iter().map(|(extension, bytes)| {
                render_export_analysis(track, &place.audio, conversion.is_some(), extension, bytes)
                    .map(|rendered| (extension.clone(), rendered))
            }).collect::<std::io::Result<Vec<_>>>()?)
        };
        let analysis = exported_analysis.as_deref().unwrap_or(&track.analysis);
        // The stick's cues and beat grid may have been edited on a player
        // since the last sync. An export goes from the computer to the USB,
        // so the library's win and replace them; bringing a player's edits
        // into the library is the import's job, chosen by the user (#439,
        // #522). This used to stop the run here, part-way through copying,
        // and asked for an import the user may not want.
        let mut analysis_hash: u64 = analysis_reused.map_or(0, |c| c.analysis);
        for (extension, bytes) in analysis.iter().filter(|_| analysis_reused.is_none()) {
            analysis_hash = analysis_hash.rotate_left(7)
                ^ manifest::hash(extension.as_bytes())
                ^ manifest::hash(bytes);
        }
        let anlz_dir = under(destination, &place.anlz_dir);
        let on_stick_equal = || analysis
            .iter()
            .all(|(extension, bytes)| std::fs::read(anlz_dir.join(format!("{}.{extension}", place.anlz_name))).is_ok_and(|b| b == *bytes));
        // A track the manifest does not know yet, such as one the stick already
        // held, keeps analysis files that already hold these bytes: replacing
        // them with the same bytes would only change their revision and make
        // the next sync read every one of them again (#823). So does a track
        // carried as the stick has it, whose analysis came from those files.
        let analysis_current = analysis_reused.is_some() || (carried
            .is_some_and(|c| c.anlz_dir == place.anlz_dir && c.analysis == analysis_hash)
            || (carried.is_none() || preserved) && !analysis.is_empty())
            && on_stick_equal();
        for extension in ["DAT", "EXT", "2EX"] {
            if !track.analysis.iter().any(|(e, _)| e == extension) && anlz_dir.join(format!("{}.{extension}", place.anlz_name)).exists() {
                deletions.push(PathBuf::from(format!("{}/{}.{extension}", place.anlz_dir.trim_start_matches('/'), place.anlz_name)));
            }
        }
        if !track.analysis.is_empty() && !analysis_current {
            let anlz_dir = under(publication.stage(), &place.anlz_dir);
            let failed = context(format!("Could not write the analysis of '{}'", track.title));
            std::fs::create_dir_all(&anlz_dir).map_err(&failed)?;
            for (extension, bytes) in analysis {
                std::fs::write(anlz_dir.join(format!("{}.{extension}", place.anlz_name)), bytes).map_err(&failed)?;
                report.analysis_files += 1;
            }
        }
        // The path the databases carry, whether or not the file was written
        // this run.
        let analyze_path = if track.analysis.iter().any(|(e, _)| e.eq_ignore_ascii_case("DAT")) {
            format!("{}/{}.DAT", place.anlz_dir, place.anlz_name)
        } else {
            String::new()
        };

        // The artwork, written once per image: a second track of the same
        // album finds its id already taken and its files already there.
        let artwork_id = match track.artwork.as_deref().filter(|p| p.is_file()) {
            Some(image) if shared_artwork.contains_key(image) => shared_artwork[image],
            Some(image) => {
                let carried_id = carried_artwork.get(image).copied();
                let id = carried_id.unwrap_or_else(|| artwork.id(&image.to_string_lossy()));
                let mut variants = Vec::with_capacity(4);
                for (name, medium) in artwork_names(id) {
                    let name = name.replacen("/PIONEER/", &format!("/{root_name}/"), 1);
                    let source = if carried_id.is_some() {
                        let existing = checked_under(destination, &name)?;
                        if existing.is_file() { existing } else { artwork_source(image, medium) }
                    } else {
                        artwork_source(image, medium)
                    };
                    variants.push((name, source));
                }
                let stamp = incremental::digest(&variants.iter().map(|(_, source)| {
                    Ok((source, incremental::revision(source)?))
                }).collect::<std::io::Result<Vec<_>>>()?)?;
                let art_key = format!("{root_name}/Artwork/{id}");
                let reuse = previous.as_ref().and_then(|m| m.generation.as_ref())
                    .is_some_and(|g| g.artwork_recipes.get(&art_key) == Some(&stamp))
                    && variants.iter().all(|(name, _)| trusted.contains(name.trim_start_matches('/')));
                if !reuse { report.artwork_files += write_artwork(publication.stage(), destination, &variants)?; }
                artwork_recipes.insert(art_key, stamp);
                id
            }
            None => 0,
        };

        // An adopted file is not read: on a stick of music that would be
        // every byte of it, every sync, to protect nothing we wrote.
        let audio_hash = if retained_audio || moved.is_some() {
            carried.map_or(0, |c| c.audio_hash)
        } else if in_place {
            0
        } else if adopted {
            // Adoption already proved byte equality. Record the source hash
            // and destination stamp so later syncs can avoid that full read.
            file_hash_cancellable(&track.source_path, cancelled)?
        } else if unchanged {
            existing_audio_hash.map_or_else(|| file_hash_cancellable(&audio_dest, cancelled), Ok)?
        } else {
            copied_hash.get().map_or_else(|| file_hash_cancellable(&under(publication.stage(), &place.audio), cancelled), Ok)?
        };
        // Publication renames the staged copy into place, which keeps its
        // size and time, so the staged file's stamp is the published one's.
        let recorded_stamp = if in_place {
            None
        } else if let Some(old) = moved {
            copy_stamp(&under(destination, &old.audio))?
        } else if adopted || retained_audio {
            copy_stamp(&audio_dest)?
        } else if unchanged {
            copy_now
        } else {
            copy_stamp(&under(publication.stage(), &place.audio))?
        };
        // The record names a track's analysis by its directory, as
        // `ANLZ0000` there. A stick's track in another slot is rekordbox's
        // to keep, so the record names none for it rather than the files
        // of the track in `ANLZ0000`; its analysis is read back each sync.
        let in_slot = place.anlz_name != ANLZ_NAME;
        if !in_slot {
            for (extension, bytes) in analysis {
                let relative = format!("{}/ANLZ0000.{extension}", place.anlz_dir.trim_start_matches('/'));
                let cues = if analysis_reused.is_some() {
                    previous.as_ref().and_then(|manifest| manifest.generation.as_ref())
                        .and_then(|generation| generation.analysis_cues.get(&relative)).cloned()
                } else {
                    analysis_cues::fingerprints(bytes)
                };
                if let Some(cues) = cues {
                    analysis_cue_receipts.insert(relative, cues);
                }
            }
        }
        recorded.push(ManifestTrack {
            analysis_hashes: if in_slot { BTreeMap::new() } else { analysis_reused.map_or_else(|| analysis.iter().map(|(e, b)| (e.clone(), manifest::hash(b))).collect(), |c| c.analysis_hashes.clone()) },
            analysis_extensions: if in_slot { Vec::new() } else { analysis.iter().map(|(e, _)| e.clone()).collect() },
            export_id,
            library_id: track.id,
            collection_rating: requested_ratings.get(&track.id).copied().filter(|_| !preserved && !track.source_unavailable)
                .or_else(|| carried.filter(|old| old.export_id == export_id).and_then(|old| old.collection_rating)),
            source: if track.source_unavailable { carried.map_or(source.clone(), |c| c.source.clone()) } else { source },
            audio: place.audio.clone(),
            anlz_dir: if track.analysis.is_empty() || in_slot { String::new() } else { place.anlz_dir.clone() },
            size: if track.source_unavailable { carried.map_or(size, |old| old.size) } else { size },
            modified: if track.source_unavailable { carried.map_or(modified, |old| old.modified) } else { modified },
            analysis: analysis_hash,
            artwork: if artwork_id == 0 {
                String::new()
            } else {
                artwork_path(artwork_id, "a", false).replacen("/PIONEER/", &format!("/{root_name}/"), 1)
            },
            conversion: if track.source_unavailable { carried.map_or_else(|| profile.clone(), |old| old.conversion.clone()) } else { profile.clone() },
            conversion_source_hash: if track.source_unavailable { carried.map_or(source_hash, |old| old.conversion_source_hash) } else { source_hash },
            audio_hash,
            in_place: in_place && !absent,
            preserved: Some(preserved && !track.device.as_ref().is_some_and(|d| d.exported)),
            copy_stamp: recorded_stamp,
        });

        // The same facts the pdb row carries, kept for exportLibrary.db.
        // Gathered here rather than re-derived later, so the two databases
        // cannot disagree about a path or a size.
        let mut metadata = track.metadata.clone();
        if let Some(target) = conversion { metadata.bit_depth = u16::try_from(target.bits).unwrap_or(16); }
        let mut library_id = track.device.as_ref().map_or(track.id, |d| d.master_content_id);
        let mut master_db_id = track.device.as_ref().map_or(db_id, |d| d.master_db_id);
        // Stock export and duplicate detection both prefer the collection's
        // stored origin, falling back independently for either zero field
        // (rekordbox 7.2.19 RowDataTrack master-ID getters).
        if let Some((origin_db, origin_song)) = track.master_origin {
            if origin_db != 0 {
                master_db_id = u64::from(origin_db);
            }
            if origin_song != 0 {
                library_id = u64::from(origin_song);
            }
        }
        // Rekordbox uses the collection size when matching a direct export
        // back to its source. Keep actual bytes in the separate copy receipt.
        let catalog_size = if conversion.is_some() { output_size }
            else if track.file_size > 0 { track.file_size }
            else { size };
        let rating = player_ratings.get(&export_id).map_or(track.rating, |rating| rating.stars);
        one_library_tracks.push(OneLibraryTrack {
            metadata,
            cues: track.cues.clone(),
            year: track.year, release_date: track.release_date.clone(),
            bitrate: if conversion.is_some() { 0 } else { track.bitrate },
            sample_rate: conversion.map_or(track.sample_rate, |target| target.rate),
            export_id,
            library_id,
            master_db_id,
            file_size: catalog_size,
            title: track.title.clone(),
            artist: track.artist.clone(),
            album: track.album.clone(),
            genre: track.genre.clone(),
            label: track.label.clone(),
            key: track.key.clone(),
            color_id: track.color_id,
            bpm_x100: track.bpm_x100,
            duration_sec: track.duration_sec,
            rating,
            comment: track.comment.clone(),
            date_added: track.date_added.clone(),
            audio_path: place.audio.clone(),
            file_name: place.file_name.clone(),
            analysis_path: analyze_path.clone(),
            image_id: artwork_id,
            my_tags: if carry_device_my_tags && track.my_tags.is_empty()
                && track.device.as_ref().is_some_and(|device| device.id == export_id)
            {
                before.tag_memberships.get(&export_id).cloned().unwrap_or_default()
            } else {
                track.my_tags.clone()
            },
        });

        track_rows.push(track_row(&TrackInput {
            audio_file_type: Some(output_audio_file_type(&place.file_name, &track.metadata)),
            hot_cue_auto_load: track.metadata.hot_cue_auto_load,
            id: export_id,
            artwork_id,
            artist_id: interns.artists.id(&track.artist),
            album_id: interns.albums.id(&track.album),
            genre_id: interns.genres.id(&track.genre),
            label_id: interns.labels.id(&track.label),
            key_id: interns.keys.id(&track.key),
            color_id: track.color_id,
            rating,
            tempo_x100: track.bpm_x100,
            duration_sec: track.duration_sec,
            year: track.year,
            bitrate: conversion.map_or(track.bitrate, rbl_audio::compatibility::Target::bitrate),
            sample_rate: conversion.map_or(track.sample_rate, |target| target.rate),
            file_size: u32::try_from(catalog_size).unwrap_or(u32::MAX),
            track_number: track.metadata.track_number,
            disc_number: track.metadata.disc_number,
            sample_depth: conversion.map_or(track.metadata.bit_depth, |target| u16::try_from(target.bits).unwrap_or(16)),
            // The same pair exportLibrary.db gets, as rekordbox writes both.
            master_db_id: u32::try_from(master_db_id).unwrap_or(0),
            master_content_id: u32::try_from(library_id).unwrap_or(0),
            play_count: u16::try_from(track.metadata.play_count).unwrap_or(u16::MAX),
            // The same contentLink exportLibrary.db gets (#640).
            content_link: track.metadata.content_link,
            isrc: track.metadata.isrc.clone(),
            title: track.title.clone(),
            filename: place.file_name,
            file_path: place.audio,
            analyze_path,
            comment: track.comment.clone(),
            date_added: track.date_added.clone(),
            date_created: track.metadata.date_created.clone(),
            release_date: track.release_date.clone(),
            ..TrackInput::default()
        }));
        if let Some(slot) = export_ids.get_mut(index) {
            *slot = Some(export_id);
        }
        report.tracks += 1;
    }

    // Whatever the previous export left that this one does not name.
    for entry in stale.values() {
        // A track the export only carried is the stick's, files and all.
        if carried_entry(destination, entry) { continue; }
        // A file that was the library's own is never ours to delete.
        if !owns_library_file(destination, entry) { obsolete.push((entry.audio.clone(), false)); }
        obsolete.push((entry.anlz_dir.clone(), true));
        report.removed += 1;
    }

    // Playlists reference export ids, so they are built after the tracks.
    let mut playlist_rows = Vec::with_capacity(playlists.len());
    let mut entry_rows = Vec::new();
    let positions = sibling_positions(playlists);
    for (i, playlist) in playlists.iter().enumerate() {
        let playlist_id = playlist_ids[i];
        playlist_rows.push(playlist_row(
            playlist_id,
            playlists.iter().position(|p| p.id != 0 && p.id == playlist.parent_id).map_or(0, |p| playlist_ids[p]),
            positions[i],
            playlist.folder,
            &playlist.name,
        ));
        let mut position: u32 = 0;
        for &track_index in &playlist.track_indices {
            let Some(Some(export_id)) = export_ids.get(track_index).copied() else { continue };
            position += 1;
            entry_rows.push(playlist_entry_row(position, export_id, playlist_id));
        }
        report.playlists += 1;
    }
    let previous_playlists: BTreeSet<u32> = before.legacy.as_ref().into_iter()
        .flat_map(|library| &library.playlists).filter(|playlist| !playlist.folder).map(|playlist| playlist.id).collect();
    let current_playlists: BTreeSet<u32> = playlists.iter().zip(&playlist_ids)
        .filter(|(playlist, _)| !playlist.folder).map(|(_, id)| *id).collect();
    report.playlists_added = current_playlists.difference(&previous_playlists).count();
    report.playlists_removed = previous_playlists.difference(&current_playlists).count();

    // Carry device colour labels into both database formats.
    let existing_database = db_dir.join("exportLibrary.db");
    let settings = if existing_database.exists() {
        Some(snapshot::read_stick_settings(&existing_database)?)
    } else { legacy_menus::read(&db_dir.join("export.pdb"), defaults)? };
    // The artwork table names the small image of each; a player derives the
    // others from the same name [ASSUME: what the `artwork` row of a
    // rekordbox export names, of the four files it writes per image].
    let track_artwork: BTreeSet<_> = one_library_tracks.iter().map(|track| track.image_id).collect();
    let artwork_paths: Vec<(u32, String)> = artwork.entries().filter(|(id, _)| track_artwork.contains(id))
        .map(|(id, _)| (id, artwork_path(id, "a", false).replacen("/PIONEER/", &format!("/{root_name}/"), 1))).collect();
    let artwork_rows: Vec<Vec<u8>> = artwork_paths.iter().map(|(id, path)| artwork_row(*id, path)).collect();

    // A DeviceSQL row has to fit on one page. Without this check the page
    // builder cuts the row off and the stick's export.pdb is corrupt, which
    // verification reports only as the two databases disagreeing.
    let limit = rbl_pdb::build::max_row_len(PAGE_SIZE);
    if let Some((row, track)) = track_rows.iter().zip(&one_library_tracks).find(|(row, _)| row.len() > limit) {
        return Err(ExportError::Conflict(format!(
            "'{}' has more text in its title, comment and other tags than export.pdb can hold for one track ({} bytes; at most {limit}). Shorten them and sync again; the USB was left as it was.",
            track.title,
            row.len()
        )));
    }
    let genre_rows: Vec<_> = genres.entries().map(|(id, n)| simple_named_row(id, n)).collect();
    let artist_rows: Vec<_> = artists.entries().map(|(id, n)| artist_row(id, n)).collect();
    let album_rows: Vec<_> = albums.entries().map(|(id, n)| album_row(id, 0, n)).collect();
    let label_rows: Vec<_> = labels.entries().map(|(id, n)| simple_named_row(id, n)).collect();
    let key_rows: Vec<_> = keys.entries().map(|(id, n)| key_row(id, n)).collect();
    for (kind, names, rows) in [
        ("genre", &genres, &genre_rows), ("artist", &artists, &artist_rows), ("album", &albums, &album_rows),
        ("label", &labels, &label_rows), ("key", &keys, &key_rows),
    ] {
        if let Some(((_, name), row)) = names.entries().zip(rows).find(|(_, row)| row.len() > limit) {
            let start: String = name.chars().take(40).collect();
            return Err(ExportError::Conflict(format!(
                "The {kind} '{start}…' is longer than export.pdb can hold ({} bytes; at most {limit}). Shorten it and sync again; the USB was left as it was.",
                row.len()
            )));
        }
    }
    if let Some((row, playlist)) = playlist_rows.iter().zip(playlists).find(|(row, _)| row.len() > limit) {
        let start: String = playlist.name.chars().take(40).collect();
        return Err(ExportError::Conflict(format!(
            "The playlist name '{start}…' is longer than export.pdb can hold ({} bytes; at most {limit}). Shorten it and sync again; the USB was left as it was.",
            row.len()
        )));
    }

    progress(&ExportProgress { stage: "database", done: 0, total: 0, title: String::new(), reused: report.reused, copied: report.tracks_added + report.tracks_updated, converted: report.converted, ..Default::default() });
    incremental::count(true, false, false);
    let pdb = build_pdb(&PdbTables {
        tracks: &track_rows,
        genres: &genre_rows,
        artists: &artist_rows,
        albums: &album_rows,
        labels: &label_rows,
        keys: &key_rows,
        playlists: &playlist_rows,
        entries: &entry_rows,
        artwork: &artwork_rows,
        history: &before.history,
        colors: settings.as_ref().or(defaults).map_or(&[], |s| &s.colors),
        device_name: settings.as_ref().or(defaults).map_or("", |s| s.device_name.as_str()),
        background: before.legacy_background,
        menus: settings.as_ref().or(defaults),
    })?;
    report.pdb_bytes = pdb.len();
    let staged_db = publication.stage().join(root_name).join("rekordbox");
    std::fs::create_dir_all(&staged_db).map_err(context("Could not write export.pdb".to_owned()))?;
    std::fs::write(staged_db.join("export.pdb"), &pdb).map_err(context("Could not write export.pdb".to_owned()))?;
    // The tags and the tracks carrying them, for the player's Track Filter.
    let tagged: Vec<(u32, &[u64])> = one_library_tracks.iter().map(|t| (t.export_id, t.my_tags.as_slice())).collect();
    std::fs::write(staged_db.join("exportExt.pdb"), ext_pdb::build(my_tags, &tagged, master_db_id)).map_err(context("Could not write exportExt.pdb".to_owned()))?;

    let written_tracks: BTreeSet<_> = one_library_tracks.iter().map(|track| track.export_id).collect();
    retained_artwork.albums.retain(|id, _| written_tracks.contains(id));
    write_one_library(&staged_db, &one_library_tracks, playlists, &playlist_ids, &export_ids, &artwork_paths, &retained_artwork, my_tags, settings.as_ref().or(defaults), master_db_id, &before, Some(&existing_database))?;
    report.one_library = true;
    let sync_core_advanced = sync_core_write::stage(destination, &db_dir, &staged_db)?;
    let r1_files = if xdj_r1_support {
        r1::stage(publication.stage(), destination, root_name, &one_library_tracks, tracks, &artists, &albums, playlists,
            &playlist_ids, &export_ids, previous.as_ref(), &mut report.warnings, cancelled)?
    } else { BTreeMap::new() };

    report.analysis_files += r1_files.keys().filter(|path| Path::new(path).extension().and_then(|s| s.to_str()).is_some_and(|s| s.eq_ignore_ascii_case("dat"))).count();
    report.artwork_files += r1_files.keys().filter(|path| Path::new(path).extension().and_then(|s| s.to_str()).is_some_and(|s| s.eq_ignore_ascii_case("jpg"))).count();

    // The DJ's My Settings, as rekordbox puts them on every stick it writes.
    if let Some(source) = rbl_core::paths::rekordbox_settings_dir() {
        for name in MY_SETTINGS_FILES {
            let from = source.join(name);
            if from.is_file() && !destination.join(root_name).join(name).exists() {
                copy_staged(&from, &publication.stage().join(root_name).join(name))?;
            }
        }
    }

    // The sync record, so rekordbox's Sync Manager opens on this selection
    // too. A playlist that is not the library's has no id to record.
    if let Some(sync) = sync {
        let ticked: Vec<u64> = playlists.iter().filter(|p| !p.folder && !p.device_only).map(|p| p.id).filter(|&id| id != 0 && id < reconcile::DEVICE_PLAYLIST_ID_BASE).collect();
        let kept = sync_record::read(destination).map(|r| r.timestamps).unwrap_or_default();
        let device_ids = playlists.iter().zip(&playlist_ids).map(|(p, id)| (p.id, *id)).collect();
        let bytes = sync_record::render_with_ids(sync, &ticked, rbl_core::time::unix_millis(), &kept, &device_ids);
        for file in sync_record::FILES { std::fs::write(publication.stage().join(file.replacen("PIONEER/", &format!("{root_name}/"), 1)), &bytes).map_err(context(format!("Could not write {file}")))?; }
    }

    // Last, so a run that fails part way leaves the older record standing and
    // the next attempt re-copies rather than trusting a half-written stick.
    // A track in no playlist was put on the stick on its own; the record
    // says so, so the next sync keeps it.
    let in_a_playlist: BTreeSet<usize> = playlists.iter().flat_map(|p| p.track_indices.iter().copied()).collect();
    let loose: Vec<u64> = tracks
        .iter()
        .enumerate()
        .filter(|(index, track)| !in_a_playlist.contains(index) && track.id != 0 && !track.device.as_ref().is_some_and(|d| d.preserve) && export_ids[*index].is_some())
        .map(|(_, track)| track.id)
        .collect();
    let retained: BTreeSet<String> = recorded.iter().flat_map(|track| [track.audio.to_lowercase(), track.anlz_dir.to_lowercase()]).collect();
    // The audio paths as both databases name them, which is what the staged
    // copies are published under.
    let named: Vec<String> = recorded.iter().map(|track| track.audio.clone()).collect();
    let (after, staged_one_history) = snapshot::Snapshot::read_staged(publication.stage(), root_name)?;
    if after.my_tag_owner != Some(master_db_id) {
        return Err(ExportError::Conflict("The staged OneLibrary My Tag owner did not verify. The USB was left as it was.".into()));
    }
    retained_artwork.verify(&after)?;
    if before.hot_cue_banks != after.hot_cue_banks {
        return Err(ExportError::Conflict("The staged OneLibrary Hot Cue Banks did not verify. The USB was left as it was.".into()));
    }
    before.verify_history_publication(&after, &staged_one_history)?;
    let history_rewrite = history_source.and_then(|(image, source)| {
        let target = snapshot::Snapshot::read_history_import_at(publication.stage(), root_name).ok()?;
        let after_image = history_witness::CatalogImage::read(publication.stage())?;
        history_witness::OrdinalRewrite::capture(image, after_image, &source, &before, &target, db_id)
    });
    rating_sync::verify(&after, &player_ratings)?;
    before.check_changes_with_ratings(previous.as_ref(), &after, &device_additions, &player_ratings)?;
    progress(&ExportProgress { stage: "verifying", done: 0, total: 0, title: String::new(), reused: report.reused, copied: report.tracks_added + report.tracks_updated, converted: report.converted, ..Default::default() });
    let verified_reused: BTreeSet<String> = trusted.iter().filter(|p| !publication.stage().join(p).is_file()).cloned().collect();
    save_phase("staged_verify", || -> Result<()> {
        let verified = verification::verify_staged_incremental(publication.stage(), destination, &after, &absent_audio, &verified_reused)?;
        if !verified.is_ok() {
            return Err(ExportError::Conflict(format!("The export did not verify, so the USB was left as it was: {}", verification_failure(&verified))));
        }
        Ok(())
    })?;
    for (name, bytes) in settings_files {
        if !MY_SETTINGS_FILES.contains(&name.as_str()) && name != "DEVSETTING.DAT" {
            return Err(ExportError::Conflict("Unrecognized export settings file".into()));
        }
        let path = publication.stage().join(root_name).join(name);
        rbl_core::durable::write(&path, bytes)?;
    }
    let mut manifest = Manifest {
        generation: Some(incremental::Generation {
            history_epoch,
            history_ordinal_rewrite: None,
            structure: String::new(),
            r1_files,
            device_sources: reconcile::capture_sources(publication.stage(), &after)?,
            kept_existing: report.kept_existing,
            // A lost cover is cleared by this sync, so its notice is not
            // replayed by a later up-to-date one (#1437).
            warnings: report.warnings.iter().filter(|warning| !is_lost_cover_warning(warning)).cloned().collect(),
            source_analysis_recovery: true,
            request, inputs: source_revisions.clone(), outputs: BTreeMap::new(), databases: BTreeMap::new(),
            analysis_recipes, analysis_cues: analysis_cue_receipts, artwork_recipes, transform_version: incremental::TRANSFORM_VERSION,
        }),
        db_id,
        baseline: Some(after),
        version: manifest::MANIFEST_VERSION,
        written: rbl_core::time::now(),
        tracks: recorded,
        playlists: playlists
            .iter()
            .enumerate()
            .map(|(i, p)| manifest::ManifestPlaylist {
                library_id: p.id, history_id: p.history_id, name: p.name.clone(), export_id: playlist_ids[i], folder: p.folder, device_only: p.device_only,
                library_entries: if p.device_only { None } else { library_entries.get(&p.id).cloned() },
            })
            .collect(),
        loose,
    };
    let unseen = previous.as_ref().filter(|_| options.request_source == RequestSource::DeviceContents)
        .map(|previous| reconcile::keep_library_record(&mut manifest, previous, &before, &trusted))
        .unwrap_or_default();
    let structure = incremental::manifest_structure(&manifest)?;
    if let Some(g) = &mut manifest.generation { g.structure = structure; }
    manifest.save_at(publication.stage(), root_name)
    .map_err(context("Could not write the rbxport manifest".to_owned()))?;
    let named: Vec<&str> = named.iter().map(String::as_str).collect();
    let mut files = staged_files(publication.stage(), &named)?;
    files.extend(moved_audio);
    // A rebuilt database never inherits WAL pages from its previous image.
    files.splice(0..0, [format!("{root_name}/rekordbox/exportLibrary.db-wal").into(), format!("{root_name}/rekordbox/exportLibrary.db-shm").into()]);
    // An advanced SyncCore is a whole new main file: its old WAL must go with it.
    if sync_core_advanced {
        files.extend([format!("{root_name}/rekordbox/exportSyncCore.db-wal").into(), format!("{root_name}/rekordbox/exportSyncCore.db-shm").into()]);
    }
    files.extend(deletions);
    // Remove only unchanged, owned R1 outputs, inside the same retained journal.
    // Shared base DATs remain owned by the normal library when support is OFF.
    let shared = incremental::output_paths(&manifest.tracks);
    let current_r1 = manifest.generation.as_ref().map(|g| &g.r1_files);
    if let Some(old) = previous.as_ref().and_then(|m| m.generation.as_ref()) {
        for path in old.r1_files.keys() {
            if !shared.contains(path) && !current_r1.is_some_and(|files| files.contains_key(path)) {
                files.push(path.into());
            }
        }
    }

    // Reclaim only our known files, inside the recoverable transaction. Never
    // recursively remove an analysis directory: another writer may own extras.
    for (path, directory) in &obsolete {
        if retained.contains(&path.to_lowercase()) || path.is_empty() { continue; }
        let candidates: Vec<String> = if *directory {
            ["DAT", "EXT", "2EX"].iter().map(|ext| format!("{}/ANLZ0000.{ext}", path.trim_start_matches('/'))).collect()
        } else { vec![path.trim_start_matches('/').to_owned()] };
        for candidate in candidates {
            // Relocation owns the source rename. A separate deletion entry
            // could run first in path order and remove its input.
            if relocated_sources.contains(&candidate) { continue; }
            let unchanged = trusted.contains(&candidate) || previous.as_ref().is_some_and(|m| m.tracks.iter().any(|t| {
                t.audio.trim_start_matches('/') == candidate && copy_stamp(&under(destination, &candidate)).is_ok_and(|now| same_copy(t.copy_stamp, now))
            }));
            if unchanged { files.push(candidate.into()); }
        }
    }
    // Covers no remaining track names (#466). Each is a whole image: all four
    // files, only when the receipt still vouches for every one of them.
    for path in reclaimable_artwork(destination, root_name, previous.as_ref(), &manifest.tracks, &trusted) {
        if protected_artwork.contains(&artwork_id_from_path(&path)) { continue; }
        obsolete.push((path.clone(), false));
        files.push(path.into());
    }
    files.sort(); files.dedup();
    let prepared = publication.prepare_overlapping_moves_with(&files, |from, to| {
        copy_staged_observed(from, to, &mut |done, total| {
            progress(&ExportProgress { stage: "copying", title: from.file_name().unwrap_or_default().to_string_lossy().into_owned(), unit: "bytes", bytes_done: done, bytes_total: total, reused: report.reused, copied: report.tracks_added + report.tracks_updated, ..Default::default() });
            !cancelled()
        }).map(|(bytes, _)| bytes)
    });
    let (materialized, copied) = match prepared {
        Err(_) if cancelled() => return Err(ExportError::Cancelled),
        result => result?,
    };
    report.bytes_copied += copied;
    report.bytes_reused = report.bytes_reused.saturating_sub(copied);
    report.reused = report.reused.saturating_sub(materialized);
    report.tracks_updated += materialized;
    // Catch another writer changing a database while this export was staging.
    incremental::recheck();
    loose_preview::recheck(destination, &preview_repairs, &applied_preview_repairs)?;
    for (path, expected) in &full_source_hashes {
        if file_hash_cancellable(path, cancelled)? != *expected { return Err(ExportError::Conflict("Source changed while it was being prepared".into())); }
    }
    for (path, expected) in &inspected_copies {
        if copy_stamp(&under(destination, path))? != Some(*expected) {
            return Err(ExportError::Conflict("Exported media changed during sync. Retry after closing other writers.".into()));
        }
    }
    let trusted_after = incremental::trusted_paths(destination, previous.as_ref())?;
    if !trusted.is_subset(&trusted_after) {
        return Err(ExportError::Conflict("Exported media changed during sync. Retry after closing other writers.".into()));
    }
    analysis_cues::check_removed(destination, previous.as_ref(), &before, &export_ids.iter().flatten().copied().collect(), &trusted_after)?;
    r1::protect(destination, previous.as_ref())?;
    let mut initial_databases = database_signatures;
    incremental::normalize_publication_signatures(&mut initial_databases, &one_library);
    incremental::check_publication_catalogs(destination, root_name, root, &initial_databases, checkpoint.as_deref(), cancelled)?;
    let changed_input = if snapshot::analysis_stamp(destination, &before)? != analysis_before {
        Some("analysis")
    } else if !sources_unchanged(requested_tracks, tracks, &left_out, &source_revisions)? {
        Some("source")
    } else {
        None
    };
    if let Some(input_role) = changed_input {
        tracing::warn!(input_role, "USB sync input changed");
        return Err(ExportError::Conflict("The device changed during sync. Close other writers and retry.".into()));
    }
    for (image, id) in shared_artwork {
        if cancelled() { return Err(ExportError::Cancelled); }
        // Aliases planned without a prior receipt also need a live recheck.
        if !artwork_matches(destination, root_name, id, image)? {
            return Err(ExportError::Conflict("Exported media changed during sync. Retry after closing other writers.".into()));
        }
    }
    if cancelled() { return Err(ExportError::Cancelled); }
    if options.expected_catalog_revision.is_some() && (!report.skipped.is_empty() || !report.failed.is_empty()) {
        return Err(ExportError::Conflict("A track could not be exported. The device playlist was left unchanged.".into()));
    }
    progress(&ExportProgress { stage: "publishing", done: 0, total: 0, title: String::new(), reused: report.reused, copied: report.tracks_added + report.tracks_updated, converted: report.converted, ..Default::default() });
    let seed_history = seed_history && before.history.is_empty() && before.legacy_history.is_empty()
        && empty_history_export_tree(destination, root_name).unwrap_or(false);
    catalogs::protect_player_catalog_publication(&mut files, &mut required_absent);
    let published = save_phase("publication", || {
        publication.commit_retained_staged_checked(&files, &required_absent, || {
            catalogs::require_no_catalog_rollback_journal(&db_dir)?;
            check_catalog_revision(destination, options.migration_catalog_revision)?;
            incremental::check_publication_catalogs(destination, root_name, root, &initial_databases, checkpoint.as_deref(), cancelled)
        })
    });
    if let Ok(staged_synced) = published {
        tracing::info!(staged_synced, "USB publication staging barriers");
    }
    if let Err(error) = published {
        if rbl_core::durable::Publication::validation_pending(destination, PUBLICATION) {
            if let Err(rollback) = publication.rollback() {
                let cause = match error {
                    ExportError::Io(error) => error,
                    error => std::io::Error::other(error),
                };
                return Err(PublicationError::CommitRecoveryRequired { cause, rollback }.into());
            }
        }
        return Err(error);
    }
    progress(&ExportProgress {
        stage: "finalizing",
        reused: report.reused,
        copied: report.tracks_added + report.tracks_updated,
        converted: report.converted,
        ..Default::default()
    });
    let validate = (|| -> Result<()> {
        publication.check_root()?;
        incremental::recheck();
        save_phase("published_verify", || -> Result<()> {
            let check = verification::verify_databases(destination)?;
            if !check.is_ok() || check.tracks != report.tracks {
                return Err(ExportError::Conflict(format!("Published generation did not verify: {}", verification_failure(&check))));
            }
            Ok(())
        })?;
        save_phase("receipt_seal", || -> Result<()> {
            let seed_history = seed_history.then(|| rbl_core::ids::Rng::from_entropy().uuid4());
            let structure = if let Some(epoch) = seed_history {
                if let Some(generation) = &mut manifest.generation {
                    generation.history_epoch = Some(epoch);
                }
                Some(incremental::manifest_structure(&manifest)?)
            } else {
                None
            };
            if let Some(g) = &mut manifest.generation {
                if let Some(structure) = structure { g.structure = structure; }
                g.outputs = incremental::output_revisions(destination, &manifest.tracks)?;
                for path in retained_artwork.paths() {
                    let file = checked_under(destination, path)?;
                    let revision = incremental::copy_revision(&file)?.ok_or_else(|| {
                        ExportError::Conflict(format!("Artwork disappeared before the export finished: {path}"))
                    })?;
                    g.outputs.insert(path.trim_start_matches('/').to_owned(), Some(revision));
                }
                g.databases = incremental::databases(destination)?;
                if let (Some(epoch), Some(rewrite)) = (&g.history_epoch, history_rewrite) {
                    let image = history_witness::CatalogImage::from_signatures(root_name, &g.databases);
                    g.history_ordinal_rewrite = rewrite.seal(image.as_ref(), epoch, &g.structure);
                }
                // No receipt for what the stick changed and no sync has
                // seen: the next export reads it, and checks it.
                g.outputs.retain(|path, _| !unseen.analysis.contains(path));
                if unseen.catalogs { g.databases.clear(); }
            }
            let bytes = serde_json::to_vec_pretty(&manifest).map_err(std::io::Error::other)?;
            publication.seal(Path::new(&format!("{root_name}/rbxport/manifest.json")), &bytes)?;
            Ok(())
        })
    })();
    if let Err(error) = validate {
        if let Err(rollback) = publication.rollback() {
            return Err(PublicationError::VerificationRecoveryRequired { cause: Box::new(error), rollback }.into());
        }
        return Err(PublicationError::PreviousLibraryRestored(Box::new(error)).into());
    }
    save_phase("finalization", || -> Result<()> {
        publication.finalize()?;
        report.verified = true;
        publication.check_root()?;
        // Content reclamation was journaled. Empty folders are only cosmetic;
        // remove_dir refuses any directory another writer has populated.
        for (relative, directory) in obsolete {
            if relative.is_empty() || retained.contains(&relative.to_lowercase()) { continue; }
            let path = checked_under(destination, &relative).map_err(|error| {
                ExportError::Conflict(format!("Could not clean obsolete device path {relative:?} after publication: {error}"))
            })?;
            let mut empty = if directory { Some(path.as_path()) } else { path.parent() };
            while let Some(dir) = empty.filter(|p| *p != destination && p.starts_with(destination)) {
                if std::fs::remove_dir(dir).is_err() { break; }
                empty = dir.parent();
            }
        }
        Ok(())
    })?;

    report.elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    report.metrics = incremental::metrics();
    tracing::info!(elapsed_ms = report.elapsed_ms, ?report.metrics, copied_bytes = report.bytes_copied, reused = report.reused, "USB sync completed");
    Ok(report)
}

/// The rows of the tables an export fills from the library; every other
/// table rekordbox writes is the same on every stick.
struct PdbTables<'a> {
    tracks: &'a [Vec<u8>],
    genres: &'a [Vec<u8>],
    artists: &'a [Vec<u8>],
    albums: &'a [Vec<u8>],
    labels: &'a [Vec<u8>],
    keys: &'a [Vec<u8>],
    playlists: &'a [Vec<u8>],
    entries: &'a [Vec<u8>],
    /// Empty on a stick with no artwork, and on a blank one.
    artwork: &'a [Vec<u8>],
    history: &'a [snapshot::History],
    colors: &'a [rbl_onelibrary::settings::ColorName],
    /// `property.deviceName` in `exportLibrary.db`; the PDB carries a copy.
    device_name: &'a str,
    /// "Background Color : Device Library", carried from the stick.
    background: u8,
    /// The stick's browse categories and sorts; `None` writes the defaults.
    menus: Option<&'a rbl_onelibrary::settings::StickSettings>,
}

/// The `categories` (type 17) and `sorts` (type 18) rows of `export.pdb`
/// for a stick's device settings, in the order rekordbox writes them: the
/// hidden rows by id, then the shown ones by position [OBS 7.2.11 reference
/// rows]. A player that reads only `export.pdb`, such as the XDJ-1000, takes
/// its Category, Sort and Column settings from these rows, not from
/// `exportLibrary.db` (#619). The slots are numbered and filtered as
/// `exportLibrary.db` gets them, so both describe the same menu. The
/// defaults retain the reference browse order without selecting a sub-column.
#[must_use]
pub fn menu_rows(settings: &rbl_onelibrary::settings::StickSettings) -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
    use rbl_onelibrary::build::reference::MENU_ITEMS;
    use rbl_onelibrary::settings::{renumbered, MenuSlot};
    let ordered = |slots: &[MenuSlot]| {
        let known = |s: &MenuSlot| MENU_ITEMS.iter().any(|(id, _, _)| *id == s.menu_item);
        let mut slots: Vec<MenuSlot> = renumbered(slots).into_iter().filter(known).collect();
        slots.sort_by_key(|s| (s.visible, if s.visible { s.seq } else { s.id }));
        slots
    };
    let id = |value: i64| u16::try_from(value).unwrap_or(0);
    let categories = ordered(&settings.categories)
        .iter()
        .map(|s| rbl_pdb::rows::category_row(id(s.menu_item), id(s.id), s.visible, id(s.seq)))
        .collect();
    let sorts = ordered(&settings.sorts)
        .iter()
        .map(|s| {
            let seq = u8::try_from(s.seq).unwrap_or(0);
            rbl_pdb::rows::sort_row(id(s.menu_item), id(s.id), s.visible, seq, settings.sub_column == Some(s.menu_item))
        })
        .collect();
    (categories, sorts)
}

/// Builds `export.pdb` with the twenty tables rekordbox writes, in its
/// order: the eight the library fills, the eight colours, the artwork
/// (type 13) among six that are always empty (types 9 to 15), the browse column
/// names (`rbl_pdb::reference`), the browse categories and sorts
/// ([`menu_rows`]), and the
/// one `property` row: device name, track count, the export's date and the
/// Device Library background colour [OBS 7.2.14]. A player looks the table
/// list up by type, so the empty ones have to be there.
///
/// Rows that open with a subtype word carry their slot on the page, as
/// rekordbox's do; see [`rbl_pdb::rows::set_index_shift`].
fn build_pdb(tables: &PdbTables<'_>) -> Result<Vec<u8>> {
    use rbl_pdb::reference;
    use rbl_pdb::rows::set_index_shift;
    let numbered = |row: &mut Vec<u8>, slot: u16| set_index_shift(row, slot);
    let mut file = FileBuilder::new(PAGE_SIZE);
    file.add_table_numbered(0, tables.tracks, numbered);
    file.add_table(1, tables.genres);
    file.add_table_numbered(2, tables.artists, numbered);
    file.add_table_numbered(3, tables.albums, numbered);
    file.add_table(4, tables.labels);
    file.add_table(5, tables.keys);
    let limit = rbl_pdb::build::max_row_len(PAGE_SIZE);
    let color_rows = COLORS.iter().enumerate().map(|(i, stock)| {
        let id = u16::try_from(i).unwrap_or(0) + 1;
        let name = tables.colors.iter().find(|c| c.id == i64::from(id)).map_or(*stock, |c| c.name.as_str());
        let row = color_row(id, name);
        // Imported library names and existing device settings are not bounded
        // by the UI's input limit. A DeviceSQL row cannot span pages.
        if row.len() > limit {
            return Err(ExportError::Conflict(format!(
                "Color {id}'s name is longer than export.pdb can hold ({} bytes; at most {limit}). Shorten it and sync again; no database was published.",
                row.len()
            )));
        }
        Ok(row)
    }).collect::<Result<Vec<_>>>()?;
    file.add_table(6, &color_rows);
    file.add_table(7, tables.playlists);
    file.add_table(8, tables.entries);
    for page_type in 9..=15 {
        // The artwork table names the small image of each; a player derives
        // the others from the same name [ASSUME: what the `artwork` row of a
        // rekordbox export names, of the four files it writes per image].
        let rows;
        let table = match page_type {
            11 => { rows = tables.history.iter().filter(|h| !h.folder).map(|h| simple_named_row(u32::try_from(h.id).unwrap_or(0), &h.name)).collect::<Vec<_>>(); &rows },
            12 => { rows = tables.history.iter().filter(|h| !h.folder).flat_map(|h| h.tracks.iter().enumerate().map(move |(i,id)| {
                let mut row = Vec::with_capacity(12);
                row.extend_from_slice(&id.to_le_bytes());
                row.extend_from_slice(&u32::try_from(h.id).unwrap_or(0).to_le_bytes());
                row.extend_from_slice(&u32::try_from(i+1).unwrap_or(0).to_le_bytes()); row
            })).collect::<Vec<_>>(); &rows },
            13 => tables.artwork,
            _ => &[],
        };
        file.add_table(page_type, table);
    }
    let constant = |rows: &[&[u8]]| rows.iter().map(|row| row.to_vec()).collect::<Vec<_>>();
    file.add_table(16, &constant(reference::COLUMNS));
    let (categories, sorts) = menu_rows(&tables.menus.cloned().unwrap_or_default());
    file.add_table(17, &categories);
    file.add_table(18, &sorts);
    // The local day, as rekordbox dates the export where the machine is.
    let property = rbl_pdb::rows::PdbProperty {
        device_name: tables.device_name.to_owned(),
        contents: u32::try_from(tables.tracks.len()).unwrap_or(u32::MAX),
        created_date: rbl_core::time::local_date(),
        background_color: tables.background,
        ..rbl_pdb::rows::PdbProperty::default()
    };
    file.add_table_numbered(19, &rbl_pdb::rows::property_row(&property).map_or_else(Vec::new, |row| vec![row]), numbered);
    Ok(file.finish())
}

/// Writes the database folders an empty stick gets, as rekordbox does the
/// moment a drive is connected: the selected root's `rekordbox/export.pdb` with the
/// twenty tables and no tracks, `exportLibrary.db` holding `defaults` (or
/// the reference rows), and the `USBANLZ` and `Contents` directories. With
/// these in place the device's settings can be edited before anything is
/// exported. A stick that already has a database is left alone.
pub fn create_library(
    destination: &Path,
    defaults: Option<&rbl_onelibrary::settings::StickSettings>,
    my_tags: &[SourceMyTag],
    sync: Option<&SyncSource>,
) -> Result<bool> {
    create_library_with_root(destination, defaults, my_tags, sync, None)
}

/// [`create_library`], choosing the rekordbox root for a blank volume.
pub fn create_library_with_root(
    destination: &Path,
    defaults: Option<&rbl_onelibrary::settings::StickSettings>,
    my_tags: &[SourceMyTag],
    sync: Option<&SyncSource>,
    preferred_root: Option<ExportRoot>,
) -> Result<bool> {
    if destination.exists() && !destination.is_dir() {
        return Err(ExportError::NotADirectory(destination.to_owned()));
    }
    check_my_tags_before_recovery(destination, my_tags, None)?;
    recover(destination)?;
    let publication = rbl_core::durable::Publication::new(destination, PUBLICATION)?;
    let root_name = export_root_name_with(destination, preferred_root)?;
    let db_dir = destination.join(root_name).join("rekordbox");
    let legacy = db_dir.join("export.pdb").exists();
    let one = db_dir.join("exportLibrary.db").exists();
    if legacy && one { return Ok(false); }
    catalogs::require_no_catalog_rollback_journal(&db_dir)?;
    if legacy || one {
        // Convert by reading and retaining the existing content. Never publish
        // an empty sibling over a populated library.
        let existing = snapshot::Snapshot::read(destination)?;
        let (tracks, playlists) = reconcile::all(destination, &existing, Manifest::load(destination).as_ref())?;
        drop(publication);
        export_with_options(destination, &tracks, &playlists, my_tags, &ExportOptions { defaults, sync, request_source: RequestSource::DeviceContents, ..Default::default() }, &mut |_| {})?;
        return Ok(true);
    }
    let initial_catalogs = catalogs::catalog_files(destination, root_name)?;
    let changed = || ExportError::Conflict("Device catalog files appeared while initializing the device. Reopen the device and try again.".into());
    for file in ["export.pdb", "exportLibrary.db", "exportSyncCore.db", "exportSyncCore.db-wal"] {
        if initial_catalogs.get(&format!("{root_name}/rekordbox/{file}")).is_some_and(Option::is_some) {
            return Err(changed());
        }
    }
    rbl_core::durable::create_dir_all(destination.join("Contents"))?;
    rbl_core::durable::create_dir_all(destination.join(root_name).join("USBANLZ"))?;
    rbl_core::durable::create_dir_all(&db_dir)?;
    let db_dir = publication.stage().join(root_name).join("rekordbox");
    rbl_core::durable::create_dir_all(&db_dir)?;
    let pdb = build_pdb(&PdbTables {
        tracks: &[],
        genres: &[],
        artists: &[],
        albums: &[],
        labels: &[],
        keys: &[],
        playlists: &[],
        entries: &[],
        artwork: &[],
        history: &[],
        colors: defaults.map_or(&[], |s| &s.colors),
        device_name: defaults.map_or("", |s| s.device_name.as_str()),
        background: 0,
        menus: defaults,
    })?;
    rbl_core::durable::write(&db_dir.join("export.pdb"), &pdb)?;
    // The library's tags go on even a stick with no tracks [OBS 7.2.11:
    // the blank stick's `exportExt.pdb` held all 99].
    let master_db_id = my_tag_master_db_id(sync);
    rbl_core::durable::write(&db_dir.join("exportExt.pdb"), &ext_pdb::build(my_tags, &[], master_db_id))?;
    write_one_library(&db_dir, &[], &[], &[], &[], &[], &RetainedArtwork::default(), my_tags, defaults, master_db_id, &snapshot::Snapshot::default(), None)?;
    let files = staged_files(publication.stage(), &[])?;
    catalogs::commit_player_catalogs_checked(&publication, files, || -> Result<()> {
        if export_root_name_with(destination, preferred_root)? != root_name
            || catalogs::catalog_files(destination, root_name)? != initial_catalogs
        {
            return Err(changed());
        }
        Ok(())
    })?;
    Ok(true)
}

/// The number `exportExt.pdb` and `exportLibrary.db`'s `property` row both
/// carry as the tags' master database id: the library's cloud database id
/// when it has one, otherwise its `DBID` plus one, as rekordbox 7 writes it.
///
/// [OBS static, rekordbox 7.2.19 arm64]
/// `DatabaseMediator::syncMyTagLocal` (`0x100c529c4`) takes `DBID + 1`
/// (`DatabaseMediator+0x528`, set from `mstGetDBID` by `initMasterDB`),
/// replaces it with `AppSyncDBController::getCloudDBID` when that is not 0,
/// and hands it to the device controller. `DatabaseMediator::syncMyTag`
/// (`0x100c520ec`) then reads the stick's value back: 0, `DBID + 1` or the
/// cloud id are its own; `DBID` itself is what rekordbox 6 wrote and gets
/// "You have to resync My Tag after starting rekordbox 6." (`0x100c52130`),
/// which is what RBX's `DBID` produced (#640). The reference stick's
/// 1744129535 against `DBID` 1912725212 fits a cloud id; that library's
/// `djmdCloudProperty` was not read [UNKNOWN].
fn my_tag_master_db_id(sync: Option<&SyncSource>) -> u32 {
    sync.map_or(0, |s| match (s.cloud_db_id, s.db_id & 0xffff_ffff) {
        (0, 0) => 0,
        (0, db_id) => u32::try_from(db_id).unwrap_or(0).wrapping_add(1),
        (cloud, _) => cloud,
    })
}

fn check_carried_my_tag_owner(destination: &Path, before: &snapshot::Snapshot, options: &ExportOptions<'_>) -> Result<()> {
    let explicit = options.my_tag_master_db_id_override.is_some()
        || options.sync.is_some_and(|source| source.db_id != 0 || source.cloud_db_id != 0);
    if !explicit && ext_pdb::my_tag_owner_differs(&export_root(destination).join("rekordbox/exportExt.pdb"), before.my_tag_owner)? {
        return Err(ExportError::Conflict(
            "Device Library and OneLibrary record different My Tag owners. Reconcile the device in rekordbox before exporting without a source Collection.".into(),
        ));
    }
    Ok(())
}

// Both database writers use the same resolved output type. An ALAC source
// converted to WAV/AIFF/MP3 must never carry type 6 into its converted record.
fn output_audio_file_type(filename: &str, metadata: &rbl_core::ExportMetadata) -> u16 {
    let extension = rbl_pdb::rows::audio_file_type(filename);
    if extension == 4 && metadata.audio_file_type == Some(6) { 6 } else { extension }
}

/// The subset of a track `exportLibrary.db` needs.
#[cfg_attr(test, derive(Default))]
struct OneLibraryTrack {
    metadata: rbl_core::ExportMetadata,
    cues: Option<Vec<rbl_anlz::cues::ExportCue>>,
    year: u16, release_date: String, bitrate: u32, sample_rate: u32,
    export_id: u32,
    library_id: u64,
    master_db_id: u64,
    file_size: u64,
    title: String,
    artist: String,
    album: String,
    genre: String,
    label: String,
    key: String,
    color_id: u8,
    bpm_x100: u32,
    duration_sec: u16,
    rating: u8,
    comment: String,
    date_added: String,
    audio_path: String,
    file_name: String,
    analysis_path: String,
    /// The artwork's id in the `artwork` table and the `image` table; 0 none.
    image_id: u32,
    my_tags: Vec<u64>,
}

/// The cover files a sync may take off the stick: those of images the
/// previous generation's tracks named and no track of this one does. A cover
/// the stick merely carried, or one of rekordbox's own tracks, is not ours,
/// and an image is reclaimed whole or not at all, only while the previous
/// receipt still matches all four files.
fn reclaimable_artwork(
    destination: &Path, root_name: &str, previous: Option<&Manifest>, current: &[ManifestTrack], trusted: &BTreeSet<String>,
) -> Vec<String> {
    let live: BTreeSet<u32> = current.iter().map(|t| artwork_id_from_path(&t.artwork)).collect();
    let mut ids = BTreeSet::new();
    for entry in previous.map(|m| m.tracks.as_slice()).unwrap_or_default() {
        let id = artwork_id_from_path(&entry.artwork);
        if id != 0 && !live.contains(&id) && !carried_entry(destination, entry) && !owns_library_file(destination, entry) {
            ids.insert(id);
        }
    }
    // A carried or library track still on the stick may hold a cover the
    // owned entry shared, even if this sync no longer lists it.
    let mut held = BTreeSet::new();
    for entry in previous.map(|m| m.tracks.as_slice()).unwrap_or_default() {
        if carried_entry(destination, entry) || owns_library_file(destination, entry) {
            held.insert(artwork_id_from_path(&entry.artwork));
        }
    }
    ids.into_iter().filter(|id| !held.contains(id)).filter_map(|id| {
        let names: Vec<String> = artwork_names(id).into_iter()
            .map(|(name, _)| name.replacen("/PIONEER/", &format!("/{root_name}/"), 1).trim_start_matches('/').to_owned())
            .collect();
        names.iter().all(|name| trusted.contains(name)).then_some(names)
    }).flatten().collect()
}

/// Where an image's files go on the stick, and what the databases name.
///
/// rekordbox writes four files per image — `a<id>.jpg`, `a<id>_m.jpg`,
/// `b<id>.jpg` and `b<id>_m.jpg` — twenty images to a five-digit folder,
/// ids 1–19 in `00001`, 20–39 in `00002` and so on [OBS, 2026-09-17 parity
/// test: 61 images over `00001`–`00004`]. `a<id>.jpg` is the library's own
/// 80×80 `artwork_s.jpg` and `a<id>_m.jpg` its 240×240 `artwork_m.jpg`,
/// byte for byte. On that stick each `b` file was the same bytes as its `a`
/// [OBS 2026-09-18, md5 of the stick's files against
/// `share/PIONEER/Artwork`], and a cover this export numbers is written so.
/// Not on every stick rekordbox writes: on one that rekordbox 7.2.14 wrote,
/// the `a` and `b` files of one id were often two pictures [OBS 2026-12-19,
/// the files and catalogs of that stick, read from a file copy].
fn artwork_path(id: u32, prefix: &str, medium: bool) -> String {
    let folder = id / ARTWORK_PER_FOLDER + 1;
    let suffix = if medium { "_m" } else { "" };
    format!("/PIONEER/Artwork/{folder:05}/{prefix}{id}{suffix}.jpg")
}

fn artwork_id_from_path(path: &str) -> u32 {
    Path::new(path).file_stem().and_then(|s| s.to_str())
        .and_then(|s| s.trim_start_matches(['a', 'b']).split('_').next())
        .and_then(|s| s.parse().ok()).unwrap_or(0)
}

/// Images to a stick artwork folder.
const ARTWORK_PER_FOLDER: u32 = 20;

/// The four names an image is written under, each with whether it is the
/// medium size.
fn artwork_names(id: u32) -> [(String, bool); 4] {
    [
        (artwork_path(id, "a", false), false),
        (artwork_path(id, "a", true), true),
        (artwork_path(id, "b", false), false),
        (artwork_path(id, "b", true), true),
    ]
}

/// The file for one size of an image: the library's `artwork_s.jpg` or
/// `artwork_m.jpg` beside the `artwork.jpg` the track names, when the
/// library has it. An image on a stick, such as a carried track's
/// `b<id>.jpg`, is its small size, and the stick keeps the medium size beside
/// it under the same letter, `b<id>_m.jpg` [OBS 2026-12-19, the files of one
/// stick rekordbox 7.2.14 wrote, read from a file copy: each `b<id>_m.jpg`
/// 240×240 beside an 80×80 `b<id>.jpg`, and the `a` and `b` files of one id
/// not always the same bytes]. That file is taken only when it is a file, not
/// a link, and opens: a carried image's own path was checked to stay on the
/// stick, and a medium file that cannot be opened must not stop the sync. A
/// file that opens and then fails to read still does.
/// Otherwise the named file itself, so a track whose artwork was added by
/// hand still gets a picture rather than none.
fn artwork_source(image: &Path, medium: bool) -> PathBuf {
    let sibling = image.with_file_name(if medium { "artwork_m.jpg" } else { "artwork_s.jpg" });
    if sibling.is_file() { return sibling; }
    if medium {
        let id = artwork_id_from_path(&image.to_string_lossy());
        for letter in ["a", "b"] {
            let sized = image.with_file_name(format!("{letter}{id}_m.jpg"));
            let usable = || sized.symlink_metadata().is_ok_and(|m| m.is_file()) && std::fs::File::open(&sized).is_ok();
            let at_its_place = image.ends_with(artwork_path(id, letter, false).trim_start_matches("/PIONEER/"));
            if at_its_place && usable() { return sized; }
        }
    }
    image.to_path_buf()
}

/// The on-device id is meaningful only for a standard artwork path.
fn device_artwork_id(destination: &Path, root_name: &str, image: &Path) -> Option<u32> {
    let id = artwork_id_from_path(image.to_str()?);
    (id != 0 && artwork_names(id).iter().any(|(name, _)| {
        image == under(destination, &name.replacen("/PIONEER/", &format!("/{root_name}/"), 1))
    })).then_some(id)
}

/// Reuse requires each rendered file to match, including both medium files.
fn artwork_matches(destination: &Path, root_name: &str, id: u32, image: &Path) -> Result<bool> {
    for (name, medium) in artwork_names(id) {
        let path = checked_under(destination, &name.replacen("/PIONEER/", &format!("/{root_name}/"), 1))?;
        if !files_equal(&artwork_source(image, medium), &path)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Copies each variant, skipping the live file itself or byte-identical files.
fn write_artwork(destination: &Path, existing: &Path, variants: &[(String, PathBuf)]) -> Result<usize> {
    let mut written = 0;
    for (name, source) in variants {
        let target = under(destination, name);
        let live = under(existing, name);
        if source == &live || files_equal(source, &target)? || files_equal(source, &live)? {
            continue;
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        match copy_staged(source, &target) {
            Ok(_) => written += 1,
            Err(e) if is_device_gone(&e) => return Err(ExportError::DeviceGone),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(written)
}

/// Writes `exportLibrary.db` beside `export.pdb`.
#[allow(clippy::too_many_arguments, reason = "the stick's tables, each from its own source")]
fn write_one_library(
    db_dir: &Path,
    tracks: &[OneLibraryTrack],
    playlists: &[SourcePlaylist],
    playlist_ids: &[u32],
    export_ids: &[Option<u32>],
    artwork_paths: &[(u32, String)],
    retained_artwork: &RetainedArtwork,
    my_tags: &[SourceMyTag],
    defaults: Option<&rbl_onelibrary::settings::StickSettings>,
    master_db_id: u32,
    before: &snapshot::Snapshot,
    existing_database: Option<&Path>,
) -> Result<()> {
    use rbl_onelibrary::build::Builder;
    use rbl_onelibrary::settings::StickSettings;

    let path = db_dir.join("exportLibrary.db");
    // The database is rebuilt from scratch, but the settings the stick already
    // carries — its name, which browse categories and sorts are on, the colour
    // comments — are the user's and survive the rebuild. A stick that holds
    // none starts from the defaults it was given or the reference rows.
    // An unreadable existing database is refused, preserving its settings.
    let fresh = || defaults.cloned().unwrap_or_default();
    let settings = if path.exists() {
        StickSettings::read(&path).map_err(ExportError::one_library_read)?
    } else {
        fresh()
    };
    // An export is written into a fresh directory, but a resumed one may find
    // the previous attempt's file; replacing it is correct, keeping it is not.
    let staging = tempfile::tempdir_in(db_dir)?;
    let staged = staging.path().join("exportLibrary.db");
    let mut builder = Builder::create_with(&staged, &settings).map_err(ExportError::from)?;

    let image_ids = write_artwork_images(&mut builder, artwork_paths, retained_artwork)?;
    // Every tag the library has, whether or not a track here carries it,
    // which is what rekordbox lists; then only the memberships of tags that
    // exist, so a stale membership cannot point at nothing.
    let mut known_tags: BTreeSet<u64> = BTreeSet::new();
    let positions = snapshot::zero_based_tag_positions(my_tags);
    for tag in my_tags {
        let id = i64::try_from(tag.id).unwrap_or(0);
        if id == 0 {
            continue;
        }
        builder
            .add_my_tag(
                id,
                i64::from(positions.get(&tag.id).copied().unwrap_or(0)),
                &tag.name,
                i64::from(tag.attribute),
                i64::try_from(tag.parent).unwrap_or(0),
            )
            .map_err(ExportError::from)?;
        known_tags.insert(tag.id);
    }

    add_tracks(&mut builder, tracks, &known_tags, &retained_artwork.albums, &image_ids)?;
    for row in retained_recommendations(before, tracks, existing_database)? {
        builder.add_recommendation(row.first, row.second, row.rating, row.created).map_err(ExportError::from)?;
    }

    let positions = sibling_positions(playlists);
    for (i, playlist) in playlists.iter().enumerate() {
        let playlist_id = i64::from(playlist_ids[i]);
        let parent = playlists.iter().position(|p| p.id != 0 && p.id == playlist.parent_id).map_or(0, |p| i64::from(playlist_ids[p]));
        builder
            .add_playlist_node(playlist_id, &playlist.name, parent, i64::from(positions[i]), playlist.folder)
            .map_err(ExportError::from)?;
        let mut position: i64 = 0;
        for &track_index in &playlist.track_indices {
            let Some(Some(export_id)) = export_ids.get(track_index).copied() else { continue };
            position += 1;
            builder
                .add_to_playlist(playlist_id, i64::from(export_id), position)
                .map_err(ExportError::from)?;
        }
    }

    for (playlist, path) in &retained_artwork.playlists {
        let Some(&image) = image_ids.get(path.as_str()) else { continue };
        builder.set_playlist_image(*playlist, image).map_err(ExportError::from)?;
    }

    // The date only, which is what rekordbox's own export carries. The
    // device name is the one the stick has been given, and empty until
    // then: rekordbox writes it empty on a fresh export [OBS 7.2.11].
    if let Some(path) = existing_database.filter(|p| p.exists()) {
        let previous = snapshot::open_catalog_copy(path)?;
        builder.preserve_cues(previous.database()).map_err(|error| match error {
            rbl_onelibrary::build::CarryCuesError::Read(error) => ExportError::one_library_read(error),
            rbl_onelibrary::build::CarryCuesError::Write(error) => ExportError::from(error),
        })?;
    }
    for track in tracks {
        if let Some(cues) = &track.cues {
            let retained = before.hot_cue_banks.retain_matching_cues(track.export_id, cues)?;
            let replacement = cues.iter().enumerate().filter_map(|(index, cue)| {
                (!retained.matched_input.contains(&index)).then_some(cue)
            });
            builder.replace_cues_preserving(i64::from(track.export_id), replacement, &retained.native_ids).map_err(ExportError::from)?;
        }
    }
    write_hot_cue_banks(&mut builder, &before.hot_cue_banks, tracks, &retained_artwork.banks, &image_ids)?;
    for history in &before.history {
        builder.add_history(history.id, &history.name, history.parent, history.sequence, history.folder).map_err(ExportError::from)?;
        for (position, id) in history.tracks.iter().enumerate() {
            builder.add_history_track(history.id, i64::from(*id), i64::try_from(position + 1).unwrap_or(0)).map_err(ExportError::from)?;
        }
    }
    let created = rbl_core::time::local_date();
    builder.finish(&settings.device_name, &created, master_db_id).map_err(ExportError::from)?;
    rbl_core::durable::replace(&staged, &path).map_err(context("could not write exportLibrary.db: could not stage it".into()))?;
    Ok(())
}

#[derive(Default)]
struct RetainedArtwork {
    playlists: BTreeMap<u32, String>,
    albums: BTreeMap<u32, AlbumCover>,
    banks: BTreeMap<u32, String>,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct AlbumCover {
    original_album: Option<i64>,
    path: String,
}

impl RetainedArtwork {
    fn paths(&self) -> impl Iterator<Item = &String> {
        self.playlists.values().chain(self.albums.values().map(|cover| &cover.path)).chain(self.banks.values())
    }

    fn verify(&self, after: &snapshot::Snapshot) -> Result<()> {
        let expected_playlists: BTreeMap<_, _> = self.playlists.iter()
            .map(|(&id, path)| (id, Some(path.clone()))).collect();
        let expected_albums: BTreeMap<_, _> = self.albums.iter()
            .map(|(&id, cover)| (id, Some(cover.path.clone()))).collect();
        if after.playlist_artwork != expected_playlists || after.album_artwork_by_track != expected_albums {
            return Err(ExportError::Conflict("The staged OneLibrary artwork did not verify. The USB was left as it was.".into()));
        }
        let mut albums = BTreeMap::new();
        for (&track, cover) in &self.albums {
            let Some(original) = cover.original_album else { continue };
            let Some(&published) = after.covered_album_ids.get(&track) else {
                return Err(ExportError::Conflict("A staged OneLibrary album link could not be verified.".into()));
            };
            if albums.insert(original, published).is_some_and(|prior| prior != published) {
                return Err(ExportError::Conflict("The staged OneLibrary catalog split an existing album.".into()));
            }
        }
        if albums.values().collect::<BTreeSet<_>>().len() != albums.len() {
            return Err(ExportError::Conflict("The staged OneLibrary catalog combined distinct albums.".into()));
        }
        Ok(())
    }
}

fn retained_bank_artwork(root: &Path, banks: &snapshot::HotCueBanks) -> Result<BTreeMap<u32, String>> {
    use snapshot::HotCueBankArtwork;
    let mut paths = BTreeMap::new();
    for bank in &banks.banks {
        match &bank.artwork {
            HotCueBankArtwork::Absent | HotCueBankArtwork::Unassigned(_) => {}
            HotCueBankArtwork::Path(path) if !path.is_empty() && checked_under(root, path)?.is_file() => {
                paths.insert(bank.id, path.clone());
            }
            _ => return Err(ExportError::Conflict(format!("OneLibrary Hot Cue Bank {} has missing artwork on the USB.", bank.id))),
        }
    }
    Ok(paths)
}

fn write_hot_cue_banks(
    builder: &mut rbl_onelibrary::build::Builder, banks: &snapshot::HotCueBanks, tracks: &[OneLibraryTrack],
    artwork: &BTreeMap<u32, String>, images: &BTreeMap<&str, u32>,
) -> Result<()> {
    for id in banks.retained_tracks()? {
        if !tracks.iter().any(|track| track.export_id == id) {
            return Err(snapshot::hot_cue_bank_conflict(id));
        }
    }
    for bank in &banks.banks {
        let image = match bank.artwork {
            snapshot::HotCueBankArtwork::Unassigned(id) => Some(id),
            _ => artwork.get(&bank.id).and_then(|path| images.get(path.as_str())).map(|id| i64::from(*id)),
        };
        builder.add_hot_cue_bank(bank.id, bank.position, bank.name.as_deref(), image, bank.attribute, bank.parent)
            .map_err(ExportError::from)?;
    }
    for member in &banks.members {
        builder.add_hot_cue_bank_entry(member.bank, member.cue, member.position).map_err(ExportError::from)?;
    }
    Ok(())
}

/// A retained playlist or album cover as the stick holds it now.
enum RetainedCover<'a> {
    Kept(&'a String),
    /// Its image file is gone from the stick (`Some`), or its image row is
    /// (`None`).
    Lost(Option<String>),
}

/// Artwork is optional on a stick, so a lost cover leaves its playlist or
/// album blank and the sync goes on (#1437), as a track whose cover file is
/// missing already does. A path outside the stick is still refused.
fn retained_cover<'a>(root: &Path, cover: Option<&'a String>) -> Result<RetainedCover<'a>> {
    let Some(path) = cover.filter(|path| !path.is_empty()) else { return Ok(RetainedCover::Lost(None)) };
    Ok(if checked_under(root, path)?.is_file() { RetainedCover::Kept(path) } else { RetainedCover::Lost(Some(path.clone())) })
}

fn is_lost_cover_warning(warning: &ExportWarning) -> bool {
    matches!(warning.reason.as_str(), "playlist-artwork-missing" | "album-artwork-missing")
}

fn lost_cover_warning(title: &str, reason: &str, path: Option<String>) -> ExportWarning {
    ExportWarning { track_id: 0, title: title.to_owned(), reason: reason.into(), detail: path }
}

/// Keep artwork on a playlist only after reconciliation has identified its
/// device row. A new playlist can reuse an old numeric ID on first export.
fn retained_playlist_artwork(
    root: &Path, before: &snapshot::Snapshot, playlists: &[SourcePlaylist], warnings: &mut Vec<ExportWarning>,
) -> Result<BTreeMap<u32, String>> {
    let mut retained = BTreeMap::new();
    for playlist in playlists {
        let Some(cover) = before.playlist_artwork.get(&playlist.device_id) else { continue };
        match retained_cover(root, cover.as_ref())? {
            RetainedCover::Kept(path) => { retained.insert(playlist.device_id, path.clone()); }
            RetainedCover::Lost(path) => warnings.push(lost_cover_warning(&playlist.name, "playlist-artwork-missing", path)),
        }
    }
    Ok(retained)
}

fn retained_album_artwork(
    root: &Path, before: &snapshot::Snapshot, tracks: &[SourceTrack], ids: &[u32], warnings: &mut Vec<ExportWarning>,
) -> Result<BTreeMap<u32, AlbumCover>> {
    if before.album_artwork_by_track.is_empty() {
        return Ok(BTreeMap::new());
    }
    let known: BTreeMap<_, _> = before.one.iter().flat_map(|library| &library.tracks)
        .map(|track| (track.id, track.album.as_str())).collect();
    let mut retained = BTreeMap::new();
    let mut lost_albums = BTreeSet::new();
    for (track, &id) in tracks.iter().zip(ids) {
        let Some(device) = &track.device else { continue };
        let Some(cover) = before.album_artwork_by_track.get(&device.id) else { continue };
        if known.get(&device.id) != Some(&track.album.as_str()) {
            continue;
        }
        let path = match retained_cover(root, cover.as_ref())? {
            RetainedCover::Kept(path) => path,
            RetainedCover::Lost(path) => {
                // One warning per album, however many of its tracks are synced.
                if lost_albums.insert((before.covered_album_ids.get(&device.id).copied(), track.album.as_str())) {
                    warnings.push(lost_cover_warning(&track.album, "album-artwork-missing", path));
                }
                continue;
            }
        };
        retained.insert(id, AlbumCover { original_album: before.covered_album_ids.get(&device.id).copied(), path: path.clone() });
    }
    Ok(retained)
}

fn write_artwork_images<'a>(
    builder: &mut rbl_onelibrary::build::Builder,
    track_images: &'a [(u32, String)],
    retained: &'a RetainedArtwork,
) -> Result<BTreeMap<&'a str, u32>> {
    for (id, path) in track_images {
        builder.add_image(i64::from(*id), path).map_err(ExportError::from)?;
    }
    let mut image_ids: BTreeMap<&str, _> = track_images.iter().map(|(id, path)| (path.as_str(), *id)).collect();
    let mut highest = track_images.iter().map(|(id, _)| *id).max().unwrap_or(0);
    for path in retained.paths() {
        if let std::collections::btree_map::Entry::Vacant(entry) = image_ids.entry(path.as_str()) {
            highest = highest.checked_add(1).ok_or_else(|| ExportError::Conflict("OneLibrary artwork IDs are exhausted".into()))?;
            builder.add_image(i64::from(highest), path).map_err(ExportError::from)?;
            entry.insert(highest);
        }
    }
    Ok(image_ids)
}

fn retained_recommendations(
    before: &snapshot::Snapshot,
    tracks: &[OneLibraryTrack],
    existing_database: Option<&Path>,
) -> Result<Vec<snapshot::Recommendation>> {
    if before.recommendations.is_empty() {
        return Ok(Vec::new());
    }
    let previous: BTreeMap<_, _> = before.one.iter().flat_map(|library| &library.tracks)
        .map(|track| (track.id, track)).collect();
    let key = |path: &str| path_key(path.trim_start_matches('/'));
    let mut previous_paths = BTreeMap::<_, usize>::new();
    for track in previous.values() {
        *previous_paths.entry(key(&track.path)).or_default() += 1;
    }
    let mut next = BTreeMap::new();
    for track in tracks {
        next.entry(key(&track.audio_path))
            .and_modify(|candidate| *candidate = None).or_insert(Some(track));
    }
    let mut files = existing_database.and_then(|path| path.parent()?.parent()?.parent())
        .map(device_library::StickFiles::new);
    let endpoints: BTreeSet<_> = before.recommendations.iter().flat_map(|row| [row.first, row.second]).collect();
    let mut ids = BTreeMap::new();
    for id in endpoints {
        let ambiguous = || ExportError::Conflict(format!(
            "OneLibrary recommendations reference track {id}, whose recording could not be verified for this export. Nothing was changed."
        ));
        let old = previous.get(&id).ok_or_else(ambiguous)?;
        let path = key(&old.path);
        let Some(candidate) = next.get(&path) else { continue };
        let new = candidate.ok_or_else(ambiguous)?;
        let new_owner = (new.master_db_id, new.library_id);
        let same_file = old.path.trim_start_matches('/') == new.audio_path.trim_start_matches('/')
            || files.as_mut().is_some_and(|files| files.plain_file_identity(&old.path).is_some_and(|id| {
                files.plain_file_identity(&new.audio_path) == Some(id)
            }));
        if path.is_empty() || previous_paths.get(&path) != Some(&1) || !same_file
            || before.identity.get(&id).is_some_and(|&owner| snapshot::conflicting_owners(owner, new_owner))
        {
            return Err(ambiguous());
        }
        ids.insert(id, new.export_id);
    }
    Ok(before.recommendations.iter().filter_map(|row| row.remap(&ids)).collect())
}

/// Interns each track's lookups, adds it, and tags it — the part of
/// [`write_one_library`] with a body per track rather than per collection.
fn add_tracks(
    builder: &mut rbl_onelibrary::build::Builder,
    tracks: &[OneLibraryTrack],
    known_tags: &BTreeSet<u64>,
    album_covers: &BTreeMap<u32, AlbumCover>,
    image_ids: &BTreeMap<&str, u32>,
) -> Result<()> {
    use rbl_onelibrary::build::{LookupTable, Track};
    let mut albums_with_covers = BTreeMap::new();
    for track in tracks {
        let artist = builder.intern(LookupTable::Artist, &track.artist).map_err(ExportError::from)?;
        let album = if let Some(cover) = album_covers.get(&track.export_id) {
            let image = image_ids.get(cover.path.as_str()).ok_or_else(|| ExportError::Conflict("The retained album artwork was not staged".into()))?;
            match albums_with_covers.entry((track.album.as_str(), cover)) {
                std::collections::btree_map::Entry::Occupied(entry) => *entry.get(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    *entry.insert(builder.add_album_with_image(&track.album, *image).map_err(ExportError::from)?)
                }
            }
        } else {
            builder.intern(LookupTable::Album, &track.album).map_err(ExportError::from)?
        };
        let genre = builder.intern(LookupTable::Genre, &track.genre).map_err(ExportError::from)?;
        let label = builder.intern(LookupTable::Label, &track.label).map_err(ExportError::from)?;
        let key = builder.intern(LookupTable::Key, &track.key).map_err(ExportError::from)?;
        builder
            .add_track(&Track {
                metadata: track.metadata.clone(),
                file_type: i64::from(output_audio_file_type(&track.file_name, &track.metadata)),
                year: i64::from(track.year), release_date: track.release_date.clone(),
                bitrate: i64::from(track.bitrate), sample_rate: i64::from(track.sample_rate),
                content_id: i64::from(track.export_id),
                title: track.title.clone(),
                artist_id: Some(artist),
                album_id: Some(album),
                genre_id: Some(genre),
                label_id: Some(label),
                key_id: Some(key),
                color_id: Some(i64::from(track.color_id)),
                bpm_x100: i64::from(track.bpm_x100),
                length: i64::from(track.duration_sec),
                track_no: i64::from(track.metadata.track_number),
                path: track.audio_path.clone(),
                file_name: track.file_name.clone(),
                file_size: i64::try_from(track.file_size).unwrap_or(i64::MAX),
                master_db_id: i64::try_from(track.master_db_id).unwrap_or(0),
                master_content_id: i64::try_from(track.library_id).unwrap_or(0),
                analysis_path: track.analysis_path.clone(),
                // OneLibrary stores star counts; XML's 51 scale does not apply.
                rating: i64::from(track.rating),
                comment: track.comment.clone(),
                date_added: track.date_added.clone(),
                image_id: (track.image_id != 0).then_some(i64::from(track.image_id)),
            })
            .map_err(ExportError::from)?;
        for tag in &track.my_tags {
            if !known_tags.contains(tag) {
                continue;
            }
            builder
                .tag_track(i64::try_from(*tag).unwrap_or(0), i64::from(track.export_id))
                .map_err(ExportError::from)?;
        }
    }
    Ok(())
}

/// Copies a file's bytes and nothing else, reading the next chunk while the
/// last one is being written.
///
/// `std::fs::copy` on macOS carries extended attributes along, and on a
/// FAT stick each of those becomes an `AppleDouble` `._` file, so only the
/// data goes. The read and the write are on different devices — the export
/// measured 11.6 MB/s from an SD card into a stick that takes 48 MB/s [OBS
/// 2026-09-17] — so they overlap: a reader fills a short queue of chunks
/// and the writer drains it, and a track costs the slower of the two
/// rather than their sum.
fn copy_data(from: &Path, to: &Path) -> std::io::Result<u64> {
    copy_data_with_durability(from, to, true)
}

/// A staged image is flushed as a batch by `Publication::commit`; syncing it
/// here as well only makes removable media wait twice for the same bytes.
fn copy_staged(from: &Path, to: &Path) -> std::io::Result<u64> {
    copy_data_with_durability(from, to, false)
}

fn copy_staged_observed(from: &Path, to: &Path, progress: &mut dyn FnMut(u64, u64) -> bool) -> std::io::Result<(u64, u64)> {
    copy_data_observed(from, to, false, progress).map_err(CopyIoError::into_io)
}

fn copy_data_with_durability(from: &Path, to: &Path, durable: bool) -> std::io::Result<u64> {
    copy_data_observed(from, to, durable, &mut |_, _| true).map(|(size, _)| size).map_err(CopyIoError::into_io)
}

enum CopyIoError {
    Source(std::io::Error),
    Destination(std::io::Error),
    Other(std::io::Error),
}

impl CopyIoError {
    fn into_io(self) -> std::io::Error {
        match self {
            Self::Source(error) | Self::Destination(error) | Self::Other(error) => error,
        }
    }
}

fn copy_data_observed(from: &Path, to: &Path, durable: bool, progress: &mut dyn FnMut(u64, u64) -> bool) -> std::result::Result<(u64, u64), CopyIoError> {
    use std::io::{Read, Write};
    let mut source = std::fs::File::open(from).map_err(CopyIoError::Source)?;
    let total = source.metadata().map_err(CopyIoError::Source)?.len();
    let parent = to.parent().unwrap_or(Path::new("."));
    if fs2::available_space(parent).map_err(CopyIoError::Destination)? < total {
        return Err(CopyIoError::Destination(std::io::Error::new(std::io::ErrorKind::StorageFull, "Not enough space to stage the audio while keeping the previous library")));
    }
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    let staging = tempfile::NamedTempFile::new_in(parent).map_err(CopyIoError::Destination)?;
    let mut target = staging.reopen().map_err(CopyIoError::Destination)?;
    let (send, receive) = std::sync::mpsc::sync_channel::<Vec<u8>>(COPY_QUEUE);
    let (ack, acknowledgements) = std::sync::mpsc::channel();
    let mut acknowledged = 0;
    let writer = std::thread::spawn(move || -> std::io::Result<u64> {
        let mut total: u64 = 0;
        for chunk in receive {
            target.write_all(&chunk)?;
            total += chunk.len() as u64;
            let _ = ack.send(total);
        }
        if durable { rbl_core::durable::flush(&target)?; }
        Ok(total)
    });
    let read_result = (|| -> std::result::Result<(), CopyIoError> {
        loop {
            if let Some(done) = acknowledgements.try_iter().last() { acknowledged = done; }
            if !progress(acknowledged, total) { return Err(CopyIoError::Other(std::io::Error::new(std::io::ErrorKind::Interrupted, "Export stopped"))); }
            let mut buffer = vec![0_u8; COPY_BUFFER];
            #[cfg(all(test, any(unix, windows)))]
            inject_copy_error(from, CopyFault::Read).map_err(CopyIoError::Source)?;
            let read = source.read(&mut buffer).map_err(CopyIoError::Source)?;
            if read == 0 {
                return Ok(());
            }
            buffer.truncate(read);
            incremental::read_bytes(from, read as u64);
            for byte in &buffer { hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3); }
            if send.send(buffer).is_err() {
                // The writer stopped early; its error is the one to report.
                return Ok(());
            }
        }
    })();
    drop(send);
    let written = writer
        .join()
        .map_err(|_| CopyIoError::Other(std::io::Error::other("the copy's writer thread panicked")))?
        .map_err(CopyIoError::Destination)?;
    read_result?;
    if !progress(written, total) { return Err(CopyIoError::Other(std::io::Error::new(std::io::ErrorKind::Interrupted, "Export stopped"))); }
    #[cfg(all(test, any(unix, windows)))]
    inject_copy_error(from, CopyFault::Persist).map_err(CopyIoError::Destination)?;
    staging.persist(to).map_err(|error| CopyIoError::Destination(error.error))?;
    if durable { rbl_core::durable::sync_dir(parent).map_err(CopyIoError::Destination)?; }
    Ok((written, hash))
}

#[cfg(all(test, any(unix, windows)))]
#[derive(Clone, Copy, Eq, PartialEq)]
enum CopyFault {
    Read,
    Persist,
}

#[cfg(all(test, any(unix, windows)))]
thread_local! {
    static COPY_FAULT: std::cell::RefCell<Option<(PathBuf, CopyFault)>> = const { std::cell::RefCell::new(None) };
}

#[cfg(all(test, any(unix, windows)))]
fn inject_copy_error(source: &Path, point: CopyFault) -> std::io::Result<()> {
    COPY_FAULT.with_borrow_mut(|fault| {
        if fault.as_ref().is_some_and(|(path, expected)| path == source && *expected == point) {
            fault.take();
            return Err(std::io::Error::from_raw_os_error(USB_MEDIA_FAILURE_CODES[0]));
        }
        Ok(())
    })
}

/// Chunks the reader may run ahead of the writer by.
const COPY_QUEUE: usize = 4;

/// One megabyte: large enough that a 13 MB track is a dozen writes, small
/// enough not to matter on a laptop.
const COPY_BUFFER: usize = 1 << 20;

/// The files rekordbox copies from its own settings directory to every
/// stick it exports to: the player and mixer "My Settings" and the DJ
/// profile [OBS 7.2.11, byte-identical to the files in
/// `rbl_core::paths::rekordbox_settings_dir`].
pub const MY_SETTINGS_FILES: [&str; 4] = ["MYSETTING.DAT", "MYSETTING2.DAT", "DJMMYSETTING.DAT", "djprofile.nxs"];

/// Puts the My Settings files from `source` on the stick, as rekordbox
/// does on export. A file the stick already has is kept: it is the DJ's
/// own, set on a player. Returns how many were written; `source` absent or
/// empty writes none, which is not an error — a machine without rekordbox
/// has none to give.
pub fn copy_my_settings(destination: &Path, source: &Path) -> Result<usize> {
    let pioneer = export_root(destination);
    let mut written = 0;
    for name in MY_SETTINGS_FILES {
        let from = source.join(name);
        let to = pioneer.join(name);
        if !from.is_file() || to.exists() {
            continue;
        }
        rbl_core::durable::create_dir_all(&pioneer)?;
        copy_data(&from, &to)?;
        written += 1;
    }
    Ok(written)
}

/// Whether every source a published track depends on still has the revision
/// the sync started from. A track left out of this sync (its source changed
/// while being prepared, or could not be read) is not published, so its source
/// and analysis files are not compared, unless a published track shares them.
/// Its start-of-sync stamp stays in the receipt, so the next sync looks again.
fn sources_unchanged(
    requested: &[SourceTrack],
    planned: &[SourceTrack],
    left_out: &BTreeSet<usize>,
    started: &BTreeMap<String, Option<incremental::FileRevision>>,
) -> Result<bool> {
    let sources = |kept: bool| -> BTreeSet<&Path> {
        planned.iter().enumerate()
            .filter(|(index, _)| left_out.contains(index) != kept)
            .map(|(_, track)| track.source_path.as_path())
            .collect()
    };
    let (kept, dropped) = (sources(true), sources(false));
    let depends: Vec<SourceTrack> = requested.iter()
        .filter(|track| !dropped.contains(track.source_path.as_path()) || kept.contains(track.source_path.as_path()))
        .cloned().collect();
    Ok(incremental::inputs(&depends)?.iter().all(|(path, revision)| started.get(path) == Some(revision)))
}

/// An I/O error that says what was being done when it happened, keeping its
/// kind; the bare OS text ("No such file or directory") names nothing a
/// user can act on.
/// Records a track the export is going on without.
fn fail_track(report: &mut ExportReport, track: &SourceTrack, reason: &str) {
    tracing::warn!(title = %track.title, path = %track.source_path.display(), %reason, "track left out of the export");
    report.failed.push(format!("{}: {reason}", track.title));
}

fn destination_audio_read_failed(destination: &Path, source: &Path, error: &std::io::Error) -> bool {
    (is_usb_media_io(error) || is_device_gone(error))
        && prepared_audio::source_is_destination(destination, source)
}

// An export-stopping failure leaves the stage unpublished. A per-track
// failure follows the ordinary copy reporting and cleanup path.
fn stage_direct_conversion(track: &SourceTrack, destination: &Path, staged_audio: &Path,
    format: rbl_audio::compatibility::Target, carried: bool,
    progress: &mut dyn FnMut(u64, Option<u64>) -> bool) -> Result<std::io::Result<u64>> {
    use rbl_audio::compatibility::{convert_to_target_classified, ConversionError};
    // Every conversion was shown to fit before the sync began; the limit is
    // the last guard, so no file past it is ever written to the stick.
    let converted = convert_to_target_classified(&track.source_path, staged_audio, format, fat_limit::limit(destination), progress);
    #[cfg(all(test, any(unix, windows)))]
    let converted = converted.and_then(|bytes| {
        inject_copy_error(&track.source_path, CopyFault::Read)
            .map_err(|error| ConversionError::Source(rbl_audio::AudioError::Io(error)))?;
        Ok(bytes)
    });
    #[cfg(test)]
    let converted = converted.and_then(|bytes| DIRECT_CONVERSION_FINISH_FAULT.with(|fault| {
        fault.take().map_or(Ok(bytes), |code| Err(ConversionError::Destination(std::io::Error::from_raw_os_error(code))))
    }));
    match converted {
        Err(ConversionError::Cancelled) => Err(ExportError::Cancelled),
        // The size guard stopped it at the destination's file size limit:
        // the sync stops with that said, as the check before it would have.
        Err(ConversionError::Destination(error)) if fat_limit::guard_stopped(destination, staged_audio, &error) => Err(
            fat_limit::guard_refusal(destination, &track.title)),
        Err(ConversionError::Destination(error)) if is_usb_media_io(&error)
            || error.kind() == std::io::ErrorKind::StorageFull => Err(error.into()),
        Err(ConversionError::Destination(error)) if is_device_gone(&error) => Err(ExportError::DeviceGone),
        Err(ConversionError::Source(rbl_audio::AudioError::Io(error)))
            if destination_audio_read_failed(destination, &track.source_path, &error) =>
            Err(prepared_audio::source_io_error(error, true)),
        Err(ConversionError::Source(rbl_audio::AudioError::Io(error))) if carried => Err(ExportError::unreadable_source(track, error)),
        Err(ConversionError::Source(error)) if carried => Err(ExportError::AudioSourceIo(
            std::io::Error::other(format!("{}: {error}", track.title)))),
        result => Ok(result.map_err(|error| std::io::Error::other(format!("{}: {error}", track.title)))),
    }
}

#[cfg(test)]
thread_local! {
    static DIRECT_CONVERSION_FINISH_FAULT: std::cell::Cell<Option<i32>> = const { std::cell::Cell::new(None) };
}

fn context(what: String) -> impl Fn(std::io::Error) -> std::io::Error {
    move |error| std::io::Error::new(error.kind(), format!("{what}: {error}"))
}

/// Errors that mean the media was unplugged or stopped answering mid-write.
///
/// The raw numbers differ by OS: on Windows 5, 6 and 19 are
/// `ERROR_ACCESS_DENIED`, `ERROR_INVALID_HANDLE` and `ERROR_WRITE_PROTECT`,
/// which say nothing about the device going away, so they are not matched
/// there.
fn is_device_gone(e: &std::io::Error) -> bool {
    #[cfg(unix)]
    // ENXIO, ENODEV, EIO
    const CODES: &[i32] = &[6, 19, 5];
    #[cfg(windows)]
    // ERROR_NOT_READY, ERROR_DEV_NOT_EXIST, ERROR_DEVICE_NOT_CONNECTED
    const CODES: &[i32] = &[21, 55, 1167];
    #[cfg(not(any(unix, windows)))]
    const CODES: &[i32] = &[];
    e.raw_os_error().is_some_and(|code| CODES.contains(&code))
}

/// OS errors for a device read or write that failed while the volume may still be mounted.
#[cfg(unix)]
pub const USB_MEDIA_FAILURE_CODES: &[i32] = &[5];
#[cfg(windows)]
pub const USB_MEDIA_FAILURE_CODES: &[i32] = &[23, 483, 1117];
#[cfg(not(any(unix, windows)))]
pub const USB_MEDIA_FAILURE_CODES: &[i32] = &[];

/// EIO on Unix, or CRC, device hardware and I/O device errors on Windows.
/// Recovery errors may contain arbitrary file names, so check the actual
/// error sources and the narrowly formatted tempfile error. The caller must
/// first know that this error came from the destination.
#[must_use]
pub fn is_usb_media_io(error: &std::io::Error) -> bool {
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(inner) = source {
        if let Some(io) = inner.downcast_ref::<std::io::Error>() {
            if io.raw_os_error().is_some_and(|code| USB_MEDIA_FAILURE_CODES.contains(&code)) {
                return true;
            }
            source = io.get_ref().map(|inner| inner as _);
        } else {
            source = inner.source();
            // tempfile's opaque leaf exposes the OS error only at the
            // start of "<OS error> at path <quoted path>". Never scan the path.
            if source.is_none() {
                let text = inner.to_string();
                if USB_MEDIA_FAILURE_CODES.iter().any(|&code| {
                    let os_error = std::io::Error::from_raw_os_error(code).to_string();
                    text.strip_prefix(&os_error)
                        .is_some_and(|tail| tail.starts_with(" at path \"") && tail.ends_with('"'))
                }) {
                    return true;
                }
            }
        }
    }
    false
}

/// Re-reads an export with the independent parser and checks it is coherent.
///
/// A writer that verifies itself proves little; this reads the file back the
/// same way a player would and confirms the tracks and playlists survived.
pub use verification::VerifyReport;
pub fn verify(destination: &Path) -> Result<VerifyReport> {
    // Recovery publishes whatever catalog an interrupted sync staged, so a
    // journal that would leave a My Tag exportExt.pdb cannot describe is
    // refused here exactly as the sync refuses it, before anything is
    // recovered. Only a stick with a journal is looked at: a stick that merely
    // holds such a tag verifies as it always did.
    if destination.join(PUBLICATION).symlink_metadata().is_ok() {
        check_settled_my_tags(destination, &[])?;
    }
    recover(destination)?;
    let mut report = verification::verify(destination)?;
    report.catalogs = Some(catalogs::inspect(destination));
    Ok(report)
}

pub fn verify_databases(destination: &Path) -> Result<VerifyReport> {
    verification::verify_databases(destination)
}

/// What a failed verification found, as one clause: the problems, then
/// the audio it could not find, without an empty list when there is none.
#[must_use]
pub fn verification_failure(report: &VerifyReport) -> String {
    let mut problems = report.errors.clone();
    if !report.parsed && problems.is_empty() {
        problems.push("the databases could not be read back".to_owned());
    }
    if !report.missing_audio.is_empty() {
        const SHOWN: usize = 3;
        let missing = report.missing_audio.iter().take(SHOWN).cloned().collect::<Vec<_>>().join(", ");
        let more = report.missing_audio.len().saturating_sub(SHOWN);
        problems.push(if more > 0 { format!("audio missing: {missing} and {more} more") } else { format!("audio missing: {missing}") });
    }
    problems.join("; ")
}

const PUBLICATION: &str = ".rbxport-publication";

/// Complete an interrupted export before reading or changing the device.
///
/// An export that stopped part way leaves its journal on the device, and
/// this finishes it. When the device was written to since, which rekordbox
/// does by itself the moment it sees the stick, the journal cannot be
/// finished without overwriting those writes, and refusing left the stick
/// unusable until it was reformatted (#229). Instead the interrupted export
/// is settled around those writes, finished or rolled back depending on
/// which generation the other writer saw (see
/// `rbl_core::durable::Publication::set_aside`), and its journal is set aside
/// under `rbxport/recovered-<ms>/` in the library root, so the next export
/// starts from the device as it is now.
pub fn recovery_pending(destination: &Path) -> bool { destination.join(PUBLICATION).exists() }

/// Recovers `destination` by path alone, with no volume to check it against.
///
/// For callers that hold no reservation: a browse, a verify, the panels that
/// edit one device on demand. A workflow that reserved or captured the
/// stick's [`VolumeIdentity`](rbl_core::durable::VolumeIdentity) must call
/// [`recover_bound`] instead, or a mount path that vanished or now names
/// another disk is recovered as if it were the stick (#662).
pub fn recover(destination: &Path) -> std::io::Result<()> { recover_checked(destination, None) }

/// [`recover`] for a destination whose volume a job captured at its start.
/// Every step that locks, replays, rolls back, sets aside or retires a journal
/// first requires `destination` to still name that volume, so a mount path
/// that vanished or now names another disk is refused instead of recovered (#662).
///
/// This is an identity check before and after each lock, not an atomic
/// guarantee: std has no descriptor-relative operations, so a swap between a
/// check and the next path operation is still possible; the next check refuses it.
pub fn recover_bound(destination: &Path, volume: &rbl_core::durable::VolumeIdentity) -> std::io::Result<()> {
    recover_checked(destination, Some(volume))
}

fn recover_checked(destination: &Path, bound: Option<&rbl_core::durable::VolumeIdentity>) -> std::io::Result<()> {
    if let Some(volume) = bound { volume.check(destination)?; }
    let recovered = if legacy_recovery::pending(destination) {
        rbl_core::durable::Publication::recover_with_bound(destination, PUBLICATION, bound, legacy_recovery::recover)
    } else {
        rbl_core::durable::Publication::recover_bound(destination, PUBLICATION, bound)
    };
    match recovered {
        // Settling does not cover relocated audio, so that journal is
        // still refused.
        Err(error) if rbl_core::durable::is_device_changed(&error) && destination.join(PUBLICATION).join(".moves.json").exists() => return Err(error),
        Err(error) if rbl_core::durable::is_device_changed(&error) => {
            let root_name = export_root_name(destination).unwrap_or("PIONEER");
            let keep = destination.join(root_name).join(format!("rbxport/recovered-{}", rbl_core::time::unix_millis()));
            if let Some(theirs) = rbl_core::durable::Publication::set_aside_bound(destination, PUBLICATION, &keep, bound)? {
                tracing::warn!(
                    device = %destination.display(),
                    kept = %keep.display(),
                    changed_by_another_writer = ?theirs,
                    %error,
                    "settled an interrupted export the device had changed since, keeping the other writer's files; the next export starts from the device as it is"
                );
            }
            Ok(())
        }
        other => other,
    }?;
    if rbl_core::durable::Publication::validation_pending(destination, PUBLICATION) {
        // The public verify entry point recovers first; calling it here would
        // recurse into this pending validation. Read independently, unlocked.
        let restored_library = catalogs::device_backup::verify_pending_restore(destination)?;
        let restored_catalog = if restored_library.is_none() { catalogs::verify_pending_restore(destination)? } else { None };
        let verified = restored_library.or(restored_catalog).unwrap_or_else(|| {
            verification::verify(destination).as_ref().is_ok_and(VerifyReport::is_ok)
        });
        if !verified {
            rbl_core::durable::Publication::rollback_pending_bound(destination, PUBLICATION, bound)?;
            return Err(std::io::Error::other("Interrupted export did not verify; previous generation restored"));
        }
        rbl_core::durable::Publication::finalize_pending_bound(destination, PUBLICATION, bound)?;
    }
    Ok(())
}

/// The files staged under `root`, relative to it, under the names they are
/// to be published as.
///
/// The directory listing is not that name on a stick mounted by macOS:
/// its FAT32 and exFAT drivers list every name in NFD while the export
/// writes NFC (`fat_safe`), and a FAT32 stick then refuses to rename the
/// file by its listed name [OBS 2026-10-08; see `rbl_core::durable`]. So a
/// listed path is published as the one of `named` it matches in NFC, which
/// is how the databases name it, and in NFC when it matches none.
fn staged_files(root: &Path, named: &[&str]) -> std::io::Result<Vec<PathBuf>> {
    fn walk(root: &Path, dir: &Path, files: &mut Vec<PathBuf>) -> std::io::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let file_type = match entry.file_type() {
                Ok(file_type) => file_type,
                // An AppleDouble companion can go with its file meanwhile.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            if file_type.is_dir() { walk(root, &entry.path(), files)?; }
            else { files.push(entry.path().strip_prefix(root).map_err(std::io::Error::other)?.to_owned()); }
        }
        Ok(())
    }
    let named: BTreeMap<PathBuf, PathBuf> = named
        .iter()
        .map(|path| {
            let path = PathBuf::from(path.trim_start_matches('/'));
            (rbl_core::durable::nfc_path(&path), path)
        })
        .collect();
    let mut files = Vec::new();
    walk(root, root, &mut files)?;
    let mut files: Vec<PathBuf> = files
        .into_iter()
        .filter(|p| p != Path::new(".moves.json"))
        .map(|listed| {
            let nfc = rbl_core::durable::nfc_path(&listed);
            named.get(&nfc).cloned().unwrap_or(nfc)
        })
        .collect();
    files.sort();
    files.dedup();
    Ok(files)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    #[cfg(any(unix, windows))]
    #[test]
    fn ordinary_copy_destination_io_preserves_previous_generation() {
        let source = tempfile::tempdir().unwrap();
        let destination = tempfile::tempdir().unwrap();
        let tracks = cached_audio_tracks(source.path());
        let root = destination.path();
        let sync = SyncSource { db_id: 42, ..Default::default() };
        let options = ExportOptions { sync: Some(&sync), ..Default::default() };
        export_with_options(root, &tracks[..1], &[cache_test_playlist(1)], &[], &options, &mut |_| {}).unwrap();
        let before = previous_export_bytes(root);
        let paths = staged_files(root, &[]).unwrap();

        COPY_FAULT.with_borrow_mut(|fault| *fault = Some((tracks[2].source_path.clone(), CopyFault::Persist)));
        let mut previous_copy_finished = false;
        let result = export_with_options(root, &tracks, &[cache_test_playlist(3)], &[], &options, &mut |event| {
            assert_ne!(event.stage, "publishing");
            previous_copy_finished |= event.stage == "copying" && event.title == tracks[1].title
                && event.bytes_done > 0 && event.bytes_done == event.bytes_total;
        }).unwrap_err();
        assert!(previous_copy_finished);
        assert!(matches!(result, ExportError::Io(ref error)
            if error.raw_os_error() == Some(USB_MEDIA_FAILURE_CODES[0])), "{result:?}");
        assert!(COPY_FAULT.with_borrow(Option::is_none));
        assert_eq!(previous_export_bytes(root), before);
        assert_eq!(staged_files(root, &[]).unwrap(), paths);
        assert!(!recovery_pending(root));
        assert!(verify(root).unwrap().is_ok());

        let retry = export_with_options(root, &tracks, &[cache_test_playlist(3)], &[], &options, &mut |_| {}).unwrap();
        assert_eq!((retry.tracks, retry.converted), (3, 0));
        assert_eq!(verify(root).unwrap().playlist_entries, 3);
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn ordinary_copy_source_io_skips_new_track_and_preserves_a_carried_track() {
        let source = tempfile::tempdir().unwrap();
        let destination = tempfile::tempdir().unwrap();
        let tracks = cached_audio_tracks(source.path());
        let root = destination.path();
        let sync = SyncSource { db_id: 42, ..Default::default() };
        let options = ExportOptions { sync: Some(&sync), ..Default::default() };
        export_with_options(root, &tracks[..1], &[cache_test_playlist(1)], &[], &options, &mut |_| {}).unwrap();

        COPY_FAULT.with_borrow_mut(|fault| *fault = Some((tracks[2].source_path.clone(), CopyFault::Read)));
        let report = export_with_options(root, &tracks, &[cache_test_playlist(3)], &[], &options, &mut |_| {}).unwrap();
        assert_eq!((report.tracks, report.converted), (2, 0));
        assert_eq!(report.failed.len(), 1);
        assert!(report.failed[0].contains(&tracks[2].title));
        assert_eq!(verify(root).unwrap().playlist_entries, 2);
        assert!(COPY_FAULT.with_borrow(Option::is_none));

        let before = previous_export_bytes(root);
        let paths = staged_files(root, &[]).unwrap();
        let mut carried = tracks[..2].to_vec();
        let mut changed_source = std::fs::read(&carried[1].source_path).unwrap();
        changed_source.extend(b"updated source");
        std::fs::write(&carried[1].source_path, changed_source).unwrap();
        // Change the source revision so the recorded destination is recopied.
        carried[1].title = "Changed source".into();
        COPY_FAULT.with_borrow_mut(|fault| *fault = Some((carried[1].source_path.clone(), CopyFault::Read)));
        let result = export_with_options(root, &carried, &[cache_test_playlist(2)], &[], &options, &mut |event| {
            assert_ne!(event.stage, "publishing");
        }).unwrap_err();
        assert!(result.source_io().is_some_and(|error| error.raw_os_error() == Some(USB_MEDIA_FAILURE_CODES[0])), "{result:?}");
        // It says which track's source failed, not only that one did.
        assert!(matches!(&result, ExportError::TrackSourceIo { title, .. } if title == "Changed source"), "{result:?}");
        assert!(COPY_FAULT.with_borrow(Option::is_none));
        assert_eq!(previous_export_bytes(root), before);
        assert_eq!(staged_files(root, &[]).unwrap(), paths);
        assert!(!recovery_pending(root));
        assert!(verify(root).unwrap().is_ok());
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn direct_conversion_destination_io_preserves_previous_generation() {
        let source = tempfile::tempdir().unwrap();
        let tracks = cached_audio_tracks(source.path());
        let unusable_cache = source.path().join("not-a-directory");
        std::fs::write(&unusable_cache, b"leave this file alone").unwrap();
        let cache = cache::PreparationCache::new(unusable_cache.clone());
        let sync = SyncSource { db_id: 42, ..Default::default() };

        // Both the uncached entry and the fallback to direct conversion
        // after internal-cache preparation fails share the same guard.
        for cache in [None, Some(&cache)] {
            let destination = tempfile::tempdir().unwrap();
            let root = destination.path();
            let options = ExportOptions { cache, sync: Some(&sync),
                compatibility: Some(CompatibilityFormat::Wav), ..Default::default() };
            export_with_options(root, &tracks[..1], &[cache_test_playlist(1)], &[], &options, &mut |_| {}).unwrap();
            let before = previous_export_bytes(root);
            let prior_paths = staged_files(root, &[]).unwrap();
            let mut injected = false;
            let failed = export_with_options(root, &tracks, &[cache_test_playlist(3)], &[], &options, &mut |event| {
                assert_ne!(event.stage, "publishing");
                if !injected && event.stage == "converting" && event.title == tracks[2].title {
                    DIRECT_CONVERSION_FINISH_FAULT.with(|fault| fault.set(Some(USB_MEDIA_FAILURE_CODES[0])));
                    injected = true;
                }
            }).unwrap_err();
            assert!(injected);
            assert!(DIRECT_CONVERSION_FINISH_FAULT.with(|fault| fault.get().is_none()));
            assert!(matches!(failed, ExportError::Io(ref error)
                if error.raw_os_error() == Some(USB_MEDIA_FAILURE_CODES[0])), "{failed:?}");
            assert_eq!(previous_export_bytes(root), before);
            assert_eq!(staged_files(root, &[]).unwrap(), prior_paths);
            assert!(!recovery_pending(root));
            assert!(verify(root).unwrap().is_ok());

            let retried = export_with_options(root, &tracks, &[cache_test_playlist(3)], &[], &options, &mut |_| {}).unwrap();
            assert_eq!(retried.tracks, 3);
            assert_eq!(retried.converted, 2);
            assert_eq!(verify(root).unwrap().playlist_entries, 3);
        }
        assert_eq!(std::fs::read(unusable_cache).unwrap(), b"leave this file alone");
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn destination_audio_read_error_aborts_new_ordinary_direct_and_cached_tracks() {
        let source = tempfile::tempdir().unwrap();
        let cache_root = tempfile::tempdir().unwrap();
        let cache = cache::PreparationCache::new(cache_root.path().to_owned());
        let sync = SyncSource { db_id: 42, ..Default::default() };
        let tracks = cached_audio_tracks(source.path());
        for (compatibility, cache) in [
            (None, None),
            (Some(CompatibilityFormat::Wav), None),
            (Some(CompatibilityFormat::Wav), Some(&cache)),
        ] {
            let destination = tempfile::tempdir().unwrap();
            let root = destination.path();
            let mut tracks = tracks.clone();
            let options = ExportOptions { cache, sync: Some(&sync), compatibility, ..Default::default() };
            export_with_options(root, &tracks[..1], &[cache_test_playlist(1)], &[], &options, &mut |_| {}).unwrap();

            let device_source = root.join("PIONEER").join("collection-source.flac");
            std::fs::copy(&tracks[2].source_path, &device_source).unwrap();
            tracks[2].source_path = device_source.clone();
            // This is a collection input from the selected volume. The normal
            // in-place route excludes the reserved PIONEER folder.
            assert!(on_stick(root, &device_source).is_none());
            assert!(prepared_audio::source_is_destination(root, &device_source));
            let before = previous_export_bytes(root);
            let paths = staged_files(root, &[]).unwrap();
            COPY_FAULT.with_borrow_mut(|fault| *fault = Some((device_source.clone(), CopyFault::Read)));

            let error = export_with_options(root, &tracks, &[cache_test_playlist(3)], &[], &options, &mut |event| {
                assert_ne!(event.stage, "publishing");
            }).unwrap_err();
            assert!(COPY_FAULT.with_borrow(Option::is_none));
            assert!(matches!(error, ExportError::Io(ref io)
                if io.raw_os_error() == Some(USB_MEDIA_FAILURE_CODES[0])), "{error:?}");
            assert_eq!(previous_export_bytes(root), before);
            assert_eq!(staged_files(root, &[]).unwrap(), paths);
            assert!(!recovery_pending(root));
            assert_eq!(verify(root).unwrap().playlist_entries, 1);

            if cache.is_some() {
                // The same error writing the local conversion cache leaves
                // this healthy destination usable for the other new track.
                COPY_FAULT.with_borrow_mut(|fault| *fault = Some((device_source.clone(), CopyFault::Persist)));
                let report = export_with_options(root, &tracks, &[cache_test_playlist(3)], &[], &options, &mut |_| {}).unwrap();
                assert_eq!(report.tracks, 2);
                assert_eq!(report.failed.len(), 1);
                assert!(report.failed[0].contains(&tracks[2].title));
                assert!(COPY_FAULT.with_borrow(Option::is_none));
                assert_eq!(verify(root).unwrap().playlist_entries, 2);
            }
            let mut retry_playlist = cache_test_playlist(3);
            if cache.is_some() {
                // A completed partial export can use the same request receipt.
                retry_playlist.name = "Retry selection".into();
            }
            let retry = export_with_options(root, &tracks, &[retry_playlist], &[], &options, &mut |_| {}).unwrap();
            assert_eq!(retry.tracks, 3);
            assert_eq!(verify(root).unwrap().playlist_entries, 3);
        }
    }

    #[cfg(any(unix, windows))]
    fn cached_audio_tracks(source: &Path) -> [SourceTrack; 3] {
        let compatible = source.join("old.wav");
        let first_flac = source.join("first.flac");
        let last_flac = source.join("last.flac");
        let audio = include_bytes!("../../rbl-audio/tests/fixtures/stereo-96k.flac");
        std::fs::write(&first_flac, audio).unwrap();
        std::fs::write(&last_flac, audio).unwrap();
        rbl_audio::compatibility::convert(&first_flac, &compatible, rbl_audio::compatibility::Format::Wav).unwrap();
        [
            (1, "Previous", compatible),
            (2, "First new track", first_flac),
            (3, "Later track", last_flac),
        ].map(|(id, title, source_path)| SourceTrack { id, title: title.into(), source_path, ..Default::default() })
    }

    #[cfg(any(unix, windows))]
    fn warm_conversion(cache: &cache::PreparationCache, track: &SourceTrack) -> PathBuf {
        let warm = || cache.with_converted(&track.source_path,
            rbl_audio::compatibility::inspect(&track.source_path).unwrap().target(rbl_audio::compatibility::Format::Wav),
            &mut |_, _| {}, &|| false, |path, _, reused| Ok((path.to_owned(), reused))).unwrap();
        let (path, _) = warm();
        assert_eq!(warm(), (path.clone(), true));
        path
    }

    #[cfg(any(unix, windows))]
    fn cache_test_playlist(tracks: usize) -> SourcePlaylist {
        SourcePlaylist { id: 1, name: "Selected tracks".into(), track_indices: (0..tracks).collect(), ..Default::default() }
    }

    #[cfg(any(unix, windows))]
    fn previous_export_bytes(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let manifest = Manifest::load(root).unwrap();
        let mut paths = vec![
            Manifest::path(root),
            root.join("PIONEER/rekordbox/export.pdb"),
            root.join("PIONEER/rekordbox/exportLibrary.db"),
        ];
        paths.extend(manifest.tracks.iter().map(|track| under(root, &track.audio)));
        paths.into_iter().map(|path| {
            let bytes = std::fs::read(&path).unwrap();
            (path, bytes)
        }).collect()
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn cached_audio_destination_io_preserves_previous_generation() {
        let source = tempfile::tempdir().unwrap();
        let destination = tempfile::tempdir().unwrap();
        let cache_root = tempfile::tempdir().unwrap();
        let root = destination.path();
        let tracks = cached_audio_tracks(source.path());
        let cache = cache::PreparationCache::new(cache_root.path().to_owned());
        let sync = SyncSource { db_id: 42, ..Default::default() };
        let options = ExportOptions { cache: Some(&cache), sync: Some(&sync),
            compatibility: Some(CompatibilityFormat::Wav), ..Default::default() };
        let prior = export_with_options(root, &tracks[..1], &[cache_test_playlist(1)], &[], &options, &mut |_| {}).unwrap();
        assert_eq!(prior.tracks, 1);
        let before = previous_export_bytes(root);
        let prior_paths = staged_files(root, &[]).unwrap();

        let cache_path = warm_conversion(&cache, &tracks[2]);
        COPY_FAULT.with_borrow_mut(|fault| *fault = Some((cache_path, CopyFault::Persist)));
        let mut first_copy_finished = false;
        let failed = export_with_options(root, &tracks, &[cache_test_playlist(3)], &[], &options, &mut |event| {
            first_copy_finished |= event.stage == "copying" && event.title == tracks[1].title
                && event.bytes_done > 0 && event.bytes_done == event.bytes_total;
        }).unwrap_err();
        assert!(matches!(failed, ExportError::Io(ref error) if error.raw_os_error() == Some(USB_MEDIA_FAILURE_CODES[0])), "{failed:?}");
        assert!(first_copy_finished);
        assert!(COPY_FAULT.with_borrow(Option::is_none));
        assert_eq!(previous_export_bytes(root), before);
        assert_eq!(staged_files(root, &[]).unwrap(), prior_paths);
        assert!(!recovery_pending(root));
        assert!(!std::fs::read_dir(root).unwrap().any(|entry| {
            entry.unwrap().file_name().to_string_lossy().starts_with(".rbxport-staging-")
        }));
        assert!(verify(root).unwrap().is_ok());

        let retried = export_with_options(root, &tracks, &[cache_test_playlist(3)], &[], &options, &mut |_| {}).unwrap();
        assert_eq!(retried.tracks, 3);
        assert_eq!(retried.converted, 2);
        assert_eq!(verify(root).unwrap().playlist_entries, 3);
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn cached_audio_source_io_is_not_a_destination_failure() {
        let source = tempfile::tempdir().unwrap();
        let destination = tempfile::tempdir().unwrap();
        let carried_destination = tempfile::tempdir().unwrap();
        let cache_root = tempfile::tempdir().unwrap();
        let root = destination.path();
        let tracks = cached_audio_tracks(source.path());
        let cache = cache::PreparationCache::new(cache_root.path().to_owned());
        let sync = SyncSource { db_id: 42, ..Default::default() };
        let options = ExportOptions { cache: Some(&cache), sync: Some(&sync),
            compatibility: Some(CompatibilityFormat::Wav), ..Default::default() };
        export_with_options(root, &tracks[..1], &[cache_test_playlist(1)], &[], &options, &mut |_| {}).unwrap();
        let (previous_audio, previous_bytes) = previous_export_bytes(root).pop().unwrap();
        let cache_path = warm_conversion(&cache, &tracks[2]);
        COPY_FAULT.with_borrow_mut(|fault| *fault = Some((cache_path.clone(), CopyFault::Read)));
        let report = export_with_options(root, &tracks, &[cache_test_playlist(3)], &[], &options, &mut |_| {}).unwrap();
        assert_eq!(report.tracks, 2);
        assert_eq!(report.failed.len(), 1);
        assert!(report.failed[0].contains(&tracks[2].title));
        assert_eq!(std::fs::read(previous_audio).unwrap(), previous_bytes);
        assert_eq!(Manifest::load(root).unwrap().tracks.iter().map(|track| track.library_id).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(verify(root).unwrap().playlist_entries, 2);
        assert!(COPY_FAULT.with_borrow(Option::is_none));

        let root = carried_destination.path();
        let initial = ExportOptions { compatibility: None, ..options };
        export_with_options(root, &tracks[2..], &[cache_test_playlist(1)], &[], &initial, &mut |_| {}).unwrap();
        let carried_before = previous_export_bytes(root);
        COPY_FAULT.with_borrow_mut(|fault| *fault = Some((cache_path, CopyFault::Read)));
        let failed = export_with_options(root, &tracks[2..], &[cache_test_playlist(1)], &[], &options, &mut |_| {}).unwrap_err();
        assert!(failed.source_io().is_some_and(|error| error.raw_os_error() == Some(USB_MEDIA_FAILURE_CODES[0])), "{failed:?}");
        assert!(matches!(&failed, ExportError::TrackSourceIo { title, .. } if *title == tracks[2].title), "{failed:?}");
        assert_eq!(previous_export_bytes(root), carried_before);
        assert!(verify(root).unwrap().is_ok());
        assert!(COPY_FAULT.with_borrow(Option::is_none));
    }

    #[test]
    fn first_sync_reuses_identical_artwork_shared_with_a_carried_track() {
        shared_artwork_on_first_sync(false);
    }

    #[test]
    fn first_sync_keeps_carried_artwork_when_only_the_selected_medium_changes() {
        shared_artwork_on_first_sync(true);
    }

    fn shared_artwork_on_first_sync(change_medium: bool) {
        use super::{ExportOptions, Manifest, SourcePlaylist, SourceTrack, SyncSource, export_with_options};
        use rbl_pdb::PageType;
        use std::{collections::BTreeMap, fs};

        let source = tempfile::tempdir().unwrap();
        let destination = tempfile::tempdir().unwrap();
        let root = destination.path();
        let original = source.path().join("artwork.jpg");
        for (name, size) in [("artwork.jpg", 320), ("artwork_s.jpg", 80), ("artwork_m.jpg", 240)] {
            image::RgbImage::from_pixel(size, size, image::Rgb([42_u8, 117, 205]))
                .save(source.path().join(name)).unwrap();
        }
        let mut tracks = [(101, "Selected"), (102, "Carried")].map(|(id, title)| {
            let audio = source.path().join(format!("{title}.mp3"));
            fs::write(&audio, [u8::try_from(id).unwrap(); 4096]).unwrap();
            SourceTrack {
                id,
                source_path: audio,
                title: title.into(),
                artwork: Some(original.clone()),
                analysis: vec![("DAT".into(), rbl_anlz::AnlzBuilder::new().path("/fixture.mp3").finish())],
                ..Default::default()
            }
        });
        let existing = [SourcePlaylist {
            id: 11, name: "Already on USB".into(), track_indices: vec![0, 1],
            ..Default::default()
        }];
        let requested = [SourcePlaylist {
            id: 10, name: "Requested".into(), track_indices: vec![0],
            ..Default::default()
        }];
        let sync = SyncSource { db_id: 4242, ..Default::default() };
        let options = ExportOptions { sync: Some(&sync), ..Default::default() };
        let run = |tracks: &[SourceTrack], playlists: &[SourcePlaylist]| {
            export_with_options(root, tracks, playlists, &[], &options, &mut |_| {}).unwrap()
        };
        let cover_root = root.join("PIONEER/Artwork/00001");
        let fingerprint = |path| {
            let bytes = fs::read(path).unwrap();
            (bytes.len(), blake3::hash(&bytes))
        };
        let artwork = || -> BTreeMap<_, _> {
            fs::read_dir(&cover_root).unwrap().map(|entry| {
                let entry = entry.unwrap();
                (entry.file_name().into_string().unwrap(), fingerprint(entry.path()))
            }).collect()
        };
        let links = || -> (BTreeMap<String, u32>, BTreeMap<String, u32>) {
            let databases = root.join("PIONEER/rekordbox");
            let bytes = fs::read(databases.join("export.pdb")).unwrap();
            let pdb = rbl_pdb::Pdb::parse(&bytes).unwrap();
            let legacy = pdb.track_rows(pdb.table(PageType::Tracks).unwrap())
                .into_iter().map(|track| (track.title, track.artwork_id)).collect();
            let one = rbl_onelibrary::ExportLibrary::open_read_only(&databases.join("exportLibrary.db")).unwrap();
            let mut rows = one.connection().prepare("SELECT title, image_id FROM content").unwrap();
            let one = rows.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap().collect::<rusqlite::Result<_>>().unwrap();
            (legacy, one)
        };
        let thumbnails = |dir: &std::path::Path, id| {
            let small = fingerprint(dir.join("artwork_s.jpg"));
            let medium = fingerprint(dir.join("artwork_m.jpg"));
            assert_ne!(small, medium);
            [(format!("a{id}.jpg"), small), (format!("a{id}_m.jpg"), medium),
             (format!("b{id}.jpg"), small), (format!("b{id}_m.jpg"), medium)]
        };

        assert!(run(&tracks, &existing).verified);
        let mut expected_artwork = BTreeMap::from(thumbnails(source.path(), 1));
        let mut expected_links = BTreeMap::from([("Carried".to_owned(), 1), ("Selected".to_owned(), 1)]);
        assert_eq!(artwork(), expected_artwork);
        assert_eq!(links(), (expected_links.clone(), expected_links.clone()));
        fs::remove_file(Manifest::path(root)).unwrap();
        assert!(Manifest::load(root).is_none());

        if change_medium {
            let replacement = source.path().join("replacement");
            fs::create_dir(&replacement).unwrap();
            for name in ["artwork.jpg", "artwork_s.jpg"] {
                fs::copy(source.path().join(name), replacement.join(name)).unwrap();
            }
            image::RgbImage::from_pixel(240, 240, image::Rgb([205_u8, 117, 42]))
                .save(replacement.join("artwork_m.jpg")).unwrap();
            tracks[0].artwork = Some(replacement.join("artwork.jpg"));
            expected_artwork.extend(thumbnails(&replacement, 2));
            expected_links.insert("Selected".to_owned(), 2);
        }
        let report = run(&tracks[..1], &requested);
        assert!(report.verified);
        assert_eq!((report.tracks, report.playlists, report.bytes_copied), (2, 2, 0));
        assert_eq!(report.artwork_files, if change_medium { 4 } else { 0 });
        assert_eq!(artwork(), expected_artwork);
        assert_eq!(links(), (expected_links.clone(), expected_links));
        let repeat = run(&tracks[..1], &requested);
        assert!(repeat.verified && repeat.up_to_date);
        assert_eq!(repeat.artwork_files, 0);
        assert_eq!(artwork(), expected_artwork);
    }

    /// Cover files of tracks a later sync no longer carries (#466): reclaimed
    /// only when no remaining track names them and the receipt still vouches
    /// for the bytes.
    #[test]
    fn sync_reclaims_cover_files_no_remaining_track_names() {
        use super::{ExportOptions, SourcePlaylist, SourceTrack, SyncSource, export_with_options};
        use std::{collections::BTreeSet, fs};

        let source = tempfile::tempdir().unwrap();
        let destination = tempfile::tempdir().unwrap();
        let root = destination.path();
        let cover = |name: &str, shade: u8| {
            let dir = source.path().join(name);
            fs::create_dir(&dir).unwrap();
            for (file, size) in [("artwork.jpg", 320), ("artwork_s.jpg", 80), ("artwork_m.jpg", 240)] {
                image::RgbImage::from_pixel(size, size, image::Rgb([shade, 117, 205]))
                    .save(dir.join(file)).unwrap();
            }
            dir.join("artwork.jpg")
        };
        let covers = [cover("one", 10), cover("two", 90), cover("three", 170)];
        let track = |id: u64, art: usize| {
            let audio = source.path().join(format!("T{id}.mp3"));
            fs::write(&audio, [u8::try_from(id).unwrap(); 4096]).unwrap();
            SourceTrack {
                id, source_path: audio, title: format!("T{id}"), artwork: Some(covers[art].clone()),
                analysis: vec![("DAT".into(), rbl_anlz::AnlzBuilder::new().path("/fixture.mp3").finish())],
                ..Default::default()
            }
        };
        // T1 and T2 share a cover; T3 and T4 each have their own.
        let all = [track(1, 0), track(2, 0), track(3, 1), track(4, 2)];
        let sync = SyncSource { db_id: 466, ..Default::default() };
        let options = ExportOptions { sync: Some(&sync), ..Default::default() };
        let run = |picked: &[usize], retarget: Option<(usize, usize)>| {
            let mut tracks: Vec<SourceTrack> = picked.iter().map(|&i| all[i].clone()).collect();
            if let Some((index, art)) = retarget { tracks[index].artwork = Some(covers[art].clone()); }
            let playlist = [SourcePlaylist { id: 7, name: "P".into(), track_indices: (0..tracks.len()).collect(), ..Default::default() }];
            let report = export_with_options(root, &tracks, &playlist, &[], &options, &mut |_| {}).unwrap();
            assert!(report.verified);
            assert!(verify(root).unwrap().is_ok());
        };
        let files = || -> BTreeSet<String> {
            let mut found = BTreeSet::new();
            let mut pending = vec![root.join("PIONEER/Artwork")];
            while let Some(dir) = pending.pop() {
                let Ok(entries) = fs::read_dir(&dir) else { continue };
                for entry in entries {
                    let path = entry.unwrap().path();
                    if path.is_dir() { pending.push(path); } else {
                        found.insert(path.file_name().unwrap().to_string_lossy().into_owned());
                    }
                }
            }
            found
        };
        let set = |ids: &[u32]| -> BTreeSet<String> {
            ids.iter().flat_map(|id| [format!("a{id}.jpg"), format!("a{id}_m.jpg"), format!("b{id}.jpg"), format!("b{id}_m.jpg")]).collect()
        };

        run(&[0, 1, 2, 3], None);
        assert_eq!(files(), set(&[1, 2, 3]));
        // Removing one of two tracks on a shared cover keeps the cover.
        run(&[0, 2, 3], None);
        assert_eq!(files(), set(&[1, 2, 3]));
        // Removing the only track on a cover reclaims its four files.
        run(&[0, 3], None);
        assert_eq!(files(), set(&[1, 3]));
        // Moving a track onto a cover another track holds abandons its own.
        run(&[0, 3], Some((1, 0)));
        assert_eq!(files(), set(&[1]));
        // A file edited since the receipt is not ours to delete.
        run(&[0, 3], None);
        // Ids are assigned afresh, so read the cover's id back off the stick.
        let own = files().into_iter().find(|n| n != "a1.jpg" && n.starts_with('a') && !n.contains('_')).unwrap();
        let own_id: u32 = own[1..own.len() - 4].parse().unwrap();
        assert_eq!(files(), set(&[1, own_id]));
        let edited = root.join(format!("PIONEER/Artwork/{:05}/{own}", own_id / 20 + 1));
        assert!(edited.is_file());
        fs::write(&edited, b"edited by another writer").unwrap();
        run(&[0], None);
        // An image is reclaimed whole or not at all, so its other three files stay too.
        assert_eq!(files(), set(&[1, own_id]));
        // Removing every track reclaims the rest, bar the image we do not own.
        run(&[], None);
        assert_eq!(files(), set(&[own_id]));
        assert_eq!(fs::read(&edited).unwrap(), b"edited by another writer");
    }

    #[test]
    fn direct_copies_write_the_source_catalog_size_to_both_libraries() {
        use super::{ExportOptions, Manifest, SourceTrack, SyncSource, export_with_options};

        let source = tempfile::tempdir().unwrap();
        let destination = tempfile::tempdir().unwrap();
        let copied_bytes = b"audio plus new metadata";
        let tracks = [(1, 5), (2, 0)].map(|(id, file_size)| {
            let title = format!("Track {id}");
            let source_path = source.path().join(format!("{title}.mp3"));
            std::fs::write(&source_path, copied_bytes).unwrap();
            SourceTrack { id, source_path, title, file_size, ..Default::default() }
        });
        let sync = SyncSource { db_id: 123, ..Default::default() };
        let options = ExportOptions { sync: Some(&sync), ..Default::default() };
        let root = destination.path();
        let publish = || export_with_options(root, &tracks, &[], &[], &options, &mut |_| {}).unwrap();
        let report = publish();
        assert!(report.verified);
        assert_eq!(report.bytes_copied, 2 * copied_bytes.len() as u64);
        for entry in Manifest::load(root).unwrap().tracks {
            let media = root.join(entry.audio.trim_start_matches('/'));
            assert_eq!(std::fs::read(media).unwrap(), copied_bytes);
        }

        let catalog = root.join("PIONEER/rekordbox");
        let bytes = std::fs::read(catalog.join("export.pdb")).unwrap();
        let classic = rbl_pdb::Pdb::parse(&bytes).unwrap();
        let rows = classic.track_rows(classic.table(rbl_pdb::PageType::Tracks).unwrap());
        let one = rbl_onelibrary::ExportLibrary::open_read_only(&catalog.join("exportLibrary.db")).unwrap();
        for (id, expected) in [(1, 5), (2, u32::try_from(copied_bytes.len()).unwrap())] {
            let row = rows.iter().find(|row| row.master_content_id == id).unwrap();
            assert_eq!(row.file_size, expected);
            let one_size: u32 = one.connection().query_row(
                "SELECT fileSize FROM content WHERE masterDbId = 123 AND masterContentId = ?",
                [id],
                |row| row.get(0),
            ).unwrap();
            assert_eq!(one_size, expected);
        }
        drop(one);

        // Model the request digest on a pre-fix receipt with the same inputs.
        let mut old = Manifest::load(root).unwrap();
        old.generation.as_mut().unwrap().request = super::incremental::request(&tracks, &[], &[], &options).unwrap();
        old.save(root).unwrap();
        let preview = || super::plan::preview(root, &tracks, &[], &[], &options).unwrap();
        assert!(preview().database_bytes > 0);
        let rebuilt = publish();
        assert!(rebuilt.verified && !rebuilt.up_to_date);
        assert_eq!((rebuilt.bytes_copied, rebuilt.reused), (0, 2));
        assert_eq!(preview().peak_bytes, 0);
        assert!(publish().up_to_date);
    }

    /// An XDJ-XZ maps the frames of a VBR MP3 with no Xing/VBRI header
    /// from the DAT's `PVBR` table [OBS static]; earlier RBXport analysis
    /// wrote the zero table, which it ignores (#1373).
    #[test]
    fn export_indexes_an_mp3_whose_analysis_has_an_empty_seek_table() {
        use super::{SourceTrack, render_export_analysis};
        let dir = tempfile::tempdir().unwrap();
        let audio = dir.path().join("vbr.mp3");
        // MPEG-1 Layer III, 44.1 kHz, at 128, 160 and 192 kbps in turn.
        let mut bytes = Vec::new();
        for i in 0..40 {
            let (index, size) = [(9_u8, 417_usize), (10, 522), (11, 626)][i % 3];
            let start = bytes.len();
            bytes.resize(start + size, 0);
            bytes[start..start + 4].copy_from_slice(&[0xff, 0xfb, index << 4, 0]);
        }
        std::fs::write(&audio, &bytes).unwrap();
        let expected = rbl_anlz::pvbr::from_path(&audio).unwrap();
        assert!(!rbl_anlz::pvbr::is_empty_table(&expected));

        let track = SourceTrack { source_path: audio.clone(), ..Default::default() };
        let table = |converted, dat: &[u8]| {
            let rendered = render_export_analysis(&track, "/Contents/A/B/vbr.mp3", converted, "DAT", dat).unwrap();
            rbl_anlz::parse(&rendered).unwrap().section(b"PVBR").cloned().unwrap()
        };
        let stale = rbl_anlz::AnlzBuilder::new().path("?/vbr.mp3").vbr_table_zero().beat_grid(&[]).finish();
        assert_eq!(table(false, &stale), expected);
        let missing = rbl_anlz::AnlzBuilder::new().path("?/vbr.mp3").beat_grid(&[]).finish();
        assert_eq!(table(false, &missing), expected);
        // A compatibility copy is another encoding: no source offsets.
        assert!(rbl_anlz::pvbr::is_empty_table(&table(true, &stale)));
        // A table rekordbox wrote passes through unchanged.
        let mut vendor = expected.clone();
        vendor.payload[0] = 42;
        let carried = rbl_anlz::AnlzBuilder::new().path("?/vbr.mp3").copy_section(&vendor).beat_grid(&[]).finish();
        assert_eq!(table(false, &carried), vendor);
        // Audio that cannot be indexed keeps the zero table.
        let wav = SourceTrack { source_path: dir.path().join("track.wav"), ..Default::default() };
        let rendered = render_export_analysis(&wav, "/Contents/A/B/track.wav", false, "DAT", &stale).unwrap();
        assert!(rbl_anlz::pvbr::is_empty_table(rbl_anlz::parse(&rendered).unwrap().section(b"PVBR").unwrap()));
    }

    #[test]
    fn recopy_after_mp3_tag_edit_preserves_stock_duplicate_fields() {
        use super::{ExportOptions, Manifest, SourceTrack, SyncSource, export_with_options, incremental, plan};
        use rbl_audio::compatibility::{Format, convert, inspect};

        let encode_mp3 = |path: &std::path::Path, frames: u32| {
            let source = path.with_extension("wav");
            let data_len = frames * 2;
            let mut wave = Vec::new();
            wave.extend_from_slice(b"RIFF");
            wave.extend_from_slice(&(36 + data_len).to_le_bytes());
            wave.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
            wave.extend_from_slice(&44_100_u32.to_le_bytes());
            wave.extend_from_slice(&88_200_u32.to_le_bytes());
            wave.extend_from_slice(b"\x02\0\x10\0data");
            wave.extend_from_slice(&data_len.to_le_bytes());
            wave.resize(44 + data_len as usize, 0);
            std::fs::write(&source, wave).unwrap();
            convert(&source, path, Format::Mp3).unwrap();
            std::fs::read(path).unwrap()
        };

        let source = tempfile::tempdir().unwrap();
        let destination = tempfile::tempdir().unwrap();
        let root = destination.path();
        let source_path = source.path().join("same.mp3");
        let audio = encode_mp3(&source_path, 44_100 * 11 / 4);
        let decoded = rbl_audio::decode_mono(&source_path, None).unwrap();
        assert!((2.6..2.9).contains(&decoded.duration_secs()), "desktop analysis rounds this to 3 seconds");
        let source_size = u32::try_from(audio.len()).unwrap();
        let tracks = [SourceTrack {
            id: 45, source_path, title: "Same".into(), file_size: u64::from(source_size),
            duration_sec: 3, bitrate: 320, sample_rate: 44_100, ..Default::default()
        }];
        let sync = SyncSource { db_id: 123, ..Default::default() };
        let options = ExportOptions { sync: Some(&sync), keep_unlisted: true, ..Default::default() };
        let publish = || export_with_options(root, &tracks, &[], &[], &options, &mut |_| {}).unwrap();
        assert_eq!(publish().bytes_copied, u64::from(source_size));

        // Rekordbox's duplicate check uses the effective master pair and
        // these six stored audio properties, not the copied bytes' length.
        let catalog = root.join("PIONEER/rekordbox");
        let duplicate_fields = || {
            let bytes = std::fs::read(catalog.join("export.pdb")).unwrap();
            let classic = rbl_pdb::Pdb::parse(&bytes).unwrap();
            let rows = classic.track_rows(classic.table(rbl_pdb::PageType::Tracks).unwrap());
            let row = &rows[0];
            let classic = [row.master_db_id, row.master_content_id, u32::from(row.duration_sec), row.bitrate,
                u32::from(row.sample_depth), u32::from(row.audio_file_type), row.file_size, row.sample_rate];
            let db = rbl_onelibrary::ExportLibrary::open_read_only(&catalog.join("exportLibrary.db")).unwrap();
            let one = db.connection().query_row(
                "SELECT masterDbId, masterContentId, length, bitrate, bitDepth, fileType, fileSize, samplingRate FROM content",
                [],
                |row| Ok([row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?]),
            ).unwrap();
            [classic, one]
        };
        let expected = [123, 45, 3, 320, 0, 1, source_size, 44_100];
        assert_eq!(duplicate_fields(), [expected; 2]);
        assert!(publish().up_to_date);

        // Add a leading ID3v2.4 tag containing only padding; the MP3 frames are identical.
        let mut edited = b"ID3\x04\0\0\0\0\0\x10".to_vec();
        edited.extend_from_slice(&[0; 16]);
        edited.extend_from_slice(&audio);
        std::fs::write(&tracks[0].source_path, &edited).unwrap();
        let properties = inspect(&tracks[0].source_path).unwrap();
        assert_eq!(properties.sample_rate, Some(44_100));
        assert_eq!(properties.mp3_gapless, Some(true));
        assert_eq!(properties.frames.unwrap() / 44_100, 2, "the media probe's whole seconds differ");

        let recopy = publish();
        assert!(recopy.verified && !recopy.up_to_date);
        assert_eq!(recopy.bytes_copied, edited.len() as u64);
        let mut old = Manifest::load(root).unwrap();
        let copied = root.join(old.tracks[0].audio.trim_start_matches('/'));
        assert_eq!(std::fs::read(&copied).unwrap(), edited);
        assert_eq!(duplicate_fields(), [expected; 2]);

        // Supersede the prior mismatch receipt without invalidating the audio copy.
        let original = incremental::request(&tracks, &[], &[], &options).unwrap();
        old.generation.as_mut().unwrap().request = incremental::digest(&("catalog-source-size-v1", original)).unwrap();
        old.save(root).unwrap();
        let preview = || plan::preview(root, &tracks, &[], &[], &options).unwrap();
        assert!(preview().database_bytes > 0);
        let migrated = publish();
        assert!(migrated.verified && !migrated.up_to_date);
        assert_eq!((migrated.bytes_copied, migrated.reused), (0, 1));
        assert_eq!(duplicate_fields(), [expected; 2]);
        assert_eq!(preview().peak_bytes, 0);
        assert!(publish().up_to_date);

        // A genuinely different duration keeps the existing measured fallback.
        let replacement = encode_mp3(&source.path().join("replacement.mp3"), 44_100 * 19 / 4);
        std::fs::write(&tracks[0].source_path, &replacement).unwrap();
        let recopy = publish();
        assert!(recopy.verified && !recopy.up_to_date);
        assert_eq!(recopy.bytes_copied, replacement.len() as u64);
        assert_eq!(std::fs::read(copied).unwrap(), replacement);
        let mut replacement_fields = expected;
        replacement_fields[2] = 4;
        assert_eq!(duplicate_fields(), [replacement_fields; 2]);
    }

    #[test]
    fn rounded_recopy_duration_applies_only_to_qualified_direct_mp3s() {
        use super::recopy_duration;
        let frames = 44_100 * 11 / 4;
        assert_eq!(recopy_duration(frames, 44_100, 3, Some(true), false), 3);
        assert_eq!(recopy_duration(frames, 44_100, 2, Some(true), false), 2);
        assert_eq!(recopy_duration(frames, 44_100, 0, Some(true), false), 2);
        assert_eq!(recopy_duration(frames, 44_100, 3, Some(true), true), 2);
        assert_eq!(recopy_duration(frames, 44_100, 3, Some(false), false), 2);
        assert_eq!(recopy_duration(frames, 44_100, 3, None, false), 2);
        assert_eq!(recopy_duration(u64::MAX, 1, u16::MAX, Some(true), false), u16::MAX);
    }

    #[test]
    fn history_epoch_allows_only_root_level_settings_on_an_empty_device() {
        for (name, alternate) in [("PIONEER", ".PIONEER"), (".PIONEER", "PIONEER")] {
            let destination = tempfile::tempdir().unwrap();
            let root = destination.path();
            let settings = root.join(name).join("DEVSETTING.DAT");
            std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
            assert!(super::empty_history_export_tree(root, name).unwrap());
            std::fs::write(&settings, b"device settings").unwrap();
            assert!(super::empty_history_export_tree(root, name).unwrap());

            for unexpected in [
                root.join(alternate).join("DEVSETTING.DAT"),
                root.join(name).join("rekordbox/DEVSETTING.DAT"),
                root.join(name).join("rekordbox/export.pdb"),
                root.join("Contents/Previous.mp3"),
            ] {
                std::fs::create_dir_all(unexpected.parent().unwrap()).unwrap();
                std::fs::write(&unexpected, b"unexpected file").unwrap();
                assert!(!super::empty_history_export_tree(root, name).unwrap());
                std::fs::remove_file(unexpected).unwrap();
            }

            std::fs::remove_file(&settings).unwrap();
            #[cfg(unix)]
            {
                let target = root.join("outside-settings");
                std::fs::write(&target, b"device settings").unwrap();
                std::os::unix::fs::symlink(target, &settings).unwrap();
                assert!(!super::empty_history_export_tree(root, name).unwrap());
                std::fs::remove_file(&settings).unwrap();
            }
            std::fs::create_dir(&settings).unwrap();
            assert!(!super::empty_history_export_tree(root, name).unwrap());
        }
    }

    /// Every path under `root` with its kind and bytes, so a refused sync can
    /// be shown to have left the tree exactly as it was.
    fn tree_of(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
        fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let relative = path.strip_prefix(root).unwrap().to_owned();
                if path.is_dir() {
                    out.insert(relative, None);
                    walk(root, &path, out);
                } else {
                    out.insert(relative, Some(std::fs::read(&path).unwrap()));
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(root, root, &mut out);
        out
    }

    fn refused<T: std::fmt::Debug>(result: Result<T>) -> String {
        match result {
            Err(ExportError::Conflict(message)) => message,
            other => panic!("expected a My Tag conflict, got {other:?}"),
        }
    }

    #[test]
    fn a_my_tag_name_too_long_for_its_row_stops_the_sync_before_it_touches_the_stick() {
        use super::{create_library, export_with_options, ExportOptions, SourceMyTag, SourceTrack, SyncSource};

        let tags = [SourceMyTag { id: 1, seq: 1, name: "é".repeat(110), attribute: 0, parent: 0 }];
        let source = tempfile::tempdir().unwrap();
        let track = SourceTrack { id: 1, title: "Song".into(), source_path: source.path().join("song.mp3"), ..Default::default() };
        std::fs::write(&track.source_path, b"test track").unwrap();

        // A stick with something of its own on it, and never synced.
        let device = tempfile::tempdir().unwrap();
        let root = device.path();
        std::fs::create_dir(root.join("Notes")).unwrap();
        std::fs::write(root.join("Notes/keep.txt"), b"mine").unwrap();
        std::fs::create_dir(root.join("Empty")).unwrap();
        let untouched = tree_of(root);
        let mut stages = Vec::new();
        let sync = SyncSource { db_id: 123, ..Default::default() };
        let options = ExportOptions { sync: Some(&sync), ..Default::default() };
        let message = refused(export_with_options(root, std::slice::from_ref(&track), &[], &tags, &options, &mut |p| stages.push(p.stage)));
        assert!(message.contains("My Tag") && message.contains("110 UTF-16 units") && message.contains("changed nothing"), "{message}");
        assert!(stages.is_empty(), "no stage is reported: {stages:?}");
        assert_eq!(tree_of(root), untouched, "no directory, lock, stage, copy or catalog appears");
        let message = refused(create_library(root, None, &tags, None));
        assert!(message.contains("My Tag"), "{message}");
        assert_eq!(tree_of(root), untouched, "a blank stick is refused before it is touched too");

        // A stick that already holds a synced library and its track.
        let device = tempfile::tempdir().unwrap();
        let root = device.path();
        let good = [SourceMyTag { id: 1, seq: 1, name: "Fine".into(), attribute: 0, parent: 0 }];
        assert!(export_with_options(root, std::slice::from_ref(&track), &[], &good, &options, &mut |_| {}).unwrap().verified);
        let second = SourceTrack { id: 2, title: "Other".into(), source_path: source.path().join("other.mp3"), ..Default::default() };
        std::fs::write(&second.source_path, b"another track").unwrap();
        let synced = tree_of(root);
        let mut stages = Vec::new();
        let both = [track.clone(), second];
        let message = refused(export_with_options(root, &both, &[], &tags, &options, &mut |p| stages.push(p.stage)));
        assert!(message.contains("My Tag"), "{message}");
        assert!(stages.is_empty(), "{stages:?}");
        assert_eq!(tree_of(root), synced);
        // Renaming the tag is the way out.
        let renamed = [SourceMyTag { name: "é".repeat(109), ..tags[0].clone() }];
        assert!(export_with_options(root, &both, &[], &renamed, &options, &mut |_| {}).unwrap().verified);
    }

    #[test]
    fn history_epoch_requires_an_owner_and_does_not_adopt_an_existing_catalog() {
        use super::{ExportOptions, Manifest, SyncSource, create_library, export_with_options};

        for existing_catalog in [false, true] {
            let device = tempfile::tempdir().unwrap();
            let root = device.path();
            std::fs::create_dir(root.join("PIONEER")).unwrap();
            std::fs::write(root.join("PIONEER/DEVSETTING.DAT"), b"device settings").unwrap();
            if existing_catalog {
                assert!(create_library(root, None, &[], None).unwrap());
            }
            let sync = SyncSource { db_id: if existing_catalog { 123 } else { 0 }, ..Default::default() };
            let options = ExportOptions { sync: Some(&sync), ..Default::default() };
            let export = export_with_options(root, &[], &[], &[], &options, &mut |_| {}).unwrap();
            assert!(export.verified);
            assert!(Manifest::load(root).unwrap().generation.unwrap().history_epoch.is_none());
        }
    }

    #[test]
    fn history_epoch_is_sealed_for_a_blank_export_and_never_recreated_on_strip() {
        use super::{ExportOptions, Manifest, SourceTrack, SyncSource, export_with_options};

        let source = tempfile::tempdir().unwrap();
        let destination = tempfile::tempdir().unwrap();
        let root = destination.path();
        let track = SourceTrack {
            id: 1, title: "Song".into(), source_path: source.path().join("song.mp3"),
            ..Default::default()
        };
        std::fs::write(&track.source_path, b"test track").unwrap();
        std::fs::create_dir_all(root.join("PIONEER/rekordbox")).unwrap();
        std::fs::create_dir_all(root.join(".PIONEER/USBANLZ")).unwrap();
        let sync = SyncSource { db_id: 123, ..Default::default() };
        let options = ExportOptions { sync: Some(&sync), ..Default::default() };
        let run = || export_with_options(root, std::slice::from_ref(&track), &[], &[], &options, &mut |_| {});

        assert!(run().unwrap().verified);
        let manifest = Manifest::load(root).unwrap();
        let epoch = manifest.history_epoch(sync.db_id).unwrap().to_owned();
        assert!(manifest.history_epoch(0).is_none());
        assert!(manifest.history_epoch(124).is_none());
        assert!(run().unwrap().verified);
        assert_eq!(Manifest::load(root).unwrap().history_epoch(sync.db_id), Some(epoch.as_str()));

        let mut updated = track.clone();
        updated.title.push_str(" after rewrite");
        let owner_only = ExportOptions { db_id_override: Some(sync.db_id), ..Default::default() };
        let rewritten = export_with_options(root, &[updated], &[], &[], &owner_only, &mut |_| {}).unwrap();
        assert!(rewritten.verified && !rewritten.up_to_date);
        let mut stripped = Manifest::load(root).unwrap();
        assert_eq!(stripped.history_epoch(sync.db_id), Some(epoch.as_str()));
        stripped.generation.as_mut().unwrap().history_epoch = None;
        stripped.save(root).unwrap();
        let invalid = Manifest::load(root).unwrap();
        assert!(invalid.generation.is_none());
        assert!(invalid.history_epoch(sync.db_id).is_none());
        assert!(run().unwrap().verified);
        assert!(Manifest::load(root).unwrap().history_epoch(sync.db_id).is_none());
    }

    #[test]
    fn history_epoch_stays_unadmitted_when_recovery_finishes_an_unsealed_export() {
        use super::{ExportOptions, Manifest, SourceTrack, SyncSource, export_with_options, recover, recovery_pending};
        use std::panic::{AssertUnwindSafe, catch_unwind};

        let source = tempfile::tempdir().unwrap();
        let destination = tempfile::tempdir().unwrap();
        let root = destination.path();
        let track = SourceTrack {
            id: 1, title: "Song".into(), source_path: source.path().join("song.mp3"),
            ..Default::default()
        };
        std::fs::write(&track.source_path, b"test track").unwrap();
        let sync = SyncSource { db_id: 123, ..Default::default() };
        let options = ExportOptions { sync: Some(&sync), ..Default::default() };
        let cut = catch_unwind(AssertUnwindSafe(|| {
            export_with_options(root, std::slice::from_ref(&track), &[], &[], &options, &mut |progress| {
                assert_ne!(progress.stage, "finalizing", "simulated interruption before seal");
            })
        }));
        assert!(cut.is_err());
        assert!(recovery_pending(root));
        assert!(Manifest::load(root).unwrap().history_epoch(sync.db_id).is_none());

        recover(root).unwrap();
        assert!(!recovery_pending(root));
        assert!(Manifest::load(root).unwrap().history_epoch(sync.db_id).is_none());
        assert!(export_with_options(root, &[track], &[], &[], &options, &mut |_| {}).unwrap().verified);
        assert!(Manifest::load(root).unwrap().history_epoch(sync.db_id).is_none());
    }

    #[test]
    fn crossed_device_playlist_ids_keep_each_folders_membership_on_first_sync() {
        use super::{ExportOptions, Manifest, SourcePlaylist, SourceTrack, SyncSource, device_library,
            export_with_options, plan, snapshot::Snapshot, sync_record::SyncNode};
        use device_library::{Edit, Format};

        let source = tempfile::tempdir().unwrap();
        let tracks = ["First", "Second"].map(|title| {
            let path = source.path().join(format!("{title}.mp3"));
            std::fs::write(&path, title.as_bytes()).unwrap();
            SourceTrack { id: if title == "First" { 41 } else { 42 }, title: title.into(),
                source_path: path, ..Default::default() }
        });
        let selection = [(10, "A"), (20, "B")].into_iter().flat_map(|(id, name)| [
            SourcePlaylist { id, name: name.into(), folder: true, ..Default::default() },
            SourcePlaylist { id: id + 1, name: format!("Set {name}"), parent_id: id,
                track_indices: vec![0, 1], ..Default::default() },
        ]).collect::<Vec<_>>();
        let sync = SyncSource {
            db_id: 123,
            tree: selection.iter().map(|p| SyncNode {
                id: p.id, parent: p.parent_id, attribute: u8::from(p.folder),
            }).collect(),
            ..Default::default()
        };
        let options = ExportOptions { sync: Some(&sync), ..Default::default() };

        for (crossed, agreed) in [(false, false), (true, false), (true, true)] {
            let destination = tempfile::tempdir().unwrap();
            let root = destination.path();
            let run = || export_with_options(root, &tracks, &selection, &[], &options, &mut |_| {});
            assert!(run().unwrap().verified);
            std::fs::remove_file(Manifest::path(root)).unwrap();
            let original = Snapshot::read(root).unwrap();
            let catalog = original.one.as_ref().unwrap();
            let parents = ["A", "B"].map(|name| catalog.playlists.iter().find(|p| p.name == name).unwrap().id);
            let members = ["First", "Second"].map(|title| catalog.tracks.iter().find(|t| t.title == title).unwrap().id);
            let add = |format, index: usize, member| {
                let id = device_library::apply(root, format, &Edit::Create {
                    parent: parents[index], name: "Warmup".into(), folder: false,
                }).unwrap().id;
                device_library::apply(root, format, &Edit::Add {
                    playlist: id, tracks: vec![member], duplicates: false,
                }).unwrap();
                id
            };
            let classic = [0, 1].map(|index| add(Format::DeviceLibrary, index, members[index]));
            let plus_order = if crossed { [1, 0] } else { [0, 1] };
            let plus = plus_order.map(|index| {
                let member = if agreed || index == 1 { members[index] } else { members[1 - index] };
                add(Format::OneLibrary, index, member)
            });
            assert_eq!(classic, plus, "both catalogs allocated the same IDs independently");
            if !agreed {
                let paths = ["export.pdb", "exportLibrary.db"].map(|name| root.join("PIONEER/rekordbox").join(name));
                let before = paths.each_ref().map(|path| std::fs::read(path).unwrap());
                let error = run().unwrap_err().to_string();
                assert!(error.contains("differ on playlist 'Warmup'"), "{error}");
                assert_eq!(paths.map(|path| std::fs::read(path).unwrap()), before);
                assert!(Manifest::load(root).is_none());
                continue;
            }

            let receipt_path = root.join("PIONEER/rekordbox/playlists3Plus.sync");
            let receipt = std::fs::read_to_string(&receipt_path).unwrap();
            let duplicated = format!(
                r#"<NODE Id="CAFE" Dev_ID="{}" Attribute="0" CheckType="0"/><NODE Id="CAFE" Dev_ID="{}" Attribute="0" CheckType="0"/></Playlists>"#,
                plus[0], u32::MAX,
            );
            let damaged = receipt.replace("</Playlists>", &duplicated);
            assert_eq!(super::sync_record::parse(damaged.as_bytes()).unwrap().device_ids[&0xCAFE], u32::MAX);
            std::fs::write(&receipt_path, &damaged).unwrap();
            let error = plan::preview(root, &tracks, &selection, &[], &options).unwrap_err().to_string();
            assert!(error.contains("differ on playlist 'Warmup'"), "{error}");
            assert_eq!(std::fs::read_to_string(&receipt_path).unwrap(), damaged);
            assert!(Manifest::load(root).is_none());
            std::fs::write(&receipt_path, receipt).unwrap();

            plan::preview(root, &tracks, &selection, &[], &options).unwrap();
            assert!(run().unwrap().verified);
            let output = Snapshot::read(root).unwrap();
            let catalog = output.one.as_ref().unwrap();
            assert_eq!(output.legacy.as_ref(), Some(catalog));
            for (parent, member) in parents.into_iter().zip(members) {
                let warmups: Vec<_> = catalog.playlists.iter().filter(|p| p.parent == parent && p.name == "Warmup").collect();
                assert_eq!(warmups.len(), 1);
                assert_eq!(warmups[0].tracks, [member]);
            }
            let repeat = run().unwrap();
            assert!(repeat.verified && repeat.up_to_date);
            let after_repeat = Snapshot::read(root).unwrap();
            assert_eq!(after_repeat.legacy.as_ref(), Some(catalog));
            assert_eq!(after_repeat.one.as_ref(), Some(catalog));
        }
    }

    #[test]
    fn first_sync_keeps_disjoint_recordings_with_the_same_usb_id() {
        use super::{ExportOptions, Manifest, SourcePlaylist, SourceTrack, SyncSource, export_with_options, snapshot::Snapshot};

        let source = tempfile::tempdir().unwrap();
        let classic = tempfile::tempdir().unwrap();
        let destination = tempfile::tempdir().unwrap();
        let root = destination.path();
        let tracks = [(101, "Classic", 275), (102, "One", 530)].map(|(id, title, cue)| {
            let path = source.path().join(format!("{title}.mp3"));
            std::fs::write(&path, title.as_bytes()).unwrap();
            SourceTrack {
                id,
                source_path: path,
                title: title.into(),
                cues: Some(vec![rbl_anlz::cues::ExportCue { time_ms: cue, ..Default::default() }]),
                analysis: vec![("DAT".into(), rbl_anlz::AnlzBuilder::new().path("/generated.mp3").finish())],
                ..Default::default()
            }
        });
        let sync = SyncSource { db_id: 123, ..Default::default() };
        let options = ExportOptions { sync: Some(&sync), keep_unlisted: true, ..Default::default() };
        for (index, (tree, playlist)) in [(classic.path(), "Classic list"), (root, "One list")].into_iter().enumerate() {
            let selection = [SourcePlaylist { id: 31 + index as u64, name: playlist.into(), track_indices: vec![0, 0], ..Default::default() }];
            assert!(export_with_options(tree, &tracks[index..=index], &selection, &[], &options, &mut |_| {}).unwrap().verified);
        }

        let classic_manifest = Manifest::load(classic.path()).unwrap();
        let classic_track = &classic_manifest.tracks[0];
        let one_manifest = Manifest::load(root).unwrap();
        let one_track = &one_manifest.tracks[0];
        let raw = classic_track.export_id;
        assert_eq!(raw, one_track.export_id);
        let pdb = root.join("PIONEER/rekordbox/export.pdb");
        let staged_classic = classic.path().join("PIONEER/rekordbox");
        for name in ["export.pdb", "exportExt.pdb"] {
            let from = staged_classic.join(name);
            if from.is_file() {
                std::fs::copy(from, pdb.with_file_name(name)).unwrap();
            }
        }
        let classic_audio = super::under(root, &classic_track.audio);
        std::fs::create_dir_all(classic_audio.parent().unwrap()).unwrap();
        std::fs::copy(super::under(classic.path(), &classic_track.audio), &classic_audio).unwrap();
        let classic_analysis = super::under(root, &classic_track.anlz_dir);
        std::fs::create_dir_all(&classic_analysis).unwrap();
        for entry in std::fs::read_dir(super::under(classic.path(), &classic_track.anlz_dir)).unwrap() {
            let entry = entry.unwrap();
            std::fs::copy(entry.path(), classic_analysis.join(entry.file_name())).unwrap();
        }
        std::fs::remove_file(Manifest::path(root)).unwrap();
        let database = root.join("PIONEER/rekordbox/exportLibrary.db");
        {
            let db = rbl_onelibrary::playlists::open_read_write(&database).unwrap();
            db.execute("INSERT INTO history VALUES (7, 1, 'Played', 0, 0)", []).unwrap();
            for position in [1, 2] {
                db.execute("INSERT INTO history_content(history_id,content_id,sequenceNo) VALUES (7,?1,?2)", [raw, position]).unwrap();
            }
        }
        let bytes = std::fs::read(&pdb).unwrap();
        let bytes = rbl_pdb::build::replace_table(&bytes, 11, &[rbl_pdb::rows::simple_named_row(7, "Played")]).unwrap();
        let plays = [1_u16, 2].map(|position| {
            let mut row = raw.to_le_bytes().to_vec();
            row.extend_from_slice(&7_u32.to_le_bytes());
            row.extend_from_slice(&position.to_le_bytes());
            row.extend_from_slice(&[0, 0]);
            row
        });
        std::fs::write(&pdb, rbl_pdb::build::replace_table(&bytes, 12, &plays).unwrap()).unwrap();

        let requested = [SourcePlaylist { id: 45, name: "Requested".into(), track_indices: vec![1], ..Default::default() }];
        let run = || export_with_options(root, &tracks, &requested, &[], &options, &mut |_| {});
        let old_pdb = std::fs::read(&pdb).unwrap();
        let old_one = std::fs::read(&database).unwrap();
        std::fs::remove_file(&classic_audio).unwrap();
        let refused = run().unwrap_err().to_string();
        assert!(refused.contains("conflicting master IDs"), "{refused}");
        assert_eq!(std::fs::read(&pdb).unwrap(), old_pdb);
        assert_eq!(std::fs::read(&database).unwrap(), old_one);
        std::fs::copy(super::under(classic.path(), &classic_track.audio), &classic_audio).unwrap();

        let raw_snapshot = Snapshot::read(root).unwrap();
        assert_eq!(raw_snapshot.legacy_identity[&raw], (123, 101));
        assert_eq!(raw_snapshot.identity[&raw], (123, 102));
        assert_eq!(super::plan::preview(root, &tracks, &requested, &[], &options).unwrap().estimate.copy_bytes, 0);
        assert!(run().unwrap().verified);
        let output = Snapshot::read(root).unwrap();
        let library = output.one.as_ref().unwrap();
        assert_eq!(output.legacy.as_ref(), Some(library));
        assert_eq!(library.tracks.len(), 2);
        for (title, playlist, cue_ms, owner) in [("Classic", "Classic list", 275, 101), ("One", "One list", 530, 102)] {
            let track = library.tracks.iter().find(|track| track.title == title).unwrap();
            assert_eq!(output.identity[&track.id], (123, owner));
            assert_eq!(output.legacy_identity[&track.id], (123, owner));
            assert_eq!(std::fs::read(super::under(root, &track.path)).unwrap(), title.as_bytes());
            let cues = rbl_anlz::Anlz::read(&super::under(root, &track.analysis)).unwrap();
            assert_eq!(cues.legacy_cue_entries()[0].time_ms, cue_ms);
            let playlist = library.playlists.iter().find(|entry| entry.name == playlist).unwrap();
            assert_eq!(playlist.tracks, [track.id, track.id]);
            for histories in [&output.history, &output.legacy_history] {
                assert!(histories.iter().any(|entry| entry.name == "Played" && entry.tracks == [track.id, track.id]));
            }
        }
        let repeat = run().unwrap();
        assert!(repeat.verified);
        assert_eq!(repeat.bytes_copied, 0);
        assert_eq!(Snapshot::read(root).unwrap(), output);
    }

    #[test]
    fn independently_numbered_catalogs_keep_the_same_recordings_on_first_sync() {
        use super::{ExportOptions, Manifest, SourcePlaylist, SourceTrack, SyncSource, export_with_options, snapshot::Snapshot};

        let source = tempfile::tempdir().unwrap();
        let destination = tempfile::tempdir().unwrap();
        let root = destination.path();
        let tracks = ["First", "Second"].map(|title| {
            let (id, year, extension, audio_file_type) = if title == "First" { (41, 2001, "mp3", None) }
                else { (42, 2002, "m4a", Some(6)) };
            let path = source.path().join(format!("{title}.{extension}"));
            std::fs::write(&path, title.as_bytes()).unwrap();
            SourceTrack { id, year, title: title.into(), source_path: path,
                metadata: rbl_core::ExportMetadata { audio_file_type, ..Default::default() }, ..Default::default() }
        });
        let playlists = [SourcePlaylist { id: 31, name: "Both".into(), track_indices: vec![1, 0], ..Default::default() }];
        let sync = SyncSource { db_id: 123, ..Default::default() };
        let options = ExportOptions { sync: Some(&sync), ..Default::default() };
        let run = || export_with_options(root, &tracks, &playlists, &[], &options, &mut |_| {});
        assert!(run().unwrap().verified);
        let original = Snapshot::read(root).unwrap();
        let indexed = original.one.as_ref().unwrap();
        let first = indexed.tracks.iter().find(|track| track.title == "First").unwrap().id;
        let second = indexed.tracks.iter().find(|track| track.title == "Second").unwrap().id;
        std::fs::remove_file(Manifest::path(root)).unwrap();

        let db_path = root.join("PIONEER/rekordbox/exportLibrary.db");
        let db = rbl_onelibrary::playlists::open_read_write(&db_path).unwrap();
        db.execute_batch("PRAGMA foreign_keys=OFF; BEGIN IMMEDIATE").unwrap();
        for table in ["content", "playlist_content"] {
            let statement = format!("UPDATE {table} SET content_id=?1 WHERE content_id=?2");
            for (from, to) in [(first, u32::MAX), (second, first), (u32::MAX, second)] {
                db.execute(&statement, [to, from]).unwrap();
            }
        }
        db.execute_batch("COMMIT").unwrap();
        // The Classic year must supplement the same recording's missing year,
        // even when the other recording occupies its old numeric ID.
        db.execute("UPDATE content SET releaseYear=0, fileType=4 WHERE content_id=?1", [first]).unwrap();
        // Force a path fallback for the second pair and verify that the
        // compatible known Classic owner still identifies the desktop track.
        db.execute("UPDATE content SET masterDbId=0, masterContentId=0 WHERE content_id=?1", [first]).unwrap();
        for (id, name) in [(7, "Collision"), (8, "Mirrored")] {
            db.execute("INSERT INTO history VALUES (?1, 1, ?2, 0, 0)", rusqlite::params![id, name]).unwrap();
            for position in [1, 2] {
                db.execute("INSERT INTO history_content(history_id,content_id,sequenceNo) VALUES (?1,?2,?3)",
                    rusqlite::params![id, first, position]).unwrap();
            }
        }
        drop(db);
        let pdb = root.join("PIONEER/rekordbox/export.pdb");
        let bytes = std::fs::read(&pdb).unwrap();
        let histories = [(7_u32, "Collision", first), (8, "Mirrored", second)];
        let sessions = histories.map(|(id, name, _)| rbl_pdb::rows::simple_named_row(id, name));
        let bytes = rbl_pdb::build::replace_table(&bytes, 11, &sessions).unwrap();
        let plays: Vec<_> = histories.into_iter().flat_map(|(id, _, content)| [1_u16, 2].map(|position| {
            let mut row = content.to_le_bytes().to_vec();
            row.extend_from_slice(&id.to_le_bytes());
            row.extend_from_slice(&position.to_le_bytes());
            row.extend_from_slice(&[0, 0]);
            row
        })).collect();
        std::fs::write(&pdb, rbl_pdb::build::replace_table(&bytes, 12, &plays).unwrap()).unwrap();

        let independently_numbered = Snapshot::read(root).unwrap();
        assert_eq!(independently_numbered.one.as_ref().unwrap().tracks.iter().find(|track| track.title == "First").unwrap().id, second);
        let projected = Snapshot::read_for_first_sync(root, sync.db_id).unwrap();
        assert_eq!(projected.identity[&first], (123, 42));
        let (carried, _) = super::reconcile::all(root, &projected, None).unwrap();
        let second_track = carried.iter().find(|track| track.title == "Second").unwrap();
        assert_eq!(second_track.year, 2002);
        assert_eq!(second_track.metadata.audio_file_type, Some(6));
        assert_eq!(super::plan::preview(root, &tracks, &playlists, &[], &options).unwrap().estimate.copy_bytes, 0);
        let report = run().unwrap();
        assert!(report.verified);
        assert_eq!(report.bytes_copied, 0);
        let output = Snapshot::read(root).unwrap();
        let library = output.one.as_ref().unwrap();
        assert_eq!(output.legacy.as_ref(), Some(library));
        assert_eq!(library.tracks.len(), 2);
        let playlist = library.playlists.iter().find(|playlist| playlist.name == "Both").unwrap();
        assert_eq!(playlist.tracks.iter().map(|id| library.tracks.iter().find(|track| track.id == *id).unwrap().title.as_str()).collect::<Vec<_>>(), ["Second", "First"]);
        let histories_with_tracks = |histories: &[super::snapshot::History]| {
            let mut decoded: Vec<_> = histories.iter().map(|history| (history.name.clone(), history.tracks.iter().map(|id|
                library.tracks.iter().find(|track| track.id == *id).unwrap().title.as_str()).collect::<Vec<_>>())).collect();
            decoded.sort();
            decoded
        };
        let expected = [
            ("Collision".into(), vec!["First", "First"]),
            ("Collision".into(), vec!["Second", "Second"]),
            ("Mirrored".into(), vec!["Second", "Second"]),
        ];
        assert_eq!(histories_with_tracks(&output.history), expected);
        assert_eq!(histories_with_tracks(&output.legacy_history), expected);
        let repeat = run().unwrap();
        assert!(repeat.verified);
        assert_eq!(repeat.bytes_copied, 0);
    }

    #[test]
    fn usb_only_add_preserves_numbered_analysis_on_an_incomplete_device() {
        use super::{DeviceTrack, ExportError, Manifest, SourcePlaylist, SourceTrack, add_in_place_to_playlist,
            analysis_directory, device_library::Format, export, snapshot::Snapshot, staged_files, under};

        let cases = [
            ("missing DAT", &["DAT"][..], false),
            ("malformed DAT", &[][..], false),
            #[cfg(unix)]
            ("dangling DAT", &["DAT"][..], false),
            ("missing EXT", &["EXT"][..], true),
            ("DAT only", &["EXT", "2EX"][..], true),
        ];
        for (case, missing, expected_to_publish) in cases {
            let destination = tempfile::tempdir().unwrap();
            let root = destination.path();
            let audio = "/Music/existing.mp3";
            let new_audio = "/Music/new.mp3";
            std::fs::create_dir(root.join("Music")).unwrap();
            std::fs::write(under(root, audio), [1; 2048]).unwrap();
            std::fs::write(under(root, new_audio), [2; 2048]).unwrap();
            let directory = analysis_directory(audio, "PIONEER");
            let indexed = format!("{directory}/ANLZ0001.DAT");
            let dat = under(root, &indexed);
            std::fs::create_dir_all(dat.parent().unwrap()).unwrap();
            let image = rbl_anlz::AnlzBuilder::new().path(audio).finish();
            let extensions = ["DAT", "EXT", "2EX"];
            for extension in extensions { std::fs::write(dat.with_extension(extension), &image).unwrap(); }
            let existing = SourceTrack {
                id: 5, title: "Existing".into(), source_path: under(root, audio), analysis_source: Some(dat.clone()),
                device: Some(DeviceTrack { id: 5, audio: audio.into(), analysis_dir: directory, preserve: true, ..Default::default() }),
                ..Default::default()
            };
            let playlist = SourcePlaylist { id: 1, name: "Set".into(), track_indices: vec![0], ..Default::default() };
            assert!(export(root, &[existing], &[playlist]).unwrap().verified);
            let before = Snapshot::read(root).unwrap();
            let playlist_id = before.legacy.as_ref().unwrap().playlists[0].id;
            std::fs::remove_file(Manifest::path(root)).unwrap();
            for extension in missing { std::fs::remove_file(dat.with_extension(extension)).unwrap(); }
            if case == "malformed DAT" { std::fs::write(&dat, b"not a valid analysis file").unwrap(); }
            #[cfg(unix)]
            if case == "dangling DAT" { std::os::unix::fs::symlink(dat.with_extension("absent"), &dat).unwrap(); }
            let final_files = || staged_files(root, &[]).unwrap().into_iter().map(|path| {
                let file = root.join(&path);
                let hash = if file.is_symlink() {
                    blake3::hash(std::fs::read_link(file).unwrap().as_os_str().as_encoded_bytes())
                } else {
                    blake3::hash(&std::fs::read(file).unwrap())
                };
                (path, hash)
            }).collect::<Vec<_>>();
            let before_files = final_files();
            let added = SourceTrack {
                title: "New".into(), source_path: under(root, new_audio),
                analysis: vec![("DAT".into(), rbl_anlz::AnlzBuilder::new().path(new_audio).finish())],
                ..Default::default()
            };
            let result = add_in_place_to_playlist(root, Format::DeviceLibrary, playlist_id, &[added]);
            let after = Snapshot::read(root).unwrap();
            if expected_to_publish {
                let report = result.unwrap();
                assert!(report.verified);
                assert_eq!(report.bytes_copied, 0);
            } else {
                let reason = if case == "missing DAT" { "is missing its analysis DAT" }
                    else { "has analysis files that could not be read safely" };
                assert!(matches!(result, Err(ExportError::Conflict(message)) if message.contains(reason)), "{case}");
                assert_eq!(after, before);
                assert_eq!(final_files(), before_files);
                assert!(!super::recovery_pending(root));
            }
            for library in [after.legacy.unwrap(), after.one.unwrap()] {
                assert_eq!(library.playlists[0].tracks.len(), 1 + usize::from(expected_to_publish));
                assert_eq!(library.tracks.iter().find(|track| track.path == audio).unwrap().analysis, indexed);
            }
            for extension in extensions {
                if !expected_to_publish && extension == "DAT" { continue; }
                let path = dat.with_extension(extension);
                if missing.contains(&extension) {
                    assert!(!path.exists());
                } else {
                    assert_eq!(std::fs::read(path).unwrap(), image);
                }
            }
        }
    }

    #[test]
    fn spotify_source_skips_only_new_audio_and_keeps_a_previous_copy() {
        use super::{
            ExportOptions, Manifest, SourcePlaylist, SourceTrack, SyncSource, export_with_options,
            under, verify,
        };

        let source = tempfile::tempdir().unwrap();
        let destination = tempfile::tempdir().unwrap();
        let root = destination.path();
        let audio = [7_u8; 128];
        let local_path = source.path().join("local.mp3");
        let previous_path = source.path().join("previous.mp3");
        std::fs::write(&local_path, audio).unwrap();
        std::fs::write(&previous_path, audio).unwrap();
        let local = SourceTrack {
            id: 1,
            title: "Local".into(),
            source_path: local_path,
            ..Default::default()
        };
        let mut previous = SourceTrack {
            id: 2,
            title: "Previous".into(),
            source_path: previous_path,
            ..Default::default()
        };
        let new_spotify = SourceTrack {
            id: 3,
            title: "Spotify".into(),
            source_path: "spotify:track:6rqhFgbbKwnb9MLmUQDhG6".into(),
            ..Default::default()
        };
        let options = ExportOptions {
            sync: Some(&SyncSource {
                db_id: 123,
                ..Default::default()
            }),
            ..Default::default()
        };
        let export = |root: &std::path::Path, tracks: &[SourceTrack]| {
            let playlist = SourcePlaylist {
                id: 1,
                name: "Set".into(),
                track_indices: (0..tracks.len()).collect(),
                ..Default::default()
            };
            export_with_options(root, tracks, &[playlist], &[], &options, &mut |_| {})
        };

        let initial = export(
            root,
            &[local.clone(), new_spotify.clone(), previous.clone()],
        )
        .unwrap();
        assert!(initial.verified && initial.failed.is_empty());
        assert_eq!(initial.skipped, ["Spotify"]);
        assert_eq!(
            (initial.tracks, verify(root).unwrap().playlist_entries),
            (2, 2)
        );
        let manifest = Manifest::load(root).unwrap();
        let retained = manifest
            .tracks
            .iter()
            .find(|track| track.library_id == previous.id)
            .unwrap();
        let retained_path = under(root, &retained.audio);
        assert_eq!(std::fs::read(&retained_path).unwrap(), audio);

        previous.source_path = "spotify:track:7a3LWj5xSFhFRYmztS8wgK".into();
        let report = export(root, &[local, new_spotify, previous]).unwrap();
        assert!(report.verified && report.failed.is_empty());
        assert_eq!(report.skipped, ["Spotify"]);
        assert!(
            report
                .warnings
                .iter()
                .any(|warning| warning.track_id == 2 && warning.reason == "source-unavailable")
        );
        let verification = verify(root).unwrap();
        assert!(verification.is_ok());
        assert_eq!((verification.tracks, verification.playlist_entries), (2, 2));
        let manifest = Manifest::load(root).unwrap();
        let after = manifest
            .tracks
            .iter()
            .find(|track| track.library_id == 2)
            .unwrap();
        assert_eq!(
            (after.export_id, &after.audio),
            (retained.export_id, &retained.audio)
        );
        assert_eq!(std::fs::read(retained_path).unwrap(), audio);
    }

    #[cfg(windows)]
    #[test]
    fn spotify_source_does_not_mask_other_windows_invalid_name_errors() {
        use super::{SourceTrack, incremental};
        use std::path::Path;

        let spotify = Path::new("spotify:track:6rqhFgbbKwnb9MLmUQDhG6");
        let invalid_path = Path::new("missing|local.mp3");
        assert_eq!(
            std::fs::metadata(spotify).unwrap_err().raw_os_error(),
            Some(123)
        );
        assert_eq!(
            std::fs::metadata(invalid_path).unwrap_err().raw_os_error(),
            Some(123)
        );
        let track = |path: &Path| SourceTrack {
            source_path: path.into(),
            ..Default::default()
        };
        assert!(incremental::inputs(&[track(spotify)]).is_ok());
        assert_eq!(
            incremental::inputs(&[track(invalid_path)])
                .unwrap_err()
                .raw_os_error(),
            Some(123)
        );
        let mut invalid_asset = track(spotify);
        invalid_asset.artwork = Some(spotify.into());
        assert_eq!(
            incremental::inputs(&[invalid_asset])
                .unwrap_err()
                .raw_os_error(),
            Some(123)
        );
        assert_eq!(
            incremental::revision(spotify).unwrap_err().raw_os_error(),
            Some(123)
        );
    }

    #[test]
    fn checkpointed_one_library_wal_does_not_conflict_with_export() {
        check_one_library_wal_during_export(WalChange::ReaderOpens);
    }

    #[test]
    fn committed_one_library_wal_still_conflicts_with_export() {
        check_one_library_wal_during_export(WalChange::WriterCommits);
    }

    #[test]
    fn closing_an_idle_one_library_writer_does_not_conflict_with_export() {
        check_one_library_wal_during_export(WalChange::WriterCloses { commit: false });
    }

    #[test]
    fn closing_a_writer_that_changed_one_library_still_conflicts_with_export() {
        check_one_library_wal_during_export(WalChange::WriterCloses { commit: true });
    }

    #[test]
    fn checkpoint_of_already_observed_one_library_wal_does_not_conflict() {
        check_one_library_wal_during_export(WalChange::AlreadyCommittedWriterCloses { later_commit: false });
    }

    #[test]
    fn checkpoint_at_publication_of_already_observed_one_library_wal_does_not_conflict() {
        check_one_library_wal_at(WalChange::AlreadyCommittedWriterCloses { later_commit: false }, Some("publishing"));
    }

    #[test]
    fn checkpoint_with_a_later_commit_to_the_nonempty_wal_still_conflicts() {
        check_one_library_wal_during_export(WalChange::AlreadyCommittedWriterCloses { later_commit: true });
    }

    #[test]
    fn completed_one_library_checkpoint_with_retained_wal_does_not_conflict() {
        check_one_library_wal_during_export(WalChange::FullyBackfillsWithRetainedWal { later_commit: false });
    }

    #[test]
    fn completed_one_library_checkpoint_with_changed_retained_wal_still_conflicts() {
        check_one_library_wal_during_export(WalChange::FullyBackfillsWithRetainedWal { later_commit: true });
    }

    #[test]
    fn partial_one_library_checkpoint_with_retained_wal_does_not_conflict() {
        check_one_library_wal_during_export(WalChange::PartiallyBackfillsWithRetainedWal { later_commit: false });
    }

    #[test]
    fn partial_one_library_checkpoint_with_new_commit_still_conflicts() {
        check_one_library_wal_during_export(WalChange::PartiallyBackfillsWithRetainedWal { later_commit: true });
    }

    #[test]
    fn cancelling_the_late_partial_checkpoint_projection_leaves_both_catalogs() {
        check_one_library_wal_during_export(WalChange::CancelPartialProjection);
    }

    #[test]
    fn checkpoint_rechecks_the_live_main_after_sampling_the_wal() {
        let root = tempfile::tempdir().unwrap();
        let main = root.path().join("exportLibrary.db");
        let wal = root.path().join("exportLibrary.db-wal");
        std::fs::write(&main, b"projected image").unwrap();
        let expected = super::incremental::content_digest(&main).unwrap().unwrap();
        let matches = || super::incremental::checkpoint_still_matches(
            root.path(), "exportLibrary.db", "exportLibrary.db-wal", &expected, None,
        );
        assert!(matches());
        std::fs::write(&wal, b"new frames").unwrap();
        assert!(!matches());
        // Simulate a newer commit checkpointing after the first main hash
        // was collected, so the initial map would have sampled an absent WAL.
        std::fs::write(&main, b"more recent image").unwrap();
        std::fs::remove_file(&wal).unwrap();
        assert!(!matches());
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum WalChange {
        AlreadyCommittedWriterCloses { later_commit: bool },
        FullyBackfillsWithRetainedWal { later_commit: bool },
        PartiallyBackfillsWithRetainedWal { later_commit: bool },
        CancelPartialProjection,
        ReaderOpens,
        WriterCloses { commit: bool },
        WriterCommits,
    }

    fn check_one_library_wal_during_export(change: WalChange) {
        check_one_library_wal_at(change, None);
    }

    #[allow(clippy::too_many_lines, reason = "the fixture exercises the complete publication sequence")]
    fn check_one_library_wal_at(change: WalChange, stage: Option<&str>) {
        let source = tempfile::tempdir().unwrap();
        let destination = tempfile::tempdir().unwrap();
        let audio = source.path().join("generated.mp3");
        std::fs::write(&audio, [7_u8; 128]).unwrap();
        let tracks = [super::SourceTrack {
            id: 1,
            source_path: audio,
            title: "Generated".into(),
            cues: Some(vec![rbl_anlz::cues::ExportCue { time_ms: 275, ..Default::default() }]),
            analysis: vec![("DAT".into(), rbl_anlz::AnlzBuilder::new().path("/generated.mp3").finish())],
            ..Default::default()
        }];
        let root = destination.path();
        let cancel_pending = std::cell::Cell::new(false);
        let cancel_checks = std::cell::Cell::new(0_u32);
        let run = |name: &str, progress: &mut dyn FnMut(&super::ExportProgress)| {
            let playlist = super::SourcePlaylist {
                id: 1, name: name.into(), track_indices: vec![0], ..Default::default()
            };
            super::export_cancellable_inner(root, &tracks, &[playlist], &[], &super::ExportOptions {
                sync: Some(&super::SyncSource { db_id: 123, ..Default::default() }),
                ..Default::default()
            }, progress, &|| {
                if cancel_pending.get() {
                    cancel_checks.set(cancel_checks.get() + 1);
                    true
                } else {
                    false
                }
            })
        };
        assert!(run("Before", &mut |_| {}).unwrap().verified);
        let manifest = super::Manifest::load(root).unwrap();
        let exported = &manifest.tracks[0];
        let audio = super::under(root, &exported.audio);
        let cue = super::under(root, &exported.anlz_dir).join("ANLZ0000.DAT");
        let original_audio = std::fs::read(&audio).unwrap();
        let original_cue = std::fs::read(&cue).unwrap();
        assert_eq!(rbl_anlz::Anlz::read(&cue).unwrap().legacy_cue_entries()[0].time_ms, 275);
        let database = root.join("PIONEER/rekordbox/exportLibrary.db");
        let wal = database.with_extension("db-wal");
        let shm = database.with_extension("db-shm");
        let cancel_projection = change == WalChange::CancelPartialProjection;
        let partial = cancel_projection || matches!(change, WalChange::PartiallyBackfillsWithRetainedWal { .. });
        let assert_concurrent_edit = |connection: &rusqlite::Connection| {
            if partial {
                let year: i64 = connection.query_row("SELECT releaseYear FROM content", [], |row| row.get(0)).unwrap();
                assert_eq!(year, 2027);
            } else {
                let name: String = connection.query_row("SELECT deviceName FROM property", [], |row| row.get(0)).unwrap();
                assert_eq!(name, "Checkpointed concurrent edit");
            }
        };
        let checkpoint = match change {
            WalChange::AlreadyCommittedWriterCloses { later_commit } => Some((later_commit, false)),
            WalChange::FullyBackfillsWithRetainedWal { later_commit } |
            WalChange::PartiallyBackfillsWithRetainedWal { later_commit } => Some((later_commit, true)),
            WalChange::CancelPartialProjection => Some((false, true)),
            _ => None,
        };
        let writer_closes = matches!(change, WalChange::WriterCloses { .. }) || checkpoint.is_some();
        let mut pinned_reader = None;
        let mut existing_writer = {
            let writer = rbl_onelibrary::playlists::open_read_write(&database).unwrap();
            let mode: String = writer.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0)).unwrap();
            assert_eq!(mode, "wal");
            writer.execute("UPDATE property SET deviceName='Checkpointed'", []).unwrap();
            if partial {
                writer.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
                let reader = rbl_onelibrary::ExportLibrary::open_read_only(&database).unwrap();
                reader.connection().execute_batch("BEGIN").unwrap();
                let name: String = reader.connection().query_row("SELECT deviceName FROM property", [], |row| row.get(0)).unwrap();
                assert_eq!(name, "Checkpointed");
                pinned_reader = Some(reader);
                writer.execute("UPDATE content SET releaseYear=2026", []).unwrap();
            }
            if checkpoint.is_none() {
                let busy: i64 = writer.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0)).unwrap();
                assert_eq!(busy, 0);
            }
            writer_closes.then_some(writer)
        };
        if existing_writer.is_some() {
            assert_eq!(std::fs::metadata(&wal).unwrap().len() == 0, checkpoint.is_none());
            assert!(shm.exists());
        } else {
            assert!(!wal.exists() && !shm.exists());
        }
        let initial = std::fs::read(&database).unwrap();
        let projected = checkpoint.filter(|&(_, retains_wal)| retains_wal).map(|_| {
            super::incremental::checkpointed_digest(root,
                "PIONEER/rekordbox/exportLibrary.db", "PIONEER/rekordbox/exportLibrary.db-wal",
                &super::incremental::databases(root).unwrap(), &|| false,
            ).unwrap()
        });
        let mut concurrent_writer = None;
        let mut checkpointed_edit = None;
        let mut retained_edit_wal = None;
        let mut staged = false;
        let mut publishing = false;
        let default_stage = if writer_closes { "verifying" } else { "database" };
        let change_at = stage.unwrap_or(default_stage);
        let result = run("After", &mut |progress| {
            if progress.stage == "publishing" {
                publishing = true;
            }
            if progress.stage != change_at || staged {
                return;
            }
            staged = true;
            assert_eq!(std::fs::read(&database).unwrap(), initial);
            if let Some((later_commit, retains_wal)) = checkpoint {
                assert!(std::fs::metadata(&wal).unwrap().len() > 0);
                let writer = existing_writer.take().unwrap();
                let name: String = writer.query_row("SELECT deviceName FROM property", [], |row| row.get(0)).unwrap();
                assert_eq!(name, "Checkpointed");
                let initial_wal = std::fs::read(&wal).unwrap();
                if later_commit {
                    // Preserve the first transaction's independent page as
                    // checkpointable even when this variant adds a new frame.
                    let update = if partial {
                        "UPDATE content SET releaseYear=2027"
                    } else {
                        "UPDATE property SET deviceName='Checkpointed concurrent edit'"
                    };
                    writer.execute(update, []).unwrap();
                }
                if retains_wal {
                    let (busy, frames, backfilled): (i64, i64, i64) = writer.query_row(
                        "PRAGMA wal_checkpoint(PASSIVE)", [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                    ).unwrap();
                    assert_eq!(busy, 0);
                    assert!(frames > 0);
                    assert!(backfilled > 0);
                    if partial {
                        assert!(backfilled < frames, "the pinned reader must leave a partial checkpoint");
                    } else {
                        assert_eq!(frames, backfilled);
                    }
                    // A last read-only connection leaves the backfilled WAL
                    // present without keeping any live writer for publication.
                    let reader = rbl_onelibrary::ExportLibrary::open_read_only(&database).unwrap();
                    drop(writer);
                    drop(reader);
                    drop(pinned_reader.take());
                    let retained_wal = std::fs::read(&wal).unwrap();
                    let actual = super::incremental::content_digest(&database).unwrap();
                    if later_commit {
                        assert_ne!(retained_wal, initial_wal);
                        assert_ne!(actual, projected);
                        retained_edit_wal = Some(retained_wal);
                    } else {
                        assert_eq!(retained_wal, initial_wal);
                        if partial {
                            assert_ne!(actual, projected);
                            let after = super::incremental::checkpointed_digest(
                                root, "PIONEER/rekordbox/exportLibrary.db", "PIONEER/rekordbox/exportLibrary.db-wal",
                                &super::incremental::databases(root).unwrap(), &|| false,
                            );
                            assert_eq!(after, projected);
                        } else {
                            assert_eq!(actual, projected);
                        }
                    }
                } else {
                    drop(writer);
                    assert!(!wal.exists() && !shm.exists());
                }
                assert!(std::fs::read(&database).unwrap() != initial, "checkpoint left the main file unchanged");
                let reader = rbl_onelibrary::ExportLibrary::open_read_only(&database).unwrap();
                if later_commit {
                    checkpointed_edit = Some(std::fs::read(&database).unwrap());
                    assert_concurrent_edit(reader.connection());
                } else {
                    let name: String = reader.connection().query_row("SELECT deviceName FROM property", [], |row| row.get(0)).unwrap();
                    assert_eq!(name, "Checkpointed");
                }
                cancel_pending.set(cancel_projection);
                return;
            }
            if change == WalChange::ReaderOpens {
                assert!(!wal.exists() && !shm.exists());
                // An external SQLite reader can still create empty sidecars.
                // RBXport's private reads leave this checkpointed device alone.
                let reader = rbl_onelibrary::ExportLibrary::open_read_only(&database).unwrap();
                assert_eq!(std::fs::metadata(&wal).unwrap().len(), 0);
                drop(reader);
            }
            if let WalChange::WriterCloses { commit } = change {
                assert_eq!(std::fs::metadata(&wal).unwrap().len(), 0);
                let writer = existing_writer.take().unwrap();
                if commit {
                    writer.execute("UPDATE property SET deviceName='Checkpointed concurrent edit'", []).unwrap();
                    assert!(std::fs::metadata(&wal).unwrap().len() > 0);
                }
                drop(writer);
                assert!(!wal.exists() && !shm.exists(), "the last writer removed the sidecars");
                let main = std::fs::read(&database).unwrap();
                if commit {
                    assert_ne!(main, initial);
                    checkpointed_edit = Some(main);
                } else {
                    assert_eq!(main, initial);
                }
            }
            if change == WalChange::WriterCommits {
                assert!(!wal.exists() && !shm.exists());
                let writer = rusqlite::Connection::open_with_flags(&database, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();
                writer.pragma_update(None, "cipher", "sqlcipher").unwrap();
                writer.pragma_update(None, "legacy", 4).unwrap();
                writer.pragma_update(None, "key", rbl_onelibrary::key::passphrase().unwrap()).unwrap();
                writer.execute("UPDATE property SET deviceName='Concurrent edit'", []).unwrap();
                assert!(std::fs::metadata(&wal).unwrap().len() > 0);
                concurrent_writer = Some(writer);
            }
        });
        assert!(staged);
        assert_eq!(std::fs::read(&audio).unwrap(), original_audio);
        assert_eq!(std::fs::read(&cue).unwrap(), original_cue);
        if cancel_projection {
            assert!(!publishing);
            assert!(cancel_checks.get() >= 2, "the proof copy and its caller both observed cancellation");
            assert!(matches!(result, Err(super::ExportError::Cancelled)));
            let current = super::snapshot::Snapshot::read(root).unwrap();
            assert_eq!(current.legacy.unwrap().playlists[0].name, "Before");
            assert_eq!(current.one.unwrap().playlists[0].name, "Before");
        } else if change == WalChange::WriterCommits {
            assert!(!publishing);
            assert_eq!(
                result.unwrap_err().to_string(),
                "USB sync conflict: The device changed during sync. Close other writers and retry."
            );
            assert_eq!(std::fs::read(&database).unwrap(), initial);
            assert!(std::fs::metadata(&wal).unwrap().len() > 0);
            let writer = concurrent_writer.unwrap();
            let name: String = writer.query_row("SELECT deviceName FROM property", [], |row| row.get(0)).unwrap();
            assert_eq!(name, "Concurrent edit");
        } else if let Some(main) = checkpointed_edit {
            assert!(!publishing);
            assert_eq!(
                result.unwrap_err().to_string(),
                "USB sync conflict: The device changed during sync. Close other writers and retry."
            );
            assert_eq!(std::fs::read(&database).unwrap(), main);
            // The read-only verification in the callback can create
            // empty sidecars again after the writer removed them.
            if let Some(bytes) = retained_edit_wal {
                assert_eq!(std::fs::read(&wal).unwrap(), bytes);
            } else {
                assert!(std::fs::metadata(&wal).map_or_else(
                    |error| error.kind() == std::io::ErrorKind::NotFound,
                    |metadata| metadata.len() == 0,
                ));
            }
            let current = super::snapshot::Snapshot::read(root).unwrap();
            assert_eq!(current.legacy.unwrap().playlists[0].name, "Before");
            assert_eq!(current.one.unwrap().playlists[0].name, "Before");
            let read = rbl_onelibrary::ExportLibrary::open_read_only(&database).unwrap();
            assert_concurrent_edit(read.connection());
        } else {
            let report = result.unwrap();
            assert!(publishing && report.verified);
            assert_eq!(report.bytes_copied, 0);
            let current = super::snapshot::Snapshot::read(root).unwrap();
            assert_eq!(current.legacy.unwrap().playlists[0].name, "After");
            assert_eq!(current.one.unwrap().playlists[0].name, "After");
            assert!(!wal.exists() && !shm.exists());
            let read = rbl_onelibrary::ExportLibrary::open_read_only(&database).unwrap();
            let name: String = read.connection().query_row("SELECT deviceName FROM property", [], |row| row.get(0)).unwrap();
            assert_eq!(name, "Checkpointed");
        }
    }

    #[test]
    fn export_allocates_separate_audio_paths_for_exfat_upcase_aliases() {
        let basename = format!("{}.mp3", "é".repeat(80));
        let tracks = [("a", "A\u{300}nne / & ς"), ("b", "Ànne / & σ"), ("c", "Ànne / & τ")].map(|(folder, artist)| super::SourceTrack {
            source_path: std::path::Path::new(folder).join(&basename),
            artist: artist.into(),
            ..Default::default()
        });
        let destination = std::path::Path::new("unused-destination");
        let placements = super::layouts(
            destination, &tracks, &[1, 2, 3], "PIONEER", None, &[None, None, None],
            &std::collections::BTreeSet::new(),
        ).unwrap();
        assert!(basename.len() > super::FILE_NAME_MAX);
        for placement in &placements {
            assert!(placement.audio.starts_with("/Contents/Ànne _ & "));
            assert!(Path::new(&placement.file_name).extension().is_some_and(|ext| ext.eq_ignore_ascii_case("mp3")));
            assert!(placement.file_name.encode_utf16().count() <= 255);
        }

        // Microsoft exFAT §7.2.5.1, Table 25, maps both U+03C2 and
        // U+03C3 to U+03A3. Model just those two entries in this oracle.
        let physical_keys: Vec<_> = placements.iter()
            .map(|placement| placement.audio.replace(['ς', 'σ'], "Σ"))
            .collect();
        assert_ne!(physical_keys[0], physical_keys[2], "different artists stay distinct");
        assert_eq!(placements[0].file_name, placements[2].file_name, "unrelated name needs no suffix");
        assert_ne!(physical_keys[0], physical_keys[1], "exFAT aliases need separate filenames");
    }

    #[test]
    fn export_allocates_separate_audio_paths_around_existing_spellings() {
        use super::{DeviceTrack, SourceTrack};
        let preserved_path = "/Contents/ς/UnknownAlbum/same.mp3";
        let in_place_path = "/Contents/σ/UnknownAlbum/same.mp3";
        let tracks = [
            SourceTrack {
                device: Some(DeviceTrack {
                    preserve: true,
                    audio: preserved_path.into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
            SourceTrack { ..Default::default() },
            SourceTrack {
                source_path: "fresh/same.mp3".into(),
                artist: "Σ".into(),
                ..Default::default()
            },
        ];
        let previous_in_place = std::collections::BTreeSet::from([
            super::path_key("/Contents/ς/UnknownAlbum/same-3.mp3"),
        ]);
        let placements = super::layouts(
            std::path::Path::new("unused-destination"), &tracks, &[1, 2, 3], "PIONEER", None,
            &[None, Some(in_place_path.into()), None], &previous_in_place,
        ).unwrap();
        assert_eq!(placements[0].audio, preserved_path);
        assert_eq!(placements[1].audio, in_place_path);
        assert_eq!(placements[2].audio, "/Contents/Σ/UnknownAlbum/same-3-1.mp3");
    }

    #[test]
    fn export_allocates_separate_audio_paths_without_renaming_distinct_managed_files() {
        let destination = tempfile::tempdir().unwrap();
        let root = destination.path();
        let tracks = [(3, "Σ"), (1, "ς"), (2, "σ")].map(|(id, artist)| super::SourceTrack {
            id,
            source_path: format!("{id}/same.mp3").into(),
            artist: artist.into(),
            ..Default::default()
        });
        let old_audio = ["/Contents/ς/UnknownAlbum/same.mp3", "/Contents/σ/UnknownAlbum/same.mp3"];
        let [first, second] = old_audio.map(|path| super::under(root, path));
        std::fs::create_dir_all(first.parent().unwrap()).unwrap();
        std::fs::write(&first, b"first recording").unwrap();
        let case_sensitive = !second.exists();
        if case_sensitive {
            std::fs::create_dir_all(second.parent().unwrap()).unwrap();
            std::fs::write(&second, b"second recording").unwrap();
            assert!(!rbl_core::durable::same_root(&first, &second).unwrap());
        }
        let entries: Vec<_> = tracks[1..].iter().zip(old_audio).map(|(track, audio)| {
            serde_json::json!({
                "library_id": track.id, "export_id": track.id, "source": track.source_path,
                "audio": audio, "anlz_dir": "", "size": 0, "modified": 0, "analysis": 0,
                "preserved": false,
            })
        }).collect();
        let mut previous: super::Manifest = serde_json::from_value(serde_json::json!({
            "version": 2, "tracks": entries, "playlists": [], "written": "2026-11-30",
        })).unwrap();
        let message = "USB sync conflict: Two exported audio paths point to the same file. The device was left unchanged.";
        let assert_saved_refusal = |manifest: &super::Manifest| {
            manifest.save(root).unwrap();
            let original = std::fs::read(super::Manifest::path(root)).unwrap();
            assert_eq!(super::export(root, &tracks, &[]).unwrap_err().to_string(), message);
            assert_eq!(std::fs::read(super::Manifest::path(root)).unwrap(), original);
            assert_eq!(std::fs::read(&first).unwrap(), b"first recording");
            assert_eq!(std::fs::read(&second).unwrap(), b"first recording");
        };
        if !case_sensitive {
            assert!(rbl_core::durable::same_root(&first, &second).unwrap());
            for already_in_place in [false, true] {
                previous.tracks[1].in_place = already_in_place;
                assert_saved_refusal(&previous);
            }
            // The second spelling can also arrive as a newly selected
            // in-place file that was not previously in the manifest.
            previous.tracks.pop();
            assert_eq!(super::layouts(
                root, &tracks, &[3, 1, 2], "PIONEER", Some(&previous),
                &[None, None, Some(old_audio[1].into())], &std::collections::BTreeSet::new(),
            ).err().unwrap().to_string(), message);
            return;
        }
        super::reject_aliased_managed_audio(root, &previous).unwrap();
        let allocate = || super::layouts(
            root, &tracks, &[3, 1, 2], "PIONEER", Some(&previous), &[None, None, None],
            &std::collections::BTreeSet::new(),
        ).unwrap();

        let placements = allocate();
        assert_eq!(placements[1].audio, old_audio[0]);
        assert_eq!(placements[0].audio, "/Contents/Σ/UnknownAlbum/same-3.mp3");
        assert_eq!(placements[2].audio, old_audio[1]);
        assert_eq!(std::fs::read(&first).unwrap(), b"first recording");
        assert_eq!(std::fs::read(&second).unwrap(), b"second recording");
        let mixed = super::layouts(
            root, &tracks, &[3, 1, 2], "PIONEER", Some(&previous),
            &[None, None, Some(old_audio[1].into())], &std::collections::BTreeSet::new(),
        ).unwrap();
        assert_eq!(mixed[1].audio, old_audio[0]);
        assert_eq!(mixed[2].audio, old_audio[1]);
        assert_eq!(mixed[0].audio, "/Contents/Σ/UnknownAlbum/same-3.mp3");
        std::fs::remove_file(&second).unwrap();
        super::reject_aliased_managed_audio(root, &previous).unwrap();
        let missing = allocate();
        assert_eq!(missing[0].audio, "/Contents/Σ/UnknownAlbum/same-3.mp3");
        assert_eq!(missing[1].audio, old_audio[0]);
        assert_eq!(missing[2].audio, "/Contents/σ/UnknownAlbum/same-2.mp3");
        let [first_witness, missing_witness] = old_audio.map(|audio| super::AudioWitness {
            lower: super::path_key(audio),
            file: super::under(root, audio),
            managed: true,
        });
        assert!(matches!(
            super::distinct_audio(&[first_witness], &missing_witness),
            Err(super::ExportError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound
        ));
        std::fs::hard_link(&first, &second).unwrap();
        assert!(rbl_core::durable::same_root(&first, &second).unwrap());
        assert_saved_refusal(&previous);
    }

    #[test]
    fn blue_analysis_is_published_and_linked_with_a_malformed_two_ex() {
        let source = tempfile::tempdir().unwrap();
        let destination = tempfile::tempdir().unwrap();
        let audio = source.path().join("waveform.mp3");
        std::fs::write(&audio, [7_u8; 4096]).unwrap();
        let dat = rbl_anlz::AnlzBuilder::new()
            .path("?/waveform.mp3")
            .waveform_preview(b"PWAV", &[9; 400])
            .waveform_preview(b"PWV2", &[5; 100])
            .finish();
        let ext = rbl_anlz::AnlzBuilder::new()
            .path("?/waveform.mp3")
            .waveform_scroll(b"PWV3", 1, &[0x65; 150])
            .finish();
        let two = rbl_anlz::AnlzBuilder::new()
            .path("?/waveform.mp3")
            .waveform_scroll(b"PWV7", 3, &[4; 450])
            .finish();
        let base = source.path().join("ANLZ0000.DAT");
        std::fs::write(&base, &dat).unwrap();
        std::fs::write(base.with_extension("EXT"), &ext).unwrap();
        std::fs::write(base.with_extension("2EX"), []).unwrap();
        let tracks = [super::SourceTrack {
            id: 1,
            source_path: audio,
            title: "Waveform".into(),
            analysis_source: Some(base.clone()),
            ..Default::default()
        }];
        let export = |name: &str| {
            let playlist = super::SourcePlaylist { id: 1, name: name.into(), track_indices: vec![0], ..Default::default() };
            super::export(destination.path(), &tracks, &[playlist]).unwrap()
        };
        let published = export("Original");
        assert!(published.verified);
        assert_eq!(published.warnings[0].reason, "analysis-partial");

        let libraries = super::snapshot::Snapshot::read(destination.path()).unwrap();
        let legacy = &libraries.legacy.as_ref().unwrap().tracks[0];
        let one = &libraries.one.as_ref().unwrap().tracks[0];
        assert_eq!(legacy.analysis, one.analysis);
        assert_eq!(legacy.path, one.path);
        let linked = super::checked_under(destination.path(), &legacy.analysis).unwrap();
        let exported_dat = rbl_anlz::Anlz::read(&linked).unwrap();
        let exported_ext = rbl_anlz::Anlz::read(&linked.with_extension("EXT")).unwrap();
        assert_eq!(exported_dat.path().as_deref(), Some(legacy.path.as_str()));
        assert_eq!(exported_ext.path().as_deref(), Some(legacy.path.as_str()));
        assert_eq!(exported_dat.waveform(b"PWAV"), Some((1, &[9; 400][..])));
        assert_eq!(exported_dat.waveform(b"PWV2"), Some((1, &[5; 100][..])));
        assert_eq!(exported_ext.waveform(b"PWV3"), Some((1, &[0x65; 150][..])));
        assert!(!linked.with_extension("2EX").exists());
        let again = export("Original");
        assert!(again.up_to_date);
        assert_eq!((again.bytes_copied, again.analysis_files), (0, 0));
        assert_eq!(again.warnings[0].reason, "analysis-partial");
        let renamed = export("Renamed");
        assert!(!renamed.up_to_date);
        assert_eq!(renamed.warnings[0].reason, "analysis-partial");
        assert_eq!(export("Renamed").warnings[0].reason, "analysis-partial");

        // A v6 publication that reported the old whole-bundle failure can
        // retry that track without retiring its trusted audio receipts.
        let mut old = super::Manifest::load(destination.path()).unwrap();
        let generation = old.generation.as_mut().unwrap();
        generation.source_analysis_recovery = false;
        generation.warnings[0].reason = "analysis-unavailable".into();
        generation.warnings[0].detail = Some("Invalid analysis ANLZ0000.2EX: fixture".into());
        old.save(destination.path()).unwrap();
        let migrated = export("Renamed");
        assert!(!migrated.up_to_date);
        assert_eq!(migrated.warnings[0].reason, "analysis-partial");
        assert_eq!(migrated.bytes_copied, 0);

        std::fs::write(base.with_extension("2EX"), &two).unwrap();
        assert!(export("Renamed").verified);
        let saved_companion = std::fs::read(linked.with_extension("2EX")).unwrap();
        std::fs::write(base.with_extension("2EX"), []).unwrap();
        let retained = export("Renamed");
        assert!(retained.verified);
        assert_eq!(retained.warnings[0].reason, "analysis-kept");
        assert_eq!(std::fs::read(linked.with_extension("2EX")).unwrap(), saved_companion);

        let changed_ext = rbl_anlz::AnlzBuilder::new()
            .path("?/waveform.mp3")
            .waveform_scroll(b"PWV3", 1, &[0x43; 120])
            .finish();
        std::fs::write(base.with_extension("EXT"), changed_ext).unwrap();
        let reanalyzed = export("Renamed");
        assert!(reanalyzed.verified);
        assert_eq!(reanalyzed.warnings[0].reason, "analysis-partial");
        assert!(!linked.with_extension("2EX").exists());
        let exported = rbl_anlz::Anlz::read(&linked.with_extension("EXT")).unwrap();
        assert_eq!(exported.waveform(b"PWV3"), Some((1, &[0x43; 120][..])));

        std::fs::write(base.with_extension("2EX"), &two).unwrap();
        assert!(export("Renamed").verified);
        let untrusted = rbl_anlz::AnlzBuilder::new()
            .waveform_scroll(b"PWV7", 3, &[8; 300])
            .finish();
        std::fs::write(linked.with_extension("2EX"), untrusted).unwrap();
        std::fs::write(base.with_extension("2EX"), []).unwrap();
        let verified = export("Renamed");
        assert!(verified.verified);
        assert_eq!(verified.warnings[0].reason, "analysis-partial");
        assert!(!linked.with_extension("2EX").exists());
    }

    #[test]
    fn one_library_io_keeps_the_os_kind_and_flush_context() {
        #[cfg(unix)]
        let codes = [5, 28, 13, 30, 45];
        #[cfg(windows)]
        let codes = [23, 483, 1117, 112, 5];
        #[cfg(not(any(unix, windows)))]
        let codes = [28];
        for code in codes {
            let raw = std::io::Error::from_raw_os_error(code);
            let kind = raw.kind();
            let expected = format!("could not write exportLibrary.db: could not flush the new database: {raw}");
            let error = rbl_onelibrary::Error::Io(std::io::Error::new(kind, format!("could not flush the new database: {raw}")));
            let mapped = super::ExportError::from(error);
            assert_eq!(mapped.to_string(), expected);
            let super::ExportError::Io(mapped) = mapped else { panic!("a typed database I/O error became text"); };
            assert_eq!(mapped.kind(), kind);
        }
    }

    #[test]
    fn one_library_non_io_errors_keep_their_original_category_and_text() {
        for error in [
            rbl_onelibrary::Error::Sqlite(rusqlite::Error::InvalidQuery),
            rbl_onelibrary::Error::Sqlite(rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_IOERR), Some("SQL I/O error (os error 5)".into()))),
            rbl_onelibrary::Error::Sqlite(rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_SCHEMA), Some("schema changed (os error 5)".into()))),
            rbl_onelibrary::Error::Key(rbl_onelibrary::key::KeyError::WrongPrefix),
            rbl_onelibrary::Error::Open { path: "fixture.db".into(), source: rusqlite::Error::InvalidQuery },
            rbl_onelibrary::Error::Exists("fixture.db".into()),
        ] {
            let expected = error.to_string();
            let super::ExportError::OneLibrary(mapped) = super::ExportError::from(error) else { panic!("non-I/O error was reclassified"); };
            assert_eq!(mapped, expected);
        }
    }

    #[test]
    fn one_library_target_collision_keeps_the_move_label_and_existing_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("exportLibrary.db");
        let builder = rbl_onelibrary::build::Builder::create(&target).unwrap();
        std::fs::write(&target, b"another writer's bytes").unwrap();
        let error = builder.finish("fixture", "2026-11-25", 0).unwrap_err();
        let mapped = super::ExportError::from(error);
        assert!(mapped.to_string().contains("could not move the new database into place"));
        assert!(!mapped.to_string().contains("could not flush"));
        let super::ExportError::Io(mapped) = mapped else { panic!("the typed move failure became text"); };
        assert_eq!(mapped.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(target).unwrap(), b"another writer's bytes");
    }

    #[test]
    fn historical_collision_spelling_has_a_narrow_relative_shape() {
        assert_eq!(super::historical_audio_spelling("/Contents/A/B\\one-7.mp3"), Some("/Contents/A/B/one-7.mp3".into()));
        for unsupported in ["/Contents/A/B/one-7.mp3", "C:\\Contents\\one.mp3", "/Contents/A\\one.mp3",
            "/Contents/A/B/C\\one.mp3", "/Contents/A/..\\one.mp3", "/Contents/A/B\\../one.mp3",
            "/Contents/A/B\\one\\two.mp3", "/Contents/A/B\\", "/Contents/A/B\\one:stream"] {
            assert_eq!(super::historical_audio_spelling(unsupported), None, "{unsupported}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_historical_audio_alias_requires_an_existing_regular_file() {
        let root = tempfile::tempdir().unwrap();
        let audio = "/Contents/A/B\\one-7.mp3";
        assert_eq!(super::historical_audio_alias(root.path(), audio), None);
        let target = root.path().join("Contents/A/B/one-7.mp3");
        std::fs::create_dir_all(&target).unwrap();
        assert_eq!(super::historical_audio_alias(root.path(), audio), None);
        std::fs::remove_dir(&target).unwrap();
        std::fs::write(&target, b"audio").unwrap();
        assert_eq!(super::historical_audio_alias(root.path(), audio), Some("/Contents/A/B/one-7.mp3".into()));
    }

    #[cfg(not(windows))]
    #[test]
    fn a_unix_literal_backslash_is_not_a_windows_audio_alias() {
        let root = tempfile::tempdir().unwrap();
        let literal = root.path().join("Contents/A/B\\one-7.mp3");
        std::fs::create_dir_all(literal.parent().unwrap()).unwrap();
        std::fs::write(&literal, b"literal Unix filename").unwrap();
        assert_eq!(super::historical_audio_alias(root.path(), "/Contents/A/B\\one-7.mp3"), None);
        assert_eq!(std::fs::read(literal).unwrap(), b"literal Unix filename");
    }

    #[test]
    fn a_collision_suffixed_path_keeps_forward_slashes_whatever_the_host() {
        // `Path::join` on Windows gave `/Contents/A/B\\one-7.mp3` (#788).
        assert_eq!(super::sibling("/Contents/A/B/one.mp3", "one-7.mp3"), "/Contents/A/B/one-7.mp3");
        assert_eq!(super::sibling("one.mp3", "two.mp3"), "/Contents/two.mp3");
    }

    use super::*;

    /// rekordbox 7's `syncMyTag` takes `DBID + 1` and the cloud id as its
    /// own and `DBID` as rekordbox 6's (#640).
    #[test]
    fn the_my_tag_master_id_is_rekordbox_7s() {
        let sync = |db_id, cloud_db_id| SyncSource { db_id, cloud_db_id, ..Default::default() };
        assert_eq!(my_tag_master_db_id(Some(&sync(6_230_574, 0))), 6_230_575, "not DBID, rekordbox 6's");
        assert_eq!(my_tag_master_db_id(Some(&sync(6_230_574, 3_942_139_879))), 3_942_139_879);
        assert_eq!(my_tag_master_db_id(Some(&sync(u64::from(u32::MAX), 0))), 0, "a 32-bit add, as rekordbox's");
        assert_eq!(my_tag_master_db_id(Some(&sync(0, 0))), 0);
        assert_eq!(my_tag_master_db_id(None), 0);
    }

    /// ENXIO, ENODEV and EIO mean the stick went away on macOS and Linux.
    /// The same numbers on Windows are Access denied, Invalid handle and
    /// Write protected, which are not a vanished device; Windows has its own
    /// not-ready and not-connected codes.
    #[test]
    fn device_gone_codes_are_the_operating_systems_own() {
        let gone = |code| is_device_gone(&std::io::Error::from_raw_os_error(code));
        if cfg!(unix) {
            assert!(gone(5) && gone(6) && gone(19));
            assert!(!gone(30) && !gone(2) && !gone(13));
        }
        if cfg!(windows) {
            assert!(!gone(5) && !gone(6) && !gone(19), "access denied, invalid handle, write protected");
            assert!(gone(21) && gone(55) && gone(1167));
        }
        assert!(!is_device_gone(&std::io::Error::other("Input/output error")));
    }

    #[test]
    fn analysis_paths_match_independent_rekordbox_exports() {
        assert_eq!(analysis_directory("/Contents/Hosanna, Westend/Drum Death - Extended Mix/20130688_drum_death_(extended_mix).mp3", "PIONEER"), "/PIONEER/USBANLZ/P002/0002583E");
        assert_eq!(analysis_directory("/Contents/Meduza, Aya Anne, GENESI (ITA)/Freak EP/20063130_freak_(feat._aya_anne)_(feat._aya_a.mp3", "PIONEER"), "/PIONEER/USBANLZ/P018/00008F82");
    }

    #[test]
    fn hfs_names_select_the_hidden_rekordbox_root() {
        for name in ["hfs", "HFS+", "hfsplus", "Mac OS Extended (Journaled)"] {
            assert_eq!(ExportRoot::for_file_system(name), Some(ExportRoot::Hidden), "{name}");
        }
        for name in ["FAT32", "exFAT", "APFS", "ext4", ""] {
            assert_eq!(ExportRoot::for_file_system(name), None, "{name}");
        }
    }

    #[test]
    fn fat_safe_replaces_characters_a_stick_cannot_hold() {
        assert_eq!(fat_safe("A/B:C*D?E"), "A_B_C_D_E");
        assert_eq!(fat_safe("trailing dots..."), "trailing dots");
        assert_eq!(fat_safe(""), "Unknown");
        assert_eq!(fat_safe("   "), "Unknown");
        // Unicode is fine on FAT32 long names.
        assert_eq!(fat_safe("Ébano — Tiësto"), "Ébano — Tiësto");
        assert_eq!(fat_safe("Kesa\u{308} (On Kaunis).aiff"), "Kesä (On Kaunis).aiff");
    }

    /// #844: syncing an artist, album or track named exactly a Windows
    /// reserved device name failed every stick at once with `ERROR_INVALID_NAME`
    /// (os error 123), because `CreateFile`/`CreateDirectory` reject these
    /// names even written with an extension, and nothing sanitized them.
    #[test]
    fn fat_safe_escapes_windows_reserved_device_names() {
        assert_eq!(fat_safe("CON"), "_CON");
        assert_eq!(fat_safe("con"), "_con");
        assert_eq!(fat_safe("Nul"), "_Nul");
        assert_eq!(fat_safe("COM1"), "_COM1");
        assert_eq!(fat_safe("lpt9"), "_lpt9");
        assert_eq!(dir_name("AUX"), "_AUX");
        assert_eq!(fat_file_name("PRN.mp3"), "_PRN.mp3");
        // Win32 also reserves the Latin-1 superscript digits, including
        // names with extensions; other Unicode digits are not aliases.
        for prefix in ["COM", "com", "LPT", "lPt"] {
            for digit in ["¹", "²", "³"] {
                for extension in ["", ".mp3", ".tar.gz"] {
                    let name = format!("{prefix}{digit}{extension}");
                    assert_eq!(fat_safe(&name), format!("_{name}"));
                }
            }
        }
        assert_eq!(fat_safe("COM¹. "), "_COM¹");
        assert_eq!(fat_safe("lpt².mp3 "), "_lpt².mp3");
        for name in ["COM⁴", "COM₁", "COM١", "COM１", "LPT⁵", "LPTⅢ", "LPT³music", "music COM¹"] {
            assert_eq!(fat_safe(name), name);
        }
        // Not reserved: longer names and non-matching digits stay untouched.
        assert_eq!(fat_safe("Content"), "Content");
        assert_eq!(fat_safe("COM10"), "COM10");
        assert_eq!(fat_safe("CONTACT"), "CONTACT");
    }

    /// #1225: Win32 skips spaces between a device name and its extension, so
    /// `CON .mp3` is still the console device and `CreateFile` refuses it.
    #[test]
    fn spaces_before_the_extension_do_not_hide_a_reserved_device_name() {
        for base in ["CON", "nul", "Aux", "COM1", "lpt9", "COM\u{b9}", "CONIN$"] {
            for gap in [" ", "  ", "   "] {
                for extension in [".mp3", ".tar.gz", "..mp3"] {
                    let name = format!("{base}{gap}{extension}");
                    assert_eq!(fat_safe(&name), format!("_{name}"), "{name:?}");
                    assert_eq!(fat_file_name(&name), format!("_{name}"), "{name:?}");
                    assert_eq!(dir_name(&name), format!("_{name}"), "{name:?}");
                }
            }
        }
        // A space before more text, or an extra letter, is an ordinary name.
        for name in ["CON Band.mp3", "CON x .mp3", "CONX .mp3", "COM10 .mp3", "CO N.mp3"] {
            assert_eq!(fat_safe(name), name);
        }
        // Truncation can leave spaces between the device name and the extension.
        let long = format!("CON{}x.mp3", " ".repeat(FILE_NAME_MAX));
        let shortened = fat_file_name(&long);
        assert!(shortened.len() <= FILE_NAME_MAX);
        assert_eq!(shortened, "_CON.mp3");
    }

    #[test]
    fn console_device_names_are_escaped_without_matching_nearby_names() {
        for base in ["CONIN$", "CONOUT$", "conin$", "ConOut$"] {
            assert_eq!(dir_name(base), format!("_{base}"));
            for suffix in ["", ".mp3", ".one.two"] {
                let name = format!("{base}{suffix}");
                assert_eq!(fat_file_name(&name), format!("_{name}"));
            }
        }
        for allowed in ["CONIN", "CONOUT", "CONIN$X", "XCONOUT$", "CONIN$ Band", "CONIN＄"] {
            assert_eq!(dir_name(allowed), allowed);
            let name = format!("{allowed}.mp3");
            assert_eq!(fat_file_name(&name), name);
        }
    }

    #[test]
    fn truncation_cannot_create_a_reserved_device_basename() {
        for base in ["CON", "NUL", "AUX", "com1", "LPT¹"] {
            let original = format!("{base}{}Band", " ".repeat(DIR_NAME_MAX - base.chars().count()));
            assert_eq!(dir_name(&original), format!("_{base}"));
            let filename = format!("{base}{}x.mp3", " ".repeat(FILE_NAME_MAX - 4 - base.len()));
            assert_eq!(fat_file_name(&filename), format!("_{base}.mp3"));
        }
        let allowed = format!("COM⁴{}Band", " ".repeat(DIR_NAME_MAX - 4));
        assert_eq!(dir_name(&allowed), "COM⁴");
        assert_eq!(fat_file_name("CON Band.mp3"), "CON Band.mp3");
        let extension = "e".repeat(FILE_NAME_MAX - 5);
        let original = format!("COM1X.{extension}");
        let escaped = fat_file_name(&original);
        assert_eq!(escaped, format!("_COM.{extension}"));
        assert_eq!(escaped.len(), FILE_NAME_MAX);
    }

    #[test]
    fn long_fat_filenames_keep_their_audio_extension() {
        let original = format!("Relative Progress , Steve Nash , 120 Dance Moves {}.aiff", "extended ".repeat(20));
        let shortened = fat_file_name(&original);
        assert!(shortened.len() <= FILE_NAME_MAX);
        assert!(Path::new(&shortened)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("aiff")));
        assert_eq!(fat_file_name("Omega - The Hidden Beauty Of Dutch House '94-'98 - 04 Le Rève.aiff"),
            "Omega - The Hidden Beauty Of Dutch House '94-'98 - 04 Le Rève.aiff");
    }

    /// macOS lists a FAT32 or exFAT stick's names in NFD whatever form they
    /// were written in, and a FAT32 stick will not rename a file by that
    /// name: publishing from the listing failed at 99% with "No such file or
    /// directory" (#122, #161). The listing has to come back as the names
    /// the databases use. A temporary directory keeps the form a name is
    /// given in, so an NFD file here lists the way the stick does.
    #[test]
    fn staged_files_are_published_under_the_names_the_databases_use() {
        let stage = tempfile::tempdir().unwrap();
        let listed_nfd = stage.path().join("Contents/Bjo\u{308}rk/Album/Kesa\u{308}.mp3");
        std::fs::create_dir_all(listed_nfd.parent().unwrap()).unwrap();
        std::fs::write(&listed_nfd, b"audio").unwrap();
        let other = stage.path().join("Contents/Bjo\u{308}rk/Album/Ebano\u{301}.mp3");
        std::fs::write(&other, b"audio").unwrap();
        std::fs::create_dir_all(stage.path().join("PIONEER/rekordbox")).unwrap();
        std::fs::write(stage.path().join("PIONEER/rekordbox/export.pdb"), b"pdb").unwrap();

        // One named by the databases (in NFC, as `fat_safe` writes names),
        // one not named at all.
        let files = staged_files(stage.path(), &["/Contents/Bj\u{f6}rk/Album/Kes\u{e4}.mp3"]).unwrap();
        assert_eq!(files, vec![
            PathBuf::from("Contents/Bj\u{f6}rk/Album/Eban\u{f3}.mp3"),
            PathBuf::from("Contents/Bj\u{f6}rk/Album/Kes\u{e4}.mp3"),
            PathBuf::from("PIONEER/rekordbox/export.pdb"),
        ]);
    }

    #[test]
    fn interning_assigns_stable_ids_from_one() {
        let mut intern = Intern::default();
        assert_eq!(intern.id("ARTBAT"), 1);
        assert_eq!(intern.id("Meduza"), 2);
        assert_eq!(intern.id("ARTBAT"), 1, "repeat lookups must be stable");
        // An empty name has no row; zero means "none".
        assert_eq!(intern.id(""), 0);
        let names: Vec<&str> = intern.entries().map(|(_, n)| n).collect();
        assert_eq!(names, vec!["ARTBAT", "Meduza"]);
    }

    #[test]
    fn new_names_fill_the_ids_kept_names_left_free() {
        let mut intern = Intern::default();
        intern.keep("one", 1);
        intern.keep("three", 3);
        intern.keep("huge", u32::MAX);
        assert_eq!(intern.id("two"), 2);
        assert_eq!(intern.id("four"), 4);
        assert_eq!(intern.id("one"), 1);
    }
}

/// `write_one_library` reads the device's old database for its settings and its
/// cues. A failure there is a read; only the new database's own failures are
/// writes. Each test leaves the old database and the destination as they were.
#[cfg(test)]
mod one_library_read_path_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use rbl_onelibrary::build::Builder;

    /// An old device database holding one cue for track 7.
    fn old_device(dir: &Path) -> PathBuf {
        let path = dir.join("exportLibrary.db");
        Builder::create(&path).unwrap().finish("old stick", "2026-01-01", 0).unwrap();
        let conn = rbl_onelibrary::playlists::open_read_write(&path).unwrap();
        conn.execute_batch(
            "INSERT INTO cue (content_id, kind, inMpegFrameNumber) VALUES (7, 1, 4242)",
        ).unwrap();
        drop(conn);
        path
    }

    fn track() -> OneLibraryTrack {
        OneLibraryTrack { export_id: 7, title: "T".into(), ..Default::default() }
    }

    fn write(db_dir: &Path, tracks: &[OneLibraryTrack], existing: Option<&Path>) -> Result<()> {
        write_one_library(db_dir, tracks, &[], &[], &[], &[], &RetainedArtwork::default(), &[], None, 0, &snapshot::Snapshot::default(), existing)
    }

    fn assert_read(error: &ExportError) {
        assert!(matches!(error, ExportError::OneLibraryRead(_)), "{error:?}");
        let text = error.to_string();
        assert!(text.starts_with("could not read exportLibrary.db"), "{text}");
        assert!(!text.contains("write"), "a read must not be reported as a write: {text}");
    }

    #[test]
    fn corrupt_settings_are_a_read_failure_and_the_file_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("exportLibrary.db");
        std::fs::write(&path, vec![0x5a; 4096]).unwrap();
        let error = write(dir.path(), &[], None).unwrap_err();
        assert_read(&error);
        assert_eq!(std::fs::read(&path).unwrap(), vec![0x5a; 4096]);
    }

    #[test]
    fn missing_settings_tables_are_a_read_failure_and_the_file_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = old_device(dir.path());
        rbl_onelibrary::playlists::open_read_write(&path).unwrap().execute_batch("DROP TABLE category").unwrap();
        let before = std::fs::read(&path).unwrap();
        let error = write(dir.path(), &[], None).unwrap_err();
        assert_read(&error);
        assert!(error.to_string().contains("category"), "{error}");
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn an_absent_settings_file_starts_from_the_defaults() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), &[], None).unwrap();
        assert!(dir.path().join("exportLibrary.db").exists());
    }

    #[test]
    fn an_unreadable_old_database_is_a_cue_read_failure() {
        let old = tempfile::tempdir().unwrap();
        let existing = old.path().join("exportLibrary.db");
        std::fs::write(&existing, vec![0x5a; 4096]).unwrap();
        let dest = tempfile::tempdir().unwrap();
        let error = write(dest.path(), &[track()], Some(&existing)).unwrap_err();
        assert_read(&error);
        assert_eq!(std::fs::read(&existing).unwrap(), vec![0x5a; 4096]);
        assert!(!dest.path().join("exportLibrary.db").exists(), "nothing was published");
    }

    #[test]
    fn a_cue_row_that_cannot_be_decoded_is_a_read_failure() {
        let old = tempfile::tempdir().unwrap();
        let existing = old_device(old.path());
        rbl_onelibrary::playlists::open_read_write(&existing).unwrap()
            .execute_batch("UPDATE cue SET content_id = 'not a number'").unwrap();
        let before = std::fs::read(&existing).unwrap();
        let dest = tempfile::tempdir().unwrap();
        let error = write(dest.path(), &[track()], Some(&existing)).unwrap_err();
        assert_read(&error);
        assert_eq!(std::fs::read(&existing).unwrap(), before);
        assert!(!dest.path().join("exportLibrary.db").exists());
    }

    #[test]
    fn a_missing_cue_table_is_a_read_failure() {
        let old = tempfile::tempdir().unwrap();
        let existing = old_device(old.path());
        rbl_onelibrary::playlists::open_read_write(&existing).unwrap().execute_batch("DROP TABLE cue").unwrap();
        let dest = tempfile::tempdir().unwrap();
        let error = write(dest.path(), &[track()], Some(&existing)).unwrap_err();
        assert_read(&error);
        assert!(!dest.path().join("exportLibrary.db").exists());
    }

    #[test]
    fn a_row_the_new_database_refuses_is_still_a_write_failure() {
        let old = tempfile::tempdir().unwrap();
        let existing = old_device(old.path());
        // A column the new database has no place for: reading the row works,
        // inserting it does not.
        rbl_onelibrary::playlists::open_read_write(&existing).unwrap()
            .execute_batch("ALTER TABLE cue ADD COLUMN surplus integer").unwrap();
        let before = std::fs::read(&existing).unwrap();
        let dest = tempfile::tempdir().unwrap();
        let error = write(dest.path(), &[track()], Some(&existing)).unwrap_err();
        assert!(matches!(error, ExportError::OneLibrary(_)), "{error:?}");
        assert!(!matches!(error, ExportError::OneLibraryRead(_)));
        assert_eq!(std::fs::read(&existing).unwrap(), before);
        assert!(!dest.path().join("exportLibrary.db").exists());
    }

    #[test]
    fn a_valid_old_cue_keeps_its_raw_fields() {
        let old = tempfile::tempdir().unwrap();
        let existing = old_device(old.path());
        let before = std::fs::read(&existing).unwrap();
        let dest = tempfile::tempdir().unwrap();
        write(dest.path(), &[track()], Some(&existing)).unwrap();
        assert_eq!(std::fs::read(&existing).unwrap(), before);
        let db = rbl_onelibrary::ExportLibrary::open_read_only(&dest.path().join("exportLibrary.db")).unwrap();
        let raw: i64 = db.connection()
            .query_row("SELECT inMpegFrameNumber FROM cue WHERE content_id = 7", [], |r| r.get(0)).unwrap();
        assert_eq!(raw, 4242);
    }

    #[test]
    fn a_left_out_track_releases_its_source_unless_a_published_track_shares_it() {
        let dir = tempfile::tempdir().unwrap();
        let track = |id: u64, name: &str| {
            let path = dir.path().join(name);
            if !path.exists() { std::fs::write(&path, b"first").unwrap(); }
            SourceTrack { id, source_path: path, ..Default::default() }
        };
        let tracks = vec![track(1, "a.flac"), track(2, "b.flac"), track(3, "b.flac")];
        let started = incremental::inputs(&tracks).unwrap();
        std::fs::write(&tracks[1].source_path, b"changed after the stamp").unwrap();
        let check = |left_out: &[usize]| sources_unchanged(&tracks, &tracks, &left_out.iter().copied().collect(), &started).unwrap();
        assert!(!check(&[]), "a published track's source changed");
        assert!(!check(&[1]), "track 3 still publishes the shared source");
        assert!(check(&[1, 2]), "every track on the changed source is left out");
        std::fs::write(&tracks[0].source_path, b"changed too").unwrap();
        assert!(!check(&[1, 2]), "an unrelated published source changed");
    }
}
