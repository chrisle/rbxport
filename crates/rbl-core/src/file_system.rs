//! The file system a path is on, asked of the operating system.
//!
//! A FAT volume (FAT12, FAT16 or FAT32: a DJ stick is mostly FAT32) cannot
//! hold a file of 4 GiB or more, and a copy that reaches the limit fails only
//! then, after the work before it. Which file system a destination is on is a
//! fact about the volume holding the path, so it is read from that volume
//! (`statfs` on macOS and Linux, the volume's own name on Windows) and never
//! guessed from where the path is mounted: a cloud folder or an internal
//! drive that reports another file system is not limited, and one that
//! reports FAT is.

use std::path::Path;

/// The names a FAT volume goes by, as the operating systems give them.
const FAT_NAMES: [&str; 6] = ["msdos", "vfat", "fat", "fat12", "fat16", "fat32"];

/// The largest file FAT can hold: 4 GiB less one byte.
pub const FAT_MAX_FILE_BYTES: u64 = 0xFFFF_FFFF;

/// What a volume's file system is, as far as file size is concerned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileSystem {
    /// FAT12, FAT16 or FAT32.
    Fat,
    /// Any other file system, such as exFAT, NTFS, APFS or ext4, by the name
    /// the operating system gives it.
    Other(String),
    /// The operating system did not say.
    Unknown,
}

impl FileSystem {
    /// The largest file this file system holds, when that is a limit worth
    /// checking before a copy.
    #[must_use]
    pub const fn max_file_bytes(&self) -> Option<u64> {
        match self {
            Self::Fat => Some(FAT_MAX_FILE_BYTES),
            Self::Other(_) | Self::Unknown => None,
        }
    }

    /// From the name macOS (`f_fstypename`, `msdos` for every FAT) or
    /// Windows (`FAT`, `FAT32`; exFAT is `exFAT`) gives a volume.
    #[must_use]
    pub fn from_name(name: &str) -> Self {
        let name = name.trim();
        if name.is_empty() {
            return Self::Unknown;
        }
        if FAT_NAMES.iter().any(|fat| name.eq_ignore_ascii_case(fat)) {
            Self::Fat
        } else {
            Self::Other(name.to_owned())
        }
    }

    /// From Linux's `statfs` `f_type`: `MSDOS_SUPER_MAGIC` is the one magic
    /// the `msdos`, `vfat` and `fat` drivers all report. A FUSE exFAT mount
    /// reports FUSE and is not FAT.
    #[must_use]
    pub fn from_linux_magic(magic: u64) -> Self {
        const MSDOS_SUPER_MAGIC: u64 = 0x4d44;
        if magic == MSDOS_SUPER_MAGIC {
            Self::Fat
        } else {
            Self::Other(format!("{magic:#x}"))
        }
    }
}

/// The file system holding `path`, or of the nearest folder above it that
/// exists when `path` is yet to be made.
#[must_use]
pub fn of(path: &Path) -> FileSystem {
    let Some(existing) = path
        .ancestors()
        .find(|ancestor| !ancestor.as_os_str().is_empty() && ancestor.exists())
    else {
        return FileSystem::Unknown;
    };
    platform(existing)
}

/// The largest file the volume holding `path` can hold, `None` when it has
/// no limit that matters or the operating system did not say.
#[must_use]
pub fn max_file_bytes(path: &Path) -> Option<u64> {
    of(path).max_file_bytes()
}

#[cfg(target_vendor = "apple")]
fn platform(path: &Path) -> FileSystem {
    rustix::fs::statfs(path).map_or(FileSystem::Unknown, |stat| {
        let name: Vec<u8> = stat
            .f_fstypename
            .iter()
            .map_while(|c| u8::try_from(*c).ok().filter(|c| *c != 0))
            .collect();
        FileSystem::from_name(&String::from_utf8_lossy(&name))
    })
}

