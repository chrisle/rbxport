//! `exportLibrary.db` — the Device Library Plus / `OneLibrary` database.
//!
//! Keep it consistent with the legacy `export.pdb` library when exporting
//! both formats. It also carries master-library identities for round trips.
//!
//! Encrypted with `SQLCipher` 4 under a passphrase that is the same on every
//! stick (see [`key`]), because any machine has to be able to read it.

pub mod build;
pub mod content;
pub mod key;
pub mod playlists;
pub mod settings;
pub mod sync_core;

use std::{collections::BTreeMap, fmt, path::Path};

use rusqlite::{Connection, OpenFlags};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("could not derive the passphrase: {0}")]
    Key(#[from] key::KeyError),
    #[error("{0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("could not open {path}: {source}")]
    Open { path: String, source: rusqlite::Error },
    #[error("{0} already exists; an export is never written over one")]
    Exists(String),
    #[error("{0}")]
    Schema(String),
}

pub type Result<T> = std::result::Result<T, Error>;

/// Applies the cipher settings a rekordbox database needs, in the order it
/// needs them: the cipher and the legacy mode before the key, or the key is
/// interpreted under the wrong parameters and the first read fails.
pub(crate) fn unlock(conn: &Connection, passphrase: &str) -> Result<()> {
    sqlcipher_ready()?;
    conn.pragma_update(None, "cipher", "sqlcipher")?;
    conn.pragma_update(None, "legacy", 4)?;
    conn.pragma_update(None, "key", passphrase)?;
    Ok(())
}

/// Returns once `SQLCipher`'s process-wide setup has finished.
///
/// `sqlite3_initialize` marks SQLite initialized before it runs `SQLCipher`'s
/// own setup, so a connection keyed on another thread in that window fails
/// with "An error occurred with PRAGMA key or rekey" (bundled `SQLCipher`
/// 4.14.0). Keying a throwaway in-memory database until it succeeds waits
/// that setup out; after the first success it is one atomic load.
fn sqlcipher_ready() -> Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    static READY: AtomicBool = AtomicBool::new(false);
    if READY.load(Ordering::Acquire) {
        return Ok(());
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let probe = Connection::open_in_memory()?;
        match probe.pragma_update(None, "key", "ready") {
            Ok(()) => {
                READY.store(true, Ordering::Release);
                return Ok(());
            }
            Err(error) if Instant::now() >= deadline => return Err(error.into()),
            Err(_) => std::thread::sleep(Duration::from_millis(1)),
        }
    }
}

/// An open `exportLibrary.db`.
#[derive(Debug)]
pub struct ExportLibrary {
    conn: Connection,
}

impl ExportLibrary {
    /// Opens one read-only.
    pub fn open_read_only(path: &Path) -> Result<Self> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|source| Error::Open { path: path.display().to_string(), source })?;
        unlock(&conn, &key::passphrase()?)?;
        // The first real read is what proves the passphrase.
        conn.query_row("SELECT COUNT(*) FROM sqlite_master", [], |r| r.get::<_, i64>(0))?;
        Ok(Self { conn })
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    /// Table names, sorted.
    pub fn tables(&self) -> Result<Vec<String>> {
        table_names(&self.conn)
    }

    /// The `CREATE TABLE` statement for one table.
    pub fn schema_of(&self, table: &str) -> Result<Option<String>> {
        let sql = self
            .conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?1",
                [table],
                |r| r.get::<_, String>(0),
            )
            .ok();
        Ok(sql)
    }

    /// How this database's tables and columns differ from the schema
    /// RBXport writes ([`build::DB_VERSION`]); empty when they are identical.
    ///
    /// Each entry names one table that is missing or unexpected, or one
    /// table whose column names, declared types, or storage kinds differ.
    /// Table and column order is ignored.
    pub fn schema_differences(&self) -> Result<Vec<String>> {
        let reference = Connection::open_in_memory()?;
        for statement in build::SCHEMA {
            reference.execute(statement, [])?;
        }
        let mut expected = table_columns(&reference)?;
        let found = table_columns(&self.conn)?;
        // rekordbox 7.3 adds exactly two ordinary columns to `property`; that
        // one layout is as known as the canonical one. Any other change stays
        // a difference.
        if found.get("property") == Some(&extended_property_columns(&reference)?) {
            expected.insert("property".to_owned(), extended_property_columns(&reference)?);
        }
        let describe = |columns: &[Column]| columns.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ");
        let mut out = Vec::new();
        for (table, columns) in &expected {
            match found.get(table) {
                None => out.push(format!("missing table {table}")),
                Some(have) if have != columns => out.push(format!(
                    "table {table} has columns ({}) but expected ({})",
                    describe(have),
                    describe(columns)
                )),
                Some(_) => {}
            }
        }
        out.extend(found.keys().filter(|t| !expected.contains_key(*t)).map(|t| format!("unexpected table {t}")));
        Ok(out)
    }

    /// Which of the two known `property` layouts this database has.
    pub fn property_layout(&self) -> Result<PropertyLayout> {
        property_layout(&self.conn)
    }

    /// Rows in a table.
    pub fn count(&self, table: &str) -> Result<i64> {
        // The name comes from `tables()`, i.e. from the database itself, but it
        // is still interpolated, so quote it rather than trust it.
        let sql = format!("SELECT COUNT(*) FROM \"{}\"", table.replace('"', "\"\""));
        Ok(self.conn.query_row(&sql, [], |r| r.get(0))?)
    }
}

