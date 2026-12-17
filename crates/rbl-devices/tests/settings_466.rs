//! #466: browse settings edited on a device, in the Devices panel, survive a
//! later sync made with different defaults, in both catalogs.
#![allow(clippy::pedantic, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use rbl_onelibrary::settings::StickSettings;

const ARTIST: i64 = 2;
const PLAYLIST: i64 = 17;
const KEY: i64 = 11;
const COMMENTS: i64 = 21;

fn track(dir: &std::path::Path) -> rbl_export::SourceTrack {
    let path = dir.join("one.mp3");
    std::fs::write(&path, vec![1u8; 1024]).unwrap();
    rbl_export::SourceTrack { id: 1, source_path: path, title: "One".into(), ..Default::default() }
}

fn shown(categories: &[rbl_onelibrary::settings::MenuSlot]) -> Vec<i64> {
    let mut visible: Vec<_> = categories.iter().filter(|slot| slot.visible).collect();
    visible.sort_by_key(|slot| slot.seq);
    visible.iter().map(|slot| slot.menu_item).collect()
}

/// Both catalogs of the stick, as a player reads them: visible categories in order, and the column.
type BrowseSettings = (Vec<i64>, Option<i64>);

fn both(stick: &std::path::Path) -> (BrowseSettings, BrowseSettings) {
    let library = StickSettings::read(&stick.join("PIONEER/rekordbox/exportLibrary.db")).unwrap();
    let bytes = std::fs::read(stick.join("PIONEER/rekordbox/export.pdb")).unwrap();
    let menus = rbl_export::read_device_menus(&bytes).unwrap().expect("export.pdb menus");
    ((shown(&library.categories), library.sub_column), (shown(&menus.categories), menus.sub_column))
}

#[test]
fn viewing_settings_does_not_create_wal_sidecars_on_the_stick() {
    let source = tempfile::tempdir().unwrap();
    let stick = tempfile::tempdir().unwrap();
    rbl_export::export(stick.path(), &[track(source.path())], &[]).unwrap();
    let path = stick.path().join("PIONEER/rekordbox/exportLibrary.db");
    let writer = rbl_onelibrary::playlists::open_read_write(&path).unwrap();
    let mode: String = writer.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0)).unwrap();
    assert_eq!(mode, "wal");
    drop(writer);
    let sidecars = [path.with_extension("db-wal"), path.with_extension("db-shm")];
    assert!(sidecars.iter().all(|path| !path.exists()));
    let before = std::fs::read(&path).unwrap();
    let settings = rbl_devices::settings::read(stick.path());
    assert!(settings.has_one_library);
    assert!(!settings.library.unwrap().categories.is_empty());
    assert_eq!(std::fs::read(path).unwrap(), before);
    assert!(sidecars.iter().all(|path| !path.exists()));
}

#[test]
fn an_external_rollback_writer_blocks_device_settings_publication() {
    let source = tempfile::tempdir().unwrap();
    let stick = tempfile::tempdir().unwrap();
    rbl_export::export(stick.path(), &[track(source.path())], &[]).unwrap();
    let catalogs = stick.path().join("PIONEER/rekordbox");
    let database = catalogs.join("exportLibrary.db");
    let classic = catalogs.join("export.pdb");
    let journal = database.with_extension("db-journal");
    let writer = rbl_onelibrary::playlists::open_read_write(&database).unwrap();
    writer.execute_batch(
        "PRAGMA journal_mode=DELETE;
         PRAGMA cache_spill=OFF;
         BEGIN IMMEDIATE;
         UPDATE property SET deviceName='External name';",
    ).unwrap();
    let before = [&database, &classic, &journal].map(|path| std::fs::read(path).unwrap());

    let result = rbl_devices::settings::edit(stick.path(), |current| -> Result<_, rbl_devices::settings::SettingsError> {
        let mut next = current.clone();
        next.library.as_mut().unwrap().device_name = "Settings edit".into();
        Ok(next)
    });
    let error = result.err().unwrap();
    assert!(error.to_string().contains("exportLibrary.db-journal"), "{error:?}");
    assert_eq!([&database, &classic, &journal].map(|path| std::fs::read(path).unwrap()), before);
    assert!(!rbl_export::recovery_pending(stick.path()));

    let display = rbl_devices::settings::edit(stick.path(), |current| -> Result<_, rbl_devices::settings::SettingsError> {
        let mut next = current.clone();
        next.dev.get_or_insert_default().color = rbl_devices::settings::WaveformColor::Rgb;
        Ok(next)
    }).unwrap();
    assert_eq!(display.dev.unwrap().color, rbl_devices::settings::WaveformColor::Rgb);
    assert_eq!([&database, &classic, &journal].map(|path| std::fs::read(path).unwrap()), before);
    writer.execute_batch("ROLLBACK").unwrap();
}

