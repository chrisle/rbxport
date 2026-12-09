//! Only device edits since our export baseline can replace desktop ratings.
use std::{collections::{BTreeMap, HashMap}, path::Path};
use rbl_db::write::RatingRestore;
use rbl_export::{Manifest, snapshot::Snapshot};
use rusqlite::OptionalExtension;
use super::{AppResult, AppState, ImportReport, err, write_error};

/// The rating edits an import resolved but has not written yet.
#[derive(Default)]
pub(super) struct Plan {
    /// Track id and the device's stars.
    edits: Vec<(String, u8)>,
    /// Track id and the library's stars before the edit.
    previous: Vec<(String, u8)>,
    conflicts: usize,
}

/// Resolves every rating edit against the device and the live library
/// without writing any, so a failure here or in any later step of the
/// import changes no rating.
pub(super) fn plan(state: &AppState, root: &Path, manifest: Option<&Manifest>, matched: &HashMap<u32, String>, db_id: u64, report: &mut ImportReport) -> AppResult<Plan> {
    // Library Protection is checked by Sync Manager. Even an unchanged or
    // unrecognised stick must also pass the native rekordbox-running guard.
    state.write(|_| Ok(())).map_err(write_error)?;
    let Some((manifest, baseline)) = manifest.and_then(|m| m.baseline.as_ref().map(|b| (m, b))) else {
        report.warnings.push("Track ratings were not imported: no export baseline for this library was found. Sync this USB to create one.".into());
        return Ok(Plan::default());
    };
    let current = Snapshot::read(root).map_err(err)?;
    let records: HashMap<_, _> = manifest.tracks.iter().map(|t| (t.export_id, t)).collect();
    let mut changes = BTreeMap::new();
    for (name, before, after) in [
        ("Device Library", &baseline.legacy, &current.legacy),
        ("OneLibrary", &baseline.one, &current.one),
    ] {
        let Some(after) = after else { continue; };
        let Some(before) = before else {
            report.warnings.push(format!("{name} ratings were not imported: this format has no export baseline."));
            continue;
        };
        let before: HashMap<_, _> = before.tracks.iter().map(|t| (t.id, t)).collect();
        for track in &after.tracks {
            let Some(old) = before.get(&track.id) else { continue; };
            if track.rating == old.rating { continue; }
            let identity_matches = name != "OneLibrary"
                || current.identity.get(&track.id) == baseline.identity.get(&track.id)
                    && current.identity.get(&track.id).is_some_and(|(owner, id)| *owner == db_id && matched.get(&track.id).is_some_and(|local| local == &id.to_string()));
            let path_matches = records.get(&track.id).is_some_and(|record|
                record.library_id != 0 && track.path == old.path
                    && track.path.trim_start_matches('/') == record.audio.trim_start_matches('/'));
            if !identity_matches || !path_matches || !matched.contains_key(&track.id) {
                report.skipped += 1;
                report.warnings.push(format!("{name} track {} rating was skipped: its library identity or source path could not be verified.", track.id));
                continue;
            }
            if track.rating > 5 || old.rating > 5 {
                return Err(err(format!("{name} track {} has an invalid rating. Sync this USB to regenerate 0–5 star ratings.", track.id)));
            }
            if let Some(previous) = changes.insert(track.id, track.rating) {
                if previous != track.rating {
                    return Err(err(format!("The device libraries disagree on the rating for track {}. Reconcile its ratings in rekordbox before importing.", track.id)));
                }
            }
        }
    }
    let baseline_ratings: HashMap<_, _> = baseline.one.as_ref().or(baseline.legacy.as_ref())
        .into_iter().flat_map(|library| &library.tracks).map(|track| (track.id, track.rating)).collect();
    let mut plan = Plan::default();
    // Two device tracks can resolve to one library track; it is edited once.
    let mut wanted: HashMap<String, u32> = HashMap::new();
    // Resolve against the live database under the edit gate, not the cached index.
    for (export_id, rating) in changes {
        let Some(id) = matched.get(&export_id) else { continue; };
        if let Some(other) = wanted.insert(id.clone(), rating) {
            if other != rating {
                return Err(err(format!("Two device tracks are the library track {id} but disagree on its rating ({other} and {rating}). Reconcile its ratings in rekordbox before importing.")));
            }
            continue;
        }
        let desktop = state.read_db(|db| Ok(db.connection().query_row(
            "SELECT COALESCE(Rating,0) FROM djmdContent WHERE ID=?1 AND rb_local_deleted=0", [id], |row| row.get::<_, u32>(0)).optional()?)).map_err(write_error)?;
        let Some(desktop) = desktop else {
            report.skipped += 1;
            report.warnings.push(format!("Track {export_id} rating was skipped: the track is no longer in the library."));
            continue;
        };
        if desktop == rating { continue; }
        // A rating outside 0-5 stars could not be put back if the import failed.
        let valid = |value: u32| u8::try_from(value).ok().filter(|stars| *stars <= 5);
        let (Some(previous), Some(stars)) = (valid(desktop), valid(rating)) else {
            report.skipped += 1;
            report.warnings.push(format!("Track {export_id} rating was skipped: the library holds {desktop} stars, which is not a 0-5 rating."));
            continue;
        };
        if baseline_ratings.get(&export_id).is_some_and(|old| *old != desktop) { plan.conflicts += 1; }
        plan.edits.push((id.clone(), stars));
        plan.previous.push((id.clone(), previous));
    }
    Ok(plan)
}

