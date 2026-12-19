//! Where a decode stops: at the end of the file, or at a packet symphonia
//! cannot decode on past.
//!
//! A packet that fails with a decode error or an I/O error is undecodeable,
//! and decoding may go on with the next one; any other error is
//! unrecoverable [DOC: symphonia-core 0.5.5 `Decoder::decode`]. So is an
//! error from the demuxer [DOC: symphonia-core 0.5.5
//! `FormatReader::next_packet`], other than the unexpected end of file its
//! readers end a stream with (`errors::end_of_stream_error`). A damaged
//! packet is played as the silence it lasts; an unrecoverable error fails the
//! decode. Before, any error but a decode error ended the decode as if the
//! file ended there, and the analysis saved the shorter decode as the track's
//! length and grid.
//!
//! The damage is made by hand in two generated fixtures (see
//! `tests/fixtures/README.md`): `clicks-22k-aac-no-edit-list.m4a`, 45 AAC-LC
//! access units of 1,024 frames in one chunk, and the raw ADTS `clicks-22k.aac`.
#![allow(clippy::unwrap_used, reason = "test fixtures")]

use std::path::PathBuf;

/// The frames one access unit of the fixture decodes to.
const UNIT: usize = 1_024;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

/// Where access unit `unit` of a one-chunk MP4 starts: the chunk's offset
/// (`stco`) and the sizes (`stsz`) of the units before it.
fn access_unit(bytes: &[u8], unit: usize) -> usize {
    let be32 = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
    // fourcc, version+flags, entry count, then the chunk offsets.
    let stco = bytes.windows(4).position(|w| w == b"stco").unwrap();
    assert_eq!(be32(stco + 8), 1, "the fixture is one chunk");
    // fourcc, version+flags, one size for all (0: each listed), count, then the sizes.
    let stsz = bytes.windows(4).position(|w| w == b"stsz").unwrap();
    be32(stco + 12) + (0..unit).map(|i| be32(stsz + 16 + 4 * i)).sum::<usize>()
}

/// The fixture with the bits set in `flip` inverted in byte `offset` of
/// access unit `unit`.
fn damaged(unit: usize, offset: usize, flip: u8) -> (tempfile::TempDir, PathBuf) {
    let mut bytes = std::fs::read(fixture("clicks-22k-aac-no-edit-list.m4a")).unwrap();
    let at = access_unit(&bytes, unit) + offset;
    bytes[at] ^= flip;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("damaged.m4a");
    std::fs::write(&path, bytes).unwrap();
    (dir, path)
}

/// [OBS 2026-12-19] One flipped bit that turns an AAC element id into a
/// coupling channel element fails the whole decode: symphonia 0.5.5 reports
/// that element as an unsupported feature, not as a damaged packet. Before,
/// the decode returned the 21 units before it as the whole file.
#[test]
fn a_flipped_bit_read_as_a_coupling_channel_element_fails_the_decode() {
    // Unit 21 opens with a single channel element, id 0: 0x40 makes the id 2.
    let (_dir, path) = damaged(21, 0, 0x40);
    let decoded = rbl_audio::decode_mono(&path, None).map(|audio| audio.samples.len());
    assert!(matches!(&decoded, Err(e) if e.to_string().contains("coupling channel element")), "{decoded:?}");
}

/// [OBS 2026-12-19] symphonia 0.5.5's ADTS reader refuses a frame header that
/// declares more than one raw data block. Raw ADTS declares no length, so
/// nothing tells that error from bytes after the audio: it ends the decode
/// there, as before, and does not fail it. (A reader error short of a
/// declared length fails the decode: see the unit test of a read that fails.)
#[test]
fn a_frame_the_raw_adts_reader_refuses_ends_the_decode_as_before() {
    let mut bytes = std::fs::read(fixture("clicks-22k.aac")).unwrap();
    // Each header holds its frame's length, header included: 13 bits from
    // the last two of byte 3.
    let length = |at: usize| {
        (usize::from(bytes[at + 3] & 0x03) << 11) | (usize::from(bytes[at + 4]) << 3) | usize::from(bytes[at + 5] >> 5)
    };
    let at = (0..21).fold(0, |at, _| at + length(at));
    assert_eq!(&bytes[at..at + 2], &[0xFF, 0xF1], "frame 21's header");
    // The header's last two bits: the frame's raw data blocks, less one.
    bytes[at + 6] |= 0x01;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("damaged.aac");
    std::fs::write(&path, bytes).unwrap();
    let decoded = rbl_audio::decode_mono(&path, None).map(|audio| audio.samples.len());
    assert!(matches!(decoded, Ok(frames) if frames == 21 * UNIT), "{decoded:?}");
}

