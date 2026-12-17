//! Read-only three-way comparison of playlist trees and ordered occurrences.
//! The comparison reports possible conflicts without choosing a vendor outcome.
use super::tracks::{recording_paths, Catalogs, ChangeCounts};
use crate::snapshot::{Library, Playlist, Track};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistChanges {
    pub device_library_only: ChangeCounts,
    pub one_library_only: ChangeCounts,
    pub matching: ChangeCounts,
    pub compatible_edits: usize,
    pub divergent: usize,
    pub delete_versus_edit: usize,
    pub ambiguous: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<PlaylistConflict>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistConflict {
    pub id: u32,
    pub reason: PlaylistConflictReason,
    pub baseline: ComparedPlaylist,
    pub device_library: Option<ComparedPlaylist>,
    pub one_library: Option<ComparedPlaylist>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PlaylistConflictReason {
    DifferentEdits,
    DeleteVersusEdit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComparedPlaylist {
    pub name: String,
    pub parent: Vec<String>,
    pub folder: bool,
    pub position: u32,
    pub tracks: Vec<ComparedTrack>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComparedTrack {
    pub title: String,
    pub path: String,
}

struct Row<'a> {
    playlist: &'a Playlist,
    parent_path: Vec<&'a str>,
    tracks: Vec<&'a str>,
    displayed_tracks: Vec<&'a Track>,
    /// Folders use the known recordings in the subtree as an extra identity
    /// anchor. Leaves use their own recordings, in order.
    anchor: Vec<&'a str>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Signature<'a> {
    folder: bool,
    parent: &'a [&'a str],
    name: &'a str,
    tracks: &'a [&'a str],
}

impl Row<'_> {
    fn signature(&self) -> Signature<'_> {
        Signature {
            folder: self.playlist.folder,
            parent: &self.parent_path,
            name: &self.playlist.name,
            tracks: &self.tracks,
        }
    }

    fn describe(&self) -> ComparedPlaylist {
        ComparedPlaylist {
            name: self.playlist.name.clone(),
            parent: self.parent_path.iter().map(|name| (*name).into()).collect(),
            folder: self.playlist.folder,
            position: self.playlist.sequence,
            tracks: self
                .displayed_tracks
                .iter()
                .map(|track| ComparedTrack {
                    title: track.title.clone(),
                    path: track.path.clone(),
                })
                .collect(),
        }
    }
}

struct Tree<'a> {
    rows: BTreeMap<u32, Row<'a>>,
    invalid: BTreeSet<u32>,
}

impl<'a> Tree<'a> {
    fn read(library: &'a Library, recordings: &'a BTreeMap<u32, String>) -> Self {
        let mut by_id = BTreeMap::new();
        let mut invalid = BTreeSet::new();
        let mut folder_counts = BTreeMap::<_, usize>::new();
        for playlist in &library.playlists {
            if playlist.id == 0 || (playlist.folder && !playlist.tracks.is_empty()) {
                invalid.insert(playlist.id);
            }
            if by_id.insert(playlist.id, playlist).is_some() {
                invalid.insert(playlist.id);
            }
            if playlist.folder {
                *folder_counts
                    .entry((playlist.parent, crate::path_key(&playlist.name)))
                    .or_default() += 1;
            }
        }
        for playlist in by_id.values().filter(|playlist| playlist.folder) {
            if folder_counts.get(&(playlist.parent, crate::path_key(&playlist.name))) != Some(&1) {
                invalid.insert(playlist.id);
            }
        }

        let mut rows = BTreeMap::new();
        let mut subtree = BTreeMap::<u32, BTreeSet<&str>>::new();
        let track_rows: BTreeMap<_, _> = library
            .tracks
            .iter()
            .map(|track| (track.id, track))
            .collect();
        for playlist in &library.playlists {
            if invalid.contains(&playlist.id) {
                continue;
            }
            let mut ancestors = Vec::new();
            let mut seen = BTreeSet::from([playlist.id]);
            let mut parent = playlist.parent;
            while parent != 0 && seen.insert(parent) && !invalid.contains(&parent) {
                let Some(folder) = by_id.get(&parent).filter(|folder| folder.folder) else {
                    break;
                };
                ancestors.push(*folder);
                parent = folder.parent;
            }
            let tracks = playlist
                .tracks
                .iter()
                .map(|id| recordings.get(id).map(String::as_str))
                .collect::<Option<Vec<_>>>();
            let Some(tracks) = tracks.filter(|_| parent == 0) else {
                invalid.insert(playlist.id);
                continue;
            };
            for ancestor in &ancestors {
                subtree
                    .entry(ancestor.id)
                    .or_default()
                    .extend(tracks.iter().copied());
            }
            rows.insert(
                playlist.id,
                Row {
                    playlist,
                    parent_path: ancestors
                        .iter()
                        .rev()
                        .map(|node| node.name.as_str())
                        .collect(),
                    anchor: tracks.clone(),
                    tracks,
                    displayed_tracks: playlist
                        .tracks
                        .iter()
                        .filter_map(|id| track_rows.get(id).copied())
                        .collect(),
                },
            );
        }
        for (id, evidence) in subtree {
            if let Some(folder) = rows.get_mut(&id) {
                folder.anchor = evidence.into_iter().collect();
            }
        }
        Self { rows, invalid }
    }
}

