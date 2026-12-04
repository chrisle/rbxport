//! Local support report attachments. The attachment is captured once for
//! preview before the user explicitly chooses whether to submit it.
use std::fmt::Write as _;
use tauri::{Manager, State, WebviewUrl, WebviewWindowBuilder};
use crate::error::{AppError, AppResult};

#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub async fn open_report_window(app: tauri::AppHandle) -> AppResult<()> {
    if let Some(window) = app.get_webview_window("report") {
        let _ = window.unminimize();
        let _ = window.set_focus();
        return Ok(());
    }
    let builder = WebviewWindowBuilder::new(&app, "report", WebviewUrl::App("index.html".into()))
        // Top frame only. On Windows wry runs initialization scripts in every
        // frame whatever it is told, and this one used to set `#report` on
        // Cloudflare's Turnstile frames inside the window, which Turnstile
        // failed with 600010.
        .initialization_script("if (window === window.top && !location.hash) location.hash = '#report';")
        .title("Report bug");
    #[cfg(target_os = "macos")]
    let builder = match crate::test_port::data_store() {
        Some(store) => builder.data_store_identifier(store),
        None => builder,
    };
    let builder = match crate::browser_args() {
        Some(args) => builder.additional_browser_args(&args),
        None => builder,
    };
    #[cfg(target_os = "macos")]
    let builder = builder.title_bar_style(tauri::TitleBarStyle::Overlay).hidden_title(true);
    let window = builder.inner_size(660.0, 650.0).min_inner_size(480.0, 440.0).visible(false)
        .build().map_err(|e| AppError::internal(format!("The report window could not open: {e}")))?;
    let _ = window.hide_menu();
    Ok(())
}

#[tauri::command]
pub async fn report_attachment(player: State<'_, std::sync::Arc<crate::player::Player>>) -> AppResult<String> {
    let health = player.opened().map(|engine| engine.audio_health()).unwrap_or_default();
    let gaps = player.opened().map(|engine| [engine.deck_gaps(rbl_deck::Deck::A), engine.deck_gaps(rbl_deck::Deck::B)]).unwrap_or_default();
    crate::commands::blocking("report_attachment", move || {
        let mut text = format!("System information\nrbxport {}\nOS: {} {}\nArchitecture: {}\nAudio deadline load: {:.1}%\nAudio callback overruns: {}\n",
            env!("CARGO_PKG_VERSION"), std::env::consts::OS,
            sysinfo::System::os_version().unwrap_or_default(), std::env::consts::ARCH,
            health.load * 100.0, health.xruns);
        for (name, g) in ["A", "B"].into_iter().zip(gaps) {
            let _ = writeln!(text, "Deck {name} silence while audio was due: steady {} frames in {} callbacks; after a seek {} frames in {} callbacks",
                g.starved_frames, g.starved_callbacks, g.seek_gap_frames, g.seek_gap_callbacks);
        }
        let sample = crate::diagnostics::sample_shared();
        let _ = writeln!(text, "Process CPU: {:.1}% of one core\nResident memory: {:.1} MiB", sample.cpu, sample.memory_mb);
        text.push_str("\nApplication log (latest file)\n");
        let budget = SYSTEM_PART_LIMIT.saturating_sub(text.len());
        text.push_str(&log_file(&crate::logging::log_dir(), budget)?);
        Ok(text)
    }).await
}

/// The report service rejected attachments of 2,000,000 bytes and more when
/// probed on 2026-12-04 (1,999,872 passed); that limit is observed, not
/// documented. The app keeps the whole attachment under 1,900,000 bytes: this
/// is that share of it which the system information and log may use, leaving
/// 64 KiB for the "Report details" block the frontend adds.
const SYSTEM_PART_LIMIT: usize = 1_900_000 - 65_536;

/// The latest log, verbatim when it fits `budget` bytes. Otherwise its newest
/// whole lines, after a marker that says how much older log was left out.
fn log_file(dir: &std::path::Path, budget: usize) -> AppResult<String> {
    let mut paths: Vec<_> = match std::fs::read_dir(dir) {
        Ok(entries) => entries.filter_map(Result::ok).map(|entry| entry.path())
            .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("rbxport")) && p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("log"))).collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok("No application log available.\n".into()),
        Err(e) => return Err(AppError::internal(format!("The log directory could not be read: {e}"))),
    };
    paths.sort();
    let Some(path) = paths.last() else { return Ok("No application log available.\n".into()) };
    let bytes = std::fs::read(path).map_err(|e| AppError::internal(e.to_string()))?;
    Ok(newest_within(String::from_utf8_lossy(&bytes).into_owned(), budget))
}

