//! iTunes / Music.app's library, read into the same shape as a rekordbox XML
//! collection, so one importer serves both.
//!
//! It comes from one of two places. On macOS, Apple's iTunesLibrary
//! framework reads the Music app's own library ([`framework`]); that needs
//! nothing turned on in Music, only the Media & Apple Music permission.
//! Otherwise — elsewhere, when the permission is denied, or for a file the DJ
//! picks — it is an exported `Library.xml`: Music writes one through
//! File › Library › Export Library…, older Music and iTunes kept one up to
//! date when "Share Library XML with other applications" was on (Music on
//! recent macOS versions no longer offers that setting), and rekordbox reads the same file
//! for its iTunes section.
//!
//! Both sources are turned into a [`MusicLibrary`] — tracks, and playlists
//! with their folder, parent and items — and [`MusicLibrary::into_collection`]
//! makes the collection from that, so they cannot disagree on the tree.
//!
//! The XML is an Apple property list: one `dict` with `Tracks` (a dict of
//! track id to a dict of fields) and `Playlists` (an array of dicts). The
//! fields read here are `Name`, `Artist`, `Location` (a `file://` URL),
//! `Rating` (0 to 100, twenty a star) and `Comments` on a track; `Name`,
//! `Folder`, `Playlist Persistent ID`, `Parent Persistent ID`, `Master`,
//! `Distinguished Kind` and `Playlist Items` on a playlist. The master library
//! list and the built-in ones (Music, Downloaded, Genius…) are left out, as
//! rekordbox leaves them out of its iTunes tree.
//!
//! The plist grammar this needs is small — `dict`, `array`, `key`,
//! `string`, `integer`, `true`, `false`, and a few it skips — so it is
//! read here rather than through a crate.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rbl_core::xml::unescape;

use crate::xml::{file_path, stars_of_hundred, XmlLibrary, XmlNode, XmlTrack};

#[cfg(target_os = "macos")]
pub mod framework;

/// The files Music.app and iTunes write their library XML to, under the
/// user's music folder, the newer layout first: Music's
/// `Music/Library.xml` and iTunes's `iTunes/iTunes Music Library.xml`, where
/// "Share Library XML with other applications" kept them. Music on recent
/// macOS versions no longer offers that setting, so on a current Mac these are left from
/// before, or not there; the framework is read first ([`framework`]).
///
/// The paths are candidates, not a promise the files are there: the caller
/// reads the first one that exists and parses.
#[must_use]
pub fn candidate_library_paths(music_dir: &Path) -> Vec<PathBuf> {
    [["Music", "Library.xml"], ["iTunes", "iTunes Music Library.xml"]]
        .into_iter()
        .map(|parts| music_dir.join(parts[0]).join(parts[1]))
        .collect()
}

/// A Music library as either source gives it, before it becomes a collection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MusicLibrary {
    /// Every track, in the source's order.
    pub tracks: Vec<MusicTrack>,
    /// Every playlist and folder, in the source's order, the built-in ones
    /// included: [`Self::into_collection`] leaves those out.
    pub playlists: Vec<MusicPlaylist>,
}

/// One track of a [`MusicLibrary`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MusicTrack {
    /// The id its playlists name it by: the XML's `Track ID`, or the
    /// framework's persistent id in hex.
    pub id: String,
    pub title: String,
    pub artist: String,
    /// The file, `None` for a stream or a track that is only in the cloud.
    pub location: Option<PathBuf>,
    /// 0 to 100, twenty a star.
    pub rating: u32,
    pub comments: String,
}

/// One playlist or folder of a [`MusicLibrary`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MusicPlaylist {
    /// Its persistent id; empty when the source has none.
    pub id: String,
    /// The folder's persistent id it sits in; empty at the top.
    pub parent_id: String,
    pub name: String,
    pub folder: bool,
    /// The whole-library list (`Master` in the XML, the primary playlist in
    /// the framework).
    pub master: bool,
    /// One of Music's own lists (Music, Downloaded, Genius…): a `Distinguished
    /// Kind` in the XML, a distinguished kind other than none in the framework.
    pub distinguished: bool,
    /// Its tracks' [`MusicTrack::id`]s in its order; empty for a folder.
    pub track_ids: Vec<String>,
}

