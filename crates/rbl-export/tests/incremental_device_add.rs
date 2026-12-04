//! #823: adding a track to a stick that already holds many must cost the new
//! track, not the whole drive, and must leave every existing track, rating,
//! playlist and analysis reference as it was. Disposable fixtures only.
#![allow(clippy::pedantic, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::Path;

use rbl_export::device_library::{self, Format};
use rbl_export::{export, ExportOptions, SourcePlaylist, SourceTrack, SyncSource};

const EXISTING: u64 = 12;
const SIZE: usize = 2048;

fn track(path: &Path, id: u64, rating: u8) -> SourceTrack {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, vec![id as u8; SIZE]).unwrap();
    SourceTrack {
        id,
        source_path: path.to_owned(),
        title: format!("Track {id}"),
        artist: "Artist".into(),
        album: "Single".into(),
        bpm_x100: 12_800,
        duration_sec: 300,
        rating,
        date_added: "2026-10-08".into(),
        analysis: vec![
            ("DAT".into(), rbl_anlz::AnlzBuilder::new().path("/x.mp3").finish()),
            ("EXT".into(), rbl_anlz::AnlzBuilder::new().path("/x.mp3").finish()),
        ],
        ..SourceTrack::default()
    }
}

/// A stick holding `EXISTING` in-place tracks, and the id of its playlist.
fn stick_with_tracks() -> (tempfile::TempDir, u32) {
    let dest = common::stick();
    let tracks: Vec<_> = (1..=EXISTING)
        .map(|id| track(&dest.path().join(format!("Music/{id}.mp3")), id, (id % 6) as u8))
        .collect();
    let lists = vec![SourcePlaylist { name: "Set".into(), track_indices: (0..tracks.len()).collect(), ..Default::default() }];
    export(dest.path(), &tracks, &lists).unwrap();
    let library = device_library::read(dest.path(), Format::DeviceLibrary).unwrap();
    let id = library.nodes.iter().find(|n| n.name == "Set").unwrap().id;
    (dest, id)
}

fn add_one(dest: &Path, playlist: u32) -> rbl_export::ExportReport { add_named(dest, playlist, "new") }
fn add_named(dest: &Path, playlist: u32, name: &str) -> rbl_export::ExportReport {
    let fresh = track(&dest.join(format!("Music/{name}.mp3")), 0, 0);
    rbl_export::add_in_place_to_playlist(dest, Format::DeviceLibrary, playlist, &[fresh]).unwrap()
}

fn analysis_files(dest: &Path) -> std::collections::BTreeMap<String, (Vec<u8>, std::time::SystemTime)> {
    fn walk(dir: &Path, out: &mut std::collections::BTreeMap<String, (Vec<u8>, std::time::SystemTime)>, root: &Path) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out, root);
            } else if path.file_name().is_some_and(|n| n.to_string_lossy().starts_with("ANLZ")) {
                let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
                out.insert(path.strip_prefix(root).unwrap().to_string_lossy().into_owned(), (std::fs::read(&path).unwrap(), modified));
            }
        }
    }
    let mut out = std::collections::BTreeMap::new();
    walk(&dest.join("PIONEER/USBANLZ"), &mut out, dest);
    out
}

#[test]
fn the_first_add_leaves_the_analysis_files_the_stick_already_holds_alone() {
    let (dest, playlist) = stick_with_tracks();
    let before = analysis_files(dest.path());
    assert_eq!(before.len() as u64, EXISTING * 2);
    let report = add_one(dest.path(), playlist);
    // Only the added track's DAT and EXT are written.
    assert_eq!(report.analysis_files, 2);
    assert_eq!(report.metrics.audio_bytes_read, 0);
    let after = analysis_files(dest.path());
    for (path, held) in &before {
        assert_eq!(after.get(path), Some(held), "{path} was rewritten");
    }
    assert_eq!(after.len(), before.len() + 2);
}

