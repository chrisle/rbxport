//! Ogg Vorbis and Opus on the shared timeline: analysis decode, streaming
//! analysis, stereo frames and range export all start and end where the
//! container says.
//!
//! The fixtures are generated 48 kHz stereo click tracks, 2.0 s long, with a
//! 20 ms 1 kHz burst at 0.5, 1.0 and 1.5 s. They are generated at test
//! runtime into temporary directories by `tests/support/ogg_fixtures.rs`
//! (requires `ffmpeg` with `libvorbis` and `libopus`); see
//! `tests/fixtures/README.md`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    reason = "test assertions index sample buffers and convert frame counts"
)]

use std::path::{Path, PathBuf};

#[path = "support/ogg_fixtures.rs"]
mod ogg_fixtures;
use ogg_fixtures::Codec;

const RATE: u32 = 48_000;
const VALID: usize = RATE as usize * 2;
const BURST_AT: usize = RATE as usize / 2;

fn click_fixtures(dir: &Path) -> [(&'static str, PathBuf); 2] {
    [
        ("ogg-vorbis", ogg_fixtures::clicks(dir, Codec::Vorbis)),
        ("ogg-opus", ogg_fixtures::clicks(dir, Codec::Opus)),
    ]
}

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn burst_offset(samples: &[f32]) -> i64 {
    let first = samples
        .iter()
        .position(|sample| sample.abs() > 0.2)
        .unwrap();
    first as i64 - BURST_AT as i64
}

fn wav_left(path: &Path) -> Vec<f32> {
    let bytes = std::fs::read(path).unwrap();
    let channels = usize::from(u16::from_le_bytes(bytes[22..24].try_into().unwrap()));
    bytes[44..]
        .chunks_exact(2 * channels)
        .map(|frame| f32::from(i16::from_le_bytes([frame[0], frame[1]])) / 32_768.0)
        .collect()
}

/// Every Ogg codec's decoded stream follows its container declaration:
/// Vorbis ends at the final granule, Opus drops its pre-skip and ends at
/// `final_granule - pre_skip`.
#[test]
fn ogg_vorbis_and_opus_decode_to_the_declared_track_timeline() {
    let dir = tempfile::tempdir().unwrap();
    for (name, path) in click_fixtures(dir.path()) {
        let stream = rbl_audio::MonoStream::open(&path).unwrap();
        assert_eq!(stream.sample_rate(), RATE, "{name}");
        assert_eq!(stream.source_channels(), 2, "{name}");
        assert_eq!(stream.expected_frames(), Some(VALID as u64), "{name}");
        drop(stream);

        let audio = rbl_audio::decode_mono(&path, None).unwrap();
        assert_eq!(audio.sample_rate, RATE, "{name}");
        assert_eq!(audio.source_channels, 2, "{name}");
        assert_eq!(audio.samples.len(), VALID, "{name}: declared 2.0 s exactly");
        let offset = burst_offset(&audio.samples);
        assert!((0..=4).contains(&offset), "{name}: first burst offset {offset}");
        for expected in [RATE as usize, RATE as usize * 3 / 2] {
            let around = &audio.samples[expected - 16..expected + 64];
            assert!(
                around.iter().any(|s| s.abs() > 0.2),
                "{name}: no burst at {:.1} s",
                expected as f64 / f64::from(RATE)
            );
        }
    }
}

#[test]
fn the_streaming_stereo_frames_match_the_mono_timeline() {
    let dir = tempfile::tempdir().unwrap();
    for (name, path) in click_fixtures(dir.path()) {
        let mut stream = rbl_audio::MonoStream::open(&path).unwrap();
        let (mut mono, mut stereo) = (Vec::new(), Vec::new());
        while let Some((chunk, frames)) = stream.next_frames() {
            assert_eq!(chunk.len(), frames.len(), "{name}");
            mono.extend_from_slice(chunk);
            stereo.extend_from_slice(frames);
        }
        assert_eq!(mono.len(), VALID, "{name}");
        assert_eq!(stereo.len(), VALID, "{name}");
        let worst = mono
            .iter()
            .zip(&stereo)
            .map(|(m, [l, r])| (m - (f32::from(*l) + f32::from(*r)) / 65_536.0).abs())
            .fold(0.0_f32, f32::max);
        assert!(worst < 2.0 / 32_768.0, "{name}: frames out of step by {worst}");
    }
}

#[test]
fn a_range_export_is_cut_on_the_ogg_timeline() {
    let dir = tempfile::tempdir().unwrap();
    for (name, path) in click_fixtures(dir.path()) {
        let decoded = rbl_audio::decode_mono(&path, None).unwrap().samples;
        for (from, to) in [(0.0, 0.1), (0.45, 0.55), (0.0, 10.0), (1.9, 10.0)] {
            let out = dir.path().join("range.wav");
            let frames = rbl_audio::write_range_wav(&path, from, to, &out).unwrap() as usize;
            let range = wav_left(&out);
            assert_eq!(range.len(), frames, "{name} {from}..{to}");
            let start = (from * f64::from(RATE)) as usize;
            let want = &decoded[start..decoded.len().min((to * f64::from(RATE)) as usize)];
            assert_eq!(frames, want.len(), "{name} {from}..{to}");
            for (at, (got, expected)) in range.iter().zip(want).enumerate() {
                assert!((got - expected).abs() < 2e-4, "{name} {from}..{to} frame {at}: {got} vs {expected}");
            }
        }
        let out = dir.path().join("burst.wav");
        rbl_audio::write_range_wav(&path, 0.45, 0.55, &out).unwrap();
        let first = wav_left(&out).iter().position(|s| s.abs() > 0.2).unwrap();
        assert!(((RATE / 20) as usize..=(RATE / 20) as usize + 4).contains(&first), "{name}: {first}");
    }
}

/// The understated-length Vorbis fixture declares 1 s in its final granule
/// while the packets decode about 6 s. The container timeline trims analysis
/// and waveform decoding to the declared length, as Opus does with its final
/// granule.
#[test]
fn a_vorbis_final_granule_shorter_than_the_packets_trims_the_decode() {
    let path = fixture("understated-duration-22k.ogg");
    let stream = rbl_audio::MonoStream::open(&path).unwrap();
    assert_eq!(stream.expected_frames(), Some(22_050));
    drop(stream);
    let audio = rbl_audio::decode_mono(&path, None).unwrap();
    assert_eq!(audio.sample_rate, 22_050);
    assert_eq!(audio.samples.len(), 22_050);
}

/// Raw ADTS AAC has no MP4 edit list or iTunSMPB, so it stays as decoded —
/// the regression check that Ogg support did not change raw AAC.
#[test]
fn raw_adts_aac_is_still_decoded_as_before() {
    let path = fixture("clicks-22k.aac");
    let audio = rbl_audio::decode_mono(&path, None).unwrap();
    assert_eq!(audio.sample_rate, 22_050);
    assert_eq!(audio.source_channels, 1);
    let first = audio
        .samples
        .iter()
        .position(|sample| sample.abs() > 0.2)
        .unwrap();
    assert!(first >= 11_025 + 1_024, "raw ADTS keeps its encoder priming: {first}");
}

#[test]
fn compatibility_conversion_decodes_ogg_on_the_same_timeline() {
    let dir = tempfile::tempdir().unwrap();
    for (name, path) in click_fixtures(dir.path()) {
        let properties = rbl_audio::compatibility::inspect(&path).unwrap();
        assert_eq!(properties.sample_rate, Some(RATE), "{name}");
        assert_eq!(properties.channels, Some(2), "{name}");
        assert_eq!(properties.frames, Some(VALID as u64), "{name}");
        assert!(!properties.compatible, "{name}: Ogg is converted for export");
        let out = dir.path().join("converted.wav");
        let _ = std::fs::remove_file(&out);
        rbl_audio::compatibility::convert(&path, &out, rbl_audio::compatibility::Format::Wav).unwrap();
        let decoded = rbl_audio::decode_mono(&out, None).unwrap();
        assert_eq!(decoded.sample_rate, RATE, "{name}");
        assert_eq!(decoded.samples.len(), VALID, "{name}: converted WAV length");
        let offset = burst_offset(&decoded.samples);
        assert!((0..=4).contains(&offset), "{name}: converted burst offset {offset}");
    }
    // The understated Vorbis fixture declares one second in its final
    // granule; conversion follows the container declaration, like the track
    // timeline does.
    let under = fixture("understated-duration-22k.ogg");
    let properties = rbl_audio::compatibility::inspect(&under).unwrap();
    assert_eq!(properties.frames, Some(22_050));
    let out = dir.path().join("under.wav");
    rbl_audio::compatibility::convert(&under, &out, rbl_audio::compatibility::Format::Wav).unwrap();
    let decoded = rbl_audio::decode_mono(&out, None).unwrap();
    // 22.05 kHz is not a CDJ-compatible output rate, so compatibility
    // conversion writes its 1 s declaration at 44.1 kHz.
    assert_eq!(decoded.sample_rate, 44_100);
    assert_eq!(decoded.samples.len(), 44_100);
}
