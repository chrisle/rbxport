//! The per-track blobs a player asks a database server for, built from the
//! analysis files and the cue table in the layouts rekordbox 7.2.11 sends
//! (measured against a CDJ-3000 where captured fixtures are available).
//! Missing VBR analysis retains the existing zero-filled compatibility reply.

use rbl_anlz::cues::{export_colour, HotCueColourType};
use rbl_anlz::{Anlz, Beat, Section};
use rbl_index::Cue;

/// An analysis tag as the `2c04` / `2d04` replies carry it: a little-endian
/// length, the tag framed as in the file, zero-padded to a multiple of four.
pub fn tag_blob(section: &Section) -> Vec<u8> {
    let framed_len = usize::try_from(section.len_tag()).unwrap_or(0);
    let padded = framed_len.div_ceil(4) * 4;
    let mut out = Vec::with_capacity(4 + padded);
    out.extend_from_slice(&u32::try_from(padded).unwrap_or(u32::MAX).to_le_bytes());
    out.extend_from_slice(&section.tag.0);
    out.extend_from_slice(&section.len_header().to_be_bytes());
    out.extend_from_slice(&section.len_tag().to_be_bytes());
    out.extend_from_slice(&section.header);
    out.extend_from_slice(&section.payload);
    out.resize(4 + padded, 0);
    out
}

/// The beat grid reply (`4602`): a 20-byte header — `00 00 08 00`, the beat
/// count, the byte length of the entries, 1, 1 — then 16 bytes a beat: the
/// beat number, a zero, the tempo ×100 and the time in milliseconds, all
/// little-endian, then eight `ff` bytes.
pub fn beat_grid_blob(beats: &[Beat]) -> Vec<u8> {
    let count = u32::try_from(beats.len()).unwrap_or(u32::MAX);
    let mut out = Vec::with_capacity(20 + beats.len() * 16);
    out.extend_from_slice(&[0x00, 0x00, 0x08, 0x00]);
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.saturating_mul(16).to_le_bytes());
    out.extend_from_slice(&1_u32.to_le_bytes());
    out.extend_from_slice(&1_u32.to_le_bytes());
    for beat in beats {
        out.push(u8::try_from(beat.beat_number).unwrap_or(0));
        out.push(0);
        out.extend_from_slice(&beat.tempo_x100.to_le_bytes());
        out.extend_from_slice(&beat.time_ms.to_le_bytes());
        out.extend_from_slice(&[0xff; 8]);
    }
    out
}

/// The four bytes rekordbox appends to every waveform preview; constant
/// across tracks, meaning unknown.
const PREVIEW_TAIL: [u8; 4] = [0x9e, 0xeb, 0x78, 0x10];

/// The waveform preview reply (`4402`): each of the 400 `PWAV` columns as
/// two bytes — height (the low five bits) then whiteness (the high three) —
/// then the 100 `PWV2` columns, then a fixed tail.
///
/// The columns go out as rekordbox's are: `PWV2` the height alone (1..=15)
/// and no height 0. A Nexus player checks this reply and discards the whole
/// preview when a `PWV2` byte is above 15, and treats a zero column as
/// unfinished (issue #278); analysis written by earlier versions of this app
/// has both. A rekordbox-written column is unchanged.
pub fn waveform_preview_blob(pwav: &[u8], pwv2: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(pwav.len() * 2 + pwv2.len() + 4);
    for &column in pwav {
        let column = rbl_anlz::encode::device_preview_byte(column);
        out.push(column & 0x1f);
        out.push(column >> 5);
    }
    out.extend(pwv2.iter().map(|&b| rbl_anlz::encode::device_tiny_preview_byte(b)));
    out.extend_from_slice(&PREVIEW_TAIL);
    out
}

