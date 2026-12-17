//! `PIONEER/rekordbox/playlists3.sync` and `playlists3Plus.sync`: the record
//! rekordbox leaves on a stick of which library it was synced from and which
//! playlists were ticked, so its Sync Manager can open on the same
//! selection and its automatic sync knows what to refresh.
//!
//! Both files are the same bytes [OBS, 2026-09-17 parity test]. The shape,
//! from a one-playlist export:
//!
//! ```text
//! <?xml version="1.0" encoding="UTF-8"?>
//!
//! <Sync DBID="1912725212" AutomaticSync="1" AllPlaylists="0" IncludeCue="1" ForcedSync="0" Timestamp="0">
//!   <Playlists>
//!     <NODE Id="0" ParentId="0" Attribute="1" Lib_Type="0" Dev_ID="0" Timestamp="0" CheckType="2"/>
//!     <NODE Id="FFB7D23B" ParentId="0" Attribute="0" Lib_Type="0" Dev_ID="1" Timestamp="1789685972345" CheckType="1"/>
//!   </Playlists>
//! </Sync>
//! ```
//!
//! CRLF line endings, a blank line after the declaration. `DBID` is the
//! library's `djmdProperty.DBID`; a node's `Id` is `djmdPlaylist.ID` in
//! upper-case hex, `Attribute` its `djmdPlaylist.Attribute` (1 a folder),
//! `Timestamp` milliseconds since the epoch when the playlist was first
//! ticked for this device — rekordbox wrote the same value on 2026-09-17
//! and again on 2026-09-18 after the stick had been erased, so it keeps
//! it in its own library, not on the stick — and `CheckType` 1 for a
//! ticked playlist, 2 for a folder with something ticked under it. The root is a folder with id 0. What a folder with
//! every child ticked gets, and what `Dev_ID`, `Lib_Type` and the
//! `AllPlaylists`/`IncludeCue`/`ForcedSync` attributes mean, is
//! [UNKNOWN]: only the one-playlist record has been captured, so the folder
//! rows here take the root's values.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

/// What the record is written from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncSource {
    /// `djmdProperty.DBID` of the library the tracks came from.
    pub db_id: u64,
    /// The library's playlist tree, or as much of it as holds the exported
    /// playlists and their ancestors. Anything else is left out of the
    /// record.
    pub tree: Vec<SyncNode>,
    /// Whether the stick is to be synced again on its own when it is
    /// plugged in: `AutomaticSync`.
    pub automatic: bool,
    /// The library's Cloud Library Sync id (`rbl_db::export_info::cloud_db_id`),
    /// 0 when it has none: the stick's My Tag master id when set.
    pub cloud_db_id: u32,
}

/// One playlist or folder of the library's tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncNode {
    /// `djmdPlaylist.ID`.
    pub id: u64,
    /// `djmdPlaylist.ParentID`, 0 at the root.
    pub parent: u64,
    /// `djmdPlaylist.Attribute`: 0 a playlist, 1 a folder, 4 an intelligent
    /// playlist.
    pub attribute: u8,
}

/// The files the record is written under, relative to the stick's root.
pub const FILES: [&str; 2] = ["PIONEER/rekordbox/playlists3.sync", "PIONEER/rekordbox/playlists3Plus.sync"];

/// The record for `ticked`, the ids of the playlists on the stick, as the
/// bytes of either file. `synced_at_ms` is written on every ticked
/// playlist that `kept` (a playlist id → timestamp read from the stick's
/// previous record) does not already have a time for, so a playlist keeps
/// its first-ticked time across syncs, as rekordbox's does.
#[must_use]
pub fn render(source: &SyncSource, ticked: &[u64], synced_at_ms: u64, kept: &BTreeMap<u64, u64>) -> Vec<u8> {
    let device_ids = ticked.iter().enumerate().map(|(i,id)| (*id, u32::try_from(i+1).unwrap_or(0))).collect();
    render_with_ids(source, ticked, synced_at_ms, kept, &device_ids)
}

pub fn render_with_ids(source: &SyncSource, ticked: &[u64], synced_at_ms: u64, kept: &BTreeMap<u64,u64>, device_ids: &BTreeMap<u64,u32>) -> Vec<u8> {
    let by_id: BTreeMap<u64, &SyncNode> = source.tree.iter().map(|node| (node.id, node)).collect();
    // The ticked playlists that the tree knows, and every folder above them.
    let mut folders: BTreeSet<u64> = BTreeSet::new();
    let mut playlists: Vec<&SyncNode> = Vec::new();
    for id in ticked {
        let Some(node) = by_id.get(id) else { continue };
        playlists.push(node);
        let mut parent = node.parent;
        // Bounded by the tree's size: a cycle in `ParentID` stops at a
        // folder already seen.
        while parent != 0 && folders.insert(parent) {
            parent = by_id.get(&parent).map_or(0, |folder| folder.parent);
        }
    }
    // Folders before the playlists under them, each parent before its
    // children, as rekordbox lists the root first.
    let mut ordered: Vec<&SyncNode> = Vec::with_capacity(folders.len() + playlists.len());
    let mut placed: BTreeSet<u64> = BTreeSet::new();
    let mut pending: Vec<&SyncNode> = folders.iter().filter_map(|id| by_id.get(id).copied()).collect();
    while !pending.is_empty() {
        let before = pending.len();
        pending.retain(|folder| {
            if folder.parent == 0 || placed.contains(&folder.parent) {
                placed.insert(folder.id);
                ordered.push(folder);
                false
            } else {
                true
            }
        });
        if pending.len() == before {
            // A folder whose parent is not in the tree: list it at the root
            // rather than never.
            ordered.append(&mut pending);
        }
    }
    ordered.extend(playlists);

    let mut out = String::with_capacity(256 + ordered.len() * 120);
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n\r\n");
    let _ = write!(
        out,
        "<Sync DBID=\"{}\" AutomaticSync=\"{}\" AllPlaylists=\"0\" IncludeCue=\"1\" ForcedSync=\"0\" Timestamp=\"0\">\r\n",
        source.db_id,
        u8::from(source.automatic)
    );
    out.push_str("  <Playlists>\r\n");
    out.push_str("    <NODE Id=\"0\" ParentId=\"0\" Attribute=\"1\" Lib_Type=\"0\" Dev_ID=\"0\" Timestamp=\"0\" CheckType=\"2\"/>\r\n");
    for node in ordered {
        let folder = node.attribute == 1;
        let _ = write!(
            out,
            "    <NODE Id=\"{:X}\" ParentId=\"{:X}\" Attribute=\"{}\" Lib_Type=\"0\" Dev_ID=\"{}\" Timestamp=\"{}\" CheckType=\"{}\"/>\r\n",
            node.id,
            node.parent,
            node.attribute,
            device_ids.get(&node.id).copied().unwrap_or(0),
            if folder { 0 } else { kept.get(&node.id).copied().unwrap_or(synced_at_ms) },
            if folder { 2 } else { 1 },
        );
    }
    out.push_str("  </Playlists>\r\n</Sync>\r\n");
    out.into_bytes()
}

