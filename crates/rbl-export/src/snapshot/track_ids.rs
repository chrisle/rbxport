use super::{Library, ReadHistory, Snapshot};
use crate::{ExportError, Result};
#[cfg(unix)]
use rbl_core::durable::{file_identity, FileIdentity};
#[cfg(unix)]
use std::collections::HashMap;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

type Owner = (u64, u64);

pub(crate) fn conflicting_owners(a: Owner, b: Owner) -> bool {
    let differs = |a, b| a != 0 && b != 0 && a != b;
    differs(a.0, b.0) || differs(a.1, b.1)
}

/// Prove equivalent track rows using unique paths and compatible owner IDs.
/// Alternate spellings also require proof that both paths name the same file.
pub(crate) fn checked_equivalent_track_ids(
    root: &Path,
    legacy: &super::Library,
    one: &super::Library,
    legacy_owners: &BTreeMap<u32, Owner>,
    one_owners: &BTreeMap<u32, Owner>,
) -> Option<BTreeMap<u32, u32>> {
    let mut files = crate::device_library::StickFiles::new(root);
    pair_track_ids(legacy, one, legacy_owners, one_owners, |left, right| {
        verified_audio_alias(&mut files, left, right)
    })
}

pub(super) fn pair_track_ids(
    legacy: &Library,
    one: &Library,
    legacy_owners: &BTreeMap<u32, Owner>,
    one_owners: &BTreeMap<u32, Owner>,
    mut same_recording: impl FnMut(&super::Track, &super::Track) -> bool,
) -> Option<BTreeMap<u32, u32>> {
    if legacy.tracks.len() != one.tracks.len() {
        return None;
    }
    let by_path: BTreeMap<_, _> = one.tracks.iter().map(|row| (crate::path_key(&row.path), row)).collect();
    if by_path.len() != one.tracks.len() || by_path.contains_key("") {
        return None;
    }
    let mut paired = BTreeMap::new();
    let mut used = BTreeSet::new();
    for row in &legacy.tracks {
        let target = *by_path.get(&crate::path_key(&row.path))?;
        let same = if row.id == target.id { row == target }
            else { super::Track { id: target.id, ..row.clone() } == *target };
        if !(same || same_recording(row, target))
            || legacy_owners.get(&row.id).zip(one_owners.get(&target.id))
                .is_some_and(|(&left, &right)| conflicting_owners(left, right))
            || !used.insert(target.id) || paired.insert(row.id, target.id).is_some()
        {
            return None;
        }
    }
    Some(paired)
}

fn verified_audio_alias(
    files: &mut crate::device_library::StickFiles, left: &super::Track, right: &super::Track,
) -> bool {
    left.path != right.path
        && (super::Track { id: right.id, path: right.path.clone(), ..left.clone() }) == *right
        && files.plain_file_identity(&left.path).is_some_and(|identity| {
            files.plain_file_identity(&right.path) == Some(identity)
        })
}

pub(crate) fn same_playlist_projection(
    legacy: &[super::Playlist],
    one: &[super::Playlist],
    track_ids: &BTreeMap<u32, u32>,
) -> bool {
    legacy.len() == one.len() && legacy.iter().zip(one).all(|(left, right)| {
        left.id == right.id && left.parent == right.parent && left.name == right.name &&
            left.folder == right.folder && left.sequence == right.sequence &&
            same_track_projection(&left.tracks, &right.tracks, track_ids)
    })
}

pub(crate) fn same_track_projection(
    source: &[u32],
    target: &[u32],
    track_ids: &BTreeMap<u32, u32>,
) -> bool {
    source.len() == target.len() &&
        source.iter().zip(target).all(|(a, b)| track_ids.get(a) == Some(b))
}

/// On a stick without a receipt, canonicalize an audio spelling only when
/// both catalogs have a unique candidate and both paths reach the same file.
/// Numeric IDs are still aligned by the normal first-sync checks.
pub(super) fn normalize_first_sync_audio_paths(snapshot: &mut Snapshot, root: &Path) -> Result<()> {
    let (Some(legacy), Some(one)) = (&mut snapshot.legacy, &mut snapshot.one) else { return Ok(()) };
    let keys = |library: &Library| {
        unique_keys(library.tracks.iter().enumerate().filter_map(|(index, row)| {
            let path = row.path.trim_start_matches('/');
            (!path.is_empty()).then(|| (crate::path_key(path), index))
        }))
    };
    let legacy_keys = keys(legacy);
    let one_keys = keys(one);
    let mut files = crate::device_library::StickFiles::new(root);
    for (key, left) in legacy_keys {
        let (Some(left), Some(right)) = (left, one_keys.get(&key).copied().flatten()) else { continue };
        let (left, right) = (&mut legacy.tracks[left], &mut one.tracks[right]);
        if !verified_audio_alias(&mut files, left, right) {
            continue;
        }
        if snapshot.legacy_identity.get(&left.id).zip(snapshot.identity.get(&right.id))
            .is_some_and(|(&classic, &plus)| conflicting_owners(classic, plus))
        {
            return Err(ExportError::Conflict(format!(
                "The USB's two libraries record conflicting master IDs for the same audio path (Device Library track {}). Reconcile the two device libraries in rekordbox before syncing again.",
                left.id,
            )));
        }
        let file = files.locate(&right.path);
        if let Some(relative) = file.strip_prefix(root).ok().and_then(Path::to_str) {
            right.path = format!("/{}", relative.replace('\\', "/"));
            left.path.clone_from(&right.path);
        }
    }
    Ok(())
}

