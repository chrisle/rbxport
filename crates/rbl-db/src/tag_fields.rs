//! Writing an edited track field into its audio file's own tag: the opt-in
//! "Write metadata edits to the audio file's tags" setting (#1238).
//!
//! This is RBXport's own workflow, not rekordbox's: rekordbox writes only the
//! key into the file (see [`crate::key_tag`], whose safe-replacement
//! machinery this shares). Chris approved it on 2026-12-06 as an opt-in,
//! off by default, with the library as the record: a file that cannot take
//! the tag never leaves the library claiming it did.
//!
//! Formats and where each field goes [ASSUME: the usual tag vocabularies;
//! rekordbox's own mapping for anything but the key is [UNKNOWN]]:
//!
//! | field          | MP3 / AIFF (`ID3v2.4`) | FLAC (Vorbis comment)         |
//! | -------------- | ---------------------- | ----------------------------- |
//! | title          | `TIT2`                 | `TITLE`                       |
//! | artist         | `TPE1`                 | `ARTIST`                      |
//! | album          | `TALB`                 | `ALBUM`                       |
//! | year           | `TDRC`                 | `DATE`                        |
//! | track number   | `TRCK`                 | `TRACKNUMBER`                 |
//! | disc number    | `TPOS`                 | `DISCNUMBER`                  |
//! | original artist| `TOPE`                 | `ORIGINALARTIST`              |
//! | composer       | `TCOM`                 | `COMPOSER`                    |
//! | remixer        | `TPE4`                 | `REMIXER`                     |
//! | lyricist       | `TEXT`                 | `LYRICIST`                    |
//! | genre          | `TCON`                 | `GENRE`                       |
//! | label          | `TPUB`                 | `LABEL` (or an `ORGANIZATION`)|
//! | key            | `TKEY`                 | `INITIALKEY`                  |
//!
//! M4A/MP4, WAV, Ogg and every other format are [`TagSwap::Unsupported`]:
//! the library is still edited, and the caller says the file was not. Play
//! count and BPM have no tag here.
//!
//! The rewrite is the key writer's: a copy is built beside the original,
//! every other frame or comment, every other FLAC block, the audio byte for
//! byte and an AIFF's other chunks are checked against the original, and only
//! then is it renamed over it with the original's owner and creation date. A
//! tag lofty cannot read strictly or would lose a repeat from is left alone
//! (artwork, `TXXX`, `COMM`, `APIC` and every frame not named above are kept
//! as they are, or the file is not written at all).
//!
//! A track number or disc number keeps the total already in the tag
//! (`3/12` edited to `5` is `5/12`); a year keeps a full date that already
//! carries it (`2019-05-03` edited to `2019` is left). A number of 0 and an
//! empty value take the item out, as 0 is how the library stores none.

use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, Seek, SeekFrom};
use std::path::Path;

use lofty::config::WriteOptions;
use lofty::id3::v2::{Frame, FrameId, Id3v2Tag, TextInformationFrame, TimestampFrame};
use lofty::tag::items::Timestamp;
use lofty::prelude::TagExt;
use lofty::TextEncoding;

use crate::key_tag::{
    can_write, format_of, frame_prints, keep_created, keep_owner, links, lofty_read_everything, raw_id3, read_flac, read_id3,
    remove_stale_temps, same_aiff_chunks, same_mp3_audio, same_tail, sync_parent, temp_beside, Comments, Flac, FlacBlock,
    Format, KeyTagError, Result, FLAC_MAX_BLOCK, FLAC_PADDING, FLAC_VORBIS_COMMENT, WRITING,
};
use crate::write::TrackField;

/// A field a file's tag can hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TagField {
    Title,
    Artist,
    Album,
    Year,
    TrackNumber,
    DiscNumber,
    OriginalArtist,
    Composer,
    Remixer,
    Lyricist,
    Genre,
    Label,
    Key,
}