fn unique_candidates<'a, K: Ord>(
    rows: impl IntoIterator<Item = &'a Row<'a>>,
    key: impl Fn(&'a Row<'a>) -> K,
) -> BTreeMap<K, Option<u32>> {
    let mut candidates = BTreeMap::new();
    for row in rows {
        candidates
            .entry(key(row))
            .and_modify(|entry| *entry = None)
            .or_insert(Some(row.playlist.id));
    }
    candidates
}

fn anchor_counts<'a>(tree: &'a Tree<'a>) -> BTreeMap<(bool, &'a [&'a str]), usize> {
    let mut counts = BTreeMap::new();
    for row in tree.rows.values().filter(|row| !row.anchor.is_empty()) {
        *counts
            .entry((row.playlist.folder, row.anchor.as_slice()))
            .or_default() += 1;
    }
    counts
}

type SiblingKey<'a> = (u32, &'a str, bool, &'a [&'a str]);

fn siblings<'a>(tree: &'a Tree<'a>) -> BTreeMap<SiblingKey<'a>, Option<u32>> {
    let mut siblings = BTreeMap::new();
    for (&id, row) in &tree.rows {
        siblings
            .entry((
                row.playlist.parent,
                row.playlist.name.as_str(),
                row.playlist.folder,
                row.tracks.as_slice(),
            ))
            .and_modify(|entry| *entry = None)
            .or_insert(Some(id));
    }
    siblings
}

/// Favor an exact and unique logical playlist even if the two catalogs have
/// assigned it different IDs. A changed same-ID row needs more evidence.
fn pair(base: &Tree<'_>, side: &Tree<'_>) -> BTreeMap<u32, u32> {
    let baseline = unique_candidates(base.rows.values(), |row| row.signature());
    let candidates = unique_candidates(side.rows.values(), |row| row.signature());
    let base_anchors = anchor_counts(base);
    let side_anchors = anchor_counts(side);
    let mut paired = BTreeMap::new();
    let mut used = BTreeSet::new();
    for (&id, row) in &base.rows {
        let key = row.signature();
        let exact_id = side
            .rows
            .get(&id)
            .filter(|other| other.signature() == key)
            .map(|_| id);
        let exact = exact_id.or_else(|| {
            if !row.anchor.is_empty() || !row.parent_path.is_empty() {
                baseline.get(&key).copied().flatten()?;
                candidates.get(&key).copied().flatten()
            } else {
                None
            }
        });
        if let Some(other) = exact.filter(|other| used.insert(*other)) {
            paired.insert(id, other);
        }
    }
    for (&id, row) in &base.rows {
        if paired.contains_key(&id) || used.contains(&id) {
            continue;
        }
        let Some(other) = side
            .rows
            .get(&id)
            .filter(|candidate| candidate.playlist.folder == row.playlist.folder)
        else {
            continue;
        };
        let same_place =
            row.playlist.name == other.playlist.name && row.parent_path == other.parent_path;
        let anchor = (row.playlist.folder, row.anchor.as_slice());
        let stable_anchor = !row.anchor.is_empty()
            && row.anchor == other.anchor
            && base_anchors.get(&anchor) == Some(&1)
            && side_anchors.get(&anchor) == Some(&1);
        if same_place || stable_anchor {
            paired.insert(id, id);
            used.insert(id);
        }
    }
    // A folder can be independently numbered or renamed. Its children can
    // still have an exact scoped match once the parent has been paired.
    let base_siblings = siblings(base);
    let side_siblings = siblings(side);
    loop {
        let before = paired.len();
        for (&id, row) in &base.rows {
            if paired.contains_key(&id) || row.playlist.parent == 0 {
                continue;
            }
            let Some(&parent) = paired.get(&row.playlist.parent) else {
                continue;
            };
            let key = (
                row.playlist.parent,
                row.playlist.name.as_str(),
                row.playlist.folder,
                row.tracks.as_slice(),
            );
            if base_siblings.get(&key) != Some(&Some(id)) {
                continue;
            }
            if let Some(other) = side_siblings
                .get(&(parent, key.1, key.2, key.3))
                .copied()
                .flatten()
            {
                if used.insert(other) {
                    paired.insert(id, other);
                }
            }
        }
        if before == paired.len() {
            break;
        }
    }
    paired
}

/// Compare complete trees after the caller has verified the track aliases.
/// Only complete, ordered matches can establish equivalence during inspection.
pub(super) fn same_tree(
    source: &Library,
    target: &Library,
    track_ids: Option<&BTreeMap<u32, u32>>,
) -> bool {
    if source.playlists.len() != target.playlists.len() {
        return false;
    }
    let [source_recordings, target_recordings] = comparable_recordings(source, target, track_ids);
    let source = Tree::read(source, &source_recordings);
    let target = Tree::read(target, &target_recordings);
    if !source.invalid.is_empty() || !target.invalid.is_empty() {
        return false;
    }
    let pairs = pair(&source, &target);
    pairs.len() == source.rows.len() && source.rows.iter().all(|(id, left)| {
        let Some(right) = pairs.get(id).and_then(|id| target.rows.get(id)) else { return false };
        let parent = if left.playlist.parent == 0 { Some(0) }
            else { pairs.get(&left.playlist.parent).copied() };
        left.signature() == right.signature()
            && parent == Some(right.playlist.parent)
            && left.playlist.sequence == right.playlist.sequence
    })
}

