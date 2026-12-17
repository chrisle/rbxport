//! Removable media the app can export to, and what is already on it.
//!
//! Two jobs, kept apart because they cost very different amounts:
//!
//! - [`list`] enumerates volumes. It touches only what the OS already knows,
//!   so it is cheap enough to run whenever the panel is opened.
//! - [`inspect`] reads a stick to see what export it holds. That is disk I/O
//!   over USB, so it happens per device, on request, never in a loop.
//!
//! A third, [`MountWatcher`], notices a volume arriving or leaving so the
//! panel can refresh itself without waiting for focus or a click.
//!
//! [`libraries`] finds rekordbox libraries kept on a connected drive, where
//! rekordbox's own Database management looks for them.

pub mod awake;
pub mod settings;
pub mod jog_image;
pub mod explorer;
pub mod mounts;
pub mod eject;
pub mod format;
pub mod libraries;
pub mod survey;

mod external;

pub use mounts::MountWatcher;

use std::path::{Path, PathBuf};

/// Set to a platform path list of directories to use those instead of the
/// real volumes. Used by tests and `pnpm dev`.
pub const FAKE_VOLUMES: &str = "RB_LITE_FAKE_VOLUMES";

/// A volume an export could be written to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    /// What to show: the volume's name, e.g. `DJ STICK`.
    pub name: String,
    pub mount_point: PathBuf,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub file_system: String,
    /// Whether the OS calls it removable. External SSDs often say no, so this
    /// is shown, not used to decide what to list.
    pub removable: bool,
    /// A name for the medium that a rename does not change; see [`volume_id`].
    pub volume_id: String,
}

impl Device {
    /// Bytes in use, for a capacity bar.
    #[must_use]
    pub fn used_bytes(&self) -> u64 {
        self.total_bytes.saturating_sub(self.free_bytes)
    }
}

/// What a stick already holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceExport {
    pub tracks: usize,
    pub playlists: usize,
    /// True when we wrote it, which is what makes a sync incremental. A stick
    /// rekordbox wrote is exported to in full.
    pub ours: bool,
    /// When our own export last ran, empty when this is not one of ours.
    pub written: String,
}

/// Lists the volumes worth offering as an export destination.
#[must_use]
pub fn list() -> Vec<Device> {
    if let Some(fake) = std::env::var_os(FAKE_VOLUMES) {
        return std::env::split_paths(&fake)
            .filter(|path| !path.as_os_str().is_empty())
            .map(|path| fake_device(&path))
            .collect();
    }

    devices_from(&sysinfo::Disks::new_with_refreshed_list())
}

/// The offerable volumes among what one refresh of the disk list found.
///
/// Split from [`list`] so the Explorer can name the system volume from the
/// same refresh: one costs tens of milliseconds, and up to seconds while a
/// card reader wakes [OBS].
fn devices_from(disks: &sysinfo::Disks) -> Vec<Device> {
    devices_from_entries(survey::entries_from(disks))
}

fn devices_from_entries(entries: Vec<survey::DiskEntry>) -> Vec<Device> {
    let mut devices: Vec<Device> = entries
        .into_iter()
        .filter(|disk| offer_reason(&disk.mount_point, disk.external).is_ok())
        .map(|disk| Device {
            name: display_name(&disk.mount_point, &disk.name),
            total_bytes: disk.total_bytes,
            free_bytes: disk.free_bytes,
            file_system: filesystem_name(&disk.mount_point, &disk.file_system),
            removable: disk.removable,
            volume_id: volume_id(&disk.mount_point),
            mount_point: disk.mount_point,
        })
        .collect();
    // The same volume can be reported twice when it is mounted more than once.
    devices.sort_by(|a, b| a.mount_point.cmp(&b.mount_point));
    devices.dedup_by(|a, b| a.mount_point == b.mount_point);
    devices
}

/// The offerable volumes and the decision about every disk the OS listed, from
/// one refresh. Under [`FAKE_VOLUMES`] there are no real disks to report.
#[must_use]
pub fn list_surveyed() -> (Vec<Device>, Vec<survey::DiskDecision>) {
    if std::env::var_os(FAKE_VOLUMES).is_some() {
        return (list(), Vec::new());
    }
    let disks = sysinfo::Disks::new_with_refreshed_list();
    let entries = survey::entries_from(&disks);
    let decisions = survey::decide(&entries, dirs::home_dir().as_deref());
    (devices_from_entries(entries), decisions)
}

