#![allow(clippy::unwrap_used)]
use std::path::PathBuf;
use crate::{state::AppState, grid::GridEditor, usb_import::{ImportReport, import}};

struct Fixture {
    _dir: tempfile::TempDir,
    usb: PathBuf,
    state: AppState,
    tracks: Vec<rbl_export::SourceTrack>,
    sync: rbl_export::SyncSource,
}
impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let location = rbl_db::fixture::build(dir.path(), rbl_db::fixture::Shape { tracks: 3, playlists: 0, history_sessions: 0, ..Default::default() }).unwrap();
        let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadWrite).unwrap();
        let mut tracks = Vec::new();
        for index in 0..3 {
            let id = rbl_db::fixture::track_id(index);
            let path = dir.path().join(format!("{index}.mp3"));
            std::fs::write(&path, [0; 2048]).unwrap();
            db.connection().execute("UPDATE djmdContent SET FolderPath=?1, Rating=2 WHERE ID=?2", rusqlite::params![path.to_string_lossy(), id]).unwrap();
            tracks.push(rbl_export::SourceTrack { id: id.parse().unwrap(), source_path: path, title: format!("Track {index}"), rating: 2,
                analysis: vec![("DAT".into(), rbl_anlz::AnlzBuilder::new().path("/x.mp3").finish())], ..Default::default() });
        }
        let sync = rbl_export::SyncSource { db_id: rbl_db::export_info::db_id(db.connection()).unwrap(), ..Default::default() };
        let (library, _) = rbl_index::load(&db).unwrap();
        let state = AppState::with_backups(dir.path().join("backups"));
        state.set_library(library, false, db.schema().db_version, 0, location);
        drop(db);
        let usb = dir.path().join("usb");
        rbl_export::export_full(&usb, &tracks, &[], &[], None, Some(&sync), &mut |_| {}).unwrap();
        Self { _dir: dir, usb, state, tracks, sync }
    }
    fn import(&self) -> Result<ImportReport, crate::AppError> {
        self.import_choices(false, false, false)
    }
    fn import_choices(&self, cues: bool, history: bool, settings: bool) -> Result<ImportReport, crate::AppError> {
        import(&self.state, &GridEditor::at(self.state.backup_dir()), &self.usb, cues, history, settings, true)
    }
    fn ratings(&self) -> Vec<(u8, i64)> {
        (0..3).map(|index| self.desktop(index)).collect()
    }
    /// Device edits that replace the library's stars on tracks 0 and 1.
    fn device_edits(&self) {
        self.one("UPDATE content SET rating=5 WHERE content_id IN (1,2)");
        self.legacy(1, 5);
        self.legacy(2, 5);
    }
    fn stash(&self) -> PathBuf {
        crate::usb_import::settings_stash(self.state.backup_dir())
    }
    fn one(&self, sql: &str) {
        let db = rusqlite::Connection::open(self.usb.join("PIONEER/rekordbox/exportLibrary.db")).unwrap();
        db.pragma_update(None, "cipher", "sqlcipher").unwrap();
        db.pragma_update(None, "legacy", 4).unwrap();
        db.pragma_update(None, "key", rbl_onelibrary::key::passphrase().unwrap()).unwrap();
        db.execute_batch(sql).unwrap();
    }
    fn legacy(&self, id: u32, rating: u8) {
        let path = self.usb.join("PIONEER/rekordbox/export.pdb");
        let mut bytes = std::fs::read(&path).unwrap();
        let pdb = rbl_pdb::Pdb::parse(&bytes).unwrap();
        let row = pdb.rows(pdb.table(rbl_pdb::PageType::Tracks).unwrap()).into_iter().find(|row| pdb.u4_at(*row, 0x48) == id).unwrap();
        bytes[row.offset + 0x59] = rating;
        std::fs::write(path, bytes).unwrap();
    }
    fn desktop(&self, index: usize) -> (u8, i64) {
        self.state.read_db(|db| Ok(db.connection().query_row("SELECT Rating, rb_local_usn FROM djmdContent WHERE ID=?1", [rbl_db::fixture::track_id(index)], |row| Ok((row.get(0)?, row.get(1)?)))?)).unwrap()
    }
    fn rate(&self, index: usize, stars: u8) {
        self.state.write(|writer| writer.set_rating(&rbl_db::fixture::track_id(index), stars)).unwrap();
    }
}