/// Keep the receipt's audio spelling for planning, when a current catalog
/// still identifies the same owned recording and names the same USB file.
/// Leave the original catalog bytes and every other metadata field alone.
pub(super) fn normalize_owned_audio_paths(
    snapshot: &mut Snapshot, root: &Path, previous: &crate::Manifest, db_id: u64,
) -> Result<()> {
    let Some(baseline) = &previous.baseline else { return Ok(()) };
    if db_id == 0 || previous.db_id != db_id || previous.generation.is_none() {
        return Ok(());
    }
    let canonical = unique_keys(baseline.one.iter().flat_map(|library| &library.tracks)
        .map(|track| (track.id, track.path.as_str())));
    let owned = unique_keys(previous.tracks.iter().filter_map(|row| {
        let owner = (db_id, row.library_id);
        let path = canonical.get(&row.export_id).copied().flatten()?;
        (row.library_id != 0 && row.preserved == Some(false)
            && baseline.identity.get(&row.export_id) == Some(&owner)
            && path.trim_start_matches('/') == row.audio.trim_start_matches('/'))
            .then_some((owner, path))
    }));
    let mut files = crate::device_library::StickFiles::new(root);
    let key = |path: &str| crate::path_key(path.trim_start_matches('/'));
    for (catalog, identities) in [
        (&mut snapshot.legacy, &snapshot.legacy_identity),
        (&mut snapshot.one, &snapshot.identity),
    ] {
        let Some(catalog) = catalog else { continue };
        let previous_path = |track: &super::Track| {
            let path = owned.get(identities.get(&track.id)?).copied().flatten()?;
            (track.path != path && key(&track.path) == key(path)).then_some(path)
        };
        if !catalog.tracks.iter().any(|track| previous_path(track).is_some()) {
            continue;
        }
        let local_paths = unique_keys(catalog.tracks.iter().map(|track| (key(&track.path), track.id)));
        for track in &mut catalog.tracks {
            let Some(path) = previous_path(track) else { continue };
            if local_paths.get(&key(path)).copied().flatten() != Some(track.id)
                || !crate::checked_under(root, path)?.is_file()
                || !files.plain_file_identity(path).is_some_and(|original| {
                    files.plain_file_identity(&track.path) == Some(original)
                })
            {
                return Err(unmatched_receipt_ids());
            }
            track.path = path.to_owned();
        }
    }
    Ok(())
}

/// Recover the saved export IDs independently of the current Device Library
/// IDs. Both catalogs can have replaced an ID since the receipt was written.
pub(super) fn owned_receipt_track_ids(
    snapshot: &Snapshot, previous: &crate::Manifest, db_id: u64,
) -> Result<BTreeMap<u32, u32>> {
    fn by_path(library: &Library) -> BTreeMap<&str, Option<u32>> {
        unique_keys(library.tracks.iter().map(|track| (track.path.trim_start_matches('/'), track.id)))
    }

    let (Some(legacy), Some(one), Some(baseline)) = (&snapshot.legacy, &snapshot.one, &previous.baseline) else {
        return Ok(BTreeMap::new());
    };
    if db_id == 0 || previous.db_id != db_id || previous.generation.is_none() {
        return Ok(BTreeMap::new());
    }
    let legacy = by_path(legacy);
    let one = by_path(one);
    let mut translated = BTreeMap::new();
    for entry in &previous.tracks {
        let path = entry.audio.trim_start_matches('/');
        let owner = (db_id, entry.library_id);
        if entry.library_id == 0 || path.is_empty() || entry.preserved != Some(false)
            || baseline.identity.get(&entry.export_id) != Some(&owner)
        {
            continue;
        }
        let (Some(legacy_id), Some(one_id)) = (legacy.get(path).copied().flatten(), one.get(path).copied().flatten()) else {
            continue;
        };
        if snapshot.legacy_identity.get(&legacy_id) == Some(&owner) && snapshot.identity.get(&one_id) == Some(&owner) {
            if translated.insert(entry.export_id, one_id).is_some() {
                return Err(unmatched_receipt_ids());
            }
        } else if legacy_id != entry.export_id && one_id != entry.export_id {
            return Err(ExportError::Conflict("rekordbox changed the device track identities. Reconcile this device before reusing its previous selection.".into()));
        }
    }
    Ok(translated)
}

pub(super) fn unmatched_receipt_ids() -> ExportError {
    ExportError::Conflict("The renamed USB track IDs do not match the recorded audio. Nothing was changed.".into())
}

/// Names how a USB track's owner IDs changed, for the log only (#720). An
/// owner is blank when both IDs are 0, complete when both are set and partial
/// when exactly one is. Every transition is named; nothing falls through.
pub(super) fn owner_change(old: Owner, new: Owner) -> &'static str {
    #[derive(PartialEq)]
    enum State {
        Blank,
        Partial,
        Complete,
    }
    let state = |o: Owner| match (o.0 == 0, o.1 == 0) {
        (true, true) => State::Blank,
        (false, false) => State::Complete,
        (true, false) | (false, true) => State::Partial,
    };
    if old == new {
        return "owner_unchanged";
    }
    if conflicting_owners(old, new) {
        return "owner_reassigned";
    }
    match (state(old), state(new)) {
        (State::Blank, State::Blank) => "owner_unchanged",
        (State::Partial | State::Complete, State::Blank) => "owner_cleared",
        (State::Blank, State::Complete) => "owner_assigned",
        (State::Blank, State::Partial) => "owner_partly_assigned",
        (State::Partial, State::Complete) => "owner_completed",
        (State::Complete, State::Partial) => "owner_partly_cleared",
        // Neither conflicts, so the one set ID moved to the other slot.
        (State::Partial, State::Partial) => "owner_partly_moved",
        // Two complete owners that differ always conflict, so this is unreachable
        // in practice; name it rather than fall through.
        (State::Complete, State::Complete) => "owner_reassigned",
    }
}

fn unique_keys<K: Ord, V>(entries: impl IntoIterator<Item = (K, V)>) -> BTreeMap<K, Option<V>> {
    let mut keys = BTreeMap::new();
    for (key, id) in entries {
        keys.entry(key)
            .and_modify(|prior| *prior = None)
            .or_insert(Some(id));
    }
    keys
}

#[cfg(unix)]
fn unique_audio_files(library: &Library, root: &Path) -> HashMap<FileIdentity, Option<u32>> {
    let mut files = HashMap::new();
    for track in &library.tracks {
        let Some(path) = crate::existing_audio_file(root, &track.path) else {
            continue;
        };
        let Ok(file) = std::fs::File::open(path) else {
            continue;
        };
        if !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
            continue;
        }
        let Ok(identity) = file_identity(&file) else {
            continue;
        };
        files
            .entry(identity)
            .and_modify(|prior| *prior = None)
            .or_insert(Some(track.id));
    }
    files
}

fn owners_conflict(snapshot: &Snapshot, legacy_id: u32, one_id: u32) -> bool {
    let legacy = snapshot
        .legacy_identity
        .get(&legacy_id)
        .copied()
        .unwrap_or_default();
    let one = snapshot.identity.get(&one_id).copied().unwrap_or_default();
    conflicting_owners(legacy, one)
}

