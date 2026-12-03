//! A catalog that cannot be read is reported as unreadable, not as a failed
//! write, and a catalog with no `property` row is named as incomplete (#232).
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod common;
use rbl_export::{export, snapshot::Snapshot, ExportError, SourcePlaylist, SourceTrack};
use std::path::Path;

fn stick_with(change: &str) -> tempfile::TempDir {
    let source = tempfile::tempdir().unwrap();
    let audio = source.path().join("a.mp3");
    std::fs::write(&audio, [3; 128]).unwrap();
    let tracks = vec![SourceTrack { id: 1, source_path: audio, title: "T".into(), ..Default::default() }];
    let lists = vec![SourcePlaylist { id: 1, name: "P".into(), track_indices: vec![0], ..Default::default() }];
    let root = common::stick();
    export(root.path(), &tracks, &lists).unwrap();
    edit(root.path(), change);
    root
}

fn edit(root: &Path, sql: &str) {
    let conn = rbl_onelibrary::playlists::open_read_write(&root.join("PIONEER/rekordbox/exportLibrary.db")).unwrap();
    conn.execute_batch(sql).unwrap();
}

fn tree(root: &Path) -> Vec<u8> {
    std::fs::read(root.join("PIONEER/rekordbox/exportLibrary.db")).unwrap()
}

#[test]
fn an_unreadable_value_is_a_read_failure_that_names_the_column_read() {
    let root = stick_with("UPDATE content SET title=x'ff00fe'");
    let before = tree(root.path());
    let error = Snapshot::read(root.path()).err().unwrap();
    assert!(matches!(error, ExportError::OneLibraryRead(_)), "{error:?}");
    let text = error.to_string();
    assert!(text.starts_with("could not read exportLibrary.db"), "{text}");
    assert!(!text.contains("write"), "a read must not be reported as a write: {text}");
    assert_eq!(tree(root.path()), before, "the device is untouched");
}

#[test]
fn a_catalog_without_a_property_row_is_named_incomplete_and_left_unchanged() {
    let root = stick_with("DELETE FROM property");
    let before = tree(root.path());
    let text = Snapshot::read(root.path()).err().unwrap().to_string();
    assert!(text.contains("property"), "{text}");
    assert!(text.contains("incomplete"), "{text}");
    assert!(!text.contains("Query returned no rows"), "{text}");
    assert!(!text.contains("could not write"), "{text}");
    assert_eq!(tree(root.path()), before);
}
