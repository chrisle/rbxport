//! Windows volume classification for Sync Manager.
#![allow(
    unsafe_code,
    reason = "read-only Win32 volume and storage queries with owned handles"
)]

use std::{
    mem::offset_of,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Component, Path, Prefix},
};

use windows_sys::Win32::{
    Devices::{
        DeviceAndDriverInstallation::{CM_Get_DevNode_PropertyW, CR_SUCCESS},
        Properties::{
            DEVPKEY_Device_InLocalMachineContainer, DEVPROP_FALSE, DEVPROP_TRUE,
            DEVPROP_TYPE_BOOLEAN,
        },
    },
    Foundation::{GetLastError, ERROR_MORE_DATA, INVALID_HANDLE_VALUE},
    Storage::FileSystem::{
        BusTypeMmc as BUS_MMC, BusTypeSd as BUS_SD, BusTypeUsb as BUS_USB, CreateFileW,
        GetDriveTypeW, GetVolumeNameForVolumeMountPointW, GetVolumePathNamesForVolumeNameW,
        FILE_DEVICE_DISK, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, OPEN_EXISTING, STORAGE_BUS_TYPE,
    },
    System::{
        Ioctl::{
            PropertyStandardQuery, StorageDeviceProperty, DISK_EXTENT,
            IOCTL_STORAGE_GET_DEVICE_NUMBER, IOCTL_STORAGE_GET_HOTPLUG_INFO,
            IOCTL_STORAGE_QUERY_PROPERTY, STORAGE_DESCRIPTOR_HEADER, STORAGE_DEVICE_DESCRIPTOR,
            STORAGE_DEVICE_NUMBER, STORAGE_HOTPLUG_INFO, STORAGE_PROPERTY_QUERY,
            VOLUME_DISK_EXTENTS,
        },
        SystemInformation::GetSystemWindowsDirectoryW,
        WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOVABLE},
        IO::DeviceIoControl,
    },
};

pub(super) fn is_external(mount_point: &Path) -> bool {
    probe(mount_point).unwrap_or(false)
}

pub(super) fn persistent_volume_id(mount_point: &Path) -> Option<String> {
    let mount = mount_path(mount_point)?;
    let name = volume_name(&mount)?;
    if !is_registered_mount(&name, &mount) {
        return None;
    }
    let end = name.iter().position(|unit| *unit == 0)?;
    let name = String::from_utf16(&name[..end]).ok()?.to_ascii_lowercase();
    let guid = name.strip_prefix(r"\\?\volume{")?.strip_suffix("}\\")?;
    (guid.len() == 36 && guid != "00000000-0000-0000-0000-000000000000")
        .then(|| format!("windows:volume-guid:{guid}"))
}

fn probe(mount_point: &Path) -> Option<bool> {
    let mount = mount_path(mount_point)?;
    let name = volume_name(&mount)?;
    if !is_registered_mount(&name, &mount) {
        return Some(false);
    }
    // SAFETY: name is the NUL-terminated volume GUID with its trailing slash.
    let drive_type = unsafe { GetDriveTypeW(name.as_ptr()) };
    if !matches!(drive_type, DRIVE_FIXED | DRIVE_REMOVABLE) {
        return Some(false);
    }
    let volume = open_volume(name)?;
    let disk = disk_number(&volume)?;
    let fixed_extent = drive_type != DRIVE_FIXED || single_extent_on_disk(&volume, disk);
    if !fixed_extent {
        return Some(false);
    }
    let (bus, removable_media) = device_properties(&volume)?;
    let removable_media = removable_media
        || matches!(bus, BUS_SD | BUS_MMC) && hotplug_reports_removable_media(&volume);
    let external_usb = bus == BUS_USB && usb_outside_machine(disk);
    if !is_external_bus(drive_type, bus, removable_media, external_usb) {
        return Some(false);
    }
    Some(disk != system_disk_number()?)
}

fn is_external_bus(
    drive_type: u32,
    bus: STORAGE_BUS_TYPE,
    removable_media: bool,
    external_usb: bool,
) -> bool {
    match bus {
        // A USB SSD can be reported as fixed, or use the orderly-removal policy.
        BUS_USB => external_usb && matches!(drive_type, DRIVE_FIXED | DRIVE_REMOVABLE),
        // MMC also covers internally attached eMMC. Require removable media.
        BUS_SD | BUS_MMC => drive_type == DRIVE_REMOVABLE && removable_media,
        // For PCIe, SATA and 1394, a separate PnP container can also
        // describe hardware that is physically inside the computer.
        _ => false,
    }
}

