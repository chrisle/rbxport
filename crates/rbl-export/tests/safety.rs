#![allow(
    clippy::pedantic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic
)]

mod common;
use rbl_export::{export_full, verify, Manifest, SourcePlaylist, SourceTrack, SyncSource};
use std::path::Path;

#[test]
fn stopping_export_preserves_the_published_usb_library() {
    for stop_at in [3, 4] {
        let sources = tempfile::tempdir().unwrap();
        let usb = common::stick();
        let tracks = vec![track(sources.path(), 1), track(sources.path(), 2)];
        sync(usb.path(), &tracks[..1], &[playlist(10, &[0])]).unwrap();
        let db = rbl_export::export_root(usb.path()).join("rekordbox/export.pdb");
        let before = std::fs::read(&db).unwrap();
        let calls = std::cell::Cell::new(0);
        let result = rbl_export::export_cancellable(
            usb.path(), &tracks, &[playlist(10, &[0, 1])], &[],
            &rbl_export::ExportOptions { sync: Some(&SyncSource { db_id: 123, tree: vec![], automatic: false, cloud_db_id: 0 }), ..Default::default() }, &mut |_| {}, &|| {
                calls.set(calls.get() + 1);
                calls.get() >= stop_at
            },
        );
        assert!(matches!(result, Err(rbl_export::ExportError::Cancelled)), "{result:?}");
        assert_eq!(std::fs::read(&db).unwrap(), before);
        let check = verify(usb.path()).unwrap();
        assert!(check.is_ok());
        assert_eq!(check.tracks, 1);
    }
}
fn track(root: &Path, id: u64) -> SourceTrack {
    let path = root.join(format!("{id}.mp3"));
    std::fs::write(&path, vec![id as u8; 128]).unwrap();
    SourceTrack {
        id,
        source_path: path,
        title: format!("Track {id}"),
        artist: "Artist".into(),
        album: "Album".into(),
        analysis: vec![(
            "DAT".into(),
            rbl_anlz::AnlzBuilder::new().path("/original.mp3").finish(),
        )],
        ..Default::default()
    }
}

