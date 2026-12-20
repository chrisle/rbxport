//! SQLite's regenerable WAL index must not look like an external data edit.
#![allow(
    clippy::pedantic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic
)]

mod common;
use rbl_export::{ExportOptions, Manifest, SourcePlaylist, SourceTrack, SyncSource};
use std::path::Path;

fn lists(name: &str) -> Vec<SourcePlaylist> {
    vec![SourcePlaylist {
        id: 10,
        name: name.into(),
        track_indices: vec![0],
        ..Default::default()
    }]
}
fn sync(
    root: &Path,
    tracks: &[SourceTrack],
    name: &str,
    progress: &mut dyn FnMut(&rbl_export::ExportProgress),
) -> rbl_export::Result<rbl_export::ExportReport> {
    rbl_export::export_with_options(
        root,
        tracks,
        &lists(name),
        &[],
        &ExportOptions {
            sync: Some(&SyncSource {
                db_id: 123,
                ..Default::default()
            }),
            ..Default::default()
        },
        progress,
    )
}
fn tracks(source: &Path) -> Vec<SourceTrack> {
    let path = source.join("generated.mp3");
    std::fs::write(&path, vec![7; 128]).unwrap();
    vec![SourceTrack {
        id: 1,
        source_path: path,
        title: "Generated".into(),
        analysis: vec![(
            "DAT".into(),
            rbl_anlz::AnlzBuilder::new().path("/generated.mp3").finish(),
        )],
        ..Default::default()
    }]
}
fn db(root: &Path) -> std::path::PathBuf {
    root.join("PIONEER/rekordbox/exportLibrary.db")
}
fn sidecar(root: &Path, suffix: &str) -> std::path::PathBuf {
    root.join(format!("PIONEER/rekordbox/exportLibrary.db{suffix}"))
}
fn wal_snapshot(root: &Path, missing_shm: bool) {
    let c = rbl_onelibrary::playlists::open_read_write(&db(root)).unwrap();
    let mode: String = c
        .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    c.execute("UPDATE property SET deviceName='Generated WAL'", [])
        .unwrap();
    // Capture a committed generated WAL generation while its owner is open,
    // then restore that snapshot after close, as after an unclean shutdown.
    let images: Vec<_> = ["", "-wal", "-shm"]
        .map(|suffix| {
            let path = sidecar(root, suffix);
            let bytes = std::fs::read(&path).unwrap();
            (path, bytes)
        })
        .into();
    assert!(!images[1].1.is_empty());
    drop(c);
    for (path, bytes) in images {
        std::fs::write(path, bytes).unwrap();
    }
    if missing_shm {
        std::fs::remove_file(sidecar(root, "-shm")).unwrap();
    }
}
fn accepts_wal_reader(missing_shm: bool) {
    let source = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let tracks = tracks(source.path());
    sync(usb.path(), &tracks, "Before", &mut |_| {}).unwrap();
    let old_receipt = Manifest::load(usb.path()).unwrap();
    assert!(old_receipt
        .generation
        .as_ref()
        .unwrap()
        .databases
        .contains_key("PIONEER/rekordbox/exportLibrary.db-shm"));
    wal_snapshot(usb.path(), missing_shm);
    let main_before = std::fs::read(db(usb.path())).unwrap();
    let wal_before = std::fs::read(sidecar(usb.path(), "-wal")).unwrap();
    let mut publishing = false;
    let report = sync(usb.path(), &tracks, "After", &mut |p| {
        if p.stage == "publishing" {
            publishing = true;
            assert_eq!(std::fs::read(db(usb.path())).unwrap(), main_before);
            assert_eq!(
                std::fs::read(sidecar(usb.path(), "-wal")).unwrap(),
                wal_before
            );
        }
    })
    .unwrap();
    assert!(publishing && report.verified);
    assert_eq!(report.bytes_copied, 0);
    for suffix in ["-wal", "-shm"] {
        assert!(!sidecar(usb.path(), suffix).exists());
    }
    let read = rbl_onelibrary::ExportLibrary::open_read_only(&db(usb.path())).unwrap();
    let name: String = read
        .connection()
        .query_row("SELECT deviceName FROM property", [], |r| r.get(0))
        .unwrap();
    assert_eq!(name, "Generated WAL");
    drop(read);
    let snapshot = rbl_export::snapshot::Snapshot::read(usb.path()).unwrap();
    assert_eq!(snapshot.one.as_ref().unwrap().playlists[0].name, "After");
    assert_eq!(snapshot.legacy.as_ref().unwrap().playlists[0].name, "After");
    assert!(rbl_export::verify(usb.path()).unwrap().is_ok());
    let receipt = Manifest::load(usb.path()).unwrap();
    assert!(receipt
        .generation
        .as_ref()
        .unwrap()
        .databases
        .contains_key("PIONEER/rekordbox/exportLibrary.db-shm"));
    assert!(
        sync(usb.path(), &tracks, "After", &mut |_| {})
            .unwrap()
            .up_to_date
    );
}
#[test]
fn a_present_wal_index_can_be_refreshed_by_our_reader() {
    accepts_wal_reader(false);
}
#[test]
fn an_absent_wal_index_can_be_rebuilt_by_our_reader() {
    accepts_wal_reader(true);
}

