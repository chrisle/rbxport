//! The `rbl://` scheme, which serves artwork straight to the webview.
//!
//! Artwork does not go through `invoke`: a JPEG is tens of kilobytes, the IPC
//! cap is 64 KB, and base64 in a JSON response would cost a main-thread decode
//! per row. An `<img src>` lets the webview fetch, decode and cache it off the
//! UI thread, which is the whole point.
//!
//! # Why it takes a track id and not a path
//!
//! The webview names a **track**, and the path is looked up in the index. A
//! scheme that accepted a path would hand anything running in the webview a
//! read of any file the app can reach. The id is resolved against the loaded
//! library, and the stored path may only name plain parts under the share
//! root (no `..`, drive or root) — belt and braces, because `ImagePath` comes
//! from the database rather than from us.
//!
//! # Where rekordbox reads it from
//!
//! rekordbox opens the file at `masterDbDirectory + "/share"` joined with
//! `ImagePath` as it is (`getCloudSharedPath`,
//! `rekordboxDBController::getArtworkInfo`, `ArtworkCache::getFromURI`
//! loading `juce::File(path)`) [OBS static, rekordbox 7.2.19.0342 macOS]. It does
//! not resolve links first, so a share whose `Artwork` folder is a link to
//! another disk, or a volume the system cannot give a final path for, still
//! shows its artwork there. The check here is on the stored path's own
//! components for the same reason (issue #271).

use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tauri::http::{Request, Response, StatusCode};

use crate::state::AppState;

/// Artwork, by track id: `rbl://localhost/artwork/<id>`. The only kind of
/// request: audio used to be served here for an `<audio>` element, and
/// playback is the Rust engine now.
///
/// The kind is the first path segment, not the host. On Windows `WebView2` loads
/// no custom scheme, so the page asks for `http://rbl.localhost/…` and `wry`
/// hands it over as `rbl://localhost/…`; the host is `localhost` there, and
/// it is the same on macOS and Linux because the page asks for it there too.
const ARTWORK: &str = "artwork";

/// Refuses anything larger. Real artwork is tens of kilobytes; a file this big
/// is not album art and should not be read into memory to find out.
pub(crate) const MAX_BYTES: u64 = 8 * 1024 * 1024;

/// Answers one `rbl://` request.
pub fn handle(state: &Arc<AppState>, request: &Request<Vec<u8>>) -> Response<Vec<u8>> {
    let Some(encoded) = artwork_id(request.uri().path()) else {
        return status(StatusCode::NOT_FOUND);
    };
    // A library id is digits, but a stick's own track in the Devices tree is
    // `file:` and its path, which the page percent-encodes.
    let Some(decoded) = percent_decoded(encoded) else {
        return status(StatusCode::BAD_REQUEST);
    };
    let track_id = decoded.as_str();
    if track_id.is_empty() {
        return status(StatusCode::BAD_REQUEST);
    }

    // A stick's track: its artwork is the one the stick's library names, on
    // the stick (#319). Only an id the Devices tree has listed resolves, so
    // the page still cannot name a file of its own choosing.
    if let Some(assets) = state.device_assets(track_id) {
        return assets.artwork_file().map_or_else(|| status(StatusCode::NOT_FOUND), |path| file_response(&path));
    }

    let Ok(library) = state.library() else {
        // The last visible screen survives a cold start. Its files are
        // trusted app-owned copies keyed only by numeric id, never paths.
        return crate::screen_cache::cached_artwork(track_id)
            .map_or_else(|| status(StatusCode::SERVICE_UNAVAILABLE), image_response);
    };

    let Some(relative) = library.artwork_path_of(track_id) else {
        return status(StatusCode::NOT_FOUND);
    };
    if relative.is_empty() {
        return status(StatusCode::NOT_FOUND);
    }

    let share = state.share_root();
    let Some(path) = resolve_under(&share, relative) else {
        tracing::warn!(%relative, "artwork path escapes the share root; refused");
        return status(StatusCode::FORBIDDEN);
    };
    file_response(&path)
}

/// The image at `path`, already checked to sit where it may be read from.
fn file_response(path: &Path) -> Response<Vec<u8>> {
    match std::fs::metadata(path) {
        Ok(meta) if !meta.is_file() => return status(StatusCode::NOT_FOUND),
        Ok(meta) if meta.len() > MAX_BYTES => return status(StatusCode::PAYLOAD_TOO_LARGE),
        Ok(_) => {}
        Err(error) => {
            note_unreadable(path, &error);
            return status(StatusCode::NOT_FOUND);
        }
    }
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) => {
            note_unreadable(path, &error);
            return status(StatusCode::NOT_FOUND);
        }
    };

    // Re-requested with a new generation when the library reloads.
    artwork_response(bytes, content_type(path), "max-age=31536000, immutable")
}

