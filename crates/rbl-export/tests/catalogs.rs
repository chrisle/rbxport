#![allow(clippy::unwrap_used, clippy::panic)]

use rbl_export::{
    catalogs::{
        backup_quiescent, inspect, restore_quiescent, restore_quiescent_checked,
        restore_target_revision, CatalogBackup, CatalogDifference, CatalogState,
    },
    device_library::{self, Edit, Format},
    SourcePlaylist, SourceTrack,
};
use std::{collections::BTreeSet, fs, path::Path};

fn mark_73(path: &Path) {
    let writer = rbl_onelibrary::playlists::open_read_write(path).unwrap();
    writer
        .execute_batch(
            "ALTER TABLE property ADD COLUMN appName varchar;
         ALTER TABLE property ADD COLUMN appVersion varchar;
         UPDATE property SET appName='rekordbox', appVersion='70300', dbVersion='1000';",
        )
        .unwrap();
}

fn export(root: &Path, sources: &Path) {
    let tracks: Vec<_> = (1..=3)
        .map(|id| {
            let source_path = sources.join(format!("{id}.mp3"));
            fs::write(&source_path, [0; 128]).unwrap();
            SourceTrack {
                id,
                source_path,
                title: format!("Track {id}"),
                ..SourceTrack::default()
            }
        })
        .collect();
    let playlists = [SourcePlaylist {
        id: 1,
        name: "Set".into(),
        track_indices: vec![0, 1, 2, 1],
        ..SourcePlaylist::default()
    }];
    rbl_export::export(root, &tracks, &playlists).unwrap();
}

#[test]
fn eject_backup_detection_distinguishes_blank_media_from_an_incomplete_catalog() {
    use rbl_export::catalogs::device_backup::has_library_files;

    let device = tempfile::tempdir().unwrap();
    assert!(!has_library_files(device.path()).unwrap());
    let hidden = device.path().join(".PIONEER");
    fs::create_dir_all(hidden.join("rekordbox")).unwrap();
    fs::write(hidden.join("DEVSETTING.DAT"), b"fixture settings").unwrap();
    assert!(!has_library_files(device.path()).unwrap());
    fs::write(hidden.join("rekordbox/exportSyncCore.db"), b"unreadable catalog").unwrap();
    assert!(has_library_files(device.path()).unwrap());
}

#[test]
fn local_device_backup_restores_metadata_and_requires_exact_audio() {
    use rbl_core::durable::VolumeIdentity;
    use rbl_export::catalogs::device_backup::{audio_from_folder, capture, latest, restore};
    use std::collections::BTreeMap;

    let usb = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let host = tempfile::tempdir().unwrap();
    let replacement = tempfile::tempdir().unwrap();
    export(usb.path(), sources.path());
    let asset = "PIONEER/Artwork/rbxport-fixture.jpg";
    fs::create_dir_all(usb.path().join("PIONEER/Artwork")).unwrap();
    fs::write(usb.path().join(asset), b"fixture artwork").unwrap();
    let source_volume = VolumeIdentity::capture(usb.path()).unwrap();
    let capture_latest = || {
        capture(
            usb.path(),
            host.path(),
            &source_volume,
            "fixture",
            "USB A",
            "exfat",
        )
    };
    capture_latest().unwrap();
    let (first, _) = latest(host.path()).unwrap().unwrap();
    capture_latest().unwrap();
    let (archive, receipt) = latest(host.path()).unwrap().unwrap();
    assert!(!first.exists());
    assert_eq!(receipt.device_name, "USB A");
    let manifest = rbl_export::Manifest::load(usb.path()).unwrap();
    let relative = manifest.tracks[0].audio.trim_start_matches('/');
    assert!(!archive.join(relative).exists());
    fs::remove_file(usb.path().join(relative)).unwrap();
    assert!(capture_latest().is_err());
    assert_eq!(latest(host.path()).unwrap().unwrap().0, archive);

    let target = replacement.path();
    fs::create_dir(target.join(".PIONEER")).unwrap();
    fs::write(
        target.join(".PIONEER/DEVSETTING.DAT"),
        b"old player settings",
    )
    .unwrap();
    let target_volume = VolumeIdentity::capture(target).unwrap();
    let revision = restore_target_revision(target).unwrap();
    let originals = BTreeMap::new();
    assert!(restore(
        &archive,
        target,
        "fat32",
        &target_volume,
        &revision,
        &originals
    )
    .is_err());
    let original = Path::new(&manifest.tracks[0].source);
    let bytes = fs::read(original).unwrap();
    fs::write(original, b"different audio").unwrap();
    assert!(restore(
        &archive,
        target,
        "exfat",
        &target_volume,
        &revision,
        &originals
    )
    .is_err());
    assert!(!target.join("PIONEER").exists());
    assert!(!rbl_export::recovery_pending(target));

    let mirrored = tempfile::tempdir().unwrap();
    let moved = mirrored.path().join(relative);
    fs::create_dir_all(moved.parent().unwrap()).unwrap();
    fs::write(&moved, &bytes).unwrap();
    let overrides = audio_from_folder(&archive, mirrored.path()).unwrap();
    assert_eq!(overrides.keys().collect::<Vec<_>>(), [relative]);
    restore(
        &archive,
        target,
        "exfat",
        &target_volume,
        &revision,
        &overrides,
    )
    .unwrap();
    assert_eq!(fs::read(target.join(relative)).unwrap(), bytes);
    assert_eq!(fs::read(target.join(asset)).unwrap(), b"fixture artwork");
    assert!(!target.join(".PIONEER/DEVSETTING.DAT").exists());
    assert!(rbl_export::verify(target).unwrap().is_ok());
}

#[test]
fn the_late_catalog_revision_check_preserves_an_external_playlist_edit() {
    use rbl_core::durable::{Publication, VolumeIdentity};

    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let root = root.path();
    export(root, sources.path());
    let volume = VolumeIdentity::capture(root).unwrap();
    let revision = device_library::catalog_revision(root).unwrap();
    let publication = Publication::new_checked(root, ".rbxport-publication", &volume).unwrap();
    let relative = std::path::PathBuf::from("PIONEER/rekordbox/export.pdb");
    let classic = root.join(&relative);
    let original = blake3::hash(&fs::read(&classic).unwrap());
    let replacement = publication.stage().join(&relative);
    fs::create_dir_all(replacement.parent().unwrap()).unwrap();
    fs::write(replacement, b"staged replacement").unwrap();
    let one = root.join("PIONEER/rekordbox/exportLibrary.db");
    let outcome = publication.commit_with_absent_checked(&[relative], &BTreeSet::new(), || -> rbl_export::Result<()> {
        let writer = rbl_onelibrary::playlists::open_read_write(&one).unwrap();
        writer.execute("UPDATE playlist SET name='External rename'", []).unwrap();
        drop(writer);
        rbl_export::check_catalog_revision(root, Some(&revision))
    });
    assert!(matches!(outcome, Err(rbl_export::ExportError::Conflict(_))));
    assert_eq!(blake3::hash(&fs::read(classic).unwrap()), original);
    assert!(!rbl_export::recovery_pending(root));
    drop(publication);
    let copy = rbl_export::snapshot::open_catalog_copy(&one).unwrap();
    let name: String = copy.database().connection().query_row("SELECT name FROM playlist", [], |row| row.get(0)).unwrap();
    assert_eq!(name, "External rename");
}

#[test]
fn catalog_and_device_library_restore_refuse_an_active_rollback_journal() {
    use rbl_core::durable::VolumeIdentity;
    use rbl_export::catalogs::device_backup::{capture, latest, restore};

    let device = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let backups = tempfile::tempdir().unwrap();
    let root = device.path();
    export(root, sources.path());
    let volume = VolumeIdentity::capture(root).unwrap();
    let catalog = backup_quiescent(root, backups.path(), "fixture", &volume).unwrap();
    capture(root, backups.path(), &volume, "fixture", "USB Fixture", "exfat").unwrap();
    let (archive, _) = latest(backups.path()).unwrap().unwrap();
    let dir = root.join("PIONEER/rekordbox");
    let one = dir.join("exportLibrary.db");
    let journal = dir.join("exportLibrary.db-journal");
    let classic = dir.join("export.pdb");
    let before = [&classic, &one].map(|path| blake3::hash(&fs::read(path).unwrap()));
    let writer = rbl_onelibrary::playlists::open_read_write(&one).unwrap();
    writer.execute_batch("PRAGMA cache_spill=OFF; BEGIN IMMEDIATE; UPDATE playlist SET name='External edit';").unwrap();
    let journal_before = blake3::hash(&fs::read(&journal).unwrap());
    let revision = restore_target_revision(root).unwrap();
    let replacements = std::collections::BTreeMap::new();
    let error = restore_quiescent_checked(&catalog, root, backups.path(), "fixture", &volume, Some(&revision)).unwrap_err();
    assert!(error.to_string().contains("rollback journal"), "{error}");
    let error = restore(&archive, root, "exfat", &volume, &revision, &replacements).unwrap_err();
    assert!(error.to_string().contains("rollback journal"), "{error}");
    assert_eq!([&classic, &one].map(|path| blake3::hash(&fs::read(path).unwrap())), before);
    assert_eq!(blake3::hash(&fs::read(&journal).unwrap()), journal_before);
    assert!(!rbl_export::recovery_pending(root));
    writer.execute_batch("ROLLBACK").unwrap();
    drop(writer);
    let revision = restore_target_revision(root).unwrap();
    restore(&archive, root, "exfat", &volume, &revision, &replacements).unwrap();
}

#[test]
fn initialization_refuses_a_device_with_only_sync_core() {
    let source = tempfile::tempdir().unwrap();
    let media = tempfile::tempdir().unwrap();
    let target = tempfile::tempdir().unwrap();
    export(source.path(), media.path());
    let dir = target.path().join(".PIONEER/rekordbox");
    fs::create_dir_all(&dir).unwrap();
    let core = dir.join("exportSyncCore.db");
    fs::copy(source.path().join("PIONEER/rekordbox/exportLibrary.db"), &core).unwrap();
    mark_73(&core);
    let original = blake3::hash(&fs::read(&core).unwrap());
    let error = rbl_export::create_library(target.path(), None, &[], None).unwrap_err();
    assert!(matches!(error, rbl_export::ExportError::Conflict(_)));
    assert!(!dir.join("export.pdb").exists());
    assert!(!dir.join("exportLibrary.db").exists());
    assert_eq!(blake3::hash(&fs::read(core).unwrap()), original);
    assert!(!rbl_export::recovery_pending(target.path()));
}

#[test]
fn interrupted_device_library_restore_checks_retained_images_before_reclaiming_them() {
    use rbl_core::durable::{Publication, VolumeIdentity};
    use std::{collections::BTreeMap, path::PathBuf};

    let root = tempfile::tempdir().unwrap();
    let volume = VolumeIdentity::capture(root.path()).unwrap();
    let path = PathBuf::from("fixture.mp3");
    let journal = ".rbxport-publication";
    for (restored, expected) in [
        (b"matching".as_slice(), true),
        (b"unexpected".as_slice(), false),
    ] {
        fs::write(root.path().join(&path), b"previous").unwrap();
        let publication = Publication::new_checked(root.path(), journal, &volume).unwrap();
        fs::write(publication.stage().join(&path), restored).unwrap();
        let expected_image = BTreeMap::from([(
            "fixture.mp3",
            Some(blake3::hash(b"matching").to_hex().to_string()),
        )]);
        fs::write(
            publication.stage().join(".device-library-restore.json"),
            serde_json::to_vec(&expected_image).unwrap(),
        )
        .unwrap();
        publication
            .commit_retained(std::slice::from_ref(&path))
            .unwrap();
        drop(publication);
        assert!(rbl_export::recovery_pending(root.path()));
        assert_eq!(
            rbl_export::recover_bound(root.path(), &volume).is_ok(),
            expected
        );
        assert!(!rbl_export::recovery_pending(root.path()));
        let bytes = fs::read(root.path().join(&path)).unwrap();
        assert_eq!(bytes, if expected { restored } else { b"previous" });
    }
}

#[test]
fn inspection_leaves_a_checkpointed_wal_catalog_without_sidecars() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    export(root.path(), sources.path());
    let catalog = root.path().join("PIONEER/rekordbox/exportLibrary.db");
    let writer = rbl_onelibrary::playlists::open_read_write(&catalog).unwrap();
    let mode: String = writer
        .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    drop(writer);
    let sidecars = [catalog.with_extension("db-wal"), catalog.with_extension("db-shm")];
    assert!(sidecars.iter().all(|path| !path.exists()));

    let before = fs::read(&catalog).unwrap();
    let report = inspect(root.path());
    assert_eq!(report.state, CatalogState::BeforeSyncCore, "{report:?}");
    assert_eq!(report.one_library.unwrap().tracks, Some(3));
    assert_eq!(fs::read(&catalog).unwrap(), before);
    assert!(sidecars.iter().all(|path| !path.exists()));

    let verified = rbl_export::verify(root.path()).unwrap();
    assert!(verified.is_ok(), "{verified:?}");
    assert_eq!(fs::read(catalog).unwrap(), before);
    assert!(sidecars.iter().all(|path| !path.exists()));
}

