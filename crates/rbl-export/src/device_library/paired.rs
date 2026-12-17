//! One publication of playlist edits across the two compatible catalogs.
use super::{
    db_dir, one_change, one_write_error, ordinal_parents, plan, read_catalog, refused, Applied,
    Edit, Format, Library, Node, PUBLICATION,
};
use crate::{catalogs, incremental, snapshot, Result};
use rbl_core::durable::{self, Publication, VolumeIdentity};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

pub(super) fn supported_before_sync_core(report: &catalogs::CatalogInspection) -> bool {
    report.state == catalogs::CatalogState::BeforeSyncCore
        && report.one_library.as_ref().is_none_or(|catalog| {
            catalog
                .app_version
                .as_ref()
                .is_none_or(|version| version.parse::<u32>().is_ok_and(|version| version < 70300))
        })
}

fn stale() -> crate::ExportError {
    refused("The device catalogs changed. Reopen the device and try again.")
}

/// Binds a browser revision to both the catalog files and the mounted root.
pub fn revision_for(root: &Path) -> Result<String> {
    let catalogs = catalogs::restore_target_revision(root)?;
    let file = durable::volume_revision_identity(root)?;
    revision(file, catalogs)
}

fn revision(file: durable::FileIdentity, catalogs: String) -> Result<String> {
    let receipt = serde_json::to_vec(&(file, catalogs)).map_err(std::io::Error::other)?;
    Ok(blake3::hash(&receipt).to_hex().to_string())
}

pub(super) fn track_ids(root: &Path, snapshot: &snapshot::Snapshot) -> Option<BTreeMap<u32, u32>> {
    snapshot::checked_equivalent_track_ids(
        root,
        snapshot.legacy.as_ref()?,
        snapshot.one.as_ref()?,
        &snapshot.legacy_identity,
        &snapshot.identity,
    )
}

pub(super) fn compatible_pair(root: &Path) -> Result<(snapshot::Library, bool)> {
    let report = catalogs::inspect(root);
    let can_remove = supported_before_sync_core(&report);
    if !matches!(
        report.state,
        catalogs::CatalogState::BeforeSyncCore | catalogs::CatalogState::InSync
    ) {
        return Err(refused("Both device catalogs must be readable and reconciled before reviewing duplicate playlists."));
    }
    let snapshot = snapshot::Snapshot::read(root)?;
    let ids = track_ids(root, &snapshot);
    let (Some(left), Some(right)) = (snapshot.legacy, snapshot.one) else {
        return Err(refused(
            "Both player catalogs are required to review duplicate playlists.",
        ));
    };
    if !ids.as_ref().is_some_and(|map| {
        snapshot::same_playlist_projection(&left.playlists, &right.playlists, map)
    }) {
        return Err(refused("Both device catalogs must be readable and reconciled before reviewing duplicate playlists."));
    }
    let folders: BTreeSet<_> = right
        .playlists
        .iter()
        .filter(|list| list.folder)
        .map(|list| list.id)
        .collect();
    let tracks: BTreeSet<_> = right.tracks.iter().map(|track| track.id).collect();
    let paths: BTreeSet<_> = right
        .tracks
        .iter()
        .map(|track| crate::path_key(&track.path))
        .collect();
    if tracks.len() != right.tracks.len()
        || paths.len() != tracks.len()
        || paths.contains("")
        || right
            .playlists
            .iter()
            .flat_map(|list| &list.tracks)
            .any(|id| !tracks.contains(id))
    {
        return Err(refused(
            "This device has ambiguous track links. Review its catalogs before editing.",
        ));
    }
    if right
        .playlists
        .iter()
        .any(|list| list.parent != 0 && (list.parent == list.id || !folders.contains(&list.parent)))
    {
        return Err(refused(
            "Repair the device's playlist folders before reviewing duplicate playlists.",
        ));
    }
    Ok((right, can_remove))
}

/// The exact catalog revision a coordinated playlist edit may target.
pub fn paired_edit_revision(root: &Path) -> Result<Option<String>> {
    let volume = VolumeIdentity::capture(root)?;
    let _lease = durable::read_lease(root)?;
    let revision = revision_for(root)?;
    let (_, can_edit) = compatible_pair(root)?;
    volume.check(root)?;
    if revision != revision_for(root)? {
        return Err(stale());
    }
    Ok(can_edit.then_some(revision))
}