/// [OBS 2026-12-19] one flipped bit early in unit 21 runs symphonia 0.5.5's bit
/// reader past the end of the packet, an I/O error for that packet. Before,
/// the decode ended there.
#[test]
fn a_packet_that_runs_out_of_bits_is_silence_in_its_place() {
    let whole = rbl_audio::decode_mono(&fixture("clicks-22k-aac-no-edit-list.m4a"), None).unwrap().samples;
    let (_dir, path) = damaged(21, 2, 0x01);
    let audio = rbl_audio::decode_mono(&path, None).unwrap().samples;
    assert_eq!(audio.len(), whole.len(), "the decode goes on past the damaged packet");
    assert!(audio[21 * UNIT..22 * UNIT].iter().all(|&s| s == 0.0), "the damaged packet is silence");
    // Unit 22 overlaps the silence; from unit 23 on nothing has moved.
    assert_eq!(audio[23 * UNIT..], whole[23 * UNIT..]);
}

/// The raw ADTS fixture with every frame's payload cut to one zero byte. The
/// byte opens a single channel element and its tag, and the decoder runs out
/// of bits reading the gain after it: an I/O error for every packet.
fn no_packet_decodes() -> (tempfile::TempDir, PathBuf) {
    let bytes = std::fs::read(fixture("clicks-22k.aac")).unwrap();
    let mut out = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        assert_eq!(&bytes[at..at + 2], &[0xFF, 0xF1], "a frame header");
        // The frame's length, header included: 13 bits from the last two of
        // byte 3.
        let length =
            (usize::from(bytes[at + 3] & 0x03) << 11) | (usize::from(bytes[at + 4]) << 3) | usize::from(bytes[at + 5] >> 5);
        let mut header = bytes[at..at + 7].to_vec();
        header[3] &= !0x03;
        header[4] = 0x01;
        header[5] &= 0x1F;
        out.extend_from_slice(&header);
        out.push(0x00);
        at += length;
    }
    written("silent.aac", &out)
}

/// A file none of whose packets decodes fails with "decoded no samples": it
/// is not a track of silence as long as the file. Each packet on its own is
/// damaged and plays as silence; none of them is music. Before, this file
/// failed the same way, since its decoder I/O errors ended the decode.
#[test]
fn a_file_in_which_no_packet_decodes_fails() {
    let (_dir, path) = no_packet_decodes();
    let decoded = rbl_audio::decode_mono(&path, None).map(|audio| audio.samples.len());
    assert!(matches!(&decoded, Err(e) if e.to_string().contains("decoded no samples")), "{decoded:?}");
    // The analysis reads the stream itself and asks it why it ended.
    let mut stream = rbl_audio::MonoStream::open(&path).unwrap();
    while stream.next_chunk().is_some() {}
    let failure = stream.take_failure().map(|e| e.to_string());
    assert!(failure.as_deref().is_some_and(|e| e.contains("decoded no samples")), "{failure:?}");
}

/// Every fixture still decodes to the frames it did before a decode could
/// fail [OBS 2026-12-19, on 27a6a1be]. The no-edit-list M4A, the ADTS, ALAC,
/// FLAC and MP3 files are read to their end of stream; the other five stop at
/// the valid length their edit list or `iTunSMPB` declares, before it.
#[test]
fn every_fixture_decodes_to_where_it_ended_before() {
    for (name, frames) in [
        ("clicks-22k-aac-priming.m4a", 44_100),
        ("clicks-22k-aac-itunes-2112.m4a", 44_100),
        ("clicks-22k-aac-smpb-only.m4a", 44_100),
        ("clicks-22k-aac-empty-edit.m4a", 49_600),
        ("clicks-22k-aac-no-edit-list.m4a", 46_080),
        ("clicks-22k.aac", 46_080),
        ("clicks-22k-alac.m4a", 44_100),
        ("stereo-96k.flac", 24_000),
        ("understated-duration-22k.m4a", 21_026),
        ("understated-xing-22k.mp3", 135_936),
    ] {
        let decoded = rbl_audio::decode_mono(&fixture(name), None).map(|audio| audio.samples.len());
        assert!(matches!(decoded, Ok(n) if n == frames), "{name}: {decoded:?}");
    }
}

