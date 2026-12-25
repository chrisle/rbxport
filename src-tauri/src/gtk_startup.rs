//! Linux: GTK's display connection, checked before Tauri starts (#1419).
//!
//! Tauri's event loop (tao, `platform_impl/linux/event_loop.rs`) calls
//! `gtk::init()` and `expect`s it: when GTK cannot open a display the app
//! panics with "Failed to initialize gtk backend!" and the person sees
//! nothing, or a Rust panic in a terminal. [OBS] tao 0.35.3 and gtk 0.18.2,
//! as shipped in 1.14.1; `gtk_init_check` returns false whenever GDK cannot
//! open a display for any backend it is allowed to use.
//!
//! Calling `gtk::init()` here first, on the main thread, makes that the
//! same operation with a handled result: on success tao's own call returns
//! at once (`gtk::rt::init` is a no-op once initialised on the main thread);
//! on failure rbxport explains which display settings it found and exits.
//!
//! [ASSUME] The 1.14.1 reports carry no environment, so which of the causes
//! below applied is unknown. One is certain to fail: the `AppImage`'s GTK hook
//! exports `GDK_BACKEND=x11` unconditionally, so a Wayland session without
//! `XWayland` (no `DISPLAY`) cannot start it; see
//! [`crate::appimage_wayland::backend_fallback`].

use std::fmt::Write as _;

/// What the environment says about the display GTK tried to open. Only
/// whether each variable is set and a known value is kept, never a display
/// address, so it may go to the log and, as tags, to Sentry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools, reason = "independent facts, each reported as it is")]
pub struct DisplayFacts {
    pub display: bool,
    pub wayland_display: bool,
    /// `GDK_BACKEND`, reduced to [`known_backend`].
    pub gdk_backend: Option<&'static str>,
    /// `XDG_SESSION_TYPE`, reduced to [`known_session`].
    pub session_type: Option<&'static str>,
    pub appimage: bool,
    pub root: bool,
}

/// `GDK_BACKEND`'s value if it is one GTK 3 accepts, else `"other"`.
#[must_use]
pub fn known_backend(value: &str) -> &'static str {
    match value.trim() {
        "x11" => "x11",
        "wayland" => "wayland",
        "broadway" => "broadway",
        "*" => "*",
        "wayland,x11" => "wayland,x11",
        "x11,wayland" => "x11,wayland",
        _ => "other",
    }
}

/// `XDG_SESSION_TYPE`'s value if systemd-logind defines it, else `"other"`.
#[must_use]
pub fn known_session(value: &str) -> &'static str {
    match value.trim() {
        "x11" => "x11",
        "wayland" => "wayland",
        "tty" => "tty",
        "mir" => "mir",
        "unspecified" => "unspecified",
        _ => "other",
    }
}

impl DisplayFacts {
    /// Reads the facts through `get`, which returns a variable's value.
    pub fn read(get: impl Fn(&str) -> Option<String>, root: bool) -> Self {
        let set = |key: &str| get(key).is_some_and(|v| !v.is_empty());
        let value = |key: &str| get(key).filter(|v| !v.is_empty());
        Self {
            display: set("DISPLAY"),
            wayland_display: set("WAYLAND_DISPLAY"),
            gdk_backend: value("GDK_BACKEND").as_deref().map(known_backend),
            session_type: value("XDG_SESSION_TYPE").as_deref().map(known_session),
            appimage: set("APPIMAGE"),
            root,
        }
    }

    /// What went wrong and what to do about it, for stderr and the log.
    #[must_use]
    pub fn explain(&self) -> String {
        let mut text = String::from("rbxport could not start: GTK could not open a display.");
        let advice = match (self.display, self.wayland_display, self.gdk_backend) {
            (false, false, _) => {
                " Neither DISPLAY nor WAYLAND_DISPLAY is set, so there is no desktop \
                 session to open a window on. Start rbxport from a graphical desktop \
                 session, not from a text console, over SSH without X forwarding, or \
                 as a system service."
            }
            (false, true, Some("x11")) => {
                " GDK_BACKEND is x11 but DISPLAY is not set: this Wayland session has \
                 no X server (XWayland). Unset GDK_BACKEND, set it to wayland, or \
                 enable XWayland."
            }
            (true, false, Some("wayland")) => {
                " GDK_BACKEND is wayland but WAYLAND_DISPLAY is not set: this is not \
                 a Wayland session. Unset GDK_BACKEND or set it to x11."
            }
            (_, _, Some("other")) => {
                " GDK_BACKEND names a backend GTK 3 does not have. Unset it, or set \
                 it to wayland or x11."
            }
            _ => {
                " The display is set but GTK could not connect to it. Check that the \
                 desktop session is still running and that this user may use it; \
                 sudo, su and other users' sessions usually cannot."
            }
        };
        text.push_str(advice);
        if self.root {
            text.push_str(" rbxport is running as root: start it as your own user.");
        }
        let state = |set: bool| if set { "set" } else { "not set" };
        let _ = write!(
            text,
            " (DISPLAY {}, WAYLAND_DISPLAY {}, GDK_BACKEND {}, XDG_SESSION_TYPE {}{})",
            state(self.display),
            state(self.wayland_display),
            self.gdk_backend.unwrap_or("not set"),
            self.session_type.unwrap_or("not set"),
            if self.appimage { ", AppImage" } else { "" },
        );
        text
    }