// The existing Windows file identity may be nonunique on ReFS.
#[cfg(unix)]
fn pair_same_file_aliases(
    snapshot: &Snapshot,
    root: &Path,
    legacy: &Library,
    one: &Library,
    one_tracks: &BTreeMap<u32, &super::Track>,
    pairs: &mut BTreeMap<u32, u32>,
    claimed: &mut BTreeSet<u32>,
) {
    let collisions: BTreeSet<_> = legacy
        .tracks
        .iter()
        .filter(|track| {
            !pairs.contains_key(&track.id)
                && !claimed.contains(&track.id)
                && one_tracks.get(&track.id).is_some_and(|other| {
                    snapshot
                        .track_identity_conflict(track, other, Some(root))
                        .is_some()
                })
        })
        .map(|track| track.id)
        .collect();
    // Probe file identities only if an unresolved ID collision would stop
    // this first sync. Count both catalogs so an already paired row can
    // still make another row's physical identity ambiguous.
    if !collisions.is_empty() {
        let classic_files = unique_audio_files(legacy, root);
        for (file, one_id) in unique_audio_files(one, root) {
            let Some(one_id) = one_id.filter(|id| collisions.contains(id)) else {
                continue;
            };
            let Some(legacy_id) = classic_files.get(&file).copied().flatten() else {
                continue;
            };
            if legacy_id != one_id
                && !pairs.contains_key(&legacy_id)
                && !owners_conflict(snapshot, legacy_id, one_id)
            {
                pairs.insert(legacy_id, one_id);
                claimed.insert(one_id);
            }
        }
    }
}

/// A path as a case- and normalization-insensitive volume names it: slashes of
/// either kind, `.` parts and trailing dots or spaces dropped, NFC, lower case.
fn alias_key(path: &str) -> String {
    let parts: Vec<&str> = path
        .split(['/', '\\'])
        .map(|part| part.trim_end_matches(['.', ' ']))
        .filter(|part| !part.is_empty())
        .collect();
    crate::path_key(&parts.join("/"))
}

/// Whether two rows state a different title, artist or album, each present on
/// both sides. A blank or merely respelled value is no conflict.
fn metadata_conflict(a: &super::Track, b: &super::Track) -> bool {
    let key = |text: &str| crate::path_key(text.trim());
    [(&a.title, &b.title), (&a.artist, &b.artist), (&a.album, &b.album)]
        .into_iter()
        .any(|(x, y)| !x.trim().is_empty() && !y.trim().is_empty() && key(x) != key(y))
}

