//! End-to-end: write an export to a temp directory, then read it back the way
//! a player would.
#![allow(clippy::pedantic, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::PathBuf;

use rbl_export::{export, verify, SourcePlaylist, SourceTrack};

/// Writes a dummy audio file and returns a track that points at it.
fn track(dir: &std::path::Path, n: u32, title: &str, artist: &str) -> SourceTrack {
    let path = dir.join(format!("source-{n}.mp3"));
    std::fs::write(&path, vec![n as u8; 2048]).unwrap();
    SourceTrack {
        source_path: path,
        title: title.into(),
        artist: artist.into(),
        album: "Single".into(),
        genre: "House".into(),
        key: "Am".into(),
        bpm_x100: 12_800,
        duration_sec: 300,
        rating: 4,
        date_added: "2026-09-06".into(),
        analysis: vec![("DAT".into(), rbl_anlz::AnlzBuilder::new().path("/x.mp3").finish())],
        ..SourceTrack::default()
    }
}

#[test]
fn mp4_export_types_follow_the_final_container_after_optional_conversion() {
    let src = tempfile::tempdir().unwrap();
    let path = src.path().join("container.mp4");
    let original = include_bytes!("../../rbl-db/tests/fixtures/silent.m4a");
    std::fs::write(&path, original).unwrap();
    for (compatibility, expected, extension) in [(None, 3, "mp4"), (Some(rbl_export::CompatibilityFormat::Wav), 11, "wav")] {
        let dest = common::stick();
        let source = SourceTrack { id: 1, source_path: path.clone(), title: "Container".into(), ..Default::default() };
        let options = rbl_export::ExportOptions { compatibility, ..Default::default() };
        let report = rbl_export::export_with_options(dest.path(), std::slice::from_ref(&source), &[], &[], &options, &mut |_| {}).unwrap();
        assert!(report.verified);
        let manifest = rbl_export::Manifest::load(dest.path()).unwrap();
        assert!(manifest.tracks[0].audio.ends_with(extension));
        let bytes = std::fs::read(dest.path().join("PIONEER/rekordbox/export.pdb")).unwrap();
        let pdb = rbl_pdb::Pdb::parse(&bytes).unwrap();
        let row = pdb.rows(pdb.table(rbl_pdb::PageType::Tracks).unwrap())[0];
        assert_eq!(pdb.u2_at(row, 0x5a), expected);
        let one = rbl_onelibrary::ExportLibrary::open_read_only(&dest.path().join("PIONEER/rekordbox/exportLibrary.db")).unwrap();
        let kind: u16 = one.connection().query_row("SELECT fileType FROM content", [], |row| row.get(0)).unwrap();
        assert_eq!(kind, expected);
        let repeat = rbl_export::export_with_options(dest.path(), &[source], &[], &[], &options, &mut |_| {}).unwrap();
        assert!(repeat.up_to_date);
        assert_eq!(repeat.bytes_copied, 0);
        assert_eq!(std::fs::read(&path).unwrap(), original);
    }
}

#[test]
fn writes_a_tree_a_player_can_browse() {
    let src = tempfile::tempdir().unwrap();
    let dest = common::stick();
    let tracks = vec![
        track(src.path(), 1, "All U Need", "TRIODE"),
        track(src.path(), 2, "The Abyss", "ARTBAT"),
    ];
    let playlists = vec![SourcePlaylist { name: "Melodic Vox".into(), track_indices: vec![0, 1], ..Default::default() }];

    let report = export(dest.path(), &tracks, &playlists).unwrap();
    assert_eq!(report.tracks, 2);
    assert_eq!(report.playlists, 1);
    assert_eq!(report.analysis_files, 2);
    assert!(report.skipped.is_empty());

    // The layout a CDJ expects.
    assert!(dest.path().join("PIONEER/rekordbox/export.pdb").is_file());
    assert!(dest.path().join("Contents/TRIODE/Single/source-1.mp3").is_file());
    assert!(dest.path().join("Contents/ARTBAT/Single/source-2.mp3").is_file());

    let check = verify(dest.path()).unwrap();
    assert!(check.parsed);
    assert_eq!(check.tracks, 2);
    assert_eq!(check.playlists, 1);
    assert_eq!(check.playlist_entries, 2);
    assert_eq!(check.audio_present, 2, "every track must point at audio that exists");
    assert_eq!(check.analysis_present, 2);
    assert!(check.is_ok());
}

/// #844: syncing to Windows previously failed every stick at once with
/// `ERROR_INVALID_NAME` ("The filename, directory name, or volume label
/// syntax is incorrect.", os error 123) when an artist or album was named
/// exactly a reserved Windows device name, because `Contents/<artist>/<album>`
/// then collided with a name `CreateDirectory` refuses outright.
#[test]
fn an_artist_or_album_named_a_windows_reserved_device_name_still_exports() {
    let src = tempfile::tempdir().unwrap();
    let dest = common::stick();
    let path = src.path().join("source-1.mp3");
    std::fs::write(&path, vec![1_u8; 2048]).unwrap();
    let track = SourceTrack {
        source_path: path,
        title: "Reserved".into(),
        artist: "CON".into(),
        album: "AUX".into(),
        genre: "House".into(),
        key: "Am".into(),
        bpm_x100: 12_800,
        duration_sec: 300,
        rating: 4,
        date_added: "2026-09-06".into(),
        analysis: vec![("DAT".into(), rbl_anlz::AnlzBuilder::new().path("/x.mp3").finish())],
        ..SourceTrack::default()
    };

    let report = export(dest.path(), &[track], &[]).unwrap();
    assert_eq!(report.tracks, 1);
    assert!(report.skipped.is_empty());
    assert!(report.failed.is_empty());
    assert!(dest.path().join("Contents/_CON/_AUX/source-1.mp3").is_file());

    let check = verify(dest.path()).unwrap();
    assert!(check.is_ok());
}

#[test]
fn hfs_export_uses_hidden_filesystem_and_database_paths() {
    let src = tempfile::tempdir().unwrap();
    let dest = common::stick();
    let tracks = [track(src.path(), 1, "Hidden", "Artist")];
    rbl_export::export_with_options(
        dest.path(),
        &tracks,
        &[],
        &[],
        &rbl_export::ExportOptions {
            root: Some(rbl_export::ExportRoot::Hidden),
            ..Default::default()
        },
        &mut |_| {},
    )
    .unwrap();

    assert!(dest.path().join(".PIONEER/rekordbox/export.pdb").is_file());
    assert!(dest.path().join(".PIONEER/rekordbox/exportLibrary.db").is_file());
    assert!(dest.path().join(".PIONEER/USBANLZ").is_dir());
    assert!(!dest.path().join("PIONEER").exists());

    let snapshot = rbl_export::snapshot::Snapshot::read(dest.path()).unwrap();
    let legacy = snapshot.legacy.unwrap();
    let one = snapshot.one.unwrap();
    assert_eq!(legacy, one, "both exported databases use the same paths");
    assert!(legacy.tracks[0].analysis.starts_with("/.PIONEER/USBANLZ/"), "{}", legacy.tracks[0].analysis);
    assert!(rbl_export::verify(dest.path()).unwrap().is_ok());
}

#[test]
fn metadata_survives_the_round_trip() {
    let src = tempfile::tempdir().unwrap();
    let dest = common::stick();
    let mut t = track(src.path(), 1, "Ébano — Tiësto Remix", "Tiësto");
    t.comment = "8A - C - 128".into();
    t.bpm_x100 = 12_345;
    t.key = "Ebm".into();

    export(dest.path(), &[t], &[]).unwrap();

    let bytes = std::fs::read(dest.path().join("PIONEER/rekordbox/export.pdb")).unwrap();
    let pdb = rbl_pdb::Pdb::parse(&bytes).unwrap();
    let rows = pdb.track_rows(pdb.table(rbl_pdb::PageType::Tracks).unwrap());
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].title, "Ébano — Tiësto Remix");
    assert_eq!(rows[0].tempo_x100, 12_345);
    assert_eq!(rows[0].comment, "8A - C - 128");

    // The key and artist tables must carry the names, referenced by id.
    let keys = pdb.named_rows(pdb.table(rbl_pdb::PageType::Keys).unwrap());
    assert!(keys.iter().any(|k| k.name == "Ebm"), "{keys:?}");
    let artists = pdb.named_rows(pdb.table(rbl_pdb::PageType::Artists).unwrap());
    assert!(artists.iter().any(|a| a.name == "Tiësto"), "{artists:?}");
}

#[test]
fn verification_rejects_player_incompatible_records_and_sync_repairs_them() {
    let src = tempfile::tempdir().unwrap();
    let dest = common::stick();
    let mut t = track(src.path(), 1, "Kept", "Artist");
    t.id = 1;
    let tracks = vec![t];
    let playlists = vec![SourcePlaylist {
        id: 1, name: "Playlist".into(), track_indices: vec![0], ..Default::default()
    }];
    export(dest.path(), &tracks, &playlists).unwrap();
    let path = dest.path().join("PIONEER/rekordbox/export.pdb");
    for (field, message) in [(0, "record subtype"), (0x56, "record trailer"), (0x5a, "audio format"), (0x5c, "record trailer")] {
        let mut bytes = std::fs::read(&path).unwrap();
        let parsed = rbl_pdb::Pdb::parse(&bytes).unwrap();
        let offset = parsed.rows(parsed.table(rbl_pdb::PageType::Tracks).unwrap())[0].offset;
        bytes[offset + field..offset + field + 2].fill(0);
        std::fs::write(&path, bytes).unwrap();
        let bad = verify(dest.path()).unwrap();
        assert_eq!(bad.tracks, 1, "semantic read-back still sees the track");
        assert_eq!(bad.playlist_entries, 1);
        assert!(!bad.is_ok());
        assert!(bad.errors.iter().any(|e| e.contains(message)), "{:?}", bad.errors);

        // Existing broken exports must remain readable for reconciliation,
        // so a normal re-sync can repair them without clearing the stick.
        export(dest.path(), &tracks, &playlists).unwrap();
        let repaired = verify(dest.path()).unwrap();
        assert!(repaired.is_ok(), "{:?}", repaired.errors);
        assert_eq!(repaired.tracks, 1);
        assert_eq!(repaired.playlist_entries, 1);
    }
}

#[test]
fn every_export_carries_rekordboxs_eight_colours() {
    let src = tempfile::tempdir().unwrap();
    let dest = common::stick();
    export(dest.path(), &[track(src.path(), 1, "T", "A")], &[]).unwrap();

    let bytes = std::fs::read(dest.path().join("PIONEER/rekordbox/export.pdb")).unwrap();
    let pdb = rbl_pdb::Pdb::parse(&bytes).unwrap();
    let colors = pdb.named_rows(pdb.table(rbl_pdb::PageType::Colors).unwrap());
    let names: Vec<String> = colors.into_iter().map(|c| c.name).collect();
    assert_eq!(
        names,
        vec!["Pink", "Red", "Orange", "Yellow", "Green", "Aqua", "Blue", "Purple"]
    );
}