#[test]
fn relocating_audio_can_replace_its_old_path_in_either_publication_order() {
    use rbl_export::device_library::{self, Format};
    fn tree_bytes(root: &Path) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
        fn walk(root: &Path, at: &Path, files: &mut std::collections::BTreeMap<std::path::PathBuf, Vec<u8>>) {
            for entry in std::fs::read_dir(at).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() { walk(root, &path, files); }
                else { files.insert(path.strip_prefix(root).unwrap().to_owned(), std::fs::read(path).unwrap()); }
            }
        }
        let mut files = std::collections::BTreeMap::new();
        walk(root, root, &mut files);
        files
    }
    for (old_artist, new_artist) in [("Z", "A"), ("A", "Z")] {
        let sources = tempfile::tempdir().unwrap();
        let usb = common::stick();
        let make = |id, artist: &str| {
            let folder = sources.path().join(format!("source-{id}"));
            std::fs::create_dir(&folder).unwrap();
            let mut t = track(&folder, id);
            let source = folder.join("same.mp3");
            std::fs::rename(&t.source_path, &source).unwrap();
            t.source_path = source;
            t.artist = artist.into();
            t
        };
        let mut original = make(1, old_artist);
        sync(usb.path(), &[original.clone()], &[playlist(10, &[0])]).unwrap();
        original.artist = new_artist.into();
        let replacement = make(2, old_artist);
        let mut tracks = [original, replacement];
        let published_before = tree_bytes(usb.path());
        let cancelled = std::cell::Cell::new(false);
        let source = SyncSource { db_id: 123, tree: vec![rbl_export::SyncNode { id: 10, parent: 0, attribute: 0 }], automatic: false, cloud_db_id: 0 };
        let stopped = rbl_export::export_cancellable(
            usb.path(), &tracks, &[playlist(10, &[0, 1])], &[],
            &rbl_export::ExportOptions { sync: Some(&source), ..Default::default() },
            &mut |event| { if event.stage == "copying" && event.title == "same.mp3" { cancelled.set(true); } },
            &|| cancelled.get(),
        );
        assert!(cancelled.get(), "cancel during the exceptional overlap copy");
        assert!(matches!(stopped, Err(rbl_export::ExportError::Cancelled)), "{stopped:?}");
        assert_eq!(tree_bytes(usb.path()), published_before, "cancelled staging preserves the complete old generation");
        let report = sync(usb.path(), &tracks, &[playlist(10, &[0, 1])]).unwrap();
        assert!(report.verified);
        assert_eq!(report.bytes_copied, 256, "the exceptional USB-side copy is accounted for");
        for format in [Format::OneLibrary, Format::DeviceLibrary] {
            let library = device_library::read(usb.path(), format).unwrap();
            assert_eq!(library.tracks.len(), 2);
            for (id, artist) in [(1, new_artist), (2, old_artist)] {
                let row = library.tracks.iter().find(|t| t.master_content_id == id).unwrap();
                assert_eq!(row.master_db_id, 123);
                assert_eq!(row.path, format!("/Contents/{artist}/Album/same.mp3"));
                assert_eq!(std::fs::read(usb.path().join(row.path.trim_start_matches('/'))).unwrap(), vec![id as u8; 128]);
            }
        }
        for t in &tracks { assert_eq!(std::fs::read(&t.source_path).unwrap(), vec![t.id as u8; 128]); }
        let before = tree_bytes(usb.path());
        let repeat = sync(usb.path(), &tracks, &[playlist(10, &[0, 1])]).unwrap();
        assert!(repeat.up_to_date);
        assert_eq!(repeat.bytes_copied, 0);
        assert_eq!(tree_bytes(usb.path()), before);
        tracks[0].artist = "M".into();
        let disjoint = sync(usb.path(), &tracks, &[playlist(10, &[0, 1])]).unwrap();
        assert!(disjoint.verified);
        assert_eq!((disjoint.bytes_copied, disjoint.reused), (0, 2), "ordinary relocations remain zero-copy");
        assert_eq!(std::fs::read(usb.path().join("Contents/M/Album/same.mp3")).unwrap(), vec![1; 128]);
    }
}
fn playlist(id: u64, indices: &[usize]) -> SourcePlaylist {
    SourcePlaylist {
        id,
        name: format!("Playlist {id}"),
        track_indices: indices.to_vec(),
        ..Default::default()
    }
}
fn sync(
    root: &Path,
    tracks: &[SourceTrack],
    playlists: &[SourcePlaylist],
) -> rbl_export::Result<rbl_export::ExportReport> {
    export_full(
        root,
        tracks,
        playlists,
        &[],
        None,
        Some(&SyncSource {
            db_id: 123,
            tree: playlists
                .iter()
                .map(|p| rbl_export::SyncNode {
                    id: p.id,
                    parent: p.parent_id,
                    attribute: u8::from(p.folder),
                })
                .collect(),
            automatic: false,
            cloud_db_id: 0,
        }),
        &mut |_| {},
    )
}
fn edit(root: &Path, sql: &str) {
    let conn = rusqlite::Connection::open(
        rbl_export::export_root(root).join("rekordbox/exportLibrary.db"),
    )
    .unwrap();
    conn.pragma_update(None, "cipher", "sqlcipher").unwrap();
    conn.pragma_update(None, "legacy", 4).unwrap();
    conn.pragma_update(None, "key", rbl_onelibrary::key::passphrase().unwrap())
        .unwrap();
    conn.execute_batch(sql).unwrap();
}
#[test]
fn missing_source_leaves_every_existing_database_and_audio_unchanged() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let t = track(src.path(), 1);
    sync(usb.path(), std::slice::from_ref(&t), &[playlist(10, &[0])]).unwrap();
    let pdb = std::fs::read(usb.path().join("PIONEER/rekordbox/export.pdb")).unwrap();
    std::fs::remove_file(&t.source_path).unwrap();
    let retained = sync(usb.path(), &[t], &[playlist(10, &[0])]).unwrap();
    assert_eq!(retained.kept_existing, 1);
    assert!(retained.verified);
    assert_eq!(
        pdb,
        std::fs::read(usb.path().join("PIONEER/rekordbox/export.pdb")).unwrap()
    );
    assert!(verify(usb.path()).unwrap().is_ok());
}
#[test]
fn collisions_and_unicode_names_keep_distinct_audio() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let mut a = track(src.path(), 1);
    let mut b = track(src.path(), 2);
    std::fs::create_dir(src.path().join("second")).unwrap();
    let p = src.path().join("second/1.mp3");
    std::fs::rename(&b.source_path, &p).unwrap();
    b.source_path = p;
    a.artist = format!("{}é", "a".repeat(119));
    b.artist = a.artist.clone();
    sync(usb.path(), &[a.clone(), b.clone()], &[playlist(1, &[0, 1])]).unwrap();
    let m = Manifest::load(usb.path()).unwrap();
    assert_ne!(m.tracks[0].audio, m.tracks[1].audio);
    let before: std::collections::BTreeMap<_, _> = m.tracks.iter().map(|row| (row.library_id, row.audio.clone())).collect();
    // #788: a Windows Path::join put a backslash before the collision suffix.
    // Windows can find that audio locally, but macOS would treat the backslash
    // in the databases/analysis as part of a filename. Inspect portable paths
    // explicitly rather than relying on this host's filesystem lookup alone.
    for tracks in [[a.clone(), b.clone()], [b, a]] {
        sync(usb.path(), &tracks, &[playlist(1, &[0, 1])]).unwrap();
        let manifest = Manifest::load(usb.path()).unwrap();
        let bytes = std::fs::read(usb.path().join("PIONEER/rekordbox/export.pdb")).unwrap();
        let pdb = rbl_pdb::Pdb::parse(&bytes).unwrap();
        let rows = pdb.track_rows(pdb.table(rbl_pdb::PageType::Tracks).unwrap());
        let one = rbl_onelibrary::ExportLibrary::open_read_only(&usb.path().join("PIONEER/rekordbox/exportLibrary.db")).unwrap();
        for row in &manifest.tracks {
            let expected = if row.library_id == 1 { "1.mp3".to_owned() } else { format!("1-{}.mp3", row.export_id) };
            assert_eq!(row.audio, format!("/Contents/{}/Album/{expected}", "a".repeat(48)));
            assert_eq!(before[&row.library_id], row.audio, "repeat sync must preserve collision names");
            assert!(!row.audio.contains('\\'), "USB paths must use forward slashes");
            assert_eq!(rows.iter().find(|p| p.id == row.export_id).unwrap().file_path, row.audio);
            let one_path: String = one.connection().query_row("SELECT path FROM content WHERE content_id = ?1", [row.export_id], |r| r.get(0)).unwrap();
            assert_eq!(one_path, row.audio);
            let anlz = rbl_anlz::Anlz::read(&usb.path().join(row.anlz_dir.trim_start_matches('/')).join("ANLZ0000.DAT")).unwrap();
            assert_eq!(anlz.path().as_deref(), Some(row.audio.as_str()));
            assert_eq!(std::fs::read(usb.path().join(row.audio.trim_start_matches('/'))).unwrap(), vec![row.library_id as u8; 128]);
        }
        assert!(verify(usb.path()).unwrap().is_ok());
    }
}
#[test]
fn identity_is_written_and_another_master_cannot_reuse_the_manifest() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let t = track(src.path(), 42);
    sync(usb.path(), std::slice::from_ref(&t), &[]).unwrap();
    let snap = rbl_export::snapshot::Snapshot::read(usb.path()).unwrap();
    assert_eq!(snap.identity.get(&1), Some(&(123, 42)));
    let result = export_full(
        usb.path(),
        &[t],
        &[],
        &[],
        None,
        Some(&SyncSource {
            db_id: 999,
            ..Default::default()
        }),
        &mut |_| {},
    );
    assert!(result.is_err());
    assert_eq!(
        rbl_export::snapshot::Snapshot::read(usb.path()).unwrap(),
        snap
    );
}
#[test]
fn device_metadata_conflict_does_not_replace_either_database() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let t = track(src.path(), 1);
    sync(usb.path(), std::slice::from_ref(&t), &[]).unwrap();
    edit(
        usb.path(),
        "UPDATE content SET title='Edited on device' WHERE content_id=1",
    );
    let before = rbl_export::snapshot::Snapshot::read(usb.path()).unwrap();
    assert!(sync(usb.path(), &[t], &[]).is_err());
    assert_eq!(
        before,
        rbl_export::snapshot::Snapshot::read(usb.path()).unwrap()
    );
}
#[test]
fn device_only_playlist_and_play_history_survive_deselection() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let t = track(src.path(), 1);
    sync(usb.path(), &[t], &[playlist(10, &[0])]).unwrap();
    edit(usb.path(),"INSERT INTO playlist VALUES(99,1,'On the deck',NULL,0,0); INSERT INTO playlist_content VALUES(99,1,1); INSERT INTO history VALUES(7,1,'Tonight',0,0); INSERT INTO history_content VALUES(7,1,1)");
    sync(usb.path(), &[], &[]).unwrap();
    let s = rbl_export::snapshot::Snapshot::read(usb.path()).unwrap();
    assert!(s
        .one
        .as_ref()
        .unwrap()
        .playlists
        .iter()
        .any(|p| p.name == "On the deck" && p.tracks == [1]));
    assert_eq!(s.history.len(), 1);
    assert_eq!(s.legacy_history.len(), 1);
    assert!(verify(usb.path()).unwrap().is_ok());
    sync(usb.path(), &[], &[]).unwrap();
    assert!(verify(usb.path()).unwrap().is_ok());
}
#[test]
fn one_library_recommendations_survive_reexport_for_retained_recordings() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let root = usb.path();
    let tracks = [track(src.path(), 1), track(src.path(), 2), track(src.path(), 3)];
    sync(root, &tracks, &[playlist(10, &[0, 1, 2])]).unwrap();
    edit(root, "INSERT INTO recommendedLike VALUES (1,2,4,12345), (2,1,NULL,12346), (2,3,5,12347), (1,2,4,12345)");
    let rows = || {
        let copy = rbl_export::snapshot::open_catalog_copy(&root.join("PIONEER/rekordbox/exportLibrary.db")).unwrap();
        let mut query = copy.database().connection().prepare(
            "SELECT content_id_1, content_id_2, rating, createdDate FROM recommendedLike ORDER BY content_id_1, content_id_2, rating, createdDate"
        ).unwrap();
        query.query_map([], |row| Ok((row.get::<_, u32>(0)?, row.get::<_, u32>(1)?, row.get::<_, Option<i64>>(2)?, row.get::<_, Option<i64>>(3)?)))
            .unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap()
    };
    let before = rows();
    assert_eq!(before.len(), 4);
    assert!(sync(root, &tracks, &[playlist(10, &[1, 0, 2])]).unwrap().verified);
    assert_eq!(rows(), before);

    assert!(sync(root, &tracks[..2], &[playlist(10, &[1, 0])]).unwrap().verified);
    assert_eq!(rows(), before[..3]);
    assert!(sync(root, &tracks[..2], &[playlist(10, &[1, 0])]).unwrap().up_to_date);
}