#[test]
fn an_external_settings_commit_invalidates_the_panel_edit() {
    let stick = tempfile::tempdir().unwrap();
    rbl_export::create_library(stick.path(), None, &[], None).unwrap();
    let dir = stick.path().join("PIONEER/rekordbox");
    let database = dir.join("exportLibrary.db");
    let classic = dir.join("export.pdb");
    let original_classic = std::fs::read(&classic).unwrap();
    let outcome = rbl_devices::settings::edit(stick.path(), |current| -> Result<_, rbl_devices::settings::SettingsError> {
        let writer = rbl_onelibrary::playlists::open_read_write(&database).unwrap();
        writer.execute("UPDATE property SET deviceName='External name'", []).unwrap();
        drop(writer);
        let mut next = current.clone();
        next.library.as_mut().unwrap().device_name = "Panel name".into();
        Ok(next)
    });
    let error = outcome.unwrap_err();
    assert!(error.to_string().contains("device settings changed"), "{error}");
    assert_eq!(rbl_devices::settings::read(stick.path()).library.unwrap().device_name, "External name");
    assert_eq!(std::fs::read(&classic).unwrap(), original_classic);
    assert!(!rbl_export::recovery_pending(stick.path()));
}

#[test]
fn a_settings_edit_keeps_a_track_change_committed_before_staging() {
    let source = tempfile::tempdir().unwrap();
    let stick = tempfile::tempdir().unwrap();
    rbl_export::export(stick.path(), &[track(source.path())], &[]).unwrap();
    let database = stick.path().join("PIONEER/rekordbox/exportLibrary.db");
    let wal = database.with_extension("db-wal");
    let result = rbl_devices::settings::edit(stick.path(), |current| -> Result<_, rbl_devices::settings::SettingsError> {
        let writer = rbl_onelibrary::playlists::open_read_write(&database).unwrap();
        writer.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0").unwrap();
        writer.execute("UPDATE content SET djComment='Player edit' WHERE content_id=1", []).unwrap();
        let main_bytes = std::fs::read(&database).unwrap();
        let wal_bytes = std::fs::read(&wal).unwrap();
        // Retain the committed WAL generation without a live SQLite handle.
        drop(writer);
        std::fs::write(&database, main_bytes).unwrap();
        std::fs::write(&wal, wal_bytes).unwrap();
        let mut next = current.clone();
        next.library.as_mut().unwrap().device_name = "Panel name".into();
        Ok(next)
    }).unwrap();
    assert_eq!(result.library.unwrap().device_name, "Panel name");
    let copy = rbl_export::snapshot::open_catalog_copy(&database).unwrap();
    let comment: String = copy.database().connection().query_row("SELECT djComment FROM content WHERE content_id=1", [], |row| row.get(0)).unwrap();
    assert_eq!(comment, "Player edit");
}

#[test]
fn a_device_settings_edit_is_kept_by_a_sync_made_with_other_defaults() {
    let source = tempfile::tempdir().unwrap();
    let stick = tempfile::tempdir().unwrap();
    let tracks = [track(source.path())];
    rbl_export::export_with(stick.path(), &tracks, &[], None).unwrap();
    let before = both(stick.path());
    assert_eq!(before.0, before.1);
    assert_eq!(before.0.1, None, "a fresh stick has no column chosen");

    // The Devices panel: Playlist first, Key second, ARTIST as the column.
    let edited = rbl_devices::settings::edit(stick.path(), |current| -> Result<_, rbl_devices::settings::SettingsError> {
        let mut next = current.clone();
        let library = next.library.as_mut().expect("exportLibrary.db");
        let mut rank = 0;
        for wanted in [PLAYLIST, KEY] {
            rank += 1;
            library.categories.iter_mut().find(|slot| slot.menu_item == wanted).unwrap().seq = rank;
        }
        for slot in library.categories.iter_mut().filter(|slot| slot.visible && ![PLAYLIST, KEY].contains(&slot.menu_item)) {
            rank += 1;
            slot.seq = rank;
        }
        library.sub_column = Some(ARTIST);
        Ok(next)
    });
    edited.expect("the edit is accepted");
    let after_edit = both(stick.path());
    assert_eq!(after_edit.0, after_edit.1, "the edit reaches both catalogs");
    assert_eq!(&after_edit.0.0[..2], &[PLAYLIST, KEY]);
    assert_eq!(after_edit.0.1, Some(ARTIST));
    assert_ne!(after_edit.0.1, Some(COMMENTS));

    // The app's defaults then differ (reference rows, no column, then a stored column).
    let other = StickSettings { sub_column: Some(COMMENTS), ..StickSettings::default() };
    for defaults in [Some(&StickSettings::default()), Some(&other), None] {
        rbl_export::export_with(stick.path(), &tracks, &[], defaults).unwrap();
        assert_eq!(both(stick.path()), after_edit, "a later sync leaves the edited order and column");
    }
}