pub(super) fn paired_playlist_ids(
    source: &Library,
    target: &Library,
    track_ids: Option<&BTreeMap<u32, u32>>,
) -> BTreeMap<u32, u32> {
    let [source_recordings, target_recordings] = comparable_recordings(source, target, track_ids);
    pair(&Tree::read(source, &source_recordings), &Tree::read(target, &target_recordings))
}

fn comparable_recordings(
    source: &Library,
    target: &Library,
    track_ids: Option<&BTreeMap<u32, u32>>,
) -> [BTreeMap<u32, String>; 2] {
    let source_recordings = source.tracks.iter().filter_map(|track| {
        let id = track_ids.map_or(Some(track.id), |ids| ids.get(&track.id).copied())?;
        Some((track.id, id.to_string()))
    }).collect();
    let target_recordings = target.tracks.iter().map(|track| (track.id, track.id.to_string())).collect();
    [source_recordings, target_recordings]
}

type ScopedMemberships<'a> = BTreeMap<(u32, Vec<&'a str>), Vec<u32>>;
type ScopedNames<'a> = BTreeMap<(u32, &'a str), Vec<u32>>;

fn scoped_memberships<'a>(tree: &'a Tree<'a>) -> ScopedMemberships<'a> {
    let mut memberships = ScopedMemberships::new();
    for row in tree.rows.values().filter(|row| !row.playlist.folder && !row.tracks.is_empty()) {
        // Sorting keeps every occurrence while allowing the order itself to be reviewed.
        let mut tracks = row.tracks.clone();
        tracks.sort_unstable();
        memberships.entry((row.playlist.parent, tracks)).or_default().push(row.playlist.id);
    }
    memberships
}

fn scoped_names<'a>(tree: &'a Tree<'a>) -> ScopedNames<'a> {
    let mut names = ScopedNames::new();
    for row in tree.rows.values().filter(|row| !row.playlist.folder) {
        names.entry((row.playlist.parent, row.playlist.name.as_str())).or_default().push(row.playlist.id);
    }
    names
}

fn paired_parent(pairs: &BTreeMap<u32, u32>, parent: u32) -> Option<u32> {
    if parent == 0 { Some(0) } else { pairs.get(&parent).copied() }
}

struct ReviewPairing {
    pairs: BTreeMap<u32, u32>,
    ambiguous_base: BTreeSet<u32>,
    ambiguous_additions: BTreeSet<u32>,
}

/// Use recording membership within a paired folder to review changes across
/// catalog IDs. These matches are scoped to change review.
fn pair_for_review(base: &Tree<'_>, side: &Tree<'_>) -> ReviewPairing {
    let mut pairs = pair(base, side);
    let mut used: BTreeSet<u32> = pairs.values().copied().collect();
    let mut ambiguous_base = BTreeSet::new();
    let mut ambiguous_additions = BTreeSet::new();
    let base_names = scoped_names(base);
    let side_names = scoped_names(side);
    let side_memberships = scoped_memberships(side);
    for ((base_parent, recordings), base_ids) in scoped_memberships(base) {
        let Some(side_parent) = paired_parent(&pairs, base_parent) else { continue };
        let Some(side_ids) = side_memberships.get(&(side_parent, recordings)) else { continue };
        if let ([id], [other]) = (base_ids.as_slice(), side_ids.as_slice()) {
            if pairs.contains_key(id) || used.contains(other) {
                continue;
            }
            let (Some(old), Some(new)) = (base.rows.get(id), side.rows.get(other)) else { continue };
            let (old_name, new_name) = (old.playlist.name.as_str(), new.playlist.name.as_str());
            if old_name != new_name && (base_names.contains_key(&(base_parent, new_name))
                || side_names.contains_key(&(side_parent, old_name)))
            {
                ambiguous_base.insert(*id);
                ambiguous_additions.insert(*other);
            } else {
                pairs.insert(*id, *other);
                used.insert(*other);
            }
        } else {
            let base_pending = || base_ids.iter().copied().filter(|id| !pairs.contains_key(id));
            let side_pending = || side_ids.iter().copied().filter(|id| !used.contains(id));
            if base_pending().next().is_some() && side_pending().next().is_some() {
                ambiguous_base.extend(base_pending());
                ambiguous_additions.extend(side_pending());
            }
        }
    }
    let mut pairing = ReviewPairing { pairs, ambiguous_base, ambiguous_additions };
    pair_scoped_membership_edits(base, side, &base_names, &side_names, &mut pairing, &mut used);
    pairing
}

