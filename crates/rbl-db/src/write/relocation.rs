//! Relocation shares one write path across picker, same-location and Auto.
//! `FileNameL` is deliberately absent from UPDATE. The next name search uses
//! that stored name even after a file-ID match found a renamed file.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use rbl_core::durable::{file_identity_at, FileIdentity};
use rusqlite::{params, types::Value, Connection, OptionalExtension, TransactionBehavior};

use super::{next_usn, set_counter, Changed, Writer};
use crate::track_path::{CLOUD_SHARED, DRIVE_EXEMPT, SERVICE_DROPBOX, SERVICE_GOOGLE_DRIVE};
use crate::{DbError, Result, StoredPath, TrackPaths};

/// Collection membership must preserve punctuation, separators and accents.
/// [OBS 7.2.11 macOS] isCollectionSong compares path strings ignoring case.
/// APFS/HFS also report different Unicode forms of the same name.
#[must_use]
pub fn relocation_path_key(path: &Path) -> String {
    let raw = path.to_string_lossy();
    if cfg!(windows) || super::has_drive_root(&raw) {
        raw.replace('\\', "/").to_lowercase()
    } else if cfg!(target_os = "macos") {
        use unicode_normalization::UnicodeNormalization;
        raw.nfc().collect::<String>().to_lowercase()
    } else {
        raw.into_owned()
    }
}

// Use metadata on Unix. On Windows, avoid opening placeholders for data,
// since that can trigger an unintended cloud download.
#[must_use]
pub fn relocation_identity(path: &Path) -> Option<FileIdentity> {
    if !path.is_absolute() {
        return None;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
            FILE_ATTRIBUTE_RECALL_ON_OPEN,
        };
        let meta = path.metadata().ok()?;
        if !meta.is_file()
            || meta.file_attributes()
                & (FILE_ATTRIBUTE_OFFLINE
                    | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
                    | FILE_ATTRIBUTE_RECALL_ON_OPEN)
                != 0
        {
            return None;
        }
    }
    file_identity_at(path).ok()
}

/// Retain the first owner and mark non-unique keys. In particular a track's
/// own previous spelling is not evidence that *another* track owns a path.
#[derive(Default)]
struct Owners {
    names: HashMap<String, String>,
    files: HashMap<FileIdentity, String>,
}

impl Owners {
    fn current(conn: &Connection, paths: &TrackPaths, ignore: &HashSet<&str>) -> Result<Self> {
        let mut owners = Self::default();
        let mut stmt = conn.prepare(
            "SELECT ID, FolderPath, OrgFolderPath, ContentLink, ServiceID, DeviceID
             FROM djmdContent WHERE rb_local_deleted = 0",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            if ignore.contains(id.as_str()) {
                continue;
            }
            let stored = StoredPath::from_row_at(row, 1)?;
            let local = paths.resolve(&stored);
            if !local.is_empty() {
                owners.reserve(&id, Path::new(&local));
            }
        }
        Ok(owners)
    }

    fn reserve(&mut self, id: &str, file: &Path) {
        let name = self
            .names
            .entry(relocation_path_key(file))
            .or_insert_with(|| id.to_owned());
        if name != id {
            name.clear();
        }
        if let Some(key) = relocation_identity(file) {
            let held = self.files.entry(key).or_insert_with(|| id.to_owned());
            if held != id {
                held.clear();
            }
        }
    }

    fn taken(&self, id: &str, file: &Path) -> bool {
        self.names
            .get(&relocation_path_key(file))
            .is_some_and(|owner| owner != id)
            || relocation_identity(file)
                .and_then(|key| self.files.get(&key))
                .is_some_and(|owner| owner != id)
    }
}

/// Preserve nullable fields exactly for Undo. The filename and device are
/// also compared to detect another edit before replaying history.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Link {
    pub(super) folder: Value,
    file_name: Value,
    pub(super) file_id: Value,
    original: Value,
    flags: Value,
    service: Value,
    device: Value,
    ext_info: Value,
}

fn text(v: &Value) -> String {
    match v {
        Value::Text(t) => t.clone(),
        Value::Integer(i) => i.to_string(),
        _ => String::new(),
    }
}

fn number(v: &Value) -> i64 {
    match v {
        Value::Integer(i) => *i,
        Value::Text(t) => t.parse().unwrap_or_default(),
        _ => 0,
    }
}

