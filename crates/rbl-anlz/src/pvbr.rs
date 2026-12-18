//! Conservative MP3 frame indexing for the Desktop DAT PVBR seek table.
//! The sampling rule comes from rekordbox 7.2.19 `vbr_tbl_create` at
//! 0x10222c440; a constant-bitrate stream gets no offsets, as rekordbox
//! 7.3.0 writes for one. Physical player behavior remains unverified.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::Section;

const V1: [u32; 16] = [
    0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0,
];
const V2: [u32; 16] = [
    0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0,
];

#[derive(Clone, Copy, PartialEq, Eq)]
struct Shape {
    version: u8,
    rate: u8,
}

fn header(raw: [u8; 4]) -> Option<(Shape, u64, u32, usize)> {
    let [a, b, c, d] = raw;
    if a != 0xff || b & 0xe6 != 0xe2 {
        return None;
    }
    let version = (b >> 3) & 3;
    let rate = (c >> 2) & 3;
    if version == 1 || rate == 3 {
        return None;
    }
    let kbps = if version == 3 { V1 } else { V2 }[usize::from(c >> 4)];
    if kbps == 0 {
        return None;
    }
    let hz = [44_100_u32, 48_000, 32_000][usize::from(rate)]
        / match version {
            3 => 1,
            2 => 2,
            _ => 4,
        };
    let samples = if version == 3 { 1152 } else { 576 };
    let size =
        u64::from(samples / 8) * u64::from(kbps) * 1000 / u64::from(hz) + u64::from((c >> 1) & 1);
    let side_info = match (version == 3, d >> 6 == 3) {
        (true, false) => 32,
        (true, true) | (false, false) => 17,
        _ => 9,
    };
    (size >= 4).then_some((Shape { version, rate }, size, samples, side_info))
}

fn read_at<R: Read + Seek>(reader: &mut R, at: u64, bytes: &mut [u8]) -> Option<()> {
    reader.seek(SeekFrom::Start(at)).ok()?;
    reader.read_exact(bytes).ok()
}

fn frame_at<R: Read + Seek>(reader: &mut R, at: u64, end: u64) -> Option<(Shape, u64, u32, usize)> {
    let mut raw = [0; 4];
    read_at(reader, at, &mut raw)?;
    let parsed = header(raw)?;
    (at.checked_add(parsed.1)? <= end).then_some(parsed)
}

fn id3_start<R: Read + Seek>(reader: &mut R) -> Option<u64> {
    let mut tag = [0; 10];
    read_at(reader, 0, &mut tag)?;
    if &tag[..3] != b"ID3" {
        return Some(0);
    }
    if tag[6..10].iter().any(|byte| byte & 0x80 != 0) {
        return None;
    }
    let size = tag[6..10]
        .iter()
        .fold(0_u64, |value, byte| value * 128 + u64::from(*byte));
    Some(10 + size + if tag[5] & 0x10 != 0 { 10 } else { 0 })
}

/// Return a generated section only when every MPEG Layer III frame is
/// contiguous and valid. Invalid, unsupported and overflowing files retain
/// the zero-table fallback in the author.
pub fn from_reader<R: Read + Seek>(reader: &mut R) -> Option<Section> {
    let mut end = reader.seek(SeekFrom::End(0)).ok()?;
    if end < 24 {
        return None;
    }
    let mut tail = [0; 3];
    if end >= 128 && read_at(reader, end - 128, &mut tail).is_some() && &tail == b"TAG" {
        end -= 128;
    }
    let start = id3_start(reader)?;
    if start >= end {
        return None;
    }
    let search_end = start.saturating_add(0x80000).min(end);
    let first = (start..search_end).find(|&at| {
        let Some((shape, size, _, _)) = frame_at(reader, at, end) else {
            return false;
        };
        let Some(next) = at.checked_add(size) else {
            return false;
        };
        let Some((second, size2, _, _)) = frame_at(reader, next, end) else {
            return false;
        };
        let Some(third_at) = next.checked_add(size2) else {
            return false;
        };
        frame_at(reader, third_at, end)
            .is_some_and(|(third, _, _, _)| shape == second && shape == third)
    })?;
    let (shape, _, samples, side_info) = frame_at(reader, first, end)?;
    let mut starts = Vec::new();
    let mut at = first;
    let (mut smallest, mut largest) = (u64::MAX, 0);
    while at < end {
        let (current, size, _, _) = frame_at(reader, at, end)?;
        if current != shape {
            return None;
        }
        starts.push(u32::try_from(at.checked_sub(first)?).ok()?);
        (smallest, largest) = (smallest.min(size), largest.max(size));
        at = at.checked_add(size)?;
    }
    if at != end || starts.len() < 3 {
        return None;
    }
    let count = u32::try_from(starts.len()).ok()?;
    // Xing/Info and VBRI take the known-frame branch in Desktop, where its
    // independently supplied sample scalar may remain zero.
    let mut marker = [0; 4];
    let xing = read_at(reader, first + 4 + u64::try_from(side_info).ok()?, &mut marker).is_some()
        && (&marker == b"Xing" || &marker == b"Info");
    let vbri = read_at(reader, first + 36, &mut marker).is_some() && &marker == b"VBRI";
    let scalar = if xing || vbri {
        0
    } else {
        count.checked_mul(samples)?
    };
    // With one bitrate throughout, frames differ only by the padding byte
    // and a player finds any frame arithmetically. rekordbox 7.3.0 writes no
    // offsets for such a stream, only the scalar: both 320 kbps demo tracks
    // it ships have 400 zero entries and `count * 1152` [OBS, #1373].
    let constant_bitrate = largest - smallest <= 1;
    let mut payload = Vec::with_capacity(401 * 4);
    for k in 1..=400_u32 {
        let product = count.checked_mul(k)?;
        let offset = if constant_bitrate || product < 3600 {
            0
        } else {
            let index = usize::try_from(product / 400 - 8).ok()?;
            *starts.get(index)?
        };
        payload.extend_from_slice(&offset.to_be_bytes());
    }
    payload.extend_from_slice(&scalar.to_be_bytes());
    Some(Section::new(b"PVBR", vec![0; 4], payload))
}

