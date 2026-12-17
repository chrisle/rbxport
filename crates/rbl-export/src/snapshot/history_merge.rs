//! Pair mirrored sessions by full ordered contents, consuming each side once.
//! An owned, verified prior export additionally establishes a shared session
//! for a single-side append. Unverified edits stay independent.
use super::{History, Library, ReadHistory, Snapshot};
use crate::{snapshot::conflicting_owners, ExportError, Result};
use std::collections::{BTreeMap, BTreeSet};

fn rows(library: Option<&Library>) -> BTreeMap<u32, Option<&super::Track>> {
    let mut rows = BTreeMap::new();
    for track in library.iter().flat_map(|library| &library.tracks) {
        rows.entry(track.id)
            .and_modify(|entry| *entry = None)
            .or_insert(Some(track));
    }
    rows
}

/// What a single-side history append is checked against.
#[derive(Clone, Copy)]
pub(super) enum Baseline<'a> {
    /// RBXport's receipt of its own verified export.
    Receipt(&'a Snapshot),
    /// rekordbox 7.3's `SyncCore`: the state both player catalogs last
    /// agreed on, recorded by rekordbox rather than by RBXport.
    Agreed(&'a Snapshot),
}

impl<'a> Baseline<'a> {
    fn snapshot(self) -> &'a Snapshot {
        match self {
            Self::Receipt(snapshot) | Self::Agreed(snapshot) => snapshot,
        }
    }
}

fn shared_tracks(
    current: &Snapshot,
    baseline: Option<Baseline<'_>>,
    used: &BTreeSet<u32>,
) -> (BTreeSet<u32>, BTreeSet<u32>) {
    // A receipt trusts a track only through RBXport's own master identity.
    // SyncCore is rekordbox's agreement on the same row, which holds for a
    // track without one too, so there the identities need only be equal.
    let agreed = matches!(baseline, Some(Baseline::Agreed(_)));
    let baseline = baseline.map(Baseline::snapshot);
    let legacy = rows(current.legacy.as_ref());
    let one = rows(current.one.as_ref());
    let originals = rows(baseline.and_then(|baseline| baseline.one.as_ref()));
    let mut conflicts = BTreeSet::new();
    let mut verified = BTreeSet::new();
    if legacy.is_empty() && one.is_empty() {
        return (conflicts, verified);
    }
    for id in used {
        let path = |track: &super::Track| crate::path_key(track.path.trim_start_matches('/'));
        let owners = current
            .legacy_identity
            .get(id)
            .zip(current.identity.get(id));
        match (legacy.get(id), one.get(id)) {
            (Some(Some(left)), Some(Some(right)))
                if !path(left).is_empty()
                    && path(left) == path(right)
                    && !owners.is_some_and(|(&left, &right)| conflicting_owners(left, right)) =>
            {
                if let Some((baseline, original)) =
                    baseline.zip(originals.get(id).copied().flatten())
                {
                    if path(original) == path(right)
                        && owners.is_some_and(|(left, right)| {
                            (agreed || (left.0 != 0 && left.1 != 0))
                                && left == right
                                && baseline.identity.get(id) == Some(right)
                        })
                    {
                        verified.insert(*id);
                    }
                }
            }
            _ => {
                conflicts.insert(*id);
            }
        }
    }
    (conflicts, verified)
}

fn exact(left: &History, right: &History, conflicts: &BTreeSet<u32>) -> bool {
    !left.folder
        && !right.folder
        && left.name == right.name
        && left.tracks == right.tracks
        && left.tracks.iter().all(|id| !conflicts.contains(id))
}

/// [ASSUME] On media previously written by RBXport, an append to one copy
/// of a published session belongs to that session when the other copy still
/// matches the receipt and all involved tracks retain their verified identities.
fn append(
    left: &History,
    right: &History,
    baseline: &History,
    verified: &BTreeSet<u32>,
) -> Result<bool> {
    if left.folder
        || right.folder
        || left.name != baseline.name
        || right.name != baseline.name
        || !left
            .tracks
            .iter()
            .chain(&right.tracks)
            .chain(&baseline.tracks)
            .all(|id| verified.contains(id))
    {
        return Ok(false);
    }
    let appended = |a: &History, b: &History| {
        a.tracks == baseline.tracks
            && b.tracks.len() > a.tracks.len()
            && b.tracks.starts_with(&a.tracks)
    };
    if appended(left, right) || appended(right, left) {
        Ok(true)
    } else {
        Err(ExportError::Conflict(format!(
            "The device catalogs contain different edits to play history '{name}'. Review that session before syncing.",
            name = baseline.name,
        )))
    }
}

