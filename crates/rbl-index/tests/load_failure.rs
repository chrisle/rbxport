//! A library that will not index says which step failed, and looking at why
//! changes nothing on disk (issue #529).
//!
//! Every database here is a generated fixture in a tempdir; the SHA-256 of the
//! master and its `-wal` is compared before and after each open, load and
//! diagnosis. The `-shm` is SQLite's own scratch index, rebuilt on any open of
//! a WAL database, so it is reported but not part of the byte-identity check.
//! Nothing here says anything about a Windows external drive.
#![allow(clippy::pedantic, clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::path::{Path, PathBuf};

use rbl_db::fixture::{self, Shape, FIXTURE_PASSPHRASE};
use rbl_db::{Library as Db, LibraryLocation, OpenMode};
use sha2::{Digest, Sha256};

fn sha(path: &Path) -> Option<String> {
    std::fs::read(path).ok().map(|b| format!("{:x}", Sha256::digest(b)))
}

fn side(master: &Path, suffix: &str) -> PathBuf {
    let mut name = master.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// A fixture with `tracks` tracks in WAL mode and an uncheckpointed WAL, as
/// `(master bytes, wal bytes)` captured while the writer was still open.
fn wal_pair(tracks: usize) -> (Vec<u8>, Vec<u8>) {
    let dir = tempfile::tempdir().unwrap();
    let location = fixture::build(dir.path(), Shape { tracks, ..Shape::default() }).unwrap();
    let conn = rusqlite::Connection::open(&location.master_db).unwrap();
    rbl_db::cipher::ready().unwrap();
    conn.pragma_update(None, "cipher", "sqlcipher").unwrap();
    conn.pragma_update(None, "legacy", 4).unwrap();
    conn.pragma_update(None, "key", FIXTURE_PASSPHRASE).unwrap();
    conn.pragma_update(None, "journal_mode", "WAL").unwrap();
    conn.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
    conn.execute("UPDATE djmdContent SET Title = Title || ' (wal)'", []).unwrap();
    let master = std::fs::read(&location.master_db).unwrap();
    let wal = std::fs::read(side(&location.master_db, "-wal")).unwrap();
    assert!(!wal.is_empty(), "the fixture must hold an uncheckpointed WAL");
    (master, wal)
}

struct Placed {
    _dir: tempfile::TempDir,
    location: LibraryLocation,
}

fn place(master: &[u8], wal: Option<&[u8]>) -> Placed {
    let dir = tempfile::tempdir().unwrap();
    let location = fixture::build(dir.path(), Shape::default()).unwrap();
    std::fs::write(&location.master_db, master).unwrap();
    let wal_path = side(&location.master_db, "-wal");
    let _ = std::fs::remove_file(&wal_path);
    let _ = std::fs::remove_file(side(&location.master_db, "-shm"));
    if let Some(wal) = wal {
        std::fs::write(&wal_path, wal).unwrap();
    }
    Placed { _dir: dir, location }
}

struct Seen {
    result: Result<(), rbl_index::LoadError>,
    report: Option<String>,
}

/// Opens read-only, loads, and (on failure only) diagnoses; asserts the master
/// and WAL bytes did not move.
fn load_and_diagnose(placed: &Placed) -> Seen {
    let master = &placed.location.master_db;
    let wal = side(master, "-wal");
    let before = (sha(master), sha(&wal));
    let db = Db::open(placed.location.clone(), OpenMode::ReadOnly).expect("opens read-only");
    let result = rbl_index::load_staged(&db, None).map(|_| ());
    let report = result.is_err().then(|| db.failure_report().to_string());
    drop(db);
    assert_eq!((sha(master), sha(&wal)), before, "master and WAL bytes must be unchanged");
    Seen { result, report }
}

#[test]
fn healthy_control_without_wal_indexes() {
    let dir = tempfile::tempdir().unwrap();
    let location = fixture::build(dir.path(), Shape::default()).unwrap();
    let seen = load_and_diagnose(&Placed { _dir: dir, location });
    seen.result.expect("a healthy library indexes");
    assert!(seen.report.is_none(), "no diagnosis runs on success");
}

#[test]
fn matching_wal_indexes_and_leaves_bytes_alone() {
    let (master, wal) = wal_pair(40);
    let placed = place(&master, Some(&wal));
    load_and_diagnose(&placed).result.expect("a matching WAL reads");
}

#[test]
fn mismatched_wal_fails_to_open_naming_its_stage_and_leaves_bytes_alone() {
    let (master, _) = wal_pair(40);
    let (_, other_wal) = wal_pair(7);
    let placed = place(&master, Some(&other_wal));
    let master_path = &placed.location.master_db;
    let wal = side(master_path, "-wal");
    let before = (sha(master_path), sha(&wal));
    let error = Db::open(placed.location.clone(), OpenMode::ReadOnly)
        .err()
        .expect("a WAL from another library must not open");
    let stage = Db::open_stage(&error);
    assert_eq!(stage, "unlocking the database and reading its schema");
    let shown = error.to_string();
    assert!(shown.contains("database disk image is malformed"), "SQLite's text is kept: {shown}");
    assert!(!shown.contains("wrong passphrase"), "a malformed image is not a key problem: {shown}");
    let report = rbl_db::diagnose::unopened_report(master_path).to_string();
    assert!(report.contains(&format!("-wal {} bytes", other_wal.len())), "{report}");
    assert!(report.contains("-shm "), "{report}");
    assert_eq!((sha(master_path), sha(&wal)), before, "master and WAL bytes must be unchanged");
    eprintln!("stage={stage} error={shown} report={report}");
}

#[test]
fn a_failing_read_after_open_names_its_load_stage_and_is_diagnosed_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let location = fixture::build(dir.path(), Shape::default()).unwrap();
    {
        // Disposable fixture: take a table the index reads out from under it.
        let conn = rusqlite::Connection::open(&location.master_db).unwrap();
        rbl_db::cipher::ready().unwrap();
        conn.pragma_update(None, "cipher", "sqlcipher").unwrap();
        conn.pragma_update(None, "legacy", 4).unwrap();
        conn.pragma_update(None, "key", FIXTURE_PASSPHRASE).unwrap();
        conn.execute("DROP TABLE djmdCue", []).unwrap();
    }
    let seen = load_and_diagnose(&Placed { _dir: dir, location });
    let error = seen.result.expect_err("a missing table must not index");
    let shown = error.to_string();
    assert!(shown.starts_with(&format!("while {}: ", error.stage)), "{shown}");
    assert!(shown.ends_with(&error.source.to_string()), "SQLite's own text is kept: {shown}");
    assert_eq!(error.stage, "reading cues (djmdCue)");
    let report = seen.report.expect("a failure is diagnosed");
    assert!(report.contains("-wal absent") && report.contains("-shm absent"), "{report}");
    assert!(report.contains("quick_check: ok"), "{report}");
}

#[test]
fn quick_check_summary_is_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let location = fixture::build(dir.path(), Shape::default()).unwrap();
    let db = Db::open(location, OpenMode::ReadOnly).unwrap();
    assert_eq!(rbl_db::diagnose::bounded_quick_check(db.connection()), "ok");
}
