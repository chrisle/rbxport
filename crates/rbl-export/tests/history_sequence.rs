//! Ordinary Device Library snapshots order history by its 16-bit sequence.
#![allow(clippy::unwrap_used)]
use rbl_pdb::build::{device_sql_string, FileBuilder};

#[test]
fn history_import_keeps_legacy_ids_and_mirrored_positions() {
    use rbl_export::snapshot::{HistoryFormat, HistoryPlay, Snapshot};

    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("PIONEER/rekordbox");
    std::fs::create_dir_all(&directory).unwrap();
    let mut file = FileBuilder::new(4096);
    file.add_table(11, &[
        rbl_pdb::rows::simple_named_row(7, "Legacy set"),
        rbl_pdb::rows::simple_named_row(27, "Mirrored set"),
    ]);
    let rows = [(1_u32, 7_u32, 0_u16), (1, 7, 3), (2, 27, 2), (3, 27, 6)]
        .map(|(track, history, sequence)| {
            let mut row = track.to_le_bytes().to_vec();
            row.extend_from_slice(&history.to_le_bytes());
            row.extend_from_slice(&sequence.to_le_bytes());
            row.extend_from_slice(&[1, 0]);
            row
        });
    file.add_table(12, &rows);
    std::fs::write(directory.join("export.pdb"), file.finish()).unwrap();

    let path = directory.join("exportLibrary.db");
    let mut one = rbl_onelibrary::build::Builder::create(&path).unwrap();
    one.add_history(7, "OneLibrary set", 0, 1, false).unwrap();
    one.add_history_track(7, 3, 1).unwrap();
    one.add_history(8, "Mirrored set", 0, 2, false).unwrap();
    one.add_history_track(8, 2, 1).unwrap();
    one.add_history_track(8, 3, 3).unwrap();
    one.finish("Fixture", "2026-11-26", 0).unwrap();

    let play = |ordinal, content_id| HistoryPlay { ordinal: Some(ordinal), content_id };
    let imports = Snapshot::read_history_import(root.path()).unwrap();
    assert_eq!(imports.len(), 3);
    assert_eq!(imports[0].source.format, HistoryFormat::OneLibrary);
    assert_eq!(imports[0].source.session_id, 7);
    let mirrored = &imports[1];
    assert_eq!(mirrored.source.session_id, 8);
    assert_eq!(mirrored.source.plays, [play(1, 2), play(3, 3)]);
    assert_eq!(mirrored.aliases.len(), 1);
    assert_eq!(mirrored.aliases[0].format, HistoryFormat::DeviceLibrary);
    assert_eq!(mirrored.aliases[0].session_id, 27);
    assert_eq!(mirrored.aliases[0].plays, [play(2, 2), play(6, 3)]);
    let legacy = &imports[2];
    assert_eq!(legacy.history.id, 9);
    assert_eq!(legacy.source.format, HistoryFormat::DeviceLibrary);
    assert_eq!(legacy.source.session_id, 7);
    assert_eq!(legacy.source.plays, [play(0, 1), play(3, 1)]);

    let db = rbl_onelibrary::playlists::open_read_write(&path).unwrap();
    db.execute("INSERT INTO history VALUES (99, 9, 'Added later', 0, 0)", []).unwrap();
    drop(db);
    let updated = Snapshot::read_history_import(root.path()).unwrap();
    assert_eq!(updated[3].history.id, 100);
    assert_eq!(updated[3].source, legacy.source);
    assert_eq!(Snapshot::read(root.path()).unwrap().legacy_history[0].id, 7);
}