/// The `property` table layouts RBXport recognises.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PropertyLayout {
    /// The six columns of [`build::SCHEMA`].
    Canonical,
    /// rekordbox 7.3: the canonical six plus ordinary `appName` and
    /// `appVersion` varchar columns.
    Extended,
    /// Anything else, which the schema guard reports.
    Other,
}

/// The `property` columns of the rekordbox 7.3 layout, derived from the
/// canonical table in `reference` plus the two added columns.
fn extended_property_columns(reference: &Connection) -> Result<Vec<Column>> {
    let mut columns = table_columns(reference)?.remove("property").unwrap_or_default();
    for name in ["appName", "appVersion"] {
        columns.push(Column { name: name.to_owned(), declared_type: "varchar".to_owned(), hidden: 0 });
    }
    columns.sort();
    Ok(columns)
}

/// Classifies the `property` table of `conn` by its exact columns.
pub(crate) fn property_layout(conn: &Connection) -> Result<PropertyLayout> {
    let reference = Connection::open_in_memory()?;
    for statement in build::SCHEMA {
        reference.execute(statement, [])?;
    }
    let canonical = table_columns(&reference)?.remove("property");
    let found = table_columns(conn)?.remove("property");
    Ok(if found.is_none() {
        PropertyLayout::Other
    } else if found == canonical {
        PropertyLayout::Canonical
    } else if found == Some(extended_property_columns(&reference)?) {
        PropertyLayout::Extended
    } else {
        PropertyLayout::Other
    })
}

fn table_names(conn: &Connection) -> Result<Vec<String>> {
    // GLOB treats the underscore literally, so sqliteExtras is a user table.
    let mut tables = conn.prepare(
        "SELECT name FROM main.sqlite_master
         WHERE type = 'table' AND lower(name) NOT GLOB 'sqlite_*'
         ORDER BY name",
    )?;
    let names = tables.query_map([], |row| row.get(0))?.collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(names)
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Column {
    name: String,
    declared_type: String,
    hidden: i64,
}

impl fmt::Display for Column {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.name, self.declared_type)?;
        match self.hidden {
            0 => Ok(()),
            1 => f.write_str(" (hidden)"),
            2 => f.write_str(" (virtual generated)"),
            3 => f.write_str(" (stored generated)"),
            kind => write!(f, " (column kind {kind})"),
        }
    }
}

fn table_columns(conn: &Connection) -> Result<BTreeMap<String, Vec<Column>>> {
    let mut info = conn.prepare("SELECT name, type, hidden FROM pragma_table_xinfo(?1, 'main')")?;
    let mut out = BTreeMap::new();
    for name in table_names(conn)? {
        let mut columns = info
            .query_map([&name], |row| Ok(Column {
                name: row.get(0)?,
                declared_type: row.get::<_, String>(1)?.to_lowercase(),
                hidden: row.get(2)?,
            }))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        columns.sort();
        out.insert(name, columns);
    }
    Ok(out)
}

