//! rekordbox's XML collection: reading one into the library.
//!
//! `File › Export Collection in xml format` in rekordbox writes a
//! `DJ_PLAYLISTS` document: a `COLLECTION` of `TRACK` elements, each with
//! its tags as attributes and its `POSITION_MARK` cues as children, and a
//! `PLAYLISTS` tree of `NODE`s — `Type="0"` a folder, `Type="1"` a playlist
//! whose `TRACK Key="…"` children name tracks by their `TrackID`. Locations
//! are `file://localhost` URLs, percent-encoded.
//!
//! Importing goes through the writer's own paths — [`Writer::import_files`]
//! for the files, [`Writer::create_folder`], [`Writer::create_playlist`] and
//! [`Writer::add_tracks`] for the tree, [`Writer::add_cue`] and
//! [`Writer::add_loop`] for the marks — so every row lands in the shape the
//! writer already makes. A track whose file is already in the library is
//! reused rather than doubled, and keeps its own cues.
//!
//! Importing a document whose folders or playlists already stand in the
//! library (issue #152) replaces them, as rekordbox does, rather than making
//! a second same-named list. rekordbox's
//! `browse::TreeViewer::treeMessageImportPlaylistFromBridge` (rekordbox
//! 7.2.19 arm64 @0x101569698) looks for a list with the same name first and
//! asks, under the title "Import", "One or several lists with the same name
//! already exist." and "Do you want to replace them with the one you're
//! importing?" (OK/Cancel); on OK `DatabaseMediator::construct_master_playlist`
//! (@0x100c5ca54) deletes the same-named lists (`rekordboxDBController::deleteList`
//! through vtable slot 0x330, @0x100c5cd18) and makes the imported ones
//! [OBS static]. Here [`same_named_lists`] finds them before anything is
//! written, so the caller can ask, and [`import`] then replaces them: a
//! same-named folder is kept as the container of what the document holds
//! under it, and a same-named playlist ends up with exactly the document's
//! tracks in the document's order, so tracks removed or reordered since the
//! last import are applied. Lists the document does not name are left alone.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use rbl_core::xml::{attribute, tags, Tag};
use rusqlite::params;

use crate::write::{ImportOutcome, MembershipReplacement, Writer, ATTRIBUTE_FOLDER, ATTRIBUTE_PLAYLIST, ROOT};
use crate::{Library, Result};

/// How many document tracks [`import`] hands the batch importer at once:
/// large enough that the one pass over the library's paths each batch makes
/// is shared by many files, small enough that progress moves.
const IMPORT_CHUNK: usize = 250;

/// One `POSITION_MARK`.
#[derive(Debug, Clone, PartialEq)]
pub struct XmlCue {
    /// `Num`: -1 a memory cue, 0 and up a hot cue A, B, C …
    pub num: i32,
    pub start_secs: f64,
    /// `End`, for a loop.
    pub end_secs: Option<f64>,
}

/// One `TRACK` of the collection.
#[derive(Debug, Clone, PartialEq)]
pub struct XmlTrack {
    pub id: String,
    pub title: String,
    pub artist: String,
    /// The file, decoded from `Location`; `None` when the URL is not a file.
    pub path: Option<PathBuf>,
    /// Stars, 0 to 5, from the 0/51/…/255 `Rating`.
    pub rating: u8,
    pub comment: String,
    pub cues: Vec<XmlCue>,
}

/// One `NODE` of the playlist tree, flattened with its depth.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XmlNode {
    pub name: String,
    pub folder: bool,
    pub depth: usize,
    /// `TrackID`s, for a playlist.
    pub track_ids: Vec<String>,
}

/// A parsed document.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct XmlLibrary {
    pub tracks: Vec<XmlTrack>,
    /// The tree in document order, the `ROOT` node left out.
    pub nodes: Vec<XmlNode>,
}