impl MusicLibrary {
    /// The collection the importer takes: every track, and the DJ's own
    /// folders and playlists — not the master list or Music's built-in ones —
    /// as a tree by persistent id, flattened depth first in the source's
    /// order with the top level at depth 0, the same shape and base
    /// [`crate::xml::import`] takes from a rekordbox document.
    #[must_use]
    pub fn into_collection(self) -> XmlLibrary {
        let tracks = self
            .tracks
            .into_iter()
            .map(|track| XmlTrack {
                id: track.id,
                title: track.title,
                artist: track.artist,
                path: track.location,
                rating: stars_of_hundred(track.rating),
                comment: track.comments,
                cues: Vec::new(),
            })
            .collect();

        let mut library = XmlLibrary { tracks, nodes: Vec::new() };
        let lists: Vec<(String, String, XmlNode)> = self
            .playlists
            .into_iter()
            .filter(|playlist| !playlist.master && !playlist.distinguished && !playlist.name.is_empty())
            .map(|playlist| {
                let track_ids = if playlist.folder { Vec::new() } else { playlist.track_ids };
                (
                    playlist.id,
                    playlist.parent_id,
                    XmlNode { name: playlist.name, folder: playlist.folder, depth: 0, track_ids },
                )
            })
            .collect();
        let known: HashMap<&str, usize> = lists
            .iter()
            .enumerate()
            .filter(|(_, (id, _, _))| !id.is_empty())
            .map(|(i, (id, _, _))| (id.as_str(), i))
            .collect();
        let mut children: Vec<Vec<usize>> = vec![Vec::new(); lists.len()];
        let mut roots: Vec<usize> = Vec::new();
        for (i, (_, parent, _)) in lists.iter().enumerate() {
            match known.get(parent.as_str()) {
                Some(&at) if at != i && lists[at].2.folder => children[at].push(i),
                _ => roots.push(i),
            }
        }
        let mut stack: Vec<(usize, usize)> = roots.iter().rev().map(|&i| (i, 0)).collect();
        let mut placed = vec![false; lists.len()];
        while let Some((at, depth)) = stack.pop() {
            if placed[at] {
                continue;
            }
            placed[at] = true;
            let mut node = lists[at].2.clone();
            node.depth = depth;
            library.nodes.push(node);
            for &child in children[at].iter().rev() {
                stack.push((child, depth + 1));
            }
        }
        library
    }
}

/// A property list value, as much of it as the library needs.
#[derive(Debug, Clone, PartialEq)]
enum Value {
    Dict(Vec<(String, Value)>),
    Array(Vec<Value>),
    Text(String),
    Bool(bool),
    Other,
}

impl Value {
    fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Self::Dict(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn text(&self, key: &str) -> String {
        match self.get(key) {
            Some(Self::Text(text)) => text.clone(),
            _ => String::new(),
        }
    }

    fn flag(&self, key: &str) -> bool {
        matches!(self.get(key), Some(Self::Bool(true)))
    }
}

/// Reads the document. `None` when it is not a property list holding a
/// `Tracks` dictionary.
#[must_use]
pub fn parse(text: &str) -> Option<XmlLibrary> {
    parse_library(text).map(MusicLibrary::into_collection)
}

/// Reads the document into a [`MusicLibrary`], everything in it kept.
fn parse_library(text: &str) -> Option<MusicLibrary> {
    let mut scanner = Scanner { rest: text };
    // Past the declaration, the doctype and `<plist>`, to the root dict.
    let root = loop {
        match scanner.next_token()? {
            Token::Open(name) if name == "dict" => break scanner.dict()?,
            Token::Open(name) if name == "plist" => {}
            Token::Open(_) | Token::Close(_) | Token::Empty(_) | Token::Text(_) => {}
        }
    };
    let tracks = root.get("Tracks")?;
    let Value::Dict(track_entries) = tracks else { return None };

    let mut library = MusicLibrary::default();
    for (id, track) in track_entries {
        let location = track.text("Location");
        library.tracks.push(MusicTrack {
            id: id.clone(),
            title: track.text("Name"),
            artist: track.text("Artist"),
            location: if location.is_empty() { None } else { file_path(&location) },
            rating: track.text("Rating").parse::<u32>().unwrap_or(0),
            comments: track.text("Comments"),
        });
    }
    if let Some(Value::Array(playlists)) = root.get("Playlists") {
        for playlist in playlists {
            let track_ids: Vec<String> = match playlist.get("Playlist Items") {
                Some(Value::Array(items)) => {
                    items.iter().map(|item| item.text("Track ID")).filter(|id| !id.is_empty()).collect()
                }
                _ => Vec::new(),
            };
            library.playlists.push(MusicPlaylist {
                id: playlist.text("Playlist Persistent ID"),
                parent_id: playlist.text("Parent Persistent ID"),
                name: playlist.text("Name"),
                folder: playlist.flag("Folder"),
                master: playlist.flag("Master"),
                distinguished: playlist.get("Distinguished Kind").is_some(),
                track_ids,
            });
        }
    }
    Some(library)
}

enum Token {
    Open(String),
    Close(String),
    /// `<true/>`, `<false/>`, `<dict/>`, `<array/>`.
    Empty(String),
    Text(String),
}

struct Scanner<'a> {
    rest: &'a str,
}

