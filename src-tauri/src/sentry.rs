//! Minimal Sentry setup for native crashes.
//!
//! The DSN is baked into release builds through `SENTRY_DSN`; it is a public
//! ingestion identifier, but its source of truth remains 1Password.  No DSN
//! means a deliberately disabled client, keeping local and contributor builds
//! completely offline.

use std::sync::Arc;

/// Installs panic reporting and returns the guard that must outlive the app.
pub fn install() -> sentry::ClientInitGuard {
    let configured_dsn = option_env!("SENTRY_DSN");
    let dsn = configured_dsn.and_then(|value| match value.parse() {
        Ok(dsn) => Some(dsn),
        Err(error) => {
            tracing::warn!(%error, "SENTRY_DSN is invalid; crash reporting is disabled");
            None
        }
    });

    sentry::init(client_options(dsn))
}

fn client_options(dsn: Option<sentry::types::Dsn>) -> sentry::ClientOptions {
    sentry::ClientOptions {
        dsn,
        release: Some(format!("rbxport@{}", env!("CARGO_PKG_VERSION")).into()),
        environment: Some(
            if cfg!(debug_assertions) {
                "development"
            } else {
                "production"
            }
            .into(),
        ),
        send_default_pii: false,
        max_breadcrumbs: 0,
        attach_stacktrace: true,
        before_send: Some(Arc::new(|mut event| {
            event.user = None;
            event.request = None;
            event.breadcrumbs.values.clear();
            // The SDK's backtrace integration can attach absolute compiler
            // paths when symbols exist. Keep stack addresses, not build paths.
            if event.message.as_deref() == Some("internal backend error") {
                let threads = event
                    .threads
                    .values
                    .iter_mut()
                    .flat_map(|t| t.stacktrace.iter_mut().chain(t.raw_stacktrace.iter_mut()));
                let exceptions = event
                    .exception
                    .values
                    .iter_mut()
                    .flat_map(|e| e.stacktrace.iter_mut().chain(e.raw_stacktrace.iter_mut()));
                for stack in event.stacktrace.iter_mut().chain(threads).chain(exceptions) {
                    for frame in &mut stack.frames {
                        // The SDK may populate either field from a symbol file.
                        // The scoped backend_site tag already identifies our source.
                        frame.filename = None;
                        frame.abs_path = None;
                    }
                }
            }
            Some(event)
        })),
        ..Default::default()
    }
}

/// Records that an unexpected backend error escaped an operation without
/// exporting its message, which may contain a library path or track metadata.
/// With `attach_stacktrace`, the call stack remains available for debugging.
pub(crate) fn capture_internal_error(caller: &std::panic::Location<'_>) {
    // Only compiler-provided source metadata enters here. Never pass the
    // diagnostic string: even otherwise ordinary I/O errors can name tracks.
    sentry::with_scope(
        |scope| {
            scope.set_tag("component", "backend");
            scope.set_tag("build_os", std::env::consts::OS);
            scope.set_tag("build_arch", std::env::consts::ARCH);
            if let Some(sha) = option_env!("GITHUB_SHA")
                .filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            {
                scope.set_tag("build_sha", sha);
            }
            if let Some(file) = source_module(caller.file(), env!("CARGO_MANIFEST_DIR")) {
                let site = format!("{file}:{}:{}", caller.line(), caller.column());
                scope.set_tag("backend_site", &site);
                scope.set_fingerprint(Some(&["internal-backend-error", &site]));
            }
        },
        || sentry::capture_message("internal backend error", sentry::Level::Error),
    );
}

