//! Issue #635: a CD-ripped AIFF at 135.02 BPM analysed half a beat off.
//!
//! A generated kick-and-hi-hat track with a pickup (hats and a pad before
//! the first kick) is written as AIFF and as WAV at 44.1 and 48 kHz, decoded
//! by `rbl-audio` as the app does, and analysed with both presets. The grid
//! must sit on the generated kicks (a constant ~1.5 ms placement latency, never a half beat) whatever the
//! container, rate or preset.
#![allow(
    clippy::pedantic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stdout
)]

use std::path::Path;

use rbl_analysis::{analyse_with, AnalysisPreset};

const BPM: f64 = 135.02;
const SECONDS: f64 = 90.0;
/// Beats of hats and pad before the first kick.
const PICKUP_BEATS: f64 = 6.0;
/// Where the first kick falls: after the pickup and a CD-rip lead-in.
/// The attack placement of these 55 Hz kicks sits a constant ~1.5 ms after
/// the generated onset in every case; a half beat is 222 ms.
const MAX_OFFSET_MS: f64 = 2.0;
const LEAD_SECS: f64 = 0.083;

fn add_hit(audio: &mut [f32], rate: u32, at: f64, freq: f64, amp: f32, decay_ms: f64) {
    let start = (at * f64::from(rate)) as usize;
    let length = (decay_ms * 6.0 * f64::from(rate) / 1000.0) as usize;
    for j in 0..length {
        let Some(slot) = audio.get_mut(start + j) else {
            break;
        };
        let x = j as f64 / f64::from(rate);
        *slot += amp
            * ((-x * 1000.0 / decay_ms).exp() * (std::f64::consts::TAU * freq * x).sin()) as f32;
    }
}

/// Kick times of the generated track.
fn kick_times() -> Vec<f64> {
    kick_times_after(PICKUP_BEATS)
}

fn kick_times_after(pickup: f64) -> Vec<f64> {
    let period = 60.0 / BPM;
    let first = LEAD_SECS + pickup * period;
    (0..)
        .map(|i| first + f64::from(i) * period)
        .take_while(|t| *t < SECONDS - 1.0)
        .collect()
}

/// Off-beat hats throughout, a pad swelling in the pickup, then kicks.
fn track(rate: u32) -> Vec<f32> {
    track_with(rate, PICKUP_BEATS, None)
}

/// As [`track`], with the kicks after `pickup` beats and, when `pad` is
/// given, a pad chord entering at that many beats past each 16-beat phrase
/// start (so phrase changes can fall between kicks).
fn track_with(rate: u32, pickup: f64, pad: Option<f64>) -> Vec<f32> {
    let period = 60.0 / BPM;
    let mut audio = vec![0.0_f32; (SECONDS * f64::from(rate)) as usize];
    for kick in kick_times_after(pickup) {
        add_hit(&mut audio, rate, kick, 55.0, 0.6, 60.0);
        add_hit(&mut audio, rate, kick, 2500.0, 0.2, 3.0);
    }
    let first = LEAD_SECS + pickup * period;
    if let Some(offset) = pad {
        let mut at = first + (offset - 16.0) * period;
        while at < SECONDS - 4.0 {
            if at > 0.0 {
                for freq in [220.0, 277.2, 329.6] {
                    add_hit(&mut audio, rate, at, freq, 0.12, 900.0);
                }
            }
            at += 16.0 * period;
        }
    }
    let mut hat = LEAD_SECS + period / 2.0;
    while hat < SECONDS - 1.0 {
        add_hit(&mut audio, rate, hat, 8000.0, 0.15, 8.0);
        hat += period;
    }
    audio
}

