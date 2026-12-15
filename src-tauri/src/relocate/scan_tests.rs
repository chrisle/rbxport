#![allow(clippy::unwrap_used)]

use super::*;
use crate::commands::{current_history, redo_edit, undo_edit};
use rbl_db::fixture::{self, track_id};
use rbl_db::{Library as Db, OpenMode};
use std::fs;

pub(super) type TestApp = tauri::App<tauri::test::MockRuntime>;

fn run<T>(future: impl std::future::Future<Output = T>) -> T {
    tauri::async_runtime::block_on(future)
}

pub(super) fn fixture_app(
    root: &Path,
    n: usize,
    protected: bool,
    prepare: impl FnOnce(&Db),
) -> TestApp {
    let shape = fixture::Shape {
        tracks: n,
        playlists: 1,
        tracks_per_playlist: n,
        history_sessions: 0,
        ..Default::default()
    };
    let loc = fixture::build(root, shape).unwrap();
    let db = Db::open(loc.clone(), OpenMode::ReadWrite).unwrap();
    for i in 0..n {
        db.connection()
            .execute(
                "UPDATE djmdContent SET FolderPath=?1 WHERE ID=?2",
                [
                    root.join(format!("track{i:03}.mp3")).display().to_string(),
                    track_id(i),
                ],
            )
            .unwrap();
    }
    prepare(&db);
    let (library, _) = rbl_index::load(&db).unwrap();
    let state = Arc::new(AppState::with_backups(root.join("backups")));
    state.set_library(library, protected, db.schema().db_version, 0, loc);
    drop(db);
    crate::backups::create(&state).unwrap();
    let app = tauri::test::mock_app();
    app.manage(state);
    app
}

fn first_page(app: &TestApp) -> MissingTracksDto {
    run(missing_tracks(
        app.handle().clone(),
        app.state(),
        0,
        MAX_ROWS,
        true,
        None,
        None,
    ))
    .unwrap()
}

fn remove(app: &TestApp, tracks: Option<Vec<String>>, snapshot: &str) -> AppResult<u32> {
    run(remove_missing_tracks(
        app.handle().clone(),
        app.state(),
        tracks,
        Some(snapshot.to_owned()),
    ))
}

fn members(app: &TestApp) -> Vec<(String, i64)> {
    app.state::<Arc<AppState>>().read_db(|db| {
        let mut stmt = db.connection().prepare(
            "SELECT ContentID, TrackNo FROM djmdSongPlaylist WHERE rb_local_deleted=0 ORDER BY TrackNo"
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }).unwrap()
}

#[test]
fn select_all_keeps_displayed_ids_across_pages_and_delete_is_one_undo() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = dir.path().join("track000.mp3");
    fs::write(&mounted, b"original").unwrap();
    let n = MAX_ROWS as usize + 4;
    let app = fixture_app(dir.path(), n, false, |_| {});
    let state = || app.state::<Arc<AppState>>();
    let before = members(&app);
    let page = first_page(&app);
    assert_eq!(page.total, MAX_ROWS + 3);
    assert_eq!(page.tracks.len(), MAX_ROWS as usize);
    let token = || Some(page.snapshot.clone());
    run(sort_missing_tracks(
        state(),
        MissingColumn::Title,
        false,
        token(),
    ))
    .unwrap();
    let restored = dir.path().join("track001.mp3");
    fs::write(&restored, b"restored").unwrap();
    let moved = dir.path().join("unmounted.mp3");
    fs::rename(&mounted, &moved).unwrap();

    let tail = run(missing_tracks(
        app.handle().clone(),
        state(),
        MAX_ROWS,
        MAX_ROWS,
        false,
        None,
        token(),
    ))
    .unwrap();
    assert_eq!(
        tail.tracks.iter().map(|t| t.id.clone()).collect::<Vec<_>>(),
        [track_id(3), track_id(2), track_id(1)]
    );
    let selected = chosen(
        &state(),
        &state().library().unwrap(),
        None,
        Some(&page.snapshot),
    )
    .unwrap();
    assert_eq!(selected.len(), n - 2);
    assert_eq!(selected.first(), Some(&(MAX_ROWS + 3)));
    assert_eq!(remove(&app, None, &page.snapshot).unwrap(), MAX_ROWS + 2);
    assert_eq!(members(&app), [(track_id(0), 1), (track_id(1), 2)]);
    assert_eq!(
        current_history(&state()).undo_label.as_deref(),
        Some("Remove from Collection")
    );
    run(undo_edit(app.handle().clone(), state())).unwrap();
    assert_eq!(members(&app), before);
    assert_eq!(state().library().unwrap().len(), n);
    run(redo_edit(app.handle().clone(), state())).unwrap();
    assert_eq!(members(&app).len(), 2);
    assert_eq!(fs::read(&restored).unwrap(), b"restored");
    assert_eq!(fs::read(&moved).unwrap(), b"original");
}

