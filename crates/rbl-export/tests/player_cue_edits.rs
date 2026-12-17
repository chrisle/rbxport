//! Cue and beat-grid edits made on a player, and what the next export does
//! with them (#439, #522).
//!
//! An export (SYNC) goes from the computer to the USB, so the computer's
//! cues and beat grids win for the tracks it exports. A player-side edit to
//! those tracks is replaced, not a reason to stop the run and demand an
//! import the user may not want. Importing goes the other way (Update
//! Collection in rekordbox), and is a separate, explicit action.
#![allow(clippy::pedantic, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use rbl_anlz::cues::ExportCue;
use rbl_anlz::{Anlz, AnlzBuilder, Beat};
use rbl_export::{export_full, verify, Manifest, SourcePlaylist, SourceTrack, SyncSource};
use std::path::{Path, PathBuf};

fn library_cues() -> Vec<ExportCue> {
    vec![
        ExportCue { kind: 1, time_ms: 1000, color_code: 46, comment: "Drop".into(), ..Default::default() },
        ExportCue { time_ms: 3000, ..Default::default() },
    ]
}

fn library_grid() -> Vec<Beat> {
    vec![Beat { beat_number: 1, tempo_x100: 12800, time_ms: 0 }, Beat { beat_number: 2, tempo_x100: 12800, time_ms: 469 }]
}

fn track(root: &Path, id: u64) -> SourceTrack {
    let path = root.join(format!("issue-522-{id}.mp3"));
    std::fs::write(&path, vec![id as u8; 256]).unwrap();
    let dat = AnlzBuilder::new().path("/original.mp3").beat_grid(&library_grid()).finish();
    let ext = AnlzBuilder::new().path("/original.mp3").finish();
    SourceTrack {
        id,
        source_path: path,
        title: format!("Track {id}"),
        artist: "Artist".into(),
        album: "Album".into(),
        bpm_x100: 12800,
        analysis: vec![("DAT".into(), dat), ("EXT".into(), ext)],
        cues: Some(library_cues()),
        ..Default::default()
    }
}

fn playlist(id: u64, indices: &[usize]) -> SourcePlaylist {
    SourcePlaylist { id, name: format!("Playlist {id}"), track_indices: indices.to_vec(), ..Default::default() }
}

fn sync(root: &Path, tracks: &[SourceTrack], playlists: &[SourcePlaylist]) -> rbl_export::Result<rbl_export::ExportReport> {
    export_full(
        root,
        tracks,
        playlists,
        &[],
        None,
        Some(&SyncSource {
            db_id: 123,
            tree: playlists.iter().map(|p| rbl_export::SyncNode { id: p.id, parent: p.parent_id, attribute: 0 }).collect(),
            automatic: false,
            cloud_db_id: 0,
        }),
        &mut |_| {},
    )
}

fn edit(root: &Path, sql: &str) {
    let conn = rusqlite::Connection::open(rbl_export::export_root(root).join("rekordbox/exportLibrary.db")).unwrap();
    conn.pragma_update(None, "cipher", "sqlcipher").unwrap();
    conn.pragma_update(None, "legacy", 4).unwrap();
    conn.pragma_update(None, "key", rbl_onelibrary::key::passphrase().unwrap()).unwrap();
    conn.execute_batch(sql).unwrap();
}

/// The stick's analysis file `extension` of the manifest's track `index`.
fn stick_anlz(root: &Path, index: usize, extension: &str) -> PathBuf {
    let manifest = Manifest::load(root).unwrap();
    root.join(manifest.tracks[index].anlz_dir.trim_start_matches('/')).join(format!("ANLZ0000.{extension}"))
}

