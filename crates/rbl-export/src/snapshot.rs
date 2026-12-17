//! Semantic snapshots, shared by conflict detection and cross-format verification.
//! Settings and encryption/page counters deliberately do not participate.
use crate::{ExportError, Manifest, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

mod track_ids;
mod history_merge;
pub(crate) use track_ids::{
    checked_equivalent_track_ids, conflicting_owners, same_playlist_projection, same_track_projection,
};

enum TrackProjection {
    FirstSync(u64),
    Managed(u64),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Track {
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub album: String,
    #[serde(default)]
    pub genre: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub key: String,
    pub id: u32,
    pub title: String,
    pub path: String,
    pub analysis: String,
    pub bpm: u32,
    pub rating: u32,
    pub color: u32,
    pub comment: String,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Playlist {
    pub id: u32,
    pub parent: u32,
    pub name: String,
    pub folder: bool,
    pub sequence: u32,
    pub tracks: Vec<u32>,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Library {
    pub tracks: Vec<Track>,
    pub playlists: Vec<Playlist>,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct History {
    pub id: i64,
    pub parent: i64,
    pub name: String,
    pub folder: bool,
    pub sequence: i64,
    pub tracks: Vec<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryFormat {
    OneLibrary,
    DeviceLibrary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryPlay {
    pub ordinal: Option<i64>,
    pub content_id: u32,
}

/// The session ID and play positions read from a single database. These
/// values describe this snapshot and may be reused by a player later.
#[derive(Debug, PartialEq, Eq)]
pub struct HistorySource {
    pub format: HistoryFormat,
    pub session_id: i64,
    pub plays: Vec<HistoryPlay>,
}

impl HistorySource {
    /// The ordinal rewrite witness is only needed for an observed sparse stream.
    #[must_use]
    pub fn is_sparse(&self) -> bool {
        self.format == HistoryFormat::OneLibrary && self.has_ordered_ordinals()
            && self.plays.iter().enumerate().any(|(index, play)| {
                i64::try_from(index + 1).ok() != play.ordinal
            })
    }

    #[must_use]
    pub fn has_ordered_ordinals(&self) -> bool {
        self.plays.iter().all(|play| play.ordinal.is_some_and(|n| n >= 0))
            && self.plays.windows(2).all(|pair| pair[0].ordinal < pair[1].ordinal)
    }
}

/// One merged history with the on-media evidence retained. `source` supplies
/// the merged order. `aliases` records the name-and-track grouping for this
/// snapshot only. `history.id` may differ from `session_id` after a collision.
#[derive(Debug, PartialEq, Eq)]
pub struct HistoryImport {
    pub history: History,
    pub source: HistorySource,
    pub aliases: Vec<HistorySource>,
}

struct ReadHistory {
    history: History,
    sources: Vec<HistorySource>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) struct Recommendation {
    pub(crate) first: u32,
    pub(crate) second: u32,
    pub(crate) rating: Option<i64>,
    pub(crate) created: Option<i64>,
}

impl Recommendation {
    pub(crate) fn remap(self, ids: &BTreeMap<u32, u32>) -> Option<Self> {
        Some(Self { first: *ids.get(&self.first)?, second: *ids.get(&self.second)?, ..self })
    }
}

impl ReadHistory {
    fn new(mut history: History, format: HistoryFormat, plays: Vec<HistoryPlay>, preserve_sources: bool) -> Self {
        history.tracks = plays.iter().map(|play| play.content_id).collect();
        let sources = if preserve_sources {
            vec![HistorySource { format, session_id: history.id, plays }]
        } else {
            Vec::new()
        };
        Self { history, sources }
    }
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub legacy: Option<Library>,
    pub one: Option<Library>,
    pub identity: BTreeMap<u32, (u64, u64)>,
    /// Read from live Device Library rows for the first-sync overwrite check.
    #[serde(skip)]
    pub legacy_identity: BTreeMap<u32, (u64, u64)>,
    /// Only set on a first-sync view. Other readers see the raw catalog IDs.
    #[serde(skip)]
    pub(crate) legacy_track_ids: BTreeMap<u32, u32>,
    pub history: Vec<History>,
    #[serde(default)]
    pub legacy_history: Vec<History>,
    pub cues: Vec<String>,
    #[serde(default)]
    pub my_tags: Vec<crate::SourceMyTag>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) my_tag_owner: Option<u32>,
    #[serde(default)]
    pub tag_memberships: BTreeMap<u32, Vec<u64>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) recommendations: Vec<Recommendation>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) playlist_artwork: BTreeMap<u32, Option<String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) album_artwork_by_track: BTreeMap<u32, Option<String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) covered_album_ids: BTreeMap<u32, i64>,
    #[serde(default, skip_serializing_if = "HotCueBanks::is_empty")]
    pub(crate) hot_cue_banks: HotCueBanks,
    /// "Background Color : Device Library": byte 9 of `export.pdb`'s
    /// `property` row, 0 when the stick has no such row.
    #[serde(default)]
    pub legacy_background: u8,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct HotCueBanks {
    pub(crate) banks: Vec<HotCueBank>,
    pub(crate) members: Vec<HotCueBankMember>,
    #[serde(default)]
    pub(crate) cues: Vec<CatalogCue>,
    #[serde(default)]
    cue_values: BTreeMap<i64, BankCueValues>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct BankCueValues {
    kind: Option<i64>,
    start: Option<i64>,
    end: i64,
    color: i64,
    comment: String,
    active_loop: i64,
    numerator: i64,
    denominator: i64,
}

impl BankCueValues {
    fn matches(&self, cue: &rbl_anlz::cues::ExportCue) -> bool {
        self.kind == Some(i64::from(cue.kind))
            && self.start == Some(i64::from(cue.time_ms) * 1000)
            && self.end == cue.loop_time_ms.map_or(-1, |end| i64::from(end) * 1000)
            && self.color == i64::from(cue.color_code)
            && self.comment == cue.comment
            && self.active_loop == i64::from(cue.active_loop)
            && self.numerator == i64::from(cue.loop_numerator)
            && self.denominator == i64::from(cue.loop_denominator)
    }
}

#[derive(Default)]
pub(crate) struct BankCueRetention {
    pub(crate) native_ids: BTreeSet<i64>,
    pub(crate) matched_input: BTreeSet<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct HotCueBank {
    pub(crate) id: u32,
    pub(crate) position: Option<i64>,
    pub(crate) name: Option<String>,
    pub(crate) artwork: HotCueBankArtwork,
    pub(crate) attribute: Option<i64>,
    pub(crate) parent: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum HotCueBankArtwork {
    Absent,
    Unassigned(i64),
    Missing,
    Path(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct HotCueBankMember {
    pub(crate) bank: u32,
    pub(crate) cue: i64,
    pub(crate) position: Option<i64>,
    pub(crate) track: Option<u32>,
}

impl HotCueBanks {
    pub(crate) fn is_empty(&self) -> bool {
        self.banks.is_empty() && self.members.is_empty()
    }

    pub(crate) fn retained_tracks(&self) -> Result<BTreeSet<u32>> {
        let banks: BTreeSet<_> = self.banks.iter().map(|bank| bank.id).collect();
        self.members.iter().map(|member| {
            member.track.filter(|_| banks.contains(&member.bank)).ok_or_else(|| {
                ExportError::Conflict("OneLibrary has Hot Cue Banks with missing cue references. The USB was left as it was.".into())
            })
        }).collect()
    }

    pub(crate) fn protect(&self, tracks: &[crate::SourceTrack], ids: &[u32]) -> Result<()> {
        let referenced = self.retained_tracks()?;
        if referenced.is_empty() { return Ok(()); }
        let retained: BTreeMap<_, _> = tracks.iter().zip(ids).filter_map(|(track, &id)| {
            track.device.as_ref().filter(|device| device.id == id)?;
            Some((id, track.cues.as_deref()))
        }).collect();
        for id in referenced {
            let replacement = retained.get(&id).ok_or_else(|| hot_cue_bank_conflict(id))?;
            if let Some(cues) = replacement {
                self.retain_matching_cues(id, cues)?;
            }
        }
        Ok(())
    }

    /// Match each distinct referenced cue exactly once. Bank slots may
    /// repeat the same cue, but an ambiguous Collection match is unsafe.
    pub(crate) fn retain_matching_cues(&self, track: u32, incoming: &[rbl_anlz::cues::ExportCue]) -> Result<BankCueRetention> {
        let native_ids: BTreeSet<_> = self.members.iter().filter(|member| member.track == Some(track))
            .map(|member| member.cue).collect();
        let mut matched_input = BTreeSet::new();
        for id in &native_ids {
            let native = self.cue_values.get(id).ok_or_else(|| hot_cue_bank_conflict(track))?;
            let mut candidates = incoming.iter().enumerate().filter(|(_, cue)| native.matches(cue));
            let Some((index, _)) = candidates.next() else { return Err(hot_cue_bank_conflict(track)); };
            if candidates.next().is_some() || !matched_input.insert(index) {
                return Err(hot_cue_bank_conflict(track));
            }
        }
        Ok(BankCueRetention { native_ids, matched_input })
    }
}

pub(crate) fn hot_cue_bank_conflict(track: u32) -> ExportError {
    ExportError::Conflict(format!(
        "This export would remove or replace cues used by OneLibrary Hot Cue Banks on track {track}. The USB was left as it was."
    ))
}
/// Every query in this file reads the device, so a failure is a read failure.
fn sql(e: impl std::fmt::Display) -> ExportError {
    ExportError::OneLibraryRead(e.to_string())
}

/// Ordinals belong to a logical read, not to the entire database. Keep rejected
/// values and arbitrary SQLite error text out of the additional diagnostic.
fn log_read_error(query: &'static str, error: &rusqlite::Error) {
    let (column_index, error_kind) = match error {
        rusqlite::Error::IntegralValueOutOfRange(index, _) => (Some(*index), "integer-out-of-range"),
        rusqlite::Error::InvalidColumnType(index, _, _) => (Some(*index), "invalid-column-type"),
        rusqlite::Error::FromSqlConversionFailure(index, _, _) => (Some(*index), "conversion"),
        rusqlite::Error::InvalidColumnIndex(index) => (Some(*index), "column-index"),
        _ => (None, "query"),
    };
    let column_index = column_index.filter(|index| *index != usize::MAX);
    tracing::warn!(read_group = query, ?column_index, error_kind, "OneLibrary snapshot read failed");
}

fn read_error(query: &'static str, error: rusqlite::Error) -> ExportError {
    log_read_error(query, &error);
    sql(error)
}

/// An `exportLibrary.db` integer column read as the unsigned type this crate
/// writes. SQLite columns are untyped, so a stick can hold a negative or
/// oversized value that rusqlite refuses to read as unsigned ("Integer -1 out
/// of range at index N", #787), which stopped the whole sync before it changed
/// anything. Treat such a value as unknown (zero), like [`release_year`].
pub(crate) fn unsigned_or_zero<T: TryFrom<i64> + Default>(value: i64) -> T {
    T::try_from(value).unwrap_or_default()
}

/// Stars, 0 to 5, from a `OneLibrary` `content.rating`.
///
/// rekordbox writes the stars themselves [OBS: a rekordbox 7 stick, ratings
/// 1 to 5 in `exportLibrary.db` equal to the same tracks' `export.pdb`
/// ratings]. rbxport has written them as multiples of 51, the scale of the
/// collection XML. No rekordbox value is above 5 and no rbxport value is a
/// non-zero one at or below it, so both read back to the same stars. Read
/// on rbxport's scale alone, every rekordbox rating was 0, the stick's two
/// databases disagreed, and its first sync from here was refused (#284).
pub(crate) fn onelibrary_stars(raw: i64) -> u8 {
    let stars = if raw > 5 { raw / 51 } else { raw };
    u8::try_from(stars.clamp(0, 5)).unwrap_or(0)
}
impl Snapshot {
    pub fn read(root: &Path) -> Result<Self> {
        Self::read_at(root, crate::export_root_name(root)?)
    }
    pub fn read_at(root: &Path, name: &str) -> Result<Self> {
        Self::read_snapshot(root, name, None, None)
    }

    /// The independent catalogs on an unmanaged device may have allocated
    /// different numeric track IDs. The first export needs one namespace.
    pub(crate) fn read_for_first_sync(root: &Path, db_id: u64) -> Result<Self> {
        Self::read_snapshot(root, crate::export_root_name(root)?, Some(TrackProjection::FirstSync(db_id)), None)
    }

    pub(crate) fn read_for_history_export(root: &Path, baseline: &Self) -> Result<Self> {
        Self::read_snapshot(root, crate::export_root_name(root)?, None, Some(baseline))
    }

    /// Read the catalogs in the same namespace for both planning and export.
    /// Any remapping of the saved generation stays in memory.
    pub(crate) fn read_for_export(
        root: &Path, previous: Option<&mut Manifest>, db_id: u64, generation_matches: bool,
        pre_sync_core: bool, requested_ratings: &BTreeMap<u64, u8>,
    ) -> Result<Self> {
        let Some(previous) = previous else {
            return if pre_sync_core {
                Self::read_for_first_sync(root, db_id)
            } else {
                Self::read_snapshot(root, crate::export_root_name(root)?, Some(TrackProjection::Managed(db_id)), None)
            };
        };
        let history = pre_sync_core && previous.history_epoch(db_id).is_some();
        if generation_matches {
            return previous.baseline.clone().filter(|baseline| baseline.one.is_none() || baseline.my_tag_owner.is_some())
                .map_or_else(|| Self::read(root), Ok);
        }
        let mut before = match previous.baseline.as_ref() {
            Some(baseline) if history => Self::read_for_history_export(root, baseline)?,
            _ => Self::read(root)?,
        };
        if pre_sync_core {
            track_ids::normalize_owned_audio_paths(&mut before, root, previous, db_id)?;
            before.adopt_paired_track_ids(root, previous, db_id, history, requested_ratings)?;
        }
        Ok(before)
    }

    /// Adopt the already reconciled pair's `OneLibrary` track namespace for
    /// publishing a new export. Translate the previous receipt in memory
    /// only so normal retention and conflict checks still use its contents.
    pub(crate) fn adopt_paired_track_ids(
        &mut self, root: &Path, previous: &mut Manifest, db_id: u64, history: bool, requested_ratings: &BTreeMap<u64, u8>,
    ) -> Result<()> {
        let (Some(legacy), Some(one), Some(baseline)) = (&self.legacy, &self.one, &previous.baseline) else { return Ok(()); };
        if legacy.tracks.len() != one.tracks.len() {
            return Ok(());
        }
        let same_player_ids = legacy.tracks.iter().zip(&one.tracks).all(|(classic, one)| classic.id == one.id);
        if same_player_ids && baseline.one.as_ref().is_some_and(|old| {
            old.tracks.len() == one.tracks.len() && old.tracks.iter().zip(&one.tracks)
                .all(|(old, current)| old.id == current.id && old.path == current.path)
        }) {
            return Ok(());
        }
        let mut receipt_ids = track_ids::owned_receipt_track_ids(self, previous, db_id)?;
        if same_player_ids && receipt_ids.iter().all(|(old, current)| old == current) {
            return Ok(());
        }
        // Identify owned recordings from all three copies. Compare their
        // original rows after aligning IDs so metadata edits reach the
        // ordinary export conflict checks.
        let owned_audio: BTreeSet<_> = previous.tracks.iter().filter(|entry| {
            previous.db_id == db_id && previous.generation.is_some()
                && entry.preserved == Some(false)
                && requested_ratings.contains_key(&entry.library_id)
                && baseline.identity.get(&entry.export_id) == Some(&(db_id, entry.library_id))
        }).map(|entry| (entry.library_id, entry.audio.trim_start_matches('/'))).collect();
        let owned_recording = |classic: &Track, plus: &Track| {
            classic.path == plus.path && classic.analysis == plus.analysis
                && self.legacy_identity.get(&classic.id).is_some_and(|owner| {
                    owner.0 == db_id && self.identity.get(&plus.id) == Some(owner)
                        && owned_audio.contains(&(owner.1, classic.path.trim_start_matches('/')))
                })
        };
        let Some(ids) = track_ids::pair_track_ids(
            legacy, one, &self.legacy_identity, &self.identity, owned_recording,
        ) else { return Ok(()); };
        if !same_playlist_projection(&legacy.playlists, &one.playlists, &ids) {
            return Ok(());
        }
        let paths: BTreeMap<_, _> = legacy.tracks.iter().map(|track| (track.id, track.path.trim_start_matches('/'))).collect();
        for entry in &previous.tracks {
            if !receipt_ids.contains_key(&entry.export_id)
                && ids.contains_key(&entry.export_id)
                && paths.get(&entry.export_id) != Some(&entry.audio.trim_start_matches('/'))
            {
                return Err(track_ids::unmatched_receipt_ids());
            }
        }
        // A receipt with a verified owner/path match takes precedence over
        // the current classic IDs, which may already have been reused.
        for (&classic, &plus) in &ids {
            receipt_ids.entry(classic).or_insert(plus);
        }
        let id = |old: u32| receipt_ids.get(&old).copied().unwrap_or(old);
        let known = |library: &Library| {
            library.tracks.iter().map(|track| id(track.id)).collect::<BTreeSet<_>>().len() == library.tracks.len()
        };
        if !baseline.legacy.iter().chain(&baseline.one).all(known) {
            return Err(track_ids::unmatched_receipt_ids());
        }
        let mut old = baseline.clone();
        for catalog in old.legacy.iter_mut().chain(&mut old.one) {
            for track in &mut catalog.tracks {
                track.id = id(track.id);
            }
            for member in catalog.playlists.iter_mut().flat_map(|playlist| &mut playlist.tracks) {
                *member = id(*member);
            }
            catalog.normalize();
        }
        for member in old.history.iter_mut().chain(&mut old.legacy_history).flat_map(|session| &mut session.tracks) {
            *member = id(*member);
        }
        old.identity = old.identity.into_iter().map(|(track, owner)| (id(track), owner)).collect();
        old.legacy_identity = old.legacy_identity.into_iter().map(|(track, owner)| (id(track), owner)).collect();
        old.tag_memberships = old.tag_memberships.into_iter().map(|(track, tags)| (id(track), tags)).collect();
        // Current cues are read from OneLibrary in their actual namespace. An
        // old fingerprint may fail to pair after re-ID, which keeps the
        // conservative existing check for a cue that would be lost.
        let mut aligned = Self::read_snapshot(root, crate::export_root_name(root)?, Some(TrackProjection::Managed(db_id)), history.then_some(&old))?;
        track_ids::normalize_owned_audio_paths(&mut aligned, root, previous, db_id)?;
        if ids.iter().any(|(&classic, &one)| aligned.legacy_track_id(classic) != one) {
            return Err(ExportError::Conflict("The USB's track identity changed during export. Nothing was changed.".into()));
        }
        for track in &mut previous.tracks {
            track.export_id = id(track.export_id);
        }
        previous.baseline = Some(old);
        *self = aligned;
        Ok(())
    }

    pub(crate) fn read_staged(root: &Path, name: &str) -> Result<(Self, Vec<History>)> {
        let mut one = Vec::new();
        let (mut snapshot, histories) = Self::read_with_history(root, name, false, None, None, Some(&mut one))?;
        snapshot.history = histories.into_iter().map(|entry| entry.history).collect();
        Ok((snapshot, one))
    }

    fn read_snapshot(root: &Path, name: &str, projection: Option<TrackProjection>, history_baseline: Option<&Self>) -> Result<Self> {
        let (mut snapshot, histories) = Self::read_with_history(root, name, false, projection, history_baseline, None)?;
        snapshot.history = histories.into_iter().map(|entry| entry.history).collect();
        Ok(snapshot)
    }

    pub fn read_history_import(root: &Path) -> Result<Vec<HistoryImport>> {
        Self::read_history_import_with_snapshot(root).map(|(_, sessions)| sessions)
    }

    /// Read the unmerged track catalogs and history source records together.
    /// Histories are returned separately; the snapshot supplies each format's
    /// track rows and master identities without borrowing its sibling's IDs.
    pub fn read_history_import_with_snapshot(root: &Path) -> Result<(Self, Vec<HistoryImport>)> {
        Self::read_history_import_at(root, crate::export_root_name(root)?)
    }

    pub(crate) fn read_history_import_at(root: &Path, name: &str) -> Result<(Self, Vec<HistoryImport>)> {
        let (snapshot, histories) = Self::read_with_history(root, name, true, None, None, None)?;
        let sessions = histories.into_iter().filter(|entry| !entry.history.folder).filter_map(|entry| {
            let mut sources = entry.sources.into_iter();
            Some(HistoryImport { history: entry.history, source: sources.next()?, aliases: sources.collect() })
        }).collect();
        Ok((snapshot, sessions))
    }

    fn read_with_history(
        root: &Path, name: &str, preserve_sources: bool, projection: Option<TrackProjection>,
        history_baseline: Option<&Self>, raw_one_history: Option<&mut Vec<History>>,
    ) -> Result<(Self, Vec<ReadHistory>)> {
        let dir = root.join(name).join("rekordbox");
        let mut out = Self::default();
        let mut legacy_history = Vec::new();
        let mut history = Vec::new();
        let pdb = dir.join("export.pdb");
        if pdb.exists() {
            read_legacy_into(&mut out, &pdb, &mut legacy_history, preserve_sources)?;
        }
        let one = dir.join("exportLibrary.db");
        if one.exists() {
            read_one_into(&mut out, &one, &mut history, preserve_sources)?;
        }
        if let Some(raw) = raw_one_history {
            raw.extend(history.iter().map(|entry| entry.history.clone()));
        }
        if !preserve_sources {
            out.legacy_history = legacy_history.iter().map(|entry| entry.history.clone()).collect();
        }
        if let Some(projection) = projection {
            let db_id = match projection {
                TrackProjection::FirstSync(db_id) => {
                    track_ids::normalize_first_sync_audio_paths(&mut out, root)?;
                    db_id
                }
                TrackProjection::Managed(db_id) => db_id,
            };
            track_ids::align(&mut out, root, db_id, &mut legacy_history, &history)?;
        }
        let agreed = if history_baseline.is_none() && !preserve_sources { sync_core_history_baseline(&dir) } else { None };
        let baseline = history_baseline.map(history_merge::Baseline::Receipt)
            .or_else(|| agreed.as_ref().map(history_merge::Baseline::Agreed));
        let history = history_merge::merge(&out, baseline, history, legacy_history, preserve_sources)?;
        Ok((out, history))
    }

    pub(crate) fn legacy_track_id(&self, raw: u32) -> u32 {
        self.legacy_track_ids.get(&raw).copied().unwrap_or(raw)
    }
    pub fn merged_library(&self) -> Option<Library> {
        self.merged_library_above(0)
    }

    /// [`Self::merged_library`], where a playlist only `export.pdb` holds
    /// whose id `exportLibrary.db` gives another playlist is carried under
    /// an id above `floor` as well as above every id either library uses
    /// (see [`legacy_playlist_ids`]). `floor` keeps it clear of ids an
    /// earlier export recorded for playlists the stick no longer holds.
    pub fn merged_library_above(&self, floor: u32) -> Option<Library> {
        let mut library = self.one.as_ref().or(self.legacy.as_ref())?.clone();
        if let Some(legacy) = &self.legacy {
            let mut tracks: BTreeSet<_> = library.tracks.iter().map(|t| t.id).collect();
            let mut playlists: BTreeSet<_> = library.playlists.iter().map(|p| p.id).collect();
            for track in &legacy.tracks {
                if tracks.insert(track.id) {
                    library.tracks.push(track.clone());
                }
            }
            if let Some(one) = &self.one {
                let ids = legacy_playlist_ids(legacy, one, floor);
                let id = |legacy_id: u32| ids.get(&legacy_id).copied().unwrap_or(legacy_id);
                for playlist in &legacy.playlists {
                    let merged = id(playlist.id);
                    if playlists.insert(merged) {
                        library.playlists.push(Playlist {
                            id: merged,
                            parent: if playlist.parent == 0 { 0 } else { id(playlist.parent) },
                            ..playlist.clone()
                        });
                    }
                }
            }
        }
        library.normalize();
        Some(library)
    }

    pub fn check_baseline(&self, previous: Option<&Manifest>, db_id: u64) -> Result<()> {
        self.check_baseline_except(previous, db_id, &Rewritten::default())
    }

    /// [`Self::check_baseline`], leaving out the stick's rows this sync
    /// writes afresh from the library.
    ///
    /// On a stick never synced from here there is no record of which of its
    /// two databases is right, so a track or playlist they describe
    /// differently stops the sync: carrying one version would silently drop
    /// the other. A row the selection rewrites is the exception when both
    /// formats refer to the same recording. It ends up in both databases as
    /// the library has it, as rekordbox's export overwrites a track it holds
    /// (`DatabaseMediator::overwrite_export`, #331).
    pub fn check_baseline_except(&self, previous: Option<&Manifest>, db_id: u64, rewritten: &Rewritten) -> Result<()> {
        self.check_baseline_except_at(previous, db_id, rewritten, None)
    }

    pub(crate) fn check_baseline_except_at(
        &self, previous: Option<&Manifest>, db_id: u64, rewritten: &Rewritten, destination: Option<&Path>,
    ) -> Result<()> {
        if previous.and_then(|m| m.baseline.as_ref()).is_none() {
            if let (Some(a), Some(b)) = (&self.legacy, &self.one) {
                match first_difference(a, b, rewritten, |legacy, one| self.track_identity_conflict(legacy, one, destination)) {
                    Some(Difference::TrackIdentity(id, detail)) => return Err(ExportError::Conflict(format!("The USB's two libraries, export.pdb and exportLibrary.db, {detail} for track ID {id}, so this first sync stopped before changing anything. Reconcile the two device libraries in rekordbox before syncing again."))),
                    Some(Difference::Track(detail)) => return Err(ExportError::Conflict(format!("The USB's two libraries, export.pdb and exportLibrary.db, differ on {detail}, so this first sync stopped before changing anything. Include that track in this sync if it is in your library, or delete it from the USB in rekordbox, then sync again."))),
                    Some(Difference::Playlist(detail)) => return Err(ExportError::Conflict(format!("The USB's two libraries, export.pdb and exportLibrary.db, differ on {detail}, so this first sync stopped before changing anything. Delete that playlist from the USB in rekordbox, then sync again."))),
                    None => {}
                }
            }
        }
        if let Some(previous) = previous {
            if let Some(baseline) = &previous.baseline {
                let changed = self.identity.iter().find_map(|(id, owner)| {
                    baseline.identity.get(id).filter(|old| *old != owner).map(|old| (*id, old, owner))
                });
                if let Some((track_id, old, owner)) = changed {
                    // The refusal text is a translation key, so the cause goes to
                    // the log: which USB track, and whether its owner IDs were
                    // blanked or now name another recording (#720).
                    let change = track_ids::owner_change(*old, *owner);
                    tracing::warn!(track_id, change, "USB track identity changed since the last sync");
                    return Err(ExportError::Conflict("rekordbox changed the device track identities. Reconcile this device before reusing its previous selection.".into()));
                }
            }
            if previous.db_id != db_id
                && (!previous.tracks.is_empty() || !previous.playlists.is_empty())
            {
                // The refusal text is a translation key, so which owner the
                // stick names goes to the log (#842).
                tracing::warn!(
                    check = "manifest_owner_differs_from_selected_master",
                    detail = %ownership_detail(previous, db_id),
                    "USB refused: its RBXport manifest belongs to another master library"
                );
                return Err(ExportError::Conflict("This USB belongs to a different or older unverified master library. Import its contents in rekordbox before changing its ownership.".into()));
            }
        }
        Ok(())
    }
    fn track_identity_conflict(&self, legacy: &Track, one: &Track, destination: Option<&Path>) -> Option<&'static str> {
        let owners = self.legacy_identity.get(&legacy.id).zip(self.identity.get(&one.id));
        if owners.is_some_and(|(&legacy, &one)| track_ids::conflicting_owners(legacy, one)) {
            return Some("record conflicting master IDs");
        }

        let legacy_path = legacy.path.trim_start_matches('/');
        let one_path = one.path.trim_start_matches('/');
        if legacy_path.is_empty() || one_path.is_empty() || legacy_path == one_path {
            return None;
        }
        // Missing files and path or identity errors only leave the comparison
        // unknown. They do not invalidate a track the collection can rewrite.
        let root = destination?;
        let legacy_file = crate::checked_under(root, legacy_path).ok()?;
        let one_file = crate::checked_under(root, one_path).ok()?;
        if legacy_file.is_file() && one_file.is_file()
            && rbl_core::durable::same_root(&legacy_file, &one_file).is_ok_and(|same| !same)
        {
            Some("point to different audio paths")
        } else {
            None
        }
    }

    pub fn check_changes(&self, previous: Option<&Manifest>, next: &Self) -> Result<()> {
        self.check_changes_except(previous, next, &BTreeSet::new())
    }

    /// [`Self::check_changes`], leaving out the playlists, by device id,
    /// that the sync rewrites on purpose although the stick added entries
    /// to them (`reconcile::Prepared::device_additions`, #429).
    pub fn check_changes_except(&self, previous: Option<&Manifest>, next: &Self, device_additions: &BTreeSet<u32>) -> Result<()> {
        self.check_changes_with_ratings(previous, next, device_additions, &BTreeMap::new())
    }

    pub(crate) fn check_changes_with_ratings(
        &self, previous: Option<&Manifest>, next: &Self, device_additions: &BTreeSet<u32>,
        ratings: &BTreeMap<u32, crate::rating_sync::Rating>,
    ) -> Result<()> {
        for (label, current, target, baseline) in [
            (
                "Device Library",
                &self.legacy,
                &next.legacy,
                previous
                    .and_then(|m| m.baseline.as_ref())
                    .and_then(|s| s.legacy.as_ref()),
            ),
            (
                "OneLibrary",
                &self.one,
                &next.one,
                previous
                    .and_then(|m| m.baseline.as_ref())
                    .and_then(|s| s.one.as_ref()),
            ),
        ] {
            if let Some(current) = current {
                let Some(target) = target else {
                    return Err(ExportError::Conflict(format!("Missing {label} output")));
                };
                check_database_changes(label, current, target, baseline, device_additions, ratings)?;
            }
        }
        if let Some(baseline) = previous.and_then(|m| m.baseline.as_ref()) {
            for tag in &self.my_tags {
                if baseline
                    .my_tags
                    .iter()
                    .find(|t| t.id == tag.id)
                    .is_some_and(|old| old != tag && !renumbered_only(old, tag, &baseline.my_tags, &self.my_tags))
                    && !next.my_tags.contains(tag)
                {
                    return Err(ExportError::Conflict(format!(
                        "My Tag '{name}' changed on the USB",
                        name = tag.name
                    )));
                }
            }
            for (id, tags) in &self.tag_memberships {
                if baseline.tag_memberships.get(id) != Some(tags)
                    && next.tag_memberships.get(id) != Some(tags)
                {
                    return Err(ExportError::Conflict(format!(
                        "My Tags changed on USB track {id}"
                    )));
                }
            }
            // A track whose last tag was taken off on the stick has no entry
            // left. Only OneLibrary is read for these, so without it their
            // absence says nothing.
            if self.one.is_some() {
                if let Some(id) = baseline.tag_memberships.keys()
                    .find(|id| !self.tag_memberships.contains_key(id) && next.tag_memberships.contains_key(id))
                {
                    return Err(ExportError::Conflict(format!(
                        "My Tags changed on USB track {id}"
                    )));
                }
            }
        }
        let kept: BTreeSet<u32> = next.one.iter().flat_map(|l| &l.tracks).map(|t| t.id).collect();
        self.check_removed_cues(previous, &kept, &next.cues)
    }

    /// Stops a sync that would take a track off the stick while it holds a
    /// cue row a player added or changed since the last sync.
    ///
    /// An export goes from the computer to the USB, so the library's cues
    /// win for every track it leaves on the stick: a cue row a player added
    /// or edited there is replaced on purpose (#439, #522). A track the sync
    /// takes off the stick is different: nothing replaces its row, so the
    /// cue would be gone from both sides. `kept` holds the stick content ids
    /// the sync leaves on the USB; `written` the cue rows it writes (empty
    /// before anything is written). The way out has to work without this
    /// record changing: neither rbx's import nor rekordbox's touches it, so
    /// the message names the track and asks to keep it or delete it on
    /// purpose.
    pub fn check_removed_cues(&self, previous: Option<&Manifest>, kept: &BTreeSet<u32>, written: &[String]) -> Result<()> {
        let Some(baseline) = previous.and_then(|m| m.baseline.as_ref()) else { return Ok(()) };
        // A row of an unknown shape cannot be placed on a kept track, so it
        // counts as lost.
        let lost = self.cues.iter().filter(|row| !baseline.cues.contains(row) && !written.contains(row))
            .map(|row| cue_content(row))
            .find(|id| !id.is_some_and(|id| kept.contains(&id)));
        let Some(id) = lost else { return Ok(()) };
        let title = id.and_then(|id| self.one.iter().flat_map(|l| &l.tracks).find(|t| t.id == id))
            .map_or_else(|| format!("USB track {}", id.unwrap_or_default()), |t| t.title.clone());
        Err(ExportError::Conflict(format!("'{title}' has cue points added or changed on a player, and this sync would take it off the USB. Keep a playlist that holds it in the sync, or delete the track from the USB in rekordbox, then sync again.")))
    }
    pub fn check_retained_history(&self, next: &Self) -> Result<()> {
        let tracks = next.one.as_ref().map(|l| &l.tracks);
        if self
            .history
            .iter()
            .flat_map(|h| &h.tracks)
            .any(|id| !tracks.is_some_and(|t| t.iter().any(|t| t.id == *id)))
        {
            return Err(ExportError::Conflict("A track being removed is still referenced by USB history. Import and clear that history in rekordbox first.".into()));
        }
        Ok(())
    }

    /// Verify both physical history projections, including every occurrence.
    pub(crate) fn verify_history_publication(&self, next: &Self, raw_one: &[History]) -> Result<()> {
        self.check_retained_history(next)?;
        let mut expected: Vec<_> = self.history.iter().filter(|history| !history.folder)
            .map(|history| (history.id, history.name.as_str(), history.tracks.as_slice())).collect();
        let mut classic: Vec<_> = next.legacy_history.iter()
            .map(|history| (history.id, history.name.as_str(), history.tracks.as_slice())).collect();
        expected.sort_unstable();
        classic.sort_unstable();
        if classic != expected || raw_one != self.history {
            return Err(ExportError::Conflict("Play history did not read back as planned in both player catalogs.".into()));
        }
        Ok(())
    }
}
/// The sibling group a My Tag is positioned in: the root categories, or the
/// tags under one category.
fn tag_group(tag: &crate::SourceMyTag) -> u64 {
    if tag.attribute == 1 {
        0
    } else {
        tag.parent
    }
}

fn group_min(tags: &[crate::SourceMyTag], group: u64) -> Option<u32> {
    tags.iter()
        .filter(|t| tag_group(t) == group)
        .map(|t| t.seq)
        .min()
}

/// Whether `now` is `old` with only its position moved by the one-based to
/// zero-based shift rekordbox makes when it opens a `OneLibrary` this app
/// wrote one-based (#893): the same id, name, kind and parent, and every tag
/// that both readings hold in the group is `1` lower (or higher) than before
/// while the group starts at 0 on one side and 1 on the other. Anything else,
/// such as a reorder, still differs.
fn renumbered_only(
    old: &crate::SourceMyTag,
    now: &crate::SourceMyTag,
    baseline: &[crate::SourceMyTag],
    current: &[crate::SourceMyTag],
) -> bool {
    if old.id != now.id
        || old.name != now.name
        || old.attribute != now.attribute
        || old.parent != now.parent
    {
        return false;
    }
    let group = tag_group(old);
    let (Some(base_min), Some(now_min)) = (group_min(baseline, group), group_min(current, group))
    else {
        return false;
    };
    let shift = i64::from(now_min) - i64::from(base_min);
    if !matches!((base_min, now_min), (1, 0) | (0, 1)) {
        return false;
    }
    baseline.iter().filter(|t| tag_group(t) == group).all(|t| {
        current.iter().find(|c| c.id == t.id).is_none_or(|c| {
            i64::from(c.seq) - i64::from(t.seq) == shift && c.name == t.name && c.parent == t.parent
        })
    })
}

/// Merge device-only tags after the library sibling they follow on the
/// stick, retaining each run's order. Numeric positions alone cannot be
/// combined: an inserted device tag can share the next library tag's number.
/// Source siblings keep their source order; groups with device-only tags
/// receive fresh one-based positions for both library writers.
pub(crate) fn merge_my_tags(
    device: &[crate::SourceMyTag],
    library: &[crate::SourceMyTag],
) -> Vec<crate::SourceMyTag> {
    let library_ids: BTreeSet<u64> = library.iter().map(|t| t.id).collect();
    let groups: BTreeSet<u64> = library.iter().chain(device).map(tag_group).collect();
    let mut merged = Vec::new();
    for group in groups {
        let mut source: Vec<_> = library.iter().filter(|t| tag_group(t) == group).collect();
        source.sort_by_key(|t| (t.seq, t.id));
        let mut current: Vec<_> = device.iter().filter(|t| tag_group(t) == group).collect();
        current.sort_by_key(|t| (t.seq, t.id));
        if current.iter().all(|t| library_ids.contains(&t.id)) {
            merged.extend(source.into_iter().cloned());
            continue;
        }
        let mut anchor = None;
        let mut after: BTreeMap<Option<u64>, Vec<&crate::SourceMyTag>> = BTreeMap::new();
        for tag in current {
            if source.iter().any(|t| t.id == tag.id) {
                anchor = Some(tag.id);
            } else if !library_ids.contains(&tag.id) {
                after.entry(anchor).or_default().push(tag);
            }
        }
        let mut ordered = after.remove(&None).unwrap_or_default();
        for tag in source {
            ordered.push(tag);
            ordered.extend(after.remove(&Some(tag.id)).unwrap_or_default());
        }
        merged.extend(ordered.into_iter().enumerate().map(|(index, tag)| {
            crate::SourceMyTag {
                seq: u32::try_from(index + 1).unwrap_or(u32::MAX),
                ..tag.clone()
            }
        }));
    }
    merged
}

/// The positions `OneLibrary` writes: consecutive from 0 within each sibling
/// group (root categories together, each category's tags together), in the
/// order of the tags' one-based `seq`, then id.
pub(crate) fn zero_based_tag_positions(tags: &[crate::SourceMyTag]) -> BTreeMap<u64, u32> {
    let mut groups: BTreeMap<u64, Vec<&crate::SourceMyTag>> = BTreeMap::new();
    for tag in tags {
        groups.entry(tag_group(tag)).or_default().push(tag);
    }
    let mut out = BTreeMap::new();
    for members in groups.values_mut() {
        members.sort_by_key(|t| (t.seq, t.id));
        for (i, tag) in members.iter().enumerate() {
            out.insert(tag.id, u32::try_from(i).unwrap_or(u32::MAX));
        }
    }
    out
}

/// The stick's rows a sync writes afresh from the library: the device ids of
/// the tracks and playlists its selection names.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rewritten {
    pub tracks: BTreeSet<u32>,
    pub playlists: BTreeSet<u32>,
}

/// The fields two readings of one track differ on, by name.
pub(crate) fn track_differences(a: &Track, b: &Track) -> Vec<&'static str> {
    [
        ("title", a.title != b.title),
        ("artist", a.artist != b.artist),
        ("album", a.album != b.album),
        ("genre", a.genre != b.genre),
        ("label", a.label != b.label),
        ("key", a.key != b.key),
        ("comment", a.comment != b.comment),
        ("file path", a.path != b.path),
        ("analysis path", a.analysis != b.analysis),
        ("BPM", a.bpm != b.bpm),
        ("rating", a.rating != b.rating),
        ("colour", a.color != b.color),
    ]
    .into_iter()
    .filter_map(|(name, differs)| differs.then_some(name))
    .collect()
}

/// What [`first_difference`] found, described for a message.
#[derive(Debug, PartialEq, Eq)]
enum Difference {
    TrackIdentity(u32, &'static str),
    /// "the artist of track 'X'"
    Track(String),
    /// "playlist 'Y'"
    Playlist(String),
}

/// The first track or playlist both databases hold but describe differently,
/// leaving out metadata differences for tracks and playlists `rewritten` names.
fn first_difference(
    legacy: &Library,
    one: &Library,
    rewritten: &Rewritten,
    identity_conflict: impl Fn(&Track, &Track) -> Option<&'static str>,
) -> Option<Difference> {
    let tracks: BTreeMap<u32, &Track> = one.tracks.iter().map(|t| (t.id, t)).collect();
    for track in &legacy.tracks {
        let Some(other) = tracks.get(&track.id) else { continue };
        if let Some(detail) = identity_conflict(track, other) {
            return Some(Difference::TrackIdentity(track.id, detail));
        }
        if rewritten.tracks.contains(&track.id) {
            continue;
        }
        let differ = track_differences(track, other);
        if !differ.is_empty() {
            return Some(Difference::Track(format!("the {} of track '{}'", differ.join(", "), track.title)));
        }
    }
    let ids = legacy_playlist_ids(legacy, one, 0);
    let id = |legacy_id: u32| ids.get(&legacy_id).copied().unwrap_or(legacy_id);
    let playlists: BTreeMap<u32, &Playlist> = one.playlists.iter().map(|p| (p.id, p)).collect();
    legacy
        .playlists
        .iter()
        .filter(|p| !rewritten.playlists.contains(&p.id) && !rewritten.playlists.contains(&id(p.id)))
        .find(|p| {
            let parent = if p.parent == 0 { 0 } else { id(p.parent) };
            playlists.get(&id(p.id)).is_some_and(|other| {
                other.name != p.name || other.parent != parent || other.folder != p.folder || other.tracks != p.tracks
            })
        })
        .map(|p| Difference::Playlist(format!("playlist '{}'", p.name)))
}

/// Which of `one`'s playlists each of `legacy`'s is, by id: the id it is
/// carried under once the stick's two libraries are merged.
///
/// rekordbox keeps a stick's two libraries apart. An edit made under one of
/// them changes that one alone [DOC: rekordbox FAQ "Device Library Plus"],
/// and a playlist made on a player is saved in the library that player
/// reads, and only there [DOC: the `AlphaTheta` USB export guide 251007,
/// p.4: "The two types of libraries are managed separately."]. Each numbers its
/// own playlists, as `device_library` does here (the highest id plus one). Where its export adds a playlist to both, it finds
/// the place in the other library by name, never by id [OBS static,
/// rekordbox 7.2.19: `DatabaseMediator::createListWithSameDevDbList`
/// @0x1010e2ce4 → `SearchPlaylistPositionForSameDevDB::search`
/// @0x1010dd828, which calls `getListWithName` and `existsListName`]. So
/// one id can name two different playlists, one in each library: a Tag List
/// a player saved to one of them, say, and another playlist made under the
/// other (#353).
///
/// A legacy playlist is the `OneLibrary` playlist with its id when both
/// give it the same name and kind. A legacy playlist whose id `OneLibrary`
/// does not use keeps it, whatever `OneLibrary` holds under other ids, as
/// before #353: two same-named playlists are both kept. Only one whose id
/// `OneLibrary` gives to another playlist is looked for by name: the one
/// with its name, kind and tracks in the same folder that no other legacy
/// playlist has claimed. A same-named one with other tracks is another
/// playlist, not a disagreement: pairing it would drop one of the two. One
/// not found that way takes a new id above `floor` and every id either
/// library uses.
pub(crate) fn legacy_playlist_ids(legacy: &Library, one: &Library, floor: u32) -> BTreeMap<u32, u32> {
    legacy_playlist_ids_with(legacy, one, floor, &BTreeMap::new())
}

/// Explicit pairs have already been checked against both sync records and trees.
pub(crate) fn legacy_playlist_ids_with(legacy: &Library, one: &Library, floor: u32, pairs: &BTreeMap<u32, u32>) -> BTreeMap<u32, u32> {
    let same = |a: &Playlist, b: &Playlist| a.name == b.name && a.folder == b.folder;
    let by_id: BTreeMap<u32, &Playlist> = one.playlists.iter().map(|p| (p.id, p)).collect();
    let mut ids = pairs.clone();
    let mut claimed: BTreeSet<u32> = pairs.values().copied().collect();
    for p in &legacy.playlists {
        if !ids.contains_key(&p.id) && !claimed.contains(&p.id) && by_id.get(&p.id).is_some_and(|other| same(p, other)) {
            ids.insert(p.id, p.id);
            claimed.insert(p.id);
        }
    }
    // By name, a folder's playlists once the folder itself is placed. Each
    // pass places at least one playlist or ends the search.
    loop {
        let mut placed = false;
        for p in &legacy.playlists {
            // Only where `OneLibrary` gives its id to another playlist. One
            // whose id is free keeps it, as before: each database is checked
            // by id before the sync writes it (`check_database_changes`), so
            // a playlist moved off its own id would read as lost.
            if ids.contains_key(&p.id) || !by_id.contains_key(&p.id) {
                continue;
            }
            let parent = if p.parent == 0 {
                0
            } else if let Some(parent) = ids.get(&p.parent) {
                *parent
            } else {
                continue;
            };
            // Only the same playlist: one each library fills differently
            // is two playlists that share a name, and each is kept.
            if let Some(other) = one
                .playlists
                .iter()
                .find(|o| !claimed.contains(&o.id) && o.parent == parent && same(p, o) && o.tracks == p.tracks)
            {
                ids.insert(p.id, other.id);
                claimed.insert(other.id);
                placed = true;
            }
        }
        if !placed {
            break;
        }
    }
    let mut next = legacy.playlists.iter().chain(&one.playlists).map(|p| p.id).fold(floor, u32::max);
    for p in &legacy.playlists {
        if ids.contains_key(&p.id) {
            continue;
        }
        let id = if by_id.contains_key(&p.id) {
            next = next.saturating_add(1);
            next
        } else {
            p.id
        };
        ids.insert(p.id, id);
    }
    ids
}

/// The legacy `export.pdb` side of [`Snapshot::read_at`].
pub(crate) fn read_device_catalog(path: &Path) -> Result<Snapshot> {
    let mut snapshot = Snapshot::default();
    if path.try_exists()? {
        let mut history = Vec::new();
        read_legacy_into(&mut snapshot, path, &mut history, false)?;
        snapshot.legacy_history = history.into_iter().map(|entry| entry.history).collect();
    }
    Ok(snapshot)
}

fn read_legacy_into(out: &mut Snapshot, pdb: &Path, history: &mut Vec<ReadHistory>, preserve_sources: bool) -> Result<()> {
    use rbl_pdb::PageType;
    let bytes = std::fs::read(pdb)?;
    let parsed = rbl_pdb::Pdb::parse(&bytes)
        .map_err(|e| ExportError::Conflict(format!("Cannot read Device Library: {e}")))?;
    out.legacy_background = parsed.property().map_or(0, |p| p.background_color);
    let tracks = parsed
        .table(PageType::Tracks)
        .map(|t| parsed.track_rows(t))
        .unwrap_or_default();
    out.legacy_identity.extend(tracks.iter().map(|t| {
        (t.id, (u64::from(t.master_db_id), u64::from(t.master_content_id)))
    }));
    let entries = parsed
        .table(PageType::PlaylistEntries)
        .map(|t| parsed.playlist_entries(t))
        .unwrap_or_default();
    let nodes = parsed
        .table(PageType::PlaylistTree)
        .map(|t| parsed.playlist_nodes(t))
        .unwrap_or_default();
    let names = |kind| -> BTreeMap<u32, String> {
        parsed
            .table(kind)
            .map(|t| {
                parsed
                    .named_rows(t)
                    .into_iter()
                    .map(|n| (n.id, n.name))
                    .collect()
            })
            .unwrap_or_default()
    };
    let artists = names(PageType::Artists);
    let albums = names(PageType::Albums);
    let genres = names(PageType::Genres);
    let labels = names(PageType::Labels);
    let keys = names(PageType::Keys);
    let mut library = Library {
        tracks: tracks
            .into_iter()
            .map(|t| Track {
                artist: artists.get(&t.artist_id).cloned().unwrap_or_default(),
                album: albums.get(&t.album_id).cloned().unwrap_or_default(),
                genre: genres.get(&t.genre_id).cloned().unwrap_or_default(),
                label: labels.get(&t.label_id).cloned().unwrap_or_default(),
                key: keys.get(&t.key_id).cloned().unwrap_or_default(),
                id: t.id,
                title: t.title,
                path: t.file_path,
                analysis: t.analyze_path,
                bpm: t.tempo_x100,
                rating: u32::from(t.rating),
                color: u32::from(t.color_id),
                comment: t.comment,
            })
            .collect(),
        playlists: nodes
            .into_iter()
            .map(|n| {
                let mut rows: Vec<_> =
                    entries.iter().filter(|e| e.playlist_id == n.id).collect();
                rows.sort_by_key(|e| e.entry_index);
                Playlist {
                    id: n.id,
                    parent: n.parent_id,
                    name: n.name,
                    folder: n.is_folder,
                    sequence: n.sort_order,
                    tracks: rows.iter().map(|e| e.track_id).collect(),
                }
            })
            .collect(),
    };
    let entries = parsed.played_history_entries();
    for h in parsed.played_histories() {
        let mut rows: Vec<_> = entries.iter().filter(|e| e.playlist_id == h.id).collect();
        rows.sort_by_key(|e| e.entry_index);
        let source = History {
            id: i64::from(h.id),
            name: h.name,
            parent: 0,
            folder: false,
            sequence: i64::from(h.id),
            tracks: Vec::new(),
        };
        let plays = rows.into_iter().map(|e| HistoryPlay {
            ordinal: Some(i64::from(e.entry_index)), content_id: e.track_id,
        }).collect();
        history.push(ReadHistory::new(source, HistoryFormat::DeviceLibrary, plays, preserve_sources));
    }
    library.normalize();
    out.legacy = Some(library);
    Ok(())
}
/// The `OneLibrary` (`exportLibrary.db`) side of [`Snapshot::read_at`].
/// The My Tags in a catalog, with the positions the sync works in.
fn read_my_tags(conn: &rusqlite::Connection) -> Result<Vec<crate::SourceMyTag>> {
    let mut tags=conn.prepare("SELECT myTag_id, COALESCE(sequenceNo,0), COALESCE(name,''), COALESCE(attribute,0), COALESCE(myTag_id_parent,0) FROM myTag ORDER BY myTag_id").map_err(|error| read_error("myTag", error))?;
    let tags = tags
        .query_map([], |r| {
            Ok((r.get::<_, i64>(1)?, crate::SourceMyTag {
                id: u64::try_from(r.get::<_, i64>(0)?).unwrap_or(0),
                seq: 0,
                name: r.get(2)?,
                attribute: r.get(3)?,
                parent: u64::try_from(r.get::<_, i64>(4)?).unwrap_or(0),
            }))
        })
        .map_err(|error| read_error("myTag", error))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|error| read_error("myTag", error))?;
    // [OBS] Rekordbox 7.2.19 orders USB My Tags by signed sequenceNo and
    // includes a row with -1 ahead of zero. Shift only those sibling groups
    // so that the existing unsigned positions retain the same relative order.
    let shifted_groups: BTreeSet<_> = tags.iter()
        .filter(|(sequence, _)| *sequence == -1)
        .map(|(_, tag)| tag_group(tag))
        .collect();
    let tags = tags.into_iter()
        .map(|(sequence, mut tag)| {
            let shift = i64::from(shifted_groups.contains(&tag_group(&tag)));
            tag.seq = sequence.checked_add(shift).and_then(|position| u32::try_from(position).ok())
                .ok_or(rusqlite::Error::IntegralValueOutOfRange(1, sequence))?;
            Ok(tag)
        })
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|error| read_error("myTag", error))?;
    Ok(tags)
}

/// Read the database and its committed WAL without letting SQLite create or
/// update coordination files on the source volume.
pub fn open_catalog_copy(path: &Path) -> Result<CatalogCopy> {
    let companions = [path.with_extension("db-wal"), path.with_extension("db-journal")];
    let generation = || {
        std::iter::once(path)
            .chain(companions.iter().map(std::path::PathBuf::as_path))
            .map(crate::incremental::revision_fresh)
            .collect::<std::io::Result<Vec<_>>>()
    };
    let before = generation()?;
    let copy = tempfile::tempdir()?;
    let target = copy.path().join("catalog.db");
    std::fs::copy(path, &target)?;
    for (companion, extension) in companions.iter().zip(["db-wal", "db-journal"]) {
        if companion.try_exists()? {
            std::fs::copy(companion, target.with_extension(extension))?;
        }
    }
    if generation()? != before {
        return Err(ExportError::Conflict("The device catalog changed while it was being copied.".into()));
    }
    let db = rbl_onelibrary::ExportLibrary::open_read_only(&target).map_err(sql)?;
    Ok(CatalogCopy { db, _directory: copy })
}

/// Owns the private files for a read-only catalog connection.
pub struct CatalogCopy {
    // Close SQLite before deleting its files, including on Windows.
    db: rbl_onelibrary::ExportLibrary,
    _directory: tempfile::TempDir,
}

impl CatalogCopy {
    pub fn database(&self) -> &rbl_onelibrary::ExportLibrary {
        &self.db
    }
}

pub fn read_stick_settings(path: &Path) -> Result<rbl_onelibrary::settings::StickSettings> {
    let copy = open_catalog_copy(path)?;
    rbl_onelibrary::settings::StickSettings::read_from(copy.database().connection()).map_err(sql)
}

/// The My Tags committed to the `exportLibrary.db` at `path`.
/// `Ok(None)` when no catalog is there.
pub(crate) fn my_tags_read_only(path: &Path) -> Result<Option<Vec<crate::SourceMyTag>>> {
    if !path.try_exists()? {
        return Ok(None);
    }
    let copy = open_catalog_copy(path)?;
    read_my_tags(copy.database().connection()).map(Some)
}

/// rekordbox 7.3's `SyncCore` as a history baseline: the sessions both player
/// catalogs last agreed on. With it, a play a player appended to one copy of
/// such a session stays in that session instead of splitting it in two.
/// [OBS, phase 15 case Ap2] Without a baseline, RBXport published the
/// appended copy and the other copy as two sessions, and rekordbox added a
/// third. `None` when the stick has no readable `SyncCore`.
fn sync_core_history_baseline(dir: &Path) -> Option<Snapshot> {
    let path = dir.join(crate::sync_core_write::SYNC_CORE);
    if !path.is_file() {
        return None;
    }
    let read = || -> Result<Snapshot> {
        let copy = open_catalog_copy(&path)?;
        let db = copy.database();
        begin_catalog_read(db)?;
        let mut snapshot = read_sqlite_snapshot(db)?.snapshot;
        // SyncCore holds the one state both formats agreed on.
        snapshot.legacy_history = snapshot.history.clone();
        Ok(snapshot)
    };
    read().map_err(|error| tracing::warn!(%error, "SyncCore not used as the history baseline")).ok()
}

fn read_one_into(out: &mut Snapshot, path: &Path, history: &mut Vec<ReadHistory>, preserve_sources: bool) -> Result<()> {
    let copy = open_catalog_copy(path)?;
    let db = copy.database();
    begin_catalog_read(db)?;
    let conn = db.connection();
    // CAST so a numerically typed value reads too; NULL becomes empty.
    let version: Option<Option<String>> = rusqlite::OptionalExtension::optional(
        conn.query_row("SELECT CAST(dbVersion AS TEXT) FROM property LIMIT 1", [], |r| r.get(0)),
    )
    .map_err(sql)?;
    let Some(version) = version else {
        return Err(ExportError::Conflict(
            "The device's OneLibrary catalog is incomplete: the property table in PIONEER/rekordbox/exportLibrary.db has no row, so its schema version cannot be read. The device was left unchanged. A read-only copy of that file (with any exportLibrary.db-wal beside it) shows whether the catalog was cut short.".into(),
        ));
    };
    let version = version.unwrap_or_default();
    validate_one_schema(db, &version)?;
    read_one_library(db, out)?;
    read_one_history_and_tags(db, out, history, preserve_sources)?;
    out.playlist_artwork = read_playlist_artwork(db)?;
    read_album_artwork(db, out)?;
    read_cue_fingerprints(db, out)?;
    out.recommendations = read_recommendations(db)?;
    out.hot_cue_banks = read_hot_cue_banks(db)?;
    Ok(())
}

pub(crate) fn begin_catalog_read(db: &rbl_onelibrary::ExportLibrary) -> Result<()> {
    let conn = db.connection();
    // All queries on this connection see the same committed generation, including WAL frames.
    conn.execute_batch("BEGIN").map_err(sql)?;
    let integrity: String = conn
        .query_row("PRAGMA quick_check", [], |r| r.get(0))
        .map_err(sql)?;
    if integrity != "ok" {
        return Err(ExportError::Conflict(format!(
            "OneLibrary integrity check failed: {integrity}",
        )));
    }
    Ok(())
}

pub(crate) fn validate_one_schema(db: &rbl_onelibrary::ExportLibrary, version: &str) -> Result<()> {
    // A sync rebuilds the database, so a version other than ours is safe only
    // when rekordbox is known to write it and every table and column is one
    // the rebuild writes back; otherwise data would be dropped.
    let known = version == rbl_onelibrary::build::DB_VERSION
        || rbl_onelibrary::build::ALSO_READABLE_DB_VERSIONS.contains(&version);
    let differences = if known { db.schema_differences().map_err(sql)? } else { Vec::new() };
    if !known || !differences.is_empty() {
        let detail = if known { format!(" and the layout differs ({})", differences.join("; ")) } else { String::new() };
        return Err(ExportError::Conflict(format!(
            "Unsupported OneLibrary schema: dbVersion is {version:?} (expected {:?}){detail}; the device was left unchanged. RBXport only rewrites a catalog whose version and every table and column it knows. A read-only copy of PIONEER/rekordbox/exportLibrary.db (and export.pdb) shows which rekordbox version wrote it.",
            rbl_onelibrary::build::DB_VERSION,
        )));
    }
    Ok(())
}

pub(crate) struct InspectedSqliteCatalog {
    pub(crate) snapshot: Snapshot,
    pub(crate) cues: Vec<CatalogCue>,
    pub(crate) history_positions: Vec<Vec<Option<i64>>>,
    pub(crate) track_artwork: BTreeMap<u32, Option<String>>,
}

pub(crate) fn read_sqlite_snapshot(db: &rbl_onelibrary::ExportLibrary) -> Result<InspectedSqliteCatalog> {
    let mut snapshot = Snapshot::default();
    let mut history = Vec::new();
    read_one_library(db, &mut snapshot)?;
    read_one_history_and_tags(db, &mut snapshot, &mut history, true)?;
    let (sessions, history_positions) = history.into_iter().map(|entry| {
        let positions = entry.sources.into_iter().flat_map(|source| source.plays)
            .map(|play| play.ordinal).collect();
        (entry.history, positions)
    }).unzip();
    snapshot.history = sessions;
    snapshot.recommendations = read_recommendations(db)?;
    snapshot.playlist_artwork = read_playlist_artwork(db)?;
    read_album_artwork(db, &mut snapshot)?;
    snapshot.hot_cue_banks = read_hot_cue_banks(db)?;
    let track_artwork = read_artwork_links(db, "SELECT content_id, image.path FROM content
        LEFT JOIN image USING (image_id) WHERE content.image_id>0")?;
    Ok(InspectedSqliteCatalog { snapshot, cues: read_catalog_cues(db, "SELECT * FROM cue ORDER BY cue_id")?, history_positions, track_artwork })
}

fn read_hot_cue_banks(db: &rbl_onelibrary::ExportLibrary) -> Result<HotCueBanks> {
    let connection = db.connection();
    let mut lists = connection.prepare(
        "SELECT hotCueBankList_id, sequenceNo, name, hotCueBankList.image_id, image.path, attribute, hotCueBankList_id_parent
         FROM hotCueBankList LEFT JOIN image USING (image_id) ORDER BY hotCueBankList_id",
    ).map_err(sql)?;
    let banks = lists.query_map([], |row| {
        let artwork = match row.get::<_, Option<i64>>(3)? {
            Some(id) if id > 0 => row.get::<_, Option<String>>(4)?
                .map_or(HotCueBankArtwork::Missing, HotCueBankArtwork::Path),
            Some(id) => HotCueBankArtwork::Unassigned(id),
            None => HotCueBankArtwork::Absent,
        };
        Ok(HotCueBank {
            id: row.get(0)?, position: row.get(1)?, name: row.get(2)?,
            artwork,
            attribute: row.get(5)?, parent: row.get(6)?,
        })
    }).map_err(sql)?.collect::<std::result::Result<_, _>>().map_err(sql)?;
    let mut entries = connection.prepare(
        "SELECT hotCueBankList_id, hotCueBankList_cue.cue_id, sequenceNo, cue.content_id
         FROM hotCueBankList_cue LEFT JOIN cue USING (cue_id) ORDER BY hotCueBankList_id, sequenceNo, hotCueBankList_cue.cue_id",
    ).map_err(sql)?;
    let members: Vec<_> = entries.query_map([], |row| Ok(HotCueBankMember {
        bank: row.get(0)?, cue: row.get(1)?, position: row.get(2)?, track: row.get(3)?,
    })).map_err(sql)?.collect::<std::result::Result<_, _>>().map_err(sql)?;
    if members.is_empty() {
        return Ok(HotCueBanks { banks, members, ..HotCueBanks::default() });
    }
    let cues = read_catalog_cues(db, "SELECT * FROM cue WHERE cue_id IN (SELECT cue_id FROM hotCueBankList_cue) ORDER BY cue_id")?;
    let mut projected = connection.prepare(
        "SELECT cue_id, kind, inUsec, COALESCE(outUsec,-1), COALESCE(colorTableIndex,0), COALESCE(cueComment,''),
         COALESCE(isActiveLoop,0), COALESCE(beatLoopNumerator,0), COALESCE(beatLoopDenominator,0)
         FROM cue WHERE cue_id IN (SELECT cue_id FROM hotCueBankList_cue)",
    ).map_err(sql)?;
    let cue_values = projected.query_map([], |row| Ok((row.get(0)?, BankCueValues {
        kind: row.get(1)?, start: row.get(2)?, end: row.get(3)?, color: row.get(4)?, comment: row.get(5)?,
        active_loop: row.get(6)?, numerator: row.get(7)?, denominator: row.get(8)?,
    }))).map_err(sql)?.collect::<std::result::Result<_, _>>().map_err(sql)?;
    Ok(HotCueBanks { banks, members, cues, cue_values })
}

fn read_playlist_artwork(db: &rbl_onelibrary::ExportLibrary) -> Result<BTreeMap<u32, Option<String>>> {
    read_artwork_links(db, "SELECT playlist_id, image.path FROM playlist
        LEFT JOIN image USING (image_id) WHERE playlist.image_id>0")
}

fn read_album_artwork(db: &rbl_onelibrary::ExportLibrary, snapshot: &mut Snapshot) -> Result<()> {
    let mut query = db.connection().prepare(
        "SELECT content.content_id, album.album_id, image.path FROM content
         JOIN album USING (album_id) LEFT JOIN image ON album.image_id=image.image_id WHERE album.image_id>0",
    ).map_err(sql)?;
    let rows = query.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).map_err(sql)?;
    for row in rows {
        let (track, album, path) = row.map_err(sql)?;
        snapshot.covered_album_ids.insert(track, album);
        snapshot.album_artwork_by_track.insert(track, path);
    }
    Ok(())
}

fn read_artwork_links(db: &rbl_onelibrary::ExportLibrary, query: &str) -> Result<BTreeMap<u32, Option<String>>> {
    let mut statement = db.connection().prepare(query).map_err(sql)?;
    let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?))).map_err(sql)?;
    rows.collect::<std::result::Result<_, _>>().map_err(sql)
}

fn read_recommendations(db: &rbl_onelibrary::ExportLibrary) -> Result<Vec<Recommendation>> {
    let mut query = db.connection().prepare(
        "SELECT content_id_1, content_id_2, rating, createdDate FROM recommendedLike
         ORDER BY content_id_1, content_id_2, rating, createdDate",
    ).map_err(sql)?;
    let rows = query.query_map([], |row| Ok(Recommendation {
        first: row.get(0)?, second: row.get(1)?, rating: row.get(2)?, created: row.get(3)?,
    })).map_err(sql)?;
    rows.collect::<std::result::Result<_, _>>().map_err(sql)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CatalogCue {
    #[serde(default)]
    pub(crate) id: i64,
    pub(crate) track: Option<u32>,
    content_id: String,
    pub(crate) fields: String,
}

fn read_catalog_cues(db: &rbl_onelibrary::ExportLibrary, query: &str) -> Result<Vec<CatalogCue>> {
    use rusqlite::types::ValueRef;
    use std::fmt::Write as _;

    let mut query = db.connection().prepare(query).map_err(sql)?;
    let content_index = query.column_index("content_id").map_err(sql)?;
    let cue_index = query.column_index("cue_id").map_err(sql)?;
    let mut fields: Vec<_> = query.column_names().into_iter().enumerate().collect();
    fields.sort_unstable_by_key(|&(_, name)| name);
    let fields: Vec<_> = fields.into_iter().map(|(index, _)| index)
        .filter(|&index| index != content_index && index != cue_index).collect();
    let cues = query.query_map([], |row| {
        let content = row.get_ref(content_index)?;
        let track = match content {
            ValueRef::Integer(id) => u32::try_from(id).ok(),
            _ => None,
        };
        let mut fingerprint = String::new();
        for &index in &fields {
            let _ = write!(fingerprint, "{:?}|", row.get_ref(index)?);
        }
        Ok(CatalogCue { id: row.get(cue_index)?, track, content_id: format!("{content:?}"), fields: fingerprint })
    }).map_err(sql)?;
    cues.collect::<std::result::Result<_, _>>().map_err(sql)
}

/// The tracks and playlists half of [`read_one_into`].
fn read_one_library(db: &rbl_onelibrary::ExportLibrary, out: &mut Snapshot) -> Result<()> {
    let conn = db.connection();
    let mut q = conn.prepare("SELECT content_id, COALESCE(title,''), COALESCE(path,''), COALESCE(analysisDataFilePath,''), COALESCE(bpmx100,0), COALESCE(rating,0), COALESCE(color_id,0), COALESCE(djComment,''), COALESCE(masterDbId,0), COALESCE(masterContentId,0), COALESCE((SELECT name FROM artist WHERE artist_id=content.artist_id_artist),''), COALESCE((SELECT name FROM album WHERE album_id=content.album_id),''), COALESCE((SELECT name FROM genre WHERE genre_id=content.genre_id),''), COALESCE((SELECT name FROM label WHERE label_id=content.label_id),''), COALESCE((SELECT name FROM key WHERE key_id=content.key_id),'') FROM content ORDER BY content_id").map_err(sql)?;
    let rows = q
        .query_map([], |r| {
            Ok((
                Track {
                    artist: r.get(10)?,
                    album: r.get(11)?,
                    genre: r.get(12)?,
                    label: r.get(13)?,
                    key: r.get(14)?,
                    id: r.get(0)?,
                    title: r.get(1)?,
                    path: r.get(2)?,
                    analysis: r.get(3)?,
                    bpm: unsigned_or_zero(r.get(4)?),
                    rating: u32::from(onelibrary_stars(r.get(5)?)),
                    color: unsigned_or_zero(r.get(6)?),
                    comment: r.get(7)?,
                },
                (
                    u64::try_from(r.get::<_, i64>(8)?).unwrap_or(0),
                    u64::try_from(r.get::<_, i64>(9)?).unwrap_or(0),
                ),
            ))
        })
        .map_err(sql)?;
    let mut library = Library::default();
    for row in rows {
        let (track, identity) = row.map_err(sql)?;
        out.identity.insert(track.id, identity);
        library.tracks.push(track);
    }
    let (rows, mut contents) = rbl_onelibrary::playlists::read(conn).map_err(|error| {
        // This reader owns both tree and membership queries. An ordinal alone
        // must not be mislabeled as a particular table's column.
        if let rbl_onelibrary::Error::Sqlite(ref source) = error {
            log_read_error("playlists", source);
        }
        sql(error)
    })?;
    for (row, sequence) in crate::playlist_order::ranked(rows)? {
        library.playlists.push(Playlist {
            id: u32::try_from(row.id).map_err(sql)?,
            parent: u32::try_from(row.parent).map_err(sql)?,
            name: row.name,
            folder: row.attribute == rbl_onelibrary::playlists::FOLDER,
            sequence,
            tracks: contents.remove(&row.id).unwrap_or_default().into_iter()
                .map(u32::try_from).collect::<std::result::Result<_, _>>().map_err(sql)?,
        });
    }
    library.normalize();
    out.one = Some(library);
    Ok(())
}

/// The play history, My Tags and cue fingerprints half of [`read_one_into`].
fn read_one_history_and_tags(db: &rbl_onelibrary::ExportLibrary, out: &mut Snapshot, history: &mut Vec<ReadHistory>, preserve_sources: bool) -> Result<()> {
    let conn = db.connection();
    let mut q = conn.prepare("SELECT history_id, COALESCE(history_id_parent,0), COALESCE(name,''), COALESCE(attribute,0), COALESCE(sequenceNo,0) FROM history ORDER BY history_id").map_err(sql)?;
    let histories = q
        .query_map([], |r| {
            Ok(History {
                id: r.get(0)?,
                parent: r.get(1)?,
                name: r.get(2)?,
                folder: r.get::<_, i64>(3)? == 1,
                sequence: r.get(4)?,
                tracks: Vec::new(),
            })
        })
        .map_err(sql)?;
    for h in histories {
        let h = h.map_err(sql)?;
        let mut q = conn.prepare("SELECT content_id, CASE WHEN typeof(sequenceNo)='integer' THEN sequenceNo END FROM history_content WHERE history_id=?1 ORDER BY sequenceNo").map_err(sql)?;
        let plays = q
            .query_map([h.id], |r| Ok(HistoryPlay { content_id: r.get(0)?, ordinal: r.get(1)? }))
            .map_err(sql)?
            .collect::<std::result::Result<_, _>>()
            .map_err(sql)?;
        history.push(ReadHistory::new(h, HistoryFormat::OneLibrary, plays, preserve_sources));
    }
    out.my_tags = read_my_tags(conn)?;
    out.my_tag_owner = Some(conn.query_row("SELECT COALESCE(myTagMasterDBID,0) FROM property LIMIT 1", [], |row| row.get(0)).map_err(sql)?);
    let mut tags = conn
        .prepare(
            "SELECT content_id, myTag_id FROM myTag_content ORDER BY content_id, myTag_id",
        )
        .map_err(sql)?;
    for row in tags
        .query_map([], |r| {
            Ok((
                r.get::<_, u32>(0)?,
                u64::try_from(r.get::<_, i64>(1)?).unwrap_or(0),
            ))
        })
        .map_err(sql)?
    {
        let (id, tag) = row.map_err(sql)?;
        out.tag_memberships.entry(id).or_default().push(tag);
    }
    Ok(())
}

fn read_cue_fingerprints(db: &rbl_onelibrary::ExportLibrary, out: &mut Snapshot) -> Result<()> {
    // Keep the existing receipt encoding, including column order.
    out.cues = fingerprint_rows(db, "SELECT * FROM cue ORDER BY cue_id")?;
    Ok(())
}

fn fingerprint_rows(db: &rbl_onelibrary::ExportLibrary, query: &str) -> Result<Vec<String>> {
    use std::fmt::Write as _;
    let mut q = db.connection().prepare(query).map_err(sql)?;
    let columns = q.column_count();
    let rows = q
        .query_map([], |r| {
            let mut row = String::new();
            for i in 0..columns {
                let _ = write!(row, "{:?}|", r.get_ref(i)?);
            }
            Ok(row)
        })
        .map_err(sql)?;
    rows.collect::<std::result::Result<_, _>>().map_err(sql)
}
/// One database's (legacy or `OneLibrary`) tracks and playlists, checked for
/// changes on the device that this sync would overwrite or lose — the part
/// of [`Snapshot::check_changes`] repeated once per database.
fn check_database_changes(
    label: &str,
    current: &Library,
    target: &Library,
    baseline: Option<&Library>,
    device_additions: &BTreeSet<u32>,
    ratings: &BTreeMap<u32, crate::rating_sync::Rating>,
) -> Result<()> {
    let originals: BTreeMap<_, _> = baseline.into_iter().flat_map(|b| &b.tracks).map(|t| (t.id, t)).collect();
    let targets: BTreeMap<_, _> = target.tracks.iter().map(|t| (t.id, t)).collect();
    let current_ids: BTreeSet<_> = current.tracks.iter().map(|t| t.id).collect();
    let original_playlists: BTreeMap<_, _> = baseline.into_iter().flat_map(|b| &b.playlists).map(|p| (p.id, p)).collect();
    let target_playlists: BTreeMap<_, _> = target.playlists.iter().map(|p| (p.id, p)).collect();
    let current_playlist_ids: BTreeSet<_> = current.playlists.iter().map(|p| p.id).collect();
    for track in &current.tracks {
        let original = originals.get(&track.id).copied();
        let next = targets.get(&track.id).copied();
        let same = |old: &Track| {
            if ratings.contains_key(&track.id)
                || (label == "OneLibrary" && track.rating > 5 && old.rating <= 5 && track.rating == old.rating * 51)
            {
                let mut corrected = track.clone();
                corrected.rating = old.rating;
                &corrected == old
            } else { old == track }
        };
        if original.is_some() && !original.is_some_and(same) && !next.is_some_and(same) {
            return Err(ExportError::Conflict(format!(
                "{label}: '{title}' changed on the USB. Import its changes before syncing.",
                title = track.title
            )));
        }
        if original.is_none() && next.is_none() {
            return Err(ExportError::Conflict(format!(
                "{label}: device-only track '{title}' would be lost",
                title = track.title
            )));
        }
    }
    for playlist in &current.playlists {
        let original = original_playlists.get(&playlist.id).copied();
        let next = target_playlists.get(&playlist.id).copied();
        // Position changes caused only by inserting/removing siblings are harmless.
        let same = |a: &Playlist, b: &Playlist| {
            a.id == b.id
                && a.parent == b.parent
                && a.name == b.name
                && a.folder == b.folder
                && a.tracks == b.tracks
        };
        if original.is_some_and(|b| !same(b, playlist)) && !next.is_some_and(|n| same(n, playlist)) && !device_additions.contains(&playlist.id) {
            return Err(ExportError::Conflict(format!("{label}: playlist '{name}' changed on the USB. Import or reconcile it before syncing.", name = playlist.name)));
        }
        if original.is_none() && next.is_none() {
            return Err(ExportError::Conflict(format!(
                "Device-only playlist '{name}' would be lost",
                name = playlist.name
            )));
        }
    }
    // A deletion on the device is also an edit; don't silently resurrect it.
    if let Some(baseline) = baseline {
        if baseline.tracks.iter().any(|t| {
            !current_ids.contains(&t.id) && targets.contains_key(&t.id)
        }) || baseline.playlists.iter().any(|p| {
            !current_playlist_ids.contains(&p.id) && target_playlists.contains_key(&p.id)
        }) {
            return Err(ExportError::Conflict(format!("{label} contains device-side deletions. Reconcile them before syncing.")));
        }
    }
    Ok(())
}
impl Library {
    fn normalize(&mut self) {
        self.tracks.sort_by_key(|t| t.id);
        self.playlists.sort_by_key(|p| (p.parent, p.sequence, p.id));
        let mut positions = BTreeMap::<u32, u32>::new();
        for p in &mut self.playlists {
            let seq = positions.entry(p.parent).or_default();
            *seq += 1;
            p.sequence = *seq;
        }
    }
}

/// The `content_id` of one row of [`Snapshot::cues`]. Each row is the
/// `{:?}|` of every column of `SELECT * FROM cue`, and `content_id` is the
/// second column in both rekordbox's `exportLibrary.db` schema [OBS
/// alphatheta-docs platform/rekordbox-onelibrary-reference.md] and this
/// exporter's (`rbl_onelibrary::build`). `None` when the row does not have
/// that shape.
pub(crate) fn cue_content(row: &str) -> Option<u32> {
    row.split('|').nth(1)?.strip_prefix("Integer(")?.strip_suffix(')')?.parse().ok()
}
pub fn analysis_hash(files: &[(String, Vec<u8>)]) -> u64 {
    files.iter().fold(0_u64, |h, (e, b)| {
        h.rotate_left(7) ^ crate::manifest::hash(e.as_bytes()) ^ crate::manifest::hash(b)
    })
}

/// Capture mutable player-side analysis before staging, then check it again
/// before publication so a late cue edit cannot be overwritten unnoticed.
pub fn analysis_stamp(root: &Path, snapshot: &Snapshot) -> Result<BTreeMap<String, Option<crate::incremental::FileRevision>>> {
    let mut files = BTreeMap::new();
    let merged = snapshot.merged_library();
    // If IDs were aligned on this first sync, a matching Classic row might
    // still name a different analysis path. Stamp it as well before rewriting.
    let legacy = snapshot.legacy.iter().filter(|_| !snapshot.legacy_track_ids.is_empty());
    for t in merged.iter().chain(legacy).flat_map(|library| &library.tracks)
    {
        if t.analysis.is_empty() {
            continue;
        }
        for extension in ["DAT", "EXT", "2EX"] {
            let relative = Path::new(&t.analysis)
                .with_extension(extension)
                .to_string_lossy()
                .into_owned();
            if let std::collections::btree_map::Entry::Vacant(entry) = files.entry(relative) {
                let path = crate::checked_under(root, entry.key())?;
                entry.insert(crate::incremental::revision(&path)?);
            }
        }
    }
    Ok(files)
}

/// The last four hex digits of a master library ID: enough to tell two
/// libraries apart in a log without recording the ID itself. 0 reads as
/// "none", the value of a manifest that records no owner.
fn short_id(id: u64) -> String {
    if id == 0 { "none".to_owned() } else { format!("..{:04x}", id & 0xffff) }
}

/// Describes why a stick's manifest does not belong to the selected master
/// library, for the log only (#842).
fn ownership_detail(previous: &Manifest, db_id: u64) -> String {
    format!(
        "manifest owner {}, selected library {}, manifest lists {} tracks and {} playlists; the stick was last synced by another RBXport library, or by rekordbox from a master RBXport has not seen",
        short_id(previous.db_id), short_id(db_id), previous.tracks.len(), previous.playlists.len()
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod my_tag_position_tests {
    use super::*;
    use crate::SourceMyTag;

    fn tag(id: u64, seq: u32, name: &str, attribute: u8, parent: u64) -> SourceMyTag {
        SourceMyTag {
            id,
            seq,
            name: name.into(),
            attribute,
            parent,
        }
    }

    fn tags(base: u32) -> Vec<SourceMyTag> {
        vec![
            tag(1, base, "Genre", 1, 0),
            tag(11, base, "Peak", 0, 1),
            tag(12, base + 1, "Warm-up", 0, 1),
        ]
    }

    fn manifest(my_tags: Vec<SourceMyTag>) -> Manifest {
        Manifest {
            baseline: Some(Snapshot {
                my_tags,
                ..Default::default()
            }),
            ..serde_json::from_str(r#"{"version":1,"written":""}"#).unwrap()
        }
    }

    fn check(baseline: Vec<SourceMyTag>, current: Vec<SourceMyTag>) -> Result<()> {
        // `next` holds none of the stick's tags as they are, so only the
        // renumbering tolerance can accept the difference.
        let current = Snapshot {
            my_tags: current,
            ..Default::default()
        };
        current.check_changes(Some(&manifest(baseline)), &Snapshot::default())
    }

    #[test]
    fn a_uniform_shift_either_way_is_no_conflict() {
        assert!(check(tags(1), tags(0)).is_ok());
        assert!(check(tags(0), tags(1)).is_ok());
    }

    #[test]
    fn a_shift_with_a_reorder_rename_or_move_is_a_conflict() {
        let mut reordered = tags(0);
        reordered[1].seq = 1;
        reordered[2].seq = 0;
        let mut renamed = tags(0);
        renamed[1].name = "Other".into();
        let mut moved = tags(0);
        moved[2].parent = 2;
        for current in [reordered, renamed, moved] {
            assert!(check(tags(1), current).is_err());
        }
    }

    #[test]
    fn a_move_by_more_than_the_base_is_a_conflict() {
        assert!(check(tags(1), tags(3)).is_err());
    }

    #[test]
    fn positions_are_consecutive_from_zero_per_group() {
        let got = zero_based_tag_positions(&[
            tag(2, 9, "B", 1, 0),
            tag(1, 4, "A", 1, 0),
            tag(11, 7, "x", 0, 1),
            tag(21, 7, "y", 0, 2),
        ]);
        assert_eq!(
            got.into_iter().collect::<Vec<_>>(),
            vec![(1, 0), (2, 1), (11, 0), (21, 0)]
        );
    }

    #[test]
    fn device_only_tags_from_a_zero_based_group_join_the_one_based_numbering() {
        let device = vec![
            tag(11, 0, "Peak", 0, 1),
            tag(13, 1, "Device", 0, 1),
            tag(31, 1, "One-based", 0, 3),
        ];
        let library = vec![tag(11, 1, "Peak", 0, 1)];
        let got = merge_my_tags(&device, &library);
        assert_eq!(
            got.iter().map(|t| (t.id, t.seq)).collect::<Vec<_>>(),
            vec![(11, 1), (13, 2), (31, 1)]
        );
    }

    #[test]
    fn sync_preserves_a_device_tag_with_minus_one_position() {
        let source = tempfile::tempdir().unwrap();
        let stick = tempfile::tempdir().unwrap();
        let audio = source.path().join("track.mp3");
        std::fs::write(&audio, [7_u8; 128]).unwrap();
        let tracks = [crate::SourceTrack {
            id: 1,
            title: "Track".into(),
            source_path: audio,
            my_tags: vec![11],
            ..Default::default()
        }];
        let playlists = [crate::SourcePlaylist {
            id: 1,
            name: "Playlist".into(),
            track_indices: vec![0],
            ..Default::default()
        }];
        let mut library_tags = tags(1);
        library_tags.extend([tag(2, 2, "Mood", 1, 0), tag(21, 1, "Dark", 0, 2)]);
        let root = stick.path();
        let sync = crate::SyncSource { db_id: 123, ..Default::default() };
        let run = || crate::export_with_options(
            root, &tracks, &playlists, &library_tags,
            &crate::ExportOptions { sync: Some(&sync), ..Default::default() },
            &mut |_| {},
        );
        assert!(run().unwrap().verified);
        let manifest = Manifest::load(root).unwrap();
        let content = manifest.tracks[0].export_id;
        std::fs::remove_file(Manifest::path(root)).unwrap();

        let database = root.join("PIONEER/rekordbox/exportLibrary.db");
        let write = rbl_onelibrary::playlists::open_read_write(&database).unwrap();
        write.execute(
            "INSERT INTO myTag (myTag_id, sequenceNo, name, attribute, myTag_id_parent) VALUES (19, -2, 'Device only', 0, 1)", [],
        ).unwrap();
        drop(write);
        let before = std::fs::read(&database).unwrap();
        assert!(run().unwrap_err().to_string().contains("Integer -2 out of range"));
        assert_eq!(std::fs::read(&database).unwrap(), before);

        let write = rbl_onelibrary::playlists::open_read_write(&database).unwrap();
        write.execute("UPDATE myTag SET sequenceNo=-1 WHERE myTag_id=19", []).unwrap();
        drop(write);
        let after = run().unwrap();
        assert!(after.verified);
        let snapshot = Snapshot::read(root).unwrap();
        let positions = snapshot.my_tags.iter().map(|tag| (tag.id, tag.seq)).collect::<Vec<_>>();
        assert_eq!(positions, vec![(1, 0), (2, 1), (11, 1), (12, 2), (19, 0), (21, 0)]);
        assert_eq!(snapshot.tag_memberships[&content], vec![11]);
        let repeat = run().unwrap();
        assert!(repeat.verified);
        assert_eq!(repeat.bytes_copied, 0);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod first_sync_rewrite_tests {
    use super::*;
    use rbl_pdb::{build::FileBuilder, rows::{track_row, TrackInput}, PageType, Pdb};

    const DEVICE: u32 = 19;
    const DB: u64 = 42;
    const CONTENT: u64 = 3;

    fn check_rewrite(legacy: &TrackInput) -> Result<()> {
        check_rewrite_at(legacy, None)
    }

    fn check_rewrite_at(legacy: &TrackInput, destination: Option<&Path>) -> Result<()> {
        let (before, rewritten) = rewrite_fixture(legacy);
        before.check_baseline_except_at(None, DB, &rewritten, destination)
    }

    fn rewrite_fixture(legacy: &TrackInput) -> (Snapshot, Rewritten) {
        let mut builder = FileBuilder::new(4096);
        builder.add_table(0, &[track_row(legacy)]);
        let bytes = builder.finish();
        let pdb = Pdb::parse(&bytes).unwrap();
        let decoded = pdb.track_rows(pdb.table(PageType::Tracks).unwrap());
        assert_eq!(decoded.len(), 1);
        assert_eq!(
            (decoded[0].id, decoded[0].master_db_id, decoded[0].master_content_id),
            (DEVICE, legacy.master_db_id, legacy.master_content_id)
        );

        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), bytes).unwrap();
        let mut before = Snapshot {
            identity: BTreeMap::from([(DEVICE, (DB, CONTENT))]),
            one: Some(Library {
                tracks: vec![Track {
                    id: DEVICE,
                    title: "Selected recording".into(),
                    path: "/Contents/selected.mp3".into(),
                    analysis: "/PIONEER/USBANLZ/P001/selected/ANLZ0000.DAT".into(),
                    bpm: 12000,
                    comment: "OneLibrary edit".into(),
                    ..Default::default()
                }],
                ..Default::default()
            }),
            ..Default::default()
        };
        read_legacy_into(&mut before, file.path(), &mut Vec::new(), false).unwrap();
        assert!(matches!(first_difference(
            before.legacy.as_ref().unwrap(),
            before.one.as_ref().unwrap(),
            &Rewritten::default(),
            |_, _| None,
        ), Some(Difference::Track(_))));

        let selected = [crate::SourceTrack { id: CONTENT, ..Default::default() }];
        let rewritten = crate::reconcile::rewritten(None, &before, None, &selected, &[], DB);
        (before, rewritten)
    }

    #[test]
    fn first_sync_rewrite_refuses_a_device_id_shared_by_distinct_recordings() {
        let result = check_rewrite(&TrackInput {
            id: DEVICE,
            master_db_id: 76,
            master_content_id: 85,
            title: "Separate recording".into(),
            file_path: "/Contents/separate.mp3".into(),
            analyze_path: "/PIONEER/USBANLZ/P001/separate/ANLZ0000.DAT".into(),
            tempo_x100: 9800,
            ..Default::default()
        });
        assert!(
            matches!(&result, Err(ExportError::Conflict(detail)) if detail.contains("conflicting master IDs")),
            "{result:?}"
        );
    }

    fn same_recording() -> TrackInput {
        TrackInput {
            id: DEVICE,
            master_db_id: 42,
            master_content_id: 3,
            title: "Selected recording".into(),
            file_path: "/Contents/selected.mp3".into(),
            analyze_path: "/PIONEER/USBANLZ/P001/selected/ANLZ0000.DAT".into(),
            tempo_x100: 12000,
            ..Default::default()
        }
    }

    #[test]
    fn first_sync_rewrite_refuses_a_master_conflict_even_with_the_same_audio_path() {
        let mut track = same_recording();
        track.master_content_id = 85;
        let result = check_rewrite(&track);
        assert!(
            matches!(&result, Err(ExportError::Conflict(detail)) if detail.contains("conflicting master IDs")),
            "{result:?}"
        );
    }

    #[test]
    fn first_sync_rewrite_refuses_distinct_audio_even_with_the_same_master() {
        let root = tempfile::tempdir().unwrap();
        let contents = root.path().join("Contents");
        std::fs::create_dir(&contents).unwrap();
        std::fs::write(contents.join("selected.mp3"), b"one file").unwrap();
        std::fs::write(contents.join("separate.mp3"), b"another file").unwrap();
        let mut track = same_recording();
        track.file_path = "/Contents/separate.mp3".into();
        let result = check_rewrite_at(&track, Some(root.path()));
        assert!(
            matches!(&result, Err(ExportError::Conflict(detail)) if detail.contains("different audio paths")),
            "{result:?}"
        );
    }

    #[test]
    fn first_sync_rewrite_allows_metadata_update_of_the_same_recording() {
        check_rewrite(&same_recording()).unwrap();

        let mut track = same_recording();
        track.master_content_id = 0;
        track.file_path = "Contents/selected.mp3".into();
        check_rewrite(&track).unwrap();
    }

    #[test]
    fn first_sync_rewrite_allows_paths_verified_to_name_the_same_file() {
        let root = tempfile::tempdir().unwrap();
        let contents = root.path().join("Contents");
        std::fs::create_dir(&contents).unwrap();
        std::fs::write(contents.join("selected.mp3"), b"one file").unwrap();
        std::fs::hard_link(contents.join("selected.mp3"), contents.join("alias.mp3")).unwrap();
        let mut track = same_recording();
        track.file_path = "/Contents/alias.mp3".into();
        check_rewrite_at(&track, Some(root.path())).unwrap();
    }

    #[test]
    fn first_sync_rewrite_allows_a_missing_old_path_for_the_same_master() {
        let root = tempfile::tempdir().unwrap();
        let contents = root.path().join("Contents");
        std::fs::create_dir(&contents).unwrap();
        std::fs::write(contents.join("selected.mp3"), b"one file").unwrap();
        let mut track = same_recording();
        track.file_path = "/Contents/missing.mp3".into();
        let (before, rewritten) = rewrite_fixture(&track);
        before.check_baseline_except_at(None, DB, &rewritten, Some(root.path())).unwrap();
        before.check_baseline_except(None, DB, &rewritten).unwrap();
        assert!(matches!(
            before.check_baseline(None, DB),
            Err(ExportError::Conflict(detail)) if detail.contains("differ on") && detail.contains("file path")
        ));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod ownership_diagnostic_tests {
    use super::*;

    fn manifest(db_id: u64, tracks: usize) -> Manifest {
        let track = serde_json::json!({
            "export_id": 1, "library_id": 42, "source": "/a.mp3", "audio": "/Contents/a.mp3",
            "anlz_dir": "", "analysis": 0, "size": 1, "modified": 0, "copy_stamp": null,
        });
        serde_json::from_value(serde_json::json!({
            "version": 2, "written": "", "db_id": db_id,
            "tracks": vec![track; tracks],
            "playlists": [{"export_id": 1, "library_id": 10, "name": "Set"}],
        })).unwrap()
    }

    #[test]
    fn ids_are_truncated_in_the_log() {
        assert_eq!(short_id(0), "none");
        assert_eq!(short_id(0x1234_5678_9abc_def0), "..def0");
    }

    #[test]
    fn the_detail_names_both_owners_and_the_manifest_contents() {
        let detail = ownership_detail(&manifest(0x1111_2222, 2), 0xabcd_ef01);
        assert!(detail.contains("manifest owner ..2222"), "{detail}");
        assert!(detail.contains("selected library ..ef01"), "{detail}");
        assert!(detail.contains("2 tracks and 1 playlists"), "{detail}");
        assert!(!detail.contains("11112222") && !detail.contains("abcdef01"), "{detail}");
        assert!(ownership_detail(&manifest(0, 0), 7).contains("manifest owner none"));
    }

    #[test]
    fn the_ownership_guard_still_refuses_another_masters_manifest_and_only_that() {
        let snapshot = Snapshot::default();
        let refused = snapshot.check_baseline(Some(&manifest(1, 1)), 2);
        assert!(matches!(refused, Err(ExportError::Conflict(ref m))
            if m.starts_with("This USB belongs to a different or older unverified master library.")), "{refused:?}");
        // A stick with no manifest, the same owner, or a manifest listing nothing is accepted.
        snapshot.check_baseline(None, 2).unwrap();
        snapshot.check_baseline(Some(&manifest(2, 1)), 2).unwrap();
        let mut empty = manifest(1, 0);
        empty.playlists.clear();
        snapshot.check_baseline(Some(&empty), 2).unwrap();
    }
}
