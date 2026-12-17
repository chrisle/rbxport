//! Retain device-only playlists/tracks and history while replacing the selected
//! master-library portion. Device identities are never inferred from titles.
use crate::{
    snapshot::{Library, Playlist, Snapshot},
    sync_record::SyncRecord,
    DeviceTrack, ExportError, ExportOptions, Manifest, Result, SourcePlaylist, SourceTrack,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};
pub(crate) const DEVICE_PLAYLIST_ID_BASE: u64 = 1 << 63;
/// Every query here reads the device, so a failure is a read failure.
fn sql(e: impl std::fmt::Display) -> ExportError {
    ExportError::OneLibraryRead(e.to_string())
}

/// Establish one playlist ID namespace before planning or checking removals.
/// [OBS: fixture] the two USB databases can describe the same tree with different
/// IDs. Each sync file is interpreted against its own database, never the other.
/// Existing rbxport baselines already use one namespace and keep their edit checks.
pub(crate) fn playlist_namespace(root: &Path, before: &mut Snapshot, previous: Option<&Manifest>, db_id: u64) -> Option<SyncRecord> {
    let dir = crate::export_root(root).join("rekordbox");
    let first_sync = previous.is_none();
    let mut recorded_ids = BTreeSet::new();
    let mut unique_master_ids = true;
    let mut read = |name: &str, library: &Library| std::fs::read(dir.join(name)).ok()
        .and_then(|bytes| crate::sync_record::parse_with_master_id_check(&bytes, first_sync))
        .filter(|(r, _)| r.db_id == db_id && db_id != 0)
        .map(|(mut r, unique)| {
            if first_sync {
                unique_master_ids &= unique;
                recorded_ids.extend(r.device_ids.values().copied());
            }
            let mut counts = BTreeMap::<u32, usize>::new();
            for id in r.device_ids.values() { *counts.entry(*id).or_default() += 1; }
            r.device_ids.retain(|master, id| counts.get(id) == Some(&1) && library.playlists.iter().any(|p| p.id == *id && p.folder == r.folders.contains(master)));
            r
        });
    let legacy_record = before.legacy.as_ref().and_then(|library| read("playlists3.sync", library));
    let plus_record = before.one.as_ref().and_then(|library| read("playlists3Plus.sync", library));
    if previous.and_then(|m| m.baseline.as_ref()).is_some() {
        return plus_record.or(legacy_record);
    }
    let (Some(legacy), Some(one)) = (&mut before.legacy, &before.one) else {
        return plus_record.or(legacy_record);
    };
    let mut pairs = BTreeMap::new();
    if let (Some(left), Some(right)) = (&legacy_record, &plus_record) {
        let unique = |record: &SyncRecord, id: u32| record.device_ids.values().filter(|value| **value == id).count() == 1;
        // Place parents first, so a same-named row in another folder cannot
        // silently stand in for this row. Conflicting contents remain separate.
        loop {
            let count = pairs.len();
            for (master, id) in &left.device_ids {
                let Some(other_id) = right.device_ids.get(master) else { continue };
                if pairs.contains_key(id) || !unique(left, *id) || !unique(right, *other_id) { continue; }
                let Some(a) = legacy.playlists.iter().find(|p| p.id == *id) else { continue };
                let Some(b) = one.playlists.iter().find(|p| p.id == *other_id) else { continue };
                let same_parent = (a.parent == 0 && b.parent == 0) || pairs.get(&a.parent) == Some(&b.parent);
                if same_parent && a.name == b.name && a.folder == b.folder && a.tracks == b.tracks {
                    pairs.insert(*id, *other_id);
                }
            }
            if pairs.len() == count { break; }
        }
        if first_sync && unique_master_ids {
            let paired_folders = left.folders.iter().filter_map(|master| {
                let id = left.device_ids.get(master)?;
                Some((*id, *pairs.get(id)?))
            }).collect();
            pair_crossed_device_playlists(legacy, one, &recorded_ids, &paired_folders, &mut pairs);
        }
    }
    let floor = previous.into_iter().flat_map(|m| &m.playlists).map(|p| p.export_id).max().unwrap_or(0);
    let ids = crate::snapshot::legacy_playlist_ids_with(legacy, one, floor, &pairs);
    for node in &mut legacy.playlists {
        node.id = ids.get(&node.id).copied().unwrap_or(node.id);
        if node.parent != 0 { node.parent = ids.get(&node.parent).copied().unwrap_or(node.parent); }
    }
    plus_record.or_else(|| legacy_record.map(|mut record| {
        record.device_ids = record.device_ids.into_iter().filter_map(|(master, id)| ids.get(&id).map(|mapped| (master, *mapped))).collect();
        record
    }))
}

/// Separately edited device libraries can give the same two IDs to two
/// same-named playlists in opposite order. A clear permutation within proven
/// folders takes precedence over the same-ID match. A move or content edit
/// without a reciprocal match still reaches the existing conflict check.
fn pair_crossed_device_playlists(
    legacy: &Library, one: &Library, recorded_ids: &BTreeSet<u32>,
    paired_folders: &BTreeMap<u32, u32>, pairs: &mut BTreeMap<u32, u32>,
) {
    let unique_ids = |library: &Library| {
        let mut ids = BTreeSet::new();
        library.playlists.iter().all(|p| p.id != 0 && ids.insert(p.id))
    };
    if paired_folders.len() < 2 || !unique_ids(legacy) || !unique_ids(one) { return; }
    let right_children = unique_leaf_playlists(one);
    let mut crossings = BTreeMap::new();
    for ((parent, name), left) in unique_leaf_playlists(legacy) {
        let (Some(left), Some(&right_parent)) = (left, paired_folders.get(&parent)) else { continue; };
        let Some(Some(right)) = right_children.get(&(right_parent, name)) else { continue; };
        if left.id != right.id && left.tracks == right.tracks
            && !recorded_ids.contains(&left.id) && !recorded_ids.contains(&right.id)
        {
            crossings.insert(left.id, (left, *right));
        }
    }
    for (id, (left, right)) in &crossings {
        if let Some((other, reverse)) = crossings.get(&right.id) {
            if reverse.id == *id && left.name == other.name && left.tracks != other.tracks {
                pairs.insert(*id, right.id);
            }
        }
    }
}

fn unique_leaf_playlists(library: &Library) -> BTreeMap<(u32, &str), Option<&Playlist>> {
    let mut children = BTreeMap::new();
    for playlist in library.playlists.iter().filter(|p| !p.folder) {
        children.entry((playlist.parent, playlist.name.as_str()))
            .and_modify(|existing| *existing = None)
            .or_insert(Some(playlist));
    }
    children
}