/// The waveform detail reply (`4a02`): a 20-byte header — the column count,
/// 1, the count again, 150 (columns a second), 1, little-endian — then the
/// `PWV3` columns as they are.
pub fn waveform_detail_blob(pwv3: &[u8]) -> Vec<u8> {
    let count = u32::try_from(pwv3.len()).unwrap_or(u32::MAX);
    let mut out = Vec::with_capacity(20 + pwv3.len());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&1_u32.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&150_u32.to_le_bytes());
    out.extend_from_slice(&1_u32.to_le_bytes());
    out.extend_from_slice(pwv3);
    out
}

/// Byte at `0x34` of every extended cue entry, constant, meaning unknown.
const EXTENDED_CUE_UNKNOWN: u8 = 0x56;
/// The word after a comment, constant, meaning unknown.
const EXTENDED_CUE_AFTER_COMMENT: [u8; 4] = [0x2c, 0x00, 0x00, 0x00];

/// One cue as the extended list carries it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExtendedCue {
    pub position_ms: u32,
    /// Where a loop ends; 0 for a plain cue.
    pub out_ms: u32,
    /// 1–8 for hot cues A–H, 0 for a memory cue.
    pub hot_slot: u8,
    pub comment: String,
    /// `djmdCue.ColorTableIndex`; 0 for none.
    pub colour: u8,
    /// A memory cue's `djmdCue.Color`, 0 (Pink) to 7 (Purple), or `None`.
    pub memory_colour: Option<u8>,
}

impl From<&Cue> for ExtendedCue {
    fn from(cue: &Cue) -> Self {
        let hot_slot = cue.hot_letter().map_or(0, |letter| letter as u8 - b'A' + 1);
        Self {
            position_ms: cue.position_ms,
            out_ms: cue.out_ms,
            hot_slot: if (1..=8).contains(&hot_slot) {
                hot_slot
            } else {
                0
            },
            comment: String::new(),
            colour: cue.colour,
            memory_colour: if hot_slot == 0 { cue.memory_colour } else { None },
        }
    }
}

/// The extended cue-list reply (`4e02`): hot cues A–H first, then the memory
/// cues in the order given (rekordbox sends them in table order, not by
/// position, and chains each to its neighbours in that order). Returns the
/// blob and the entry count, which the reply repeats as its last argument.
/// Uncoloured hot cues take `colours`' RGB.
pub fn extended_cues_blob(cues: &[ExtendedCue], colours: HotCueColourType) -> (Vec<u8>, u32) {
    let mut hot: Vec<&ExtendedCue> = cues.iter().filter(|c| c.hot_slot != 0).collect();
    hot.sort_by_key(|c| c.hot_slot);
    let memory: Vec<&ExtendedCue> = cues.iter().filter(|c| c.hot_slot == 0).collect();

    let mut out = Vec::with_capacity((hot.len() + memory.len()) * 0x90);
    for cue in &hot {
        out.extend_from_slice(&extended_cue_entry(cue, None, None, colours));
    }
    let count = memory.len();
    for (index, cue) in memory.iter().enumerate() {
        let previous = index
            .checked_sub(1)
            .map(|i| u16::try_from(i).unwrap_or(u16::MAX));
        let next = (index + 1 < count).then(|| u16::try_from(index + 1).unwrap_or(u16::MAX));
        out.extend_from_slice(&extended_cue_entry(cue, previous, next, colours));
    }
    (
        out,
        u32::try_from(hot.len() + memory.len()).unwrap_or(u32::MAX),
    )
}

/// [OBS] V6 `GetVbrInf` returns 400 32-bit words and a trailing scalar.
const VBR_BLOB_LEN: usize = 1604;

/// The existing zero-filled `2504` / `4502` reply for unavailable analysis.
pub fn vbr_compatibility_blob() -> Vec<u8> {
    vec![0_u8; VBR_BLOB_LEN]
}