fn pair_scoped_membership_edits(
    base: &Tree<'_>, side: &Tree<'_>, base_names: &ScopedNames<'_>, side_names: &ScopedNames<'_>,
    pairing: &mut ReviewPairing, used: &mut BTreeSet<u32>,
) {
    for (&(parent, name), base_ids) in base_names {
        let Some(side_parent) = paired_parent(&pairing.pairs, parent) else { continue };
        let Some(side_ids) = side_names.get(&(side_parent, name)) else { continue };
        let candidates = match (base_ids.as_slice(), side_ids.as_slice()) {
            ([id], [other]) => Some((*id, *other)),
            _ => None,
        };
        if let Some((id, other)) = candidates.filter(|(id, other)| {
            !pairing.pairs.contains_key(id) && !used.contains(other)
                && !pairing.ambiguous_base.contains(id) && !pairing.ambiguous_additions.contains(other)
                && base.rows.get(id).zip(side.rows.get(other)).is_some_and(|(old, new)| {
                    preserves_ordered_occurrences(&old.tracks, &new.tracks)
                })
        }) {
            pairing.pairs.insert(id, other);
            used.insert(other);
            continue;
        }
        let base_pending = || base_ids.iter().copied().filter(|id| !pairing.pairs.contains_key(id));
        let side_pending = || side_ids.iter().copied().filter(|id| !used.contains(id));
        if base_pending().next().is_some() && side_pending().next().is_some() {
            pairing.ambiguous_base.extend(base_pending());
            pairing.ambiguous_additions.extend(side_pending());
        }
    }
}

/// A pure insertion or removal leaves all surviving occurrences in order.
fn preserves_ordered_occurrences(left: &[&str], right: &[&str]) -> bool {
    let (shorter, longer) = if left.len() < right.len() { (left, right) } else { (right, left) };
    let mut remaining = longer.iter();
    !shorter.is_empty() && shorter.len() < longer.len()
        && shorter.iter().all(|track| remaining.any(|candidate| candidate == track))
}

struct Compared<'a> {
    tree: &'a Tree<'a>,
    pairs: BTreeMap<u32, u32>,
    reverse: BTreeMap<u32, u32>,
    reordered: BTreeSet<u32>,
    unpaired_signatures: BTreeSet<(bool, &'a [&'a str], &'a str)>,
    ambiguous_base: BTreeSet<u32>,
    ambiguous_additions: BTreeSet<u32>,
}

impl<'a> Compared<'a> {
    fn new(base: &Tree<'_>, tree: &'a Tree<'a>) -> Self {
        let ReviewPairing { pairs, ambiguous_base, ambiguous_additions } = pair_for_review(base, tree);
        let reverse: BTreeMap<_, _> = pairs.iter().map(|(&left, &right)| (right, left)).collect();
        let mut siblings = BTreeMap::<_, Vec<_>>::new();
        for (&base_id, &id) in &pairs {
            let (Some(a), Some(b)) = (base.rows.get(&base_id), tree.rows.get(&id)) else {
                continue;
            };
            let old_parent = a.playlist.parent;
            let current_parent = b.playlist.parent;
            if (current_parent == 0 && old_parent == 0)
                || reverse.get(&current_parent) == Some(&old_parent)
            {
                siblings.entry(old_parent).or_default().push((
                    base_id,
                    a.playlist.sequence,
                    b.playlist.sequence,
                ));
            }
        }
        let reordered = order_differences(siblings);
        let unpaired_signatures = tree
            .rows
            .values()
            .filter(|row| !reverse.contains_key(&row.playlist.id))
            .map(|row| {
                (
                    row.playlist.folder,
                    row.parent_path.as_slice(),
                    row.playlist.name.as_str(),
                )
            })
            .collect();
        Self {
            tree,
            pairs,
            reverse,
            reordered,
            unpaired_signatures,
            ambiguous_base,
            ambiguous_additions,
        }
    }

    fn row(&self, base: u32) -> Option<&Row<'a>> {
        self.pairs.get(&base).and_then(|id| self.tree.rows.get(id))
    }

    fn parent<'b>(&self, row: &'b Row<'b>) -> Parent<'b> {
        match row.playlist.parent {
            0 => Parent::Baseline(0),
            id => self
                .reverse
                .get(&id)
                .map_or(Parent::Path(&row.parent_path), |&id| Parent::Baseline(id)),
        }
    }

    fn ambiguous(&self, row: &Row<'_>) -> bool {
        let id = row.playlist.id;
        self.ambiguous_base.contains(&id)
            || self.tree.invalid.contains(&id)
            || (!self.reverse.contains_key(&id) && self.tree.rows.contains_key(&id))
            || self.unpaired_signatures.contains(&(
                row.playlist.folder,
                &row.parent_path,
                &row.playlist.name,
            ))
    }
}

fn conflict(
    baseline: &Row<'_>,
    legacy: Option<&Row<'_>>,
    one: Option<&Row<'_>>,
    reason: PlaylistConflictReason,
) -> PlaylistConflict {
    PlaylistConflict {
        id: baseline.playlist.id,
        reason,
        baseline: baseline.describe(),
        device_library: legacy.map(Row::describe),
        one_library: one.map(Row::describe),
    }
}