#[test]
fn a_missing_source_file_skips_that_track_rather_than_failing_the_export() {
    let src = tempfile::tempdir().unwrap();
    let dest = common::stick();
    let good = track(src.path(), 1, "Present", "A");
    let mut bad = track(src.path(), 2, "Missing", "B");
    bad.source_path = PathBuf::from("/definitely/not/here.mp3");

    let report = export(dest.path(), &[good, bad], &[]).unwrap();
    assert_eq!(report.tracks, 1);
    assert_eq!(report.skipped, vec!["Missing".to_owned()]);
    assert!(verify(dest.path()).unwrap().is_ok());
}

/// Win32 reserves COM/LPT followed by Latin-1 superscript 1, 2 or 3,
/// including extensions. Only generated path components change: both
/// database formats keep the original metadata and agree with ANLZ PPTH.
#[test]
fn superscript_device_names_are_escaped_in_generated_paths_and_reused() {
    let src = tempfile::tempdir().unwrap();
    let dest = common::stick();
    let mut reserved = track(src.path(), 1, "Reserved superscripts", "COM¹");
    reserved.album = "lpt²".into();
    let mut allowed = track(src.path(), 2, "Allowed Unicode", "COM⁴");
    allowed.album = "LPT⁵".into();
    let tracks = [reserved, allowed];
    let originals: Vec<_> = tracks.iter().map(|track| std::fs::read(&track.source_path).unwrap()).collect();
    assert!(export(dest.path(), &tracks, &[]).unwrap().verified);
    let manifest = rbl_export::Manifest::load(dest.path()).unwrap();
    assert_eq!(manifest.tracks[0].audio, "/Contents/_COM¹/_lpt²/source-1.mp3");
    assert_eq!(manifest.tracks[1].audio, "/Contents/COM⁴/LPT⁵/source-2.mp3");
    let snapshot = rbl_export::snapshot::Snapshot::read(dest.path()).unwrap();
    assert_eq!(snapshot.legacy, snapshot.one);
    let exported = &snapshot.legacy.as_ref().unwrap().tracks;
    assert_eq!(exported[0].artist, "COM¹");
    assert_eq!(exported[0].album, "lpt²");
    let mut before = Vec::new();
    for (index, entry) in manifest.tracks.iter().enumerate() {
        assert_eq!(exported[index].path, entry.audio);
        let audio = dest.path().join(entry.audio.trim_start_matches('/'));
        assert_eq!(std::fs::read(&audio).unwrap(), originals[index]);
        before.push((audio.clone(), std::fs::read(&audio).unwrap(), std::fs::metadata(&audio).unwrap().modified().unwrap()));
        for extension in &entry.analysis_extensions {
            let path = dest.path().join(entry.anlz_dir.trim_start_matches('/')).join(format!("ANLZ0000.{extension}"));
            assert_eq!(rbl_anlz::Anlz::read(&path).unwrap().path().as_deref(), Some(entry.audio.as_str()));
            before.push((path.clone(), std::fs::read(&path).unwrap(), std::fs::metadata(&path).unwrap().modified().unwrap()));
        }
    }
    assert!(verify(dest.path()).unwrap().is_ok());
    let again = export(dest.path(), &tracks, &[]).unwrap();
    assert!(again.up_to_date);
    assert_eq!((again.bytes_copied, again.analysis_files), (0, 0));
    for (path, bytes, modified) in before {
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(std::fs::metadata(path).unwrap().modified().unwrap(), modified);
    }
    for (track, bytes) in tracks.iter().zip(originals) {
        assert_eq!(std::fs::read(&track.source_path).unwrap(), bytes);
    }
}

// Only metadata contains reserved names; source files are ordinary files on
// every platform. Never try to open a console-device alias as a source.
#[test]
fn console_device_metadata_exports_with_safe_collision_paths_and_repeat() {
    let src = tempfile::tempdir().unwrap();
    let dest = common::stick();
    let mut tracks = Vec::new();
    for id in [1, 2, 3] {
        let directory = src.path().join(format!("source-{id}"));
        std::fs::create_dir(&directory).unwrap();
        let (artist, album) = match id {
            1 => ("CONIN$", "conout$"),
            // An ordinary name already spelling the escaped path collides
            // with it, but still keeps its own metadata and distinct audio.
            2 => ("_CONIN$", "_conout$"),
            _ => ("CONIN$ Band", "CONOUT$X"),
        };
        let mut t = track(&directory, id, "Console name fixture", artist);
        t.id = u64::from(id);
        t.album = album.into();
        let source = directory.join("ordinary.mp3");
        std::fs::rename(&t.source_path, &source).unwrap();
        t.source_path = source;
        tracks.push(t);
    }
    let originals: Vec<_> = tracks.iter().map(|t| (std::fs::read(&t.source_path).unwrap(), std::fs::metadata(&t.source_path).unwrap().modified().unwrap())).collect();
    assert!(export(dest.path(), &tracks, &[]).unwrap().verified);
    let manifest = rbl_export::Manifest::load(dest.path()).unwrap();
    assert_eq!(manifest.tracks.iter().map(|entry| entry.audio.as_str()).collect::<Vec<_>>(), [
        "/Contents/_CONIN$/_conout$/ordinary.mp3",
        "/Contents/_CONIN$/_conout$/ordinary-2.mp3",
        "/Contents/CONIN$ Band/CONOUT$X/ordinary.mp3",
    ]);
    let snapshot = rbl_export::snapshot::Snapshot::read(dest.path()).unwrap();
    assert_eq!(snapshot.legacy, snapshot.one);
    let mut before = Vec::new();
    for (index, entry) in manifest.tracks.iter().enumerate() {
        let row = &snapshot.legacy.as_ref().unwrap().tracks[index];
        assert_eq!((&row.artist, &row.album, &row.path), (&tracks[index].artist, &tracks[index].album, &entry.audio));
        let audio = dest.path().join(entry.audio.trim_start_matches('/'));
        assert_eq!(std::fs::read(&audio).unwrap(), originals[index].0);
        before.push((audio.clone(), std::fs::read(&audio).unwrap(), std::fs::metadata(&audio).unwrap().modified().unwrap()));
        for extension in &entry.analysis_extensions {
            let path = dest.path().join(entry.anlz_dir.trim_start_matches('/')).join(format!("ANLZ0000.{extension}"));
            assert_eq!(rbl_anlz::Anlz::read(&path).unwrap().path().as_deref(), Some(entry.audio.as_str()));
            before.push((path.clone(), std::fs::read(&path).unwrap(), std::fs::metadata(&path).unwrap().modified().unwrap()));
        }
    }
    assert!(verify(dest.path()).unwrap().is_ok());
    let again = export(dest.path(), &tracks, &[]).unwrap();
    assert!(again.up_to_date);
    assert_eq!((again.bytes_copied, again.analysis_files), (0, 0));
    for (path, bytes, modified) in before {
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(std::fs::metadata(path).unwrap().modified().unwrap(), modified);
    }
    for (t, (bytes, modified)) in tracks.iter().zip(originals) {
        assert_eq!(std::fs::read(&t.source_path).unwrap(), bytes);
        assert_eq!(std::fs::metadata(&t.source_path).unwrap().modified().unwrap(), modified);
    }
}

#[test]
fn truncated_reserved_components_export_with_safe_paths_and_stable_receipts() {
    let src = tempfile::tempdir().unwrap();
    let dest = common::stick();
    let mut tracks = Vec::new();
    let name = format!("CON{}x.mp3", " ".repeat(113));
    for id in [1, 2] {
        let directory = src.path().join(format!("source-{id}"));
        std::fs::create_dir(&directory).unwrap();
        let mut t = track(&directory, id, "Truncation fixture", &format!("CON{}Band", " ".repeat(45)));
        t.id = u64::from(id);
        t.album = format!("LPT¹{}Band", " ".repeat(44));
        let source = directory.join(&name); // A valid, non-reserved source basename.
        std::fs::rename(&t.source_path, &source).unwrap();
        t.source_path = source;
        tracks.push(t);
    }
    let originals: Vec<_> = tracks.iter().map(|t| (std::fs::read(&t.source_path).unwrap(), std::fs::metadata(&t.source_path).unwrap().modified().unwrap())).collect();
    assert!(export(dest.path(), &tracks, &[]).unwrap().verified);
    let manifest = rbl_export::Manifest::load(dest.path()).unwrap();
    assert_eq!(manifest.tracks[0].audio, "/Contents/_CON/_LPT¹/_CON.mp3");
    assert_eq!(manifest.tracks[1].audio, "/Contents/_CON/_LPT¹/_CON-2.mp3");
    let snapshot = rbl_export::snapshot::Snapshot::read(dest.path()).unwrap();
    assert_eq!(snapshot.legacy, snapshot.one);
    let mut before = Vec::new();
    for (index, entry) in manifest.tracks.iter().enumerate() {
        let row = &snapshot.legacy.as_ref().unwrap().tracks[index];
        assert_eq!((&row.artist, &row.album, &row.path), (&tracks[index].artist, &tracks[index].album, &entry.audio));
        let audio = dest.path().join(entry.audio.trim_start_matches('/'));
        assert_eq!(std::fs::read(&audio).unwrap(), originals[index].0);
        before.push((audio.clone(), std::fs::read(&audio).unwrap(), std::fs::metadata(&audio).unwrap().modified().unwrap()));
        for extension in &entry.analysis_extensions {
            let path = dest.path().join(entry.anlz_dir.trim_start_matches('/')).join(format!("ANLZ0000.{extension}"));
            assert_eq!(rbl_anlz::Anlz::read(&path).unwrap().path().as_deref(), Some(entry.audio.as_str()));
            before.push((path.clone(), std::fs::read(&path).unwrap(), std::fs::metadata(&path).unwrap().modified().unwrap()));
        }
    }
    assert!(verify(dest.path()).unwrap().is_ok());
    let again = export(dest.path(), &tracks, &[]).unwrap();
    assert!(again.up_to_date);
    assert_eq!((again.bytes_copied, again.analysis_files), (0, 0));
    for (path, bytes, modified) in before {
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(std::fs::metadata(path).unwrap().modified().unwrap(), modified);
    }
    for (t, (bytes, modified)) in tracks.iter().zip(originals) {
        assert_eq!(std::fs::read(&t.source_path).unwrap(), bytes);
        assert_eq!(std::fs::metadata(&t.source_path).unwrap().modified().unwrap(), modified);
    }
}

#[test]
fn names_that_fat32_cannot_hold_are_made_safe() {
    let src = tempfile::tempdir().unwrap();
    let dest = common::stick();
    let mut t = track(src.path(), 1, "Title", "AC/DC: Live?");
    t.album = "Best of *".into();
    export(dest.path(), &[t], &[]).unwrap();

    assert!(dest.path().join("Contents/AC_DC_ Live_/Best of _/source-1.mp3").is_file());
    // And the database must point at exactly where the file landed.
    assert!(verify(dest.path()).unwrap().is_ok());
}

