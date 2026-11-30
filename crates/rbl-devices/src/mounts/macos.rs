use std::ffi::OsString;
use std::mem::{size_of, MaybeUninit};
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::ptr;

use super::{MountSnapshot, VOLUMES};

// This is a cached kernel query. In particular, watching the mount table
// doesn't stat potentially slow network volumes on every poll.
#[allow(unsafe_code, reason = "Darwin mount enumeration writes statfs records into caller storage")]
pub(super) fn snapshot() -> Option<MountSnapshot> {
    // SAFETY: a null buffer requests the current number of mount records.
    let count = unsafe { libc::getfsstat(ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    let capacity = usize::try_from(count).ok()?.checked_add(1)?;
    let bytes = libc::c_int::try_from(capacity.checked_mul(size_of::<libc::statfs>())?).ok()?;
    let mut entries = vec![MaybeUninit::<libc::statfs>::uninit(); capacity];
    // SAFETY: the aligned allocation holds `bytes` writable bytes.
    let written = unsafe { libc::getfsstat(entries.as_mut_ptr().cast(), bytes, libc::MNT_NOWAIT) };
    let written = usize::try_from(written).ok()?;
    if written >= capacity {
        // The table grew during enumeration. Keep the last complete
        // snapshot and let the next poll try again.
        return None;
    }
    let mounted = entries.get(..written)?.iter().map(|entry| {
        // SAFETY: getfsstat reports only complete records written to the buffer.
        let entry = unsafe { entry.assume_init_ref() };
        (
            PathBuf::from(mount_name(&entry.f_mntonname)),
            mount_name(&entry.f_mntfromname),
        )
    });
    Some(under_volumes(mounted))
}

fn mount_name(field: &[libc::c_char]) -> OsString {
    let bytes = field.iter().copied().take_while(|&byte| byte != 0).flat_map(libc::c_char::to_ne_bytes);
    OsString::from_vec(bytes.collect())
}

fn under_volumes(table: impl Iterator<Item = (PathBuf, OsString)>) -> MountSnapshot {
    let mut volumes: MountSnapshot = table
        .filter(|(path, _)| path.parent() == Some(Path::new(VOLUMES)))
        .collect();
    volumes.sort_unstable();
    volumes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(entries: &[(&str, &str)]) -> MountSnapshot {
        under_volumes(entries.iter().map(|&(path, source)| (path.into(), source.into())))
    }

    #[test]
    fn a_mount_at_an_existing_path_changes_the_snapshot() {
        let path = "/Volumes/DJ SSD";
        let before = table(&[("/", "/dev/disk1")]);
        assert_eq!(before, [] as [(PathBuf, OsString); 0]);
        let mounted = table(&[("/", "/dev/disk1"), (path, "/dev/disk5s1")]);
        assert_eq!(mounted, vec![(path.into(), "/dev/disk5s1".into())]);
        let replaced = table(&[(path, "/dev/disk6s1"), ("/", "/dev/disk1")]);
        assert_ne!(mounted, replaced);
        assert_eq!(mounted, table(&[(path, "/dev/disk5s1"), ("/", "/dev/disk1")]));
    }

    #[test]
    fn reads_mount_names_up_to_the_first_nul() {
        let field = [b'/', b'V', 0xff, 0, b'X'].map(|byte| libc::c_char::from_ne_bytes([byte]));
        assert_eq!(mount_name(&field), OsString::from_vec(vec![b'/', b'V', 0xff]));
    }
}
