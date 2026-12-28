//! Asking for macOS's privacy permissions on the first launch.
//!
//! macOS has no call that asks for these. It asks when the app first touches
//! what is protected, and refuses that first network send while the question
//! is still on screen: LINK's greeting to each player failed with
//! `EHOSTUNREACH`, and the players did not see the library. So the first
//! launch touches each one on purpose, before anything depends on it.
//!
//! - Folders and drives: opening a directory blocks until the question is
//!   answered, then succeeds or fails.
//! - Local network: a unicast send fails with `EHOSTUNREACH` until access is
//!   allowed. The broadcasts and receives LINK makes first did not raise the
//!   question [OBS macOS 26.6], so a unicast is what is sent here. Nothing
//!   tells "not answered yet" from "refused", so it is tried until a deadline.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tauri::State;
use tauri_plugin_opener::OpenerExt;

use crate::commands::blocking;
use crate::error::{AppError, AppResult, ErrorKind};
use crate::state::AppState;

/// One thing the first launch asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Permission {
    /// Desktop, Documents, Downloads and Music.
    Folders,
    /// USB sticks, external disks and network shares.
    Drives,
    /// The players and mixers LINK talks to.
    Network,
}

/// What came of asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Access {
    Allowed,
    /// Refused, or for the network not allowed before the deadline.
    Denied,
    /// There was nothing to ask with, such as no network connection.
    Unknown,
}

/// The permissions this macOS version protects and that can be asked for
/// now. macOS asks about drives only when one is there to open.
fn wanted(version: (u32, u32), has_drives: bool) -> Vec<Permission> {
    let mut wanted = Vec::new();
    // Folder and volume privacy came with Catalina, 10.15.
    if version >= (10, 15) {
        wanted.push(Permission::Folders);
        if has_drives {
            wanted.push(Permission::Drives);
        }
    }
    // Local network privacy came with Sequoia, 15.
    if version >= (15, 0) {
        wanted.push(Permission::Network);
    }
    wanted
}

fn parse_version(text: &str) -> Option<(u32, u32)> {
    let mut parts = text.trim().split('.').map(str::parse::<u32>);
    let major = parts.next()?.ok()?;
    let minor = parts.next().and_then(Result::ok).unwrap_or(0);
    Some((major, minor))
}

/// The volumes mounted under `/Volumes`, without the startup disk's own link.
fn drives_in(volumes: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(volumes) else { return Vec::new() };
    entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .collect()
}

/// Opens each directory in turn. One refusal is enough to say so; a folder
/// that is missing or fails for another reason was not refused.
fn open_each(directories: &[PathBuf]) -> Access {
    let mut access = Access::Unknown;
    for directory in directories {
        match std::fs::read_dir(directory) {
            Ok(_) if access == Access::Unknown => access = Access::Allowed,
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => access = Access::Denied,
            Ok(_) | Err(_) => {}
        }
    }
    access
}

#[cfg(target_os = "macos")]
mod network {
    use std::net::{Ipv4Addr, UdpSocket};
    use std::time::{Duration, Instant};

    use super::Access;

    /// Long enough to read the question and answer it.
    const DEADLINE: Duration = Duration::from_secs(30);
    const RETRY: Duration = Duration::from_millis(500);
    /// Discard: a host that listens there throws the datagram away.
    const PORT: u16 = 9;

    /// The `attempt`-th address on the interface's own subnet, neither the
    /// interface's nor the subnet's. `None` for a point-to-point tunnel,
    /// which has no neighbours. A new address each time, because sending
    /// again to one that did not answer ARP fails the way a refusal does.
    pub(super) fn neighbour(address: Ipv4Addr, netmask: Ipv4Addr, attempt: u32) -> Option<Ipv4Addr> {
        let (address, mask) = (u32::from(address), u32::from(netmask));
        let hosts = (!mask).checked_sub(1).filter(|hosts| *hosts > 1)?;
        let own = address & !mask;
        let mut host = attempt % (hosts - 1) + 1;
        if host >= own {
            host += 1;
        }
        Some(Ipv4Addr::from((address & mask) | host))
    }

    /// Sends empty datagrams to the local network until one is let through.
    pub(super) fn ask(peers: &[Ipv4Addr]) -> Access {
        let Ok(socket) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) else { return Access::Unknown };
        let started = Instant::now();
        let mut refused = false;
        for attempt in 0.. {
            let neighbours: Vec<Ipv4Addr> = rbl_link::interfaces()
                .iter()
                .filter_map(|interface| neighbour(interface.address, interface.netmask, attempt))
                .collect();
            for to in peers.iter().copied().chain(neighbours) {
                match socket.send_to(&[], (to, PORT)) {
                    Ok(_) => return Access::Allowed,
                    Err(error) if error.raw_os_error() == Some(libc::EHOSTUNREACH) => refused = true,
                    Err(error) => tracing::debug!(%error, "local network permission: send failed"),
                }
            }
            // With no network there is nothing macOS would ask about.
            if !refused || started.elapsed() >= DEADLINE {
                break;
            }
            std::thread::sleep(RETRY);
        }
        if refused { Access::Denied } else { Access::Unknown }
    }
}

