//! Linux `AppImage` launch workaround for a blank window on Wayland (#337).
//!
//! The `AppImage` bundles its build host's `libwayland-client`. On rolling-release
//! distributions (Manjaro, `CachyOS`, Arch) the host's Mesa/EGL needs the host's
//! newer copy, so `WebKitGTK` aborts with
//! `Could not create default EGL display: EGL_BAD_PARAMETER` and shows a blank
//! window. [OBS] Both reporters on #337 start the app with
//! `LD_PRELOAD=/usr/lib/libwayland-client.so`; the same fix is documented for
//! other Tauri `AppImages` (gitbutlerapp/gitbutler#5282).
//!
//! `LD_PRELOAD` only takes effect at process start, so when running from an
//! `AppImage` we re-exec ourselves once with the host's
//! library preloaded. Anything unexpected falls through to a normal start.
//! The same re-exec moves a Wayland session that has no X server off the GTK
//! hook's forced `GDK_BACKEND=x11` ([`backend_fallback`], #1419).
//! [UNKNOWN] Not verifiable off Linux; see the PR's Hardware/OS check.

#[cfg(target_os = "linux")]
use std::path::PathBuf;

#[cfg(target_os = "linux")]
const GUARD: &str = "RBXPORT_WAYLAND_PRELOAD";
#[cfg(target_os = "linux")]
const CANDIDATES: &[&str] = &[
    // Fedora/openSUSE multilib: `/usr/lib` holds the 32-bit copy (#1370), so
    // the 64-bit directory goes first and each candidate's ELF header is
    // checked before use.
    "/usr/lib64/libwayland-client.so.0",
    "/usr/lib/libwayland-client.so.0",
    "/usr/lib/x86_64-linux-gnu/libwayland-client.so.0",
    "/usr/lib/aarch64-linux-gnu/libwayland-client.so.0",
    "/usr/lib/libwayland-client.so",
];

/// `e_machine` of this build: the preloaded library must match the process.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const HOST_MACHINE: u16 = 62;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const HOST_MACHINE: u16 = 183;
#[cfg(all(target_os = "linux", not(any(target_arch = "x86_64", target_arch = "aarch64"))))]
const HOST_MACHINE: u16 = 0;

/// Whether `header` (the first bytes of a file) is a little-endian 64-bit ELF
/// for `machine`. A 32-bit or other-architecture library cannot be preloaded
/// into this process (#1370).
#[cfg(any(target_os = "linux", test))]
pub fn elf_matches(header: &[u8], machine: u16) -> bool {
    header.len() >= 20
        && header.starts_with(b"\x7fELF")
        && header[4] == 2
        && header[5] == 1
        && u16::from_le_bytes([header[18], header[19]]) == machine
}

#[cfg(target_os = "linux")]
fn is_loadable(path: &std::path::Path) -> bool {
    use std::io::Read;
    let mut buf = [0u8; 20];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut buf))
        .is_ok()
        && elf_matches(&buf, HOST_MACHINE)
}

/// What the environment says about how we were launched.
pub struct LaunchEnv<'a> {
    pub appimage: Option<&'a str>,
    pub desktop_integration: Option<&'a str>,
    pub guard: Option<&'a str>,
    pub ld_preload: Option<&'a str>,
    pub gdk_backend: Option<&'a str>,
    pub display: Option<&'a str>,
    pub wayland_display: Option<&'a str>,
}

/// The `LD_PRELOAD` value to re-exec with, or `None` to start normally.
pub fn preload_value(env: &LaunchEnv, host_lib: Option<&str>) -> Option<String> {
    let set = |v: Option<&str>| v.is_some_and(|s| !s.is_empty());
    if !set(env.appimage) || set(env.guard) {
        return None;
    }
    let lib = host_lib?;
    match env.ld_preload.filter(|s| !s.is_empty()) {
        Some(existing) if existing.contains("libwayland-client") => None,
        Some(existing) => Some(format!("{lib}:{existing}")),
        None => Some(lib.to_owned()),
    }
}

