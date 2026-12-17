//! Local backups of a player library, including the analysis and artwork.
//! [UNKNOWN] The archive format used by rekordbox. This is an RBXport archive.
use super::{backup, inspect, CatalogBackup, CatalogState, FILES};
use crate::{incremental, snapshot, ExportError, Manifest, Result, MY_SETTINGS_FILES};
use rbl_core::durable::{self, Publication, VolumeIdentity};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Component, Path, PathBuf},
};

const LATEST: &str = "latest";
const RECEIPT: &str = "device-library.json";
const RESTORE: &str = ".device-library-restore.json";
const ASSET_DIRS: &[&str] = &["USBANLZ", "Artwork", "DBH"];
type Images = BTreeMap<String, Option<String>>;

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Audio {
    digest: String,
    source: Option<PathBuf>,
}

/// A verified local library backup. Audio stays outside the archive.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceLibraryBackup {
    pub device_name: String,
    pub file_system: String,
    pub volume_id: String,
    pub created_unix_seconds: u64,
    catalog: String,
    assets: Images,
    audio: BTreeMap<String, Audio>,
}

fn conflict(message: &str) -> ExportError {
    ExportError::Conflict(message.into())
}

fn changed() -> ExportError {
    conflict("The device library changed during the backup. Close other writers and try again.")
}

