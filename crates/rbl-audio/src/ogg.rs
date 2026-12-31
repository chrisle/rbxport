//! Ogg Vorbis and Ogg Opus timeline declarations.
//!
//! Symphonia's Ogg demuxer exposes Vorbis's final granule position and Opus's
//! `OpusHead` as codec parameters, but its timeline handling does not trim:
//! Opus's pre-skip is left in the decoded output and Vorbis's final page
//! granule is only used for its optional gapless packet trim. Analysis,
//! waveform, range export and the deck share the track timeline, so this
//! reads the container's own declaration once and [`crate::timeline`] applies
//! it.
//!
//! Evidence and fixture details: `crates/rbl-audio/tests/fixtures/README.md`
//! and `docs/reference/audio-timeline.md`.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use symphonia::core::codecs::{CodecType, CODEC_TYPE_OPUS, CODEC_TYPE_VORBIS};

use crate::Timeline;

/// The largest an Ogg page body can be: 255 lacing values of 255 bytes.
const MAX_BODY: usize = 255 * 255;
/// The first packet must fit on the first page (the fixed headers are tiny).
const MAX_FIRST_PACKET: usize = 4096;
/// A bounded scan: pages are at least 27 bytes and a physical stream is
/// bounded by the file length, but cap the work for a hostile file.
const MAX_PAGES: u64 = 1_000_000;

#[derive(Clone)]
struct Header {
    flags: u8,
    granule: i64,
    serial: u32,
    segments: usize,
    body_len: usize,
    lacing: [u8; 255],
}

fn read_header(file: &mut File) -> Option<Header> {
    let mut raw = [0u8; 27];
    file.read_exact(&mut raw).ok()?;
    if &raw[..4] != b"OggS" || raw[4] != 0 {
        return None;
    }
    let flags = raw[5];
    let granule = i64::from_le_bytes(raw[6..14].try_into().ok()?);
    let serial = u32::from_le_bytes(raw[14..18].try_into().ok()?);
    let segments = usize::from(raw[26]);
    let mut lacing = [0u8; 255];
    file.read_exact(&mut lacing[..segments]).ok()?;
    let body_len = lacing[..segments].iter().map(|&n| usize::from(n)).sum();
    if body_len > MAX_BODY {
        return None;
    }
    Some(Header { flags, granule, serial, segments, body_len, lacing })
}

fn first_packet(file: &mut File, header: &Header) -> Option<Vec<u8>> {
    let mut body = vec![0u8; header.body_len];
    file.read_exact(&mut body).ok()?;
    let mut at = 0usize;
    let mut packet = Vec::new();
    for &entry in &header.lacing[..header.segments] {
        let end = at.checked_add(usize::from(entry))?;
        if end > body.len() {
            return None;
        }
        packet.extend_from_slice(&body[at..end]);
        if packet.len() > MAX_FIRST_PACKET {
            return None;
        }
        at = end;
        if entry < 255 {
            return Some(packet);
        }
    }
    None
}

fn opus_pre_skip(packet: &[u8]) -> Option<u64> {
    if packet.len() < 19 || &packet[..8] != b"OpusHead" {
        return None;
    }
    // Major version is the upper four bits and must be 0.
    if packet[8] >> 4 != 0 || packet[9] == 0 {
        return None;
    }
    Some(u64::from(u16::from_le_bytes([packet[10], packet[11]])))
}

fn vorbis_ident(packet: &[u8]) -> bool {
    packet.len() >= 30 && packet[0] == 1 && &packet[1..7] == b"vorbis"
}

fn scaled(frames: u64, from: u32, to: u32) -> u64 {
    if from == 0 || from == to {
        return frames;
    }
    let n = u128::from(frames) * u128::from(to);
    u64::try_from((n + u128::from(from / 2)) / u128::from(from)).unwrap_or(u64::MAX)
}

/// The timeline an Ogg Vorbis or Ogg Opus file declares, in frames at
/// `sample_rate`, or `None` for another codec or an unreadable stream.
pub(crate) fn timing(path: &Path, codec: CodecType, sample_rate: u32) -> Option<Timeline> {
    if codec != CODEC_TYPE_OPUS && codec != CODEC_TYPE_VORBIS {
        return None;
    }
    let mut file = File::open(path).ok()?;
    let mut pages = 0u64;
    let mut serial = None;
    let mut pre_skip = 0u64;
    let mut last_granule = None;
    let mut saw_first = false;
    loop {
        if pages >= MAX_PAGES {
            return None;
        }
        pages += 1;
        let header = read_header(&mut file)?;
        if !saw_first {
            if header.flags & 0x02 == 0 {
                return None;
            }
            serial = Some(header.serial);
            let packet = first_packet(&mut file, &header)?;
            match codec {
                CODEC_TYPE_OPUS => pre_skip = opus_pre_skip(&packet)?,
                CODEC_TYPE_VORBIS if vorbis_ident(&packet) => {}
                _ => return None,
            }
            saw_first = true;
            if header.granule >= 0 {
                last_granule = Some(header.granule as u64);
            }
            if header.flags & 0x04 != 0 {
                break;
            }
            continue;
        }
        if Some(header.serial) == serial {
            if header.granule >= 0 {
                last_granule = Some(header.granule as u64);
            }
            if header.flags & 0x04 != 0 {
                break;
            }
        }
        file.seek(SeekFrom::Current(header.body_len as i64)).ok()?;
    }

    if codec == CODEC_TYPE_OPUS {
        let skip = scaled(pre_skip, 48_000, sample_rate);
        let end = last_granule.map(|granule| scaled(granule, 48_000, sample_rate));
        return Some(match end {
            Some(end) if end > skip => Timeline { silence: 0, skip, end: Some(end), cut_at_end: true },
            _ => Timeline { silence: 0, skip, end: None, cut_at_end: false },
        });
    }
    let end = last_granule.filter(|&granule| granule > 0);
    Some(match end {
        Some(end) => Timeline { silence: 0, skip: 0, end: Some(end), cut_at_end: true },
        None => Timeline::default(),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn scaling_a_granule_between_rates_rounds_to_nearest() {
        assert_eq!(scaled(48_000, 48_000, 44_100), 44_100);
        assert_eq!(scaled(312, 48_000, 44_100), 287);
        assert_eq!(scaled(100, 0, 44_100), 100);
    }

    #[test]
    fn a_mismatched_or_truncated_header_is_not_a_timeline() {
        assert_eq!(opus_pre_skip(b"OpusHead"), None);
        let mut head = vec![0u8; 19];
        head[..8].copy_from_slice(b"OpusHead");
        head[8] = 0x10; // major version 1
        assert_eq!(opus_pre_skip(&head), None);
        head[8] = 0;
        head[9] = 1;
        head[10] = 0x38;
        head[11] = 0x01;
        assert_eq!(opus_pre_skip(&head), Some(312));
        assert!(!vorbis_ident(b"not vorbis"));
    }
}
