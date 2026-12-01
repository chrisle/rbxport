//! Classify the live mount's physical block device through Linux sysfs.

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};

const BLOCK_DEVICES: &str = "/sys/dev/block";
const DEVICES: &str = "/sys/devices";

pub(super) fn persistent_volume_id(mount_point: &Path) -> Option<String> {
    let mount_point = mount_point.canonicalize().ok()?;
    let mountinfo = fs::read("/proc/self/mountinfo").ok()?;
    let dev = fs::metadata(&mount_point).ok()?.dev();
    let mounted = mount_device(&mountinfo, mount_point.as_os_str().as_bytes(), dev, block_source)?;
    let links = fs::read_dir("/dev/disk/by-uuid").ok()?;
    let targets = links.filter_map(|entry| {
        let entry = entry.ok()?;
        if !entry.file_type().ok()?.is_symlink() {
            return None;
        }
        let device = block_source(entry.path().as_os_str().as_bytes())?;
        Some((entry.file_name(), device))
    });
    filesystem_uuid(targets, mounted)
}

fn filesystem_uuid(
    targets: impl Iterator<Item = (std::ffi::OsString, (u32, u32))>,
    mounted: (u32, u32),
) -> Option<String> {
    let mut matches = targets.filter(|(_, device)| *device == mounted);
    let uuid = matches.next()?.0.into_string().ok()?;
    (!uuid.is_empty() && matches.next().is_none()).then(|| format!("linux:fs-uuid:{uuid}"))
}

pub(super) fn is_external(mount_point: &Path) -> bool {
    let Ok(mount_point) = mount_point.canonicalize() else {
        return false;
    };
    let Ok(mountinfo) = fs::read("/proc/self/mountinfo") else {
        return false;
    };
    let Some(disk) = mounted_disk(&mountinfo, &mount_point) else {
        return false;
    };
    // The boot disk remains a system disk when the host boots from USB or SD.
    if mounted_disk(&mountinfo, Path::new("/")).as_ref() == Some(&disk) {
        return false;
    }
    external_topology(&disk, sysfs_value)
}

fn mounted_disk(mountinfo: &[u8], mount_point: &Path) -> Option<PathBuf> {
    let dev = fs::metadata(mount_point).ok()?.dev();
    let (major, minor) = mount_device(
        mountinfo,
        mount_point.as_os_str().as_bytes(),
        dev,
        block_source,
    )?;
    let block = Path::new(BLOCK_DEVICES)
        .join(format!("{major}:{minor}"))
        .canonicalize()
        .ok()?;
    if sysfs_value(&block, "subsystem").as_deref() != Some("block") {
        return None;
    }
    let whole_disk = if block.join("partition").is_file() {
        block.parent()?
    } else {
        &block
    };
    (sysfs_value(whole_disk, "subsystem").as_deref() == Some("block"))
        .then(|| whole_disk.to_owned())
}

// See proc_pid_mountinfo(5). Match the active device from stat as well as the
// path so a mount hidden beneath another at the same path cannot qualify it.
fn mount_device(
    mountinfo: &[u8],
    mount_point: &[u8],
    dev: u64,
    block_source: impl Fn(&[u8]) -> Option<(u32, u32)>,
) -> Option<(u32, u32)> {
    mountinfo.split(|&byte| byte == b'\n').find_map(|line| {
        let mut fields = line.split(|&byte| byte == b' ');
        let numbers = std::str::from_utf8(fields.nth(2)?).ok()?;
        let (major, minor) = numbers.split_once(':')?;
        let (major, minor) = (major.parse::<u32>().ok()?, minor.parse::<u32>().ok()?);
        if dev_number(major, minor) != dev {
            return None;
        }
        let root = fields.next()?;
        let path = fields.next()?;
        if root != b"/" || decode_mount_path(path)?.as_slice() != mount_point {
            return None;
        }
        let filesystem = fields
            .find(|field| *field == b"-")
            .and_then(|_| fields.next())?;
        // Block-backed FUSE mounts, such as ntfs-3g, can have a synthetic
        // superblock number. Resolve their verified block source instead.
        if filesystem == b"fuseblk" || filesystem.starts_with(b"fuseblk.") {
            return block_source(&decode_mount_path(fields.next()?)?)
                .filter(|&(major, _)| major != 0);
        }
        if major == 0
            || matches!(filesystem, b"fuse" | b"cifs" | b"smb3" | b"smbfs")
            || filesystem.starts_with(b"fuse.")
        {
            return None;
        }
        Some((major, minor))
    })
}

