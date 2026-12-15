//! The collection as rekordbox's XML, for `File › Export Collection in xml
//! format`: what another rekordbox, or anything that reads the format,
//! takes in.
//!
//! A `DJ_PLAYLISTS` document: every track of the library as a `TRACK` with
//! its tags as attributes and its cues as `POSITION_MARK`s, and the playlist
//! tree as `NODE`s. An intelligent playlist is written as the tracks its
//! rule admits now, which is what rekordbox writes for one too. No `TEMPO`
//! entries: the grids live in the analysis files, and reading 38,681 of
//! them for one export is not what this is for.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::num::NonZeroU64;

use rbl_core::xml::escape;

use crate::{Cue, Library, Row, TrackSource};

/// rekordbox's `Colour` values for `ColorID` 1 to 8, in the palette's own
/// order (see `rbl_db::COLOR_NAMES`) [DOC: pyrekordbox's account of the format].
const COLOURS: [&str; 8] =
    ["0xFF007F", "0xFF0000", "0xFFA500", "0xFFFF00", "0x00FF00", "0x25FDE9", "0x0000FF", "0x660099"];

/// Read the committed keys together, since the index can predate analysis
/// that has already saved a new key. An empty value also overrides the index.
/// Zero has no unique match because the index also uses it for unreadable IDs.
pub fn read_committed_keys(db: &rbl_db::Library) -> rusqlite::Result<HashMap<u64, String>> {
    let mut query = db.connection().prepare(
        "SELECT c.ID, k.ScaleName FROM djmdContent c
         LEFT JOIN djmdKey k ON k.ID = c.KeyID WHERE c.rb_local_deleted = 0",
    )?;
    let mut keys = HashMap::new();
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let id = crate::load::text_or_default(row, 0)?;
        if let Ok(id) = id.parse::<NonZeroU64>() {
            keys.insert(id.get(), crate::load::text_or_default(row, 1)?);
        }
    }
    Ok(keys)
}

/// The whole indexed library as a document.
#[must_use]
pub fn export_xml(lib: &Library) -> String {
    export_xml_with_keys(lib, &HashMap::new())
}

/// The same indexed tracks and playlists, with current keys for rows still in
/// the database. The export keeps the stored spelling in either snapshot.
#[must_use]
pub fn export_xml_with_keys<S: std::hash::BuildHasher>(lib: &Library, keys: &HashMap<u64, String, S>) -> String {
    let mut out = String::with_capacity(lib.len() * 400);
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<DJ_PLAYLISTS Version=\"1.0.0\">\n");
    out.push_str("  <PRODUCT Name=\"rbxport\" Version=\"");
    out.push_str(env!("CARGO_PKG_VERSION"));
    out.push_str("\" Company=\"rbxport\"/>\n");
    let _ = writeln!(out, "  <COLLECTION Entries=\"{}\">", lib.len());
    for row in 0..u32::try_from(lib.len()).unwrap_or(u32::MAX) {
        push_track(&mut out, lib, row, keys);
    }
    out.push_str("  </COLLECTION>\n  <PLAYLISTS>\n");
    push_tree(&mut out, lib);
    out.push_str("  </PLAYLISTS>\n</DJ_PLAYLISTS>\n");
    out
}