impl Link {
    fn stored(&self) -> StoredPath {
        StoredPath {
            folder_path: text(&self.folder),
            org_folder_path: text(&self.original),
            content_link: number(&self.flags),
            service_id: number(&self.service),
            device_id: text(&self.device),
        }
    }

    fn set_flags(&mut self, flags: i64) {
        if flags != number(&self.flags) {
            self.flags = Value::Integer(flags);
        }
    }
}

pub(super) fn link_of(conn: &Connection, content: &str) -> Result<Option<Link>> {
    Ok(conn.prepare_cached(
        "SELECT FolderPath, FileNameL, rb_file_id, OrgFolderPath, ContentLink, ServiceID, DeviceID, ExtInfo
         FROM djmdContent WHERE ID = ?1 AND rb_local_deleted = 0"
    )?.query_row([content], |r| Ok(Link {
        folder: r.get(0)?, file_name: r.get(1)?, file_id: r.get(2)?, original: r.get(3)?,
        flags: r.get(4)?, service: r.get(5)?, device: r.get(6)?, ext_info: r.get(7)?,
    })).optional()?)
}

/// [OBS 7.2.19 arm64] usn belongs to sync. Every link edit including
/// Undo/Redo advances the local counter and derives `rb_data_status` from `usn`.
pub(super) fn write_link(
    conn: &Connection,
    content: &str,
    previous: &Link,
    link: &Link,
    usn: i64,
    stamp: &str,
) -> Result<usize> {
    // An UPDATE OF trigger fires even when the old and new values match.
    // Ordinary repairs leave the provider columns out of the SET clause.
    let mut statement = String::from("UPDATE djmdContent SET FolderPath = ?1, rb_file_id = ?2");
    for (changed, assignment) in [
        (previous.original != link.original, ", OrgFolderPath = ?3"),
        (previous.flags != link.flags, ", ContentLink = ?4"),
        (previous.service != link.service, ", ServiceID = ?5"),
        (previous.device != link.device, ", DeviceID = ?6"),
        (previous.ext_info != link.ext_info, ", ExtInfo = ?7"),
    ] {
        if changed {
            statement.push_str(assignment);
        }
    }
    statement.push_str(
        ", rb_data_status = CASE WHEN COALESCE(usn, 0) != 0 THEN 257 ELSE 0 END,
         rb_local_usn = ?8, updated_at = ?9 WHERE ID = ?10 AND rb_local_deleted = 0",
    );
    Ok(conn.prepare_cached(&statement)?.execute(params![
        link.folder,
        link.file_id,
        link.original,
        link.flags,
        link.service,
        link.device,
        link.ext_info,
        usn,
        stamp,
        content
    ])?)
}

/// [OBS 7.2.11 arm64 modifyContentFilePath] When the two database
/// prefixes differ, only a *base-only* hit needs the exemption. Otherwise
/// the reader would point at a different file on the current drive.
/// [ASSUME] Same bit direction on Windows. No Windows writer capture yet.
fn local_link(link: &mut Link, paths: &TrackPaths, full: &str) {
    let mut folder = full.to_owned();
    if let Some(mapping) = paths.drive_mapping() {
        let mut flags = number(&link.flags) & !DRIVE_EXEMPT;
        if let std::borrow::Cow::Owned(stored) = mapping.store(full) {
            folder = stored;
        } else if mapping.apply(full) != full {
            flags |= DRIVE_EXEMPT;
        }
        link.set_flags(flags);
    }
    link.folder = Value::Text(rekordbox_folder_path(&folder));
}

/// A service path has a leading slash. Only the managed contents tree
/// omits /rekordbox. A sibling with the same name prefix is outside.
fn relative_path(root: &str, full: &str) -> Option<String> {
    let root = rekordbox_folder_path(root);
    let root = root.trim_end_matches('/');
    if root.is_empty() {
        return None;
    }
    let prefix = full.get(..root.len())?;
    if relocation_path_key(Path::new(prefix)) != relocation_path_key(Path::new(root)) {
        return None;
    }
    let suffix = full.get(root.len()..)?.strip_prefix('/')?;
    let suffix = if suffix
        .get(.."rekordbox/contents_".len())
        .is_some_and(|s| s.eq_ignore_ascii_case("rekordbox/contents_"))
    {
        &suffix["rekordbox/".len()..]
    } else {
        suffix
    };
    Some(format!("/{suffix}"))
}

