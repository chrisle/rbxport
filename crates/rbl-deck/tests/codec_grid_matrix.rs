//! Issue #410: a grid placed on the file's timeline must land on the same
//! audio frame whichever codec the file is in, and the deck (playback) and
//! the analysis decoder (`rbl_audio::decode_mono`, which beats and cues are
//! computed from) must agree frame for frame.
//!
//! A generated click track (a 20 ms 1 kHz burst every 0.5 s, i.e. a 120 BPM
//! grid whose beat 1 is at 0.5 s) is written as WAV, AIFF and FLAC by hand,
//! as MP3 through the in-process LAME encoder, and read from the committed
//! AAC `.m4a` fixtures. Every case is disposable; nothing touches a library.
//! Physical device and firmware coverage: UNKNOWN (no hardware involved).
#![allow(
    clippy::pedantic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stdout
)]

use std::path::{Path, PathBuf};

use rbl_deck::decode::Streamer;

const BEAT_SECS: f64 = 0.5;

fn burst_samples(rate: u32) -> Vec<f32> {
    let n = (rate as usize) * 3;
    let mut out = vec![0.0_f32; n];
    let len = (rate as usize) / 50;
    let mut at = rate as usize / 2;
    while at + len < n {
        for j in 0..len {
            out[at + j] = 0.8 * (std::f32::consts::TAU * 1000.0 * j as f32 / rate as f32).sin();
        }
        at += rate as usize / 2;
    }
    out
}

fn pcm16(samples: &[f32]) -> Vec<i16> {
    samples
        .iter()
        .map(|s| (s.clamp(-1.0, 1.0) * 32767.0) as i16)
        .collect()
}

/// Stereo (L = R) 16-bit WAV.
fn write_wav(path: &Path, rate: u32, mono: &[f32]) {
    let data: Vec<u8> = pcm16(mono)
        .iter()
        .flat_map(|v| [v.to_le_bytes(), v.to_le_bytes()])
        .flatten()
        .collect();
    let mut f = b"RIFF".to_vec();
    f.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    f.extend_from_slice(b"WAVEfmt ");
    f.extend_from_slice(&16_u32.to_le_bytes());
    f.extend_from_slice(&1_u16.to_le_bytes());
    f.extend_from_slice(&2_u16.to_le_bytes());
    f.extend_from_slice(&rate.to_le_bytes());
    f.extend_from_slice(&(rate * 4).to_le_bytes());
    f.extend_from_slice(&4_u16.to_le_bytes());
    f.extend_from_slice(&16_u16.to_le_bytes());
    f.extend_from_slice(b"data");
    f.extend_from_slice(&(data.len() as u32).to_le_bytes());
    f.extend_from_slice(&data);
    std::fs::write(path, f).unwrap();
}

/// Stereo 16-bit AIFF at 44.1 kHz.
fn write_aiff(path: &Path, mono: &[f32]) {
    let data: Vec<u8> = pcm16(mono)
        .iter()
        .flat_map(|v| [v.to_be_bytes(), v.to_be_bytes()])
        .flatten()
        .collect();
    let mut body = b"AIFF".to_vec();
    body.extend_from_slice(b"COMM");
    body.extend_from_slice(&18_u32.to_be_bytes());
    body.extend_from_slice(&2_u16.to_be_bytes());
    body.extend_from_slice(&(mono.len() as u32).to_be_bytes());
    body.extend_from_slice(&16_u16.to_be_bytes());
    body.extend_from_slice(&[0x40, 0x0E, 0xAC, 0x44, 0, 0, 0, 0, 0, 0]);
    body.extend_from_slice(b"SSND");
    body.extend_from_slice(&(data.len() as u32 + 8).to_be_bytes());
    body.extend_from_slice(&[0; 8]);
    body.extend_from_slice(&data);
    let mut f = b"FORM".to_vec();
    f.extend_from_slice(&(body.len() as u32).to_be_bytes());
    f.extend_from_slice(&body);
    std::fs::write(path, f).unwrap();
}

