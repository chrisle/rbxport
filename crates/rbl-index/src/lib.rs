//! In-memory columnar index over the rekordbox library.
//!
//! The whole library is loaded once into struct-of-arrays form and every list
//! operation — sorting, filtering, searching — happens here. The UI only ever
//! receives a window of rows, so a 38k-track library costs the same to browse
//! as a 100-track one.
//!
//! Layout choices that matter for the budgets:
//! - Strings live in packed arenas, not `Vec<String>` (see [`strings`]).
//! - Lookup columns (artist, album, genre, label, key) are `u32` ids into
//!   interners, so a sort compares small integers or pre-folded strings.
//! - Sort order is precomputed per column as a rank array, which turns a sort
//!   into `sort_unstable_by_key` over `u32`s.

pub mod cache;
mod category;
pub mod collate;
pub mod device;
pub mod file_time;
mod filter;
pub mod folder;
pub mod key;
mod load;
mod related;
pub mod smart;
pub mod strings;
pub mod testing;
mod view;
pub mod xml_export;

pub use category::bpm_bucket;
pub use filter::{
    whole_bpm, BpmFilter, Counted, FilterValues, TagCategory, TagFilter, TrackFilter,
};
pub use load::{
    content_version, load, load_with_cue_reader, reload_cues_of, reload_histories, reload_metadata,
    read_color_names, reload_playlists, reload_tag_list, LoadStats,
};
pub use smart::SmartRule;
pub use view::{ListTotals, RelatedCriterion, SearchField, SortColumn, TrackSource, View, ViewSpec};
pub use xml_export::export_xml;

use parking_lot::RwLock;
use std::collections::HashMap;
use std::sync::OnceLock;
use strings::{Interner, StrColumn};

/// Row index within a snapshot. Not stable across reloads.
pub type Row = u32;

/// Sentinel for "no lookup value", matching a NULL foreign key.
pub const NO_ID: u32 = u32::MAX;

/// The library, as columns.
#[derive(Debug, Default)]
pub struct Library {
    pub(crate) count: usize,

    /// `djmdContent.ID` parsed to u64; the display id is the decimal string.
    pub ids: Vec<u64>,
    pub title: StrColumn,
    pub title_folded: StrColumn,
    pub comment: StrColumn,
    /// Composer, album artist, remixer, original artist and mix name.
    pub(crate) search_extra: [StrColumn; 5],
    pub folder_path: StrColumn,
    pub file_name: StrColumn,
    pub analysis_path: StrColumn,
    /// `djmdContent.ImagePath`, share-relative. Empty for the roughly half of
    /// the library with no artwork.
    pub artwork_path: StrColumn,
    pub date_added: StrColumn,
    pub release_date: StrColumn,
    /// `djmdContent.DateCreated`, `YYYY-MM-DD` as stored.
    pub date_created: StrColumn,
    /// `djmdContent.Lyricist`, plain text on the track.
    pub lyricist: StrColumn,
    /// `djmdContent.DeliveryComment`, the browser's Message column.
    pub message: StrColumn,

    pub artist: Vec<u32>,
    pub album: Vec<u32>,
    pub genre: Vec<u32>,
    pub label: Vec<u32>,
    pub key: Vec<u32>,

    pub bpm_x100: Vec<u32>,
    pub length_sec: Vec<u32>,
    pub rating: Vec<u8>,
    pub color: Vec<u8>,
    pub play_count: Vec<u16>,
    pub analysed: Vec<u8>,
    /// `BitRate`, `SampleRate` and `FileSize` as the library records them;
    /// an export writes these into the stick's database rather than
    /// re-reading every file for them.
    pub bitrate: Vec<u32>,
    pub sample_rate: Vec<u32>,
    pub file_size: Vec<u64>,
    /// `djmdContent.ReleaseYear`; 0 when unknown. Two bytes a row, for the
    /// intelligent playlists that ask for a year.
    pub year: Vec<u16>,
    /// `djmdContent.TrackNo`: the tag's track number, not the view's `#`.
    pub track_number: Vec<u32>,
    /// `djmdContent.DiscNo`.
    pub disc_no: Vec<u16>,
    /// `djmdContent.FileType`, rekordbox's own code: 1 MP3, 4 M4A, 5 FLAC,
    /// 11 WAV, 12 AIFF.
    pub file_type: Vec<u8>,
    /// `djmdContent.BitDepth`.
    pub bit_depth: Vec<u16>,
    /// 1 where `djmdContent.DeliveryControl` is `"on"`: the browser's
    /// Publish track information box.
    pub publish: Vec<u8>,

    pub artists: Interner,
    pub albums: Interner,
    pub genres: Interner,
    pub labels: Interner,
    pub keys: Interner,
    /// Original rekordbox lookup IDs, indexed by the corresponding interner ID.
    pub artist_ids: Vec<u32>,
    pub album_ids: Vec<u32>,
    pub genre_ids: Vec<u32>,
    pub label_ids: Vec<u32>,

    /// The playlist tree.
    ///
    /// Behind a lock because it is the one part of the library an edit can
    /// change without touching the track columns: rebuilding it costs 24 ms
    /// against 233 ms for a full reload, and a playlist edit is by far the
    /// most common one.
    playlists: RwLock<Playlists>,
    /// The history tree, which is the same shape and read the same way.
    histories: RwLock<Playlists>,
    /// The Tag List: rekordbox's one temporary list, `djmdSongTagList`,
    /// as rows in `TrackNo` order. Behind a lock like the playlists, for
    /// the same reason: adding a track to it changes nothing else.
    tag_list: RwLock<Vec<Row>>,