#[test]
fn last_selected_playlist_can_be_removed() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let t = track(src.path(), 1);
    sync(usb.path(), &[t], &[playlist(10, &[0])]).unwrap();
    sync(usb.path(), &[], &[]).unwrap();
    let check = verify(usb.path()).unwrap();
    assert!(check.is_ok());
    assert_eq!(check.tracks, 0);
    assert_eq!(check.playlists, 0);
}
#[test]
fn folders_and_playlist_ids_survive_reorder() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let t = track(src.path(), 1);
    let folder = SourcePlaylist {
        id: 90,
        name: "Sets".into(),
        folder: true,
        ..Default::default()
    };
    let mut a = playlist(10, &[0]);
    a.parent_id = 90;
    let b = playlist(20, &[0]);
    sync(
        usb.path(),
        std::slice::from_ref(&t),
        &[folder.clone(), a.clone(), b.clone()],
    )
    .unwrap();
    let before = Manifest::load(usb.path()).unwrap();
    sync(usb.path(), &[t], &[b, folder, a]).unwrap();
    let after = Manifest::load(usb.path()).unwrap();
    for p in before.playlists {
        assert_eq!(
            after
                .playlists
                .iter()
                .find(|n| n.library_id == p.library_id)
                .unwrap()
                .export_id,
            p.export_id
        );
    }
    assert!(verify(usb.path()).unwrap().is_ok());
    let record = rbl_export::sync_record::read(usb.path()).unwrap();
    assert_ne!(record.device_ids[&10], record.device_ids[&20]);
}
#[test]
fn verification_rejects_missing_audio_and_disagreement() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let t = track(src.path(), 1);
    sync(usb.path(), &[t], &[]).unwrap();
    let m = Manifest::load(usb.path()).unwrap();
    std::fs::remove_file(usb.path().join(m.tracks[0].audio.trim_start_matches('/'))).unwrap();
    assert!(!verify(usb.path()).unwrap().is_ok());
    edit(usb.path(), "UPDATE content SET title='different'");
    assert!(!verify(usb.path()).unwrap().is_ok());
}
#[test]
fn one_library_only_initialization_preserves_tracks() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let t = track(src.path(), 1);
    sync(usb.path(), &[t], &[playlist(10, &[0])]).unwrap();
    std::fs::remove_file(usb.path().join("PIONEER/rekordbox/export.pdb")).unwrap();
    rbl_export::create_library(
        usb.path(),
        None,
        &[],
        Some(&SyncSource {
            db_id: 123,
            ..Default::default()
        }),
    )
    .unwrap();
    let check = verify(usb.path()).unwrap();
    assert!(check.is_ok());
    assert_eq!(check.tracks, 1);
    assert_eq!(check.playlists, 1);
}
#[test]
fn hidden_library_stays_hidden_and_plus_only_record_is_read() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let t = track(src.path(), 1);
    std::fs::create_dir_all(usb.path().join(".PIONEER")).unwrap();
    std::fs::write(usb.path().join(".PIONEER/DEVSETTING.DAT"), b"existing").unwrap();
    sync(usb.path(), std::slice::from_ref(&t), &[playlist(10, &[0])]).unwrap();
    sync(usb.path(), &[t], &[playlist(10, &[0])]).unwrap();
    assert!(!usb.path().join("PIONEER").exists());
    assert!(verify(usb.path()).unwrap().is_ok());
    std::fs::remove_file(usb.path().join(".PIONEER/rekordbox/playlists3.sync")).unwrap();
    assert_eq!(
        rbl_export::sync_record::read(usb.path()).unwrap().ticked,
        vec![10]
    );
}
#[test]
fn same_size_audio_corruption_is_repaired() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let t = track(src.path(), 1);
    sync(usb.path(), std::slice::from_ref(&t), &[]).unwrap();
    let m = Manifest::load(usb.path()).unwrap();
    let path = usb.path().join(m.tracks[0].audio.trim_start_matches('/'));
    std::fs::write(&path, vec![9; 128]).unwrap();
    let report = sync(usb.path(), &[t], &[]).unwrap();
    assert_eq!(report.reused, 0);
    assert_eq!(std::fs::read(path).unwrap(), vec![1; 128]);
}
#[test]
fn unsupported_schema_is_left_untouched() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let t = track(src.path(), 1);
    sync(usb.path(), std::slice::from_ref(&t), &[]).unwrap();
    edit(usb.path(), "UPDATE property SET dbVersion='9999'");
    let path = usb.path().join("PIONEER/rekordbox/exportLibrary.db");
    let bytes = std::fs::read(&path).unwrap();
    assert!(sync(usb.path(), &[t], &[]).is_err());
    assert_eq!(bytes, std::fs::read(path).unwrap());
}