/// What to ask for on this computer. Empty anywhere but macOS, and in a test
/// run, where nobody is there to answer.
#[tauri::command]
pub async fn permissions_wanted() -> AppResult<Vec<Permission>> {
    blocking("permissions_wanted", || {
        if !cfg!(target_os = "macos") || rbl_db::test_mode() || crate::test_port::port().is_some() {
            return Ok(Vec::new());
        }
        let version = sysinfo::System::os_version().as_deref().and_then(parse_version);
        Ok(version.map(|version| wanted(version, !drives_in(Path::new("/Volumes")).is_empty())).unwrap_or_default())
    })
    .await
}

/// Makes macOS ask for `permission` unless it has been answered already, and
/// waits for the answer.
#[tauri::command]
pub async fn request_permission(state: State<'_, Arc<AppState>>, permission: Permission) -> AppResult<Access> {
    let state = Arc::clone(state.inner());
    blocking("request_permission", move || {
        let access = match permission {
            Permission::Folders => open_each(
                &[dirs::desktop_dir(), dirs::document_dir(), dirs::download_dir(), dirs::audio_dir()]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>(),
            ),
            Permission::Drives => open_each(&drives_in(Path::new("/Volumes"))),
            Permission::Network => ask_network(&state),
        };
        tracing::info!(?permission, ?access, "macOS permission asked for");
        Ok(access)
    })
    .await
}

#[cfg(target_os = "macos")]
fn ask_network(state: &AppState) -> Access {
    let peers: Vec<_> = state.link_peers().iter().map(|peer| peer.address).collect();
    network::ask(&peers)
}

#[cfg(not(target_os = "macos"))]
fn ask_network(_state: &AppState) -> Access {
    Access::Unknown
}

/// Opens System Settings where `permission` is changed.
#[tauri::command]
pub async fn open_permission_settings(app: tauri::AppHandle, permission: Permission) -> AppResult<()> {
    let pane = match permission {
        Permission::Folders | Permission::Drives => "Privacy_FilesAndFolders",
        Permission::Network => "Privacy_LocalNetwork",
    };
    app.opener()
        .open_url(format!("x-apple.systempreferences:com.apple.preference.security?{pane}"), None::<&str>)
        .map_err(|e| {
            AppError::new(ErrorKind::Internal, "System Settings could not be opened.").with_detail(e.to_string())
        })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn each_macos_is_asked_only_for_what_it_protects() {
        use Permission::{Drives, Folders, Network};
        assert_eq!(wanted((10, 14), true), []);
        assert_eq!(wanted((10, 15), true), [Folders, Drives]);
        assert_eq!(wanted((14, 6), false), [Folders]);
        assert_eq!(wanted((15, 0), false), [Folders, Network]);
        assert_eq!(wanted((26, 6), true), [Folders, Drives, Network]);
    }

    #[test]
    fn a_version_is_read_with_or_without_its_minor_part() {
        assert_eq!(parse_version("26.6.2"), Some((26, 6)));
        assert_eq!(parse_version("15"), Some((15, 0)));
        assert_eq!(parse_version(""), None);
    }

    #[test]
    fn the_startup_disks_link_is_not_a_drive() {
        let volumes = tempfile::tempdir().unwrap();
        std::fs::create_dir(volumes.path().join("USB")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/", volumes.path().join("Macintosh HD")).unwrap();
        assert_eq!(drives_in(volumes.path()), [volumes.path().join("USB")]);
        assert_eq!(drives_in(&volumes.path().join("missing")), Vec::<PathBuf>::new());
    }

    #[test]
    fn a_missing_folder_is_not_a_refusal() {
        let folder = tempfile::tempdir().unwrap();
        let missing = folder.path().join("missing");
        assert_eq!(open_each(&[missing.clone(), folder.path().to_owned()]), Access::Allowed);
        assert_eq!(open_each(&[missing]), Access::Unknown);
    }

    #[cfg(unix)]
    #[test]
    fn one_refused_folder_is_a_refusal_whatever_follows_it() {
        use std::os::unix::fs::PermissionsExt;
        let folder = tempfile::tempdir().unwrap();
        let locked = folder.path().join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Root opens it regardless, and then there is no refusal to see.
        if std::fs::read_dir(&locked).is_err() {
            assert_eq!(open_each(&[folder.path().to_owned(), locked.clone(), folder.path().to_owned()]), Access::Denied);
        }
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn neighbours_are_on_the_subnet_and_never_this_computer() {
        use std::net::Ipv4Addr;
        let own = Ipv4Addr::new(192, 168, 1, 2);
        let mask = Ipv4Addr::new(255, 255, 255, 0);
        let seen: std::collections::BTreeSet<_> =
            (0..253).filter_map(|attempt| network::neighbour(own, mask, attempt)).collect();
        assert_eq!(seen.len(), 253);
        assert!(!seen.contains(&own));
        assert_eq!(seen.first(), Some(&Ipv4Addr::new(192, 168, 1, 1)));
        assert_eq!(seen.last(), Some(&Ipv4Addr::new(192, 168, 1, 254)));
        // A VPN tunnel has no neighbours.
        assert_eq!(network::neighbour(own, Ipv4Addr::BROADCAST, 0), None);
    }
}
