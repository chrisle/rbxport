//! A track the sync has already left out must not veto the whole sync when its
//! source later changes (a cloud-synced file that keeps changing, issue #720).
#![allow(
    clippy::pedantic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic
)]

mod common;
use rbl_export::{CompatibilityFormat, ExportOptions, SourcePlaylist, SourceTrack};
use std::path::PathBuf;

const GUARD: &str = "USB sync conflict: The device changed during sync. Close other writers and retry.";

struct Fixture {
    _source: tempfile::TempDir,
    usb: tempfile::TempDir,
    tracks: Vec<SourceTrack>,
}

fn fixture() -> Fixture {
    let source = tempfile::tempdir().unwrap();
    let usb = common::stick();
    let flac = include_bytes!("../../rbl-audio/tests/fixtures/stereo-96k.flac");
    let mut tracks = Vec::new();
    // The second and third tracks cannot be read as audio, so each is left out.
    for (id, title, bytes) in [
        (1, "Good", flac.to_vec()),
        (2, "Garbage", vec![7_u8; 4096]),
        (3, "Garbage twin", vec![7_u8; 4096]),
    ] {
        let path = source.path().join(format!("{id}.flac"));
        std::fs::write(&path, bytes).unwrap();
        tracks.push(SourceTrack { id, source_path: path, title: title.into(), ..Default::default() });
    }
    Fixture { _source: source, usb, tracks }
}

fn sync(
    f: &Fixture,
    tracks: &[SourceTrack],
    progress: &mut dyn FnMut(&rbl_export::ExportProgress),
) -> rbl_export::Result<rbl_export::ExportReport> {
    let lists = vec![SourcePlaylist { id: 1, name: "Set".into(), track_indices: (0..tracks.len()).collect(), ..Default::default() }];
    rbl_export::export_with_options(
        f.usb.path(),
        tracks,
        &lists,
        &[],
        &ExportOptions { compatibility: Some(CompatibilityFormat::Wav), ..Default::default() },
        progress,
    )
}

fn change_once(path: PathBuf, changed: &mut bool, p: &rbl_export::ExportProgress) {
    if p.stage == "database" && !*changed {
        *changed = true;
        std::fs::write(path, vec![9_u8; 5000]).unwrap();
    }
}

#[test]
fn a_source_that_changes_after_its_track_was_left_out_does_not_refuse_the_sync() {
    let f = fixture();
    let mut changed = false;
    let report = sync(&f, &f.tracks, &mut |p| change_once(f.tracks[1].source_path.clone(), &mut changed, p)).unwrap();
    assert!(changed);
    assert_eq!(report.tracks, 1);
    assert_eq!(report.failed.len(), 2, "{:?}", report.failed);
    assert!(rbl_export::verify(f.usb.path()).unwrap().is_ok());
    // The recorded stamp is the old one, so the next sync looks at the file again.
    let again = sync(&f, &f.tracks, &mut |_| {}).unwrap();
    assert!(!again.up_to_date);
    assert_eq!(again.failed.len(), 2);
}

#[test]
fn two_left_out_tracks_sharing_one_changing_source_do_not_refuse_the_sync() {
    let mut f = fixture();
    f.tracks[2].source_path = f.tracks[1].source_path.clone();
    let mut changed = false;
    let report = sync(&f, &f.tracks, &mut |p| change_once(f.tracks[1].source_path.clone(), &mut changed, p)).unwrap();
    assert!(changed);
    assert_eq!((report.tracks, report.failed.len()), (1, 2), "{:?}", report.failed);
}

#[test]
fn a_kept_track_whose_source_changes_still_refuses_before_publication() {
    let f = fixture();
    let mut changed = false;
    let result = sync(&f, &f.tracks, &mut |p| change_once(f.tracks[0].source_path.clone(), &mut changed, p));
    assert!(changed);
    assert_eq!(result.unwrap_err().to_string(), GUARD);
    assert!(!f.usb.path().join("PIONEER").join("rekordbox").join("export.pdb").exists());
}