/// A directory standing in for a stick, with the free space of whatever it
/// actually sits on left unknown.
fn fake_device(path: &Path) -> Device {
    Device {
        name: display_name(path, "Volume"),
        mount_point: path.to_owned(),
        total_bytes: 0,
        free_bytes: 0,
        file_system: String::new(),
        removable: true,
        volume_id: volume_id(path),
    }
}

/// What still names a stick after the user renames it.
///
/// On macOS a volume's mount point is its name, so renaming `USB A` to
/// `USB B` moves it to `/Volumes/USB B` and every path the app holds for it
/// goes stale. The filesystem underneath does not move: its device number
/// (`st_dev`) is the same before and after, so that is the identity, and a
/// device list taken after the rename can be matched to the one before it.
/// It is not stable across an unplug, which is right — a stick that was
/// pulled and pushed back in is looked at afresh. On Windows a rename
/// changes only the label; the mounted volume GUID distinguishes a new disk
/// assigned the same drive letter.
#[must_use]
pub fn volume_id(mount_point: &Path) -> String {
    #[cfg(target_os = "windows")]
    if let Some(id) = persistent_volume_id(mount_point) {
        return id;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let Ok(meta) = std::fs::metadata(mount_point) {
            return format!("dev:{}", meta.dev());
        }
    }
    format!("path:{}", mount_point.to_string_lossy())
}

/// A provider-qualified identifier for the mounted volume across remounts.
/// Its scope is the current platform and host. Clones can share an identifier.
#[must_use]
pub fn persistent_volume_id(mount_point: &Path) -> Option<String> {
    external::persistent_volume_id(mount_point)
}

/// The shared sync and diagnostic decision. A mounted path, file system
/// label or removable flag alone does not establish physical media.
fn offer_reason(mount_point: &Path, external: bool) -> Result<&'static str, &'static str> {
    if mount_point == Path::new("/") || mount_point.starts_with("/System") || mount_point.starts_with("/private") {
        return Err("system or boot volume");
    }
    if external {
        Ok("confirmed external storage")
    } else {
        Err("not confirmed as physical external storage")
    }
}

/// The name to show. A mount point's last component is the volume name on
/// macOS; on Windows it is a bare drive letter, so the disk's own name is
/// better there.
fn display_name(mount_point: &Path, fallback: &str) -> String {
    let text = mount_point.to_string_lossy();
    // Recognised by shape rather than by `Path`, which only treats a backslash
    // as a separator on Windows — so a Mac reading a recorded Windows mount
    // point would otherwise call the volume `E:\`.
    let name = if is_drive_root(&text) {
        None
    } else {
        mount_point.file_name().map(|n| n.to_string_lossy().into_owned())
    };
    name.filter(|name| !name.is_empty()).unwrap_or_else(|| {
        if fallback.is_empty() { text.into_owned() } else { fallback.to_owned() }
    })
}

/// `C:`, `E:\` and the like.
fn is_drive_root(text: &str) -> bool {
    let mut chars = text.chars();
    matches!(
        (chars.next(), chars.next(), chars.next(), chars.next()),
        (Some(c), Some(':'), None | Some('\\' | '/'), None) if c.is_ascii_alphabetic()
    )
}

/// Reads what is already exported to a volume.
///
/// Returns `None` when the volume holds no export at all. Our own manifest is
/// preferred over the database: it is a few kilobytes rather than a few
/// megabytes, and it is the thing that says whether a sync can be incremental.
#[must_use]
pub fn inspect(mount_point: &Path) -> Option<DeviceExport> {
    match inspect_now(mount_point) {
        Inspection::Found(found) => Some(found),
        Inspection::Empty | Inspection::Busy | Inspection::AccessDenied | Inspection::Unreadable => None,
    }
}

/// What looking at a stick without waiting found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inspection {
    /// No export, or one that cannot be read.
    Empty,
    Found(DeviceExport),
    /// An export is writing to it, so its contents are not readable yet.
    Busy,
    /// The operating system refuses this app the volume's contents: on macOS
    /// the Removable Volumes privacy permission was declined, elsewhere the
    /// account cannot open it. Nothing on it can be read or written, so it
    /// must not be reported as a stick holding no export (#803).
    AccessDenied,
    /// Looking at the volume failed for a reason that is neither a refusal nor
    /// an ordinary absence (an I/O error opening the write lock or reading the
    /// export's files). Whether it holds an export is unknown, so it must not
    /// be reported as holding none.
    Unreadable,
}

/// A failure while looking at a volume: a refusal by the OS is
/// [`Inspection::AccessDenied`], anything else [`Inspection::Unreadable`].
fn failed(e: &std::io::Error) -> Inspection {
    if e.kind() == std::io::ErrorKind::PermissionDenied { Inspection::AccessDenied } else { Inspection::Unreadable }
}

