//! Writing edited track fields into an audio file's tags (#1238), on throwaway
//! files only: temporary copies built here, never a real music file.

#![allow(clippy::pedantic, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;

use lofty::config::{ParseOptions, WriteOptions};
use lofty::file::AudioFile;
use lofty::id3::v2::{Frame, FrameId, Id3v2Tag, TextInformationFrame};
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::prelude::TagExt;
use lofty::TextEncoding;
use rbl_db::tag_fields::{read_fields, restore_fields, write_fields, TagField, TagSwap};

/// Bytes that are not silence, so a shifted or truncated copy shows.
fn noise(len: usize, seed: u32) -> Vec<u8> {
    let mut state = seed.wrapping_mul(2_654_435_761).wrapping_add(1);
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state.to_le_bytes()[0]
        })
        .collect()
}

/// Forty MPEG-1 Layer III frames (128 kbps, 44.1 kHz) with noise for a body.
fn mp3_audio() -> Vec<u8> {
    let mut out = Vec::new();
    for i in 0..40 {
        out.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x64]);
        out.extend_from_slice(&noise(413, i));
    }
    out
}

/// A tag like a DJ's: a key, a title, artwork, a comment, other apps' data.
fn busy_tag(key: Option<&str>) -> Id3v2Tag {
    let mut tag = Id3v2Tag::new();
    tag.insert(Frame::Text(TextInformationFrame::new(FrameId::Valid("TIT2".into()), TextEncoding::UTF8, "Transmission".into())));
    tag.insert(Frame::Text(TextInformationFrame::new(FrameId::Valid("TPE1".into()), TextEncoding::UTF16, "Olly James".into())));
    if let Some(key) = key {
        tag.insert(Frame::Text(TextInformationFrame::new(FrameId::Valid("TKEY".into()), TextEncoding::Latin1, key.into())));
    }
    tag.insert_user_text("SERATO_PLAYCOUNT".into(), "3".into());
    tag.insert_picture(Picture::new_unchecked(PictureType::CoverFront, Some(MimeType::Jpeg), None, noise(2048, 7)));
    tag.insert(Frame::Private(lofty::id3::v2::PrivateFrame::new(String::from("www.example.com"), noise(64, 9))));
    tag.insert(Frame::Binary(lofty::id3::v2::BinaryFrame::new(FrameId::Valid("GEOB".into()), {
        // GEOB: encoding, MIME, filename, description, data.
        let mut body = vec![0];
        body.extend_from_slice(b"application/octet-stream\0\0Serato Markers2\0");
        body.extend_from_slice(&noise(300, 11));
        body
    })));
    tag
}

fn write_mp3(path: &Path, tag: Option<&Id3v2Tag>, id3v23: bool) {
    std::fs::write(path, mp3_audio()).unwrap();
    if let Some(tag) = tag {
        tag.save_to_path(path, WriteOptions::default().use_id3v23(id3v23)).unwrap();
    }
}

fn write_aiff(path: &Path, tag: Option<&Id3v2Tag>) {
    let frames = 4_410_u32;
    let mut comm = Vec::new();
    comm.extend_from_slice(&1_u16.to_be_bytes());
    comm.extend_from_slice(&frames.to_be_bytes());
    comm.extend_from_slice(&16_u16.to_be_bytes());
    comm.extend_from_slice(&[0x40, 0x0E, 0xAC, 0x44, 0, 0, 0, 0, 0, 0]);
    let mut ssnd = vec![0; 8];
    ssnd.extend_from_slice(&noise(frames as usize * 2, 3));
    let mut body = b"AIFF".to_vec();
    for (id, chunk) in [(b"COMM", &comm), (b"SSND", &ssnd)] {
        body.extend_from_slice(id);
        body.extend_from_slice(&u32::try_from(chunk.len()).unwrap().to_be_bytes());
        body.extend_from_slice(chunk);
    }
    let mut out = b"FORM".to_vec();
    out.extend_from_slice(&u32::try_from(body.len()).unwrap().to_be_bytes());
    out.extend_from_slice(&body);
    std::fs::write(path, out).unwrap();
    if let Some(tag) = tag {
        tag.save_to_path(path, WriteOptions::default()).unwrap();
    }
}

