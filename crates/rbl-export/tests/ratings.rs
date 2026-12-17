//! OneLibrary stores star counts, independently of rekordbox XML's 51 scale.
#![allow(clippy::pedantic, clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::Path;

fn export_stars(root: &Path, source: &Path) {
    let tracks: Vec<_> = (0..=5)
        .map(|rating| {
            let path = source.join(format!("stars-{rating}.mp3"));
            std::fs::write(&path, [0; 2048]).unwrap();
            rbl_export::SourceTrack {
                source_path: path,
                title: format!("Stars {rating}"),
                rating,
                analysis: vec![("DAT".into(), rbl_anlz::AnlzBuilder::new().path("/x.mp3").finish())],
                ..Default::default()
            }
        })
        .collect();
    rbl_export::export(root, &tracks, &[]).unwrap();
}

#[test]
fn exported_one_library_ratings_are_raw_star_counts() {
    let source = tempfile::tempdir().unwrap();
    let usb = common::stick();
    export_stars(usb.path(), source.path());

    let db = rbl_onelibrary::ExportLibrary::open_read_only(
        &usb.path().join("PIONEER/rekordbox/exportLibrary.db"),
    ).unwrap();
    let mut query = db.connection().prepare("SELECT rating FROM content ORDER BY content_id").unwrap();
    let ratings: Vec<i64> = query.query_map([], |row| row.get(0)).unwrap()
        .collect::<Result<_, _>>().unwrap();
    assert_eq!(ratings, vec![0, 1, 2, 3, 4, 5]);
}

#[test]
fn one_library_star_counts_survive_snapshot_and_legacy_conversion() {
    let source = tempfile::tempdir().unwrap();
    let usb = common::stick();
    export_stars(usb.path(), source.path());
    let dir = usb.path().join("PIONEER/rekordbox");
    // Supply independent device-format values rather than trusting the exporter.
    let db = rusqlite::Connection::open(dir.join("exportLibrary.db")).unwrap();
    db.pragma_update(None, "cipher", "sqlcipher").unwrap();
    db.pragma_update(None, "legacy", 4).unwrap();
    db.pragma_update(None, "key", rbl_onelibrary::key::passphrase().unwrap()).unwrap();
    db.execute("UPDATE content SET rating = content_id - 1", []).unwrap();
    drop(db);
    std::fs::remove_file(dir.join("export.pdb")).unwrap();

    let before = rbl_export::snapshot::Snapshot::read(usb.path()).unwrap();
    let ratings: Vec<_> = before.one.unwrap().tracks.iter().map(|t| t.rating).collect();
    assert_eq!(ratings, vec![0, 1, 2, 3, 4, 5]);

    rbl_export::create_library(usb.path(), None, &[], None).unwrap();
    let after = rbl_export::snapshot::Snapshot::read(usb.path()).unwrap();
    assert_eq!(after.one, after.legacy);
    let ratings: Vec<_> = after.legacy.unwrap().tracks.iter().map(|t| t.rating).collect();
    assert_eq!(ratings, vec![0, 1, 2, 3, 4, 5]);
}

#[test]
fn resync_repairs_the_old_xml_scale_without_discarding_other_device_edits() {
    let source = tempfile::tempdir().unwrap();
    let usb = common::stick();
    export_stars(usb.path(), source.path());
    let db = rusqlite::Connection::open(usb.path().join("PIONEER/rekordbox/exportLibrary.db")).unwrap();
    db.pragma_update(None, "cipher", "sqlcipher").unwrap();
    db.pragma_update(None, "legacy", 4).unwrap();
    db.pragma_update(None, "key", rbl_onelibrary::key::passphrase().unwrap()).unwrap();
    db.execute("UPDATE content SET rating=rating*51", []).unwrap();
    drop(db);
    export_stars(usb.path(), source.path());
    let snapshot = rbl_export::snapshot::Snapshot::read(usb.path()).unwrap();
    assert_eq!(snapshot.one, snapshot.legacy);
    assert_eq!(snapshot.one.unwrap().tracks.iter().map(|track| track.rating).collect::<Vec<_>>(), vec![0, 1, 2, 3, 4, 5]);

    let db = rusqlite::Connection::open(usb.path().join("PIONEER/rekordbox/exportLibrary.db")).unwrap();
    db.pragma_update(None, "cipher", "sqlcipher").unwrap();
    db.pragma_update(None, "legacy", 4).unwrap();
    db.pragma_update(None, "key", rbl_onelibrary::key::passphrase().unwrap()).unwrap();
    db.execute("UPDATE content SET rating=rating*51, djComment='Device edit' WHERE content_id=6", []).unwrap();
    drop(db);
    let tracks = (0..=5).map(|rating| rbl_export::SourceTrack {
        source_path: source.path().join(format!("stars-{rating}.mp3")), title: format!("Stars {rating}"), rating,
        analysis: vec![("DAT".into(), rbl_anlz::AnlzBuilder::new().path("/x.mp3").finish())], ..Default::default()
    }).collect::<Vec<_>>();
    assert!(matches!(rbl_export::export(usb.path(), &tracks, &[]), Err(rbl_export::ExportError::Conflict(_))));
}