impl XmlLibrary {
    /// Parses a document. Anything that is not a `DJ_PLAYLISTS` document
    /// parses as empty.
    #[must_use]
    pub fn parse(text: &str) -> Self {
        let mut library = Self::default();
        let mut in_collection = false;
        let mut in_playlists = false;
        let mut track: Option<XmlTrack> = None;
        // The tree's depth below ROOT, and which node is open.
        let mut depth: usize = 0;
        let mut open_node: Option<usize> = None;
        let mut node_stack: Vec<Option<usize>> = Vec::new();
        for tag in tags(text) {
            match tag {
                Tag::Open { name, attributes, closed } => match name.as_str() {
                    "COLLECTION" => in_collection = !closed,
                    "PLAYLISTS" => in_playlists = !closed,
                    "TRACK" if in_collection => {
                        let parsed = XmlTrack {
                            id: attribute(&attributes, "TrackID"),
                            title: attribute(&attributes, "Name"),
                            artist: attribute(&attributes, "Artist"),
                            path: file_path(&attribute(&attributes, "Location")),
                            rating: stars(&attribute(&attributes, "Rating")),
                            comment: attribute(&attributes, "Comments"),
                            cues: Vec::new(),
                        };
                        if closed {
                            library.tracks.push(parsed);
                        } else {
                            track = Some(parsed);
                        }
                    }
                    "POSITION_MARK" => {
                        if let Some(current) = track.as_mut() {
                            let end = attribute(&attributes, "End");
                            current.cues.push(XmlCue {
                                num: attribute(&attributes, "Num").trim().parse().unwrap_or(-1),
                                start_secs: attribute(&attributes, "Start").trim().parse().unwrap_or(0.0),
                                end_secs: (!end.trim().is_empty()).then(|| end.trim().parse().unwrap_or(0.0)),
                            });
                        }
                    }
                    "NODE" if in_playlists => {
                        let is_root = depth == 0;
                        let index = if is_root {
                            None
                        } else {
                            library.nodes.push(XmlNode {
                                name: attribute(&attributes, "Name"),
                                folder: attribute(&attributes, "Type").trim() != "1",
                                // Below ROOT, which is depth 0 here.
                                depth: depth - 1,
                                track_ids: Vec::new(),
                            });
                            Some(library.nodes.len() - 1)
                        };
                        if closed {
                            continue;
                        }
                        node_stack.push(open_node);
                        open_node = index;
                        depth += 1;
                    }
                    "TRACK" if in_playlists => {
                        if let Some(node) = open_node.and_then(|i| library.nodes.get_mut(i)) {
                            node.track_ids.push(attribute(&attributes, "Key"));
                        }
                    }
                    _ => {}
                },
                Tag::Close { name } => match name.as_str() {
                    "COLLECTION" => in_collection = false,
                    "PLAYLISTS" => in_playlists = false,
                    "TRACK" if in_collection => {
                        if let Some(done) = track.take() {
                            library.tracks.push(done);
                        }
                    }
                    "NODE" if in_playlists => {
                        depth = depth.saturating_sub(1);
                        open_node = node_stack.pop().flatten();
                    }
                    _ => {}
                },
            }
        }
        library
    }
}