#[test]
fn imports_either_format_clears_ratings_and_reexports_both_without_repeat_writes() {
    let mut fixture = Fixture::new();
    fixture.rate(0, 4); // A simultaneous desktop edit loses to the device.
    fixture.rate(2, 5); // An unchanged device must preserve a desktop-only edit.
    let untouched = fixture.desktop(2);
    fixture.one("UPDATE content SET rating=0 WHERE content_id=1");
    fixture.legacy(2, 3);
    let report = fixture.import().unwrap();
    assert_eq!((report.ratings, report.tracks, report.histories, report.settings), (2, 0, 0, 0));
    assert_eq!(report.changed, Vec::<String>::new());
    assert!(report.warnings.iter().any(|warning| warning.contains("replaced 1")));
    assert_eq!(fixture.desktop(0).0, 0);
    assert_eq!(fixture.desktop(1).0, 3);
    assert_eq!(fixture.desktop(2), untouched);
    let stamps: Vec<_> = (0..3).map(|index| fixture.desktop(index)).collect();
    assert_eq!(fixture.import().unwrap().ratings, 0);
    assert_eq!((0..3).map(|index| fixture.desktop(index)).collect::<Vec<_>>(), stamps);
    for index in 0..3 { fixture.tracks[index].rating = fixture.desktop(index).0; }
    rbl_export::export_full(&fixture.usb, &fixture.tracks, &[], &[], None, Some(&fixture.sync), &mut |_| {}).unwrap();
    let snapshot = rbl_export::snapshot::Snapshot::read(&fixture.usb).unwrap();
    assert_eq!(snapshot.one, snapshot.legacy);
    assert_eq!(snapshot.one.unwrap().tracks.iter().map(|track| track.rating).collect::<Vec<_>>(), vec![0, 3, 5]);
    assert_eq!(fixture.import().unwrap().ratings, 0);
}

#[test]
fn imports_legacy_only_and_deduplicates_matching_edits() {
    let fixture = Fixture::new();
    fixture.one("UPDATE content SET rating=5 WHERE content_id=1");
    fixture.legacy(1, 5);
    assert_eq!(fixture.import().unwrap().ratings, 1);
    std::fs::remove_file(fixture.usb.join("PIONEER/rekordbox/exportLibrary.db")).unwrap();
    fixture.legacy(2, 0);
    assert_eq!(fixture.import().unwrap().ratings, 1);
    assert_eq!(fixture.desktop(1).0, 0);
}

#[test]
fn imports_onelibrary_only_without_a_legacy_database() {
    let fixture = Fixture::new();
    std::fs::remove_file(fixture.usb.join("PIONEER/rekordbox/export.pdb")).unwrap();
    fixture.one("UPDATE content SET rating=5 WHERE content_id=1");
    assert_eq!(fixture.import().unwrap().ratings, 1);
    assert_eq!(fixture.desktop(0).0, 5);
    assert_eq!(fixture.import().unwrap().ratings, 0);
}

#[test]
fn conflicting_device_edits_and_invalid_stars_fail_before_any_rating_writes() {
    let fixture = Fixture::new();
    let before: Vec<_> = (0..3).map(|index| fixture.desktop(index)).collect();
    fixture.one("UPDATE content SET rating=5 WHERE content_id IN (1,2)");
    fixture.legacy(2, 4);
    assert!(fixture.import().unwrap_err().message.contains("disagree"));
    assert_eq!((0..3).map(|index| fixture.desktop(index)).collect::<Vec<_>>(), before);
    // OneLibrary's old 51 scale (v1.6.0 and earlier) reads as stars, so 255 is
    // five stars, not an invalid rating: only the disagreement remains.
    fixture.one("UPDATE content SET rating=255 WHERE content_id=1");
    assert!(fixture.import().unwrap_err().message.contains("disagree"));
    // export.pdb's rating byte is read raw, so it can still hold an invalid value.
    fixture.legacy(1, 7);
    assert!(fixture.import().unwrap_err().message.contains("invalid rating"));
    assert_eq!((0..3).map(|index| fixture.desktop(index)).collect::<Vec<_>>(), before);
}

/// A USB written by v1.6.0 or earlier holds `OneLibrary` ratings as stars x 51
/// (#347). Rating import must read them as the same stars, so SYNC with
/// automatic rating import on goes ahead and rewrites them.
#[test]
fn an_old_scaled_onelibrary_imports_as_unchanged_stars() {
    let fixture = Fixture::new();
    let before: Vec<_> = (0..3).map(|index| fixture.desktop(index)).collect();
    fixture.one("UPDATE content SET rating=rating*51");
    let report = fixture.import().unwrap();
    assert_eq!((report.ratings, report.skipped), (0, 0));
    assert_eq!((0..3).map(|index| fixture.desktop(index)).collect::<Vec<_>>(), before);
}