fn usb_outside_machine(disk: u32) -> bool {
    let Ok(node) = crate::eject::storage_disk_node(disk) else {
        return false;
    };
    let mut value = DEVPROP_TRUE;
    let mut kind = 0;
    let mut size = 1;
    // SAFETY: the key is static, and the writable payload is one DEVPROP_BOOLEAN.
    let status = unsafe {
        CM_Get_DevNode_PropertyW(
            node,
            &DEVPKEY_Device_InLocalMachineContainer,
            &raw mut kind,
            &raw mut value,
            &raw mut size,
            0,
        )
    };
    status == CR_SUCCESS && kind == DEVPROP_TYPE_BOOLEAN && size == 1 && value == DEVPROP_FALSE
}

fn drive_root(letter: u16) -> [u16; 4] {
    [letter, u16::from(b':'), u16::from(b'\\'), 0]
}

fn mount_path(path: &Path) -> Option<Vec<u16>> {
    let mut components = path.components();
    let Component::Prefix(prefix) = components.next()? else {
        return None;
    };
    let Prefix::Disk(letter) = prefix.kind() else {
        return None;
    };
    if components.next() != Some(Component::RootDir) {
        return None;
    }
    let mut path = drive_root(u16::from(letter.to_ascii_uppercase()))[..3].to_vec();
    for component in components {
        let Component::Normal(name) = component else {
            return None;
        };
        for unit in name.encode_wide() {
            if unit == 0 || unit == u16::from(b':') {
                return None;
            }
            path.push(unit);
        }
        path.push(u16::from(b'\\'));
    }
    path.push(0);
    Some(path)
}

fn volume_name(mount: &[u16]) -> Option<[u16; 64]> {
    // A volume GUID comes from Mount Manager. A directory alias or file
    // provider that merely presents a drive letter is insufficient.
    let mut name = [0_u16; 64];
    // SAFETY: mount ends in a backslash and NUL; name holds the given capacity.
    let ok = unsafe {
        GetVolumeNameForVolumeMountPointW(
            mount.as_ptr(),
            name.as_mut_ptr(),
            u32::try_from(name.len()).ok()?,
        )
    };
    if ok == 0 {
        return None;
    }
    Some(name)
}

fn is_registered_mount(name: &[u16; 64], mount: &[u16]) -> bool {
    const MAX_MOUNT_LIST: usize = 65_536;
    let mut paths = vec![0_u16; 260];
    for _ in 0..2 {
        let mut count = 0;
        let Ok(capacity) = u32::try_from(paths.len()) else {
            return false;
        };
        // SAFETY: name is the NUL-terminated volume GUID and paths holds capacity entries.
        let ok = unsafe {
            GetVolumePathNamesForVolumeNameW(
                name.as_ptr(),
                paths.as_mut_ptr(),
                capacity,
                &raw mut count,
            )
        };
        if ok != 0 {
            let Some(paths) = usize::try_from(count).ok().and_then(|n| paths.get(..n)) else {
                return false;
            };
            return mount_list_contains(paths, mount);
        }
        // SAFETY: GetLastError refers to this thread's immediately preceding failed API call.
        if unsafe { GetLastError() } != ERROR_MORE_DATA {
            return false;
        }
        let Ok(required) = usize::try_from(count) else {
            return false;
        };
        if required <= paths.len() || required > MAX_MOUNT_LIST {
            return false;
        }
        paths.resize(required, 0);
    }
    false
}

fn mount_list_contains(paths: &[u16], mount: &[u16]) -> bool {
    let Some((letter, tail)) = mount.strip_suffix(&[0]).and_then(<[u16]>::split_first) else {
        return false;
    };
    paths.ends_with(&[0, 0])
        && paths
            .split(|&unit| unit == 0)
            .take_while(|path| !path.is_empty())
            .any(|path| {
                let Some((actual_letter, actual_tail)) = path.split_first() else {
                    return false;
                };
                let same_drive = u8::try_from(*actual_letter)
                    .ok()
                    .is_some_and(|actual| u16::from(actual.to_ascii_uppercase()) == *letter);
                same_drive && actual_tail == tail
            })
}

