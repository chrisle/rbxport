//! #720: a stick whose `export.pdb` records the master owner of a track while
//! the same-ID `exportLibrary.db` row records none, or only half of one, is
//! still the stick that holds that library track. A first sync that selects it
//! must tie it to the stick's row: neither import a second copy nor refuse
//! because the two catalogs describe the row differently. The rest of the
//! stick, and an unselected row the catalogs disagree on, keep their old
//! behaviour.
#![allow(
    clippy::pedantic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic
)]

mod common;

use rbl_anlz::cues::ExportCue;
use rbl_export::snapshot::Snapshot;
use rbl_export::{
    export_with_options, ExportOptions, Manifest, SourcePlaylist, SourceTrack, SyncSource,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const DB_ID: u64 = 42;
const PAGE: usize = 4096;

fn sync() -> SyncSource {
    SyncSource {
        db_id: DB_ID,
        ..Default::default()
    }
}

fn source(dir: &Path, id: u64, file: &str, title: &str, artist: &str) -> SourceTrack {
    let path = dir.join(file);
    std::fs::write(&path, format!("audio of {title}").repeat(64)).unwrap();
    SourceTrack {
        id,
        source_path: path,
        title: title.into(),
        artist: artist.into(),
        bpm_x100: 12_800,
        duration_sec: 200,
        date_added: "2026-09-06".into(),
        cues: Some(vec![ExportCue {
            kind: 1,
            time_ms: 1000,
            color_code: 46,
            comment: format!("{title} drop"),
            ..Default::default()
        }]),
        analysis: vec![(
            "DAT".into(),
            rbl_anlz::AnlzBuilder::new()
                .path(&format!("/{file}"))
                .finish(),
        )],
        ..Default::default()
    }
}

fn export_one(
    dest: &Path,
    src: &Path,
    id: u64,
    file: &str,
    title: &str,
    artist: &str,
    playlist: &str,
) {
    let tracks = [source(src, id, file, title, artist)];
    let playlists = [SourcePlaylist {
        id: 3,
        name: playlist.into(),
        track_indices: vec![0],
        ..Default::default()
    }];
    let sync = sync();
    let options = ExportOptions {
        sync: Some(&sync),
        ..Default::default()
    };
    assert!(
        export_with_options(dest, &tracks, &playlists, &[], &options, &mut |_| {})
            .unwrap()
            .verified
    );
}

fn files(root: &Path, under: &str) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(root: &Path, at: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        let Ok(entries) = std::fs::read_dir(at) else {
            return;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                out.insert(
                    path.strip_prefix(root).unwrap().to_owned(),
                    std::fs::read(&path).unwrap(),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, &root.join(under), &mut out);
    out
}

fn one_db(root: &Path) -> rusqlite::Connection {
    rbl_onelibrary::playlists::open_read_write(&root.join("PIONEER/rekordbox/exportLibrary.db"))
        .unwrap()
}

fn u4(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// Overwrites the master IDs of every track row of `export.pdb` in place.
fn set_legacy_owner(root: &Path, owner: (u32, u32)) {
    let path = root.join("PIONEER/rekordbox/export.pdb");
    let mut file = std::fs::read(&path).unwrap();
    let tables = u4(&file, 8) as usize;
    let entry = (0..tables)
        .map(|i| 28 + i * 16)
        .find(|&at| u4(&file, at) == 0)
        .unwrap();
    let (mut page, last) = (
        u4(&file, entry + 8) as usize,
        u4(&file, entry + 12) as usize,
    );
    loop {
        let base_page = page * PAGE;
        if file[base_page + 0x1b] & 0x40 == 0 {
            let count = (u4(&file, base_page + 0x18) & 0x1fff) as usize;
            for slot in 0..count {
                let base = base_page + PAGE - (slot / 16) * 0x24;
                let offset = u16::from_le_bytes([
                    file[base - 6 - 2 * (slot % 16)],
                    file[base - 5 - 2 * (slot % 16)],
                ]) as usize;
                let row = base_page + 0x28 + offset;
                file[row + 0x14..row + 0x18].copy_from_slice(&owner.1.to_le_bytes());
                file[row + 0x18..row + 0x1c].copy_from_slice(&owner.0.to_le_bytes());
            }
        }
        if page == last {
            break;
        }
        page = u4(&file, base_page + 0x0c) as usize;
    }
    std::fs::write(&path, file).unwrap();
}


/// A one-recording stick with the given owners and the OneLibrary title edited
/// on request, as `(stick, source dir)`, with no sync record.
fn stick_with(legacy_owner: (u32, u32), one_owner: (u32, u32), edit_title: bool) -> (tempfile::TempDir, tempfile::TempDir) {
    let src = tempfile::tempdir().unwrap();
    let a = common::stick();
    export_one(a.path(), src.path(), 11, "alpha.mp3", "Alpha", "Artist A", "Set A");
    std::fs::remove_file(Manifest::path(a.path())).unwrap();
    set_legacy_owner(a.path(), legacy_owner);
    let db = one_db(a.path());
    db.execute("UPDATE content SET masterDbId=?1, masterContentId=?2", [i64::from(one_owner.0), i64::from(one_owner.1)]).unwrap();
    if edit_title {
        db.execute("UPDATE content SET title='Alpha (edited)'", []).unwrap();
    }
    (a, src)
}

fn sync_selecting(stick: &Path, src: &Path, library_id: u64) -> Result<rbl_export::ExportReport, rbl_export::ExportError> {
    let (file, title) = if library_id == 11 { ("alpha.mp3", "Alpha") } else { ("zed.mp3", "Zed") };
    let tracks = [source(src, library_id, file, title, "Artist")];
    let playlists = [SourcePlaylist { id: 9, name: "Set".into(), track_indices: vec![0], ..Default::default() }];
    let sync = sync();
    let options = ExportOptions { sync: Some(&sync), ..Default::default() };
    export_with_options(stick, &tracks, &playlists, &[], &options, &mut |_| {})
}

fn titles(stick: &Path) -> Vec<String> {
    let mut titles: Vec<String> = Snapshot::read(stick).unwrap().one.unwrap().tracks.iter().map(|t| t.title.clone()).collect();
    titles.sort();
    titles
}

/// The Device Library alone names the owner, whole or the half the other
/// catalog lacks: the selected track is the stick's row, however the two
/// catalogs describe it.
#[test]
fn a_selected_track_is_tied_to_its_row_by_the_device_library_owner_alone() {
    for one_owner in [(0, 0), (42, 0), (0, 11)] {
        for edit in [false, true] {
            let (stick, src) = stick_with((42, 11), one_owner, edit);
            let report = sync_selecting(stick.path(), src.path(), 11).unwrap_or_else(|e| panic!("{one_owner:?} edit={edit}: {e}"));
            assert_eq!(report.tracks, 1, "{one_owner:?} edit={edit}");
            assert_eq!(titles(stick.path()), ["Alpha"], "{one_owner:?} edit={edit}");
            // The next sync is a plain later sync: nothing duplicates.
            sync_selecting(stick.path(), src.path(), 11).unwrap();
            assert_eq!(titles(stick.path()), ["Alpha"], "{one_owner:?} edit={edit}");
        }
    }
}

/// Without a selected track tying them, rows the catalogs describe differently
/// are still refused, and the stick stays byte for byte as it was.
#[test]
fn an_unselected_disagreeing_row_still_stops_the_first_sync_untouched() {
    for one_owner in [(0, 0), (42, 0), (42, 11)] {
        let (stick, src) = stick_with((42, 11), one_owner, true);
        let tree = (files(stick.path(), "PIONEER"), files(stick.path(), "Contents"));
        let message = sync_selecting(stick.path(), src.path(), 13).expect_err("rows disagree").to_string();
        assert!(message.contains("differ on"), "{one_owner:?}: {message}");
        assert_eq!((files(stick.path(), "PIONEER"), files(stick.path(), "Contents")), tree, "{one_owner:?}");
    }
}

/// An owner another master library recorded is no tie: the selection names
/// library 42, the rows' owner says 41.
#[test]
fn a_foreign_device_library_owner_ties_nothing() {
    let (stick, src) = stick_with((41, 11), (0, 0), true);
    let message = sync_selecting(stick.path(), src.path(), 11).expect_err("foreign owner").to_string();
    assert!(message.contains("differ on"), "{message}");
}
