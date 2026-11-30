//! Row encoders for `export.pdb`.
//!
//! Field offsets mirror `crate::TrackRow` and friends exactly, because the
//! reader is what verifies the writer: anything written here is read back with
//! the same layout, and the layout itself was validated against a real
//! rekordbox-authored export.

use crate::build::{device_sql_string, push_device_sql_string};

/// Fixed portion of a track row, before the 21 string offsets.
const TRACK_FIXED_LEN: usize = 0x5e;
/// Number of string slots at the end of a track row.
pub const TRACK_STRINGS: usize = 21;

/// Slot numbers within a track row's string block.
pub mod slot {
    pub const ISRC: usize = 0;
    pub const HOT_CUE_AUTO_LOAD: usize = 7;
    /// The file's creation date (rekordbox's `DateCreated`).
    pub const DATE_CREATED: usize = 10;
    pub const RELEASE_DATE: usize = 11;
    pub const MIX_NAME: usize = 12;
    pub const ANALYZE_PATH: usize = 14;
    /// The date the track was added to the collection (rekordbox's
    /// `StockDate`, "Date Added"). Players sort and show DATE ADDED from
    /// this slot, not slot 10 [OBS XDJ-1000 with a rekordbox 7 export: a
    /// track with `DateCreated` 2025-08-07 and `StockDate` 2025-08-12 shows
    /// 2025-08-12; with this slot empty the column shows only its icon and
    /// the list is not sorted by date].
    pub const DATE_ADDED: usize = 15;
    pub const COMMENT: usize = 16;
    pub const TITLE: usize = 17;
    pub const FILENAME: usize = 19;
    pub const FILE_PATH: usize = 20;
}

/// Everything needed to write one track row.
#[derive(Debug, Clone, Default)]
pub struct TrackInput {
    /// Resolved final output format; absent retains the extension mapping.
    pub audio_file_type: Option<u16>,
    pub hot_cue_auto_load: bool,
    pub id: u32,
    pub artist_id: u32,
    pub album_id: u32,
    pub genre_id: u32,
    pub key_id: u32,
    pub label_id: u32,
    pub artwork_id: u32,
    pub color_id: u8,
    pub rating: u8,
    pub tempo_x100: u32,
    pub duration_sec: u16,
    pub year: u16,
    pub bitrate: u32,
    pub sample_rate: u32,
    pub file_size: u32,
    pub track_number: u32,
    pub play_count: u16,
    pub disc_number: u16,
    pub sample_depth: u16,
    /// `exportLibrary.db`'s `content.masterDbId`: the library the track was
    /// exported from. Written at `0x18`; see [`track_row`].
    pub master_db_id: u32,
    /// `exportLibrary.db`'s `content.masterContentId`: the track's id in that
    /// library. Written at `0x14`; see [`track_row`].
    pub master_content_id: u32,
    /// `exportLibrary.db`'s `content.contentLink`, written at `0x04`, which
    /// rekordbox fills with the same value [OBS: a rekordbox 7 stick,
    /// `0xc0700` in both on all but one of 1563 tracks]. See
    /// `rbl_core::device_content_link`.
    pub content_link: u32,
    pub title: String,
    pub filename: String,
    /// Media-relative, e.g. `/Contents/Artist/Album/Track.mp3`.
    pub file_path: String,
    /// Media-relative, e.g. `/PIONEER/USBANLZ/P001/00000001/ANLZ0000.DAT`.
    pub analyze_path: String,
    pub comment: String,
    /// Collection date: what a player shows as DATE ADDED.
    pub date_added: String,
    /// The file's creation date.
    pub date_created: String,
    pub release_date: String,
    pub mix_name: String,
    pub isrc: String,
}

fn put_u2(row: &mut [u8], at: usize, v: u16) {
    if let Some(slice) = row.get_mut(at..at + 2) {
        slice.copy_from_slice(&v.to_le_bytes());
    }
}
fn put_u4(row: &mut [u8], at: usize, v: u32) {
    if let Some(slice) = row.get_mut(at..at + 4) {
        slice.copy_from_slice(&v.to_le_bytes());
    }
}

/// Writes a row's slot on its page into bytes 2 and 3, as the slot times 32.
///
/// Rows that open with a u16 subtype carry this "index shift": tracks
/// (`0x24`), artists (`0x60`), albums (`0x80`), `property` (`0x0280`) and
/// `exportExt.pdb`'s tags (`0x0680`). rekordbox numbers every one of them
/// from 0 on each page [OBS: all 222 live track, artist, album and property
/// rows on the 17 data pages of a stick rekordbox 7 wrote]. The `DeviceSQL`
/// engine of NXS-era players reads the slot back from here: `rbp` 2.21 on
/// the XDJ-RX takes `*(u16 *)(row + 2) >> 5` as the row's slot in
/// `FUN_0032ceb0` and `FUN_0032db38` and keeps it as the cursor position.
/// Encoders write 0; the page builder numbers the row when it places it.
pub fn set_index_shift(row: &mut [u8], slot: u16) {
    put_u2(row, 2, slot.saturating_mul(32));
}