/// Rewrites a stick analysis file the way a player storing an edit would:
/// same file, new cue lists or a new beat grid.
fn edit_on_player(path: &Path, cues: Option<&[ExportCue]>, grid: Option<&[Beat]>) {
    let extended = path.extension().is_some_and(|e| e == "EXT");
    let mut anlz = Anlz::read(path).unwrap();
    if let Some(cues) = cues {
        anlz.sections.retain(|s| !s.is_cue_list());
        anlz.sections.extend(rbl_anlz::cues::sections(cues, extended));
    }
    if let Some(grid) = grid {
        anlz.sections.retain(|s| s.as_beat_grid().is_none());
        anlz.sections.push(rbl_anlz::write::beat_grid_section(grid));
    }
    std::fs::write(path, anlz.to_bytes()).unwrap();
}

fn player_cues() -> Vec<ExportCue> {
    vec![ExportCue { kind: 2, time_ms: 7000, comment: "set on the CDJ".into(), ..Default::default() }]
}

/// The cue lists of the stick file at `path` match `cues` as the export
/// writes them (`PCOB` in a DAT; `PCOB` and `PCO2` in an EXT).
fn has_cues(path: &Path, cues: &[ExportCue]) -> bool {
    let extended = path.extension().is_some_and(|e| e == "EXT");
    let lists: Vec<_> = Anlz::read(path).unwrap().sections.into_iter().filter(|s| s.is_cue_list()).collect();
    lists == rbl_anlz::cues::sections(cues, extended)
}

fn cue_times(anlz: &Anlz) -> Vec<u32> {
    let mut times: Vec<u32> = anlz.cue_entries().iter().map(|c| c.time_ms).collect();
    times.sort_unstable();
    times
}

#[test]
fn an_export_replaces_hot_cues_edited_on_a_player_with_the_librarys() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let t = track(src.path(), 1);
    sync(usb.path(), std::slice::from_ref(&t), &[playlist(10, &[0])]).unwrap();
    let dat = stick_anlz(usb.path(), 0, "DAT");
    let ext = stick_anlz(usb.path(), 0, "EXT");
    edit_on_player(&dat, Some(&player_cues()), None);
    edit_on_player(&ext, Some(&player_cues()), None);
    assert_eq!(cue_times(&Anlz::read(&ext).unwrap()), [7000]);

    // Was: "USB sync conflict: USB cues or beat grids changed since the last
    // sync. Import the USB cues/grids before exporting."
    sync(usb.path(), &[t], &[playlist(10, &[0])]).unwrap();

    assert!(has_cues(&dat, &library_cues()), "the library's cues win on export");
    assert!(has_cues(&ext, &library_cues()));
    assert_eq!(cue_times(&Anlz::read(&ext).unwrap()), [1000, 3000]);
    let check = verify(usb.path()).unwrap();
    assert!(check.is_ok(), "{:?}", check.errors);
}

#[test]
fn an_export_replaces_a_beat_grid_edited_on_a_player_with_the_librarys() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let t = track(src.path(), 1);
    sync(usb.path(), std::slice::from_ref(&t), &[playlist(10, &[0])]).unwrap();
    let dat = stick_anlz(usb.path(), 0, "DAT");
    let shifted = [Beat { beat_number: 1, tempo_x100: 12600, time_ms: 25 }];
    edit_on_player(&dat, None, Some(&shifted));
    assert_eq!(Anlz::read(&dat).unwrap().beat_grid().unwrap(), shifted);

    sync(usb.path(), &[t], &[playlist(10, &[0])]).unwrap();

    assert_eq!(Anlz::read(&dat).unwrap().beat_grid().unwrap(), library_grid(), "the library's grid wins on export");
    assert!(verify(usb.path()).unwrap().is_ok());
}