#[test]
fn a_later_add_reads_the_analysis_of_the_added_track_only() {
    let (dest, playlist) = stick_with_tracks();
    add_named(dest.path(), playlist, "first");
    let second = add_named(dest.path(), playlist, "second");
    assert_eq!(second.analysis_files, 2);
    assert_eq!(second.metrics.audio_bytes_read, 0);
    // The added track's DAT and EXT, each far smaller than the 4 KiB bound;
    // it was 14 tracks' worth before.
    let added = 2 * 4096;
    assert!(second.metrics.analysis_bytes_read <= added, "read {} analysis bytes", second.metrics.analysis_bytes_read);
    let third = add_named(dest.path(), playlist, "third");
    assert!(third.metrics.analysis_bytes_read <= added, "read {} analysis bytes", third.metrics.analysis_bytes_read);
}

#[test]
fn adding_a_track_keeps_every_existing_track_rating_and_playlist() {
    let (dest, playlist) = stick_with_tracks();
    let read = |format| device_library::read(dest.path(), format).unwrap();
    let before = [read(Format::DeviceLibrary), read(Format::OneLibrary)];
    assert!(before[0].tracks.iter().any(|t| t.rating > 0));
    add_one(dest.path(), playlist);
    add_named(dest.path(), playlist, "again");
    let after = [read(Format::DeviceLibrary), read(Format::OneLibrary)];
    for (before, after) in before.iter().zip(&after) {
        for held in &before.tracks {
            let now = after.tracks.iter().find(|t| t.id == held.id).unwrap_or_else(|| panic!("track {} lost", held.id));
            assert_eq!((now.rating, &now.title, &now.path, &now.analysis_path), (held.rating, &held.title, &held.path, &held.analysis_path));
        }
        let held = &before.node(playlist).unwrap().tracks;
        let now = &after.node(playlist).unwrap().tracks;
        assert_eq!(&now[..held.len()], held.as_slice(), "the playlist's own order changed");
        assert_eq!(now.len(), held.len() + 2);
    }
    assert!(rbl_export::verify(dest.path()).unwrap().is_ok());
}

#[test]
fn a_missing_companion_file_does_not_drop_the_track_or_its_analysis_reference() {
    let (dest, playlist) = stick_with_tracks();
    let library = device_library::read(dest.path(), Format::DeviceLibrary).unwrap();
    let held = library.tracks.iter().find(|t| t.title == "Track 3").unwrap().clone();
    let dat = dest.path().join(held.analysis_path.trim_start_matches('/'));
    std::fs::remove_file(rbl_anlz::sibling(&dat, "EXT")).unwrap();
    let dat_bytes = std::fs::read(&dat).unwrap();
    add_one(dest.path(), playlist);
    for format in [Format::DeviceLibrary, Format::OneLibrary] {
        let after = device_library::read(dest.path(), format).unwrap();
        let now = after.tracks.iter().find(|t| t.id == held.id).expect("the track stays");
        assert_eq!((&now.path, &now.analysis_path, now.rating), (&held.path, &held.analysis_path, held.rating));
        assert!(after.node(playlist).unwrap().tracks.contains(&held.id));
    }
    assert_eq!(std::fs::read(&dat).unwrap(), dat_bytes);
}

#[test]
fn a_plan_for_an_unchanged_selection_does_not_count_the_audio_the_stick_holds() {
    let source = tempfile::tempdir().unwrap();
    let dest = common::stick();
    let big = 8 * 1024 * 1024;
    let tracks: Vec<_> = (1..=3_u64)
        .map(|id| {
            let mut t = track(&source.path().join(format!("{id}.mp3")), id, 0);
            std::fs::write(&t.source_path, vec![id as u8; big]).unwrap();
            t.analysis.clear();
            t
        })
        .collect();
    let lists = vec![SourcePlaylist { name: "Set".into(), track_indices: vec![0, 1, 2], ..Default::default() }];
    let sync = SyncSource { db_id: 123, ..Default::default() };
    let options = ExportOptions { sync: Some(&sync), ..Default::default() };
    rbl_export::export_with_options(dest.path(), &tracks, &lists, &[], &options, &mut |_| {}).unwrap();

    let plan = rbl_export::plan::preview(dest.path(), &tracks, &lists, &[], &options).unwrap();
    assert_eq!(plan.estimate.copy_bytes, 0);
    assert_eq!(plan.estimate.reuse_bytes, 3 * big as u64);
    assert!(plan.peak_bytes < big as u64, "peak {} counts audio the stick already holds", plan.peak_bytes);
}
