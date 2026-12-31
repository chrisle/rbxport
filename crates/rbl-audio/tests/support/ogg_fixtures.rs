//! Generates the Ogg Vorbis and Ogg Opus test files at test runtime.
//!
//! No Ogg audio is committed. Each helper writes a temporary WAV and invokes
//! `ffmpeg` with `libvorbis` or `libopus`, so tests need `ffmpeg` on PATH.
#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation
)]

use std::path::{Path, PathBuf};
use std::process::Command;

const RATE: u32 = 48_000;
const SECONDS: usize = 2;

#[derive(Clone, Copy, Debug)]
pub enum Codec {
    Vorbis,
    Opus,
}

impl Codec {
    fn name(self) -> &'static str {
        match self {
            Self::Vorbis => "vorbis",
            Self::Opus => "opus",
        }
    }

    fn extension(self) -> &'static str {
        match self {
            Self::Vorbis => "ogg",
            Self::Opus => "opus",
        }
    }

    fn encoder_args(self) -> [&'static str; 3] {
        match self {
            Self::Vorbis => ["-c:a", "libvorbis", "96k"],
            Self::Opus => ["-c:a", "libopus", "96k"],
        }
    }
}

fn write_wav(path: &Path, pcm: &[f32]) {
    let data: Vec<u8> = pcm
        .iter()
        .flat_map(|sample| {
            let v = (sample.clamp(-1.0, 1.0) * 32767.0) as i16;
            [v.to_le_bytes(), v.to_le_bytes()]
        })
        .flatten()
        .collect();
    let mut out = Vec::with_capacity(44 + data.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&u32::try_from(36 + data.len()).unwrap().to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&2_u16.to_le_bytes());
    out.extend_from_slice(&RATE.to_le_bytes());
    out.extend_from_slice(&(RATE * 4).to_le_bytes());
    out.extend_from_slice(&4_u16.to_le_bytes());
    out.extend_from_slice(&16_u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
    out.extend_from_slice(&data);
    std::fs::write(path, out).unwrap();
}

fn run_ffmpeg(source: &Path, output: &Path, codec: Codec, tags: bool) {
    let [codec_flag, encoder, bitrate] = codec.encoder_args();
    let mut command = Command::new("ffmpeg");
    command.args(["-v", "error", "-y", "-i"]).arg(source);
    command.args([codec_flag, encoder, "-b:a", bitrate]);
    if tags {
        for (key, value) in [
            ("TITLE", "Ogg Title"),
            ("ARTIST", "Ogg Artist"),
            ("ALBUM", "Ogg Album"),
            ("GENRE", "House"),
            ("COMMENT", "A comment"),
            ("ORGANIZATION", "Ogg Label"),
            ("INITIALKEY", "Am"),
            ("RELEASEDATE", "2024-03-15"),
            ("TRACKNUMBER", "3"),
            ("DISCNUMBER", "2"),
            ("BPM", "128"),
        ] {
            command.args(["-metadata", &format!("{key}={value}")]);
        }
    }
    command.arg(output);
    let status = command
        .status()
        .unwrap_or_else(|error| panic!("ffmpeg is required to generate Ogg test audio: {error}"));
    assert!(
        status.success(),
        "ffmpeg failed generating {} ({} fixture)",
        output.display(),
        codec.name()
    );
}

/// A 48 kHz stereo 2.0 s click track: 20 ms 1 kHz bursts at 0.5, 1.0, 1.5 s.
/// Exercises Vorbis final-granule end trim and Opus pre-skip/end trim.
pub fn clicks(dir: &Path, codec: Codec) -> PathBuf {
    let mut pcm = vec![0.0_f32; RATE as usize * SECONDS];
    for k in 1..=3 {
        let start = k * RATE as usize / 2;
        for i in 0..RATE as usize / 50 {
            pcm[start + i] = 0.8 * (std::f32::consts::TAU * 1000.0 * i as f32 / RATE as f32).sin();
        }
    }
    let wav = dir.join("clicks.wav");
    write_wav(&wav, &pcm);
    let output = dir.join(format!("clicks-48k.{}", codec.extension()));
    run_ffmpeg(&wav, &output, codec, false);
    output
}

/// A 48 kHz stereo 0.25 s tone carrying Vorbis comments for tag/import tests.
pub fn tagged(dir: &Path, codec: Codec) -> PathBuf {
    let pcm: Vec<f32> = (0..RATE as usize / 4)
        .map(|i| 0.5 * (std::f32::consts::TAU * 440.0 * i as f32 / RATE as f32).sin())
        .collect();
    let wav = dir.join("tagged.wav");
    write_wav(&wav, &pcm);
    let output = dir.join(format!("tagged-48k.{}", codec.extension()));
    run_ffmpeg(&wav, &output, codec, true);
    // ffmpeg maps `COMMENT` to Vorbis `DESCRIPTION`; keep the key as `COMMENT`
    // with a same-length value so only that page's CRC changes.
    patch_comment(&output);
    output
}

fn patch_comment(path: &Path) {
    let mut data = std::fs::read(path).unwrap();
    let old = b"DESCRIPTION=A comment";
    let new = b"COMMENT=A comment yes";
    assert_eq!(old.len(), new.len());
    let at = data
        .windows(old.len())
        .position(|window| window == old)
        .unwrap_or_else(|| panic!("ffmpeg wrote no DESCRIPTION comment in {}", path.display()));
    data[at..at + old.len()].copy_from_slice(new);
    let mut start = 0usize;
    let (page_start, page_end) = loop {
        assert_eq!(&data[start..start + 4], b"OggS");
        let segments = usize::from(data[start + 26]);
        let size = 27 + segments + data[start + 27..start + 27 + segments]
            .iter()
            .map(|&n| usize::from(n))
            .sum::<usize>();
        if start <= at && at < start + size {
            break (start, start + size);
        }
        start += size;
    };
    data[page_start + 22..page_start + 26].fill(0);
    let crc = ogg_crc(&data[page_start..page_end]);
    data[page_start + 22..page_start + 26].copy_from_slice(&crc.to_le_bytes());
    std::fs::write(path, data).unwrap();
}

fn ogg_crc(page: &[u8]) -> u32 {
    let mut crc = 0_u32;
    for &byte in page {
        crc ^= u32::from(byte) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ 0x04C1_1DB7
            } else {
                crc << 1
            };
        }
    }
    crc
}