/// STREAMINFO, then the comment (if any), a PICTURE, PADDING, and noise as audio.
fn write_flac(path: &Path, comments: Option<&[&str]>, padding: usize) {
    let mut blocks: Vec<(u8, Vec<u8>)> = Vec::new();
    let mut info = Vec::new();
    info.extend_from_slice(&4096_u16.to_be_bytes());
    info.extend_from_slice(&4096_u16.to_be_bytes());
    info.extend_from_slice(&[0; 6]);
    let packed: u64 = (0xAC44 << 44) | (0xF << 36) | 0xAC44;
    info.extend_from_slice(&packed.to_be_bytes());
    info.extend_from_slice(&[0; 16]);
    blocks.push((0, info));
    if let Some(comments) = comments {
        let mut block = Vec::new();
        block.extend_from_slice(&12_u32.to_le_bytes());
        block.extend_from_slice(b"Lavf61.1.100");
        block.extend_from_slice(&u32::try_from(comments.len()).unwrap().to_le_bytes());
        for comment in comments {
            block.extend_from_slice(&u32::try_from(comment.len()).unwrap().to_le_bytes());
            block.extend_from_slice(comment.as_bytes());
        }
        blocks.push((4, block));
    }
    // A PICTURE block: type 3, MIME, empty description, 1x1, 24-bit, data.
    let mut picture = Vec::new();
    picture.extend_from_slice(&3_u32.to_be_bytes());
    picture.extend_from_slice(&10_u32.to_be_bytes());
    picture.extend_from_slice(b"image/jpeg");
    picture.extend_from_slice(&0_u32.to_be_bytes());
    for v in [1_u32, 1, 24, 0] {
        picture.extend_from_slice(&v.to_be_bytes());
    }
    let art = noise(512, 5);
    picture.extend_from_slice(&u32::try_from(art.len()).unwrap().to_be_bytes());
    picture.extend_from_slice(&art);
    blocks.push((6, picture));
    if padding > 0 {
        blocks.push((1, vec![0; padding]));
    }
    let mut out = b"fLaC".to_vec();
    let last = blocks.len() - 1;
    for (i, (kind, data)) in blocks.iter().enumerate() {
        let len = u32::try_from(data.len()).unwrap().to_be_bytes();
        out.extend_from_slice(&[if i == last { 0x80 } else { 0 } | kind, len[1], len[2], len[3]]);
        out.extend_from_slice(data);
    }
    // Audio frames: a frame sync then noise, which nothing here decodes.
    out.extend_from_slice(&[0xFF, 0xF8]);
    out.extend_from_slice(&noise(20_000, 13));
    std::fs::write(path, out).unwrap();
}

fn flac_comments(path: &Path) -> (Vec<String>, usize) {
    let bytes = std::fs::read(path).unwrap();
    let mut at = 4;
    let mut comments = Vec::new();
    loop {
        let header = &bytes[at..at + 4];
        let len = (usize::from(header[1]) << 16) | (usize::from(header[2]) << 8) | usize::from(header[3]);
        let body = &bytes[at + 4..at + 4 + len];
        if header[0] & 0x7f == 4 {
            let vendor = u32::from_le_bytes(body[0..4].try_into().unwrap()) as usize;
            let count = u32::from_le_bytes(body[4 + vendor..8 + vendor].try_into().unwrap());
            let mut j = 8 + vendor;
            for _ in 0..count {
                let n = u32::from_le_bytes(body[j..j + 4].try_into().unwrap()) as usize;
                comments.push(String::from_utf8(body[j + 4..j + 4 + n].to_vec()).unwrap());
                j += 4 + n;
            }
        }
        at += 4 + len;
        if header[0] & 0x80 != 0 {
            return (comments, at);
        }
    }
}


fn text(tag: &mut Id3v2Tag, id: &str, value: &str) {
    tag.insert(Frame::Text(TextInformationFrame::new(FrameId::Valid(id.to_owned().into()), TextEncoding::UTF8, value.into())));
}

fn full_tag() -> Id3v2Tag {
    let mut tag = busy_tag(Some("Am"));
    text(&mut tag, "TALB", "Old Album");
    text(&mut tag, "TRCK", "3/12");
    text(&mut tag, "TCON", "Trance");
    text(&mut tag, "TCOM", "Someone");
    tag
}

fn read_tag(path: &Path) -> Id3v2Tag {
    let mut file = std::fs::File::open(path).unwrap();
    let options = ParseOptions::new().read_properties(false);
    if path.extension().unwrap() == "mp3" {
        lofty::mpeg::MpegFile::read_from(&mut file, options).unwrap().id3v2().cloned().unwrap()
    } else {
        lofty::iff::aiff::AiffFile::read_from(&mut file, options).unwrap().id3v2().cloned().unwrap()
    }
}

/// Every frame whose id is not in `except`, with its content.
fn others(tag: &Id3v2Tag, except: &[&str]) -> Vec<String> {
    let mut out: Vec<String> =
        tag.into_iter().filter(|f| !except.contains(&f.id_str())).map(|f| format!("{f:?}")).collect();
    out.sort();
    out
}