/// Encodes a track row.
///
/// The string block holds offsets relative to the start of the row, and the
/// strings themselves follow it. Every slot must point somewhere valid, so
/// unused slots point at a single shared empty string rather than at zero —
/// a zero offset reads back as an empty string too, but real files always point
/// at something and matching that keeps players on the path they exercise.
pub fn track_row(input: &TrackInput) -> Vec<u8> {
    let mut strings: Vec<String> = vec![String::new(); TRACK_STRINGS];
    let set = |strings: &mut Vec<String>, slot: usize, value: &str| {
        if let Some(entry) = strings.get_mut(slot) {
            entry.clear();
            entry.push_str(value);
        }
    };
    set(&mut strings, slot::ISRC, &input.isrc);
    set(&mut strings, slot::HOT_CUE_AUTO_LOAD, if input.hot_cue_auto_load { "ON" } else { "" });
    set(&mut strings, slot::DATE_CREATED, &input.date_created);
    set(&mut strings, slot::RELEASE_DATE, &input.release_date);
    set(&mut strings, slot::MIX_NAME, &input.mix_name);
    set(&mut strings, slot::ANALYZE_PATH, &input.analyze_path);
    set(&mut strings, slot::DATE_ADDED, &input.date_added);
    set(&mut strings, slot::COMMENT, &input.comment);
    set(&mut strings, slot::TITLE, &input.title);
    set(&mut strings, slot::FILENAME, &input.filename);
    set(&mut strings, slot::FILE_PATH, &input.file_path);

    let block_len = TRACK_STRINGS * 2;
    let mut row = vec![0_u8; TRACK_FIXED_LEN + block_len];

    // These are part of the record layout, not optional metadata. A zero
    // subtype makes the CDJ-3000 ignore the tracks; zero trailer words leave
    // its string columns misread. Pinned against rekordbox's MP3 export and
    // CDJ-3000 firmware browse/load tests (../rbxport-private/docs/audits/usb-track-records.md).
    put_u2(&mut row, 0x00, 0x24); // track record with 16-bit string offsets
    put_u2(&mut row, 0x02, 0); // index_shift: the row's slot, see `set_index_shift`
    put_u4(&mut row, 0x04, input.content_link); // CONTENTLINK, see `TrackInput::content_link`
    put_u4(&mut row, 0x08, input.sample_rate);
    put_u4(&mut row, 0x0c, 0); // composer_id
    put_u4(&mut row, 0x10, input.file_size);
    // The row is rekordbox's DJDBCONTENT row, and these two words are its
    // MASTERCONTENTID and MASTERDBID columns: the same two numbers rekordbox
    // puts in `exportLibrary.db`'s `content.masterContentId` and
    // `masterDbId` [OBS: on a stick rekordbox 7 wrote, all 1563 tracks in
    // both databases agree, e.g. track 1 `e4 ed d8 0c` = 215543268 and
    // `8d 56 4c 1a` = 441210509]. The XDJ-700 1.15 firmware names both
    // columns in its own DJDBCONTENT schema.
    put_u4(&mut row, 0x14, input.master_content_id);
    put_u4(&mut row, 0x18, input.master_db_id);
    put_u4(&mut row, 0x1c, input.artwork_id);
    put_u4(&mut row, 0x20, input.key_id);
    put_u4(&mut row, 0x24, 0); // original_artist_id
    put_u4(&mut row, 0x28, input.label_id);
    put_u4(&mut row, 0x2c, 0); // remixer_id
    put_u4(&mut row, 0x30, input.bitrate);
    put_u4(&mut row, 0x34, input.track_number);
    put_u4(&mut row, 0x38, input.tempo_x100);
    put_u4(&mut row, 0x3c, input.genre_id);
    put_u4(&mut row, 0x40, input.album_id);
    put_u4(&mut row, 0x44, input.artist_id);
    put_u4(&mut row, 0x48, input.id);
    put_u2(&mut row, 0x4c, input.disc_number);
    put_u2(&mut row, 0x4e, input.play_count);
    put_u2(&mut row, 0x50, input.year);
    put_u2(&mut row, 0x52, input.sample_depth);
    put_u2(&mut row, 0x54, input.duration_sec);
    put_u2(&mut row, 0x56, 0x29);
    if let Some(b) = row.get_mut(0x58) {
        *b = input.color_id;
    }
    if let Some(b) = row.get_mut(0x59) {
        *b = input.rating;
    }
    put_u2(&mut row, 0x5a, input.audio_file_type.unwrap_or_else(|| audio_file_type(&input.filename)));
    put_u2(&mut row, 0x5c, 3);

    // Append each string, recording where it landed. Long strings start
    // on a four-byte boundary of the row, as rekordbox writes them.
    let mut offsets = [0_u16; TRACK_STRINGS];
    for (slot, text) in strings.iter().enumerate() {
        let at = u16::try_from(push_device_sql_string(&mut row, text)).unwrap_or(0);
        if let Some(entry) = offsets.get_mut(slot) {
            *entry = at;
        }
    }
    for (slot, offset) in offsets.iter().enumerate() {
        put_u2(&mut row, TRACK_FIXED_LEN + slot * 2, *offset);
    }

    row
}