fn open_volume(mut name: [u16; 64]) -> Option<OwnedHandle> {
    let end = name.iter().position(|&unit| unit == 0)?.checked_sub(1)?;
    if name[end] != u16::from(b'\\') {
        return None;
    }
    // The trailing separator opens a directory rather than the volume device.
    name[end] = 0;
    // SAFETY: Mount Manager's NUL-terminated volume name and null optional
    // pointers. This synchronous handle requests no read or write access.
    let raw = unsafe {
        CreateFileW(
            name.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        return None;
    }
    // SAFETY: CreateFileW returned a valid new handle owned by this function.
    Some(unsafe { OwnedHandle::from_raw_handle(raw) })
}

fn system_disk_number() -> Option<u32> {
    let mut directory = [0_u16; 260];
    // SAFETY: directory holds the advertised output capacity.
    let written = usize::try_from(unsafe {
        GetSystemWindowsDirectoryW(directory.as_mut_ptr(), u32::try_from(directory.len()).ok()?)
    })
    .ok()?;
    if written < 3
        || written >= directory.len()
        || directory[1] != u16::from(b':')
        || directory[2] != u16::from(b'\\')
    {
        return None;
    }
    let name = volume_name(&drive_root(directory[0]))?;
    disk_number(&open_volume(name)?)
}

fn control<'a>(
    handle: &OwnedHandle,
    code: u32,
    query: Option<&STORAGE_PROPERTY_QUERY>,
    output: &'a mut [u8],
) -> Option<&'a [u8]> {
    let (input, input_len) = query.map_or((std::ptr::null(), 0), |query| {
        (
            std::ptr::from_ref(query).cast(),
            u32::try_from(size_of::<STORAGE_PROPERTY_QUERY>()).unwrap_or(0),
        )
    });
    let mut returned = 0;
    // SAFETY: the handle is live and synchronous. Both buffers are valid
    // through this call and match the specified byte counts.
    let ok = unsafe {
        DeviceIoControl(
            handle.as_raw_handle(),
            code,
            input,
            input_len,
            output.as_mut_ptr().cast(),
            u32::try_from(output.len()).ok()?,
            &raw mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return None;
    }
    output.get(..usize::try_from(returned).ok()?)
}

fn read_word(buffer: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(buffer.get(at..at + 4)?.try_into().ok()?))
}

fn disk_number(handle: &OwnedHandle) -> Option<u32> {
    let mut buffer = [0; size_of::<STORAGE_DEVICE_NUMBER>()];
    let result = control(handle, IOCTL_STORAGE_GET_DEVICE_NUMBER, None, &mut buffer)?;
    if read_word(result, offset_of!(STORAGE_DEVICE_NUMBER, DeviceType))? != FILE_DEVICE_DISK {
        return None;
    }
    read_word(result, offset_of!(STORAGE_DEVICE_NUMBER, DeviceNumber))
        .filter(|number| *number != u32::MAX)
}

fn single_extent_on_disk(handle: &OwnedHandle, disk: u32) -> bool {
    let mut buffer = [0; size_of::<VOLUME_DISK_EXTENTS>()];
    let Some(result) = control(
        handle,
        IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
        None,
        &mut buffer,
    ) else {
        return false;
    };
    result.len() == size_of::<VOLUME_DISK_EXTENTS>()
        && read_word(result, offset_of!(VOLUME_DISK_EXTENTS, NumberOfDiskExtents)) == Some(1)
        && read_word(
            result,
            offset_of!(VOLUME_DISK_EXTENTS, Extents) + offset_of!(DISK_EXTENT, DiskNumber),
        ) == Some(disk)
}

fn device_properties(handle: &OwnedHandle) -> Option<(STORAGE_BUS_TYPE, bool)> {
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut header = [0; size_of::<STORAGE_DESCRIPTOR_HEADER>()];
    let header = control(
        handle,
        IOCTL_STORAGE_QUERY_PROPERTY,
        Some(&query),
        &mut header,
    )?;
    let size = usize::try_from(read_word(
        header,
        offset_of!(STORAGE_DESCRIPTOR_HEADER, Size),
    )?)
    .ok()?;
    let minimum = offset_of!(STORAGE_DEVICE_DESCRIPTOR, RawDeviceProperties);
    if !(minimum..=65_536).contains(&size) {
        return None;
    }
    let mut buffer = vec![0; size];
    let descriptor = control(
        handle,
        IOCTL_STORAGE_QUERY_PROPERTY,
        Some(&query),
        &mut buffer,
    )?;
    let version = usize::try_from(read_word(
        descriptor,
        offset_of!(STORAGE_DEVICE_DESCRIPTOR, Version),
    )?)
    .ok()?;
    let length = usize::try_from(read_word(
        descriptor,
        offset_of!(STORAGE_DEVICE_DESCRIPTOR, Size),
    )?)
    .ok()?;
    if version < minimum || length < version || length > descriptor.len() {
        return None;
    }
    let bus = read_word(descriptor, offset_of!(STORAGE_DEVICE_DESCRIPTOR, BusType))?;
    let removable = *descriptor.get(offset_of!(STORAGE_DEVICE_DESCRIPTOR, RemovableMedia))?;
    Some((STORAGE_BUS_TYPE::try_from(bus).ok()?, removable != 0))
}