#[test]
fn legacy_only_conversion_preserves_history_and_master_identity() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let t = track(src.path(), 1);
    sync(usb.path(), std::slice::from_ref(&t), &[playlist(10, &[0])]).unwrap();
    edit(
        usb.path(),
        "INSERT INTO history VALUES(7,1,'Tonight',0,0); INSERT INTO history_content VALUES(7,1,1)",
    );
    sync(usb.path(), &[t], &[playlist(10, &[0])]).unwrap();
    std::fs::remove_file(usb.path().join("PIONEER/rekordbox/exportLibrary.db")).unwrap();
    rbl_export::create_library(
        usb.path(),
        None,
        &[],
        Some(&SyncSource {
            db_id: 123,
            ..Default::default()
        }),
    )
    .unwrap();
    let s = rbl_export::snapshot::Snapshot::read(usb.path()).unwrap();
    assert_eq!(s.identity.get(&1), Some(&(123, 1)));
    assert_eq!(s.history.len(), 1);
    assert_eq!(s.history[0].tracks, vec![1]);
    assert!(verify(usb.path()).unwrap().is_ok());
}
#[test]
fn same_size_artwork_change_and_removed_analysis_extension_are_published() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let mut t = track(src.path(), 1);
    let artwork = src.path().join("cover.jpg");
    std::fs::write(&artwork, b"first").unwrap();
    t.artwork = Some(artwork.clone());
    t.analysis.push((
        "EXT".into(),
        rbl_anlz::AnlzBuilder::new().path("/original.mp3").finish(),
    ));
    sync(usb.path(), std::slice::from_ref(&t), &[]).unwrap();
    let m = Manifest::load(usb.path()).unwrap();
    let image = usb.path().join(m.tracks[0].artwork.trim_start_matches('/'));
    let ext = usb
        .path()
        .join(m.tracks[0].anlz_dir.trim_start_matches('/'))
        .join("ANLZ0000.EXT");
    assert!(ext.exists());
    std::fs::write(artwork, b"other").unwrap();
    t.analysis.retain(|(e, _)| e != "EXT");
    sync(usb.path(), &[t], &[]).unwrap();
    assert_eq!(std::fs::read(image).unwrap(), b"other");
    assert!(!ext.exists());
}
#[test]
fn a_retained_playlist_keeps_its_cover_when_its_original_track_is_removed() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let root = usb.path();
    let mut first = track(src.path(), 1);
    let mut second = track(src.path(), 2);
    let original = src.path().join("first.jpg");
    let replacement = src.path().join("second.jpg");
    std::fs::write(&original, b"playlist cover").unwrap();
    std::fs::write(&replacement, b"new track cover").unwrap();
    first.artwork = Some(original);
    second.artwork = Some(replacement);
    sync(root, &[first], &[playlist(10, &[0])]).unwrap();
    edit(root, "UPDATE playlist SET image_id=(SELECT image_id FROM content WHERE content_id=1) WHERE playlist_id=1;
                UPDATE image SET path=ltrim(path, '/')");
    let cover_paths = || {
        let copy = rbl_export::snapshot::open_catalog_copy(&root.join("PIONEER/rekordbox/exportLibrary.db")).unwrap();
        copy.database().connection().query_row(
            "SELECT p_image.path, t_image.path FROM playlist p
             LEFT JOIN image p_image ON p.image_id=p_image.image_id
             JOIN content t JOIN image t_image ON t.image_id=t_image.image_id",
            [], |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, String>(1)?)),
        ).unwrap()
    };
    let (playlist_cover, _) = cover_paths();
    let playlist_cover = playlist_cover.unwrap();

    assert!(sync(root, std::slice::from_ref(&second), &[playlist(10, &[0])]).unwrap().verified);
    let (retained, track_cover) = cover_paths();
    assert_eq!(retained.as_deref(), Some(playlist_cover.as_str()));
    assert_ne!(track_cover, playlist_cover);
    assert_eq!(std::fs::read(root.join(playlist_cover.trim_start_matches('/'))).unwrap(), b"playlist cover");
    assert_eq!(std::fs::read(root.join(track_cover.trim_start_matches('/'))).unwrap(), b"new track cover");
    assert!(sync(root, std::slice::from_ref(&second), &[playlist(10, &[0])]).unwrap().up_to_date);

    // A cover lost from the stick does not stop the sync (#1437): the
    // playlist is kept with no artwork and the report names it.
    std::fs::remove_file(root.join(playlist_cover.trim_start_matches('/'))).unwrap();
    assert!(!verify(root).unwrap().is_ok());
    let report = sync(root, std::slice::from_ref(&second), &[playlist(10, &[0])]).unwrap();
    assert!(report.verified);
    let lost: Vec<_> = report.warnings.iter().filter(|w| w.reason == "playlist-artwork-missing").collect();
    assert_eq!(lost.len(), 1, "{:?}", report.warnings);
    assert_eq!(lost[0].title, "Playlist 10");
    assert_eq!(lost[0].detail.as_deref(), Some(playlist_cover.as_str()));
    let (blank, kept_track_cover) = cover_paths();
    assert_eq!(blank, None);
    assert_eq!(kept_track_cover, track_cover);
    assert_eq!(std::fs::read(root.join(track_cover.trim_start_matches('/'))).unwrap(), b"new track cover");
    let copy = rbl_export::snapshot::open_catalog_copy(&root.join("PIONEER/rekordbox/exportLibrary.db")).unwrap();
    let members: i64 = copy.database().connection().query_row(
        "SELECT COUNT(*) FROM playlist_content WHERE playlist_id=1", [], |row| row.get(0)).unwrap();
    assert_eq!(members, 1);
    assert!(verify(root).unwrap().is_ok());
    let again = sync(root, &[second], &[playlist(10, &[0])]).unwrap();
    assert!(again.up_to_date);
    assert!(again.warnings.iter().all(|w| !w.reason.ends_with("-artwork-missing")), "{:?}", again.warnings);
}

#[test]
fn an_album_cover_survives_removing_the_track_that_supplied_its_image() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let root = usb.path();
    let mut first = track(src.path(), 1);
    let mut second = track(src.path(), 2);
    let cover = src.path().join("album.jpg");
    let replacement = src.path().join("track.jpg");
    std::fs::write(&cover, b"album cover").unwrap();
    std::fs::write(&replacement, b"track cover").unwrap();
    first.artwork = Some(cover);
    sync(root, &[first, second.clone()], &[playlist(10, &[0, 1])]).unwrap();
    edit(root, "UPDATE album SET image_id=(SELECT image_id FROM content WHERE content_id=1) WHERE name='Album'");
    second.artwork = Some(replacement);

    assert!(sync(root, std::slice::from_ref(&second), &[playlist(10, &[0])]).unwrap().verified);
    let db = root.join("PIONEER/rekordbox/exportLibrary.db");
    let copy = rbl_export::snapshot::open_catalog_copy(&db).unwrap();
    let (album_cover, track_cover) = copy.database().connection().query_row(
        "SELECT a_image.path, t_image.path FROM content t JOIN album a USING (album_id)
         LEFT JOIN image a_image ON a.image_id=a_image.image_id JOIN image t_image ON t.image_id=t_image.image_id",
        [], |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, String>(1)?)),
    ).unwrap();
    let album_cover = root.join(album_cover.unwrap().trim_start_matches('/'));
    assert_eq!(std::fs::read(&album_cover).unwrap(), b"album cover");
    assert_eq!(std::fs::read(root.join(track_cover.trim_start_matches('/'))).unwrap(), b"track cover");
    assert!(sync(root, std::slice::from_ref(&second), &[playlist(10, &[0])]).unwrap().up_to_date);

    // A cover lost from the stick leaves the album blank and the sync goes
    // on (#1437), reporting the album once.
    std::fs::remove_file(album_cover).unwrap();
    assert!(!verify(root).unwrap().is_ok());
    let report = sync(root, std::slice::from_ref(&second), &[playlist(10, &[0])]).unwrap();
    assert!(report.verified);
    let lost: Vec<_> = report.warnings.iter().filter(|w| w.reason == "album-artwork-missing").collect();
    assert_eq!(lost.len(), 1, "{:?}", report.warnings);
    assert_eq!(lost[0].title, "Album");
    let copy = rbl_export::snapshot::open_catalog_copy(&db).unwrap();
    let (album_image, track_image): (Option<i64>, i64) = copy.database().connection().query_row(
        "SELECT NULLIF(a.image_id, 0), t.image_id FROM content t JOIN album a USING (album_id)",
        [], |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap();
    assert_eq!(album_image, None);
    assert!(track_image > 0);
    assert_eq!(std::fs::read(root.join(track_cover.trim_start_matches('/'))).unwrap(), b"track cover");
    assert!(verify(root).unwrap().is_ok());
    let again = sync(root, &[second], &[playlist(10, &[0])]).unwrap();
    assert!(again.up_to_date);
    assert!(again.warnings.iter().all(|w| !w.reason.ends_with("-artwork-missing")), "{:?}", again.warnings);
}