fn write_pcm16(path: &Path, rate: u32, samples: &[f32], aiff: bool) {
    let data: Vec<u8> = samples
        .iter()
        .flat_map(|s| {
            let v = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
            if aiff {
                v.to_be_bytes()
            } else {
                v.to_le_bytes()
            }
        })
        .collect();
    let mut file = Vec::new();
    if aiff {
        let mut body = b"AIFF".to_vec();
        body.extend_from_slice(b"COMM");
        body.extend_from_slice(&18_u32.to_be_bytes());
        body.extend_from_slice(&1_u16.to_be_bytes());
        body.extend_from_slice(&(samples.len() as u32).to_be_bytes());
        body.extend_from_slice(&16_u16.to_be_bytes());
        let extended: [u8; 10] = match rate {
            44_100 => [0x40, 0x0E, 0xAC, 0x44, 0, 0, 0, 0, 0, 0],
            48_000 => [0x40, 0x0E, 0xBB, 0x80, 0, 0, 0, 0, 0, 0],
            _ => panic!("rate"),
        };
        body.extend_from_slice(&extended);
        body.extend_from_slice(b"SSND");
        body.extend_from_slice(&(data.len() as u32 + 8).to_be_bytes());
        body.extend_from_slice(&[0; 8]);
        body.extend_from_slice(&data);
        file.extend_from_slice(b"FORM");
        file.extend_from_slice(&(body.len() as u32).to_be_bytes());
        file.extend_from_slice(&body);
    } else {
        file.extend_from_slice(b"RIFF");
        file.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        file.extend_from_slice(b"WAVEfmt ");
        file.extend_from_slice(&16_u32.to_le_bytes());
        file.extend_from_slice(&1_u16.to_le_bytes());
        file.extend_from_slice(&1_u16.to_le_bytes());
        file.extend_from_slice(&rate.to_le_bytes());
        file.extend_from_slice(&(rate * 2).to_le_bytes());
        file.extend_from_slice(&2_u16.to_le_bytes());
        file.extend_from_slice(&16_u16.to_le_bytes());
        file.extend_from_slice(b"data");
        file.extend_from_slice(&(data.len() as u32).to_le_bytes());
        file.extend_from_slice(&data);
    }
    std::fs::write(path, file).unwrap();
}

/// Worst distance in ms from each grid beat to the nearest generated kick,
/// and the analysed tempo.
fn worst_offset_ms(path: &Path, preset: AnalysisPreset) -> (f64, f64) {
    let audio = rbl_audio::decode_mono(path, None).unwrap();
    worst_offset_of(&audio.samples, audio.sample_rate, preset, &kick_times())
}

fn worst_offset_of(
    samples: &[f32],
    rate: u32,
    preset: AnalysisPreset,
    kicks: &[f64],
) -> (f64, f64) {
    let grid = analyse_with(samples, rate, preset.options()).tempo;
    let mut worst = 0.0_f64;
    for beat in &grid.beats {
        let t = f64::from(beat.time_ms) / 1000.0;
        if t < kicks[0] - 0.01 || t > kicks[kicks.len() - 1] + 0.01 {
            continue;
        }
        let d = kicks.iter().map(|k| (k - t).abs()).fold(f64::MAX, f64::min);
        worst = worst.max(d * 1000.0);
    }
    (worst, grid.bpm)
}

#[test]
fn a_pickup_track_grid_sits_on_its_kicks_in_aiff_and_wav() {
    let dir = tempfile::tempdir().unwrap();
    let mut failures = Vec::new();
    for rate in [44_100_u32, 48_000] {
        let samples = track(rate);
        for (ext, aiff) in [("aiff", true), ("wav", false)] {
            let path = dir.path().join(format!("pickup-{rate}.{ext}"));
            write_pcm16(&path, rate, &samples, aiff);
            let presets: &[AnalysisPreset] = if aiff {
                &[AnalysisPreset::Rbxport, AnalysisPreset::Rekordbox]
            } else {
                &[AnalysisPreset::Rbxport]
            };
            for &preset in presets {
                let (worst, bpm) = worst_offset_ms(&path, preset);
                println!("{rate} {ext} {preset:?}: bpm {bpm:.3}, worst {worst:.2} ms");
                if worst > MAX_OFFSET_MS || (bpm - BPM).abs() > 0.05 {
                    failures.push(format!(
                        "{rate} Hz {ext} {preset:?}: bpm {bpm:.3}, worst offset {worst:.2} ms"
                    ));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn phrase_changes_between_kicks_do_not_move_the_grid_half_a_beat() {
    // A pad entering half a beat before each 16-beat phrase puts the
    // novelty peaks between the kicks, after a three-beat pickup.
    let rate = 44_100;
    let samples = track_with(rate, 3.0, Some(0.5));
    let (worst, bpm) = worst_offset_of(
        &samples,
        rate,
        AnalysisPreset::Rbxport,
        &kick_times_after(3.0),
    );
    assert!((bpm - BPM).abs() < 0.05, "bpm {bpm:.3}");
    assert!(worst <= MAX_OFFSET_MS, "worst offset {worst:.2} ms");
}
