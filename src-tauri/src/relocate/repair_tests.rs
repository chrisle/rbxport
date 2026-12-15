#![allow(clippy::unwrap_used)]
use super::scan_tests::{fixture_app, TestApp};
use super::tests::{link_of, run, touch};
use super::*;
use crate::commands::{redo_edit, relocate_track, undo_edit};
use rbl_db::fixture::track_id;
use std::fs;

fn page(app: &TestApp) -> MissingTracksDto {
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

fn auto(app: &TestApp, roots: &[&Path], snapshot: String) -> RelocateReportDto {
    let search = RelocateSearch {
        folders: roots.iter().map(|p| p.display().to_string()).collect(),
        ..Default::default()
    };
    run(auto_relocate(
        app.handle().clone(),
        app.state(),
        search,
        None,
        Some(snapshot),
    ))
    .unwrap()
}

#[test]
fn picker_and_location_preserve_punctuation_and_only_link_the_first_intro() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let app = fixture_app(root, 3, false, |db| {
        for (index, rel) in ["A-B.mp3", "one/Intro.mp3", "two/Intro.mp3"]
            .iter()
            .enumerate()
        {
            let old = root.join(rel);
            db.connection()
                .execute(
                    "UPDATE djmdContent SET FolderPath=?1, FileNameL=?2 WHERE ID=?3",
                    rusqlite::params![old.display().to_string(), file_name(rel), track_id(index)],
                )
                .unwrap();
        }
    });
    let snapshot = page(&app).snapshot;
    let new = root.join("AB.mp3");
    touch(&new);
    touch(&root.join("Intro.mp3"));
    let pick = run(relocate_track(
        app.handle().clone(),
        app.state(),
        track_id(0),
        new.display().to_string(),
        Some(snapshot.clone()),
    ))
    .unwrap();
    assert_eq!((pick.relocated, pick.in_collection_total), (1, 0));
    let ids = vec![track_id(1), track_id(1), track_id(2)];
    let report = run(relocate_by_location(
        app.handle().clone(),
        app.state(),
        ids,
        root.display().to_string(),
        root.display().to_string(),
        Some(snapshot),
    ))
    .unwrap();
    assert_eq!((report.relocated, report.in_collection_total), (1, 1));
    assert_eq!(page(&app).tracks[0].id, track_id(2));
    assert_ne!(link_of(&app, &track_id(1)).0, link_of(&app, &track_id(2)).0);
    run(undo_edit(app.handle().clone(), app.state())).unwrap();
    assert_eq!(page(&app).total, 2);
    run(redo_edit(app.handle().clone(), app.state())).unwrap();
    assert_eq!(page(&app).total, 1);
}

#[test]
fn auto_search_of_a_moved_library_uses_first_root_and_keeps_the_unresolved_row() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let first = root.join("new");
    let second = root.join("old");
    let app = fixture_app(root, 260, false, |_| {});
    let scan = page(&app);
    for i in 0..259 {
        touch(&first.join(format!("hidden/track{i:03}.mp3")));
    }
    touch(&second.join("track000.mp3"));
    let report = auto(
        &app,
        &[&root.join("offline"), &first, &second],
        scan.snapshot,
    );
    assert_eq!(
        (report.relocated, report.unresolved, report.inaccessible),
        (259, 1, 1)
    );
    assert_eq!(report.unsearched, 0);
    assert!(Path::new(&link_of(&app, &track_id(0)).0.unwrap()).starts_with(&first));
    let remaining = page(&app);
    assert_eq!(remaining.total, 1);
    assert_eq!(remaining.tracks[0].id, track_id(259));
    touch(&second.join("track259.mp3"));
    assert_eq!(auto(&app, &[&second], remaining.snapshot).relocated, 1);
    assert_eq!(page(&app).total, 0);
}