fn spelling(path: &Path) -> Result<String> {
    let raw = path
        .to_str()
        .ok_or_else(|| DbError::WriteRefused("the selected path is not valid Unicode".into()))?;
    #[cfg(target_os = "macos")]
    {
        use unicode_normalization::UnicodeNormalization;
        let composed: String = raw.nfc().collect();
        if composed != raw
            && relocation_identity(path)
                .is_some_and(|id| relocation_identity(Path::new(&composed)) == Some(id))
        {
            return Ok(composed);
        }
    }
    Ok(rekordbox_folder_path(raw))
}

/// A local edit cannot establish a remote share. Only a configured service
/// folder and the corresponding library sync settings authorize a transition
/// of the *local* master row. This never invokes a provider API.
/// [OBS 7.2.11 arm64 updateSharedOnCloudState] The service, 0x400000,
/// effective and original paths change together. [ASSUME] Device ownership
/// must already be established to replace an original on this machine.
fn destination(before: &Link, paths: &TrackPaths, file: &Path) -> Result<Option<(Link, bool)>> {
    let full = spelling(file)?;
    let row = before.stored();
    let shared = row.content_link & CLOUD_SHARED != 0;
    if (shared && !matches!(row.service_id, SERVICE_DROPBOX | SERVICE_GOOGLE_DRIVE))
        || (!shared && row.service_id != 0)
    {
        return Ok(None);
    }
    if relocation_identity(file).is_none() {
        return Ok(None);
    }
    let mut after = before.clone();
    after.file_id = Value::Text(crate::file_id::column(file));
    let mut provider = None;
    let mut notice = false;
    for service in [SERVICE_DROPBOX, SERVICE_GOOGLE_DRIVE] {
        let Some(root) = paths.service_root(service) else {
            continue;
        };
        let Some(relative) = relative_path(root, &full) else {
            continue;
        };
        // A link in a provider directory must not claim an unrelated file
        // outside it. Nor can a text prefix alone establish a service root.
        if !Path::new(root).is_dir()
            || !file
                .canonicalize()?
                .starts_with(Path::new(root).canonicalize()?)
        {
            return Ok(None);
        }
        if service == SERVICE_GOOGLE_DRIVE
            && !relative.to_ascii_lowercase().starts_with("/contents_")
        {
            // Desktop-app files are not managed uploads. The operator must
            // upload them in rekordbox. We cannot verify a live login here.
            notice = paths.sync_enabled && paths.google_notice;
            if !shared || row.service_id != SERVICE_GOOGLE_DRIVE {
                break;
            }
        }
        if paths.configured_for_sync(service) || (shared && row.service_id == service) {
            provider = Some((service, relative));
        }
        break;
    }

    if let Some((service, relative)) = provider {
        let Some(device) = paths.device_id() else {
            return Ok(None);
        };
        let own = paths.is_own_device(&row);
        if !own && (!row.device_id.is_empty() || shared) {
            // Never rewrite another machine's original or change its service.
            if !shared || service != row.service_id {
                return Ok(None);
            }
        } else {
            after.device = Value::Text(device.to_owned());
            after.original = Value::Text(full);
        }
        after.service = Value::Integer(service);
        after.folder = Value::Text(relative);
        after.set_flags((row.content_link | CLOUD_SHARED) & !DRIVE_EXEMPT);
    } else if shared {
        if !paths.is_own_device(&row) {
            return Ok(None);
        }
        after.original = Value::Text(full.clone());
        if paths
            .service_root(row.service_id)
            .is_some_and(|root| Path::new(root).is_dir())
            && paths.configured_for_sync(row.service_id)
        {
            after.set_flags(row.content_link & !CLOUD_SHARED);
            after.service = Value::Integer(0);
            local_link(&mut after, paths, &full);
        }
        // Without a provider, repair only the proven local original. Keep
        // the remote path, service and share state intact. If that original
        // is not what the reader will actually use, decline the edit below.
    } else {
        local_link(&mut after, paths, &full);
    }
    // [OBS] updateSharedOnCloudState resets ClsInfo.Download. Preserve
    // unrelated JSON fields and refuse to rewrite malformed cloud metadata.
    let json = text(&before.ext_info);
    if after.service != before.service && !json.is_empty() {
        let Ok(mut info) = serde_json::from_str::<serde_json::Value>(&json) else {
            return Ok(None);
        };
        if let Some(cls) = info
            .get_mut("ClsInfo")
            .and_then(serde_json::Value::as_object_mut)
        {
            if cls.remove("Download").is_some() {
                after.ext_info = Value::Text(info.to_string());
            }
        }
    }
    let resolved = paths.resolve(&after.stored());
    if !relocation_identity(file)
        .is_some_and(|id| relocation_identity(Path::new(&resolved)) == Some(id))
    {
        return Ok(None);
    }
    Ok(Some((after, notice)))
}