fn order_differences(siblings: BTreeMap<u32, Vec<(u32, u32, u32)>>) -> BTreeSet<u32> {
    let mut reordered = BTreeSet::new();
    for mut rows in siblings.into_values() {
        rows.sort_unstable_by_key(|&(id, before, _)| (before, id));
        let before: BTreeMap<_, _> = rows
            .iter()
            .enumerate()
            .map(|(rank, &(id, _, _))| (id, rank))
            .collect();
        rows.sort_unstable_by_key(|&(id, _, after)| (after, id));
        // An item has moved relative to a sibling if an earlier item
        // originally followed it, or a later item originally preceded it.
        let ranks: Vec<_> = rows
            .into_iter()
            .map(|(id, _, _)| (id, before[&id]))
            .collect();
        let mut latest = 0;
        for &(id, rank) in &ranks {
            if rank < latest {
                reordered.insert(id);
            }
            latest = latest.max(rank);
        }
        let mut earliest = usize::MAX;
        for &(id, rank) in ranks.iter().rev() {
            if rank > earliest {
                reordered.insert(id);
            }
            earliest = earliest.min(rank);
        }
    }
    reordered
}

fn common_order_differences(
    base: &Tree<'_>,
    left: &Compared<'_>,
    right: &Compared<'_>,
) -> BTreeSet<u32> {
    let mut siblings = BTreeMap::<_, Vec<_>>::new();
    for &id in base.rows.keys() {
        if let (Some(a), Some(b)) = (left.row(id), right.row(id)) {
            if left.parent(a) == right.parent(b) {
                siblings.entry(a.playlist.parent).or_default().push((
                    id,
                    a.playlist.sequence,
                    b.playlist.sequence,
                ));
            }
        }
    }
    order_differences(siblings)
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Parent<'a> {
    Baseline(u32),
    Path(&'a [&'a str]),
}

fn field_changes(base: &Row<'_>, other: &Row<'_>, side: &Compared<'_>) -> [bool; 4] {
    [
        base.playlist.name != other.playlist.name,
        Parent::Baseline(base.playlist.parent) != side.parent(other),
        base.tracks != other.tracks,
        side.reordered.contains(&base.playlist.id),
    ]
}

fn count(counts: &mut ChangeCounts, row: Option<&Row<'_>>) {
    if row.is_some() {
        counts.edits += 1;
    } else {
        counts.deletions += 1;
    }
}

pub(super) fn compare(root: &Path, catalogs: Catalogs<'_>) -> PlaylistChanges {
    let paths = recording_paths(root, catalogs);
    let base = Tree::read(catalogs[0].0, &paths[0]);
    let legacy = Tree::read(catalogs[1].0, &paths[1]);
    let one = Tree::read(catalogs[2].0, &paths[2]);
    let left = Compared::new(&base, &legacy);
    let right = Compared::new(&base, &one);
    let order_differences = common_order_differences(&base, &left, &right);
    let mut result = PlaylistChanges {
        ambiguous: base.invalid.len() + legacy.invalid.len() + one.invalid.len(),
        ..PlaylistChanges::default()
    };
    for (&id, original) in &base.rows {
        let a = left.row(id);
        let b = right.row(id);
        if (a.is_none() && left.ambiguous(original)) || (b.is_none() && right.ambiguous(original)) {
            if !legacy.invalid.contains(&id) && !one.invalid.contains(&id) {
                result.ambiguous += 1;
            }
            continue;
        }
        let a_fields = a.map(|row| field_changes(original, row, &left));
        let b_fields = b.map(|row| field_changes(original, row, &right));
        match (a_fields == Some([false; 4]), b_fields == Some([false; 4])) {
            (true, true) => {}
            (false, true) => count(&mut result.device_library_only, a),
            (true, false) => count(&mut result.one_library_only, b),
            (false, false) => match (a.zip(a_fields), b.zip(b_fields)) {
                (None, None) => result.matching.deletions += 1,
                (Some(_), None) | (None, Some(_)) => {
                    result.delete_versus_edit += 1;
                    result.conflicts.push(conflict(
                        original,
                        a,
                        b,
                        PlaylistConflictReason::DeleteVersusEdit,
                    ));
                }
                (Some((a, a_fields)), Some((b, b_fields))) => {
                    let differs = [
                        a.playlist.name != b.playlist.name,
                        left.parent(a) != right.parent(b),
                        a.tracks != b.tracks,
                        order_differences.contains(&id),
                    ];
                    let move_conflicts_with_order = (a_fields[1] && b_fields[3])
                        || (b_fields[1] && a_fields[3])
                        || (a_fields[1] && b_fields[1] && differs[3]);
                    if move_conflicts_with_order
                        || a_fields
                            .into_iter()
                            .zip(b_fields)
                            .zip(differs)
                            .any(|((a, b), unequal)| a && b && unequal)
                    {
                        result.divergent += 1;
                        result.conflicts.push(conflict(
                            original,
                            Some(a),
                            Some(b),
                            PlaylistConflictReason::DifferentEdits,
                        ));
                    } else if a_fields == b_fields {
                        result.matching.edits += 1;
                    } else {
                        result.compatible_edits += 1;
                    }
                }
            },
        }
    }
    additions(&base, &left, &right, &mut result);
    result
}

