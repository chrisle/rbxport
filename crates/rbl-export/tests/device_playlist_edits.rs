//! A track added on the stick to a playlist a sync put there, and what the
//! next syncs do with it (#429).
//!
//! rekordbox keeps the added entry while the library's copy of the playlist
//! is unchanged, and rewrites the playlist from the library once that copy
//! changes; the added track itself stays on the stick, out of the playlist
//! [OBS rekordbox 7.2.14.0323 for Windows, chris-win11 2026-10-12, scratch
//! library and blank USB drive, #309: `docs/reference/usb-export-db.md`
//! "What a later sync does to a playlist edited on the device"]:
//!
//! | Step | Library `P` | Stick `P` |
//! | --- | --- | --- |
//! | 1. Sync | House 1, House 2 | House 1, House 2 |
//! | 2. Devices tree: add Techno 1 to the stick's `P` | unchanged | House 1, House 2, Techno 1 |
//! | 3. Sync, library unchanged | House 1, House 2 | House 1, House 2, Techno 1 |
//! | 4. Library: add House 3; sync | House 1, House 2, House 3 | House 1, House 2, House 3 |
//!
//! The tests here run those steps against a temporary stick. Step 2 is
//! what rekordbox does there: it exports Techno 1 to the stick, as a track
//! of its own, and appends it to `P` in both libraries. Nothing touches a
//! real library or device.
#![allow(clippy::pedantic, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::Path;

use rbl_export::device_library::{self, Edit, Format};
use rbl_export::snapshot::Snapshot;
use rbl_export::{Manifest, SourcePlaylist, SourceTrack};

const DB_ID: u64 = 429;
const P: u64 = 4290;
const Q: u64 = 4291;

fn track(dir: &Path, id: u64, title: &str) -> SourceTrack {
    let path = dir.join(format!("source-429-{id}.mp3"));
    std::fs::write(&path, vec![id as u8; 2048]).unwrap();
    SourceTrack {
        id,
        source_path: path,
        title: title.into(),
        artist: "TRIODE".into(),
        bpm_x100: 12_800,
        duration_sec: 300,
        analysis: vec![("DAT".into(), rbl_anlz::AnlzBuilder::new().path("/x.mp3").finish())],
        ..SourceTrack::default()
    }
}

/// The scratch library of #309: House 1, House 2, Techno 1, House 3.
fn library(dir: &Path) -> Vec<SourceTrack> {
    vec![track(dir, 1, "House 1"), track(dir, 2, "House 2"), track(dir, 3, "Techno 1"), track(dir, 4, "House 3")]
}

fn playlist(id: u64, name: &str, entries: &[usize]) -> SourcePlaylist {
    SourcePlaylist { id, name: name.into(), track_indices: entries.to_vec(), ..Default::default() }
}

/// A Sync Manager sync of `playlists`, whose tracks are `tracks`.
fn sync(dest: &Path, tracks: &[SourceTrack], playlists: &[SourcePlaylist]) -> rbl_export::Result<rbl_export::ExportReport> {
    let tree = playlists.iter().map(|p| rbl_export::sync_record::SyncNode { id: p.id, parent: 0, attribute: 0 }).collect();
    let sync = rbl_export::SyncSource { db_id: DB_ID, tree, ..Default::default() };
    rbl_export::export_full(dest, tracks, playlists, &[], None, Some(&sync), &mut |_| {})
}

/// Step 1, the sync of `P` = House 1, House 2.
fn first_sync(lib: &[SourceTrack], dest: &Path) {
    sync(dest, &lib[..2], &[playlist(P, "P", &[0, 1])]).unwrap();
}

/// Puts Techno 1 on the stick as another writer's track, as rekordbox's
/// Devices tree exports it: on the stick, in no playlist, and not in
/// rbxport's record of what it exported.
fn rekordbox_exports_techno(lib: &[SourceTrack], dest: &Path) -> u32 {
    let record = std::fs::read(Manifest::path(dest)).unwrap();
    sync(dest, &lib[..3], &[playlist(P, "P", &[0, 1])]).unwrap();
    std::fs::write(Manifest::path(dest), record).unwrap();
    device_id(dest, "Techno 1")
}

fn device_id(dest: &Path, title: &str) -> u32 {
    let library = device_library::read(dest, Format::OneLibrary).unwrap();
    library.tracks.iter().find(|t| t.title == title).unwrap_or_else(|| panic!("{title} is not on the stick")).id
}

fn playlist_id(dest: &Path, format: Format, name: &str) -> u32 {
    device_library::read(dest, format).unwrap().nodes.iter().find(|n| n.name == name).unwrap().id
}

/// Appends `track` to the stick's playlist `name` in `formats`.
fn add_on_stick(dest: &Path, formats: &[Format], name: &str, track: u32) {
    for format in formats {
        let id = playlist_id(dest, *format, name);
        device_library::apply(dest, *format, &Edit::Add { playlist: id, tracks: vec![track], duplicates: false }).unwrap();
    }
}

/// The titles in the stick's playlist `name`, from each library.
fn on_stick(dest: &Path, name: &str) -> [Vec<String>; 2] {
    [Format::DeviceLibrary, Format::OneLibrary].map(|format| {
        let library = device_library::read(dest, format).unwrap();
        let node = library.nodes.iter().find(|n| n.name == name).unwrap_or_else(|| panic!("no {name} in {format:?}"));
        node.tracks.iter().map(|t| library.track(*t).unwrap().title.clone()).collect()
    })
}

fn titles(names: &[&str]) -> [Vec<String>; 2] {
    let list: Vec<String> = names.iter().map(|n| (*n).to_owned()).collect();
    [list.clone(), list]
}

/// Techno 1's row in both libraries, and its audio file, are still there.
fn techno_still_on_stick(dest: &Path, step: &str) {
    still_on_stick(dest, "Techno 1", step);
}

fn still_on_stick(dest: &Path, title: &str, step: &str) {
    let snapshot = Snapshot::read(dest).unwrap();
    for (format, library) in [("Device Library", &snapshot.legacy), ("OneLibrary", &snapshot.one)] {
        let row = library.as_ref().unwrap().tracks.iter().find(|t| t.title == title);
        let row = row.unwrap_or_else(|| panic!("{step}: {title} left the {format}"));
        assert!(dest.join(row.path.trim_start_matches('/')).is_file(), "{step}: {title}'s audio left the stick");
    }
    assert!(rbl_export::verify_databases(dest).unwrap().errors.is_empty(), "{step}");
}