fn crc8(bytes: &[u8]) -> u8 {
    let mut crc = 0_u8;
    for &b in bytes {
        crc ^= b;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn crc16(bytes: &[u8]) -> u16 {
    let mut crc = 0_u16;
    for &b in bytes {
        crc ^= u16::from(b) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x8005
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// Stereo 16-bit 44.1 kHz FLAC of verbatim subframes, 4096-frame blocks.
fn write_flac(path: &Path, mono: &[f32]) {
    const BLOCK: usize = 4096;
    let pcm = pcm16(mono);
    let mut f = b"fLaC".to_vec();
    // STREAMINFO, last metadata block.
    f.extend_from_slice(&[0x80, 0, 0, 34]);
    f.extend_from_slice(&(BLOCK as u16).to_be_bytes());
    f.extend_from_slice(&(BLOCK as u16).to_be_bytes());
    f.extend_from_slice(&[0; 6]);
    // 20-bit rate, 3-bit channels-1, 5-bit bits-1, 36-bit total samples.
    let packed: u64 = (44_100_u64 << 44) | (1_u64 << 41) | (15_u64 << 36) | pcm.len() as u64;
    f.extend_from_slice(&packed.to_be_bytes());
    f.extend_from_slice(&[0; 16]);
    for (n, block) in pcm.chunks(BLOCK).enumerate() {
        let mut frame = vec![0xFF, 0xF8];
        // block size code 0b0111 (16-bit value follows), rate code 0b1001 (44.1 kHz)
        frame.push(0x79);
        // channel assignment 0b0001 (stereo, independent), 16 bits (0b100), reserved
        frame.push(0x18);
        assert!(n < 127);
        frame.push(n as u8);
        frame.extend_from_slice(&((block.len() - 1) as u16).to_be_bytes());
        frame.push(crc8(&frame));
        let subframe = [vec![0x02], block.iter().flat_map(|sample| sample.to_be_bytes()).collect()].concat();
        for _ in 0..2 {
            frame.extend_from_slice(&subframe);
        }
        frame.extend_from_slice(&crc16(&frame).to_be_bytes());
        f.extend_from_slice(&frame);
    }
    std::fs::write(path, f).unwrap();
}

fn audio_fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../rbl-audio/tests/fixtures")
        .join(name)
}

fn deck_left(path: &Path, device_rate: u32) -> Vec<f32> {
    let mut streamer = Streamer::open(path, device_rate).unwrap();
    let mut all = Vec::new();
    let mut out = vec![0.0_f32; 2000];
    while !streamer.finished() {
        let frames = streamer.fill(&mut out).unwrap();
        all.extend(out[..frames * 2].chunks(2).map(|f| f[0]));
    }
    all
}

/// First frame of each burst: a frame over 0.2 after at least 0.1 s of quiet.
fn onsets(samples: &[f32], rate: u32) -> Vec<usize> {
    let quiet = rate as usize / 10;
    let mut found = Vec::new();
    let mut last: Option<usize> = None;
    for (i, s) in samples.iter().enumerate() {
        if s.abs() > 0.2 && last.is_none_or(|l| i - l > quiet) {
            found.push(i);
        }
        if s.abs() > 0.2 {
            last = Some(i);
        }
    }
    found
}

fn report(name: &str, rate: u32, deck: &[f32], analysis: &[f32]) -> Vec<i64> {
    let nominal: Vec<i64> = (0..)
        .map(|i| ((BEAT_SECS * (f64::from(i) + 1.0)) * f64::from(rate)).round() as i64)
        .take(5)
        .collect();
    let d = onsets(deck, rate);
    let a = onsets(analysis, rate);
    println!(
        "{name}: deck {:?} analysis {:?} nominal {:?} lens {} {}",
        &d[..d.len().min(5)],
        &a[..a.len().min(5)],
        nominal,
        deck.len(),
        analysis.len()
    );
    assert_eq!(
        d, a,
        "{name}: deck and analysis disagree on where the beats are"
    );
    d.iter().zip(&nominal).map(|(d, n)| *d as i64 - n).collect()
}

fn analysis_mono(path: &Path) -> Vec<f32> {
    rbl_audio::decode_mono(path, None).unwrap().samples
}

/// Every onset sits `expected` frames after its nominal beat, within `tol`.
/// `expected` is the pinned behaviour today, not a claim about what any
/// player or device does; physical device/firmware coverage is UNKNOWN.
fn assert_offsets(name: &str, off: &[i64], expected: i64, tol: i64) {
    assert!(
        off.len() >= 3,
        "{name}: expected at least three onsets, got {off:?}"
    );
    for o in off {
        assert!(
            (o - expected).abs() <= tol,
            "{name}: onset offset {o} is not within {tol} frames of {expected} ({off:?})"
        );
    }
    // The grid must stay a constant shift: no drift from beat to beat.
    let spread = off.iter().max().unwrap() - off.iter().min().unwrap();
    assert!(spread <= 2, "{name}: offsets drift across beats: {off:?}");
}

#[test]
fn pcm_and_flac_land_on_the_beat() {
    let dir = tempfile::tempdir().unwrap();
    let clicks = burst_samples(44_100);
    let wav = dir.path().join("c.wav");
    write_wav(&wav, 44_100, &clicks);
    let aiff = dir.path().join("c.aiff");
    write_aiff(&aiff, &clicks);
    let flac = dir.path().join("c.flac");
    write_flac(&flac, &clicks);
    // Lossless containers carry no padding: the only offset is the onset
    // detector's threshold crossing (~2 frames into the burst's rising sine).
    for (name, path) in [("wav", &wav), ("aiff", &aiff), ("flac", &flac)] {
        let off = report(name, 44_100, &deck_left(path, 44_100), &analysis_mono(path));
        assert_offsets(name, &off, 2, 3);
    }
}

#[test]
fn mp3_pins_current_lame_decode_timeline() {
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("c.wav");
    write_wav(&wav, 44_100, &burst_samples(44_100));
    let mp3 = dir.path().join("c.mp3");
    rbl_audio::compatibility::convert(&wav, &mp3, rbl_audio::compatibility::Format::Mp3).unwrap();
    // Pins RBXport's current behavior only: the 1105-frame LAME delay plus the
    // 1152-frame decoder delay (2257) stay in the timeline, so beat 1 is ~+2259.
    // This is not evidence of stock rekordbox MP3 behavior ([UNKNOWN]: no stock
    // rekordbox analysis yet). The window absorbs encoder-version variance of a
    // few frames.
    let off = report(
        "mp3",
        44_100,
        &deck_left(&mp3, 44_100),
        &analysis_mono(&mp3),
    );
    assert_offsets("mp3", &off, 2259, 40);
}

#[test]
fn aac_and_alac_follow_their_own_declared_timing() {
    // (fixture, expected offset in frames at 22.05 kHz, tolerance)
    let cases: [(&str, i64, i64); 6] = [
        // Edit list / iTunSMPB priming is honoured: onsets land ~+1 (threshold crossing).
        ("clicks-22k-aac-priming.m4a", 1, 2),
        ("clicks-22k-aac-itunes-2112.m4a", 1, 2),
        ("clicks-22k-aac-smpb-only.m4a", 1, 2),
        ("clicks-22k-alac.m4a", 1, 2),
        // A leading empty edit is real media-timeline silence, so beats move later by its length.
        ("clicks-22k-aac-empty-edit.m4a", 5501, 8),
        // Fixture has no edit-list/iTunSMPB metadata; this pins current RBXport behavior,
        // not an intended stock convention.
        ("clicks-22k-aac-no-edit-list.m4a", 1025, 8),
    ];
    for (name, expected, tol) in cases {
        let p = audio_fixture(name);
        let off = report(name, 22_050, &deck_left(&p, 22_050), &analysis_mono(&p));
        assert_offsets(name, &off, expected, tol);
    }
}

/// A packet the AAC decoder reads past the end of is a damaged packet: the
/// deck plays it as the silence it lasts, as the analysis does, and both go
/// on to the end of the file with the beats in the same place. Before, the
/// deck stopped at it.
#[test]
fn a_damaged_packet_is_silence_on_the_deck_as_in_the_analysis() {
    let whole = audio_fixture("clicks-22k-aac-no-edit-list.m4a");
    let mut bytes = std::fs::read(&whole).unwrap();
    // Access unit 21 starts at byte 813 (rbl-audio's damaged_packets.rs
    // finds it from the sample tables); one bit two bytes into it runs
    // symphonia 0.5.5's bit reader past the end of the packet.
    assert_eq!(bytes[813], 0x01, "unit 21 opens with a single channel element");
    bytes[815] ^= 0x01;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("damaged.m4a");
    std::fs::write(&path, bytes).unwrap();
    let deck = deck_left(&path, 22_050);
    let full = deck_left(&whole, 22_050).len();
    assert_eq!(deck.len(), full, "the deck plays on past the damaged packet");
    report("damaged", 22_050, &deck, &analysis_mono(&path));
    // A packet the decoder does not support (bit 0x40 of its first byte makes
    // it a coupling channel element) still stops the deck there, as before.
    let mut bytes = std::fs::read(&whole).unwrap();
    bytes[813] ^= 0x40;
    std::fs::write(&path, bytes).unwrap();
    assert!(deck_left(&path, 22_050).len() < full, "the deck stops at an unsupported packet");
}