/// What a record on a stick says, read back.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncRecord {
    /// Master IDs explicitly marked as folders in this record.
    pub folders: BTreeSet<u64>,
    pub device_ids: BTreeMap<u64, u32>,
    /// `DBID` of the library that synced the stick.
    pub db_id: u64,
    /// `AutomaticSync`.
    pub automatic: bool,
    /// The ticked playlists' `djmdPlaylist.ID`s, in the file's order;
    /// folders left out.
    pub ticked: Vec<u64>,
    /// Each ticked playlist's `Timestamp`.
    pub timestamps: BTreeMap<u64, u64>,
}

/// Reads the record from `playlists3.sync` on a stick, ours or
/// rekordbox's. `None` when there is none or it is not one.
#[must_use]
pub fn read(mount: &Path) -> Option<SyncRecord> {
    records(mount).next()
}

/// Uses the selected master only when at least one readable sync receipt
/// identifies it and no other readable receipt names a different owner.
/// Older devices may have only one receipt.
#[must_use]
pub fn read_for_owner(mount: &Path, db_id: u64) -> Option<SyncRecord> {
    if db_id == 0 {
        return None;
    }
    let mut records = records(mount);
    let first = records.next()?;
    (first.db_id == db_id && records.all(|record| record.db_id == db_id)).then_some(first)
}

/// Whether rekordbox, working from `selected`, wrote into a stick that an
/// RBXport export from `previous` had left (#842).
///
/// Every readable receipt must name `selected` or `previous`, and at least one
/// must name `selected`. A receipt naming `previous` is what RBXport's own
/// export wrote, and RBXport always writes both files together; a receipt
/// naming `selected` can only have come from a later sync of `selected`. So a
/// stick where rekordbox replaced one receipt and left the other still proves
/// who synced it last. A receipt naming any third library, or none naming
/// `selected`, proves nothing.
#[must_use]
pub fn resynced_from(mount: &Path, selected: u64, previous: u64) -> bool {
    read_after_resync(mount, selected, previous).is_some()
}

/// Return the receipt that proves a later sync from the selected library.
#[must_use]
pub fn read_after_resync(mount: &Path, selected: u64, previous: u64) -> Option<SyncRecord> {
    if selected == 0 || previous == 0 || selected == previous {
        return None;
    }
    let mut selected_record = None;
    for record in records(mount) {
        if record.db_id == selected {
            selected_record.get_or_insert(record);
        } else if record.db_id != previous {
            return None;
        }
    }
    selected_record
}

fn records(mount: &Path) -> impl Iterator<Item = SyncRecord> {
    let root = crate::export_root(mount).join("rekordbox");
    ["playlists3.sync", "playlists3Plus.sync"].into_iter().filter_map(move |name| read_bounded(&root.join(name)).and_then(|b| parse(&b)))
}

/// Largest receipt read, in bytes. A receipt line is about 165 bytes
/// (`NODE` with seven attributes, CRLF), so 16 MiB holds roughly 100,000
/// playlists and folders, far past a real library; a larger file is not
/// read at all, so it is no receipt, as any unreadable receipt is. At most
/// one byte past the cap is read to tell.
const MAX_RECEIPT_BYTES: u64 = 16 * 1024 * 1024;

/// Most attributes one tag may carry. The reference tags carry six and
/// seven; a tag with more is not a receipt. This stops a single huge tag
/// early, besides the duplicate check being O(n log n).
const MAX_ATTRIBUTES: usize = 64;

fn read_bounded(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path).ok()?.take(MAX_RECEIPT_BYTES + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= MAX_RECEIPT_BYTES).then_some(bytes)
}

/// Parses a record's bytes with [`scan`], a small well-formedness-checking XML
/// reader: the file is one tag with a list of tags, which does not justify a
/// dependency, but it does need reading as XML and not as text. A receipt that
/// is not well-formed, or is ambiguous, is no receipt (`None`).
#[must_use]
pub fn parse(bytes: &[u8]) -> Option<SyncRecord> {
    parse_with_master_id_check(bytes, false).map(|(record, _)| record)
}

