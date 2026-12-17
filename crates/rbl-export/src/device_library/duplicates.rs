//! Read-only duplicate review and coordinated removal for equal player catalogs.
use super::{
    paired::{compatible_pair, publish_pair, revision_for},
    refused, Edit, PUBLICATION,
};
use crate::{snapshot, Result};
use rbl_core::durable::{self, Publication, VolumeIdentity};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicatePreview {
    pub revision: String,
    pub can_remove: bool,
    pub groups: Vec<DuplicateGroup>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateGroup {
    pub name: String,
    pub parent: Vec<String>,
    pub playlists: Vec<DuplicatePlaylist>,
    pub tracks: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicatePlaylist {
    pub id: u32,
    pub position: u32,
}

fn stale() -> crate::ExportError {
    refused("The device catalogs changed. Review the duplicate playlists again.")
}

/// Lists logical duplicates on a readable device and binds the choices to the
/// exact catalog generation. One paired copy counts as one playlist.
pub fn review_duplicates(root: &Path, volume: &VolumeIdentity) -> Result<DuplicatePreview> {
    let _lease = durable::read_lease(root)?;
    volume.check(root)?;
    let revision = revision_for(root)?;
    let (groups, can_remove) = duplicate_groups(root)?;
    volume.check(root)?;
    if revision != revision_for(root)? {
        return Err(stale());
    }
    Ok(DuplicatePreview {
        revision,
        can_remove,
        groups,
    })
}

fn duplicate_groups(root: &Path) -> Result<(Vec<DuplicateGroup>, bool)> {
    let (library, can_remove) = compatible_pair(root)?;
    Ok((duplicates(&library), can_remove))
}

fn duplicates(library: &snapshot::Library) -> Vec<DuplicateGroup> {
    let mut path_counts = BTreeMap::new();
    let mut tracks = BTreeMap::new();
    for track in &library.tracks {
        *path_counts
            .entry(crate::path_key(&track.path))
            .or_insert(0usize) += 1;
        tracks
            .entry(track.id)
            .and_modify(|entry| *entry = None)
            .or_insert(Some(track));
    }
    let playlists: BTreeMap<_, _> = library
        .playlists
        .iter()
        .map(|list| (list.id, list))
        .collect();
    if playlists.len() != library.playlists.len() {
        return Vec::new();
    }
    let mut groups = BTreeMap::new();
    // [DOC] The 7.3 FAQ matches a name and an ordered list of tracks.
    // [UNKNOWN] Empty lists, case and Unicode equivalence and cross-folder
    // matching have no positive capture yet. Use identical local names,
    // non-empty playlists and the same parent for this operation.
    for list in library
        .playlists
        .iter()
        .filter(|list| !list.folder && !list.tracks.is_empty())
    {
        let ordered = list
            .tracks
            .iter()
            .map(|id| {
                let track = tracks.get(id).copied().flatten()?;
                let path = crate::path_key(&track.path);
                (!path.is_empty() && path_counts.get(&path) == Some(&1))
                    .then_some((path, &track.title))
            })
            .collect::<Option<Vec<_>>>();
        let Some(ordered) = ordered else { continue };
        let key = (
            list.parent,
            &list.name,
            ordered
                .iter()
                .map(|(path, _)| path.clone())
                .collect::<Vec<_>>(),
        );
        let group = groups.entry(key).or_insert_with(|| DuplicateGroup {
            name: list.name.clone(),
            parent: Vec::new(),
            playlists: Vec::new(),
            tracks: ordered
                .into_iter()
                .map(|(path, title)| {
                    if title.is_empty() {
                        path
                    } else {
                        title.clone()
                    }
                })
                .collect(),
        });
        group.playlists.push(DuplicatePlaylist {
            id: list.id,
            position: list.sequence,
        });
    }
    groups
        .into_iter()
        .filter_map(|((mut parent, _, _), mut group)| {
            if group.playlists.len() < 2 {
                return None;
            }
            let mut seen = BTreeSet::new();
            while parent != 0 && seen.insert(parent) {
                let folder = playlists.get(&parent).filter(|folder| folder.folder)?;
                group.parent.push(folder.name.clone());
                parent = folder.parent;
            }
            if parent != 0 {
                return None;
            }
            group.parent.reverse();
            Some(group)
        })
        .collect()
}

/// Deletes reviewed copies from both player catalogs in a single publication.
/// A device with `SyncCore` requires a verified write contract for that state.
pub fn remove_duplicates(
    root: &Path,
    volume: &VolumeIdentity,
    revision: &str,
    selected: &BTreeSet<u32>,
) -> Result<usize> {
    if selected.is_empty() {
        return Ok(0);
    }
    let publication = Publication::new_checked(root, PUBLICATION, volume)?;
    if revision != revision_for(root)? {
        return Err(stale());
    }
    let (groups, can_remove) = duplicate_groups(root)?;
    if !can_remove {
        return Err(refused(
            "Duplicate removal is unavailable for this rekordbox 7.3 device.",
        ));
    }
    let candidates: BTreeSet<_> = groups
        .iter()
        .flat_map(|group| group.playlists.iter().map(|playlist| playlist.id))
        .collect();
    if !selected.is_subset(&candidates)
        || groups.iter().any(|group| {
            group
                .playlists
                .iter()
                .all(|playlist| selected.contains(&playlist.id))
        })
    {
        return Err(refused(
            "Keep at least one playlist in each group and remove only reviewed duplicates.",
        ));
    }
    let edits: Vec<_> = selected.iter().map(|&id| Edit::Delete { id }).collect();
    publish_pair(root, volume, revision, &publication, &edits)?;
    Ok(selected.len())
}
