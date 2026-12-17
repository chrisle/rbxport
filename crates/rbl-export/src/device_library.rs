//! A stick's own playlists, browsed and edited where they are: rekordbox's
//! Devices tree.
//!
//! rekordbox lists each library on a stick on its own under the device —
//! `Device Library` (`export.pdb`) and `OneLibrary` (`exportLibrary.db`) —
//! and an edit made there changes that library alone [DOC: rekordbox FAQ
//! "Device Library Plus": "changes are only reflected on the playlists in
//! the library for which the controls had been performed"; static,
//! rekordbox 7.2.11 macOS, `BrowseProperty::isDeviceLibraryRoot` and
//! `isDeviceLibraryPlusRoot` both sit at tree depth 3 and are told apart by
//! `DatabaseIF::isDeviceLibraryPlus(handle)`]. So this reads and writes one
//! [`Format`] at a time, and never copies an edit across.
//!
//! The edits are the ones rekordbox's menus offer over a device's playlists
//! [static, rekordbox 7.2.11 macOS, `BrowsePopupMenuManager::
//! showTreeViewPopupMenu` @0x1000ee370 device case @0x1000eec84 and
//! `showListViewPopupMenu` @0x1000ea9ec device case @0x1000ebda8]: Create
//! New Playlist and Create New Folder over the Playlists heading or a
//! folder, Delete over a playlist or folder, a rename by editing the name
//! (`FolderListTreeViewItem::isEditableItem` @0x1016c7868 allows it for a
//! device's lists), and over a device's tracks "Add To Playlist" naming that
//! device's playlists and, inside one, "Remove from Playlist".
//!
//! A deleted playlist leaves its tracks on the stick: rekordbox's "Delete
//! playlist tracks from device if playlist is deleted" preference is off by
//! default [static: `_kDeviceDeletePlaylistTracksDefaultValue` @0x102dfcde6
//! is 0], and this has no such preference.
//!
//! Every write is staged and published through the same journal as an
//! export, so an interrupted edit is finished or undone on the next read
//! rather than leaving half a database.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::{path_key, ExportError, Result};

mod duplicates;
mod migration;
mod paired;
pub use duplicates::{remove_duplicates, review_duplicates, DuplicateGroup, DuplicatePlaylist, DuplicatePreview};
pub use migration::{apply_playlist_migration, review_playlist_migration, AppliedPlaylistMigration, MigrationChoice, PlaylistMigrationPreview};
pub use paired::{apply_paired, logical_edit_revision, paired_edit_revision};
pub use paired::revision_for as catalog_revision;

/// One of the two libraries a stick can hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Format {
    /// `export.pdb`, the library every player reads.
    DeviceLibrary,
    /// `exportLibrary.db`, Device Library Plus.
    OneLibrary,
}

impl Format {
    /// The database file, under the stick's `PIONEER/rekordbox/`.
    #[must_use]
    pub const fn file_name(self) -> &'static str {
        match self {
            Self::DeviceLibrary => "export.pdb",
            Self::OneLibrary => "exportLibrary.db",
        }
    }
}

/// The libraries `root` holds, Device Library first, as rekordbox lists them.
#[must_use]
pub fn formats(root: &Path) -> Vec<Format> {
    db_dir(root).map_or_else(|_| Vec::new(), |dir| formats_at(&dir))
}

/// Catalogs shown in the Devices playlist tree.
pub fn playlist_formats(root: &Path) -> Result<Vec<Format>> {
    loop {
        let lease = rbl_core::durable::read_lease(root)?;
        let selected = playlist_catalog(root)?;
        let journal = root.join(PUBLICATION);
        if !plain_path_exists(&journal, true)? {
            return Ok(formats_at(&selected.dir));
        }
        if selected.settings_split || publication_spans_layouts(root, &journal)? {
            return Err(refused(PENDING_PLAYLIST_PUBLICATION));
        }
        if !plain_path_exists(&journal.join("publication.json"), false)? {
            return Err(refused(PENDING_PLAYLIST_PUBLICATION));
        }
        // A target renamed into .previous is invisible until replay. Release
        // the shared lease before recovery attempts the exclusive lock.
        drop(lease);
        crate::recover(root)?;
    }
}

const FORMATS: [Format; 2] = [Format::DeviceLibrary, Format::OneLibrary];

fn formats_at(dir: &Path) -> Vec<Format> {
    FORMATS.into_iter().filter(|f| dir.join(f.file_name()).is_file()).collect()
}

/// A playlist or folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub id: u32,
    /// 0 for the top level.
    pub parent: u32,
    pub name: String,
    pub folder: bool,
    /// The order among siblings, as the database stores it.
    pub sequence: u32,
    /// Track ids in playlist order; empty for a folder.
    pub tracks: Vec<u32>,
}

/// A track as the library on the stick describes it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Track {
    pub id: u32,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub genre: String,
    pub label: String,
    pub key: String,
    pub comment: String,
    pub date_added: String,
    pub bpm_x100: u32,
    pub duration_sec: u32,
    /// Stars, 0 to 5.
    pub rating: u8,
    pub color: u8,
    /// Volume-relative, with a leading slash.
    pub path: String,
    /// The analysis `.DAT` the library names, volume-relative; empty when
    /// the track was exported without one. Its `.EXT` and `.2EX` sit beside it.
    pub analysis_path: String,
    /// The artwork image the library names, volume-relative; empty for none.
    pub artwork_path: String,
    /// The desktop library the track was exported from (its `DBID`), and
    /// the track's id there: the `exportLibrary.db` columns `masterDbId` and
    /// `masterContentId`, and the `export.pdb` track row's `MASTERDBID` and
    /// `MASTERCONTENTID` (0x18, 0x14). 0 when the library does not say.
    pub master_db_id: u64,
    pub master_content_id: u64,
}

/// One library on the stick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Library {
    pub format: Format,
    /// Playlists and folders, depth first, siblings in their order.
    pub nodes: Vec<Node>,
    /// Every track, by id.
    pub tracks: Vec<Track>,
}

impl Library {
    #[must_use]
    pub fn node(&self, id: u32) -> Option<&Node> {
        self.nodes.iter().find(|n| n.id == id)
    }

    #[must_use]
    pub fn track(&self, id: u32) -> Option<&Track> {
        self.tracks.binary_search_by_key(&id, |t| t.id).ok().and_then(|at| self.tracks.get(at))
    }

    /// The tracks of `tracks` that `playlist` already holds, each once, in
    /// the order given: what rekordbox asks about before adding ("There are
    /// duplicates being added to the playlist. Would you like to add the
    /// duplicates or skip them?", Add / Skip) [OBS rekordbox 7.2.14 for
    /// Windows, Winrig 2026-10-12, `parity/issue-186/rekordbox-11`, `-18`,
    /// `-21`; static, rekordbox 7.2.11 macOS, the strings beside "Add To
    /// Playlist" and the USB device list limits]. Empty for a playlist that
    /// is not there or a folder.
    #[must_use]
    pub fn held(&self, playlist: u32, tracks: &[u32]) -> Vec<u32> {
        let Some(node) = self.node(playlist).filter(|n| !n.folder) else { return Vec::new() };
        let mut seen = BTreeSet::new();
        tracks.iter().copied().filter(|t| node.tracks.contains(t) && seen.insert(*t)).collect()
    }

    /// How deep a node sits: 0 for the top level.
    #[must_use]
    pub fn depth(&self, id: u32) -> usize {
        let mut depth = 0;
        let mut at = self.node(id).map_or(0, |n| n.parent);
        while at != 0 && depth < self.nodes.len() {
            depth += 1;
            at = self.node(at).map_or(0, |n| n.parent);
        }
        depth
    }
}

/// Puts nodes in tree order: depth first from the top level, siblings by
/// their sequence, then id. Nodes under a parent that is missing or not a
/// folder are listed at the top level rather than dropped.
fn tree_order(mut nodes: Vec<Node>) -> Vec<Node> {
    let folders: BTreeSet<u32> = nodes.iter().filter(|n| n.folder).map(|n| n.id).collect();
    for node in &mut nodes {
        if node.parent != 0 && (!folders.contains(&node.parent) || node.parent == node.id) {
            node.parent = 0;
        }
    }
    let mut children: BTreeMap<u32, Vec<Node>> = BTreeMap::new();
    for node in nodes {
        children.entry(node.parent).or_default().push(node);
    }
    for siblings in children.values_mut() {
        siblings.sort_by_key(|n| (n.sequence, n.id));
    }
    let mut out = Vec::new();
    let mut stack: Vec<Node> = children.remove(&0).unwrap_or_default().into_iter().rev().collect();
    while let Some(node) = stack.pop() {
        if let Some(under) = children.remove(&node.id) {
            stack.extend(under.into_iter().rev());
        }
        out.push(node);
    }
    // Whatever is left sits in a cycle of folders; list it rather than hide it.
    out.extend(children.into_values().flatten());
    out
}

fn db_dir(root: &Path) -> Result<PathBuf> {
    Ok(root.join(crate::export_root_name(root)?).join("rekordbox"))
}

#[derive(PartialEq, Eq)]
struct PlaylistCatalog {
    dir: PathBuf,
    settings_split: bool,
}

// A playlist edit only touches its chosen catalog. A settings file in the
// other layout still fences settings and sync, which act on a whole root.
fn playlist_catalog(root: &Path) -> Result<PlaylistCatalog> {
    let conflict = match db_dir(root) {
        Ok(dir) => return Ok(PlaylistCatalog { dir, settings_split: false }),
        Err(conflict) => conflict,
    };
    let regular = root.join("PIONEER");
    let hidden = root.join(".PIONEER");
    let dir = match (root_markers(&regular, true)?, root_markers(&hidden, true)?) {
        ((true, _), (false, true)) => regular,
        ((false, true), (true, _)) => hidden,
        _ => return Err(conflict),
    }.join("rekordbox");
    Ok(PlaylistCatalog { dir, settings_split: true })
}