#[test]
fn mixed_on_air_flags_do_not_reorder_played_history() {
    let root = tempfile::tempdir().unwrap();
    let mut file = FileBuilder::new(4096);
    let names: Vec<_> = [(7_u32, "First"), (8, "Second")]
        .into_iter()
        .map(|(id, name)| {
            let mut row = id.to_le_bytes().to_vec();
            row.extend_from_slice(&device_sql_string(name));
            row
        })
        .collect();
    file.add_table(11, &names);
    let rows: Vec<_> = [
        (2_u32, 7_u32, 2_u16, 0_u8),
        (1, 7, 1, 1),
        (1, 7, 3, 0),
        (4, 8, 2, 0),
        (3, 8, 1, 1),
    ]
    .into_iter()
    .map(|(track, history, sequence, on_air)| {
        let mut row = track.to_le_bytes().to_vec();
        row.extend_from_slice(&history.to_le_bytes());
        row.extend_from_slice(&sequence.to_le_bytes());
        row.extend_from_slice(&[on_air, 0]);
        row
    })
    .collect();
    file.add_table(12, &rows);
    let bytes = file.finish();
    let directory = root.path().join("PIONEER/rekordbox");
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("export.pdb");
    std::fs::write(&path, &bytes).unwrap();
    for _ in 0..2 {
        let snapshot = rbl_export::snapshot::Snapshot::read(root.path()).unwrap();
        for history in [&snapshot.history, &snapshot.legacy_history] {
            assert_eq!(
                history
                    .iter()
                    .map(|h| (h.id, h.name.as_str(), h.tracks.as_slice()))
                    .collect::<Vec<_>>(),
                [
                    (7, "First", [1, 2, 1].as_slice()),
                    (8, "Second", [3, 4].as_slice())
                ]
            );
        }
        assert!(snapshot.one.is_none());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }
}