/// Drops collection tracks on the stick's playlist `name` from this app's
/// Devices tree: step 2 of #309, which exports each track the stick lacks and
/// appends it to the playlist in both libraries.
fn drop_on_stick(dest: &Path, name: &str, tracks: &[SourceTrack]) -> rbl_export::ExportReport {
    try_drop_on_stick(dest, name, tracks).unwrap()
}

fn try_drop_on_stick(dest: &Path, name: &str, tracks: &[SourceTrack]) -> rbl_export::Result<rbl_export::ExportReport> {
    let revision = device_library::logical_edit_revision(dest).unwrap().expect("both libraries agree");
    let options = rbl_export::ExportOptions { expected_catalog_revision: Some(&revision), ..Default::default() };
    rbl_export::add_collection_to_device_playlist(
        dest, Format::OneLibrary, playlist_id(dest, Format::OneLibrary, name), tracks, DB_ID, false, &options,
    )
}

/// Takes `library_entries` out of the stick's record, as an older build wrote it.
fn without_library_entries(dest: &Path) {
    let path = Manifest::path(dest);
    let mut record: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let mut stripped = 0;
    for entry in record["playlists"].as_array_mut().unwrap() {
        stripped += usize::from(entry.as_object_mut().unwrap().remove("library_entries").is_some());
    }
    assert_eq!(stripped, 1, "the record names P's library entries");
    std::fs::write(&path, serde_json::to_vec_pretty(&record).unwrap()).unwrap();
}

#[test]
fn a_track_added_on_the_stick_stays_until_the_library_playlist_changes() {
    let (src, dest) = (tempfile::tempdir().unwrap(), common::stick());
    let lib = library(src.path());
    first_sync(&lib, dest.path());
    let techno = rekordbox_exports_techno(&lib, dest.path());
    add_on_stick(dest.path(), &[Format::DeviceLibrary, Format::OneLibrary], "P", techno);
    assert_eq!(on_stick(dest.path(), "P"), titles(&["House 1", "House 2", "Techno 1"]), "step 2");

    // Step 3, twice: the library's P is unchanged, so the stick's stays.
    for step in ["step 3", "step 3, again"] {
        sync(dest.path(), &lib[..2], &[playlist(P, "P", &[0, 1])]).unwrap_or_else(|e| panic!("{step}: {e}"));
        assert_eq!(on_stick(dest.path(), "P"), titles(&["House 1", "House 2", "Techno 1"]), "{step}");
        assert_eq!(device_id(dest.path(), "Techno 1"), techno, "{step}: Techno 1 keeps its id");
        techno_still_on_stick(dest.path(), step);
    }

    // Step 4: House 3 added to the library's P. The stick's P becomes the
    // library's; Techno 1 leaves it but stays on the stick.
    let selection = [lib[0].clone(), lib[1].clone(), lib[3].clone()];
    for step in ["step 4", "step 4, again"] {
        sync(dest.path(), &selection, &[playlist(P, "P", &[0, 1, 2])]).unwrap_or_else(|e| panic!("{step}: {e}"));
        assert_eq!(on_stick(dest.path(), "P"), titles(&["House 1", "House 2", "House 3"]), "{step}");
        techno_still_on_stick(dest.path(), step);
    }
}

/// The same steps on a stick an older build last synced: its record does
/// not say what the library's playlists held. That build wrote each
/// playlist as the library had it, so the stick's copy at that sync stands
/// in for the library's.
#[test]
fn a_record_from_an_older_build_still_tells_an_unchanged_library_playlist() {
    let (src, dest) = (tempfile::tempdir().unwrap(), common::stick());
    let lib = library(src.path());
    first_sync(&lib, dest.path());
    let techno = rekordbox_exports_techno(&lib, dest.path());
    without_library_entries(dest.path());
    add_on_stick(dest.path(), &[Format::DeviceLibrary, Format::OneLibrary], "P", techno);

    sync(dest.path(), &lib[..2], &[playlist(P, "P", &[0, 1])]).unwrap();
    assert_eq!(on_stick(dest.path(), "P"), titles(&["House 1", "House 2", "Techno 1"]));
    let selection = [lib[0].clone(), lib[1].clone(), lib[3].clone()];
    sync(dest.path(), &selection, &[playlist(P, "P", &[0, 1, 2])]).unwrap();
    assert_eq!(on_stick(dest.path(), "P"), titles(&["House 1", "House 2", "House 3"]));
    techno_still_on_stick(dest.path(), "library changed");
}

/// The added track can be one this app exported for another playlist. It
/// stays where the stick put it while the library's P is unchanged, and
/// stays in its own playlist once P is rewritten.
#[test]
fn a_track_of_another_synced_playlist_added_on_the_stick_is_kept_too() {
    let (src, dest) = (tempfile::tempdir().unwrap(), common::stick());
    let lib = library(src.path());
    let selection = [playlist(P, "P", &[0, 1]), playlist(Q, "Q", &[2])];
    sync(dest.path(), &lib[..3], &selection).unwrap();
    add_on_stick(dest.path(), &[Format::DeviceLibrary, Format::OneLibrary], "P", device_id(dest.path(), "Techno 1"));

    sync(dest.path(), &lib[..3], &selection).unwrap();
    assert_eq!(on_stick(dest.path(), "P"), titles(&["House 1", "House 2", "Techno 1"]));
    assert_eq!(on_stick(dest.path(), "Q"), titles(&["Techno 1"]));

    let changed = [lib[0].clone(), lib[1].clone(), lib[2].clone(), lib[3].clone()];
    sync(dest.path(), &changed, &[playlist(P, "P", &[0, 1, 3]), playlist(Q, "Q", &[2])]).unwrap();
    assert_eq!(on_stick(dest.path(), "P"), titles(&["House 1", "House 2", "House 3"]));
    assert_eq!(on_stick(dest.path(), "Q"), titles(&["Techno 1"]));
}