fn newest_within(log: String, budget: usize) -> String {
    if log.len() <= budget { return log; }
    let marker = |omitted: usize| format!("[... {omitted} bytes of older log omitted to fit the report size limit ...]\n");
    let room = budget.saturating_sub(marker(log.len()).len());
    let mut start = log.len() - room.min(log.len());
    while !log.is_char_boundary(start) { start += 1; }
    if let Some(newline) = log[start..].find('\n').filter(|&n| n < 1024) { start += newline + 1; }
    format!("{}{}", marker(start), &log[start..])
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn report_log_preserves_the_entire_file_verbatim() {
        let directory = tempfile::tempdir().expect("temporary log directory");
        let log = format!(
            "email=dj@example.com path=/Users/dj/Music title=Unreleased Track custom-field=visible\n{}\nend of log\n",
            "x".repeat(1_048_576),
        );
        std::fs::write(directory.path().join("rbxport.2026-10-06.log"), &log)
            .expect("write report log");

        assert_eq!(log_file(directory.path(), SYSTEM_PART_LIMIT).expect("read report log"), log);
    }

    #[test]
    fn report_log_over_the_limit_keeps_the_newest_whole_characters_with_a_marker() {
        let directory = tempfile::tempdir().expect("temporary log directory");
        let log = format!("{}{}newest line\n", "old line\n".repeat(350_000), "é日🎧\n".repeat(40_000));
        assert!(log.len() > 3_000_000);
        std::fs::write(directory.path().join("rbxport.2026-12-03.log"), &log).expect("write report log");

        for budget in [SYSTEM_PART_LIMIT, SYSTEM_PART_LIMIT - 1, SYSTEM_PART_LIMIT - 2, SYSTEM_PART_LIMIT - 3] {
            let sent = log_file(directory.path(), budget).expect("read report log");
            assert!(sent.len() <= budget, "{} > {budget}", sent.len());
            assert!(sent.starts_with("[... "), "marker first");
            assert!(sent.contains(" bytes of older log omitted to fit the report size limit ...]\n"));
            assert!(sent.ends_with("é日🎧\nnewest line\n") || sent.ends_with("newest line\n"));
            assert!(log.ends_with(sent.split_once("...]\n").expect("marker").1), "kept part is the log's end");
            assert!(!sent.contains('\u{FFFD}'));
        }
    }

    #[test]
    fn report_log_limit_never_splits_a_multibyte_character() {
        let directory = tempfile::tempdir().expect("temporary log directory");
        let mut bytes = vec![b'a'; 3_000_000];
        bytes.extend_from_slice(&"日".repeat(10).into_bytes());
        std::fs::write(directory.path().join("rbxport.log"), &bytes).expect("write report log");
        let sent = log_file(directory.path(), 1_000).expect("read report log");
        assert!(sent.len() <= 1_000);
        assert!(sent.ends_with("日日日日日日日日日日"));
    }
}

/// Open a copy of the exact attachment captured by the report form.
#[tauri::command]
pub async fn open_report_attachment(app: tauri::AppHandle, attachment: String) -> AppResult<()> {
    use tauri_plugin_opener::OpenerExt;
    let directory = app.path().app_cache_dir().map_err(|e| AppError::internal(e.to_string()))?;
    crate::commands::blocking("open_report_attachment", move || {
        std::fs::create_dir_all(&directory).map_err(|e| AppError::internal(e.to_string()))?;
        let path = directory.join("report-attachment.txt");
        crate::grid::write_atomically(&path, attachment.as_bytes())
            .map_err(|e| AppError::internal(format!("The attachment could not be written: {e}")))?;
        app.opener().open_path(path.to_string_lossy(), None::<&str>)
            .map_err(|e| AppError::internal(format!("The text editor could not open: {e}")))
    }).await
}