/// One track's link to its audio file before and after a relocation, the
/// exact stored values of the affected fields.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct TrackLink {
    pub(super) content: String,
    pub(super) before: Link,
    pub(super) after: Link,
    /// The analysis files whose `PPTH` the run renamed with the file (#454);
    /// empty for a run that kept the file's name.
    pub(super) ppth: Vec<PpthEdit>,
}

/// One analysis file's `PPTH` before and after a manual Relocate that
/// changed the audio file's name.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct PpthEdit {
    file: PathBuf,
    before: String,
    after: String,
}

/// The last component of a stored path, in either separator.
fn base_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// `ppth` with its file name replaced by `name`, keeping whatever precedes
/// it (the share tree's `?/`, or nothing) as rekordbox left it.
fn renamed_ppth(ppth: &str, name: &str) -> String {
    match ppth.rfind(['/', '\\']) {
        Some(at) => format!("{}{name}", &ppth[..=at]),
        None => name.to_owned(),
    }
}

/// The `.DAT`, `.EXT` and `.2EX` of a track's analysis that exist and carry
/// a `PPTH`, each paired with the `PPTH` it gets for audio file `name`.
/// `.3EX` has no `PPTH` and is never touched.
fn ppth_plan(share_root: &Path, analysis: Option<&str>, name: &str) -> Result<Vec<PpthEdit>> {
    let mut edits = Vec::new();
    let Some(analysis) = analysis.filter(|a| !a.is_empty()) else {
        return Ok(edits);
    };
    let dat = rbl_anlz::resolve(share_root, analysis)
        .map_err(|e| DbError::WriteRefused(e.to_string()))?;
    if !dat.try_exists()? {
        return Ok(edits);
    }
    let root = share_root.canonicalize()?;
    for ext in ["DAT", "EXT", "2EX"] {
        let file = rbl_anlz::sibling(&dat, ext);
        if !file.try_exists()? {
            continue;
        }
        if !file.symlink_metadata()?.is_file() || !file.canonicalize()?.starts_with(&root) {
            return Err(DbError::WriteRefused(
                "unsafe analysis file location".into(),
            ));
        }
        let Some(before) = read_analysis(&file)?.path() else {
            continue;
        };
        let after = renamed_ppth(&before, name);
        if before != after {
            edits.push(PpthEdit {
                file,
                before,
                after,
            });
        }
    }
    Ok(edits)
}

fn read_analysis(file: &Path) -> Result<rbl_anlz::Anlz> {
    rbl_anlz::Anlz::read(file)
        .map_err(|e| DbError::WriteRefused(format!("{}: {e}", file.display())))
}

fn set_ppth(edit: &PpthEdit, undo: bool) -> Result<()> {
    let (was, want) = if undo {
        (&edit.after, &edit.before)
    } else {
        (&edit.before, &edit.after)
    };
    let anlz = read_analysis(&edit.file)?;
    if anlz.path().as_ref() != Some(was) {
        return Err(DbError::Conflict(
            "the analysis file now references another track".into(),
        ));
    }
    rbl_core::durable::write(&edit.file, &anlz.with_path(want))?;
    Ok(())
}

/// Publish only the changed tags. A sibling failure or SQL commit failure
/// restores the previously published tags in reverse order.
fn commit_with_analysis(
    tx: rusqlite::Transaction<'_>,
    edit: &TrackRelocation,
    undo: bool,
) -> Result<()> {
    let mut done = Vec::new();
    let result = (|| {
        for change in edit.links.iter().flat_map(|link| &link.ppth) {
            if let Err(error) = set_ppth(change, undo) {
                // A durable rename can succeed before its directory sync fails.
                let desired = if undo { &change.before } else { &change.after };
                if matches!(error, DbError::Io(_))
                    && read_analysis(&change.file)
                        .ok()
                        .and_then(|a| a.path())
                        .as_ref()
                        == Some(desired)
                {
                    done.push(change);
                }
                return Err(error);
            }
            done.push(change);
        }
        tx.commit()?;
        Ok(())
    })();
    if let Err(error) = result {
        let mut failed = None;
        for change in done.into_iter().rev() {
            if let Err(restore) = set_ppth(change, !undo) {
                failed = Some(restore);
            }
        }
        if let Some(restore) = failed {
            return Err(DbError::WriteRefused(format!(
                "{error}. Analysis rollback also failed: {restore}"
            )));
        }
        return Err(error);
    }
    Ok(())
}

