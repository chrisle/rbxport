//! Keeps `SyncCore` level with the playlists and player history RBXport
//! publishes to both player catalogs of a migrated rekordbox 7.3 stick.
//!
//! rekordbox 7.3 treats a row that both player catalogs add, but that
//! `SyncCore` lacks, as two additions.
//!
//! - A playlist RBXport added came back as `RBX-Gamma` and `RBX-Gamma (1)` in
//!   all three catalogs [OBS 7.3.0.0379, phase 14 round 3]. With `SyncCore`'s
//!   `playlist` and `playlist_content` rows set to `OneLibrary`'s by this
//!   export, rekordbox showed RBXport's tree as written and changed no playlist
//!   row, through launch, opening the tree, quit and a second unchanged pass
//!   [OBS, phase 15 rounds 9 to 12]. Those rounds covered adding, renaming,
//!   moving, reordering and deleting playlists and folders, deleting a folder
//!   with its playlist, deleting and re-adding a name, and adding, removing and
//!   reordering occurrences, including of a new track.
//! - A session an XDJ-AZ 1.30 recorded in `OneLibrary` only, mirrored to
//!   `export.pdb` by an RBXport export, came back as `HISTORY 001` and
//!   `HISTORY 001 (1)` in all three catalogs [OBS, phase 15 cases H2]. Left to
//!   rekordbox alone, the same session reached both other catalogs once
//!   [OBS, phase 15 case H1]. With `SyncCore`'s `history` and
//!   `history_content` rows set to `OneLibrary`'s by this export, rekordbox
//!   kept the one session [OBS, phase 15 cases H3]. A play appended to a
//!   session all three catalogs held reached the other catalogs once when
//!   rekordbox merged it alone [OBS, phase 15 case Ap1], and with RBXport's
//!   export writing it to `SyncCore` too [OBS, phase 15 cases Ap3].
//!
//! Track rows stay as they are: rekordbox merged matching track edits from
//! both catalogs without duplicates [OBS, phase 15 round 5].
//!
//! `SyncCore` is advanced only from the states those cases started from: the
//! device in sync, or differing only in player history that the export
//! settles, with `SyncCore`'s playlist rows equal to `OneLibrary`'s. Any other
//! difference may be a player's change rekordbox has yet to see, so `SyncCore`
//! then stays byte for byte as it was. So does a change no case exercised: a
//! playlist row that is neither a plain playlist nor a folder, a playlist image
//! `SyncCore` lacks, an edit to a session `SyncCore` already holds other than
//! plays after its last one, a history folder, or a play of a track
//! `SyncCore` holds under another id.

use std::path::Path;

use rbl_onelibrary::sync_core::{self, TableRows, HISTORY_TABLES, PLAYLIST_TABLES};
use rusqlite::types::Value;

use crate::catalogs::{CatalogDifference, CatalogState};
use crate::{snapshot, ExportError, Result};

/// The file name of the `SyncCore` catalog.
pub(crate) const SYNC_CORE: &str = "exportSyncCore.db";

