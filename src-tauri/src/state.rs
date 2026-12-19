//! Application state: the loaded library and the open views.
//!
//! The library is loaded once and shared immutably. Views are `Vec<Row>` held
//! here rather than sent to the frontend, which is what keeps IPC payloads to a
//! window of rows regardless of collection size.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use parking_lot::RwLock;
use rbl_index::folder::FolderView;
use rbl_index::{
    BpmFilter, Library, RelatedCriterion, SortColumn, TrackFilter, TrackSource, View, ViewSpec,
};

use crate::dto::{cue_colour_css, RowCueDto, RowDto, TrackFilterDto, TrackSourceDto, ViewSpecDto};
use crate::error::{AppError, AppResult, ErrorKind};

/// Views are dropped oldest-first past this many, so a user clicking through
/// playlists cannot grow memory without bound.
const MAX_VIEWS: usize = 16;

pub struct AppState {
    pub(crate) edit_gate: parking_lot::ReentrantMutex<()>,
    pub(crate) edit_history: parking_lot::Mutex<EditHistory>,
    /// Told when a write outside the library history ended its Redo branch,
    /// so the window's Edit menu stops offering it. Set once by the app;
    /// tests run without one.
    history_changed: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>>,
    pub(crate) analysis_write: parking_lot::Mutex<()>,
    /// How many times an edit opened a fresh writer (#794).
    writer_opens: std::sync::atomic::AtomicU64,
    writer_key: parking_lot::Mutex<rbl_db::WriteKeyCache>,
    pub(crate) backup_progress: parking_lot::Mutex<crate::backups::BackupProgress>,
    pub(crate) backup_sizes: parking_lot::Mutex<crate::backup_sizes::SizeCache>,
    inner: RwLock<Inner>,
    /// Stable local home for recovery journals and the destination setting.
    backup_dir: std::path::PathBuf,
    backup_destination: RwLock<std::path::PathBuf>,
    /// A read-only handle to the database for point reads, opened on first
    /// use. Opening costs 50 ms on the reference library — the `SQLCipher`
    /// key derivation — and a point read under 1 ms, so the handle is kept
    /// rather than reopened per selection. A `Mutex`, not `RwLock`, because a
    /// `rusqlite::Connection` is `Send` and not `Sync`.
    reader: parking_lot::Mutex<Option<rbl_db::Library>>,
    /// Prevent a slow earlier scan from replacing a newer one.
    pub(crate) missing_scan_serial: std::sync::atomic::AtomicU64,
    /// The Missing File Manager's last scan. See [`crate::relocate::MissingScan`].
    pub(crate) missing_scan: parking_lot::Mutex<Option<crate::relocate::MissingScan>>,
    /// What a stick's own tracks have beside their audio: the analysis and
    /// artwork its library names, by the rows' `file:` ids. Filled as the
    /// Devices tree opens a stick's list, and kept when the list closes, so
    /// a track loaded onto a deck still finds its waveform after the tree
    /// moves on. See [`crate::device_library::DeviceAssets`].
    device_assets: RwLock<HashMap<String, crate::device_library::DeviceAssets>>,
    /// Analysis registered since the index was read: each track's
    /// share-relative `.DAT`, by id. The index is re-read once an analysis
    /// run is over, not per track, so until then this is how a deck finds the
    /// waveform, grid and phrases of a track analysed while it was loaded.
    fresh_analysis: parking_lot::Mutex<HashMap<String, String>>,
    /// The waveform of each track an analysis is still drawing, by id: what
    /// it has decoded so far, laid out over the whole track.
    drawing: parking_lot::Mutex<HashMap<String, Arc<rbl_analysis::waveform::Waveform>>>,
    /// The tracks the track list colours as played (#540).
    played: PlayedMarks,
    /// RBXport's View › HOT CUE color as the window last reported it, as
    /// rekordbox's `HotCueColorType` numbers it (1 CDJ to 4 COLORFUL); 0
    /// until then, when rekordbox's own setting stands in for it.
    hot_cue_colour: std::sync::atomic::AtomicU8,
}

/// What rekordbox 7.2.19 colours green in its track list, held for the life
/// of the app as its cached rows hold it (bits `0x08` and `0x10` that
/// `rekordboxDBController::updatePlayedStatus` @`0x1017f429c` sets)
/// [OBS static]. rekordbox's "Reset color when exiting" boxes are ticked by
/// default (`SettingIF::getCurrentPlayedOption` / `getCurrentLinkPlayedOption`
/// default `true`), so nothing is kept past quitting.
#[derive(Default)]
struct PlayedMarks {
    /// The tracks players added to history over LINK, mirrored from each
    /// link session so the colouring outlives LINK going off and on. What
    /// players are told was played is that session's own set, which starts
    /// empty at every LINK start.
    link: rbl_link::Played,
    /// The tracks the deck here recorded a play of: what PERFORMANCE mode
    /// marks when it adds a track to history
    /// (`DatabaseMediator::addTrackToPlayHistory` -> `updatePlayedStatus(id,
    /// true, false)` @`0x100c55e14`).
    deck: parking_lot::Mutex<std::collections::HashSet<String>>,
    retained: parking_lot::Mutex<Option<BTreeMap<String, Vec<u32>>>>,
}

const LINK_MARKS_FILE: &str = "link-played-marks.json";

fn played_library_key(path: &std::path::Path, file: Option<rbl_core::durable::FileIdentity>) -> Option<String> {
    let identity = serde_json::to_vec(&file?).ok()?;
    let mut key = blake3::Hasher::new();
    key.update(&identity);
    key.update(path.as_os_str().as_encoded_bytes());
    Some(key.finalize().to_hex().to_string())
}

/// One reversible library operation. Grid edits keep their own history because
/// they also rewrite analysis files; text fields keep `WebKit`'s native history.
#[derive(Clone)]
pub(crate) enum LibraryEdit {
    DeletePlaylist(rbl_db::write::PlaylistDeletion),
    RenamePlaylist(rbl_db::write::PlaylistRename),
    MovePlaylist(rbl_db::write::PlaylistMove),
    /// A folder drop's Replace existing (#426): the replaced list and the
    /// playlist made in its place, undone and redone as one step.
    ReplacePlaylist(rbl_db::write::ListReplacement),
    /// An XML or iTunes import's Replace existing (#501): the members of
    /// every playlist it replaced, undone and redone as one step. The tracks
    /// and lists the import added are not part of it.
    ReplacePlaylistContents(Vec<rbl_db::write::MembershipReplacement>),
    SortPlaylists(rbl_db::write::PlaylistSort),
    RemovePlaylistTracks(rbl_db::write::PlaylistTrackRemoval),
    /// One Add Tracks to Playlist (#499): every slice of one drop or menu
    /// choice, joined while they share `transaction`.
    AddPlaylistTracks {
        addition: rbl_db::write::PlaylistTrackAddition,
        transaction: Option<String>,
    },
    /// One reorder or Renumber Track Order of a playlist (#499).
    ReorderPlaylist(rbl_db::write::PlaylistReorder),
    Track(Vec<rbl_db::write::TrackEdit>),
    /// A key edit that also wrote the key into audio files, with "Write the
    /// value to the ID3 tag" on (#507): the library's steps, as `Track`, and
    /// each file written with the key its tag held. Undo and Redo put both
    /// back or neither. A key edit that wrote no file is a `Track` entry.
    KeyEdit {
        tracks: Vec<rbl_db::write::TrackEdit>,
        files: Vec<crate::key_tag::KeyTagWrite>,
    },
    /// An edit that also wrote the track's field into audio files, with
    /// "Write metadata edits to the audio file's tags" on (#1238): the
    /// library's steps, as `Track`, and each file written with the items its
    /// tag held and now holds. Undo and Redo put both back or neither. An
    /// edit that wrote no file is a `Track` entry.
    TagEdit {
        tracks: Vec<rbl_db::write::TrackEdit>,
        files: Vec<crate::tag_write::FileTagWrite>,
    },
    /// One My Tag set per track: the Info tab's toggles edit one track,
    /// a tick in the My Tag panel every selected track. `comments` are the
    /// comments Add "My Tag" to the "Comments" rewrote with it (#605), put
    /// back and written again with the tags. Turning that setting on or off
    /// is an entry with comments and no tags.
    TrackTags {
        tags: Vec<rbl_db::write::TrackTagEdit>,
        comments: Vec<rbl_db::write::TrackEdit>,
    },
    /// The categories, or one category's tags, put in a new order (#584).
    MyTagOrder(rbl_db::write::MyTagOrder),
    /// One My Tag dragged within its category or into another.
    MyTagMove(rbl_db::write::MyTagMove),
    /// One cue or loop command on one track (#504): an add, move, slot,
    /// colour, comment, Active Loop or delete, or a whole Convert Memory
    /// Cues to Hot Cues.
    Cues(rbl_db::write::CueRevision),
    /// A playlist, folder or intelligent playlist made (#500). Undo
    /// tombstones the same row unless something has been put in it since.
    CreatePlaylist(rbl_db::write::PlaylistCreation),
    /// An intelligent playlist's rule saved, or a playlist's or folder's
    /// artwork reference changed (#500).
    PlaylistEdit(rbl_db::write::PlaylistEdit),
    /// One Relocate, Relocate by location or Auto Relocate run (#502):
    /// every track's file link before and after, put back in one step.
    Relocate(rbl_db::write::TrackRelocation),
    /// One Remove from Tag List, Clear Tag List or Remove from History
    /// (#508): the rows taken off the list and its order before and after.
    ListRemoval(rbl_db::write::ListRemoval),
    /// Tracks left out of the collection with their playlist entries, put
    /// back in one step: a Missing File Manager removal. The files on disk
    /// are not part of it.
    DeleteTracks(rbl_db::write::TrackDeletion),
    /// One Merge in the Duplicated File Manager (#864, #1377): the
    /// representative put on the end of each playlist that held a removed
    /// copy and not it, and the removed copies left out of the collection
    /// with their entries, undone and redone together. The files on disk are
    /// not part of it.
    MergeDuplicates(rbl_db::write::TrackMerge),
}