    /// Row index by track id. Built on first lookup, not at load.
    by_id: OnceLock<HashMap<u64, Row>>,
    /// Rows by a hash of the file path, for the Explorer. Built on the first
    /// folder opened, so a session that never opens one never pays for it.
    by_path: OnceLock<HashMap<u64, Vec<Row>>>,
    /// When each track's file was created, read from the file system on the
    /// first sort by it ([`file_time`]). A session that never sorts by it
    /// never pays for it.
    file_created: OnceLock<Vec<Option<i64>>>,
    /// The sort ranks over `file_created`, outside `ranks` because they
    /// cannot be built at load.
    file_created_rank: OnceLock<Vec<u32>>,

    /// Every cue, grouped by track.
    ///
    /// Behind a lock for the same reason the playlists are: a cue edit changes
    /// one track's cues and nothing else, and re-reading one track's rows
    /// costs 0.6 ms on the reference library [OBS] — `djmdCue` is indexed on
    /// `(ContentID, rb_local_deleted)` — against 233 ms for a full reload.
    cues: RwLock<Cues>,

    /// Per-column collation ranks; `ranks[col][row]` orders rows without
    /// touching strings during a sort.
    pub(crate) ranks: Vec<Vec<u32>>,

    /// One folded haystack per row, with tab-delimited search fields.
    pub(crate) search: StrColumn,

    /// The My Tag categories and their tags, by name only.
    ///
    /// `djmdMyTag` is 181 rows on the reference library (99 live), read so
    /// the filter bar can head its tag columns the way rekordbox does.
    pub(crate) my_tags: Vec<TagCategory>,
    /// Which My Tags each track carries, from `djmdSongMyTag`, for the
    /// intelligent playlists' `myTag` conditions: row `r`'s tags are
    /// `my_tag_keys[my_tag_bounds[r]..my_tag_bounds[r + 1]]`, each id as
    /// [`smart::my_tag_key`] reads it. Empty bounds mean no track carries a
    /// tag. The reference library's table holds no rows, so what it costs
    /// on a heavily tagged library is `[UNKNOWN]`; it is one `i32` a
    /// membership and one `u32` a track. The filter bar's tag columns do
    /// not use it.
    pub(crate) my_tag_bounds: Vec<u32>,
    pub(crate) my_tag_keys: Vec<i32>,

    /// The stored path columns of every cloud-shared track, by row, so a
    /// library served from the startup snapshot can look for each file
    /// again ([`Library::recheck_cloud_paths`]). rekordbox checks which
    /// copy of such a track exists each time the file is used
    /// (`checkAndUpdateCloudFilePath`, issue #340); deleting a copy does
    /// not change `master.db`, so the snapshot alone would keep opening the
    /// deleted one. Empty for a library without Cloud Library Sync.
    pub(crate) cloud_paths: Vec<(Row, rbl_db::StoredPath)>,
    /// Sorted sparse row numbers. Foreign non-shared tracks and cloud
    /// tracks with a recorded download have different missing-file rules.
    pub(crate) other_device: Vec<Row>,
    pub(crate) downloaded_here: Vec<Row>,
    /// Resolved for this session, never persisted in the startup cache.
    pub(crate) track_paths: rbl_db::TrackPaths,

    /// The eight track colours' names, `djmdColor.Commnt` by `ID - 1`. An
    /// empty one is the stock name (`rbl_db::COLOR_NAMES`). Not in the
    /// startup snapshot: eight rows are read fresh on every open
    /// ([`read_color_names`]).
    pub(crate) color_names: [String; 8],
}

// Copy-on-write snapshots keep readers on a consistent set of track columns.
impl Clone for Library {
    fn clone(&self) -> Self {
        Self {
            count: self.count,
            ids: self.ids.clone(),
            title: self.title.clone(),
            title_folded: self.title_folded.clone(),
            comment: self.comment.clone(),
            search_extra: self.search_extra.clone(),
            folder_path: self.folder_path.clone(),
            file_name: self.file_name.clone(),
            analysis_path: self.analysis_path.clone(),
            artwork_path: self.artwork_path.clone(),
            date_added: self.date_added.clone(),
            release_date: self.release_date.clone(),
            date_created: self.date_created.clone(),
            lyricist: self.lyricist.clone(),
            message: self.message.clone(),
            artist: self.artist.clone(),
            album: self.album.clone(),
            genre: self.genre.clone(),
            label: self.label.clone(),
            key: self.key.clone(),
            bpm_x100: self.bpm_x100.clone(),
            length_sec: self.length_sec.clone(),
            rating: self.rating.clone(),
            color: self.color.clone(),
            play_count: self.play_count.clone(),
            analysed: self.analysed.clone(),
            bitrate: self.bitrate.clone(),
            sample_rate: self.sample_rate.clone(),
            file_size: self.file_size.clone(),
            year: self.year.clone(),
            track_number: self.track_number.clone(),
            disc_no: self.disc_no.clone(),
            file_type: self.file_type.clone(),
            bit_depth: self.bit_depth.clone(),
            publish: self.publish.clone(),
            artists: self.artists.clone(),
            albums: self.albums.clone(),
            genres: self.genres.clone(),
            labels: self.labels.clone(),
            keys: self.keys.clone(),
            artist_ids: self.artist_ids.clone(),
            album_ids: self.album_ids.clone(),
            genre_ids: self.genre_ids.clone(),
            label_ids: self.label_ids.clone(),
            playlists: RwLock::new(self.playlists.read().clone()),
            histories: RwLock::new(self.histories.read().clone()),
            tag_list: RwLock::new(self.tag_list.read().clone()),
            by_id: self.by_id.clone(),
            by_path: self.by_path.clone(),
            file_created: self.file_created.clone(),
            file_created_rank: self.file_created_rank.clone(),
            cues: RwLock::new(self.cues.read().clone()),
            ranks: self.ranks.clone(),
            search: self.search.clone(),
            my_tags: self.my_tags.clone(),
            my_tag_bounds: self.my_tag_bounds.clone(),
            my_tag_keys: self.my_tag_keys.clone(),
            cloud_paths: self.cloud_paths.clone(),
            other_device: self.other_device.clone(),
            downloaded_here: self.downloaded_here.clone(),
            track_paths: self.track_paths.clone(),
            color_names: self.color_names.clone(),
        }
    }
}