/// Stages an advanced `SyncCore` beside the staged `OneLibrary` when the
/// published playlists or player history differ from the device's agreed
/// ones. Returns whether it did; the caller then publishes it and removes the
/// device's `SyncCore` WAL and SHM in the same transaction.
pub(crate) fn stage(destination: &Path, device_dir: &Path, staged_dir: &Path) -> Result<bool> {
    let device_sync = device_dir.join(SYNC_CORE);
    if !device_sync.try_exists()? {
        return Ok(false);
    }
    let report = crate::catalogs::inspect(destination);
    let history_pending = match report.state {
        CatalogState::InSync => false,
        CatalogState::PendingDifferences
            if !report.differences.is_empty()
                && report.differences.iter().all(|difference| {
                    matches!(difference, CatalogDifference::PlayerHistory | CatalogDifference::SyncCoreHistory)
                }) =>
        {
            true
        }
        _ => return Ok(false),
    };
    let staged_one = rbl_onelibrary::ExportLibrary::open_read_only(&staged_dir.join("exportLibrary.db"))
        .map_err(ExportError::one_library_read)?;
    let tables = match advanced_tables(device_dir, staged_one.connection(), history_pending) {
        Ok(tables) => tables,
        Err(error) => {
            // An unreadable or foreign SyncCore is left exactly as it is.
            tracing::warn!(%error, "SyncCore left unchanged: its rows could not be compared");
            return Ok(false);
        }
    };
    if tables.is_empty() {
        return Ok(false);
    }
    let target = staged_dir.join(SYNC_CORE);
    let wal = device_sync.with_extension("db-wal");
    std::fs::copy(&device_sync, &target)?;
    if wal.try_exists()? {
        std::fs::copy(&wal, target.with_extension("db-wal"))?;
    }
    sync_core::replace_tables(&target, staged_one.connection(), &tables).map_err(ExportError::one_library_read)?;
    // Read back through a private copy: opening the staged WAL-mode file in
    // place would make SQLite create sidecars there, and they would publish.
    let written = snapshot::open_catalog_copy(&target)?;
    for table in &tables {
        let wanted = sync_core::table_rows(staged_one.connection(), table).map_err(ExportError::one_library_read)?;
        let got = sync_core::table_rows(written.database().connection(), table).map_err(ExportError::one_library_read)?;
        if wanted != got {
            return Err(ExportError::Conflict("The staged SyncCore rows did not read back. Nothing was changed.".into()));
        }
    }
    for suffix in ["db-wal", "db-shm", "db-journal"] {
        if target.with_extension(suffix).try_exists()? {
            return Err(ExportError::Conflict("The staged SyncCore catalog kept a companion file. Nothing was changed.".into()));
        }
    }
    Ok(true)
}

/// The `SyncCore` tables this export may set to the staged `OneLibrary`'s,
/// or none. With player history pending, nothing advances unless the export
/// settles that history too.
fn advanced_tables(device_dir: &Path, staged: &rusqlite::Connection, history_pending: bool) -> Result<Vec<&'static str>> {
    let one = snapshot::open_catalog_copy(&device_dir.join("exportLibrary.db"))?;
    let sync = snapshot::open_catalog_copy(&device_dir.join(SYNC_CORE))?;
    let (one, sync) = (one.database().connection(), sync.database().connection());
    let read = |db: &rusqlite::Connection, table: &str| sync_core::table_rows(db, table).map_err(ExportError::one_library_read);
    for table in PLAYLIST_TABLES {
        if read(one, table)? != read(sync, table)? {
            return Ok(Vec::new());
        }
    }
    let history = history_advances(sync, staged, &read)?;
    if history_pending && !history {
        return Ok(Vec::new());
    }
    let mut tables = Vec::new();
    if playlists_advance(sync, staged, &read)? {
        tables.extend(PLAYLIST_TABLES);
    }
    if history {
        tables.extend(HISTORY_TABLES);
    }
    Ok(tables)
}