/// The library's cues changed too: the export still writes the library's,
/// whichever side changed first.
#[test]
fn an_export_writes_the_librarys_new_cues_over_a_player_edit() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let mut t = track(src.path(), 1);
    sync(usb.path(), std::slice::from_ref(&t), &[playlist(10, &[0])]).unwrap();
    edit_on_player(&stick_anlz(usb.path(), 0, "EXT"), Some(&player_cues()), None);
    let changed = vec![ExportCue { kind: 3, time_ms: 9000, ..Default::default() }];
    t.cues = Some(changed.clone());

    sync(usb.path(), &[t], &[playlist(10, &[0])]).unwrap();

    assert_eq!(cue_times(&Anlz::read(&stick_anlz(usb.path(), 0, "EXT")).unwrap()), [9000]);
    assert!(has_cues(&stick_anlz(usb.path(), 0, "DAT"), &changed));
}

/// A player that stores its cues in `exportLibrary.db` (the `cue` table)
/// rather than, or as well as, the analysis files.
#[test]
fn an_export_replaces_onelibrary_cue_rows_added_on_a_player_for_an_exported_track() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let t = track(src.path(), 1);
    sync(usb.path(), std::slice::from_ref(&t), &[playlist(10, &[0])]).unwrap();
    edit(usb.path(), "INSERT INTO cue(content_id,kind,inUsec,cueComment) VALUES(1,2,7000000,'set on the CDJ')");

    // Was: "USB sync conflict: OneLibrary contains cue records that this
    // export would replace. Import the cues in rekordbox first."
    sync(usb.path(), &[t], &[playlist(10, &[0])]).unwrap();

    let db = rbl_onelibrary::ExportLibrary::open_read_only(&rbl_export::export_root(usb.path()).join("rekordbox/exportLibrary.db")).unwrap();
    let mut q = db.connection().prepare("SELECT inUsec FROM cue WHERE content_id=1 ORDER BY inUsec").unwrap();
    let times: Vec<i64> = q.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    assert_eq!(times, [1_000_000, 3_000_000], "the library's cue rows win on export");
}

/// Cue rows a player added to a track that this sync takes off the stick
/// are not being exported over; they would just be lost. That still stops
/// the sync.
#[test]
fn a_sync_still_refuses_to_drop_cue_rows_a_player_added_to_a_track_it_removes() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let tracks = [track(src.path(), 1), track(src.path(), 2)];
    sync(usb.path(), &tracks, &[playlist(10, &[0, 1])]).unwrap();
    let manifest = Manifest::load(usb.path()).unwrap();
    let removed = manifest.tracks.iter().find(|t| t.library_id == 2).unwrap().export_id;
    edit(usb.path(), &format!("INSERT INTO cue(content_id,kind,inUsec,cueComment) VALUES({removed},2,7000000,'set on the CDJ')"));
    let before = rbl_export::snapshot::Snapshot::read(usb.path()).unwrap();

    let result = sync(usb.path(), &tracks[..1], &[playlist(10, &[0])]);

    assert!(matches!(&result, Err(rbl_export::ExportError::Conflict(m)) if m.contains("'Track 2'")), "{result:?}");
    assert_eq!(rbl_export::snapshot::Snapshot::read(usb.path()).unwrap(), before);
}

