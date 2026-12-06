//! Writing mapped paths back into a library (issue #1057), on a disposable
//! fixture. Nothing here can reach an installed library.
#![allow(clippy::pedantic, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use rbl_db::fixture::{self, track_id, Shape};
use rbl_db::path_map::{PathRule, PathRules};
use rbl_db::write::mapped_paths::{plan, MappedChange, SkipReason};
use rbl_db::write::Writer;
use rusqlite::params;

struct Fixture {
    dir: tempfile::TempDir,
    writer: Writer,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let location = fixture::build(dir.path(), Shape { tracks: 4, ..Shape::default() }).expect("build the fixture");
    let writer = Writer::open(location, dir.path().join("backups")).expect("open for writing");
    Fixture { dir, writer }
}

impl Fixture {
    fn conn(&self) -> &rusqlite::Connection {
        self.writer.library().connection()
    }

    fn folder(&self, n: usize) -> String {
        self.conn().query_row("SELECT FolderPath FROM djmdContent WHERE ID = ?1", [track_id(n)], |r| r.get(0)).unwrap()
    }

    fn set_folder(&self, n: usize, path: &str) {
        self.conn().execute("UPDATE djmdContent SET FolderPath = ?1 WHERE ID = ?2", params![path, track_id(n)]).unwrap();
    }

    /// A real file under the fixture's own "local music" folder.
    fn local_file(&self, relative: &str) -> std::path::PathBuf {
        let path = self.dir.path().join("local").join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"RIFF").unwrap();
        path
    }

    fn rules(&self) -> PathRules {
        let target = self.dir.path().join("local").to_string_lossy().replace('\\', "/");
        PathRules::new(&[PathRule { source: "E:/Music".into(), target }]).unwrap()
    }

    fn snapshot(&self) -> Vec<(String, String, i64)> {
        let mut stmt = self.conn().prepare("SELECT ID, FolderPath, rb_local_usn FROM djmdContent ORDER BY ID").unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect()
    }
}

#[test]
fn the_plan_names_changes_and_skips_and_writes_nothing() {
    let f = fixture();
    f.local_file("a.wav");
    f.set_folder(0, "E:/Music/a.wav"); // there once mapped
    f.set_folder(1, "E:/Music/gone.wav"); // no file there
    f.set_folder(2, "D:/Other/c.wav"); // no rule covers it
    f.set_folder(3, "E:/Music/cloud.wav");
    f.conn().execute("UPDATE djmdContent SET ContentLink = ?1 WHERE ID = ?2", params![rbl_db::track_path::CLOUD_SHARED, track_id(3)]).unwrap();
    let before = f.snapshot();

    let planned = plan(f.writer.library(), &f.rules(), |p| p.is_file()).unwrap();

    assert_eq!(planned.changes.len(), 1);
    assert_eq!(planned.changes[0].id, track_id(0));
    assert_eq!(planned.changes[0].before, "E:/Music/a.wav");
    assert!(planned.changes[0].local.ends_with("/local/a.wav"), "{:?}", planned.changes[0]);
    let skipped: Vec<_> = planned.skipped.iter().map(|s| (s.id.clone(), s.reason)).collect();
    assert_eq!(skipped, [(track_id(1), SkipReason::NoFile), (track_id(3), SkipReason::CloudShared)]);
    assert_eq!(f.snapshot(), before, "planning is a read");
    assert!(plan(f.writer.library(), &PathRules::default(), |_| true).unwrap().changes.is_empty());
}

