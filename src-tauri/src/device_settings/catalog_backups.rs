//! Catalog recovery for a mounted device. Backups stay under the local app data.
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use rbl_core::durable::VolumeIdentity;
use rbl_export::catalogs::{self, CatalogBackup};
use serde::Serialize;
use tauri::State;

use crate::{
    commands::blocking,
    device_library::device_error,
    error::{AppError, AppResult, ErrorKind},
    state::AppState,
};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceCatalogBackup {
    id: String,
    created_unix_seconds: u64,
}

pub(super) struct DeviceTarget {
    pub(super) mount: PathBuf,
    pub(super) persistent_id: String,
    pub(super) volume: VolumeIdentity,
}

fn disconnected() -> AppError {
    AppError::new(ErrorKind::NotFound, "That device is no longer connected.")
}

pub(super) fn mounted_volume(mount: &Path, mount_id: &str) -> AppResult<VolumeIdentity> {
    let volume = VolumeIdentity::capture(mount).map_err(|_| disconnected())?;
    if !rbl_devices::list()
        .iter()
        .any(|device| device.mount_point == mount && device.volume_id == mount_id)
        || rbl_devices::volume_id(mount) != mount_id
        || volume.check(mount).is_err()
    {
        return Err(disconnected());
    }
    Ok(volume)
}

impl DeviceTarget {
    pub(super) fn open(path: &str, mount_id: &str) -> AppResult<Self> {
        let mount = PathBuf::from(path);
        let volume = mounted_volume(&mount, mount_id)?;
        let persistent_id = rbl_devices::persistent_volume_id(&mount).ok_or_else(|| {
            AppError::new(
                ErrorKind::Malformed,
                "This device has no stable volume identifier for catalog recovery.",
            )
        })?;
        if rbl_devices::volume_id(&mount) != mount_id || volume.check(&mount).is_err() {
            return Err(disconnected());
        }
        Ok(Self {
            mount,
            persistent_id,
            volume,
        })
    }

    pub(super) fn backups(&self, root: &Path) -> PathBuf {
        root.join(
            blake3::hash(self.persistent_id.as_bytes())
                .to_hex()
                .as_str(),
        )
    }
}

#[tauri::command]
pub async fn recover_device_catalogs(path: String, volume_id: String) -> AppResult<()> {
    blocking("recover_device_catalogs", move || {
        ensure_quiescent()?;
        let mount = Path::new(&path);
        let volume = mounted_volume(mount, &volume_id)?;
        rbl_export::recover_bound(mount, &volume).map_err(io_error)
    })
    .await
}

#[tauri::command]
pub async fn review_device_duplicates(
    path: String,
    volume_id: String,
) -> AppResult<rbl_export::device_library::DuplicatePreview> {
    blocking("review_device_duplicates", move || {
        let mount = Path::new(&path);
        let volume = mounted_volume(mount, &volume_id)?;
        rbl_export::device_library::review_duplicates(mount, &volume)
            .map_err(|error| device_error(&error))
    })
    .await
}

#[tauri::command]
pub async fn remove_device_duplicates(
    path: String,
    volume_id: String,
    revision: String,
    selected: BTreeSet<u32>,
) -> AppResult<usize> {
    blocking("remove_device_duplicates", move || {
        ensure_quiescent()?;
        let mount = Path::new(&path);
        let volume = mounted_volume(mount, &volume_id)?;
        rbl_export::device_library::remove_duplicates(mount, &volume, &revision, &selected)
            .map_err(|error| device_error(&error))
    })
    .await
}

pub(super) fn ensure_quiescent() -> AppResult<()> {
    if rbl_db::is_rekordbox_app_running() {
        return Err(AppError::new(
            ErrorKind::ReadOnly,
            "Close rekordbox before changing or backing up the device catalogs.",
        ));
    }
    Ok(())
}