#[allow(clippy::too_many_arguments, reason = "shared validated playlist record accompanies the snapshot")]
pub fn prepare(
    root: &Path,
    before: &Snapshot,
    previous: Option<&Manifest>,
    tracks: &[SourceTrack],
    playlists: &[SourcePlaylist],
    db_id: u64,
    options: &ExportOptions<'_>,
    record: Option<&SyncRecord>,
) -> Result<Prepared> {
    // The library's entries, by track key, before any track is tied to the
    // device row it came from.
    let keys: Vec<String> = tracks.iter().map(|t| crate::track_key(t.id, &t.source_path.to_string_lossy())).collect();
    let mut tracks = tracks.to_vec();
    let mut playlists = playlists.to_vec();
    // A playlist carried under a new id must not take one an earlier export
    // recorded: that would read as the library's playlist, and be taken off.
    // Nor one the stick held at that export and has since deleted: that
    // would read as a deletion undone (`check_database_changes`).
    let baseline = previous.and_then(|m| m.baseline.as_ref());
    let recorded = previous
        .into_iter()
        .flat_map(|m| m.playlists.iter().map(|p| p.export_id))
        .chain(record.iter().flat_map(|r| r.device_ids.values().copied()))
        .chain(
            baseline
                .into_iter()
                .flat_map(|b| b.legacy.iter().chain(&b.one))
                .flat_map(|l| l.playlists.iter().map(|p| p.id)),
        )
        .max()
        .unwrap_or(0);
    let Some(current) = before.merged_library_above(recorded) else {
        return Ok(Prepared { tracks, playlists, device_additions: BTreeSet::new() });
    };
    identify_playlists(&mut playlists, previous, record, before);
    if let Some(invalid) = options.invalid_playlist_timestamps {
        protect_foreign_membership(before, previous, db_id, &playlists, invalid)?;
    }
    let existing_sources = sources(root, before)?;
    identify_tracks(&mut tracks, before, previous, db_id, &existing_sources);
    let (mut additions, mut dropped) = device_additions(before, previous, &keys, &playlists);
    let (kept_here, left_out) = rekordbox_device_additions(before, previous, record, &tracks, &playlists);
    additions.extend(kept_here);
    // Without a record of this app's, every track on the stick is the
    // stick's already, and is kept whether a playlist names it or not.
    if previous.is_some() {
        dropped.extend(left_out.into_iter().filter(|id| existing_sources.contains_key(id)));
    }
    let kept: BTreeSet<u32> = additions.values().flatten().flatten().copied().collect();
    retain_device_only(root, &current, &mut tracks, &mut playlists, before, previous, &existing_sources, record, options.keep_unlisted, &kept, &dropped)?;
    keep_device_additions(&tracks, &mut playlists, &additions)?;
    if options.keep_unlisted {
        keep_stick_order(&mut playlists, previous);
    }
    Ok(Prepared { tracks, playlists, device_additions: additions.into_keys().collect() })
}

/// Unknown change times cannot authorize replacing foreign playlist entries.
/// Even matching source rows can be skipped before publication if their audio
/// fails, so a verified empty device playlist is the only safe foreign match.
fn protect_foreign_membership(
    before: &Snapshot,
    previous: Option<&Manifest>,
    db_id: u64,
    playlists: &[SourcePlaylist],
    invalid: &BTreeSet<u64>,
) -> Result<()> {
    let possible_owner = previous.filter(|m| m.db_id == db_id);
    for p in playlists.iter().filter(|p| p.device_id != 0 && !p.device_only && !p.folder && invalid.contains(&p.id)) {
        let owned = possible_owner.is_some_and(|m| {
            m.playlists.iter().any(|old| {
                old.export_id == p.device_id && old.library_id == p.id && !old.device_only && !old.folder
            }) && m.baseline.as_ref().is_some_and(|baseline| stick_now(baseline, p.device_id).is_some())
        });
        if owned || stick_now(before, p.device_id).is_some_and(|members| members.is_empty()) {
            continue;
        }
        return Err(ExportError::Conflict(format!(
            "Cannot safely sync playlist '{}' over its existing USB copy because the library entry timestamps could not be read",
            p.name,
        )));
    }
    Ok(())
}

/// What [`prepare`] makes of a selection.
#[derive(Debug)]
pub struct Prepared {
    pub tracks: Vec<SourceTrack>,
    pub playlists: Vec<SourcePlaylist>,
    /// The device ids of the selected playlists the stick holds with
    /// entries added on the stick (see [`device_additions`]): each is
    /// written either as the stick has it or as the library has it, and
    /// either way on purpose, so the check for device edits a sync would
    /// overwrite leaves them out.
    pub device_additions: BTreeSet<u32>,
}

/// The selected playlists whose copy on the stick is the library's, as the
/// last sync wrote it, with entries added on the stick, by device id; and
/// for each, the entries to write: the stick's (`Some`) while the library's
/// playlist is unchanged since that sync, and the library's (`None`) once it
/// has changed.
///
/// That is what rekordbox's sync does with a track added to a synced
/// playlist in its Devices tree [OBS rekordbox 7.2.14.0323 for Windows,
/// chris-win11 2026-10-12, #309, `docs/reference/usb-export-db.md` "What a
/// later sync does to a playlist edited on the device"]: a sync with the
/// library's playlist unchanged keeps the added entry; one after the
/// library's playlist changed rewrites it from the library, and the added
/// track stays on the stick in no playlist. It never adds the entry to the
/// library. Its record keeps the time the library playlist's entries last
/// changed; [ASSUME] it rewrites a playlist when that time has moved. The
/// library's entries are compared here instead, as the last sync recorded
/// them (`ManifestPlaylist::library_entries`). An older record has none; the
/// build that wrote it put every selected playlist on the stick as the
/// library had it, so the stick's copy at that sync stands in.
///
/// Only an addition was observed: the stick's playlist must hold the
/// library's entries in their order, with the same name and place as the
/// last sync left it, and both of the stick's libraries must agree on it.
/// A playlist edited any other way on the stick (an entry of the library's
/// removed or moved, a rename, an edit in one library alone, as a player
/// makes) is left out, and the sync stops on it as before [UNKNOWN: what
/// rekordbox does with those].
///
/// Also returns the device ids of the added entries a playlist rewritten from
/// the library takes out. rekordbox leaves such a track on the stick, in no
/// playlist; so does [`retain_device_only`], even when it is one an earlier
/// export put there for a playlist this sync no longer selects (#471).
fn device_additions(
    before: &Snapshot,
    previous: Option<&Manifest>,
    keys: &[String],
    playlists: &[SourcePlaylist],
) -> (BTreeMap<u32, Option<Vec<u32>>>, BTreeSet<u32>) {
    let mut out = BTreeMap::new();
    let mut dropped = BTreeSet::new();
    let Some((previous, baseline)) = previous.and_then(|m| m.baseline.as_ref().map(|b| (m, b))) else { return (out, dropped) };
    // A library track's device id, as the last sync recorded it: the track
    // it exported before one it only carried.
    let export_ids = recorded_ids(previous);
    let keys_by_id: BTreeMap<u32, String> = export_ids.iter().map(|(key, id)| (*id, key.clone())).collect();
    for p in playlists.iter().filter(|p| !p.folder && !p.device_only && p.device_id != 0 && p.id != 0 && p.id < DEVICE_PLAYLIST_ID_BASE) {
        let Some(recorded) = previous.playlists.iter().find(|m| m.export_id == p.device_id && m.library_id == p.id && !m.device_only && !m.folder) else { continue };
        let Some((stick, at_sync)) = stick_copy(before, baseline, p.device_id) else { continue };
        let library_then: Option<Vec<String>> = recorded.library_entries.clone()
            .or_else(|| at_sync.iter().map(|id| keys_by_id.get(id).cloned()).collect());
        let Some(library_then) = library_then else { continue };
        // The library's entries at that sync, as the stick numbers them.
        let Some(written) = library_then.iter().map(|key| export_ids.get(key).copied()).collect::<Option<Vec<u32>>>() else { continue };
        if stick == written || !is_subsequence(&written, &stick) {
            continue;
        }
        let library_now: Option<Vec<&String>> = p.track_indices.iter().map(|i| keys.get(*i)).collect();
        let unchanged = library_now.is_some_and(|now| now.len() == library_then.len() && now.iter().zip(&library_then).all(|(a, b)| *a == b));
        if !unchanged {
            dropped.extend(stick.iter().filter(|id| !written.contains(id)));
        }
        out.insert(p.device_id, unchanged.then_some(stick));
    }
    (out, dropped)
}