#[test]
fn same_named_albums_keep_their_separate_one_library_covers() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let root = usb.path();
    let mut tracks = [track(src.path(), 1), track(src.path(), 2)];
    let new_track = track(src.path(), 3);
    for (track, cover) in tracks.iter_mut().zip(["first", "second"]) {
        let path = src.path().join(format!("{cover}.jpg"));
        std::fs::write(&path, cover.as_bytes()).unwrap();
        track.artwork = Some(path);
    }
    sync(root, &tracks, &[playlist(10, &[0, 1])]).unwrap();
    edit(root, "UPDATE album SET image_id=(SELECT image_id FROM content WHERE content_id=1) WHERE name='Album';
                INSERT INTO album (album_id,name,image_id) SELECT 99,'Album',image_id FROM content WHERE content_id=2;
                UPDATE content SET album_id=99 WHERE content_id=2");

    let requested = [tracks[0].clone(), tracks[1].clone(), new_track];
    assert!(sync(root, &requested, &[playlist(10, &[0, 1, 2])]).unwrap().verified);
    let copy = rbl_export::snapshot::open_catalog_copy(&root.join("PIONEER/rekordbox/exportLibrary.db")).unwrap();
    let mut query = copy.database().connection().prepare(
        "SELECT content.album_id, image.path FROM content JOIN album USING (album_id)
         LEFT JOIN image ON album.image_id=image.image_id ORDER BY content_id",
    ).unwrap();
    let rows = query.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?)))
        .unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap();
    assert_eq!(rows.len(), 3);
    assert_ne!(rows[0].0, rows[1].0);
    for ((_, path), cover) in rows[..2].iter().zip([b"first".as_slice(), b"second".as_slice()]) {
        let file = root.join(path.as_ref().unwrap().trim_start_matches('/'));
        assert_eq!(std::fs::read(file).unwrap(), cover);
    }
    assert!(rows[2].1.is_none());
    assert!(sync(root, &requested, &[playlist(10, &[0, 1, 2])]).unwrap().up_to_date);
}

#[test]
fn late_external_edit_aborts_publication() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let t = track(src.path(), 1);
    sync(usb.path(), std::slice::from_ref(&t), &[]).unwrap();
    let pdb = std::fs::read(usb.path().join("PIONEER/rekordbox/export.pdb")).unwrap();
    let result = export_full(
        usb.path(),
        &[t],
        &[playlist(10, &[0])],
        &[],
        None,
        Some(&SyncSource {
            db_id: 123,
            ..Default::default()
        }),
        &mut |_| edit(usb.path(), "UPDATE content SET title='Changed during copy'"),
    );
    assert!(result.is_err());
    assert_eq!(
        pdb,
        std::fs::read(usb.path().join("PIONEER/rekordbox/export.pdb")).unwrap()
    );
}
#[test]
fn device_only_tags_and_cue_rows_are_preserved() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let t = track(src.path(), 1);
    sync(usb.path(), &[t], &[playlist(10, &[0])]).unwrap();
    edit(usb.path(),"INSERT INTO playlist VALUES(99,1,'On the deck',NULL,0,0); INSERT INTO playlist_content VALUES(99,1,1); INSERT INTO myTag VALUES(111,1,'Device tag',0,0); INSERT INTO myTag_content VALUES(111,1); INSERT INTO cue(cue_id,content_id,kind,inUsec,cueComment) VALUES(7,1,0,1000000,'device cue')");
    let before = rbl_export::snapshot::Snapshot::read(usb.path()).unwrap();
    sync(usb.path(), &[], &[]).unwrap();
    let after = rbl_export::snapshot::Snapshot::read(usb.path()).unwrap();
    assert_eq!(after.cues, before.cues);
    // The device's tag stays, renumbered from 0 as OneLibrary has it (#893).
    let kept = |tags: &[rbl_export::SourceMyTag]| tags.iter().map(|t| (t.id, t.name.clone(), t.parent)).collect::<Vec<_>>();
    assert_eq!(kept(&after.my_tags), kept(&before.my_tags));
    assert_eq!(after.my_tags.iter().map(|t| t.seq).collect::<Vec<_>>(), vec![0]);
    assert_eq!(after.tag_memberships, before.tag_memberships);
}
/// An export that adds to a stick (Export Playlist, Export Track) leaves
/// what earlier exports put there: playlists it does not name, even one the
/// library no longer has, and empty folders, each in its place and under
/// its device id, still recorded as the library's so a later SYNC can take
/// them off. Playlists made on a player stay too (#304).
#[test]
fn keep_unlisted_adds_to_the_stick_without_taking_anything_off() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let tracks = [track(src.path(), 1), track(src.path(), 2), track(src.path(), 3)];
    let folder = |id: u64, parent_id: u64| SourcePlaylist { id, name: format!("Folder {id}"), folder: true, parent_id, ..Default::default() };
    let mut a = playlist(10, &[0]);
    a.parent_id = 90;
    sync(usb.path(), &tracks[..2], &[folder(90, 0), folder(91, 90), a, playlist(20, &[1])]).unwrap();
    edit(usb.path(), "INSERT INTO playlist VALUES(99,1,'On the deck',NULL,0,0); INSERT INTO playlist_content VALUES(99,1,1)");
    let before = Manifest::load(usb.path()).unwrap();

    let add = SyncSource { db_id: 123, tree: vec![rbl_export::SyncNode { id: 30, parent: 0, attribute: 0 }], automatic: false, cloud_db_id: 0 };
    rbl_export::export_cancellable(
        usb.path(), &tracks[2..], &[playlist(30, &[0])], &[],
        &rbl_export::ExportOptions { sync: Some(&add), keep_unlisted: true, ..Default::default() },
        &mut |_| {}, &|| false,
    )
    .unwrap();

    let after = Manifest::load(usb.path()).unwrap();
    let listed: Vec<(u64, u32, bool)> = after.playlists.iter().filter(|p| !p.device_only).map(|p| (p.library_id, p.export_id, p.folder)).collect();
    let mut expected: Vec<(u64, u32, bool)> = before.playlists.iter().filter(|p| !p.device_only).map(|p| (p.library_id, p.export_id, p.folder)).collect();
    assert_eq!(listed[..expected.len()], expected[..], "what the stick held keeps its place, id and owner");
    expected.push((30, listed[expected.len()].1, false));
    assert_eq!(listed, expected, "the new playlist goes after them");
    let s = rbl_export::snapshot::Snapshot::read(usb.path()).unwrap();
    let names: Vec<&str> = s.one.as_ref().unwrap().playlists.iter().map(|p| p.name.as_str()).collect();
    for name in ["Folder 90", "Folder 91", "Playlist 10", "Playlist 20", "Playlist 30", "On the deck"] {
        assert!(names.contains(&name), "{name} is on the stick: {names:?}");
    }
    let one = s.one.as_ref().unwrap();
    let held = |name: &str| one.playlists.iter().find(|p| p.name == name).unwrap().tracks.len();
    assert_eq!((held("Playlist 10"), held("Playlist 20"), held("Playlist 30")), (1, 1, 1));
    assert!(verify(usb.path()).unwrap().is_ok());

    // Still the library's: a SYNC of only the new playlist takes them off,
    // and keeps the one made on the player.
    sync(usb.path(), &tracks[2..], &[playlist(30, &[0])]).unwrap();
    let s = rbl_export::snapshot::Snapshot::read(usb.path()).unwrap();
    let mut names: Vec<&str> = s.one.as_ref().unwrap().playlists.iter().map(|p| p.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["On the deck", "Playlist 30"]);
    assert!(verify(usb.path()).unwrap().is_ok());
}

/// Makes `usb` a stick another writer filled: rbxport's record of it is
/// gone, so nothing on it reads as this app's.
fn forget_our_record(usb: &Path) {
    std::fs::remove_file(usb.join("PIONEER/rbxport/manifest.json")).unwrap();
}

fn track_on_stick<'a>(s: &'a rbl_export::snapshot::Library, title: &str) -> Option<&'a rbl_export::snapshot::Track> {
    s.tracks.iter().find(|t| t.title == title)
}