#[test]
fn a_structurally_valid_main_only_sync_core_can_be_logically_stale() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    assert_eq!(inspect(root.path()).state, CatalogState::Empty);
    export(root.path(), sources.path());
    let dir = root.path().join("PIONEER/rekordbox");
    let before = rbl_export::verify(root.path()).unwrap();
    assert!(before.is_ok());
    assert_eq!(before.catalogs.unwrap().state, CatalogState::BeforeSyncCore);

    let core = dir.join("exportSyncCore.db");
    let wal = dir.join("exportSyncCore.db-wal");
    fs::copy(dir.join("exportLibrary.db"), &core).unwrap();
    mark_73(&core);
    let writer = rbl_onelibrary::playlists::open_read_write(&core).unwrap();
    writer
        .execute_batch(
            "UPDATE property SET numberOfContents=1;
         CREATE TEMP TABLE full_content AS SELECT * FROM content;
         CREATE TEMP TABLE full_playlist AS SELECT * FROM playlist_content;
         DELETE FROM playlist_content WHERE sequenceNo > 1;
         DELETE FROM content WHERE content_id NOT IN (SELECT content_id FROM playlist_content);",
        )
        .unwrap();
    let integrity: String = writer
        .query_row("PRAGMA quick_check", [], |row| row.get(0))
        .unwrap();
    assert_eq!(integrity, "ok");
    let main_only = inspect(root.path());
    assert_eq!(main_only.state, CatalogState::PendingDifferences);
    assert!(main_only
        .differences
        .contains(&CatalogDifference::SyncCoreTracks));
    assert!(main_only
        .differences
        .contains(&CatalogDifference::SyncCorePlaylists));
    let track_changes = main_only.track_changes.unwrap();
    assert_eq!(track_changes.matching.additions, 2);
    assert_eq!(track_changes.ambiguous, 0);
    let parsed = main_only.sync_core.unwrap();
    assert!(parsed.recognized_73);
    assert_eq!(parsed.tracks, Some(1));

    let mode: String = writer
        .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    writer
        .execute_batch(
            "PRAGMA wal_autocheckpoint=0;
         BEGIN;
         DELETE FROM playlist_content;
         DELETE FROM content;
         INSERT INTO content SELECT * FROM full_content;
         INSERT INTO playlist_content SELECT * FROM full_playlist;
         UPDATE property SET numberOfContents=3;
         COMMIT;",
        )
        .unwrap();
    let main_bytes = fs::read(&core).unwrap();
    let wal_bytes = fs::read(&wal).unwrap();
    assert_ne!(wal_bytes.len(), 0);
    // Make a quiescent copy of the committed generation. Reopen it without its
    // transient WAL index, just as a restored snapshot would be reopened.
    drop(writer);
    fs::write(&core, &main_bytes).unwrap();
    fs::write(&wal, &wal_bytes).unwrap();
    let shm = core.with_extension("db-shm");
    if shm.exists() {
        fs::remove_file(&shm).unwrap();
    }
    let complete = inspect(root.path());
    assert_eq!(complete.state, CatalogState::InSync, "{complete:?}");
    assert_eq!(complete.sync_core.unwrap().tracks, Some(3));
    assert_eq!(fs::read(&core).unwrap(), main_bytes);
    assert_eq!(fs::read(&wal).unwrap(), wal_bytes);
    assert!(!shm.exists(), "inspection rebuilds the WAL index on a private copy");

    let backups = tempfile::tempdir().unwrap();
    let volume = rbl_core::durable::VolumeIdentity::capture(root.path()).unwrap();
    assert!(backup_quiescent(root.path(), &dir, "fixture-volume", &volume).is_err());
    let copy = backup_quiescent(root.path(), backups.path(), "fixture-volume", &volume).unwrap();
    let receipt: CatalogBackup =
        serde_json::from_slice(&fs::read(copy.join("catalog-backup.json")).unwrap()).unwrap();
    assert_eq!(receipt.volume_id, "fixture-volume");
    assert!(receipt.files["PIONEER/rekordbox/exportSyncCore.db-wal"].is_some());
    assert!(receipt.files["PIONEER/rekordbox/playlists3.sync"].is_none());
    assert!(!copy
        .join("PIONEER/rekordbox/exportSyncCore.db-shm")
        .exists());
    assert_eq!(inspect(&copy).sync_core.unwrap().tracks, Some(3));
    let portable = tempfile::tempdir().unwrap();
    rbl_export::catalogs::device_backup::capture(
        root.path(),
        portable.path(),
        &volume,
        "fixture-volume",
        "USB A",
        "exfat",
    )
    .unwrap();
    let (archive, _) = rbl_export::catalogs::device_backup::latest(portable.path())
        .unwrap()
        .unwrap();
    let replacement = tempfile::tempdir().unwrap();
    let destination = replacement.path();
    let target = rbl_core::durable::VolumeIdentity::capture(destination).unwrap();
    rbl_export::catalogs::device_backup::restore(
        &archive,
        destination,
        "exfat",
        &target,
        &restore_target_revision(destination).unwrap(),
        &std::collections::BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(inspect(destination).sync_core.unwrap().tracks, Some(3));
    assert_eq!(
        fs::read(destination.join("PIONEER/rekordbox/exportSyncCore.db-wal")).unwrap(),
        wal_bytes
    );
    let wrong_volume = rbl_core::durable::VolumeIdentity::capture(sources.path()).unwrap();
    assert!(
        backup_quiescent(root.path(), backups.path(), "fixture-volume", &wrong_volume).is_err()
    );
    let player_catalog =
        rbl_onelibrary::playlists::open_read_write(&dir.join("exportLibrary.db")).unwrap();
    player_catalog
        .execute("UPDATE property SET deviceName='Different player name'", [])
        .unwrap();
    assert_eq!(
        inspect(root.path()).differences,
        [CatalogDifference::SyncCoreSettings]
    );
    player_catalog
        .execute_batch(
            "UPDATE content SET rating=4 WHERE content_id=1;
         INSERT INTO history VALUES(7,1,'Tonight',0,0);
         INSERT INTO history_content VALUES(7,1,1);
         INSERT INTO history_content VALUES(7,1,2);",
        )
        .unwrap();
    let histories = inspect(root.path());
    assert!(histories
        .differences
        .contains(&CatalogDifference::PlayerTracks));
    assert!(histories
        .differences
        .contains(&CatalogDifference::PlayerHistory));
    assert!(histories
        .differences
        .contains(&CatalogDifference::SyncCoreHistory));
}

#[test]
fn a_player_history_difference_is_visible_without_sync_core() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    export(root.path(), sources.path());
    let one = root.path().join("PIONEER/rekordbox/exportLibrary.db");
    let writer = rbl_onelibrary::playlists::open_read_write(&one).unwrap();
    writer
        .execute_batch(
            "INSERT INTO history VALUES(7,0,'Tonight',0,0);
         INSERT INTO history_content VALUES(7,1,1);",
        )
        .unwrap();

    let report = inspect(root.path());
    assert_eq!(report.state, CatalogState::BeforeSyncCore);
    assert_eq!(report.differences, [CatalogDifference::PlayerHistory]);
}

fn conflicting_playlists(root: &Path, sources: &Path) {
    export(root, sources);
    device_library::apply(
        root,
        Format::OneLibrary,
        &Edit::Reorder {
            playlist: 1,
            tracks: vec![2, 1, 3, 2],
        },
    )
    .unwrap();
    device_library::apply(
        root,
        Format::DeviceLibrary,
        &Edit::Create {
            parent: 0,
            name: "Set (2)".into(),
            folder: false,
        },
    )
    .unwrap();
}

#[test]
fn resumed_export_refuses_edits_after_playlist_migration() {
    use rbl_export::{export_with_options, ExportOptions};
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let backups = tempfile::tempdir().unwrap();
    conflicting_playlists(root.path(), sources.path());
    let volume = rbl_core::durable::VolumeIdentity::capture(root.path()).unwrap();
    let preview = device_library::review_playlist_migration(root.path(), &volume).unwrap();
    let applied = device_library::apply_playlist_migration(
        root.path(), backups.path(), "fixture", &volume, &preview.revision, &BTreeSet::new(),
    ).unwrap();
    let tracks = [SourceTrack {
        id: 1, source_path: sources.path().join("1.mp3"), title: "Track 1".into(), ..SourceTrack::default()
    }];
    let lists = [SourcePlaylist { id: 10, name: "Resumed set".into(), track_indices: vec![0], ..SourcePlaylist::default() }];
    let options = ExportOptions {
        keep_unlisted: true,
        expected_volume: Some(&volume),
        migration_catalog_revision: Some(&applied.revision),
        ..ExportOptions::default()
    };
    let dir = root.path().join("PIONEER/rekordbox");
    let one = dir.join("exportLibrary.db");
    let classic = dir.join("export.pdb");
    let published_one = fs::read(&one).unwrap();
    let published_classic = fs::read(&classic).unwrap();
    let mut external_edit = None;
    let error = export_with_options(root.path(), &tracks, &lists, &[], &options, &mut |progress| {
        if progress.stage == "publishing" && progress.unit != "files" {
            let writer = rbl_onelibrary::playlists::open_read_write(&one).unwrap();
            writer.execute_batch("UPDATE property SET deviceName='Changed after review'").unwrap();
            drop(writer);
            external_edit = Some(fs::read(&one).unwrap());
        }
    }).unwrap_err();
    assert!(error.to_string().contains("The device catalogs changed"), "{error}");
    let external_edit = external_edit.unwrap();
    assert_eq!(fs::read(&one).unwrap(), external_edit);
    assert_eq!(fs::read(&classic).unwrap(), published_classic);
    assert!(!rbl_export::recovery_pending(root.path()));

    let error = export_with_options(root.path(), &tracks, &lists, &[], &options, &mut |_| {
        panic!("a stale migration should stop before export starts");
    }).unwrap_err();
    assert!(error.to_string().contains("The device catalogs changed"), "{error}");
    fs::write(one, published_one).unwrap();
    let report = export_with_options(root.path(), &tracks, &lists, &[], &options, &mut |_| {}).unwrap();
    assert!(report.verified);
}

#[test]
fn confirmed_migration_keeps_both_versions_and_can_restore_the_reviewed_generation() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let backups = tempfile::tempdir().unwrap();
    conflicting_playlists(root.path(), sources.path());
    let one_file = root.path().join("PIONEER/rekordbox/exportLibrary.db");
    let conn = rbl_onelibrary::playlists::open_read_write(&one_file).unwrap();
    conn.execute_batch(
        "INSERT INTO image (image_id,path) VALUES (99,'/PIONEER/ARTWORK/fixture.jpg');
         UPDATE playlist SET image_id=99, attribute=2 WHERE playlist_id=1;",
    )
    .unwrap();
    drop(conn);
    let volume = rbl_core::durable::VolumeIdentity::capture(root.path()).unwrap();
    let read = |format| device_library::read(root.path(), format).unwrap().nodes;
    let old_pair = (read(Format::DeviceLibrary), read(Format::OneLibrary));
    let preview = device_library::review_playlist_migration(root.path(), &volume).unwrap();
    assert_eq!(preview.conflicts[0].versions[1].keep_all_name, "Set (3)");
    assert_eq!(
        old_pair,
        (read(Format::DeviceLibrary), read(Format::OneLibrary))
    );
    assert!(fs::read_dir(backups.path()).unwrap().next().is_none());

    let applied = device_library::apply_playlist_migration(
        root.path(),
        backups.path(),
        "fixture",
        &volume,
        &preview.revision,
        &BTreeSet::new(),
    )
    .unwrap();
    assert_eq!(applied.revision, device_library::catalog_revision(root.path()).unwrap());
    assert_ne!(applied.revision, preview.revision);
    let backup = applied.backup.unwrap();
    let published = read(Format::DeviceLibrary);
    assert_eq!(published, read(Format::OneLibrary));
    let contents = |name| {
        published
            .iter()
            .find(|node| node.name == name)
            .unwrap()
            .tracks
            .clone()
    };
    assert_eq!(contents("Set"), [1, 2, 3, 2]);
    assert_eq!(contents("Set (3)"), [2, 1, 3, 2]);
    assert_eq!(contents("Set (2)"), [] as [u32; 0]);
    let conn = rbl_onelibrary::ExportLibrary::open_read_only(&one_file).unwrap();
    let metadata: (i64, i64) = conn
        .connection()
        .query_row(
            "SELECT image_id, attribute FROM playlist WHERE name='Set (3)'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(metadata, (99, 2));
    drop(conn);
    assert!(!root
        .path()
        .join("PIONEER/rekordbox/exportSyncCore.db")
        .exists());
    assert_eq!(
        inspect(root.path()).differences,
        [] as [CatalogDifference; 0]
    );

    restore_quiescent(&backup, root.path(), backups.path(), "fixture", &volume).unwrap();
    assert_eq!(
        old_pair,
        (read(Format::DeviceLibrary), read(Format::OneLibrary))
    );
}

#[test]
fn playlist_migration_rechecks_my_tag_ownership_and_publishes_only_playlists() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let backups = tempfile::tempdir().unwrap();
    let root = root.path();
    conflicting_playlists(root, sources.path());
    let dir = root.join("PIONEER/rekordbox");
    let classic = dir.join("export.pdb");
    let one = dir.join("exportLibrary.db");
    let ext = dir.join("exportExt.pdb");
    let writer = rbl_onelibrary::playlists::open_read_write(&one).unwrap();
    writer.execute("UPDATE property SET myTagMasterDBID=17", []).unwrap();
    drop(writer);
    fs::write(&ext, rbl_export::ext_pdb::build(&[], &[], 17)).unwrap();

    let volume = rbl_core::durable::VolumeIdentity::capture(root).unwrap();
    let review = || device_library::review_playlist_migration(root, &volume).unwrap();
    let apply = |revision| {
        device_library::apply_playlist_migration(
            root, backups.path(), "fixture", &volume, revision, &BTreeSet::new(),
        )
    };
    let stale = review();
    let changed_ext = rbl_export::ext_pdb::build(&[], &[], 19);
    fs::write(&ext, &changed_ext).unwrap();
    let pre_review = [&classic, &one, &ext].map(|path| fs::read(path).unwrap());
    let error = apply(&stale.revision).err().unwrap();
    assert!(error.to_string().contains("The device changed"), "{error}");
    assert_eq!([&classic, &one, &ext].map(|path| fs::read(path).unwrap()), pre_review);
    assert!(fs::read_dir(backups.path()).unwrap().next().is_none());

    let current = review();
    assert_ne!(current.revision, stale.revision);
    assert_eq!(current.conflicts, stale.conflicts);
    let published = apply(&current.revision).unwrap();
    assert_eq!(published.revision, device_library::catalog_revision(root).unwrap());
    let after = inspect(root);
    assert_eq!(after.state, CatalogState::BeforeSyncCore);
    assert_eq!(after.differences, [CatalogDifference::PlayerMyTagOwner]);
    assert_eq!(fs::read(&ext).unwrap(), changed_ext);
    let conn = rbl_export::snapshot::open_catalog_copy(&one).unwrap();
    let owner: u32 = conn.database().connection().query_row(
        "SELECT myTagMasterDBID FROM property", [], |row| row.get(0),
    ).unwrap();
    assert_eq!(owner, 17);

    restore_quiescent(&published.backup.unwrap(), root, backups.path(), "fixture", &volume).unwrap();
    assert_eq!([&classic, &one, &ext].map(|path| fs::read(path).unwrap()), pre_review);
}