/// Only an addition was observed. A library entry removed on the stick is
/// still a device edit the sync will not overwrite unasked.
#[test]
fn a_library_entry_removed_on_the_stick_still_stops_the_sync() {
    let (src, dest) = (tempfile::tempdir().unwrap(), common::stick());
    let lib = library(src.path());
    first_sync(&lib, dest.path());
    let house = device_id(dest.path(), "House 1");
    for format in [Format::DeviceLibrary, Format::OneLibrary] {
        let id = playlist_id(dest.path(), format, "P");
        device_library::apply(dest.path(), format, &Edit::Remove { playlist: id, tracks: vec![house] }).unwrap();
    }
    let error = sync(dest.path(), &lib[..2], &[playlist(P, "P", &[0, 1])]).unwrap_err().to_string();
    assert!(error.contains("playlist 'P' changed on the USB"), "{error}");
    assert_eq!(on_stick(dest.path(), "P"), titles(&["House 2"]), "nothing was written");
}

/// Only an addition made in both libraries was observed. One made in one
/// of them (a player saves its edits to the library it reads) would leave
/// the two disagreeing about P, and the sync writes one P to both.
#[test]
fn a_track_added_to_one_library_only_still_stops_the_sync() {
    let (src, dest) = (tempfile::tempdir().unwrap(), common::stick());
    let lib = library(src.path());
    first_sync(&lib, dest.path());
    let techno = rekordbox_exports_techno(&lib, dest.path());
    add_on_stick(dest.path(), &[Format::OneLibrary], "P", techno);
    let error = sync(dest.path(), &lib[..2], &[playlist(P, "P", &[0, 1])]).unwrap_err().to_string();
    assert!(error.contains("playlist 'P' changed on the USB"), "{error}");
    let [legacy, one] = on_stick(dest.path(), "P");
    assert_eq!((legacy.len(), one.len()), (2, 3), "nothing was written");
}

/// The added track can be one this app exported for another playlist, Q,
/// that the same sync no longer selects. P is rewritten from the library
/// and Q is taken off, so nothing names the track; it stays on the stick
/// anyway, as rekordbox leaves a track added on the stick once its entry is
/// gone (step 4), and the #317 cleanup of this app's own deselected tracks
/// leaves it alone at every later sync (#471).
#[test]
fn a_track_added_on_the_stick_stays_when_the_playlist_it_was_exported_for_is_deselected() {
    let (src, dest) = (tempfile::tempdir().unwrap(), common::stick());
    let lib = library(src.path());
    sync(dest.path(), &lib[..3], &[playlist(P, "P", &[0, 1]), playlist(Q, "Q", &[2])]).unwrap();
    let techno = device_id(dest.path(), "Techno 1");
    add_on_stick(dest.path(), &[Format::DeviceLibrary, Format::OneLibrary], "P", techno);

    let selection = [lib[0].clone(), lib[1].clone(), lib[3].clone()];
    for step in ["P changed, Q deselected", "again"] {
        sync(dest.path(), &selection, &[playlist(P, "P", &[0, 1, 2])]).unwrap_or_else(|e| panic!("{step}: {e}"));
        assert_eq!(on_stick(dest.path(), "P"), titles(&["House 1", "House 2", "House 3"]), "{step}");
        let library = device_library::read(dest.path(), Format::OneLibrary).unwrap();
        assert!(library.nodes.iter().all(|n| n.name != "Q"), "{step}: Q is taken off");
        assert_eq!(device_id(dest.path(), "Techno 1"), techno, "{step}: Techno 1 keeps its id");
        techno_still_on_stick(dest.path(), step);
    }
}

/// The #309 steps with step 2 made in this app's own Devices tree. Writing
/// the track and its entry must not make them the library's: the next sync
/// would then take both off the stick.
mod dropped_here {
    use super::*;

    /// Steps 3 and 4 on a stick that holds House 1, House 2 and the dropped
    /// Techno 1 in `P`.
    fn later_syncs(lib: &[SourceTrack], dest: &Path) {
        let techno = device_id(dest, "Techno 1");
        assert_eq!(on_stick(dest, "P"), titles(&["House 1", "House 2", "Techno 1"]), "step 2");
        for step in ["step 3", "step 3, again"] {
            let report = sync(dest, &lib[..2], &[playlist(P, "P", &[0, 1])]).unwrap_or_else(|e| panic!("{step}: {e}"));
            assert_eq!(on_stick(dest, "P"), titles(&["House 1", "House 2", "Techno 1"]), "{step}");
            assert_eq!(device_id(dest, "Techno 1"), techno, "{step}: Techno 1 keeps its id");
            assert_eq!(report.bytes_copied, 0, "{step}: the stick already holds every track");
            techno_still_on_stick(dest, step);
        }
        let selection = [lib[0].clone(), lib[1].clone(), lib[3].clone()];
        for step in ["step 4", "step 4, again"] {
            sync(dest, &selection, &[playlist(P, "P", &[0, 1, 2])]).unwrap_or_else(|e| panic!("{step}: {e}"));
            assert_eq!(on_stick(dest, "P"), titles(&["House 1", "House 2", "House 3"]), "{step}");
            techno_still_on_stick(dest, step);
        }
    }

    #[test]
    fn a_dropped_track_stays_until_the_library_playlist_changes() {
        let (src, dest) = (tempfile::tempdir().unwrap(), common::stick());
        let lib = library(src.path());
        first_sync(&lib, dest.path());
        let report = drop_on_stick(dest.path(), "P", &lib[2..3]);
        assert_eq!((report.tracks_added, report.removed), (1, 0), "only Techno 1 is new");
        later_syncs(&lib, dest.path());
    }

    #[test]
    fn a_dropped_track_stays_when_an_older_build_wrote_the_record() {
        let (src, dest) = (tempfile::tempdir().unwrap(), common::stick());
        let lib = library(src.path());
        first_sync(&lib, dest.path());
        without_library_entries(dest.path());
        drop_on_stick(dest.path(), "P", &lib[2..3]);
        later_syncs(&lib, dest.path());
    }