#[test]
fn an_oversized_history_from_the_current_writer_keeps_its_order() {
    let root = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let tracks: Vec<_> = (1_u64..=2)
        .map(|id| {
            let path = source.path().join(format!("generated-{id}.mp3"));
            std::fs::write(&path, [7; 128]).unwrap();
            rbl_export::SourceTrack {
                id,
                source_path: path,
                title: format!("Track {id}"),
                ..Default::default()
            }
        })
        .collect();
    let playlists = [rbl_export::SourcePlaylist {
        id: 1,
        name: "Generated".into(),
        track_indices: vec![0, 1],
        ..Default::default()
    }];
    rbl_export::export(root.path(), &tracks, &playlists).unwrap();
    let mut database = rbl_onelibrary::playlists::open_read_write(
        &root.path().join("PIONEER/rekordbox/exportLibrary.db"),
    )
    .unwrap();
    let transaction = database.transaction().unwrap();
    transaction
        .execute("INSERT INTO history VALUES(7,1,'Oversized',0,0)", [])
        .unwrap();
    {
        let mut insert = transaction
            .prepare("INSERT INTO history_content(history_id,content_id,sequenceNo) VALUES(7,?2,?1)")
            .unwrap();
        for sequence in 1..=65_536 {
            let content = if sequence == 65_536 { 2 } else { 1 };
            insert.execute([sequence, content]).unwrap();
        }
    }
    transaction.commit().unwrap();
    drop(database);
    rbl_export::export(root.path(), &tracks, &playlists).unwrap();
    let path = root.path().join("PIONEER/rekordbox/export.pdb");
    let before = std::fs::read(&path).unwrap();
    let parsed = rbl_pdb::Pdb::parse(&before).unwrap();
    let raw_rows = parsed.rows(parsed.table(rbl_pdb::PageType::Other(12)).unwrap());
    assert_eq!(raw_rows.len(), 65_536);
    let last = raw_rows.last().unwrap().offset;
    assert_eq!(
        u32::from_le_bytes(before[last + 8..last + 12].try_into().unwrap()),
        65_536
    );
    for _ in 0..2 {
        let snapshot = rbl_export::snapshot::Snapshot::read(root.path()).unwrap();
        for histories in [&snapshot.history, &snapshot.legacy_history] {
            assert_eq!(histories.len(), 1);
            assert_eq!(histories[0].tracks.len(), 65_536);
            assert!(histories[0].tracks[..65_535].iter().all(|id| *id == 1));
            assert_eq!(histories[0].tracks[65_535], 2);
        }
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
}

fn set_player_history(
    root: &std::path::Path,
    format: rbl_export::device_library::Format,
    sessions: &[(u32, &[u32])],
) {
    use rbl_export::device_library::Format;
    let dir = root.join("PIONEER/rekordbox");
    match format {
        Format::DeviceLibrary => {
            let path = dir.join("export.pdb");
            let originals = std::fs::read(&path).unwrap();
            let names: Vec<_> = sessions.iter().map(|(id, _)| rbl_pdb::rows::simple_named_row(*id, "Player set")).collect();
            let pdb = rbl_pdb::build::replace_table(&originals, 11, &names).unwrap();
            let plays: Vec<_> = sessions.iter().flat_map(|(id, tracks)| {
                tracks.iter().enumerate().map(move |(position, track)| {
                    let mut row = track.to_le_bytes().to_vec();
                    row.extend_from_slice(&id.to_le_bytes());
                    row.extend_from_slice(&u32::try_from(position + 1).unwrap().to_le_bytes());
                    row
                })
            }).collect();
            std::fs::write(path, rbl_pdb::build::replace_table(&pdb, 12, &plays).unwrap()).unwrap();
        }
        Format::OneLibrary => {
            let db = rbl_onelibrary::playlists::open_read_write(&dir.join("exportLibrary.db")).unwrap();
            db.execute_batch("DELETE FROM history_content; DELETE FROM history;").unwrap();
            for &(id, tracks) in sessions {
                db.execute("INSERT INTO history VALUES(?1,?1,'Player set',0,0)", [id]).unwrap();
                for (index, track) in tracks.iter().enumerate() {
                    db.execute("INSERT INTO history_content(history_id,content_id,sequenceNo) VALUES (?1,?2,?3)",
                        rusqlite::params![id, track, i64::try_from(index + 1).unwrap()]).unwrap();
                }
            }
        }
    }
}

#[test]
fn independently_numbered_player_histories_are_compared_and_imported_by_recording() {
    use rbl_export::catalogs::{inspect, CatalogDifference};
    use rbl_export::device_library::Format;
    use rbl_export::snapshot::Snapshot;

    let source = tempfile::tempdir().unwrap();
    let stick = tempfile::tempdir().unwrap();
    let root = stick.path();
    rbl_export::export(root, &history_tracks(source.path()), &[]).unwrap();
    let database = root.join("PIONEER/rekordbox/exportLibrary.db");
    let writer = rbl_onelibrary::playlists::open_read_write(&database).unwrap();
    writer.execute_batch(
        "PRAGMA foreign_keys=OFF;
         UPDATE content SET content_id=content_id+100;
         UPDATE content SET rating=153 WHERE content_id=101;",
    ).unwrap();
    drop(writer);

    set_player_history(root, Format::OneLibrary, &[(8, &[101, 102, 101])]);
    assert!(inspect(root).differences.contains(&CatalogDifference::PlayerHistory));
    set_player_history(root, Format::DeviceLibrary, &[(7, &[1, 2, 1])]);
    assert!(!inspect(root).differences.contains(&CatalogDifference::PlayerHistory));

    let imports = Snapshot::read_history_import(root).unwrap();
    assert_eq!(imports.len(), 1);
    let mirrored = &imports[0];
    assert_eq!(mirrored.source.session_id, 8);
    assert_eq!(mirrored.history.tracks, [101, 102, 101]);
    assert_eq!(mirrored.aliases.len(), 1);
    assert_eq!(mirrored.aliases[0].session_id, 7);
    assert_eq!(
        mirrored.aliases[0].plays.iter().map(|play| play.content_id).collect::<Vec<_>>(),
        [1, 2, 1],
    );

    set_player_history(root, Format::DeviceLibrary, &[(7, &[1, 1, 2])]);
    assert!(inspect(root).differences.contains(&CatalogDifference::PlayerHistory));
    assert_eq!(Snapshot::read_history_import(root).unwrap().len(), 2);

    let writer = rbl_onelibrary::playlists::open_read_write(&database).unwrap();
    writer.execute("UPDATE content SET content_id=1 WHERE content_id=103", []).unwrap();
    drop(writer);
    set_player_history(root, Format::DeviceLibrary, &[(7, &[1])]);
    set_player_history(root, Format::OneLibrary, &[(7, &[1]), (8, &[101])]);
    let imports = Snapshot::read_history_import(root).unwrap();
    assert_eq!(imports.len(), 2);
    assert_eq!(imports[0].aliases, []);
    assert_eq!(imports[1].source.session_id, 8);
    assert_eq!(imports[1].aliases.len(), 1);
    assert_eq!(imports[1].aliases[0].session_id, 7);
}

fn history_tracks(folder: &std::path::Path) -> Vec<rbl_export::SourceTrack> {
    (1..=3).map(|id: u8| {
        let source_path = folder.join(format!("player-{id}.mp3"));
        std::fs::write(&source_path, [id; 1024]).unwrap();
        rbl_export::SourceTrack { id: u64::from(id), source_path, title: format!("Player {id}"), ..Default::default() }
    }).collect()
}

fn renumber_history_fixture(root: &std::path::Path, legacy_offset: u32, one_offset: u32) {
    use rbl_export::device_library::Format;
    use rbl_pdb::PageType;
    let dir = root.join("PIONEER/rekordbox");
    let classic = dir.join("export.pdb");
    let mut bytes = std::fs::read(&classic).unwrap();
    let pdb = rbl_pdb::Pdb::parse(&bytes).unwrap();
    let positions: Vec<_> = [(PageType::Tracks, 0x48), (PageType::Other(12), 0)]
        .into_iter().flat_map(|(kind, field)| {
            pdb.rows(pdb.table(kind).unwrap()).into_iter().map(move |row| row.offset + field)
        }).collect();
    for position in positions {
        let id = u32::from_le_bytes(bytes[position..position + 4].try_into().unwrap());
        bytes[position..position + 4].copy_from_slice(&(id + legacy_offset).to_le_bytes());
    }
    std::fs::write(classic, bytes).unwrap();
    let writer = rbl_onelibrary::playlists::open_read_write(&dir.join(Format::OneLibrary.file_name())).unwrap();
    writer.execute_batch("PRAGMA foreign_keys=OFF;").unwrap();
    writer.execute("UPDATE content SET content_id=content_id+?1", [one_offset]).unwrap();
    writer.execute("UPDATE history_content SET content_id=content_id+?1", [one_offset]).unwrap();
}

#[test]
fn export_mirrors_player_history_after_the_catalogs_assign_different_track_ids() {
    use rbl_export::device_library::Format;
    for player in [Format::DeviceLibrary, Format::OneLibrary] {
        for offsets in [(0, 100), (100, 100), (100, 200)] {
            mirror_renumbered_history(player, offsets);
        }
    }
}

fn mirror_renumbered_history(player: rbl_export::device_library::Format, offsets: (u32, u32)) {
    use rbl_export::{device_library::Format, snapshot::Snapshot, ExportOptions, SyncSource};
    let source = tempfile::tempdir().unwrap();
    let stick = tempfile::tempdir().unwrap();
    let root = stick.path();
    let tracks = history_tracks(source.path());
    let owner = SyncSource { db_id: 123, ..Default::default() };
    let options = ExportOptions { sync: Some(&owner), ..Default::default() };
    let run = || rbl_export::export_with_options(root, &tracks, &[], &[], &options, &mut |_| {});
    run().unwrap();
    set_player_history(root, Format::OneLibrary, &[(7, &[1, 2, 1])]);
    run().unwrap();

    renumber_history_fixture(root, offsets.0, offsets.1);
    let player_offset = match player {
        Format::DeviceLibrary => offsets.0,
        Format::OneLibrary => offsets.1,
    };
    let extended = [1, 2, 1, 3, 3].map(|id| id + player_offset);
    set_player_history(root, player, &[(7, &extended)]);

    let plan = rbl_export::plan::preview(root, &tracks, &[], &[], &options).unwrap();
    assert_eq!(plan.tracks.len(), tracks.len(), "{player:?}");
    assert_eq!(plan.estimate.copy_bytes, 0, "{player:?}");
    let report = run().unwrap();
    assert!(report.verified);
    assert_eq!(report.bytes_copied, 0);
    let histories = Snapshot::read_history_import(root).unwrap();
    assert_eq!(histories.len(), 1, "{player:?}, {offsets:?}");
    assert_eq!(histories[0].history.id, 7);
    assert_eq!(histories[0].history.tracks, [1, 2, 1, 3, 3].map(|id| id + offsets.1));
    assert_eq!(histories[0].aliases.len(), 1);
    assert_eq!(histories[0].aliases[0].plays.len(), 5);
    assert!(run().unwrap().up_to_date);
}

#[test]
fn redistributing_an_append_to_a_shared_session_keeps_its_id_and_repeated_plays() {
    use rbl_export::{device_library::Format, snapshot::Snapshot, ExportOptions, SyncSource};
    for format in [Format::DeviceLibrary, Format::OneLibrary] {
        let folder = tempfile::tempdir().unwrap();
        let usb = tempfile::tempdir().unwrap();
        let root = usb.path();
        let tracks = history_tracks(folder.path());
        let ownership = SyncSource { db_id: 123, ..Default::default() };
        let options = ExportOptions { sync: Some(&ownership), ..Default::default() };
        let run = || rbl_export::export_with_options(root, &tracks, &[], &[], &options, &mut |_| {});
        run().unwrap();
        assert!(rbl_export::Manifest::load(root).unwrap().history_epoch(123).is_some());
        set_player_history(root, format, &[(7, &[1, 2, 1])]);
        run().unwrap();
        let shared = Snapshot::read(root).unwrap();
        assert_eq!(shared.history[0].tracks, [1, 2, 1]);
        assert_eq!(shared.legacy_history[0].tracks, [1, 2, 1]);

        set_player_history(root, format, &[(7, &[1, 2, 1, 3, 3])]);
        let report = run().unwrap();
        assert_eq!(report.bytes_copied, 0);
        let histories = Snapshot::read_history_import(root).unwrap();
        assert_eq!(histories.len(), 1);
        assert_eq!(histories[0].history.id, 7);
        assert_eq!(histories[0].history.tracks, [1, 2, 1, 3, 3]);
        assert_eq!(histories[0].source.plays.len(), 5);
        assert_eq!(histories[0].aliases.len(), 1);
        assert_eq!(histories[0].aliases[0].plays.len(), 5);
        assert!(run().unwrap().up_to_date);
    }
}

#[test]
fn independent_identical_sessions_each_keep_a_copy_in_both_catalogs() {
    use rbl_export::{device_library::Format, snapshot::Snapshot};
    let folder = tempfile::tempdir().unwrap();
    let usb = tempfile::tempdir().unwrap();
    let root = usb.path();
    let tracks = history_tracks(folder.path());
    let run = || rbl_export::export(root, &tracks, &[]);
    run().unwrap();
    let plays = &[2, 2, 1];
    set_player_history(root, Format::OneLibrary, &[(8, plays)]);
    set_player_history(root, Format::DeviceLibrary, &[(7, plays), (8, plays)]);
    let before = Snapshot::read_history_import(root).unwrap();
    assert_eq!(before.len(), 2);
    let same_id = before.iter().find(|session| session.history.id == 8).unwrap();
    assert_eq!(same_id.source.session_id, 8);
    assert_eq!(same_id.aliases[0].session_id, 8);
    run().unwrap();
    let after = Snapshot::read_history_import(root).unwrap();
    assert_eq!(after.len(), 2);
    assert!(after.iter().all(|session| session.history.tracks == plays && session.aliases.len() == 1));
    assert!(run().unwrap().up_to_date);
}

#[test]
fn concurrently_appended_shared_histories_leave_the_original_catalogs_as_the_players_wrote_them() {
    use rbl_export::{device_library::Format, ExportOptions, SyncSource};
    let folder = tempfile::tempdir().unwrap();
    let usb = tempfile::tempdir().unwrap();
    let root = usb.path();
    let tracks = history_tracks(folder.path());
    let owner = SyncSource { db_id: 123, ..Default::default() };
    let options = ExportOptions { sync: Some(&owner), ..Default::default() };
    let run = || rbl_export::export_with_options(root, &tracks, &[], &[], &options, &mut |_| {});
    run().unwrap();
    set_player_history(root, Format::OneLibrary, &[(7, &[1, 2])]);
    run().unwrap();
    set_player_history(root, Format::OneLibrary, &[(7, &[1, 2, 1])]);
    set_player_history(root, Format::DeviceLibrary, &[(7, &[1, 2, 3])]);
    let dir = root.join("PIONEER/rekordbox");
    let bytes = || ["export.pdb", "exportLibrary.db"].map(|name| std::fs::read(dir.join(name)).unwrap());
    let before = bytes();
    let error = run().unwrap_err();
    assert!(error.to_string().contains("different edits to play history"), "{error}");
    assert_eq!(bytes(), before);
}