fn push_track<S: std::hash::BuildHasher>(out: &mut String, lib: &Library, row: Row, keys: &HashMap<u64, String, S>) {
    let i = row as usize;
    let id = lib.ids.get(i).copied().unwrap_or(0);
    let key = keys.get(&id).map_or_else(|| lib.key_name(row), String::as_str);
    let bpm = f64::from(lib.bpm_x100.get(i).copied().unwrap_or(0)) / 100.0;
    let colour = lib.color.get(i).copied().unwrap_or(0) as usize;
    let _ = write!(
        out,
        "    <TRACK TrackID=\"{id}\" Name=\"{}\" Artist=\"{}\" Album=\"{}\" Genre=\"{}\" Label=\"{}\" \
         TotalTime=\"{}\" Year=\"{}\" AverageBpm=\"{bpm:.2}\" DateAdded=\"{}\" Comments=\"{}\" \
         PlayCount=\"{}\" Rating=\"{}\" Tonality=\"{}\" Location=\"{}\"",
        escape(lib.title.get(i)),
        escape(lib.artist_name(row)),
        escape(lib.album_name(row)),
        escape(lib.genre_name(row)),
        escape(lib.label_name(row)),
        lib.length_sec.get(i).copied().unwrap_or(0),
        lib.year.get(i).copied().unwrap_or(0),
        escape(lib.date_added.get(i)),
        escape(lib.comment.get(i)),
        lib.play_count.get(i).copied().unwrap_or(0),
        u32::from(lib.rating.get(i).copied().unwrap_or(0)) * 51,
        escape(key),
        escape(&location(lib.folder_path.get(i))),
    );
    if let Some(hex) = colour.checked_sub(1).and_then(|c| COLOURS.get(c)) {
        let _ = write!(out, " Colour=\"{hex}\"");
    }
    let cues = lib.cues_of(row);
    if cues.is_empty() {
        out.push_str("/>\n");
        return;
    }
    out.push_str(">\n");
    // The index is on true audio; rekordbox's XML is on its stored MP3
    // timeline (untrimmed delay + frame-map lead).
    let offset = rbl_core::mpeg::rekordbox_offset_ms(std::path::Path::new(lib.folder_path.get(i)));
    for cue in &cues {
        push_cue(out, cue, offset);
    }
    out.push_str("    </TRACK>\n");
}

fn push_cue(out: &mut String, cue: &Cue, offset_ms: i64) {
    // `Num` -1 is a memory cue; a hot cue is its slot from 0. `Type` 0 is a
    // cue and 4 a loop, which also carries its `End`.
    let num = cue.hot_letter().map_or(-1, |letter| i32::from(letter as u8) - i32::from(b'A'));
    let position_ms = rbl_core::mpeg::true_ms_to_stored(cue.position_ms, offset_ms);
    let out_ms = rbl_core::mpeg::true_ms_to_stored(cue.out_ms, offset_ms);
    let start = f64::from(position_ms) / 1000.0;
    if out_ms > position_ms {
        let end = f64::from(out_ms) / 1000.0;
        let _ = writeln!(out, "      <POSITION_MARK Name=\"\" Type=\"4\" Start=\"{start:.3}\" End=\"{end:.3}\" Num=\"{num}\"/>");
    } else {
        let _ = writeln!(out, "      <POSITION_MARK Name=\"\" Type=\"0\" Start=\"{start:.3}\" Num=\"{num}\"/>");
    }
}

/// The tree, depth-first in `Seq` order, folders as `Type="0"` and
/// playlists as `Type="1"` with their tracks.
fn push_tree(out: &mut String, lib: &Library) {
    let playlists = lib.playlists();
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); playlists.len()];
    let mut roots: Vec<usize> = Vec::new();
    for index in 0..playlists.len() {
        match playlists.parent.get(index).copied() {
            Some(parent) if parent != crate::NO_ID && (parent as usize) < playlists.len() => {
                if let Some(bucket) = children.get_mut(parent as usize) {
                    bucket.push(index);
                }
            }
            _ => roots.push(index),
        }
    }
    let _ = writeln!(out, "    <NODE Type=\"0\" Name=\"ROOT\" Count=\"{}\">", roots.len());
    // Iterative with a visited set, as the tree command walks it: a corrupt
    // parent cycle must not recurse for ever.
    let mut visited = vec![false; playlists.len()];
    let mut stack: Vec<(usize, usize, bool)> = roots.iter().rev().map(|&i| (i, 3, false)).collect();
    while let Some((index, depth, closing)) = stack.pop() {
        let indent = "  ".repeat(depth);
        if closing {
            let _ = writeln!(out, "{indent}</NODE>");
            continue;
        }
        if visited.get(index).copied().unwrap_or(true) {
            continue;
        }
        if let Some(slot) = visited.get_mut(index) {
            *slot = true;
        }
        let name = escape(playlists.name(index));
        if playlists.is_folder(index) {
            let below = children.get(index).cloned().unwrap_or_default();
            let _ = writeln!(out, "{indent}<NODE Name=\"{name}\" Type=\"0\" Count=\"{}\">", below.len());
            stack.push((index, depth, true));
            for &child in below.iter().rev() {
                stack.push((child, depth + 1, false));
            }
        } else {
            let source = if playlists.is_smart(index) {
                TrackSource::SmartPlaylist(index)
            } else {
                TrackSource::Playlist(index)
            };
            // Read after the guard: `source_rows` takes the playlists lock.
            let rows = lib.source_rows_unlocked(&playlists, &source);
            let _ = writeln!(out, "{indent}<NODE Name=\"{name}\" Type=\"1\" KeyType=\"0\" Entries=\"{}\">", rows.len());
            for row in rows {
                let _ = writeln!(out, "{indent}  <TRACK Key=\"{}\"/>", lib.ids.get(row as usize).copied().unwrap_or(0));
            }
            let _ = writeln!(out, "{indent}</NODE>");
        }
    }
    out.push_str("    </NODE>\n");
}