#[test]
fn a_large_export_keeps_every_track_and_playlist_entry() {
    let src = tempfile::tempdir().unwrap();
    let dest = common::stick();
    let tracks: Vec<SourceTrack> = (1..=300)
        .map(|i| track(src.path(), i, &format!("Track {i:03}"), &format!("Artist {}", i % 20)))
        .collect();
    let playlists = vec![
        SourcePlaylist { name: "All".into(), track_indices: (0..300).collect(), ..Default::default() },
        SourcePlaylist { name: "First ten".into(), track_indices: (0..10).collect(), ..Default::default() },
    ];

    let report = export(dest.path(), &tracks, &playlists).unwrap();
    assert_eq!(report.tracks, 300);

    let check = verify(dest.path()).unwrap();
    assert_eq!(check.tracks, 300, "tracks must survive spanning pages");
    assert_eq!(check.playlists, 2);
    assert_eq!(check.playlist_entries, 310);
    assert_eq!(check.audio_present, 300);
    assert!(check.missing_audio.is_empty());
}

/// Every data page of a stick's `export.pdb` keeps rekordbox's `DeviceSQL`
/// record of its last write inside its own row index: `0x20` rows counted
/// from row group `0x22 / 16` in the groups' second words [static:
/// rekordbox 7.2.19 `_TE_PSmgrClearDirtyBits` @0x102f694d4]. A playlist of
/// a few hundred entries fills a page past 255 rows, which rbxport headed
/// with the row count in both words; rekordbox, walking from past the last
/// group, ran off the page and crashed (#349).
#[test]
fn every_export_pdb_page_keeps_rekordboxs_write_record_on_the_page() {
    let src = tempfile::tempdir().unwrap();
    let dest = common::stick();
    let tracks: Vec<SourceTrack> = (1..=300).map(|i| track(src.path(), i, &format!("Track {i:03}"), "A")).collect();
    let playlists = vec![SourcePlaylist { name: "All".into(), track_indices: (0..300).collect(), ..Default::default() }];
    export(dest.path(), &tracks, &playlists).unwrap();

    let bytes = std::fs::read(dest.path().join("PIONEER/rekordbox/export.pdb")).unwrap();
    let page_size = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
    let word = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]);
    let mut full_pages = 0;
    for at in (page_size..bytes.len()).step_by(page_size) {
        if bytes[at + 0x1b] & 0x40 != 0 || bytes[at + 0x1b] == 0 {
            continue; // an index page or an empty candidate
        }
        let packed = u32::from_le_bytes([bytes[at + 0x18], bytes[at + 0x19], bytes[at + 0x1a], 0]);
        let (length, present) = (packed & 0x1fff, packed >> 13);
        assert_eq!(length, present, "page {}: every row is present", at / page_size);
        if length > 0xff {
            full_pages += 1;
        }
        let groups = length.div_ceil(16) as usize;
        let mut count = word(at + 0x20) & 0x3fff;
        let mut group = usize::from(word(at + 0x22) & 0x3fff) / 16;
        while count != 0 && count != 0x1fff {
            assert!(group < groups, "page {}: rekordbox's walk leaves the row index", at / page_size);
            count = count.wrapping_sub(word(at + page_size - group * 0x24 - 2).count_ones() as u16) & 0x3fff;
            group += 1;
        }
    }
    assert!(full_pages > 0, "the export needs a page of more than 255 rows");
    assert_eq!(verify(dest.path()).unwrap().playlist_entries, 300);
}

#[test]
fn an_empty_export_writes_two_valid_empty_libraries() {
    let dest = common::stick();
    export(dest.path(), &[], &[]).unwrap();
    assert!(verify(dest.path()).unwrap().is_ok());
}

#[test]
fn analysis_files_land_where_the_database_says_they_do() {
    let src = tempfile::tempdir().unwrap();
    let dest = common::stick();
    export(dest.path(), &[track(src.path(), 1, "T", "A")], &[]).unwrap();

    let bytes = std::fs::read(dest.path().join("PIONEER/rekordbox/export.pdb")).unwrap();
    let pdb = rbl_pdb::Pdb::parse(&bytes).unwrap();
    let rows = pdb.track_rows(pdb.table(rbl_pdb::PageType::Tracks).unwrap());
    let analyze = &rows[0].analyze_path;
    assert!(analyze.starts_with("/PIONEER/USBANLZ/"), "{analyze}");
    assert!(analyze.ends_with("ANLZ0000.DAT"), "{analyze}");

    let on_disk = dest.path().join(analyze.trim_start_matches('/'));
    assert!(on_disk.is_file(), "the database points at {analyze}, which does not exist");
    // And it must still be a valid analysis file.
    let analysis = rbl_anlz::parse(&std::fs::read(&on_disk).unwrap()).unwrap();
    assert!(analysis.section(b"PVBR").is_some(), "an export repairs pre-RBX-18 DAT files");
    assert_eq!(analysis.sections.iter().filter(|section| section.tag == rbl_core::FourCc::new(b"PPTH")).count(), 1);
}

#[test]
fn an_export_carries_a_readable_export_library_beside_the_pdb() {
    // A player never opens this file; rekordbox does, to read a stick back.
    let dir = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let tracks = vec![
        track(source.path(), 1, "The Abyss", "ARTBAT"),
        track(source.path(), 2, "Take Me Home", "MORTEN"),
    ];
    let playlists = vec![rbl_export::SourcePlaylist {
        name: "Friday".to_owned(),
        track_indices: vec![1, 0],
        ..Default::default()
    }];

    let report = rbl_export::export(dir.path(), &tracks, &playlists).expect("export");
    assert!(report.one_library, "the report must say it was written");

    let path = dir.path().join("PIONEER/rekordbox/exportLibrary.db");
    assert!(path.exists(), "exportLibrary.db is missing");

    let db = rbl_onelibrary::ExportLibrary::open_read_only(&path).expect("open");
    assert_eq!(db.count("content").unwrap(), 2);
    assert_eq!(db.count("playlist").unwrap(), 1);
    assert_eq!(db.count("playlist_content").unwrap(), 2);

    // The two databases must agree: the playlist order here is the order the
    // export was asked for, not the order the tracks were listed in.
    let mut stmt = db
        .connection()
        .prepare("SELECT content_id FROM playlist_content WHERE playlist_id = 1 ORDER BY sequenceNo")
        .unwrap();
    let order: Vec<i64> =
        stmt.query_map([], |r| r.get(0)).unwrap().filter_map(Result::ok).collect();
    assert_eq!(order, vec![2, 1]);

    // And a path in one is the same path as in the other.
    let audio: String = db
        .connection()
        .query_row("SELECT path FROM content WHERE content_id = 1", [], |r| r.get(0))
        .unwrap();
    assert!(audio.starts_with("/Contents/"), "{audio}");
    assert!(dir.path().join(audio.trim_start_matches('/')).exists(), "{audio} is not on the stick");
}

#[test]
fn fresh_exports_do_not_force_a_sub_column_in_either_library() {
    for empty in [true, false] {
        let src = tempfile::tempdir().unwrap();
        let dest = common::stick();
        if empty {
            assert!(rbl_export::create_library(dest.path(), None, &[], None).unwrap());
        } else {
            export(dest.path(), &[track(src.path(), 1, "One", "A")], &[]).unwrap();
        }
        assert_sub_column(dest.path(), None);
    }
}

fn assert_sub_column(dest: &std::path::Path, expected: Option<i64>) {
    let settings = rbl_onelibrary::settings::StickSettings::read(
        &dest.join("PIONEER/rekordbox/exportLibrary.db"),
    ).unwrap();
    assert_eq!(settings.sub_column, expected, "OneLibrary column");

    let bytes = std::fs::read(dest.join("PIONEER/rekordbox/export.pdb")).unwrap();
    let pdb = rbl_pdb::Pdb::parse(&bytes).unwrap();
    let selected: Vec<_> = pdb.rows(pdb.table(rbl_pdb::PageType::Sorts).unwrap())
        .iter()
        .filter_map(|row| {
            let row = &bytes[row.offset..row.offset + 8];
            (row[4] & 2 != 0).then(|| i64::from(u16::from_le_bytes([row[0], row[1]])))
        })
        .collect();
    assert_eq!(selected, expected.into_iter().collect::<Vec<_>>(), "Device Library column");
}

#[test]
fn explicit_and_existing_sub_column_choices_survive_in_both_libraries() {
    use rbl_onelibrary::settings::StickSettings;

    for choice in [None, Some(5), Some(21)] {
        let src = tempfile::tempdir().unwrap();
        let dest = common::stick();
        let tracks = [track(src.path(), 1, "One", "A")];
        let defaults = StickSettings { sub_column: choice, ..StickSettings::default() };
        rbl_export::export_with(dest.path(), &tracks, &[], Some(&defaults)).unwrap();
        assert_sub_column(dest.path(), choice);

        let other = StickSettings { sub_column: Some(2), ..StickSettings::default() };
        rbl_export::export_with(dest.path(), &tracks, &[], Some(&other)).unwrap();
        assert_sub_column(dest.path(), choice);
    }
}

#[test]
fn a_fresh_stick_takes_the_defaults_it_is_given_and_keeps_them_after() {
    use rbl_onelibrary::settings::StickSettings;

    let src = tempfile::tempdir().unwrap();
    let dest = common::stick();
    let tracks = vec![track(src.path(), 1, "All U Need", "TRIODE")];

    // The Preferences window's choices: GENRE turned on as the first
    // category, and BPM as the column beside the title.
    let mut defaults = StickSettings::default();
    let genre = defaults.categories.iter_mut().find(|c| c.name == "GENRE").unwrap();
    genre.visible = true;
    genre.seq = 1;
    defaults.sub_column = Some(5);

    rbl_export::export_with(dest.path(), &tracks, &[], Some(&defaults)).unwrap();
    let db = dest.path().join("PIONEER/rekordbox/exportLibrary.db");
    let written = StickSettings::read(&db).unwrap();
    assert!(written.categories.iter().find(|c| c.name == "GENRE").unwrap().visible);
    assert_eq!(written.sub_column, Some(5));

    // A second export with different defaults changes nothing: the stick's
    // settings are its own now.
    let other = StickSettings { sub_column: Some(2), ..StickSettings::default() };
    rbl_export::export_with(dest.path(), &tracks, &[], Some(&other)).unwrap();
    let kept = StickSettings::read(&db).unwrap();
    assert_eq!(kept.sub_column, Some(5));
    assert!(kept.categories.iter().find(|c| c.name == "GENRE").unwrap().visible);
}