/// Whether `section` is a `PVBR` with no seek data: every header and table
/// byte zero, which RBXport wrote for every MP3 it analysed before it could
/// index one.
///
/// [OBS static, XDJ-XZ firmware 1.26] The analysis reader loads the 400 seek
/// offsets only when the final word is non-zero (`MAnlz_ReadCueFile4`, PVBR
/// case). The MP3 reader takes a VBR stream's length from a VBRI header, or a
/// Xing header with a frame count (`FileReadMp3::checkXingVbri`), and a CBR
/// stream's by arithmetic. Only a VBR stream with neither header has its
/// frame map and length built from this table (`AbstractFileReadDec::
/// makeMapFileVbrByDb`), which refuses a table whose final word gives fewer
/// than nine frames in total. [ASSUME] For that stream an empty table leaves
/// the length unknown, which matches the missing remaining time in #1373.
/// rekordbox writes a real table for an MP3 it can index.
#[must_use]
pub fn is_empty_table(section: &Section) -> bool {
    section.tag == rbl_core::FourCc::new(b"PVBR")
        && section.header.iter().chain(&section.payload).all(|byte| *byte == 0)
}

pub fn from_path(path: &Path) -> Option<Section> {
    if !path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mp3"))
    {
        return None;
    }
    from_reader(&mut std::fs::File::open(path).ok()?)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::io::Cursor;

    fn mp3(count: usize) -> (Vec<u8>, Vec<u32>) {
        let mut bytes = b"ID3\x04\0\0\0\0\0\x04junk".to_vec();
        bytes.extend_from_slice(b"lead");
        let mut starts = Vec::new();
        for i in 0..count {
            starts.push(u32::try_from(bytes.len() - 18).unwrap());
            let bitrate = [9_u8, 11, 10][i % 3];
            let raw = [0xff, 0xfb, bitrate << 4, 0];
            let (_, size, _, _) = header(raw).unwrap();
            let start = bytes.len();
            bytes.resize(start + usize::try_from(size).unwrap(), 0);
            bytes[start..start + 4].copy_from_slice(&raw);
        }
        (bytes, starts)
    }

    fn word(section: &Section, k: usize) -> u32 {
        u32::from_be_bytes(section.payload[k * 4..k * 4 + 4].try_into().unwrap())
    }

    #[test]
    fn pvbr_uses_guarded_frame_offsets_relative_to_first_sync() {
        let (bytes, starts) = mp3(40);
        let section = from_reader(&mut Cursor::new(bytes)).unwrap();
        assert_eq!(section.len_header(), 16);
        assert_eq!(section.len_tag(), 1620);
        for k in 1..=400_usize {
            let product = 40 * k;
            let expected = if product < 3600 {
                0
            } else {
                starts[product / 400 - 8]
            };
            assert_eq!(word(&section, k - 1), expected, "bucket {k}");
        }
        assert_eq!(word(&section, 400), 40 * 1152);
        assert_eq!(word(&section, 89), starts[1]);
    }

    #[test]
    fn pvbr_guard_and_id3v1_boundary() {
        let (eight, _) = mp3(8);
        let section = from_reader(&mut Cursor::new(eight)).unwrap();
        assert!(section.payload[..1600].iter().all(|b| *b == 0));
        let (mut nine, starts) = mp3(9);
        nine.extend_from_slice(b"TAG");
        nine.resize(nine.len() + 125, 0);
        let section = from_reader(&mut Cursor::new(nine)).unwrap();
        assert_eq!(word(&section, 398), 0);
        assert_eq!(word(&section, 399), starts[1]);
    }

    #[test]
    fn pvbr_rejects_broken_and_unsupported_streams() {
        let (mut broken, _) = mp3(12);
        broken.truncate(broken.len() - 1);
        assert!(from_reader(&mut Cursor::new(broken)).is_none());
        let (mut broken, starts) = mp3(12);
        broken[18 + usize::try_from(starts[6]).unwrap()] = 0;
        assert!(from_reader(&mut Cursor::new(broken)).is_none());
        let (mut free, starts) = mp3(12);
        free[18 + usize::try_from(starts[6]).unwrap() + 2] = 0;
        assert!(from_reader(&mut Cursor::new(free)).is_none());
        assert!(from_reader(&mut Cursor::new(b"not an MP3".to_vec())).is_none());
    }

    #[test]
    fn pvbr_uses_zero_scalar_for_xing_branch() {
        let (mut bytes, _) = mp3(12);
        bytes[18 + 36..18 + 40].copy_from_slice(b"Xing");
        let section = from_reader(&mut Cursor::new(bytes)).unwrap();
        assert_eq!(word(&section, 400), 0);
    }

    #[test]
    fn authored_dat_uses_generated_table_and_keeps_vendor_table() {
        let (bytes, _) = mp3(40);
        let generated = from_reader(&mut Cursor::new(bytes)).unwrap();
        let waves = crate::RekordboxWaves::default();
        let fresh = crate::encode::author_with_rekordbox_waves_and_pvbr(
            "?/test.mp3",
            &[],
            &waves,
            crate::Existing::default(),
            Some(&generated),
        );
        let parsed = crate::parse(&fresh.dat).unwrap();
        assert_eq!(parsed.section(b"PVBR"), Some(&generated));

        let mut vendor = parsed.clone();
        vendor
            .sections
            .iter_mut()
            .find(|s| s.tag == rbl_core::FourCc::new(b"PVBR"))
            .unwrap()
            .payload[0] = 42;
        let updated = crate::encode::author_with_rekordbox_waves_and_pvbr(
            "?/test.mp3",
            &[],
            &waves,
            crate::Existing {
                dat: Some(&vendor),
                ..crate::Existing::default()
            },
            Some(&generated),
        );
        let updated = crate::parse(&updated.dat).unwrap();
        assert_eq!(updated.section(b"PVBR"), vendor.section(b"PVBR"));
    }

    /// rekordbox 7.3.0's tables for its two 320 kbps demo tracks: no
    /// offsets, scalar `count * 1152` (7,604,352 and 5,647,104) [OBS, #1373].
    #[test]
    fn constant_bitrate_stream_gets_only_the_scalar() {
        let mut bytes = Vec::new();
        for i in 0..6601 {
            // 320 kbps at 44.1 kHz, the padding bit on every other frame.
            let raw = [0xff, 0xfb, 0xe0 | if i % 2 == 0 { 2 } else { 0 }, 0];
            let (_, size, _, _) = header(raw).unwrap();
            let start = bytes.len();
            bytes.resize(start + usize::try_from(size).unwrap(), 0);
            bytes[start..start + 4].copy_from_slice(&raw);
        }
        let section = from_reader(&mut Cursor::new(bytes)).unwrap();
        assert!(section.payload[..1600].iter().all(|b| *b == 0));
        assert_eq!(word(&section, 400), 7_604_352);
        assert!(!is_empty_table(&section));
    }

    #[test]
    fn reanalysis_replaces_an_earlier_empty_table() {
        let (bytes, _) = mp3(40);
        let generated = from_reader(&mut Cursor::new(bytes)).unwrap();
        let waves = crate::RekordboxWaves::default();
        let stale = crate::encode::author_with_rekordbox_waves_and_pvbr(
            "?/test.mp3", &[], &waves, crate::Existing::default(), None,
        );
        let stale = crate::parse(&stale.dat).unwrap();
        assert!(is_empty_table(stale.section(b"PVBR").unwrap()));
        let author = |pvbr| {
            let files = crate::encode::author_with_rekordbox_waves_and_pvbr(
                "?/test.mp3", &[], &waves,
                crate::Existing { dat: Some(&stale), ..crate::Existing::default() }, pvbr,
            );
            crate::parse(&files.dat).unwrap().section(b"PVBR").cloned().unwrap()
        };
        assert_eq!(author(Some(&generated)), generated);
        assert!(is_empty_table(&author(None)));
        assert!(!is_empty_table(&generated));
    }
}