/// [OBS] rekordbox's DAT reader follows the path and VBR section with the
/// grid, two waveform headers and two cue headers. The `4502` reply uses
/// little-endian words for both the table and the trailing sample count.
pub(crate) fn vbr_blob(dat: &Anlz) -> Option<Vec<u8>> {
    let [path, vbr, grid, wave_a, wave_b, cue_a, cue_b, ..] = dat.sections.as_slice() else {
        return None;
    };
    if path.tag.0 != *b"PPTH" || vbr.tag.0 != *b"PVBR" || vbr.len_header() != 16
        || grid.tag.0 != *b"PQTZ" || grid.len_header() < 24
        || [wave_a, wave_b].iter().any(|wave| {
            !matches!(&wave.tag.0, b"PWAV" | b"PWV2") || wave.len_header() < 20
        })
        || [cue_a, cue_b].iter().any(|cue| cue.tag.0 != *b"PCOB" || cue.len_header() < 24)
    {
        return None;
    }

    let offset = match vbr.payload.len() {
        VBR_BLOB_LEN => 0,
        4 => VBR_BLOB_LEN - 4, // The compact section carries only the sample count.
        _ => return None,
    };
    let mut reply = vbr_compatibility_blob();
    for (output, recorded) in reply[offset..].chunks_exact_mut(4).zip(vbr.payload.chunks_exact(4)) {
        output.copy_from_slice(recorded);
        output.reverse();
    }
    Some(reply)
}

/// The last code in the device palette (65 entries).
const LAST_COLOUR_CODE: u8 = 64;

/// One entry: a fixed head to `0x48`, the comment's UTF-16LE byte length,
/// the comment with its NUL, a constant word, the colour (hot cues only),
/// and zero padding to the length rekordbox writes.
///
/// The colour is the code then the device RGB, the four bytes `PCO2` puts
/// after its comment, from the same palette as the USB export. [OBS] The
/// capture's hot cues carry `15 00 ff 00` here, code 21 and palette entry
/// 21's RGB, and its memory cues zeros; its source colours were not kept.
/// [OBS static, rekordbox 7.3.0 arm64] `PSvDBMain::GetUsbCueExtSharedContent`
/// @`0x101931bb4` writes the cue's own `ColorTableIndex` as the code, 0 for
/// none, then the RGB `ReceiveGetHotCueEvent` gives for the HOT CUE color in
/// use ([`HotCueColourType::link_default_index`]). Default-colour LINK
/// packets remain uncaptured. [ASSUME] A code past the palette is sent as 0.
fn extended_cue_entry(
    cue: &ExtendedCue,
    previous: Option<u16>,
    next: Option<u16>,
    colours: HotCueColourType,
) -> Vec<u8> {
    let comment: Vec<u8> = if cue.comment.is_empty() {
        Vec::new()
    } else {
        cue.comment
            .encode_utf16()
            .chain(std::iter::once(0))
            .flat_map(u16::to_le_bytes)
            .collect()
    };
    // rekordbox wrote 0x90 bytes for an entry with a nine-character comment:
    // 0x2a of zero padding after the colour. Kept relative to the comment.
    let len = 0x4a + comment.len() + 8 + 0x2a;
    let mut e = vec![0_u8; len];
    e[0..4].copy_from_slice(&u32::try_from(len).unwrap_or(0).to_le_bytes());
    e[4] = cue.hot_slot;
    // `01` a cue, `02` a loop.
    let is_loop = cue.out_ms > cue.position_ms;
    e[6] = if is_loop { 2 } else { 1 };
    e[10..12].copy_from_slice(&1000_u16.to_le_bytes());
    e[12..16].copy_from_slice(&cue.position_ms.to_le_bytes());
    e[16..20].copy_from_slice(&if is_loop { cue.out_ms } else { 0xffff_ffff }.to_le_bytes());
    // Memory cues chain to their neighbours; hot cues carry `ffff ffff`.
    let link = |value: Option<u16>| value.unwrap_or(0xffff).to_le_bytes();
    e[0x20..0x22].copy_from_slice(&link(previous));
    e[0x22..0x24].copy_from_slice(&link(next));
    e[0x34] = EXTENDED_CUE_UNKNOWN;
    // A memory cue's colour row, one up from its `Color`, 0 for none; a hot
    // cue's colour comes after the comment. [OBS static, rekordbox 7.2.19
    // arm64] `PSvDBMain::GetUsbCueExtSharedContent` @0x1018c9c98 writes
    // `Color + 1` here for a Color below 8 and 0 otherwise (#617), and
    // `parse_extended_cue` reads a player's back from the same byte.
    e[0x3a] = cue.memory_colour.map_or(0, |c| rbl_anlz::cues::memory_colour_row(i64::from(c)));
    e[0x48..0x4a].copy_from_slice(
        &u16::try_from(comment.len())
            .unwrap_or(u16::MAX)
            .to_le_bytes(),
    );
    let mut at = 0x4a;
    e[at..at + comment.len()].copy_from_slice(&comment);
    at += comment.len();
    e[at..at + 4].copy_from_slice(&EXTENDED_CUE_AFTER_COMMENT);
    at += 4;
    if cue.hot_slot != 0 {
        // A code past the palette has no RGB; send it as no colour.
        let code = if cue.colour > LAST_COLOUR_CODE {
            0
        } else {
            cue.colour
        };
        e[at] = code;
        let slot = u32::from(cue.hot_slot);
        let index = if code == 0 { colours.link_default_index(slot, is_loop).unwrap_or(0) } else { code };
        e[at + 1..at + 4].copy_from_slice(&export_colour(index, slot));
    }
    e
}