/// Whether the operating system refuses this app the contents of the volume at
/// `mount_point`. The volume is listed from what the OS already knows, which
/// needs no permission, so a drive the user declined access to is still
/// listed and looks empty unless this is asked. Only a refusal to open the
/// root counts; a volume that is missing or fails for any other reason is not
/// "denied".
#[must_use]
pub fn access_denied(mount_point: &Path) -> bool {
    matches!(std::fs::read_dir(mount_point), Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied)
}

/// What to tell the user when [`access_denied`] is true: what refused, and
/// where that is changed.
#[must_use]
pub const fn access_denied_message() -> &'static str {
    if cfg!(target_os = "macos") {
        "macOS did not let RBXport open this drive. In System Settings > Privacy & Security > Files & Folders (or Full Disk Access), allow RBXport to use Removable Volumes, then click Refresh."
    } else {
        "RBXport was not allowed to open this drive. Check that your account can read and write it, then click Refresh."
    }
}

/// [`inspect`] that never waits on a writer. An export holds the stick's
/// write lock for its whole run, and a conversion export runs for an hour or
/// more; waiting for it left the device list unanswered until the export
/// ended (#798).
#[must_use]
pub fn inspect_now(mount_point: &Path) -> Inspection {
    if access_denied(mount_point) { return Inspection::AccessDenied; }
    // Discovery is read-only. Recover pending publications only during an explicit operation.
    let _lease = match rbl_core::durable::try_read_lease(mount_point) {
        Ok(lease) => lease,
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Inspection::Busy,
        Err(e) => return failed(&e),
    };
    inspect_leased(mount_point)
}

/// What the volume holds, read under its lease. No export (no database, one
/// still being recovered, or one that does not parse) is [`Inspection::Empty`];
/// a file that should be there but cannot be read is not.
fn inspect_leased(mount_point: &Path) -> Inspection {
    if rbl_export::recovery_pending(mount_point) { return Inspection::Empty; }
    // `PIONEER` or `.PIONEER`: rekordbox 7 can write the export hidden.
    let pdb = settings::export_root(mount_point).join("rekordbox/export.pdb");
    match std::fs::metadata(&pdb) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return Inspection::Empty,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Inspection::Empty,
        Err(e) => return failed(&e),
    }
    match read_export(mount_point, &pdb) {
        Ok(Some(found)) => Inspection::Found(found),
        Ok(None) => Inspection::Empty,
        Err(e) => failed(&e),
    }
}

fn read_export(mount_point: &Path, pdb: &Path) -> std::io::Result<Option<DeviceExport>> {
    if let Some(manifest) = rbl_export::Manifest::load(mount_point) {
        // Playlists are not in the manifest — it exists to decide what to
        // copy — so they still come from the database.
        return Ok(Some(DeviceExport {
            tracks: manifest.tracks.len(),
            playlists: count_playlists(pdb)?,
            ours: true,
            written: manifest.written,
        }));
    }

    let bytes = std::fs::read(pdb)?;
    let Ok(parsed) = rbl_pdb::Pdb::parse(&bytes) else { return Ok(None) };
    Ok(Some(DeviceExport {
        tracks: parsed
            .table(rbl_pdb::PageType::Tracks)
            .map_or(0, |table| parsed.track_rows(table).len()),
        playlists: parsed
            .table(rbl_pdb::PageType::PlaylistTree)
            .map_or(0, |table| parsed.playlist_nodes(table).len()),
        ours: false,
        written: String::new(),
    }))
}

fn count_playlists(pdb: &Path) -> std::io::Result<usize> {
    let bytes = std::fs::read(pdb)?;
    let Ok(parsed) = rbl_pdb::Pdb::parse(&bytes) else { return Ok(0) };
    Ok(parsed
        .table(rbl_pdb::PageType::PlaylistTree)
        .map_or(0, |table| parsed.playlist_nodes(table).len()))
}

