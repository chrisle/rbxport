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

fn assert_read_failure(error: &ExportError) {
    assert!(matches!(error, ExportError::OneLibraryRead(_)), "{error:?}");
    let text = error.to_string();
    assert!(text.starts_with("could not read exportLibrary.db"), "{text}");
    assert!(!text.contains("write"), "a read must not be reported as a write: {text}");
}

#[test]
fn the_device_library_reader_reports_an_unreadable_catalog_as_a_read() {
    let root = stick_with("UPDATE content SET title=x'ff00fe'");
    let before = tree(root.path());
    let error = rbl_export::device_library::read(root.path(), rbl_export::device_library::Format::OneLibrary).err().unwrap();
    assert_read_failure(&error);
    assert_eq!(tree(root.path()), before, "the device is untouched");
}

#[test]
fn the_colour_name_reader_reports_an_unreadable_catalog_as_a_read() {
    let root = stick_with("UPDATE color SET name=x'ff00fe'");
    let before = tree(root.path());
    let error = rbl_export::device_library::color_names_without_recovery(root.path(), rbl_export::device_library::Format::OneLibrary).err().unwrap();
    assert_read_failure(&error);
    assert_eq!(tree(root.path()), before);
}

#[test]
fn an_in_place_add_reads_the_catalog_as_a_read_and_leaves_the_device_unchanged() {
    let root = stick_with("UPDATE content SET title=x'ff00fe'");
    let before = tree(root.path());
    let error = rbl_export::add_in_place_to_playlist(root.path(), rbl_export::device_library::Format::OneLibrary, 1, &[]).err().unwrap();
    assert_read_failure(&error);
    assert_eq!(tree(root.path()), before);
}

#[test]
fn an_in_place_add_names_a_catalog_without_a_property_row_incomplete() {
    let root = stick_with("DELETE FROM property");
    let before = tree(root.path());
    let text = rbl_export::add_in_place_to_playlist(root.path(), rbl_export::device_library::Format::OneLibrary, 1, &[]).err().unwrap().to_string();
    assert!(text.contains("incomplete") && text.contains("property"), "{text}");
    assert!(!text.contains("could not write") && !text.contains("no rows"), "{text}");
    assert_eq!(tree(root.path()), before);
}

#[test]
fn the_database_read_back_reports_an_unreadable_catalog_as_a_read() {
    let root = stick_with("UPDATE content SET title=x'ff00fe'");
    let before = tree(root.path());
    let error = rbl_export::verify_databases(root.path()).err().unwrap();
    assert_read_failure(&error);
    assert_eq!(tree(root.path()), before);
}