fn raw_one_library_ratings(root: &Path) -> Vec<i64> {
    let db = rbl_onelibrary::ExportLibrary::open_read_only(
        &root.join("PIONEER/rekordbox/exportLibrary.db"),
    ).unwrap();
    let mut query = db.connection().prepare("SELECT rating FROM content ORDER BY content_id").unwrap();
    let ratings = query.query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
    ratings
}

/// A stick exported by v1.6.0 or earlier holds `content.rating` as stars x 51.
/// The CDJ-3000X reads only `exportLibrary.db` and takes that column as the
/// star count, so such a stick shows no stars (#347). The next sync must write
/// the raw column back as 0 to 5, not merely read it as stars.
#[test]
fn resync_rewrites_an_old_scaled_stick_as_raw_star_counts() {
    let source = tempfile::tempdir().unwrap();
    let usb = common::stick();
    export_stars(usb.path(), source.path());
    let db = rusqlite::Connection::open(usb.path().join("PIONEER/rekordbox/exportLibrary.db")).unwrap();
    db.pragma_update(None, "cipher", "sqlcipher").unwrap();
    db.pragma_update(None, "legacy", 4).unwrap();
    db.pragma_update(None, "key", rbl_onelibrary::key::passphrase().unwrap()).unwrap();
    db.execute("UPDATE content SET rating=rating*51", []).unwrap();
    drop(db);
    assert_eq!(raw_one_library_ratings(usb.path()), vec![0, 51, 102, 153, 204, 255]);

    export_stars(usb.path(), source.path());
    assert_eq!(raw_one_library_ratings(usb.path()), vec![0, 1, 2, 3, 4, 5]);
}

const OWNER: u64 = 222;

fn owned_track(folder: &Path) -> rbl_export::SourceTrack {
    let source_path = folder.join("fixture.mp3");
    std::fs::write(&source_path, [1; 2048]).unwrap();
    rbl_export::SourceTrack {
        id: 17,
        source_path,
        title: "Player rating fixture".into(),
        rating: 2,
        analysis: vec![("DAT".into(), rbl_anlz::AnlzBuilder::new().path("/x.mp3").finish())],
        ..Default::default()
    }
}

fn sync_rating(root: &Path, track: &rbl_export::SourceTrack) -> rbl_export::Result<rbl_export::ExportReport> {
    rbl_export::export_with_options(
        root,
        std::slice::from_ref(track),
        &[],
        &[],
        &rbl_export::ExportOptions { db_id_override: Some(OWNER), ..Default::default() },
        &mut |_| {},
    )
}

fn rate_on_stick(root: &Path, format: rbl_export::device_library::Format, stars: u8) {
    use rbl_export::device_library::Format;
    let path = root.join("PIONEER/rekordbox").join(format.file_name());
    match format {
        Format::DeviceLibrary => {
            let mut bytes = std::fs::read(&path).unwrap();
            let pdb = rbl_pdb::Pdb::parse(&bytes).unwrap();
            let tracks = pdb.table(rbl_pdb::PageType::Tracks).unwrap();
            let offset = pdb.rows(tracks)[0].offset;
            bytes[offset + 0x59] = stars;
            std::fs::write(path, bytes).unwrap();
        }
        Format::OneLibrary => {
            let writer = rbl_onelibrary::playlists::open_read_write(&path).unwrap();
            writer.execute("UPDATE content SET rating=?1", [stars]).unwrap();
        }
    }
}