/// A path as rekordbox writes `Location`: `file://localhost` and the path
/// percent-encoded, `/` and the unreserved characters left as they are.
fn location(path: &str) -> String {
    let mut out = String::with_capacity(path.len() + 16);
    out.push_str("file://localhost");
    let path = path.replace('\\', "/");
    if !path.starts_with('/') {
        out.push('/');
    }
    for byte in path.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => out.push(char::from(byte)),
            _ => {
                let _ = write!(out, "%{byte:02X}");
            }
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn a_location_is_a_file_url_with_the_path_percent_encoded() {
        assert_eq!(location("/Users/me/Music/All U Need.mp3"), "file://localhost/Users/me/Music/All%20U%20Need.mp3");
        assert_eq!(location("C:\\Music\\x&y.mp3"), "file://localhost/C%3A/Music/x%26y.mp3");
        assert_eq!(location("/Müsic/♪.mp3"), "file://localhost/M%C3%BCsic/%E2%99%AA.mp3");
    }

    #[test]
    fn xml_exports_committed_keys_with_the_same_indexed_rows_and_fields() {
        use rbl_db::fixture::{self, track_id, Shape};
        use rbl_db::write::{TrackField, Writer};
        use rbl_db::{Library as Db, OpenMode};

        let dir = tempfile::tempdir().unwrap();
        let shape = Shape { tracks: 4, playlists: 1, tracks_per_playlist: 4, history_sessions: 0, ..Shape::default() };
        let location = fixture::build(dir.path(), shape).unwrap();
        let mut writer = Writer::open(location.clone(), dir.path().join("backups")).unwrap();
        writer.disable_automatic_backups();

        let updated = track_id(1);
        let cleared = track_id(2);
        writer.ensure_detected_key("Ebm").unwrap();
        writer.ensure_detected_key("F#m").unwrap();
        writer.set_field(&updated, TrackField::Key, "Ebm").unwrap();
        writer.set_field(&cleared, TrackField::Key, "F#m").unwrap();

        let reader = Db::open(location, OpenMode::ReadOnly).unwrap();
        let (indexed, _) = crate::load(&reader).unwrap();
        let old_xml = export_xml(&indexed);
        assert!(old_xml.contains("Tonality=\"Ebm\""));
        assert!(old_xml.contains("Tonality=\"F#m\""));

        writer.ensure_detected_key("2A").unwrap();
        writer.set_field(&updated, TrackField::Key, "2A").unwrap();
        writer.set_field(&cleared, TrackField::Key, "").unwrap();
        writer.set_field(&updated, TrackField::Title, "Only the key is refreshed").unwrap();

        let inserted = writer.library().connection().execute(
            "INSERT INTO djmdContent (ID, KeyID, created_at, updated_at)
             SELECT '0', KeyID, created_at, updated_at FROM djmdContent WHERE ID = ?1",
            [&updated],
        ).unwrap();
        assert_eq!(inserted, 1);
        let keys = read_committed_keys(&reader).unwrap();
        assert!(!keys.contains_key(&0), "zero cannot identify an indexed track");
        let exported = export_xml_with_keys(&indexed, &keys);
        let expected = old_xml.replace("Tonality=\"Ebm\"", "Tonality=\"2A\"")
            .replace("Tonality=\"F#m\"", "Tonality=\"\"");
        assert_eq!(exported, expected);

        let (refreshed, _) = crate::load(&reader).unwrap();
        let stable = export_xml(&refreshed);
        assert!(stable.contains("Tonality=\"2A\""));
        assert!(stable.contains("Only the key is refreshed"));
    }
}