// The first-sync namespace inference needs to know about duplicate raw NODEs
// before the parsed map overwrites one. Ordinary readers keep the same record.
pub(crate) fn parse_with_master_id_check(bytes: &[u8], check_master_ids: bool) -> Option<(SyncRecord, bool)> {
    // UTF-16 and any other non-UTF-8 encoding fail here or in `scan`.
    let text = std::str::from_utf8(bytes).ok()?;
    let doc = scan(text)?;
    let db_id = attribute(&doc.sync, "DBID")?.parse().ok()?;
    let automatic = attribute(&doc.sync, "AutomaticSync") == Some("1");
    let mut ticked = Vec::new();
    let mut device_ids = BTreeMap::new();
    let mut folders = BTreeSet::new();
    let mut timestamps = BTreeMap::new();
    let mut seen_master_ids = check_master_ids.then(BTreeSet::new);
    let mut unique_master_ids = true;
    for node in &doc.nodes {
        let master_id = attribute(node, "Id").and_then(|s| u64::from_str_radix(s, 16).ok());
        if let (Some(ids), Some(id)) = (seen_master_ids.as_mut(), master_id) {
            unique_master_ids &= ids.insert(id);
        }
        if let (Some(id), Some(device)) = (master_id, attribute(node, "Dev_ID").and_then(|s| s.parse::<u32>().ok())) {
            if id != 0 && device != 0 {
                device_ids.insert(id, device);
                if attribute(node, "Attribute") == Some("1") { folders.insert(id); }
            }
        }
        if attribute(node, "Attribute") == Some("1") || attribute(node, "CheckType") != Some("1") {
            continue;
        }
        if let Some(id) = master_id {
            ticked.push(id);
            if let Some(stamp) = attribute(node, "Timestamp").and_then(|t| t.parse::<u64>().ok()) {
                timestamps.insert(id, stamp);
            }
        }
    }
    Some((SyncRecord { folders, device_ids, db_id, automatic, ticked, timestamps }, unique_master_ids))
}

/// One element's attributes, in document order, names unique.
type Attributes<'a> = Vec<(&'a str, &'a str)>;

/// The `<Sync>` element and the `<NODE>` elements inside it.
struct Document<'a> {
    sync: Attributes<'a>,
    nodes: Vec<Attributes<'a>>,
}

fn attribute<'a>(attributes: &[(&str, &'a str)], name: &str) -> Option<&'a str> {
    attributes.iter().find(|(n, _)| *n == name).map(|(_, v)| *v)
}

/// Deepest element nesting read; a receipt is three deep.
const MAX_DEPTH: usize = 32;

/// XML whitespace: space, tab, CR, LF (and nothing else, unlike `char`'s).
const fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n')
}

fn is_name_start(c: char) -> bool {
    c.is_ascii_alphabetic() || matches!(c, '_' | ':') || !c.is_ascii()
}

fn is_name_char(c: char) -> bool {
    is_name_start(c) || c.is_ascii_digit() || matches!(c, '-' | '.')
}

/// Reads `text` as one well-formed XML document whose root element is `Sync`.
/// `None` for anything else, so that a doubtful receipt never names an owner:
///
/// - comments, CDATA sections, processing instructions and the XML
///   declaration are skipped as units, so a tag spelled inside one is not a
///   tag; a DOCTYPE (entities, external subsets) is refused;
/// - an element is a `<` followed by a name, then attributes each preceded by
///   whitespace, `name`, optional whitespace, `=`, optional whitespace and a
///   quoted value; a `>` inside a value is value text; the tag must be
///   closed by `>` or `/>`, a duplicate attribute name is an error, and so
///   is a tag with more than [`MAX_ATTRIBUTES`] attributes;
/// - end tags must match, and the document must end with its root closed;
/// - the only elements read are the root `Sync`, which must be the sole `Sync`
///   element, and `NODE` elements under it, by exact name (`ns:Sync`,
///   `Syncs` are other elements); any namespace declaration is refused, as it
///   could make the names mean something else;
/// - control characters other than tab, CR and LF (a NUL, say, from UTF-16
///   read as bytes) are not XML, and a declared encoding other than UTF-8 is
///   refused.
fn scan(text: &str) -> Option<Document<'_>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if text.chars().any(|c| c.is_control() && !matches!(c, '\t' | '\r' | '\n') && !('\u{80}'..='\u{9f}').contains(&c)) {
        return None;
    }
    let mut at = 0;
    let mut stack: Vec<&str> = Vec::new();
    let mut doc = Document { sync: Vec::new(), nodes: Vec::new() };
    let (mut roots, mut syncs) = (0, 0);
    while at < text.len() {
        let rest = &text[at..];
        let Some(lt) = rest.find('<') else {
            // Trailing text: only whitespace may stand outside the root.
            return (stack.is_empty() && roots == 1 && rest.bytes().all(is_space) && syncs == 1).then_some(doc);
        };
        let chars = &rest[..lt];
        if chars.contains("]]>") || (stack.is_empty() && !chars.bytes().all(is_space)) {
            return None;
        }
        at += lt;
        let rest = &text[at..];
        if let Some(body) = rest.strip_prefix("<!--") {
            let end = body.find("--")?;
            if !body[end..].starts_with("-->") {
                return None; // `--` inside a comment is not XML
            }
            at += 4 + end + 3;
        } else if let Some(body) = rest.strip_prefix("<![CDATA[") {
            if stack.is_empty() {
                return None;
            }
            at += 9 + body.find("]]>")? + 3;
        } else if let Some(body) = rest.strip_prefix("<?") {
            let end = body.find("?>")?;
            let (target, data) = split_name(&body[..end])?;
            if target.eq_ignore_ascii_case("xml") {
                if at != 0 && !(at == '\u{feff}'.len_utf8() && text.starts_with('\u{feff}')) || !declaration_ok(data) {
                    return None;
                }
            } else if !data.is_empty() && !data.as_bytes().first().is_some_and(|b| is_space(*b)) {
                return None;
            }
            at += 2 + end + 2;
        } else if rest.starts_with("<!") {
            return None; // DOCTYPE and other declarations
        } else if let Some(body) = rest.strip_prefix("</") {
            let end = body.find('>')?;
            let name = body[..end].trim_end_matches(|c: char| c.is_ascii() && is_space(c as u8));
            if stack.pop() != Some(name) {
                return None;
            }
            at += 2 + end + 1;
        } else {
            let (name, attributes, used, empty) = start_tag(&rest[1..])?;
            at += 1 + used;
            if stack.is_empty() {
                roots += 1;
                if roots > 1 || name != "Sync" {
                    return None;
                }
            }
            if attributes.iter().any(|(n, _)| *n == "xmlns" || n.starts_with("xmlns:")) {
                return None;
            }
            if name == "Sync" {
                syncs += 1;
                if syncs > 1 {
                    return None;
                }
                doc.sync = attributes;
            } else if name == "NODE" && !stack.is_empty() {
                doc.nodes.push(attributes);
            }
            if !empty {
                if stack.len() >= MAX_DEPTH {
                    return None;
                }
                stack.push(name);
            }
        }
    }
    (stack.is_empty() && roots == 1 && syncs == 1).then_some(doc)
}