fn assert_both_ratings(root: &Path, stars: u32) {
    let snapshot = rbl_export::snapshot::Snapshot::read(root).unwrap();
    assert_eq!(snapshot.one, snapshot.legacy);
    assert_eq!(snapshot.one.unwrap().tracks[0].rating, stars);
}

#[test]
fn a_player_rating_survives_an_ordinary_repeat_export_in_both_directions() {
    use rbl_export::device_library::Format;
    for format in [Format::DeviceLibrary, Format::OneLibrary] {
        let source = tempfile::tempdir().unwrap();
        let usb = common::stick();
        let mut track = owned_track(source.path());
        sync_rating(usb.path(), &track).unwrap();
        rate_on_stick(usb.path(), format, 4);
        let changed = sync_rating(usb.path(), &track).unwrap();
        assert_eq!(changed.bytes_copied, 0);
        assert_both_ratings(usb.path(), 4);
        assert_eq!(track.rating, 2);
        assert!(sync_rating(usb.path(), &track).unwrap().up_to_date);

        track.comment = "A separate collection edit".into();
        sync_rating(usb.path(), &track).unwrap();
        assert_both_ratings(usb.path(), 4);
        let one = rbl_export::snapshot::Snapshot::read(usb.path()).unwrap().one.unwrap();
        assert_eq!(one.tracks[0].comment, track.comment);

        track.rating = 1;
        sync_rating(usb.path(), &track).unwrap();
        assert_both_ratings(usb.path(), 1);
    }
}

/// Dropping a track on a device playlist rewrites the record the next export
/// tells a player's stars from the collection's by.
#[test]
fn a_player_rating_survives_an_export_after_a_track_is_dropped_on_the_device() {
    use rbl_export::device_library::{self, Format};
    for rated_first in [true, false] {
        let source = tempfile::tempdir().unwrap();
        let usb = common::stick();
        let mut track = owned_track(source.path());
        let list = rbl_export::SourcePlaylist { id: 1, name: "Set".into(), track_indices: vec![0], ..Default::default() };
        let sync = |track: &rbl_export::SourceTrack| rbl_export::export_with_options(
            usb.path(), std::slice::from_ref(track), std::slice::from_ref(&list), &[],
            &rbl_export::ExportOptions { db_id_override: Some(OWNER), ..Default::default() }, &mut |_| {},
        );
        let rate = || [Format::DeviceLibrary, Format::OneLibrary].map(|format| rate_on_stick(usb.path(), format, 4));
        sync(&track).unwrap();
        if rated_first { rate(); }
        let dropped_path = source.path().join("dropped.mp3");
        std::fs::write(&dropped_path, [2; 2048]).unwrap();
        let dropped = rbl_export::SourceTrack { id: 18, source_path: dropped_path, title: "Dropped".into(), ..Default::default() };
        let revision = device_library::logical_edit_revision(usb.path()).unwrap().unwrap();
        rbl_export::add_collection_to_device_playlist(usb.path(), Format::OneLibrary, 1, &[dropped], OWNER, false,
            &rbl_export::ExportOptions { expected_catalog_revision: Some(&revision), ..Default::default() }).unwrap();
        if !rated_first { rate(); }

        sync(&track).unwrap();
        let stars = || {
            let snapshot = rbl_export::snapshot::Snapshot::read(usb.path()).unwrap();
            assert_eq!(snapshot.one, snapshot.legacy);
            snapshot.one.unwrap().tracks.iter().find(|row| row.title == track.title).unwrap().rating
        };
        assert_eq!(stars(), 4, "rated before the drop: {rated_first}");
        track.rating = 1;
        sync(&track).unwrap();
        let snapshot = rbl_export::snapshot::Snapshot::read(usb.path()).unwrap();
        assert_eq!(snapshot.one.unwrap().tracks.iter().find(|row| row.title == track.title).unwrap().rating, 1, "a new collection rating still wins");
    }
}