#[test]
fn select_all_auto_does_not_expand_after_a_file_disappears() {
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("track001.mp3");
    fs::write(&original, b"live").unwrap();
    let app = fixture_app(dir.path(), 2, false, |_| {});
    let page = first_page(&app);
    assert_eq!(page.total, 1);
    let moved = dir.path().join("moved");
    fs::create_dir(&moved).unwrap();
    fs::rename(original, moved.join("track001.mp3")).unwrap();
    fs::write(moved.join("track000.mp3"), b"found").unwrap();
    let search = RelocateSearch {
        folders: vec![moved.display().to_string()],
        ..Default::default()
    };
    let report = run(auto_relocate(
        app.handle().clone(),
        app.state(),
        search,
        None,
        Some(page.snapshot),
    ))
    .unwrap();
    assert_eq!(report.relocated, 1);
    let after = first_page(&app);
    assert_eq!(after.total, 1);
    assert_eq!(after.tracks[0].id, track_id(1));
}

#[test]
fn explicit_ids_survive_a_picker_reload_but_never_expand_or_replace_an_earlier_undo() {
    let dir = tempfile::tempdir().unwrap();
    let later = dir.path().join("track002.mp3");
    fs::write(&later, b"present").unwrap();
    let app = fixture_app(dir.path(), 3, false, |_| {});
    let state = || app.state::<Arc<AppState>>();
    let page = first_page(&app);
    fs::remove_file(later).unwrap();
    let picked = dir.path().join("picked.mp3");
    fs::write(&picked, b"replacement").unwrap();
    let report = run(relocate_one(
        app.handle().clone(),
        Arc::clone(&state()),
        track_id(0),
        picked.display().to_string(),
        Some(page.snapshot.clone()),
    ))
    .unwrap();
    assert_eq!(report.relocated, 1);
    let ids = vec![track_id(2), track_id(1), track_id(1), track_id(0)];
    let targets = run(relocation_targets(
        state(),
        ids.clone(),
        Some(page.snapshot.clone()),
    ))
    .unwrap();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].id, track_id(1));
    assert_eq!(remove(&app, Some(ids), &page.snapshot).unwrap(), 1);
    assert_eq!(members(&app), [(track_id(0), 1), (track_id(2), 2)]);
    run(undo_edit(app.handle().clone(), state())).unwrap();
    assert_eq!(
        current_history(&state()).undo_label.as_deref(),
        Some(RELOCATE_LABEL)
    );
    run(undo_edit(app.handle().clone(), state())).unwrap();
    assert_eq!(first_page(&app).total, 3);
    assert_eq!(fs::read(picked).unwrap(), b"replacement");
}

#[test]
fn delete_refuses_replaced_scans_and_library_sessions_with_identical_ids() {
    let dir = tempfile::tempdir().unwrap();
    let app = fixture_app(dir.path(), 2, false, |_| {});
    let state = app.state::<Arc<AppState>>();
    let old = first_page(&app);
    let new = first_page(&app);
    assert_eq!(
        remove(&app, None, &old.snapshot).unwrap_err().kind,
        ErrorKind::Conflict
    );
    let other = tempfile::tempdir().unwrap();
    let location = fixture::build(other.path(), fixture::Shape::default()).unwrap();
    let db = Db::open(location.clone(), OpenMode::ReadOnly).unwrap();
    let (index, _) = rbl_index::load(&db).unwrap();
    let expected = index.len();
    state.set_library(index, false, db.schema().db_version, 0, location);
    assert_eq!(
        remove(&app, Some(vec![track_id(0)]), &new.snapshot)
            .unwrap_err()
            .kind,
        ErrorKind::Conflict
    );
    assert!(chosen(&state, &state.library().unwrap(), None, None).is_err());
    assert_eq!(state.library().unwrap().len(), expected);
    assert!(!current_history(&state).can_undo);
}