/// The fixture's access units, from its one chunk.
fn access_units(bytes: &[u8]) -> Vec<Vec<u8>> {
    let be32 = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
    let stsz = bytes.windows(4).position(|w| w == b"stsz").unwrap();
    (0..be32(stsz + 12))
        .map(|unit| {
            let at = access_unit(bytes, unit);
            bytes[at..at + be32(stsz + 16 + 4 * unit)].to_vec()
        })
        .collect()
}

/// An MP4 box: the boxes on the way to the sample tables with their
/// children, any other box with its payload.
enum Mp4Box {
    Parent([u8; 4], Vec<Mp4Box>),
    Leaf([u8; 4], Vec<u8>),
}

fn parse_boxes(mut bytes: &[u8]) -> Vec<Mp4Box> {
    let mut boxes = Vec::new();
    while !bytes.is_empty() {
        let size = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
        let kind: [u8; 4] = bytes[4..8].try_into().unwrap();
        let body = &bytes[8..size];
        boxes.push(match &kind {
            b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" => Mp4Box::Parent(kind, parse_boxes(body)),
            _ => Mp4Box::Leaf(kind, body.to_vec()),
        });
        bytes = &bytes[size..];
    }
    boxes
}

fn write_boxes(boxes: &[Mp4Box], out: &mut Vec<u8>) {
    for item in boxes {
        let at = out.len();
        out.extend_from_slice(&[0; 4]);
        match item {
            Mp4Box::Parent(kind, children) => {
                out.extend_from_slice(kind);
                write_boxes(children, out);
            }
            Mp4Box::Leaf(kind, body) => {
                out.extend_from_slice(kind);
                out.extend_from_slice(body);
            }
        }
        let size = u32::try_from(out.len() - at).unwrap();
        out[at..at + 4].copy_from_slice(&size.to_be_bytes());
    }
}

/// Replaces the payload of the leaf box `kind` under `boxes`.
fn set_leaf(boxes: &mut [Mp4Box], kind: [u8; 4], body: &[u8]) -> bool {
    boxes.iter_mut().any(|item| match item {
        Mp4Box::Parent(_, children) => set_leaf(children, kind, body),
        Mp4Box::Leaf(found, payload) if *found == kind => {
            *payload = body.to_vec();
            true
        }
        Mp4Box::Leaf(..) => false,
    })
}

/// The no-edit-list fixture with its `moov` first and its access units in
/// chunks of `chunks` units, each in an `mdat` box of its own, as ISO BMFF
/// allows.
fn moov_first(chunks: &[usize]) -> Vec<u8> {
    let bytes = std::fs::read(fixture("clicks-22k-aac-no-edit-list.m4a")).unwrap();
    let units = access_units(&bytes);
    assert_eq!(chunks.iter().sum::<usize>(), units.len());
    let (mut ftyp, mut moov) = (Vec::new(), Vec::new());
    for item in parse_boxes(&bytes) {
        match &item {
            Mp4Box::Leaf([b'f', b't', b'y', b'p'], _) => ftyp.push(item),
            Mp4Box::Parent([b'm', b'o', b'o', b'v'], _) => moov.push(item),
            _ => {}
        }
    }
    // stsc: one run per chunk, chunk numbers from 1, sample description 1.
    let mut stsc = vec![0; 4];
    stsc.extend_from_slice(&u32::try_from(chunks.len()).unwrap().to_be_bytes());
    for (at, count) in chunks.iter().enumerate() {
        for field in [at + 1, *count, 1] {
            stsc.extend_from_slice(&u32::try_from(field).unwrap().to_be_bytes());
        }
    }
    assert!(set_leaf(&mut moov, *b"stsc", &stsc));
    let stco = |offsets: &[usize]| {
        let mut body = vec![0; 4];
        body.extend_from_slice(&u32::try_from(offsets.len()).unwrap().to_be_bytes());
        for offset in offsets {
            body.extend_from_slice(&u32::try_from(*offset).unwrap().to_be_bytes());
        }
        body
    };
    // The offsets take the same room whatever they are: lay out once to
    // find where the media starts, then write them.
    assert!(set_leaf(&mut moov, *b"stco", &stco(&vec![0; chunks.len()])));
    let mut head = Vec::new();
    write_boxes(&ftyp, &mut head);
    write_boxes(&moov, &mut head);
    let (mut offsets, mut at, mut first) = (Vec::new(), head.len(), 0);
    for count in chunks {
        offsets.push(at + 8);
        at += 8 + units[first..first + count].iter().map(Vec::len).sum::<usize>();
        first += count;
    }
    assert!(set_leaf(&mut moov, *b"stco", &stco(&offsets)));
    let mut out = Vec::new();
    write_boxes(&ftyp, &mut out);
    write_boxes(&moov, &mut out);
    assert_eq!(out.len(), head.len());
    let mut first = 0;
    for count in chunks {
        let media: Vec<u8> = units[first..first + count].concat();
        first += count;
        out.extend_from_slice(&u32::try_from(media.len() + 8).unwrap().to_be_bytes());
        out.extend_from_slice(b"mdat");
        out.extend_from_slice(&media);
    }
    out
}