#[test]
fn removing_a_track_preserves_player_cues_found_only_in_analysis() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let tracks = [track(src.path(), 1), track(src.path(), 2)];
    sync(usb.path(), &tracks, &[playlist(10, &[0, 1])]).unwrap();
    let dat = stick_anlz(usb.path(), 1, "DAT");
    let ext = stick_anlz(usb.path(), 1, "EXT");
    let manifest = Manifest::load(usb.path()).unwrap();
    let audio = usb.path().join(manifest.tracks[1].audio.trim_start_matches('/'));
    let before = rbl_export::snapshot::Snapshot::read(usb.path()).unwrap();

    edit_on_player(&dat, Some(&player_cues()), None);
    edit_on_player(&ext, Some(&player_cues()), None);
    let edited = std::fs::read(&ext).unwrap();
    let removal = || sync(usb.path(), &tracks[..1], &[playlist(10, &[0])]);
    assert!(matches!(removal(), Err(rbl_export::ExportError::Conflict(message)) if message.contains("'Track 2'")));
    assert_eq!(rbl_export::snapshot::Snapshot::read(usb.path()).unwrap(), before);
    assert_eq!(std::fs::read(&ext).unwrap(), edited);
    assert!(audio.exists());

    let shifted = [Beat { beat_number: 1, tempo_x100: 12600, time_ms: 25 }];
    edit_on_player(&dat, Some(&library_cues()), Some(&shifted));
    edit_on_player(&ext, Some(&library_cues()), None);
    // The DAT was already untrusted at preflight because its grid changed.
    // A player can still add a cue there while the export is staging.
    let mut changed = false;
    let raced = export_full(
        usb.path(), &tracks[..1], &[playlist(10, &[0])], &[], None,
        Some(&SyncSource { db_id: 123, tree: vec![rbl_export::SyncNode { id: 10, parent: 0, attribute: 0 }], automatic: false, cloud_db_id: 0 }),
        &mut |progress| {
            if progress.stage == "verifying" && !changed {
                changed = true;
                edit_on_player(&dat, Some(&player_cues()), Some(&shifted));
            }
        },
    );
    assert!(changed);
    assert!(matches!(raced, Err(rbl_export::ExportError::Conflict(message)) if message.contains("'Track 2'")));
    assert!(audio.exists());

    // A grid edit with the original cues still allows intentional removal.
    edit_on_player(&dat, Some(&library_cues()), Some(&shifted));
    assert_eq!(removal().unwrap().removed, 1);
}

#[test]
fn removing_a_track_checks_a_companion_created_after_export() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let mut removed = track(src.path(), 2);
    removed.analysis.retain(|(extension, _)| extension == "DAT");
    let tracks = [track(src.path(), 1), removed];
    sync(usb.path(), &tracks, &[playlist(10, &[0, 1])]).unwrap();
    let ext = stick_anlz(usb.path(), 1, "EXT");
    assert!(!ext.exists());
    std::fs::write(&ext, AnlzBuilder::new().path("/original.mp3").finish()).unwrap();
    edit_on_player(&ext, Some(&player_cues()), None);

    let removal = sync(usb.path(), &tracks[..1], &[playlist(10, &[0])]);
    assert!(matches!(removal, Err(rbl_export::ExportError::Conflict(message)) if message.contains("'Track 2'")));
    assert!(ext.exists());
}

/// A track dropped on one of the stick's playlists from this app's Devices
/// tree after a player stored a cue on another track. The drop writes the
/// stick's record again and leaves the cue where it is, so a later sync that
/// takes that track off must refuse as it does without the drop.
mod after_a_drop {
    use super::*;
    use rbl_export::device_library::{self, Format};
    use rbl_export::snapshot::Snapshot;

    fn drop_on_stick(root: &Path, track: &SourceTrack) {
        let revision = device_library::logical_edit_revision(root).unwrap().expect("both libraries agree");
        let id = device_library::read(root, Format::OneLibrary).unwrap().nodes.iter().find(|n| n.name == "Playlist 10").unwrap().id;
        let options = rbl_export::ExportOptions { expected_catalog_revision: Some(&revision), ..Default::default() };
        let report = rbl_export::add_collection_to_device_playlist(root, Format::OneLibrary, id, std::slice::from_ref(track), 123, false, &options).unwrap();
        assert_eq!(report.tracks_added, 1);
    }

    /// Syncs tracks 1 and 2, makes `edit` to track 2 on the stick, drops
    /// `drops` further tracks, then syncs without track 2. With no drops this
    /// is the safeguard as it stands.
    fn removal_after(drops: usize, edit: &dyn Fn(&Path)) -> (tempfile::TempDir, rbl_export::Result<rbl_export::ExportReport>) {
        let src = tempfile::tempdir().unwrap();
        let usb = tempfile::tempdir().unwrap();
        let tracks: Vec<SourceTrack> = (1..=4).map(|id| track(src.path(), id)).collect();
        sync(usb.path(), &tracks[..2], &[playlist(10, &[0, 1])]).unwrap();
        edit(usb.path());
        for dropped in &tracks[2..2 + drops] {
            drop_on_stick(usb.path(), dropped);
        }
        let before = Snapshot::read(usb.path()).unwrap();
        let result = sync(usb.path(), &tracks[..1], &[playlist(10, &[0])]);
        if result.is_err() {
            assert_eq!(Snapshot::read(usb.path()).unwrap(), before, "a refused sync writes nothing");
        }
        (usb, result)
    }

