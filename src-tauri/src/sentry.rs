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
    capture_backend_error(caller, |_| {});
}

/// Records a panic that `run_command` caught (#1423).
///
/// The catch site alone says only that some command panicked. The command
/// name is a compile-time identifier, and the panic site is source metadata
/// filtered by [`panic_source`]; neither the panic message nor the command's
/// arguments are exported, since either can name a path or a track.
pub(crate) fn capture_command_panic(
    caller: &std::panic::Location<'_>,
    command: &'static str,
    panic_site: Option<&str>,
) {
    let command = if is_identifier(command) { command } else { "unknown" };
    let panic_site = panic_site.unwrap_or("unknown");
    capture_backend_error(caller, |scope| {
        scope.set_tag("command", command);
        scope.set_tag("panic_site", panic_site);
        scope.set_fingerprint(Some(&["backend-command-panic", command, panic_site]));
    });
}

fn capture_backend_error(caller: &std::panic::Location<'_>, extra: impl FnOnce(&mut sentry::Scope)) {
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
            extra(scope);
        },
        || sentry::capture_message("internal backend error", sentry::Level::Error),
    );
}

fn is_identifier(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Where a panic was raised, as `file:line:column` relative to this crate's
/// `src/` (`export/jobs.rs:1:2`) or to the workspace (`crates/rbl-index/src/lib.rs:1:2`).
///
/// Anything else, such as a dependency in the Cargo registry or the standard
/// library, would expose a home directory or toolchain path, so it is reported
/// only as `external`.
pub(crate) fn panic_source(location: &std::panic::Location<'_>) -> String {
    let file = source_module(location.file(), env!("CARGO_MANIFEST_DIR"))
        .or_else(|| workspace_crate_module(location.file(), env!("CARGO_MANIFEST_DIR")));
    match file {
        Some(file) => format!("{file}:{}:{}", location.line(), location.column()),
        None => "external".to_owned(),
    }
}

// A workspace library crate's file as rustc names it: relative to the
// workspace root (`crates/rbl-db/src/lib.rs`), or absolute under it.
fn workspace_crate_module(file: &str, manifest_dir: &str) -> Option<String> {
    let file = file.replace('\\', "/");
    let root = manifest_dir.replace('\\', "/");
    let workspace = root.strip_suffix("/src-tauri")?;
    let relative = file
        .strip_prefix(workspace)
        .and_then(|f| f.strip_prefix('/'))
        .unwrap_or(&file)
        .strip_prefix("crates/")?;
    let (krate, module) = relative.split_once("/src/")?;
    let crate_ok = !krate.is_empty()
        && krate.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    let module_ok = module.strip_suffix(".rs").is_some_and(|m| {
        m.split('/').all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
    });
    (crate_ok && module_ok).then(|| format!("crates/{krate}/src/{module}"))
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

#[cfg(test)]
#[allow(clippy::panic, clippy::indexing_slicing, clippy::unwrap_used)]
mod tests {
    use super::{source_module, workspace_crate_module};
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

    #[test]
    fn workspace_crate_sites_keep_only_the_crate_relative_module() {
        let root = "/build/repo/src-tauri";
        for file in ["crates/rbl-index/src/view/sort.rs", "/build/repo/crates/rbl-index/src/view/sort.rs"] {
            assert_eq!(workspace_crate_module(file, root).as_deref(), Some("crates/rbl-index/src/view/sort.rs"));
        }
        assert_eq!(
            workspace_crate_module(r"C:\private\repo\crates\rbl-db\src\lib.rs", r"C:\private\repo\src-tauri").as_deref(),
            Some("crates/rbl-db/src/lib.rs")
        );
        for file in [
            "/home/user/.cargo/registry/src/index/serde-1.0.0/src/de.rs",
            "/rustc/0123abcd/library/core/src/slice/index.rs",
            "/other/repo/crates/rbl-db/src/lib.rs",
            "crates/../src/lib.rs",
            "crates/rbl db/src/lib.rs",
            "crates/rbl-db/src/Unreleased Title.rs",
            "crates/rbl-db/src/lib.mp3",
        ] {
            assert_eq!(workspace_crate_module(file, root), None, "{file}");
        }
    }

    fn command_panic_events(run: impl FnOnce()) -> Vec<sentry::protocol::Event<'static>> {
        crate::error::install_panic_site_hook();
        sentry::test::with_captured_events_options(run, sentry::apply_defaults(super::client_options(None)))
            .into_iter()
            .filter(|event| event.message.as_deref() == Some("internal backend error"))
            .collect()
    }

    #[test]
    fn a_command_panic_names_the_command_and_its_site_but_not_why() {
        const PRIVATE: &str = "/private/library/Example Person/Unreleased Title.mp3";
        let mut panic_line = 0;
        let events = command_panic_events(|| {
            let err = crate::error::run_command("library_summary", std::panic::AssertUnwindSafe(|| -> crate::error::AppResult<()> {
                panic_line = line!() + 1;
                panic!("could not read {PRIVATE}")
            }))
            .unwrap_err();
            assert_eq!(err.kind, ErrorKind::Internal);
            assert!(err.detail.as_deref().unwrap_or_default().contains(PRIVATE), "the local log keeps the detail");
        });
        assert_eq!(events.len(), 1, "one event per caught panic, not a second one from AppError::internal");
        let event = &events[0];
        assert_eq!(event.tags["command"], "library_summary");
        assert!(event.tags["panic_site"].starts_with(&format!("sentry.rs:{panic_line}:")), "{}", event.tags["panic_site"]);
        assert!(event.tags["backend_site"].starts_with("sentry.rs:"));
        assert_eq!(event.fingerprint.as_ref(), ["backend-command-panic", "library_summary", event.tags["panic_site"].as_str()]);
        let serialized = serde_json::to_string(event).unwrap_or_default();
        assert_ne!(serialized, "");
        assert!(!serialized.contains("Unreleased Title"));
        assert!(!serialized.contains("could not read"));
        assert!(!serialized.contains("panicked"));
    }

    #[test]
    fn a_runtime_panic_is_attributed_to_the_indexing_code_not_the_standard_library() {
        let mut index_line = 0;
        let events = command_panic_events(|| {
            let tracks: Vec<u32> = Vec::new();
            let _ = crate::error::run_command("track_cues", std::panic::AssertUnwindSafe(|| {
                index_line = line!() + 1;
                Ok(tracks[std::hint::black_box(3)])
            }));
        });
        assert_eq!(events.len(), 1);
        assert!(events[0].tags["panic_site"].starts_with(&format!("sentry.rs:{index_line}:")), "{}", events[0].tags["panic_site"]);
        assert_eq!(events[0].tags["command"], "track_cues");
    }

    #[test]
    fn command_panics_group_by_command_and_site_and_reject_odd_names() {
        let events = command_panic_events(|| {
            for name in ["first_command", "second_command", "a/b c", "first_command"] {
                let _ = crate::error::run_command(name, || -> crate::error::AppResult<()> { panic!("same place") });
            }
            // Without a recorded site (a payload resumed without the hook) the tag says so.
            super::capture_command_panic(std::panic::Location::caller(), "resumed", None);
        });
        assert_eq!(events.len(), 5);
        assert_eq!(events[0].tags["panic_site"], events[1].tags["panic_site"]);
        assert_ne!(events[0].fingerprint, events[1].fingerprint);
        assert_eq!(events[0].fingerprint, events[3].fingerprint);
        assert_eq!(events[2].tags["command"], "unknown");
        assert_eq!(events[4].tags["panic_site"], "unknown");
    }
}