// Linux userspace encodes device numbers in stat.st_dev with the glibc
// makedev layout, including expanded major and minor fields.
fn dev_number(major: u32, minor: u32) -> u64 {
    let (major, minor) = (u64::from(major), u64::from(minor));
    ((major & 0xfff) << 8) | ((major & !0xfff) << 32) | (minor & 0xff) | ((minor & !0xff) << 12)
}

fn block_source(source: &[u8]) -> Option<(u32, u32)> {
    let path = Path::new(OsStr::from_bytes(source));
    if !path.is_absolute() {
        return None;
    }
    let metadata = fs::metadata(path).ok()?;
    if !metadata.file_type().is_block_device() {
        return None;
    }
    let dev = metadata.rdev();
    let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & 0xffff_f000);
    let minor = (dev & 0xff) | ((dev >> 12) & 0xffff_ff00);
    Some((u32::try_from(major).ok()?, u32::try_from(minor).ok()?))
}

fn decode_mount_path(mut field: &[u8]) -> Option<Vec<u8>> {
    let mut decoded = Vec::with_capacity(field.len());
    while let Some((&byte, tail)) = field.split_first() {
        field = tail;
        if byte != b'\\' {
            decoded.push(byte);
            continue;
        }
        let byte = match tail.get(..3)? {
            b"040" => b' ',
            b"011" => b'\t',
            b"012" => b'\n',
            b"134" => b'\\',
            _ => return None,
        };
        decoded.push(byte);
        field = &tail[3..];
    }
    Some(decoded)
}

fn sysfs_value(node: &Path, attribute: &str) -> Option<String> {
    let path = node.join(attribute);
    if matches!(attribute, "subsystem" | "driver") {
        let target = fs::read_link(path).ok()?;
        return Some(target.file_name()?.to_str()?.to_owned());
    }
    fs::read_to_string(path).ok()
}

