//! Read-only inventory of the device catalog family. [OBS] rekordbox 7.3
//! stores a third encrypted database beside both player catalogs.
mod backup;
mod cues;
pub mod device_backup;
mod migration;
mod playlist_changes;
mod rename;
mod tracks;
pub(crate) use backup::verify_pending_restore;
pub(crate) use backup::{revision as files_revision, scan as catalog_files};
pub use backup::{
    backup_quiescent, restore_quiescent, restore_quiescent_checked, restore_target_revision,
    CatalogBackup,
};
pub use migration::{MigrationConflict, PlayerCatalog, PlaylistOccurrence, PlaylistVersion};
pub use playlist_changes::{ComparedPlaylist, ComparedTrack, PlaylistChanges, PlaylistConflict, PlaylistConflictReason};
pub(crate) use migration::conflicts as migration_conflicts;
pub use rename::{PlaylistRename, RenameDecision};
pub use tracks::{
    ChangeCounts, TrackChanges, TrackConflict, TrackConflictReason, TrackField, TrackFieldConflict,
    TrackFieldValue,
};
pub(crate) use tracks::paired_recording_ids;

use crate::{incremental, snapshot, ExportError, Result};
use rbl_onelibrary::{settings::StickSettings, PropertyLayout};
use serde::{Deserialize, Serialize};
use std::{collections::{BTreeMap, BTreeSet}, fs, io, path::{Path, PathBuf}};

const LEGACY: &str = "export.pdb";
const ONE: &str = "exportLibrary.db";
const CORE: &str = "exportSyncCore.db";
pub(crate) const ONE_ROLLBACK_JOURNAL: &str = "exportLibrary.db-journal";
pub(crate) const CORE_ROLLBACK_JOURNAL: &str = "exportSyncCore.db-journal";
pub(super) const PLAYER_EXPORT_JOURNALS: [&str; 2] = [ONE_ROLLBACK_JOURNAL, CORE_ROLLBACK_JOURNAL];
pub(super) const FILES: [&str; 12] = [
    LEGACY,
    "exportExt.pdb",
    "playlists3.sync",
    "playlists3Plus.sync",
    ONE,
    "exportLibrary.db-wal",
    "exportLibrary.db-shm",
    ONE_ROLLBACK_JOURNAL,
    CORE,
    "exportSyncCore.db-wal",
    "exportSyncCore.db-shm",
    CORE_ROLLBACK_JOURNAL,
];

/// Check the device's catalog directory for rollback journals before copying SQLite input.
pub fn require_no_catalog_rollback_journal(dir: &Path) -> Result<()> {
    for journal in PLAYER_EXPORT_JOURNALS {
        match fs::symlink_metadata(dir.join(journal)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
            Ok(_) => return Err(ExportError::Conflict(format!(
                "The device has a rollback journal ({journal}). Close other writers or finish device recovery in rekordbox before retrying."
            ))),
        }
    }
    Ok(())
}

/// Reject a rollback journal that appears before publication intent, even
/// while flushing the staged player databases.
pub(crate) fn protect_player_catalog_publication(files: &mut Vec<PathBuf>, required_absent: &mut BTreeSet<PathBuf>) {
    let journals: Vec<_> = files.iter()
        .filter(|path| path.file_name().is_some_and(|name| name == ONE))
        .flat_map(|path| PLAYER_EXPORT_JOURNALS.map(|name| path.with_file_name(name)))
        .collect();
    files.splice(0..0, journals.into_iter().filter(|journal| required_absent.insert(journal.clone())));
}

/// Where `path` goes in a publication: path order, except that the `-wal`
/// and `-shm` of a file named as a player catalog go just before it, the WAL
/// first. SQLite applies a WAL to the database file of its name, so a
/// publication stopped after a new catalog, with the old WAL still beside
/// it, would leave the old pages to be replayed into it [DOC: sqlite.org
/// `howtocorrupt.html`, the sections on mispairing database files and hot
/// journals and on unlinking or renaming a database file while in use].
/// [OBS 2026-12-19, generated fixture, `SQLCipher` through rusqlite 0.40: a new
/// `exportLibrary.db` beside the WAL and index of the one it replaced did
/// not open: "database disk image is malformed".] Nor does `set_aside`, or a
/// resumed rollback, put the old WAL back beside another writer's catalog;
/// `tests/onelibrary_shm.rs` stops a sync at each step around the catalog,
/// and a rollback between the catalog and its WAL, and recovers them.
pub(crate) fn publication_order(path: &Path) -> (PathBuf, u8) {
    let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
    for (suffix, rank) in [("-wal", 0), ("-shm", 1)] {
        if let Some(catalog) = name.strip_suffix(suffix).filter(|catalog| [ONE, CORE].contains(catalog)) {
            return (path.with_file_name(catalog), rank);
        }
    }
    (path.to_owned(), 2)
}