#[test]
fn auto_does_not_assign_two_spellings_of_one_file_or_extend_a_scan() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let moved = root.join("moved");
    let live = root.join("track002.mp3");
    touch(&live);
    let app = fixture_app(root, 3, false, |_| {});
    let scan = page(&app);
    assert_eq!(scan.total, 2);
    touch(&moved.join("track000.mp3"));
    fs::hard_link(moved.join("track000.mp3"), moved.join("track001.mp3")).unwrap();
    fs::rename(live, moved.join("track002.mp3")).unwrap();
    let report = auto(&app, &[&moved], scan.snapshot);
    assert_eq!((report.relocated, report.in_collection_total), (1, 1));
    assert_eq!(page(&app).total, 2);
    assert!(link_of(&app, &track_id(2))
        .0
        .unwrap()
        .ends_with("track002.mp3"));
    assert!(is_missing(&link_of(&app, &track_id(2)).0.unwrap()));
}

#[test]
fn auto_rejected_alias_does_not_promote_its_folder_for_the_next_track() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let preferred = root.join("preferred");
    let other = root.join("other");
    let registered = root.join("track002.mp3");
    touch(&registered);
    let app = fixture_app(root, 3, false, |_| {});
    let scan = page(&app);
    assert_eq!(scan.total, 2);

    // Only the second root has the first name, but another collection
    // track owns that file. Its parent must not override root priority.
    let correct = preferred.join("track001.mp3");
    let wrong = other.join("track001.mp3");
    touch(&correct);
    touch(&wrong);
    fs::write(&wrong, b"different recording").unwrap();
    fs::hard_link(&registered, other.join("track000.mp3")).unwrap();
    let report = auto(&app, &[&preferred, &other], scan.snapshot);
    assert_eq!((report.relocated, report.in_collection_total), (1, 1));
    assert_eq!(page(&app).tracks[0].id, track_id(0));
    assert_eq!(
        link_of(&app, &track_id(1)).0,
        Some(rbl_db::write::rekordbox_folder_path(
            &correct.to_string_lossy()
        ))
    );
}

#[test]
fn local_cloud_repair_resolves_after_reload_and_undo_restores_missing() {
    let dir = tempfile::tempdir().unwrap();
    let app = fixture_app(dir.path(), 1, false, |db| {
        db.connection()
            .execute("UPDATE djmdProperty SET DeviceID='fixture'", [])
            .unwrap();
        db.connection()
            .execute(
                "UPDATE djmdContent SET FolderPath='/cloud/old.mp3', DeviceID='fixture',
            OrgFolderPath='/gone/old.mp3', ContentLink=4194304, ServiceID=3",
                [],
            )
            .unwrap();
    });
    let before = page(&app);
    assert_eq!(before.total, 1);
    let new = dir.path().join("new.mp3");
    touch(&new);
    let pick = run(relocate_track(
        app.handle().clone(),
        app.state(),
        track_id(0),
        new.display().to_string(),
        Some(before.snapshot),
    ))
    .unwrap();
    assert_eq!(pick.relocated, 1);
    assert_eq!(page(&app).total, 0);
    run(undo_edit(app.handle().clone(), app.state())).unwrap();
    assert_eq!(page(&app).total, 1);
    run(redo_edit(app.handle().clone(), app.state())).unwrap();
    assert_eq!(page(&app).total, 0);
}

#[cfg(target_os = "macos")]
#[test]
fn auto_id_rename_keeps_the_stored_name_for_a_later_location_search() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("track000.mp3");
    touch(&old);
    let app = fixture_app(dir.path(), 1, false, |db| {
        db.connection()
            .execute(
                "UPDATE djmdContent SET rb_file_id=?1",
                [rbl_db::file_id::column(&old)],
            )
            .unwrap();
    });
    let renamed = dir.path().join("renamed.mp3");
    fs::rename(&old, &renamed).unwrap();
    assert_eq!(auto(&app, &[], page(&app).snapshot).relocated, 1);
    assert_eq!(
        link_of(&app, &track_id(0)).1.as_deref(),
        Some("track000.mp3")
    );
    let dest = dir.path().join("second");
    fs::create_dir(&dest).unwrap();
    fs::rename(renamed, dest.join("track000.mp3")).unwrap();
    let report = run(relocate_by_location(
        app.handle().clone(),
        app.state(),
        vec![track_id(0)],
        "/elsewhere".into(),
        dest.display().to_string(),
        Some(page(&app).snapshot),
    ))
    .unwrap();
    assert_eq!(report.relocated, 1);
    assert_eq!(page(&app).total, 0);
}

