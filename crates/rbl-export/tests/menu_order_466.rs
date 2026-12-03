//! #466: the category order and the column RBXport's DJ System pane saves
//! reach a player in both databases.
//!
//! The matrix: a fresh export and a fresh `create_library`, each read back
//! from `exportLibrary.db` and from `export.pdb`; then a resync with other
//! defaults, which must leave a stick's own browse settings alone (the pane
//! says its choices are defaults for new libraries). Disposable fixtures only.
#![allow(clippy::pedantic, clippy::unwrap_used)]

use std::path::Path;

use rbl_onelibrary::settings::StickSettings;

// menuItem ids, as the `menuItem` table numbers them.
const ARTIST: i64 = 2;
const ALBUM: i64 = 3;
const TRACK: i64 = 4;
const BPM: i64 = 5;
const KEY: i64 = 11;
const PLAYLIST: i64 = 17;
const HISTORY: i64 = 19;
const SEARCH: i64 = 20;
const COMMENTS: i64 = 21;
const DATE_ADDED: i64 = 22;
const FOLDER: i64 = 24;
const MATCHING: i64 = 27;

/// The order the issue reports saving in RBXport.
const REPORTED: [i64; 10] = [PLAYLIST, BPM, ARTIST, ALBUM, TRACK, SEARCH, KEY, HISTORY, DATE_ADDED, FOLDER];

fn reported() -> StickSettings {
    let mut settings = StickSettings { sub_column: Some(ARTIST), ..StickSettings::default() };
    for slot in &mut settings.categories {
        match REPORTED.iter().position(|item| *item == slot.menu_item) {
            Some(at) => { slot.visible = true; slot.seq = at as i64 + 1; }
            None => { slot.visible = false; slot.seq = 0; }
        }
    }
    settings
}

fn stick() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("PIONEER")).unwrap();
    dir
}

fn track(source: &Path) -> rbl_export::SourceTrack {
    let audio = source.join("track.mp3");
    std::fs::write(&audio, b"disposable audio bytes").unwrap();
    rbl_export::SourceTrack { id: 1, source_path: audio, title: "Track".into(), ..Default::default() }
}

/// Active category menu items in the order a player lists them, from `export.pdb`.
fn pdb_categories(root: &Path) -> Vec<i64> {
    let bytes = std::fs::read(root.join("PIONEER/rekordbox/export.pdb")).unwrap();
    let pdb = rbl_pdb::Pdb::parse(&bytes).unwrap();
    let mut active: Vec<(u16, i64)> = pdb.rows(pdb.table(rbl_pdb::PageType::Categories).unwrap()).iter()
        .map(|row| &bytes[row.offset..row.offset + 8])
        .filter(|row| row[5] & 1 == 0)
        .map(|row| (u16::from_le_bytes([row[6], row[7]]), i64::from(u16::from_le_bytes([row[0], row[1]]))))
        .collect();
    active.sort_unstable();
    active.into_iter().map(|(_, item)| item).collect()
}

/// The menu item flagged as the column in `export.pdb`'s sorts.
fn pdb_columns(root: &Path) -> Vec<i64> {
    let bytes = std::fs::read(root.join("PIONEER/rekordbox/export.pdb")).unwrap();
    let pdb = rbl_pdb::Pdb::parse(&bytes).unwrap();
    pdb.rows(pdb.table(rbl_pdb::PageType::Sorts).unwrap()).iter()
        .map(|row| &bytes[row.offset..row.offset + 8])
        .filter(|row| row[4] & 2 != 0)
        .map(|row| i64::from(u16::from_le_bytes([row[0], row[1]])))
        .collect()
}

fn one_library(root: &Path) -> (Vec<i64>, Option<i64>) {
    let settings = StickSettings::read(&root.join("PIONEER/rekordbox/exportLibrary.db")).unwrap();
    let mut active: Vec<_> = settings.categories.iter().filter(|c| c.visible).collect();
    active.sort_by_key(|c| c.seq);
    (active.iter().map(|c| c.menu_item).collect(), settings.sub_column)
}

fn assert_reported(root: &Path) {
    assert_eq!(one_library(root), (REPORTED.to_vec(), Some(ARTIST)), "exportLibrary.db");
    assert_eq!(pdb_categories(root), REPORTED.to_vec(), "export.pdb categories");
    assert_eq!(pdb_columns(root), vec![ARTIST], "export.pdb column");
    // Nothing the pane left out is on the player's list, MATCHING included.
    assert!(!pdb_categories(root).contains(&MATCHING));
    assert!(!pdb_columns(root).contains(&COMMENTS));
}

#[test]
fn a_fresh_export_gives_both_libraries_the_reported_order_and_column() {
    let source = tempfile::tempdir().unwrap();
    let dest = stick();
    rbl_export::export_with(dest.path(), &[track(source.path())], &[], Some(&reported())).unwrap();
    assert_reported(dest.path());
}

#[test]
fn a_fresh_create_library_gives_both_libraries_the_reported_order_and_column() {
    let dest = stick();
    assert!(rbl_export::create_library(dest.path(), Some(&reported()), &[], None).unwrap());
    assert_reported(dest.path());
    // The first sync onto that stick carries them as they are.
    let source = tempfile::tempdir().unwrap();
    rbl_export::export_with(dest.path(), &[track(source.path())], &[], None).unwrap();
    assert_reported(dest.path());
}

#[test]
fn a_resync_with_other_defaults_leaves_the_sticks_own_order_and_column() {
    let source = tempfile::tempdir().unwrap();
    let dest = stick();
    let tracks = [track(source.path())];
    rbl_export::export_with(dest.path(), &tracks, &[], Some(&reported())).unwrap();
    // The reference rows (Artist first, MATCHING on, no column) do not replace them.
    rbl_export::export_with(dest.path(), &tracks, &[], Some(&StickSettings::default())).unwrap();
    assert_reported(dest.path());
    rbl_export::export_with(dest.path(), &tracks, &[], None).unwrap();
    assert_reported(dest.path());
}

#[test]
fn the_reference_rows_are_what_a_player_shows_when_no_order_was_given() {
    // The issue's player list (Artist, Album, Track, Key, Playlist, History,
    // Matching, Folder, Date Added) is the reference order less SEARCH, which
    // a player does not list: a stick that never took the pane's order.
    let source = tempfile::tempdir().unwrap();
    let dest = stick();
    rbl_export::export_with(dest.path(), &[track(source.path())], &[], None).unwrap();
    let shown: Vec<i64> = pdb_categories(dest.path()).into_iter().filter(|item| *item != SEARCH).collect();
    assert_eq!(shown, vec![ARTIST, ALBUM, TRACK, KEY, PLAYLIST, HISTORY, MATCHING, FOLDER, DATE_ADDED]);
    assert_eq!(one_library(dest.path()).1, None);
}
