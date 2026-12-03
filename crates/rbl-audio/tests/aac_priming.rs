//! Issue #410: where an AAC `.m4a` starts on the timeline analysis sees.
//!
//! `clicks-22k-aac-priming.m4a` is a generated 22.05 kHz mono click track
//! (a 1 kHz burst every half second, the first at exactly 0.5 s) encoded
//! with ffmpeg's native AAC encoder. The encoder prepends 1,024 samples of
//! priming and says so in the file's edit list (`elst` `media_time` 1024), so
//! a player that honours the list starts 1,024 samples into the decoded
//! stream and sees the first burst at 0.5 s.
//!
//! RBXport decodes without gapless trimming, as it does for MP3 (where that
//! is what rekordbox does, see `rbl_core::mpeg`), so the decoded stream
//! starts at the priming and the first burst sits 1,024 samples late. Every
//! beat grid analysis derives from these samples is on that timeline.
//!
//! [OBS] the offset below, on this fixture. [UNKNOWN] whether rekordbox
//! trims the priming of an `.m4a` when it builds its own grid; no rekordbox
//! analysis of an AAC file has been compared. This test pins the decoder's
//! behaviour so a change to it (e.g. enabling gapless) is deliberate and
//! reviewed against that comparison, not an accident.
#![allow(clippy::unwrap_used, clippy::cast_possible_truncation)]

use std::path::PathBuf;

const RATE: u32 = 22_050;
/// AAC-LC encoder priming, in samples, as the file's edit list declares it.
const PRIMING: usize = 1_024;

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/clicks-22k-aac-priming.m4a")
}

/// `media_time` of the first entry of the file's version-0 `elst` box.
fn declared_priming(bytes: &[u8]) -> u32 {
    let at = bytes.windows(4).position(|w| w == b"elst").unwrap();
    // fourcc, version+flags, entry count, segment_duration, then media_time.
    let media_time = &bytes[at + 4 + 4 + 4 + 4..][..4];
    u32::from_be_bytes(media_time.try_into().unwrap())
}

#[test]
fn decoded_aac_keeps_the_encoder_priming_the_file_declares() {
    let bytes = std::fs::read(fixture()).unwrap();
    assert_eq!(declared_priming(&bytes) as usize, PRIMING, "fixture's edit list");

    let audio = rbl_audio::decode_mono(&fixture(), None).unwrap();
    assert_eq!(audio.sample_rate, RATE);

    let first_burst = audio.samples.iter().position(|s| s.abs() > 0.2).unwrap();
    let on_timeline = (f64::from(RATE) * 0.5) as usize;
    // The burst's sine starts at zero, so allow a couple of samples of rise.
    let late = first_burst - on_timeline;
    assert!(
        (PRIMING..=PRIMING + 3).contains(&late),
        "first burst {late} samples after 0.5 s, expected the {PRIMING}-sample priming"
    );
}