#[test]
fn real_source_and_database_edits_still_refuse_before_publication() {
    for kind in ["source", "database", "wal", "analysis"] {
        let log = tempfile::NamedTempFile::new().unwrap();
        let writer_log = log.reopen().unwrap();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_max_level(tracing::Level::WARN)
            .with_writer(move || writer_log.try_clone().unwrap())
            .finish();
        let _capture = tracing::subscriber::set_default(subscriber);
        let source = tempfile::tempdir().unwrap();
        let usb = common::stick();
        let tracks = tracks(source.path());
        sync(usb.path(), &tracks, "Before", &mut |_| {}).unwrap();
        if kind == "analysis" {
            // A supported older receipt lacks generation output stamps. With
            // current stamps the earlier exported-media guard owns this edit.
            let mut receipt = Manifest::load(usb.path()).unwrap();
            receipt.generation = None;
            receipt.save(usb.path()).unwrap();
        }
        let pdb = usb.path().join("PIONEER/rekordbox/export.pdb");
        let original = std::fs::read(&pdb).unwrap();
        // Keep a real WAL writer alive only in the WAL control. Its next
        // committed update changes WAL data while leaving the main DB alone.
        let writer = (kind == "wal").then(|| {
            let c = rbl_onelibrary::playlists::open_read_write(&db(usb.path())).unwrap();
            let _: String = c
                .query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))
                .unwrap();
            c.execute("UPDATE property SET deviceName='Before staging'", [])
                .unwrap();
            c
        });
        let analysis = rbl_export::snapshot::Snapshot::read(usb.path())
            .unwrap()
            .legacy
            .unwrap()
            .tracks[0]
            .analysis
            .clone();
        let mut changed = false;
        let mut published = false;
        let result = sync(usb.path(), &tracks, "After", &mut |p| {
            if p.stage == "publishing" {
                published = true;
            }
            if p.stage != "database" || changed {
                return;
            }
            changed = true;
            match kind {
                "analysis" => {
                    std::fs::File::open(usb.path().join(analysis.trim_start_matches('/')))
                        .unwrap()
                        .set_times(std::fs::FileTimes::new().set_modified(
                            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(5),
                        ))
                        .unwrap()
                }
                "source" => std::fs::write(&tracks[0].source_path, b"new source bytes").unwrap(),
                "database" => {
                    let c = rbl_onelibrary::playlists::open_read_write(&db(usb.path())).unwrap();
                    c.execute(
                        "UPDATE property SET deviceName='Concurrent database edit'",
                        [],
                    )
                    .unwrap();
                }
                "wal" => {
                    writer
                        .as_ref()
                        .unwrap()
                        .execute("UPDATE property SET deviceName='Concurrent WAL edit'", [])
                        .unwrap();
                }
                _ => unreachable!(),
            }
        });
        assert!(changed && !published, "{kind}");
        assert_eq!(
            result.unwrap_err().to_string(),
            "USB sync conflict: The device changed during sync. Close other writers and retry.",
            "{kind}"
        );
        let logged = std::fs::read_to_string(log.path()).unwrap();
        let events: Vec<_> = logged
            .lines()
            .filter(|line| line.contains("USB sync input changed"))
            .collect();
        assert_eq!(events.len(), 1, "{kind}: {logged}");
        let role = if kind == "wal" || kind == "database" {
            "databases"
        } else {
            kind
        };
        assert!(
            events[0].ends_with(&format!("input_role=\"{role}\"")),
            "{logged}"
        );
        assert!(!events[0].contains(&usb.path().to_string_lossy().to_string()));
        assert!(!events[0].contains(&source.path().to_string_lossy().to_string()));
        assert_eq!(std::fs::read(pdb).unwrap(), original, "{kind}");
        if let Some(c) = writer {
            let name: String = c
                .query_row("SELECT deviceName FROM property", [], |r| r.get(0))
                .unwrap();
            assert_eq!(name, "Concurrent WAL edit");
        }
    }
}