fn external_topology(disk: &Path, value: impl Fn(&Path, &str) -> Option<String>) -> bool {
    if !disk.starts_with(DEVICES) || disk.starts_with("/sys/devices/virtual") {
        return false;
    }
    let attribute_is =
        |node, key, expected| value(node, key).is_some_and(|raw| raw.trim() == expected);
    let mut external = attribute_is(disk, "removable", "1");
    let mut usb_device_seen = false;
    for node in disk
        .ancestors()
        .take_while(|node| node.starts_with(DEVICES))
    {
        match value(node, "subsystem").as_deref() {
            Some("virtio" | "vmbus" | "xen" | "iscsi_session" | "iscsi_host") => return false,
            Some("platform")
                if matches!(
                    value(node, "driver").as_deref(),
                    Some("vhci_hcd" | "dummy_hcd")
                ) =>
            {
                return false
            }
            // Only the nearest USB device supplies the port's fixed flag.
            // A hub, including a USB root hub, is not a storage device.
            Some("usb")
                if !usb_device_seen
                    && value(node, "uevent").is_some_and(|raw| {
                        raw.lines().any(|line| line == "DEVTYPE=usb_device")
                    }) =>
            {
                usb_device_seen = true;
                external |= value(node, "bDeviceClass").is_some_and(|raw| raw.trim() != "09")
                    && !attribute_is(node, "removable", "fixed");
            }
            Some("mmc")
                if !attribute_is(node, "removable", "fixed")
                    && value(node, "type")
                        .is_some_and(|raw| matches!(raw.trim(), "SD" | "SDcombo")) =>
            {
                external = true;
            }
            // The PCI core exposes "removable" for devices below external-
            // facing ports, including Thunderbolt when firmware identifies it.
            Some("pci") if attribute_is(node, "removable", "removable") => external = true,
            _ => {}
        }
    }
    external
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filesystem_uuid_requires_one_link_to_the_mounted_partition() {
        let other = (OsStr::new("other").to_owned(), (8, 16));
        let current = (OsStr::new("A1B2-C3D4").to_owned(), (8, 17));
        let second = (OsStr::new("second").to_owned(), (8, 17));
        assert_eq!(
            filesystem_uuid([other.clone(), current.clone()].into_iter(), (8, 17)),
            Some("linux:fs-uuid:A1B2-C3D4".into()),
        );
        assert_eq!(filesystem_uuid([other].into_iter(), (8, 17)), None);
        assert_eq!(filesystem_uuid([current, second].into_iter(), (8, 17)), None);
    }

    #[test]
    fn mountinfo_decodes_paths_and_matches_only_the_live_block_device() {
        let mounts = b"12 7 8:1 / /mnt/Mix\\040Set\\134Tracks rw - ext4 /dev/sda1 rw\n\
                       13 7 8:17 / /mnt/Mix\\040Set\\134Tracks rw shared:5 - exfat /dev/sdb1 rw\n\
                       14 7 259:1025 / /mnt/\\011\\012\xff rw - ext4 /dev/nvme1n1p1 rw\n";
        let path = b"/mnt/Mix Set\\Tracks";
        assert_eq!(
            mount_device(mounts, path, dev_number(8, 17), |_| None),
            Some((8, 17))
        );
        assert_eq!(
            mount_device(mounts, path, dev_number(8, 33), |_| None),
            None
        );
        assert_eq!(
            mount_device(mounts, b"/mnt/Mix Set", dev_number(8, 17), |_| None),
            None
        );
        assert_eq!(
            mount_device(mounts, b"/mnt/\t\n\xff", dev_number(259, 1025), |_| None),
            Some((259, 1025))
        );
        assert_eq!(dev_number(259, 1025), 0x0041_0301);
        assert_eq!(decode_mount_path(b"/mnt/bad\\q"), None);
    }

    #[test]
    fn mountinfo_rejects_pseudo_volumes_and_bind_mounted_subdirectories() {
        let mounts = b"12 7 0:45 / /mnt/tmp rw - tmpfs tmpfs rw\n\
                       13 7 8:17 /subdir /mnt/bind rw - ext4 /dev/sdb1 rw\n\
                       14 7 8:17 / /mnt/fuse rw - fuseblk /dev/sdb1 rw\n\
                       15 7 8:17 / /mnt/smb rw - cifs //server/media rw\n";
        for (path, dev) in [
            (b"/mnt/tmp".as_slice(), dev_number(0, 45)),
            (b"/mnt/bind", dev_number(8, 17)),
            (b"/mnt/fuse", dev_number(8, 17)),
            (b"/mnt/smb", dev_number(8, 17)),
        ] {
            assert_eq!(mount_device(mounts, path, dev, |_| None), None);
        }
    }

    #[test]
    fn block_backed_fuse_uses_only_the_verified_source_of_the_live_mount() {
        let mounts = b"12 7 0:44 / /mnt/cloud rw - fuse.sshfs /dev/sdb1 rw\n\
                       13 7 0:45 / /mnt/ntfs rw - fuseblk /dev/disk/physical\\040USB rw\n\
                       14 7 0:46 / /mnt/char rw - fuseblk /dev/char-source rw\n\
                       15 7 0:47 / /mnt/btrfs rw - btrfs /dev/disk/physical\\040USB rw\n";
        let physical = |source: &[u8]| (source == b"/dev/disk/physical USB").then_some((8, 17));
        assert_eq!(
            mount_device(mounts, b"/mnt/ntfs", dev_number(0, 45), physical),
            Some((8, 17))
        );
        assert_eq!(
            mount_device(mounts, b"/mnt/ntfs", dev_number(0, 45), |_| None),
            None
        );
        assert_eq!(
            mount_device(mounts, b"/mnt/ntfs", dev_number(0, 46), physical),
            None
        );
        assert_eq!(
            mount_device(mounts, b"/mnt/char", dev_number(0, 46), physical),
            None
        );
        assert_eq!(
            mount_device(mounts, b"/mnt/cloud", dev_number(0, 44), |_| Some((8, 17))),
            None
        );
        assert_eq!(
            mount_device(mounts, b"/mnt/btrfs", dev_number(0, 47), physical),
            None
        );
    }

    fn topology(disk: &str, attributes: &[(&str, &str, &str)]) -> bool {
        external_topology(Path::new(disk), |node, attribute| {
            attributes
                .iter()
                .find(|(path, key, _)| {
                    node.file_name().is_some_and(|name| name == *path) && *key == attribute
                })
                .map(|(_, _, value)| (*value).to_owned())
        })
    }

    #[test]
    fn physical_usb_storage_is_external_even_when_its_medium_is_fixed() {
        let disk = "/sys/devices/pci0000:00/usb1/1-2/1-2:1.0/host4/block/sdb";
        let attributes = [
            ("1-2", "subsystem", "usb"),
            ("1-2", "uevent", "PRODUCT=123\nDEVTYPE=usb_device\n"),
            ("1-2", "removable", "unknown\n"),
            ("sdb", "removable", "0\n"),
            ("1-2", "bDeviceClass", "00\n"),
        ];
        assert!(topology(disk, &attributes));
        let mut attributes = attributes;
        attributes[2].2 = "fixed\n";
        assert!(!topology(disk, &attributes));
        attributes[3].2 = "1\n";
        assert!(topology(disk, &attributes));
    }

    #[test]
    fn virtual_usb_and_virtual_block_ancestors_override_removable_signals() {
        let disk = "/sys/devices/platform/controller/usb1/1-2/1-2:1.0/host4/block/sdb";
        for driver in ["vhci_hcd", "dummy_hcd"] {
            assert!(!topology(
                disk,
                &[
                    ("1-2", "subsystem", "usb"),
                    ("1-2", "uevent", "DEVTYPE=usb_device\n"),
                    ("1-2", "bDeviceClass", "00\n"),
                    ("sdb", "removable", "1\n"),
                    ("controller", "subsystem", "platform"),
                    ("controller", "driver", driver),
                ]
            ));
        }
        assert!(!topology(
            disk,
            &[
                ("usb1", "subsystem", "usb"),
                ("usb1", "uevent", "DEVTYPE=usb_device\n"),
                ("usb1", "bDeviceClass", "09\n")
            ]
        ));
        assert!(!topology(
            "/sys/devices/pci0000:00/virtio4/block/vdb",
            &[
                ("virtio4", "subsystem", "virtio"),
                ("vdb", "removable", "1\n"),
            ]
        ));
    }

    #[test]
    fn removable_sd_and_external_facing_pci_are_distinct_from_internal_storage() {
        let sd = "/sys/devices/platform/controller/mmc0/mmc0:0001/block/mmcblk0";
        let nvme = "/sys/devices/pci0000:00/0000:00:01.0/0000:01:00.0/nvme/nvme0/nvme0n1";
        assert!(topology(
            sd,
            &[
                ("mmc0:0001", "subsystem", "mmc"),
                ("mmc0:0001", "type", "SD\n")
            ]
        ));
        assert!(!topology(
            sd,
            &[
                ("mmc0:0001", "subsystem", "mmc"),
                ("mmc0:0001", "type", "MMC\n")
            ]
        ));
        assert!(topology(
            nvme,
            &[
                ("0000:01:00.0", "subsystem", "pci"),
                ("0000:01:00.0", "removable", "removable\n")
            ]
        ));
        assert!(!topology(
            nvme,
            &[
                ("0000:01:00.0", "subsystem", "pci"),
                ("0000:01:00.0", "removable", "unknown\n")
            ]
        ));
        assert!(!topology(
            "/sys/devices/virtual/block/loop0",
            &[("loop0", "removable", "1\n")]
        ));
        assert!(!topology("/sys/devices/virtual/block/dm-0", &[]));
        assert!(!topology(
            "/sys/devices/pci0000:00/ata1/host0/block/sda",
            &[]
        ));
    }
}
