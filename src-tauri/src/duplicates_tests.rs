//! Find Duplicate Tracks and Merge (#864), through the public commands over a
//! disposable fixture library. No music file is read or written.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::Arc;
use tauri::Manager;

use super::{current_history, find_duplicates, merge_duplicates, redo_edit, refresh_after_edit, undo_edit, Touched};
use crate::state::AppState;
use rbl_db::fixture::{playlist_id, track_id};
use rbl_db::write::TrackField;

fn fixture() -> (tempfile::TempDir, tauri::App<tauri::test::MockRuntime>) {
    let dir = tempfile::tempdir().unwrap();
    let location = rbl_db::fixture::build(dir.path(), rbl_db::fixture::Shape::default()).unwrap();
    let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
    let (library, _) = rbl_index::load(&db).unwrap();
    let state = Arc::new(AppState::with_backups(dir.path().join("backups")));
    state.set_library(library, false, db.schema().db_version, 0, location);
    let app = tauri::test::mock_app();
    app.manage(state);
    (dir, app)
}

fn run<T>(future: impl std::future::Future<Output = T>) -> T {
    tauri::async_runtime::block_on(future)
}

/// Gives the numbered tracks these (title, artist) pairs, outside the history.
fn name_tracks(app: &tauri::App<tauri::test::MockRuntime>, names: &[(usize, &str, &str)]) {
    let state = app.state::<Arc<AppState>>();
    state
        .write_then(
            |w| {
                for (at, title, artist) in names {
                    w.set_field(&track_id(*at), TrackField::Title, title)?;
                    w.set_field(&track_id(*at), TrackField::Artist, artist)?;
                }
                Ok(())
            },
            |db, ()| refresh_after_edit(&state, db, Touched::Tracks),
        )
        .unwrap();
}

fn live(app: &tauri::App<tauri::test::MockRuntime>, id: &str) -> bool {
    app.state::<Arc<AppState>>()
        .read_db(|db| {
            Ok(db.connection().query_row(
                "SELECT COUNT(*) FROM djmdContent WHERE ID = ?1 AND rb_local_deleted = 0",
                [id],
                |r| r.get::<_, i64>(0),
            )? == 1)
        })
        .unwrap()
}

fn groups(app: &tauri::App<tauri::test::MockRuntime>) -> Vec<Vec<String>> {
    let found = run(find_duplicates(app.state::<Arc<AppState>>(), 100)).unwrap();
    found.shown.iter().map(|group| group.tracks.iter().map(|t| t.id.clone()).collect()).collect()
}

const NAMES: [(usize, &str, &str); 7] = [
    (0, "Été", "DJ Alpha"),
    (1, "ETE", "dj alpha"),
    (2, "Été", "DJ Alpha"),
    (3, "Same Title", "Someone"),
    (4, "Same Title", "Someone Else"),
    (5, " ", "DJ Alpha"),
    (6, " ", "DJ Alpha"),
];

/// Acceptance (1), (2) and (5): case and accents fold, a lone track, another
/// artist and an empty title do not group, and a copy whose file is gone is
/// flagged.
#[test]
fn copies_group_by_folded_title_and_artist_and_a_missing_one_is_flagged() {
    let (_dir, app) = fixture();
    name_tracks(&app, &NAMES);
    let found = run(find_duplicates(app.state::<Arc<AppState>>(), 100)).unwrap();
    assert_eq!((found.groups, found.extra), (1, 2));
    let mut ids: Vec<_> = found.shown[0].tracks.iter().map(|t| t.id.clone()).collect();
    ids.sort();
    assert_eq!(ids, [track_id(0), track_id(1), track_id(2)]);
    assert!(found.shown[0].tracks.iter().all(|t| !t.present), "the fixture's files are not on disk");
    assert!(found.shown[0].tracks.iter().all(|t| t.duration_sec == 300 && t.path.starts_with("/fixture/audio/")));
}

/// Acceptance (3) and (4): Merge keeps the representative, leaves the others'
/// playlist entries out and closes the order up, Undo and Redo replay it, and
/// the files named by the tracks are not touched.
#[test]
fn merge_keeps_the_representative_and_undo_restores_the_rest() {
    let (dir, app) = fixture();
    name_tracks(&app, &NAMES);
    let state = || app.state::<Arc<AppState>>();
    // A file a copy points at must survive the merge.
    let real = dir.path().join("copy.mp3");
    std::fs::write(&real, b"audio").unwrap();
    state().write_then(|w| w.relocate(&track_id(1), &real), |db, _| refresh_after_edit(&state(), db, Touched::Tracks)).unwrap();
    let list = playlist_id(0);
    let members = |app: &tauri::App<tauri::test::MockRuntime>| -> Vec<(String, i64)> {
        app.state::<Arc<AppState>>()
            .read_db(|db| {
                let mut stmt = db.connection().prepare(
                    "SELECT ContentID, TrackNo FROM djmdSongPlaylist WHERE PlaylistID = ?1 AND rb_local_deleted = 0 ORDER BY TrackNo, ID",
                )?;
                let found = stmt.query_map([&list], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<Vec<_>, _>>()?;
                Ok(found)
            })
            .unwrap()
    };
    let before = members(&app);
    assert!(before.iter().any(|(id, _)| *id == track_id(1)), "the playlist holds a copy: {before:?}");

    let after = run(merge_duplicates(app.handle().clone(), state(), track_id(0), vec![track_id(1), track_id(2)])).unwrap();
    assert_eq!(after.undo_label.as_deref(), Some("Merge Duplicate Files"));
    assert!(live(&app, &track_id(0)) && !live(&app, &track_id(1)) && !live(&app, &track_id(2)));
    assert!(groups(&app).is_empty(), "nothing left to merge");
    let kept = members(&app);
    assert!(kept.iter().all(|(id, _)| *id != track_id(1) && *id != track_id(2)), "removed from the playlists they were in");
    assert!(kept.iter().enumerate().all(|(at, (_, number))| *number == i64::try_from(at + 1).unwrap()), "no gaps");
    assert_eq!(std::fs::read(&real).unwrap(), b"audio", "the music file stays on disk");

    run(undo_edit(app.handle().clone(), state())).unwrap();
    assert!(live(&app, &track_id(1)) && live(&app, &track_id(2)));
    assert_eq!(members(&app), before, "playlist entries and order are back");
    assert_eq!(groups(&app).len(), 1);

    run(redo_edit(app.handle().clone(), state())).unwrap();
    assert!(!live(&app, &track_id(1)));
    assert_eq!(members(&app), kept);
    assert!(real.exists());
    assert!(current_history(&state()).undo_label.is_some());
}

/// A stale list cannot take out a track that is not one of the copies.
#[test]
fn merge_refuses_tracks_that_are_not_copies_of_the_representative() {
    let (_dir, app) = fixture();
    name_tracks(&app, &NAMES);
    let state = || app.state::<Arc<AppState>>();
    for (head, others) in [
        (track_id(0), vec![track_id(3)]),
        (track_id(0), vec![]),
        (track_id(0), vec![track_id(0), track_id(1)]),
        (track_id(5), vec![track_id(6)]),
        (track_id(0), vec!["999999".to_owned()]),
    ] {
        assert!(run(merge_duplicates(app.handle().clone(), state(), head, others)).is_err());
    }
    assert!((0..7).all(|at| live(&app, &track_id(at))));
    assert_eq!(current_history(&state()).undo_label, None);
}