/// rekordbox 7.3 leaves a migrated OneLibrary in WAL mode with no sidecars
/// after a clean quit [OBS, phase 14]. Staging used to open it in place to
/// carry cues, which made SQLite create `-wal` and `-shm` on the stick even
/// when the export was later refused.
#[test]
fn staging_never_creates_wal_sidecars_on_a_checkpointed_wal_catalog() {
    let source = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let tracks = tracks(source.path());
    sync(usb.path(), &tracks, "Before", &mut |_| {}).unwrap();
    {
        let c = rbl_onelibrary::playlists::open_read_write(&db(usb.path())).unwrap();
        let mode: String = c.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0)).unwrap();
        assert_eq!(mode, "wal");
        c.execute("UPDATE property SET deviceName='Checkpointed'", []).unwrap();
    }
    for suffix in ["-wal", "-shm"] {
        assert!(!sidecar(usb.path(), suffix).exists(), "closing the writer checkpoints {suffix}");
    }
    let main_before = std::fs::read(db(usb.path())).unwrap();
    let mut publishing = false;
    let report = sync(usb.path(), &tracks, "After", &mut |p| {
        if p.stage == "publishing" {
            publishing = true;
            assert_eq!(std::fs::read(db(usb.path())).unwrap(), main_before);
            for suffix in ["-wal", "-shm"] {
                assert!(!sidecar(usb.path(), suffix).exists(), "staging created {suffix} on the device");
            }
        }
    })
    .unwrap();
    assert!(publishing && report.verified);
}

/// The publication record of the sync writing to `root`, each entry with the
/// path it publishes, in the order the sync applies them. The journal keeps
/// it until the stick has verified, so it is read while the sync reports
/// `finalizing`.
fn publication_record(root: &Path) -> Vec<(std::path::PathBuf, serde_json::Value)> {
    let record = root.join(".rbxport-publication/publication.json");
    let entries: Vec<serde_json::Value> = serde_json::from_slice(&std::fs::read(record).unwrap()).unwrap();
    entries.into_iter().map(|entry| (entry["path"].as_str().unwrap().into(), entry)).collect()
}

/// SQLite applies a WAL to whatever database file sits beside it. A sync
/// that stopped after publishing the new database, with the stick's old WAL
/// still in place, would leave the old pages to be replayed into it.
#[test]
fn the_old_wal_and_index_are_removed_before_the_new_database_is_published() {
    let source = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let tracks = tracks(source.path());
    sync(usb.path(), &tracks, "Before", &mut |_| {}).unwrap();
    wal_snapshot(usb.path(), false);
    let mut record = Vec::new();
    let report = sync(usb.path(), &tracks, "After", &mut |p| {
        if p.stage == "finalizing" {
            record = publication_record(usb.path());
        }
    })
    .unwrap();
    assert!(report.verified);
    let at = |suffix: &str| {
        let path = Path::new("PIONEER/rekordbox").join(format!("exportLibrary.db{suffix}"));
        record.iter().position(|(published, _)| *published == path).unwrap()
    };
    for suffix in ["-wal", "-shm"] {
        let (_, entry) = &record[at(suffix)];
        assert!(entry["present"] == false && entry["had_target"] == true, "{suffix} removes the stick's file: {entry}");
        assert!(at(suffix) < at(""), "{suffix} must be removed before the new database is published: {record:?}");
    }
}