#[cfg(all(unix, not(target_vendor = "apple")))]
fn platform(path: &Path) -> FileSystem {
    rustix::fs::statfs(path).map_or(FileSystem::Unknown, |stat| {
        // Signed on some targets; the magic is the low 32 bits either way.
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::unnecessary_cast,
            reason = "f_type's width and sign differ by target"
        )]
        let magic = u64::from(stat.f_type as u32);
        FileSystem::from_linux_magic(magic)
    })
}

#[cfg(windows)]
#[allow(
    unsafe_code,
    reason = "the volume's file-system name is only reachable through Win32"
)]
fn platform(path: &Path) -> FileSystem {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{GetVolumeInformationW, GetVolumePathNameW};

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut root = [0_u16; 1024];
    // SAFETY: `wide` is NUL-terminated and `root` is writable for its length.
    if unsafe { GetVolumePathNameW(wide.as_ptr(), root.as_mut_ptr(), 1024) } == 0 {
        return FileSystem::Unknown;
    }
    let mut name = [0_u16; 261];
    // SAFETY: `root` was NUL-terminated by the call above, `name` is writable
    // for its reported length and every unused output pointer is null.
    let ok = unsafe {
        GetVolumeInformationW(
            root.as_ptr(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            name.as_mut_ptr(),
            261,
        )
    };
    if ok == 0 {
        return FileSystem::Unknown;
    }
    let end = name
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(name.len());
    FileSystem::from_name(&String::from_utf16_lossy(&name[..end]))
}

#[cfg(not(any(unix, windows)))]
fn platform(_: &Path) -> FileSystem {
    FileSystem::Unknown
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn every_fat_name_the_systems_give_is_fat_and_exfat_is_not() {
        // macOS says `msdos` for FAT12, FAT16 and FAT32; Windows says the
        // variant; Linux's drivers are `vfat` and `msdos`.
        for name in [
            "msdos", "MSDOS", "vfat", "FAT", "FAT32", "fat16", "FAT12", " FAT32 ",
        ] {
            assert_eq!(FileSystem::from_name(name), FileSystem::Fat, "{name}");
        }
        for name in [
            "exfat", "exFAT", "NTFS", "apfs", "hfs", "ext4", "ReFS", "UDF", "cifs", "smbfs",
            "fuseblk", "FAT32X",
        ] {
            assert_eq!(
                FileSystem::from_name(name),
                FileSystem::Other(name.to_owned()),
                "{name}"
            );
        }
        assert_eq!(FileSystem::from_name(""), FileSystem::Unknown);
    }

    #[test]
    fn only_the_msdos_magic_is_fat_on_linux() {
        assert_eq!(FileSystem::from_linux_magic(0x4d44), FileSystem::Fat);
        // EXFAT_SUPER_MAGIC, NTFS, FUSE, ext4, tmpfs.
        for magic in [0x2011_BAB0, 0x5346_544e, 0x6573_5546, 0xEF53, 0x0102_1994] {
            assert!(
                matches!(FileSystem::from_linux_magic(magic), FileSystem::Other(_)),
                "{magic:#x}"
            );
        }
    }

    #[test]
    fn fat_holds_one_byte_less_than_four_gib() {
        assert_eq!(
            FileSystem::Fat.max_file_bytes(),
            Some(4 * 1024 * 1024 * 1024 - 1)
        );
        assert_eq!(FileSystem::Other("exfat".into()).max_file_bytes(), None);
        assert_eq!(FileSystem::Unknown.max_file_bytes(), None);
    }

    #[test]
    fn the_file_system_of_a_folder_yet_to_be_made_is_its_parents() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(of(&dir.path().join("a/b/c")), of(dir.path()));
        assert_ne!(
            of(dir.path()),
            FileSystem::Unknown,
            "the platform call failed on a real folder"
        );
        // The scratch folder of a test run is not a FAT stick.
        assert_eq!(max_file_bytes(dir.path()), None);
    }
}