/// A stick that holds a track without its audio file, in exportLibrary.db
/// alone, was refused by every sync with "OneLibrary: device-only track
/// '…' would be lost": the export left the track out because it could not
/// read the file, and the conflict check caught the loss (#317). rekordbox
/// leaves a device track it was not asked to export as it is, so the sync
/// carries it as the stick has it: same id, path, analysis and cues.
#[test]
fn a_device_track_without_its_audio_is_kept_as_the_stick_has_it() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let (kept, chosen) = (track(src.path(), 1), track(src.path(), 2));
    sync(usb.path(), &[kept], &[playlist(10, &[0])]).unwrap();
    let audio = Manifest::load(usb.path()).unwrap().tracks[0].audio.clone();
    forget_our_record(usb.path());
    // Another writer's OneLibrary-only stick, and a cue made on a player.
    std::fs::remove_file(usb.path().join("PIONEER/rekordbox/export.pdb")).unwrap();
    edit(usb.path(), "INSERT INTO cue(cue_id,content_id,kind,inUsec,cueComment) VALUES(7,1,0,1000000,'device cue')");
    std::fs::remove_file(usb.path().join(audio.trim_start_matches('/'))).unwrap();
    let before = rbl_export::snapshot::Snapshot::read(usb.path()).unwrap();
    let was = track_on_stick(before.one.as_ref().unwrap(), "Track 1").unwrap().clone();
    let analysis = std::fs::read(usb.path().join(was.analysis.trim_start_matches('/'))).unwrap();

    for attempt in ["first", "second"] {
        let report = sync(usb.path(), std::slice::from_ref(&chosen), &[playlist(20, &[0])])
            .unwrap_or_else(|e| panic!("{attempt} sync: {e}"));
        assert!(report.skipped.is_empty() && report.failed.is_empty(), "{attempt} sync: {report:?}");
        // Only Track 2 is written, and only the first time.
        assert_eq!(report.tracks_added, usize::from(attempt == "first"), "{attempt} sync: {report:?}");
        let after = rbl_export::snapshot::Snapshot::read(usb.path()).unwrap();
        for (format, library) in [("OneLibrary", &after.one), ("Device Library", &after.legacy)] {
            let now = track_on_stick(library.as_ref().unwrap(), "Track 1")
                .unwrap_or_else(|| panic!("{attempt} sync: Track 1 left the {format}"));
            assert_eq!((now.id, &now.path, &now.analysis), (was.id, &was.path, &was.analysis), "{attempt} sync, {format}");
            assert!(track_on_stick(library.as_ref().unwrap(), "Track 2").is_some(), "{attempt} sync, {format}");
        }
        assert_eq!(after.cues, before.cues, "{attempt} sync: the player's cue stays");
        assert_eq!(std::fs::read(usb.path().join(was.analysis.trim_start_matches('/'))).unwrap(), analysis);
        assert!(!usb.path().join(audio.trim_start_matches('/')).exists(), "nothing is made up for the missing file");
    }
}

/// A track another writer put on the stick, in no playlist, was kept by
/// the first sync from here and then dropped, file and all, by the next:
/// the first sync's record listed it as exported (#317).
#[test]
fn a_device_track_in_no_playlist_is_kept_by_every_later_sync() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let (kept, chosen) = (track(src.path(), 1), track(src.path(), 2));
    sync(usb.path(), &[kept], &[playlist(10, &[0])]).unwrap();
    let audio = Manifest::load(usb.path()).unwrap().tracks[0].audio.clone();
    forget_our_record(usb.path());
    for attempt in ["first", "second", "third"] {
        sync(usb.path(), std::slice::from_ref(&chosen), &[playlist(20, &[0])])
            .unwrap_or_else(|e| panic!("{attempt} sync: {e}"));
        let after = rbl_export::snapshot::Snapshot::read(usb.path()).unwrap();
        assert!(track_on_stick(after.one.as_ref().unwrap(), "Track 1").is_some(), "{attempt} sync dropped it");
        assert!(usb.path().join(audio.trim_start_matches('/')).is_file(), "{attempt} sync deleted its audio");
        assert!(Manifest::load(usb.path()).unwrap().tracks.iter().any(|t| t.preserved == Some(true) && t.audio == audio));
        assert!(verify(usb.path()).unwrap().is_ok());
    }
}

/// A stick an older build already synced once has a record that lists the
/// tracks it carried as exported, without `preserved`. The next sync must
/// still read them as the stick's: otherwise a carried track in no playlist
/// is taken off, audio and analysis with it, without a warning (#317).
#[test]
fn a_track_an_older_build_carried_is_kept_by_the_next_sync() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let (kept, chosen) = (track(src.path(), 1), track(src.path(), 2));
    sync(usb.path(), &[kept], &[playlist(10, &[0])]).unwrap();
    let audio = Manifest::load(usb.path()).unwrap().tracks[0].audio.clone();
    forget_our_record(usb.path());
    sync(usb.path(), std::slice::from_ref(&chosen), &[playlist(20, &[0])]).unwrap();
    let analysis = rbl_export::snapshot::Snapshot::read(usb.path()).unwrap().one.as_ref().and_then(|l| track_on_stick(l, "Track 1").map(|t| t.analysis.clone())).unwrap();
    for attempt in ["second", "third"] {
        // What an older build wrote: the carried track with no flag.
        let path = usb.path().join("PIONEER/rbxport/manifest.json");
        let mut record: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let mut carried = 0;
        for entry in record["tracks"].as_array_mut().unwrap() {
            carried += usize::from(entry.as_object_mut().unwrap().remove("preserved") == Some(serde_json::Value::Bool(true)));
        }
        assert_eq!(carried, 1, "{attempt} sync: the carried track was recorded as carried");
        std::fs::write(&path, serde_json::to_vec_pretty(&record).unwrap()).unwrap();
        assert!(Manifest::load(usb.path()).unwrap().tracks.iter().all(|t| t.preserved.is_none()));

        let report = sync(usb.path(), std::slice::from_ref(&chosen), &[playlist(20, &[0])])
            .unwrap_or_else(|e| panic!("{attempt} sync: {e}"));
        assert_eq!(report.removed, 0, "{attempt} sync: {report:?}");
        let after = rbl_export::snapshot::Snapshot::read(usb.path()).unwrap();
        for (format, library) in [("OneLibrary", &after.one), ("Device Library", &after.legacy)] {
            assert!(track_on_stick(library.as_ref().unwrap(), "Track 1").is_some(), "{attempt} sync: Track 1 left the {format}");
        }
        assert!(usb.path().join(audio.trim_start_matches('/')).is_file(), "{attempt} sync deleted its audio");
        assert!(usb.path().join(analysis.trim_start_matches('/')).is_file(), "{attempt} sync deleted its analysis");
        assert!(Manifest::load(usb.path()).unwrap().tracks.iter().any(|t| t.preserved == Some(true) && t.audio == audio));
        assert!(verify(usb.path()).unwrap().is_ok());
    }
}