/// The device id the last sync recorded for each track, by key.
fn recorded_ids(previous: &Manifest) -> BTreeMap<String, u32> {
    let mut ids = BTreeMap::new();
    for carried in [false, true] {
        for t in previous.tracks.iter().filter(|t| (t.preserved == Some(true)) == carried) {
            ids.entry(t.key()).or_insert(t.export_id);
        }
    }
    ids
}

/// Keeps what the last sync recorded of the library when the request was
/// read back from the stick (`RequestSource::DeviceContents`). Such a request
/// names every track by its file on the stick and every playlist by its
/// entries there, so the record made from it alone would read as a sync in
/// which the library held what the stick does, and the next sync would take
/// a dropped track out again.
///
/// `before` is the stick as the request was read, and `trusted` the files
/// on it that are still as the last sync left them. Anything a player or
/// rekordbox had changed by then keeps the last sync's record too
/// ([`keep_unseen_edits`]), so the next sync still stops on it.
pub(crate) fn keep_library_record(manifest: &mut Manifest, previous: &Manifest, before: &Snapshot, trusted: &BTreeSet<String>) -> UnseenEdits {
    if previous.db_id != manifest.db_id {
        return UnseenEdits::default();
    }
    let unseen = UnseenEdits {
        catalogs: keep_unseen_edits(manifest, previous, before),
        analysis: keep_unseen_analysis(manifest, previous, trusted),
    };
    let keys: BTreeMap<u32, String> = recorded_ids(previous).into_iter().map(|(key, id)| (id, key)).collect();
    // A record older than `collection_rating`: that build wrote the
    // library's stars to both catalogs.
    let written = previous.baseline.as_ref();
    let stars = |library: Option<&Library>| -> BTreeMap<u32, u32> {
        library.into_iter().flat_map(|l| &l.tracks).map(|t| (t.id, t.rating)).collect()
    };
    let (legacy, one) = (stars(written.and_then(|b| b.legacy.as_ref())), stars(written.and_then(|b| b.one.as_ref())));
    let written_stars = |id: u32| legacy.get(&id).filter(|stars| one.get(&id) == Some(*stars))
        .and_then(|stars| u8::try_from(*stars).ok()).filter(|stars| *stars <= 5);

    let old: BTreeMap<u32, &crate::ManifestTrack> = previous.tracks.iter().filter(|t| t.library_id != 0).map(|t| (t.export_id, t)).collect();
    let mut named: BTreeSet<u64> = manifest.tracks.iter().map(|t| t.library_id).filter(|id| *id != 0).collect();
    for track in manifest.tracks.iter_mut().filter(|t| t.library_id == 0) {
        let Some(old) = old.get(&track.export_id).filter(|old| crate::path_key(&old.audio) == crate::path_key(&track.audio)) else { continue };
        if !named.insert(old.library_id) {
            continue;
        }
        track.library_id = old.library_id;
        track.source.clone_from(&old.source);
        track.size = old.size;
        track.modified = old.modified;
        track.conversion.clone_from(&old.conversion);
        track.conversion_source_hash = old.conversion_source_hash;
        track.collection_rating = old.collection_rating.or_else(|| written_stars(old.export_id));
        if !track.in_place {
            // The hash is of the copy as that sync left it, so it goes only
            // with the stamp taken then.
            if old.copy_stamp.is_some() {
                track.audio_hash = old.audio_hash;
                track.copy_stamp = old.copy_stamp;
            } else {
                track.audio_hash = 0;
            }
        }
    }
    for playlist in manifest.playlists.iter_mut().filter(|p| !p.device_only && !p.folder) {
        let Some(old) = previous.playlists.iter().find(|old| old.export_id == playlist.export_id
            && old.library_id == playlist.library_id && !old.device_only && !old.folder) else { continue };
        playlist.history_id = old.history_id;
        if playlist.library_id != 0 {
            playlist.library_entries = old.library_entries.clone().or_else(|| {
                stick_now(written?, old.export_id)?.iter().map(|id| keys.get(id).cloned()).collect()
            });
        }
    }
    for id in &previous.loose {
        if named.contains(id) && !manifest.loose.contains(id) {
            manifest.loose.push(*id);
        }
    }
    // Which revision of each library file the stick was written from.
    if let (Some(now), Some(old)) = (&mut manifest.generation, &previous.generation) {
        for (path, revision) in &old.inputs {
            now.inputs.entry(path.clone()).or_insert_with(|| revision.clone());
        }
    }
    unseen
}

/// Edits made on the stick since the last sync that a device edit from here
/// published along with its own. Its record must not vouch for them.
#[derive(Debug, Default)]
pub(crate) struct UnseenEdits {
    /// The record's baseline differs from what the stick holds, so it cannot
    /// stand in for reading the stick.
    pub catalogs: bool,
    /// The analysis files changed since the last sync, by path on the stick.
    pub analysis: BTreeSet<String>,
}

/// Puts the last sync's rows back in the new baseline wherever the stick
/// already differed from them, and leaves the rest as just published.
/// Returns whether any were.
fn keep_unseen_edits(manifest: &mut Manifest, previous: &Manifest, before: &Snapshot) -> bool {
    let (Some(now), Some(old)) = (&mut manifest.baseline, &previous.baseline) else { return false };
    let mut kept = false;
    let mut deleted = BTreeSet::new();
    for (now, before, old) in [(&mut now.legacy, &before.legacy, &old.legacy), (&mut now.one, &before.one, &old.one)] {
        let (Some(now), Some(before), Some(old)) = (now, before, old) else { continue };
        let held: BTreeMap<u32, _> = before.tracks.iter().map(|t| (t.id, t)).collect();
        let synced: BTreeMap<u32, _> = old.tracks.iter().map(|t| (t.id, t)).collect();
        for track in &mut now.tracks {
            let (Some(held), Some(synced)) = (held.get(&track.id), synced.get(&track.id)) else { continue };
            if held != synced {
                *track = (*synced).clone();
                kept = true;
            }
        }
        // A track deleted on the stick, which this edit did not put back.
        let published: BTreeSet<u32> = now.tracks.iter().map(|t| t.id).collect();
        for synced in old.tracks.iter().filter(|t| !held.contains_key(&t.id) && !published.contains(&t.id)) {
            now.tracks.push(synced.clone());
            deleted.insert(synced.id);
            kept = true;
        }
        for synced in &old.playlists {
            let held = before.playlists.iter().find(|p| p.id == synced.id);
            if held.is_some_and(|held| held.parent == synced.parent && held.name == synced.name && held.folder == synced.folder && held.tracks == synced.tracks) {
                continue;
            }
            kept = true;
            match now.playlists.iter_mut().find(|p| p.id == synced.id) {
                Some(row) => row.clone_from(synced),
                // Deleted on the stick, which is an edit as well.
                None => now.playlists.push(synced.clone()),
            }
        }
    }
    // A deleted track's entry holds its id, which the next sync would
    // otherwise give to another track, putting this one back under a new id
    // that no check connects with the deletion.
    for old in previous.tracks.iter().filter(|t| deleted.contains(&t.export_id)) {
        if !manifest.tracks.iter().any(|t| t.export_id == old.export_id) {
            manifest.tracks.push(old.clone());
        }
    }
    // A playlist deleted on the stick is found by its recorded entry.
    for old in previous.playlists.iter().filter(|p| !p.device_only && p.export_id != 0) {
        if !manifest.playlists.iter().any(|p| p.export_id == old.export_id) {
            manifest.playlists.push(old.clone());
        }
    }
    let synced: BTreeSet<&String> = old.cues.iter().collect();
    let added: BTreeSet<&String> = before.cues.iter().filter(|row| !synced.contains(row)).collect();
    let edited: BTreeSet<u32> = added.iter().filter_map(|row| crate::snapshot::cue_content(row)).collect();
    if !added.is_empty() {
        now.cues.retain(|row| synced.contains(row)
            || !added.contains(row) && !crate::snapshot::cue_content(row).is_some_and(|id| edited.contains(&id)));
        kept = true;
    }
    if before.my_tags != old.my_tags {
        now.my_tags.clone_from(&old.my_tags);
        kept = true;
    }
    for (id, tags) in &before.tag_memberships {
        if old.tag_memberships.get(id) == Some(tags) {
            continue;
        }
        kept = true;
        match old.tag_memberships.get(id) {
            Some(tags) => now.tag_memberships.insert(*id, tags.clone()),
            None => now.tag_memberships.remove(id),
        };
    }
    // A track whose last tag was taken off on the stick, read from OneLibrary.
    if before.one.is_some() {
        for (id, tags) in old.tag_memberships.iter().filter(|(id, _)| !before.tag_memberships.contains_key(id)) {
            now.tag_memberships.insert(*id, tags.clone());
            kept = true;
        }
    }
    kept
}