    /// The drop rewrites the whole record, not only the playlist it names:
    /// what the stick added to `Q` before it must still read as added there.
    #[test]
    fn a_drop_on_one_playlist_keeps_what_the_stick_added_to_another() {
        let (src, dest) = (tempfile::tempdir().unwrap(), common::stick());
        let lib = library(src.path());
        let selection = [playlist(P, "P", &[0, 1]), playlist(Q, "Q", &[0])];
        sync(dest.path(), &lib[..2], &selection).unwrap();
        add_on_stick(dest.path(), &[Format::DeviceLibrary, Format::OneLibrary], "Q", device_id(dest.path(), "House 2"));
        drop_on_stick(dest.path(), "P", &lib[2..3]);
        drop_on_stick(dest.path(), "P", &lib[3..4]);

        sync(dest.path(), &lib[..2], &selection).unwrap();
        assert_eq!(on_stick(dest.path(), "P"), titles(&["House 1", "House 2", "Techno 1", "House 3"]));
        assert_eq!(on_stick(dest.path(), "Q"), titles(&["House 1", "House 2"]));
    }

    /// `P` after `edit` was made to it on the stick, in both libraries. A
    /// sync refuses to overwrite the edit, whether or not the library's P
    /// changed too, and a track dropped on `Q` in between makes no
    /// difference: `drops` is how many. With none, this is the safeguard as
    /// it stands for an edit rekordbox or a player makes.
    fn an_edit_still_stops_the_sync(what: &str, drops: usize, edit: &dyn Fn(&Path, Format, u32) -> Edit, refusal: &str) {
        let (src, dest) = (tempfile::tempdir().unwrap(), common::stick());
        let lib = library(src.path());
        sync(dest.path(), &lib[..2], &[playlist(P, "P", &[0, 1]), playlist(Q, "Q", &[0])]).unwrap();
        for format in [Format::DeviceLibrary, Format::OneLibrary] {
            let id = playlist_id(dest.path(), format, "P");
            device_library::apply(dest.path(), format, &edit(dest.path(), format, id)).unwrap();
        }
        for track in &lib[2..2 + drops] {
            drop_on_stick(dest.path(), "Q", std::slice::from_ref(track));
        }
        let before = Snapshot::read(dest.path()).unwrap();
        let record = std::fs::read(Manifest::path(dest.path())).unwrap();
        let mut five = lib.clone();
        five.push(track(src.path(), 5, "House 4"));
        let rewritten = [five[0].clone(), five[1].clone(), five[4].clone()];
        for (library, result) in [
            ("unchanged", sync(dest.path(), &lib[..2], &[playlist(P, "P", &[0, 1]), playlist(Q, "Q", &[0])])),
            ("changed", sync(dest.path(), &rewritten, &[playlist(P, "P", &[0, 1, 2]), playlist(Q, "Q", &[0])])),
        ] {
            let case = format!("{what}, {drops} drops, library {library}");
            let error = result.map(|_| ()).expect_err(&case).to_string();
            assert!(error.contains(refusal), "{case}: {error}");
            assert_eq!(Snapshot::read(dest.path()).unwrap(), before, "{case}: nothing was written");
            assert_eq!(std::fs::read(Manifest::path(dest.path())).unwrap(), record, "{case}: nor recorded");
        }
    }

    const CHANGED: &str = "'P' changed on the USB";

    #[test]
    fn a_playlist_renamed_on_the_stick_still_stops_the_sync_after_a_drop() {
        for drops in 0..=2 {
            an_edit_still_stops_the_sync("renamed", drops, &|_, _, id| Edit::Rename { id, name: "P on tour".into() }, "'P on tour' changed on the USB");
        }
    }

    #[test]
    fn a_library_entry_removed_on_the_stick_still_stops_the_sync_after_a_drop() {
        for drops in 0..=2 {
            an_edit_still_stops_the_sync("trimmed", drops, &|dest, _, playlist| Edit::Remove { playlist, tracks: vec![device_id(dest, "House 1")] }, CHANGED);
        }
    }

    #[test]
    fn library_entries_reordered_on_the_stick_still_stop_the_sync_after_a_drop() {
        for drops in 0..=2 {
            an_edit_still_stops_the_sync("reordered", drops, &|dest, _, playlist| Edit::Reorder { playlist, tracks: vec![device_id(dest, "House 2"), device_id(dest, "House 1")] }, CHANGED);
        }
    }

    #[test]
    fn a_synced_playlist_deleted_on_the_stick_still_stops_the_sync_after_a_drop() {
        for drops in 0..=2 {
            an_edit_still_stops_the_sync("deleted", drops, &|_, _, id| Edit::Delete { id }, "contains device-side deletions");
        }
    }

    /// A track's own row, retitled in both libraries.
    #[test]
    fn a_track_retitled_on_the_stick_still_stops_the_sync_after_a_drop() {
        for drops in 0..=2 {
            let (src, dest) = (tempfile::tempdir().unwrap(), common::stick());
            let lib = library(src.path());
            first_sync(&lib, dest.path());
            let dir = dest.path().join("PIONEER/rekordbox");
            rbl_onelibrary::playlists::open_read_write(&dir.join("exportLibrary.db")).unwrap()
                .execute("UPDATE content SET title = 'Mouse 1' WHERE title = 'House 1'", []).unwrap();
            let mut pdb = std::fs::read(dir.join("export.pdb")).unwrap();
            let at: Vec<usize> = pdb.windows(7).enumerate().filter(|(_, bytes)| *bytes == b"House 1").map(|(at, _)| at).collect();
            assert!(!at.is_empty());
            for at in at { pdb[at] = b'M'; }
            std::fs::write(dir.join("export.pdb"), pdb).unwrap();
            for track in &lib[2..2 + drops] {
                drop_on_stick(dest.path(), "P", std::slice::from_ref(track));
            }
            assert_eq!(on_stick(dest.path(), "P")[0][0], "Mouse 1");
            let error = sync(dest.path(), &lib[..2], &[playlist(P, "P", &[0, 1])]).map(|_| ()).expect_err(&format!("{drops} drops")).to_string();
            assert!(error.contains("'Mouse 1' changed on the USB"), "{drops} drops: {error}");
        }
    }

