use super::{inspect, inventory, CatalogInspection, CatalogState, FILES};
use crate::{incremental, ExportError, Result};
use rbl_core::durable::{self, Publication, VolumeIdentity};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    time::SystemTime,
};

const RECEIPT: &str = "catalog-backup.json";
const RESTORE_RECEIPT: &str = ".catalog-restore.json";

/// Recovery receipt for a specific device and catalog generation. Each key
/// is a device-relative path. A null digest records pre-operation absence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogBackup {
    pub volume_id: String,
    pub created_unix_seconds: u64,
    pub export_root: String,
    pub readable: bool,
    pub files: BTreeMap<String, Option<String>>,
}

pub(crate) fn scan(root: &Path, name: &str) -> Result<BTreeMap<String, Option<String>>> {
    let dir = crate::checked_under(root, &format!("{name}/rekordbox"))?;
    inventory(&dir, &mut CatalogInspection::default())?;
    let mut files: BTreeMap<_, _> = FILES
        .into_iter()
        .filter(|file| !file.ends_with("-shm"))
        .map(|file| {
            let relative = format!("{name}/rekordbox/{file}");
            let digest = incremental::content_digest(&dir.join(file))?;
            Ok((relative, digest))
        })
        .collect::<Result<_>>()?;
    let receipt = format!("{name}/rbxport/manifest.json");
    let path = crate::checked_under(root, &receipt)?;
    let receipt_digest = match path.symlink_metadata() {
        Ok(meta) if meta.is_file() => incremental::content_digest(&path)?,
        Ok(_) => {
            return Err(ExportError::Conflict(
                "The export manifest is not a regular file.".into(),
            ))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    files.insert(receipt, receipt_digest);
    Ok(files)
}

fn copy_images(
    source: &Path,
    target: &Path,
    files: &BTreeMap<String, Option<String>>,
    check: impl Fn() -> io::Result<()>,
) -> Result<()> {
    for (relative, digest) in files {
        if digest.is_none() {
            continue;
        }
        check()?;
        let path = target.join(relative);
        if let Some(parent) = path.parent() {
            durable::create_dir_all(parent)?;
        }
        durable::copy(&source.join(relative), &path)?;
    }
    Ok(())
}

fn changed() -> ExportError {
    ExportError::Conflict(
        "The device catalogs changed during backup. Close other writers and retry.".into(),
    )
}

/// Save a reopenable copy of the device catalog family off the removable
/// drive. The caller supplies the stable volume identifier and must quiesce
/// other writers before taking a combined snapshot of these independent files.
/// A verified SQLite copy includes the committed WAL and can regenerate SHM.
pub fn backup_quiescent(
    source: &Path,
    backup_parent: &Path,
    volume_id: &str,
    volume: &VolumeIdentity,
) -> Result<PathBuf> {
    backup(source, backup_parent, volume_id, volume, true)
}

fn backup(
    source: &Path,
    backup_parent: &Path,
    volume_id: &str,
    volume: &VolumeIdentity,
    require_readable: bool,
) -> Result<PathBuf> {
    if volume_id.is_empty()
        || backup_parent
            .canonicalize()?
            .starts_with(source.canonicalize()?)
    {
        return Err(ExportError::Conflict("A catalog backup requires an identified volume and a destination off the source drive.".into()));
    }
    volume.check(source)?;
    let publication = source.join(crate::PUBLICATION);
    if publication.try_exists()? {
        return Err(changed());
    }
    let name = crate::export_root_name(source)?;
    let before = scan(source, name)?;
    let created_unix_seconds = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_secs();
    let backup = tempfile::Builder::new()
        .prefix(&format!("catalog-{created_unix_seconds}-"))
        .tempdir_in(backup_parent)?;
    let target = backup.path();
    let target_dir = target.join(name).join("rekordbox");
    durable::create_dir_all(&target_dir)?;
    copy_images(source, target, &before, || volume.check(source))?;
    if scan(target, name)? != before {
        return Err(changed());
    }
    // Reopen only the copy. Verify read-back before making the receipt visible.
    let inspection = inspect(target);
    let readable = !matches!(
        inspection.state,
        CatalogState::Busy | CatalogState::Unreadable
    );
    if require_readable && !readable {
        return Err(ExportError::Conflict(
            "The catalog backup could not be reopened.".into(),
        ));
    }
    discard_generated_sidecars(target, name, &before)?;
    volume.check(source)?;
    if scan(source, name)? != before
        || publication.try_exists()?
        || crate::export_root_name(source)? != name
    {
        return Err(changed());
    }
    volume.check(source)?;
    let receipt = CatalogBackup {
        volume_id: volume_id.into(),
        created_unix_seconds,
        export_root: name.into(),
        readable,
        files: before,
    };
    let json = serde_json::to_vec_pretty(&receipt).map_err(io::Error::other)?;
    durable::write(&target.join(RECEIPT), &json)?;
    durable::sync_dirs(&[&target_dir, &target.join(name), target, backup_parent])?;
    Ok(backup.keep())
}

fn read_receipt(path: &Path) -> Result<CatalogBackup> {
    let receipt: CatalogBackup =
        serde_json::from_slice(&fs::read(path)?).map_err(io::Error::other)?;
    if !matches!(receipt.export_root.as_str(), "PIONEER" | ".PIONEER") || !receipt.readable {
        return Err(ExportError::Conflict(
            "The catalog backup has no verified restorable generation.".into(),
        ));
    }
    Ok(receipt)
}

impl CatalogBackup {
    /// Read the receipt of a backup available for restore.
    pub fn read(directory: &Path) -> Result<Self> {
        read_receipt(&directory.join(RECEIPT))
    }
}

/// Fingerprint the catalog files and their absence for a restore confirmation.
pub fn restore_target_revision(destination: &Path) -> Result<String> {
    let name = crate::export_root_name(destination)?;
    revision(&scan(destination, name)?)
}

pub(crate) fn revision(files: &BTreeMap<String, Option<String>>) -> Result<String> {
    let bytes = serde_json::to_vec(files).map_err(io::Error::other)?;
    Ok(blake3::hash(&bytes).to_hex().to_string())
}

/// Restore the catalog files of a dated backup, including their recorded
/// absence. Archives the current files before publishing the verified copy.
/// Both the stable volume identifier and the current mount binding must match.
pub fn restore_quiescent(
    source_backup: &Path,
    destination: &Path,
    backup_parent: &Path,
    volume_id: &str,
    volume: &VolumeIdentity,
) -> Result<PathBuf> {
    restore_quiescent_checked(
        source_backup,
        destination,
        backup_parent,
        volume_id,
        volume,
        None,
    )
}

/// Restore after revalidating the catalog revision displayed for confirmation.
pub fn restore_quiescent_checked(
    source_backup: &Path,
    destination: &Path,
    backup_parent: &Path,
    volume_id: &str,
    volume: &VolumeIdentity,
    expected_revision: Option<&str>,
) -> Result<PathBuf> {
    let receipt = read_receipt(&source_backup.join(RECEIPT))?;
    volume.check(destination)?;
    let name = crate::export_root_name(destination)?;
    if receipt.volume_id != volume_id || receipt.export_root != name {
        return Err(ExportError::Conflict(
            "The catalog backup belongs to another device or export root.".into(),
        ));
    }
    if scan(source_backup, name)? != receipt.files {
        return Err(ExportError::Conflict(
            "The catalog backup's files have changed.".into(),
        ));
    }
    let publication = Publication::new_checked(destination, crate::PUBLICATION, volume)?;
    let destination_dir = crate::checked_under(destination, &format!("{name}/rekordbox"))?;
    super::require_no_catalog_rollback_journal(&destination_dir)?;
    if expected_revision.is_some()
        && Some(restore_target_revision(destination)?.as_str()) != expected_revision
    {
        return Err(changed());
    }
    let current_backup = backup(destination, backup_parent, volume_id, volume, false)?;
    let current: CatalogBackup = serde_json::from_slice(&fs::read(current_backup.join(RECEIPT))?)
        .map_err(io::Error::other)?;
    if expected_revision.is_some() && Some(revision(&current.files)?.as_str()) != expected_revision
    {
        return Err(changed());
    }
    let stage = publication.stage();
    durable::create_dir_all(stage.join(name).join("rekordbox"))?;
    copy_images(source_backup, stage, &receipt.files, || {
        volume.check(destination)
    })?;
    if matches!(
        inspect(stage).state,
        CatalogState::Busy | CatalogState::Unreadable
    ) {
        return Err(ExportError::Conflict(
            "The staged catalog backup could not be reopened.".into(),
        ));
    }
    discard_generated_sidecars(stage, name, &receipt.files)?;
    let paths: Vec<_> = receipt
        .files
        .keys()
        .map(PathBuf::from)
        .chain(
            FILES
                .into_iter()
                .filter(|file| file.ends_with("-shm"))
                .map(|file| PathBuf::from(format!("{name}/rekordbox/{file}"))),
        )
        .collect();
    let absent: BTreeSet<_> = current
        .files
        .iter()
        .filter(|(_, digest)| digest.is_none())
        .map(|(path, _)| PathBuf::from(path))
        .collect();
    durable::write(
        &stage.join(RESTORE_RECEIPT),
        &serde_json::to_vec(&receipt).map_err(io::Error::other)?,
    )?;
    publication.commit_retained_with_absent_checked(&paths, &absent, || -> Result<()> {
        volume.check(destination)?;
        super::require_no_catalog_rollback_journal(&destination_dir)?;
        if scan(destination, name)? != current.files || crate::export_root_name(destination)? != name {
            return Err(changed());
        }
        Ok(())
    })?;
    if !restored(destination, &receipt).unwrap_or(false) {
        publication.rollback()?;
        return Err(ExportError::Conflict(
            "The restored catalog files did not verify. The previous generation was restored."
                .into(),
        ));
    }
    publication.finalize()?;
    Ok(current_backup)
}

fn restored(root: &Path, receipt: &CatalogBackup) -> Result<bool> {
    Ok(scan(root, &receipt.export_root)? == receipt.files)
}

/// The same byte-for-byte check after replaying an interrupted restore.
pub(crate) fn verify_pending_restore(root: &Path) -> io::Result<Option<bool>> {
    let path = root.join(crate::PUBLICATION).join(RESTORE_RECEIPT);
    if !path.try_exists()? {
        return Ok(None);
    }
    let receipt = read_receipt(&path).map_err(io::Error::other)?;
    restored(root, &receipt).map(Some).map_err(io::Error::other)
}

pub(super) fn discard_generated_sidecars(
    target: &Path,
    name: &str,
    before: &BTreeMap<String, Option<String>>,
) -> Result<()> {
    for (relative, digest) in before {
        let path = target.join(relative);
        if relative.ends_with("-wal")
            && digest.is_none()
            && path.metadata().is_ok_and(|meta| meta.len() == 0)
        {
            fs::remove_file(path)?;
        }
    }
    for file in FILES.into_iter().filter(|file| file.ends_with("-shm")) {
        match fs::remove_file(target.join(name).join("rekordbox").join(file)) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    if scan(target, name)? != *before {
        return Err(ExportError::Conflict(
            "The catalog files changed while verifying the backup.".into(),
        ));
    }
    Ok(())
}