/// Writes the planned ratings in one transaction and returns what puts
/// them back, for the caller to use if a later step of the import fails.
pub(super) fn apply(state: &AppState, plan: &Plan, report: &mut ImportReport) -> AppResult<Vec<RatingRestore>> {
    let mut restores = Vec::new();
    if !plan.edits.is_empty() {
        let usns = state.write(|writer| writer.set_ratings(&plan.edits)).map_err(write_error)?;
        restores = plan.edits.iter().zip(&plan.previous).zip(usns)
            .map(|(((id, written_stars), (_, stars)), written_usn)| RatingRestore { id: id.clone(), stars: *stars, written_stars: *written_stars, written_usn })
            .collect();
        report.ratings = plan.edits.len();
    }
    if plan.conflicts > 0 {
        let noun = if plan.conflicts == 1 { "rating" } else { "ratings" };
        report.warnings.push(format!("Device ratings replaced {} {noun} also edited in your library.", plan.conflicts));
    }
    Ok(restores)
}

/// Puts back the stars `apply` replaced, for each row still holding what
/// `apply` wrote, and returns the ids of rows left alone because something
/// edited them since. The caller must still hold the import's edit gate, so
/// no gated edit can run between the import's writes and this.
pub(super) fn restore(state: &AppState, rows: &[RatingRestore]) -> AppResult<Vec<String>> {
    debug_assert!(rows.is_empty() || state.edit_gate.is_owned_by_current_thread(), "ratings are restored under the import's edit gate");
    if rows.is_empty() { return Ok(Vec::new()); }
    if let Ok(left) = state.write(|writer| writer.restore_ratings(rows)) {
        return Ok(left);
    }
    // The transaction rolled back. Restore each unaffected row even if
    // another row still fails.
    let mut left = Vec::new();
    let mut failed = Vec::new();
    for row in rows {
        match state.write(|writer| writer.restore_ratings(std::slice::from_ref(row))) {
            Ok(skipped) => left.extend(skipped),
            Err(e) => failed.push(format!("track {}: {}", row.id, write_error(e).message)),
        }
    }
    if failed.is_empty() { return Ok(left); }
    Err(err(format!("Could not put back the ratings of the imported tracks: {}", failed.join("; "))))
}

#[cfg(test)]
mod tests;