/// A retained image can be the only evidence of the catalog's layout while
/// its live target is missing. Do not let that hide a settings split.
fn publication_spans_layouts(root: &Path, journal: &Path) -> Result<bool> {
    let previous = journal.join(".previous");
    let previous_exists = plain_path_exists(&previous, true)?;
    let marked = |name| -> Result<bool> {
        let has_marker = |tree: &Path| root_markers(&tree.join(name), false)
            .map(|(catalog, settings)| catalog || settings);
        let live = has_marker(root)?;
        let staged = has_marker(journal)?;
        let backup = previous_exists && has_marker(&previous)?;
        Ok(live || staged || backup)
    };
    let regular = marked("PIONEER")?;
    let hidden = marked(".PIONEER")?;
    Ok(regular && hidden)
}

fn root_markers(path: &Path, require_database_for_sidecars: bool) -> Result<(bool, bool)> {
    if !plain_path_exists(path, true)? {
        return Ok((false, false));
    }
    let settings = plain_path_exists(&path.join("DEVSETTING.DAT"), false)?;
    let dir = path.join("rekordbox");
    if !plain_path_exists(&dir, true)? {
        return Ok((false, settings));
    }
    let legacy = plain_path_exists(&dir.join(Format::DeviceLibrary.file_name()), false)?;
    let one = plain_path_exists(&dir.join(Format::OneLibrary.file_name()), false)?;
    for suffix in ["-wal", "-shm", "-journal"] {
        if plain_path_exists(&dir.join(format!("exportLibrary.db{suffix}")), false)?
            && require_database_for_sidecars && !one
        {
            return Err(refused("A OneLibrary sidecar is present without its database."));
        }
    }
    Ok((legacy || one, settings))
}

