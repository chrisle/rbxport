//! Durable replacement through a unique sibling, with data flushed before
//! rename and the containing directory flushed afterwards on Unix.
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

mod staged_sync;

/// Flushes a directory's entries to the device, with [`flush`].
///
/// Where `F_FULLFSYNC` is unsupported, [`flush`] first tries a plain `fsync`
/// on the directory; only if that too answers "unsupported" is the flush
/// skipped. Any other error from either call fails, so this is stricter than
/// tolerating every error from `F_FULLFSYNC` alone.
pub fn sync_dir(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    if let Err(error) = flush(&std::fs::File::open(path)?) {
        // Some removable filesystems mounted by macOS, notably exFAT, allow
        // the file and rename flushes above but reject fsync on a directory
        // with ENOTSUP (os error 45). The directory flush is an extra
        // durability guarantee, not a reason to report a completed USB
        // database write as failed. Keep every other error fatal.
        if !unsupported(&error) {
            return Err(error);
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Flushes a file's data and metadata to the device, as
/// [`std::fs::File::sync_all`] does, on any filesystem a DJ stick uses.
///
/// On macOS `sync_all` is `fcntl(F_FULLFSYNC)` and nothing else, and Apple
/// documents `F_FULLFSYNC` as implemented on HFS, MS-DOS (FAT), UDF and APFS
/// only [OBS `man 2 fcntl`, macOS 26.6.2]: exFAT is not among them, and
/// where the call is not implemented it fails with ENOTSUP (os error 45).
/// SQLite falls back to `fsync` there [OBS `unixSync`/`full_fsync` in the
/// bundled `sqlite3.c`: "failure indicates that FULLFSYNC isn't supported
/// for this file system"], and so does this. The data still reaches the
/// device; only the drive-cache barrier is lost.
///
/// On Apple platforms the file is first flushed with a plain `fsync`, and any
/// error there fails: that is the data failing to reach the device. Only
/// then is `F_FULLFSYNC` asked for the drive-cache barrier. The kernel FAT
/// driver macOS used before `FSKit` (macOS 13 and earlier) implements
/// `F_FULLFSYNC` as its fsync followed by `DKIOCSYNCHRONIZECACHE` to the
/// drive, returning that ioctl's error as is [OBS `msdosfs_vnop_ioctl`,
/// msdosfs-720.80.2]. A USB stick that reports a write cache but rejects
/// SCSI SYNCHRONIZE CACHE makes the storage driver answer `kIOReturnError`
/// [OBS `IOSCSIBlockCommandsDevice::SynchronizeCache`,
/// IOSCSIArchitectureModelFamily-139.0.2], which reaches the caller as EIO
/// [OBS `IOService::errnoFromReturn`, xnu-8792.41.9]. After a successful
/// `fsync` nothing of the file is left to write, so an EIO from
/// `F_FULLFSYNC` is that rejected barrier and is treated as unsupported, as
/// SQLite treats every `F_FULLFSYNC` failure (#525). Every other error
/// stays, and so does an EIO from the `fsync`.
pub fn flush(file: &std::fs::File) -> std::io::Result<()> {
    flush_with(file, std::fs::File::sync_all)
}

/// [`flush`] with the full flush supplied, so a test can stand in for a
/// filesystem that lacks it.
fn flush_with(file: &std::fs::File, full: impl FnOnce(&std::fs::File) -> std::io::Result<()>) -> std::io::Result<()> {
    #[cfg(target_vendor = "apple")]
    {
        apple_flush(|| rustix::fs::fsync(file), || full(file))
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        full(file)
    }
}

/// `fsync`, then `F_FULLFSYNC`; after a [`DriveBarrier::Missing`] barrier a
/// second `fsync`, whose error is kept. See [`flush`].
#[cfg(target_vendor = "apple")]
fn apple_flush(
    mut plain: impl FnMut() -> rustix::io::Result<()>,
    full: impl FnOnce() -> std::io::Result<()>,
) -> std::io::Result<()> {
    match full_sync_after_fsync(&mut plain, full)? {
        DriveBarrier::Done => Ok(()),
        DriveBarrier::Missing => rustix::io::retry_on_intr(plain).map_err(std::io::Error::from),
    }
}

/// What [`full_sync_after_fsync`] got from `F_FULLFSYNC`.
#[cfg(target_vendor = "apple")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DriveBarrier {
    /// The drive cache was flushed.
    Done,
    /// The data reached the device but the drive-cache barrier did not
    /// happen: `F_FULLFSYNC` is unsupported, or the drive rejected the cache
    /// flush (EIO after a successful `fsync`, #525).
    Missing,
}

/// The one place the Apple drive-cache barrier rule lives; every
/// `F_FULLFSYNC` that may treat EIO as a missing barrier goes through here.
///
/// `plain` (`fsync` of the file) runs first, retried on EINTR, and **any**
/// error from it fails, EIO included: that is the data not reaching the
/// device. Only then is `full` (`F_FULLFSYNC` of the same file) asked. With
/// the file's data already written by that `fsync`, an EIO from `full` can
/// only be the drive rejecting the cache flush (see [`flush`] for the kernel
/// FAT driver path), so it is [`DriveBarrier::Missing`], as ENOTSUP is.
/// Every other `full` error (ENXIO, EBUSY, ...) is returned unchanged.
#[cfg(target_vendor = "apple")]
pub(crate) fn full_sync_after_fsync(
    plain: impl FnMut() -> rustix::io::Result<()>,
    full: impl FnOnce() -> std::io::Result<()>,
) -> std::io::Result<DriveBarrier> {
    rustix::io::retry_on_intr(plain).map_err(std::io::Error::from)?;
    match full() {
        Ok(()) => Ok(DriveBarrier::Done),
        Err(error) if unsupported(&error) || barrier_rejected(&error) => Ok(DriveBarrier::Missing),
        Err(error) => Err(error),
    }
}

/// An `F_FULLFSYNC` failure that means the drive-cache barrier is not
/// available, not that data was lost: EIO (the drive rejected the cache
/// flush) or ENOTTY (the driver has no handler for the `fcntl`, "Inappropriate
/// ioctl for device"; macOS 13.0 does this on exFAT sticks, which Bitcoin
/// Core logged as `fcntl F_FULLFSYNC failed: 25` [bitcoin/bitcoin#26455]).
/// SQLite falls back to `fsync` on any failure here. Only meaningful for an
/// `F_FULLFSYNC` that [`full_sync_after_fsync`] asked after a successful
/// `fsync`; never call it on any other error.
#[cfg(target_vendor = "apple")]
fn barrier_rejected(error: &std::io::Error) -> bool {
    [rustix::io::Errno::IO, rustix::io::Errno::NOTTY]
        .iter()
        .any(|code| error.raw_os_error() == Some(code.raw_os_error()))
}

/// Whether the filesystem rejected an operation it does not implement
/// (`ENOTSUP`/`EOPNOTSUPP`, or `ENOSYS`), as opposed to failing it.
#[must_use]
pub fn unsupported(error: &std::io::Error) -> bool {
    // macOS: ENOTSUP 45, EOPNOTSUPP 102. Linux: EOPNOTSUPP/ENOTSUP 95.
    const CODES: &[i32] = if cfg!(target_vendor = "apple") { &[45, 102] } else if cfg!(target_os = "linux") { &[95] } else { &[] };
    error.kind() == std::io::ErrorKind::Unsupported
        || error.raw_os_error().is_some_and(|code| CODES.contains(&code))
}

/// Moves a temporary file to `to`, refusing to replace an existing `to`.
///
/// The exclusive rename (`renameatx_np(RENAME_EXCL)` on macOS) is not
/// available everywhere a DJ stick is mounted: the macOS kernel `msdosfs`
/// driver has no `vnop_renamex`, so a FAT32 stick on a Mac that still uses
/// it answers `ENOTSUP` (os error 45), and exFAT does on macOS 26 as well
/// [OBS 2026-10-08, `hdiutil` exFAT image]. The usual emulation, a hard
/// link, is missing on both. Where the filesystem cannot do it, check that
/// `to` is absent and rename. The caller must own the directory (a private
/// staging directory under the export's write lock), so nothing can create
/// `to` in between.
pub fn persist_new(temp: tempfile::TempPath, to: &Path) -> std::io::Result<()> {
    persist_new_with(temp, to, |temp, to| temp.persist_noclobber(to))
}

/// [`persist_new`] with the exclusive rename supplied, so a test can stand
/// in for a filesystem that lacks it.
fn persist_new_with(
    temp: tempfile::TempPath,
    to: &Path,
    exclusive: impl FnOnce(tempfile::TempPath, &Path) -> Result<(), tempfile::PathPersistError>,
) -> std::io::Result<()> {
    match exclusive(temp, to) {
        Ok(()) => Ok(()),
        Err(failed) if unsupported(&failed.error) => {
            if to.symlink_metadata().is_ok() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    format!("{} already exists", to.display()),
                ));
            }
            failed.path.persist(to).map_err(|e| e.error)
        }
        Err(failed) => Err(failed.error),
    }
}

/// `path` with every component in Unicode NFC, the form an export writes
/// its names in. Components that are not UTF-8 are kept as they are.
#[must_use]
pub fn nfc_path(path: &Path) -> PathBuf {
    use unicode_normalization::UnicodeNormalization;
    path.components()
        .map(|component| {
            let raw = component.as_os_str();
            raw.to_str().map_or_else(|| raw.to_owned(), |text| text.nfc().collect::<String>().into())
        })
        .collect()
}

/// `path` with its last component in the other Unicode forms (NFC, NFD)
/// that differ from the one given.
///
/// macOS's FAT32 and exFAT drivers (`FSKit`, macOS 26) list every name in
/// NFD whatever form it was stored in, and look a name up in any form, yet
/// rename (FAT32) or delete (exFAT) only under the stored form of the last
/// component [OBS 2026-10-08, `hdiutil` FAT32 and exFAT images: a file
/// created as NFC `Kesä.mp3` is listed as NFD, `stat` and `open` accept
/// both, `rename` from the NFD name fails with ENOENT on FAT32 and `unlink`
/// of the NFD name fails with ENOENT on exFAT]. Directory components in the
/// middle of a path resolve in either form.
fn name_forms(path: &Path) -> Vec<PathBuf> {
    use unicode_normalization::UnicodeNormalization;
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return Vec::new();
    };
    let mut forms: Vec<PathBuf> = Vec::new();
    for form in [name.nfc().collect::<String>(), name.nfd().collect::<String>()] {
        if form != name && !forms.iter().any(|f| f.file_name().and_then(|n| n.to_str()) == Some(form.as_str())) {
            forms.push(path.with_file_name(form));
        }
    }
    forms
}

/// Runs `operation` on `path`, and when the name is not found although
/// something answers to it, on the other Unicode forms of its last
/// component; see [`name_forms`].
fn in_stored_form(path: &Path, operation: impl Fn(&Path) -> std::io::Result<()>) -> std::io::Result<()> {
    let mut error = match operation(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => error,
        other => return other,
    };
    if path.symlink_metadata().is_err() {
        return Err(error);
    }
    for alternate in name_forms(path) {
        match operation(&alternate) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => error = e,
            other => return other,
        }
    }
    Err(error)
}

/// [`std::fs::rename`], finding `from` under the form its name was stored
/// in when it was given in another; see [`name_forms`]. `to` is created
/// under the name given.
pub fn rename(from: &Path, to: &Path) -> std::io::Result<()> {
    in_stored_form(from, |from| std::fs::rename(from, to))
}

/// Deletes a directory tree, as `std::fs::remove_dir_all` would, on a
/// filesystem that lists names in a form it will not delete them under
/// (exFAT on macOS; see [`name_forms`]). An entry that goes away on its
/// own, as an `AppleDouble` `._` companion does with its file, is not an
/// error. A missing `path` is not an error either.
pub fn remove_tree(path: &Path) -> std::io::Result<()> {
    fn contents(dir: &Path) -> std::io::Result<()> {
        let entries = match std::fs::read_dir(dir) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            other => other?,
        };
        for entry in entries {
            let child = entry?.path();
            let Ok(meta) = child.symlink_metadata() else { continue };
            if meta.is_dir() {
                contents(&child)?;
                gone(in_stored_form(&child, |p| std::fs::remove_dir(p)), &child)?;
            } else {
                gone(in_stored_form(&child, |p| std::fs::remove_file(p)), &child)?;
            }
        }
        Ok(())
    }
    fn gone(result: std::io::Result<()>, path: &Path) -> std::io::Result<()> {
        match result {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && path.symlink_metadata().is_err() => Ok(()),
            other => other,
        }
    }
    contents(path)?;
    gone(in_stored_form(path, |p| std::fs::remove_dir(p)), path)
}

#[derive(Debug, thiserror::Error)]
#[error("Could not {action} {path}: {source}")]
struct PathIoError {
    action: &'static str,
    path: PathBuf,
    source: std::io::Error,
}

/// Name the affected file while preserving the underlying OS error.
fn at<'a>(action: &'static str, path: &'a Path) -> impl FnOnce(std::io::Error) -> std::io::Error + 'a {
    move |source| std::io::Error::new(source.kind(), PathIoError { action, path: path.to_owned(), source })
}

pub fn create_dir_all(path: impl AsRef<Path>) -> std::io::Result<()> {
    let path = path.as_ref();
    let mut missing = Vec::new();
    let mut at = path;
    while !at.exists() {
        missing.push(at.to_path_buf());
        let Some(parent) = at.parent().filter(|p| !p.as_os_str().is_empty()) else {
            break;
        };
        at = parent;
    }
    std::fs::create_dir_all(path)?;
    // The parents hold nothing but the new directory entries, so their order
    // does not matter: one drive-cache barrier covers them all (#794).
    let parents: Vec<&Path> = missing
        .iter()
        .rev()
        .map(|dir| {
            dir.parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."))
        })
        .collect();
    sync_dirs(&parents)
}

/// [`sync_dir`] for several directories with one drive-cache barrier: each
/// directory but the last gets a plain `fsync` (data and entries reach the
/// device), then the last gets the full [`flush`]. On macOS `F_FULLFSYNC` asks
/// the drive to flush its whole cache, so it covers the earlier directories
/// too; on a FAT stick that barrier costs far more than the `fsync`s (#794).
/// Failures are judged as in [`sync_dir`]: `ENOTSUP` is skipped, anything else
/// fails.
pub fn sync_dirs(paths: &[&Path]) -> std::io::Result<()> {
    let Some((last, rest)) = paths.split_last() else { return Ok(()) };
    for path in rest {
        #[cfg(unix)]
        if let Err(error) = plain_sync(&std::fs::File::open(path)?) {
            if !unsupported(&error) {
                return Err(error);
            }
        }
        #[cfg(not(unix))]
        let _ = path;
    }
    sync_dir(last)
}

/// `fsync` without the drive-cache barrier [`flush`] adds.
#[cfg(all(unix, target_vendor = "apple"))]
fn plain_sync(file: &std::fs::File) -> std::io::Result<()> {
    rustix::io::retry_on_intr(|| rustix::fs::fsync(file)).map_err(std::io::Error::from)
}

#[cfg(all(unix, not(target_vendor = "apple")))]
fn plain_sync(file: &std::fs::File) -> std::io::Result<()> {
    flush(file)
}

pub fn write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(bytes)?;
    flush(temp.as_file())?;
    temp.persist(path).map_err(|e| e.error)?;
    sync_dir(parent)
}

/// Flush a complete staged file before atomically replacing the destination.
/// Both paths must be on the same filesystem, and database handles closed.
pub fn replace(staged: &Path, target: &Path) -> std::io::Result<()> {
    flush(&std::fs::OpenOptions::new().write(true).open(staged)?)?;
    std::fs::rename(staged, target)?;
    sync_dir(
        target
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )
}

/// Copy without truncating the destination, then durably publish it.
pub fn copy(source: &Path, target: &Path) -> std::io::Result<u64> {
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    let bytes = std::io::copy(&mut std::fs::File::open(source)?, &mut temp)?;
    flush(temp.as_file())?;
    temp.persist(target).map_err(|e| e.error)?;
    sync_dir(parent)?;
    Ok(bytes)
}

#[derive(serde::Serialize, serde::Deserialize)]
struct PublicationEntry {
    path: std::path::PathBuf,
    present: bool,
    #[serde(default)]
    had_target: Option<bool>,
    /// Whether `path` is the name to publish under, exactly. Journals
    /// written before this field took their paths from the staging
    /// directory's listing, which macOS gives in NFD on FAT32 and exFAT
    /// while the export names its files in NFC; those are published under
    /// the form their image was stored in. See [`name_forms`].
    #[serde(default)]
    exact: bool,
}

/// A journal that cannot be replayed because something else wrote to the
/// device after the publication stopped: a file it was about to replace or
/// remove now holds neither the new image nor the file it set aside.
/// rekordbox does this on its own when it sees a stick, rewriting
/// `export.pdb` and `exportLibrary.db` and creating `exportLibrary.db-wal`
/// [OBS 2026-10-09, rekordbox 7.2.14 on Windows 11, #122]. See
/// [`Publication::set_aside`] for leaving such a journal behind.
#[derive(Debug)]
pub struct DeviceChanged {
    pub path: PathBuf,
}

impl std::fmt::Display for DeviceChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Publication conflict at {}; the device changed after sync failed and recovery data was retained",
            self.path.display()
        )
    }
}

impl std::error::Error for DeviceChanged {}

/// Whether `error` is a [`DeviceChanged`].
#[must_use]
pub fn is_device_changed(error: &std::io::Error) -> bool {
    error.get_ref().is_some_and(<dyn std::error::Error + Send + Sync>::is::<DeviceChanged>)
}

/// What a staging directory's name starts with, so a stage left behind by
/// an export that could not clean up after itself is recognizably ours.
const STAGE_PREFIX: &str = ".rbxport-staging-";
/// What a finished journal is renamed to before its images are deleted.
const RETIRED_PREFIX: &str = ".rbxport-retired-";

pub fn same_root(left: &Path, right: &Path) -> std::io::Result<bool> {
    same_file::is_same_file(left, right)
}

/// Whether `root` still names the directory `expected` was opened on.
///
/// The handle is the device and inode of the directory. The root of a FAT
/// volume has no inode on disk, and macOS's FAT driver makes one up that
/// changes as the volume is written (#778: macOS 15.1.1 gave a stick's root
/// a different inode after every write, so an export that had not left the
/// stick was refused as "changed"). There the device number, which the
/// mount keeps, is what identifies the volume. Only a FAT mount root gets
/// this; every other directory, and a path that now names another device,
/// must still match the handle exactly.
fn root_unchanged(root: &Path, expected: &same_file::Handle) -> std::io::Result<bool> {
    let current = same_file::Handle::from_path(root)?;
    Ok(*expected == current || fat_root_inode_drifted(root, expected, &current))
}

#[cfg(target_os = "macos")]
fn fat_root_inode_drifted(root: &Path, expected: &same_file::Handle, current: &same_file::Handle) -> bool {
    expected.dev() == current.dev() && is_fat_mount_root(root)
}

#[cfg(not(target_os = "macos"))]
fn fat_root_inode_drifted(_root: &Path, _expected: &same_file::Handle, _current: &same_file::Handle) -> bool {
    false
}

/// Whether `root` is the mount point of a FAT volume, as `statfs` reports it
/// for the volume holding `root` (not a folder inside one).
#[cfg(target_os = "macos")]
fn is_fat_mount_root(root: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    if crate::file_system::of(root) != crate::file_system::FileSystem::Fat {
        return false;
    }
    let (Ok(stat), Ok(canonical)) = (rustix::fs::statfs(root), root.canonicalize()) else { return false };
    let mount = mount_path_bytes(&stat.f_mntonname);
    Path::new(std::ffi::OsStr::from_bytes(&mount)) == canonical
}

/// The raw bytes of a NUL-terminated `f_mntonname`. `c_char` is signed on
/// macOS, so each element is reinterpreted (not range-converted): a UTF-8
/// byte of 0x80 or more must survive, or a volume named `DJ Müsic` would be
/// cut short and never match its own mount root. Bytes after the first NUL
/// are ignored; with no NUL the whole buffer is used.
#[cfg(target_os = "macos")]
fn mount_path_bytes(raw: &[std::ffi::c_char]) -> Vec<u8> {
    raw.iter().map(|c| u8::from_ne_bytes(c.to_ne_bytes())).take_while(|b| *b != 0).collect()
}

/// An ephemeral grouping key for an already-open file. Not a durable receipt:
/// IDs can change or be reused after replacement. No handle is retained.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct FileIdentity(u64, u64);

#[cfg(unix)]
pub fn file_identity(file: &std::fs::File) -> std::io::Result<FileIdentity> {
    Ok(unix_file_identity(&file.metadata()?))
}

#[cfg(unix)]
fn unix_file_identity(metadata: &std::fs::Metadata) -> FileIdentity {
    use std::os::unix::fs::MetadataExt;
    FileIdentity(metadata.dev(), metadata.ino())
}

#[cfg(windows)]
pub fn file_identity(file: &std::fs::File) -> std::io::Result<FileIdentity> {
    // Same locked API as same-file and VolumeIdentity. Equal keys may be
    // conservative on filesystems with nonunique IDs (for example ReFS).
    let info = winapi_util::file::information(file)?;
    Ok(FileIdentity(info.volume_serial_number(), info.file_index()))
}

#[cfg(not(any(unix, windows)))]
pub fn file_identity(_file: &std::fs::File) -> std::io::Result<FileIdentity> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "file identity unavailable"))
}

/// Identify the file at a path without opening another descriptor on Unix,
/// where closing it could release SQLite's process-owned file locks.
#[cfg(unix)]
pub fn file_identity_at(path: &Path) -> std::io::Result<FileIdentity> {
    Ok(unix_file_identity(&std::fs::metadata(path)?))
}

#[cfg(not(unix))]
pub fn file_identity_at(path: &Path) -> std::io::Result<FileIdentity> {
    file_identity(&std::fs::File::open(path)?)
}

/// Identify a mounted device directory for a revision token. Windows needs
/// a directory-capable handle. On macOS, a FAT mount root can change its
/// reported inode while the same volume is mounted, just as in [`VolumeIdentity::check`].
pub fn volume_revision_identity(root: &Path) -> std::io::Result<FileIdentity> {
    let handle = same_file::Handle::from_path(root)?;
    let identity = file_identity(handle.as_file())?;
    #[cfg(target_os = "macos")]
    if is_fat_mount_root(root) {
        return Ok(FileIdentity(identity.0, 0));
    }
    Ok(identity)
}

/// Observe a file and its creation time together. On Unix this uses stat
/// without opening another descriptor to a file SQLite may have locked.
#[cfg(unix)]
pub fn file_identity_and_creation(path: &Path) -> std::io::Result<(FileIdentity, std::time::SystemTime)> {
    let metadata = std::fs::metadata(path)?;
    Ok((unix_file_identity(&metadata), metadata.created()?))
}

#[cfg(windows)]
pub fn file_identity_and_creation(path: &Path) -> std::io::Result<(FileIdentity, std::time::SystemTime)> {
    let file = std::fs::File::open(path)?;
    Ok((file_identity(&file)?, file.metadata()?.created()?))
}

#[cfg(not(any(unix, windows)))]
pub fn file_identity_and_creation(_path: &Path) -> std::io::Result<(FileIdentity, std::time::SystemTime)> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "file identity unavailable"))
}

/// Holds the directory identity across planning and staging, including Windows.
/// Reusing a mount path for another device must not redirect an active export.
pub struct VolumeIdentity { handle: same_file::Handle, seen: String }

impl VolumeIdentity {
    pub fn capture(root: &Path) -> std::io::Result<Self> {
        Ok(Self::from_handle(same_file::Handle::from_path(root)?))
    }

    fn from_handle(handle: same_file::Handle) -> Self {
        let seen = describe(&handle);
        Self { handle, seen }
    }

    /// Fails when `root` no longer names the directory captured at the start.
    /// Both diagnostic labels come from the compared handles, so replacing
    /// a path again cannot relabel either object (#778). Description failures
    /// never decide whether the identities match.
    pub fn check(&self, root: &Path) -> std::io::Result<()> {
        let current = same_file::Handle::from_path(root)?;
        if fat_root_inode_drifted(root, &self.handle, &current) { return Ok(()); }
        self.check_handle(&current)
    }

    fn check_handle(&self, current: &same_file::Handle) -> std::io::Result<()> {
        if self.handle != *current {
            return Err(std::io::Error::other(format!(
                "The destination changed since export started (at start: {}; now: {})",
                self.seen,
                describe(current)
            )));
        }
        Ok(())
    }
}