    fn assert_refused(case: &str, result: &rbl_export::Result<rbl_export::ExportReport>) {
        assert!(matches!(result, Err(rbl_export::ExportError::Conflict(m)) if m.contains("'Track 2'") && m.contains("cue points")), "{case}: {result:?}");
    }

    /// The analysis file of track 2, which the first sync numbered 2.
    fn anlz(root: &Path, extension: &str) -> PathBuf {
        let manifest = Manifest::load(root).unwrap();
        let entry = manifest.tracks.iter().find(|t| t.export_id == 2).unwrap();
        root.join(entry.anlz_dir.trim_start_matches('/')).join(format!("ANLZ0000.{extension}"))
    }

    #[test]
    fn a_cue_row_a_player_added_still_stops_the_sync_that_removes_its_track() {
        for drops in 0..=2 {
            let (_usb, result) = removal_after(drops, &|root| edit(root, "INSERT INTO cue(content_id,kind,inUsec,cueComment) VALUES(2,2,7000000,'set on the CDJ')"));
            assert_refused(&format!("{drops} drops"), &result);
        }
    }

    #[test]
    fn cues_a_player_stored_only_in_analysis_still_stop_the_sync_that_removes_their_track() {
        for drops in 0..=2 {
            let (usb, result) = removal_after(drops, &|root| {
                for extension in ["DAT", "EXT"] { edit_on_player(&anlz(root, extension), Some(&player_cues()), None); }
            });
            assert_refused(&format!("{drops} drops"), &result);
            for extension in ["DAT", "EXT"] { assert!(has_cues(&anlz(usb.path(), extension), &player_cues()), "{drops} drops"); }
        }
    }

    #[test]
    fn cues_in_a_companion_a_player_created_still_stop_the_sync_that_removes_their_track() {
        for drops in 0..=2 {
            let (_usb, result) = removal_after(drops, &|root| {
                let companion = anlz(root, "2EX");
                assert!(!companion.exists());
                let cues = rbl_anlz::cues::sections(&player_cues(), true);
                let mut analysis = Anlz::read(&anlz(root, "EXT")).unwrap();
                analysis.sections.retain(|s| !s.is_cue_list());
                analysis.sections.extend(cues);
                std::fs::write(companion, analysis.to_bytes()).unwrap();
            });
            assert_refused(&format!("{drops} drops"), &result);
        }
    }

    /// An older build's record has the analysis hashes and no cue receipts.
    #[test]
    fn an_older_record_still_stops_the_sync_that_removes_a_players_cue() {
        for drops in 0..=1 {
            let (_usb, result) = removal_after(drops, &|root| {
                let mut manifest = Manifest::load(root).unwrap();
                manifest.generation = None;
                manifest.save(root).unwrap();
                edit_on_player(&anlz(root, "EXT"), Some(&player_cues()), None);
            });
            assert_refused(&format!("{drops} drops"), &result);
        }
    }

    /// Nothing was added on a player, or only a beat grid: the track can be
    /// taken off after a drop as before it.
    #[test]
    fn a_track_without_player_cues_can_still_be_removed_after_a_drop() {
        let shifted = [Beat { beat_number: 1, tempo_x100: 12600, time_ms: 25 }];
        for drops in 0..=2 {
            for grid in [None, Some(&shifted[..])] {
                let (_usb, result) = removal_after(drops, &|root| if grid.is_some() { edit_on_player(&anlz(root, "DAT"), None, grid) });
                assert!(result.is_ok(), "{drops} drops, grid {}: {result:?}", grid.is_some());
            }
        }
    }
}