impl LibraryEdit {
    pub(crate) fn is_empty(&self) -> bool {
        match self {
            Self::DeletePlaylist(edit) => edit.is_empty(),
            Self::RemovePlaylistTracks(edit) => edit.is_empty(),
            Self::ReplacePlaylistContents(edits) => edits.is_empty(),
            Self::AddPlaylistTracks { addition, .. } => addition.is_empty(),
            Self::ReorderPlaylist(edit) => edit.is_empty(),
            Self::Track(edits) | Self::KeyEdit { tracks: edits, .. } | Self::TagEdit { tracks: edits, .. } => {
                edits.is_empty() || edits.iter().all(rbl_db::write::TrackEdit::is_empty)
            }
            Self::TrackTags { tags, comments } => {
                tags.iter().all(rbl_db::write::TrackTagEdit::is_empty)
                    && comments.iter().all(rbl_db::write::TrackEdit::is_empty)
            }
            Self::MyTagOrder(edit) => edit.is_empty(),
            Self::MyTagMove(edit) => edit.is_empty(),
            Self::RenamePlaylist(_) | Self::MovePlaylist(_) | Self::ReplacePlaylist(_) | Self::CreatePlaylist(_) => false,
            Self::SortPlaylists(edit) => edit.is_empty(),
            Self::Cues(edit) => edit.is_empty(),
            Self::PlaylistEdit(edit) => edit.is_empty(),
            Self::Relocate(edit) => edit.is_empty(),
            Self::ListRemoval(edit) => edit.is_empty(),
            Self::DeleteTracks(edit) => edit.is_empty(),
            Self::MergeDuplicates(edit) => edit.is_empty(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct HistoryEntry {
    pub(crate) edit: LibraryEdit,
    pub(crate) label: &'static str,
}

/// Bounded session history for reversible library edits. The payloads retain
/// exact database values or row ids, rather than reconstructing state from the
/// interface when an action is undone.
#[derive(Default)]
pub(crate) struct EditHistory {
    pub(crate) undo: Vec<HistoryEntry>,
    pub(crate) redo: Vec<HistoryEntry>,
}

impl EditHistory {
    const LIMIT: usize = 50;

    pub(crate) fn record(&mut self, edit: LibraryEdit, label: &'static str) {
        self.undo.push(HistoryEntry { edit, label });
        if self.undo.len() > Self::LIMIT {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    /// Records one slice of an Add Tracks to Playlist (#499). A slice of the
    /// same add (the same `transaction`) that carries on from the entry on
    /// top of Undo joins it, so a drop of thousands, sent a hundred at a
    /// time, is still one Undo. Anything else is an entry of its own.
    pub(crate) fn record_addition(
        &mut self,
        addition: rbl_db::write::PlaylistTrackAddition,
        transaction: Option<String>,
        label: &'static str,
    ) {
        if addition.is_empty() {
            return;
        }
        if let (Some(id), Some(HistoryEntry { edit: LibraryEdit::AddPlaylistTracks { addition: open, transaction: Some(open_id) }, .. }))
            = (&transaction, self.undo.last_mut())
        {
            if open_id == id && open.absorb(&addition) {
                self.redo.clear();
                return;
            }
        }
        self.record(LibraryEdit::AddPlaylistTracks { addition, transaction }, label);
    }

    pub(crate) fn clear_redo(&mut self) {
        self.redo.clear();
    }

    /// Takes the next Undo (`undo`) or Redo entry off its stack and leaves
    /// every other entry where it is: what a refused, conflicting entry
    /// comes to (#506). Each remaining entry checks its own rows when it
    /// runs, so keeping them cannot overwrite anything either.
    pub(crate) fn drop_next(&mut self, undo: bool) -> Option<HistoryEntry> {
        if undo { self.undo.pop() } else { self.redo.pop() }
    }

    pub(crate) fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }
}

/// A library view, and whether it lists the Tag List: the one source a Tag
/// List edit makes stale.
struct OpenView {
    view: Arc<View>,
    tag_list: bool,
}

pub(crate) struct XmlExportSnapshot {
    pub(crate) library: Arc<Library>,
    master_db: std::path::PathBuf,
    file: Option<rbl_core::durable::FileIdentity>,
}

#[derive(Default)]
struct Inner {
    library: Option<Arc<Library>>,
    /// Where the library is, decided once when it is loaded. Every later open
    /// — the reader, the writer, a reload — goes through this rather than
    /// detecting again, which is also what lets a test point the whole shell
    /// at a fixture.
    location: Option<rbl_db::LibraryLocation>,
    /// Opaque confirmation owner; ordinary same-file index refreshes retain it.
    playlist_deletion_session: String,
    library_file: Option<rbl_core::durable::FileIdentity>,
    read_only: bool,
    db_version: Option<i64>,
    load_ms: u64,
    views: HashMap<u32, OpenView>,
    /// The Explorer's views, under the same ids and the same eviction.
    folders: HashMap<u32, Arc<FolderView>>,
    /// The Devices tree's views of a stick's own library, likewise.
    devices: HashMap<u32, Arc<rbl_index::device::DeviceView>>,
    /// Insertion order, for eviction.
    view_order: Vec<u32>,
    next_view_id: u32,
    /// Bumped when the library is reloaded; invalidates cached pages.
    generation: u32,
    /// The LINK session, while one is running.
    link: Option<crate::link::Session>,
    /// The passive network watcher, running from startup: who is on the
    /// network, so the shell can offer LINK when a player appears.
    watcher: Option<rbl_link::Watcher>,
    /// Why the last load failed, until one succeeds. Kept rather than only
    /// sent as an event: with no library at all the load fails in
    /// milliseconds, before the window has subscribed to anything.
    library_problem: Option<crate::dto::LibraryProblemDto>,
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

impl AppState {
    /// State for the installed library, with backups under the app's own
    /// data directory.
    pub fn new() -> Self {
        Self::with_backups(default_backup_dir())
    }

    /// State that stores manual backups under `backup_dir`. The location is
    /// not chosen here: it arrives with the library, in [`Self::set_library`].
    pub fn with_backups(backup_dir: impl Into<std::path::PathBuf>) -> Self {
        let backup_dir = backup_dir.into();
        let backup_destination = rbl_backup::default_destination(&backup_dir);
        Self {
            edit_gate: parking_lot::ReentrantMutex::new(()),
            edit_history: parking_lot::Mutex::new(EditHistory::default()),
            history_changed: std::sync::OnceLock::new(),
            analysis_write: parking_lot::Mutex::new(()),
            writer_opens: std::sync::atomic::AtomicU64::new(0),
            writer_key: parking_lot::Mutex::new(rbl_db::WriteKeyCache::default()),
            backup_progress: parking_lot::Mutex::new(crate::backups::BackupProgress::default()),
            backup_sizes: parking_lot::Mutex::new(crate::backup_sizes::SizeCache::default()),
            inner: RwLock::new(Inner { next_view_id: 1, generation: 1, ..Inner::default() }),
            backup_dir,
            backup_destination: RwLock::new(backup_destination),
            reader: parking_lot::Mutex::new(None),
            missing_scan_serial: std::sync::atomic::AtomicU64::new(0),
            missing_scan: parking_lot::Mutex::new(None),
            device_assets: RwLock::new(HashMap::new()),
            fresh_analysis: parking_lot::Mutex::new(HashMap::new()),
            drawing: parking_lot::Mutex::new(HashMap::new()),
            played: PlayedMarks::default(),
            hot_cue_colour: std::sync::atomic::AtomicU8::new(0),
        }
    }

    /// Records the window's HOT CUE color, by rekordbox's number for it.
    pub fn set_hot_cue_colour(&self, value: rbl_anlz::cues::HotCueColourType) {
        let number = match value {
            rbl_anlz::cues::HotCueColourType::Cdj => 1,
            rbl_anlz::cues::HotCueColourType::Cold1 => 2,
            rbl_anlz::cues::HotCueColourType::Cold2 => 3,
            rbl_anlz::cues::HotCueColourType::Colorful => 4,
        };
        self.hot_cue_colour.store(number, std::sync::atomic::Ordering::Relaxed);
    }

    /// The HOT CUE color an export draws uncoloured hot cues in: the
    /// window's, else rekordbox's own (an automatic sync can start before
    /// the window has said), else COLORFUL, rekordbox's default.
    pub fn hot_cue_colour(&self) -> rbl_anlz::cues::HotCueColourType {
        rbl_anlz::cues::HotCueColourType::from_setting(i64::from(self.hot_cue_colour.load(std::sync::atomic::Ordering::Relaxed)))
            .or_else(crate::browse_settings::rekordbox_hot_cue_colour)
            .unwrap_or_default()
    }

    /// The colouring marks a LINK session copies its played marks into.
    pub fn link_played(&self) -> rbl_link::Played {
        self.played.link.clone()
    }

    /// Marks a track the deck recorded a play of; whether it was new.
    pub fn mark_deck_played(&self, track: &str) -> bool {
        self.played.deck.lock().insert(track.to_owned())
    }

    /// The tracks to colour as played, by id. rekordbox draws a link mark
    /// only while LINK is on (`ListViewer::paintTextColumn` @`0x1003f1f48`
    /// reads it behind `ProDJLink`'s flag at `+0x38`, which the LINK-on path
    /// sets and the link-off paths clear in `UiProDJLink::handleSwitchEvent`)
    /// [OBS static]; the marks themselves stay.
    pub fn played_tracks(&self) -> Vec<String> {
        let link = if self.link_running() { self.played.link.ids() } else { Vec::new() };
        let mut ids: std::collections::BTreeSet<String> = self.played.deck.lock().iter().cloned().collect();
        ids.extend(link.into_iter().map(|id| id.to_string()));
        ids.into_iter().collect()
    }

    fn write_link_marks(&self, marks: &BTreeMap<String, Vec<u32>>) -> AppResult<()> {
        let path = self.backup_dir.join(LINK_MARKS_FILE);
        if marks.is_empty() && !path.try_exists().map_err(|error| AppError::internal(error.to_string()))? {
            return Ok(());
        }
        let bytes = serde_json::to_vec(marks).map_err(|error| AppError::internal(error.to_string()))?;
        if std::fs::read(&path).is_ok_and(|before| before == bytes) {
            return Ok(());
        }
        crate::durable::create_dir_all(&self.backup_dir)
            .and_then(|()| crate::durable::write(&path, &bytes))
            .map_err(|error| AppError::internal(format!("LINK played colors could not be saved: {error}")))
    }

    fn save_link_marks_for(&self, inner: &Inner, marks: &mut BTreeMap<String, Vec<u32>>) -> AppResult<()> {
        let Some(key) = inner.location.as_ref().and_then(|location| played_library_key(&location.master_db, inner.library_file)) else {
            return Ok(());
        };
        let mut current = self.played.link.ids();
        current.sort_unstable();
        if current.is_empty() {
            marks.remove(&key);
        } else {
            marks.insert(key, current);
        }
        self.write_link_marks(marks)
    }

    pub fn save_link_marks(&self) -> AppResult<()> {
        let inner = self.inner.read();
        let mut retained = self.played.retained.lock();
        if let Some(marks) = retained.as_mut() {
            self.save_link_marks_for(&inner, marks)?;
        }
        Ok(())
    }

    pub fn set_reset_link_colors_on_exit(&self, reset: bool) -> AppResult<()> {
        let inner = self.inner.read();
        let mut retained = self.played.retained.lock();
        if reset {
            self.write_link_marks(&BTreeMap::new())?;
            *retained = None;
        } else if retained.is_none() {
            let mut marks: BTreeMap<String, Vec<u32>> = match std::fs::read(self.backup_dir.join(LINK_MARKS_FILE)) {
                Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| AppError::internal(error.to_string()))?,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
                Err(error) => return Err(AppError::internal(error.to_string())),
            };
            if let Some(saved) = inner.location.as_ref()
                .and_then(|location| played_library_key(&location.master_db, inner.library_file))
                .and_then(|key| marks.get(&key))
            {
                for &id in saved {
                    self.played.link.mark(id);
                }
            }
            self.save_link_marks_for(&inner, &mut marks)?;
            *retained = Some(marks);
        }
        Ok(())
    }

    /// [OBS static] The LINK preference clears the browser's LINK marks.
    pub fn reset_link_played(&self) -> AppResult<()> {
        let inner = self.inner.read();
        let mut retained = self.played.retained.lock();
        let key = inner.location.as_ref().and_then(|location| played_library_key(&location.master_db, inner.library_file));
        if let Some((marks, key)) = retained.as_mut().zip(key) {
            if let Some(previous) = marks.remove(&key) {
                if let Err(error) = self.write_link_marks(marks) {
                    marks.insert(key, previous);
                    return Err(error);
                }
            }
        }
        self.played.link.replace_scope([]);
        Ok(())
    }

    /// Stable local recovery directory, independent of the backup destination.
    pub fn backup_dir(&self) -> &std::path::Path {
        &self.backup_dir
    }

    pub fn backup_destination(&self) -> std::path::PathBuf {
        self.backup_destination.read().clone()
    }

    /// Persist the destination before publishing it to the running app.
    /// Recovery journals stay local even when snapshots go to a removable drive.
    pub fn set_backup_destination(&self, directory: &std::path::Path) -> AppResult<String> {
        let _gate = self.edit_gate.lock();
        let progress = self.backup_progress.lock();
        if progress.running {
            return Err(AppError::internal("Wait for the current backup to finish before changing its folder."));
        }
        let directory = directory.canonicalize().map_err(|e| AppError::internal(format!("The backup folder could not be opened: {e}")))?;
        if let Ok(location) = self.location() {
            crate::backups::validate_destination(&directory, &location)?;
        }
        let check = || -> std::io::Result<()> {
            let probe = tempfile::Builder::new().prefix(".rbxport-folder-check-").tempfile_in(&directory)?;
            probe.as_file().sync_all()?;
            probe.close()?;
            crate::durable::sync_dir(&directory)
        };
        check().map_err(|e| AppError::internal(format!("The backup folder is not writable: {e}")))?;
        crate::durable::create_dir_all(&self.backup_dir).map_err(|e| AppError::internal(e.to_string()))?;
        let bytes = serde_json::to_vec(&directory).map_err(|e| AppError::internal(e.to_string()))?;
        crate::durable::write(&self.backup_dir.join(rbl_backup::DESTINATION_FILE), &bytes)
            .map_err(|e| AppError::internal(format!("The backup folder setting could not be saved: {e}")))?;
        self.backup_destination.write().clone_from(&directory);
        Ok(directory.to_string_lossy().into_owned())
    }

    /// Lets go of the read-only handle, for when the file underneath it is
    /// about to be replaced. The next read opens a fresh one.
    pub fn drop_reader(&self) {
        *self.reader.lock() = None;
    }

    /// Prevent point reads from reopening the file while a restore swaps it.
    pub fn with_closed_reader<T>(&self, work: impl FnOnce() -> AppResult<T>) -> AppResult<T> {
        self.writer_key.lock().clear();
        let mut reader = self.reader.lock();
        *reader = None;
        work()
    }

    /// Capture the rows' owner with the library, under the same state lock.
    pub(crate) fn playlist_tree_snapshot(&self) -> AppResult<(Arc<Library>, Option<String>)> {
        let inner = self.inner.read();
        let library = inner.library.clone().ok_or_else(|| {
            AppError::new(ErrorKind::NotFound, "The library has not finished loading yet.")
        })?;
        let context = inner.library_file.as_ref()
            .map(|_| inner.playlist_deletion_session.clone());
        Ok((library, context))
    }

    /// Stable only while the loaded master remains the same file/session.
    pub(crate) fn playlist_deletion_context(&self) -> AppResult<String> {
        let inner = self.inner.read();
        if inner.library.is_none() || inner.library_file.is_none() {
            return Err(AppError::internal("The library has not finished loading yet."));
        }
        Ok(inner.playlist_deletion_session.clone())
    }

    /// Rechecked inside the edit gate against the writer's actual destination.
    pub(crate) fn playlist_deletion_context_matches(&self, context: &str, master: &std::path::Path) -> bool {
        let file = std::fs::File::open(master).ok()
            .and_then(|file| rbl_core::durable::file_identity(&file).ok());
        let inner = self.inner.read();
        inner.playlist_deletion_session == context && file.is_some() && file == inner.library_file
            && inner.location.as_ref().is_some_and(|location| location.master_db == master)
    }

    /// Keep the index and its master owner together while XML work is queued.
    pub(crate) fn xml_export_snapshot(&self) -> AppResult<XmlExportSnapshot> {
        let inner = self.inner.read();
        let library = inner.library.clone().ok_or_else(|| {
            AppError::new(ErrorKind::NotFound, "The library has not finished loading yet.")
        })?;
        let location = inner.location.as_ref().ok_or_else(|| {
            AppError::new(ErrorKind::NotFound, "The library has not finished loading yet.")
        })?;
        Ok(XmlExportSnapshot {
            library,
            master_db: location.master_db.clone(),
            file: inner.library_file,
        })
    }

    /// Use the current committed keys of the exact master whose rows we captured.
    pub(crate) fn xml_export_keys(
        &self,
        snapshot: &XmlExportSnapshot,
    ) -> Result<HashMap<u64, String>, rbl_db::DbError> {
        // An index loaded without an identity can still be exported on its own.
        let Some(file) = snapshot.file else { return Ok(HashMap::new()) };
        let _gate = self.edit_gate.lock();
        let changed = || {
            rbl_db::DbError::Conflict(
                "The library database changed. Reload the library before exporting.".into(),
            )
        };
        let same_file = || rbl_core::durable::file_identity_at(&snapshot.master_db).ok() == Some(file);
        {
            let inner = self.inner.read();
            if inner.library_file != Some(file)
                || inner.location.as_ref().is_none_or(|location| location.master_db != snapshot.master_db)
            {
                return Err(changed());
            }
        }
        if !same_file() {
            return Err(changed());
        }
        self.read_db(|db| {
            if db.location().master_db != snapshot.master_db || db.opened_file() != Some(file) {
                return Err(changed());
            }
            let keys = rbl_index::xml_export::read_committed_keys(db)?;
            if !same_file() {
                return Err(changed());
            }
            Ok(keys)
        })
    }

    /// Where the loaded library is.
    pub fn location(&self) -> AppResult<rbl_db::LibraryLocation> {
        self.inner
            .read()
            .location
            .clone()
            .ok_or_else(|| AppError::new(ErrorKind::NotFound, "The library has not finished loading yet."))
    }

    /// A fresh read-only handle to the loaded library.
    ///
    /// Blocking — call from `spawn_blocking`, never from a command body.
    pub fn open_read_only(&self) -> Result<rbl_db::Library, rbl_db::DbError> {
        if crate::backups::pending(self.backup_dir()) {
            return Err(rbl_db::DbError::WriteRefused("A library restore is unfinished. Restart the app to recover it before reading.".into()));
        }
        let location = self
            .location()
            .map_err(|e| rbl_db::DbError::NotInstalled(e.message))?;
        rbl_db::Library::open(location, rbl_db::OpenMode::ReadOnly)
    }

    /// Opens the library for writing, runs one edit against it, and closes
    /// it. Refused while rekordbox is running.
    ///
    /// Opened per edit rather than held: holding it would keep the database
    /// open read-write for the life of the app, and rekordbox launching
    /// behind us must be able to take the file back. Database backups are
    /// made only by an explicit request, never automatically on edits.
    ///
    /// Blocking — call from `spawn_blocking`, never from a command body.
    pub fn write<T>(
        &self,
        edit: impl FnOnce(&mut rbl_db::write::Writer) -> Result<T, rbl_db::DbError>,
    ) -> Result<T, rbl_db::DbError> {
        self.write_then(edit, |_, result| Ok(result))
    }

    /// Keep the encrypted connection and edit gate through the refresh, so
    /// a small edit neither pays for another key derivation nor races a writer.
    ///
    /// A write here is outside the library history: if it changed any row,
    /// the history's Redo branch ends, as after any edit the history does
    /// not record ("a non-recorded edit after an undo starts a new branch").
    /// A Redo replayed over it would put back values it has since changed.
    /// That holds for every such writer at once (cue edits, analysis, grid
    /// saves, players over LINK, imports) rather than each having to
    /// remember (#506). Undo itself stays: each entry refuses to run over
    /// rows changed since ([`rbl_db::DbError::Conflict`]).
    pub fn write_then<T, U>(
        &self,
        edit: impl FnOnce(&mut rbl_db::write::Writer) -> Result<T, rbl_db::DbError>,
        refresh: impl FnOnce(&rbl_db::Library, T) -> Result<U, rbl_db::DbError>,
    ) -> Result<U, rbl_db::DbError> {
        self.write_inner(false, edit, refresh)
    }

    /// [`Self::write_then`] for the code that keeps the library history
    /// itself (recording an entry, Undo, Redo): the Redo branch is left for
    /// it to manage.
    pub(crate) fn write_history_then<T, U>(
        &self,
        edit: impl FnOnce(&mut rbl_db::write::Writer) -> Result<T, rbl_db::DbError>,
        refresh: impl FnOnce(&rbl_db::Library, T) -> Result<U, rbl_db::DbError>,
    ) -> Result<U, rbl_db::DbError> {
        self.write_inner(true, edit, refresh)
    }

    /// Who to tell when a write outside the history ended its Redo branch.
    /// The first call wins; the app makes it once, at start.
    pub fn on_history_changed(&self, listener: impl Fn() + Send + Sync + 'static) {
        let _ = self.history_changed.set(Box::new(listener));
    }

    /// How many times an edit has opened the library for writing.
    #[cfg(test)]
    pub(crate) fn writer_opens(&self) -> u64 {
        self.writer_opens.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn write_inner<T, U>(
        &self,
        owns_history: bool,
        edit: impl FnOnce(&mut rbl_db::write::Writer) -> Result<T, rbl_db::DbError>,
        refresh: impl FnOnce(&rbl_db::Library, T) -> Result<U, rbl_db::DbError>,
    ) -> Result<U, rbl_db::DbError> {
        let started = std::time::Instant::now();
        let _gate = self.edit_gate.lock();
        let location = self
            .location()
            .map_err(|e| rbl_db::DbError::NotInstalled(e.message))?;
        if crate::backups::pending(self.backup_dir()) {
            self.writer_key.lock().clear();
            return Err(rbl_db::DbError::WriteRefused("A library restore is unfinished. Restart the app to recover it before editing.".into()));
        }
        let expected_file = self.inner.read().library_file;
        if expected_file.is_some()
            && rbl_core::durable::file_identity_at(&location.master_db).ok() != expected_file
        {
            self.writer_key.lock().clear();
            return Err(rbl_db::DbError::WriteRefused(
                "The library database changed. Reload the library before editing.".into(),
            ));
        }
        // Grid/analysis edits hold this mutex while intentionally publishing
        // their own journal. Otherwise recover before another edit can change
        // the USN used to decide an interrupted operation's outcome.
        if let Some(_files) = self.analysis_write.try_lock() {
            crate::file_journal::recover(self.backup_dir(), &location)
                .map_err(|e| rbl_db::DbError::WriteRefused(e.to_string()))?;
        }
        let gate_ms = started.elapsed().as_millis();
        let mut writer = if expected_file.is_some() {
            rbl_db::write::Writer::open_cached(
                location, self.backup_dir.clone(), &mut self.writer_key.lock(), expected_file,
            )?
        } else {
            rbl_db::write::Writer::open(location, self.backup_dir.clone())?
        };
        self.writer_opens.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        writer.disable_automatic_backups();
        let open_ms = started.elapsed().as_millis();
        let result = edit(&mut writer);
        let edit_ms = started.elapsed().as_millis();
        // Counted before the refresh, which only reads. A failed edit that
        // changed rows before it stopped counts too: its rows may not all
        // have been put back.
        let wrote = writer.library().connection().total_changes() > 0;
        let result = result.and_then(|value| refresh(writer.library(), value));
        tracing::debug!(gate_ms, open_ms = open_ms - gate_ms,
            edit_ms = edit_ms - open_ms, refresh_ms = started.elapsed().as_millis() - edit_ms,
            "library write phases");
        if wrote && !owns_history {
            self.end_redo_branch();
        }
        result
    }

    /// Ends the Redo branch after a write the history does not record, and
    /// tells the window when there was one to end.
    fn end_redo_branch(&self) {
        let ended = {
            let mut history = self.edit_history.lock();
            let had = !history.redo.is_empty();
            history.clear_redo();
            had
        };
        if ended {
            if let Some(listener) = self.history_changed.get() {
                listener();
            }
        }
    }

    /// Runs one read against the database, opening the handle if needed.
    ///
    /// A read that fails drops the handle, so the next call opens a fresh one:
    /// the file can be replaced underneath us by a library restore, and a
    /// handle to the old inode would answer with stale rows forever.
    ///
    /// Blocking — call from `spawn_blocking`, never from a command body.
    pub fn read_db<T>(
        &self,
        f: impl FnOnce(&rbl_db::Library) -> Result<T, rbl_db::DbError>,
    ) -> Result<T, rbl_db::DbError> {
        let mut slot = self.reader.lock();
        if slot.is_none() {
            *slot = Some(self.open_read_only()?);
        }
        let Some(db) = slot.as_ref() else {
            return Err(rbl_db::DbError::Open("no reader".to_owned()));
        };
        let outcome = f(db);
        if outcome.is_err() {
            *slot = None;
        }
        outcome
    }

    /// Analysis preflight can reuse the read-only connection. Check the
    /// current file around the query so an old handle cannot supply its lock bit.
    pub(crate) fn analysis_locked_before_decode(&self, track: &str) -> Result<bool, rbl_db::DbError> {
        let _edit = self.edit_gate.lock();
        if crate::backups::pending(self.backup_dir()) {
            return Err(rbl_db::DbError::WriteRefused(
                "A library restore is unfinished. Restart the app to recover it before reading.".into(),
            ));
        }
        let location = self.location().map_err(|e| rbl_db::DbError::NotInstalled(e.message))?;
        let Some(expected) = self.inner.read().library_file else {
            let db = self.open_read_only()?;
            return crate::grid::locked_in(&db, track);
        };
        let replaced = || rbl_db::DbError::WriteRefused(
            "The library database changed. Reload the library before analysing.".into(),
        );
        let current_file = || rbl_core::durable::file_identity_at(&location.master_db).ok();
        if current_file() != Some(expected) {
            return Err(replaced());
        }
        self.read_db(|db| {
            if db.location().master_db != location.master_db || db.opened_file() != Some(expected) {
                return Err(replaced());
            }
            let locked = crate::grid::locked_in(db, track)?;
            if current_file() != Some(expected) {
                return Err(replaced());
            }
            Ok(locked)
        })
    }

    pub fn set_library_from_db(
        &self, library: Library, read_only: bool, load_ms: u64, db: &rbl_db::Library,
    ) -> AppResult<()> {
        self.publish_library(
            library, read_only, db.schema().db_version, load_ms, db.location().clone(), db.opened_file(),
        )
    }

    #[cfg(test)]
    pub fn set_library(
        &self, library: Library, read_only: bool, db_version: Option<i64>, load_ms: u64,
        location: rbl_db::LibraryLocation,
    ) {
        let file = rbl_core::durable::file_identity_at(&location.master_db).ok();
        assert!(self.publish_library(library, read_only, db_version, load_ms, location, file).is_ok());
    }

    fn publish_library(
        &self, library: Library, read_only: bool, db_version: Option<i64>, load_ms: u64,
        location: rbl_db::LibraryLocation, file_identity: Option<rbl_core::durable::FileIdentity>,
    ) -> AppResult<()> {
        let _gate = self.edit_gate.lock();
        if file_identity.is_some()
            && rbl_core::durable::file_identity_at(&location.master_db).ok() != file_identity
        {
            return Err(AppError::internal("The library database changed while loading. Reload the library before editing."));
        }
        // The reader is a handle to wherever the previous library was. Dropped
        // before `inner` is taken: `read_db` holds the reader while it opens,
        // and opening reads `inner`, so taking them the other way round here
        // would be a deadlock waiting for a reload during a point read.
        *self.reader.lock() = None;
        // Keep the overlay and its owner change atomic. Snapshot-bound
        // readers take these locks in the same order, without file IO.
        // A replacement at the same pathname must not inherit an old prompt.
        // A valid replacement simply requires confirmation again.
        self.writer_key.lock().retain_for(&location, file_identity);
        let mut fresh = self.fresh_analysis.lock();
        let mut inner = self.inner.write();
        let same_master = inner.location.as_ref().is_some_and(|old| old.master_db == location.master_db);
        let owner_changed = !same_master || file_identity.is_none() || inner.library_file != file_identity;
        if owner_changed {
            inner.playlist_deletion_session = uuid::Uuid::new_v4().to_string();
            let mut retained = self.played.retained.lock();
            if let Some(marks) = retained.as_mut() {
                if let Err(error) = self.save_link_marks_for(&inner, marks) {
                    tracing::warn!(%error, "could not retain LINK played colors on library change");
                }
            }
            let saved = retained.as_ref().and_then(|marks| {
                played_library_key(&location.master_db, file_identity).and_then(|key| marks.get(&key))
            });
            self.played.link.replace_scope(saved.into_iter().flatten().copied());
            self.played.deck.lock().clear();
        }
        inner.library_file = file_identity;
        // A same-master analysis that landed after this index read stays;
        // another master can reuse the ID but never its pending association.
        fresh.retain(|track, _| same_master
            && library.row_of(track).is_some_and(|row| library.analysis_path.get(row as usize).is_empty()));
        drop(fresh);
        if let Some(session) = inner.link.as_ref().filter(|_| {
            inner.library.as_ref().is_none_or(|old| old.folder_path != library.folder_path)
        }) {
            // The catalog cannot see the new library until this lock is
            // released, by which point its file paths must be available.
            session.refresh_file_exports(&library);
        }
        inner.library = Some(Arc::new(library));
        inner.library_problem = None;
        inner.location = Some(location);
        inner.read_only = read_only;
        inner.db_version = db_version;
        inner.load_ms = load_ms;
        inner.views.clear();
        inner.folders.clear();
        inner.view_order.clear();
        inner.generation = inner.generation.wrapping_add(1).max(1);
        // A reload follows every write, including a new analysis: the
        // players must not be served what was parsed before it.
        if let Some(session) = inner.link.as_ref() {
            session.analysis_changed();
        }
        Ok(())
    }

    /// A track's share-relative analysis `.DAT`, empty when it has none: the
    /// index's, or one registered since the index was read.
    pub(crate) fn analysis_path_of(&self, library: &Library, row: usize, track: &str) -> String {
        let indexed = library.analysis_path.get(row);
        if !indexed.is_empty() {
            return indexed.to_owned();
        }
        self.registered_analysis(track).unwrap_or_default()
    }

    fn link_analysis_path<'a>(
        library: &'a Library, row: usize, fresh: &'a HashMap<String, String>,
    ) -> Option<&'a str> {
        let indexed = library.analysis_path.get(row);
        if indexed.is_empty() {
            fresh.get(&library.ids.get(row)?.to_string()).map(String::as_str)
                .filter(|path| !path.is_empty())
        } else {
            Some(indexed)
        }
    }

    /// Capture a LINK preview's index owner, row and path together. A
    /// metadata refresh can replace the index without changing analysis.
    pub(crate) fn link_preview_target(
        &self, track: u32,
    ) -> Option<(Arc<Library>, rbl_index::Row, std::path::PathBuf)> {
        let (library, row, relative, share) = {
            let fresh = self.fresh_analysis.lock();
            let inner = self.inner.read();
            let library = inner.library.as_ref()?;
            let row = library.row_of_id(u64::from(track))?;
            let relative = Self::link_analysis_path(library, row as usize, &fresh)?.to_owned();
            (Arc::clone(library), row, relative, inner.location.as_ref()?.share_root.clone())
        };
        Some((library, row, rbl_anlz::resolve(&share, &relative).ok()?))
    }

    /// Bind a LINK request's owner, association and root before releasing
    /// state locks. A retired snapshot must not read another library's files.
    pub(crate) fn analysis_file_for_snapshot(&self, library: &Arc<Library>, row: usize) -> Option<std::path::PathBuf> {
        let (relative, share) = {
            let fresh = self.fresh_analysis.lock();
            let inner = self.inner.read();
            if !inner.library.as_ref().is_some_and(|current| Arc::ptr_eq(current, library)) {
                return None;
            }
            let relative = Self::link_analysis_path(library, row, &fresh)?.to_owned();
            (relative, inner.location.as_ref()?.share_root.clone())
        };
        // Pure path resolution; the caller reads it without either lock.
        rbl_anlz::resolve(&share, &relative).ok()
    }

    /// A track's analysis `.DAT` when it was registered after the index was
    /// read, which the index does not show yet.
    pub(crate) fn registered_analysis(&self, track: &str) -> Option<String> {
        self.fresh_analysis.lock().get(track).cloned()
    }

    /// Notes that `track`'s row now names the analysis at `relative`.
    pub(crate) fn note_analysis(&self, track: &str, relative: &str, file: &std::path::Path) {
        self.fresh_analysis.lock().insert(track.to_owned(), relative.to_owned());
        // Release the overlay lock before taking inner and the cache lock,
        // matching reload invalidation and keeping all file IO outside them.
        if let Some(session) = self.inner.read().link.as_ref() {
            if let Ok(id) = track.parse::<u64>() { session.analysis_changed_for(id, file); }
            else { session.analysis_changed(); }
        }
    }

    /// The waveform an analysis is drawing for `track`, while it is.
    pub(crate) fn drawing(&self, track: &str) -> Option<Arc<rbl_analysis::waveform::Waveform>> {
        self.drawing.lock().get(track).cloned()
    }

    /// Replaces what `track`'s drawing shows, or ends it with `None`.
    pub(crate) fn set_drawing(&self, track: &str, waveform: Option<Arc<rbl_analysis::waveform::Waveform>>) {
        let mut drawing = self.drawing.lock();
        match waveform {
            Some(waveform) => { drawing.insert(track.to_owned(), waveform); }
            None => { drawing.remove(track); }
        }
    }

    /// Why the library is not loaded, when a load has failed.
    pub fn library_problem(&self) -> Option<crate::dto::LibraryProblemDto> {
        self.inner.read().library_problem.clone()
    }

    pub(crate) fn set_library_problem(&self, problem: Option<crate::dto::LibraryProblemDto>) {
        self.inner.write().library_problem = problem;
    }

    /// Drops every open view and bumps the generation.
    ///
    /// Used after a playlist edit: the track columns are untouched, but a view
    /// over a playlist whose membership changed is stale, and so are the pages
    /// the frontend has cached against the old generation.
    pub fn invalidate_views(&self) -> u32 {
        let mut inner = self.inner.write();
        inner.views.clear();
        inner.folders.clear();
        inner.view_order.clear();
        inner.generation = inner.generation.wrapping_add(1).max(1);
        inner.generation
    }

    /// Drops the views over the Tag List and keeps every other. No row or
    /// column of any other view shows Tag List membership, so they stay open
    /// under the same generation and the frontend keeps the pages it has: a
    /// player tagging a track does not reload the playlist on screen.
    pub fn invalidate_tag_list_views(&self) -> u32 {
        let mut inner = self.inner.write();
        let Inner { views, folders, view_order, generation, .. } = &mut *inner;
        views.retain(|_, open| !open.tag_list);
        view_order.retain(|id| views.contains_key(id) || folders.contains_key(id));
        *generation
    }

    /// Publish metadata without changing row identities or analysis files.
    /// Call under the edit gate, using the connection that committed the edit.
    pub fn refresh_metadata(&self, db: &rbl_db::Library, ids: &[String], histories: bool) -> Result<u32, rbl_db::DbError> {
        let mut inner = self.inner.write();
        let current = inner.library.as_ref().ok_or_else(|| rbl_db::DbError::Open("No library loaded".into()))?;
        // Build privately so a failed read never publishes a partial update.
        let mut next = (**current).clone();
        rbl_index::reload_metadata(db, &mut next, ids)?;
        if histories { next.set_histories(rbl_index::reload_histories(db, &next)?); }
        inner.library = Some(Arc::new(next));
        inner.views.clear();
        inner.folders.clear();
        inner.view_order.clear();
        inner.generation = inner.generation.wrapping_add(1).max(1);
        Ok(inner.generation)
    }

    /// Starts or replaces the LINK session. Returns the previous one, if
    /// any, so the caller can drop it — which unbinds its ports and joins
    /// its threads — outside the lock.
    pub fn set_link(&self, session: Option<crate::link::Session>) -> Option<crate::link::Session> {
        let mut inner = self.inner.write();
        // Starting the servers can race a library reload before attachment.
        if let (Some(session), Some(library)) = (&session, &inner.library) {
            session.refresh_file_exports(library);
        }
        std::mem::replace(&mut inner.link, session)
    }

    pub fn link_running(&self) -> bool {
        self.inner.read().link.is_some()
    }

    /// Installs the network watcher, replacing any previous one.
    pub fn set_watcher(&self, watcher: Option<rbl_link::Watcher>) -> Option<rbl_link::Watcher> {
        std::mem::replace(&mut self.inner.write().watcher, watcher)
    }

    /// Whether the watcher is running.
    pub fn watching(&self) -> bool {
        self.inner.read().watcher.is_some()
    }

    /// The peers the watcher has heard.
    pub fn link_peers(&self) -> Vec<rbl_link::Player> {
        self.inner.read().watcher.as_ref().map(rbl_link::Watcher::peers).unwrap_or_default()
    }

    /// The LINK session as the window shows it, or `None` when LINK is off.
    pub fn link_status(&self) -> Option<crate::link::LinkStatusDto> {
        // One read lock at a time: a second, nested read would wait behind a
        // writer queued between them and never get it.
        let library = self.library().ok();
        self.inner.read().link.as_ref().map(|session| session.status(library.as_deref()))
    }

    /// Tells a CDJ on the link to load a track from our library.
    pub fn link_load_track(&self, player_number: u8, track_id: u32) -> Result<(), String> {
        match self.inner.read().link.as_ref() {
            Some(session) => session.load_track(player_number, track_id),
            None => Err("LINK is off, so no player can be told to load a track.".to_owned()),
        }
    }

    /// Becomes or resigns the network's tempo master.
    pub fn link_set_master(&self, on: bool) {
        if let Some(session) = self.inner.read().link.as_ref() {
            session.set_master(on);
        }
    }

    /// Nudges the master tempo by `delta_bpm`.
    pub fn link_nudge_master(&self, delta_bpm: f64) {
        if let Some(session) = self.inner.read().link.as_ref() {
            session.nudge_master(delta_bpm);
        }
    }

    /// Takes the current master player's tempo; `false` when none is master
    /// or LINK is off.
    pub fn link_take_master_tempo(&self) -> bool {
        self.inner.read().link.as_ref().is_some_and(crate::link::Session::take_master_tempo)
    }


    pub fn library(&self) -> AppResult<Arc<Library>> {
        self.inner
            .read()
            .library
            .clone()
            .ok_or_else(|| AppError::new(ErrorKind::NotFound, "The library has not finished loading yet."))
    }

    /// Where analysis files live for the loaded library, or nowhere useful
    /// before it has loaded.
    pub fn share_root(&self) -> std::path::PathBuf {
        self.inner.read().location.as_ref().map(|l| l.share_root.clone()).unwrap_or_default()
    }

    pub fn summary(&self) -> (bool, Option<i64>, u64, u32) {
        let inner = self.inner.read();
        (inner.read_only, inner.db_version, inner.load_ms, inner.generation)
    }

    /// Opens a view and returns `(view_id, len, generation)`.
    pub fn open_view(&self, spec: &ViewSpec) -> AppResult<(u32, u32, u32)> {
        let (id, len, generation, _) = self.open_view_scoped(spec, rbl_index::SearchField::All)?;
        Ok((id, len, generation))
    }

    /// Opens a view and returns `(view_id, len, generation, totals)`. The
    /// totals are read before the view is registered, so a burst of other
    /// opens that evicts it cannot turn this open into an error.
    pub fn open_view_scoped(
        &self,
        spec: &ViewSpec,
        field: rbl_index::SearchField,
    ) -> AppResult<(u32, u32, u32, Option<rbl_index::ListTotals>)> {
        let library = self.library()?;
        let view = library.open_view_scoped(spec, field);
        let len = u32::try_from(view.len()).unwrap_or(u32::MAX);
        let totals = view.totals();

        let mut inner = self.inner.write();
        let tag_list = matches!(spec.source, TrackSource::TagList);
        let id = inner.register(Registered::Library(OpenView { view: Arc::new(view), tag_list }));
        let generation = inner.generation;
        Ok((id, len, generation, totals))
    }

    /// Opens the Explorer's view of one folder; the same handle shape.
    pub fn open_folder_view(&self, view: FolderView) -> (u32, u32, u32) {
        let len = u32::try_from(view.len()).unwrap_or(u32::MAX);
        let mut inner = self.inner.write();
        let id = inner.register(Registered::Folder(Arc::new(view)));
        (id, len, inner.generation)
    }

    /// Opens a view of a library on a stick; the same handle shape.
    pub fn open_device_view(&self, view: rbl_index::device::DeviceView) -> (u32, u32, u32) {
        let len = u32::try_from(view.len()).unwrap_or(u32::MAX);
        let mut inner = self.inner.write();
        let id = inner.register(Registered::Device(Arc::new(view)));
        (id, len, inner.generation)
    }

    /// Records the analysis and artwork of the tracks on the stick at
    /// `mount`, by row id. Everything an earlier read of that mount said is
    /// dropped first, so a different stick later mounted at the same place
    /// is never answered with the previous stick's files.
    pub(crate) fn remember_device_assets(&self, mount: &std::path::Path, assets: impl IntoIterator<Item = (String, crate::device_library::DeviceAssets)>) {
        let mut known = self.device_assets.write();
        known.retain(|_, a| a.mount != mount);
        known.extend(assets);
    }

    /// Drops what was recorded for the stick at `mount`, as when it is ejected.
    pub(crate) fn forget_device_assets(&self, mount: &std::path::Path) {
        self.device_assets.write().retain(|_, a| a.mount != mount);
    }

    /// The analysis and artwork a stick's library names for one of its rows,
    /// or `None` for an id that is not a stick's track.
    pub(crate) fn device_assets(&self, row_id: &str) -> Option<crate::device_library::DeviceAssets> {
        self.device_assets.read().get(row_id).cloned()
    }

    /// The device view behind an id, or `None` for any other kind of id.
    pub fn device_view(&self, view_id: u32) -> Option<Arc<rbl_index::device::DeviceView>> {
        self.inner.read().devices.get(&view_id).cloned()
    }

    /// The folder view behind an id, or `None` when the id is a library view
    /// or nothing at all.
    pub fn folder_view(&self, view_id: u32) -> Option<Arc<FolderView>> {
        self.inner.read().folders.get(&view_id).cloned()
    }

    pub fn view(&self, view_id: u32) -> AppResult<Arc<View>> {
        self.inner.read().views.get(&view_id).map(|open| Arc::clone(&open.view)).ok_or_else(|| {
            AppError::new(ErrorKind::NotFound, "That list is no longer open. Reselect it to continue.")
                .with_detail(format!("view {view_id} was evicted or never existed"))
        })
    }
}

/// Where manual backups of the installed library go, and the recovery
/// state RBXport Restore shares.
fn default_backup_dir() -> std::path::PathBuf {
    rbl_backup::state_dir()
}

/// A view of either kind, on its way into the table.
enum Registered {
    Library(OpenView),
    Folder(Arc<FolderView>),
    Device(Arc<rbl_index::device::DeviceView>),
}

impl Inner {
    /// Hands out the next id and evicts the oldest view past the cap, whichever
    /// kind it is.
    fn register(&mut self, view: Registered) -> u32 {
        let id = self.next_view_id;
        self.next_view_id = self.next_view_id.wrapping_add(1).max(1);
        match view {
            Registered::Library(view) => {
                self.views.insert(id, view);
            }
            Registered::Folder(view) => {
                self.folders.insert(id, view);
            }
            Registered::Device(view) => {
                self.devices.insert(id, view);
            }
        }
        self.view_order.push(id);
        while self.view_order.len() > MAX_VIEWS {
            let oldest = self.view_order.remove(0);
            self.views.remove(&oldest);
            self.folders.remove(&oldest);
            self.devices.remove(&oldest);
        }
        id
    }
}

/// Translates a wire sort name. Unknown names fall back to track order rather
/// than failing the whole request.
pub fn sort_from_wire(name: &str) -> SortColumn {
    match name {
        "title" => SortColumn::Title,
        "artist" => SortColumn::Artist,
        "album" => SortColumn::Album,
        "genre" => SortColumn::Genre,
        "label" => SortColumn::Label,
        "comment" => SortColumn::Comment,
        "key" => SortColumn::Key,
        "keyCamelot" => SortColumn::KeyCamelot,
        "bpm" => SortColumn::Bpm,
        "duration" => SortColumn::Duration,
        "rating" => SortColumn::Rating,
        "djPlayCount" => SortColumn::PlayCount,
        "dateAdded" => SortColumn::DateAdded,
        "releaseDate" => SortColumn::ReleaseDate,
        "size" => SortColumn::Size,
        "year" => SortColumn::Year,
        "sampleRate" => SortColumn::SampleRate,
        "bitrate" => SortColumn::Bitrate,
        "color" => SortColumn::Color,
        "fileName" => SortColumn::FileName,
        "location" => SortColumn::Location,
        "composer" => SortColumn::Composer,
        "albumArtist" => SortColumn::AlbumArtist,
        "remixer" => SortColumn::Remixer,
        "originalArtist" => SortColumn::OriginalArtist,
        "mixName" => SortColumn::MixName,
        "discNo" => SortColumn::DiscNo,
        "trackNumber" => SortColumn::TrackNumber,
        "fileType" => SortColumn::FileType,
        "bitDepth" => SortColumn::BitDepth,
        "lyricist" => SortColumn::Lyricist,
        "dateCreated" => SortColumn::DateCreated,
        "publishTrackInfo" => SortColumn::PublishTrackInfo,
        "message" => SortColumn::Message,
        "fileCreated" => SortColumn::FileCreated,
        _ => SortColumn::TrackNo,
    }
}

pub fn spec_from_wire(library: &Library, dto: &ViewSpecDto) -> ViewSpec {
    // An id that names nothing falls back to the collection rather than
    // erroring: a tree node can outlive what it points at, and a window of the
    // whole library is a better answer to that than a red bar.
    let source = match &dto.source {
        // A folder never reaches the index: `open_view` opens one through
        // `explorer::open_folder` before translating. The collection is what
        // the sort and query here would apply to if it ever did.
        TrackSourceDto::Collection | TrackSourceDto::Folder { .. } | TrackSourceDto::Device { .. } => TrackSource::Collection,
        TrackSourceDto::History { id } => id
            .parse::<u64>()
            .ok()
            .and_then(|numeric| library.histories().index_of(numeric))
            .map_or(TrackSource::Collection, TrackSource::History),
        // An intelligent playlist arrives under the same wire kind as an
        // ordinary one — the tree node is the only thing that knows which it
        // is, and the index does too, so the shell decides here.
        TrackSourceDto::Playlist { id } => id
            .parse::<u64>()
            .ok()
            .and_then(|numeric| {
                let playlists = library.playlists();
                let index = playlists.index_of(numeric)?;
                Some(if playlists.is_smart(index) {
                    TrackSource::SmartPlaylist(index)
                } else {
                    TrackSource::Playlist(index)
                })
            })
            .unwrap_or(TrackSource::Collection),
        TrackSourceDto::PlaylistFolder { id } => id
            .parse::<u64>()
            .ok()
            .and_then(|numeric| {
                let playlists = library.playlists();
                let index = playlists.index_of(numeric)?;
                playlists.is_folder(index).then_some(TrackSource::PlaylistFolder(index))
            })
            .unwrap_or(TrackSource::Collection),
        TrackSourceDto::TagList => TrackSource::TagList,
        TrackSourceDto::Related { track, criterion } => TrackSource::Related {
            // No such track, or none: past the end, which relates to nothing.
            track: library.row_of(track).unwrap_or(u32::MAX),
            criterion: match criterion.as_str() {
                "genreRecent" => RelatedCriterion::SameGenreRecent,
                "artist" => RelatedCriterion::SameArtist,
                "suggestion" => RelatedCriterion::Suggestion,
                _ => RelatedCriterion::BpmAndKey,
            },
        },
    };
    ViewSpec {
        source,
        sort: sort_from_wire(&dto.sort),
        descending: dto.descending,
        query: dto.query.clone(),
        filter: filter_from_wire(library, &dto.filter),
    }
}

/// Translates the filter bar's picks, resolving names to ids.
///
/// A key name the library does not hold resolves to no id, so a ticked key
/// column with only unknown names matches nothing — which is what the list
/// would show for it. Colours travel as ids, so a renamed colour stays
/// picked; one outside the eight is dropped the same way.
/// A My Tag column's names resolve within its category to the ids tracks carry.
pub fn filter_from_wire(library: &Library, dto: &TrackFilterDto) -> TrackFilter {
    TrackFilter {
        bpm: dto.bpm.as_ref().map(|b| BpmFilter {
            values: b.values.clone(),
            tolerance_pct: b.tolerance_pct.min(6),
            master_bpm_x100: b.master_bpm_x100.filter(|&bpm| bpm > 0),
        }),
        keys: dto.keys.as_ref().map(|names| library.key_ids_named(names)),
        ratings: dto.ratings.clone(),
        colors: dto
            .colors
            .as_ref()
            .map(|ids| ids.iter().copied().filter(|id| (1..=8).contains(id)).collect()),
        tags: dto
            .tags
            .iter()
            // A column with nothing picked constrains nothing.
            .filter(|t| !t.tags.is_empty())
            .map(|t| rbl_index::TagFilter {
                picks: library.tag_picks_named(t.category, &t.tags),
                any: t.any,
            })
            .collect(),
    }
}

/// A row's hot cues in slot order, A to P, which is the order the badges are
/// painted in so a later slot covers an earlier one where two share a
/// position.
///
/// `[OBS]` from `player-1p-hotcue@1x.png`: "Love To Give" carries D at
/// 162486 ms (index 21, green) and H at 162485 ms (index 33, yellow), and the
/// capture shows yellow there. Position order would have painted D last and
/// shown green; both cues were created 2025-10-15, a year before the capture,
/// so D was not added afterwards. The index keeps cues in position order, so
/// this is a sort of at most sixteen.
fn hot_cues_in_slot_order(library: &Library, row: rbl_index::Row) -> Vec<RowCueDto> {
    let mut hot: Vec<(u8, RowCueDto)> = library
        .cues_of(row)
        .iter()
        .filter_map(|cue| {
            let letter = cue.hot_letter()?;
            Some((cue.kind, RowCueDto(letter, cue.position_ms, cue_colour_css(cue.colour), cue.out_ms > cue.position_ms)))
        })
        .collect();
    hot.sort_by_key(|(kind, _)| *kind);
    hot.into_iter().map(|(_, dto)| dto).collect()
}

/// A row's memory cue colours for its preview, in `memory_cues` order: each
/// `djmdCue.Color`, 255 for none, and nothing at all when none has one.
///
/// [OBS] static, rekordbox 7.2.19: `BrowseHelper::getCueImageForPreview`
/// @`0x101fc96c4` draws a memory cue on a row's preview with the image for
/// its `Color` (`skins/p2254_mempink.png` … `p2261_mempurple.png`), and the
/// red one for none; seen on chris-win11 (issue #533).
fn memory_cue_colours(library: &Library, row: rbl_index::Row) -> Vec<u8> {
    let cues = library.cues_of(row);
    let memory = cues.iter().filter(|cue| cue.is_memory());
    if memory.clone().all(|cue| cue.memory_colour.is_none()) {
        return Vec::new();
    }
    memory.map(|cue| cue.memory_colour.unwrap_or(u8::MAX)).collect()
}

/// Builds the wire rows for a window. `position` is the row's 1-based place in
/// the view, which is what the `#` column shows.
pub fn rows_to_dto(library: &Library, rows: &[rbl_index::Row], first_position: usize) -> Vec<RowDto> {
    rows.iter()
        .enumerate()
        .map(|(offset, &row)| {
            let index = row as usize;
            RowDto {
                id: library.ids.get(index).copied().unwrap_or(0).to_string(),
                track_no: u32::try_from(first_position + offset + 1).unwrap_or(u32::MAX),
                title: library.title.get(index).to_owned(),
                artist: library.artist_name(row).to_owned(),
                album: library.album_name(row).to_owned(),
                genre: library.genre_name(row).to_owned(),
                label: library.label_name(row).to_owned(),
                comment: library.comment.get(index).to_owned(),
                bpm_x100: library.bpm_x100.get(index).copied().unwrap_or(0),
                key: library.key_name(row).to_owned(),
                duration_sec: library.length_sec.get(index).copied().unwrap_or(0),
                rating: library.rating.get(index).copied().unwrap_or(0),
                analysed: library.analysed_mark(index),
                analysis_locked: library.analysis_locked(index),
                date_added: library.date_added.get(index).to_owned(),
                release_date: library.release_date.get(index).to_owned(),
                date_labels: std::collections::BTreeMap::new(),
                hot_cues: hot_cues_in_slot_order(library, row),
                memory_cues: library.cues_of(row).iter().filter(|cue| cue.is_memory()).map(|cue| cue.position_ms).collect(),
                memory_cue_colours: memory_cue_colours(library, row),
                // Stable per track so the placeholder tint does not flicker on scroll.
                has_artwork: !library.artwork_path.get(index).is_empty(),
                artwork_hue: u16::try_from(
                    library.ids.get(index).copied().unwrap_or(0) % 360,
                )
                .unwrap_or(0),
                file_name: library.file_name.get(index).to_owned(),
                missing: crate::relocate::row_missing(library, row),
                extra: None,
                device_source: None,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

    use rbl_index::testing::{library_from, TestTrack};
    use rbl_index::{Cue, SortColumn};

    use super::{rows_to_dto, sort_from_wire};

    fn cue(kind: u8, position_ms: u32, colour: u8) -> Cue {
        Cue { position_ms, kind, colour, ..Cue::default() }
    }

    /// rekordbox draws a row's memory cues in their own colours, red for
    /// none (`BrowseHelper::getCueImageForPreview`, issue #533); the row
    /// carries `djmdCue.Color` beside each position, 255 for none.
    #[test]
    fn a_row_carries_its_memory_cue_colours_when_any_has_one() {
        let library = library_from(&[TestTrack {
            id: 7,
            cues: vec![
                Cue { memory_colour: Some(6), ..cue(0, 25_804, 0) },
                cue(1, 30_000, 21),
                Cue { memory_colour: None, ..cue(0, 60_023, 0) },
                Cue { memory_colour: Some(0), out_ms: 99_000, ..cue(4, 93_773, 0) },
            ],
            ..TestTrack::default()
        }]);
        let json = serde_json::to_value(&rows_to_dto(&library, &[0], 0)[0]).unwrap();
        assert_eq!(json["memoryCues"], serde_json::json!([25_804, 60_023, 93_773]));
        assert_eq!(json["memoryCueColours"], serde_json::json!([6, 255, 0]));
    }

    #[test]
    fn a_row_carries_hot_badges_and_memory_positions_separately() {
        let library = library_from(&[TestTrack {
            id: 7,
            title: "Take Me Home",
            bpm_x100: 12_800,
            cues: vec![
                cue(1, 46, 21), cue(0, 46, 0), cue(6, 24, 18), cue(2, 165_046, 41), cue(0, 1000, 0), cue(3, 2000, 0),
                Cue { out_ms: 9000, ..cue(7, 8000, 0) },
            ],
            ..TestTrack::default()
        }]);
        let rows = rows_to_dto(&library, &[0], 0);
        let json = serde_json::to_value(&rows[0]).unwrap();
        assert_eq!(json["memoryCues"], serde_json::json!([46, 1000]));
        // No memory cue has a colour of its own, so the row says nothing.
        assert!(json.get("memoryCueColours").is_none());
        // In slot order, letters from `Kind` and rekordbox's resolved colour;
        // a hot cue with no colour carries none, so the frontend draws its
        // slot's HOT CUE color default rather than the palette's black at
        // index 0, and a hot loop says so, for the loop default (#442).
        assert_eq!(
            json["hotCues"],
            serde_json::json!([
                ["A", 46, "#3CEB50", false], ["B", 165_046, "#E02823", false], ["C", 2000, null, false],
                ["E", 24, "#10B176", false], ["F", 8000, null, true],
            ])
        );
    }

    #[test]
    fn the_dj_play_count_wire_key_uses_the_numeric_index() {
        assert_eq!(sort_from_wire("djPlayCount"), SortColumn::PlayCount);
    }

    #[test]
    fn every_sortable_browser_column_has_its_own_wire_key() {
        // The frontend's column keys, which are what it sends as the sort.
        let wire = [
            ("title", SortColumn::Title), ("artist", SortColumn::Artist), ("album", SortColumn::Album),
            ("genre", SortColumn::Genre), ("label", SortColumn::Label), ("comment", SortColumn::Comment),
            ("key", SortColumn::Key), ("keyCamelot", SortColumn::KeyCamelot), ("bpm", SortColumn::Bpm),
            ("duration", SortColumn::Duration), ("rating", SortColumn::Rating),
            ("djPlayCount", SortColumn::PlayCount), ("dateAdded", SortColumn::DateAdded),
            ("releaseDate", SortColumn::ReleaseDate), ("size", SortColumn::Size), ("year", SortColumn::Year),
            ("sampleRate", SortColumn::SampleRate), ("bitrate", SortColumn::Bitrate),
            ("color", SortColumn::Color), ("fileName", SortColumn::FileName),
            ("location", SortColumn::Location), ("composer", SortColumn::Composer),
            ("albumArtist", SortColumn::AlbumArtist), ("remixer", SortColumn::Remixer),
            ("originalArtist", SortColumn::OriginalArtist), ("mixName", SortColumn::MixName),
            ("discNo", SortColumn::DiscNo), ("trackNumber", SortColumn::TrackNumber),
            ("fileType", SortColumn::FileType), ("bitDepth", SortColumn::BitDepth),
            ("lyricist", SortColumn::Lyricist), ("dateCreated", SortColumn::DateCreated),
            ("publishTrackInfo", SortColumn::PublishTrackInfo), ("message", SortColumn::Message),
            ("fileCreated", SortColumn::FileCreated),
        ];
        for (name, column) in wire {
            assert_eq!(sort_from_wire(name), column, "{name}");
        }
        // Every index column but the view's own order is reachable.
        let reached: std::collections::HashSet<_> = wire.iter().map(|&(_, column)| column).collect();
        for column in SortColumn::ALL {
            assert!(column == SortColumn::TrackNo || reached.contains(&column), "{column:?} has no wire key");
        }
        assert_eq!(sort_from_wire("hotCue"), SortColumn::TrackNo, "Hot Cue is not sortable");
        assert_eq!(sort_from_wire("trackNo"), SortColumn::TrackNo);
    }

    #[test]
    fn a_full_page_of_rows_with_every_hot_cue_set_stays_under_the_response_cap() {
        // rekordbox 7 allows sixteen hot cues a track; a page is 64 rows. This
        // is the worst case the row tuples were sized for.
        let kinds: Vec<u8> = (1..=17).filter(|&k| k != 4).collect();
        assert_eq!(kinds.len(), 16);
        let tracks: Vec<TestTrack> = (0..64)
            .map(|i| TestTrack {
                id: i + 1,
                title: "Something In The Air (Extended Mix) — a long enough title",
                artist: "22Bullets & Pascal Letoublon ft. MER",
                album: "Something In The Air",
                comment: "8A - C - 128 and a comment of ordinary length",
                bpm_x100: 12_800,
                length_sec: 300,
                cues: kinds
                    .iter()
                    .enumerate()
                    .map(|(n, &k)| cue(k, 20_000 * u32::try_from(n).unwrap(), 21))
                    .chain((0..10).map(|n| cue(0, n * 25_000, 0)))
                    .collect(),
                ..TestTrack::default()
            })
            .collect();
        let library = library_from(&tracks);
        let rows: Vec<u32> = (0..64).collect();
        let bytes = serde_json::to_vec(&rows_to_dto(&library, &rows, 0)).unwrap();
        assert!(bytes.len() < 64 * 1024, "{} bytes", bytes.len());
    }
}

#[cfg(test)]
mod edit_refresh_tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::commands::{refresh_after_edit, Touched};

    #[test]
    fn a_cached_writer_refuses_to_edit_a_replaced_library_until_reload() {
        let dir = tempfile::tempdir().unwrap();
        let location = rbl_db::fixture::build(&dir.path().join("active"), rbl_db::fixture::Shape::default()).unwrap();
        let incoming = rbl_db::fixture::build(&dir.path().join("incoming"), rbl_db::fixture::Shape::default()).unwrap();
        let state = AppState::with_backups(dir.path().join("backups"));
        let load = || {
            let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
            state.set_library_from_db(rbl_index::load(&db).unwrap().0, false, 0, &db).unwrap();
        };
        let saved_rating = || {
            let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
            db.connection().query_row(
                "SELECT Rating FROM djmdContent WHERE ID=?1",
                [rbl_db::fixture::track_id(0)],
                |row| row.get::<_, i64>(0),
            ).unwrap()
        };
        load();
        let track = rbl_db::fixture::track_id(0);
        state.write(|writer| writer.set_rating(&track, 2)).unwrap();
        assert_ne!(saved_rating(), 0);
        assert_eq!(state.writer_opens(), 1);

        let reader = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
        let stale_index = rbl_index::load(&reader).unwrap().0;
        let stale_owner = reader.opened_file();
        assert!(stale_owner.is_some());
        drop(reader);
        std::fs::rename(&location.master_db, location.master_db.with_extension("old")).unwrap();
        std::fs::copy(&incoming.master_db, &location.master_db).unwrap();
        assert!(state.publish_library(stale_index, false, None, 0, location.clone(), stale_owner).is_err());
        assert!(matches!(
            state.write(|writer| writer.set_rating(&track, 3)),
            Err(rbl_db::DbError::WriteRefused(_)),
        ));
        assert_eq!(state.writer_opens(), 1);
        assert_eq!(saved_rating(), 0);

        load();
        state.write(|writer| writer.set_rating(&track, 3)).unwrap();
        assert_ne!(saved_rating(), 0);
        assert_eq!(state.writer_opens(), 2);
    }

    #[test]
    fn small_edits_refresh_and_persist() {
        let subscriber = tracing_subscriber::fmt().with_max_level(tracing::Level::DEBUG).without_time().with_test_writer().finish();
        let _logging = tracing::subscriber::set_default(subscriber);
        let dir = tempfile::tempdir().unwrap();
        let location = rbl_db::fixture::build(dir.path(), rbl_db::fixture::Shape::default()).unwrap();
        let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
        let (library, _) = rbl_index::load(&db).unwrap();
        let state = AppState::with_backups(dir.path().join("backups"));
        state.set_library(library, false, db.schema().db_version, 0, location.clone());
        crate::backups::create(&state).unwrap();
        let track = rbl_db::fixture::track_id(1);
        let original = state.library().unwrap();
        let row = original.row_of(&track).unwrap() as usize;
        let before = original.play_count[row];
        state.write_then(|w| w.record_play(&track), |db, _| {
            refresh_after_edit(&state, db, Touched::Histories(vec![track.clone()]))
        }).unwrap();
        assert_eq!(state.library().unwrap().play_count[row], before + 1);
        assert_eq!(original.play_count[row], before, "existing readers keep a consistent snapshot");
        let history = {
            let lib = state.library().unwrap();
            let histories = lib.histories();
            let index = histories.members.iter().rposition(|members| members.contains(&u32::try_from(row).unwrap_or(0))).unwrap();
            histories.ids[index].to_string()
        };
        state.write_then(|w| w.remove_from_history(&history, std::slice::from_ref(&track)), |db, _| {
            refresh_after_edit(&state, db, Touched::Histories(Vec::new()))
        }).unwrap();
        let current = state.library().unwrap();
        let histories = current.histories();
        let index = histories.ids.iter().position(|id| id.to_string() == history).unwrap();
        assert!(!histories.members[index].contains(&u32::try_from(row).unwrap_or(0)));
        drop(histories);
        state.write_then(|w| w.set_field(&track, rbl_db::write::TrackField::PlayCount, "0"), |db, _| {
            refresh_after_edit(&state, db, Touched::Metadata(vec![track.clone()]))
        }).unwrap();
        assert_eq!(state.library().unwrap().play_count[row], 0);
        let reopened = state.open_read_only().unwrap();
        let (persisted, _) = rbl_index::load(&reopened).unwrap();
        assert_eq!(persisted.play_count[row], 0);
        let generation = state.summary().3;
        assert!(state.write_then(|w| w.set_rating(&track, 6), |db, _| {
            refresh_after_edit(&state, db, Touched::Metadata(vec![track.clone()]))
        }).is_err());
        assert_eq!(state.summary().3, generation);
    }
}

#[cfg(test)]
mod played_tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// Issue 540: the deck's plays are coloured at once; a player's are
    /// kept but drawn only while LINK is on, as rekordbox 7.2.19 draws its
    /// link played bit; the LINK reset leaves deck marks in place.
    #[test]
    fn played_tracks_show_deck_plays_and_hold_link_plays_until_link_is_on() {
        let state = AppState::with_backups(tempfile::tempdir().unwrap().path().join("backups"));
        assert_eq!(state.played_tracks(), [] as [String; 0]);
        assert!(state.mark_deck_played("12"));
        assert!(!state.mark_deck_played("12"), "already marked");
        state.link_played().mark(34);
        assert!(!state.link_running());
        assert_eq!(state.played_tracks(), ["12"], "a player's play waits for LINK");
        assert!(state.link_played().contains(34), "but is kept");

        state.reset_link_played().unwrap();
        assert_eq!(state.played_tracks(), ["12"]);
        assert!(!state.link_played().contains(34));
    }

    #[test]
    fn retained_link_marks_follow_the_library_across_restarts_and_reset() {
        let dir = tempfile::tempdir().unwrap();
        let storage = dir.path().join("backups");
        let one = rbl_db::fixture::build(&dir.path().join("one"), rbl_db::fixture::Shape::default()).unwrap();
        let two = rbl_db::fixture::build(&dir.path().join("two"), rbl_db::fixture::Shape::default()).unwrap();
        let load = |state: &AppState, location: &rbl_db::LibraryLocation| {
            let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
            let (library, _) = rbl_index::load(&db).unwrap();
            state.set_library(library, false, db.schema().db_version, 0, location.clone());
        };
        let state = AppState::with_backups(&storage);
        state.set_reset_link_colors_on_exit(false).unwrap();
        load(&state, &one);
        state.link_played().mark(34);
        state.save_link_marks().unwrap();
        let original_database = std::fs::read(&one.master_db).unwrap();
        load(&state, &two);
        assert!(!state.link_played().contains(34));
        state.link_played().mark(52);
        state.save_link_marks().unwrap();
        drop(state);

        let reopened = AppState::with_backups(&storage);
        load(&reopened, &one);
        assert_eq!(reopened.link_played().ids(), [] as [u32; 0]);
        reopened.set_reset_link_colors_on_exit(false).unwrap();
        assert_eq!(reopened.link_played().ids(), [34]);
        reopened.reset_link_played().unwrap();
        assert_eq!(reopened.link_played().ids(), [] as [u32; 0]);
        reopened.link_played().mark(34);
        reopened.save_link_marks().unwrap();
        assert_eq!(reopened.link_played().ids(), [34]);
        load(&reopened, &two);
        assert_eq!(reopened.link_played().ids(), [52]);
        reopened.set_reset_link_colors_on_exit(true).unwrap();
        assert_eq!(reopened.link_played().ids(), [52], "reset on exit leaves active marks visible");
        drop(reopened);

        let reset = AppState::with_backups(&storage);
        reset.set_reset_link_colors_on_exit(false).unwrap();
        load(&reset, &one);
        assert_eq!(reset.link_played().ids(), [] as [u32; 0]);
        assert_eq!(std::fs::read(&one.master_db).unwrap(), original_database);
    }

    #[test]
    fn heading_deletion_context_retires_on_swap_or_same_path_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::with_backups(dir.path().join("backups"));
        let one = rbl_db::fixture::build(&dir.path().join("one"), rbl_db::fixture::Shape::default()).unwrap();
        let two = rbl_db::fixture::build(&dir.path().join("two"), rbl_db::fixture::Shape::default()).unwrap();
        let load = |location: &rbl_db::LibraryLocation| {
            let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
            rbl_index::load(&db).unwrap().0
        };
        state.set_library(load(&one), false, None, 0, one.clone());
        let context = state.playlist_deletion_context().unwrap();
        // An ordinary index reload after a same-file edit retains the prompt.
        state.set_library(load(&one), false, None, 0, one.clone());
        assert!(state.playlist_deletion_context_matches(&context, &one.master_db));
        state.set_library(load(&two), false, None, 0, two.clone());
        assert!(!state.playlist_deletion_context_matches(&context, &two.master_db));
        state.set_library(load(&one), false, None, 0, one.clone());
        assert!(!state.playlist_deletion_context_matches(&context, &one.master_db));
        let context = state.playlist_deletion_context().unwrap();
        let replacement = one.master_db.with_extension("replacement");
        std::fs::copy(&one.master_db, &replacement).unwrap();
        std::fs::rename(&one.master_db, one.master_db.with_extension("old")).unwrap();
        std::fs::rename(replacement, &one.master_db).unwrap();
        assert!(!state.playlist_deletion_context_matches(&context, &one.master_db));
    }

    #[test]
    fn analysis_preflight_reads_lock_updates_on_a_warm_connection() {
        let temp = tempfile::tempdir().unwrap();
        let location = rbl_db::fixture::build(temp.path(), rbl_db::fixture::Shape::default()).unwrap();
        let track = rbl_db::fixture::track_id(0);
        let state = AppState::with_backups(temp.path().join("backups"));
        let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
        state.set_library_from_db(rbl_index::load(&db).unwrap().0, false, 0, &db).unwrap();
        drop(db);
        let writer = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadWrite).unwrap();
        let conn = writer.connection();
        conn.execute("UPDATE djmdContent SET Analysed = 0 WHERE ID = ?1", [&track]).unwrap();
        assert!(!state.analysis_locked_before_decode(&track).unwrap());
        assert!(state.reader.lock().is_some(), "the preflight warmed the shared reader");

        conn.execute("UPDATE djmdContent SET Analysed = 128 WHERE ID = ?1", [&track]).unwrap();
        assert!(state.analysis_locked_before_decode(&track).unwrap());
        drop(writer);

        #[cfg(unix)]
        {
            let old = location.master_db.with_extension("previous.db");
            std::fs::rename(&location.master_db, &old).unwrap();
            std::fs::copy(&old, &location.master_db).unwrap();
            assert!(matches!(
                state.analysis_locked_before_decode(&track),
                Err(rbl_db::DbError::WriteRefused(_)),
            ));
        }
    }

    #[test]
    fn another_library_starts_with_nothing_played() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::with_backups(dir.path().join("backups"));
        let one = rbl_db::fixture::build(&dir.path().join("one"), rbl_db::fixture::Shape::default()).unwrap();
        let two = rbl_db::fixture::build(&dir.path().join("two"), rbl_db::fixture::Shape::default()).unwrap();
        let load = |location: &rbl_db::LibraryLocation| {
            let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
            rbl_index::load(&db).unwrap().0
        };
        state.set_library(load(&one), true, None, 0, one.clone());
        assert!(state.mark_deck_played("1"));
        // The same library read again after an edit keeps its marks.
        state.set_library(load(&one), true, None, 0, one);
        assert_eq!(state.played_tracks(), ["1"]);
        state.set_library(load(&two), true, None, 0, two);
        assert_eq!(state.played_tracks(), [] as [String; 0]);
    }
}

#[cfg(test)]
mod analysis_owner_tests {
    use super::*;

    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_fresh_analysis_note_survives_same_master_reload_but_not_a_reused_id_in_another_master() {
        let dir = tempfile::tempdir().unwrap();
        let first = rbl_db::fixture::build(&dir.path().join("first"), rbl_db::fixture::Shape::default()).unwrap();
        let second = rbl_db::fixture::build(&dir.path().join("second"), rbl_db::fixture::Shape::default()).unwrap();
        let read = |location: &rbl_db::LibraryLocation| {
            let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
            rbl_index::load(&db).unwrap().0
        };
        let state = AppState::with_backups(dir.path().join("backups"));
        let track = rbl_db::fixture::track_id(0);
        state.set_library(read(&first), false, None, 0, first.clone());
        state.note_analysis(&track, "/first/ANLZ0000.DAT", &rbl_anlz::resolve(&first.share_root, "/first/ANLZ0000.DAT").unwrap());
        let expected_first = rbl_anlz::resolve(&first.share_root, "/first/ANLZ0000.DAT").unwrap();
        let previous = state.library().unwrap();
        let row = previous.row_of(&track).unwrap() as usize;
        let captured = state.analysis_file_for_snapshot(&previous, row).unwrap();
        assert_eq!(captured, expected_first);
        state.set_library(read(&first), false, None, 0, first);
        assert_eq!(state.registered_analysis(&track).as_deref(), Some("/first/ANLZ0000.DAT"));
        let current = state.library().unwrap();
        assert_eq!(state.analysis_file_for_snapshot(&previous, row), None, "old snapshots cannot borrow the current overlay");
        assert_eq!(state.analysis_file_for_snapshot(&current, row), Some(expected_first.clone()));
        state.set_library(read(&second), false, None, 0, second.clone());
        assert_eq!(state.registered_analysis(&track), None, "the other master owns the reused content ID");
        state.note_analysis(&track, "/second/ANLZ0000.DAT", &rbl_anlz::resolve(&second.share_root, "/second/ANLZ0000.DAT").unwrap());
        assert_eq!(state.analysis_file_for_snapshot(&current, row), None);
        assert_eq!(captured, expected_first, "a captured path retains its original root after a switch");
        assert_eq!(state.analysis_file_for_snapshot(&state.library().unwrap(), row),
            Some(rbl_anlz::resolve(&second.share_root, "/second/ANLZ0000.DAT").unwrap()));
        rbl_db::fixture::set_analysis_path(&second, 0, "/indexed.DAT").unwrap();
        state.set_library(read(&second), false, None, 0, second.clone());
        let indexed = state.library().unwrap();
        let indexed_file = state.analysis_file_for_snapshot(&indexed, row);
        assert_eq!(indexed_file, Some(rbl_anlz::resolve(&second.share_root, "/indexed.DAT").unwrap()));
        assert_eq!(state.registered_analysis(&track), None, "the new index supersedes its overlay");
        state.set_library(read(&second), false, None, 0, second);
        assert_eq!(state.analysis_file_for_snapshot(&indexed, row), None, "indexed paths also require the current owner");
    }
}