#[test]
fn failed_delete_rolls_back_every_track_and_membership() {
    let dir = tempfile::tempdir().unwrap();
    let app = fixture_app(dir.path(), 3, false, |db| {
        db.connection()
            .execute_batch(&format!(
                "CREATE TRIGGER abort_second BEFORE UPDATE OF rb_local_deleted ON djmdContent
             WHEN NEW.ID='{}' BEGIN SELECT RAISE(ABORT, 'injected failure'); END;",
                track_id(1)
            ))
            .unwrap();
    });
    let state = app.state::<Arc<AppState>>();
    let before = members(&app);
    assert!(remove(&app, None, &first_page(&app).snapshot).is_err());
    assert_eq!(members(&app), before);
    assert_eq!(state.read_db(Db::live_track_count).unwrap(), 3);
    assert!(!current_history(&state).can_undo);
}

#[test]
fn current_database_link_wins_over_a_stale_index() {
    let dir = tempfile::tempdir().unwrap();
    let app = fixture_app(dir.path(), 1, false, |_| {});
    let state = app.state::<Arc<AppState>>();
    let page = first_page(&app);
    let db = Db::open(state.location().unwrap(), OpenMode::ReadWrite).unwrap();
    db.connection()
        .execute(
            "UPDATE djmdContent SET FolderPath='/another/location.mp3'",
            [],
        )
        .unwrap();
    drop(db);
    assert_eq!(remove(&app, None, &page.snapshot).unwrap(), 0);
    assert_eq!(state.read_db(Db::live_track_count).unwrap(), 1);
    assert!(!current_history(&state).can_undo);
}