/// Keeps the last sync's cue receipts for analysis files changed since, and
/// returns their paths: the player's cues are in them
/// (`analysis_cues::check_removed`).
fn keep_unseen_analysis(manifest: &mut Manifest, previous: &Manifest, trusted: &BTreeSet<String>) -> BTreeSet<String> {
    let mut unseen = BTreeSet::new();
    let old: BTreeMap<u32, &crate::ManifestTrack> = previous.tracks.iter().map(|t| (t.export_id, t)).collect();
    let receipts = previous.generation.as_ref();
    for track in &mut manifest.tracks {
        let Some(old) = old.get(&track.export_id).filter(|old| !old.anlz_dir.is_empty() && old.anlz_dir == track.anlz_dir) else { continue };
        for extension in ["DAT", "EXT", "2EX"] {
            let path = format!("{}/ANLZ0000.{extension}", old.anlz_dir.trim_start_matches('/'));
            let hash = old.analysis_hashes.get(extension);
            if trusted.contains(&path) || hash.is_some() && hash == track.analysis_hashes.get(extension) {
                continue;
            }
            let cues = receipts.and_then(|g| g.analysis_cues.get(&path).cloned()
                .or_else(|| (g.outputs.get(&path) == Some(&None)).then(Vec::new)));
            if hash.is_none() && cues.is_none() {
                continue;
            }
            match hash {
                Some(hash) => track.analysis_hashes.insert(extension.to_owned(), *hash),
                None => track.analysis_hashes.remove(extension),
            };
            if let Some(now) = &mut manifest.generation {
                match cues {
                    Some(cues) => now.analysis_cues.insert(path.clone(), cues),
                    None => now.analysis_cues.remove(&path),
                };
            }
            unseen.insert(path);
        }
    }
    unseen
}

/// How far apart, in milliseconds, the `Timestamp` rekordbox's sync record
/// keeps for a playlist and the library entries' latest change time
/// (`SourcePlaylist::entries_changed_ms`) may be and still be the same
/// change. rekordbox recorded `1791846371399` for an entry created at
/// `.399` (0 ms) and `1791847083155` for one created at `.154` (1 ms)
/// [OBS #309]: its own clock against the millisecond the row keeps. Any
/// library edit made since is later than the sync that wrote the record,
/// which takes far longer than this.
const SAME_CHANGE_MS: u64 = 2;

/// [`device_additions`] for a stick rekordbox synced and rbxport has not:
/// with no record of its own, it goes by rekordbox's. Its sync record keeps,
/// for each ticked playlist, the time the library playlist's entries last
/// changed [OBS rekordbox 7.2.14, #309]. While the library's time is still
/// that one, the playlist is written as the stick has it, entries added on
/// the stick included, as rekordbox's own sync keeps them; once it has
/// moved, from the library, as before.
///
/// As for a stick rbxport synced, only an addition counts: the stick's
/// playlist must hold the library's entries now, in their order, and both
/// of its libraries must agree on it. Anything else is written from the
/// library, as a first sync from here always has [UNKNOWN: what rekordbox
/// does with a removal, a reorder or an edit in one library].
///
/// A track dropped on the stick from here before any sync leaves a record
/// that knows nothing of the library's playlists, so rekordbox's still
/// decides for each one that record does not name as the library's. Also
/// returns the entries that playlists written from the library leave out.
fn rekordbox_device_additions(
    before: &Snapshot,
    previous: Option<&Manifest>,
    record: Option<&SyncRecord>,
    tracks: &[SourceTrack],
    playlists: &[SourcePlaylist],
) -> (BTreeMap<u32, Option<Vec<u32>>>, BTreeSet<u32>) {
    let mut out = BTreeMap::new();
    let mut dropped = BTreeSet::new();
    let Some(record) = record else { return (out, dropped) };
    for p in playlists.iter().filter(|p| !p.folder && !p.device_only && p.device_id != 0 && p.id != 0 && p.id < DEVICE_PLAYLIST_ID_BASE) {
        if previous.is_some_and(|m| m.playlists.iter().any(|old| old.export_id == p.device_id && old.library_id == p.id && !old.device_only)) {
            continue;
        }
        let Some(stick) = stick_now(before, p.device_id) else { continue };
        let unchanged = record.timestamps.get(&p.id).zip(p.entries_changed_ms)
            .is_some_and(|(recorded, changed)| recorded.abs_diff(changed) <= SAME_CHANGE_MS);
        // The library's entries as the stick numbers them; one the stick
        // does not hold means the library's playlist has changed after all.
        let library: Vec<Option<u32>> = p.track_indices.iter().map(|i| tracks.get(*i).and_then(|t| t.device.as_ref()).map(|d| d.id)).collect();
        let held = library.iter().copied().collect::<Option<Vec<u32>>>();
        if unchanged && held.is_some_and(|held| stick != held && is_subsequence(&held, &stick)) {
            out.insert(p.device_id, Some(stick));
        } else {
            let library: BTreeSet<u32> = library.into_iter().flatten().collect();
            dropped.extend(stick.into_iter().filter(|id| !library.contains(id)));
        }
    }
    (out, dropped)
}

/// The stick's playlist `id`, when every library the stick holds has it,
/// as a playlist, with the same entries.
fn stick_now(before: &Snapshot, id: u32) -> Option<Vec<u32>> {
    let mut found: Option<Vec<u32>> = None;
    for library in [&before.legacy, &before.one].into_iter().flatten() {
        let now = library.playlists.iter().find(|p| p.id == id)?;
        if now.folder || found.as_ref().is_some_and(|tracks| *tracks != now.tracks) {
            return None;
        }
        found.get_or_insert_with(|| now.tracks.clone());
    }
    found
}

/// The stick's playlist `id` now and as the last sync left it, when every
/// library the stick holds has it with the same entries now, and with the
/// name and place it had then.
fn stick_copy(before: &Snapshot, baseline: &Snapshot, id: u32) -> Option<(Vec<u32>, Vec<u32>)> {
    let mut found: Option<(Vec<u32>, Vec<u32>)> = None;
    for (now, then) in [(&before.legacy, &baseline.legacy), (&before.one, &baseline.one)] {
        let Some(now) = now else { continue };
        let now = now.playlists.iter().find(|p| p.id == id)?;
        let then = then.as_ref()?.playlists.iter().find(|p| p.id == id)?;
        if now.name != then.name || now.parent != then.parent || now.folder || then.folder {
            return None;
        }
        if found.as_ref().is_some_and(|(tracks, _)| *tracks != now.tracks) {
            return None;
        }
        found.get_or_insert_with(|| (now.tracks.clone(), then.tracks.clone()));
    }
    found
}

