//! The single error type that crosses the IPC boundary.
//!
//! Commands never panic into the webview: `run_command` catches unwinds and
//! converts them here (docs/pre-release/PLAN.md §Stability).

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ErrorKind {
    /// The library is open read-only (rekordbox is running, or the schema is unknown).
    ReadOnly,
    /// Rekordbox's database or a required file could not be found.
    NotFound,
    /// A file exists but could not be parsed.
    Malformed,
    /// The user cancelled a long-running job.
    Cancelled,
    /// A resource needed for this operation is temporarily held by another process.
    Busy,
    /// Undo or Redo was refused because what it would write was changed
    /// since by something outside the library history (#506). Nothing was
    /// written; the entry is gone from the history.
    Conflict,
    /// A bug in our code; the detail is a crash-log reference, not a message for the user.
    Internal,
}

/// What an internal error tells the user; the detail goes to the log pane.
const INTERNAL_MESSAGE: &str = "Something went wrong inside rbxport.";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppError {
    pub kind: ErrorKind,
    /// Shown to the user. Says what went wrong and what to do about it.
    pub message: String,
    /// Developer detail; surfaced only in the log pane.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl AppError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self { kind, message: message.into(), detail: None }
    }

    #[must_use]
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// The message followed by the detail, as the webview's `errorMessage`
    /// joins them, for a place that shows one line: an internal error's
    /// message alone says only that something went wrong.
    #[must_use]
    pub fn full_message(&self) -> String {
        match self.detail.as_deref().map(str::trim) {
            Some(detail) if !detail.is_empty() && detail != self.message => format!("{} {detail}", self.message),
            _ => self.message.clone(),
        }
    }

    #[track_caller]
    pub fn internal(detail: impl Into<String>) -> Self {
        let detail = detail.into();
        tracing::error!(error.detail = %detail, "internal error");
        crate::sentry::capture_internal_error(std::panic::Location::caller());
        Self::new(ErrorKind::Internal, INTERNAL_MESSAGE).with_detail(detail)
    }
}

impl core::fmt::Display for AppError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.message)
    }
}

impl std::error::Error for AppError {}

pub type AppResult<T> = Result<T, AppError>;

thread_local! {
    /// Where the last panic on this thread was raised, already reduced to
    /// source metadata by [`crate::sentry::panic_source`].
    static PANIC_SITE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Chains a panic hook that remembers where a panic was raised, so that
/// `run_command` can report the panic's own site rather than only its catch
/// site (#1423). Idempotent; call after every other hook is installed.
pub fn install_panic_site_hook() {
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        let next = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if let Some(location) = info.location() {
                let site = crate::sentry::panic_source(location);
                let _ = PANIC_SITE.try_with(|cell| {
                    if let Ok(mut slot) = cell.try_borrow_mut() {
                        *slot = Some(site);
                    }
                });
            }
            next(info);
        }));
    });
}

fn take_panic_site() -> Option<String> {
    PANIC_SITE.try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take())).ok().flatten()
}

/// Runs a command body, converting a panic into an `AppError` instead of
/// tearing down the app. Requires `panic = "unwind"` (see the root Cargo.toml).
#[track_caller]
pub fn run_command<T, F>(name: &'static str, f: F) -> AppResult<T>
where
    F: FnOnce() -> AppResult<T> + std::panic::UnwindSafe,
{
    let caller = std::panic::Location::caller();
    // A site left by a panic caught elsewhere on this thread is not ours.
    drop(take_panic_site());
    match std::panic::catch_unwind(f) {
        Ok(result) => result,
        Err(payload) => {
            let what = payload
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "non-string panic payload".to_owned());
            let site = take_panic_site();
            let detail = format!("{name} panicked: {what}");
            tracing::error!(command = name, panic = %what, panic_site = site.as_deref().unwrap_or("unknown"), "command panicked");
            crate::sentry::capture_command_panic(caller, name, site.as_deref());
            Err(AppError::new(ErrorKind::Internal, INTERNAL_MESSAGE).with_detail(detail))
        }
    }
}

#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_panicking_command_becomes_an_error() {
        let err = run_command("boom", || -> AppResult<()> { panic!("kaboom") }).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Internal);
        assert!(err.detail.unwrap().contains("kaboom"));
    }

    #[test]
    fn a_normal_command_passes_its_value_through() {
        assert_eq!(run_command("ok", || Ok(7)).unwrap(), 7);
    }

    #[test]
    fn an_internal_error_keeps_its_explanation() {
        let err = AppError::internal("the database was unavailable");
        assert_eq!(err.message, "Something went wrong inside rbxport.");
        assert_eq!(err.detail.as_deref(), Some("the database was unavailable"));
    }

    #[test]
    fn a_one_line_message_says_what_failed() {
        // What the Sync Manager shows for a failed device (#122): the
        // summary alone would only say that something went wrong.
        let err = AppError::internal("Could not publish /Volumes/USB/Contents/a.mp3: No such file or directory (os error 2)");
        assert_eq!(
            err.full_message(),
            "Something went wrong inside rbxport. Could not publish /Volumes/USB/Contents/a.mp3: No such file or directory (os error 2)"
        );
        let plain = AppError::new(ErrorKind::Internal, "could not write exportLibrary.db: Operation not supported (os error 45)");
        assert_eq!(plain.full_message(), plain.message);
    }
}
