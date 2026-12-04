//! #466 storage: a stick that has had tracks removed holds what a stick
//! synced with only the remaining tracks holds, and a repeat sync adds nothing.
#![allow(clippy::pedantic, clippy::unwrap_used)]

mod common;

use rbl_export::{export_with_options, ExportOptions, SourcePlaylist, SourceTrack, SyncSource};
use std::{collections::BTreeMap, fs, path::Path};

fn inventory(root: &Path) -> BTreeMap<String, u64> {
    let mut found = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if common::is_os_metadata(&entry.file_name()) { continue; }
            if path.is_dir() { pending.push(path); continue; }
            found.insert(path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"), entry.metadata().unwrap().len());
        }
    }
    found
}

struct Library { _dir: tempfile::TempDir, tracks: Vec<SourceTrack> }

fn library() -> Library {
    let dir = tempfile::tempdir().unwrap();
    let covers: Vec<_> = (0..3u8).map(|n| {
        let d = dir.path().join(format!("cover{n}"));
        fs::create_dir(&d).unwrap();
        for (file, size) in [("artwork.jpg", 320), ("artwork_s.jpg", 80), ("artwork_m.jpg", 240)] {
            image::RgbImage::from_fn(size, size, |x, y| image::Rgb([n * 80, (x % 251) as u8, (y % 241) as u8])).save(d.join(file)).unwrap();
        }
        d.join("artwork.jpg")
    }).collect();
    let tracks = (1..=4u64).map(|id| {
        let audio = dir.path().join(format!("T{id}.mp3"));
        fs::write(&audio, vec![id as u8; 20_000 + id as usize]).unwrap();
        SourceTrack {
            id, source_path: audio, title: format!("T{id}"), artwork: Some(covers[(id as usize - 1) % 3].clone()),
            analysis: vec![
                ("DAT".into(), rbl_anlz::AnlzBuilder::new().path("/fixture.mp3").finish()),
                ("EXT".into(), rbl_anlz::AnlzBuilder::new().path("/fixture.mp3").finish()),
            ],
            ..Default::default()
        }
    }).collect();
    Library { _dir: dir, tracks }
}

fn sync(root: &Path, library: &Library, picked: &[usize]) {
    let tracks: Vec<SourceTrack> = picked.iter().map(|&i| library.tracks[i].clone()).collect();
    let playlist = [SourcePlaylist { id: 7, name: "P".into(), track_indices: (0..tracks.len()).collect(), ..Default::default() }];
    let sync = SyncSource { db_id: 466, ..Default::default() };
    let options = ExportOptions { sync: Some(&sync), ..Default::default() };
    let report = export_with_options(root, &tracks, &playlist, &[], &options, &mut |_| {}).unwrap();
    assert!(report.verified);
}

fn total(files: &BTreeMap<String, u64>) -> u64 { files.values().sum() }

#[test]
fn a_repeat_sync_adds_no_files_and_no_bytes() {
    let library = library();
    let stick = common::stick();
    sync(stick.path(), &library, &[0, 1, 2, 3]);
    let first = inventory(stick.path());
    sync(stick.path(), &library, &[0, 1, 2, 3]);
    let second = inventory(stick.path());
    let names = |m: &BTreeMap<String, u64>| m.keys().cloned().collect::<Vec<_>>();
    assert_eq!(names(&first), names(&second));
    assert_eq!(total(&first), total(&second));
}

#[test]
fn removing_tracks_leaves_what_a_fresh_sync_of_the_rest_holds() {
    let library = library();
    let grown = common::stick();
    sync(grown.path(), &library, &[0, 1, 2, 3]);
    sync(grown.path(), &library, &[0, 1]);
    let fresh = common::stick();
    sync(fresh.path(), &library, &[0, 1]);
    let (grown, fresh) = (inventory(grown.path()), inventory(fresh.path()));
    assert_eq!(total(&grown), total(&fresh), "the shrunk stick holds the same bytes as a fresh one");
    let extra: Vec<_> = grown.keys().filter(|name| !fresh.contains_key(*name)).collect();
    assert!(extra.is_empty(), "files only the shrunk stick holds: {extra:?}");
}

#[test]
fn the_space_preview_matches_what_a_sync_writes() {
    let library = library();
    let stick = common::stick();
    let tracks: Vec<SourceTrack> = library.tracks.clone();
    let playlist = [SourcePlaylist { id: 7, name: "P".into(), track_indices: (0..tracks.len()).collect(), ..Default::default() }];
    let sync = SyncSource { db_id: 466, ..Default::default() };
    let options = ExportOptions { sync: Some(&sync), ..Default::default() };
    let plan = rbl_export::plan::preview(stick.path(), &tracks, &playlist, &[], &options).unwrap();
    sync_all(stick.path(), &library);
    let written = i64::try_from(total(&inventory(stick.path()))).unwrap();
    assert!(plan.net_additional_bytes >= written, "an estimate must not under-count");
    assert!(plan.net_additional_bytes <= written + written / 2 + 262_144, "an estimate must not double the real size");
}

fn sync_all(root: &Path, library: &Library) { sync(root, library, &[0, 1, 2, 3]); }