// Never reopen the path for diagnostics: it may already name a third object.
#[cfg(unix)]
fn describe(handle: &same_file::Handle) -> String {
    format!("dev {} ino {}", handle.dev(), handle.ino())
}

#[cfg(windows)]
fn describe(handle: &same_file::Handle) -> String {
    // Same API/key as same-file; both compared handles remain open throughout.
    windows_description(winapi_util::file::information(handle.as_file()))
}

#[cfg(windows)]
fn windows_description(info: std::io::Result<winapi_util::file::Information>) -> String {
    info.map_or_else(|_| "identity unavailable".to_owned(), |info|
        format!("volume {} file index {}", info.volume_serial_number(), info.file_index()))
}

#[cfg(not(any(unix, windows)))]
fn describe(_handle: &same_file::Handle) -> String { "directory".to_owned() }

/// Durable commit intent for a set of files. Recovery rolls publication forward
/// using retained images, so recovery itself can be interrupted repeatedly.
/// Callers must serialize access and recover before exposing the file set.
pub struct Publication {
    root: std::path::PathBuf,
    journal: std::path::PathBuf,
    stage: tempfile::TempDir,
    _lock: std::fs::File,
    root_handle: same_file::Handle,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FinishMode {
    Publish,
    Replay,
    Verified,
}

/// A validation boundary during format-owned retained restoration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryPoint {
    Before,
    /// The rename and both affected directory flushes have completed.
    After,
}

/// Access to an existing journal while its volume write lock is held.
/// Only [`Publication::recover_with`] can construct this borrowed context.
pub struct PendingRecovery<'a> {
    root: &'a Path,
    journal: &'a Path,
    root_handle: same_file::Handle,
    journal_handle: same_file::Handle,
}

impl PendingRecovery<'_> {
    #[must_use]
    pub fn root(&self) -> &Path { self.root }

    #[must_use]
    pub fn journal(&self) -> &Path { self.journal }

    pub fn check_root(&self) -> std::io::Result<()> {
        if !root_unchanged(self.root, &self.root_handle)? {
            return Err(std::io::Error::other("Destination volume changed during recovery"));
        }
        let journal = std::fs::symlink_metadata(self.journal)?;
        let relative = self.journal.strip_prefix(self.root).map_err(std::io::Error::other)?;
        if !journal.is_dir() || journal.file_type().is_symlink()
            || self.journal.canonicalize()? != self.root.canonicalize()?.join(relative)
            || self.journal_handle != same_file::Handle::from_path(self.journal)? {
            return Err(std::io::Error::other("Recovery journal changed while it was checked"));
        }
        Ok(())
    }

    /// Ensure a hashed file still occupies its checked pathname.
    pub fn check_file(&self, file: &std::fs::File, path: &Path) -> std::io::Result<()> {
        self.check_root()?;
        if same_file::Handle::from_file(file.try_clone()?)? != same_file::Handle::from_path(path)? {
            return Err(std::io::Error::other("Recovery image changed while it was checked"));
        }
        Ok(())
    }

    /// Restore old entries without retiring their evidence. The format owner
    /// rechecks each affected path immediately before the existing restoration.
    pub fn restore_previous(&self, check: &mut impl FnMut(&Path, RecoveryPoint) -> std::io::Result<()>) -> std::io::Result<()> {
        self.check_root()?;
        Publication::rollback_at_with(self.root, self.journal, false, &mut |path, point| {
            self.check_root()?;
            check(path, point)
        })
    }

    /// Called only after the format owner independently verifies the old state.
    pub fn retire(&self) -> std::io::Result<()> {
        self.check_root()?;
        Publication::retire(self.root, self.journal)
    }
}

impl Publication {
    /// A same-volume relocation, applied only after publication intent is durable.
    pub fn stage_move(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        self.check_root()?;
        validate_paths(&[from.to_path_buf(), to.to_path_buf()])?;
        let mut moves = Self::moves(self.stage.path())?;
        if moves.values().any(|source| source == from) || moves.contains_key(to) || self.root.join(to).try_exists()? {
            return Err(std::io::Error::other("Conflicting staged relocation"));
        }
        moves.insert(to.to_path_buf(), from.to_path_buf());
        write(&self.stage.path().join(".moves.json"), &serde_json::to_vec(&moves)?)
    }

