use crate::{
    checked_under, incremental, manifest, snapshot::Snapshot, ExportError, Manifest, Result,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::Path,
};

/// A sorted multiset of decoded cues. Waveforms, grids and record framing do
/// not contribute to the receipt.
pub(crate) fn fingerprints(bytes: &[u8]) -> Option<Vec<u64>> {
    let analysis = rbl_anlz::parse(bytes).ok()?;
    let mut fingerprints: Vec<_> = analysis
        .legacy_cue_entries()
        .into_iter()
        .chain(analysis.strict_cue_entries().ok()?)
        .map(|cue| serde_json::to_vec(&cue).map(|bytes| manifest::hash(&bytes)))
        .collect::<std::result::Result<_, _>>()
        .ok()?;
    fingerprints.sort_unstable();
    Some(fingerprints)
}

fn has_new_cues(current: &[u64], baseline: &[u64]) -> bool {
    let mut baseline = baseline.iter().peekable();
    for cue in current {
        while baseline.peek().is_some_and(|old| *old < cue) {
            baseline.next();
        }
        if baseline.next() != Some(cue) {
            return true;
        }
    }
    false
}

/// A player can store its memory cues in DAT and EXT without touching the
/// `OneLibrary` cue table. Protect the live track reference on removal, just
/// as the separate database cue check does.
pub(crate) fn check_removed(
    root: &Path,
    previous: Option<&Manifest>,
    before: &Snapshot,
    kept_ids: &BTreeSet<u32>,
    trusted: &BTreeSet<String>,
) -> Result<()> {
    let Some(previous) = previous else {
        return Ok(());
    };
    let Some(legacy) = before.legacy.as_ref() else {
        return Ok(());
    };
    let entries: BTreeMap<_, _> = previous
        .tracks
        .iter()
        .map(|entry| (entry.export_id, entry))
        .collect();
    for track in &legacy.tracks {
        if kept_ids.contains(&track.id) || track.analysis.is_empty() {
            continue;
        }
        let Some(entry) = entries
            .get(&track.id)
            .filter(|entry| !entry.anlz_dir.is_empty())
        else {
            continue;
        };
        let directory = entry.anlz_dir.trim_start_matches('/');
        if crate::path_key(&track.analysis)
            != crate::path_key(&format!("/{directory}/ANLZ0000.DAT"))
        {
            continue;
        }
        for extension in ["DAT", "EXT", "2EX"] {
            let relative = format!("{directory}/ANLZ0000.{extension}");
            if trusted.contains(&relative) {
                continue;
            }
            let baseline = previous.generation.as_ref().and_then(|generation| {
                generation
                    .analysis_cues
                    .get(&relative)
                    .map(Vec::as_slice)
                    .or_else(|| {
                        (generation.outputs.get(&relative) == Some(&None)).then_some(&[][..])
                    })
            });
            let previous_hash = entry.analysis_hashes.get(extension);
            if baseline.is_none() && previous_hash.is_none() {
                continue;
            }
            let path = checked_under(root, &relative)?;
            let bytes = match fs::read(&path) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            incremental::read_bytes(&path, bytes.len() as u64);
            if previous_hash.is_some_and(|hash| *hash == manifest::hash(&bytes)) {
                continue;
            }
            let Some(current) = fingerprints(&bytes).filter(|cues| !cues.is_empty()) else {
                continue;
            };
            // An older receipt can prove byte equality but cannot distinguish a
            // cue edit from another change in an already modified companion.
            if baseline.is_none_or(|baseline| has_new_cues(&current, baseline)) {
                let reason = if baseline.is_some() {
                    "cue points added or changed on a player"
                } else {
                    "cue points in analysis changed since the last sync"
                };
                return Err(ExportError::Conflict(format!(
                    "'{}' has {reason}, and this sync would take it off the USB. Keep a playlist that holds it in the sync, or delete the track from the USB in rekordbox, then sync again.",
                    track.title,
                )));
            }
        }
    }
    Ok(())
}