/// Whether the export changes `SyncCore`'s playlists in a way the rounds
/// verified: only plain playlists (attribute 0) and folders (1), with every
/// playlist image the export names already the same in `SyncCore`.
fn playlists_advance(
    sync: &rusqlite::Connection,
    staged: &rusqlite::Connection,
    read: &impl Fn(&rusqlite::Connection, &str) -> Result<TableRows>,
) -> Result<bool> {
    let mut changes = false;
    for table in PLAYLIST_TABLES {
        changes |= read(staged, table)? != read(sync, table)?;
    }
    if !changes {
        return Ok(false);
    }
    let before = read(sync, "playlist")?;
    let after = read(staged, "playlist")?;
    let attribute = column(&after, "attribute")?;
    let verified_kind = |row: &Vec<Value>| matches!(row.get(attribute), Some(Value::Integer(0 | 1)));
    let mut edited_rows = after.rows.iter().filter(|row| !before.rows.contains(row))
        .chain(before.rows.iter().filter(|row| !after.rows.contains(row)));
    if before.columns != after.columns || !edited_rows.all(verified_kind) {
        return Ok(false);
    }
    let mut images = staged.prepare("SELECT DISTINCT image_id FROM playlist WHERE image_id IS NOT NULL AND image_id<>0")
        .map_err(conflict)?;
    let ids = images.query_map([], |r| r.get::<_, i64>(0)).map_err(conflict)?
        .collect::<rusqlite::Result<Vec<_>>>().map_err(conflict)?;
    for id in ids {
        // A cover SyncCore does not know yet has no verified write: leave
        // SyncCore as it is [UNKNOWN: rekordbox with a dangling image].
        let image = |db: &rusqlite::Connection| text(db, "SELECT path FROM image WHERE image_id=?1", id);
        if image(staged)? != image(sync)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether the export only adds to `SyncCore`'s history, as the cases
/// verified: every session and play `SyncCore` holds stays exactly as it is,
/// each added session is a plain top-level one, a play added to a session
/// `SyncCore` holds comes after its last play, and each added play names a
/// track `SyncCore` holds under the same id and path.
fn history_advances(
    sync: &rusqlite::Connection,
    staged: &rusqlite::Connection,
    read: &impl Fn(&rusqlite::Connection, &str) -> Result<TableRows>,
) -> Result<bool> {
    let (before, after) = (read(sync, "history")?, read(staged, "history")?);
    let (plays_before, plays_after) = (read(sync, "history_content")?, read(staged, "history_content")?);
    if before.columns != after.columns || plays_before.columns != plays_after.columns {
        return Ok(false);
    }
    if before == after && plays_before == plays_after {
        return Ok(false);
    }
    if !before.rows.iter().all(|row| after.rows.contains(row)) || !plays_before.rows.iter().all(|row| plays_after.rows.contains(row)) {
        return Ok(false);
    }
    let (id, attribute, parent) = (column(&after, "history_id")?, column(&after, "attribute")?, column(&after, "history_id_parent")?);
    let known: Vec<&Value> = before.rows.iter().filter_map(|row| row.get(id)).collect();
    for row in after.rows.iter().filter(|row| !before.rows.contains(row)) {
        let plain = matches!(row.get(attribute), Some(Value::Integer(0))) && matches!(row.get(parent), Some(Value::Integer(0)));
        if !plain || row.get(id).is_none_or(|value| known.contains(&value)) {
            return Ok(false);
        }
    }
    let (session, content, position) = (
        column(&plays_after, "history_id")?,
        column(&plays_after, "content_id")?,
        column(&plays_after, "sequenceNo")?,
    );
    let last_position = |id: &Value| plays_before.rows.iter()
        .filter(|row| row.get(session) == Some(id))
        .filter_map(|row| match row.get(position) { Some(Value::Integer(n)) => Some(*n), _ => None })
        .max();
    for play in plays_after.rows.iter().filter(|row| !plays_before.rows.contains(row)) {
        let Some(id) = play.get(session) else { return Ok(false) };
        // A play in a session SyncCore holds must come after its last play.
        if known.contains(&id) {
            let after_last = match (play.get(position), last_position(id)) {
                (Some(Value::Integer(n)), Some(last)) => *n > last,
                _ => false,
            };
            if !after_last {
                return Ok(false);
            }
        }
        let Some(Value::Integer(track)) = play.get(content) else { return Ok(false) };
        let path = |db: &rusqlite::Connection| text(db, "SELECT path FROM content WHERE content_id=?1", *track);
        let staged_path = path(staged)?;
        if staged_path.is_none() || staged_path != path(sync)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn column(rows: &TableRows, name: &str) -> Result<usize> {
    rows.columns.iter().position(|c| c == name)
        .ok_or_else(|| ExportError::Conflict(format!("A OneLibrary table has no {name} column.")))
}

fn text(db: &rusqlite::Connection, sql: &str, id: i64) -> Result<Option<String>> {
    use rusqlite::OptionalExtension;
    db.query_row(sql, [id], |r| r.get(0)).optional().map_err(conflict)
}

#[allow(clippy::needless_pass_by_value)]
fn conflict(error: rusqlite::Error) -> ExportError {
    ExportError::Conflict(error.to_string())
}