    /// A stick that was sent Techno 1 on its own, in no playlist, and then had
    /// the track deleted from both libraries with nothing else changed. Like
    /// any edit made elsewhere, the deletion leaves this app's record alone.
    /// Returns the id Techno 1 had.
    fn techno_deleted_on_the_stick(lib: &[SourceTrack], dest: &Path) -> u32 {
        sync(dest, &lib[..3], &[playlist(P, "P", &[0, 1])]).unwrap();
        let techno = device_id(dest, "Techno 1");
        let synced = Snapshot::read(dest).unwrap();
        let record = std::fs::read(Manifest::path(dest)).unwrap();
        assert_eq!(Manifest::load(dest).unwrap().loose, [3], "sent on its own");
        sync(dest, &lib[..2], &[playlist(P, "P", &[0, 1])]).unwrap();
        std::fs::write(Manifest::path(dest), record).unwrap();

        let now = Snapshot::read(dest).unwrap();
        for (synced, now) in [(synced.legacy, now.legacy), (synced.one, now.one)] {
            let (mut synced, now) = (synced.unwrap(), now.unwrap());
            synced.tracks.retain(|t| t.id != techno);
            assert_eq!(now, synced, "only Techno 1's row is gone");
        }
        techno
    }

    /// Every catalog file and this app's record, byte for byte.
    fn catalog_bytes(dest: &Path) -> Vec<(String, Vec<u8>)> {
        let mut files: Vec<_> = ["export.pdb", "exportExt.pdb", "exportLibrary.db", "playlists3.sync", "playlists3Plus.sync"]
            .map(|name| dest.join("PIONEER/rekordbox").join(name)).into();
        files.push(Manifest::path(dest));
        files.into_iter().map(|path| (path.display().to_string(), std::fs::read(&path).unwrap())).collect()
    }

    const DELETED: &str = "contains device-side deletions";

    /// A deletion is an edit too: the sync does not put the track back,
    /// whether the library sends it on its own again or has since put it in a
    /// playlist. A track dropped on `P` in between makes no difference.
    #[test]
    fn a_track_deleted_on_the_stick_still_stops_the_sync_after_a_drop() {
        for drops in 0..=2 {
            for (how, entries) in [("on its own", &[0, 1][..]), ("in P", &[0, 1, 2])] {
                let (src, dest) = (tempfile::tempdir().unwrap(), common::stick());
                let mut lib = library(src.path());
                lib.push(track(src.path(), 5, "House 4"));
                let techno = techno_deleted_on_the_stick(&lib, dest.path());
                for track in &lib[3..3 + drops] {
                    drop_on_stick(dest.path(), "P", std::slice::from_ref(track));
                    assert_ne!(device_id(dest.path(), &track.title), techno, "the deleted track's id is not given away");
                }
                let before = catalog_bytes(dest.path());
                let case = format!("{how}, {drops} drops");
                let error = sync(dest.path(), &lib[..3], &[playlist(P, "P", entries)]).map(|_| ()).expect_err(&case).to_string();
                assert!(error.contains(DELETED), "{case}: {error}");
                assert!(catalog_bytes(dest.path()) == before, "{case}: nothing was written");
            }
        }
    }

    /// Dropping the deleted track itself would put it back as well.
    #[test]
    fn dropping_a_track_deleted_on_the_stick_is_refused_after_a_drop() {
        for drops in 0..=1 {
            let (src, dest) = (tempfile::tempdir().unwrap(), common::stick());
            let lib = library(src.path());
            techno_deleted_on_the_stick(&lib, dest.path());
            for track in &lib[3..3 + drops] {
                drop_on_stick(dest.path(), "P", std::slice::from_ref(track));
            }
            let before = catalog_bytes(dest.path());
            let error = try_drop_on_stick(dest.path(), "P", &lib[2..3]).map(|_| ()).expect_err(&format!("{drops} drops")).to_string();
            assert!(error.contains(DELETED), "{drops} drops: {error}");
            assert!(catalog_bytes(dest.path()) == before, "{drops} drops: nothing was written");
        }
    }

    /// A sync that leaves the deleted track out agrees with the stick, and
    /// settles it: the record forgets the track.
    #[test]
    fn a_sync_without_the_deleted_track_goes_through_after_a_drop() {
        for drops in 0..=2 {
            let (src, dest) = (tempfile::tempdir().unwrap(), common::stick());
            let mut lib = library(src.path());
            lib.push(track(src.path(), 5, "House 4"));
            techno_deleted_on_the_stick(&lib, dest.path());
            for track in &lib[3..3 + drops] {
                drop_on_stick(dest.path(), "P", std::slice::from_ref(track));
            }
            for step in ["first", "again"] {
                sync(dest.path(), &lib[..2], &[playlist(P, "P", &[0, 1])]).unwrap_or_else(|e| panic!("{drops} drops, {step}: {e}"));
                let expected = [&["House 1", "House 2"][..], &["House 3", "House 4"][..drops]].concat();
                assert_eq!(on_stick(dest.path(), "P"), titles(&expected), "{drops} drops, {step}");
                assert!(rbl_export::verify(dest.path()).unwrap().is_ok(), "{drops} drops, {step}");
            }
            let record = Manifest::load(dest.path()).unwrap();
            assert!(record.loose.is_empty() && record.tracks.iter().all(|t| t.library_id != 3), "{drops} drops");
        }
    }

    /// A drop on the edited playlist itself would write over the edit, so
    /// the drop is what stops.
    #[test]
    fn a_drop_on_the_trimmed_playlist_is_refused() {
        let (src, dest) = (tempfile::tempdir().unwrap(), common::stick());
        let lib = library(src.path());
        first_sync(&lib, dest.path());
        let house = device_id(dest.path(), "House 1");
        for format in [Format::DeviceLibrary, Format::OneLibrary] {
            let id = playlist_id(dest.path(), format, "P");
            device_library::apply(dest.path(), format, &Edit::Remove { playlist: id, tracks: vec![house] }).unwrap();
        }
        let before = Snapshot::read(dest.path()).unwrap();
        let error = try_drop_on_stick(dest.path(), "P", &lib[2..3]).expect_err("dropped on a trimmed playlist").to_string();
        assert!(error.contains(CHANGED), "{error}");
        assert_eq!(Snapshot::read(dest.path()).unwrap(), before, "nothing was written");
    }