#[test]
fn the_pdb_property_row_names_the_stick_and_keeps_its_background_colour() {
    use rbl_onelibrary::settings::StickSettings;

    let src = tempfile::tempdir().unwrap();
    let dest = common::stick();
    let tracks = vec![track(src.path(), 1, "One", "A"), track(src.path(), 2, "Two", "B")];
    let defaults = StickSettings { device_name: "FRIDAY".into(), ..StickSettings::default() };
    rbl_export::export_with(dest.path(), &tracks, &[], Some(&defaults)).unwrap();

    let pdb_path = dest.path().join("PIONEER/rekordbox/export.pdb");
    let bytes = std::fs::read(&pdb_path).unwrap();
    let property = rbl_pdb::Pdb::parse(&bytes).unwrap().property().expect("a property row");
    // The same name and count as exportLibrary.db's property row.
    assert_eq!(property.device_name, "FRIDAY");
    assert_eq!(property.contents, 2);
    assert_eq!(property.db_version, "1000");
    assert_eq!(property.created_date.len(), 10);
    assert_eq!(property.background_color, 0);

    // rekordbox sets "Background Color : Device Library" to Blue.
    let blue = rbl_pdb::rows::PdbProperty { background_color: 7, ..property };
    let row = rbl_pdb::rows::property_row(&blue).unwrap();
    let patched = rbl_pdb::build::replace_single_page_table(&bytes, 19, &[row]).unwrap();
    std::fs::write(&pdb_path, patched).unwrap();

    // A sync rebuilds export.pdb and keeps the colour.
    rbl_export::export_with(dest.path(), &tracks[..1], &[], None).unwrap();
    let bytes = std::fs::read(&pdb_path).unwrap();
    let kept = rbl_pdb::Pdb::parse(&bytes).unwrap().property().unwrap();
    assert_eq!(kept.background_color, 7);
    assert_eq!(kept.device_name, "FRIDAY");
    assert_eq!(kept.contents, 1);
}

#[test]
fn a_blank_stick_is_given_the_database_folders_rekordbox_creates_on_connect() {
    let stick = common::stick();
    assert!(rbl_export::create_library(stick.path(), None, &[], None).expect("create"), "a blank stick gets a database");
    assert!(stick.path().join("PIONEER/rekordbox/export.pdb").is_file());
    assert!(stick.path().join("PIONEER/rekordbox/exportLibrary.db").is_file());
    assert!(stick.path().join("PIONEER/USBANLZ").is_dir());
    assert!(stick.path().join("Contents").is_dir());

    let bytes = std::fs::read(stick.path().join("PIONEER/rekordbox/export.pdb")).unwrap();
    let pdb = rbl_pdb::Pdb::parse(&bytes).expect("parses");
    // The twenty tables rekordbox writes, in its order, with the constant
    // rows in place and nothing in the ones the library fills.
    let types: Vec<u32> = pdb.tables.iter().map(|t| match t.page_type {
        rbl_pdb::PageType::Other(v) => v,
        known => (0..20).find(|&v| rbl_pdb::PageType::name(known) == rbl_pdb::PageType::name(match v {
            0 => rbl_pdb::PageType::Tracks, 1 => rbl_pdb::PageType::Genres, 2 => rbl_pdb::PageType::Artists,
            3 => rbl_pdb::PageType::Albums, 4 => rbl_pdb::PageType::Labels, 5 => rbl_pdb::PageType::Keys,
            6 => rbl_pdb::PageType::Colors, 7 => rbl_pdb::PageType::PlaylistTree, 8 => rbl_pdb::PageType::PlaylistEntries,
            13 => rbl_pdb::PageType::Artwork, 16 => rbl_pdb::PageType::Columns, 17 => rbl_pdb::PageType::Categories,
            18 => rbl_pdb::PageType::Sorts, 19 => rbl_pdb::PageType::Property, other => rbl_pdb::PageType::Other(other),
        })).unwrap_or(u32::MAX),
    }).collect();
    assert_eq!(types, (0..20).collect::<Vec<u32>>());
    let census = pdb.census();
    assert_eq!(census.get("tracks"), Some(&0));
    assert_eq!(census.get("colors"), Some(&8));
    assert_eq!(census.get("columns"), Some(&27));
    assert_eq!(census.get("categories"), Some(&22));
    assert_eq!(census.get("sorts"), Some(&17));
    assert_eq!(census.get("property"), Some(&1));

    // Its settings can be read and written like any stick's.
    let settings = rbl_onelibrary::settings::StickSettings::read(&stick.path().join("PIONEER/rekordbox/exportLibrary.db")).expect("settings");
    assert_eq!(settings.categories.len(), 22);

    // Asking again leaves what is there.
    assert!(!rbl_export::create_library(stick.path(), None, &[], None).expect("second"));
}

#[test]
fn a_blank_hfs_stick_gets_only_the_hidden_rekordbox_root() {
    let stick = common::stick();
    assert!(rbl_export::create_library_with_root(
        stick.path(),
        None,
        &[],
        None,
        Some(rbl_export::ExportRoot::Hidden),
    )
    .unwrap());
    assert!(stick.path().join(".PIONEER/rekordbox/export.pdb").is_file());
    assert!(stick.path().join(".PIONEER/rekordbox/exportLibrary.db").is_file());
    assert!(stick.path().join(".PIONEER/USBANLZ").is_dir());
    assert!(!stick.path().join("PIONEER").exists());
}

#[test]
fn directory_names_are_cut_where_rekordbox_cuts_them_and_the_file_name_is_not() {
    let source = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let long_album = "Disco Lines & Tinashe - No Broke Boys (DANSYN Remix) (Extended Edition)";
    let mut t = track(source.path(), 1, "No Broke Boys", "Disco Lines & Tinashe");
    t.album = long_album.to_owned();
    t.file_size = 12_965_026;
    let report = rbl_export::export(dir.path(), &[t], &[]).expect("export");
    assert_eq!(report.tracks, 1);
    let album_dir = std::fs::read_dir(dir.path().join("Contents/Disco Lines & Tinashe"))
        .unwrap()
        .map(|e| e.unwrap())
        .find(|e| !common::is_os_metadata(&e.file_name()))
        .unwrap()
        .file_name()
        .to_string_lossy()
        .into_owned();
    assert_eq!(album_dir, "Disco Lines & Tinashe - No Broke Boys (DANSYN Re");
    assert_eq!(album_dir.chars().count(), 48);

    // The database carries the library's file size, not the copy's.
    let bytes = std::fs::read(dir.path().join("PIONEER/rekordbox/export.pdb")).unwrap();
    let pdb = rbl_pdb::Pdb::parse(&bytes).unwrap();
    let rows = pdb.track_rows(pdb.table(rbl_pdb::PageType::Tracks).unwrap());
    assert_eq!(rows[0].file_size, 12_965_026);
    // No AppleDouble sidecar beside the copy: only the bytes were copied.
    let names: Vec<String> = std::fs::read_dir(dir.path().join("Contents/Disco Lines & Tinashe").join(&album_dir))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(names.iter().all(|n| !n.starts_with("._")), "{names:?}");
}

#[test]
fn my_settings_are_copied_from_rekordbox_and_a_sticks_own_are_kept() {
    let source = tempfile::tempdir().unwrap();
    let stick = common::stick();
    for name in rbl_export::MY_SETTINGS_FILES {
        std::fs::write(source.path().join(name), format!("from rekordbox: {name}")).unwrap();
    }
    std::fs::create_dir_all(stick.path().join("PIONEER")).unwrap();
    std::fs::write(stick.path().join("PIONEER/MYSETTING.DAT"), b"set on a player").unwrap();
    let written = rbl_export::copy_my_settings(stick.path(), source.path()).expect("copy");
    assert_eq!(written, 3, "the one the stick had is kept");
    assert_eq!(std::fs::read(stick.path().join("PIONEER/MYSETTING.DAT")).unwrap(), b"set on a player");
    assert_eq!(
        std::fs::read_to_string(stick.path().join("PIONEER/djprofile.nxs")).unwrap(),
        "from rekordbox: djprofile.nxs"
    );
    // A machine without rekordbox has nothing to give and that is fine.
    let empty = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    assert_eq!(rbl_export::copy_my_settings(other.path(), empty.path()).unwrap(), 0);

    let hidden = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(hidden.path().join(".PIONEER")).unwrap();
    std::fs::write(hidden.path().join(".PIONEER/DEVSETTING.DAT"), b"hidden library").unwrap();
    assert_eq!(rbl_export::copy_my_settings(hidden.path(), source.path()).unwrap(), 4);
    assert!(hidden.path().join(".PIONEER/MYSETTING.DAT").is_file());
    assert!(!hidden.path().join("PIONEER").exists());
}