/// The path a `Location` names: `file://localhost/Users/…`, percent-encoded.
/// A URL to anything but a file is not a path.
/// The file a `file://` URL names, percent-decoded; `None` for another
/// scheme or nothing.
pub(crate) fn file_path(location: &str) -> Option<PathBuf> {
    let rest = location.strip_prefix("file://")?;
    // `file://localhost/x` and `file:///x` both mean `/x`.
    let path = rest.strip_prefix("localhost").unwrap_or(rest);
    let decoded = percent_decode(path);
    if decoded.is_empty() {
        return None;
    }
    // A Windows path arrives as `/C:/Users/…`.
    let decoded = if decoded.len() > 2 && decoded.as_bytes()[0] == b'/' && decoded.as_bytes()[2] == b':' {
        decoded.get(1..).unwrap_or("").to_owned()
    } else {
        decoded
    };
    Some(PathBuf::from(decoded))
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&byte) = bytes.get(i) {
        if byte == b'%' && i + 2 < bytes.len() {
            if let Ok(value) = u8::from_str_radix(text.get(i + 1..i + 3).unwrap_or(""), 16) {
                out.push(value);
                i += 3;
                continue;
            }
        }
        out.push(byte);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Stars from rekordbox's `Rating`: 0, 51, 102, 153, 204, 255.
fn stars(rating: &str) -> u8 {
    let value: u32 = rating.trim().parse().unwrap_or(0);
    u8::try_from((value + 25) / 51).unwrap_or(5).min(5)
}

/// Stars from iTunes's 0 to 100, twenty a star.
pub(crate) fn stars_of_hundred(rating: u32) -> u8 {
    u8::try_from((rating + 10) / 20).unwrap_or(5).min(5)
}

/// What importing a document did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct XmlImportReport {
    /// Tracks added to the library.
    pub imported: usize,
    /// Tracks whose file was already in the library, reused as they are.
    pub existing: usize,
    /// One line per track that could not be added, saying why.
    pub skipped: Vec<String>,
    /// Playlists and folders made.
    pub playlists: usize,
    /// Playlists and folders already in the library under the same parent,
    /// name and kind, replaced by the document's rather than made a second
    /// time.
    pub playlists_replaced: usize,
    /// Membership rows written: tracks added to new playlists, and the tracks
    /// of a replaced playlist whose contents or order changed.
    pub playlist_tracks: usize,
    /// Cues and loops added to the tracks that were imported.
    pub cues: usize,
    /// The tracks that landed, `(id, title)`, so they can be analysed.
    pub tracks: Vec<(String, String)>,
    /// The exact membership rows of every replaced playlist whose contents
    /// or order changed, in document order: what Undo puts back (#501).
    pub replacements: Vec<MembershipReplacement>,
}

/// A cut-down copy holding only the playlists at `keep` — indices into
/// `library.nodes` — the folders they sit inside so their filing survives, and
/// only the tracks those playlists name.
///
/// For a selective import: the Sync Manager's iTunes column, where the DJ ticks
/// some playlists rather than the whole library. An index out of range, or a
/// folder with none of its playlists kept, is left out.
#[must_use]
pub fn subset(library: &XmlLibrary, keep: &std::collections::BTreeSet<usize>) -> XmlLibrary {
    // Each node's parent: the nearest node before it a level shallower, which
    // in a depth-first flattening is exactly its container.
    let mut parents: Vec<Option<usize>> = Vec::with_capacity(library.nodes.len());
    let mut ancestors: Vec<usize> = Vec::new();
    for (index, node) in library.nodes.iter().enumerate() {
        ancestors.truncate(node.depth);
        parents.push(ancestors.last().copied());
        ancestors.push(index);
    }

    // Every kept playlist and the folders above it, walked up through parents.
    let mut include = vec![false; library.nodes.len()];
    for &start in keep {
        let mut at = (start < library.nodes.len()).then_some(start);
        while let Some(index) = at {
            if include[index] {
                break;
            }
            include[index] = true;
            at = parents[index];
        }
    }

    let mut nodes = Vec::new();
    let mut wanted: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for (index, node) in library.nodes.iter().enumerate() {
        if !include[index] {
            continue;
        }
        if !node.folder {
            wanted.extend(node.track_ids.iter().map(String::as_str));
        }
        nodes.push(node.clone());
    }
    let tracks = library.tracks.iter().filter(|track| wanted.contains(track.id.as_str())).cloned().collect();
    XmlLibrary { tracks, nodes }
}