#[test]
fn migration_rejects_a_stale_revision_and_publishes_only_the_selected_version() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let backups = tempfile::tempdir().unwrap();
    conflicting_playlists(root.path(), sources.path());
    let volume = rbl_core::durable::VolumeIdentity::capture(root.path()).unwrap();
    let preview = || device_library::review_playlist_migration(root.path(), &volume).unwrap();
    let stale = preview();
    device_library::apply(
        root.path(),
        Format::OneLibrary,
        &Edit::Create {
            parent: 0,
            name: "OneLibrary only".into(),
            folder: false,
        },
    )
    .unwrap();
    let excluded = [device_library::MigrationChoice {
        catalog: rbl_export::catalogs::PlayerCatalog::DeviceLibrary,
        id: 1,
    }]
    .into_iter()
    .collect();
    let apply = |revision: &str| {
        device_library::apply_playlist_migration(
            root.path(),
            backups.path(),
            "fixture",
            &volume,
            revision,
            &excluded,
        )
    };
    assert!(apply(&stale.revision).is_err());
    assert!(fs::read_dir(backups.path()).unwrap().next().is_none());
    apply(&preview().revision).unwrap();
    let legacy = device_library::read(root.path(), Format::DeviceLibrary).unwrap();
    assert_eq!(
        legacy.nodes,
        device_library::read(root.path(), Format::OneLibrary)
            .unwrap()
            .nodes
    );
    assert_eq!(
        legacy
            .nodes
            .iter()
            .find(|node| node.name == "Set")
            .unwrap()
            .tracks,
        [2, 1, 3, 2]
    );
    assert!(legacy
        .nodes
        .iter()
        .any(|node| node.name == "OneLibrary only"));
    assert!(legacy.nodes.iter().any(|node| node.name == "Set (2)"));
    assert!(!legacy.nodes.iter().any(|node| node.name == "Set (3)"));
}

#[test]
fn migration_refuses_ambiguous_or_disjoint_track_paths_before_writing() {
    for edit in [
        "UPDATE content SET path=(SELECT path FROM content WHERE content_id=1)",
        "UPDATE content SET path='/Contents/Unrelated/' || content_id || '.mp3'",
    ] {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        conflicting_playlists(root.path(), sources.path());
        let player = root.path().join("PIONEER/rekordbox/exportLibrary.db");
        let writer = rbl_onelibrary::playlists::open_read_write(&player).unwrap();
        writer.execute(edit, []).unwrap();
        drop(writer);
        let original = restore_target_revision(root.path()).unwrap();
        let volume = rbl_core::durable::VolumeIdentity::capture(root.path()).unwrap();
        let error = device_library::review_playlist_migration(root.path(), &volume).unwrap_err();
        assert!(error
            .to_string()
            .contains("Resolve the device's track differences"));
        assert_eq!(restore_target_revision(root.path()).unwrap(), original);
        assert!(!rbl_export::recovery_pending(root.path()));
    }
}

#[test]
fn playlist_migration_reviews_shared_audio_with_different_catalog_spellings() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let backups = tempfile::tempdir().unwrap();
    let root = root.path();
    conflicting_playlists(root, sources.path());
    let manifest = rbl_export::Manifest::path(root);
    fs::remove_file(&manifest).unwrap();
    let db = root.join("PIONEER/rekordbox/exportLibrary.db");
    let classic = root.join("PIONEER/rekordbox/export.pdb");
    let writer = rbl_onelibrary::playlists::open_read_write(&db).unwrap();
    writer.execute_batch(
        "PRAGMA foreign_keys=OFF;
         UPDATE content SET path=upper(path), content_id=content_id+100;
         UPDATE playlist_content SET content_id=content_id+100;",
    ).unwrap();
    drop(writer);

    let files = || [fs::read(&classic).unwrap(), fs::read(&db).unwrap()];
    let before = files();
    let volume = rbl_core::durable::VolumeIdentity::capture(root).unwrap();
    let preview = device_library::review_playlist_migration(root, &volume).unwrap();
    assert_eq!(preview.conflicts.len(), 1);
    let versions = &preview.conflicts[0].versions;
    assert_eq!(versions[0].tracks.iter().map(|track| track.id).collect::<Vec<_>>(), [1, 2, 3, 2]);
    assert_eq!(versions[1].tracks.iter().map(|track| track.id).collect::<Vec<_>>(), [102, 101, 103, 102]);
    assert_eq!(versions[1].keep_all_name, "Set (3)");
    assert_eq!(files(), before);
    assert_eq!(inspect(root).differences, [CatalogDifference::PlayerPlaylists]);

    let legacy = device_library::read(root, Format::DeviceLibrary).unwrap();
    let one = device_library::read(root, Format::OneLibrary).unwrap();
    let apply = || device_library::apply_playlist_migration(
        root, backups.path(), "fixture", &volume, &preview.revision, &BTreeSet::new(),
    );
    let audio = root.join(legacy.track(1).unwrap().path.trim_start_matches('/'));
    let moved = audio.with_extension("absent");
    fs::rename(&audio, &moved).unwrap();
    assert!(apply().is_err());
    assert_eq!(files(), before);
    assert!(fs::read_dir(backups.path()).unwrap().next().is_none());
    fs::rename(moved, audio).unwrap();
    let reviewed = apply().unwrap();
    assert!(reviewed.backup.is_some());
    assert!(!manifest.exists());

    for (original, expected) in [
        (legacy, [2, 1, 3, 2]),
        (one, [102, 101, 103, 102]),
    ] {
        let after = device_library::read(root, original.format).unwrap();
        assert_eq!(after.tracks, original.tracks);
        assert_eq!(after.nodes.iter().find(|node| node.name == "Set (3)").unwrap().tracks, expected);
    }
    assert_eq!(inspect(root).differences, [] as [CatalogDifference; 0]);

    let source_path = sources.path().join("New.mp3");
    fs::write(&source_path, [42; 256]).unwrap();
    let requested = [SourceTrack { id: 53, source_path, title: "New".into(), ..Default::default() }];
    let owner = rbl_export::SyncSource { db_id: 123, ..Default::default() };
    let options = rbl_export::ExportOptions {
        sync: Some(&owner),
        expected_volume: Some(&volume),
        migration_catalog_revision: Some(&reviewed.revision),
        ..Default::default()
    };
    let report = rbl_export::export_with_options(root, &requested, &[], &[], &options, &mut |_| {}).unwrap();
    assert!(report.verified);
    for format in [Format::DeviceLibrary, Format::OneLibrary] {
        let after = device_library::read(root, format).unwrap();
        assert_eq!(after.tracks.len(), 4);
        let retained = |name: &str| &after.nodes.iter().find(|node| node.name == name).unwrap().tracks;
        assert_eq!(retained("Set"), &[101, 102, 103, 102]);
        assert_eq!(retained("Set (3)"), &[102, 101, 103, 102]);
    }
}

#[test]
fn migration_pairs_nested_playlists_and_replaces_colliding_physical_rows() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let backups = tempfile::tempdir().unwrap();
    export(root.path(), sources.path());
    let create = |format, parent, name: &str, folder| {
        device_library::apply(
            root.path(),
            format,
            &Edit::Create {
                parent,
                name: name.into(),
                folder,
            },
        )
        .unwrap()
        .id
    };
    let independent = create(Format::OneLibrary, 0, "Friday", false);
    let one_folder = create(Format::OneLibrary, 0, "Sets", true);
    let old_folder = create(Format::DeviceLibrary, 0, "Sets", true);
    assert_eq!(old_folder, independent);
    let one_playlist = create(Format::OneLibrary, one_folder, "Friday", false);
    let old_playlist = create(Format::DeviceLibrary, old_folder, "Friday", false);
    assert_ne!(one_playlist, old_playlist);
    for (style, playlist) in [
        (Format::DeviceLibrary, old_playlist),
        (Format::OneLibrary, one_playlist),
    ] {
        device_library::apply(
            root.path(),
            style,
            &Edit::Add {
                playlist,
                tracks: vec![2, 1, 2],
                duplicates: true,
            },
        )
        .unwrap();
    }

    let volume = rbl_core::durable::VolumeIdentity::capture(root.path()).unwrap();
    let preview = device_library::review_playlist_migration(root.path(), &volume).unwrap();
    assert_eq!(
        preview.conflicts,
        [] as [rbl_export::catalogs::MigrationConflict; 0]
    );
    device_library::apply_playlist_migration(
        root.path(),
        backups.path(),
        "fixture",
        &volume,
        &preview.revision,
        &BTreeSet::new(),
    )
    .unwrap();
    let legacy = device_library::read(root.path(), Format::DeviceLibrary).unwrap();
    assert_eq!(
        legacy.nodes,
        device_library::read(root.path(), Format::OneLibrary)
            .unwrap()
            .nodes
    );
    assert!(!legacy.node(independent).unwrap().folder);
    assert!(legacy.node(one_folder).unwrap().folder);
    assert_eq!(legacy.node(one_playlist).unwrap().parent, one_folder);
    assert_eq!(legacy.node(one_playlist).unwrap().tracks, [2, 1, 2]);
    assert_eq!(
        legacy
            .nodes
            .iter()
            .filter(|node| node.name == "Friday")
            .count(),
        2
    );
}

#[test]
fn migration_and_later_edits_keep_each_players_track_ids() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let backups = tempfile::tempdir().unwrap();
    export(root.path(), sources.path());
    let path = root.path().join("PIONEER/rekordbox/exportLibrary.db");
    let conn = rbl_onelibrary::playlists::open_read_write(&path).unwrap();
    conn.execute_batch(
        "PRAGMA foreign_keys=OFF;
         UPDATE content SET content_id=content_id+100;
         UPDATE playlist_content SET content_id=content_id+100;",
    )
    .unwrap();
    drop(conn);
    let different = inspect(root.path());
    assert!(!different
        .differences
        .contains(&CatalogDifference::PlayerTracks));
    assert!(!different
        .differences
        .contains(&CatalogDifference::PlayerPlaylists));
    device_library::apply(
        root.path(),
        Format::OneLibrary,
        &Edit::Reorder {
            playlist: 1,
            tracks: vec![102, 101, 103, 102],
        },
    )
    .unwrap();

    let volume = rbl_core::durable::VolumeIdentity::capture(root.path()).unwrap();
    let preview = device_library::review_playlist_migration(root.path(), &volume).unwrap();
    assert_eq!(preview.conflicts.len(), 1);
    device_library::apply_playlist_migration(
        root.path(),
        backups.path(),
        "fixture",
        &volume,
        &preview.revision,
        &BTreeSet::new(),
    )
    .unwrap();
    let split_id = device_library::read(root.path(), Format::OneLibrary)
        .unwrap()
        .nodes
        .iter()
        .find(|node| node.name == "Set (2)")
        .unwrap()
        .id;
    let revision = device_library::paired_edit_revision(root.path())
        .unwrap()
        .unwrap();
    device_library::apply_paired(
        root.path(),
        &revision,
        &Edit::Add {
            playlist: split_id,
            tracks: vec![101, 101],
            duplicates: true,
        },
    )
    .unwrap();

    let classic = device_library::read(root.path(), Format::DeviceLibrary).unwrap();
    let one = device_library::read(root.path(), Format::OneLibrary).unwrap();
    assert_eq!(
        classic
            .tracks
            .iter()
            .map(|track| track.id)
            .collect::<Vec<_>>(),
        [1, 2, 3]
    );
    assert_eq!(
        one.tracks.iter().map(|track| track.id).collect::<Vec<_>>(),
        [101, 102, 103]
    );
    assert_eq!(classic.node(split_id).unwrap().tracks, [2, 1, 3, 2, 1, 1]);
    assert_eq!(
        one.node(split_id).unwrap().tracks,
        [102, 101, 103, 102, 101, 101]
    );
    assert_eq!(
        inspect(root.path()).differences,
        [] as [CatalogDifference; 0]
    );

    export(root.path(), sources.path());
    let classic = device_library::read(root.path(), Format::DeviceLibrary).unwrap();
    let one = device_library::read(root.path(), Format::OneLibrary).unwrap();
    assert_eq!(classic.nodes, one.nodes);
    let playlist = classic
        .nodes
        .iter()
        .find(|node| node.name == "Set (2)")
        .unwrap();
    assert_eq!(playlist.tracks.len(), 6);
}

