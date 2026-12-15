//! Guarded writes to the library.
//!
//! # What the shapes are based on
//!
//! Every column value here was read off the user's own library rather than
//! guessed, using `cargo run -p rbl-db --example row_shapes`. The population
//! statistics matter more than any single row:
//!
//! - **A locally-created row has `rb_data_status = 0`.** All 57 playlists and
//!   all 56,376 playlist memberships with `usn IS NULL` — i.e. made on this
//!   machine and never synced — carry 0. The values 256/257/258 seen elsewhere
//!   are written by the cloud sync, not by creation, and 257 is *not* the
//!   folder marker it looks like from two samples: it appears under both
//!   `Attribute` values.
//! - **`usn` stays NULL** until sync assigns one; `rb_local_usn` is ours.
//! - **A soft delete sets `rb_local_deleted = 1` and nothing else** —
//!   `rb_data_status` is unchanged on all 919 deleted rows.
//! - **`TrackNo` is contiguous from 1** in every one of the 683 playlists.
//! - **`Seq` is not**: parents start at 0 or 1, so a new entry appends at
//!   `MAX(Seq) + 1` rather than assuming a base.
//! - **Timestamps are UTC with an explicit `+00:00`**, 1,575 of 1,602.
//!
//! # Cues
//!
//! Cue writing was blocked on three unexplained fields. Counting the
//! reference library's 1,040,598 cues settled all three:
//!
//! - **`ColorTableIndex` is not a per-slot palette.** Index 21 dominates every
//!   hot-cue kind alike — 169,389 of kind 1, 171,149 of kind 2. That is the
//!   colour a CDJ's cue gets when it is saved over LINK
//!   (`PSvDBMain::SavUsbCue` calls `hotCueDefaultColorIndex`, 21 for a cue
//!   and 36 for a loop), not what rekordbox's own deck writes: a hot cue set
//!   or reset there stores 0, "no colour", and is drawn in the HOT CUE color
//!   table's default for its slot (issue #593; see [`Writer::add_cue`]).
//!   Memory cues carry 0 or NULL.
//! - **`Color`** is 255 on memory cues and -1 on hot ones.
//! - **`BeatLoopSize`** is NULL or 0 on every one of the 1,040,176 cues that
//!   is not a loop; only the 422 loops set it.
//!
//! **`BeatLoopSize` encodes the loop's length in beats** as
//! `(beats << 16) | 1`. Every value in the library fits: 65537, 524289,
//! 1048577, 2097153 and 4194305 are 1, 8, 16, 32 and 64 beats. The one loop
//! whose track is still live carries 262145 — four beats — and its In/Out span
//! measures exactly four beats at the track's own BPM. Zero means the length
//! is implied by In/Out rather than stated.
//!
//! So a plain cue and a loop are both determined. The complete desktop
//! `ColorTableIndex` palette has since been extracted, and memory cues use
//! the eight-value `Color` field, so both kinds can be recoloured safely.
//!
//! # Analysis
//!
//! [`Writer::register_analysis`] writes what rekordbox writes on a track it
//! has analysed, read off the reference library's 38,681 rows rather than a
//! recording: `AnalysisDataPath` derived from the row's `UUID` (38,674 rows),
//! `Analysed = 105` (37,663 rows, and the only value on a row whose files are
//! present), `BPM`, and the `djmdKey` row rekordbox itself uses for the key
//! name. `AnalysisUpdated` (0–10, meaning **[UNKNOWN]**) and the meaning of
//! the individual bits of `Analysed` are still unexplained and are left
//! alone.
//!
//! Recorded on 2026-09-17, rekordbox 7.2.11 loading such a row on a deck for
//! the first time [OBS]: it kept the `.DAT` (our grid), `BPM`, `KeyID` and
//! `Analysed`; rewrote the `.EXT`'s waveform bytes in place (same sections,
//! same sizes, `PQT2` still empty, no `PSSI`); added a `.2EX` (`PWV6`,
//! `PWV7`, `PWVC`) and a `.3EX`; and set `AnalysisUpdated` and
//! `TrackInfoUpdated` from NULL to 1.
//!
//! # What this deliberately will not do
//!
//! `contentCue`/`contentFile` are **not implemented**. Their values are still
//! unexplained, and a wrong one in a 38,681-track collection is not
//! recoverable by undo. See [`Unsupported`].
//! [`Writer::set_analysis`] registers an analysis this app made: the BPM,
//! the key, where the files went, and the length. `Analysed` is a bitfield
//! whose individual bits are not all explained (`analysed_bits`), but its
//! complete compatible value is settled: 105 on 37,652 of the reference
//! library's 38,681 tracks and every sampled row whose files are present;
//! 1 and 17 appeared only on rows whose files were missing [OBS]. The
//! registered-copy test also showed rekordbox accepting 105 without `PSSI`,
//! keeping the RBX-authored grid and generating its remaining files [OBS].
//! A track rekordbox had already analysed keeps any other value it carried.
//!
//! # What this deliberately will not do
//!
//! `contentCue`/`contentFile` are **not implemented**. Their values are still
//! unexplained, and a wrong one in a 38,681-track collection is not
//! recoverable by undo. See [`Unsupported`].

pub mod auto_gain;
pub mod mapped_paths;

use std::path::{Path, PathBuf};

use rbl_core::ids::{Rng, MAX_CONTENT_ID, MAX_CUE_ID, MAX_PLAYLIST_ID};
use rbl_core::time;
use rusqlite::types::Value;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

use crate::{is_rekordbox_running, DbError, Library, OpenMode, Result};

/// Tables whose `rb_local_usn` participates in the shared counter.
const USN_TABLES: &[&str] = &[
    "djmdMixerParam",
    "djmdContent",
    "djmdPlaylist",
    "djmdSongPlaylist",
    "djmdSongHotCueBanklist",
];

/// `djmdContent.Analysed` for a complete RBX-authored analysis.
///
/// Kept as a named alias for callers that distinguish the author, although
/// the compatible stored value is the same as [`ANALYSED_FULL`].
pub const ANALYSED_BY_THIS_APP: i64 = ANALYSED_FULL;

/// Local-file registration written by rekordbox when it first opens an
/// RBX-imported track (0x2c0600). A NULL `ContentLink` suppresses its browser
/// preview even when all analysis files exist. Preserve existing values:
/// the other bits also describe states unrelated to our analysis.
pub use rbl_core::CONTENT_LINK_LOCAL;

/// What [`Writer::set_analysis`] registers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnalysisWrite<'a> {
    /// BPM x100, as the column holds it.
    pub bpm_x100: u32,
    /// The key's `ScaleName`; `None` or an unknown name leaves the key alone.
    pub key: Option<&'a str>,
    /// Share-relative, `/PIONEER/USBANLZ/…/ANLZ0000.DAT`.
    pub analysis_path: &'a str,
    /// Whole seconds; `None` keeps what the row had.
    pub length_sec: Option<u32>,
}

/// `djmdPlaylist.Attribute`: an ordinary playlist.
pub const ATTRIBUTE_PLAYLIST: i64 = 0;
/// `djmdPlaylist.Attribute`: a folder that holds other playlists.
pub const ATTRIBUTE_FOLDER: i64 = 1;
/// `djmdPlaylist.Attribute`: an intelligent playlist, whose tracks are what
/// its `SmartList` rule admits rather than rows of `djmdSongPlaylist`.
pub const ATTRIBUTE_SMART: i64 = 4;

/// `ParentID` of a top-level playlist or folder. A string, not an id.
pub const ROOT: &str = "root";

/// How many backups of the library to keep.
const BACKUPS_KEPT: usize = 5;

/// `djmdContent.Analysed` on a track rekordbox has analysed: 105 on 37,663 of
/// the reference library's 38,681 live rows, and the only value on a row whose
/// analysis files are present [OBS]. A bitfield whose bits are **[UNKNOWN]**;
/// the value is mirrored whole.
pub const ANALYSED_FULL: i64 = 105;

/// Attempts before giving up on finding an unused id.
const ID_ATTEMPTS: usize = 64;

/// The most tags one My Tag category holds: rekordbox greys a category's
/// `+` at this many (`BrowseMyTagView`'s constructor stores 50 at +0x100,
/// which `MyTagItemComponent::isActiveButton` compares the category's count
/// against; 7.2.19 arm64 @0x10066d5dc, static analysis).
pub const MY_TAG_LIMIT: usize = 50;

/// What rekordbox's My Tag panel says when a rename would give two rows
/// under one parent the same name (the `Localize.cpp` string its
/// `didChangeLabelText` shows, under the title "Cannot rename").
pub const MY_TAG_NAME_TAKEN: &str = "An item with the same name already exists!";

/// The name rekordbox's Adding My Tag gives a new tag: "My Comment", or
/// "My Comment (n)" with the smallest n from 1 that no tag in the category
/// is already called, compared exactly (`BrowseMyTagView::
/// createNewItemName` @0x10066e770, 7.2.19 static analysis: the base
/// literal and the wide format " (%d)" at 0x103770760).
#[must_use]
pub fn new_my_tag_name(existing: &[String]) -> String {
    const BASE: &str = "My Comment";
    let mut name = BASE.to_owned();
    let mut n = 0_u32;
    while existing.contains(&name) {
        n += 1;
        name = format!("{BASE} ({n})");
    }
    name
}

/// A tag Adding My Tag made: its id, and the name it was given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMyTag {
    pub id: String,
    pub name: String,
}

/// The names of the live tags in a My Tag category, in their order.
fn my_tag_names_under(conn: &Connection, category: &str) -> Result<Vec<String>> {
    let mut statement = conn.prepare(
        "SELECT COALESCE(Name, '') FROM djmdMyTag
         WHERE ParentID = ?1 AND Attribute = 0 AND rb_local_deleted = 0 ORDER BY Seq, ID",
    )?;
    let names = statement
        .query_map(params![category], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(names)
}

/// Columns [`Writer::touch`] will set. A column name is interpolated into SQL,
/// so the set of legal names is spelled out rather than trusted.
const WRITABLE_COLUMNS: &[&str] = &[
    "Name", "Rating", "Commnt", "ColorID", "FolderPath", "FileNameL", "SmartList",
    // Codec refinement from Reload Tag is replayed by the same checked history.
    "FileType",
    // The tempo, which a grid edit changes with the `.DAT`'s grid.
    "BPM",
    // The information panel's Info tab.
    "Title", "Subtitle", "ISRC", "Lyricist", "ReleaseYear", "ReleaseDate", "TrackNo", "DiscNo", "DJPlayCount", "KeyID", "ImagePath",
    "ArtistID", "OrgArtistID", "ComposerID", "RemixerID", "AlbumID", "GenreID", "LabelID",
];

/// Lookup tables [`intern`] may add a row to. Same reason as above.
const LOOKUP_TABLES: &[&str] = &["djmdArtist", "djmdAlbum", "djmdGenre", "djmdLabel"];

/// A field of a track the information panel can edit.
///
/// Only what is settled: plain columns whose meaning is certain, and the
/// references whose lookup row [`Writer::import_file`] already makes for a
/// new track. What is *not* here, and why, is recorded in `details.rs`:
/// the album artist lives on the shared album row, BPM also lives in the
/// analysis grid, and the mix name, message and the two flags are read from
/// columns whose spelling on write has not been seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum TrackField {
    Title,
    Artist,
    Album,
    Year,
    TrackNumber,
    DiscNumber,
    OriginalArtist,
    Composer,
    Remixer,
    Lyricist,
    PlayCount,
    Genre,
    Label,
    Key,
    /// A BPM typed over the analysed one. The beat grid in the analysis
    /// file is retimed to it from its first beat, so the CDJ's grid and the
    /// column agree; see [`Writer::set_bpm`].
    Bpm,
}

impl TrackField {
    /// The wire name, as the frontend spells it.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "title" => Self::Title,
            "artist" => Self::Artist,
            "album" => Self::Album,
            "year" => Self::Year,
            "trackNumber" => Self::TrackNumber,
            "discNumber" => Self::DiscNumber,
            "originalArtist" => Self::OriginalArtist,
            "composer" => Self::Composer,
            "remixer" => Self::Remixer,
            "lyricist" => Self::Lyricist,
            "playCount" => Self::PlayCount,
            "genre" => Self::Genre,
            "label" => Self::Label,
            "key" => Self::Key,
            "bpm" => Self::Bpm,
            _ => return None,
        })
    }
}

/// Things the writer refuses to do, and why.
///
/// Returned as an error rather than silently skipped, so a caller cannot
/// believe an unsupported edit succeeded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Unsupported {
    /// Nothing is known about what rekordbox does with these.
    ContentCueOrFile,
}

impl Unsupported {
    #[must_use]
    pub const fn reason(self) -> &'static str {
        match self {
            Self::ContentCueOrFile =>
                "contentCue and contentFile are not understood and must not be touched",
        }
    }
}

/// What [`Writer::register_analysis`] records on a track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnalysisRegistration<'a> {
    /// BPM x100, as `djmdContent.BPM` stores it.
    pub bpm_x100: u32,
    /// The key by rekordbox's name (`Dbm`, `F#`, …), or `None` to leave the
    /// column as it is.
    pub key: Option<&'a str>,
    /// The `.DAT`'s path relative to the share root, from
    /// [`Writer::analysis_data_path_for`]. The files must already be there.
    pub analysis_data_path: &'a str,
}

/// What a device knows of a track Import Playlist copied from it, for
/// [`Writer::import_device_analysis`].
#[derive(Debug, Clone, Copy)]
pub struct DeviceAnalysis<'a> {
    /// BPM x100 from the device's row; 0 for none.
    pub bpm_x100: u32,
    /// The key by rekordbox's name, or `None`.
    pub key: Option<&'a str>,
    /// The `.DAT`'s path relative to the share root, the files already
    /// there; `None` when the device had no analysis files.
    pub analysis_data_path: Option<&'a str>,
    /// The device's cues.
    pub cues: &'a [rbl_anlz::CueEntry],
}

/// [`Writer::analysis_data_path_for`] over any connection to the library,
/// so a caller that only needs the path reads it without opening the
/// library for writing: each such open derives the key again (about 155 ms
/// on an M2), which a stick of 20,000 tracks paid once per track (#284).
pub fn analysis_data_path(conn: &Connection, content: &str) -> Result<String> {
    let (existing, uuid): (Option<String>, Option<String>) = conn
        .query_row(
            "SELECT AnalysisDataPath, UUID FROM djmdContent
             WHERE ID = ?1 AND rb_local_deleted = 0",
            params![content],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(|_| DbError::WriteRefused(format!("{content} is not a live track")))?;
    if let Some(path) = existing.filter(|p| !p.is_empty()) {
        return Ok(path);
    }
    let uuid = uuid.unwrap_or_default();
    match (uuid.get(..3), uuid.get(3..)) {
        (Some(head), Some(tail)) if !tail.is_empty() => {
            Ok(format!("/PIONEER/USBANLZ/{head}/{tail}/ANLZ0000.DAT"))
        }
        _ => Err(DbError::WriteRefused(format!(
            "{content} has no UUID to derive an analysis path from"
        ))),
    }
}

/// Admission for a play-history write bound to a specific USB receipt.
#[derive(Clone, Copy)]
pub enum UsbHistoryWrite {
    Create,
    Existing,
    Append { existing_prefix: usize },
}

/// A guarded write session.
///
/// Holds the library open read-write. Every action is one immediate
/// transaction, and the process gate is re-checked before each: rekordbox can
/// be launched at any moment, and a check made when the session opened would
/// be stale by the time an edit happens.
#[derive(Debug)]
pub struct Writer {
    library: Library,
    rng: Rng,
    backup_dir: PathBuf,
    backup_taken: bool,
    automatic_backups: bool,
}

/// One rating [`Writer::restore_ratings`] puts back, with what the earlier
/// [`Writer::set_ratings`] left in the row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RatingRestore {
    pub id: String,
    /// The stars to put back.
    pub stars: u8,
    /// The stars the row must still hold.
    pub written_stars: u8,
    /// The USN the row must still carry.
    pub written_usn: i64,
}

/// What one action changed. Returned so a caller can report it and a test can
/// assert on it without re-querying.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Changed {
    pub rows: usize,
    /// The USN assigned to the last row written.
    pub usn: i64,
}

/// A cue a player saved or deleted over the link, with its colour already
/// settled. See [`Writer::save_player_cue`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PlayerCue {
    /// `djmdCue.Kind`: 0 a memory cue or loop, 4 an active memory loop,
    /// 1-3 and 5-17 hot cues.
    pub kind: u8,
    pub in_ms: u32,
    /// A loop's end; `None` on a cue point.
    pub out_ms: Option<u32>,
    /// A memory cue's `Color`, 0-7, or `None`.
    pub colour: Option<u8>,
    /// A hot cue's `ColorTableIndex`, 1-64.
    pub color_table_index: u8,
    pub comment: String,
    /// The loop's length in beats, numerator and denominator.
    pub beat_loop: Option<(u16, u16)>,
}

impl PlayerCue {
    /// Kind 0, and 4 for an active loop, are memory cues; rekordbox gives
    /// them no slot.
    pub const fn is_memory(&self) -> bool {
        matches!(self.kind, 0 | 4)
    }

    fn check(&self) -> Result<()> {
        if self.kind > 17 || (self.kind == 4 && self.out_ms.is_none()) {
            return Err(DbError::WriteRefused(format!("{} is not a cue kind rekordbox uses", self.kind)));
        }
        if self.out_ms.is_some_and(|out| out <= self.in_ms) {
            return Err(DbError::WriteRefused("a loop has to end after it starts".to_owned()));
        }
        if self.colour.is_some_and(|colour| colour > 7) || (!self.is_memory() && !(1..=64).contains(&self.color_table_index)) {
            return Err(DbError::WriteRefused("cue colour is outside rekordbox's palette".to_owned()));
        }
        Ok(())
    }
}

/// A playlist [`Writer::import_device_playlist`] made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedPlaylist {
    pub id: String,
    /// The name it was given, which differs from the device's when the top
    /// level already had a playlist or folder by that name.
    pub name: String,
    /// Entries added, a track listed twice counted twice.
    pub tracks: usize,
    /// The collection tracks the import made for the files it was given
    /// ([`DeviceEntry::File`]), each once, with its file.
    pub added: Vec<(String, PathBuf)>,
    /// Collection tracks reused for file entries, with the resolved copy path.
    pub reused: Vec<(String, PathBuf)>,
}

/// One entry of a playlist imported from a device: a track the collection
/// already has, or a file to add to the collection first (a copy of the
/// device's file that rekordbox makes in `PioneerDJ/Imported from Device`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceEntry {
    Track(String),
    File(PathBuf),
}

/// The name rekordbox gives a playlist it imports from a device, among the
/// `siblings` already in the folder it goes to: the device's name, or the
/// first of `"<name> (1)"`, `"<name> (2)"`, … that none of them has.
///
/// [static, rekordbox 7.2.11 macOS: `DatabaseMediator::importDevicePlaylist`
/// @0x10166939c compares the name with every child of the destination
/// (`getPlaylistItem`), case-sensitively (`juce::String::compare`), and on a
/// match tries the device's name with the next number, formatted with
/// `L" (%d)"` @0x102e2f2f4, until nothing matches.]
#[must_use]
pub fn device_import_name(name: &str, siblings: &[String]) -> String {
    let mut candidate = name.to_owned();
    let mut n = 0_usize;
    // Each pass rules out a name a sibling has, so this ends within
    // `siblings.len()` passes.
    while siblings.contains(&candidate) {
        n += 1;
        candidate = format!("{name} ({n})");
    }
    candidate
}

/// The exact tombstones made by one playlist deletion.
///
/// Keeping row ids, rather than only the deleted root, matters for undo: a
/// playlist can already contain old membership tombstones, and restoring all
/// rows that point at it would bring previously removed tracks back too.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PlaylistDeletion {
    pub playlist_ids: Vec<String>,
    pub membership_ids: Vec<String>,
    // A heading deletion rechecks this whole forest before Redo.
    heading_roots: Vec<String>,
}

/// What replacing a same-named list removed, so the caller can say so.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ReplacedList {
    /// Playlists, folders and intelligent playlists soft-deleted: the
    /// replaced one and everything inside it.
    pub lists: usize,
    /// Track entries taken out of those lists. The tracks stay in the
    /// collection.
    pub tracks: usize,
}

/// What [`Writer::import_folder_as_playlist`] did with one folder.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FolderPlaylist {
    /// The playlist made; `None` when nothing was written, either because the
    /// folder held no audio or because of [`Self::conflict`].
    pub playlist: Option<String>,
    /// A sibling with the folder's name, to be replaced only once the user
    /// agrees. Nothing is written while this is set.
    pub conflict: Option<String>,
    /// Tracks added to the library, with the file each came from.
    pub imported: Vec<(String, PathBuf)>,
    /// Tracks the library already held, now in the playlist too.
    pub existing: Vec<String>,
    /// Files that could not be imported, each with the reason.
    pub skipped: Vec<String>,
    /// The name the playlist was given when it is not the folder's: the
    /// copy [`FolderClash::Copy`] makes beside a same-named sibling.
    pub renamed: Option<String>,
    /// What [`FolderClash::Replace`] removed: the replaced list, and every
    /// list and membership inside it.
    pub replaced: Option<ReplacedList>,
    /// The exact rows [`FolderClash::Replace`] changed, to undo the whole
    /// replacement in one step (#426). Set exactly when [`Self::replaced`] is.
    pub replacement: Option<ListReplacement>,
    /// The place under the target the playlist was put, or would have been:
    /// the insert index rekordbox keeps for every folder of one drop. Pass it
    /// back as `at` for the drop's next folder. `None` when the folder held
    /// no audio, so nothing was looked at.
    pub at: Option<usize>,
}

/// One folder-drop Replace existing, as exact rows: the replaced list's
/// tombstones, the playlist made in its place with its membership rows, and
/// every live sibling's `Seq` before and after (the import may renumber the
/// run). Undo puts the old rows back in their place among the siblings still
/// there; Redo the new ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListReplacement {
    parent: String,
    replaced: PlaylistDeletion,
    playlist: String,
    /// The new playlist's membership rows, in `TrackNo` order.
    members: Vec<String>,
    /// `parent`'s live children as `(ID, Seq)`, in tree order.
    before: Vec<(String, Option<i64>)>,
    after: Vec<(String, Option<i64>)>,
}

/// One playlist's members as [`Writer::set_tracks_with_undo`] rewrote them,
/// as exact rows (#501): the live membership rows it tombstoned and the rows
/// it wrote in their place, each in `TrackNo` order. An XML or iTunes
/// import's Replace existing keeps one per playlist whose members changed,
/// and Undo and Redo swap the two sets back and forth.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MembershipReplacement {
    playlist: String,
    before: Vec<String>,
    after: Vec<String>,
}

impl MembershipReplacement {
    /// The playlist whose members were replaced.
    #[must_use]
    pub fn playlist(&self) -> &str {
        &self.playlist
    }
}

/// What [`Writer::import_folder_as_playlist`] does when the target already
/// holds a playlist, folder or intelligent playlist with the folder's name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderClash<'a> {
    /// Write nothing and hand the clash back, for the caller to ask about.
    Ask,
    /// Replace that sibling, which must be this one; another is handed back.
    Replace(&'a str),
    /// Keep the sibling and import the folder beside it under a free name.
    Copy,
}

/// One playlist or folder move, with both positions counted among the
/// destination parent's live children.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistMove {
    id: String,
    before_parent: String,
    before_index: usize,
    after_parent: String,
    after_index: usize,
}

/// One Sort Items: a folder's children in the order they had and the order
/// the sort gave them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistSort {
    parent: String,
    before: Vec<String>,
    after: Vec<String>,
}

impl PlaylistSort {
    /// The sort found the folder already in order and wrote nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.before == self.after
    }

    /// The children's ids in the order the sort gave them.
    #[must_use]
    pub fn order(&self) -> &[String] {
        &self.after
    }
}

/// One playlist or folder rename.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistRename {
    id: String,
    before: String,
    after: String,
}

/// One playlist, folder or intelligent playlist made (#500): its row, the
/// values it was made with, and its parent's live children as `(ID, Seq)`
/// before and after, so Undo can give the run back its old numbering and
/// Redo can put the row back in the place it had.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistCreation {
    id: String,
    parent: String,
    attribute: i64,
    name: String,
    smart_list: Option<String>,
    before: Vec<(String, Option<i64>)>,
    after: Vec<(String, Option<i64>)>,
}

impl PlaylistCreation {
    /// The row made.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }
}

/// One value of one playlist's row changed (#500): an intelligent
/// playlist's `SmartList`, or a playlist's or folder's `ImagePath`.
#[derive(Debug, Clone, PartialEq)]
pub struct PlaylistEdit {
    id: String,
    column: &'static str,
    before: Value,
    after: Value,
}

impl PlaylistEdit {
    /// The edit wrote the value the row already held.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.before == self.after
    }
}

/// The exact membership rows removed by one playlist edit, plus the complete
/// order needed to put them back in their original places.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PlaylistTrackRemoval {
    playlist: String,
    removed: Vec<String>,
    order: Vec<String>,
}

impl PlaylistTrackRemoval {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.removed.is_empty()
    }
}

/// The tracks one Merge in the Duplicated File Manager soft-deleted, the
/// playlist memberships that went with them, and each affected playlist's
/// live rows with their `TrackNo` before. Undo brings exactly these rows back
/// and gives every row the number it had; Redo takes them off again. The
/// files on disk are never part of it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TrackDeletion {
    tracks: Vec<String>,
    memberships: Vec<String>,
    playlists: Vec<(String, Vec<(String, i64)>)>,
}

impl TrackDeletion {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    /// The tracks the edit removed.
    #[must_use]
    pub fn tracks(&self) -> &[String] {
        &self.tracks
    }

    /// How many playlist entries went with the tracks.
    #[must_use]
    pub fn memberships(&self) -> usize {
        self.memberships.len()
    }
}

/// The list a [`ListRemoval`] took rows off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemovalList {
    /// The Tag List (`djmdSongTagList`).
    TagList,
    /// One history session (`djmdSongHistory` rows of this `HistoryID`).
    History(String),
}

/// The exact rows one Remove from Tag List, Clear Tag List or Remove from
/// History soft-deleted (#508), and the list's live rows with their
/// `TrackNo` before and after it. Undo brings exactly `removed` back and
/// gives every row the number it had; Redo takes them off again. Track
/// rows, `DJPlayCount` among them, are never touched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListRemoval {
    list: RemovalList,
    removed: Vec<String>,
    before: Vec<(String, i64)>,
    after: Vec<(String, i64)>,
}

impl ListRemoval {
    fn between(list: RemovalList, before: Vec<(String, i64)>, after: Vec<(String, i64)>) -> Self {
        let left: std::collections::HashSet<&String> = after.iter().map(|(id, _)| id).collect();
        let removed = before.iter().filter(|(id, _)| !left.contains(id)).map(|(id, _)| id.clone()).collect();
        Self { list, removed, before, after }
    }

    /// Nothing was taken off: no selected track was on the list.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.removed.is_empty()
    }

    #[must_use]
    pub fn list(&self) -> &RemovalList {
        &self.list
    }

    /// The rows taken off, in the order the list held them.
    #[must_use]
    pub fn removed(&self) -> &[String] {
        &self.removed
    }

    fn changed_since(&self) -> &'static str {
        match self.list {
            RemovalList::TagList => "the Tag List has changed since",
            RemovalList::History(_) => "the history has changed since",
        }
    }
}

/// The exact membership rows one Add Tracks to Playlist created (#499), and
/// the playlist's live memberships, with their `TrackNo`, in order before
/// and after it. Undo
/// soft-deletes exactly `added`; rows the playlist already held, a track's
/// earlier copy included, are never touched.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PlaylistTrackAddition {
    playlist: String,
    added: Vec<String>,
    before: Vec<(String, i64)>,
    after: Vec<(String, i64)>,
}

impl PlaylistTrackAddition {
    /// Nothing was added: every track was already there.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.added.is_empty()
    }

    /// The membership rows the add created, in the order they were added.
    #[must_use]
    pub fn added(&self) -> &[String] {
        &self.added
    }

    /// Takes `next`, the next slice of the same add, into this one, so a
    /// large drop sent a slice at a time stays one Undo. Only when `next`
    /// is to the same playlist and started from exactly the order this one
    /// left; otherwise nothing changes and false is returned.
    pub fn absorb(&mut self, next: &Self) -> bool {
        if next.playlist != self.playlist || next.before != self.after {
            return false;
        }
        self.added.extend(next.added.iter().cloned());
        self.after.clone_from(&next.after);
        true
    }
}

/// One reorder of a playlist's tracks (a drag, or Renumber Track Order;
/// #499): every live membership row with its `TrackNo`, in order, before and
/// after.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PlaylistReorder {
    playlist: String,
    before: Vec<(String, i64)>,
    after: Vec<(String, i64)>,
}

impl PlaylistReorder {
    /// The reorder left every row where it was.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.before == self.after
    }
}

/// The exact database value changed by one editable track field.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackEdit {
    content: String,
    column: &'static str,
    before: Value,
    after: Value,
}

/// How a caller changes a track's My Tag membership.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MyTagOperation {
    Replace,
    Add,
    Remove,
}

/// One run of My Tag siblings put in a new order: the categories (`parent`
/// is [`ROOT`]) or the tags of one category (`parent` is its id). Each side
/// holds every live sibling's id and exact `Seq`, in the order read, so Undo
/// puts back the numbers that were there, gaps and all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MyTagOrder {
    parent: String,
    before: Vec<(String, Option<i64>)>,
    after: Vec<(String, Option<i64>)>,
}

impl MyTagOrder {
    /// The reorder left every row's `Seq` as it was.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.before == self.after
    }

    /// [`ROOT`] for the categories, otherwise the category whose tags moved.
    #[must_use]
    pub fn parent(&self) -> &str {
        &self.parent
    }
}

/// A run of My Tag siblings, `(parent, [(id, Seq)])`, as read.
type MyTagRuns = Vec<(String, Vec<(String, Option<i64>)>)>;

/// One My Tag dragged to a place in its own category or in another: the
/// source and destination runs (one run when they are the same) with every
/// sibling's exact `Seq` before and after, so Undo puts back the parents and
/// the numbers that were there, gaps and all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MyTagMove {
    tag: String,
    /// The run the tag left, and the run it entered (equal for a reorder).
    from: String,
    to: String,
    before: MyTagRuns,
    after: MyTagRuns,
}

impl MyTagMove {
    /// The move left every row's parent and `Seq` as it was.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.before == self.after
    }

    /// The tag that moved.
    #[must_use]
    pub fn tag(&self) -> &str {
        &self.tag
    }

    /// The category the tag was in, and the one it is in now.
    #[must_use]
    pub fn categories(&self) -> (&str, &str) {
        (&self.from, &self.to)
    }
}

/// The My Tag set before and after one information-panel edit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackTagEdit {
    content: String,
    before: Vec<String>,
    after: Vec<String>,
}

impl TrackTagEdit {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.before == self.after
    }
}

impl TrackEdit {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.before == self.after
    }

    /// The track the edit changes.
    #[must_use]
    pub fn content(&self) -> &str {
        &self.content
    }
}

/// The `djmdContent` columns a Relocate writes: where the track's file is,
/// its name, and the file's number ([`crate::file_id`]).
const LINK_COLUMNS: [&str; 3] = ["FolderPath", "FileNameL", "rb_file_id"];

/// One track's link to its audio file before and after a relocation, the
/// exact stored values of [`LINK_COLUMNS`].
#[derive(Debug, Clone, PartialEq)]
struct TrackLink {
    content: String,
    before: [Value; 3],
    after: [Value; 3],
    /// The analysis files whose `PPTH` the run renamed with the file (#454);
    /// empty for a run that kept the file's name.
    ppth: Vec<PpthEdit>,
}

/// One analysis file's `PPTH` before and after a manual Relocate that
/// changed the audio file's name.
#[derive(Debug, Clone, PartialEq)]
struct PpthEdit {
    file: PathBuf,
    before: String,
    after: String,
}

/// The last component of a stored path, in either separator.
fn base_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// `ppth` with its file name replaced by `name`, keeping whatever precedes
/// it (the share tree's `?/`, or nothing) as rekordbox left it.
fn renamed_ppth(ppth: &str, name: &str) -> String {
    match ppth.rfind(['/', '\\']) {
        Some(at) => format!("{}{name}", &ppth[..=at]),
        None => name.to_owned(),
    }
}

/// The `.DAT`, `.EXT` and `.2EX` of a track's analysis that exist and carry
/// a `PPTH`, each paired with the `PPTH` it gets for audio file `name`.
/// `.3EX` has no `PPTH` and is never touched.
fn ppth_plan(share_root: &Path, analysis: Option<&str>, name: &str) -> Vec<PpthEdit> {
    let Some(analysis) = analysis.filter(|a| !a.is_empty()) else { return Vec::new() };
    let Ok(dat) = rbl_anlz::resolve(share_root, analysis) else { return Vec::new() };
    ["DAT", "EXT", "2EX"]
        .iter()
        .filter_map(|extension| {
            let file = rbl_anlz::sibling(&dat, extension);
            let before = rbl_anlz::Anlz::read(&file).ok()?.path()?;
            let after = renamed_ppth(&before, name);
            (before != after).then_some(PpthEdit { file, before, after })
        })
        .collect()
}

/// Writes `want` as the `PPTH` of `file`, every other section as it was.
/// `false` when it already says so (or the file is gone), writing nothing.
fn set_ppth(file: &Path, want: &str) -> Result<bool> {
    let Ok(anlz) = rbl_anlz::Anlz::read(file) else { return Ok(false) };
    if anlz.path().as_deref() == Some(want) {
        return Ok(false);
    }
    rbl_core::durable::write(file, &anlz.with_path(want))?;
    Ok(true)
}

/// Moves every file of `edits` to its `after` (or, for `undo`, its
/// `before`) `PPTH`; if one fails, the ones already moved are put back.
fn apply_ppth<'a>(edits: impl IntoIterator<Item = &'a PpthEdit>, undo: bool) -> Result<()> {
    let mut done: Vec<(&PpthEdit, &str)> = Vec::new();
    for edit in edits {
        let (want, was) = if undo { (&edit.before, &edit.after) } else { (&edit.after, &edit.before) };
        match set_ppth(&edit.file, want) {
            Ok(true) => done.push((edit, was.as_str())),
            Ok(false) => {}
            Err(error) => {
                for (edit, was) in done.into_iter().rev() {
                    let _ = set_ppth(&edit.file, was);
                }
                return Err(error);
            }
        }
    }
    Ok(())
}

/// A Windows path as rekordbox stores `FolderPath` (7.2.14 Windows, #454):
/// forward slashes and an uppercase drive letter, `C:/Users/…`. Anything
/// that does not start with a drive letter is returned as it is.
#[must_use]
pub fn rekordbox_folder_path(path: &str) -> String {
    let bytes = path.as_bytes();
    if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && matches!(bytes[2], b'/' | b'\\') {
        format!("{}{}", path[..1].to_ascii_uppercase(), path[1..].replace('\\', "/"))
    } else {
        path.to_owned()
    }
}

/// Every link one Relocate, Relocate by location or Auto Relocate run
/// changed, in the order written (#502). Undo puts them all back in one
/// transaction; the audio files are not touched either way.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TrackRelocation {
    links: Vec<TrackLink>,
}

impl TrackRelocation {
    /// The run wrote nothing, or wrote back the links the tracks had.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.links.iter().all(|link| link.before == link.after)
    }

    /// How many tracks the run pointed somewhere.
    #[must_use]
    pub fn len(&self) -> usize {
        self.links.len()
    }

    /// The tracks the run relocated, in the order written.
    pub fn tracks(&self) -> impl Iterator<Item = &str> {
        self.links.iter().map(|link| link.content.as_str())
    }
}

/// The `djmdCue` columns a cue edit can change, kept whole so Undo puts back
/// exactly what was there. `rb_local_deleted` is one of them: a cue's add is
/// undone by deleting it, and its delete by bringing the same row back.
const CUE_STATE: [&str; 19] = [
    "ContentID", "InMsec", "InFrame", "InMpegFrame", "InMpegAbs",
    "OutMsec", "OutFrame", "OutMpegFrame", "OutMpegAbs",
    "Kind", "Color", "ColorTableIndex", "ActiveLoop", "Comment", "BeatLoopSize",
    "CueMicrosec", "InPointSeekInfo", "OutPointSeekInfo", "rb_local_deleted",
];

/// The hot cue slots in pad order: A to C are `Kind` 1 to 3, D onward 5 to 17.
const HOT_CUE_SLOTS: [i64; 16] = [1, 2, 3, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17];

/// One `djmdCue` row's [`CUE_STATE`] at one moment.
#[derive(Debug, Clone, PartialEq)]
pub struct CueRow {
    id: String,
    values: Vec<Value>,
}

impl CueRow {
    fn column(&self, name: &str) -> Option<&Value> {
        CUE_STATE.iter().position(|c| *c == name).and_then(|i| self.values.get(i))
    }

    fn live(&self) -> bool {
        !matches!(self.column("rb_local_deleted"), Some(Value::Integer(1)))
    }

    fn kind(&self) -> Option<i64> {
        match self.column("Kind") {
            Some(Value::Integer(kind)) => Some(*kind),
            _ => None,
        }
    }

    /// A live hot cue's canonical Kind, using the same numeric decoding as
    /// the index. Deleted rows and memory/unsupported kinds hold no pad.
    pub fn hot_kind(&self) -> Option<u8> {
        if !matches!(self.column("rb_local_deleted"), Some(Value::Integer(0))) {
            return None;
        }
        let kind = u8::try_from(crate::details::number_value(
            self.column("Kind").unwrap_or(&Value::Null),
        )).unwrap_or(0);
        HOT_CUE_SLOTS.contains(&i64::from(kind)).then_some(kind)
    }

    /// A live memory row's ID and canonical millisecond points. Negative,
    /// NULL and unrepresentable points read as zero, as the cue display does;
    /// the snapshot's stored values are never changed by this interpretation.
    pub fn memory_entry(&self) -> Option<(&str, u32, u32)> {
        let number = |name| crate::details::number_value(self.column(name).unwrap_or(&Value::Null));
        let kind = u8::try_from(number("Kind")).unwrap_or(0);
        if !matches!(self.column("rb_local_deleted"), Some(Value::Integer(0)))
            || !matches!(kind, 0 | 4) {
            return None;
        }
        let point = |name| u32::try_from(number(name).max(0)).unwrap_or(0);
        Some((&self.id, point("InMsec"), point("OutMsec")))
    }

    /// The same row, soft-deleted: what an added cue was before it was added.
    fn deleted(&self) -> Self {
        let mut row = self.clone();
        if let Some(slot) = CUE_STATE.iter().position(|c| *c == "rb_local_deleted").and_then(|i| row.values.get_mut(i)) {
            *slot = Value::Integer(1);
        }
        row
    }
}

/// The cue rows one cue command changed, each before and after it (#504):
/// what Undo and Redo put back. A command that rewrites several rows — a hot
/// cue moved across slots, a new Active Loop clearing the old one, a whole
/// Convert Memory Cues to Hot Cues — is one revision. Rows the command did
/// not change are not in it, so Undo leaves them as they are.
#[derive(Debug, Clone, PartialEq)]
pub struct CueRevision {
    content: String,
    steps: Vec<(CueRow, CueRow)>,
}

impl CueRevision {
    /// What changed between two reads of one track's cues
    /// ([`Writer::cue_rows`]) taken around a command under the edit gate.
    /// A row only in `after` is one the command added.
    #[must_use]
    pub fn between(content: &str, before: &[CueRow], after: &[CueRow]) -> Self {
        let steps = after
            .iter()
            .filter_map(|now| {
                let was = before.iter().find(|row| row.id == now.id).cloned().unwrap_or_else(|| now.deleted());
                (was != *now).then(|| (was, now.clone()))
            })
            .collect();
        Self { content: content.to_owned(), steps }
    }

    /// Folds a later command on the same track into this one, as one entry:
    /// a row both touched keeps its first "before" and takes the last "after".
    pub fn extend(&mut self, later: Self) {
        for (before, after) in later.steps {
            match self.steps.iter_mut().find(|(_, row)| row.id == after.id) {
                Some(step) => step.1 = after,
                None => self.steps.push((before, after)),
            }
        }
        self.steps.retain(|(before, after)| before != after);
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    /// The track whose cues the revision changes.
    #[must_use]
    pub fn content(&self) -> &str {
        &self.content
    }
}

impl PlaylistDeletion {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.playlist_ids.is_empty()
    }
}

impl Writer {
    /// Opens the library for writing and prepares the backup directory.
    ///
    /// Fails if rekordbox is running, or if this is the real library under
    /// `RBXPORT_TEST` — both enforced by [`Library::open`].
    pub fn open(location: crate::LibraryLocation, backup_dir: impl Into<PathBuf>) -> Result<Self> {
        Self::with_library(Library::open(location, OpenMode::ReadWrite)?, backup_dir)
    }

    /// Opens a fresh guarded connection, reusing only the encryption key.
    pub fn open_cached(
        location: crate::LibraryLocation,
        backup_dir: impl Into<PathBuf>,
        cache: &mut crate::WriteKeyCache,
        expected_file: Option<rbl_core::durable::FileIdentity>,
    ) -> Result<Self> {
        let library = Library::open_inner(location, OpenMode::ReadWrite, Some(cache), expected_file)?;
        Self::with_library(library, backup_dir)
    }

    #[cfg(test)]
    fn open_counting(
        location: crate::LibraryLocation, backup_dir: PathBuf, allow_running: bool,
        running: &dyn Fn() -> bool,
    ) -> Result<Self> {
        let library = Library::open_guarded(
            location, OpenMode::ReadWrite, None, None, false, allow_running, running,
        )?;
        Self::with_library(library, backup_dir)
    }

    fn with_library(library: Library, backup_dir: impl Into<PathBuf>) -> Result<Self> {
        if let crate::SchemaSupport::Degraded { missing } = &library.schema().support {
            return Err(DbError::WriteRefused(format!(
                "the schema is missing {}; writes are disabled rather than guessed",
                missing.join(", ")
            )));
        }
        Ok(Self {
            library,
            rng: Rng::from_entropy(),
            backup_dir: backup_dir.into(),
            backup_taken: false,
            automatic_backups: true,
        })
    }

    /// Disables the automatic first-write copy. Explicit backups remain available.
    pub fn disable_automatic_backups(&mut self) {
        self.automatic_backups = false;
    }

    /// Tells the writer the session already holds a backup, so this one
    /// takes none. A writer is opened per edit and dropped after it (rekordbox
    /// must be able to take the file back between edits), so "once per
    /// session" is the caller's to keep: without this every rating click
    /// copied the whole library again.
    pub fn mark_backed_up(&mut self) {
        self.backup_taken = true;
    }

    /// Whether a backup has been taken, by this writer or as told to it.
    pub fn backed_up(&self) -> bool {
        self.backup_taken
    }

    pub fn library(&self) -> &Library {
        &self.library
    }

    /// Every unsupported edit, refused with its reason.
    pub fn refuse(action: Unsupported) -> DbError {
        DbError::WriteRefused(action.reason().to_owned())
    }

    // ------------------------------------------------------------- playlists

    /// Creates a playlist and returns its id.
    pub fn create_playlist(&mut self, name: &str, parent: &str) -> Result<String> {
        self.create_node(name, parent, ATTRIBUTE_PLAYLIST)
    }

    /// Creates a folder and returns its id.
    pub fn create_folder(&mut self, name: &str, parent: &str) -> Result<String> {
        self.create_node(name, parent, ATTRIBUTE_FOLDER)
    }

    /// Creates an intelligent playlist with `smart_list`, its rule as
    /// `djmdPlaylist.SmartList` holds one, and returns its id. The rule
    /// names the playlist's own id inside it (`NODE Id`), which is only
    /// known here, so `smart_list` is a function of that id.
    pub fn create_smart_playlist(
        &mut self,
        name: &str,
        parent: &str,
        smart_list: impl FnOnce(&str) -> String,
    ) -> Result<String> {
        self.create_node_with(name, parent, ATTRIBUTE_SMART, Some(smart_list))
    }

    /// Replaces an intelligent playlist's rule.
    pub fn set_smart_list(&mut self, id: &str, smart_list: &str) -> Result<Changed> {
        self.prepare()?;
        let is_smart: bool = self
            .library
            .connection()
            .query_row(
                "SELECT Attribute = ?2 FROM djmdPlaylist WHERE ID = ?1 AND rb_local_deleted = 0",
                params![id, ATTRIBUTE_SMART],
                |r| r.get(0),
            )
            .unwrap_or(false);
        if !is_smart {
            return Err(DbError::WriteRefused(format!("{id} is not an intelligent playlist")));
        }
        self.touch_playlist(id, "SmartList", &Value::Text(smart_list.to_owned()))
    }

    fn create_node(&mut self, name: &str, parent: &str, attribute: i64) -> Result<String> {
        self.create_node_with(name, parent, attribute, None::<fn(&str) -> String>)
    }

    fn create_node_with(
        &mut self,
        name: &str,
        parent: &str,
        attribute: i64,
        smart_list: Option<impl FnOnce(&str) -> String>,
    ) -> Result<String> {
        self.prepare()?;
        let id = self.unused_id("djmdPlaylist")?;
        let uuid = self.rng.uuid4();
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        if parent != ROOT && !node_exists(&tx, parent)? {
            return Err(DbError::WriteRefused(format!("no playlist or folder {parent}")));
        }
        // Seq appends: parents in the reference library start at 0 or 1, so
        // there is no base to assume.
        let seq: i64 = tx.query_row(
            "SELECT COALESCE(MAX(Seq), -1) + 1 FROM djmdPlaylist
             WHERE ParentID = ?1 AND rb_local_deleted = 0",
            params![parent],
            |r| r.get(0),
        )?;
        let usn = next_usn(&tx)?;
        let smart_list: Option<String> = smart_list.map(|rule| rule(&id));
        tx.execute(
            "INSERT INTO djmdPlaylist
                (ID, Seq, Name, ImagePath, Attribute, ParentID, SmartList, UUID,
                 rb_data_status, rb_local_data_status, rb_local_deleted, rb_local_synced,
                 usn, rb_local_usn, created_at, updated_at)
             VALUES (?1, ?2, ?3, NULL, ?4, ?5, ?9, ?6, 0, 0, 0, 0, NULL, ?7, ?8, ?8)",
            params![id, seq, name, attribute, parent, uuid, usn, stamp, smart_list],
        )?;
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(id)
    }

    /// Creates a playlist (`ATTRIBUTE_PLAYLIST`) or folder
    /// (`ATTRIBUTE_FOLDER`) under `parent`, at `index` among its children
    /// when one is given (appended otherwise), and keeps what Undo needs
    /// (#500). An intelligent playlist is
    /// [`Self::create_smart_playlist_with_undo`].
    pub fn create_with_undo(
        &mut self,
        name: &str,
        parent: &str,
        attribute: i64,
        index: Option<usize>,
    ) -> Result<(String, PlaylistCreation)> {
        if attribute != ATTRIBUTE_PLAYLIST && attribute != ATTRIBUTE_FOLDER {
            return Err(DbError::WriteRefused(format!("attribute {attribute} is not a playlist or folder")));
        }
        let before = children_with_seq(self.library.connection(), parent)?;
        let id = self.create_node(name, parent, attribute)?;
        if index.is_some() {
            self.move_to(&id, parent, index)?;
        }
        self.creation(id, parent, before)
    }

    /// [`Self::create_smart_playlist`], at `index` among `parent`'s children
    /// when one is given (appended otherwise), keeping what Undo needs
    /// (#500, #513).
    pub fn create_smart_playlist_with_undo(
        &mut self,
        name: &str,
        parent: &str,
        index: Option<usize>,
        smart_list: impl FnOnce(&str) -> String,
    ) -> Result<(String, PlaylistCreation)> {
        let before = children_with_seq(self.library.connection(), parent)?;
        let id = self.create_smart_playlist(name, parent, smart_list)?;
        if index.is_some() {
            self.move_to(&id, parent, index)?;
        }
        self.creation(id, parent, before)
    }

    fn creation(
        &self,
        id: String,
        parent: &str,
        before: Vec<(String, Option<i64>)>,
    ) -> Result<(String, PlaylistCreation)> {
        let conn = self.library.connection();
        let (attribute, name, smart_list) = conn.query_row(
            "SELECT Attribute, COALESCE(Name, ''), SmartList FROM djmdPlaylist WHERE ID = ?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let after = children_with_seq(conn, parent)?;
        let creation = PlaylistCreation {
            id: id.clone(),
            parent: parent.to_owned(),
            attribute,
            name,
            smart_list,
            before,
            after,
        };
        Ok((id, creation))
    }

    /// Undoes a creation: the row made becomes a tombstone again, and its
    /// parent's other children get back the `Seq` they had when they are
    /// still exactly the ones they were.
    ///
    /// Refused as a [`DbError::Conflict`], writing nothing, unless the row is
    /// still as it was made: there, under the same parent, with the same
    /// name, rule and no artwork, and holding no tracks and no playlists.
    /// Undo of a creation never takes anything added to it since (#500,
    /// following #506): those stay, and so does the playlist.
    pub fn undo_creation(&mut self, edit: &PlaylistCreation) -> Result<Changed> {
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(reason) = creation_conflict(&tx, edit)? {
            return Err(DbError::Conflict(reason));
        }
        let mut usn = next_usn(&tx)?;
        let mut rows = tx.execute(
            "UPDATE djmdPlaylist SET rb_local_deleted = 1, rb_local_usn = ?1, updated_at = ?2
             WHERE ID = ?3 AND rb_local_deleted = 0",
            params![usn, stamp, edit.id],
        )?;
        // A creation at an index renumbered the whole run; with the run as
        // it was, so are its numbers.
        let staying = children_with_seq(&tx, &edit.parent)?;
        if staying.iter().map(|(id, _)| id).eq(edit.before.iter().map(|(id, _)| id)) {
            for ((id, seq), (_, was)) in staying.iter().zip(&edit.before) {
                if seq == was {
                    continue;
                }
                usn = next_usn(&tx)?;
                rows += tx.execute(
                    "UPDATE djmdPlaylist SET Seq = ?1, rb_local_usn = ?2, updated_at = ?3
                     WHERE ID = ?4 AND rb_local_deleted = 0",
                    params![was, usn, stamp, id],
                )?;
            }
        }
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    /// Makes the same row again after [`Self::undo_creation`], in its place
    /// among the parent's children: with exactly the children it had, every
    /// one gets back the `Seq` it had after the creation; otherwise it goes
    /// after the nearest sibling it followed that is still there.
    ///
    /// Refused as a [`DbError::Conflict`] when the row is live again or gone,
    /// or the folder it was made in is no longer there.
    pub fn redo_creation(&mut self, edit: &PlaylistCreation) -> Result<Changed> {
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(reason) = recreation_conflict(&tx, edit)? {
            return Err(DbError::Conflict(reason));
        }
        let current = children_with_seq(&tx, &edit.parent)?;
        let order = place_among(current.into_iter().map(|(id, _)| id).collect(), &edit.id, &edit.after);
        let target: Vec<(String, Option<i64>)> = if order.iter().eq(edit.after.iter().map(|(id, _)| id)) {
            edit.after.clone()
        } else {
            order.into_iter().enumerate()
                .map(|(seq, id)| (id, Some(i64::try_from(seq).unwrap_or(i64::MAX))))
                .collect()
        };
        let mut usn = next_usn(&tx)?;
        let mut rows = tx.execute(
            "UPDATE djmdPlaylist SET rb_local_deleted = 0, rb_local_usn = ?1, updated_at = ?2
             WHERE ID = ?3 AND rb_local_deleted = 1",
            params![usn, stamp, edit.id],
        )?;
        let live: std::collections::HashMap<String, Option<i64>> =
            children_with_seq(&tx, &edit.parent)?.into_iter().collect();
        for (id, seq) in &target {
            if live.get(id) == Some(seq) {
                continue;
            }
            usn = next_usn(&tx)?;
            rows += tx.execute(
                "UPDATE djmdPlaylist SET Seq = ?1, rb_local_usn = ?2, updated_at = ?3
                 WHERE ID = ?4 AND ParentID = ?5 AND rb_local_deleted = 0",
                params![seq, usn, stamp, id, edit.parent],
            )?;
        }
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    /// Whether Undo (`undo`) or Redo of `edit` would be refused, and why,
    /// without writing: what [`Self::undo_creation`] and
    /// [`Self::redo_creation`] check in their own transaction.
    pub fn creation_conflict(&self, edit: &PlaylistCreation, undo: bool) -> Result<Option<String>> {
        let conn = self.library.connection();
        if undo { creation_conflict(conn, edit) } else { recreation_conflict(conn, edit) }
    }

    /// [`Self::set_smart_list`], keeping the rule it replaced for Undo
    /// (#500).
    pub fn set_smart_list_with_undo(&mut self, id: &str, smart_list: &str) -> Result<(Changed, PlaylistEdit)> {
        self.playlist_edit(id, "SmartList", |writer| writer.set_smart_list(id, smart_list))
    }

    /// [`Self::set_playlist_artwork`], keeping the image reference it
    /// replaced for Undo (#500). The copied image file stays on Undo, as a
    /// track's artwork Undo leaves it.
    pub fn set_playlist_artwork_with_undo(
        &mut self,
        playlist: &str,
        image: Option<&Path>,
    ) -> Result<(Changed, PlaylistEdit)> {
        self.playlist_edit(playlist, "ImagePath", |writer| writer.set_playlist_artwork(playlist, image))
    }

    fn playlist_edit(
        &mut self,
        id: &str,
        column: &'static str,
        write: impl FnOnce(&mut Self) -> Result<Changed>,
    ) -> Result<(Changed, PlaylistEdit)> {
        let before = self.playlist_value(id, column)?;
        let changed = write(self)?;
        let after = self.playlist_value(id, column)?;
        Ok((changed, PlaylistEdit { id: id.to_owned(), column, before, after }))
    }

    fn playlist_value(&self, id: &str, column: &'static str) -> Result<Value> {
        if !WRITABLE_COLUMNS.contains(&column) {
            return Err(DbError::WriteRefused(format!("{column} is not writable")));
        }
        self.library.connection().query_row(
            &format!("SELECT `{column}` FROM djmdPlaylist WHERE ID = ?1 AND rb_local_deleted = 0"),
            params![id],
            |row| row.get(0),
        ).optional()?
            .ok_or_else(|| DbError::WriteRefused(format!("no playlist or folder {id}")))
    }

    /// Puts back the value a playlist had before `edit`. Refused with
    /// [`DbError::Conflict`], writing nothing, unless the playlist still
    /// holds the value the edit left (see [`Self::check_playlist_edit`]).
    pub fn undo_playlist_edit(&mut self, edit: &PlaylistEdit) -> Result<Changed> {
        self.check_playlist_edit(edit, true)?;
        self.touch_playlist(&edit.id, edit.column, &edit.before)
    }

    /// Writes `edit`'s value again after it was undone.
    pub fn redo_playlist_edit(&mut self, edit: &PlaylistEdit) -> Result<Changed> {
        self.check_playlist_edit(edit, false)?;
        self.touch_playlist(&edit.id, edit.column, &edit.after)
    }

    /// Whether the playlist holds what Undo (`undo`, the edit's `after`) or
    /// Redo (its `before`) expects, compared by SQL `IS`; anything else was
    /// written since outside the history and is kept, as a
    /// [`DbError::Conflict`] (#506).
    pub fn check_playlist_edit(&self, edit: &PlaylistEdit, undo: bool) -> Result<()> {
        if !WRITABLE_COLUMNS.contains(&edit.column) {
            return Err(DbError::WriteRefused(format!("{} is not writable", edit.column)));
        }
        let expected = if undo { &edit.after } else { &edit.before };
        let same: Option<bool> = self.library.connection().query_row(
            &format!("SELECT (`{}` IS ?2) FROM djmdPlaylist WHERE ID = ?1 AND rb_local_deleted = 0", edit.column),
            params![edit.id, expected],
            |row| row.get(0),
        ).optional()?;
        let what = if edit.column == "SmartList" { "rule" } else { "artwork" };
        match same {
            Some(true) => Ok(()),
            Some(false) => Err(DbError::Conflict(format!("the playlist's {what} has changed since"))),
            None => Err(DbError::Conflict("the playlist is no longer there".to_owned())),
        }
    }

    /// Renames a playlist or folder.
    pub fn rename(&mut self, id: &str, name: &str) -> Result<Changed> {
        self.touch_playlist(id, "Name", &Value::Text(name.to_owned()))
    }

    /// Renames a playlist or folder and retains the old value for undo.
    pub fn rename_with_undo(&mut self, id: &str, name: &str) -> Result<(Changed, PlaylistRename)> {
        let before = self.library.connection().query_row(
            "SELECT Name FROM djmdPlaylist WHERE ID = ?1 AND rb_local_deleted = 0",
            params![id],
            |row| row.get::<_, String>(0),
        )?;
        let changed = self.rename(id, name)?;
        Ok((changed, PlaylistRename { id: id.to_owned(), before, after: name.to_owned() }))
    }

    /// Gives a playlist back its old name, refused as a
    /// [`DbError::Conflict`] unless it still has the name the rename gave.
    pub fn undo_rename(&mut self, edit: &PlaylistRename) -> Result<Changed> {
        self.check_rename(edit, true)?;
        self.rename(&edit.id, &edit.before)
    }

    pub fn redo_rename(&mut self, edit: &PlaylistRename) -> Result<Changed> {
        self.check_rename(edit, false)?;
        self.rename(&edit.id, &edit.after)
    }

    fn check_rename(&self, edit: &PlaylistRename, undo: bool) -> Result<()> {
        let expected = if undo { &edit.after } else { &edit.before };
        let name: Option<Option<String>> = self.library.connection().query_row(
            "SELECT Name FROM djmdPlaylist WHERE ID = ?1 AND rb_local_deleted = 0",
            params![edit.id],
            |row| row.get(0),
        ).optional()?;
        match name {
            None => Err(DbError::Conflict("the playlist is no longer there".to_owned())),
            Some(name) if name.as_deref().unwrap_or("") == expected => Ok(()),
            Some(_) => Err(DbError::Conflict("the playlist has been renamed since".to_owned())),
        }
    }

    /// Moves a playlist or folder under a new parent.
    ///
    /// `index` is the place to take among the parent's children, counted once
    /// the node has been lifted out of wherever it was; `None` appends, which
    /// is where a node with no say in the matter goes.
    ///
    /// The whole sibling run has its `Seq` rewritten rather than the moved
    /// node alone: `Seq` is the order rekordbox reads the tree in, and
    /// inserting between two neighbours has no number to use unless the rest
    /// are renumbered around it.
    pub fn move_to(&mut self, id: &str, parent: &str, index: Option<usize>) -> Result<Changed> {
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if parent != ROOT && !node_exists(&tx, parent)? {
            return Err(DbError::WriteRefused(format!("no playlist or folder {parent}")));
        }
        if parent == id || is_descendant(&tx, parent, id)? {
            // Reparenting a folder under itself detaches the whole subtree from
            // the tree and it is never seen again.
            return Err(DbError::WriteRefused(
                "that would put a folder inside itself".to_owned(),
            ));
        }
        // The parent's children as they stand, without the one being moved —
        // which may already be one of them, when this is a reorder rather
        // than a reparenting.
        let mut stmt = tx.prepare(
            "SELECT ID FROM djmdPlaylist
             WHERE ParentID = ?1 AND rb_local_deleted = 0 AND ID <> ?2
             ORDER BY Seq, ID",
        )?;
        let mut order: Vec<String> = stmt
            .query_map(params![parent, id], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?;
        drop(stmt);
        let at = index.unwrap_or(order.len()).min(order.len());
        order.insert(at, id.to_owned());

        let mut rows = 0;
        let mut usn = 0;
        for (seq, node) in order.iter().enumerate() {
            usn = next_usn(&tx)?;
            let seq = i64::try_from(seq).unwrap_or(i64::MAX);
            rows += tx.execute(
                "UPDATE djmdPlaylist SET ParentID = ?1, Seq = ?2, rb_local_usn = ?3, updated_at = ?4
                 WHERE ID = ?5 AND rb_local_deleted = 0",
                params![parent, seq, usn, stamp, node],
            )?;
        }
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    /// Moves a playlist or folder and retains both exact tree positions.
    pub fn move_with_undo(
        &mut self,
        id: &str,
        parent: &str,
        index: Option<usize>,
    ) -> Result<(Changed, PlaylistMove)> {
        let (before_parent, before_index) = self.playlist_position(id)?;
        let changed = self.move_to(id, parent, index)?;
        let (after_parent, after_index) = self.playlist_position(id)?;
        Ok((changed, PlaylistMove {
            id: id.to_owned(), before_parent, before_index, after_parent, after_index,
        }))
    }

    /// Moves a playlist back where it was, refused as a
    /// [`DbError::Conflict`] unless it is still where the move put it: a
    /// move rewrites the order of its siblings, so one moved, made or
    /// deleted there since would be put out of the place it has now.
    pub fn undo_move(&mut self, edit: &PlaylistMove) -> Result<Changed> {
        self.check_move(edit, true)?;
        self.move_to(&edit.id, &edit.before_parent, Some(edit.before_index))
    }

    pub fn redo_move(&mut self, edit: &PlaylistMove) -> Result<Changed> {
        self.check_move(edit, false)?;
        self.move_to(&edit.id, &edit.after_parent, Some(edit.after_index))
    }

    fn check_move(&self, edit: &PlaylistMove, undo: bool) -> Result<()> {
        let expected = if undo {
            (edit.after_parent.as_str(), edit.after_index)
        } else {
            (edit.before_parent.as_str(), edit.before_index)
        };
        if !node_exists(self.library.connection(), &edit.id)? {
            return Err(DbError::Conflict("the playlist is no longer there".to_owned()));
        }
        let (parent, index) = self.playlist_position(&edit.id)?;
        if parent != expected.0 {
            Err(DbError::Conflict("the playlist has been moved since".to_owned()))
        } else if index != expected.1 {
            Err(DbError::Conflict("the playlists beside it have changed since".to_owned()))
        } else {
            Ok(())
        }
    }

    /// Sort Items: puts the direct children of a folder, or of the top of
    /// the tree (`ROOT`), in the order `compare` gives their names, and keeps
    /// both orders for undo.
    ///
    /// rekordbox sorts one level, playlists and folders together, and
    /// writes the whole new order in one go [OBS static, rekordbox 7.2.19
    /// macOS arm64: `browse::TreeViewer::treeMessageSortItem` @0x10156621c
    /// sorts the folder item's sub-items with `PlaylistItemSorter`, which
    /// compares names only, then hands every child's id in the new order to
    /// `renumberListOrder`]. The comparison is the caller's, so the
    /// collation stays with the index (`rbl_index::collate`). Names that
    /// compare equal keep the order they had [ASSUME: rekordbox's
    /// `std::sort` leaves them in no particular order].
    ///
    /// All of it is one transaction: a failure part way leaves the old order.
    /// A folder already in order is not written, and its edit is empty.
    pub fn sort_children_with_undo(
        &mut self,
        parent: &str,
        mut compare: impl FnMut(&str, &str) -> std::cmp::Ordering,
    ) -> Result<(Changed, PlaylistSort)> {
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        refuse_unless_folder(&tx, parent)?;
        let mut stmt = tx.prepare(
            "SELECT ID, COALESCE(Name, '') FROM djmdPlaylist
             WHERE ParentID = ?1 AND rb_local_deleted = 0
             ORDER BY Seq, ID",
        )?;
        let children: Vec<(String, String)> = stmt
            .query_map(params![parent], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        drop(stmt);
        let before: Vec<String> = children.iter().map(|(id, _)| id.clone()).collect();
        let mut sorted = children;
        // Stable: equal names keep their places.
        sorted.sort_by(|(_, a), (_, b)| compare(a, b));
        let after: Vec<String> = sorted.into_iter().map(|(id, _)| id).collect();
        let edit = PlaylistSort { parent: parent.to_owned(), before, after };
        if edit.is_empty() {
            return Ok((Changed { rows: 0, usn: 0 }, edit));
        }
        let changed = write_child_order(&tx, parent, &edit.after, &stamp)?;
        tx.commit()?;
        Ok((changed, edit))
    }

    /// Puts a sorted folder back in the order it had.
    pub fn undo_sort(&mut self, edit: &PlaylistSort) -> Result<Changed> {
        self.set_child_order(&edit.parent, &edit.before)
    }

    /// Sorts the folder again, to the order the sort gave it.
    pub fn redo_sort(&mut self, edit: &PlaylistSort) -> Result<Changed> {
        self.set_child_order(&edit.parent, &edit.after)
    }

    /// Writes `order` as the order of `parent`'s children. Refused, with
    /// nothing written, unless `order` is exactly the children `parent` has
    /// now: a playlist made, moved or deleted since would otherwise be lost
    /// from the tree or given a place it no longer has.
    fn set_child_order(&mut self, parent: &str, order: &[String]) -> Result<Changed> {
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        refuse_unless_folder(&tx, parent)?;
        let mut stmt = tx.prepare(
            "SELECT ID FROM djmdPlaylist WHERE ParentID = ?1 AND rb_local_deleted = 0",
        )?;
        let mut live: Vec<String> = stmt
            .query_map(params![parent], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?;
        drop(stmt);
        let mut wanted = order.to_vec();
        live.sort();
        wanted.sort();
        if live != wanted {
            return Err(DbError::Conflict(
                "the folder's playlists have changed since it was sorted".to_owned(),
            ));
        }
        let changed = write_child_order(&tx, parent, order, &stamp)?;
        tx.commit()?;
        Ok(changed)
    }

    /// The live children of `parent`, in tree order.
    fn child_ids(&self, parent: &str) -> Result<Vec<String>> {
        let mut statement = self.library.connection().prepare(
            "SELECT ID FROM djmdPlaylist WHERE ParentID = ?1 AND rb_local_deleted = 0 ORDER BY Seq, ID",
        )?;
        let ids = statement
            .query_map(params![parent], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(ids)
    }

    fn playlist_position(&self, id: &str) -> Result<(String, usize)> {
        let conn = self.library.connection();
        let parent = conn.query_row(
            "SELECT ParentID FROM djmdPlaylist WHERE ID = ?1 AND rb_local_deleted = 0",
            params![id],
            |row| row.get::<_, String>(0),
        )?;
        let mut statement = conn.prepare(
            "SELECT ID FROM djmdPlaylist WHERE ParentID = ?1 AND rb_local_deleted = 0 ORDER BY Seq, ID",
        )?;
        let siblings: Vec<String> = statement
            .query_map(params![parent], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let index = siblings.iter().position(|sibling| sibling == id)
            .ok_or_else(|| DbError::WriteRefused(format!("no playlist or folder {id}")))?;
        Ok((parent, index))
    }

    /// Soft-deletes a playlist or folder, everything inside it, and every
    /// membership that pointed at it.
    ///
    /// Never `DELETE`: rekordbox's own sync relies on the tombstone.
    pub fn delete_playlist(&mut self, id: &str) -> Result<Changed> {
        self.delete_playlist_with_undo(id).map(|(changed, _)| changed)
    }

    /// Deletes a playlist and returns the exact rows needed to undo it.
    pub fn delete_playlist_with_undo(&mut self, id: &str) -> Result<(Changed, PlaylistDeletion)> {
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (changed, deletion) = tombstone_subtree(&tx, id, &stamp)?;
        set_counter(&tx, changed.usn)?;
        tx.commit()?;
        Ok((changed, deletion))
    }

    /// Deletes only the confirmed local root children and their confirmed
    /// descendants, in one transaction and one existing deletion history.
    /// A new root sibling is left alone; a changed subtree refuses atomically.
    pub fn delete_playlist_children_with_undo(
        &mut self, roots: &[String], expected: &[String],
    ) -> Result<(Changed, PlaylistDeletion)> {
        if roots.is_empty() && expected.is_empty() {
            return Ok((Changed { rows: 0, usn: 0 }, PlaylistDeletion::default()));
        }
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        validate_heading_forest(&tx, roots, expected)?;
        let mut all = PlaylistDeletion { heading_roots: roots.to_vec(), ..PlaylistDeletion::default() };
        let mut changed = Changed { rows: 0, usn: 0 };
        for root in roots {
            let (part, deletion) = tombstone_subtree(&tx, root, &stamp)?;
            changed.rows += part.rows;
            changed.usn = part.usn;
            all.playlist_ids.extend(deletion.playlist_ids);
            all.membership_ids.extend(deletion.membership_ids);
        }
        set_counter(&tx, changed.usn)?;
        tx.commit()?;
        Ok((changed, all))
    }

    /// Restores exactly the rows made into tombstones by a deletion.
    pub fn restore_playlist(&mut self, deletion: &PlaylistDeletion) -> Result<Changed> {
        self.set_playlist_deletion(deletion, false)
    }

    /// Reapplies a deletion after it has been undone.
    pub fn redo_playlist_deletion(&mut self, deletion: &PlaylistDeletion) -> Result<Changed> {
        self.set_playlist_deletion(deletion, true)
    }

    fn set_playlist_deletion(&mut self, deletion: &PlaylistDeletion, deleted: bool) -> Result<Changed> {
        if deletion.is_empty() {
            return Err(DbError::WriteRefused("empty playlist deletion history".to_owned()));
        }
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let from = i64::from(!deleted);
        let to = i64::from(deleted);
        let mut rows = 0;
        let mut usn = 0;

        if deleted && !deletion.heading_roots.is_empty() {
            validate_heading_forest(&tx, &deletion.heading_roots, &deletion.playlist_ids)?;
            let expected: std::collections::HashSet<_> = deletion.membership_ids.iter().cloned().collect();
            let mut actual = std::collections::HashSet::new();
            for playlist in &deletion.playlist_ids {
                actual.extend(live_members(&tx, playlist)?);
            }
            if actual != expected {
                return Err(DbError::Conflict("the confirmed playlist tracks have changed".into()));
            }
        }

        // Foreign-key order even though the reference schema does not enforce
        // it: children disappear first and return only after their playlist.
        if deleted {
            for id in &deletion.membership_ids {
                usn = next_usn(&tx)?;
                let changed = tx.execute(
                    "UPDATE djmdSongPlaylist SET rb_local_deleted = ?1, rb_local_usn = ?2,
                        updated_at = ?3 WHERE ID = ?4 AND rb_local_deleted = ?5",
                    params![to, usn, stamp, id, from],
                )?;
                if changed != 1 {
                    return Err(DbError::Conflict("the playlist has changed since".to_owned()));
                }
                rows += changed;
            }
            for id in &deletion.playlist_ids {
                usn = next_usn(&tx)?;
                let changed = tx.execute(
                    "UPDATE djmdPlaylist SET rb_local_deleted = ?1, rb_local_usn = ?2,
                        updated_at = ?3 WHERE ID = ?4 AND rb_local_deleted = ?5",
                    params![to, usn, stamp, id, from],
                )?;
                if changed != 1 {
                    return Err(DbError::Conflict("the playlist has changed since".to_owned()));
                }
                rows += changed;
            }
        } else {
            for id in &deletion.playlist_ids {
                usn = next_usn(&tx)?;
                let changed = tx.execute(
                    "UPDATE djmdPlaylist SET rb_local_deleted = ?1, rb_local_usn = ?2,
                        updated_at = ?3 WHERE ID = ?4 AND rb_local_deleted = ?5",
                    params![to, usn, stamp, id, from],
                )?;
                if changed != 1 {
                    return Err(DbError::Conflict("the playlist has changed since".to_owned()));
                }
                rows += changed;
            }
            for id in &deletion.membership_ids {
                usn = next_usn(&tx)?;
                let changed = tx.execute(
                    "UPDATE djmdSongPlaylist SET rb_local_deleted = ?1, rb_local_usn = ?2,
                        updated_at = ?3 WHERE ID = ?4 AND rb_local_deleted = ?5",
                    params![to, usn, stamp, id, from],
                )?;
                if changed != 1 {
                    return Err(DbError::Conflict("the playlist has changed since".to_owned()));
                }
                rows += changed;
            }
        }
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    // ------------------------------------------------------------ membership

    /// Appends tracks to a playlist, skipping any already in it.
    ///
    /// `TrackNo` stays contiguous from 1, which is true of every playlist in
    /// the reference library.
    pub fn add_tracks(&mut self, playlist: &str, contents: &[String]) -> Result<Changed> {
        self.add_tracks_allowing(playlist, contents, false)
    }

    /// [`Writer::add_tracks`], with the choice of what a track already in the
    /// playlist does: left out when `allow_duplicates` is false, added again
    /// on the end when it is true.
    pub fn add_tracks_allowing(&mut self, playlist: &str, contents: &[String], allow_duplicates: bool) -> Result<Changed> {
        self.prepare()?;
        let stamp = time::now();
        let mut ids: Vec<(String, String)> = Vec::with_capacity(contents.len());
        for _ in contents {
            ids.push((self.rng.uuid4(), self.rng.uuid4()));
        }

        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !node_exists(&tx, playlist)? {
            return Err(DbError::WriteRefused(format!("no playlist {playlist}")));
        }
        refuse_if_smart(&tx, playlist)?;
        let mut track_no: i64 = tx.query_row(
            "SELECT COALESCE(MAX(TrackNo), 0) FROM djmdSongPlaylist
             WHERE PlaylistID = ?1 AND rb_local_deleted = 0",
            params![playlist],
            |r| r.get(0),
        )?;

        // The playlist's members, read once: a lookup per dropped track scans
        // the whole membership table, which takes minutes for a few hundred.
        let mut members: std::collections::HashSet<String> = {
            let mut stmt = tx.prepare(
                "SELECT ContentID FROM djmdSongPlaylist
                 WHERE PlaylistID = ?1 AND rb_local_deleted = 0",
            )?;
            let found = stmt
                .query_map(params![playlist], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<_>>()?;
            found
        };

        let mut rows = 0;
        let mut usn = 0;
        for (content, (row_id, uuid)) in contents.iter().zip(ids) {
            let live: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM djmdContent WHERE ID = ?1 AND rb_local_deleted = 0)",
                params![content],
                |r| r.get(0),
            )?;
            if !live {
                return Err(DbError::Conflict(format!("track {content} is no longer in the collection")));
            }
            if !members.insert(content.clone()) && !allow_duplicates {
                continue;
            }
            track_no += 1;
            // `next_usn` scans every sync table, so it is read once and
            // counted up from there: this loop is the only writer.
            usn = if rows == 0 { next_usn(&tx)? } else { usn + 1 };
            rows += tx.execute(
                "INSERT INTO djmdSongPlaylist
                    (ID, PlaylistID, ContentID, TrackNo, UUID,
                     rb_data_status, rb_local_data_status, rb_local_deleted, rb_local_synced,
                     usn, rb_local_usn, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 0, 0, 0, 0, NULL, ?6, ?7, ?7)",
                params![row_id, playlist, content, track_no, uuid, usn, stamp],
            )?;
        }
        if rows > 0 {
            set_counter(&tx, usn)?;
        }
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    /// The live playlist, folder or intelligent playlist under `parent` named
    /// exactly `name`, if there is one.
    pub fn child_named(&self, parent: &str, name: &str) -> Result<Option<String>> {
        Ok(self.library.connection().query_row(
            "SELECT ID FROM djmdPlaylist
             WHERE ParentID = ?1 AND Name = ?2 AND rb_local_deleted = 0
             ORDER BY Seq, ID LIMIT 1",
            params![parent, name],
            |r| r.get::<_, String>(0),
        ).optional()?)
    }

    /// A folder from disk dropped onto the playlist tree: one playlist named
    /// after it, holding every audio file found under it.
    ///
    /// What rekordbox 7.2.19 does for a folder dropped onto the Playlists root
    /// or a playlist folder (`TreeViewer::treeMessageImportExternalFoldersToList`)
    /// [OBS, static]: nothing at all when the folder holds no file it plays;
    /// otherwise a playlist under the drop target named after the folder, its
    /// subfolders flattened into it rather than made into playlists of their
    /// own, with new files imported and files already in the library reused.
    ///
    /// `files` is the folder's contents in the order they belong in the
    /// playlist (see [`crate::import::audio_files_in`]).
    ///
    /// A sibling with the same name is the one question rekordbox asks
    /// ("One or several lists with the same name already exist. Do you want
    /// to replace them with the one you're importing?",
    /// `TreeViewer::showReplaceListAlert`). rbxport lets Preferences answer it
    /// ahead (#355), so `clash` says what a same-named sibling does:
    /// [`FolderClash::Ask`] writes nothing and hands the clash back in
    /// [`FolderPlaylist::conflict`] for the caller to call again with the
    /// answer; [`FolderClash::Replace`] replaces that sibling (and only that
    /// one: a different id still comes back as a conflict);
    /// [`FolderClash::Copy`] leaves the sibling alone and names the new list
    /// as [`device_import_name`] does, `"<name> (1)"`, `"<name> (2)"`, …,
    /// reported in [`FolderPlaylist::renamed`].
    ///
    /// Everything (the new tracks, the deletion of a replaced list, the new
    /// playlist, its place and its members) is one transaction: a failure
    /// partway leaves the library, and a list being replaced, as they were.
    ///
    /// `at` is where the playlist goes among `parent`'s children; `None`
    /// means the end, as for a drop onto the middle of a folder row. Every
    /// folder of one drop goes to the same index, so pass each call the
    /// [`FolderPlaylist::at`] the previous one returned. rekordbox does the
    /// same [OBS rekordbox 7.2.19 static]: `treeMessageImportExternalFoldersToList`
    /// (0x1015677ec) reads the drop's insert index once and passes it to
    /// `createTargetList` for every folder; `rekordboxDBController::createNewList`
    /// (0x1017e6808) appends with `insertPlaylist` (seq one past
    /// `getPlaylistFolderSeqMax`) and then `movePlaylist`s the new list to that
    /// index whenever its seq is not below it. So a later folder lands before an earlier one: two
    /// folders `A`, `B` end up `B`, `A`. Replacing a clash that sat before the
    /// index takes one off it (`checkSameNameList` 0x10155d5a8, @0x10155d748..0x10155d75c),
    /// and that lower index holds for the rest of the drop.
    pub fn import_folder_as_playlist(
        &mut self,
        name: &str,
        parent: &str,
        files: &[PathBuf],
        clash: FolderClash<'_>,
        at: Option<usize>,
    ) -> Result<FolderPlaylist> {
        if files.is_empty() {
            return Ok(FolderPlaylist { at, ..FolderPlaylist::default() });
        }
        let mut outcome = FolderPlaylist::default();
        let existing = self.child_named(parent, name)?;
        let replacing = match (&existing, clash) {
            // No clash, or a copy that leaves the clash where it is.
            (None, _) | (Some(_), FolderClash::Copy) => None,
            (Some(found), FolderClash::Replace(id)) if found == id => Some(found.clone()),
            (Some(found), _) => {
                outcome.conflict = Some(found.clone());
                outcome.at = Some(match at {
                    Some(at) => at,
                    None => self.child_ids(parent)?.len(),
                });
                return Ok(outcome);
            }
        };

        let paths: Vec<PathBuf> = files.iter().map(|p| normalized(p)).collect();
        let tags = read_tags_parallel(&paths);
        let stored_paths = import_paths(&self.library, &paths);
        self.prepare()?;
        let id = self.unused_id("djmdPlaylist")?;
        let uuid = self.rng.uuid4();
        let stamp = time::now();
        let rows: Vec<(String, String)> = paths.iter()
            .map(|_| (self.rng.uuid4(), self.rng.uuid4())).collect();

        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if parent != ROOT && !node_exists(&tx, parent)? {
            return Err(DbError::WriteRefused(format!("no playlist or folder {parent}")));
        }
        let siblings = |tx: &Connection| -> Result<Vec<(String, String)>> {
            let mut stmt = tx.prepare(
                "SELECT ID, COALESCE(Name, '') FROM djmdPlaylist
                 WHERE ParentID = ?1 AND rb_local_deleted = 0 ORDER BY Seq, ID",
            )?;
            let found = stmt.query_map(params![parent], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(found)
        };
        let mut at = match at {
            Some(at) => at,
            None => siblings(&tx)?.len(),
        };
        let mut displaced = None;
        if let Some(old) = &replacing {
            let place = siblings(&tx)?.iter().position(|(sibling, _)| sibling == old)
                .ok_or_else(|| DbError::WriteRefused(format!("no playlist or folder {old}")))?;
            let before = children_with_seq(&tx, parent)?;
            let (_, deletion) = tombstone_subtree(&tx, old, &stamp)?;
            outcome.replaced = Some(ReplacedList {
                lists: deletion.playlist_ids.len(),
                tracks: deletion.membership_ids.len(),
            });
            displaced = Some((before, deletion));
            if place < at {
                at -= 1;
            }
        }
        let names: Vec<String> = siblings(&tx)?.into_iter().map(|(_, name)| name).collect();
        let list_name = device_import_name(name, &names);
        if list_name != name {
            outcome.renamed = Some(list_name.clone());
        }
        outcome.at = Some(at);

        // `insert_files` counts its own USNs up from one `next_usn` read; the
        // playlist rows below start past them.
        let (imported, _) = insert_files(&tx, &mut self.rng, &paths, &stored_paths, tags, &stamp)?;
        let mut members = Vec::with_capacity(paths.len());
        for (file, imported) in paths.iter().zip(imported) {
            match imported {
                ImportOutcome::Existing(content) => {
                    outcome.existing.push(content.clone());
                    members.push(content);
                }
                ImportOutcome::Added(content) => {
                    outcome.imported.push((content.clone(), file.clone()));
                    members.push(content);
                }
                ImportOutcome::Refused(reason) => {
                    outcome.skipped.push(skipped_file(file, &reason));
                }
            }
        }

        // As `create_playlist` then `move_to`: appended one past the last
        // `Seq`, and the whole run renumbered only when that is not `at`.
        let seq: i64 = tx.query_row(
            "SELECT COALESCE(MAX(Seq), -1) + 1 FROM djmdPlaylist
             WHERE ParentID = ?1 AND rb_local_deleted = 0",
            params![parent],
            |r| r.get(0),
        )?;
        // `next_usn` scans every sync table, so it is read once here, after
        // `insert_files` and any tombstones, and counted up for each row
        // below, as `add_tracks` does.
        let mut usn = next_usn(&tx)?;
        let bump = |usn: i64| -> Result<i64> {
            usn.checked_add(1)
                .ok_or_else(|| DbError::WriteRefused("local update counter overflow".into()))
        };
        tx.execute(
            "INSERT INTO djmdPlaylist
                (ID, Seq, Name, ImagePath, Attribute, ParentID, SmartList, UUID,
                 rb_data_status, rb_local_data_status, rb_local_deleted, rb_local_synced,
                 usn, rb_local_usn, created_at, updated_at)
             VALUES (?1, ?2, ?3, NULL, ?4, ?5, NULL, ?6, 0, 0, 0, 0, NULL, ?7, ?8, ?8)",
            params![id, seq, list_name, ATTRIBUTE_PLAYLIST, parent, uuid, usn, stamp],
        )?;
        let mut order: Vec<String> = siblings(&tx)?.into_iter().map(|(sibling, _)| sibling).collect();
        if order.iter().position(|sibling| *sibling == id) != Some(at) {
            order.retain(|sibling| *sibling != id);
            order.insert(at.min(order.len()), id.clone());
            for (seq, node) in order.iter().enumerate() {
                usn = bump(usn)?;
                let seq = i64::try_from(seq).unwrap_or(i64::MAX);
                tx.execute(
                    "UPDATE djmdPlaylist SET Seq = ?1, rb_local_usn = ?2, updated_at = ?3
                     WHERE ID = ?4 AND rb_local_deleted = 0",
                    params![seq, usn, stamp, node],
                )?;
            }
        }

        // A file listed twice (two paths to one track) is a member once, as
        // `add_tracks` leaves it.
        let mut seen = std::collections::HashSet::new();
        let mut track_no = 0_i64;
        let mut written = Vec::with_capacity(members.len());
        for (content, (row_id, row_uuid)) in members.iter().zip(rows) {
            if !seen.insert(content.as_str()) {
                continue;
            }
            track_no += 1;
            written.push(row_id.clone());
            usn = bump(usn)?;
            tx.execute(
                "INSERT INTO djmdSongPlaylist
                    (ID, PlaylistID, ContentID, TrackNo, UUID,
                     rb_data_status, rb_local_data_status, rb_local_deleted, rb_local_synced,
                     usn, rb_local_usn, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 0, 0, 0, 0, NULL, ?6, ?7, ?7)",
                params![row_id, id, content, track_no, row_uuid, usn, stamp],
            )?;
        }
        if let Some((before, replaced)) = displaced {
            outcome.replacement = Some(ListReplacement {
                parent: parent.to_owned(),
                replaced,
                playlist: id.clone(),
                members: written,
                before,
                after: children_with_seq(&tx, parent)?,
            });
        }
        set_counter(&tx, usn)?;
        tx.commit()?;
        self.import_covers(outcome.imported.iter().map(|(content, _)| content.as_str()));
        outcome.playlist = Some(id);
        Ok(outcome)
    }

    /// Undoes a folder-drop Replace existing in one transaction: the playlist
    /// it made and that playlist's memberships become tombstones again, and
    /// the replaced list comes back with exactly the rows its deletion
    /// tombstoned, in its old place among the siblings it had.
    ///
    /// Siblings added or removed under the parent since then (the drop's
    /// other folders, a playlist made later) stay as they are, in their
    /// current order. When the parent holds exactly the siblings it had, each
    /// gets back the `Seq` it had.
    ///
    /// Refuses, writing nothing, only when the rows themselves changed: the
    /// new playlist moved, deleted or given other tracks, or a replaced row
    /// no longer a tombstone.
    pub fn undo_replacement(&mut self, edit: &ListReplacement) -> Result<Changed> {
        self.set_replacement(edit, true)
    }

    /// Applies a replacement again after [`Writer::undo_replacement`], with
    /// the same rows, under the same conditions: the new playlist goes back
    /// in its place among the siblings it had after the replacement.
    pub fn redo_replacement(&mut self, edit: &ListReplacement) -> Result<Changed> {
        self.set_replacement(edit, false)
    }

    fn set_replacement(&mut self, edit: &ListReplacement, undo: bool) -> Result<Changed> {
        let refused = || DbError::Conflict("the playlists have changed since".to_owned());
        let root = edit.replaced.playlist_ids.first().ok_or_else(refused)?;
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // What leaves the parent's run and what comes back into it, and the
        // run that recorded where the returning one belongs.
        let (leaving, entering, recorded) = if undo {
            (&edit.playlist, root, &edit.before)
        } else {
            (root, &edit.playlist, &edit.after)
        };
        let current = children_with_seq(&tx, &edit.parent)?;
        if !current.iter().any(|(id, _)| id == leaving)
            || current.iter().any(|(id, _)| id == entering)
        {
            return Err(refused());
        }
        // What is about to become a tombstone must hold nothing more than
        // the history knows of, or a live row would be left under a deleted
        // list.
        if undo {
            if live_members(&tx, &edit.playlist)? != edit.members {
                return Err(refused());
            }
        } else if !live_subtree_is(&tx, &edit.replaced)? {
            return Err(refused());
        }
        let staying: Vec<String> = current.iter()
            .filter(|(id, _)| id != leaving)
            .map(|(id, _)| id.clone())
            .collect();
        let order = place_among(staying, entering, recorded);
        // The recorded `Seq`s, gaps and all, when the run is back to the
        // recorded one; otherwise each row's index in the new order.
        let target: Vec<(String, Option<i64>)> =
            if order.iter().eq(recorded.iter().map(|(id, _)| id)) {
                recorded.clone()
            } else {
                order.into_iter().enumerate()
                    .map(|(seq, id)| (id, Some(i64::try_from(seq).unwrap_or(i64::MAX))))
                    .collect()
            };

        let mut rows = 0;
        let mut usn = 0;
        let mut flip = |table: &str, ids: &[String], deleted: bool| -> Result<()> {
            for id in ids {
                usn = next_usn(&tx)?;
                let changed = tx.execute(
                    &format!(
                        "UPDATE {table} SET rb_local_deleted = ?1, rb_local_usn = ?2, updated_at = ?3
                         WHERE ID = ?4 AND rb_local_deleted = ?5"
                    ),
                    params![i64::from(deleted), usn, stamp, id, i64::from(!deleted)],
                )?;
                if changed != 1 {
                    return Err(refused());
                }
                rows += changed;
            }
            Ok(())
        };
        // Foreign-key order, as a deletion and its undo: memberships go
        // before their list and come back after it.
        let made = std::slice::from_ref(&edit.playlist);
        if undo {
            flip("djmdSongPlaylist", &edit.members, true)?;
            flip("djmdPlaylist", made, true)?;
            flip("djmdPlaylist", &edit.replaced.playlist_ids, false)?;
            flip("djmdSongPlaylist", &edit.replaced.membership_ids, false)?;
        } else {
            flip("djmdSongPlaylist", &edit.replaced.membership_ids, true)?;
            flip("djmdPlaylist", &edit.replaced.playlist_ids, true)?;
            flip("djmdPlaylist", made, false)?;
            flip("djmdSongPlaylist", &edit.members, false)?;
        }
        // Only rows whose `Seq` moves are written.
        let live: std::collections::HashMap<String, Option<i64>> =
            children_with_seq(&tx, &edit.parent)?.into_iter().collect();
        for (id, seq) in &target {
            if live.get(id) == Some(seq) {
                continue;
            }
            usn = next_usn(&tx)?;
            rows += tx.execute(
                "UPDATE djmdPlaylist SET Seq = ?1, rb_local_usn = ?2, updated_at = ?3
                 WHERE ID = ?4 AND ParentID = ?5 AND rb_local_deleted = 0",
                params![seq, usn, stamp, id, edit.parent],
            )?;
        }
        if children_with_seq(&tx, &edit.parent)? != target {
            return Err(refused());
        }
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    /// Makes a playlist hold exactly `contents`, in that order, the first of a
    /// repeated track counting: the current members are soft-deleted and the
    /// new ones written with `TrackNo` 1..N, all in one transaction, so a
    /// refusal or error partway leaves the old members and order as they were.
    /// Writes nothing when the playlist already holds exactly these. Refuses an
    /// intelligent playlist, a folder, and a track not in the library.
    /// `rows` is the membership rows written for the new members.
    pub fn set_tracks(&mut self, playlist: &str, contents: &[String]) -> Result<Changed> {
        self.set_tracks_with_undo(playlist, contents).map(|(changed, _)| changed)
    }

    /// [`Writer::set_tracks`], also answering the exact rows it tombstoned
    /// and wrote, for Undo (#501). `None` when it wrote nothing.
    pub fn set_tracks_with_undo(
        &mut self,
        playlist: &str,
        contents: &[String],
    ) -> Result<(Changed, Option<MembershipReplacement>)> {
        let mut seen = std::collections::HashSet::new();
        let wanted: Vec<&String> = contents.iter().filter(|c| seen.insert(c.as_str())).collect();
        self.prepare()?;
        let stamp = time::now();
        let mut ids: Vec<(String, String)> = Vec::with_capacity(wanted.len());
        for _ in &wanted {
            ids.push((self.rng.uuid4(), self.rng.uuid4()));
        }

        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let attribute: Option<i64> = tx
            .query_row(
                "SELECT Attribute FROM djmdPlaylist WHERE ID = ?1 AND rb_local_deleted = 0",
                params![playlist],
                |r| r.get(0),
            )
            .optional()?;
        match attribute {
            None => return Err(DbError::WriteRefused(format!("no playlist {playlist}"))),
            Some(ATTRIBUTE_FOLDER) => {
                return Err(DbError::WriteRefused(format!("{playlist} is a folder, not a playlist")))
            }
            Some(_) => refuse_if_smart(&tx, playlist)?,
        }
        let current: Vec<(String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT ID, ContentID FROM djmdSongPlaylist
                 WHERE PlaylistID = ?1 AND rb_local_deleted = 0 ORDER BY TrackNo, ID",
            )?;
            let rows = stmt.query_map(params![playlist], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        if current.len() == wanted.len()
            && current.iter().zip(&wanted).all(|((_, have), want)| have == *want)
        {
            return Ok((Changed { rows: 0, usn: 0 }, None));
        }

        let mut usn = 0;
        for (row_id, _) in &current {
            usn = next_usn(&tx)?;
            tx.execute(
                "UPDATE djmdSongPlaylist SET rb_local_deleted = 1, rb_local_usn = ?1,
                    updated_at = ?2 WHERE ID = ?3",
                params![usn, stamp, row_id],
            )?;
        }
        let mut rows = 0;
        let mut after = Vec::with_capacity(wanted.len());
        for ((track_no, content), (row_id, uuid)) in (1_i64..).zip(&wanted).zip(ids) {
            // Checked here, after the old rows are gone, so a refusal is the
            // transaction rolling back, never a half-replaced playlist.
            if !content_exists(&tx, content)? {
                return Err(DbError::WriteRefused(format!("no track {content}")));
            }
            usn = next_usn(&tx)?;
            rows += tx.execute(
                "INSERT INTO djmdSongPlaylist
                    (ID, PlaylistID, ContentID, TrackNo, UUID,
                     rb_data_status, rb_local_data_status, rb_local_deleted, rb_local_synced,
                     usn, rb_local_usn, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 0, 0, 0, 0, NULL, ?6, ?7, ?7)",
                params![row_id, playlist, content, track_no, uuid, usn, stamp],
            )?;
            after.push(row_id);
        }
        set_counter(&tx, usn)?;
        tx.commit()?;
        let replacement = MembershipReplacement {
            playlist: playlist.to_owned(),
            before: current.into_iter().map(|(row_id, _)| row_id).collect(),
            after,
        };
        Ok((Changed { rows, usn }, Some(replacement)))
    }

    /// Undoes an XML or iTunes import's Replace existing (#501) in one
    /// transaction: in every playlist named, the rows the import wrote become
    /// tombstones again and the rows it tombstoned come back, numbered
    /// `TrackNo` 1..N in their old order. Tracks the import added stay in the
    /// collection, and lists it made stay where they are.
    ///
    /// Refuses with [`DbError::Conflict`], writing nothing, when any of those
    /// playlists no longer holds exactly the rows the import left in it, in
    /// that order, or a track a returning row names has left the collection.
    pub fn undo_membership_replacements(&mut self, edits: &[MembershipReplacement]) -> Result<Changed> {
        self.set_membership_replacements(edits, true)
    }

    /// Applies an import's replacements again after
    /// [`Writer::undo_membership_replacements`], with the same rows, under the
    /// same conditions.
    pub fn redo_membership_replacements(&mut self, edits: &[MembershipReplacement]) -> Result<Changed> {
        self.set_membership_replacements(edits, false)
    }

    fn set_membership_replacements(&mut self, edits: &[MembershipReplacement], undo: bool) -> Result<Changed> {
        if edits.is_empty() {
            return Err(DbError::WriteRefused("empty playlist replacement history".to_owned()));
        }
        let changed = || DbError::Conflict("the playlist's tracks have changed since".to_owned());
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Every playlist is checked before any is written.
        for edit in edits {
            let (leaving, entering) = if undo { (&edit.after, &edit.before) } else { (&edit.before, &edit.after) };
            if !node_exists(&tx, &edit.playlist)? || live_members(&tx, &edit.playlist)? != *leaving {
                return Err(changed());
            }
            for row in entering {
                let content: Option<String> = tx
                    .query_row(
                        "SELECT ContentID FROM djmdSongPlaylist
                         WHERE ID = ?1 AND PlaylistID = ?2 AND rb_local_deleted = 1",
                        params![row, edit.playlist],
                        |r| r.get(0),
                    )
                    .optional()?;
                let Some(content) = content else {
                    return Err(changed());
                };
                if !content_exists(&tx, &content)? {
                    return Err(DbError::Conflict("a track it held is no longer in the collection".to_owned()));
                }
            }
        }
        let mut rows = 0;
        let mut usn = 0;
        for edit in edits {
            let (leaving, entering) = if undo { (&edit.after, &edit.before) } else { (&edit.before, &edit.after) };
            for row in leaving {
                usn = next_usn(&tx)?;
                rows += tx.execute(
                    "UPDATE djmdSongPlaylist SET rb_local_deleted = 1, rb_local_usn = ?1, updated_at = ?2
                     WHERE ID = ?3 AND rb_local_deleted = 0",
                    params![usn, stamp, row],
                )?;
            }
            for (track_no, row) in (1_i64..).zip(entering) {
                usn = next_usn(&tx)?;
                rows += tx.execute(
                    "UPDATE djmdSongPlaylist SET rb_local_deleted = 0, TrackNo = ?1, rb_local_usn = ?2,
                        updated_at = ?3
                     WHERE ID = ?4 AND rb_local_deleted = 1",
                    params![track_no, usn, stamp, row],
                )?;
            }
            if live_members(&tx, &edit.playlist)? != *entering {
                return Err(changed());
            }
        }
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    // --------------------------------------------------------- device import

    /// Adds a playlist imported from a device's own library (a stick's
    /// playlist, such as a Tag List a player saved as one) as rekordbox's
    /// Import Playlist does, in one transaction: a new playlist at the end
    /// of the top level, named as on the device unless a playlist or folder
    /// there already has that name (see [`device_import_name`]), holding
    /// `contents` in the device's order. A track the device lists twice is
    /// added twice, as rekordbox adds it.
    ///
    /// `contents` are the collection's ids for the device's tracks; working
    /// out which collection track a device track is belongs to the caller.
    /// Every one must be a live track, or nothing is written.
    ///
    /// [static, rekordbox 7.2.11 macOS: the Import Playlist menu row
    /// (`FolderListTreeViewItem::clickEventWithRigthButton` @0x1016c7ab4,
    /// item -107) sends position -1, so `rekordboxDBController::createNewList`
    /// @0x101496cac appends: `Seq` is `getPlaylistFolderSeqMax` + 1, or 1 in
    /// an empty folder (`AppSyncDBController::insertPlaylist` @0x10090041c
    /// turns 0 into 1); `addTrackToPlaylistNotSupportedAllowed` @0x10149d280
    /// numbers the tracks from the playlist's count + 1 through
    /// `addMultiTracksToPlaylist` @0x1008df574, which inserts every id it
    /// is given.]
    pub fn import_device_playlist(&mut self, name: &str, contents: &[String]) -> Result<ImportedPlaylist> {
        let entries: Vec<DeviceEntry> = contents.iter().cloned().map(DeviceEntry::Track).collect();
        self.import_device_playlist_entries(name, &entries)
    }

    /// [`Self::import_device_playlist`] for entries some of which are files
    /// to add to the collection first, the copies rekordbox makes of the
    /// device tracks the collection lacks (`importFromDeviceThread::
    /// import_from_d_file_copy`, rekordbox 7.2.19 @0x1001daa68). The new
    /// tracks, the playlist and its entries are one transaction: a file that
    /// cannot be imported (unreadable, not audio) or a track that is gone
    /// refuses the whole import and nothing is written, so the caller can
    /// remove the copies it made. A file listed twice is added once and
    /// appears twice in the playlist; a file the collection already holds is
    /// used as it is.
    pub fn import_device_playlist_entries(&mut self, name: &str, entries: &[DeviceEntry]) -> Result<ImportedPlaylist> {
        self.import_device_playlist_with(name, entries, |_, _| Ok(()))
    }

    /// Lets the caller persist analysis recovery intent for the new rows
    /// before they become visible. A failed callback rolls back the import.
    pub fn import_device_playlist_with(
        &mut self,
        name: &str,
        entries: &[DeviceEntry],
        before_commit: impl FnOnce(&Connection, &[(String, PathBuf)]) -> Result<()>,
    ) -> Result<ImportedPlaylist> {
        let files: Vec<PathBuf> = entries
            .iter()
            .filter_map(|e| match e {
                DeviceEntry::File(path) => Some(normalized(path)),
                DeviceEntry::Track(_) => None,
            })
            .collect();
        let tags = read_tags_parallel(&files);
        let stored_paths = import_paths(&self.library, &files);
        self.prepare()?;
        let id = self.unused_id("djmdPlaylist")?;
        let uuid = self.rng.uuid4();
        let stamp = time::now();
        let mut rows: Vec<(String, String)> = Vec::with_capacity(entries.len());
        for _ in entries {
            rows.push((self.rng.uuid4(), self.rng.uuid4()));
        }

        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (outcomes, _) = insert_files(&tx, &mut self.rng, &files, &stored_paths, tags, &stamp)?;
        let mut added: Vec<(String, PathBuf)> = Vec::new();
        let mut reused = Vec::new();
        let mut made = outcomes.into_iter().zip(&files);
        let mut contents: Vec<String> = Vec::with_capacity(entries.len());
        for entry in entries {
            match entry {
                DeviceEntry::Track(content) => contents.push(content.clone()),
                DeviceEntry::File(_) => match made.next() {
                    Some((ImportOutcome::Added(content), file)) => {
                        added.push((content.clone(), file.clone()));
                        contents.push(content);
                    }
                    Some((ImportOutcome::Existing(content), file)) => {
                        reused.push((content.clone(), file.clone()));
                        contents.push(content);
                    }
                    Some((ImportOutcome::Refused(reason), file)) => {
                        return Err(DbError::WriteRefused(format!("{} could not be imported: {reason}", file.display())));
                    }
                    None => return Err(DbError::WriteRefused("an imported file went missing".to_owned())),
                },
            }
        }
        for content in &contents {
            let live: i64 = tx.query_row(
                "SELECT COUNT(*) FROM djmdContent WHERE ID = ?1 AND rb_local_deleted = 0",
                params![content],
                |r| r.get(0),
            )?;
            if live == 0 {
                return Err(DbError::WriteRefused(format!("track {content} is not in the collection")));
            }
        }
        let siblings: Vec<String> = {
            let mut stmt = tx.prepare(
                "SELECT COALESCE(Name, '') FROM djmdPlaylist WHERE ParentID = ?1 AND rb_local_deleted = 0",
            )?;
            let names = stmt.query_map(params![ROOT], |r| r.get::<_, String>(0))?;
            names.collect::<std::result::Result<_, _>>()?
        };
        let name = device_import_name(name, &siblings);
        let seq: i64 = tx.query_row(
            "SELECT COALESCE(MAX(Seq), 0) + 1 FROM djmdPlaylist
             WHERE ParentID = ?1 AND rb_local_deleted = 0",
            params![ROOT],
            |r| r.get(0),
        )?;
        // After the new tracks' rows, so it counts on from their USNs.
        let mut usn = next_usn(&tx)?;
        tx.execute(
            "INSERT INTO djmdPlaylist
                (ID, Seq, Name, ImagePath, Attribute, ParentID, SmartList, UUID,
                 rb_data_status, rb_local_data_status, rb_local_deleted, rb_local_synced,
                 usn, rb_local_usn, created_at, updated_at)
             VALUES (?1, ?2, ?3, NULL, ?4, ?5, NULL, ?6, 0, 0, 0, 0, NULL, ?7, ?8, ?8)",
            params![id, seq, name, ATTRIBUTE_PLAYLIST, ROOT, uuid, usn, stamp],
        )?;
        for (track_no, (content, (row_id, row_uuid))) in (1_i64..).zip(contents.iter().zip(rows)) {
            usn = next_usn(&tx)?;
            tx.execute(
                "INSERT INTO djmdSongPlaylist
                    (ID, PlaylistID, ContentID, TrackNo, UUID,
                     rb_data_status, rb_local_data_status, rb_local_deleted, rb_local_synced,
                     usn, rb_local_usn, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 0, 0, 0, 0, NULL, ?6, ?7, ?7)",
                params![row_id, id, content, track_no, row_uuid, usn, stamp],
            )?;
        }
        set_counter(&tx, usn)?;
        before_commit(&tx, &added)?;
        tx.commit()?;
        self.import_covers(added.iter().map(|(content, _)| content.as_str()));
        Ok(ImportedPlaylist { id, name, tracks: contents.len(), added, reused })
    }

    /// Removes tracks from a playlist and closes the gaps in `TrackNo`.
    pub fn remove_tracks(&mut self, playlist: &str, contents: &[String]) -> Result<Changed> {
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        refuse_if_smart(&tx, playlist)?;

        let mut rows = 0;
        let mut usn = 0;
        for content in contents {
            usn = next_usn(&tx)?;
            rows += tx.execute(
                "UPDATE djmdSongPlaylist SET rb_local_deleted = 1, rb_local_usn = ?1,
                    updated_at = ?2
                 WHERE PlaylistID = ?3 AND ContentID = ?4 AND rb_local_deleted = 0",
                params![usn, stamp, playlist, content],
            )?;
        }
        if rows > 0 {
            usn = renumber(&tx, playlist, &stamp)?;
            set_counter(&tx, usn)?;
        }
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    /// Removes tracks while retaining the exact membership rows and ordering
    /// needed to undo the operation without manufacturing replacement rows.
    pub fn remove_tracks_with_undo(
        &mut self,
        playlist: &str,
        contents: &[String],
    ) -> Result<(Changed, PlaylistTrackRemoval)> {
        let conn = self.library.connection();
        let mut statement = conn.prepare(
            "SELECT ID, ContentID FROM djmdSongPlaylist
             WHERE PlaylistID = ?1 AND rb_local_deleted = 0 ORDER BY TrackNo, ID",
        )?;
        let memberships: Vec<(String, String)> = statement
            .query_map(params![playlist], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        drop(statement);
        let order = memberships.iter().map(|(id, _)| id.clone()).collect();
        let removed = memberships.into_iter()
            .filter_map(|(id, content)| contents.contains(&content).then_some(id))
            .collect();
        let edit = PlaylistTrackRemoval { playlist: playlist.to_owned(), removed, order };
        let changed = self.remove_tracks(playlist, contents)?;
        Ok((changed, edit))
    }

    pub fn undo_track_removal(&mut self, edit: &PlaylistTrackRemoval) -> Result<Changed> {
        self.set_track_removal(edit, false)
    }

    pub fn redo_track_removal(&mut self, edit: &PlaylistTrackRemoval) -> Result<Changed> {
        self.set_track_removal(edit, true)
    }

    fn set_track_removal(&mut self, edit: &PlaylistTrackRemoval, deleted: bool) -> Result<Changed> {
        if edit.is_empty() {
            return Err(DbError::WriteRefused("empty playlist track-removal history".to_owned()));
        }
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // The playlist must hold exactly what the history left in it, in
        // that order: all of `order` after a Redo, all but `removed` after
        // the removal. A track added, removed or moved there since would
        // otherwise be lost from the order or numbered twice (#506).
        let expected: Vec<&String> = if deleted {
            edit.order.iter().collect()
        } else {
            edit.order.iter().filter(|id| !edit.removed.contains(id)).collect()
        };
        if !live_members(&tx, &edit.playlist)?.iter().eq(expected) {
            return Err(DbError::Conflict("the playlist's tracks have changed since".to_owned()));
        }
        let mut rows = 0;
        let mut usn = 0;
        for membership in &edit.removed {
            usn = next_usn(&tx)?;
            rows += tx.execute(
                "UPDATE djmdSongPlaylist SET rb_local_deleted = ?1, rb_local_usn = ?2,
                    updated_at = ?3 WHERE ID = ?4 AND rb_local_deleted = ?5",
                params![i64::from(deleted), usn, stamp, membership, i64::from(!deleted)],
            )?;
        }
        if deleted {
            usn = renumber(&tx, &edit.playlist, &stamp)?;
        } else {
            for (index, membership) in edit.order.iter().enumerate() {
                usn = next_usn(&tx)?;
                rows += tx.execute(
                    "UPDATE djmdSongPlaylist SET TrackNo = ?1, rb_local_usn = ?2, updated_at = ?3
                     WHERE ID = ?4 AND rb_local_deleted = 0",
                    params![i64::try_from(index + 1).unwrap_or(i64::MAX), usn, stamp, membership],
                )?;
            }
        }
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    /// [`Writer::add_tracks_allowing`], keeping the membership rows it
    /// created and the playlist's order before and after, so the add can be
    /// undone without touching any row that was there before it (#499).
    pub fn add_tracks_with_undo(
        &mut self,
        playlist: &str,
        contents: &[String],
        allow_duplicates: bool,
    ) -> Result<(Changed, PlaylistTrackAddition)> {
        let before = numbered_members(self.library.connection(), playlist)?;
        let changed = self.add_tracks_allowing(playlist, contents, allow_duplicates)?;
        let after = numbered_members(self.library.connection(), playlist)?;
        let held: std::collections::HashSet<&String> = before.iter().map(|(id, _)| id).collect();
        let added = after.iter().filter(|(id, _)| !held.contains(id)).map(|(id, _)| id.clone()).collect();
        let edit = PlaylistTrackAddition { playlist: playlist.to_owned(), added, before, after };
        Ok((changed, edit))
    }

    /// Takes the rows an add created out of the playlist again.
    pub fn undo_track_addition(&mut self, edit: &PlaylistTrackAddition) -> Result<Changed> {
        self.set_track_addition(edit, true)
    }

    /// Puts the same rows an add created back, at the numbers they had.
    pub fn redo_track_addition(&mut self, edit: &PlaylistTrackAddition) -> Result<Changed> {
        self.set_track_addition(edit, false)
    }

    fn set_track_addition(&mut self, edit: &PlaylistTrackAddition, deleted: bool) -> Result<Changed> {
        if edit.is_empty() {
            return Err(DbError::WriteRefused("empty playlist track-addition history".to_owned()));
        }
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // The playlist must hold exactly what the history left in it, at
        // the same numbers: the add's result for an Undo, what it started
        // from for a Redo. A track added, removed, moved or renumbered there
        // since would otherwise be lost from the order or numbered twice
        // (#506).
        let (expected, result) = if deleted { (&edit.after, &edit.before) } else { (&edit.before, &edit.after) };
        let changed = "the playlist's tracks have changed since";
        if numbered_members(&tx, &edit.playlist)? != *expected {
            return Err(DbError::Conflict(changed.to_owned()));
        }
        // `next_usn` scans every sync table, so it is read once and counted
        // up from there, as the add itself does.
        let mut usn = next_usn(&tx)? - 1;
        let mut rows = 0;
        for membership in &edit.added {
            usn += 1;
            rows += tx.execute(
                "UPDATE djmdSongPlaylist SET rb_local_deleted = ?1, rb_local_usn = ?2, updated_at = ?3
                 WHERE ID = ?4 AND PlaylistID = ?5 AND rb_local_deleted = ?6",
                params![i64::from(deleted), usn, stamp, membership, edit.playlist, i64::from(!deleted)],
            )?;
        }
        // A row gone for good, or numbered elsewhere since: the dropped
        // transaction writes nothing.
        if rows != edit.added.len() || numbered_members(&tx, &edit.playlist)? != *result {
            return Err(DbError::Conflict(changed.to_owned()));
        }
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    // ---------------------------------------------------------------- tag list

    /// Adds tracks to the Tag List, rekordbox's one temporary list, on the
    /// end in the order given; a track already on it stays where it is.
    ///
    /// Rows in the shape rekordbox 7.2.11 wrote its own [OBS: 45 rows of
    /// `djmdSongTagList` in the reference library, 2026-09-13]: an id and a
    /// UUID of their own, `TrackNo` running from 1, and both `usn` and
    /// `rb_local_usn` NULL — the update counter is not moved for these,
    /// since rekordbox did not.
    pub fn tag_list_add(&mut self, contents: &[String]) -> Result<Changed> {
        self.prepare()?;
        let stamp = time::now();
        let mut ids: Vec<(String, String)> = Vec::with_capacity(contents.len());
        for _ in contents {
            ids.push((self.rng.uuid4(), self.rng.uuid4()));
        }
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut track_no: i64 = tx.query_row(
            "SELECT COALESCE(MAX(TrackNo), 0) FROM djmdSongTagList WHERE rb_local_deleted = 0",
            [],
            |r| r.get(0),
        )?;
        let mut rows = 0;
        for (content, (row_id, uuid)) in contents.iter().zip(ids) {
            if !content_exists(&tx, content)? {
                return Err(DbError::WriteRefused(format!("no track {content}")));
            }
            let already: i64 = tx.query_row(
                "SELECT COUNT(*) FROM djmdSongTagList WHERE ContentID = ?1 AND rb_local_deleted = 0",
                params![content],
                |r| r.get(0),
            )?;
            if already > 0 {
                continue;
            }
            track_no += 1;
            rows += tx.execute(
                "INSERT INTO djmdSongTagList
                    (ID, ContentID, TrackNo, UUID,
                     rb_data_status, rb_local_data_status, rb_local_deleted, rb_local_synced,
                     usn, rb_local_usn, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, 0, 0, 0, 0, NULL, NULL, ?5, ?5)",
                params![row_id, content, track_no, uuid, stamp],
            )?;
        }
        tx.commit()?;
        Ok(Changed { rows, usn: 0 })
    }

    /// Takes tracks off the Tag List and closes the gaps in `TrackNo`.
    /// Soft-deleted, as every other membership row is [ASSUME: no capture
    /// of rekordbox taking one off].
    pub fn tag_list_remove(&mut self, contents: &[String]) -> Result<Changed> {
        self.tag_list_remove_with_undo(contents).map(|(changed, _)| changed)
    }

    /// [`Writer::tag_list_remove`], keeping the rows it took off and the
    /// list's rows with their `TrackNo` before and after, read in the same
    /// transaction, so the removal can be undone (#508).
    pub fn tag_list_remove_with_undo(&mut self, contents: &[String]) -> Result<(Changed, ListRemoval)> {
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let before = numbered_rows(&tx, &RemovalList::TagList)?;
        let mut rows = 0;
        for content in contents {
            rows += tx.execute(
                "UPDATE djmdSongTagList SET rb_local_deleted = 1, updated_at = ?1
                 WHERE ContentID = ?2 AND rb_local_deleted = 0",
                params![stamp, content],
            )?;
        }
        if rows > 0 {
            let mut stmt = tx.prepare(
                "SELECT ID FROM djmdSongTagList WHERE rb_local_deleted = 0 ORDER BY TrackNo, created_at",
            )?;
            let remaining: Vec<String> =
                stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<_>>()?;
            drop(stmt);
            for (position, id) in remaining.iter().enumerate() {
                let track_no = i64::try_from(position).unwrap_or(0) + 1;
                tx.execute(
                    "UPDATE djmdSongTagList SET TrackNo = ?1, updated_at = ?2 WHERE ID = ?3 AND TrackNo != ?1",
                    params![track_no, stamp, id],
                )?;
            }
        }
        let removal = ListRemoval::between(RemovalList::TagList, before, numbered_rows(&tx, &RemovalList::TagList)?);
        tx.commit()?;
        Ok((Changed { rows, usn: 0 }, removal))
    }

    /// Empties the Tag List.
    pub fn tag_list_clear(&mut self) -> Result<Changed> {
        self.tag_list_clear_with_undo().map(|(changed, _)| changed)
    }

    /// [`Writer::tag_list_clear`], keeping every row it took off and their
    /// `TrackNo`, so the clear can be undone (#508).
    pub fn tag_list_clear_with_undo(&mut self) -> Result<(Changed, ListRemoval)> {
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let before = numbered_rows(&tx, &RemovalList::TagList)?;
        let rows = tx.execute(
            "UPDATE djmdSongTagList SET rb_local_deleted = 1, updated_at = ?1 WHERE rb_local_deleted = 0",
            params![stamp],
        )?;
        let removal = ListRemoval::between(RemovalList::TagList, before, numbered_rows(&tx, &RemovalList::TagList)?);
        tx.commit()?;
        Ok((Changed { rows, usn: 0 }, removal))
    }

    /// Puts back the rows a Tag List or history removal took off, at the
    /// numbers every row of the list had before it (#508).
    pub fn undo_list_removal(&mut self, edit: &ListRemoval) -> Result<Changed> {
        self.set_list_removal(edit, false)
    }

    /// Takes the same rows off again and gives the rest the numbers the
    /// removal left them (#508).
    pub fn redo_list_removal(&mut self, edit: &ListRemoval) -> Result<Changed> {
        self.set_list_removal(edit, true)
    }

    fn set_list_removal(&mut self, edit: &ListRemoval, deleted: bool) -> Result<Changed> {
        if edit.is_empty() {
            return Err(DbError::WriteRefused("empty list-removal history".to_owned()));
        }
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(reason) = list_removal_conflict(&tx, edit, deleted)? {
            return Err(DbError::Conflict(reason));
        }
        let (table, result) = match &edit.list {
            RemovalList::TagList => ("djmdSongTagList", if deleted { &edit.after } else { &edit.before }),
            RemovalList::History(_) => ("djmdSongHistory", if deleted { &edit.after } else { &edit.before }),
        };
        // The Tag List's rows carry no update number, as rekordbox writes
        // them; a history's rows take one each, as the removal gave them.
        let counted = matches!(edit.list, RemovalList::History(_));
        let mut usn = if counted { next_usn(&tx)? - 1 } else { 0 };
        let mut rows = 0;
        for id in &edit.removed {
            let flipped = if counted {
                usn += 1;
                tx.execute(
                    &format!("UPDATE {table} SET rb_local_deleted = ?1, rb_local_usn = ?2, updated_at = ?3
                              WHERE ID = ?4 AND rb_local_deleted = ?5"),
                    params![i64::from(deleted), usn, stamp, id, i64::from(!deleted)],
                )?
            } else {
                tx.execute(
                    &format!("UPDATE {table} SET rb_local_deleted = ?1, updated_at = ?2
                              WHERE ID = ?3 AND rb_local_deleted = ?4"),
                    params![i64::from(deleted), stamp, id, i64::from(!deleted)],
                )?
            };
            rows += flipped;
        }
        // Only rows whose number moves are written, as the removal did.
        for (id, track_no) in result {
            let moved = if counted {
                tx.execute(
                    &format!("UPDATE {table} SET TrackNo = ?1, rb_local_usn = ?2, updated_at = ?3
                              WHERE ID = ?4 AND TrackNo != ?1"),
                    params![track_no, usn + 1, stamp, id],
                )?
            } else {
                tx.execute(
                    &format!("UPDATE {table} SET TrackNo = ?1, updated_at = ?2 WHERE ID = ?3 AND TrackNo != ?1"),
                    params![track_no, stamp, id],
                )?
            };
            if counted && moved > 0 {
                usn += 1;
            }
        }
        // A row gone for good since: the dropped transaction writes nothing.
        if rows != edit.removed.len() || numbered_rows(&tx, &edit.list)? != *result {
            return Err(DbError::Conflict(edit.changed_since().to_owned()));
        }
        if counted {
            set_counter(&tx, usn)?;
        }
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    /// Reorders a playlist to exactly this sequence of tracks.
    ///
    /// Anything in the playlist and not in `order` keeps its place after them,
    /// so a partial order cannot silently drop tracks.
    pub fn reorder(&mut self, playlist: &str, order: &[String]) -> Result<Changed> {
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        refuse_if_smart(&tx, playlist)?;

        let mut stmt = tx.prepare(
            "SELECT ContentID FROM djmdSongPlaylist
             WHERE PlaylistID = ?1 AND rb_local_deleted = 0 ORDER BY TrackNo",
        )?;
        let existing: Vec<String> = stmt
            .query_map(params![playlist], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?;
        drop(stmt);

        let mut sequence: Vec<String> =
            order.iter().filter(|c| existing.contains(c)).cloned().collect();
        for content in &existing {
            if !sequence.contains(content) {
                sequence.push(content.clone());
            }
        }

        let mut rows = 0;
        let mut usn = 0;
        for (index, content) in sequence.iter().enumerate() {
            usn = next_usn(&tx)?;
            rows += tx.execute(
                "UPDATE djmdSongPlaylist SET TrackNo = ?1, rb_local_usn = ?2, updated_at = ?3
                 WHERE PlaylistID = ?4 AND ContentID = ?5 AND rb_local_deleted = 0",
                params![i64::try_from(index + 1).unwrap_or(i64::MAX), usn, stamp, playlist, content],
            )?;
        }
        if rows > 0 {
            set_counter(&tx, usn)?;
        }
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    /// [`Writer::reorder`], keeping every membership row's `TrackNo` before
    /// and after so the reorder can be undone and redone exactly (#499).
    pub fn reorder_with_undo(&mut self, playlist: &str, order: &[String]) -> Result<(Changed, PlaylistReorder)> {
        let before = numbered_members(self.library.connection(), playlist)?;
        let changed = self.reorder(playlist, order)?;
        let after = numbered_members(self.library.connection(), playlist)?;
        Ok((changed, PlaylistReorder { playlist: playlist.to_owned(), before, after }))
    }

    /// Puts a reordered playlist back in the order, and numbers, it had.
    pub fn undo_reorder(&mut self, edit: &PlaylistReorder) -> Result<Changed> {
        self.set_reorder(&edit.after, &edit.before, &edit.playlist)
    }

    /// Reorders the playlist again, to the order the reorder gave it.
    pub fn redo_reorder(&mut self, edit: &PlaylistReorder) -> Result<Changed> {
        self.set_reorder(&edit.before, &edit.after, &edit.playlist)
    }

    /// Writes `target`'s numbers, refused with nothing written unless the
    /// playlist's live rows are exactly `expected`, numbers included: a track
    /// added, removed or moved there since would otherwise be left out or
    /// numbered twice (#506).
    fn set_reorder(&mut self, expected: &[(String, i64)], target: &[(String, i64)], playlist: &str) -> Result<Changed> {
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if numbered_members(&tx, playlist)? != expected {
            return Err(DbError::Conflict("the playlist's tracks have changed since".to_owned()));
        }
        let now: std::collections::HashMap<&str, i64> = expected.iter().map(|(id, no)| (id.as_str(), *no)).collect();
        let mut usn = next_usn(&tx)? - 1;
        let mut rows = 0;
        for (id, number) in target {
            // Only rows whose number moves get a new USN, as `renumber` does.
            if now.get(id.as_str()) == Some(number) {
                continue;
            }
            usn += 1;
            rows += tx.execute(
                "UPDATE djmdSongPlaylist SET TrackNo = ?1, rb_local_usn = ?2, updated_at = ?3
                 WHERE ID = ?4 AND PlaylistID = ?5 AND rb_local_deleted = 0",
                params![number, usn, stamp, id, playlist],
            )?;
        }
        if rows > 0 {
            set_counter(&tx, usn)?;
        }
        tx.commit()?;
        Ok(Changed { rows, usn: if rows > 0 { usn } else { 0 } })
    }

    // ---------------------------------------------------------------- import

    /// The id of the live track already imported from `path`, if any.
    ///
    /// Read-only. It lets a caller that was handed a file that is already in
    /// the library (a drop onto a playlist) use the existing row rather than
    /// treat the file as unimportable. The path is cleaned the same way
    /// [`Self::import_file`] cleans it, so the two agree on what "already
    /// there" means. Portable stored paths and the exact previous native
    /// spelling are checked without rewriting existing rows. Different IDs
    /// occupying those aliases refuse the lookup rather than choose a track.
    pub fn track_id_at(&self, path: &Path) -> Result<Option<String>> {
        let path = normalized(path);
        let stored = ImportPath::new(&path, self.library.drive_mapping().as_ref())?;
        let id = stored.existing_id(self.library.connection())?;
        Ok(id)
    }

    /// Adds a file to the library, returning the new track's id.
    ///
    /// The row shape is the one the reference library shows for a track made
    /// on this machine: `rb_data_status` 0 on all 634 of them, `usn` NULL
    /// until the sync assigns one.
    ///
    /// **`Analysed` is left NULL**, which is the column's own default. Every
    /// track in the reference library has been analysed, so it cannot show
    /// what the field holds *before* analysis — and NULL asserts nothing
    /// rather than asserting something unverified. rekordbox sets it when it
    /// analyses the track.
    pub fn import_file(&mut self, path: &Path) -> Result<String> {
        // Lexically clean: rekordbox marks a row whose path holds `..` as
        // missing, and a caller building a path from a manifest directory
        // hands one in.
        let path = normalized(path);
        let path = path.as_path();
        let tags = crate::import::read_tags(path)
            .map_err(|e| DbError::WriteRefused(e.to_string()))?;
        self.prepare()?;

        let id = self.unused_id_below("djmdContent", MAX_CONTENT_ID)?;
        let uuid = self.rng.uuid4();
        let stamp = time::now();
        let today = stamp.get(..10).unwrap_or_default().to_owned();
        let stored = ImportPath::new(path, self.library.drive_mapping().as_ref())?;
        let folder = &stored.folder;
        // The library's own device: `djmdProperty` names it, and every one of
        // the 645 rows rekordbox 7 imported on this machine carries the pair.
        let (master_db, device) = library_device(self.library.connection())?;
        let file_name = stored.file_name(path);

        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        // Already in the library: importing again would give one file two
        // rows, and every playlist pointing at the wrong one.
        if stored.existing_id(&tx)?.is_some() {
            return Err(DbError::WriteRefused(format!(
                "{} is already in the library",
                path.display()
            )));
        }

        let artist = intern(&tx, "djmdArtist", "Name", &tags.artist, &mut self.rng, &stamp)?;
        let album = tagged_album(&tx, &tags.album, &tags.album_artist, &mut self.rng, &stamp)?;
        let genre = intern(&tx, "djmdGenre", "Name", &tags.genre, &mut self.rng, &stamp)?;
        let label = intern(&tx, "djmdLabel", "Name", &tags.label, &mut self.rng, &stamp)?;
        let key = tag_key_id(&tx, &tags.key, &mut self.rng, &stamp)?;

        let credits = tagged_credits(&tx, &tags, &mut self.rng, &stamp)?;
        let usn = next_usn(&tx)?;
        insert_content(
            &tx,
            &NewContent {
                id: &id, uuid: &uuid, folder, file_name: &file_name, path, tags: &tags,
                artist: &artist, album: &album, genre: &genre, label: &label, key: &key, credits: &credits,
                today: &today, stamp: &stamp, master_db: &master_db, device: &device, usn,
            },
        )?;
        set_counter(&tx, usn)?;
        tx.commit()?;
        self.import_covers(std::iter::once(id.as_str()));
        Ok(id)
    }

    /// Imports many files in one transaction, one outcome per path, in order.
    ///
    /// Each file ends up as [`Writer::import_file`] would leave it, with the
    /// same checks (a path the library holds is `Existing`, an unreadable or
    /// non-audio file is `Refused`), but the work around the rows is shared:
    /// tags are read on several threads before the write starts, the paths
    /// the library holds are read once, each artist, album, genre, label and
    /// key name is looked up once however many files carry it, and the USN
    /// is counted up from one read instead of found again for every row.
    /// One commit covers the batch. A database error, unlike a refused file,
    /// stops the batch and nothing in it is kept.
    pub fn import_files(&mut self, paths: &[PathBuf]) -> Result<Vec<ImportOutcome>> {
        let outcomes = self.import_file_rows(paths)?;
        self.import_covers(outcomes.iter().filter_map(added_import_id));
        Ok(outcomes)
    }

    /// Commits the import batch, returning any artwork work to do after
    /// releasing the caller's edit lock. Without a bound database identity,
    /// keep the original synchronous behavior.
    pub fn import_files_deferring_artwork(&mut self, paths: &[PathBuf]) -> Result<(Vec<ImportOutcome>, Option<ImportCoverBatch>)> {
        let Some(file) = self.library.opened_file() else {
            return self.import_files(paths).map(|outcomes| (outcomes, None));
        };
        let outcomes = self.import_file_rows(paths)?;
        let location = self.library.location();
        let mut batch = ImportCoverBatch {
            file,
            master_db: location.master_db.clone(),
            share_root: location.share_root.clone(),
            sources: Vec::new(),
        };
        for id in outcomes.iter().filter_map(added_import_id) {
            match self.import_cover_source(id) {
                Ok(Some(source)) => batch.sources.push(source),
                Ok(None) => {},
                Err(error) => tracing::warn!(content = id, %error, "could not read embedded artwork source"),
            }
        }
        Ok((outcomes, Some(batch)))
    }

    fn import_cover_source(&self, id: &str) -> Result<Option<ImportCoverSource>> {
        let row: Option<(String, String)> = self.library.connection().query_row(
            "SELECT UUID, FolderPath FROM djmdContent
               WHERE ID = ?1 AND rb_local_deleted = 0 AND COALESCE(ImagePath, '') = ''",
            [id], |r| Ok((r.get(0)?, r.get(1)?)),
        ).optional()?;
        row.map(|(uuid, stored_path)| {
            let path = PathBuf::from(self.real_path(&stored_path));
            let revision = CoverMediaRevision::at(&path)?;
            Ok(ImportCoverSource { id: id.to_owned(), path, revision, stored_path, uuid })
        }).transpose()
    }

    fn import_file_rows(&mut self, paths: &[PathBuf]) -> Result<Vec<ImportOutcome>> {
        let paths: Vec<PathBuf> = paths.iter().map(|p| normalized(p)).collect();
        let tags = read_tags_parallel(&paths);
        let stored_paths = import_paths(&self.library, &paths);
        self.prepare()?;
        let stamp = time::now();

        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (outcomes, last_usn) = insert_files(&tx, &mut self.rng, &paths, &stored_paths, tags, &stamp)?;
        if let Some(usn) = last_usn {
            set_counter(&tx, usn)?;
        }
        tx.commit()?;
        Ok(outcomes)
    }

    fn import_covers<'a>(&mut self, contents: impl Iterator<Item = &'a str>) {
        // Tracks from the same album often carry byte-identical cover art.
        // Reuse its encoding within this batch while publishing each track's
        // own files and keeping its independent guarded database update.
        let mut last_cover = None;
        for content in contents {
            // A damaged cover must not make an otherwise usable file fail import.
            if let Err(error) = self.import_artwork_with_cover(content, &mut last_cover) {
                tracing::warn!(content, %error, "could not import embedded artwork");
            }
        }
    }

    // -------------------------------------------------------------- analysis

    /// Where a track's analysis files belong.
    ///
    /// rekordbox derives the path from the row's `UUID`:
    /// `/PIONEER/USBANLZ/<first three>/<rest>/ANLZ0000.DAT`, on 38,674 of
    /// the reference library's 38,681 rows [OBS]; the counter rises on each
    /// re-analysis. A row that already has a path keeps it, so files are
    /// replaced in place rather than left behind.
    pub fn analysis_data_path_for(&self, content: &str) -> Result<String> {
        analysis_data_path(self.library.connection(), content)
    }

    /// Registers an analysis on a track: BPM, key, the analysis path, and the
    /// `Analysed` value rekordbox sets on a track it has analysed itself.
    ///
    /// The files must already be at the path — a row is never pointed at
    /// nothing. Every value is one rekordbox writes, read off the reference
    /// library (see the module docs): `Analysed` is [`ANALYSED_FULL`], and
    /// the `KeyID` is the `djmdKey` row rekordbox uses for that name — two
    /// rows share some names, and the one on thousands of tracks is taken
    /// over the one on a dozen. A key name no `djmdKey` row carries is
    /// refused rather than invented. `AnalysisUpdated` is left alone.
    pub fn register_analysis(
        &mut self,
        content: &str,
        analysis: &AnalysisRegistration<'_>,
    ) -> Result<Changed> {
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let key_id = match analysis.key {
            Some(name) if !name.is_empty() => Some(key_id_for(&tx, name)?),
            _ => None,
        };
        let usn = next_usn(&tx)?;
        let rows = tx.execute(
            "UPDATE djmdContent
             SET BPM = ?1, KeyID = COALESCE(?2, KeyID), AnalysisDataPath = ?3, Analysed = ?4,
                 rb_local_usn = ?5, updated_at = ?6
             WHERE ID = ?7 AND rb_local_deleted = 0",
            params![
                i64::from(analysis.bpm_x100),
                key_id,
                analysis.analysis_data_path,
                ANALYSED_FULL,
                usn,
                stamp,
                content
            ],
        )?;
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    /// Finds an unused id below a ceiling, for tables whose ids are smaller.
    fn unused_id_below(&mut self, table: &str, limit: u64) -> Result<String> {
        unused_id_in(self.library.connection(), &mut self.rng, table, limit)
    }

    // ------------------------------------------------------------------ cues

    /// Replaces an existing Hot Cue Bank slot with the value received from a
    /// player.  A bank has fixed membership in rekordbox, so this refuses to
    /// invent a row where the selected slot does not already exist.
    pub fn set_hot_cue_bank_cue(&mut self, bank: &str, cue: &crate::details::HotCueBankCue) -> Result<Changed> {
        if !(1..=3).contains(&cue.slot) || cue.content == 0 || cue.out_ms.is_some_and(|out| out < cue.in_ms) {
            return Err(DbError::WriteRefused("invalid Hot Cue Bank cue".into()));
        }
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut().transaction_with_behavior(TransactionBehavior::Immediate)?;
        let usn = next_usn(&tx)?;
        let rows = tx.execute(
            "UPDATE djmdSongHotCueBanklist
             SET ContentID=?1, InMsec=?2, OutMsec=?3, Color=?4, ColorTableIndex=?5,
                 ActiveLoop=?6, BeatLoopSize=?7, CueMicrosec=?8,
                 rb_local_usn=?9, updated_at=?10
             WHERE HotCueBanklistID=?11 AND TrackNo=?12 AND rb_local_deleted=0",
            params![
                cue.content.to_string(), i64::from(cue.in_ms), cue.out_ms.map(i64::from),
                i64::from(cue.color), i64::from(cue.color_table_index), i64::from(u8::from(cue.active_loop)),
                i64::from(cue.beat_loop_size), i64::from(cue.cue_microsec), usn, stamp, bank, i64::from(cue.slot),
            ],
        )?;
        if rows != 1 {
            return Err(DbError::WriteRefused("Hot Cue Bank slot does not exist".into()));
        }
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    /// Adds a cue to a track.
    ///
    /// `kind` is rekordbox's own: 0 for a memory cue, 1-3 and 5 for hot cues
    /// A to D, 6-9 for E to H, and 10-17 for I to P. Kind 4, the active memory
    /// loop, is refused: a plain cue cannot be one.
    ///
    /// Every column is set to what the reference library shows for a plain
    /// cue — see the module docs. Loops are refused.
    ///
    /// A hot cue gets `ColorTableIndex` 0, no colour of its own, as one set
    /// on rekordbox's deck does, so it is drawn in the View › Color › HOT
    /// CUE color default for its slot (COLORFUL: A pink-red, B light blue, C
    /// green, ...) rather than always green [OBS static, rekordbox 7.2.19
    /// arm64: `UiPlayer::resetHotCueList` @0x101ba0bcc fills an empty slot's
    /// `HotCueData` with colour byte `+0x34` = 0; `UiPlayer::onHotCueChanged`
    /// sets a cue on that slot without touching it and passes it to
    /// `DjplayDB::setHotCueData` @0x1001ff7f8, which copies `+0x34` into
    /// `analyzer::Cue+0x4c`, the field `AppSyncDBController::set_cueInfo`
    /// maps to `ColorTableIndex`]. Only a CDJ's cue saved over LINK gets an
    /// explicit 21 ([`Writer::save_player_cue`]).
    pub fn add_cue(&mut self, content: &str, kind: u8, position_ms: u32) -> Result<String> {
        if kind == 4 || kind > 17 {
            return Err(DbError::WriteRefused(format!(
                "{kind} is not a cue kind rekordbox uses"
            )));
        }
        self.prepare()?;
        // A decimal id like rekordbox's own, not a UUID: every one of the
        // library's 1,041,056 cue ids is a number under 2^32, and the index
        // holds them as such.
        let id = self.unused_id_below("djmdCue", MAX_CUE_ID)?;
        let uuid = self.rng.uuid4();
        let stamp = time::now();
        let memory = kind == 0;

        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        // A cue points at a track by id *and* by UUID; both have to match or
        // rekordbox's sync sees a cue with no owner.
        let content_uuid: Option<String> = tx
            .query_row(
                "SELECT UUID FROM djmdContent WHERE ID = ?1 AND rb_local_deleted = 0",
                params![content],
                |r| r.get(0),
            )
            .ok();
        if content_uuid.is_none() {
            return Err(DbError::WriteRefused(format!("no track {content}")));
        }

        let usn = next_usn(&tx)?;
        tx.execute(
            "INSERT INTO djmdCue
                (ID, ContentID, InMsec, InFrame, InMpegFrame, InMpegAbs,
                 OutMsec, OutFrame, OutMpegFrame, OutMpegAbs,
                 Kind, Color, ColorTableIndex, ActiveLoop, Comment, BeatLoopSize,
                 CueMicrosec, ContentUUID, UUID,
                 rb_data_status, rb_local_data_status, rb_local_deleted, rb_local_synced,
                 usn, rb_local_usn, created_at, updated_at)
             VALUES (?1, ?2, ?3, 0, 0, 0, NULL, NULL, NULL, NULL,
                     ?4, ?5, ?6, 0, '', NULL,
                     NULL, ?7, ?8, 0, 0, 0, 0, NULL, ?9, ?10, ?10)",
            params![
                id,
                content,
                i64::from(position_ms),
                i64::from(kind),
                // 255 on a memory cue, -1 on a hot one.
                if memory { 255 } else { -1 },
                // 0 is "no colour" on both kinds: a hot cue takes its
                // slot's default from the HOT CUE color table.
                0,
                content_uuid,
                uuid,
                usn,
                stamp
            ],
        )?;
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(id)
    }

    /// Changes a cue's colour. Memory cues use rekordbox's eight-value
    /// `Color` field (255 means no colour); hot cues use `ColorTableIndex`,
    /// where `None` — the colour menu's Reset — writes 0 and returns the cue
    /// to its slot's default [OBS static, rekordbox 7.2.19 arm64:
    /// `HotCueComp::changeCueColorMenu` @0x1006898f4 answers Reset with
    /// `changePadColour(0)` @0x10068a268, which calls
    /// `DatabaseIF::modifyCueColorTblIdx` with 0].
    pub fn set_cue_colour(&mut self, cue: &str, colour: Option<u8>) -> Result<Changed> {
        self.prepare()?;
        let tx = self.library.connection_mut().transaction_with_behavior(TransactionBehavior::Immediate)?;
        let kind: i64 = tx.query_row(
            "SELECT Kind FROM djmdCue WHERE ID=?1 AND rb_local_deleted=0", [cue], |row| row.get(0),
        )?;
        // Kind 4, the memory loop set as the Active Loop, is a memory cue.
        let memory = kind == 0 || kind == 4;
        let maximum = if memory { 7 } else { 64 };
        if colour.is_some_and(|value| value > maximum) {
            return Err(DbError::WriteRefused("cue colour is outside rekordbox's palette".into()));
        }
        let usn = next_usn(&tx)?;
        let stamp = time::now();
        let rows = if memory {
            let value = colour.map_or(255, i64::from);
            tx.execute("UPDATE djmdCue SET Color=?2, rb_local_usn=?3, updated_at=?4 WHERE ID=?1 AND rb_local_deleted=0", params![cue, value, usn, stamp])?
        } else {
            let value = colour.map_or(0, i64::from);
            tx.execute("UPDATE djmdCue SET ColorTableIndex=?2, rb_local_usn=?3, updated_at=?4 WHERE ID=?1 AND rb_local_deleted=0", params![cue, value, usn, stamp])?
        };
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    /// Sets a cue's name; an empty name leaves it unnamed.
    pub fn set_cue_comment(&mut self, cue: &str, comment: &str) -> Result<Changed> {
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let usn = next_usn(&tx)?;
        let rows = tx.execute(
            "UPDATE djmdCue SET Comment = ?1, rb_local_usn = ?2, updated_at = ?3
             WHERE ID = ?4 AND rb_local_deleted = 0",
            params![comment, usn, stamp, cue],
        )?;
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    /// Adds a loop: a cue with an end as well as a start.
    ///
    /// `beats` is the loop's length in beats, which `BeatLoopSize` carries as
    /// `(beats << 16) | 1`. Passing 0 leaves the length implied by the In and
    /// Out points, which is what most of the library's loops do.
    pub fn add_loop(
        &mut self,
        content: &str,
        kind: u8,
        start_ms: u32,
        end_ms: u32,
        beats: u16,
    ) -> Result<String> {
        self.add_beat_loop(content, kind, start_ms, end_ms, (beats != 0).then_some((beats, 1)))
    }

    /// Adds a loop whose length may be a fraction of a beat.
    ///
    /// `beat_loop` is the Auto Beat Loop length as rekordbox holds it, a
    /// numerator and a denominator: 4 beats is `(4, 1)`, half a beat
    /// `(1, 2)`. `BeatLoopSize` carries it as `(numerator << 16) |
    /// denominator` [OBS static, rekordbox 7.2.19
    /// `AppSyncDBController::addHCBLCueOption` @0x100a667f4 packs the cue's
    /// two halves that way; every value in the reference library fits it].
    /// `None` leaves the length implied by the In and Out points (0).
    pub fn add_beat_loop(
        &mut self,
        content: &str,
        kind: u8,
        start_ms: u32,
        end_ms: u32,
        beat_loop: Option<(u16, u16)>,
    ) -> Result<String> {
        if end_ms <= start_ms {
            return Err(DbError::WriteRefused(
                "a loop has to end after it starts".to_owned(),
            ));
        }
        if beat_loop.is_some_and(|(numerator, denominator)| numerator == 0 || denominator == 0) {
            return Err(DbError::WriteRefused("a beat loop needs a length".to_owned()));
        }
        let id = self.add_cue(content, kind, start_ms)?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let usn = next_usn(&tx)?;
        let size = beat_loop
            .map_or(0_i64, |(numerator, denominator)| (i64::from(numerator) << 16) | i64::from(denominator));
        tx.execute(
            "UPDATE djmdCue SET OutMsec = ?1, BeatLoopSize = ?2, rb_local_usn = ?3,
                updated_at = ?4 WHERE ID = ?5",
            params![i64::from(end_ms), size, usn, stamp, id],
        )?;
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(id)
    }

    /// Moves a cue to a new position.
    pub fn move_cue(&mut self, cue: &str, position_ms: u32) -> Result<Changed> {
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let usn = next_usn(&tx)?;
        let rows = tx.execute(
            "UPDATE djmdCue SET InMsec = ?1, rb_local_usn = ?2, updated_at = ?3
             WHERE ID = ?4 AND rb_local_deleted = 0",
            params![i64::from(position_ms), usn, stamp, cue],
        )?;
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    /// Moves a hot cue to another pad slot, shifting the cues between the two
    /// slots by one to make room, as dragging a row in a list does.
    ///
    /// `kind` is the slot's `djmdCue.Kind`, as for [`Writer::add_cue`]. A
    /// slot is only the cue's `Kind`, so a move rewrites that column: moving
    /// the cue from slot C up to A makes A's cue B's slot and B's cue C's,
    /// all in one transaction. Memory cues have no slot and are refused.
    /// rekordbox's own window offering this has not been observed
    /// [UNKNOWN]; the rows written are ones rekordbox itself writes.
    pub fn move_hot_cue(&mut self, cue: &str, kind: u8) -> Result<Changed> {
        // The slots in pad order: A to C are Kind 1 to 3, D onward 5 to 17.
        const SLOTS: [i64; 16] = [1, 2, 3, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17];
        let slot_of = |kind: i64| SLOTS.iter().position(|&k| k == kind);
        let Some(to) = slot_of(i64::from(kind)) else {
            return Err(DbError::WriteRefused(format!("{kind} is not a hot cue slot rekordbox has")));
        };
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (content, from_kind): (Option<String>, i64) = tx
            .query_row(
                "SELECT ContentID, Kind FROM djmdCue WHERE ID = ?1 AND rb_local_deleted = 0",
                params![cue],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| DbError::WriteRefused(format!("no cue {cue}")))?;
        if from_kind == 0 {
            return Err(DbError::WriteRefused("a memory cue has no hot cue slot".to_owned()));
        }
        let Some(from) = slot_of(from_kind) else {
            return Err(DbError::WriteRefused(format!("cue {cue} is not in a hot cue slot")));
        };
        if from == to {
            return Ok(Changed { rows: 1, usn: 0 });
        }
        // Every live hot cue of the track, with the slot it takes after the
        // move: the moved cue lands on `to`, those between slide one toward
        // the slot it left.
        let held: Vec<(String, i64)> = {
            let mut stmt = tx.prepare(
                "SELECT ID, Kind FROM djmdCue WHERE ContentID IS ?1 AND Kind > 0 AND rb_local_deleted = 0",
            )?;
            let rows = stmt.query_map(params![content], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let usn = next_usn(&tx)?;
        let mut rows = 0;
        for (id, current) in held {
            let Some(slot) = slot_of(current) else { continue };
            let target = if id == cue {
                to
            } else if from < to && slot > from && slot <= to {
                slot - 1
            } else if from > to && slot >= to && slot < from {
                slot + 1
            } else {
                continue;
            };
            rows += tx.execute(
                "UPDATE djmdCue SET Kind = ?1, rb_local_usn = ?2, updated_at = ?3 WHERE ID = ?4",
                params![SLOTS[target], usn, stamp, id],
            )?;
        }
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    /// The offset in milliseconds between rekordbox's stored cue timeline and
    /// rbxport's true-audio timeline for a track (zero for everything but MP3
    /// with an untrimmed delay/frame map).
    #[must_use]
    pub fn cue_offset_ms(&self, content: &str) -> i64 {
        self.library
            .stored_path(content)
            .ok()
            .flatten()
            .map(|stored| self.library.track_paths().resolve(&stored))
            .map_or(0, |path| rbl_core::mpeg::rekordbox_offset_ms(std::path::Path::new(&path)))
    }

    /// The track a live cue belongs to, or `None` for a cue that is not there.
    ///
    /// A read, so nothing is prepared or gated: a caller that is about to move
    /// or delete a cue needs to know whose cues to re-read afterwards, and the
    /// cue's own id is all the interface holds.
    pub fn cue_owner(&self, cue: &str) -> Result<Option<String>> {
        let owner = self
            .library
            .connection()
            .query_row(
                "SELECT ContentID FROM djmdCue WHERE ID = ?1 AND rb_local_deleted = 0",
                params![cue],
                |r| r.get::<_, Option<String>>(0),
            );
        match owner {
            Ok(content) => Ok(content),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Soft-deletes a cue.
    pub fn delete_cue(&mut self, cue: &str) -> Result<Changed> {
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let usn = next_usn(&tx)?;
        let rows = tx.execute(
            "UPDATE djmdCue SET rb_local_deleted = 1, rb_local_usn = ?1, updated_at = ?2
             WHERE ID = ?3 AND rb_local_deleted = 0",
            params![usn, stamp, cue],
        )?;
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    /// Clears all the displayed rows in a duplicated hot cue slot as one edit.
    pub fn clear_duplicate_hot_cue(&mut self, content: &str, kind: u8, mut expected: Vec<String>) -> Result<CueRevision> {
        self.prepare()?;
        let tx = self.library.connection_mut().transaction_with_behavior(TransactionBehavior::Immediate)?;
        let live: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM djmdContent WHERE ID = ?1 AND rb_local_deleted = 0)",
            [content], |row| row.get(0),
        )?;
        if !live {
            return Err(DbError::WriteRefused(format!("{content} is not a live track")));
        }
        let before = cue_rows_where(&tx, "ContentID = ?1", content)?;
        let mut slot: Vec<_> = before.iter().filter(|row| row.hot_kind() == Some(kind))
            .map(|row| row.id.as_str()).collect();
        slot.sort_unstable();
        expected.sort_unstable();
        if slot.len() < 2 || slot.iter().copied().ne(expected.iter().map(String::as_str)) {
            return Err(DbError::Conflict("the track's cues have changed since".into()));
        }
        let usn = next_usn(&tx)?;
        let stamp = time::now();
        for cue in slot {
            tx.execute(
                "UPDATE djmdCue SET rb_local_deleted = 1, rb_local_usn = ?1, updated_at = ?2
                 WHERE ID = ?3 AND rb_local_deleted = 0",
                params![usn, stamp, cue],
            )?;
        }
        set_counter(&tx, usn)?;
        let after = cue_rows_where(&tx, "ContentID = ?1", content)?;
        let revision = CueRevision::between(content, &before, &after);
        tx.commit()?;
        Ok(revision)
    }

    /// Sets or clears a memory loop as its track's Active Loop, the loop a
    /// player engages by itself when playback reaches it.
    ///
    /// rekordbox keeps the mark in the cue's `Kind`: `MstSetActiveLoop`
    /// writes `CUEKIND_ACTIVELOOP`, 4, into the loop and puts the track's
    /// previous Active Loop back to 0, and `MstResetActiveLoop` writes 0
    /// [OBS static, rekordbox 7.2.19 arm64: `_MAS_MODULE6_MSTSETACTIVELOOP`
    /// @0x1018fb030 reads `_MAS_MODULE1_CUEKIND_ACTIVELOOP`; issue #345's
    /// reporter saw Kind 4 with `ActiveLoop` left 0 in master.db]. The
    /// `ActiveLoop` column is left as it is. Only a memory loop (Kind 0 or
    /// 4 with an out point after its in point) can be one: the MEMORY
    /// panel's loop button, the only control for it, is shown on loops
    /// alone (`MemoryCueComp::addCue` @0x1006864e8). Setting the loop that
    /// is already the Active Loop, or clearing one that is not, changes
    /// nothing and writes no row.
    pub fn set_active_loop(&mut self, cue: &str, on: bool) -> Result<Changed> {
        const ACTIVE: i64 = 4;
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (content, kind, in_ms, out_ms): (Option<String>, i64, Option<i64>, Option<i64>) = tx
            .query_row(
                "SELECT ContentID, Kind, InMsec, OutMsec FROM djmdCue WHERE ID = ?1 AND rb_local_deleted = 0",
                params![cue],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .map_err(|_| DbError::WriteRefused(format!("no cue {cue}")))?;
        if kind != 0 && kind != ACTIVE {
            return Err(DbError::WriteRefused("only a memory loop can be the Active Loop".to_owned()));
        }
        if out_ms.unwrap_or(-1) <= in_ms.unwrap_or(0) {
            return Err(DbError::WriteRefused("only a memory loop can be the Active Loop".to_owned()));
        }
        if (kind == ACTIVE) == on {
            return Ok(Changed { rows: 0, usn: 0 });
        }
        let usn = next_usn(&tx)?;
        let mut rows = 0;
        if on {
            // One Active Loop a track: the one it had goes back to a plain
            // memory loop in the same transaction.
            rows += tx.execute(
                "UPDATE djmdCue SET Kind = 0, rb_local_usn = ?1, updated_at = ?2
                 WHERE ContentID IS ?3 AND Kind = 4 AND ID <> ?4 AND rb_local_deleted = 0",
                params![usn, stamp, content, cue],
            )?;
        }
        rows += tx.execute(
            "UPDATE djmdCue SET Kind = ?1, rb_local_usn = ?2, updated_at = ?3 WHERE ID = ?4",
            params![if on { ACTIVE } else { 0 }, usn, stamp, cue],
        )?;
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    /// Every cue row of a track, deleted ones included, for
    /// [`CueRevision::between`]. Read through the writer's own connection so
    /// a caller holding the edit gate sees exactly what it is about to change.
    pub fn cue_rows(&self, content: &str) -> Result<Vec<CueRow>> {
        cue_rows_where(self.library.connection(), "ContentID = ?1", content)
    }

    /// Why Undo (`undo`) or Redo of a cue revision would overwrite a change
    /// made since, as a bare clause ("the track's cues have changed since"),
    /// or `None` when it can go ahead (#504, #506's policy: refuse, keep the
    /// newer change). Two things count: a row the revision names no longer
    /// holds what the revision left there, or a hot cue slot (or the Active
    /// Loop) it would fill is held by another cue now.
    pub fn cue_revision_conflict(&self, revision: &CueRevision, undo: bool) -> Result<Option<String>> {
        cue_conflict(self.library.connection(), revision, undo)
    }

    /// Puts a cue revision's rows back as they were before it.
    pub fn undo_cue_revision(&mut self, revision: &CueRevision) -> Result<Changed> {
        self.restore_cue_rows(revision, true)
    }

    /// Writes a cue revision's rows again after an Undo.
    pub fn redo_cue_revision(&mut self, revision: &CueRevision) -> Result<Changed> {
        self.restore_cue_rows(revision, false)
    }

    fn restore_cue_rows(&mut self, revision: &CueRevision, undo: bool) -> Result<Changed> {
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut().transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Checked again inside the transaction that writes, so nothing can
        // land between the check and the write.
        if let Some(conflict) = cue_conflict(&tx, revision, undo)? {
            return Err(DbError::Conflict(conflict));
        }
        let usn = next_usn(&tx)?;
        let assignments: Vec<String> = CUE_STATE.iter().enumerate().map(|(i, c)| format!("{c} = ?{}", i + 1)).collect();
        let sql = format!(
            "UPDATE djmdCue SET {}, rb_local_usn = ?{}, updated_at = ?{} WHERE ID = ?{}",
            assignments.join(", "),
            CUE_STATE.len() + 1,
            CUE_STATE.len() + 2,
            CUE_STATE.len() + 3,
        );
        let mut rows = 0;
        let steps: Box<dyn Iterator<Item = &(CueRow, CueRow)>> =
            if undo { Box::new(revision.steps.iter().rev()) } else { Box::new(revision.steps.iter()) };
        for (before, after) in steps {
            let target = if undo { before } else { after };
            let mut values = target.values.clone();
            values.extend([Value::Integer(usn), Value::Text(stamp.clone()), Value::Text(target.id.clone())]);
            rows += tx.execute(&sql, rusqlite::params_from_iter(values))?;
        }
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    /// Saves a cue a player made over the link, as rekordbox 7.2.19 does in
    /// `UiProDJLink::ReceiveSetCueEvent` (@`0x1015fc31c`) [OBS static]: a
    /// hot cue first takes whatever is in its slot off the track (the
    /// method calls `ReceiveDeleteCueEvent`, vtable `+0x158`, before
    /// `DatabaseIF::setCue`), a memory cue or loop is simply added. Returns
    /// the new cue's id.
    ///
    /// Columns follow [`Writer::add_cue`]'s reference-library values: a
    /// memory cue's `Color` is its colour or 255 and its `ColorTableIndex`
    /// 0; a hot cue's `Color` is -1 and its `ColorTableIndex` the colour.
    /// A cue point's `OutMsec` is -1, which rekordbox writes [OBS rig
    /// library, board 2026-10-10]. `BeatLoopSize` is
    /// `(numerator << 16) | denominator` when the player sent both.
    pub fn save_player_cue(&mut self, content: &str, cue: &PlayerCue) -> Result<String> {
        cue.check()?;
        self.prepare()?;
        let id = self.unused_id_below("djmdCue", MAX_CUE_ID)?;
        let uuid = self.rng.uuid4();
        let stamp = time::now();
        let memory = cue.is_memory();
        let tx = self.library.connection_mut().transaction_with_behavior(TransactionBehavior::Immediate)?;
        let content_uuid: String = tx
            .query_row("SELECT UUID FROM djmdContent WHERE ID = ?1 AND rb_local_deleted = 0", params![content], |r| r.get(0))
            .optional()?
            .ok_or_else(|| DbError::WriteRefused(format!("no track {content}")))?;
        let usn = next_usn(&tx)?;
        if !memory {
            tx.execute(
                "UPDATE djmdCue SET rb_local_deleted = 1, rb_local_usn = ?1, updated_at = ?2
                 WHERE ContentID = ?3 AND Kind = ?4 AND rb_local_deleted = 0",
                params![usn, stamp, content, i64::from(cue.kind)],
            )?;
        }
        let size = cue.beat_loop.map(|(numerator, denominator)| (i64::from(numerator) << 16) | i64::from(denominator));
        tx.execute(
            "INSERT INTO djmdCue
                (ID, ContentID, InMsec, InFrame, InMpegFrame, InMpegAbs,
                 OutMsec, OutFrame, OutMpegFrame, OutMpegAbs,
                 Kind, Color, ColorTableIndex, ActiveLoop, Comment, BeatLoopSize,
                 CueMicrosec, ContentUUID, UUID,
                 rb_data_status, rb_local_data_status, rb_local_deleted, rb_local_synced,
                 usn, rb_local_usn, created_at, updated_at)
             VALUES (?1, ?2, ?3, 0, 0, 0, ?4, NULL, NULL, NULL,
                     ?5, ?6, ?7, 0, ?8, ?9,
                     NULL, ?10, ?11, 0, 0, 0, 0, NULL, ?12, ?13, ?13)",
            params![
                id,
                content,
                i64::from(cue.in_ms),
                cue.out_ms.map_or(-1, i64::from),
                i64::from(cue.kind),
                if memory { cue.colour.map_or(255, i64::from) } else { -1 },
                if memory { 0 } else { i64::from(cue.color_table_index) },
                cue.comment,
                size,
                content_uuid,
                uuid,
                usn,
                stamp
            ],
        )?;
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(id)
    }

    /// Deletes a cue a player deleted over the link, as rekordbox 7.2.19's
    /// `UiProDJLink::ReceiveDeleteCueEvent` (@`0x1015fc4f4`) finds it
    /// [OBS static]: a hot cue by its slot alone, a memory cue by its kind,
    /// `InMsec` and `OutMsec` (both without an out, or the same out). Only
    /// the first match goes. A memory loop that matches nothing as `Kind` 0
    /// is looked for again as an active loop, `Kind` 4, as
    /// `PSvDBMain::SavUsbCueExt` retries it. Nothing matching is not an
    /// error: rekordbox answers the player with the track's cues either way.
    pub fn delete_player_cue(&mut self, content: &str, cue: &PlayerCue) -> Result<Changed> {
        if cue.kind > 17 {
            return Err(DbError::WriteRefused(format!("{} is not a cue kind rekordbox uses", cue.kind)));
        }
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut().transaction_with_behavior(TransactionBehavior::Immediate)?;
        let find = |kind: u8| -> Result<Option<String>> {
            let found = if cue.is_memory() {
                tx.query_row(
                    "SELECT ID FROM djmdCue WHERE ContentID = ?1 AND Kind = ?2 AND rb_local_deleted = 0
                       AND InMsec = ?3
                       AND (CASE WHEN COALESCE(OutMsec, -1) <= 0 THEN -1 ELSE OutMsec END) = ?4
                     ORDER BY CAST(ID AS INTEGER) LIMIT 1",
                    params![content, i64::from(kind), i64::from(cue.in_ms), cue.out_ms.map_or(-1, i64::from)],
                    |r| r.get(0),
                )
            } else {
                tx.query_row(
                    "SELECT ID FROM djmdCue WHERE ContentID = ?1 AND Kind = ?2 AND rb_local_deleted = 0
                     ORDER BY CAST(ID AS INTEGER) LIMIT 1",
                    params![content, i64::from(kind)],
                    |r| r.get(0),
                )
            };
            Ok(found.optional()?)
        };
        let mut target = find(cue.kind)?;
        if target.is_none() && cue.kind == 0 && cue.out_ms.is_some() {
            target = find(4)?;
        }
        let Some(target) = target else {
            return Ok(Changed { rows: 0, usn: 0 });
        };
        let usn = next_usn(&tx)?;
        let rows = tx.execute(
            "UPDATE djmdCue SET rb_local_deleted = 1, rb_local_usn = ?1, updated_at = ?2 WHERE ID = ?3",
            params![usn, stamp, target],
        )?;
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    // -------------------------------------------------------------- metadata

    /// Sets a track's rating, 0 to 5 stars.
    pub fn set_rating(&mut self, content: &str, stars: u8) -> Result<Changed> {
        if stars > 5 {
            return Err(DbError::WriteRefused(format!("{stars} is not a rating between 0 and 5")));
        }
        // Stars as they are. The reference library holds 0 to 5 and nothing
        // else across 38,681 rows [OBS]; the multiples of 51 are the XML
        // export's scale, not the database's.
        self.touch_content(content, "Rating", &Value::Integer(i64::from(stars)))
    }

    /// Sets several tracks' ratings in one transaction: either every track
    /// takes its stars or none does. Each row gets its own USN, as
    /// [`Self::set_rating`] gives it, and those USNs are returned in order so
    /// a caller can later tell whether anything touched a row since.
    ///
    /// A track listed twice, or one the library no longer holds, refuses the
    /// whole call rather than writing part of it.
    pub fn set_ratings(&mut self, ratings: &[(String, u8)]) -> Result<Vec<i64>> {
        if let Some((_, stars)) = ratings.iter().find(|(_, stars)| *stars > 5) {
            return Err(DbError::WriteRefused(format!("{stars} is not a rating between 0 and 5")));
        }
        let mut seen = std::collections::HashSet::new();
        if let Some((id, _)) = ratings.iter().find(|(id, _)| !seen.insert(id.as_str())) {
            return Err(DbError::WriteRefused(format!("track {id} is listed twice")));
        }
        if ratings.is_empty() { return Ok(Vec::new()); }
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut usns = Vec::with_capacity(ratings.len());
        for (id, stars) in ratings {
            let usn = next_usn(&tx)?;
            let rows = tx.execute(
                "UPDATE djmdContent SET Rating = ?1, rb_local_usn = ?2, updated_at = ?3
                 WHERE ID = ?4 AND rb_local_deleted = 0",
                params![i64::from(*stars), usn, stamp, id],
            )?;
            if rows != 1 {
                return Err(DbError::WriteRefused(format!("track {id} is not in the library")));
            }
            set_counter(&tx, usn)?;
            usns.push(usn);
        }
        tx.commit()?;
        Ok(usns)
    }

    /// Puts back the stars [`Self::set_ratings`] replaced, for each row that
    /// still holds exactly what that call wrote (its stars and its USN).
    /// A row anything has touched since is left as it is, and its id is
    /// returned, so a rollback never overwrites a later edit.
    pub fn restore_ratings(&mut self, rows: &[RatingRestore]) -> Result<Vec<String>> {
        if let Some(row) = rows.iter().find(|row| row.stars > 5 || row.written_stars > 5) {
            return Err(DbError::WriteRefused(format!("{} is not a rating between 0 and 5", row.stars.max(row.written_stars))));
        }
        if rows.is_empty() { return Ok(Vec::new()); }
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut left = Vec::new();
        for row in rows {
            let current = tx.query_row(
                "SELECT COALESCE(Rating, 0), rb_local_usn FROM djmdContent WHERE ID = ?1 AND rb_local_deleted = 0",
                [&row.id],
                |r| Ok((r.get::<_, u32>(0)?, r.get::<_, Option<i64>>(1)?)),
            ).optional()?;
            let Some(current) = current else { continue };
            if current != (u32::from(row.written_stars), Some(row.written_usn)) {
                left.push(row.id.clone());
                continue;
            }
            let usn = next_usn(&tx)?;
            tx.execute(
                "UPDATE djmdContent SET Rating = ?1, rb_local_usn = ?2, updated_at = ?3 WHERE ID = ?4",
                params![i64::from(row.stars), usn, stamp, row.id],
            )?;
            set_counter(&tx, usn)?;
        }
        tx.commit()?;
        Ok(left)
    }

    /// [`Self::set_rating`] as an edit to undo; a track already at `stars`
    /// is left as it is (see [`Self::set_field_with_undo`]).
    pub fn set_rating_with_undo(&mut self, content: &str, stars: u8) -> Result<(Changed, TrackEdit)> {
        if stars <= 5 && self.row_shows(content, "COALESCE(c.Rating, 0)", &Value::Integer(i64::from(stars)))? {
            return self.unchanged_edit(content, "Rating");
        }
        self.track_edit(content, "Rating", |writer| writer.set_rating(content, stars))
    }

    /// Sets a track's tempo, BPM x100, as a grid edit that changed the tempo
    /// records it. [`Writer::set_bpm`] is the other way round: a BPM typed
    /// over, which retimes the grid to match.
    ///
    /// The same column [`Writer::register_analysis`] writes, and the same
    /// value: `djmdContent.BPM` is the grid's tempo x100 on every one of
    /// the reference library's analysed rows [OBS]. The grid itself lives
    /// in the `.DAT`, which the caller rewrites first; this keeps the row in
    /// step with it. Zero is refused — a track with a grid has a tempo.
    pub fn set_bpm_x100(&mut self, content: &str, bpm_x100: u32) -> Result<Changed> {
        if bpm_x100 == 0 {
            return Err(DbError::WriteRefused("a grid's tempo cannot be zero".to_owned()));
        }
        self.touch_content(content, "BPM", &Value::Integer(i64::from(bpm_x100)))
    }

    /// Update only the BPM column, including the Info editor's zero marker.
    /// This deliberately leaves analysis bytes and `AnalysisUpdated` unchanged;
    /// a caller retiming a grid must use `save_grid_revision` instead.
    pub fn set_bpm_metadata(&mut self, content: &str, expected_bpm: u32, expected_analysis: &str, bpm_x100: u32) -> Result<Changed> {
        self.prepare()?;
        let tx = self.library.connection_mut().transaction_with_behavior(TransactionBehavior::Immediate)?;
        let usn = next_usn(&tx)?;
        let rows = tx.execute("UPDATE djmdContent SET BPM=?2, rb_local_usn=?3, updated_at=?4 WHERE ID=?1 AND rb_local_deleted=0 AND COALESCE(BPM,0)=?5 AND COALESCE(AnalysisDataPath,'')=?6",
            params![content, bpm_x100, usn, time::now(), expected_bpm, expected_analysis])?;
        if rows != 1 { return Err(DbError::WriteRefused("The track's BPM or analysis changed. Reload it before editing.".into())); }
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    /// Sets a track's comment.
    pub fn set_comment(&mut self, content: &str, comment: &str) -> Result<Changed> {
        self.touch_content(content, "Commnt", &Value::Text(comment.to_owned()))
    }

    /// [`Self::set_comment`] as an edit to undo; a track whose comment is
    /// already `comment` is left as it is (see [`Self::set_field_with_undo`]).
    pub fn set_comment_with_undo(&mut self, content: &str, comment: &str) -> Result<(Changed, TrackEdit)> {
        if self.row_shows(content, "COALESCE(c.Commnt, '')", &Value::Text(comment.to_owned()))? {
            return self.unchanged_edit(content, "Commnt");
        }
        self.track_edit(content, "Commnt", |writer| writer.set_comment(content, comment))
    }

    /// Sets a track's colour, or clears it with `None`.
    pub fn set_color(&mut self, content: &str, color: Option<&str>) -> Result<Changed> {
        self.touch_content(
            content,
            "ColorID",
            &color.map_or(Value::Null, |c| Value::Text(c.to_owned())),
        )
    }

    /// [`Self::set_color`] as an edit to undo; a track already in that
    /// colour is left as it is (see [`Self::set_field_with_undo`]). No
    /// colour is `0`, and NULL or empty reads as it.
    pub fn set_color_with_undo(&mut self, content: &str, color: Option<&str>) -> Result<(Changed, TrackEdit)> {
        let wanted = match color.map(str::trim) {
            None | Some("") => Some(0),
            Some(id) => id.parse::<i64>().ok(),
        };
        if let Some(wanted) = wanted {
            if self.row_shows(content, "COALESCE(CAST(NULLIF(c.ColorID, '') AS INTEGER), 0)", &Value::Integer(wanted))? {
                return self.unchanged_edit(content, "ColorID");
            }
        }
        self.track_edit(content, "ColorID", |writer| writer.set_color(content, color))
    }

    /// Sets one of the information panel's editable fields.
    ///
    /// Plain columns are written as they are; a reference field finds or
    /// makes its lookup row with [`intern`] — the same shape [`Self::import_file`]
    /// gives a new track's artist, album, genre and label — and points the
    /// track at it, in one transaction. An empty value clears the reference to
    /// `""`, as rekordbox 7.2.14 writes a Composer or Remixer box emptied in
    /// its Information Window [OBS: chris-win11, #279; the other reference
    /// boxes go through the same `modifyTrackData` string path, ASSUME]. The
    /// reference library also holds NULL for an absent artist; both read as
    /// none.
    ///
    /// The key is found, never made: `djmdKey` rows carry a `Seq` whose rule
    /// is not known, so a name that is not already there is refused. An empty
    /// key clears to NULL [UNKNOWN: what rekordbox writes for a cleared key].
    ///
    /// An emptied number box is written as zero, as rekordbox writes an
    /// emptied Year box [OBS: chris-win11, #279]. Anything else that does
    /// not parse is refused rather than written as zero: a typo in the year
    /// box must not erase the year.
    pub fn set_field(&mut self, content: &str, field: TrackField, value: &str) -> Result<Changed> {
        match field {
            TrackField::Title => self.touch_content(content, "Title", &Value::Text(value.to_owned())),
            TrackField::Lyricist => {
                self.touch_content(content, "Lyricist", &Value::Text(value.to_owned()))
            }
            TrackField::Year | TrackField::TrackNumber | TrackField::DiscNumber | TrackField::PlayCount => {
                match (field_column(field), number_max(field)) {
                    (Some(column), Some(max)) => self.touch_number(content, column, value, max),
                    _ => Err(DbError::WriteRefused(format!("{field:?} is not a number"))),
                }
            }
            TrackField::Artist => self.touch_reference(content, "ArtistID", "djmdArtist", value),
            TrackField::OriginalArtist => {
                self.touch_reference(content, "OrgArtistID", "djmdArtist", value)
            }
            TrackField::Composer => self.touch_reference(content, "ComposerID", "djmdArtist", value),
            TrackField::Remixer => self.touch_reference(content, "RemixerID", "djmdArtist", value),
            TrackField::Album => self.touch_reference(content, "AlbumID", "djmdAlbum", value),
            TrackField::Genre => self.touch_reference(content, "GenreID", "djmdGenre", value),
            TrackField::Label => self.touch_reference(content, "LabelID", "djmdLabel", value),
            TrackField::Key => self.touch_key(content, value),
            TrackField::Bpm => self.set_bpm(content, value),
        }
    }

    /// Finds a detected musical key, creating its lookup row when this
    /// library has not encountered that key before.
    ///
    /// Unlike [`Self::set_field`], this is deliberately only for a result
    /// produced by the analyser. A typed key is still required to name an
    /// existing rekordbox key, but a new or sparsely imported library starts
    /// with no `djmdKey` rows at all and must be able to retain analysis.
    pub fn ensure_detected_key(&mut self, name: &str) -> Result<()> {
        self.prepare()?;
        let name = name.trim();
        if name.is_empty() {
            return Ok(());
        }
        let stamp = time::now();
        let _ = intern(
            self.library.connection(),
            "djmdKey",
            "ScaleName",
            name,
            &mut self.rng,
            &stamp,
        )?;
        Ok(())
    }

    /// Writes one information-panel field and retains its exact stored value.
    /// BPM is deliberately excluded: it owns analysis-file history in the
    /// grid editor rather than this database-only history.
    ///
    /// A track that already shows `value` is not written: its row, USN and
    /// `updated_at` stay as they are, and the edit returned is empty. That is
    /// how rekordbox's Information Window writes a multiple selection: it
    /// compares each selected track's value with the new one and hands only
    /// the tracks that differ to `DatabaseIF::modifyTrackData` [static:
    /// 7.2.19 `TrackInfoConcreteMediator::updateDB` @0x100371814 (text),
    /// @0x100371a84 and @0x100371e98 (numbers)]. Observed on rekordbox
    /// 7.2.14: Remixer set to "R1" on three tracks, one of which already
    /// had it, rewrote the other two and left that one's `rb_local_usn` and
    /// `updated_at` alone [OBS: chris-win11, #279].
    pub fn set_field_with_undo(
        &mut self,
        content: &str,
        field: TrackField,
        value: &str,
    ) -> Result<(Changed, TrackEdit)> {
        let column = field_column(field).ok_or_else(|| {
            DbError::WriteRefused("BPM history belongs to the beat grid editor".to_owned())
        })?;
        if self.already_shows(content, field, value)? {
            return self.unchanged_edit(content, column);
        }
        self.track_edit(content, column, |writer| writer.set_field(content, field, value))
    }

    /// Whether `content` already shows `value` in `field`, compared as the
    /// panel shows it: a reference by its name, NULL as empty or zero. A
    /// value the writer would refuse never matches, so the refusal still
    /// comes from [`Self::set_field`].
    fn already_shows(&self, content: &str, field: TrackField, value: &str) -> Result<bool> {
        let text = |column: &str| (format!("COALESCE(c.{column}, '')"), Value::Text(value.to_owned()));
        let name = |column: &str, table: &str, name_column: &str| {
            (
                format!("COALESCE((SELECT {name_column} FROM {table} WHERE ID = c.{column}), '')"),
                Value::Text(value.trim().to_owned()),
            )
        };
        let (expression, wanted) = match field {
            TrackField::Title => text("Title"),
            TrackField::Lyricist => text("Lyricist"),
            TrackField::Year | TrackField::TrackNumber | TrackField::DiscNumber | TrackField::PlayCount => {
                let (Some(column), Some(max)) = (field_column(field), number_max(field)) else {
                    return Ok(false);
                };
                let Ok(n) = parse_number(value, max) else { return Ok(false) };
                (format!("COALESCE(c.{column}, 0)"), Value::Integer(n))
            }
            TrackField::Artist => name("ArtistID", "djmdArtist", "Name"),
            TrackField::OriginalArtist => name("OrgArtistID", "djmdArtist", "Name"),
            TrackField::Composer => name("ComposerID", "djmdArtist", "Name"),
            TrackField::Remixer => name("RemixerID", "djmdArtist", "Name"),
            TrackField::Album => name("AlbumID", "djmdAlbum", "Name"),
            TrackField::Genre => name("GenreID", "djmdGenre", "Name"),
            TrackField::Label => name("LabelID", "djmdLabel", "Name"),
            TrackField::Key => name("KeyID", "djmdKey", "ScaleName"),
            TrackField::Bpm => return Ok(false),
        };
        self.row_shows(content, &expression, &wanted)
    }

    /// Whether `expression`, over the track's `djmdContent` row as `c`,
    /// equals `wanted`. A track that is not there shows nothing.
    fn row_shows(&self, content: &str, expression: &str, wanted: &Value) -> Result<bool> {
        let same: Option<bool> = self
            .library
            .connection()
            .query_row(
                &format!("SELECT ({expression}) = ?2 FROM djmdContent c WHERE c.ID = ?1 AND c.rb_local_deleted = 0"),
                params![content, wanted],
                |r| r.get(0),
            )
            .optional()?;
        Ok(same == Some(true))
    }

    /// The edit for a track left as it was: nothing written, nothing to undo.
    fn unchanged_edit(&self, content: &str, column: &'static str) -> Result<(Changed, TrackEdit)> {
        let value = self.track_value(content, column)?;
        Ok((
            Changed::default(),
            TrackEdit { content: content.to_owned(), column, before: value.clone(), after: value },
        ))
    }

    /// Whether `content` is a track in the library: a row that is there and
    /// not soft-deleted.
    pub fn has_track(&self, content: &str) -> Result<bool> {
        content_exists(self.library.connection(), content)
    }

    /// Puts back the value a track had before `edit`. Refused with
    /// [`DbError::Conflict`], writing nothing, unless the track still holds
    /// the value the edit left: see [`Self::check_track_edit`].
    pub fn undo_track_edit(&mut self, edit: &TrackEdit) -> Result<Changed> {
        self.check_track_edit(edit, true)?;
        self.touch_content(&edit.content, edit.column, &edit.before)
    }

    /// Writes `edit`'s value again after it was undone, under the same
    /// condition as [`Self::undo_track_edit`] the other way round.
    pub fn redo_track_edit(&mut self, edit: &TrackEdit) -> Result<Changed> {
        self.check_track_edit(edit, false)?;
        self.touch_content(&edit.content, edit.column, &edit.after)
    }

    /// Whether Undo (`undo`) or Redo of `edit` would overwrite only the
    /// value the history knows the track holds: the edit's `after` for Undo,
    /// its `before` for Redo. Anything else was written since by something
    /// the history does not record (a player over LINK, a USB import,
    /// rekordbox), and putting the old value back would lose it without a
    /// word, so it is a [`DbError::Conflict`] instead (#506).
    ///
    /// Compared by `IS` in SQL, as the column's affinity compares: NULL
    /// equals NULL, and 4 equals 4.0 in a numeric column.
    pub fn check_track_edit(&self, edit: &TrackEdit, undo: bool) -> Result<()> {
        if !WRITABLE_COLUMNS.contains(&edit.column) {
            return Err(DbError::WriteRefused(format!("{} is not writable", edit.column)));
        }
        if edit.column == "BPM" && !can_reload_tempo(self.library.connection(), &edit.content)? {
            return Err(DbError::Conflict("the track now has analysis".to_owned()));
        }
        let expected = if undo { &edit.after } else { &edit.before };
        let same: Option<bool> = self.library.connection().query_row(
            &format!("SELECT (`{}` IS ?2) FROM djmdContent WHERE ID = ?1 AND rb_local_deleted = 0", edit.column),
            params![edit.content, expected],
            |row| row.get(0),
        ).optional()?;
        match same {
            Some(true) => Ok(()),
            Some(false) => Err(DbError::Conflict("the track has changed since".to_owned())),
            None => Err(DbError::Conflict("the track is no longer in the collection".to_owned())),
        }
    }

    fn track_edit(
        &mut self,
        content: &str,
        column: &'static str,
        write: impl FnOnce(&mut Self) -> Result<Changed>,
    ) -> Result<(Changed, TrackEdit)> {
        let before = self.track_value(content, column)?;
        let changed = write(self)?;
        let after = self.track_value(content, column)?;
        Ok((changed, TrackEdit { content: content.to_owned(), column, before, after }))
    }

    fn track_value(&self, content: &str, column: &'static str) -> Result<Value> {
        if !WRITABLE_COLUMNS.contains(&column) {
            return Err(DbError::WriteRefused(format!("{column} is not writable")));
        }
        self.library.connection().query_row(
            &format!("SELECT `{column}` FROM djmdContent WHERE ID = ?1 AND rb_local_deleted = 0"),
            params![content],
            |row| row.get(0),
        ).map_err(Into::into)
    }

    // ---------------------------------------------------------------- my tag

    /// Sets the My Tags on a track to exactly `tags`: memberships not in
    /// the set are soft-deleted, new ones added on the end of each tag's
    /// list. Rows in the shape pyrekordbox documents for `djmdSongMyTag`
    /// [DOC; the reference library held none to transcribe]. A tag id the
    /// library does not hold is refused before anything is written.
    pub fn set_my_tags(&mut self, content: &str, tags: &[String]) -> Result<Changed> {
        self.update_my_tags_with_undo(content, tags, MyTagOperation::Replace).map(|(changed, _)| changed)
    }

    /// Membership reads, validation and writes share one immediate transaction.
    /// Add/remove preserve unrelated assignments, including changes made since
    /// a companion last read the collection. Duplicate inputs are harmless.
    pub fn update_my_tags_with_undo(
        &mut self,
        content: &str,
        tags: &[String],
        operation: MyTagOperation,
    ) -> Result<(Changed, TrackTagEdit)> {
        self.prepare()?;
        let mut tags = tags.to_vec();
        tags.sort();
        tags.dedup();
        let stamp = time::now();
        let mut ids: Vec<(String, String)> = Vec::with_capacity(tags.len());
        for _ in &tags {
            ids.push((self.rng.uuid4(), self.rng.uuid4()));
        }
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !content_exists(&tx, content)? {
            return Err(DbError::WriteRefused(format!("no track {content}")));
        }
        for tag in &tags {
            let known: i64 = tx.query_row(
                "SELECT COUNT(*) FROM djmdMyTag WHERE ID = ?1 AND Attribute = 0 AND rb_local_deleted = 0",
                params![tag],
                |r| r.get(0),
            )?;
            if known == 0 {
                return Err(DbError::WriteRefused(format!("no My Tag {tag}")));
            }
        }
        let mut stmt = tx.prepare(
            "SELECT MyTagID FROM djmdSongMyTag WHERE ContentID = ?1 AND rb_local_deleted = 0 ORDER BY MyTagID",
        )?;
        let current: Vec<String> = stmt
            .query_map(params![content], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?;
        drop(stmt);
        let mut after = match operation {
            MyTagOperation::Replace => tags.clone(),
            MyTagOperation::Add => current.iter().chain(&tags).cloned().collect(),
            MyTagOperation::Remove => current.iter().filter(|tag| !tags.contains(tag)).cloned().collect(),
        };
        after.sort();
        after.dedup();
        let mut rows = 0;
        let mut usn = next_usn(&tx)?;
        for gone in current.iter().filter(|t| !after.contains(t)) {
            usn = next_usn(&tx)?;
            rows += tx.execute(
                "UPDATE djmdSongMyTag SET rb_local_deleted = 1, rb_local_usn = ?1, updated_at = ?2
                 WHERE ContentID = ?3 AND MyTagID = ?4 AND rb_local_deleted = 0",
                params![usn, stamp, content, gone],
            )?;
        }
        for (tag, (id, uuid)) in tags.iter().zip(&ids) {
            if current.contains(tag) || !after.contains(tag) {
                continue;
            }
            let track_no: i64 = tx.query_row(
                "SELECT COALESCE(MAX(TrackNo), 0) + 1 FROM djmdSongMyTag WHERE MyTagID = ?1 AND rb_local_deleted = 0",
                params![tag],
                |r| r.get(0),
            )?;
            usn = next_usn(&tx)?;
            rows += tx.execute(
                "INSERT INTO djmdSongMyTag
                    (ID, MyTagID, ContentID, TrackNo, UUID,
                     rb_data_status, rb_local_data_status, rb_local_deleted, rb_local_synced,
                     usn, rb_local_usn, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 0, 0, 0, 0, NULL, ?6, ?7, ?7)",
                params![id, tag, content, track_no, uuid, usn, stamp],
            )?;
        }
        if rows > 0 {
            set_counter(&tx, usn)?;
        }
        tx.commit()?;
        Ok((Changed { rows, usn }, TrackTagEdit { content: content.to_owned(), before: current, after }))
    }

    pub fn set_my_tags_with_undo(
        &mut self,
        content: &str,
        tags: &[String],
    ) -> Result<(Changed, TrackTagEdit)> {
        self.update_my_tags_with_undo(content, tags, MyTagOperation::Replace)
    }

    /// Puts back a track's My Tags as they were before `edit`, refused as a
    /// [`DbError::Conflict`] unless they are still the set it left.
    pub fn undo_tag_edit(&mut self, edit: &TrackTagEdit) -> Result<Changed> {
        self.check_tag_edit(edit, true)?;
        self.set_my_tags(&edit.content, &edit.before)
    }

    pub fn redo_tag_edit(&mut self, edit: &TrackTagEdit) -> Result<Changed> {
        self.check_tag_edit(edit, false)?;
        self.set_my_tags(&edit.content, &edit.after)
    }

    /// Whether the track still has exactly the My Tags Undo (`undo`) or
    /// Redo of `edit` expects, as [`Self::check_track_edit`] does for a
    /// column.
    pub fn check_tag_edit(&self, edit: &TrackTagEdit, undo: bool) -> Result<()> {
        if !content_exists(self.library.connection(), &edit.content)? {
            return Err(DbError::Conflict("the track is no longer in the collection".to_owned()));
        }
        let mut expected = if undo { edit.after.clone() } else { edit.before.clone() };
        let mut current = self.track_tags(&edit.content)?;
        // As sets: a duplicate live row for one tag (possible in a library
        // another program wrote) is still one tag.
        expected.sort();
        expected.dedup();
        current.sort();
        current.dedup();
        if current == expected {
            Ok(())
        } else {
            Err(DbError::Conflict("the track's My Tags have changed since".to_owned()))
        }
    }

    fn track_tags(&self, content: &str) -> Result<Vec<String>> {
        let mut statement = self.library.connection().prepare(
            "SELECT MyTagID FROM djmdSongMyTag
             WHERE ContentID = ?1 AND rb_local_deleted = 0 ORDER BY MyTagID",
        )?;
        let tags: Vec<String> = statement.query_map(params![content], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(tags)
    }

    /// Puts one My Tag on a track or takes it off, leaving its others as
    /// they are: a tick in the My Tag panel, which rekordbox applies to each
    /// selected track (`BrowseMyTagView::onCheckButton` calls
    /// `putMyTagOnTrack` or `removeMyTagFromTrack` with the selection,
    /// 7.2.19 static analysis). A track that already has it, or lacks it,
    /// is left alone and its edit comes back empty.
    pub fn put_my_tag_with_undo(
        &mut self,
        content: &str,
        tag: &str,
        on: bool,
    ) -> Result<(Changed, TrackTagEdit)> {
        let before = self.track_tags(content)?;
        let has = before.iter().any(|t| t == tag);
        if has == on {
            let edit = TrackTagEdit { content: content.to_owned(), before: before.clone(), after: before };
            return Ok((Changed { rows: 0, usn: 0 }, edit));
        }
        let next: Vec<String> = if on {
            before.iter().cloned().chain(std::iter::once(tag.to_owned())).collect()
        } else {
            before.iter().filter(|t| *t != tag).cloned().collect()
        };
        let changed = self.set_my_tags(content, &next)?;
        let after = self.track_tags(content)?;
        Ok((changed, TrackTagEdit { content: content.to_owned(), before, after }))
    }

    /// Writes a track's My Tags into its comment, as rekordbox does after a
    /// My Tag edit while Add "My Tag" to the "Comments" is on (#605; see
    /// [`crate::my_tag_comment`]): the comment up to its first ` /* `, then
    /// the track's tags. A comment that already reads so is left alone and
    /// its edit is empty.
    ///
    /// The tags are in the order they were put on the track: rekordbox
    /// reads a track's `djmdSongMyTag` rows with no `ORDER BY`
    /// (`AppSyncDBController::updateMyTagInfoOnTracks` @0x100a60530) and
    /// adds a new tag to the end of that list [ASSUME: SQLite returns them
    /// in rowid order]. A membership of a tag that is not in a live
    /// category has no name and is passed over.
    pub fn refresh_my_tag_comment_with_undo(&mut self, content: &str) -> Result<(Changed, TrackEdit)> {
        let conn = self.library.connection();
        let comment: Option<String> = conn.query_row(
            "SELECT COALESCE(Commnt, '') FROM djmdContent WHERE ID = ?1 AND rb_local_deleted = 0",
            params![content],
            |r| r.get(0),
        ).optional()?;
        let Some(comment) = comment else {
            return Err(DbError::WriteRefused(format!("no track {content}")));
        };
        let mut statement = conn.prepare(
            "SELECT COALESCE(t.Name, '') FROM djmdSongMyTag s
             LEFT JOIN djmdMyTag t ON t.ID = s.MyTagID AND t.rb_local_deleted = 0
                 AND t.ParentID IN (SELECT ID FROM djmdMyTag WHERE ParentID = 'root' AND rb_local_deleted = 0)
             WHERE s.ContentID = ?1 AND s.rb_local_deleted = 0
             ORDER BY s.rowid",
        )?;
        let names: Vec<String> = statement.query_map(params![content], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        drop(statement);
        let next = crate::my_tag_comment::refreshed(&comment, names.iter().map(String::as_str));
        self.set_comment_with_undo(content, &next)
    }

    /// Turning Add "My Tag" to the "Comments" on (`on`) or off, as
    /// rekordbox's `WriteOrEraseMyTagWindow::run` @0x101fe92a4 does it
    /// (#605): every track that has a My Tag gets the block written with
    /// its tags in the My Tag panel's order, or taken off. A track with no
    /// My Tag, or whose comment already reads so, is left as it is.
    ///
    /// One transaction; each rewritten row takes the next update number, as
    /// rekordbox calls `modifyTrackData` once per track. The edits returned
    /// are the rows written, for one Undo of the whole run.
    pub fn write_my_tag_comments_with_undo(&mut self, on: bool) -> Result<(Changed, Vec<TrackEdit>)> {
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // The panel: categories by `Seq`, then each one's tags by `Seq`
        // (`getMyTagList`, "... ParentID = 'root' order by Seq" and
        // "... ParentID = %lu order by Seq").
        let mut statement = tx.prepare(
            "SELECT t.ID, COALESCE(t.Name, '') FROM djmdMyTag t
             JOIN djmdMyTag c ON c.ID = t.ParentID AND c.ParentID = 'root' AND c.rb_local_deleted = 0
             WHERE t.rb_local_deleted = 0
             ORDER BY c.Seq, c.ID, t.Seq, t.ID",
        )?;
        let panel: Vec<(String, String)> = statement.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        drop(statement);
        let mut statement = tx.prepare(
            "SELECT s.ContentID, s.MyTagID FROM djmdSongMyTag s
             JOIN djmdContent c ON c.ID = s.ContentID AND c.rb_local_deleted = 0
             WHERE s.rb_local_deleted = 0
             ORDER BY s.ContentID",
        )?;
        let memberships: Vec<(String, String)> = statement.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        drop(statement);
        let mut tracks: std::collections::BTreeMap<String, Vec<String>> = std::collections::BTreeMap::new();
        for (content, tag) in memberships {
            tracks.entry(content).or_default().push(tag);
        }
        let mut edits = Vec::new();
        let mut rows = 0;
        let mut usn = 0;
        let mut next = None;
        for (content, tags) in &tracks {
            let before: Value = tx.query_row(
                "SELECT Commnt FROM djmdContent WHERE ID = ?1 AND rb_local_deleted = 0",
                params![content],
                |r| r.get(0),
            )?;
            let comment = match &before {
                Value::Text(text) => text.clone(),
                _ => String::new(),
            };
            let after = if on {
                let names = panel.iter().filter(|(id, _)| tags.contains(id)).map(|(_, name)| name.as_str());
                crate::my_tag_comment::written(&comment, names)
            } else {
                crate::my_tag_comment::erased(&comment).to_owned()
            };
            if after == comment {
                continue;
            }
            let this = match next {
                Some(n) => n,
                None => next_usn(&tx)?,
            };
            rows += tx.execute(
                "UPDATE djmdContent SET Commnt = ?1, rb_local_usn = ?2, updated_at = ?3
                 WHERE ID = ?4 AND rb_local_deleted = 0",
                params![after, this, stamp, content],
            )?;
            usn = this;
            next = Some(this + 1);
            edits.push(TrackEdit { content: content.clone(), column: "Commnt", before, after: Value::Text(after) });
        }
        if rows > 0 {
            set_counter(&tx, usn)?;
        }
        tx.commit()?;
        Ok((Changed { rows, usn }, edits))
    }

    /// Undoes (`undo`) or redoes every step of `edits` in one transaction:
    /// all of them, or, when any track no longer holds the value the step
    /// expects ([`Self::check_track_edit`]), none, refused as a
    /// [`DbError::Conflict`]. For a run of many tracks, such as the comments
    /// [`Self::write_my_tag_comments_with_undo`] rewrote.
    pub fn step_track_edits_at_once(&mut self, edits: &[TrackEdit], undo: bool) -> Result<Changed> {
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for edit in edits {
            if !WRITABLE_COLUMNS.contains(&edit.column) {
                return Err(DbError::WriteRefused(format!("{} is not writable", edit.column)));
            }
            let expected = if undo { &edit.after } else { &edit.before };
            let same: Option<bool> = tx.query_row(
                &format!("SELECT (`{}` IS ?2) FROM djmdContent WHERE ID = ?1 AND rb_local_deleted = 0", edit.column),
                params![edit.content, expected],
                |row| row.get(0),
            ).optional()?;
            match same {
                Some(true) => {}
                Some(false) => return Err(DbError::Conflict("the track has changed since".to_owned())),
                None => return Err(DbError::Conflict("the track is no longer in the collection".to_owned())),
            }
        }
        let mut rows = 0;
        let mut usn = 0;
        let mut next = None;
        let ordered: Vec<&TrackEdit> = if undo { edits.iter().rev().collect() } else { edits.iter().collect() };
        for edit in ordered {
            let this = match next {
                Some(n) => n,
                None => next_usn(&tx)?,
            };
            let value = if undo { &edit.before } else { &edit.after };
            rows += tx.execute(
                &format!(
                    "UPDATE djmdContent SET `{}` = ?1, rb_local_usn = ?2, updated_at = ?3
                     WHERE ID = ?4 AND rb_local_deleted = 0",
                    edit.column
                ),
                params![value, this, stamp, edit.content],
            )?;
            usn = this;
            next = Some(this + 1);
        }
        if rows > 0 {
            set_counter(&tx, usn)?;
        }
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    /// Adding My Tag: a new tag at the end of `category`, named as
    /// rekordbox names one, and its id and name returned.
    ///
    /// The row is rekordbox's `AppSyncDBController::addNewMyTag` (7.2.19
    /// arm64 @0x100a60e0c, static analysis): a random 32-bit id that is not
    /// 0 to 4 (the categories' ids) nor `0xFFFFFFFF`, a new UUID, `Seq` one
    /// past the category's highest (1 in an empty one), `Attribute` 0 and the
    /// category's id as `ParentID`. A library rekordbox 7 made holds its
    /// default tags in exactly that shape [OBS]. rekordbox does not look for
    /// a clash before inserting; this does, since the id is the key.
    ///
    /// The `+` is greyed once a category holds [`MY_TAG_LIMIT`] tags
    /// (`MyTagItemComponent::isActiveButton` @0x10066c940 against the 50 the
    /// view's constructor sets), so a write past that is refused here too.
    pub fn create_my_tag(&mut self, category: &str) -> Result<NewMyTag> {
        self.prepare()?;
        let conn = self.library.connection();
        let is_category: i64 = conn.query_row(
            "SELECT COUNT(*) FROM djmdMyTag
             WHERE ID = ?1 AND Attribute = 1 AND ParentID = 'root' AND rb_local_deleted = 0",
            params![category],
            |r| r.get(0),
        )?;
        if is_category == 0 {
            return Err(DbError::WriteRefused(format!("no My Tag category {category}")));
        }
        let names = my_tag_names_under(conn, category)?;
        if names.len() >= MY_TAG_LIMIT {
            return Err(DbError::WriteRefused(format!(
                "a My Tag category holds at most {MY_TAG_LIMIT} tags"
            )));
        }
        let name = new_my_tag_name(&names);
        let id = self.unused_my_tag_id()?;
        let uuid = self.rng.uuid4();
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let seq: i64 = tx.query_row(
            "SELECT COALESCE(MAX(Seq), 0) + 1 FROM djmdMyTag
             WHERE ParentID = ?1 AND rb_local_deleted = 0",
            params![category],
            |r| r.get(0),
        )?;
        let usn = next_usn(&tx)?;
        tx.execute(
            "INSERT INTO djmdMyTag
                (ID, Seq, Name, Attribute, ParentID, UUID,
                 rb_data_status, rb_local_data_status, rb_local_deleted, rb_local_synced,
                 usn, rb_local_usn, created_at, updated_at)
             VALUES (?1, ?2, ?3, 0, ?4, ?5, 0, 0, 0, 0, NULL, ?6, ?7, ?7)",
            params![id, seq, name, category, uuid, usn, stamp],
        )?;
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(NewMyTag { id, name })
    }

    /// Renames a My Tag or a category.
    ///
    /// rekordbox writes the new name over the old one and nothing else
    /// (`AppSyncDBController::modifyMyTagName` @0x100a62234). Its panel
    /// writes nothing for an empty name, and refuses a name another row
    /// under the same parent already has, matched exactly, with "An item
    /// with the same name already exists!" (`BrowseMyTagView::
    /// didChangeLabelText` @0x10066cce0, `isExistSameNameTag` @0x10066e98c).
    pub fn rename_my_tag(&mut self, id: &str, name: &str) -> Result<Changed> {
        self.prepare()?;
        if name.is_empty() {
            return Err(DbError::WriteRefused("a My Tag needs a name".to_owned()));
        }
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row: Option<(String, String)> = tx.query_row(
            "SELECT COALESCE(ParentID, ''), COALESCE(Name, '') FROM djmdMyTag
             WHERE ID = ?1 AND rb_local_deleted = 0",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        ).optional()?;
        let Some((parent, current)) = row else {
            return Err(DbError::WriteRefused(format!("no My Tag {id}")));
        };
        if current == name {
            return Ok(Changed { rows: 0, usn: 0 });
        }
        let clash: i64 = tx.query_row(
            "SELECT COUNT(*) FROM djmdMyTag
             WHERE ParentID = ?1 AND ID <> ?2 AND Name = ?3 AND rb_local_deleted = 0",
            params![parent, id, name],
            |r| r.get(0),
        )?;
        if clash > 0 {
            return Err(DbError::WriteRefused(MY_TAG_NAME_TAKEN.to_owned()));
        }
        let usn = next_usn(&tx)?;
        let rows = tx.execute(
            "UPDATE djmdMyTag SET Name = ?1, rb_local_usn = ?2, updated_at = ?3
             WHERE ID = ?4 AND rb_local_deleted = 0",
            params![name, usn, stamp, id],
        )?;
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    /// Deletes a My Tag: its row, every track's membership of it, and the
    /// gap it leaves in its category's `Seq`.
    ///
    /// rekordbox's `AppSyncDBController::deleteMyTag` @0x100a615c8 refuses a
    /// category, marks the tag deleted (`DeleteEntity` takes the row to its
    /// delete status rather than removing it), renumbers what is left under
    /// the category to `Seq` 1..N, touching only the rows whose number
    /// changes, under one update number (`SongListRepositoryBase::
    /// updateRenumberSeq` @0x10022e0b0), then drops the tag's
    /// `djmdSongMyTag` rows. Those are marked deleted here, as every other
    /// row this writer removes is.
    pub fn delete_my_tag(&mut self, id: &str) -> Result<Changed> {
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row: Option<(i64, String)> = tx.query_row(
            "SELECT COALESCE(Attribute, 0), COALESCE(ParentID, '') FROM djmdMyTag
             WHERE ID = ?1 AND rb_local_deleted = 0",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        ).optional()?;
        let Some((attribute, parent)) = row else {
            return Err(DbError::WriteRefused(format!("no My Tag {id}")));
        };
        if attribute != 0 {
            return Err(DbError::WriteRefused("a My Tag category cannot be deleted".to_owned()));
        }
        // One update number stamps the whole delete (the tag, the
        // renumbered siblings and the memberships), as `set_my_tags` does:
        // the counter is only written at commit and neither table is in
        // `USN_TABLES`, so asking again in this transaction would return
        // the same number anyway.
        let usn = next_usn(&tx)?;
        let mut rows = tx.execute(
            "UPDATE djmdMyTag SET rb_local_deleted = 1, rb_local_usn = ?1, updated_at = ?2
             WHERE ID = ?3 AND rb_local_deleted = 0",
            params![usn, stamp, id],
        )?;

        let mut statement = tx.prepare(
            "SELECT ID, COALESCE(Seq, 0) FROM djmdMyTag
             WHERE ParentID = ?1 AND rb_local_deleted = 0 ORDER BY Seq, ID",
        )?;
        let siblings: Vec<(String, i64)> = statement
            .query_map(params![parent], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        drop(statement);
        let moved: Vec<(&String, i64)> = siblings.iter().zip(1_i64..)
            .filter(|((_, seq), want)| seq != want)
            .map(|((sibling, _), want)| (sibling, want))
            .collect();
        for (sibling, seq) in moved {
            rows += tx.execute(
                "UPDATE djmdMyTag SET Seq = ?1, rb_local_usn = ?2, updated_at = ?3 WHERE ID = ?4",
                params![seq, usn, stamp, sibling],
            )?;
        }

        let mut statement = tx.prepare(
            "SELECT ID FROM djmdSongMyTag WHERE MyTagID = ?1 AND rb_local_deleted = 0",
        )?;
        let memberships: Vec<String> = statement
            .query_map(params![id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        drop(statement);
        for membership in memberships {
            rows += tx.execute(
                "UPDATE djmdSongMyTag SET rb_local_deleted = 1, rb_local_usn = ?1, updated_at = ?2
                 WHERE ID = ?3 AND rb_local_deleted = 0",
                params![usn, stamp, membership],
            )?;
        }
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    /// Renames track colour `id` (1 to 8): its `djmdColor.Commnt`, which
    /// rekordbox shows for the colour everywhere and writes to every stick it
    /// seeds (Preferences › Advanced › Browse › Color). An empty name puts
    /// the stock one back, as `COLOR_NAMES` has it; a NULL or empty
    /// `Commnt` already reads as that.
    pub fn set_color_name(&mut self, id: u8, name: &str) -> Result<Changed> {
        self.prepare()?;
        let Some(stock) = usize::from(id).checked_sub(1).and_then(|at| crate::COLOR_NAMES.get(at)) else {
            return Err(DbError::WriteRefused(format!("no track colour {id}")));
        };
        let name = match name.trim() {
            "" => *stock,
            trimmed => trimmed,
        };
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current: Option<Option<String>> = tx.query_row(
            "SELECT Commnt FROM djmdColor WHERE ID = ?1 AND rb_local_deleted = 0",
            params![id.to_string()],
            |r| r.get(0),
        ).optional()?;
        let Some(current) = current else {
            return Err(DbError::WriteRefused(format!("no track colour {id}")));
        };
        if current.as_deref() == Some(name) {
            return Ok(Changed { rows: 0, usn: 0 });
        }
        let usn = next_usn(&tx)?;
        let rows = tx.execute(
            "UPDATE djmdColor SET Commnt = ?1, rb_local_usn = ?2, updated_at = ?3
             WHERE ID = ?4 AND rb_local_deleted = 0",
            params![name, usn, stamp, id.to_string()],
        )?;
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    /// Puts one run of My Tag siblings in the order given: every category,
    /// or every tag of one category, each named once. Nothing else changes:
    /// no row is made, deleted, renamed or given another parent, and no
    /// track's memberships are touched.
    ///
    /// rekordbox orders categories by `Seq` among `ParentID = 'root'` rows
    /// and tags by `Seq` within their category (its `djmdMyTag` reads
    /// `... ParentID = 'root' order by Seq` and `... ParentID = %lu order by
    /// Seq`, 7.2.19 arm64 strings). Its My Tag panel reorders by drag
    /// (`BrowseMyTagView::itemDroppedMyTag` @0x10066f618 calls
    /// `DatabaseIF::moveMyTag(id, parent, seq)`) and
    /// `SongListRepositoryBase<MyTag>::Move` @0x100229d28 leaves the run
    /// numbered `Seq` 1..N, writing only the rows whose number changes, each
    /// with an update number of its own (`LibrarySyncRepository::
    /// UpdateLocalUsn` per row). This writes the order that a sequence of
    /// such moves would leave, in the same shape. rekordbox's drag can also
    /// put a tag in another category; this cannot, because the list must be
    /// exactly one run of siblings.
    ///
    /// Every id is checked before anything is written, in one transaction:
    /// an unknown, deleted, repeated or missing id, or ids from two runs,
    /// refuse the whole request. An order the library already has writes
    /// nothing and its edit is empty.
    pub fn reorder_my_tags_with_undo(&mut self, order: &[String]) -> Result<(Changed, MyTagOrder)> {
        self.prepare()?;
        let Some(first) = order.first() else {
            return Err(DbError::WriteRefused("name the My Tags to put in order".to_owned()));
        };
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let parent = my_tag_run_of(&tx, first)?;
        let before = my_tag_run(&tx, &parent)?;
        let what = if parent == ROOT { "every My Tag category" } else { "every tag in its category" };
        let mut seen: Vec<&str> = Vec::with_capacity(order.len());
        for id in order {
            if seen.contains(&id.as_str()) {
                return Err(DbError::WriteRefused(format!("My Tag {id} is named more than once")));
            }
            if !before.iter().any(|(sibling, _)| sibling == id) {
                // Distinguish a typo from an id in another run.
                my_tag_run_of(&tx, id)?;
                return Err(DbError::WriteRefused(format!(
                    "My Tag {id} is not in the same run as {first}: name {what}, and only those"
                )));
            }
            seen.push(id);
        }
        if let Some((missing, _)) = before.iter().find(|(sibling, _)| !seen.contains(&sibling.as_str())) {
            return Err(DbError::WriteRefused(format!("the order leaves out My Tag {missing}: name {what}")));
        }
        let after: Vec<(String, Option<i64>)> = order.iter().cloned().zip((1_i64..).map(Some)).collect();
        let edit = MyTagOrder { parent, before, after };
        let changed = write_my_tag_seqs(&tx, &edit.before, &edit.after, &stamp)?;
        tx.commit()?;
        Ok((changed, edit))
    }

    /// Puts a run of My Tags back in the order it had, refused as a
    /// [`DbError::Conflict`] unless it is still exactly as the reorder left
    /// it: a tag made, deleted, renamed into place or moved there since
    /// would otherwise be given a place it does not have.
    pub fn undo_my_tag_order(&mut self, edit: &MyTagOrder) -> Result<Changed> {
        self.step_my_tag_order(edit, true)
    }

    /// Reorders a run of My Tags again, as [`Self::undo_my_tag_order`]
    /// does the other way.
    pub fn redo_my_tag_order(&mut self, edit: &MyTagOrder) -> Result<Changed> {
        self.step_my_tag_order(edit, false)
    }

    fn step_my_tag_order(&mut self, edit: &MyTagOrder, undo: bool) -> Result<Changed> {
        self.prepare()?;
        let (expected, target) = if undo { (&edit.after, &edit.before) } else { (&edit.before, &edit.after) };
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if my_tag_run(&tx, &edit.parent)? != *expected {
            return Err(DbError::Conflict("the order of those My Tags has changed since".to_owned()));
        }
        let changed = write_my_tag_seqs(&tx, expected, target, &stamp)?;
        tx.commit()?;
        Ok(changed)
    }

    /// Drags one tag to `index` (counted from 0 among the destination's
    /// other tags; past the end is the end) of `category`, which may be the
    /// tag's own category or another.
    ///
    /// rekordbox's drop is `BrowseMyTagView::itemDroppedMyTag` @0x10066f618
    /// calling `DatabaseIF::moveMyTag(id, parent, seq)` (7.2.19 arm64,
    /// static analysis), which is both a reorder and a change of category.
    /// The moved row takes the destination as `ParentID`; the destination
    /// and, when it differs, the source are left numbered `Seq` 1..N with
    /// only the rows whose parent or number changed written, each with an
    /// update number of its own, as [`Self::reorder_my_tags_with_undo`] does.
    /// [UNKNOWN] whether rekordbox renumbers the source run or leaves its
    /// gap: closing it up is what `Move` does within one run, so it is
    /// done across two. Memberships (`djmdSongMyTag`) name the tag's id and
    /// are not touched.
    ///
    /// Refused, writing nothing: a category or a missing, deleted tag; a
    /// destination that is not a live category; a destination already
    /// holding [`MY_TAG_LIMIT`] tags or a tag of the same name (the rename
    /// rule, as two siblings may not share a name).
    pub fn move_my_tag_with_undo(&mut self, tag: &str, category: &str, index: usize) -> Result<(Changed, MyTagMove)> {
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let from = my_tag_run_of(&tx, tag)?;
        if from == ROOT {
            return Err(DbError::WriteRefused(format!("My Tag {tag} is a category: only a tag moves between categories")));
        }
        if my_tag_run_of(&tx, category).ok().as_deref() != Some(ROOT) {
            return Err(DbError::WriteRefused(format!("no My Tag category {category}")));
        }
        let source = my_tag_run(&tx, &from)?;
        let destination = if from == category { source.clone() } else { my_tag_run(&tx, category)? };
        let mut others: Vec<String> = destination.iter().filter(|(id, _)| id != tag).map(|(id, _)| id.clone()).collect();
        if from != category {
            if others.len() >= MY_TAG_LIMIT {
                return Err(DbError::WriteRefused(format!("a My Tag category holds at most {MY_TAG_LIMIT} tags")));
            }
            let taken: i64 = tx.query_row(
                "SELECT COUNT(*) FROM djmdMyTag
                 WHERE ParentID = ?1 AND rb_local_deleted = 0 AND Attribute = 0
                   AND COALESCE(Name, '') = (SELECT COALESCE(Name, '') FROM djmdMyTag WHERE ID = ?2)",
                params![category, tag],
                |r| r.get(0),
            )?;
            if taken > 0 {
                return Err(DbError::WriteRefused(MY_TAG_NAME_TAKEN.to_owned()));
            }
        }
        others.insert(index.min(others.len()), tag.to_owned());
        let numbered = |ids: Vec<String>| -> Vec<(String, Option<i64>)> { ids.into_iter().zip((1_i64..).map(Some)).collect() };
        let (before, after) = if from == category {
            (vec![(from.clone(), source)], vec![(from.clone(), numbered(others))])
        } else {
            let rest: Vec<String> = source.iter().filter(|(id, _)| id != tag).map(|(id, _)| id.clone()).collect();
            (
                vec![(from.clone(), source), (category.to_owned(), destination)],
                vec![(from.clone(), numbered(rest)), (category.to_owned(), numbered(others))],
            )
        };
        let edit = MyTagMove { tag: tag.to_owned(), from, to: category.to_owned(), before, after };
        let changed = write_my_tag_move(&tx, &edit.before, &edit.after, &stamp)?;
        tx.commit()?;
        Ok((changed, edit))
    }

    /// Puts a dragged tag back where it was, refused as a
    /// [`DbError::Conflict`] unless both runs are still exactly as the move
    /// left them.
    pub fn undo_my_tag_move(&mut self, edit: &MyTagMove) -> Result<Changed> {
        self.step_my_tag_move(edit, true)
    }

    /// Drags the tag again, as [`Self::undo_my_tag_move`] does the other way.
    pub fn redo_my_tag_move(&mut self, edit: &MyTagMove) -> Result<Changed> {
        self.step_my_tag_move(edit, false)
    }

    fn step_my_tag_move(&mut self, edit: &MyTagMove, undo: bool) -> Result<Changed> {
        self.prepare()?;
        let (expected, target) = if undo { (&edit.after, &edit.before) } else { (&edit.before, &edit.after) };
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (parent, run) in expected {
            if my_tag_run(&tx, parent)? != *run {
                return Err(DbError::Conflict("the order of those My Tags has changed since".to_owned()));
            }
        }
        let changed = write_my_tag_move(&tx, expected, target, &stamp)?;
        tx.commit()?;
        Ok(changed)
    }

    /// A My Tag id rekordbox could have chosen and the table does not hold,
    /// deleted rows included since they keep their key.
    fn unused_my_tag_id(&mut self) -> Result<String> {
        for _ in 0..ID_ATTEMPTS {
            let value = (self.rng.next_u64() >> 32) as u32;
            if value < 5 || value == u32::MAX {
                continue;
            }
            let candidate = value.to_string();
            let taken: i64 = self.library.connection().query_row(
                "SELECT COUNT(*) FROM djmdMyTag WHERE ID = ?1",
                params![candidate],
                |r| r.get(0),
            )?;
            if taken == 0 {
                return Ok(candidate);
            }
        }
        Err(DbError::WriteRefused(format!(
            "could not find an unused id for djmdMyTag in {ID_ATTEMPTS} attempts"
        )))
    }

    /// Persist an edited grid's tempo and invalidate cached analysis consumers.
    pub fn save_grid_revision(&mut self, content: &str, bpm: u32) -> Result<()> {
        self.save_grid_revision_inner(content, bpm, None)
    }

    /// Publish a grid revision only while its planned row still matches.
    pub fn save_grid_revision_if_current(&mut self, content: &str, bpm: u32, expected_bpm: u32, expected_analysis: &str) -> Result<()> {
        self.save_grid_revision_inner(content, bpm, Some((expected_bpm, expected_analysis)))
    }

    fn save_grid_revision_inner(&mut self, content: &str, bpm: u32, expected: Option<(u32, &str)>) -> Result<()> {
        self.prepare()?;
        let tx = self.library.connection_mut().transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (previous, before_bpm, before_analysis): (Option<String>, u32, String) = tx.query_row("SELECT AnalysisUpdated, COALESCE(BPM,0), COALESCE(AnalysisDataPath,'') FROM djmdContent WHERE ID=?1 AND rb_local_deleted=0", [content], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        if expected.is_some_and(|(bpm, path)| bpm != before_bpm || path != before_analysis) {
            return Err(DbError::WriteRefused("The track's BPM or analysis changed. Reload it before editing.".into()));
        }
        // modifyAnalysisUpdated increments the first UTF-16 code unit, not
        // a parsed decimal integer. Preserve that reference wire behavior.
        let unit = previous.as_deref().unwrap_or("").encode_utf16().next().unwrap_or(0).wrapping_add(1);
        let revision = if unit == 0 { String::new() } else { String::from_utf16_lossy(&[unit]) };
        let usn = next_usn(&tx)?;
        let rows = tx.execute("UPDATE djmdContent SET BPM=?2, AnalysisUpdated=?5, rb_local_usn=?3, updated_at=?4 WHERE ID=?1 AND rb_local_deleted=0", params![content, bpm, usn, time::now(), revision])?;
        if rows != 1 { return Err(DbError::WriteRefused("Track no longer exists".into())); }
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(())
    }

    /// `BeatGridAdjustment` uses bit 7; preserve the other analysis flags.
    pub fn set_analysis_lock(&mut self, content: &str, on: bool) -> Result<()> {
        self.prepare()?;
        let tx = self.library.connection_mut().transaction_with_behavior(TransactionBehavior::Immediate)?;
        let usn = next_usn(&tx)?;
        let rows = tx.execute("UPDATE djmdContent SET Analysed=(COALESCE(Analysed,0)&127)|?2, rb_local_usn=?3, updated_at=?4 WHERE ID=?1 AND rb_local_deleted=0", params![content, if on {128} else {0}, usn, time::now()])?;
        if rows != 1 { return Err(DbError::WriteRefused("Track no longer exists".into())); }
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(())
    }

    /// Replaces a track's cues from a USB export and updates its grid metadata atomically.
    pub fn import_usb_cues(&mut self, content: &str, cues: &[rbl_anlz::CueEntry], bpm: u32) -> Result<()> {
        self.prepare()?;
        if cues.iter().any(|c| c.hot_cue > 16 || !matches!(c.kind, 1 | 2) || (c.kind == 2 && c.loop_time_ms <= c.time_ms)) {
            return Err(DbError::WriteRefused("Invalid USB cue data".into()));
        }
        let ids: Vec<_> = cues.iter().map(|_| self.unused_id_below("djmdCue", MAX_CUE_ID)).collect::<Result<_>>()?;
        let uuids: Vec<_> = cues.iter().map(|_| self.rng.uuid4()).collect();
        let tx = self.library.connection_mut().transaction_with_behavior(TransactionBehavior::Immediate)?;
        let owner: String = tx.query_row("SELECT UUID FROM djmdContent WHERE ID=?1 AND rb_local_deleted=0", [content], |r| r.get(0))?;
        let stamp = time::now();
        let usn = next_usn(&tx)?;
        tx.execute("UPDATE djmdCue SET rb_local_deleted=1, rb_local_usn=?2, updated_at=?3 WHERE ContentID=?1 AND rb_local_deleted=0", params![content, usn, stamp])?;
        for ((cue, id), uuid) in cues.iter().zip(ids).zip(uuids) {
            let end = (cue.kind == 2).then_some(i64::from(cue.loop_time_ms));
            // A memory cue's colour row goes back into `Color` (#617).
            tx.execute("INSERT INTO djmdCue (ID, ContentID, InMsec, InFrame, InMpegFrame, InMpegAbs, OutMsec, Kind, Color, ColorTableIndex, ActiveLoop, Comment, ContentUUID, UUID, rb_data_status, rb_local_data_status, rb_local_deleted, rb_local_synced, rb_local_usn, created_at, updated_at) VALUES (?1,?2,?3,0,0,0,?4,?5,?6,?7,0,?8,?9,?10,0,0,0,0,?11,?12,?12)", params![id, content, cue.time_ms, end, cue.library_kind(), cue.library_color(), cue.library_color_table_index(), cue.comment.as_deref().unwrap_or(""), owner, uuid, usn, stamp])?;
        }
        tx.execute("UPDATE djmdContent SET BPM=CASE WHEN ?2>0 THEN ?2 ELSE BPM END, AnalysisUpdated=CAST(COALESCE(AnalysisUpdated, '0') AS INTEGER)+1, rb_local_usn=?3, updated_at=?4 WHERE ID=?1", params![content, bpm, usn, stamp])?;
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(())
    }

    /// Gives a track Import Playlist just added from a copy of a device's
    /// file what the device knows of it, as rekordbox does for each track
    /// it copies [static, rekordbox 7.2.19 macOS arm64,
    /// `importFromDeviceThread::run` @0x1001d9618: `addTrackFromDevice`
    /// adds the track from the device's row, then
    /// `getDeviceContentCueInfo`, `import_device_analysis` (@0x1001db460,
    /// the analysis files) and the analyse status]: its BPM and key, its
    /// analysis files, already in place at `analysis_data_path`, and its
    /// cues. One transaction.
    ///
    /// A BPM of 0 or a key no `djmdKey` row is named after leaves the
    /// track's own. With an analysis path the track is marked analysed
    /// ([`ANALYSED_FULL`]) and its `AnalysisUpdated` counted on; without
    /// one, neither changes. A cue the library cannot hold (a hot cue past
    /// H, a loop that ends before it starts) is left out.
    pub fn import_device_analysis(&mut self, content: &str, analysis: &DeviceAnalysis<'_>) -> Result<Changed> {
        self.prepare()?;
        let cues: Vec<&rbl_anlz::CueEntry> = analysis
            .cues
            .iter()
            .filter(|c| c.hot_cue <= 16 && matches!(c.kind, 1 | 2) && (c.kind != 2 || c.loop_time_ms > c.time_ms))
            .collect();
        let ids: Vec<_> = cues.iter().map(|_| self.unused_id_below("djmdCue", MAX_CUE_ID)).collect::<Result<_>>()?;
        let uuids: Vec<_> = cues.iter().map(|_| self.rng.uuid4()).collect();
        let tx = self.library.connection_mut().transaction_with_behavior(TransactionBehavior::Immediate)?;
        let owner: String = tx
            .query_row("SELECT UUID FROM djmdContent WHERE ID=?1 AND rb_local_deleted=0", [content], |r| r.get(0))
            .map_err(|_| DbError::WriteRefused(format!("{content} is not a live track")))?;
        let key_id = match analysis.key {
            Some(name) if !name.is_empty() => key_id_for(&tx, name).ok(),
            _ => None,
        };
        let stamp = time::now();
        let usn = next_usn(&tx)?;
        let rows = tx.execute(
            "UPDATE djmdContent
             SET BPM = CASE WHEN ?2 > 0 THEN ?2 ELSE BPM END,
                 KeyID = COALESCE(?3, KeyID),
                 AnalysisDataPath = COALESCE(?4, AnalysisDataPath),
                 Analysed = CASE WHEN ?4 IS NULL THEN Analysed ELSE ?5 END,
                 AnalysisUpdated = CASE WHEN ?4 IS NULL THEN AnalysisUpdated
                                        ELSE CAST(COALESCE(AnalysisUpdated, '0') AS INTEGER) + 1 END,
                 rb_local_usn = ?6, updated_at = ?7
             WHERE ID = ?1 AND rb_local_deleted = 0",
            params![content, i64::from(analysis.bpm_x100), key_id, analysis.analysis_data_path, ANALYSED_FULL, usn, stamp],
        )?;
        for ((cue, id), uuid) in cues.iter().zip(ids).zip(uuids) {
            let end = (cue.kind == 2).then_some(i64::from(cue.loop_time_ms));
            // A memory cue keeps the stick's colour in `Color`, as
            // `get_pmai_ext_specified_memcue_ext` reads it (#617).
            tx.execute(
                "INSERT INTO djmdCue (ID, ContentID, InMsec, InFrame, InMpegFrame, InMpegAbs, OutMsec, Kind, Color, ColorTableIndex, ActiveLoop, Comment, ContentUUID, UUID, rb_data_status, rb_local_data_status, rb_local_deleted, rb_local_synced, rb_local_usn, created_at, updated_at)
                 VALUES (?1,?2,?3,0,0,0,?4,?5,?6,?7,0,?8,?9,?10,0,0,0,0,?11,?12,?12)",
                params![id, content, cue.time_ms, end, cue.library_kind(), cue.library_color(), cue.library_color_table_index(), cue.comment.as_deref().unwrap_or(""), owner, uuid, usn, stamp],
            )?;
        }
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    /// Recognizes an unchanged or deleted USB receipt after its mount changes.
    /// This can only return a no-op. A prefix cannot authorize new plays.
    pub fn verify_usb_history_repeat(
        &mut self, source_uuid: &str, alternate_uuid: &str, tracks: &[String],
    ) -> Result<usize> {
        self.prepare()?;
        let tx = self.library.connection_mut().transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (id, deleted) = find_usb_history_receipt(&tx, source_uuid, alternate_uuid)?
            .ok_or_else(usb_history_conflict)?;
        if deleted {
            return Ok(0);
        }
        let previous: Vec<String> = tx.prepare(
            "SELECT ContentID FROM djmdSongHistory WHERE HistoryID=?1 AND rb_local_deleted=0 ORDER BY TrackNo",
        )?.query_map([id], |row| row.get(0))?.collect::<std::result::Result<_,_>>()?;
        if tracks == previous.as_slice() {
            Ok(0)
        } else {
            Err(usb_history_conflict())
        }
    }

    /// Reads the native local update counter for history recovery.
    pub fn usb_history_update_count(&self) -> Result<i64> {
        registry_counter(self.library.connection())
    }

    /// Imports the matched occurrences of a session whose source identity
    /// the caller verified. An unmatched slot retains any prior desktop row.
    /// A slot may add a row only when the caller permits its first insertion.
    /// Each new row and its track play count are written in the same transaction.
    /// Before changing any rows, the callback receives the current registry
    /// counter, the reserved play USN, and the actual (slot UUID, content ID)
    /// pairs this transaction will add. For an existing session it also
    /// receives the parent ID and its prior local USN.
    pub fn import_matched_usb_history(
        &mut self,
        name: &str,
        source_uuid: &str,
        alternate_uuid: &str,
        slots: &[(String, Option<String>, bool)],
        mode: UsbHistoryWrite,
        before_commit: impl FnOnce(i64, i64, &[(String, String)], Option<(&str, Option<i64>)>) -> Result<()>,
    ) -> Result<usize> {
        let positions: std::collections::HashMap<_, _> = slots.iter()
            .enumerate()
            .map(|(index, (uuid, _, _))| (uuid.as_str(), index))
            .collect();
        if positions.len() != slots.len() || positions.contains_key("") {
            return Err(usb_history_conflict());
        }

        self.prepare()?;
        let candidate = self.unused_id("djmdHistory")?;
        let stamp = time::now();
        let created = time::local_stamp();
        let tx = self.library.connection_mut().transaction_with_behavior(TransactionBehavior::Immediate)?;
        let session = match find_usb_history_receipt(&tx, source_uuid, alternate_uuid)? {
            Some((_, true)) => return Ok(0),
            Some((id, false)) => Some(id),
            None if matches!(mode, UsbHistoryWrite::Create) => None,
            None => return Err(usb_history_conflict()),
        };

        let mut existing = vec![None; slots.len()];
        if let Some(id) = &session {
            let mut plays = tx.prepare(
                "SELECT ID, TrackNo, ContentID, UUID, rb_local_deleted FROM djmdSongHistory
                 WHERE HistoryID=?1 ORDER BY TrackNo, ID",
            )?;
            let mut rows = plays.query([id])?;
            // An import always creates at least one play. A now-empty live
            // session cannot show which plays a previous writer removed.
            let mut row = rows.next()?.ok_or_else(usb_history_conflict)?;
            let mut last_live = None;
            loop {
                let uuid: Option<String> = row.get(3)?;
                let index = uuid.as_deref().and_then(|uuid| positions.get(uuid)).copied()
                    .ok_or_else(usb_history_conflict)?;
                let content: Option<String> = row.get(2)?;
                if existing[index].is_some() || content.is_none()
                    || slots[index].1.as_ref().is_some_and(|matched| Some(matched) != content.as_ref())
                {
                    return Err(usb_history_conflict());
                }
                let deleted: i64 = row.get(4)?;
                let position: Option<i64> = row.get(1)?;
                if deleted == 0 {
                    let position = position.filter(|position| *position > 0).ok_or_else(usb_history_conflict)?;
                    if last_live.is_some_and(|(previous_index, previous_position)| {
                        index <= previous_index || position <= previous_position
                    }) {
                        return Err(usb_history_conflict());
                    }
                    last_live = Some((index, position));
                }
                existing[index] = Some((row.get::<_, String>(0)?, position, deleted != 0));
                let Some(next) = rows.next()? else { break; };
                row = next;
            }
        }

        if let UsbHistoryWrite::Append { existing_prefix } = mode {
            if !existing.get(..existing_prefix).is_some_and(|rows| {
                rows.iter().all(|row| matches!(row, Some((_, _, false))))
            }) {
                return Err(usb_history_conflict());
            }
        }

        let mut updates = Vec::new();
        let mut additions = Vec::new();
        let mut position = 0_i64;
        for ((uuid, matched, may_insert), existing) in slots.iter().zip(existing) {
            match existing {
                Some((_, _, true)) => (),
                Some((id, old, false)) => {
                    position += 1;
                    if old != Some(position) {
                        updates.push((id, position));
                    }
                }
                None => {
                    let Some(content) = matched.as_ref().filter(|_| *may_insert) else { continue; };
                    if !content_exists(&tx, content)? {
                        return Err(DbError::WriteRefused("USB history contains an unknown track".into()));
                    }
                    position += 1;
                    additions.push((content, uuid, position));
                }
            }
        }
        if additions.is_empty() {
            return Ok(0);
        }
        if session.is_none() && find_history_node(&tx, name, ROOT, 0, true)?.is_some() {
            return Err(DbError::Conflict("A desktop history with this name has no matching USB import receipt.".into()));
        }
        let before = registry_counter(&tx)?;
        // History rows are outside the USN scan, so creation of a new
        // receipt and its first plays share this transaction's update number.
        let mut usn = next_usn(&tx)?;
        let planned: Vec<_> = additions.iter().map(|(content, uuid, _)| {
            (uuid.as_str().to_owned(), content.as_str().to_owned())
        }).collect();
        let parent_before = if let Some(id) = session.as_deref() {
            let parent_usn: Option<i64> = tx.query_row(
                "SELECT rb_local_usn FROM djmdHistory WHERE ID=?1",
                [id], |row| row.get(0),
            )?;
            Some((id, parent_usn))
        } else {
            None
        };
        if let Some((_, Some(previous))) = parent_before {
            usn = usn.max(previous.checked_add(1)
                .ok_or_else(|| DbError::WriteRefused("local update counter overflow".into()))?);
        }
        before_commit(before, usn, &planned, parent_before)?;
        let session = if let Some(id) = session {
            tx.execute(
                "UPDATE djmdHistory SET rb_local_usn=?1, updated_at=?2 WHERE ID=?3",
                params![usn, stamp, id],
            )?;
            id
        } else {
            insert_history_node(&tx, name, ROOT, 0, &candidate, source_uuid, &created, &stamp)?
        };
        for (id, position) in updates {
            tx.execute(
                "UPDATE djmdSongHistory SET TrackNo=?1, rb_local_usn=?2, updated_at=?3 WHERE ID=?4",
                params![position, usn, stamp, id],
            )?;
        }
        let count = additions.len();
        for (content, uuid, position) in additions {
            let id = self.rng.uuid4();
            insert_usb_history_play(&tx, &session, content, position, (&id, uuid), usn, &stamp)?;
            // Match the USB history count limit while retaining any higher
            // count already in the desktop collection.
            tx.execute(
                "UPDATE djmdContent SET DJPlayCount = COALESCE(DJPlayCount, 0) + 1,
                    rb_local_usn = ?1, updated_at = ?2
                 WHERE ID = ?3 AND rb_local_deleted = 0 AND COALESCE(DJPlayCount, 0) < 65535",
                params![usn, stamp, content],
            )?;
        }
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(count)
    }

    /// Imports a USB session once, preserving order and repeated plays.
    pub fn import_usb_history(&mut self, name: &str, source_uuid: &str, tracks: &[String]) -> Result<usize> {
        self.prepare()?;
        let candidate = self.unused_id("djmdHistory")?;
        let stamp = time::now();
        let created = time::local_stamp();
        let ids: Vec<_> = tracks.iter().map(|_| (self.rng.uuid4(), self.rng.uuid4())).collect();
        let tx = self.library.connection_mut().transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing: Option<String> = tx.query_row("SELECT ID FROM djmdHistory WHERE UUID=?1 AND rb_local_deleted=0", [source_uuid], |r| r.get(0)).optional()?;
        let session = if let Some(id) = existing { id } else {
            // The desktop's exact import receipt survives a soft delete.
            let deleted: bool = tx.query_row(
                "SELECT EXISTS (
                    SELECT 1 FROM djmdHistory WHERE UUID=?1 AND Attribute=0 AND rb_local_deleted=1
                 )",
                [source_uuid], |row| row.get(0),
            )?;
            if deleted { return Ok(0); }
            // A name match cannot distinguish a desktop history from one
            // an older import reused without creating a receipt.
            if find_history_node(&tx, name, ROOT, 0, true)?.is_some() {
                return Err(DbError::Conflict("A desktop history with this name has no matching USB import receipt.".into()));
            }
            insert_history_node(&tx, name, ROOT, 0, &candidate, source_uuid, &created, &stamp)?
        };
        let previous_tracks: Vec<String> = tx.prepare("SELECT ContentID FROM djmdSongHistory WHERE HistoryID=?1 AND rb_local_deleted=0 ORDER BY TrackNo")?
            .query_map([&session], |r| r.get(0))?.collect::<std::result::Result<_,_>>()?;
        if tracks == previous_tracks.as_slice() { return Ok(0); }
        // Removing plays compacts live positions. A matching live prefix can
        // therefore omit an earlier import the user deliberately removed.
        let has_removed_plays: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM djmdSongHistory WHERE HistoryID=?1 AND rb_local_deleted<>0)",
            [&session], |row| row.get(0),
        )?;
        if has_removed_plays || !tracks.starts_with(&previous_tracks) {
            return Err(DbError::Conflict("This USB history changed since its last import; it was left unchanged.".into()));
        }
        let mut count = 0;
        let usn = next_usn(&tx)?;
        for (index, (content, (id, uuid))) in tracks.iter().zip(ids).enumerate().skip(previous_tracks.len()) {
            if !content_exists(&tx, content)? { return Err(DbError::WriteRefused("USB history contains an unknown track".into())); }
            let position = i64::try_from(index + 1)
                .map_err(|_| DbError::WriteRefused("history length exceeds database capacity".into()))?;
            insert_usb_history_play(&tx, &session, content, position, (&id, &uuid), usn, &stamp)?;
            count += 1;
        }
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(count)
    }

    // --------------------------------------------------------------- history

    /// Records a play: the track goes on the end of today's history session
    /// and its `DJPlayCount` goes up by one.
    ///
    /// The session is `HISTORY yyyy-mm-dd` in local time, filed under a
    /// month folder named by the month's number inside a year folder named
    /// by the year — the tree rekordbox keeps, as the fixture transcribes it
    /// from the reference library. Folders and the session are made when
    /// missing, appended by `Seq` like a playlist. `DateCreated` is the
    /// local time without an offset, as the transcribed rows have it
    /// [ASSUME: the seconds are rekordbox's own; the transcription carries
    /// them]. A track played twice is listed twice, which is what a history
    /// is.
    pub fn record_play(&mut self, content: &str) -> Result<Changed> {
        self.prepare()?;
        // Ids for whatever has to be made, found before the transaction.
        let candidates = [
            self.unused_id("djmdHistory")?,
            self.unused_id("djmdHistory")?,
            self.unused_id("djmdHistory")?,
        ];
        let node_uuids = [self.rng.uuid4(), self.rng.uuid4(), self.rng.uuid4()];
        let play = [self.rng.uuid4(), self.rng.uuid4()];
        let stamp = time::now();
        let created = time::local_stamp();
        let session_name = format!("HISTORY {}", created.get(..10).unwrap_or_default());

        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !content_exists(&tx, content)? {
            return Err(DbError::WriteRefused(format!("no track {content}")));
        }
        let month_id = month_folder(&tx, [&candidates[0], &candidates[1]], [&node_uuids[0], &node_uuids[1]], &created, &stamp)?;
        let session_id = history_node(&tx, &session_name, &month_id, 0, &candidates[2], &node_uuids[2], &created, &stamp)?;
        let changed = append_play(&tx, &session_id, content, &play, &stamp)?;
        tx.commit()?;
        Ok(changed)
    }

    /// Starts the history of a LINK session, as rekordbox does when a player
    /// first adds a track to history over the link: always a new session,
    /// `LINK HISTORY yyyy-mm-dd` in local time, in today's month folder like
    /// any other history. A name already taken gets ` (n)` after it, n one
    /// past the highest in use and 1 after the bare name — rekordbox
    /// 7.2.11's `PSvAppSyncDBIF::makeNewHistory`, which counts every history
    /// name that is not deleted, folders included. Returns the session's id.
    pub fn new_link_history(&mut self) -> Result<String> {
        self.prepare()?;
        let candidates = [
            self.unused_id("djmdHistory")?,
            self.unused_id("djmdHistory")?,
            self.unused_id("djmdHistory")?,
        ];
        let node_uuids = [self.rng.uuid4(), self.rng.uuid4(), self.rng.uuid4()];
        let stamp = time::now();
        let created = time::local_stamp();
        let base = format!("LINK HISTORY {}", created.get(..10).unwrap_or_default());

        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let names: Vec<String> = tx
            .prepare("SELECT Name FROM djmdHistory WHERE rb_local_deleted = 0")?
            .query_map([], |r| r.get::<_, Option<String>>(0))?
            .filter_map(std::result::Result::transpose)
            .collect::<rusqlite::Result<_>>()?;
        let name = match name_suffix(&base, &names) {
            0 => base,
            n => format!("{base} ({n})"),
        };
        let month_id = month_folder(&tx, [&candidates[0], &candidates[1]], [&node_uuids[0], &node_uuids[1]], &created, &stamp)?;
        let session_id = history_node(&tx, &name, &month_id, 0, &candidates[2], &node_uuids[2], &created, &stamp)?;
        // The highest update number the rows above took.
        set_counter(&tx, next_usn(&tx)? - 1)?;
        tx.commit()?;
        Ok(session_id)
    }

    /// A play added to a history session that already exists: on its end,
    /// with the track's `DJPlayCount` up by one, which is what rekordbox does
    /// with a play a player adds to its link history
    /// (`DatabaseMediator::notifyDBUpdatedHistory` → `updateDjPlayCount`).
    pub fn add_to_history(&mut self, history: &str, content: &str) -> Result<Changed> {
        self.prepare()?;
        let play = [self.rng.uuid4(), self.rng.uuid4()];
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !content_exists(&tx, content)? {
            return Err(DbError::WriteRefused(format!("no track {content}")));
        }
        let session: i64 = tx.query_row(
            "SELECT COUNT(*) FROM djmdHistory WHERE ID = ?1 AND Attribute = 0 AND rb_local_deleted = 0",
            params![history],
            |r| r.get(0),
        )?;
        if session == 0 {
            return Err(DbError::WriteRefused(format!("no history {history}")));
        }
        let changed = append_play(&tx, history, content, &play, &stamp)?;
        tx.commit()?;
        Ok(changed)
    }

    /// Remove from History: the tracks' plays leave the session, which closes
    /// its gaps as a playlist does.
    pub fn remove_from_history(&mut self, history: &str, contents: &[String]) -> Result<Changed> {
        self.remove_from_history_with_undo(history, contents).map(|(changed, _)| changed)
    }

    /// [`Writer::remove_from_history`], keeping the plays it took off and
    /// the session's plays with their `TrackNo` before and after, read in
    /// the same transaction, so the removal can be undone (#508). No
    /// track's `DJPlayCount` changes, now or on Undo or Redo.
    pub fn remove_from_history_with_undo(&mut self, history: &str, contents: &[String]) -> Result<(Changed, ListRemoval)> {
        self.prepare()?;
        let stamp = time::now();
        let list = RemovalList::History(history.to_owned());
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let before = numbered_rows(&tx, &list)?;
        let mut rows = 0;
        let mut usn = 0;
        for content in contents {
            usn = next_usn(&tx)?;
            rows += tx.execute(
                "UPDATE djmdSongHistory SET rb_local_deleted = 1, rb_local_usn = ?1, updated_at = ?2
                 WHERE HistoryID = ?3 AND ContentID = ?4 AND rb_local_deleted = 0",
                params![usn, stamp, history, content],
            )?;
        }
        if rows > 0 {
            usn = renumber_history(&tx, history, &stamp)?;
        }
        set_counter(&tx, usn)?;
        let after = numbered_rows(&tx, &list)?;
        tx.commit()?;
        Ok((Changed { rows, usn }, ListRemoval::between(list, before, after)))
    }

    /// Add Artwork and Delete Artwork on the information panel.
    ///
    /// An image is copied into the share tree where rekordbox files an
    /// imported sleeve — `/PIONEER/Artwork/<3 hex>/<uuid>/artwork.<ext>`
    /// [OBS for the shape; ASSUME that the three hex digits are the
    /// uuid's own first three, which is what a bucketing by name looks
    /// like] — and `ImagePath` points at it. `None` clears `ImagePath` to
    /// empty, which is what the library holds for a track without artwork
    /// [OBS on the index: empty for the half of the library that has none];
    /// the file is left where it is.
    pub fn set_artwork(&mut self, content: &str, image: Option<&Path>) -> Result<Changed> {
        let Some(image) = image else {
            return self.touch_content(content, "ImagePath", &Value::Text(String::new()));
        };
        let extension = image
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .filter(|e| matches!(e.as_str(), "jpg" | "jpeg" | "png"))
            .ok_or_else(|| DbError::WriteRefused(format!("{} is not a JPEG or PNG", image.display())))?;
        let bytes = std::fs::read(image)?;
        let uuid = self.rng.uuid4();
        let bucket = uuid.get(..3).unwrap_or("000").to_owned();
        let relative = format!("/PIONEER/Artwork/{bucket}/{uuid}/artwork.{extension}");
        let target = rbl_anlz::resolve(&self.library.location().share_root, &relative).map_err(|e| DbError::WriteRefused(e.to_string()))?;
        write_artwork_sizes(&target, &bytes)?;
        self.touch_content(content, "ImagePath", &Value::Text(relative))
    }

    pub fn set_artwork_with_undo(
        &mut self,
        content: &str,
        image: Option<&Path>,
    ) -> Result<(Changed, TrackEdit)> {
        self.track_edit(content, "ImagePath", |writer| writer.set_artwork(content, image))
    }

    /// Import a file's embedded cover only when the track has no artwork.
    /// Read the current database row so a stale index cannot replace custom art.
    pub fn import_artwork(&mut self, content: &str) -> Result<bool> {
        self.import_artwork_with_cover(content, &mut None)
    }

    fn import_artwork_with_cover(&mut self, content: &str, last_cover: &mut Option<std::sync::Arc<EmbeddedCover>>) -> Result<bool> {
        self.prepare()?;
        let (stored_path, image): (String, Option<String>) = self.library.connection().query_row(
            "SELECT FolderPath, ImagePath FROM djmdContent WHERE ID = ?1 AND rb_local_deleted = 0",
            [content], |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if image.is_some_and(|p| !p.is_empty()) {
            return Ok(false);
        }
        let path = self.real_path(&stored_path);
        let Some(relative) = save_embedded_cover(
            Path::new(&path), &self.library.location().share_root, &mut self.rng, last_cover,
        )? else {
            return Ok(false);
        };
        self.register_import_cover(&relative, content, &stored_path, None)
    }

    /// Publishes one prepared cover through a fresh guarded writer.
    pub fn publish_import_cover(&mut self, pending: PreparedImportCover<'_>) -> Result<bool> {
        let location = self.library.location();
        let source = pending.source;
        if self.library.opened_file() != Some(pending.batch.file)
            || !pending.batch.matches_library(location)
            || self.import_cover_source(&source.id)?.as_ref() != Some(source)
        {
            return Ok(false);
        }
        self.prepare()?;
        let relative = pending.cover.write(&self.library.location().share_root, &mut self.rng)?;
        if !pending.batch.matches_library(self.library.location()) || !source.revision.matches(&source.path) {
            return Ok(false);
        }
        self.register_import_cover(&relative, &source.id, &source.stored_path, Some(&source.uuid))
    }

    fn register_import_cover(&mut self, relative: &str, content: &str, stored_path: &str, uuid: Option<&str>) -> Result<bool> {
        // Only publish the path if the source still matches and no other
        // edit assigned custom artwork in the meantime.
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut().transaction_with_behavior(TransactionBehavior::Immediate)?;
        let usn = next_usn(&tx)?;
        let changed = tx.execute(
            "UPDATE djmdContent SET ImagePath = ?1, rb_local_usn = ?2, updated_at = ?3
               WHERE ID = ?4 AND FolderPath = ?5 AND (?6 IS NULL OR UUID = ?6)
                   AND COALESCE(ImagePath, '') = '' AND rb_local_deleted = 0",
            params![relative, usn, stamp, content, stored_path, uuid],
        )?;
        if changed > 0 {
            set_counter(&tx, usn)?;
        }
        tx.commit()?;
        Ok(changed > 0)
    }

    /// Gives a playlist artwork, or takes it away with `None`. The image
    /// goes where a track's does [ASSUME: the reference library has no
    /// playlist with artwork to copy the path from].
    pub fn set_playlist_artwork(&mut self, playlist: &str, image: Option<&Path>) -> Result<Changed> {
        let Some(image) = image else {
            return self.touch_playlist(playlist, "ImagePath", &Value::Text(String::new()));
        };
        let extension = image
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .filter(|e| matches!(e.as_str(), "jpg" | "jpeg" | "png"))
            .ok_or_else(|| DbError::WriteRefused(format!("{} is not a JPEG or PNG", image.display())))?;
        let bytes = std::fs::read(image)?;
        let uuid = self.rng.uuid4();
        let bucket = uuid.get(..3).unwrap_or("000").to_owned();
        let relative = format!("/PIONEER/Artwork/{bucket}/{uuid}/artwork.{extension}");
        let target = rbl_anlz::resolve(&self.library.location().share_root, &relative).map_err(|e| DbError::WriteRefused(e.to_string()))?;
        write_artwork_sizes(&target, &bytes)?;
        self.touch_playlist(playlist, "ImagePath", &Value::Text(relative))
    }

    /// Reload Tag: reads the file's tags again and writes what they say
    /// over the row — title, artist, album, genre, label, comment, key, year
    /// and track number, each from the tag rekordbox reads it from (see
    /// [`crate::import::read_tags`]). rekordbox's Reload Tag
    /// (`DatabaseMediator::readTag` @0x100c459ec, 7.2.19 macOS arm64) and its
    /// import share `convertTagData` @0x100c463e0, which takes the key only
    /// when the tag has one and never reads the BPM [OBS static]. Fields the
    /// file leaves empty are left as they are [ASSUME: `convertTagData`
    /// copies the text fields even when empty; what rekordbox then shows for
    /// one has not been observed]. Returns how many changed.
    pub fn reload_tags(&mut self, content: &str) -> Result<usize> {
        self.reload_tags_with_undo(content).map(|(changed, _)| changed)
    }

    /// [`Self::reload_tags`] as an edit to undo (#503): one [`TrackEdit`]
    /// per column whose stored value the file changed, each holding the
    /// exact value before and after (the interned artist, album, genre,
    /// label and key ids, not their names). They are read in the same
    /// transaction as the write, so nothing can come between. A column the
    /// file left as it was gives no edit, so a reload that changed nothing
    /// has nothing to undo. The lookup rows the reload made stay when it is
    /// undone, as they do for [`Self::set_field_with_undo`].
    pub fn reload_tags_with_undo(&mut self, content: &str) -> Result<(usize, Vec<TrackEdit>)> {
        self.prepare()?;
        let Some(stored) = self.library.stored_path(content)? else {
            return Err(DbError::WriteRefused(format!("no track {content}")));
        };
        // The file rekordbox opens: a cloud-synced track's local copy, as
        // playback resolves it, not the raw stored path.
        let path = self.library.track_paths().resolve(&stored);
        let tags = crate::import::read_tags(Path::new(&path))
            .map_err(|e| DbError::WriteRefused(e.to_string()))?;
        let share_root = self.library.location().share_root.clone();
        let stamp = time::now();
        let tx = self.library.connection_mut().transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut fields = Vec::new();
        if let Some(kind) = tags.mp4_file_type { fields.push(("FileType", Value::Integer(kind))); }
        for (column, value) in [
            ("Title", &tags.title), ("Commnt", &tags.comment), ("Subtitle", &tags.subtitle),
            ("Lyricist", &tags.lyricist), ("ISRC", &tags.isrc),
        ] {
            if !value.is_empty() { fields.push((column, Value::Text(value.clone()))); }
        }
        for (column, table, value) in [
            ("ArtistID", "djmdArtist", &tags.artist), ("GenreID", "djmdGenre", &tags.genre),
            ("LabelID", "djmdLabel", &tags.label), ("OrgArtistID", "djmdArtist", &tags.original_artist),
            ("ComposerID", "djmdArtist", &tags.composer), ("RemixerID", "djmdArtist", &tags.remixer),
        ] {
            if !value.is_empty() {
                let id = intern(&tx, table, "Name", value.trim(), &mut self.rng, &stamp)?;
                fields.push((column, id.map_or(Value::Null, Value::Text)));
            }
        }
        if !tags.album.is_empty() || !tags.album_artist.is_empty() {
            let current: Option<(String, String)> = tx.query_row(
                "SELECT COALESCE(a.Name, ''), COALESCE(ar.Name, '')
                   FROM djmdContent c JOIN djmdAlbum a ON a.ID = c.AlbumID AND a.rb_local_deleted = 0
                   LEFT JOIN djmdArtist ar ON ar.ID = a.AlbumArtistID AND ar.rb_local_deleted = 0
                  WHERE c.ID = ?1 AND c.rb_local_deleted = 0",
                [content], |r| Ok((r.get(0)?, r.get(1)?)),
            ).optional()?;
            let mut album_name = tags.album.trim();
            let mut album_artist = tags.album_artist.trim();
            if let Some((current_name, current_artist)) = &current {
                if album_name.is_empty() { album_name = current_name; }
                if album_artist.is_empty() && album_name == current_name { album_artist = current_artist; }
            }
            if !album_name.is_empty() && !current.as_ref().is_some_and(|(name, artist)| {
                album_name == name && album_artist == artist
            }) {
                let album = tagged_album(&tx, album_name, album_artist, &mut self.rng, &stamp)?;
                fields.push(("AlbumID", album.map_or(Value::Null, Value::Text)));
            }
        }
        if let Some(key) = tag_key_id(&tx, &tags.key, &mut self.rng, &stamp)? {
            fields.push(("KeyID", Value::Text(key)));
        }
        if tags.year != 0 { fields.push(("ReleaseYear", Value::Integer(i64::from(tags.year)))); }
        if let Some(date) = tags.release_date { fields.push(("ReleaseDate", Value::Text(date))); }
        if tags.track_no != 0 { fields.push(("TrackNo", Value::Integer(i64::from(tags.track_no)))); }
        if tags.disc_no != 0 { fields.push(("DiscNo", Value::Integer(i64::from(tags.disc_no)))); }
        if let Some(bpm) = tags.bpm_x100 {
            if can_reload_tempo(&tx, content)? {
                fields.push(("BPM", Value::Integer(i64::from(bpm))));
            }
        }
        let needs_cover = tx.query_row(
            "SELECT COALESCE(ImagePath, '') = '' FROM djmdContent WHERE ID = ?1 AND rb_local_deleted = 0",
            [content], |r| r.get::<_, bool>(0),
        ).optional()?.unwrap_or(false);
        if needs_cover {
            match save_embedded_cover(Path::new(&path), &share_root, &mut self.rng, &mut None) {
                Ok(Some(relative)) => fields.push(("ImagePath", Value::Text(relative))),
                Ok(None) => {}
                Err(error) => tracing::warn!(content, %error, "could not reload embedded artwork"),
            }
        }
        let mut changed = 0;
        let mut edits = Vec::new();
        for (column, value) in fields {
            let read = |tx: &rusqlite::Transaction<'_>| -> Result<Option<Value>> {
                tx.query_row(&format!("SELECT {column} FROM djmdContent WHERE ID=?1 AND rb_local_deleted=0"), [content], |r| r.get(0))
                    .optional()
                    .map_err(Into::into)
            };
            let before = read(&tx)?;
            let usn = next_usn(&tx)?;
            changed += tx.execute(&format!("UPDATE djmdContent SET {column}=?1, rb_local_usn=?2, updated_at=?3 WHERE ID=?4 AND rb_local_deleted=0"),
                params![value, usn, stamp, content])?;
            set_counter(&tx, usn)?;
            if let (Some(before), Some(after)) = (before, read(&tx)?) {
                let edit = TrackEdit { content: content.to_owned(), column, before, after };
                if !edit.is_empty() { edits.push(edit); }
            }
        }
        tx.commit()?;
        Ok((changed, edits))
    }

    /// A BPM typed over the analysed one: `128`, `128.5`.
    ///
    /// The grid in the track's `.DAT` is retimed to the new tempo from its
    /// first beat — the beats keep their count and their downbeats, only
    /// the spacing changes — and the `PQT2` copy of it is dropped, since a
    /// stale one beside a new grid is worse than none. New immutable files
    /// are flushed before BPM and `AnalysisDataPath` commit together. A crash
    /// can leave unreferenced files, but cannot change the old grid in place.
    pub fn set_bpm(&mut self, content: &str, value: &str) -> Result<Changed> {
        let bpm: f64 = value.trim().parse().map_err(|_| DbError::WriteRefused(format!("{value:?} is not a BPM")))?;
        if !bpm.is_finite() || !(20.0..=400.0).contains(&bpm) {
            return Err(DbError::WriteRefused(format!("{bpm} is outside 20 to 400 BPM")));
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "20 to 400, checked above")]
        let bpm_x100 = (bpm * 100.0).round() as u32;

        self.prepare()?;
        let location = self.library.location().clone();
        let uuid = self.rng.uuid4();
        let tx = self.library.connection_mut().transaction_with_behavior(TransactionBehavior::Immediate)?;
        let relative: Option<String> = tx.query_row(
            "SELECT AnalysisDataPath FROM djmdContent WHERE ID=?1 AND rb_local_deleted=0", [content], |r| r.get(0))?;
        let mut next_path = None;
        if let Some(relative) = relative.filter(|p| !p.is_empty()) {
            let dat = rbl_anlz::resolve(&location.share_root, &relative).map_err(|e| DbError::WriteRefused(e.to_string()))?;
            // An unreadable existing grid must not silently become a mismatched BPM.
            let anlz = rbl_anlz::Anlz::read(&dat).map_err(|e| DbError::WriteRefused(e.to_string()))?;
            if let Some(beats) = anlz.beat_grid().filter(|b| !b.is_empty()) {
                let retimed = retime(&beats, bpm_x100);
                let path = format!("/PIONEER/USBANLZ/{}/{uuid}/ANLZ0000.DAT", &uuid[..3]);
                let target = rbl_anlz::resolve(&location.share_root, &path).map_err(|e| DbError::WriteRefused(e.to_string()))?;
                let dir = target.parent().ok_or_else(|| DbError::WriteRefused("invalid analysis path".into()))?;
                rbl_core::durable::create_dir_all(dir)?;
                let primary = rbl_anlz::Anlz { header_extra: anlz.header_extra, sections: anlz.sections.into_iter().filter(|s| s.tag != rbl_core::FourCc::new(b"PQT2")).collect() };
                rbl_core::durable::write(&target, &primary.with_beat_grid(&retimed))?;
                // Keep every companion (including stems), with a consistent grid
                // in each ANLZ file. The old row and files stay usable until commit.
                for entry in std::fs::read_dir(dat.parent().ok_or_else(|| DbError::WriteRefused("invalid analysis path".into()))?)? {
                    let entry = entry?;
                    let source = entry.path();
                    if source == dat || !std::fs::metadata(&source)?.is_file() { continue; }
                    let is_anlz = source.file_stem() == dat.file_stem() && source.extension().is_some_and(|e| ["DAT", "EXT", "2EX"].iter().any(|ext| e.eq_ignore_ascii_case(ext)));
                    if is_anlz {
                        let file = rbl_anlz::Anlz::read(&source).map_err(|e| DbError::WriteRefused(e.to_string()))?;
                        let kept = rbl_anlz::Anlz { header_extra: file.header_extra, sections: file.sections.into_iter().filter(|s| s.tag != rbl_core::FourCc::new(b"PQT2")).collect() };
                        let destination = target.with_extension(source.extension().unwrap_or_default().to_string_lossy().to_ascii_uppercase());
                        rbl_core::durable::write(&destination, &kept.with_beat_grid(&retimed))?;
                    } else {
                        rbl_core::durable::copy(&source, &dir.join(entry.file_name()))?;
                    }
                }
                next_path = Some(path);
            }
        }
        let usn = next_usn(&tx)?;
        let rows = tx.execute("UPDATE djmdContent SET BPM=?1, AnalysisDataPath=COALESCE(?2, AnalysisDataPath), AnalysisUpdated=CAST(COALESCE(AnalysisUpdated, '0') AS INTEGER)+CASE WHEN ?2 IS NULL THEN 0 ELSE 1 END, rb_local_usn=?3, updated_at=?4 WHERE ID=?5 AND rb_local_deleted=0",
            params![bpm_x100, next_path, usn, time::now(), content])?;
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    /// A non-negative integer column, refused when the text is not one.
    fn touch_number(&mut self, content: &str, column: &str, value: &str, max: i64) -> Result<Changed> {
        let n = parse_number(value, max)?;
        self.touch_content(content, column, &Value::Integer(n))
    }

    /// A reference column: intern the name, then point the track at it.
    fn touch_reference(
        &mut self,
        content: &str,
        column: &str,
        table: &str,
        name: &str,
    ) -> Result<Changed> {
        if !WRITABLE_COLUMNS.contains(&column) || !LOOKUP_TABLES.contains(&table) {
            return Err(DbError::WriteRefused(format!("{table}.{column} is not a writable reference")));
        }
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // An emptied box points the track at `""`, not NULL [OBS: rekordbox
        // 7.2.14, Composer and Remixer, #279].
        let id = intern(&tx, table, "Name", name.trim(), &mut self.rng, &stamp)?.unwrap_or_default();
        let usn = next_usn(&tx)?;
        let sql = format!(
            "UPDATE djmdContent SET {column} = ?1, rb_local_usn = ?2, updated_at = ?3
             WHERE ID = ?4 AND rb_local_deleted = 0"
        );
        let rows = tx.execute(&sql, params![id, usn, stamp, content])?;
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    /// The key, looked up by its `ScaleName`; empty clears it.
    fn touch_key(&mut self, content: &str, name: &str) -> Result<Changed> {
        let name = name.trim();
        if name.is_empty() {
            return self.touch_content(content, "KeyID", &Value::Null);
        }
        let id: Option<String> = self
            .library
            .connection()
            .query_row(
                "SELECT ID FROM djmdKey WHERE ScaleName = ?1 AND rb_local_deleted = 0",
                params![name],
                |r| r.get(0),
            )
            .ok();
        let Some(id) = id else {
            return Err(DbError::WriteRefused(format!(
                "{name:?} is not a key the library knows; a new djmdKey row needs its Seq explained by a diff recording"
            )));
        };
        self.touch_content(content, "KeyID", &Value::Text(id))
    }

    /// A stored `FolderPath` as rekordbox reads it. See
    /// [`crate::Library::real_folder_path`].
    fn real_path(&self, folder_path: &str) -> String {
        self.library.real_folder_path(folder_path)
    }

    /// Points a track at a different file.
    ///
    /// For a track whose audio has moved. Only the location changes — the
    /// analysis, cues and playlist memberships all key off the track's id and
    /// stay where they are. `rb_file_id` follows the file, as rekordbox's
    /// `modifyContentFilePath` sets it ([`crate::file_id`]): left at the old
    /// file's number, a later Auto Relocate could take another file that
    /// happens to have it.
    pub fn relocate(&mut self, content: &str, path: &Path) -> Result<Changed> {
        self.relocate_manual_with_undo(&[(content.to_owned(), path.to_path_buf())]).map(|(changed, _)| changed)
    }

    /// Manual Relocate keeps the track's stored `FileNameL`, even if the
    /// chosen file has another basename. Rekordbox's `modifyContentFilePath`
    /// does not write that column (7.2.19 arm64, #454). Auto Relocate keeps
    /// its existing writer path while its UI remains hidden under #415.
    /// Ordinary local paths use the library's base-drive namespace, as import
    /// does; cloud and base-prefix-exempt rows retain their existing policy.
    pub fn relocate_manual_with_undo(&mut self, moves: &[(String, PathBuf)]) -> Result<(Changed, TrackRelocation)> {
        self.relocate_with_name_policy(moves, true)
    }

    /// Points each track of `moves` at its file in one transaction for the
    /// existing Auto Relocate path, and keeps each
    /// track's link (`FolderPath`, `FileNameL`, `rb_file_id`) before and
    /// after for Undo (#502). Every path is checked before anything is
    /// written: one that is not a file refuses the whole run. A track named
    /// twice is moved by its first entry; one not in the collection is
    /// passed over.
    pub fn relocate_with_undo(&mut self, moves: &[(String, PathBuf)]) -> Result<(Changed, TrackRelocation)> {
        self.relocate_with_name_policy(moves, false)
    }

    fn relocate_with_name_policy(&mut self, moves: &[(String, PathBuf)], preserve_name: bool) -> Result<(Changed, TrackRelocation)> {
        for (_, path) in moves {
            if !path.is_file() {
                return Err(DbError::WriteRefused(format!(
                    "{} is not a file; a track must point at one",
                    path.display()
                )));
            }
        }
        let mapping = preserve_name.then(|| self.library.drive_mapping()).flatten();
        self.prepare()?;
        let share_root = self.library.location().share_root.clone();
        let tx = self.library.connection_mut().transaction_with_behavior(TransactionBehavior::Immediate)?;
        let usn = next_usn(&tx)?;
        let stamp = time::now();
        let mut links = Vec::with_capacity(moves.len());
        let mut seen = std::collections::HashSet::with_capacity(moves.len());
        let mut rows = 0;
        for (content, path) in moves {
            if !seen.insert(content.as_str()) {
                continue;
            }
            let Some(before) = link_of(&tx, content)? else { continue };
            let mut ppth = Vec::new();
            if preserve_name {
                // Rekordbox renames the analysis files' `PPTH` with the file
                // and leaves them untouched when the name stays [OBS 7.2.14
                // Windows, #454].
                let new_name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                if matches!(&before[0], Value::Text(old) if base_name(old) != new_name) {
                    let analysis: Option<String> = tx
                        .query_row("SELECT AnalysisDataPath FROM djmdContent WHERE ID = ?1", params![content], |r| r.get(0))
                        .optional()?
                        .flatten();
                    ppth = ppth_plan(&share_root, analysis.as_deref(), &new_name);
                }
            }
            let name = if preserve_name {
                before[1].clone()
            } else {
                Value::Text(path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default())
            };
            let ordinary = preserve_name && tx.query_row(
                "SELECT (COALESCE(ContentLink, 0) & ?2) = 0 AND COALESCE(ServiceID, 0) = 0 FROM djmdContent WHERE ID = ?1",
                params![content, SPECIAL_PATH_LINKS], |row| row.get::<_, bool>(0),
            )?;
            let folder = if ordinary {
                // rekordbox stores a manually relocated Windows path as
                // `C:/Users/…` [OBS 7.2.14 Windows, #454].
                rekordbox_folder_path(&stored_file_path(path, mapping.as_ref())?)
            } else {
                path.to_string_lossy().into_owned()
            };
            let after = [
                Value::Text(folder),
                name,
                Value::Text(crate::file_id::column(path)),
            ];
            rows += write_link(&tx, content, &after, usn, &stamp)?;
            links.push(TrackLink { content: content.clone(), before, after, ppth });
        }
        set_counter(&tx, usn)?;
        let relocation = TrackRelocation { links };
        apply_ppth(relocation.links.iter().flat_map(|link| &link.ppth), false)?;
        if let Err(error) = tx.commit() {
            let _ = apply_ppth(relocation.links.iter().flat_map(|link| &link.ppth), true);
            return Err(error.into());
        }
        Ok((Changed { rows, usn }, relocation))
    }

    /// Puts back every link `edit` changed, in one transaction, last first.
    /// The old file need not be there: Undo restores where the library
    /// pointed, so a track whose old file is gone is missing again and can
    /// be relocated anew. Refused with [`DbError::Conflict`], writing
    /// nothing, as [`Self::relocation_conflict`] says.
    pub fn undo_relocation(&mut self, edit: &TrackRelocation) -> Result<Changed> {
        self.write_relocation(edit, true)
    }

    /// Points the tracks of `edit` at the files it chose again, under the
    /// same condition as [`Self::undo_relocation`] the other way round.
    pub fn redo_relocation(&mut self, edit: &TrackRelocation) -> Result<Changed> {
        self.write_relocation(edit, false)
    }

    /// Why Undo (`undo`) or Redo of `edit` would overwrite something written
    /// since outside the history, or `None` when it would not (#506): each
    /// track must still hold the link the history expects (the run's for
    /// Undo, the one it replaced for Redo), compared column by column with
    /// SQL `IS`, and no other track in the collection may have taken the
    /// file it would point at since, which would leave two tracks on one
    /// file.
    pub fn relocation_conflict(&self, edit: &TrackRelocation, undo: bool) -> Result<Option<String>> {
        relocation_conflict_in(self.library.connection(), edit, undo)
    }

    fn write_relocation(&mut self, edit: &TrackRelocation, undo: bool) -> Result<Changed> {
        self.prepare()?;
        let tx = self.library.connection_mut().transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(reason) = relocation_conflict_in(&tx, edit, undo)? {
            return Err(DbError::Conflict(reason));
        }
        let usn = next_usn(&tx)?;
        let stamp = time::now();
        let mut rows = 0;
        let ordered: Box<dyn Iterator<Item = &TrackLink>> =
            if undo { Box::new(edit.links.iter().rev()) } else { Box::new(edit.links.iter()) };
        for link in ordered {
            rows += write_link(&tx, &link.content, if undo { &link.before } else { &link.after }, usn, &stamp)?;
        }
        set_counter(&tx, usn)?;
        let ppth = || edit.links.iter().flat_map(|link| &link.ppth);
        if undo { apply_ppth(ppth().collect::<Vec<_>>().into_iter().rev(), true)? } else { apply_ppth(ppth(), false)? }
        if let Err(error) = tx.commit() {
            let _ = apply_ppth(ppth(), !undo);
            return Err(error.into());
        }
        Ok(Changed { rows, usn })
    }

    /// Soft-deletes a track and every playlist membership pointing at it.
    pub fn delete_track(&mut self, content: &str) -> Result<Changed> {
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let mut playlists = Vec::new();
        {
            let mut stmt = tx.prepare(
                "SELECT DISTINCT PlaylistID FROM djmdSongPlaylist
                 WHERE ContentID = ?1 AND rb_local_deleted = 0",
            )?;
            playlists.extend(
                stmt.query_map(params![content], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?,
            );
        }

        let mut usn = next_usn(&tx)?;
        let mut rows = tx.execute(
            "UPDATE djmdSongPlaylist SET rb_local_deleted = 1, rb_local_usn = ?1, updated_at = ?2
             WHERE ContentID = ?3 AND rb_local_deleted = 0",
            params![usn, stamp, content],
        )?;
        // Each affected playlist has to close its gaps, or TrackNo stops being
        // contiguous and rekordbox renders the playlist with holes. The USN it
        // hands back is discarded: `next_usn` below takes the maximum across
        // the tables, so it already accounts for whatever renumbering wrote.
        for playlist in &playlists {
            renumber(&tx, playlist, &stamp)?;
        }
        usn = next_usn(&tx)?;
        rows += tx.execute(
            "UPDATE djmdContent SET rb_local_deleted = 1, rb_local_usn = ?1, updated_at = ?2
             WHERE ID = ?3 AND rb_local_deleted = 0",
            params![usn, stamp, content],
        )?;
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    /// [`Writer::delete_tracks`], keeping the rows it soft-deleted and each
    /// affected playlist's numbering, so the removal can be undone. Tracks
    /// that are not live are left out of the edit.
    pub fn delete_tracks_with_undo(&mut self, contents: &[String]) -> Result<(Changed, TrackDeletion)> {
        let conn = self.library.connection();
        let mut live = Vec::new();
        let mut memberships = Vec::new();
        let mut affected = std::collections::BTreeSet::new();
        for content in contents {
            let found: i64 = conn.query_row(
                "SELECT COUNT(*) FROM djmdContent WHERE ID = ?1 AND rb_local_deleted = 0",
                params![content],
                |r| r.get(0),
            )?;
            if found == 0 || live.contains(content) {
                continue;
            }
            live.push(content.clone());
            let mut stmt = conn.prepare(
                "SELECT ID, PlaylistID FROM djmdSongPlaylist WHERE ContentID = ?1 AND rb_local_deleted = 0",
            )?;
            let rows = stmt
                .query_map(params![content], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for (id, playlist) in rows {
                memberships.push(id);
                affected.insert(playlist);
            }
        }
        let mut playlists = Vec::new();
        for playlist in affected {
            let numbered = numbered_members(conn, &playlist)?;
            playlists.push((playlist, numbered));
        }
        let edit = TrackDeletion { tracks: live.clone(), memberships, playlists };
        let changed = self.delete_tracks(&live)?;
        Ok((changed, edit))
    }

    pub fn undo_track_deletion(&mut self, edit: &TrackDeletion) -> Result<Changed> {
        self.set_track_deletion(edit, false)
    }

    pub fn redo_track_deletion(&mut self, edit: &TrackDeletion) -> Result<Changed> {
        self.set_track_deletion(edit, true)
    }

    fn set_track_deletion(&mut self, edit: &TrackDeletion, deleted: bool) -> Result<Changed> {
        if edit.is_empty() {
            return Err(DbError::WriteRefused("empty track-deletion history".to_owned()));
        }
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Every track must be where the history left it, and every affected
        // playlist must hold what the history left in it, in that order, or
        // a membership added or moved since would be lost or numbered twice.
        for content in &edit.tracks {
            let state: Option<i64> = tx
                .query_row("SELECT rb_local_deleted FROM djmdContent WHERE ID = ?1", params![content], |r| r.get(0))
                .optional()?;
            if state != Some(i64::from(!deleted)) {
                return Err(DbError::Conflict("the library's tracks have changed since".to_owned()));
            }
        }
        for (playlist, before) in &edit.playlists {
            let expected: Vec<&String> = before
                .iter()
                .map(|(id, _)| id)
                .filter(|id| deleted || !edit.memberships.contains(id))
                .collect();
            if !live_members(&tx, playlist)?.iter().eq(expected) {
                return Err(DbError::Conflict("the playlist's tracks have changed since".to_owned()));
            }
        }
        let mut rows = 0;
        let mut usn = next_usn(&tx)?;
        let mut next = usn;
        let take = |next: &mut i64| -> Result<i64> {
            let used = *next;
            *next = used.checked_add(1).ok_or_else(|| DbError::WriteRefused("local update counter overflow".into()))?;
            Ok(used)
        };
        for membership in &edit.memberships {
            let used = take(&mut next)?;
            rows += tx.execute(
                "UPDATE djmdSongPlaylist SET rb_local_deleted = ?1, rb_local_usn = ?2,
                    updated_at = ?3 WHERE ID = ?4 AND rb_local_deleted = ?5",
                params![i64::from(deleted), used, stamp, membership, i64::from(!deleted)],
            )?;
        }
        if deleted {
            for (playlist, _) in &edit.playlists {
                renumber_from(&tx, playlist, &stamp, &mut next)?;
            }
        } else {
            for (_, before) in &edit.playlists {
                for (membership, track_no) in before {
                    let used = take(&mut next)?;
                    rows += tx.execute(
                        "UPDATE djmdSongPlaylist SET TrackNo = ?1, rb_local_usn = ?2, updated_at = ?3
                         WHERE ID = ?4 AND rb_local_deleted = 0",
                        params![track_no, used, stamp, membership],
                    )?;
                }
            }
        }
        for content in &edit.tracks {
            let used = take(&mut next)?;
            rows += tx.execute(
                "UPDATE djmdContent SET rb_local_deleted = ?1, rb_local_usn = ?2, updated_at = ?3
                 WHERE ID = ?4 AND rb_local_deleted = ?5",
                params![i64::from(deleted), used, stamp, content, i64::from(!deleted)],
            )?;
        }
        if next > usn {
            usn = next - 1;
            set_counter(&tx, usn)?;
        }
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    /// Soft-deletes many tracks and every membership pointing at them, in one
    /// transaction: the same rows [`Writer::delete_track`] leaves for each,
    /// without its per-track scans. The memberships are found together, each
    /// affected playlist closes its gaps once, and the USN is counted up from
    /// one read. A track that is not live is skipped, as it is there.
    pub fn delete_tracks(&mut self, contents: &[String]) -> Result<Changed> {
        self.delete_tracks_expected(contents, None)
    }

    /// Companion removal verifies library identity and exact paths inside the
    /// deletion transaction. Retrying already tombstoned tracks is safe.
    pub fn delete_tracks_checked(&mut self, library_id: &str, tracks: &[(String, String)]) -> Result<Changed> {
        let ids: Vec<_> = tracks.iter().map(|(id, _)| id.clone()).collect();
        self.delete_tracks_expected(&ids, Some((library_id, tracks)))
    }

    fn delete_tracks_expected(&mut self, contents: &[String], expected: Option<(&str, &[(String, String)])>) -> Result<Changed> {
        use std::collections::BTreeSet;

        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        if let Some((library_id, tracks)) = expected {
            let current = crate::export_info::db_id(&tx)?;
            if current == 0 || current.to_string() != library_id || tracks.is_empty() || tracks.len() > 200 {
                return Err(DbError::WriteRefused("Library changed or invalid removal batch.".into()));
            }
            let selected: BTreeSet<_> = contents.iter().collect();
            for (id, path) in tracks {
                let stored: Option<String> = tx.query_row("SELECT FolderPath FROM djmdContent WHERE ID=?1", [id], |r| r.get(0)).optional()?;
                if path.is_empty() || stored.as_ref() != Some(path) {
                    return Err(DbError::WriteRefused("Track location changed. Preview deletion again.".into()));
                }
                let mut stmt = tx.prepare("SELECT ID FROM djmdContent WHERE FolderPath=?1 AND rb_local_deleted=0")?;
                let references = stmt.query_map([path], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
                if references.iter().any(|id| !selected.contains(id)) {
                    return Err(DbError::WriteRefused("Another collection track references this file. Include all references or keep the file.".into()));
                }
            }
        }

        let mut memberships: Vec<String> = Vec::new();
        let mut playlists: BTreeSet<String> = BTreeSet::new();
        for chunk in contents.chunks(500) {
            let marks = vec!["?"; chunk.len()].join(",");
            let mut stmt = tx.prepare(&format!(
                "SELECT ID, PlaylistID FROM djmdSongPlaylist
                 WHERE rb_local_deleted = 0 AND ContentID IN ({marks})"
            ))?;
            let found = stmt
                .query_map(rusqlite::params_from_iter(chunk), |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for (id, playlist) in found {
                memberships.push(id);
                playlists.insert(playlist);
            }
        }

        let start = next_usn(&tx)?;
        let mut next = start;
        let mut rows = 0;
        let take = |next: &mut i64| -> Result<i64> {
            let used = *next;
            *next = used.checked_add(1).ok_or_else(|| DbError::WriteRefused("local update counter overflow".into()))?;
            Ok(used)
        };
        for id in &memberships {
            let usn = take(&mut next)?;
            rows += tx.execute(
                "UPDATE djmdSongPlaylist SET rb_local_deleted = 1, rb_local_usn = ?1, updated_at = ?2
                 WHERE ID = ?3 AND rb_local_deleted = 0",
                params![usn, stamp, id],
            )?;
        }
        // Each affected playlist closes its gaps, or TrackNo stops being
        // contiguous and rekordbox renders the playlist with holes.
        for playlist in &playlists {
            renumber_from(&tx, playlist, &stamp, &mut next)?;
        }
        for content in contents {
            let usn = take(&mut next)?;
            rows += tx.execute(
                "UPDATE djmdContent SET rb_local_deleted = 1, rb_local_usn = ?1, updated_at = ?2
                 WHERE ID = ?3 AND rb_local_deleted = 0",
                params![usn, stamp, content],
            )?;
        }
        // The last USN handed out, or the first free one when nothing was.
        let usn = if next > start { next - 1 } else { start };
        if next > start {
            set_counter(&tx, usn)?;
        }
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    // --------------------------------------------------------------- plumbing

    /// One-column update on a playlist, with the bookkeeping attached.
    fn touch_playlist(&mut self, id: &str, column: &str, value: &Value) -> Result<Changed> {
        self.touch("djmdPlaylist", id, column, value)
    }

    /// One-column update on a track, with the bookkeeping attached.
    fn touch_content(&mut self, id: &str, column: &str, value: &Value) -> Result<Changed> {
        self.touch("djmdContent", id, column, value)
    }

    /// Sets one column, bumps the USN, stamps `updated_at`, moves the counter.
    ///
    /// The column name is not user input — it comes from the call sites in this
    /// file — but it is still checked against a list, because a name reaching
    /// this through a future caller would be a SQL injection straight into the
    /// user's library.
    fn touch(&mut self, table: &str, id: &str, column: &str, value: &Value) -> Result<Changed> {
        if !WRITABLE_COLUMNS.contains(&column) {
            return Err(DbError::WriteRefused(format!("{column} is not a writable column")));
        }
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let usn = next_usn(&tx)?;
        let sql = format!(
            "UPDATE {table} SET {column} = ?1, rb_local_usn = ?2, updated_at = ?3
             WHERE ID = ?4 AND rb_local_deleted = 0"
        );
        let rows = tx.execute(&sql, params![value, usn, stamp, id])?;
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    /// Takes the analysis off a track: the row goes back to how an
    /// unanalysed one reads.
    ///
    /// `BPM` to 0, `KeyID` and `AnalysisUpdated` to null, `AnalysisDataPath`
    /// to empty and `Analysed` to 0 — the value [`set_analysis`] looks for
    /// before it writes its own, so a track cleared here is re-registered
    /// rather than left with whatever analysed it first. `Length` stays: it
    /// is the file's, not the analysis's. The files themselves are the
    /// caller's to delete, in that order — a row naming files that are gone
    /// is worse than files nothing names.
    ///
    /// [`set_analysis`]: Self::set_analysis
    pub fn clear_analysis(&mut self, content: &str) -> Result<Changed> {
        self.prepare()?;
        let stamp = time::now();
        let tx = self
            .library
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let usn = next_usn(&tx)?;
        let rows = tx.execute(
            "UPDATE djmdContent SET
                BPM = 0,
                KeyID = NULL,
                AnalysisDataPath = '',
                Analysed = 0,
                AnalysisUpdated = NULL,
                rb_local_usn = ?1,
                updated_at = ?2
             WHERE ID = ?3 AND rb_local_deleted = 0",
            params![usn, stamp, content],
        )?;
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    /// Registers an analysis this app made for a track.
    ///
    /// One transaction: `BPM`, `KeyID` when the key is one the library
    /// names (an unknown name leaves the key as it was rather than creating
    /// a `djmdKey` row, whose `Seq` is unexplained), `AnalysisDataPath`,
    /// `Length`, `Analysed` and the integer `AnalysisUpdated` revision, with
    /// the usual bookkeeping. Initializes missing local-file `ContentLink`
    /// registration so rekordbox can display the preview. Existing flags
    /// are preserved. The files themselves are the caller's to have written
    /// first: a row that names files that are not there is worse than files
    /// nothing names.
    pub fn set_analysis(&mut self, content: &str, analysis: &AnalysisWrite<'_>) -> Result<Changed> {
        self.write_analysis(content, analysis, false)
    }

    /// Registers freshly authored DAT, EXT and 2EX files after publication.
    /// Refreshes waveform registration for ordinary local rows only.
    pub fn set_complete_local_analysis(&mut self, content: &str, analysis: &AnalysisWrite<'_>) -> Result<Changed> {
        self.write_analysis(content, analysis, true)
    }

    fn write_analysis(&mut self, content: &str, analysis: &AnalysisWrite<'_>, complete: bool) -> Result<Changed> {
        self.prepare()?;
        let stamp = time::now();
        let tx = self.library.connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Compatibility schemas without ServiceID cannot classify the row.
        let local_complete = if complete && tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('djmdContent') WHERE name = 'ServiceID' COLLATE NOCASE)",
            [],
            |row| row.get::<_, bool>(0),
        )? {
            format!("COALESCE(ServiceID, 0) = 0 AND (COALESCE(ContentLink, 0) & {}) = 0", crate::track_path::CLOUD_SHARED)
        } else {
            "0".into()
        };
        let key_id: Option<String> = match analysis.key.map(str::trim).filter(|k| !k.is_empty()) {
            Some(name) => tx
                .query_row(
                    "SELECT ID FROM djmdKey WHERE ScaleName = ?1 AND rb_local_deleted = 0",
                    params![name],
                    |r| r.get(0),
                )
                .optional()?,
            None => None,
        };
        let usn = next_usn(&tx)?;
        // Rekordbox 7.2.19 uses these bits to recognize current analysis:
        // RowDataTrack::isAnalyzedOldVer at 0x10008a5b0.
        let rows = tx.execute(
            &format!("UPDATE djmdContent SET
                BPM = ?1,
                KeyID = COALESCE(?2, KeyID),
                AnalysisDataPath = ?3,
                Length = COALESCE(?4, Length),
                Analysed = CASE
                    WHEN (COALESCE(Analysed, 0) & 127) IN (0, 1)
                    THEN (CASE WHEN {local_complete} THEN COALESCE(Analysed, 0) ELSE COALESCE(Analysed, 0) & 128 END) | ?5
                    WHEN {local_complete} AND (Analysed & 1) != 0
                    THEN Analysed | 0x20
                    ELSE Analysed
                END,
                ContentLink = CASE
                    WHEN {local_complete} THEN COALESCE(ContentLink, ?9) | 0xc0600
                    WHEN ?10 THEN ContentLink
                    ELSE COALESCE(ContentLink, ?9)
                END,
                AnalysisUpdated = CAST(COALESCE(AnalysisUpdated, '0') AS INTEGER) + 1,
                rb_local_usn = ?7,
                updated_at = ?6
             WHERE ID = ?8 AND rb_local_deleted = 0"),
            params![
                i64::from(analysis.bpm_x100),
                key_id,
                analysis.analysis_path,
                analysis.length_sec.map(i64::from),
                ANALYSED_BY_THIS_APP,
                stamp,
                usn,
                content,
                CONTENT_LINK_LOCAL,
                complete,
            ],
        )?;
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok(Changed { rows, usn })
    }

    /// Runs before every transaction.
    ///
    /// rekordbox can be launched between one edit and the next, so the check
    /// made when the session opened is not enough. The backup is taken once,
    /// before the first write of the session.
    fn prepare(&mut self) -> Result<()> {
        self.prepare_with(&is_rekordbox_running)
    }

    /// [`Self::prepare`] with the process scan injectable for tests.
    ///
    /// Every transaction scans, immediately before it, whatever the open
    /// did or however long the writer has been held: nothing is carried
    /// from the open and there is no time window. `prepare` has never
    /// honoured unsafe writes and still does not.
    fn prepare_with(&mut self, running: &dyn Fn() -> bool) -> Result<()> {
        // Only the installed library needs this: rekordbox holds that file's
        // WAL, and nothing else's.
        if self.library.location().is_real_install && running() {
            return Err(DbError::WriteRefused(
                "rekordbox is running. Quit it before making changes.".to_owned(),
            ));
        }
        if self.automatic_backups && !self.backup_taken {
            self.back_up()?;
            self.backup_taken = true;
        }
        Ok(())
    }

    /// Publishes a consistent, standalone `SQLCipher` snapshot. VACUUM INTO
    /// reads a SQLite snapshot, including committed WAL pages. A partial
    /// copy is never listed as a usable backup.
    fn back_up(&mut self) -> Result<PathBuf> {
        rbl_core::durable::create_dir_all(&self.backup_dir)
            .map_err(|e| DbError::Open(format!("{}: {e}", self.backup_dir.display())))?;
        let stamp = time::now().replace([' ', ':', '+', '.'], "-");
        let target = self.backup_dir.join(format!("master-{stamp}.db"));
        if target.exists() {
            return Err(DbError::WriteRefused(format!(
                "{} already exists; refusing to write over a backup",
                target.display()
            )));
        }

        let staging = tempfile::tempdir_in(&self.backup_dir)?;
        let staged = staging.path().join("master.db");
        self.library.connection().execute("VACUUM main INTO ?1", [staged.to_string_lossy().as_ref()])?;
        rbl_core::durable::replace(&staged, &target)?;

        prune_backups(&self.backup_dir, BACKUPS_KEPT);
        tracing::info!(path = %target.display(), "backed up the library before writing");
        Ok(target)
    }

    /// Copies the library aside on request — Preferences › Advanced ›
    /// Database management — and says where the copy went.
    pub fn back_up_now(&mut self) -> Result<PathBuf> {
        let copy = self.back_up()?;
        // The session's backup is this one: a write that follows in the
        // same millisecond must not take another under the same name.
        self.backup_taken = true;
        Ok(copy)
    }

    /// Finds an id no row in `table` is using.
    fn unused_id(&mut self, table: &str) -> Result<String> {
        let sql = format!("SELECT COUNT(*) FROM {table} WHERE ID = ?1");
        for _ in 0..ID_ATTEMPTS {
            let candidate = self.rng.numeric_id(MAX_PLAYLIST_ID);
            let taken: i64 =
                self.library.connection().query_row(&sql, params![candidate], |r| r.get(0))?;
            if taken == 0 {
                return Ok(candidate);
            }
        }
        Err(DbError::WriteRefused(format!(
            "could not find an unused id for {table} in {ID_ATTEMPTS} attempts"
        )))
    }
}

/// One line of an import report for a file left out: its name, then why.
/// The whole path goes to the log, so a skip can be traced after the status
/// line has cleared.
pub fn skipped_file(file: &Path, reason: &str) -> String {
    tracing::warn!(path = %file.display(), reason, "import skipped a file");
    let name = file.file_name().map_or_else(|| file.display().to_string(), |n| n.to_string_lossy().into_owned());
    format!("{name}: {reason}")
}

/// Reads the tags of every path, on as many threads as the machine has cores
/// (up to eight). Reading a file's tags is disk and decode work that touches
/// no database, so it is the one part of an import that can overlap.
fn read_tags_parallel(
    paths: &[PathBuf],
) -> Vec<std::result::Result<crate::import::TrackTags, crate::import::ImportError>> {
    let threads = std::thread::available_parallelism().map_or(1, usize::from).min(8);
    if threads <= 1 || paths.len() < 2 {
        return paths.iter().map(|p| crate::import::read_tags(p)).collect();
    }
    let size = paths.len().div_ceil(threads);
    std::thread::scope(|scope| {
        let workers: Vec<_> = paths
            .chunks(size)
            .map(|chunk| {
                let worker = scope.spawn(move || chunk.iter().map(|p| crate::import::read_tags(p)).collect::<Vec<_>>());
                (chunk, worker)
            })
            .collect();
        // One result per path, in order, even if a reader thread panicked:
        // its files are refused rather than dropping out of step.
        workers
            .into_iter()
            .flat_map(|(chunk, worker)| {
                worker.join().unwrap_or_else(|_| {
                    chunk
                        .iter()
                        .map(|p| Err(crate::import::ImportError::Unreadable {
                            path: p.display().to_string(),
                            reason: "reading its tags failed".to_owned(),
                        }))
                        .collect()
                })
            })
            .collect()
    })
}

/// A random id below `limit` that no row of `table` has.
fn unused_id_in(conn: &Connection, rng: &mut Rng, table: &str, limit: u64) -> Result<String> {
    let sql = format!("SELECT COUNT(*) FROM {table} WHERE ID = ?1");
    for _ in 0..ID_ATTEMPTS {
        let candidate = rng.numeric_id(limit);
        let taken: i64 = conn.query_row(&sql, params![candidate], |r| r.get(0))?;
        if taken == 0 {
            return Ok(candidate);
        }
    }
    Err(DbError::WriteRefused(format!(
        "could not find an unused id for {table} in {ID_ATTEMPTS} attempts"
    )))
}

/// The registry's own count of local updates, without the scan of every
/// table that [`next_usn`] makes.
fn registry_counter(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT COALESCE(int_1, 0) FROM agentRegistry WHERE registry_id = 'localUpdateCount'",
        [],
        |r| r.get(0),
    )?)
}

// The cloud resolver and stock base-prefix exemption have distinct ownership.
// Other ContentLink bits do not change the ordinary local path contract.
const SPECIAL_PATH_LINKS: i64 = crate::track_path::CLOUD_SHARED | 0x80;

struct ImportPath {
    raw: String,
    folder: String,
    aliases: Vec<String>,
}

impl ImportPath {
    fn existing_id(&self, conn: &Connection) -> Result<Option<String>> {
        let mut found = None;
        for alias in &self.aliases {
            let id = conn.query_row(
                "SELECT ID FROM djmdContent WHERE FolderPath = ?1 AND rb_local_deleted = 0
                 AND (?2 OR ((COALESCE(ContentLink, 0) & ?3) = 0 AND COALESCE(ServiceID, 0) = 0))
                 ORDER BY ID LIMIT 1",
                params![alias, alias == &self.raw, SPECIAL_PATH_LINKS], |row| row.get::<_, String>(0),
            ).optional()?;
            merge_import_id(&mut found, id.as_ref())?;
        }
        Ok(found)
    }

    fn new(path: &Path, mapping: Option<&crate::DriveMapping>) -> Result<Self> {
        let import_path = Self::from_native(&path.to_string_lossy(), mapping, cfg!(windows))?;
        #[cfg(target_os = "macos")]
        let import_path = {
            let mut import_path = import_path;
            if path.to_str().is_some() {
                import_path.add_unicode_aliases(mapping, crate::path_map::active(), regular_file_identity);
            }
            import_path
        };
        Ok(import_path)
    }

    fn file_name(&self, path: &Path) -> String {
        let spelling = if cfg!(target_os = "macos") { Path::new(&self.folder) } else { path };
        spelling.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
    }

    fn from_native(raw: &str, mapping: Option<&crate::DriveMapping>, windows: bool) -> Result<Self> {
        // Ordinary Windows drive paths use unified spelling in the database.
        // A Unix filename may contain a literal backslash; the physical PathBuf
        // used for tags and rb_file_id is never changed.
        let unified = import_path_spelling(raw, windows);
        let folder = stored_folder(raw, &unified, mapping)?;
        let mut aliases = vec![folder.clone()];
        for alias in [raw, &unified] {
            // A preserved old-base spelling must not acquire the other
            // volume's canonical alias just because separators were unified.
            if alias == unified.as_str() && folder == raw && mapping.is_some_and(|m| m.apply(alias) != alias) {
                continue;
            }
            if !aliases.iter().any(|held| held == alias) {
                aliases.push(alias.to_owned());
            }
        }
        if windows && has_drive_root(&unified) {
            let native = unified.replace('/', "\\");
            for spelling in [&unified, &native] {
                for uppercase in [true, false] {
                    let mut alias = spelling.clone();
                    if uppercase { alias[..1].make_ascii_uppercase(); } else { alias[..1].make_ascii_lowercase(); }
                    // Drive-letter case is equivalent on Windows; the tail
                    // is exact. Never reintroduce an unsafe base-drive alias.
                    if folder == raw && mapping.is_some_and(|m| m.apply(&alias) != alias) {
                        continue;
                    }
                    if !aliases.contains(&alias) {
                        aliases.push(alias);
                    }
                }
            }
        }
        Ok(Self { raw: raw.to_owned(), folder, aliases })
    }

    #[cfg(any(target_os = "macos", test))]
    fn add_unicode_aliases(
        &mut self,
        mapping: Option<&crate::DriveMapping>,
        rules: std::sync::Arc<crate::path_map::PathRules>,
        identity: impl Fn(&Path) -> Option<(u64, u64)>,
    ) {
        use unicode_normalization::UnicodeNormalization;

        if self.raw.is_ascii() && self.folder.is_ascii() {
            return;
        }
        // Track reads resolve the reserved cloud namespace after drive
        // substitution. A local stat cannot verify aliases in that namespace.
        let resolver = crate::track_path::TrackPaths::new(mapping.cloned(), None, None).with_rules(rules);
        let working_folder = resolver.stored_to_local(&self.folder);
        if self.raw.starts_with("/contents_") || working_folder.starts_with("/contents_") {
            return;
        }
        // Consider both namespaces when the current or stored drive prefix
        // itself contains accents. Only the reader-resolved path can prove
        // that a database alias addresses the file we are importing.
        let mut candidates = Vec::new();
        for path in [&self.raw, &self.folder] {
            for spelling in [path.nfc().collect::<String>(), path.nfd().collect()] {
                if spelling == *path {
                    continue;
                }
                if let Some(mapping) = mapping {
                    candidates.push(mapping.store(&spelling).into_owned());
                }
                candidates.push(spelling);
            }
        }
        // [OBS rekordbox 6/7 macOS, APFS] New local rows use NFC for both
        // stored fields. Keep the selected spelling for exact row matches.
        let precomposed = self.folder.nfc().collect::<String>();
        let mut source_identity = None;
        for alias in candidates {
            if self.aliases.contains(&alias) {
                continue;
            }
            let local_path = resolver.stored_to_local(&alias);
            if local_path.starts_with("/contents_") {
                continue;
            }
            let Some(source) = *source_identity.get_or_insert_with(|| identity(Path::new(&self.raw))) else {
                return;
            };
            if identity(Path::new(&local_path)) == Some(source) {
                if alias == precomposed {
                    self.folder.clone_from(&alias);
                }
                self.aliases.push(alias);
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn regular_file_identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;

    let metadata = std::fs::metadata(path).ok()?;
    (metadata.is_file() && metadata.ino() != 0).then(|| (metadata.dev(), metadata.ino()))
}

fn has_drive_root(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 3 && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':' && matches!(bytes[2], b'/' | b'\\')
}

fn import_path_spelling(raw: &str, windows: bool) -> String {
    if windows && has_drive_root(raw) {
        raw.replace('\\', "/")
    } else {
        // UNC, device/verbatim prefixes and relative paths keep their native
        // spelling: ordinary drive-letter portability proves nothing for them.
        raw.to_owned()
    }
}

fn stored_folder(raw: &str, unified: &str, mapping: Option<&crate::DriveMapping>) -> Result<String> {
    let folder = if let Some(mapping) = mapping {
        match mapping.store(unified) {
            std::borrow::Cow::Owned(stored) => stored,
            std::borrow::Cow::Borrowed(_) => {
                if mapping.apply(unified) == unified {
                    unified.to_owned()
                } else {
                    // An off-volume path already in the base namespace must
                    // not become a different current-volume file. Keep a
                    // legacy spelling the reader leaves untouched, or refuse.
                    if mapping.apply(raw) != raw {
                        return Err(DbError::WriteRefused("file path conflicts with the library's base drive mapping".to_owned()));
                    }
                    raw.to_owned()
                }
            }
        }
    } else {
        unified.to_owned()
    };
    Ok(folder)
}

fn stored_file_path(path: &Path, mapping: Option<&crate::DriveMapping>) -> Result<String> {
    Ok(ImportPath::new(path, mapping)?.folder)
}

fn import_paths(library: &Library, paths: &[PathBuf]) -> Vec<Result<ImportPath>> {
    let mapping = library.drive_mapping();
    paths.iter().map(|path| ImportPath::new(path, mapping.as_ref())).collect()
}

fn merge_import_id(found: &mut Option<String>, next: Option<&String>) -> Result<()> {
    if let Some(next) = next {
        if found.as_ref().is_some_and(|id| id != next) {
            return Err(DbError::Conflict("different tracks occupy the file's stored and current paths".to_owned()));
        }
        *found = Some(next.clone());
    }
    Ok(())
}

/// The `MasterDBID` and `DeviceID` an imported row carries: the library's
/// own pair, as rekordbox writes them.
///
/// The id is read as every other consumer reads it ([`crate::export_info::db_id`]),
/// not as text: an id held as an integer or blob used to fail the text read
/// and be swallowed, so rows were written with no owner. A library with no id
/// gives `None`; one whose id is present but damaged refuses the import, so
/// no row is written with an owner no sync would match (#774).
fn library_device(conn: &Connection) -> Result<(Option<String>, Option<String>)> {
    let master_db = match crate::export_info::db_id(conn)? {
        0 => None,
        id => Some(id.to_string()),
    };
    let device = conn
        .query_row("SELECT DeviceID FROM djmdProperty LIMIT 1", [], |r| r.get::<_, Option<String>>(0))
        .unwrap_or(None);
    Ok((master_db, device))
}

/// The rows [`Writer::import_files`] makes, inside a transaction the caller
/// owns: one outcome per path, in order, and the last USN used, if any, for
/// the caller to set the counter to before it commits.
fn insert_files(
    tx: &Connection,
    rng: &mut Rng,
    paths: &[PathBuf],
    stored_paths: &[Result<ImportPath>],
    tags: Vec<std::result::Result<crate::import::TrackTags, crate::import::ImportError>>,
    stamp: &str,
) -> Result<(Vec<ImportOutcome>, Option<i64>)> {
    use std::collections::HashMap;

    if paths.is_empty() {
        return Ok((Vec::new(), None));
    }
    let today = stamp.get(..10).unwrap_or_default().to_owned();
    let (master_db, device) = library_device(tx)?;

    // Where the library already holds each path, the lowest id first as
    // `track_id_at` answers it. One pass over the table, kept for the
    // paths of this batch only.
    let wanted: std::collections::HashSet<String> =
        stored_paths.iter().filter_map(|p| p.as_ref().ok()).flat_map(|p| p.aliases.iter().cloned()).collect();
    let mut held: HashMap<String, (String, Option<String>)> = HashMap::new();
    {
        let mut stmt = tx.prepare(
            "SELECT FolderPath, ID, (COALESCE(ContentLink, 0) & ?1) = 0 AND COALESCE(ServiceID, 0) = 0
             FROM djmdContent WHERE rb_local_deleted = 0 ORDER BY ID",
        )?;
        let mut rows = stmt.query([SPECIAL_PATH_LINKS])?;
        while let Some(row) = rows.next()? {
            let folder: Option<String> = row.get(0)?;
            if let Some(folder) = folder.filter(|f| wanted.contains(f)) {
                let id: String = row.get(1)?;
                let ordinary: bool = row.get(2)?;
                let entry = held.entry(folder).or_insert_with(|| (id.clone(), None));
                if ordinary && entry.1.is_none() {
                    entry.1 = Some(id);
                }
            }
        }
    }

    let mut names: HashMap<(&'static str, String), Option<String>> = HashMap::new();
    let mut next_usn_value: Option<i64> = None;
    let mut last_usn: Option<i64> = None;
    let mut outcomes = Vec::with_capacity(paths.len());

    for ((path, stored), tags) in paths.iter().zip(stored_paths).zip(tags) {
        let stored = match stored {
            Ok(stored) => stored,
            Err(error) => {
                outcomes.push(ImportOutcome::Refused(error.to_string()));
                continue;
            }
        };
        let folder = &stored.folder;
        let mut existing = None;
        let identity = stored.aliases.iter().try_for_each(|alias| {
            let next = held.get(alias).and_then(|(any, ordinary)| {
                if alias == &stored.raw { Some(any) } else { ordinary.as_ref() }
            });
            merge_import_id(&mut existing, next)
        });
        if let Err(error) = identity {
            outcomes.push(ImportOutcome::Refused(error.to_string()));
            continue;
        }
        if let Some(id) = existing {
            outcomes.push(ImportOutcome::Existing(id));
            continue;
        }
        let tags = match tags {
            Ok(tags) => tags,
            Err(e) => {
                outcomes.push(ImportOutcome::Refused(e.reason()));
                continue;
            }
        };

        let mut name_id = |table: &'static str, column: &str, name: &str, rng: &mut Rng| -> Result<Option<String>> {
            if let Some(id) = names.get(&(table, name.to_owned())) {
                return Ok(id.clone());
            }
            let id = if table == "djmdKey" {
                tag_key_id(tx, name, rng, stamp)?
            } else {
                intern(tx, table, column, name, rng, stamp)?
            };
            names.insert((table, name.to_owned()), id.clone());
            Ok(id)
        };
        let artist = name_id("djmdArtist", "Name", &tags.artist, rng)?;
        let album = if tags.album_artist.is_empty() {
            name_id("djmdAlbum", "Name", &tags.album, rng)?
        } else {
            tagged_album(tx, &tags.album, &tags.album_artist, rng, stamp)?
        };
        let genre = name_id("djmdGenre", "Name", &tags.genre, rng)?;
        let label = name_id("djmdLabel", "Name", &tags.label, rng)?;
        let key = name_id("djmdKey", "ScaleName", &tags.key, rng)?;

        let credits = tagged_credits(tx, &tags, rng, stamp)?;
        let id = unused_id_in(tx, rng, "djmdContent", MAX_CONTENT_ID)?;
        let uuid = rng.uuid4();
        // Making a lookup row above moves the registry's counter, so the
        // next USN is whichever is larger: what this batch has counted to,
        // or what the registry now says.
        let usn = match next_usn_value {
            None => next_usn(tx)?,
            Some(counted) => counted.max(registry_counter(tx)?.saturating_add(1)),
        };
        let file_name = stored.file_name(path);
        insert_content(
            tx,
            &NewContent {
                id: &id, uuid: &uuid, folder, file_name: &file_name, path, tags: &tags,
                artist: &artist, album: &album, genre: &genre, label: &label, key: &key, credits: &credits,
                today: &today, stamp, master_db: &master_db, device: &device, usn,
            },
        )?;
        next_usn_value = Some(usn.checked_add(1).ok_or_else(|| {
            DbError::WriteRefused("local update counter overflow".into())
        })?);
        last_usn = Some(usn);
        held.insert(folder.clone(), (id.clone(), Some(id.clone())));
        outcomes.push(ImportOutcome::Added(id));
    }
    Ok((outcomes, last_usn))
}

/// What importing one path of a batch came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportOutcome {
    /// A new row, with its id.
    Added(String),
    /// The library already held the file, under this id.
    Existing(String),
    /// Not imported, and why.
    Refused(String),
}

/// What one imported file puts in a `djmdContent` row.
struct NewContent<'a> {
    id: &'a str,
    uuid: &'a str,
    folder: &'a str,
    file_name: &'a str,
    path: &'a Path,
    tags: &'a crate::import::TrackTags,
    artist: &'a Option<String>,
    album: &'a Option<String>,
    genre: &'a Option<String>,
    label: &'a Option<String>,
    key: &'a Option<String>,
    credits: &'a TaggedCredits,
    today: &'a str,
    stamp: &'a str,
    master_db: &'a Option<String>,
    device: &'a Option<String>,
    usn: i64,
}

/// The one `INSERT` an imported file goes through, whether it comes alone
/// ([`Writer::import_file`]) or in a batch ([`Writer::import_files`]).
fn insert_content(conn: &Connection, row: &NewContent<'_>) -> Result<()> {
    let NewContent {
        id, uuid, folder, file_name, path, tags, artist, album, genre, label, key, credits,
        today, stamp, master_db, device, usn,
    } = row;
// Base columns rekordbox 7 fills on a file it imports itself, as on
// the 645 rows it made on this machine [OBS] — the empty strings are
// empty strings there, not NULLs. `rb_file_id` is the file system's number
// for the file, as rekordbox writes it ([`crate::file_id`]). Left unset
// because their values are [UNKNOWN]: `ContentLink` (one constant on 643 of
// 645 rows), and the three `*Updated` counters, which rekordbox sets as it
// goes.
    conn.execute(
        "INSERT INTO djmdContent
                (ID, FolderPath, FileNameL, FileNameS, Title, Subtitle, ArtistID, AlbumID, GenreID, LabelID, KeyID,
                 Length, BitRate, BitDepth, SampleRate, FileSize, FileType, ReleaseYear, TrackNo, DiscNo,
                 Commnt, Rating, ColorID, DJPlayCount, Analysed, UUID,
                 StockDate, DateCreated, MasterDBID, MasterSongID, DeviceID, HotCueAutoLoad,
                 OrgFolderPath, ModifiedByRBM, DeliveryControl, DeliveryComment, Lyricist, Reserved1, ExtInfo,
                 SamplerTrackInfo, SamplerPlayOffset, SamplerGain, VideoAssociate, LyricStatus, ServiceID,
                 rb_data_status, rb_local_data_status, rb_local_deleted, rb_local_synced,
                 usn, rb_local_usn, created_at, updated_at, rb_file_id, ReleaseDate,
                 OrgArtistID, ComposerID, RemixerID, ISRC, BPM)
             VALUES (?1, ?2, ?3, '', ?4, ?27, ?5, ?6, ?7, ?8, ?24,
                     ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?28,
                     ?17, 0, 0, 0, NULL, ?18,
                     ?19, ?19, ?20, ?1, ?21, 'on',
                     '', '', '', '', ?29, '', 'null',
                     0, 0, 0, 0, 0, 0,
                     0, 0, 0, 0,
                     NULL, ?22, ?23, ?23, ?25, ?26, ?30, ?31, ?32, ?33, ?34)",
        params![
            id,
            folder,
            file_name,
            tags.title,
            artist,
            album,
            genre,
            label,
            i64::from(tags.duration_sec),
            i64::from(tags.bitrate),
            i64::from(tags.bit_depth),
            i64::from(tags.sample_rate),
            i64::try_from(tags.file_size).unwrap_or(0),
            tags.mp4_file_type.or_else(|| crate::import::file_type(path)),
            i64::from(tags.year),
            i64::from(tags.track_no),
            tags.comment,
            uuid,
            today,
            master_db,
            device,
            usn,
            stamp,
            key,
            crate::file_id::column(path),
            tags.release_date,
            tags.subtitle,
            i64::from(tags.disc_no),
            tags.lyricist,
            credits.original_artist,
            credits.composer,
            credits.remixer,
            (!tags.isrc.is_empty()).then_some(tags.isrc.as_str()),
            tags.bpm_x100.map(i64::from),
        ],
    )?;
    Ok(())
}

/// Finds a lookup row by name, or makes one, returning its id.
///
/// An empty name is `NO_ID` — the empty string — because rekordbox leaves the
/// reference off rather than pointing at a blank row.
/// The `djmdContent` column an information-panel field is stored in; `None`
/// for the BPM, which the beat grid owns.
fn field_column(field: TrackField) -> Option<&'static str> {
    Some(match field {
        TrackField::Title => "Title",
        TrackField::Artist => "ArtistID",
        TrackField::Album => "AlbumID",
        TrackField::Year => "ReleaseYear",
        TrackField::TrackNumber => "TrackNo",
        TrackField::DiscNumber => "DiscNo",
        TrackField::OriginalArtist => "OrgArtistID",
        TrackField::Composer => "ComposerID",
        TrackField::Remixer => "RemixerID",
        TrackField::Lyricist => "Lyricist",
        TrackField::PlayCount => "DJPlayCount",
        TrackField::Genre => "GenreID",
        TrackField::Label => "LabelID",
        TrackField::Key => "KeyID",
        TrackField::Bpm => return None,
    })
}

/// The largest value a number box takes; `None` for a field that is not one.
fn number_max(field: TrackField) -> Option<i64> {
    match field {
        TrackField::Year | TrackField::TrackNumber => Some(9999),
        TrackField::DiscNumber => Some(999),
        TrackField::PlayCount => Some(999_999),
        _ => None,
    }
}

/// A number box's text as the number to store: empty is zero, as rekordbox
/// writes an emptied Year box [OBS: rekordbox 7.2.14, #279]; anything else
/// must be a whole number from 0 to `max`.
fn parse_number(value: &str, max: i64) -> Result<i64> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(0);
    }
    let n: i64 = value
        .parse()
        .map_err(|_| DbError::WriteRefused(format!("{value:?} is not a whole number")))?;
    if !(0..=max).contains(&n) {
        return Err(DbError::WriteRefused(format!("{n} is outside 0 to {max}")));
    }
    Ok(n)
}

struct TaggedCredits {
    original_artist: Option<String>,
    composer: Option<String>,
    remixer: Option<String>,
}

fn added_import_id(outcome: &ImportOutcome) -> Option<&str> {
    match outcome {
        ImportOutcome::Added(id) => Some(id),
        _ => None,
    }
}

/// Artwork for a committed file import, bound to the original library.
pub struct ImportCoverBatch {
    file: rbl_core::durable::FileIdentity,
    master_db: PathBuf,
    share_root: PathBuf,
    sources: Vec<ImportCoverSource>,
}

#[derive(PartialEq, Eq)]
struct ImportCoverSource {
    id: String,
    uuid: String,
    stored_path: String,
    path: PathBuf,
    revision: CoverMediaRevision,
}

#[derive(PartialEq, Eq)]
struct CoverMediaRevision {
    file: rbl_core::durable::FileIdentity,
    bytes: u64,
    modified: std::time::SystemTime,
}

impl CoverMediaRevision {
    fn at(path: &Path) -> std::io::Result<Self> {
        let file = std::fs::File::open(path)?;
        let metadata = file.metadata()?;
        Ok(Self {
            file: rbl_core::durable::file_identity(&file)?,
            bytes: metadata.len(),
            modified: metadata.modified()?,
        })
    }

    fn matches(&self, path: &Path) -> bool {
        Self::at(path).is_ok_and(|observed| observed == *self)
    }
}

/// One cover ready for publication through a guarded writer.
#[derive(Clone, Copy)]
pub struct PreparedImportCover<'a> {
    batch: &'a ImportCoverBatch,
    source: &'a ImportCoverSource,
    cover: &'a EmbeddedCover,
}

impl ImportCoverBatch {
    /// Check that the imported IDs still refer to the selected library.
    pub fn matches_library(&self, location: &crate::LibraryLocation) -> bool {
        self.master_db == location.master_db
            && self.share_root == location.share_root
            && rbl_core::durable::file_identity_at(&self.master_db).ok() == Some(self.file)
    }

    /// Prepare one cover at a time outside the caller's edit lock. The
    /// callback acquires a writer only after image preparation finishes.
    pub fn finish(&self, mut publish: impl FnMut(PreparedImportCover<'_>) -> Result<bool>) {
        let mut last_cover = None;
        for source in &self.sources {
            if rbl_core::durable::file_identity_at(&self.master_db).ok() != Some(self.file) {
                break;
            }
            if !source.revision.matches(&source.path) {
                continue;
            }
            let result = (|| {
                let Some(cover) = prepare_embedded_cover(&source.path, &mut last_cover)? else {
                    return Ok(false);
                };
                publish(PreparedImportCover { batch: self, source, cover: &cover })
            })();
            if let Err(error) = result {
                tracing::warn!(content = source.id, %error, "could not import embedded artwork");
            }
        }
    }
}

// Retain one original for exact comparison. A large cover still imports
// normally without keeping its original bytes beyond the current track.
const CACHED_COVER_LIMIT: usize = 4 * 1024 * 1024;

struct EmbeddedCover {
    original: Vec<u8>,
    extension: &'static str,
    thumbnails: ArtworkThumbnails,
}

impl EmbeddedCover {
    fn write(&self, share_root: &Path, rng: &mut Rng) -> Result<String> {
        let uuid = rng.uuid4();
        let bucket = uuid.get(..3).unwrap_or("000");
        let relative = format!("/PIONEER/Artwork/{bucket}/{uuid}/artwork.{}", self.extension);
        let target = rbl_anlz::resolve(share_root, &relative).map_err(|e| DbError::WriteRefused(e.to_string()))?;
        write_artwork_original(&target, &self.original)?;
        write_artwork_thumbnails(&target, &self.thumbnails)?;
        Ok(relative)
    }
}

fn save_embedded_cover(
    path: &Path, share_root: &Path, rng: &mut Rng, last_cover: &mut Option<std::sync::Arc<EmbeddedCover>>,
) -> Result<Option<String>> {
    prepare_embedded_cover(path, last_cover)?
        .map(|cover| cover.write(share_root, rng)).transpose()
}

fn prepare_embedded_cover(
    path: &Path, last_cover: &mut Option<std::sync::Arc<EmbeddedCover>>,
) -> Result<Option<std::sync::Arc<EmbeddedCover>>> {
    let Some(bytes) = crate::import::read_artwork(path)
        .map_err(|e| DbError::WriteRefused(e.to_string()))? else {
        return Ok(None);
    };
    if let Some(cover) = last_cover.as_ref().filter(|cover| cover.original == bytes) {
        return Ok(Some(std::sync::Arc::clone(cover)));
    }
    let format = image::guess_format(&bytes)
        .map_err(|e| DbError::WriteRefused(format!("invalid embedded artwork: {e}")))?;
    let extension = match format {
        image::ImageFormat::Jpeg => "jpg",
        image::ImageFormat::Png => "png",
        _ => return Ok(None),
    };
    // Decode once, before publishing files or a path rekordbox cannot draw.
    let decoded = image::load_from_memory_with_format(&bytes, format)
        .map_err(|e| DbError::WriteRefused(format!("invalid embedded artwork: {e}")))?;
    let cover = std::sync::Arc::new(EmbeddedCover { extension, thumbnails: encode_artwork_thumbnails(&decoded), original: bytes });
    if cover.original.len() <= CACHED_COVER_LIMIT {
        *last_cover = Some(std::sync::Arc::clone(&cover));
    }
    Ok(Some(cover))
}

fn can_reload_tempo(conn: &Connection, content: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT COALESCE(Analysed, 0) = 0 AND COALESCE(AnalysisDataPath, '') = ''
           FROM djmdContent WHERE ID = ?1 AND rb_local_deleted = 0",
        [content], |r| r.get::<_, bool>(0),
    ).optional()?.unwrap_or(false))
}

fn tagged_credits(conn: &Connection, tags: &crate::import::TrackTags, rng: &mut Rng, stamp: &str) -> Result<TaggedCredits> {
    Ok(TaggedCredits {
        original_artist: intern(conn, "djmdArtist", "Name", &tags.original_artist, rng, stamp)?,
        composer: intern(conn, "djmdArtist", "Name", &tags.composer, rng, stamp)?,
        remixer: intern(conn, "djmdArtist", "Name", &tags.remixer, rng, stamp)?,
    })
}

/// Match tagged album artists without rewriting an album shared by other tracks.
fn tagged_album(conn: &Connection, name: &str, album_artist: &str, rng: &mut Rng, stamp: &str) -> Result<Option<String>> {
    if name.is_empty() || album_artist.is_empty() {
        return intern(conn, "djmdAlbum", "Name", name, rng, stamp);
    }
    let found = conn.query_row(
        "SELECT a.ID FROM djmdAlbum a JOIN djmdArtist ar ON ar.ID = a.AlbumArtistID
          WHERE a.Name = ?1 AND ar.Name = ?2 AND a.rb_local_deleted = 0 AND ar.rb_local_deleted = 0
          ORDER BY a.ID LIMIT 1",
        params![name, album_artist], |r| r.get::<_, String>(0),
    ).optional()?;
    if found.is_some() {
        return Ok(found);
    }
    let artist = intern(conn, "djmdArtist", "Name", album_artist, rng, stamp)?;
    let id = rng.numeric_id(MAX_PLAYLIST_ID);
    let usn = next_usn(conn)?;
    conn.execute(
        "INSERT INTO djmdAlbum (ID, Name, AlbumArtistID, UUID, rb_data_status, rb_local_data_status,
             rb_local_deleted, rb_local_synced, usn, rb_local_usn, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, 0, 0, 0, 0, NULL, ?5, ?6, ?6)",
        params![id, name, artist, rng.uuid4(), usn, stamp],
    )?;
    set_counter(conn, usn)?;
    Ok(Some(id))
}

fn intern(
    conn: &Connection,
    table: &str,
    column: &str,
    name: &str,
    rng: &mut Rng,
    stamp: &str,
) -> Result<Option<String>> {
    if name.is_empty() {
        return Ok(None);
    }
    let found: Option<String> = conn
        .query_row(
            &format!("SELECT ID FROM {table} WHERE {column} = ?1 AND rb_local_deleted = 0"),
            params![name],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(id) = found {
        return Ok(Some(id));
    }
    let id = rng.numeric_id(MAX_PLAYLIST_ID);
    let usn = next_usn(conn)?;
    conn.execute(
        &format!(
            "INSERT INTO {table} (ID, {column}, UUID,
                rb_data_status, rb_local_data_status, rb_local_deleted, rb_local_synced,
                usn, rb_local_usn, created_at, updated_at)
             VALUES (?1, ?2, ?3, 0, 0, 0, 0, NULL, ?4, ?5, ?5)"
        ),
        params![id, name, rng.uuid4(), usn, stamp],
    )?;
    set_counter(conn, usn)?;
    Ok(Some(id))
}

/// Checks the confirmed playlist rows while the caller's transaction
/// keeps their contents stable. Unrelated root siblings need not match.
fn validate_heading_forest(conn: &Connection, roots: &[String], expected: &[String]) -> Result<()> {
    let expected_set: std::collections::HashSet<_> = expected.iter().cloned().collect();
    let mut actual = std::collections::HashSet::new();
    let mut root_set = std::collections::HashSet::new();
    for root in roots {
        if !root_set.insert(root) || conn.query_row(
            "SELECT 1 FROM djmdPlaylist WHERE ID = ?1 AND ParentID = ?2 AND rb_local_deleted = 0",
            params![root, ROOT], |_| Ok(()),
        ).optional()?.is_none() {
            return Err(DbError::Conflict("the confirmed playlists have changed".into()));
        }
        let mut frontier = vec![root.clone()];
        while let Some(id) = frontier.pop() {
            if !actual.insert(id.clone()) {
                return Err(DbError::Conflict("the confirmed playlists have changed".into()));
            }
            let attribute: i64 = conn.query_row(
                "SELECT Attribute FROM djmdPlaylist WHERE ID = ?1 AND rb_local_deleted = 0",
                params![id], |row| row.get(0),
            )?;
            if !matches!(attribute, 0 | 1 | 4) {
                return Err(DbError::WriteRefused("unsupported playlist type in confirmed deletion".into()));
            }
            let mut stmt = conn.prepare("SELECT ID FROM djmdPlaylist WHERE ParentID = ?1 AND rb_local_deleted = 0")?;
            frontier.extend(stmt.query_map(params![id], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?);
        }
    }
    if expected_set.len() != expected.len() || actual != expected_set {
        return Err(DbError::Conflict("the confirmed playlists have changed".into()));
    }
    Ok(())
}

/// Soft-deletes a playlist or folder, everything inside it, and every
/// membership that pointed at it, inside the caller's transaction. The
/// caller sets the USN counter to [`Changed::usn`] before committing.
fn tombstone_subtree(tx: &Connection, id: &str, stamp: &str) -> Result<(Changed, PlaylistDeletion)> {
    let exists = tx.query_row(
        "SELECT 1 FROM djmdPlaylist WHERE ID = ?1 AND rb_local_deleted = 0",
        params![id],
        |_| Ok(()),
    ).optional()?.is_some();
    if !exists {
        return Err(DbError::WriteRefused(format!("no playlist or folder {id}")));
    }

    // Collect the subtree first: deleting as we walk would hide children
    // from the walk.
    let mut doomed = vec![id.to_owned()];
    let mut frontier = vec![id.to_owned()];
    while let Some(parent) = frontier.pop() {
        let mut stmt = tx.prepare(
            "SELECT ID FROM djmdPlaylist WHERE ParentID = ?1 AND rb_local_deleted = 0",
        )?;
        let children: Vec<String> = stmt
            .query_map(params![parent], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?;
        for child in children {
            doomed.push(child.clone());
            frontier.push(child);
        }
    }

    let mut membership_ids = Vec::new();
    for node in &doomed {
        let mut stmt = tx.prepare(
            "SELECT ID FROM djmdSongPlaylist
             WHERE PlaylistID = ?1 AND rb_local_deleted = 0",
        )?;
        membership_ids.extend(
            stmt.query_map(params![node], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?,
        );
    }

    let mut rows = 0;
    let mut usn = 0;
    for node in &doomed {
        usn = next_usn(tx)?;
        rows += tx.execute(
            "UPDATE djmdSongPlaylist SET rb_local_deleted = 1, rb_local_usn = ?1,
                updated_at = ?2 WHERE PlaylistID = ?3 AND rb_local_deleted = 0",
            params![usn, stamp, node],
        )?;
        usn = next_usn(tx)?;
        rows += tx.execute(
            "UPDATE djmdPlaylist SET rb_local_deleted = 1, rb_local_usn = ?1,
                updated_at = ?2 WHERE ID = ?3 AND rb_local_deleted = 0",
            params![usn, stamp, node],
        )?;
    }
    Ok((Changed { rows, usn }, PlaylistDeletion {
        playlist_ids: doomed,
        membership_ids,
        heading_roots: Vec::new(),
    }))
}

/// `staying` with `entering` put back in its place in `recorded`: right after
/// the nearest sibling before it there that is still in `staying`, or else
/// right before the nearest one after it, or else at the end. Siblings not in
/// `recorded` keep their order around it.
fn place_among(
    mut staying: Vec<String>,
    entering: &str,
    recorded: &[(String, Option<i64>)],
) -> Vec<String> {
    let place = recorded.iter().position(|(id, _)| id == entering);
    let index = place.and_then(|place| {
        let after_earlier = recorded[..place].iter().rev()
            .find_map(|(id, _)| staying.iter().position(|s| s == id))
            .map(|i| i + 1);
        after_earlier.or_else(|| {
            recorded[place + 1..].iter()
                .find_map(|(id, _)| staying.iter().position(|s| s == id))
        })
    });
    let index = index.unwrap_or(staying.len());
    staying.insert(index, entering.to_owned());
    staying
}

/// Why Undo of `edit` must not tombstone its row, if it must not: the row
/// is gone or no longer as it was made, or something has been put in it
/// since. `None` when Undo may run.
fn creation_conflict(conn: &Connection, edit: &PlaylistCreation) -> Result<Option<String>> {
    let row: Option<(String, String, Option<String>, Option<String>)> = conn.query_row(
        "SELECT ParentID, COALESCE(Name, ''), SmartList, ImagePath
         FROM djmdPlaylist WHERE ID = ?1 AND rb_local_deleted = 0",
        params![edit.id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    ).optional()?;
    let Some((parent, name, smart_list, image)) = row else {
        return Ok(Some("the playlist is no longer there".to_owned()));
    };
    let children: i64 = conn.query_row(
        "SELECT COUNT(*) FROM djmdPlaylist WHERE ParentID = ?1 AND rb_local_deleted = 0",
        params![edit.id],
        |r| r.get(0),
    )?;
    let reason = if children > 0 {
        Some("playlists have been added to the folder since")
    } else if !live_members(conn, &edit.id)?.is_empty() {
        Some("tracks have been added to the playlist since")
    } else if parent != edit.parent {
        Some("the playlist has been moved since")
    } else if name != edit.name {
        Some("the playlist has been renamed since")
    } else if smart_list != edit.smart_list {
        Some("the playlist's rule has changed since")
    } else if image.is_some_and(|path| !path.is_empty()) {
        Some("the playlist's artwork has changed since")
    } else {
        None
    };
    Ok(reason.map(str::to_owned))
}

/// Why Redo of `edit` must not bring its row back, if it must not.
fn recreation_conflict(conn: &Connection, edit: &PlaylistCreation) -> Result<Option<String>> {
    let row: Option<(String, i64, i64)> = conn.query_row(
        "SELECT ParentID, Attribute, rb_local_deleted FROM djmdPlaylist WHERE ID = ?1",
        params![edit.id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    ).optional()?;
    let reason = match row {
        None => Some("the playlist is no longer there"),
        Some((_, _, 0)) => Some("the playlist is already there"),
        Some((parent, attribute, _)) if parent != edit.parent || attribute != edit.attribute => {
            Some("the playlist has changed since")
        }
        Some(_) if edit.parent != ROOT && !node_exists(conn, &edit.parent)? => {
            Some("the folder it was made in is no longer there")
        }
        Some(_) => None,
    };
    Ok(reason.map(str::to_owned))
}

/// `parent`'s live children as `(ID, Seq)`, in tree order.
fn children_with_seq(conn: &Connection, parent: &str) -> Result<Vec<(String, Option<i64>)>> {
    let mut stmt = conn.prepare(
        "SELECT ID, Seq FROM djmdPlaylist
         WHERE ParentID = ?1 AND rb_local_deleted = 0 ORDER BY Seq, ID",
    )?;
    let found = stmt.query_map(params![parent], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(found)
}

/// A playlist's live membership rows, in `TrackNo` order.
fn live_members(conn: &Connection, playlist: &str) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT ID FROM djmdSongPlaylist
         WHERE PlaylistID = ?1 AND rb_local_deleted = 0 ORDER BY TrackNo, ID",
    )?;
    let found = stmt.query_map(params![playlist], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(found)
}

/// [`live_members`] with each row's `TrackNo`.
fn numbered_members(conn: &Connection, playlist: &str) -> Result<Vec<(String, i64)>> {
    let mut stmt = conn.prepare(
        "SELECT ID, TrackNo FROM djmdSongPlaylist
         WHERE PlaylistID = ?1 AND rb_local_deleted = 0 ORDER BY TrackNo, ID",
    )?;
    let found = stmt.query_map(params![playlist], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(found)
}

/// The live rows of the Tag List or of one history session, with their
/// `TrackNo`, in order (#508).
fn numbered_rows(conn: &Connection, list: &RemovalList) -> Result<Vec<(String, i64)>> {
    let found = match list {
        RemovalList::TagList => conn
            .prepare("SELECT ID, TrackNo FROM djmdSongTagList WHERE rb_local_deleted = 0 ORDER BY TrackNo, ID")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?,
        RemovalList::History(history) => conn
            .prepare(
                "SELECT ID, TrackNo FROM djmdSongHistory
                 WHERE HistoryID = ?1 AND rb_local_deleted = 0 ORDER BY TrackNo, ID",
            )?
            .query_map(params![history], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?,
    };
    Ok(found)
}

/// Why Undo (`deleted` false) or Redo (`deleted` true) of `edit` cannot run
/// now, or `None` (#506): the list must hold exactly the rows, at exactly
/// the numbers, the history left in it — what the removal left for Undo,
/// what it started from for Redo. A track tagged, played, taken off or
/// moved there since would otherwise be lost from the order or numbered
/// twice; a history deleted since is not brought back with its plays.
fn list_removal_conflict(conn: &Connection, edit: &ListRemoval, deleted: bool) -> Result<Option<String>> {
    if let RemovalList::History(history) = &edit.list {
        let live: i64 = conn.query_row(
            "SELECT COUNT(*) FROM djmdHistory WHERE ID = ?1 AND rb_local_deleted = 0",
            params![history],
            |r| r.get(0),
        )?;
        if live == 0 {
            return Ok(Some("the history has been deleted since".to_owned()));
        }
    }
    let expected = if deleted { &edit.before } else { &edit.after };
    if numbered_rows(conn, &edit.list)? != *expected {
        return Ok(Some(edit.changed_since().to_owned()));
    }
    Ok(None)
}

/// Whether the live subtree under `deletion`'s root is exactly the lists and
/// memberships it names: nothing added inside it, nothing taken away.
fn live_subtree_is(conn: &Connection, deletion: &PlaylistDeletion) -> Result<bool> {
    let Some(root) = deletion.playlist_ids.first() else {
        return Ok(false);
    };
    if !node_exists(conn, root)? {
        return Ok(false);
    }
    let mut lists = vec![root.clone()];
    let mut frontier = vec![root.clone()];
    let mut members = Vec::new();
    while let Some(node) = frontier.pop() {
        let mut stmt = conn.prepare(
            "SELECT ID FROM djmdPlaylist WHERE ParentID = ?1 AND rb_local_deleted = 0",
        )?;
        let children: Vec<String> = stmt.query_map(params![node], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        lists.extend(children.iter().cloned());
        frontier.extend(children);
        members.extend(live_members(conn, &node)?);
    }
    let same = |found: &mut Vec<String>, known: &[String]| {
        let mut known = known.to_vec();
        found.sort_unstable();
        known.sort_unstable();
        *found == known
    };
    Ok(same(&mut lists, &deletion.playlist_ids) && same(&mut members, &deletion.membership_ids))
}

/// Sort Items is a folder's, or the top of the tree's: a playlist has no
/// children to put in order.
fn refuse_unless_folder(conn: &Connection, id: &str) -> Result<()> {
    if id == ROOT {
        return Ok(());
    }
    let attribute: Option<i64> = conn
        .query_row(
            "SELECT Attribute FROM djmdPlaylist WHERE ID = ?1 AND rb_local_deleted = 0",
            params![id],
            |r| r.get(0),
        )
        .optional()?;
    match attribute {
        Some(ATTRIBUTE_FOLDER) => Ok(()),
        Some(_) => Err(DbError::WriteRefused(format!("{id} is not a folder"))),
        None => Err(DbError::WriteRefused(format!("no playlist or folder {id}"))),
    }
}

/// Gives `parent`'s children `order`, `Seq` counted from 0 as
/// [`Writer::move_to`] counts it, each row with a fresh USN.
fn write_child_order(conn: &Connection, parent: &str, order: &[String], stamp: &str) -> Result<Changed> {
    let mut rows = 0;
    let mut usn = 0;
    for (seq, node) in order.iter().enumerate() {
        usn = next_usn(conn)?;
        let seq = i64::try_from(seq).unwrap_or(i64::MAX);
        rows += conn.execute(
            "UPDATE djmdPlaylist SET Seq = ?1, rb_local_usn = ?2, updated_at = ?3
             WHERE ID = ?4 AND ParentID = ?5 AND rb_local_deleted = 0",
            params![seq, usn, stamp, node, parent],
        )?;
    }
    set_counter(conn, usn)?;
    Ok(Changed { rows, usn })
}

/// The run of siblings a live My Tag is ordered in: [`ROOT`] for a
/// category, otherwise its category's id. An unknown or deleted id is
/// refused.
fn my_tag_run_of(conn: &Connection, id: &str) -> Result<String> {
    let row: Option<(i64, String)> = conn.query_row(
        "SELECT COALESCE(Attribute, 0), COALESCE(ParentID, '') FROM djmdMyTag
         WHERE ID = ?1 AND rb_local_deleted = 0",
        params![id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    ).optional()?;
    match row {
        None => Err(DbError::WriteRefused(format!("no My Tag {id}"))),
        Some((1, parent)) if parent == ROOT => Ok(ROOT.to_owned()),
        Some((0, parent)) => Ok(parent),
        Some(_) => Err(DbError::WriteRefused(format!("My Tag {id} is neither a category nor a tag in one"))),
    }
}

/// Every live sibling in one My Tag run, with its `Seq` as stored, in the
/// order rekordbox reads them. A NULL `Attribute` counts as a tag, as in
/// [`my_tag_run_of`].
fn my_tag_run(conn: &Connection, parent: &str) -> Result<Vec<(String, Option<i64>)>> {
    let attribute = i64::from(parent == ROOT);
    let mut statement = conn.prepare(
        "SELECT ID, Seq FROM djmdMyTag
         WHERE ParentID = ?1 AND COALESCE(Attribute, 0) = ?2 AND rb_local_deleted = 0
         ORDER BY Seq, ID",
    )?;
    let run = statement
        .query_map(params![parent, attribute], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(run)
}

/// Writes `target`'s `Seq` over the rows of `current` (the same ids) whose
/// number differs, each with the next update number, as rekordbox's
/// `SongListRepositoryBase::Move` stamps a renumbered row.
fn write_my_tag_seqs(
    conn: &Connection,
    current: &[(String, Option<i64>)],
    target: &[(String, Option<i64>)],
    stamp: &str,
) -> Result<Changed> {
    let mut rows = 0;
    let mut usn = 0;
    let mut next = None;
    for (id, seq) in target {
        if current.iter().any(|(was, old)| was == id && old == seq) {
            continue;
        }
        let this = match next {
            Some(n) => n,
            None => next_usn(conn)?,
        };
        rows += conn.execute(
            "UPDATE djmdMyTag SET Seq = ?1, rb_local_usn = ?2, updated_at = ?3
             WHERE ID = ?4 AND rb_local_deleted = 0",
            params![seq, this, stamp, id],
        )?;
        usn = this;
        next = Some(this.checked_add(1).ok_or_else(|| DbError::WriteRefused("local update counter overflow".into()))?);
    }
    if rows > 0 {
        set_counter(conn, usn)?;
    }
    Ok(Changed { rows, usn })
}

/// Writes `target`'s parents and `Seq` over the rows of `current` (the same
/// ids, in runs keyed by parent) whose parent or number differs, each with
/// the next update number.
fn write_my_tag_move(
    conn: &Connection,
    current: &MyTagRuns,
    target: &MyTagRuns,
    stamp: &str,
) -> Result<Changed> {
    let mut rows = 0;
    let mut usn = 0;
    let mut next = None;
    for (parent, run) in target {
        for (id, seq) in run {
            let unchanged = current.iter().any(|(was_parent, was_run)| {
                was_parent == parent && was_run.iter().any(|(was, old)| was == id && old == seq)
            });
            if unchanged {
                continue;
            }
            let this = match next {
                Some(n) => n,
                None => next_usn(conn)?,
            };
            rows += conn.execute(
                "UPDATE djmdMyTag SET ParentID = ?1, Seq = ?2, rb_local_usn = ?3, updated_at = ?4
                 WHERE ID = ?5 AND rb_local_deleted = 0",
                params![parent, seq, this, stamp, id],
            )?;
            usn = this;
            next = Some(this.checked_add(1).ok_or_else(|| DbError::WriteRefused("local update counter overflow".into()))?);
        }
    }
    if rows > 0 {
        set_counter(conn, usn)?;
    }
    Ok(Changed { rows, usn })
}

/// Whether a playlist or folder exists and is not deleted.
fn node_exists(conn: &Connection, id: &str) -> Result<bool> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM djmdPlaylist WHERE ID = ?1 AND rb_local_deleted = 0",
        params![id],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

/// An intelligent playlist has no membership rows to add to, remove from or
/// reorder: its tracks are its rule. Writing `djmdSongPlaylist` rows under
/// one would leave rows rekordbox never reads.
fn refuse_if_smart(conn: &Connection, playlist: &str) -> Result<()> {
    let attribute: Option<i64> = conn
        .query_row(
            "SELECT Attribute FROM djmdPlaylist WHERE ID = ?1 AND rb_local_deleted = 0",
            params![playlist],
            |r| r.get(0),
        )
        .optional()?;
    if attribute == Some(ATTRIBUTE_SMART) {
        return Err(DbError::WriteRefused(
            "an intelligent playlist's tracks are its rule; they cannot be edited by hand".into(),
        ));
    }
    Ok(())
}

/// Whether `candidate` sits somewhere under `ancestor`.
fn is_descendant(conn: &Connection, candidate: &str, ancestor: &str) -> Result<bool> {
    let mut at = candidate.to_owned();
    // The tree is shallow, but a corrupt parent chain could loop; the bound
    // makes that terminate instead of hanging.
    for _ in 0..256 {
        if at == ROOT {
            return Ok(false);
        }
        let parent: Option<String> = conn
            .query_row("SELECT ParentID FROM djmdPlaylist WHERE ID = ?1", params![at], |r| r.get(0))
            .optional()?;
        match parent {
            Some(p) if p == ancestor => return Ok(true),
            Some(p) => at = p,
            None => return Ok(false),
        }
    }
    Err(DbError::WriteRefused("cyclic or excessively deep playlist tree".into()))
}

/// The next local USN.
///
/// `max(the registry counter, the largest USN in use) + 1`. Taking the larger
/// of the two matters: the counter has been observed lagging the table maximum,
/// and reusing a USN makes rekordbox's sync skip the row.
/// The path with `.` and `..` components resolved lexically — no symlink is
/// followed, so what the person chose is what is stored.
fn normalized(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// The `djmdKey` row for a key a file's tag names, made when the library has
/// none of that name; `None` for no key.
///
/// rekordbox does make one for a tag's key: on the reference library a `2A`
/// row was created 4 ms before the imported track that points at it [OBS].
/// Its `Seq` rule is unknown, so the row is made the way
/// [`Writer::ensure_detected_key`] makes one for an analysed key, without a
/// `Seq`. An existing name resolves as an analysis does, by [`key_id_for`].
/// The name is matched as the tag wrote it [UNKNOWN: whether rekordbox
/// normalises it, say trims spaces, when it looks the row up].
fn tag_key_id(conn: &Connection, name: &str, rng: &mut Rng, stamp: &str) -> Result<Option<String>> {
    if name.is_empty() {
        return Ok(None);
    }
    let existing: Option<String> = conn
        .query_row(
            "SELECT k.ID FROM djmdKey k
             LEFT JOIN djmdContent c ON c.KeyID = k.ID AND c.rb_local_deleted = 0
             WHERE k.ScaleName = ?1 AND k.rb_local_deleted = 0
             GROUP BY k.ID ORDER BY COUNT(c.ID) DESC, k.ID LIMIT 1",
            params![name],
            |r| r.get(0),
        )
        .optional()?;
    match existing {
        Some(id) => Ok(Some(id)),
        None => intern(conn, "djmdKey", "ScaleName", name, rng, stamp),
    }
}

/// The `djmdKey` row for a key name: where two rows share a name, the one
/// rekordbox's own analyses point at, which is the one on the most tracks.
fn key_id_for(conn: &Connection, name: &str) -> Result<String> {
    conn.query_row(
        "SELECT k.ID FROM djmdKey k
         LEFT JOIN djmdContent c ON c.KeyID = k.ID AND c.rb_local_deleted = 0
         WHERE k.ScaleName = ?1 AND k.rb_local_deleted = 0
         GROUP BY k.ID ORDER BY COUNT(c.ID) DESC, k.ID LIMIT 1",
        params![name],
        |r| r.get(0),
    )
    .map_err(|_| DbError::WriteRefused(format!("no djmdKey row is named {name:?}")))
}

/// Writes an image where the library keeps one: the file as given, and
/// beside it the two sizes rekordbox keeps and a stick takes, `artwork_m.jpg`
/// at 240×240 and `artwork_s.jpg` at 80×80 [OBS: every folder under
/// `share/PIONEER/Artwork` holds the three]. A picture that is not square
/// is cut to its middle square first [ASSUME: which of a crop and a stretch
/// rekordbox does has not been measured]. An image that does not decode
/// still lands as given, with no small sizes: the track has its picture,
/// the stick gets the big one to scale.
fn write_artwork_sizes(target: &Path, bytes: &[u8]) -> Result<()> {
    write_artwork_original(target, bytes)?;
    if let Ok(decoded) = image::load_from_memory(bytes) {
        write_artwork_thumbnails(target, &encode_artwork_thumbnails(&decoded))?;
    }
    Ok(())
}

const ARTWORK_SIZES: [(&str, u32); 2] = [("artwork_m.jpg", 240), ("artwork_s.jpg", 80)];
type ArtworkThumbnails = [Option<Vec<u8>>; ARTWORK_SIZES.len()];

fn write_artwork_original(target: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(dir) = target.parent() {
        rbl_core::durable::create_dir_all(dir)?;
    }
    rbl_core::durable::write(target, bytes)?;
    Ok(())
}

fn encode_artwork_thumbnails(decoded: &image::DynamicImage) -> ArtworkThumbnails {
    let (width, height) = (decoded.width(), decoded.height());
    let side = width.min(height);
    let crop;
    let source = if width == height {
        decoded
    } else {
        crop = decoded.crop_imm((width - side) / 2, (height - side) / 2, side, side);
        &crop
    };
    // Limit overlap to bound the extra scratch space used by the second resize.
    if (512..=2048).contains(&side)
        && std::thread::available_parallelism().is_ok_and(|cores| cores.get() > 1)
    {
        let [(_, medium), (_, small)] = ARTWORK_SIZES;
        return std::thread::scope(|scope| {
            let worker = std::thread::Builder::new()
                .spawn_scoped(scope, || encode_artwork_thumbnail(source, small));
            let medium = encode_artwork_thumbnail(source, medium);
            let small = match worker {
                Ok(worker) => worker.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
                Err(_) => encode_artwork_thumbnail(source, small),
            };
            [medium, small]
        });
    }
    ARTWORK_SIZES.map(|(_, size)| encode_artwork_thumbnail(source, size))
}

fn encode_artwork_thumbnail(square: &image::DynamicImage, size: u32) -> Option<Vec<u8>> {
    let small = square
        .resize_exact(size, size, image::imageops::FilterType::Lanczos3)
        .into_rgb8();
    let mut out = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90);
    encoder.encode_image(&small).ok().map(|()| out)
}

fn write_artwork_thumbnails(target: &Path, thumbnails: &ArtworkThumbnails) -> Result<()> {
    for ((name, _), bytes) in ARTWORK_SIZES.iter().zip(thumbnails) {
        if let Some(bytes) = bytes {
            rbl_core::durable::write(&target.with_file_name(name), bytes)?;
        }
    }
    Ok(())
}

fn cue_rows_where(conn: &Connection, filter: &str, value: &str) -> Result<Vec<CueRow>> {
    let mut stmt = conn.prepare(&format!("SELECT ID, {} FROM djmdCue WHERE {filter} ORDER BY ID", CUE_STATE.join(", ")))?;
    let rows = stmt.query_map([value], |r| {
        let values = (1..=CUE_STATE.len()).map(|i| r.get::<_, Value>(i)).collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(CueRow { id: r.get(0)?, values })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// See [`Writer::cue_revision_conflict`].
fn cue_conflict(conn: &Connection, revision: &CueRevision, undo: bool) -> Result<Option<String>> {
    for (before, after) in &revision.steps {
        let expected = if undo { after } else { before };
        let current = cue_rows_where(conn, "ID = ?1", &expected.id)?;
        if current.first() != Some(expected) {
            return Ok(Some("the track's cues have changed since".to_owned()));
        }
    }
    // A slot the revision would fill, held now by a cue it does not name:
    // a hot cue set on that pad since, or another loop made the Active Loop.
    let named: Vec<&str> = revision.steps.iter().map(|(row, _)| row.id.as_str()).collect();
    let live = cue_rows_where(conn, "ContentID = ?1 AND rb_local_deleted = 0", &revision.content)?;
    for (before, after) in &revision.steps {
        let target = if undo { before } else { after };
        let hot_kind = target.hot_kind();
        let Some(kind) = hot_kind.map(i64::from).or_else(|| target.kind().filter(|kind| *kind > 0 && target.live())) else { continue };
        let taken = live.iter().any(|row| !named.contains(&row.id.as_str()) && match hot_kind {
            Some(hot) => row.hot_kind() == Some(hot),
            None => row.kind() == Some(kind),
        });
        if taken {
            return Ok(Some(match HOT_CUE_SLOTS.iter().position(|slot| *slot == kind) {
                Some(slot) => format!("Hot Cue {} has been set since", char::from(b'A' + u8::try_from(slot).unwrap_or(0))),
                None => "another loop has become the Active Loop since".to_owned(),
            }));
        }
    }
    Ok(None)
}

/// A live track's stored link ([`LINK_COLUMNS`]), or `None` when it is not
/// in the collection.
fn link_of(conn: &Connection, content: &str) -> Result<Option<[Value; 3]>> {
    conn.query_row(
        "SELECT FolderPath, FileNameL, rb_file_id FROM djmdContent WHERE ID = ?1 AND rb_local_deleted = 0",
        params![content],
        |r| Ok([r.get(0)?, r.get(1)?, r.get(2)?]),
    )
    .optional()
    .map_err(Into::into)
}

/// Writes a track's link as rekordbox's `modifyContentFilePath` does
/// (7.2.19 arm64, `rb_data_status = case when usn != 0 then 257 else 0 end`,
/// #454): a track the cloud has synced (`usn` set) is marked changed (257),
/// one never synced stays 0. Undo and Redo write the link the same way, since
/// each changes the row after its last sync too. `ContentLink` bit `0x80`,
/// cloud share state and `FileNameL` policy are decided elsewhere.
fn write_link(conn: &Connection, content: &str, link: &[Value; 3], usn: i64, stamp: &str) -> Result<usize> {
    conn.execute(
        "UPDATE djmdContent SET FolderPath = ?1, FileNameL = ?2, rb_file_id = ?3,
         rb_data_status = CASE WHEN COALESCE(usn, 0) != 0 THEN 257 ELSE 0 END,
         rb_local_usn = ?4, updated_at = ?5
         WHERE ID = ?6 AND rb_local_deleted = 0",
        params![link[0], link[1], link[2], usn, stamp, content],
    )
    .map_err(Into::into)
}

/// [`Writer::relocation_conflict`] on `conn`, so the transaction that
/// writes can check again what it reads.
fn relocation_conflict_in(conn: &Connection, edit: &TrackRelocation, undo: bool) -> Result<Option<String>> {
    let several = edit.links.len() > 1;
    for link in &edit.links {
        let (expected, target) = if undo { (&link.after, &link.before) } else { (&link.before, &link.after) };
        let held: Option<bool> = conn
            .query_row(
                &format!(
                    "SELECT ({} IS ?2) AND ({} IS ?3) AND ({} IS ?4) FROM djmdContent WHERE ID = ?1 AND rb_local_deleted = 0",
                    LINK_COLUMNS[0], LINK_COLUMNS[1], LINK_COLUMNS[2],
                ),
                params![link.content, expected[0], expected[1], expected[2]],
                |r| r.get(0),
            )
            .optional()?;
        match held {
            None if several => return Ok(Some("one of the tracks is no longer in the collection".to_owned())),
            None => return Ok(Some("the track is no longer in the collection".to_owned())),
            Some(false) if several => return Ok(Some("one of the tracks has been pointed at another file since".to_owned())),
            Some(false) => return Ok(Some("the track has been pointed at another file since".to_owned())),
            Some(true) => {}
        }
        let empty = match &target[0] {
            Value::Null => true,
            Value::Text(path) => path.is_empty(),
            _ => false,
        };
        if empty {
            continue;
        }
        let mut stmt = conn.prepare_cached(
            "SELECT ID FROM djmdContent WHERE FolderPath IS ?1 AND rb_local_deleted = 0",
        )?;
        let holders = stmt.query_map(params![target[0]], |r| r.get::<_, String>(0))?;
        for holder in holders {
            let holder = holder?;
            if !edit.links.iter().any(|other| other.content == holder) {
                return Ok(Some("another track in the collection uses that file".to_owned()));
            }
        }
    }
    Ok(None)
}

pub(crate) fn next_usn(conn: &Connection) -> Result<i64> {
    let counter: i64 = conn
        .query_row(
            "SELECT COALESCE(int_1, 0) FROM agentRegistry WHERE registry_id = 'localUpdateCount'",
            [],
            |r| r.get(0),
        )
        ?;
    let mut highest = counter;
    for table in USN_TABLES {
        let exists: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [table],
            |r| r.get(0),
        )?;
        if exists == 0 {
            continue;
        }
        let max: i64 = conn
            .query_row(&format!("SELECT COALESCE(MAX(rb_local_usn), 0) FROM {table}"), [], |r| {
                r.get(0)
            })
            ?;
        highest = highest.max(max);
    }
    highest.checked_add(1).ok_or_else(|| DbError::WriteRefused("local update counter overflow".into()))
}

/// Writes the registry counter in the same transaction as its rows.
/// Both commit or both roll back, including after a crash.
pub(crate) fn set_counter(conn: &Connection, usn: i64) -> Result<()> {
    let rows = conn.execute(
        "UPDATE agentRegistry SET int_1 = ?1, updated_at = ?2 WHERE registry_id = 'localUpdateCount'",
        params![usn, time::now()],
    )?;
    if rows != 1 { return Err(DbError::WriteRefused("missing or duplicate local update counter".into())); }
    Ok(())
}

/// Renumbers a playlist's `TrackNo` to 1..N in its current order.
fn renumber(conn: &Connection, playlist: &str, stamp: &str) -> Result<i64> {
    let start = next_usn(conn)?;
    let mut next = start;
    renumber_from(conn, playlist, stamp, &mut next)?;
    Ok(if next > start { next - 1 } else { start })
}

/// [`renumber`] with the USNs handed out from `next`, which is left one past
/// the last used. A caller renumbering several playlists reads the counter
/// once and passes it through, instead of finding it again for every row.
fn renumber_from(conn: &Connection, playlist: &str, stamp: &str, next: &mut i64) -> Result<()> {
    let mut stmt = conn.prepare(
        "SELECT ID, TrackNo FROM djmdSongPlaylist WHERE PlaylistID = ?1 AND rb_local_deleted = 0
         ORDER BY TrackNo",
    )?;
    let rows: Vec<(String, i64)> = stmt
        .query_map(params![playlist], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    drop(stmt);

    for (index, (id, current)) in rows.iter().enumerate() {
        let wanted = i64::try_from(index + 1).unwrap_or(i64::MAX);
        // Only touch rows whose number actually moves: an untouched row should
        // not get a new USN and look changed to the sync.
        if *current == wanted {
            continue;
        }
        conn.execute(
            "UPDATE djmdSongPlaylist SET TrackNo = ?1, rb_local_usn = ?2, updated_at = ?3
             WHERE ID = ?4",
            params![wanted, *next, stamp, id],
        )?;
        *next = next.checked_add(1).ok_or_else(|| DbError::WriteRefused("local update counter overflow".into()))?;
    }
    Ok(())
}

/// `master.db` plus `-wal` gives `master.db-wal`, which is how SQLite names
/// them — an extension, not a suffix on the stem.
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// Whether a track is in the library.
fn content_exists(conn: &Connection, id: &str) -> Result<bool> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM djmdContent WHERE ID = ?1 AND rb_local_deleted = 0",
        params![id],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

/// A history folder or session by name under a parent, made when missing
/// with `id`, appended by `Seq`.
#[allow(clippy::too_many_arguments, reason = "one row's columns, given rather than guessed")]
fn history_node(
    conn: &Connection,
    name: &str,
    parent: &str,
    attribute: i64,
    id: &str,
    uuid: &str,
    created: &str,
    stamp: &str,
) -> Result<String> {
    if let Some(found) = find_history_node(conn, name, parent, attribute, false)? {
        return Ok(found);
    }
    insert_history_node(conn, name, parent, attribute, id, uuid, created, stamp)
}

fn usb_history_conflict() -> DbError {
    DbError::Conflict("This USB history changed since its last import; it was left unchanged.".into())
}

fn find_usb_history_receipt(
    conn: &Connection,
    source_uuid: &str,
    alternate_uuid: &str,
) -> Result<Option<(String, bool)>> {
    let alternate: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM djmdHistory WHERE UUID=?1 AND UUID<>?2)",
        [alternate_uuid, source_uuid], |row| row.get(0),
    )?;
    if alternate {
        return Err(usb_history_conflict());
    }
    let mut histories = conn.prepare("SELECT ID, Attribute, rb_local_deleted FROM djmdHistory WHERE UUID=?1")?;
    let mut rows = histories.query([source_uuid])?;
    let Some(row) = rows.next()? else { return Ok(None); };
    let id = row.get(0)?;
    let kind: i64 = row.get(1)?;
    let deleted: i64 = row.get(2)?;
    if kind != 0 || rows.next()?.is_some() {
        return Err(usb_history_conflict());
    }
    Ok(Some((id, deleted != 0)))
}

fn insert_usb_history_play(
    conn: &Connection,
    session: &str,
    content: &str,
    position: i64,
    ids: (&str, &str),
    usn: i64,
    stamp: &str,
) -> Result<()> {
    conn.execute(
        "INSERT INTO djmdSongHistory
            (ID, HistoryID, ContentID, TrackNo, UUID, rb_data_status, rb_local_data_status,
             rb_local_deleted, rb_local_synced, rb_local_usn, created_at, updated_at)
         VALUES (?1,?2,?3,?4,?5,0,0,0,0,?6,?7,?7)",
        params![ids.0, session, content, position, ids.1, usn, stamp],
    )?;
    Ok(())
}

fn find_history_node(
    conn: &Connection,
    name: &str,
    parent: &str,
    attribute: i64,
    include_deleted: bool,
) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT ID FROM djmdHistory
         WHERE Name = ?1 AND ParentID = ?2 AND Attribute = ?3 AND (rb_local_deleted = 0 OR ?4)
         ORDER BY Seq LIMIT 1",
        params![name, parent, attribute, include_deleted],
        |r| r.get(0),
    ).optional()
}

#[allow(clippy::too_many_arguments, reason = "the fields of one desktop history node")]
fn insert_history_node(
    conn: &Connection,
    name: &str,
    parent: &str,
    attribute: i64,
    id: &str,
    uuid: &str,
    created: &str,
    stamp: &str,
) -> Result<String> {
    let seq: i64 = conn.query_row(
        "SELECT COALESCE(MAX(Seq), 0) + 1 FROM djmdHistory WHERE ParentID = ?1 AND rb_local_deleted = 0",
        params![parent],
        |r| r.get(0),
    )?;
    let usn = next_usn(conn)?;
    conn.execute(
        "INSERT INTO djmdHistory
            (ID, Seq, Name, Attribute, ParentID, DateCreated, UUID,
             rb_data_status, rb_local_data_status, rb_local_deleted, rb_local_synced,
             usn, rb_local_usn, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, 0, 0, 0, NULL, ?8, ?9, ?9)",
        params![id, seq, name, attribute, parent, created, uuid, usn, stamp],
    )?;
    Ok(id.to_owned())
}

/// Today's month folder in the history tree — named by the month's number,
/// inside a year folder named by the year — made when missing. `created` is
/// the local `YYYY-MM-DD HH:MM:SS` the new rows are dated with, and the
/// day the folders are for.
fn month_folder(conn: &Connection, ids: [&str; 2], uuids: [&str; 2], created: &str, stamp: &str) -> Result<String> {
    let year = created.get(..4).unwrap_or("1970");
    let month = created.get(5..7).and_then(|m| m.parse::<u32>().ok()).unwrap_or(1).to_string();
    let year_id = history_node(conn, year, ROOT, 1, ids[0], uuids[0], created, stamp)?;
    history_node(conn, &month, &year_id, 1, ids[1], uuids[1], created, stamp)
}

/// A play on the end of a session, and one more DJ play for the track.
/// `ids` are the new `djmdSongHistory` row's `ID` and `UUID`.
fn append_play(conn: &Connection, session: &str, content: &str, ids: &[String; 2], stamp: &str) -> Result<Changed> {
    let track_no: i64 = conn.query_row(
        "SELECT COALESCE(MAX(TrackNo), 0) + 1 FROM djmdSongHistory
         WHERE HistoryID = ?1 AND rb_local_deleted = 0",
        params![session],
        |r| r.get(0),
    )?;
    let usn = next_usn(conn)?;
    conn.execute(
        "INSERT INTO djmdSongHistory
            (ID, HistoryID, ContentID, TrackNo, UUID,
             rb_data_status, rb_local_data_status, rb_local_deleted, rb_local_synced,
             usn, rb_local_usn, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 0, 0, 0, 0, NULL, ?6, ?7, ?7)",
        params![ids[0], session, content, track_no, ids[1], usn, stamp],
    )?;
    let usn = next_usn(conn)?;
    let rows = conn.execute(
        "UPDATE djmdContent SET DJPlayCount = COALESCE(DJPlayCount, 0) + 1,
            rb_local_usn = ?1, updated_at = ?2
         WHERE ID = ?3 AND rb_local_deleted = 0",
        params![usn, stamp, content],
    )?;
    set_counter(conn, usn)?;
    Ok(Changed { rows, usn })
}

/// The number rekordbox puts after a history name already in use
/// (`getSubNumber`): 0 when no name starts with `base`, 1 when only the bare
/// name does, and one past the highest `(n)` otherwise.
fn name_suffix(base: &str, names: &[String]) -> u32 {
    let mut next = 0;
    for rest in names.iter().filter_map(|name| name.strip_prefix(base)) {
        // What follows the `(`, when anything does; the number is its
        // leading digits, 0 when there are none, as `String::getIntValue`
        // reads it.
        match rest.find('(').and_then(|open| rest.get(open + 1..)).filter(|after| !after.is_empty()) {
            Some(after) => {
                let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
                let n = digits.parse::<u32>().unwrap_or(0);
                if next <= n {
                    next = n.saturating_add(1);
                }
            }
            None if next == 0 => next = 1,
            None => {}
        }
    }
    next
}

/// `renumber`, for a history session.
fn renumber_history(conn: &Connection, history: &str, stamp: &str) -> Result<i64> {
    let mut stmt = conn.prepare(
        "SELECT ID, TrackNo FROM djmdSongHistory WHERE HistoryID = ?1 AND rb_local_deleted = 0
         ORDER BY TrackNo",
    )?;
    let rows: Vec<(String, i64)> = stmt
        .query_map(params![history], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    drop(stmt);
    let mut usn = next_usn(conn)?;
    for (index, (id, current)) in rows.iter().enumerate() {
        let wanted = i64::try_from(index + 1).unwrap_or(i64::MAX);
        if *current == wanted {
            continue;
        }
        usn = next_usn(conn)?;
        conn.execute(
            "UPDATE djmdSongHistory SET TrackNo = ?1, rb_local_usn = ?2, updated_at = ?3 WHERE ID = ?4",
            params![wanted, usn, stamp, id],
        )?;
    }
    Ok(usn)
}

/// The grid at a new tempo: the same beats, numbered as they were, spaced
/// from the first at the new interval.
fn retime(beats: &[rbl_anlz::Beat], bpm_x100: u32) -> Vec<rbl_anlz::Beat> {
    let first = beats.first().map_or(0.0, |b| f64::from(b.time_ms));
    let interval_ms = 6_000_000.0 / f64::from(bpm_x100.max(1));
    let tempo = u16::try_from(bpm_x100).unwrap_or(u16::MAX);
    beats
        .iter()
        .enumerate()
        .map(|(i, beat)| {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss, reason = "milliseconds of a track, far inside u32")]
            let time_ms = (first + i as f64 * interval_ms).round().max(0.0) as u32;
            rbl_anlz::Beat { beat_number: beat.beat_number, tempo_x100: tempo, time_ms }
        })
        .collect()
}

/// The backups in a directory, oldest first: the name carries the
/// timestamp, so sorting by name sorts by age.
#[must_use]
pub fn backups_in(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut backups: Vec<PathBuf> = entries
        .filter_map(std::result::Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("master-"))
                && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("db"))
        })
        .collect();
    backups.sort();
    backups
}

/// Puts a backup back as the library.
///
/// The backup is validated and normalized to a standalone database, then
/// atomically replaces the checkpointed live file. Refused
/// while rekordbox holds the installed library, and for a file that is not
/// one of this app's backups. The caller reopens every handle it holds:
/// one on the old inode would answer with the old rows for ever.
pub fn restore_backup(location: &crate::LibraryLocation, backup: &Path) -> Result<()> {
    if let Some(reason) = crate::write_refusal_reason_lazy(location.is_real_install,
        crate::test_mode(), is_rekordbox_running) {
        return Err(DbError::WriteRefused(reason.into()));
    }
    let is_ours = backup
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with("master-") && Path::new(n).extension().is_some_and(|e| e.eq_ignore_ascii_case("db")));
    if !is_ours || !backup.is_file() {
        return Err(DbError::WriteRefused(format!("{} is not a backup of the library", backup.display())));
    }
    let live = &location.master_db;
    let parent = live.parent().ok_or_else(|| DbError::WriteRefused("invalid library path".into()))?;
    let staging = tempfile::tempdir_in(parent)?;
    let staged = staging.path().join("master.db");
    std::fs::copy(backup, &staged)?;
    let wal = with_suffix(backup, "-wal");
    if wal.exists() { std::fs::copy(wal, with_suffix(&staged, "-wal"))?; }
    let mut staged_location = location.clone();
    staged_location.master_db.clone_from(&staged);
    staged_location.is_real_install = false;
    {
        let db = Library::open(staged_location, OpenMode::ReadWrite)?;
        let check: String = db.connection().query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
        if check != "ok" { return Err(DbError::WriteRefused(format!("invalid backup: {check}"))); }
        db.connection().pragma_update(None, "journal_mode", "DELETE")?;
    }
    // Checkpoint the OLD library first. If interrupted here, SQLite recovers
    // the old library. Once closed, one atomic rename publishes the new one.
    {
        let db = Library::open(location.clone(), OpenMode::ReadWrite)?;
        db.connection().pragma_update(None, "journal_mode", "DELETE")?;
    }
    rbl_core::durable::replace(&staged, live)?;
    tracing::info!(path = %backup.display(), "restored the library from a backup");
    Ok(())
}

/// Keeps the newest `keep` backups and removes the rest.
fn prune_backups(dir: &Path, keep: usize) {
    let backups = backups_in(dir);
    let excess = backups.len().saturating_sub(keep);
    for path in backups.into_iter().take(excess) {
        // The sidecars go with it, or the directory fills with orphans.
        for suffix in ["-wal", "-shm"] {
            drop(std::fs::remove_file(with_suffix(&path, suffix)));
        }
        drop(std::fs::remove_file(path));
    }
}

#[cfg(test)]
mod analysis_registration_tests {
    use super::{AnalysisWrite, Writer};
    use crate::fixture::{self, Shape, track_id};
    use crate::track_path::CLOUD_SHARED;

    #[test]
    fn current_analysis_flags_apply_only_to_complete_local_registration() -> Result<(), Box<dyn std::error::Error>> {
        const OLD_CONTENT_LINK: i64 = 0x0020_0680;
        const OLD_LOCKED_ANALYSED: i64 = 0xd9;
        let dir = tempfile::tempdir()?;
        let location = fixture::build(dir.path(), Shape::default())?;
        let mut writer = Writer::open(location, dir.path().join("backups"))?;
        let id = track_id(0);
        let analysis = AnalysisWrite {
            bpm_x100: 12_000,
            key: None,
            analysis_path: "/PIONEER/USBANLZ/old/ANLZ0000.DAT",
            length_sec: None,
        };
        let flags = |writer: &Writer| -> rusqlite::Result<(i64, Option<i64>)> {
            writer.library().connection().query_row(
                "SELECT Analysed, ContentLink FROM djmdContent WHERE ID = ?1",
                [&id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
        };

        for (service_id, content_link, complete, expected) in [
            (0, Some(OLD_CONTENT_LINK), false, (OLD_LOCKED_ANALYSED, Some(OLD_CONTENT_LINK))),
            (1, Some(OLD_CONTENT_LINK), true, (OLD_LOCKED_ANALYSED, Some(OLD_CONTENT_LINK))),
            (1, None, true, (OLD_LOCKED_ANALYSED, None)),
            (0, Some(OLD_CONTENT_LINK | CLOUD_SHARED), true, (OLD_LOCKED_ANALYSED, Some(OLD_CONTENT_LINK | CLOUD_SHARED))),
            (0, Some(OLD_CONTENT_LINK), true, (0xf9, Some(0x002c_0680))),
        ] {
            writer.library().connection().execute(
                "UPDATE djmdContent SET ServiceID = ?1, Analysed = ?2, ContentLink = ?3 WHERE ID = ?4",
                (service_id, OLD_LOCKED_ANALYSED, content_link, &id),
            )?;
            if complete {
                writer.set_complete_local_analysis(&id, &analysis)?;
            } else {
                writer.set_analysis(&id, &analysis)?;
            }
            assert_eq!(flags(&writer)?, expected);
        }

        writer.library().connection().execute("ALTER TABLE djmdContent DROP COLUMN ServiceID", [])?;
        writer.library().connection().execute(
            "UPDATE djmdContent SET Analysed = ?1, ContentLink = NULL WHERE ID = ?2",
            (OLD_LOCKED_ANALYSED, &id),
        )?;
        writer.set_complete_local_analysis(&id, &analysis)?;
        assert_eq!(flags(&writer)?, (OLD_LOCKED_ANALYSED, None));
        writer.set_analysis(&id, &analysis)?;
        assert_eq!(flags(&writer)?, (OLD_LOCKED_ANALYSED, Some(i64::from(super::CONTENT_LINK_LOCAL))));
        Ok(())
    }
}

#[cfg(test)]
mod import_path_tests {
    use std::path::{Path, PathBuf};

    use super::{ImportOutcome, ImportPath, Rng, insert_files};
    use crate::DriveMapping;
    use crate::import::TrackTags;
    use rusqlite::Connection;

    const NFC: &str = "/fixture/Volé/Français.wav";
    const NFD: &str = "/fixture/Vole\u{301}/Franc\u{327}ais.wav";

    #[test]
    fn native_import_path_spelling_and_inverse_mapping() -> Result<(), Box<dyn std::error::Error>> {
        let mapping = DriveMapping::new("/Volumes/Shared/", "E:/").ok_or("mapping")?;
        let stored = ImportPath::from_native(r"e:\Music\Mixed Case.wav", Some(&mapping), true)?;
        assert_eq!(stored.folder, "/Volumes/Shared/Music/Mixed Case.wav");
        assert!(stored.aliases.contains(&r"e:\Music\Mixed Case.wav".to_owned()));
        assert!(stored.aliases.contains(&r"E:\Music\Mixed Case.wav".to_owned()));
        assert_eq!(ImportPath::from_native(r"C:\Other\file.wav", Some(&mapping), true)?.folder, "C:/Other/file.wav");
        assert_eq!(ImportPath::from_native(r"/tmp/a\b.wav", None, false)?.folder, r"/tmp/a\b.wav");
        assert_eq!(ImportPath::from_native(r"C:\Default.wav", None, true)?.folder, "C:/Default.wav");
        for special in [r"\\?\C:\Long\file.wav", r"\\server\share\file.wav", r"relative\file.wav", r"C:relative\file.wav"] {
            assert_eq!(ImportPath::from_native(special, None, true)?.folder, special);
        }
        let reverse = DriveMapping::new("X:/", "Y:/").ok_or("mapping")?;
        assert_eq!(ImportPath::from_native(r"X:\off-volume.wav", Some(&reverse), true)?.folder, r"X:\off-volume.wav");
        assert!(ImportPath::from_native("X:/off-volume.wav", Some(&reverse), true).is_err());
        assert_eq!(ImportPath::from_native("Y:/Music.wav", Some(&reverse), true)?.folder, "X:/Music.wav");
        assert_eq!(ImportPath::from_native("YY:/Music.wav", Some(&reverse), true)?.folder, "YY:/Music.wav");
        let off_volume = ImportPath::from_native(r"X:\off-volume.wav", Some(&reverse), true)?;
        assert_eq!(off_volume.aliases, vec![r"X:\off-volume.wav", r"x:\off-volume.wav"]);
        Ok(())
    }

    #[test]
    fn verified_unicode_aliases_find_local_rows_in_either_direction() -> Result<(), Box<dyn std::error::Error>> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch("CREATE TABLE djmdContent (ID TEXT, FolderPath TEXT, rb_local_deleted INTEGER DEFAULT 0,
            ContentLink INTEGER, ServiceID INTEGER)")?;

        for (native, alternate) in [(NFD, NFC), (NFC, NFD)] {
            conn.execute("INSERT INTO djmdContent (ID, FolderPath, ServiceID) VALUES ('cloud', ?1, 1)", [alternate])?;
            let mut path = ImportPath::from_native(native, None, false)?;
            path.add_unicode_aliases(None, std::sync::Arc::default(), |_| Some((7, 8)));
            assert_eq!(path.raw, native);
            assert_eq!(path.folder, NFC);
            assert_eq!(path.existing_id(&conn)?, None);

            conn.execute("UPDATE djmdContent SET FolderPath = ?1 WHERE ID = 'cloud'", [native])?;
            assert_eq!(path.existing_id(&conn)?.as_deref(), Some("cloud"));
            conn.execute("DELETE FROM djmdContent", [])?;

            conn.execute("INSERT INTO djmdContent (ID, FolderPath) VALUES ('local', ?1)", [alternate])?;
            assert_eq!(path.existing_id(&conn)?.as_deref(), Some("local"));
            conn.execute("INSERT INTO djmdContent (ID, FolderPath) VALUES ('other', ?1)", [native])?;
            assert!(matches!(path.existing_id(&conn), Err(crate::DbError::Conflict(_))));
            conn.execute("DELETE FROM djmdContent", [])?;
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_import_path_checks_unicode_aliases_against_live_file_metadata() -> Result<(), Box<dyn std::error::Error>> {
        use std::fs::File;
        use std::os::unix::fs::MetadataExt;
        use unicode_normalization::UnicodeNormalization;

        let temp = tempfile::tempdir()?;
        let created = temp.path().join("Français.wav");
        File::create(&created)?;
        let created_name = created.to_str().ok_or("non-Unicode temporary directory")?;
        let nfc = PathBuf::from(created_name.nfc().collect::<String>());
        let nfd = PathBuf::from(created_name.nfd().collect::<String>());
        let shared_identity = nfc.metadata().ok().zip(nfd.metadata().ok()).is_some_and(|(left, right)| {
            left.ino() != 0 && left.ino() == right.ino() && left.dev() == right.dev()
        });
        eprintln!("macOS temp filesystem resolves NFC and NFD to the same nonzero file identity: {shared_identity}");
        assert_ne!(nfc, nfd);
        for (native, alternate) in [(&nfc, &nfd), (&nfd, &nfc)] {
            let path = ImportPath::new(native, None)?;
            assert_eq!(path.raw, native.to_string_lossy());
            assert_eq!(path.folder, if shared_identity { nfc.to_string_lossy() } else { native.to_string_lossy() });
            assert_eq!(path.aliases.iter().any(|alias| Path::new(alias) == alternate), shared_identity);
        }
        assert_eq!(super::regular_file_identity(temp.path()), None);
        Ok(())
    }

    #[test]
    fn unicode_aliases_require_matching_volume_and_file_identity() -> Result<(), Box<dyn std::error::Error>> {
        let mut missing = ImportPath::from_native(NFD, None, false)?;
        missing.add_unicode_aliases(None, std::sync::Arc::default(), |path| (path == Path::new(NFD)).then_some((7, 8)));
        assert_eq!(missing.folder, NFD);
        assert_eq!(missing.aliases, [NFD]);

        for (native, alternate) in [(NFD, NFC), (NFC, NFD)] {
            let mut distinct = ImportPath::from_native(native, None, false)?;
            distinct.add_unicode_aliases(None, std::sync::Arc::default(), |path| {
                if path == Path::new(alternate) { Some((9, 8)) } else { Some((7, 8)) }
            });
            assert_eq!(distinct.folder, native);
            assert_eq!(distinct.aliases, [native]);
        }
        Ok(())
    }

    #[test]
    fn unicode_drive_alias_is_checked_at_its_reader_resolved_path() -> Result<(), Box<dyn std::error::Error>> {
        let mapping = DriveMapping::new("/fixture/base/", "/fixture/Vole\u{301}/").ok_or("mapping")?;
        let base_nfc = "/fixture/base/Français.wav";
        let resolved = "/fixture/Vole\u{301}/Français.wav";

        let mut path = ImportPath::from_native(NFD, Some(&mapping), false)?;
        path.add_unicode_aliases(Some(&mapping), std::sync::Arc::default(), |candidate| {
            (candidate == Path::new(NFD) || candidate == Path::new(resolved)).then_some((7, 8))
        });
        assert_eq!(path.raw, NFD);
        assert_eq!(path.folder, base_nfc);
        assert!(path.aliases.iter().any(|alias| alias == base_nfc));
        assert!(!path.aliases.iter().any(|alias| alias == NFC));
        Ok(())
    }

    #[test]
    fn unicode_storage_keeps_the_original_when_a_rule_redirects_the_precomposed_alias() -> Result<(), Box<dyn std::error::Error>> {
        let rules = crate::path_map::PathRules::new(&[crate::path_map::PathRule {
            source: "/fixture/Volé".to_owned(),
            target: "/different-volume".to_owned(),
        }])?;
        let mut path = ImportPath::from_native(NFD, None, false)?;
        path.add_unicode_aliases(None, std::sync::Arc::new(rules), |candidate| {
            if candidate == Path::new(NFD) { Some((7, 8)) } else { Some((9, 8)) }
        });
        assert_eq!(path.folder, NFD);
        assert_eq!(path.aliases, [NFD]);
        Ok(())
    }

    #[test]
    fn unicode_drive_alias_cannot_match_a_cloud_contents_path() -> Result<(), Box<dyn std::error::Error>> {
        let mapping = DriveMapping::new("/fixture/Volé/", "/contents_42/").ok_or("mapping")?;
        let mapped_alias = "/contents_42/Français.wav";
        assert_eq!(mapping.apply(NFC), mapped_alias);
        let mut path = ImportPath::from_native(NFD, Some(&mapping), false)?;
        path.add_unicode_aliases(Some(&mapping), std::sync::Arc::default(), |candidate| {
            (candidate == Path::new(NFD) || candidate == Path::new(mapped_alias)).then_some((7, 8))
        });

        let conn = Connection::open_in_memory()?;
        conn.execute_batch("CREATE TABLE djmdContent (ID TEXT, FolderPath TEXT, rb_local_deleted INTEGER DEFAULT 0,
            ContentLink INTEGER, ServiceID INTEGER)")?;
        conn.execute("INSERT INTO djmdContent (ID, FolderPath, ContentLink, ServiceID) VALUES ('alternate', ?1, 0, 0)", [NFC])?;
        assert_eq!(path.existing_id(&conn)?, None, "the reader resolves the alternate under Dropbox");
        conn.execute("INSERT INTO djmdContent (ID, FolderPath) VALUES ('native', ?1)", [NFD])?;
        assert_eq!(path.existing_id(&conn)?.as_deref(), Some("native"));
        Ok(())
    }

    #[test]
    fn a_batch_reuses_verified_unicode_aliases_and_stores_the_precomposed_spelling() -> Result<(), Box<dyn std::error::Error>> {
        for (native, alternate) in [(NFD, NFC), (NFC, NFD)] {
            let conn = Connection::open_in_memory()?;
            conn.execute_batch(include_str!("master_schema.sql"))?;
            let stamp = "2026-01-01 00:00:00.000 +00:00";
            conn.execute("INSERT INTO agentRegistry (registry_id, int_1, created_at, updated_at)
                VALUES ('localUpdateCount', 1, ?1, ?1)", [stamp])?;
            let paths = [PathBuf::from(native), PathBuf::from(alternate)];
            let plans = [native, alternate].map(|spelling| {
                let mut plan = ImportPath::from_native(spelling, None, false)?;
                plan.add_unicode_aliases(None, std::sync::Arc::default(), |_| Some((7, 8)));
                Ok(plan)
            });
            let tags = vec![Ok(TrackTags::default()), Ok(TrackTags::default())];
            let (outcomes, _) = insert_files(&conn, &mut Rng::from_seed(7), &paths, &plans, tags, stamp)?;
            assert!(matches!(&outcomes[..], [ImportOutcome::Added(added), ImportOutcome::Existing(existing)] if added == existing));
            let (stored, filename, count): (String, String, u32) = conn.query_row(
                "SELECT FolderPath, FileNameL, (SELECT count(*) FROM djmdContent) FROM djmdContent", [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            assert_eq!(stored, NFC);
            assert_eq!(Some(filename.as_str()), Path::new(if cfg!(target_os = "macos") { NFC } else { native }).file_name().and_then(|name| name.to_str()));
            assert_eq!(count, 1);
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod embedded_artwork_tests {
    use super::*;
    use lofty::{
        config::WriteOptions, picture::{MimeType, Picture, PictureType},
        prelude::TagExt, tag::{Tag, TagType},
    };

    #[test]
    fn optimized_artwork_encoding_preserves_thumbnail_bytes() {
        let square_rgb = image::DynamicImage::from(image::RgbImage::from_fn(640, 640, |x, y| {
            image::Rgb([x.to_le_bytes()[0], y.to_le_bytes()[0], (x ^ y).to_le_bytes()[0]])
        }));
        let portrait_rgba = image::DynamicImage::from(image::RgbaImage::from_fn(513, 620, |x, y| {
            image::Rgba([
                x.to_le_bytes()[0], y.to_le_bytes()[0],
                (x ^ y).to_le_bytes()[0], x.wrapping_add(y).to_le_bytes()[0],
            ])
        }));
        let landscape = image::DynamicImage::from(image::RgbImage::from_fn(420, 300, |x, y| {
            image::Rgb([x.to_le_bytes()[0], y.to_le_bytes()[0], (x ^ y).to_le_bytes()[0]])
        }));
        for input in [square_rgb, portrait_rgba, landscape] {
            let side = input.width().min(input.height());
            let center = input.crop_imm((input.width() - side) / 2, (input.height() - side) / 2, side, side);
            let expected = ARTWORK_SIZES.map(|(_, size)| {
                let rgb = center.resize_exact(size, size, image::imageops::FilterType::Lanczos3).to_rgb8();
                let mut bytes = Vec::new();
                image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 90).encode_image(&rgb).unwrap();
                Some(bytes)
            });
            assert_eq!(encode_artwork_thumbnails(&input), expected);
        }
    }

    fn artwork_tracks(dir: &Path) -> (Vec<PathBuf>, [Vec<u8>; 4]) {
        let mut audio = Vec::new();
        for _ in 0..40 {
            let start = audio.len();
            audio.extend([0xff, 0xfb, 0x90, 0x64]);
            audio.resize(start + 417, 0);
        }
        let cover = |pixel| {
            let rgb = image::RgbImage::from_pixel(120, 80, image::Rgb(pixel));
            let mut jpeg = Vec::new();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 90).encode_image(&rgb).unwrap();
            jpeg
        };
        let red = cover([220, 20, 10]);
        let blue = cover([10, 20, 220]);
        let covers = [&red, &red, &blue, &red];
        let tracks: Vec<_> = covers.iter().enumerate().map(|(index, bytes)| {
            let path = dir.join(format!("track-{index}.mp3"));
            std::fs::write(&path, &audio).unwrap();
            let mut tag = Tag::new(TagType::Id3v2);
            tag.push_picture(Picture::new_unchecked(
                PictureType::CoverFront, Some(MimeType::Jpeg), None, (*bytes).clone(),
            ));
            tag.save_to_path(&path, WriteOptions::default()).unwrap();
            path
        }).collect();

        (tracks, [red.clone(), red.clone(), blue, red])
    }

    #[test]
    fn repeated_covers_keep_separate_paths_and_the_correct_pixels() {
        check_imported_covers(false);
    }

    #[test]
    fn deferred_covers_keep_separate_paths_and_the_correct_pixels() {
        check_imported_covers(true);
    }

    #[test]
    fn deferred_cover_refuses_changed_rows_and_another_library() {
        let dir = tempfile::tempdir().unwrap();
        let (tracks, _) = artwork_tracks(dir.path());
        let location = crate::fixture::build(&dir.path().join("library"), crate::fixture::Shape::default()).unwrap();
        let foreign = crate::fixture::build(&dir.path().join("other"), crate::fixture::Shape::default()).unwrap();
        let backups = dir.path().join("backups");
        let mut cache = crate::WriteKeyCache::default();
        let mut other_cache = crate::WriteKeyCache::default();
        let mut writer = Writer::open_cached(location, &backups, &mut cache, None).unwrap();
        writer.disable_automatic_backups();
        let (outcomes, batch) = writer.import_files_deferring_artwork(&tracks).unwrap();
        let [ImportOutcome::Added(first), ImportOutcome::Added(second), ImportOutcome::Added(_), ImportOutcome::Added(_)] = outcomes.as_slice() else {
            panic!("both fixture tracks must be added");
        };
        let conn = writer.library().connection();
        conn.execute("UPDATE djmdContent SET ImagePath = '/manual.jpg' WHERE ID = ?1", [first]).unwrap();
        conn.execute("UPDATE djmdContent SET UUID = 'replacement' WHERE ID = ?1", [second]).unwrap();
        let mut other = Writer::open_cached(foreign, &backups, &mut other_cache, None).unwrap();
        // Keep the same media path, but change the file after the import.
        let mut changed = std::fs::read(&tracks[3]).unwrap();
        changed.extend_from_slice(b"changed");
        std::fs::write(&tracks[3], changed).unwrap();
        let mut rejected = 0;
        batch.unwrap().finish(|cover| {
            let writer = if rejected < 2 { &mut writer } else { &mut other };
            assert!(!writer.publish_import_cover(cover)?);
            rejected += 1;
            Ok(false)
        });
        assert_eq!(rejected, 3);
        let original: Option<String> = writer.library().connection().query_row(
            "SELECT ImagePath FROM djmdContent WHERE ID = ?1", [first], |row| row.get(0),
        ).unwrap();
        assert_eq!(original.as_deref(), Some("/manual.jpg"));
    }

    fn check_imported_covers(deferred: bool) {
        let dir = tempfile::tempdir().unwrap();
        let (tracks, covers) = artwork_tracks(dir.path());
        let location = crate::fixture::build(&dir.path().join("library"), crate::fixture::Shape::default()).unwrap();
        let share = location.share_root.clone();
        let backups = dir.path().join("backups");
        let mut cache = crate::WriteKeyCache::default();
        let mut writer = Writer::open_cached(location.clone(), &backups, &mut cache, None).unwrap();
        writer.disable_automatic_backups();
        let outcomes = if deferred {
            let (outcomes, batch) = writer.import_files_deferring_artwork(&tracks).unwrap();
            drop(writer);
            let ImportOutcome::Added(first) = &outcomes[0] else {
                panic!("fixture track was not imported");
            };
            // A separate edit can land before the artwork writer opens.
            {
                let mut edit = Writer::open_cached(location.clone(), &backups, &mut cache, None).unwrap();
                edit.disable_automatic_backups();
                let conn = edit.library().connection();
                let empty = conn.query_row(
                    "SELECT COALESCE(ImagePath, '') = '' FROM djmdContent WHERE ID = ?1",
                    [first], |row| row.get::<_, bool>(0),
                ).unwrap();
                assert!(empty);
                edit.set_rating(first, 3).unwrap();
            }
            let mut published = 0;
            batch.unwrap().finish(|cover| {
                let mut writer = Writer::open_cached(location.clone(), &backups, &mut cache, None)?;
                writer.disable_automatic_backups();
                assert!(writer.publish_import_cover(cover)?);
                published += 1;
                Ok(true)
            });
            assert_eq!(published, tracks.len());
            writer = Writer::open_cached(location, &backups, &mut cache, None).unwrap();
            writer.disable_automatic_backups();
            let rating = writer.library().connection().query_row(
                "SELECT Rating FROM djmdContent WHERE ID = ?1", [first], |row| row.get::<_, i64>(0),
            ).unwrap();
            assert_eq!(rating, 3);
            outcomes
        } else {
            writer.import_files(&tracks).unwrap()
        };
        let mut paths = Vec::new();
        let mut previews = Vec::new();
        for (outcome, expected) in outcomes.iter().zip(covers) {
            let ImportOutcome::Added(id) = outcome else {
                panic!("fixture track was not imported");
            };
            let relative: String = writer.library().connection().query_row(
                "SELECT ImagePath FROM djmdContent WHERE ID = ?1", [id], |row| row.get(0),
            ).unwrap();
            let path = rbl_anlz::resolve(&share, &relative).unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), expected);
            assert!(!paths.contains(&path));
            let mut bytes = Vec::new();
            for (name, size) in ARTWORK_SIZES {
                let jpeg = std::fs::read(path.with_file_name(name)).unwrap();
                let thumb = image::load_from_memory(&jpeg).unwrap();
                assert_eq!((thumb.width(), thumb.height()), (size, size));
                bytes.push(jpeg);
            }
            paths.push(path);
            previews.push(bytes);
        }
        assert_eq!(paths.len(), tracks.len());
        assert_eq!(previews[0], previews[1]);
        assert_ne!(previews[0], previews[2]);
        assert_eq!(previews[0], previews[3]);
        assert!(writer.import_files(&tracks).unwrap().iter().all(|result| matches!(result, ImportOutcome::Existing(_))));
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, reason = "fixture setup failures identify the failing operation")]
mod guard_scan_tests {
    use std::cell::Cell;

    use super::{Library, OpenMode, Writer};
    use crate::fixture::{self, Shape};
    use crate::DbError;

    fn location(dir: &std::path::Path, real: bool) -> crate::LibraryLocation {
        let mut location = fixture::build(dir, Shape::default()).expect("fixture");
        location.is_real_install = real;
        location
    }

    fn refused<T>(result: &Result<T, DbError>) -> bool {
        matches!(result, Err(DbError::WriteRefused(_)))
    }

    #[test]
    fn rekordbox_started_during_slow_pre_write_work_refuses_the_first_prepare() {
        let dir = tempfile::tempdir().expect("tempdir");
        let rekordbox_running = Cell::new(false);
        let probe = || rekordbox_running.get();
        let mut writer = Writer::open_counting(
            location(dir.path(), true), dir.path().join("backups"), false, &probe,
        ).expect("opens while rekordbox is not running");
        writer.disable_automatic_backups();
        // Slow USB / file work between the open and the first write, during
        // which rekordbox launches.
        rekordbox_running.set(true);
        assert!(refused(&writer.prepare_with(&probe)), "the first prepare sees it");
        // Quitting it again lets the same writer through: nothing is latched.
        rekordbox_running.set(false);
        writer.prepare_with(&probe).expect("clear again");
    }

    #[test]
    fn every_prepare_scans_on_a_real_install() {
        let dir = tempfile::tempdir().expect("tempdir");
        let scans = Cell::new(0_u32);
        let clear = || { scans.set(scans.get() + 1); false };
        let mut writer = Writer::open_counting(
            location(dir.path(), true), dir.path().join("backups"), false, &clear,
        ).expect("open");
        writer.disable_automatic_backups();
        assert_eq!(scans.get(), 1, "open scans");
        for expected in 2..=5 {
            writer.prepare_with(&clear).expect("transaction");
            assert_eq!(scans.get(), expected, "each prepare scans");
        }
    }

    #[test]
    fn a_separate_write_entry_scans_for_itself() {
        let dir = tempfile::tempdir().expect("tempdir");
        let scans = Cell::new(0_u32);
        let running = || { scans.set(scans.get() + 1); true };
        let real = location(dir.path(), true);
        let first = Writer::open_counting(
            real.clone(), dir.path().join("backups"), false, &|| false,
        ).expect("open");
        drop(first);
        assert!(refused(&Writer::open_counting(
            real, dir.path().join("backups"), false, &running,
        )));
        assert_eq!(scans.get(), 1);
        // The lazy public guard (restore, grid, link, backup) also scans per call.
        for expected in 2..=3 {
            assert!(crate::write_refusal_reason_with_process_check(true, false, false, running).is_some());
            assert_eq!(scans.get(), expected);
        }
    }

    #[test]
    fn unsafe_writes_open_still_scans_in_prepare() {
        let dir = tempfile::tempdir().expect("tempdir");
        let scans = Cell::new(0_u32);
        let running = || { scans.set(scans.get() + 1); true };
        let mut writer = Writer::open_counting(
            location(dir.path(), true), dir.path().join("backups"), true, &running,
        ).expect("unsafe writes open past a running rekordbox");
        writer.disable_automatic_backups();
        assert_eq!(scans.get(), 0);
        // prepare has never honoured unsafe writes: it still refuses.
        assert!(refused(&writer.prepare_with(&running)));
        assert_eq!(scans.get(), 1);
    }

    #[test]
    fn fixture_and_test_mode_rules_are_unchanged() {
        let dir = tempfile::tempdir().expect("tempdir");
        let scans = Cell::new(0_u32);
        let running = || { scans.set(scans.get() + 1); true };
        let mut real = location(dir.path(), false);
        let mut fixture_writer = Writer::open_counting(
            real.clone(), dir.path().join("backups"), false, &running,
        ).expect("a fixture ignores a running rekordbox");
        fixture_writer.disable_automatic_backups();
        fixture_writer.prepare_with(&running).expect("fixture prepare");
        assert_eq!(scans.get(), 0);
        drop(fixture_writer);
        real.is_real_install = true;
        assert!(refused(&Library::open_guarded(
            real, OpenMode::ReadWrite, None, None, true, false, &running,
        )));
        assert_eq!(scans.get(), 0, "test mode refuses without scanning");
    }
}