/// One cue point.
///
/// `Kind` 0 is a memory cue or memory loop; 1, 2, 3 and 5 are hot cues A to
/// D, 6 to 9 are E to H, and 10 to 17 are I to P — rekordbox 7 has sixteen.
/// Counted across all 1,040,598 cues in the reference library. Kind 4 is a
/// memory loop set as the track's Active Loop, which is why D is 5: none was
/// in the reference library, but rekordbox 7's `MstSetActiveLoop` writes
/// `CUEKIND_ACTIVELOOP` (4, set by `_edb_MAS_MODULE1_init_forms`
/// @0x100a1b228) into the cue's kind and `MstResetActiveLoop` writes 0 back,
/// and its MEMORY panel lights a row's loop icon for kind 4
/// (`MemoryCueComp::addCue` @0x1006864e8) [OBS static, rekordbox 7 arm64;
/// issue #345's reporter saw the same in master.db].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Cue {
    /// `djmdCue.ID` parsed. Every id in the reference library is a decimal
    /// under 2^32 [OBS], so a `u32` holds them all; one that does not parse
    /// is kept as 0, which the interface treats as a cue it cannot edit.
    pub id: u32,
    /// Milliseconds from the start of the track.
    pub position_ms: u32,
    /// Where a loop ends, or 0 for a plain cue. `OutMsec` is -1 or NULL on
    /// every cue that is not a loop [OBS], and a loop cannot end at 0.
    pub out_ms: u32,
    /// `djmdCue.Kind`, raw. Use [`Cue::hot_letter`] to read it.
    pub kind: u8,
    /// `djmdCue.ColorTableIndex`, raw; 0 where the column is NULL. What it
    /// paints is the complete `rbl_anlz::cue_colour_drawn` desktop palette;
    /// this field stores the raw number so export retains the device colour.
    pub colour: u8,
    /// A memory cue's own colour, `djmdCue.Color` 0 to 7 (Pink, Red, Orange,
    /// Yellow, Green, Aqua, Blue, Purple), or `None`: rekordbox 7.2.14 writes
    /// -1 on a memory cue it creates and older rows carry 255 [OBS chris-win11
    /// test library, issue #533], and a hot cue's colour is [`Cue::colour`].
    pub memory_colour: Option<u8>,
}

/// Every cue, grouped by track and ordered by position within each.
#[derive(Debug, Default, Clone)]
pub struct Cues {
    cues: Vec<Cue>,
    /// Where each track's cues start in `cues`; one longer than the track
    /// count, so a track's slice is `[index[row], index[row + 1])`. Empty
    /// until the first track's cues are set, and `of` reads that as none.
    index: Vec<u32>,
}

impl Cues {
    /// Builds the table from one list per track, in row order.
    pub(crate) fn from_per_track(mut per_track: Vec<Vec<Cue>>) -> Self {
        let mut index = Vec::with_capacity(per_track.len() + 1);
        let mut cues = Vec::with_capacity(per_track.iter().map(Vec::len).sum());
        for list in &mut per_track {
            index.push(u32::try_from(cues.len()).unwrap_or(u32::MAX));
            list.sort_by_key(|c| (c.position_ms, c.kind));
            cues.append(list);
        }
        // One past the end, so the last track's slice has a bound.
        index.push(u32::try_from(cues.len()).unwrap_or(u32::MAX));
        Self { cues, index }
    }

    /// A track's cues, ordered by position.
    pub fn of(&self, row: Row) -> &[Cue] {
        let start = self.index.get(row as usize).copied().unwrap_or(0) as usize;
        let end = self.index.get(row as usize + 1).copied().unwrap_or(0) as usize;
        self.cues.get(start..end).unwrap_or(&[])
    }