fn new_playlists<'a>(base: &Tree<'_>, side: &Compared<'a>) -> Vec<&'a Row<'a>> {
    let unresolved_names: BTreeSet<_> = base
        .rows
        .values()
        .filter(|row| !side.pairs.contains_key(&row.playlist.id))
        .map(|row| {
            let parent = row.playlist.parent;
            let folder = if parent == 0 || side.pairs.contains_key(&parent) {
                Parent::Baseline(parent)
            } else {
                Parent::Path(&row.parent_path)
            };
            (folder, row.playlist.folder, row.playlist.name.as_str())
        })
        .collect();
    side.tree.rows.values().filter(|row| {
        let id = row.playlist.id;
        !side.reverse.contains_key(&id)
            && !side.ambiguous_additions.contains(&id)
            && (!base.rows.contains_key(&id) || side.pairs.contains_key(&id))
            && !base.invalid.contains(&id)
            && !unresolved_names.contains(&(side.parent(row), row.playlist.folder, row.playlist.name.as_str()))
    }).collect()
}

fn addition_key<'a>(side: &Compared<'_>, row: &'a Row<'a>) -> (Parent<'a>, bool, &'a str, &'a [&'a str]) {
    (side.parent(row), row.playlist.folder, &row.playlist.name, &row.tracks)
}