// Cargo can emit workspace-relative, crate-relative or absolute filenames
// on either OS. Fail closed for unknown origins rather than sending a path.
fn source_module(file: &str, manifest_dir: &str) -> Option<String> {
    let file = file.replace('\\', "/");
    let root = manifest_dir.replace('\\', "/");
    let relative = file
        .strip_prefix(&root)
        .and_then(|f| f.strip_prefix("/src/"))
        .or_else(|| file.strip_prefix("src-tauri/src/"))
        .or_else(|| file.strip_prefix("src/"))?;
    let module = relative.strip_suffix(".rs")?;
    module
        .split('/')
        .all(|part| {
            !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
        .then(|| relative.to_owned())
}

/// Records a player request that RBXport answered with generic `0x4003`.
///
/// The fields identify the protocol mismatch without exporting player names,
/// addresses, library paths, or request contents.
pub fn capture_unsupported_link_database_command(transaction: u32, command: u16, player: u8) {
    sentry::with_scope(
        |scope| {
            scope.set_tag("component", "link_database");
            scope.set_tag("command", format!("0x{command:04x}"));
            scope.set_tag("transaction", format!("0x{transaction:08x}"));
            scope.set_tag("player", player.to_string());
            scope.set_fingerprint(Some(&[
                "unsupported-link-database-command",
                &format!("{command:04x}"),
            ]));
        },
        || sentry::capture_message("unsupported Link database command", sentry::Level::Warning),
    );
}

/// Sends what is queued, for a process about to `exit` past the guard.
#[cfg(target_os = "linux")]
pub fn flush() {
    if let Some(client) = sentry::Hub::current().client() {
        client.flush(Some(std::time::Duration::from_secs(2)));
    }
}

/// Records that GTK could not open a display at startup (#1419), in place of
/// the unexplained tao panic it used to be. Only the fixed-value facts go.
#[cfg(any(target_os = "linux", test))]
pub fn capture_gtk_startup_failure(facts: &crate::gtk_startup::DisplayFacts) {
    sentry::with_scope(
        |scope| {
            scope.set_tag("component", "gtk_startup");
            for (key, value) in facts.tags() {
                scope.set_tag(key, value);
            }
            scope.set_fingerprint(Some(&["gtk-startup-display"]));
        },
        || sentry::capture_message("GTK could not open a display", sentry::Level::Error),
    );
}

#[cfg(test)]
mod tests {
    use super::source_module;
    use crate::error::{AppError, ErrorKind};

    #[test]
    fn source_metadata_never_includes_a_checkout_or_an_unrecognized_path() {
        for (file, root) in [
            ("src-tauri/src/export/jobs.rs", "/build/repo/src-tauri"),
            ("src/export/jobs.rs", "/build/repo/src-tauri"),
            (
                "/build/repo/src-tauri/src/export/jobs.rs",
                "/build/repo/src-tauri",
            ),
            (
                r"C:\private\repo\src-tauri\src\export\jobs.rs",
                r"C:\private\repo\src-tauri",
            ),
        ] {
            assert_eq!(source_module(file, root).as_deref(), Some("export/jobs.rs"));
        }
        for file in [
            "/private/src/music.rs",
            "/home/user/.cargo/error.rs",
            "src/../private.rs",
            "src/song title.mp3",
            "src//file.rs",
        ] {
            assert_eq!(source_module(file, "/build/repo/src-tauri"), None);
        }
    }

    #[test]
    fn internal_stack_frames_drop_both_path_fields_but_keep_debug_addresses() {
        use sentry::protocol::{Event, Exception, Frame, Stacktrace, Thread};

        let stack = Stacktrace {
            frames: vec![Frame {
                filename: Some(r"C:\PrivateMarker\workspace\file.rs".to_owned()),
                abs_path: Some("/PrivateMarker/workspace/file.rs".to_owned()),
                function: Some("rbxport_lib::operation".to_owned()),
                instruction_addr: Some(0x1234_u64.into()),
                ..Default::default()
            }],
            ..Default::default()
        };
        let event = Event {
            message: Some("internal backend error".to_owned()),
            stacktrace: Some(stack.clone()),
            threads: vec![Thread {
                stacktrace: Some(stack.clone()),
                raw_stacktrace: Some(stack.clone()),
                ..Default::default()
            }]
            .into(),
            exception: vec![Exception {
                ty: "Error".to_owned(),
                stacktrace: Some(stack.clone()),
                raw_stacktrace: Some(stack),
                ..Default::default()
            }]
            .into(),
            ..Default::default()
        };
        let events = sentry::test::with_captured_events_options(
            || {
                sentry::capture_event(event);
            },
            sentry::apply_defaults(super::client_options(None)),
        );
        assert_eq!(events.len(), 1);
        let event = &events[0];
        let stacks = [
            event.stacktrace.as_ref(),
            event.threads[0].stacktrace.as_ref(),
            event.threads[0].raw_stacktrace.as_ref(),
            event.exception[0].stacktrace.as_ref(),
            event.exception[0].raw_stacktrace.as_ref(),
        ];
        for stack in stacks {
            let frames = stack.map(|s| s.frames.as_slice()).unwrap_or_default();
            assert_eq!(frames.len(), 1);
            let frame = &frames[0];
            assert_eq!(frame.filename, None);
            assert_eq!(frame.abs_path, None);
            assert_eq!(frame.instruction_addr, Some(0x1234_u64.into()));
            assert_eq!(frame.function.as_deref(), Some("rbxport_lib::operation"));
        }
        let serialized = serde_json::to_string(event).unwrap_or_default();
        assert_ne!(serialized, "");
        assert!(!serialized.contains("PrivateMarker"));
    }

    #[test]
    fn backend_events_identify_the_call_site_without_exporting_error_detail() {
        const PRIVATE: &str = "/private/library/Example Person/Unreleased Title.mp3";
        let events = sentry::test::with_captured_events_options(
            || {
                for detail in [PRIVATE, "another private diagnostic"] {
                    let error = AppError::internal(detail);
                    assert_eq!(error.kind, ErrorKind::Internal);
                    assert_eq!(error.detail.as_deref(), Some(detail));
                }
                let _ = AppError::internal(PRIVATE);
                sentry::capture_message("unrelated event", sentry::Level::Info);
            },
            sentry::apply_defaults(super::client_options(None)),
        );
        assert_eq!(events.len(), 4);
        for event in &events[..3] {
            assert_eq!(event.message.as_deref(), Some("internal backend error"));
            assert_eq!(event.tags["component"], "backend");
            assert_eq!(event.tags["build_os"], std::env::consts::OS);
            assert_eq!(event.tags["build_arch"], std::env::consts::ARCH);
            assert!(event.tags["backend_site"].starts_with("sentry.rs:"));
            assert_eq!(event.fingerprint[1], event.tags["backend_site"]);
            let serialized = serde_json::to_string(event).unwrap_or_default();
            assert_ne!(serialized, "");
            assert!(!serialized.contains("abs_path"));
            assert!(!serialized.contains(PRIVATE));
            assert!(!serialized.contains("another private diagnostic"));
        }
        assert_eq!(events[0].fingerprint, events[1].fingerprint);
        assert_ne!(events[0].fingerprint, events[2].fingerprint);
        assert!(!events[3].tags.contains_key("backend_site"));
    }
}

#[cfg(test)]
mod gtk_startup_tests {
    #[test]
    fn gtk_startup_failure_sends_only_fixed_facts() {
        let facts = crate::gtk_startup::DisplayFacts::read(
            |key| match key {
                "WAYLAND_DISPLAY" => Some("private-socket".to_owned()),
                "GDK_BACKEND" => Some("x11".to_owned()),
                "XDG_SESSION_TYPE" => Some("wayland".to_owned()),
                "APPIMAGE" => Some("/home/private/rbxport.AppImage".to_owned()),
                _ => None,
            },
            false,
        );
        let events = sentry::test::with_captured_events_options(
            || super::capture_gtk_startup_failure(&facts),
            sentry::apply_defaults(super::client_options(None)),
        );
        assert_eq!(events.len(), 1);
        let event = &events[0];
        assert_eq!(event.message.as_deref(), Some("GTK could not open a display"));
        assert_eq!(event.level, sentry::Level::Error);
        assert_eq!(event.tags["component"], "gtk_startup");
        assert_eq!(event.tags["display"], "unset");
        assert_eq!(event.tags["wayland_display"], "set");
        assert_eq!(event.tags["gdk_backend"], "x11");
        assert_eq!(event.tags["session_type"], "wayland");
        assert_eq!(event.tags["appimage"], "yes");
        assert_eq!(event.fingerprint[0], "gtk-startup-display");
        let serialized = serde_json::to_string(event).unwrap_or_default();
        assert!(!serialized.contains("private"), "{serialized}");
    }
}