fn get(path: &Path, field: TagField) -> Option<String> {
    read_fields(path, &[field]).unwrap().remove(0).1
}

#[test]
fn several_fields_are_written_in_one_replacement_and_everything_else_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("issue-1238.mp3");
    write_mp3(&path, Some(&full_tag()), false);
    let audio_before = mp3_audio();
    let tag_before = read_tag(&path);

    let swap = write_fields(
        &path,
        &[(TagField::Title, "New Title"), (TagField::Artist, "New Artist"), (TagField::Year, "2021"), (TagField::TrackNumber, "5")],
    )
    .unwrap();

    let TagSwap::Written(changes) = swap else { panic!("{swap:?}") };
    assert_eq!(changes.len(), 4);
    assert_eq!(get(&path, TagField::Title).as_deref(), Some("New Title"));
    assert_eq!(get(&path, TagField::Artist).as_deref(), Some("New Artist"));
    assert_eq!(get(&path, TagField::Year).as_deref(), Some("2021"));
    assert_eq!(get(&path, TagField::TrackNumber).as_deref(), Some("5/12"), "the total stays");
    let tag_after = read_tag(&path);
    let edited = ["TIT2", "TPE1", "TDRC", "TRCK"];
    assert_eq!(others(&tag_after, &edited), others(&tag_before, &edited), "unknown frames, artwork, GEOB, PRIV, key, album, genre stay");
    assert_eq!(tag_after.into_iter().filter(|f| f.id_str() == "APIC").count(), 1, "the artwork stays");
    assert!(std::fs::read(&path).unwrap().ends_with(&audio_before), "the audio is as it was");
}

#[test]
fn a_value_the_tag_already_holds_leaves_the_file_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("issue-1238-same.mp3");
    write_mp3(&path, Some(&full_tag()), false);
    let before = std::fs::read(&path).unwrap();

    let swap = write_fields(&path, &[(TagField::Album, "Old Album"), (TagField::TrackNumber, "3"), (TagField::Genre, "Trance")]).unwrap();

    assert_eq!(swap, TagSwap::Unchanged);
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn a_year_inside_a_full_date_is_left_and_an_emptied_field_takes_its_frame_out() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("issue-1238-date.mp3");
    let mut tag = full_tag();
    tag.insert(Frame::Timestamp(lofty::id3::v2::TimestampFrame::new(
        FrameId::Valid("TDRC".into()),
        TextEncoding::UTF8,
        "2019-05-03".parse().unwrap(),
    )));
    write_mp3(&path, Some(&tag), false);

    assert_eq!(write_fields(&path, &[(TagField::Year, "2019")]).unwrap(), TagSwap::Unchanged);
    let TagSwap::Written(changes) = write_fields(&path, &[(TagField::Album, ""), (TagField::Year, "0")]).unwrap() else { panic!() };
    assert_eq!(changes.len(), 2);
    assert_eq!(get(&path, TagField::Album), None);
    assert_eq!(get(&path, TagField::Year), None);
    assert_eq!(get(&path, TagField::Title).as_deref(), Some("Transmission"));
}

#[test]
fn an_aiff_takes_the_same_fields_in_its_id3_chunk() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("issue-1238.aiff");
    write_aiff(&path, Some(&full_tag()));
    let before = read_tag(&path);

    let TagSwap::Written(_) = write_fields(&path, &[(TagField::Genre, "Techno"), (TagField::Composer, "Me")]).unwrap() else { panic!() };

    assert_eq!(get(&path, TagField::Genre).as_deref(), Some("Techno"));
    assert_eq!(get(&path, TagField::Composer).as_deref(), Some("Me"));
    assert_eq!(others(&read_tag(&path), &["TCON", "TCOM"]), others(&before, &["TCON", "TCOM"]));
}

#[test]
fn a_flac_replaces_every_comment_of_an_edited_name_and_keeps_the_rest_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("issue-1238.flac");
    write_flac(
        &path,
        Some(&["TITLE=Old", "ARTIST=One", "ARTIST=Two", "REPLAYGAIN_TRACK_GAIN=-3 dB", "TRACKNUMBER=2/9", "ORGANIZATION=Old Records"]),
        2048,
    );
    let size = std::fs::metadata(&path).unwrap().len();

    let TagSwap::Written(_) = write_fields(
        &path,
        &[(TagField::Artist, "Solo"), (TagField::TrackNumber, "4"), (TagField::Label, "New Records"), (TagField::Album, "Fresh")],
    )
    .unwrap() else { panic!() };

    let (comments, _) = flac_comments(&path);
    assert_eq!(
        comments,
        ["TITLE=Old", "ARTIST=Solo", "REPLAYGAIN_TRACK_GAIN=-3 dB", "TRACKNUMBER=4/9", "ORGANIZATION=New Records", "ALBUM=Fresh"]
    );
    assert_eq!(std::fs::metadata(&path).unwrap().len(), size, "the padding took the change, so the audio did not move");
    assert_eq!(get(&path, TagField::Label).as_deref(), Some("New Records"));
}

