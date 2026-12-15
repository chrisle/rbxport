//! Ogg Vorbis and Opus through the playback streamer: declared timeline,
//! seeking and position consistency, on files generated at test runtime by
//! `rbl-audio/tests/support/ogg_fixtures.rs` (requires `ffmpeg`).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "test assertions index sample buffers and convert frame counts"
)]

use std::path::{Path, PathBuf};

use rbl_deck::decode::Streamer;

#[path = "../../rbl-audio/tests/support/ogg_fixtures.rs"]
mod ogg_fixtures;
use ogg_fixtures::Codec;

const RATE: u32 = 48_000;
const VALID: usize = RATE as usize * 2;

fn click_fixtures(dir: &Path) -> [(&'static str, PathBuf); 2] {
    [
        ("ogg-vorbis", ogg_fixtures::clicks(dir, Codec::Vorbis)),
        ("ogg-opus", ogg_fixtures::clicks(dir, Codec::Opus)),
    ]
}

fn drain(streamer: &mut Streamer) -> Vec<f32> {
    let mut all = Vec::new();
    let mut out = vec![0.0_f32; 1000];
    while !streamer.finished() {
        let frames = streamer.fill(&mut out).unwrap();
        all.extend_from_slice(&out[..frames * 2]);
    }
    all
}

fn left(interleaved: &[f32]) -> Vec<f32> {
    interleaved.chunks_exact(2).map(|frame| frame[0]).collect()
}

fn first_burst(samples: &[f32]) -> usize {
    samples
        .iter()
        .position(|sample| sample.abs() > 0.2)
        .unwrap()
}

#[test]
fn ogg_vorbis_and_opus_play_on_their_declared_timeline() {
    let dir = tempfile::tempdir().unwrap();
    for (name, path) in click_fixtures(dir.path()) {
        let mut streamer = Streamer::open(&path, RATE).unwrap();
        assert_eq!(streamer.total_frames(), VALID as u64, "{name}");
        let played = left(&drain(&mut streamer));
        assert_eq!(played.len(), VALID, "{name}");
        let offset = i64::try_from(first_burst(&played)).unwrap() - i64::from(RATE) / 2;
        assert!((0..=4).contains(&offset), "{name}: first burst offset {offset}");
        assert_eq!(streamer.position(), VALID as u64, "{name}");
    }
}

#[test]
fn a_seek_into_ogg_vorbis_keeps_the_sequential_pcm() {
    let dir = tempfile::tempdir().unwrap();
    let path = ogg_fixtures::clicks(dir.path(), Codec::Vorbis);
    let reference = left(&drain(&mut Streamer::open(&path, RATE).unwrap()));
    for target in [0_usize, 500, 12_000, 24_000, 45_000] {
        let mut streamer = Streamer::open(&path, RATE).unwrap();
        assert_eq!(streamer.seek(target as u64).unwrap(), target as u64, "seek to {target}");
        assert_eq!(streamer.next_frame(), target as u64, "seek to {target}");
        let played = left(&drain(&mut streamer));
        assert_eq!(played.len(), VALID - target, "seek to {target}");
        assert_eq!(played, reference[target..], "seek to {target}: PCM differs from sequential decode");
        assert_eq!(streamer.position(), VALID as u64, "seek to {target}");
    }
}

#[test]
fn a_seek_into_ogg_opus_lands_on_the_requested_frame() {
    let dir = tempfile::tempdir().unwrap();
    let path = ogg_fixtures::clicks(dir.path(), Codec::Opus);
    let reference = left(&drain(&mut Streamer::open(&path, RATE).unwrap()));
    for target in [0_usize, 500, 12_000, 24_000, 45_000] {
        let mut streamer = Streamer::open(&path, RATE).unwrap();
        assert_eq!(streamer.seek(target as u64).unwrap(), target as u64, "seek to {target}");
        assert_eq!(streamer.next_frame(), target as u64, "seek to {target}");
        let played = left(&drain(&mut streamer));
        assert_eq!(played.len(), VALID - target, "seek to {target}");
        assert_eq!(streamer.position(), VALID as u64, "seek to {target}");
        // Opus carries decoder state across packets, so a fresh decoder after
        // a seek has a short transient. The waveform settles back onto the
        // sequential timeline; check that the signal, not just the playhead,
        // is in the right place from a quarter second onward.
        let settle = (RATE as usize / 4).min(played.len());
        if settle < played.len() {
            let error = played[settle..]
                .iter()
                .zip(&reference[target + settle..])
                .map(|(a, b)| (a - b).abs())
                .fold(0.0_f32, f32::max);
            assert!(error < 0.05, "seek to {target}: PCM settled wrong, max error {error}");
        }
    }
}

#[test]
fn a_seek_to_the_end_of_an_ogg_track_finishes() {
    let dir = tempfile::tempdir().unwrap();
    for (name, path) in click_fixtures(dir.path()) {
        let mut streamer = Streamer::open(&path, RATE).unwrap();
        assert_eq!(streamer.seek(VALID as u64).unwrap(), VALID as u64, "{name}");
        let mut out = vec![0.0_f32; 1024];
        assert_eq!(streamer.fill(&mut out).unwrap(), 0, "{name}");
        assert!(streamer.finished(), "{name}");
        assert_eq!(streamer.seek(0).unwrap(), 0, "{name}");
        assert!(!streamer.finished(), "{name}");
        assert_eq!(drain(&mut streamer).len(), VALID * 2, "{name}");
    }
}