/// Whether to set `DESKTOPINTEGRATION=1` on the re-exec. A value the user
/// already set (even `0`) is kept. [OBS] @schmic on #337: without it the mouse
/// and focus stay broken even with the preload.
pub fn wants_desktop_integration(env: &LaunchEnv) -> bool {
    let set = |v: Option<&str>| v.is_some_and(|s| !s.is_empty());
    set(env.appimage) && !set(env.guard) && env.desktop_integration.is_none()
}

/// The `GDK_BACKEND` to re-exec with, or `None` to keep it (#1419).
///
/// The bundled GTK hook (`packaging/appimage/linuxdeploy-plugin-gtk.sh`)
/// exports `GDK_BACKEND=x11` on every start, over whatever was set before. In
/// a Wayland session with no X server (no `XWayland`, so no `DISPLAY`) GTK then
/// cannot open any display and the app cannot start at all. Wayland is the
/// only display there is, so use it; the host `libwayland-client` preload
/// above is what lets `WebKitGTK` run on it (#337). Every other launch keeps
/// the hook's x11 unchanged.
pub fn backend_fallback(env: &LaunchEnv) -> Option<&'static str> {
    let set = |v: Option<&str>| v.is_some_and(|s| !s.is_empty());
    let forced_x11 = env.gdk_backend.is_some_and(|b| b.trim() == "x11");
    (set(env.appimage) && !set(env.guard) && forced_x11 && !set(env.display) && set(env.wayland_display))
        .then_some("wayland")
}