impl TagField {
    /// The tag field a library field goes to; `None` for the ones with no
    /// tag (play count, BPM).
    #[must_use]
    pub fn of(field: TrackField) -> Option<Self> {
        Some(match field {
            TrackField::Title => Self::Title,
            TrackField::Artist => Self::Artist,
            TrackField::Album => Self::Album,
            TrackField::Year => Self::Year,
            TrackField::TrackNumber => Self::TrackNumber,
            TrackField::DiscNumber => Self::DiscNumber,
            TrackField::OriginalArtist => Self::OriginalArtist,
            TrackField::Composer => Self::Composer,
            TrackField::Remixer => Self::Remixer,
            TrackField::Lyricist => Self::Lyricist,
            TrackField::Genre => Self::Genre,
            TrackField::Label => Self::Label,
            TrackField::Key => Self::Key,
            _ => return None,
        })
    }

    /// The `ID3v2` frame.
    #[must_use]
    pub const fn frame(self) -> &'static str {
        match self {
            Self::Title => "TIT2",
            Self::Artist => "TPE1",
            Self::Album => "TALB",
            Self::Year => "TDRC",
            Self::TrackNumber => "TRCK",
            Self::DiscNumber => "TPOS",
            Self::OriginalArtist => "TOPE",
            Self::Composer => "TCOM",
            Self::Remixer => "TPE4",
            Self::Lyricist => "TEXT",
            Self::Genre => "TCON",
            Self::Label => "TPUB",
            Self::Key => "TKEY",
        }
    }

    /// The Vorbis comment names, the first being the one written when the
    /// file holds none of them.
    #[must_use]
    pub const fn comments(self) -> &'static [&'static str] {
        match self {
            Self::Title => &["TITLE"],
            Self::Artist => &["ARTIST"],
            Self::Album => &["ALBUM"],
            Self::Year => &["DATE"],
            Self::TrackNumber => &["TRACKNUMBER"],
            Self::DiscNumber => &["DISCNUMBER"],
            Self::OriginalArtist => &["ORIGINALARTIST"],
            Self::Composer => &["COMPOSER"],
            Self::Remixer => &["REMIXER"],
            Self::Lyricist => &["LYRICIST"],
            Self::Genre => &["GENRE"],
            Self::Label => &["LABEL", "ORGANIZATION"],
            Self::Key => &["INITIALKEY"],
        }
    }

    /// A name for messages.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::Artist => "artist",
            Self::Album => "album",
            Self::Year => "year",
            Self::TrackNumber => "track number",
            Self::DiscNumber => "disc number",
            Self::OriginalArtist => "original artist",
            Self::Composer => "composer",
            Self::Remixer => "remixer",
            Self::Lyricist => "lyricist",
            Self::Genre => "genre",
            Self::Label => "label",
            Self::Key => "key",
        }
    }

    const fn is_number(self) -> bool {
        matches!(self, Self::Year | Self::TrackNumber | Self::DiscNumber)
    }

    /// A number with an optional `/total` after it.
    const fn has_total(self) -> bool {
        matches!(self, Self::TrackNumber | Self::DiscNumber)
    }

    /// What the library's value is as a tag item: `None` takes the item out.
    /// A number of 0 or no digits is none, as the library stores it; the
    /// writer trims references but keeps a title or lyricist as typed.
    #[must_use]
    pub fn item(self, value: &str) -> Option<String> {
        if self.is_number() {
            return match value.trim().parse::<u32>() {
                Ok(0) | Err(_) => None,
                Ok(n) => Some(n.to_string()),
            };
        }
        let text = if matches!(self, Self::Title | Self::Lyricist) { value } else { value.trim() };
        (!text.is_empty()).then(|| text.to_owned())
    }
}

/// One field's value in the tag, as the tag spells it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldChange {
    pub field: TagField,
    /// What the tag held: `None` for no such item.
    pub before: Option<String>,
    /// What it holds now.
    pub after: Option<String>,
}

/// What [`write_fields`] or [`restore_fields`] did with the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TagSwap {
    /// The file was replaced; each of its changed items.
    Written(Vec<FieldChange>),
    /// The tag already held what was asked; the file was not touched.
    Unchanged,
    /// [`restore_fields`] only: the tag no longer holds what it expected.
    Changed(Vec<(TagField, Option<String>)>),
    /// A format with no writer here (M4A, WAV, Ogg, ...).
    Unsupported,
    /// The file is read-only to this user.
    ReadOnly,
}