/// Read the write binding for the logical tree, including older single-catalog media.
pub fn logical_edit_revision(root: &Path) -> Result<Option<String>> {
    if super::formats(root).len() > 1 {
        return paired_edit_revision(root);
    }
    let volume = VolumeIdentity::capture(root)?;
    let _lease = durable::read_lease(root)?;
    let revision = revision_for(root)?;
    let report = catalogs::inspect(root);
    volume.check(root)?;
    if revision != revision_for(root)? {
        return Err(stale());
    }
    Ok(supported_before_sync_core(&report).then_some(revision))
}

/// Apply an edit to an already equivalent pair. `SyncCore` changes are gated
/// until the write contract has been verified with rekordbox.
pub fn apply_paired(root: &Path, revision: &str, edit: &Edit) -> Result<Applied> {
    let volume = VolumeIdentity::capture(root)?;
    let publication = Publication::new_checked(root, PUBLICATION, &volume)?;
    if revision != revision_for(root)? {
        return Err(stale());
    }
    if !compatible_pair(root)?.1 {
        return Err(refused(
            "This device requires catalog reconciliation before its playlists can be changed.",
        ));
    }
    publish_pair(
        root,
        &volume,
        revision,
        &publication,
        std::slice::from_ref(edit),
    )
}

fn planned(current: &Library, edits: &[Edit]) -> Result<(Vec<Node>, BTreeSet<u32>, Applied)> {
    let tracks = current.tracks.iter().map(|track| track.id).collect();
    let mut nodes = current.nodes.clone();
    let mut parents = BTreeSet::new();
    let mut applied = Applied::default();
    for edit in edits {
        let (next, result) = plan(&nodes, &tracks, edit)?;
        if result.changed != 0 {
            parents.extend(ordinal_parents(&nodes, edit));
        }
        nodes = next;
        applied.id = result.id;
        applied.changed += result.changed;
    }
    Ok((nodes, parents, applied))
}

/// The caller holds the bound publication lease and has verified the starting
/// catalog pair and its operation-specific preconditions.
pub(super) fn publish_pair(
    root: &Path,
    volume: &VolumeIdentity,
    revision: &str,
    publication: &Publication,
    edits: &[Edit],
) -> Result<Applied> {
    let dir = db_dir(root)?;
    let legacy_name = Format::DeviceLibrary.file_name();
    let one_name = Format::OneLibrary.file_name();
    let legacy = read_catalog(&dir.join(legacy_name), Format::DeviceLibrary)?;
    let one = read_catalog(&dir.join(one_name), Format::OneLibrary)?;
    let ids = track_ids(root, &snapshot::Snapshot::read(root)?).ok_or_else(|| {
        refused("The device's track links changed. Reopen the device and try again.")
    })?;
    let mut normalized_legacy = legacy.clone();
    remap_memberships(&mut normalized_legacy.nodes, &ids)?;
    for track in &mut normalized_legacy.tracks {
        track.id = mapped_track(track.id, &ids)?;
    }
    let (mut legacy_after, _, legacy_result) = planned(&normalized_legacy, edits)?;
    let reverse = ids.into_iter().map(|(legacy, one)| (one, legacy)).collect();
    remap_memberships(&mut legacy_after, &reverse)?;
    let (one_after, parents, result) = planned(&one, edits)?;
    let disagree = || refused("The planned device catalogs disagree. Nothing was published.");
    if result != legacy_result {
        return Err(disagree());
    }
    if result.changed == 0 {
        return Ok(result);
    }
    let pair = PairTrees {
        legacy: &legacy.nodes,
        one: &one.nodes,
        legacy_after: &legacy_after,
        one_after: &one_after,
        one_parents: &parents,
        legacy_fresh: &BTreeSet::new(),
        one_predecessors: &BTreeMap::new(),
        return_revision: false,
    };
    publish_trees(root, volume, revision, publication, &pair)?;
    Ok(result)
}

