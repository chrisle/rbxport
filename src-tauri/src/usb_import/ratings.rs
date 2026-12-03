//! Only device edits since our export baseline can replace desktop ratings.
use std::{collections::{BTreeMap, HashMap}, path::Path};
use rbl_export::{Manifest, snapshot::Snapshot};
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
    // Resolve against the live database under the edit gate, not the cached index.
    for (export_id, rating) in changes {
        let Some(id) = matched.get(&export_id) else { continue; };
        let desktop = state.read_db(|db| Ok(db.connection().query_row(
            "SELECT COALESCE(Rating,0) FROM djmdContent WHERE ID=?1 AND rb_local_deleted=0", [id], |row| row.get::<_, u32>(0))?)).map_err(write_error)?;
        if desktop == rating { continue; }
        if baseline_ratings.get(&export_id).is_some_and(|old| *old != desktop) { plan.conflicts += 1; }
        plan.edits.push((id.clone(), u8::try_from(rating).map_err(err)?));
        plan.previous.push((id.clone(), u8::try_from(desktop).map_err(err)?));
    }
    Ok(plan)
}

/// A rating the import wrote: what it replaced and what it stored.
pub(super) struct Replaced {
    id: String,
    previous: u8,
    written: u8,
}

/// Writes the planned ratings in one transaction and returns what puts
/// them back, for the caller to use if a later step of the import fails.
pub(super) fn apply(state: &AppState, plan: Plan, report: &mut ImportReport) -> AppResult<Vec<Replaced>> {
    if !plan.edits.is_empty() {
        state.write(|writer| writer.set_ratings(&plan.edits)).map_err(write_error)?;
        report.ratings = plan.edits.len();
    }
    if plan.conflicts > 0 {
        let noun = if plan.conflicts == 1 { "rating" } else { "ratings" };
        report.warnings.push(format!("Device ratings replaced {} {noun} also edited in your library.", plan.conflicts));
    }
    Ok(plan.edits.into_iter().zip(plan.previous).map(|((id, written), (_, previous))| Replaced { id, previous, written }).collect())
}

/// Puts back the stars `apply` replaced, on each track that still holds the
/// stars `apply` wrote. A track rated since is left as its owner set it, and a
/// track deleted or purged since is skipped: it changed after the import too.
/// One track that cannot be read or written never stops the others; every such
/// failure is collected and named in the returned error.
/// Call it while the import still holds the edit gate, so no edit lands
/// between the check and the write.
pub(super) fn restore(state: &AppState, written: &[Replaced]) -> AppResult<()> {
    use rusqlite::OptionalExtension;
    if written.is_empty() { return Ok(()); }
    let mut failed = Vec::new();
    let mut back = Vec::new();
    for rating in written {
        let current = state.read_db(|db| Ok(db.connection().query_row(
            "SELECT COALESCE(Rating,0) FROM djmdContent WHERE ID=?1 AND rb_local_deleted=0", [&rating.id], |row| row.get::<_, u32>(0)).optional()?));
        match current {
            Ok(Some(current)) if current == u32::from(rating.written) => back.push((rating.id.clone(), rating.previous)),
            Ok(Some(_)) => tracing::info!(track = %rating.id, "kept a rating changed since the failed USB import wrote it"),
            Ok(None) => tracing::info!(track = %rating.id, "skipped a track deleted since the failed USB import rated it"),
            Err(e) => failed.push(format!("track {}: {}", rating.id, write_error(e).message)),
        }
    }
    if !back.is_empty() && state.write(|writer| writer.set_ratings(&back)).is_err() {
        // The batch is one transaction; retry each track so one bad row cannot hold back the rest.
        for (id, previous) in &back {
            if let Err(e) = state.write(|writer| writer.set_ratings(&[(id.clone(), *previous)])) {
                failed.push(format!("track {id}: {}", write_error(e).message));
            }
        }
    }
    if failed.is_empty() { return Ok(()); }
    Err(err(format!("Could not put back the ratings of the imported tracks: {}", failed.join("; "))))
}

#[cfg(test)]
mod tests;