/// The items `fields` name, as the file's tag holds them now. A format with
/// no writer reads as holding none.
///
/// # Errors
///
/// The file could not be read.
pub fn read_fields(path: &Path, fields: &[TagField]) -> Result<Vec<(TagField, Option<String>)>> {
    let Some(format) = format_of(path)? else {
        return Ok(fields.iter().map(|f| (*f, None)).collect());
    };
    Ok(match format {
        Format::Mp3 | Format::Aiff => {
            let tag = read_id3(path, format)?;
            fields.iter().map(|f| (*f, tag.as_ref().and_then(|t| text_frame(t, *f)).map(|(v, _)| v))).collect()
        }
        Format::Flac => {
            let flac = read_flac(&mut BufReader::new(File::open(path)?))?;
            let comments = flac.comments();
            fields.iter().map(|f| (*f, comments.as_ref().and_then(|c| comment_value(c, *f)))).collect()
        }
    })
}

/// Writes each of `edits` (a library value, or `None` to take the item out)
/// into the tag of the file at `path`. Only an item whose value differs is
/// written, and a file with nothing to change is not touched.
///
/// # Errors
///
/// The file could not be read or replaced, its tag could not be read
/// strictly, or the rewritten copy did not check out. The original is
/// untouched in every case.
pub fn write_fields(path: &Path, edits: &[(TagField, &str)]) -> Result<TagSwap> {
    swap(path, None, &|current| {
        let mut changes = Vec::new();
        for (field, value) in edits {
            let before = current.iter().find(|(f, _)| f == field).and_then(|(_, v)| v.clone());
            let after = merged(*field, field.item(value), before.as_deref());
            if after != before && !same_year(*field, after.as_deref(), before.as_deref()) {
                changes.push(FieldChange { field: *field, before, after });
            }
        }
        changes
    })
}

/// Puts each change's `before` (`undo`) or `after` back into the file, only
/// while every item it is to replace still holds the other, checked under
/// the lock the write holds, so an Undo cannot put back a value over one
/// written since.
///
/// # Errors
///
/// As [`write_fields`].
pub fn restore_fields(path: &Path, changes: &[FieldChange], undo: bool) -> Result<TagSwap> {
    let expected: Vec<(TagField, Option<String>)> =
        changes.iter().map(|c| (c.field, if undo { c.after.clone() } else { c.before.clone() })).collect();
    swap(path, Some(&expected), &|current| {
        changes
            .iter()
            .filter_map(|c| {
                let now = current.iter().find(|(f, _)| *f == c.field).and_then(|(_, v)| v.clone());
                let to = if undo { &c.before } else { &c.after };
                (now != *to).then(|| FieldChange { field: c.field, before: now, after: to.clone() })
            })
            .collect()
    })
}

/// The new raw value of `field`: the library's `item`, a number keeping the
/// total the tag already has.
fn merged(field: TagField, item: Option<String>, before: Option<&str>) -> Option<String> {
    let item = item?;
    if field.has_total() {
        if let Some((_, total)) = before.and_then(|b| b.split_once('/')) {
            if !total.trim().is_empty() {
                return Some(format!("{item}/{}", total.trim()));
            }
        }
    }
    Some(item)
}

/// A year the tag already shows, as the start of a longer date.
fn same_year(field: TagField, after: Option<&str>, before: Option<&str>) -> bool {
    field == TagField::Year
        && matches!((after, before), (Some(a), Some(b)) if b.len() > a.len() && b.starts_with(a) && b[a.len()..].starts_with('-'))
}

/// Items as a tag holds them: a field and its raw value, `None` for none.
type Items = [(TagField, Option<String>)];