/// Whether `part`'s entries are all in `whole`, in the same order.
fn is_subsequence(part: &[u32], whole: &[u32]) -> bool {
    let mut rest = whole.iter();
    part.iter().all(|id| rest.any(|other| other == id))
}

/// Points each playlist [`device_additions`] keeps as the stick has it at
/// the stick's entries. [`retain_device_only`] has already carried every
/// track they name.
fn keep_device_additions(
    tracks: &[SourceTrack],
    playlists: &mut [SourcePlaylist],
    additions: &BTreeMap<u32, Option<Vec<u32>>>,
) -> Result<()> {
    let mut positions: BTreeMap<u32, usize> = BTreeMap::new();
    for (i, track) in tracks.iter().enumerate() {
        if let Some(device) = &track.device {
            positions.entry(device.id).or_insert(i);
        }
    }
    for playlist in playlists.iter_mut() {
        let Some(Some(entries)) = additions.get(&playlist.device_id) else { continue };
        playlist.track_indices = entries
            .iter()
            .map(|id| positions.get(id).copied().ok_or_else(|| ExportError::Conflict(format!("Playlist '{}' on the USB names a track it no longer holds", playlist.name))))
            .collect::<Result<_>>()?;
    }
    Ok(())
}

/// The stick's rows [`prepare`] will tie to the selection, and so write afresh
/// from the library: the device tracks `identify_tracks` names by their
/// master ids, and the device playlists `identify_playlists` names. Worked
/// out from the snapshot alone, before any analysis file is read.
pub fn rewritten(
    record: Option<&SyncRecord>,
    before: &Snapshot,
    previous: Option<&Manifest>,
    tracks: &[SourceTrack],
    playlists: &[SourcePlaylist],
    db_id: u64,
) -> crate::snapshot::Rewritten {
    let selected: BTreeSet<u64> = tracks.iter().filter(|t| t.id != 0).map(|t| t.id).collect();
    let mut out = crate::snapshot::Rewritten::default();
    // The first device row per library track, as `identify_tracks` takes it.
    let mut taken = BTreeSet::new();
    for (device, (db, content)) in &before.identity {
        if *db == db_id && selected.contains(content) && taken.insert(*content) {
            out.tracks.insert(*device);
        }
    }
    // A selected track with no such row, that an earlier export recorded.
    if let Some(m) = previous.filter(|m| m.db_id == db_id) {
        let recorded: BTreeMap<String, u32> = m.tracks.iter().map(|t| (t.key(), t.export_id)).collect();
        for track in tracks.iter().filter(|t| t.id == 0 || !taken.contains(&t.id)) {
            if let Some(id) = recorded.get(&crate::track_key(track.id, &track.source_path.to_string_lossy())) {
                out.tracks.insert(*id);
            }
        }
    }
    let mut playlists = playlists.to_vec();
    identify_playlists(&mut playlists, previous, record, before);
    out.playlists = playlists.iter().map(|p| p.device_id).filter(|id| *id != 0).collect();
    out
}

/// Puts the playlists the previous export listed back in the order it listed
/// them, with the ones new to the stick after them in the selection's order:
/// an export that adds to a stick does not move what it already holds.
fn keep_stick_order(playlists: &mut [SourcePlaylist], previous: Option<&Manifest>) {
    let Some(previous) = previous else { return };
    let place: BTreeMap<u32, usize> = previous
        .playlists
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, old)| old.export_id != 0)
        .map(|(i, old)| (old.export_id, i))
        .collect();
    playlists.sort_by_key(|p| place.get(&p.device_id).copied().unwrap_or(usize::MAX));
}

/// Ties a track already in the selection to the device row it came from, so
/// its file/analysis are kept rather than treated as a fresh import.
fn identify_tracks(
    tracks: &mut [SourceTrack],
    before: &Snapshot,
    previous: Option<&Manifest>,
    db_id: u64,
    existing_sources: &BTreeMap<u32, SourceTrack>,
) {
    let mut identities = BTreeMap::new();
    for (id, (db, content)) in &before.identity {
        if *db == db_id && *content != 0 { identities.entry(*content).or_insert(*id); }
    }
    let recorded: BTreeMap<_, _> = previous.filter(|m| m.db_id == db_id).into_iter().flat_map(|m| &m.tracks)
        .map(|t| (t.key(), t.export_id)).collect();
    let exported: BTreeSet<_> = previous.into_iter().flat_map(|m| &m.tracks).filter(|t| t.preserved != Some(true)).map(|t| t.export_id).collect();
    for track in tracks {
        if track.device.is_some() {
            continue;
        }
        let identity = identities.get(&track.id).copied().or_else(|| recorded.get(&crate::track_key(track.id, &track.source_path.to_string_lossy())).copied());
        if let Some(id) = identity {
            if let Some(source) = existing_sources.get(&id) {
                track.fallback = Some(Box::new(source.clone()));
                let source_changed = previous.and_then(|m| m.generation.as_ref())
                    .and_then(|g| g.inputs.get(&track.source_path.to_string_lossy().into_owned()))
                    .is_some_and(|old| crate::incremental::revision(&track.source_path).is_ok_and(|now| now != *old));
                let unavailable = !track.source_path.is_file() || (source_changed && std::fs::File::open(&track.source_path).is_err());
                if unavailable && source.source_path.is_file() {
                    let master_id = track.id;
                    let master_origin = track.master_origin;
                    *track = source.clone();
                    track.id = master_id;
                    track.master_origin = master_origin;
                    track.source_unavailable = true;
                    if let Some(device) = &mut track.device {
                        device.master_db_id = db_id;
                        device.master_content_id = master_id;
                        device.preserve = true;
                        device.exported = exported.contains(&id);
                    }
                    continue;
                }
                let mut device = source.device.clone().unwrap_or_default();
                device.preserve = false;
                device.master_db_id = db_id;
                device.master_content_id = track.id;
                track.device = Some(device);
            }
        }
    }
}

/// Ties a playlist already in the selection to the device row it came from.
fn identify_playlists(
    playlists: &mut [SourcePlaylist],
    previous: Option<&Manifest>,
    record: Option<&SyncRecord>,
    before: &Snapshot,
) {
    for p in playlists {
        if p.device_id != 0 {
            continue;
        }
        p.device_id = previous
            .and_then(|m| {
                m.playlists
                    .iter()
                    .find(|old| old.library_id == p.id && p.id != 0 && p.id < DEVICE_PLAYLIST_ID_BASE)
            })
            .map(|p| p.export_id)
            .or_else(|| record.and_then(|r| r.device_ids.get(&p.id).copied()))
            .filter(|id| before.legacy.iter().chain(&before.one).any(|library| library.playlists.iter().any(|node| node.id == *id && node.folder == p.folder)))
            .unwrap_or(0);
    }
}