#[test]
fn player_ratings_survive_when_the_same_playlist_uses_different_track_ids() {
    use rbl_export::device_library::Format;
    for offsets in [(100, 0), (0, 100), (100, 100), (100, 200)] {
        for rated in [Format::DeviceLibrary, Format::OneLibrary] {
            sync_renumbered_rating(offsets, rated);
        }
    }
}

fn renumber_rating_fixture(root: &Path, format: rbl_export::device_library::Format, offset_by: u32) {
    use rbl_export::device_library::Format;
    use rbl_pdb::PageType;
    let path = root.join("PIONEER/rekordbox").join(format.file_name());
    match format {
        Format::DeviceLibrary => {
            let mut bytes = std::fs::read(&path).unwrap();
            let pdb = rbl_pdb::Pdb::parse(&bytes).unwrap();
            let track = pdb.rows(pdb.table(PageType::Tracks).unwrap())[0].offset;
            let members: Vec<_> = pdb.rows(pdb.table(PageType::PlaylistEntries).unwrap()).iter()
                .map(|row| row.offset + 4).collect();
            for offset in std::iter::once(track + 0x48).chain(members) {
                let id = u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap());
                bytes[offset..offset + 4].copy_from_slice(&(id + offset_by).to_le_bytes());
            }
            std::fs::write(path, bytes).unwrap();
        }
        Format::OneLibrary => {
            let writer = rbl_onelibrary::playlists::open_read_write(&path).unwrap();
            writer.execute_batch("PRAGMA foreign_keys=OFF;").unwrap();
            writer.execute("UPDATE playlist_content SET content_id=content_id+?1", [offset_by]).unwrap();
            writer.execute("UPDATE content SET content_id=content_id+?1", [offset_by]).unwrap();
        }
    }
}

fn sync_renumbered_rating(offsets: (u32, u32), rated: rbl_export::device_library::Format) {
    use rbl_export::device_library::Format;
    use rbl_export::{export_with_options, ExportOptions, SourcePlaylist};
    let source = tempfile::tempdir().unwrap();
    let usb = tempfile::tempdir().unwrap();
    let track = owned_track(source.path());
    let playlist = SourcePlaylist {
        id: 1,
        name: "Rated set".into(),
        track_indices: vec![0, 0],
        ..SourcePlaylist::default()
    };
    let options = ExportOptions { db_id_override: Some(OWNER), ..ExportOptions::default() };
    let sync = || export_with_options(
        usb.path(), std::slice::from_ref(&track), std::slice::from_ref(&playlist), &[],
        &options,
        &mut |_| {},
    );
    let preview = || rbl_export::plan::preview(
        usb.path(), std::slice::from_ref(&track), std::slice::from_ref(&playlist), &[], &options,
    );
    sync().unwrap();
    renumber_rating_fixture(usb.path(), Format::DeviceLibrary, offsets.0);
    renumber_rating_fixture(usb.path(), Format::OneLibrary, offsets.1);
    let sibling = match rated {
        Format::DeviceLibrary => Format::OneLibrary,
        Format::OneLibrary => Format::DeviceLibrary,
    };
    rate_on_stick(usb.path(), rated, 4);
    rate_on_stick(usb.path(), sibling, 3);
    let dir = usb.path().join("PIONEER/rekordbox");
    let bytes = || ["export.pdb", "exportLibrary.db", "../rbxport/manifest.json"].map(|file| std::fs::read(dir.join(file)).unwrap());
    let before = bytes();
    let error = sync().unwrap_err();
    assert!(error.to_string().contains("changed to different values"), "{offsets:?}, {rated:?}: {error}");
    assert_eq!(preview().unwrap_err().to_string(), error.to_string());
    assert_eq!(bytes(), before);

    rate_on_stick(usb.path(), sibling, 2);
    let comment = |value| {
        let writer = rbl_onelibrary::playlists::open_read_write(&dir.join("exportLibrary.db")).unwrap();
        writer.execute("UPDATE content SET djComment=?1", [value]).unwrap();
    };
    comment("Unrelated player edit");
    for stars in [2, 4] {
        rate_on_stick(usb.path(), rated, stars);
        let before = bytes();
        let error = sync().unwrap_err();
        assert!(error.to_string().contains("changed on the USB"), "{offsets:?}, {rated:?}: {error}");
        assert_eq!(bytes(), before);
    }
    comment("");

    let before = bytes();
    let estimated = preview().unwrap();
    assert_eq!(estimated.tracks.len(), 1, "{offsets:?}, {rated:?}");
    assert_eq!(estimated.estimate.copy_bytes, 0, "{offsets:?}, {rated:?}");
    assert_eq!(bytes(), before);
    let result = sync();
    assert!(result.is_ok(), "{offsets:?}, {rated:?}: {result:?}");
    let report = result.unwrap();
    assert_eq!(report.bytes_copied, 0);
    assert_both_ratings(usb.path(), 4);
    let updated = rbl_export::snapshot::Snapshot::read(usb.path()).unwrap().one.unwrap();
    assert_eq!(updated.tracks[0].id, 1 + offsets.1);
    assert_eq!(updated.playlists[0].tracks, [updated.tracks[0].id; 2]);
    assert!(sync().unwrap().up_to_date);
}