    /// The facts as Sentry tags: fixed names and values only.
    #[must_use]
    pub fn tags(&self) -> [(&'static str, &'static str); 6] {
        let flag = |set: bool| if set { "set" } else { "unset" };
        [
            ("display", flag(self.display)),
            ("wayland_display", flag(self.wayland_display)),
            ("gdk_backend", self.gdk_backend.unwrap_or("unset")),
            ("session_type", self.session_type.unwrap_or("unset")),
            ("appimage", if self.appimage { "yes" } else { "no" }),
            ("root", if self.root { "yes" } else { "no" }),
        ]
    }
}

/// Initialises GTK on the calling thread, which must be the main one.
/// `Err` holds the facts about the display GTK could not open.
///
/// # Errors
///
/// When `gtk_init_check` fails, as tao's `expect` would have panicked on.
#[cfg(target_os = "linux")]
pub fn init() -> Result<(), DisplayFacts> {
    match gtk::init() {
        Ok(()) => Ok(()),
        Err(error) => {
            tracing::debug!(%error, "gtk::init failed");
            Err(DisplayFacts::read(|key| std::env::var(key).ok(), running_as_root()))
        }
    }
}

/// `/proc/self` belongs to the process's effective user.
#[cfg(target_os = "linux")]
fn running_as_root() -> bool {
    use std::os::unix::fs::MetadataExt as _;
    std::fs::metadata("/proc/self").is_ok_and(|m| m.uid() == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(vars: &[(&str, &str)]) -> DisplayFacts {
        let vars: Vec<(String, String)> =
            vars.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
        DisplayFacts::read(
            |key| vars.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone()),
            false,
        )
    }

    #[test]
    fn no_display_at_all_says_to_start_from_a_desktop_session() {
        let f = facts(&[]);
        assert_eq!(f, DisplayFacts::default());
        let text = f.explain();
        assert!(text.contains("Neither DISPLAY nor WAYLAND_DISPLAY is set"), "{text}");
        assert!(text.contains("(DISPLAY not set, WAYLAND_DISPLAY not set, GDK_BACKEND not set"), "{text}");
    }

    #[test]
    fn x11_forced_on_a_wayland_only_session_names_the_conflict() {
        let f = facts(&[("WAYLAND_DISPLAY", "wayland-1"), ("GDK_BACKEND", "x11"), ("XDG_SESSION_TYPE", "wayland"), ("APPIMAGE", "/a.AppImage")]);
        let text = f.explain();
        assert!(text.contains("GDK_BACKEND is x11 but DISPLAY is not set"), "{text}");
        assert!(text.ends_with("XDG_SESSION_TYPE wayland, AppImage)"), "{text}");
    }

    #[test]
    fn wayland_forced_on_x11_names_the_conflict() {
        let text = facts(&[("DISPLAY", ":0"), ("GDK_BACKEND", "wayland")]).explain();
        assert!(text.contains("GDK_BACKEND is wayland but WAYLAND_DISPLAY is not set"), "{text}");
    }

    #[test]
    fn an_unreachable_display_and_root_are_explained() {
        let mut f = facts(&[("DISPLAY", ":0")]);
        f.root = true;
        let text = f.explain();
        assert!(text.contains("GTK could not connect to it"), "{text}");
        assert!(text.contains("running as root"), "{text}");
    }

    #[test]
    fn unknown_values_never_leave_as_written() {
        let f = facts(&[("DISPLAY", "secret-host:0"), ("GDK_BACKEND", "/home/someone"), ("XDG_SESSION_TYPE", "x; y")]);
        assert_eq!(f.gdk_backend, Some("other"));
        assert_eq!(f.session_type, Some("other"));
        let text = f.explain();
        assert!(!text.contains("secret-host") && !text.contains("/home/someone"), "{text}");
        assert!(text.contains("does not have"), "{text}");
        for (_, value) in f.tags() {
            assert!(["set", "unset", "other", "yes", "no"].contains(&value), "{value}");
        }
    }

    #[test]
    fn backend_lists_and_empty_values() {
        assert_eq!(known_backend("wayland,x11"), "wayland,x11");
        assert_eq!(known_backend(" x11 "), "x11");
        assert_eq!(known_backend("quartz"), "other");
        assert_eq!(facts(&[("GDK_BACKEND", ""), ("DISPLAY", "")]), DisplayFacts::default());
    }
}