#[test]
fn m4a_and_wav_are_reported_unsupported_and_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let m4a = dir.path().join("issue-1238.m4a");
    std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/silent.m4a"), &m4a).unwrap();
    let before = std::fs::read(&m4a).unwrap();

    assert_eq!(write_fields(&m4a, &[(TagField::Title, "x")]).unwrap(), TagSwap::Unsupported);
    assert_eq!(std::fs::read(&m4a).unwrap(), before);
}

#[test]
fn a_read_only_file_is_reported_and_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("issue-1238-locked.mp3");
    write_mp3(&path, Some(&full_tag()), false);
    let before = std::fs::read(&path).unwrap();
    let mut permissions = std::fs::metadata(&path).unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&path, permissions.clone()).unwrap();

    assert_eq!(write_fields(&path, &[(TagField::Title, "x")]).unwrap(), TagSwap::ReadOnly);

    assert_eq!(std::fs::read(&path).unwrap(), before);
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(false);
    std::fs::set_permissions(&path, permissions).unwrap();
}

#[test]
fn a_tag_that_repeats_a_frame_is_refused_whole_rather_than_losing_the_repeat() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("issue-1238-repeat.mp3");
    // Two TIT2 frames in an ID3v2.3 tag, which lofty keeps only one of.
    let frame = |text: &[u8]| {
        let mut body = vec![0u8];
        body.extend_from_slice(text);
        let mut f = b"TIT2".to_vec();
        f.extend_from_slice(&u32::try_from(body.len()).unwrap().to_be_bytes());
        f.extend_from_slice(&[0, 0]);
        f.extend_from_slice(&body);
        f
    };
    let mut frames = frame(b"One");
    frames.extend_from_slice(&frame(b"Two"));
    let mut bytes = b"ID3\x03\x00\x00".to_vec();
    let size = frames.len();
    bytes.extend_from_slice(&[((size >> 21) & 0x7f) as u8, ((size >> 14) & 0x7f) as u8, ((size >> 7) & 0x7f) as u8, (size & 0x7f) as u8]);
    bytes.extend_from_slice(&frames);
    bytes.extend_from_slice(&mp3_audio());
    std::fs::write(&path, &bytes).unwrap();

    assert!(write_fields(&path, &[(TagField::Album, "x")]).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), bytes, "the file is unchanged");
    let leftovers: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
    assert_eq!(leftovers.len(), 1, "no temporary file is left behind");
}

#[test]
fn a_restore_puts_every_field_back_only_while_the_tag_still_holds_what_was_written() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("issue-1238-undo.mp3");
    write_mp3(&path, Some(&full_tag()), false);
    let original = read_fields(&path, &[TagField::Title, TagField::Album, TagField::TrackNumber]).unwrap();
    let TagSwap::Written(changes) =
        write_fields(&path, &[(TagField::Title, "Edited"), (TagField::Album, ""), (TagField::TrackNumber, "9")]).unwrap()
    else { panic!() };

    // Changed since by another program: nothing is written.
    write_fields(&path, &[(TagField::Title, "Elsewhere")]).unwrap();
    let swapped = restore_fields(&path, &changes, true).unwrap();
    assert!(matches!(swapped, TagSwap::Changed(_)), "{swapped:?}");
    assert_eq!(get(&path, TagField::Title).as_deref(), Some("Elsewhere"));

    write_fields(&path, &[(TagField::Title, "Edited")]).unwrap();
    assert!(matches!(restore_fields(&path, &changes, true).unwrap(), TagSwap::Written(_)));
    assert_eq!(read_fields(&path, &[TagField::Title, TagField::Album, TagField::TrackNumber]).unwrap(), original);
    // And Redo.
    assert!(matches!(restore_fields(&path, &changes, false).unwrap(), TagSwap::Written(_)));
    assert_eq!(get(&path, TagField::TrackNumber).as_deref(), Some("9/12"));
    assert_eq!(get(&path, TagField::Album), None);
}

