//! Read-only facts about a library that failed to load.
//!
//! Everything here runs on a connection that is already open read-only, plus
//! `metadata` on the sidecar files. Nothing opens the database for writing,
//! checkpoints, deletes or repairs: the point is to say what was seen, not to
//! change it.

use std::path::{Path, PathBuf};

use rusqlite::Connection;

/// The most `quick_check` result lines kept, and the longest each may be.
const MAX_LINES: usize = 5;
const MAX_LINE_CHARS: usize = 200;

/// A `-wal` or `-shm` file beside the master database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sidecar {
    pub path: PathBuf,
    /// `None` when the file does not exist (or could not be inspected).
    pub bytes: Option<u64>,
}

/// What was observed after a failed load.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailureReport {
    pub master_bytes: Option<u64>,
    pub wal: Sidecar,
    pub shm: Sidecar,
    /// `quick_check` output, bounded, or the error it raised.
    pub quick_check: String,
}

impl std::fmt::Display for FailureReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let size = |b: Option<u64>| b.map_or_else(|| "absent".to_string(), |b| format!("{b} bytes"));
        write!(
            f,
            "master.db {}; -wal {}; -shm {}; quick_check: {}",
            size(self.master_bytes),
            size(self.wal.bytes),
            size(self.shm.bytes),
            self.quick_check
        )
    }
}

fn sidecar(master: &Path, suffix: &str) -> Sidecar {
    let mut name = master.as_os_str().to_os_string();
    name.push(suffix);
    let path = PathBuf::from(name);
    let bytes = std::fs::metadata(&path).ok().map(|m| m.len());
    Sidecar { path, bytes }
}

/// Runs `PRAGMA quick_check` and keeps a bounded summary of its answer.
pub fn bounded_quick_check(conn: &Connection) -> String {
    let run = || -> rusqlite::Result<Vec<String>> {
        let mut stmt = conn.prepare("PRAGMA quick_check")?;
        let mut rows = stmt.query([])?;
        let mut lines = Vec::new();
        let mut extra = 0usize;
        while let Some(row) = rows.next()? {
            if lines.len() < MAX_LINES {
                let line: String = row.get(0)?;
                lines.push(line.chars().take(MAX_LINE_CHARS).collect());
            } else {
                extra += 1;
            }
        }
        if extra > 0 {
            lines.push(format!("(+{extra} more)"));
        }
        Ok(lines)
    };
    match run() {
        Ok(lines) if lines.is_empty() => "no result".to_string(),
        Ok(lines) => lines.join(" | "),
        Err(e) => format!("failed: {}", e.to_string().chars().take(MAX_LINE_CHARS).collect::<String>()),
    }
}

/// Gathers the report for `master` using its already-open read-only `conn`.
pub fn failure_report(conn: &Connection, master: &Path) -> FailureReport {
    FailureReport {
        master_bytes: std::fs::metadata(master).ok().map(|m| m.len()),
        wal: sidecar(master, "-wal"),
        shm: sidecar(master, "-shm"),
        quick_check: bounded_quick_check(conn),
    }
}

impl crate::Library {
    /// [`failure_report`] for this library's own read-only connection.
    pub fn failure_report(&self) -> FailureReport {
        failure_report(self.connection(), &self.location().master_db)
    }

    /// The step of opening that an error from [`Self::open`] belongs to.
    pub fn open_stage(error: &crate::DbError) -> &'static str {
        use crate::DbError;
        match error {
            DbError::KeyDerivation(_) => "deriving the database key",
            DbError::Open(m) if m.starts_with("could not read the schema") => {
                "unlocking the database and reading its schema"
            }
            DbError::Open(_) => "opening the database file",
            DbError::Schema(_) => "checking the database schema",
            DbError::Sqlite(_) => "unlocking the database",
            _ => "opening the library",
        }
    }
}

/// What can be said about a library that did not open at all: there is no
/// connection to run `quick_check` on, so only the files' presence and sizes.
pub fn unopened_report(master: &Path) -> FailureReport {
    FailureReport {
        master_bytes: std::fs::metadata(master).ok().map(|m| m.len()),
        wal: sidecar(master, "-wal"),
        shm: sidecar(master, "-shm"),
        quick_check: "not run: the library did not open".to_string(),
    }
}