    /// An entry the stick added to `Q` before the drop, and `Q` then left out
    /// of the sync: taking Q off would lose the entry.
    #[test]
    fn unticking_a_playlist_the_stick_added_to_still_stops_the_sync_after_a_drop() {
        for drops in 0..=1 {
            let (src, dest) = (tempfile::tempdir().unwrap(), common::stick());
            let lib = library(src.path());
            sync(dest.path(), &lib[..2], &[playlist(P, "P", &[0, 1]), playlist(Q, "Q", &[0])]).unwrap();
            add_on_stick(dest.path(), &[Format::DeviceLibrary, Format::OneLibrary], "Q", device_id(dest.path(), "House 2"));
            for track in &lib[2..2 + drops] {
                drop_on_stick(dest.path(), "P", std::slice::from_ref(track));
            }
            let error = sync(dest.path(), &lib[..2], &[playlist(P, "P", &[0, 1])]).map(|_| ()).expect_err(&format!("{drops} drops")).to_string();
            assert!(error.contains("'Q' changed on the USB"), "{drops} drops: {error}");
            assert_eq!(on_stick(dest.path(), "Q"), titles(&["House 1", "House 2"]), "{drops} drops");
        }
    }

    /// The drop itself is this app's own edit, not one made behind its back:
    /// the playlist can still be taken off.
    #[test]
    fn unticking_a_playlist_after_a_drop_on_it_takes_it_off() {
        let (src, dest) = (tempfile::tempdir().unwrap(), common::stick());
        let lib = library(src.path());
        sync(dest.path(), &lib[..2], &[playlist(P, "P", &[0, 1]), playlist(Q, "Q", &[0])]).unwrap();
        drop_on_stick(dest.path(), "P", &lib[2..3]);
        sync(dest.path(), &lib[..1], &[playlist(Q, "Q", &[0])]).unwrap();
        let library = device_library::read(dest.path(), Format::OneLibrary).unwrap();
        assert!(library.nodes.iter().all(|n| n.name != "P"));
    }

    /// Export Track and a History session are in the record only. Forgetting
    /// them takes the track off at the next sync, and unticks the session.
    #[test]
    fn a_drop_keeps_the_record_of_single_tracks_and_history_sessions() {
        const SESSION: u64 = 77;
        let (src, dest) = (tempfile::tempdir().unwrap(), common::stick());
        let lib = library(src.path());
        let session = SourcePlaylist { history_id: SESSION, name: "2026-12-16".into(), track_indices: vec![0], ..Default::default() };
        sync(dest.path(), &lib[..3], &[playlist(P, "P", &[0, 1]), session]).unwrap();
        let before = Manifest::load(dest.path()).unwrap();
        assert_eq!(before.loose, [3]);
        drop_on_stick(dest.path(), "P", &lib[3..4]);

        let after = Manifest::load(dest.path()).unwrap();
        assert_eq!(after.loose, [3], "Techno 1 was sent on its own");
        let held = |record: &Manifest| record.playlists.iter().find(|p| p.history_id == SESSION).map(|p| p.export_id);
        assert_eq!(held(&after), held(&before));
        assert!(held(&after).is_some());
        for old in &before.tracks {
            let now = after.tracks.iter().find(|t| t.export_id == old.export_id).unwrap();
            assert_eq!((now.key(), &now.source, now.size, now.modified, now.copy_stamp, now.audio_hash, now.preserved),
                (old.key(), &old.source, old.size, old.modified, old.copy_stamp, old.audio_hash, old.preserved));
        }
    }

    /// The record kept through a drop must not vouch for more than it did: a
    /// source replaced under its old size and time is still copied again.
    #[cfg(unix)]
    #[test]
    fn a_source_replaced_under_its_old_time_is_still_noticed_after_a_drop() {
        let (src, dest) = (tempfile::tempdir().unwrap(), common::stick());
        let lib = library(src.path());
        first_sync(&lib, dest.path());
        drop_on_stick(dest.path(), "P", &lib[2..3]);
        let source = &lib[0].source_path;
        let modified = std::fs::metadata(source).unwrap().modified().unwrap();
        std::fs::write(source, vec![9; 2048]).unwrap();
        std::fs::File::options().write(true).open(source).unwrap().set_modified(modified).unwrap();

        sync(dest.path(), &lib[..2], &[playlist(P, "P", &[0, 1])]).unwrap();
        let snapshot = Snapshot::read(dest.path()).unwrap();
        let row = snapshot.one.unwrap().tracks.into_iter().find(|t| t.title == "House 1").unwrap();
        assert_eq!(std::fs::read(dest.path().join(row.path.trim_start_matches('/'))).unwrap(), vec![9; 2048]);
    }

    /// A stick left with one library has the other written from it, from the
    /// same request a drop makes.
    #[test]
    fn writing_a_missing_library_keeps_what_the_stick_added() {
        let (src, dest) = (tempfile::tempdir().unwrap(), common::stick());
        let lib = library(src.path());
        first_sync(&lib, dest.path());
        let techno = rekordbox_exports_techno(&lib, dest.path());
        add_on_stick(dest.path(), &[Format::DeviceLibrary, Format::OneLibrary], "P", techno);
        std::fs::remove_file(dest.path().join("PIONEER/rekordbox/export.pdb")).unwrap();
        let tree = vec![rbl_export::sync_record::SyncNode { id: P, parent: 0, attribute: 0 }];
        let source = rbl_export::SyncSource { db_id: DB_ID, tree, ..Default::default() };
        assert!(rbl_export::create_library(dest.path(), None, &[], Some(&source)).unwrap());
        later_syncs(&lib, dest.path());
    }
}

/// A stick rekordbox synced, that this app has not (#471): no manifest, only
/// rekordbox's sync record, whose `Timestamp` for a ticked playlist is when
/// the library playlist's entries last changed. These are the #309 values:
/// House 2 was added to `P309` at `23:06:11.399` and House 3 at
/// `23:18:03.154` (`djmdSongPlaylist.created_at`), and rekordbox's record
/// read `1791846371399` after the first sync and `1791847083155` after the
/// one that followed House 3.
mod rekordbox_made {
    use super::*;

    const HOUSE_2_ADDED: u64 = 1_791_846_371_399;
    const HOUSE_3_ADDED: u64 = 1_791_847_083_154;
    const RECORD_AFTER_HOUSE_3: u64 = 1_791_847_083_155;

    fn changed_at(mut p: SourcePlaylist, at: Option<u64>) -> SourcePlaylist {
        p.entries_changed_ms = at;
        p
    }