/// A Windows path as rekordbox stores `FolderPath` (7.2.14 Windows, #454):
/// forward slashes and an uppercase drive letter, `C:/Users/…`. Anything
/// that does not start with a drive letter is returned as it is.
#[must_use]
pub fn rekordbox_folder_path(path: &str) -> String {
    let bytes = path.as_bytes();
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
    {
        format!(
            "{}{}",
            path[..1].to_ascii_uppercase(),
            path[1..].replace('\\', "/")
        )
    } else {
        path.to_owned()
    }
}

/// Every link one Relocate, Relocate by location or Auto Relocate run
/// changed, in the order written (#502). Undo puts them all back in one
/// transaction; the audio files are not touched either way.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TrackRelocation {
    pub(super) links: Vec<TrackLink>,
    pub(super) duplicates: Vec<PathBuf>,
    pub(super) unsupported: Vec<PathBuf>,
    pub(super) google_drive_notice: bool,
}

impl TrackRelocation {
    /// Destinations claimed by another row before the transaction began.
    #[must_use]
    pub fn duplicates(&self) -> &[PathBuf] {
        &self.duplicates
    }

    /// Destinations whose cloud or mapping state could not be safely repaired.
    #[must_use]
    pub fn unsupported(&self) -> &[PathBuf] {
        &self.unsupported
    }

    #[must_use]
    pub fn google_drive_notice(&self) -> bool {
        self.google_drive_notice
    }

    /// The run wrote nothing, or wrote back the links the tracks had.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.links.iter().all(|link| link.before == link.after)
    }

    /// How many tracks the run pointed somewhere.
    #[must_use]
    pub fn len(&self) -> usize {
        self.links.len()
    }

    /// The tracks the run relocated, in the order written.
    pub fn tracks(&self) -> impl Iterator<Item = &str> {
        self.links.iter().map(|link| link.content.as_str())
    }
}

impl Writer {
    /// Points a track at a different file.
    ///
    /// For a track whose audio has moved. Only the location changes — the
    /// analysis, cues and playlist memberships all key off the track's id and
    /// stay where they are. `rb_file_id` follows the file, as rekordbox's
    /// `modifyContentFilePath` sets it ([`crate::file_id`]): left at the old
    /// file's number, a later Auto Relocate could take another file that
    /// happens to have it.
    pub fn relocate(&mut self, content: &str, path: &Path) -> Result<Changed> {
        self.relocate_manual_with_undo(&[(content.to_owned(), path.to_path_buf())])
            .map(|(changed, _)| changed)
    }

    /// Picker and same-location repairs use the same writer as Auto.
    pub fn relocate_manual_with_undo(
        &mut self,
        moves: &[(String, PathBuf)],
    ) -> Result<(Changed, TrackRelocation)> {
        self.relocate_with_undo(moves)
    }

    /// Preserve the original filename and identity, with one history entry
    /// and one immediate transaction covering the entire accepted batch.
    pub fn relocate_with_undo(
        &mut self,
        moves: &[(String, PathBuf)],
    ) -> Result<(Changed, TrackRelocation)> {
        self.relocate_batch(moves, false, |_, _, _, _| true)
    }

    /// Recheck source and destination while holding the transaction. A
    /// restored source, deleted row or disappeared hit is skipped.
    pub fn relocate_missing_with_undo(
        &mut self,
        moves: &[(String, PathBuf)],
    ) -> Result<(Changed, TrackRelocation)> {
        self.relocate_missing_checked(moves, |_, _, _, _| true)
    }

    /// Compare each current source with the caller's scan snapshot inside
    /// the write transaction, including the device and provider fields.
    /// The final argument identifies the last accepted track so a match
    /// that relied on a rejected folder can be left for another search.
    pub fn relocate_missing_checked(
        &mut self,
        moves: &[(String, PathBuf)],
        include: impl FnMut(&str, &StoredPath, &str, Option<&str>) -> bool,
    ) -> Result<(Changed, TrackRelocation)> {
        self.relocate_batch(moves, true, include)
    }