    /// The letters of a track's hot cues, in letter order — `"ABCD"` for the
    /// four the reference track carries. What the browser row and the
    /// information panel print, so it is built here once per row rather than
    /// in each caller.
    ///
    /// In letter order rather than position order: two slots read the same
    /// way whichever was set first, and a slot is what the letter names.
    /// Sixteen at most, so the sort is nothing.
    #[must_use]
    pub fn hot_letters_of(&self, row: Row) -> String {
        let mut letters: Vec<char> = self.of(row).iter().filter_map(Cue::hot_letter).collect();
        letters.sort_unstable();
        letters.dedup();
        letters.into_iter().collect()
    }

    /// Replaces one track's cues, leaving every other track's where they are.
    ///
    /// A splice rather than a rebuild: the tail moves by the difference in
    /// length, which for 308,628 cues of 16 bytes is a memmove of at most 5
    /// MB — well under a millisecond, and far less than re-reading the table.
    /// `tracks` sizes the index the first time a library built without cues
    /// gets one.
    pub fn replace(&mut self, row: Row, tracks: usize, mut cues: Vec<Cue>) {
        if self.index.len() < tracks + 1 {
            let end = u32::try_from(self.cues.len()).unwrap_or(u32::MAX);
            self.index.resize(tracks + 1, end);
        }
        let Some(&start) = self.index.get(row as usize) else {
            return;
        };
        let Some(&end) = self.index.get(row as usize + 1) else {
            return;
        };
        let (start, end) = (start as usize, end as usize);
        if end < start || end > self.cues.len() {
            return;
        }
        cues.sort_by_key(|c| (c.position_ms, c.kind));
        let grew = i64::try_from(cues.len()).unwrap_or(0) - i64::try_from(end - start).unwrap_or(0);
        self.cues.splice(start..end, cues);
        for later in self.index.iter_mut().skip(row as usize + 1) {
            let shifted = i64::from(*later) + grew;
            *later = u32::try_from(shifted).unwrap_or(u32::MAX);
        }
    }

    pub fn len(&self) -> usize {
        self.cues.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cues.is_empty()
    }

    /// The flat cue list and the per-track bounds, for the on-disk snapshot.
    pub(crate) fn parts(&self) -> (&[Cue], &[u32]) {
        (&self.cues, &self.index)
    }

    /// Rebuilds from a snapshot. The bounds are validated by the reader, not
    /// here: a slice out of order would hand one track another's cues.
    pub(crate) fn from_parts(cues: Vec<Cue>, index: Vec<u32>) -> Self {
        Self { cues, index }
    }
}

impl Cue {
    /// `None` for a memory cue, otherwise `A` to `P`.
    #[must_use]
    pub fn hot_letter(&self) -> Option<char> {
        // 1,2,3 then 5.. — kind 4 is the active memory loop, so D is 5 and the
        // run is contiguous from there.
        // Kind 0 is a memory cue and 4 an active memory loop: neither has a
        // slot.
        let slot = match self.kind {
            1..=3 => u32::from(self.kind) - 1,
            5..=17 => u32::from(self.kind) - 2,
            _ => return None,
        };
        char::from_u32(u32::from(b'A') + slot)
    }

    /// A memory cue or memory loop: `Kind` 0, or 4 for the loop set as the
    /// track's Active Loop, which is still one of the MEMORY panel's rows.
    #[must_use]
    pub const fn is_memory(&self) -> bool {
        matches!(self.kind, Self::MEMORY | Self::ACTIVE_LOOP)
    }

    /// The memory loop set as the track's Active Loop, `Kind` 4. rekordbox
    /// keeps at most one: setting another resets this one to 0.
    #[must_use]
    pub const fn is_active_loop(&self) -> bool {
        self.kind == Self::ACTIVE_LOOP
    }

    /// The `Kind` a hot-cue letter is stored as: the inverse of
    /// [`Cue::hot_letter`]. `None` for anything past `P`, or not a letter.
    #[must_use]
    pub fn kind_of_letter(letter: char) -> Option<u8> {
        let slot =
            u8::try_from(u32::from(letter.to_ascii_uppercase()).checked_sub(u32::from(b'A'))?)
                .ok()?;
        match slot {
            // A to C are 1 to 3; 4 is the active memory loop, so D and
            // everything after it sit one higher.
            0..=2 => Some(slot + 1),
            3..=15 => Some(slot + 2),
            _ => None,
        }
    }

    /// `Kind` 0: a memory cue.
    pub const MEMORY: u8 = 0;

    /// `Kind` 4: a memory loop set as the Active Loop.
    pub const ACTIVE_LOOP: u8 = 4;
}

/// A tree of named lists of tracks.
///
/// Playlists and histories are both this: rekordbox stores each as a tree
/// table plus a membership table, and nothing about reading one differs from
/// the other. `parent` indexes into this same structure, `NO_ID` for a root.
#[derive(Debug, Default, Clone)]
pub struct Playlists {
    pub ids: Vec<u64>,
    pub names: StrColumn,
    pub parent: Vec<u32>,
    pub seq: Vec<u32>,
    /// `djmdPlaylist.Attribute`: 0 a playlist, 1 a folder, 4 an intelligent
    /// playlist. A folder is one by its own attribute whether or not anything
    /// is in it yet: a tree that told folders from playlists by their
    /// children called an empty folder a playlist, and put what its menu made
    /// beside it.
    pub attribute: Vec<u8>,
    /// `djmdPlaylist.SmartList`, the rule of an intelligent playlist as
    /// rekordbox stores it. Empty for everything else. Kept as text: parsing
    /// is microseconds and the snapshot stays a plain column.
    pub smart: StrColumn,
    /// Row indices per playlist, in `TrackNo` order. An intelligent playlist
    /// has none: its rows are what its rule admits when it is opened.
    pub members: Vec<Vec<Row>>,
}