    /// The stick as rekordbox leaves it after syncing `P` = `entries` and
    /// exporting Techno 1 from its Devices tree: no manifest, and a record
    /// from library `db_id` with `stamp` as `P`'s `Timestamp`.
    fn rekordbox_stick(lib: &[SourceTrack], dest: &Path, entries: &[usize], db_id: u64, stamp: u64) -> u32 {
        let mut selection: Vec<SourceTrack> = entries.iter().map(|i| lib[*i].clone()).collect();
        selection.push(lib[2].clone());
        sync(dest, &selection, &[playlist(P, "P", &(0..entries.len()).collect::<Vec<_>>())]).unwrap();
        std::fs::remove_file(Manifest::path(dest)).unwrap();
        let record = rbl_export::sync_record::read(dest).unwrap();
        let source = rbl_export::SyncSource { db_id, tree: vec![rbl_export::sync_record::SyncNode { id: P, parent: 0, attribute: 0 }], automatic: true, cloud_db_id: 0 };
        let bytes = rbl_export::sync_record::render_with_ids(&source, &[P], 0, &[(P, stamp)].into(), &record.device_ids);
        for file in rbl_export::sync_record::FILES {
            std::fs::write(dest.join(file), &bytes).unwrap();
        }
        assert_eq!(rbl_export::sync_record::read(dest).unwrap().timestamps.get(&P), Some(&stamp));
        device_id(dest, "Techno 1")
    }

    #[test]
    fn a_track_added_on_the_stick_stays_until_the_library_playlist_changes() {
        let (src, dest) = (tempfile::tempdir().unwrap(), common::stick());
        let lib = library(src.path());
        let techno = rekordbox_stick(&lib, dest.path(), &[0, 1], DB_ID, HOUSE_2_ADDED);
        add_on_stick(dest.path(), &[Format::DeviceLibrary, Format::OneLibrary], "P", techno);

        // Step 3: the library's P has not changed since rekordbox synced it.
        // The first sync from here keeps the stick's, and so does the next,
        // which goes by this app's own record.
        for step in ["step 3", "step 3, again"] {
            sync(dest.path(), &lib[..2], &[changed_at(playlist(P, "P", &[0, 1]), Some(HOUSE_2_ADDED))]).unwrap_or_else(|e| panic!("{step}: {e}"));
            assert_eq!(on_stick(dest.path(), "P"), titles(&["House 1", "House 2", "Techno 1"]), "{step}");
            assert_eq!(device_id(dest.path(), "Techno 1"), techno, "{step}: Techno 1 keeps its id");
            techno_still_on_stick(dest.path(), step);
        }
        assert_eq!(rbl_export::sync_record::read(dest.path()).unwrap().timestamps.get(&P), Some(&HOUSE_2_ADDED), "rekordbox's time is kept");

        // Step 4: House 3 added to the library's P.
        let selection = [lib[0].clone(), lib[1].clone(), lib[3].clone()];
        sync(dest.path(), &selection, &[changed_at(playlist(P, "P", &[0, 1, 2]), Some(HOUSE_3_ADDED))]).unwrap();
        assert_eq!(on_stick(dest.path(), "P"), titles(&["House 1", "House 2", "House 3"]), "step 4");
        techno_still_on_stick(dest.path(), "step 4");
    }

    /// The first thing done from here is a drop on rekordbox's playlist. It
    /// gives the stick a record of this app's, which knows nothing of the
    /// library's P; rekordbox's still says whether P changed.
    #[test]
    fn a_track_dropped_here_before_the_first_sync_stays_until_the_library_playlist_changes() {
        let (src, dest) = (tempfile::tempdir().unwrap(), common::stick());
        let lib = library(src.path());
        rekordbox_stick(&lib, dest.path(), &[0, 1], DB_ID, HOUSE_2_ADDED);
        drop_on_stick(dest.path(), "P", &lib[3..4]);
        assert_eq!(rbl_export::sync_record::read(dest.path()).unwrap().timestamps.get(&P), Some(&HOUSE_2_ADDED), "a drop is not a sync");
        for step in ["step 3", "step 3, again"] {
            sync(dest.path(), &lib[..2], &[changed_at(playlist(P, "P", &[0, 1]), Some(HOUSE_2_ADDED))]).unwrap_or_else(|e| panic!("{step}: {e}"));
            assert_eq!(on_stick(dest.path(), "P"), titles(&["House 1", "House 2", "House 3"]), "{step}");
            still_on_stick(dest.path(), "House 3", step);
        }
        // Step 4, with Techno 1 as the track the library's P gains.
        for step in ["step 4", "step 4, again"] {
            sync(dest.path(), &lib[..3], &[changed_at(playlist(P, "P", &[0, 1, 2]), Some(HOUSE_3_ADDED))]).unwrap_or_else(|e| panic!("{step}: {e}"));
            assert_eq!(on_stick(dest.path(), "P"), titles(&["House 1", "House 2", "Techno 1"]), "{step}");
            still_on_stick(dest.path(), "House 3", step);
        }
    }

    /// The library's P changed between rekordbox's sync and the first one
    /// from here: the dropped entry goes, its track stays.
    #[test]
    fn a_track_dropped_here_stays_on_the_stick_when_the_first_sync_rewrites_its_playlist() {
        let (src, dest) = (tempfile::tempdir().unwrap(), common::stick());
        let lib = library(src.path());
        rekordbox_stick(&lib, dest.path(), &[0, 1], DB_ID, HOUSE_2_ADDED);
        drop_on_stick(dest.path(), "P", &lib[3..4]);
        for step in ["first sync", "again"] {
            sync(dest.path(), &lib[..3], &[changed_at(playlist(P, "P", &[0, 1, 2]), Some(HOUSE_3_ADDED))]).unwrap_or_else(|e| panic!("{step}: {e}"));
            assert_eq!(on_stick(dest.path(), "P"), titles(&["House 1", "House 2", "Techno 1"]), "{step}");
            still_on_stick(dest.path(), "House 3", step);
        }
    }