#[test]
fn queued_browser_repair_rejects_stale_context_and_remembers_only_missing_ids() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let app = fixture_app(root, 2, false, |_| {});
    let live = root.join("track001.mp3");
    touch(&live);
    let ids = vec![track_id(0), track_id(1)];
    let state = app.state::<Arc<AppState>>();
    let context = state.playlist_deletion_context().unwrap();
    assert!(run(begin_browser_relocation(
        app.state(),
        ids.clone(),
        "old".to_owned()
    ))
    .is_err());
    let token = run(begin_browser_relocation(app.state(), ids.clone(), context)).unwrap();
    fs::remove_file(live).unwrap();
    let selected = run(relocation_targets(app.state(), ids, Some(token.clone()))).unwrap();
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].id, track_id(0));
    let moved = root.join("moved");
    touch(&moved.join("track000.mp3"));
    touch(&moved.join("track001.mp3"));
    let report = auto(&app, &[&moved], token);
    assert_eq!(report.relocated, 1);
    assert_eq!(page(&app).tracks[0].id, track_id(1));
}

#[test]
fn progress_id_cancels_the_running_batch_and_commits_just_its_completed_prefix() {
    use tauri::Listener;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let app = fixture_app(root, 2, false, |_| {});
    let state = app.state::<Arc<AppState>>();
    let library = state.library().unwrap();
    let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let events = seen.clone();
    app.listen_any("relocate:progress", move |event| {
        events
            .lock()
            .push(serde_json::from_str::<serde_json::Value>(event.payload()).unwrap());
    });
    let active = Run::start();
    let mut walks = Walks::reporting(app.handle().clone(), &active, 2);
    let wanted: Vec<_> = (0..2)
        .map(|at| {
            let name = format!("track{at:03}.mp3");
            Wanted {
                id: track_id(at),
                path: root.join(&name).display().to_string(),
                name,
                file_id: 0,
            }
        })
        .collect();
    let moved = root.join("moved");
    touch(&moved.join("track000.mp3"));
    let pending = plan(
        &wanted,
        &[moved],
        &mut walks,
        |item| {
            if item.id == track_id(1) {
                let id = seen.lock()[0]["id"].as_str().unwrap().to_owned();
                cancel_auto_relocate(&id);
            }
            None
        },
        |_| false,
    );
    let outcome = batch_result(&mut walks, 2);
    let saved = finish(app.handle(), &state, &library, None, pending, outcome).unwrap();
    assert!(saved.cancelled);
    assert_eq!(
        (saved.relocated, saved.unsearched, saved.unresolved),
        (1, 1, 0)
    );
    assert!(seen
        .lock()
        .iter()
        .any(|e| e["path"] == wanted[0].path && e["total"] == 2));
    assert_eq!(seen.lock().last().unwrap()["saving"], true);
    assert_eq!(page(&app).total, 1);
    run(undo_edit(app.handle().clone(), app.state())).unwrap();
    assert_eq!(page(&app).total, 2);
}

#[test]
fn duplicate_report_limits_displayed_paths_without_losing_the_total() {
    let dir = tempfile::tempdir().unwrap();
    let app = fixture_app(dir.path(), 1, false, |_| {});
    let state = app.state::<Arc<AppState>>();
    let mut plan = Plan::default();
    for n in 0..=IN_COLLECTION_LISTED {
        plan.in_collection.push(dir.path().join(format!("{n}.mp3")));
    }
    plan.in_collection.push(dir.path().join("0.mp3"));
    let report = finish(
        app.handle(),
        &state,
        &state.library().unwrap(),
        None,
        plan,
        RelocateReportDto::default(),
    )
    .unwrap();
    assert_eq!(report.in_collection_total, 1001);
    assert_eq!(report.in_collection.len(), 1000);
    assert!(report.in_collection[999].ends_with("999.mp3"));
    assert_eq!(report.relocated, 0);
    assert_eq!(state.writer_opens(), 0);
}