    fn relocate_batch(
        &mut self,
        moves: &[(String, PathBuf)],
        missing_only: bool,
        mut include: impl FnMut(&str, &StoredPath, &str, Option<&str>) -> bool,
    ) -> Result<(Changed, TrackRelocation)> {
        if moves.is_empty() {
            return Ok((Changed::default(), TrackRelocation::default()));
        }
        for (_, path) in moves {
            if !path.is_absolute() || (!missing_only && !path.is_file()) {
                return Err(DbError::WriteRefused(format!(
                    "{} is not an absolute file path",
                    path.display()
                )));
            }
        }
        let paths = self.library.track_paths();
        self.prepare()?;
        let share_root = self.library.location().share_root.clone();
        let tx = self
            .library
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut owners = Owners::current(&tx, &paths, &HashSet::new())?;
        let mut relocation = TrackRelocation::default();
        let mut seen = HashSet::with_capacity(moves.len());
        let usn = next_usn(&tx)?;
        let stamp = rbl_core::time::now();
        let mut rows = 0;
        for (content, path) in moves {
            if !seen.insert(content.as_str()) {
                continue;
            }
            let Some(before) = link_of(&tx, content)? else {
                continue;
            };
            let source = before.stored();
            if missing_only {
                let ext = match &before.ext_info {
                    Value::Text(data) => data.as_bytes(),
                    Value::Blob(data) => data.as_slice(),
                    _ => &[],
                };
                if !paths.expects_local_file_now(&source, ext) {
                    continue;
                }
            }
            let old_path = paths.resolve(&source);
            let previous = relocation.links.last().map(|link| link.content.as_str());
            if !include(content, &source, &old_path, previous)
                || (missing_only && (!path.is_file() || Path::new(&old_path).is_file()))
            {
                continue;
            }
            if owners.taken(content, path) {
                relocation.duplicates.push(path.clone());
                continue;
            }
            let Some((after, notice)) = destination(&before, &paths, path)? else {
                relocation.unsupported.push(path.clone());
                continue;
            };
            if before == after {
                continue;
            }
            let new_name = spelling(path)?;
            let ppth = if base_name(&old_path) == base_name(&new_name) {
                Vec::new()
            } else {
                let analysis: Option<String> = tx.query_row(
                    "SELECT AnalysisDataPath FROM djmdContent WHERE ID = ?1",
                    [content],
                    |row| row.get(0),
                )?;
                ppth_plan(&share_root, analysis.as_deref(), base_name(&new_name))?
            };
            rows += write_link(&tx, content, &before, &after, usn, &stamp)?;
            // Verify actual persisted values through the same resolver that
            // populates the index, including any rules and cloud precedence.
            let reloaded = link_of(&tx, content)?.ok_or_else(|| {
                DbError::Conflict("the track disappeared during relocation".into())
            })?;
            if reloaded != after
                || !relocation_identity(path).is_some_and(|id| {
                    relocation_identity(Path::new(&paths.resolve(&reloaded.stored()))) == Some(id)
                })
            {
                return Err(DbError::Conflict(
                    "the repaired track no longer resolves to the selected file".into(),
                ));
            }
            owners.reserve(content, path);
            relocation.google_drive_notice |= notice;
            relocation.links.push(TrackLink {
                content: content.clone(),
                before,
                after,
                ppth,
            });
        }
        if rows == 0 {
            return Ok((Changed::default(), relocation));
        }
        set_counter(&tx, usn)?;
        commit_with_analysis(tx, &relocation, false)?;
        Ok((Changed { rows, usn }, relocation))
    }

    /// Puts back every link `edit` changed, in one transaction, last first.
    /// The old file need not be there: Undo restores where the library
    /// pointed, so a track whose old file is gone is missing again and can
    /// be relocated anew. Refused with [`DbError::Conflict`], writing
    /// nothing, as [`Self::relocation_conflict`] says.
    pub fn undo_relocation(&mut self, edit: &TrackRelocation) -> Result<Changed> {
        self.write_relocation(edit, true)
    }