#[test]
fn conflicting_player_or_collection_ratings_leave_both_catalogs_untouched() {
    use rbl_export::device_library::Format;
    for both_players in [false, true] {
        let source = tempfile::tempdir().unwrap();
        let usb = common::stick();
        let mut track = owned_track(source.path());
        sync_rating(usb.path(), &track).unwrap();
        rate_on_stick(usb.path(), Format::OneLibrary, 5);
        if both_players {
            rate_on_stick(usb.path(), Format::DeviceLibrary, 3);
        } else {
            // A zero is an explicit collection rating change, not a missing value.
            track.rating = 0;
        }
        let dir = usb.path().join("PIONEER/rekordbox");
        let names = ["export.pdb", "exportLibrary.db", "../rbxport/manifest.json"];
        let bytes = || names.map(|name| std::fs::read(dir.join(name)).unwrap());
        let before = bytes();
        let error = sync_rating(usb.path(), &track).unwrap_err();
        let expected = if both_players { "changed to different values" } else { "Import its changes before syncing" };
        assert!(error.to_string().contains(expected), "{error}");
        assert_eq!(bytes(), before);
    }
}

#[test]
fn changing_both_track_ids_requires_matching_collection_owners() {
    use rbl_export::device_library::Format;
    let source = tempfile::tempdir().unwrap();
    let usb = tempfile::tempdir().unwrap();
    let track = owned_track(source.path());
    sync_rating(usb.path(), &track).unwrap();
    renumber_rating_fixture(usb.path(), Format::DeviceLibrary, 100);
    renumber_rating_fixture(usb.path(), Format::OneLibrary, 100);
    let dir = usb.path().join("PIONEER/rekordbox");
    let writer = rbl_onelibrary::playlists::open_read_write(&dir.join("exportLibrary.db")).unwrap();
    writer.execute("UPDATE content SET masterContentId=masterContentId+1, rating=4", []).unwrap();
    drop(writer);
    let bytes = || ["export.pdb", "exportLibrary.db", "../rbxport/manifest.json"].map(|file| std::fs::read(dir.join(file)).unwrap());
    let before = bytes();
    let error = sync_rating(usb.path(), &track).unwrap_err();
    assert!(error.to_string().contains("changed the device track identities"), "{error}");
    assert_eq!(bytes(), before);
}

#[test]
fn equal_player_edits_converge_and_synccore_stays_outside_rating_redistribution() {
    use rbl_export::device_library::Format;
    let source = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let track = owned_track(source.path());
    sync_rating(usb.path(), &track).unwrap();
    rate_on_stick(usb.path(), Format::DeviceLibrary, 4);
    rate_on_stick(usb.path(), Format::OneLibrary, 4);
    sync_rating(usb.path(), &track).unwrap();
    assert_both_ratings(usb.path(), 4);
    let core = usb.path().join("PIONEER/rekordbox/exportSyncCore.db");
    std::fs::copy(usb.path().join("PIONEER/rekordbox/exportLibrary.db"), &core).unwrap();
    let original_core = std::fs::read(&core).unwrap();
    rate_on_stick(usb.path(), Format::OneLibrary, 3);
    assert!(sync_rating(usb.path(), &track).is_err());
    assert_eq!(std::fs::read(&core).unwrap(), original_core);
}
