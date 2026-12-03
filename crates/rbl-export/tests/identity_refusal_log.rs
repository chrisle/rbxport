//! A refused second sync must say, in the log, which USB track's owner
//! changed and how (#720). The refusal text is a translation key and stays.
#![allow(clippy::pedantic, clippy::unwrap_used, clippy::expect_used)]

mod common;
use rbl_export::{ExportOptions, SourceTrack, SyncSource};
use std::path::Path;

fn sync(root: &Path, tracks: &[SourceTrack]) -> rbl_export::Result<rbl_export::ExportReport> {
    rbl_export::export_with_options(
        root,
        tracks,
        &[],
        &[],
        &ExportOptions {
            sync: Some(&SyncSource { db_id: 123, ..Default::default() }),
            ..Default::default()
        },
        &mut |_| {},
    )
}

fn refusal_log(edit: &str) -> (String, String) {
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
    let path = source.path().join("generated.mp3");
    std::fs::write(&path, vec![7; 128]).unwrap();
    let tracks = [SourceTrack { id: 1, source_path: path, title: "Generated".into(), ..Default::default() }];
    sync(usb.path(), &tracks).unwrap();
    let db = rbl_onelibrary::playlists::open_read_write(&usb.path().join("PIONEER/rekordbox/exportLibrary.db")).unwrap();
    db.execute(edit, []).unwrap();
    drop(db);
    let error = sync(usb.path(), &tracks).unwrap_err().to_string();
    (error, std::fs::read_to_string(log.path()).unwrap())
}

#[test]
fn blanked_owner_ids_are_logged_with_the_track_and_the_kind_of_change() {
    let (error, logged) = refusal_log("UPDATE content SET masterDbId=0, masterContentId=0");
    assert!(error.contains("rekordbox changed the device track identities"), "{error}");
    assert!(logged.contains("USB track identity changed since the last sync"), "{logged}");
    assert!(logged.contains("change=\"owner_cleared\""), "{logged}");
    assert!(logged.contains("track_id="), "{logged}");
    assert!(!logged.contains("Generated"), "{logged}");
}

#[test]
fn another_masters_owner_ids_are_logged_as_a_reassignment() {
    let (error, logged) = refusal_log("UPDATE content SET masterDbId=999, masterContentId=888");
    assert!(error.contains("rekordbox changed the device track identities"), "{error}");
    assert!(logged.contains("change=\"owner_reassigned\""), "{logged}");
}

#[test]
fn one_blanked_owner_id_is_logged_as_partly_cleared_not_cleared() {
    let (error, logged) = refusal_log("UPDATE content SET masterDbId=0");
    assert!(error.contains("rekordbox changed the device track identities"), "{error}");
    assert!(logged.contains("change=\"owner_partly_cleared\""), "{logged}");
    assert!(!logged.contains("owner_cleared"), "{logged}");
    assert!(!logged.contains("Generated"), "{logged}");
}