#[test]
fn artwork_and_my_tags_go_to_the_stick_with_the_tracks() {
    use rbl_export::{export_full, SourceMyTag};

    let src = tempfile::tempdir().unwrap();
    let dest = common::stick();
    // The library keeps three sizes in one folder; the track names the big
    // one, the stick gets the small and the medium.
    let folder = src.path().join("Artwork/abc/def");
    std::fs::create_dir_all(&folder).unwrap();
    let image = folder.join("artwork.jpg");
    std::fs::write(&image, b"\xff\xd8not really a jpeg\xff\xd9").unwrap();
    let small = folder.join("artwork_s.jpg");
    std::fs::write(&small, b"\xff\xd8small\xff\xd9").unwrap();
    let medium = folder.join("artwork_m.jpg");
    std::fs::write(&medium, b"\xff\xd8medium, a little bigger\xff\xd9").unwrap();
    let mut tracks = vec![
        track(src.path(), 1, "All U Need", "TRIODE"),
        track(src.path(), 2, "The Abyss", "ARTBAT"),
        track(src.path(), 3, "No Cover", "Nobody"),
    ];
    // Two tracks of one album share the image; the third has none.
    tracks[0].artwork = Some(image.clone());
    tracks[1].artwork = Some(image.clone());
    tracks[0].my_tags = vec![11, 12];
    tracks[1].my_tags = vec![12, 99]; // 99 is not a tag the library has
    let my_tags = vec![
        SourceMyTag { id: 1, seq: 1, name: "Genre".into(), attribute: 1, parent: 0 },
        SourceMyTag { id: 11, seq: 1, name: "Peak".into(), attribute: 0, parent: 1 },
        SourceMyTag { id: 12, seq: 2, name: "Warm-up".into(), attribute: 0, parent: 1 },
    ];
    let playlists = vec![SourcePlaylist { device_id: 0, history_id: 0, device_only: false, parent_id: 0, folder: false, id: 0, name: "Set".into(), track_indices: vec![0, 1, 2], entries_changed_ms: None }];

    let mut seen: Vec<(usize, usize)> = Vec::new();
    let mut files: Vec<(usize, usize)> = Vec::new();
    let report = export_full(dest.path(), &tracks, &playlists, &my_tags, None, None, &mut |p| {
        if p.stage == "copying" && p.unit == "tracks" { seen.push((p.done, p.total)); }
        if p.stage == "copying" && p.unit == "bytes" && files.last() != Some(&(p.tracks_done, p.tracks_total)) { files.push((p.tracks_done, p.tracks_total)); }
    }).unwrap();
    assert_eq!(report.tracks, 3);
    assert_eq!(seen, vec![(0, 3), (1, 3), (2, 3)], "progress is reported per track");
    assert_eq!(files, vec![(0, 3), (1, 3), (2, 3)], "each file's byte progress names its place among the tracks");
    assert_eq!(report.artwork_files, 4, "one image, written under its four names");
    for (name, source) in [("a1.jpg", &small), ("a1_m.jpg", &medium), ("b1.jpg", &small), ("b1_m.jpg", &medium)] {
        let file = dest.path().join("PIONEER/Artwork/00001").join(name);
        assert_eq!(std::fs::read(&file).unwrap(), std::fs::read(source).unwrap(), "{name}");
    }

    // The pdb names the image and the tracks point at it.
    let bytes = std::fs::read(dest.path().join("PIONEER/rekordbox/export.pdb")).unwrap();
    let pdb = rbl_pdb::Pdb::parse(&bytes).unwrap();
    let artwork = pdb.table(rbl_pdb::PageType::Artwork).expect("an artwork table");
    let rows = pdb.named_rows(artwork);
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].id, rows[0].name.as_str()), (1, "/PIONEER/Artwork/00001/a1.jpg"));
    let mut by_title: Vec<(String, u32)> = pdb
        .track_rows(pdb.table(rbl_pdb::PageType::Tracks).unwrap())
        .into_iter()
        .map(|t| (t.title, t.artwork_id))
        .collect();
    by_title.sort();
    assert_eq!(by_title, vec![("All U Need".to_string(), 1), ("No Cover".to_string(), 0), ("The Abyss".to_string(), 1)]);

    // And exportLibrary.db carries the image, every tag, and the memberships
    // of the tags that exist.
    let lib = rbl_onelibrary::ExportLibrary::open_read_only(&dest.path().join("PIONEER/rekordbox/exportLibrary.db")).unwrap();
    assert_eq!(lib.count("image").unwrap(), 1);
    assert_eq!(lib.count("myTag").unwrap(), 3);
    assert_eq!(lib.count("myTag_content").unwrap(), 3);
    let with_image: i64 = lib
        .connection()
        .query_row("SELECT COUNT(*) FROM content WHERE image_id = 1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(with_image, 2);
    let path: String = lib.connection().query_row("SELECT path FROM image WHERE image_id = 1", [], |r| r.get(0)).unwrap();
    assert_eq!(path, "/PIONEER/Artwork/00001/a1.jpg");

    // exportExt.pdb lists the tags and, in its type-4 table, the same
    // memberships against the tracks' export.pdb ids, which is what a
    // player's Track Filter reads (#316).
    let id_of = |title: &str| -> u32 {
        pdb.track_rows(pdb.table(rbl_pdb::PageType::Tracks).unwrap()).into_iter().find(|t| t.title == title).unwrap().id
    };
    let ext_bytes = std::fs::read(dest.path().join("PIONEER/rekordbox/exportExt.pdb")).unwrap();
    let ext = rbl_pdb::Pdb::parse(&ext_bytes).unwrap();
    assert_eq!(ext.rows(ext.table(rbl_pdb::PageType::Albums).unwrap()).len(), 3, "type 3: every tag");
    // A row is 0, the track, the tag, an empty string; by track.
    let rows: Vec<(u32, u32)> = ext
        .rows(ext.table(rbl_pdb::PageType::Labels).unwrap())
        .iter()
        .map(|&r| (ext.u4_at(r, 0x04), ext.u4_at(r, 0x08)))
        .collect();
    assert!(rows.windows(2).all(|w| w[0].0 <= w[1].0), "rows go by track: {rows:?}");
    let mut memberships: Vec<(u32, u32)> = rows.iter().map(|&(track, tag)| (tag, track)).collect();
    memberships.sort_unstable();
    let mut expected = vec![(11, id_of("All U Need")), (12, id_of("All U Need")), (12, id_of("The Abyss"))];
    expected.sort_unstable();
    assert_eq!(memberships, expected);
    let lib_memberships: i64 = lib
        .connection()
        .query_row("SELECT COUNT(*) FROM myTag_content", [], |r| r.get(0))
        .unwrap();
    assert_eq!(usize::try_from(lib_memberships).unwrap(), memberships.len(), "both databases agree");

    // A second export finds the artwork in place and writes none again.
    let again = export_full(dest.path(), &tracks, &playlists, &my_tags, None, None, &mut |_| {}).unwrap();
    assert_eq!(again.artwork_files, 0);
}

#[test]
fn artwork_without_the_library_sizes_is_copied_as_it_is_and_folders_hold_twenty() {
    use rbl_export::export_full;

    let src = tempfile::tempdir().unwrap();
    let dest = common::stick();
    // Twenty-one images, each its own file with no `_s`/`_m` beside it.
    let mut tracks = Vec::new();
    for i in 1..=21u32 {
        let image = src.path().join(format!("cover{i}.jpg"));
        std::fs::write(&image, format!("\u{ff}\u{d8}cover {i}\u{ff}\u{d9}")).unwrap();
        let mut t = track(src.path(), i, &format!("Track {i}"), "Someone");
        t.artwork = Some(image);
        tracks.push(t);
    }
    let playlists = vec![SourcePlaylist { id: 0, name: "Set".into(), track_indices: (0..21).collect(), ..Default::default() }];
    let report = export_full(dest.path(), &tracks, &playlists, &[], None, None, &mut |_| {}).unwrap();
    assert_eq!(report.artwork_files, 84);
    // 1–19 in the first folder, 20 and 21 in the second, as rekordbox lays
    // them out.
    assert!(dest.path().join("PIONEER/Artwork/00001/a19_m.jpg").is_file());
    assert!(dest.path().join("PIONEER/Artwork/00002/a20.jpg").is_file());
    assert!(dest.path().join("PIONEER/Artwork/00002/b21_m.jpg").is_file());
    assert_eq!(
        std::fs::read(dest.path().join("PIONEER/Artwork/00002/a21.jpg")).unwrap(),
        std::fs::read(src.path().join("cover21.jpg")).unwrap()
    );
}

#[test]
fn a_track_that_cannot_be_read_is_left_out_and_the_rest_is_published() {
    let src = tempfile::tempdir().unwrap();
    let dest = common::stick();
    let mut tracks = vec![track(src.path(), 1, "First", "Artist"), track(src.path(), 2, "Second", "Artist")];
    let playlists = vec![SourcePlaylist { device_id: 0, history_id: 0, device_only: false, parent_id: 0, folder: false, id: 1, name: "Set".into(), track_indices: vec![0, 1], entries_changed_ms: None }];
    export(dest.path(), &tracks, &playlists).unwrap();
    // The first track stages a replacement; reading the second fails.
    std::fs::write(&tracks[0].source_path, vec![9; 4096]).unwrap();
    tracks[1].source_path = src.path().to_path_buf();
    let report = export(dest.path(), &tracks, &playlists).unwrap();
    assert_eq!(report.failed.len(), 1);
    assert!(report.failed[0].starts_with("Second"), "{:?}", report.failed);
    assert!(!dest.path().join(".rbxport-publication").exists());
    assert!(verify(dest.path()).unwrap().is_ok());
}

#[test]
fn compatibility_conversion_reuses_outputs_updates_paths_and_can_be_disabled() {
    use rbl_export::{CompatibilityFormat, ExportOptions, export_with_options};
    let src = tempfile::tempdir().unwrap();
    let dest = common::stick();
    let source = src.path().join("source.flac");
    let original = include_bytes!("../../rbl-audio/tests/fixtures/stereo-96k.flac");
    std::fs::write(&source, original).unwrap();
    let beats = vec![rbl_anlz::Beat { beat_number: 1, tempo_x100: 12800, time_ms: 75 }];
    let mut builder = rbl_anlz::AnlzBuilder::new();
    builder.path("/original.flac").beat_grid(&beats);
    let tracks = vec![SourceTrack {
        id: 71, source_path: source.clone(), title: "Conversion".into(), artist: "Test".into(),
        sample_rate: 96000, file_size: original.len() as u64,
        analysis: vec![("DAT".into(), builder.finish())], ..Default::default()
    }];
    let playlists = vec![SourcePlaylist { id: 1, name: "Set".into(), track_indices: vec![0], ..Default::default() }];
    let mut previous_audio = None;
    let mut export_id = None;
    // The 24-bit / 96 kHz FLAC keeps 24 bits and is clamped to 48 kHz for
    // WAV/AIFF (#824); MP3 is always 44.1 kHz.
    for (compatibility, ext, bitrate, rate) in [
        (Some(CompatibilityFormat::Wav), "wav", 2304, 48_000),
        (Some(CompatibilityFormat::Aiff), "aiff", 2304, 48_000),
        (Some(CompatibilityFormat::Mp3), "mp3", 320, 44_100),
        (None, "flac", 0, 96_000),
    ] {
        let report = export_with_options(dest.path(), &tracks, &playlists, &[],
            &ExportOptions { compatibility, ..Default::default() }, &mut |_| {}).unwrap();
        assert_eq!(report.tracks, 1);
        assert_eq!(report.reused, 0);
        let manifest = rbl_export::Manifest::load(dest.path()).unwrap();
        let entry = &manifest.tracks[0];
        assert_eq!(*export_id.get_or_insert(entry.export_id), entry.export_id);
        let audio = dest.path().join(entry.audio.trim_start_matches('/'));
        assert_eq!(audio.extension().unwrap(), ext);
        assert!(audio.is_file());
        if let Some(old) = previous_audio.replace(audio.clone()) { assert!(!old.exists()); }
        let anlz = rbl_anlz::Anlz::read(&dest.path().join(entry.anlz_dir.trim_start_matches('/')).join("ANLZ0000.DAT")).unwrap();
        assert_eq!(anlz.beat_grid().unwrap(), beats);
        if compatibility.is_some() { assert_eq!(anlz.path().as_deref(), Some(entry.audio.as_str())); }
        let pdb_bytes = std::fs::read(dest.path().join("PIONEER/rekordbox/export.pdb")).unwrap();
        let pdb = rbl_pdb::Pdb::parse(&pdb_bytes).unwrap();
        let rows = pdb.track_rows(pdb.table(rbl_pdb::PageType::Tracks).unwrap());
        let raw = pdb.rows(pdb.table(rbl_pdb::PageType::Tracks).unwrap())[0];
        assert_eq!(pdb.u2_at(raw, 0x5a), match ext { "wav" => 11, "aiff" => 12, "mp3" => 1, "flac" => 5, _ => unreachable!() },
            "the CDJ format must describe the exported audio, including conversion");
        assert_eq!(rows[0].file_path, entry.audio);
        assert_eq!(rows[0].sample_rate, rate);
        assert_eq!(rows[0].bitrate, bitrate);
        // The catalog and the manifest profile describe the actual target.
        let (depth, profile) = match ext {
            "wav" => (24, "pcm24-48000-stereo-v1"),
            "aiff" => (24, "pcm24be-48000-stereo-v1"),
            "mp3" => (16, "mp3-320-44100-stereo-v1"),
            _ => (0, ""),
        };
        if compatibility.is_some() { assert_eq!(rows[0].sample_depth, depth); }
        assert_eq!(entry.conversion, profile);
        assert_eq!(u64::from(rows[0].file_size), std::fs::metadata(&audio).unwrap().len());
        assert!(verify(dest.path()).unwrap().is_ok());
        let again = export_with_options(dest.path(), &tracks, &playlists, &[],
            &ExportOptions { compatibility, ..Default::default() }, &mut |_| {}).unwrap();
        assert_eq!((again.reused, again.bytes_copied, again.analysis_files), (1, 0, 0));
        if compatibility.is_some() {
            let valid = std::fs::read(&audio).unwrap();
            let original_audio = rbl_audio::decode_mono(&audio, None).unwrap();
            let mut changed = valid;
            let tail = changed.len() - 64;
            changed[tail..].fill(0xa5);
            std::fs::write(&audio, &changed).unwrap();
            let repaired = export_with_options(dest.path(), &tracks, &playlists, &[],
                &ExportOptions { compatibility, ..Default::default() }, &mut |_| {}).unwrap();
            assert_eq!(repaired.reused, 0, "edited USB audio must not be reused");
            let repaired_manifest = rbl_export::Manifest::load(dest.path()).unwrap();
            let repaired_entry = &repaired_manifest.tracks[0];
            assert_eq!(repaired_entry.export_id, entry.export_id);
            assert_eq!(repaired_entry.conversion, profile);
            let repaired_path = dest.path().join(repaired_entry.audio.trim_start_matches('/'));
            assert!(std::fs::read(&repaired_path).unwrap() != changed, "repair must publish fresh audio");
            assert!(verify(dest.path()).unwrap().is_ok());
            let repaired_audio = rbl_audio::decode_mono(&repaired_path, None).unwrap();
            assert_eq!(repaired_audio.sample_rate, original_audio.sample_rate);
            assert_eq!(repaired_audio.source_channels, original_audio.source_channels);
            assert_eq!(repaired_audio.samples.len(), original_audio.samples.len());
            // Floating-point resampling can change the lowest PCM bits between runs.
            let max_error = repaired_audio.samples.iter().zip(&original_audio.samples)
                .map(|(new, old)| (new - old).abs())
                .fold(0.0_f32, f32::max);
            assert!(max_error < 0.000_01, "{ext} repair changed samples by {max_error}");
            previous_audio = Some(repaired_path);
        }
        assert_eq!(std::fs::read(&source).unwrap(), original);
    }
    // A track that cannot be converted is left out; the export still verifies.
    std::fs::write(&source, b"broken flac").unwrap();
    let report = export_with_options(dest.path(), &tracks, &playlists, &[],
        &ExportOptions { compatibility: Some(CompatibilityFormat::Wav), ..Default::default() }, &mut |_| {}).unwrap();
    assert_eq!(report.failed.len(), 1, "{:?}", report.failed);
    assert!(verify(dest.path()).unwrap().is_ok());
}