/// [`track`], with its analysis in library files (as rekordbox keeps it under
/// `share/PIONEER/USBANLZ`) rather than in memory, so a test can take them
/// away.
fn track_with_files(root: &Path, id: u64, cues: Option<Vec<ExportCue>>) -> SourceTrack {
    let mut t = track(root, id);
    let base = root.join(format!("anlz-{id}/ANLZ0000.DAT"));
    std::fs::create_dir_all(base.parent().unwrap()).unwrap();
    for (extension, bytes) in std::mem::take(&mut t.analysis) {
        std::fs::write(base.with_extension(&extension), bytes).unwrap();
    }
    t.analysis_source = Some(base);
    t.cues = cues;
    t
}

/// Deletes the library's analysis files of `t`, as a moved or wiped
/// `USBANLZ` folder (or a track never analysed on this computer) leaves it.
fn lose_library_analysis(t: &SourceTrack) {
    let base = t.analysis_source.as_ref().unwrap();
    for extension in ["DAT", "EXT", "2EX"] {
        let _ = std::fs::remove_file(base.with_extension(extension));
    }
}

fn warning(report: &rbl_export::ExportReport, track_id: u64) -> Option<String> {
    report.warnings.iter().find(|w| w.track_id == track_id).map(|w| w.reason.clone())
}

/// The library has no analysis for a track: the stick's stays, as it did
/// before #522.
#[test]
fn a_sync_keeps_the_sticks_analysis_when_the_library_has_none() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let t = track_with_files(src.path(), 1, Some(library_cues()));
    sync(usb.path(), std::slice::from_ref(&t), &[playlist(10, &[0])]).unwrap();
    lose_library_analysis(&t);

    let report = sync(usb.path(), std::slice::from_ref(&t), &[playlist(10, &[0])]).unwrap();

    assert_eq!(warning(&report, 1).as_deref(), Some("analysis-kept"));
    assert_eq!(Anlz::read(&stick_anlz(usb.path(), 0, "DAT")).unwrap().beat_grid().unwrap(), library_grid());
    assert!(has_cues(&stick_anlz(usb.path(), 0, "EXT"), &library_cues()));
    assert!(verify(usb.path()).unwrap().is_ok());
}

/// The reviewer's data-loss case on PR 523: a player edit makes the stick's
/// analysis "untrusted" (its stamp no longer matches the last sync's), and
/// with no library analysis to write instead, the sync used to delete the
/// stick's waveforms, beat grid and cues. It keeps them, with the library's
/// cues over the player's, as for any exported track.
#[test]
fn a_sync_keeps_a_player_edited_analysis_when_the_library_has_none() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let t = track_with_files(src.path(), 1, Some(library_cues()));
    sync(usb.path(), std::slice::from_ref(&t), &[playlist(10, &[0])]).unwrap();
    let dat = stick_anlz(usb.path(), 0, "DAT");
    let ext = stick_anlz(usb.path(), 0, "EXT");
    let shifted = [Beat { beat_number: 1, tempo_x100: 12600, time_ms: 25 }];
    edit_on_player(&dat, Some(&player_cues()), Some(&shifted));
    edit_on_player(&ext, Some(&player_cues()), None);
    lose_library_analysis(&t);

    let report = sync(usb.path(), std::slice::from_ref(&t), &[playlist(10, &[0])]).unwrap();

    assert_eq!(warning(&report, 1).as_deref(), Some("analysis-kept"));
    assert!(dat.is_file() && ext.is_file(), "the stick's analysis must not be deleted");
    // The library has no grid to export, so the stick's (the player's) stays.
    assert_eq!(Anlz::read(&dat).unwrap().beat_grid().unwrap(), shifted);
    // It does have cues, and on export the library's win.
    assert!(has_cues(&dat, &library_cues()));
    assert!(has_cues(&ext, &library_cues()));
    assert!(verify(usb.path()).unwrap().is_ok());
}