#[test]
fn missing_baselines_and_foreign_manifests_warn_without_writing() {
    let fixture = Fixture::new();
    fixture.one("UPDATE content SET rating=5 WHERE content_id=1");
    let mut manifest = rbl_export::Manifest::load(&fixture.usb).unwrap();
    manifest.db_id = fixture.sync.db_id + 1;
    manifest.save(&fixture.usb).unwrap();
    let report = fixture.import().unwrap();
    assert_eq!(report.ratings, 0);
    assert_eq!(report.warnings.len(), 1);
    manifest.db_id = fixture.sync.db_id;
    manifest.baseline = None;
    manifest.save(&fixture.usb).unwrap();
    assert_eq!(fixture.import().unwrap().ratings, 0);
    std::fs::remove_file(rbl_export::Manifest::path(&fixture.usb)).unwrap();
    assert_eq!(fixture.import().unwrap().ratings, 0);
    assert_eq!(fixture.desktop(0).0, 2);
}

#[test]
fn rejects_reused_ids_and_unmatched_source_paths() {
    let fixture = Fixture::new();
    fixture.one("UPDATE content SET rating=255, masterContentId=999999 WHERE content_id=1; UPDATE content SET rating=4 WHERE content_id=2");
    let mut manifest = rbl_export::Manifest::load(&fixture.usb).unwrap();
    manifest.tracks[1].source = "/wrong/source.mp3".into();
    manifest.save(&fixture.usb).unwrap();
    let report = fixture.import().unwrap();
    assert_eq!((report.ratings, report.skipped), (0, 2));
    assert_eq!(fixture.desktop(0).0, 2);
    assert_eq!(fixture.desktop(1).0, 2);
}

#[test]
fn native_writer_refuses_an_unsupported_schema_even_without_device_changes() {
    let fixture = Fixture::new();
    let db = rbl_db::Library::open(fixture.state.location().unwrap(), rbl_db::OpenMode::ReadWrite).unwrap();
    db.connection().execute("ALTER TABLE djmdContent DROP COLUMN Rating", []).unwrap();
    drop(db);
    assert!(fixture.import().unwrap_err().message.contains("writes are disabled"));
}

#[test]
fn a_sync_without_import_changes_neither_the_library_nor_the_device_edit() {
    // #199: SYNC never imports. A device rating edit that Import has not
    // brought back stops the sync with a pointer to Import, as a device cue
    // edit does, so neither the library nor the device edit is overwritten.
    let fixture = Fixture::new();
    fixture.rate(0, 4);
    let library = fixture.desktop(0);
    fixture.one("UPDATE content SET rating=1 WHERE content_id=1");
    fixture.legacy(1, 1);
    let sync = |fixture: &Fixture| {
        let mut tracks = fixture.tracks.clone();
        for (index, track) in tracks.iter_mut().enumerate() { track.rating = fixture.desktop(index).0; }
        rbl_export::export_full(&fixture.usb, &tracks, &[], &[], None, Some(&fixture.sync), &mut |_| {})
    };
    let refused = sync(&fixture).unwrap_err().to_string();
    assert!(refused.contains("changed on the USB. Import its changes before syncing."), "{refused}");
    assert_eq!(fixture.desktop(0), library, "the refused sync wrote nothing to the library");
    let snapshot = rbl_export::snapshot::Snapshot::read(&fixture.usb).unwrap();
    assert_eq!(snapshot.legacy.as_ref().unwrap().tracks[0].rating, 1, "the device edit is still there to import");
    assert_eq!(snapshot.one.as_ref().unwrap().tracks[0].rating, 1);
    // Import brings it back (the device wins over the library edit), and the
    // sync after it goes through.
    let report = fixture.import().unwrap();
    assert_eq!(report.ratings, 1);
    assert!(report.warnings.iter().any(|warning| warning.contains("replaced 1")));
    assert_eq!(fixture.desktop(0).0, 1);
    sync(&fixture).unwrap();
    assert_eq!(fixture.import().unwrap().ratings, 0);
}

/// A player's settings file: 104-byte header, a 40-byte body, CRC-16/XMODEM.
fn my_setting(body_byte: u8) -> Vec<u8> {
    settings_bytes(body_byte, 104)
}

fn settings_bytes(body_byte: u8, checksum_start: usize) -> Vec<u8> {
    let mut bytes = vec![0u8; 104];
    bytes[0] = 96;
    bytes[100] = 40;
    bytes.extend([body_byte; 40]);
    let mut crc = 0u16;
    for byte in &bytes[checksum_start..] {
        crc ^= u16::from(*byte) << 8;
        for _ in 0..8 { crc = if crc & 0x8000 == 0 { crc << 1 } else { (crc << 1) ^ 0x1021 }; }
    }
    bytes.extend(crc.to_le_bytes());
    bytes.extend([0, 0]);
    bytes
}