#[test]
fn paired_playlist_edits_keep_verified_audio_path_spellings() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    export(root.path(), sources.path());
    let database = root.path().join("PIONEER/rekordbox/exportLibrary.db");
    let conn = rbl_onelibrary::playlists::open_read_write(&database).unwrap();
    conn.execute_batch(
        "PRAGMA foreign_keys=OFF;
         UPDATE content SET path=upper(path), content_id=101 WHERE content_id=1;
         UPDATE playlist_content SET content_id=101 WHERE content_id=1;",
    )
    .unwrap();
    drop(conn);
    let classic = device_library::read(root.path(), Format::DeviceLibrary).unwrap();
    let one = device_library::read(root.path(), Format::OneLibrary).unwrap();
    let classic_path = &classic.track(1).unwrap().path;
    let one_path = &one.track(101).unwrap().path;
    assert_ne!(classic_path, one_path);

    let revision = device_library::paired_edit_revision(root.path()).unwrap().unwrap();
    device_library::apply_paired(
        root.path(),
        &revision,
        &Edit::Add { playlist: 1, tracks: vec![101, 101], duplicates: true },
    ).unwrap();
    let after_classic = device_library::read(root.path(), Format::DeviceLibrary).unwrap();
    let after_one = device_library::read(root.path(), Format::OneLibrary).unwrap();
    assert_eq!(after_classic.tracks, classic.tracks);
    assert_eq!(after_one.tracks, one.tracks);
    assert_eq!(after_classic.node(1).unwrap().tracks, [1, 2, 3, 2, 1, 1]);
    assert_eq!(after_one.node(1).unwrap().tracks, [101, 2, 3, 2, 101, 101]);

    let previous = device_library::paired_edit_revision(root.path()).unwrap().unwrap();
    let audio = root.path().join(classic_path.trim_start_matches('/'));
    fs::remove_file(audio).unwrap();
    let revision = device_library::paired_edit_revision(root.path());
    assert!(revision.is_err(), "path spelling alone must not establish equivalence");
    assert!(device_library::apply_paired(
        root.path(),
        &previous,
        &Edit::Rename { id: 1, name: "Missing audio".into() },
    ).is_err());
    for format in [Format::DeviceLibrary, Format::OneLibrary] {
        assert_eq!(device_library::read(root.path(), format).unwrap().node(1).unwrap().name, "Set");
    }
}

#[test]
fn resync_reuses_owned_audio_after_one_player_changes_path_spelling_and_id() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let source_path = sources.path().join("Original.mp3");
    fs::write(&source_path, b"audio for path-spelling fixture").unwrap();
    let tracks = [SourceTrack { id: 11, source_path, title: "Original".into(), ..Default::default() }];
    let lists = [SourcePlaylist { id: 17, name: "Set".into(), track_indices: vec![0], ..Default::default() }];
    let owner = rbl_export::SyncSource { db_id: 123, ..Default::default() };
    let options = rbl_export::ExportOptions { sync: Some(&owner), ..Default::default() };
    let root = root.path();
    let publish = || rbl_export::export_with_options(root, &tracks, &lists, &[], &options, &mut |_| {});
    assert!(publish().unwrap().verified);
    let one = root.join("PIONEER/rekordbox/exportLibrary.db");
    let classic = root.join("PIONEER/rekordbox/export.pdb");
    let writer = rbl_onelibrary::playlists::open_read_write(&one).unwrap();
    writer.execute_batch(
        "PRAGMA foreign_keys=OFF;
         UPDATE content SET path=upper(path), content_id=101;
         UPDATE playlist_content SET content_id=101;",
    ).unwrap();
    drop(writer);
    let before = device_library::read(root, Format::OneLibrary).unwrap();
    let id = before.nodes[0].id;
    let revision = device_library::paired_edit_revision(root).unwrap().unwrap();
    device_library::apply_paired(
        root, &revision, &Edit::Add { playlist: id, tracks: vec![101, 101], duplicates: true },
    ).unwrap();
    let writer = rbl_onelibrary::playlists::open_read_write(&one).unwrap();
    writer.execute("UPDATE content SET rating=204 WHERE content_id=101", []).unwrap();
    drop(writer);
    let catalogs = || [fs::read(&classic).unwrap(), fs::read(&one).unwrap(), fs::read(rbl_export::Manifest::path(root)).unwrap()];
    let edited = catalogs();
    let manifest = rbl_export::Manifest::load(root).unwrap();
    let audio = root.join(manifest.tracks[0].audio.trim_start_matches('/'));
    let displaced = audio.with_extension("absent");
    fs::rename(&audio, &displaced).unwrap();
    let preview_error = rbl_export::plan::preview(root, &tracks, &lists, &[], &options).unwrap_err();
    assert_eq!(preview_error.to_string(), publish().unwrap_err().to_string());
    assert_eq!(catalogs(), edited);
    fs::rename(displaced, audio).unwrap();

    let estimate = rbl_export::plan::preview(root, &tracks, &lists, &[], &options).unwrap().estimate;
    assert_eq!((estimate.tracks_kept, estimate.copy_bytes), (1, 0));
    assert_eq!(catalogs(), edited);
    let report = publish().unwrap();
    assert!(report.verified);
    assert_eq!(report.bytes_copied, 0);
    for format in [Format::DeviceLibrary, Format::OneLibrary] {
        let after = device_library::read(root, format).unwrap();
        assert_eq!(after.tracks.len(), 1);
        assert_eq!(after.tracks[0].rating, 4);
        assert_eq!(after.node(id).unwrap().tracks, [101, 101, 101]);
    }
    assert!(publish().unwrap().up_to_date);
}

#[test]
fn first_sync_keeps_a_shared_playlist_when_catalog_paths_are_verified_aliases() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let root = root.path();
    export(root, sources.path());
    let saved = rbl_export::Manifest::load(root).unwrap();
    let original = root.join(saved.tracks[0].audio.trim_start_matches('/'));
    fs::remove_file(rbl_export::Manifest::path(root)).unwrap();
    let database = root.join("PIONEER/rekordbox/exportLibrary.db");
    let classic = root.join("PIONEER/rekordbox/export.pdb");
    let new_file = sources.path().join("New.mp3");
    fs::write(&new_file, [42; 256]).unwrap();
    let tracks = [SourceTrack { id: 53, source_path: new_file, title: "New".into(), ..Default::default() }];
    let owner = rbl_export::SyncSource { db_id: 123, ..Default::default() };
    let options = rbl_export::ExportOptions { sync: Some(&owner), ..Default::default() };
    let preview = || rbl_export::plan::preview(root, &tracks, &[], &[], &options);
    let publish = || rbl_export::export_with_options(root, &tracks, &[], &[], &options, &mut |_| {});
    let writer = rbl_onelibrary::playlists::open_read_write(&database).unwrap();
    writer.execute_batch(
        "PRAGMA foreign_keys=OFF;
         UPDATE content SET content_id=content_id+100;
         UPDATE playlist_content SET content_id=content_id+100;",
    ).unwrap();
    drop(writer);
    let exact = preview().unwrap().estimate;

    let writer = rbl_onelibrary::playlists::open_read_write(&database).unwrap();
    writer.execute("UPDATE content SET path=upper(path)", []).unwrap();
    drop(writer);
    let catalogs = || [fs::read(&classic).unwrap(), fs::read(&database).unwrap()];
    let before = catalogs();

    let moved = original.with_extension("absent");
    fs::rename(&original, &moved).unwrap();
    assert!(preview().is_err());
    assert!(publish().is_err());
    assert_eq!(catalogs(), before);
    fs::rename(moved, original).unwrap();

    let writer = rbl_onelibrary::playlists::open_read_write(&database).unwrap();
    writer.execute("UPDATE content SET djComment='Player edit' WHERE content_id=101", []).unwrap();
    drop(writer);
    let changed = catalogs();
    assert!(preview().is_err());
    assert!(publish().is_err());
    assert_eq!(catalogs(), changed);
    let writer = rbl_onelibrary::playlists::open_read_write(&database).unwrap();
    writer.execute("UPDATE content SET djComment='' WHERE content_id=101", []).unwrap();
    drop(writer);
    let before = catalogs();

    let estimate = preview().unwrap().estimate;
    assert_eq!(
        (estimate.tracks_kept, estimate.copy_bytes, estimate.tracks_new),
        (exact.tracks_kept, exact.copy_bytes, exact.tracks_new),
    );
    assert_eq!(catalogs(), before);
    assert!(publish().unwrap().verified);
    for format in [Format::DeviceLibrary, Format::OneLibrary] {
        let after = device_library::read(root, format).unwrap();
        assert_eq!(after.tracks.len(), 4);
        let carried = after.nodes.iter().find(|list| list.name == "Set").unwrap();
        assert_eq!(carried.tracks, [101, 102, 103, 102]);
    }
    assert!(publish().unwrap().up_to_date);
}

#[test]
fn recognized_sync_core_review_compares_playlist_membership_in_each_catalog_namespace() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let root = root.path();
    export(root, sources.path());
    let dir = root.join("PIONEER/rekordbox");
    let classic = dir.join("export.pdb");
    let one = dir.join("exportLibrary.db");
    let core = dir.join("exportSyncCore.db");
    mark_73(&one);
    fs::copy(&one, &core).unwrap();
    for (path, offset) in [(&one, 100), (&core, 200)] {
        let writer = rbl_onelibrary::playlists::open_read_write(path).unwrap();
        writer.execute_batch("PRAGMA foreign_keys=OFF").unwrap();
        writer.execute("UPDATE content SET content_id=content_id+?", [offset]).unwrap();
        writer.execute("UPDATE playlist_content SET content_id=content_id+?", [offset]).unwrap();
    }
    let files = || [&classic, &one, &core].map(|path| fs::read(path).unwrap());
    let before = files();
    let report = inspect(root);
    assert_eq!(report.state, CatalogState::InSync, "{report:?}");
    assert_eq!(report.differences, [] as [CatalogDifference; 0]);
    assert_eq!(files(), before);

    device_library::apply(
        root, Format::DeviceLibrary, &Edit::Reorder { playlist: 1, tracks: vec![2, 1, 3, 2] },
    ).unwrap();
    let reordered = files();
    let report = inspect(root);
    assert_eq!(report.state, CatalogState::PendingDifferences);
    assert_eq!(report.differences, [CatalogDifference::PlayerPlaylists]);
    assert_eq!(report.playlist_changes.unwrap().device_library_only.edits, 1);
    assert_eq!(report.proposed_renames, []);
    assert_eq!(files(), reordered);

    let writer = rbl_onelibrary::playlists::open_read_write(&one).unwrap();
    writer.execute_batch(
        "PRAGMA foreign_keys=OFF; UPDATE playlist SET playlist_id=101, name='Renamed' WHERE playlist_id=1;
         UPDATE playlist_content SET playlist_id=101 WHERE playlist_id=1;",
    ).unwrap();
    drop(writer);
    let renamed = files();
    let report = inspect(root);
    let summary = report.playlist_changes.unwrap();
    assert_eq!(summary.compatible_edits, 1, "{summary:?}");
    assert_eq!(summary.conflicts, []);
    assert_eq!(summary.one_library_only.additions, 0);
    assert_eq!(files(), renamed);

    let writer = rbl_onelibrary::playlists::open_read_write(&core).unwrap();
    assert_eq!(writer.execute("UPDATE content SET masterDbId=9898 WHERE content_id=201", []).unwrap(), 1);
    drop(writer);
    let changed = files();
    let report = inspect(root);
    assert_eq!(report.state, CatalogState::PendingDifferences);
    assert!(report.differences.contains(&CatalogDifference::SyncCoreTracks));
    assert_eq!(files(), changed);
}

#[test]
fn recognized_sync_core_review_matches_renumbered_playlist_trees() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let root = root.path();
    export(root, sources.path());
    for format in [Format::DeviceLibrary, Format::OneLibrary] {
        let folder = device_library::apply(root, format, &Edit::Create {
            parent: 0, name: "Sets".into(), folder: true,
        }).unwrap().id;
        device_library::apply(root, format, &Edit::Move { id: 1, parent: folder, index: 0 }).unwrap();
        device_library::apply(root, format, &Edit::Create {
            parent: folder, name: "Empty".into(), folder: false,
        }).unwrap();
    }
    let dir = root.join("PIONEER/rekordbox");
    let classic = dir.join("export.pdb");
    let one = dir.join("exportLibrary.db");
    let core = dir.join("exportSyncCore.db");
    mark_73(&one);
    fs::copy(&one, &core).unwrap();
    for (path, offset) in [(&one, 100), (&core, 200)] {
        let writer = rbl_onelibrary::playlists::open_read_write(path).unwrap();
        writer.execute_batch("PRAGMA foreign_keys=OFF").unwrap();
        for sql in [
            "UPDATE playlist SET playlist_id=playlist_id+?",
            "UPDATE playlist SET playlist_id_parent=playlist_id_parent+? WHERE playlist_id_parent>0",
            "UPDATE playlist_content SET playlist_id=playlist_id+?",
        ] {
            writer.execute(sql, [offset]).unwrap();
        }
    }
    let files = || [&classic, &one, &core].map(|path| fs::read(path).unwrap());
    let before = files();
    let report = inspect(root);
    assert_eq!(report.state, CatalogState::InSync, "{report:?}");
    assert_eq!(files(), before);

    device_library::apply(root, Format::OneLibrary, &Edit::Move { id: 101, parent: 102, index: 0 }).unwrap();
    let changed = files();
    let report = inspect(root);
    assert_eq!(report.differences, [CatalogDifference::PlayerPlaylists, CatalogDifference::SyncCorePlaylists]);
    let counts = report.playlist_changes.unwrap().one_library_only;
    assert_eq!((counts.edits, counts.additions, counts.deletions), (2, 0, 0));
    assert_eq!(files(), changed);
}