/// Apart from the WAL and its index, the publication keeps its order: the
/// rollback-journal guards, then path order. A track relocated to another
/// folder gives the record more than the catalogs to order.
#[test]
fn the_rest_of_the_publication_keeps_path_order() {
    let source = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let mut tracks = tracks(source.path());
    sync(usb.path(), &tracks, "Before", &mut |_| {}).unwrap();
    wal_snapshot(usb.path(), false);
    // A new artist moves the track's file to another folder on the stick.
    tracks[0].artist = "Generated Artist".into();
    let (mut record, mut moves) = (Vec::new(), Vec::new());
    let report = sync(usb.path(), &tracks, "After", &mut |p| {
        if p.stage == "finalizing" {
            record = publication_record(usb.path());
            let staged = std::fs::read(usb.path().join(".rbxport-publication/.moves.json")).unwrap();
            moves = serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(&staged)
                .unwrap()
                .into_iter()
                .collect();
        }
    })
    .unwrap();
    assert!(report.verified);
    let [(relocated, _)] = moves.as_slice() else { panic!("one relocation: {moves:?}") };
    assert!(record.iter().any(|(path, _)| path == Path::new(relocated)), "{record:?}");
    let paths: Vec<&Path> = record
        .iter()
        .map(|(path, _)| path.as_path())
        .filter(|path| !path.to_string_lossy().ends_with("-wal") && !path.to_string_lossy().ends_with("-shm"))
        .collect();
    let guards = paths.iter().take_while(|path| path.extension().is_some_and(|e| e == "db-journal")).count();
    assert_eq!(guards, 2, "{paths:?}");
    assert!(paths[guards..].is_sorted(), "{paths:?}");
}

/// A copy of `from` in `to`, each file keeping its modified time, as the
/// stick holds it at that moment.
fn copy_tree(from: &Path, to: &Path) {
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            std::fs::create_dir_all(&target).unwrap();
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
            let modified = entry.metadata().unwrap().modified().unwrap();
            let file = std::fs::File::options().write(true).open(&target).unwrap();
            file.set_times(std::fs::FileTimes::new().set_modified(modified)).unwrap();
        }
    }
}

/// Takes a stick whose publication was applied whole back to where a stop
/// after the first `applied` entries of its record leaves it: each later
/// entry's new file back in the journal, and the stick's own file back from
/// `.previous`.
fn stopped_after(root: &Path, applied: usize) {
    let journal = root.join(".rbxport-publication");
    assert!(!journal.join(".moves.json").exists(), "no relocation to take back");
    for (path, entry) in publication_record(root)[applied..].iter().rev() {
        let (target, previous) = (root.join(path), journal.join(".previous").join(path));
        if entry["present"] == true {
            std::fs::create_dir_all(journal.join(path).parent().unwrap()).unwrap();
            std::fs::rename(&target, journal.join(path)).unwrap();
        }
        if previous.exists() {
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::rename(&previous, &target).unwrap();
        }
    }
}

/// The catalog's device name and playlist, once its integrity check passes.
fn whole_catalog(root: &Path) -> (String, String) {
    let read = rbl_onelibrary::ExportLibrary::open_read_only(&db(root)).expect("the catalog opens");
    let check: String = read.connection().query_row("PRAGMA integrity_check", [], |r| r.get(0)).unwrap();
    assert_eq!(check, "ok");
    let name: String = read.connection().query_row("SELECT deviceName FROM property", [], |r| r.get(0)).unwrap();
    drop(read);
    let snapshot = rbl_export::snapshot::Snapshot::read(root).unwrap();
    (name, snapshot.one.as_ref().unwrap().playlists[0].name.clone())
}

/// A sync stopped anywhere around the catalog, its WAL and its index (power
/// lost, stick pulled) is recovered to a whole catalog: replayed by the next
/// sync, rolled back, or settled after rekordbox opened the stick, rewrote
/// the catalog and quit cleanly, leaving no WAL of its own. The stick's
/// earlier WAL is never replayed into a catalog it does not belong to.
#[test]
fn every_stop_around_the_catalog_and_its_wal_recovers_to_a_whole_catalog() {
    let source = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let tracks = tracks(source.path());
    sync(usb.path(), &tracks, "Before", &mut |_| {}).unwrap();
    wal_snapshot(usb.path(), false);
    let published = tempfile::tempdir().unwrap();
    sync(usb.path(), &tracks, "After", &mut |p| {
        if p.stage == "finalizing" && !published.path().join(".rbxport-publication").exists() {
            copy_tree(usb.path(), published.path());
        }
    })
    .unwrap();
    let record = publication_record(published.path());
    let at = |suffix: &str| {
        let path = Path::new("PIONEER/rekordbox").join(format!("exportLibrary.db{suffix}"));
        record.iter().position(|(published, _)| *published == path).unwrap()
    };
    let family = [at("-wal"), at("-shm"), at("")];
    let (first, last) = (*family.iter().min().unwrap(), *family.iter().max().unwrap());
    for applied in first..=last + 1 {
        for recovery in ["replay", "rollback", "rewritten"] {
            let stick = tempfile::tempdir().unwrap();
            copy_tree(published.path(), stick.path());
            stopped_after(stick.path(), applied);
            let case = format!("{recovery} after {applied} of {} entries ({family:?})", record.len());
            match recovery {
                "replay" => rbl_export::recover(stick.path()).expect(&case),
                "rollback" => rbl_core::durable::Publication::rollback_pending(stick.path(), ".rbxport-publication").expect(&case),
                _ => {
                    let c = rbl_onelibrary::playlists::open_read_write(&db(stick.path())).expect(&case);
                    c.execute("UPDATE property SET deviceName='Rewritten'", []).expect(&case);
                    drop(c);
                    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(10);
                    let file = std::fs::File::options().write(true).open(db(stick.path())).unwrap();
                    file.set_times(std::fs::FileTimes::new().set_modified(later)).unwrap();
                    rbl_export::recover(stick.path()).expect(&case);
                }
            }
            assert!(!stick.path().join(".rbxport-publication").exists(), "{case}: recovered");
            let expected = match recovery {
                "replay" => ("Generated WAL", "After"),
                "rollback" => ("Generated WAL", "Before"),
                _ => ("Rewritten", if applied > at("") { "After" } else { "Before" }),
            };
            let (name, playlist) = whole_catalog(stick.path());
            assert_eq!((name.as_str(), playlist.as_str()), expected, "{case}");
        }
    }
}