/// #1229: an import that fails writes none of its ratings.
#[test]
fn ratings_are_one_transaction_a_failing_track_leaves_the_others_alone() {
    let fixture = Fixture::new();
    fixture.device_edits();
    let before = fixture.ratings();
    let db = rbl_db::Library::open(fixture.state.location().unwrap(), rbl_db::OpenMode::ReadWrite).unwrap();
    db.connection().execute_batch(&format!(
        "CREATE TRIGGER refuse_rating BEFORE UPDATE OF Rating ON djmdContent WHEN NEW.ID='{}' BEGIN SELECT RAISE(ABORT, 'refused'); END",
        rbl_db::fixture::track_id(1))).unwrap();
    drop(db);
    assert!(fixture.import().is_err());
    assert_eq!(fixture.ratings(), before);
}

#[test]
fn a_failed_cue_preflight_leaves_the_ratings_alone() {
    let fixture = Fixture::new();
    fixture.device_edits();
    let before = fixture.ratings();
    let mut corrupted = 0;
    let mut stack = vec![fixture.usb.join("PIONEER/USBANLZ")];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() { stack.push(path); } else if path.extension().is_some_and(|ext| ext == "DAT") {
                std::fs::write(path, b"not an analysis file").unwrap();
                corrupted += 1;
            }
        }
    }
    assert!(corrupted > 0);
    assert!(fixture.import_choices(true, false, false).is_err());
    assert_eq!(fixture.ratings(), before);
}

#[test]
fn an_invalid_second_settings_file_stores_no_settings_and_no_ratings() {
    let fixture = Fixture::new();
    fixture.device_edits();
    let before = fixture.ratings();
    std::fs::write(fixture.usb.join("PIONEER/MYSETTING.DAT"), my_setting(7)).unwrap();
    let mut invalid = my_setting(9);
    *invalid.last_mut().unwrap() ^= 0xff;
    invalid[104] ^= 0xff;
    std::fs::write(fixture.usb.join("PIONEER/MYSETTING2.DAT"), invalid).unwrap();
    let error = fixture.import_choices(false, false, true).unwrap_err();
    assert!(error.message.contains("MYSETTING2.DAT"), "{}", error.message);
    assert!(!fixture.stash().join("MYSETTING.DAT").exists());
    assert_eq!(fixture.ratings(), before);
}

#[test]
fn a_settings_write_that_fails_restores_the_stash_and_the_ratings() {
    let fixture = Fixture::new();
    fixture.device_edits();
    let before = fixture.ratings();
    std::fs::create_dir_all(fixture.stash()).unwrap();
    std::fs::write(fixture.stash().join("MYSETTING.DAT"), my_setting(1)).unwrap();
    std::fs::create_dir(fixture.stash().join("MYSETTING2.DAT")).unwrap();
    std::fs::write(fixture.usb.join("PIONEER/MYSETTING.DAT"), my_setting(7)).unwrap();
    std::fs::write(fixture.usb.join("PIONEER/MYSETTING2.DAT"), my_setting(8)).unwrap();
    assert!(fixture.import_choices(false, false, true).is_err());
    assert_eq!(std::fs::read(fixture.stash().join("MYSETTING.DAT")).unwrap(), my_setting(1));
    assert_eq!(fixture.ratings(), before);
}

#[test]
fn a_history_failure_after_the_ratings_were_written_puts_them_back() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    // The stick is the same at the first look and gone at the second.
    #[allow(clippy::unnecessary_wraps, reason = "the injected volume probe returns Option")]
    fn flickering(_: &std::path::Path) -> Option<String> {
        Some(if CALLS.fetch_add(1, Ordering::SeqCst) % 2 == 0 { "first" } else { "second" }.into())
    }
    let fixture = Fixture::new();
    fixture.device_edits();
    let before = fixture.ratings();
    let editor = GridEditor::at(fixture.state.backup_dir());
    let result = crate::usb_import::import_with_volume_probe(&fixture.state, &editor, &fixture.usb, false, true, false, true, flickering);
    assert!(result.is_err());
    assert!(CALLS.load(Ordering::SeqCst) > 0, "the failure came from the history step");
    // Putting the stars back is itself a write, so only the stars match.
    let stars = |ratings: Vec<(u8, i64)>| ratings.into_iter().map(|(stars, _)| stars).collect::<Vec<_>>();
    assert_eq!(stars(fixture.ratings()), stars(before));
}

