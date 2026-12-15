//! MP3 timing: the declared LAME delay/padding is trimmed so the decoded
//! stream starts at the file's true audio, while the frame-map offset to
//! rekordbox's own timeline is kept as data (`rbl_core::mpeg`).
//!
//! The click fixture is generated during the test from a 16-bit WAV of 16
//! mono 10 ms 1 kHz bursts on an exact 0.5 s lattice, first at frame 0,
//! 8.000 s at 44.1 kHz, encoded with the bundled LAME encoder through
//! `rbl_audio::compatibility::convert`. It used to be generated with
//! `ffmpeg -i click.wav -c:a libmp3lame -b:a 320k` (`Lavc63.1.`, delay 576,
//! padding 1440); either encoder declares the same 1,105-sample front trim.
//!
//! The channel-mode-mismatched fixture is the committed `seek-noise.mp3` from
//! the deck tests (Lavc stereo joint-stereo audio under a stereo Info frame).
//!
//! [OBS] On the click fixture: gapless decodes all 352,800 true samples with
//! the first click crossing threshold at frame 2; dropping the Info frame
//! without a tag leaves 308 raw frames with the click at frame 1,107
//! (576 encoder + 529 decoder + 2).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "test assertions use fixed fixture sample counts"
)]

use std::path::{Path, PathBuf};

use rbl_audio::compatibility::{Format, convert};

fn write_wav(path: &Path, sample_rate: u32, samples: &[f32]) {
    let bits = 16_u16;
    let block_align = bits / 8;
    let byte_rate = sample_rate * u32::from(block_align);
    let data_len = u32::try_from(samples.len() * 2).unwrap();
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        out.extend_from_slice(&((sample.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
    }
    std::fs::write(path, out).unwrap();
}

fn click_samples() -> Vec<f32> {
    let rate = 44_100;
    let mut samples = vec![0.0_f32; rate * 8];
    for burst in 0..16 {
        let start = burst * rate / 2;
        for j in 0..rate / 100 {
            samples[start + j] = 0.8 * (std::f32::consts::TAU * 1000.0 * j as f32 / rate as f32).sin();
        }
    }
    samples
}

fn click_mp3(dir: &Path) -> PathBuf {
    let wav = dir.join("click.wav");
    write_wav(&wav, 44_100, &click_samples());
    let mp3 = dir.join("click.mp3");
    convert(&wav, &mp3, Format::Mp3).unwrap();
    mp3
}

fn first_click(samples: &[f32]) -> usize {
    samples.iter().position(|s| s.abs() > 0.2).unwrap()
}

#[test]
fn the_click_fixture_decodes_to_true_audio_on_the_gapless_timeline() {
    let dir = tempfile::tempdir().unwrap();
    let path = click_mp3(dir.path());
    let tag = rbl_core::mpeg::lame_delay_padding(&mut std::fs::File::open(&path).unwrap()).unwrap();
    assert_eq!(tag.delay, 576, "LAME encoder delay");
    assert_eq!(tag.front_trim(), 1_105);
    assert!(tag.back_trim() > 0, "declared padding");
    assert_eq!(rbl_core::mpeg::rekordbox_lead_frames(&mut std::fs::File::open(&path).unwrap()), 2_257);

    let audio = rbl_audio::decode_mono(&path, None).unwrap();
    assert_eq!(audio.sample_rate, 44_100);
    assert_eq!(audio.source_channels, 2, "the converter duplicates mono to stereo");
    assert_eq!(audio.samples.len(), 352_800, "8.000 s true length, padding trimmed");
    assert!((2..=3).contains(&first_click(&audio.samples)), "first click at {}", first_click(&audio.samples));
    // A range export cuts the same true-audio timeline.
    let out = dir.path().join("range.wav");
    let frames = rbl_audio::write_range_wav(&path, 0.0, 0.01, &out).unwrap();
    assert_eq!(frames, 441);
    let cut = rbl_audio::decode_mono(&out, None).unwrap();
    assert!((2..=3).contains(&first_click(&cut.samples)), "range first click at {}", first_click(&cut.samples));
}

#[test]
fn a_no_tag_cbr_mp3_is_left_as_decoded() {
    let dir = tempfile::tempdir().unwrap();
    let source = click_mp3(dir.path());
    let front_trim = rbl_core::mpeg::lame_delay_padding(&mut std::fs::File::open(&source).unwrap())
        .unwrap()
        .front_trim() as usize;
    let mut bytes = std::fs::read(&source).unwrap();
    // Strip the leading Info frame: the file becomes a plain CBR stream with
    // no Xing/LAME declaration.
    let at = bytes.windows(2).position(|w| w == [0xFF, 0xFB]).unwrap();
    let length = 1_044 + usize::from((bytes[at + 2] >> 1) & 1);
    bytes.drain(at..at + length);
    let path = dir.path().join("no-tag.mp3");
    std::fs::write(&path, bytes).unwrap();

    assert_eq!(rbl_core::mpeg::lame_delay_padding(&mut std::fs::File::open(&path).unwrap()), None);
    assert_eq!(rbl_core::mpeg::rekordbox_lead_frames(&mut std::fs::File::open(&path).unwrap()), 0);
    let audio = rbl_audio::decode_mono(&path, None).unwrap();
    // No declaration means the encoder+decoder delay stays in the stream.
    assert_eq!(audio.samples.len(), 354_816, "308 raw MPEG frames");
    let expected = front_trim + 2;
    assert!((expected..=expected + 1).contains(&first_click(&audio.samples)), "first click at {}", first_click(&audio.samples));
}

#[test]
fn an_info_frame_that_disagrees_with_the_audio_still_trims_to_true_audio() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rbl-deck/tests/fixtures/seek-noise.mp3");
    let tag = rbl_core::mpeg::lame_delay_padding(&mut std::fs::File::open(&path).unwrap()).unwrap();
    assert_eq!((tag.delay, tag.padding), (576, 1_080));
    // The Info frame says stereo, the audio joint stereo: the frame-map lead
    // is 0, but rekordbox still keeps the 1,105-sample untrimmed delay.
    assert_eq!(rbl_core::mpeg::rekordbox_lead_frames(&mut std::fs::File::open(&path).unwrap()), 1_105);
    let audio = rbl_audio::decode_mono(&path, None).unwrap();
    assert_eq!(audio.samples.len(), 88_200, "2.000 s true length");
}