/// Re-exec with the host's `libwayland-client` preloaded when needed. Returns
/// only if no re-exec was needed or it failed.
#[cfg(target_os = "linux")]
pub fn reexec_with_host_wayland_if_needed() {
    use std::os::unix::process::CommandExt;

    let get = |k: &str| std::env::var(k).ok();
    let (appimage, integration, guard, preload) = (
        get("APPIMAGE"),
        get("DESKTOPINTEGRATION"),
        get(GUARD),
        get("LD_PRELOAD"),
    );
    let (backend, display, wayland) = (get("GDK_BACKEND"), get("DISPLAY"), get("WAYLAND_DISPLAY"));
    let env = LaunchEnv {
        appimage: appimage.as_deref(),
        desktop_integration: integration.as_deref(),
        guard: guard.as_deref(),
        ld_preload: preload.as_deref(),
        gdk_backend: backend.as_deref(),
        display: display.as_deref(),
        wayland_display: wayland.as_deref(),
    };
    let host_lib = CANDIDATES
        .iter()
        .map(PathBuf::from)
        .find(|p| is_loadable(p))
        .map(|p| p.to_string_lossy().into_owned());
    let value = preload_value(&env, host_lib.as_deref());
    let integration = wants_desktop_integration(&env);
    let backend = backend_fallback(&env);
    if value.is_none() && !integration && backend.is_none() {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mut cmd = std::process::Command::new(exe);
    cmd.args(std::env::args_os().skip(1)).env(GUARD, "1");
    if let Some(value) = value {
        cmd.env("LD_PRELOAD", value);
    }
    if integration {
        cmd.env("DESKTOPINTEGRATION", "1");
    }
    if let Some(backend) = backend {
        cmd.env("GDK_BACKEND", backend);
    }
    let err = cmd.exec();
    eprintln!("could not restart with the host libwayland-client: {err}");
}

#[cfg(not(target_os = "linux"))]
pub fn reexec_with_host_wayland_if_needed() {}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> LaunchEnv<'static> {
        LaunchEnv {
            appimage: Some("/x/rbxport.AppImage"),
            desktop_integration: None,
            guard: None,
            ld_preload: None,
            gdk_backend: Some("x11"),
            display: Some(":0"),
            wayland_display: Some("wayland-0"),
        }
    }
    const LIB: Option<&str> = Some("/usr/lib/libwayland-client.so.0");

    #[test]
    fn preloads_host_library_in_appimage() {
        assert_eq!(preload_value(&env(), LIB).as_deref(), LIB);
    }

    #[test]
    fn preloads_on_x11_too() {
        // #337: Xorg/i3 fails the same way, so no session-type gate.
        assert!(preload_value(&env(), LIB).is_some());
    }

    #[test]
    fn sets_desktop_integration_unless_user_chose() {
        assert!(wants_desktop_integration(&env()));
        let user = LaunchEnv { desktop_integration: Some("0"), ..env() };
        assert!(!wants_desktop_integration(&user));
        let again = LaunchEnv { guard: Some("1"), ..env() };
        assert!(!wants_desktop_integration(&again));
        let plain = LaunchEnv { appimage: None, ..env() };
        assert!(!wants_desktop_integration(&plain));
    }

    #[test]
    fn leaves_other_launches_alone() {
        let not_appimage = LaunchEnv { appimage: None, ..env() };
        let again = LaunchEnv { guard: Some("1"), ..env() };
        let already = LaunchEnv { ld_preload: Some("/usr/lib/libwayland-client.so"), ..env() };
        assert!(preload_value(&not_appimage, LIB).is_none());
        assert!(preload_value(&again, LIB).is_none());
        assert!(preload_value(&already, LIB).is_none());
        assert!(preload_value(&env(), None).is_none());
    }

    #[test]
    fn keeps_an_existing_preload() {
        let e = LaunchEnv { ld_preload: Some("/opt/x.so"), ..env() };
        assert_eq!(
            preload_value(&e, LIB).as_deref(),
            Some("/usr/lib/libwayland-client.so.0:/opt/x.so")
        );
    }

    #[test]
    fn uses_wayland_only_when_the_hooks_x11_has_no_display() {
        // #1419: Wayland without XWayland, where x11 cannot open anything.
        let no_x = LaunchEnv { display: None, ..env() };
        assert_eq!(backend_fallback(&no_x), Some("wayland"));
        let empty_x = LaunchEnv { display: Some(""), ..env() };
        assert_eq!(backend_fallback(&empty_x), Some("wayland"));
        // XWayland or Xorg present: the hook's x11 stands.
        assert_eq!(backend_fallback(&env()), None);
        // Nothing to fall back to, or the user's own choice.
        assert_eq!(backend_fallback(&LaunchEnv { wayland_display: None, ..no_x }), None);
        assert_eq!(backend_fallback(&LaunchEnv { gdk_backend: Some("wayland"), ..no_x }), None);
        assert_eq!(backend_fallback(&LaunchEnv { gdk_backend: None, ..no_x }), None);
        // Not an AppImage, or already restarted.
        assert_eq!(backend_fallback(&LaunchEnv { appimage: None, ..no_x }), None);
        assert_eq!(backend_fallback(&LaunchEnv { guard: Some("1"), ..no_x }), None);
    }

    fn header(class: u8, machine: u16) -> Vec<u8> {
        let mut h = vec![0u8; 64];
        h[..4].copy_from_slice(b"\x7fELF");
        h[4] = class;
        h[5] = 1;
        h[18..20].copy_from_slice(&machine.to_le_bytes());
        h
    }

    #[test]
    fn accepts_only_matching_64_bit_elf() {
        assert!(elf_matches(&header(2, 62), 62));
        assert!(elf_matches(&header(2, 183), 183));
        // #1370: the 32-bit multilib copy in /usr/lib.
        assert!(!elf_matches(&header(1, 3), 62));
        assert!(!elf_matches(&header(1, 62), 62));
        assert!(!elf_matches(&header(2, 183), 62));
        assert!(!elf_matches(b"not elf at all, just text", 62));
        assert!(!elf_matches(&[], 62));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn prefers_lib64_over_lib() {
        let i64 = CANDIDATES.iter().position(|c| c.starts_with("/usr/lib64/"));
        let i32 = CANDIDATES.iter().position(|c| c.starts_with("/usr/lib/lib"));
        assert!(i64 < i32);
    }
}