/// The track id in `/artwork/<id>`, or `None` for a path that asks for
/// anything else. Whatever follows the id is ignored.
fn artwork_id(path: &str) -> Option<&str> {
    let mut parts = path.trim_start_matches('/').split('/');
    (parts.next() == Some(ARTWORK)).then(|| parts.next().unwrap_or(""))
}

/// `%XX` escapes decoded, as `encodeURIComponent` made them; `None` for a
/// malformed escape or bytes that are not UTF-8.
fn percent_decoded(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        if byte == b'%' {
            let hex = std::str::from_utf8(bytes.get(at + 1..at + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            at += 3;
        } else {
            out.push(byte);
            at += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn image_response(bytes: Vec<u8>) -> Response<Vec<u8>> {
    let content_type = if bytes.starts_with(b"\x89PNG") { "image/png" }
        else if bytes.starts_with(b"GIF8") { "image/gif" }
        else { "image/jpeg" };
    // A startup placeholder must never displace the live library's artwork.
    artwork_response(bytes, content_type, "no-store")
}

fn artwork_response(bytes: Vec<u8>, mime: &'static str, cache: &'static str) -> Response<Vec<u8>> {
    // A cover can have a .jpg filename regardless of the format on disk.
    let webp = bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP");
    let mime = if webp { "image/webp" } else { mime };
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    let (bytes, mime) = if webp && !objc2::available!(macos = 11.0) {
        let Some(png) = webp_preview(&bytes) else {
            return status(StatusCode::UNSUPPORTED_MEDIA_TYPE);
        };
        (png, "image/png")
    } else {
        (bytes, mime)
    };
    Response::builder().status(StatusCode::OK)
        .header("Content-Type", mime)
        .header("Access-Control-Allow-Origin", "*")
        .header("Cache-Control", cache)
        .body(bytes).unwrap_or_else(|_| status(StatusCode::INTERNAL_SERVER_ERROR))
}

#[cfg(any(test, all(target_os = "macos", target_arch = "x86_64")))]
fn webp_preview(bytes: &[u8]) -> Option<Vec<u8>> {
    use image::{ImageFormat, ImageReader, Limits};
    use std::io::Cursor;

    // Limit decoded pixels as well as the compressed file. Artwork may come
    // from an external drive. Keep the alpha channel in the generated PNG.
    let mut limits = Limits::default();
    limits.max_alloc = Some(64 * 1024 * 1024);
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    let mut reader = ImageReader::with_format(Cursor::new(bytes), ImageFormat::WebP);
    reader.limits(limits);
    let image = reader.decode().ok()?;
    let preview = if image.width().max(image.height()) > 1024 {
        image.thumbnail(1024, 1024)
    } else {
        image
    };
    let mut png = Cursor::new(Vec::new());
    preview.write_to(&mut png, ImageFormat::Png).ok()?;
    Some(png.into_inner())
}

/// The first artwork file that could not be read, logged once a session.
///
/// A row asks for its sleeve every time it scrolls into view, so logging each
/// failure would bury the log; one line is enough to say where the app looked
/// and why it got nothing, which is what a report needs.
static LOGGED_UNREADABLE: AtomicBool = AtomicBool::new(false);

fn note_unreadable(path: &Path, error: &std::io::Error) {
    if !LOGGED_UNREADABLE.swap(true, Ordering::Relaxed) {
        tracing::warn!(path = %path.display(), %error, "artwork file could not be read; later failures are not logged");
    }
}

/// Joins a share-relative path onto the root, refusing anything that climbs out.
///
/// `ImagePath` comes from the database, so it is not ours to trust: a value
/// with `..` in it, or a part that names a drive or a root of its own, would
/// otherwise read outside the library. Each part has to be one plain name.
///
/// The check is on the stored path, not on where the file finally lives.
/// rekordbox opens the joined path as it is, and an earlier version here that
/// canonicalised both sides refused every sleeve when the share's `Artwork`
/// folder was a link to another disk, or when the volume had no final path
/// the system would give (some RAM, network and virtual drives on Windows) —
/// while the waveforms and the LINK server, which join the same way rekordbox
/// does, still worked (#271).
pub(crate) fn resolve_under(root: &Path, relative: &str) -> Option<PathBuf> {
    let mut out = root.to_path_buf();
    for part in relative.split(['/', '\\']) {
        match part {
            "" | "." => {}
            _ if plain_part(part, cfg!(windows)) => out.push(part),
            _ => return None,
        }
    }
    Some(out)
}

/// Whether one part of a stored path (already split on `/` and `\`) is a
/// plain name that `push` will add below the root, rather than `..`, a drive
/// or a root of its own.
///
/// `windows` is a parameter, not a `cfg`, so the Windows rules are tested on
/// every platform. On Windows a `:` is refused anywhere in a part: it is how
/// a drive (`C:`, `C:x`) or an alternate data stream (`a.jpg:hidden`) is
/// named, and no name rekordbox writes holds one. A part made only of dots
/// and spaces is refused too, as Windows trims trailing dots and spaces from
/// a name and could leave `..`.
fn plain_part(part: &str, windows: bool) -> bool {
    if part.is_empty() || part == "." || part == ".." {
        return false;
    }
    if windows && (part.contains(':') || part.trim_end_matches(['.', ' ']).is_empty()) {
        return false;
    }
    let mut components = Path::new(part).components();
    matches!((components.next(), components.next()), (Some(Component::Normal(_)), None))
}

fn content_type(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("png") => "image/png",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        // rekordbox writes .jpg for everything else it caches.
        _ => "image/jpeg",
    }
}

/// Answers one request and hands the response to `respond`, whatever happens.
///
/// The responder is the whole reason this is a function rather than a closure
/// in `lib.rs`: `wry` gives the asynchronous scheme handler one, and a request
/// that never gets a response is a webview waiting for ever — an image that
/// never appears, a track that never starts. So a panic inside `handle`
/// answers 500 rather than escaping, and the panic is logged rather than lost.
pub fn serve<R>(state: &Arc<AppState>, request: &Request<Vec<u8>>, respond: R)
where
    R: FnOnce(Response<Vec<u8>>),
{
    serve_with(|| handle(state, request), respond);
}

/// The guard itself, with the answer as a closure so a test can make it panic.
fn serve_with<A, R>(answer: A, respond: R)
where
    A: FnOnce() -> Response<Vec<u8>>,
    R: FnOnce(Response<Vec<u8>>),
{
    let answered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(answer));
    respond(answered.unwrap_or_else(|_| {
        tracing::error!("the rbl:// handler panicked");
        status(StatusCode::INTERNAL_SERVER_ERROR)
    }));
}

fn status(code: StatusCode) -> Response<Vec<u8>> {
    Response::builder()
        .status(code)
        .body(Vec::new())
        .unwrap_or_else(|_| Response::new(Vec::new()))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    /// Counts how often the responder was called, which is the thing `wry`
    /// cares about: twice is a panic inside the webview, never is a request
    /// that hangs for ever.
    fn responses_of<A>(answer: A) -> Vec<Response<Vec<u8>>>
    where
        A: FnOnce() -> Response<Vec<u8>>,
    {
        let mut out = Vec::new();
        serve_with(answer, |response| out.push(response));
        out
    }

    #[test]
    fn an_answer_reaches_the_responder_once() {
        let out = responses_of(|| status(StatusCode::OK));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].status(), StatusCode::OK);
    }

    #[test]
    fn a_panicking_answer_becomes_a_500_rather_than_a_request_that_never_returns() {
        // The whole point of the guard: `wry` hands the asynchronous handler a
        // responder, and an image whose request is never answered is a webview
        // waiting for ever.
        let out = responses_of(|| panic!("the analysis file was truncated"));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[test]
    fn a_request_before_the_library_is_loaded_is_answered_too() {
        // `serve` on the real handler, off the main thread in production: a
        // request that arrives during the load must come back, not hang.
        let state = Arc::new(AppState::new());
        let request = Request::builder()
            .uri("rbl://localhost/artwork/12345")
            .body(Vec::new())
            .unwrap();
        let mut out = Vec::new();
        serve(&state, &request, |response| out.push(response));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[test]
    fn an_encoded_id_is_decoded_and_a_malformed_one_refused() {
        assert_eq!(percent_decoded("file%3AG%3A%5CContents%5Ca%20b.mp3").as_deref(), Some("file:G:\\Contents\\a b.mp3"));
        assert_eq!(percent_decoded("12345").as_deref(), Some("12345"));
        assert_eq!(percent_decoded("caf%C3%A9").as_deref(), Some("café"));
        for bad in ["%", "%4", "%zz", "%FF"] {
            assert_eq!(percent_decoded(bad), None, "{bad}");
        }
        let state = Arc::new(AppState::new());
        let request = Request::builder().uri("rbl://localhost/artwork/file%3A%zz").body(Vec::new()).unwrap();
        assert_eq!(handle(&state, &request).status(), StatusCode::BAD_REQUEST);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_on_a_stick_does_not_serve_the_file_it_points_to() {
        // A stick is not the user's own data: an artwork path its library
        // names may be a link to any file, which must not reach the page.
        let dir = tempfile::tempdir().unwrap();
        let (stick, secret) = (dir.path().join("STICK"), dir.path().join("id_rsa"));
        std::fs::create_dir_all(stick.join("PIONEER/Artwork/00001")).unwrap();
        std::fs::write(&secret, b"secret").unwrap();
        std::fs::write(stick.join("PIONEER/Artwork/00001/a1.jpg"), b"jpeg").unwrap();
        std::os::unix::fs::symlink(&secret, stick.join("PIONEER/Artwork/00001/a2.jpg")).unwrap();

        let state = Arc::new(AppState::new());
        let asset = |artwork: &str| crate::device_library::DeviceAssets { mount: stick.clone(), audio: String::new(), analysis: String::new(), artwork: artwork.into(), library: None };
        state.remember_device_assets(&stick, [
            ("file:plain".to_string(), asset("/PIONEER/Artwork/00001/a1.jpg")),
            ("file:linked".to_string(), asset("/PIONEER/Artwork/00001/a2.jpg")),
        ]);
        let get = |id: &str| handle(&state, &Request::builder().uri(format!("rbl://localhost/artwork/{id}")).body(Vec::new()).unwrap());

        let plain = get("file%3Aplain");
        assert_eq!((plain.status(), plain.body().as_slice()), (StatusCode::OK, b"jpeg".as_slice()));
        let linked = get("file%3Alinked");
        assert_eq!(linked.status(), StatusCode::NOT_FOUND);
        assert_eq!(linked.body().len(), 0);
    }

    #[test]
    fn a_request_that_is_not_for_artwork_is_refused() {
        let state = Arc::new(AppState::new());
        for uri in ["rbl://localhost/etc/passwd", "rbl://etc/passwd", "rbl://localhost/"] {
            let request = Request::builder().uri(uri).body(Vec::new()).unwrap();
            let mut out = Vec::new();
            serve(&state, &request, |response| out.push(response));
            assert_eq!(out[0].status(), StatusCode::NOT_FOUND, "{uri}");
        }
    }

    #[test]
    fn the_track_id_is_read_from_the_path_whatever_the_host() {
        // macOS and Linux ask for `rbl://localhost/artwork/7`; Windows asks
        // for `http://rbl.localhost/artwork/7`, which `wry` hands over as
        // the same `rbl://localhost/artwork/7`.
        assert_eq!(artwork_id("/artwork/7"), Some("7"));
        assert_eq!(artwork_id("/artwork/7/anything"), Some("7"));
        assert_eq!(artwork_id("/artwork/"), Some(""));
        assert_eq!(artwork_id("/artwork"), Some(""));
        assert_eq!(artwork_id("/7"), None);
        assert_eq!(artwork_id("/"), None);
    }

    #[test]
    fn a_relative_path_resolves_under_the_root() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("PIONEER/Artwork/abc");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("artwork.jpg"), b"x").unwrap();

        let got = resolve_under(dir.path(), "/PIONEER/Artwork/abc/artwork.jpg");
        assert!(got.is_some());
        assert!(got.unwrap().ends_with("artwork.jpg"));
    }

    #[test]
    fn a_path_that_climbs_out_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("share")).unwrap();
        for attempt in [
            "../../../etc/passwd",
            "/PIONEER/../../etc/passwd",
            "..\\..\\Windows\\System32",
        ] {
            assert!(resolve_under(&dir.path().join("share"), attempt).is_none(), "{attempt}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_artwork_folder_linked_to_another_disk_is_still_read() {
        // A share whose `Artwork` folder was moved to a bigger disk and left
        // behind as a link: rekordbox opens the joined path as it is and
        // shows the sleeve, so this must too (#271).
        let dir = tempfile::tempdir().unwrap();
        let share = dir.path().join("share");
        let elsewhere = dir.path().join("other-disk/Artwork");
        std::fs::create_dir_all(share.join("PIONEER")).unwrap();
        std::fs::create_dir_all(elsewhere.join("abc/uuid")).unwrap();
        std::fs::write(elsewhere.join("abc/uuid/artwork.jpg"), b"jpeg").unwrap();
        std::os::unix::fs::symlink(&elsewhere, share.join("PIONEER/Artwork")).unwrap();

        let got = resolve_under(&share, "/PIONEER/Artwork/abc/uuid/artwork.jpg").unwrap();
        assert_eq!(got, share.join("PIONEER/Artwork/abc/uuid/artwork.jpg"));
        assert_eq!(std::fs::read(got).unwrap(), b"jpeg");
    }

    #[test]
    fn the_path_is_joined_without_asking_the_volume_for_its_final_path() {
        // Some volumes cannot say where a file finally lives (Windows RAM,
        // network and virtual drives), and asking refused every sleeve on
        // them. The stored path is checked on its own parts instead.
        let root = Path::new("/no/such/volume/share");
        assert_eq!(
            resolve_under(root, "/PIONEER/Artwork/00a/uuid/artwork.jpg"),
            Some(root.join("PIONEER").join("Artwork").join("00a").join("uuid").join("artwork.jpg")),
        );
        assert_eq!(
            resolve_under(root, "\\PIONEER\\Artwork\\00a\\uuid\\artwork.jpg"),
            Some(root.join("PIONEER").join("Artwork").join("00a").join("uuid").join("artwork.jpg")),
        );
    }

    #[test]
    fn a_part_that_names_a_drive_or_root_is_refused_on_windows() {
        // Pure checks, so they run on every platform's CI, not only Windows.
        for part in ["C:", "D:secret.jpg", "a1.jpg:hidden", "..", ".", "...", ". .", ".. ", ""] {
            assert!(!plain_part(part, true), "{part:?}");
        }
        for part in ["PIONEER", "Artwork", "a1.jpg", "artwork.jpg", "00a", ".hidden", "a.b.c"] {
            assert!(plain_part(part, true), "{part:?}");
        }
        assert!(!plain_part("a:b", true));
        // Even without the extra Windows rules, the native path parser on
        // Windows still recognizes a drive prefix; Unix treats ':' as ordinary.
        assert_eq!(plain_part("a:b", false), !cfg!(windows));
        assert!(!plain_part("..", false));
        assert!(!plain_part("/abs", false));
    }

    #[test]
    fn a_stored_path_that_names_a_drive_root_or_share_is_refused() {
        // Split on both separators, so a UNC or rooted spelling becomes plain
        // parts under the root; a drive or `..` anywhere refuses the path.
        let root = Path::new("/share");
        for attempt in ["/PIONEER/../../x.jpg", "..\\..\\x.jpg"] {
            assert!(resolve_under(root, attempt).is_none(), "{attempt}");
        }
        assert_eq!(resolve_under(root, "\\\\server\\share\\a.jpg"), Some(root.join("server").join("share").join("a.jpg")));
        assert_eq!(resolve_under(root, "/abs/a.jpg"), Some(root.join("abs").join("a.jpg")));
        if cfg!(windows) {
            for attempt in ["/PIONEER/C:/Windows/win.ini", "C:\\x", "D:\\secret.jpg", "/PIONEER/D:"] {
                assert!(resolve_under(root, attempt).is_none(), "{attempt}");
            }
        }
    }

    #[test]
    fn webp_artwork_has_a_bounded_transparent_png_preview_for_legacy_webkit() {
        use image::{ImageFormat, Rgba, RgbaImage};
        let mut encoded = std::io::Cursor::new(Vec::new());
        let pixels = RgbaImage::from_pixel(2, 3, Rgba([12, 34, 56, 128]));
        pixels.write_to(&mut encoded, ImageFormat::WebP).unwrap();
        let bytes = encoded.into_inner();
        let png = webp_preview(&bytes).unwrap();
        assert_eq!(image::load_from_memory_with_format(&png, ImageFormat::Png).unwrap().to_rgba8(), pixels);
        let cached = image_response(bytes.clone());
        let live = artwork_response(bytes, "image/jpeg", "max-age=31536000, immutable");
        assert_eq!(cached.headers()["Cache-Control"], "no-store");
        assert_eq!(live.headers()["Cache-Control"], "max-age=31536000, immutable");
        assert_eq!(cached.body(), live.body());
        assert_eq!(cached.headers()["Content-Type"], live.headers()["Content-Type"]);
        assert!(webp_preview(b"RIFF....WEBP").is_none());
        let mut wide = std::io::Cursor::new(Vec::new());
        RgbaImage::new(4097, 1).write_to(&mut wide, ImageFormat::WebP).unwrap();
        assert!(webp_preview(wide.get_ref()).is_none());
    }

    #[test]
    fn content_type_follows_the_extension() {
        assert_eq!(content_type(Path::new("a/b.png")), "image/png");
        assert_eq!(content_type(Path::new("a/b.PNG")), "image/png");
        assert_eq!(content_type(Path::new("a/b.jpg")), "image/jpeg");
        // rekordbox writes .jpg for everything else it caches.
        assert_eq!(content_type(Path::new("a/b")), "image/jpeg");
    }
}