/// The colour overview readers start the columns immediately after the
/// fixed header and require a nonzero count of complete columns.
pub(crate) fn complete_colour_preview(section: &Section) -> bool {
    let (stride, header_size) = match &section.tag.0 {
        b"PWV4" => (6, 12),
        b"PWV6" => (3, 8),
        _ => return false,
    };
    if section.header.len() != header_size || section.waveform_stride() != Some(stride) {
        return false;
    }
    let Ok(count) = section.header[4..8].try_into().map(u32::from_be_bytes) else {
        return false;
    };
    usize::try_from(count)
        .ok()
        .and_then(|count| count.checked_mul(stride as usize))
        .is_some_and(|required| required != 0 && required <= section.payload.len())
}

/// The sections a track's blobs are built from, read once per file.
pub struct Analysis<'a> {
    pub dat: Option<&'a Anlz>,
    pub ext: Option<&'a Anlz>,
    pub two_ex: Option<&'a Anlz>,
}

impl Analysis<'_> {
    pub fn beat_grid(&self) -> Option<Vec<u8>> {
        let beats = self.dat?.beat_grid()?;
        Some(beat_grid_blob(&beats))
    }

    pub fn waveform_preview(&self) -> Option<Vec<u8>> {
        let dat = self.dat?;
        let (_, pwav) = dat.waveform(b"PWAV")?;
        if pwav.is_empty() {
            return None;
        }
        let pwv2 = dat.waveform(b"PWV2").map_or(&[][..], |(_, bytes)| bytes);
        Some(waveform_preview_blob(pwav, pwv2))
    }

    pub fn waveform_detail(&self) -> Option<Vec<u8>> {
        let (_, pwv3) = self.ext?.waveform(b"PWV3")?;
        Some(waveform_detail_blob(pwv3))
    }

    /// A tag by fourcc from the file named by its extension.
    pub fn tag(&self, fourcc: &[u8; 4], extension: &[u8; 3]) -> Option<Vec<u8>> {
        let file = match extension {
            b"EXT" => self.ext?,
            b"2EX" => self.two_ex?,
            b"DAT" => self.dat?,
            _ => return None,
        };
        let section = file.section(fourcc)?;
        if matches!((fourcc, extension), (b"PWV4", b"EXT") | (b"PWV6", b"2EX"))
            && !complete_colour_preview(section)
        {
            return None;
        }
        Some(tag_blob(section))
    }
}