    fn moves(journal: &Path) -> std::io::Result<std::collections::BTreeMap<PathBuf, PathBuf>> {
        match std::fs::read(journal.join(".moves.json")) {
            Ok(bytes) => {
                let moves: std::collections::BTreeMap<PathBuf, PathBuf> = serde_json::from_slice(&bytes)?;
                for (to, from) in &moves { validate_paths(&[to.clone(), from.clone()])?; }
                Ok(moves)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(std::collections::BTreeMap::new()),
            Err(e) => Err(e),
        }
    }

    /// Keep a relocation's original bytes when its source is also replaced or
    /// deleted by this publication. Disjoint moves still require no copy.
    /// Returns (files, bytes) copied into the stage, before durable intent.
    pub fn prepare_overlapping_moves(&self, paths: &[PathBuf]) -> std::io::Result<(usize, u64)> {
        self.prepare_overlapping_moves_with(paths, copy)
    }

    /// As [`Self::prepare_overlapping_moves`], using the caller's staged copy
    /// operation (for chunked progress/cancellation). A failed copy starts no
    /// publication. The successful image keeps its source modification time.
    pub fn prepare_overlapping_moves_with(&self, paths: &[PathBuf], copy_file: impl FnMut(&Path, &Path) -> std::io::Result<u64>) -> std::io::Result<(usize, u64)> {
        self.prepare_moves_with(paths, || {
            let stats = fs2::statvfs(&self.root)?;
            Ok((stats.available_space(), stats.allocation_granularity().max(4096)))
        }, copy_file)
    }

    fn prepare_moves_with(&self, paths: &[PathBuf], space: impl FnOnce() -> std::io::Result<(u64, u64)>, mut copy_file: impl FnMut(&Path, &Path) -> std::io::Result<u64>) -> std::io::Result<(usize, u64)> {
        self.check_root()?;
        let mut moves = Self::moves(self.stage.path())?;
        if moves.is_empty() { return Ok((0, 0)); }
        let publication_paths = RelocationPaths::new(paths)?;
        let mut overlapping = Vec::new();
        let mut folders = std::collections::BTreeSet::new();
        for (to, from) in &moves {
            if !publication_paths.overlaps(&self.root, Some(self.stage.path()), from)? { continue; }
            let target = self.stage.path().join(to);
            if target.try_exists()? {
                return Err(std::io::Error::other("Relocation also has a staged destination; publication was not started"));
            }
            for parent in target.ancestors().skip(1).take_while(|p| p.starts_with(self.stage.path())) {
                if !parent.try_exists()? { folders.insert(parent.to_owned()); }
            }
            overlapping.push((to.clone(), from.clone(), std::fs::metadata(self.root.join(from))?.len()));
        }
        if overlapping.is_empty() { return Ok((0, 0)); }
        let (available, unit) = space()?;
        let allocated = |bytes: u64| bytes.div_ceil(unit).saturating_mul(unit);
        // Include directories and a companion cluster per file/folder, also
        // on hosts without AppleDouble. No published file is moved on failure.
        let required = overlapping.iter().fold(0_u64, |sum, (_, _, size)| sum.saturating_add(allocated(*size)))
            .saturating_add((overlapping.len() as u64).saturating_add((folders.len() as u64).saturating_mul(2)).saturating_add(2).saturating_mul(unit));
        if required > available {
            return Err(std::io::Error::new(std::io::ErrorKind::StorageFull, "Not enough temporary space to preserve overlapping audio relocations; publication was not started"));
        }
        let mut bytes = 0;
        for (to, from, size) in &overlapping {
            let target = self.stage.path().join(to);
            // Another relocation's spelling may alias this name only after
            // its image was created. Never overwrite that staged original.
            if target.try_exists()? { return Err(std::io::Error::other("Relocation destinations alias; publication was not started")); }
            if let Some(parent) = target.parent() { create_dir_all(parent)?; }
            let modified = std::fs::metadata(self.root.join(from))?.modified()?;
            let copied = copy_file(&self.root.join(from), &target)?;
            if copied != *size { return Err(std::io::Error::other("Relocation source changed while being staged; publication was not started")); }
            std::fs::OpenOptions::new().write(true).open(&target)?.set_modified(modified)?;
            bytes += copied;
            moves.remove(to);
        }
        write(&self.stage.path().join(".moves.json"), &serde_json::to_vec(&moves)?)?;
        Ok((overlapping.len(), bytes))
    }
    /// Publish while retaining both generations until independent validation.
    pub fn commit_retained(&self, paths: &[PathBuf]) -> std::io::Result<()> {
        self.commit_retained_with_absent(paths, &std::collections::BTreeSet::new())
    }

    /// Publish retained images while keeping new destinations bound to the
    /// caller's absence check, including during replay.
    pub fn commit_retained_with_absent(&self, paths: &[PathBuf], expected_absent: &std::collections::BTreeSet<PathBuf>) -> std::io::Result<()> {
        self.commit_retained_with_absent_checked(paths, expected_absent, || Ok(()))
    }

    /// Recheck live inputs before publishing with the previous images retained.
    pub fn commit_retained_with_absent_checked<E: From<std::io::Error>>(
        &self, paths: &[PathBuf], expected_absent: &std::collections::BTreeSet<PathBuf>,
        check: impl FnOnce() -> Result<(), E>,
    ) -> Result<(), E> {
        write(&self.stage.path().join(".verification-required"), b"1")?;
        self.commit_with_absent_checked(paths, expected_absent, check)
    }

    /// [`Self::commit_retained_with_absent`], letting a private stage on
    /// macOS FAT batch its pre-intent barriers: a blocking `fsync` per staged
    /// file and directory, then one `F_FULLFSYNC`, instead of an
    /// `F_FULLFSYNC` for each. Everywhere else, and whenever the batch cannot
    /// vouch for the stage, the serial barriers run unchanged. Every barrier
    /// from publication intent on is the same either way.
    ///
    /// Returns whether the batched barriers were used.
    pub fn commit_retained_staged_with_absent(&self, paths: &[PathBuf], expected_absent: &std::collections::BTreeSet<PathBuf>) -> std::io::Result<bool> {
        self.commit_retained_staged_checked(paths, expected_absent, || Ok(()))
    }

    /// Check live inputs after flushing the stage and before starting publication.
    pub fn commit_retained_staged_checked<E: From<std::io::Error>>(
        &self, paths: &[PathBuf], expected_absent: &std::collections::BTreeSet<PathBuf>,
        check: impl FnOnce() -> Result<(), E>,
    ) -> Result<bool, E> {
        write(&self.stage.path().join(".verification-required"), b"1")?;
        self.commit_with_staged_check(paths, expected_absent, staged_sync::flush, check)
    }

    /// Mark independently verified files committed before reclaiming old images.
    pub fn finalize(&self) -> std::io::Result<()> {
        self.check_root()?;
        Self::finalize_at(&self.root, &self.journal)
    }

    pub fn validation_pending(root: &Path, name: &str) -> bool {
        root.join(name).join(".verification-required").is_file()
    }

    pub fn finalize_pending(root: &Path, name: &str) -> std::io::Result<()> {
        Self::finalize_pending_bound(root, name, None)
    }

    /// [`Self::finalize_pending`] that refuses to touch `root` unless it still
    /// names the volume `bound` captured, before and after taking the lock.
    pub fn finalize_pending_bound(root: &Path, name: &str, bound: Option<&VolumeIdentity>) -> std::io::Result<()> {
        let _lock = lock_bound(root, bound)?;
        Self::finalize_at(root, &root.join(name))
    }

    fn finalize_at(root: &Path, journal: &Path) -> std::io::Result<()> {
        Self::finish(root, journal, FinishMode::Verified)
    }

    /// Restore the complete previous generation, with replayable rollback intent.
    pub fn rollback(&self) -> std::io::Result<()> {
        self.check_root()?;
        write(&self.journal.join(".rollback"), b"1")?;
        Self::rollback_at(&self.root, &self.journal)
    }

    pub fn rollback_pending(root: &Path, name: &str) -> std::io::Result<()> {
        Self::rollback_pending_bound(root, name, None)
    }

    /// [`Self::rollback_pending`] bound to a captured volume; see
    /// [`Self::finalize_pending_bound`].
    pub fn rollback_pending_bound(root: &Path, name: &str, bound: Option<&VolumeIdentity>) -> std::io::Result<()> {
        let _lock = lock_bound(root, bound)?;
        let journal = root.join(name);
        write(&journal.join(".rollback"), b"1")?;
        Self::rollback_at(root, &journal)
    }

    /// Seal a late validation receipt without losing the journal's expected image.
    pub fn seal(&self, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
        self.check_root()?;
        validate_paths(&[path.to_path_buf()])?;
        let receipt = self.journal.join(".sealed").join(path);
        if let Some(parent) = receipt.parent() { create_dir_all(parent)?; }
        write(&receipt, bytes)?;
        write(&self.root.join(path), bytes)
    }

    fn rollback_at(root: &Path, journal: &Path) -> std::io::Result<()> {
        Self::rollback_at_with(root, journal, true, &mut |_, _| Ok(()))
    }

    fn rollback_at_with(
        root: &Path,
        journal: &Path,
        retire: bool,
        check: &mut impl FnMut(&Path, RecoveryPoint) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        let root_handle = same_file::Handle::from_path(root)?;
        let entries: Vec<PublicationEntry> = serde_json::from_slice(&std::fs::read(journal.join("publication.json"))?)?;
        validate_paths(&entries.iter().map(|e| e.path.clone()).collect::<Vec<_>>())?;
        let rollback_journals = rollback_journal_guards(journal, &entries);
        check_rollback_journal_guards(root, &rollback_journals)?;
        let since = published_at(journal)?;
        // Databases this pass put back: their time is the device's own.
        let mut restored = std::collections::BTreeSet::new();
        // A `-wal` or `-shm` whose database another writer has written since,
        // with no earlier database left to put back: as in `set_aside`, the
        // device's earlier one stays out of place, and the other writer's
        // stays where it is.
        let beside_theirs = |path: &Path, restored: &std::collections::BTreeSet<PathBuf>| -> std::io::Result<bool> {
            let Some(base) = sqlite_companion_of(path).filter(|base| base.extension().is_some_and(|ext| ext == "db")) else { return Ok(false) };
            Ok(!restored.contains(&base) && !journal.join(".previous").join(&base).try_exists()? && written_since(&root.join(&base), since)?)
        };
        for (to, from) in Self::moves(journal)? {
            check(&from, RecoveryPoint::Before)?;
            check(&to, RecoveryPoint::Before)?;
            let source = root.join(&from);
            let moved = root.join(&to);
            if moved.try_exists()? && !source.try_exists()? {
                if let Some(parent) = source.parent() { create_dir_all(parent)?; }
                rename(&moved, &source)?;
                sync_dir(source.parent().unwrap_or(root))?;
                if !retire { sync_dir(moved.parent().unwrap_or(root))?; }
                check(&from, RecoveryPoint::After)?;
            } else if moved.try_exists()? && source.try_exists()? {
                return Err(std::io::Error::other("Relocated audio changed during rollback; recovery data retained"));
            }
        }
        for entry in entries.iter().rev() {
            if !root_unchanged(root, &root_handle)? {
                return Err(std::io::Error::other("Destination volume changed during rollback"));
            }
            let path = publish_as(journal, entry);
            check(&path, RecoveryPoint::Before)?;
            recheck_rollback_journals_at_catalog(root, &rollback_journals, &path)?;
            let old = journal.join(".previous").join(&path);
            let target = root.join(&path);
            let rejected = journal.join(".rejected").join(&path);
            if old.try_exists()? && beside_theirs(&path, &restored)? {
                // Left in the journal: the other writer's database was
                // written without it.
            } else if old.try_exists()? {
                if target.try_exists()? && !rejected.try_exists()? {
                    if let Some(parent) = rejected.parent() { create_dir_all(parent)?; }
                    rename(&target, &rejected)?;
                    sync_dir(target.parent().unwrap_or(root))?;
                    if !retire { sync_dir(rejected.parent().unwrap_or(journal))?; }
                    check(&path, RecoveryPoint::After)?;
                }
                if let Some(parent) = target.parent() { create_dir_all(parent)?; }
                rename(&old, &target)?;
                restored.insert(path.clone());
                sync_dir(target.parent().unwrap_or(root))?;
                if !retire { sync_dir(old.parent().unwrap_or(journal))?; }
                check(&path, RecoveryPoint::After)?;
            } else if entry.present && entry.had_target == Some(false) && target.try_exists()? && !journal.join(&path).try_exists()? && !rejected.try_exists()? {
                if let Some(parent) = rejected.parent() { create_dir_all(parent)?; }
                rename(&target, &rejected)?;
                sync_dir(target.parent().unwrap_or(root))?;
                if !retire { sync_dir(rejected.parent().unwrap_or(journal))?; }
                check(&path, RecoveryPoint::After)?;
            } else if entry.had_target == Some(true) && !target.try_exists()? {
                return Err(std::io::Error::other(format!("Previous generation is unavailable for {}; recovery data retained", path.display())));
            }
        }
        if retire { Self::retire(root, journal) } else { Ok(()) }
    }
    /// An explicit device edit bound to an already selected existing volume.
    /// Unlike export startup, it must not recover or discard prior export state.
    pub fn new_checked(root: &Path, name: &str, identity: &VolumeIdentity) -> std::io::Result<Self> {
        identity.check(root)?;
        if !std::fs::metadata(root)?.is_dir() {
            return Err(std::io::Error::other("The destination is not a directory"));
        }
        let lock = lock(root)?;
        identity.check(root)?;
        let journal = root.join(name);
        match std::fs::symlink_metadata(&journal) {
            Ok(_) => return Err(std::io::Error::other("Sync this device to recover its interrupted export before changing its image.")),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
            Err(error) => return Err(error),
        }
        Ok(Self {
            root: root.to_owned(),
            journal,
            stage: tempfile::Builder::new().prefix(STAGE_PREFIX).tempdir_in(root)
                .map_err(at("create a staging folder in", root))?,
            _lock: lock,
            root_handle: same_file::Handle::from_path(root)?,
        })
    }

    pub fn new(root: &Path, name: &str) -> std::io::Result<Self> {
        Self::new_bound(root, name, None)
    }

    /// [`Self::new`] for a destination whose volume was captured earlier.
    /// With `bound`, a root that is missing or no longer names that volume is
    /// refused before anything is created, locked, replayed or deleted there:
    /// a vanished mount path must never be re-created as an ordinary folder
    /// on another disk (#662). Without it the root is created as before.
    pub fn new_bound(root: &Path, name: &str, bound: Option<&VolumeIdentity>) -> std::io::Result<Self> {
        if bound.is_none() { create_dir_all(root)?; }
        let lock = lock_bound(root, bound)?;
        let journal = root.join(name);
        if journal.try_exists()? {
            Self::finish(root, &journal, FinishMode::Replay)?;
        }
        if let Some(volume) = bound { volume.check(root)?; }
        // Under the exclusive lock nothing else is using a stage, so any
        // left here belonged to an export that stopped or could not delete
        // it, and would otherwise hold a copy of the audio on the device.
        remove_leftovers(root);
        Ok(Self {
            root: root.to_owned(),
            journal,
            stage: tempfile::Builder::new()
                .prefix(STAGE_PREFIX)
                .tempdir_in(root)
                .map_err(at("create a staging folder in", root))?,
            _lock: lock,
            root_handle: same_file::Handle::from_path(root)?,
        })
    }

    pub fn check_root(&self) -> std::io::Result<()> {
        if !root_unchanged(&self.root, &self.root_handle)? {
            return Err(std::io::Error::other("The destination volume changed during publication"));
        }
        Ok(())
    }

    pub fn stage(&self) -> &Path {
        self.stage.path()
    }

    /// Missing staged files mean deletion. Paths are relative to root, and
    /// are the names the files are published under.
    pub fn commit(&self, paths: &[std::path::PathBuf]) -> std::io::Result<()> {
        self.commit_with_absent(paths, &std::collections::BTreeSet::new())
    }

    /// Publish while requiring selected targets to remain absent through the staging barriers.
    pub fn commit_with_absent(&self, paths: &[PathBuf], expected_absent: &std::collections::BTreeSet<PathBuf>) -> std::io::Result<()> {
        self.commit_with_absent_checked(paths, expected_absent, || Ok(()))
    }

    /// Check live inputs after the serial staging barriers and before publication.
    pub fn commit_with_absent_checked<E: From<std::io::Error>>(
        &self, paths: &[PathBuf], expected_absent: &std::collections::BTreeSet<PathBuf>,
        check: impl FnOnce() -> Result<(), E>,
    ) -> Result<(), E> {
        self.commit_with_staged_check(paths, expected_absent, |_, _, _| Ok(false), check).map(|_| ())
    }

    /// Refuse to start if a destination the caller found free is occupied.
    fn check_absent(&self, path: &Path) -> std::io::Result<()> {
        if path_entry_exists(&self.root.join(path))? {
            return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, format!(
                "Publication target appeared at {}; publication was not started", path.display()
            )));
        }
        Ok(())
    }

    /// `sync` may issue every pre-intent staging barrier itself, given the
    /// staged files and directories (children before parents, the stage last)
    /// relative to the stage. It returns `false` to leave them all to the
    /// serial flushes here.
    #[cfg(test)]
    fn commit_with_staged_sync(
        &self,
        paths: &[PathBuf],
        expected_absent: &std::collections::BTreeSet<PathBuf>,
        sync: impl FnOnce(&Self, &[PathBuf], &[PathBuf]) -> std::io::Result<bool>,
    ) -> std::io::Result<bool> {
        self.commit_with_staged_check(paths, expected_absent, sync, || Ok(()))
    }

    fn commit_with_staged_check<E: From<std::io::Error>>(
        &self,
        paths: &[PathBuf],
        expected_absent: &std::collections::BTreeSet<PathBuf>,
        sync: impl FnOnce(&Self, &[PathBuf], &[PathBuf]) -> std::io::Result<bool>,
        check: impl FnOnce() -> Result<(), E>,
    ) -> Result<bool, E> {
        self.check_root()?;
        validate_paths(paths)?;
        self.prepare_overlapping_moves(paths)?;
        let moves = Self::moves(self.stage.path())?;
        let mut entries = Vec::with_capacity(paths.len());
        let mut images = Vec::new();
        let mut directories = std::collections::BTreeSet::new();
        let mut inspected = std::collections::BTreeSet::new();
        for path in paths {
            // macOS creates AppleDouble companions on removable filesystems.
            // They are metadata, not part of the exported library, and can
            // disappear independently while publication is in progress.
            if is_appledouble(path) {
                continue;
            }
            let image = self.stage.path().join(path);
            let image_present = image.try_exists()?;
            let present = image_present || moves.contains_key(path);
            if image_present {
                images.push(path.clone());
            }
            let target = self.root.join(path);
            let had_target = if expected_absent.contains(path) {
                self.check_absent(path)?;
                false
            } else {
                target.try_exists()? && std::fs::metadata(&target)?.is_file()
            };
            entries.push(PublicationEntry {
                path: path.clone(),
                present,
                had_target: Some(had_target),
                exact: true,
            });
            let mut parent = path.parent();
            while let Some(dir) = parent {
                if inspected.insert(dir.to_path_buf()) && self.stage.path().join(dir).try_exists()? {
                    directories.insert(dir.to_path_buf());
                }
                parent = dir.parent();
            }
        }
        // Children before parents; the stage itself (the empty path) last.
        let directories: Vec<PathBuf> = directories.into_iter().rev().collect();
        // The images recorded in intent are exactly those synchronized.
        let staged_synced = sync(self, &images, &directories)?;
        if !staged_synced {
            for path in &images {
                let image = self.stage.path().join(path);
                std::fs::OpenOptions::new()
                    .write(true)
                    .open(&image)
                    .and_then(|file| flush(&file))
                    .map_err(at("flush", &image))?;
            }
            for directory in &directories {
                sync_dir(&self.stage.path().join(directory))?;
            }
        }
        self.check_root()?;
        if staged_synced {
            // The batch synchronized the images it was given: nothing may
            // have appeared, gone or moved in the stage since they were read.
            let captured: std::collections::BTreeSet<_> = images.iter().collect();
            for entry in &entries {
                if self.stage.path().join(&entry.path).try_exists()? != captured.contains(&entry.path) {
                    return Err(std::io::Error::other("Staged publication image presence changed before intent").into());
                }
            }
            if Self::moves(self.stage.path())? != moves {
                return Err(std::io::Error::other("Staged relocation changed before intent").into());
            }
        }
        write(
            &self.stage.path().join("publication.json"),
            &serde_json::to_vec(&entries).map_err(std::io::Error::from)?,
        )?;
        check()?;
        self.check_root()?;
        // The barriers and input check take time. Recheck reserved absences
        // just before the journal becomes visible to recovery.
        for path in paths.iter().filter(|path| expected_absent.contains(*path) && !is_appledouble(path)) {
            self.check_absent(path)?;
        }
        std::fs::rename(self.stage.path(), &self.journal).map_err(at("start publishing to", &self.root))?;
        sync_dir(&self.root)?;
        // This publisher still holds the lock and can apply its own intent
        // without interpreting FAT timestamps as evidence of a second writer.
        Self::finish(&self.root, &self.journal, FinishMode::Publish)?;
        Ok(staged_synced)
    }

    pub fn recover(root: &Path, name: &str) -> std::io::Result<()> {
        Self::recover_bound(root, name, None)
    }

    /// [`Self::recover`] bound to a captured volume; see
    /// [`Self::finalize_pending_bound`].
    pub fn recover_bound(root: &Path, name: &str, bound: Option<&VolumeIdentity>) -> std::io::Result<()> {
        Self::with_pending(root, name, bound, |journal| Self::finish(root, journal, FinishMode::Replay))
    }

    /// Let a format owner repair a specifically authenticated retained state
    /// under the same write lock as ordinary replay. Returning false preserves
    /// the existing replay and refusal behavior.
    pub fn recover_with(
        root: &Path,
        name: &str,
        repair: impl FnOnce(&PendingRecovery<'_>) -> std::io::Result<bool>,
    ) -> std::io::Result<()> {
        Self::recover_with_bound(root, name, None, repair)
    }

    /// [`Self::recover_with`] bound to a captured volume.
    pub fn recover_with_bound(
        root: &Path,
        name: &str,
        bound: Option<&VolumeIdentity>,
        repair: impl FnOnce(&PendingRecovery<'_>) -> std::io::Result<bool>,
    ) -> std::io::Result<()> {
        if let Some(volume) = bound { volume.check(root)?; }
        if !root.join(name).try_exists()? { return Ok(()); }
        // Capture before waiting for the lock: a mount-path replacement must
        // not bind restoration to a different directory after that wait.
        let expected_root = same_file::Handle::from_path(root)?;
        Self::with_pending(root, name, bound, |journal| {
            if !root_unchanged(root, &expected_root)? {
                return Err(std::io::Error::other("Destination volume changed during recovery"));
            }
            let pending = PendingRecovery { root, journal, root_handle: expected_root, journal_handle: same_file::Handle::from_path(journal)? };
            if repair(&pending)? { Ok(()) } else { Self::finish(root, journal, FinishMode::Replay) }
        })
    }

    fn with_pending(
        root: &Path,
        name: &str,
        bound: Option<&VolumeIdentity>,
        apply: impl FnOnce(&Path) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        if let Some(volume) = bound { volume.check(root)?; }
        let journal = root.join(name);
        if journal.try_exists()? {
            let _lock = lock_bound(root, bound)?;
            if journal.try_exists()? { apply(&journal)?; }
        }
        Ok(())
    }

    /// Settles an interrupted publication that [`DeviceChanged`] stops from
    /// being replayed, so the device can be written again, leaving the
    /// device's files from one generation.
    ///
    /// Publication runs in the journal's order, so the last file the other
    /// writer changed tells which generation it saw. If that file had
    /// already been published, the writer saw the new one: the rest of the
    /// publication is finished. If it had not, the writer saw the earlier
    /// one: the publication is rolled back, every file it replaced or
    /// removed put back and every file it created where there was none
    /// removed. Either way the other writer's files are left as it wrote
    /// them. A SQLite `-wal` or `-shm` belongs to the database beside it, so
    /// it is left only when that database is the other writer's, and is
    /// otherwise moved out of the way; nor is the device's earlier one put
    /// back beside the other writer's database. A publication still awaiting
    /// its own verification is settled the same way: once another writer has
    /// written over it, the journal is retired either way, with the device's
    /// earlier versions kept.
    ///
    /// The journal's record is kept as `keep/publication.json`, and whatever
    /// the settling moves off the device under `keep/` in the device's own
    /// tree: the device's earlier versions under `keep/previous`, and other
    /// writers' files that had to move under `keep/theirs`. `keep` must be
    /// on the same file system as `root`. Returns the paths left as the
    /// other writer wrote them, or `None` when there was no journal.
    pub fn set_aside(root: &Path, name: &str, keep: &Path) -> std::io::Result<Option<Vec<PathBuf>>> {
        Self::set_aside_bound(root, name, keep, None)
    }

    /// [`Self::set_aside`] bound to a captured volume. `keep` is under `root`.
    #[allow(clippy::too_many_lines, reason = "one settling pass over the journal")]
    pub fn set_aside_bound(root: &Path, name: &str, keep: &Path, bound: Option<&VolumeIdentity>) -> std::io::Result<Option<Vec<PathBuf>>> {
        if let Some(volume) = bound { volume.check(root)?; }
        let journal = root.join(name);
        if !journal.try_exists()? {
            return Ok(None);
        }
        let _lock = lock_bound(root, bound)?;
        if !journal.try_exists()? {
            return Ok(None);
        }
        let record = journal.join("publication.json");
        let bytes = std::fs::read(&record).map_err(at("read the interrupted publication record", &record))?;
        let entries: Vec<PublicationEntry> = serde_json::from_slice::<Vec<PublicationEntry>>(&bytes)?
            .into_iter()
            .filter(|entry| !is_appledouble(&entry.path))
            .map(|entry| PublicationEntry { path: publish_as(&journal, &entry), exact: true, ..entry })
            .collect();
        let rollback_journals = rollback_journal_guards(&journal, &entries);
        check_rollback_journal_guards(root, &rollback_journals)?;
        create_dir_all(keep).map_err(at("create the folder", keep))?;
        write(&keep.join("publication.json"), &bytes)?;
        let since = published_at(&journal)?;
        let changed: Vec<bool> = entries
            .iter()
            .map(|entry| written_since(&root.join(&entry.path), since))
            .collect::<std::io::Result<_>>()?;
        let base_of = |entry: &PublicationEntry| sqlite_companion_of(&entry.path).and_then(|base| entries.iter().position(|e| e.path == base));
        let published = |entry: &PublicationEntry| !journal.join(&entry.path).try_exists().unwrap_or(true);
        let forward = entries
            .iter()
            .zip(&changed)
            .rfind(|(entry, changed)| **changed && entry.present && base_of(entry).is_none())
            .is_none_or(|(entry, _)| published(entry));
        // What stays as the other writer left it.
        let theirs: Vec<bool> = entries
            .iter()
            .zip(&changed)
            .map(|(entry, this)| *this && base_of(entry).is_none_or(|base| changed[base]))
            .collect();
        let move_away = |path: &Path, under: &str| -> std::io::Result<()> {
            let to = keep.join(under).join(path);
            if let Some(parent) = to.parent() {
                create_dir_all(parent)?;
            }
            rename(&root.join(path), &to).map_err(at("move aside", &root.join(path)))
        };
        let kept_paths: Vec<PathBuf> = entries.iter().zip(&theirs).filter(|(_, t)| **t).map(|(e, _)| e.path.clone()).collect();
        check_rollback_journal_guards(root, &rollback_journals)?;
        // The device's earlier version of what stays theirs is kept.
        for path in &kept_paths {
            let previous = journal.join(".previous").join(path);
            if previous.try_exists()? {
                let to = keep.join("previous").join(path);
                if let Some(parent) = to.parent() {
                    create_dir_all(parent)?;
                }
                rename(&previous, &to).map_err(at("keep", &previous))?;
            }
        }
        // A companion whose database is not the other writer's.
        for (entry, (changed, theirs)) in entries.iter().zip(changed.iter().zip(&theirs)) {
            if *changed && !*theirs {
                move_away(&entry.path, "theirs")?;
            }
        }
        if forward {
            // Finish the rest as a run's own publication would.
            let rest: Vec<PublicationEntry> = entries
                .iter()
                .zip(&theirs)
                .filter(|(_, theirs)| !**theirs)
                .map(|(entry, _)| PublicationEntry { path: entry.path.clone(), present: entry.present, had_target: entry.had_target, exact: true })
                .collect();
            write(&record, &serde_json::to_vec(&rest)?)?;
            Self::finish(root, &journal, FinishMode::Publish)?;
            // A retained publication stops short of retiring its journal
            // until it is verified. The other writer has already taken the
            // new generation as its own, so there is nothing left to verify
            // it against: its earlier versions are kept with the rest and the
            // journal retired, or the device could never be written again.
            if journal.try_exists()? {
                move_into(&journal.join(".previous"), &keep.join("previous"))?;
                check_rollback_journal_guards(root, &rollback_journals)?;
                Self::retire(root, &journal)?;
            }
        } else {
            // A companion whose database stays as the other writer left it.
            let beside_theirs = |entry: &PublicationEntry| base_of(entry).is_some_and(|base| theirs[base]);
            for (entry, theirs) in entries.iter().zip(&theirs).rev() {
                if *theirs {
                    continue;
                }
                recheck_rollback_journals_at_catalog(root, &rollback_journals, &entry.path)?;
                let target = root.join(&entry.path);
                let previous = journal.join(".previous").join(&entry.path);
                if previous.try_exists()? && beside_theirs(entry) {
                    // The earlier database's WAL would be replayed into the
                    // other writer's: it is kept with the device's earlier
                    // versions instead.
                    let to = keep.join("previous").join(&entry.path);
                    if let Some(parent) = to.parent() {
                        create_dir_all(parent)?;
                    }
                    rename(&previous, &to).map_err(at("keep", &previous))?;
                } else if previous.try_exists()? {
                    if let Some(parent) = target.parent() {
                        create_dir_all(parent)?;
                    }
                    rename(&previous, &target).map_err(at("put back", &target))?;
                    sync_dir(target.parent().unwrap_or(root))?;
                } else if entry.present && entry.had_target == Some(false) && published(entry) && target.try_exists()? {
                    // Published where the device had nothing.
                    in_stored_form(&target, |p| std::fs::remove_file(p)).map_err(at("remove", &target))?;
                }
            }
            // As `finish` retires a journal: out of the way first, then deleted.
            let discarded = tempfile::Builder::new().prefix(RETIRED_PREFIX).tempdir_in(root)?;
            std::fs::rename(&journal, discarded.path().join("set-aside"))
                .map_err(at("set aside the interrupted publication on", root))?;
            sync_dir(root)?;
            let _ = remove_tree(discarded.path());
        }
        sync_dir(keep)?;
        Ok(Some(kept_paths))
    }

    #[allow(clippy::too_many_lines, reason = "one ordered roll-forward over the journal")]
    fn finish(root: &Path, journal: &Path, mode: FinishMode) -> std::io::Result<()> {
        if journal.join(".rollback").try_exists()? { return Self::rollback_at(root, journal); }
        let record = journal.join("publication.json");
        let entries: Vec<PublicationEntry> = serde_json::from_slice(
            &std::fs::read(&record).map_err(at("read the interrupted publication record", &record))?,
        )?;
        validate_paths(
            &entries
                .iter()
                .map(|entry| entry.path.clone())
                .collect::<Vec<_>>(),
        )?;
        let entries: Vec<PublicationEntry> = entries
            .into_iter()
            .map(|entry| PublicationEntry { path: publish_as(journal, &entry), exact: true, ..entry })
            .collect();
        let rollback_journals = rollback_journal_guards(journal, &entries);
        check_rollback_journal_guards(root, &rollback_journals)?;
        let moves = Self::moves(journal)?;
        let incomplete = journal.join(".incomplete");
        if incomplete.try_exists()? {
            return Err(std::io::Error::other(format!(
                "Publication image was lost for {}; recovery data was retained",
                String::from_utf8_lossy(&std::fs::read(incomplete)?)
            )));
        }
        if mode == FinishMode::Replay {
            check_external_changes(root, journal, &entries)?;
        }
        let root_handle = same_file::Handle::from_path(root)?;
        // The previous generation stays inside the journal until every new
        // image is in place. All moves are within one filesystem, so a large
        // audio file is published with atomic renames instead of being copied
        // over the USB a second time. Every intermediate state is recognizable
        // and recovery always rolls forward.
        let publish = |entry: &PublicationEntry| -> std::io::Result<()> {
            if !root_unchanged(root, &root_handle)? {
                return Err(std::io::Error::other("Destination volume changed during publication"));
            }
            recheck_rollback_journals_at_catalog(root, &rollback_journals, &entry.path)?;
            let image = journal.join(&entry.path);
            let target = root.join(&entry.path);
            if let Some(from) = moves.get(&entry.path) {
                let source = root.join(from);
                if source.try_exists()? && !target.try_exists()? {
                    if let Some(parent) = target.parent() { create_dir_all(parent)?; }
                    rename(&source, &target)?;
                    sync_dir(source.parent().unwrap_or(root))?;
                    sync_dir(target.parent().unwrap_or(root))?;
                } else if source.try_exists()? || !target.try_exists()? {
                    return Err(std::io::Error::other("Relocated audio is ambiguous; recovery data retained"));
                }
                return Ok(());
            }
            let previous = journal.join(".previous").join(&entry.path);
            if is_appledouble(&entry.path) {
                // Older journals included these transient files. Preserve an
                // existing target; if it was moved aside before a crash,
                // restore it. Never let a sidecar block real library recovery.
                if !target.try_exists()? && previous.try_exists()? {
                    if let Some(parent) = target.parent() {
                        create_dir_all(parent)?;
                    }
                    rename(&previous, &target).map_err(at("restore", &target))?;
                    sync_dir(target.parent().unwrap_or(root))?;
                }
                return Ok(());
            }
            if entry.present {
                if image.try_exists()? {
                    if entry.had_target == Some(true)
                        && !target.try_exists()?
                        && !previous.try_exists()?
                    {
                        return Err(std::io::Error::other(format!(
                            "Publication target vanished at {}; recovery data was retained",
                            entry.path.display()
                        )));
                    }
                    let target_exists = if entry.had_target == Some(false) {
                        path_entry_exists(&target)?
                    } else {
                        target.try_exists()?
                    };
                    if target_exists {
                        if target.is_dir() {
                            return Err(std::io::Error::new(std::io::ErrorKind::IsADirectory, format!(
                                "Publication target is a directory: {}",
                                entry.path.display()
                            )));
                        }
                        if previous.try_exists()? {
                            return Err(std::io::Error::other(format!(
                                "Publication conflict at {}; recovery data was retained",
                                entry.path.display()
                            )));
                        }
                        if entry.had_target == Some(false) {
                            return Err(std::io::Error::other(format!(
                                "Publication target appeared at {}; recovery data was retained",
                                entry.path.display()
                            )));
                        }
                        if let Some(parent) = previous.parent() {
                            create_dir_all(parent)?;
                        }
                        rename(&target, &previous).map_err(at("set aside the previous", &target))?;
                        sync_dir(target.parent().unwrap_or(root))?;
                    }
                    if let Some(parent) = target.parent() {
                        create_dir_all(parent).map_err(at("create the folder", parent))?;
                    }
                    rename(&image, &target).map_err(at("publish", &target))?;
                    sync_dir(target.parent().unwrap_or(root))?;
                } else if !target.try_exists()?
                    || (entry.had_target == Some(true) && !previous.try_exists()?)
                {
                    // A lost new image must never silently become a deletion.
                    // Mark this journal before restoring the old file, so a
                    // later recovery cannot mistake that old file for a
                    // successfully published new image.
                    write(&incomplete, entry.path.to_string_lossy().as_bytes())?;
                    if previous.try_exists()? && !target.try_exists()? {
                        if let Some(parent) = target.parent() {
                            create_dir_all(parent)?;
                        }
                        copy(&previous, &target)?;
                    }
                    return Err(std::io::Error::other(format!(
                        "Missing publication image {}; the previous file was restored",
                        entry.path.display()
                    )));
                }
            } else if target.try_exists()? {
                if entry.had_target == Some(false) {
                    return Err(std::io::Error::other(format!(
                        "Publication target appeared at {}; recovery data was retained",
                        entry.path.display()
                    )));
                }
                if previous.try_exists()? {
                    return Err(std::io::Error::other(format!(
                        "Publication conflict at {}; recovery data was retained",
                        entry.path.display()
                    )));
                }
                if let Some(parent) = previous.parent() {
                    create_dir_all(parent)?;
                }
                rename(&target, &previous).map_err(at("remove", &target))?;
                sync_dir(target.parent().unwrap_or(root))?;
            }
            Ok(())
        };
        for entry in &entries {
            publish(entry).map_err(|error| {
                // Every failure names the file it was publishing.
                if error.to_string().contains(&*entry.path.to_string_lossy()) {
                    error
                } else {
                    at("publish", &entry.path)(error)
                }
            })?;
        }
        if mode != FinishMode::Verified && journal.join(".verification-required").try_exists()? { return Ok(()); }
        check_rollback_journal_guards(root, &rollback_journals)?;
        // Retire the verification marker atomically with the recovery images.
        Self::retire(root, journal)
    }

    fn retire(root: &Path, journal: &Path) -> std::io::Result<()> {
        // Remove the commit intent atomically BEFORE deleting its images.
        // A crash during cleanup must never replay a missing image as deletion.
        let discarded = tempfile::Builder::new().prefix(RETIRED_PREFIX).tempdir_in(root)?;
        std::fs::rename(journal, discarded.path().join("completed"))
            .map_err(at("finish publishing to", root))?;
        if let Err(error) = sync_dir(root) {
            // Until retirement is durable, a crash may resurrect the journal.
            // Keep its images instead of deleting them during TempDir::drop.
            let _retained = discarded.keep();
            return Err(error);
        }
        // `TempDir`'s own cleanup cannot delete names exFAT lists in another
        // form; whatever this leaves, the next publication clears.
        let _ = remove_tree(discarded.path());
        Ok(())
    }
}

/// Moves every file under `from` to the same place under `to`, merging into
/// folders that already exist there. Both are on one file system.
fn move_into(from: &Path, to: &Path) -> std::io::Result<()> {
    if !from.try_exists()? {
        return Ok(());
    }
    if from.is_dir() {
        create_dir_all(to).map_err(at("create the folder", to))?;
        for entry in std::fs::read_dir(from).map_err(at("read the folder", from))? {
            let entry = entry?;
            move_into(&entry.path(), &to.join(entry.file_name()))?;
        }
        return Ok(());
    }
    if let Some(parent) = to.parent() {
        create_dir_all(parent)?;
    }
    rename(from, to).map_err(at("keep", from))
}

impl Drop for Publication {
    fn drop(&mut self) {
        // A stage that was not committed; see `remove_tree` for why
        // `TempDir`'s own cleanup is not enough on a stick.
        let _ = remove_tree(self.stage.path());
    }
}

/// The name a journal entry is published under. A journal written before
/// entries were exact carries the staging directory's listing, which on a
/// FAT32 or exFAT stick mounted by macOS is NFD although the image was
/// written in NFC; publishing under the listed form would name the file
/// differently from both databases, and renaming from it fails. Take the
/// NFC form whenever the image or the set-aside file answers to it, which
/// on those drivers it always does, and the listed form otherwise.
fn publish_as(journal: &Path, entry: &PublicationEntry) -> PathBuf {
    if entry.exact {
        return entry.path.clone();
    }
    let nfc = nfc_path(&entry.path);
    let answers = |path: &Path| journal.join(path).exists() || journal.join(".previous").join(path).exists();
    if nfc != entry.path && answers(&nfc) { nfc } else { entry.path.clone() }
}

/// The database a SQLite `-wal` or `-shm` file belongs to.
fn sqlite_companion_of(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    let base = name.strip_suffix("-wal").or_else(|| name.strip_suffix("-shm"))?;
    Some(path.with_file_name(base))
}

/// Older intents did not name rollback journals. Protect a database's journal
/// unless the intent owns the companion as a file to restore or remove.
fn rollback_journal_guards(publication: &Path, entries: &[PublicationEntry]) -> Vec<PathBuf> {
    let mut journals = std::collections::BTreeMap::new();
    let mut databases = Vec::new();
    for entry in entries {
        if is_appledouble(&entry.path) { continue; }
        match entry.path.extension().and_then(|ext| ext.to_str()) {
            Some("db") => databases.push(publish_as(publication, entry)),
            Some("db-journal") => {
                journals.insert(publish_as(publication, entry), !entry.present && entry.had_target == Some(false));
            }
            _ => {}
        }
    }
    for database in databases {
        journals.entry(database.with_extension("db-journal")).or_insert(true);
    }
    journals.into_iter().filter_map(|(path, guard)| guard.then_some(path)).collect()
}

/// Leave a live rollback journal and its database together until its writer settles it.
fn check_rollback_journal_guards(root: &Path, journals: &[PathBuf]) -> std::io::Result<()> {
    for journal in journals {
        if path_entry_exists(&root.join(journal))? {
            return Err(std::io::Error::new(std::io::ErrorKind::WouldBlock, format!(
                "SQLite rollback journal appeared at {}; recovery data was retained", journal.display()
            )));
        }
    }
    Ok(())
}

// Moving staged media can take time. Check again at each catalog boundary.
fn recheck_rollback_journals_at_catalog(root: &Path, journals: &[PathBuf], path: &Path) -> std::io::Result<()> {
    if matches!(path.extension().and_then(|ext| ext.to_str()), Some("db" | "pdb")) {
        check_rollback_journal_guards(root, journals)?;
    }
    Ok(())
}

/// Stages and retired journals a previous run left at `root`. Best effort:
/// a leftover that will not go is no reason to refuse this export.
fn remove_leftovers(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let ours = name.to_str().is_some_and(|n| n.starts_with(STAGE_PREFIX) || n.starts_with(RETIRED_PREFIX));
        if ours && entry.file_type().is_ok_and(|t| t.is_dir()) {
            let _ = remove_tree(&entry.path());
        }
    }
}

fn is_appledouble(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("._"))
}

/// Check all real paths before replay so a late conflict cannot cause another
/// partially applied pass over a device that has changed since publication.
fn check_external_changes(
    root: &Path,
    journal: &Path,
    entries: &[PublicationEntry],
) -> std::io::Result<()> {
    let since = published_at(journal)?;
    for entry in entries {
        if is_appledouble(&entry.path) {
            continue;
        }
        let target = root.join(&entry.path);
        if !written_since(&target, since)? {
            continue;
        }
        let image = journal.join(&entry.path);
        let sealed = journal.join(".sealed").join(&entry.path);
        let previous = journal.join(".previous").join(&entry.path);
        let expected = if sealed.try_exists()? {
            Some(sealed.as_path())
        } else if entry.present && image.try_exists()? {
            Some(image.as_path())
        } else if previous.try_exists()? {
            Some(previous.as_path())
        } else {
            None
        };
        if !expected.is_some_and(|path| same_file_contents(&target, path).unwrap_or(false)) {
            return Err(std::io::Error::other(DeviceChanged { path: entry.path.clone() }));
        }
    }
    Ok(())
}

/// When a journal's publication began, with two seconds' grace for the
/// coarsest file system clock (FAT).
fn published_at(journal: &Path) -> std::io::Result<std::time::SystemTime> {
    std::fs::metadata(journal.join("publication.json"))?
        .modified()?
        .checked_add(Duration::from_secs(2))
        .ok_or_else(|| std::io::Error::other("Invalid publication timestamp"))
}

fn path_entry_exists(path: &Path) -> std::io::Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Whether `target` was written after `since`: by another writer, since a
/// publication's own images keep the time they were staged.
fn written_since(target: &Path, since: std::time::SystemTime) -> std::io::Result<bool> {
    if !target.try_exists().map_err(at("check", target))? {
        return Ok(false);
    }
    Ok(std::fs::metadata(target).and_then(|m| m.modified()).map_err(at("check", target))? > since)
}

fn same_file_contents(left: &Path, right: &Path) -> std::io::Result<bool> {
    let mut left = std::fs::File::open(left)?;
    let mut right = std::fs::File::open(right)?;
    if left.metadata()?.len() != right.metadata()?.len() {
        return Ok(false);
    }
    let mut left_buffer = [0; 16 * 1024];
    let mut right_buffer = [0; 16 * 1024];
    loop {
        let count = left.read(&mut left_buffer)?;
        if count == 0 {
            return Ok(true);
        }
        right.read_exact(&mut right_buffer[..count])?;
        if left_buffer[..count] != right_buffer[..count] {
            return Ok(false);
        }
    }
}

