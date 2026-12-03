//! Where an AAC track in an MP4 starts and ends, from the file's own timing.
//!
//! An AAC encoder prepends priming samples, and an MP4 says where the music
//! really begins in two places: the track's edit list (`edts`/`elst`), whose
//! first real edit starts `media_time` into the decoded stream and lasts
//! `segment_duration`, and, in files iTunes wrote, an `iTunSMPB` tag naming
//! the same delay, the padding and the true length. A player that honours
//! either starts at the music. symphonia 0.5.5 reads neither (its MP4 reader
//! only passes the `mdhd` duration on as the frame count), so every decode
//! through it starts a whole priming late, and every beat, cue and waveform
//! column built on that decode sits that late on the file's own timeline.
//!
//! This reads that timing so the decoders can apply it. It is the
//! container's own declaration, nothing about any DJ software is inferred: see
//! `crates/rbl-audio/tests/fixtures/README.md` for what was observed and what
//! is not known. Only the plain case is acted on; anything the container
//! could mean in more than one way is left untouched, as before:
//!
//! - one optional leading empty edit (`media_time` -1), then exactly one
//!   normal edit at rate 1.0. More edits are an edit of the music, not a
//!   priming, and are ignored.
//! - `segment_duration` is in the *movie* timescale (`mvhd`), `media_time`
//!   and the track duration in the *media* timescale (`mdhd`); both are
//!   converted to sample frames at the decoded rate, so a timescale that is
//!   not the sample rate is handled.
//! - a leading empty edit is a delay before the audio, so it is used only when
//!   it is no longer than the media duration `mdhd` declares; a file claiming
//!   more silence than audio (or no media duration to compare with) has its
//!   edit list ignored rather than trusted with an unbounded length.
//! - `iTunSMPB` is used only when there is no usable edit list; the edit
//!   list is what a container-honouring player follows.
//!
//! Raw ADTS `.aac` has no boxes and is never touched: [`aac_timing`] returns
//! `None` for anything that does not open with an `ftyp` box.

use std::io::{Read, Seek, SeekFrom};

/// A `moov` bigger than this is not read; the file is left as symphonia has it.
const MAX_MOOV: u64 = 64 << 20;
/// Top-level boxes looked at before giving up on finding `moov`.
const MAX_TOP_BOXES: usize = 4096;

/// An AAC track's timeline against what symphonia decodes, in frames at the
/// decoded sample rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Mp4Timing {
    /// Frames of silence the track opens with: a leading empty edit.
    pub silence: u64,
    /// Decoded frames to drop first: the declared encoder priming.
    pub skip: u64,
    /// Where the decoded stream ends, counted from its start (priming
    /// included), when the container says.
    pub end: Option<u64>,
    /// `end` is a declared valid length to cut at, not just the media duration.
    pub cut_at_end: bool,
}

/// The timing of the first audio track of an MP4, or `None` when the reader
/// is not an MP4 this can read. `sample_rate` is the rate symphonia decodes at.
pub fn aac_timing<R: Read + Seek>(reader: &mut R, sample_rate: u32) -> Option<Mp4Timing> {
    let moov = read_moov(reader)?;
    timing_in(&moov, sample_rate)
}

fn read_moov<R: Read + Seek>(reader: &mut R) -> Option<Vec<u8>> {
    let length = reader.seek(SeekFrom::End(0)).ok()?;
    let mut at = 0u64;
    for index in 0..MAX_TOP_BOXES {
        reader.seek(SeekFrom::Start(at)).ok()?;
        let mut header = [0u8; 16];
        let got = read_up_to(reader, &mut header).ok()?;
        let (kind, header_len, size) = box_header(&header[..got], length - at)?;
        if index == 0 && &kind != b"ftyp" {
            return None;
        }
        if &kind == b"moov" {
            let body = size.checked_sub(header_len)?;
            if body > MAX_MOOV {
                return None;
            }
            reader.seek(SeekFrom::Start(at + header_len)).ok()?;
            let mut bytes = vec![0u8; usize::try_from(body).ok()?];
            reader.read_exact(&mut bytes).ok()?;
            return Some(bytes);
        }
        at = at.checked_add(size)?;
        if at >= length {
            return None;
        }
    }
    None
}

fn read_up_to<R: Read>(reader: &mut R, buffer: &mut [u8]) -> std::io::Result<usize> {
    let mut got = 0;
    while got < buffer.len() {
        let n = reader.read(&mut buffer[got..])?;
        if n == 0 {
            break;
        }
        got += n;
    }
    Ok(got)
}

