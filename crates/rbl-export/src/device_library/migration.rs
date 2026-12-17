//! Explicit adoption of an older pair's reviewed playlists.
//! [UNKNOWN] How to initialize or advance rekordbox 7.3's `SyncCore` state.
use super::{db_dir, paired, read_catalog, refused, Format, Node, PUBLICATION};
use crate::{catalogs, path_key, snapshot, Result};
use rbl_core::durable::{self, Publication, VolumeIdentity};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use catalogs::{MigrationConflict, PlayerCatalog};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrationChoice {
    pub catalog: PlayerCatalog,
    pub id: u32,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistMigrationPreview {
    pub revision: String,
    pub conflicts: Vec<MigrationConflict>,
}

struct Input {
    legacy: Vec<Node>,
    one: Vec<Node>,
    conflicts: Vec<MigrationConflict>,
    legacy_to_one: BTreeMap<u32, u32>,
    managed: BTreeSet<u32>,
    baseline: Option<snapshot::Snapshot>,
}

fn stale() -> crate::ExportError {
    refused("The device changed. Open the playlist review again.")
}

fn read_input(root: &Path) -> Result<Input> {
    let report = catalogs::inspect(root);
    if !paired::supported_before_sync_core(&report) {
        return Err(refused(
            "The device's playlist catalogs cannot be published through this review.",
        ));
    }
    let snapshot = snapshot::Snapshot::read(root)?;
    let (Some(legacy), Some(one)) = (&snapshot.legacy, &snapshot.one) else {
        return Err(refused("This playlist review needs both player catalogs."));
    };
    let legacy_to_one = paired::track_ids(root, &snapshot).ok_or_else(|| {
        refused("Resolve the device's track differences before publishing its playlists.")
    })?;
    let dir = db_dir(root)?;
    let manifest = crate::Manifest::load(root);
    let nodes = |format: Format| {
        read_catalog(&dir.join(format.file_name()), format).map(|catalog| catalog.nodes)
    };
    let input = Input {
        legacy: nodes(Format::DeviceLibrary)?,
        one: nodes(Format::OneLibrary)?,
        conflicts: catalogs::migration_conflicts(legacy, one),
        legacy_to_one,
        managed: manifest
            .iter()
            .flat_map(|m| &m.playlists)
            .filter(|playlist| !playlist.device_only)
            .map(|playlist| playlist.export_id)
            .collect(),
        baseline: manifest.and_then(|m| m.baseline),
    };
    validate_tree(
        &input.legacy,
        &legacy.playlists,
        &input.legacy_to_one.keys().copied().collect(),
    )?;
    validate_tree(
        &input.one,
        &one.playlists,
        &input.legacy_to_one.values().copied().collect(),
    )?;
    Ok(input)
}

fn validate_tree(nodes: &[Node], raw: &[snapshot::Playlist], tracks: &BTreeSet<u32>) -> Result<()> {
    let parents: BTreeMap<_, _> = raw.iter().map(|node| (node.id, node.parent)).collect();
    let mut used = BTreeSet::from([0]);
    let mut folders = BTreeSet::from([0]);
    let mut sibling_folders = BTreeSet::new();
    for node in nodes {
        if !used.insert(node.id)
            || parents.get(&node.id) != Some(&node.parent)
            || !folders.contains(&node.parent)
            || node.tracks.iter().any(|id| !tracks.contains(id))
        {
            return Err(refused(
                "Repair the device's playlist links before publishing its playlists.",
            ));
        }
        if node.folder {
            if !sibling_folders.insert((node.parent, path_key(&node.name))) {
                return Err(refused("The device has folders with ambiguous names."));
            }
            folders.insert(node.id);
        }
    }
    Ok(())
}

/// Bind the review to a mount and the exact catalog files read for it.
pub fn review_playlist_migration(
    root: &Path,
    volume: &VolumeIdentity,
) -> Result<PlaylistMigrationPreview> {
    volume.check(root)?;
    let _lease = durable::read_lease(root)?;
    let revision = paired::revision_for(root)?;
    let input = read_input(root)?;
    volume.check(root)?;
    if revision != paired::revision_for(root)? {
        return Err(stale());
    }
    Ok(PlaylistMigrationPreview {
        revision,
        conflicts: input.conflicts,
    })
}

pub struct AppliedPlaylistMigration {
    pub backup: Option<PathBuf>,
    /// Fingerprint of the files just published, derived from the staged images.
    pub revision: String,
}

/// Archive the pre-review generation and publish the two verified playlist
/// tables together. Media and all other domains remain outside this operation.
pub fn apply_playlist_migration(
    root: &Path,
    backup_parent: &Path,
    volume_id: &str,
    volume: &VolumeIdentity,
    revision: &str,
    excluded: &BTreeSet<MigrationChoice>,
) -> Result<AppliedPlaylistMigration> {
    let publication = Publication::new_checked(root, PUBLICATION, volume)?;
    if revision != paired::revision_for(root)? {
        return Err(stale());
    }
    let input = read_input(root)?;
    let mut normalized = input.legacy.clone();
    paired::remap_memberships(&mut normalized, &input.legacy_to_one)?;
    if normalized == input.one && input.conflicts.is_empty() && excluded.is_empty() {
        if revision != paired::revision_for(root)? {
            return Err(stale());
        }
        return Ok(AppliedPlaylistMigration { backup: None, revision: revision.to_owned() });
    }
    let merged = merge(&input, &normalized, excluded)?;
    let reverse = input
        .legacy_to_one
        .iter()
        .map(|(&legacy, &one)| (one, legacy))
        .collect();
    let mut classic_after = merged.nodes.clone();
    paired::remap_memberships(&mut classic_after, &reverse)?;
    let parent_ids = merged.nodes.iter().map(|node| node.parent).collect();
    let pair = paired::PairTrees {
        legacy: &input.legacy,
        one: &input.one,
        legacy_after: &classic_after,
        one_after: &merged.nodes,
        one_parents: &parent_ids,
        legacy_fresh: &merged.legacy_fresh,
        one_predecessors: &merged.one_predecessors,
        return_revision: true,
    };
    volume.check(root)?;
    if revision != paired::revision_for(root)? {
        return Err(stale());
    }
    let backup = catalogs::backup_quiescent(root, backup_parent, volume_id, volume)?;
    let revision = paired::publish_trees(root, volume, revision, &publication, &pair)?.ok_or_else(stale)?;
    Ok(AppliedPlaylistMigration { backup: Some(backup), revision })
}

fn names(
    input: &Input,
    excluded: &BTreeSet<MigrationChoice>,
) -> Result<BTreeMap<MigrationChoice, String>> {
    let mut names = BTreeMap::new();
    let mut found = 0;
    for conflict in &input.conflicts {
        let retained: Vec<_> = conflict
            .versions
            .iter()
            .filter(|version| {
                let keep = !excluded.contains(&MigrationChoice {
                    catalog: version.catalog,
                    id: version.id,
                });
                found += usize::from(!keep);
                keep
            })
            .collect();
        if retained.is_empty() {
            return Err(refused(
                "Keep at least one version of every reviewed playlist.",
            ));
        }
        for version in &retained {
            let name = if retained.len() == 1 {
                &conflict.name
            } else {
                &version.keep_all_name
            };
            names.insert(
                MigrationChoice {
                    catalog: version.catalog,
                    id: version.id,
                },
                name.clone(),
            );
        }
    }
    if found != excluded.len() {
        return Err(stale());
    }
    Ok(names)
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Match<'a> {
    parent: u32,
    name: &'a str,
    folder: bool,
    tracks: &'a [u32],
}

struct Merged {
    nodes: Vec<Node>,
    legacy_fresh: BTreeSet<u32>,
    one_predecessors: BTreeMap<i64, i64>,
}

fn keeps_master_id(
    input: &Input,
    choice: MigrationChoice,
    node: &Node,
    name: &str,
    reviewed: bool,
) -> bool {
    if !reviewed || !input.managed.contains(&choice.id) {
        return true;
    }
    let Some(baseline) = &input.baseline else {
        return false;
    };
    let library = match choice.catalog {
        PlayerCatalog::DeviceLibrary => &baseline.legacy,
        PlayerCatalog::OneLibrary => &baseline.one,
    };
    library.as_ref().is_some_and(|library| {
        library.playlists.iter().any(|old| {
            old.id == node.id
                && old.name == name
                && old.parent == node.parent
                && old.tracks == node.tracks
        })
    })
}

fn merge(
    input: &Input,
    normalized_legacy: &[Node],
    excluded: &BTreeSet<MigrationChoice>,
) -> Result<Merged> {
    let names = names(input, excluded)?;
    let mut indices: BTreeMap<_, BTreeSet<u32>> = BTreeMap::new();
    let mut output = Vec::new();
    let one_ids: BTreeSet<_> = input.one.iter().map(|node| node.id).collect();
    let legacy_ids: BTreeSet<_> = input.legacy.iter().map(|node| node.id).collect();
    let mut spare = (1..=u32::MAX).filter(|id| {
        !legacy_ids.contains(id) && !one_ids.contains(id) && !input.managed.contains(id)
    });
    let mut next_id = || {
        spare
            .next()
            .ok_or_else(|| refused("The device has no free playlist IDs."))
    };
    let mut occupied = BTreeSet::new();
    let mut one_predecessors = BTreeMap::new();
    for node in &input.one {
        let choice = MigrationChoice {
            catalog: PlayerCatalog::OneLibrary,
            id: node.id,
        };
        if excluded.contains(&choice) {
            continue;
        }
        if !names.contains_key(&choice) {
            indices
                .entry(Match {
                    parent: node.parent,
                    name: &node.name,
                    folder: node.folder,
                    tracks: &node.tracks,
                })
                .or_default()
                .insert(node.id);
        }
        let mut node = node.clone();
        if let Some(name) = names.get(&choice) {
            if !keeps_master_id(input, choice, &node, name, true) {
                node.id = next_id()?;
                one_predecessors.insert(i64::from(node.id), i64::from(choice.id));
            }
            node.name.clone_from(name);
        }
        occupied.insert(node.id);
        output.push(node);
    }
    let mut aligned = BTreeMap::from([(0, 0)]);
    for (raw, node) in input.legacy.iter().zip(normalized_legacy) {
        let choice = MigrationChoice {
            catalog: PlayerCatalog::DeviceLibrary,
            id: node.id,
        };
        if excluded.contains(&choice) {
            continue;
        }
        let parent = *aligned.get(&node.parent).ok_or_else(stale)?;
        let key = Match {
            parent,
            name: &node.name,
            folder: node.folder,
            tracks: &node.tracks,
        };
        if !names.contains_key(&choice) {
            if let Some(candidates) = indices.get_mut(&key) {
                let match_id = candidates
                    .get(&node.id)
                    .or_else(|| candidates.first())
                    .copied();
                if let Some(id) = match_id {
                    candidates.remove(&id);
                    aligned.insert(node.id, id);
                    continue;
                }
            }
        }
        let chosen = names.get(&choice);
        let name = chosen.unwrap_or(&node.name);
        // A retained copy must not inherit a managed selection whose last
        // exported contents it no longer represents.
        let keep = keeps_master_id(input, choice, raw, name, chosen.is_some());
        let reclaim = chosen.is_some() && input.managed.contains(&node.id);
        let id = if keep && (!one_ids.contains(&node.id) || reclaim) && occupied.insert(node.id) {
            node.id
        } else {
            next_id()?
        };
        aligned.insert(node.id, id);
        output.push(Node {
            id,
            parent,
            name: name.clone(),
            folder: node.folder,
            sequence: node.sequence,
            tracks: node.tracks.clone(),
        });
    }
    let mut rank = BTreeMap::<_, u32>::new();
    for node in &mut output {
        let next = rank.entry(node.parent).or_default();
        *next = next
            .checked_add(1)
            .ok_or_else(|| refused("This device has too many sibling playlists."))?;
        node.sequence = *next;
    }
    let legacy_fresh = output
        .iter()
        .map(|node| node.id)
        .filter(|id| legacy_ids.contains(id) && aligned.get(id) != Some(id))
        .collect();
    Ok(Merged {
        nodes: output,
        legacy_fresh,
        one_predecessors,
    })
}