fn backup_name(id: &str) -> bool {
    id.starts_with("catalog-")
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

// For use directly with Result::map_err.
#[allow(clippy::needless_pass_by_value)]
pub(super) fn io_error(error: io::Error) -> AppError {
    AppError::internal(error.to_string())
}

pub(super) fn create_backup_directory(parent: &Path, mount: &Path) -> AppResult<()> {
    let source = mount.canonicalize().map_err(io_error)?;
    for ancestor in parent.ancestors() {
        match ancestor.canonicalize() {
            Ok(path) if path.starts_with(&source) => {
                return Err(AppError::new(
                    ErrorKind::Malformed,
                    "The device catalog backup folder must be off the device.",
                ));
            }
            Ok(_) => return rbl_core::durable::create_dir_all(parent).map_err(io_error),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(io_error(error)),
        }
    }
    Err(AppError::new(
        ErrorKind::NotFound,
        "The device catalog backup folder is unavailable.",
    ))
}

#[tauri::command]
pub async fn apply_device_playlist_migration(
    state: State<'_, Arc<AppState>>,
    path: String,
    volume_id: String,
    revision: String,
    excluded: BTreeSet<rbl_export::device_library::MigrationChoice>,
) -> AppResult<String> {
    let root = state.backup_dir().join("device-catalogs");
    blocking("apply_device_playlist_migration", move || {
        ensure_quiescent()?;
        let target = DeviceTarget::open(&path, &volume_id)?;
        let parent = target.backups(&root);
        create_backup_directory(&parent, &target.mount)?;
        rbl_export::device_library::apply_playlist_migration(
            &target.mount, &parent, &target.persistent_id, &target.volume, &revision, &excluded,
        ).map(|applied| applied.revision).map_err(|error| device_error(&error))
    }).await
}

#[tauri::command]
pub async fn device_catalog_backups(
    state: State<'_, Arc<AppState>>,
    path: String,
    volume_id: String,
) -> AppResult<Vec<DeviceCatalogBackup>> {
    let root = state.backup_dir().join("device-catalogs");
    blocking("device_catalog_backups", move || {
        let target = DeviceTarget::open(&path, &volume_id)?;
        let entries = match fs::read_dir(target.backups(&root)) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(io_error(error)),
        };
        let name =
            rbl_export::export_root_name(&target.mount).map_err(|error| device_error(&error))?;
        let mut backups = Vec::new();
        for entry in entries {
            let entry = entry.map_err(io_error)?;
            let id = entry.file_name().to_string_lossy().into_owned();
            if !backup_name(&id) || !entry.file_type().map_err(io_error)?.is_dir() {
                continue;
            }
            if let Some(receipt) = CatalogBackup::read(&entry.path()).ok().filter(|receipt| {
                receipt.volume_id == target.persistent_id && receipt.export_root == name
            }) {
                backups.push(DeviceCatalogBackup {
                    id,
                    created_unix_seconds: receipt.created_unix_seconds,
                });
            }
        }
        backups.sort_by(|a, b| {
            b.created_unix_seconds
                .cmp(&a.created_unix_seconds)
                .then(a.id.cmp(&b.id))
        });
        Ok(backups)
    })
    .await
}

#[tauri::command]
pub async fn backup_device_catalogs(
    state: State<'_, Arc<AppState>>,
    path: String,
    volume_id: String,
) -> AppResult<()> {
    let root = state.backup_dir().join("device-catalogs");
    blocking("backup_device_catalogs", move || {
        ensure_quiescent()?;
        let target = DeviceTarget::open(&path, &volume_id)?;
        let parent = target.backups(&root);
        create_backup_directory(&parent, &target.mount)?;
        catalogs::backup_quiescent(
            &target.mount,
            &parent,
            &target.persistent_id,
            &target.volume,
        )
        .map_err(|error| device_error(&error))?;
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn preview_device_catalog_restore(path: String, volume_id: String) -> AppResult<String> {
    blocking("preview_device_catalog_restore", move || {
        ensure_quiescent()?;
        let target = DeviceTarget::open(&path, &volume_id)?;
        let revision = catalogs::restore_target_revision(&target.mount)
            .map_err(|error| device_error(&error))?;
        target.volume.check(&target.mount).map_err(io_error)?;
        Ok(revision)
    })
    .await
}

#[tauri::command]
pub async fn restore_device_catalogs(
    state: State<'_, Arc<AppState>>,
    path: String,
    volume_id: String,
    backup_id: String,
    revision: String,
) -> AppResult<()> {
    let root = state.backup_dir().join("device-catalogs");
    blocking("restore_device_catalogs", move || {
        ensure_quiescent()?;
        let target = DeviceTarget::open(&path, &volume_id)?;
        let parent = target.backups(&root);
        let backup = parent.join(&backup_id);
        if !backup_name(&backup_id) || !backup.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
            return Err(AppError::new(
                ErrorKind::NotFound,
                "That catalog backup is no longer available.",
            ));
        }
        catalogs::restore_quiescent_checked(
            &backup,
            &target.mount,
            &parent,
            &target.persistent_id,
            &target.volume,
            Some(&revision),
        )
        .map_err(|error| device_error(&error))?;
        Ok(())
    })
    .await
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn backup_directory_is_checked_before_creating_any_files() {
        let fixture = tempfile::tempdir().unwrap();
        let device = fixture.path().join("device");
        fs::create_dir(&device).unwrap();
        let wrong = device.join("nested/backups");
        assert!(create_backup_directory(&wrong, &device).is_err());
        assert!(!device.join("nested").exists());

        let local = fixture.path().join("local/backups");
        create_backup_directory(&local, &device).unwrap();
        assert!(local.is_dir());
    }
}