#[test]
fn compatibility_does_not_reencode_already_compatible_audio() {
    let src = tempfile::tempdir().unwrap();
    let dest = common::stick();
    let source = src.path().join("compatible.wav");
    rbl_audio::compatibility::convert(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rbl-audio/tests/fixtures/stereo-96k.flac"),
        &source, rbl_audio::compatibility::Format::Wav,
    ).unwrap();
    let original = std::fs::read(&source).unwrap();
    let tracks = vec![SourceTrack { source_path: source, title: "Compatible".into(), ..Default::default() }];
    rbl_export::export_with_options(dest.path(), &tracks, &[], &[],
        &rbl_export::ExportOptions { compatibility: Some(rbl_export::CompatibilityFormat::Mp3), ..Default::default() },
        &mut |_| {},
    ).unwrap();
    let manifest = rbl_export::Manifest::load(dest.path()).unwrap();
    assert!(manifest.tracks[0].conversion.is_empty());
    assert!(manifest.tracks[0].audio.ends_with(".wav"));
    assert_eq!(std::fs::read(dest.path().join(manifest.tracks[0].audio.trim_start_matches('/'))).unwrap(), original);
}

/// Disposable one-second 1 kHz tone as an MP3 at the given rate and bitrate.
fn tone_mp3(path: &std::path::Path, rate: u32, brate: mp3lame_encoder::Bitrate) {
    use mp3lame_encoder::{Builder, FlushNoGap, MonoPcm, Quality, VbrMode};
    let mut b = Builder::new().unwrap();
    b.set_num_channels(1).unwrap();
    b.set_sample_rate(rate).unwrap();
    b.set_brate(brate).unwrap();
    b.set_vbr_mode(VbrMode::Off).unwrap();
    b.set_quality(Quality::Good).unwrap();
    let mut enc = b.build().unwrap();
    let tone: Vec<f32> = (0..rate).map(|n| (std::f32::consts::TAU * 1000.0 * n as f32 / rate as f32).sin() * 0.5).collect();
    let mut out = Vec::with_capacity(mp3lame_encoder::max_required_buffer_size(tone.len()));
    enc.encode_to_vec(MonoPcm(&tone), &mut out).unwrap();
    enc.flush_to_vec::<FlushNoGap>(&mut out).unwrap();
    std::fs::write(path, out).unwrap();
}

/// Disposable one-second 16-bit mono PCM WAV at the given rate.
fn tone_wav(path: &std::path::Path, rate: u32) {
    let pcm: Vec<u8> = (0..rate)
        .flat_map(|n| (((std::f32::consts::TAU * 1000.0 * n as f32 / rate as f32).sin() * 0.5 * 32767.0) as i16).to_le_bytes())
        .collect();
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&(36 + pcm.len() as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    for v in [1u16, 1] { out.extend_from_slice(&v.to_le_bytes()); }
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2).to_le_bytes());
    for v in [2u16, 16] { out.extend_from_slice(&v.to_le_bytes()); }
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
    out.extend_from_slice(&pcm);
    std::fs::write(path, out).unwrap();
}

/// Issue #217: Maximum CDJ Compatibility copies MP3 and WAV inputs byte for
/// byte whatever their sample rate or bitrate (on and off alike), and still
/// converts other formats.
#[test]
fn compatibility_copies_mp3_and_wav_bytes_unchanged_at_any_rate_or_bitrate() {
    use mp3lame_encoder::Bitrate;
    use rbl_export::CompatibilityFormat;
    let flac = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rbl-audio/tests/fixtures/stereo-96k.flac");
    for compatibility in [None, Some(CompatibilityFormat::Mp3), Some(CompatibilityFormat::Wav)] {
        let src = tempfile::tempdir().unwrap();
        let dest = common::stick();
        let mut tracks = Vec::new();
        let mut inputs: Vec<(String, PathBuf)> = Vec::new();
        for (name, rate, brate) in [
            ("mp3-32k-16khz", 16_000_u32, Bitrate::Kbps32),
            ("mp3-64k-24khz", 24_000, Bitrate::Kbps64),
            ("mp3-64k-44khz", 44_100, Bitrate::Kbps64),
        ] {
            let path = src.path().join(format!("{name}.mp3"));
            tone_mp3(&path, rate, brate);
            inputs.push((name.into(), path));
        }
        for rate in [8_000_u32, 16_000, 24_000, 44_100] {
            let path = src.path().join(format!("wav-{rate}.wav"));
            tone_wav(&path, rate);
            inputs.push((format!("wav-{rate}"), path));
        }
        for (id, (name, path)) in inputs.iter().enumerate() {
            tracks.push(SourceTrack { id: id as u64 + 1, source_path: path.clone(), title: name.clone(), ..Default::default() });
        }
        let flac_id = tracks.len() as u64 + 1;
        tracks.push(SourceTrack { id: flac_id, source_path: flac.clone(), title: "flac".into(), ..Default::default() });
        rbl_export::export_with_options(dest.path(), &tracks, &[], &[],
            &rbl_export::ExportOptions { compatibility, ..Default::default() }, &mut |_| {}).unwrap();
        let manifest = rbl_export::Manifest::load(dest.path()).unwrap();
        assert_eq!(manifest.tracks.len(), tracks.len());
        for (id, (name, path)) in inputs.iter().enumerate() {
            let entry = manifest.tracks.iter().find(|t| t.library_id == id as u64 + 1).unwrap();
            assert!(entry.conversion.is_empty(), "{name} ({compatibility:?}) must not be converted");
            assert_eq!(entry.audio.rsplit('.').next(), path.extension().and_then(|e| e.to_str()), "{name} keeps its container");
            let exported = std::fs::read(dest.path().join(entry.audio.trim_start_matches('/'))).unwrap();
            assert_eq!(exported, std::fs::read(path).unwrap(), "{name} ({compatibility:?}) exported bytes differ from source");
        }
        let flac_entry = manifest.tracks.iter().find(|t| t.library_id == flac_id).unwrap();
        assert_eq!(!flac_entry.conversion.is_empty(), compatibility.is_some(), "FLAC converts only when compatibility is on");
        let check = verify(dest.path()).unwrap();
        assert!(check.is_ok(), "{:?}", check.errors);
    }
}