    /// Points the tracks of `edit` at the files it chose again, under the
    /// same condition as [`Self::undo_relocation`] the other way round.
    pub fn redo_relocation(&mut self, edit: &TrackRelocation) -> Result<Changed> {
        self.write_relocation(edit, false)
    }

    /// Why Undo (`undo`) or Redo of `edit` would overwrite something written
    /// since outside the history, or `None` when it would not (#506): each
    /// track must still hold the link the history expects (the run's for
    /// Undo, the one it replaced for Redo), including its nullable fields,
    /// and no other track in the collection may have taken the
    /// file it would point at since, which would leave two tracks on one
    /// file.
    pub fn relocation_conflict(
        &self,
        edit: &TrackRelocation,
        undo: bool,
    ) -> Result<Option<String>> {
        relocation_conflict_in(
            self.library.connection(),
            &self.library.track_paths(),
            edit,
            undo,
        )
    }

    fn write_relocation(&mut self, edit: &TrackRelocation, undo: bool) -> Result<Changed> {
        let paths = self.library.track_paths();
        self.prepare()?;
        let tx = self
            .library
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(reason) = relocation_conflict_in(&tx, &paths, edit, undo)? {
            return Err(DbError::Conflict(reason));
        }
        let usn = next_usn(&tx)?;
        let stamp = rbl_core::time::now();
        let mut rows = 0;
        let ordered: Box<dyn Iterator<Item = &TrackLink>> = if undo {
            Box::new(edit.links.iter().rev())
        } else {
            Box::new(edit.links.iter())
        };
        for link in ordered {
            rows += write_link(
                &tx,
                &link.content,
                if undo { &link.after } else { &link.before },
                if undo { &link.before } else { &link.after },
                usn,
                &stamp,
            )?;
        }
        set_counter(&tx, usn)?;
        commit_with_analysis(tx, edit, undo)?;
        Ok(Changed { rows, usn })
    }
}

/// Recheck ownership under the transaction as a file may have been imported,
/// replaced, or linked under another name since the original operation.
fn relocation_conflict_in(
    conn: &Connection,
    paths: &TrackPaths,
    edit: &TrackRelocation,
    undo: bool,
) -> Result<Option<String>> {
    let several = edit.links.len() > 1;
    let ignore: HashSet<&str> = edit.tracks().collect();
    let mut owners = Owners::current(conn, paths, &ignore)?;
    for link in &edit.links {
        let (expected, target) = if undo {
            (&link.after, &link.before)
        } else {
            (&link.before, &link.after)
        };
        match link_of(conn, &link.content)? {
            None if several => {
                return Ok(Some(
                    "one of the tracks is no longer in the collection".into(),
                ))
            }
            None => return Ok(Some("the track is no longer in the collection".into())),
            Some(held) if &held != expected => {
                return Ok(Some(
                    if several {
                        "one of the tracks has been pointed at another file since"
                    } else {
                        "the track has been pointed at another file since"
                    }
                    .into(),
                ));
            }
            _ => {}
        }
        let local = paths.resolve(&target.stored());
        if local.is_empty() {
            continue;
        }
        if owners.taken(&link.content, Path::new(&local)) {
            return Ok(Some(
                "another track in the collection uses that file".into(),
            ));
        }
        if !undo {
            owners.reserve(&link.content, Path::new(&local));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DriveMapping;

    #[test]
    fn relocation_windows_drive_spelling_and_exemption_round_trip() {
        let paths = TrackPaths::new(DriveMapping::new("x:/", "E:/"), None, None);
        let mut link = Link {
            folder: Value::Null,
            file_name: Value::Null,
            file_id: Value::Null,
            original: Value::Null,
            flags: Value::Integer(512),
            service: Value::Null,
            device: Value::Null,
            ext_info: Value::Null,
        };
        for (local, stored, bits) in [
            (r"x:\A.mp3", "X:/A.mp3", 512 | DRIVE_EXEMPT),
            (r"e:\A.mp3", "X:/A.mp3", 512),
            (r"x:\B.mp3", "X:/B.mp3", 512 | DRIVE_EXEMPT),
            (r"d:\B.mp3", "D:/B.mp3", 512),
        ] {
            let local = rekordbox_folder_path(local);
            local_link(&mut link, &paths, &local);
            let row = link.stored();
            assert_eq!(row.content_link, bits);
            assert_eq!(row.folder_path, stored);
            assert_eq!(paths.resolve(&row), local);
        }
    }
}