/// Keeps whatever the device holds that this sync's selection does not name:
/// playlists nobody chose (and their ancestor folders), and the tracks those
/// playlists or the play history still reference.
///
/// A playlist an earlier export put there (`owned`) is taken off unless
/// `keep_unlisted`, in which case it stays as the stick has it and is still
/// recorded as the library's, under the library id it was exported from.
///
/// `kept` names the tracks of selected playlists written as the stick has
/// them ([`device_additions`]), which are carried too. `dropped` names the
/// entries added on the stick that a playlist rewritten from the library
/// takes out: those tracks stay on the stick as the stick's, as rekordbox
/// leaves them, even one an earlier export put there for a playlist no
/// longer selected, which the #317 cleanup would otherwise take off.
#[allow(clippy::too_many_arguments, reason = "everything reconciliation already gathered, passed through")]
fn retain_device_only(
    root: &Path,
    current: &Library,
    tracks: &mut Vec<SourceTrack>,
    playlists: &mut Vec<SourcePlaylist>,
    before: &Snapshot,
    previous: Option<&Manifest>,
    existing_sources: &BTreeMap<u32, SourceTrack>,
    record: Option<&SyncRecord>,
    keep_unlisted: bool,
    kept: &BTreeSet<u32>,
    dropped: &BTreeSet<u32>,
) -> Result<()> {
    // Device playlist id -> the library id it was exported from.
    // A foreign sync record establishes correspondence, not permission to
    // delete unchecked playlists on the first adoption. Only our own baseline
    // establishes ownership; carried playlists remain device-only thereafter.
    let owned: BTreeMap<u32, u64> = previous
        .filter(|m| m.baseline.is_some())
        .into_iter().flat_map(|m| &m.playlists)
        .filter(|p| !p.device_only && p.export_id != 0)
        .map(|p| (p.export_id, p.library_id)).collect();
    // Kept as the library's: owned, with a library id the selection does not
    // already use for another playlist.
    let kept_owned: BTreeMap<u32, u64> = if keep_unlisted {
        owned
            .iter()
            .filter(|(_, library)| **library != 0 && !playlists.iter().any(|n| n.id == **library))
            .map(|(device, library)| (*device, *library))
            .collect()
    } else {
        BTreeMap::new()
    };
    let retained: Vec<_> = current
        .playlists
        .iter()
        .filter(|p| (!owned.contains_key(&p.id) || kept_owned.contains_key(&p.id)) && !playlists.iter().any(|n| n.device_id == p.id))
        .collect();
    // Preserve a known correspondence without granting deletion ownership.
    // This lets a later selection adopt a carried playlist instead of duplicating it.
    let identities: BTreeMap<u32, u64> = record.into_iter().flat_map(|r| &r.device_ids)
        .map(|(master, device)| (*device, *master))
        .chain(previous.into_iter().flat_map(|m| &m.playlists)
            .filter(|p| p.library_id != 0 && p.library_id < DEVICE_PLAYLIST_ID_BASE)
            .map(|p| (p.export_id, p.library_id)))
        .filter(|(_, master)| !playlists.iter().any(|p| p.id == *master)).collect();
    let retained_id = |device: u32| kept_owned.get(&device).or_else(|| identities.get(&device)).copied().unwrap_or(DEVICE_PLAYLIST_ID_BASE + u64::from(device));
    let mut needed: BTreeSet<u32> = retained
        .iter()
        .flat_map(|p| &p.tracks)
        .copied()
        .chain(before.history.iter().flat_map(|h| &h.tracks).copied())
        .chain(kept.iter().copied())
        .chain(dropped.iter().copied())
        .collect();
    // What an earlier export put there itself. A track it only carried
    // (`preserved`) is still another writer's: counting it as ours would keep
    // it for one sync and drop it, unannounced, at the next (#317). An older
    // record has no such flag; `carried_entry` infers it.
    let previously_owned: BTreeSet<u32> = previous
        .map(|m| m.tracks.iter().filter(|t| !crate::carried_entry(root, t)).map(|t| t.export_id).collect())
        .unwrap_or_default();
    // Tracks that arrived through another writer belong to the USB, not to our
    // previous selection. Retain them even when no playlist references them,
    // as rekordbox does: its export only adds and updates the tracks it is
    // given and never revisits the rest of the device library.
    needed.extend(
        current
            .tracks
            .iter()
            .filter(|t| !previously_owned.contains(&t.id))
            .map(|t| t.id),
    );
    let mut positions: BTreeMap<u32, usize> = tracks
        .iter()
        .enumerate()
        .filter_map(|(i, t)| t.device.as_ref().map(|d| (d.id, i)))
        .collect();
    for id in needed {
        if positions.contains_key(&id) {
            continue;
        }
        let mut track = existing_sources
            .get(&id)
            .ok_or_else(|| {
                ExportError::Conflict(format!(
                    "Device playlist/history references missing track {id}"
                ))
            })?
            .clone();
        // A track an earlier export put there that a device playlist or the
        // history still names: carried for now, but still ours to take off
        // once nothing names it. One the stick added to a playlist this sync
        // rewrites is the stick's from now on.
        if let Some(device) = track.device.as_mut() {
            device.exported = previously_owned.contains(&id) && !dropped.contains(&id);
        }
        positions.insert(id, tracks.len());
        tracks.push(track);
    }
    // Preserve ancestor folders of device-only playlists too, including folders
    // shared with master playlists that have just been deselected.
    let mut retained_ids: BTreeSet<_> = retained.iter().map(|p| p.id).collect();
    let mut parents: Vec<_> = retained.iter().map(|p| p.parent).collect();
    while let Some(id) = parents.pop() {
        if id == 0 || playlists.iter().any(|p| p.device_id == id) || !retained_ids.insert(id) {
            continue;
        }
        let p = current
            .playlists
            .iter()
            .find(|p| p.id == id)
            .ok_or_else(|| ExportError::Conflict("Missing device playlist ancestor".into()))?;
        parents.push(p.parent);
    }
    for p in current
        .playlists
        .iter()
        .filter(|p| retained_ids.contains(&p.id))
    {
        let parent_id = if p.parent == 0 {
            0
        } else {
            playlists
                .iter()
                .find(|n| n.device_id == p.parent)
                .map_or_else(|| retained_id(p.parent), |n| n.id)
        };
        playlists.push(SourcePlaylist {
            id: retained_id(p.id),
            history_id: 0,
            device_id: p.id,
            device_only: !kept_owned.contains_key(&p.id),
            name: p.name.clone(),
            parent_id,
            folder: p.folder,
            track_indices: p
                .tracks
                .iter()
                .map(|id| {
                    positions.get(id).copied().ok_or_else(|| {
                        ExportError::Conflict("Unresolved device playlist track".into())
                    })
                })
                .collect::<Result<_>>()?,
            entries_changed_ms: None,
        });
    }
    Ok(())
}

/// Read complete track metadata from whichever database exists. Both formats
/// share the audio and analysis files; only the explicit identity map is trusted.
fn sources(root: &Path, before: &Snapshot) -> Result<BTreeMap<u32, SourceTrack>> {
    let manifest = Manifest::load(root);
    if let Some(generation) = manifest.as_ref().and_then(|m| m.generation.as_ref())
        .filter(|g| !g.device_sources.is_empty() && crate::incremental::databases(root).is_ok_and(|signatures| signatures == g.databases)) {
        let mut sources = generation.device_sources.clone();
        for source in sources.values_mut() {
            source.source_path = crate::checked_under(root, &source.source_path.to_string_lossy())?;
            if let Some(path) = &source.analysis_source { source.analysis_source = Some(crate::checked_under(root, &path.to_string_lossy())?); }
            if let Some(path) = &source.artwork { source.artwork = Some(crate::checked_under(root, &path.to_string_lossy())?); }
        }
        return Ok(sources);
    }
    read_sources(root, before)
}