#[test]
fn losing_a_local_download_after_the_scan_blocks_delete_and_repair() {
    let dir = tempfile::tempdir().unwrap();
    let app = fixture_app(dir.path(), 1, false, |db| {
        db.connection()
            .execute("UPDATE djmdProperty SET DeviceID='mine'", [])
            .unwrap();
        db.connection()
            .execute(
                "UPDATE djmdContent SET DeviceID='foreign', ContentLink=4194304, ServiceID=2,
             FolderPath='/contents_1/cloud.mp3', OrgFolderPath='', ExtInfo=?1",
                [r#"{"ClsInfo":{"Download":[{"DeviceId":"mine"}]}}"#],
            )
            .unwrap();
    });
    let state = app.state::<Arc<AppState>>();
    let page = first_page(&app);
    assert_eq!(page.total, 1);
    // A download disappears from the provider without changing the link.
    // The held index still considers the track a local download.
    let db = Db::open(state.location().unwrap(), OpenMode::ReadWrite).unwrap();
    db.connection()
        .execute("UPDATE djmdContent SET ExtInfo='{}'", [])
        .unwrap();
    drop(db);
    let replacement = dir.path().join("picked.mp3");
    fs::write(&replacement, b"song").unwrap();
    let report = run(relocate_one(
        app.handle().clone(),
        Arc::clone(&state),
        track_id(0),
        replacement.display().to_string(),
        Some(page.snapshot.clone()),
    ))
    .unwrap();
    assert_eq!(report.relocated, 0);
    assert!(
        report.unsupported.is_empty(),
        "remote-only row skipped before provider handling"
    );
    assert_eq!(remove(&app, None, &page.snapshot).unwrap(), 0);
    assert_eq!(members(&app), [(track_id(0), 1)]);
    assert!(!current_history(&state).can_undo);
}

#[test]
fn a_reload_cannot_substitute_a_new_service_link_under_the_same_original() {
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("missing.mp3");
    let app = fixture_app(dir.path(), 1, false, |db| {
        db.connection()
            .execute("UPDATE djmdProperty SET DeviceID='mine'", [])
            .unwrap();
        db.connection()
            .execute(
                "UPDATE djmdContent SET DeviceID='mine', ContentLink=4194304, ServiceID=3,
             FolderPath='/contents_1/old.mp3', OrgFolderPath=?1",
                [original.display().to_string()],
            )
            .unwrap();
    });
    let state = app.state::<Arc<AppState>>();
    let page = first_page(&app);
    assert_eq!(page.total, 1);
    let db = Db::open(state.location().unwrap(), OpenMode::ReadWrite).unwrap();
    db.connection()
        .execute(
            "UPDATE djmdContent SET FolderPath='/contents_1/new.mp3'",
            [],
        )
        .unwrap();
    // Reopen as the normal library loader does. A standalone fixture
    // writer has no opened_file identity and would start a new session.
    drop(db);
    let db = Db::open(state.location().unwrap(), OpenMode::ReadOnly).unwrap();
    let (index, _) = rbl_index::load(&db).unwrap();
    assert_eq!(index.effective_path(0), page.tracks[0].path);
    state.set_library_from_db(index, false, 0, &db).unwrap();
    drop(db);
    assert_eq!(remove(&app, None, &page.snapshot).unwrap(), 0);
    assert_eq!(members(&app), [(track_id(0), 1)]);
    assert!(!current_history(&state).can_undo);
}

#[test]
fn protected_scan_uses_regular_files_and_local_metadata_without_opening_a_writer() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let folder = root.join("folder.mp3");
    fs::create_dir(&folder).unwrap();
    let video = root.join("lost.mp4");
    let paths = [
        "spotify:track:synthetic",
        "tidal://song/1234",
        "http://stream",
        "",
        "relative.mp3",
        folder.to_str().unwrap(),
        video.to_str().unwrap(),
        "/unavailable-on-another-device.wav",
    ];
    let app = fixture_app(root, paths.len(), true, |db| {
        for (i, path) in paths.iter().enumerate() {
            db.connection()
                .execute(
                    "UPDATE djmdContent SET FolderPath=?1 WHERE ID=?2",
                    [*path, &track_id(i)],
                )
                .unwrap();
        }
        db.connection()
            .execute(
                "UPDATE djmdContent SET DeviceID='other' WHERE ID=?1",
                [track_id(7)],
            )
            .unwrap();
    });
    let state = app.state::<Arc<AppState>>();
    let previous = state.summary().3;
    let page = first_page(&app);
    assert_ne!(state.summary().3, previous);
    assert_eq!(
        page.tracks
            .iter()
            .map(|row| row.id.clone())
            .collect::<Vec<_>>(),
        [track_id(5), track_id(6)]
    );
    let library = state.library().unwrap();
    let browser = crate::state::rows_to_dto(&library, &[0, 1, 2, 3, 4, 5, 6, 7], 0);
    assert_eq!(
        browser.iter().map(|r| r.missing).collect::<Vec<_>>(),
        [false, false, false, false, false, true, true, false]
    );
    for path in [&folder, &video] {
        assert!(is_missing_path(path));
        assert!(!path.is_file());
    }
    fs::write(&video, b"back").unwrap();
    assert_eq!(
        run(track_missing(app.state(), track_id(6))).unwrap(),
        Some(false)
    );
    assert_eq!(first_page(&app).total, 1);
    assert_eq!(
        remove(&app, None, &page.snapshot).unwrap_err().kind,
        ErrorKind::ReadOnly
    );
    assert_eq!(state.writer_opens(), 0);
}

#[test]
fn unknown_access_and_offline_volumes_never_authorize_delete() {
    let dir = tempfile::tempdir().unwrap();
    let app = fixture_app(dir.path(), 2, false, |db| {
        db.connection().execute("UPDATE djmdContent SET FolderPath='/volumes/absent-fixture-volume/a.mp3' WHERE ID=?1", [track_id(1)]).unwrap();
    });
    assert_eq!(
        file_state(Path::new("/Volumes/absent-fixture-volume/a.mp3")),
        FileState::Offline
    );
    #[cfg(windows)]
    assert_eq!(
        file_state(Path::new("/Users/dj/music/song.mp3")),
        FileState::Offline
    );
    let page = first_page(&app);
    assert_eq!(page.total, 2);
    let refused = remove(&app, None, &page.snapshot).unwrap_err();
    assert!(refused.message.contains("Reconnect"));
    assert_eq!(members(&app), [(track_id(0), 1), (track_id(1), 2)]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let hidden = dir.path().join("denied");
        fs::create_dir(&hidden).unwrap();
        fs::set_permissions(&hidden, fs::Permissions::from_mode(0o000)).unwrap();
        let path = hidden.join("not-readable.wav");
        if path.metadata().unwrap_err().kind() == std::io::ErrorKind::PermissionDenied {
            assert_eq!(file_state(&path), FileState::Unknown);
            assert!(!is_missing_path(&path));
        }
        fs::set_permissions(hidden, fs::Permissions::from_mode(0o700)).unwrap();
    }
}