/// Use durable rollback journals for files consumed without WAL support.
fn durable_writes(conn: &Connection) -> Result<()> {
    conn.pragma_update(None, "synchronous", "EXTRA")?;
    conn.pragma_update(None, "fullfsync", true)?;
    conn.pragma_update(None, "checkpoint_fullfsync", true)?;
    let mode: String = conn.query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("delete") {
        return Err(Error::Sqlite(rusqlite::Error::InvalidQuery));
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod schema_guard_tests {
    use super::*;

    fn reference() -> ExportLibrary {
        let conn = Connection::open_in_memory().unwrap();
        for statement in build::SCHEMA {
            conn.execute(statement, []).unwrap();
        }
        ExportLibrary { conn }
    }

    #[test]
    fn schema_guard_flags_user_tables_with_sqlite_in_their_name() {
        let db = reference();
        db.conn.execute_batch("CREATE TABLE sqliteExtras(value TEXT);").unwrap();
        assert_eq!(db.schema_differences().unwrap(), ["unexpected table sqliteExtras"]);
        assert!(db.tables().unwrap().iter().any(|table| table == "sqliteExtras"));
    }

    #[test]
    fn schema_guard_flags_added_generated_columns() {
        let db = reference();
        db.conn.execute_batch(
            "DROP TABLE artist;
             CREATE TABLE artist(
                 artist_id INTEGER PRIMARY KEY,
                 name VARCHAR,
                 nameForSearch VARCHAR,
                 virtualName VARCHAR GENERATED ALWAYS AS (name) VIRTUAL,
                 storedName VARCHAR GENERATED ALWAYS AS (name) STORED
             );",
        ).unwrap();
        let differences = db.schema_differences().unwrap();
        assert!(matches!(differences.as_slice(), [difference] if difference.contains("table artist") &&
            difference.contains("virtualName varchar (virtual generated)") &&
            difference.contains("storedName varchar (stored generated)")), "{differences:?}");
    }

    #[test]
    fn schema_guard_flags_a_generated_replacement_of_an_ordinary_column() {
        let db = reference();
        db.conn.execute_batch(
            "DROP TABLE artist;
             CREATE TABLE artist(
                 artist_id INTEGER PRIMARY KEY,
                 name VARCHAR,
                 nameForSearch VARCHAR GENERATED ALWAYS AS (name) VIRTUAL
             );",
        ).unwrap();
        let differences = db.schema_differences().unwrap();
        assert!(matches!(differences.as_slice(), [difference] if difference.contains("table artist") &&
            difference.contains("nameForSearch varchar (virtual generated)") &&
            difference.ends_with("expected (artist_id integer, name varchar, nameForSearch varchar)")), "{differences:?}");
    }

    fn extended() -> ExportLibrary {
        let db = reference();
        db.conn.execute_batch("ALTER TABLE property ADD COLUMN appName varchar; ALTER TABLE property ADD COLUMN appVersion varchar;").unwrap();
        db
    }

    #[test]
    fn schema_guard_accepts_rekordbox_7_3_property_columns() {
        let db = extended();
        assert_eq!(db.schema_differences().unwrap(), [] as [std::string::String; 0]);
        assert_eq!(db.property_layout().unwrap(), PropertyLayout::Extended);
        assert_eq!(reference().property_layout().unwrap(), PropertyLayout::Canonical);
    }

    #[test]
    fn schema_guard_rejects_partial_or_mistyped_rekordbox_7_3_property_columns() {
        for sql in [
            "ALTER TABLE property ADD COLUMN appName varchar",
            "ALTER TABLE property ADD COLUMN appVersion varchar",
            "ALTER TABLE property ADD COLUMN appName integer; ALTER TABLE property ADD COLUMN appVersion varchar",
            "ALTER TABLE property ADD COLUMN appName varchar; ALTER TABLE property ADD COLUMN appVersion text",
            "ALTER TABLE property ADD COLUMN appName varchar; ALTER TABLE property ADD COLUMN appVersion varchar; ALTER TABLE property ADD COLUMN extra varchar",
            "ALTER TABLE property ADD COLUMN appName varchar; ALTER TABLE property ADD COLUMN appVersion varchar GENERATED ALWAYS AS (appName) VIRTUAL",
            "ALTER TABLE property ADD COLUMN appName varchar GENERATED ALWAYS AS (deviceName) STORED; ALTER TABLE property ADD COLUMN appVersion varchar",
        ] {
            let db = reference();
            db.conn.execute_batch(sql).unwrap();
            let differences = db.schema_differences().unwrap();
            assert!(matches!(differences.as_slice(), [d] if d.contains("table property")), "{sql}: {differences:?}");
            assert_eq!(db.property_layout().unwrap(), PropertyLayout::Other, "{sql}");
        }
    }

    #[test]
    fn schema_guard_accepts_known_layout_with_sqlite_internal_statistics() {
        let db = reference();
        assert_eq!(db.schema_differences().unwrap(), [] as [std::string::String; 0]);
        db.conn.execute_batch("CREATE INDEX artist_by_name ON artist(name); ANALYZE;").unwrap();
        assert!(db.schema_of("sqlite_stat1").unwrap().is_some());
        assert_eq!(db.schema_differences().unwrap(), [] as [std::string::String; 0]);
        assert!(!db.tables().unwrap().iter().any(|table| table == "sqlite_stat1"));
    }
}