/// Normalized metadata from the independently parsed staged generation.
/// Persist relative paths so a volume rename cannot strand its cached rows.
pub(crate) fn capture_sources(root: &Path, before: &Snapshot) -> Result<BTreeMap<u32, SourceTrack>> {
    let mut sources = read_sources(root, before)?;
    for source in sources.values_mut() {
        source.source_path = source.source_path.strip_prefix(root).map_err(std::io::Error::other)?.to_owned();
        if let Some(path) = &source.analysis_source { source.analysis_source = Some(path.strip_prefix(root).map_err(std::io::Error::other)?.to_owned()); }
        if let Some(path) = &source.artwork { source.artwork = Some(path.strip_prefix(root).map_err(std::io::Error::other)?.to_owned()); }
    }
    Ok(sources)
}

fn read_sources(root: &Path, before: &Snapshot) -> Result<BTreeMap<u32, SourceTrack>> {
    let mut out = BTreeMap::new();
    let manifest = Manifest::load(root);
    let dir = crate::export_root(root).join("rekordbox");
    if before.one.is_some() {
        sources_from_one(root, &dir, &mut out)?;
    }
    if before.legacy.is_some() {
        sources_from_legacy(root, &dir, before, &mut out)?;
    }
    fill_source_details(root, before, manifest.as_ref(), &mut out)?;
    Ok(out)
}

/// A track's `analysedBits` as the unsigned flags byte this crate writes.
///
/// `export.pdb` keeps the same flags in one byte at row offset `0x56` [OBS:
/// docs/reference/usb-export-db.md, a rekordbox 7 stick]. Users' sticks hold
/// negative values here [OBS: #545, #583 "Integer -23 out of range at index
/// 23", index 23 being this column], taken to be that byte stored signed,
/// -23 for `0xE9` [ASSUME]. Reading it as `u32` stopped the whole sync
/// before it changed anything, so keep the byte instead.
fn analysed_bits(value: i64) -> u32 {
    u32::try_from(value).unwrap_or_else(|_| u32::from(value.to_le_bytes()[0]))
}

/// `DeviceSQL` stores the year as `u16`; zero already means no known year.
/// `OneLibrary`'s SQLite column can contain an invalid negative value (#630).
/// Treat values outside the shared range as unknown rather than wrapping or
/// making up a year. `DeviceSQL` can still supply a valid year for that track.
fn release_year(value: i64) -> u16 {
    u16::try_from(value).unwrap_or(0)
}

/// `OneLibrary`'s share of [`sources`]: every track it has metadata for.
fn sources_from_one(root: &Path, dir: &Path, out: &mut BTreeMap<u32, SourceTrack>) -> Result<()> {
    let copy = crate::snapshot::open_catalog_copy(&dir.join("exportLibrary.db"))?;
    let db = copy.database();
    let mut q = db.connection().prepare("SELECT c.content_id, COALESCE(c.title,''), COALESCE(a.name,''), COALESCE(al.name,''), COALESCE(g.name,''), COALESCE(l.name,''), COALESCE(k.name,''), COALESCE(c.djComment,''), COALESCE(c.dateAdded,''), COALESCE(c.releaseDate,''), COALESCE(c.bpmx100,0), COALESCE(c.length,0), COALESCE(c.rating,0), COALESCE(c.color_id,0), COALESCE(c.releaseYear,0), COALESCE(c.bitrate,0), COALESCE(c.samplingRate,0), COALESCE(c.fileSize,0), COALESCE(i.path,''), COALESCE(c.trackNo,0), COALESCE(c.discNo,0), COALESCE(c.bitDepth,0), COALESCE(c.djPlayCount,0), COALESCE(c.analysedBits,0), COALESCE(c.isHotCueAutoLoadOn,0), COALESCE(c.dateCreated,''), COALESCE(c.isrc,''), COALESCE(c.contentLink,0), COALESCE(c.fileType,0) FROM content c LEFT JOIN artist a ON a.artist_id=c.artist_id_artist LEFT JOIN album al ON al.album_id=c.album_id LEFT JOIN genre g ON g.genre_id=c.genre_id LEFT JOIN label l ON l.label_id=c.label_id LEFT JOIN key k ON k.key_id=c.key_id LEFT JOIN image i ON i.image_id=c.image_id").map_err(sql)?;
    let rows = q
        .query_map([], |r| {
            Ok((
                r.get::<_, u32>(0)?,
                SourceTrack {
                    metadata: rbl_core::ExportMetadata {
                        audio_file_type: r.get_ref(28)?.as_i64().ok().filter(|kind| *kind == 6).map(|_| 6),
                        track_number: crate::snapshot::unsigned_or_zero(r.get(19)?), disc_number: crate::snapshot::unsigned_or_zero(r.get(20)?), bit_depth: crate::snapshot::unsigned_or_zero(r.get(21)?),
                        play_count: crate::snapshot::unsigned_or_zero(r.get(22)?), analysed: analysed_bits(r.get(23)?), hot_cue_auto_load: r.get(24)?,
                        date_created: r.get(25)?, isrc: r.get(26)?,
                        content_link: u32::try_from(r.get::<_, i64>(27)? & 0xffff_ffff).unwrap_or(0),
                    },
                    title: r.get(1)?,
                    artist: r.get(2)?,
                    album: r.get(3)?,
                    genre: r.get(4)?,
                    label: r.get(5)?,
                    key: r.get(6)?,
                    comment: r.get(7)?,
                    date_added: r.get(8)?,
                    release_date: r.get(9)?,
                    // A carried/fallback row is written back to both databases.
                    // Reject an invalid BPM before it can erase a healthy value.
                    bpm_x100: r.get(10)?,
                    duration_sec: crate::snapshot::unsigned_or_zero(r.get(11)?),
                    rating: crate::snapshot::onelibrary_stars(r.get(12)?),
                    color_id: crate::snapshot::unsigned_or_zero(r.get(13)?),
                    year: release_year(r.get(14)?),
                    bitrate: crate::snapshot::unsigned_or_zero(r.get(15)?),
                    sample_rate: crate::snapshot::unsigned_or_zero(r.get(16)?),
                    file_size: u64::try_from(r.get::<_, i64>(17)?).unwrap_or(0),
                    artwork: None,
                    ..SourceTrack::default()
                },
                r.get::<_, String>(18)?,
            ))
        })
        .map_err(sql)?;
    for row in rows {
        let (id, mut track, artwork) = row.map_err(sql)?;
        if !artwork.is_empty() {
            track.artwork = Some(crate::checked_under(root, &artwork)?);
        }
        out.insert(id, track);
    }
    Ok(())
}

