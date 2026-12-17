use crate::snapshot::{Library, Playlist};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RenameDecision {
    DeviceLibrary,
    OneLibrary,
    Both,
    OneLibraryConflict,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistRename {
    pub id: u32,
    pub sync_core_name: String,
    pub device_library_name: String,
    pub one_library_name: String,
    pub proposed_name: String,
    pub decision: RenameDecision,
}

/// [OBS] On the tested migrated 7.3 stick, one-sided root playlist renames
/// propagated in both directions. `OneLibrary` won divergent renames in both
/// write orders. [ASSUME] `SyncCore` is the prior shared value in these cases.
/// Restrict suggestions to stable, uniquely identifiable root playlists.
pub(super) fn compare(legacy: &Library, one: &Library, core: &Library) -> Vec<PlaylistRename> {
    if core.tracks != one.tracks
        || core.tracks != legacy.tracks
        || legacy.playlists.len() != core.playlists.len()
        || one.playlists.len() != core.playlists.len()
    {
        return Vec::new();
    }
    let ids: BTreeSet<_> = core.tracks.iter().map(|track| track.id).collect();
    let paths: BTreeSet<_> = core
        .tracks
        .iter()
        .map(|track| crate::path_key(&track.path))
        .collect();
    if ids.len() != core.tracks.len() || paths.len() != core.tracks.len() || paths.contains("") {
        return Vec::new();
    }
    // The readers normalize sibling order. Requiring matching parent, position
    // and membership excludes replacements, structural edits and reordered occurrences.
    let aligned = core
        .playlists
        .iter()
        .zip(&legacy.playlists)
        .zip(&one.playlists);
    let mut proposals = Vec::new();
    for ((baseline, left), right) in aligned {
        if !same_structure(baseline, left) || !same_structure(baseline, right) {
            return Vec::new();
        }
        if baseline.name == left.name && baseline.name == right.name {
            continue;
        }
        if baseline.parent != 0
            || baseline.folder
            || baseline.tracks.is_empty()
            || baseline.tracks.iter().any(|id| !ids.contains(id))
            || core.playlists.iter().any(|other| {
                other.id != baseline.id && other.parent == 0 && other.tracks == baseline.tracks
            })
        {
            return Vec::new();
        }
        let (decision, proposed_name) = if left.name == right.name {
            (RenameDecision::Both, &right.name)
        } else if baseline.name == right.name {
            (RenameDecision::DeviceLibrary, &left.name)
        } else if baseline.name == left.name {
            (RenameDecision::OneLibrary, &right.name)
        } else {
            (RenameDecision::OneLibraryConflict, &right.name)
        };
        proposals.push(PlaylistRename {
            id: baseline.id,
            sync_core_name: baseline.name.clone(),
            device_library_name: left.name.clone(),
            one_library_name: right.name.clone(),
            proposed_name: proposed_name.clone(),
            decision,
        });
    }
    proposals
}

fn same_structure(baseline: &Playlist, other: &Playlist) -> bool {
    baseline.id == other.id
        && baseline.parent == other.parent
        && baseline.folder == other.folder
        && baseline.sequence == other.sequence
        && baseline.tracks == other.tracks
}