// #1233: a failed import puts back its ratings and settings while it still
// holds the edit gate, the analysis-file guard and the stick's read lock, and
// only where they still hold what it wrote.

thread_local! {
    static PROBES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The stick looks the same at the first probe and another disk at the
/// second, which fails the history step after the ratings and settings were written.
#[allow(clippy::unnecessary_wraps, reason = "the injected volume probe returns Option")]
fn flickering(_: &std::path::Path) -> Option<String> {
    let n = PROBES.with(|probes| { probes.set(probes.get() + 1); probes.get() });
    Some(if n % 2 == 1 { "first" } else { "second" }.into())
}

impl Fixture {
    /// An import of ratings (and settings), that fails once they are written.
    fn fail_after_writing(&self, settings: bool) -> crate::AppError {
        PROBES.with(|probes| probes.set(0));
        let editor = GridEditor::at(self.state.backup_dir());
        let result = crate::usb_import::import_with_volume_probe(&self.state, &editor, &self.usb, false, true, settings, true, flickering);
        assert!(PROBES.with(std::cell::Cell::get) > 0, "the failure came from the history step");
        result.unwrap_err()
    }
}

fn before_rollback(hook: impl FnOnce(&AppState) + 'static) {
    crate::usb_import::BEFORE_ROLLBACK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
}

fn rolled_back() -> bool {
    crate::usb_import::BEFORE_ROLLBACK.with(|slot| slot.borrow().is_none())
}

#[test]
fn a_failed_import_puts_its_writes_back_before_it_releases_its_guards() {
    let fixture = Fixture::new();
    fixture.device_edits();
    let before = fixture.ratings();
    let held = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let lock_file = fixture.usb.join(".rbxport-write.lock");
    {
        let held = std::sync::Arc::clone(&held);
        before_rollback(move |state| {
            // Another thread: the gate is reentrant for the importing one.
            let all_held = std::thread::scope(|scope| scope.spawn(|| {
                let device = std::fs::OpenOptions::new().read(true).write(true).open(&lock_file).unwrap();
                state.edit_gate.try_lock().is_none() && state.analysis_write.try_lock().is_none()
                    && fs2::FileExt::try_lock_exclusive(&device).is_err()
            }).join().unwrap());
            // The stars are still the ones the import wrote when the rollback starts.
            let stars = state.read_db(|db| Ok(db.connection().query_row("SELECT Rating FROM djmdContent WHERE ID=?1", [rbl_db::fixture::track_id(0)], |row| row.get::<_, u8>(0))?)).unwrap();
            held.store(all_held && stars == 5, std::sync::atomic::Ordering::SeqCst);
        });
    }
    fixture.fail_after_writing(false);
    assert!(rolled_back(), "the rollback ran inside the import");
    assert!(held.load(std::sync::atomic::Ordering::SeqCst), "the gate, the analysis-file guard and the stick's lock are held when the rollback starts");
    let stars = |ratings: Vec<(u8, i64)>| ratings.into_iter().map(|(stars, _)| stars).collect::<Vec<_>>();
    assert_eq!(stars(fixture.ratings()), stars(before));
}

#[test]
fn a_rating_edited_after_the_import_wrote_it_survives_the_rollback() {
    let fixture = Fixture::new();
    fixture.device_edits();
    before_rollback(|state| {
        // An edit that lands after the import's write: track 0 is rated 3.
        state.write(|writer| writer.set_rating(&rbl_db::fixture::track_id(0), 3)).unwrap();
    });
    fixture.fail_after_writing(false);
    assert!(rolled_back());
    // Track 0 keeps the newer edit; track 1 still holds what the import wrote, so it is put back.
    assert_eq!((fixture.desktop(0).0, fixture.desktop(1).0, fixture.desktop(2).0), (3, 2, 2));
}

#[test]
fn a_settings_file_changed_after_the_import_stored_it_survives_the_rollback() {
    let fixture = Fixture::new();
    fixture.device_edits();
    std::fs::create_dir_all(fixture.stash()).unwrap();
    std::fs::write(fixture.stash().join("MYSETTING.DAT"), my_setting(1)).unwrap();
    std::fs::write(fixture.usb.join("PIONEER/MYSETTING.DAT"), my_setting(7)).unwrap();
    std::fs::write(fixture.usb.join("PIONEER/MYSETTING2.DAT"), my_setting(8)).unwrap();
    let stash = fixture.stash();
    before_rollback(move |_| std::fs::write(stash.join("MYSETTING.DAT"), my_setting(9)).unwrap());
    fixture.fail_after_writing(true);
    assert!(rolled_back());
    assert_eq!(std::fs::read(fixture.stash().join("MYSETTING.DAT")).unwrap(), my_setting(9), "the newer file stays");
    assert!(!fixture.stash().join("MYSETTING2.DAT").exists(), "a file still holding what the import wrote is removed");
}

#[test]
fn a_rollback_that_fails_names_each_step_that_failed_and_still_runs_the_rest() {
    let fixture = Fixture::new();
    fixture.device_edits();
    std::fs::write(fixture.usb.join("PIONEER/MYSETTING.DAT"), my_setting(7)).unwrap();
    std::fs::write(fixture.usb.join("PIONEER/MYSETTING2.DAT"), my_setting(8)).unwrap();
    let stash = fixture.stash();
    before_rollback(move |state| {
        // The ratings cannot be written back (as when rekordbox started in between).
        let db = rbl_db::Library::open(state.location().unwrap(), rbl_db::OpenMode::ReadWrite).unwrap();
        db.connection().execute_batch("CREATE TRIGGER refuse_restore BEFORE UPDATE OF Rating ON djmdContent BEGIN SELECT RAISE(ABORT, 'refused'); END").unwrap();
        // One settings file cannot even be read back.
        std::fs::remove_file(stash.join("MYSETTING.DAT")).unwrap();
        std::fs::create_dir(stash.join("MYSETTING.DAT")).unwrap();
    });
    let error = fixture.fail_after_writing(true);
    assert!(rolled_back());
    assert!(error.message.contains("could not be put back"), "{}", error.message);
    assert!(error.message.contains("ratings of the imported tracks"), "{}", error.message);
    assert!(error.message.contains(&rbl_db::fixture::track_id(0)), "{}", error.message);
    assert!(error.message.contains("MYSETTING.DAT"), "{}", error.message);
    assert!(!error.message.contains("MYSETTING2.DAT"), "{}", error.message);
    assert!(!fixture.stash().join("MYSETTING2.DAT").exists(), "a failed step does not stop the others");
}

impl Fixture {
    /// Device edits that replace the library's stars on all three tracks.
    fn device_edits_all(&self) {
        self.one("UPDATE content SET rating=5 WHERE content_id IN (1,2,3)");
        for id in 1..=3 { self.legacy(id, 5); }
    }
}

/// Runs `sql` on the library from a second connection when the rollback starts.
fn change_library_before_rollback(sql: String) {
    before_rollback(move |state| {
        let db = rbl_db::Library::open(state.location().unwrap(), rbl_db::OpenMode::ReadWrite).unwrap();
        db.connection().execute_batch(&sql).unwrap();
    });
}

#[test]
fn a_track_deleted_or_purged_before_the_rollback_does_not_stop_the_other_ratings_coming_back() {
    let middle = rbl_db::fixture::track_id(1);
    for sql in [
        format!("UPDATE djmdContent SET rb_local_deleted=1 WHERE ID='{middle}'"),
        format!("PRAGMA foreign_keys=OFF; DELETE FROM djmdContent WHERE ID='{middle}'"),
    ] {
        let fixture = Fixture::new();
        fixture.device_edits_all();
        change_library_before_rollback(sql.clone());
        // The rollback skips the missing track, restores the rest, and reports no failure.
        let error = fixture.fail_after_writing(false);
        assert!(rolled_back());
        assert!(!error.message.contains("could not be put back"), "{sql}: {}", error.message);
        assert_eq!((fixture.desktop(0).0, fixture.desktop(2).0), (2, 2), "{sql}");
    }
}

#[test]
fn an_unreadable_track_is_named_and_the_other_ratings_still_come_back() {
    let fixture = Fixture::new();
    fixture.device_edits_all();
    let broken = rbl_db::fixture::track_id(1);
    // A rating no read can turn into stars: an unexpected per-track error.
    change_library_before_rollback(format!("UPDATE djmdContent SET Rating='not stars' WHERE ID='{broken}'"));
    let error = fixture.fail_after_writing(false);
    assert!(rolled_back());
    assert!(error.message.contains("ratings of the imported tracks"), "{}", error.message);
    assert!(error.message.contains(&broken), "{}", error.message);
    assert!(!error.message.contains(&rbl_db::fixture::track_id(0)), "{}", error.message);
    assert_eq!((fixture.desktop(0).0, fixture.desktop(2).0), (2, 2));
}

#[test]
fn a_successful_import_still_stores_ratings_and_every_settings_file() {
    let fixture = Fixture::new();
    fixture.device_edits();
    let inputs = [
        ("MYSETTING.DAT", my_setting(7)),
        ("MYSETTING2.DAT", my_setting(8)),
        // Mixer settings include the header in the checksum.
        ("DJMMYSETTING.DAT", settings_bytes(9, 0)),
    ];
    for (name, bytes) in &inputs {
        std::fs::write(fixture.usb.join("PIONEER").join(name), bytes).unwrap();
    }
    let report = fixture.import_choices(false, false, true).unwrap();
    assert_eq!((report.ratings, report.settings), (2, 3));
    assert_eq!((fixture.desktop(0).0, fixture.desktop(1).0, fixture.desktop(2).0), (5, 5, 2));
    for (name, bytes) in inputs {
        assert_eq!(std::fs::read(fixture.stash().join(name)).unwrap(), bytes, "{name}");
    }
}

/// Runs an import whose history step fails once `act` has run: the stick's
/// volume reads as one disk at the first look and another at the second, and
/// the first look comes after the ratings and settings were stored.
fn failing_after_writes(fixture: &Fixture, cues: bool, settings: bool, probe: fn(&std::path::Path) -> Option<String>) -> crate::AppError {
    let editor = GridEditor::at(fixture.state.backup_dir());
    crate::usb_import::import_with_volume_probe(&fixture.state, &editor, &fixture.usb, cues, true, settings, true, probe)
        .unwrap_err()
}

#[allow(clippy::unnecessary_wraps, reason = "the injected volume probe returns Option")]
fn flicker(calls: &std::sync::atomic::AtomicUsize) -> Option<String> {
    Some(if calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) % 2 == 0 { "first" } else { "second" }.into())
}