/// `Attribute` of a folder.
pub const ATTRIBUTE_FOLDER: u8 = 1;
/// `Attribute` of an intelligent playlist.
pub const ATTRIBUTE_SMART: u8 = 4;

/// `djmdContent.Analysed` bit 0x80: rekordbox's Analysis Lock.
pub const ANALYSIS_LOCK: u8 = 0x80;

/// What `Library::analysed` stores for a raw `djmdContent.Analysed`: 1 when
/// it is non-zero (the lock alone counts as analysed, as it always has), plus
/// the lock bit. The other bits, which are not all understood, are dropped.
#[must_use]
pub fn analysed_byte(raw: i64) -> u8 {
    u8::from(raw != 0) | if raw & i64::from(ANALYSIS_LOCK) != 0 { ANALYSIS_LOCK } else { 0 }
}

impl Library {
    /// Rewrites every audio path in place.
    ///
    /// A headless Link Export host can mount the same collection at a
    /// different absolute path than the rekordbox machine that wrote
    /// `master.db`. The path sent to a player and the path exported over NFS
    /// must agree, so consumers apply that translation to the index once,
    /// before serving it.
    pub fn map_folder_paths(&mut self, mut map: impl FnMut(&str) -> String) {
        let mut paths =
            StrColumn::with_capacity(self.folder_path.len(), self.folder_path.heap_bytes());
        for row in 0..self.folder_path.len() {
            paths.push(&map(self.folder_path.get(row)));
        }
        self.folder_path = paths;
        self.by_path = OnceLock::new();
        self.forget_file_created();
    }

    fn cloud_row(&self, row: Row) -> Option<&rbl_db::StoredPath> {
        let at = self.cloud_paths.binary_search_by_key(&row, |(r, _)| *r).ok()?;
        self.cloud_paths.get(at).map(|(_, stored)| stored)
    }

    /// Re-resolving a shared link can mask a changed provider location
    /// when both versions use the same local original.
    pub fn same_location_as(&self, row: Row, other: &Self, other_row: Row) -> bool {
        self.folder_path.get(row as usize) == other.folder_path.get(other_row as usize)
            && self.cloud_row(row) == other.cloud_row(other_row)
    }

    /// Check a newly read link against the indexed one before a destructive
    /// edit. A shared link can change even when its original path stays put.
    pub fn matches_location(&self, row: Row, stored: &rbl_db::StoredPath, resolved: &str) -> bool {
        match self.cloud_row(row) {
            Some(original) => original == stored && self.effective_path(row) == resolved,
            None => stored.content_link & rbl_db::track_path::CLOUD_SHARED == 0
                && (stored.device_id.is_empty() || self.track_paths.is_own_device(stored))
                && self.folder_path.get(row as usize) == resolved,
        }
    }

    /// Recheck cloud copies without opening the media. Local rows borrow
    /// the indexed path, so scanning an ordinary collection allocates nothing.
    pub fn effective_path(&self, row: Row) -> std::borrow::Cow<'_, str> {
        match self.cloud_row(row) {
            Some(stored) => std::borrow::Cow::Owned(self.track_paths.resolve(stored)),
            None => std::borrow::Cow::Borrowed(self.folder_path.get(row as usize)),
        }
    }

    /// [OBS 7.2.11 macOS arm64] `DatabaseMediator::getMissingTrack`
    /// @0x101a04874 skips other-device rows and `enableCloudDownload()`
    /// (the shared, downloadable, not-downloaded flag combination).
    pub fn expects_local_file(&self, row: Row) -> bool {
        let Some(stored) = self.cloud_row(row) else {
            return self.other_device.binary_search(&row).is_err();
        };
        self.track_paths.expects_local_file(stored, self.downloaded_here.binary_search(&row).is_ok())
    }

    /// Looks again for the file of every cloud-shared track, as rekordbox
    /// does each time it uses one (`DatabaseMediator::
    /// checkAndUpdateCloudFilePath`, see `rbl_db::track_path`), and points
    /// the row at the copy found. For a library read from the startup
    /// snapshot, whose paths were resolved against the files that existed
    /// when it was built. Returns how many rows changed.
    pub fn recheck_cloud_paths(&mut self, paths: &rbl_db::TrackPaths) -> usize {
        self.track_paths = paths.clone();
        let changed: HashMap<usize, String> = self
            .cloud_paths
            .iter()
            .filter_map(|(row, stored)| {
                let row = *row as usize;
                let path = paths.resolve(stored);
                (row < self.folder_path.len() && self.folder_path.get(row) != path).then_some((row, path))
            })
            .collect();
        if changed.is_empty() {
            return 0;
        }
        self.folder_path.replace_rows(&changed);
        self.by_path = OnceLock::new();
        self.forget_file_created();
        self.rebuild_ranks(&[SortColumn::Location]);
        changed.len()
    }

    /// Sets the row count. Only the snapshot reader needs this: every other
    /// path counts rows as it pushes them.
    pub(crate) fn set_count(&mut self, count: usize) {
        self.count = count;
    }
}