    /// The library had changed before the first sync from here: the stick's
    /// P is the library's, as rekordbox's step 4 makes it.
    #[test]
    fn a_library_playlist_changed_since_rekordbox_synced_it_is_rewritten() {
        let (src, dest) = (tempfile::tempdir().unwrap(), common::stick());
        let lib = library(src.path());
        let techno = rekordbox_stick(&lib, dest.path(), &[0, 1], DB_ID, HOUSE_2_ADDED);
        add_on_stick(dest.path(), &[Format::DeviceLibrary, Format::OneLibrary], "P", techno);
        let selection = [lib[0].clone(), lib[1].clone(), lib[3].clone()];
        sync(dest.path(), &selection, &[changed_at(playlist(P, "P", &[0, 1, 2]), Some(HOUSE_3_ADDED))]).unwrap();
        assert_eq!(on_stick(dest.path(), "P"), titles(&["House 1", "House 2", "House 3"]));
        techno_still_on_stick(dest.path(), "library changed");
    }

    /// rekordbox's record after the sync that followed House 3 is a
    /// millisecond past House 3's `created_at`: the same change.
    #[test]
    fn the_millisecond_rekordbox_records_past_the_entry_is_the_same_change() {
        let (src, dest) = (tempfile::tempdir().unwrap(), common::stick());
        let lib = library(src.path());
        let techno = rekordbox_stick(&lib, dest.path(), &[0, 1, 3], DB_ID, RECORD_AFTER_HOUSE_3);
        add_on_stick(dest.path(), &[Format::DeviceLibrary, Format::OneLibrary], "P", techno);
        let selection = [lib[0].clone(), lib[1].clone(), lib[3].clone()];
        sync(dest.path(), &selection, &[changed_at(playlist(P, "P", &[0, 1, 2]), Some(HOUSE_3_ADDED))]).unwrap();
        assert_eq!(on_stick(dest.path(), "P"), titles(&["House 1", "House 2", "House 3", "Techno 1"]));
    }

    /// A removal in the library is a change too, though it adds no entry:
    /// it stamps the removed row's and the renumbered rows' `updated_at`,
    /// which `entries_changed_ms` takes. Here House 2 is removed from the
    /// library's P after rekordbox synced it, and Techno 1 added on the
    /// stick. The stick's P holds the library's [House 1, House 3] in
    /// order, but it is written from the library, so House 2 does not stay
    /// in it; Techno 1 stays on the stick.
    #[test]
    fn a_library_removal_with_a_stick_addition_is_written_from_the_library() {
        const HOUSE_2_REMOVED: u64 = HOUSE_3_ADDED + 60_000;
        let (src, dest) = (tempfile::tempdir().unwrap(), common::stick());
        let lib = library(src.path());
        let techno = rekordbox_stick(&lib, dest.path(), &[0, 1, 3], DB_ID, RECORD_AFTER_HOUSE_3);
        add_on_stick(dest.path(), &[Format::DeviceLibrary, Format::OneLibrary], "P", techno);
        assert_eq!(on_stick(dest.path(), "P"), titles(&["House 1", "House 2", "House 3", "Techno 1"]));
        let selection = [lib[0].clone(), lib[3].clone()];
        for step in ["first sync", "again"] {
            sync(dest.path(), &selection, &[changed_at(playlist(P, "P", &[0, 1]), Some(HOUSE_2_REMOVED))]).unwrap_or_else(|e| panic!("{step}: {e}"));
            assert_eq!(on_stick(dest.path(), "P"), titles(&["House 1", "House 3"]), "{step}");
            techno_still_on_stick(dest.path(), step);
        }
    }

    /// The margin is the millisecond rekordbox was seen to add, and no more:
    /// a library time a few milliseconds off is another change.
    #[test]
    fn a_library_time_a_few_milliseconds_off_is_another_change() {
        let (src, dest) = (tempfile::tempdir().unwrap(), common::stick());
        let lib = library(src.path());
        let techno = rekordbox_stick(&lib, dest.path(), &[0, 1, 3], DB_ID, RECORD_AFTER_HOUSE_3);
        add_on_stick(dest.path(), &[Format::DeviceLibrary, Format::OneLibrary], "P", techno);
        let selection = [lib[0].clone(), lib[1].clone(), lib[3].clone()];
        sync(dest.path(), &selection, &[changed_at(playlist(P, "P", &[0, 1, 2]), Some(RECORD_AFTER_HOUSE_3 + 5))]).unwrap();
        assert_eq!(on_stick(dest.path(), "P"), titles(&["House 1", "House 2", "House 3"]));
        techno_still_on_stick(dest.path(), "written from the library");
    }

    /// Without the library's time, or with a record another library wrote,
    /// nothing tells an unchanged playlist: the sync writes it from the
    /// library, as the first sync from here always did.
    #[test]
    fn without_a_time_to_compare_the_playlist_is_written_from_the_library() {
        for (db_id, at) in [(DB_ID, None), (DB_ID + 1, Some(HOUSE_2_ADDED))] {
            let (src, dest) = (tempfile::tempdir().unwrap(), common::stick());
            let lib = library(src.path());
            let techno = rekordbox_stick(&lib, dest.path(), &[0, 1], db_id, HOUSE_2_ADDED);
            add_on_stick(dest.path(), &[Format::DeviceLibrary, Format::OneLibrary], "P", techno);
            sync(dest.path(), &lib[..2], &[changed_at(playlist(P, "P", &[0, 1]), at)]).unwrap();
            assert_eq!(on_stick(dest.path(), "P"), titles(&["House 1", "House 2"]), "record from {db_id}, time {at:?}");
            techno_still_on_stick(dest.path(), "written from the library");
        }
    }

    /// An addition made in one of the stick's libraries alone is not one
    /// rekordbox was seen to keep: written from the library.
    #[test]
    fn a_track_added_to_one_library_only_is_written_from_the_library() {
        let (src, dest) = (tempfile::tempdir().unwrap(), common::stick());
        let lib = library(src.path());
        let techno = rekordbox_stick(&lib, dest.path(), &[0, 1], DB_ID, HOUSE_2_ADDED);
        add_on_stick(dest.path(), &[Format::OneLibrary], "P", techno);
        sync(dest.path(), &lib[..2], &[changed_at(playlist(P, "P", &[0, 1]), Some(HOUSE_2_ADDED))]).unwrap();
        assert_eq!(on_stick(dest.path(), "P"), titles(&["House 1", "House 2"]));
    }
}
