//! Tauri commands.
//!
//! Each is a thin adapter. Anything that touches the index runs on a blocking
//! thread via [`blocking`], which serves two rules at once: the async runtime
//! is never blocked, and a panic inside a command surfaces as an `AppError`
//! instead of taking the process down.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rbl_deck::{Band, Curve};
use rbl_index::Library;
use tauri::State;
use tauri_plugin_opener::OpenerExt;

use crate::link::LinkStatusDto;
use crate::dto::{
    cue_colour_css, AudioDeviceDto, AudioDevicesDto, CueDto, DeviceDto, DeviceExportDto, ExportReportDto,
    CreatedPlaylistDto, EditHistoryDto, FolderPlaylistDto, ImportReportDto, LibrarySummaryDto, LimiterDto, PhraseDto, RowDto, UnanalysedTrackDto, UnanalysedTracksDto,
    PlaylistTreeSnapshotDto, TreeNodeDto, ViewHandleDto, ViewSpecDto,
    BackupDto, CountedDto, DeviceSyncStateDto, DuplicateGroupDto, DuplicateTrackDto, DuplicatesDto,
    ExportProgressDto, FilterValuesDto, ItunesLibraryDto, MissingExportFileDto, MissingExportPlaylistDto, SmartConditionDto, SmartRuleDto, SyncDeviceReportDto, SyncPlaylistDto, SyncProgressDto, TagCategoryDto,
    XmlImportReportDto,
};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::state::{rows_to_dto, spec_from_wire, AppState, EditHistory, LibraryEdit};

/// Rows per request. The frontend asks a page at a time; this bound is what
/// keeps a response inside the 64 KB cap.
pub const MAX_ROWS: u32 = 128;

/// Beats returned for one track. A four-minute track at 128 BPM has about 500
/// and a three-hour mix around 23,000; this bounds the response without
/// truncating any real grid.
const MAX_BEATS: usize = 65_536;

/// Phrases returned for one track. The longest song structure in the reference
/// library has 457 [OBS] — a two-hour DJ mix — and every ordinary track is
/// under fifty, so this bounds the response without truncating a real one.
const MAX_PHRASES: usize = 512;

/// Runs `f` on a blocking thread and converts a panic there into an `AppError`.
pub(crate) async fn blocking<T, F>(name: &'static str, f: F) -> AppResult<T>
where
    F: FnOnce() -> AppResult<T> + Send + 'static,
    T: Send + 'static,
{
    // `run_command` catches an unwind inside the worker so the message names the
    // command; the JoinError arm is the backstop if the thread dies some other way.
    match tauri::async_runtime::spawn_blocking(move || {
        crate::error::run_command(name, std::panic::AssertUnwindSafe(f))
    })
    .await
    {
        Ok(result) => result,
        Err(e) => {
            tracing::error!(command = name, error = %e, "command panicked");
            Err(AppError::internal(format!("{name} panicked: {e}")))
        }
    }
}

#[tauri::command]
pub async fn library_summary(state: State<'_, Arc<AppState>>) -> AppResult<LibrarySummaryDto> {
    let library = state.library()?;
    let (read_only, db_version, load_ms, _generation) = state.summary();
    let is_real_install = state.location()?.is_real_install;
    blocking("library_summary", move || {
        // The UI refreshes this while open; startup's process state is stale
        // as soon as rekordbox launches or exits. Fixtures keep their own gate.
        let read_only = if is_real_install {
            rbl_db::is_rekordbox_running() && !rbl_db::unsafe_writes_enabled()
        } else {
            read_only
        };
        Ok(LibrarySummaryDto {
            track_count: u32::try_from(library.len()).unwrap_or(u32::MAX),
            playlist_count: u32::try_from(library.playlists().len()).unwrap_or(u32::MAX),
            read_only,
            db_version,
            load_ms,
        })
    })
    .await
}

/// Removes the rekordbox-running write gate for this process. This deliberately
/// requires both an environment opt-in and an explicit gesture in the UI.
#[tauri::command]
pub fn disable_read_only() -> AppResult<()> {
    if rbl_db::enable_unsafe_writes() {
        Ok(())
    } else {
        Err(AppError::internal(format!(
            "Set {} before launching rbxport to enable this override.",
            rbl_db::UNSAFE_WRITES_ENV
        )))
    }
}

#[tauri::command]
pub async fn playlist_tree(state: State<'_, Arc<AppState>>) -> AppResult<Vec<TreeNodeDto>> {
    let library = state.library()?;
    blocking("playlist_tree", move || Ok(build_tree(&library))).await
}

#[tauri::command]
pub async fn playlist_tree_snapshot(state: State<'_, Arc<AppState>>) -> AppResult<PlaylistTreeSnapshotDto> {
    let (library, context) = state.playlist_tree_snapshot()?;
    blocking("playlist_tree_snapshot", move || Ok(PlaylistTreeSnapshotDto { nodes: build_tree(&library), context })).await
}

fn build_tree(library: &Library) -> Vec<TreeNodeDto> {
    let playlists = library.playlists();
    let histories = library.histories();
    let mut nodes = vec![
        TreeNodeDto {
            id: "all".into(),
            name: "All Tracks".into(),
            kind: "allTracks",
            depth: 0,
            expanded: None,
            child_count: Some(u32::try_from(library.len()).unwrap_or(u32::MAX)),
        },
        TreeNodeDto {
            id: "playlists".into(),
            name: "Playlists".into(),
            kind: "collection",
            depth: 0,
            expanded: Some(true),
            child_count: Some(u32::try_from(playlists.len()).unwrap_or(u32::MAX)),
        },
    ];

    push_lists(&mut nodes, &playlists, ListStyle::PLAYLISTS, 2);

    // Histories only when there are some: an empty section is a heading that
    // leads nowhere, and the rail already dims what has nothing in it.
    if !histories.is_empty() {
        nodes.push(TreeNodeDto {
            id: "histories".into(),
            name: "Histories".into(),
            kind: "histories",
            depth: 0,
            // Open, with the years under it open and the months closed: the
            // rail shows one section at a time, so the sessions — 187 of them
            // in the reference library — open over nothing else.
            expanded: Some(true),
            child_count: Some(u32::try_from(histories.len()).unwrap_or(u32::MAX)),
        });
        // A year folder and a session are both "history": they are one
        // section, and what tells them apart in the tree is whether anything
        // sits under them.
        push_lists(&mut nodes, &histories, ListStyle::HISTORIES, 2);
    }
    nodes
}

/// What to call a list with children, and one without, and how to order them.
#[derive(Debug, Clone, Copy)]
struct ListStyle {
    folder: &'static str,
    leaf: &'static str,
    /// An intelligent playlist: a rule rather than a membership. Histories
    /// have none, so theirs is the leaf.
    smart: &'static str,
    /// Filed by date rather than by hand: folders are a year and a month,
    /// which rekordbox shows in calendar order under their month's name, not
    /// in the order they were made. Sessions keep their `Seq`, which is the
    /// order they were played in.
    calendar: bool,
}

impl ListStyle {
    const PLAYLISTS: Self =
        Self { folder: "folder", leaf: "playlist", smart: "smartPlaylist", calendar: false };
    const HISTORIES: Self =
        Self { folder: "history", leaf: "history", smart: "history", calendar: true };
}

/// A month folder's name as rekordbox shows it: `djmdHistory` stores the
/// month as its number.
pub(crate) fn month_name(number: &str) -> Option<&'static str> {
    const MONTHS: [&str; 12] = [
        "January", "February", "March", "April", "May", "June",
        "July", "August", "September", "October", "November", "December",
    ];
    let month = number.parse::<usize>().ok()?;
    MONTHS.get(month.checked_sub(1)?).copied()
}

/// Flattens one list tree onto `nodes`, depth-first, in `Seq` order — or, for
/// a calendar, with the year and month folders in date order.
///
/// `open_to` is the depth below which branches arrive expanded: the tree opens
/// on the playlists and on the years, and closed on the months.
fn push_lists(
    nodes: &mut Vec<TreeNodeDto>,
    lists: &rbl_index::Playlists,
    style: ListStyle,
    open_to: u32,
) {
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); lists.len()];
    let mut roots: Vec<usize> = Vec::new();
    for index in 0..lists.len() {
        match lists.parent.get(index).copied() {
            Some(parent) if parent != rbl_index::NO_ID && (parent as usize) < lists.len() => {
                if let Some(bucket) = children.get_mut(parent as usize) {
                    bucket.push(index);
                }
            }
            _ => roots.push(index),
        }
    }
    if style.calendar {
        // A year is "2026" and a month "9": the number is the date. A folder
        // named anything else sorts after the dated ones, in `Seq` order.
        let by_date = |index: &usize| -> (u64, u32) {
            if lists.is_folder(*index) {
                (lists.name(*index).parse::<u64>().unwrap_or(u64::MAX), 0)
            } else {
                (u64::MAX, lists.seq.get(*index).copied().unwrap_or(u32::MAX))
            }
        };
        roots.sort_by_key(by_date);
        for bucket in &mut children {
            bucket.sort_by_key(by_date);
        }
    }

    // Iterative, with a visited set: a corrupt parent cycle must not recurse
    // forever or blow the stack.
    let mut stack: Vec<(usize, u32)> = roots.iter().rev().map(|&i| (i, 1_u32)).collect();
    let mut visited = vec![false; lists.len()];
    while let Some((index, depth)) = stack.pop() {
        if visited.get(index).copied().unwrap_or(true) {
            continue;
        }
        if let Some(slot) = visited.get_mut(index) {
            *slot = true;
        }
        let under = children.get(index).map_or(0, Vec::len);
        let members = lists.members.get(index).map_or(0, Vec::len);
        // A folder by its attribute, or by what is under it: a history year
        // is a folder only in the second sense, an empty playlist folder only
        // in the first.
        let folder = lists.is_folder(index) || under > 0;
        let name = lists.name(index);
        // Depth 2 under the section's heading is the month, filed in a year.
        let name = match (style.calendar && folder && depth == 2, month_name(name)) {
            (true, Some(month)) => month.to_owned(),
            _ => name.to_owned(),
        };
        let smart = !folder && lists.is_smart(index);
        nodes.push(TreeNodeDto {
            id: lists.ids.get(index).copied().unwrap_or(0).to_string(),
            name,
            kind: if folder {
                style.folder
            } else if smart {
                style.smart
            } else {
                style.leaf
            },
            depth,
            expanded: if folder { Some(depth < open_to) } else { None },
            // An intelligent playlist's count is whatever its rule admits
            // today, which is not known until it is opened; the tree shows
            // none rather than evaluating every rule to draw itself.
            child_count: if smart {
                None
            } else {
                Some(u32::try_from(if folder { under } else { members }).unwrap_or(u32::MAX))
            },
        });
        if let Some(below) = children.get(index) {
            for &child in below.iter().rev() {
                stack.push((child, depth + 1));
            }
        }
    }
}

#[tauri::command]
pub async fn open_view(state: State<'_, Arc<AppState>>, spec: ViewSpecDto) -> AppResult<ViewHandleDto> {
    // A stick's own library is read from the stick, not from the index.
    if let crate::dto::TrackSourceDto::Device { path, format, playlist } = &spec.source {
        return crate::device_library::open_view(&state, path.clone(), format.clone(), playlist.clone(), &spec).await;
    }
    let library = state.library()?;
    // A folder is read from disk, not from the index, so it takes its own
    // path before the source is translated.
    if let crate::dto::TrackSourceDto::Folder { path } = &spec.source {
        return crate::explorer::open_folder(&state, path.clone(), &spec).await;
    }
    let parsed = spec_from_wire(&library, &spec);
    // Sorting and filtering happen here, so this is the one that must not run
    // on the async thread.
    let handle = Arc::clone(&state);
    blocking("open_view", move || {
        let (view_id, len, generation, totals) = handle.open_view_scoped(&parsed, spec.search_field)?;
        Ok(ViewHandleDto { view_id, len, gen: generation, totals: totals.map(crate::dto::ListTotalsDto::from) })
    })
    .await
}

#[tauri::command]
pub async fn fetch_rows(
    state: State<'_, Arc<AppState>>,
    view_id: u32,
    offset: u32,
    len: u32,
    extra_columns: Option<Vec<String>>,
) -> AppResult<Vec<RowDto>> {
    if len > MAX_ROWS {
        return Err(
            AppError::new(ErrorKind::Malformed, "Too many rows requested at once.")
                .with_detail(format!("len {len} exceeds the {MAX_ROWS}-row cap")),
        );
    }
    let extra_columns = extra_columns.unwrap_or_default();
    if let Some(device) = state.device_view(view_id) {
        return blocking("fetch_device_rows", move || {
            let mut rows = crate::device_library::fetch_rows(&device, offset, len)?;
            crate::system_dates::rows(&mut rows, &extra_columns);
            Ok(rows)
        }).await;
    }
    let library = state.library()?;
    let handle = Arc::clone(&state);
    if let Some(folder) = state.folder_view(view_id) {
        let mut rows = crate::explorer::fetch_rows(library, folder, offset, len).await?;
        if extra_columns.is_empty() {
            Ok(rows)
        } else {
            blocking("fetch_row_details", move || {
                enrich_rows(&handle, &mut rows, &extra_columns)?;
                crate::system_dates::rows(&mut rows, &extra_columns);
                Ok(rows)
            }).await
        }
    } else {
        let view = state.view(view_id)?;
        blocking("fetch_rows", move || {
            let offset = offset as usize;
            let window = view.window(offset, len as usize);
            let mut rows = rows_to_dto(&library, window, offset);
            for (position, row) in rows.iter_mut().enumerate() {
                row.track_no = view.track_no_at(offset.saturating_add(position));
            }
            if !extra_columns.is_empty() { enrich_rows(&handle, &mut rows, &extra_columns)?; }
            crate::system_dates::rows(&mut rows, &extra_columns);
            Ok(rows)
        })
        .await
    }
}

/// Adds only requested browser fields, keeping ordinary row pages small.
fn enrich_rows(state: &AppState, rows: &mut [RowDto], columns: &[String]) -> AppResult<()> {
    const FIELDS: &[&str] = &[
        "size", "discNo", "albumArtist", "composer", "lyricist", "fileType", "year",
        "mixName", "remixer", "originalArtist", "sampleRate", "bitrate", "bitDepth",
        "location", "dateCreated", "publishTrackInfo", "message", "color",
        "djPlayCount", "myTag", "trackNumber", "cloud",
    ];
    let wanted: Vec<&str> = columns.iter().map(String::as_str).filter(|column| FIELDS.contains(column)).collect();
    if !wanted.is_empty() {
        enrich_from_db(state, rows, &wanted)?;
    }
    if columns.iter().any(|column| column == "fileCreated") {
        enrich_file_created(state, rows)?;
    }
    Ok(())
}

/// The file system's creation time of each row's file, in seconds since the
/// Unix epoch, or null where it cannot be read (#308). Read from the files on
/// this page only, unless a sort by the column has already read them all.
fn enrich_file_created(state: &AppState, rows: &mut [RowDto]) -> AppResult<()> {
    let library = state.library()?;
    for row in rows {
        let created = match rbl_index::folder::loose_path(&row.id) {
            Some(path) => rbl_index::file_time::created_secs(path),
            None => library.row_of(&row.id).and_then(|index| library.file_created(index)),
        };
        row.extra.get_or_insert_with(Default::default).insert("fileCreated".to_owned(), serde_json::json!(created));
    }
    Ok(())
}

/// The requested fields the library database holds.
fn enrich_from_db(state: &AppState, rows: &mut [RowDto], wanted: &[&str]) -> AppResult<()> {
    use serde_json::{json, Value};
    state.read_db(|db| {
        // The location rekordbox shows: the stored path through the drive
        // substitution, or this machine's own cloud-shared track's local copy.
        let track_paths = wanted.contains(&"location").then(|| db.track_paths());
        for row in rows {
            if row.id.starts_with("file:") { continue; }
            let Some(details) = rbl_db::details::browser_details(db.connection(), &row.id)? else { continue };
            let cloud = details.path.starts_with("/contents_");
            let location = match &track_paths {
                Some(paths) => db.stored_path(&row.id)?.map_or_else(|| details.path.clone(), |stored| paths.location(&stored)),
                None => String::new(),
            };
            let mut values = serde_json::Map::new();
            for &column in wanted {
                let value: Value = match column {
                    "size" => json!(details.file_size),
                    "discNo" => json!(details.disc_number),
                    "albumArtist" => json!(details.album_artist),
                    "composer" => json!(details.composer),
                    "lyricist" => json!(details.lyricist),
                    "fileType" => json!(details.file_type),
                    "year" => json!(details.year),
                    "mixName" => json!(details.mix_name),
                    "remixer" => json!(details.remixer),
                    "originalArtist" => json!(details.original_artist),
                    "sampleRate" => json!(details.sample_rate),
                    "bitrate" => json!(details.bitrate),
                    "bitDepth" => json!(details.bit_depth),
                    "location" => json!(location),
                    "dateCreated" => json!(details.date_created),
                    "publishTrackInfo" => json!(details.publish),
                    "message" => json!(details.message),
                    "color" => json!(details.color.parse::<u8>().unwrap_or(0)),
                    "djPlayCount" => json!(details.play_count),
                    "myTag" => json!(rbl_db::details::my_tag_names(db.connection(), &row.id).join(", ")),
                    "trackNumber" => json!(details.track_number),
                    "cloud" => json!(cloud),
                    _ => continue,
                };
                values.insert(column.to_owned(), value);
            }
            row.extra = Some(values);
        }
        Ok(())
    }).map_err(write_error)
}

#[tauri::command]
pub async fn view_ids_in_range(
    state: State<'_, Arc<AppState>>,
    view_id: u32,
    from: u32,
    to: u32,
) -> AppResult<Vec<String>> {
    if let Some(device) = state.device_view(view_id) {
        return Ok(crate::device_library::ids_in_range(&device, from, to));
    }
    let library = state.library()?;
    if let Some(folder) = state.folder_view(view_id) {
        return crate::explorer::ids_in_range(library, folder, from, to).await;
    }
    let view = state.view(view_id)?;
    blocking("view_ids_in_range", move || {
        Ok(library
            .ids_in_range(&view, from as usize, to as usize)
            .into_iter()
            .map(|id| id.to_string())
            .collect())
    })
    .await
}

/// Waveform bytes for a track, as raw bytes rather than JSON.
///
/// A colour waveform is a few kilobytes of numbers; sending it as a JSON array
/// would be several times larger and cost a parse on the UI thread. `tauri`
/// hands `Vec<u8>` to the webview as a binary response.
///
/// Returns an empty vector when the track has no analysis, which the UI draws
/// as a blank preview rather than an error.
#[tauri::command]
/// Waveform bytes for a track, as raw bytes rather than a JSON number array.
///
/// `from` and `len` window the tag, counted in entries. Absent means the whole
/// thing, which is only safe for the small tags: `PWV7` is 158 KB on a
/// five-minute track, far past the 64 KB response cap, so the detail view asks
/// for the span it is about to draw.
pub async fn track_waveform(
    state: State<'_, Arc<AppState>>,
    track_id: String,
    kind: String,
    from: Option<u32>,
    len: Option<u32>,
) -> AppResult<tauri::ipc::Response> {
    // A stick's own track, from the Devices tree: its analysis is on the
    // stick, not in the library (#319).
    if let Some(assets) = state.device_assets(&track_id) {
        return blocking("track_waveform", move || Ok(device_waveform_of(&assets, &kind, from, len)))
            .await
            .map(tauri::ipc::Response::new);
    }
    let library = match state.library() {
        Ok(library) => library,
        Err(error) => return crate::screen_cache::cached_waveform(&track_id, &kind)
            .map(tauri::ipc::Response::new)
            .ok_or(error),
    };
    let share = state.share_root();
    let state = Arc::clone(&state);
    blocking("track_waveform", move || {
        // A track an analysis is drawing for a deck: the waveform so far.
        if let Some(drawing) = state.drawing(&track_id) {
            return Ok(drawing_bytes(&drawing, &kind, from, len));
        }
        waveform_bytes(&state, &library, &share, &track_id, &kind, from, len)
    })
        .await
        .map(tauri::ipc::Response::new)
}

pub(crate) fn waveform_bytes(
    state: &AppState,
    library: &Library,
    share: &std::path::Path,
    track_id: &str,
    kind: &str,
    from: Option<u32>,
    len: Option<u32>,
) -> AppResult<Vec<u8>> {
    let Ok(numeric) = track_id.parse::<u64>() else {
        return Err(AppError::new(ErrorKind::Malformed, "That track id is not valid.")
            .with_detail(format!("track_id {track_id:?}")));
    };
    // Through the id map, not a scan. `ids` is 38,681 long and a screenful
    // of rows asks once each, which is the reason `artwork_path_of` was
    // given the map in the first place; this call was still walking the
    // whole column for every row a scroll went past.
    let Some(row) = library.row_of_id(numeric).map(|row| row as usize) else {
        return Ok(Vec::new());
    };
    let analysis_path = state.analysis_path_of(library, row, track_id);
    if analysis_path.is_empty() {
        return Ok(Vec::new());
    }

    // A path that escapes the share root has no waveform to show.
    let Ok(dat) = rbl_anlz::resolve(share, &analysis_path) else {
        return Ok(Vec::new());
    };
    Ok(waveform_of(&dat, kind, from, len))
}

/// Which file beside the `.DAT` holds a kind of waveform, under which tag,
/// and how many bytes a column takes.
fn waveform_layout(kind: &str) -> (Option<&'static str>, [u8; 4], usize) {
    // The stored path names the .DAT; the colour waveforms live in the
    // .EXT sibling and the three-band ones in .2EX.
    // rekordbox 7 draws the three-band waveforms, and every one of the
    // first 300 tracks checked in the reference library has them. `PWV6`
    // is the 1,200-column overview and `PWV7` the full-resolution detail,
    // both three bytes per column: low, mid, high.
    match kind {
        "bands" => (Some("2EX"), *b"PWV6", 3),
        "bandsDetail" => (Some("2EX"), *b"PWV7", 3),
        // The RGB palette's pair, six and two bytes a column.
        "colourDetail" | "detail" => (Some("EXT"), *b"PWV5", 2),
        "colour" | "color" => (Some("EXT"), *b"PWV4", 6),
        // The BLUE palette's pair, one byte a column.
        "monoDetail" => (Some("EXT"), *b"PWV3", 1),
        _ => (None, *b"PWAV", 1),
    }
}

/// One kind of waveform from a drawing, windowed: the bytes the finished
/// analysis files will hold under the same tag, for what has been decoded.
pub(crate) fn drawing_bytes(waveform: &rbl_analysis::waveform::Waveform, kind: &str, from: Option<u32>, len: Option<u32>) -> Vec<u8> {
    let (_, tag, stride) = waveform_layout(kind);
    let columns: Vec<rbl_anlz::BandColumn> = waveform
        .columns
        .iter()
        .map(|c| rbl_anlz::BandColumn { low: c.low, mid: c.mid, high: c.high, peak: c.peak })
        .collect();
    let whole = match &tag {
        // As `author_with_overview` writes the measured overview.
        b"PWV6" => waveform.overview.iter().flatten().map(|v| (*v).min(127)).collect(),
        b"PWV7" => rbl_anlz::encode::pwv7(&columns),
        b"PWV5" => rbl_anlz::encode::pwv5(&columns),
        b"PWV4" => rbl_anlz::encode::pwv4(&columns),
        b"PWV3" => rbl_anlz::encode::pwv3(&columns),
        _ => rbl_anlz::encode::pwav(&columns),
    };
    window_of(&whole, stride, from, len)
}

/// One kind of waveform from the analysis files beside `dat`, windowed.
/// Empty when the file or the tag is not there.
pub(crate) fn waveform_of(dat: &std::path::Path, kind: &str, from: Option<u32>, len: Option<u32>) -> Vec<u8> {
    let (sibling, tag, stride) = waveform_layout(kind);
    let file = sibling.map_or_else(|| dat.to_path_buf(), |ext| rbl_anlz::sibling(dat, ext));

    waveform_file(&file, tag, stride, from, len)
}

pub(crate) fn device_waveform_of(assets: &crate::device_library::DeviceAssets, kind: &str, from: Option<u32>, len: Option<u32>) -> Vec<u8> {
    let (extension, tag, stride) = waveform_layout(kind);
    assets.waveform_file(extension).map(|file| waveform_file(&file, tag, stride, from, len)).unwrap_or_default()
}

fn waveform_file(file: &std::path::Path, tag: [u8; 4], stride: usize, from: Option<u32>, len: Option<u32>) -> Vec<u8> {
    let Ok(anlz) = rbl_anlz::Anlz::read(file) else {
        // Analysis missing on disk: draw nothing rather than fail the view.
        return Vec::new();
    };
    let whole = anlz.waveform(&tag).map(|(_, data)| data).unwrap_or_default();
    window_of(whole, stride, from, len)
}

/// Where a track's analysis `.DAT` is, or `None` when it has none: on the
/// stick for a stick's own track in the Devices tree (#319), otherwise the
/// library's under its share root. Only the path; nothing is read here.
fn analysis_dat(state: &AppState, track: &str) -> AppResult<Option<std::path::PathBuf>> {
    if let Some(assets) = state.device_assets(track) {
        return Ok(assets.analysis_dat());
    }
    let library = state.library()?;
    let Some(row) = library.row_of(track) else { return Ok(None) };
    let relative = state.analysis_path_of(&library, row as usize, track);
    // Either slash: `read_beat_grid` took a leading backslash too, and on
    // Windows a path that keeps one would replace the share root.
    Ok((!relative.is_empty()).then(|| state.share_root().join(relative.trim_start_matches(['/', '\\']))))
}

/// A short, true stereo PCM waveform window. The response is decimated to
/// per-channel min/max pairs, which preserves attacks at display resolution
/// the way a DAW waveform view does without creating another analysis file.
#[tauri::command]
pub async fn track_pcm_waveform(
    state: State<'_, Arc<AppState>>,
    track_id: String,
    from_ms: f64,
    to_ms: f64,
    columns: u32,
) -> AppResult<tauri::ipc::Response> {
    // The deck's streamer gives us the same frame-accurate seek path that
    // playback uses, without sharing or disturbing the live deck decoder.
    const RATE: u32 = 44_100;
    let library = state.library()?;
    // Eight bytes per point stays below Tauri's 64 KB IPC response cap while
    // still leaving thousands of peak buckets in the closest view, even after
    // its two-second guard on both sides.
    let columns = columns.clamp(1, 7_500) as usize;
    let from_ms = from_ms.max(0.0);
    let to_ms = to_ms.max(from_ms);
    let state = Arc::clone(&state);
    blocking("track_pcm_waveform", move || {
        let Some(path) = library.current_audio_path_of(&track_id) else {
            return Ok(Vec::new());
        };
        let path = crate::device_library::openable(&state, &track_id, path);
        if !path.is_file() || to_ms <= from_ms {
            return Ok(Vec::new());
        }
        let mut stream = rbl_deck::decode::Streamer::open(&path, RATE)
            .map_err(|e| AppError::new(ErrorKind::Malformed, "That file could not be decoded.").with_detail(e.to_string()))?;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a waveform span in frames, already clamped non-negative")]
        let first = (from_ms * f64::from(RATE) / 1000.0).round().max(0.0) as u64;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a waveform span in frames, already clamped non-negative")]
        let frames = ((to_ms - from_ms) * f64::from(RATE) / 1000.0).ceil().max(1.0) as usize;
        stream.seek(first).map_err(|e| AppError::new(ErrorKind::Malformed, "That file could not be decoded.").with_detail(e.to_string()))?;
        crate::pcm_window::peaks(frames, columns, |pcm| stream.fill(pcm))
            .map_err(|e| AppError::new(ErrorKind::Malformed, "That file could not be decoded.").with_detail(e.to_string()))
    }).await.map(tauri::ipc::Response::new)
}

/// The requested span of a waveform tag, clamped to what is there.
///
/// Entries rather than bytes, so a caller never has to know a tag's stride,
/// and so a window can never land mid-entry and shear the bands apart.
fn window_of(data: &[u8], stride: usize, from: Option<u32>, len: Option<u32>) -> Vec<u8> {
    let stride = stride.max(1);
    let entries = data.len() / stride;
    let first = from.map_or(0, |f| f as usize).min(entries);
    let count = len.map_or(entries - first, |l| (l as usize).min(entries - first));
    data.get(first * stride..(first + count) * stride).unwrap_or(&[]).to_vec()
}

// ---------------------------------------------------------------- editing

/// What an edit changed, and therefore how much has to be re-read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Touched {
    /// Only the playlist tree. Re-reading it costs 24 ms against 233 ms for
    /// the whole library, and it is by far the most common kind of edit.
    Playlists,
    /// A track column changed, so the ranks and the search arena are stale.
    Tracks,
    /// Only the Tag List.
    TagList,
    /// Existing tracks: rating, colour, comment, or play count.
    Metadata(Vec<String>),
    /// History membership, optionally with play counts to refresh.
    Histories(Vec<String>),
    /// One track's cues, re-read on their own as a cue edit does (#504).
    Cues(String),
}

impl Touched {
    /// The event that tells the window. A Tag List edit leaves every other
    /// view as it was, so it has its own rather than `library:changed`,
    /// which makes every open list fetch its rows again.
    pub(crate) fn event(&self) -> &'static str {
        if matches!(self, Self::TagList) { "tag-list:changed" } else { "library:changed" }
    }
}

/// Commits an edit and refreshes the affected index on the same connection.
pub(crate) async fn edit<R: tauri::Runtime, F>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    name: &'static str,
    touched: Touched,
    action: F,
) -> AppResult<u32>
where
    F: FnOnce(&mut rbl_db::write::Writer) -> Result<(), rbl_db::DbError> + Send + 'static,
{
    let state = Arc::clone(&state);
    let event = touched.event();
    let (generation, history) = blocking(name, move || {
        let _gate = state.edit_gate.lock();
        let generation = state.write_history_then(action, |db, ()| refresh_after_edit(&state, db, touched)).map_err(write_error)?;
        // Any non-recorded edit after an undo starts a new branch.
        let mut history = state.edit_history.lock();
        history.clear_redo();
        Ok((generation, history_dto(generation, &history)))
    }).await?;
    let _ = tauri::Emitter::emit(&app, event, generation);
    let _ = tauri::Emitter::emit(&app, "edit-history:changed", history);
    Ok(generation)
}

/// Commits an edit that must never be traversed by undo and invalidates all
/// older tokens that could refer to rows the edit permanently removes.
pub(crate) async fn permanent_edit<R: tauri::Runtime, F>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    name: &'static str,
    touched: Touched,
    action: F,
) -> AppResult<u32>
where
    F: FnOnce(&mut rbl_db::write::Writer) -> Result<(), rbl_db::DbError> + Send + 'static,
{
    let state = Arc::clone(&state);
    let event = touched.event();
    let (generation, history) = blocking(name, move || {
        let _gate = state.edit_gate.lock();
        let generation = state.write_history_then(action, |db, ()| refresh_after_edit(&state, db, touched))
            .map_err(write_error)?;
        let mut history = state.edit_history.lock();
        history.clear();
        Ok((generation, history_dto(generation, &history)))
    }).await?;
    let _ = tauri::Emitter::emit(&app, event, generation);
    let _ = tauri::Emitter::emit(&app, "edit-history:changed", history);
    Ok(generation)
}

/// Ends the library history's redo branch after a write the history does
/// not record (an import, a relocation), as [`edit`] does: a Redo replayed
/// over that write would put back values it has since changed. `permanent`
/// drops Undo as well, as [`permanent_edit`] does, for a write that removed
/// or replaced rows an older entry may name. No caller needs that since an
/// XML or iTunes import's Replace existing became an entry (#501).
///
/// Call it while holding the edit gate taken around the write, so no Undo
/// can run between the write and this; then [`announce_history`].
pub(crate) fn wrote_outside_history(state: &AppState, permanent: bool) {
    let mut history = state.edit_history.lock();
    if permanent {
        history.clear();
    } else {
        history.clear_redo();
    }
}

/// Tells the window what Undo and Redo offer now, after
/// [`wrote_outside_history`].
pub(crate) fn announce_history<R: tauri::Runtime>(app: &tauri::AppHandle<R>, state: &AppState) {
    let _ = tauri::Emitter::emit(app, "edit-history:changed", current_history(state));
}

/// What Undo and Redo offer now, as `edit-history:changed` reports it.
pub fn current_history(state: &AppState) -> EditHistoryDto {
    history_dto(state.summary().3, &state.edit_history.lock())
}

fn history_dto(generation: u32, history: &EditHistory) -> EditHistoryDto {
    EditHistoryDto {
        generation,
        can_undo: !history.undo.is_empty(),
        can_redo: !history.redo.is_empty(),
        undo_label: history.undo.last().map(|entry| entry.label.to_owned()),
        redo_label: history.redo.last().map(|entry| entry.label.to_owned()),
        tag_write: None,
    }
}

pub(crate) async fn recorded_edit<R: tauri::Runtime, F>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    name: &'static str,
    touched: Touched,
    label: &'static str,
    action: F,
) -> AppResult<EditHistoryDto>
where
    F: FnOnce(&mut rbl_db::write::Writer) -> Result<LibraryEdit, rbl_db::DbError> + Send + 'static,
{
    recorded_edit_with(app, state, name, touched, action, move |history, reversible: LibraryEdit| {
        if !reversible.is_empty() {
            history.record(reversible, label);
        }
    }).await
}

/// [`recorded_edit`], with the caller deciding how the write's result goes
/// into the history: an add sent a slice at a time joins the entry its
/// first slice made (#499).
pub(crate) async fn recorded_edit_with<R: tauri::Runtime, F, T, G>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    name: &'static str,
    touched: Touched,
    action: F,
    record: G,
) -> AppResult<EditHistoryDto>
where
    F: FnOnce(&mut rbl_db::write::Writer) -> Result<T, rbl_db::DbError> + Send + 'static,
    T: Send + 'static,
    G: FnOnce(&mut EditHistory, T) + Send + 'static,
{
    let state = Arc::clone(&state);
    let event = touched.event();
    let dto = blocking(name, move || {
        let _gate = state.edit_gate.lock();
        let (generation, reversible) = state.write_history_then(
            action,
            |db, reversible| refresh_after_edit(&state, db, touched).map(|generation| (generation, reversible)),
        ).map_err(write_error)?;
        let mut history = state.edit_history.lock();
        record(&mut history, reversible);
        Ok(history_dto(generation, &history))
    }).await?;
    let _ = tauri::Emitter::emit(&app, event, dto.generation);
    let _ = tauri::Emitter::emit(&app, "edit-history:changed", dto.clone());
    Ok(dto)
}

fn touched_by(edit: &LibraryEdit) -> Touched {
    match edit {
        LibraryEdit::DeletePlaylist(_) | LibraryEdit::RenamePlaylist(_) |
        LibraryEdit::MovePlaylist(_) | LibraryEdit::SortPlaylists(_) | LibraryEdit::RemovePlaylistTracks(_) |
        LibraryEdit::CreatePlaylist(_) | LibraryEdit::PlaylistEdit(_) |
        LibraryEdit::AddPlaylistTracks { .. } | LibraryEdit::ReorderPlaylist(_) |
        // The tracks a replacement imported stay in the collection.
        LibraryEdit::ReplacePlaylist(_) | LibraryEdit::ReplacePlaylistContents(_) => Touched::Playlists,
        // Tokens keep their database row ids private; a full reload after an
        // undo is uncommon and guarantees every view and sort follows it.
        // The index's My Tag list (filters, panel) is read in a full load.
        LibraryEdit::Track(_) | LibraryEdit::KeyEdit { .. } | LibraryEdit::TagEdit { .. } | LibraryEdit::TrackTags { .. } | LibraryEdit::Relocate(_)
        | LibraryEdit::MyTagOrder(_) | LibraryEdit::MyTagMove(_) | LibraryEdit::DeleteTracks(_)
        | LibraryEdit::MergeDuplicates(_) => Touched::Tracks,
        LibraryEdit::Cues(revision) => Touched::Cues(revision.content().to_owned()),
        LibraryEdit::ListRemoval(removal) => match removal.list() {
            rbl_db::write::RemovalList::TagList => Touched::TagList,
            rbl_db::write::RemovalList::History(_) => Touched::Histories(Vec::new()),
        },
    }
}

/// Refuses, with [`rbl_db::DbError::Conflict`] and before anything is
/// written, an entry of several steps any one of which no longer finds the
/// value it expects. An entry of one step, or one written in a single
/// transaction, is checked by the writer as it runs.
fn check_history(writer: &rbl_db::write::Writer, edit: &LibraryEdit, undo: bool) -> Result<(), rbl_db::DbError> {
    match edit {
        LibraryEdit::Track(values) => values.iter().try_for_each(|value| writer.check_track_edit(value, undo)),
        // The library's rows and every file the edit wrote, before either is
        // written (#507).
        LibraryEdit::KeyEdit { tracks, files } => {
            tracks.iter().try_for_each(|value| writer.check_track_edit(value, undo))?;
            crate::key_tag::check_restore(files, undo, TRACK_EDIT)
        }
        // The same for the files a metadata edit wrote (#1238).
        LibraryEdit::TagEdit { tracks, files } => {
            tracks.iter().try_for_each(|value| writer.check_track_edit(value, undo))?;
            crate::tag_write::check_restore(files, undo, TRACK_EDIT)
        }
        LibraryEdit::TrackTags { tags, comments } => {
            tags.iter().try_for_each(|value| writer.check_tag_edit(value, undo))?;
            comments.iter().try_for_each(|value| writer.check_track_edit(value, undo))
        }
        LibraryEdit::DeletePlaylist(_) | LibraryEdit::RenamePlaylist(_) | LibraryEdit::MovePlaylist(_)
        | LibraryEdit::ReplacePlaylist(_) | LibraryEdit::SortPlaylists(_) | LibraryEdit::RemovePlaylistTracks(_)
        | LibraryEdit::AddPlaylistTracks { .. } | LibraryEdit::ReorderPlaylist(_)
        // Checked in the one transaction that writes it (#508).
        | LibraryEdit::ListRemoval(_) | LibraryEdit::DeleteTracks(_) | LibraryEdit::MergeDuplicates(_)
        // Checked in the transaction that writes it.
        | LibraryEdit::MyTagOrder(_) | LibraryEdit::MyTagMove(_)
        // Every playlist of a replacement is checked in the one transaction
        // that writes them.
        | LibraryEdit::ReplacePlaylistContents(_) => Ok(()),
        // One transaction, but the pad check reads rows the entry does not
        // name, so it is done here as well as in the writer (#504).
        LibraryEdit::Cues(revision) => match writer.cue_revision_conflict(revision, undo)? {
            Some(reason) => Err(rbl_db::DbError::Conflict(reason)),
            None => Ok(()),
        },
        // Checked again in the writer's transaction (#500).
        LibraryEdit::CreatePlaylist(creation) => match writer.creation_conflict(creation, undo)? {
            Some(reason) => Err(rbl_db::DbError::Conflict(reason)),
            None => Ok(()),
        },
        LibraryEdit::PlaylistEdit(value) => writer.check_playlist_edit(value, undo),
        // Checked again in the writer's transaction (#502).
        LibraryEdit::Relocate(relocation) => match writer.relocation_conflict(relocation, undo)? {
            Some(reason) => Err(rbl_db::DbError::Conflict(reason)),
            None => Ok(()),
        },
    }
}

fn apply_history(writer: &mut rbl_db::write::Writer, edit: &LibraryEdit, undo: bool) -> Result<(), rbl_db::DbError> {
    match edit {
        LibraryEdit::DeletePlaylist(value) => if undo { writer.restore_playlist(value) } else { writer.redo_playlist_deletion(value) }.map(|_| ()),
        LibraryEdit::RenamePlaylist(value) => if undo { writer.undo_rename(value) } else { writer.redo_rename(value) }.map(|_| ()),
        LibraryEdit::MovePlaylist(value) => if undo { writer.undo_move(value) } else { writer.redo_move(value) }.map(|_| ()),
        LibraryEdit::ReplacePlaylist(value) => if undo { writer.undo_replacement(value) } else { writer.redo_replacement(value) }.map(|_| ()),
        LibraryEdit::ReplacePlaylistContents(values) => if undo {
            writer.undo_membership_replacements(values)
        } else {
            writer.redo_membership_replacements(values)
        }.map(|_| ()),
        LibraryEdit::SortPlaylists(value) => if undo { writer.undo_sort(value) } else { writer.redo_sort(value) }.map(|_| ()),
        LibraryEdit::DeleteTracks(value) => if undo { writer.undo_track_deletion(value) } else { writer.redo_track_deletion(value) }.map(|_| ()),
        LibraryEdit::MergeDuplicates(value) => if undo { writer.undo_track_merge(value) } else { writer.redo_track_merge(value) }.map(|_| ()),
        LibraryEdit::RemovePlaylistTracks(value) => if undo { writer.undo_track_removal(value) } else { writer.redo_track_removal(value) }.map(|_| ()),
        LibraryEdit::AddPlaylistTracks { addition, .. } => if undo { writer.undo_track_addition(addition) } else { writer.redo_track_addition(addition) }.map(|_| ()),
        LibraryEdit::ReorderPlaylist(value) => if undo { writer.undo_reorder(value) } else { writer.redo_reorder(value) }.map(|_| ()),
        LibraryEdit::Track(values) => {
            let ordered: Box<dyn Iterator<Item = _>> = if undo {
                Box::new(values.iter().rev())
            } else {
                Box::new(values.iter())
            };
            for value in ordered {
                if undo { writer.undo_track_edit(value)?; } else { writer.redo_track_edit(value)?; }
            }
            Ok(())
        }
        // The files first: they are what can still fail after the check (a
        // file made read-only since). A failure there has put back the files
        // it wrote and leaves the library as it was; a failure in the library
        // puts the files and the tracks already written back (#507).
        LibraryEdit::KeyEdit { tracks, files } => {
            crate::key_tag::restore(files, undo, TRACK_EDIT)?;
            let error = match step_track_edits(writer, tracks, undo) {
                Ok(()) => return Ok(()),
                Err(error) => error,
            };
            let written: Vec<_> = if undo { files.iter().rev().collect() } else { files.iter().collect() };
            let stranded = crate::key_tag::revert(&written, undo);
            if stranded == 0 {
                return Err(error);
            }
            Err(rbl_db::DbError::Io(std::io::Error::other(format!(
                "{error}; {stranded} of {} files could not be changed back",
                files.len()
            ))))
        }
        // As a key edit: the files first, then the library, each put back
        // when the other fails (#1238).
        LibraryEdit::TagEdit { tracks, files } => {
            crate::tag_write::restore(files, undo, TRACK_EDIT)?;
            let error = match step_track_edits(writer, tracks, undo) {
                Ok(()) => return Ok(()),
                Err(error) => error,
            };
            let written: Vec<_> = if undo { files.iter().rev().collect() } else { files.iter().collect() };
            let stranded = crate::tag_write::revert(&written, undo);
            if stranded == 0 {
                return Err(error);
            }
            Err(rbl_db::DbError::Io(std::io::Error::other(format!(
                "{error}; {stranded} of {} files could not be changed back",
                files.len()
            ))))
        }
        LibraryEdit::TrackTags { tags, comments } => step_track_tags(writer, tags, comments, undo),
        LibraryEdit::MyTagOrder(value) => if undo { writer.undo_my_tag_order(value) } else { writer.redo_my_tag_order(value) }.map(|_| ()),
        LibraryEdit::MyTagMove(value) => if undo { writer.undo_my_tag_move(value) } else { writer.redo_my_tag_move(value) }.map(|_| ()),
        LibraryEdit::Cues(value) => if undo { writer.undo_cue_revision(value) } else { writer.redo_cue_revision(value) }.map(|_| ()),
        LibraryEdit::CreatePlaylist(value) => if undo { writer.undo_creation(value) } else { writer.redo_creation(value) }.map(|_| ()),
        LibraryEdit::PlaylistEdit(value) => if undo { writer.undo_playlist_edit(value) } else { writer.redo_playlist_edit(value) }.map(|_| ()),
        LibraryEdit::Relocate(value) => if undo { writer.undo_relocation(value) } else { writer.redo_relocation(value) }.map(|_| ()),
        LibraryEdit::ListRemoval(value) => if undo { writer.undo_list_removal(value) } else { writer.redo_list_removal(value) }.map(|_| ()),
    }
}

/// The history label of an Info panel, rating, colour or comment edit.
pub(crate) const TRACK_EDIT: &str = "Track Edit";

/// Undoes or redoes a My Tag entry: the tags, and the comments Add "My
/// Tag" to the "Comments" rewrote with them (#605), the comments in one
/// transaction. Undo puts the comments back before the tags, Redo writes
/// them after, so a refused comment step leaves the tags as they were; a
/// tag step that fails after the comments has them stepped back again.
fn step_track_tags(
    writer: &mut rbl_db::write::Writer,
    tags: &[rbl_db::write::TrackTagEdit],
    comments: &[rbl_db::write::TrackEdit],
    undo: bool,
) -> Result<(), rbl_db::DbError> {
    let step_tags = |writer: &mut rbl_db::write::Writer| -> Result<(), rbl_db::DbError> {
        let ordered: Box<dyn Iterator<Item = _>> = if undo { Box::new(tags.iter().rev()) } else { Box::new(tags.iter()) };
        for value in ordered {
            if undo { writer.undo_tag_edit(value)?; } else { writer.redo_tag_edit(value)?; }
        }
        Ok(())
    };
    if !undo {
        step_tags(writer)?;
        if comments.is_empty() {
            return Ok(());
        }
        if let Err(error) = writer.step_track_edits_at_once(comments, false) {
            for value in tags.iter().rev() {
                if let Err(back) = writer.undo_tag_edit(value) {
                    tracing::error!(%back, "a My Tag edit could not be put back after a failed Redo");
                }
            }
            return Err(error);
        }
        return Ok(());
    }
    if !comments.is_empty() {
        writer.step_track_edits_at_once(comments, true)?;
    }
    if let Err(error) = step_tags(writer) {
        if !comments.is_empty() {
            if let Err(back) = writer.step_track_edits_at_once(comments, false) {
                tracing::error!(%back, "the My Tag comments could not be written again after a failed Undo");
            }
        }
        return Err(error);
    }
    Ok(())
}

/// Undoes (`undo`, last first) or redoes the steps of a track edit, all or
/// none: a step that fails has the ones before it put back.
fn step_track_edits(
    writer: &mut rbl_db::write::Writer,
    values: &[rbl_db::write::TrackEdit],
    undo: bool,
) -> Result<(), rbl_db::DbError> {
    let ordered: Vec<&rbl_db::write::TrackEdit> = if undo { values.iter().rev().collect() } else { values.iter().collect() };
    for (at, value) in ordered.iter().enumerate() {
        let step = if undo { writer.undo_track_edit(value) } else { writer.redo_track_edit(value) };
        if let Err(error) = step {
            let mut stranded = 0usize;
            for done in ordered.get(..at).unwrap_or_default().iter().rev() {
                let back = if undo { writer.redo_track_edit(done) } else { writer.undo_track_edit(done) };
                if let Err(back) = back {
                    tracing::error!(error = %back, "could not put a track back after a failed Undo or Redo");
                    stranded += 1;
                }
            }
            if stranded == 0 {
                return Err(error);
            }
            return Err(rbl_db::DbError::Io(std::io::Error::other(format!(
                "{error}; {stranded} of {} already-changed tracks could not be changed back",
                ordered.len()
            ))));
        }
    }
    Ok(())
}

/// Shared by desktop and CDJ edits; the writer holds the edit gate until
/// both persistence and the new index are visible.
pub(crate) fn refresh_after_edit(state: &AppState, db: &rbl_db::Library, touched: Touched) -> Result<u32, rbl_db::DbError> {
    match touched {
        Touched::Metadata(ids) => state.refresh_metadata(db, &ids, false),
        Touched::Histories(ids) if !ids.is_empty() => state.refresh_metadata(db, &ids, true),
        Touched::Cues(track) => {
            let library = state.library().map_err(|e| rbl_db::DbError::Open(e.to_string()))?;
            rbl_index::reload_cues_of(db, &library, &track)?;
            Ok(state.summary().3)
        }
        Touched::Tracks => {
            let started = std::time::Instant::now();
            let (library, _) = rbl_index::load(db)?;
            let load_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            state.set_library_from_db(library, rbl_db::is_rekordbox_running(), load_ms, db)
                .map_err(|e| rbl_db::DbError::Open(e.message))?;
            Ok(state.summary().3)
        }
        touched => {
            let library = state.library().map_err(|e| rbl_db::DbError::Open(e.to_string()))?;
            match touched {
                Touched::TagList => {
                    library.set_tag_list(rbl_index::reload_tag_list(db, &library)?);
                    return Ok(state.invalidate_tag_list_views());
                }
                Touched::Playlists => library.set_playlists(rbl_index::reload_playlists(db, &library)?),
                Touched::Histories(_) => library.set_histories(rbl_index::reload_histories(db, &library)?),
                _ => unreachable!("track changes handled above"),
            }
            Ok(state.invalidate_views())
        }
    }
}

/// Maps a database refusal onto the error kind the frontend distinguishes.
pub(crate) fn write_error(error: rbl_db::DbError) -> AppError {
    match error {
        rbl_db::DbError::WriteRefused(reason) => AppError::new(ErrorKind::ReadOnly, reason),
        rbl_db::DbError::Conflict(reason) => AppError::new(ErrorKind::Conflict, reason),
        other => AppError::new(ErrorKind::Internal, other.to_string()),
    }
}

/// Re-reads the library on request: what the analysis queue asks for once
/// it has drained, so a run of a hundred tracks costs one reload, not a
/// hundred.
#[tauri::command]
pub async fn reload_library<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
) -> AppResult<u32> {
    reload(app, Arc::clone(&state)).await
}

/// Re-reads the library and returns the new generation.
pub(crate) async fn reload<R: tauri::Runtime>(app: tauri::AppHandle<R>, state: Arc<AppState>) -> AppResult<u32> {
    let generation = blocking("reload", move || {
        let _gate = state.edit_gate.lock();
        let db = state.open_read_only().map_err(write_error)?;
        let started = std::time::Instant::now();
        let (library, _) = rbl_index::load(&db)
            .map_err(|e| AppError::new(ErrorKind::Internal, e.to_string()))?;
        let load_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let read_only = rbl_db::is_rekordbox_running();
        state.set_library_from_db(library, read_only, load_ms, &db)?;
        Ok(state.summary().3)
    })
    .await?;
    // Cached pages are keyed on the generation, so the frontend drops them.
    let _ = tauri::Emitter::emit(&app, "library:changed", generation);
    Ok(generation)
}

/// LINK as it stands: on or off, on which interface, and who is listening.
///
/// When it is off, the status carries why it cannot come on right now (usually
/// rekordbox holding the ports), so the shell can warn before the button is
/// ever pressed.
#[tauri::command]
pub async fn link_status(state: State<'_, Arc<AppState>>) -> AppResult<LinkStatusDto> {
    Ok(state.link_status().unwrap_or_else(|| LinkStatusDto::off(crate::link::refusal())))
}

/// The players and mixers heard on the network, whether or not LINK is on.
/// The shell shows the LINK button once this is non-empty.
#[tauri::command]
pub async fn link_peers(state: State<'_, Arc<AppState>>) -> AppResult<Vec<crate::link::PeerDto>> {
    Ok(crate::link::peers(&state))
}

/// Turns LINK on: announces as `rekordbox` on `interface` (the first one
/// when none is named) and serves the library to every player that asks.
///
/// Refused while rekordbox runs — it holds the ports. Starting binds seven
/// sockets and walks every track's path, so it runs off the async thread.
#[tauri::command]
pub async fn start_link_export<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    interface: Option<String>,
    device_settings: Option<rbl_prolink::DeviceSettings>,
    alphabetical_keys: Option<bool>,
    export_name: Option<String>,
) -> AppResult<LinkStatusDto> {
    if let Some(status) = state.link_status() {
        tracing::debug!("LINK asked to start while running; the running session stands");
        return Ok(status);
    }
    if let Some(problem) = crate::link::refusal() {
        tracing::warn!(%problem, "LINK refused");
        return Ok(LinkStatusDto::off(Some(problem)));
    }
    tracing::info!(interface = interface.as_deref().unwrap_or("auto"), "LINK starting");
    let owner = Arc::clone(&state);
    let emitter = app.clone();
    let library_emitter = app.clone();
    let device_settings = device_settings.unwrap_or_default();
    let started = blocking("start_link_export", move || {
        let key_order = if alphabetical_keys.unwrap_or(false) {
            rbl_link::KeyOrder::Alphabetical
        } else {
            rbl_link::KeyOrder::Musical
        };
        Ok(crate::link::Session::start(
            &owner,
            interface.as_deref(),
            device_settings,
            key_order,
            export_name.as_deref(),
            move |status| {
                let _ = tauri::Emitter::emit(&emitter, "link:status", status);
            },
            Arc::new(move |event, generation| {
                let _ = tauri::Emitter::emit(&library_emitter, event, generation);
            }),
        ))
    })
    .await?;
    match started {
        Ok(session) => {
            let status = session.status(state.library().ok().as_deref());
            // A session started twice at once: the second is dropped
            // outside the lock, which unbinds it.
            drop(state.set_link(Some(session)));
            let _ = tauri::Emitter::emit(&app, "link:status", status.clone());
            Ok(status)
        }
        Err(problem) => {
            tracing::warn!(%problem, "LINK could not start");
            Ok(LinkStatusDto::off(Some(problem)))
        }
    }
}

/// Turns LINK off: the players lose the source.
#[tauri::command]
pub async fn stop_link_export<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
) -> AppResult<LinkStatusDto> {
    // Dropped outside the lock, and off the async thread: stopping joins
    // the servers' threads.
    let session = state.set_link(None);
    if session.is_some() {
        tracing::info!("LINK stopping");
    } else {
        tracing::debug!("LINK asked to stop while off");
    }
    blocking("stop_link_export", move || {
        drop(session);
        Ok(())
    })
    .await?;
    let status = LinkStatusDto::off(None);
    let _ = tauri::Emitter::emit(&app, "link:status", status.clone());
    Ok(status)
}

/// Tells a CDJ on the link to load a specific track from our library.
#[tauri::command]
pub async fn link_load_track(
    state: State<'_, Arc<AppState>>,
    player_number: u8,
    track_id: String,
) -> AppResult<()> {
    let id: u32 = track_id.parse().map_err(|_| AppError::internal(format!("bad track id: {track_id}")))?;
    tracing::info!(player_number, track_id = id, "asking a player to load a track");
    state.link_load_track(player_number, id).map_err(|reason| {
        tracing::warn!(player_number, track_id = id, %reason, "the player could not be asked");
        AppError::internal(reason)
    })
}

/// Becomes the network's tempo master, or resigns, and returns LINK's fresh
/// status.
#[tauri::command]
pub async fn link_set_master(state: State<'_, Arc<AppState>>, on: bool) -> AppResult<LinkStatusDto> {
    state.link_set_master(on);
    Ok(state.link_status().unwrap_or_else(|| LinkStatusDto::off(crate::link::refusal())))
}

/// Nudges the master tempo by `delta_bpm` (rekordbox's −/+ is ±1), and
/// returns LINK's fresh status.
#[tauri::command]
pub async fn link_nudge_master(state: State<'_, Arc<AppState>>, delta_bpm: f64) -> AppResult<LinkStatusDto> {
    state.link_nudge_master(delta_bpm);
    Ok(state.link_status().unwrap_or_else(|| LinkStatusDto::off(crate::link::refusal())))
}

/// Takes the current master player's tempo as the master tempo (rekordbox's
/// ⟳), and returns LINK's fresh status.
#[tauri::command]
pub async fn link_take_master_tempo(state: State<'_, Arc<AppState>>) -> AppResult<LinkStatusDto> {
    state.link_take_master_tempo();
    Ok(state.link_status().unwrap_or_else(|| LinkStatusDto::off(crate::link::refusal())))
}

/// Writes a playlist to a stick: the tree's Export Playlist / Export Folder.
///
/// Copies the audio, re-emits the analysis, and writes `export.pdb` and
/// `exportLibrary.db`. Never re-analyses: an export moves what the library
/// already knows.
///
/// The playlist is added beside what the stick already holds, as rekordbox's
/// Export Playlist adds one ("Export the selected playlist to the device",
/// rekordbox 7.2.18 manual p. 256); only the Sync Manager's SYNC makes a
/// stick hold exactly a selection (#304).
#[tauri::command]
#[allow(clippy::too_many_arguments, reason = "USB export IPC fields captured as one immutable job")]
pub async fn export_playlist<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    playlist: String,
    destination: String,
    // What a stick with no settings of its own is given; see the DJ System
    // pane. A stick that has settings keeps them.
    defaults: Option<crate::device_settings::StickDefaultsDto>,
    delete_unlisted_music: Option<bool>,
    compatibility_format: Option<rbl_export::CompatibilityFormat>,
    xdj_r1_support: Option<bool>,
    binding: Option<DirectExportBinding>,
) -> AppResult<ExportReportDto> {
    let library = direct_export_library(&state, binding.as_ref())?;
    let share = state.share_root();
    let state = Arc::clone(&state);
    let progress_app = app.clone();
    let report = blocking("export_playlist", move || {
        let destination = std::path::Path::new(&destination);
        let volume = direct_export_volume(destination, binding.as_ref())?;
        let mut reservation = reserve_export(&progress_app, destination, volume)?;
        reservation.xdj_r1_support = xdj_r1_support.unwrap_or(false);
        reservation.catalog_revision = binding.as_ref().map(|binding| binding.catalog_revision.clone());
        reservation.check_catalog(destination)?;
        let selection = playlist_export_selection(&state, &library, &share, destination, reservation.volume()?, &playlist, delete_unlisted_music.unwrap_or(false), binding.is_none())?;
        if binding.is_some() { direct_export_library(&state, binding.as_ref())?; }
        write_export_registered(&progress_app, destination, &selection, defaults.as_ref(), compatibility_format, &reservation)
            .inspect_err(|error| {
                if matches!(error.kind, ErrorKind::Cancelled) {
                    return;
                }
                let disk = rbl_devices::survey::disk_holding(destination);
                tracing::warn!(
                    observed_mount = disk.as_ref().map_or("unknown", |d| d.mount_point.as_str()),
                    observed_file_system = disk.as_ref().map_or("unknown", |d| d.file_system.as_str()),
                    error = %error,
                    detail = error.detail.as_deref().unwrap_or(""),
                    "direct playlist export failed"
                );
            })
    })
    .await?;

    let _ = tauri::Emitter::emit(&app, "export:done", &report);
    Ok(report)
}

/// The library playlists a stick holds from this library, in the order its
/// manifest lists them, and whether its record asks for automatic sync:
/// re-exported with what they hold now when something is added.
///
/// Only a manifest written from this library counts: another library's ids
/// name other playlists. A manifest from before rbxport recorded the library
/// counts when the readable sync records agree on this library, as the export
/// itself accepts it. Folders, playlists since deleted from the library, and
/// the stick's own playlists (made on a player or by rekordbox) are left
/// out: an export with `keep_unlisted` keeps them as the stick has them.
///
/// A library whose id cannot be read is an error, and one with no id owns
/// nothing: reading either as 0 would match a legacy manifest (`db_id` 0) or
/// a stick of another library whose id was also damaged (#774).
#[cfg(test)]
fn held_on_stick(state: &AppState, library: &rbl_index::Library, stick: &std::path::Path) -> AppResult<(Vec<String>, bool)> {
    held_with_histories(state, library, stick).map(|(playlists, _, automatic)| (playlists, automatic))
}

/// [`held_on_stick`] and the History sessions the stick holds from this
/// library. A session is written with no library id and its manifest entry
/// records the session's own id (`history_id`), so it is found again by that
/// id and never by its name, which sessions share, may leave empty and can
/// change. A playlist with no library id and no history id is not a session.
fn held_with_histories(state: &AppState, library: &rbl_index::Library, stick: &std::path::Path) -> AppResult<(Vec<String>, Vec<u64>, bool)> {
    let none = || Ok((Vec::new(), Vec::new(), false));
    let Some(manifest) = rbl_export::Manifest::load(stick) else { return none() };
    let db_id = state.read_db(|db| rbl_db::export_info::db_id(db.connection())).map_err(write_error)?;
    if db_id == 0 {
        return none();
    }
    let record = if manifest.db_id == 0 {
        rbl_export::sync_record::read_for_owner(stick, db_id)
    } else {
        rbl_export::sync_record::read(stick)
    };
    let ours = manifest.db_id == db_id
        || (manifest.db_id == 0 && record.is_some());
    if !ours {
        return none();
    }
    let sessions = {
        let histories = library.histories();
        let mut held: Vec<u64> = Vec::new();
        for p in manifest.playlists.iter().filter(|p| !p.folder && !p.device_only && p.library_id == 0 && p.history_id != 0) {
            let in_library = histories.index_of(p.history_id).is_some_and(|index| !histories.is_folder(index));
            if in_library && !held.contains(&p.history_id) {
                held.push(p.history_id);
            }
        }
        held
    };
    let playlists = library.playlists();
    let held = manifest
        .playlists
        .iter()
        .filter(|p| !p.folder && !p.device_only && p.library_id != 0 && playlists.index_of(p.library_id).is_some())
        .map(|p| p.library_id.to_string())
        .collect();
    Ok((held, sessions, record.is_some_and(|r| r.automatic)))
}

/// What Export Playlist / Export Folder writes to `stick`: what it already
/// holds, then `chosen` (a playlist or a folder) after it.
///
/// `volume` is the stick the job reserved. Check it before reading the device.
/// Ordinary exports may recover a pending publication on that volume. Exports
/// resumed after a playlist review keep the reviewed generation as their input.
#[allow(clippy::too_many_arguments, reason = "playlist selection and target validation")]
fn playlist_export_selection(
    state: &AppState,
    library: &rbl_index::Library,
    share: &std::path::Path,
    stick: &std::path::Path,
    volume: &rbl_core::durable::VolumeIdentity,
    chosen: &str,
    delete_unlisted_music: bool,
    recover: bool,
) -> AppResult<ExportSelection> {
    check_reserved_stick(volume, stick)?;
    let (mut playlists, mut histories, automatic) = held_with_histories(state, library, stick)?;
    if let Some(session) = chosen.strip_prefix(HISTORY_EXPORT_PREFIX) {
        // A session goes beside what the stick holds, recognised again by its
        // history id.
        let session = session.parse::<u64>().map_err(|_| AppError::new(ErrorKind::NotFound, "That history is not in the library."))?;
        if !histories.contains(&session) {
            histories.push(session);
        }
    } else if !playlists.iter().any(|id| id == chosen) {
        playlists.push(chosen.to_owned());
    }
    let mut selection = ExportSelection::from_sources(state, library, share, &playlists, &histories, &[], automatic)?;
    selection.keep_unlisted = true;
    let kept = selection.for_stick_inspected(state, library, share, stick, delete_unlisted_music, recover.then_some(volume))?;
    Ok(match kept {
        std::borrow::Cow::Owned(kept) => kept,
        std::borrow::Cow::Borrowed(_) => selection,
    })
}

/// Writes the same playlists to every destination, and says how each fared.
///
/// The Sync Manager's SYNC. The selection is built once — each track read
/// once however many sticks it goes to — and written to every selected stick
/// concurrently, so two sticks synced together hold the same thing. One stick failing (pulled,
/// full, refusing a write) must not stop the rest: the outcome is per stick,
/// and only building the selection can fail the whole run. Every export owns
/// its progress event, so the window can show each stick moving independently.
#[tauri::command]
#[allow(clippy::too_many_arguments, reason = "the Sync Manager's own settings, one per IPC field the frontend already sends")]
pub async fn sync_devices<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    playlists: Vec<String>,
    destinations: Vec<String>,
    // What a stick with no settings of its own is given; see the DJ System
    // pane. A stick that has settings keeps them.
    defaults: Option<crate::device_settings::StickDefaultsDto>,
    // Override the flag recorded on every stick. None keeps each stick's flag.
    automatic: Option<bool>,
    eject_after_sync: Option<bool>,
    delete_unlisted_music: Option<bool>,
    compatibility_format: Option<rbl_export::CompatibilityFormat>,
    verify_all: Option<bool>,
    xdj_r1_support: Option<bool>,
    expected_volume_ids: Option<std::collections::BTreeMap<String, String>>,
    migration: Option<SyncMigrationBinding>,
) -> AppResult<Vec<SyncDeviceReportDto>> {
    sync_devices_with_mounts(
        app, state, playlists, destinations, defaults, automatic, eject_after_sync,
        delete_unlisted_music, compatibility_format, verify_all, xdj_r1_support, migration,
        move || rbl_devices::list().into_iter().filter(|device| {
            expected_volume_ids.as_ref().is_none_or(|expected| {
                expected.get(device.mount_point.to_string_lossy().as_ref()) == Some(&device.volume_id)
            })
        }).map(|device| device.mount_point).collect(),
    ).await
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncMigrationBinding {
    pub library_context: String,
    pub catalog_revisions: std::collections::BTreeMap<String, String>,
}

/// Runs the sync command with a mount enumerator supplied by the caller.
#[doc(hidden)]
#[allow(clippy::too_many_arguments, reason = "preserves the Sync Manager command fields and adds the mount enumerator")]
pub async fn sync_devices_with_mounts<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    playlists: Vec<String>,
    destinations: Vec<String>,
    defaults: Option<crate::device_settings::StickDefaultsDto>,
    automatic: Option<bool>,
    eject_after_sync: Option<bool>,
    delete_unlisted_music: Option<bool>,
    compatibility_format: Option<rbl_export::CompatibilityFormat>,
    verify_all: Option<bool>,
    xdj_r1_support: Option<bool>,
    migration: Option<SyncMigrationBinding>,
    external_mounts: impl FnOnce() -> std::collections::HashSet<std::path::PathBuf> + Send + 'static,
) -> AppResult<Vec<SyncDeviceReportDto>> {
    let migration_context = migration.as_ref().map(|binding| binding.library_context.as_str());
    let library = bound_export_library(&state, migration_context)?;
    let share = state.share_root();
    let state = Arc::clone(&state);
    blocking("sync_devices", move || {
        let mut unique: Vec<&str> = Vec::new();
        for destination in &destinations {
            if unique.iter().any(|prior| rbl_core::durable::same_root(std::path::Path::new(prior), std::path::Path::new(destination)).unwrap_or(false)) {
                return Err(AppError::internal("The same USB device was selected more than once. Select it once and retry."));
            }
            unique.push(destination);
        }
        let volumes = capture_sync_destinations(&destinations, external_mounts);
        let reservations: Vec<_> = destinations.iter().zip(volumes).map(|(path, volume)| {
            let catalog_revision = migration.as_ref().and_then(|binding| binding.catalog_revisions.get(path)).cloned();
            let path = std::path::Path::new(path);
            reserve_export(&app, path, Some(volume?)).map(|mut ticket| {
                ticket.verify_all = verify_all.unwrap_or(false);
                ticket.xdj_r1_support = xdj_r1_support.unwrap_or(false);
                ticket.preserve_automatic_sync = automatic.is_none();
                ticket.catalog_revision = catalog_revision;
                ticket
            })
        }).collect();
        let selection =
            ExportSelection::from_playlists(&state, &library, &share, &playlists, automatic.unwrap_or(false))?;
        if let Some(binding) = &migration { bound_export_library(&state, Some(&binding.library_context))?; }
        let selection = Arc::new(selection);
        // Workers share lazy source descriptors; reservation failures belong
        // only to their destination, not the other sticks in the batch.
        std::thread::scope(|scope| {
            let workers: Vec<_> = destinations.into_iter().zip(reservations).map(|(destination, reservation)| {
                let app = app.clone();
                let state = Arc::clone(&state);
                let library = Arc::clone(&library);
                let selection = selection.clone();
                let share = share.clone();
                let defaults = defaults.clone();
                scope.spawn(move || match reservation {
                    Err(error) => {
                        for state in ["writing", "failed"] {
                            let _ = tauri::Emitter::emit(&app, "sync:progress", SyncProgressDto { path: destination.clone(), state });
                        }
                        SyncDeviceReportDto { path: destination, report: None, error: Some(error.full_message()), ejected: false, eject_error: None }
                    },
                    Ok(mut reservation) => sync_one_device(
                    &app, &state, &library, &share, &selection, destination,
                    defaults.as_ref(), delete_unlisted_music.unwrap_or(false),
                    eject_after_sync.unwrap_or(false), compatibility_format,
                    &mut reservation,
                    ),
                })
            }).collect();
            Ok(workers.into_iter().map(|worker| worker.join().unwrap_or_else(|_| SyncDeviceReportDto {
                path: "Unknown device".to_owned(), report: None,
                error: Some("The sync worker stopped unexpectedly.".to_owned()),
                ejected: false, eject_error: None,
            })).collect())
        })
    })
    .await
}

/// Checks the exact playlist selection before any USB is touched.
#[tauri::command]
pub async fn validate_export_files(
    state: State<'_, Arc<AppState>>,
    playlists: Vec<String>,
) -> AppResult<Vec<MissingExportFileDto>> {
    let library = state.library()?;
    let share = state.share_root();
    let state = Arc::clone(&state);
    blocking("validate_export_files", move || {
        let selection =
            ExportSelection::from_playlists(&state, &library, &share, &playlists, false)?;
        Ok(missing_export_files(&selection, std::path::Path::is_file))
    })
    .await
}

/// Uses only the already materialized selection: no library query, rule
/// evaluation or filesystem walk is needed to attribute its missing tracks.
fn missing_export_files(
    selection: &ExportSelection,
    exists: impl Fn(&std::path::Path) -> bool,
) -> Vec<MissingExportFileDto> {
    let mut files = Vec::new();
    let positions: Vec<_> = selection.tracks.iter().map(|track| {
        if exists(&track.source_path) { return None; }
        let at = files.len();
        files.push(MissingExportFileDto {
            id: track.id.to_string(),
            title: if track.title.is_empty() { "Untitled track".to_owned() } else { track.title.clone() },
            path: track.source_path.to_string_lossy().into_owned(),
            playlists: Vec::new(),
        });
        Some(at)
    }).collect();
    if files.is_empty() { return files; }
    let by_id: std::collections::HashMap<_, _> = selection.playlists.iter().map(|playlist| (playlist.id, playlist)).collect();
    for playlist in selection.playlists.iter().filter(|playlist| !playlist.folder) {
        // Repeated entries of one track are one containing playlist, while
        // another selected playlist containing that track is still listed.
        let mut seen = std::collections::HashSet::new();
        let missing: Vec<_> = playlist.track_indices.iter()
            .filter_map(|&index| positions.get(index).copied().flatten())
            .filter(|&index| seen.insert(index)).collect();
        if missing.is_empty() { continue; }
        let mut parts = vec![playlist.name.as_str()];
        let mut parent = playlist.parent_id;
        let mut visited = std::collections::HashSet::from([playlist.id]);
        while parent != 0 && visited.insert(parent) {
            let Some(folder) = by_id.get(&parent).filter(|folder| folder.folder) else { break; };
            parts.push(folder.name.as_str());
            parent = folder.parent_id;
        }
        parts.reverse();
        let path = parts.join(" / ");
        for at in missing {
            files[at].playlists.push(MissingExportPlaylistDto { id: playlist.id.to_string(), path: path.clone() });
        }
    }
    files
}

#[allow(clippy::too_many_arguments, reason = "one independent USB sync worker")]
fn sync_one_device<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>, state: &AppState, library: &rbl_index::Library,
    share: &std::path::Path, selection: &ExportSelection, destination: String,
    defaults: Option<&crate::device_settings::StickDefaultsDto>, delete_unlisted_music: bool,
    eject_after_sync: bool, compatibility_format: Option<rbl_export::CompatibilityFormat>,
    reservation: &mut ExportReservation<R>,
) -> SyncDeviceReportDto {
    let progress = |state: &'static str| {
        let _ = tauri::Emitter::emit(app, "sync:progress", SyncProgressDto { path: destination.clone(), state });
    };
    progress("writing");
    let stick = std::path::Path::new(&destination);
    let written = reservation.check_catalog(stick).and_then(|()| {
        let recover_with = if reservation.catalog_revision.is_none() { Some(reservation.volume()?) } else { None };
        selection.for_stick_inspected(state, library, share, stick, delete_unlisted_music, recover_with)
    })
        .and_then(|selection| write_export_registered(app, stick, &selection, defaults, compatibility_format, reservation));
    match written {
        Ok(report) => {
            let mut result = SyncDeviceReportDto { path: destination.clone(), report: Some(report), error: None, ejected: false, eject_error: None };
            if eject_after_sync {
                if result.report.as_ref().is_some_and(|report| report.verified && report.skipped.is_empty() && report.failed.is_empty() && report.warnings.is_empty()) {
                    progress("ejecting");
                    set_export_stage(app, stick, "ejecting");
                    let ejected = reservation.check(stick).and_then(|()| {
                        let mount_id = crate::device_settings::device_backups::before_eject(
                            state, stick, None, reservation.volume()?,
                        )?;
                        // Keep the reservation registered while releasing its
                        // open directory handle for the OS unmount.
                        drop(reservation.volume.take());
                        rbl_devices::eject::eject_checked(stick, Some(&mount_id))
                            .map_err(eject_command_error)
                    });
                    match ejected {
                        Ok(()) => result.ejected = true,
                        Err(e) => result.eject_error = Some(e.to_string()),
                    }
                } else {
                    result.eject_error = result.report.as_ref().map(|report| {
                        let mut causes = Vec::new();
                        if !report.skipped.is_empty() {
                            causes.push(format!("{} missing or unreadable", report.skipped.len()));
                        }
                        if !report.failed.is_empty() {
                            causes.push(format!("{} could not be written", report.failed.len()));
                        }
                        if !report.verified {
                            causes.push("the written library did not read back correctly".to_owned());
                        }
                        if !report.warnings.is_empty() { causes.push(format!("{} updates need attention", report.warnings.len())); }
                        format!(
                            "The sync was incomplete or could not be verified ({}). Review it before ejecting.",
                            causes.join(", ")
                        )
                    });
                }
            }
            progress("done");
            if eject_after_sync { set_export_stage(app, stick, "done"); }
            result
        },
        Err(e) => {
            progress("failed");
            let disk = rbl_devices::survey::disk_holding(std::path::Path::new(&destination));
            tracing::warn!(
                destination,
                file_system = disk.as_ref().map_or("unknown", |d| d.file_system.as_str()),
                total_bytes = disk.as_ref().map_or(0, |d| d.total_bytes),
                mount_point = disk.as_ref().map_or("unknown", |d| d.mount_point.as_str()),
                error = %e,
                detail = e.detail.as_deref().unwrap_or(""),
                "sync to one device failed"
            );
            // The Sync Manager shows this line on its own, so an internal
            // error's detail — what actually failed — goes with its summary.
            let message = e.full_message();
            set_export_failure(app, stick, message.clone());
            SyncDeviceReportDto { path: destination, report: None, error: Some(message), ejected: false, eject_error: None }
        }
    }
}

/// The plan for one stick, or why there is none and at which step it failed
/// (`"selection"`, `"stick"` or `"plan"`). A selection that could not be
/// built, or a stick that cannot be inspected, is that stick's estimate error
/// with its full message, never a rejection of the whole command (#774, #834).
fn estimate_stick_plan<'a>(
    selection: &'a AppResult<ExportSelection>,
    destination: &std::path::Path,
    xdj_r1_support: bool,
    compatibility: Option<rbl_export::CompatibilityFormat>,
    inspect: impl FnOnce(&'a ExportSelection) -> AppResult<std::borrow::Cow<'a, ExportSelection>>,
) -> Result<rbl_export::plan::SyncPlan, (&'static str, rbl_export::ExportError)> {
    // A drive the OS refuses this app is the cause, and a selection failure
    // is shown on every stick regardless, so the refusal is reported first
    // (#803).
    if let Some(refused) = refused_destination_error(destination) { return Err(("stick", refused)); }
    let selection = selection.as_ref().map_err(|e| ("selection", rbl_export::ExportError::Conflict(e.full_message())))?;
    let selection = inspect(selection).map_err(|e| ("stick", rbl_export::ExportError::Conflict(e.full_message())))?;
    let sync = sync_source_for_stick(destination, &selection.sync);
    let options = rbl_export::ExportOptions {
        xdj_r1_support, sync: Some(&sync), compatibility,
        cache: Some(&EXPORT_CACHE), invalid_playlist_timestamps: Some(&selection.invalid_playlist_timestamps), ..Default::default()
    };
    rbl_export::plan::preview(destination, &selection.tracks, &selection.playlists, &selection.my_tags, &options).map_err(|e| ("plan", e))
}

/// What syncing `playlists` would use and give back on each stick, from the
/// record each one holds. Writes nothing to a stick or the library.
#[tauri::command]
pub async fn estimate_sync(
    state: State<'_, Arc<AppState>>,
    playlists: Vec<String>,
    destinations: Vec<String>,
    delete_unlisted_music: Option<bool>,
    compatibility_format: Option<rbl_export::CompatibilityFormat>,
    xdj_r1_support: Option<bool>,
) -> AppResult<Vec<crate::dto::SyncEstimateDto>> {
    let library = state.library()?;
    let share = state.share_root();
    let state = Arc::clone(&state);
    blocking("estimate_sync", move || {
        // A selection that cannot be built (a library row that does not read)
        // is every stick's estimate error, with its real cause, rather than a
        // rejection of the whole command that the interface can only report
        // as a generic failure (#781).
        let selection = ExportSelection::from_playlists(&state, &library, &share, &playlists, false);
        let available: std::collections::HashMap<_, _> = rbl_devices::list().into_iter().filter(|d| d.total_bytes > 0).map(|d| (d.mount_point.to_string_lossy().into_owned(), d.free_bytes)).collect();
        Ok(destinations
            .into_iter()
            .map(|path| {
                let selected = selection.as_ref().map_or(0, |selection| selection.tracks.len());
                let plan = estimate_stick_plan(
                    &selection, std::path::Path::new(&path), xdj_r1_support.unwrap_or(false), compatibility_format,
                    |selection| selection.for_stick_inspected(&state, &library, &share, std::path::Path::new(&path), delete_unlisted_music.unwrap_or(false), None),
                );
                if let Err((stage, _)) = &plan {
                    // The step only: the message can hold a private path or
                    // library detail, and it reaches the user on the stick's
                    // own row.
                    tracing::warn!(stage, "sync estimate failed for a stick");
                }
                let plan = plan.map_err(|(_, error)| error);
                let (found, net, peak, database_bytes, asset_bytes, unknown_size, kept_existing, approximate, error) = match plan {
                    Ok(plan) => (plan.estimate, plan.net_additional_bytes, plan.peak_bytes, plan.database_bytes, plan.asset_bytes, plan.unknown_size, plan.kept_existing, plan.approximate, None),
                    Err(error) => (rbl_export::estimate::Estimate::default(), 0, 0, 0, 0, true, 0, true, Some(error.to_string())),
                };
                let free = available.get(&path).copied();
                if free.is_none() {
                    // The drive is not in the capacity list (no reported size), so
                    // no free-space figure or space verdict can be given (#774).
                    tracing::warn!("sync estimate has no free-space reading for a stick");
                }
                tracing::debug!(
                    %path, selected, copy_bytes = found.copy_bytes, reuse_bytes = found.reuse_bytes,
                    free_bytes = found.free_bytes, new = found.tracks_new, changed = found.tracks_changed,
                    kept = found.tracks_kept, removed = found.tracks_removed, missing = found.tracks_missing,
                    failed = error.is_some(),
                    "sync estimate"
                );
                crate::dto::SyncEstimateDto {
                    net_additional_bytes: net, peak_bytes: peak, database_bytes, asset_bytes,
                    projected_free_bytes: free.map(|free| if net < 0 { free.saturating_add(net.unsigned_abs()) } else { free.saturating_sub(net.unsigned_abs()) }),
                    enough_space: free.filter(|_| !unknown_size && error.is_none()).map(|free| free >= peak),
                    unknown_size, kept_existing: u32::try_from(kept_existing).unwrap_or(u32::MAX), error,
                    path,
                    copy_bytes: found.copy_bytes,
                    reuse_bytes: found.reuse_bytes,
                    free_bytes: found.free_bytes,
                    tracks_new: found.tracks_new,
                    tracks_changed: found.tracks_changed,
                    tracks_kept: found.tracks_kept,
                    tracks_removed: found.tracks_removed,
                    tracks_missing: found.tracks_missing,
                    approximate: approximate || found.approximate,
                }
            })
            .collect())
    })
    .await
}

/// Export Track: puts tracks on a stick on their own, in no playlist,
/// beside what the stick's record says it holds — its playlists, synced
/// again from the library, and the tracks put there this way before.
#[tauri::command]
#[allow(clippy::too_many_arguments, reason = "USB export IPC fields captured as one immutable job")]
pub async fn export_tracks_to_device<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    tracks: Vec<String>,
    destination: String,
    defaults: Option<crate::device_settings::StickDefaultsDto>,
    compatibility_format: Option<rbl_export::CompatibilityFormat>,
    xdj_r1_support: Option<bool>,
    binding: Option<DirectExportBinding>,
) -> AppResult<ExportReportDto> {
    let library = direct_export_library(&state, binding.as_ref())?;
    let share = state.share_root();
    let state = Arc::clone(&state);
    let progress_app = app.clone();
    let report = blocking("export_tracks_to_device", move || {
        let stick = std::path::Path::new(&destination);
        let volume = direct_export_volume(stick, binding.as_ref())?;
        let mut reservation = reserve_export(&progress_app, stick, volume)?;
        reservation.xdj_r1_support = xdj_r1_support.unwrap_or(false);
        reservation.catalog_revision = binding.as_ref().map(|binding| binding.catalog_revision.clone());
        reservation.check_catalog(stick)?;
        let selection = track_export_selection(&state, &library, &share, stick, reservation.volume()?, &tracks)?;
        if binding.is_some() { direct_export_library(&state, binding.as_ref())?; }
        write_export_registered(&progress_app, stick, &selection, defaults.as_ref(), compatibility_format, &reservation)
    })
    .await?;
    let _ = tauri::Emitter::emit(&app, "export:done", &report);
    Ok(report)
}

/// What Export Track writes to `stick`: what it already holds, with
/// `tracks` added in no playlist. Reads only; the export that follows recovers
/// the stick bound to the same reserved `volume`, which is checked here first.
fn track_export_selection(
    state: &AppState,
    library: &rbl_index::Library,
    share: &std::path::Path,
    stick: &std::path::Path,
    volume: &rbl_core::durable::VolumeIdentity,
    tracks: &[String],
) -> AppResult<ExportSelection> {
    check_reserved_stick(volume, stick)?;
    let (playlists, histories, automatic) = held_with_histories(state, library, stick)?;
    // Another library's record names its own content IDs, as in `held_on_stick`.
    // An unreadable id is an error and no id owns nothing, never 0 matching a
    // legacy manifest's 0 (#774).
    let db_id = state.read_db(|db| rbl_db::export_info::db_id(db.connection())).map_err(write_error)?;
    let mut loose = rbl_export::Manifest::load(stick)
        .filter(|_| db_id != 0)
        .and_then(|mut manifest| {
            manifest.verify_legacy_owner(stick, db_id);
            (manifest.db_id == db_id).then_some(manifest.loose)
        })
        .unwrap_or_default();
    for id in tracks.iter().filter_map(|t| t.parse::<u64>().ok()) {
        if !loose.contains(&id) {
            loose.push(id);
        }
    }
    let mut selection = ExportSelection::from_sources(state, library, share, &playlists, &histories, &loose, automatic)?;
    selection.keep_unlisted = true;
    Ok(selection)
}

/// What a stick was last synced with, and what it holds.
///
/// The Sync Manager ticks a stick's last selection back on when the stick
/// is ticked, so a weekly sync is two clicks rather than a hunt through the
/// tree. That comes from our manifest, or failing that from the sync record
/// rekordbox leaves (`playlists3.sync`), which names the playlists by their
/// library ids — so a stick rekordbox synced from this library offers its
/// selection too, and its "Automatic synchronization" tick. What it holds
/// comes from `export.pdb` itself, whoever wrote it, because that is what
/// the player will show.
#[tauri::command]
pub async fn device_sync_state(state: State<'_, Arc<AppState>>, path: String) -> AppResult<DeviceSyncStateDto> {
    let library = state.library().ok();
    let state = Arc::clone(&state);
    blocking("device_sync_state", move || {
        let mount = std::path::Path::new(&path);
        let _lease = rbl_core::durable::read_lease(mount).map_err(|e| AppError::internal(e.to_string()))?;
        if rbl_export::recovery_pending(mount) { return Err(AppError::internal("This USB needs recovery. Sync it before browsing or ejecting it.")); }
        if !mount.is_dir() {
            return Err(AppError::new(ErrorKind::NotFound, "That device is no longer connected."));
        }
        let libraries = crate::usb_import::library_trees(mount)?;
        let manifest = rbl_export::Manifest::load(mount);
        let db_id = if manifest.is_some() || rbl_export::sync_record::read(mount).is_some() {
            state.read_db(|db| rbl_db::export_info::db_id(db.connection())).map_err(write_error)?
        } else {
            0
        };
        let ours = sync_selection_receipt(mount, db_id, manifest.as_ref());
        let mut selected: Vec<SyncPlaylistDto> = manifest
            .and_then(|mut manifest| {
                manifest.verify_legacy_owner(mount, db_id);
                (manifest.db_id == db_id && db_id != 0).then_some(manifest)
            })
            .map(|manifest| {
                manifest
                    .playlists
                    .into_iter()
                    .filter(|p| !p.folder && !p.device_only && p.library_id != 0)
                    .map(|playlist| SyncPlaylistDto {
                        library_id: playlist.library_id.to_string(),
                        name: playlist.name,
                    })
                    .collect()
            })
            .unwrap_or_default();
        if selected.is_empty() {
            if let (Some(record), Some(library)) = (ours.as_ref(), library.as_ref()) {
                let playlists = library.playlists();
                selected = record
                    .ticked
                    .iter()
                    .filter_map(|&id| {
                        let index = playlists.index_of(id)?;
                        Some(SyncPlaylistDto { library_id: id.to_string(), name: playlists.name(index).to_owned() })
                    })
                    .collect();
            }
        }
        let catalog = rbl_export::catalogs::inspect(mount);
        Ok(DeviceSyncStateDto {
            selected,
            on_device: playlists_on_device(mount),
            libraries,
            catalog_state: catalog.state,
            catalog_differences: catalog.differences,
            automatic: ours.is_some_and(|r| r.automatic),
        })
    })
    .await
}

/// A later rekordbox sync can update only one format's receipt. Use the
/// same ownership evidence for the selection and its automatic flag.
fn sync_selection_receipt(
    stick: &std::path::Path, db_id: u64, manifest: Option<&rbl_export::Manifest>,
) -> Option<rbl_export::SyncRecord> {
    rbl_export::sync_record::read_for_owner(stick, db_id).or_else(|| {
        rbl_export::sync_record::read_after_resync(stick, db_id, manifest?.db_id)
    })
}

fn sync_source_for_stick<'a>(
    stick: &std::path::Path, sync: &'a rbl_export::SyncSource,
) -> std::borrow::Cow<'a, rbl_export::SyncSource> {
    let manifest = rbl_export::Manifest::load(stick);
    let automatic = sync_selection_receipt(stick, sync.db_id, manifest.as_ref()).is_some_and(|r| r.automatic);
    if automatic == sync.automatic {
        std::borrow::Cow::Borrowed(sync)
    } else {
        std::borrow::Cow::Owned(rbl_export::SyncSource { automatic, ..sync.clone() })
    }
}

/// The playlist names in a stick's `export.pdb`, in tree order, folders
/// left out. Empty when there is no export or it does not parse: a stick
/// that cannot be read holds nothing the window can name.
fn playlists_on_device(mount: &std::path::Path) -> Vec<String> {
    let pdb = rbl_devices::settings::export_root(mount).join("rekordbox/export.pdb");
    let Ok(bytes) = std::fs::read(&pdb) else { return Vec::new() };
    let Ok(parsed) = rbl_pdb::Pdb::parse(&bytes) else { return Vec::new() };
    let Some(table) = parsed.table(rbl_pdb::PageType::PlaylistTree) else { return Vec::new() };
    let mut nodes = parsed.playlist_nodes(table);
    nodes.sort_by_key(|node| (node.parent_id, node.sort_order));
    nodes.into_iter().filter(|node| !node.is_folder).map(|node| node.name).collect()
}

/// A My Tag row as the export takes it.
pub(crate) fn source_my_tag(tag: &rbl_db::export_info::MyTagRow) -> rbl_export::SourceMyTag {
    rbl_export::SourceMyTag {
        id: tag.id.parse().unwrap_or(0),
        seq: u32::try_from(tag.seq.max(0)).unwrap_or(u32::MAX),
        name: tag.name.clone(),
        attribute: u8::try_from(tag.attribute.clamp(0, 255)).unwrap_or(0),
        parent: tag.parent.parse().unwrap_or(0),
    }
}

/// What an export is asked to write: the tracks, the playlists that name
/// them by index, and the library's My Tags. Built once and written to as
/// many sticks as asked.
#[derive(Clone)]
pub(crate) struct ExportSelection {
    pub tracks: Vec<rbl_export::SourceTrack>,
    pub playlists: Vec<rbl_export::SourcePlaylist>,
    invalid_playlist_timestamps: std::collections::BTreeSet<u64>,
    /// Every My Tag of the library, listed on the stick whole as rekordbox
    /// lists them.
    pub my_tags: Vec<rbl_export::SourceMyTag>,
    /// What the stick's sync record names: the library and its tree.
    pub sync: rbl_export::SyncSource,
    /// Add to what the stick holds (Export Playlist, Export Track) rather
    /// than make it hold exactly this (a SYNC): see
    /// [`rbl_export::ExportOptions::keep_unlisted`].
    pub keep_unlisted: bool,
    /// The History sessions (`djmdHistory.ID`) written as playlists of their
    /// own, kept so a selection rebuilt for a stick still carries them.
    pub histories: Vec<u64>,
    /// The library's eight colour names, 1 to 8: what a stick with no
    /// `exportLibrary.db` is given. A stick that has one keeps its own.
    pub color_names: Vec<String>,
}

/// The wire id Export Playlist sends for a History session. A history is not
/// a library playlist and its numeric id may equal a playlist's, so the two
/// never share a bare number.
pub(crate) const HISTORY_EXPORT_PREFIX: &str = "history:";

/// What exporting the folder at `folder` writes, in tree order: the
/// playlists (plain and intelligent) under it at any depth, and the folder
/// itself with every folder under it, so empty ones keep their place.
fn folder_contents(playlists: &rbl_index::Playlists, folder: usize) -> (Vec<usize>, Vec<usize>) {
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); playlists.len()];
    for index in 0..playlists.len() {
        if let Some(parent) = playlists.parent.get(index).copied().filter(|&p| p != rbl_index::NO_ID) {
            if let Some(bucket) = children.get_mut(parent as usize) {
                bucket.push(index);
            }
        }
    }
    let (mut leaves, mut folders) = (Vec::new(), Vec::new());
    // Iterative, with a visited set, as the tree builder is: a corrupt
    // parent cycle must not loop forever.
    let mut visited = vec![false; playlists.len()];
    let mut stack = vec![folder];
    while let Some(index) = stack.pop() {
        match visited.get_mut(index) {
            Some(seen) if !*seen => *seen = true,
            _ => continue,
        }
        if playlists.is_folder(index) {
            folders.push(index);
            if let Some(under) = children.get(index) {
                stack.extend(under.iter().rev());
            }
        } else {
            leaves.push(index);
        }
    }
    (leaves, folders)
}

/// Each playlist and folder id's place in the tree read top to bottom: a
/// folder, then what is inside it, each level in `Seq` order (a tie by row).
fn tree_rank(playlists: &rbl_index::Playlists) -> std::collections::HashMap<u64, usize> {
    let mut children: std::collections::HashMap<u32, Vec<usize>> = std::collections::HashMap::new();
    for index in 0..playlists.len() {
        let parent = playlists.parent.get(index).copied().unwrap_or(rbl_index::NO_ID);
        children.entry(parent).or_default().push(index);
    }
    for siblings in children.values_mut() {
        siblings.sort_by_key(|&i| (playlists.seq.get(i).copied().unwrap_or(0), i));
    }
    let mut rank = std::collections::HashMap::new();
    let mut visited = vec![false; playlists.len()];
    let mut stack: Vec<usize> = children.get(&rbl_index::NO_ID).map(|c| c.iter().rev().copied().collect()).unwrap_or_default();
    while let Some(index) = stack.pop() {
        match visited.get_mut(index) {
            Some(seen) if !*seen => *seen = true,
            _ => continue,
        }
        rank.insert(playlists.ids.get(index).copied().unwrap_or(0), rank.len());
        if let Some(under) = u32::try_from(index).ok().and_then(|i| children.get(&i)) {
            stack.extend(under.iter().rev());
        }
    }
    rank
}

impl ExportSelection {
    /// The union of these playlists, each track read once however many of
    /// them hold it. Ids are the tree's numeric playlist ids. An intelligent
    /// playlist is exported as what its rule admits now, which is what
    /// rekordbox writes to a stick for one too. A folder stands for every
    /// playlist under it, and goes on the stick as a folder with them inside.
    pub(crate) fn from_playlists(
        state: &AppState,
        library: &rbl_index::Library,
        share: &std::path::Path,
        playlist_ids: &[String],
        // Written into the stick's sync record: whether it is to be synced
        // again, on its own, when it is next plugged in.
        automatic: bool,
    ) -> AppResult<Self> {
        Self::from_playlists_and_tracks(state, library, share, playlist_ids, &[], automatic)
    }

    /// [`from_playlists`](Self::from_playlists) with tracks that go on the
    /// stick in no playlist: what Export Track put there, and what a
    /// stick's record says was put there before.
    pub(crate) fn from_playlists_and_tracks(
        state: &AppState,
        library: &rbl_index::Library,
        share: &std::path::Path,
        playlist_ids: &[String],
        loose: &[u64],
        automatic: bool,
    ) -> AppResult<Self> {
        Self::from_sources(state, library, share, playlist_ids, &[], loose, automatic)
    }

    /// [`from_playlists_and_tracks`](Self::from_playlists_and_tracks) with
    /// History sessions, each a plain playlist named for the session that
    /// holds its tracks in play order. A session is not in the library's
    /// playlist tree, so it carries no library id (0, as a stick's own
    /// playlist does), sits at the stick's root and is matched again by name
    /// on the next export. A year or month folder holds no tracks and is
    /// refused. [ASSUME] rekordbox names the exported playlist for the
    /// session [UNKNOWN: physical-device and rekordbox output not observed].
    pub(crate) fn from_sources(
        state: &AppState,
        library: &rbl_index::Library,
        share: &std::path::Path,
        playlist_ids: &[String],
        history_ids: &[u64],
        loose: &[u64],
        automatic: bool,
    ) -> AppResult<Self> {
        let _editing = state.edit_gate.lock();
        let _analysis = state.analysis_write.lock();
        // Named first and read after: `source_rows` takes the playlists
        // itself, so the guard is let go before it is asked.
        let mut named: Vec<(u64, String, rbl_index::TrackSource)> = Vec::with_capacity(playlist_ids.len());
        // Folders asked for by name, kept on the stick even when nothing
        // under them is a playlist.
        let mut chosen_folders: Vec<u64> = Vec::new();
        {
            let playlists = library.playlists();
            let mut seen = std::collections::HashSet::new();
            for id in playlist_ids {
                let Some(index) = id.parse::<u64>().ok().and_then(|numeric| playlists.index_of(numeric)) else {
                    return Err(AppError::new(ErrorKind::NotFound, "That playlist is not in the library."));
                };
                // A folder has no tracks of its own: exported as a playlist
                // it would land on the stick empty.
                let (leaves, folders) = if playlists.is_folder(index) {
                    folder_contents(&playlists, index)
                } else {
                    (vec![index], Vec::new())
                };
                chosen_folders.extend(folders.into_iter().filter_map(|folder| playlists.ids.get(folder).copied()));
                for index in leaves {
                    if !seen.insert(index) {
                        continue;
                    }
                    let source = if playlists.is_smart(index) {
                        rbl_index::TrackSource::SmartPlaylist(index)
                    } else {
                        rbl_index::TrackSource::Playlist(index)
                    };
                    named.push((playlists.ids.get(index).copied().unwrap_or(0), playlists.name(index).to_owned(), source));
                }
            }
        }
        let mut rows_of: Vec<Vec<u32>> = named.iter().map(|(_, _, source)| library.source_rows(source)).collect();
        let mut sessions: Vec<(u64, String, Vec<u32>)> = Vec::with_capacity(history_ids.len());
        {
            let histories = library.histories();
            let mut seen = std::collections::HashSet::new();
            for &id in history_ids {
                let Some(index) = histories.index_of(id) else {
                    return Err(AppError::new(ErrorKind::NotFound, "That history is not in the library."));
                };
                if histories.is_folder(index) {
                    return Err(AppError::new(ErrorKind::Conflict, "Choose a single history to export, not a year or month."));
                }
                if !seen.insert(index) {
                    continue;
                }
                let name = histories.name(index).trim();
                let name = if name.is_empty() { format!("History {id}") } else { name.to_owned() };
                sessions.push((id, name, histories.members.get(index).cloned().unwrap_or_default()));
            }
        }
        let history_start = rows_of.len();
        rows_of.extend(sessions.iter().map(|(_, _, rows)| rows.clone()));
        // A loose track the library no longer has is left off without a
        // word: the stick's record outlives the track.
        let loose_rows: Vec<u32> = loose.iter().filter_map(|&id| library.row_of_id(id)).collect();

        // What the index does not hold: the My Tags, and the other places a
        // cloud-synced file may be. One read for the whole selection.
        let ids: Vec<String> = rows_of
            .iter()
            .flatten()
            .chain(loose_rows.iter())
            .map(|&row| library.ids.get(row as usize).copied().unwrap_or(0).to_string())
            .collect::<std::collections::BTreeSet<_>>().into_iter().collect();
        // When each plain playlist's entries last changed, which a stick
        // rekordbox synced keeps in its record (#471).
        let plain: Vec<u64> = named.iter().filter(|(_, _, source)| matches!(source, rbl_index::TrackSource::Playlist(_))).map(|(id, _, _)| *id).collect();
        let (my_tags, extras, (db_id, cloud_db_id), entries_changed) = state
            .read_db(|db| {
                let conn = db.connection();
                Ok((
                    rbl_db::export_info::my_tags(conn)?,
                    rbl_db::export_info::track_extras(conn, &ids)?,
                    (rbl_db::export_info::db_id(conn)?, rbl_db::export_info::cloud_db_id(conn)?),
                    rbl_db::export_info::playlist_entries_changed(conn, &plain)?,
                ))
            })
            .map_err(write_error)?;
        // A library with no id cannot own a stick: a sync would record 0, which
        // every ownership match reads as a legacy or unowned stick (#774).
        if db_id == 0 {
            return Err(AppError::new(ErrorKind::Conflict, "This library has no id, so it cannot be synced to a USB. Open it in rekordbox once, then try again."));
        }
        // The whole tree goes along; the record keeps the ticked playlists
        // and the folders above them.
        let tree = {
            let playlists = library.playlists();
            (0..playlists.len())
                .map(|index| rbl_export::SyncNode {
                    id: playlists.ids.get(index).copied().unwrap_or(0),
                    parent: match playlists.parent.get(index).copied() {
                        Some(parent) if parent != rbl_index::NO_ID => {
                            playlists.ids.get(parent as usize).copied().unwrap_or(0)
                        }
                        _ => 0,
                    },
                    attribute: playlists.attribute.get(index).copied().unwrap_or(0),
                })
                .collect()
        };
        let sync = rbl_export::SyncSource { db_id, tree, automatic, cloud_db_id };
        let my_tags: Vec<rbl_export::SourceMyTag> = my_tags.iter().map(source_my_tag).collect();

        let hot_cue_colour = state.hot_cue_colour();
        let mut tracks: Vec<rbl_export::SourceTrack> = Vec::new();
        let mut position: std::collections::HashMap<u32, usize> = std::collections::HashMap::new();
        let mut source_playlists = Vec::with_capacity(named.len());
        let named: Vec<(u64, u64, String)> = named.into_iter().map(|(id, name, _)| (id, 0, name))
            .chain(sessions.into_iter().map(|(history, name, _)| (0, history, name))).collect();
        for (at, ((id, history_id, name), rows)) in named.into_iter().zip(rows_of).enumerate() {
            let session = at >= history_start;
            let mut track_indices = Vec::with_capacity(rows.len());
            for row in rows {
                let at = if let Some(at)=position.get(&row) { *at } else {
                    let content = library.ids.get(row as usize).copied().unwrap_or(0).to_string();
                    let extra = extras.get(&content).cloned().unwrap_or_default();
                    tracks.push(source_track(library, share, row, &extra, hot_cue_colour));
                    let at=tracks.len()-1; position.insert(row,at); at
                };
                track_indices.push(at);
            }
            let entries_changed_ms = if session { None } else { entries_changed.latest.get(&id).copied() };
            source_playlists.push(rbl_export::SourcePlaylist { device_id: 0, device_only: false, parent_id: 0, folder: false, id, history_id, name, track_indices, entries_changed_ms });
        }
        for row in loose_rows {
            if let std::collections::hash_map::Entry::Vacant(entry) = position.entry(row) {
                let content = library.ids.get(row as usize).copied().unwrap_or(0).to_string();
                let extra = extras.get(&content).cloned().unwrap_or_default();
                tracks.push(source_track(library, share, row, &extra, hot_cue_colour));
                entry.insert(tracks.len() - 1);
            }
        }
        // Include ancestors as actual folder rows in both USB databases.
        let tree_view = library.playlists();
        let mut ancestors = std::collections::HashSet::new();
        for p in &mut source_playlists {
            p.parent_id = sync.tree.iter().find(|n| n.id == p.id).map_or(0, |n| n.parent);
            let mut parent = p.parent_id;
            while parent != 0 && ancestors.insert(parent) {
                parent = sync.tree.iter().find(|n| n.id == parent).map_or(0, |n| n.parent);
            }
        }
        for folder in chosen_folders {
            let mut next = folder;
            while next != 0 && ancestors.insert(next) {
                next = sync.tree.iter().find(|n| n.id == next).map_or(0, |n| n.parent);
            }
        }
        let mut folders = Vec::new();
        for id in ancestors {
            let Some(index) = tree_view.index_of(id) else { return Err(AppError::internal("Missing playlist ancestor")); };
            folders.push(rbl_export::SourcePlaylist { device_id: 0, device_only: false, id, history_id: 0, name: tree_view.name(index).to_owned(), parent_id: sync.tree.iter().find(|n| n.id == id).map_or(0, |n| n.parent), folder: true, track_indices: Vec::new(), entries_changed_ms: None });
        }
        folders.append(&mut source_playlists);
        source_playlists = folders;
        // The library tree's own order, folders and playlists as the tree
        // lists them: the exporter numbers siblings in the order given, and
        // the ancestors were gathered in id order (#315).
        let rank = tree_rank(&tree_view);
        source_playlists.sort_by_key(|p| rank.get(&p.id).copied().unwrap_or(usize::MAX));
        let color_names = library.color_names().iter().map(|&name| name.to_owned()).collect();
        Ok(Self { tracks, playlists: source_playlists, invalid_playlist_timestamps: entries_changed.invalid_storage, my_tags, sync, keep_unlisted: false, histories: history_ids.to_vec(), color_names })
    }

    /// This selection with the loose tracks a stick's record names added,
    /// so a sync keeps what Export Track put there unless cleanup is enabled.
    /// Cleanup uses the playlist selection alone; the exporter removes only
    /// stale manifest-owned files after publishing the new databases. The selection itself
    /// when the record names none it does not already hold.
    ///
    /// It first recovers an interrupted export on `destination`, so it takes
    /// the `volume` the job reserved and refuses a mount path that vanished or
    /// now names another disk before locking or replaying anything there. It
    /// first runs `rbl_export::check_my_tags_before_recovery`, so a catalog
    /// the recovery would leave with a My Tag the sync cannot describe is
    /// refused with the journal untouched. The read-only Sync Manager estimate uses [`Self::for_stick_inspected`]
    /// with no volume and recovers nothing (#662).
    #[cfg(test)]
    pub(crate) fn for_stick_bound<'a>(
        &'a self,
        state: &AppState,
        library: &rbl_index::Library,
        share: &std::path::Path,
        destination: &std::path::Path,
        delete_unlisted_music: bool,
        volume: &rbl_core::durable::VolumeIdentity,
    ) -> AppResult<std::borrow::Cow<'a, Self>> {
        self.for_stick_inspected(state, library, share, destination, delete_unlisted_music, Some(volume))
    }

    /// `recover_with` is the reserved volume when this may recover the stick,
    /// and `None` for a read-only preview that must not touch it.
    fn for_stick_inspected<'a>(
        &'a self, state: &AppState, library: &rbl_index::Library, share: &std::path::Path,
        destination: &std::path::Path, delete_unlisted_music: bool,
        recover_with: Option<&rbl_core::durable::VolumeIdentity>,
    ) -> AppResult<std::borrow::Cow<'a, Self>> {
        // The My Tag gate before the first thing here that can recover the
        // stick: recovery may publish or restore a catalog the sync could
        // then not describe, and the export's own check would come too late.
        if let Some(volume) = recover_with {
            rbl_export::check_my_tags_before_recovery(destination, &self.my_tags, Some(volume)).map_err(|e| sync_error(&e))?;
        }
        if let Some(volume) = recover_with {
            rbl_export::recover_bound(destination, volume).map_err(|e| AppError::internal(e.to_string()))?;
        }
        if delete_unlisted_music {
            return Ok(std::borrow::Cow::Borrowed(self));
        }
        let recorded = rbl_export::Manifest::load(destination)
            .and_then(|mut manifest| {
                manifest.verify_legacy_owner(destination, self.sync.db_id);
                (manifest.db_id == self.sync.db_id).then_some(manifest.loose)
            })
            .unwrap_or_default();
        let held: std::collections::HashSet<u64> = self.tracks.iter().map(|t| t.id).collect();
        let missing: Vec<u64> = recorded.into_iter().filter(|id| !held.contains(id)).collect();
        if missing.is_empty() {
            return Ok(std::borrow::Cow::Borrowed(self));
        }
        // A History session has no library id; it is rebuilt from `histories`.
        let playlist_ids: Vec<String> = self.playlists.iter().filter(|p| !p.folder && p.id != 0).map(|p| p.id.to_string()).collect();
        let loose: Vec<u64> = self
            .tracks
            .iter()
            .enumerate()
            .filter(|(index, _)| !self.playlists.iter().any(|p| p.track_indices.contains(index)))
            .map(|(_, t)| t.id)
            .chain(missing)
            .collect();
        let mut kept = Self::from_sources(state, library, share, &playlist_ids, &self.histories, &loose, self.sync.automatic)?;
        kept.keep_unlisted = self.keep_unlisted;
        Ok(std::borrow::Cow::Owned(kept))
    }
}

/// One library row as the export wants it, analysis read from the share
/// tree, and what the index does not hold from `extra`. Its uncoloured hot
/// cues take `hot_cue_colour`'s colours, as rekordbox's export does.
fn source_track(
    library: &rbl_index::Library,
    share: &std::path::Path,
    row: u32,
    extra: &rbl_db::export_info::TrackExtras,
    hot_cue_colour: rbl_anlz::cues::HotCueColourType,
) -> rbl_export::SourceTrack {
    let i = row as usize;
    // What analysis wrote, from the row as it is now: an analysis run
    // re-reads the index only once it is over, and a sync made during one
    // must not take the tracks it has analysed as unanalysed (#309).
    let analysed = extra.analysis.as_ref();
    let analysis_path = analysed.map_or_else(|| library.analysis_path.get(i), |a| a.analysis_path.as_str());
    let artwork_path = analysed.map_or_else(|| library.artwork_path.get(i), |a| a.artwork_path.as_str());
    let folder_path = library.effective_path(row);
    // A Spotify row can store a CDN URL in ImagePath. It is not a local
    // cover to probe under the share directory during export.
    let remote_spotify_artwork = rbl_export::incremental::is_spotify_track_uri(&folder_path)
        && tauri::Url::parse(artwork_path).is_ok_and(|url| {
            url.scheme() == "https"
                && url.domain().is_some_and(|domain| {
                    domain.ends_with(".scdn.co") || domain.ends_with(".spotifycdn.com")
                })
                && url.username().is_empty()
                && url.password().is_none()
                && url.path().strip_prefix("/image/").is_some_and(|image| !image.is_empty())
        });
    let artwork = Some(artwork_path)
        .filter(|p| !p.is_empty() && !remote_spotify_artwork)
        .map(|p| share.join(p.trim_start_matches(['/', '\\'])));
    rbl_export::SourceTrack {
        cues: Some(extra.cues.iter().map(|cue| rbl_anlz::cues::ExportCue {
            default_colour: hot_cue_colour.export_default(cue),
            ..cue.clone()
        }).collect()),
        metadata: extra.metadata.clone(),
        device: None,
        master_origin: extra.master_origin,
        // The content id is how a second export to the same stick
        // recognises a track it has already written.
        id: library.ids.get(i).copied().unwrap_or(0),
        source_path: source_audio(&folder_path, &extra.alternate_paths),
        artwork,
        my_tags: extra.my_tags.iter().filter_map(|t| t.parse().ok()).collect(),
        title: library.title.get(i).to_owned(),
        artist: library.artist_name(row).to_owned(),
        album: library.album_name(row).to_owned(),
        genre: library.genre_name(row).to_owned(),
        label: library.label_name(row).to_owned(),
        key: analysed.map_or_else(|| library.key_name(row).to_owned(), |a| a.key.clone()),
        comment: library.comment.get(i).to_owned(),
        date_added: library.date_added.get(i).to_owned(),
        release_date: library.release_date.get(i).to_owned(),
        bpm_x100: analysed.map_or_else(|| library.bpm_x100.get(i).copied().unwrap_or(0), |a| a.bpm_x100),
        duration_sec: u16::try_from(analysed.map_or_else(|| library.length_sec.get(i).copied().unwrap_or(0), |a| a.length_sec)).unwrap_or(u16::MAX),
        rating: library.rating.get(i).copied().unwrap_or(0),
        color_id: library.color.get(i).copied().unwrap_or(0),
        bitrate: library.bitrate.get(i).copied().unwrap_or(0),
        sample_rate: library.sample_rate.get(i).copied().unwrap_or(0),
        file_size: library.file_size.get(i).copied().unwrap_or(0),
        year: library.year.get(i).copied().unwrap_or(0),
        analysis: Vec::new(),
        analysis_source: (!analysis_path.is_empty()).then(|| share.join(analysis_path.trim_start_matches(['/', '\\']))),
        source_unavailable: false,
        fallback: None,
        prepared_audio: None,
        preparation_error: None,
        retained_reason: None,
        cache_bypass: false,
    }
}

/// Writes a selection to one destination and reads it back.
///
/// Runs inside a `blocking` closure: it copies audio over USB.
static EXPORT_PROGRESS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String, ExportProgressDto>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));
static EXPORT_CANCEL: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String, Arc<std::sync::atomic::AtomicBool>>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));
static EXPORT_CACHE: std::sync::LazyLock<rbl_export::cache::PreparationCache> = std::sync::LazyLock::new(|| {
    let cache = rbl_export::cache::PreparationCache::new(rbl_backup::state_dir().join("cache/usb-export"));
    if let Err(error) = cache.prune(8 * 1024 * 1024 * 1024) { tracing::warn!(%error, "could not prune export cache"); }
    cache
});
static NEXT_EXPORT_JOB: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

struct ExportReservation<R: tauri::Runtime> {
    app: tauri::AppHandle<R>, path: String, id: String,
    cancel: Arc<std::sync::atomic::AtomicBool>, started: std::time::Instant,
    volume: Option<rbl_core::durable::VolumeIdentity>,
    verify_all: bool,
    xdj_r1_support: bool,
    preserve_automatic_sync: bool,
    catalog_revision: Option<String>,
}

impl<R: tauri::Runtime> ExportReservation<R> {
    /// The volume this job reserved. Every stick-touching step before the
    /// export proper (selection, recovery) takes it, so none can run by path alone.
    fn volume(&self) -> AppResult<&rbl_core::durable::VolumeIdentity> {
        self.volume.as_ref().ok_or_else(|| AppError::internal("The export has finished."))
    }

    fn check(&self, destination: &std::path::Path) -> AppResult<()> {
        if self.cancel.load(std::sync::atomic::Ordering::Relaxed) { return Err(AppError::new(ErrorKind::Cancelled, "Export cancelled.")); }
        self.volume.as_ref().ok_or_else(|| AppError::internal("The export has finished."))?
            .check(destination).map_err(|e| AppError::new(ErrorKind::NotFound, e.to_string()))
    }

    fn check_catalog(&self, destination: &std::path::Path) -> AppResult<()> {
        self.check(destination)?;
        rbl_export::check_catalog_revision(destination, self.catalog_revision.as_deref()).map_err(|error| sync_error(&error))
    }
}

impl<R: tauri::Runtime> Drop for ExportReservation<R> {
    fn drop(&mut self) {
        if let Ok(mut controls) = EXPORT_CANCEL.lock() {
            if controls.get(&self.path).is_some_and(|c| Arc::ptr_eq(c, &self.cancel)) { controls.remove(&self.path); }
            if controls.is_empty() {
                if let Err(error) = EXPORT_CACHE.prune(8 * 1024 * 1024 * 1024) { tracing::warn!(%error, "could not prune export cache"); }
            }
        }
        if let Ok(mut jobs) = EXPORT_PROGRESS.lock() {
            if let Some(job) = jobs.get_mut(&self.path).filter(|j| j.job_id == self.id && !matches!(j.state, "done" | "failed" | "cancelled")) {
                job.state = if self.cancel.load(std::sync::atomic::Ordering::Relaxed) { "cancelled" } else { "failed" };
                job.sequence += 1; job.can_cancel = false;
                let _ = tauri::Emitter::emit(&self.app, "export:progress", job.clone());
            }
        }
    }
}

/// Refuses a `stick` path that vanished or no longer names the reserved
/// `volume`, before anything is read from or recovered on it.
fn check_reserved_stick(volume: &rbl_core::durable::VolumeIdentity, stick: &std::path::Path) -> AppResult<()> {
    volume.check(stick).map_err(|e| AppError::new(ErrorKind::NotFound, "That device is no longer connected.").with_detail(e.to_string()))?;
    if !stick.is_dir() {
        return Err(AppError::new(ErrorKind::NotFound, "That device is no longer connected."));
    }
    Ok(())
}

/// The estimate error for a drive the OS lists but refuses this app, or
/// `None` when its root opens (or is missing, which is not "denied"). The drive
/// is listed without any permission, so a refused one reaches the estimate
/// looking fine (#803).
fn refused_destination_error(destination: &std::path::Path) -> Option<rbl_export::ExportError> {
    rbl_devices::access_denied(destination).then(|| rbl_export::ExportError::Io(
        std::io::Error::new(std::io::ErrorKind::PermissionDenied, rbl_devices::access_denied_message()),
    ))
}

fn capture_export_volume(destination: &std::path::Path) -> AppResult<rbl_core::durable::VolumeIdentity> {
    if rbl_devices::access_denied(destination) {
        return Err(AppError::new(ErrorKind::ReadOnly, rbl_devices::access_denied_message()));
    }
    if !destination.is_dir() {
        return Err(AppError::new(ErrorKind::NotFound, "That device is no longer connected. It may have been unplugged or renamed."));
    }
    rbl_core::durable::VolumeIdentity::capture(destination).map_err(|e| {
        // Opening the root is the first thing a sync does to the drive, so a
        // refusal by the OS surfaces here as an unexplained "Operation not
        // permitted" unless it is named (#803).
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            AppError::new(ErrorKind::ReadOnly, rbl_devices::access_denied_message()).with_detail(e.to_string())
        } else {
            AppError::new(ErrorKind::NotFound, e.to_string())
        }
    })
}

/// The library and volume that an interactive direct export reviewed before
/// pausing. Retain the same mount handle through normal export reservation.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectExportBinding {
    volume_id: String,
    library_context: String,
    catalog_revision: String,
}

fn direct_export_library(
    state: &AppState,
    binding: Option<&DirectExportBinding>,
) -> AppResult<Arc<rbl_index::Library>> {
    bound_export_library(state, binding.map(|binding| binding.library_context.as_str()))
}

fn bound_export_library(state: &AppState, expected: Option<&str>) -> AppResult<Arc<rbl_index::Library>> {
    let Some(expected) = expected else { return state.library(); };
    let (library, context) = state.playlist_tree_snapshot()?;
    if context.as_deref() != Some(expected) {
        return Err(AppError::new(ErrorKind::Conflict, "The library changed while this export was waiting."));
    }
    Ok(library)
}

fn direct_export_volume(
    destination: &std::path::Path,
    binding: Option<&DirectExportBinding>,
) -> AppResult<Option<rbl_core::durable::VolumeIdentity>> {
    let Some(binding) = binding else { return Ok(None); };
    let volume = capture_export_volume(destination)?;
    if !rbl_devices::list().iter().any(|device| {
        device.mount_point == destination && device.volume_id == binding.volume_id
    }) {
        return Err(AppError::new(ErrorKind::NotFound, "The selected USB device changed. Select it again."));
    }
    check_reserved_stick(&volume, destination)?;
    Ok(Some(volume))
}

fn capture_sync_destinations(
    destinations: &[String],
    external_mounts: impl FnOnce() -> std::collections::HashSet<std::path::PathBuf>,
) -> Vec<AppResult<rbl_core::durable::VolumeIdentity>> {
    // Keep the same directory handles from before enumeration through export.
    // The mount path can be reused between the scan and job reservation.
    let paths = destinations.iter().map(std::path::Path::new);
    let captured: Vec<_> = paths.clone().map(capture_export_volume).collect();
    let external_mounts = external_mounts();
    paths.zip(captured).map(|(path, volume)| {
        let volume = volume?;
        if !external_mounts.contains(path) {
            return Err(AppError::new(ErrorKind::NotFound, "The selected sync destination is not a connected external drive."));
        }
        volume.check(path).map_err(|e| AppError::new(ErrorKind::NotFound, e.to_string()))?;
        Ok(volume)
    }).collect()
}

fn reserve_export<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    destination: &std::path::Path,
    verified_volume: Option<rbl_core::durable::VolumeIdentity>,
) -> AppResult<ExportReservation<R>> {
    if rbl_db::is_rekordbox_app_running() { return Err(AppError::new(ErrorKind::ReadOnly, "Quit rekordbox before syncing this USB.")); }
    let volume = match verified_volume {
        Some(volume) => volume,
        None => capture_export_volume(destination)?,
    };
    let path = destination.to_string_lossy().into_owned();
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let id = NEXT_EXPORT_JOB.fetch_add(1, std::sync::atomic::Ordering::Relaxed).to_string();
    let mut controls = EXPORT_CANCEL.lock().map_err(|e| AppError::internal(e.to_string()))?;
    if controls.keys().any(|active| active == &path || rbl_core::durable::same_root(std::path::Path::new(active), destination).unwrap_or(false)) {
        return Err(AppError::new(ErrorKind::Busy, "An export to this device is already running."));
    }
    let mut jobs = EXPORT_PROGRESS.lock().map_err(|e| AppError::internal(e.to_string()))?;
    if controls.is_empty() { jobs.clear(); }
    controls.insert(path.clone(), Arc::clone(&cancel));
    let progress = ExportProgressDto { path: path.clone(), state: "preparing", job_id: id.clone(), sequence: 1, can_cancel: true, unit: "tracks", ..Default::default() };
    jobs.insert(path.clone(), progress.clone());
    drop(jobs); drop(controls);
    let _ = tauri::Emitter::emit(app, "export:progress", progress);
    Ok(ExportReservation { app: app.clone(), path, id, cancel, started: std::time::Instant::now(), volume: Some(volume), verify_all: false, xdj_r1_support: false, preserve_automatic_sync: false, catalog_revision: None })
}

fn set_export_stage<R: tauri::Runtime>(app: &tauri::AppHandle<R>, destination: &std::path::Path, state: &'static str) {
    let path = destination.to_string_lossy().into_owned();
    let progress = if let Ok(mut jobs) = EXPORT_PROGRESS.lock() {
        if let Some(job) = jobs.get_mut(&path) {
            job.state = state;
            job.sequence += 1;
            job.can_cancel = false;
            job.title.clear();
            Some(job.clone())
        } else {
            None
        }
    } else { None };
    if let Some(progress) = progress { let _ = tauri::Emitter::emit(app, "export:progress", progress); }
}

fn set_export_failure<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    destination: &std::path::Path,
    message: String,
) {
    let path = destination.to_string_lossy().into_owned();
    let progress = if let Ok(mut jobs) = EXPORT_PROGRESS.lock() {
        let job = jobs.entry(path.clone()).or_insert_with(|| ExportProgressDto {
            path,
            state: "failed",
            done: 0,
            total: 0,
            title: String::new(),
            ..Default::default()
        });
        job.state = "failed";
        job.sequence += 1;
        job.can_cancel = false;
        job.title = message;
        Some(job.clone())
    } else {
        None
    };
    if let Some(progress) = progress {
        let _ = tauri::Emitter::emit(app, "export:progress", progress);
    }
}

#[tauri::command]
pub fn cancel_export(path: &str) {
    if let Ok(jobs) = EXPORT_CANCEL.lock() {
        if let Some(cancel) = jobs.get(path) {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

#[tauri::command]
pub fn export_progress() -> Vec<ExportProgressDto> {
    EXPORT_PROGRESS.lock().map(|jobs| jobs.values().cloned().collect()).unwrap_or_default()
}

fn eject_command_error(error: rbl_devices::eject::EjectError) -> AppError {
    match error {
        rbl_devices::eject::EjectError::VolumeGone => AppError::new(ErrorKind::NotFound, error.to_string()),
        rbl_devices::eject::EjectError::System(error) => AppError::internal(error.to_string()),
    }
}

#[tauri::command]
pub async fn eject_device(state: State<'_, Arc<AppState>>, path: String, volume_id: Option<String>) -> AppResult<()> {
    let handle = Arc::clone(&state);
    blocking("eject_device", move || {
        // Keep new exports from starting until the OS has finished ejecting.
        let jobs = EXPORT_CANCEL.lock().map_err(|e| AppError::internal(e.to_string()))?;
        if jobs.keys().any(|active| active == &path || rbl_core::durable::same_root(std::path::Path::new(active), std::path::Path::new(&path)).unwrap_or(false)) {
            return Err(AppError::internal("This device is being exported to. Wait for the export to finish."));
        }
        if rbl_export::recovery_pending(std::path::Path::new(&path)) { return Err(AppError::internal("This USB needs recovery. Sync it before ejecting it.")); }
        let mount = std::path::Path::new(&path);
        let volume = rbl_core::durable::VolumeIdentity::capture(mount)
            .map_err(|error| AppError::new(ErrorKind::NotFound, error.to_string()))?;
        let mount_id = crate::device_settings::device_backups::before_eject(&handle, mount, volume_id.as_deref(), &volume)?;
        drop(volume);
        let result = rbl_devices::eject::eject_checked(mount, Some(&mount_id))
            .map_err(eject_command_error);
        if result.is_ok() {
            handle.forget_device_assets(std::path::Path::new(&path));
        }
        drop(jobs);
        result
    }).await
}

/// How `format_device` lays the stick out.
#[derive(serde::Deserialize, Clone, Copy)]
#[serde(rename_all = "camelCase")]
pub enum FormatLayout {
    Fat32,
    HfsPlus,
}

/// Erases every partition on the stick at `path` and formats it, keeping its name.
#[tauri::command]
pub async fn format_device(path: String, layout: FormatLayout) -> AppResult<()> {
    blocking("format_device", move || {
        // Keep new exports from starting until the stick has been formatted.
        let jobs = EXPORT_CANCEL.lock().map_err(|e| AppError::internal(e.to_string()))?;
        if jobs.keys().any(|active| active == &path || rbl_core::durable::same_root(std::path::Path::new(active), std::path::Path::new(&path)).unwrap_or(false)) {
            return Err(AppError::internal("This device is being exported to. Wait for the export to finish."));
        }
        let layout = match layout {
            FormatLayout::Fat32 => rbl_devices::format::Layout::Fat32,
            FormatLayout::HfsPlus => rbl_devices::format::Layout::HfsPlus,
        };
        let result = rbl_devices::format::format(std::path::Path::new(&path), layout)
            .map_err(|e| AppError::internal(e.to_string()));
        drop(jobs);
        result
    }).await
}

/// An export that failed because the USB went away mid-way says so: the
/// error the file system gave ("Device not configured", "Input/output
/// error", "No such file or directory") names a file, not the cause. What
/// was written stays recoverable, and the next sync finishes or rolls it
/// back.
fn disconnected_during_export(destination: &std::path::Path, error: AppError) -> AppError {
    // Cancelled is not a failure, and a stick that was gone before the sync
    // began is already reported as such.
    if matches!(error.kind, ErrorKind::Cancelled | ErrorKind::NotFound) {
        return error;
    }
    // A failing filesystem can refuse this probe while the mount still
    // exists. Keep the write failure and its guidance unless the path is gone.
    if !matches!(destination.metadata(), Err(probe) if probe.kind() == std::io::ErrorKind::NotFound) {
        return error;
    }
    let detail = error.detail.clone().unwrap_or_else(|| error.message.clone());
    AppError::new(
        ErrorKind::NotFound,
        "The USB was disconnected during the sync. Plug it back in and sync again; the sync picks up from there.",
    )
    .with_detail(detail)
}

fn write_export_registered<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    destination: &std::path::Path,
    selection: &ExportSelection,
    defaults: Option<&crate::device_settings::StickDefaultsDto>,
    compatibility_format: Option<rbl_export::CompatibilityFormat>,
    reservation: &ExportReservation<R>,
) -> AppResult<ExportReportDto> {
    reservation.check(destination)?;
    // rekordbox keeps the computer from idle sleep while it runs, exports
    // included. [ASSUME] Idle sleep part-way through a long sync may also
    // cut the stick off under the writes; that is not established.
    let _awake = rbl_devices::awake::KeepAwake::new(&format!("RBXport is writing to {}", destination.display()));
    let total = u32::try_from(selection.tracks.len()).unwrap_or(u32::MAX);
    let path = destination.to_string_lossy().into_owned();
    let cancel = &reservation.cancel;
    let started = reservation.started;
    let job_id = &reservation.id;
    let sequence = std::cell::Cell::new(1_u64);
    let last_emit = std::cell::Cell::new(started.checked_sub(std::time::Duration::from_secs(1)).unwrap_or(started));
    let last_stage = std::cell::Cell::new("");
    let last_unit = std::cell::Cell::new("");
    let stage_started = std::cell::Cell::new(started);
    let last_title = std::cell::RefCell::new(String::new());
    let emit = |state, done, title: String, details: Option<&rbl_export::ExportProgress>| {
        let now = std::time::Instant::now();
        let unit = details.map_or("tracks", |p| p.unit);
        let same_phase = last_stage.get() == state && last_unit.get() == unit;
        let same_operation = same_phase && *last_title.borrow() == title;
        if same_phase && now.duration_since(last_emit.get()) < std::time::Duration::from_millis(100) { return; }
        if !same_operation { stage_started.set(now); last_title.borrow_mut().clone_from(&title); }
        last_emit.set(now);
        last_stage.set(state);
        last_unit.set(unit);
        sequence.set(sequence.get() + 1);
        let progress = ExportProgressDto {
            bytes_per_second: details.filter(|p| p.unit == "bytes").map_or(0, |p| {
                let ms = u64::try_from(stage_started.get().elapsed().as_millis()).unwrap_or(u64::MAX);
                if ms < 200 { 0 } else { p.bytes_done.saturating_mul(1000) / ms }
            }),
            path: destination.to_string_lossy().into_owned(), state, done,
            total: details.map_or(total, |p| u32::try_from(p.total).unwrap_or(u32::MAX)), title,
            job_id: job_id.clone(), sequence: sequence.get(),
            unit: details.map_or("tracks", |p| p.unit),
            bytes_done: details.map_or(0, |p| p.bytes_done), bytes_total: details.map_or(0, |p| p.bytes_total),
            tracks_done: details.map_or(0, |p| u32::try_from(p.tracks_done).unwrap_or(u32::MAX)),
            tracks_total: details.map_or(0, |p| u32::try_from(p.tracks_total).unwrap_or(u32::MAX)),
            reused: details.map_or(0, |p| u32::try_from(p.reused).unwrap_or(u32::MAX)),
            copied: details.map_or(0, |p| u32::try_from(p.copied).unwrap_or(u32::MAX)),
            converted: details.map_or(0, |p| u32::try_from(p.converted).unwrap_or(u32::MAX)),
            elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            can_cancel: matches!(state, "preparing" | "planning" | "checking" | "copying" | "converting" | "database"),
            up_to_date: false,
            warnings_count: 0,
        };
        if let Ok(mut jobs) = EXPORT_PROGRESS.lock() {
            jobs.insert(progress.path.clone(), progress.clone());
        }
        let _ = tauri::Emitter::emit(app, "export:progress", progress);
    };
    emit("preparing", 0, String::new(), None);
    let done = std::cell::Cell::new(0);
    let result = write_export(
        destination, selection, defaults, compatibility_format,
        reservation.volume.as_ref(),
        reservation.verify_all,
        reservation.xdj_r1_support,
        reservation.preserve_automatic_sync,
        reservation.catalog_revision.as_deref(),
        &mut |p| {
            done.set(u32::try_from(p.done).unwrap_or(u32::MAX));
            emit(p.stage, done.get(), p.title.clone(), Some(p));
        },
        &|| cancel.load(std::sync::atomic::Ordering::Relaxed),
    )
    .map_err(|error| disconnected_during_export(destination, error));
    let cancelled = result.as_ref().err().is_some_and(|e| matches!(e.kind, ErrorKind::Cancelled));
    emit(if result.is_ok() { "done" } else if cancelled { "cancelled" } else { "failed" }, if result.is_ok() { total } else { done.get() },
        result.as_ref().err().map_or_else(String::new, |e| e.message.clone()), None);
    if let Ok(report) = &result {
        if let Ok(mut jobs) = EXPORT_PROGRESS.lock() {
            if let Some(job) = jobs.get_mut(&path) {
                job.up_to_date = report.up_to_date; job.reused = report.reused; job.converted = report.converted;
                job.copied = report.tracks_added + report.tracks_updated;
                job.warnings_count = u32::try_from(report.warnings.len() + report.skipped.len() + report.failed.len()).unwrap_or(u32::MAX);
                job.sequence += 1;
                let _ = tauri::Emitter::emit(app, "export:progress", job.clone());
            }
        }
    }
    result
}

/// [`sync_error`] for a sync to `destination`. A permission refusal is blamed
/// on the drive only when the drive's own root is refused to this app right
/// now (macOS Removable Volumes, #803). `ExportError::Io` also carries a
/// source track the account cannot read, which is not the drive's fault, so
/// the error alone is not evidence.
fn sync_error_at(destination: &std::path::Path, e: &rbl_export::ExportError) -> AppError {
    if cfg!(target_os = "macos") {
        if let rbl_export::ExportError::Io(io) = e {
            if io.kind() == std::io::ErrorKind::PermissionDenied && rbl_devices::access_denied(destination) {
                return AppError::new(ErrorKind::ReadOnly, rbl_devices::access_denied_message())
                    .with_detail(format!("({io})"));
            }
        }
    }
    sync_error(e)
}

/// What a failed sync says. A stick that filled up says so in rekordbox's
/// words, "Not enough space available on the device" (its export's message
/// for running out of room, rekordbox 7.2.19
/// `browse::BrowseBasicView::dbMessageExportError`), rather than as the
/// operating system's error (#591). The OS error follows in brackets, as the
/// Sync Manager shows the message and its detail on one line.
fn sync_error(e: &rbl_export::ExportError) -> AppError {
    match e {
        rbl_export::ExportError::Cancelled => AppError::new(ErrorKind::Cancelled, e.to_string()),
        rbl_export::ExportError::Io(io) if io.kind() == std::io::ErrorKind::StorageFull => AppError::new(
            ErrorKind::ReadOnly,
            "Not enough space available on the device",
        ).with_detail(format!("({io})")),
        rbl_export::ExportError::Io(io) if media_failed(io) => AppError::new(ErrorKind::Internal, MEDIA_FAILED)
            .with_detail(format!("({io})")),
        _ if export_media_failed(e) => AppError::new(ErrorKind::Internal, MEDIA_FAILED)
            .with_detail(format!("({e})")),
        _ => AppError::new(ErrorKind::Internal, e.to_string()),
    }
}

fn export_media_failed(error: &rbl_export::ExportError) -> bool {
    use rbl_export::{ExportError, PublicationError};
    match error {
        ExportError::Io(io) => rbl_export::is_usb_media_io(io),
        // The exporter also uses this for a read or write failure on media
        // that is still mounted. The caller checks for a disconnected USB.
        ExportError::DeviceGone => true,
        ExportError::Publication(error) => match error {
            PublicationError::CommitRecoveryRequired { cause, rollback } => {
                rbl_export::is_usb_media_io(cause) || rbl_export::is_usb_media_io(rollback)
            }
            PublicationError::VerificationRecoveryRequired { cause, rollback } => {
                export_media_failed(cause) || rbl_export::is_usb_media_io(rollback)
            }
            PublicationError::PreviousLibraryRestored(cause) => export_media_failed(cause),
        },
        _ => false,
    }
}

/// What a sync says when the stick itself failed a read or write while it
/// stayed connected (#661). rekordbox says only "An error occurred while
/// exporting." (rekordbox 7.2.19, `BrowseBasicView::dbMessageExportError`);
/// the operating system's "Input/output error (os error 5)" follows as the
/// detail. Syncing again writes to the same failing drive, so the message
/// says to stop and check it first.
const MEDIA_FAILED: &str = "An error occurred while exporting: the USB drive could not read or write its data. \
    The drive may be failing, or it lost power for a moment. Copy anything you need off it and check it with \
    Disk Utility First Aid (Mac) or Error checking (Windows) before syncing to it again.";

/// Older export errors may have only the OS text after losing their source.
fn media_failed(error: &std::io::Error) -> bool {
    if rbl_export::is_usb_media_io(error) { return true; }
    // A filename can contain an OS-looking code. When the actual I/O kind
    // says this is a collision, permission or other definite non-media
    // failure, do not let that path turn the text fallback into evidence.
    // Real raw/source errno evidence above still takes precedence.
    if matches!(error.kind(), std::io::ErrorKind::AlreadyExists | std::io::ErrorKind::NotFound
        | std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem
        | std::io::ErrorKind::Unsupported | std::io::ErrorKind::StorageFull
        | std::io::ErrorKind::IsADirectory) {
        return false;
    }
    let text = error.to_string();
    rbl_export::USB_MEDIA_FAILURE_CODES.iter().any(|code| text.contains(&format!("(os error {code})")))
}

#[allow(clippy::too_many_arguments, reason = "export options and independent progress/cancellation callbacks")]
fn write_export(
    destination: &std::path::Path,
    selection: &ExportSelection,
    defaults: Option<&crate::device_settings::StickDefaultsDto>,
    compatibility_format: Option<rbl_export::CompatibilityFormat>,
    expected_volume: Option<&rbl_core::durable::VolumeIdentity>,
    verify_all: bool,
    xdj_r1_support: bool,
    preserve_automatic_sync: bool,
    migration_catalog_revision: Option<&str>,
    progress: &mut dyn FnMut(&rbl_export::ExportProgress),
    cancelled: &dyn Fn() -> bool,
) -> AppResult<ExportReportDto> {
    if rbl_devices::access_denied(destination) {
        return Err(AppError::new(ErrorKind::ReadOnly, rbl_devices::access_denied_message()));
    }
    if !destination.is_dir() {
        return Err(AppError::new(
            ErrorKind::NotFound,
            "That device is no longer connected. It may have been unplugged or renamed.",
        ));
    }
    if rbl_db::is_rekordbox_app_running() {
        return Err(AppError::new(ErrorKind::ReadOnly, "Quit rekordbox before syncing this USB so only one application writes its libraries."));
    }
    let preferred_root = rbl_devices::list()
        .into_iter()
        .find(|device| device.mount_point == destination)
        .and_then(|device| rbl_export::ExportRoot::for_file_system(&device.file_system));
    let root_name = rbl_export::export_root_name_with(destination, preferred_root)
        .map_err(|e| AppError::new(ErrorKind::Internal, e.to_string()))?;
    let export_root = destination.join(root_name);
    let settings_root = crate::usb_import::settings_stash(&rbl_backup::state_dir());
    let mut imported_settings: Vec<_> = ["MYSETTING.DAT", "MYSETTING2.DAT", "DJMMYSETTING.DAT"].into_iter()
        .filter(|name| !export_root.join(name).exists())
        .filter_map(|name| std::fs::read(settings_root.join(name)).ok().map(|bytes| (name.to_owned(), bytes))).collect();
    if !export_root.join("DEVSETTING.DAT").exists() {
        if let Some(defaults) = defaults {
            imported_settings.push(("DEVSETTING.DAT".to_owned(), crate::device_settings::dev_defaults(defaults)?.encode()));
        }
    }
    let library_defaults = crate::device_settings::library_defaults(defaults, &selection.color_names);
    let sync = if preserve_automatic_sync {
        sync_source_for_stick(destination, &selection.sync)
    } else {
        std::borrow::Cow::Borrowed(&selection.sync)
    };
    let report = rbl_export::export_cancellable(
        destination,
        &selection.tracks,
        &selection.playlists,
        &selection.my_tags,
        &rbl_export::ExportOptions {
            defaults: Some(&library_defaults),
            sync: Some(&sync),
            compatibility: compatibility_format,
            root: preferred_root,
            keep_unlisted: selection.keep_unlisted,
            request_source: rbl_export::RequestSource::Collection,
            invalid_playlist_timestamps: Some(&selection.invalid_playlist_timestamps),
            db_id_override: None,
            my_tag_master_db_id_override: None,
            settings_files: &imported_settings,
            cache: Some(&EXPORT_CACHE),
            expected_volume,
            expected_catalog_revision: None,
            migration_catalog_revision,
            verify_all,
            xdj_r1_support,
        },
        progress,
        cancelled,
    )
    .map_err(|e| sync_error_at(destination, &e))?;
    if !report.verified { return Err(AppError::internal("The exported generation was not verified.")); }

    Ok(ExportReportDto {
        up_to_date: report.up_to_date,
        kept_existing: u32::try_from(report.kept_existing).unwrap_or(u32::MAX),
        converted: u32::try_from(report.converted).unwrap_or(u32::MAX),
        warnings: report.warnings,
        tracks: u32::try_from(report.tracks).unwrap_or(0),
        playlists: u32::try_from(report.playlists).unwrap_or(0),
        bytes_copied: report.bytes_copied,
        analysis_files: u32::try_from(report.analysis_files).unwrap_or(0),
        reused: u32::try_from(report.reused).unwrap_or(0),
        removed: u32::try_from(report.removed).unwrap_or(0),
        tracks_added: u32::try_from(report.tracks_added).unwrap_or(0),
        tracks_updated: u32::try_from(report.tracks_updated).unwrap_or(0),
        playlists_added: u32::try_from(report.playlists_added).unwrap_or(0),
        playlists_removed: u32::try_from(report.playlists_removed).unwrap_or(0),
        skipped: report.skipped,
        failed: report.failed,
        verified: report.verified,
    })
}

/// The disks last written to the log, so a call that finds the same set logs nothing.
static LOGGED_DISKS: std::sync::LazyLock<std::sync::Mutex<Option<Vec<rbl_devices::survey::DiskDecision>>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(None));

/// Logs every disk the OS listed, offered or skipped and why, when that set
/// differs from the last one logged.
fn log_disks_if_changed(current: &[rbl_devices::survey::DiskDecision]) {
    if current.is_empty() { return; }
    let mut last = LOGGED_DISKS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if rbl_devices::survey::changed(last.as_deref(), current) {
        rbl_devices::survey::log(current);
        *last = Some(current.to_vec());
    }
}

/// Lists the volumes an export could be written to, and what is on each.
///
/// Enumeration is cheap; reading a stick to see what it holds is not, so that
/// happens once per device here rather than on any timer. There is no polling
/// behind this — the panel asks when it is opened.
#[tauri::command]
pub async fn list_devices() -> AppResult<Vec<DeviceDto>> {
    blocking("list_devices", || {
        let (devices, surveyed) = rbl_devices::list_surveyed();
        log_disks_if_changed(&surveyed);
        Ok(device_dtos(devices, rbl_devices::inspect_now))
    })
    .await
}

/// A device row for each volume, whatever `inspect` finds. A stick an export
/// is writing stays listed, marked busy, rather than holding the list back.
fn device_dtos(
    devices: Vec<rbl_devices::Device>,
    inspect: impl Fn(&std::path::Path) -> rbl_devices::Inspection,
) -> Vec<DeviceDto> {
    devices
        .into_iter()
        .map(|device| {
            let inspection = inspect(&device.mount_point);
            let busy = inspection == rbl_devices::Inspection::Busy;
            let access_denied = inspection == rbl_devices::Inspection::AccessDenied;
            let unreadable = inspection == rbl_devices::Inspection::Unreadable;
            let found = match inspection {
                rbl_devices::Inspection::Found(export) => Some(export),
                rbl_devices::Inspection::Empty | rbl_devices::Inspection::Busy | rbl_devices::Inspection::AccessDenied | rbl_devices::Inspection::Unreadable => None,
            };
            DeviceDto {
                name: device.name,
                path: device.mount_point.to_string_lossy().into_owned(),
                total_bytes: device.total_bytes,
                free_bytes: device.free_bytes,
                file_system: device.file_system,
                removable: device.removable,
                volume_id: device.volume_id,
                export: found.map(|export| DeviceExportDto {
                    tracks: u32::try_from(export.tracks).unwrap_or(u32::MAX),
                    playlists: u32::try_from(export.playlists).unwrap_or(u32::MAX),
                    ours: export.ours,
                    written: export.written,
                }),
                busy,
                access_denied,
                unreadable,
            }
        })
        .collect()
}

/// Where a track's audio is read from.
///
/// `FolderPath` when the file is there. A cloud-synced track's `FolderPath`
/// can name a copy that is not (the Dropbox one, on a machine where the
/// folder is not synced down), so the other paths the row names —
/// `rb_LocalFolderPath`, then `OrgFolderPath` — are tried in turn, and
/// the first that exists is the source. None existing leaves `FolderPath`,
/// so the export reports the track as skipped under the name the row gives.
fn source_audio(folder_path: &str, alternates: &[String]) -> std::path::PathBuf {
    let first = std::path::PathBuf::from(folder_path);
    if first.is_file() {
        return first;
    }
    alternates
        .iter()
        .map(std::path::PathBuf::from)
        .find(|p| p.is_file())
        .unwrap_or(first)
}

/// Reads a track's analysis files, so the export re-emits rather than
/// re-analysing.
#[cfg(test)]
fn read_analysis(share: &std::path::Path, relative: &str) -> AppResult<Vec<(String, Vec<u8>)>> {
    if relative.is_empty() {
        return Ok(Vec::new());
    }
    let base = share.join(relative.trim_start_matches(['/', '\\']));
    let mut out = Vec::new();
    // The three files rekordbox 7 copies to a stick [OBS 7.2.11]; a track
    // analysed by an older version has no .2EX, and none is written then.
    for extension in ["DAT", "EXT", "2EX"] {
        let path = base.with_extension(extension);
        match std::fs::read(&path) {
            Ok(bytes) => {
                rbl_anlz::parse(&bytes).map_err(|e|AppError::internal(format!("Invalid analysis {}: {e}",path.display())))?;
                out.push((extension.to_owned(), bytes));
            }
            Err(e) if e.kind()==std::io::ErrorKind::NotFound && extension!="DAT" => {},
            // The library names an analysis folder that is not on disk: the
            // track is exported without its analysis, as one the library
            // never analysed is, instead of failing the whole export.
            Err(e) if e.kind()==std::io::ErrorKind::NotFound => {
                tracing::warn!(path = %path.display(), "analysis file is missing; exporting the track without it");
                return Ok(Vec::new());
            }
            Err(e) => return Err(AppError::internal(format!("Cannot read analysis {}: {e}",path.display()))),
        }
    }
    Ok(out)
}

/// A track's whole beat grid, as raw bytes.
///
/// Read from the `PQTZ` tag of the track's analysis file. Seven bytes a beat —
/// a little-endian `u32` of milliseconds, the beat's number in its bar, and a
/// little-endian `u16` of the tempo there x100 — so a four-minute track costs
/// about 3.5 KB and one fetch per track replaces a fetch per window. Windowing
/// it meant re-reading and re-parsing the whole analysis file every time the
/// playhead moved on, which is the expensive part whatever slice comes back.
///
/// The beat number rather than a downbeat flag: it is what the tag holds, and
/// bar-aligned sync needs the position in the bar rather than only whether the
/// bar started. The tempo is per beat rather than one for the track because a
/// grid can change tempo partway through, and a track that speeds up at bar
/// 135 has to read as its new tempo from there on.
#[tauri::command]
pub async fn track_beats(
    state: State<'_, Arc<AppState>>,
    track: String,
    device_source: Option<crate::dto::DeviceTrackSourceDto>,
) -> AppResult<tauri::ipc::Response> {
    let dat = if device_source.is_none() { analysis_dat(&state, &track)? } else { None };
    blocking("track_beats", move || {
        let _lease = device_source.as_ref().map(|source| rbl_core::durable::read_lease(std::path::Path::new(&source.path))).transpose().map_err(|e| AppError::internal(e.to_string()))?;
        let dat = if let Some(source) = device_source {
            crate::device_library::grid_assets(&source, &track)?.analysis_dat()
        } else { dat };
        let Some(dat) = dat else { return Ok(Vec::new()) };
        Ok(encode_beat_grid(&read_beat_grid(&dat)))
    }).await.map(tauri::ipc::Response::new)
}

/// A track's beat grid from its `.DAT`: milliseconds, the beat's number in
/// the bar (1 is the downbeat) and the tempo there x100, at most `MAX_BEATS`
/// of them. Empty for a track without one.
fn read_beat_grid(path: &std::path::Path) -> Vec<(u32, u8, u16)> {
    let Ok(bytes) = std::fs::read(path) else { return Vec::new() };
    let Ok(file) = rbl_anlz::parse(&bytes) else { return Vec::new() };
    let offset = i64::from(file.grid_offset().unwrap_or(0));
    file.sections
        .iter()
        .find_map(rbl_anlz::Section::as_beat_grid)
        .map(|beats| {
            ordered_beats(
                beats
                    .iter()
                    .take(MAX_BEATS)
                    .filter_map(|beat| {
                        u32::try_from(i64::from(beat.time_ms) + offset).ok().map(|time_ms| {
                            (time_ms, u8::try_from(beat.beat_number).unwrap_or(0), beat.tempo_x100)
                        })
                    })
                    .collect(),
            )
        })
        .unwrap_or_default()
}

/// The beats in time order, one to a millisecond.
///
/// The deck finds the beats of a window by binary search and the metronome
/// walks them forward, so both assume the list only ever moves ahead. An
/// analysis whose beats run back on themselves — two runs of a grid written
/// into one tag — would otherwise draw a second set of lines wherever the
/// playhead reached the repeated stretch (#784). A stable sort keeps a grid
/// that is already ordered exactly as it was, and of two beats at one time the
/// first written is kept.
fn ordered_beats(mut beats: Vec<(u32, u8, u16)>) -> Vec<(u32, u8, u16)> {
    beats.sort_by_key(|&(time_ms, _, _)| time_ms);
    beats.dedup_by_key(|&mut (time_ms, _, _)| time_ms);
    beats
}

fn encode_beat_grid(beats: &[(u32, u8, u16)]) -> Vec<u8> {
    let mut out = Vec::with_capacity(beats.len() * BEAT_BYTES);
    for &(time_ms, number, tempo_x100) in beats {
        out.extend_from_slice(&time_ms.to_le_bytes());
        out.push(number);
        out.extend_from_slice(&tempo_x100.to_le_bytes());
    }
    out
}

fn metronome_beat_grid(beats: &[(u32, u8, u16)]) -> Vec<(u32, bool)> {
    beats.iter().map(|&(ms, number, _)| (ms, number == 1)).collect()
}

/// Bytes one beat takes in that encoding: `u32` milliseconds, its number, then
/// a `u16` of the tempo there x100.
const BEAT_BYTES: usize = 7;

/// Points a deck at a track and starts loading it.
///
/// Returns as soon as the engine has been told; the deck reports itself ready
/// with a `deck:loaded` event, because opening a file means reading from a
/// disk that may be asleep.
#[tauri::command]
pub async fn deck_load<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    player: State<'_, Arc<crate::player::Player>>,
    preview: State<'_, Arc<crate::preview::Preview>>,
    deck: String,
    track: String,
    load_id: u64,
) -> AppResult<()> {
    // rekordbox's `ListViewer::loadTrack` stops the browser's preview before
    // it loads, whether or not the load then succeeds: a track going onto a
    // deck is not heard over a preview (#242).
    preview.stop();
    let library = state.library()?;
    let Some(path) = library.current_audio_path_of(&track) else {
        return Err(AppError::new(ErrorKind::NotFound, "That track's file could not be found.")
            .with_detail(format!("track {track}")));
    };
    let path = crate::device_library::openable(&state, &track, path);
    // [OBS rekordbox 7.2.19 static] `UiPlayer::handleMessageDragAndDrop`
    // @0x101abadc4 opens a track only when its file is there; otherwise the
    // status bar says `kPlayerOperateErrorLoadMissingFile` (@0x101abb0f4)
    // and the deck is left as it was.
    if crate::relocate::is_missing_path(&path) {
        return Err(AppError::new(ErrorKind::NotFound, crate::relocate::LOAD_MISSING_FILE)
            .with_detail(format!("track {track}: {}", path.display())));
    }
    let engine = player.engine(&app)?;
    let which = crate::player::deck_of(&deck);
    // The engine's own thread does the opening; this only hands it the path.
    // Capture the actual resolved path before the worker can install it.
    // Later library reloads/relocations cannot reinterpret this audio owner.
    {
        let mut sources = player.loaded_sources.lock();
        sources.insert(which, (load_id.max(1), track.clone(), path.clone()));
        engine.load_as(which, &path, load_id);
    }
    player.loaded_tracks.lock().insert(which, track.clone());
    // And the grid, for the metronome. Read off the async thread: it is a
    // file, and the deck is loading on its own thread anyway.
    let dat = analysis_dat(&state, &track)?;
    let grid = blocking("deck_load_grid", move || Ok(dat.map(|dat| read_beat_grid(&dat)).unwrap_or_default()))
    .await?;
    // A newer track may have been selected while its predecessor's analysis
    // file was being read. Never put the older grid on the newer audio.
    if player.loaded_tracks.lock().get(&which) == Some(&track) {
        engine.set_metronome_grid(
            which,
            &metronome_beat_grid(&grid),
        );
    }
    Ok(())
}

/// The key, in semitones from the track's own — a CDJ's key shift.
#[tauri::command]
pub async fn deck_key_shift<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    player: State<'_, Arc<crate::player::Player>>,
    deck: String,
    semitones: i8,
) -> AppResult<()> {
    let engine = player.engine(&app)?;
    engine.set_key_shift(crate::player::deck_of(&deck), semitones);
    Ok(())
}

/// Switches a deck's metronome on or off: a click on every beat of the
/// grid while it plays.
#[tauri::command]
pub async fn deck_metronome<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    player: State<'_, Arc<crate::player::Player>>,
    deck: String,
    on: bool,
) -> AppResult<()> {
    let engine = player.engine(&app)?;
    engine.set_metronome(crate::player::deck_of(&deck), on);
    Ok(())
}

/// Gives a deck's metronome a grid at once, without a save. The GRID panel
/// sends a nudged grid here before the file is written, so the click moves
/// on the press.
#[tauri::command]
pub async fn deck_metronome_grid(
    player: State<'_, Arc<crate::player::Player>>,
    deck: String,
    beats: Vec<(u32, bool)>,
) -> AppResult<()> {
    if let Some(engine) = player.opened() {
        engine.set_metronome_grid(crate::player::deck_of(&deck), &beats);
    }
    Ok(())
}

/// Preferences › Audio › Metronome: which click, and how loud.
#[tauri::command]
pub async fn set_metronome(
    player: State<'_, Arc<crate::player::Player>>,
    sound: u8,
    volume: String,
) -> AppResult<()> {
    let sound = match sound {
        1 => rbl_deck::ClickSound::One,
        3 => rbl_deck::ClickSound::Three,
        _ => rbl_deck::ClickSound::Two,
    };
    let volume = match volume.as_str() {
        "small" => rbl_deck::ClickVolume::Small,
        "middle" => rbl_deck::ClickVolume::Middle,
        _ => rbl_deck::ClickVolume::Large,
    };
    player.set_metronome(sound, volume);
    Ok(())
}

/// Preferences › Audio › Sample Rate and Buffer size. Takes effect the next
/// time a deck plays, as a device change does: a stream has the rate it was
/// opened at.
#[tauri::command]
pub async fn set_audio_config<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    player: State<'_, Arc<crate::player::Player>>,
    sample_rate: Option<u32>,
    buffer_frames: Option<u32>,
) -> AppResult<()> {
    if player.set_wish(rbl_deck::StreamWish { sample_rate, buffer_frames }) {
        let _ = tauri::Emitter::emit(&app, "deck:reset", ());
    }
    Ok(())
}

#[tauri::command]
pub async fn deck_unload(
    player: State<'_, Arc<crate::player::Player>>,
    deck: String,
) -> AppResult<()> {
    player.loaded_tracks.lock().remove(&crate::player::deck_of(&deck));
    player.loaded_sources.lock().remove(&crate::player::deck_of(&deck));
    if let Some(engine) = player.opened() {
        engine.unload(crate::player::deck_of(&deck));
    }
    Ok(())
}

#[tauri::command]
pub async fn deck_play<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    player: State<'_, Arc<crate::player::Player>>,
    preview: State<'_, Arc<crate::preview::Preview>>,
    deck: String,
) -> AppResult<()> {
    let engine = player.engine(&app)?;
    // A deck that plays stops the browser's preview, as rekordbox's does
    // outside PERFORMANCE mode; the two are never heard over each other (#242).
    preview.stop();
    engine.play(crate::player::deck_of(&deck));
    // The tick only runs while something is playing, so play is what starts it.
    crate::player::start_ticker(&app);
    Ok(())
}

/// Starts a deck after `delay_ms` of silence, counted by the audio callback:
/// quantized play on a synced deck, held for the master's next beat.
#[tauri::command]
pub async fn deck_play_after<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    player: State<'_, Arc<crate::player::Player>>,
    preview: State<'_, Arc<crate::preview::Preview>>,
    deck: String,
    delay_ms: f64,
) -> AppResult<()> {
    let engine = player.engine(&app)?;
    // Held for a beat or not, this is the deck playing: see `deck_play`.
    preview.stop();
    // Clamped to a positive number first: a delay is at most a beat, and a
    // negative or absurd one is zero rather than a wrapped count.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let frames = if delay_ms.is_finite() && delay_ms > 0.0 {
        (delay_ms.min(60_000.0) * f64::from(engine.sample_rate()) / 1000.0).round() as u64
    } else {
        0
    };
    engine.play_after(crate::player::deck_of(&deck), frames);
    crate::player::start_ticker(&app);
    Ok(())
}

#[tauri::command]
pub async fn deck_pause(
    player: State<'_, Arc<crate::player::Player>>,
    deck: String,
) -> AppResult<()> {
    if let Some(engine) = player.opened() {
        engine.pause(crate::player::deck_of(&deck));
    }
    Ok(())
}

/// Moves a deck's playhead. Frame-exact, whatever the file's packet size.
#[tauri::command]
pub async fn deck_seek<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    player: State<'_, Arc<crate::player::Player>>,
    deck: String,
    // Fractional: a cue point is a place in the music, and a whole
    // millisecond is 44 frames at 44.1 kHz.
    position_ms: f64,
) -> AppResult<()> {
    if let Some(engine) = player.opened() {
        engine.seek_ms(crate::player::deck_of(&deck), position_ms);
        // So the interface sees where it landed even while paused, when no
        // tick is running.
        crate::player::start_ticker(&app);
    }
    Ok(())
}

/// Moves a deck's playhead by `by_ms` from where the engine has it.
#[tauri::command]
pub async fn deck_move<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    player: State<'_, Arc<crate::player::Player>>,
    deck: String,
    by_ms: f64,
) -> AppResult<()> {
    if let Some(engine) = player.opened() {
        engine.move_ms(crate::player::deck_of(&deck), by_ms);
        // So the interface sees where it landed even while paused, when no
        // tick is running.
        crate::player::start_ticker(&app);
    }
    Ok(())
}

/// Count grid beats from the engine head when the command arrives.
#[tauri::command]
pub async fn deck_move_grid<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    player: State<'_, Arc<crate::player::Player>>,
    deck: String,
    grid_times_ms: Vec<f64>,
    beats: f64,
) -> AppResult<()> {
    if let Some(engine) = player.opened() {
        engine.move_grid_beats(crate::player::deck_of(&deck), &grid_times_ms, beats);
        // As `deck_seek`: a paused deck has no tick running to report the move.
        crate::player::start_ticker(&app);
    }
    Ok(())
}

/// Sets a deck's loop between two points and turns it on; a head already
/// past the out point goes back to the in point.
#[tauri::command]
pub async fn deck_set_loop<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    player: State<'_, Arc<crate::player::Player>>,
    deck: String,
    in_ms: f64,
    out_ms: f64,
) -> AppResult<()> {
    if let Some(engine) = player.opened() {
        engine.set_loop_ms(crate::player::deck_of(&deck), in_ms, out_ms);
        crate::player::start_ticker(&app);
    }
    Ok(())
}

/// Move a playing loop and the audio head together, with the head offset
/// measured against the engine's position when this command arrives.
#[allow(clippy::too_many_arguments, reason = "Tauri command arguments mirror the typed IPC contract")]
#[tauri::command]
pub async fn deck_move_loop<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    player: State<'_, Arc<crate::player::Player>>,
    deck: String,
    in_ms: f64,
    out_ms: f64,
    head_by_ms: f64,
    grid_times_ms: Vec<f64>,
    beats: f64,
) -> AppResult<()> {
    if let Some(engine) = player.opened() {
        engine.move_loop_ms(
            crate::player::deck_of(&deck), in_ms, out_ms, head_by_ms, &grid_times_ms, beats,
        );
        crate::player::start_ticker(&app);
    }
    Ok(())
}

/// Arms or clears the loaded track's saved Active Loop without seeking.
#[tauri::command]
pub async fn deck_set_active_loop(
    player: State<'_, Arc<crate::player::Player>>,
    deck: String,
    in_ms: Option<f64>,
    out_ms: Option<f64>,
) -> AppResult<()> {
    if let Some(engine) = player.opened() {
        engine.set_active_loop_ms(crate::player::deck_of(&deck), in_ms.zip(out_ms));
    }
    Ok(())
}

/// RELOOP (on) and EXIT (off): back into the loop from its in point, or out
/// of it with the range kept.
#[tauri::command]
pub async fn deck_loop_active<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    player: State<'_, Arc<crate::player::Player>>,
    deck: String,
    on: bool,
) -> AppResult<()> {
    if let Some(engine) = player.opened() {
        engine.set_looping(crate::player::deck_of(&deck), on);
        crate::player::start_ticker(&app);
    }
    Ok(())
}

/// Forgets a deck's loop.
#[tauri::command]
pub async fn deck_clear_loop<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    player: State<'_, Arc<crate::player::Player>>,
    deck: String,
) -> AppResult<()> {
    if let Some(engine) = player.opened() {
        engine.clear_loop(crate::player::deck_of(&deck));
        crate::player::start_ticker(&app);
    }
    Ok(())
}

/// The master output level, 0 to +2 dB.
///
/// It reaches the meters on the next tick rather than coming back from here:
/// the level is the audio callback's to apply, and the interface reads what it
/// actually did rather than what it was asked for.
#[tauri::command]
pub async fn set_master_level<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    player: State<'_, Arc<crate::player::Player>>,
    preview: State<'_, Arc<crate::preview::Preview>>,
    level: f32,
) -> AppResult<()> {
    player.engine(&app)?;
    player.set_master_level(level);
    // The browser's preview plays through its own engine and follows the
    // same knob.
    preview.set_master_level(level);
    Ok(())
}

/// One deck's channel strip: the trim, the three bands, and the kill buttons.
///
/// Every one of these is a knob position rather than a gain in dB — what a
/// position means is the mixer's to decide, and it changes with the EQ /
/// ISOLATOR switch. The interface should not have to know the curve.
#[tauri::command]
pub async fn set_channel_band<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    player: State<'_, Arc<crate::player::Player>>,
    deck: String,
    band: String,
    position: f32,
) -> AppResult<()> {
    let engine = player.engine(&app)?;
    if let Some(channel) = engine.mixer().channels.get(channel_of(&deck)) {
        channel.set_band(band_of(&band), position);
    }
    Ok(())
}

#[tauri::command]
pub async fn set_channel_kill<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    player: State<'_, Arc<crate::player::Player>>,
    deck: String,
    band: String,
    killed: bool,
) -> AppResult<()> {
    let engine = player.engine(&app)?;
    if let Some(channel) = engine.mixer().channels.get(channel_of(&deck)) {
        channel.set_kill(band_of(&band), killed);
    }
    Ok(())
}

/// The deck's gain, 0 to 2 — up to +6 dB, as a mixer's trim gives.
#[tauri::command]
pub async fn set_channel_trim<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    player: State<'_, Arc<crate::player::Player>>,
    deck: String,
    trim: f32,
) -> AppResult<()> {
    let engine = player.engine(&app)?;
    if let Some(channel) = engine.mixer().channels.get(channel_of(&deck)) {
        channel.set_trim(trim);
    }
    Ok(())
}

/// The crossfader: 0 is deck A alone, 1 is deck B alone, 0.5 is both.
#[tauri::command]
pub async fn set_crossfade<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    player: State<'_, Arc<crate::player::Player>>,
    position: f32,
) -> AppResult<()> {
    let engine = player.engine(&app)?;
    engine.mixer().set_crossfade(position);
    Ok(())
}

/// EQ or ISOLATOR, which is what the bottom of each band's travel means.
#[tauri::command]
pub async fn set_eq_curve<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    player: State<'_, Arc<crate::player::Player>>,
    isolator: bool,
) -> AppResult<()> {
    let engine = player.engine(&app)?;
    engine.mixer().set_curve(if isolator { Curve::Isolator } else { Curve::Eq });
    Ok(())
}

/// Which strip a deck name means. Anything but "b" is deck A, as everywhere.
fn channel_of(deck: &str) -> usize {
    usize::from(matches!(deck, "b" | "B"))
}

/// Which band a name means, defaulting to the one a typo cannot silence.
fn band_of(name: &str) -> Band {
    match name {
        "low" => Band::Low,
        "mid" => Band::Mid,
        _ => Band::High,
    }
}

/// How fast a deck plays, as a multiple of the file's own speed.
///
/// A ratio rather than a BPM: what BPM that comes to depends on the track, and
/// the deck does not need to know the track's to play it faster.
#[tauri::command]
pub async fn deck_tempo<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    player: State<'_, Arc<crate::player::Player>>,
    deck: String,
    tempo: f32,
) -> AppResult<()> {
    let engine = player.engine(&app)?;
    engine.set_tempo(crate::player::deck_of(&deck), tempo);
    Ok(())
}

/// Master Tempo: whether the pitch is held while the speed changes.
#[tauri::command]
pub async fn deck_master_tempo<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    player: State<'_, Arc<crate::player::Player>>,
    deck: String,
    on: bool,
) -> AppResult<()> {
    let engine = player.engine(&app)?;
    engine.set_master_tempo(crate::player::deck_of(&deck), on);
    Ok(())
}

/// The outputs the audio could go to, and which one is in use.
///
/// Read every time rather than cached: an interface is plugged in while the
/// app is open more often than not, and a list that was right at launch is a
/// list that does not have the thing somebody just connected.
#[tauri::command]
pub async fn audio_devices(
    player: State<'_, Arc<crate::player::Player>>,
) -> AppResult<AudioDevicesDto> {
    let chosen = player.device();
    Ok(AudioDevicesDto {
        devices: rbl_deck::output_devices()
            .into_iter()
            .map(|device| AudioDeviceDto { id: device.id, name: device.name })
            .collect(),
        default: rbl_deck::default_output_device().map(|device| device.id),
        chosen,
    })
}

/// Chooses an output. `None` — an absent id — is the system default.
///
/// It takes effect on the next thing played: a running stream belongs to the
/// device it was opened on, so the engine is dropped and rebuilt rather than
/// moved.
#[tauri::command]
pub async fn set_audio_device<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    player: State<'_, Arc<crate::player::Player>>,
    device: Option<String>,
) -> AppResult<()> {
    if player.set_device(device) {
        let _ = tauri::Emitter::emit(&app, "deck:reset", ());
    }
    Ok(())
}

/// The master limiter as it stands.
#[tauri::command]
pub async fn master_limiter(
    player: State<'_, Arc<crate::player::Player>>,
) -> AppResult<LimiterDto> {
    Ok(player.limiter())
}

/// Sets the master limiter and returns what was actually set.
///
/// Takes effect at once if the engine is up, and is remembered for its build
/// if not — or its rebuild, after a device change. What comes back is the
/// engine's clamping of what was sent, so the interface shows the truth.
#[tauri::command]
pub async fn set_master_limiter(
    player: State<'_, Arc<crate::player::Player>>,
    preview: State<'_, Arc<crate::preview::Preview>>,
    limiter: LimiterDto,
) -> AppResult<LimiterDto> {
    let set = player.set_limiter(limiter);
    preview.set_limiter(set);
    Ok(set)
}

/// Shows a track's file in the Finder.
///
/// The OS does the revealing; this only resolves the id to the path the
/// library holds for it, and says so plainly when that file is not there —
/// about one track in thirty of the reference library sits on a volume that
/// is not mounted.
#[tauri::command]
pub async fn reveal_track<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    track: String,
) -> AppResult<()> {
    let library = state.library()?;
    let Some(path) = library.current_audio_path_of(&track) else {
        return Err(AppError::new(ErrorKind::NotFound, "That track's file could not be found.")
            .with_detail(format!("track {track}")));
    };
    let path = crate::device_library::openable(&state, &track, path);
    if !path.is_file() {
        return Err(AppError::new(ErrorKind::NotFound, "That track's file could not be found.")
            .with_detail(path.display().to_string()));
    }
    app.opener().reveal_item_in_dir(&path).map_err(|e| {
        AppError::new(ErrorKind::Internal, "The Finder would not open.").with_detail(e.to_string())
    })
}

/// What the app is costing right now, for the title bar's readout.
///
/// Sampled on demand: nothing keeps this up to date in the background, so a
/// window with the readout hidden pays nothing for it.
/// The version this build carries — the tag it was built from, or 0.1.0
/// for a development build — for the About pane. Nothing is asked over the
/// network; that is the Update Manager's job.
#[tauri::command]
pub async fn app_version<R: tauri::Runtime>(app: tauri::AppHandle<R>) -> AppResult<String> {
    Ok(app.package_info().version.to_string())
}

/// Opens the active daily log in the application associated with `.log` files
/// on this computer (Console on a stock macOS installation, for example).
#[tauri::command]
pub async fn open_log<R: tauri::Runtime>(app: tauri::AppHandle<R>) -> AppResult<()> {
    blocking("open_log", move || {
        let path = crate::logging::latest_log_file()
            .map_err(|e| {
                AppError::internal("The log folder could not be read.").with_detail(e.to_string())
            })?
            .ok_or_else(|| AppError::new(ErrorKind::NotFound, "No application log was found."))?;
        app.opener()
            .open_path(path.to_string_lossy().into_owned(), None::<&str>)
            .map_err(|e| {
                AppError::internal("The application log could not be opened.")
                    .with_detail(e.to_string())
            })
    })
    .await
}

#[tauri::command]
pub async fn app_diagnostics(player: State<'_, std::sync::Arc<crate::player::Player>>) -> AppResult<crate::diagnostics::Diagnostics> {
    // The sampler is kept between calls: CPU is a difference between two
    // readings, and a fresh `System` every second would always report zero.
    let health = player.opened().map(|engine| engine.audio_health()).unwrap_or_default();
    blocking("app_diagnostics", move || {
        let mut sample = crate::diagnostics::sample_shared();
        sample.audio_load = health.load;
        sample.audio_xruns = health.xruns;
        Ok(sample)
    }).await
}

/// Starts a drag on a deck.
///
/// Audio follows the pointer from here until `deck_scrub_end`: the deck reads
/// a decoded window at whatever rate the drag asks for, forwards or backwards,
/// which is what a hand on a record does and what a seek per pointer move
/// cannot do.
#[tauri::command]
pub async fn deck_scrub_begin<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    player: State<'_, Arc<crate::player::Player>>,
    deck: String,
) -> AppResult<()> {
    let engine = player.engine(&app)?;
    engine.scrub_begin(crate::player::deck_of(&deck));
    crate::player::start_ticker(&app);
    Ok(())
}

/// Where the pointer is now, mid-drag.
#[tauri::command]
pub async fn deck_scrub_to(
    player: State<'_, Arc<crate::player::Player>>,
    deck: String,
    // Fractional: the head's speed comes from how far this moved since the
    // last one, so rounding it to a millisecond quantises the speed.
    position_ms: f64,
) -> AppResult<()> {
    if let Some(engine) = player.opened() {
        engine.scrub_to_ms(crate::player::deck_of(&deck), position_ms);
    }
    Ok(())
}

/// Ends a drag. The playhead stays where the head came to rest.
#[tauri::command]
pub async fn deck_scrub_end<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    player: State<'_, Arc<crate::player::Player>>,
    deck: String,
) -> AppResult<()> {
    if let Some(engine) = player.opened() {
        engine.scrub_end(crate::player::deck_of(&deck));
        crate::player::start_ticker(&app);
    }
    Ok(())
}

/// Both decks now, for the interface to anchor itself when it starts up or
/// comes back from a reload.
#[tauri::command]
pub async fn deck_state(
    player: State<'_, Arc<crate::player::Player>>,
) -> AppResult<crate::player::TickDto> {
    Ok(player.opened().map_or_else(crate::player::TickDto::silent, |engine| {
        crate::player::tick_of(&engine.snapshot(), engine.master())
    }))
}

/// Previews a track from `position_ms` without loading it onto a deck: a
/// click on the waveform in the browser's Preview column. See `preview.rs`
/// for what rekordbox does and how that was established.
#[tauri::command]
pub async fn preview_play<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    player: State<'_, Arc<crate::player::Player>>,
    preview: State<'_, Arc<crate::preview::Preview>>,
    track: String,
    position_ms: f64,
) -> AppResult<()> {
    let library = state.library()?;
    let Some(path) = library.current_audio_path_of(&track) else {
        return Err(AppError::new(ErrorKind::NotFound, "That track's file could not be found.")
            .with_detail(format!("track {track}")));
    };
    let path = crate::device_library::openable(&state, &track, path);
    let decks = Arc::clone(&player);
    let preview = Arc::clone(&preview);
    // Waits on the file opening, which may be a disk waking up: off the
    // async runtime.
    blocking("preview_play", move || preview.play(&app, &decks, &track, &path, position_ms)).await
}

/// Stops the preview where it is.
#[tauri::command]
pub async fn preview_stop(preview: State<'_, Arc<crate::preview::Preview>>) -> AppResult<()> {
    preview.stop();
    Ok(())
}

/// The preview's track, whether it is playing, and where.
#[tauri::command]
pub async fn preview_state(
    preview: State<'_, Arc<crate::preview::Preview>>,
) -> AppResult<crate::preview::PreviewStateDto> {
    Ok(preview.state())
}

/// A track's cue points.
///
/// A hot cue's colour is what rekordbox paints for its `ColorTableIndex`,
/// from the complete `rbl_anlz::DRAWN_CUE_COLOURS` table extracted from
/// rekordbox. An invalid index is reported without a colour. A memory cue
/// carries its MEMORY list colour for `djmdCue.Color` 0-7, and none for
/// anything else; the frontend draws its waveform marker from it
/// (`memoryCueColours.ts`).
#[tauri::command]
pub async fn track_cues(
    state: State<'_, Arc<AppState>>,
    track: String,
) -> AppResult<Vec<CueDto>> {
    let library = state.library()?;
    let cue_state = Arc::clone(&state);
    blocking("track_cues", move || {
        const MEMORY_CSS: [&str; 8] = [
            "#E778F1", "#E33122", "#EBA44A", "#F4E458",
            "#66DD42", "#56BDF3", "#204FEF", "#8B1EEF",
        ];
        let Some(row) = library.row_of(&track) else { return Ok(Vec::new()) };
        // Rekordbox may have added cues since the library snapshot was built.
        // Refresh this track before reading its comments and colours so the
        // panel and waveform see the same current set of cues.
        let (comments, memory_colours) = cue_state.read_db(|db| {
            rbl_index::reload_cues_of(db, &library, &track)?;
            Ok((
                rbl_db::details::cue_comments(db.connection(), &track)?,
                rbl_db::details::memory_cue_colours(db.connection(), &track)?,
            ))
        }).map_err(write_error)?;
        Ok(library
            .cues_of(row)
            .iter()
            .map(|cue| CueDto {
                comment: comments.get(&cue.id.to_string()).cloned().unwrap_or_default(),
                id: if cue.id == 0 { String::new() } else { cue.id.to_string() },
                position_ms: cue.position_ms,
                out_ms: cue.out_ms,
                letter: cue.hot_letter().map(String::from).unwrap_or_default(),
                memory: cue.is_memory(),
                active_loop: cue.is_active_loop(),
                colour: if cue.is_memory() {
                    memory_colours.get(&cue.id.to_string()).and_then(|value| MEMORY_CSS.get(usize::from(*value))).map(|value| (*value).to_owned())
                } else { cue_colour_css(cue.colour) },
            })
            .collect())
    })
    .await
}

/// A track's phrases: the `INTRO` / `UP` / `CHORUS` strip rekordbox draws
/// above the waveform.
///
/// From `PSSI` in the `.EXT` file, with each phrase's beat resolved against
/// the `PQTZ` grid in the `.DAT` so the strip can be drawn on a time axis
/// without the caller fetching the grid as well.
#[tauri::command]
pub async fn track_phrases(
    state: State<'_, Arc<AppState>>,
    track: String,
) -> AppResult<Vec<PhraseDto>> {
    let dat = analysis_dat(&state, &track)?;
    blocking("track_phrases", move || {
        let Some(dat) = dat else { return Ok(Vec::new()) };

        let Ok(ext) = rbl_anlz::Anlz::read(&rbl_anlz::sibling(&dat, "EXT")) else {
            // Not analysed for phrases, or the file is gone: draw no strip
            // rather than fail the view.
            return Ok(Vec::new());
        };
        let Some(phrases) = ext.phrases() else { return Ok(Vec::new()) };

        // The grid is optional here. A phrase without a time is still worth
        // returning, since its beat number is what the tag actually holds.
        let grid = rbl_anlz::Anlz::read(&dat).ok().and_then(|d| d.beat_grid());

        Ok(phrases
            .into_iter()
            .take(MAX_PHRASES)
            .map(|phrase| PhraseDto {
                beat: u32::from(phrase.beat),
                label: phrase.label.to_owned(),
                kind: phrase.kind,
                // Beat numbers in `PSSI` are 1-based; the grid is a list.
                time_ms: grid.as_ref().and_then(|g| {
                    g.get(usize::from(phrase.beat).checked_sub(1)?).map(|b| b.time_ms)
                }),
            })
            .collect())
    })
    .await
}

/// Where rekordbox heard a voice, one intensity byte per 46.44 ms.
///
/// From `PVDI` in the `.2EX` file. Raw bytes rather than JSON: a long track
/// has tens of thousands of them, and `from` / `len` window the strip the same
/// way [`track_waveform`] windows a waveform, which is what keeps a response
/// inside the IPC cap.
#[tauri::command]
pub async fn track_vocals(
    state: State<'_, Arc<AppState>>,
    track: String,
    from: Option<u32>,
    len: Option<u32>,
) -> AppResult<tauri::ipc::Response> {
    let dat = analysis_dat(&state, &track)?;
    blocking("track_vocals", move || {
        let Some(dat) = dat else { return Ok(Vec::new()) };
        let Ok(two) = rbl_anlz::Anlz::read(&rbl_anlz::sibling(&dat, "2EX")) else {
            return Ok(Vec::new());
        };
        Ok(window_of(two.vocals().as_deref().unwrap_or_default(), 1, from, len))
    })
    .await
    .map(tauri::ipc::Response::new)
}

/// A page of the Collection tracks Auto Analysis would analyse: never
/// analysed, with their file where the library says.
///
/// rekordbox offers these at launch when Auto Analysis is on ("Auto Analysis
/// is starting.", OK/Cancel) [OBS: rekordbox 7.2.14 on chris-win11]. There can
/// be thousands, so they come a page at a time from row `from`; `next` is the
/// row to ask from for the next page, or `None` when the scan reached the end.
/// The pages are rows rather than offsets into the result so each file is
/// checked once however many pages are asked for.
#[tauri::command]
pub async fn unanalysed_tracks(
    state: State<'_, Arc<AppState>>,
    from: u32,
    limit: u32,
) -> AppResult<UnanalysedTracksDto> {
    if limit == 0 || limit > MAX_ROWS {
        return Err(
            AppError::new(ErrorKind::Malformed, "That page size is not valid.")
                .with_detail(format!("limit {limit} is outside 1..={MAX_ROWS}")),
        );
    }
    let library = state.library()?;
    blocking("unanalysed_tracks", move || {
        let wanted = limit as usize;
        let mut tracks = Vec::with_capacity(wanted);
        let mut next = None;
        for row in library.unanalysed_rows(from) {
            if tracks.len() == wanted {
                next = Some(row);
                break;
            }
            let index = row as usize;
            if !std::path::Path::new(library.folder_path.get(index)).exists() {
                continue;
            }
            tracks.push(UnanalysedTrackDto {
                id: library.ids.get(index).copied().unwrap_or(0).to_string(),
                title: library.title.get(index).to_owned(),
            });
        }
        Ok(UnanalysedTracksDto { tracks, next })
    })
    .await
}

/// How deep a chosen folder is walked. A music library is a handful of levels
/// deep; a folder that turns out to be a whole drive is not walked to the
/// bottom. Matches the relocate walk's ceiling.
const IMPORT_MAX_DEPTH: usize = 16;
/// How many entries the walk looks at in all, so a folder pointed at the root
/// of a disk ends rather than running for minutes. Shared across every chosen
/// path in one import.
const IMPORT_MAX_ENTRIES: usize = 500_000;

/// Expands the chosen paths into the audio files to import.
///
/// A file the user picked is kept as chosen — even a non-audio one, so
/// `import_file` still reports it as skipped rather than dropping it silently.
/// A directory is walked the way rekordbox walks one (depth first, name order,
/// hidden entries left alone; see [`rbl_db::import::audio_files_in`]), keeping
/// only the audio files rekordbox plays; a cover-art `.jpg` sitting beside the
/// tracks is simply not collected, not reported as skipped.
///
/// Pure filesystem work, so it runs under `blocking` with the writes below and
/// never touches the async thread.
fn expand_import_paths(paths: &[String]) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    let mut budget = rbl_db::import::WalkBudget::new(IMPORT_MAX_DEPTH, IMPORT_MAX_ENTRIES);
    for path in paths {
        let path = std::path::Path::new(path);
        // Anything that is not a directory is imported exactly as chosen.
        if !path.is_dir() {
            files.push(path.to_path_buf());
            continue;
        }
        if budget.exhausted() {
            break;
        }
        files.extend(rbl_db::import::audio_files_in(path, &mut budget));
    }
    files
}

/// The files an import of `paths` would take, found without importing any:
/// the walk `import_files` does, so a caller can import them in slices and
/// show how far along it is.
#[tauri::command]
pub async fn list_import_files(paths: Vec<String>) -> AppResult<Vec<String>> {
    blocking("list_import_files", move || {
        Ok(expand_import_paths(&paths)
            .into_iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect())
    })
    .await
}

/// Adds files to the library.
///
/// A chosen path may be a single file or a folder: a folder is walked
/// recursively for the audio files rekordbox plays (see [`expand_import_paths`]),
/// so picking a directory imports everything under it. Reports what happened
/// per file rather than failing the whole batch: a folder of a hundred tracks
/// with two unreadable ones should import ninety-eight, not nothing.
#[tauri::command]
pub async fn import_files<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    paths: Vec<String>,
) -> AppResult<ImportReportDto> {
    import_files_then(app, state, paths, true).await
}

/// One slice of a larger import: the same as [`import_files`] but the library
/// is not re-read afterwards, because a reload re-reads all of it. The caller
/// sends `reload_library` once, after the last slice.
#[tauri::command]
pub async fn import_files_slice<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    paths: Vec<String>,
) -> AppResult<ImportReportDto> {
    import_files_then(app, state, paths, false).await
}

async fn import_files_then<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    paths: Vec<String>,
    reload_after: bool,
) -> AppResult<ImportReportDto> {
    let state_for_edit = Arc::clone(&state);
    let writing = Arc::clone(&state);
    let report = blocking("import_files", move || {
        let files = expand_import_paths(&paths);
        import_files_with_artwork(&writing, &files, |cover| {
            writing.write(|writer| writer.publish_import_cover(cover))
        })
    })
    .await?;

    // Only reload if anything landed; a batch that imported nothing has not
    // changed the library.
    if report.imported > 0 {
        if reload_after {
            reload(app.clone(), Arc::clone(&state_for_edit)).await?;
        }
        announce_history(&app, &state_for_edit);
    }
    Ok(report)
}

/// Import rows first, then let the caller publish each prepared cover with a fresh writer.
fn import_files_with_artwork(
    writing: &AppState,
    files: &[std::path::PathBuf],
    publish: impl FnMut(rbl_db::write::PreparedImportCover<'_>) -> rbl_db::Result<bool>,
) -> AppResult<ImportReportDto> {
    let (report, artwork) = writing
        .write(|writer| {
            let mut imported = 0_u32;
            let mut skipped = Vec::new();
            let mut tracks = Vec::new();
            let mut existing = Vec::new();
            // One transaction for the whole batch; a file already in the
            // library is not a failure, because a drop onto a playlist
            // still wants that track in the playlist.
            let (outcomes, artwork) = writer.import_files_deferring_artwork(files)?;
            for (file, outcome) in files.iter().zip(outcomes) {
                let title = file
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                match outcome {
                    rbl_db::write::ImportOutcome::Existing(id) => {
                        existing.push(crate::dto::ImportedTrackDto { id, title });
                    }
                    rbl_db::write::ImportOutcome::Added(id) => {
                        imported += 1;
                        tracks.push(crate::dto::ImportedTrackDto { id, title });
                    }
                    rbl_db::write::ImportOutcome::Refused(reason) => {
                        skipped.push(rbl_db::write::skipped_file(file, &reason));
                    }
                }
            }
            Ok((ImportReportDto { imported, skipped, tracks, existing }, artwork))
        })
        .map_err(write_error)?;
    if let Some(artwork) = artwork {
        artwork.finish(publish);
        let _gate = writing.edit_gate.lock();
        if !writing.location().is_ok_and(|location| artwork.matches_library(&location)) {
            return Err(AppError::new(ErrorKind::Conflict,
                "The library changed during import. The imported tracks remain in the previous library."));
        }
    }
    Ok(report)
}

/// A folder from Finder or Explorer dropped onto the Playlists root or a
/// playlist folder: one playlist named after it, holding every audio file
/// under it, subfolders flattened, the way rekordbox does it (see
/// [`rbl_db::write::Writer::import_folder_as_playlist`]).
///
/// One folder per call, because a same-named sibling may stop that folder
/// until the user says what to do with it: the clash comes back in
/// `conflict` with nothing written, and the call is repeated with `replace`
/// set to it to replace it, or with `copy` to import the folder beside it
/// under a free name (`renamed`). `copy` on the first call does that without
/// asking. The whole folder is one transaction.
///
/// `at` is the drop's insert index among `parent`'s children (`None`: the
/// end). rekordbox puts every folder of one drop at that same index, so the
/// caller passes each folder the `at` the previous one returned.
#[tauri::command]
pub async fn import_folder_playlist<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    path: String,
    parent: String,
    replace: Option<String>,
    at: Option<u32>,
    copy: Option<bool>,
) -> AppResult<FolderPlaylistDto> {
    let writing = Arc::clone(&state);
    let report = blocking("import_folder_playlist", move || {
        let dir = std::path::PathBuf::from(&path);
        let name = dir
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut report = FolderPlaylistDto {
            name: name.clone(),
            renamed: None,
            replaced: None,
            playlist: None,
            conflict: None,
            folder: dir.is_dir(),
            imported: 0,
            skipped: Vec::new(),
            tracks: Vec::new(),
            existing: 0,
            at,
        };
        if !report.folder || name.is_empty() {
            return Ok(report);
        }
        let mut budget = rbl_db::import::WalkBudget::new(IMPORT_MAX_DEPTH, IMPORT_MAX_ENTRIES);
        let files = rbl_db::import::audio_files_in(&dir, &mut budget);
        // Held from the write to the history entry, so no Undo runs between.
        let _gate = writing.edit_gate.lock();
        let mut outcome = writing
            .write(|writer| {
                let clash = match (replace.as_deref(), copy.unwrap_or(false)) {
                    (Some(id), _) => rbl_db::write::FolderClash::Replace(id),
                    (None, true) => rbl_db::write::FolderClash::Copy,
                    (None, false) => rbl_db::write::FolderClash::Ask,
                };
                writer.import_folder_as_playlist(
                    &name,
                    &parent,
                    &files,
                    clash,
                    at.and_then(|at| usize::try_from(at).ok()),
                )
            })
            .map_err(write_error)?;
        report.playlist = outcome.playlist;
        report.renamed = outcome.renamed;
        report.replaced = outcome.replaced.map(|r| crate::dto::ReplacedListDto {
            lists: u32::try_from(r.lists).unwrap_or(u32::MAX),
            tracks: u32::try_from(r.tracks).unwrap_or(u32::MAX),
        });
        report.conflict = outcome.conflict;
        let replacement = outcome.replacement.take();
        report.imported = u32::try_from(outcome.imported.len()).unwrap_or(u32::MAX);
        report.existing = u32::try_from(outcome.existing.len()).unwrap_or(u32::MAX);
        report.skipped = outcome.skipped;
        report.at = outcome.at.map(|at| u32::try_from(at).unwrap_or(u32::MAX)).or(at);
        report.tracks = outcome
            .imported
            .into_iter()
            .map(|(id, file)| crate::dto::ImportedTrackDto {
                id,
                title: file
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            })
            .collect();
        if let Some(replacement) = replacement {
            // Replace existing is one step of history (#426): Undo takes the
            // new playlist away and puts the replaced list back. The tracks
            // it imported stay in the collection.
            writing.edit_history.lock().record(LibraryEdit::ReplacePlaylist(replacement), "Replace Playlist");
        } else if report.playlist.is_some() {
            // An edit outside the undo history starts a new branch.
            writing.edit_history.lock().clear_redo();
        }
        Ok(report)
    })
    .await?;

    // Both the tree and, usually, the collection changed.
    if report.playlist.is_some() {
        let generation = reload(app.clone(), Arc::clone(&state)).await?;
        let history = history_dto(generation, &state.edit_history.lock());
        let _ = tauri::Emitter::emit(&app, "edit-history:changed", history);
    }
    Ok(report)
}

/// The history's name for every relocation run (#502): Undo Relocate.
pub(crate) const RELOCATE_LABEL: &str = "Relocate";

/// Relocate: points a track at the file chosen for it.
///
/// [OBS rekordbox 7.2.19 static, `MissingFileTable::showFileChooser`
/// @0x1012a8408] A file the collection already holds is refused with "This
/// file is already in the collection." and nothing is written.
#[tauri::command]
pub async fn relocate_track<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    track: String,
    path: String,
    snapshot: Option<String>,
) -> AppResult<crate::relocate::RelocateReportDto> {
    crate::relocate::relocate_one(app, Arc::clone(&state), track, path, snapshot).await
}

#[tauri::command]
pub async fn create_playlist<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    name: String,
    parent: String,
    index: Option<usize>,
) -> AppResult<u32> {
    recorded_edit(app, state, "create_playlist", Touched::Playlists, "Create Playlist", move |w| {
        w.create_with_undo(&name, &parent, rbl_db::write::ATTRIBUTE_PLAYLIST, index)
            .map(|(_, made)| LibraryEdit::CreatePlaylist(made))
    })
    .await
    .map(|history| history.generation)
}

/// Ordinary create with the writer's exact row identity. The original
/// `create_playlist` command remains generation-only for existing callers.
#[tauri::command]
pub async fn create_playlist_with_result<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    name: String,
    parent: String,
    index: Option<usize>,
    context: String,
) -> AppResult<CreatedPlaylistDto> {
    let owner = Arc::clone(&state);
    let created = Arc::new(std::sync::OnceLock::new());
    let result = Arc::clone(&created);
    let history = recorded_edit_with(
        app, state, "create_playlist", Touched::Playlists,
        move |w| {
            if !owner.playlist_deletion_context_matches(&context, &w.library().location().master_db) {
                return Err(rbl_db::DbError::Conflict("the selected library has changed".into()));
            }
            w.create_with_undo(&name, &parent, rbl_db::write::ATTRIBUTE_PLAYLIST, index)
                .map(|(_, made)| made)
        },
        move |history, made| {
            let _ = result.set(made.id().to_owned());
            history.record(LibraryEdit::CreatePlaylist(made), "Create Playlist");
        },
    ).await?;
    let id = created.get().cloned()
        .ok_or_else(|| AppError::new(ErrorKind::Internal, "The created playlist identity was not returned."))?;
    Ok(CreatedPlaylistDto { id, generation: history.generation })
}

#[cfg(test)]
#[path = "playlist_creation_tests.rs"]
mod playlist_creation_tests;

#[cfg(test)]
#[path = "duplicates_tests.rs"]
mod duplicates_tests;

/// An intelligent playlist's rule, for the editor. Refused when the rule
/// nests groups, which the editor cannot show without losing them.
#[tauri::command]
pub async fn smart_rule(state: State<'_, Arc<AppState>>, playlist: String) -> AppResult<SmartRuleDto> {
    let library = state.library()?;
    blocking("smart_rule", move || {
        let playlists = library.playlists();
        let Some(index) = playlist.parse::<u64>().ok().and_then(|id| playlists.index_of(id)) else {
            return Err(AppError::new(ErrorKind::NotFound, "That playlist is not in the library."));
        };
        let Some(rule) = playlists.smart_rule(index) else {
            // A new intelligent playlist, or one whose rule does not parse,
            // starts from an empty "all of the following".
            return Ok(SmartRuleDto { logic: "all".to_owned(), conditions: Vec::new() });
        };
        rule_to_dto(&rule)
    })
    .await
}

fn rule_to_dto(rule: &rbl_index::SmartRule) -> AppResult<SmartRuleDto> {
    use rbl_index::smart::{Item, Logic};
    let mut conditions = Vec::with_capacity(rule.root.items.len());
    for item in &rule.root.items {
        match item {
            Item::Condition(c) => {
                // As the editor shows them: a BPM in BPM, not the
                // hundredths `SmartList` holds.
                let (left, right, unit) = c.editor_values();
                conditions.push(SmartConditionDto {
                    property: c.property.name().to_owned(),
                    operator: c.operator.code().to_owned(),
                    left,
                    right,
                    unit,
                });
            }
            Item::Group(_) => {
                return Err(AppError::new(
                    ErrorKind::Malformed,
                    "This intelligent playlist nests groups of conditions, which this editor cannot show.",
                ))
            }
        }
    }
    Ok(SmartRuleDto {
        logic: match rule.root.logic {
            Logic::All => "all",
            Logic::Any => "any",
        }
        .to_owned(),
        conditions,
    })
}

fn rule_from_dto(dto: &SmartRuleDto) -> AppResult<rbl_index::SmartRule> {
    use rbl_index::smart::{Condition, Group, Item, Logic, Operator, Property};
    let mut items = Vec::with_capacity(dto.conditions.len());
    for c in &dto.conditions {
        let property = Property::from_name(&c.property);
        if property == Property::Unsupported {
            return Err(AppError::new(ErrorKind::Malformed, format!("{:?} is not a property a rule can use here.", c.property)));
        }
        let Some(operator) = Operator::from_code(&c.operator) else {
            return Err(AppError::new(ErrorKind::Malformed, format!("{:?} is not an operator.", c.operator)));
        };
        // Stored as rekordbox's own dialog stores them (a BPM in
        // hundredths), so rekordbox reads the rule rbx wrote as written.
        items.push(Item::Condition(Condition::from_editor(property, operator, &c.left, &c.right, &c.unit)));
    }
    Ok(rbl_index::SmartRule {
        root: Group { logic: if dto.logic == "any" { Logic::Any } else { Logic::All }, items },
    })
}

/// Create New Intelligent Playlist: a rule under `parent`, named as given.
#[tauri::command]
pub async fn create_smart_playlist<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    name: String,
    parent: String,
    rule: SmartRuleDto,
    index: Option<usize>,
) -> AppResult<u32> {
    let rule = rule_from_dto(&rule)?;
    recorded_edit(app, state, "create_smart_playlist", Touched::Playlists, "Create Intelligent Playlist", move |w| {
        w.create_smart_playlist_with_undo(&name, &parent, index, |id| rule.to_xml(id.parse().unwrap_or(0)))
            .map(|(_, made)| LibraryEdit::CreatePlaylist(made))
    })
    .await
    .map(|history| history.generation)
}

/// Replaces an intelligent playlist's rule.
#[tauri::command]
pub async fn set_smart_rule<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    playlist: String,
    rule: SmartRuleDto,
) -> AppResult<u32> {
    let rule = rule_from_dto(&rule)?;
    let xml = rule.to_xml(playlist.parse().unwrap_or(0));
    recorded_edit(app, state, "set_smart_rule", Touched::Playlists, "Edit Intelligent Playlist", move |w| {
        w.set_smart_list_with_undo(&playlist, &xml).map(|(_, edit)| LibraryEdit::PlaylistEdit(edit))
    })
    .await
    .map(|history| history.generation)
}

#[tauri::command]
pub async fn create_folder<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    name: String,
    parent: String,
    index: Option<usize>,
) -> AppResult<u32> {
    recorded_edit(app, state, "create_folder", Touched::Playlists, "Create Folder", move |w| {
        w.create_with_undo(&name, &parent, rbl_db::write::ATTRIBUTE_FOLDER, index)
            .map(|(_, made)| LibraryEdit::CreatePlaylist(made))
    })
    .await
    .map(|history| history.generation)
}

#[tauri::command]
pub async fn rename_playlist<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    id: String,
    name: String,
) -> AppResult<EditHistoryDto> {
    recorded_edit(app, state, "rename_playlist", Touched::Playlists, "Rename Playlist", move |w| {
        w.rename_with_undo(&id, &name).map(|(_, edit)| LibraryEdit::RenamePlaylist(edit))
    }).await
}

#[tauri::command]
pub async fn move_playlist<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    id: String,
    parent: String,
    index: Option<usize>,
) -> AppResult<EditHistoryDto> {
    recorded_edit(app, state, "move_playlist", Touched::Playlists, "Move Playlist", move |w| {
        w.move_with_undo(&id, &parent, index).map(|(_, edit)| LibraryEdit::MovePlaylist(edit))
    }).await
}

/// Sort Items on a folder, or on the Playlists heading (`folder` is
/// `"root"`): its children in name order, by the collator rekordbox uses for
/// `language` (the app's UI language), as one Undo step.
#[tauri::command]
pub async fn sort_playlist_items<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    folder: String,
    language: Option<String>,
) -> AppResult<EditHistoryDto> {
    recorded_edit(app, state, "sort_playlist_items", Touched::Playlists, "Sort Items", move |w| {
        let collator = rbl_index::collate::NameCollator::new(language.as_deref());
        w.sort_children_with_undo(&folder, |a, b| collator.compare(a, b))
            .map(|(_, edit)| LibraryEdit::SortPlaylists(edit))
    }).await
}

#[tauri::command]
pub async fn delete_playlist<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    id: String,
) -> AppResult<EditHistoryDto> {
    recorded_edit(app, state, "delete_playlist", Touched::Playlists, "Delete Playlist", move |w| {
        w.delete_playlist_with_undo(&id).map(|(_, edit)| LibraryEdit::DeletePlaylist(edit))
    }).await
}

#[tauri::command]
pub async fn playlist_deletion_context(state: State<'_, Arc<AppState>>) -> AppResult<String> {
    state.playlist_deletion_context()
}

/// The Playlists heading deletes only the local forest confirmed by the user.
#[tauri::command]
pub async fn delete_playlist_children<R: tauri::Runtime>(
    app: tauri::AppHandle<R>, state: State<'_, Arc<AppState>>,
    roots: Vec<String>, expected: Vec<String>, context: String,
) -> AppResult<EditHistoryDto> {
    let owner = Arc::clone(&state);
    recorded_edit(app, state, "delete_playlist_children", Touched::Playlists, "Delete Playlist", move |w| {
        if !owner.playlist_deletion_context_matches(&context, &w.library().location().master_db) {
            return Err(rbl_db::DbError::Conflict("the confirmed library has changed".into()));
        }
        w.delete_playlist_children_with_undo(&roots, &expected)
            .map(|(_, edit)| LibraryEdit::DeletePlaylist(edit))
    }).await
}

#[tauri::command]
pub async fn undo_edit<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
) -> AppResult<EditHistoryDto> {
    run_history(app, Arc::clone(&state), true).await
}

#[tauri::command]
pub async fn redo_edit<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
) -> AppResult<EditHistoryDto> {
    run_history(app, Arc::clone(&state), false).await
}

/// Edit › Undo or Redo of the library history, and the window told what
/// the menu offers next. A refused conflicting entry is gone from the
/// history, so the window hears of that too.
async fn run_history<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: Arc<AppState>,
    undo: bool,
) -> AppResult<EditHistoryDto> {
    let worker = Arc::clone(&state);
    let name = if undo { "undo_edit" } else { "redo_edit" };
    let result = blocking(name, move || step_history(&worker, undo)).await;
    match &result {
        Ok((dto, stepped)) => {
            // A cue entry names its track, as the cue edit itself does,
            // rather than making every list fetch again (#504); a Tag List
            // entry tells the Tag List alone, as its removal did (#508).
            let _ = match stepped {
                Stepped::Cues(track) => tauri::Emitter::emit(&app, "cues:changed", track),
                Stepped::TagList => tauri::Emitter::emit(&app, Touched::TagList.event(), dto.generation),
                Stepped::Library => tauri::Emitter::emit(&app, "library:changed", dto.generation),
            };
            let _ = tauri::Emitter::emit(&app, "edit-history:changed", dto.clone());
        }
        Err(error) if error.kind == ErrorKind::Conflict => announce_history(&app, &state),
        Err(_) => {}
    }
    result.map(|(dto, _)| dto)
}

/// What an Undo or Redo changed, for the event the window is sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Stepped {
    Library,
    TagList,
    /// One track's cues (#504).
    Cues(String),
}

/// Runs the next Undo (`undo`) or Redo entry of the library history.
///
/// Every row it would write is checked first against the value the entry
/// expects there: the edit's result for Undo, what it replaced for Redo.
/// When something outside the history (a player over LINK, an import,
/// rekordbox) changed one since, nothing is written, the newer value stays,
/// and only that entry leaves the history, refused with
/// [`ErrorKind::Conflict`] and a message saying why. The rest of the
/// history stays usable: each entry checks its own rows when it runs.
/// Chris's decision of 2026-10-22 on #506 (refuse, keep unrelated history).
/// Also answers what the window is to be told changed: the track a cue
/// entry changed (`cues:changed`), the Tag List (`tag-list:changed`), or
/// the library (`library:changed`).
pub(crate) fn step_history(state: &AppState, undo: bool) -> AppResult<(EditHistoryDto, Stepped)> {
    let _gate = state.edit_gate.lock();
    let entry = {
        let history = state.edit_history.lock();
        if undo { history.undo.last().cloned() } else { history.redo.last().cloned() }
    }
    .ok_or_else(|| AppError::new(ErrorKind::NotFound, if undo {
        "There is no library edit to undo."
    } else {
        "There is no library edit to redo."
    }))?;
    let touched = touched_by(&entry.edit);
    let result = state.write_history_then(
        |w| {
            check_history(w, &entry.edit, undo)?;
            apply_history(w, &entry.edit, undo)
        },
        |db, ()| refresh_after_edit(state, db, touched),
    );
    let mut history = state.edit_history.lock();
    match result {
        Ok(generation) => {
            history.drop_next(undo);
            let stepped = match &entry.edit {
                LibraryEdit::Cues(revision) => Stepped::Cues(revision.content().to_owned()),
                LibraryEdit::ListRemoval(removal) if matches!(removal.list(), rbl_db::write::RemovalList::TagList) => Stepped::TagList,
                _ => Stepped::Library,
            };
            if undo { history.redo.push(entry); } else { history.undo.push(entry); }
            Ok((history_dto(generation, &history), stepped))
        }
        Err(rbl_db::DbError::Conflict(reason)) => {
            history.drop_next(undo);
            tracing::info!(label = entry.label, undo, %reason, "library history entry refused: changed since");
            Err(AppError::new(ErrorKind::Conflict, format!(
                "Can't {} {}: {reason}. The newer change was kept.",
                if undo { "undo" } else { "redo" },
                entry.label,
            )))
        }
        Err(error) => Err(write_error(error)),
    }
}

/// Add Tracks to Playlist: one Undo per drop or menu choice (#499). The
/// window sends a large add a slice at a time, each with the same
/// `transaction`, and the slices join one history entry.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AddTracksResultDto {
    pub generation: u32,
    pub added: usize,
}

#[tauri::command]
pub async fn add_tracks_to_playlist<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    playlist: String,
    tracks: Vec<String>,
    allow_duplicates: Option<bool>,
    transaction: Option<String>,
) -> AppResult<AddTracksResultDto> {
    let allow = allow_duplicates.unwrap_or(false);
    let added = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&added);
    let dto = recorded_edit_with(
        app,
        state,
        "add_tracks_to_playlist",
        Touched::Playlists,
        move |w| w.add_tracks_with_undo(&playlist, &tracks, allow).map(|(_, addition)| addition),
        move |history, addition: rbl_db::write::PlaylistTrackAddition| {
            count.store(addition.added().len(), Ordering::Relaxed);
            history.record_addition(addition, transaction, "Add Tracks to Playlist");
        },
    )
    .await?;
    Ok(AddTracksResultDto { generation: dto.generation, added: added.load(Ordering::Relaxed) })
}

/// Which of `tracks` the playlist already holds, for the question asked
/// before they are added again.
#[tauri::command]
pub async fn playlist_duplicates(
    state: State<'_, Arc<AppState>>,
    playlist: String,
    tracks: Vec<String>,
) -> AppResult<Vec<String>> {
    let library = state.library()?;
    blocking("playlist_duplicates", move || {
        let playlists = library.playlists();
        let Some(index) = playlist.parse::<u64>().ok().and_then(|id| playlists.index_of(id)) else {
            return Err(AppError::new(ErrorKind::NotFound, "That playlist is not in the library."));
        };
        let held: std::collections::HashSet<_> = playlists.members.get(index).into_iter().flatten().copied().collect();
        drop(playlists);
        Ok(tracks
            .into_iter()
            .filter(|track| library.row_of(track).is_some_and(|row| held.contains(&row)))
            .collect())
    })
    .await
}

/// Reload Tag: the file's tags read again over each track's row.
///
/// One Undo for the whole selection (#503), labelled "Track Edit" like the
/// other multi-track edits: every column the files changed, with its exact
/// value before and after. Undo puts the library's values back; it does not
/// touch the files. Each track is its own transaction, so a track whose file
/// cannot be read stops the reload and the tracks already reloaded are put
/// back first, as [`each_track`] does: it lands on every track or on none.
#[tauri::command]
pub async fn reload_tags<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    tracks: Vec<String>,
) -> AppResult<u32> {
    recorded_edit(app, state, "reload_tags", Touched::Tracks, "Track Edit", move |w| {
        let mut edits = Vec::new();
        for track in &tracks {
            match w.reload_tags_with_undo(track) {
                Ok((_, changed)) => edits.extend(changed),
                Err(error) => return Err(roll_back(w, &edits, error)),
            }
        }
        Ok(LibraryEdit::Track(edits))
    })
    .await
    .map(|dto| dto.generation)
}

/// Puts tracks on the Tag List, rekordbox's temporary list, on the end.
#[tauri::command]
pub async fn add_to_tag_list<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    tracks: Vec<String>,
) -> AppResult<u32> {
    edit(app, state, "add_to_tag_list", Touched::TagList, move |w| w.tag_list_add(&tracks).map(|_| ())).await
}

#[tauri::command]
pub async fn remove_from_tag_list<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    tracks: Vec<String>,
) -> AppResult<u32> {
    recorded_list_removal(app, state, "remove_from_tag_list", Touched::TagList, "Remove from Tag List", move |w| {
        w.tag_list_remove_with_undo(&tracks)
    })
    .await
}

#[tauri::command]
pub async fn clear_tag_list<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
) -> AppResult<u32> {
    recorded_list_removal(app, state, "clear_tag_list", Touched::TagList, "Clear Tag List", rbl_db::write::Writer::tag_list_clear_with_undo)
        .await
}

/// Remove from Tag List, Clear Tag List and Remove from History: one Undo
/// entry for the whole selection or the whole clear (#508). The window
/// still asks first, in rekordbox's words; nothing taken off records
/// nothing. Answers the generation, as the edit did before it was recorded.
async fn recorded_list_removal<R: tauri::Runtime, F>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    name: &'static str,
    touched: Touched,
    label: &'static str,
    action: F,
) -> AppResult<u32>
where
    F: FnOnce(&mut rbl_db::write::Writer) -> Result<(rbl_db::write::Changed, rbl_db::write::ListRemoval), rbl_db::DbError>
        + Send
        + 'static,
{
    recorded_edit(app, state, name, touched, label, move |w| action(w).map(|(_, removal)| LibraryEdit::ListRemoval(removal)))
        .await
        .map(|dto| dto.generation)
}

#[tauri::command]
pub async fn remove_tracks_from_playlist<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    playlist: String,
    tracks: Vec<String>,
) -> AppResult<EditHistoryDto> {
    recorded_edit(app, state, "remove_tracks_from_playlist", Touched::Playlists, "Remove Tracks from Playlist", move |w| {
        w.remove_tracks_with_undo(&playlist, &tracks).map(|(_, edit)| LibraryEdit::RemovePlaylistTracks(edit))
    }).await
}

/// Tracks that share a title and an artist, case and accents aside.
///
/// One pass over the folded title column and the artists' folded names —
/// both already in memory for search and sort — into a map of groups, so
/// 38,681 tracks cost a few milliseconds. Same file size or same audio is
/// not tried: a re-encode of the same track has neither, and the same
/// title under the same artist is what a person calls a duplicate.
#[tauri::command]
pub async fn find_duplicates(state: State<'_, Arc<AppState>>, limit: u32) -> AppResult<DuplicatesDto> {
    let library = state.library()?;
    let wanted = (limit as usize).min(MAX_ROWS as usize);
    blocking("find_duplicates", move || {
        let mut groups: std::collections::HashMap<(&str, &str), Vec<usize>> = std::collections::HashMap::new();
        for index in 0..library.len() {
            let title = library.title_folded.get(index);
            if title.trim().is_empty() {
                continue;
            }
            let artist = library.artists.folded(library.artist.get(index).copied().unwrap_or(rbl_index::NO_ID));
            groups.entry((title, artist)).or_default().push(index);
        }
        let mut found: Vec<Vec<usize>> = groups.into_values().filter(|rows| rows.len() > 1).collect();
        // By title, so the list reads the same from one look to the next.
        found.sort_by(|a, b| {
            let name = |rows: &Vec<usize>| rows.first().map_or("", |&i| library.title_folded.get(i)).to_owned();
            name(a).cmp(&name(b))
        });
        let extra = found.iter().map(|rows| u32::try_from(rows.len() - 1).unwrap_or(u32::MAX)).fold(0_u32, u32::saturating_add);
        let shown = found
            .iter()
            .take(wanted)
            .map(|rows| {
                let first = rows.first().copied().unwrap_or(0);
                DuplicateGroupDto {
                    title: library.title.get(first).to_owned(),
                    artist: library.artist_name(u32::try_from(first).unwrap_or(0)).to_owned(),
                    tracks: rows
                        .iter()
                        .map(|&i| {
                            let path = library.folder_path.get(i);
                            DuplicateTrackDto {
                                id: library.ids.get(i).copied().unwrap_or(0).to_string(),
                                path: path.to_owned(),
                                duration_sec: library.length_sec.get(i).copied().unwrap_or(0),
                                present: !path.is_empty() && std::path::Path::new(path).is_file(),
                            }
                        })
                        .collect(),
                }
            })
            .collect();
        Ok(DuplicatesDto { groups: u32::try_from(found.len()).unwrap_or(u32::MAX), extra, shown })
    })
    .await
}

/// Merge in the Duplicated File Manager (#864, #1377): `representative`
/// stays, is put on the end of every playlist that held one of `others` and
/// not it, and `others` then leave the collection and every playlist they
/// were in, all as one step of Edit › Undo. Every track named must share the
/// representative's folded title and artist, so a stale list cannot take out
/// a track that is no longer one of its copies. The music files are never
/// touched.
///
/// [OBS rekordbox v7 FAQ, "Merge Duplicate Files"] one selected file stays;
/// the others are deleted from the library; the files stay on disk; "all
/// information from the merged files will be replaced by the information of
/// the representative file". For the playlists see
/// [`rbl_db::write::Writer::merge_duplicates_with_undo`].
/// [UNKNOWN] what rekordbox does to the removed tracks' history entries;
/// here the merge leaves those rows untouched.
#[tauri::command]
pub async fn merge_duplicates<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    representative: String,
    others: Vec<String>,
) -> AppResult<EditHistoryDto> {
    let library = state.library()?;
    let ids = others.clone();
    let head = representative.clone();
    blocking("merge_duplicates_check", move || {
        let key = |id: &str| -> AppResult<(String, String)> {
            let row = library
                .row_of(id)
                .ok_or_else(|| AppError::new(ErrorKind::NotFound, "A track in the list is no longer in the library."))?;
            let index = row as usize;
            let title = library.title_folded.get(index);
            if title.trim().is_empty() {
                return Err(AppError::new(ErrorKind::Malformed, "A track without a title is not merged."));
            }
            let artist = library.artists.folded(library.artist.get(index).copied().unwrap_or(rbl_index::NO_ID));
            Ok((title.to_owned(), artist.to_owned()))
        };
        if ids.is_empty() || ids.contains(&head) {
            return Err(AppError::new(ErrorKind::Malformed, "Choose a representative and at least one other copy."));
        }
        let wanted = key(&head)?;
        for id in &ids {
            if key(id)? != wanted {
                return Err(AppError::new(ErrorKind::Malformed, "Those tracks no longer share a title and artist."));
            }
        }
        Ok(())
    })
    .await?;
    recorded_edit(app, state, "merge_duplicates", Touched::Tracks, "Merge Duplicate Files", move |w| {
        w.merge_duplicates_with_undo(&representative, &others).map(|(_, edit)| LibraryEdit::MergeDuplicates(edit))
    })
    .await
}

/// Imports a rekordbox XML collection: the files it names into the
/// library, the playlist tree, and the cues of each track that landed.
#[tauri::command]
pub async fn import_xml<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    path: String,
    replace: Option<bool>,
) -> AppResult<XmlImportReportDto> {
    import_collection(app, state, path, "import_xml", replace.unwrap_or(false), |path| {
        let document = rbl_db::xml::XmlLibrary::parse(&read_collection_text(path)?);
        if document.tracks.is_empty() && document.nodes.is_empty() {
            return Err(AppError::new(ErrorKind::Malformed, "That is not a rekordbox XML collection."));
        }
        Ok(document)
    })
    .await
}

/// File › Import iTunes Library…: Music.app's `Library.xml`, its tracks
/// and its playlist tree, through the same importer as a rekordbox XML
/// collection.
#[tauri::command]
pub async fn import_itunes<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    path: String,
    replace: Option<bool>,
) -> AppResult<XmlImportReportDto> {
    import_collection(app, state, path, "import_itunes", replace.unwrap_or(false), |path| {
        rbl_db::itunes::parse(&read_collection_text(path)?)
            .ok_or_else(|| AppError::new(ErrorKind::Malformed, "That is not an iTunes or Music library file."))
    })
    .await
}

/// The iTunes column's playlist tree: folders and playlists only, flattened
/// with a 1-based depth to sit beside the rekordbox column, and an
/// `itunes:<index>` id so a selective import can name the chosen ones.
fn itunes_tree_dto(library: &rbl_db::xml::XmlLibrary) -> Vec<TreeNodeDto> {
    library
        .nodes
        .iter()
        .enumerate()
        .map(|(index, node)| TreeNodeDto {
            id: format!("itunes:{index}"),
            name: node.name.clone(),
            kind: if node.folder { "folder" } else { "playlist" },
            // Parsed 0-based below ROOT; the Sync Manager draws top-level rows
            // at depth 1, as it does the rekordbox column.
            depth: u32::try_from(node.depth + 1).unwrap_or(1),
            expanded: None,
            child_count: None,
        })
        .collect()
}

/// The source an [`ItunesLibraryDto`] names for the library read through
/// the iTunesLibrary framework rather than from a file, followed by `#` and
/// the number of the [`MusicSnapshots`] entry the tree was made from. Not a
/// path: a file picker never returns it.
pub(crate) const MUSIC_APP_SOURCE: &str = "music-app:library";

/// How many Music libraries read for the iTunes column are kept, so a second
/// Sync Manager window, or one opened again, does not take the first one's
/// playlists away while it is still showing them.
const KEPT_MUSIC_SNAPSHOTS: usize = 4;

/// The Music libraries the iTunes column was shown, newest last, each by the
/// source its tree names. Import takes the ticked playlists from the very
/// library their `itunes:<index>` ids were counted in, so playlists added,
/// removed or moved in Music since cannot shift them, and an import (and
/// its second run after the replace question) reads no library again: a
/// framework read can wait minutes for the system's Music library agent.
struct MusicSnapshots {
    next: u64,
    kept: std::collections::VecDeque<(String, Arc<rbl_db::xml::XmlLibrary>)>,
}

impl MusicSnapshots {
    const fn new() -> Self {
        Self { next: 0, kept: std::collections::VecDeque::new() }
    }

    /// Keeps `library`, the oldest one going when there are too many, and
    /// returns the source that names it.
    fn keep(&mut self, library: rbl_db::xml::XmlLibrary) -> String {
        self.next += 1;
        let source = format!("{MUSIC_APP_SOURCE}#{}", self.next);
        self.kept.push_back((source.clone(), Arc::new(library)));
        while self.kept.len() > KEPT_MUSIC_SNAPSHOTS {
            self.kept.pop_front();
        }
        source
    }

    /// The library `source` names, while it is kept.
    fn get(&self, source: &str) -> Option<Arc<rbl_db::xml::XmlLibrary>> {
        self.kept.iter().find(|(kept, _)| kept == source).map(|(_, library)| Arc::clone(library))
    }
}

static MUSIC_SNAPSHOTS: parking_lot::Mutex<MusicSnapshots> = parking_lot::Mutex::new(MusicSnapshots::new());

/// How many times the Music library was read through the framework, for the
/// log and for tests that an import reads none.
static MUSIC_APP_READS: AtomicUsize = AtomicUsize::new(0);

/// Keeps `library` as the Music library an iTunes column shows, and returns
/// the source its tree names it by. Public so tests can stand in a library
/// for the framework.
#[doc(hidden)]
pub fn remember_music_library(library: rbl_db::xml::XmlLibrary) -> String {
    MUSIC_SNAPSHOTS.lock().keep(library)
}

/// How many framework reads this process made.
#[doc(hidden)]
pub fn music_app_reads() -> usize {
    MUSIC_APP_READS.load(Ordering::Relaxed)
}

/// The Music app's library through the iTunesLibrary framework, as a
/// collection. `None` when the framework gives none — off macOS, without the
/// Media & Apple Music permission, or with no tracks — so the caller falls
/// back to an XML file; the reason is logged.
fn music_app_collection() -> Option<rbl_db::xml::XmlLibrary> {
    #[cfg(target_os = "macos")]
    {
        let started = std::time::Instant::now();
        let read = rbl_db::itunes::framework::read();
        let reads = MUSIC_APP_READS.fetch_add(1, Ordering::Relaxed) + 1;
        let elapsed_ms = started.elapsed().as_millis();
        match read {
            Ok(music) if !music.tracks.is_empty() => {
                tracing::info!(elapsed_ms, reads, tracks = music.tracks.len(), "read the Music library through the iTunesLibrary framework");
                return Some(music.into_collection());
            }
            Ok(_) => tracing::info!(elapsed_ms, reads, "the Music library the iTunesLibrary framework gave has no tracks"),
            Err(error) => tracing::warn!(%error, elapsed_ms, reads, "reading the Music library through the iTunesLibrary framework"),
        }
    }
    None
}

/// The collection an iTunes import names: for a [`MUSIC_APP_SOURCE`] the
/// Music library its tree was made from, kept when it was read; otherwise the
/// `Library.xml` at `path`, read again.
fn itunes_collection_at(path: &str) -> AppResult<Arc<rbl_db::xml::XmlLibrary>> {
    if path.starts_with(MUSIC_APP_SOURCE) {
        let kept = MUSIC_SNAPSHOTS.lock().get(path);
        // On one line, so `pnpm locales` finds the message to translate.
        return kept.ok_or_else(|| AppError::new(ErrorKind::NotFound, "These playlists are from an earlier read of the Music library. Close Sync Manager and open it again, then tick them again."));
    }
    let text = read_collection_text(path)?;
    rbl_db::itunes::parse(&text)
        .map(Arc::new)
        .ok_or_else(|| AppError::new(ErrorKind::Malformed, "That is not an iTunes or Music library file."))
}

/// The iTunes / Music library at its usual place, for the Sync Manager's iTunes
/// column: on macOS the Music app's own library through the iTunesLibrary
/// framework, else (or when that is denied or empty) a `Library.xml` at the
/// places Music and iTunes kept a shared one. Music on recent macOS versions
/// no longer keeps one — File › Library › Export Library… writes a one-off
/// copy — so `None` lets the column offer a file picker instead.
#[tauri::command]
pub async fn itunes_default_library() -> AppResult<Option<ItunesLibraryDto>> {
    blocking("itunes_default_library", move || {
        if let Some(library) = music_app_collection() {
            let tree = itunes_tree_dto(&library);
            return Ok(Some(ItunesLibraryDto { path: remember_music_library(library), tree }));
        }
        let Some(music) = dirs::audio_dir() else { return Ok(None) };
        for path in rbl_db::itunes::candidate_library_paths(&music) {
            let Ok(text) = std::fs::read_to_string(&path) else { continue };
            if let Some(library) = rbl_db::itunes::parse(&text) {
                return Ok(Some(ItunesLibraryDto {
                    path: path.to_string_lossy().into_owned(),
                    tree: itunes_tree_dto(&library),
                }));
            }
        }
        Ok(None)
    })
    .await
}

/// The iTunes / Music library at a file the DJ chose, for the iTunes column.
#[tauri::command]
pub async fn itunes_library_at(path: String) -> AppResult<ItunesLibraryDto> {
    blocking("itunes_library_at", move || {
        let text = read_collection_text(&path)?;
        let library = rbl_db::itunes::parse(&text)
            .ok_or_else(|| AppError::new(ErrorKind::Malformed, "That is not an iTunes or Music library file."))?;
        Ok(ItunesLibraryDto { path, tree: itunes_tree_dto(&library) })
    })
    .await
}

/// Imports the ticked iTunes playlists — `itunes:<index>` ids from the tree
/// [`itunes_library_at`] or [`itunes_default_library`] returned — into the
/// library: their tracks, the folders above them, and each track's rating and
/// comment, through the same importer a whole file goes through. `path` is
/// the one that tree came with: a `Library.xml`, read again, or a
/// [`MUSIC_APP_SOURCE`] for the library read through the framework, which is
/// not read again: the playlists come from the library the tree was made of.
#[tauri::command]
pub async fn import_itunes_selected<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    path: String,
    ids: Vec<String>,
    replace: Option<bool>,
) -> AppResult<XmlImportReportDto> {
    let keep: std::collections::BTreeSet<usize> =
        ids.iter().filter_map(|id| id.strip_prefix("itunes:").and_then(|n| n.parse().ok())).collect();
    if keep.is_empty() {
        return Err(AppError::new(ErrorKind::Malformed, "Select at least one iTunes playlist to import."));
    }
    import_collection(app, state, path, "import_itunes_selected", replace.unwrap_or(false), move |path| {
        let full = itunes_collection_at(path)?;
        Ok(rbl_db::xml::subset(&full, &keep))
    })
    .await
}

/// The Edit menu's name for an XML or iTunes import's Replace existing:
/// "Undo Replace Playlist Contents". It names only what Undo reverses, the
/// replaced playlists' members, not the tracks the import added.
const REPLACE_PLAYLIST_CONTENTS: &str = "Replace Playlist Contents";

/// A collection file's text, for an import or the iTunes column.
fn read_collection_text(path: &str) -> AppResult<String> {
    std::fs::read_to_string(path)
        .map_err(|e| AppError::new(ErrorKind::NotFound, "That file could not be read.").with_detail(e.to_string()))
}

/// Reads the collection `path` names with `load` and imports what it holds.
///
/// A folder or playlist the file holds that already stands in the library
/// under the same parent with the same name is replaced, as rekordbox does
/// (issue #152) — but only with `replace`. Without it, and when there is one,
/// nothing is written and the report's `same_named` lists them, so the caller
/// can ask rekordbox's question and import again with `replace` on OK.
async fn import_collection<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    path: String,
    name: &'static str,
    replace: bool,
    load: impl FnOnce(&str) -> AppResult<rbl_db::xml::XmlLibrary> + Send + 'static,
) -> AppResult<XmlImportReportDto> {
    let state_for_reload = Arc::clone(&state);
    let writing = Arc::clone(&state);
    let progress_app = app.clone();
    let (report, changed_playlists) = blocking(name, move || {
        let document = load(&path)?;
        let mut on_progress = |done: usize, total: usize| {
            let _ = tauri::Emitter::emit(
                &progress_app,
                "import:progress",
                ExportProgressDto {
                    path: path.clone(),
                    state: "writing",
                    done: u32::try_from(done).unwrap_or(u32::MAX),
                    total: u32::try_from(total).unwrap_or(u32::MAX),
                    title: String::new(),
                    ..Default::default()
                },
            );
        };
        // Looked for under the same edit gate as the import, so nothing can
        // make a same-named list between the question and the write.
        let _gate = writing.edit_gate.lock();
        let outcome = writing
            .write(|writer| {
                if !replace {
                    let same_named = rbl_db::xml::same_named_lists(writer.library(), &document)?;
                    if !same_named.is_empty() {
                        return Ok(Err(same_named));
                    }
                }
                on_progress(0, document.tracks.len());
                rbl_db::xml::import(writer, &document, &mut on_progress).map(Ok)
            })
            .map_err(write_error)?;
        let mut report = match outcome {
            Ok(report) => report,
            Err(same_named) => {
                return Ok((XmlImportReportDto {
                    imported: 0,
                    existing: 0,
                    skipped: Vec::new(),
                    playlists: 0,
                    cues: 0,
                    tracks: Vec::new(),
                    same_named,
                }, false));
            }
        };
        // A replaced playlist may have changed without a list or track being
        // made: that, too, needs a reload.
        let changed_playlists = report.playlist_tracks > 0 || report.playlists_replaced > 0;
        let replacements = std::mem::take(&mut report.replacements);
        if !replacements.is_empty() {
            // Replace existing is one step of history (#501): Undo puts back
            // every replaced playlist's members and order, Redo the file's.
            // The tracks and lists the import added stay. Recording it also
            // ends the redo branch; older entries stay, each checking its
            // own rows when it runs (#506).
            writing.edit_history.lock().record(
                LibraryEdit::ReplacePlaylistContents(replacements),
                REPLACE_PLAYLIST_CONTENTS,
            );
        } else if report.imported > 0 || report.playlists > 0 || changed_playlists {
            wrote_outside_history(&writing, false);
        }
        Ok((XmlImportReportDto {
            imported: u32::try_from(report.imported).unwrap_or(u32::MAX),
            existing: u32::try_from(report.existing).unwrap_or(u32::MAX),
            skipped: report.skipped,
            playlists: u32::try_from(report.playlists).unwrap_or(u32::MAX),
            cues: u32::try_from(report.cues).unwrap_or(u32::MAX),
            tracks: report.tracks.into_iter().map(|(id, title)| crate::dto::ImportedTrackDto { id, title }).collect(),
            same_named: Vec::new(),
        }, changed_playlists))
    })
    .await?;
    if report.imported > 0 || report.playlists > 0 || changed_playlists {
        reload(app.clone(), Arc::clone(&state_for_reload)).await?;
        announce_history(&app, &state_for_reload);
    }
    Ok(report)
}

/// Export Loop As WAV: the loop's stretch of the track, `in_ms` to
/// `out_ms`, as a 16-bit WAV at `path`. Resolves to the frames written.
#[tauri::command]
pub async fn export_loop_wav(
    state: State<'_, Arc<AppState>>,
    track: String,
    in_ms: f64,
    out_ms: f64,
    path: String,
) -> AppResult<u64> {
    let library = state.library()?;
    let state = Arc::clone(&state);
    blocking("export_loop_wav", move || {
        let Some(source) = library.current_audio_path_of(&track) else {
            return Err(AppError::new(ErrorKind::NotFound, "That track has no file to read."));
        };
        let source = crate::device_library::openable(&state, &track, source);
        rbl_audio::write_range_wav(&source, in_ms / 1000.0, out_ms / 1000.0, std::path::Path::new(&path))
            .map_err(|e| AppError::new(ErrorKind::Malformed, format!("The loop could not be written: {e}")))
    })
    .await
}

/// Export a playlist to a file: `m3u8`, which any player reads, or the
/// tab-separated `txt` rekordbox writes. An intelligent playlist is what
/// its rule admits now. Resolves to how many tracks were written.
#[tauri::command]
pub async fn export_playlist_file(
    state: State<'_, Arc<AppState>>,
    playlist: String,
    path: String,
    format: String,
    kind: Option<String>,
) -> AppResult<u32> {
    let library = state.library()?;
    blocking("export_playlist_file", move || {
        let playlists = library.playlists();
        // The list the browser shows for the node: the Playlists heading
        // lists the collection, a folder what is under it.
        let source = if kind.as_deref() == Some("collection") {
            rbl_index::TrackSource::Collection
        } else {
            let Some(index) = playlist.parse::<u64>().ok().and_then(|numeric| playlists.index_of(numeric)) else {
                return Err(AppError::new(ErrorKind::NotFound, "That playlist is not in the library."));
            };
            if playlists.is_folder(index) {
                rbl_index::TrackSource::PlaylistFolder(index)
            } else if playlists.is_smart(index) {
                rbl_index::TrackSource::SmartPlaylist(index)
            } else {
                rbl_index::TrackSource::Playlist(index)
            }
        };
        let rows = library.source_rows_unlocked(&playlists, &source);
        drop(playlists);
        // M3U8 writes nothing for zero rows; TXT still writes its header.
        if rows.is_empty() && format != "txt" {
            return Ok(0);
        }
        let text = match format.as_str() {
            "txt" => playlist_txt(&library, &rows),
            _ => playlist_m3u8(&library, &rows),
        };
        std::fs::write(&path, text).map_err(|e| {
            AppError::new(ErrorKind::Internal, "The playlist file could not be written.").with_detail(e.to_string())
        })?;
        Ok(u32::try_from(rows.len()).unwrap_or(u32::MAX))
    })
    .await
}

/// An extended M3U: a line of length and title, then the file, per track.
fn playlist_m3u8(library: &rbl_index::Library, rows: &[u32]) -> String {
    use std::fmt::Write as _;
    let mut out = String::from("#EXTM3U\n");
    for &row in rows {
        let i = row as usize;
        let artist = library.artist_name(row);
        let title = library.title.get(i);
        let name = if artist.is_empty() { title.to_owned() } else { format!("{artist} - {title}") };
        let _ = writeln!(out, "#EXTINF:{},{name}\n{}", library.length_sec.get(i).copied().unwrap_or(0), library.folder_path.get(i));
    }
    out
}

/// rekordbox's tab-separated listing: a header, then one line per track in
/// the playlist's order, times as `m:ss`.
fn playlist_txt(library: &rbl_index::Library, rows: &[u32]) -> String {
    use std::fmt::Write as _;
    let mut out = String::from("#\tTrack Title\tArtist\tAlbum\tGenre\tBPM\tRating\tTime\tKey\tDate Added\n");
    let clean = |text: &str| text.replace(['\t', '\n', '\r'], " ");
    for (n, &row) in rows.iter().enumerate() {
        let i = row as usize;
        let secs = library.length_sec.get(i).copied().unwrap_or(0);
        let bpm = f64::from(library.bpm_x100.get(i).copied().unwrap_or(0)) / 100.0;
        let _ = writeln!(
            out,
            "{}\t{}\t{}\t{}\t{}\t{bpm:.2}\t{}\t{}:{:02}\t{}\t{}",
            n + 1,
            clean(library.title.get(i)),
            clean(library.artist_name(row)),
            clean(library.album_name(row)),
            clean(library.genre_name(row)),
            library.rating.get(i).copied().unwrap_or(0),
            secs / 60,
            secs % 60,
            clean(library.key_name(row)),
            clean(library.date_added.get(i)),
        );
    }
    out
}

/// Writes the collection as rekordbox's XML to `path`; resolves to how many
/// tracks it holds.
#[tauri::command]
pub async fn export_xml(state: State<'_, Arc<AppState>>, path: String) -> AppResult<u32> {
    let snapshot = state.xml_export_snapshot()?;
    let state = Arc::clone(&state);
    blocking("export_xml", move || {
        let keys = state.xml_export_keys(&snapshot).map_err(write_error)?;
        let library = snapshot.library;
        let text = rbl_index::xml_export::export_xml_with_keys(&library, &keys);
        std::fs::write(&path, text).map_err(|e| {
            AppError::new(ErrorKind::Internal, "The XML could not be written.").with_detail(e.to_string())
        })?;
        Ok(u32::try_from(library.len()).unwrap_or(u32::MAX))
    })
    .await
}

#[tauri::command]
pub async fn backup_sizes(state: State<'_, Arc<AppState>>, refresh: Option<bool>) -> AppResult<crate::backup_sizes::BackupSizes> {
    let state = Arc::clone(&state);
    blocking("backup_sizes", move || crate::backup_sizes::cached(&state, refresh.unwrap_or(false))).await
}

/// Open the configured folder, creating it if no backup has been taken yet.
#[tauri::command]
pub async fn open_backup_directory<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
) -> AppResult<()> {
    let path = state.backup_destination();
    blocking("open_backup_directory", move || {
        // `internal` logs its argument and the webview shows it after the
        // generic sentence, so the folder and the cause go in that one string.
        // A later `with_detail` would replace the explanation with the bare
        // error, leaving the log without the cause and the alert without the
        // explanation.
        crate::durable::create_dir_all(&path).map_err(|e| {
            AppError::internal(format!("The backup folder {} could not be created: {e}", path.display()))
        })?;
        app.opener().open_path(path.to_string_lossy().into_owned(), None::<&str>).map_err(|e| {
            AppError::internal(format!("The backup folder {} could not be opened: {e}", path.display()))
        })
    }).await
}

/// The configured destination, whether or not any backups exist yet.
#[tauri::command]
#[allow(clippy::needless_pass_by_value, reason = "Tauri's State extractor is injected by value")]
pub fn backup_directory(state: State<'_, Arc<AppState>>) -> String {
    state.backup_destination().to_string_lossy().into_owned()
}

#[tauri::command]
#[allow(clippy::needless_pass_by_value, reason = "Tauri's State extractor is injected by value")]
pub fn backup_progress(state: State<'_, Arc<AppState>>) -> crate::backups::BackupProgress {
    state.backup_progress.lock().clone()
}

#[tauri::command]
#[allow(clippy::needless_pass_by_value, reason = "Tauri's State extractor is injected by value")]
pub fn cancel_backup(state: State<'_, Arc<AppState>>) {
    crate::backups::cancel(&state);
}

#[tauri::command]
#[allow(clippy::needless_pass_by_value, reason = "Tauri's State extractor is injected by value")]
pub fn start_backup(state: State<'_, Arc<AppState>>) -> AppResult<()> {
    crate::backups::start(Arc::clone(&state))
}

/// Explicit backups, newest first.
#[tauri::command]
pub async fn list_backups(state: State<'_, Arc<AppState>>) -> AppResult<Vec<BackupDto>> {
    let state = Arc::clone(&state);
    blocking("list_backups", move || crate::backups::list(&state)).await
}

#[tauri::command]
pub async fn back_up_library(state: State<'_, Arc<AppState>>) -> AppResult<String> {
    let state = Arc::clone(&state);
    blocking("back_up_library", move || crate::backups::create(&state)).await
}

#[tauri::command]
pub async fn delete_backup(state: State<'_, Arc<AppState>>, path: String) -> AppResult<()> {
    let state = Arc::clone(&state);
    blocking("delete_backup", move || crate::backups::delete(&state, std::path::Path::new(&path))).await
}

#[tauri::command]
pub async fn set_backup_directory(state: State<'_, Arc<AppState>>, directory: String) -> AppResult<String> {
    let state = Arc::clone(&state);
    blocking("set_backup_directory", move || state.set_backup_destination(std::path::Path::new(&directory))).await
}

/// A play: the track goes on today's history session and its play count
/// goes up. What the player asks for after a minute of a track.
#[tauri::command]
pub async fn record_play<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    track: String,
) -> AppResult<u32> {
    let marked = Arc::clone(&state);
    let emitter = app.clone();
    let id = track.clone();
    let generation = edit(app, state, "record_play", Touched::Histories(vec![track.clone()]), move |w| w.record_play(&track).map(|_| ())).await?;
    // The track list colours it from now on, as PERFORMANCE mode colours a
    // track it adds to history (#540).
    if marked.mark_deck_played(&id) {
        let _ = tauri::Emitter::emit(&emitter, crate::link::PLAYED_CHANGED, ());
    }
    Ok(generation)
}

/// Match the visible window to confirmed deck owners using indexed audio
/// paths. No database/file IO, transport polling or collection scan.
#[tauri::command]
#[allow(clippy::needless_pass_by_value, reason = "Tauri injects State by value")]
pub fn loaded_rows(state: State<'_, Arc<AppState>>, player: State<'_, Arc<crate::player::Player>>, rows: Vec<String>, tracks: Vec<(String, u64)>) -> AppResult<Vec<String>> {
    if rows.len() > MAX_ROWS as usize || tracks.len() > 2 {
        return Err(AppError::new(ErrorKind::Malformed, "Too many loaded-track candidates."));
    }
    let Some(engine) = player.opened() else { return Ok(Vec::new()) };
    // Same ordering as the handoff: observe the receipt after its clock
    // has been handed the corresponding request.
    let sources = player.loaded_sources.lock();
    let snapshot = engine.snapshot();
    let paths: Vec<_> = [(rbl_deck::Deck::A, snapshot.a), (rbl_deck::Deck::B, snapshot.b)].into_iter()
        .filter_map(|(deck, current)| sources.get(&deck).filter(|(request, id, _)|
            current.loaded && current.load_id == *request && tracks.iter().any(|(owner, expected)| owner == id && expected == request)).map(|(_, id, path)| (id, path))).collect();
    let library = state.library()?;
    // A device file ID keeps the DB spelling even when opening resolved its
    // case on the stick. Its exact captured alias remains bound to this load;
    // numeric library IDs must still match their current audio path.
    Ok(rows.into_iter().filter(|id| library.audio_path_of(id).is_some_and(|path|
        !path.is_empty() && paths.iter().any(|(source, loaded)|
            std::path::Path::new(path) == loaded.as_path() || (id.starts_with("file:") && id == *source)))).collect())
}

/// The tracks the track list colours as played, by id (#540).
#[tauri::command]
#[allow(clippy::needless_pass_by_value, reason = "Tauri's State extractor is injected by value")]
pub fn played_tracks(state: State<'_, Arc<AppState>>) -> Vec<String> {
    state.played_tracks()
}

/// Preferences › View › Browse › Coloring of played tracks (LINK EXPORT).
#[tauri::command]
#[allow(clippy::needless_pass_by_value, reason = "Tauri's State extractor and AppHandle are injected by value")]
pub fn reset_played_tracks<R: tauri::Runtime>(app: tauri::AppHandle<R>, state: State<'_, Arc<AppState>>) -> AppResult<()> {
    let result = state.reset_link_played();
    let _ = tauri::Emitter::emit(&app, crate::link::PLAYED_CHANGED, ());
    result
}

#[tauri::command]
#[allow(clippy::needless_pass_by_value, reason = "Tauri's State extractor and AppHandle are injected by value")]
pub fn set_reset_link_colors_on_exit<R: tauri::Runtime>(
    app: tauri::AppHandle<R>, state: State<'_, Arc<AppState>>, reset: bool,
) -> AppResult<()> {
    state.set_reset_link_colors_on_exit(reset)?;
    let _ = tauri::Emitter::emit(&app, crate::link::PLAYED_CHANGED, ());
    Ok(())
}

/// Remove from History: the tracks' plays leave the session.
#[tauri::command]
pub async fn remove_from_history<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    history: String,
    tracks: Vec<String>,
) -> AppResult<u32> {
    recorded_list_removal(app, state, "remove_from_history", Touched::Histories(Vec::new()), "Remove from History", move |w| {
        w.remove_from_history_with_undo(&history, &tracks)
    })
    .await
}

/// Opens a web address in the person's browser: the About pane's links.
/// Only `https://`, so nothing in the webview can hand the OS a file or a
/// scheme of its own.
#[tauri::command]
pub async fn open_url<R: tauri::Runtime>(app: tauri::AppHandle<R>, url: String) -> AppResult<()> {
    if !url.starts_with("https://") {
        return Err(AppError::new(ErrorKind::Malformed, "Only an https address can be opened."));
    }
    app.opener().open_url(&url, None::<&str>).map_err(|e| {
        AppError::new(ErrorKind::Internal, "That address could not be opened.").with_detail(e.to_string())
    })
}

/// Reset DJ Play Count: the tracks' counts go back to zero.
#[tauri::command]
pub async fn reset_play_count<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    tracks: Vec<String>,
) -> AppResult<EditHistoryDto> {
    recorded_edit(app, state, "reset_play_count", Touched::Metadata(tracks.clone()), "Track Edit", move |w| {
        let mut edits = Vec::with_capacity(tracks.len());
        for track in &tracks {
            let (_, edit) = w.set_field_with_undo(track, rbl_db::write::TrackField::PlayCount, "0")?;
            if !edit.is_empty() { edits.push(edit); }
        }
        Ok(LibraryEdit::Track(edits))
    })
    .await
}

/// Remove from Collection: the tracks leave the library and every playlist
/// they were in. The files stay where they are, as rekordbox leaves them.
#[tauri::command]
pub async fn remove_from_collection<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    tracks: Vec<String>,
) -> AppResult<u32> {
    permanent_edit(app, state, "remove_from_collection", Touched::Tracks, move |w| {
        w.delete_tracks(&tracks).map(|_| ())
    })
    .await
}

/// A drag into a new order, or Renumber Track Order: one Undo (#499).
#[tauri::command]
pub async fn reorder_playlist<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    playlist: String,
    tracks: Vec<String>,
) -> AppResult<u32> {
    recorded_edit(app, state, "reorder_playlist", Touched::Playlists, "Reorder Playlist", move |w| {
        w.reorder_with_undo(&playlist, &tracks).map(|(_, edit)| LibraryEdit::ReorderPlaylist(edit))
    })
    .await
    .map(|dto| dto.generation)
}

/// Runs one track edit on each of `tracks` and keeps them as one step of
/// history, so an edit made with several tracks selected undoes in one go.
///
/// rekordbox's information panel writes a multiple selection the same way:
/// `TrackInfoConcreteMediator::updateDB` takes the whole selected array and
/// sets the one value on each (7.2.11, static analysis).
///
/// Each track is its own transaction, so a failure partway through would
/// leave the tracks before it changed with nothing in the history to take
/// them back. The steps already written are undone, last first, before the
/// error is returned: the edit lands on every track or on none. Ids that
/// are no longer in the library are passed over first; the list keeps a
/// selection's ids after the tracks behind them are removed.
pub(crate) fn each_track<F>(
    w: &mut rbl_db::write::Writer,
    tracks: &[String],
    mut edit: F,
) -> Result<LibraryEdit, rbl_db::DbError>
where
    F: FnMut(&mut rbl_db::write::Writer, &str) -> Result<(rbl_db::write::Changed, rbl_db::write::TrackEdit), rbl_db::DbError>,
{
    let mut edits = Vec::with_capacity(tracks.len());
    for track in tracks {
        let step = match w.has_track(track) {
            Ok(false) => continue,
            Ok(true) => edit(w, track),
            Err(error) => Err(error),
        };
        match step {
            Ok((_, edit)) => {
                if !edit.is_empty() {
                    edits.push(edit);
                }
            }
            Err(error) => return Err(roll_back(w, &edits, error)),
        }
    }
    Ok(LibraryEdit::Track(edits))
}

/// Undoes `applied`, last first, after `error` stopped [`each_track`].
/// Returns the error to report: `error` itself, or one that also says how
/// many tracks could not be put back.
pub(crate) fn roll_back(
    w: &mut rbl_db::write::Writer,
    applied: &[rbl_db::write::TrackEdit],
    error: rbl_db::DbError,
) -> rbl_db::DbError {
    let mut stranded = 0usize;
    for step in applied.iter().rev() {
        if let Err(undo) = w.undo_track_edit(step) {
            tracing::error!(error = %undo, "could not undo a track edit after a failed multi-track edit");
            stranded += 1;
        }
    }
    if stranded == 0 {
        return error;
    }
    // `Io` displays the message as it is, with no prefix of its own.
    rbl_db::DbError::Io(std::io::Error::other(format!(
        "{error}; {stranded} of {} already-edited tracks could not be changed back",
        applied.len()
    )))
}

/// Rates every track in `tracks`: one track from the list, or the whole
/// selection from the information panel.
#[tauri::command]
pub async fn set_track_rating<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    tracks: Vec<String>,
    stars: u8,
) -> AppResult<EditHistoryDto> {
    recorded_edit(app, state, "set_track_rating", Touched::Metadata(tracks.clone()), "Track Edit", move |w| {
        each_track(w, &tracks, |w, track| w.set_rating_with_undo(track, stars))
    }).await
}

#[tauri::command]
pub async fn set_track_comment<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    tracks: Vec<String>,
    comment: String,
) -> AppResult<EditHistoryDto> {
    recorded_edit(app, state, "set_track_comment", Touched::Metadata(tracks.clone()), "Track Edit", move |w| {
        each_track(w, &tracks, |w, track| w.set_comment_with_undo(track, &comment))
    }).await
}

#[tauri::command]
pub async fn set_track_color<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    tracks: Vec<String>,
    color: Option<String>,
) -> AppResult<EditHistoryDto> {
    recorded_edit(app, state, "set_track_color", Touched::Metadata(tracks.clone()), "Track Edit", move |w| {
        each_track(w, &tracks, |w, track| w.set_color_with_undo(track, color.as_deref()))
    }).await
}

/// The BPMs and keys the track filter bar can offer for a list.
///
/// Counted over the source and query alone — never over the filter's own
/// result, or a picked value would hide the others. One pass over the rows
/// in Rust; the frontend never scans a row array for this.
#[tauri::command]
pub async fn filter_values(
    state: State<'_, Arc<AppState>>,
    spec: ViewSpecDto,
) -> AppResult<FilterValuesDto> {
    let library = state.library()?;
    let parsed = spec_from_wire(&library, &spec);
    blocking("filter_values", move || {
        let values = library.filter_values_scoped(&parsed, spec.search_field);
        Ok(FilterValuesDto {
            bpms: values
                .bpms
                .into_iter()
                .map(|c| CountedDto { value: c.value, count: c.count })
                .collect(),
            keys: values
                .keys
                .into_iter()
                .map(|c| CountedDto { value: c.value, count: c.count })
                .collect(),
            tags: values
                .tags
                .into_iter()
                .map(|c| TagCategoryDto { name: c.name, tags: c.tags })
                .collect(),
        })
    })
    .await
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
#[allow(clippy::panic, reason = "fixture pattern failures identify the missing result")]
mod tests {
    use super::{device_dtos, expand_import_paths, read_analysis};

    #[test]
    fn duplicate_export_is_busy_without_replacing_or_reporting_the_active_job() {
        let root = tempfile::tempdir().unwrap();
        let destination = root.path();
        let app = tauri::test::mock_app();
        let first = super::reserve_export(app.handle(), destination, None).unwrap();
        let events = sentry::test::with_captured_events(|| {
            let Err(refused) = super::reserve_export(app.handle(), destination, None) else {
                panic!("the duplicate reservation was accepted");
            };
            assert_eq!(refused.kind, crate::error::ErrorKind::Busy);
            assert_eq!(refused.full_message(), "An export to this device is already running.");
        });
        assert!(events.is_empty(), "contention must not be reported as an internal error");
        let active = super::export_progress();
        let job = active.iter().find(|j| j.path == first.path).unwrap();
        assert_eq!(job.job_id, first.id);
        assert_eq!(job.state, "preparing");
        assert!(std::sync::Arc::ptr_eq(&super::EXPORT_CANCEL.lock().unwrap()[&first.path], &first.cancel));
        drop(first);
        let next = super::reserve_export(app.handle(), destination, None).unwrap();
        assert_ne!(next.id, job.job_id);
    }

    #[test]
    fn eject_only_treats_the_verified_missing_mount_as_expected() {
        use rbl_devices::eject::{eject_checked, EjectError};
        let directory = tempfile::tempdir().unwrap();
        let events = sentry::test::with_captured_events(|| {
            // This is a directory on the host volume, never an ejectable mount.
            let failure = eject_checked(directory.path(), Some("another volume")).unwrap_err();
            let refused = super::eject_command_error(failure);
            assert_eq!(refused.kind, crate::error::ErrorKind::NotFound);
            assert_eq!(refused.message, "The USB volume is no longer connected.");
            assert!(directory.path().is_dir());
            // A missing OS helper has the same io::ErrorKind but is not a stale mount.
            let helper_error = std::process::Command::new(directory.path().join("missing-helper")).output().unwrap_err();
            assert_eq!(helper_error.kind(), std::io::ErrorKind::NotFound);
            let error = super::eject_command_error(EjectError::System(helper_error));
            assert_eq!(error.kind, crate::error::ErrorKind::Internal);
            let error = super::eject_command_error(EjectError::System(std::io::Error::other("private helper refusal")));
            assert_eq!(error.detail.as_deref(), Some("private helper refusal"));
            assert_eq!(error.kind, crate::error::ErrorKind::Internal);
        });
        assert_eq!(events.len(), 2);
        for event in events {
            assert_eq!(event.message.as_deref(), Some("internal backend error"));
            assert!(!serde_json::to_string(&event).unwrap().contains("private helper refusal"));
        }
    }

    #[test]
    fn music_snapshots_name_each_read_and_let_the_oldest_go() {
        let library = |name: &str| rbl_db::xml::XmlLibrary {
            tracks: Vec::new(),
            nodes: vec![rbl_db::xml::XmlNode { name: name.to_owned(), folder: false, depth: 0, track_ids: Vec::new() }],
        };
        let mut snapshots = super::MusicSnapshots::new();
        let sources: Vec<String> =
            (0..=super::KEPT_MUSIC_SNAPSHOTS).map(|n| snapshots.keep(library(&format!("Read {n}")))).collect();
        assert_eq!(sources[0], "music-app:library#1");
        assert!(snapshots.get(&sources[0]).is_none(), "the oldest read goes once more are kept");
        for (n, source) in sources.iter().enumerate().skip(1) {
            assert_eq!(snapshots.get(source).unwrap().nodes[0].name, format!("Read {n}"));
        }
        assert!(snapshots.get("music-app:library").is_none(), "a source without a read names none");
    }

    #[test]
    fn sync_destination_keeps_the_identity_verified_during_discovery() {
        let root = tempfile::tempdir().unwrap();
        let replaced = root.path().join("replaced");
        let stable = root.path().join("stable");
        let unlisted = root.path().join("unlisted");
        for path in [&replaced, &stable, &unlisted] {
            std::fs::create_dir(path).unwrap();
        }
        let selected = [&replaced, &stable, &unlisted].map(|path| path.to_string_lossy().into_owned());
        let captured = super::capture_sync_destinations(&selected, || {
            std::fs::rename(&replaced, root.path().join("disconnected")).unwrap();
            std::fs::create_dir(&replaced).unwrap();
            [replaced, stable.clone()].into_iter().collect()
        });
        let [changed, verified, missing] = captured.as_slice() else { panic!("one result per destination"); };
        let Err(changed) = changed else { panic!("reused mount must be refused"); };
        assert!(changed.message.contains("The destination changed"));
        verified.as_ref().unwrap().check(&stable).unwrap();
        let Err(missing) = missing else { panic!("unlisted mount must be refused"); };
        assert!(missing.message.contains("not a connected external drive"));
    }

    #[test]
    fn uncoloured_hot_cues_take_the_hot_cue_color_of_the_export() {
        // rekordbox 7.3 in CDJ wrote an uncoloured A and B green to a stick,
        // and a CDJ-3000 drew them green; in COLORFUL B is blue.
        let share = tempfile::tempdir().unwrap();
        let mut library = rbl_index::Library::default();
        library.ids.push(1);
        library.title.push("Cued");
        library.folder_path.push("/music/cued.mp3");
        let extra = rbl_db::export_info::TrackExtras {
            cues: vec![
                rbl_anlz::cues::ExportCue { kind: 2, time_ms: 1_000, ..Default::default() },
                rbl_anlz::cues::ExportCue { kind: 3, time_ms: 2_000, color_code: 42, ..Default::default() },
            ],
            ..Default::default()
        };
        let colours = |colour| {
            super::source_track(&library, share.path(), 0, &extra, colour).cues.unwrap().iter().map(|cue| cue.default_colour).collect::<Vec<_>>()
        };
        assert_eq!(colours(rbl_anlz::cues::HotCueColourType::Cdj), [Some(22), None]);
        assert_eq!(colours(rbl_anlz::cues::HotCueColourType::Colorful), [None, None]);
    }

    #[test]
    fn the_window_hot_cue_color_wins_over_rekordbox() {
        let state = crate::state::AppState::new();
        state.set_hot_cue_colour(rbl_anlz::cues::HotCueColourType::Cold2);
        assert_eq!(state.hot_cue_colour(), rbl_anlz::cues::HotCueColourType::Cold2);
    }

    #[test]
    fn usb_export_excludes_only_spotify_remote_artwork() {
        const SPOTIFY: &str = "spotify:track:6rqhFgbbKwnb9MLmUQDhG6";
        const REMOTE: &str = "https://i.scdn.co/image/ab67616d0000b2730123456789abcdef01234567";
        let share = tempfile::tempdir().unwrap();
        let destination = tempfile::tempdir().unwrap();
        let local_audio = share.path().join("local.mp3");
        std::fs::write(&local_audio, [7_u8; 128]).unwrap();
        let mut library = rbl_index::Library::default();
        library.ids.extend([1, 2]);
        library.title.push("Spotify");
        library.title.push("Local");
        library.folder_path.push(SPOTIFY);
        library.folder_path.push(&local_audio.to_string_lossy());
        library.artwork_path.push(REMOTE);

        let streaming = super::source_track(&library, share.path(), 0, &rbl_db::export_info::TrackExtras::default(), rbl_anlz::cues::HotCueColourType::default());
        assert_eq!(streaming.source_path, std::path::Path::new(SPOTIFY));
        assert_eq!(streaming.artwork, None);
        let inputs = rbl_export::incremental::inputs(std::slice::from_ref(&streaming)).unwrap();
        assert_eq!(inputs.get(SPOTIFY), Some(&None));
        assert_eq!(inputs.len(), 1);
        let local = super::source_track(&library, share.path(), 1, &rbl_db::export_info::TrackExtras::default(), rbl_anlz::cues::HotCueColourType::default());
        let playlist = rbl_export::SourcePlaylist {
            id: 1,
            name: "Set".into(),
            track_indices: vec![0, 1],
            ..Default::default()
        };
        let report = rbl_export::export_with_options(
            destination.path(),
            &[streaming, local],
            &[playlist],
            &[],
            &rbl_export::ExportOptions::default(),
            &mut |_| {},
        ).unwrap();
        assert!(report.verified && report.failed.is_empty());
        assert_eq!(report.skipped, ["Spotify"]);
        let verification = rbl_export::verify(destination.path()).unwrap();
        assert_eq!((verification.tracks, verification.playlist_entries), (1, 1));

        for (row, image, expected) in [
            (0, REMOTE, None),
            (0, "https://image-cdn-ak.spotifycdn.com/image/cover", None),
            (0, "/PIONEER/Artwork/cover.jpg", Some("PIONEER/Artwork/cover.jpg")),
            (0, "https://i.scdn.co.example/image/cover", Some("https://i.scdn.co.example/image/cover")),
            (0, "https://i.scdn.co/image/", Some("https://i.scdn.co/image/")),
            (1, REMOTE, Some(REMOTE)),
        ] {
            let extra = rbl_db::export_info::TrackExtras {
                analysis: Some(rbl_db::export_info::AnalysisFacts {
                    artwork_path: image.into(),
                    ..Default::default()
                }),
                ..Default::default()
            };
            let track = super::source_track(&library, share.path(), row, &extra, rbl_anlz::cues::HotCueColourType::default());
            assert_eq!(track.artwork, expected.map(|relative| share.path().join(relative)));
        }
    }

    #[test]
    fn missing_export_context_checks_each_selected_track_once_without_library_access() {
        use rbl_export::{SourcePlaylist, SourceTrack};
        let checked = std::cell::Cell::new(0);
        let selection = super::ExportSelection {
            tracks: vec![
                SourceTrack { id: 1, title: "Play".into(), source_path: "same.wav".into(), ..Default::default() },
                SourceTrack { id: 2, title: "Play".into(), source_path: "same.wav".into(), ..Default::default() },
                SourceTrack { id: 3, title: String::new(), source_path: "present.wav".into(), ..Default::default() },
            ],
            playlists: vec![
                SourcePlaylist { id: 7, name: "Folder".into(), folder: true, track_indices: vec![0], ..Default::default() },
                SourcePlaylist { id: 8, name: "Play".into(), parent_id: 7, track_indices: vec![0, 0, 2, usize::MAX], ..Default::default() },
                SourcePlaylist { id: 9, name: "Play".into(), track_indices: vec![0, 1], ..Default::default() },
            ],
            my_tags: Vec::new(), sync: rbl_export::SyncSource::default(), keep_unlisted: false, histories: Vec::new(), invalid_playlist_timestamps: std::collections::BTreeSet::new(), color_names: Vec::new(),
        };
        let files = super::missing_export_files(&selection, |path| {
            checked.set(checked.get() + 1);
            path == std::path::Path::new("present.wav")
        });
        assert_eq!(checked.get(), 3, "one existence check per unique export track, not playlist occurrence");
        assert_eq!(files.len(), 2, "identity is not inferred from shared title or audio path");
        assert_eq!((files[0].id.as_str(), files[1].id.as_str()), ("1", "2"));
        assert_eq!(files[0].playlists.iter().map(|p| (p.id.as_str(), p.path.as_str())).collect::<Vec<_>>(),
            [("8", "Folder / Play"), ("9", "Play")]);
        assert_eq!(files[1].playlists.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["9"]);
    }

    #[test]
    fn missing_export_context_bounds_malformed_folder_ancestry() {
        use rbl_export::{SourcePlaylist, SourceTrack};
        let selection = super::ExportSelection {
            tracks: vec![SourceTrack { id: 1, ..Default::default() }],
            playlists: vec![
                SourcePlaylist { id: 7, parent_id: 7, name: "Cycle".into(), folder: true, ..Default::default() },
                SourcePlaylist { id: 8, parent_id: 7, name: "Play".into(), track_indices: vec![0], ..Default::default() },
                SourcePlaylist { id: 9, parent_id: 99, name: "Other".into(), track_indices: vec![0], ..Default::default() },
            ],
            my_tags: Vec::new(), sync: rbl_export::SyncSource::default(), keep_unlisted: false, histories: Vec::new(), invalid_playlist_timestamps: std::collections::BTreeSet::new(), color_names: Vec::new(),
        };
        let files = super::missing_export_files(&selection, |_| false);
        assert_eq!(files[0].title, "Untitled track");
        assert_eq!(files[0].playlists.iter().map(|p| p.path.as_str()).collect::<Vec<_>>(), ["Cycle / Play", "Other"]);
    }

    fn volume(name: &str) -> rbl_devices::Device {
        rbl_devices::Device {
            name: name.into(),
            mount_point: std::path::PathBuf::from(name),
            total_bytes: 8,
            free_bytes: 4,
            file_system: "FAT32".into(),
            removable: true,
            volume_id: name.into(),
        }
    }

    /// #798: a stick an export is writing stays in the list, marked busy,
    /// and does not hide the other sticks.
    #[test]
    fn a_busy_stick_stays_listed_beside_the_others() {
        let listed = device_dtos(vec![volume("G"), volume("H")], |path| {
            if path.ends_with("G") {
                rbl_devices::Inspection::Busy
            } else {
                rbl_devices::Inspection::Empty
            }
        });
        assert_eq!(listed.len(), 2);
        assert!(listed[0].busy && listed[0].export.is_none());
        assert!(!listed[1].busy);
    }

    /// #803: a drive the OS lists but refuses this app is marked, not shown
    /// as an empty stick, and a sync to it says why instead of "Operation
    /// not permitted (os error 1)".
    #[test]
    fn a_refused_stick_stays_listed_and_is_marked_denied() {
        let listed = device_dtos(vec![volume("G"), volume("H")], |path| {
            if path.ends_with("G") { rbl_devices::Inspection::AccessDenied } else { rbl_devices::Inspection::Empty }
        });
        assert!(listed[0].access_denied && !listed[0].busy && listed[0].export.is_none());
        assert!(!listed[1].access_denied);
    }

    #[test]
    fn an_unreadable_stick_is_marked_unreadable_not_empty_or_denied() {
        let listed = device_dtos(vec![volume("G"), volume("H")], |path| {
            if path.ends_with("G") { rbl_devices::Inspection::Unreadable } else { rbl_devices::Inspection::Empty }
        });
        assert!(listed[0].unreadable && !listed[0].access_denied && !listed[0].busy && listed[0].export.is_none());
        assert!(!listed[1].unreadable);
    }

    #[cfg(unix)]
    #[test]
    fn a_sync_to_a_refused_drive_names_the_permission_not_a_missing_device() {
        use std::os::unix::fs::PermissionsExt;
        let stick = tempfile::tempdir().unwrap();
        std::fs::set_permissions(stick.path(), std::fs::Permissions::from_mode(0o000)).unwrap();
        let refused = std::fs::read_dir(stick.path()).is_err();
        let captured = super::capture_export_volume(stick.path());
        std::fs::set_permissions(stick.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        if !refused { return; } // running as root: nothing is refused
        let error = captured.err().expect("a refused drive is not captured");
        assert_eq!(error.message, rbl_devices::access_denied_message());
        assert!(!error.message.contains("no longer connected"));
    }

    /// A drive whose root this app is refused: `chmod 000` takes the same
    /// `PermissionDenied` path as a declined Removable Volumes permission.
    #[cfg(unix)]
    fn refused_root() -> Option<tempfile::TempDir> {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read_dir(root.path()).is_ok() {
            std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
            return None; // running as root: nothing is refused
        }
        Some(root)
    }

    #[cfg(unix)]
    fn restore(root: &tempfile::TempDir) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn a_permission_refusal_alone_does_not_blame_the_drive() {
        // EPERM on Unix; ERROR_ACCESS_DENIED on Windows. Keep the actual
        // local OS wording rather than asserting an English Unix message.
        let denied = std::io::Error::from_raw_os_error(if cfg!(windows) { 5 } else { 1 });
        assert_eq!(denied.kind(), std::io::ErrorKind::PermissionDenied);
        let original_message = denied.to_string();
        let error = super::sync_error(&rbl_export::ExportError::Io(denied));
        assert!(!error.message.contains("Removable Volumes"), "{}", error.message);
        assert_eq!(error.message, original_message);
    }

    #[test]
    fn an_unreadable_source_track_on_an_open_drive_keeps_its_own_diagnosis() {
        // The drive opens, so a PermissionDenied from the exporter came from
        // somewhere else (a source track the account cannot read).
        let stick = tempfile::tempdir().unwrap();
        let denied = std::io::Error::from_raw_os_error(1);
        let failure = rbl_export::ExportError::Io(denied);
        let error = super::sync_error_at(stick.path(), &failure);
        assert!(!error.message.contains("Removable Volumes"), "{}", error.message);
        assert_eq!(error.message, failure.to_string());
        assert_eq!(error.kind, crate::error::ErrorKind::Internal);
        // A drive that is simply gone is not "denied" either.
        let gone = stick.path().join("unplugged");
        assert!(!super::sync_error_at(&gone, &failure).message.contains("Removable Volumes"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_denied_write_to_a_refused_drive_points_at_the_removable_volumes_permission() {
        let Some(stick) = refused_root() else { return };
        let failure = rbl_export::ExportError::Io(std::io::Error::from_raw_os_error(1));
        let error = super::sync_error_at(stick.path(), &failure);
        let other = super::sync_error_at(stick.path(), &rbl_export::ExportError::Io(std::io::Error::other("bad sector")));
        restore(&stick);
        assert_eq!(error.message, rbl_devices::access_denied_message());
        assert!(error.message.contains("Removable Volumes"), "{}", error.message);
        assert_eq!(error.detail.as_deref(), Some("(Operation not permitted (os error 1))"));
        // Only a permission refusal is explained that way.
        assert!(!other.message.contains("Removable Volumes"), "{}", other.message);
    }

    #[cfg(unix)]
    #[test]
    fn an_estimate_reports_a_refused_drive_before_a_selection_conflict() {
        let Some(stick) = refused_root() else { return };
        let conflict: crate::AppResult<super::ExportSelection> = Err(crate::error::AppError::internal("a library row does not read"));
        let refused = super::estimate_stick_plan(&conflict, stick.path(), false, None, |_| panic!("a refused drive is not inspected"));
        restore(&stick);
        let (stage, error) = refused.err().unwrap();
        assert_eq!(stage, "stick");
        assert_eq!(error.to_string(), rbl_devices::access_denied_message());
        // On an open drive the selection failure is still the reported cause.
        let open = tempfile::tempdir().unwrap();
        let (step, error) = super::estimate_stick_plan(&conflict, open.path(), false, None, |_| unreachable!()).err().unwrap();
        assert_eq!(step, "selection");
        assert!(error.to_string().contains("a library row does not read"));
    }

    #[cfg(unix)]
    #[test]
    fn an_estimate_for_a_refused_drive_names_the_permission() {
        let Some(stick) = refused_root() else { return };
        let refused = super::refused_destination_error(stick.path());
        restore(&stick);
        let refused = refused.expect("a refused drive has an estimate error");
        assert_eq!(refused.to_string(), rbl_devices::access_denied_message());
        // An open drive, or one that is gone, has no refusal to report.
        assert!(super::refused_destination_error(stick.path()).is_none());
        assert!(super::refused_destination_error(&stick.path().join("unplugged")).is_none());
    }

    #[test]
    fn imported_dat_grid_correction_reaches_track_beats_and_metronome() {
        let dir = tempfile::tempdir().unwrap();
        let dat = dir.path().join("ANLZ0000.DAT");
        let beats = [
            rbl_anlz::Beat { time_ms: 250, beat_number: 1, tempo_x100: 12_000 },
            rbl_anlz::Beat { time_ms: 750, beat_number: 2, tempo_x100: 12_000 },
            rbl_anlz::Beat { time_ms: 1_150, beat_number: 3, tempo_x100: 15_000 },
        ];
        let raw = rbl_anlz::parse(&rbl_anlz::AnlzBuilder::new().beat_grid(&beats).finish()).unwrap();
        for (offset, times) in [(0, [250, 750, 1_150]), (125, [375, 875, 1_275]), (-100, [150, 650, 1_050])] {
            std::fs::write(&dat, raw.with_grid_offset(offset).unwrap()).unwrap();
            let parsed = super::read_beat_grid(&dat);
            assert_eq!(parsed, [(times[0], 1, 12_000), (times[1], 2, 12_000), (times[2], 3, 15_000)], "offset {offset}");
            let wire = super::encode_beat_grid(&parsed);
            assert_eq!(wire.len(), 3 * super::BEAT_BYTES);
            for (record, &(ms, number, tempo)) in wire.chunks_exact(super::BEAT_BYTES).zip(&parsed) {
                assert_eq!(record, [&ms.to_le_bytes()[..], &[number], &tempo.to_le_bytes()[..]].concat());
            }
            assert_eq!(super::metronome_beat_grid(&parsed), [(times[0], true), (times[1], false), (times[2], false)]);
        }
    }

    #[test]
    fn beats_that_run_back_on_themselves_are_drawn_once_and_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let dat = dir.path().join("ANLZ0000.DAT");
        let beats = [
            rbl_anlz::Beat { time_ms: 0, beat_number: 1, tempo_x100: 12_000 },
            rbl_anlz::Beat { time_ms: 500, beat_number: 2, tempo_x100: 12_000 },
            rbl_anlz::Beat { time_ms: 1_000, beat_number: 3, tempo_x100: 12_000 },
            rbl_anlz::Beat { time_ms: 500, beat_number: 2, tempo_x100: 12_000 },
            rbl_anlz::Beat { time_ms: 1_000, beat_number: 3, tempo_x100: 12_000 },
            rbl_anlz::Beat { time_ms: 1_500, beat_number: 4, tempo_x100: 12_000 },
        ];
        let raw = rbl_anlz::parse(&rbl_anlz::AnlzBuilder::new().beat_grid(&beats).finish()).unwrap();
        std::fs::write(&dat, raw.with_grid_offset(0).unwrap()).unwrap();
        assert_eq!(
            super::read_beat_grid(&dat),
            [(0, 1, 12_000), (500, 2, 12_000), (1_000, 3, 12_000), (1_500, 4, 12_000)],
        );
    }

    #[test]
    fn an_ordered_grid_is_left_as_it_was() {
        let grid = vec![(0, 1, 12_000), (500, 2, 12_000), (1_000, 3, 15_000)];
        assert_eq!(super::ordered_beats(grid.clone()), grid);
    }

    #[test]
    fn imported_dat_grid_correction_drops_times_outside_u32() {
        let dir = tempfile::tempdir().unwrap();
        let dat = dir.path().join("ANLZ0000.DAT");
        let beats = [
            rbl_anlz::Beat { time_ms: 0, beat_number: 1, tempo_x100: 12_000 },
            rbl_anlz::Beat { time_ms: 250, beat_number: 2, tempo_x100: 12_000 },
            rbl_anlz::Beat { time_ms: u32::MAX, beat_number: 3, tempo_x100: 15_000 },
        ];
        let raw = rbl_anlz::parse(&rbl_anlz::AnlzBuilder::new().beat_grid(&beats).finish()).unwrap();
        for (offset, expected) in [(-1, vec![(249, 2, 12_000), (u32::MAX - 1, 3, 15_000)]), (1, vec![(1, 1, 12_000), (251, 2, 12_000)])] {
            std::fs::write(&dat, raw.with_grid_offset(offset).unwrap()).unwrap();
            assert_eq!(super::read_beat_grid(&dat), expected, "offset {offset}");
        }
    }

    /// A stick that fills up mid-sync says so as rekordbox does, keeping the
    /// operating system's error as the detail (#591).
    #[test]
    fn a_full_stick_fails_the_sync_in_rekordboxs_words() {
        let full = rbl_export::ExportError::Io(std::io::Error::new(std::io::ErrorKind::StorageFull, "There is not enough space on the disk. (os error 112)"));
        let error = super::sync_error(&full);
        assert_eq!(error.message, "Not enough space available on the device");
        assert_eq!(error.full_message(), "Not enough space available on the device (There is not enough space on the disk. (os error 112))");
        assert_eq!(super::sync_error(&rbl_export::ExportError::Cancelled).kind, crate::error::ErrorKind::Cancelled);
        let other = super::sync_error(&rbl_export::ExportError::Io(std::io::Error::other("bad sector")));
        assert_eq!((other.kind, other.message.as_str()), (crate::error::ErrorKind::Internal, "bad sector"));
    }

    /// A stick that fails a write while still mounted says the drive failed
    /// and to check it before syncing again, not only the OS error, which
    /// stays as the detail (#661). The staging error is the one the reporter
    /// saw: `tempfile` and the export's context each re-wrap it, dropping
    /// the code but keeping the OS text.
    #[cfg(unix)]
    #[test]
    fn a_drive_that_fails_a_write_says_to_check_it_before_syncing_again() {
        let eio = std::io::Error::from_raw_os_error(5);
        let staging = std::io::Error::new(eio.kind(), format!(
            "Could not create a staging folder in /Volumes/MUSIC USB: {eio} at path \"/Volumes/MUSIC USB/.rbxport-staging-Qx6Fvi\""
        ));
        let error = super::sync_error(&rbl_export::ExportError::Io(staging));
        assert_eq!(error.message, super::MEDIA_FAILED);
        assert!(error.message.starts_with("An error occurred while exporting"));
        assert!(error.full_message().ends_with("(Could not create a staging folder in /Volumes/MUSIC USB: Input/output error (os error 5) at path \"/Volumes/MUSIC USB/.rbxport-staging-Qx6Fvi\")"));
        // The code itself, and the code behind a wrapper that keeps it.
        assert_eq!(super::sync_error(&rbl_export::ExportError::Io(std::io::Error::from_raw_os_error(5))).message, super::MEDIA_FAILED);
        let wrapped = std::io::Error::other(std::io::Error::from_raw_os_error(5));
        assert!(super::media_failed(&wrapped));
        // A write the export reports as the device going away, with the stick
        // still mounted, is the same failure.
        assert_eq!(super::sync_error(&rbl_export::ExportError::DeviceGone).message, super::MEDIA_FAILED);
        // Other failures keep their own words.
        assert!(!super::media_failed(&std::io::Error::from_raw_os_error(30)));
        assert!(!super::media_failed(&std::io::Error::other("Read-only file system (os error 50)")));
        assert!(!super::media_failed(&std::io::Error::other("bad sector")));
        let read_only = super::sync_error(&rbl_export::ExportError::Io(std::io::Error::from_raw_os_error(30)));
        assert_eq!(read_only.message, "Read-only file system (os error 30)");
    }

    /// Windows reports a failing stick as a CRC (data) error or an I/O
    /// device error, never as code 5, which is "Access is denied" there.
    #[cfg(windows)]
    #[test]
    fn a_drive_that_fails_a_write_on_windows_says_to_check_it() {
        assert!(super::media_failed(&std::io::Error::from_raw_os_error(23)));
        assert!(super::media_failed(&std::io::Error::from_raw_os_error(1117)));
        assert!(!super::media_failed(&std::io::Error::from_raw_os_error(5)));
        // A write-protected stick or a file another program holds keeps the
        // operating system's own words, not "the drive may be failing".
        for code in [5, 19, 32] {
            let error = super::sync_error(&rbl_export::ExportError::Io(std::io::Error::from_raw_os_error(code)));
            assert_ne!(error.message, super::MEDIA_FAILED, "os error {code}");
        }
    }

    #[test]
    fn database_io_errors_keep_the_existing_sync_classification() {
        fn flush_error(code: i32) -> rbl_export::ExportError {
            let raw = std::io::Error::from_raw_os_error(code);
            rbl_export::ExportError::from(rbl_onelibrary::Error::Io(std::io::Error::new(
                raw.kind(), format!("could not flush the new database: {raw}"),
            )))
        }
        #[cfg(unix)]
        let media = [5];
        #[cfg(windows)]
        let media = [23, 483, 1117];
        #[cfg(not(any(unix, windows)))]
        let media: [i32; 0] = [];
        for code in media {
            let mapped = flush_error(code);
            let error = super::sync_error(&mapped);
            assert_eq!(error.message, super::MEDIA_FAILED, "os error {code}");
            assert_eq!(error.detail, Some(format!("({mapped})")));
            // The other export-error consumer keeps its existing generic
            // device-library wording and the identical detailed context.
            let device = crate::device_library::device_error(&mapped);
            assert_eq!(device.kind, crate::error::ErrorKind::Internal);
            assert_eq!(device.message, "The device library could not be read or written.");
            assert_eq!(device.detail, Some(mapped.to_string()));
        }
        #[cfg(unix)]
        let full_code = 28;
        #[cfg(windows)]
        let full_code = 112;
        #[cfg(any(unix, windows))]
        {
            let mapped = flush_error(full_code);
            let error = super::sync_error(&mapped);
            assert_eq!(error.kind, crate::error::ErrorKind::ReadOnly);
            assert_eq!(error.message, "Not enough space available on the device");
            assert_eq!(error.detail, Some(format!("({mapped})")));
        }
        #[cfg(target_vendor = "apple")]
        let controls = [2, 13, 30, 45, 102];
        #[cfg(all(unix, not(target_vendor = "apple")))]
        let controls = [2, 13, 30, 95];
        #[cfg(windows)]
        let controls = [2, 5, 19, 32, 50];
        #[cfg(not(any(unix, windows)))]
        let controls: [i32; 0] = [];
        for code in controls {
            let mapped = flush_error(code);
            let error = super::sync_error(&mapped);
            assert_eq!(error.message, mapped.to_string(), "os error {code}");
            assert_ne!(error.message, super::MEDIA_FAILED);
        }
        // OS-looking SQL text is not a typed filesystem failure.
        let sql = rbl_onelibrary::Error::Sqlite(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_IOERR),
            Some("user text (os error 5) (os error 23)".into()),
        ));
        let mapped = rbl_export::ExportError::from(sql);
        assert!(matches!(&mapped, rbl_export::ExportError::OneLibrary(_)));
        assert_eq!(super::sync_error(&mapped).message, mapped.to_string());
    }

    #[test]
    fn database_path_text_is_not_evidence_of_media_failure() {
        #[cfg(unix)]
        let media_code = 5;
        #[cfg(windows)]
        let media_code = 23;
        #[cfg(not(any(unix, windows)))]
        let media_code = 5;
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join(format!("ordinary name (os error {media_code})"));
        std::fs::create_dir(&parent).unwrap();
        let target = parent.join("exportLibrary.db");
        let builder = rbl_onelibrary::build::Builder::create(&target).unwrap();
        std::fs::write(&target, b"preserve existing bytes").unwrap();
        let collision = builder.finish("fixture", "2026-11-25", 0).unwrap_err();
        let mapped = rbl_export::ExportError::from(collision);
        let kind = match &mapped {
            rbl_export::ExportError::Io(io) => io.kind(),
            _ => std::io::ErrorKind::Other,
        };
        assert_eq!(kind, std::io::ErrorKind::AlreadyExists, "collision lost its I/O kind");
        assert_eq!(super::sync_error(&mapped).message, mapped.to_string());
        // On filesystems lacking exclusive rename, durable::persist_new
        // returns this path-bearing AlreadyExists context. Reproduce that
        // existing fallback shape without mounting a removable filesystem.
        let fallback = std::io::Error::new(kind, format!("{} already exists", target.display()));
        let fallback = rbl_onelibrary::Error::Io(std::io::Error::new(fallback.kind(),
            format!("could not move the new database into place: {fallback}")));
        let mapped = rbl_export::ExportError::from(fallback);
        assert_eq!(super::sync_error(&mapped).message, mapped.to_string(), "a path is not an OS failure code");
        assert_eq!(std::fs::read(target).unwrap(), b"preserve existing bytes");
        // Definite typed/source evidence still takes precedence; only the
        // fallback from an otherwise unstructured message is constrained.
        #[cfg(any(unix, windows))]
        assert!(super::media_failed(&std::io::Error::new(std::io::ErrorKind::AlreadyExists,
            std::io::Error::from_raw_os_error(media_code))));
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn a_cached_audio_read_failure_does_not_blame_the_usb() {
        let code = rbl_export::USB_MEDIA_FAILURE_CODES[0];
        let source = rbl_export::ExportError::AudioSourceIo(std::io::Error::from_raw_os_error(code));
        let destination = rbl_export::ExportError::Io(std::io::Error::from_raw_os_error(code));
        assert_eq!(super::sync_error(&source).message, source.to_string());
        assert_eq!(super::sync_error(&destination).message, super::MEDIA_FAILED);
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_mount_probe_keeps_the_export_media_warning() {
        let root = tempfile::tempdir().unwrap();
        let mount = root.path().join("USB");
        // A symlink loop gives a real metadata failure on the disposable
        // path, without involving a device or pretending the mount vanished.
        std::os::unix::fs::symlink("USB", &mount).unwrap();
        assert_ne!(mount.metadata().unwrap_err().kind(), std::io::ErrorKind::NotFound);

        let media = std::io::Error::from_raw_os_error(5);
        let failure = rbl_export::ExportError::from(media);
        let presented = super::disconnected_during_export(&mount, super::sync_error(&failure));
        assert_eq!(presented.kind, crate::error::ErrorKind::Internal);
        assert_eq!(presented.message, super::MEDIA_FAILED);
        assert_eq!(presented.detail, Some(format!("({failure})")));
    }

    #[test]
    fn a_missing_mount_probe_still_reports_disconnection() {
        use crate::error::{AppError, ErrorKind};

        let root = tempfile::tempdir().unwrap();
        let mount = root.path().join("USB");
        let failure = || AppError::new(ErrorKind::Internal, "Unable to write the analysis.");
        assert_eq!(mount.metadata().unwrap_err().kind(), std::io::ErrorKind::NotFound);
        let disconnected = super::disconnected_during_export(&mount, failure());
        assert_eq!(disconnected.kind, ErrorKind::NotFound);
        assert!(disconnected.message.starts_with("The USB was disconnected during the sync."));
        assert_eq!(disconnected.detail.as_deref(), Some("Unable to write the analysis."));

        std::fs::create_dir(&mount).unwrap();
        let still_connected = super::disconnected_during_export(&mount, failure());
        assert_eq!(still_connected.kind, ErrorKind::Internal);
        assert_eq!(still_connected.message, "Unable to write the analysis.");
        assert_eq!(still_connected.detail, None);
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn publication_recovery_keeps_media_failure_and_recovery_details() {
        use rbl_export::{ExportError, PublicationError};
        use std::io::Error;

        #[cfg(unix)]
        let media_code = 5;
        #[cfg(windows)]
        let media_code = 1117;
        let media = || Error::from_raw_os_error(media_code);
        let tempfile_error = || Error::new(media().kind(), format!("{} at path \"fixture\"", media()));
        let conflict = || ExportError::Conflict(format!("Database disagrees with Track (os error {media_code})"));
        let permission = || Error::new(std::io::ErrorKind::PermissionDenied, "could not write the rollback marker");
        for failure in [
            PublicationError::CommitRecoveryRequired { cause: media(), rollback: permission() },
            PublicationError::VerificationRecoveryRequired { cause: Box::new(conflict()), rollback: media() },
            PublicationError::VerificationRecoveryRequired { cause: Box::new(conflict()), rollback: tempfile_error() },
            PublicationError::PreviousLibraryRestored(Box::new(media().into())),
        ] {
            let failure = ExportError::from(failure);
            let error = super::sync_error(&failure);
            assert_eq!(error.message, super::MEDIA_FAILED);
            assert_eq!(error.detail, Some(format!("({failure})")));
        }
        for failure in [
            PublicationError::CommitRecoveryRequired { cause: permission(), rollback: permission() },
            PublicationError::VerificationRecoveryRequired { cause: Box::new(conflict()), rollback: permission() },
            PublicationError::PreviousLibraryRestored(Box::new(conflict())),
        ] {
            let expected_device_message = failure.to_string();
            let failure = ExportError::from(failure);
            assert_eq!(super::sync_error(&failure).message, failure.to_string());
            let device_error = crate::device_library::device_error(&failure);
            assert_eq!(device_error.kind, crate::error::ErrorKind::Malformed);
            assert_eq!(device_error.message, expected_device_message);
        }
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn publication_conflict_with_an_os_code_in_the_path_is_not_media_failure() {
        use rbl_core::durable::{self, Publication};
        use rbl_export::{ExportError, PublicationError};

        #[cfg(unix)]
        let media_code = 5;
        #[cfg(windows)]
        let media_code = 1117;
        let root = tempfile::tempdir().unwrap();
        let database = std::path::PathBuf::from("database");
        durable::write(&root.path().join(&database), b"old database").unwrap();
        let path = std::path::PathBuf::from(format!("Track (os error {media_code})"));
        let directory = root.path().join(&path);
        std::fs::create_dir(&directory).unwrap();
        durable::write(&directory.join("keep"), b"untouched").unwrap();
        let publication = Publication::new(root.path(), ".journal").unwrap();
        durable::write(&publication.stage().join(&database), b"new database").unwrap();
        durable::write(&publication.stage().join(&path), b"test image").unwrap();
        let cause = publication.commit_retained(&[database.clone(), path]).unwrap_err();
        assert!(cause.to_string().contains(&format!("Publication target is a directory: Track (os error {media_code})")));
        assert!(Publication::validation_pending(root.path(), ".journal"));
        assert_eq!(std::fs::read(root.path().join(&database)).unwrap(), b"new database");

        publication.rollback().unwrap();
        assert!(!root.path().join(".journal").exists());
        assert_eq!(std::fs::read(root.path().join(&database)).unwrap(), b"old database");
        assert_eq!(std::fs::read(directory.join("keep")).unwrap(), b"untouched");

        // A successful rollback leaves the exporter returning the bare I/O error.
        let failure = ExportError::from(cause);
        assert_eq!(super::sync_error(&failure).message, failure.to_string());
        let cause = match failure {
            ExportError::Io(cause) => Some(cause),
            _ => None,
        }.expect("expected a bare publication I/O error");
        assert_eq!(cause.kind(), std::io::ErrorKind::IsADirectory);

        let failure = ExportError::from(PublicationError::CommitRecoveryRequired {
            cause,
            rollback: std::io::Error::new(std::io::ErrorKind::PermissionDenied, "could not write the rollback marker"),
        });
        assert_eq!(super::sync_error(&failure).message, failure.to_string());

        let media = std::io::Error::from_raw_os_error(media_code);
        let failure = ExportError::from(std::io::Error::new(std::io::ErrorKind::IsADirectory, media));
        assert_eq!(super::sync_error(&failure).message, super::MEDIA_FAILED);
    }

    /// A track whose analysis folder is gone from disk is exported without
    /// analysis; it does not stop the export of everything else.
    #[test]
    fn a_missing_analysis_file_does_not_fail_the_export() {
        let share = tempfile::tempdir().unwrap();
        assert_eq!(read_analysis(share.path(), "/PIONEER/USBANLZ/ca6/gone/ANLZ0000.DAT").unwrap(), []);
    }

    /// A fixture library loaded into a fresh [`AppState`], its tracks
    /// pointed at files that exist, and an empty folder standing in for a
    /// stick. `prepare` edits the library first.
    fn export_rig(
        dir: &std::path::Path,
        prepare: impl FnOnce(&mut rbl_db::write::Writer),
    ) -> (crate::state::AppState, rbl_db::LibraryLocation, tempfile::TempDir) {
        let shape = rbl_db::fixture::Shape::default();
        let location = rbl_db::fixture::build(dir, shape).unwrap();
        let audio = dir.join("audio");
        std::fs::create_dir_all(&audio).unwrap();
        for index in 0..shape.tracks {
            let file = audio.join(format!("{index}.mp3"));
            std::fs::write(&file, [u8::try_from(index).unwrap(); 64]).unwrap();
            rbl_db::fixture::point_at_audio(&location, index, file.to_str().unwrap(), 20).unwrap();
        }
        let mut writer = rbl_db::write::Writer::open(location.clone(), dir.join("backups")).unwrap();
        writer.disable_automatic_backups();
        prepare(&mut writer);
        drop(writer);
        let state = crate::state::AppState::with_backups(dir.join("backups"));
        reload(&state, &location);
        (state, location, crate::test_stick::stick())
    }

    #[test]
    fn import_artwork_allows_another_desktop_edit_before_publication() {
        use lofty::{
            config::WriteOptions, picture::{MimeType, Picture, PictureType},
            prelude::TagExt, tag::{Tag, TagType},
        };

        let dir = tempfile::tempdir().unwrap();
        let location = rbl_db::fixture::build(dir.path(), rbl_db::fixture::Shape::default()).unwrap();
        let state = crate::state::AppState::with_backups(dir.path().join("backups"));
        reload(&state, &location);
        let mut audio = Vec::new();
        for _ in 0..40 {
            let start = audio.len();
            audio.extend([0xff, 0xfb, 0x90, 0x64]);
            audio.resize(start + 417, 0);
        }
        let file = dir.path().join("cover.mp3");
        std::fs::write(&file, audio).unwrap();
        let mut tag = Tag::new(TagType::Id3v2);
        tag.push_picture(Picture::new_unchecked(PictureType::CoverFront, Some(MimeType::Png), None,
            include_bytes!("../icons/32x32.png").to_vec()));
        tag.save_to_path(&file, WriteOptions::default()).unwrap();

        let existing = rbl_db::fixture::track_id(0);
        let mut wrote_while_waiting = false;
        let report = super::import_files_with_artwork(&state, &[file], |cover| {
            wrote_while_waiting = std::thread::scope(|scope| scope.spawn(|| {
                // A same-thread try_lock would succeed even if the caller
                // were still holding this reentrant lock.
                let Some(_gate) = state.edit_gate.try_lock() else { return false };
                state.write(|writer| writer.set_rating(&existing, 3)).is_ok()
            }).join().unwrap());
            state.write(|writer| writer.publish_import_cover(cover))
        }).unwrap();
        assert!(wrote_while_waiting);
        assert_eq!(report.imported, 1);
        let path: String = state.read_db(|db| Ok(db.connection().query_row(
            "SELECT ImagePath FROM djmdContent WHERE ID = ?1",
            [&report.tracks[0].id], |row| row.get(0),
        )?)).unwrap();
        assert!(rbl_anlz::resolve(&location.share_root, &path).unwrap().is_file());
    }

    /// The volume a job reserves for `stick` before it touches it.
    fn captured(stick: &std::path::Path) -> rbl_core::durable::VolumeIdentity {
        rbl_core::durable::VolumeIdentity::capture(stick).unwrap()
    }

    /// Reads the library into `state` again, as an edit does.
    fn reload(state: &crate::state::AppState, location: &rbl_db::LibraryLocation) {
        let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
        let (library, _) = rbl_index::load(&db).unwrap();
        drop(db);
        state.set_library(library, false, None, 0, location.clone());
    }

    /// The stick's manifest playlists as (library id, folder) in its order.
    fn on_stick(stick: &std::path::Path) -> Vec<(String, bool)> {
        rbl_export::Manifest::load(stick)
            .unwrap()
            .playlists
            .iter()
            .filter(|p| !p.device_only)
            .map(|p| (p.library_id.to_string(), p.folder))
            .collect()
    }

    fn export_playlist_to(state: &crate::state::AppState, location: &rbl_db::LibraryLocation, stick: &std::path::Path, playlist: &str) {
        let library = state.library().unwrap();
        let selection = super::playlist_export_selection(state, &library, &location.share_root, stick, &captured(stick), playlist, false, true).unwrap();
        super::write_export(stick, &selection, None, None, None, false, false, false, None, &mut |_| {}, &|| false).unwrap();
    }

    fn export_track_to(state: &crate::state::AppState, location: &rbl_db::LibraryLocation, stick: &std::path::Path, track: &str) {
        let library = state.library().unwrap();
        let selection = super::track_export_selection(state, &library, &location.share_root, stick, &captured(stick), &[track.to_owned()]).unwrap();
        super::write_export(stick, &selection, None, None, None, false, false, false, None, &mut |_| {}, &|| false).unwrap();
    }

    #[test]
    fn direct_export_keeps_the_stock_duplicate_origin_in_both_catalogs() {
        let dir = tempfile::tempdir().unwrap();
        let (state, location, stick_dir) = export_rig(dir.path(), |_| {});
        let stick = stick_dir.path();
        let db_id = 321_u32;
        let ids = [0, 1, 2, 3].map(rbl_db::fixture::track_id);
        let local_ids = ids.each_ref().map(|id| id.parse::<u32>().unwrap());
        let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadWrite).unwrap();
        let conn = db.connection();
        conn.execute("UPDATE djmdProperty SET DBID = ?1", [db_id.to_string()]).unwrap();
        let origins = [(777, 991), (0, 0), (0, 992), (778, 0)];
        for (id, (master_db, master_song)) in ids.iter().zip(origins) {
            conn.execute(
                "UPDATE djmdContent SET MasterDBID = ?1, MasterSongID = ?2, BitRate = 192, \
                 BitDepth = 0, SampleRate = 44100, FileSize = 64 WHERE ID = ?3",
                [master_db.to_string(), master_song.to_string(), id.clone()],
            ).unwrap();
        }
        drop(db);
        reload(&state, &location);

        let publish = || {
            let library = state.library().unwrap();
            let selection = super::track_export_selection(&state, &library, &location.share_root, stick, &captured(stick), &ids).unwrap();
            // Use the normal selection and catalog writer directly. The app
            // wrapper's process guard protects real sticks, and this unit
            // writes only to its disposable test directory.
            let options = rbl_export::ExportOptions {
                sync: Some(&selection.sync),
                keep_unlisted: selection.keep_unlisted,
                invalid_playlist_timestamps: Some(&selection.invalid_playlist_timestamps),
                ..Default::default()
            };
            let report = rbl_export::export_with_options(
                stick, &selection.tracks, &selection.playlists, &selection.my_tags, &options, &mut |_| {},
            ).unwrap();
            assert!(report.verified);
        };
        publish();
        let catalog = stick.join("PIONEER/rekordbox");
        let verify = || {
            let manifest = rbl_export::Manifest::load(stick).unwrap();
            assert_eq!(manifest.db_id, u64::from(db_id));
            assert_eq!(manifest.tracks.len(), ids.len());
            let bytes = std::fs::read(catalog.join("export.pdb")).unwrap();
            let pdb = rbl_pdb::Pdb::parse(&bytes).unwrap();
            let classic = pdb.track_rows(pdb.table(rbl_pdb::PageType::Tracks).unwrap());
            let one = rbl_onelibrary::ExportLibrary::open_read_only(&catalog.join("exportLibrary.db")).unwrap();
            let expected = [(777, 991), (db_id, local_ids[1]), (db_id, 992), (778, local_ids[3])];
            let exported = local_ids.map(|local_id| manifest.tracks.iter()
                .find(|track| track.library_id == u64::from(local_id)).unwrap().export_id);
            for (id, (master_db, master_song)) in exported.into_iter().zip(expected) {
                let row = classic.iter().find(|row| row.id == id).unwrap();
                let fields = [row.master_db_id, row.master_content_id, u32::from(row.duration_sec),
                    row.bitrate, u32::from(row.sample_depth), u32::from(row.audio_file_type), row.file_size, row.sample_rate];
                let expected = [master_db, master_song, 20, 192, 0, 1, 64, 44_100];
                assert_eq!(fields, expected, "Classic duplicate fields for exported row {id}");
                let fields: [u32; 8] = one.connection().query_row(
                    "SELECT masterDbId, masterContentId, length, bitrate, bitDepth, fileType, fileSize, samplingRate \
                     FROM content WHERE content_id = ?1",
                    [id],
                    |row| Ok([row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?]),
                ).unwrap();
                assert_eq!(fields, expected, "OneLibrary duplicate fields for exported row {id}");
            }
            exported
        };
        let exported = verify();

        // A later collection edit must keep the same local manifest and
        // device row identities while republishing its original master pair.
        let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadWrite).unwrap();
        db.connection().execute("UPDATE djmdContent SET Title = 'Origin edit' WHERE ID = ?1", [&ids[0]]).unwrap();
        drop(db);
        reload(&state, &location);
        publish();
        assert_eq!(verify(), exported);
    }

    /// Export Playlist from the tree adds the playlist to what the stick
    /// already holds, as rekordbox's does, rather than replacing the stick's
    /// playlists with the one chosen (#304). Exporting one it holds already
    /// keeps its place.
    #[test]
    fn export_playlist_adds_to_what_the_stick_holds() {
        let dir = tempfile::tempdir().unwrap();
        let (state, location, stick_dir) = export_rig(dir.path(), |_| {});
        let stick = stick_dir.path().to_path_buf();
        let (a, b) = (rbl_db::fixture::playlist_id(0), rbl_db::fixture::playlist_id(1));
        let leaf = |id: &String| (id.clone(), false);

        export_playlist_to(&state, &location, &stick, &a);
        assert_eq!(on_stick(&stick), [leaf(&a)]);
        export_playlist_to(&state, &location, &stick, &b);
        assert_eq!(on_stick(&stick), [leaf(&a), leaf(&b)], "the first playlist stays on the stick");
        export_playlist_to(&state, &location, &stick, &a);
        assert_eq!(on_stick(&stick), [leaf(&a), leaf(&b)], "a playlist exported again keeps its place");
    }

    /// A track analysed after the index was read goes on the stick analysed:
    /// its BPM, key, length and analysis files, as the row now has them. An
    /// analysis run writes each track's row and files and re-reads the index
    /// only when the run is over; a sync made before then exported those
    /// tracks with no waveform, grid, BPM or key (#309).
    #[test]
    fn a_track_analysed_since_the_index_was_read_is_exported_analysed() {
        let dir = tempfile::tempdir().unwrap();
        let (state, location, stick_dir) = export_rig(dir.path(), |_| {});
        let stick = stick_dir.path().to_path_buf();
        let track = rbl_db::fixture::track_id(0);
        let relative = "/PIONEER/USBANLZ/P309/00000309/ANLZ0000.DAT";
        let dat = location.share_root.join(relative.trim_start_matches('/'));
        std::fs::create_dir_all(dat.parent().unwrap()).unwrap();
        std::fs::write(&dat, rbl_anlz::AnlzBuilder::new().path("/x.mp3").finish()).unwrap();
        // What `analyse_track` writes, without the reload the analysis
        // queue makes once it has drained.
        state
            .write(|w| {
                w.ensure_detected_key("F#m")?;
                w.set_analysis(&track, &rbl_db::write::AnalysisWrite { bpm_x100: 12_650, key: Some("F#m"), analysis_path: relative, length_sec: Some(241) })
            })
            .unwrap();
        let library = state.library().unwrap();
        let row = library.row_of(&track).unwrap() as usize;
        assert!(library.analysis_path.get(row).is_empty(), "the index still has the track unanalysed");

        export_playlist_to(&state, &location, &stick, &rbl_db::fixture::playlist_id(0));

        let snapshot = rbl_export::snapshot::Snapshot::read(&stick).unwrap();
        let one = snapshot.one.as_ref().unwrap();
        let id = snapshot.identity.iter().find(|(_, (_, content))| content.to_string() == track).map(|(id, _)| *id).unwrap();
        let exported = one.tracks.iter().find(|t| t.id == id).unwrap();
        assert_eq!((exported.bpm, exported.key.as_str()), (12_650, "F#m"));
        assert!(!exported.analysis.is_empty(), "the stick names the track's analysis");
        assert!(stick.join(exported.analysis.trim_start_matches('/')).is_file(), "and the file is there");
        let legacy = snapshot.legacy.as_ref().unwrap().tracks.iter().find(|t| t.id == id).unwrap();
        assert_eq!((legacy.bpm, legacy.analysis.as_str()), (12_650, exported.analysis.as_str()), "export.pdb says the same");
    }

    /// A playlist deleted from the library stays on the stick through Export
    /// Playlist and Export Track: the stick's copy may be the only one left.
    #[test]
    fn export_playlist_and_track_keep_a_playlist_the_library_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let (state, location, stick_dir) = export_rig(dir.path(), |_| {});
        let stick = stick_dir.path().to_path_buf();
        let (a, b, c) = (rbl_db::fixture::playlist_id(0), rbl_db::fixture::playlist_id(1), rbl_db::fixture::playlist_id(2));
        let leaf = |id: &String| (id.clone(), false);
        export_playlist_to(&state, &location, &stick, &a);
        export_playlist_to(&state, &location, &stick, &b);
        let device_ids = |stick: &std::path::Path| -> Vec<u32> {
            rbl_export::Manifest::load(stick).unwrap().playlists.iter().map(|p| p.export_id).collect()
        };
        let ids_before = device_ids(&stick);

        let mut writer = rbl_db::write::Writer::open(location.clone(), dir.path().join("backups")).unwrap();
        writer.disable_automatic_backups();
        writer.delete_playlist(&a).unwrap();
        drop(writer);
        reload(&state, &location);

        export_playlist_to(&state, &location, &stick, &c);
        assert_eq!(on_stick(&stick), [leaf(&a), leaf(&b), leaf(&c)], "Export Playlist keeps the deleted playlist");
        assert_eq!(device_ids(&stick)[..2], ids_before[..], "in its place, under its device id");
        let snapshot = rbl_export::snapshot::Snapshot::read(&stick).unwrap();
        let held = snapshot.one.as_ref().unwrap().playlists.iter().find(|p| p.id == ids_before[0]).unwrap().tracks.len();
        assert_eq!(held, rbl_db::fixture::Shape::default().tracks_per_playlist, "with the tracks it held");

        export_track_to(&state, &location, &stick, &rbl_db::fixture::track_id(39));
        assert_eq!(on_stick(&stick), [leaf(&a), leaf(&b), leaf(&c)], "Export Track keeps it too");
        assert!(rbl_export::verify(&stick).unwrap().is_ok());
    }

    /// Folders and playlists reach the stick, and both of its databases, in
    /// the library tree's order, not the order of their ids (#315): a folder
    /// made last but dragged to the top is the stick's first.
    #[test]
    fn folders_and_playlists_reach_the_stick_in_tree_order() {
        let dir = tempfile::tempdir().unwrap();
        let mut ids = Vec::new();
        let (state, location, stick_dir) = export_rig(dir.path(), |w| {
            let first = w.create_folder("First", rbl_db::write::ROOT).unwrap();
            let second = w.create_folder("Second", rbl_db::write::ROOT).unwrap();
            let in_first = w.create_playlist("In first", &first).unwrap();
            let in_second = w.create_playlist("In second", &second).unwrap();
            w.add_tracks(&in_first, &[rbl_db::fixture::track_id(30)]).unwrap();
            w.add_tracks(&in_second, &[rbl_db::fixture::track_id(31)]).unwrap();
            // Second, made later and so with the larger id, goes to the top.
            w.move_to(&second, rbl_db::write::ROOT, Some(0)).unwrap();
            ids = vec![first, second, in_first, in_second];
        });
        let stick = stick_dir.path().to_path_buf();
        let [first, second, in_first, in_second]: [String; 4] = ids.try_into().unwrap();
        let library = state.library().unwrap();
        let everything: Vec<String> = [&first, &second, &in_first, &in_second].iter().map(|s| (*s).clone()).collect();
        let selection = super::ExportSelection::from_playlists(&state, &library, &location.share_root, &everything, false).unwrap();
        super::write_export(&stick, &selection, None, None, None, false, false, false, None, &mut |_| {}, &|| false).unwrap();

        let order: Vec<String> = on_stick(&stick).into_iter().map(|(id, _)| id).collect();
        let expected = [second.clone(), in_second.clone(), first.clone(), in_first.clone()];
        assert_eq!(order, expected, "the manifest follows the tree");
        // Both databases agree: siblings are numbered in the same order.
        let snapshot = rbl_export::snapshot::Snapshot::read(&stick).unwrap();
        let roots = |library: &rbl_export::snapshot::Library| {
            let mut roots: Vec<_> = library.playlists.iter().filter(|p| p.parent == 0).collect();
            roots.sort_by_key(|p| (p.sequence, p.id));
            roots.into_iter().map(|p| p.name.clone()).collect::<Vec<_>>()
        };
        let want = ["Second", "First"];
        assert_eq!(roots(snapshot.legacy.as_ref().unwrap()), want, "export.pdb");
        assert_eq!(roots(snapshot.one.as_ref().unwrap()), want, "exportLibrary.db");
        assert!(rbl_export::verify(&stick).unwrap().is_ok());
    }

    /// A stick with no `exportLibrary.db` is given the library's colour
    /// names; one that has them keeps its own when the library renames a
    /// colour again, as rekordbox's per-device names do.
    #[test]
    fn a_fresh_stick_gets_the_librarys_colour_names_and_keeps_them_after() {
        let dir = tempfile::tempdir().unwrap();
        let (state, location, stick_dir) = export_rig(dir.path(), |w| {
            w.set_color_name(1, "Opener").unwrap();
        });
        let stick = stick_dir.path().to_path_buf();
        let names = |stick: &std::path::Path| -> Vec<String> {
            rbl_devices::settings::read(stick).library.unwrap().colors.into_iter().map(|c| c.name).collect()
        };
        export_playlist_to(&state, &location, &stick, &rbl_db::fixture::playlist_id(0));
        assert_eq!(names(&stick), ["Opener", "Red", "Orange", "Yellow", "Green", "Aqua", "Blue", "Purple"]);

        let mut writer = rbl_db::write::Writer::open(location.clone(), dir.path().join("backups")).unwrap();
        writer.disable_automatic_backups();
        writer.set_color_name(1, "Warm-up").unwrap();
        drop(writer);
        reload(&state, &location);
        export_playlist_to(&state, &location, &stick, &rbl_db::fixture::playlist_id(0));
        assert_eq!(names(&stick).first().map(String::as_str), Some("Opener"), "the stick keeps its own");
        assert!(rbl_export::verify(&stick).unwrap().is_ok());
    }

    /// #781, #782, #774: a library cue at a negative position (the report's
    /// "Integer -121 out of range at index 2") stopped the selection, so the
    /// estimate for every stick failed before any stick was read. The cue is
    /// kept at the track's start, and the stick estimates and syncs.
    #[test]
    fn a_library_cue_at_a_negative_position_still_estimates_and_syncs() {
        let dir = tempfile::tempdir().unwrap();
        let (state, location, stick_dir) = export_rig(dir.path(), |_| {});
        for index in 0..rbl_db::fixture::Shape::default().tracks {
            rbl_db::fixture::add_raw_cue(&location, index, -121).unwrap();
        }
        reload(&state, &location);
        let stick = stick_dir.path().to_path_buf();
        let a = rbl_db::fixture::playlist_id(0);
        let library = state.library().unwrap();

        let selection = super::ExportSelection::from_playlists(&state, &library, &location.share_root, &[a], false).unwrap();
        let at_start = selection.tracks.iter().filter(|t| t.cues.as_ref().is_some_and(|cues| cues.iter().any(|cue| cue.time_ms == 0))).count();
        assert!(at_start > 0, "the cue is kept, at the start of the track");
        let options = rbl_export::ExportOptions { sync: Some(&selection.sync), ..Default::default() };
        let plan = rbl_export::plan::preview(&stick, &selection.tracks, &selection.playlists, &selection.my_tags, &options).unwrap();
        assert!(plan.estimate.tracks_new > 0, "the estimate counts the tracks");
        super::write_export(&stick, &selection, None, None, None, false, false, false, None, &mut |_| {}, &|| false).unwrap();
        assert!(rbl_export::verify(&stick).unwrap().is_ok());
    }

    /// An empty folder Export Folder put on the stick stays there when a
    /// playlist is exported after it (#304).
    #[test]
    fn export_playlist_keeps_an_empty_folder_export_folder_put_there() {
        let dir = tempfile::tempdir().unwrap();
        let mut ids = (String::new(), String::new(), String::new());
        let (state, location, stick_dir) = export_rig(dir.path(), |w| {
            let folder = w.create_folder("F", rbl_db::write::ROOT).unwrap();
            let empty = w.create_folder("E", &folder).unwrap();
            let inside = w.create_playlist("P", &folder).unwrap();
            w.add_tracks(&inside, &[rbl_db::fixture::track_id(30)]).unwrap();
            ids = (folder, empty, inside);
        });
        let stick = stick_dir.path().to_path_buf();
        let (folder, empty, inside) = ids;
        let a = rbl_db::fixture::playlist_id(0);

        export_playlist_to(&state, &location, &stick, &folder);
        let mut after_folder = on_stick(&stick);
        after_folder.sort();
        let mut expected = vec![(folder.clone(), true), (empty.clone(), true), (inside.clone(), false)];
        expected.sort();
        assert_eq!(after_folder, expected);

        export_playlist_to(&state, &location, &stick, &a);
        let held = on_stick(&stick);
        assert!(held.contains(&(empty, true)), "the empty folder stays: {held:?}");
        assert!(held.contains(&(inside, false)) && held.contains(&(folder, true)) && held.contains(&(a, false)), "{held:?}");
        assert!(rbl_export::verify(&stick).unwrap().is_ok());
    }

    /// #513: Export Playlist on a History session writes its tracks, in play
    /// order, as a plain playlist of the session's name that is not in the
    /// library (id 0), at the stick's root.
    #[test]
    fn a_history_session_is_selected_as_a_named_playlist_outside_the_library() {
        let dir = tempfile::tempdir().unwrap();
        let (state, location, stick_dir) = export_rig(dir.path(), |_| {});
        let library = state.library().unwrap();
        let history = rbl_db::fixture::history_id(1);
        let selection = super::playlist_export_selection(
            &state, &library, &location.share_root, stick_dir.path(), &captured(stick_dir.path()),
            &format!("{}{history}", super::HISTORY_EXPORT_PREFIX), false, true,
        ).unwrap();
        let session: Vec<_> = selection.playlists.iter().filter(|p| p.id == 0).collect();
        assert_eq!(session.len(), 1);
        let session = session[0];
        assert_eq!((session.name.as_str(), session.folder, session.parent_id), ("HISTORY 2026-09-02", false, 0));
        let per = rbl_db::fixture::Shape::default().tracks_per_playlist;
        let tracks = rbl_db::fixture::Shape::default().tracks;
        let expected: Vec<String> = (0..per).map(|t| rbl_db::fixture::track_id((per + t) % tracks)).collect();
        let members: Vec<String> = session.track_indices.iter().map(|&i| selection.tracks[i].id.to_string()).collect();
        assert_eq!(members, expected);
        assert_eq!(selection.histories, [history.parse::<u64>().unwrap()]);
        assert!(selection.keep_unlisted);
    }

    /// #513: a year or month folder, an unknown id and a malformed id are
    /// refused rather than written as an empty or wrong playlist; ordinary
    /// playlist selection carries no history.
    #[test]
    fn a_history_folder_or_unknown_history_is_refused_and_playlists_carry_none() {
        let dir = tempfile::tempdir().unwrap();
        let (state, location, stick_dir) = export_rig(dir.path(), |_| {});
        let library = state.library().unwrap();
        let stick = stick_dir.path();
        for chosen in ["history:202609", "history:2026", "history:999999999", "history:not-a-number"] {
            assert!(
                super::playlist_export_selection(&state, &library, &location.share_root, stick, &captured(stick), chosen, false, true).is_err(),
                "{chosen}"
            );
        }
        let a = rbl_db::fixture::playlist_id(0);
        let selection = super::playlist_export_selection(&state, &library, &location.share_root, stick, &captured(stick), &a, false, true).unwrap();
        assert_eq!(selection.histories.len(), 0);
        assert!(selection.playlists.iter().all(|p| p.id != 0));
        // A bare number is still a library playlist id, never a history's.
        assert!(super::playlist_export_selection(&state, &library, &location.share_root, stick, &captured(stick), &rbl_db::fixture::history_id(0), false, true).is_err());
    }

    /// #513: the session lands on the stick under its name, is written again
    /// as the same playlist, and stays when a library playlist is exported
    /// after it (and the library playlist stays when the session follows).
    #[test]
    fn exporting_a_history_session_is_stable_and_keeps_what_the_stick_holds() {
        let dir = tempfile::tempdir().unwrap();
        let (state, location, stick_dir) = export_rig(dir.path(), |_| {});
        let stick = stick_dir.path().to_path_buf();
        let a = rbl_db::fixture::playlist_id(0);
        let history = format!("{}{}", super::HISTORY_EXPORT_PREFIX, rbl_db::fixture::history_id(0));
        let named = |stick: &std::path::Path| -> Vec<(String, u64)> {
            rbl_export::Manifest::load(stick).unwrap().playlists.iter().filter(|p| !p.folder).map(|p| (p.name.clone(), p.library_id)).collect()
        };

        export_playlist_to(&state, &location, &stick, &history);
        assert_eq!(named(&stick), [("HISTORY 2026-09-01".to_owned(), 0)]);
        assert!(rbl_export::verify(&stick).unwrap().is_ok());

        export_playlist_to(&state, &location, &stick, &history);
        assert_eq!(named(&stick).len(), 1, "the same session is the same playlist");

        export_playlist_to(&state, &location, &stick, &a);
        let held = named(&stick);
        assert!(held.contains(&("HISTORY 2026-09-01".to_owned(), 0)) && held.iter().any(|(_, id)| id.to_string() == a), "{held:?}");
        assert_eq!(held.len(), 2);

        export_playlist_to(&state, &location, &stick, &history);
        assert_eq!(named(&stick).len(), 2);
        assert!(rbl_export::verify(&stick).unwrap().is_ok());

        // Export Track adds to the stick without dropping the session either.
        export_track_to(&state, &location, &stick, &rbl_db::fixture::track_id(5));
        assert_eq!(named(&stick).len(), 2, "{:?}", named(&stick));
    }

    /// Names the library's History session `id` (all sessions share the fixture's shape).
    fn name_history(state: &crate::state::AppState, location: &rbl_db::LibraryLocation, id: &str, name: &str) {
        let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadWrite).unwrap();
        db.connection().execute("UPDATE djmdHistory SET Name = ?1 WHERE ID = ?2", [name, id]).unwrap();
        drop(db);
        reload(state, location);
    }

    /// The manifest's sessions' history ids, sorted, and the stick's playlist
    /// names in the Device Library and in `OneLibrary`, each sorted, after
    /// checking the stick verifies.
    fn session_rows(stick: &std::path::Path) -> (Vec<u64>, Vec<String>, Vec<String>) {
        assert!(rbl_export::verify(stick).unwrap().is_ok());
        let mut ids: Vec<u64> = rbl_export::Manifest::load(stick).unwrap().playlists.iter().filter(|p| p.history_id != 0).map(|p| p.history_id).collect();
        ids.sort_unstable();
        let snapshot = rbl_export::snapshot::Snapshot::read(stick).unwrap();
        let names = |library: &Option<rbl_export::snapshot::Library>| {
            let mut names: Vec<String> = library.as_ref().unwrap().playlists.iter().filter(|p| !p.folder).map(|p| p.name.clone()).collect();
            names.sort();
            names
        };
        (ids, names(&snapshot.legacy), names(&snapshot.one))
    }

    /// Exports both sessions, then a library playlist and a loose track, and
    /// checks both sessions are still on the stick after each, by id.
    fn sessions_survive_later_exports(state: &crate::state::AppState, location: &rbl_db::LibraryLocation, stick: &std::path::Path, expected: &[String]) {
        let history = |n: usize| format!("{}{}", super::HISTORY_EXPORT_PREFIX, rbl_db::fixture::history_id(n));
        let ids = [0, 1].map(|n| rbl_db::fixture::history_id(n).parse::<u64>().unwrap());
        let mut expected: Vec<String> = expected.to_vec();
        let check = |expected: &[String]| {
            let mut sorted = expected.to_vec();
            sorted.sort();
            let (held, legacy, one) = session_rows(stick);
            assert_eq!(held, ids, "both sessions are on the stick by history id");
            assert_eq!((&legacy, &one), (&sorted, &sorted));
        };
        export_playlist_to(state, location, stick, &history(0));
        export_playlist_to(state, location, stick, &history(1));
        check(&expected);
        let a = rbl_db::fixture::playlist_id(0);
        export_playlist_to(state, location, stick, &a);
        {
            let library = state.library().unwrap();
            let playlists = library.playlists();
            expected.push(playlists.name(playlists.index_of(a.parse().unwrap()).unwrap()).to_owned());
        }
        check(&expected);
        export_track_to(state, location, stick, &rbl_db::fixture::track_id(5));
        check(&expected);
        // The same sessions again are the same rows.
        export_playlist_to(state, location, stick, &history(0));
        check(&expected);
    }

    /// #513: two sessions that share a name are two playlists, and both
    /// survive a later Export Playlist and Export Track.
    #[test]
    fn sessions_sharing_a_name_both_survive_later_exports() {
        let dir = tempfile::tempdir().unwrap();
        let (state, location, stick_dir) = export_rig(dir.path(), |_| {});
        for n in [0, 1] {
            name_history(&state, &location, &rbl_db::fixture::history_id(n), "SAME");
        }
        sessions_survive_later_exports(&state, &location, stick_dir.path(), &["SAME".to_owned(), "SAME".to_owned()]);
    }

    /// #513: an unnamed session is written as "History {id}" and found again
    /// by its id, not by an empty name.
    #[test]
    fn an_unnamed_session_survives_later_exports() {
        let dir = tempfile::tempdir().unwrap();
        let (state, location, stick_dir) = export_rig(dir.path(), |_| {});
        name_history(&state, &location, &rbl_db::fixture::history_id(0), "  ");
        let expected = [format!("History {}", rbl_db::fixture::history_id(0)), "HISTORY 2026-09-02".to_owned()];
        sessions_survive_later_exports(&state, &location, stick_dir.path(), &expected);
    }

    /// #513: a session renamed in the library after it was exported is still
    /// the same stick playlist, carrying the new name, after later exports.
    #[test]
    fn a_renamed_session_survives_later_exports_under_its_new_name() {
        let dir = tempfile::tempdir().unwrap();
        let (state, location, stick_dir) = export_rig(dir.path(), |_| {});
        let stick = stick_dir.path();
        let history = |n: usize| format!("{}{}", super::HISTORY_EXPORT_PREFIX, rbl_db::fixture::history_id(n));
        export_playlist_to(&state, &location, stick, &history(0));
        export_playlist_to(&state, &location, stick, &history(1));
        name_history(&state, &location, &rbl_db::fixture::history_id(0), "Renamed");
        export_playlist_to(&state, &location, stick, &rbl_db::fixture::playlist_id(0));
        let (held, legacy, one) = session_rows(stick);
        assert_eq!(held.len(), 2);
        for names in [&legacy, &one] {
            assert!(names.contains(&"Renamed".to_owned()) && !names.contains(&"HISTORY 2026-09-01".to_owned()), "{names:?}");
            assert_eq!(names.len(), 3, "{names:?}");
        }
        export_track_to(&state, &location, stick, &rbl_db::fixture::track_id(5));
        let (held, legacy, one) = session_rows(stick);
        assert_eq!((held.len(), legacy.len(), one.len()), (2, 3, 3));
    }

    /// #513: a session named as a library playlist is neither that playlist
    /// nor taken for it, whichever was exported first, through later exports.
    #[test]
    fn a_session_named_as_a_library_playlist_stays_apart_from_it() {
        let dir = tempfile::tempdir().unwrap();
        let (state, location, stick_dir) = export_rig(dir.path(), |_| {});
        let stick = stick_dir.path();
        let a = rbl_db::fixture::playlist_id(0);
        let name = {
            let library = state.library().unwrap();
            let playlists = library.playlists();
            playlists.name(playlists.index_of(a.parse().unwrap()).unwrap()).to_owned()
        };
        name_history(&state, &location, &rbl_db::fixture::history_id(0), &name);
        let history = format!("{}{}", super::HISTORY_EXPORT_PREFIX, rbl_db::fixture::history_id(0));
        export_playlist_to(&state, &location, stick, &a);
        export_playlist_to(&state, &location, stick, &history);
        export_playlist_to(&state, &location, stick, &a);
        export_track_to(&state, &location, stick, &rbl_db::fixture::track_id(5));
        export_playlist_to(&state, &location, stick, &history);
        let (held, legacy, one) = session_rows(stick);
        assert_eq!(held, [rbl_db::fixture::history_id(0).parse::<u64>().unwrap()]);
        assert_eq!((&legacy, &one), (&vec![name.clone(), name.clone()], &vec![name.clone(), name]));
        let manifest = rbl_export::Manifest::load(stick).unwrap();
        let library_owned = manifest.playlists.iter().filter(|p| p.library_id.to_string() == a).count();
        assert_eq!(library_owned, 1);
    }

    /// A stick an older rbxport synced records no library id. It counts as
    /// this library's when rekordbox's sync record names this library, as
    /// the export itself accepts it, so its playlists are refreshed and kept.
    #[test]
    fn held_on_stick_accepts_an_older_record_this_library_synced() {
        let dir = tempfile::tempdir().unwrap();
        let (state, location, stick_dir) = export_rig(dir.path(), |_| {});
        let stick = stick_dir.path().to_path_buf();
        let (a, b) = (rbl_db::fixture::playlist_id(0), rbl_db::fixture::playlist_id(1));
        export_playlist_to(&state, &location, &stick, &a);
        let owner = rbl_export::sync_record::read(&stick).unwrap().db_id;
        assert_ne!(owner, 0, "the export left rekordbox's record");
        let mut manifest = rbl_export::Manifest::load(&stick).unwrap();
        manifest.db_id = 0;
        manifest.save(&stick).unwrap();

        let library = state.library().unwrap();
        assert_eq!(super::held_on_stick(&state, &library, &stick).unwrap().0, std::slice::from_ref(&a));
        let plus_record = stick.join("PIONEER/rekordbox/playlists3Plus.sync");
        let saved = std::fs::read(&plus_record).unwrap();
        let foreign = rbl_export::SyncSource { db_id: if owner == 1 { 2 } else { 1 }, ..Default::default() };
        std::fs::write(
            &plus_record,
            rbl_export::sync_record::render(&foreign, &[], 0, &std::collections::BTreeMap::new()),
        ).unwrap();
        assert_eq!(super::held_on_stick(&state, &library, &stick).unwrap(), (Vec::new(), false));
        std::fs::write(&plus_record, saved).unwrap();

        export_playlist_to(&state, &location, &stick, &b);
        assert_eq!(on_stick(&stick), [(a, false), (b, false)]);
    }

    fn set_library_id(location: &rbl_db::LibraryLocation, stored: &str) {
        let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadWrite).unwrap();
        db.connection().execute_batch(&format!("UPDATE djmdProperty SET DBID = {stored}")).unwrap();
    }

    /// #774: a library id a tool stored as a blob, or as text with stray
    /// whitespace or a `.0`, is still the library's id: sticks it synced stay
    /// its own, whatever the class, and the id on the stick is the number.
    #[test]
    fn a_library_id_in_any_legitimate_encoding_still_owns_its_sticks() {
        for stored in ["x'31303030303030303031'", "' 1000000001\n'", "'1000000001.0'", "1000000001", "1000000001.0"] {
            let dir = tempfile::tempdir().unwrap();
            let (state, location, stick_dir) = export_rig(dir.path(), |_| {});
            let stick = stick_dir.path();
            let (a, b) = (rbl_db::fixture::playlist_id(0), rbl_db::fixture::playlist_id(1));
            set_library_id(&location, stored);
            export_playlist_to(&state, &location, stick, &a);
            assert_eq!(rbl_export::Manifest::load(stick).unwrap().db_id, 1_000_000_001, "{stored}");
            assert_eq!(rbl_export::sync_record::read(stick).unwrap().db_id, 1_000_000_001, "{stored}");
            let library = state.library().unwrap();
            assert_eq!(super::held_on_stick(&state, &library, stick).unwrap().0, std::slice::from_ref(&a), "{stored}");
            export_playlist_to(&state, &location, stick, &b);
            assert_eq!(on_stick(stick), [(a, false), (b, false)], "{stored}");
        }
    }

    /// #774: a stored id that is present but not a positive whole number is
    /// refused by every selection, never read as 0, which a legacy manifest
    /// (`db_id` 0) or another library with a damaged id would match. Nothing
    /// is written to the stick.
    #[test]
    fn a_corrupt_library_id_refuses_every_selection_and_owns_no_stick() {
        let dir = tempfile::tempdir().unwrap();
        let (state, location, stick_dir) = export_rig(dir.path(), |_| {});
        let stick = stick_dir.path();
        let (a, b) = (rbl_db::fixture::playlist_id(0), rbl_db::fixture::playlist_id(1));
        export_playlist_to(&state, &location, stick, &a);
        // A stick an older rbxport wrote: manifest owner 0, record from this library.
        let mut manifest = rbl_export::Manifest::load(stick).unwrap();
        manifest.db_id = 0;
        manifest.save(stick).unwrap();
        let before = std::fs::read(stick.join("PIONEER/rekordbox/export.pdb")).unwrap();
        let library = state.library().unwrap();
        let share = &location.share_root;
        for stored in ["'abc'", "x'fffe'", "x''", "'  '", "'-5'", "-5", "'12.5'", "12.5", "'0'", "0", "'99999999999999999999999'", "9.3e18"] {
            set_library_id(&location, stored);
            let tag = format!("DBID {stored}");
            assert!(super::held_on_stick(&state, &library, stick).is_err(), "{tag}");
            assert!(super::playlist_export_selection(&state, &library, share, stick, &captured(stick), &b, false, true).is_err(), "{tag}");
            assert!(super::track_export_selection(&state, &library, share, stick, &captured(stick), &[rbl_db::fixture::track_id(0)]).is_err(), "{tag}");
            assert!(super::ExportSelection::from_playlists(&state, &library, share, std::slice::from_ref(&b), false).is_err(), "{tag}");
        }
        // Control: the refusals above are the id's, not the reserved volume's.
        // With a good id the same bound selections are made on the same stick.
        set_library_id(&location, "1000000001");
        super::playlist_export_selection(&state, &library, share, stick, &captured(stick), &b, false, true).unwrap();
        super::track_export_selection(&state, &library, share, stick, &captured(stick), &[rbl_db::fixture::track_id(0)]).unwrap();
        let after = rbl_export::Manifest::load(stick).unwrap();
        assert_eq!(after.db_id, 0, "a refused selection leaves the stick's owner as it was");
        assert_eq!(std::fs::read(stick.join("PIONEER/rekordbox/export.pdb")).unwrap(), before);
    }

    /// A library with no id (no row, or NULL) is not an error to read but
    /// owns nothing and cannot be synced, so it cannot take over a legacy
    /// stick whose manifest owner is also 0.
    #[test]
    fn a_library_with_no_id_owns_no_legacy_stick_and_cannot_sync() {
        let dir = tempfile::tempdir().unwrap();
        let (state, location, stick_dir) = export_rig(dir.path(), |_| {});
        let stick = stick_dir.path();
        let (a, b) = (rbl_db::fixture::playlist_id(0), rbl_db::fixture::playlist_id(1));
        export_playlist_to(&state, &location, stick, &a);
        let mut manifest = rbl_export::Manifest::load(stick).unwrap();
        manifest.db_id = 0;
        manifest.save(stick).unwrap();
        let library = state.library().unwrap();
        for clear in ["UPDATE djmdProperty SET DBID = NULL", "DELETE FROM djmdProperty"] {
            let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadWrite).unwrap();
            db.connection().execute_batch(clear).unwrap();
            drop(db);
            assert_eq!(super::held_on_stick(&state, &library, stick).unwrap(), (Vec::new(), false), "{clear}");
            assert!(super::playlist_export_selection(&state, &library, &location.share_root, stick, &captured(stick), &b, false, true).is_err(), "{clear}");
            assert!(super::track_export_selection(&state, &library, &location.share_root, stick, &captured(stick), &[rbl_db::fixture::track_id(0)]).is_err(), "{clear}");
        }
        assert_eq!(rbl_export::Manifest::load(stick).unwrap().db_id, 0);
    }

    /// Export Track carries the stick's loose tracks only from this library's
    /// record: another library's content IDs name other tracks here (#842).
    #[test]
    fn export_track_keeps_loose_tracks_only_from_this_librarys_record() {
        let dir = tempfile::tempdir().unwrap();
        let (state, location, stick_dir) = export_rig(dir.path(), |_| {});
        let stick = stick_dir.path();
        let (earlier, added) = (rbl_db::fixture::track_id(39), rbl_db::fixture::track_id(38));
        let library = state.library().unwrap();
        let select = |tracks: &[String]| super::track_export_selection(
            &state, &library, &location.share_root, stick, &captured(stick), tracks,
        ).unwrap();
        // Writes the disposable stick directly, as the duplicate-origin unit
        // does, so a running rekordbox does not stop the fixture.
        let first = select(std::slice::from_ref(&earlier));
        let options = rbl_export::ExportOptions {
            sync: Some(&first.sync), keep_unlisted: first.keep_unlisted, ..Default::default()
        };
        assert!(rbl_export::export_with_options(
            stick, &first.tracks, &first.playlists, &first.my_tags, &options, &mut |_| {},
        ).unwrap().verified);
        let loose = || {
            select(std::slice::from_ref(&added)).tracks.iter().map(|track| track.id.to_string())
                .collect::<std::collections::BTreeSet<_>>()
        };
        assert_eq!(loose(), [earlier, added.clone()].into());

        let mut manifest = rbl_export::Manifest::load(stick).unwrap();
        manifest.db_id += 1;
        manifest.save(stick).unwrap();
        assert_eq!(loose(), [added.clone()].into());
    }

    #[test]
    fn the_same_master_keeps_legacy_loose_tracks_in_export_selection() {
        let dir = tempfile::tempdir().unwrap();
        let (state, location, stick_dir) = export_rig(dir.path(), |_| {});
        let stick = stick_dir.path();
        let playlist = rbl_db::fixture::playlist_id(0);
        let loose = rbl_db::fixture::track_id(39);
        let loose_id = loose.parse::<u64>().unwrap();
        export_track_to(&state, &location, stick, &loose);

        let library = state.library().unwrap();
        let share = &location.share_root;
        let selection = super::ExportSelection::from_playlists(
            &state, &library, share, std::slice::from_ref(&playlist), false,
        ).unwrap();
        assert!(!selection.tracks.iter().any(|track| track.id == loose_id));

        let mut manifest = rbl_export::Manifest::load(stick).unwrap();
        assert_eq!(manifest.loose, [loose_id]);
        assert_eq!(manifest.db_id, selection.sync.db_id);
        assert_ne!(manifest.db_id, 0);
        manifest.version = 1;
        manifest.generation = None;
        manifest.baseline = None;
        let receipt = rbl_export::Manifest::path(stick);
        let mut legacy = serde_json::to_value(&manifest).unwrap();
        legacy.as_object_mut().unwrap().remove("db_id");
        let legacy = serde_json::to_vec(&legacy).unwrap();
        std::fs::write(&receipt, &legacy).unwrap();

        let old_record = rbl_export::sync_record::FILES.map(|file| {
            let path = stick.join(file);
            let bytes = std::fs::read(&path).unwrap();
            (path, bytes)
        });
        let has_loose = |selection: &super::ExportSelection| {
            selection.tracks.iter().any(|track| track.id == loose_id)
        };
        let preview = |cleanup| selection.for_stick_inspected(
            &state, &library, share, stick, cleanup, None,
        ).unwrap();

        for (path, _) in &old_record {
            std::fs::remove_file(path).unwrap();
        }
        assert!(!has_loose(&preview(false)), "missing evidence must not adopt the loose track");

        let foreign = rbl_export::SyncSource { db_id: selection.sync.db_id + 1, ..Default::default() };
        for (path, _) in &old_record {
            std::fs::write(path, rbl_export::sync_record::render(&foreign, &[], 0, &std::collections::BTreeMap::new())).unwrap();
        }
        assert!(!has_loose(&preview(false)), "foreign evidence must not adopt the loose track");

        for (path, bytes) in &old_record {
            std::fs::write(path, bytes).unwrap();
        }
        assert!(!has_loose(&preview(true)), "cleanup explicitly discards loose selections");
        assert!(has_loose(&preview(false)), "preview keeps the verified legacy loose track");
        assert_eq!(std::fs::read(receipt).unwrap(), legacy, "preparing a selection leaves the receipt unchanged");
        assert!(has_loose(&selection.for_stick_bound(&state, &library, share, stick, false, &captured(stick)).unwrap()));
        assert!(has_loose(&super::playlist_export_selection(
            &state, &library, share, stick, &captured(stick), &playlist, false, true,
        ).unwrap()));
    }

    #[test]
    fn a_failed_selection_or_stick_is_that_sticks_estimate_error_not_a_rejection() {
        use std::borrow::Cow;
        let dir = tempfile::tempdir().unwrap();
        let (state, location, stick_dir) = export_rig(dir.path(), |_| {});
        let library = state.library().unwrap();
        let share = &location.share_root;
        let stick = stick_dir.path();

        // A selection that cannot be built: every stick gets its message.
        let missing = super::ExportSelection::from_playlists(&state, &library, share, &["999999999".to_owned()], false);
        let (step, error) = super::estimate_stick_plan(&missing, stick, false, None, |s| Ok(Cow::Borrowed(s))).err().unwrap();
        assert_eq!(step, "selection");
        assert!(error.to_string().contains("That playlist is not in the library."), "{error}");

        // A stick that cannot be inspected keeps the detail, not just the summary.
        let selection = super::ExportSelection::from_playlists(&state, &library, share, &[rbl_db::fixture::playlist_id(0)], false);
        let (step, error) = super::estimate_stick_plan(&selection, stick, false, None, |_| {
            Err(super::AppError::internal("stick record unreadable"))
        }).err().unwrap();
        assert_eq!(step, "stick");
        assert!(error.to_string().contains("Something went wrong inside rbxport."), "{error}");
        assert!(error.to_string().contains("stick record unreadable"), "{error}");

        // The healthy path still plans.
        assert!(super::estimate_stick_plan(&selection, stick, false, None, |s| Ok(Cow::Borrowed(s))).is_ok());
    }

    #[test]
    fn export_playlist_and_folder_refuse_a_replaced_mount_before_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let mut folder = String::new();
        let (state, location, _unused) = export_rig(dir.path(), |w| {
            folder = w.create_folder("F", rbl_db::write::ROOT).unwrap();
            let inside = w.create_playlist("P", &folder).unwrap();
            w.add_tracks(&inside, &[rbl_db::fixture::track_id(30)]).unwrap();
        });
        let library = state.library().unwrap();
        for chosen in [rbl_db::fixture::playlist_id(0), folder] {
            crate::test_stick::refuses_a_replaced_mount_and_recovers_the_reserved_one(true, &|stick, volume| {
                super::playlist_export_selection(&state, &library, &location.share_root, stick, volume, &chosen, false, true).map(drop).map_err(|e| e.full_message())
            });
        }
    }

    #[test]
    fn export_track_refuses_a_replaced_mount_before_and_during_the_export() {
        let dir = tempfile::tempdir().unwrap();
        let (state, location, _unused) = export_rig(dir.path(), |_| {});
        let library = state.library().unwrap();
        let track = rbl_db::fixture::track_id(1);
        crate::test_stick::refuses_a_replaced_mount_and_recovers_the_reserved_one(false, &|stick, volume| {
            super::track_export_selection(&state, &library, &location.share_root, stick, volume, std::slice::from_ref(&track)).map(drop).map_err(|e| e.full_message())
        });

        // A selection made earlier still cannot write to what replaced the
        // stick: the export recovers and publishes bound to the same volume.
        let scratch = tempfile::tempdir().unwrap();
        let selection = super::track_export_selection(
            &state, &library, &location.share_root, scratch.path(), &captured(scratch.path()), std::slice::from_ref(&track),
        ).unwrap();
        let r = crate::test_stick::reserved_then_replaced();
        let error = super::write_export(
            &r.usb, &selection, None, None, Some(&r.volume), false, false, false, None, &mut |_| {}, &|| false,
        ).unwrap_err();
        assert!(!rbl_db::is_rekordbox_app_running(), "rekordbox is running, so this proved nothing: {error:?}");
        assert_eq!(crate::test_stick::tree(&r.usb), r.other_before, "the export wrote to the other disk");
        assert_eq!(crate::test_stick::tree(&r.original), r.original_before);

        // The reserved stick itself still recovers and takes the export.
        std::fs::remove_dir_all(&r.usb).unwrap();
        std::fs::rename(&r.original, &r.usb).unwrap();
        std::fs::remove_dir(r.usb.join("second")).unwrap();
        super::write_export(&r.usb, &selection, None, None, Some(&r.volume), false, false, false, None, &mut |_| {}, &|| false).unwrap();
        assert!(!r.usb.join(".rbxport-publication").exists());
        assert_eq!(std::fs::read(r.usb.join("first")).unwrap(), b"new first mine");
    }

    #[test]
    fn sync_selection_refuses_a_replaced_mount_before_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let (state, location, _unused) = export_rig(dir.path(), |_| {});
        let library = state.library().unwrap();
        let playlists = [rbl_db::fixture::playlist_id(0)];
        let selection = super::ExportSelection::from_playlists(&state, &library, &location.share_root, &playlists, false).unwrap();
        crate::test_stick::refuses_a_replaced_mount_and_recovers_the_reserved_one(true, &|stick, volume| {
            selection.for_stick_bound(&state, &library, &location.share_root, stick, false, volume).map(drop).map_err(|e| e.full_message())
        });
    }

    /// A pending journal whose staged catalog holds a My Tag the player cannot
    /// describe. Recovery would publish it, and the export's own check would
    /// come after that, so every route that recovers the stick has to refuse
    /// first, leaving the tree and the journal byte for byte as they were.
    #[test]
    fn every_sync_route_refuses_an_overlong_my_tag_in_a_pending_journal_before_it_recovers() {
        use tauri::Manager;
        const CATALOG: &str = "PIONEER/rekordbox/exportLibrary.db";
        let dir = tempfile::tempdir().unwrap();
        let (state, location, stick_dir) = export_rig(dir.path(), |_| {});
        let state = std::sync::Arc::new(state);
        let library = state.library().unwrap();
        let share = &location.share_root;
        let stick = stick_dir.path();
        let playlists = [rbl_db::fixture::playlist_id(0)];
        let selection = super::ExportSelection::from_playlists(&state, &library, share, &playlists, false).unwrap();
        let write = || super::write_export(stick, &selection, None, None, Some(&captured(stick)), false, false, false, None, &mut |_| {}, &|| false);
        write().unwrap();
        let good = std::fs::read(stick.join(CATALOG)).unwrap();
        let scratch = tempfile::tempdir().unwrap();
        std::fs::write(scratch.path().join("exportLibrary.db"), &good).unwrap();
        let conn = rbl_onelibrary::playlists::open_read_write(&scratch.path().join("exportLibrary.db")).unwrap();
        conn.execute("INSERT OR REPLACE INTO myTag(myTag_id, sequenceNo, name, attribute, myTag_id_parent) VALUES (77, 5, ?1, 0, 0)", ["é".repeat(110)]).unwrap();
        drop(conn);
        let bad = std::fs::read(scratch.path().join("exportLibrary.db")).unwrap();
        assert_ne!(good, bad);

        let plant = |image: &[u8]| {
            let journal = stick.join(".rbxport-publication");
            let _ = std::fs::remove_dir_all(&journal);
            std::fs::create_dir_all(journal.join("PIONEER/rekordbox")).unwrap();
            std::fs::write(journal.join(CATALOG), image).unwrap();
            std::fs::write(journal.join("publication.json"), serde_json::to_vec(&serde_json::json!(
                [{"path": CATALOG, "present": true, "had_target": true, "exact": true}]
            )).unwrap()).unwrap();
        };
        plant(&bad);
        let before = crate::test_stick::tree(stick);
        let app = tauri::test::mock_app();
        app.manage(std::sync::Arc::clone(&state));
        let refused = |route: &str, error: String| {
            assert!(error.contains("My Tag") && error.contains("changed nothing"), "{route}: {error}");
            assert_eq!(crate::test_stick::tree(stick), before, "{route}: the tree or the journal changed");
            assert!(rbl_export::recovery_pending(stick), "{route}");
        };

        // Sync Manager selection and Export Playlist / Export Folder.
        refused("sync selection", selection.for_stick_bound(&state, &library, share, stick, false, &captured(stick)).map(drop).unwrap_err().full_message());
        refused("sync selection, cleanup on", selection.for_stick_bound(&state, &library, share, stick, true, &captured(stick)).map(drop).unwrap_err().full_message());
        refused("export playlist", super::playlist_export_selection(&state, &library, share, stick, &captured(stick), &playlists[0], false, true).map(drop).unwrap_err().full_message());
        // Export Track, and the write every route ends in.
        let tracks = [rbl_db::fixture::track_id(1)];
        let track_selection = super::track_export_selection(&state, &library, share, stick, &captured(stick), &tracks).unwrap();
        assert_eq!(crate::test_stick::tree(stick), before, "choosing the tracks reads only");
        refused("export track", super::write_export(stick, &track_selection, None, None, Some(&captured(stick)), false, false, false, None, &mut |_| {}, &|| false).unwrap_err().full_message());
        // The Sync Manager's worker, as `sync_devices` runs it.
        let mut reservation = super::reserve_export(app.handle(), stick, None).unwrap();
        let report = super::sync_one_device(app.handle(), &state, &library, share, &selection, stick.to_string_lossy().into_owned(), None, false, false, None, &mut reservation);
        refused("sync worker", report.error.expect("the worker reports the refusal"));
        drop(reservation);

        // A staged catalog that fits is recovered first, and the sync goes through.
        plant(&good);
        let mut reservation = super::reserve_export(app.handle(), stick, None).unwrap();
        let report = super::sync_one_device(app.handle(), &state, &library, share, &selection, stick.to_string_lossy().into_owned(), None, false, false, None, &mut reservation);
        assert!(report.error.is_none(), "{:?}", report.error);
        assert!(report.report.is_some_and(|r| r.up_to_date || r.tracks > 0));
        assert!(!rbl_export::recovery_pending(stick), "the valid journal was recovered");
    }

    /// An edit made with three tracks selected writes all three, and one
    /// undo takes all three back: it is one step of history, as it is one
    /// action in rekordbox's information panel.
    #[test]
    fn an_edit_over_several_tracks_is_written_to_each_and_undone_as_one() {
        use crate::state::{AppState, LibraryEdit};
        use rbl_db::write::TrackField;

        let dir = tempfile::tempdir().unwrap();
        let location = rbl_db::fixture::build(dir.path(), rbl_db::fixture::Shape::default()).unwrap();
        let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
        let (library, _) = rbl_index::load(&db).unwrap();
        let state = AppState::with_backups(dir.path().join("backups"));
        state.set_library(library, false, db.schema().db_version, 0, location);
        crate::backups::create(&state).unwrap();
        let tracks: Vec<String> = (1..=3).map(rbl_db::fixture::track_id).collect();
        let untouched = rbl_db::fixture::track_id(4);
        let genre = |state: &AppState, id: &str| {
            state.read_db(|db| db.track_details(id)).unwrap().unwrap().genre
        };

        let edit = state
            .write_then(
                |w| super::each_track(w, &tracks, |w, track| w.set_field_with_undo(track, TrackField::Genre, "Techno")),
                |_, edit| Ok(edit),
            )
            .unwrap();
        let steps = match &edit {
            LibraryEdit::Track(steps) => steps.len(),
            _ => 0,
        };
        assert_eq!(steps, 3, "one track edit with a step per track");
        for track in &tracks {
            assert_eq!(genre(&state, track), "Techno");
        }
        assert_eq!(genre(&state, &untouched), "");

        state.write_then(|w| super::apply_history(w, &edit, true), |_, ()| Ok(())).unwrap();
        for track in &tracks {
            assert_eq!(genre(&state, track), "", "undone on {track}");
        }
    }

    /// A step that fails partway through a multiple selection takes back the
    /// tracks already written, so the edit lands on all of them or on none:
    /// each track is its own transaction, and a failed edit records nothing
    /// an Undo could reach.
    #[test]
    fn a_failure_partway_through_several_tracks_puts_the_earlier_ones_back() {
        use crate::state::AppState;
        use rbl_db::write::TrackField;

        let dir = tempfile::tempdir().unwrap();
        let location = rbl_db::fixture::build(dir.path(), rbl_db::fixture::Shape::default()).unwrap();
        let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
        let (library, _) = rbl_index::load(&db).unwrap();
        let state = AppState::with_backups(dir.path().join("backups"));
        state.set_library(library, false, db.schema().db_version, 0, location);
        crate::backups::create(&state).unwrap();
        let tracks: Vec<String> = (1..=4).map(rbl_db::fixture::track_id).collect();
        let failing = tracks[2].clone();
        let genre = |state: &AppState, id: &str| {
            state.read_db(|db| db.track_details(id)).unwrap().unwrap().genre
        };

        let result = state.write_then(
            |w| {
                super::each_track(w, &tracks, |w, track| {
                    if track == failing {
                        return Err(rbl_db::DbError::WriteRefused("disk full".to_owned()));
                    }
                    w.set_field_with_undo(track, TrackField::Genre, "Techno")
                })
            },
            |_, edit| Ok(edit),
        );

        let error = result.err().expect("the failing step is reported");
        assert!(error.to_string().contains("disk full"), "{error}");
        for track in &tracks {
            assert_eq!(genre(&state, track), "", "{track} is as it was");
        }
    }

    /// Sorted file names, so a filesystem-dependent walk order does not make
    /// the assertions flaky.
    fn names(paths: &[std::path::PathBuf]) -> Vec<String> {
        let mut out: Vec<String> = paths
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        out.sort();
        out
    }

    #[test]
    fn a_directory_is_walked_recursively_for_audio_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        // perf-ok: a test's fixture, not a command.
        std::fs::create_dir_all(root.join("subdir/deep")).unwrap();
        std::fs::write(root.join("top.mp3"), b"x").unwrap();
        std::fs::write(root.join("cover.jpg"), b"x").unwrap();
        std::fs::write(root.join("subdir/mid.flac"), b"x").unwrap();
        std::fs::write(root.join("subdir/deep/low.m4a"), b"x").unwrap();
        std::fs::write(root.join("subdir/notes.txt"), b"x").unwrap();

        let files = expand_import_paths(&[root.to_string_lossy().into_owned()]);
        // Every audio file at every depth is collected; the .jpg and .txt are
        // silently left out rather than reported as skipped.
        assert_eq!(names(&files), ["low.m4a", "mid.flac", "top.mp3"]);
    }

    #[test]
    fn a_chosen_file_is_kept_even_when_it_is_not_audio() {
        let dir = tempfile::tempdir().unwrap();
        let song = dir.path().join("song.mp3");
        let sheet = dir.path().join("liner.txt");
        std::fs::write(&song, b"x").unwrap();
        std::fs::write(&sheet, b"x").unwrap();

        // A file the user picked by hand reaches import_file as chosen, so a
        // non-audio pick is reported as skipped there rather than dropped here.
        let files = expand_import_paths(&[
            song.to_string_lossy().into_owned(),
            sheet.to_string_lossy().into_owned(),
        ]);
        assert_eq!(names(&files), ["liner.txt", "song.mp3"]);
    }

    #[test]
    fn hidden_directories_are_passed_over() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".Trashes")).unwrap();
        std::fs::write(dir.path().join(".Trashes/ghost.mp3"), b"x").unwrap();
        std::fs::write(dir.path().join("real.mp3"), b"x").unwrap();

        let files = expand_import_paths(&[dir.path().to_string_lossy().into_owned()]);
        assert_eq!(names(&files), ["real.mp3"]);
    }

    /// The Backups page shows one line for a folder that cannot be opened.
    /// It names the folder and the cause; the explanation used to be
    /// replaced by the bare I/O error on its way to the webview (#639).
    #[test]
    fn opening_an_unusable_backup_folder_names_the_folder_and_the_cause() {
        use crate::state::AppState;
        use tauri::Manager;

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("not a folder");
        std::fs::write(&file, b"a file where the backup folder should be").unwrap();
        let destination = file.join("backups");
        let state_dir = dir.path().join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::write(state_dir.join(rbl_backup::DESTINATION_FILE), serde_json::to_vec(&destination).unwrap()).unwrap();
        let state = std::sync::Arc::new(AppState::with_backups(state_dir));
        assert_eq!(state.backup_destination(), destination);
        let app = tauri::test::mock_app();
        app.manage(state);

        let error = tauri::async_runtime::block_on(super::open_backup_directory(app.handle().clone(), app.state())).unwrap_err();
        let shown = error.full_message();
        assert!(shown.starts_with("Something went wrong inside rbxport. The backup folder "), "{shown}");
        assert!(shown.contains(&destination.display().to_string()), "{shown}");
        assert!(shown.contains("could not be created: "), "{shown}");
        assert!(shown.contains("os error"), "{shown}");
    }
}