fn hotplug_reports_removable_media(handle: &OwnedHandle) -> bool {
    let mut buffer = [0; size_of::<STORAGE_HOTPLUG_INFO>()];
    control(handle, IOCTL_STORAGE_GET_HOTPLUG_INFO, None, &mut buffer)
        .and_then(|result| result.get(offset_of!(STORAGE_HOTPLUG_INFO, MediaRemovable)))
        .is_some_and(|&removable| removable != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::{
        Storage::FileSystem::{
            BusType1394, BusTypeFileBackedVirtual, BusTypeNvme, BusTypeSata, BusTypeUnknown,
            BusTypeVirtual, BusTypeiScsi,
        },
        System::WindowsProgramming::DRIVE_REMOTE,
    };

    #[test]
    fn windows_mount_probe_accepts_drive_roots_and_folder_mount_syntax() {
        let wide = |value: &str| value.encode_utf16().collect::<Vec<_>>();
        assert_eq!(mount_path(Path::new(r"e:\")), Some(wide("E:\\\0")));
        assert_eq!(
            mount_path(Path::new(r"c:/DJ mounts/Média")),
            Some(wide("C:\\DJ mounts\\Média\\\0"))
        );
        for path in [
            r"c:DJ mounts",
            r"\DJ mounts",
            r"\\server\share\",
            r"\\.\E:\",
            r"C:\DJ mounts\..\Elsewhere",
            r"C:\dir:stream",
        ] {
            assert_eq!(mount_path(Path::new(path)), None, "{path}");
        }
    }

    #[test]
    fn windows_mount_probe_requires_an_exact_registered_mount() {
        let wide = |value: &str| value.encode_utf16().collect::<Vec<_>>();
        let paths = wide("E:\\\0c:\\DJ mounts\\Média\\\0\0");
        assert!(mount_list_contains(&paths, &wide("E:\\\0")));
        assert!(mount_list_contains(
            &paths,
            &wide("C:\\DJ mounts\\Média\\\0")
        ));
        assert!(!mount_list_contains(&paths, &wide("C:\\DJ mounts\\\0")));
        assert!(!mount_list_contains(
            &paths,
            &wide("C:\\DJ mounts\\Média\\Contents\\\0")
        ));
        assert!(!mount_list_contains(&paths, &wide("C:\\Other alias\\\0")));
        assert!(!mount_list_contains(
            &paths[..paths.len() - 1],
            &wide("E:\\\0")
        ));
    }

    #[test]
    fn windows_sync_requires_an_external_physical_bus() {
        assert!(is_external_bus(DRIVE_FIXED, BUS_USB, false, true));
        assert!(is_external_bus(DRIVE_REMOVABLE, BUS_USB, false, true));
        assert!(!is_external_bus(DRIVE_FIXED, BUS_USB, true, false));
        assert!(!is_external_bus(DRIVE_REMOVABLE, BUS_USB, true, false));
        assert!(!is_external_bus(DRIVE_REMOTE, BUS_USB, true, true));
        for bus in [BUS_SD, BUS_MMC] {
            assert!(is_external_bus(DRIVE_REMOVABLE, bus, true, false));
            assert!(!is_external_bus(DRIVE_FIXED, bus, true, false));
            assert!(!is_external_bus(DRIVE_REMOVABLE, bus, false, true));
        }
        for bus in [
            BusTypeSata,
            BusTypeNvme,
            BusType1394,
            BusTypeiScsi,
            BusTypeVirtual,
            BusTypeFileBackedVirtual,
            BusTypeUnknown,
        ] {
            assert!(!is_external_bus(DRIVE_FIXED, bus, true, true));
            assert!(!is_external_bus(DRIVE_REMOVABLE, bus, true, true));
        }
    }
}