fn validate_paths(paths: &[std::path::PathBuf]) -> std::io::Result<()> {
    if paths.iter().any(|p| {
        p.as_os_str().is_empty()
            || p.components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
    }) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "publication paths must be relative",
        ));
    }
    Ok(())
}

/// Hold after recovery while inspecting/importing a device. Export publishers
/// use the matching exclusive lock for the whole operation.
pub fn read_lock(root: &Path) -> std::io::Result<std::fs::File> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join(".rbxport-write.lock"))?;
    fs2::FileExt::lock_shared(&file)?;
    Ok(file)
}

/// [`read_lock`] for a stick whose volume was captured earlier: refuses a
/// `root` that is gone or names another volume before the lock file is
/// created, and again once the lock is held, so a replaced mount path does
/// not gain a lock file from a job that reserved the original (#662).
pub fn read_lock_bound(root: &Path, volume: &VolumeIdentity) -> std::io::Result<std::fs::File> {
    volume.check(root)?;
    let file = read_lock(root)?;
    volume.check(root)?;
    Ok(file)
}

/// Read-only lease against our writer. Discovery never creates a lock file.
pub fn read_lease(root: &Path) -> std::io::Result<Option<std::fs::File>> {
    let file = match std::fs::File::open(root.join(".rbxport-write.lock")) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    fs2::FileExt::lock_shared(&file)?;
    Ok(Some(file))
}

/// [`read_lease`] that does not wait: `Ok(None)` for no lock file, and
/// `ErrorKind::WouldBlock` when a writer holds the device, as an export does
/// from its start to its end (which can be over an hour with conversion).
pub fn try_read_lease(root: &Path) -> std::io::Result<Option<std::fs::File>> {
    let file = match std::fs::File::open(root.join(".rbxport-write.lock")) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    match fs2::FileExt::try_lock_shared(&file) {
        Ok(()) => Ok(Some(file)),
        Err(e) if e.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
            Err(std::io::Error::new(std::io::ErrorKind::WouldBlock, "the device is being written"))
        }
        Err(e) => Err(e),
    }
}

/// [`lock`], first and again after taking it, refusing a `root` that is gone
/// or names another volume than `bound` captured. A refusal before the lock
/// creates nothing on the path; the second check catches a swap during the wait.
fn lock_bound(root: &Path, bound: Option<&VolumeIdentity>) -> std::io::Result<std::fs::File> {
    if let Some(volume) = bound { volume.check(root)?; }
    let file = lock(root)?;
    if let Some(volume) = bound { volume.check(root)?; }
    Ok(file)
}

fn lock(root: &Path) -> std::io::Result<std::fs::File> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join(".rbxport-write.lock"))
        .map_err(at("open the write lock on", root))?;
    fs2::FileExt::lock_exclusive(&file).map_err(at("lock", root))?;
    Ok(file)
}

/// The publication names that can overlap an audio relocation source.
/// Normalized keys only narrow candidates: aliases are confirmed on the actual
/// filesystem, so disjoint names on case-sensitive hosts remain zero-copy.
pub struct RelocationPaths<'a> {
    named: std::collections::BTreeMap<std::ffi::OsString, Vec<&'a Path>>,
}

impl<'a> RelocationPaths<'a> {
    pub fn new(paths: &'a [PathBuf]) -> std::io::Result<Self> {
        validate_paths(paths)?;
        let mut named: std::collections::BTreeMap<_, Vec<_>> = std::collections::BTreeMap::new();
        for path in paths { named.entry(Self::alias_key(path)).or_default().push(path.as_path()); }
        Ok(Self { named })
    }

    fn alias_key(path: &Path) -> std::ffi::OsString {
        let normalized = nfc_path(path);
        normalized.to_str().map_or_else(
            || normalized.as_os_str().to_ascii_lowercase(),
            |text| std::ffi::OsString::from(text.to_lowercase()),
        )
    }

    /// Observe existing staged images when available. Before staging, the
    /// caller supplies the complete planned publication names to `new`.
    pub fn overlaps(&self, root: &Path, stage: Option<&Path>, from: &Path) -> std::io::Result<bool> {
        validate_paths(&[from.to_path_buf()])?;
        let candidates = self.named.get(&Self::alias_key(from));
        if candidates.is_some_and(|paths| paths.contains(&from))
            || stage.map(|stage| stage.join(from).try_exists()).transpose()?.unwrap_or(false) {
            return Ok(true);
        }
        // A deletion has no staged image. Inspect only possible aliases,
        // never every selected audio path.
        for path in candidates.into_iter().flatten() {
            match same_root(&root.join(from), &root.join(path)) {
                Ok(true) => return Ok(true),
                Ok(false) => {},
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
                Err(error) => return Err(error),
            }
        }
        Ok(false)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn create_dir_all_makes_every_missing_level_and_is_repeatable() {
        let root = tempfile::tempdir().unwrap();
        let deep = root.path().join("PIONEER/USBANLZ/P001/0001");
        create_dir_all(&deep).unwrap();
        assert!(deep.is_dir());
        create_dir_all(&deep).unwrap();
        assert!(deep.is_dir());
    }

    #[test]
    fn sync_dirs_accepts_none_one_or_many_and_fails_for_a_missing_directory() {
        let root = tempfile::tempdir().unwrap();
        let a = root.path().join("a");
        let b = root.path().join("b");
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        sync_dirs(&[]).unwrap();
        sync_dirs(&[&a]).unwrap();
        sync_dirs(&[&a, &b, root.path()]).unwrap();
        let missing = root.path().join("missing");
        assert!(sync_dirs(&[&missing, &a]).is_err());
        assert!(sync_dirs(&[&a, &missing]).is_err());
    }

    #[test]
    fn a_non_waiting_read_lease_does_not_create_a_lock_or_bypass_a_writer() {
        let dir = tempfile::tempdir().unwrap();
        assert!(try_read_lease(dir.path()).unwrap().is_none());
        let lock_path = dir.path().join(".rbxport-write.lock");
        assert!(!lock_path.exists(), "discovery must stay read-only");

        let first = read_lock(dir.path()).unwrap();
        let second = try_read_lease(dir.path()).unwrap().unwrap();
        let writer = std::fs::OpenOptions::new().read(true).write(true).open(lock_path).unwrap();
        assert!(fs2::FileExt::try_lock_exclusive(&writer).is_err());
        drop(first);
        assert!(fs2::FileExt::try_lock_exclusive(&writer).is_err(), "the non-waiting reader must keep its shared lease");
        drop(second);
        fs2::FileExt::try_lock_exclusive(&writer).unwrap();
        assert_eq!(try_read_lease(dir.path()).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
        drop(writer);
        assert!(try_read_lease(dir.path()).unwrap().is_some());
    }

    #[cfg(unix)]
    fn handle_description(handle: &same_file::Handle) -> String {
        use std::os::unix::fs::MetadataExt;
        let metadata = handle.as_file().metadata().unwrap();
        format!("dev {} ino {}", metadata.dev(), metadata.ino())
    }

    #[cfg(windows)]
    fn handle_description(handle: &same_file::Handle) -> String {
        let info = winapi_util::file::information(handle.as_file()).unwrap();
        format!("volume {} file index {}", info.volume_serial_number(), info.file_index())
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn destination_file_identity_matches_hardlinks_and_distinguishes_equal_content() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first.bin");
        let alias = dir.path().join("alias.bin");
        let other = dir.path().join("other.bin");
        std::fs::write(&first, b"same bytes").unwrap();
        std::fs::hard_link(&first, &alias).unwrap();
        std::fs::write(&other, b"same bytes").unwrap();
        let key = |path: &Path| file_identity(&std::fs::File::open(path).unwrap()).unwrap();
        assert_eq!(key(&first), key(&alias));
        assert_ne!(key(&first), key(&other));
    }

    // Interleave replacement at the private phases, not with a timing race:
    // the production capture/check still open exactly one handle per phase.
    #[cfg(any(unix, windows))]
    #[test]
    fn destination_start_description_uses_the_opened_object() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("selected");
        std::fs::create_dir(&root).unwrap();
        write_file(&root.join("marker"), b"A");
        let handle = same_file::Handle::from_path(&root).unwrap();
        let expected = handle_description(&handle);
        std::fs::rename(&root, dir.path().join("A")).unwrap();
        std::fs::create_dir(&root).unwrap();
        write_file(&root.join("marker"), b"B");
        let identity = VolumeIdentity::from_handle(handle);
        let current = same_file::Handle::from_path(&root).unwrap();
        let now = handle_description(&current);
        assert_ne!(expected, now);
        let error = identity.check(&root).unwrap_err().to_string();
        assert_eq!(error, format!("The destination changed since export started (at start: {expected}; now: {now})"));
        assert_eq!(std::fs::read(dir.path().join("A/marker")).unwrap(), b"A");
        assert_eq!(std::fs::read(root.join("marker")).unwrap(), b"B");
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn destination_current_description_uses_the_compared_object() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("selected");
        std::fs::create_dir(&root).unwrap();
        write_file(&root.join("marker"), b"A");
        let identity = VolumeIdentity::capture(&root).unwrap();
        let start = handle_description(&identity.handle);
        std::fs::rename(&root, dir.path().join("A")).unwrap();
        std::fs::create_dir(&root).unwrap();
        write_file(&root.join("marker"), b"B");
        let current = same_file::Handle::from_path(&root).unwrap();
        let expected = handle_description(&current);
        std::fs::rename(&root, dir.path().join("B")).unwrap();
        std::fs::create_dir(&root).unwrap();
        write_file(&root.join("marker"), b"C");
        let replacement = same_file::Handle::from_path(&root).unwrap();
        assert_ne!(expected, handle_description(&replacement));
        let error = identity.check_handle(&current).unwrap_err().to_string();
        assert_eq!(error, format!("The destination changed since export started (at start: {start}; now: {expected})"));
        // The current selected spelling now names C, not the object compared.
        identity.check_handle(&identity.handle).unwrap();
        for name in ["A", "B"] {
            assert_eq!(std::fs::read(dir.path().join(name).join("marker")).unwrap(), name.as_bytes());
        }
        assert_eq!(std::fs::read(root.join("marker")).unwrap(), b"C");
    }

    #[cfg(unix)]
    #[test]
    fn destination_aliases_keep_identity_until_they_name_another_object() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("A");
        let b = dir.path().join("B");
        let alias = dir.path().join("alias");
        for (root, marker) in [(&a, b"A"), (&b, b"B")] {
            std::fs::create_dir(root).unwrap();
            write_file(&root.join("marker"), marker);
        }
        std::os::unix::fs::symlink(&a, &alias).unwrap();
        let identity = VolumeIdentity::capture(&alias).unwrap();
        let expected = handle_description(&identity.handle);
        identity.check(&a.join(".")).unwrap();
        std::fs::create_dir(a.join("child")).unwrap();
        identity.check(&alias.join("child/..")).unwrap();
        std::fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink(&a, &alias).unwrap();
        identity.check(&alias).unwrap();
        std::fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink(&b, &alias).unwrap();
        assert!(identity.check(&alias).is_err());
        assert_eq!(describe(&identity.handle), expected);
        assert_eq!(std::fs::read(a.join("marker")).unwrap(), b"A");
        assert_eq!(std::fs::read(b.join("marker")).unwrap(), b"B");
    }

