//! Review candidates for dual-format media with no shared `SyncCore` state.
use crate::snapshot::{Library, Playlist, Track};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrationConflict {
    pub name: String,
    pub parent: Vec<String>,
    pub versions: Vec<PlaylistVersion>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PlayerCatalog {
    DeviceLibrary,
    OneLibrary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistVersion {
    pub catalog: PlayerCatalog,
    pub id: u32,
    pub keep_all_name: String,
    pub tracks: Vec<PlaylistOccurrence>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistOccurrence {
    pub id: u32,
    pub title: Option<String>,
    pub path: Option<String>,
}

type PlaylistPath = (Vec<String>, String);
type Siblings<'a> = BTreeMap<PlaylistPath, Vec<&'a Playlist>>;

struct Catalog<'a> {
    source: PlayerCatalog,
    tracks: BTreeMap<u32, Option<&'a Track>>,
    path_counts: BTreeMap<String, usize>,
    siblings: Siblings<'a>,
}

impl<'a> Catalog<'a> {
    fn new(source: PlayerCatalog, library: &'a Library) -> Self {
        let mut path_counts = BTreeMap::new();
        let mut tracks = BTreeMap::new();
        for track in &library.tracks {
            *path_counts.entry(crate::path_key(&track.path)).or_default() += 1;
            tracks
                .entry(track.id)
                .and_modify(|entry| *entry = None)
                .or_insert(Some(track));
        }

        let mut folders = BTreeMap::new();
        let mut folder_name_counts = BTreeMap::new();
        for folder in library.playlists.iter().filter(|item| item.folder) {
            folders
                .entry(folder.id)
                .and_modify(|entry| *entry = None)
                .or_insert(Some(folder));
            *folder_name_counts
                .entry((folder.parent, folder.name.as_str()))
                .or_insert(0usize) += 1;
        }
        let mut siblings = BTreeMap::new();
        for item in &library.playlists {
            let mut ancestry = Vec::new();
            let mut parent = item.parent;
            let mut visited = BTreeSet::new();
            while parent != 0 && visited.insert(parent) {
                let Some(Some(folder)) = folders.get(&parent) else {
                    break;
                };
                if folder_name_counts.get(&(folder.parent, folder.name.as_str())) != Some(&1) {
                    break;
                }
                ancestry.push(folder.name.clone());
                parent = folder.parent;
            }
            if parent == 0 {
                ancestry.reverse();
                siblings
                    .entry((ancestry, item.name.clone()))
                    .or_insert_with(Vec::new)
                    .push(item);
            }
        }
        Self {
            source,
            tracks,
            path_counts,
            siblings,
        }
    }

    fn identity(&self, id: u32) -> Option<String> {
        let track = self.tracks.get(&id).copied().flatten()?;
        let key = crate::path_key(&track.path);
        (!key.is_empty() && self.path_counts.get(&key) == Some(&1)).then_some(key)
    }

    fn version(&self, list: &Playlist, keep_all_name: String) -> PlaylistVersion {
        PlaylistVersion {
            catalog: self.source,
            id: list.id,
            keep_all_name,
            tracks: list
                .tracks
                .iter()
                .map(|&id| {
                    let track = self.tracks.get(&id).copied().flatten();
                    PlaylistOccurrence {
                        id,
                        title: track.map(|track| track.title.clone()),
                        path: track.map(|track| track.path.clone()),
                    }
                })
                .collect(),
        }
    }
}

/// [UNKNOWN] Vendor handling of case, Unicode and ambiguous folder paths at
/// first connection. Exact names nominate review groups. A unique path in
/// each catalog matches a track for comparison, independent of numeric IDs.
pub(crate) fn conflicts(legacy: &Library, one: &Library) -> Vec<MigrationConflict> {
    let left = Catalog::new(PlayerCatalog::DeviceLibrary, legacy);
    let right = Catalog::new(PlayerCatalog::OneLibrary, one);
    let mut reserved: BTreeMap<_, BTreeSet<_>> = BTreeMap::new();
    for (parent, name) in left.siblings.keys().chain(right.siblings.keys()) {
        reserved
            .entry(parent.clone())
            .or_default()
            .insert(crate::path_key(name));
    }
    let mut findings = Vec::new();
    for (key, left_items) in &left.siblings {
        let Some(right_items) = right.siblings.get(key) else {
            continue;
        };
        let left_lists: Vec<_> = left_items
            .iter()
            .copied()
            .filter(|item| !item.folder)
            .collect();
        let right_lists: Vec<_> = right_items
            .iter()
            .copied()
            .filter(|item| !item.folder)
            .collect();
        if left_lists.is_empty() || right_lists.is_empty() {
            continue;
        }
        if let ([a], [b]) = (left_lists.as_slice(), right_lists.as_slice()) {
            if a.tracks.len() == b.tracks.len()
                && a.tracks.iter().zip(&b.tracks).all(|(&x, &y)| {
                    left.identity(x)
                        .is_some_and(|key| right.identity(y).as_ref() == Some(&key))
                })
            {
                continue;
            }
        }
        let (parent, name) = key;
        let occupied = reserved.entry(parent.clone()).or_default();
        let mut versions = Vec::new();
        let mut suffix = 2usize;
        for (catalog, lists) in [(&left, left_lists), (&right, right_lists)] {
            for list in lists {
                let keep_all_name = if versions.is_empty() {
                    name.clone()
                } else {
                    loop {
                        let proposed = format!("{name} ({suffix})");
                        suffix += 1;
                        if occupied.insert(crate::path_key(&proposed)) {
                            break proposed;
                        }
                    }
                };
                versions.push(catalog.version(list, keep_all_name));
            }
        }
        findings.push(MigrationConflict {
            name: name.clone(),
            parent: parent.clone(),
            versions,
        });
    }
    findings
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(id: u32, parent: u32, name: &str, tracks: &[u32]) -> Playlist {
        Playlist {
            id,
            parent,
            name: name.into(),
            tracks: tracks.to_vec(),
            ..Playlist::default()
        }
    }

    fn folder(id: u32, name: &str) -> Playlist {
        Playlist {
            folder: true,
            ..list(id, 0, name, &[])
        }
    }

    fn track(id: u32, path: &str) -> Track {
        Track {
            id,
            path: path.into(),
            title: path.into(),
            ..Track::default()
        }
    }

    #[test]
    fn review_aligns_paths_and_folders_while_preserving_repeated_occurrences() {
        let legacy = Library {
            tracks: vec![track(1, "/A.wav"), track(2, "/B.wav")],
            playlists: vec![
                folder(100, "Set"),
                folder(101, "Other"),
                list(11, 100, "Friday", &[1, 2, 1]),
                list(12, 100, "FRIDAY (2)", &[]),
                list(13, 100, "Empty", &[]),
                list(14, 100, "Same", &[1, 2, 1]),
                list(15, 0, "Elsewhere", &[1]),
                list(16, 101, "Broken", &[99]),
            ],
        };
        let one = Library {
            tracks: vec![track(6, "/a.wav"), track(8, "/B.wav")],
            playlists: vec![
                folder(200, "Set"),
                folder(201, "Other"),
                list(19, 200, "Friday", &[6, 6, 8]),
                list(20, 200, "Empty", &[]),
                list(21, 200, "Same", &[6, 8, 6]),
                list(22, 200, "Elsewhere", &[8]),
                list(16, 201, "Broken", &[99]),
            ],
        };
        let found = conflicts(&legacy, &one);
        assert_eq!(
            found
                .iter()
                .map(|group| group.name.as_str())
                .collect::<Vec<_>>(),
            ["Broken", "Friday"]
        );
        assert!(found[0]
            .versions
            .iter()
            .all(|version| version.tracks[0].title.is_none()));
        assert_eq!(found[1].parent, ["Set"]);
        assert_eq!(found[1].versions.len(), 2);
        let left = &found[1].versions[0];
        let right = &found[1].versions[1];
        assert_eq!(left.keep_all_name, "Friday");
        assert_eq!(right.keep_all_name, "Friday (3)");
        assert_eq!(
            left.tracks.iter().map(|track| track.id).collect::<Vec<_>>(),
            [1, 2, 1]
        );
        assert_eq!(
            right
                .tracks
                .iter()
                .map(|track| track.id)
                .collect::<Vec<_>>(),
            [6, 6, 8]
        );
    }
}
