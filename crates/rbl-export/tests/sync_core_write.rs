//! RBXport advances `SyncCore`'s playlists and player history only from an
//! agreed 7.3 stick, so rekordbox 7.3 does not read a playlist or session the
//! export puts in both player catalogs as two additions.
//! The vendor behavior is recorded in `src/sync_core_write.rs`.
#![allow(clippy::unwrap_used, clippy::panic)]

use rbl_export::{catalogs::{inspect, CatalogState}, SourcePlaylist, SourceTrack};
use rbl_onelibrary::sync_core::{table_rows, HISTORY_TABLES, PLAYLIST_TABLES};
use std::{fs, path::Path};

fn mark_73(path: &Path) {
    let writer = rbl_onelibrary::playlists::open_read_write(path).unwrap();
    writer.execute_batch(
        "ALTER TABLE property ADD COLUMN appName varchar;
         ALTER TABLE property ADD COLUMN appVersion varchar;
         UPDATE property SET appName='rekordbox', appVersion='70300', dbVersion='1000';",
    ).unwrap();
}

fn tracks(sources: &Path) -> Vec<SourceTrack> {
    (1..=3).map(|id| {
        let source_path = sources.join(format!("{id}.mp3"));
        fs::write(&source_path, [u8::try_from(id).unwrap(); 128]).unwrap();
        SourceTrack { id, source_path, title: format!("Track {id}"), ..SourceTrack::default() }
    }).collect()
}

fn set() -> SourcePlaylist {
    SourcePlaylist { id: 1, name: "Set".into(), track_indices: vec![0, 1, 2, 1], ..SourcePlaylist::default() }
}

/// An RBXport stick after rekordbox 7.3 migrated it and quit: `OneLibrary` and
/// `SyncCore` hold the same rows, both in WAL mode, with a committed `SyncCore`
/// WAL that rekordbox has not checkpointed [OBS, phase 14 captures 31 and 32].
fn migrated(root: &Path, sources: &Path) {
    rbl_export::export(root, &tracks(sources), &[set()]).unwrap();
    let dir = root.join("PIONEER/rekordbox");
    let one = dir.join("exportLibrary.db");
    mark_73(&one);
    fs::copy(&one, dir.join("exportSyncCore.db")).unwrap();
    for path in [one, dir.join("exportSyncCore.db")] {
        let c = rusqlite::Connection::open(&path).unwrap();
        c.pragma_update(None, "cipher", "sqlcipher").unwrap();
        c.pragma_update(None, "legacy", 4).unwrap();
        c.pragma_update(None, "key", rbl_onelibrary::key::passphrase().unwrap()).unwrap();
        let mode: String = c.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0)).unwrap();
        assert_eq!(mode, "wal");
    }
    // A committed WAL frame on SyncCore, left behind as by an unclean quit.
    let core = dir.join("exportSyncCore.db");
    let images: Vec<_> = {
        let c = rusqlite::Connection::open(&core).unwrap();
        c.pragma_update(None, "cipher", "sqlcipher").unwrap();
        c.pragma_update(None, "legacy", 4).unwrap();
        c.pragma_update(None, "key", rbl_onelibrary::key::passphrase().unwrap()).unwrap();
        c.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
        c.execute("UPDATE property SET deviceName=deviceName", []).unwrap();
        ["", "-wal"].map(|s| (dir.join(format!("exportSyncCore.db{s}")), fs::read(dir.join(format!("exportSyncCore.db{s}"))).unwrap())).into()
    };
    for (path, bytes) in images { fs::write(path, bytes).unwrap(); }
    let _ = fs::remove_file(dir.join("exportSyncCore.db-shm"));
    assert!(dir.join("exportSyncCore.db-wal").exists());
    assert_eq!(inspect(root).state, CatalogState::InSync);
}

fn rows(db: &Path, table: &str) -> rbl_onelibrary::sync_core::TableRows {
    let copy = rbl_export::snapshot::open_catalog_copy(db).unwrap();
    table_rows(copy.database().connection(), table).unwrap()
}