fn swap(path: &Path, expected: Option<&Items>, plan: &dyn Fn(&Items) -> Vec<FieldChange>) -> Result<TagSwap> {
    let _one = WRITING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    // The file itself: a symlink is followed, so the link stays a link.
    let path = fs::canonicalize(path)?;
    let meta = fs::metadata(&path)?;
    if !meta.is_file() {
        return Err(KeyTagError::Io(std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a file")));
    }
    if !can_write(&path, &meta)? {
        return Ok(TagSwap::ReadOnly);
    }
    let Some(format) = format_of(&path)? else {
        return Ok(TagSwap::Unsupported);
    };
    if links(&meta) > 1 {
        return Err(KeyTagError::Tag("the file has other hard links, which a replacement would split off".into()));
    }
    let all = [
        TagField::Title, TagField::Artist, TagField::Album, TagField::Year, TagField::TrackNumber, TagField::DiscNumber,
        TagField::OriginalArtist, TagField::Composer, TagField::Remixer, TagField::Lyricist, TagField::Genre,
        TagField::Label, TagField::Key,
    ];
    let current = read_fields(&path, &all)?;
    if let Some(expected) = expected {
        let found: Vec<_> = expected
            .iter()
            .map(|(f, _)| (*f, current.iter().find(|(c, _)| c == f).and_then(|(_, v)| v.clone())))
            .collect();
        if found != expected {
            return Ok(TagSwap::Changed(found));
        }
    }
    let changes = plan(&current);
    if changes.is_empty() {
        return Ok(TagSwap::Unchanged);
    }
    remove_stale_temps(&path);
    let temp = temp_beside(&path);
    let result = replace(&path, &temp, format, &changes, &meta);
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result.map(|()| TagSwap::Written(changes))
}

fn replace(path: &Path, temp: &Path, format: Format, changes: &[FieldChange], meta: &fs::Metadata) -> Result<()> {
    // A copy first, whatever the format: it carries the file's permissions
    // and attributes, which a file created from nothing would not have.
    fs::copy(path, temp)?;
    match format {
        Format::Mp3 | Format::Aiff => write_id3(path, temp, format, changes)?,
        Format::Flac => write_flac(path, temp, changes)?,
    }
    verify(path, temp, format, changes)?;
    let file = OpenOptions::new().write(true).open(temp)?;
    keep_created(&file, meta);
    keep_owner(&file, meta)?;
    file.sync_all()?;
    drop(file);
    fs::rename(temp, path)?;
    sync_parent(path);
    Ok(())
}

// --- ID3 ------------------------------------------------------------------

fn text_frame(tag: &Id3v2Tag, field: TagField) -> Option<(String, TextEncoding)> {
    tag.into_iter().find_map(|frame| match frame {
        Frame::Text(text) if text.id().as_str() == field.frame() => Some((text.value.clone(), text.encoding)),
        // lofty reads the recording time as a timestamp, not as text.
        Frame::Timestamp(stamp) if stamp.id().as_str() == field.frame() => Some((stamp.timestamp.to_string(), stamp.encoding)),
        _ => None,
    })
}

fn frame_id(field: TagField) -> FrameId<'static> {
    FrameId::Valid(field.frame().into())
}

fn write_id3(original: &Path, temp: &Path, format: Format, changes: &[FieldChange]) -> Result<()> {
    let tag = read_id3(original, format)?;
    if let Some(raw) = raw_id3(original, format)? {
        lofty_read_everything(&raw, tag.as_ref())?;
    }
    let mut tag = tag.unwrap_or_default();
    for change in changes {
        // TagLib's `setText` keeps the replaced frame's encoding; a new frame
        // is UTF-8.
        let encoding = text_frame(&tag, change.field).map_or(TextEncoding::UTF8, |(_, encoding)| encoding);
        match &change.after {
            // `insert` replaces the frame with the same id and keeps the rest.
            Some(value) if change.field == TagField::Year => {
                let stamp: Timestamp = value
                    .parse()
                    .map_err(|_| KeyTagError::Tag(format!("{value:?} is not a year the tag can hold")))?;
                tag.insert(Frame::Timestamp(TimestampFrame::new(frame_id(change.field), encoding, stamp)));
            }
            Some(value) => {
                tag.insert(Frame::Text(TextInformationFrame::new(frame_id(change.field), encoding, value.clone())));
            }
            // The one frame (a tag repeating it was refused above). A tag
            // left with no frames is written as no tag at all.
            None => drop(tag.remove(&frame_id(change.field)).count()),
        }
    }
    let mut file = OpenOptions::new().read(true).write(true).open(temp)?;
    file.seek(SeekFrom::Start(0))?;
    tag.save_to(&mut file, WriteOptions::default())?;
    std::io::Write::flush(&mut file)?;
    Ok(())
}

fn fail<T>(what: String) -> Result<T> {
    Err(KeyTagError::Verify(what))
}

// --- FLAC -----------------------------------------------------------------

/// The comment name `field` is held under: the first of its names the
/// comments have, or its own.
fn comment_name(comments: &Comments, field: TagField) -> &'static str {
    let names = field.comments();
    names
        .iter()
        .find(|n| comments.fields.iter().any(|f| Comments::is_named(f, n)))
        .or_else(|| names.first())
        .copied()
        .unwrap_or("")
}