#[test]
fn recognized_sync_core_review_matches_history_and_tags_by_recording() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let root = root.path();
    export(root, sources.path());
    let dir = root.join("PIONEER/rekordbox");
    let one = dir.join("exportLibrary.db");
    let core = dir.join("exportSyncCore.db");
    mark_73(&one);
    let writer = rbl_onelibrary::playlists::open_read_write(&one).unwrap();
    writer.execute_batch(
        "INSERT INTO history VALUES (7,0,'Tonight',0,0);
         INSERT INTO history_content VALUES (7,1,1), (7,2,2), (7,1,3);
         INSERT INTO myTag VALUES (11,0,'Warmup',0,0);
         INSERT INTO myTag_content VALUES (11,1);",
    ).unwrap();
    drop(writer);
    fs::copy(&one, &core).unwrap();
    let writer = rbl_onelibrary::playlists::open_read_write(&core).unwrap();
    writer.execute_batch(
        "PRAGMA foreign_keys=OFF;
         UPDATE content SET content_id=content_id+100;
         UPDATE playlist_content SET content_id=content_id+100;
         UPDATE history_content SET content_id=content_id+100;
         UPDATE myTag_content SET content_id=content_id+100;",
    ).unwrap();
    drop(writer);
    let files = || [&one, &core].map(|path| fs::read(path).unwrap());
    let before = files();
    assert_eq!(inspect(root).differences, [CatalogDifference::PlayerHistory]);
    assert_eq!(files(), before);

    let writer = rbl_onelibrary::playlists::open_read_write(&core).unwrap();
    writer.execute("UPDATE content SET rating=4 WHERE content_id=101", []).unwrap();
    drop(writer);
    let rated = files();
    assert_eq!(inspect(root).differences, [CatalogDifference::SyncCoreTracks, CatalogDifference::PlayerHistory]);
    assert_eq!(files(), rated);

    let writer = rbl_onelibrary::playlists::open_read_write(&core).unwrap();
    writer.execute_batch(
        "UPDATE content SET rating=0 WHERE content_id=101;
         UPDATE history_content SET sequenceNo=9 WHERE history_id=7 AND sequenceNo=3;",
    ).unwrap();
    drop(writer);
    let reindexed = files();
    assert_eq!(inspect(root).differences, [CatalogDifference::PlayerHistory, CatalogDifference::SyncCoreHistory]);
    assert_eq!(files(), reindexed);

    let writer = rbl_onelibrary::playlists::open_read_write(&core).unwrap();
    writer.execute_batch(
        "UPDATE history_content SET sequenceNo=3, content_id=102 WHERE history_id=7 AND sequenceNo=9;
         UPDATE myTag_content SET content_id=102 WHERE myTag_id=11;",
    ).unwrap();
    drop(writer);
    let changed = files();
    assert_eq!(inspect(root).differences, [
        CatalogDifference::PlayerHistory,
        CatalogDifference::SyncCoreHistory,
        CatalogDifference::SyncCoreMyTags,
    ]);
    assert_eq!(files(), changed);
}

#[test]
fn my_tag_owner_differences_are_reported_and_ownerless_reexport_preserves_the_owner() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let root = root.path();
    export(root, sources.path());
    let dir = root.join("PIONEER/rekordbox");
    let one = dir.join("exportLibrary.db");
    let core = dir.join("exportSyncCore.db");
    let ext = dir.join("exportExt.pdb");
    let tags = [rbl_export::SourceMyTag { id: 11, seq: 1, name: "Warmup".into(), attribute: 0, parent: 0 }];
    mark_73(&one);
    let writer = rbl_onelibrary::playlists::open_read_write(&one).unwrap();
    writer.execute_batch(
        "UPDATE property SET myTagMasterDBID=3942139879;
         INSERT INTO myTag VALUES (11,0,'Warmup',0,0);
         INSERT INTO myTag_content VALUES (11,1);",
    ).unwrap();
    drop(writer);
    fs::write(&ext, rbl_export::ext_pdb::build(&tags, &[(1, &[11])], 3_942_139_879)).unwrap();
    fs::copy(&one, &core).unwrap();
    assert_eq!(inspect(root).state, CatalogState::InSync);

    let writer = rbl_onelibrary::playlists::open_read_write(&core).unwrap();
    writer.execute("UPDATE property SET myTagMasterDBID=99", []).unwrap();
    drop(writer);
    let before = fs::read(&core).unwrap();
    assert_eq!(inspect(root).differences, [CatalogDifference::SyncCoreMyTags]);
    assert_eq!(fs::read(&core).unwrap(), before);

    let tracks = (1..=3).map(|id| SourceTrack {
        id, source_path: sources.path().join(format!("{id}.mp3")), title: format!("Track {id}"), ..Default::default()
    }).collect::<Vec<_>>();
    let lists = [SourcePlaylist { id: 1, name: "Set".into(), track_indices: vec![1, 0, 2], ..Default::default() }];
    assert!(rbl_export::export(root, &tracks, &lists).unwrap().verified);
    let copy = rbl_export::snapshot::open_catalog_copy(&one).unwrap();
    let owner: u32 = copy.database().connection().query_row("SELECT myTagMasterDBID FROM property", [], |r| r.get(0)).unwrap();
    assert_eq!(owner, 3_942_139_879);
    let after = rbl_export::snapshot::Snapshot::read(root).unwrap();
    assert_eq!(after.my_tags[0].name, "Warmup");
    assert_eq!(after.tag_memberships.get(&1), Some(&vec![11]));
    let bytes = fs::read(&ext).unwrap();
    let parsed = rbl_pdb::Pdb::parse(&bytes).unwrap();
    let master = parsed.rows(parsed.table(rbl_pdb::PageType::PlaylistTree).unwrap())[0];
    assert_eq!(parsed.u4_at(master, 0x18), owner);
    assert_eq!(fs::read(&core).unwrap(), before);
    assert!(rbl_export::export(root, &tracks, &lists).unwrap().up_to_date);

    let writer = rbl_onelibrary::playlists::open_read_write(&core).unwrap();
    writer.execute("UPDATE property SET myTagMasterDBID=?1", [owner]).unwrap();
    drop(writer);
    fs::write(&ext, rbl_export::ext_pdb::build(&tags, &[(1, &[11])], 77)).unwrap();
    let current = [&ext, &one, &core].map(|path| fs::read(path).unwrap());
    assert_eq!(inspect(root).differences, [CatalogDifference::PlayerMyTagOwner, CatalogDifference::SyncCorePlaylists]);
    let changed = [SourcePlaylist { track_indices: vec![2, 1, 0], ..lists[0].clone() }];
    let preview = rbl_export::plan::preview(root, &tracks, &changed, &[], &rbl_export::ExportOptions::default()).unwrap_err();
    let publish = rbl_export::export(root, &tracks, &changed).unwrap_err();
    assert_eq!(preview.to_string(), publish.to_string());
    assert!(preview.to_string().contains("My Tag owners"), "{preview}");
    assert_eq!([&ext, &one, &core].map(|path| fs::read(path).unwrap()), current);

    fs::rename(&core, sources.path().join("inactive-sync-core.db")).unwrap();
    let player_catalogs = inspect(root);
    assert_eq!(player_catalogs.state, CatalogState::BeforeSyncCore);
    assert_eq!(player_catalogs.differences, [CatalogDifference::PlayerMyTagOwner]);
    assert_eq!(fs::read(ext).unwrap(), current[0]);
    assert_eq!(fs::read(one).unwrap(), current[1]);
}

#[test]
fn recognized_sync_core_review_matches_cues_by_recording() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let root = root.path();
    export(root, sources.path());
    let dir = root.join("PIONEER/rekordbox");
    let one = dir.join("exportLibrary.db");
    let core = dir.join("exportSyncCore.db");
    mark_73(&one);
    let writer = rbl_onelibrary::playlists::open_read_write(&one).unwrap();
    writer.execute_batch(
        "INSERT INTO cue (cue_id,content_id,kind,inUsec,outUsec,cueComment,inMpegAbs)
         VALUES (7,1,0,7000000,8000000,'Loop | 1',22), (8,1,1,9000000,NULL,'Cue',NULL);",
    ).unwrap();
    drop(writer);
    fs::copy(&one, &core).unwrap();
    let writer = rbl_onelibrary::playlists::open_read_write(&core).unwrap();
    writer.execute_batch(
        "PRAGMA foreign_keys=OFF;
         UPDATE content SET content_id=content_id+100;
         UPDATE playlist_content SET content_id=content_id+100;
         UPDATE cue SET content_id=content_id+100;",
    ).unwrap();
    drop(writer);
    let files = || [&one, &core].map(|path| fs::read(path).unwrap());
    let before = files();
    assert_eq!(inspect(root).state, CatalogState::InSync);
    assert_eq!(files(), before);

    let writer = rbl_onelibrary::playlists::open_read_write(&core).unwrap();
    writer.execute("UPDATE content SET rating=4 WHERE content_id=101", []).unwrap();
    drop(writer);
    assert_eq!(inspect(root).differences, [CatalogDifference::SyncCoreTracks]);

    for edit in [
        "UPDATE content SET rating=0 WHERE content_id=101; UPDATE cue SET inMpegAbs=23 WHERE cue_id=7",
        "UPDATE cue SET inMpegAbs=22, content_id=102 WHERE cue_id=7",
        "UPDATE cue SET content_id=101 WHERE cue_id=7; DELETE FROM cue WHERE cue_id=8",
    ] {
        let writer = rbl_onelibrary::playlists::open_read_write(&core).unwrap();
        writer.execute_batch(edit).unwrap();
        drop(writer);
        let changed = files();
        assert_eq!(inspect(root).differences, [CatalogDifference::SyncCoreCues]);
        assert_eq!(files(), changed);
    }
}

#[test]
fn sync_core_review_reports_hot_cue_bank_changes_and_protects_export() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let root = root.path();
    export(root, sources.path());
    let dir = root.join("PIONEER/rekordbox");
    let one = dir.join("exportLibrary.db");
    let core = dir.join("exportSyncCore.db");
    mark_73(&one);
    let writer = rbl_onelibrary::playlists::open_read_write(&one).unwrap();
    writer.execute_batch(
        "INSERT INTO cue (cue_id,content_id,kind,inUsec,inMpegAbs) VALUES (7,1,1,1000000,101), (8,1,2,2000000,201);
         INSERT INTO image VALUES (77,'/PIONEER/Artwork/bank.jpg');
         INSERT INTO hotCueBankList VALUES (1,0,'Cue folders',NULL,1,0), (2,0,'Set cues',77,0,1);
         INSERT INTO hotCueBankList_cue VALUES (2,7,0), (2,8,1), (2,7,2);",
    ).unwrap();
    drop(writer);
    fs::create_dir_all(root.join("PIONEER/Artwork")).unwrap();
    fs::write(root.join("PIONEER/Artwork/bank.jpg"), b"bank cover").unwrap();
    fs::copy(&one, &core).unwrap();
    let files = || [dir.join("export.pdb"), one.clone(), core.clone()]
        .map(|path| fs::read(path).unwrap());
    let before = files();
    assert_eq!(inspect(root).state, CatalogState::InSync);
    assert_eq!(files(), before);

    let writer = rbl_onelibrary::playlists::open_read_write(&core).unwrap();
    writer.execute("UPDATE hotCueBankList_cue SET sequenceNo=3 WHERE cue_id=8", []).unwrap();
    drop(writer);
    let changed = files();
    assert_eq!(inspect(root).differences, [CatalogDifference::SyncCoreHotCueBanks]);
    let preview = rbl_export::plan::preview(root, &[], &[], &[], &rbl_export::ExportOptions::default()).unwrap_err();
    let publish = rbl_export::export(root, &[], &[]).unwrap_err();
    assert_eq!(preview.to_string(), publish.to_string());
    assert!(preview.to_string().contains("Hot Cue Banks"), "{preview}");
    assert_eq!(files(), changed);
    assert!(!rbl_export::recovery_pending(root));

    let tracks = (1..=3).map(|id| SourceTrack {
        id, source_path: sources.path().join(format!("{id}.mp3")), title: format!("Track {id}"), ..Default::default()
    }).collect::<Vec<_>>();
    let lists = [SourcePlaylist { id: 1, name: "Set".into(), track_indices: vec![1, 0, 2], ..Default::default() }];
    assert!(rbl_export::plan::preview(root, &tracks, &lists, &[], &rbl_export::ExportOptions::default()).is_ok());
    assert!(rbl_export::export(root, &tracks, &lists).unwrap().verified);
    let copy = rbl_export::snapshot::open_catalog_copy(&one).unwrap();
    let db = copy.database().connection();
    let (parent, image): (u32, String) = db.query_row(
        "SELECT hotCueBankList_id_parent, path FROM hotCueBankList JOIN image USING(image_id) WHERE hotCueBankList_id=2",
        [], |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap();
    assert_eq!(parent, 1);
    assert_eq!(fs::read(root.join(image.trim_start_matches('/'))).unwrap(), b"bank cover");
    let mut entries = db.prepare("SELECT cue_id FROM hotCueBankList_cue WHERE hotCueBankList_id=2 ORDER BY sequenceNo").unwrap();
    assert_eq!(entries.query_map([], |row| row.get::<_, u32>(0)).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap(), [7, 8, 7]);
    assert_eq!(fs::read(&core).unwrap(), changed[2]);
    assert!(rbl_export::export(root, &tracks, &lists).unwrap().up_to_date);

    let mut matching = tracks;
    matching[0].cues = Some(vec![
        rbl_anlz::cues::ExportCue { kind: 1, time_ms: 1000, ..Default::default() },
        rbl_anlz::cues::ExportCue { kind: 2, time_ms: 2000, ..Default::default() },
        rbl_anlz::cues::ExportCue { kind: 3, time_ms: 3000, ..Default::default() },
    ]);
    assert!(rbl_export::plan::preview(root, &matching, &lists, &[], &rbl_export::ExportOptions::default()).is_ok());
    assert!(rbl_export::export(root, &matching, &lists).unwrap().verified);
    let copy = rbl_export::snapshot::open_catalog_copy(&one).unwrap();
    let native = copy.database().connection();
    let cue_ids = |kind| native.query_row("SELECT cue_id FROM cue WHERE content_id=1 AND kind=?1", [kind], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!([cue_ids(1), cue_ids(2)], [7, 8]);
    assert!(cue_ids(3) > 0);
    assert_eq!(native.query_row("SELECT inMpegAbs FROM cue WHERE cue_id=7", [], |row| row.get::<_, i64>(0)).unwrap(), 101);
    assert_eq!(fs::read(&core).unwrap(), changed[2]);

    let mut ambiguous = matching.clone();
    let cues = ambiguous[0].cues.as_mut().unwrap();
    cues.push(cues[0].clone());
    assert!(rbl_export::plan::preview(root, &ambiguous, &lists, &[], &rbl_export::ExportOptions::default()).unwrap_err().to_string().contains("Hot Cue Banks"));

    let mut replacement = matching;
    replacement[0].cues = Some(Vec::new());
    let before_replace = files();
    assert!(rbl_export::plan::preview(root, &replacement, &lists, &[], &rbl_export::ExportOptions::default()).unwrap_err().to_string().contains("Hot Cue Banks"));
    assert!(rbl_export::export(root, &replacement, &lists).unwrap_err().to_string().contains("Hot Cue Banks"));
    assert_eq!(files(), before_replace);
}

#[test]
fn sync_core_review_matches_renumbered_cues_and_bank_folders() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let root = root.path();
    export(root, sources.path());
    let dir = root.join("PIONEER/rekordbox");
    let one = dir.join("exportLibrary.db");
    let core = dir.join("exportSyncCore.db");
    mark_73(&one);
    let writer = rbl_onelibrary::playlists::open_read_write(&one).unwrap();
    writer.execute_batch(
        "INSERT INTO cue (cue_id,content_id,kind,inUsec) VALUES (7,1,1,1000000), (8,2,2,2000000);
         INSERT INTO hotCueBankList VALUES (1,0,'Folders',NULL,1,0), (2,0,'Bank',NULL,0,1);
         INSERT INTO hotCueBankList_cue VALUES (2,7,0), (2,8,1), (2,7,2);",
    ).unwrap();
    drop(writer);
    fs::copy(&one, &core).unwrap();
    let writer = rbl_onelibrary::playlists::open_read_write(&core).unwrap();
    writer.execute_batch(
        "PRAGMA foreign_keys=OFF;
         UPDATE content SET content_id=content_id+100;
         UPDATE playlist_content SET content_id=content_id+100;
         UPDATE cue SET cue_id=100-cue_id, content_id=content_id+100;
         UPDATE hotCueBankList SET hotCueBankList_id=50-hotCueBankList_id,
             hotCueBankList_id_parent=CASE WHEN hotCueBankList_id_parent>0 THEN 50-hotCueBankList_id_parent ELSE 0 END;
         UPDATE hotCueBankList_cue SET hotCueBankList_id=50-hotCueBankList_id, cue_id=100-cue_id;",
    ).unwrap();
    drop(writer);
    let files = || [&one, &core].map(|path| fs::read(path).unwrap());
    let before = files();
    let report = inspect(root);
    assert_eq!(report.state, CatalogState::InSync, "{report:?}");
    assert_eq!(files(), before);

    let writer = rbl_onelibrary::playlists::open_read_write(&core).unwrap();
    writer.execute("UPDATE hotCueBankList_cue SET cue_id=92 WHERE sequenceNo=2", []).unwrap();
    drop(writer);
    let changed = files();
    assert_eq!(inspect(root).differences, [CatalogDifference::SyncCoreHotCueBanks]);
    assert_eq!(files(), changed);

    let writer = rbl_onelibrary::playlists::open_read_write(&core).unwrap();
    writer.execute_batch(
        "UPDATE hotCueBankList_cue SET cue_id=93 WHERE sequenceNo=2;
         UPDATE hotCueBankList SET hotCueBankList_id_parent=0, sequenceNo=1 WHERE hotCueBankList_id=48;",
    ).unwrap();
    drop(writer);
    let moved = files();
    assert_eq!(inspect(root).differences, [CatalogDifference::SyncCoreHotCueBanks]);
    assert_eq!(files(), moved);
}