fn named(prefix: &str, name: &str) -> bool {
    name.starts_with(prefix)
        && name.len() > prefix.len()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn plain_path(root: &Path, relative: &str) -> Result<PathBuf> {
    let path = root.join(relative);
    let mut current = root.to_path_buf();
    if relative.is_empty() || relative.contains('\\') {
        return Err(conflict(
            "The device library contains an invalid file path.",
        ));
    }
    for part in Path::new(relative).components() {
        let Component::Normal(part) = part else {
            return Err(conflict(
                "The device library contains an invalid file path.",
            ));
        };
        current.push(part);
        match current.symlink_metadata() {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(conflict("The device library references a symbolic link."))
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(path)
}

fn assets(root: &Path, name: &str) -> Result<Images> {
    let mut paths = Images::new();
    for file in MY_SETTINGS_FILES.into_iter().chain(["DEVSETTING.DAT"]) {
        let relative = format!("{name}/{file}");
        let digest = incremental::content_digest(&plain_path(root, &relative)?)?;
        paths.insert(relative, digest);
    }
    let mut pending: Vec<_> = ASSET_DIRS
        .iter()
        .map(|dir| format!("{name}/{dir}"))
        .collect();
    while let Some(relative) = pending.pop() {
        let path = plain_path(root, &relative)?;
        let files = match fs::read_dir(&path) {
            Ok(files) => files,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        for entry in files {
            let entry = entry?;
            let name = entry.file_name().into_string().map_err(|_| {
                conflict("The device metadata contains a file name that cannot be recorded.")
            })?;
            if name.starts_with("._") || name == ".DS_Store" {
                continue;
            }
            let relative = format!("{relative}/{name}");
            let kind = entry.file_type()?;
            if kind.is_dir() {
                pending.push(relative);
            } else if kind.is_file() {
                let digest = incremental::content_digest(&plain_path(root, &relative)?)?
                    .ok_or_else(changed)?;
                paths.insert(relative, Some(digest));
            } else {
                return Err(conflict(
                    "The device metadata contains a link or special file.",
                ));
            }
        }
    }
    Ok(paths)
}

fn audio_paths(catalog: &Path, name: &str) -> Result<BTreeSet<String>> {
    let snapshot = snapshot::Snapshot::read_at(catalog, name)?;
    let paths: BTreeSet<_> = snapshot
        .legacy
        .iter()
        .chain(&snapshot.one)
        .flat_map(|library| &library.tracks)
        .map(|track| track.path.trim_start_matches('/').to_owned())
        .collect();
    for path in &paths {
        plain_path(catalog, path)?;
        if path.split('/').next().is_some_and(|top| {
            matches!(top.to_ascii_lowercase().as_str(), "pioneer" | ".pioneer")
                || top.starts_with('.')
        }) {
            return Err(conflict(
                "A device track overlaps the player metadata or a protected path.",
            ));
        }
    }
    Ok(paths)
}

fn read(directory: &Path) -> Result<DeviceLibraryBackup> {
    let receipt = plain_path(directory, RECEIPT)?;
    Ok(serde_json::from_slice(&fs::read(receipt)?).map_err(io::Error::other)?)
}

/// Resolve the latest complete backup. An interrupted capture never replaces it.
pub fn latest(parent: &Path) -> Result<Option<(PathBuf, DeviceLibraryBackup)>> {
    let pointer = plain_path(parent, LATEST)?;
    let name = match fs::read_to_string(pointer) {
        Ok(name) => name,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !named("library-", &name) {
        return Err(conflict("The latest device backup reference is invalid."));
    }
    let directory = plain_path(parent, &name)?;
    let receipt = read(&directory)?;
    Ok(Some((directory, receipt)))
}

/// Whether an eject can encounter a player library to back up. Count a
/// `SyncCore` file by itself so incomplete catalog families reach validation.
pub fn has_library_files(source: &Path) -> Result<bool> {
    for root in ["PIONEER", ".PIONEER"] {
        for file in [super::LEGACY, super::ONE, super::CORE] {
            if plain_path(source, &format!("{root}/rekordbox/{file}"))?.try_exists()? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Keep the latest local backup, with a coherent catalog image and exact
/// audio fingerprints. Audio can be sourced later from a matching file.
pub fn capture(
    source: &Path,
    parent: &Path,
    volume: &VolumeIdentity,
    volume_id: &str,
    device_name: &str,
    file_system: &str,
) -> Result<()> {
    if volume_id.is_empty()
        || file_system.is_empty()
        || parent.canonicalize()?.starts_with(source.canonicalize()?)
    {
        return Err(conflict(
            "A device library backup needs an identified volume and a destination off the device.",
        ));
    }
    volume.check(source)?;
    let _volume_lease = durable::try_read_lease(source)?;
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(plain_path(parent, ".backup-lock")?)?;
    fs2::FileExt::lock_exclusive(&lock)?;
    let previous = latest(parent)?;
    let name = crate::export_root_name(source)?;
    let before = assets(source, name)?;
    let archive = tempfile::Builder::new()
        .prefix("library-")
        .tempdir_in(parent)?;
    let catalog_dir = super::backup_quiescent(source, archive.path(), volume_id, volume)?;
    let catalog = CatalogBackup::read(&catalog_dir)?;
    if !catalog.files.iter().any(|(path, hash)| {
        hash.is_some() && (path.ends_with("/export.pdb") || path.ends_with("/exportLibrary.db"))
    }) {
        return Err(conflict("The device has no player library to back up."));
    }
    if catalog.export_root != name {
        return Err(changed());
    }
    let manifest = Manifest::load(&catalog_dir);
    let source_paths: BTreeMap<_, _> = manifest
        .iter()
        .flat_map(|manifest| &manifest.tracks)
        .filter(|track| !track.source.is_empty())
        .map(|track| {
            (
                track.audio.trim_start_matches('/'),
                PathBuf::from(&track.source),
            )
        })
        .collect();
    let mut audio = BTreeMap::new();
    let mut audio_revisions = BTreeMap::new();
    for relative in audio_paths(&catalog_dir, name)? {
        volume.check(source)?;
        let file = plain_path(source, &relative)?;
        let Some(revision) = incremental::revision_fresh(&file)? else {
            return Err(conflict(
                "The device library references missing audio. Repair it before backing up.",
            ));
        };
        let digest = incremental::content_digest(&file)?.ok_or_else(changed)?;
        if incremental::revision_fresh(&file)?.as_ref() != Some(&revision) {
            return Err(changed());
        }
        let candidate = source_paths
            .get(relative.as_str())
            .filter(|path| path.is_absolute())
            .cloned();
        audio_revisions.insert(relative.clone(), revision);
        audio.insert(
            relative,
            Audio {
                digest,
                source: candidate,
            },
        );
    }
    for (relative, digest) in &before {
        if digest.is_some() {
            volume.check(source)?;
            copy(source, relative, &catalog_dir, relative)?;
        }
    }
    if assets(&catalog_dir, name)? != before
        || assets(source, name)? != before
        || backup::scan(source, name)? != catalog.files
        || crate::recovery_pending(source)
    {
        return Err(changed());
    }
    for (relative, revision) in &audio_revisions {
        if incremental::revision_fresh(&plain_path(source, relative)?)?.as_ref() != Some(revision) {
            return Err(changed());
        }
    }
    volume.check(source)?;
    let catalog_name = catalog_dir
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(changed)?;
    let receipt = DeviceLibraryBackup {
        device_name: device_name.into(),
        file_system: file_system.into(),
        volume_id: volume_id.into(),
        created_unix_seconds: catalog.created_unix_seconds,
        catalog: catalog_name.into(),
        assets: before,
        audio,
    };
    durable::write(
        &archive.path().join(RECEIPT),
        &serde_json::to_vec(&receipt).map_err(io::Error::other)?,
    )?;
    let folder = archive
        .path()
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(changed)?
        .to_owned();
    let _archive_dir = archive.keep();
    durable::write(&parent.join(LATEST), folder.as_bytes())?;
    if let Some((old, previous)) = previous {
        if previous.volume_id == volume_id {
            if let Err(error) = fs::remove_dir_all(old) {
                tracing::warn!(%error, "Could not remove superseded device library backup");
            }
        }
    }
    Ok(())
}

/// Map files from a mounted copy of the original device's music directory.
pub fn audio_from_folder(archive: &Path, folder: &Path) -> Result<BTreeMap<String, PathBuf>> {
    let folder = folder.canonicalize()?;
    let mut replacements = BTreeMap::new();
    for relative in read(archive)?.audio.into_keys() {
        let path = plain_path(&folder, &relative)?;
        if path.is_file() {
            replacements.insert(relative, path);
        }
    }
    Ok(replacements)
}

fn copy(from: &Path, source: &str, to: &Path, destination: &str) -> Result<()> {
    let to = plain_path(to, destination)?;
    if let Some(parent) = to.parent() {
        durable::create_dir_all(parent)?;
    }
    durable::copy(&plain_path(from, source)?, &to)?;
    Ok(())
}

/// Restore a verified local archive, copying audio from the original source
/// paths or from explicitly resolved replacements with identical bytes.
pub fn restore(
    archive: &Path,
    destination: &Path,
    file_system: &str,
    volume: &VolumeIdentity,
    revision: &str,
    replacements: &BTreeMap<String, PathBuf>,
) -> Result<()> {
    let receipt = read(archive)?;
    if !receipt.file_system.eq_ignore_ascii_case(file_system) {
        return Err(conflict(
            "Use a device formatted with the same filesystem as the backup.",
        ));
    }
    if !named("catalog-", &receipt.catalog) {
        return Err(conflict("The backup's catalog reference is invalid."));
    }
    let source = plain_path(archive, &receipt.catalog)?;
    let catalog = CatalogBackup::read(&source)?;
    let name = &catalog.export_root;
    if catalog.volume_id != receipt.volume_id
        || backup::scan(&source, name)? != catalog.files
        || assets(&source, name)? != receipt.assets
        || audio_paths(&source, name)? != receipt.audio.keys().cloned().collect()
    {
        return Err(conflict("The device library backup has changed."));
    }
    let publication = Publication::new_checked(destination, crate::PUBLICATION, volume)?;
    if super::restore_target_revision(destination)? != revision {
        return Err(conflict("The device changed after the restore preview."));
    }
    let current_name = crate::export_root_name(destination)?;
    let catalog_roots = BTreeSet::from([current_name, name.as_str()]);
    let check_rollback_journals = || -> Result<()> {
        for root in &catalog_roots {
            let dir = plain_path(destination, &format!("{root}/rekordbox"))?;
            super::require_no_catalog_rollback_journal(&dir)?;
        }
        Ok(())
    };
    check_rollback_journals()?;
    let current_catalog = backup::scan(destination, current_name)?;
    let mut current_assets = Images::new();
    for relative in receipt.assets.keys() {
        let image = incremental::content_digest(&plain_path(destination, relative)?)?;
        current_assets.insert(relative.clone(), image);
    }
    let stage = publication.stage();
    let mut expected = Images::new();
    let mut publish = BTreeSet::new();
    for (relative, digest) in catalog.files.iter().chain(&receipt.assets) {
        if digest.is_some() {
            copy(&source, relative, stage, relative)?;
        }
        publish.insert(PathBuf::from(relative));
        expected.insert(relative.clone(), digest.clone());
    }
    if current_name != name {
        // Retire the former catalog family in the same publication so a
        // restore cannot create an ambiguous PIONEER/.PIONEER device.
        let old_settings = format!("{current_name}/DEVSETTING.DAT");
        let settings_image = incremental::content_digest(&plain_path(destination, &old_settings)?)?;
        current_assets.insert(old_settings.clone(), settings_image);
        for relative in current_catalog.into_keys().chain([old_settings]) {
            publish.insert(PathBuf::from(&relative));
            expected.insert(relative, None);
        }
    }
    for root in &catalog_roots {
        for file in FILES.into_iter().filter(|file| file.ends_with("-shm")) {
            publish.insert(PathBuf::from(format!("{root}/rekordbox/{file}")));
        }
    }
    let mut check_existing_audio = Images::new();
    for (relative, audio) in &receipt.audio {
        volume.check(destination)?;
        expected.insert(relative.clone(), Some(audio.digest.clone()));
        let existing = incremental::content_digest(&plain_path(destination, relative)?)?;
        if let Some(existing) = existing {
            if existing != audio.digest {
                return Err(conflict(
                    "The restore would overwrite a different audio file on this device.",
                ));
            }
            check_existing_audio.insert(relative.clone(), Some(existing));
            continue;
        }
        let located = replacements
            .get(relative)
            .or(audio.source.as_ref())
            .filter(|file| file.is_absolute())
            .ok_or_else(|| conflict("Some original audio could not be located for this backup."))?;
        let target = plain_path(stage, relative)?;
        if let Some(parent) = target.parent() {
            durable::create_dir_all(parent)?;
        }
        durable::copy(located, &target)?;
        publish.insert(PathBuf::from(relative));
    }
    if matches!(
        inspect(stage).state,
        CatalogState::Busy | CatalogState::Unreadable
    ) {
        return Err(conflict(
            "The restored player catalog could not be reopened.",
        ));
    }
    backup::discard_generated_sidecars(stage, name, &catalog.files)?;
    let staged = expected
        .iter()
        .filter(|(path, _)| !check_existing_audio.contains_key(*path));
    if !verify_images(stage, staged)? {
        return Err(conflict(
            "Some backup data or original audio did not match.",
        ));
    }
    let mut absent = BTreeSet::new();
    for relative in &publish {
        let Some(relative_text) = relative.to_str() else {
            return Err(conflict("The backup contains an invalid path."));
        };
        if !plain_path(destination, relative_text)?.try_exists()?
            || receipt.audio.contains_key(relative_text)
        {
            absent.insert(relative.clone());
        }
    }
    durable::write(
        &stage.join(RESTORE),
        &serde_json::to_vec(&expected).map_err(io::Error::other)?,
    )?;
    let paths: Vec<_> = publish.into_iter().collect();
    publication.commit_retained_with_absent_checked(&paths, &absent, || -> Result<()> {
        volume.check(destination)?;
        if !verify_images(destination, &check_existing_audio)? {
            return Err(conflict("Some backup data or original audio did not match."));
        }
        if !verify_images(destination, &current_assets)? || super::restore_target_revision(destination)? != revision {
            return Err(conflict("The device changed after the restore preview."));
        }
        check_rollback_journals()
    })?;
    if !crate::export_root_name(destination).is_ok_and(|restored| restored == name)
        || !verify_images(destination, &expected).unwrap_or(false)
    {
        publication.rollback()?;
        return Err(conflict(
            "The restored library failed verification. The previous files were restored.",
        ));
    }
    publication.finalize()?;
    Ok(())
}

fn verify_images<'a>(
    root: &Path,
    files: impl IntoIterator<Item = (&'a String, &'a Option<String>)>,
) -> Result<bool> {
    for (relative, digest) in files {
        if incremental::content_digest(&plain_path(root, relative)?)? != *digest {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn verify_pending_restore(root: &Path) -> io::Result<Option<bool>> {
    let marker = root.join(crate::PUBLICATION).join(RESTORE);
    if !marker.try_exists()? {
        return Ok(None);
    }
    let receipt: Images = serde_json::from_slice(&fs::read(marker)?).map_err(io::Error::other)?;
    verify_images(root, &receipt)
        .map(Some)
        .map_err(io::Error::other)
}