/// Writes `bytes` as `name` in a new directory.
fn written(name: &str, bytes: &[u8]) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    std::fs::write(&path, bytes).unwrap();
    (dir, path)
}

/// A file whose audio is all there decodes to its end, whatever symphonia
/// says after the last packet. An MP4 whose samples are in more than one
/// `mdat` box ends with "isomp4: overread atom" once the last sample is read
/// [OBS 2026-12-19, symphonia 0.5.5]: by then the packets read have reached
/// the length the track declares, so that is the end of the stream, not a
/// failure.
#[test]
fn an_error_after_the_declared_length_is_the_end_of_the_stream() {
    let whole = rbl_audio::decode_mono(&fixture("clicks-22k-aac-no-edit-list.m4a"), None).unwrap().samples;
    assert_eq!(whole.len(), 45 * UNIT);
    for (layout, bytes) in [
        ("one mdat after moov", moov_first(&[45])),
        ("two mdat boxes", moov_first(&[20, 25])),
        ("three mdat boxes", moov_first(&[1, 20, 24])),
    ] {
        let (_dir, path) = written("rebuilt.m4a", &bytes);
        let decoded = rbl_audio::decode_mono(&path, None).map(|audio| audio.samples);
        assert!(matches!(&decoded, Ok(samples) if *samples == whole), "{layout}: {:?}", decoded.map(|s| s.len()));
    }
}

/// A 16-bit mono WAV of `frames` frames of a ramp at 22,050 Hz.
fn wav(frames: usize) -> Vec<u8> {
    let ramp = (-100_i16..100).map(|level| level * 100).cycle();
    let data: Vec<u8> = ramp.take(frames).flat_map(i16::to_le_bytes).collect();
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&(36 + u32::try_from(data.len()).unwrap()).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    for field in [16_u32, 1 | (1 << 16), 22_050, 44_100, 2 | (16 << 16)] {
        out.extend_from_slice(&field.to_le_bytes());
    }
    out.extend_from_slice(b"data");
    out.extend_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
    out.extend_from_slice(&data);
    out
}

/// The files the cut and tail cases start from: each format's reader in
/// symphonia, and both MP4 layouts.
fn whole_files() -> Vec<(&'static str, &'static str, Vec<u8>)> {
    let read = |name: &str| std::fs::read(fixture(name)).unwrap();
    vec![
        ("wav", "tone.wav", wav(44_100)),
        ("mp3", "tone.mp3", read("understated-xing-22k.mp3")),
        ("adts", "tone.aac", read("clicks-22k.aac")),
        // Long enough that symphonia's length estimate samples audio, not
        // what follows it.
        ("long adts", "long.aac", read("clicks-22k.aac").repeat(160)),
        ("flac", "tone.flac", read("stereo-96k.flac")),
        ("m4a, moov last", "tone.m4a", read("clicks-22k-aac-no-edit-list.m4a")),
        ("m4a, moov first", "tone.m4a", moov_first(&[45])),
    ]
}