fn filesystem_name(path: &Path, raw: &str) -> String {
    #[cfg(target_os = "macos")]
    if matches!(raw.to_ascii_lowercase().as_str(), "msdos" | "fat") {
        if let Some(fat) = volume_type(path).as_deref().and_then(fat_variant) {
            return fat.to_owned();
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = path;
    raw.to_owned()
}

/// `FAT32` from Disk Arbitration's `MS-DOS (FAT32)`: which FAT a stick is,
/// where the mount itself only says `msdos`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn fat_variant(volume_type: &str) -> Option<&str> {
    volume_type.strip_prefix("MS-DOS (")?.strip_suffix(')')
}

/// The volume's type as Disk Utility names it, such as `MS-DOS (FAT32)`.
///
/// Asked of Disk Arbitration directly, which answers in well under a
/// millisecond. `diskutil info` gives the same name but takes 100 to 200 ms
/// a stick, and the Sync Manager waits for the device list before it opens.
#[cfg(target_os = "macos")]
#[allow(
    unsafe_code,
    reason = "Disk Arbitration is a C framework; each object it returns is held by a CFRetained and released on drop"
)]
fn volume_type(path: &Path) -> Option<String> {
    use objc2_core_foundation::{CFDictionary, CFRetained, CFString, CFType, CFURL};
    use objc2_disk_arbitration::{kDADiskDescriptionVolumeTypeKey, DADisk, DASession};

    let url = CFURL::from_directory_path(path)?;
    // SAFETY: the default allocator; the session is released when dropped.
    let session = unsafe { DASession::new(None) }?;
    // SAFETY: a live session and a file URL; returns a new, owned disk.
    let disk = unsafe { DADisk::from_volume_path(None, &session, &url) }?;
    // SAFETY: a live disk; returns a new, owned dictionary.
    let description = unsafe { disk.description() }?;
    // SAFETY: Disk Arbitration's description is keyed by CFString constants,
    // and its values are CF objects of whatever type each key documents.
    let description: CFRetained<CFDictionary<CFString, CFType>> =
        unsafe { CFRetained::cast_unchecked(description) };
    // SAFETY: an immutable CFString constant the framework exports.
    let key = unsafe { kDADiskDescriptionVolumeTypeKey };
    let value = description.get(key)?.downcast::<CFString>().ok()?;
    Some(value.to_string())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn system_volumes_are_never_sync_destinations() {
        for mount in ["/", "/System/Volumes/Data", "/private/var/vm"] {
            assert_eq!(offer_reason(Path::new(mount), true), Err("system or boot volume"));
        }
    }

    #[test]
    fn only_confirmed_external_storage_is_offered() {
        for mount in ["/Volumes/Google Drive", "/mnt/music", r"E:\", "/Volumes/SAMSUNG T7"] {
            assert!(offer_reason(Path::new(mount), false).is_err(), "{mount}");
            assert!(offer_reason(Path::new(mount), true).is_ok(), "{mount}");
        }
    }

    #[test]
    fn the_name_shown_is_the_volume_name_where_there_is_one() {
        assert_eq!(display_name(Path::new("/Volumes/DJ STICK"), "disk4s1"), "DJ STICK");
        // A bare drive letter has no last component worth showing.
        assert_eq!(display_name(Path::new("E:\\"), "PIONEER"), "PIONEER");
        assert_eq!(display_name(Path::new("/"), ""), "/");
    }

    #[test]
    fn a_volume_with_nothing_on_it_holds_no_export() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(inspect(dir.path()), None);
    }

    #[test]
    fn inspecting_a_device_does_not_recover_a_pending_export() {
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join(".rbxport-publication");
        std::fs::create_dir(&journal).unwrap();
        std::fs::write(journal.join("publication.json"), br#"[{"path":"track.wav","present":true}]"#).unwrap();
        std::fs::write(journal.join("track.wav"), b"staged audio").unwrap();
        assert_eq!(inspect(dir.path()), None);
        assert!(!dir.path().join("track.wav").exists());
        assert!(journal.join("track.wav").exists());
        assert!(!dir.path().join(".rbxport-write.lock").exists());
    }

    #[test]
    fn fake_volumes_stand_in_for_real_ones() {
        let dir = tempfile::tempdir().unwrap();
        let stick = dir.path().join("DJ STICK");
        std::fs::create_dir_all(&stick).unwrap();
        // A process-wide write; this is the only test in the crate that reads
        // the variable, so nothing else can see it half-set.
        std::env::set_var(FAKE_VOLUMES, &stick);
        let devices = list();
        std::env::remove_var(FAKE_VOLUMES);

        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].name, "DJ STICK");
        assert_eq!(devices[0].mount_point, stick);
    }

    #[test]
    fn used_space_never_goes_negative() {
        let device = Device {
            name: "x".into(),
            mount_point: PathBuf::new(),
            total_bytes: 100,
            free_bytes: 400,
            file_system: String::new(),
            volume_id: String::new(),
            removable: true,
        };
        assert_eq!(device.used_bytes(), 0);
    }
}