/// `DeviceSQL`'s audio format code, from the exported filename (which can
/// differ from the source after compatibility conversion).
pub fn audio_file_type(filename: &str) -> u16 {
    let extension = std::path::Path::new(filename)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    match extension.to_ascii_lowercase().as_str() {
        "mp3" => 1,
        "aac" => 2,
        "mp4" => 3,
        "m4a" => 4,
        "flac" => 5,
        "wav" => 11,
        "aif" | "aiff" => 12,
        _ => 0,
    }
}

/// `genres` and `labels`: u4 id then an inline string.
pub fn simple_named_row(id: u32, name: &str) -> Vec<u8> {
    let mut row = id.to_le_bytes().to_vec();
    row.extend_from_slice(&device_sql_string(name));
    row
}

/// `artwork`: u4 id then the media-relative path of the image, e.g.
/// `/PIONEER/Artwork/00001/a1.jpg` — the same shape as a genre row.
pub fn artwork_row(id: u32, path: &str) -> Vec<u8> {
    simple_named_row(id, path)
}

/// `keys`: the id appears twice.
pub fn key_row(id: u32, name: &str) -> Vec<u8> {
    let mut row = id.to_le_bytes().to_vec();
    row.extend_from_slice(&id.to_le_bytes());
    row.extend_from_slice(&device_sql_string(name));
    row
}

/// `colors`: four zero bytes, the id as one byte, the id again as two, one
/// pad byte, then the name [OBS 7.2.11: `00 00 00 00 01 01 00 00 0b "Pink"`,
/// `00 00 00 00 02 02 00 00 09 "Red"`].
pub fn color_row(id: u16, name: &str) -> Vec<u8> {
    let mut row = vec![0_u8; 8];
    row[4] = u8::try_from(id).unwrap_or(0);
    put_u2(&mut row, 5, id);
    row.extend_from_slice(&device_sql_string(name));
    row
}

/// `categories` (type 17), one browse category: the menu item, the row's
/// `category.category_id`, a byte fixed per menu item, flags (bit 0 hidden),
/// then the position among the shown categories, 0 for a hidden one.
///
/// ```text
///   01 00  01 00  63  01  00 00   GENRE, hidden
///   05 00  06 00  05  00  0b 00   BPM, shown eleventh
/// ```
///
/// What the per-item byte and the upper flag bits mean is [UNKNOWN].
/// rekordbox wrote the same values whether the category was shown or not
/// [OBS rekordbox 7 export with BPM shown, #619], so they come from
/// [`crate::reference::CATEGORIES`]; an item missing there gets 99, the value
/// rekordbox gives most items.
pub fn category_row(menu_item: u16, id: u16, visible: bool, seq: u16) -> Vec<u8> {
    let reference = crate::reference::CATEGORIES.iter().find(|row| row.get(..2) == Some(&menu_item.to_le_bytes()[..]));
    let fixed = reference.and_then(|row| row.get(4)).copied().unwrap_or(0x63);
    let flags = reference.and_then(|row| row.get(5)).copied().unwrap_or(0) & !1;
    let mut row = vec![0_u8; 8];
    put_u2(&mut row, 0, menu_item);
    put_u2(&mut row, 2, id);
    row[4] = fixed;
    row[5] = flags | u8::from(!visible);
    put_u2(&mut row, 6, if visible { seq } else { 0 });
    row
}