#[test]
fn exports_cues_metadata_and_all_companions_and_repairs_a_missing_ext() {
    use rbl_anlz::cues::ExportCue;
    let src = tempfile::tempdir().unwrap();
    let dest = common::stick();
    let mut t = track(src.path(), 1, "Complete", "Artist");
    t.id = 11;
    t.metadata = rbl_core::ExportMetadata {
        track_number: 7, disc_number: 2, bit_depth: 24, play_count: 42,
        analysed: 105, hot_cue_auto_load: true, content_link: rbl_core::device_content_link(0x002c_060e), ..Default::default()
    };
    t.cues = Some(vec![
        ExportCue { kind: 1, time_ms: 1000, color_code: 46, comment: "Drop".into(), ..Default::default() },
        ExportCue { kind: 5, time_ms: 2000, ..Default::default() },
        ExportCue { time_ms: 3000, loop_time_ms: Some(5000), ..Default::default() },
    ]);
    let dat = rbl_anlz::AnlzBuilder::new().path("?/library.mp3")
        .beat_grid(&[rbl_anlz::Beat {beat_number:1,tempo_x100:12800,time_ms:0}])
        .raw(rbl_core::FourCc::new(b"PWAV"), vec![0;8], vec![1,2,3]).finish();
    let ext = rbl_anlz::AnlzBuilder::new().path("?/library.mp3")
        .raw(rbl_core::FourCc::new(b"PWV3"), vec![0;12], vec![4,5,6]).finish();
    t.analysis = vec![("DAT".into(),dat),("EXT".into(),ext),("2EX".into(),rbl_anlz::AnlzBuilder::new().path("?/library.mp3").finish())];
    export(dest.path(), &[t.clone()], &[]).unwrap();
    let check = verify(dest.path()).unwrap();
    assert!(check.is_ok(), "{:?}", check.errors);
    assert_eq!((check.overview_waveforms,check.detail_waveforms,check.beat_grids,check.hot_cues,check.memory_cues),(1,1,1,2,1));
    let manifest = rbl_export::Manifest::load(dest.path()).unwrap();
    let saved = &manifest.tracks[0];
    let ext = dest.path().join(saved.anlz_dir.trim_start_matches('/')).join("ANLZ0000.EXT");
    let parsed = rbl_anlz::Anlz::read(&ext).unwrap();
    assert_eq!(parsed.path().as_deref(),Some(saved.audio.as_str()));
    assert_eq!(parsed.waveform(b"PWV3").unwrap().1, &[4,5,6]);
    let db = rbl_onelibrary::ExportLibrary::open_read_only(&dest.path().join("PIONEER/rekordbox/exportLibrary.db")).unwrap();
    let metadata: (i64,i64,i64,i64,i64,i64) = db.connection().query_row("SELECT trackNo,discNo,bitDepth,djPlayCount,analysedBits,isHotCueAutoLoadOn FROM content",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))).unwrap();
    assert_eq!(metadata,(7,2,24,42,41,1));
    let bytes = std::fs::read(dest.path().join("PIONEER/rekordbox/export.pdb")).unwrap();
    let pdb = rbl_pdb::Pdb::parse(&bytes).unwrap();
    let row = pdb.rows(pdb.table(rbl_pdb::PageType::Tracks).unwrap())[0];
    assert_eq!(pdb.string_ref(row, 0x5e + 7 * 2), "ON");
    // Both databases carry the contentLink a rekordbox 7 stick does, whose
    // analysis bits tell rekordbox the analysis is not an older version's
    // (#640).
    let link: i64 = db.connection().query_row("SELECT contentLink FROM content", [], |r| r.get(0)).unwrap();
    assert_eq!(link, 0x000c_0700);
    assert_eq!(pdb.u4_at(row, 0x04), 0x000c_0700);
    let count:i64 = db.connection().query_row("SELECT count(*) FROM cue",[],|r|r.get(0)).unwrap();
    assert_eq!(count,3);
    drop(db);
    let mut corrupted = bytes;
    let empty_string = corrupted[row.offset + 0x5e..row.offset + 0x60].to_vec();
    corrupted[row.offset + 0x5e + 14..row.offset + 0x60 + 14].copy_from_slice(&empty_string);
    std::fs::write(dest.path().join("PIONEER/rekordbox/export.pdb"), corrupted).unwrap();
    assert!(verify(dest.path()).unwrap().errors.iter().any(|e| e.contains("hot-cue auto-load disagrees")));
    export(dest.path(), &[t.clone()], &[]).unwrap();
    assert!(verify(dest.path()).unwrap().is_ok());
    std::fs::remove_file(&ext).unwrap();
    assert!(verify(dest.path()).unwrap().errors.iter().any(|e|e.contains("Missing exported analysis companion")));
    export(dest.path(), &[t.clone()], &[]).unwrap();
    assert!(verify(dest.path()).unwrap().is_ok());
    t.cues = Some(Vec::new());
    t.metadata.hot_cue_auto_load = false;
    export(dest.path(), &[t], &[]).unwrap();
    let check = verify(dest.path()).unwrap();
    assert!(check.is_ok(), "{:?}", check.errors);
    assert_eq!((check.hot_cues,check.memory_cues),(0,0));
}

#[test]
fn an_export_brings_an_old_pwv2_into_the_range_players_accept() {
    // Analysis this app wrote before issue #278 carried whiteness in PWV2
    // and zero-height columns, neither of which rekordbox writes; an
    // XDJ-1000MK2 drops the whole preview. The export repairs both; PWAV
    // keeps its whiteness.
    let src = tempfile::tempdir().unwrap();
    let dest = common::stick();
    let mut t = track(src.path(), 1, "Old Analysis", "Artist");
    let dat = rbl_anlz::AnlzBuilder::new().path("?/library.mp3")
        .beat_grid(&[rbl_anlz::Beat { beat_number: 1, tempo_x100: 12800, time_ms: 0 }])
        .waveform_preview(b"PWAV", &[0xa2, 0xe5, 0x03, 0x20])
        .waveform_preview(b"PWV2", &[0x48, 0xef, 0x00, 0x0f])
        .finish();
    t.analysis = vec![("DAT".into(), dat)];
    export(dest.path(), &[t], &[]).unwrap();
    let manifest = rbl_export::Manifest::load(dest.path()).unwrap();
    let saved = dest.path().join(manifest.tracks[0].anlz_dir.trim_start_matches('/')).join("ANLZ0000.DAT");
    let parsed = rbl_anlz::Anlz::read(&saved).unwrap();
    assert_eq!(parsed.waveform(b"PWV2").unwrap().1, &[8, 15, 1, 15]);
    assert_eq!(parsed.waveform(b"PWAV").unwrap().1, &[0xa2, 0xe5, 0x03, 0x22]);
}

#[test]
fn rgb_overview_export_fields_do_not_change_the_library_analysis() {
    let src = tempfile::tempdir().unwrap();
    let dest = common::stick();
    let mut t = track(src.path(), 1, "RGB Overview", "Artist");
    let local = [90, 180, 15, 60, 40, 20, 12, 250, 6, 9, 8, 7];
    let ext = rbl_anlz::AnlzBuilder::new().path("?/library.mp3")
        .waveform_scroll(b"PWV4", 6, &local)
        .waveform_scroll(b"PWV5", 2, &[0xff, 0x80, 0xe0, 0x40])
        .finish();
    let source_ext = src.path().join("library.EXT");
    std::fs::write(&source_ext, &ext).unwrap();
    std::fs::write(src.path().join("library.DAT"), &t.analysis[0].1).unwrap();
    t.analysis.clear();
    t.analysis_source = Some(src.path().join("library.DAT"));
    let report = export(dest.path(), std::slice::from_ref(&t), &[]).unwrap();
    assert!(report.skipped.is_empty());
    let manifest = rbl_export::Manifest::load(dest.path()).unwrap();
    let saved = dest.path().join(manifest.tracks[0].anlz_dir.trim_start_matches('/')).join("ANLZ0000.EXT");
    let parsed = rbl_anlz::Anlz::read(&saved).unwrap();
    assert_eq!(parsed.waveform(b"PWV4").unwrap().1, &[90, 255, 127, 60, 40, 20, 12, 255, 127, 9, 8, 7]);
    assert_eq!(parsed.waveform(b"PWV5").unwrap().1, &[0xff, 0x80, 0xe0, 0x40]);
    let snapshot = rbl_export::snapshot::Snapshot::read(dest.path()).unwrap();
    for library in [snapshot.legacy.as_ref().unwrap(), snapshot.one.as_ref().unwrap()] {
        let device_copy = dest.path().join(library.tracks[0].analysis.trim_start_matches('/')).with_extension("EXT");
        assert_eq!(device_copy, saved, "both libraries point at the normalized analysis");
    }
    assert_eq!(std::fs::read(&source_ext).unwrap(), ext);
    let mut older = manifest;
    older.generation.as_mut().unwrap().transform_version = 1;
    older.save(dest.path()).unwrap();
    let refreshed = export(dest.path(), std::slice::from_ref(&t), &[]).unwrap();
    assert_eq!(refreshed.bytes_copied, 0, "the existing audio is reused");
    assert!(refreshed.metrics.analysis_bytes_read > 0, "an older receipt must reprocess the source analysis");
    assert_eq!(std::fs::read(&source_ext).unwrap(), ext);
}

#[test]
fn a_firmware_path_hash_collision_keeps_both_analysis_bundles() {
    let src = tempfile::tempdir().unwrap();
    let dest = common::stick();
    let mut tracks = Vec::new();
    for number in [890,7142] {
        let mut t = track(src.path(), number, "Collision", "Artist");
        let path = src.path().join(format!("collision-{number}.mp3"));
        std::fs::rename(&t.source_path, &path).unwrap();
        t.source_path = path;
        t.id = u64::from(number);
        tracks.push(t);
    }
    export(dest.path(), &tracks, &[]).unwrap();
    let before = rbl_export::Manifest::load(dest.path()).unwrap();
    assert_ne!(before.tracks[0].anlz_dir,before.tracks[1].anlz_dir);
    assert!(before.tracks[0].anlz_dir.ends_with("0001C095"));
    let report = export(dest.path(), &tracks, &[]).unwrap();
    assert_eq!(report.analysis_files,0);
    let after = rbl_export::Manifest::load(dest.path()).unwrap();
    assert_eq!(before.tracks[1].audio,after.tracks[1].audio);
    assert!(verify(dest.path()).unwrap().is_ok());
}

/// A row of `export.pdb` has to fit on one page. A track whose tags are
/// longer used to be cut off on the page and the stick refused as "Device
/// Library and OneLibrary disagree"; it is now refused before anything is
/// written, naming the track.
#[test]
fn a_track_with_more_text_than_a_pdb_row_holds_is_refused_by_name() {
    let src = tempfile::tempdir().unwrap();
    let dest = common::stick();
    let mut long = track(src.path(), 1, "Very Long Notes", "TRIODE");
    long.comment = "é".repeat(2500);
    let tracks = vec![long, track(src.path(), 2, "Short", "ARTBAT")];
    let playlists = vec![SourcePlaylist { name: "P".into(), track_indices: vec![0, 1], ..Default::default() }];
    let error = export(dest.path(), &tracks, &playlists).unwrap_err().to_string();
    assert!(error.contains("'Very Long Notes'") && error.contains("export.pdb"), "{error}");
    assert!(!dest.path().join("PIONEER/rekordbox/export.pdb").exists());
    assert!(!dest.path().join("Contents/TRIODE").exists());
}

#[test]
fn a_track_that_cannot_be_converted_is_reported_and_the_rest_still_sync() {
    use rbl_export::{CompatibilityFormat, ExportOptions, export_with_options};
    let src = tempfile::tempdir().unwrap();
    let dest = common::stick();
    let flac = include_bytes!("../../rbl-audio/tests/fixtures/stereo-96k.flac");
    let mut tracks = Vec::new();
    for (id, title, bytes) in [
        (1, "Good", flac.to_vec()),
        (2, "Garbage", vec![7_u8; 4096]),
        (3, "Truncated", flac[..flac.len() / 2].to_vec()),
    ] {
        let path = src.path().join(format!("{id}.flac"));
        std::fs::write(&path, bytes).unwrap();
        tracks.push(SourceTrack { id, source_path: path, title: title.into(), artist: "A".into(), ..Default::default() });
    }
    let playlists = vec![SourcePlaylist { id: 1, name: "Set".into(), track_indices: vec![0, 1, 2], ..Default::default() }];

    let report = export_with_options(dest.path(), &tracks, &playlists, &[],
        &ExportOptions { compatibility: Some(CompatibilityFormat::Wav), ..Default::default() }, &mut |_| {}).unwrap();
    assert_eq!(report.tracks, 1);
    assert_eq!(report.failed.len(), 2, "{:?}", report.failed);
    assert!(report.failed.iter().any(|f| f.starts_with("Garbage: ")));
    assert!(report.failed.iter().any(|f| f.starts_with("Truncated: ")));
    assert_eq!(report.tracks_added, 1);
    assert!(verify(dest.path()).unwrap().is_ok());
    let wavs = std::fs::read_dir(dest.path().join("Contents")).unwrap().count();
    assert!(wavs > 0);
}