fn plain_path_exists(path: &Path, directory: bool) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if (directory && meta.is_dir()) || (!directory && meta.is_file()) => Ok(true),
        Ok(_) => Err(refused(&format!("Cannot safely select a playlist catalog: {} has an unexpected type.", path.display()))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// The existing catalog backing a Devices playlist view.
pub fn playlist_catalog_path(root: &Path, format: Format) -> Result<PathBuf> {
    Ok(playlist_catalog(root)?.dir.join(format.file_name()))
}

fn missing(format: Format) -> ExportError {
    ExportError::Conflict(format!("This device has no {file}.", file = format.file_name()))
}

/// Reads one library from the stick at `root`.
pub fn read(root: &Path, format: Format) -> Result<Library> {
    loop {
        crate::recover(root)?;
        let lease = rbl_core::durable::read_lease(root)?;
        if crate::recovery_pending(root) { drop(lease); continue; }
        return read_unlocked(root, format);
    }
}

/// Reads the catalog for a Devices playlist or All Tracks view.
pub fn read_playlist(root: &Path, format: Format) -> Result<Library> {
    let selected = playlist_catalog(root)?;
    if !selected.settings_split {
        return read(root, format);
    }
    let _lease = rbl_core::durable::read_lease(root)?;
    match std::fs::symlink_metadata(root.join(PUBLICATION)) {
        Ok(_) => return Err(refused(PENDING_PLAYLIST_PUBLICATION)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    if playlist_catalog(root)? != selected {
        return Err(refused("The device library changed while it was being opened. Try again."));
    }
    read_catalog(&selected.dir.join(format.file_name()), format)
}

/// Reads a library without recovering an interrupted export. Cue display is
/// observational: it must not finish or roll back a publication on the stick.
pub fn read_without_recovery(root: &Path, format: Format) -> Result<Library> {
    let _lease = rbl_core::durable::read_lease(root)?;
    if crate::recovery_pending(root) {
        return Err(ExportError::Conflict("The device has an interrupted export that must be recovered before its cues can be read.".into()));
    }
    read_unlocked(root, format)
}

/// Read only the selected device database's colour comments. No recovery or
/// settings publication is performed; missing/empty slots use the stock names.
pub fn color_names_without_recovery(root: &Path, format: Format) -> Result<[String; 8]> {
    let _lease = rbl_core::durable::read_lease(root)?;
    if crate::recovery_pending(root) {
        return Err(ExportError::Conflict("The device has an interrupted export that must be recovered before its colour names can be read.".into()));
    }
    let path = db_dir(root)?.join(format.file_name());
    let mut names = crate::COLORS.map(str::to_owned);
    let rows: Vec<(u32, String)> = match format {
        Format::DeviceLibrary => {
            let bytes = std::fs::read(path)?;
            let pdb = rbl_pdb::Pdb::parse(&bytes).map_err(unreadable)?;
            pdb.table(rbl_pdb::PageType::Colors).map(|table| pdb.named_rows(table)
                .into_iter().map(|row| (row.id, row.name)).collect()).unwrap_or_default()
        }
        Format::OneLibrary => {
            let copy = crate::snapshot::open_catalog_copy(&path)?;
            let mut stmt = copy.database().connection().prepare("SELECT color_id, COALESCE(name, '') FROM color").map_err(one_error)?;
            let rows = stmt.query_map([], |row| Ok((row.get::<_, u32>(0)?, row.get::<_, String>(1)?)))
                .map_err(one_error)?.collect::<std::result::Result<Vec<_>, _>>().map_err(one_error)?;
            rows
        }
    };
    for (id, name) in rows {
        if let Some(slot) = id.checked_sub(1).and_then(|id| usize::try_from(id).ok()).and_then(|at| names.get_mut(at)) {
            if !name.is_empty() { *slot = name; }
        }
    }
    Ok(names)
}

fn read_unlocked(root: &Path, format: Format) -> Result<Library> {
    read_catalog(&db_dir(root)?.join(format.file_name()), format)
}

fn read_catalog(path: &Path, format: Format) -> Result<Library> {
    if !path.is_file() {
        return Err(missing(format));
    }
    let (nodes, mut tracks) = match format {
        Format::DeviceLibrary => read_pdb(&std::fs::read(path)?)?,
        Format::OneLibrary => read_one(path)?,
    };
    tracks.sort_by_key(|t| t.id);
    Ok(Library { format, nodes: tree_order(nodes), tracks })
}

fn unreadable(e: impl std::fmt::Display) -> ExportError {
    ExportError::Conflict(format!("Cannot read the device library: {e}"))
}

fn read_pdb(bytes: &[u8]) -> Result<(Vec<Node>, Vec<Track>)> {
    use rbl_pdb::PageType;
    let pdb = rbl_pdb::Pdb::parse(bytes).map_err(unreadable)?;
    let entries = pdb.table(PageType::PlaylistEntries).map(|t| pdb.playlist_entries(t)).unwrap_or_default();
    let mut members: BTreeMap<u32, Vec<(u32, u32)>> = BTreeMap::new();
    for entry in entries {
        members.entry(entry.playlist_id).or_default().push((entry.entry_index, entry.track_id));
    }
    let nodes = pdb
        .table(PageType::PlaylistTree)
        .map(|t| pdb.playlist_nodes(t))
        .unwrap_or_default()
        .into_iter()
        .map(|n| {
            let mut tracks = members.remove(&n.id).unwrap_or_default();
            tracks.sort_by_key(|&(index, _)| index);
            Node {
                id: n.id,
                parent: n.parent_id,
                name: n.name,
                folder: n.is_folder,
                sequence: n.sort_order,
                tracks: if n.is_folder { Vec::new() } else { tracks.into_iter().map(|(_, track)| track).collect() },
            }
        })
        .collect();
    let names = |kind| -> BTreeMap<u32, String> {
        pdb.table(kind).map(|t| pdb.named_rows(t).into_iter().map(|n| (n.id, n.name)).collect()).unwrap_or_default()
    };
    let (artists, albums, genres, labels, keys, artwork) = (
        names(PageType::Artists),
        names(PageType::Albums),
        names(PageType::Genres),
        names(PageType::Labels),
        names(PageType::Keys),
        names(PageType::Artwork),
    );
    let name = |map: &BTreeMap<u32, String>, id: u32| map.get(&id).cloned().unwrap_or_default();
    let tracks = pdb
        .table(PageType::Tracks)
        .map(|t| pdb.track_rows(t))
        .unwrap_or_default()
        .into_iter()
        .map(|t| Track {
            id: t.id,
            artist: name(&artists, t.artist_id),
            album: name(&albums, t.album_id),
            genre: name(&genres, t.genre_id),
            label: name(&labels, t.label_id),
            key: name(&keys, t.key_id),
            title: t.title,
            comment: t.comment,
            date_added: t.date_added,
            bpm_x100: t.tempo_x100,
            duration_sec: u32::from(t.duration_sec),
            rating: t.rating.min(5),
            color: t.color_id,
            path: t.file_path,
            analysis_path: t.analyze_path,
            artwork_path: name(&artwork, t.artwork_id),
            master_db_id: u64::from(t.master_db_id),
            master_content_id: u64::from(t.master_content_id),
        })
        .collect();
    Ok((nodes, tracks))
}

/// A failure reading the device's `exportLibrary.db`; nothing was written.
fn one_error(e: impl std::fmt::Display) -> ExportError {
    ExportError::OneLibraryRead(e.to_string())
}

/// A failure editing the device's `exportLibrary.db`.
fn one_write_error(e: impl std::fmt::Display) -> ExportError {
    ExportError::OneLibrary(e.to_string())
}

fn read_one(path: &Path) -> Result<(Vec<Node>, Vec<Track>)> {
    let copy = crate::snapshot::open_catalog_copy(path)?;
    let db = copy.database();
    let (rows, mut contents) = rbl_onelibrary::playlists::read(db.connection()).map_err(one_error)?;
    // Keep representable raw positions for existing edit/inspection callers.
    // If one sibling needs a signed position, rank that entire sibling group
    // after sorting, so neither clamping nor mixed raw/ranked values reorder it.
    let ranked_parents: BTreeSet<_> = rows.iter()
        .filter(|row| u32::try_from(row.sequence).is_err()).map(|row| row.parent).collect();
    let nodes = crate::playlist_order::ranked(rows)?
        .into_iter()
        .map(|(row, sequence)| {
            let folder = row.attribute == rbl_onelibrary::playlists::FOLDER;
            let tracks = contents.remove(&row.id).unwrap_or_default().into_iter()
                .map(u32::try_from).collect::<std::result::Result<Vec<_>, _>>().map_err(one_error)?;
            Ok(Node {
                id: u32::try_from(row.id).map_err(one_error)?,
                parent: u32::try_from(row.parent).map_err(one_error)?,
                name: row.name,
                folder,
                sequence: if ranked_parents.contains(&row.parent) { sequence } else {
                    u32::try_from(row.sequence).map_err(one_error)?
                },
                tracks: if folder { Vec::new() } else { tracks },
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let mut statement = db
        .connection()
        .prepare(
            "SELECT c.content_id, COALESCE(c.title,''), COALESCE(a.name,''), COALESCE(al.name,''),
                    COALESCE(g.name,''), COALESCE(l.name,''), COALESCE(k.name,''), COALESCE(c.djComment,''),
                    COALESCE(c.dateAdded,''), COALESCE(c.bpmx100,0), COALESCE(c.length,0), COALESCE(c.rating,0),
                    COALESCE(c.color_id,0), COALESCE(c.path,''), COALESCE(c.analysisDataFilePath,''), COALESCE(i.path,''),
                    COALESCE(c.masterDbId,0), COALESCE(c.masterContentId,0)
             FROM content c
             LEFT JOIN artist a ON a.artist_id = c.artist_id_artist
             LEFT JOIN album al ON al.album_id = c.album_id
             LEFT JOIN genre g ON g.genre_id = c.genre_id
             LEFT JOIN label l ON l.label_id = c.label_id
             LEFT JOIN key k ON k.key_id = c.key_id
             LEFT JOIN image i ON i.image_id = c.image_id",
        )
        .map_err(one_error)?;
    let tracks = statement
        .query_map([], |r| {
            Ok(Track {
                id: r.get(0)?,
                title: r.get(1)?,
                artist: r.get(2)?,
                album: r.get(3)?,
                genre: r.get(4)?,
                label: r.get(5)?,
                key: r.get(6)?,
                comment: r.get(7)?,
                date_added: r.get(8)?,
                bpm_x100: r.get(9)?,
                duration_sec: r.get(10)?,
                rating: crate::snapshot::onelibrary_stars(r.get(11)?),
                color: r.get(12)?,
                path: r.get(13)?,
                analysis_path: r.get(14)?,
                artwork_path: r.get(15)?,
                master_db_id: u64::try_from(r.get::<_, i64>(16)?).unwrap_or(0),
                master_content_id: u64::try_from(r.get::<_, i64>(17)?).unwrap_or(0),
            })
        })
        .map_err(one_error)?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(one_error)?;
    Ok((nodes, tracks))
}

/// One change to a library's playlists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Edit {
    /// A playlist, or a folder, at the top of `parent` (0 for the top level).
    Create { parent: u32, name: String, folder: bool },
    Rename { id: u32, name: String },
    /// Move within or between folders. Index counts siblings after lifting out the node.
    Move { id: u32, parent: u32, index: usize },
    /// A playlist, or a folder and everything under it. The tracks stay on
    /// the stick.
    Delete { id: u32 },
    /// Tracks of this library appended to a playlist, in the order given.
    /// A track the playlist already holds is appended again with
    /// `duplicates`, and left out without it: rekordbox's "Add" and "Skip"
    /// on the question it asks first (see [`Library::held`]).
    Add { playlist: u32, tracks: Vec<u32>, duplicates: bool },
    /// Every entry of these tracks taken out of a playlist. The interface
    /// names a stick's rows by their file, so two entries of one track are
    /// one row id there and are selected, and taken out, together.
    Remove { playlist: u32, tracks: Vec<u32> },
    /// Full occurrence order, with repeated tracks repeated in the new order.
    Reorder { playlist: u32, tracks: Vec<u32> },
}

/// What an edit did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Applied {
    /// The playlist or folder the edit was about; the new one for a create.
    pub id: u32,
    /// Playlists, folders or entries added, renamed or removed. Zero means
    /// nothing was written.
    pub changed: usize,
}

/// Finds the files a stick's library names, the way the stick's own file
/// system would.
///
/// A library names each track by a volume-relative path, `/Contents/...` or
/// wherever the file already sat on the stick, spelled as rekordbox had it.
/// FAT32 and exFAT compare names without regard to case, and so do the
/// Windows and macOS file systems rekordbox runs on, so a path whose case
/// differs from the name on disk still opens there, and on a player
/// [ASSUME: FAT/exFAT name lookup is case-insensitive by design]. Linux is
/// not so forgiving: a FAT stick mounted with `iocharset=utf8` is case
/// sensitive [OBS static: linux `fs/fat/inode.c` warns "utf8 is not a
/// recommended IO charset for FAT filesystems, filesystem will be case
/// sensitive!"; `fs/nls/nls_utf8.c` lowers through an identity table], as
/// are NTFS and ext4 sticks. There the exact path is not found (#334).
///
/// So the exact path is tried first, and when nothing is there each part is
/// looked up in its directory without regard to case or Unicode
/// normalisation, as the export's own path keys compare them. A part two
/// names match equally is left unresolved rather than guessed. Directory
/// listings are kept for the resolver's life.
///
/// This is for a file about to be opened whose spelled path was not there:
/// callers join the spelling themselves for row ids and listings, which
/// costs no I/O, and come here only on a miss. It is not meant to be run
/// over a whole library.
#[derive(Debug)]
pub struct StickFiles {
    root: PathBuf,
    listings: std::collections::HashMap<PathBuf, Vec<std::ffi::OsString>>,
}

impl StickFiles {
    /// A resolver for the stick mounted at `root`.
    #[must_use]
    pub fn new(root: &Path) -> Self {
        Self { root: root.to_path_buf(), listings: std::collections::HashMap::new() }
    }

    /// The file `relative` names on the stick: the name on disk when one
    /// matches it, otherwise the path as the library spells it, under the
    /// stick's root either way.
    pub fn locate(&mut self, relative: &str) -> PathBuf {
        let parts: Vec<&str> = relative.split(['/', '\\']).filter(|p| !p.is_empty() && *p != ".").collect();
        let spelled = parts.iter().fold(self.root.clone(), |path, part| path.join(part));
        // perf-ok: one `stat` of the one file about to be opened; the
        // listings below only when that misses.
        if parts.contains(&"..") || spelled.exists() {
            return spelled;
        }
        self.on_disk(&parts).unwrap_or(spelled)
    }

    /// Identify an existing plain file below the stick, allowing an unambiguous
    /// alternate spelling. A catalog path alone does not prove equivalence.
    pub fn plain_file_identity(&mut self, relative: &str) -> Option<rbl_core::durable::FileIdentity> {
        if relative.split(['/', '\\']).filter(|part| !part.is_empty() && *part != ".").any(|part| {
            !matches!(Path::new(part).components().next(), Some(std::path::Component::Normal(_)))
                || (cfg!(windows) && (part.contains(':') || part.trim_end_matches(['.', ' ']).is_empty()))
        }) {
            return None;
        }
        let path = self.locate(relative);
        let relative = path.strip_prefix(&self.root).ok()?;
        if !device_file_is_plain(&self.root, relative) {
            return None;
        }
        rbl_core::durable::file_identity_at(&path).ok()
    }

    /// The names on disk along `parts`, or `None` when a part has no match
    /// or more than one.
    fn on_disk(&mut self, parts: &[&str]) -> Option<PathBuf> {
        let mut path = self.root.clone();
        for part in parts {
            let names = self.listings.entry(path.clone()).or_insert_with(|| {
                std::fs::read_dir(&path)
                    .map(|entries| entries.filter_map(|e| e.ok().map(|e| e.file_name())).collect())
                    .unwrap_or_default()
            });
            let found = if names.iter().any(|n| n == part) {
                std::ffi::OsString::from(part)
            } else {
                let wanted = path_key(part);
                let mut matching = names.iter().filter(|n| n.to_str().is_some_and(|n| path_key(n) == wanted));
                let found = matching.next()?.clone();
                if matching.next().is_some() {
                    return None;
                }
                found
            };
            path = path.join(found);
        }
        Some(path)
    }
}

fn refused(message: &str) -> ExportError {
    ExportError::Conflict(message.to_owned())
}

/// A name a playlist can take: trimmed, and not empty.
fn checked_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(refused("A playlist needs a name."));
    }
    Ok(name.to_owned())
}

/// The library's playlists after `edit`, and what it did. Nothing is read or
/// written here.
///
/// The numbers are rekordbox's own [OBS rekordbox 7.2.14 for Windows, Winrig
/// 2026-10-08, both libraries of a fixture stick read back after each edit;
/// evidence in `parity/issue-186/rig-stick-*`]:
/// - a new playlist or folder takes the next id after the largest and
///   sequence 0, at the top of its parent, and every sibling's sequence goes
///   up by one, gaps and all;
/// - a delete takes the node and everything under it, and numbers what is
///   left in its parent from 0 with no gaps;
/// - a rename changes the name alone;
/// - added tracks go on the end; entries are numbered from 1 with no gaps
///   after a removal.
///
/// - a track the playlist already holds is appended again on "Add", every
///   copy numbered on from the last, and left out on "Skip", the other
///   tracks of the selection still going on the end [OBS rekordbox 7.2.14
///   for Windows, Winrig 2026-10-12, both libraries of a fixture stick: P186
///   `[1, 2]` + Skip on `[2, 3]` = `[1, 2, 3]`; + Add on `[2, 3, 4]` =
///   `[1, 2, 3, 2, 3, 4]`, entries 1 to 6; `exportLibrary.db` `[1, 2, 3]` + Add on
///   `[1]` = `[1, 2, 3, 1]`, `sequenceNo` 1 to 4; evidence in
///   `parity/issue-186/rig-1-dl-skip` to `rig-4-one-add`].
fn plan(nodes: &[Node], tracks: &BTreeSet<u32>, edit: &Edit) -> Result<(Vec<Node>, Applied)> {
    let find = |id: u32| nodes.iter().position(|n| n.id == id);
    let mut after = nodes.to_vec();
    let applied = match edit {
        Edit::Create { parent, name, folder } => {
            if *parent != 0 && !find(*parent).is_some_and(|at| nodes[at].folder) {
                return Err(refused("That folder is no longer on the device."));
            }
            let name = checked_name(name)?;
            let id = nodes.iter().map(|n| n.id).max().unwrap_or(0).checked_add(1).ok_or_else(|| ExportError::Conflict("The device has no room for another playlist.".to_owned()))?;
            for sibling in after.iter_mut().filter(|n| n.parent == *parent) {
                sibling.sequence = sibling.sequence.saturating_add(1);
            }
            after.push(Node { id, parent: *parent, name, folder: *folder, sequence: 0, tracks: Vec::new() });
            Applied { id, changed: 1 }
        }
        Edit::Rename { id, name } => {
            let at = find(*id).ok_or_else(|| refused("That playlist is no longer on the device."))?;
            let name = checked_name(name)?;
            if after[at].name == name {
                return Ok((after, Applied { id: *id, changed: 0 }));
            }
            after[at].name = name;
            Applied { id: *id, changed: 1 }
        }
        Edit::Move { id, parent, index } => {
            let at = find(*id).ok_or_else(|| refused("That playlist is no longer on the device."))?;
            let old_parent = nodes[at].parent;
            let mut ancestor = *parent;
            let mut visited = BTreeSet::new();
            while ancestor != 0 {
                if ancestor == *id || !visited.insert(ancestor) {
                    return Err(refused("A device folder cannot move into itself."));
                }
                ancestor = find(ancestor).filter(|&i| nodes[i].folder)
                    .map(|i| nodes[i].parent).ok_or_else(|| refused("That folder is no longer on the device."))?;
            }
            let mut siblings: Vec<_> = nodes.iter().enumerate()
                .filter(|(i, node)| *i != at && node.parent == *parent).map(|(i, _)| i).collect();
            siblings.sort_by_key(|&i| (nodes[i].sequence, nodes[i].id));
            if old_parent == *parent {
                let previous = siblings.iter().take_while(|&&i| {
                    (nodes[i].sequence, nodes[i].id) < (nodes[at].sequence, nodes[at].id)
                }).count();
                if previous == (*index).min(siblings.len()) {
                    return Ok((after, Applied { id: *id, changed: 0 }));
                }
            } else {
                let mut old: Vec<_> = after.iter_mut().filter(|node| node.id != *id && node.parent == old_parent).collect();
                old.sort_by_key(|node| (node.sequence, node.id));
                for (i, node) in old.into_iter().enumerate() {
                    node.sequence = u32::try_from(i).unwrap_or(u32::MAX);
                }
            }
            siblings.insert((*index).min(siblings.len()), at);
            after[at].parent = *parent;
            for (position, i) in siblings.into_iter().enumerate() {
                after[i].sequence = u32::try_from(position).unwrap_or(u32::MAX);
            }
            Applied { id: *id, changed: 1 }
        }
        Edit::Delete { id } => {
            let at = find(*id).ok_or_else(|| refused("That playlist is no longer on the device."))?;
            let parent = nodes[at].parent;
            let mut gone: BTreeSet<u32> = BTreeSet::from([*id]);
            loop {
                let more: Vec<u32> = nodes.iter().filter(|n| gone.contains(&n.parent) && !gone.contains(&n.id)).map(|n| n.id).collect();
                if more.is_empty() {
                    break;
                }
                gone.extend(more);
            }
            after.retain(|n| !gone.contains(&n.id));
            let mut left: Vec<&mut Node> = after.iter_mut().filter(|n| n.parent == parent).collect();
            left.sort_by_key(|n| (n.sequence, n.id));
            for (position, node) in left.into_iter().enumerate() {
                node.sequence = u32::try_from(position).unwrap_or(u32::MAX);
            }
            Applied { id: *id, changed: gone.len() }
        }
        Edit::Add { playlist, tracks: added, .. } | Edit::Remove { playlist, tracks: added } => {
            let at = find(*playlist).ok_or_else(|| refused("That playlist is no longer on the device."))?;
            if after[at].folder {
                return Err(refused("A folder holds playlists, not tracks."));
            }
            if let Some(stranger) = added.iter().find(|t| !tracks.contains(t)) {
                return Err(ExportError::Conflict(format!("Track {stranger} is not in this library on the device.")));
            }
            let list = &mut after[at].tracks;
            let before = list.len();
            if let Edit::Add { duplicates, .. } = edit {
                for track in added {
                    if *duplicates || !list.contains(track) {
                        list.push(*track);
                    }
                }
                Applied { id: *playlist, changed: list.len() - before }
            } else {
                let removing: BTreeSet<u32> = added.iter().copied().collect();
                list.retain(|t| !removing.contains(t));
                Applied { id: *playlist, changed: before - list.len() }
            }
        }
        Edit::Reorder { playlist, tracks } => {
            let at = find(*playlist).filter(|&index| !nodes[index].folder)
                .ok_or_else(|| refused("That playlist is no longer on the device."))?;
            let mut previous = nodes[at].tracks.clone();
            let mut proposed = tracks.clone();
            previous.sort_unstable();
            proposed.sort_unstable();
            if previous != proposed {
                return Err(refused("The playlist contents changed. Reopen the playlist and try again."));
            }
            let changed = usize::from(after[at].tracks != *tracks);
            after[at].tracks.clone_from(tracks);
            Applied { id: *playlist, changed }
        }
    };
    Ok((after, applied))
}

/// The same publication journal an export uses, so either one finishes the
/// other's interrupted write before going on.
const PUBLICATION: &str = ".rbxport-publication";
const PENDING_PLAYLIST_PUBLICATION: &str =
    "Resolve the interrupted USB publication before opening this playlist catalog.";

/// Applies `edit` to one library on the stick at `root` and publishes the
/// changed database file. The other library, the audio and every other file
/// are left alone.
pub fn apply(root: &Path, format: Format, edit: &Edit) -> Result<Applied> {
    apply_checked(root, format, edit, None)
}

/// Apply a single-catalog edit bound to the revision seen by the logical browser.
pub fn apply_checked(root: &Path, format: Format, edit: &Edit, expected: Option<&str>) -> Result<Applied> {
    use rbl_core::durable::{Publication, VolumeIdentity};

    if let Some(expected) = expected {
        if formats(root) != [format] || logical_edit_revision(root)?.as_deref() != Some(expected) {
            return Err(refused("The device catalogs changed. Reopen the device and try again."));
        }
    }
    let volume = VolumeIdentity::capture(root)?;
    let selected = if expected.is_none() && db_dir(root).is_ok() {
        crate::recover_bound(root, &volume)?;
        PlaylistCatalog { dir: db_dir(root)?, settings_split: false }
    } else {
        playlist_catalog(root)?
    };
    let dir = &selected.dir;
    let path = dir.join(format.file_name());
    if !path.is_file() {
        return Err(missing(format));
    }
    // Hold the exclusive volume lease until publication. In a split layout,
    // leave any pending whole-volume publication for explicit recovery.
    let publication = if selected.settings_split || expected.is_some() {
        Publication::new_checked(root, PUBLICATION, &volume)?
    } else {
        Publication::new_bound(root, PUBLICATION, Some(&volume))?
    };
    volume.check(root)?;
    let catalog_changed = || refused("The device library changed while it was being edited. Nothing was changed; try again.");
    if expected.is_some() && Some(catalog_revision(root)?.as_str()) != expected {
        return Err(catalog_changed());
    }
    if playlist_catalog(root)? != selected {
        return Err(catalog_changed());
    }
    let directory = VolumeIdentity::capture(dir)?;
    let catalog = VolumeIdentity::capture(&path)?;
    let parent = dir.parent().ok_or_else(catalog_changed)?;
    let root_identity = VolumeIdentity::capture(parent)?;
    let wal = dir.join(format!("{}-wal", format.file_name()));
    let inputs = (crate::incremental::content_digest(&path)?, crate::incremental::content_digest(&wal)?);
    let current = read_catalog(&path, format)?;
    let tracks: BTreeSet<u32> = current.tracks.iter().map(|t| t.id).collect();
    let (after, applied) = plan(&current.nodes, &tracks, edit)?;
    if applied.changed == 0 {
        return Ok(applied);
    }
    let relative = dir.strip_prefix(root).map_err(std::io::Error::other)?.to_path_buf();
    let staged_dir = publication.stage().join(&relative);
    rbl_core::durable::create_dir_all(&staged_dir)?;
    let file = relative.join(format.file_name());
    let files = match format {
        Format::DeviceLibrary => {
            let bytes = std::fs::read(&path)?;
            let next = rewrite_pdb(&bytes, &current.nodes, &after)?;
            rbl_core::durable::write(&staged_dir.join(format.file_name()), &next)?;
            vec![file]
        }
        Format::OneLibrary => {
            let staged = staged_dir.join(format.file_name());
            std::fs::copy(&path, &staged)?;
            // The write-ahead log holds committed rows rekordbox has not
            // checkpointed yet; SQLite rebuilds its index from it, so the
            // `-shm` beside it is not copied.
            if wal.is_file() {
                std::fs::copy(&wal, staged_dir.join(format!("{}-wal", format.file_name())))?;
            }
            let parents = ordinal_parents(&current.nodes, edit);
            rbl_onelibrary::playlists::apply(&staged, &one_change(&current.nodes, &after, &parents)).map_err(one_write_error)?;
            // The rollback journal leaves nothing beside the file; a stale
            // `-wal` or `-shm` on the stick goes with the publication.
            for suffix in ["-wal", "-shm"] {
                let _ = std::fs::remove_file(staged_dir.join(format!("{}{suffix}", format.file_name())));
            }
            let (written, _) = read_one(&staged)?;
            check_written(&written, &after)?;
            vec![
                relative.join(format!("{}-wal", format.file_name())),
                relative.join(format!("{}-shm", format.file_name())),
                file,
            ]
        }
    };
    crate::catalogs::commit_player_catalogs_checked(&publication, files, || -> Result<()> {
        volume.check(root)?;
        if playlist_catalog(root)? != selected
            || directory.check(dir).is_err()
            || root_identity.check(parent).is_err()
            || catalog.check(&path).is_err()
            || (crate::incremental::content_digest(&path)?, crate::incremental::content_digest(&wal)?) != inputs
            || (expected.is_some() && Some(catalog_revision(root)?.as_str()) != expected)
        {
            return Err(catalog_changed());
        }
        // A retained handle can keep Windows from retiring the backed-up file.
        drop(catalog);
        Ok(())
    })?;
    Ok(applied)
}

/// Size and modification time, or nothing for a file that is not there.
fn file_stamp(path: &Path) -> Result<Option<(u64, Option<std::time::SystemTime>)>> {
    match std::fs::metadata(path) {
        Ok(meta) => Ok(Some((meta.len(), meta.modified().ok()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// The written library must hold exactly the planned playlists.
fn check_written(written: &[Node], planned: &[Node]) -> Result<()> {
    let key = |nodes: &[Node]| -> BTreeMap<u32, (u32, String, bool, u32, Vec<u32>)> {
        nodes.iter().map(|n| (n.id, (n.parent, n.name.clone(), n.folder, n.sequence, n.tracks.clone()))).collect()
    };
    if key(written) != key(planned) {
        return Err(refused("The edited device library did not read back as planned. Nothing was changed."));
    }
    Ok(())
}

/// The rows of `exportLibrary.db` an edit changes.
fn ordinal_parents(before: &[Node], edit: &Edit) -> BTreeSet<u32> {
    match edit {
        Edit::Create { parent, .. } => BTreeSet::from([*parent]),
        Edit::Delete { id } => before.iter().find(|node| node.id == *id).map(|node| node.parent).into_iter().collect(),
        Edit::Move { id, parent, .. } => before.iter().find(|node| node.id == *id).map(|node| node.parent)
            .into_iter().chain(std::iter::once(*parent)).collect(),
        _ => BTreeSet::new(),
    }
}

fn one_change(before: &[Node], after: &[Node], parents: &BTreeSet<u32>) -> rbl_onelibrary::playlists::Change {
    use rbl_onelibrary::playlists::{Change, PlaylistRow, FOLDER};
    let old: BTreeMap<u32, &Node> = before.iter().map(|n| (n.id, n)).collect();
    let new: BTreeMap<u32, &Node> = after.iter().map(|n| (n.id, n)).collect();
    // Ordinal edits must persist the entire affected sibling plan. A
    // canonical rank can equal its old rank while differing from the raw
    // signed SQLite position; comparing ranks alone would skip that row.
    // Rename and membership edits retain raw positions without rewriting them.
    let mut change = Change::default();
    for (id, node) in &new {
        match old.get(id) {
            None => {
                change.create.push(PlaylistRow {
                    id: i64::from(*id),
                    parent: i64::from(node.parent),
                    name: node.name.clone(),
                    attribute: if node.folder { FOLDER } else { 0 },
                    sequence: i64::from(node.sequence),
                });
                if !node.tracks.is_empty() {
                    change.contents.push((i64::from(*id), node.tracks.iter().map(|&t| i64::from(t)).collect()));
                }
            }
            Some(was) => {
                if was.name != node.name {
                    change.rename.push((i64::from(*id), node.name.clone()));
                }
                if was.parent != node.parent {
                    change.reparent.push((i64::from(*id), i64::from(node.parent)));
                }
                if parents.contains(&node.parent) || was.sequence != node.sequence {
                    change.sequence.push((i64::from(*id), i64::from(node.sequence)));
                }
                if was.tracks != node.tracks {
                    change.contents.push((i64::from(*id), node.tracks.iter().map(|&t| i64::from(t)).collect()));
                }
            }
        }
    }
    change.delete = old.keys().filter(|id| !new.contains_key(id)).map(|&id| i64::from(id)).collect();
    change
}

/// A beat grid edit to one track of one library on the stick, as the GRID
/// panel makes it on a Devices tree track (#660).
///
/// rekordbox saves a device track's edited grid to that track's analysis
/// files on the device, and a changed tempo to the track's row in the
/// device's library [static, rekordbox 7.2.19 macOS arm64:
/// `BeatGridAdjustment::saveBeatPosition` @0x1010bfdc0 calls
/// `DatabaseIF::modifyTrackData` (BPM column) and then
/// `DatabaseIF::setBeatInfo` with the loaded item's browse type and device;
/// `DatabaseMediator::setBeatInfo` @0x100c5b398 sends any browse type but
/// the collection's (1) to `get_device_controller` and writes the `.DAT`
/// and `.EXT` that device's row names through
/// `CAnalyzerIF::setBeatInfoWithExtBeat`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GridWrite {
    /// The audio path of the loaded row; a replaced row must be reloaded.
    pub audio: String,
    /// The track's id in the library it was browsed from.
    pub track: u32,
    /// The analysis files rewritten, each volume-relative as it is on disk,
    /// with its new bytes. Each must already be on the stick.
    pub files: Vec<GridFile>,
    /// The track's new tempo x100 when the edit changed it.
    pub bpm_x100: Option<u32>,
}

/// One analysis file's snapshot and replacement. The original must still
/// match under the publication lease, so an export between planning and
/// writing cannot be overwritten by a stale grid edit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GridFile {
    pub path: PathBuf,
    pub original: Vec<u8>,
    pub replacement: Vec<u8>,
}

fn device_file_is_plain(root: &Path, relative: &Path) -> bool {
    if relative.as_os_str().is_empty() { return false; }
    let mut path = root.to_path_buf();
    for part in relative.components() {
        let std::path::Component::Normal(part) = part else { return false };
        path.push(part);
        if !std::fs::symlink_metadata(&path).is_ok_and(|m| !m.file_type().is_symlink()) { return false; }
    }
    path.is_file()
}

fn check_grid_snapshot(root: &Path, files: &[GridFile]) -> Result<()> {
    for file in files {
        if !device_file_is_plain(root, &file.path) || std::fs::read(root.join(&file.path))? != file.original {
            return Err(refused("The device analysis changed while it was being edited. Nothing was changed; reload the track."));
        }
    }
    Ok(())
}

fn unique_grid_track(library: &Library, id: u32) -> Result<&Track> {
    let mut matching = library.tracks.iter().filter(|track| track.id == id);
    let track = matching.next().ok_or_else(|| refused("That track is no longer in this device library. Nothing was changed."))?;
    if matching.next().is_some() {
        return Err(refused("This device library has ambiguous track IDs. Nothing was changed; reload or repair the library."));
    }
    Ok(track)
}

/// An exact grid-edit source. Duplicate local IDs cannot select a row safely.
pub fn read_grid_track(root: &Path, format: Format, id: u32) -> Result<Track> {
    let library = read_without_recovery(root, format)?;
    Ok(unique_grid_track(&library, id)?.clone())
}

fn check_grid_lock(root: &Path) -> Result<()> {
    let path = root.join(".rbxport-write.lock");
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
        Ok(_) => Err(refused("The device write lock is not a plain file on this USB. Nothing was changed.")),
    }
}

/// A write-intent shared lease spanning grid planning and backups. Unlike
/// observational reads this creates a missing lock on a stock device, so a
/// first publisher must wait too. Validate the leaf before recovery or create
/// so a dangling lock link cannot create a file outside the device.
pub fn grid_write_lease(root: &Path) -> Result<std::fs::File> {
    check_grid_lock(root)?;
    crate::recover(root)?;
    check_grid_lock(root)?;
    let lease = rbl_core::durable::read_lock(root)?;
    if crate::recovery_pending(root) {
        return Err(refused("This USB needs recovery before its grid can be edited."));
    }
    Ok(lease)
}

/// Publishes a [`GridWrite`] to the stick at `root`, for a track browsed in
/// `format`: the analysis files and, with a new tempo, the track's row,
/// all through one publication of the export journal, so an interruption
/// leaves the old grid or the new one and never half of each.
///
/// The track's row in the other library on the stick takes the new tempo
/// too, as rekordbox's does [static, 7.2.19: `DatabaseMediator::modifyTrack`
/// @0x100c46a3c, after the browsed device's controller, walks
/// `getEnableSameDeviceDBList`, which `addDeviceLibraryPlus_internal`
/// fills to pair a stick's `export.pdb` with its `exportLibrary.db`, finds
/// the row there by `getContentIDBsByMasterIDs` (the row's `masterDbId`
/// and `masterContentId`), and modifies it the same way]. A row whose
/// library does not say where it came from (both ids 0) is matched by the
/// analysis file it names instead [ASSUME: rekordbox has no such case].
///
/// Only the tempo changes. rekordbox bumps none of the row's update
/// counters on a device (`rekordboxDBController::updateTrackInfoUpdated`
/// @0x1017e5cd8 returns at once for a device database, `RbDBIndex` 1) and
/// writes nothing to the device's database from `setBeatInfo`, so
/// `informationUpdateCount`, `analysisDataUpdateCount`, `cueUpdateCount`
/// and `hasModified` stay as they are. The audio and every other file are
/// left alone.
pub fn write_grid(root: &Path, format: Format, write: &GridWrite) -> Result<()> {
    check_grid_lock(root)?;
    crate::recover(root)?;
    let dir = db_dir(root)?;
    if !dir.join(format.file_name()).is_file() {
        return Err(missing(format));
    }
    check_grid_lock(root)?;
    let publication = rbl_core::durable::Publication::new(root, PUBLICATION)?;
    let present = formats(root);
    let stamps = |dir: &Path| -> Result<Vec<_>> {
        present.iter().map(|f| Ok((file_stamp(&dir.join(f.file_name()))?, file_stamp(&dir.join(format!("{}-wal", f.file_name())))?))).collect()
    };
    for format in &present {
        let relative = dir.join(format.file_name()).strip_prefix(root).map_err(std::io::Error::other)?.to_path_buf();
        if !device_file_is_plain(root, &relative) { return Err(refused("The device database is not a plain file on this device. Nothing was changed.")); }
    }
    let stamp = stamps(&dir)?;
    let browsed = read_unlocked(root, format)?;
    let track = unique_grid_track(&browsed, write.track)?;
    if path_key(&track.path) != path_key(&write.audio) {
        return Err(refused("That device row no longer names the loaded audio. Nothing was changed; reload the track."));
    }
    let dat = StickFiles::new(root).locate(&track.analysis_path);
    let ext = rbl_anlz::sibling(&dat, "EXT");
    let allowed = [&dat, &ext];
    let mut unique = BTreeSet::new();
    if write.files.is_empty() || write.files.iter().any(|file| {
        let path = root.join(&file.path);
        !allowed.contains(&&path) || !unique.insert(file.path.clone())
    }) {
        return Err(refused("Those analysis files no longer belong to this device track. Nothing was changed; reload the track."));
    }
    check_grid_snapshot(root, &write.files)?;
    let mut files = Vec::with_capacity(write.files.len() + 6);
    for file in &write.files {
        let relative = &file.path;
        let staged = publication.stage().join(relative);
        if let Some(parent) = staged.parent() {
            rbl_core::durable::create_dir_all(parent)?;
        }
        rbl_anlz::parse(&file.replacement).map_err(|_| refused("The edited analysis file did not read back. Nothing was changed."))?;
        rbl_core::durable::write(&staged, &file.replacement)?;
        files.push(relative.clone());
    }
    if let Some(bpm_x100) = write.bpm_x100 {
        let relative = dir.strip_prefix(root).map_err(std::io::Error::other)?.to_path_buf();
        let staged_dir = publication.stage().join(&relative);
        rbl_core::durable::create_dir_all(&staged_dir)?;
        let master = (track.master_db_id, track.master_content_id);
        let analysis = (!track.analysis_path.is_empty()).then(|| path_key(&track.analysis_path));
        for library_format in &present {
            let rows: Vec<u32> = if *library_format == format {
                vec![write.track]
            } else {
                let library = read_unlocked(root, *library_format)?;
                let rows: Vec<_> = library.tracks.iter().filter(|t| if master == (0, 0) {
                    analysis.as_ref().is_some_and(|a| !t.analysis_path.is_empty() && path_key(&t.analysis_path) == *a)
                } else {
                    (t.master_db_id, t.master_content_id) == master
                }).map(|t| t.id).collect();
                // Every selected numeric ID must be unique too: a paired
                // row with a different origin can reuse that ID, and the
                // PDB patcher must never update both records.
                for &id in &rows { unique_grid_track(&library, id)?; }
                let audio_key = path_key(&track.path);
                let same_audio = |t: &Track| path_key(&t.path) == audio_key;
                // Origin IDs alone are insufficient if stale/corrupt rows
                // disagree about the audio, or several rows claim the same
                // origin. Do not guess which paired row should be changed.
                if rows.len() > 1 || rows.iter().any(|id| library.track(*id).is_none_or(|t| !same_audio(t)))
                    || (rows.is_empty() && library.tracks.iter().any(same_audio)) {
                    return Err(refused("The paired device rows do not uniquely identify the same audio. Nothing was changed; reload or repair this device library."));
                }
                rows
            };
            if rows.is_empty() {
                continue;
            }
            files.extend(stage_tempo(root, &staged_dir, &relative, *library_format, &rows, bpm_x100)?);
        }
    }
    crate::catalogs::commit_player_catalogs_checked(&publication, files, || -> Result<()> {
        if db_dir(root)? != dir || formats(root) != present || stamps(&dir)? != stamp {
            return Err(refused("The device library changed while it was being edited. Nothing was changed; try again."));
        }
        check_grid_snapshot(root, &write.files)
    })?;
    Ok(())
}

/// Stages one library with `rows` given `bpm_x100`, reads it back, and
/// answers the files the publication replaces.
fn stage_tempo(root: &Path, staged_dir: &Path, relative: &Path, format: Format, rows: &[u32], bpm_x100: u32) -> Result<Vec<PathBuf>> {
    let dir = db_dir(root)?;
    let name = format.file_name();
    let path = dir.join(name);
    let staged = staged_dir.join(name);
    let (written, files) = match format {
        Format::DeviceLibrary => {
            let mut next = std::fs::read(&path)?;
            for &row in rows {
                next = patch_pdb_tempo(&next, row, bpm_x100)?;
            }
            rbl_core::durable::write(&staged, &next)?;
            (read_pdb(&next)?.1, vec![relative.join(name)])
        }
        Format::OneLibrary => {
            let wal_name = format!("{name}-wal");
            std::fs::copy(&path, &staged)?;
            let wal = dir.join(&wal_name);
            if wal.is_file() {
                std::fs::copy(&wal, staged_dir.join(&wal_name))?;
            }
            for &row in rows {
                set_one_tempo(&staged, row, bpm_x100)?;
            }
            // The rollback journal leaves nothing beside the file; a stale
            // `-wal` or `-shm` on the stick goes with the publication.
            for suffix in ["-wal", "-shm"] {
                let _ = std::fs::remove_file(staged_dir.join(format!("{name}{suffix}")));
            }
            (read_one(&staged)?.1, vec![relative.join(&wal_name), relative.join(format!("{name}-shm")), relative.join(name)])
        }
    };
    let read_back = |id: u32| written.iter().find(|t| t.id == id).map(|t| t.bpm_x100);
    if rows.iter().any(|&row| read_back(row) != Some(bpm_x100)) {
        return Err(refused("The edited device library did not read back as planned. Nothing was changed."));
    }
    Ok(files)
}

/// `export.pdb` with the unique live row of `track` given `bpm_x100`. The tempo
/// is a fixed four bytes of the row (0x38), so nothing else moves.
fn patch_pdb_tempo(bytes: &[u8], track: u32, bpm_x100: u32) -> Result<Vec<u8>> {
    use rbl_pdb::PageType;
    let pdb = rbl_pdb::Pdb::parse(bytes).map_err(unreadable)?;
    let cannot = || refused("This device's library could not be changed in place. Nothing was changed.");
    let table = pdb.table(PageType::Tracks).ok_or_else(cannot)?;
    let mut next = bytes.to_vec();
    let mut found = false;
    for row in pdb.rows(table) {
        if pdb.u4_at(row, 0x48) != track {
            continue;
        }
        if found { return Err(cannot()); }
        let at = row.offset + 0x38;
        next.get_mut(at..at + 4).ok_or_else(cannot)?.copy_from_slice(&bpm_x100.to_le_bytes());
        found = true;
    }
    if !found {
        return Err(cannot());
    }
    Ok(next)
}

/// Sets one `content` row's tempo in a staged copy of `exportLibrary.db`.
fn set_one_tempo(path: &Path, track: u32, bpm_x100: u32) -> Result<()> {
    if rbl_onelibrary::content::set_tempo(path, track, bpm_x100).map_err(one_write_error)? != 1 {
        return Err(refused("This device's library could not be changed in place. Nothing was changed."));
    }
    Ok(())
}

/// `export.pdb` with its two playlist tables rewritten to `after`.
///
/// Rows that did not change are written back as the file held them, in the
/// order it held them; a renamed or renumbered node keeps its first five
/// words but the sort order; new nodes and a changed playlist's entries come
/// last. Every other table's pages
/// stay byte for byte (see [`rbl_pdb::build::replace_table`]).
fn rewrite_pdb(bytes: &[u8], before: &[Node], after: &[Node]) -> Result<Vec<u8>> {
    rewrite_pdb_with_fresh_rows(bytes, before, after, &BTreeSet::new())
}

fn rewrite_pdb_with_fresh_rows(bytes: &[u8], before: &[Node], after: &[Node], fresh: &BTreeSet<u32>) -> Result<Vec<u8>> {
    use rbl_pdb::{rows, PageType};
    let pdb = rbl_pdb::Pdb::parse(bytes).map_err(unreadable)?;
    let old: BTreeMap<u32, &Node> = before.iter().map(|n| (n.id, n)).collect();
    let new: BTreeMap<u32, &Node> = after.iter().map(|n| (n.id, n)).collect();
    let cannot = || ExportError::Conflict("This device's library could not be changed in place. Nothing was changed.".to_owned());

    let mut next = bytes.to_vec();
    let same_row = |was: &Node, now: &Node| was.name == now.name && was.sequence == now.sequence && was.parent == now.parent;
    if !fresh.is_empty() || old.iter().any(|(id, n)| new.get(id).is_none_or(|m| !same_row(n, m))) || new.keys().any(|id| !old.contains_key(id)) {
        let table = pdb.table(PageType::PlaylistTree).ok_or_else(cannot)?;
        let mut tree_rows = Vec::with_capacity(after.len());
        let mut written = BTreeSet::new();
        for row in pdb.rows(table) {
            let id = pdb.u4_at(row, 12);
            let Some(node) = new.get(&id) else { continue };
            if !written.insert(id) {
                continue;
            }
            if fresh.contains(&id) {
                tree_rows.push(rows::playlist_row(node.id, node.parent, node.sequence, node.folder, &node.name));
                continue;
            }
            let raw = pdb.playlist_row_bytes(row).ok_or_else(cannot)?;
            if old.get(&id).is_some_and(|was| same_row(was, node)) {
                tree_rows.push(raw);
            } else {
                // Preserve the remaining header words and write the parent and sort order.
                let mut changed = raw.get(..rows::PLAYLIST_NAME_AT).ok_or_else(cannot)?.to_vec();
                changed.get_mut(..4).ok_or_else(cannot)?.copy_from_slice(&node.parent.to_le_bytes());
                changed.get_mut(8..12).ok_or_else(cannot)?.copy_from_slice(&node.sequence.to_le_bytes());
                changed.extend_from_slice(&rbl_pdb::build::device_sql_string(&node.name));
                tree_rows.push(changed);
            }
        }
        for node in after.iter().filter(|n| !written.contains(&n.id)) {
            tree_rows.push(rows::playlist_row(node.id, node.parent, node.sequence, node.folder, &node.name));
        }
        next = rbl_pdb::build::replace_table(&next, PLAYLIST_TREE, &tree_rows).ok_or_else(cannot)?;
    }

    let changed: BTreeSet<u32> = old
        .iter()
        .filter(|(id, n)| new.get(id).is_none_or(|m| m.tracks != n.tracks))
        .map(|(id, _)| *id)
        .chain(new.iter().filter(|(id, n)| !old.contains_key(id) && !n.tracks.is_empty()).map(|(id, _)| *id))
        .collect();
    if !changed.is_empty() {
        let table = pdb.table(PageType::PlaylistEntries).ok_or_else(cannot)?;
        let entries_of = |node: &Node| -> Vec<Vec<u8>> {
            node.tracks
                .iter()
                .enumerate()
                .map(|(i, &track)| rows::playlist_entry_row(u32::try_from(i + 1).unwrap_or(u32::MAX), track, node.id))
                .collect()
        };
        let mut entry_rows = Vec::new();
        let mut emitted = BTreeSet::new();
        for row in pdb.rows(table) {
            let playlist = pdb.u4_at(row, 8);
            if !changed.contains(&playlist) {
                entry_rows.push(next_row(bytes, row.offset, 12).ok_or_else(cannot)?);
            } else if emitted.insert(playlist) {
                if let Some(node) = new.get(&playlist) {
                    entry_rows.extend(entries_of(node));
                }
            }
        }
        for id in &changed {
            if !emitted.contains(id) {
                if let Some(node) = new.get(id) {
                    entry_rows.extend(entries_of(node));
                }
            }
        }
        // `next` may have moved the tree's pages but not the entries'.
        next = rbl_pdb::build::replace_table(&next, PLAYLIST_ENTRIES, &entry_rows).ok_or_else(cannot)?;
    }

    let (written, _) = read_pdb(&next)?;
    check_written(&written, after)?;
    // Nothing but the two playlist tables may have moved.
    let census = |b: &[u8]| -> Result<BTreeMap<String, usize>> {
        let mut c = rbl_pdb::Pdb::parse(b).map_err(unreadable)?.census();
        c.remove(&PageType::PlaylistTree.name());
        c.remove(&PageType::PlaylistEntries.name());
        Ok(c)
    };
    if census(&next)? != census(bytes)? {
        return Err(cannot());
    }
    Ok(next)
}

/// `export.pdb`'s table types for the playlist tree and its entries.
const PLAYLIST_TREE: u32 = 7;
const PLAYLIST_ENTRIES: u32 = 8;

fn next_row(bytes: &[u8], offset: usize, len: usize) -> Option<Vec<u8>> {
    bytes.get(offset..offset + len).map(<[u8]>::to_vec)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    /// A stick as #334's: audio kept outside `Contents`, under names whose
    /// case differs from how the library spells them.
    fn stick_with_music() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("Music").join("140 Club VI");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("03-von_d-thl-z0ne.mp3"), b"mp3").unwrap();
        root
    }

    #[test]
    fn a_library_path_finds_its_file_whatever_the_case_it_is_spelled_in() {
        let root = stick_with_music();
        let mut files = StickFiles::new(root.path());
        let found = files.on_disk(&["MUSIC", "140 club vi", "03-Von_D-Thl-z0ne.mp3"]).unwrap();
        assert_eq!(found, root.path().join("Music/140 Club VI/03-von_d-thl-z0ne.mp3"), "the names on disk");
        // `locate` stats the spelling first, so on a case-insensitive disk it
        // keeps it; either way the file it names is the one there.
        assert!(files.locate("/MUSIC/140 club vi/03-Von_D-Thl-z0ne.mp3").is_file());
        assert!(files.locate("\\Music\\140 Club VI\\03-von_d-thl-z0ne.mp3").is_file());
        assert_eq!(files.locate("/Music/140 Club VI/03-von_d-thl-z0ne.mp3"), root.path().join("Music/140 Club VI/03-von_d-thl-z0ne.mp3"));
    }

    #[test]
    fn a_path_with_no_file_or_two_candidates_is_not_guessed() {
        let root = stick_with_music();
        let mut files = StickFiles::new(root.path());
        assert_eq!(files.locate("/Music/gone.mp3"), root.path().join("Music/gone.mp3"));
        assert_eq!(files.on_disk(&["Music", "gone.mp3"]), None);
        // On a case-sensitive disk two files can answer to one spelling;
        // neither is guessed at.
        std::fs::write(root.path().join("Music/Twin.mp3"), b"1").unwrap();
        std::fs::write(root.path().join("Music/twin.mp3"), b"2").unwrap();
        if std::fs::read_dir(root.path().join("Music")).unwrap().count() == 3 {
            assert_eq!(StickFiles::new(root.path()).on_disk(&["Music", "TWIN.mp3"]), None);
        }
    }

    #[test]
    fn unicode_normalisation_is_no_difference_either() {
        let root = stick_with_music();
        // NFD on disk, NFC in the library.
        std::fs::write(root.path().join("Music/Cafe\u{301}.mp3"), b"mp3").unwrap();
        let found = StickFiles::new(root.path()).on_disk(&["music", "Caf\u{e9}.mp3"]).unwrap();
        assert!(found.is_file());
    }

    fn node(id: u32, parent: u32, name: &str, folder: bool, sequence: u32, tracks: &[u32]) -> Node {
        Node { id, parent, name: name.into(), folder, sequence, tracks: tracks.to_vec() }
    }

    fn library() -> Vec<Node> {
        vec![
            node(1, 0, "Now Playing Test", false, 2, &[1, 2, 3, 4]),
            node(2, 0, "Melodic Vox", false, 1, &[5, 6]),
            node(3, 0, "NP3-TEST-MP3", false, 0, &[]),
            node(4, 0, "Sets", true, 3, &[]),
            node(5, 4, "Friday", false, 1, &[1]),
        ]
    }

    fn tracks() -> BTreeSet<u32> {
        (1..=6).collect()
    }

    #[test]
    fn a_new_playlist_takes_the_next_id_and_the_top_of_its_parent() {
        let (after, applied) = plan(&library(), &tracks(), &Edit::Create { parent: 0, name: " New playlist ".into(), folder: false }).unwrap();
        assert_eq!(applied, Applied { id: 6, changed: 1 });
        assert_eq!(after.last().unwrap(), &node(6, 0, "New playlist", false, 0, &[]));
        // Every sibling moves down one; the folder's child does not.
        let sequences: Vec<(u32, u32)> = after.iter().map(|n| (n.id, n.sequence)).collect();
        assert_eq!(sequences, vec![(1, 3), (2, 2), (3, 1), (4, 4), (5, 1), (6, 0)]);
        let (after, _) = plan(&library(), &tracks(), &Edit::Create { parent: 4, name: "Saturday".into(), folder: true }).unwrap();
        assert_eq!(after.last().unwrap(), &node(6, 4, "Saturday", true, 0, &[]));
        assert_eq!(after.iter().find(|n| n.id == 5).unwrap().sequence, 2);
    }

    /// What rekordbox 7.2.14 wrote to a fixture stick for each edit made in
    /// its Devices tree [OBS Winrig 2026-10-08, `parity/issue-186/
    /// rig-stick-0-connected` to `rig-stick-9`], replayed here from the same
    /// starting rows.
    #[test]
    fn rekordboxs_own_device_edits_come_out_the_same() {
        let shape = |nodes: &[Node]| -> Vec<(u32, u32, u32, String, Vec<u32>)> {
            let mut out: Vec<_> = nodes.iter().map(|n| (n.id, n.parent, n.sequence, n.name.clone(), n.tracks.clone())).collect();
            out.sort();
            out
        };
        let row = |id: u32, parent: u32, sequence: u32, name: &str, tracks: &[u32]| (id, parent, sequence, name.to_owned(), tracks.to_vec());
        let tracks: BTreeSet<u32> = (1..=4).collect();
        let step = |nodes: &[Node], edit: Edit| plan(nodes, &tracks, &edit).unwrap().0;

        // Device Library, as `export.pdb` held it once rekordbox had read it.
        let start = vec![
            node(1, 0, "Folder A", true, 1, &[]),
            node(2, 1, "Inside A", false, 2, &[1, 2]),
            node(3, 0, "Top List", false, 3, &[3, 4, 1]),
        ];
        // Create New Playlist, then typed over: rig-stick-1-created.
        let created = step(&start, Edit::Create { parent: 0, name: "Untitled Playlist".into(), folder: false });
        let created = step(&created, Edit::Rename { id: 4, name: "RB New".into() });
        assert_eq!(shape(&created), vec![
            row(1, 0, 2, "Folder A", &[]), row(2, 1, 2, "Inside A", &[1, 2]), row(3, 0, 4, "Top List", &[3, 4, 1]), row(4, 0, 0, "RB New", &[]),
        ]);
        // Create New Folder, its name kept: rig-stick-2.
        let folder = step(&created, Edit::Create { parent: 0, name: "Untitled Folder".into(), folder: true });
        assert_eq!(shape(&folder), vec![
            row(1, 0, 3, "Folder A", &[]), row(2, 1, 2, "Inside A", &[1, 2]), row(3, 0, 5, "Top List", &[3, 4, 1]),
            row(4, 0, 1, "RB New", &[]), row(5, 0, 0, "Untitled Folder", &[]),
        ]);
        // Add To Playlist > RB New, then Remove from Playlist in Top List,
        // then the rename: rig-stick-4, -6 and -7.
        let added = step(&folder, Edit::Add { playlist: 4, tracks: vec![3], duplicates: false });
        let removed = step(&added, Edit::Remove { playlist: 3, tracks: vec![4] });
        let renamed = step(&removed, Edit::Rename { id: 3, name: "Top Renamed".into() });
        assert_eq!(shape(&renamed), vec![
            row(1, 0, 3, "Folder A", &[]), row(2, 1, 2, "Inside A", &[1, 2]), row(3, 0, 5, "Top Renamed", &[3, 1]),
            row(4, 0, 1, "RB New", &[3]), row(5, 0, 0, "Untitled Folder", &[]),
        ]);
        // Delete Playlist on RB New: rig-stick-8.
        let deleted = step(&renamed, Edit::Delete { id: 4 });
        assert_eq!(shape(&deleted), vec![
            row(1, 0, 1, "Folder A", &[]), row(2, 1, 2, "Inside A", &[1, 2]), row(3, 0, 2, "Top Renamed", &[3, 1]), row(5, 0, 0, "Untitled Folder", &[]),
        ]);

        // OneLibrary, from its own starting rows: rig-stick-3 and -9.
        let start = vec![
            node(1, 0, "Folder A", true, 0, &[]),
            node(2, 1, "Inside A", false, 1, &[1, 2]),
            node(3, 0, "Top List", false, 2, &[3, 4, 1]),
        ];
        let created = step(&start, Edit::Create { parent: 0, name: "Untitled Playlist".into(), folder: false });
        assert_eq!(shape(&created), vec![
            row(1, 0, 1, "Folder A", &[]), row(2, 1, 1, "Inside A", &[1, 2]), row(3, 0, 3, "Top List", &[3, 4, 1]), row(4, 0, 0, "Untitled Playlist", &[]),
        ]);
        let deleted = step(&created, Edit::Delete { id: 4 });
        assert_eq!(shape(&deleted), vec![
            row(1, 0, 0, "Folder A", &[]), row(2, 1, 1, "Inside A", &[1, 2]), row(3, 0, 1, "Top List", &[3, 4, 1]),
        ]);
    }

    /// rekordbox's answers to its duplicate question, replayed from the
    /// rows it started from [OBS rekordbox 7.2.14 for Windows, Winrig
    /// 2026-10-12, `parity/issue-186/rig-1-dl-skip` to `rig-4-one-add`;
    /// both libraries began as P186 `[1, 2]`, Q186 `[3]`].
    #[test]
    fn rekordboxs_add_and_skip_on_duplicates_come_out_the_same() {
        let tracks: BTreeSet<u32> = (1..=4).collect();
        let start = vec![node(1, 0, "P186", false, 0, &[1, 2]), node(2, 0, "Q186", false, 1, &[3])];
        let add = |nodes: &[Node], picked: &[u32], duplicates: bool| {
            plan(nodes, &tracks, &Edit::Add { playlist: 1, tracks: picked.to_vec(), duplicates }).unwrap()
        };
        let p186 = |nodes: &[Node]| nodes[0].tracks.clone();

        // Device Library: Track 2 and 3 picked, rekordbox asks, Skip.
        assert_eq!(Library { format: Format::DeviceLibrary, nodes: start.clone(), tracks: Vec::new() }.held(1, &[2, 3]), vec![2]);
        let (skipped, applied) = add(&start, &[2, 3], false);
        assert_eq!((p186(&skipped), applied.changed), (vec![1, 2, 3], 1));
        // Then Track 2, 3 and 4, and Add: every copy goes on the end.
        let (added, applied) = add(&skipped, &[2, 3, 4], true);
        assert_eq!((p186(&added), applied.changed), (vec![1, 2, 3, 2, 3, 4], 3));
        assert_eq!(added[1], start[1], "the other playlist is left alone");

        // OneLibrary: Skip on Track 2 and 3, then Add on Track 1 alone.
        let (skipped, _) = add(&start, &[2, 3], false);
        let (added, applied) = add(&skipped, &[1], true);
        assert_eq!((p186(&added), applied.changed), (vec![1, 2, 3, 1], 1));
        // Skip on a selection the playlist already holds writes nothing.
        assert_eq!(add(&skipped, &[1], false).1.changed, 0);
    }

    #[test]
    fn held_names_each_track_already_in_the_playlist_once() {
        let mut nodes = library();
        nodes[0].tracks = vec![1, 2, 1, 3];
        let library = Library { format: Format::OneLibrary, nodes, tracks: Vec::new() };
        assert_eq!(library.held(1, &[4, 3, 1, 1]), vec![3, 1]);
        assert_eq!(library.held(1, &[5, 6]), Vec::<u32>::new());
        assert_eq!(library.held(4, &[1]), Vec::<u32>::new(), "a folder holds no tracks");
        assert_eq!(library.held(77, &[1]), Vec::<u32>::new(), "a playlist no longer there");
    }

    #[test]
    fn creating_under_a_playlist_or_with_no_name_is_refused() {
        assert!(plan(&library(), &tracks(), &Edit::Create { parent: 1, name: "X".into(), folder: false }).is_err());
        assert!(plan(&library(), &tracks(), &Edit::Create { parent: 0, name: "  ".into(), folder: false }).is_err());
        assert!(plan(&library(), &tracks(), &Edit::Create { parent: 77, name: "X".into(), folder: false }).is_err());
    }

    #[test]
    fn deleting_a_folder_takes_everything_under_it() {
        let (after, applied) = plan(&library(), &tracks(), &Edit::Delete { id: 4 }).unwrap();
        assert_eq!(applied.changed, 2);
        assert!(after.iter().all(|n| n.id != 4 && n.id != 5));
        // What is left at the top level is numbered from 0 again.
        let sequences: Vec<(u32, u32)> = after.iter().map(|n| (n.id, n.sequence)).collect();
        assert_eq!(sequences, vec![(1, 2), (2, 1), (3, 0)]);
    }

    #[test]
    fn adding_appends_what_is_not_there_yet_and_removing_takes_every_entry() {
        let (after, applied) = plan(&library(), &tracks(), &Edit::Add { playlist: 2, tracks: vec![6, 1, 1, 3], duplicates: false }).unwrap();
        assert_eq!(applied.changed, 2);
        assert_eq!(after[1].tracks, vec![5, 6, 1, 3]);
        let mut nodes = library();
        nodes[0].tracks = vec![1, 2, 1, 3];
        let (after, applied) = plan(&nodes, &tracks(), &Edit::Remove { playlist: 1, tracks: vec![1] }).unwrap();
        assert_eq!(applied.changed, 2);
        assert_eq!(after[0].tracks, vec![2, 3]);
    }

    #[test]
    fn tracks_go_into_playlists_of_their_own_library_only() {
        assert!(plan(&library(), &tracks(), &Edit::Add { playlist: 4, tracks: vec![1], duplicates: false }).is_err(), "a folder");
        assert!(plan(&library(), &tracks(), &Edit::Add { playlist: 2, tracks: vec![99], duplicates: false }).is_err(), "a stranger");
    }

    #[test]
    fn an_unchanged_name_writes_nothing() {
        let (_, applied) = plan(&library(), &tracks(), &Edit::Rename { id: 2, name: "Melodic Vox".into() }).unwrap();
        assert_eq!(applied.changed, 0);
    }

    #[test]
    fn tree_order_is_depth_first_by_sequence() {
        let ordered: Vec<u32> = tree_order(library()).iter().map(|n| n.id).collect();
        assert_eq!(ordered, vec![3, 2, 1, 4, 5]);
    }
}
