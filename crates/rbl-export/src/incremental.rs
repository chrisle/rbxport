//! Revision receipts for selective sync. Missing caches never grant ownership.
use std::{collections::{BTreeMap, BTreeSet}, io::Read, path::{Path, PathBuf}};
use serde::{Deserialize, Serialize};
use crate::{Manifest, ManifestTrack, SourceTrack, SourcePlaylist, SourceMyTag, ExportOptions, Result};

/// Analysis bytes must be regenerated when an export transform changes.
/// Revision 6 completes default hot-cue RGB after revision 5 FLAC indexes.
/// Revision 7 indexes MP3s whose DAT carries the empty `PVBR` table (#1373).
pub const TRANSFORM_VERSION: u32 = 7;

/// What `export.pdb`'s rows hold. Part of the request, so a stick written
/// with an older layout is rebuilt on its next sync even when nothing else
/// changed, while its analysis files are still reused. 2: the date added in
/// track string slot 15 (#637). 3: zero-based `OneLibrary` My Tag positions
/// within each sibling group (#893). 4: current `OneLibrary` property version
/// and exported analysis flags; audio and analysis bytes are unchanged.
const PDB_LAYOUT: u32 = 4;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Metrics {
    pub audio_bytes_read: u64,
    pub analysis_bytes_read: u64,
    pub database_bytes_read: u64,
    pub metadata_lookups: u64,
    pub database_builds: u64,
    pub conversions: u64,
    pub probes: u64,
}

thread_local! {
    static METRICS: std::cell::RefCell<Metrics> = std::cell::RefCell::new(Metrics::default());
    static REVISIONS: std::cell::RefCell<Option<std::collections::HashMap<PathBuf, Option<FileRevision>>>> = const { std::cell::RefCell::new(None) };
}

pub(crate) struct Inspection(Option<std::collections::HashMap<PathBuf, Option<FileRevision>>>);
impl Inspection {
    pub fn new() -> Self {
        Self(REVISIONS.with(|r| r.replace(Some(std::collections::HashMap::new()))))
    }
}
impl Drop for Inspection {
    fn drop(&mut self) { REVISIONS.with(|r| { r.replace(self.0.take()); }); }
}
pub(crate) fn recheck() { REVISIONS.with(|r| { if let Some(map) = &mut *r.borrow_mut() { map.clear(); } }); }