/// A rollback stopped after it put the stick's catalog back and before its
/// WAL and index (power lost, stick pulled), resumed by the next sync. When
/// rekordbox opened the stick in between, rewrote that catalog and quit
/// cleanly, leaving no WAL of its own, the stick's earlier WAL is not put
/// back beside the rewritten catalog.
#[test]
fn a_rollback_stopped_between_the_catalog_and_its_wal_recovers_to_a_whole_catalog() {
    use rbl_core::durable::{Publication, RecoveryPoint};
    let source = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let tracks = tracks(source.path());
    sync(usb.path(), &tracks, "Before", &mut |_| {}).unwrap();
    wal_snapshot(usb.path(), false);
    let published = tempfile::tempdir().unwrap();
    sync(usb.path(), &tracks, "After", &mut |p| {
        if p.stage == "finalizing" && !published.path().join(".rbxport-publication").exists() {
            copy_tree(usb.path(), published.path());
        }
    })
    .unwrap();
    let shm = Path::new("PIONEER/rekordbox/exportLibrary.db-shm");
    for resumed in ["unchanged", "rewritten"] {
        let stick = tempfile::tempdir().unwrap();
        copy_tree(published.path(), stick.path());
        // The rollback of a sync that did not verify, stopped as it reaches
        // the index: it walks the record backwards, and the catalog comes
        // after its WAL and index there.
        std::fs::write(stick.path().join(".rbxport-publication/.rollback"), b"1").unwrap();
        let stopped = Publication::recover_with(stick.path(), ".rbxport-publication", |pending| {
            pending.restore_previous(&mut |path, point| {
                if path == shm && point == RecoveryPoint::Before {
                    return Err(std::io::Error::other("stopped"));
                }
                Ok(())
            })?;
            Ok(true)
        });
        assert_eq!(stopped.unwrap_err().to_string(), "stopped", "{resumed}");
        for suffix in ["-wal", "-shm"] {
            assert!(!sidecar(stick.path(), suffix).exists(), "{resumed}: stopped before {suffix} was put back");
        }
        if resumed == "rewritten" {
            let c = rbl_onelibrary::playlists::open_read_write(&db(stick.path())).unwrap();
            c.execute("UPDATE property SET deviceName='Rewritten'", []).unwrap();
            drop(c);
            assert!(!sidecar(stick.path(), "-wal").exists(), "the other writer quit cleanly");
            let later = std::time::SystemTime::now() + std::time::Duration::from_secs(10);
            let file = std::fs::File::options().write(true).open(db(stick.path())).unwrap();
            file.set_times(std::fs::FileTimes::new().set_modified(later)).unwrap();
        }
        rbl_export::recover(stick.path()).expect(resumed);
        assert!(!stick.path().join(".rbxport-publication").exists(), "{resumed}: recovered");
        let expected = if resumed == "rewritten" { ("Rewritten", "Before") } else { ("Generated WAL", "Before") };
        let (name, playlist) = whole_catalog(stick.path());
        assert_eq!((name.as_str(), playlist.as_str()), expected, "{resumed}");
    }
}