fn comment_value(comments: &Comments, field: TagField) -> Option<String> {
    field.comments().iter().find_map(|name| comments.first_value(name))
}

fn write_flac(original: &Path, temp: &Path, changes: &[FieldChange]) -> Result<()> {
    let mut source = BufReader::new(File::open(original)?);
    let mut flac = read_flac(&mut source)?;
    let mut comments = match flac.comments() {
        Some(comments) => comments,
        None if flac.blocks.iter().any(|b| b.kind == FLAC_VORBIS_COMMENT) => {
            return Err(KeyTagError::Tag("FLAC: the Vorbis comment block could not be read".into()));
        }
        None => Comments { vendor: b"rbxport".to_vec(), fields: Vec::new() },
    };
    for change in changes {
        let name = comment_name(&comments, change.field);
        // An edited field is the value now: every comment of that name goes,
        // and the one value takes the first's place.
        let at = comments.fields.iter().position(|f| Comments::is_named(f, name));
        comments.fields.retain(|f| !Comments::is_named(f, name));
        if let Some(value) = &change.after {
            let field = format!("{name}={value}").into_bytes();
            let at = at.unwrap_or(comments.fields.len()).min(comments.fields.len());
            comments.fields.insert(at, field);
        }
    }
    let rendered = comments.render().ok_or_else(|| KeyTagError::Tag("FLAC: comment too large".into()))?;
    let old_len = flac.blocks.iter().find(|b| b.kind == FLAC_VORBIS_COMMENT).map(|b| b.data.len());
    match flac.blocks.iter_mut().find(|b| b.kind == FLAC_VORBIS_COMMENT) {
        Some(block) => block.data = rendered,
        None => flac.blocks.insert(1, FlacBlock { kind: FLAC_VORBIS_COMMENT, data: rendered }),
    }
    // Take a change in size out of the padding when there is enough of it, so
    // the audio stays where it was.
    let old_total = old_len.map_or(0, |len| len + 4);
    let new_total = flac.blocks.iter().find(|b| b.kind == FLAC_VORBIS_COMMENT).map_or(0, |b| b.data.len() + 4);
    if let Some(padding) = flac.blocks.iter_mut().find(|b| b.kind == FLAC_PADDING) {
        if new_total > old_total {
            let need = new_total - old_total;
            if padding.data.len() >= need {
                padding.data.truncate(padding.data.len() - need);
            }
        } else {
            padding.data.resize(padding.data.len() + (old_total - new_total), 0);
        }
    }
    let mut out = OpenOptions::new().write(true).truncate(true).open(temp)?;
    {
        use std::io::Write;
        let mut writer = std::io::BufWriter::new(&mut out);
        writer.write_all(&flac.prefix)?;
        writer.write_all(b"fLaC")?;
        let last = flac.blocks.len().saturating_sub(1);
        for (i, block) in flac.blocks.iter().enumerate() {
            if block.data.len() > FLAC_MAX_BLOCK {
                return Err(KeyTagError::Tag("FLAC: metadata block too large".into()));
            }
            let last_bit = if i == last { 0x80 } else { 0 };
            let len = u32::try_from(block.data.len()).unwrap_or(0).to_be_bytes();
            writer.write_all(&[last_bit | block.kind, len[1], len[2], len[3]])?;
            writer.write_all(&block.data)?;
        }
        source.seek(SeekFrom::Start(flac.audio_at))?;
        std::io::copy(&mut source, &mut writer)?;
        writer.flush()?;
    }
    out.sync_all()?;
    Ok(())
}

// --- Checking the copy ------------------------------------------------------

