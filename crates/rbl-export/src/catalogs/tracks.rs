//! Read-only, three-way comparison of the common track fields.
//! [UNKNOWN] Which value rekordbox 7.3 keeps for a conflicting track field.
//! The comparison reports both versions without choosing one.
use crate::device_library::StickFiles;
use crate::snapshot::{conflicting_owners, Library, Track};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Limits the rows sent for review on a large device. The counts cover every track.
const REVIEW_ROWS: usize = 200;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackChanges {
    pub device_library_only: ChangeCounts,
    pub one_library_only: ChangeCounts,
    pub matching: ChangeCounts,
    #[serde(default)]
    pub compatible_edits: usize,
    pub divergent: usize,
    pub delete_versus_edit: usize,
    pub ambiguous: usize,
    /// The first `divergent` and `delete_versus_edit` recordings, in path order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<TrackConflict>,
    /// The recorded path spellings of the first `ambiguous` recordings.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ambiguous_paths: Vec<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackConflict {
    pub reason: TrackConflictReason,
    pub title: String,
    pub path: String,
    /// The fields both catalogs set differently. When one catalog deleted the
    /// track, the fields the other one edited.
    pub fields: Vec<TrackFieldConflict>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TrackConflictReason {
    DifferentEdits,
    DeleteVersusEdit,
}

/// One field's value in each catalog, or `None` where the track is absent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackFieldConflict {
    pub field: TrackField,
    pub baseline: Option<TrackFieldValue>,
    pub device_library: Option<TrackFieldValue>,
    pub one_library: Option<TrackFieldValue>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TrackField {
    Artist,
    Album,
    Genre,
    Label,
    Key,
    Title,
    Analysis,
    Bpm,
    Rating,
    Color,
    Comment,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TrackFieldValue {
    Number(u32),
    Text(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeCounts {
    pub additions: usize,
    pub deletions: usize,
    pub edits: usize,
}

type Owners = BTreeMap<u32, (u64, u64)>;
pub(super) type Catalog<'a> = (&'a Library, &'a Owners);
pub(super) type Catalogs<'a> = [Catalog<'a>; 3];

struct TrackGroup<'a, const N: usize> {
    tracks: [Option<&'a Track>; N],
    owners: BTreeSet<(u64, u64)>,
    ambiguous: bool,
}

impl<const N: usize> Default for TrackGroup<'_, N> {
    fn default() -> Self {
        Self { tracks: [None; N], owners: BTreeSet::new(), ambiguous: false }
    }
}

/// Group by unique device audio paths, keeping ambiguous groups visible.
/// An owner whose path changed needs separate review.
fn groups<const N: usize>(catalogs: [Catalog<'_>; N]) -> BTreeMap<String, TrackGroup<'_, N>> {
    let mut groups: BTreeMap<String, TrackGroup<'_, N>> = BTreeMap::new();
    let mut owner_paths: BTreeMap<_, BTreeSet<_>> = BTreeMap::new();
    for (catalog, (library, owners)) in catalogs.into_iter().enumerate() {
        let mut ids = BTreeMap::new();
        for track in &library.tracks {
            let path = crate::path_key(&track.path);
            let group = groups.entry(path.clone()).or_default();
            group.ambiguous |= path.is_empty() || group.tracks[catalog].replace(track).is_some();
            if let Some(&owner) = owners
                .get(&track.id)
                .filter(|&&(master, content)| master != 0 || content != 0)
            {
                group.owners.insert(owner);
                if owner.0 != 0 && owner.1 != 0 {
                    owner_paths.entry(owner).or_default().insert(path.clone());
                }
            }
            if let Some(previous) = ids.insert(track.id, path.clone()) {
                group.ambiguous = true;
                groups.entry(previous).or_default().ambiguous = true;
            }
        }
    }
    for group in groups.values_mut() {
        let conflicting = group.owners.iter().any(|&owner| {
            group
                .owners
                .iter()
                .any(|&other| conflicting_owners(owner, other))
        });
        group.ambiguous |= conflicting
            || group
                .owners
                .iter()
                .any(|owner| owner_paths.get(owner).is_some_and(|paths| paths.len() > 1));
    }
    groups
}

/// Pair recordings whose device paths and available owner IDs agree.
pub(crate) fn paired_recording_ids(catalogs: [Catalog<'_>; 2]) -> BTreeMap<u32, u32> {
    pair_recordings(catalogs, |_, _| true)
}

fn pair_recordings(
    catalogs: [Catalog<'_>; 2],
    mut same_recording: impl FnMut(&Track, &Track) -> bool,
) -> BTreeMap<u32, u32> {
    groups(catalogs).into_values().filter_map(|group| {
        let [Some(left), Some(right)] = group.tracks else { return None };
        (!group.ambiguous && same_recording(left, right)).then_some((left.id, right.id))
    }).collect()
}

/// Use recording identity for references even when track metadata differs.
/// Distinct spellings must resolve to the same file on the device.
pub(super) fn verified_recording_ids(
    root: &Path,
    catalogs: [Catalog<'_>; 2],
) -> BTreeMap<u32, u32> {
    let mut files = StickFiles::new(root);
    pair_recordings(catalogs, |left, right| same_device_audio(&mut files, left, right))
}

fn same_device_audio(files: &mut StickFiles, left: &Track, right: &Track) -> bool {
    left.path == right.path || files.plain_file_identity(&left.path).is_some_and(|identity| {
        files.plain_file_identity(&right.path) == Some(identity)
    })
}

fn verified_groups<'a>(root: &Path, catalogs: Catalogs<'a>) -> BTreeMap<String, TrackGroup<'a, 3>> {
    let mut groups = groups(catalogs);
    let mut files = StickFiles::new(root);
    for group in groups.values_mut().filter(|group| !group.ambiguous) {
        let mut tracks = group.tracks.into_iter().flatten();
        if let Some(first) = tracks.next() {
            group.ambiguous = tracks.any(|track| !same_device_audio(&mut files, first, track));
        }
    }
    groups
}

/// The independently numbered track rows safe to use for playlist membership.
pub(super) fn recording_paths(root: &Path, catalogs: Catalogs<'_>) -> [BTreeMap<u32, String>; 3] {
    let mut paths = std::array::from_fn(|_| BTreeMap::new());
    for (path, group) in verified_groups(root, catalogs) {
        if group.ambiguous {
            continue;
        }
        for (catalog, track) in paths.iter_mut().zip(group.tracks) {
            if let Some(track) = track {
                catalog.insert(track.id, path.clone());
            }
        }
    }
    paths
}

pub(super) fn compare(root: &Path, catalogs: Catalogs<'_>) -> TrackChanges {
    let mut changes = TrackChanges::default();
    let mut ambiguous: BTreeMap<String, BTreeSet<&str>> = BTreeMap::new();
    for (path, group) in verified_groups(root, catalogs) {
        if group.ambiguous {
            changes.ambiguous += 1;
            if ambiguous.len() < REVIEW_ROWS {
                ambiguous.insert(path, BTreeSet::new());
            }
            continue;
        }
        let [baseline, legacy, one] = group.tracks;
        match (same(baseline, legacy), same(baseline, one)) {
            (true, true) => {}
            (false, true) => changes.device_library_only.count(baseline, legacy),
            (true, false) => changes.one_library_only.count(baseline, one),
            (false, false) if same(legacy, one) => changes.matching.count(baseline, one),
            (false, false) => changes.count_both(group.tracks),
        }
    }
    if !ambiguous.is_empty() {
        for track in catalogs.iter().flat_map(|(library, _)| &library.tracks) {
            if let Some(spellings) = ambiguous.get_mut(&crate::path_key(&track.path)) {
                spellings.insert(&track.path);
            }
        }
    }
    changes.ambiguous_paths = ambiguous
        .into_values()
        .map(|spellings| spellings.into_iter().map(str::to_owned).collect())
        .collect();
    changes
}

impl TrackChanges {
    /// Both catalogs changed the recording and now disagree about it.
    fn count_both(&mut self, tracks: [Option<&Track>; 3]) {
        let conflicting = conflicting_fields(tracks);
        let [baseline, legacy, one] = tracks;
        let reason = if baseline.is_some() && (legacy.is_none() || one.is_none()) {
            self.delete_versus_edit += 1;
            TrackConflictReason::DeleteVersusEdit
        } else if conflicting.contains(&true) {
            self.divergent += 1;
            TrackConflictReason::DifferentEdits
        } else {
            self.compatible_edits += 1;
            return;
        };
        let Some(shown) = baseline.or(one).or(legacy).filter(|_| self.conflicts.len() < REVIEW_ROWS) else {
            return;
        };
        let value = |field: TrackField, track: Option<&Track>| track.map(|track| field.read(track).into());
        self.conflicts.push(TrackConflict {
            reason,
            title: shown.title.clone(),
            path: shown.path.clone(),
            fields: TrackField::ALL
                .into_iter()
                .zip(conflicting)
                .filter(|&(_, conflicts)| conflicts)
                .map(|(field, _)| TrackFieldConflict {
                    field,
                    baseline: value(field, baseline),
                    device_library: value(field, legacy),
                    one_library: value(field, one),
                })
                .collect(),
        });
    }
}

impl ChangeCounts {
    fn count(&mut self, baseline: Option<&Track>, changed: Option<&Track>) {
        match (baseline, changed) {
            (None, Some(_)) => self.additions += 1,
            (Some(_), None) => self.deletions += 1,
            (Some(_), Some(_)) => self.edits += 1,
            (None, None) => {}
        }
    }
}

fn same(a: Option<&Track>, b: Option<&Track>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => !different_fields(a, b).into_iter().any(|changed| changed),
        (None, None) => true,
        _ => false,
    }
}

/// Fields both sides changed to different values. An addition or a deletion
/// changes every field, so a deletion leaves the other side's edits.
fn conflicting_fields([baseline, left, right]: [Option<&Track>; 3]) -> [bool; TrackField::ALL.len()] {
    let changed = |a: Option<&Track>, b: Option<&Track>| {
        a.zip(b).map_or([true; TrackField::ALL.len()], |(a, b)| different_fields(a, b))
    };
    let (by_left, by_right, unequal) = (changed(baseline, left), changed(baseline, right), changed(left, right));
    std::array::from_fn(|field| by_left[field] && by_right[field] && unequal[field])
}

fn different_fields(a: &Track, b: &Track) -> [bool; TrackField::ALL.len()] {
    TrackField::ALL.map(|field| field.read(a) != field.read(b))
}

#[derive(PartialEq, Eq)]
enum FieldRef<'a> {
    Number(u32),
    Text(&'a str),
}

impl From<FieldRef<'_>> for TrackFieldValue {
    fn from(value: FieldRef<'_>) -> Self {
        match value {
            FieldRef::Number(number) => Self::Number(number),
            FieldRef::Text(text) => Self::Text(text.to_owned()),
        }
    }
}

impl TrackField {
    const ALL: [Self; 11] = [
        Self::Artist,
        Self::Album,
        Self::Genre,
        Self::Label,
        Self::Key,
        Self::Title,
        Self::Analysis,
        Self::Bpm,
        Self::Rating,
        Self::Color,
        Self::Comment,
    ];

    fn read(self, track: &Track) -> FieldRef<'_> {
        match self {
            Self::Artist => FieldRef::Text(&track.artist),
            Self::Album => FieldRef::Text(&track.album),
            Self::Genre => FieldRef::Text(&track.genre),
            Self::Label => FieldRef::Text(&track.label),
            Self::Key => FieldRef::Text(&track.key),
            Self::Title => FieldRef::Text(&track.title),
            Self::Analysis => FieldRef::Text(&track.analysis),
            Self::Bpm => FieldRef::Number(track.bpm),
            Self::Rating => FieldRef::Number(track.rating),
            Self::Color => FieldRef::Number(track.color),
            Self::Comment => FieldRef::Text(&track.comment),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    fn library(entries: &[(u32, &str, u32)]) -> Library {
        Library {
            tracks: entries
                .iter()
                .map(|&(id, path, rating)| Track {
                    id,
                    path: path.into(),
                    rating,
                    ..Track::default()
                })
                .collect(),
            ..Library::default()
        }
    }

    #[test]
    fn scoped_comparison_detects_independent_adds_deletes_matching_and_conflicts() {
        let core = library(&[
            (1, "/changed", 0),
            (2, "/delete-vs-edit", 0),
            (3, "/different", 0),
            (4, "/same-edit", 0),
            (5, "/delete", 0),
            (6, "/ambiguous", 0),
            (7, "/moved", 0),
        ]);
        let legacy = library(&[
            (41, "/changed", 3),
            (43, "/different", 1),
            (44, "/same-edit", 5),
            (45, "/delete", 0),
            (46, "/ambiguous", 0),
            (47, "/moved", 0),
            (48, "/legacy-new", 4),
        ]);
        let one = library(&[
            (61, "/changed", 0),
            (62, "/delete-vs-edit", 4),
            (63, "/different", 3),
            (64, "/same-edit", 5),
            (66, "/ambiguous", 0),
            (67, "/new-path", 0),
            (68, "/one-new", 3),
        ]);
        let core_owners = BTreeMap::from([(6, (1, 76)), (7, (1, 77))]);
        let one_owners = BTreeMap::from([(66, (2, 76)), (67, (1, 77))]);
        let changes = compare(Path::new("."), [
            (&core, &core_owners),
            (&legacy, &BTreeMap::new()),
            (&one, &one_owners),
        ]);
        assert_eq!(
            changes.device_library_only,
            ChangeCounts {
                additions: 1,
                deletions: 0,
                edits: 1
            }
        );
        assert_eq!(
            changes.one_library_only,
            ChangeCounts {
                additions: 1,
                deletions: 1,
                edits: 0
            }
        );
        assert_eq!(
            changes.matching,
            ChangeCounts {
                additions: 0,
                deletions: 0,
                edits: 1
            }
        );
        assert_eq!(changes.delete_versus_edit, 1);
        assert_eq!(changes.divergent, 1);
        assert_eq!(changes.ambiguous, 3);
        assert_eq!(changes.ambiguous_paths, [["/ambiguous"], ["/moved"], ["/new-path"]]);
        let stars = |count| Some(TrackFieldValue::Number(count));
        let rating = |device_library, one_library| {
            vec![TrackFieldConflict { field: TrackField::Rating, baseline: stars(0), device_library, one_library }]
        };
        assert_eq!(changes.conflicts, [
            TrackConflict {
                reason: TrackConflictReason::DeleteVersusEdit,
                title: String::new(),
                path: "/delete-vs-edit".into(),
                fields: rating(None, stars(4)),
            },
            TrackConflict {
                reason: TrackConflictReason::DifferentEdits,
                title: String::new(),
                path: "/different".into(),
                fields: rating(stars(1), stars(3)),
            },
        ]);
    }

    #[test]
    fn disjoint_fields_and_conflicting_edits_are_counted_separately() {
        let baseline = library(&[(1, "/a", 0), (2, "/b", 0)]);
        let legacy = library(&[(101, "/a", 3), (102, "/b", 3)]);
        let mut one = library(&[(201, "/a", 0), (202, "/b", 4)]);
        one.tracks[0].comment = "Cue this first".into();
        let owners = BTreeMap::new();
        let report = compare(Path::new("."), [(&baseline, &owners), (&legacy, &owners), (&one, &owners)]);
        assert_eq!(report.compatible_edits, 1);
        assert_eq!(report.divergent, 1);
        assert_eq!(report.conflicts.iter().map(|conflict| conflict.path.as_str()).collect::<Vec<_>>(), ["/b"]);
    }

    #[test]
    fn a_conflict_names_only_the_disputed_fields() {
        let baseline = library(&[(1, "/a", 0)]);
        let mut legacy = library(&[(101, "/a", 3)]);
        let mut one = library(&[(201, "/a", 4)]);
        for (tracks, genre) in [(&mut legacy.tracks, "House"), (&mut one.tracks, "Techno")] {
            tracks[0].genre = genre.into();
            tracks[0].key = "Ebm".into();
        }
        one.tracks[0].comment = "Cue this first".into();
        let owners = BTreeMap::new();
        let report = compare(Path::new("."), [(&baseline, &owners), (&legacy, &owners), (&one, &owners)]);
        let [conflict] = report.conflicts.as_slice() else { panic!("{report:?}") };
        let text = |value: &str| Some(TrackFieldValue::Text(value.into()));
        assert_eq!(conflict.fields.iter().map(|entry| entry.field).collect::<Vec<_>>(), [TrackField::Genre, TrackField::Rating]);
        assert_eq!(conflict.fields[0], TrackFieldConflict {
            field: TrackField::Genre,
            baseline: text(""),
            device_library: text("House"),
            one_library: text("Techno"),
        });
        assert_eq!(serde_json::to_value(&conflict.fields[1]).unwrap(), serde_json::json!({
            "field": "rating", "baseline": 0, "deviceLibrary": 3, "oneLibrary": 4,
        }));
    }

    #[test]
    fn separate_additions_of_one_recording_have_no_shared_value() {
        let legacy = library(&[(101, "/new", 3)]);
        let one = library(&[(201, "/new", 4)]);
        let owners = BTreeMap::new();
        let report = compare(Path::new("."), [(&Library::default(), &owners), (&legacy, &owners), (&one, &owners)]);
        assert_eq!(report.divergent, 1);
        assert_eq!(report.conflicts[0].reason, TrackConflictReason::DifferentEdits);
        assert_eq!(report.conflicts[0].fields, [TrackFieldConflict {
            field: TrackField::Rating,
            baseline: None,
            device_library: Some(TrackFieldValue::Number(3)),
            one_library: Some(TrackFieldValue::Number(4)),
        }]);
    }

    #[test]
    fn a_large_review_is_limited_while_the_counts_stay_complete() {
        let rows = u32::try_from(REVIEW_ROWS).unwrap() + 5;
        let tracks = |rating| Library {
            tracks: (1..=rows)
                .flat_map(|id| [("conflict", id), ("repeated", id + rows), ("repeated", id + 2 * rows)]
                    .map(|(kind, row)| Track { id: row, path: format!("/{kind}-{id}"), rating, ..Track::default() }))
                .collect(),
            ..Library::default()
        };
        let (baseline, legacy, one) = (tracks(0), tracks(3), tracks(4));
        let owners = BTreeMap::new();
        let report = compare(Path::new("."), [(&baseline, &owners), (&legacy, &owners), (&one, &owners)]);
        assert_eq!((report.divergent, report.ambiguous), (REVIEW_ROWS + 5, REVIEW_ROWS + 5));
        assert_eq!((report.conflicts.len(), report.ambiguous_paths.len()), (REVIEW_ROWS, REVIEW_ROWS));
    }
}
