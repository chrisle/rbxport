//! Issue #635: a grid half a beat off clean kicks. The downbeat stage reads
//! the bar from the music's structure, and when every section's pad comes in
//! half a beat before the downbeat, the structure's novelty peaks all land on
//! the off-beat. The kick band's own hits are what say which half of the
//! beat the beat is on.
#![allow(clippy::pedantic, clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::print_stdout)]

use rbl_analysis::{analyse_grid_with, AnalysisPreset};

const RATE: u32 = 44_100;
const BPM: f64 = 135.0;
const START_SECS: f64 = 0.3;
const BARS: usize = 64;
/// Bars per section: intro, groove, breakdown (no kick), drop.
const SECTION_BARS: usize = 16;

fn add(audio: &mut [f32], at_secs: f64, sound: &[f32], gain: f32) {
    let start = (at_secs.max(0.0) * f64::from(RATE)).round() as usize;
    for (out, v) in audio.iter_mut().skip(start).zip(sound) {
        *out += v * gain;
    }
}

/// A pitch-dropping sine kick with a short click.
fn kick() -> Vec<f32> {
    let mut phase = 0.0_f64;
    (0..RATE as usize / 4)
        .map(|i| {
            let t = i as f64 / f64::from(RATE);
            phase += std::f64::consts::TAU * (50.0 + 120.0 * (-t * 30.0).exp()) / f64::from(RATE);
            let click = if i < 60 { 0.5 * (1.0 - i as f64 / 60.0) } else { 0.0 };
            (phase.sin() * (-t * 12.0).exp() + click) as f32
        })
        .collect()
}

/// Differenced noise with a fast decay: an open hat.
fn hat(seed: &mut u64) -> Vec<f32> {
    let mut previous = 0.0;
    (0..RATE as usize / 8)
        .map(|i| {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 7;
            *seed ^= *seed << 17;
            let noise = (*seed >> 40) as f32 / (1u64 << 23) as f32 - 1.0;
            let high = noise - previous;
            previous = noise;
            high * (-(i as f64) / f64::from(RATE) * 18.0).exp() as f32
        })
        .collect()
}

fn pad(freqs: &[f64], secs: f64) -> Vec<f32> {
    (0..(secs * f64::from(RATE)) as usize)
        .map(|i| {
            let t = i as f64 / f64::from(RATE);
            (freqs.iter().map(|f| (std::f64::consts::TAU * f * t).sin()).sum::<f64>() / freqs.len() as f64) as f32
        })
        .collect()
}

/// Kicks on every beat except in the breakdown, hats on every off-beat, and
/// a new pad each section entering `lead_beats` before its downbeat.
fn track(lead_beats: f64) -> Vec<f32> {
    let beat = 60.0 / BPM;
    let mut audio = vec![0.0_f32; ((START_SECS + BARS as f64 * 4.0 * beat + 1.0) * f64::from(RATE)) as usize];
    let (kick, mut seed) = (kick(), 0x1234_5678_9abc_u64);
    for b in 0..BARS * 4 {
        let t = START_SECS + b as f64 * beat;
        if (b / 4 / SECTION_BARS) % 4 != 2 {
            add(&mut audio, t, &kick, 0.8);
        }
        add(&mut audio, t + beat / 2.0, &hat(&mut seed), 0.5);
    }
    let chords: [&[f64]; 4] = [&[220.0], &[261.6, 329.6], &[293.7, 349.2, 440.0], &[329.6, 392.0, 493.9, 659.3]];
    for (section, chord) in chords.iter().enumerate() {
        let at = START_SECS + (section * SECTION_BARS * 4) as f64 * beat - lead_beats * beat;
        add(&mut audio, at, &pad(chord, SECTION_BARS as f64 * 4.0 * beat), 0.15);
    }
    audio
}

/// Every beat within 2 ms of a kick, and beat 1 on each bar's first kick.
fn assert_on_the_kicks(lead_beats: f64) {
    let audio = track(lead_beats);
    let beat = 60.0 / BPM;
    for preset in [AnalysisPreset::Rbxport, AnalysisPreset::Rekordbox] {
        let grid = analyse_grid_with(&audio, RATE, preset.options());
        assert!((grid.bpm - BPM).abs() < 0.01, "lead {lead_beats} {preset:?}: {} BPM", grid.bpm);
        assert!(grid.beats.len() > BARS * 4 - 4, "lead {lead_beats} {preset:?}: {} beats", grid.beats.len());
        for b in &grid.beats {
            let secs = f64::from(b.time_ms) / 1000.0;
            let index = ((secs - START_SECS) / beat).round();
            let off_ms = (secs - START_SECS - index * beat) * 1000.0;
            assert!(off_ms.abs() <= 2.0, "lead {lead_beats} {preset:?}: beat at {} ms is {off_ms:.1} ms off the kick", b.time_ms);
            let expected = (index as i64).rem_euclid(4) as u16 + 1;
            assert_eq!(b.beat_number, expected, "lead {lead_beats} {preset:?}: beat at {} ms", b.time_ms);
        }
    }
}

#[test]
fn sections_entering_half_a_beat_early_keep_the_grid_on_the_kicks() {
    // Failed before the fix with every beat 221 ms (half a beat) late.
    assert_on_the_kicks(0.5);
}

#[test]
fn sections_entering_on_the_downbeat_stay_on_the_kicks() {
    assert_on_the_kicks(0.0);
}
