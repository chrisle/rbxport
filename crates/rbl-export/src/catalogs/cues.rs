//! Compare cue payloads and ordered bank links across two catalog namespaces.
use super::CatalogDifference;
use crate::snapshot::{CatalogCue, HotCueBank, HotCueBanks, InspectedSqliteCatalog};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

pub(super) fn compare(
    core: &InspectedSqliteCatalog,
    one: &InspectedSqliteCatalog,
    track_ids: Option<&BTreeMap<u32, u32>>,
    recognized: bool,
    differences: &mut Vec<CatalogDifference>,
) {
    let core_banks = &core.snapshot.hot_cue_banks;
    let one_banks = &one.snapshot.hot_cue_banks;
    let same_links = core_banks.banks == one_banks.banks && same_members(core_banks, one_banks, track_ids);
    if !recognized || (track_ids.is_none() && core.cues == one.cues && same_links) {
        if core.cues != one.cues { differences.push(CatalogDifference::SyncCoreCues); }
        if !same_links { differences.push(CatalogDifference::SyncCoreHotCueBanks); }
        return;
    }

    let groups = cue_groups(&core.cues, track_ids).zip(cue_groups(&one.cues, None));
    if !groups.as_ref().is_some_and(|(source, target)| {
        source.len() == target.len() && source.iter().all(|(key, ids)| target.get(key).is_some_and(|other| ids.len() == other.len()))
    }) {
        differences.push(CatalogDifference::SyncCoreCues);
    }
    if !same_links {
        let banks_match = groups.is_some_and(|(source, target)| {
            let ids = cue_pairs(&source, &target);
            let source_tree = ordered_banks(core_banks, Some(&ids));
            let target_tree = ordered_banks(one_banks, None);
            source_tree.zip(target_tree).is_some_and(|(left, right)| left == right)
        });
        if !banks_match { differences.push(CatalogDifference::SyncCoreHotCueBanks); }
    }
}

fn same_members(core: &HotCueBanks, one: &HotCueBanks, ids: Option<&BTreeMap<u32, u32>>) -> bool {
    core.members.len() == one.members.len() && core.members.iter().zip(&one.members).all(|(a, b)| {
        let track_matches = ids.map_or(a.track == b.track, |ids| match a.track {
            Some(track) => ids.get(&track).is_some_and(|&id| Some(id) == b.track),
            None => b.track.is_none(),
        });
        a.bank == b.bank && a.cue == b.cue && a.position == b.position && track_matches
    })
}

type CueGroups<'a> = BTreeMap<(u32, &'a str), BTreeSet<i64>>;

fn cue_groups<'a>(cues: &'a [CatalogCue], ids: Option<&BTreeMap<u32, u32>>) -> Option<CueGroups<'a>> {
    let mut groups = CueGroups::new();
    for cue in cues {
        let track = cue.track?;
        let track = ids.map_or(Some(track), |ids| ids.get(&track).copied())?;
        groups.entry((track, &cue.fields)).or_default().insert(cue.id);
    }
    Some(groups)
}

fn cue_pairs(source: &CueGroups<'_>, target: &CueGroups<'_>) -> BTreeMap<i64, i64> {
    let mut pairs = BTreeMap::new();
    for (key, ids) in source {
        let Some(other) = target.get(key) else { continue };
        pairs.extend(ids.intersection(other).map(|&id| (id, id)));
        let mut missing = ids.difference(other);
        let mut added = other.difference(ids);
        if let (Some(&from), Some(&to), None, None) = (missing.next(), added.next(), missing.next(), added.next()) {
            pairs.insert(from, to);
        }
    }
    pairs
}

#[derive(PartialEq, Eq)]
struct OrderedBank<'a> {
    parent: Option<usize>,
    position: Option<i64>,
    name: &'a Option<String>,
    artwork: &'a crate::snapshot::HotCueBankArtwork,
    attribute: Option<i64>,
    entries: Vec<(Option<i64>, i64)>,
}

/// Walk a complete tree in recorded sibling order. An ID is used only to
/// traverse its own catalog, never as evidence that two folders match.
fn ordered_banks<'a>(banks: &'a HotCueBanks, ids: Option<&BTreeMap<i64, i64>>) -> Option<Vec<OrderedBank<'a>>> {
    let mut children = BTreeMap::<_, BTreeMap<_, &HotCueBank>>::new();
    for bank in &banks.banks {
        if bank.id == 0 || children.entry(bank.parent.unwrap_or(0)).or_default().insert(bank.position, bank).is_some() {
            return None;
        }
    }
    let mut entries = BTreeMap::<_, BTreeMap<_, _>>::new();
    for member in &banks.members {
        let cue = ids.map_or(Some(member.cue), |ids| ids.get(&member.cue).copied())?;
        if entries.entry(member.bank).or_default().insert(member.position, cue).is_some() {
            return None;
        }
    }
    let mut rows = Vec::new();
    let mut pending = VecDeque::from([(0, None)]);
    let mut seen = BTreeSet::new();
    while let Some((id, parent)) = pending.pop_front() {
        for bank in children.remove(&i64::from(id)).into_iter().flat_map(BTreeMap::into_values) {
            if !seen.insert(bank.id) { return None; }
            pending.push_back((bank.id, Some(rows.len())));
            rows.push(OrderedBank {
                parent, position: bank.position, name: &bank.name, artwork: &bank.artwork, attribute: bank.attribute,
                entries: entries.remove(&bank.id).into_iter().flatten().collect(),
            });
        }
    }
    (entries.is_empty() && rows.len() == banks.banks.len()).then_some(rows)
}