impl Scanner<'_> {
    fn next_token(&mut self) -> Option<Token> {
        loop {
            let rest = self.rest;
            if rest.is_empty() {
                return None;
            }
            if let Some(after) = rest.strip_prefix('<') {
                if after.starts_with('?') || after.starts_with('!') {
                    let end = after.find('>')?;
                    self.rest = after.get(end + 1..)?;
                    continue;
                }
                let end = after.find('>')?;
                let inside = after.get(..end)?.trim();
                self.rest = after.get(end + 1..)?;
                if let Some(name) = inside.strip_prefix('/') {
                    return Some(Token::Close(name.trim().to_owned()));
                }
                if let Some(name) = inside.strip_suffix('/') {
                    return Some(Token::Empty(name.split_whitespace().next().unwrap_or("").to_owned()));
                }
                return Some(Token::Open(inside.split_whitespace().next().unwrap_or("").to_owned()));
            }
            let end = rest.find('<').unwrap_or(rest.len());
            let text = rest.get(..end)?;
            self.rest = rest.get(end..)?;
            if !text.trim().is_empty() {
                return Some(Token::Text(unescape(text)));
            }
        }
    }

    /// The value an opening tag introduces, consumed up to its close.
    fn value(&mut self, open: &str) -> Option<Value> {
        match open {
            "dict" => self.dict(),
            "array" => self.array(),
            "string" | "integer" | "real" | "date" | "data" => {
                let mut text = String::new();
                loop {
                    match self.next_token()? {
                        Token::Text(t) => text.push_str(&t),
                        Token::Close(_) => break,
                        Token::Open(_) | Token::Empty(_) => {}
                    }
                }
                Some(if open == "string" || open == "integer" { Value::Text(text.trim().to_owned()) } else { Value::Other })
            }
            _ => {
                self.skip_to_close(open)?;
                Some(Value::Other)
            }
        }
    }

    fn empty_value(name: &str) -> Value {
        match name {
            "true" => Value::Bool(true),
            "false" => Value::Bool(false),
            "dict" => Value::Dict(Vec::new()),
            "array" => Value::Array(Vec::new()),
            _ => Value::Other,
        }
    }

    /// After `<dict>`: pairs of `<key>` and a value, to `</dict>`.
    fn dict(&mut self) -> Option<Value> {
        let mut entries = Vec::new();
        let mut key: Option<String> = None;
        loop {
            match self.next_token()? {
                Token::Close(name) if name == "dict" => return Some(Value::Dict(entries)),
                Token::Open(name) if name == "key" => {
                    let mut text = String::new();
                    loop {
                        match self.next_token()? {
                            Token::Text(t) => text.push_str(&t),
                            Token::Close(_) => break,
                            Token::Open(_) | Token::Empty(_) => {}
                        }
                    }
                    key = Some(text);
                }
                Token::Open(name) => {
                    let value = self.value(&name)?;
                    if let Some(key) = key.take() {
                        entries.push((key, value));
                    }
                }
                Token::Empty(name) => {
                    if let Some(key) = key.take() {
                        entries.push((key, Self::empty_value(&name)));
                    }
                }
                Token::Close(_) | Token::Text(_) => {}
            }
        }
    }

    fn array(&mut self) -> Option<Value> {
        let mut items = Vec::new();
        loop {
            match self.next_token()? {
                Token::Close(name) if name == "array" => return Some(Value::Array(items)),
                Token::Open(name) => items.push(self.value(&name)?),
                Token::Empty(name) => items.push(Self::empty_value(&name)),
                Token::Close(_) | Token::Text(_) => {}
            }
        }
    }

    fn skip_to_close(&mut self, name: &str) -> Option<()> {
        let mut depth = 1;
        loop {
            match self.next_token()? {
                Token::Open(n) if n == name => depth += 1,
                Token::Close(n) if n == name => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(());
                    }
                }
                Token::Open(_) | Token::Close(_) | Token::Empty(_) | Token::Text(_) => {}
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Major Version</key><integer>1</integer>
	<key>Application Version</key><string>1.4.3</string>
	<key>Tracks</key>
	<dict>
		<key>101</key>
		<dict>
			<key>Track ID</key><integer>101</integer>
			<key>Name</key><string>Tech &amp; House</string>
			<key>Artist</key><string>Someone</string>
			<key>Rating</key><integer>80</integer>
			<key>Comments</key><string>a note</string>
			<key>Location</key><string>file:///Users/me/Music/Tech%20%26%20House.mp3</string>
		</dict>
		<key>102</key>
		<dict>
			<key>Track ID</key><integer>102</integer>
			<key>Name</key><string>Stream</string>
			<key>Track Type</key><string>Remote</string>
		</dict>
	</dict>
	<key>Playlists</key>
	<array>
		<dict>
			<key>Name</key><string>Library</string>
			<key>Master</key><true/>
			<key>Playlist Items</key><array><dict><key>Track ID</key><integer>101</integer></dict></array>
		</dict>
		<dict>
			<key>Name</key><string>Music</string>
			<key>Distinguished Kind</key><integer>4</integer>
		</dict>
		<dict>
			<key>Name</key><string>Sets</string>
			<key>Playlist Persistent ID</key><string>F1</string>
			<key>Folder</key><true/>
		</dict>
		<dict>
			<key>Name</key><string>Warm Up</string>
			<key>Playlist Persistent ID</key><string>P1</string>
			<key>Parent Persistent ID</key><string>F1</string>
			<key>Playlist Items</key>
			<array>
				<dict><key>Track ID</key><integer>101</integer></dict>
				<dict><key>Track ID</key><integer>102</integer></dict>
			</array>
		</dict>
		<dict>
			<key>Name</key><string>Loose</string>
			<key>Playlist Persistent ID</key><string>P2</string>
			<key>Playlist Items</key><array/>
		</dict>
	</array>
</dict>
</plist>
"#;

    #[test]
    fn tracks_and_the_playlist_tree_read_into_the_collection_shape() {
        let library = parse(SAMPLE).expect("a library");
        assert_eq!(library.tracks.len(), 2);
        let first = &library.tracks[0];
        assert_eq!((first.id.as_str(), first.title.as_str(), first.artist.as_str()), ("101", "Tech & House", "Someone"));
        assert_eq!(first.path.as_deref().map(|p| p.display().to_string()), Some("/Users/me/Music/Tech & House.mp3".to_owned()));
        assert_eq!((first.rating, first.comment.as_str()), (4, "a note"));
        assert_eq!(library.tracks[1].path, None, "a stream has no file");

        // Top-level at depth 0, as a rekordbox document flattens — so the
        // sibling `Loose` lands beside `Sets`, not inside it, when imported.
        let names: Vec<(&str, bool, usize)> = library.nodes.iter().map(|n| (n.name.as_str(), n.folder, n.depth)).collect();
        assert_eq!(names, vec![("Sets", true, 0), ("Warm Up", false, 1), ("Loose", false, 0)]);
        assert_eq!(library.nodes[1].track_ids, vec!["101", "102"]);
        assert!(parse("<html/>").is_none());
    }

    /// What the framework hands over for a library like [`SAMPLE`]: hex
    /// persistent ids, a primary list, a built-in one, a folder whose items
    /// are every track below it, a list nested in it, a list whose parent is
    /// not a folder, and a stream without a file.
    #[test]
    fn a_framework_library_maps_to_the_same_collection_shape() {
        let track = |id: &str, title: &str, location: Option<&str>, rating: u32| MusicTrack {
            id: id.to_owned(),
            title: title.to_owned(),
            artist: "Someone".to_owned(),
            location: location.map(PathBuf::from),
            rating,
            comments: String::new(),
        };
        let list = |id: &str, parent: &str, name: &str, folder: bool, tracks: &[&str]| MusicPlaylist {
            id: id.to_owned(),
            parent_id: parent.to_owned(),
            name: name.to_owned(),
            folder,
            track_ids: tracks.iter().map(|&t| t.to_owned()).collect(),
            ..MusicPlaylist::default()
        };
        let music = MusicLibrary {
            tracks: vec![
                track("00000000000000A1", "Tech & House", Some("/Users/me/Music/Tech & House.mp3"), 80),
                track("00000000000000A2", "Stream", None, 0),
            ],
            playlists: vec![
                MusicPlaylist { master: true, ..list("0000000000000001", "", "Library", false, &["00000000000000A1"]) },
                MusicPlaylist { distinguished: true, ..list("0000000000000002", "", "Music", false, &["00000000000000A1"]) },
                list("00000000000000F1", "", "Sets", true, &["00000000000000A1", "00000000000000A2"]),
                list("00000000000000B1", "00000000000000F1", "Warm Up", false, &["00000000000000A2", "00000000000000A1"]),
                list("00000000000000B2", "00000000000000B1", "Odd Parent", false, &[]),
                list("00000000000000B3", "", "", false, &["00000000000000A1"]),
                list("00000000000000B4", "", "Loose", false, &[]),
            ],
        };
        let library = music.into_collection();

        assert_eq!(library.tracks.len(), 2);
        let first = &library.tracks[0];
        assert_eq!((first.id.as_str(), first.title.as_str(), first.artist.as_str()), ("00000000000000A1", "Tech & House", "Someone"));
        assert_eq!(first.path.as_deref(), Some(Path::new("/Users/me/Music/Tech & House.mp3")));
        assert_eq!(first.rating, 4, "80 of 100 is four stars");
        assert_eq!(library.tracks[1].path, None, "a stream has no file");

        let names: Vec<(&str, bool, usize)> = library.nodes.iter().map(|n| (n.name.as_str(), n.folder, n.depth)).collect();
        assert_eq!(
            names,
            vec![("Sets", true, 0), ("Warm Up", false, 1), ("Odd Parent", false, 0), ("Loose", false, 0)],
            "master, built-in and unnamed lists left out; only a folder takes children"
        );
        assert!(library.nodes[0].track_ids.is_empty(), "a folder's items are not its own");
        assert_eq!(library.nodes[1].track_ids, vec!["00000000000000A2", "00000000000000A1"], "the list's own order");
    }

    #[test]
    fn the_xml_reads_through_the_same_mapping() {
        let music = parse_library(SAMPLE).expect("a library");
        assert_eq!(music.playlists.len(), 5, "everything kept before the mapping");
        assert!(music.playlists[0].master && music.playlists[1].distinguished);
        assert_eq!(music.clone().into_collection(), parse(SAMPLE).expect("a library"));
    }

    #[test]
    fn candidate_paths_cover_music_app_and_itunes() {
        let paths = candidate_library_paths(Path::new("/Users/me/Music"));
        assert_eq!(
            paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
            vec![
                "/Users/me/Music/Music/Library.xml".to_owned(),
                "/Users/me/Music/iTunes/iTunes Music Library.xml".to_owned(),
            ]
        );
    }
}
