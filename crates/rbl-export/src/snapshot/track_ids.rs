use super::{Library, ReadHistory, Snapshot};
use crate::{ExportError, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

type Owner = (u64, u64);

pub(super) fn conflicting_owners(a: Owner, b: Owner) -> bool {
    let differs = |a, b| a != 0 && b != 0 && a != b;
    differs(a.0, b.0) || differs(a.1, b.1)
}

fn unique_keys<K: Ord>(entries: impl IntoIterator<Item = (K, u32)>) -> BTreeMap<K, Option<u32>> {
    let mut keys = BTreeMap::new();
    for (key, id) in entries {
        keys.entry(key)
            .and_modify(|prior| *prior = None)
            .or_insert(Some(id));
    }
    keys
}

fn catalog_ids(library: &Library) -> Result<BTreeSet<u32>> {
    let ids: BTreeSet<_> = library.tracks.iter().map(|track| track.id).collect();
    if ids.len() != library.tracks.len() {
        return Err(ExportError::Conflict("A USB catalog contains duplicate track IDs. Reconcile the device in rekordbox before syncing.".into()));
    }
    Ok(ids)
}

fn validate_references(
    library: &Library,
    history: &[ReadHistory],
    ids: &BTreeSet<u32>,
) -> Result<()> {
    let playlists = library
        .playlists
        .iter()
        .flat_map(|playlist| &playlist.tracks);
    let plays = history.iter().flat_map(|entry| &entry.history.tracks);
    if playlists.chain(plays).any(|id| !ids.contains(id)) {
        return Err(ExportError::Conflict("A USB playlist or history refers to a missing track in its catalog. Reconcile the device in rekordbox before syncing.".into()));
    }
    Ok(())
}

/// Use `OneLibrary` IDs for paired recordings. A legacy track with no strong
/// pairing keeps its old ID and goes through the ordinary first-sync checks.
/// If a strong pair already claimed that ID, a demonstrably distinct legacy
/// recording must move to a free ID instead of overwriting that `OneLibrary` row.
pub(super) fn align(
    snapshot: &mut Snapshot,
    root: &Path,
    legacy_history: &mut [ReadHistory],
    one_history: &[ReadHistory],
) -> Result<()> {
    let (Some(legacy), Some(one)) = (&snapshot.legacy, &snapshot.one) else {
        return Ok(());
    };
    let legacy_ids = catalog_ids(legacy)?;
    let one_ids = catalog_ids(one)?;
    let owners = |identities: &BTreeMap<u32, Owner>, ids: &BTreeSet<u32>| {
        unique_keys(
            identities
                .iter()
                .filter(|(id, owner)| owner.0 != 0 && owner.1 != 0 && ids.contains(id))
                .map(|(id, owner)| (*owner, *id)),
        )
    };
    let legacy_owners = owners(&snapshot.legacy_identity, &legacy_ids);
    let one_owners = owners(&snapshot.identity, &one_ids);
    let mut pairs: BTreeMap<u32, u32> = legacy_owners
        .into_iter()
        .filter_map(|(owner, legacy)| Some((legacy?, one_owners.get(&owner).copied().flatten()?)))
        .collect();
    let mut claimed: BTreeSet<u32> = pairs.values().copied().collect();

    let paths = |library: &Library| {
        unique_keys(library.tracks.iter().filter_map(|track| {
            let path = track.path.trim_start_matches('/');
            (!path.is_empty()).then(|| (path.to_owned(), track.id))
        }))
    };
    let legacy_paths = paths(legacy);
    let one_paths = paths(one);
    for (path, legacy_id) in legacy_paths {
        let (Some(legacy_id), Some(one_id)) = (legacy_id, one_paths.get(&path).copied().flatten())
        else {
            continue;
        };
        if pairs.contains_key(&legacy_id) || claimed.contains(&one_id) {
            continue;
        }
        let legacy_owner = snapshot
            .legacy_identity
            .get(&legacy_id)
            .copied()
            .unwrap_or_default();
        let one_owner = snapshot.identity.get(&one_id).copied().unwrap_or_default();
        if conflicting_owners(legacy_owner, one_owner) {
            // The existing first-sync check diagnoses the aligned-ID case.
            if legacy_id == one_id {
                continue;
            }
            return Err(ExportError::Conflict(format!("The USB's two libraries record conflicting master IDs for the same audio path (Device Library track {legacy_id}). Reconcile the two device libraries in rekordbox before syncing again.")));
        }
        pairs.insert(legacy_id, one_id);
        claimed.insert(one_id);
    }

    let mut next = legacy_ids
        .iter()
        .chain(&one_ids)
        .copied()
        .max()
        .unwrap_or(0);
    let one_tracks: BTreeMap<_, _> = one.tracks.iter().map(|track| (track.id, track)).collect();
    for track in &legacy.tracks {
        if pairs.contains_key(&track.id) || !claimed.contains(&track.id) {
            continue;
        }
        if !one_tracks.get(&track.id).is_some_and(|other| {
            snapshot
                .track_identity_conflict(track, other, Some(root))
                .is_some()
        }) {
            return Err(ExportError::Conflict(format!("The USB's two libraries cannot uniquely identify Device Library track {}. Reconcile the two device libraries in rekordbox before syncing again.", track.id)));
        }
        next = next.checked_add(1).ok_or_else(|| {
            ExportError::Conflict("USB track IDs exceed the database range.".into())
        })?;
        pairs.insert(track.id, next);
    }
    pairs.retain(|old, new| *old != *new);
    if pairs.is_empty() {
        return Ok(());
    }

    // Validate references in their original catalogs before translating. A
    // dangling ID must not acquire a meaning from the sibling database.
    validate_references(legacy, legacy_history, &legacy_ids)?;
    validate_references(one, one_history, &one_ids)?;
    let id = |old: u32| pairs.get(&old).copied().unwrap_or(old);
    if let Some(legacy) = &mut snapshot.legacy {
        for track in &mut legacy.tracks {
            track.id = id(track.id);
        }
        legacy.tracks.sort_by_key(|track| track.id);
        for member in legacy
            .playlists
            .iter_mut()
            .flat_map(|playlist| &mut playlist.tracks)
        {
            *member = id(*member);
        }
    }
    for play in legacy_history
        .iter_mut()
        .flat_map(|entry| &mut entry.history.tracks)
    {
        *play = id(*play);
    }
    snapshot.legacy_identity = std::mem::take(&mut snapshot.legacy_identity)
        .into_iter()
        .map(|(old, owner)| (id(old), owner))
        .collect();
    for (id, owner) in &snapshot.legacy_identity {
        snapshot
            .identity
            .entry(*id)
            .and_modify(|one| {
                if claimed.contains(id)
                    && owner.0 != 0
                    && owner.1 != 0
                    && (one.0 == 0 || one.1 == 0)
                {
                    *one = *owner;
                }
            })
            .or_insert(*owner);
    }
    snapshot.legacy_track_ids = pairs;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::snapshot::{History, Playlist, Track};

    fn track(id: u32, name: &str) -> Track {
        Track {
            id,
            title: name.into(),
            path: format!("/Music/{name}.mp3"),
            ..Default::default()
        }
    }

    #[test]
    fn disjoint_track_ids_do_not_duplicate_recordings() {
        let root = tempfile::tempdir().unwrap();
        let legacy = Library {
            tracks: vec![track(1, "First"), track(2, "Second")],
            ..Default::default()
        };
        let one = Library {
            tracks: vec![track(44, "First"), track(95, "Second")],
            ..Default::default()
        };
        let mut snapshot = Snapshot {
            legacy: Some(legacy),
            one: Some(one),
            legacy_identity: BTreeMap::from([(1, (42, 101)), (2, (42, 102))]),
            identity: BTreeMap::from([(44, (42, 101)), (95, (42, 102))]),
            ..Default::default()
        };
        align(&mut snapshot, root.path(), &mut [], &[]).unwrap();
        let merged = snapshot.merged_library().unwrap();
        assert_eq!(merged.tracks, snapshot.one.as_ref().unwrap().tracks);
        assert_eq!(snapshot.legacy_track_id(1), 44);
        assert_eq!(snapshot.legacy_track_id(2), 95);
    }

    #[test]
    fn distinct_legacy_only_track_keeps_identity_when_its_id_is_claimed() {
        let root = tempfile::tempdir().unwrap();
        let legacy = Library {
            tracks: vec![track(1, "First"), track(2, "Second")],
            playlists: vec![Playlist {
                id: 10,
                tracks: vec![1, 2, 1],
                ..Default::default()
            }],
        };
        let one = Library {
            tracks: vec![track(1, "Second")],
            ..Default::default()
        };
        let mut snapshot = Snapshot {
            legacy: Some(legacy),
            one: Some(one),
            legacy_identity: BTreeMap::from([(1, (42, 101)), (2, (42, 102))]),
            identity: BTreeMap::from([(1, (42, 102))]),
            ..Default::default()
        };
        let mut history = [ReadHistory {
            history: History {
                tracks: vec![2, 1],
                ..Default::default()
            },
            sources: Vec::new(),
        }];

        let mut unknown = snapshot.clone();
        unknown.legacy_identity.remove(&1);
        assert!(align(&mut unknown, root.path(), &mut [], &[])
            .unwrap_err()
            .to_string()
            .contains("cannot uniquely identify"));

        // A history's dangling Classic ID must not bind the OneLibrary row
        // assigned to that number by the new namespace.
        let mut invalid_history = [ReadHistory {
            history: History {
                tracks: vec![3],
                ..Default::default()
            },
            sources: Vec::new(),
        }];
        assert!(align(
            &mut snapshot.clone(),
            root.path(),
            &mut invalid_history,
            &[]
        )
        .unwrap_err()
        .to_string()
        .contains("missing track"));

        align(&mut snapshot, root.path(), &mut history, &[]).unwrap();
        assert_eq!(snapshot.legacy_track_id(1), 3);
        assert_eq!(snapshot.legacy_track_id(2), 1);
        assert_eq!(snapshot.identity[&3], (42, 101));
        assert_eq!(
            snapshot.merged_library().unwrap().playlists[0].tracks,
            [3, 1, 3]
        );
        assert_eq!(history[0].history.tracks, [1, 3]);
        let selected = crate::SourceTrack {
            id: 101,
            ..Default::default()
        };
        let rewritten = crate::reconcile::rewritten(None, &snapshot, None, &[selected], &[], 42);
        assert_eq!(rewritten.tracks, BTreeSet::from([3]));
        snapshot.check_baseline(None, 42).unwrap();
    }

    #[test]
    fn track_pairing_keeps_real_conflicts_visible() {
        let root = tempfile::tempdir().unwrap();
        let one = Library {
            tracks: vec![track(4, "First")],
            ..Default::default()
        };
        let legacy = Library {
            tracks: vec![track(4, "Second")],
            ..Default::default()
        };
        let mut snapshot = Snapshot {
            legacy: Some(legacy),
            one: Some(one),
            legacy_identity: BTreeMap::from([(4, (42, 101))]),
            identity: BTreeMap::from([(4, (42, 102))]),
            ..Default::default()
        };
        align(&mut snapshot, root.path(), &mut [], &[]).unwrap();
        assert!(snapshot
            .check_baseline(None, 42)
            .unwrap_err()
            .to_string()
            .contains("conflicting master IDs"));

        let legacy = snapshot.legacy.as_mut().unwrap();
        legacy.tracks[0] = track(1, "First");
        snapshot.legacy_identity = BTreeMap::from([(1, (42, 101))]);
        assert!(align(&mut snapshot, root.path(), &mut [], &[])
            .unwrap_err()
            .to_string()
            .contains("conflicting master IDs"));

        snapshot.legacy.as_mut().unwrap().tracks[0].comment = "Device edit".into();
        snapshot.legacy_identity = BTreeMap::from([(1, (42, 102))]);
        align(&mut snapshot, root.path(), &mut [], &[]).unwrap();
        assert!(snapshot
            .check_baseline(None, 42)
            .unwrap_err()
            .to_string()
            .contains("comment"));

        let one = Library {
            tracks: vec![track(4, "First")],
            ..Default::default()
        };
        let legacy = Library {
            tracks: vec![track(1, "First")],
            ..Default::default()
        };
        let mut partial = Snapshot {
            legacy: Some(legacy),
            one: Some(one),
            legacy_identity: BTreeMap::from([(1, (42, 0))]),
            identity: BTreeMap::from([(4, (0, 102))]),
            ..Default::default()
        };
        align(&mut partial, root.path(), &mut [], &[]).unwrap();
        assert_eq!(partial.legacy_track_id(1), 4);
        assert_eq!(
            partial.identity[&4],
            (0, 102),
            "never combine two incomplete owner records"
        );
    }
}