pub fn reset_metrics() { METRICS.with(|m| *m.borrow_mut() = Metrics::default()); }
pub fn metrics() -> Metrics { METRICS.with(|m| m.borrow().clone()) }
pub(crate) fn count(build: bool, convert: bool, probe: bool) {
    METRICS.with(|m| { let mut m = m.borrow_mut(); m.database_builds += u64::from(build); m.conversions += u64::from(convert); m.probes += u64::from(probe); });
}
pub(crate) fn read_bytes(path: &Path, bytes: u64) {
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
    METRICS.with(|m| {
        let mut m = m.borrow_mut();
        match ext.as_str() {
            "dat" | "ext" | "2ex" if path.file_stem().is_some_and(|s| s == "ANLZ0000") => m.analysis_bytes_read += bytes,
            "mp3" | "wav" | "aif" | "aiff" | "flac" | "m4a" | "ogg" | "opus" | "source" => m.audio_bytes_read += bytes,
            "db" | "pdb" | "db-wal" | "db-shm" => m.database_bytes_read += bytes,
            _ => {},
        }
    });
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRevision {
    pub size: u64,
    pub modified: u128,
    /// Source change time catches replacements that restore the old mtime.
    pub changed: Option<i128>,
    pub identity: Option<(u64, u64)>,
}

pub fn revision(path: &Path) -> std::io::Result<Option<FileRevision>> {
    if let Some(revision) = REVISIONS.with(|r| r.borrow().as_ref().and_then(|map| map.get(path).cloned())) {
        return Ok(revision);
    }
    let revision = revision_fresh(path)?;
    REVISIONS.with(|r| { if let Some(map) = &mut *r.borrow_mut() { map.insert(path.to_owned(), revision.clone()); } });
    Ok(revision)
}

pub fn revision_fresh(path: &Path) -> std::io::Result<Option<FileRevision>> {
    METRICS.with(|m| m.borrow_mut().metadata_lookups += 1);
    let meta = match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => meta,
        Ok(_) => return Ok(None),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let modified = meta.modified()?.duration_since(std::time::UNIX_EPOCH)
        .map_err(std::io::Error::other)?.as_nanos();
    #[cfg(unix)]
    let (changed, identity) = {
        use std::os::unix::fs::MetadataExt;
        (Some(i128::from(meta.ctime()) * 1_000_000_000 + i128::from(meta.ctime_nsec())), Some((meta.dev(), meta.ino())))
    };
    #[cfg(not(unix))]
    let (changed, identity) = (None, None);
    Ok(Some(FileRevision { size: meta.len(), modified, changed, identity }))
}

/// Destination identity/change time is not stable across renames or remounts.
pub fn copy_revision(path: &Path) -> std::io::Result<Option<FileRevision>> {
    Ok(revision(path)?.map(|mut r| { r.changed = None; r.identity = None; r }))
}

pub fn copy_revision_fresh(path: &Path) -> std::io::Result<Option<FileRevision>> {
    Ok(revision_fresh(path)?.map(|mut r| { r.changed = None; r.identity = None; r }))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Generation {
    /// An epoch first admitted after a verified export to an empty device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_epoch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "crate::history_witness::deserialize_optional")]
    pub history_ordinal_rewrite: Option<crate::history_witness::OrdinalRewrite>,
    /// Exact ownership/profile for Cbm databases and their dependent assets.
    #[serde(default)]
    pub r1_files: BTreeMap<String, String>,
    #[serde(default)]
    pub structure: String,
    #[serde(default)]
    pub device_sources: BTreeMap<u32, SourceTrack>,
    #[serde(default)]
    pub kept_existing: usize,
    #[serde(default)]
    pub warnings: Vec<crate::ExportWarning>,
    /// Old readers discarded the entire source when a companion was malformed.
    #[serde(default)]
    pub source_analysis_recovery: bool,
    pub request: String,
    pub inputs: BTreeMap<String, Option<FileRevision>>,
    pub outputs: BTreeMap<String, Option<FileRevision>>,
    pub databases: BTreeMap<String, Option<String>>,
    pub analysis_recipes: BTreeMap<String, String>,
    /// Decoded cues published in each analysis file, including an empty cue list.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub analysis_cues: BTreeMap<String, Vec<u64>>,
    pub artwork_recipes: BTreeMap<String, String>,
    pub transform_version: u32,
}

impl Generation {
    pub(crate) fn needs_source_analysis_recovery(&self) -> bool {
        !self.source_analysis_recovery && self.warnings.iter().any(|warning| {
            matches!(warning.reason.as_str(), "analysis-kept" | "analysis-unavailable")
                && warning.detail.as_deref().is_some_and(|detail| detail.starts_with("Invalid analysis "))
        })
    }

    /// Whether every source a request reads is as this generation read it. The
    /// same request names the same sources, so a receipt it does not name is
    /// one a device edit kept from the sync before it
    /// (`reconcile::keep_library_record`).
    pub(crate) fn inputs_match(&self, now: &BTreeMap<String, Option<FileRevision>>) -> bool {
        now.iter().all(|(path, revision)| self.inputs.get(path) == Some(revision))
    }

    pub(crate) fn has_source_analysis_warning(&self, track_id: u64) -> bool {
        self.warnings.iter().any(|warning| warning.track_id == track_id && matches!(
            warning.reason.as_str(), "analysis-kept" | "analysis-unavailable" | "analysis-partial"
        ))
    }
}

pub fn digest(value: &impl Serialize) -> Result<String> {
    use std::io::Write;
    let mut hash = blake3::Hasher::new();
    {
        let mut writer = std::io::BufWriter::with_capacity(256 * 1024, &mut hash);
        serde_json::to_writer(&mut writer, value).map_err(std::io::Error::other)?;
        writer.flush()?;
    }
    Ok(hash.finalize().to_hex().to_string())
}

pub fn manifest_structure(manifest: &Manifest) -> Result<String> {
    let normal = digest(&(manifest.db_id, &manifest.tracks, &manifest.playlists, &manifest.loose, &manifest.baseline,
        manifest.generation.as_ref().map(|g| &g.device_sources)))?;
    let normal = match manifest.generation.as_ref().map(|g| &g.r1_files).filter(|files| !files.is_empty()) {
        Some(files) => digest(&("xdj-r1-v1", normal, files)),
        None => Ok(normal),
    }?;
    let normal = match manifest.generation.as_ref().map(|g| &g.analysis_cues).filter(|files| !files.is_empty()) {
        Some(files) => digest(&("usb-analysis-cues-v1", normal, files)),
        None => Ok(normal),
    }?;
    match manifest.generation.as_ref().and_then(|generation| generation.history_epoch.as_ref()) {
        Some(epoch) => digest(&("usb-history-epoch-v1", normal, epoch)),
        None => Ok(normal),
    }
}

pub fn request(tracks: &[SourceTrack], playlists: &[SourcePlaylist], tags: &[SourceMyTag], options: &ExportOptions<'_>) -> Result<String> {
    // Preserve current dev's OFF digest, including DB IDs and PDB layout.
    let normal = (tracks, playlists, tags, options.compatibility, options.keep_unlisted,
        format!("{:?}", options.sync), options.db_id_override, options.my_tag_master_db_id_override,
        format!("{:?}", options.defaults), TRANSFORM_VERSION, PDB_LAYOUT);
    if options.xdj_r1_support { digest(&("xdj-r1-v3", normal)) } else { digest(&normal) }
}

pub(crate) fn request_for_sources(tracks: &[SourceTrack], playlists: &[SourcePlaylist], tags: &[SourceMyTag], options: &ExportOptions<'_>, source_revisions: &BTreeMap<String, Option<FileRevision>>) -> Result<String> {
    let request = request(tracks, playlists, tags, options)?;
    // Rebuild older catalog receipts when the collection size differs from
    // the copied bytes, including earlier recopies. Audio receipts still govern file reuse.
    let size_differs = tracks.iter().any(|track| {
        track.file_size != 0 && !track.source_unavailable
            && source_revisions.get(track.source_path.to_string_lossy().as_ref())
                .and_then(Option::as_ref).is_some_and(|revision| revision.size != track.file_size)
    });
    if size_differs { digest(&("catalog-source-size-v2", request)) } else { Ok(request) }
}

/// Whether a collection path is a canonical Spotify track URI.
pub fn is_spotify_track_uri(path: &str) -> bool {
    path.strip_prefix("spotify:track:")
        .is_some_and(|id| id.len() == 22 && id.bytes().all(|byte| byte.is_ascii_alphanumeric()))
}

/// Windows rejects a Spotify track URI stored in `FolderPath` as an invalid
/// filesystem name. Treat that specific source as unavailable after preflight.
pub(super) fn unavailable_spotify_audio(path: &Path, error: &std::io::Error) -> bool {
    unavailable_spotify_audio_on(cfg!(windows), path, error)
}

/// [`unavailable_spotify_audio`] with the platform stated, so the rule can be
/// tested on any host.
pub(super) fn unavailable_spotify_audio_on(windows: bool, path: &Path, error: &std::io::Error) -> bool {
    const ERROR_INVALID_NAME: i32 = 123;
    windows
        && error.raw_os_error() == Some(ERROR_INVALID_NAME)
        && path.to_str().is_some_and(is_spotify_track_uri)
}

pub fn inputs(tracks: &[SourceTrack]) -> std::io::Result<BTreeMap<String, Option<FileRevision>>> {
    let mut out = BTreeMap::new();
    // Analyse asset paths first so a missing virtual audio source cannot
    // suppress an error on an analysis or artwork path with the same text.
    for track in tracks {
        for path in asset_paths(track) {
            if let std::collections::btree_map::Entry::Vacant(entry) =
                out.entry(path.to_string_lossy().into_owned())
            {
                entry.insert(revision(&path)?);
            }
        }
    }
    for track in tracks {
        let path = &track.source_path;
        if let std::collections::btree_map::Entry::Vacant(entry) =
            out.entry(path.to_string_lossy().into_owned())
        {
            let stamp = match revision(path) {
                Err(error) if unavailable_spotify_audio(path, &error) => None,
                result => result?,
            };
            entry.insert(stamp);
        }
    }
    Ok(out)
}

/// The caller supplies the exact primary DAT. Only companion extensions
/// are derived; loading and every source receipt must describe the same files.
pub(crate) fn analysis_paths(base: &Path) -> [(&'static str, PathBuf); 3] {
    [("DAT", base.to_owned()), ("EXT", base.with_extension("EXT")), ("2EX", base.with_extension("2EX"))]
}

fn asset_paths(track: &SourceTrack) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(base) = &track.analysis_source {
        paths.extend(analysis_paths(base).map(|(_, path)| path));
    }
    if let Some(image) = &track.artwork {
        paths.push(image.clone());
        paths.push(image.with_file_name("artwork_s.jpg"));
        paths.push(image.with_file_name("artwork_m.jpg"));
    }
    paths
}

pub fn databases(root: &Path) -> Result<BTreeMap<String, Option<String>>> {
    databases_at(root, crate::export_root_name(root)?)
}

pub(crate) fn databases_at(root: &Path, name: &str) -> Result<BTreeMap<String, Option<String>>> {
    database_signatures(root, name, true)
}

fn database_signatures(root: &Path, name: &str, include_wal_index: bool) -> Result<BTreeMap<String, Option<String>>> {
    let paths = ["export.pdb", "exportExt.pdb", "exportLibrary.db", "exportLibrary.db-wal", "exportLibrary.db-shm"];
    let mut out = BTreeMap::new();
    for path in paths {
        if !include_wal_index && path.ends_with("-shm") { continue; }
        let relative = format!("{name}/rekordbox/{path}");
        out.insert(relative.clone(), content_digest(&root.join(relative))?);
    }
    // A rollback writer can create a journal before the database changes.
    // These optional images are part of the external-writer guard when present.
    // Absent files keep existing generation receipts compatible.
    // SQLite's regenerable SHM and an empty WAL carry no database state.
    for file in [crate::catalogs::ONE_ROLLBACK_JOURNAL, "exportSyncCore.db", "exportSyncCore.db-wal", crate::catalogs::CORE_ROLLBACK_JOURNAL] {
        let relative = format!("{name}/rekordbox/{file}");
        let digest = content_digest(&crate::checked_under(root, &relative)?)?;
        if let Some(hash) = digest.filter(|hash| !file.ends_with("-wal") || hash != blake3::hash(&[]).to_hex().as_str()) {
            out.insert(relative, Some(hash));
        }
    }
    for family_root in ["PIONEER", ".PIONEER"] {
        for file in crate::cbm::FILES {
            let relative = format!("{family_root}/DBH/{file}");
            if let Some(hash) = content_digest(&root.join(&relative))? {
                out.insert(relative, Some(hash));
            }
        }
    }
    for path in crate::sync_record::FILES {
        let relative = path.replacen("PIONEER/", &format!("{name}/"), 1);
        out.insert(relative.clone(), content_digest(&root.join(relative))?);
    }
    for path in crate::MY_SETTINGS_FILES.iter().copied().chain(["DEVSETTING.DAT"]) {
        let relative = format!("{name}/{path}");
        out.insert(relative.clone(), content_digest(&root.join(relative))?);
    }
    Ok(out)
}

/// Catalog writers can checkpoint an observed WAL, and readers can rebuild
/// its index. Compare committed content while treating those cases separately.
pub(crate) fn normalize_publication_signatures(signatures: &mut BTreeMap<String, Option<String>>, one: &str) {
    signatures.remove(&format!("{one}-shm"));
    let empty = blake3::hash(&[]).to_hex();
    if let Some(wal) = signatures.get_mut(&format!("{one}-wal")) {
        if wal.as_deref() == Some(empty.as_str()) { *wal = None; }
    }
}

pub(crate) fn check_publication_catalogs(
    root: &Path, name: &str, preferred_root: Option<crate::ExportRoot>, initial: &BTreeMap<String, Option<String>>,
    expected_checkpoint: Option<&str>, cancelled: &dyn Fn() -> bool,
) -> Result<()> {
    let one = format!("{name}/rekordbox/exportLibrary.db");
    let mut current = database_signatures(root, name, false)?;
    normalize_publication_signatures(&mut current, &one);
    let wal = format!("{one}-wal");
    let outside_one_library = |(path, _): &(&String, &Option<String>)| path.as_str() != one && path.as_str() != wal;
    let same_after_checkpoint = || -> Option<bool> {
        let expected = expected_checkpoint?;
        let observed_main = current.get(&one)?.as_ref()?;
        let observed_wal = current.get(&wal)?;
        if observed_wal.is_some() && (initial.get(&wal) != Some(observed_wal)
            || initial.get(&one).and_then(Option::as_ref) == Some(observed_main))
        {
            return None;
        }
        let equivalent = observed_main == expected || (observed_wal.is_some()
            && checkpointed_digest(root, &one, &wal, &current, cancelled).as_deref() == Some(expected));
        Some(equivalent && checkpoint_still_matches(root, &one, &wal, observed_main, observed_wal.as_deref()))
    };
    let unchanged = current == *initial || (current.iter().filter(outside_one_library)
        .eq(initial.iter().filter(outside_one_library)) && same_after_checkpoint() == Some(true));
    if cancelled() { return Err(crate::ExportError::Cancelled); }
    if unchanged && crate::export_root_name_with(root, preferred_root)? == name { return Ok(()); }
    tracing::warn!(input_role = "databases", "USB sync input changed");
    Err(crate::ExportError::Conflict("The device changed during sync. Close other writers and retry.".into()))
}

pub(crate) fn generation_matches(previous: Option<&Manifest>, databases: &BTreeMap<String, Option<String>>) -> bool {
    previous.and_then(|manifest| manifest.generation.as_ref()).is_some_and(|generation| {
        generation.transform_version == TRANSFORM_VERSION && &generation.databases == databases
    })
}

pub(crate) fn pre_sync_core(databases: &BTreeMap<String, Option<String>>) -> bool {
    !databases.keys().any(|path| path.contains("/rekordbox/exportSyncCore.db"))
}

pub fn content_digest(path: &Path) -> std::io::Result<Option<String>> {
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let before = revision_fresh(path)?;
    let mut hash = blake3::Hasher::new();
    let mut buffer = vec![0; 256 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 { break; }
        hash.update(&buffer[..count]);
        read_bytes(path, count as u64);
    }
    if revision_fresh(path)? != before { return Err(std::io::Error::other("File changed while it was being checked")); }
    Ok(Some(hash.finalize().to_hex().to_string()))
}

/// Predict the exact main file after SQLite checkpoints an already-observed
/// WAL. Checkpoint only a private copy and trust neither input unless its
/// bytes agree with the initial signatures. Failure leaves the normal
/// conflict check in effect.
pub fn checkpointed_digest(
    root: &Path, database: &str, wal: &str, signatures: &BTreeMap<String, Option<String>>,
    cancelled: &dyn Fn() -> bool,
) -> Option<String> {
    let wal_digest = signatures.get(wal)?.as_ref()?;
    if wal_digest.as_str() == blake3::hash(&[]).to_hex().as_str() {
        return None;
    }
    let temporary = tempfile::tempdir().ok()?;
    let copy = temporary.path().join("exportLibrary.db");
    for (source, target) in [(database, copy.clone()), (wal, copy.with_extension("db-wal"))] {
        let expected = signatures.get(source)?.as_ref()?;
        crate::copy_staged_observed(&root.join(source), &target, &mut |_, _| !cancelled()).ok()?;
        if content_digest(&target).ok()?.as_ref() != Some(expected) {
            return None;
        }
    }
    rbl_onelibrary::playlists::checkpoint_copy(&copy).ok()?;
    content_digest(&copy).ok()?
}

/// The first digest scan reads the main file before its WAL. Recheck on the
/// live paths so a commit checkpointed between those reads cannot be
/// mistaken for the projected checkpoint.
pub fn checkpoint_still_matches(
    root: &Path, database: &str, wal: &str, expected: &str, retained_wal: Option<&str>,
) -> bool {
    checkpoint_still_matches_with(&root.join(database), &root.join(wal), expected, retained_wal, content_digest)
}

fn checkpoint_still_matches_with(
    database: &Path, wal: &Path, expected: &str, retained_wal: Option<&str>,
    digest: impl Fn(&Path) -> std::io::Result<Option<String>>,
) -> bool {
    let Ok(Some(revision)) = revision_fresh(database) else { return false };
    let main_matches = || digest(database).is_ok_and(|actual| actual.as_deref() == Some(expected));
    let main_stable = || revision_fresh(database).is_ok_and(|after| after.as_ref() == Some(&revision));
    if let Some(expected_wal) = retained_wal {
        let Ok(Some(revision)) = revision_fresh(wal) else { return false };
        return digest(wal).is_ok_and(|actual| actual.as_deref() == Some(expected_wal))
            && main_matches()
            && revision_fresh(wal).is_ok_and(|after| after.as_ref() == Some(&revision))
            && main_stable();
    }
    let no_wal = || match std::fs::metadata(wal) {
        Ok(metadata) => metadata.is_file() && metadata.len() == 0,
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    };
    no_wal() && main_matches() && no_wal() && main_stable()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod checkpoint_tests {
    use super::*;

    #[test]
    fn retained_checkpoint_rejects_either_file_changing_after_its_digest() {
        let root = tempfile::tempdir().unwrap();
        let database = root.path().join("exportLibrary.db");
        let wal = database.with_extension("db-wal");
        for path in [&database, &wal] {
            std::fs::write(&database, b"projected database").unwrap();
            std::fs::write(&wal, b"initial WAL").unwrap();
            let main_digest = content_digest(&database).unwrap().unwrap();
            let wal_digest = content_digest(&wal).unwrap().unwrap();
            let check = |digest| checkpoint_still_matches_with(&database, &wal, &main_digest, Some(&wal_digest), digest);
            assert!(check(content_digest));
            assert!(!checkpoint_still_matches_with(&database, &wal, &main_digest, Some(&wal_digest), |reading| {
                let observed = content_digest(reading)?;
                if reading == database {
                    std::fs::write(path, b"changed after hashing")?;
                }
                Ok(observed)
            }));
        }
    }
}

pub fn output_paths(tracks: &[ManifestTrack]) -> BTreeSet<String> {
    let mut paths = BTreeSet::new();
    for track in tracks {
        paths.insert(track.audio.trim_start_matches('/').to_owned());
        if !track.anlz_dir.is_empty() {
            for ext in ["DAT", "EXT", "2EX"] {
                paths.insert(format!("{}/ANLZ0000.{ext}", track.anlz_dir.trim_start_matches('/')));
            }
        }
        if !track.artwork.is_empty() {
            for (path, _) in crate::artwork_names(crate::artwork_id_from_path(&track.artwork)) {
                let root = track.artwork.split('/').find(|s| !s.is_empty()).unwrap_or("PIONEER");
                paths.insert(path.trim_start_matches('/').replacen("PIONEER/", &format!("{root}/"), 1));
            }
        }
    }
    paths
}

pub fn output_revisions(root: &Path, tracks: &[ManifestTrack]) -> std::io::Result<BTreeMap<String, Option<FileRevision>>> {
    output_paths(tracks).into_iter().map(|path| Ok((path.clone(), copy_revision(&root.join(path))?))).collect()
}

pub fn receipts_match(root: &Path, generation: &Generation) -> std::io::Result<bool> {
    for (path, stamp) in &generation.outputs {
        if copy_revision(&crate::checked_under(root, path).map_err(std::io::Error::other)?)? != *stamp { return Ok(false); }
    }
    Ok(true)
}

pub fn trusted_paths(root: &Path, previous: Option<&Manifest>) -> std::io::Result<BTreeSet<String>> {
    let mut paths = BTreeSet::new();
    if let Some(g) = previous.and_then(|m| m.generation.as_ref()).filter(|g| g.transform_version == TRANSFORM_VERSION) {
        for (path, stamp) in &g.outputs {
            if stamp.is_some() && copy_revision(&crate::checked_under(root, path).map_err(std::io::Error::other)?)? == *stamp {
                paths.insert(path.clone());
            }
        }
    }
    Ok(paths)
}

pub fn analysis_recipe(track: &SourceTrack, audio: &str) -> Result<String> {
    analysis_recipe_with_revision(track, audio, &revision(&track.source_path)?)
}

pub fn analysis_recipe_with_revision(track: &SourceTrack, audio: &str, audio_revision: &Option<FileRevision>) -> Result<String> {
    let revisions = track.analysis_source.as_ref().map(|base| {
        analysis_paths(base).map(|(ext, path)| Ok((ext, revision(&path)?))).into_iter()
            .collect::<std::io::Result<Vec<_>>>()
    }).transpose()?;
    digest(&(audio, &track.cues, &track.analysis, &track.analysis_source, revisions, audio_revision, TRANSFORM_VERSION))
}

pub fn load_analysis(track: &SourceTrack) -> Result<Vec<(String, Vec<u8>)>> {
    load_analysis_with(track, |path| std::fs::read(path))
}

fn load_analysis_with(track: &SourceTrack, read: impl FnMut(&Path) -> std::io::Result<Vec<u8>>) -> Result<Vec<(String, Vec<u8>)>> {
    Ok(read_source_analysis(track, read, false)?.files)
}

#[derive(Default)]
pub(crate) struct SourceAnalysis {
    pub files: Vec<(String, Vec<u8>)>,
    malformed_companions: Vec<(&'static str, String)>,
}

impl SourceAnalysis {
    pub fn is_partial(&self) -> bool {
        !self.malformed_companions.is_empty()
    }

    pub fn fallback_has_all_extensions(&self, fallback: &[(String, Vec<u8>)]) -> bool {
        self.files.iter().map(|(ext, _)| ext.as_str())
            .chain(self.malformed_companions.iter().map(|(ext, _)| *ext))
            .all(|extension| fallback.iter().any(|(ext, _)| ext == extension))
    }

    pub fn diagnostic(&self) -> Option<String> {
        self.is_partial().then(|| self.malformed_companions.iter()
            .map(|(_, reason)| reason.as_str()).collect::<Vec<_>>().join("; "))
    }
}

/// A bad optional source companion must not hide the valid DAT or the other
/// companion. Retained USB analysis still uses the strict reader.
pub(crate) fn load_source_analysis(track: &SourceTrack) -> Result<SourceAnalysis> {
    let allow_partial = !track.device.as_ref().is_some_and(|device| device.preserve);
    read_source_analysis(track, |path| std::fs::read(path), allow_partial)
}

fn read_source_analysis(
    track: &SourceTrack,
    mut read: impl FnMut(&Path) -> std::io::Result<Vec<u8>>,
    allow_partial: bool,
) -> Result<SourceAnalysis> {
    let Some(base) = &track.analysis_source else {
        return Ok(SourceAnalysis { files: track.analysis.clone(), ..SourceAnalysis::default() });
    };
    let mut analysis = SourceAnalysis::default();
    for (ext, path) in analysis_paths(base) {
        match read(&path) {
            Ok(bytes) => {
                read_bytes(&path, bytes.len() as u64);
                match rbl_anlz::parse(&bytes) {
                    Ok(_) => analysis.files.push((ext.to_owned(), bytes)),
                    Err(e) if allow_partial && ext != "DAT" => {
                        analysis.malformed_companions.push((ext, format!("Invalid {ext} analysis: {e}")));
                    }
                    Err(e) => return Err(std::io::Error::other(format!("Invalid analysis {}: {e}", path.display())).into()),
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && ext != "DAT" => {},
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(analysis),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(analysis)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod primary_analysis_tests {
    use super::*;

    fn image() -> Vec<u8> {
        rbl_anlz::AnlzBuilder::new().path("/generated.wav")
            .waveform_preview(b"PWAV", &[9; 400])
            .waveform_preview(b"PWV2", &[5; 100])
            .finish()
    }

    #[test]
    fn primary_reader_preserves_the_stored_dat_spelling() {
        for ext in ["dat", "dAt"] {
            let base = PathBuf::from(format!("/fixture/ANLZ0000.{ext}"));
            let track = SourceTrack { analysis_source: Some(base.clone()), ..Default::default() };
            let bytes = image();
            let mut requested = Vec::new();
            let loaded = load_analysis_with(&track, |path| {
                requested.push(path.to_owned());
                if path == base { Ok(bytes.clone()) }
                else { Err(std::io::ErrorKind::NotFound.into()) }
            }).unwrap();
            assert_eq!(requested.first(), Some(&base), "the primary file is the exact supplied pathname");
            assert_eq!(loaded, [("DAT".to_owned(), bytes)]);
        }
    }

    #[test]
    fn uppercase_primary_and_optional_companions_keep_their_existing_reads() {
        let base = PathBuf::from("/fixture/ANLZ0000.DAT");
        let track = SourceTrack { analysis_source: Some(base.clone()), ..Default::default() };
        let bytes = image();
        let mut requested = Vec::new();
        let loaded = load_analysis_with(&track, |path| {
            requested.push(path.to_owned()); Ok(bytes.clone())
        }).unwrap();
        assert_eq!(requested, [base.clone(), base.with_extension("EXT"), base.with_extension("2EX")]);
        assert_eq!(loaded.len(), 3);
    }

    #[test]
    fn a_malformed_optional_file_does_not_hide_valid_blue_analysis() {
        let base = PathBuf::from("/fixture/ANLZ0000.DAT");
        let track = SourceTrack { analysis_source: Some(base.clone()), ..Default::default() };
        let dat = image();
        let ext = rbl_anlz::AnlzBuilder::new().waveform_scroll(b"PWV3", 1, &[0x65; 150]).finish();
        let two = rbl_anlz::AnlzBuilder::new().waveform_scroll(b"PWV7", 3, &[4; 450]).finish();
        let originals = [("DAT".to_owned(), dat), ("EXT".to_owned(), ext), ("2EX".to_owned(), two)];

        for bad_extension in ["EXT", "2EX"] {
            let read = |path: &Path| {
                let extension = path.extension().unwrap();
                if extension == bad_extension {
                    Ok(Vec::new())
                } else {
                    Ok(originals.iter().find(|(ext, _)| extension == ext.as_str()).unwrap().1.clone())
                }
            };
            assert!(load_analysis_with(&track, read).is_err(), "retained USB analysis stays strict");
            let source = read_source_analysis(&track, read, true).unwrap();
            assert!(source.is_partial());
            assert!(source.diagnostic().unwrap().contains(bad_extension));
            assert!(source.fallback_has_all_extensions(&originals));
            assert!(!source.fallback_has_all_extensions(&originals[..1]));
            assert_eq!(source.files, originals.iter().filter(|(ext, _)| ext != bad_extension).cloned().collect::<Vec<_>>());
        }
    }

    #[test]
    fn a_malformed_primary_or_optional_read_error_is_not_partial_analysis() {
        let base = PathBuf::from("/fixture/ANLZ0000.DAT");
        let track = SourceTrack { analysis_source: Some(base.clone()), ..Default::default() };
        assert!(read_source_analysis(&track, |_| Ok(Vec::new()), true).is_err());
        assert!(read_source_analysis(&track, |path| {
            if path == base { Ok(image()) }
            else { Err(std::io::ErrorKind::PermissionDenied.into()) }
        }, true).is_err());
    }

    #[test]
    fn a_missing_primary_does_not_substitute_a_differently_spelled_file() {
        let base = PathBuf::from("/fixture/ANLZ0000.dat");
        let other = base.with_extension("DAT");
        let track = SourceTrack { analysis_source: Some(base), ..Default::default() };
        let loaded = load_analysis_with(&track, |path| {
            if path == other { Ok(image()) }
            else { Err(std::io::ErrorKind::NotFound.into()) }
        }).unwrap();
        assert_eq!(loaded, []);
    }

    #[test]
    fn source_receipts_name_the_supplied_primary_file() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("ANLZ0000.dAt");
        std::fs::write(&base, image()).unwrap();
        let track = SourceTrack { analysis_source: Some(base.clone()), ..Default::default() };
        let recorded = inputs(&[track]).unwrap();
        assert!(recorded.get(&base.to_string_lossy().into_owned()).is_some_and(Option::is_some),
            "source changes must be tracked under the supplied primary pathname");
    }
}