#[test]
fn live_browser_and_manager_follow_local_and_provider_copies_without_reloading() {
    let dir = tempfile::tempdir().unwrap();
    let dropbox = dir.path().join("dropbox");
    let local = dir.path().join("music/local.mp3");
    let cloud = dropbox.join("rekordbox/contents_1/cloud.mp3");
    fs::create_dir_all(local.parent().unwrap()).unwrap();
    fs::create_dir_all(cloud.parent().unwrap()).unwrap();
    fs::write(&local, b"local").unwrap();
    let app = fixture_app(dir.path(), 1, true, |db| {
        assert!(db.set_dropbox_folder(Some(dropbox.display().to_string())));
        db.connection()
            .execute("UPDATE djmdProperty SET DeviceID='mine'", [])
            .unwrap();
        db.connection()
            .execute(
                "UPDATE djmdContent SET DeviceID='mine', ContentLink=4194304, ServiceID=2,
             FolderPath='/contents_1/cloud.mp3', OrgFolderPath=?1",
                [local.display().to_string()],
            )
            .unwrap();
    });
    let state = app.state::<Arc<AppState>>();
    let library = state.library().unwrap();
    let check = |gone: bool| {
        assert_eq!(first_page(&app).total, u32::from(gone));
        assert_eq!(track_missing_in(&library, &track_id(0)), Some(gone));
        assert_eq!(
            crate::state::rows_to_dto(&library, &[0], 0)[0].missing,
            gone
        );
    };
    check(false);
    fs::remove_file(&local).unwrap();
    check(true);
    fs::write(&cloud, b"provider").unwrap();
    check(false);
    assert_eq!(Path::new(library.effective_path(0).as_ref()), cloud);
    fs::remove_file(&cloud).unwrap();
    check(true);
    fs::write(&local, b"original").unwrap();
    check(false);
    assert_eq!(state.writer_opens(), 0);
}

#[test]
fn remote_only_skipped_but_recorded_download_kept_after_cache_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let app = fixture_app(dir.path(), 4, true, |db| {
        db.connection()
            .execute("UPDATE djmdProperty SET DeviceID='mine'", [])
            .unwrap();
        db.connection()
            .execute("UPDATE djmdContent SET DeviceID='foreign'", [])
            .unwrap();
        db.connection().execute(
            "UPDATE djmdContent SET FolderPath='/contents_1/cloud.mp3', ContentLink=4194304, ServiceID=2 WHERE ID != ?1",
            [track_id(3)]
        ).unwrap();
        for (i, device) in [(1, "mine"), (2, "elsewhere")] {
            let json = serde_json::json!({"ClsInfo":{"Download":[{"DeviceId":device}]}});
            db.connection()
                .execute(
                    "UPDATE djmdContent SET ExtInfo=?1 WHERE ID=?2",
                    [json.to_string(), track_id(i)],
                )
                .unwrap();
        }
    });
    let state = app.state::<Arc<AppState>>();
    let index = state.library().unwrap();
    let fingerprint = rbl_index::cache::Fingerprint {
        format: rbl_index::cache::FORMAT,
        db_len: 1,
        db_modified_ns: 2,
        wal_len: 3,
        wal_modified_ns: 4,
        db_version: 5,
        content: 6,
        database: 7,
    };
    let encoded = rbl_index::cache::encode(&index, fingerprint);
    let mut cached = rbl_index::cache::decode(&encoded, fingerprint).unwrap();
    let paths = rbl_db::TrackPaths::new(
        None,
        Some(dir.path().display().to_string()),
        Some("mine".to_owned()),
    )
    .with_on_demand(true);
    cached.recheck_cloud_paths(&paths);
    assert_eq!(
        scan(&cached),
        [1],
        "downloadable and other-device rows must never be deletion candidates"
    );
    assert_eq!(track_missing_in(&cached, &track_id(0)), Some(false));
    assert_eq!(track_missing_in(&cached, &track_id(1)), Some(true));
}