/// An edit that is not behind the edit gate (another process, or one that
/// raced the rollback): changes the stars of track 0 and only the USN of
/// track 1, which keeps its stars.
fn ungated_edit(location: &rbl_db::LibraryLocation) {
    let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadWrite).unwrap();
    db.connection().execute("UPDATE djmdContent SET Rating=3 WHERE ID=?1", [rbl_db::fixture::track_id(0)]).unwrap();
    db.connection().execute("UPDATE djmdContent SET rb_local_usn=rb_local_usn+500 WHERE ID=?1", [rbl_db::fixture::track_id(1)]).unwrap();
}

#[test]
fn a_rollback_never_overwrites_an_edit_made_after_the_import_wrote_the_ratings() {
    use std::sync::{Mutex, atomic::AtomicUsize};
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    static LOCATION: Mutex<Option<rbl_db::LibraryLocation>> = Mutex::new(None);
    fn probe(_: &std::path::Path) -> Option<String> {
        if CALLS.load(std::sync::atomic::Ordering::SeqCst) == 0 { ungated_edit(LOCATION.lock().unwrap().as_ref().unwrap()); }
        flicker(&CALLS)
    }
    let fixture = Fixture::new();
    fixture.device_edits();
    *LOCATION.lock().unwrap() = Some(fixture.state.location().unwrap());
    let error = failing_after_writes(&fixture, false, false, probe);
    assert_eq!(fixture.desktop(0).0, 3, "the later edit of track 0 stays");
    assert_eq!(fixture.desktop(1).0, 5, "track 1 was touched since, so it is left as it is");
    assert!(error.message.contains("2 rating(s) were edited after the import wrote them"), "{}", error.message);
}

