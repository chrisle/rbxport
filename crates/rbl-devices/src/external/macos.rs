use std::path::Path;

use objc2_core_foundation::{CFBoolean, CFDictionary, CFRetained, CFString, CFType, CFURL, CFUUID};
use objc2_disk_arbitration::{
    kDADiskDescriptionDeviceInternalKey, kDADiskDescriptionDevicePathKey,
    kDADiskDescriptionDeviceProtocolKey, kDADiskDescriptionMediaRemovableKey,
    kDADiskDescriptionVolumeNetworkKey, kDADiskDescriptionVolumePathKey,
    kDADiskDescriptionVolumeUUIDKey, DADisk, DASession,
};

pub(super) fn is_external(mount_point: &Path) -> bool {
    read_mount(mount_point).unwrap_or(false)
}

#[allow(
    unsafe_code,
    reason = "Disk Arbitration provides a retained session and an immutable volume UUID key"
)]
pub(super) fn persistent_volume_id(mount_point: &Path) -> Option<String> {
    // SAFETY: use the default allocator and retain the session through the lookup.
    let session = unsafe { DASession::new(None) }?;
    let description = mount_description(&session, mount_point)?;
    // SAFETY: this is an immutable CFString constant exported by Disk Arbitration.
    let key = unsafe { kDADiskDescriptionVolumeUUIDKey };
    let uuid = description.get(key)?.downcast::<CFUUID>().ok()?;
    let uuid = CFUUID::new_string(None, Some(&uuid))?.to_string().to_ascii_lowercase();
    (uuid != "00000000-0000-0000-0000-000000000000").then(|| format!("macos:volume-uuid:{uuid}"))
}

#[allow(
    unsafe_code,
    reason = "Disk Arbitration provides retained Core Foundation objects and immutable description keys"
)]
fn read_mount(mount_point: &Path) -> Option<bool> {
    // SAFETY: use the default allocator. The session is retained until the probe ends.
    let session = unsafe { DASession::new(None) }?;
    let description = mount_description(&session, mount_point)?;
    // SAFETY: these are immutable CFString constants exported by Disk Arbitration.
    let (internal, protocol, removable, network, device_path) = unsafe {
        (
            kDADiskDescriptionDeviceInternalKey,
            kDADiskDescriptionDeviceProtocolKey,
            kDADiskDescriptionMediaRemovableKey,
            kDADiskDescriptionVolumeNetworkKey,
            kDADiskDescriptionDevicePathKey,
        )
    };
    let boolean = |key| Some(description.get(key)?.downcast::<CFBoolean>().ok()?.value());
    let protocol = description.get(protocol)?.downcast::<CFString>().ok()?;
    if !is_external_media(
        boolean(network),
        boolean(internal),
        boolean(removable),
        &protocol.to_string(),
    ) {
        return Some(false);
    }

    // DevicePath describes the backing block device. The whole disk of an APFS
    // volume can instead be the synthesized container device.
    let backing_path = |description: &CFDictionary<CFString, CFType>| {
        Some(
            description
                .get(device_path)?
                .downcast::<CFString>()
                .ok()?
                .to_string(),
        )
    };
    let candidate = backing_path(&description);
    let startup_devices = ["/", "/System/Volumes/Data"]
        .into_iter()
        .filter_map(|path| {
            let startup = mount_description(&session, Path::new(path))?;
            backing_path(&startup)
        });
    Some(!shares_startup_device(
        candidate.as_deref(),
        startup_devices,
    ))
}

