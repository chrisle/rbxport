//! Issue #410: where an AAC `.m4a` starts and ends on the timeline analysis,
//! the waveform, the player and a range export share.
//!
//! The fixtures are generated 22.05 kHz mono click tracks (a 1 kHz burst every
//! half second, the first at exactly 0.5 s, 2.0 s long); how each was made is
//! in `tests/fixtures/README.md`. An AAC encoder prepends priming samples and
//! the MP4 declares them, in its edit list (`elst`) and, for iTunes-style
//! files, an `iTunSMPB` tag. A player that honours the declaration starts at
//! the music and sees the first burst at 0.5 s. symphonia 0.5.5 reads neither,
//! so RBXport applies them (`rbl_core::mp4`, `rbl_audio::timeline`) and a
//! decoded stream starts and ends where the file says.
//!
//! [OBS] the offsets below, on these fixtures. [UNKNOWN] whether rekordbox
//! trims the priming of an `.m4a` when it builds its own grid: no rekordbox
//! analysis of an AAC file has been compared, so the trim follows the file's
//! own declaration, as every container-honouring player does, and nothing
//! more.
#![allow(
    clippy::unwrap_used,
    clippy::cast_possible_wrap,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "sample indices convert between usize, i64 and f64 seconds"
)]

use std::path::{Path, PathBuf};

const RATE: u32 = 22_050;
const BURST_AT: usize = RATE as usize / 2;
/// The valid length every fixture declares: 2.0 s.
const VALID: usize = RATE as usize * 2;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

/// Samples after 0.5 s that the first burst starts at. The burst's sine
/// starts at zero, so a couple of samples of rise are allowed for.
fn burst_offset(samples: &[f32]) -> i64 {
    let first = samples.iter().position(|s| s.abs() > 0.2).unwrap();
    first as i64 - BURST_AT as i64
}

fn decode(name: &str) -> rbl_audio::Audio {
    let audio = rbl_audio::decode_mono(&fixture(name), None).unwrap();
    assert_eq!(audio.sample_rate, RATE);
    audio
}

/// `media_time` of the first entry of the file's version-0 `elst` box.
fn declared_priming(bytes: &[u8]) -> u32 {
    let at = bytes.windows(4).position(|w| w == b"elst").unwrap();
    // fourcc, version+flags, entry count, segment_duration, then media_time.
    u32::from_be_bytes(bytes[at + 16..at + 20].try_into().unwrap())
}

#[test]
fn the_declared_1024_priming_is_trimmed_and_the_valid_length_kept() {
    let bytes = std::fs::read(fixture("clicks-22k-aac-priming.m4a")).unwrap();
    assert_eq!(declared_priming(&bytes), 1_024, "fixture's edit list");

    let audio = decode("clicks-22k-aac-priming.m4a");
    assert!((0..=3).contains(&burst_offset(&audio.samples)), "{}", burst_offset(&audio.samples));
    assert_eq!(audio.samples.len(), VALID, "the declared valid length, not the padded decode");
}

#[test]
fn an_itunes_style_2112_priming_is_trimmed_from_the_edit_list() {
    let audio = decode("clicks-22k-aac-itunes-2112.m4a");
    assert!((0..=3).contains(&burst_offset(&audio.samples)), "{}", burst_offset(&audio.samples));
    assert_eq!(audio.samples.len(), VALID);
}

#[test]
fn itunes_smpb_alone_gives_the_same_timeline() {
    let audio = decode("clicks-22k-aac-smpb-only.m4a");
    assert!((0..=3).contains(&burst_offset(&audio.samples)), "{}", burst_offset(&audio.samples));
    assert_eq!(audio.samples.len(), VALID);
}

#[test]
fn an_empty_leading_edit_is_silence_before_the_trimmed_music() {
    // The fixture's edit list is a 5,500-tick empty edit, then 1024 / 2.0 s.
    let audio = decode("clicks-22k-aac-empty-edit.m4a");
    assert!(audio.samples[..5_500].iter().all(|s| *s == 0.0), "the empty edit plays as silence");
    assert!((5_500..=5_503).contains(&(burst_offset(&audio.samples))), "{}", burst_offset(&audio.samples));
    assert_eq!(audio.samples.len(), 5_500 + VALID);
}