#[test]
fn a_failure_after_the_cue_step_puts_back_ratings_and_new_stash_folder() {
    use std::sync::atomic::AtomicUsize;
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    fn probe(_: &std::path::Path) -> Option<String> { flicker(&CALLS) }
    let fixture = Fixture::new();
    fixture.device_edits();
    let before = fixture.ratings();
    std::fs::write(fixture.usb.join("PIONEER/MYSETTING.DAT"), my_setting(7)).unwrap();
    assert!(!fixture.stash().exists());
    let error = failing_after_writes(&fixture, true, true, probe);
    assert!(!error.message.contains("could not be put back"), "{}", error.message);
    let stars = |ratings: Vec<(u8, i64)>| ratings.into_iter().map(|(stars, _)| stars).collect::<Vec<_>>();
    assert_eq!(stars(fixture.ratings()), stars(before));
    assert!(!fixture.stash().exists(), "the folder the import made is removed with its files");
}

#[test]
fn a_stash_file_changed_after_the_import_wrote_it_is_left_alone() {
    use std::sync::{Mutex, atomic::AtomicUsize};
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    static STASH: Mutex<Option<std::path::PathBuf>> = Mutex::new(None);
    fn probe(_: &std::path::Path) -> Option<String> {
        if CALLS.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            std::fs::write(STASH.lock().unwrap().as_ref().unwrap().join("MYSETTING.DAT"), my_setting(3)).unwrap();
        }
        flicker(&CALLS)
    }
    let fixture = Fixture::new();
    std::fs::write(fixture.usb.join("PIONEER/MYSETTING.DAT"), my_setting(7)).unwrap();
    *STASH.lock().unwrap() = Some(fixture.stash());
    let error = failing_after_writes(&fixture, false, true, probe);
    assert_eq!(std::fs::read(fixture.stash().join("MYSETTING.DAT")).unwrap(), my_setting(3));
    assert!(error.message.contains("MYSETTING.DAT was changed after the import wrote it"), "{}", error.message);
}