#[allow(
    unsafe_code,
    reason = "Disk Arbitration provides retained Core Foundation objects and immutable description keys"
)]
fn mount_description(
    session: &DASession,
    mount_point: &Path,
) -> Option<CFRetained<CFDictionary<CFString, CFType>>> {
    let url = CFURL::from_directory_path(mount_point)?;
    // SAFETY: use the default allocator and live session and URL. The retained
    // dictionary uses CFString keys and CF object values.
    let (description, volume_path) = unsafe {
        let disk = DADisk::from_volume_path(None, session, &url)?;
        let description: CFRetained<CFDictionary<CFString, CFType>> =
            CFRetained::cast_unchecked(disk.description()?);
        (description, kDADiskDescriptionVolumePathKey)
    };
    let actual = description
        .get(volume_path)?
        .downcast::<CFURL>()
        .ok()?
        .to_file_path()?;
    (actual == mount_point).then_some(description)
}

fn shares_startup_device(
    candidate: Option<&str>,
    mut startup_devices: impl Iterator<Item = String>,
) -> bool {
    candidate.is_some_and(|path| !path.is_empty() && startup_devices.any(|startup| startup == path))
}

fn is_external_media(
    network: Option<bool>,
    internal: Option<bool>,
    removable: Option<bool>,
    protocol: &str,
) -> bool {
    if network != Some(false) {
        return false;
    }
    match protocol {
        // An SD card can be ejected even when its reader is built into the Mac.
        "Secure Digital" => internal == Some(false) || removable == Some(true),
        // Thunderbolt storage may report the protocol of its tunneled disk.
        // Disk images and RAM disks report "Virtual Interface".
        "USB"
        | "Thunderbolt"
        | "PCI-Express"
        | "PCI"
        | "NVMe"
        | "FireWire"
        | "SATA"
        | "ATA"
        | "ATAPI"
        | "SAS"
        | "SCSI Parallel Interface"
        | "Fibre Channel Interface" => internal == Some(false),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::{is_external_media, shares_startup_device};

    #[test]
    fn skips_only_a_positive_startup_device_match() {
        let external_boot = "IOService:/ExternalBootDevice";
        let other = "IOService:/AnotherDevice";
        assert!(shares_startup_device(
            Some(external_boot),
            [other, external_boot].into_iter().map(str::to_owned),
        ));
        assert!(!shares_startup_device(
            Some(other),
            [external_boot].into_iter().map(str::to_owned),
        ));
        assert!(!shares_startup_device(Some(other), std::iter::empty()));
        assert!(!shares_startup_device(
            None,
            [external_boot].into_iter().map(str::to_owned)
        ));
        assert!(!shares_startup_device(
            Some(""),
            [""].into_iter().map(str::to_owned)
        ));
    }

    #[test]
    fn offers_physical_external_storage_and_removable_sd_media() {
        for protocol in [
            "USB",
            "Thunderbolt",
            "PCI-Express",
            "NVMe",
            "FireWire",
            "SATA",
        ] {
            assert!(is_external_media(
                Some(false),
                Some(false),
                Some(false),
                protocol
            ));
        }
        assert!(is_external_media(
            Some(false),
            Some(false),
            Some(true),
            "USB"
        ));
        assert!(is_external_media(
            Some(false),
            Some(true),
            Some(true),
            "Secure Digital"
        ));
        assert!(is_external_media(
            Some(false),
            Some(false),
            Some(false),
            "Secure Digital"
        ));
    }

    #[test]
    fn hides_internal_network_virtual_and_unclassified_mounts() {
        assert!(!is_external_media(
            Some(false),
            Some(true),
            Some(false),
            "PCI-Express"
        ));
        assert!(!is_external_media(
            Some(false),
            Some(true),
            Some(false),
            "Secure Digital"
        ));
        assert!(!is_external_media(
            Some(true),
            Some(false),
            Some(true),
            "USB"
        ));
        assert!(!is_external_media(None, Some(false), Some(true), "USB"));
        assert!(!is_external_media(Some(false), None, Some(true), "USB"));
        for protocol in ["Virtual Interface", "Disk Image", "Google DriveFS", ""] {
            assert!(!is_external_media(
                Some(false),
                Some(false),
                Some(true),
                protocol
            ));
        }
    }
}