    #[cfg(windows)]
    #[test]
    fn destination_diagnostic_failure_does_not_change_the_guard() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("selected");
        std::fs::create_dir(&root).unwrap();
        let mut identity = VolumeIdentity::capture(&root).unwrap();
        identity.seen = windows_description(Err(std::io::ErrorKind::PermissionDenied.into()));
        assert_eq!(identity.seen, "identity unavailable");
        identity.check(&root).unwrap();
        std::fs::rename(&root, dir.path().join("original")).unwrap();
        std::fs::create_dir(&root).unwrap();
        let error = identity.check(&root).unwrap_err().to_string();
        assert!(error.starts_with("The destination changed since export started (at start: identity unavailable; now: volume "));
    }

    #[test]
    fn an_unchanged_destination_keeps_its_identity_while_files_are_written() {
        let dir = tempfile::tempdir().unwrap();
        let identity = VolumeIdentity::capture(dir.path()).unwrap();
        identity.check(dir.path()).unwrap();
        std::fs::create_dir(dir.path().join("PIONEER")).unwrap();
        std::fs::write(dir.path().join("PIONEER/export.pdb"), b"x").unwrap();
        identity.check(dir.path()).unwrap();
        identity.check(&dir.path().join("PIONEER/..")).unwrap();
    }

    #[test]
    fn a_replaced_destination_reports_both_identities() {
        let dir = tempfile::tempdir().unwrap();
        let usb = dir.path().join("usb");
        std::fs::create_dir(&usb).unwrap();
        let identity = VolumeIdentity::capture(&usb).unwrap();
        std::fs::rename(&usb, dir.path().join("original")).unwrap();
        std::fs::create_dir(&usb).unwrap();
        let message = identity.check(&usb).unwrap_err().to_string();
        assert!(message.starts_with("The destination changed since export started"), "{message}");
        assert!(message.contains("at start:") && message.contains("now:"), "{message}");
    }

    #[cfg(unix)]
    #[test]
    fn only_an_unsupported_directory_flush_is_optional() {
        assert!(unsupported(&std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "directory fsync is unsupported",
        )));
        assert!(!unsupported(&std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "permission denied",
        )));
    }

    /// A filesystem without `F_FULLFSYNC` (exFAT on macOS) answers ENOTSUP;
    /// the file is flushed with `fsync` instead of failing the write (#283).
    #[cfg(target_vendor = "apple")]
    #[test]
    fn a_file_flush_the_filesystem_lacks_falls_back_to_fsync() {
        let dir = tempfile::tempdir().unwrap();
        let file = std::fs::File::create(dir.path().join("exportLibrary.db")).unwrap();
        let mut asked = false;
        flush_with(&file, |_| {
            asked = true;
            Err(std::io::Error::from_raw_os_error(45))
        })
        .unwrap();
        assert!(asked);
        flush_with(&file, |_| Err(std::io::Error::from_raw_os_error(102))).unwrap();
    }

    #[cfg(target_vendor = "apple")]
    #[test]
    fn interrupted_plain_flush_retries_after_unsupported_full_flush() {
        use rustix::io::Errno;
        let mut results = [Ok(()), Err(Errno::INTR), Ok(())].into_iter();
        apple_flush(|| results.next().unwrap(), || Err(os_error(45))).unwrap();
        assert!(results.next().is_none());
    }

    #[cfg(target_vendor = "apple")]
    #[test]
    fn interrupted_plain_flush_keeps_a_later_io_error() {
        use rustix::io::Errno;
        let mut results = [Ok(()), Err(Errno::INTR), Err(Errno::IO)].into_iter();
        let result = apple_flush(|| results.next().unwrap(), || Err(os_error(45)));
        let code = Errno::IO.raw_os_error();
        assert_eq!(result.unwrap_err().raw_os_error(), Some(code));
        assert!(results.next().is_none());
    }

    #[test]
    fn a_file_flush_that_fails_otherwise_still_fails() {
        let dir = tempfile::tempdir().unwrap();
        let file = std::fs::File::create(dir.path().join("exportLibrary.db")).unwrap();
        // EPERM and ENXIO (the drive went away) are not a missing barrier.
        for code in [1, 6] {
            let error = flush_with(&file, |_| Err(os_error(code))).unwrap_err();
            assert_eq!(error.raw_os_error(), Some(code));
        }
        flush(&file).unwrap();
    }

    fn os_error(code: i32) -> std::io::Error {
        std::io::Error::from_raw_os_error(code)
    }

    /// Without the `fsync` first, an EIO from `F_FULLFSYNC` cannot tell a
    /// failed write from a rejected barrier, so it fails the flush.
    #[cfg(not(target_vendor = "apple"))]
    #[test]
    fn a_full_flush_io_error_fails_without_an_fsync_first() {
        let dir = tempfile::tempdir().unwrap();
        let file = std::fs::File::create(dir.path().join("exportLibrary.db")).unwrap();
        let error = flush_with(&file, |_| Err(os_error(5))).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(5));
    }

    /// EIO from the `fsync`: the device failed the write, and that is never
    /// papered over; `F_FULLFSYNC` is not even asked (#525).
    #[cfg(target_vendor = "apple")]
    #[test]
    fn an_io_error_writing_the_data_still_fails() {
        use rustix::io::Errno;
        let mut plain = [Err(Errno::INTR), Err(Errno::IO)].into_iter();
        let mut asked = false;
        let error = apple_flush(
            || plain.next().unwrap(),
            || {
                asked = true;
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(error.raw_os_error(), Some(Errno::IO.raw_os_error()));
        assert!(!asked, "F_FULLFSYNC must not run after the write failed");
        assert!(plain.next().is_none());
    }

    /// macOS 13.0 answers `F_FULLFSYNC` on an exFAT stick with ENOTTY
    /// (os error 25), which the export reported as a failed database flush
    /// (#525). The data is already `fsync`ed, so it is a missing barrier.
    #[cfg(target_vendor = "apple")]
    #[test]
    fn an_unhandled_full_flush_after_fsync_falls_back() {
        use rustix::io::Errno;
        let notty = Errno::NOTTY.raw_os_error();
        let mut plain = [Ok(()), Ok(())].into_iter();
        apple_flush(|| plain.next().unwrap(), || Err(os_error(notty))).unwrap();
        assert!(plain.next().is_none(), "fsync before and after the barrier");

        let dir = tempfile::tempdir().unwrap();
        let file = std::fs::File::create(dir.path().join("exportLibrary.db")).unwrap();
        flush_with(&file, |_| Err(os_error(notty))).unwrap();
        // The same rule keeps a directory flush from failing the export.
        let mut plain = [Ok(()), Ok(())].into_iter();
        assert_eq!(
            full_sync_after_fsync(|| plain.next().unwrap(), || Err(os_error(notty))).unwrap(),
            DriveBarrier::Missing
        );
        // ENOTTY from the `fsync` itself is not a barrier answer.
        let mut plain = [Err(Errno::NOTTY)].into_iter();
        let error = apple_flush(|| plain.next().unwrap(), || Ok(())).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(notty));
    }

    /// A stick on the pre-FSKit FAT driver that rejects SYNCHRONIZE CACHE
    /// fails `F_FULLFSYNC` with EIO after its data was written. With the
    /// data already flushed by `fsync`, that is a missing barrier, as
    /// ENOTSUP is, and the database write completes (#525).
    #[cfg(target_vendor = "apple")]
    #[test]
    fn a_rejected_drive_cache_flush_after_fsync_falls_back() {
        use rustix::io::Errno;
        let eio = Errno::IO.raw_os_error();
        let mut plain = [Ok(()), Err(Errno::INTR), Ok(())].into_iter();
        apple_flush(|| plain.next().unwrap(), || Err(os_error(eio))).unwrap();
        assert!(plain.next().is_none(), "fsync before and after the barrier");

        let dir = tempfile::tempdir().unwrap();
        let file = std::fs::File::create(dir.path().join("exportLibrary.db")).unwrap();
        flush_with(&file, |_| Err(os_error(eio))).unwrap();
    }

    /// The fallback after a rejected barrier keeps a real error from the
    /// second `fsync`, as the ENOTSUP fallback does.
    #[cfg(target_vendor = "apple")]
    #[test]
    fn a_rejected_barrier_keeps_a_later_fsync_error() {
        use rustix::io::Errno;
        let eio = Errno::IO.raw_os_error();
        let mut plain = [Ok(()), Err(Errno::IO)].into_iter();
        let error = apple_flush(|| plain.next().unwrap(), || Err(os_error(eio))).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(eio));
    }

    /// Any other `F_FULLFSYNC` failure still fails the flush: the drive went
    /// away (ENXIO) or stopped responding (EBUSY).
    #[cfg(target_vendor = "apple")]
    #[test]
    fn a_missing_drive_during_the_barrier_still_fails() {
        for code in [rustix::io::Errno::NXIO, rustix::io::Errno::BUSY] {
            let code = code.raw_os_error();
            let error = apple_flush(|| Ok(()), || Err(os_error(code))).unwrap_err();
            assert_eq!(error.raw_os_error(), Some(code));
        }
    }

    #[test]
    fn publication_context_retains_the_os_error_as_its_source() {
        let original = std::io::Error::from_raw_os_error(5);
        let message = format!("Could not flush device image: {original}");
        let kind = original.kind();
        let contextual = at("flush", Path::new("device image"))(original);
        assert_eq!(contextual.kind(), kind);
        assert_eq!(contextual.to_string(), message);
        let source = std::error::Error::source(&contextual).unwrap();
        assert_eq!(source.downcast_ref::<std::io::Error>().unwrap().raw_os_error(), Some(5));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_enotsup_from_directory_flush_is_optional() {
        assert!(unsupported(
            &std::io::Error::from_raw_os_error(45)
        ));
    }

    fn write_file(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        write(path, bytes).unwrap();
    }
    fn mark_newer(path: &Path) {
        let times = std::fs::FileTimes::new()
            .set_modified(std::time::SystemTime::now() + Duration::from_secs(10));
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(times)
            .unwrap();
    }
    #[test]
    fn failed_publication_replays_retained_images_and_deletions() {
        let root = tempfile::tempdir().unwrap();
        write(&root.path().join("first"), b"old").unwrap();
        write(&root.path().join("obsolete"), b"old").unwrap();
        // Force failure after publishing the first file.
        std::fs::create_dir(root.path().join("second")).unwrap();
        let publication = Publication::new(root.path(), ".journal").unwrap();
        write(&publication.stage().join("first"), b"new first").unwrap();
        write(&publication.stage().join("second"), b"new second").unwrap();
        assert!(publication
            .commit(&["first".into(), "second".into(), "obsolete".into()])
            .is_err());
        drop(publication);
        assert_eq!(
            std::fs::read(root.path().join("first")).unwrap(),
            b"new first"
        );
        assert!(Publication::recover(root.path(), ".journal").is_err());
        assert!(root.path().join(".journal/.previous/first").is_file());
        std::fs::remove_dir(root.path().join("second")).unwrap();
        Publication::recover(root.path(), ".journal").unwrap();
        Publication::recover(root.path(), ".journal").unwrap();
        assert_eq!(
            std::fs::read(root.path().join("second")).unwrap(),
            b"new second"
        );
        assert!(!root.path().join("obsolete").exists());
        assert!(!root.path().join(".journal").exists());
    }
    #[test]
    fn abandoned_staging_never_modifies_published_files() {
        let root = tempfile::tempdir().unwrap();
        write(&root.path().join("db"), b"old").unwrap();
        let publication = Publication::new(root.path(), ".journal").unwrap();
        write(&publication.stage().join("db"), b"new").unwrap();
        drop(publication);
        Publication::recover(root.path(), ".journal").unwrap();
        assert_eq!(std::fs::read(root.path().join("db")).unwrap(), b"old");
    }

    /// A stick whose export stopped part way: `first` is published, the
    /// journal is left behind and `second` is blocked by a directory.
    fn interrupted_stick(dir: &Path) {
        write(&dir.join("first"), b"old").unwrap();
        std::fs::create_dir(dir.join("second")).unwrap();
        let publication = Publication::new(dir, ".journal").unwrap();
        write(&publication.stage().join("first"), b"new first").unwrap();
        write(&publication.stage().join("second"), b"new second").unwrap();
        assert!(publication.commit(&["first".into(), "second".into()]).is_err());
    }

    /// Every file and folder under `root`, so a refusal can prove it changed nothing.
    fn tree(root: &Path) -> Vec<(PathBuf, Option<Vec<u8>>)> {
        fn walk(root: &Path, at: &Path, out: &mut Vec<(PathBuf, Option<Vec<u8>>)>) {
            for entry in std::fs::read_dir(at).unwrap() {
                let path = entry.unwrap().path();
                let relative = path.strip_prefix(root).unwrap().to_owned();
                if path.is_dir() { out.push((relative, None)); walk(root, &path, out); }
                else { out.push((relative, Some(std::fs::read(&path).unwrap()))); }
            }
        }
        let mut out = Vec::new(); walk(root, root, &mut out); out.sort(); out
    }

    /// Runs every identity-bound entry point and requires each to refuse.
    fn assert_every_bound_operation_refuses(root: &Path, identity: &VolumeIdentity) {
        assert!(Publication::new_bound(root, ".journal", Some(identity)).is_err());
        assert!(Publication::recover_bound(root, ".journal", Some(identity)).is_err());
        let repair_called = std::cell::Cell::new(false);
        assert!(Publication::recover_with_bound(root, ".journal", Some(identity), |_| {
            repair_called.set(true);
            Ok(false)
        }).is_err());
        assert!(!repair_called.get());
        assert!(Publication::rollback_pending_bound(root, ".journal", Some(identity)).is_err());
        assert!(Publication::finalize_pending_bound(root, ".journal", Some(identity)).is_err());
        assert!(Publication::set_aside_bound(root, ".journal", &root.join("keep"), Some(identity)).is_err());
        assert!(read_lock_bound(root, identity).is_err());
    }

    #[test]
    fn a_vanished_mount_path_is_never_recreated_by_a_bound_publication() {
        let parent = tempfile::tempdir().unwrap();
        let usb = parent.path().join("usb");
        std::fs::create_dir(&usb).unwrap();
        let identity = VolumeIdentity::capture(&usb).unwrap();
        std::fs::rename(&usb, parent.path().join("unplugged")).unwrap();
        assert_every_bound_operation_refuses(&usb, &identity);
        // Nothing recreated the mount path, its lock file or a staging folder.
        assert!(!usb.exists());
        assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 1);
        assert_eq!(tree(&parent.path().join("unplugged")), []);
    }

    #[test]
    fn a_mount_path_reused_by_another_volume_is_neither_recovered_nor_cleaned() {
        let parent = tempfile::tempdir().unwrap();
        let usb = parent.path().join("usb");
        std::fs::create_dir(&usb).unwrap();
        let identity = VolumeIdentity::capture(&usb).unwrap();
        std::fs::rename(&usb, parent.path().join("original")).unwrap();
        // Another disk, with an interrupted export and leftovers of its own.
        std::fs::create_dir(&usb).unwrap();
        interrupted_stick(&usb);
        std::fs::create_dir(usb.join(".rbxport-staging-other")).unwrap();
        std::fs::create_dir(usb.join(".rbxport-retired-other")).unwrap();
        let before = tree(&usb);
        assert_every_bound_operation_refuses(&usb, &identity);
        assert_eq!(tree(&usb), before, "the other disk was changed");
        // The unbound entry points keep their old behavior for other callers.
        assert!(Publication::recover(&usb, ".journal").is_err());
    }

    #[test]
    fn bound_operations_still_work_on_the_captured_volume() {
        let root = tempfile::tempdir().unwrap();
        interrupted_stick(root.path());
        let identity = VolumeIdentity::capture(root.path()).unwrap();
        std::fs::remove_dir(root.path().join("second")).unwrap();
        Publication::recover_bound(root.path(), ".journal", Some(&identity)).unwrap();
        assert_eq!(std::fs::read(root.path().join("second")).unwrap(), b"new second");
        assert!(!root.path().join(".journal").exists());
        let publication = Publication::new_bound(root.path(), ".journal", Some(&identity)).unwrap();
        assert!(publication.stage().is_dir());
        drop(publication);
        drop(read_lock_bound(root.path(), &identity).unwrap());
    }

    #[test]
    fn publication_ignores_appledouble_companions() {
        let root = tempfile::tempdir().unwrap();
        let publication = Publication::new(root.path(), ".journal").unwrap();
        write_file(
            &publication
                .stage()
                .join("PIONEER/rekordbox/exportLibrary.db"),
            b"new db",
        );
        write_file(
            &publication
                .stage()
                .join("PIONEER/rekordbox/._exportLibrary.db"),
            b"metadata",
        );
        publication
            .commit(&[
                "PIONEER/rekordbox/exportLibrary.db".into(),
                "PIONEER/rekordbox/._exportLibrary.db".into(),
            ])
            .unwrap();
        assert_eq!(
            std::fs::read(root.path().join("PIONEER/rekordbox/exportLibrary.db")).unwrap(),
            b"new db"
        );
        assert!(!root
            .path()
            .join("PIONEER/rekordbox/._exportLibrary.db")
            .exists());
    }

    #[test]
    fn old_sidecar_entries_do_not_block_real_database_recovery() {
        let root = tempfile::tempdir().unwrap();
        let journal = root.path().join(".journal");
        write_file(
            &root.path().join("PIONEER/._rekordbox"),
            b"current metadata",
        );
        write_file(&journal.join("PIONEER/._rekordbox"), b"staged metadata");
        write_file(
            &journal.join(".previous/PIONEER/._rekordbox"),
            b"old metadata",
        );
        write_file(
            &journal.join(".previous/Contents/._01"),
            b"restore metadata",
        );
        write_file(
            &root.path().join("PIONEER/rekordbox/exportLibrary.db"),
            b"old db",
        );
        write_file(
            &journal.join("PIONEER/rekordbox/exportLibrary.db"),
            b"new db",
        );
        let entries = [
            PublicationEntry {
                path: "PIONEER/._rekordbox".into(),
                present: true,
                had_target: None,
                exact: false,
            },
            PublicationEntry {
                path: "Contents/._01".into(),
                present: true,
                had_target: None,
                exact: false,
            },
            PublicationEntry {
                path: "Contents/01/._missing.wav".into(),
                present: true,
                had_target: None,
                exact: false,
            },
            PublicationEntry {
                path: "PIONEER/rekordbox/exportLibrary.db".into(),
                present: true,
                had_target: None,
                exact: false,
            },
        ];
        write_file(
            &journal.join("publication.json"),
            &serde_json::to_vec(&entries).unwrap(),
        );

        Publication::recover(root.path(), ".journal").unwrap();

        assert_eq!(
            std::fs::read(root.path().join("PIONEER/._rekordbox")).unwrap(),
            b"current metadata"
        );
        assert_eq!(
            std::fs::read(root.path().join("Contents/._01")).unwrap(),
            b"restore metadata"
        );
        assert_eq!(
            std::fs::read(root.path().join("PIONEER/rekordbox/exportLibrary.db")).unwrap(),
            b"new db"
        );
        assert!(!journal.exists());
    }

    #[test]
    fn missing_real_database_image_still_retains_recovery_data() {
        let root = tempfile::tempdir().unwrap();
        let journal = root.path().join(".journal");
        let path = "PIONEER/rekordbox/exportLibrary.db";
        write_file(&journal.join(".previous").join(path), b"old db");
        write_file(
            &journal.join("publication.json"),
            &serde_json::to_vec(&[PublicationEntry {
                path: path.into(),
                present: true,
                had_target: None,
                exact: false,
            }])
            .unwrap(),
        );

        assert!(Publication::recover(root.path(), ".journal").is_err());
        assert_eq!(std::fs::read(root.path().join(path)).unwrap(), b"old db");
        assert_eq!(
            std::fs::read(journal.join(".previous").join(path)).unwrap(),
            b"old db"
        );
        assert!(Publication::recover(root.path(), ".journal").is_err());
        assert!(journal.exists());
    }

    #[test]
    fn interrupted_replacement_finishes_from_retained_image() {
        let root = tempfile::tempdir().unwrap();
        let journal = root.path().join(".journal");
        let path = "PIONEER/rekordbox/exportLibrary.db";
        write_file(&journal.join(path), b"new db");
        write_file(&journal.join(".previous").join(path), b"old db");
        write_file(
            &journal.join("publication.json"),
            &serde_json::to_vec(&[PublicationEntry {
                path: path.into(),
                present: true,
                had_target: None,
                exact: false,
            }])
            .unwrap(),
        );

        Publication::recover(root.path(), ".journal").unwrap();
        Publication::recover(root.path(), ".journal").unwrap();
        assert_eq!(std::fs::read(root.path().join(path)).unwrap(), b"new db");
        assert!(!journal.exists());
    }

    #[test]
    fn conflicting_real_target_keeps_both_versions_for_recovery() {
        let root = tempfile::tempdir().unwrap();
        let journal = root.path().join(".journal");
        let path = "PIONEER/rekordbox/exportLibrary.db";
        write_file(&root.path().join(path), b"external db");
        write_file(&journal.join(path), b"new db");
        write_file(&journal.join(".previous").join(path), b"old db");
        write_file(
            &journal.join("publication.json"),
            &serde_json::to_vec(&[PublicationEntry {
                path: path.into(),
                present: true,
                had_target: None,
                exact: false,
            }])
            .unwrap(),
        );

        assert!(Publication::recover(root.path(), ".journal").is_err());
        assert_eq!(
            std::fs::read(root.path().join(path)).unwrap(),
            b"external db"
        );
        assert_eq!(std::fs::read(journal.join(path)).unwrap(), b"new db");
        assert_eq!(
            std::fs::read(journal.join(".previous").join(path)).unwrap(),
            b"old db"
        );
    }

    #[test]
    fn a_journal_the_device_changed_since_is_rolled_back_around_the_change() {
        let root = tempfile::tempdir().unwrap();
        let journal = root.path().join(".journal");
        let db = "PIONEER/rekordbox/exportLibrary.db";
        // Another writer rewrote the database after the stop.
        write_file(&root.path().join(db), b"rekordbox rewrote it");
        write_file(&journal.join(db), b"staged db");
        write_file(&journal.join(".previous").join(db), b"the device's database");
        // Already replaced before the stop: the device's own file is in
        // `.previous`, the new one in place.
        write_file(&root.path().join("PIONEER/first.pdb"), b"new first");
        write_file(&journal.join(".previous/PIONEER/first.pdb"), b"the device's own");
        // Published where the device had nothing.
        write_file(&root.path().join("Contents/new.mp3"), b"new audio");
        // Not reached: still an image, the device's file untouched.
        write_file(&root.path().join("PIONEER/later.pdb"), b"the device's later");
        write_file(&journal.join("PIONEER/later.pdb"), b"staged later");
        write_file(
            &journal.join("publication.json"),
            &serde_json::to_vec(&[
                PublicationEntry { path: "Contents/new.mp3".into(), present: true, had_target: Some(false), exact: true },
                PublicationEntry { path: "PIONEER/first.pdb".into(), present: true, had_target: Some(true), exact: true },
                PublicationEntry { path: "PIONEER/later.pdb".into(), present: true, had_target: Some(true), exact: true },
                PublicationEntry { path: db.into(), present: true, had_target: Some(true), exact: true },
            ])
            .unwrap(),
        );
        mark_newer(&root.path().join(db));

        let error = Publication::recover(root.path(), ".journal").unwrap_err();
        assert!(is_device_changed(&error), "{error}");
        assert!(!is_device_changed(&std::io::Error::other("something else")));

        let keep = root.path().join("kept");
        let theirs = Publication::set_aside(root.path(), ".journal", &keep).unwrap().unwrap();
        assert_eq!(theirs, [PathBuf::from(db)]);
        assert!(!journal.exists());
        let read = |p: &str| std::fs::read(root.path().join(p)).unwrap();
        // The other writer's change stays; the device's version of it is kept.
        assert_eq!(read(db), b"rekordbox rewrote it");
        assert_eq!(std::fs::read(keep.join("previous").join(db)).unwrap(), b"the device's database");
        // Everything else is as it was before the publication.
        assert_eq!(read("PIONEER/first.pdb"), b"the device's own");
        assert_eq!(read("PIONEER/later.pdb"), b"the device's later");
        assert!(!root.path().join("Contents/new.mp3").exists());
        assert!(keep.join("publication.json").is_file());
        // The device is usable again, and a second call finds nothing to do.
        Publication::recover(root.path(), ".journal").unwrap();
        assert!(Publication::set_aside(root.path(), ".journal", &keep).unwrap().is_none());
        assert!(std::fs::read_dir(root.path()).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().starts_with(RETIRED_PREFIX)));
    }

    #[test]
    fn a_journal_awaiting_verification_that_another_writer_changed_is_settled() {
        // Forward: the writer rewrote a database already published.
        let root = tempfile::tempdir().unwrap();
        let journal = root.path().join(".journal");
        let db = "PIONEER/rekordbox/exportLibrary.db";
        write_file(&root.path().join(db), b"rewritten new database");
        write_file(&journal.join(".previous").join(db), b"the device's database");
        write_file(&root.path().join("PIONEER/first.pdb"), b"new first");
        write_file(&journal.join(".previous/PIONEER/first.pdb"), b"the device's own");
        write_file(&root.path().join("PIONEER/sync"), b"earlier sync record");
        write_file(&journal.join("PIONEER/sync"), b"new sync record");
        write_file(&journal.join(".verification-required"), b"1");
        write_file(
            &journal.join("publication.json"),
            &serde_json::to_vec(&[
                PublicationEntry { path: "PIONEER/first.pdb".into(), present: true, had_target: Some(true), exact: true },
                PublicationEntry { path: db.into(), present: true, had_target: Some(true), exact: true },
                PublicationEntry { path: "PIONEER/sync".into(), present: true, had_target: Some(true), exact: true },
            ])
            .unwrap(),
        );
        mark_newer(&root.path().join(db));
        assert!(is_device_changed(&Publication::recover(root.path(), ".journal").unwrap_err()));

        let keep = root.path().join("kept");
        let theirs = Publication::set_aside(root.path(), ".journal", &keep).unwrap().unwrap();
        assert_eq!(theirs, [PathBuf::from(db)]);
        assert!(!journal.exists(), "the journal is retired");
        assert!(!Publication::validation_pending(root.path(), ".journal"));
        let read = |p: &str| std::fs::read(root.path().join(p)).unwrap();
        assert_eq!(read(db), b"rewritten new database");
        assert_eq!(read("PIONEER/first.pdb"), b"new first");
        assert_eq!(read("PIONEER/sync"), b"new sync record");
        let kept = |p: &str| std::fs::read(keep.join("previous").join(p)).unwrap();
        assert_eq!(kept(db), b"the device's database");
        assert_eq!(kept("PIONEER/first.pdb"), b"the device's own");
        assert_eq!(kept("PIONEER/sync"), b"earlier sync record");
        Publication::recover(root.path(), ".journal").unwrap();
        assert!(std::fs::read_dir(root.path()).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().starts_with(RETIRED_PREFIX)));

        // Backward: the writer changed a file the publication had not reached.
        let root = tempfile::tempdir().unwrap();
        let journal = root.path().join(".journal");
        write_file(&root.path().join(db), b"rekordbox rewrote it");
        write_file(&journal.join(db), b"staged db");
        write_file(&root.path().join("PIONEER/first.pdb"), b"new first");
        write_file(&journal.join(".previous/PIONEER/first.pdb"), b"the device's own");
        write_file(&journal.join(".verification-required"), b"1");
        write_file(
            &journal.join("publication.json"),
            &serde_json::to_vec(&[
                PublicationEntry { path: "PIONEER/first.pdb".into(), present: true, had_target: Some(true), exact: true },
                PublicationEntry { path: db.into(), present: true, had_target: Some(true), exact: true },
            ])
            .unwrap(),
        );
        mark_newer(&root.path().join(db));
        let keep = root.path().join("kept");
        Publication::set_aside(root.path(), ".journal", &keep).unwrap().unwrap();
        assert!(!journal.exists());
        assert_eq!(std::fs::read(root.path().join(db)).unwrap(), b"rekordbox rewrote it");
        assert_eq!(std::fs::read(root.path().join("PIONEER/first.pdb")).unwrap(), b"the device's own");
    }

    #[test]
    fn a_journal_whose_published_database_was_rewritten_is_finished() {
        let root = tempfile::tempdir().unwrap();
        let journal = root.path().join(".journal");
        let db = "PIONEER/rekordbox/exportLibrary.db";
        let wal = "PIONEER/rekordbox/exportLibrary.db-wal";
        // Published before the stop, then rewritten, and opened in WAL mode.
        write_file(&root.path().join(db), b"rewritten new database");
        write_file(&journal.join(".previous").join(db), b"the device's database");
        write_file(&root.path().join(wal), b"their wal");
        // Published before the stop and left alone since.
        write_file(&root.path().join("PIONEER/first.pdb"), b"new first");
        write_file(&journal.join(".previous/PIONEER/first.pdb"), b"the device's own");
        // Not reached.
        write_file(&root.path().join("PIONEER/sync"), b"earlier sync record");
        write_file(&journal.join("PIONEER/sync"), b"new sync record");
        write_file(
            &journal.join("publication.json"),
            &serde_json::to_vec(&[
                PublicationEntry { path: wal.into(), present: false, had_target: Some(false), exact: true },
                PublicationEntry { path: "PIONEER/first.pdb".into(), present: true, had_target: Some(true), exact: true },
                PublicationEntry { path: db.into(), present: true, had_target: Some(true), exact: true },
                PublicationEntry { path: "PIONEER/sync".into(), present: true, had_target: Some(true), exact: true },
            ])
            .unwrap(),
        );
        mark_newer(&root.path().join(db));
        mark_newer(&root.path().join(wal));
        assert!(is_device_changed(&Publication::recover(root.path(), ".journal").unwrap_err()));

        let keep = root.path().join("kept");
        let theirs = Publication::set_aside(root.path(), ".journal", &keep).unwrap().unwrap();
        assert_eq!(theirs, [PathBuf::from(wal), PathBuf::from(db)]);
        let read = |p: &str| std::fs::read(root.path().join(p)).unwrap();
        // The writer saw the new generation, so the rest of it is published,
        // and its database stays with the WAL beside it.
        assert_eq!(read("PIONEER/sync"), b"new sync record");
        assert_eq!(read("PIONEER/first.pdb"), b"new first");
        assert_eq!(read(db), b"rewritten new database");
        assert_eq!(read(wal), b"their wal");
        assert_eq!(std::fs::read(keep.join("previous").join(db)).unwrap(), b"the device's database");
        assert!(!journal.exists());
    }

    #[test]
    fn rollback_journal_appearance_holds_interrupted_catalog_publication() {
        for explicit_guard in [false, true] {
            for request_rollback in [false, true] {
                check_interrupted_catalog_with_rollback_journal(request_rollback, explicit_guard);
            }
        }
    }

    fn check_interrupted_catalog_with_rollback_journal(request_rollback: bool, explicit_guard: bool) {
        let root = tempfile::tempdir().unwrap();
        let catalog = "PIONEER/rekordbox/exportLibrary.db";
        let rollback = "PIONEER/rekordbox/exportLibrary.db-journal";
        let publication = root.path().join(".journal");
        write_file(&root.path().join(catalog), b"previous catalog");
        write_file(&publication.join(catalog), b"new catalog");
        let mut entries = Vec::new();
        if explicit_guard {
            entries.push(PublicationEntry { path: rollback.into(), present: false, had_target: Some(false), exact: true });
        }
        entries.push(PublicationEntry { path: catalog.into(), present: true, had_target: Some(true), exact: true });
        write_file(&publication.join("publication.json"), &serde_json::to_vec(&entries).unwrap());
        write_file(&root.path().join(rollback), b"external rollback journal");

        let keep = root.path().join("kept");
        let blocked = |error: std::io::Error| assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
        blocked(Publication::recover(root.path(), ".journal").unwrap_err());
        blocked(Publication::set_aside(root.path(), ".journal", &keep).unwrap_err());
        if request_rollback {
            blocked(Publication::rollback_pending(root.path(), ".journal").unwrap_err());
        }
        assert_eq!(std::fs::read(root.path().join(catalog)).unwrap(), b"previous catalog");
        assert_eq!(std::fs::read(root.path().join(rollback)).unwrap(), b"external rollback journal");
        assert_eq!(std::fs::read(publication.join(catalog)).unwrap(), b"new catalog");
        assert!(!keep.exists());

        std::fs::remove_file(root.path().join(rollback)).unwrap();
        Publication::recover(root.path(), ".journal").unwrap();
        let expected: &[u8] = if request_rollback { b"previous catalog" } else { b"new catalog" };
        assert_eq!(std::fs::read(root.path().join(catalog)).unwrap(), expected);
        assert!(!publication.exists());
    }

    #[test]
    fn rollback_rechecks_the_journal_after_preparing_the_catalog_move() {
        let root = tempfile::tempdir().unwrap();
        let catalog = Path::new("PIONEER/rekordbox/exportLibrary.db");
        let rollback = catalog.with_extension("db-journal");
        let publication = root.path().join(".journal");
        let previous = publication.join(".previous").join(catalog);
        write_file(&root.path().join(catalog), b"published catalog");
        write_file(&previous, b"previous catalog");
        let entries = [
            PublicationEntry { path: rollback.clone(), present: false, had_target: Some(false), exact: true },
            PublicationEntry { path: catalog.into(), present: true, had_target: Some(true), exact: true },
        ];
        write_file(&publication.join("publication.json"), &serde_json::to_vec(&entries).unwrap());

        let error = Publication::rollback_at_with(root.path(), &publication, true, &mut |path, point| {
            if path == catalog && point == RecoveryPoint::Before {
                write_file(&root.path().join(&rollback), b"external rollback journal");
            }
            Ok(())
        }).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
        assert_eq!(std::fs::read(root.path().join(catalog)).unwrap(), b"published catalog");
        assert_eq!(std::fs::read(previous).unwrap(), b"previous catalog");
    }

    #[test]
    fn interrupted_finalization_keeps_the_verification_requirement() {
        let root = tempfile::tempdir().unwrap();
        let catalog = Path::new("PIONEER/rekordbox/exportLibrary.db");
        let rollback = catalog.with_extension("db-journal");
        write_file(&root.path().join(catalog), b"previous catalog");
        let publication = Publication::new(root.path(), ".journal").unwrap();
        write_file(&publication.stage().join(catalog), b"published catalog");
        publication.commit_retained_with_absent(
            &[rollback.clone(), catalog.into()],
            &std::collections::BTreeSet::from([rollback.clone()]),
        ).unwrap();

        let external_journal = root.path().join(&rollback);
        write_file(&external_journal, b"external rollback journal");
        let error = publication.finalize().unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
        assert!(Publication::validation_pending(root.path(), ".journal"));
        assert_eq!(std::fs::read(&external_journal).unwrap(), b"external rollback journal");

        std::fs::remove_file(external_journal).unwrap();
        drop(publication);
        Publication::recover(root.path(), ".journal").unwrap();
        assert!(Publication::validation_pending(root.path(), ".journal"));
        Publication::finalize_pending(root.path(), ".journal").unwrap();
        assert!(!root.path().join(".journal").exists());
    }

    #[test]
    fn recovery_keeps_a_rollback_journal_installed_with_its_database() {
        let root = tempfile::tempdir().unwrap();
        let database = Path::new("backup.db");
        let rollback = database.with_extension("db-journal");
        {
            let publication = Publication::new(root.path(), ".journal").unwrap();
            write_file(&publication.stage().join(database), b"restored database");
            write_file(&publication.stage().join(&rollback), b"restored journal");
            publication.commit_retained(&[database.into(), rollback.clone()]).unwrap();
        }
        Publication::recover(root.path(), ".journal").unwrap();
        Publication::finalize_pending(root.path(), ".journal").unwrap();
        assert_eq!(std::fs::read(root.path().join(database)).unwrap(), b"restored database");
        assert_eq!(std::fs::read(root.path().join(rollback)).unwrap(), b"restored journal");
    }

    #[test]
    fn a_wal_beside_a_database_that_is_put_back_is_moved_away() {
        let root = tempfile::tempdir().unwrap();
        let journal = root.path().join(".journal");
        let db = "PIONEER/rekordbox/exportLibrary.db";
        let wal = "PIONEER/rekordbox/exportLibrary.db-wal";
        // Not reached: the database is the device's, the new one an image.
        write_file(&root.path().join(db), b"the device's database");
        write_file(&journal.join(db), b"new database");
        // Another file changed by the other writer, not yet published.
        write_file(&root.path().join("PIONEER/other.pdb"), b"theirs");
        write_file(&journal.join("PIONEER/other.pdb"), b"new other");
        // And a WAL appeared, though the database it would belong to is not
        // the other writer's.
        write_file(&root.path().join(wal), b"a wal");
        write_file(
            &journal.join("publication.json"),
            &serde_json::to_vec(&[
                PublicationEntry { path: wal.into(), present: false, had_target: Some(false), exact: true },
                PublicationEntry { path: "PIONEER/other.pdb".into(), present: true, had_target: Some(true), exact: true },
                PublicationEntry { path: db.into(), present: true, had_target: Some(true), exact: true },
            ])
            .unwrap(),
        );
        mark_newer(&root.path().join("PIONEER/other.pdb"));
        mark_newer(&root.path().join(wal));

        let keep = root.path().join("kept");
        let theirs = Publication::set_aside(root.path(), ".journal", &keep).unwrap().unwrap();
        assert_eq!(theirs, [PathBuf::from("PIONEER/other.pdb")]);
        assert_eq!(std::fs::read(root.path().join(db)).unwrap(), b"the device's database");
        assert!(!root.path().join(wal).exists(), "a WAL is not left beside a database it may not belong to");
        assert_eq!(std::fs::read(keep.join("theirs").join(wal)).unwrap(), b"a wal");
        assert!(!journal.exists());
    }

    /// A sync removes the device's WAL and index before it publishes the
    /// database. Stopped in between, and the database then rewritten by
    /// another writer that quit cleanly, leaving no WAL of its own, the
    /// device's earlier WAL is not put back beside that database: SQLite
    /// would replay its pages into it.
    #[test]
    fn the_earlier_wal_is_not_put_back_beside_the_other_writers_database() {
        let root = tempfile::tempdir().unwrap();
        let journal = root.path().join(".journal");
        let db = "PIONEER/rekordbox/exportLibrary.db";
        let companions = ["PIONEER/rekordbox/exportLibrary.db-wal", "PIONEER/rekordbox/exportLibrary.db-shm"];
        // Removed before the stop: the device's files are in `.previous`.
        for companion in companions {
            write_file(&journal.join(".previous").join(companion), b"the device's companion");
        }
        // Not reached: the new database is an image, and the other writer
        // rewrote the device's database in place.
        write_file(&journal.join(db), b"staged db");
        write_file(&root.path().join(db), b"rekordbox rewrote it");
        let removal = |path: &str| PublicationEntry { path: path.into(), present: false, had_target: Some(true), exact: true };
        write_file(
            &journal.join("publication.json"),
            &serde_json::to_vec(&[
                removal(companions[0]),
                removal(companions[1]),
                PublicationEntry { path: db.into(), present: true, had_target: Some(true), exact: true },
            ])
            .unwrap(),
        );
        mark_newer(&root.path().join(db));

        assert!(is_device_changed(&Publication::recover(root.path(), ".journal").unwrap_err()));
        let keep = root.path().join("kept");
        let theirs = Publication::set_aside(root.path(), ".journal", &keep).unwrap().unwrap();
        assert_eq!(theirs, [PathBuf::from(db)]);
        assert_eq!(std::fs::read(root.path().join(db)).unwrap(), b"rekordbox rewrote it");
        for companion in companions {
            assert!(!root.path().join(companion).exists(), "{companion} is not put back beside the other writer's database");
            assert_eq!(std::fs::read(keep.join("previous").join(companion)).unwrap(), b"the device's companion");
        }
        assert!(!journal.exists());
    }

    /// The same stop, when the other writer changed a later file instead: the
    /// device's database stays, and its WAL and index are put back with it.
    #[test]
    fn the_earlier_wal_is_put_back_beside_the_earlier_database() {
        let root = tempfile::tempdir().unwrap();
        let journal = root.path().join(".journal");
        let db = "PIONEER/rekordbox/exportLibrary.db";
        let later = "PIONEER/rekordbox/playlists3.sync";
        let companions = ["PIONEER/rekordbox/exportLibrary.db-wal", "PIONEER/rekordbox/exportLibrary.db-shm"];
        for companion in companions {
            write_file(&journal.join(".previous").join(companion), b"the device's companion");
        }
        write_file(&journal.join(db), b"staged db");
        write_file(&root.path().join(db), b"the device's database");
        // Not reached either, and rewritten by the other writer.
        write_file(&journal.join(later), b"staged sync");
        write_file(&root.path().join(later), b"rekordbox rewrote it");
        let removal = |path: &str| PublicationEntry { path: path.into(), present: false, had_target: Some(true), exact: true };
        let present = |path: &str| PublicationEntry { path: path.into(), present: true, had_target: Some(true), exact: true };
        write_file(
            &journal.join("publication.json"),
            &serde_json::to_vec(&[removal(companions[0]), removal(companions[1]), present(db), present(later)]).unwrap(),
        );
        mark_newer(&root.path().join(later));

        let keep = root.path().join("kept");
        let theirs = Publication::set_aside(root.path(), ".journal", &keep).unwrap().unwrap();
        assert_eq!(theirs, [PathBuf::from(later)]);
        assert_eq!(std::fs::read(root.path().join(db)).unwrap(), b"the device's database");
        for companion in companions {
            assert_eq!(std::fs::read(root.path().join(companion)).unwrap(), b"the device's companion", "{companion}");
        }
        assert!(!journal.exists());
    }

    /// A rollback, which walks the record backwards, stopped after it put the
    /// device's database back and before its WAL and index. Rewritten by
    /// another writer meanwhile, that database is no longer the one the WAL
    /// belongs to.
    fn rollback_stopped_after_the_database(root: &Path, database: &[u8]) -> [&'static str; 2] {
        let journal = root.join(".journal");
        let db = "PIONEER/rekordbox/exportLibrary.db";
        let companions = ["PIONEER/rekordbox/exportLibrary.db-wal", "PIONEER/rekordbox/exportLibrary.db-shm"];
        for companion in companions {
            write_file(&journal.join(".previous").join(companion), b"the device's companion");
        }
        write_file(&journal.join(".rejected").join(db), b"published db");
        write_file(&root.join(db), database);
        let removal = |path: &str| PublicationEntry { path: path.into(), present: false, had_target: Some(true), exact: true };
        write_file(
            &journal.join("publication.json"),
            &serde_json::to_vec(&[
                removal(companions[0]),
                removal(companions[1]),
                PublicationEntry { path: db.into(), present: true, had_target: Some(true), exact: true },
            ])
            .unwrap(),
        );
        write_file(&journal.join(".rollback"), b"1");
        companions
    }

    #[test]
    fn a_resumed_rollback_does_not_put_the_earlier_wal_back_beside_the_other_writers_database() {
        let root = tempfile::tempdir().unwrap();
        let db = root.path().join("PIONEER/rekordbox/exportLibrary.db");
        let [wal, shm] = rollback_stopped_after_the_database(root.path(), b"rekordbox rewrote it");
        mark_newer(&db);
        // The other writer left its own WAL, and no index.
        write_file(&root.path().join(wal), b"rekordbox's wal");

        Publication::recover(root.path(), ".journal").unwrap();
        assert_eq!(std::fs::read(&db).unwrap(), b"rekordbox rewrote it");
        assert_eq!(std::fs::read(root.path().join(wal)).unwrap(), b"rekordbox's wal", "the other writer's WAL stays");
        assert!(!root.path().join(shm).exists(), "the device's index is not put back beside the other writer's database");
        assert!(!root.path().join(".journal").exists());
    }

    #[test]
    fn a_resumed_rollback_puts_the_earlier_wal_back_beside_the_earlier_database() {
        let root = tempfile::tempdir().unwrap();
        let companions = rollback_stopped_after_the_database(root.path(), b"the device's database");

        Publication::recover(root.path(), ".journal").unwrap();
        assert_eq!(std::fs::read(root.path().join("PIONEER/rekordbox/exportLibrary.db")).unwrap(), b"the device's database");
        for companion in companions {
            assert_eq!(std::fs::read(root.path().join(companion)).unwrap(), b"the device's companion", "{companion}");
        }
        assert!(!root.path().join(".journal").exists());
    }

    /// A record that lists the database before its WAL and index, as one
    /// written before they were ordered: the rollback reaches them first,
    /// while the database another writer rewrote is still to be replaced by
    /// the device's own, which they go back with.
    #[test]
    fn a_rollback_puts_the_earlier_wal_back_with_the_database_it_restores() {
        let root = tempfile::tempdir().unwrap();
        let journal = root.path().join(".journal");
        let db = "PIONEER/rekordbox/exportLibrary.db";
        let companions = ["PIONEER/rekordbox/exportLibrary.db-shm", "PIONEER/rekordbox/exportLibrary.db-wal"];
        write_file(&journal.join(".previous").join(db), b"the device's database");
        for companion in companions {
            write_file(&journal.join(".previous").join(companion), b"the device's companion");
        }
        write_file(&root.path().join(db), b"rekordbox rewrote it");
        let removal = |path: &str| PublicationEntry { path: path.into(), present: false, had_target: Some(true), exact: true };
        write_file(
            &journal.join("publication.json"),
            &serde_json::to_vec(&[
                PublicationEntry { path: db.into(), present: true, had_target: Some(true), exact: true },
                removal(companions[0]),
                removal(companions[1]),
            ])
            .unwrap(),
        );
        write_file(&journal.join(".rollback"), b"1");
        mark_newer(&root.path().join(db));

        Publication::recover(root.path(), ".journal").unwrap();
        assert_eq!(std::fs::read(root.path().join(db)).unwrap(), b"the device's database");
        for companion in companions {
            assert_eq!(std::fs::read(root.path().join(companion)).unwrap(), b"the device's companion", "{companion}");
        }
        assert!(!journal.exists());
    }

    /// A rollback that puts the device's database back itself puts its WAL
    /// and index back with it, even when the database's time is ahead of
    /// the publication, as a writer with another clock leaves it.
    #[test]
    fn a_rollback_puts_the_earlier_wal_back_beside_a_database_it_restored_with_a_later_time() {
        let root = tempfile::tempdir().unwrap();
        let journal = root.path().join(".journal");
        let db = "PIONEER/rekordbox/exportLibrary.db";
        let companions = ["PIONEER/rekordbox/exportLibrary.db-wal", "PIONEER/rekordbox/exportLibrary.db-shm"];
        write_file(&journal.join(".previous").join(db), b"the device's database");
        mark_newer(&journal.join(".previous").join(db));
        for companion in companions {
            write_file(&journal.join(".previous").join(companion), b"the device's companion");
        }
        write_file(&root.path().join(db), b"published db");
        let removal = |path: &str| PublicationEntry { path: path.into(), present: false, had_target: Some(true), exact: true };
        write_file(
            &journal.join("publication.json"),
            &serde_json::to_vec(&[
                removal(companions[0]),
                removal(companions[1]),
                PublicationEntry { path: db.into(), present: true, had_target: Some(true), exact: true },
            ])
            .unwrap(),
        );

        Publication::rollback_pending(root.path(), ".journal").unwrap();
        assert_eq!(std::fs::read(root.path().join(db)).unwrap(), b"the device's database");
        for companion in companions {
            assert_eq!(std::fs::read(root.path().join(companion)).unwrap(), b"the device's companion", "{companion}");
        }
        assert!(!journal.exists());
    }

    /// Only a database's `-wal` and `-shm` are left out: a file merely named
    /// like one, beside a file written since, is put back.
    #[test]
    fn a_rollback_puts_back_a_file_only_named_like_a_wal() {
        let root = tempfile::tempdir().unwrap();
        let journal = root.path().join(".journal");
        write_file(&journal.join(".previous/Contents/Mix-wal"), b"the device's track");
        write_file(&root.path().join("Contents/Mix"), b"written since");
        mark_newer(&root.path().join("Contents/Mix"));
        write_file(
            &journal.join("publication.json"),
            &serde_json::to_vec(&[PublicationEntry { path: "Contents/Mix-wal".into(), present: false, had_target: Some(true), exact: true }])
                .unwrap(),
        );

        Publication::rollback_pending(root.path(), ".journal").unwrap();
        assert_eq!(std::fs::read(root.path().join("Contents/Mix-wal")).unwrap(), b"the device's track");
        assert!(!journal.exists());
    }

    #[test]
    fn newer_external_database_edit_stops_before_replaying_other_files() {
        let root = tempfile::tempdir().unwrap();
        let journal = root.path().join(".journal");
        let db = "PIONEER/rekordbox/exportLibrary.db";
        write_file(&root.path().join(db), b"external edit");
        write_file(&journal.join(db), b"staged db");
        write_file(&root.path().join("PIONEER/first.pdb"), b"old first");
        write_file(&journal.join("PIONEER/first.pdb"), b"new first");
        write_file(
            &journal.join("publication.json"),
            &serde_json::to_vec(&[
                PublicationEntry {
                    path: "PIONEER/first.pdb".into(),
                    present: true,
                    had_target: None,
                    exact: false,
                },
                PublicationEntry {
                    path: db.into(),
                    present: true,
                    had_target: None,
                    exact: false,
                },
            ])
            .unwrap(),
        );
        mark_newer(&root.path().join(db));

        assert!(Publication::recover(root.path(), ".journal").is_err());
        assert_eq!(
            std::fs::read(root.path().join(db)).unwrap(),
            b"external edit"
        );
        assert_eq!(
            std::fs::read(root.path().join("PIONEER/first.pdb")).unwrap(),
            b"old first"
        );
        assert!(journal.exists());
    }

    #[test]
    fn newer_timestamp_with_identical_bytes_can_recover() {
        let root = tempfile::tempdir().unwrap();
        let journal = root.path().join(".journal");
        let path = "PIONEER/rekordbox/exportLibrary.db";
        write_file(&root.path().join(path), b"staged db");
        write_file(&journal.join(path), b"staged db");
        write_file(
            &journal.join("publication.json"),
            &serde_json::to_vec(&[PublicationEntry {
                path: path.into(),
                present: true,
                had_target: None,
                exact: false,
            }])
            .unwrap(),
        );
        mark_newer(&root.path().join(path));

        Publication::recover(root.path(), ".journal").unwrap();
        assert_eq!(std::fs::read(root.path().join(path)).unwrap(), b"staged db");
        assert!(!journal.exists());
    }

    #[test]
    fn recreated_database_wal_is_not_deleted_during_recovery() {
        let root = tempfile::tempdir().unwrap();
        let journal = root.path().join(".journal");
        let path = "PIONEER/rekordbox/exportLibrary.db-wal";
        write_file(&root.path().join(path), b"new sqlite writes");
        write_file(&journal.join(".previous").join(path), b"old sqlite writes");
        write_file(
            &journal.join("publication.json"),
            &serde_json::to_vec(&[PublicationEntry {
                path: path.into(),
                present: false,
                had_target: None,
                exact: false,
            }])
            .unwrap(),
        );
        assert!(Publication::recover(root.path(), ".journal").is_err());
        assert_eq!(
            std::fs::read(root.path().join(path)).unwrap(),
            b"new sqlite writes"
        );
        assert_eq!(
            std::fs::read(journal.join(".previous").join(path)).unwrap(),
            b"old sqlite writes"
        );
    }

    #[test]
    fn vanished_image_cannot_masquerade_as_an_old_database() {
        let root = tempfile::tempdir().unwrap();
        let journal = root.path().join(".journal");
        let path = "PIONEER/rekordbox/exportLibrary.db";
        write_file(&root.path().join(path), b"old db");
        write_file(
            &journal.join("publication.json"),
            &serde_json::to_vec(&[PublicationEntry {
                path: path.into(),
                present: true,
                had_target: Some(true),
                exact: false,
            }])
            .unwrap(),
        );

        assert!(Publication::recover(root.path(), ".journal").is_err());
        assert_eq!(std::fs::read(root.path().join(path)).unwrap(), b"old db");
        assert!(Publication::recover(root.path(), ".journal").is_err());
        assert!(journal.join(".incomplete").exists());
    }

    #[test]
    fn newly_appeared_real_target_is_not_overwritten() {
        let root = tempfile::tempdir().unwrap();
        let journal = root.path().join(".journal");
        let path = "PIONEER/rekordbox/exportLibrary.db";
        write_file(&root.path().join(path), b"external db");
        write_file(&journal.join(path), b"staged db");
        write_file(
            &journal.join("publication.json"),
            &serde_json::to_vec(&[PublicationEntry {
                path: path.into(),
                present: true,
                had_target: Some(false),
                exact: false,
            }])
            .unwrap(),
        );

        assert!(Publication::recover(root.path(), ".journal").is_err());
        assert_eq!(
            std::fs::read(root.path().join(path)).unwrap(),
            b"external db"
        );
        assert_eq!(std::fs::read(journal.join(path)).unwrap(), b"staged db");
    }

    fn unsupported_operation_error() -> std::io::Error {
        match std::env::consts::OS {
            "macos" => std::io::Error::from_raw_os_error(45), // ENOTSUP
            "linux" => std::io::Error::from_raw_os_error(95), // EOPNOTSUPP
            _ => std::io::Error::from(std::io::ErrorKind::Unsupported),
        }
    }

    #[test]
    fn filesystems_without_an_operation_are_told_apart_from_failures() {
        // ENOTSUP from renameatx_np(RENAME_EXCL) on a macOS FAT32/exFAT
        // stick, which made exportLibrary.db unwritable (#122).
        let error = unsupported_operation_error();
        assert!(unsupported(&error));
        assert!(!unsupported(&std::io::Error::from_raw_os_error(2)));
        assert!(!unsupported(&std::io::Error::from_raw_os_error(13)));
    }

    #[test]
    fn persisting_a_new_file_never_replaces_one() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("exportLibrary.db");
        let temp = tempfile::NamedTempFile::new_in(root.path()).unwrap().into_temp_path();
        std::fs::write(&temp, b"new").unwrap();
        persist_new(temp, &target).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        let again = tempfile::NamedTempFile::new_in(root.path()).unwrap().into_temp_path();
        assert!(persist_new(again, &target).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
    }

    /// A filesystem without the exclusive rename (exFAT on macOS 26, FAT32
    /// under the kernel `msdosfs` driver): the file is still published, and
    /// still never over an existing one.
    #[test]
    fn persisting_falls_back_where_the_exclusive_rename_is_unsupported() {
        let unsupported_here = |temp: tempfile::TempPath, _: &Path| {
            Err(tempfile::PathPersistError {
                error: unsupported_operation_error(),
                path: temp,
            })
        };
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("exportLibrary.db");
        let temp = tempfile::NamedTempFile::new_in(root.path()).unwrap().into_temp_path();
        std::fs::write(&temp, b"new").unwrap();
        persist_new_with(temp, &target, unsupported_here).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new");

        let temp = tempfile::NamedTempFile::new_in(root.path()).unwrap().into_temp_path();
        std::fs::write(&temp, b"other").unwrap();
        let staged = temp.to_path_buf();
        let error = persist_new_with(temp, &target, unsupported_here).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        assert!(!staged.exists(), "the refused temporary file is cleaned up");

        // Any other failure is reported as it is.
        let temp = tempfile::NamedTempFile::new_in(root.path()).unwrap().into_temp_path();
        let denied = |temp: tempfile::TempPath, _: &Path| {
            Err(tempfile::PathPersistError { error: std::io::Error::from_raw_os_error(13), path: temp })
        };
        let error = persist_new_with(temp, &root.path().join("other.db"), denied).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(13));
        assert!(!root.path().join("other.db").exists());
    }

    #[test]
    fn paths_are_brought_to_nfc_component_by_component() {
        assert_eq!(
            nfc_path(Path::new("Contents/Bjo\u{308}rk/Kesa\u{308}.mp3")),
            PathBuf::from("Contents/Bj\u{f6}rk/Kes\u{e4}.mp3")
        );
        assert_eq!(nfc_path(Path::new("PIONEER/rekordbox/export.pdb")), PathBuf::from("PIONEER/rekordbox/export.pdb"));
    }

    /// A journal an earlier version wrote on a FAT32 stick mounted by macOS:
    /// its paths are the stage's listing, in NFD, while the images were
    /// written in NFC. Renaming from the listed name failed with "No such
    /// file or directory", and every later sync and import failed the same
    /// way trying to recover it (#161). It must publish, under the NFC
    /// name both databases use.
    #[test]
    fn a_journal_of_listed_nfd_names_publishes_under_the_nfc_names() {
        let root = tempfile::tempdir().unwrap();
        let journal = root.path().join(".journal");
        let nfc = "Contents/Bj\u{f6}rk/Album/Kes\u{e4}.mp3";
        let nfd = "Contents/Bjo\u{308}rk/Album/Kesa\u{308}.mp3";
        write_file(&journal.join(nfc), b"audio");
        write_file(&journal.join("PIONEER/rekordbox/export.pdb"), b"pdb");
        write_file(
            &journal.join("publication.json"),
            // As the earlier version wrote it: no `exact` field.
            &serde_json::to_vec(&serde_json::json!([
                {"path": nfd, "present": true, "had_target": false},
                {"path": "PIONEER/rekordbox/export.pdb", "present": true, "had_target": false},
            ]))
            .unwrap(),
        );
        assert_ne!(nfc, nfd);

        Publication::recover(root.path(), ".journal").unwrap();

        assert!(!journal.exists());
        let album = root.path().join("Contents/Bj\u{f6}rk/Album");
        let listed: Vec<String> = std::fs::read_dir(&album)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| !n.starts_with("._"))
            .collect();
        // The temporary directory keeps the form a name was given in, so
        // its listing shows the form the file was published under.
        assert_eq!(listed, vec!["Kes\u{e4}.mp3".to_owned()]);
        assert_eq!(std::fs::read(root.path().join(nfc)).unwrap(), b"audio");
        assert_eq!(std::fs::read(root.path().join("PIONEER/rekordbox/export.pdb")).unwrap(), b"pdb");
    }

    #[test]
    fn a_journal_entry_with_an_exact_path_is_published_as_written() {
        let root = tempfile::tempdir().unwrap();
        let journal = root.path().join(".journal");
        let nfd = "Contents/Kesa\u{308}.mp3";
        write_file(&journal.join(nfd), b"audio");
        write_file(
            &journal.join("publication.json"),
            &serde_json::to_vec(&[PublicationEntry { path: nfd.into(), present: true, had_target: Some(false), exact: true }]).unwrap(),
        );
        Publication::recover(root.path(), ".journal").unwrap();
        assert_eq!(std::fs::read(root.path().join(nfd)).unwrap(), b"audio");
    }

    #[test]
    fn an_abandoned_stage_is_deleted_and_a_stale_one_cleared() {
        let root = tempfile::tempdir().unwrap();
        let publication = Publication::new(root.path(), ".journal").unwrap();
        write_file(&publication.stage().join("Contents/a.mp3"), b"audio");
        let stage = publication.stage().to_owned();
        assert!(stage.file_name().unwrap().to_str().unwrap().starts_with(STAGE_PREFIX));
        drop(publication);
        assert!(!stage.exists());

        // What an export that could not delete its stage leaves behind
        // (exFAT on macOS lists names it will not delete): the next
        // publication on the device clears it, and nothing else.
        let left_behind = root.path().join(format!("{STAGE_PREFIX}old"));
        write_file(&left_behind.join("Contents/b.mp3"), b"audio");
        let retired = root.path().join(format!("{RETIRED_PREFIX}old"));
        write_file(&retired.join("completed/publication.json"), b"[]");
        write_file(&root.path().join(".tmpOther/keep"), b"someone else's");
        let publication = Publication::new(root.path(), ".journal").unwrap();
        assert!(!left_behind.exists());
        assert!(!retired.exists());
        assert!(root.path().join(".tmpOther/keep").exists());
        drop(publication);
    }

    #[test]
    fn a_committed_publication_leaves_no_stage_or_journal() {
        let root = tempfile::tempdir().unwrap();
        let publication = Publication::new(root.path(), ".journal").unwrap();
        write_file(&publication.stage().join("PIONEER/rekordbox/export.pdb"), b"pdb");
        publication.commit(&["PIONEER/rekordbox/export.pdb".into()]).unwrap();
        drop(publication);
        let left: Vec<String> = std::fs::read_dir(root.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert!(left.iter().all(|n| n == "PIONEER" || n == ".rbxport-write.lock"), "{left:?}");
    }

    #[test]
    fn a_failed_rename_names_the_file() {
        let root = tempfile::tempdir().unwrap();
        let journal = root.path().join(".journal");
        write_file(&journal.join("Contents/a.mp3"), b"audio");
        // A plain file where the folder must go.
        write_file(&root.path().join("Contents"), b"not a folder");
        write_file(
            &journal.join("publication.json"),
            &serde_json::to_vec(&[PublicationEntry { path: "Contents/a.mp3".into(), present: true, had_target: Some(false), exact: true }]).unwrap(),
        );
        let error = Publication::recover(root.path(), ".journal").unwrap_err();
        assert!(error.to_string().contains("Contents"), "{error}");
    }

    #[test]
    fn retained_publication_keeps_the_whole_previous_generation_until_verified() {
        let root = tempfile::tempdir().unwrap();
        write_file(&root.path().join("db-a"), b"old a");
        write_file(&root.path().join("db-b"), b"old b");
        write_file(&root.path().join("obsolete"), b"old track");
        let publication = Publication::new(root.path(), ".journal").unwrap();
        write_file(&publication.stage().join("db-a"), b"new a");
        write_file(&publication.stage().join("db-b"), b"new b");
        write_file(&publication.stage().join("new-track"), b"new audio");
        publication.commit_retained(&["db-a".into(), "db-b".into(), "new-track".into(), "obsolete".into()]).unwrap();
        assert!(Publication::validation_pending(root.path(), ".journal"));
        assert_eq!(std::fs::read(root.path().join(".journal/.previous/db-a")).unwrap(), b"old a");
        assert_eq!(std::fs::read(root.path().join(".journal/.previous/db-b")).unwrap(), b"old b");
        publication.rollback().unwrap();
        assert_eq!(std::fs::read(root.path().join("db-a")).unwrap(), b"old a");
        assert_eq!(std::fs::read(root.path().join("db-b")).unwrap(), b"old b");
        assert_eq!(std::fs::read(root.path().join("obsolete")).unwrap(), b"old track");
        assert!(!root.path().join("new-track").exists());
        drop(publication);
        Publication::recover(root.path(), ".journal").unwrap();
        Publication::recover(root.path(), ".journal").unwrap();
    }

    #[test]
    fn recovery_after_publication_still_requires_validation_before_retirement() {
        let root = tempfile::tempdir().unwrap();
        write_file(&root.path().join("db"), b"old");
        {
            let publication = Publication::new(root.path(), ".journal").unwrap();
            write_file(&publication.stage().join("db"), b"new");
            publication.commit_retained(&["db".into()]).unwrap();
        }
        Publication::recover(root.path(), ".journal").unwrap();
        assert_eq!(std::fs::read(root.path().join("db")).unwrap(), b"new");
        assert!(root.path().join(".journal/.previous/db").is_file());
        Publication::finalize_pending(root.path(), ".journal").unwrap();
        assert!(!root.path().join(".journal").exists());
        Publication::recover(root.path(), ".journal").unwrap();
    }

    #[test]
    fn rollback_can_restart_after_restoring_only_one_file() {
        let root = tempfile::tempdir().unwrap();
        write_file(&root.path().join("a"), b"old a");
        write_file(&root.path().join("b"), b"old b");
        {
            let publication = Publication::new(root.path(), ".journal").unwrap();
            write_file(&publication.stage().join("a"), b"new a");
            write_file(&publication.stage().join("b"), b"new b");
            publication.commit_retained(&["a".into(), "b".into()]).unwrap();
            write_file(&root.path().join(".journal/.rollback"), b"1");
            create_dir_all(root.path().join(".journal/.rejected")).unwrap();
            rename(&root.path().join("b"), &root.path().join(".journal/.rejected/b")).unwrap();
            rename(&root.path().join(".journal/.previous/b"), &root.path().join("b")).unwrap();
        }
        Publication::recover(root.path(), ".journal").unwrap();
        assert_eq!(std::fs::read(root.path().join("a")).unwrap(), b"old a");
        assert_eq!(std::fs::read(root.path().join("b")).unwrap(), b"old b");
        Publication::recover(root.path(), ".journal").unwrap();
    }

    #[test]
    fn relocation_is_deferred_and_restored_by_rollback() {
        let root = tempfile::tempdir().unwrap();
        write_file(&root.path().join("Contents/old.mp3"), b"audio");
        write_file(&root.path().join("db"), b"old database");
        let publication = Publication::new(root.path(), ".journal").unwrap();
        publication.stage_move(Path::new("Contents/old.mp3"), Path::new("Contents/new.mp3")).unwrap();
        write_file(&publication.stage().join("db"), b"new database");
        assert!(root.path().join("Contents/old.mp3").is_file());
        assert!(!root.path().join("Contents/new.mp3").exists());
        publication.commit_retained(&["Contents/new.mp3".into(), "db".into()]).unwrap();
        assert_eq!(std::fs::read(root.path().join("Contents/new.mp3")).unwrap(), b"audio");
        publication.rollback().unwrap();
        assert_eq!(std::fs::read(root.path().join("Contents/old.mp3")).unwrap(), b"audio");
        assert_eq!(std::fs::read(root.path().join("db")).unwrap(), b"old database");
        assert!(!root.path().join("Contents/new.mp3").exists());
    }

    #[test]
    fn overlapping_relocations_keep_both_images_through_replay_and_rollback() {
        for (from, to) in [("Contents/z.mp3", "Contents/a.mp3"), ("Contents/a.mp3", "Contents/z.mp3")] {
            for published in 0..=2 {
                let root = tempfile::tempdir().unwrap();
                write_file(&root.path().join(from), b"original audio");
                let publication = Publication::new(root.path(), ".journal").unwrap();
                publication.stage_move(Path::new(from), Path::new(to)).unwrap();
                write_file(&publication.stage().join(from), b"replacement audio");
                let mut paths = vec![PathBuf::from(from), PathBuf::from(to)]; paths.sort();
                assert_eq!(publication.prepare_overlapping_moves(&paths).unwrap(), (1, 14));
                assert_eq!(std::fs::read(publication.stage().join(to)).unwrap(), b"original audio");
                assert_eq!(std::fs::read(publication.stage().join(from)).unwrap(), b"replacement audio");
                assert!(Publication::moves(publication.stage()).unwrap().is_empty());
                // Crash after durable intent and each possible publication
                // prefix, without requiring a timing-dependent process kill.
                let entries: Vec<_> = paths.iter().map(|path| PublicationEntry {
                    path: path.clone(), present: true, had_target: Some(path == Path::new(from)), exact: true,
                }).collect();
                write_file(&publication.stage().join("publication.json"), &serde_json::to_vec(&entries).unwrap());
                write_file(&publication.stage().join(".verification-required"), b"1");
                std::fs::rename(publication.stage(), &publication.journal).unwrap();
                for entry in entries.iter().take(published) {
                    let target = root.path().join(&entry.path);
                    if target.exists() {
                        let old = publication.journal.join(".previous").join(&entry.path);
                        create_dir_all(old.parent().unwrap()).unwrap();
                        rename(&target, &old).unwrap();
                    }
                    rename(&publication.journal.join(&entry.path), &target).unwrap();
                }
                drop(publication);
                Publication::recover(root.path(), ".journal").unwrap();
                assert_eq!(std::fs::read(root.path().join(from)).unwrap(), b"replacement audio");
                assert_eq!(std::fs::read(root.path().join(to)).unwrap(), b"original audio");
                Publication::recover(root.path(), ".journal").unwrap();
                Publication::rollback_pending(root.path(), ".journal").unwrap();
                assert_eq!(std::fs::read(root.path().join(from)).unwrap(), b"original audio");
                assert!(!root.path().join(to).exists());
            }
        }
    }

    #[test]
    fn overlap_space_refusal_leaves_the_previous_generation_and_stage_intact() {
        let root = tempfile::tempdir().unwrap();
        write_file(&root.path().join("old"), b"old");
        let publication = Publication::new(root.path(), ".journal").unwrap();
        publication.stage_move(Path::new("old"), Path::new("new")).unwrap();
        write_file(&publication.stage().join("old"), b"replacement");
        let moves = std::fs::read(publication.stage().join(".moves.json")).unwrap();
        let error = publication.prepare_moves_with(&["old".into(), "new".into()], || Ok((8192, 4096)), copy).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::StorageFull);
        assert!(!root.path().join(".journal").exists());
        assert_eq!(std::fs::read(root.path().join("old")).unwrap(), b"old");
        assert_eq!(std::fs::read(publication.stage().join("old")).unwrap(), b"replacement");
        assert!(!publication.stage().join("new").exists());
        assert_eq!(std::fs::read(publication.stage().join(".moves.json")).unwrap(), moves);
    }

    #[test]
    fn planned_relocation_names_match_staged_overlap_classification() {
        for (from, replacement) in [("Contents/a.mp3", "Contents/a.mp3"),
            ("Contents/z.mp3", "Contents/z.mp3"), ("Contents/CASE.mp3", "Contents/case.mp3"),
            ("Contents/caf\u{e9}.mp3", "Contents/cafe\u{301}.mp3")] {
            let root = tempfile::tempdir().unwrap();
            write_file(&root.path().join(from), b"original");
            let stage = tempfile::tempdir_in(root.path()).unwrap();
            let paths = [PathBuf::from(replacement), PathBuf::from("Contents/new.mp3")];
            let planned = RelocationPaths::new(&paths).unwrap();
            let expected = from == replacement || same_root(&root.path().join(from), &root.path().join(replacement)).unwrap_or(false);
            assert_eq!(planned.overlaps(root.path(), None, Path::new(from)).unwrap(), expected);
            write_file(&stage.path().join(replacement), b"replacement");
            assert_eq!(planned.overlaps(root.path(), Some(stage.path()), Path::new(from)).unwrap(), expected);
            let disjoint = [PathBuf::from("Contents/new.mp3")];
            assert!(!RelocationPaths::new(&disjoint).unwrap().overlaps(root.path(), None, Path::new(from)).unwrap());
        }
    }

    #[test]
    fn disjoint_relocations_do_not_copy_or_require_extra_space() {
        let root = tempfile::tempdir().unwrap();
        write_file(&root.path().join("old"), b"audio");
        let publication = Publication::new(root.path(), ".journal").unwrap();
        publication.stage_move(Path::new("old"), Path::new("new")).unwrap();
        assert_eq!(publication.prepare_moves_with(&["new".into()], || Err(std::io::Error::other("no copy needs no space query")), copy).unwrap(), (0, 0));
        assert!(!publication.stage().join("new").exists());
        publication.commit(&["new".into()]).unwrap();
        assert_eq!(std::fs::read(root.path().join("new")).unwrap(), b"audio");
        assert!(!root.path().join("old").exists());
    }

    #[test]
    fn an_overlap_copy_error_never_starts_publication() {
        let root = tempfile::tempdir().unwrap();
        write_file(&root.path().join("old"), b"original audio");
        let publication = Publication::new(root.path(), ".journal").unwrap();
        publication.stage_move(Path::new("old"), Path::new("new")).unwrap();
        write_file(&publication.stage().join("old"), b"replacement audio");
        let failed = |_: &Path, target: &Path| {
            // A partial write followed by ENOSPC must remain a stage, not an
            // intent that could publish truncated audio during recovery.
            write_file(target, b"partial");
            Err(std::io::Error::new(std::io::ErrorKind::StorageFull, "fixture disk full"))
        };
        let error = publication.prepare_moves_with(&["old".into(), "new".into()], || Ok((u64::MAX, 4096)), failed).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::StorageFull);
        assert!(!root.path().join(".journal").exists());
        assert!(!publication.stage().join("publication.json").exists());
        assert_eq!(std::fs::read(root.path().join("old")).unwrap(), b"original audio");
        assert_eq!(std::fs::read(publication.stage().join("old")).unwrap(), b"replacement audio");
        assert_eq!(Publication::moves(publication.stage()).unwrap().len(), 1);
        assert!(publication.commit(&["old".into(), "new".into()]).is_err(), "an ignored copy error cannot promote its partial image");
        assert!(!root.path().join(".journal").exists());
        let stage = publication.stage().to_owned();
        drop(publication);
        assert!(!stage.exists());
    }

    #[test]
    fn overlap_detection_follows_the_filesystems_actual_name_equivalence() {
        for (from, replacement) in [("Contents/Source.mp3", "Contents/source.mp3"), ("Contents/Caf\u{e9}.mp3", "Contents/Cafe\u{301}.mp3")] {
            let root = tempfile::tempdir().unwrap();
            write_file(&root.path().join(from), b"original audio");
            let aliases = root.path().join(replacement).exists();
            let publication = Publication::new(root.path(), ".journal").unwrap();
            publication.stage_move(Path::new(from), Path::new("Contents/new.mp3")).unwrap();
            write_file(&publication.stage().join(replacement), b"replacement audio");
            let mut paths = vec![PathBuf::from(replacement), PathBuf::from("Contents/new.mp3")]; paths.sort();
            let prepared = publication.prepare_overlapping_moves(&paths).unwrap();
            assert_eq!(prepared, if aliases { (1, 14) } else { (0, 0) });
            publication.commit(&paths).unwrap();
            assert_eq!(std::fs::read(root.path().join("Contents/new.mp3")).unwrap(), b"original audio");
            assert_eq!(std::fs::read(root.path().join(replacement)).unwrap(), b"replacement audio");
        }
    }

    #[test]
    fn aliased_relocation_destinations_cannot_overwrite_a_staged_original() {
        let root = tempfile::tempdir().unwrap();
        write_file(&root.path().join("one"), b"original one");
        write_file(&root.path().join("two"), b"original two");
        let aliases = root.path().join("ONE").exists();
        let publication = Publication::new(root.path(), ".journal").unwrap();
        publication.stage_move(Path::new("one"), Path::new("DEST")).unwrap();
        publication.stage_move(Path::new("two"), Path::new("dest")).unwrap();
        write_file(&publication.stage().join("one"), b"replacement one");
        write_file(&publication.stage().join("two"), b"replacement two");
        let result = publication.prepare_overlapping_moves(&["DEST".into(), "dest".into(), "one".into(), "two".into()]);
        if aliases {
            assert!(result.is_err());
            assert_eq!(std::fs::read(publication.stage().join("DEST")).unwrap(), b"original one");
            assert!(!root.path().join(".journal").exists());
        } else {
            assert_eq!(result.unwrap(), (2, 24));
            assert_eq!(std::fs::read(publication.stage().join("dest")).unwrap(), b"original two");
        }
        assert_eq!(std::fs::read(root.path().join("one")).unwrap(), b"original one");
        assert_eq!(std::fs::read(root.path().join("two")).unwrap(), b"original two");
        assert_eq!(std::fs::read(publication.stage().join("one")).unwrap(), b"replacement one");
        assert_eq!(std::fs::read(publication.stage().join("two")).unwrap(), b"replacement two");
    }

    #[test]
    fn a_relocation_source_also_named_for_deletion_remains_recoverable() {
        for (from, to) in [("z", "a"), ("a", "z")] {
            let root = tempfile::tempdir().unwrap();
            write_file(&root.path().join(from), b"original audio");
            let publication = Publication::new(root.path(), ".journal").unwrap();
            publication.stage_move(Path::new(from), Path::new(to)).unwrap();
            let mut paths = vec![from.into(), to.into()]; paths.sort();
            publication.commit_retained(&paths).unwrap();
            assert!(!root.path().join(from).exists());
            assert_eq!(std::fs::read(root.path().join(to)).unwrap(), b"original audio");
            publication.rollback().unwrap();
            assert_eq!(std::fs::read(root.path().join(from)).unwrap(), b"original audio");
            assert!(!root.path().join(to).exists());
        }
    }

    #[test]
    fn an_alias_deletion_cannot_consume_a_relocation_source() {
        for (from, deleted) in [("Middle.mp3", "middle.mp3"), ("Middle-Caf\u{e9}.mp3", "Middle-Cafe\u{301}.mp3")] {
            for to in ["z-destination.mp3", "0-destination.mp3"] {
                let root = tempfile::tempdir().unwrap();
                write_file(&root.path().join(from), b"original audio");
                let aliases = root.path().join(deleted).exists();
                let publication = Publication::new(root.path(), ".journal").unwrap();
                publication.stage_move(Path::new(from), Path::new(to)).unwrap();
                let mut paths = vec![deleted.into(), to.into()]; paths.sort();
                publication.commit_retained(&paths).unwrap();
                assert_eq!(std::fs::read(root.path().join(to)).unwrap(), b"original audio");
                assert!(!root.path().join(from).exists());
                assert_eq!(Publication::moves(&publication.journal).unwrap().is_empty(), aliases,
                    "materialize only aliases confirmed by this filesystem");
                publication.rollback().unwrap();
                assert_eq!(std::fs::read(root.path().join(from)).unwrap(), b"original audio");
                assert!(!root.path().join(to).exists());
            }
        }
    }

    #[test]
    fn every_retained_publication_move_boundary_can_replay_or_roll_back_twice() {
        // Every before/after rename state for a database pair and a deletion.
        // The record is written after fixture images so replay's timestamp
        // conflict detector sees these as the transaction's own operations.
        for boundary in 0..=5 {
            for rollback in [false, true] {
                let root = tempfile::tempdir().unwrap();
                let journal = root.path().join(".journal");
                let entries: Vec<_> = ["a", "b", "obsolete"].iter().map(|name| PublicationEntry {
                    path: (*name).into(), present: *name != "obsolete", had_target: Some(true), exact: true,
                }).collect();
                for name in ["a", "b", "obsolete"] { write_file(&root.path().join(name), b"old"); }
                for name in ["a", "b"] { write_file(&journal.join(name), b"new"); }
                write_file(&journal.join(".verification-required"), b"1");
                create_dir_all(journal.join(".previous")).unwrap();
                let steps = [("a", true), ("a", false), ("b", true), ("b", false), ("obsolete", true)];
                for (name, backup) in steps.iter().take(boundary) {
                    if *backup { rename(&root.path().join(name), &journal.join(".previous").join(name)).unwrap(); }
                    else { rename(&journal.join(name), &root.path().join(name)).unwrap(); }
                }
                write_file(&journal.join("publication.json"), &serde_json::to_vec(&entries).unwrap());
                if rollback { write_file(&journal.join(".rollback"), b"1"); }
                Publication::recover(root.path(), ".journal").unwrap();
                Publication::recover(root.path(), ".journal").unwrap();
                let expected: &[u8] = if rollback { b"old" } else { b"new" };
                assert_eq!(std::fs::read(root.path().join("a")).unwrap(), expected, "boundary {boundary}, rollback {rollback}");
                assert_eq!(std::fs::read(root.path().join("b")).unwrap(), expected);
                assert_eq!(root.path().join("obsolete").exists(), rollback);
                if !rollback { Publication::finalize_pending(root.path(), ".journal").unwrap(); }
                assert!(!journal.exists());
            }
        }
    }

    fn pending_recovery_fixture(root: &Path) {
        write_file(&root.join("track.bin"), b"old");
        let publication = Publication::new(root, ".checked-journal").unwrap();
        write_file(&publication.stage().join("track.bin"), b"new");
        publication.commit_retained(&[PathBuf::from("track.bin")]).unwrap();
        write_file(&root.join(".checked-journal/.incomplete"), b"track.bin");
    }

    fn pending_recovery_image(root: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
        fn collect(root: &Path, at: &Path, out: &mut std::collections::BTreeMap<PathBuf, Vec<u8>>) {
            for entry in std::fs::read_dir(at).unwrap() {
                let entry = entry.unwrap();
                if entry.file_type().unwrap().is_dir() { collect(root, &entry.path(), out); }
                else { out.insert(entry.path().strip_prefix(root).unwrap().to_owned(), std::fs::read(entry.path()).unwrap()); }
            }
        }
        let mut out = std::collections::BTreeMap::new(); collect(root, root, &mut out); out
    }

    fn pending_recovery_restore(pending: &PendingRecovery<'_>, stop: Option<usize>) -> std::io::Result<bool> {
        let lock = std::fs::OpenOptions::new().read(true).write(true).open(pending.root().join(".rbxport-write.lock"))?;
        assert!(fs2::FileExt::try_lock_exclusive(&lock).is_err(), "the entire callback retains the volume lock");
        let marker = pending.journal().join(".format-owned-intent");
        if !marker.exists() { write(&marker, b"1")?; }
        let mut completed = 0;
        pending.restore_previous(&mut |path, point| {
            assert_eq!(path, Path::new("track.bin"));
            let current = std::fs::read(pending.root().join(path)).ok();
            let previous = std::fs::read(pending.journal().join(".previous").join(path)).ok();
            let rejected = std::fs::read(pending.journal().join(".rejected").join(path)).ok();
            let valid = matches!((current.as_deref(), previous.as_deref(), rejected.as_deref()),
                (Some(b"new"), Some(b"old"), None) | (None, Some(b"old"), Some(b"new")) | (Some(b"old"), None, Some(b"new")));
            if !valid { return Err(std::io::Error::other("changed generated image")); }
            if point == RecoveryPoint::After {
                if stop == Some(completed) { return Err(std::io::ErrorKind::Interrupted.into()); }
                completed += 1;
            }
            Ok(())
        })?;
        assert_eq!(std::fs::read(pending.root().join("track.bin"))?, b"old");
        assert!(!pending.journal().join(".rollback").exists());
        pending.retire()?;
        Ok(true)
    }

    #[test]
    fn pending_recovery_keeps_lock_and_generic_refusal_at_each_restore_boundary() {
        for boundary in 0..2 {
            let root = tempfile::tempdir().unwrap(); pending_recovery_fixture(root.path());
            let error = Publication::recover_with(root.path(), ".checked-journal", |pending| pending_recovery_restore(pending, Some(boundary))).unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::Interrupted);
            assert!(!root.path().join(".checked-journal/.rollback").exists());
            let before = pending_recovery_image(root.path());
            assert!(Publication::recover(root.path(), ".checked-journal").is_err());
            assert_eq!(pending_recovery_image(root.path()), before);
            Publication::recover_with(root.path(), ".checked-journal", |pending| pending_recovery_restore(pending, None)).unwrap();
            assert_eq!(std::fs::read(root.path().join("track.bin")).unwrap(), b"old");
            assert!(!root.path().join(".checked-journal").exists());
        }
    }

    #[test]
    fn pending_recovery_rejects_changed_target_before_resume_or_retirement() {
        let root = tempfile::tempdir().unwrap(); pending_recovery_fixture(root.path());
        assert!(Publication::recover_with(root.path(), ".checked-journal", |pending| pending_recovery_restore(pending, Some(0))).is_err());
        write_file(&root.path().join("track.bin"), b"foreign");
        let before = pending_recovery_image(root.path());
        assert!(Publication::recover_with(root.path(), ".checked-journal", |pending| pending_recovery_restore(pending, None)).is_err());
        assert_eq!(pending_recovery_image(root.path()), before);
    }

    #[test]
    fn pending_recovery_rejects_replaced_journal_directory() {
        let root = tempfile::tempdir().unwrap(); pending_recovery_fixture(root.path());
        let error = Publication::recover_with(root.path(), ".checked-journal", |pending| {
            std::fs::rename(pending.journal(), root.path().join("saved-journal"))?;
            std::fs::create_dir(pending.journal())?;
            pending.check_root()?;
            unreachable!("a replaced journal must not authorize restoration")
        }).unwrap_err();
        assert!(error.to_string().starts_with("Recovery journal changed"));
        assert_eq!(std::fs::read(root.path().join("saved-journal/.previous/track.bin")).unwrap(), b"old");
        assert_eq!(std::fs::read(root.path().join("track.bin")).unwrap(), b"new");
    }

    /// A test that could not check what it claims says so in ordinary test
    /// output: written straight to stderr, which the harness does not capture.
    fn report_skip(test: &str, reason: &str) {
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), "NOT VERIFIED: {test}: {reason}");
    }

    /// Restores write permission on drop, so a failing assertion cannot
    /// leave a read-only directory behind in the temp dir.
    #[cfg(unix)]
    struct DirLock(PathBuf);

    #[cfg(unix)]
    impl Drop for DirLock {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
        }
    }

    /// Makes `dir` refuse new entries and removals, so the next rename into
    /// or out of it fails inside `finish`. `None`, reported as a skip, where
    /// permissions are not enforced (running as root): the caller must
    /// return, and the test has verified nothing.
    #[cfg(unix)]
    fn lock_directory(test: &str, dir: &Path) -> Option<DirLock> {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let lock = DirLock(dir.to_path_buf());
        let probe = dir.join(".probe");
        if std::fs::write(&probe, b"").is_ok() {
            let _ = std::fs::remove_file(probe);
            report_skip(test, "directory permissions are not enforced here; skipped");
            return None;
        }
        Some(lock)
    }

    #[cfg(not(unix))]
    #[test]
    fn publication_failing_midway_needs_unix_permissions() {
        report_skip("publication_failing_*", "mid-publication failures are injected with Unix directory permissions");
    }

    const MIXED_DB: &str = "PIONEER/rekordbox/exportLibrary.db";
    const MIXED_PDB: &str = "PIONEER/rekordbox/export.pdb";
    const MIXED_ANLZ: &str = "PIONEER/USBANLZ/P001/0001/ANLZ0000.DAT";
    const MIXED_NEW: &str = "PIONEER/USBANLZ/P002/0002/ANLZ0000.DAT";
    const MIXED_GONE: &str = "Contents/gone.mp3";

    /// A publication in publish order: replacements of the database and an
    /// analysis file, a relocation, a new file, a second replacement in the
    /// database's directory, then a deletion.
    fn mixed_publication(root: &Path) -> (Publication, Vec<PathBuf>) {
        for path in [MIXED_DB, MIXED_PDB, MIXED_ANLZ, MIXED_GONE] {
            write_file(&root.join(path), b"old");
        }
        write_file(&root.join("Contents/a.mp3"), b"audio");
        std::fs::create_dir_all(root.join("PIONEER/USBANLZ/P002/0002")).unwrap();
        let publication = Publication::new(root, ".journal").unwrap();
        for path in [MIXED_DB, MIXED_PDB, MIXED_ANLZ, MIXED_NEW] {
            write_file(&publication.stage().join(path), b"new");
        }
        publication.stage_move(Path::new("Contents/a.mp3"), Path::new("Contents/b.mp3")).unwrap();
        let paths = [MIXED_DB, MIXED_ANLZ, "Contents/b.mp3", MIXED_NEW, MIXED_PDB, MIXED_GONE].map(PathBuf::from).to_vec();
        (publication, paths)
    }

    /// Every path holds its old or its new file. At most the entry whose
    /// rename failed may be in between, so a reader never meets a missing
    /// database or analysis file that this publication had not reached.
    #[cfg(unix)]
    fn assert_each_target_is_old_or_new(root: &Path) {
        for path in [MIXED_DB, MIXED_PDB, MIXED_ANLZ] {
            let bytes = std::fs::read(root.join(path));
            assert!(bytes.is_ok(), "{path} is missing");
            let bytes = bytes.unwrap();
            assert!(bytes == b"old" || bytes == b"new", "{path}");
        }
        assert_ne!(root.join("Contents/a.mp3").is_file(), root.join("Contents/b.mp3").is_file());
        assert!(!root.join(MIXED_NEW).exists() || std::fs::read(root.join(MIXED_NEW)).unwrap() == b"new");
    }

    fn assert_mixed_new_generation(root: &Path) {
        for path in [MIXED_DB, MIXED_PDB, MIXED_ANLZ, MIXED_NEW] {
            assert_eq!(std::fs::read(root.join(path)).unwrap(), b"new", "{path}");
        }
        assert!(!root.join("Contents/a.mp3").exists());
        assert_eq!(std::fs::read(root.join("Contents/b.mp3")).unwrap(), b"audio");
        assert!(!root.join(MIXED_GONE).exists());
        assert!(!root.join(".journal").exists());
    }

    fn assert_mixed_old_generation(root: &Path) {
        for path in [MIXED_DB, MIXED_PDB, MIXED_ANLZ, MIXED_GONE] {
            assert_eq!(std::fs::read(root.join(path)).unwrap(), b"old", "{path}");
        }
        assert_eq!(std::fs::read(root.join("Contents/a.mp3")).unwrap(), b"audio");
        assert!(!root.join("Contents/b.mp3").exists());
        assert!(!root.join(MIXED_NEW).exists());
        assert!(!root.join(".journal").exists());
    }

    /// A publish rename that fails (a stick pulled, a full directory) stops
    /// the publication with every file it had not reached still in place,
    /// then replays to the new generation.
    #[cfg(unix)]
    #[test]
    fn publication_failing_at_a_new_file_leaves_later_replacements_in_place() {
        let root = tempfile::tempdir().unwrap();
        let (publication, paths) = mixed_publication(root.path());
        let test = "publication_failing_at_a_new_file_leaves_later_replacements_in_place";
        let Some(lock) = lock_directory(test, &root.path().join("PIONEER/USBANLZ/P002/0002")) else { return };
        let error = publication.commit(&paths).unwrap_err();
        drop(publication);
        drop(lock);
        assert!(error.to_string().contains(MIXED_NEW), "{error}");
        assert_each_target_is_old_or_new(root.path());
        assert_eq!(std::fs::read(root.path().join(MIXED_DB)).unwrap(), b"new");
        assert_eq!(std::fs::read(root.path().join(MIXED_PDB)).unwrap(), b"old");
        Publication::recover(root.path(), ".journal").unwrap();
        Publication::recover(root.path(), ".journal").unwrap();
        assert_mixed_new_generation(root.path());
    }

    /// A set-aside rename that fails stops with earlier entries published
    /// and later ones untouched, never with earlier targets moved away.
    #[cfg(unix)]
    #[test]
    fn publication_failing_at_a_replacement_leaves_no_target_missing() {
        let root = tempfile::tempdir().unwrap();
        let (publication, paths) = mixed_publication(root.path());
        let test = "publication_failing_at_a_replacement_leaves_no_target_missing";
        let Some(lock) = lock_directory(test, &root.path().join("PIONEER/USBANLZ/P001/0001")) else { return };
        let error = publication.commit(&paths).unwrap_err();
        drop(publication);
        assert!(error.to_string().contains(MIXED_ANLZ), "{error}");
        assert_each_target_is_old_or_new(root.path());
        assert_eq!(std::fs::read(root.path().join(MIXED_DB)).unwrap(), b"new");
        assert_eq!(std::fs::read(root.path().join(MIXED_PDB)).unwrap(), b"old");
        // Replay meets the same refusal without moving anything else.
        let error = Publication::recover(root.path(), ".journal").unwrap_err();
        assert!(error.to_string().contains(MIXED_ANLZ), "{error}");
        assert_each_target_is_old_or_new(root.path());
        assert_eq!(std::fs::read(root.path().join(MIXED_PDB)).unwrap(), b"old");
        drop(lock);
        Publication::recover(root.path(), ".journal").unwrap();
        assert_mixed_new_generation(root.path());
    }

    /// The retained path: a failed publication rolls the whole previous
    /// generation back, including the relocation and the created file. The
    /// batched-barrier entry point publishes and rolls back the same way.
    #[cfg(unix)]
    #[test]
    fn retained_publication_failing_midway_rolls_back_every_entry() {
        for staged in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let (publication, paths) = mixed_publication(root.path());
            let test = "retained_publication_failing_midway_rolls_back_every_entry";
            let Some(lock) = lock_directory(test, &root.path().join("PIONEER/USBANLZ/P002/0002")) else { return };
            let error = if staged {
                publication.commit_retained_staged_with_absent(&paths, &BTreeSet::new()).unwrap_err()
            } else {
                publication.commit_retained(&paths).unwrap_err()
            };
            assert!(error.to_string().contains(MIXED_NEW), "{error}");
            assert!(Publication::validation_pending(root.path(), ".journal"));
            assert_each_target_is_old_or_new(root.path());
            drop(lock);
            publication.rollback().unwrap();
            drop(publication);
            assert_mixed_old_generation(root.path());
        }
    }

    use std::collections::BTreeSet;

    /// Barriers that never batch, as on any filesystem but macOS FAT.
    fn serial(_: &Publication, _: &[PathBuf], _: &[PathBuf]) -> bool {
        false
    }

    /// The batch receives exactly the staged images that intent records, and
    /// every staged directory, children before parents and the stage last.
    /// Whether it batches or falls back, the same generation is published.
    #[test]
    fn staged_barrier_receives_the_intent_images_and_publishes_either_way() {
        for batched in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let (publication, paths) = mixed_publication(root.path());
            let seen = std::cell::RefCell::new(None);
            let synced = publication
                .commit_with_staged_sync(&paths, &BTreeSet::new(), |_, files, directories| {
                    *seen.borrow_mut() = Some((files.to_vec(), directories.to_vec()));
                    Ok(batched)
                })
                .unwrap();
            assert_eq!(synced, batched);
            let (files, directories) = seen.into_inner().unwrap();
            assert_eq!(files, [MIXED_DB, MIXED_ANLZ, MIXED_NEW, MIXED_PDB].map(PathBuf::from));
            for (index, directory) in directories.iter().enumerate() {
                assert!(directories[index + 1..].iter().all(|later| !later.starts_with(directory)), "{directories:?}");
            }
            assert_eq!(directories.last(), Some(&PathBuf::new()));
            assert!(directories.contains(&PathBuf::from("PIONEER/USBANLZ/P002/0002")));
            assert_mixed_new_generation(root.path());
        }
    }

    /// A batched barrier failure stops the commit before intent, leaving the
    /// destination untouched, as a serial barrier failure does.
    #[test]
    fn staged_barrier_failure_never_publishes_intent_or_changes_destination() {
        let root = tempfile::tempdir().unwrap();
        let (publication, paths) = mixed_publication(root.path());
        let result = publication.commit_with_staged_sync(&paths, &BTreeSet::new(), |_, _, _| {
            Err(std::io::Error::new(std::io::ErrorKind::StorageFull, "injected"))
        });
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::StorageFull);
        assert!(!root.path().join(".journal").exists());
        assert!(!publication.stage().join("publication.json").exists());
        drop(publication);
        assert_mixed_old_generation(root.path());
    }

    #[test]
    fn publication_input_check_runs_after_staging_barriers() {
        for batched in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let witness = root.path().join("input.db");
            std::fs::write(&witness, b"original").unwrap();
            let (publication, paths) = mixed_publication(root.path());
            let result = publication.commit_with_staged_check(
                &paths, &BTreeSet::new(),
                |_, _, _| {
                    std::fs::write(&witness, b"external")?;
                    Ok(batched)
                },
                || -> std::io::Result<()> {
                    assert_eq!(std::fs::read(&witness)?, b"external");
                    assert!(publication.stage().join("publication.json").is_file());
                    Err(std::io::Error::other("Input changed"))
                },
            );
            assert_eq!(result.unwrap_err().to_string(), "Input changed");
            assert!(!root.path().join(".journal").exists());
            drop(publication);
            assert_mixed_old_generation(root.path());
            assert_eq!(std::fs::read(&witness).unwrap(), b"external");
        }
    }

    /// After batched barriers, a staged image that appeared, vanished or
    /// moved was not synchronized: refuse before intent.
    #[test]
    fn staged_barrier_rejects_presence_or_move_changes_before_intent() {
        for change in ["appear", "disappear", "move"] {
            let root = tempfile::tempdir().unwrap();
            std::fs::write(root.path().join("file"), b"old").unwrap();
            std::fs::write(root.path().join("source"), b"source").unwrap();
            let publication = Publication::new(root.path(), ".journal").unwrap();
            if change == "disappear" {
                std::fs::write(publication.stage().join("file"), b"new").unwrap();
            }
            let result = publication.commit_with_staged_sync(&["file".into()], &BTreeSet::new(), |owner, _, _| {
                match change {
                    "appear" => std::fs::write(owner.stage().join("file"), b"new")?,
                    "disappear" => std::fs::remove_file(owner.stage().join("file"))?,
                    _ => owner.stage_move(Path::new("source"), Path::new("moved"))?,
                }
                Ok(true)
            });
            assert!(result.is_err(), "{change}");
            assert_eq!(std::fs::read(root.path().join("file")).unwrap(), b"old");
            assert_eq!(std::fs::read(root.path().join("source")).unwrap(), b"source");
            assert!(!root.path().join("moved").exists());
            assert!(!root.path().join(".journal").exists());
            assert!(!publication.stage().join("publication.json").exists());
        }
    }

    /// The occupied-path protection holds on the batched path: a new
    /// destination that is occupied before the barriers, or becomes occupied
    /// while they run, stops publication before intent, batched or not.
    #[test]
    fn staged_barrier_keeps_expected_absent_targets_protected() {
        for (batched, during) in [(false, false), (true, false), (false, true), (true, true)] {
            let root = tempfile::tempdir().unwrap();
            let publication = Publication::new(root.path(), ".journal").unwrap();
            write_file(&publication.stage().join("Contents/new.mp3"), b"new");
            let absent = BTreeSet::from([PathBuf::from("Contents/new.mp3")]);
            let arrive = || write_file(&root.path().join("Contents/new.mp3"), b"arrived");
            if !during {
                arrive();
            }
            let called = std::cell::Cell::new(false);
            let error = publication
                .commit_with_staged_sync(&[PathBuf::from("Contents/new.mp3")], &absent, |_, _, _| {
                    called.set(true);
                    if during {
                        arrive();
                    }
                    Ok(batched)
                })
                .unwrap_err();
            assert_eq!(called.get(), during, "an occupied target refuses before any barrier");
            assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
            assert!(error.to_string().contains("Publication target appeared"), "{error}");
            assert_eq!(std::fs::read(root.path().join("Contents/new.mp3")).unwrap(), b"arrived");
            assert!(!root.path().join(".journal").exists());
            assert_eq!(std::fs::read(publication.stage().join("Contents/new.mp3")).unwrap(), b"new");
        }
        // The public entry point carries the same set.
        let root = tempfile::tempdir().unwrap();
        let publication = Publication::new(root.path(), ".journal").unwrap();
        write_file(&publication.stage().join("Contents/new.mp3"), b"new");
        write_file(&root.path().join("Contents/new.mp3"), b"arrived");
        let absent = BTreeSet::from([PathBuf::from("Contents/new.mp3")]);
        let error = publication
            .commit_retained_staged_with_absent(&[PathBuf::from("Contents/new.mp3")], &absent)
            .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert!(!root.path().join(".journal").exists());
    }

    /// The opt-in entry point keeps the retained contract: validation is
    /// pending after publication, and rollback restores the old generation.
    #[test]
    fn staged_barrier_opt_in_keeps_retained_verification_and_rollback() {
        let root = tempfile::tempdir().unwrap();
        let (publication, paths) = mixed_publication(root.path());
        let staged_synced = publication.commit_retained_staged_with_absent(&paths, &BTreeSet::new()).unwrap();
        if !staged_synced {
            report_skip(
                "staged_barrier_opt_in_keeps_retained_verification_and_rollback",
                "batched barriers not admitted (temp dir is not macOS FAT); only the serial fallback was checked",
            );
        }
        assert!(Publication::validation_pending(root.path(), ".journal"));
        for path in [MIXED_DB, MIXED_PDB, MIXED_ANLZ, MIXED_NEW] {
            assert_eq!(std::fs::read(root.path().join(path)).unwrap(), b"new", "{path}");
        }
        publication.rollback().unwrap();
        drop(publication);
        assert_mixed_old_generation(root.path());
    }

    /// Timing observation, not a test: run by hand with
    /// `RBXPORT_FAT_OBSERVE=<dir on a disposable FAT image>` and
    /// `--ignored --nocapture`. Publishes the same staged set serially and
    /// batched, and reports whether the batch was admitted.
    #[test]
    #[ignore = "observation on a disposable FAT image; needs RBXPORT_FAT_OBSERVE"]
    fn staged_barrier_fat_observation() {
        use std::io::Write as _;
        let Some(base) = std::env::var_os("RBXPORT_FAT_OBSERVE").map(PathBuf::from) else {
            report_skip("staged_barrier_fat_observation", "RBXPORT_FAT_OBSERVE is not set");
            return;
        };
        let files: usize = std::env::var("RBXPORT_FAT_OBSERVE_FILES").ok().and_then(|n| n.parse().ok()).unwrap_or(300);
        let rounds: usize = std::env::var("RBXPORT_FAT_OBSERVE_ROUNDS").ok().and_then(|n| n.parse().ok()).unwrap_or(3);
        let payload = vec![7u8; 64 * 1024];
        for round in 0..rounds {
            for batched in [false, true] {
                let root = base.join(format!("observe-{round}-{batched}"));
                let _ = std::fs::remove_dir_all(&root);
                std::fs::create_dir_all(&root).unwrap();
                let publication = Publication::new(&root, ".journal").unwrap();
                let paths: Vec<PathBuf> = (0..files)
                    .map(|i| PathBuf::from(format!("PIONEER/USBANLZ/P{:03}/{:04}/ANLZ0000.DAT", i % 32, i)))
                    .collect();
                for path in &paths {
                    write_file(&publication.stage().join(path), &payload);
                }
                // Times the pre-intent barriers alone. The serial arm issues
                // the same flushes the serial path does, then reports them
                // done so the commit does not repeat them.
                let barrier_time = std::cell::Cell::new(Duration::ZERO);
                let started = std::time::Instant::now();
                let synced = publication
                    .commit_with_staged_sync(&paths, &BTreeSet::new(), |owner, images, directories| {
                        let barriers = std::time::Instant::now();
                        let synced = if batched {
                            staged_sync::flush(owner, images, directories)?
                        } else {
                            for image in images {
                                flush(&std::fs::OpenOptions::new().write(true).open(owner.stage().join(image))?)?;
                            }
                            for directory in directories {
                                sync_dir(&owner.stage().join(directory))?;
                            }
                            serial(owner, images, directories)
                        };
                        barrier_time.set(barriers.elapsed());
                        Ok(synced || !batched)
                    })
                    .unwrap();
                let elapsed = started.elapsed();
                drop(publication);
                let _ = writeln!(
                    std::io::stderr(),
                    "observation round={round} mode={} files={files} staged_synced={} barrier_ms={} publication_ms={}",
                    if batched { "batched" } else { "serial" },
                    synced && batched,
                    barrier_time.get().as_millis(),
                    elapsed.as_millis()
                );
                assert!(synced || !cfg!(target_os = "macos"), "batched path not admitted");
                std::fs::remove_dir_all(&root).unwrap();
            }
        }
    }

    /// A FAT image mounted at a folder of the test's own, or `None` where
    /// `hdiutil` cannot make or attach one. Detached on drop.
    #[cfg(target_os = "macos")]
    struct FatMount {
        mount: PathBuf,
        _dir: tempfile::TempDir,
    }

    #[cfg(target_os = "macos")]
    fn fat_mount() -> Option<FatMount> {
        let dir = tempfile::tempdir().ok()?;
        let image = dir.path().join("stick.dmg");
        let mount = dir.path().join("mnt");
        std::fs::create_dir(&mount).ok()?;
        let ran = |command: &mut std::process::Command| command.output().ok().filter(|o| o.status.success());
        ran(std::process::Command::new("hdiutil").args(["create", "-quiet", "-size", "64m", "-fs", "MS-DOS FAT32", "-volname", "RBX778", "-o"]).arg(&image))?;
        ran(std::process::Command::new("hdiutil").args(["attach", "-quiet", "-nobrowse", "-mountpoint"]).arg(&mount).arg(&image))?;
        Some(FatMount { mount: mount.canonicalize().ok()?, _dir: dir })
    }

    #[cfg(target_os = "macos")]
    impl Drop for FatMount {
        fn drop(&mut self) {
            let _ = std::process::Command::new("hdiutil").args(["detach", "-quiet", "-force"]).arg(&self.mount).status();
        }
    }

    /// #778: macOS 15.1.1 gives the root of a FAT volume a new inode after
    /// every write, so a stick nobody had touched was refused as "changed".
    /// The tolerance is only for the root of a FAT mount, and only when the
    /// device is the one captured: another folder of the same stick, or a
    /// folder on another volume, must still match exactly.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_fat_mount_root_tolerates_inode_drift_and_nothing_else_does() {
        let Some(stick) = fat_mount() else {
            eprintln!("skipping: hdiutil could not create or attach a FAT image here");
            return;
        };
        let root = &stick.mount;
        let folder = root.join("PIONEER");
        std::fs::create_dir(&folder).unwrap();
        let as_root = same_file::Handle::from_path(root).unwrap();
        // A different inode on the same device stands in for the drift, which
        // only the affected macOS releases produce.
        let drifted = same_file::Handle::from_path(&folder).unwrap();
        assert_eq!(as_root.dev(), drifted.dev());
        assert_ne!(as_root, drifted);
        assert!(is_fat_mount_root(root));
        assert!(fat_root_inode_drifted(root, &as_root, &drifted));
        // The same inode change under a folder of the stick is a replacement.
        assert!(!is_fat_mount_root(&folder));
        assert!(!fat_root_inode_drifted(&folder, &as_root, &drifted));
        // Another volume at the path never matches, whatever its inodes are.
        let boot = tempfile::tempdir().unwrap();
        let elsewhere = same_file::Handle::from_path(boot.path()).unwrap();
        assert_ne!(as_root.dev(), elsewhere.dev());
        assert!(!fat_root_inode_drifted(root, &as_root, &elsewhere));
        assert!(!is_fat_mount_root(boot.path()));
        // The guard captured at the root keeps accepting it through writes.
        let identity = VolumeIdentity::capture(root).unwrap();
        write_file(&folder.join("a"), b"a");
        identity.check(root).unwrap();
    }

    /// #778: `f_mntonname` is `c_char`, signed on macOS; non-ASCII volume names
    /// must keep every byte up to the first NUL.
    #[cfg(target_os = "macos")]
    #[test]
    fn mount_path_bytes_keeps_signed_bytes_up_to_the_nul() {
        use std::ffi::{c_char, OsStr};
        use std::os::unix::ffi::OsStrExt;
        fn raw(bytes: &[u8], len: usize) -> Vec<c_char> {
            let mut v = vec![0_u8; len];
            v[..bytes.len()].copy_from_slice(bytes);
            v.into_iter().map(|b| c_char::from_ne_bytes([b])).collect()
        }
        // ASCII is unchanged, and an empty buffer or leading NUL gives nothing.
        assert_eq!(mount_path_bytes(&raw(b"/Volumes/DJ\0tail", 32)), b"/Volumes/DJ");
        assert_eq!(mount_path_bytes(&[]), b"");
        assert_eq!(mount_path_bytes(&[0, c_char::from_ne_bytes(*b"a")]), b"");
        // No NUL: the whole buffer.
        assert_eq!(mount_path_bytes(&raw(b"/Volumes/X", 10)), b"/Volumes/X");
        // Every high byte survives, including 0x80 and 0xff.
        let all: Vec<u8> = (1..=255u8).collect();
        assert_eq!(mount_path_bytes(&raw(&all, 300)), all);
        // Precomposed, CJK, uppercase accent and NFD names round-trip exactly
        // and stay distinct from each other.
        let names = ["DJ M\u{fc}sic", "\u{97f3}\u{697d}", "CAF\u{c9}", "DJ Mu\u{308}sic", "CAFE\u{301}"];
        let mut seen = Vec::new();
        for name in names {
            let path = format!("/Volumes/{name}");
            let got = mount_path_bytes(&raw(path.as_bytes(), 1024));
            assert_eq!(got, path.as_bytes());
            assert_eq!(Path::new(OsStr::from_bytes(&got)), Path::new(&path));
            assert!(!seen.contains(&got));
            seen.push(got);
        }
        // Embedded termination stops before the multibyte tail.
        let cut = "/Volumes/M\u{fc}\0\u{fc}x";
        assert_eq!(mount_path_bytes(&raw(cut.as_bytes(), 64)), "/Volumes/M\u{fc}".as_bytes());
        // A different byte never compares equal (no truncation to a prefix).
        assert_ne!(Path::new(OsStr::from_bytes(&mount_path_bytes(&raw("/Volumes/M\u{fc}".as_bytes(), 64)))), Path::new("/Volumes/M"));
    }

    /// Wiring: the three production comparisons (`root_unchanged`,
    /// `VolumeIdentity::check`, `Publication::check_root`) must each accept a
    /// drifted FAT mount-root handle and refuse a folder or another device.
    /// A different inode on the same device stands in for the drift.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_production_root_checks_apply_the_fat_root_drift_tolerance() {
        let Some(stick) = fat_mount() else {
            eprintln!("skipping: hdiutil could not create or attach a FAT image here");
            return;
        };
        let root = &stick.mount;
        let folder = root.join("PIONEER");
        std::fs::create_dir(&folder).unwrap();
        let drifted = || same_file::Handle::from_path(&folder).unwrap();
        let root_handle = || same_file::Handle::from_path(root).unwrap();
        let boot = tempfile::tempdir().unwrap();
        let elsewhere = || same_file::Handle::from_path(boot.path()).unwrap();
        assert_ne!(root_handle(), drifted());

        // root_unchanged
        assert!(root_unchanged(root, &root_handle()).unwrap());
        assert!(root_unchanged(root, &drifted()).unwrap());
        assert!(!root_unchanged(root, &elsewhere()).unwrap());
        assert!(root_unchanged(&folder, &drifted()).unwrap());
        assert!(!root_unchanged(&folder, &root_handle()).unwrap());

        // VolumeIdentity::check
        let identity = VolumeIdentity::from_handle(drifted());
        identity.check(root).unwrap();
        assert!(VolumeIdentity::from_handle(root_handle()).check(&folder).is_err());
        assert!(VolumeIdentity::from_handle(elsewhere()).check(root).is_err());
        assert!(VolumeIdentity::from_handle(elsewhere()).check(&folder).is_err());

        // Publication::check_root
        let mut publication = Publication::new(root, ".journal").unwrap();
        publication.check_root().unwrap();
        publication.root_handle = drifted();
        publication.check_root().unwrap();
        publication.root_handle = elsewhere();
        assert!(publication.check_root().is_err());
        drop(publication);
        let mut inside = Publication::new(&folder, ".journal").unwrap();
        inside.root_handle = root_handle();
        assert!(inside.check_root().is_err());
    }
}