/// The legacy database's share of [`sources`]: tracks `OneLibrary` did not
/// provide, plus a valid year when `OneLibrary` has no usable year.
fn sources_from_legacy(root: &Path, dir: &Path, before: &Snapshot, out: &mut BTreeMap<u32, SourceTrack>) -> Result<()> {
    use rbl_pdb::PageType;
    let paired: BTreeMap<_, _> = before.one.iter().flat_map(|library| &library.tracks).map(|track| (track.id, track.path.as_str())).collect();
    let bytes = std::fs::read(dir.join("export.pdb"))?;
    let pdb = rbl_pdb::Pdb::parse(&bytes).map_err(|e| ExportError::Conflict(format!("Cannot read the device library: {e}")))?;
    let names = |kind| -> BTreeMap<u32, String> {
        pdb.table(kind)
            .map(|t| {
                pdb.named_rows(t)
                    .into_iter()
                    .map(|n| (n.id, n.name))
                    .collect()
            })
            .unwrap_or_default()
    };
    let artists = names(PageType::Artists);
    let albums = names(PageType::Albums);
    let genres = names(PageType::Genres);
    let labels = names(PageType::Labels);
    let keys = names(PageType::Keys);
    let art = names(PageType::Artwork);
    for t in pdb
        .table(PageType::Tracks)
        .map(|t| pdb.track_rows(t))
        .unwrap_or_default()
    {
        let legacy_year = t.year;
        let id = before.legacy_track_id(t.id);
        out.entry(id).and_modify(|one| {
            // Type 4 is the old generic M4A fallback. Borrow the more specific
            // ALAC fact only from this exact paired row/audio/origin identity.
            let origin = (u64::from(t.master_db_id), u64::from(t.master_content_id));
            if one.metadata.audio_file_type.is_none() && t.audio_file_type == 6
                && paired.get(&id).is_some_and(|path| *path == t.file_path)
                && origin.0 != 0 && origin.1 != 0 && before.identity.get(&id) == Some(&origin) {
                one.metadata.audio_file_type = Some(6);
            }
            if one.year == 0 && legacy_year != 0 {
                one.year = legacy_year;
            }
        }).or_insert(SourceTrack {
            metadata: rbl_core::ExportMetadata { audio_file_type: (t.audio_file_type == 6).then_some(6), track_number: t.track_number, play_count: u32::from(t.play_count), bit_depth: t.sample_depth, disc_number: t.disc_number, hot_cue_auto_load: t.hot_cue_auto_load, date_created: t.date_created, content_link: t.content_link, ..Default::default() },
            title: t.title,
            artist: artists.get(&t.artist_id).cloned().unwrap_or_default(),
            album: albums.get(&t.album_id).cloned().unwrap_or_default(),
            genre: genres.get(&t.genre_id).cloned().unwrap_or_default(),
            label: labels.get(&t.label_id).cloned().unwrap_or_default(),
            key: keys.get(&t.key_id).cloned().unwrap_or_default(),
            comment: t.comment,
            date_added: t.date_added,
            release_date: t.release_date,
            bpm_x100: t.tempo_x100,
            duration_sec: t.duration_sec,
            rating: t.rating,
            color_id: t.color_id,
            year: t.year,
            bitrate: t.bitrate,
            sample_rate: t.sample_rate,
            file_size: u64::from(t.file_size),
            artwork: art
                .get(&t.artwork_id)
                .map(|p| crate::checked_under(root, p))
                .transpose()?,
            ..SourceTrack::default()
        });
    }
    Ok(())
}

/// Fills in what neither database's row alone carries: the checked source
/// path, My Tags, the analysis file bytes, and the device identity — for
/// every track the merged library actually has.
fn fill_source_details(
    root: &Path,
    before: &Snapshot,
    manifest: Option<&Manifest>,
    out: &mut BTreeMap<u32, SourceTrack>,
) -> Result<()> {
    // Tracks only. Its playlist ids use no recorded floor, unlike
    // `prepare`'s `merged_library_above`: do not rely on them here.
    let current = before.merged_library();
    let recorded: BTreeMap<_, _> = manifest.into_iter().flat_map(|m| m.tracks.iter().map(|t| (t.export_id, (m.db_id, t.library_id, t.preserved != Some(true))))).collect();
    for t in current.as_ref().into_iter().flat_map(|l| &l.tracks) {
        let track = out
            .get_mut(&t.id)
            .ok_or_else(|| ExportError::Conflict("Missing USB track metadata".into()))?;
        track.source_path = crate::checked_under(root, &t.path)?;
        track.my_tags = before
            .tag_memberships
            .get(&t.id)
            .cloned()
            .unwrap_or_default();
        let analysis_dir = Path::new(&t.analysis)
            .parent()
            .map_or(String::new(), |p| p.to_string_lossy().into_owned());
        if !t.analysis.is_empty() {
            let base = crate::checked_under(root, &t.analysis)?;
            track.analysis_source = Some(base);
        }
        let (master_db_id, master_content_id) = before
            .identity
            .get(&t.id)
            .copied()
            .or_else(|| {
                recorded.get(&t.id).map(|(db, content, _)| (*db, *content))
            })
            .unwrap_or_default();
        track.device = Some(DeviceTrack {
            id: t.id,
            master_db_id,
            master_content_id,
            audio: t.path.clone(),
            analysis_dir,
            preserve: true,
            exported: recorded.get(&t.id).is_some_and(|(_, _, exported)| *exported),
        });
    }
    Ok(())
}

/// Convert a missing sibling database without changing the device selection.
pub fn all(
    root: &Path,
    before: &Snapshot,
    manifest: Option<&Manifest>,
) -> Result<(Vec<SourceTrack>, Vec<SourcePlaylist>)> {
    // Keep each device row's id; the caller publishes the same playlist tree.
    let current = before.merged_library();
    let mut sources = sources(root, before)?;
    // Cached device sources do not encode this export's ownership record.
    // Carry their recorded origin through a repeat add, rather than turning a
    // newly exported in-place track into a device-owned track.
    if let Some(manifest) = manifest {
        for entry in &manifest.tracks {
            if let Some(device) = sources.get_mut(&entry.export_id).and_then(|source| source.device.as_mut()) {
                device.exported = !crate::carried_entry(root, entry);
            }
        }
    }
    let positions: BTreeMap<u32, usize> =
        sources.keys().enumerate().map(|(i, id)| (*id, i)).collect();
    let tracks = sources.into_values().collect();
    let ids: BTreeMap<u32, u64> = current
        .as_ref()
        .into_iter()
        .flat_map(|l| &l.playlists)
        .map(|p| {
            let id = manifest
                .and_then(|m| m.playlists.iter().find(|n| n.export_id == p.id))
                .map_or(DEVICE_PLAYLIST_ID_BASE + u64::from(p.id), |p| p.library_id);
            (p.id, id)
        })
        .collect();
    let playlists = current
        .as_ref()
        .into_iter()
        .flat_map(|l| &l.playlists)
        .map(|p| {
            Ok(SourcePlaylist {
                id: ids[&p.id],
                history_id: 0,
                device_id: p.id,
                device_only: manifest
                    .and_then(|m| m.playlists.iter().find(|n| n.export_id == p.id))
                    .is_none_or(|p| p.device_only),
                parent_id: ids.get(&p.parent).copied().unwrap_or(0),
                folder: p.folder,
                name: p.name.clone(),
                track_indices: p
                    .tracks
                    .iter()
                    .map(|id| {
                        positions.get(id).copied().ok_or_else(|| {
                            ExportError::Conflict("Missing track in existing playlist".into())
                        })
                    })
                    .collect::<Result<_>>()?,
                entries_changed_ms: None,
            })
        })
        .collect::<Result<_>>()?;
    Ok((tracks, playlists))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "disposable read-error fixtures fail immediately on setup errors")]
mod read_error_tests {
    use super::*;

    #[test]
    fn capturing_sources_from_an_unreadable_catalog_is_a_read_failure_and_writes_nothing() {
        let source = tempfile::tempdir().unwrap();
        let audio = source.path().join("a.mp3");
        std::fs::write(&audio, [3; 128]).unwrap();
        let tracks = vec![SourceTrack { id: 1, source_path: audio, title: "T".into(), ..Default::default() }];
        let root = tempfile::tempdir().unwrap();
        crate::export(root.path(), &tracks, &[]).unwrap();
        let database = root.path().join("PIONEER/rekordbox/exportLibrary.db");
        rbl_onelibrary::playlists::open_read_write(&database).unwrap().execute_batch("UPDATE content SET title=x'ff00fe'").unwrap();
        let before = std::fs::read(&database).unwrap();
        let error = capture_sources(root.path(), &Snapshot { one: Some(Library::default()), ..Snapshot::default() }).err().unwrap();
        assert!(matches!(error, ExportError::OneLibraryRead(_)), "{error:?}");
        assert!(!error.to_string().contains("write"), "{error}");
        assert_eq!(std::fs::read(&database).unwrap(), before);
    }
}