#[test]
fn sync_core_review_matches_recommendations_by_both_recordings() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let root = root.path();
    export(root, sources.path());
    let dir = root.join("PIONEER/rekordbox");
    let one = dir.join("exportLibrary.db");
    let core = dir.join("exportSyncCore.db");
    mark_73(&one);
    let writer = rbl_onelibrary::playlists::open_read_write(&one).unwrap();
    writer.execute("INSERT INTO recommendedLike VALUES (1,2,4,100), (2,1,NULL,110)", []).unwrap();
    drop(writer);
    fs::copy(&one, &core).unwrap();
    let writer = rbl_onelibrary::playlists::open_read_write(&core).unwrap();
    writer.execute_batch(
        "PRAGMA foreign_keys=OFF;
         UPDATE content SET content_id=content_id+100;
         UPDATE playlist_content SET content_id=content_id+100;
         UPDATE recommendedLike SET content_id_1=content_id_1+100, content_id_2=content_id_2+100;",
    ).unwrap();
    drop(writer);
    assert_eq!(inspect(root).state, CatalogState::InSync);
    let writer = rbl_onelibrary::playlists::open_read_write(&core).unwrap();
    writer.execute("UPDATE recommendedLike SET content_id_2=103 WHERE content_id_1=101", []).unwrap();
    drop(writer);
    let before = fs::read(&core).unwrap();
    assert_eq!(inspect(root).differences, [CatalogDifference::SyncCoreRecommendations]);
    assert_eq!(fs::read(&core).unwrap(), before);
}

#[test]
fn sync_core_review_matches_artwork_references_in_each_namespace() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let root = root.path();
    export(root, sources.path());
    let dir = root.join("PIONEER/rekordbox");
    let one = dir.join("exportLibrary.db");
    let core = dir.join("exportSyncCore.db");
    mark_73(&one);
    let writer = rbl_onelibrary::playlists::open_read_write(&one).unwrap();
    writer.execute_batch(
        "INSERT INTO image VALUES (1,'/PIONEER/Artwork/First.jpg'), (2,'/PIONEER/Artwork/Second.jpg');
         INSERT INTO album (album_id,name,image_id) VALUES (99,'Artwork test',2);
         UPDATE content SET image_id=1, album_id=99 WHERE content_id=1;
         UPDATE playlist SET image_id=1 WHERE playlist_id=1;",
    ).unwrap();
    drop(writer);
    fs::copy(&one, &core).unwrap();
    let writer = rbl_onelibrary::playlists::open_read_write(&core).unwrap();
    writer.execute_batch(
        "PRAGMA foreign_keys=OFF;
         UPDATE content SET content_id=content_id+100, image_id=CASE WHEN image_id>0 THEN image_id+100 END;
         UPDATE playlist SET playlist_id=playlist_id+100, image_id=image_id+100;
         UPDATE playlist_content SET content_id=content_id+100, playlist_id=playlist_id+100;
         UPDATE album SET image_id=image_id+100 WHERE album_id=99;
         UPDATE image SET image_id=image_id+100;",
    ).unwrap();
    drop(writer);
    assert_eq!(inspect(root).state, CatalogState::PendingDifferences);
    assert_eq!(inspect(root).differences, [CatalogDifference::PlayerTracks]);

    for edit in [
        "UPDATE content SET image_id=102 WHERE content_id=101",
        "UPDATE content SET image_id=101 WHERE content_id=101; UPDATE playlist SET image_id=102 WHERE playlist_id=101",
        "UPDATE playlist SET image_id=101 WHERE playlist_id=101; UPDATE album SET image_id=101 WHERE album_id=99",
    ] {
        let writer = rbl_onelibrary::playlists::open_read_write(&core).unwrap();
        writer.execute_batch(edit).unwrap();
        drop(writer);
        let before = fs::read(&core).unwrap();
        assert_eq!(inspect(root).differences, [CatalogDifference::PlayerTracks, CatalogDifference::SyncCoreArtwork]);
        assert_eq!(fs::read(&core).unwrap(), before);
    }
}

#[test]
fn observed_root_playlist_renames_use_the_readable_common_generation() {
    use rbl_export::catalogs::RenameDecision;

    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    export(root.path(), sources.path());
    let dir = root.path().join("PIONEER/rekordbox");
    let one = dir.join("exportLibrary.db");
    mark_73(&one);
    let core = dir.join("exportSyncCore.db");
    fs::copy(&one, &core).unwrap();
    let core_bytes = fs::read(&core).unwrap();
    let id = rbl_export::snapshot::Snapshot::read(root.path())
        .unwrap()
        .one
        .unwrap()
        .playlists[0]
        .id;
    let name = |format, name: &str| {
        device_library::apply(
            root.path(),
            format,
            &Edit::Rename {
                id,
                name: name.into(),
            },
        )
        .unwrap()
    };
    let classify = |expected, expected_name| {
        let report = inspect(root.path());
        assert_eq!(report.state, CatalogState::PendingDifferences);
        let [proposal] = report.proposed_renames.as_slice() else {
            panic!("expected one proposal, got {report:?}");
        };
        let changes = report.playlist_changes.as_ref().unwrap();
        match expected {
            RenameDecision::DeviceLibrary => assert_eq!(changes.device_library_only.edits, 1),
            RenameDecision::OneLibrary => assert_eq!(changes.one_library_only.edits, 1),
            RenameDecision::Both => assert_eq!(changes.matching.edits, 1),
            RenameDecision::OneLibraryConflict => assert_eq!(changes.divergent, 1),
        }
        assert_eq!(proposal.id, id);
        assert_eq!(proposal.sync_core_name, "Set");
        assert_eq!(proposal.decision, expected);
        assert_eq!(proposal.proposed_name, expected_name);
    };
    name(Format::DeviceLibrary, "Legacy");
    classify(RenameDecision::DeviceLibrary, "Legacy");
    name(Format::DeviceLibrary, "Set");
    name(Format::OneLibrary, "Plus");
    classify(RenameDecision::OneLibrary, "Plus");
    name(Format::DeviceLibrary, "Legacy");
    classify(RenameDecision::OneLibraryConflict, "Plus");
    name(Format::OneLibrary, "Plus later");
    classify(RenameDecision::OneLibraryConflict, "Plus later");
    name(Format::DeviceLibrary, "Plus later");
    classify(RenameDecision::Both, "Plus later");
    device_library::apply(root.path(), Format::DeviceLibrary, &Edit::Delete { id }).unwrap();
    let report = inspect(root.path());
    assert_eq!(report.proposed_renames, []);
    assert_eq!(report.playlist_changes.unwrap().delete_versus_edit, 1);
    assert_eq!(fs::read(core).unwrap(), core_bytes);
}

#[test]
fn a_legacy_owner_collision_excludes_the_playlist_from_rename_suggestions() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    export(root.path(), sources.path());
    let dir = root.path().join("PIONEER/rekordbox");
    let one = dir.join("exportLibrary.db");
    let writer = rbl_onelibrary::playlists::open_read_write(&one).unwrap();
    writer
        .execute(
            "UPDATE content SET masterDbId=100,masterContentId=content_id",
            [],
        )
        .unwrap();
    drop(writer);
    mark_73(&one);
    let core = dir.join("exportSyncCore.db");
    fs::copy(&one, &core).unwrap();
    device_library::apply(
        root.path(),
        Format::DeviceLibrary,
        &Edit::Rename {
            id: 1,
            name: "Legacy rename".into(),
        },
    )
    .unwrap();
    assert_eq!(inspect(root.path()).proposed_renames.len(), 1);

    // The path and the physical content ID are unchanged. Only the legacy
    // row's master DBID (DeviceSQL track row +0x18) contradicts its sibling.
    let path = dir.join("export.pdb");
    let mut bytes = fs::read(&path).unwrap();
    let pdb = rbl_pdb::Pdb::parse(&bytes).unwrap();
    let rows = pdb.rows(pdb.table(rbl_pdb::PageType::Tracks).unwrap());
    let owner = rows[0].offset + 0x18;
    bytes[owner..owner + 4].copy_from_slice(&200_u32.to_le_bytes());
    fs::write(path, bytes).unwrap();
    let report = inspect(root.path());
    assert!(report
        .differences
        .contains(&CatalogDifference::PlayerTracks));
    assert_eq!(report.proposed_renames, []);
    assert_eq!(report.track_changes.unwrap().ambiguous, 1);
    assert_eq!(report.playlist_changes.unwrap().ambiguous, 3);
}

#[test]
fn three_way_review_requires_a_verified_file_for_different_path_spellings() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let root = root.path();
    export(root, sources.path());
    let dir = root.join("PIONEER/rekordbox");
    let classic = dir.join("export.pdb");
    let one = dir.join("exportLibrary.db");
    let core = dir.join("exportSyncCore.db");
    mark_73(&one);
    fs::copy(&one, &core).unwrap();

    let path = rbl_export::snapshot::Snapshot::read(root).unwrap().one.unwrap().tracks[0].path.clone();
    let spelling = path.to_ascii_uppercase();
    assert_ne!(path, spelling);
    let writer = rbl_onelibrary::playlists::open_read_write(&one).unwrap();
    writer.execute("UPDATE content SET path=?1 WHERE content_id=1", [&spelling]).unwrap();
    writer.execute("UPDATE playlist SET name='Renamed' WHERE playlist_id=1", []).unwrap();
    drop(writer);
    let writer = rbl_onelibrary::playlists::open_read_write(&core).unwrap();
    writer.execute("UPDATE content SET rating=4 WHERE content_id=1", []).unwrap();
    drop(writer);
    let catalogs = [&classic, &one, &core];
    let before = catalogs.map(|file| fs::read(file).unwrap());

    let verified = inspect(root);
    let track_changes = verified.track_changes.unwrap();
    assert_eq!(track_changes.matching.edits, 1);
    assert_eq!(track_changes.compatible_edits, 0);
    assert_eq!(track_changes.ambiguous, 0);
    assert_eq!(verified.playlist_changes.unwrap().one_library_only.edits, 1);

    let check_ambiguity = || {
        let unverified = inspect(root);
        let track_changes = unverified.track_changes.unwrap();
        assert_eq!(track_changes.matching.edits, 0);
        assert_eq!(track_changes.ambiguous, 1);
        assert_eq!(track_changes.ambiguous_paths, [[spelling.as_str(), path.as_str()]]);
        let playlists = unverified.playlist_changes.unwrap();
        assert_eq!(playlists.one_library_only.edits, 0);
        assert_eq!(playlists.ambiguous, 3);
        assert_eq!(catalogs.map(|file| fs::read(file).unwrap()), before);
    };
    let original = root.join(path.trim_start_matches('/'));
    let audio = fs::read(&original).unwrap();
    fs::remove_file(&original).unwrap();
    check_ambiguity();

    // On a case-sensitive filesystem both spellings can point to distinct files.
    fs::write(&original, audio).unwrap();
    let other = root.join(spelling.trim_start_matches('/'));
    if !other.exists() {
        fs::create_dir_all(other.parent().unwrap()).unwrap();
        fs::write(other, b"different audio").unwrap();
        check_ambiguity();
    }
}