/// A rekordbox that starts, or any other refusal, between the import's rating
/// write and its rollback: the rollback says so, and still restores the files.
#[test]
fn a_refused_rollback_says_which_part_was_not_put_back_and_restores_the_settings() {
    use std::sync::atomic::AtomicUsize;
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    fn probe(_: &std::path::Path) -> Option<String> { flicker(&CALLS) }
    let fixture = Fixture::new();
    fixture.device_edits();
    std::fs::write(fixture.usb.join("PIONEER/MYSETTING.DAT"), my_setting(7)).unwrap();
    let db = rbl_db::Library::open(fixture.state.location().unwrap(), rbl_db::OpenMode::ReadWrite).unwrap();
    db.connection().execute_batch("CREATE TRIGGER refuse_restore BEFORE UPDATE OF Rating ON djmdContent WHEN NEW.Rating=2 BEGIN SELECT RAISE(ABORT, 'rekordbox is running'); END").unwrap();
    drop(db);
    let error = failing_after_writes(&fixture, false, true, probe);
    assert!(error.message.contains("the library ratings were not put back (") && error.message.contains("rekordbox is running"), "{}", error.message);
    assert!(!fixture.stash().exists(), "the settings were still put back");
}

#[test]
fn a_refused_rating_write_puts_back_the_settings_stored_before_it() {
    let fixture = Fixture::new();
    fixture.device_edits();
    let before = fixture.ratings();
    std::fs::write(fixture.usb.join("PIONEER/MYSETTING.DAT"), my_setting(7)).unwrap();
    let db = rbl_db::Library::open(fixture.state.location().unwrap(), rbl_db::OpenMode::ReadWrite).unwrap();
    db.connection().execute_batch("CREATE TRIGGER refuse_write BEFORE UPDATE OF Rating ON djmdContent WHEN NEW.Rating=5 BEGIN SELECT RAISE(ABORT, 'rekordbox is running'); END").unwrap();
    drop(db);
    let error = fixture.import_choices(false, false, true).unwrap_err();
    assert!(error.message.contains("rekordbox is running") && !error.message.contains("put back"), "{}", error.message);
    assert!(!fixture.stash().exists());
    assert_eq!(fixture.ratings(), before);
}

/// Two device tracks that are one library track.
fn merge_tracks_one_and_two(fixture: &Fixture) {
    let mut manifest = rbl_export::Manifest::load(&fixture.usb).unwrap();
    manifest.tracks[1].library_id = manifest.tracks[0].library_id;
    manifest.tracks[1].source = manifest.tracks[0].source.clone();
    manifest.save(&fixture.usb).unwrap();
}

#[test]
fn two_device_tracks_for_one_library_track_are_written_once_or_refused_if_they_disagree() {
    let fixture = Fixture::new();
    merge_tracks_one_and_two(&fixture);
    fixture.one("UPDATE content SET rating=4 WHERE content_id IN (1,2)");
    fixture.legacy(1, 4);
    fixture.legacy(2, 4);
    let report = fixture.import().unwrap();
    assert_eq!(report.ratings, 1);
    assert_eq!(fixture.desktop(0).0, 4);
    let before = fixture.ratings();
    fixture.one("UPDATE content SET rating=5 WHERE content_id=1");
    fixture.legacy(1, 5);
    assert!(fixture.import().unwrap_err().message.contains("disagree"));
    assert_eq!(fixture.ratings(), before);
}

#[test]
fn a_library_rating_outside_zero_to_five_is_not_replaced_because_it_could_not_be_put_back() {
    let fixture = Fixture::new();
    fixture.device_edits();
    let db = rbl_db::Library::open(fixture.state.location().unwrap(), rbl_db::OpenMode::ReadWrite).unwrap();
    db.connection().execute("UPDATE djmdContent SET Rating=51 WHERE ID=?1", [rbl_db::fixture::track_id(0)]).unwrap();
    drop(db);
    let report = fixture.import().unwrap();
    assert_eq!((report.ratings, report.skipped), (1, 1));
    assert_eq!((fixture.desktop(0).0, fixture.desktop(1).0), (51, 5));
}
