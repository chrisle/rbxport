//! Redistribute player ratings during an owned export using its verified baseline.
//! [OBS] Both player catalogs represent the same zero-to-five star scale.
//! [UNKNOWN] How to advance `SyncCore` for a rating edit. Devices with `SyncCore`
//! stay on the existing conflict path.
use crate::{
    snapshot::{Library, Snapshot, Track},
    ExportError, Manifest, Result, SourceTrack,
};
use std::collections::{BTreeMap, BTreeSet};

/// Collection ratings that this request actually supplied. A preview or
/// preserved device row does not establish a new collection value.
pub(crate) fn requested(tracks: &[SourceTrack], db_id: u64) -> BTreeMap<u64, u8> {
    let mut ratings = BTreeMap::new();
    let mut ambiguous = BTreeSet::new();
    if db_id != 0 {
        for track in tracks.iter().filter(|track| {
            track.id != 0
                && track.rating <= 5
                && track.device.is_none()
                && !track.source_unavailable
                && track.master_origin.is_none_or(|(owner, content)| {
                    (owner == 0 || u64::from(owner) == db_id)
                        && (content == 0 || u64::from(content) == track.id)
                })
        }) {
            if ratings
                .insert(track.id, track.rating)
                .is_some_and(|old| old != track.rating)
            {
                ambiguous.insert(track.id);
            }
        }
    }
    ratings.retain(|id, _| !ambiguous.contains(id));
    ratings
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Rating {
    pub owner: (u64, u64),
    pub stars: u8,
}

/// The returned decisions are carried into both writers and verified before
/// publication. Only rows tied to the same owner and audio in both catalogs
/// qualify. Other metadata still passes the full device-change check.
pub(crate) fn reconcile(
    before: &Snapshot,
    previous: Option<&Manifest>,
    db_id: u64,
    requested: &BTreeMap<u64, u8>,
    cached_baseline: bool,
    allow_player_changes: bool,
) -> Result<BTreeMap<u32, Rating>> {
    let Some(previous) = previous.filter(|manifest| {
        manifest.db_id == db_id && manifest.generation.is_some() && !requested.is_empty()
    }) else {
        return Ok(BTreeMap::new());
    };
    let Some(baseline) = &previous.baseline else {
        return Ok(BTreeMap::new());
    };
    let (Some(legacy), Some(one), Some(old_legacy), Some(old_one)) =
        (&before.legacy, &before.one, &baseline.legacy, &baseline.one)
    else {
        return Ok(BTreeMap::new());
    };
    let legacy = unique_ids(legacy);
    let one = unique_ids(one);
    let old_legacy = unique_ids(old_legacy);
    let old_one = unique_ids(old_one);
    let repeated_owners = |owners: &BTreeMap<u32, (u64, u64)>| {
        let mut seen = BTreeSet::new();
        owners
            .values()
            .copied()
            .filter(|owner| !seen.insert(*owner))
            .collect::<BTreeSet<_>>()
    };
    let legacy_repeats = repeated_owners(&before.legacy_identity);
    let one_repeats = repeated_owners(&before.identity);
    let mut decisions = BTreeMap::new();
    for entry in &previous.tracks {
        let Some(&local) = requested.get(&entry.library_id) else {
            continue;
        };
        if entry.preserved != Some(false) {
            continue;
        }
        let id = entry.export_id;
        let owner = (previous.db_id, entry.library_id);
        if baseline.identity.get(&id) != Some(&owner)
            || before.identity.get(&id) != Some(&owner)
            || (!cached_baseline && before.legacy_identity.get(&id) != Some(&owner))
            || legacy_repeats.contains(&owner)
            || one_repeats.contains(&owner)
        {
            continue;
        }
        let path = crate::path_key(entry.audio.trim_start_matches('/'));
        let matches_audio = |track: &Track| {
            !path.is_empty() && crate::path_key(track.path.trim_start_matches('/')) == path
        };
        let row = |catalog: &BTreeMap<_, _>| catalog.get(&id).copied().flatten();
        let (Some(left), Some(right), Some(old_left), Some(old_right)) =
            (row(&legacy), row(&one), row(&old_legacy), row(&old_one))
        else {
            continue;
        };
        if ![left, right, old_left, old_right]
            .into_iter()
            .all(matches_audio)
            || old_left.rating != old_right.rating
            || [left.rating, right.rating, old_left.rating]
                .into_iter()
                .any(|stars| stars > 5)
        {
            continue;
        }
        let old = old_left.rating;
        if !allow_player_changes && (left.rating != old || right.rating != old) {
            continue;
        }
        let local = u32::from(local);
        let conflict = || {
            ExportError::Conflict(format!(
            "The rating for '{title}' changed to different values. Review its rating before syncing.",
            title = right.title,
        ))
        };
        let player = match (left.rating, right.rating) {
            (a, b) if a == b || b == old => a,
            (a, b) if a == old => b,
            _ => return Err(conflict()),
        };
        // Older managed exports had no independent collection rating: their
        // owned rows were written directly from the collection's stars.
        let collection_changed = local != entry.collection_rating.map_or(old, u32::from);
        if collection_changed && player != old && player != local {
            return Err(ExportError::Conflict(format!(
                "The rating for '{title}' changed on the USB. Import its changes before syncing.",
                title = right.title,
            )));
        }
        let stars = if collection_changed { local } else { player };
        if stars != local || player != old {
            decisions.insert(
                id,
                Rating {
                    owner,
                    stars: u8::try_from(stars).map_err(std::io::Error::other)?,
                },
            );
        }
    }
    Ok(decisions)
}

fn unique_ids(library: &Library) -> BTreeMap<u32, Option<&Track>> {
    let mut rows = BTreeMap::new();
    for track in &library.tracks {
        rows.entry(track.id)
            .and_modify(|value| *value = None)
            .or_insert(Some(track));
    }
    rows
}

/// Match the intended owner and rating in both staged databases.
pub(crate) fn verify(after: &Snapshot, ratings: &BTreeMap<u32, Rating>) -> Result<()> {
    if ratings.is_empty() {
        return Ok(());
    }
    let matches = |library: Option<&Library>, owners: &BTreeMap<u32, (u64, u64)>| {
        library.is_some_and(|library| {
            let rows = unique_ids(library);
            ratings.iter().all(|(id, rating)| {
                owners.get(id) == Some(&rating.owner)
                    && rows.get(id).is_some_and(|track| {
                        track.is_some_and(|track| track.rating == u32::from(rating.stars))
                    })
            })
        })
    };
    if matches(after.legacy.as_ref(), &after.legacy_identity)
        && matches(after.one.as_ref(), &after.identity)
    {
        Ok(())
    } else {
        Err(ExportError::Conflict(
            "The device ratings did not verify in both player catalogs.".into(),
        ))
    }
}