#[test]
fn three_way_review_names_conflicting_track_fields_and_keeps_every_catalog() {
    use rbl_export::catalogs::{TrackConflictReason, TrackField, TrackFieldValue};

    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let root = root.path();
    export(root, sources.path());
    let dir = root.join("PIONEER/rekordbox");
    let classic = dir.join("export.pdb");
    let one = dir.join("exportLibrary.db");
    let core = dir.join("exportSyncCore.db");
    mark_73(&one);
    fs::copy(&one, &core).unwrap();

    // Track 1 is rated in both player catalogs, with a comment in OneLibrary.
    // Track 2 is rated in Device Library and deleted from OneLibrary.
    let mut bytes = fs::read(&classic).unwrap();
    let pdb = rbl_pdb::Pdb::parse(&bytes).unwrap();
    let ratings: Vec<_> = pdb.rows(pdb.table(rbl_pdb::PageType::Tracks).unwrap())
        .iter().map(|row| row.offset + 0x59).collect();
    bytes[ratings[0]] = 3;
    bytes[ratings[1]] = 5;
    fs::write(&classic, bytes).unwrap();
    let writer = rbl_onelibrary::playlists::open_read_write(&one).unwrap();
    writer.execute_batch(
        "PRAGMA foreign_keys=OFF;
         UPDATE content SET rating=4, djComment='Opener' WHERE content_id=1;
         DELETE FROM playlist_content WHERE content_id=2;
         DELETE FROM content WHERE content_id=2;",
    ).unwrap();
    drop(writer);

    let files = || [&classic, &one, &core].map(|path| fs::read(path).unwrap());
    let before = files();
    let changes = inspect(root).track_changes.unwrap();
    assert_eq!((changes.divergent, changes.delete_versus_edit, changes.ambiguous), (1, 1, 0), "{changes:?}");
    let stars = |count| Some(TrackFieldValue::Number(count));
    let reviewed: Vec<_> = changes.conflicts.iter().map(|conflict| {
        let [field] = conflict.fields.as_slice() else { panic!("{conflict:?}") };
        assert_eq!(field.field, TrackField::Rating);
        assert_eq!(field.baseline, stars(0));
        (conflict.title.as_str(), conflict.reason, field.device_library.clone(), field.one_library.clone())
    }).collect();
    assert_eq!(reviewed, [
        ("Track 1", TrackConflictReason::DifferentEdits, stars(3), stars(4)),
        ("Track 2", TrackConflictReason::DeleteVersusEdit, stars(5), None),
    ]);
    assert_eq!(files(), before);
}

#[test]
fn first_connection_review_reads_each_catalog_without_rewriting_it() {
    use rbl_export::catalogs::inspect_with_migration_review;

    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    export(root.path(), sources.path());
    let snapshot = rbl_export::snapshot::Snapshot::read(root.path()).unwrap();
    let one = snapshot.one.unwrap();
    device_library::apply(
        root.path(),
        Format::OneLibrary,
        &Edit::Add {
            playlist: one.playlists[0].id,
            tracks: vec![one.tracks[0].id],
            duplicates: true,
        },
    )
    .unwrap();
    let before = restore_target_revision(root.path()).unwrap();
    let ordinary = inspect(root.path());
    assert_eq!(ordinary.state, CatalogState::BeforeSyncCore);
    assert!(ordinary
        .differences
        .contains(&CatalogDifference::PlayerPlaylists));
    assert_eq!(ordinary.migration_conflicts, []);
    let detailed = inspect_with_migration_review(root.path());
    let [conflict] = detailed.migration_conflicts.as_slice() else {
        panic!("expected one migration conflict, got {detailed:?}");
    };
    assert_eq!(conflict.name, "Set");
    assert_eq!(conflict.versions[0].tracks.len(), 4);
    assert_eq!(
        &conflict.versions[1].tracks[..4],
        conflict.versions[0].tracks
    );
    assert_eq!(conflict.versions[1].tracks[4].id, one.tracks[0].id);
    assert_eq!(restore_target_revision(root.path()).unwrap(), before);
}

#[test]
fn unreadable_sync_core_is_distinct_from_a_legacy_export() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    export(root.path(), sources.path());
    let path = root.path().join("PIONEER/rekordbox/exportSyncCore.db");
    fs::write(&path, b"invalid database image").unwrap();
    let verified = rbl_export::verify(root.path()).unwrap();
    assert_eq!(verified.catalogs.unwrap().state, CatalogState::Unreadable);
    assert_eq!(fs::read(path).unwrap(), b"invalid database image");
}

#[test]
fn external_sync_core_edit_invalidates_staged_export() {
    try_external_sync_core_edit("database", false);
    try_external_sync_core_edit("publishing", false);
    try_external_sync_core_edit("publishing", true);
}

fn try_external_sync_core_edit(stage: &str, wal_only: bool) {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    export(root.path(), sources.path());
    let dir = root.path().join("PIONEER/rekordbox");
    let core = dir.join("exportSyncCore.db");
    fs::copy(dir.join("exportLibrary.db"), &core).unwrap();
    mark_73(&core);
    let setup = rbl_onelibrary::playlists::open_read_write(&core).unwrap();
    let mut wal_writer = if wal_only {
        setup.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;").unwrap();
        Some(setup)
    } else {
        drop(setup);
        None
    };

    let player_files = [dir.join("export.pdb"), dir.join("exportLibrary.db"), rbl_export::Manifest::path(root.path())];
    let before = player_files.each_ref().map(|path| fs::read(path).unwrap());
    let old_core = fs::read(&core).unwrap();
    let track = SourceTrack {
        id: 1,
        source_path: sources.path().join("1.mp3"),
        title: "Track 1".into(),
        ..SourceTrack::default()
    };
    let list = SourcePlaylist {
        id: 1,
        track_indices: vec![0],
        name: "New set".into(),
        ..SourcePlaylist::default()
    };
    let mut writer = None;
    let result = rbl_export::export_with_options(
        root.path(),
        &[track],
        &[list],
        &[],
        &rbl_export::ExportOptions::default(),
        &mut |progress| {
            if progress.stage == stage && writer.is_none() {
                let connection = wal_writer.take().unwrap_or_else(|| rbl_onelibrary::playlists::open_read_write(&core).unwrap());
                connection
                    .execute("UPDATE playlist SET name='External rename'", [])
                    .unwrap();
                writer = Some(connection);
            }
        },
    );
    let writer = writer.unwrap();
    let error = result.unwrap_err();
    assert!(matches!(&error, rbl_export::ExportError::Conflict(detail) if detail.contains("device changed during sync")), "{stage}, WAL {wal_only}: {error:?}");
    assert_eq!(player_files.each_ref().map(|path| fs::read(path).unwrap()), before);
    assert!(!rbl_export::recovery_pending(root.path()));
    let name: String = writer.query_row("SELECT name FROM playlist", [], |row| row.get(0)).unwrap();
    assert_eq!(name, "External rename");
    if wal_only {
        assert_eq!(blake3::hash(&fs::read(&core).unwrap()), blake3::hash(&old_core));
        assert_ne!(fs::read(core.with_extension("db-wal")).unwrap(), [] as [u8; 0]);
    } else {
        assert_ne!(fs::read(&core).unwrap(), old_core);
    }
}

#[test]
fn first_hidden_export_refuses_a_sync_core_wal_that_arrives_before_intent() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let source_path = sources.path().join("1.mp3");
    fs::write(&source_path, [0; 128]).unwrap();
    let track = SourceTrack { id: 1, source_path, title: "Generated".into(), ..Default::default() };
    let dir = root.path().join(".PIONEER/rekordbox");
    let wal = dir.join("exportSyncCore.db-wal");
    let options = rbl_export::ExportOptions { root: Some(rbl_export::ExportRoot::Hidden), ..Default::default() };
    let error = rbl_export::export_with_options(root.path(), &[track], &[], &[], &options, &mut |progress| {
        if progress.stage == "publishing" && progress.unit != "files" {
            fs::write(&wal, b"external WAL image").unwrap();
        }
    }).unwrap_err();
    assert!(matches!(&error, rbl_export::ExportError::Conflict(detail) if detail.contains("device changed during sync")), "{error:?}");
    assert_eq!(fs::read(wal).unwrap(), b"external WAL image");
    assert!(!dir.join("export.pdb").exists());
    assert!(!dir.join("exportLibrary.db").exists());
    assert!(!rbl_export::recovery_pending(root.path()));
}

#[test]
fn rollback_journals_block_catalog_publication() {
    for catalog in ["exportLibrary.db", "exportSyncCore.db"] {
        for stage in [None, Some("database"), Some("publishing")] {
            try_export_with_rollback_writer(catalog, stage);
        }
    }
}

fn try_export_with_rollback_writer(catalog: &str, stage: Option<&str>) {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    export(root.path(), sources.path());
    let dir = root.path().join("PIONEER/rekordbox");
    let one = dir.join("exportLibrary.db");
    let active = dir.join(catalog);
    let journal = active.with_extension("db-journal");
    let core = dir.join("exportSyncCore.db");
    fs::copy(&one, &core).unwrap();
    mark_73(&core);
    let before = fs::read(&one).unwrap();
    let classic = fs::read(dir.join("export.pdb")).unwrap();
    let sync_core = fs::read(&core).unwrap();
    let track = SourceTrack {
        id: 1,
        source_path: sources.path().join("1.mp3"),
        title: "Track 1".into(),
        ..SourceTrack::default()
    };
    let list = SourcePlaylist {
        id: 1,
        track_indices: vec![0],
        name: "New set".into(),
        ..SourcePlaylist::default()
    };
    let start_writer = || {
        let connection = rbl_onelibrary::playlists::open_read_write(&active).unwrap();
        connection.execute_batch(
            "PRAGMA journal_mode=DELETE;
             PRAGMA cache_spill=OFF;
             BEGIN IMMEDIATE;
             UPDATE property SET deviceName='External edit';",
        ).unwrap();
        let journal_bytes = fs::read(&journal).unwrap();
        assert_ne!(journal_bytes, [] as [u8; 0]);
        assert_eq!(fs::read(&one).unwrap(), before);
        assert_eq!(fs::read(&core).unwrap(), sync_core);
        (connection, journal_bytes)
    };
    let mut writer = stage.is_none().then(start_writer);
    if writer.is_some() {
        let inspection = rbl_export::catalogs::inspect(root.path());
        assert_eq!(inspection.state, CatalogState::Busy);
        assert!(!inspection.publication_pending);
    }
    let mut publishing = false;
    let result = rbl_export::export_with_options(
        root.path(), &[track], &[list], &[], &rbl_export::ExportOptions::default(),
        &mut |progress| {
            if Some(progress.stage) == stage && writer.is_none() {
                writer = Some(start_writer());
            }
            publishing |= progress.stage == "publishing";
        },
    );
    let error = result.unwrap_err();
    let reason = error.to_string();
    let expected = match stage {
        None => "rollback journal",
        Some("database") => "device changed during sync",
        Some(_) => journal.file_name().unwrap().to_str().unwrap(),
    };
    assert!(reason.contains(expected), "{catalog}, {stage:?}: {error:?}");
    assert_eq!(publishing, stage == Some("publishing"));
    let (writer, journal_bytes) = writer.unwrap();
    assert_eq!(fs::read(&journal).unwrap(), journal_bytes);
    assert_eq!(fs::read(&one).unwrap(), before);
    assert_eq!(fs::read(dir.join("export.pdb")).unwrap(), classic);
    assert_eq!(fs::read(core).unwrap(), sync_core);
    assert!(!rbl_export::recovery_pending(root.path()));
    writer.execute_batch("ROLLBACK").unwrap();
}

#[test]
fn restoring_an_older_generation_archives_current_files_and_removes_new_catalogs() {
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let backups = tempfile::tempdir().unwrap();
    export(root.path(), sources.path());
    let dir = root.path().join("PIONEER/rekordbox");
    let original = fs::read(dir.join("export.pdb")).unwrap();
    let volume = rbl_core::durable::VolumeIdentity::capture(root.path()).unwrap();
    let pre = backup_quiescent(root.path(), backups.path(), "fixture-volume", &volume).unwrap();
    let stale = restore_target_revision(root.path()).unwrap();
    let core = dir.join("exportSyncCore.db");
    fs::copy(dir.join("exportLibrary.db"), &core).unwrap();
    mark_73(&core);
    fs::write(dir.join("external.dat"), b"outside the catalog family").unwrap();
    let core_bytes = fs::read(&core).unwrap();
    let wrong_id = restore_quiescent(&pre, root.path(), backups.path(), "another-volume", &volume);
    assert!(wrong_id.is_err());
    assert_eq!(fs::read(&core).unwrap(), core_bytes);

    assert!(restore_quiescent_checked(
        &pre,
        root.path(),
        backups.path(),
        "fixture-volume",
        &volume,
        Some(&stale),
    )
    .is_err());
    assert_eq!(fs::read(&core).unwrap(), core_bytes);
    assert_eq!(fs::read_dir(backups.path()).unwrap().count(), 1);

    let current = restore_target_revision(root.path()).unwrap();
    let archived = restore_quiescent_checked(
        &pre,
        root.path(),
        backups.path(),
        "fixture-volume",
        &volume,
        Some(&current),
    )
    .unwrap();
    assert_eq!(inspect(root.path()).state, CatalogState::BeforeSyncCore);
    assert!(!core.exists());
    assert_eq!(fs::read(dir.join("export.pdb")).unwrap(), original);
    assert_eq!(
        fs::read(dir.join("external.dat")).unwrap(),
        b"outside the catalog family"
    );
    assert_eq!(
        fs::read(archived.join("PIONEER/rekordbox/exportSyncCore.db")).unwrap(),
        core_bytes
    );
    assert!(rbl_export::verify(root.path()).unwrap().is_ok());
}