fn journal_mode(db: &Path) -> String {
    let copy = rbl_export::snapshot::open_catalog_copy(db).unwrap();
    copy.database().connection().query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap()
}

#[test]
fn an_added_playlist_advances_an_in_sync_sync_core_and_nothing_else() {
    let stick = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let root = stick.path();
    migrated(root, sources.path());
    let dir = root.join("PIONEER/rekordbox");
    let (one, core) = (dir.join("exportLibrary.db"), dir.join("exportSyncCore.db"));
    let content_before = rows(&core, "content");

    let source = rbl_export::snapshot::Snapshot::read(root).map(|_| tracks(sources.path())).unwrap();
    let added = [set(), SourcePlaylist { id: 2, name: "Added".into(), track_indices: vec![2, 0], ..SourcePlaylist::default() }];
    assert!(rbl_export::export(root, &source, &added).unwrap().verified);

    for table in PLAYLIST_TABLES {
        assert_eq!(rows(&core, table), rows(&one, table), "{table}");
    }
    assert_eq!(rows(&core, "content"), content_before, "track rows stay rekordbox's to merge");
    for suffix in ["-wal", "-shm"] {
        let left = dir.join(format!("exportSyncCore.db{suffix}"));
        assert!(!left.exists(), "SyncCore{suffix} left behind: {:?} bytes", fs::metadata(&left).map(|m| m.len()));
    }
    assert_eq!(journal_mode(&core), "wal");
    let report = inspect(root);
    assert_eq!(report.state, CatalogState::InSync, "{report:?}");

    // A second run changes nothing.
    let published = fs::read(&core).unwrap();
    let again = rbl_export::export(root, &source, &added).unwrap();
    assert!(again.up_to_date, "{again:?}");
    assert_eq!(fs::read(&core).unwrap(), published);
}

#[test]
fn sync_core_stays_byte_for_byte_unless_the_stick_was_in_sync_and_playlists_change() {
    let stick = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let root = stick.path();
    migrated(root, sources.path());
    let dir = root.join("PIONEER/rekordbox");
    let core = dir.join("exportSyncCore.db");
    let sync_core = || ["exportSyncCore.db", "exportSyncCore.db-wal"].map(|f| fs::read(dir.join(f)).ok());

    // A track edit alone leaves the playlists, and so SyncCore, as they were.
    let before = sync_core();
    let mut edited = tracks(sources.path());
    edited[0].title = "Track 1 edited".into();
    assert!(rbl_export::export(root, &edited, &[set()]).unwrap().verified);
    assert_eq!(sync_core(), before);

    // A difference rekordbox has yet to see blocks the advance.
    let writer = rbl_onelibrary::playlists::open_read_write(&core).unwrap();
    writer.execute("UPDATE content SET masterDbId=9898 WHERE content_id=1", []).unwrap();
    drop(writer);
    assert_eq!(inspect(root).state, CatalogState::PendingDifferences);
    let before = sync_core();
    let added = [set(), SourcePlaylist { id: 2, name: "Added".into(), track_indices: vec![2], ..SourcePlaylist::default() }];
    let _ = rbl_export::export(root, &edited, &added);
    assert_eq!(sync_core(), before);
}

/// A publication that included `SyncCore` and deleted its WAL rolls both back.
#[test]
fn a_rolled_back_publication_restores_sync_core_and_its_wal() {
    let stick = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let root = stick.path();
    migrated(root, sources.path());
    let paths = ["export.pdb", "exportSyncCore.db", "exportSyncCore.db-wal"]
        .map(|f| std::path::PathBuf::from(format!("PIONEER/rekordbox/{f}")));
    let original: Vec<_> = paths.iter().map(|p| fs::read(root.join(p)).unwrap()).collect();
    {
        let publication = rbl_core::durable::Publication::new(root, ".rbxport-publication").unwrap();
        for path in &paths[..2] {
            let staged = publication.stage().join(path);
            rbl_core::durable::create_dir_all(staged.parent().unwrap()).unwrap();
            rbl_core::durable::write(&staged, b"invalid generation").unwrap();
        }
        publication.commit_retained(&paths).unwrap();
    }
    assert!(!root.join(&paths[2]).exists(), "the WAL went with the published SyncCore");
    assert!(rbl_export::recover(root).is_err());
    for (path, bytes) in paths.iter().zip(&original) {
        assert_eq!(&fs::read(root.join(path)).unwrap(), bytes, "{} not rolled back", path.display());
    }
    rbl_export::recover(root).unwrap();
    assert_eq!(inspect(root).state, CatalogState::InSync);
}

