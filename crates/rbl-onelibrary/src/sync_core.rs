//! `exportSyncCore.db`, the state rekordbox 7.3 last saw both player catalogs
//! agree on. It has `exportLibrary.db`'s schema and cipher, and after a clean
//! quit rekordbox leaves its rows identical to `OneLibrary`'s [OBS 7.3.0.0379,
//! phase 14].

use std::path::Path;

use rusqlite::{types::Value, Connection, OpenFlags};

use crate::{key, unlock, Error, Result};

/// The playlist tree and its entries.
pub const PLAYLIST_TABLES: [&str; 2] = ["playlist", "playlist_content"];

/// Player history sessions and their plays.
pub const HISTORY_TABLES: [&str; 2] = ["history", "history_content"];

/// A table's column names and every row, in a stable order.
#[derive(Debug, Clone, PartialEq)]
pub struct TableRows {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
}

/// Reads every row of `table`, ordered by all of its columns.
pub fn table_rows(db: &Connection, table: &str) -> Result<TableRows> {
    let quoted = quote(table);
    let columns: Vec<String> = db
        .prepare(&format!("SELECT * FROM {quoted} LIMIT 0"))?
        .column_names()
        .into_iter()
        .map(str::to_owned)
        .collect();
    let order = (1..=columns.len()).map(|i| i.to_string()).collect::<Vec<_>>().join(",");
    let order = if order.is_empty() { String::new() } else { format!(" ORDER BY {order}") };
    let mut stmt = db.prepare(&format!("SELECT * FROM {quoted}{order}"))?;
    let width = columns.len();
    let rows = stmt
        .query_map([], |row| (0..width).map(|i| row.get::<_, Value>(i)).collect::<rusqlite::Result<Vec<_>>>())?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(TableRows { columns, rows })
}

/// Replaces `tables` in the `SyncCore` catalog at `target` with `source`'s rows
/// and folds every change into the main file, leaving no WAL behind. The
/// journal mode stays the one rekordbox chose. `target` must be a private
/// copy: this writes it.
pub fn replace_tables(target: &Path, source: &Connection, tables: &[&str]) -> Result<()> {
    let conn = Connection::open_with_flags(target, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .map_err(|source| Error::Open { path: target.display().to_string(), source })?;
    unlock(&conn, &key::passphrase()?)?;
    conn.pragma_update(None, "synchronous", "FULL")?;
    let tx = conn.unchecked_transaction()?;
    for table in tables {
        let wanted = table_rows(source, table)?;
        let present = table_rows(&tx, table)?;
        if wanted.columns != present.columns {
            return Err(Error::Schema(format!("{table} has different columns in SyncCore")));
        }
        let quoted = quote(table);
        let names = wanted.columns.iter().map(|c| quote(c)).collect::<Vec<_>>().join(",");
        let slots = vec!["?"; wanted.columns.len()].join(",");
        tx.execute(&format!("DELETE FROM {quoted}"), [])?;
        let mut insert = tx.prepare(&format!("INSERT INTO {quoted} ({names}) VALUES ({slots})"))?;
        for row in &wanted.rows {
            insert.execute(rusqlite::params_from_iter(row))?;
        }
    }
    tx.commit()?;
    let mode: String = conn.query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
    if mode.eq_ignore_ascii_case("wal") {
        let (busy, _, _): (i64, i64, i64) =
            conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        if busy != 0 {
            return Err(Error::Schema("SyncCore copy could not be checkpointed".into()));
        }
    }
    let check: String = conn.query_row("PRAGMA quick_check", [], |row| row.get(0))?;
    if check != "ok" {
        return Err(Error::Schema(format!("SyncCore copy failed its check: {check}")));
    }
    drop(conn);
    Ok(())
}

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}