fn verify(original: &Path, temp: &Path, format: Format, changes: &[FieldChange]) -> Result<()> {
    match format {
        Format::Mp3 | Format::Aiff => {
            let before = read_id3(original, format)?;
            let after = read_id3(temp, format)?;
            // Items taken out of a tag holding nothing else take the tag.
            let after = match after {
                Some(after) => after,
                None if changes.iter().all(|c| c.after.is_none()) => Id3v2Tag::default(),
                None => return fail("no tag".into()),
            };
            for change in changes {
                let read_back = text_frame(&after, change.field).map(|(text, _)| text);
                if read_back != change.after {
                    return fail(format!("{} reads back as {read_back:?}", change.field.frame()));
                }
            }
            let edited: Vec<&str> = changes.iter().map(|c| c.field.frame()).collect();
            let others = |tag: Option<&Id3v2Tag>| -> Vec<String> {
                let mut prints = frame_prints(tag);
                // Frames of an edited id are compared by what they read back
                // as, above; everything else must be as it was.
                let ids: Vec<String> = tag
                    .into_iter()
                    .flatten()
                    .filter(|f| edited.contains(&f.id_str()))
                    .map(|f| format!("{f:?}"))
                    .collect();
                prints.retain(|p| !ids.contains(p));
                prints
            };
            if others(before.as_ref()) != others(Some(&after)) {
                return fail("another frame changed".into());
            }
            match format {
                Format::Mp3 => same_mp3_audio(original, temp),
                _ => same_aiff_chunks(original, temp),
            }
        }
        Format::Flac => {
            let mut a = BufReader::new(File::open(original)?);
            let mut b = BufReader::new(File::open(temp)?);
            let before = read_flac(&mut a)?;
            let after = read_flac(&mut b)?;
            if before.prefix != after.prefix {
                return fail("the bytes before fLaC changed".into());
            }
            let blocks = |f: &Flac| -> Vec<(u8, Vec<u8>)> {
                f.blocks
                    .iter()
                    .filter(|b| b.kind != FLAC_VORBIS_COMMENT && b.kind != FLAC_PADDING)
                    .map(|b| (b.kind, b.data.clone()))
                    .collect()
            };
            if blocks(&before) != blocks(&after) {
                return fail("a metadata block other than the comment changed".into());
            }
            let Some(comments) = after.comments() else { return fail("no comment".into()) };
            let was = before.comments();
            let mut names: Vec<&str> = Vec::new();
            for change in changes {
                let name = was.as_ref().map_or_else(|| change.field.comments()[0], |c| comment_name(c, change.field));
                names.push(name);
                let held: Vec<&Vec<u8>> = comments.fields.iter().filter(|f| Comments::is_named(f, name)).collect();
                let expected = change.after.as_ref().map(|v| format!("{name}={v}").into_bytes());
                if held.len() != usize::from(expected.is_some()) || held.first().map(|h| (*h).clone()) != expected {
                    return fail(format!("{name} reads back wrong"));
                }
            }
            let others = |fields: &[Vec<u8>]| -> Vec<Vec<u8>> {
                fields.iter().filter(|f| !names.iter().any(|n| Comments::is_named(f, n))).cloned().collect()
            };
            let was_fields = was.map(|c| c.fields).unwrap_or_default();
            if others(&was_fields) != others(&comments.fields) {
                return fail("another comment changed".into());
            }
            same_tail(original, before.audio_at, temp, after.audio_at)
        }
    }
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn numbers_keep_their_total_and_zero_takes_the_item_out() {
        assert_eq!(TagField::TrackNumber.item("5").as_deref(), Some("5"));
        assert_eq!(TagField::TrackNumber.item("0"), None);
        assert_eq!(TagField::Year.item(" 2019 ").as_deref(), Some("2019"));
        assert_eq!(merged(TagField::TrackNumber, Some("5".into()), Some("3/12")).as_deref(), Some("5/12"));
        assert_eq!(merged(TagField::Year, Some("2020".into()), Some("2019")).as_deref(), Some("2020"));
        assert!(same_year(TagField::Year, Some("2019"), Some("2019-05-03")));
        assert!(!same_year(TagField::Year, Some("2020"), Some("2019-05-03")));
    }

    #[test]
    fn titles_are_kept_as_typed_and_references_are_trimmed() {
        assert_eq!(TagField::Title.item(" A ").as_deref(), Some(" A "));
        assert_eq!(TagField::Artist.item(" A ").as_deref(), Some("A"));
        assert_eq!(TagField::Genre.item("  "), None);
    }
}