#[test]
fn a_file_with_no_edit_list_is_decoded_as_before() {
    // Nothing declares a priming, so nothing is trimmed: the encoder's 1,024
    // samples stay, which is the no-regression behaviour for a file that gives
    // no evidence of its own.
    let audio = decode("clicks-22k-aac-no-edit-list.m4a");
    assert!((1_024..=1_027).contains(&burst_offset(&audio.samples)), "{}", burst_offset(&audio.samples));
    assert_eq!(audio.samples.len(), 45 * 1_024, "every decoded packet");
}

#[test]
fn raw_adts_aac_is_not_an_mp4_and_is_left_alone() {
    // No boxes, no declaration: the encoder's delay stays, as it did.
    let audio = decode("clicks-22k.aac");
    assert!(burst_offset(&audio.samples) >= 1_024, "{}", burst_offset(&audio.samples));
}

#[test]
fn alac_is_not_trimmed() {
    // ALAC has no priming, and its edit list here starts at 0: the burst is on
    // the sample either way. It is outside the AAC rule on purpose.
    let audio = decode("clicks-22k-alac.m4a");
    assert!((0..=3).contains(&burst_offset(&audio.samples)), "{}", burst_offset(&audio.samples));
    assert_eq!(audio.samples.len(), VALID);
}

#[test]
fn the_stream_says_how_long_the_track_is_before_decoding() {
    for (name, silence) in [
        ("clicks-22k-aac-priming.m4a", 0),
        ("clicks-22k-aac-itunes-2112.m4a", 0),
        ("clicks-22k-aac-smpb-only.m4a", 0),
        ("clicks-22k-aac-empty-edit.m4a", 5_500),
    ] {
        let stream = rbl_audio::MonoStream::open(&fixture(name)).unwrap();
        assert_eq!(stream.expected_frames(), Some((silence + VALID) as u64), "{name}");
    }
}

fn wav_mono(path: &Path) -> Vec<f32> {
    let bytes = std::fs::read(path).unwrap();
    assert_eq!(u16::from_le_bytes(bytes[22..24].try_into().unwrap()), 1);
    bytes[44..].chunks(2).map(|b| f32::from(i16::from_le_bytes([b[0], b[1]])) / 32_768.0).collect()
}

#[test]
fn a_range_export_is_cut_on_the_same_timeline() {
    let dir = tempfile::tempdir().unwrap();
    for name in [
        "clicks-22k-aac-priming.m4a",
        "clicks-22k-aac-itunes-2112.m4a",
        "clicks-22k-aac-smpb-only.m4a",
        "clicks-22k-aac-empty-edit.m4a",
        "clicks-22k-aac-no-edit-list.m4a",
    ] {
        let decoded = decode(name).samples;
        // Every range lines up sample for sample with the decode, whether it
        // opens in the silence, in the music or runs past the end.
        for (from, to) in [(0.0, 0.1), (0.2, 0.3), (0.45, 0.55), (0.0, 10.0), (1.9, 10.0)] {
            let out = dir.path().join("range.wav");
            let frames = rbl_audio::write_range_wav(&fixture(name), from, to, &out).unwrap() as usize;
            let range = wav_mono(&out);
            assert_eq!(range.len(), frames);
            let start = (from * f64::from(RATE)) as usize;
            let want = &decoded[start..decoded.len().min((to * f64::from(RATE)) as usize)];
            assert_eq!(frames, want.len(), "{name} {from}..{to}");
            for (at, (got, want)) in range.iter().zip(want).enumerate() {
                assert!((got - want).abs() < 2e-4, "{name} {from}..{to} frame {at}: {got} vs {want}");
            }
        }
    }
}

#[test]
fn a_range_around_the_first_burst_finds_it_where_the_analysis_does() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("range.wav");
    rbl_audio::write_range_wav(&fixture("clicks-22k-aac-itunes-2112.m4a"), 0.45, 0.55, &out).unwrap();
    let first = wav_mono(&out).iter().position(|s| s.abs() > 0.2).unwrap();
    // 0.05 s into a range that opens at 0.45 s.
    assert!(((RATE / 20) as usize..=(RATE / 20) as usize + 3).contains(&first), "{first}");
}
