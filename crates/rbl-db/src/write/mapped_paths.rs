//! Writing explicitly mapped paths back into the library (issue #1057).
//!
//! A path mapping ([`crate::path_map`]) is local and leaves the stored
//! `FolderPath` alone. This is the separate, deliberate step that replaces
//! the stored paths of the tracks a rule covers with the local ones:
//!
//! - [`plan`] only reads. It names each track a rule would change, and each
//!   it would leave alone and why.
//! - [`Writer::write_mapped_paths`] writes a plan in one transaction, after
//!   the writer's usual refusals (rekordbox running), checking every row
//!   again at write time. A row that no longer matches the plan is skipped
//!   and reported, never overwritten. The links it changed come back as a
//!   [`TrackRelocation`], so Undo restores them like a Relocate.
//!
//! A track is only pointed at a file that is there, as Relocate does, and a
//! cloud-shared track keeps its path: its location is the cloud's, not a
//! drive's.

use std::path::Path;

use rusqlite::{params, TransactionBehavior};
use serde::{Deserialize, Serialize};

use super::relocation::{link_of, write_link, TrackLink};
use super::{next_usn, set_counter, stored_file_path, Changed, TrackRelocation, Writer, SPECIAL_PATH_LINKS};
use crate::path_map::PathRules;
use crate::{Library, Result};

/// One track the mapping would repoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MappedChange {
    pub id: String,
    /// The stored `FolderPath` now.
    pub before: String,
    /// What would be stored: the local path in the library's own spelling.
    pub after: String,
    /// The local path, as this machine opens it.
    pub local: String,
}

/// Why a track a rule covers is not in a write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SkipReason {
    /// No file at the mapped path: a write must not make a track missing.
    NoFile,
    /// A cloud-shared track keeps the cloud's path.
    CloudShared,
    /// The mapped path cannot be stored beside the library's drive mapping.
    Unstorable,
    /// The row changed since the plan was made, or is gone.
    Changed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MappedSkip {
    pub id: String,
    pub path: String,
    pub reason: SkipReason,
}

/// What a mapped-path write would do.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MappedPlan {
    pub changes: Vec<MappedChange>,
    pub skipped: Vec<MappedSkip>,
}

/// What a write did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MappedOutcome {
    pub written: Vec<String>,
    pub skipped: Vec<MappedSkip>,
}

/// Reads which tracks `rules` would repoint. `exists` says whether a file
/// is at a local path. Changes nothing.
///
/// # Errors
/// A database read failure.
pub fn plan(library: &Library, rules: &PathRules, exists: impl Fn(&Path) -> bool) -> Result<MappedPlan> {
    let mut out = MappedPlan::default();
    if rules.is_empty() {
        return Ok(out);
    }
    let drive = library.drive_mapping();
    let mut stmt = library.connection().prepare(
        "SELECT CAST(ID AS TEXT), COALESCE(FolderPath, ''), COALESCE(ContentLink, 0), COALESCE(ServiceID, 0)
         FROM djmdContent WHERE rb_local_deleted = 0 ORDER BY ID",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let (id, stored): (String, String) = (row.get(0)?, row.get(1)?);
        let (link, service): (i64, i64) = (row.get(2)?, row.get(3)?);
        let Some(local) = rules.translate(&stored) else { continue };
        let skip = |reason| MappedSkip { id: id.clone(), path: stored.clone(), reason };
        if link & SPECIAL_PATH_LINKS != 0 || service != 0 {
            out.skipped.push(skip(SkipReason::CloudShared));
            continue;
        }
        if !exists(Path::new(&local)) {
            out.skipped.push(skip(SkipReason::NoFile));
            continue;
        }
        let Ok(after) = stored_file_path(Path::new(&local), drive.as_ref()).map(|p| crate::write::rekordbox_folder_path(&p)) else {
            out.skipped.push(skip(SkipReason::Unstorable));
            continue;
        };
        if after != stored {
            out.changes.push(MappedChange { id, before: stored, after, local });
        }
    }
    Ok(out)
}

impl Writer {
    /// Replaces the stored paths of `changes` in one transaction.
    ///
    /// Each row is checked inside the transaction: it must still hold the
    /// path the plan read, be an ordinary track, and its file must still be
    /// there. Rows that fail are skipped and named, the rest are written;
    /// when nothing is written nothing changes. The returned relocation
    /// puts the written links back for Undo.
    ///
    /// # Errors
    /// [`crate::DbError::WriteRefused`] when rekordbox is running (nothing
    /// is written), or a database failure (the transaction rolls back).
    pub fn write_mapped_paths(&mut self, changes: &[MappedChange]) -> Result<(Changed, TrackRelocation, MappedOutcome)> {
        self.prepare()?;
        let tx = self.library.connection_mut().transaction_with_behavior(TransactionBehavior::Immediate)?;
        let usn = next_usn(&tx)?;
        let stamp = rbl_core::time::now();
        let mut outcome = MappedOutcome::default();
        let mut links = Vec::with_capacity(changes.len());
        let mut rows = 0;
        for change in changes {
            let skip = |reason| MappedSkip { id: change.id.clone(), path: change.before.clone(), reason };
            let Some(before) = link_of(&tx, &change.id)? else {
                outcome.skipped.push(skip(SkipReason::Changed));
                continue;
            };
            let unchanged = matches!(&before.folder, rusqlite::types::Value::Text(now) if *now == change.before);
            if !unchanged {
                outcome.skipped.push(skip(SkipReason::Changed));
                continue;
            }
            let special: bool = tx.query_row(
                "SELECT (COALESCE(ContentLink, 0) & ?2) != 0 OR COALESCE(ServiceID, 0) != 0 FROM djmdContent WHERE ID = ?1",
                params![change.id, SPECIAL_PATH_LINKS],
                |r| r.get(0),
            )?;
            if special {
                outcome.skipped.push(skip(SkipReason::CloudShared));
                continue;
            }
            let local = Path::new(&change.local);
            if !local.is_file() {
                outcome.skipped.push(skip(SkipReason::NoFile));
                continue;
            }
            // The name stays as it was; the file's number follows the file.
            let mut after = before.clone();
            after.folder = rusqlite::types::Value::Text(change.after.clone());
            after.file_id = rusqlite::types::Value::Text(crate::file_id::column(local));
            rows += write_link(&tx, &change.id, &before, &after, usn, &stamp)?;
            links.push(TrackLink { content: change.id.clone(), before, after, ppth: Vec::new() });
            outcome.written.push(change.id.clone());
        }
        if links.is_empty() {
            // Dropping the transaction rolls it back; the counter never moved.
            return Ok((Changed { rows: 0, usn }, TrackRelocation::default(), outcome));
        }
        set_counter(&tx, usn)?;
        tx.commit()?;
        Ok((Changed { rows, usn }, TrackRelocation { links, ..TrackRelocation::default() }, outcome))
    }
}
