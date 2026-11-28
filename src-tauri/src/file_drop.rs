//! The webview exposes files dropped from the desktop but withholds their
//! filesystem paths, while HTML5 drag handling stays enabled for the app's own
//! drags. On macOS, read `AppKit`'s drag pasteboard (`dropped_file_paths`). On
//! Windows, the page posts the dropped `File`s to the host through `WebView2`,
//! which gives the host each file's path (`install_webview2_bridge`).

/// The key of a page message asking for the paths of the `File`s posted with
/// it, and of the host's answer. Must match `WEBVIEW2_DROP_KEY` in
/// `src/ipc/client.ts`.
#[cfg(any(windows, test))]
const REQUEST_KEY: &str = "rbxportDroppedFiles";

#[cfg(any(windows, test))]
const UNAVAILABLE: &str = "This platform did not provide the dropped files' locations.";

#[tauri::command]
#[allow(clippy::needless_pass_by_value, reason = "a Tauri command argument is deserialized, so it must be owned")]
pub fn dropped_file_paths(names: Vec<String>) -> Result<Vec<String>, String> {
    #[cfg(target_os = "macos")]
    {
        macos_paths(&names)
    }
    #[cfg(not(target_os = "macos"))]
    {
        // On Windows this command only runs when the page found no
        // `window.chrome.webview.postMessageWithAdditionalObjects` to post the
        // drop to instead (`droppedFilePaths` in `src/ipc/client.ts`); on Linux,
        // a DOM drop that reaches here has no native-path handling either.
        // Neither case has diagnostics of its own, so a report naming this
        // message previously gave no way to tell them apart from a WebView2
        // bridge refusal (issue #847).
        tracing::warn!(
            file_count = names.len(),
            "dropped_file_paths has no implementation on this platform; the page's own drop handling found no other way to resolve paths"
        );
        Err("This platform did not provide the dropped files' locations.".into())
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn macos_paths(names: &[String]) -> Result<Vec<String>, String> {
    use objc2_app_kit::{NSPasteboard, NSPasteboardNameDrag};

    // SAFETY: AppKit exports these immutable, process-lifetime NSString constants.
    let board = NSPasteboard::pasteboardWithName(unsafe { NSPasteboardNameDrag });
    resolve_pasteboard_paths(&board, names)
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn resolve_pasteboard_paths(
    board: &objc2_app_kit::NSPasteboard,
    names: &[String],
) -> Result<Vec<String>, String> {
    use objc2::ClassType;
    use objc2_foundation::{NSArray, NSURL};

    if let Ok(paths) = validate_paths(names, pasteboard_paths(board)) {
        return Ok(paths);
    }

    // A local file can be published as a generic URL instead of a per-item
    // file URL string. Ask AppKit for URLs and validate the full selection.
    let classes = NSArray::from_slice(&[NSURL::class()]);
    // SAFETY: NSURL conforms to NSPasteboardReading; no custom options are used.
    let paths = unsafe { board.readObjectsForClasses_options(&classes, None) }
        .map_or_else(Vec::new, |items| {
            items
                .iter()
                .filter_map(|item| item.downcast_ref::<NSURL>().and_then(local_file_path))
                .collect()
        });
    validate_paths(names, paths)
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn pasteboard_paths(board: &objc2_app_kit::NSPasteboard) -> Vec<String> {
    use objc2_app_kit::NSPasteboardTypeFileURL;
    use objc2_foundation::NSURL;

    let Some(items) = board.pasteboardItems() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            // SAFETY: immutable NSString constant exported by AppKit.
            let value = item.stringForType(unsafe { NSPasteboardTypeFileURL })?;
            let url = NSURL::URLWithString(&value)?;
            local_file_path(&url)
        })
        .collect()
}

#[cfg(target_os = "macos")]
fn local_file_path(url: &objc2_foundation::NSURL) -> Option<String> {
    if !url.isFileURL() {
        return None;
    }
    url.path().map(|path| path.to_string())
}

/// Refuse incomplete or unrelated pasteboard contents instead of importing a
/// subset silently. Compare multisets because the DOM may reorder the files.
///
/// Names are compared in one Unicode normal form (NFC), because the page
/// and the pasteboard spell an accented name differently. `WKWebView` builds
/// each dropped `File` from the drag's `NSFilenamesPboardType` paths passed
/// through `-[NSURL initFileURLWithPath:]` (`handleLegacyFilesPasteboard` in
/// `WebKit`'s `WebViewImpl.mm`), which decomposes the name, so `File.name` is
/// NFD ("E" + U+0301). The file URL read above keeps the name as it is on
/// disk, which for a file saved by a browser or copied from Windows is NFC
/// ("É"). [OBS macOS 26.6.2, issues #458/#459,
/// `parity/issue-458/values-drop-name-vs-path.txt`] Compared byte for byte,
/// every such file was refused. The paths themselves are returned as read:
/// rekordbox 7.2.19 stores the same one (`juce::NSViewComponentPeer::
/// getDroppedFiles` @0x1026fb2b8 takes `-[NSURL path]` of each file URL on
/// the drag pasteboard) [OBS static].
#[cfg(any(target_os = "macos", test))]
fn validate_paths(names: &[String], paths: Vec<String>) -> Result<Vec<String>, String> {
    use unicode_normalization::UnicodeNormalization;
    let nfc = |name: &str| name.nfc().collect::<String>();
    let mut expected: Vec<String> = names.iter().map(|name| nfc(name)).collect();
    let mut actual: Vec<String> = paths
        .iter()
        .filter_map(|path| std::path::Path::new(path).file_name()?.to_str())
        .map(nfc)
        .collect();
    expected.sort_unstable();
    actual.sort_unstable();
    if expected.is_empty() || names.len() != paths.len() || expected != actual {
        return Err("The dropped files' locations could not be resolved. Please drag them from Finder again.".into());
    }
    Ok(paths)
}

/// The id of a page message asking for dropped files' paths, or `None` for
/// any other message (Tauri's own IPC, for one).
#[cfg(any(windows, test))]
fn request_id(message_json: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(message_json).ok()?;
    value.get(REQUEST_KEY)?.as_str().map(str::to_owned)
}

/// The host's answer to request `id`: every path, in the order the page
/// posted the files, or why there are none.
#[cfg(any(windows, test))]
fn reply(id: &str, paths: Result<Vec<String>, String>) -> String {
    let answer = match paths {
        Ok(paths) if !paths.is_empty() && paths.iter().all(|path| !path.is_empty()) => {
            serde_json::json!({ REQUEST_KEY: id, "paths": paths })
        }
        // A successful COM read can still return zero objects or an empty
        // path. The page separately checks that the count matches its files.
        Ok(paths) => {
            tracing::warn!(
                returned = paths.len(),
                empty = paths.iter().filter(|path| path.is_empty()).count(),
                "WebView2 returned no dropped-file paths or an empty path"
            );
            serde_json::json!({ REQUEST_KEY: id, "error": UNAVAILABLE })
        }
        Err(error) => serde_json::json!({ REQUEST_KEY: id, "error": error }),
    };
    answer.to_string()
}

/// Answer the page's requests for dropped files' paths on Windows.
///
/// The request is a JSON object, not a string, so wry's own handler (which
/// reads only string messages) skips it and Tauri never sees it.
#[cfg(windows)]
#[allow(unsafe_code)]
pub fn install_webview2_bridge(window: &tauri::WebviewWindow) {
    let installed = window.with_webview(|webview| {
        // SAFETY: `with_webview` runs this on the thread that owns the
        // WebView2 controller.
        if let Err(error) = unsafe { webview2::listen(&webview.controller()) } {
            tracing::warn!(%error, "dropped files' paths unavailable: WebView2 refused the message handler");
        }
    });
    if let Err(error) = installed {
        tracing::warn!(%error, "dropped files' paths unavailable: no WebView2 to listen on");
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod webview2 {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2Controller, ICoreWebView2File, ICoreWebView2WebMessageReceivedEventArgs,
        ICoreWebView2WebMessageReceivedEventArgs2,
    };
    use webview2_com::{take_pwstr, WebMessageReceivedEventHandler};
    use windows_core::{Interface, HSTRING, PWSTR};

    use super::{reply, request_id, UNAVAILABLE};

    /// # Safety
    /// Must run on the thread that owns `controller`.
    pub(super) unsafe fn listen(controller: &ICoreWebView2Controller) -> windows_core::Result<()> {
        // SAFETY: the caller is on the controller's thread.
        let core = unsafe { controller.CoreWebView2()? };
        let handler = WebMessageReceivedEventHandler::create(Box::new(|sender, args| {
            let (Some(sender), Some(args)) = (sender, args) else {
                return Ok(());
            };
            let mut json = PWSTR::null();
            // SAFETY: WebView2 calls this handler on the controller's thread
            // with live arguments; `take_pwstr` frees the returned string.
            unsafe { args.WebMessageAsJson(&raw mut json)? };
            let Some(id) = request_id(&take_pwstr(json)) else {
                return Ok(());
            };
            // SAFETY: as above.
            let answer = reply(&id, unsafe { dropped_paths(&args) });
            // SAFETY: as above.
            unsafe { sender.PostWebMessageAsJson(&HSTRING::from(answer)) }
        }));
        let mut token = 0_i64;
        // SAFETY: the caller is on the controller's thread; the handler lives
        // as long as the webview, which holds a reference to it.
        unsafe { core.add_WebMessageReceived(&handler, &raw mut token) }
    }

    /// The path of every `File` posted with the message, in posted order.
    ///
    /// # Safety
    /// Must run inside the `WebMessageReceived` handler that received `args`.
    pub(super) unsafe fn dropped_paths(args: &ICoreWebView2WebMessageReceivedEventArgs) -> Result<Vec<String>, String> {
        let read = || -> windows_core::Result<Vec<String>> {
            // Needs a WebView2 Runtime that supports `AdditionalObjects`.
            let args = args.cast::<ICoreWebView2WebMessageReceivedEventArgs2>()?;
            // SAFETY: the caller is inside the handler; every string WebView2
            // returns is freed by `take_pwstr`.
            unsafe {
                let objects = args.AdditionalObjects()?;
                let mut count = 0_u32;
                objects.Count(&raw mut count)?;
                (0..count)
                    .map(|index| {
                        let file = objects.GetValueAtIndex(index)?.cast::<ICoreWebView2File>()?;
                        let mut path = PWSTR::null();
                        file.Path(&raw mut path)?;
                        Ok(take_pwstr(path))
                    })
                    .collect()
            }
        };
        read().map_err(|error| {
            tracing::warn!(%error, "WebView2 did not give the dropped files' paths");
            UNAVAILABLE.to_owned()
        })
    }
}

#[cfg(all(windows, test))]
#[path = "file_drop_windows_tests.rs"]
#[allow(unsafe_code, non_snake_case, clippy::pedantic, clippy::unwrap_used, clippy::expect_used)]
mod windows_tests;

#[cfg(test)]
mod tests {
    use super::{reply, request_id, validate_paths, REQUEST_KEY, UNAVAILABLE};
    #[cfg(not(target_os = "macos"))]
    use super::dropped_file_paths;

    /// `dropped_file_paths` is the command `droppedFilePaths` in
    /// `src/ipc/client.ts` falls back to when the page finds no
    /// `postMessageWithAdditionalObjects` on `window.chrome.webview`; on every
    /// non-macOS target it has always refused, so a passing test here is
    /// evidence that this exact message can still come from either that
    /// fallback or a `WebView2` bridge refusal (`reply`'s own `Ok` branch
    /// below), not proof either one still happens (issue #847).
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn refuses_on_every_non_macos_target() {
        assert_eq!(dropped_file_paths(vec!["a.mp3".into(), "b.mp3".into()]), Err(UNAVAILABLE.to_owned()));
    }

    /// The page tags this refusal with its source and platform
    /// (`dropUnavailable` in `src/ipc/client.ts`) by matching the text
    /// exactly, and the message must never carry the dropped names.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn refusal_matches_the_page_text_and_omits_names() {
        let error = dropped_file_paths(vec!["private-name.mp3".into()]).unwrap_err();
        assert_eq!(error, "This platform did not provide the dropped files' locations.");
        assert!(!error.contains("private-name"));
    }

    #[test]
    fn answers_only_requests_for_dropped_files() {
        assert_eq!(request_id(r#"{"rbxportDroppedFiles":"7f"}"#), Some("7f".into()));
        // Tauri's own IPC and anything else the page posts are not ours.
        assert_eq!(request_id(r#""{\"cmd\":\"x\"}""#), None);
        assert_eq!(request_id(r#"{"cmd":"dropped_file_paths"}"#), None);
        assert_eq!(request_id(r#"{"rbxportDroppedFiles":7}"#), None);
        assert_eq!(request_id("not json"), None);
    }

    #[test]
    fn replies_with_every_path_in_posted_order() {
        let answer: serde_json::Value = serde_json::from_str(&reply(
            "7f",
            Ok(vec![r"C:\Users\dj\Music\b.mp3".into(), r"C:\Users\dj\Music\é #.mp3".into()]),
        ))
        .unwrap_or_default();
        assert_eq!(
            answer,
            serde_json::json!({
                REQUEST_KEY: "7f",
                "paths": [r"C:\Users\dj\Music\b.mp3", r"C:\Users\dj\Music\é #.mp3"],
            })
        );
    }

    #[test]
    fn replies_with_an_error_when_any_path_is_missing() {
        for paths in [Ok(vec![]), Ok(vec![String::new()]), Err(UNAVAILABLE.to_owned())] {
            let answer: serde_json::Value = serde_json::from_str(&reply("7f", paths)).unwrap_or_default();
            assert_eq!(answer, serde_json::json!({ REQUEST_KEY: "7f", "error": UNAVAILABLE }));
        }
    }

    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    fn invalid_path_diagnostics_contain_counts_without_names_or_request_ids() {
        use tracing_subscriber::prelude::*;
        // Parallel reply tests share this tracing callsite. Run its collector
        // in a separate process so they cannot affect the captured events.
        const CHILD: &str = "RBXPORT_DROP_LOG_CAPTURE_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().expect("test executable"))
                .args(["--exact", "file_drop::tests::invalid_path_diagnostics_contain_counts_without_names_or_request_ids"])
                .env(CHILD, "1").env("RB_LITE_TEST", "1").output().expect("isolated log test");
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
            assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
            return;
        }
        let held: &'static std::sync::Mutex<crate::logging::LogBuffer> =
            Box::leak(Box::new(std::sync::Mutex::new(crate::logging::LogBuffer::new(4))));
        let subscriber = tracing_subscriber::registry().with(crate::logging::BufferLayer(held));
        tracing::subscriber::with_default(subscriber, || {
            tracing::callsite::rebuild_interest_cache();
            reply("fixture-private-id", Ok(vec![r"C:\fixture\private-name.mp3".into(), String::new()]));
            reply("fixture-private-id", Ok(Vec::new()));
            reply("fixture-private-id", Ok(vec![r"C:\fixture\private-name.mp3".into()]));
        });
        let page = held.lock().expect("fixture buffer").after(0);
        let messages: Vec<_> = page.lines.iter().map(|line| line.message.as_str()).collect();
        assert_eq!(messages, [
            "WebView2 returned no dropped-file paths or an empty path returned=2 empty=1",
            "WebView2 returned no dropped-file paths or an empty path returned=0 empty=0",
        ]);
        assert!(page.lines.iter().all(|line| line.level == "warn"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[allow(unsafe_code)]
    fn reads_native_file_urls_without_touching_the_users_pasteboards() {
        use objc2_app_kit::{NSPasteboard, NSPasteboardTypeFileURL};
        use objc2_foundation::NSString;
        let name = NSString::from_str(&format!("com.rbxport.test.{}", uuid::Uuid::new_v4()));
        let board = NSPasteboard::pasteboardWithName(&name);
        board.clearContents();
        // SAFETY: immutable NSString constant exported by AppKit.
        let file_type = unsafe { NSPasteboardTypeFileURL };
        assert!(board.setString_forType(
            &NSString::from_str("file:///Music/%C3%A9%20%23.mp3"),
            file_type,
        ));
        assert_eq!(super::pasteboard_paths(&board), vec!["/Music/é #.mp3"]);
        board.clearContents();
        assert!(
            board.setString_forType(&NSString::from_str("https://example.com/a.mp3"), file_type)
        );
        assert_eq!(super::pasteboard_paths(&board), Vec::<String>::new());
        board.clearContents();
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[allow(unsafe_code)]
    fn resolves_local_file_published_as_generic_url() {
        use objc2_app_kit::{NSPasteboard, NSPasteboardTypeURL};
        use objc2_foundation::NSString;

        let board = NSPasteboard::pasteboardWithUniqueName();
        // SAFETY: immutable NSString constant exported by AppKit.
        let url_type = unsafe { NSPasteboardTypeURL };
        let name = "track #1.wav".to_owned();
        let file_url = NSString::from_str("file:///private/tmp/track%20%231.wav");
        assert!(board.setString_forType(&file_url, url_type));
        assert_eq!(
            super::resolve_pasteboard_paths(&board, std::slice::from_ref(&name)),
            Ok(vec!["/private/tmp/track #1.wav".into()])
        );
        assert!(super::resolve_pasteboard_paths(&board, &[name.clone(), "missing.wav".into()]).is_err());
        board.clearContents();
        let web_url = NSString::from_str("https://example.invalid/track%20%231.wav");
        assert!(board.setString_forType(&web_url, url_type));
        assert!(super::resolve_pasteboard_paths(&board, &[name]).is_err());
        board.clearContents();
    }

    #[test]
    fn accepts_reordered_files_and_duplicate_names() {
        let names = vec!["é #.mp3".into(), "b.mp3".into(), "b.mp3".into()];
        let paths = vec!["/one/b.mp3".into(), "/two/b.mp3".into(), "/é #.mp3".into()];
        assert_eq!(validate_paths(&names, paths.clone()), Ok(paths));
    }

    /// Issues #458 and #459: `WebKit` hands the page a decomposed `File.name`
    /// while the pasteboard path keeps the precomposed name on disk. The
    /// byte values are the ones observed on macOS 26.6.2
    /// (`parity/issue-458/values-drop-name-vs-path.txt`).
    #[test]
    fn matches_a_decomposed_dom_name_to_a_precomposed_path() {
        let cases = [
            // "John Beltran - Éire.mp3": U+00C9 on disk, E + U+0301 from WebKit.
            ("John Beltran - E\u{301}ire.mp3", "/Music/John Beltran - \u{c9}ire.mp3"),
            // "ä ö ü.mp3"
            ("a\u{308} o\u{308} u\u{308}.mp3", "/Music/\u{e4} \u{f6} \u{fc}.mp3"),
            // And the other way round, should a drag source spell it so.
            ("\u{e4} \u{f6} \u{fc}.mp3", "/Music/a\u{308} o\u{308} u\u{308}.mp3"),
        ];
        for (name, path) in cases {
            // The path is the pasteboard's, untouched; the import stores it as
            // rekordbox does (precomposed on macOS).
            assert_eq!(validate_paths(&[name.into()], vec![path.into()]), Ok(vec![path.to_owned()]), "{name}");
        }
    }

    #[test]
    fn a_different_accent_is_still_a_different_file() {
        let names = vec!["E\u{301}ire.mp3".into()];
        assert!(validate_paths(&names, vec!["/Music/\u{c8}ire.mp3".into()]).is_err());
        assert!(validate_paths(&names, vec!["/Music/Eire.mp3".into()]).is_err());
    }

    #[test]
    fn refuses_missing_unrelated_and_empty_files() {
        let names = vec!["a.mp3".into(), "b.mp3".into()];
        assert!(validate_paths(&names, vec!["/a.mp3".into()]).is_err());
        assert!(validate_paths(&names, vec!["/a.mp3".into(), "/c.mp3".into()]).is_err());
        assert!(validate_paths(&[], vec![]).is_err());
    }
}