/// A box's type, header length and total size, from the bytes at its start;
/// `remaining` is how many bytes the file has from here, for a size of zero.
fn box_header(bytes: &[u8], remaining: u64) -> Option<([u8; 4], u64, u64)> {
    let size = u64::from(u32::from_be_bytes(bytes.get(..4)?.try_into().ok()?));
    let kind: [u8; 4] = bytes.get(4..8)?.try_into().ok()?;
    let (header, size) = match size {
        0 => (8, remaining),
        1 => (16, u64::from_be_bytes(bytes.get(8..16)?.try_into().ok()?)),
        n => (8, n),
    };
    (size >= header && size <= remaining).then_some((kind, header, size))
}

/// The child boxes of a container's payload.
fn children(mut data: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    std::iter::from_fn(move || {
        let (kind, header, size) = box_header(data, data.len() as u64)?;
        let payload = data.get(usize::try_from(header).ok()?..usize::try_from(size).ok()?)?;
        data = data.get(usize::try_from(size).ok()?..)?;
        Some((kind, payload))
    })
}

fn child(data: &[u8], kind: [u8; 4]) -> Option<&[u8]> {
    children(data).find(|(k, _)| *k == kind).map(|(_, payload)| payload)
}

fn be32(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

fn be64(data: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(data.get(at..at + 8)?.try_into().ok()?))
}

/// `(timescale, duration)` of an `mvhd` or `mdhd` payload.
fn timescale_and_duration(payload: &[u8]) -> Option<(u32, u64)> {
    match payload.first()? {
        0 => Some((be32(payload, 12)?, u64::from(be32(payload, 16)?))),
        1 => Some((be32(payload, 20)?, be64(payload, 24)?)),
        _ => None,
    }
}

/// `ticks` of a `timescale` as frames at `rate`, rounded to the nearest.
fn frames(ticks: u64, timescale: u32, rate: u32) -> Option<u64> {
    if timescale == 0 {
        return None;
    }
    let scaled = (u128::from(ticks) * u128::from(rate) + u128::from(timescale / 2)) / u128::from(timescale);
    u64::try_from(scaled).ok()
}

/// One edit's `(segment_duration, media_time)`, with the rate as the box
/// declares it checked to be exactly 1.0.
fn edits(elst: &[u8]) -> Option<Vec<(u64, i64)>> {
    let version = *elst.first()?;
    let count = usize::try_from(be32(elst, 4)?).ok()?;
    let width = if version == 1 { 20 } else { 12 };
    let mut out = Vec::new();
    for index in 0..count.min(elst.len() / width) {
        let at = 8 + index * width;
        let (duration, media_time, rate_at) = match version {
            0 => (u64::from(be32(elst, at)?), i64::from(i32::from_be_bytes(elst.get(at + 4..at + 8)?.try_into().ok()?)), at + 8),
            1 => (be64(elst, at)?, i64::from_be_bytes(elst.get(at + 8..at + 16)?.try_into().ok()?), at + 16),
            _ => return None,
        };
        if be32(elst, rate_at)? != 0x0001_0000 {
            return None;
        }
        out.push((duration, media_time));
    }
    (out.len() == count).then_some(out)
}

/// `iTunSMPB` as `(delay, padding, length)`, in samples, from the first
/// `ilst` found under `moov`'s `udta`/`meta` (or `meta` directly).
fn itunes_smpb(moov: &[u8]) -> Option<(u64, u64, u64)> {
    let meta = child(moov, *b"udta").and_then(|udta| child(udta, *b"meta")).or_else(|| child(moov, *b"meta"))?;
    let ilst = child(meta.get(4..)?, *b"ilst")?;
    children(ilst).filter(|(kind, _)| kind == b"----").find_map(|(_, item)| {
        let name = child(item, *b"name")?;
        if name.get(4..)? != b"iTunSMPB" {
            return None;
        }
        let data = child(item, *b"data")?;
        let text = std::str::from_utf8(data.get(8..)?).ok()?;
        let mut fields = text.split_whitespace().map(|f| u64::from_str_radix(f, 16).ok());
        let (_, delay, padding, length) = (fields.next()??, fields.next()??, fields.next()??, fields.next()??);
        Some((delay, padding, length))
    })
}