pub(super) struct PairTrees<'a> {
    pub legacy: &'a [Node],
    pub one: &'a [Node],
    pub legacy_after: &'a [Node],
    pub one_after: &'a [Node],
    pub one_parents: &'a BTreeSet<u32>,
    /// IDs reused for a different logical row in the Device Library tree.
    pub legacy_fresh: &'a BTreeSet<u32>,
    pub one_predecessors: &'a BTreeMap<i64, i64>,
    /// Capture the output revision when an export is waiting for this edit.
    pub return_revision: bool,
}

pub(super) fn publish_trees(
    root: &Path,
    volume: &VolumeIdentity,
    expected_revision: &str,
    publication: &Publication,
    pair: &PairTrees<'_>,
) -> Result<Option<String>> {
    let dir = db_dir(root)?;
    let relative = dir.strip_prefix(root).map_err(std::io::Error::other)?;
    let staged = publication.stage().join(relative);
    let legacy_name = Format::DeviceLibrary.file_name();
    let one_name = Format::OneLibrary.file_name();
    durable::create_dir_all(&staged)?;
    let next = super::rewrite_pdb_with_fresh_rows(
        &fs::read(dir.join(legacy_name))?,
        pair.legacy,
        pair.legacy_after,
        pair.legacy_fresh,
    )?;
    durable::write(&staged.join(legacy_name), &next)?;

    let wal = format!("{one_name}-wal");
    let shm = format!("{one_name}-shm");
    let one_path = staged.join(one_name);
    fs::copy(dir.join(one_name), &one_path)?;
    if dir.join(&wal).is_file() {
        fs::copy(dir.join(&wal), staged.join(&wal))?;
    }
    let mut change = one_change(pair.one, pair.one_after, pair.one_parents);
    change.inherit_metadata.clone_from(pair.one_predecessors);
    rbl_onelibrary::playlists::apply(&one_path, &change).map_err(one_write_error)?;
    super::check_written(
        &read_catalog(&one_path, Format::OneLibrary)?.nodes,
        pair.one_after,
    )?;
    let root_name = crate::export_root_name(root)?;
    let verified = snapshot::Snapshot::read_at(publication.stage(), root_name)?;
    if !track_ids(root, &verified).is_some_and(|ids| {
        verified
            .legacy
            .as_ref()
            .zip(verified.one.as_ref())
            .is_some_and(|(legacy, one)| {
                snapshot::same_playlist_projection(&legacy.playlists, &one.playlists, &ids)
            })
    }) {
        return Err(refused(
            "The planned device catalogs disagree. Nothing was published.",
        ));
    }
    for sidecar in [&wal, &shm] {
        match fs::remove_file(staged.join(sidecar)) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    volume.check(root)?;
    if crate::export_root_name(root)? != root_name {
        return Err(stale());
    }
    let mut files = catalogs::catalog_files(root, root_name)?;
    let identity = durable::volume_revision_identity(root)?;
    if expected_revision != revision(identity, catalogs::files_revision(&files)?)? {
        return Err(stale());
    }
    let published_revision = if pair.return_revision {
        for file in [legacy_name, one_name] {
            let digest = incremental::content_digest(&staged.join(file))?.ok_or_else(stale)?;
            files.insert(format!("{root_name}/rekordbox/{file}"), Some(digest));
        }
        files.insert(format!("{root_name}/rekordbox/{wal}"), None);
        Some(revision(identity, catalogs::files_revision(&files)?)?)
    } else {
        None
    };
    catalogs::commit_player_catalogs_checked(publication, vec![
        relative.join(legacy_name),
        relative.join(wal),
        relative.join(shm),
        relative.join(one_name),
    ], || -> Result<()> {
        volume.check(root)?;
        if revision_for(root)? != expected_revision {
            return Err(stale());
        }
        Ok(())
    })?;
    Ok(published_revision)
}

fn mapped_track(id: u32, ids: &BTreeMap<u32, u32>) -> Result<u32> {
    ids.get(&id).copied().ok_or_else(|| {
        refused("The device's playlist contains an unmatched track. Nothing was published.")
    })
}

pub(super) fn remap_memberships(nodes: &mut [Node], ids: &BTreeMap<u32, u32>) -> Result<()> {
    for id in nodes.iter_mut().flat_map(|node| &mut node.tracks) {
        *id = mapped_track(*id, ids)?;
    }
    Ok(())
}