/// `sorts` (type 18), one sort option: the menu item, the row's
/// `sort.sort_id`, flags (bit 0 off, bit 1 the column shown beside the track
/// name), the position among the active options (0 when off), then a zero
/// word.
///
/// ```text
///   15 00  07 00  03  00  00 00   COMMENTS, off, the right column
///   05 00  04 00  02  01  00 00   BPM, first, the right column
/// ```
///
/// [OBS 7.2.11 reference rows; rekordbox 7 export with the Sort and Column
/// tabs changed, #619]
pub fn sort_row(menu_item: u16, id: u16, visible: bool, seq: u8, sub_column: bool) -> Vec<u8> {
    let mut row = vec![0_u8; 8];
    put_u2(&mut row, 0, menu_item);
    put_u2(&mut row, 2, id);
    row[4] = u8::from(!visible) | u8::from(sub_column) << 1;
    row[5] = if visible { seq } else { 0 };
    row
}

/// The `dbVersion` rekordbox writes in both `property` tables [OBS 7.2.11,
/// 7.2.14].
pub const PROPERTY_DB_VERSION: &str = "1000";

/// The one live row of `property`, page type 19: the Device Library's copy
/// of `exportLibrary.db`'s `property` row, plus the Device Library's own
/// background colour.
///
/// The layout was read from rekordbox 7.2.14's rows on a 1317-track stick
/// [OBS 2026-10-08]. The count, date, version and name matched that stick's
/// `exportLibrary.db` `property` row. Changing only "Background Color :
/// Device Library" from Yellow to Blue changed only byte 9, from 4 to 7:
///
/// ```text
/// 0x00  80 02        constant
/// 0x02  u16          index shift, row index << 5
/// 0x04  u32          numberOfContents
/// 0x08  00           constant
/// 0x09  u8           background colour, 0 Default, 1..8 Pink..Purple
/// 0x0a  00 00        constant
/// 0x0c  string       createdDate, YYYY-MM-DD
///       19 1e        constant [UNKNOWN]
///       string       dbVersion
///       string       deviceName
///       8 zero bytes, then padding to a multiple of four
/// ```
///
/// rekordbox does not change the row in place. It adds a new row and clears
/// the old row's presence bit, so the page holds one live row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdbProperty {
    pub device_name: String,
    pub db_version: String,
    pub contents: u32,
    pub created_date: String,
    pub background_color: u8,
}

impl Default for PdbProperty {
    fn default() -> Self {
        Self {
            device_name: String::new(),
            db_version: PROPERTY_DB_VERSION.to_owned(),
            contents: 0,
            created_date: String::new(),
            background_color: 0,
        }
    }
}

/// The bytes between the date and the version string [OBS, UNKNOWN].
pub(crate) const PROPERTY_GAP: [u8; 2] = [0x19, 0x1e];
/// Offset of the date string in a `property` row.
pub(crate) const PROPERTY_DATE_AT: usize = 0x0c;
/// Offset of the background colour in a `property` row.
pub(crate) const PROPERTY_COLOR_AT: usize = 0x09;

/// Encodes the `property` row as row 0 of its page. Returns `None` when the
/// date is not ten ASCII bytes or the version is not ASCII. A row with a
/// wrong date length is refused, not written.
#[must_use]
pub fn property_row(property: &PdbProperty) -> Option<Vec<u8>> {
    let date = &property.created_date;
    if date.len() != 10 || !date.is_ascii() || !property.db_version.is_ascii() {
        return None;
    }
    let mut row = vec![0x80, 0x02, 0x00, 0x00];
    row.extend_from_slice(&property.contents.to_le_bytes());
    row.extend_from_slice(&[0x00, property.background_color, 0x00, 0x00]);
    row.extend_from_slice(&crate::build::short_ascii(date));
    row.extend_from_slice(&PROPERTY_GAP);
    row.extend_from_slice(&crate::build::short_ascii(&property.db_version));
    // Where rekordbox puts a long or UTF-16 device name here is not
    // observed [UNKNOWN]; the readers parse this row in sequence.
    row.extend_from_slice(&device_sql_string(&property.device_name));
    row.extend_from_slice(&[0; 8]);
    while !row.len().is_multiple_of(4) {
        row.push(0);
    }
    Some(row)
}

/// `artists`: the name is located by a one-byte offset from the row start.
///
/// A short name follows at `0x0a`; a long or UTF-16 name starts at `0x0c`
/// after two zero bytes [OBS: rekordbox's `60 00 e0 03 76 00 00 00 03 0c 00 00`
/// before `90 0e 00 00 "LÜRUM"`, and `0x0a` for all 666 short names on the
/// same stick].
pub fn artist_row(id: u32, name: &str) -> Vec<u8> {
    let mut row = vec![0_u8; 10];
    put_u2(&mut row, 0x00, 0x60); // subtype: near offset
    put_u4(&mut row, 0x04, id);
    row[0x08] = 0x03; // constant rekordbox writes
    let at = push_device_sql_string(&mut row, name);
    row[0x09] = u8::try_from(at).unwrap_or(0x0a);
    row
}

