//! Local backup preferences, manual capture, and replacement-device restore.
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use rbl_core::durable::{self, VolumeIdentity};
use rbl_devices::Device;
use rbl_export::catalogs::device_backup;
use serde::Serialize;
use tauri::State;

use super::catalog_backups::{create_backup_directory, ensure_quiescent, io_error, DeviceTarget};
use crate::{
    commands::blocking,
    device_library::device_error,
    error::{AppError, AppResult, ErrorKind},
    state::AppState,
};

const FOLDER: &str = "device-libraries";
const AUTO: &str = "on-eject";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalDeviceBackup {
    id: String,
    device_name: String,
    created_unix_seconds: u64,
    current_device: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalDeviceBackups {
    on_eject: bool,
    backups: Vec<LocalDeviceBackup>,
}

fn disconnected() -> AppError {
    AppError::new(ErrorKind::NotFound, "That device is no longer connected.")
}

fn filesystem(name: &str) -> String {
    // Filesystem identifiers supplied by the OS. Generic "msdos" and "vfat"
    // are deliberately kept distinct from FAT32 where the FAT width is unknown.
    match name.trim().to_ascii_lowercase().as_str() {
        "mac os extended (journaled)" | "journaled hfs+" => "jhfs+".into(),
        "mac os extended" | "hfsplus" => "hfs+".into(),
        other => other.into(),
    }
}

fn device(path: &Path, volume_id: &str) -> AppResult<Device> {
    rbl_devices::list()
        .into_iter()
        .find(|device| device.mount_point == path && device.volume_id == volume_id)
        .ok_or_else(disconnected)
}

fn names(path: &Path) -> Option<&str> {
    path.file_name()?.to_str()
}

fn host_key(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn options(root: &Path, current: &Path, target: &Device) -> AppResult<LocalDeviceBackups> {
    let on_eject = current.join(AUTO).try_exists().map_err(io_error)?;
    let dirs = match fs::read_dir(root) {
        Ok(dirs) => dirs,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(LocalDeviceBackups {
                on_eject,
                backups: vec![],
            });
        }
        Err(error) => return Err(io_error(error)),
    };
    let mut backups = Vec::new();
    let target_fs = filesystem(&target.file_system);
    for entry in dirs {
        let entry = entry.map_err(io_error)?;
        let parent = entry.path();
        let Some(key) = names(&parent).filter(|key| host_key(key)) else {
            continue;
        };
        if !entry.file_type().map_err(io_error)?.is_dir() {
            continue;
        }
        let (path, receipt) = match device_backup::latest(&parent) {
            Ok(Some(value)) => value,
            Ok(None) => continue,
            Err(error) => {
                tracing::warn!(%error, "Could not read the latest device library backup");
                continue;
            }
        };
        if receipt.file_system != target_fs {
            continue;
        }
        let Some(generation) = names(&path) else {
            continue;
        };
        backups.push(LocalDeviceBackup {
            id: format!("{key}/{generation}"),
            device_name: receipt.device_name,
            created_unix_seconds: receipt.created_unix_seconds,
            current_device: parent == current,
        });
    }
    backups.sort_by_key(|backup| std::cmp::Reverse(backup.created_unix_seconds));
    Ok(LocalDeviceBackups { on_eject, backups })
}

fn archive(root: &Path, id: &str) -> AppResult<PathBuf> {
    let unavailable = || {
        AppError::new(
            ErrorKind::NotFound,
            "That device library backup is no longer available.",
        )
    };
    let (key, generation) = id
        .split_once('/')
        .filter(|(key, _)| host_key(key))
        .ok_or_else(unavailable)?;
    let parent = root.join(key);
    if !parent.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
        return Err(unavailable());
    }
    device_backup::latest(&parent)
        .map_err(|error| device_error(&error))?
        .map(|(path, _)| path)
        .filter(|path| names(path) == Some(generation))
        .ok_or_else(unavailable)
}

fn capture(root: &Path, target: &DeviceTarget, device: &Device) -> AppResult<()> {
    ensure_quiescent()?;
    let parent = target.backups(root);
    create_backup_directory(&parent, &target.mount)?;
    device_backup::capture(
        &target.mount,
        &parent,
        &target.volume,
        &target.persistent_id,
        &device.name,
        &filesystem(&device.file_system),
    )
    .map_err(|error| device_error(&error))
}