/// A retained manifest is device input. Its analysis directory must not be
/// allowed to pull a parseable ANLZ file from beside the selected USB.
#[test]
fn a_sync_rejects_traversal_in_a_retained_analysis_directory() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let outside = tempfile::tempdir_in(usb.path().parent().unwrap()).unwrap();
    let t = track_with_files(src.path(), 1, Some(library_cues()));
    sync(usb.path(), std::slice::from_ref(&t), &[playlist(10, &[0])]).unwrap();
    for extension in ["DAT", "EXT"] {
        std::fs::copy(stick_anlz(usb.path(), 0, extension), outside.path().join(format!("ANLZ0000.{extension}"))).unwrap();
    }
    let mut manifest = Manifest::load(usb.path()).unwrap();
    manifest.tracks[0].anlz_dir = format!("../{}", outside.path().file_name().unwrap().to_string_lossy());
    manifest.generation = None;
    manifest.save(usb.path()).unwrap();
    lose_library_analysis(&t);
    let before = rbl_export::snapshot::Snapshot::read(usb.path()).unwrap();

    let result = sync(usb.path(), &[t], &[playlist(10, &[0])]);

    assert!(matches!(&result, Err(rbl_export::ExportError::Conflict(_))), "{result:?}");
    assert_eq!(rbl_export::snapshot::Snapshot::read(usb.path()).unwrap(), before);
}

/// DAT, EXT and 2EX are loaded by replacing the base extension. Each one
/// needs its own boundary check, including optional companions.
#[cfg(unix)]
#[test]
fn a_sync_rejects_an_outside_symlink_in_any_analysis_companion() {
    use std::os::unix::fs::symlink;

    for escaped_extension in ["DAT", "EXT", "2EX"] {
        let src = tempfile::tempdir().unwrap();
        let usb = common::stick();
        let outside = tempfile::tempdir().unwrap();
        let t = track_with_files(src.path(), 1, Some(library_cues()));
        sync(usb.path(), std::slice::from_ref(&t), &[playlist(10, &[0])]).unwrap();
        let alternate = usb.path().join("alternate-analysis");
        std::fs::create_dir(&alternate).unwrap();
        for extension in ["DAT", "EXT"] {
            std::fs::copy(stick_anlz(usb.path(), 0, extension), alternate.join(format!("ANLZ0000.{extension}"))).unwrap();
        }
        let escaped = alternate.join(format!("ANLZ0000.{escaped_extension}"));
        if escaped.exists() { std::fs::remove_file(&escaped).unwrap(); }
        let external_file = outside.path().join(format!("ANLZ0000.{escaped_extension}"));
        std::fs::copy(stick_anlz(usb.path(), 0, "DAT"), &external_file).unwrap();
        symlink(&external_file, &escaped).unwrap();
        let mut manifest = Manifest::load(usb.path()).unwrap();
        manifest.tracks[0].anlz_dir = "/alternate-analysis".into();
        manifest.generation = None;
        manifest.save(usb.path()).unwrap();
        lose_library_analysis(&t);
        let before = rbl_export::snapshot::Snapshot::read(usb.path()).unwrap();

        let result = sync(usb.path(), &[t], &[playlist(10, &[0])]);

        assert!(matches!(&result, Err(rbl_export::ExportError::Conflict(_))), "{escaped_extension}: {result:?}");
        assert_eq!(rbl_export::snapshot::Snapshot::read(usb.path()).unwrap(), before);
    }
}