impl Playlists {
    pub fn len(&self) -> usize {
        self.ids.len()
    }
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }
    /// Whether the list is a folder, by its own attribute rather than by
    /// whether anything is under it.
    pub fn is_folder(&self, index: usize) -> bool {
        self.attribute.get(index).copied() == Some(ATTRIBUTE_FOLDER)
    }
    /// Whether the list is an intelligent playlist: a rule, not a membership.
    pub fn is_smart(&self, index: usize) -> bool {
        self.attribute.get(index).copied() == Some(ATTRIBUTE_SMART)
    }
    /// The rule of an intelligent playlist, when it is one and the rule
    /// parses.
    pub fn smart_rule(&self, index: usize) -> Option<SmartRule> {
        if !self.is_smart(index) {
            return None;
        }
        SmartRule::parse(self.smart.get(index))
    }
    pub fn name(&self, index: usize) -> &str {
        self.names.get(index)
    }
    /// Index of a playlist by its rekordbox id.
    pub fn index_of(&self, id: u64) -> Option<usize> {
        self.ids.iter().position(|&x| x == id)
    }
}

impl Library {
    /// The row a track's display id names.
    pub fn row_of(&self, display_id: &str) -> Option<Row> {
        self.row_of_id(display_id.parse().ok()?)
    }

    /// The row a numeric track id names.
    ///
    /// The same map without the parse, for callers that already hold the
    /// number — a waveform request per row cannot afford to build a string to
    /// look one up.
    pub fn row_of_id(&self, id: u64) -> Option<Row> {
        self.row_by_id().get(&id).copied()
    }

    /// The playlist indices that contain a track, ordinary and intelligent.
    ///
    /// Folders are excluded: they hold playlists, not tracks. Intelligent
    /// playlists are tested one row at a time, so a track that matches their
    /// rule counts; the cost of a call is one pass over the playlists'
    /// member lists and one evaluation of each rule's conditions, never
    /// one whole-library evaluation per intelligent playlist.
    pub fn playlists_containing(&self, row: Row) -> Vec<usize> {
        let playlists = self.playlists();
        let today = crate::smart::Date::today();
        let mut out = Vec::new();
        for index in 0..playlists.len() {
            if playlists.is_folder(index) {
                continue;
            }
            let contains = if playlists.is_smart(index) {
                playlists
                    .smart_rule(index)
                    .is_some_and(|rule| rule.admits(self, row, &today))
            } else {
                playlists
                    .members
                    .get(index)
                    .is_some_and(|members| members.contains(&row))
            };
            if contains {
                out.push(index);
            }
        }
        out
    }

    /// The history session indices that contain a track.
    ///
    /// Folders (a year or a month) are excluded: they group sessions and hold
    /// no plays of their own. A session that played the track twice is listed
    /// once.
    pub fn histories_containing(&self, row: Row) -> Vec<usize> {
        let histories = self.histories();
        (0..histories.len())
            .filter(|&index| {
                !histories.is_folder(index)
                    && histories.members.get(index).is_some_and(|members| members.contains(&row))
            })
            .collect()
    }

    /// A track's cues, ordered by position.
    ///
    /// A copy, because the table is behind a lock and a track's cues are a
    /// handful of 16-byte values: copying them is cheaper than holding a
    /// guard across whatever the caller does next.
    pub fn cues_of(&self, row: Row) -> Vec<Cue> {
        self.cues.read().of(row).to_vec()
    }