/// The caller holds its eject reservation and has checked for pending recovery.
/// A failed capture leaves the device mounted and the prior archive available.
pub(crate) fn before_eject(
    state: &AppState,
    path: &Path,
    expected_volume_id: Option<&str>,
    volume: &VolumeIdentity,
) -> AppResult<String> {
    volume.check(path).map_err(|_| disconnected())?;
    let mount_id = rbl_devices::volume_id(path);
    if expected_volume_id.is_some_and(|expected| expected != mount_id) {
        return Err(disconnected());
    }
    if let Some(persistent_id) = rbl_devices::persistent_volume_id(path) {
        let root = state.backup_dir().join(FOLDER);
        let parent = root.join(blake3::hash(persistent_id.as_bytes()).to_hex().as_str());
        if parent.join(AUTO).try_exists().map_err(io_error)?
            && device_backup::has_library_files(path).map_err(|error| device_error(&error))?
        {
            let target = DeviceTarget::open(&path.to_string_lossy(), &mount_id)?;
            if target.persistent_id != persistent_id {
                return Err(disconnected());
            }
            volume.check(path).map_err(|_| disconnected())?;
            capture(&root, &target, &device(path, &mount_id)?)?;
        }
    }
    volume.check(path).map_err(|_| disconnected())?;
    Ok(mount_id)
}

#[tauri::command]
pub async fn device_library_backups(
    state: State<'_, Arc<AppState>>,
    path: String,
    volume_id: String,
) -> AppResult<LocalDeviceBackups> {
    let root = state.backup_dir().join(FOLDER);
    blocking("device_library_backups", move || {
        let target = DeviceTarget::open(&path, &volume_id)?;
        options(
            &root,
            &target.backups(&root),
            &device(&target.mount, &volume_id)?,
        )
    })
    .await
}

#[tauri::command]
pub async fn set_device_library_backup_on_eject(
    state: State<'_, Arc<AppState>>,
    path: String,
    volume_id: String,
    enabled: bool,
) -> AppResult<()> {
    let root = state.backup_dir().join(FOLDER);
    blocking("set_device_library_backup_on_eject", move || {
        let target = DeviceTarget::open(&path, &volume_id)?;
        let parent = target.backups(&root);
        if enabled {
            create_backup_directory(&parent, &target.mount)?;
            durable::write(&parent.join(AUTO), b"1").map_err(io_error)
        } else {
            match fs::remove_file(parent.join(AUTO)) {
                Ok(()) => durable::sync_dirs(&[&parent]).map_err(io_error),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(io_error(error)),
            }
        }
    })
    .await
}

#[tauri::command]
pub async fn backup_device_library(
    state: State<'_, Arc<AppState>>,
    path: String,
    volume_id: String,
) -> AppResult<()> {
    let root = state.backup_dir().join(FOLDER);
    blocking("backup_device_library", move || {
        let target = DeviceTarget::open(&path, &volume_id)?;
        capture(&root, &target, &device(&target.mount, &volume_id)?)
    })
    .await
}

#[tauri::command]
pub async fn restore_device_library(
    state: State<'_, Arc<AppState>>,
    path: String,
    volume_id: String,
    backup_id: String,
    revision: String,
    audio_folder: Option<String>,
) -> AppResult<()> {
    let state = Arc::clone(&state);
    blocking("restore_device_library", move || {
        ensure_quiescent()?;
        let root = state.backup_dir().join(FOLDER);
        let target = DeviceTarget::open(&path, &volume_id)?;
        let device = device(&target.mount, &volume_id)?;
        let archive = archive(&root, &backup_id)?;
        let audio = match audio_folder {
            Some(folder) => device_backup::audio_from_folder(&archive, Path::new(&folder))
                .map_err(|error| device_error(&error))?,
            None => BTreeMap::new(),
        };
        device_backup::restore(
            &archive,
            &target.mount,
            &filesystem(&device.file_system),
            &target.volume,
            &revision,
            &audio,
        )
        .map_err(|error| device_error(&error))?;
        state.forget_device_assets(&target.mount);
        Ok(())
    })
    .await
}