#[test]
fn default_device_settings_give_rekordboxs_reference_menu_rows() {
    use rbl_onelibrary::settings::StickSettings;
    let owned = |rows: &[&[u8]]| rows.iter().map(|row| row.to_vec()).collect::<Vec<_>>();
    let (categories, sorts) = rbl_export::menu_rows(&StickSettings::default());
    assert_eq!(categories, owned(rbl_pdb::reference::CATEGORIES));
    assert_eq!(sorts, owned(rbl_pdb::reference::SORTS));
}

/// #619: a stick rekordbox exported with the Sort tab at BPM, DATE ADDED, DJ
/// PLAY COUNT, DEFAULT, ALPHABET, RATING, ARTIST, ALBUM, the Column tab at
/// BPM and BPM shown as the eleventh category. These are the live rows of its
/// `export.pdb` [OBS rekordbox 7, 2026-10-20]; rekordbox had edited the
/// pages in place, so only the set of rows is compared, not their order.
#[test]
fn changed_device_settings_give_the_menu_rows_rekordbox_wrote_for_them() {
    use rbl_onelibrary::settings::StickSettings;
    let mut settings = StickSettings::default();
    for sort in &mut settings.sorts {
        sort.visible = false;
        sort.seq = 0;
    }
    for (i, menu_item) in [5, 22, 23, 25, 26, 6, 2, 3].into_iter().enumerate() {
        let sort = settings.sorts.iter_mut().find(|s| s.menu_item == menu_item).unwrap();
        sort.visible = true;
        sort.seq = i as i64 + 1;
    }
    settings.sub_column = Some(5);
    let bpm = settings.categories.iter_mut().find(|c| c.menu_item == 5).unwrap();
    bpm.visible = true;
    bpm.seq = 11;

    let hex = |rows: &[Vec<u8>]| {
        let mut rows: Vec<String> = rows.iter().map(|row| row.iter().map(|b| format!("{b:02x}")).collect()).collect();
        rows.sort();
        rows
    };
    let sorted = |rows: &[&str]| {
        let mut rows: Vec<String> = rows.iter().map(|&row| row.to_owned()).collect();
        rows.sort();
        rows
    };
    let (categories, sorts) = rbl_export::menu_rows(&settings);
    assert_eq!(hex(&categories), sorted(&[
        "0100010063010000", "0600070063010000", "0700080063010000", "0800090063010000",
        "09000a0063010000", "0a000b0063010000", "0d000f0063010000", "0e00130004010000",
        "0f00140006010000", "1000150063010000", "1200170063010000", "0200020002000100",
        "0300030003000200", "0400040001000300", "0b000c0063000400", "1100050063000500",
        "1300160063000600", "1400120063000700", "1b001a0063020800", "1800110063000900",
        "16001b0063000a00", "0500060005000b00",
    ]));
    assert_eq!(hex(&sorts), sorted(&[
        "0100060001000000", "1500070001000000", "0e00080001000000", "0800090001000000",
        "09000a0001000000", "0a000b0001000000", "0f000d0001000000", "0d000f0001000000",
        "0500040002010000", "1600110000020000", "1700100000030000", "1900000000040000",
        "1a00010000050000", "0600050000060000", "0200020000070000", "0300030000080000",
        "0b000c0001000000",
    ]));
}

/// export.pdb and exportLibrary.db must describe the same menu, or an
/// export.pdb-only player and a OneLibrary one show different orders:
/// gapped positions, a newly shown slot at 0 and a hidden slot that kept its
/// position get rekordbox's numbering, and a menu item exportLibrary.db does
/// not know gets no row.
#[test]
fn menu_rows_number_and_filter_the_slots_as_export_library_db_does() {
    use rbl_onelibrary::build::reference::MENU_ITEMS;
    use rbl_onelibrary::settings::{renumbered, MenuSlot, StickSettings};
    let mut settings = StickSettings::default();
    for slots in [&mut settings.categories, &mut settings.sorts] {
        for slot in slots.iter_mut().filter(|s| s.visible) {
            slot.seq *= 3;
        }
        let hidden = slots.iter().position(|s| !s.visible).unwrap();
        slots[hidden].visible = true;
        slots[hidden].seq = 0;
        let shown = slots.iter().position(|s| s.visible && s.seq > 3).unwrap();
        slots[shown].visible = false;
        slots.push(MenuSlot { id: 90, menu_item: 999, name: "NEW".into(), seq: 2, visible: true });
    }
    let expected = |slots: &[MenuSlot]| {
        let mut rows: Vec<(u16, bool, u16)> = renumbered(slots)
            .iter()
            .filter(|s| MENU_ITEMS.iter().any(|(id, _, _)| *id == s.menu_item))
            .map(|s| (s.menu_item as u16, s.visible, s.seq as u16))
            .collect();
        rows.sort_unstable();
        rows
    };
    let u2 = |row: &[u8], at: usize| u16::from_le_bytes([row[at], row[at + 1]]);
    let (categories, sorts) = rbl_export::menu_rows(&settings);
    let mut got: Vec<(u16, bool, u16)> = categories.iter().map(|r| (u2(r, 0), r[5] & 1 == 0, u2(r, 6))).collect();
    got.sort_unstable();
    assert_eq!(got, expected(&settings.categories));
    let mut got: Vec<(u16, bool, u16)> = sorts.iter().map(|r| (u2(r, 0), r[4] & 1 == 0, u16::from(r[5]))).collect();
    got.sort_unstable();
    assert_eq!(got, expected(&settings.sorts));
}

/// #637: a player shows DATE ADDED from string slot 15, and rekordbox keeps
/// the file's creation date in slot 10.
#[test]
fn an_export_writes_the_date_added_and_the_date_created_where_rekordbox_does() {
    let src = tempfile::tempdir().unwrap();
    let dest = common::stick();
    let mut t = track(src.path(), 1, "Rise Up", "TRIODE");
    t.date_added = "2025-08-12".into();
    t.metadata.date_created = "2025-08-07".into();
    export(dest.path(), &[t], &[]).unwrap();

    let bytes = std::fs::read(dest.path().join("PIONEER/rekordbox/export.pdb")).unwrap();
    let pdb = rbl_pdb::Pdb::parse(&bytes).unwrap();
    let table = pdb.table(rbl_pdb::PageType::Tracks).unwrap();
    let row = &pdb.track_rows(table)[0];
    assert_eq!((row.date_added.as_str(), row.date_created.as_str()), ("2025-08-12", "2025-08-07"));
}

/// The tags' master id both files carry is rekordbox 7's, `DBID + 1`, not
/// the `DBID` rekordbox 6 wrote, which made rekordbox 7 ask for a My Tag
/// resync "after starting rekordbox 6" (#640).
#[test]
fn the_my_tag_master_id_is_not_rekordbox_6s() {
    let src = tempfile::tempdir().unwrap();
    let dest = common::stick();
    let sync = rbl_export::SyncSource { db_id: 6_230_574, ..Default::default() };
    rbl_export::export_full(dest.path(), &[track(src.path(), 1, "One", "A")], &[], &[], None, Some(&sync), &mut |_| {}).unwrap();
    let db = rbl_onelibrary::ExportLibrary::open_read_only(&dest.path().join("PIONEER/rekordbox/exportLibrary.db")).unwrap();
    let property: i64 = db.connection().query_row("SELECT myTagMasterDBID FROM property", [], |r| r.get(0)).unwrap();
    assert_eq!(property, 6_230_575);
    let bytes = std::fs::read(dest.path().join("PIONEER/rekordbox/exportExt.pdb")).unwrap();
    let ext = rbl_pdb::Pdb::parse(&bytes).unwrap();
    let master = ext.rows(ext.table(rbl_pdb::PageType::PlaylistTree).expect("type 7, the master row"))[0];
    assert_eq!(ext.u4_at(master, 0x18), 6_230_575);
}

/// #824: exportLibrary.db describes the converted file's real rate and depth,
/// the same as the pdb row and the manifest profile.
#[test]
fn converted_tracks_carry_the_written_rate_and_depth_in_export_library_db() {
    use rbl_export::{CompatibilityFormat, ExportOptions, export_with_options};
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rbl-audio/tests/fixtures");
    // (fixture, format, extension, rate, depth)
    for (fixture, format, ext, rate, depth) in [
        ("stereo-96k.flac", CompatibilityFormat::Wav, "wav", 48_000_i64, 24_i64),
        ("stereo-96k.flac", CompatibilityFormat::Aiff, "aiff", 48_000, 24),
        ("stereo-96k.flac", CompatibilityFormat::Mp3, "mp3", 44_100, 16),
        ("clicks-22k-alac.m4a", CompatibilityFormat::Wav, "wav", 44_100, 16),
    ] {
        let src = tempfile::tempdir().unwrap();
        let dest = common::stick();
        let source = src.path().join(fixture);
        std::fs::copy(fixtures.join(fixture), &source).unwrap();
        let tracks = vec![SourceTrack { id: 5, source_path: source, title: "T".into(), artist: "A".into(), ..Default::default() }];
        export_with_options(dest.path(), &tracks, &[], &[],
            &ExportOptions { compatibility: Some(format), ..Default::default() }, &mut |_| {}).unwrap();
        let manifest = rbl_export::Manifest::load(dest.path()).unwrap();
        let audio = dest.path().join(manifest.tracks[0].audio.trim_start_matches('/'));
        assert_eq!(audio.extension().unwrap(), ext);
        let one = rbl_onelibrary::ExportLibrary::open_read_only(&dest.path().join("PIONEER/rekordbox/exportLibrary.db")).unwrap();
        let (db_rate, db_depth): (i64, i64) = one.connection()
            .query_row("SELECT samplingRate, bitDepth FROM content", [], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
        assert_eq!((db_rate, db_depth), (rate, depth), "{fixture} -> {ext}");
        let pdb_bytes = std::fs::read(dest.path().join("PIONEER/rekordbox/export.pdb")).unwrap();
        let pdb = rbl_pdb::Pdb::parse(&pdb_bytes).unwrap();
        let rows = pdb.track_rows(pdb.table(rbl_pdb::PageType::Tracks).unwrap());
        assert_eq!((i64::from(rows[0].sample_rate), i64::from(rows[0].sample_depth)), (db_rate, db_depth));
        if ext == "wav" {
            // The header of the file actually written.
            let bytes = std::fs::read(&audio).unwrap();
            assert_eq!(i64::from(u32::from_le_bytes(bytes[24..28].try_into().unwrap())), rate);
            assert_eq!(i64::from(u16::from_le_bytes(bytes[34..36].try_into().unwrap())), depth);
        }
    }
}