#[test]
fn recovery_verifies_restored_bytes_even_when_the_original_catalogs_differed() {
    use rbl_core::durable::Publication;
    use std::path::PathBuf;
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let backups = tempfile::tempdir().unwrap();
    export(root.path(), sources.path());
    device_library::apply(
        root.path(),
        Format::DeviceLibrary,
        &Edit::Rename {
            id: 1,
            name: "Legacy edit".into(),
        },
    )
    .unwrap();
    assert!(!rbl_export::verify(root.path()).unwrap().is_ok());
    let volume = rbl_core::durable::VolumeIdentity::capture(root.path()).unwrap();
    let copy = backup_quiescent(root.path(), backups.path(), "fixture-volume", &volume).unwrap();
    let receipt = fs::read(copy.join("catalog-backup.json")).unwrap();
    let paths: CatalogBackup = serde_json::from_slice(&receipt).unwrap();
    let journal = ".rbxport-publication";
    let publication = Publication::new_checked(root.path(), journal, &volume).unwrap();
    let mut publish = Vec::new();
    for (relative, digest) in paths.files {
        if digest.is_some() {
            let path = publication.stage().join(&relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::copy(copy.join(&relative), path).unwrap();
            publish.push(PathBuf::from(relative));
        }
    }
    fs::write(publication.stage().join(".catalog-restore.json"), receipt).unwrap();
    publication.commit_retained(&publish).unwrap();
    drop(publication);
    assert!(rbl_export::recovery_pending(root.path()));
    let pending = inspect(root.path());
    assert_eq!(pending.state, CatalogState::Busy);
    assert!(pending.publication_pending);
    rbl_export::recover_bound(root.path(), &volume).unwrap();
    assert!(!rbl_export::recovery_pending(root.path()));
    assert!(!inspect(root.path()).publication_pending);
    assert!(!rbl_export::verify(root.path()).unwrap().is_ok());
}

#[test]
fn duplicate_removal_keeps_a_copy_and_preserves_both_catalogs_and_media() {
    use rbl_export::device_library::{remove_duplicates, review_duplicates};
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let tracks: Vec<_> = (1..=2)
        .map(|id| {
            let source_path = sources.path().join(format!("{id}.mp3"));
            fs::write(&source_path, [u8::try_from(id).unwrap(); 128]).unwrap();
            SourceTrack {
                id,
                source_path,
                title: format!("Track {id}"),
                ..SourceTrack::default()
            }
        })
        .collect();
    let list = |id, name: &str, track_indices| SourcePlaylist {
        id,
        name: name.into(),
        track_indices,
        ..SourcePlaylist::default()
    };
    rbl_export::export(
        root.path(),
        &tracks,
        &[
            list(1, "Friday", vec![0, 1, 0]),
            list(2, "Friday", vec![0, 1, 0]),
            list(3, "Friday", vec![0, 0, 1]),
            list(4, "Friday", vec![0, 1]),
            list(5, "Saturday", vec![0, 1, 0]),
        ],
    )
    .unwrap();
    let volume = rbl_core::durable::VolumeIdentity::capture(root.path()).unwrap();
    let review = review_duplicates(root.path(), &volume).unwrap();
    assert!(review.can_remove);
    assert_eq!(review.groups.len(), 1);
    assert_eq!(review.groups[0].tracks, ["Track 1", "Track 2", "Track 1"]);
    let ids: std::collections::BTreeSet<_> = review.groups[0]
        .playlists
        .iter()
        .map(|list| list.id)
        .collect();
    assert_eq!(ids.len(), 2);
    assert!(remove_duplicates(root.path(), &volume, &review.revision, &ids).is_err());
    let chosen = std::collections::BTreeSet::from([*ids.last().unwrap()]);
    let backups = tempfile::tempdir().unwrap();
    let cloned = backup_quiescent(root.path(), backups.path(), "fixture-volume", &volume).unwrap();
    let clone_volume = rbl_core::durable::VolumeIdentity::capture(&cloned).unwrap();
    assert!(remove_duplicates(&cloned, &clone_volume, &review.revision, &chosen).is_err());
    let dir = root.path().join("PIONEER/rekordbox");
    let core = dir.join("exportSyncCore.db");
    fs::copy(dir.join("exportLibrary.db"), &core).unwrap();
    mark_73(&core);
    assert!(remove_duplicates(root.path(), &volume, &review.revision, &chosen).is_err());
    let migrated = review_duplicates(root.path(), &volume).unwrap();
    assert!(!migrated.can_remove);
    assert!(remove_duplicates(root.path(), &volume, &migrated.revision, &chosen).is_err());
    fs::remove_file(core).unwrap();
    let before = rbl_export::snapshot::Snapshot::read(root.path())
        .unwrap()
        .one
        .unwrap();
    let contents: Vec<_> = before
        .tracks
        .iter()
        .map(|track| fs::read(root.path().join(track.path.trim_start_matches('/'))).unwrap())
        .collect();
    assert_eq!(
        remove_duplicates(root.path(), &volume, &review.revision, &chosen).unwrap(),
        1
    );
    let actual = rbl_export::snapshot::Snapshot::read(root.path()).unwrap();
    assert_eq!(actual.legacy, actual.one);
    let one = actual.one.unwrap();
    assert_eq!(before.tracks, one.tracks);
    assert_eq!(one.playlists.len(), 4);
    assert!(one.playlists.iter().all(|list| !chosen.contains(&list.id)));
    let after: Vec<_> = one
        .tracks
        .iter()
        .map(|track| fs::read(root.path().join(track.path.trim_start_matches('/'))).unwrap())
        .collect();
    assert_eq!(contents, after);
    assert_eq!(
        review_duplicates(root.path(), &volume)
            .unwrap()
            .groups
            .len(),
        0
    );
    assert!(rbl_export::verify(root.path()).unwrap().is_ok());
}

#[test]
fn logical_playlist_edits_publish_both_catalogs_and_keep_occurrences() {
    use rbl_export::device_library::{apply_paired, paired_edit_revision};
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    export(root.path(), sources.path());
    let snapshot = || {
        let state = rbl_export::snapshot::Snapshot::read(root.path()).unwrap();
        assert_eq!(state.legacy, state.one);
        state.one.unwrap()
    };
    let original = snapshot().playlists[0].clone();
    let revision = || paired_edit_revision(root.path()).unwrap().unwrap();
    let old_revision = revision();
    let apply = |edit| apply_paired(root.path(), &revision(), &edit).unwrap();
    let folder = apply(Edit::Create {
        parent: 0,
        name: "Sets".into(),
        folder: true,
    })
    .id;
    let child = apply(Edit::Create {
        parent: folder,
        name: "Saturday".into(),
        folder: false,
    })
    .id;
    assert!(apply_paired(root.path(), &old_revision, &Edit::Delete { id: child }).is_err());
    apply(Edit::Rename {
        id: original.id,
        name: "Friday".into(),
    });
    apply(Edit::Move {
        id: original.id,
        parent: folder,
        index: 0,
    });
    apply(Edit::Move {
        id: child,
        parent: folder,
        index: 0,
    });
    let mut ordered = original.tracks.clone();
    ordered.rotate_right(1);
    apply(Edit::Reorder {
        playlist: original.id,
        tracks: ordered.clone(),
    });
    let current = snapshot();
    let friday = current
        .playlists
        .iter()
        .find(|node| node.id == original.id)
        .unwrap();
    assert_eq!(friday.name, "Friday");
    assert_eq!(friday.parent, folder);
    assert_eq!(friday.sequence, 2);
    assert_eq!(friday.tracks, ordered);
    let second = current
        .playlists
        .iter()
        .find(|node| node.id == child)
        .unwrap();
    assert_eq!(second.sequence, 1);
    assert!(apply_paired(
        root.path(),
        &revision(),
        &Edit::Move {
            id: folder,
            parent: folder,
            index: 0
        }
    )
    .is_err());
    assert!(apply_paired(
        root.path(),
        &revision(),
        &Edit::Reorder {
            playlist: original.id,
            tracks: vec![ordered[0]]
        }
    )
    .is_err());
    assert_eq!(snapshot(), current);
    apply(Edit::Delete { id: folder });
    let cleaned = snapshot();
    assert_eq!(cleaned.playlists, []);
    assert_eq!(cleaned.tracks, current.tracks);
    assert!(rbl_export::verify(root.path()).unwrap().is_ok());
}

#[test]
fn dropping_collection_tracks_publishes_audio_and_both_playlist_catalogs() {
    use rbl_export::{add_collection_to_device_playlist, ExportOptions};
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let source = |id: u64| {
        let source_path = sources.path().join(format!("{id}.mp3"));
        fs::write(&source_path, [u8::try_from(id).unwrap(); 128]).unwrap();
        SourceTrack {
            id,
            source_path,
            title: format!("Track {id}"),
            ..SourceTrack::default()
        }
    };
    let owner = 123;
    let one = source(1);
    let two = source(2);
    rbl_export::export_with_options(
        root.path(),
        std::slice::from_ref(&one),
        &[SourcePlaylist {
            id: 1,
            name: "Friday".into(),
            track_indices: vec![0],
            ..SourcePlaylist::default()
        }],
        &[],
        &ExportOptions {
            db_id_override: Some(owner),
            ..Default::default()
        },
        &mut |_| {},
    )
    .unwrap();
    let before = rbl_export::snapshot::Snapshot::read(root.path())
        .unwrap()
        .one
        .unwrap();
    let id = before.playlists[0].id;
    let revision = device_library::paired_edit_revision(root.path())
        .unwrap()
        .unwrap();
    let append = |sources: &[SourceTrack]| {
        add_collection_to_device_playlist(
            root.path(),
            Format::OneLibrary,
            id,
            sources,
            owner,
            true,
            &ExportOptions {
                expected_catalog_revision: Some(&revision),
                ..Default::default()
            },
        )
    };
    let missing = SourceTrack {
        id: 3,
        source_path: sources.path().join("missing.mp3"),
        ..SourceTrack::default()
    };
    assert!(append(&[two.clone(), missing]).is_err());
    assert_eq!(
        rbl_export::snapshot::Snapshot::read(root.path())
            .unwrap()
            .one
            .unwrap(),
        before
    );
    append(&[two, one]).unwrap();
    let after = rbl_export::snapshot::Snapshot::read(root.path()).unwrap();
    assert_eq!(after.legacy, after.one);
    let published = after.one.unwrap();
    assert_eq!(published.tracks.len(), 2);
    let playlist = &published.playlists[0];
    assert_eq!(playlist.tracks.len(), 3);
    assert_eq!(playlist.tracks[0], playlist.tracks[2]);
    assert_eq!(after.identity[&playlist.tracks[1]], (owner, 2));
    assert!(rbl_export::verify(root.path()).unwrap().is_ok());
}

#[test]
fn a_legacy_only_logical_playlist_can_receive_tracks_in_a_paired_export() {
    use rbl_export::{add_collection_to_device_playlist, ExportOptions};
    let root = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let seed_path = sources.path().join("seed.mp3");
    fs::write(&seed_path, [1; 128]).unwrap();
    rbl_export::export_with_options(
        root.path(),
        &[SourceTrack {
            id: 1,
            source_path: seed_path,
            title: "Seed".into(),
            ..Default::default()
        }],
        &[SourcePlaylist {
            id: 1,
            name: "Set".into(),
            track_indices: vec![0, 0],
            ..Default::default()
        }],
        &[],
        &ExportOptions {
            db_id_override: Some(123),
            ..Default::default()
        },
        &mut |_| {},
    )
    .unwrap();
    fs::remove_file(root.path().join("PIONEER/rekordbox/exportLibrary.db")).unwrap();
    let before = rbl_export::snapshot::Snapshot::read(root.path())
        .unwrap()
        .legacy
        .unwrap();
    let playlist = before.playlists[0].id;
    let revision = device_library::logical_edit_revision(root.path())
        .unwrap()
        .unwrap();
    let new = SourceTrack {
        id: 40,
        source_path: sources.path().join("new.mp3"),
        title: "New track".into(),
        ..SourceTrack::default()
    };
    fs::write(&new.source_path, [40; 128]).unwrap();
    add_collection_to_device_playlist(
        root.path(),
        Format::DeviceLibrary,
        playlist,
        &[new],
        123,
        false,
        &ExportOptions {
            expected_catalog_revision: Some(&revision),
            ..Default::default()
        },
    )
    .unwrap();
    let after = rbl_export::snapshot::Snapshot::read(root.path()).unwrap();
    assert_eq!(after.legacy, after.one);
    let published = after.one.unwrap();
    assert_eq!(published.playlists[0].id, playlist);
    assert!(published.playlists[0]
        .tracks
        .starts_with(&before.playlists[0].tracks));
    assert_eq!(
        published.playlists[0].tracks.len(),
        before.playlists[0].tracks.len() + 1
    );
    assert!(rbl_export::verify(root.path()).unwrap().is_ok());
}