/// Imports a parsed document through the writer.
///
/// `progress` is told how many tracks are done of how many, after each.
pub fn import(writer: &mut Writer, library: &XmlLibrary, progress: &mut dyn FnMut(usize, usize)) -> Result<XmlImportReport> {
    let mut report = XmlImportReport::default();
    // `TrackID` → the library's content id, for the playlists.
    let mut ids: HashMap<&str, String> = HashMap::with_capacity(library.tracks.len());
    let total = library.tracks.len();
    let mut done = 0;
    // The tracks go through the batch importer a chunk at a time (#1375):
    // one pass over the library's paths and one transaction per chunk, and
    // no tag read for a file the library already holds. One at a time, each
    // already-held file was opened and its tags read before the library was
    // searched for it twice by path, a column with no index, so a sync of
    // tracks that were mostly there already took minutes per hundred.
    for chunk in library.tracks.chunks(IMPORT_CHUNK) {
        // Looked at once, so each present file lines up with its outcome.
        let present: Vec<bool> = chunk.iter().map(|track| track.path.as_deref().is_some_and(Path::is_file)).collect();
        let paths: Vec<PathBuf> = chunk
            .iter()
            .zip(&present)
            .filter_map(|(track, &present)| track.path.as_deref().filter(|_| present).map(Path::to_path_buf))
            .collect();
        let mut outcomes = writer.import_files(&paths)?.into_iter();
        let mut ratings: Vec<(String, u8)> = Vec::new();
        for (track, &present) in chunk.iter().zip(&present) {
            let label = if track.artist.is_empty() { track.title.clone() } else { format!("{} — {}", track.artist, track.title) };
            let Some(path) = track.path.as_deref() else {
                report.skipped.push(format!("{label}: not a file"));
                continue;
            };
            if !present {
                report.skipped.push(format!("{label}: {} is not there", path.display()));
                continue;
            }
            match outcomes.next() {
                Some(ImportOutcome::Added(id)) => {
                    report.imported += 1;
                    // What the file's tags do not carry and the document does.
                    if track.rating > 0 {
                        ratings.push((id.clone(), track.rating));
                    }
                    if !track.comment.trim().is_empty() {
                        writer.set_comment(&id, track.comment.trim())?;
                    }
                    report.cues += add_cues(writer, &id, &track.cues)?;
                    report.tracks.push((id.clone(), track.title.clone()));
                    ids.insert(track.id.as_str(), id);
                }
                // Already in the library: reused, with its own cues kept.
                Some(ImportOutcome::Existing(id)) => {
                    report.existing += 1;
                    ids.insert(track.id.as_str(), id);
                }
                Some(ImportOutcome::Refused(reason)) => report.skipped.push(format!("{label}: {reason}")),
                // One outcome per path is the importer's contract.
                None => report.skipped.push(format!("{label}: not imported")),
            }
        }
        // Each newly imported track appears once in a chunk (a second
        // document track at the same file is `Existing`), so one call takes
        // every rating.
        writer.set_ratings(&ratings)?;
        done += chunk.len();
        progress(done, total);
    }

    // The tree, in document order: a node's parent is the nearest open node
    // one level up, so a stack of the ids made or reused so far finds it.
    let mut parents: Vec<String> = vec![ROOT.to_owned()];
    // Every node this run has made or reused, so two same-named siblings in
    // the document pair off with two in the library rather than both landing
    // in the first.
    let mut claimed: HashSet<String> = HashSet::new();
    for node in &library.nodes {
        parents.truncate(node.depth + 1);
        let parent = parents.last().cloned().unwrap_or_else(|| ROOT.to_owned());
        let attribute = if node.folder { ATTRIBUTE_FOLDER } else { ATTRIBUTE_PLAYLIST };
        let members: Vec<String> = if node.folder {
            Vec::new()
        } else {
            let mut seen = HashSet::new();
            node.track_ids
                .iter()
                .filter_map(|key| ids.get(key.as_str()).cloned())
                .filter(|id| seen.insert(id.clone()))
                .collect()
        };
        let id = if let Some(id) = existing_node(writer.library(), &parent, &node.name, attribute, &claimed)? {
            report.playlists_replaced += 1;
            if !node.folder {
                // One transaction: a failure leaves the old members as they were.
                let (changed, replacement) = writer.set_tracks_with_undo(&id, &members)?;
                report.playlist_tracks += changed.rows;
                report.replacements.extend(replacement);
            }
            id
        } else {
            report.playlists += 1;
            let id = if node.folder {
                writer.create_folder(&node.name, &parent)?
            } else {
                writer.create_playlist(&node.name, &parent)?
            };
            if !members.is_empty() {
                report.playlist_tracks += writer.add_tracks(&id, &members)?.rows;
            }
            id
        };
        claimed.insert(id.clone());
        parents.push(id);
    }
    Ok(report)
}