/// A name at the start of `s` and what follows it.
fn split_name(s: &str) -> Option<(&str, &str)> {
    let mut chars = s.char_indices();
    if !chars.next().is_some_and(|(_, c)| is_name_start(c)) {
        return None;
    }
    let end = chars.find(|(_, c)| !is_name_char(*c)).map_or(s.len(), |(i, _)| i);
    Some(s.split_at(end))
}

/// Reads one start tag from just after its `<`: the name, the attributes, the
/// bytes used including the closing `>` and whether it was `/>`.
fn start_tag(s: &str) -> Option<(&str, Attributes<'_>, usize, bool)> {
    let (name, _) = split_name(s)?;
    let bytes = s.as_bytes();
    let mut at = name.len();
    let mut attributes: Attributes = Vec::new();
    // Names seen, for the duplicate check: O(log n) per attribute, so a tag
    // costs O(n log n) however it is spelled, and `MAX_ATTRIBUTES` stops it
    // early besides.
    let mut names: BTreeSet<&str> = BTreeSet::new();
    loop {
        let spaced = bytes.get(at).is_some_and(|b| is_space(*b));
        while bytes.get(at).is_some_and(|b| is_space(*b)) {
            at += 1;
        }
        match bytes.get(at)? {
            b'>' => return Some((name, attributes, at + 1, false)),
            b'/' if bytes.get(at + 1) == Some(&b'>') => return Some((name, attributes, at + 2, true)),
            _ if !spaced => return None, // attributes are separated by whitespace
            _ => {}
        }
        let (key, _) = split_name(&s[at..])?;
        at += key.len();
        while bytes.get(at).is_some_and(|b| is_space(*b)) {
            at += 1;
        }
        if bytes.get(at) != Some(&b'=') {
            return None;
        }
        at += 1;
        while bytes.get(at).is_some_and(|b| is_space(*b)) {
            at += 1;
        }
        let quote = *bytes.get(at).filter(|b| matches!(**b, b'"' | b'\''))?;
        let len = bytes[at + 1..].iter().position(|b| *b == quote)?;
        let value = &s[at + 1..at + 1 + len];
        if value.contains('<') || attributes.len() >= MAX_ATTRIBUTES || !names.insert(key) {
            return None;
        }
        attributes.push((key, value));
        at += len + 2;
    }
}

/// Whether the pseudo-attributes of an XML declaration are well-formed and
/// say UTF-8 (the only encoding this reads).
fn declaration_ok(data: &str) -> bool {
    // Borrow `start_tag`'s attribute grammar by closing a synthetic tag.
    let synthetic = format!("x{data}>");
    let Some(("x", attributes, used, false)) = start_tag(&synthetic) else { return false };
    used == synthetic.len()
        && attribute(&attributes, "version").is_some_and(|v| v.starts_with("1."))
        && attribute(&attributes, "encoding").is_none_or(|e| e.eq_ignore_ascii_case("utf-8"))
}