/// `albums`: like artists, with an artist reference and a wider prefix.
///
/// The row rekordbox 7.2.11 writes for album 1, "Freak EP", by no artist
/// [OBS 2026-09-17]:
///
/// ```text
///   80 00  00 00  00 00 00 00  00 00 00 00  01 00 00 00  00 00 00 00  03  16  13 "Freak EP"
///   type   shift  (zero)       artist       id           (zero)       03  ofs name
/// ```
///
/// The id is the fourth word and the artist the third; an earlier version
/// of this writer had them the other way round, which a player reads as
/// every album having id 0.
///
/// A long or UTF-16 name starts at `0x18` after two zero bytes instead
/// [OBS: rekordbox's `03 18 00 00` before `90 3a 00 00 "Café Del Mar
/// (Extended Mix)"`].
pub fn album_row(id: u32, artist_id: u32, name: &str) -> Vec<u8> {
    let mut row = vec![0_u8; ALBUM_NAME_AT];
    put_u2(&mut row, 0x00, 0x80);
    put_u4(&mut row, 0x08, artist_id);
    put_u4(&mut row, 0x0c, id);
    row[0x14] = 0x03; // constant rekordbox writes
    let at = push_device_sql_string(&mut row, name);
    row[0x15] = u8::try_from(at).unwrap_or(0x16);
    row
}

/// Where an `albums` row's id sits, and where its name starts.
pub const ALBUM_ID_AT: usize = 0x0c;
pub const ALBUM_NAME_AT: usize = 0x16;

/// `playlist_tree`: parent, sort order, id, folder flag, then the name.
/// `playlist_tree`: parent, a word rekordbox leaves at zero, sort order, id,
/// folder flag, then the name at offset 20.
///
/// The row rekordbox 7.2.11 writes for a playlist called NP3-TEST-MP3 with
/// id 1 at the root [OBS 2026-09-17]:
///
/// ```text
///   00 00 00 00  00 00 00 00  00 00 00 00  01 00 00 00  00 00 00 00  1b "NP3-TEST-MP3"
///   parent       (zero)       sort order   id           folder       name
/// ```
///
/// Five words, not four: the zero word between the parent and the sort
/// order is in every rekordbox row, and a player reads the name from
/// offset 20. rekordcrate calls it `unknown`.
pub fn playlist_row(id: u32, parent_id: u32, sort_order: u32, is_folder: bool, name: &str) -> Vec<u8> {
    let mut row = Vec::with_capacity(PLAYLIST_NAME_AT + name.len() + 2);
    row.extend_from_slice(&parent_id.to_le_bytes());
    row.extend_from_slice(&0_u32.to_le_bytes());
    row.extend_from_slice(&sort_order.to_le_bytes());
    row.extend_from_slice(&id.to_le_bytes());
    row.extend_from_slice(&u32::from(is_folder).to_le_bytes());
    row.extend_from_slice(&device_sql_string(name));
    row
}

/// Where the name starts in a `playlist_tree` row.
pub const PLAYLIST_NAME_AT: usize = 20;

/// `playlist_entries`: position, track, playlist.
pub fn playlist_entry_row(entry_index: u32, track_id: u32, playlist_id: u32) -> Vec<u8> {
    let mut row = Vec::with_capacity(12);
    row.extend_from_slice(&entry_index.to_le_bytes());
    row.extend_from_slice(&track_id.to_le_bytes());
    row.extend_from_slice(&playlist_id.to_le_bytes());
    row
}

#[cfg(test)]
mod tests {
    #[test]
    fn artist_sub_column_is_independent_of_visibility_and_fresh_defaults() {
        // ARTIST is menu item 2 / sort row 2; COMMENTS is item 21 / row 7.
        assert_eq!(super::sort_row(2, 2, true, 3, true), [2, 0, 2, 0, 2, 3, 0, 0]);
        assert_eq!(super::sort_row(2, 2, false, 0, true), [2, 0, 2, 0, 3, 0, 0, 0]);
        assert_eq!(super::sort_row(21, 7, false, 0, false), [21, 0, 7, 0, 1, 0, 0, 0]);
        assert!(crate::reference::SORTS.iter().all(|row| row[4] & 2 == 0),
            "fresh defaults must not carry a reference device's personal column choice");
    }
}