fn timing_in(moov: &[u8], rate: u32) -> Option<Mp4Timing> {
    if rate == 0 {
        return None;
    }
    let movie_scale = child(moov, *b"mvhd").and_then(timescale_and_duration).map_or(0, |(scale, _)| scale);
    let trak = children(moov).filter(|(k, _)| k == b"trak").map(|(_, t)| t).find(|trak| {
        child(trak, *b"mdia")
            .and_then(|mdia| child(mdia, *b"hdlr"))
            .and_then(|hdlr| hdlr.get(8..12))
            .is_some_and(|handler| handler == b"soun")
    })?;
    let mdia = child(trak, *b"mdia")?;
    let (media_scale, media_duration) = timescale_and_duration(child(mdia, *b"mdhd")?)?;
    let media_end = if media_duration == 0 { None } else { frames(media_duration, media_scale, rate) };

    // The edit list, when it is the plain case.
    let from_edits = child(trak, *b"edts").and_then(|edts| child(edts, *b"elst")).and_then(edits).and_then(|list| {
        let first_real = list.iter().position(|&(_, media_time)| media_time != -1)?;
        let (leading, real) = list.split_at(first_real);
        let [(duration, media_time)] = real else { return None };
        if *media_time < 0 || leading.iter().any(|&(_, media_time)| media_time != -1) {
            return None;
        }
        let silence = leading.iter().try_fold(0u64, |sum, &(d, _)| sum.checked_add(frames(d, movie_scale, rate)?))?;
        // The opening silence is a delay before the track's audio, so it is
        // believed only when it is no longer than that audio: it must be
        // related to a media duration the file itself declares. A longer one
        // (or one with no media duration to measure it against) is a damaged
        // or hostile edit list, not a delay, and the list is not used.
        if silence > 0 && media_end.is_none_or(|end| silence > end) {
            return None;
        }
        let skip = frames(u64::try_from(*media_time).ok()?, media_scale, rate)?;
        // A zero duration says nothing about the length.
        let valid = if *duration == 0 { None } else { Some(frames(*duration, movie_scale, rate)?) };
        Some((silence, skip, valid))
    });
    let untouched = Mp4Timing { end: media_end, ..Mp4Timing::default() };
    let Some((silence, skip, valid)) = from_edits.or_else(|| {
        let (delay, _, length) = itunes_smpb(moov)?;
        (length > 0).then_some((0, delay, Some(length)))
    }) else {
        return Some(untouched);
    };

    // The priming cannot be longer than the media it is part of.
    if media_end.is_some_and(|end| skip > end) {
        return Some(untouched);
    }
    let declared = valid.and_then(|valid| skip.checked_add(valid));
    let end = match (declared, media_end) {
        (Some(declared), Some(total)) => Some(declared.min(total)),
        (declared, total) => declared.or(total),
    };
    Some(Mp4Timing { silence, skip, end, cut_at_end: declared.is_some() })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::similar_names, clippy::trivially_copy_pass_by_ref)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn boxed(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = (u32::try_from(payload.len() + 8).unwrap()).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }

    fn header(movie_scale: u32, media_scale: u32, media_duration: u32) -> (Vec<u8>, Vec<u8>) {
        let mut mvhd = vec![0u8; 12];
        mvhd.extend_from_slice(&movie_scale.to_be_bytes());
        mvhd.extend_from_slice(&0u32.to_be_bytes());
        let mut mdhd = vec![0u8; 12];
        mdhd.extend_from_slice(&media_scale.to_be_bytes());
        mdhd.extend_from_slice(&media_duration.to_be_bytes());
        (boxed(b"mvhd", &mvhd), boxed(b"mdhd", &mdhd))
    }

    fn elst(entries: &[(u32, i32)], rate: u32) -> Vec<u8> {
        let mut body = vec![0, 0, 0, 0];
        body.extend_from_slice(&u32::try_from(entries.len()).unwrap().to_be_bytes());
        for (duration, media_time) in entries {
            body.extend_from_slice(&duration.to_be_bytes());
            body.extend_from_slice(&media_time.to_be_bytes());
            body.extend_from_slice(&rate.to_be_bytes());
        }
        boxed(b"edts", &boxed(b"elst", &body))
    }

    fn smpb(delay: u32, padding: u32, length: u64) -> Vec<u8> {
        let text = format!(" 00000000 {delay:08X} {padding:08X} {length:016X} 00000000");
        let mut data = vec![0, 0, 0, 1, 0, 0, 0, 0];
        data.extend_from_slice(text.as_bytes());
        let mut item = boxed(b"mean", b"\0\0\0\0com.apple.iTunes");
        item.extend(boxed(b"name", b"\0\0\0\0iTunSMPB"));
        item.extend(boxed(b"data", &data));
        boxed(b"udta", &boxed(b"meta", &[vec![0; 4], boxed(b"ilst", &boxed(b"----", &item))].concat()))
    }

    fn file(movie: u32, media: u32, duration: u32, edit: Option<Vec<u8>>, tags: Option<Vec<u8>>) -> Cursor<Vec<u8>> {
        let (mvhd, mdhd) = header(movie, media, duration);
        let hdlr = boxed(b"hdlr", &[&[0u8; 8][..], b"soun", &[0u8; 12]].concat());
        let mdia = boxed(b"mdia", &[mdhd, hdlr].concat());
        let trak = boxed(b"trak", &[edit.unwrap_or_default(), mdia].concat());
        let mut bytes = boxed(b"ftyp", b"M4A \0\0\0\0");
        bytes.extend(boxed(b"mdat", &[0; 16]));
        bytes.extend(boxed(b"moov", &[mvhd, trak, tags.unwrap_or_default()].concat()));
        Cursor::new(bytes)
    }

    #[test]
    fn priming_and_valid_length_come_from_the_edit_list() {
        let mut f = file(22_050, 22_050, 46_080, Some(elst(&[(44_100, 1_024)], 0x10000)), None);
        let t = aac_timing(&mut f, 22_050).unwrap();
        assert_eq!(t, Mp4Timing { silence: 0, skip: 1_024, end: Some(45_124), cut_at_end: true });
    }

    #[test]
    fn timescales_are_converted_to_sample_frames() {
        // Movie in milliseconds, media in 90 kHz ticks, decoded at 44.1 kHz.
        let mut f = file(1_000, 90_000, 180_000, Some(elst(&[(500, -1), (1_000, 4_500)], 0x10000)), None);
        let t = aac_timing(&mut f, 44_100).unwrap();
        assert_eq!(t.silence, 22_050);
        assert_eq!(t.skip, 2_205);
        assert_eq!(t.end, Some(2_205 + 44_100));
    }

    #[test]
    fn a_file_without_an_edit_list_is_left_as_decoded() {
        let mut f = file(22_050, 22_050, 46_080, None, None);
        let t = aac_timing(&mut f, 22_050).unwrap();
        assert_eq!(t, Mp4Timing { silence: 0, skip: 0, end: Some(46_080), cut_at_end: false });
    }

    #[test]
    fn itunes_smpb_is_used_without_an_edit_list_and_loses_to_one() {
        let mut f = file(22_050, 22_050, 47_104, None, Some(smpb(2_112, 892, 44_100)));
        let t = aac_timing(&mut f, 22_050).unwrap();
        assert_eq!((t.skip, t.end, t.cut_at_end), (2_112, Some(46_212), true));
        let mut both = file(22_050, 22_050, 46_080, Some(elst(&[(44_100, 1_024)], 0x10000)), Some(smpb(2_112, 892, 44_100)));
        assert_eq!(aac_timing(&mut both, 22_050).unwrap().skip, 1_024);
    }

    #[test]
    fn anything_but_the_plain_edit_is_ignored() {
        for edits in [
            vec![(100, 0), (100, 5_000)],  // a cut, not a priming
            vec![(100, -1)],                // only silence
            vec![(100, -5)],                // not a time
        ] {
            let mut f = file(22_050, 22_050, 46_080, Some(elst(&edits, 0x10000)), None);
            assert_eq!(aac_timing(&mut f, 22_050).unwrap().skip, 0, "{edits:?}");
        }
        let mut slow = file(22_050, 22_050, 46_080, Some(elst(&[(44_100, 1_024)], 0x8000)), None);
        assert_eq!(aac_timing(&mut slow, 22_050).unwrap().skip, 0);
        let mut longer = file(22_050, 22_050, 500, Some(elst(&[(44_100, 1_024)], 0x10000)), None);
        assert_eq!(aac_timing(&mut longer, 22_050).unwrap().skip, 0, "priming past the media");
    }

    /// A version-1 `elst` entry list, where durations are 64 bits.
    fn elst_v1(entries: &[(u64, i64)]) -> Vec<u8> {
        let mut body = vec![1, 0, 0, 0];
        body.extend_from_slice(&u32::try_from(entries.len()).unwrap().to_be_bytes());
        for (duration, media_time) in entries {
            body.extend_from_slice(&duration.to_be_bytes());
            body.extend_from_slice(&media_time.to_be_bytes());
            body.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        }
        boxed(b"edts", &boxed(b"elst", &body))
    }

    #[test]
    fn a_leading_silence_is_believed_only_up_to_the_media_it_precedes() {
        // 2 s of media at 22,050 Hz; 0.5 s of silence is a plausible delay.
        let mut ok = file(22_050, 22_050, 44_100, Some(elst(&[(11_025, -1), (44_100, 1_024)], 0x10000)), None);
        assert_eq!(aac_timing(&mut ok, 22_050).unwrap().silence, 11_025);
        // As long as the media itself is still allowed; one frame more is not.
        let mut edge = file(22_050, 22_050, 44_100, Some(elst(&[(44_100, -1), (44_100, 1_024)], 0x10000)), None);
        assert_eq!(aac_timing(&mut edge, 22_050).unwrap().silence, 44_100);
        let mut over = file(22_050, 22_050, 44_100, Some(elst(&[(44_101, -1), (44_100, 1_024)], 0x10000)), None);
        assert_eq!(aac_timing(&mut over, 22_050).unwrap(), Mp4Timing { end: Some(44_100), ..Mp4Timing::default() });
    }

    #[test]
    fn extreme_leading_silences_are_ignored_not_allocated() {
        let untouched = Mp4Timing { end: Some(44_100), ..Mp4Timing::default() };
        // Version 0: the largest 32-bit duration, alone and split over entries.
        for edits in [vec![(u32::MAX, -1), (44_100, 1_024)], vec![(u32::MAX, -1), (u32::MAX, -1), (44_100, 1_024)]] {
            let mut f = file(22_050, 22_050, 44_100, Some(elst(&edits, 0x10000)), None);
            assert_eq!(aac_timing(&mut f, 22_050).unwrap(), untouched, "{edits:?}");
        }
        // A movie timescale far coarser than the media's multiplies the duration.
        let mut fine = file(1, 22_050, 44_100, Some(elst(&[(u32::MAX, -1), (44_100, 1_024)], 0x10000)), None);
        assert_eq!(aac_timing(&mut fine, 22_050).unwrap().silence, 0);
        // Version 1: full 64-bit durations, including ones that overflow a sum.
        for edits in [vec![(u64::MAX, -1), (44_100, 1_024)], vec![(1 << 40, -1), (44_100, 1_024)], vec![(u64::MAX / 2, -1), (u64::MAX / 2, -1), (44_100, 1_024)]] {
            let mut f = file(22_050, 22_050, 44_100, None, None);
            // Same file with the version-1 list spliced in front of the `mdia`.
            let mut bytes = f.get_ref().clone();
            let at = bytes.windows(4).position(|w| w == b"trak").unwrap() + 4;
            let list = elst_v1(&edits);
            bytes.splice(at..at, list.iter().copied());
            // Grow the enclosing `trak` and `moov` sizes.
            for kind in [b"trak", b"moov"] {
                let pos = bytes.windows(4).position(|w| w == kind).unwrap() - 4;
                let size = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap()) + u32::try_from(list.len()).unwrap();
                bytes[pos..pos + 4].copy_from_slice(&size.to_be_bytes());
            }
            f = Cursor::new(bytes);
            assert_eq!(aac_timing(&mut f, 22_050).unwrap(), untouched, "{edits:?}");
        }
    }

    #[test]
    fn a_leading_silence_with_no_media_duration_to_measure_it_is_ignored() {
        let mut f = file(22_050, 22_050, 0, Some(elst(&[(11_025, -1), (44_100, 1_024)], 0x10000)), None);
        assert_eq!(aac_timing(&mut f, 22_050).unwrap().silence, 0);
    }

    #[test]
    fn what_is_not_an_mp4_is_not_read() {
        let adts = vec![0xFF, 0xF1, 0x5C, 0x40, 0x01, 0x1F, 0xFC, 0x21, 0x00, 0x49, 0x90, 0x02];
        assert_eq!(aac_timing(&mut Cursor::new(adts), 44_100), None);
        assert_eq!(aac_timing(&mut Cursor::new(Vec::new()), 44_100), None);
        assert_eq!(aac_timing(&mut file(1, 1, 1, None, None), 0), None);
    }
}