pub(super) fn merge(
    current: &Snapshot,
    baseline: Option<Baseline<'_>>,
    mut one: Vec<ReadHistory>,
    legacy: Vec<ReadHistory>,
    retain_catalog_aliases: bool,
) -> Result<Vec<ReadHistory>> {
    if legacy.is_empty() {
        one.sort_by_key(|entry| entry.history.id);
        return Ok(one);
    }
    // Collection import checks every candidate alias against its own catalog
    // before accepting associations or play positions. Keep both sources
    // together so an ambiguous alias cannot be imported on its own.
    let (conflicts, verified) = if retain_catalog_aliases {
        (BTreeSet::new(), BTreeSet::new())
    } else {
        let used = one
            .iter()
            .chain(&legacy)
            .flat_map(|entry| entry.history.tracks.iter().copied())
            .collect();
        shared_tracks(current, baseline, &used)
    };
    let independently_numbered = if retain_catalog_aliases && !one.is_empty() {
        current.legacy.as_ref().zip(current.one.as_ref()).map_or_else(BTreeMap::new, |(legacy, one)| {
            crate::catalogs::paired_recording_ids([(legacy, &current.legacy_identity), (one, &current.identity)])
        })
    } else {
        BTreeMap::new()
    };
    let mirrored = |left: &History, right: &History| {
        let plays = || left.tracks.iter().zip(&right.tracks);
        let known_match = |(old, new): (&u32, &u32)| independently_numbered.get(old) == Some(new);
        (exact(left, right, &conflicts) && plays().all(|(old, new)| {
            independently_numbered.get(old).is_none_or(|matched| matched == new)
        }))
            || (!independently_numbered.is_empty()
                && !left.folder
                && !right.folder
                && left.name == right.name
                && left.tracks.len() == right.tracks.len()
                && plays().all(known_match))
    };
    let mut prior = BTreeMap::new();
    if let Some(baseline) = baseline.map(Baseline::snapshot) {
        let classic: BTreeMap<_, _> = baseline
            .legacy_history
            .iter()
            .map(|history| (history.id, history))
            .collect();
        for old in baseline.history.iter().filter(|history| !history.folder) {
            if let Some(left) = classic.get(&old.id) {
                if exact(left, old, &conflicts) {
                    prior.insert(old.id, old);
                }
            }
        }
    }
    let by_id: BTreeMap<_, _> = one
        .iter()
        .enumerate()
        .map(|(index, entry)| (entry.history.id, index))
        .collect();
    let mut paired = BTreeSet::new();
    let mut remaining = Vec::new();
    // Reserve matching IDs first so a same-name, same-contents session with
    // a different ID cannot take their partner away.
    for mut left in legacy {
        let id = left.history.id;
        let linked = by_id
            .get(&id)
            .copied()
            .filter(|index| !paired.contains(index));
        if let Some(index) = linked {
            let right = &mut one[index];
            let matches = mirrored(&left.history, &right.history)
                || prior.get(&id).map_or(Ok(false), |old| {
                    append(&left.history, &right.history, old, &verified)
                })?;
            if matches {
                paired.insert(index);
                if left.history.tracks.len() > right.history.tracks.len() {
                    right.history.tracks = left.history.tracks;
                }
                right.sources.append(&mut left.sources);
                continue;
            }
        }
        remaining.push(left);
    }

    let original_count = one.len();
    let mut occupied: BTreeSet<_> = by_id.into_keys().collect();
    for mut left in remaining {
        let linked = one[..original_count]
            .iter_mut()
            .enumerate()
            .find(|(index, right)| {
                !paired.contains(index) && mirrored(&left.history, &right.history)
            });
        if let Some((index, right)) = linked {
            paired.insert(index);
            right.sources.append(&mut left.sources);
            continue;
        }
        if occupied.contains(&left.history.id) {
            left.history.id = occupied
                .last()
                .copied()
                .unwrap_or(0)
                .checked_add(1)
                .ok_or_else(|| {
                    ExportError::Conflict("USB history IDs exceed the database range.".into())
                })?;
        }
        occupied.insert(left.history.id);
        one.push(left);
    }
    one.sort_by_key(|entry| entry.history.id);
    Ok(one)
}