/// A track this app exported, then deselected while a device playlist still
/// named it, is carried for that one sync because the playlist needs it. It
/// stays ours: once nothing on the stick names it, the next sync takes it
/// off, audio and all, like any track no longer selected. Recording it as
/// carried kept it on the stick forever (#317 review).
#[test]
fn a_track_we_exported_and_a_device_playlist_kept_is_removed_once_unnamed() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let tracks = [track(src.path(), 1), track(src.path(), 2)];
    sync(usb.path(), &tracks, &[playlist(10, &[0, 1])]).unwrap();
    let audio = Manifest::load(usb.path()).unwrap().tracks.iter().find(|t| t.library_id == 1).unwrap().audio.clone();
    edit(usb.path(), "INSERT INTO playlist VALUES(99,1,'On the deck',NULL,0,0); INSERT INTO playlist_content VALUES(99,1,1)");
    std::fs::remove_file(usb.path().join("PIONEER/rekordbox/export.pdb")).unwrap();
    let chosen = std::slice::from_ref(&tracks[1]);
    sync(usb.path(), chosen, &[playlist(20, &[0])]).unwrap();
    let after = rbl_export::snapshot::Snapshot::read(usb.path()).unwrap();
    assert!(track_on_stick(after.one.as_ref().unwrap(), "Track 1").is_some(), "the device playlist still names it");
    let manifest = Manifest::load(usb.path()).unwrap();
    assert!(manifest.tracks.iter().any(|t| t.audio == audio && t.preserved == Some(false)), "still recorded as ours");

    edit(usb.path(), "DELETE FROM playlist_content WHERE playlist_id=99; DELETE FROM playlist WHERE playlist_id=99");
    std::fs::remove_file(usb.path().join("PIONEER/rekordbox/export.pdb")).unwrap();
    let report = sync(usb.path(), chosen, &[playlist(20, &[0])]).unwrap();
    assert_eq!(report.removed, 1, "{report:?}");
    let after = rbl_export::snapshot::Snapshot::read(usb.path()).unwrap();
    for (format, library) in [("OneLibrary", &after.one), ("Device Library", &after.legacy)] {
        assert!(track_on_stick(library.as_ref().unwrap(), "Track 1").is_none(), "Track 1 stayed in the {format}");
        assert!(track_on_stick(library.as_ref().unwrap(), "Track 2").is_some(), "{format}");
    }
    assert!(!usb.path().join(audio.trim_start_matches('/')).exists(), "its audio stayed");
    assert!(verify(usb.path()).unwrap().is_ok());
}

/// Earlier RBXport exports used "1000". Rebuild a known layout using the
/// current writer version without losing compatibility with those exports.
#[test]
fn legacy_db_version_with_the_known_schema_is_accepted_and_rewritten() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let t = track(src.path(), 1);
    sync(usb.path(), std::slice::from_ref(&t), &[]).unwrap();
    edit(usb.path(), "UPDATE property SET dbVersion='1000'");
    sync(usb.path(), &[t], &[]).unwrap();
    let snapshot = rbl_export::snapshot::Snapshot::read(usb.path()).unwrap();
    assert_eq!(snapshot.one.as_ref().map(|l| l.tracks.len()), Some(1));
    let db = rbl_onelibrary::ExportLibrary::open_read_only(&usb.path().join("PIONEER/rekordbox/exportLibrary.db")).unwrap();
    let version: String = db.connection().query_row("SELECT dbVersion FROM property", [], |row| row.get(0)).unwrap();
    assert_eq!(version, "10000");
}

/// rekordbox 7.3.0 (build 0379) writes `appName` and `appVersion` into
/// `property` with dbVersion "1000" (#1316). A sync rebuilds the database, so
/// the columns, their values or NULLs and the version must come back.
#[test]
fn rekordbox_7_3_property_metadata_survives_sync() {
    for (name, version) in [(Some("rekordbox"), Some("7.3.0")), (None, None), (Some("rekordbox"), None)] {
        let src = tempfile::tempdir().unwrap();
        let usb = common::stick();
        let first = track(src.path(), 1);
        sync(usb.path(), std::slice::from_ref(&first), &[]).unwrap();
        let path = usb.path().join("PIONEER/rekordbox/exportLibrary.db");
        let fresh = rbl_onelibrary::ExportLibrary::open_read_only(&path).unwrap();
        assert_eq!(fresh.property_layout().unwrap(), rbl_onelibrary::PropertyLayout::Canonical);
        drop(fresh);
        edit(
            usb.path(),
            "ALTER TABLE property ADD COLUMN appName varchar; ALTER TABLE property ADD COLUMN appVersion varchar;
             UPDATE property SET dbVersion='1000'",
        );
        let set = |column: &str, value: Option<&str>| {
            let literal = value.map_or("NULL".to_owned(), |v| format!("'{v}'"));
            edit(usb.path(), &format!("UPDATE property SET {column}={literal}"));
        };
        set("appName", name);
        set("appVersion", version);

        // A real content change: a second track.
        let second = track(src.path(), 2);
        sync(usb.path(), &[first, second], &[]).unwrap();

        let db = rbl_onelibrary::ExportLibrary::open_read_only(&path).unwrap();
        assert_eq!(db.property_layout().unwrap(), rbl_onelibrary::PropertyLayout::Extended);
        assert!(db.schema_differences().unwrap().is_empty());
        let (db_version, app_name, app_version, contents): (String, Option<String>, Option<String>, i64) = db
            .connection()
            .query_row("SELECT dbVersion, appName, appVersion, numberOfContents FROM property", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .unwrap();
        assert_eq!(db_version, "1000");
        assert_eq!((app_name.as_deref(), app_version.as_deref()), (name, version));
        assert_eq!(contents, 2);
        assert_eq!(db.count("content").unwrap(), 2);
        assert!(verify(usb.path()).unwrap().is_ok());
    }
}

#[test]
fn a_partial_rekordbox_7_3_property_layout_is_rejected_unchanged() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let t = track(src.path(), 1);
    sync(usb.path(), std::slice::from_ref(&t), &[]).unwrap();
    edit(usb.path(), "UPDATE property SET dbVersion='1000'; ALTER TABLE property ADD COLUMN appName varchar");
    let path = usb.path().join("PIONEER/rekordbox/exportLibrary.db");
    let bytes = std::fs::read(&path).unwrap();
    let err = sync(usb.path(), &[t], &[]).unwrap_err().to_string();
    assert!(err.contains("table property") && err.contains("appName"), "{err}");
    assert_eq!(bytes, std::fs::read(path).unwrap());
}

#[test]
fn integer_typed_db_version_is_read_not_a_sql_error() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let t = track(src.path(), 1);
    sync(usb.path(), std::slice::from_ref(&t), &[]).unwrap();
    edit(usb.path(), "UPDATE property SET dbVersion=10000");
    sync(usb.path(), &[t], &[]).unwrap();
}

#[test]
fn newer_db_version_with_an_unknown_column_is_rejected_unchanged() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let t = track(src.path(), 1);
    sync(usb.path(), std::slice::from_ref(&t), &[]).unwrap();
    edit(
        usb.path(),
        "UPDATE property SET dbVersion='10000'; ALTER TABLE content ADD COLUMN futureField integer",
    );
    let path = usb.path().join("PIONEER/rekordbox/exportLibrary.db");
    let bytes = std::fs::read(&path).unwrap();
    let err = sync(usb.path(), &[t], &[]).unwrap_err().to_string();
    assert!(err.contains("\"10000\"") && err.contains("expected \"10000\""), "{err}");
    assert!(err.contains("futureField"), "{err}");
    assert_eq!(bytes, std::fs::read(path).unwrap());
}

#[test]
fn newer_db_version_with_an_unknown_table_is_rejected() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let t = track(src.path(), 1);
    sync(usb.path(), std::slice::from_ref(&t), &[]).unwrap();
    edit(usb.path(), "UPDATE property SET dbVersion='10000'; CREATE TABLE futureTable(a integer)");
    let err = sync(usb.path(), &[t], &[]).unwrap_err().to_string();
    assert!(err.contains("unexpected table futureTable"), "{err}");
}