/// Revalidate the edit's inputs after flushing the staged files and before
/// recording durable publication intent. A `OneLibrary` replacement also requires
/// that both SQLite catalogs have no rollback journal on the device.
pub fn commit_player_catalogs_checked<E: From<io::Error>>(
    publication: &rbl_core::durable::Publication,
    mut files: Vec<PathBuf>,
    check: impl FnOnce() -> std::result::Result<(), E>,
) -> std::result::Result<(), E> {
    let mut required_absent = BTreeSet::new();
    protect_player_catalog_publication(&mut files, &mut required_absent);
    publication.commit_with_absent_checked(&files, &required_absent, check)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CatalogState {
    #[default]
    Empty,
    BeforeSyncCore,
    InSync,
    PendingDifferences,
    Unreadable,
    Busy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogFile {
    pub name: String,
    pub bytes: u64,
    pub coordination: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SqliteCatalog {
    pub db_version: Option<String>,
    pub app_name: Option<String>,
    pub app_version: Option<String>,
    pub recognized_73: bool,
    pub tracks: Option<usize>,
    pub playlists: Option<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogInspection {
    pub state: CatalogState,
    pub files: Vec<CatalogFile>,
    pub one_library: Option<SqliteCatalog>,
    pub sync_core: Option<SqliteCatalog>,
    pub differences: Vec<CatalogDifference>,
    #[serde(default)]
    pub publication_pending: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_changes: Option<TrackChanges>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playlist_changes: Option<PlaylistChanges>,
    pub proposed_renames: Vec<PlaylistRename>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub migration_conflicts: Vec<MigrationConflict>,
    /// Set by a mount-bound application review with an eligible writer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migration_revision: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CatalogDifference {
    MissingPlayerCatalog,
    PlayerTracks,
    PlayerPlaylists,
    PlayerHistory,
    PlayerMyTagOwner,
    SyncCoreTracks,
    SyncCorePlaylists,
    SyncCoreHistory,
    SyncCoreCues,
    SyncCoreHotCueBanks,
    SyncCoreMyTags,
    SyncCoreRecommendations,
    SyncCoreArtwork,
    SyncCoreSettings,
}

fn inventory(dir: &Path, report: &mut CatalogInspection) -> Result<()> {
    for name in FILES {
        match fs::symlink_metadata(dir.join(name)) {
            Ok(meta) if meta.is_file() => report.files.push(CatalogFile {
                name: name.into(),
                bytes: meta.len(),
                coordination: name.ends_with("-shm"),
            }),
            Ok(_) => {
                return Err(ExportError::Conflict(format!(
                    "{name} is not a regular file"
                )))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn generation(dir: &Path) -> io::Result<Vec<Option<incremental::FileRevision>>> {
    FILES
        .into_iter()
        .filter(|file| !file.ends_with("-shm"))
        .map(|file| incremental::revision_fresh(&dir.join(file)))
        .collect()
}

/// Inspects supported catalog data without running device recovery or publishing.
/// A recognized 7.3 schema is only evidence for reading `SyncCore`.
pub fn inspect(root: &Path) -> CatalogInspection {
    inspect_report(root, false)
}

/// Includes detailed first-connection playlist candidates on request.
pub fn inspect_with_migration_review(root: &Path) -> CatalogInspection {
    inspect_report(root, true)
}

fn inspect_report(root: &Path, migration_review: bool) -> CatalogInspection {
    let mut report = CatalogInspection::default();
    match inspect_into(root, &mut report, migration_review) {
        Ok(state) => {
            report.state = state;
            if state == CatalogState::Busy {
                report.proposed_renames.clear();
                report.migration_conflicts.clear();
                report.track_changes = None;
                report.playlist_changes = None;
            }
        }
        Err(error) => {
            tracing::debug!(%error, "Device catalog inspection failed");
            report.state = CatalogState::Unreadable;
            report.migration_conflicts.clear();
            report.track_changes = None;
            report.playlist_changes = None;
        }
    }
    report
}

fn inspect_into(
    root: &Path,
    report: &mut CatalogInspection,
    migration_review: bool,
) -> Result<CatalogState> {
    let volume = rbl_core::durable::VolumeIdentity::capture(root)?;
    let publication = root.join(crate::PUBLICATION);
    if publication.try_exists()? {
        report.publication_pending = true;
        return Ok(CatalogState::Busy);
    }
    let name = crate::export_root_name(root)?;
    let dir = crate::checked_under(root, &format!("{name}/rekordbox"))?;
    let before = generation(&dir)?;
    inventory(&dir, report)?;
    if publication.try_exists()? {
        report.publication_pending = true;
        return Ok(CatalogState::Busy);
    }
    // A sidecar without its main file can be a partial copy or a publication in flight.
    let present = |name: &str| report.files.iter().any(|file| file.name == name);
    for base in [ONE, CORE] {
        if !present(base)
            && ["-wal", "-journal"]
                .iter()
                .any(|suffix| present(&format!("{base}{suffix}")))
        {
            return Ok(CatalogState::Unreadable);
        }
    }
    if PLAYER_EXPORT_JOURNALS.into_iter().any(present) {
        return Ok(CatalogState::Busy);
    }
    let reads = read_catalogs(root, &dir, report, migration_review);
    report.publication_pending = publication.try_exists()?;
    if volume.check(root).is_err() || generation(&dir)? != before || report.publication_pending {
        return Ok(CatalogState::Busy);
    }
    reads
}

fn read_catalogs(
    root: &Path,
    dir: &Path,
    report: &mut CatalogInspection,
    migration_review: bool,
) -> Result<CatalogState> {
    use CatalogDifference as Difference;

    let has = |name| report.files.iter().any(|file| file.name == name);
    let core = has(CORE)
        .then(|| read_sqlite(&dir.join(CORE), &mut report.sync_core))
        .transpose();
    let one = has(ONE)
        .then(|| read_sqlite(&dir.join(ONE), &mut report.one_library))
        .transpose();
    let legacy_catalog = snapshot::read_device_catalog(&dir.join(LEGACY))?;
    let legacy = legacy_catalog.legacy.as_ref();
    let one = one?;
    let core = core?;
    if crate::ext_pdb::my_tag_owner_differs(&dir.join("exportExt.pdb"), one.as_ref().and_then(|(catalog, _)| catalog.snapshot.my_tag_owner))? {
        report.differences.push(Difference::PlayerMyTagOwner);
    }
    let Some((core_data, core_settings)) = core else {
        if let (Some(legacy), Some((one_data, _))) = (legacy, &one) {
            let one = &one_data.snapshot;
            if let Some(player) = &one.one {
                let matched = snapshot::checked_equivalent_track_ids(
                    root, legacy, player, &legacy_catalog.legacy_identity, &one.identity,
                );
                if matched.is_none() {
                    report.differences.push(Difference::PlayerTracks);
                }
                if matched.as_ref().map_or_else(
                    || legacy.playlists != player.playlists,
                    |ids| !snapshot::same_playlist_projection(&legacy.playlists, &player.playlists, ids),
                ) {
                    report.differences.push(Difference::PlayerPlaylists);
                }
                if player_history_differs(
                    [(legacy, &legacy_catalog.legacy_identity), (player, &one.identity)],
                    &legacy_catalog.legacy_history, &one.history,
                ) {
                    report.differences.push(Difference::PlayerHistory);
                }
                if migration_review {
                    report.migration_conflicts = migration::conflicts(legacy, player);
                }
            }
        }
        return Ok(if legacy.is_some() || one.is_some() {
            CatalogState::BeforeSyncCore
        } else {
            CatalogState::Empty
        });
    };
    let (Some(legacy), Some((one_data, one_settings))) = (legacy, one) else {
        report.differences.push(Difference::MissingPlayerCatalog);
        return Ok(CatalogState::PendingDifferences);
    };
    let (core, one) = (&core_data.snapshot, &one_data.snapshot);
    let Some(one_library) = &one.one else {
        return Ok(CatalogState::Unreadable);
    };
    let Some(core_library) = &core.one else {
        return Ok(CatalogState::Unreadable);
    };
    let recognized = report
        .sync_core
        .as_ref()
        .is_some_and(|catalog| catalog.recognized_73);
    let player_catalogs = [(legacy, &legacy_catalog.legacy_identity), (one_library, &one.identity)];
    let sqlite_catalogs = [(core_library, &core.identity), (one_library, &one.identity)];
    // Track equality includes all compared metadata fields.
    // SyncCore and OneLibrary must also carry the same Collection identities.
    let legacy_ids = if recognized && legacy.tracks != one_library.tracks {
        snapshot::checked_equivalent_track_ids(
            root, legacy, one_library, &legacy_catalog.legacy_identity, &one.identity,
        )
    } else {
        None
    };
    let core_ids = if recognized && core_library.tracks != one_library.tracks {
        matching_sync_core_ids(root, sqlite_catalogs)
    } else {
        None
    };
    let same_playlists = |library: &snapshot::Library, ids: Option<&BTreeMap<u32, u32>>| {
        ids.map_or_else(
            || library.playlists == one_library.playlists,
            |ids| snapshot::same_playlist_projection(&library.playlists, &one_library.playlists, ids),
        ) || (recognized && playlist_changes::same_tree(library, one_library, ids))
    };
    if legacy_ids.is_none() && (legacy.tracks != one_library.tracks || legacy.tracks.iter().any(|track| {
        legacy_catalog.legacy_identity.get(&track.id).zip(one.identity.get(&track.id))
            .is_some_and(|(&left, &right)| snapshot::conflicting_owners(left, right))
    })) {
        report.differences.push(Difference::PlayerTracks);
    }
    let legacy_ids = recording_ids(root, recognized, player_catalogs, legacy_ids);
    if !same_playlists(legacy, legacy_ids.as_ref()) {
        report.differences.push(Difference::PlayerPlaylists);
    }
    if core_ids.is_none() && (core_library.tracks != one_library.tracks || core.identity != one.identity) {
        report.differences.push(Difference::SyncCoreTracks);
    }
    if player_history_differs(player_catalogs, &legacy_catalog.legacy_history, &one.history) {
        report.differences.push(Difference::PlayerHistory);
    }
    let core_ids = recording_ids(root, recognized, sqlite_catalogs, core_ids);
    if !same_playlists(core_library, core_ids.as_ref()) {
        report.differences.push(Difference::SyncCorePlaylists);
    }
    compare_sync_core_metadata(&core_data, &one_data, core_ids.as_ref(), recognized, &mut report.differences);
    if core_settings != one_settings {
        report.differences.push(Difference::SyncCoreSettings);
    }
    if recognized && report.differences.iter().any(|difference| {
        matches!(difference, Difference::PlayerPlaylists | Difference::SyncCorePlaylists)
    }) {
        report.playlist_changes = Some(playlist_changes::compare(root, [
            (core_library, &core.identity),
            (legacy, &legacy_catalog.legacy_identity),
            (one_library, &one.identity),
        ]));
    }
    if recognized
        && report.differences.iter().any(|difference| {
            matches!(
                difference,
                Difference::PlayerTracks | Difference::SyncCoreTracks
            )
        })
    {
        report.track_changes = Some(tracks::compare(root, [
            (core_library, &core.identity),
            (legacy, &legacy_catalog.legacy_identity),
            (one_library, &one.identity),
        ]));
    }
    if recognized
        && report.differences.iter().all(|difference| {
            matches!(
                difference,
                Difference::PlayerPlaylists | Difference::SyncCorePlaylists
            )
        })
    {
        report.proposed_renames = rename::compare(legacy, one_library, core_library);
    }
    Ok(if report.differences.is_empty() {
        CatalogState::InSync
    } else {
        CatalogState::PendingDifferences
    })
}

fn recording_ids(
    root: &Path,
    recognized: bool,
    catalogs @ [(source, _), (target, _)]: [tracks::Catalog<'_>; 2],
    equivalent_ids: Option<BTreeMap<u32, u32>>,
) -> Option<BTreeMap<u32, u32>> {
    equivalent_ids.or_else(|| {
        (recognized && source.tracks != target.tracks).then(|| tracks::verified_recording_ids(root, catalogs))
    })
}

fn matching_sync_core_ids(
    root: &Path,
    [(core, core_owners), (one, one_owners)]: [tracks::Catalog<'_>; 2],
) -> Option<BTreeMap<u32, u32>> {
    let ids = snapshot::checked_equivalent_track_ids(root, core, one, core_owners, one_owners)?;
    (core_owners.len() == one_owners.len() && core_owners.iter().all(|(id, owner)| {
        ids.get(id).and_then(|paired| one_owners.get(paired)) == Some(owner)
    })).then_some(ids)
}

fn compare_sync_core_metadata(
    core_data: &snapshot::InspectedSqliteCatalog,
    one_data: &snapshot::InspectedSqliteCatalog,
    ids: Option<&BTreeMap<u32, u32>>,
    recognized: bool,
    differences: &mut Vec<CatalogDifference>,
) {
    let (core, one) = (&core_data.snapshot, &one_data.snapshot);
    let history_matches = ids.map_or_else(
        || core.history == one.history,
        |ids| core.history.len() == one.history.len() && core.history.iter().zip(&one.history).all(|(a, b)| {
            a.id == b.id && a.parent == b.parent && a.name == b.name && a.folder == b.folder
                && a.sequence == b.sequence && snapshot::same_track_projection(&a.tracks, &b.tracks, ids)
        }),
    );
    let tags_match = ids.map_or_else(
        || core.tag_memberships == one.tag_memberships,
        |ids| core.tag_memberships.len() == one.tag_memberships.len()
            && core.tag_memberships.iter().all(|(track, tags)| {
                ids.get(track).and_then(|id| one.tag_memberships.get(id)) == Some(tags)
            }),
    );
    if !history_matches || core_data.history_positions != one_data.history_positions {
        differences.push(CatalogDifference::SyncCoreHistory);
    }
    cues::compare(core_data, one_data, ids, recognized, differences);
    if core.my_tags != one.my_tags || core.my_tag_owner != one.my_tag_owner || !tags_match {
        differences.push(CatalogDifference::SyncCoreMyTags);
    }
    let recommendations_match = ids.map_or_else(
        || core.recommendations == one.recommendations,
        |ids| {
            let Some(mut projected) = core.recommendations.iter().map(|row| row.remap(ids)).collect::<Option<Vec<_>>>() else { return false };
            projected.sort_unstable();
            projected == one.recommendations
        },
    );
    if !recommendations_match {
        differences.push(CatalogDifference::SyncCoreRecommendations);
    }
    if !same_artwork(core_data, one_data, ids, recognized) {
        differences.push(CatalogDifference::SyncCoreArtwork);
    }
}

fn same_artwork(
    core: &snapshot::InspectedSqliteCatalog,
    one: &snapshot::InspectedSqliteCatalog,
    track_ids: Option<&BTreeMap<u32, u32>>,
    recognized: bool,
) -> bool {
    fn same_links(
        source: &BTreeMap<u32, Option<String>>,
        target: &BTreeMap<u32, Option<String>>,
        ids: Option<&BTreeMap<u32, u32>>,
    ) -> bool {
        ids.map_or_else(|| source == target, |ids| {
            source.len() == target.len() && source.iter().all(|(id, path)| {
                ids.get(id).and_then(|target_id| target.get(target_id)) == Some(path)
            })
        })
    }

    let source = &core.snapshot.playlist_artwork;
    let target = &one.snapshot.playlist_artwork;
    let playlists_match = if !recognized || (source.is_empty() && target.is_empty()) {
        source == target
    } else if let (Some(core), Some(one)) = (&core.snapshot.one, &one.snapshot.one) {
        let same_playlist_ids = track_ids.map_or_else(
            || core.playlists == one.playlists,
            |ids| snapshot::same_playlist_projection(&core.playlists, &one.playlists, ids),
        );
        if same_playlist_ids {
            source == target
        } else {
            let ids = playlist_changes::paired_playlist_ids(core, one, track_ids);
            same_links(source, target, Some(&ids))
        }
    } else {
        false
    };
    playlists_match
        && same_links(&core.track_artwork, &one.track_artwork, track_ids)
        && same_links(&core.snapshot.album_artwork_by_track, &one.snapshot.album_artwork_by_track, track_ids)
}

fn player_history_differs(
    catalogs: [tracks::Catalog<'_>; 2],
    legacy_history: &[snapshot::History],
    one_history: &[snapshot::History],
) -> bool {
    fn sessions(
        history: &[snapshot::History],
        recording: impl Fn(u32) -> Option<u32>,
    ) -> Option<Vec<(&str, Vec<u32>)>> {
        let mut rows: Vec<_> = history
            .iter()
            .filter(|session| !session.folder)
            .map(|session| {
                let ordered = session.tracks.iter().copied().map(&recording).collect::<Option<Vec<_>>>()?;
                Some((session.name.as_str(), ordered))
            })
            .collect::<Option<_>>()?;
        rows.sort_unstable();
        Some(rows)
    }

    if legacy_history.is_empty() && one_history.is_empty() {
        return false;
    }
    // A history comparison is meaningful when its plays have matching
    // recordings in both catalogs, even if their content IDs differ.
    let legacy_to_one = paired_recording_ids(catalogs);
    let one_ids: std::collections::BTreeSet<_> = legacy_to_one.values().copied().collect();
    sessions(legacy_history, |id| legacy_to_one.get(&id).copied())
        .zip(sessions(one_history, |id| one_ids.contains(&id).then_some(id)))
        .is_some_and(|(legacy, one)| legacy != one)
}

fn read_sqlite(
    path: &Path,
    metadata: &mut Option<SqliteCatalog>,
) -> Result<(snapshot::InspectedSqliteCatalog, StickSettings)> {
    let sql = |error: rusqlite::Error| ExportError::OneLibraryRead(error.to_string());
    let copy = snapshot::open_catalog_copy(path)?;
    let db = copy.database();
    snapshot::begin_catalog_read(db)?;
    let layout = db
        .property_layout()
        .map_err(|error| ExportError::OneLibraryRead(error.to_string()))?;
    let columns = if layout == PropertyLayout::Extended {
        "CAST(appName AS TEXT), CAST(appVersion AS TEXT)"
    } else {
        "NULL, NULL"
    };
    let (db_version, app_name, app_version): (Option<String>, Option<String>, Option<String>) = db
        .connection()
        .query_row(
            &format!("SELECT CAST(dbVersion AS TEXT), {columns} FROM property LIMIT 1"),
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .map_err(sql)?;
    // [OBS] The tested 7.3.0.0379 exports use this version tuple.
    let recognized_73 = db_version.as_deref() == Some("1000")
        && app_name.as_deref() == Some("rekordbox")
        && app_version.as_deref() == Some("70300");
    let entry = metadata.insert(SqliteCatalog {
        db_version,
        app_name,
        app_version,
        recognized_73: false,
        tracks: None,
        playlists: None,
    });
    snapshot::validate_one_schema(db, entry.db_version.as_deref().unwrap_or_default())?;
    let data = snapshot::read_sqlite_snapshot(db)?;
    entry.recognized_73 = recognized_73;
    if let Some(library) = &data.snapshot.one {
        entry.tracks = Some(library.tracks.len());
        entry.playlists = Some(library.playlists.len());
    }
    let mut settings = StickSettings::read_from(db.connection())
        .map_err(|error| ExportError::OneLibraryRead(error.to_string()))?;
    // Version metadata is available separately from the editable settings.
    settings.property_7_3 = None;
    Ok((data, settings))
}

#[cfg(test)]
mod tests {
    use super::publication_order;
    use std::path::PathBuf;

    #[test]
    fn each_catalog_follows_its_wal_and_index_and_the_rest_keeps_path_order() {
        let mut files: Vec<PathBuf> = [
            "PIONEER/rekordbox/exportSyncCore.db",
            "PIONEER/rekordbox/exportSyncCore.db-shm",
            "PIONEER/rekordbox/exportLibrary.db-shm",
            "PIONEER/rekordbox/exportLibrary.db",
            "PIONEER/rekordbox/export.pdb",
            "PIONEER/rekordbox/exportLibrary.db-wal",
            "PIONEER/rekordbox/exportSyncCore.db-wal",
            "Contents/Artist/Album/Mix-wal",
            "Contents/Artist/Album/Mix 2.mp3",
            "Contents/Artist/Album/Mix",
        ]
        .map(PathBuf::from)
        .into();
        files.sort_by_cached_key(|path| publication_order(path));
        let expected = [
            // A file that is only named like a WAL keeps its place.
            "Contents/Artist/Album/Mix",
            "Contents/Artist/Album/Mix 2.mp3",
            "Contents/Artist/Album/Mix-wal",
            "PIONEER/rekordbox/export.pdb",
            "PIONEER/rekordbox/exportLibrary.db-wal",
            "PIONEER/rekordbox/exportLibrary.db-shm",
            "PIONEER/rekordbox/exportLibrary.db",
            "PIONEER/rekordbox/exportSyncCore.db-wal",
            "PIONEER/rekordbox/exportSyncCore.db-shm",
            "PIONEER/rekordbox/exportSyncCore.db",
        ];
        assert_eq!(files, expected.map(PathBuf::from));
    }
}