    /// Reads the cue table. The guard is held only for the read.
    pub fn cues(&self) -> parking_lot::RwLockReadGuard<'_, Cues> {
        self.cues.read()
    }

    /// Swaps in one track's freshly-read cues, leaving every other track's
    /// and all the track columns alone.
    pub fn set_cues_of(&self, row: Row, cues: Vec<Cue>) {
        self.cues.write().replace(row, self.count, cues);
    }

    pub(crate) fn set_cues(&mut self, cues: Cues) {
        *self.cues.write() = cues;
    }

    /// The share-relative artwork path for a track's display id, if it has one.
    ///
    /// Backed by a map built on first use. Scanning `ids` instead would be
    /// 38,681 comparisons per row, and a screenful of rows each ask once.
    /// Built lazily so a session that never shows artwork never pays for it.
    pub fn artwork_path_of(&self, display_id: &str) -> Option<&str> {
        let wanted: u64 = display_id.parse().ok()?;
        let row = *self.row_by_id().get(&wanted)?;
        Some(self.artwork_path.get(row as usize))
    }

    /// Resolve for actual playback. A provider or local copy may have
    /// appeared or disappeared since this index was built.
    pub fn current_audio_path_of(&self, display_id: &str) -> Option<std::path::PathBuf> {
        if let Some(loose) = display_id.strip_prefix(folder::LOOSE_PREFIX) {
            return Some(std::path::PathBuf::from(loose));
        }
        self.row_of(display_id).map(|row| std::path::PathBuf::from(self.effective_path(row).into_owned()))
    }

    /// The absolute path of a track's audio, by its display id.
    ///
    /// `folder_path` is already absolute in the reference library — it is the
    /// file's own location, not a share-relative one like the artwork.
    ///
    /// A loose file's id — the Explorer's `file:` prefix on a path — answers
    /// with that path, so a deck can play a file the library does not hold
    /// through the same call it plays everything else with.
    pub fn audio_path_of<'a>(&'a self, display_id: &'a str) -> Option<&'a str> {
        if let Some(loose) = display_id.strip_prefix(folder::LOOSE_PREFIX) {
            return Some(loose);
        }
        let wanted: u64 = display_id.parse().ok()?;
        let row = *self.row_by_id().get(&wanted)?;
        Some(self.folder_path.get(row as usize))
    }

    /// Row index by track id, built once.
    fn row_by_id(&self) -> &HashMap<u64, Row> {
        self.by_id.get_or_init(|| {
            let mut map = HashMap::with_capacity(self.ids.len());
            for (row, id) in self.ids.iter().enumerate() {
                map.insert(*id, u32::try_from(row).unwrap_or(u32::MAX));
            }
            map
        })
    }

    /// The My Tag categories, for the filter bar's tag columns.
    pub fn my_tags(&self) -> &[TagCategory] {
        &self.my_tags
    }

    pub(crate) fn set_my_tags(&mut self, tags: Vec<TagCategory>) {
        self.my_tags = tags;
    }

    /// What the library calls track colour `id` (1 to 8): its own name, or
    /// the stock one where it has none. Empty for 0 (No Color) and anything
    /// outside the eight.
    #[must_use]
    pub fn color_name(&self, id: u32) -> &str {
        let Some(at) = usize::try_from(id).ok().and_then(|id| id.checked_sub(1)) else {
            return "";
        };
        match (self.color_names.get(at), rbl_db::COLOR_NAMES.get(at)) {
            (Some(own), _) if !own.is_empty() => own,
            (_, Some(stock)) => stock,
            _ => "",
        }
    }

    /// The eight colours' names, 1 to 8, as [`Library::color_name`] reads
    /// each.
    #[must_use]
    pub fn color_names(&self) -> [&str; 8] {
        std::array::from_fn(|at| self.color_name(u32::try_from(at + 1).unwrap_or(0)))
    }

    /// Replaces the colour names: a startup served from the snapshot reads
    /// them from the database, as [`read_color_names`] does.
    pub fn set_color_names(&mut self, names: [String; 8]) {
        self.color_names = names;
    }

    /// The My Tag ids on row `row`, as [`smart::my_tag_key`] reads them.
    #[must_use]
    pub fn my_tag_keys(&self, row: usize) -> &[i32] {
        let (Some(&start), Some(&end)) = (self.my_tag_bounds.get(row), self.my_tag_bounds.get(row + 1)) else {
            return &[];
        };
        self.my_tag_keys.get(start as usize..end as usize).unwrap_or_default()
    }

    /// Sets every track's My Tags from `(row, id)` pairs. A pair naming a
    /// row past the end is dropped.
    pub(crate) fn set_track_my_tags(&mut self, mut pairs: Vec<(Row, i32)>) {
        pairs.retain(|&(row, _)| (row as usize) < self.count);
        if pairs.is_empty() {
            self.my_tag_bounds = Vec::new();
            self.my_tag_keys = Vec::new();
            return;
        }
        pairs.sort_unstable();
        pairs.dedup();
        let mut bounds = Vec::with_capacity(self.count + 1);
        let mut keys = Vec::with_capacity(pairs.len());
        let mut next = pairs.iter().peekable();
        for row in 0..self.count {
            bounds.push(u32::try_from(keys.len()).unwrap_or(u32::MAX));
            while let Some(&&(r, key)) = next.peek() {
                if r as usize != row {
                    break;
                }
                keys.push(key);
                next.next();
            }
        }
        bounds.push(u32::try_from(keys.len()).unwrap_or(u32::MAX));
        self.my_tag_bounds = bounds;
        self.my_tag_keys = keys;
    }

    /// The raw columns behind [`my_tag_keys`](Self::my_tag_keys), for the
    /// snapshot.
    pub(crate) fn my_tag_parts(&self) -> (&[u32], &[i32]) {
        (&self.my_tag_bounds, &self.my_tag_keys)
    }

    /// Restores the columns [`my_tag_parts`](Self::my_tag_parts) gave.
    /// `false`, leaving the library untouched, when they do not describe
    /// this library's rows.
    pub(crate) fn set_my_tag_parts(&mut self, bounds: Vec<u32>, keys: Vec<i32>) -> bool {
        let valid = if bounds.is_empty() {
            keys.is_empty()
        } else {
            bounds.len() == self.count + 1
                && bounds.first() == Some(&0)
                && bounds.last().map(|&b| b as usize) == Some(keys.len())
                && bounds.windows(2).all(|w| w.first() <= w.get(1))
        };
        if !valid {
            return false;
        }
        self.my_tag_bounds = bounds;
        self.my_tag_keys = keys;
        true
    }

    /// Reads the playlist tree. The guard is held only for the read.
    pub fn playlists(&self) -> parking_lot::RwLockReadGuard<'_, Playlists> {
        self.playlists.read()
    }

    /// Swaps in a freshly-read playlist tree, leaving the track columns alone.
    pub fn set_playlists(&self, playlists: Playlists) {
        *self.playlists.write() = playlists;
    }

    /// Reads the history tree: sessions, and the folders they are filed under.
    pub fn histories(&self) -> parking_lot::RwLockReadGuard<'_, Playlists> {
        self.histories.read()
    }

    pub fn set_histories(&self, histories: Playlists) {
        *self.histories.write() = histories;
    }

    /// The Tag List's rows, in its order.
    pub fn tag_list(&self) -> Vec<Row> {
        self.tag_list.read().clone()
    }

    pub fn set_tag_list(&self, rows: Vec<Row>) {
        *self.tag_list.write() = rows;
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// The Analysis Lock: bit 0x80 of `djmdContent.Analysed`, which
    /// `analysed` keeps beside the 0/1 analysed mark (see [`analysed_byte`]).
    #[must_use]
    pub fn analysis_locked(&self, index: usize) -> bool {
        self.analysed.get(index).is_some_and(|&byte| byte & ANALYSIS_LOCK != 0)
    }

    /// The row's analysed mark alone, 0 or 1, without the lock bit.
    #[must_use]
    pub fn analysed_mark(&self, index: usize) -> u8 {
        self.analysed.get(index).copied().unwrap_or(0) & 1
    }

    /// Collection rows rekordbox has not analysed, in library order from row
    /// `from`: what Auto Analysis offers to analyse at launch.
    ///
    /// `djmdContent.Analysed` is 0 for these. A track with the analysis lock
    /// has bit 0x80 set there, so it never counts as unanalysed, and a row
    /// with no file path has nothing to analyse. The rows are yielded lazily
    /// so a caller paging through them reads each row once.
    pub fn unanalysed_rows(&self, from: Row) -> impl Iterator<Item = Row> + '_ {
        (from as usize..self.count)
            .filter(|&index| {
                self.analysed.get(index).copied() == Some(0) && !self.folder_path.get(index).is_empty()
            })
            .filter_map(|index| Row::try_from(index).ok())
    }

    #[inline]
    pub fn artist_name(&self, row: Row) -> &str {
        self.artists
            .name(self.artist.get(row as usize).copied().unwrap_or(NO_ID))
    }
    #[inline]
    pub fn album_name(&self, row: Row) -> &str {
        self.albums
            .name(self.album.get(row as usize).copied().unwrap_or(NO_ID))
    }
    #[inline]
    pub fn genre_name(&self, row: Row) -> &str {
        self.genres
            .name(self.genre.get(row as usize).copied().unwrap_or(NO_ID))
    }
    #[inline]
    pub fn label_name(&self, row: Row) -> &str {
        self.labels
            .name(self.label.get(row as usize).copied().unwrap_or(NO_ID))
    }
    #[inline]
    pub fn key_name(&self, row: Row) -> &str {
        self.keys
            .name(self.key.get(row as usize).copied().unwrap_or(NO_ID))
    }

    /// Approximate heap footprint, for the memory budget.
    pub fn heap_bytes(&self) -> usize {
        let vecs = self.ids.capacity() * 8
            + (self.artist.capacity()
                + self.album.capacity()
                + self.genre.capacity()
                + self.label.capacity()
                + self.key.capacity()
                + self.bpm_x100.capacity()
                + self.length_sec.capacity()
                + self.bitrate.capacity()
                + self.sample_rate.capacity()
                + self.track_number.capacity())
                * 4
            + self.file_size.capacity() * 8
            + (self.artist_ids.capacity()
                + self.album_ids.capacity()
                + self.genre_ids.capacity()
                + self.label_ids.capacity())
                * 4
            + (self.year.capacity()
                + self.play_count.capacity()
                + self.disc_no.capacity()
                + self.bit_depth.capacity())
                * 2
            + self.file_type.capacity()
            + self.publish.capacity()
            + self.rating.capacity()
            + self.color.capacity()
            + self.analysed.capacity();
        let strings = self.title.heap_bytes()
            + self.title_folded.heap_bytes()
            + self.comment.heap_bytes()
            + self.folder_path.heap_bytes()
            + self.file_name.heap_bytes()
            + self.analysis_path.heap_bytes()
            + self.artwork_path.heap_bytes()
            + self.date_added.heap_bytes()
            + self.release_date.heap_bytes()
            + self.date_created.heap_bytes()
            + self.lyricist.heap_bytes()
            + self.message.heap_bytes()
            + self.search.heap_bytes()
            + self
                .search_extra
                .iter()
                .map(StrColumn::heap_bytes)
                .sum::<usize>();
        let interners = self.artists.heap_bytes()
            + self.albums.heap_bytes()
            + self.genres.heap_bytes()
            + self.labels.heap_bytes()
            + self.keys.heap_bytes();
        let ranks: usize = self.ranks.iter().map(|r| r.capacity() * 4).sum();
        let cues = {
            let table = self.cues();
            table.cues.capacity() * std::mem::size_of::<Cue>() + table.index.capacity() * 4
        };
        let tags: usize = self
            .my_tags
            .iter()
            .map(|c| c.name.capacity() + c.tags.iter().map(String::capacity).sum::<usize>())
            .sum::<usize>()
            + self.my_tag_bounds.capacity() * 4
            + self.my_tag_keys.capacity() * 4;
        let playlists = self.playlists().ids.capacity() * 8
            + self.playlists().names.heap_bytes()
            + self.playlists().smart.heap_bytes()
            + self.playlists().attribute.capacity()
            + self
                .playlists()
                .members
                .iter()
                .map(|m| m.capacity() * 4)
                .sum::<usize>();
        vecs + strings + interners + ranks + cues + tags + playlists
    }
}
