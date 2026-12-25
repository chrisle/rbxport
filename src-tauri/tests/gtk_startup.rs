//! #1419: GTK that cannot open a display is a handled error, not tao's panic.
//!
//! Each case runs `gtk_startup::init` in a child copy of this test binary
//! with a controlled display environment, since GTK can be initialised once
//! per process and the environment is process-wide. Linux only: elsewhere
//! Tauri does not use GTK.
#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::process::Command;

const CHILD: &str = "RBXPORT_GTK_STARTUP_CHILD";

/// Runs [`child`] in a fresh process with only `vars` describing the display.
fn run_child(vars: &[(&str, &str)]) -> (bool, String) {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", "child", "--nocapture", "--test-threads=1"]).env(CHILD, "1");
    for key in ["DISPLAY", "WAYLAND_DISPLAY", "GDK_BACKEND", "XDG_SESSION_TYPE", "APPIMAGE", "XDG_RUNTIME_DIR"] {
        cmd.env_remove(key);
    }
    for (key, value) in vars {
        cmd.env(key, value);
    }
    let out = cmd.output().unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    (out.status.success(), text)
}

/// An empty runtime directory, so GDK's default Wayland socket
/// (`$XDG_RUNTIME_DIR/wayland-0`) is absent even on a desktop machine.
fn empty_runtime_dir(case: &str) -> String {
    let dir = std::env::temp_dir().join(format!("rbxport-issue-1419-{case}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.to_string_lossy().into_owned()
}

/// Not a test of its own: the body each child process runs.
#[test]
fn child() {
    if std::env::var_os(CHILD).is_none() {
        return;
    }
    match rbxport_lib::gtk_startup::init() {
        Ok(()) => eprintln!("GTK-STARTUP: ok"),
        Err(facts) => eprintln!("GTK-STARTUP: failed: {}", facts.explain()),
    }
}

#[test]
fn no_display_is_explained_instead_of_panicking() {
    let runtime = empty_runtime_dir("none");
    let (ok, text) = run_child(&[("XDG_RUNTIME_DIR", &runtime)]);
    assert!(ok, "child panicked or failed: {text}");
    assert!(text.contains("GTK-STARTUP: failed:"), "{text}");
    assert!(text.contains("Neither DISPLAY nor WAYLAND_DISPLAY is set"), "{text}");
}

#[test]
fn forced_x11_without_an_x_server_is_explained() {
    // What the AppImage's GTK hook leaves in a Wayland session without XWayland
    // when the re-exec fallback cannot run.
    let runtime = empty_runtime_dir("x11");
    let (ok, text) = run_child(&[
        ("XDG_RUNTIME_DIR", &runtime),
        ("GDK_BACKEND", "x11"),
        ("WAYLAND_DISPLAY", "rbxport-issue-1419-absent"),
        ("XDG_SESSION_TYPE", "wayland"),
    ]);
    assert!(ok, "child panicked or failed: {text}");
    assert!(text.contains("GDK_BACKEND is x11 but DISPLAY is not set"), "{text}");
}

#[test]
fn an_unreachable_x_display_is_explained() {
    let runtime = empty_runtime_dir("unreachable");
    let (ok, text) = run_child(&[("XDG_RUNTIME_DIR", &runtime), ("DISPLAY", ":1419"), ("GDK_BACKEND", "x11")]);
    assert!(ok, "child panicked or failed: {text}");
    assert!(text.contains("GTK could not connect to it"), "{text}");
}

/// The normal start is unchanged where there is a display (CI under Xvfb, a
/// desktop session): the same call succeeds.
#[test]
fn a_usable_display_still_initialises() {
    let display = std::env::var("DISPLAY").ok().filter(|d| !d.is_empty());
    let wayland = std::env::var("WAYLAND_DISPLAY").ok().filter(|d| !d.is_empty());
    if display.is_none() && wayland.is_none() {
        eprintln!("skipped: no display in this environment (run under xvfb-run to cover it)");
        return;
    }
    let runtime = std::env::var("XDG_RUNTIME_DIR").ok();
    let mut vars = Vec::new();
    if let Some(r) = runtime.as_deref() {
        vars.push(("XDG_RUNTIME_DIR", r));
    }
    if let Some(d) = display.as_deref() {
        vars.push(("DISPLAY", d));
    }
    if let Some(w) = wayland.as_deref() {
        vars.push(("WAYLAND_DISPLAY", w));
    }
    let (ok, text) = run_child(&vars);
    assert!(ok, "child failed: {text}");
    assert!(text.contains("GTK-STARTUP: ok"), "{text}");
}