#[test]
fn a_destination_lost_after_planning_cannot_authorize_a_lower_priority_match() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let app = fixture_app(root, 2, false, |_| {});
    let library = app.state::<Arc<AppState>>().library().unwrap();
    let priority = root.join("priority");
    let other = root.join("other");
    let a = other.join("track000.mp3");
    touch(&a);
    touch(&other.join("track001.mp3"));
    touch(&priority.join("track001.mp3"));
    let wanted = (0..2)
        .map(|i| Wanted {
            id: track_id(i),
            path: root.join(format!("track{i:03}.mp3")).display().to_string(),
            name: format!("track{i:03}.mp3"),
            file_id: 0,
        })
        .collect::<Vec<_>>();
    let mut walks = Walks::new();
    let pending = plan(
        &wanted,
        &[priority.clone(), other.clone()],
        &mut walks,
        |_| None,
        |_| false,
    );
    assert_eq!(pending.moves[1].1, other.join("track001.mp3"));
    fs::remove_file(a).unwrap();
    let state = app.state::<Arc<AppState>>();
    let report = finish(
        app.handle(),
        &state,
        &library,
        None,
        pending,
        batch_result(&mut walks, 2),
    )
    .unwrap();
    assert_eq!(report.relocated, 0);
    let remaining = page(&app);
    assert_eq!(remaining.total, 2);
    assert_eq!(
        auto(&app, &[&priority, &other], remaining.snapshot).relocated,
        1
    );
    assert_eq!(
        link_of(&app, &track_id(1)).0,
        Some(rbl_db::write::rekordbox_folder_path(
            &priority.join("track001.mp3").to_string_lossy()
        ))
    );
}

#[test]
fn a_rejected_middle_match_cannot_hide_the_previous_folders_recording() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let app = fixture_app(root, 3, false, |_| {});
    let state = app.state::<Arc<AppState>>();
    let library = state.library().unwrap();
    let priority = root.join("priority");
    let accepted = root.join("accepted");
    let rejected = root.join("rejected");
    let middle = rejected.join("track001.mp3");
    touch(&accepted.join("track000.mp3"));
    touch(&middle);
    touch(&accepted.join("track002.mp3"));
    touch(&priority.join("track002.mp3"));
    let wanted = (0..3)
        .map(|i| Wanted {
            id: track_id(i),
            path: root.join(format!("track{i:03}.mp3")).display().to_string(),
            name: format!("track{i:03}.mp3"),
            file_id: 0,
        })
        .collect::<Vec<_>>();
    let mut walks = Walks::new();
    let pending = plan(
        &wanted,
        &[priority.clone(), accepted, rejected],
        &mut walks,
        |_| None,
        |_| false,
    );
    assert_eq!(pending.moves[2].1, priority.join("track002.mp3"));
    fs::remove_file(middle).unwrap();
    let report = finish(
        app.handle(),
        &state,
        &library,
        None,
        pending,
        batch_result(&mut walks, 3),
    )
    .unwrap();
    assert_eq!(report.relocated, 1);
    assert_eq!(page(&app).total, 2);
}

#[test]
fn cancellation_before_file_checks_keeps_the_unsearched_count() {
    let dir = tempfile::tempdir().unwrap();
    let app = fixture_app(dir.path(), 2, false, |_| {});
    let state = app.state::<Arc<AppState>>();
    let library = state.library().unwrap();
    let snapshot = page(&app).snapshot;
    let active = Run::start();
    let mut walks = Walks::reporting(app.handle().clone(), &active, 2);
    cancel_auto_relocate(&active.id);
    let (rows, total) = search_rows(&state, &library, None, Some(&snapshot), &mut walks).unwrap();
    assert_eq!(rows, [] as [u32; 0]);
    let report = finish(
        app.handle(),
        &state,
        &library,
        Some(&snapshot),
        Plan::default(),
        batch_result(&mut walks, total),
    )
    .unwrap();
    assert!(report.cancelled);
    assert_eq!(report.unsearched, 2);
    assert_eq!(state.writer_opens(), 0);
}