#[test]
fn unknown_db_version_names_expected_and_found() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let t = track(src.path(), 1);
    sync(usb.path(), std::slice::from_ref(&t), &[]).unwrap();
    edit(usb.path(), "UPDATE property SET dbVersion='9999'");
    let err = sync(usb.path(), &[t], &[]).unwrap_err().to_string();
    assert!(err.contains("\"9999\"") && err.contains("expected \"10000\""), "{err}");
    assert!(err.contains("left unchanged") && err.contains("exportLibrary.db") && err.contains("read-only copy"), "{err}");
}

#[test]
fn matching_layout_at_the_current_version_is_read_and_a_layout_mismatch_names_the_difference() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let t = track(src.path(), 1);
    sync(usb.path(), std::slice::from_ref(&t), &[]).unwrap();
    let path = usb.path().join("PIONEER/rekordbox/exportLibrary.db");
    let snapshot = rbl_export::snapshot::Snapshot::read(usb.path()).unwrap();
    assert_eq!(snapshot.one.as_ref().map(|l| l.tracks.len()), Some(1));
    edit(usb.path(), "ALTER TABLE content ADD COLUMN futureField integer");
    let bytes = std::fs::read(&path).unwrap();
    let err = rbl_export::snapshot::Snapshot::read(usb.path()).unwrap_err().to_string();
    assert!(err.contains("layout differs") && err.contains("futureField") && err.contains("read-only copy"), "{err}");
    assert_eq!(bytes, std::fs::read(path).unwrap());
}

#[test]
fn legacy_version_with_an_unknown_layout_is_rejected_unchanged() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let t = track(src.path(), 1);
    sync(usb.path(), std::slice::from_ref(&t), &[]).unwrap();
    edit(usb.path(), "UPDATE property SET dbVersion='1000'; ALTER TABLE content ADD COLUMN futureField integer");
    let path = usb.path().join("PIONEER/rekordbox/exportLibrary.db");
    let bytes = std::fs::read(&path).unwrap();
    let err = sync(usb.path(), &[t], &[]).unwrap_err().to_string();
    assert!(err.contains("futureField"), "{err}");
    assert_eq!(bytes, std::fs::read(path).unwrap());
}

/// A History session: a plain playlist with no library id, told apart by
/// the history it came from and never by its name (#513).
fn session(history_id: u64, name: &str, indices: &[usize]) -> SourcePlaylist {
    SourcePlaylist { history_id, name: name.into(), track_indices: indices.to_vec(), ..Default::default() }
}

fn sync_sessions(root: &Path, tracks: &[SourceTrack], playlists: &[SourcePlaylist], keep_unlisted: bool) -> rbl_export::Result<rbl_export::ExportReport> {
    let sync = SyncSource {
        db_id: 123,
        tree: playlists.iter().filter(|p| p.id != 0).map(|p| rbl_export::SyncNode { id: p.id, parent: p.parent_id, attribute: u8::from(p.folder) }).collect(),
        automatic: false,
        cloud_db_id: 0,
    };
    rbl_export::export_cancellable(
        root, tracks, playlists, &[],
        &rbl_export::ExportOptions { sync: Some(&sync), keep_unlisted, ..Default::default() },
        &mut |_| {}, &|| false,
    )
}

/// The stick's playlist names and their entry counts, in the Device Library
/// and in OneLibrary.
type CatalogTracks = Vec<(String, usize)>;

fn both_catalogs(root: &Path) -> (CatalogTracks, CatalogTracks) {
    let s = rbl_export::snapshot::Snapshot::read(root).unwrap();
    let read = |library: &Option<rbl_export::snapshot::Library>| {
        let mut rows: Vec<(String, usize)> = library.as_ref().unwrap().playlists.iter().filter(|p| !p.folder).map(|p| (p.name.clone(), p.tracks.len())).collect();
        rows.sort();
        rows
    };
    (read(&s.legacy), read(&s.one))
}

#[test]
fn history_sessions_keep_their_own_row_whatever_their_name_shares() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let tracks = [track(src.path(), 1), track(src.path(), 2), track(src.path(), 3)];
    let mut library = playlist(10, &[2]);
    library.name = "SAME".into();
    let first = session(11, "SAME", &[0]);
    let second = session(12, "SAME", &[0, 1]);

    // Two sessions and a library playlist with one name: three playlists.
    sync_sessions(usb.path(), &tracks, &[library.clone(), first.clone(), second.clone()], false).unwrap();
    let manifest = Manifest::load(usb.path()).unwrap();
    let row = |history: u64| manifest.playlists.iter().find(|p| p.history_id == history && history != 0).unwrap().export_id;
    let (legacy, one) = both_catalogs(usb.path());
    let expected = [("SAME".to_owned(), 1), ("SAME".to_owned(), 1), ("SAME".to_owned(), 2)];
    assert_eq!((legacy.as_slice(), one.as_slice()), (&expected[..], &expected[..]));
    assert_ne!(row(11), row(12));
    assert!(manifest.playlists.iter().any(|p| p.library_id == 10 && p.history_id == 0));
    assert!(verify(usb.path()).unwrap().is_ok());

    // A rename and a new order change neither session's row, and a device-only
    // playlist of the same name is neither taken over nor taken off.
    edit(usb.path(), "INSERT INTO playlist VALUES(99,1,'SAME',NULL,0,0); INSERT INTO playlist_content VALUES(99,1,1)");
    let mut renamed = first.clone();
    renamed.name = "Renamed".into();
    sync_sessions(usb.path(), &tracks, &[second.clone(), renamed, library.clone()], false).unwrap();
    let after = Manifest::load(usb.path()).unwrap();
    let again = |history: u64| after.playlists.iter().find(|p| p.history_id == history).unwrap().export_id;
    assert_eq!((again(11), again(12)), (row(11), row(12)));
    assert_eq!(after.playlists.iter().filter(|p| p.device_only).count(), 1);
    let (legacy, one) = both_catalogs(usb.path());
    let expected = [("Renamed".to_owned(), 1), ("SAME".to_owned(), 1), ("SAME".to_owned(), 1), ("SAME".to_owned(), 2)];
    assert_eq!((legacy.as_slice(), one.as_slice()), (&expected[..], &expected[..]));
    assert!(verify(usb.path()).unwrap().is_ok());
}

#[test]
fn an_unnamed_or_same_named_session_is_not_taken_for_a_playlist_of_the_stick() {
    let src = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let tracks = [track(src.path(), 1), track(src.path(), 2)];
    sync_sessions(usb.path(), &tracks, &[session(21, "History 21", &[0])], false).unwrap();
    // A ordinary playlist with no library id, as one made on the player
    // would be carried, and named as a session is: it keeps its own row.
    edit(usb.path(), "INSERT INTO playlist VALUES(99,1,'Mine',NULL,0,0); INSERT INTO playlist_content VALUES(99,1,1)");
    sync_sessions(usb.path(), &tracks, &[session(21, "History 21", &[0]), session(22, "Mine", &[1])], true).unwrap();
    let manifest = Manifest::load(usb.path()).unwrap();
    assert_eq!(manifest.playlists.iter().filter(|p| p.history_id != 0).count(), 2);
    let (legacy, one) = both_catalogs(usb.path());
    let expected = [("History 21".to_owned(), 1), ("Mine".to_owned(), 1), ("Mine".to_owned(), 1)];
    assert_eq!((legacy.as_slice(), one.as_slice()), (&expected[..], &expected[..]));
    assert!(verify(usb.path()).unwrap().is_ok());
}