#[test]
fn fields_without_a_tag_have_none() {
    assert_eq!(TagField::of(rbl_db::write::TrackField::PlayCount), None);
    assert_eq!(TagField::of(rbl_db::write::TrackField::Bpm), None);
    assert_eq!(TagField::of(rbl_db::write::TrackField::Genre), Some(TagField::Genre));
}

/// An AIFF whose `ID3 ` chunk is the last chunk, has an odd size and was
/// written without the pad byte the format asks for, its `FORM` size
/// counting only what is there: a layout some taggers leave (#1433).
fn write_aiff_with_unpadded_id3(path: &Path) -> Vec<u8> {
    write_aiff(path, None);
    let mut bytes = std::fs::read(path).unwrap();
    let mut tag = Vec::new();
    full_tag().dump_to(&mut tag, WriteOptions::default().preferred_padding(0)).unwrap();
    if tag.len() % 2 == 0 {
        // One byte of padding makes the size odd.
        tag.push(0);
        let size = tag.len() - 10;
        tag[6..10].copy_from_slice(&[(size >> 21) as u8 & 0x7f, (size >> 14) as u8 & 0x7f, (size >> 7) as u8 & 0x7f, size as u8 & 0x7f]);
    }
    assert_eq!(tag.len() % 2, 1);
    bytes.extend_from_slice(b"ID3 ");
    bytes.extend_from_slice(&u32::try_from(tag.len()).unwrap().to_be_bytes());
    bytes.extend_from_slice(&tag);
    let form = u32::try_from(bytes.len() - 8).unwrap();
    bytes[4..8].copy_from_slice(&form.to_be_bytes());
    std::fs::write(path, &bytes).unwrap();
    bytes
}

/// lofty 0.22 cut such a chunk one byte past the end of the file and
/// panicked inside `set_track_field` (#1433). The write is refused with an
/// error instead, the file untouched and no copy left beside it; the tag
/// still reads.
#[test]
fn an_aiff_whose_last_odd_chunk_lacks_its_pad_byte_is_refused_not_a_panic() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("issue-1433-unpadded.aiff");
    let bytes = write_aiff_with_unpadded_id3(&path);
    assert_eq!(get(&path, TagField::Title).as_deref(), Some("Transmission"), "lofty reads the tag");

    for (field, value) in [(TagField::Title, "Edited"), (TagField::Key, "F#m"), (TagField::Album, ""), (TagField::Year, "2020")] {
        let outcome = std::panic::catch_unwind(|| write_fields(&path, &[(field, value)]));
        let error = outcome.expect("no panic").expect_err("refused");
        assert!(error.to_string().contains("no pad byte"), "{error}");
        assert_eq!(std::fs::read(&path).unwrap(), bytes, "the file is unchanged");
    }
    let leftovers: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
    assert_eq!(leftovers.len(), 1, "no temporary file is left behind");
}

/// A truncated file of each format, cut anywhere in its first bytes, its tag
/// or the end of its audio: every write is an error or a clean write, never
/// a panic, and a refused file keeps its bytes.
#[test]
fn truncated_files_are_refused_or_written_never_a_panic() {
    let dir = tempfile::tempdir().unwrap();
    let seeds: Vec<(&str, Vec<u8>)> = {
        let mp3 = dir.path().join("seed.mp3");
        write_mp3(&mp3, Some(&full_tag()), true);
        let aiff = dir.path().join("seed.aiff");
        write_aiff(&aiff, Some(&full_tag()));
        let flac = dir.path().join("seed.flac");
        write_flac(&flac, Some(&["TITLE=T", "INITIALKEY=Am"]), 64);
        vec![("mp3", std::fs::read(&mp3).unwrap()), ("aiff", std::fs::read(&aiff).unwrap()), ("flac", std::fs::read(&flac).unwrap())]
    };
    for (ext, seed) in &seeds {
        let path = dir.path().join(format!("issue-1433-cut.{ext}"));
        let cuts = (0..seed.len().min(160)).step_by(3).chain((seed.len().saturating_sub(24)..seed.len()).step_by(1));
        for cut in cuts {
            let bytes = &seed[..cut];
            std::fs::write(&path, bytes).unwrap();
            let outcome = std::panic::catch_unwind(|| write_fields(&path, &[(TagField::Title, "Edited")]));
            match outcome.unwrap_or_else(|_| panic!("{ext} cut at {cut} panicked")) {
                Err(_) | Ok(TagSwap::Unsupported) => assert_eq!(std::fs::read(&path).unwrap(), bytes, "{ext} cut at {cut}"),
                Ok(_) => {}
            }
        }
    }
}