/// Whether two rows that share a numeric ID are two recordings although an
/// owner record is incomplete (#1214). Only positive evidence separates them;
/// ambiguity stays a conflict.
fn distinct_without_owners(
    root: &Path,
    classic: &super::Track,
    plus: &super::Track,
    classic_owner: Owner,
    plus_owner: Owner,
) -> bool {
    // Path strings are compared the way a case-insensitive,
    // normalization-insensitive HFS+/FAT stick reads them, and a spelling
    // difference alone proves nothing.
    if conflicting_owners(classic_owner, plus_owner)
        || (classic_owner.1 != 0 && classic_owner.1 == plus_owner.1)
    {
        return false;
    }
    let (classic_analysis, plus_analysis) = (alias_key(&classic.analysis), alias_key(&plus.analysis));
    let (classic_path, plus_path) = (alias_key(&classic.path), alias_key(&plus.path));
    if [&classic_analysis, &plus_analysis, &classic_path, &plus_path].iter().any(|key| key.is_empty())
        || classic_analysis == plus_analysis
        || classic_path == plus_path
    {
        return false;
    }
    // The same analysis file under two spellings (hard link, alias).
    let analysis_same = {
        let a = crate::existing_audio_file(root, &classic.analysis);
        let b = crate::existing_audio_file(root, &plus.analysis);
        a.zip(b).is_some_and(|(a, b)| rbl_core::durable::same_root(&a, &b).unwrap_or(true))
    };
    if analysis_same {
        return false;
    }
    // Files that exist decide: one file under two names is one recording,
    // an unreadable pair is unknown, two files are two recordings.
    let files = (crate::existing_audio_file(root, &classic.path), crate::existing_audio_file(root, &plus.path));
    if let (Some(classic_file), Some(plus_file)) = &files {
        match rbl_core::durable::same_root(classic_file, plus_file) {
            Ok(false) => return true,
            Ok(true) | Err(_) => return false,
        }
    }
    // Missing or unreadable files: only a conflict in what the rows say
    // the recording is can separate them.
    metadata_conflict(classic, plus)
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
/// recording must move to a free ID. Do the same for independent recordings
/// whose complete owner records and distinct audio establish a disjoint pair.
pub(super) fn align(
    snapshot: &mut Snapshot,
    root: &Path,
    db_id: u64,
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
        .iter()
        .filter_map(|(owner, legacy)| Some(((*legacy)?, one_owners.get(owner).copied().flatten()?)))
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
        if owners_conflict(snapshot, legacy_id, one_id) {
            // The existing first-sync check diagnoses the aligned-ID case.
            if legacy_id == one_id {
                continue;
            }
            return Err(ExportError::Conflict(format!("The USB's two libraries record conflicting master IDs for the same audio path (Device Library track {legacy_id}). Reconcile the two device libraries in rekordbox before syncing again.")));
        }
        pairs.insert(legacy_id, one_id);
        claimed.insert(one_id);
    }

    let one_tracks: BTreeMap<_, _> = one.tracks.iter().map(|track| (track.id, track)).collect();
    #[cfg(unix)]
    pair_same_file_aliases(snapshot, root, legacy, one, &one_tracks, &mut pairs, &mut claimed);

    let mut next = legacy_ids
        .iter()
        .chain(&one_ids)
        .copied()
        .max()
        .unwrap_or(0);
    let distinct_recordings = |classic: &super::Track, plus: &super::Track| {
        let Some(classic_owner) = snapshot.legacy_identity.get(&classic.id) else { return false };
        let Some(plus_owner) = snapshot.identity.get(&plus.id) else { return false };
        if db_id == 0 {
            return false;
        }
        let classic_file = crate::existing_audio_file(root, &classic.path);
        let plus_file = crate::existing_audio_file(root, &plus.path);
        let verified_distinct = || {
            let (Some(classic_file), Some(plus_file)) = (&classic_file, &plus_file) else { return false };
            rbl_core::durable::same_root(classic_file, plus_file).is_ok_and(|same| !same)
        };
        // Both catalogs must record complete master IDs for distinct
        // recordings, with neither recording present or ambiguous in the
        // sibling. rekordbox pairs rows by master IDs, so either may come from
        // another master library that also exported to this device (#720).
        if ![classic_owner.0, classic_owner.1, plus_owner.0, plus_owner.1].contains(&0) {
            return legacy_owners.get(classic_owner) == Some(&Some(classic.id))
                && one_owners.get(plus_owner) == Some(&Some(plus.id))
                && !one_owners.contains_key(classic_owner)
                && !legacy_owners.contains_key(plus_owner)
                && verified_distinct();
        }
        distinct_without_owners(root, classic, plus, *classic_owner, *plus_owner)
    };
    // Number moved rows in ID order so the result never depends on read order.
    let mut ordered: Vec<&super::Track> = legacy.tracks.iter().collect();
    ordered.sort_by_key(|track| track.id);
    for track in ordered {
        if pairs.contains_key(&track.id) {
            continue;
        }
        let Some(other) = one_tracks.get(&track.id) else { continue };
        if !claimed.contains(&track.id) && !distinct_recordings(track, other) {
            continue;
        }
        if claimed.contains(&track.id)
            && snapshot.track_identity_conflict(track, other, Some(root)).is_none()
        {
            return Err(ExportError::Conflict(format!("The USB's two libraries cannot uniquely identify Device Library track {}. Reconcile the two device libraries in rekordbox before syncing again.", track.id)));
        }
        next = next.checked_add(1).ok_or_else(|| {
            ExportError::Conflict("USB track IDs exceed the database range.".into())
        })?;
        pairs.insert(track.id, next);
    }
    pairs.retain(|old, new| *old != *new);
    if pairs.is_empty() {
        adopt_legacy_owners(snapshot, root, &claimed);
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
    adopt_legacy_owners(snapshot, root, &claimed);
    snapshot.legacy_track_ids = pairs;
    Ok(())
}

/// Records the Device Library's owner on the `OneLibrary` row of the same ID
/// when that row's own owner is blank or partial (#720). The selection ties a
/// stick row to a library track by the owner `identity` holds, which is
/// `OneLibrary`'s; an owner only `export.pdb` recorded was ignored, so a
/// selected track the stick already holds was imported as a second copy, or
/// refused as a first-sync disagreement although it was in the sync. A row
/// paired by master IDs (`claimed`) takes it as before. A same-ID row that was
/// never renumbered takes it only when the owner is compatible with the
/// row's own, is held by no other row, and both rows verifiably name one
/// recording: the same path (as the volume spells it) or the same file. Any
/// other pair stays as it was.
fn adopt_legacy_owners(snapshot: &mut Snapshot, root: &Path, claimed: &BTreeSet<u32>) {
    let owners: Vec<(u32, Owner)> = snapshot.legacy_identity.iter().map(|(id, owner)| (*id, *owner)).collect();
    for (id, owner) in owners {
        let complete = owner.0 != 0 && owner.1 != 0;
        let Some(one) = snapshot.identity.get(&id).copied() else {
            snapshot.identity.insert(id, owner);
            continue;
        };
        if !complete || (one.0 != 0 && one.1 != 0) || conflicting_owners(owner, one) {
            continue;
        }
        let same_recording = claimed.contains(&id) || {
            let legacy = snapshot.legacy.iter().flat_map(|l| &l.tracks).find(|t| t.id == id);
            let plus = snapshot.one.iter().flat_map(|l| &l.tracks).find(|t| t.id == id);
            legacy.zip(plus).is_some_and(|(legacy, plus)| {
                let (a, b) = (alias_key(&legacy.path), alias_key(&plus.path));
                (!a.is_empty() && a == b)
                    || crate::existing_audio_file(root, &legacy.path)
                        .zip(crate::existing_audio_file(root, &plus.path))
                        .is_some_and(|(a, b)| rbl_core::durable::same_root(&a, &b).unwrap_or(false))
            })
        };
        let held = snapshot.identity.values().any(|other| *other == owner);
        if same_recording && !held {
            snapshot.identity.insert(id, owner);
        }
    }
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
        align(&mut snapshot, root.path(), 42, &mut [], &[]).unwrap();
        let merged = snapshot.merged_library().unwrap();
        assert_eq!(merged.tracks, snapshot.one.as_ref().unwrap().tracks);
        assert_eq!(snapshot.legacy_track_id(1), 44);
        assert_eq!(snapshot.legacy_track_id(2), 95);
    }

    #[cfg(unix)]
    #[test]
    fn first_sync_pairs_independently_numbered_same_file_aliases_before_id_conflict() {
        let root = tempfile::tempdir().unwrap();
        let music = root.path().join("Music");
        std::fs::create_dir(&music).unwrap();
        let canonical = music.join("Canonical.mp3");
        let alias = music.join("Alias.mp3");
        let other = music.join("Other.mp3");
        std::fs::write(&canonical, b"same recording").unwrap();
        std::fs::hard_link(&canonical, &alias).unwrap();
        std::fs::write(&other, b"distinct recording").unwrap();
        assert!(rbl_core::durable::same_root(&canonical, &alias).unwrap());
        assert!(!rbl_core::durable::same_root(&canonical, &other).unwrap());

        let mut snapshot = Snapshot {
            legacy: Some(Library {
                tracks: vec![track(1, "Other"), track(2, "Alias")],
                playlists: vec![Playlist {
                    id: 10,
                    name: "Classic".into(),
                    tracks: vec![2, 1, 2],
                    ..Default::default()
                }],
            }),
            one: Some(Library {
                tracks: vec![track(1, "Canonical")],
                playlists: vec![Playlist {
                    id: 11,
                    name: "One".into(),
                    tracks: vec![1],
                    ..Default::default()
                }],
            }),
            identity: BTreeMap::from([(1, (42, 101))]),
            ..Default::default()
        };
        let selected = [crate::SourceTrack {
            id: 101,
            ..Default::default()
        }];
        let verify_first_sync = |snapshot: &mut Snapshot| {
            align(snapshot, root.path(), 42, &mut [], &[])?;
            let rewritten = crate::reconcile::rewritten(None, snapshot, None, &selected, &[], 42);
            snapshot.check_baseline_except_at(None, 42, &rewritten, Some(root.path()))
        };
        let mut exact_path = snapshot.clone();
        exact_path.legacy.as_mut().unwrap().tracks[1].path = "/Music/Canonical.mp3".into();
        verify_first_sync(&mut exact_path).unwrap();
        assert_eq!(exact_path.legacy_track_id(2), 1);
        assert_eq!(exact_path.legacy_track_id(1), 3);

        let mut ambiguous = snapshot.clone();
        std::fs::hard_link(&canonical, music.join("SecondAlias.mp3")).unwrap();
        ambiguous
            .legacy
            .as_mut()
            .unwrap()
            .tracks
            .push(track(3, "SecondAlias"));
        let mut conflicting_owner = snapshot.clone();
        conflicting_owner.legacy_identity.insert(2, (42, 102));
        for refused in [&mut ambiguous, &mut conflicting_owner] {
            let error = verify_first_sync(refused).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("different audio paths for track ID 1")
            );
            assert_eq!(refused.legacy_track_id(2), 2);
        }

        let result = verify_first_sync(&mut snapshot);
        assert!(
            result.is_ok(),
            "same-file alias failed first sync: {result:?}"
        );
        assert_eq!(snapshot.legacy_track_id(2), 1);
        assert_eq!(snapshot.legacy_track_id(1), 3);
        let merged = snapshot.merged_library().unwrap();
        assert_eq!(merged.tracks.len(), 2);
        assert_eq!(
            merged
                .playlists
                .iter()
                .find(|playlist| playlist.id == 10)
                .unwrap()
                .tracks,
            [1, 3, 1]
        );
        assert_eq!(
            merged
                .playlists
                .iter()
                .find(|playlist| playlist.id == 11)
                .unwrap()
                .tracks,
            [1]
        );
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
        assert!(align(&mut unknown, root.path(), 42, &mut [], &[])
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
            42,
            &mut invalid_history,
            &[]
        )
        .unwrap_err()
        .to_string()
        .contains("missing track"));

        align(&mut snapshot, root.path(), 42, &mut history, &[]).unwrap();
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

    /// #720: rekordbox pairs catalog rows by complete master IDs, so a device
    /// can hold distinct recordings from another master library under the
    /// same numeric ID in each catalog.
    #[test]
    fn first_sync_renumbers_distinct_recordings_from_another_master_library() {
        let root = tempfile::tempdir().unwrap();
        let music = root.path().join("Music");
        std::fs::create_dir(&music).unwrap();
        std::fs::write(music.join("First.mp3"), b"first recording").unwrap();
        std::fs::write(music.join("Second.mp3"), b"second recording").unwrap();
        let snapshot = Snapshot {
            legacy: Some(Library {
                tracks: vec![track(1, "First")],
                playlists: vec![Playlist {
                    id: 10,
                    tracks: vec![1],
                    ..Default::default()
                }],
            }),
            one: Some(Library {
                tracks: vec![track(1, "Second")],
                ..Default::default()
            }),
            legacy_identity: BTreeMap::from([(1, (77, 101))]),
            identity: BTreeMap::from([(1, (77, 102))]),
            ..Default::default()
        };
        let selected = [crate::SourceTrack {
            id: 101,
            ..Default::default()
        }];

        let mut foreign = snapshot.clone();
        align(&mut foreign, root.path(), 42, &mut [], &[]).unwrap();
        assert_eq!(foreign.legacy_track_id(1), 2);
        assert_eq!(foreign.identity[&1], (77, 102));
        assert_eq!(foreign.identity[&2], (77, 101));
        let merged = foreign.merged_library().unwrap();
        assert_eq!(merged.tracks.len(), 2);
        assert_eq!(merged.playlists[0].tracks, [2]);
        // Neither foreign row belongs to the selected master, so the sync
        // preserves both as device-only rows.
        let rewritten = crate::reconcile::rewritten(None, &foreign, None, &selected, &[], 42);
        assert!(rewritten.tracks.is_empty());
        foreign.check_baseline(None, 42).unwrap();
        foreign
            .check_baseline_except_at(None, 42, &rewritten, Some(root.path()))
            .unwrap();

        // One row from the selected master and one from another library.
        let mut mixed = snapshot.clone();
        mixed.legacy_identity.insert(1, (42, 101));
        align(&mut mixed, root.path(), 42, &mut [], &[]).unwrap();
        assert_eq!(mixed.legacy_track_id(1), 2);
        let rewritten = crate::reconcile::rewritten(None, &mixed, None, &selected, &[], 42);
        assert_eq!(rewritten.tracks, BTreeSet::from([2]));
        mixed
            .check_baseline_except_at(None, 42, &rewritten, Some(root.path()))
            .unwrap();

        // An incomplete owner record does not establish a distinct recording.
        let mut incomplete = snapshot.clone();
        incomplete.identity.insert(1, (77, 0));
        align(&mut incomplete, root.path(), 42, &mut [], &[]).unwrap();
        assert_eq!(incomplete.legacy_track_id(1), 1);

        // Without the audio files the recordings are not verified distinct.
        let mut missing = snapshot.clone();
        let empty = tempfile::tempdir().unwrap();
        align(&mut missing, empty.path(), 42, &mut [], &[]).unwrap();
        assert_eq!(missing.legacy_track_id(1), 1);
        assert!(missing
            .check_baseline(None, 42)
            .unwrap_err()
            .to_string()
            .contains("conflicting master IDs"));
    }

    /// #1214: one numeric ID names two unrelated recordings while a catalog
    /// lacks complete master IDs, so owners cannot pair or separate them.
    #[test]
    fn first_sync_separates_incomplete_owner_rows_that_disagree_on_both_paths() {
        let analysis = |name: &str| format!("/PIONEER/USBANLZ/P001/{name}/ANLZ0000.DAT");
        let build = |classic: Owner, plus: Owner| {
            let mut first = track(1, "First");
            first.analysis = analysis("first");
            first.rating = 3;
            let mut second = track(1, "Second");
            second.analysis = analysis("second");
            second.artist = "Other".into();
            Snapshot {
                legacy: Some(Library {
                    tracks: vec![first],
                    playlists: vec![Playlist { id: 10, tracks: vec![1], ..Default::default() }],
                }),
                one: Some(Library { tracks: vec![second], ..Default::default() }),
                legacy_identity: BTreeMap::from([(1, classic)]),
                identity: BTreeMap::from([(1, plus)]),
                ..Default::default()
            }
        };
        let check = |snapshot: &Snapshot, root: &Path| {
            snapshot.check_baseline_except_at(None, 42, &crate::snapshot::Rewritten::default(), Some(root))
        };
        let empty = tempfile::tempdir().unwrap();
        for (classic, plus) in [((0, 0), (42, 102)), ((42, 101), (0, 0)), ((42, 0), (42, 102)), ((0, 0), (0, 0)), ((42, 101), (42, 0))] {
            let mut snapshot = build(classic, plus);
            align(&mut snapshot, empty.path(), 42, &mut [], &[]).unwrap();
            assert_eq!(snapshot.legacy_track_id(1), 2, "{classic:?} {plus:?}");
            check(&snapshot, empty.path()).unwrap();
            let merged = snapshot.merged_library().unwrap();
            assert_eq!(merged.tracks.len(), 2, "both recordings survive");
            assert_eq!(merged.playlists[0].tracks, [2]);
        }

        // Verified-distinct audio files separate them as well.
        let root = tempfile::tempdir().unwrap();
        let music = root.path().join("Music");
        std::fs::create_dir(&music).unwrap();
        std::fs::write(music.join("First.mp3"), b"first recording").unwrap();
        std::fs::write(music.join("Second.mp3"), b"second recording").unwrap();
        let mut snapshot = build((0, 0), (42, 102));
        align(&mut snapshot, root.path(), 42, &mut [], &[]).unwrap();
        assert_eq!(snapshot.legacy_track_id(1), 2);
        check(&snapshot, root.path()).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn incomplete_owner_rows_for_one_file_or_one_analysis_stay_conflicts() {
        let root = tempfile::tempdir().unwrap();
        let music = root.path().join("Music");
        std::fs::create_dir(&music).unwrap();
        std::fs::write(music.join("First.mp3"), b"one recording").unwrap();
        std::fs::hard_link(music.join("First.mp3"), music.join("Second.mp3")).unwrap();
        let build = |same_analysis: bool, blank_analysis: bool| {
            let mut first = track(1, "First");
            let mut second = track(1, "Second");
            if !blank_analysis {
                first.analysis = "/PIONEER/USBANLZ/P001/a/ANLZ0000.DAT".into();
                second.analysis = if same_analysis { first.analysis.clone() } else { "/PIONEER/USBANLZ/P001/b/ANLZ0000.DAT".into() };
            }
            Snapshot {
                legacy: Some(Library { tracks: vec![first], ..Default::default() }),
                one: Some(Library { tracks: vec![second], ..Default::default() }),
                legacy_identity: BTreeMap::from([(1, (0, 0))]),
                identity: BTreeMap::from([(1, (42, 102))]),
                ..Default::default()
            }
        };
        // The same file under two names is one recording.
        let mut linked = build(false, false);
        align(&mut linked, root.path(), 42, &mut [], &[]).unwrap();
        assert_eq!(linked.legacy_track_id(1), 1);
        // One analysis file, or none to compare, is not evidence of two.
        let empty = tempfile::tempdir().unwrap();
        for (same, blank) in [(true, false), (false, true)] {
            let mut snapshot = build(same, blank);
            align(&mut snapshot, empty.path(), 42, &mut [], &[]).unwrap();
            assert_eq!(snapshot.legacy_track_id(1), 1);
            assert!(snapshot
                .check_baseline_except_at(None, 42, &crate::snapshot::Rewritten::default(), Some(empty.path()))
                .unwrap_err()
                .to_string()
                .contains("differ on"));
        }
    }

    fn incomplete_pair(
        classic: Owner,
        plus: Owner,
        edit: impl Fn(&mut Track, &mut Track),
    ) -> Snapshot {
        let mut first = track(1, "Same");
        let mut second = track(1, "Same");
        first.path = "/Contents/A/Same.mp3".into();
        second.path = "/Contents/B/Same 2.mp3".into();
        first.analysis = "/PIONEER/USBANLZ/P001/aaaa/ANLZ0000.DAT".into();
        second.analysis = "/PIONEER/USBANLZ/P002/bbbb/ANLZ0000.DAT".into();
        edit(&mut first, &mut second);
        Snapshot {
            legacy: Some(Library { tracks: vec![first], ..Default::default() }),
            one: Some(Library { tracks: vec![second], ..Default::default() }),
            legacy_identity: BTreeMap::from([(1, classic)]),
            identity: BTreeMap::from([(1, plus)]),
            ..Default::default()
        }
    }

    const INCOMPLETE: [(Owner, Owner); 5] =
        [((0, 0), (42, 102)), ((42, 101), (0, 0)), ((42, 0), (42, 102)), ((0, 0), (0, 0)), ((42, 101), (42, 0))];

    /// Spelling differences, with files missing or unreadable, are not
    /// evidence of two recordings whatever the owners say.
    #[test]
    fn respelled_paths_of_identical_rows_never_split() {
        type Respelling = (&'static str, fn(&mut Track, &mut Track));
        let empty = tempfile::tempdir().unwrap();
        let respell: [Respelling; 8] = [
            ("audio case", |a, b| b.path = a.path.to_uppercase()),
            ("audio slashes", |a, b| b.path = format!("//{}", a.path.replace('/', "//"))),
            ("audio backslash", |a, b| b.path = a.path.replace('/', "\\")),
            ("audio nfd", |a, b| {
                a.path = "/Contents/Ke\u{e4}.mp3".into();
                b.path = "/Contents/Kea\u{308}.mp3".into();
            }),
            ("audio trailing dot", |a, b| b.path = format!("{}.", a.path)),
            ("analysis case", |a, b| b.analysis = a.analysis.to_lowercase()),
            ("analysis slash", |a, b| b.analysis = a.analysis.trim_start_matches('/').into()),
            ("spelling only, same metadata", |_, _| {}),
        ];
        for (name, edit) in respell {
            for (classic, plus) in INCOMPLETE {
                let mut snapshot = incomplete_pair(classic, plus, |a, b| {
                    if name != "spelling only, same metadata" {
                        edit(a, b);
                    }
                });
                align(&mut snapshot, empty.path(), 42, &mut [], &[]).unwrap();
                assert_eq!(snapshot.legacy_track_id(1), 1, "{name} {classic:?} {plus:?}");
            }
        }
        // Metadata respelled by case or normalization is no conflict either.
        let mut snapshot = incomplete_pair((0, 0), (42, 102), |a, b| {
            a.title = "Kes\u{e4}".into();
            b.title = "KESA\u{308}".into();
            b.artist = String::new();
        });
        align(&mut snapshot, empty.path(), 42, &mut [], &[]).unwrap();
        assert_eq!(snapshot.legacy_track_id(1), 1);
        // One shared master content ID says one recording.
        let mut shared = incomplete_pair((0, 101), (42, 101), |_, b| b.title = "Other".into());
        align(&mut shared, empty.path(), 42, &mut [], &[]).unwrap();
        assert_eq!(shared.legacy_track_id(1), 1);
        // An unknown master library cannot separate anything.
        let mut unknown = incomplete_pair((0, 0), (0, 0), |_, b| b.title = "Other".into());
        align(&mut unknown, empty.path(), 0, &mut [], &[]).unwrap();
        assert_eq!(unknown.legacy_track_id(1), 1);
    }

    /// A Device Library owner is adopted only for rows that name one recording.
    #[test]
    fn legacy_owner_is_adopted_only_for_one_recording() {
        let empty = tempfile::tempdir().unwrap();
        let adopt = |edit: fn(&mut Track, &mut Track), legacy: Owner, plus: Owner| {
            let mut snapshot = incomplete_pair(legacy, plus, edit);
            align(&mut snapshot, empty.path(), 42, &mut [], &[]).unwrap();
            snapshot.identity[&1]
        };
        // Same path, even respelled: adopted, whether blank or half known.
        assert_eq!(adopt(|a, b| b.path = a.path.to_uppercase(), (42, 101), (0, 0)), (42, 101));
        assert_eq!(adopt(|a, b| b.path = a.path.clone(), (42, 101), (42, 0)), (42, 101));
        assert_eq!(adopt(|a, b| b.path = a.path.clone(), (42, 101), (0, 101)), (42, 101));
        // Other paths, files unreadable: nothing says one recording.
        assert_eq!(adopt(|_, _| {}, (42, 101), (0, 0)), (0, 0));
        // A conflicting half stays a conflict.
        assert_eq!(adopt(|a, b| b.path = a.path.clone(), (42, 101), (42, 102)), (42, 102));
    }

    #[test]
    fn missing_files_split_only_on_a_metadata_conflict() {
        let empty = tempfile::tempdir().unwrap();
        for (classic, plus) in INCOMPLETE {
            for edit in [
                (|_: &mut Track, b: &mut Track| b.title = "Other".into()) as fn(&mut Track, &mut Track),
                |a, b| {
                    a.artist = "One".into();
                    b.artist = "Other".into();
                },
                |a, b| {
                    a.album = "One".into();
                    b.album = "Two".into();
                },
            ] {
                let mut snapshot = incomplete_pair(classic, plus, edit);
                align(&mut snapshot, empty.path(), 42, &mut [], &[]).unwrap();
                assert_eq!(snapshot.legacy_track_id(1), 2, "{classic:?} {plus:?}");
                snapshot.merged_library().unwrap();
            }
        }
        // The same analysis, or no analysis, is not two recordings.
        for edit in [
            (|a: &mut Track, b: &mut Track| {
                b.title = "Other".into();
                b.analysis = a.analysis.clone();
            }) as fn(&mut Track, &mut Track),
            |_, b| {
                b.title = "Other".into();
                b.analysis.clear();
            },
            |_, b| {
                b.title = "Other".into();
                b.path.clear();
            },
        ] {
            let mut snapshot = incomplete_pair((0, 0), (42, 102), edit);
            align(&mut snapshot, empty.path(), 42, &mut [], &[]).unwrap();
            assert_eq!(snapshot.legacy_track_id(1), 1);
        }
    }

    #[test]
    fn existing_files_decide_before_any_spelling() {
        let root = tempfile::tempdir().unwrap();
        let music = root.path().join("Contents");
        std::fs::create_dir_all(music.join("A")).unwrap();
        std::fs::create_dir_all(music.join("B")).unwrap();
        std::fs::write(music.join("A/Same.mp3"), b"one").unwrap();
        std::fs::write(music.join("B/Same 2.mp3"), b"two").unwrap();
        // Two different files, identical metadata, different analysis: two.
        let mut distinct = incomplete_pair((0, 0), (42, 102), |_, _| {});
        align(&mut distinct, root.path(), 42, &mut [], &[]).unwrap();
        assert_eq!(distinct.legacy_track_id(1), 2);
        distinct
            .check_baseline_except_at(None, 42, &crate::snapshot::Rewritten::default(), Some(root.path()))
            .unwrap();
        // The same file under another case: one on a case-insensitive volume,
        // a missing file (so one recording) on a case-sensitive one.
        let mut cased = incomplete_pair((0, 0), (42, 102), |_, b| b.path = "/CONTENTS/a/same.MP3".into());
        align(&mut cased, root.path(), 42, &mut [], &[]).unwrap();
        assert_eq!(cased.legacy_track_id(1), 1);
        // Analysis files that are one file stay one recording even with
        // differing metadata.
        #[cfg(unix)]
        {
            let anlz = root.path().join("PIONEER/USBANLZ/P001/aaaa");
            std::fs::create_dir_all(&anlz).unwrap();
            std::fs::write(anlz.join("ANLZ0000.DAT"), b"dat").unwrap();
            std::fs::create_dir_all(root.path().join("PIONEER/USBANLZ/P002/bbbb")).unwrap();
            std::fs::hard_link(anlz.join("ANLZ0000.DAT"), root.path().join("PIONEER/USBANLZ/P002/bbbb/ANLZ0000.DAT")).unwrap();
            let mut linked = incomplete_pair((0, 0), (42, 102), |_, b| b.title = "Other".into());
            align(&mut linked, root.path(), 42, &mut [], &[]).unwrap();
            assert_eq!(linked.legacy_track_id(1), 1);
        }
    }

    #[test]
    fn remapping_does_not_depend_on_read_order() {
        let empty = tempfile::tempdir().unwrap();
        let build = |reverse: bool| {
            let mut snapshot = incomplete_pair((0, 0), (0, 0), |_, b| b.title = "Other".into());
            let (legacy, one) = (snapshot.legacy.as_mut().unwrap(), snapshot.one.as_mut().unwrap());
            for id in [2, 3] {
                let mut a = track(id, &format!("A{id}"));
                let mut b = track(id, &format!("B{id}"));
                a.path = format!("/Contents/a{id}.mp3");
                b.path = format!("/Contents/b{id}.mp3");
                a.analysis = format!("/PIONEER/USBANLZ/P001/a{id}/ANLZ0000.DAT");
                b.analysis = format!("/PIONEER/USBANLZ/P001/b{id}/ANLZ0000.DAT");
                legacy.tracks.push(a);
                one.tracks.push(b);
                snapshot.legacy_identity.insert(id, (0, 0));
                snapshot.identity.insert(id, (0, 0));
            }
            if reverse {
                snapshot.legacy.as_mut().unwrap().tracks.reverse();
            }
            align(&mut snapshot, empty.path(), 42, &mut [], &[]).unwrap();
            (1..=3).map(|id| snapshot.legacy_track_id(id)).collect::<Vec<_>>()
        };
        assert_eq!(build(false), [4, 5, 6]);
        assert_eq!(build(true), build(false));
    }

    #[cfg(unix)]
    #[test]
    fn first_sync_refuses_foreign_master_ids_for_one_hard_linked_file() {
        let root = tempfile::tempdir().unwrap();
        let music = root.path().join("Music");
        std::fs::create_dir(&music).unwrap();
        std::fs::write(music.join("First.mp3"), b"one recording").unwrap();
        std::fs::hard_link(music.join("First.mp3"), music.join("Second.mp3")).unwrap();
        let mut snapshot = Snapshot {
            legacy: Some(Library {
                tracks: vec![track(1, "First")],
                ..Default::default()
            }),
            one: Some(Library {
                tracks: vec![track(1, "Second")],
                ..Default::default()
            }),
            legacy_identity: BTreeMap::from([(1, (77, 101))]),
            identity: BTreeMap::from([(1, (77, 102))]),
            ..Default::default()
        };
        align(&mut snapshot, root.path(), 42, &mut [], &[]).unwrap();
        assert_eq!(snapshot.legacy_track_id(1), 1);
        assert!(snapshot
            .check_baseline_except_at(
                None,
                42,
                &crate::snapshot::Rewritten::default(),
                Some(root.path())
            )
            .unwrap_err()
            .to_string()
            .contains("conflicting master IDs"));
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
        align(&mut snapshot, root.path(), 42, &mut [], &[]).unwrap();
        assert!(snapshot
            .check_baseline(None, 42)
            .unwrap_err()
            .to_string()
            .contains("conflicting master IDs"));

        let legacy = snapshot.legacy.as_mut().unwrap();
        legacy.tracks[0] = track(1, "First");
        snapshot.legacy_identity = BTreeMap::from([(1, (42, 101))]);
        assert!(align(&mut snapshot, root.path(), 42, &mut [], &[])
            .unwrap_err()
            .to_string()
            .contains("conflicting master IDs"));

        snapshot.legacy.as_mut().unwrap().tracks[0].comment = "Device edit".into();
        snapshot.legacy_identity = BTreeMap::from([(1, (42, 102))]);
        align(&mut snapshot, root.path(), 42, &mut [], &[]).unwrap();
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
        align(&mut partial, root.path(), 42, &mut [], &[]).unwrap();
        assert_eq!(partial.legacy_track_id(1), 4);
        assert_eq!(
            partial.identity[&4],
            (0, 102),
            "never combine two incomplete owner records"
        );
    }
}

#[cfg(test)]
mod owner_change_tests {
    use super::owner_change;

    #[test]
    fn every_owner_transition_has_one_stable_name() {
        const BLANK: (u64, u64) = (0, 0);
        const COMPLETE: (u64, u64) = (5, 6);
        const OTHER: (u64, u64) = (7, 8);
        const DB_ONLY: (u64, u64) = (5, 0);
        const CONTENT_ONLY: (u64, u64) = (0, 6);
        let table = [
            (BLANK, BLANK, "owner_unchanged"),
            (BLANK, COMPLETE, "owner_assigned"),
            (BLANK, DB_ONLY, "owner_partly_assigned"),
            (BLANK, CONTENT_ONLY, "owner_partly_assigned"),
            (COMPLETE, BLANK, "owner_cleared"),
            (COMPLETE, COMPLETE, "owner_unchanged"),
            (COMPLETE, OTHER, "owner_reassigned"),
            (COMPLETE, (5, 9), "owner_reassigned"),
            (COMPLETE, (9, 6), "owner_reassigned"),
            (COMPLETE, DB_ONLY, "owner_partly_cleared"),
            (COMPLETE, CONTENT_ONLY, "owner_partly_cleared"),
            (COMPLETE, (9, 0), "owner_reassigned"),
            (COMPLETE, (0, 9), "owner_reassigned"),
            (DB_ONLY, BLANK, "owner_cleared"),
            (CONTENT_ONLY, BLANK, "owner_cleared"),
            (DB_ONLY, COMPLETE, "owner_completed"),
            (CONTENT_ONLY, COMPLETE, "owner_completed"),
            (DB_ONLY, (9, 6), "owner_reassigned"),
            (DB_ONLY, (5, 9), "owner_completed"),
            (CONTENT_ONLY, (5, 9), "owner_reassigned"),
            (DB_ONLY, DB_ONLY, "owner_unchanged"),
            (DB_ONLY, (9, 0), "owner_reassigned"),
            (DB_ONLY, CONTENT_ONLY, "owner_partly_moved"),
            (CONTENT_ONLY, DB_ONLY, "owner_partly_moved"),
        ];
        for (old, new, expected) in table {
            assert_eq!(owner_change(old, new), expected, "{old:?} -> {new:?}");
        }
    }
}