/// The names of the folders and playlists [`import`] would replace: those
/// that already stand in the library under the same parent with the same
/// name and kind, in document order. Read-only, so a caller can ask before
/// importing, as rekordbox does.
pub fn same_named_lists(library: &Library, document: &XmlLibrary) -> Result<Vec<String>> {
    let mut found = Vec::new();
    // The library's id of each open node, `None` below a node the import
    // would make: nothing can stand under a list that does not exist yet.
    let mut parents: Vec<Option<String>> = vec![Some(ROOT.to_owned())];
    let mut claimed: HashSet<String> = HashSet::new();
    for node in &document.nodes {
        parents.truncate(node.depth + 1);
        let existing = match parents.last() {
            Some(Some(parent)) => {
                let attribute = if node.folder { ATTRIBUTE_FOLDER } else { ATTRIBUTE_PLAYLIST };
                existing_node(library, parent, &node.name, attribute, &claimed)?
            }
            _ => None,
        };
        if let Some(id) = &existing {
            found.push(node.name.clone());
            claimed.insert(id.clone());
        }
        parents.push(existing);
    }
    Ok(found)
}

/// The cues of a document track onto a library track. `Num` -1 is a memory
/// cue; 0 and up is a hot cue by letter from A. Seconds become
/// milliseconds; a mark with an `End` after its `Start` is a loop.
fn add_cues(writer: &mut Writer, content: &str, cues: &[XmlCue]) -> Result<usize> {
    let mut added = 0;
    for cue in cues {
        let kind = if cue.num < 0 {
            0
        } else {
            // The slot as `djmdCue.Kind`: A to C are 1 to 3, kind 4 is
            // unused, so D and everything after sit one higher; past P
            // there is no slot.
            let slot = u8::try_from(cue.num).unwrap_or(u8::MAX);
            match slot {
                0..=2 => slot + 1,
                3..=15 => slot + 2,
                _ => continue,
            }
        };
        let in_ms = millis(cue.start_secs);
        match cue.end_secs.map(millis).filter(|&out| out > in_ms) {
            Some(out_ms) => {
                writer.add_loop(content, kind, in_ms, out_ms, 0)?;
            }
            None => {
                writer.add_cue(content, kind, in_ms)?;
            }
        }
        added += 1;
    }
    Ok(added)
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to u32's range first")]
fn millis(secs: f64) -> u32 {
    (secs * 1000.0).round().clamp(0.0, f64::from(u32::MAX)) as u32
}

/// A live folder or playlist under `parent` with this name and kind that this
/// run has not used yet: the first in tree order.
fn existing_node(
    library: &Library,
    parent: &str,
    name: &str,
    attribute: i64,
    claimed: &HashSet<String>,
) -> Result<Option<String>> {
    let connection = library.connection();
    let mut stmt = connection.prepare(
        "SELECT ID FROM djmdPlaylist
         WHERE ParentID = ?1 AND Name = ?2 AND Attribute = ?3 AND rb_local_deleted = 0
         ORDER BY Seq, ID",
    )?;
    let ids = stmt.query_map(params![parent, name, attribute], |r| r.get::<_, String>(0))?;
    for id in ids {
        let id = id?;
        if !claimed.contains(&id) {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::path::Path;

    const DOC: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<DJ_PLAYLISTS Version="1.0.0">
  <PRODUCT Name="rekordbox" Version="7.2.11" Company="AlphaTheta"/>
  <COLLECTION Entries="2">
    <TRACK TrackID="1" Name="All U Need" Artist="TRIODE" Rating="204" Comments="peak &amp; more"
           Location="file://localhost/Users/me/Music/All%20U%20Need.mp3">
      <TEMPO Inizio="0.025" Bpm="128.00" Metro="4/4" Battito="1"/>
      <POSITION_MARK Name="" Type="0" Start="12.5" Num="-1"/>
      <POSITION_MARK Name="" Type="0" Start="30" Num="0"/>
      <POSITION_MARK Name="" Type="4" Start="60" End="63.75" Num="1"/>
    </TRACK>
    <TRACK TrackID="2" Name="Stream" Artist="Nobody" Rating="0" Location="https://example.com/x"/>
  </COLLECTION>
  <PLAYLISTS>
    <NODE Type="0" Name="ROOT" Count="2">
      <NODE Name="Sets" Type="0" Count="1">
        <NODE Name="Warm up" Type="1" KeyType="0" Entries="2">
          <TRACK Key="1"/>
          <TRACK Key="2"/>
        </NODE>
      </NODE>
      <NODE Name="Loose" Type="1" KeyType="0" Entries="0"/>
    </NODE>
  </PLAYLISTS>
</DJ_PLAYLISTS>"#;

    #[test]
    fn a_document_parses_into_tracks_cues_and_a_tree() {
        let library = XmlLibrary::parse(DOC);
        assert_eq!(library.tracks.len(), 2);
        let first = &library.tracks[0];
        assert_eq!(first.path.as_deref(), Some(Path::new("/Users/me/Music/All U Need.mp3")));
        assert_eq!((first.rating, first.comment.as_str()), (4, "peak & more"));
        assert_eq!(first.cues.len(), 3);
        assert_eq!(first.cues[2], XmlCue { num: 1, start_secs: 60.0, end_secs: Some(63.75) });
        assert_eq!(library.tracks[1].path, None);

        let names: Vec<(&str, bool, usize)> = library.nodes.iter().map(|n| (n.name.as_str(), n.folder, n.depth)).collect();
        assert_eq!(names, vec![("Sets", true, 0), ("Warm up", false, 1), ("Loose", false, 0)]);
        assert_eq!(library.nodes[1].track_ids, vec!["1", "2"]);
        assert_eq!(XmlLibrary::parse("<html/>").tracks, [] as [XmlTrack; 0]);
    }

    #[test]
    fn subset_keeps_the_folders_above_a_playlist_and_only_its_tracks() {
        let track = |id: &str| XmlTrack {
            id: id.to_owned(),
            title: id.to_owned(),
            artist: String::new(),
            path: None,
            rating: 0,
            comment: String::new(),
            cues: Vec::new(),
        };
        let node = |name: &str, folder: bool, depth: usize, track_ids: &[&str]| XmlNode {
            name: name.to_owned(),
            folder,
            depth,
            track_ids: track_ids.iter().map(|s| (*s).to_owned()).collect(),
        };
        let library = XmlLibrary {
            tracks: vec![track("1"), track("2"), track("3")],
            // Sets/ (folder) → Warm up [1,2]; Loose [3] at the top level.
            nodes: vec![
                node("Sets", true, 0, &[]),
                node("Warm up", false, 1, &["1", "2"]),
                node("Loose", false, 0, &["3"]),
            ],
        };

        // Keeping only the nested "Warm up" keeps its "Sets" folder, drops the
        // top-level "Loose", and carries only tracks 1 and 2.
        let cut = subset(&library, &std::collections::BTreeSet::from([1]));
        let names: Vec<(&str, bool, usize)> = cut.nodes.iter().map(|n| (n.name.as_str(), n.folder, n.depth)).collect();
        assert_eq!(names, vec![("Sets", true, 0), ("Warm up", false, 1)]);
        assert_eq!(cut.tracks.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), vec!["1", "2"]);

        // Keeping the top-level "Loose" alone drops the folder and its playlist.
        let cut = subset(&library, &std::collections::BTreeSet::from([2]));
        assert_eq!(cut.nodes.iter().map(|n| n.name.as_str()).collect::<Vec<_>>(), vec!["Loose"]);
        assert_eq!(cut.tracks.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), vec!["3"]);

        // An out-of-range index is ignored rather than panicking.
        assert_eq!(subset(&library, &std::collections::BTreeSet::from([99])).nodes, [] as [XmlNode; 0]);
    }

    #[test]
    fn locations_decode_as_paths() {
        assert_eq!(file_path("file:///Music/a%20b.mp3"), Some(PathBuf::from("/Music/a b.mp3")));
        assert_eq!(file_path("file://localhost/C:/Users/me/x.mp3"), Some(PathBuf::from("C:/Users/me/x.mp3")));
        assert_eq!(file_path("file://localhost/M%C3%BCsic/%E2%99%AA.mp3"), Some(PathBuf::from("/Müsic/♪.mp3")));
        assert_eq!(file_path("http://x/y"), None);
        assert_eq!(stars("255"), 5);
        assert_eq!(stars("51"), 1);
        assert_eq!(stars(""), 0);
    }
}