#[test]
fn a_write_replaces_the_stored_path_once_and_undo_and_redo_restore_it() {
    let mut f = fixture();
    let file = f.local_file("Techno/a.wav");
    f.set_folder(0, "E:/Music/Techno/a.wav");
    let name: String = f.conn().query_row("SELECT FileNameL FROM djmdContent WHERE ID = ?1", [track_id(0)], |r| r.get(0)).unwrap();
    let planned = plan(f.writer.library(), &f.rules(), |p| p.is_file()).unwrap();

    let (changed, relocation, outcome) = f.writer.write_mapped_paths(&planned.changes).unwrap();

    assert_eq!(outcome.written, [track_id(0)]);
    assert!(outcome.skipped.is_empty());
    assert_eq!(changed.rows, 1);
    assert_eq!(relocation.len(), 1);
    assert_eq!(f.folder(0), planned.changes[0].after);
    assert_eq!(std::path::PathBuf::from(f.writer.library().real_folder_path(&f.folder(0))), file);
    let kept: String = f.conn().query_row("SELECT FileNameL FROM djmdContent WHERE ID = ?1", [track_id(0)], |r| r.get(0)).unwrap();
    assert_eq!(kept, name, "the name stays");
    let id: String = f.conn().query_row("SELECT rb_file_id FROM djmdContent WHERE ID = ?1", [track_id(0)], |r| r.get(0)).unwrap();
    assert_eq!(id, rbl_db::file_id::column(&file));

    f.writer.undo_relocation(&relocation).unwrap();
    assert_eq!(f.folder(0), "E:/Music/Techno/a.wav");
    f.writer.redo_relocation(&relocation).unwrap();
    assert_eq!(f.folder(0), planned.changes[0].after);
    // A second plan finds nothing left to change.
    assert!(plan(f.writer.library(), &f.rules(), |p| p.is_file()).unwrap().changes.is_empty());
}

#[test]
fn a_row_that_changed_since_the_plan_is_skipped_not_overwritten() {
    let mut f = fixture();
    f.local_file("a.wav");
    f.local_file("b.wav");
    f.set_folder(0, "E:/Music/a.wav");
    f.set_folder(1, "E:/Music/b.wav");
    let planned = plan(f.writer.library(), &f.rules(), |p| p.is_file()).unwrap();
    assert_eq!(planned.changes.len(), 2);
    // Someone relocated track 1 after the preview.
    f.set_folder(1, "F:/Elsewhere/b.wav");

    let (_, relocation, outcome) = f.writer.write_mapped_paths(&planned.changes).unwrap();

    assert_eq!(outcome.written, [track_id(0)], "the rest is still written");
    assert_eq!(outcome.skipped.len(), 1);
    assert_eq!((outcome.skipped[0].id.clone(), outcome.skipped[0].reason), (track_id(1), SkipReason::Changed));
    assert_eq!(f.folder(1), "F:/Elsewhere/b.wav");
    assert_eq!(relocation.len(), 1);
}

#[test]
fn a_file_that_vanished_or_a_cloud_row_is_refused_at_write_time() {
    let mut f = fixture();
    let a = f.local_file("a.wav");
    f.local_file("c.wav");
    f.set_folder(0, "E:/Music/a.wav");
    f.set_folder(1, "E:/Music/c.wav");
    let planned = plan(f.writer.library(), &f.rules(), |p| p.is_file()).unwrap();
    std::fs::remove_file(&a).unwrap();
    f.conn().execute("UPDATE djmdContent SET ServiceID = 2 WHERE ID = ?1", [track_id(1)]).unwrap();
    let before = f.snapshot();

    let (changed, relocation, outcome) = f.writer.write_mapped_paths(&planned.changes).unwrap();

    assert!(outcome.written.is_empty());
    let reasons: Vec<_> = outcome.skipped.iter().map(|s| s.reason).collect();
    assert_eq!(reasons, [SkipReason::NoFile, SkipReason::CloudShared]);
    assert_eq!(changed.rows, 0);
    assert!(relocation.is_empty());
    assert_eq!(f.snapshot(), before, "a write that writes nothing changes nothing, not even the counter");
}

#[test]
fn nothing_is_written_for_an_empty_change_list() {
    let mut f = fixture();
    let before = f.snapshot();
    let (_, relocation, outcome) = f.writer.write_mapped_paths(&[]).unwrap();
    assert!(relocation.is_empty() && outcome.written.is_empty() && outcome.skipped.is_empty());
    assert_eq!(f.snapshot(), before);
    let unknown = MappedChange { id: "no-such-track".into(), before: "x".into(), after: "y".into(), local: "z".into() };
    let (_, _, outcome) = f.writer.write_mapped_paths(&[unknown]).unwrap();
    assert_eq!(outcome.skipped[0].reason, SkipReason::Changed);
}