fn additions(
    base: &Tree<'_>,
    left: &Compared<'_>,
    right: &Compared<'_>,
    result: &mut PlaylistChanges,
) {
    let left_new = new_playlists(base, left);
    let right_new = new_playlists(base, right);
    let left_index = unique_candidates(left_new.iter().copied(), |row| addition_key(left, row));
    let right_index = unique_candidates(right_new.iter().copied(), |row| addition_key(right, row));
    let matching = left_new.iter().filter(|row| {
        let key = addition_key(left, row);
        (!row.anchor.is_empty() || !row.parent_path.is_empty())
            && left_index.get(&key).is_some_and(Option::is_some)
            && right_index.get(&key).is_some_and(Option::is_some)
    }).count();
    result.matching.additions += matching;
    result.device_library_only.additions += left_new.len() - matching;
    result.one_library_only.additions += right_new.len() - matching;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::Track;

    fn row(id: u32, parent: u32, sequence: u32, name: &str, tracks: &[u32]) -> Playlist {
        Playlist {
            id,
            parent,
            sequence,
            name: name.into(),
            folder: false,
            tracks: tracks.to_vec(),
        }
    }

    fn folder(id: u32, name: &str) -> Playlist {
        Playlist {
            folder: true,
            ..row(id, 0, 1, name, &[])
        }
    }

    fn library(mut playlists: Vec<Playlist>, offset: u32) -> Library {
        for id in playlists.iter_mut().flat_map(|row| &mut row.tracks) {
            *id += offset;
        }
        Library {
            playlists,
            tracks: (1..=15)
                .map(|id| Track {
                    id: id + offset,
                    path: format!("/track-{id}.wav"),
                    ..Track::default()
                })
                .collect(),
        }
    }

    fn inspect(base: &Library, left: &Library, right: &Library) -> PlaylistChanges {
        let owners = BTreeMap::new();
        compare(Path::new("."), [(base, &owners), (left, &owners), (right, &owners)])
    }

    #[test]
    fn compares_repeated_membership_disjoint_edits_and_deletions() {
        let base = library(
            vec![
                row(1, 0, 1, "Legacy edit", &[1]),
                row(2, 0, 2, "Delete or edit", &[2, 2]),
                row(3, 0, 3, "Both edit", &[3]),
                row(4, 0, 4, "Order", &[4, 5, 5]),
                row(5, 0, 5, "Compatible", &[5, 6]),
                row(6, 0, 6, "Both delete", &[7]),
                row(7, 0, 7, "One delete", &[8]),
            ],
            0,
        );
        let legacy = library(
            vec![
                row(1, 0, 1, "Legacy renamed", &[1]),
                row(3, 0, 3, "Both renamed", &[3]),
                row(4, 0, 4, "Order", &[5, 4, 5]),
                row(5, 0, 5, "Compatible name", &[5, 6]),
                row(7, 0, 7, "One delete", &[8]),
                row(31, 0, 8, "New legacy", &[9]),
                row(32, 0, 9, "New shared", &[11, 11]),
            ],
            100,
        );
        let one = library(
            vec![
                row(1, 0, 1, "Legacy edit", &[1]),
                row(2, 0, 2, "Delete or edit", &[2]),
                row(3, 0, 3, "Both renamed", &[3]),
                row(4, 0, 4, "Order", &[5, 5, 4]),
                row(5, 0, 5, "Compatible", &[6, 5]),
                row(31, 0, 8, "New one", &[10]),
                row(33, 0, 9, "New shared", &[11, 11]),
            ],
            200,
        );
        let result = inspect(&base, &legacy, &one);
        assert_eq!(
            result.device_library_only,
            ChangeCounts {
                additions: 1,
                deletions: 0,
                edits: 1
            }
        );
        assert_eq!(
            result.one_library_only,
            ChangeCounts {
                additions: 1,
                deletions: 1,
                edits: 0
            }
        );
        assert_eq!(
            result.matching,
            ChangeCounts {
                additions: 1,
                deletions: 1,
                edits: 1
            }
        );
        assert_eq!(result.divergent, 1);
        assert_eq!(result.compatible_edits, 1);
        assert_eq!(result.delete_versus_edit, 1);
        assert_eq!(result.ambiguous, 0);
        assert_eq!(result.conflicts.len(), 2);
        let deleted = &result.conflicts[0];
        let different = &result.conflicts[1];
        assert_eq!(deleted.reason, PlaylistConflictReason::DeleteVersusEdit);
        assert!(deleted.device_library.is_none());
        assert_eq!(different.reason, PlaylistConflictReason::DifferentEdits);
        let paths = |version: &ComparedPlaylist| {
            version
                .tracks
                .iter()
                .map(|track| track.path.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            paths(&different.baseline),
            ["/track-4.wav", "/track-5.wav", "/track-5.wav"]
        );
        assert_eq!(
            different.one_library.as_ref().map(paths),
            Some(
                ["/track-5.wav", "/track-5.wav", "/track-4.wav"]
                    .map(str::to_owned)
                    .to_vec()
            )
        );
    }

    #[test]
    fn renamed_and_reordered_playlists_can_be_compared_after_ids_change() {
        let base = library(
            vec![folder(10, "Sets"), row(11, 10, 1, "Friday", &[1, 2, 2])],
            0,
        );
        let legacy = library(
            vec![folder(20, "Sets"), row(21, 20, 1, "Warmup", &[2, 1, 2])],
            100,
        );
        let one = library(
            vec![folder(30, "Sets"), row(31, 30, 1, "Friday", &[2, 2, 1])],
            200,
        );
        let report = inspect(&base, &legacy, &one);
        assert_eq!(report.divergent, 1, "{report:?}");
        assert_eq!(report.ambiguous, 0);
        assert_eq!(report.device_library_only, ChangeCounts::default());
        assert_eq!(report.one_library_only, ChangeCounts::default());
        assert_eq!(report.matching, ChangeCounts::default());
        assert_eq!(report.conflicts[0].id, 11);
        assert_eq!(report.conflicts[0].reason, PlaylistConflictReason::DifferentEdits);
    }

    #[test]
    fn duplicate_memberships_are_ambiguous_and_other_additions_stay_distinct() {
        let base = library(vec![row(1, 0, 1, "A", &[1, 2, 2]), row(2, 0, 2, "B", &[1, 2, 2])], 0);
        let legacy = library(
            vec![
                row(11, 0, 1, "Renamed A", &[2, 1, 2]),
                row(12, 0, 2, "Renamed B", &[2, 2, 1]),
                row(13, 0, 3, "New", &[1, 2]),
            ],
            100,
        );
        let one = library(vec![row(21, 0, 1, "A", &[1, 2, 2]), row(22, 0, 2, "B", &[1, 2, 2])], 200);
        assert_eq!(
            inspect(&base, &legacy, &one),
            PlaylistChanges {
                ambiguous: 2,
                device_library_only: ChangeCounts { additions: 1, ..ChangeCounts::default() },
                ..PlaylistChanges::default()
            }
        );
    }

    #[test]
    fn scoped_names_and_retained_occurrences_pair_membership_edits_after_renumbering() {
        let base = library(
            vec![folder(10, "Sets"), row(1, 10, 1, "Add", &[1, 2, 2]), row(2, 10, 2, "Remove", &[4, 3, 4])],
            0,
        );
        let legacy = library(
            vec![folder(20, "Sets"), row(11, 20, 1, "Add", &[1, 2, 2]), row(12, 20, 2, "Remove", &[4, 3, 4])],
            100,
        );
        let one = library(
            vec![folder(30, "Sets"), row(21, 30, 1, "Add", &[2, 1, 2, 2]), row(22, 30, 2, "Remove", &[4, 4])],
            200,
        );
        assert_eq!(
            inspect(&base, &legacy, &one),
            PlaylistChanges {
                one_library_only: ChangeCounts { edits: 2, ..ChangeCounts::default() },
                ..PlaylistChanges::default()
            }
        );
    }

    #[test]
    fn competing_names_and_memberships_leave_renumbered_playlists_ambiguous() {
        let base = library(vec![row(1, 0, 1, "A", &[1]), row(2, 0, 2, "B", &[2])], 0);
        let legacy = library(vec![row(11, 0, 1, "A", &[1]), row(12, 0, 2, "B", &[2])], 100);
        let one = library(vec![row(21, 0, 1, "A", &[2]), row(22, 0, 2, "B", &[1])], 200);
        assert_eq!(
            inspect(&base, &legacy, &one),
            PlaylistChanges { ambiguous: 2, ..PlaylistChanges::default() }
        );
    }

    #[test]
    fn a_shared_recording_without_its_repeated_occurrence_stays_ambiguous() {
        let base = library(vec![row(1, 0, 1, "A", &[1, 1])], 0);
        let legacy = library(vec![row(11, 0, 1, "A", &[1, 1])], 100);
        let one = library(vec![row(21, 0, 1, "A", &[1, 2, 3])], 200);
        assert_eq!(
            inspect(&base, &legacy, &one),
            PlaylistChanges { ambiguous: 1, ..PlaylistChanges::default() }
        );
    }

    #[test]
    fn additions_stay_visible_after_the_original_playlist_is_paired() {
        let base = library(vec![row(1, 0, 1, "Set", &[1])], 0);
        let legacy = library(vec![row(11, 0, 1, "Set", &[1]), row(1, 0, 2, "Set", &[2, 2])], 100);
        let one = library(vec![row(21, 0, 1, "Set", &[1]), row(22, 0, 2, "Set", &[3])], 200);
        assert_eq!(
            inspect(&base, &legacy, &one),
            PlaylistChanges {
                device_library_only: ChangeCounts { additions: 1, ..ChangeCounts::default() },
                one_library_only: ChangeCounts { additions: 1, ..ChangeCounts::default() },
                ..PlaylistChanges::default()
            }
        );
    }

    #[test]
    fn matching_additions_use_the_paired_folder_after_a_one_sided_rename() {
        let base = library(vec![folder(10, "Sets"), row(1, 10, 1, "Set", &[1])], 0);
        let legacy = library(
            vec![folder(10, "Live"), row(11, 10, 1, "Set", &[1]), row(12, 10, 2, "Extra", &[1, 1])],
            100,
        );
        let one = library(
            vec![folder(30, "Sets"), row(21, 30, 1, "Set", &[1]), row(22, 30, 2, "Extra", &[1, 1])],
            200,
        );
        assert_eq!(
            inspect(&base, &legacy, &one),
            PlaylistChanges {
                device_library_only: ChangeCounts { edits: 1, ..ChangeCounts::default() },
                matching: ChangeCounts { additions: 1, ..ChangeCounts::default() },
                ..PlaylistChanges::default()
            }
        );
    }

    #[test]
    fn a_folder_rename_does_not_move_its_independently_numbered_children() {
        let base = library(vec![folder(1, "Sets"), row(2, 1, 1, "Friday", &[1, 1])], 0);
        let legacy = library(
            vec![folder(1, "Live"), row(20, 1, 1, "Friday", &[1, 1])],
            100,
        );
        let one = library(
            vec![folder(40, "Sets"), row(50, 40, 1, "Friday", &[1, 1])],
            200,
        );
        let result = inspect(&base, &legacy, &one);
        assert_eq!(
            result,
            PlaylistChanges {
                device_library_only: ChangeCounts {
                    additions: 0,
                    deletions: 0,
                    edits: 1
                },
                ..PlaylistChanges::default()
            }
        );
    }

    #[test]
    fn sibling_insertions_do_not_change_the_comparison_of_matching_reorders() {
        let base = library(vec![row(1, 0, 1, "A", &[1]), row(2, 0, 2, "B", &[2])], 0);
        let legacy = library(vec![row(1, 0, 2, "A", &[1]), row(2, 0, 1, "B", &[2])], 100);
        let one = library(
            vec![
                row(1, 0, 3, "A", &[1]),
                row(2, 0, 2, "B", &[2]),
                row(3, 0, 1, "New", &[3]),
            ],
            200,
        );
        let result = inspect(&base, &legacy, &one);
        assert_eq!(
            result,
            PlaylistChanges {
                matching: ChangeCounts {
                    additions: 0,
                    deletions: 0,
                    edits: 2
                },
                one_library_only: ChangeCounts {
                    additions: 1,
                    deletions: 0,
                    edits: 0
                },
                ..PlaylistChanges::default()
            }
        );
    }

    #[test]
    fn invalid_links_and_a_reused_numeric_id_stay_ambiguous() {
        let base = library(
            vec![row(1, 0, 1, "Old", &[1]), row(2, 0, 2, "Broken", &[2])],
            0,
        );
        let legacy = library(
            vec![
                row(1, 0, 1, "Replacement", &[9]),
                row(2, 0, 2, "Broken", &[999]),
            ],
            100,
        );
        let one = library(
            vec![row(1, 0, 1, "Old", &[1]), row(2, 0, 2, "Broken", &[2])],
            200,
        );
        assert_eq!(
            inspect(&base, &legacy, &one),
            PlaylistChanges {
                ambiguous: 2,
                ..PlaylistChanges::default()
            }
        );
    }

    #[test]
    fn two_moves_to_the_same_folder_can_disagree_on_the_target_position() {
        let base = library(
            vec![
                folder(10, "Start"),
                folder(20, "End"),
                row(1, 10, 1, "A", &[1]),
                row(2, 20, 1, "B", &[2]),
            ],
            0,
        );
        let legacy = library(
            vec![
                folder(10, "Start"),
                folder(20, "End"),
                row(1, 20, 1, "A", &[1]),
                row(2, 20, 2, "B", &[2]),
            ],
            100,
        );
        let one = library(
            vec![
                folder(10, "Start"),
                folder(20, "End"),
                row(1, 20, 2, "A", &[1]),
                row(2, 20, 1, "B", &[2]),
            ],
            200,
        );
        let result = inspect(&base, &legacy, &one);
        assert_eq!(result.divergent, 1);
        assert_eq!(
            result
                .conflicts
                .iter()
                .map(|item| item.id)
                .collect::<Vec<_>>(),
            [1]
        );
    }
}
