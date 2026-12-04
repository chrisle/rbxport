//! WebKitGTK 2.52 exit-time crash (#566).
//!
//! Upstream WebKit bugs 305909 and 315577 describe an EGL/GBM heap corruption
//! race at process exit. Both were fixed on WebKit main on 2026-09-24, after
//! 2.54.0 (2026-09-16); the first tag the fix commits are listed under is
//! 2.55.1, and no 2.54.x release note names them, so whether any 2.54 release
//! carries the fix is UNKNOWN. 2.52.6 is affected. The crash is at exit, after the user's work is
//! saved, so the app keeps starting: it only records the version in the log
//! that bug reports carry. Keep `MINIMUM` in step with
//! `scripts/webkitgtk-baseline.mjs`, which warns when a build host's
//! WebKitGTK (bundled into the `AppImage`) is older.

/// The series this check treats as the baseline. It is not known to contain
/// the fix; see the module comment.
pub const MINIMUM: (u32, u32) = (2, 54);

/// The affected series. Other old series are not claimed to be affected.
const AFFECTED: (u32, u32) = (2, 52);

/// The warning to log for a webview version string, if it is an affected one.
pub fn warning(version: &str) -> Option<String> {
    let mut parts = version.split('.').map(|p| p.parse::<u32>().ok());
    let series = (parts.next()??, parts.next()??);
    (series == AFFECTED).then(|| {
        format!(
            "WebKitGTK {version} can crash at exit (WebKit bugs 305909, 315577); update it to {}.{} or newer",
            MINIMUM.0, MINIMUM.1
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warns_on_the_affected_series() {
        assert!(warning("2.52.6").unwrap().contains("2.54"));
        assert!(warning("2.52.0").is_some());
    }

    #[test]
    fn stays_quiet_otherwise() {
        for v in ["2.54.0", "2.54.1", "2.50.4", "2.56.0", "3.0.0", "", "2", "2.x.1", "612.1.15"] {
            assert_eq!(warning(v), None, "{v}");
        }
    }
}