/// An advanced `SyncCore` is a whole new file, as `OneLibrary` is. SQLite
/// applies a WAL to whatever database file sits beside it, so each catalog's
/// old WAL and index are removed before the catalog is published.
#[test]
fn each_catalog_is_published_after_its_old_wal_and_index_are_removed() {
    let stick = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let root = stick.path();
    migrated(root, sources.path());
    let added =
        [set(), SourcePlaylist { id: 2, name: "Added".into(), track_indices: vec![2, 0], ..SourcePlaylist::default() }];
    let record_file = root.join(".rbxport-publication/publication.json");
    let mut record: Vec<serde_json::Value> = Vec::new();
    let report = rbl_export::export_full(root, &tracks(sources.path()), &added, &[], None, None, &mut |progress| {
        // The journal keeps the record until the stick has verified.
        if progress.stage == "finalizing" {
            record = serde_json::from_slice(&fs::read(&record_file).unwrap()).unwrap();
        }
    })
    .unwrap();
    assert!(report.verified);
    let at = |name: &str| {
        let path = Path::new("PIONEER/rekordbox").join(name);
        record.iter().position(|entry| entry["path"].as_str().is_some_and(|p| Path::new(p) == path)).unwrap()
    };
    let wal = &record[at("exportSyncCore.db-wal")];
    assert!(wal["present"] == false && wal["had_target"] == true, "the stick's SyncCore WAL is removed: {wal}");
    for catalog in ["exportLibrary.db", "exportSyncCore.db"] {
        for suffix in ["-wal", "-shm"] {
            let companion = format!("{catalog}{suffix}");
            assert!(at(&companion) < at(catalog), "{companion} must be removed before {catalog} is published: {record:?}");
        }
    }
}


/// A change touching a row that is neither a plain playlist nor a folder has
/// no vendor evidence, so `SyncCore` stays as it was.
#[test]
fn sync_core_stays_when_a_changed_row_is_not_a_plain_playlist_or_folder() {
    let stick = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let root = stick.path();
    migrated(root, sources.path());
    let dir = root.join("PIONEER/rekordbox");
    for file in ["exportLibrary.db", "exportSyncCore.db"] {
        let writer = rbl_onelibrary::playlists::open_read_write(&dir.join(file)).unwrap();
        writer.execute("UPDATE playlist SET attribute=4 WHERE name='Set'", []).unwrap();
    }
    assert_eq!(inspect(root).state, CatalogState::InSync);
    let sync_core = || ["exportSyncCore.db", "exportSyncCore.db-wal"].map(|f| fs::read(dir.join(f)).ok());
    let before = sync_core();
    let source = tracks(sources.path());
    let renamed = [SourcePlaylist { name: "Set renamed".into(), ..set() }];
    assert!(rbl_export::export(root, &source, &renamed).unwrap().verified);
    assert_eq!(sync_core(), before);
}

/// A session a `OneLibrary` player recorded, as an XDJ-AZ 1.30 writes it: one
/// plain top-level session in `exportLibrary.db` only.
fn player_session(dir: &Path, id: i64, sequence: i64, plays: &[(i64, i64)]) {
    let writer = rbl_onelibrary::playlists::open_read_write(&dir.join("exportLibrary.db")).unwrap();
    writer.execute("INSERT OR IGNORE INTO history VALUES (?1, ?2, ?3, 0, 0)", rusqlite::params![id, sequence, format!("HISTORY {id:03}")]).unwrap();
    for (content, position) in plays {
        writer.execute("INSERT INTO history_content VALUES (?1, ?2, ?3)", [id, *content, *position]).unwrap();
    }
}

