//! Platform evidence that a mounted volume belongs to physical external media.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "linux")]
pub(super) fn is_external(mount_point: &std::path::Path) -> bool { linux::is_external(mount_point) }
#[cfg(target_os = "macos")]
pub(super) fn is_external(mount_point: &std::path::Path) -> bool { macos::is_external(mount_point) }
#[cfg(target_os = "windows")]
pub(super) fn is_external(mount_point: &std::path::Path) -> bool { windows::is_external(mount_point) }

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
pub(super) fn is_external(_mount_point: &std::path::Path) -> bool {
    false
}

pub(super) fn persistent_volume_id(mount_point: &std::path::Path) -> Option<String> {
    #[cfg(target_os = "linux")]
    { linux::persistent_volume_id(mount_point) }
    #[cfg(target_os = "macos")]
    { macos::persistent_volume_id(mount_point) }
    #[cfg(target_os = "windows")]
    { windows::persistent_volume_id(mount_point) }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    { let _ = mount_point; None }
}