/// No library analysis and no library cues: the player's cues are all there
/// is, and the sync leaves them.
#[test]
fn a_sync_keeps_player_cues_when_the_library_has_no_analysis_or_cues() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let t = track_with_files(src.path(), 1, None);
    sync(usb.path(), std::slice::from_ref(&t), &[playlist(10, &[0])]).unwrap();
    let ext = stick_anlz(usb.path(), 0, "EXT");
    edit_on_player(&ext, Some(&player_cues()), None);
    lose_library_analysis(&t);

    sync(usb.path(), std::slice::from_ref(&t), &[playlist(10, &[0])]).unwrap();

    assert!(stick_anlz(usb.path(), 0, "DAT").is_file());
    assert_eq!(cue_times(&Anlz::read(&ext).unwrap()), [7000]);
    assert!(verify(usb.path()).unwrap().is_ok());
}

/// A stick analysis file that no longer parses is not kept: there is
/// nothing in it to save, and the databases must not name it.
#[test]
fn a_sync_drops_an_unreadable_stick_analysis_when_the_library_has_none() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let t = track_with_files(src.path(), 1, Some(library_cues()));
    sync(usb.path(), std::slice::from_ref(&t), &[playlist(10, &[0])]).unwrap();
    std::fs::write(stick_anlz(usb.path(), 0, "DAT"), b"not an analysis file").unwrap();
    lose_library_analysis(&t);

    let report = sync(usb.path(), std::slice::from_ref(&t), &[playlist(10, &[0])]).unwrap();

    assert_eq!(warning(&report, 1).as_deref(), Some("analysis-unavailable"));
    assert!(verify(usb.path()).unwrap().is_ok());
}

/// The refusal for a player's cue row on a track the sync removes names the
/// track, comes before any copy, and clears once the user does what it asks.
#[test]
fn the_removed_track_cue_refusal_names_the_track_and_can_be_cleared() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let tracks = [track(src.path(), 1), track(src.path(), 2), track(src.path(), 3)];
    sync(usb.path(), &tracks[..2], &[playlist(10, &[0, 1])]).unwrap();
    let manifest = Manifest::load(usb.path()).unwrap();
    let removed = manifest.tracks.iter().find(|t| t.library_id == 2).unwrap().export_id;
    edit(usb.path(), &format!("INSERT INTO cue(content_id,kind,inUsec,cueComment) VALUES({removed},2,7000000,'set on the CDJ')"));

    // Track 3 is new, so a late refusal would have copied it first.
    let mut stages = Vec::new();
    let result = export_full(usb.path(), &[tracks[0].clone(), tracks[2].clone()], &[playlist(10, &[0, 1])], &[], None,
        Some(&SyncSource { db_id: 123, tree: vec![rbl_export::SyncNode { id: 10, parent: 0, attribute: 0 }], automatic: false, cloud_db_id: 0 }),
        &mut |p| stages.push(p.stage));
    let Err(rbl_export::ExportError::Conflict(message)) = result else { panic!("{result:?}") };
    assert!(message.contains("'Track 2'"), "{message}");
    assert!(message.contains("Keep a playlist that holds it in the sync"), "{message}");
    assert!(!stages.contains(&"copying"), "refused only after copying: {stages:?}");

    // Way out 1: keep it in the sync. The library's cues then replace the row.
    sync(usb.path(), &tracks, &[playlist(10, &[0, 1, 2])]).unwrap();

    // Way out 2: delete it from the USB (in rekordbox, which takes its cue
    // rows with it), then sync without it.
    let manifest = Manifest::load(usb.path()).unwrap();
    let removed = manifest.tracks.iter().find(|t| t.library_id == 2).unwrap().export_id;
    edit(usb.path(), &format!("INSERT INTO cue(content_id,kind,inUsec,cueComment) VALUES({removed},2,8000000,'again')"));
    assert!(sync(usb.path(), &[tracks[0].clone(), tracks[2].clone()], &[playlist(10, &[0, 1])]).is_err());
    edit(usb.path(), &format!("DELETE FROM cue WHERE content_id={removed}"));
    sync(usb.path(), &[tracks[0].clone(), tracks[2].clone()], &[playlist(10, &[0, 1])]).unwrap();
    assert!(verify(usb.path()).unwrap().is_ok());
}
