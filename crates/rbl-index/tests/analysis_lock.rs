#![allow(clippy::unwrap_used)]
//! The Analysis Lock is bit 0x80 of `djmdContent.Analysed` (issue #1192). The
//! index keeps it beside the 0/1 analysed mark, which it must not disturb.
use rbl_db::{fixture, Library, OpenMode};
use rbl_index::{analysed_byte, ANALYSIS_LOCK};

#[test]
fn the_lock_bit_is_kept_and_the_other_analysis_bits_only_mean_analysed() {
    assert_eq!(analysed_byte(0), 0);
    assert_eq!(analysed_byte(105), 1, "analysed, unlocked");
    assert_eq!(analysed_byte(0x69 | 0x80), 1 | ANALYSIS_LOCK, "analysed, locked");
    assert_eq!(analysed_byte(128), 1 | ANALYSIS_LOCK, "locked alone still counts as analysed");
    assert_eq!(analysed_byte(1), 1);
}

fn set_analysed(location: &rbl_db::LibraryLocation, index: usize, value: i64) {
    let writer = rbl_db::write::Writer::open(location.clone(), location.share_root.join("../backups")).unwrap();
    writer
        .library()
        .connection()
        .execute("UPDATE djmdContent SET Analysed = ?1 WHERE ID = ?2", rusqlite::params![value, fixture::track_id(index)])
        .unwrap();
}

fn row(index: &rbl_index::Library, i: usize) -> usize {
    let id: u64 = fixture::track_id(i).parse().unwrap();
    index.ids.iter().position(|x| *x == id).unwrap()
}

#[test]
fn load_and_metadata_reload_read_the_lock_and_keep_the_analysed_mark() {
    let root = tempfile::tempdir().unwrap();
    let location = fixture::build(root.path(), fixture::Shape::default()).unwrap();
    set_analysed(&location, 0, 0x69 | 0x80);
    set_analysed(&location, 1, 105);
    set_analysed(&location, 2, 0);

    let db = Library::open(location.clone(), OpenMode::ReadOnly).unwrap();
    let (mut index, _) = rbl_index::load(&db).unwrap();
    drop(db);
    let (locked, plain, unanalysed) = (row(&index, 0), row(&index, 1), row(&index, 2));
    assert!(index.analysis_locked(locked));
    assert_eq!(index.analysed_mark(locked), 1, "the lock does not change the analysed mark");
    assert!(!index.analysis_locked(plain));
    assert_eq!(index.analysed_mark(plain), 1);
    assert!(!index.analysis_locked(unanalysed));
    assert_eq!(index.analysed_mark(unanalysed), 0);

    // A toggle, as `set_analysis_lock` writes it: only bit 0x80 changes.
    set_analysed(&location, 0, 105);
    set_analysed(&location, 1, 0x69 | 0x80);
    set_analysed(&location, 2, 128);
    let db = Library::open(location, OpenMode::ReadOnly).unwrap();
    let ids: Vec<String> = (0..3).map(fixture::track_id).collect();
    rbl_index::reload_metadata(&db, &mut index, &ids).unwrap();
    assert!(!index.analysis_locked(locked));
    assert_eq!(index.analysed_mark(locked), 1);
    assert!(index.analysis_locked(plain));
    assert_eq!(index.analysed_mark(plain), 1);
    assert!(index.analysis_locked(unanalysed));
    assert_eq!(index.analysed_mark(unanalysed), 1, "a locked track is not offered as unanalysed");
    assert!(index.unanalysed_rows(0).all(|r| r as usize != unanalysed));
}