/// A file cut short, as an interrupted copy is, still ends the stream where
/// the file ends: what came before is decoded, and nothing fails. symphonia
/// reports that end with the same error as the end of the stream. An M4A cut
/// short does not open at all, in either layout, as before: symphonia 0.5.5
/// reads every top-level box when it opens one, and the cut leaves the
/// `moov` box missing, or the `mdat` box running past the end of the file
/// [OBS 2026-12-19].
#[test]
fn a_file_cut_short_is_decoded_as_far_as_it_goes() {
    for (format, name, bytes) in whole_files() {
        let (_dir, path) = written(name, &bytes);
        let whole = rbl_audio::decode_mono(&path, None).unwrap().samples;
        let (_cut_dir, cut) = written(name, &bytes[..bytes.len() * 3 / 5]);
        if format.starts_with("m4a") {
            assert!(rbl_audio::MonoStream::open(&cut).is_err(), "{format}: a cut M4A does not open");
            continue;
        }
        let decoded = rbl_audio::decode_mono(&cut, None).map(|audio| audio.samples);
        assert!(
            matches!(&decoded, Ok(samples) if !samples.is_empty() && samples.len() < whole.len() && whole.starts_with(samples)),
            "{format}: {:?} of {}",
            decoded.map(|s| s.len()),
            whole.len()
        );
    }
}

/// Tags, zeros or noise after the audio do not fail the decode, and give the
/// frames they gave before a decode could fail [OBS 2026-12-20, the same
/// counts on 27a6a1be]. For most files that is the whole file. Noise after
/// an MP3 holds false frame headers its reader decodes on into, so that
/// decode is the whole file and 10,368 frames more. symphonia 0.5.5's FLAC
/// reader ends the stream a frame early when a tag or noise follows the last
/// frame, as the end of the stream, so that decode is the start of the file
/// (16,384 of 24,000 frames). An M4A gets what an MP4 can end with, a `free` box or
/// zeros: symphonia 0.5.5 reads every top-level box when it opens one, so a
/// tag or noise after the last box stops it opening, on 27a6a1be too.
#[test]
fn bytes_after_the_audio_decode_as_before() {
    let mut id3v1 = b"TAG".to_vec();
    id3v1.resize(128, b' ');
    let mut seed = 0x2545_f491_u32;
    let noise: Vec<u8> = (0..65_536)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed.to_le_bytes()[0]
        })
        .collect();
    let mut free = 4_096_u32.to_be_bytes().to_vec();
    free.extend_from_slice(b"free");
    free.resize(4_096, 0);
    for (format, name, bytes) in whole_files() {
        let (_dir, path) = written(name, &bytes);
        let whole = rbl_audio::decode_mono(&path, None).unwrap().samples;
        let tails = if format.starts_with("m4a") {
            [("a free box", free.clone()), ("4 KiB of zeros", vec![0; 4_096])].to_vec()
        } else {
            [("an ID3v1 tag", id3v1.clone()), ("4 KiB of zeros", vec![0; 4_096]), ("64 KiB of noise", noise.clone())].to_vec()
        };
        for (tail, extra) in tails {
            let (_tail_dir, longer) = written(name, &[bytes.as_slice(), extra.as_slice()].concat());
            let decoded = rbl_audio::decode_mono(&longer, None).map(|audio| audio.samples);
            let frames = match (format, tail) {
                ("mp3", "64 KiB of noise") => 146_304,
                ("flac", "an ID3v1 tag" | "64 KiB of noise") => 16_384,
                _ => whole.len(),
            };
            assert!(
                matches!(&decoded, Ok(samples) if samples.len() == frames
                    && (samples.starts_with(&whole) || whole.starts_with(samples))),
                "{format} with {tail}: {:?} of {}",
                decoded.map(|s| s.len()),
                whole.len()
            );
        }
    }
}

/// A range export reads past a packet the decoder reads past the end of, as
/// the analysis does: the packet is silence, and the range after it is
/// written. Before, the export stopped at that packet and found no audio in
/// the range.
#[test]
fn a_range_after_a_damaged_packet_is_written() {
    let (dir, path) = damaged(21, 2, 0x01);
    let out = dir.path().join("loop.wav");
    let written = rbl_audio::write_range_wav(&path, 1.2, 1.8, &out).map_err(|e| e.to_string());
    assert_eq!(written, Ok(13_230), "0.6 s at 22,050 Hz");
    // A packet the decoder does not support still ends a range export there,
    // as before: the range after it holds no audio.
    let (dir, path) = damaged(21, 0, 0x40);
    let written = rbl_audio::write_range_wav(&path, 1.2, 1.8, &dir.path().join("loop.wav"));
    assert!(matches!(&written, Err(e) if e.to_string().contains("no audio in the range")), "{written:?}");
}
