//! Analysis sees an MP3's true audio, the same as its WAV source.
//!
//! The click MP3 is generated during the test from 16 mono 10 ms 1 kHz bursts
//! on a 0.5 s lattice, first at frame 0, 8.000 s at 44.1 kHz, encoded with
//! the bundled LAME encoder.
//!
//! [OBS] On the old timeline the first click decoded at frame 2,259 and the
//! first beat at 50.3 ms; the gapless decode puts the click at frame 2 and
//! the first beat at ~0 ms.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::cast_possible_truncation, clippy::cast_precision_loss)]

use std::path::Path;

fn write_wav(path: &Path, sample_rate: u32, samples: &[f32]) {
    let block_align = 2_u16;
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
    out.extend_from_slice(&16_u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        out.extend_from_slice(&((sample.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
    }
    std::fs::write(path, out).unwrap();
}

#[test]
fn the_click_fixture_analyses_at_120_bpm_from_zero() {
    let dir = tempfile::tempdir().unwrap();
    let rate = 44_100_u32;
    let mut click = vec![0.0_f32; rate as usize * 8];
    for burst in 0..16_usize {
        let start = burst * rate as usize / 2;
        for j in 0..rate as usize / 100 {
            click[start + j] = 0.8 * (std::f32::consts::TAU * 1000.0 * j as f32 / rate as f32).sin();
        }
    }
    let wav = dir.path().join("click.wav");
    write_wav(&wav, rate, &click);
    let mp3 = dir.path().join("click.mp3");
    rbl_audio::compatibility::convert(&wav, &mp3, rbl_audio::compatibility::Format::Mp3).unwrap();

    let audio = rbl_audio::decode_mono(&mp3, None).unwrap();
    assert_eq!(audio.samples.len(), 352_800);
    let analysis = rbl_analysis::analyse(&audio.samples, audio.sample_rate);
    assert!((analysis.tempo.bpm - 120.0).abs() < 0.05, "{}", analysis.tempo.bpm);
    let first = analysis.tempo.beats.first().expect("a beat grid");
    assert!(first.time_ms <= 3, "first beat at {} ms", first.time_ms);
}