/// Writes both files under `destination`, keeping the times the previous
/// record there gave the playlists that are still ticked.
pub fn write(destination: &Path, source: &SyncSource, ticked: &[u64], synced_at_ms: u64) -> std::io::Result<()> {
    crate::recover(destination)?;
    let publication = rbl_core::durable::Publication::new(destination, ".rbxport-publication")?;
    let kept = read(destination).map(|r| r.timestamps).unwrap_or_default();
    let bytes = render(source, ticked, synced_at_ms, &kept);
    for file in FILES {
        let path = publication.stage().join(file);
        if let Some(parent) = path.parent() { rbl_core::durable::create_dir_all(parent)?; }
        rbl_core::durable::write(&path, &bytes)?;
    }
    publication.commit(&FILES.map(std::path::PathBuf::from))?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    const REFERENCE: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n\r\n<Sync DBID=\"1912725212\" AutomaticSync=\"1\" AllPlaylists=\"0\" IncludeCue=\"1\" ForcedSync=\"0\" Timestamp=\"0\">\r\n  <Playlists>\r\n    <NODE Id=\"0\" ParentId=\"0\" Attribute=\"1\" Lib_Type=\"0\" Dev_ID=\"0\" Timestamp=\"0\" CheckType=\"2\"/>\r\n    <NODE Id=\"FFB7D23B\" ParentId=\"0\" Attribute=\"0\" Lib_Type=\"0\" Dev_ID=\"1\" Timestamp=\"1789685972345\" CheckType=\"1\"/>\r\n  </Playlists>\r\n</Sync>\r\n";

    #[test]
    fn one_playlist_at_the_root_is_the_captured_record_byte_for_byte() {
        let source = SyncSource {
            db_id: 1_912_725_212,
            tree: vec![SyncNode { id: 4_290_236_987, parent: 0, attribute: 0 }],
            automatic: true,
            cloud_db_id: 0,
        };
        let bytes = render(&source, &[4_290_236_987], 1_789_685_972_345, &BTreeMap::new());
        assert_eq!(String::from_utf8(bytes.clone()).unwrap(), REFERENCE);
        // A later sync keeps the time the record already gave the playlist.
        let kept = parse(&bytes).unwrap().timestamps;
        let again = render(&source, &[4_290_236_987], 1_789_773_803_138, &kept);
        assert_eq!(String::from_utf8(again).unwrap(), REFERENCE);
    }

    /// #774: a library with no id owns no stick. A record that names no
    /// library (DBID 0) must not make a legacy manifest (owner 0) the
    /// caller's, nor be read as the caller's.
    #[test]
    fn a_library_with_no_id_owns_no_legacy_stick_through_its_sync_record() {
        let root = tempfile::tempdir().unwrap();
        let folder = crate::export_root(root.path()).join("rekordbox");
        std::fs::create_dir_all(&folder).unwrap();
        for name in ["playlists3.sync", "playlists3Plus.sync"] {
            std::fs::write(folder.join(name), render(&SyncSource::default(), &[], 0, &BTreeMap::new())).unwrap();
        }
        assert_eq!(read(root.path()).unwrap().db_id, 0, "the stick holds records that name no library");
        assert!(read_for_owner(root.path(), 0).is_none());
        let mut manifest = crate::Manifest {
            generation: None, db_id: 0, baseline: None, version: 1, written: String::new(),
            playlists: vec![], loose: vec![], tracks: vec![],
        };
        manifest.verify_legacy_owner(root.path(), 0);
        assert_eq!(manifest.db_id, 0);
        assert!(!manifest.superseded_by(root.path(), 0));
    }

    #[test]
    fn the_captured_record_reads_back() {
        let record = parse(REFERENCE.as_bytes()).unwrap();
        assert_eq!(record.db_id, 1_912_725_212);
        assert!(record.automatic);
        assert_eq!(record.ticked, vec![4_290_236_987]);
        assert_eq!(record.timestamps.get(&4_290_236_987), Some(&1_789_685_972_345));
        assert_eq!(parse(b"not a record"), None);
        let bare = parse(b"<Sync DBID=\"5\" AutomaticSync=\"0\"></Sync>").unwrap();
        assert_eq!((bare.db_id, bare.automatic, bare.ticked.len()), (5, false, 0));
    }

    #[test]
    fn what_is_rendered_reads_back_with_the_folders_left_out() {
        let source = SyncSource {
            db_id: 9,
            tree: vec![
                SyncNode { id: 0x10, parent: 0, attribute: 1 },
                SyncNode { id: 0x30, parent: 0x10, attribute: 0 },
                SyncNode { id: 0x40, parent: 0, attribute: 4 },
            ],
            automatic: true,
            cloud_db_id: 0,
        };
        let record = parse(&render(&source, &[0x30, 0x40], 1, &BTreeMap::new())).unwrap();
        assert_eq!((record.db_id, record.automatic, record.ticked), (9, true, vec![0x30, 0x40]));
    }

    #[test]
    fn folders_above_a_ticked_playlist_are_listed_first_and_partially_checked() {
        let source = SyncSource {
            db_id: 7,
            tree: vec![
                SyncNode { id: 0x10, parent: 0, attribute: 1 },
                SyncNode { id: 0x20, parent: 0x10, attribute: 1 },
                SyncNode { id: 0x30, parent: 0x20, attribute: 0 },
                SyncNode { id: 0x40, parent: 0x10, attribute: 4 },
                SyncNode { id: 0x50, parent: 0, attribute: 0 }, // not ticked
            ],
            automatic: false,
            cloud_db_id: 0,
        };
        let text = String::from_utf8(render(&source, &[0x30, 0x40, 0x99], 5, &BTreeMap::new())).unwrap();
        let nodes: Vec<&str> = text.lines().filter(|l| l.contains("<NODE")).collect();
        assert_eq!(nodes.len(), 5, "root, two folders, two playlists; the unknown id is left out:\n{text}");
        assert!(nodes[1].contains("Id=\"10\" ParentId=\"0\" Attribute=\"1\"") && nodes[1].contains("CheckType=\"2\""));
        assert!(nodes[2].contains("Id=\"20\" ParentId=\"10\" Attribute=\"1\""));
        assert!(nodes[3].contains("Id=\"30\" ParentId=\"20\" Attribute=\"0\"") && nodes[3].contains("Timestamp=\"5\" CheckType=\"1\""));
        assert!(nodes[4].contains("Id=\"40\" ParentId=\"10\" Attribute=\"4\""));
        assert!(text.contains("AutomaticSync=\"0\""));
        assert!(!text.contains("Id=\"50\""));
    }

    /// The same record as [`REFERENCE`] in other well-formed XML spellings.
    fn respelled(db: u64) -> Vec<String> {
        let reference = REFERENCE.replace("1912725212", &db.to_string());
        vec![
            reference.replace("<Sync DBID", "<Sync\tDBID").replace("<NODE Id", "<NODE\tId"),
            reference.replace("<Sync DBID", "<Sync\r\n  DBID").replace("<NODE Id", "<NODE\r\n      Id"),
            reference.replace('"', "'"),
            reference.replace("DBID=", "DBID = ").replace("Id=", "Id = "),
        ]
    }

    #[test]
    fn well_formed_spellings_of_the_record_read_as_the_reference_does() {
        let expected = parse(REFERENCE.as_bytes()).unwrap();
        for text in respelled(1_912_725_212) {
            let record = parse(text.as_bytes()).unwrap_or_else(|| panic!("unreadable:\n{text}"));
            assert_eq!((record.db_id, &record.ticked, &record.device_ids, &record.timestamps),
                (expected.db_id, &expected.ticked, &expected.device_ids, &expected.timestamps), "{text}");
            assert!(record.automatic);
        }
        // Not records: another tag name, an unquoted or non-numeric id.
        for text in [REFERENCE.replace("<Sync ", "<Syncs "), REFERENCE.replace("\"1912725212\"", "1912725212"),
            REFERENCE.replace("1912725212", " 1912725212"), REFERENCE.replace("DBID=", "XDBID=")] {
            assert!(parse(text.as_bytes()).is_none(), "{text}");
        }
    }

    /// Receipts that must never read, each naming `DBID` 42 somewhere a
    /// substring scan would find it.
    fn lookalikes() -> Vec<(&'static str, String)> {
        let sync = |attrs: &str| format!("<Sync {attrs}><Playlists/></Sync>");
        let good = sync("DBID=\"42\" AutomaticSync=\"1\"");
        vec![
            ("sync in a comment", format!("<!-- <Sync DBID=\"42\"> -->{}", sync("AutomaticSync=\"1\""))),
            ("sync in CDATA", "<Root><![CDATA[<Sync DBID=\"42\">]]></Root>".to_string()),
            ("sync in a processing instruction", format!("<?pi <Sync DBID=\"42\"> ?>{}", sync("AutomaticSync=\"1\""))),
            ("sync in the declaration", "<?xml version=\"1.0\" note=\"<Sync DBID='42'>\"?><Sync/>".into()),
            ("sync in an attribute value", "<Sync AutomaticSync=\"<Sync DBID='42'>\"/>".into()),
            ("sync in text", "<Root>x <Sync DBID=\"42\"> y</Root>".into()),
            ("sync not the root", format!("<Wrapper>{good}</Wrapper>")),
            ("namespaced element", "<ns:Sync DBID=\"42\"></ns:Sync>".into()),
            ("namespace declared", "<Sync xmlns=\"urn:other\" DBID=\"42\"></Sync>".into()),
            ("prefix declared", "<Sync xmlns:x=\"urn:other\" DBID=\"42\"></Sync>".into()),
            ("longer tag name", "<SyncX DBID=\"42\"></SyncX>".into()),
            ("dbid only in another attribute's value", sync("Note=\"DBID='42'\"")),
            ("dbid as a suffix of another name", sync("XDBID=\"42\"")),
            ("dbid as a prefix of another name", sync("DBIDX=\"42\"")),
            ("dbid as a namespaced name", sync("x:DBID=\"42\"")),
            ("dbid in the next element", "<Sync AutomaticSync=\"1\"><Playlists DBID=\"42\"/></Sync>".into()),
            ("duplicate dbid", sync("DBID=\"42\" DBID=\"43\"")),
            ("duplicate dbid, same value", sync("DBID=\"42\" DBID=\"42\"")),
            ("two sync elements", format!("<Root>{good}{good}</Root>")),
            ("nested sync", "<Sync DBID=\"42\"><Sync DBID=\"43\"/></Sync>".into()),
            ("two roots", format!("{good}{good}")),
            ("unclosed tag", "<Sync DBID=\"42\"".into()),
            ("unclosed after attributes", "<Sync DBID=\"42\" AutomaticSync=\"1\" ".into()),
            ("truncated before the root closes", "<Sync DBID=\"42\"><Playlists>".into()),
            ("mismatched end tag", "<Sync DBID=\"42\"><Playlists></Sync></Playlists>".into()),
            ("unterminated value", "<Sync DBID=\"42>".into()),
            ("mismatched quotes", "<Sync DBID=\"42'></Sync>".into()),
            ("unquoted value", "<Sync DBID=42></Sync>".into()),
            ("no separator between attributes", "<Sync DBID=\"42\"AutomaticSync=\"1\"></Sync>".into()),
            ("attribute without a value", "<Sync DBID=\"42\" AutomaticSync></Sync>".into()),
            ("less-than in a value", "<Sync DBID=\"42\" A=\"<\"></Sync>".into()),
            ("unterminated comment", format!("{good}<!-- ")),
            ("unterminated CDATA", "<Sync DBID=\"42\"><![CDATA[ ]]</Sync>".into()),
            ("unterminated instruction", format!("{good}<?pi ")),
            ("DOCTYPE", format!("<!DOCTYPE Sync [<!ENTITY a \"b\">]>{good}")),
            ("text after the root", format!("{good} trailing")),
            ("text before the root", format!("junk {good}")),
            ("declaration after content", format!(" {}<?xml version=\"1.0\"?>", "<Sync DBID=\"42\"></Sync>")),
            ("declaration naming another encoding", format!("<?xml version=\"1.0\" encoding=\"UTF-16\"?>{good}")),
            ("declaration without a version", format!("<?xml encoding=\"UTF-8\"?>{good}")),
            ("empty", String::new()),
        ]
    }

    #[test]
    fn a_receipt_that_is_not_well_formed_or_is_ambiguous_does_not_read() {
        for (why, text) in lookalikes() {
            assert!(parse(text.as_bytes()).is_none(), "{why}:\n{text}");
        }
        // Not UTF-8: invalid bytes, and UTF-16 with or without its mark.
        let utf16 = |bom: &[u8], units: Vec<u16>| [bom, &units.iter().flat_map(|u| u.to_le_bytes()).collect::<Vec<_>>()].concat();
        let ascii: Vec<u16> = REFERENCE.encode_utf16().collect();
        for bytes in [
            utf16(&[0xff, 0xfe], ascii.clone()),
            utf16(&[], ascii.clone()),
            [REFERENCE.as_bytes(), &[0xff, 0xfe]].concat(),
            REFERENCE.replace("FFB7D23B", "FFB7\u{0}D23B").into_bytes(),
            REFERENCE.as_bytes().iter().copied().flat_map(|b| [0, b]).collect(),
        ] {
            assert!(parse(&bytes).is_none());
        }
        let mut cut = REFERENCE.to_string();
        while cut.pop().is_some() {
            if cut.len() < REFERENCE.len() - "\r\n".len() {
                assert!(parse(cut.as_bytes()).is_none(), "{cut}");
            }
        }
    }

    #[test]
    fn well_formed_variants_still_read() {
        let expected = parse(REFERENCE.as_bytes()).unwrap();
        let mut variants = respelled(1_912_725_212);
        variants.extend([
            // Attribute order, a byte-order mark, comments and instructions
            // around and inside the record, CDATA, `>` inside a value, an
            // empty element spelled both ways, a close tag with spaces.
            REFERENCE.replace("DBID=\"1912725212\" AutomaticSync=\"1\"", "AutomaticSync=\"1\" DBID=\"1912725212\""),
            format!("\u{feff}{REFERENCE}"),
            REFERENCE.replacen("<?xml version=\"1.0\" encoding=\"UTF-8\"?>", "<?xml version='1.0' encoding='utf-8' standalone='yes'?><!-- <Sync DBID=\"1\"> --><?pi <Sync DBID=\"2\"> ?>", 1),
            REFERENCE.replace("<Playlists>", "<Playlists><!-- <NODE Id=\"7\" CheckType=\"1\"> --><![CDATA[ <NODE Id=\"8\" CheckType=\"1\"> ]]>"),
            REFERENCE.replace("Timestamp=\"0\">", "Timestamp=\"0\" Note=\"a > b\">").replace("CheckType=\"2\"/>", "CheckType=\"2\"></NODE>"),
            REFERENCE.replace("<Sync ", "<Sync  ").replace("</Sync>", "</Sync  >").replace("\"/>", "\" />"),
            REFERENCE.replace("</Sync>", "</Sync><!-- done -->\n"),
            REFERENCE.replace("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n\r\n", ""),
        ]);
        for text in variants {
            let record = parse(text.as_bytes()).unwrap_or_else(|| panic!("unreadable:\n{text}"));
            assert_eq!((record.db_id, &record.ticked, &record.device_ids, &record.timestamps),
                (expected.db_id, &expected.ticked, &expected.device_ids, &expected.timestamps), "{text}");
        }
    }

    #[test]
    fn a_receipt_that_does_not_read_proves_nothing_about_the_owner() {
        let root = tempfile::tempdir().unwrap();
        let dir = crate::export_root(root.path()).join("rekordbox");
        std::fs::create_dir_all(&dir).unwrap();
        let mine = REFERENCE.replace("1912725212", "42");
        let manifest: crate::Manifest = serde_json::from_value(serde_json::json!({
            "version": 2, "written": "", "db_id": 41,
        })).unwrap();
        for (why, bad) in lookalikes() {
            // A lookalike naming the selected master is not proof on its own...
            std::fs::write(dir.join("playlists3.sync"), &bad).unwrap();
            let _ = std::fs::remove_file(dir.join("playlists3Plus.sync"));
            assert!(read_for_owner(root.path(), 42).is_none(), "{why}");
            assert!(!manifest.superseded_by(root.path(), 42), "{why}");
            // ...and next to a genuine receipt it neither adds a reading nor
            // overrides it: the genuine one stands alone, as before.
            std::fs::write(dir.join("playlists3Plus.sync"), &mine).unwrap();
            assert_eq!(read_for_owner(root.path(), 42).map(|r| r.db_id), Some(42), "{why}");
            assert!(manifest.superseded_by(root.path(), 42), "{why}");
            assert!(read_for_owner(root.path(), 43).is_none(), "{why}");
        }
        // A genuine receipt for another library, beside a lookalike for the
        // selected one, does not prove the selected one.
        std::fs::write(dir.join("playlists3.sync"), "<!-- <Sync DBID=\"42\"> -->").unwrap();
        std::fs::write(dir.join("playlists3Plus.sync"), REFERENCE.replace("1912725212", "43")).unwrap();
        assert!(read_for_owner(root.path(), 42).is_none());
        assert!(!manifest.superseded_by(root.path(), 42));
    }

    #[test]
    fn a_respelled_receipt_still_proves_or_refutes_the_owner() {
        let root = tempfile::tempdir().unwrap();
        let dir = crate::export_root(root.path()).join("rekordbox");
        std::fs::create_dir_all(&dir).unwrap();
        let write = |classic: &str, plus: &str| {
            std::fs::write(dir.join("playlists3.sync"), classic).unwrap();
            std::fs::write(dir.join("playlists3Plus.sync"), plus).unwrap();
        };
        for (mine, other) in respelled(42).iter().zip(respelled(43)) {
            write(mine, mine);
            assert_eq!(read_for_owner(root.path(), 42).map(|r| r.db_id), Some(42), "{mine}");
            assert!(read_for_owner(root.path(), 43).is_none());
            // One receipt for another library still blocks, whichever file it is.
            write(mine, &other);
            assert!(read_for_owner(root.path(), 42).is_none() && read_for_owner(root.path(), 43).is_none());
            write(&other, mine);
            assert!(read_for_owner(root.path(), 42).is_none());
        }
        // The refusal this settles (#842): a manifest from another library
        // is superseded once rekordbox's receipts, however spelled, name
        // the selected master.
        let manifest: crate::Manifest = serde_json::from_value(serde_json::json!({
            "version": 2, "written": "", "db_id": 41,
        })).unwrap();
        let spelled = respelled(42);
        write(&spelled[0], &spelled[1]);
        assert!(manifest.superseded_by(root.path(), 42));
        assert!(!manifest.superseded_by(root.path(), 43));
    }

    /// #842: rekordbox may replace one receipt and leave the one RBXport wrote.
    #[test]
    fn one_receipt_left_from_the_earlier_export_still_shows_the_stick_was_resynced() {
        let root = tempfile::tempdir().unwrap();
        let dir = crate::export_root(root.path()).join("rekordbox");
        std::fs::create_dir_all(&dir).unwrap();
        let receipt = |id: u64| format!("<Sync DBID=\"{id}\" AutomaticSync=\"0\"></Sync>");
        let set = |classic: Option<u64>, plus: Option<u64>| {
            for (name, id) in [("playlists3.sync", classic), ("playlists3Plus.sync", plus)] {
                match id {
                    Some(id) => std::fs::write(dir.join(name), receipt(id)).unwrap(),
                    None => { let _ = std::fs::remove_file(dir.join(name)); }
                }
            }
        };
        // (classic, plus, resynced from 42 after an export from 41)
        for (classic, plus, expected) in [
            (Some(42), Some(42), true),
            (Some(42), None, true),
            (None, Some(42), true),
            (Some(42), Some(41), true),
            (Some(41), Some(42), true),
            (Some(41), Some(41), false),
            (Some(41), None, false),
            (None, None, false),
            (Some(42), Some(43), false),
            (Some(43), Some(41), false),
            (Some(43), None, false),
        ] {
            set(classic, plus);
            assert_eq!(resynced_from(root.path(), 42, 41), expected, "{classic:?} {plus:?}");
        }
        // An unreadable receipt proves nothing, either way.
        set(Some(42), None);
        std::fs::write(dir.join("playlists3Plus.sync"), b"not xml").unwrap();
        assert!(resynced_from(root.path(), 42, 41));
        set(Some(41), None);
        std::fs::write(dir.join("playlists3Plus.sync"), receipt(42)).unwrap();
        assert!(resynced_from(root.path(), 42, 41));
        // No library id on either side owns nothing, and a library does not supersede itself.
        set(Some(42), Some(41));
        assert!(!resynced_from(root.path(), 0, 41) && !resynced_from(root.path(), 42, 0) && !resynced_from(root.path(), 42, 42));
    }

    fn tag_with(count: usize) -> String {
        let mut attributes = String::new();
        for i in 0..count {
            use std::fmt::Write as _;
            write!(attributes, " a{i}=\"v\"").unwrap();
        }
        format!("<Sync DBID=\"42\"{attributes}/>")
    }

    #[test]
    fn a_tag_may_carry_up_to_the_attribute_bound_and_no_more() {
        let ok = tag_with(MAX_ATTRIBUTES - 1); // DBID makes MAX_ATTRIBUTES
        let (_, attributes, used, empty) = start_tag(&ok[1..]).expect("at the bound reads");
        assert_eq!((attributes.len(), used, empty), (MAX_ATTRIBUTES, ok.len() - 1, true));
        assert!(start_tag(&tag_with(MAX_ATTRIBUTES)[1..]).is_none());
        // A very large tag of unique attributes is refused, not scanned to the end.
        assert!(parse(tag_with(200_000).as_bytes()).is_none());
        assert!(parse(REFERENCE.as_bytes()).is_some());
    }

    #[test]
    fn duplicate_attributes_are_found_wherever_they_sit() {
        for dup in ["DBID=\"1\"", "DBID = '1'", "a0=\"x\"", "a60=\"x\""] {
            let mut text = tag_with(MAX_ATTRIBUTES - 3);
            text.truncate(text.len() - 2);
            assert!(start_tag(&format!("{text} {dup}/>")[1..]).is_none(), "{dup}");
        }
        let mut text = tag_with(MAX_ATTRIBUTES - 3);
        text.truncate(text.len() - 2);
        assert!(start_tag(&format!("{text} fresh=\"x\"/>")[1..]).is_some());
        let bad = REFERENCE.replace("CheckType=\"1\"", "CheckType=\"1\" Id=\"1\"");
        assert!(parse(bad.as_bytes()).is_none());
    }

    #[test]
    fn an_oversize_or_overwide_receipt_is_no_receipt_for_the_owner() {
        let root = tempfile::tempdir().unwrap();
        let dir = crate::export_root(root.path()).join("rekordbox");
        std::fs::create_dir_all(&dir).unwrap();
        let mine = REFERENCE.replace("1912725212", "42");
        let manifest: crate::Manifest = serde_json::from_value(serde_json::json!({
            "version": 2, "written": "", "db_id": 41,
        })).unwrap();
        let pad = |len: u64| {
            let mut text = mine.clone().into_bytes();
            text.resize(usize::try_from(len).unwrap(), b' ');
            text
        };
        std::fs::write(dir.join("playlists3.sync"), pad(MAX_RECEIPT_BYTES)).unwrap();
        assert_eq!(read_for_owner(root.path(), 42).map(|r| r.db_id), Some(42), "at the cap still reads");
        assert!(manifest.superseded_by(root.path(), 42));
        std::fs::write(dir.join("playlists3.sync"), pad(MAX_RECEIPT_BYTES + 1)).unwrap();
        assert!(read_for_owner(root.path(), 42).is_none(), "one byte over is not read");
        assert!(!manifest.superseded_by(root.path(), 42));
        // Beside a genuine receipt an oversize one adds nothing and overrides nothing.
        std::fs::write(dir.join("playlists3Plus.sync"), &mine).unwrap();
        assert_eq!(read_for_owner(root.path(), 42).map(|r| r.db_id), Some(42));
        assert!(manifest.superseded_by(root.path(), 42));
        // A tag over the attribute bound is likewise no receipt.
        let mut extra = String::new();
        for i in 0..MAX_ATTRIBUTES {
            use std::fmt::Write as _;
            write!(extra, " w{i}=\"1\"").unwrap();
        }
        let wide = mine.replace("<Sync ", &format!("<Sync{extra} "));
        std::fs::write(dir.join("playlists3.sync"), &wide).unwrap();
        std::fs::remove_file(dir.join("playlists3Plus.sync")).unwrap();
        assert!(read_for_owner(root.path(), 42).is_none());
        assert!(!manifest.superseded_by(root.path(), 42));
    }
}