#[test]
fn a_player_session_reaches_sync_core_with_the_export_that_mirrors_it() {
    let stick = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let root = stick.path();
    migrated(root, sources.path());
    let dir = root.join("PIONEER/rekordbox");
    let (one, core) = (dir.join("exportLibrary.db"), dir.join("exportSyncCore.db"));
    player_session(&dir, 1, 1, &[(2, 1), (1, 2)]);
    let report = inspect(root);
    assert_eq!(report.state, CatalogState::PendingDifferences, "{report:?}");
    let content_before = rows(&core, "content");

    let source = tracks(sources.path());
    assert!(rbl_export::export(root, &source, &[set()]).unwrap().verified);

    for table in HISTORY_TABLES.into_iter().chain(PLAYLIST_TABLES) {
        assert_eq!(rows(&core, table), rows(&one, table), "{table}");
    }
    assert_eq!(rows(&core, "history").rows.len(), 1, "one session, not a mirrored copy");
    assert_eq!(rows(&core, "content"), content_before, "track rows stay rekordbox's to merge");
    assert!(!dir.join("exportSyncCore.db-wal").exists());
    let report = inspect(root);
    assert_eq!(report.state, CatalogState::InSync, "{report:?}");

    let published = fs::read(&core).unwrap();
    let again = rbl_export::export(root, &source, &[set()]).unwrap();
    assert!(again.up_to_date, "{again:?}");
    assert_eq!(fs::read(&core).unwrap(), published);
}

/// A play a player appends to a session all three catalogs hold stays in that
/// session, and `SyncCore` takes it with the export that mirrors it.
#[test]
fn a_play_appended_to_an_agreed_session_stays_one_session() {
    let stick = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let root = stick.path();
    migrated(root, sources.path());
    let dir = root.join("PIONEER/rekordbox");
    let (one, core) = (dir.join("exportLibrary.db"), dir.join("exportSyncCore.db"));
    player_session(&dir, 1, 1, &[(2, 1)]);
    let source = tracks(sources.path());
    assert!(rbl_export::export(root, &source, &[set()]).unwrap().verified);
    assert_eq!(inspect(root).state, CatalogState::InSync);

    player_session(&dir, 1, 1, &[(3, 2)]);
    assert_eq!(inspect(root).state, CatalogState::PendingDifferences);
    assert!(rbl_export::export(root, &source, &[set()]).unwrap().verified);

    let snapshot = rbl_export::snapshot::Snapshot::read(root).unwrap();
    for histories in [&snapshot.history, &snapshot.legacy_history] {
        assert_eq!(histories.len(), 1, "{histories:?}");
        assert_eq!(histories[0].tracks, [2, 3]);
    }
    for table in HISTORY_TABLES {
        assert_eq!(rows(&core, table), rows(&one, table), "{table}");
    }
    let report = inspect(root);
    assert_eq!(report.state, CatalogState::InSync, "{report:?}");
    let published = fs::read(&core).unwrap();
    assert!(rbl_export::export(root, &source, &[set()]).unwrap().up_to_date);
    assert_eq!(fs::read(&core).unwrap(), published);
}

/// Any other edit to a session `SyncCore` holds has no vendor evidence, so
/// `SyncCore` stays as it was.
#[test]
fn sync_core_stays_when_a_session_it_holds_is_renamed() {
    let stick = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let root = stick.path();
    migrated(root, sources.path());
    let dir = root.join("PIONEER/rekordbox");
    player_session(&dir, 1, 1, &[(2, 1)]);
    let source = tracks(sources.path());
    assert!(rbl_export::export(root, &source, &[set()]).unwrap().verified);
    assert_eq!(inspect(root).state, CatalogState::InSync);

    let writer = rbl_onelibrary::playlists::open_read_write(&dir.join("exportLibrary.db")).unwrap();
    writer.execute("UPDATE history SET name='Renamed' WHERE history_id=1", []).unwrap();
    drop(writer);
    let sync_core = || ["exportSyncCore.db", "exportSyncCore.db-wal"].map(|f| fs::read(dir.join(f)).ok());
    let before = sync_core();
    let _ = rbl_export::export(root, &source, &[set()]);
    assert_eq!(sync_core(), before);
}
