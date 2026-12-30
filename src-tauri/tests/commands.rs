//! The shell's commands, end to end, against a fixture library.
//!
//! What the webview does — `invoke("create_playlist", …)` and then
//! `fetch_rows` to see the result — this does in Rust: the same command
//! functions, the same `AppState`, a mock Tauri app in place of the window,
//! and a library built in a tempdir from the real schema. The deck plays into
//! a sink the test pulls by hand, so nothing here needs an audio device.
//!
//! Nothing here can reach the installed library. The state is pointed at the
//! fixture once, and every open — reader, writer, reload — goes through it.
#![allow(clippy::pedantic, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rbl_db::fixture::{self, playlist_id, track_id, Shape};
use rbl_db::write::ROOT;
use rbl_db::{Library as Db, OpenMode};
use rbl_deck::{NullSink, Sink};
use rbxport_lib::commands;
use rbxport_lib::cues::{self, CueKind};
use rbxport_lib::details;
use rbxport_lib::dto::{RowDto, TrackFilterDto, TrackSourceDto, TreeNodeDto, ViewSpecDto};
use rbxport_lib::player::{Player, TickDto};
use rbxport_lib::preview::{Preview, PreviewStateDto};
use rbxport_lib::state::AppState;
use rbxport_lib::ErrorKind;
use tauri::test::MockRuntime;
use tauri::{AppHandle, Listener, Manager, State};

/// The rate the null sink runs at, so a seek in milliseconds is a known
/// number of frames.
const RATE: u32 = 44_100;

struct Shell {
    _dir: tempfile::TempDir,
    app: tauri::App<MockRuntime>,
    /// The engine's output, once a deck command has opened it.
    sink: Arc<Mutex<Option<Arc<NullSink>>>>,
    /// The preview player's output, once something has been previewed.
    preview_sink: Arc<Mutex<Option<Arc<NullSink>>>>,
    /// Every `library:changed` generation the interface would have seen.
    changes: Arc<Mutex<Vec<u32>>>,
    /// How many `tag-list:changed` the interface would have seen.
    tag_list_changes: Arc<Mutex<usize>>,
    /// The fixture library, to read rows back the way rekordbox would.
    location: rbl_db::LibraryLocation,
}

/// A mock app over a fresh fixture, loaded the way `spawn_library_load`
/// loads the real one.
fn shell() -> Shell {
    shell_with_shape(Shape::default())
}

fn shell_with_shape(shape: Shape) -> Shell {
    shell_prepared(shape, |_, _| {})
}

/// A shell over a fixture `prepare` has changed before the library is
/// indexed, given the temporary folder the fixture is in.
fn shell_prepared(shape: Shape, prepare: impl FnOnce(&Path, &rbl_db::LibraryLocation)) -> Shell {
    let dir = tempfile::tempdir().unwrap();
    let location = fixture::build(dir.path(), shape).expect("build the fixture");
    prepare(dir.path(), &location);

    let state = AppState::with_backups(dir.path().join("backups"));
    let db = Db::open(location.clone(), OpenMode::ReadOnly).expect("open the fixture");
    let (library, _) = rbl_index::load(&db).expect("index the fixture");
    state.set_library_from_db(library, false, 0, &db).unwrap();

    let sink: Arc<Mutex<Option<Arc<NullSink>>>> = Arc::new(Mutex::new(None));
    let slot = Arc::clone(&sink);
    let player = Player::with_sink(Box::new(move |render, _device, _wish| {
        let opened = Arc::new(NullSink::new(RATE, render));
        *slot.lock().unwrap() = Some(Arc::clone(&opened));
        Ok(opened as Arc<dyn Sink>)
    }));

    let preview_sink: Arc<Mutex<Option<Arc<NullSink>>>> = Arc::new(Mutex::new(None));
    let preview_slot = Arc::clone(&preview_sink);
    let preview = Preview::with_sink(Box::new(move |render, _device, _wish| {
        let opened = Arc::new(NullSink::new(RATE, render));
        *preview_slot.lock().unwrap() = Some(Arc::clone(&opened));
        Ok(opened as Arc<dyn Sink>)
    }));

    let app = tauri::test::mock_app();
    app.manage(Arc::new(state));
    app.manage(Arc::new(player));
    app.manage(Arc::new(preview));

    let changes: Arc<Mutex<Vec<u32>>> = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&changes);
    app.listen("library:changed", move |event| {
        if let Ok(generation) = serde_json::from_str::<u32>(event.payload()) {
            seen.lock().unwrap().push(generation);
        }
    });

    let tag_list_changes = Arc::new(Mutex::new(0));
    let tagged = Arc::clone(&tag_list_changes);
    app.listen("tag-list:changed", move |_| *tagged.lock().unwrap() += 1);

    Shell { _dir: dir, app, sink, preview_sink, changes, tag_list_changes, location }
}

/// Runs a command the way the invoke handler does: to completion, on the
/// shell's async runtime.
fn run<T>(fut: impl std::future::Future<Output = T>) -> T {
    tauri::async_runtime::block_on(fut)
}

impl Shell {
    fn handle(&self) -> AppHandle<MockRuntime> {
        self.app.handle().clone()
    }

    fn state(&self) -> State<'_, Arc<AppState>> {
        self.app.state::<Arc<AppState>>()
    }

    fn player(&self) -> State<'_, Arc<Player>> {
        self.app.state::<Arc<Player>>()
    }

    fn tree(&self) -> Vec<TreeNodeDto> {
        run(commands::playlist_tree(self.state())).unwrap()
    }

    /// The tree node called `name`, which a test knows it just made.
    fn node(&self, name: &str) -> TreeNodeDto {
        let tree = self.tree();
        tree.iter()
            .find(|n| n.name == name)
            .cloned()
            .unwrap_or_else(|| panic!("no node named {name} in {:?}", names(&tree)))
    }

    fn has_node(&self, name: &str) -> bool {
        self.tree().iter().any(|n| n.name == name)
    }

    /// Opens a view and returns its id and length.
    fn open(&self, spec: ViewSpecDto) -> (u32, u32) {
        let handle = run(commands::open_view(self.state(), spec)).unwrap();
        (handle.view_id, handle.len)
    }

    fn rows(&self, view_id: u32) -> Vec<RowDto> {
        run(commands::fetch_rows(self.state(), view_id, 0, commands::MAX_ROWS, None)).unwrap()
    }

    /// The playlist's rows, in its own order.
    fn playlist_rows(&self, playlist: &str) -> Vec<RowDto> {
        let (view, _) = self.open(playlist_spec(playlist));
        self.rows(view)
    }

    fn deck_state(&self) -> TickDto {
        run(commands::deck_state(self.player())).unwrap()
    }

    fn wait_for_ticker_to_stop(&self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.player().ticking().load(std::sync::atomic::Ordering::SeqCst) {
            assert!(Instant::now() < deadline, "the idle ticker did not stop");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn preview(&self) -> State<'_, Arc<Preview>> {
        self.app.state::<Arc<Preview>>()
    }

    fn preview_state(&self) -> PreviewStateDto {
        run(commands::preview_state(self.preview())).unwrap()
    }

    /// Pulls the preview's output until the condition holds, or gives up.
    fn pull_preview_until(&self, what: &str, mut done: impl FnMut(&PreviewStateDto) -> bool) -> PreviewStateDto {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let state = self.preview_state();
            if done(&state) {
                return state;
            }
            assert!(Instant::now() < deadline, "gave up waiting for {what}: {state:?}");
            if let Some(sink) = self.preview_sink.lock().unwrap().clone() {
                sink.pull(512);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Pulls the sink until the condition holds, or gives up. The engine
    /// decodes on its own thread, so nothing here is instantaneous.
    fn pull_until(&self, what: &str, mut done: impl FnMut(&TickDto) -> bool) -> TickDto {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let tick = self.deck_state();
            if done(&tick) {
                return tick;
            }
            assert!(Instant::now() < deadline, "gave up waiting for {what}: {tick:?}");
            if let Some(sink) = self.sink.lock().unwrap().clone() {
                sink.pull(512);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

fn names(tree: &[TreeNodeDto]) -> Vec<&str> {
    tree.iter().map(|n| n.name.as_str()).collect()
}

fn titles(rows: &[RowDto]) -> Vec<&str> {
    rows.iter().map(|r| r.title.as_str()).collect()
}

fn ids(rows: &[RowDto]) -> Vec<&str> {
    rows.iter().map(|r| r.id.as_str()).collect()
}

fn collection_spec() -> ViewSpecDto {
    ViewSpecDto {
        source: TrackSourceDto::Collection,
        sort: "title".into(),
        descending: false,
        query: String::new(),
        search_field: rbl_index::SearchField::All,
        filter: TrackFilterDto::default(),
    }
}

fn playlist_spec(id: &str) -> ViewSpecDto {
    ViewSpecDto {
        source: TrackSourceDto::Playlist { id: id.to_owned() },
        sort: "trackNo".into(),
        descending: false,
        query: String::new(),
        search_field: rbl_index::SearchField::All,
        filter: TrackFilterDto::default(),
    }
}

fn playlist_folder_spec(id: &str) -> ViewSpecDto {
    ViewSpecDto { source: TrackSourceDto::PlaylistFolder { id: id.to_owned() }, ..playlist_spec(id) }
}

#[test]
fn a_playlist_folder_lists_unique_tracks_from_nested_playlists() {
    let s = shell();
    run(commands::create_folder(s.handle(), s.state(), "Shows".into(), ROOT.into(), None)).unwrap();
    let shows = s.node("Shows");
    run(commands::create_playlist(s.handle(), s.state(), "Friday".into(), shows.id.clone(), None)).unwrap();
    run(commands::create_folder(s.handle(), s.state(), "Weekend".into(), shows.id.clone(), None)).unwrap();
    let weekend = s.node("Weekend");
    run(commands::create_playlist(s.handle(), s.state(), "Saturday".into(), weekend.id.clone(), None)).unwrap();
    run(commands::create_playlist(s.handle(), s.state(), "Outside".into(), ROOT.into(), None)).unwrap();
    let friday = s.node("Friday");
    let saturday = s.node("Saturday");
    let outside = s.node("Outside");
    run(commands::add_tracks_to_playlist(s.handle(), s.state(), friday.id, vec![track_id(3), track_id(1)], None, None)).unwrap();
    run(commands::add_tracks_to_playlist(s.handle(), s.state(), saturday.id, vec![track_id(1), track_id(2)], None, None)).unwrap();
    run(commands::add_tracks_to_playlist(s.handle(), s.state(), outside.id, vec![track_id(4)], None, None)).unwrap();

    let (view, len) = s.open(playlist_folder_spec(&shows.id));
    assert_eq!(len, 3);
    assert_eq!(ids(&s.rows(view)), [track_id(3), track_id(1), track_id(2)]);
    let (view, len) = s.open(playlist_folder_spec(&weekend.id));
    assert_eq!(len, 2);
    assert_eq!(ids(&s.rows(view)), [track_id(1), track_id(2)]);
}

/// A silent stereo WAV the deck can load and the writer can import.
fn write_wav(path: &Path, seconds: u32) -> PathBuf {
    let frames = RATE * seconds;
    let data_len = frames * 4;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes()); // PCM
    out.extend_from_slice(&2_u16.to_le_bytes()); // stereo
    out.extend_from_slice(&RATE.to_le_bytes());
    out.extend_from_slice(&(RATE * 4).to_le_bytes());
    out.extend_from_slice(&4_u16.to_le_bytes());
    out.extend_from_slice(&16_u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.resize(44 + data_len as usize, 0);
    std::fs::write(path, out).unwrap();
    path.to_path_buf()
}

// ------------------------------------------------------------------ reading

#[test]
fn the_summary_and_the_tree_describe_the_loaded_library() {
    let s = shell();
    let summary = run(commands::library_summary(s.state())).unwrap();
    assert_eq!(summary.track_count, 40);
    assert_eq!(summary.playlist_count, 3);
    assert_eq!(summary.db_version, Some(6000));
    assert!(!summary.read_only, "fixture editing is independent of the installed rekordbox process");

    let tree = s.tree();
    assert_eq!(tree[0].kind, "allTracks");
    assert_eq!(tree[0].child_count, Some(40));
    assert_eq!(tree[1].kind, "collection");
    let playlists: Vec<&TreeNodeDto> = tree.iter().filter(|n| n.kind == "playlist").collect();
    assert_eq!(playlists.len(), 3);
    assert!(playlists.iter().all(|p| p.depth == 1 && p.child_count == Some(5)));
    assert!(tree.iter().any(|n| n.kind == "histories"), "the fixture records sessions");
}

#[test]
fn histories_are_filed_by_year_and_named_month_in_calendar_order() {
    let s = shell();
    let tree = s.tree();
    let at = tree.iter().position(|n| n.kind == "histories").unwrap();
    let section: Vec<(&str, u32, Option<bool>)> = tree[at..]
        .iter()
        .map(|n| (n.name.as_str(), n.depth, n.expanded))
        .collect();
    // The section and its years open, the months closed; the months under
    // their names in calendar order although August's row has the later Seq;
    // the sessions in the order they were played.
    assert_eq!(
        section,
        vec![
            ("Histories", 0, Some(true)),
            ("2026", 1, Some(true)),
            ("August", 2, Some(false)),
            ("September", 2, Some(false)),
            ("HISTORY 2026-09-01", 3, None),
            ("HISTORY 2026-09-02", 3, None),
        ]
    );
}

#[test]
fn a_view_is_a_window_over_rows_the_backend_sorted_and_searched() {
    let s = shell();

    let (view, len) = s.open(collection_spec());
    assert_eq!(len, 40);
    let rows = s.rows(view);
    assert_eq!(rows.len(), 40);
    assert_eq!(rows[0].title, "Track 000");
    assert_eq!(rows[39].title, "Track 039");

    // A window, not the list: the page is what was asked for.
    let page = run(commands::fetch_rows(s.state(), view, 10, 3, None)).unwrap();
    assert_eq!(titles(&page), ["Track 010", "Track 011", "Track 012"]);
    assert_eq!(page[0].track_no, 11, "numbered from where the window starts");

    // Sorted the other way, on another column, by Rust.
    let (view, _) = s.open(ViewSpecDto { sort: "bpm".into(), descending: true, ..collection_spec() });
    let rows = s.rows(view);
    assert_eq!(rows[0].title, "Track 039", "the fixture's BPM climbs with the index");
    assert!(rows.windows(2).all(|w| w[0].bpm_x100 >= w[1].bpm_x100));

    // Searched by Rust: every token a substring, so "01" is Track 001 and
    // Track 010 to 019.
    let (view, len) = s.open(ViewSpecDto { query: "track 01".into(), ..collection_spec() });
    assert_eq!(len, 11);
    assert!(titles(&s.rows(view)).iter().all(|t| t.contains("01")));

    let (_, none) = s.open(ViewSpecDto { query: "no such track".into(), ..collection_spec() });
    assert_eq!(none, 0);
}

#[test]
fn a_page_past_the_cap_is_refused_before_it_is_built() {
    // The 64 KB response cap is kept by never building more than a page.
    let s = shell();
    let (view, _) = s.open(collection_spec());
    let err = run(commands::fetch_rows(s.state(), view, 0, commands::MAX_ROWS + 1, None)).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Malformed);
}

#[test]
fn a_full_page_stays_inside_the_ipc_response_budget() {
    let s = shell_with_shape(Shape { tracks: commands::MAX_ROWS as usize, ..Shape::default() });
    let (view, len) = s.open(collection_spec());
    assert_eq!(len, commands::MAX_ROWS);
    let rows = s.rows(view);
    let bytes = serde_json::to_vec(&rows).unwrap().len();
    let budgets: serde_json::Value =
        serde_json::from_str(include_str!("../../perf-budgets.json")).unwrap();
    let limit_kb = budgets
        .pointer("/gates/ipc/responseKb")
        .and_then(serde_json::Value::as_u64)
        .unwrap();
    assert!(
        bytes <= limit_kb as usize * 1024,
        "a {}-row response is {:.1} KB, above the {limit_kb} KB budget",
        rows.len(),
        bytes as f64 / 1024.0,
    );
}

#[test]
fn requested_system_date_labels_share_the_row_and_info_response_without_rewriting_dates() {
    let s = shell_prepared(Shape::default(), |_, location| {
        let db = Db::open(location.clone(), OpenMode::ReadWrite).unwrap();
        db.connection().execute("UPDATE djmdContent SET StockDate='2025-03-04 23:59:00 -11:00', ReleaseDate='2025-03-04', DateCreated='2025-03-04'", []).unwrap();
    });
    let (view, _) = s.open(collection_spec());
    let plain = run(commands::fetch_rows(s.state(), view, 0, 2, None)).unwrap();
    assert!(plain.iter().all(|row| row.date_labels.is_empty()));
    let columns = ["dateAdded", "releaseDate", "dateCreated", "fileCreated", "unknownDate"].map(str::to_owned).to_vec();
    let page = run(commands::fetch_rows(s.state(), view, 0, 2, Some(columns))).unwrap();
    for row in &page {
        assert_eq!(row.date_labels.len(), 4);
        assert_ne!(row.date_labels["dateAdded"], "");
        assert_eq!(row.date_labels["dateAdded"], row.date_labels["releaseDate"]);
        assert_eq!(row.date_labels["dateAdded"], row.date_labels["dateCreated"]);
        assert_eq!(row.date_labels["fileCreated"], "", "fixture audio does not exist");
        assert_eq!(row.date_added, "2025-03-04 23:59:00 -11:00");
        assert_eq!(row.release_date, "2025-03-04");
    }
    let info = run(details::track_details(s.state(), page[0].id.clone())).unwrap();
    assert_eq!(info.date_created, "2025-03-04");
    assert_eq!(info.date_created_label, page[0].date_labels["dateCreated"]);
    let db = Db::open(s.location.clone(), OpenMode::ReadOnly).unwrap();
    let stored: (String, String, String) = db.connection().query_row("SELECT StockDate, ReleaseDate, DateCreated FROM djmdContent WHERE ID=?1", [&page[0].id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).unwrap();
    assert_eq!(stored, ("2025-03-04 23:59:00 -11:00".into(), "2025-03-04".into(), "2025-03-04".into()));
}

#[test]
fn visible_detail_columns_are_added_to_browser_pages() {
    let s = shell();
    let (view, _) = s.open(collection_spec());
    let plain = run(commands::fetch_rows(s.state(), view, 0, 1, None)).unwrap();
    assert!(plain[0].extra.is_none());

    let columns = [
        "size", "discNo", "albumArtist", "composer", "lyricist", "fileType", "year",
        "mixName", "remixer", "originalArtist", "sampleRate", "bitrate", "bitDepth",
        "location", "dateCreated", "publishTrackInfo", "message", "color",
        "djPlayCount", "myTag", "trackNumber", "cloud", "unknown",
    ]
        .map(str::to_owned).to_vec();
    let rows = run(commands::fetch_rows(s.state(), view, 0, 1, Some(columns))).unwrap();
    let extra = rows[0].extra.as_ref().unwrap();
    assert_eq!(extra.get("size"), Some(&serde_json::json!(0)));
    assert_eq!(extra.get("publishTrackInfo"), Some(&serde_json::json!(false)));
    assert_eq!(extra.get("myTag"), Some(&serde_json::json!("")));
    assert_eq!(extra.get("cloud"), Some(&serde_json::json!(false)));
    assert_eq!(extra.len(), 22, "every requested browser detail has a value or a blank");
    assert!(!extra.contains_key("unknown"));
}

/// The file system's creation time (#308) is read from the track's file, in
/// seconds since the Unix epoch, and is null where there is no file to read.
#[test]
fn the_file_created_column_reads_the_tracks_file_and_sorts_in_the_index() {
    let s = shell_prepared(Shape::default(), |dir, location| {
        let file = dir.join("audio-308.mp3");
        std::fs::write(&file, b"x").unwrap();
        fixture::point_at_audio(location, 3, &file.to_string_lossy(), 300).unwrap();
    });
    let file = s._dir.path().join("audio-308.mp3");
    let expected = std::fs::metadata(&file)
        .and_then(|m| m.created())
        .ok()
        .map(|created| created.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64);
    let columns = Some(vec!["fileCreated".to_owned()]);

    let (view, len) = s.open(collection_spec());
    let rows = run(commands::fetch_rows(s.state(), view, 0, len, columns.clone())).unwrap();
    for row in &rows {
        let value = &row.extra.as_ref().unwrap()["fileCreated"];
        if row.id == track_id(3) {
            assert_eq!(value, &serde_json::json!(expected));
        } else {
            assert!(value.is_null(), "{} has no file on disk, so no creation time", row.id);
        }
    }

    // Sorted by it, newest first: the one track with a known time leads where
    // the file system records one; the blanks sort first ascending.
    let (view, _) = s.open(ViewSpecDto { sort: "fileCreated".into(), descending: true, ..collection_spec() });
    let rows = run(commands::fetch_rows(s.state(), view, 0, 1, columns)).unwrap();
    if expected.is_some() {
        assert_eq!(rows[0].id, track_id(3));
        assert_eq!(rows[0].extra.as_ref().unwrap()["fileCreated"], serde_json::json!(expected));
    }
}

#[test]
fn a_view_nobody_opened_is_not_found_rather_than_empty() {
    let s = shell();
    let err = run(commands::fetch_rows(s.state(), 999, 0, 10, None)).unwrap_err();
    assert_eq!(err.kind, ErrorKind::NotFound);
}

// -------------------------------------------------------- playlist editing

#[test]
fn a_playlist_is_made_filled_reordered_renamed_moved_and_deleted() {
    let s = shell();
    let before = s.tree().len();

    // A folder at the root, and a playlist inside it.
    run(commands::create_folder(s.handle(), s.state(), "Gigs".into(), ROOT.into(), None)).unwrap();
    let gigs = s.node("Gigs");
    assert_eq!(gigs.depth, 1);
    assert_eq!((gigs.kind, gigs.child_count), ("folder", Some(0)), "a folder before anything is in it");
    run(commands::create_playlist(s.handle(), s.state(), "Friday".into(), gigs.id.clone(), None)).unwrap();
    let friday = s.node("Friday");
    assert_eq!(friday.depth, 2, "inside the folder");
    assert_eq!(friday.kind, "playlist");
    assert_eq!(s.node("Gigs").kind, "folder", "a folder with something in it");
    assert_eq!(s.playlist_rows(&friday.id).len(), 0);

    // Tracks go in, in the order given, and the view numbers them so.
    let (t1, t2, t3) = (track_id(1), track_id(2), track_id(3));
    run(commands::add_tracks_to_playlist(
        s.handle(),
        s.state(),
        friday.id.clone(),
        vec![t3.clone(), t1.clone(), t2.clone()],
        None, None
    ))
    .unwrap();
    let rows = s.playlist_rows(&friday.id);
    assert_eq!(ids(&rows), [t3.as_str(), t1.as_str(), t2.as_str()]);
    assert_eq!(rows.iter().map(|r| r.track_no).collect::<Vec<_>>(), [1, 2, 3]);
    assert_eq!(s.node("Friday").child_count, Some(3), "the tree counts them");

    // The `#` column is the playlist's stored TrackNo, not the row's current
    // visible index. Sorting changes which track is on each line, not its
    // place in the set.
    let (sorted, _) = s.open(ViewSpecDto { sort: "title".into(), descending: true, ..playlist_spec(&friday.id) });
    let rows = s.rows(sorted);
    assert_eq!(ids(&rows), [t3.as_str(), t2.as_str(), t1.as_str()]);
    assert_eq!(rows.iter().map(|r| r.track_no).collect::<Vec<_>>(), [1, 3, 2]);

    // Reordered, and one taken out closes the gap.
    run(commands::reorder_playlist(
        s.handle(),
        s.state(),
        friday.id.clone(),
        vec![t1.clone(), t2.clone(), t3.clone()],
    ))
    .unwrap();
    assert_eq!(ids(&s.playlist_rows(&friday.id)), [t1.as_str(), t2.as_str(), t3.as_str()]);
    run(commands::remove_tracks_from_playlist(s.handle(), s.state(), friday.id.clone(), vec![t2]))
        .unwrap();
    let rows = s.playlist_rows(&friday.id);
    assert_eq!(ids(&rows), [t1.as_str(), t3.as_str()]);
    assert_eq!(rows.iter().map(|r| r.track_no).collect::<Vec<_>>(), [1, 2]);

    // Renamed, then moved up to the root.
    run(commands::rename_playlist(s.handle(), s.state(), friday.id.clone(), "Saturday".into())).unwrap();
    assert!(!s.has_node("Friday"));
    assert_eq!(s.node("Saturday").id, friday.id, "the same list under a new name");
    // No index: appended among the root's children, as it was before there
    // was a place to ask for.
    run(commands::move_playlist(s.handle(), s.state(), friday.id.clone(), ROOT.into(), None))
        .unwrap();
    assert_eq!(s.node("Saturday").depth, 1);

    // And with one, it takes that place: first among them.
    run(commands::move_playlist(s.handle(), s.state(), friday.id.clone(), ROOT.into(), Some(0)))
        .unwrap();
    assert_eq!(s.node("Saturday").depth, 1);

    // Deleted, both of them, and the tree is as it was.
    run(commands::delete_playlist(s.handle(), s.state(), gigs.id)).unwrap();
    assert!(!s.has_node("Gigs"));
    assert!(s.has_node("Saturday"), "deleting the folder it left does not take it");
    run(commands::delete_playlist(s.handle(), s.state(), friday.id)).unwrap();
    assert!(!s.has_node("Saturday"));
    assert_eq!(s.tree().len(), before);
}

#[test]
fn a_deleted_playlist_tree_can_be_undone_and_redone() {
    let s = shell();
    run(commands::create_folder(s.handle(), s.state(), "Sets".into(), ROOT.into(), None)).unwrap();
    let folder = s.node("Sets");
    run(commands::create_playlist(s.handle(), s.state(), "Friday".into(), folder.id.clone(), None)).unwrap();
    let playlist = s.node("Friday");
    let tracks = vec![track_id(0), track_id(1)];
    run(commands::add_tracks_to_playlist(
        s.handle(),
        s.state(),
        playlist.id.clone(),
        tracks.clone(),
        None, None
    )).unwrap();

    let deleted = run(commands::delete_playlist(s.handle(), s.state(), folder.id.clone())).unwrap();
    assert!(deleted.can_undo);
    assert!(!deleted.can_redo);
    assert!(!s.has_node("Sets"));
    assert!(!s.has_node("Friday"));

    let undone = run(commands::undo_edit(s.handle(), s.state())).unwrap();
    // What is left to undo is the add before the delete (#499), then the
    // creations before it (#500).
    assert_eq!(undone.undo_label.as_deref(), Some("Add Tracks to Playlist"));
    assert!(undone.can_redo);
    assert_eq!(s.node("Sets").id, folder.id);
    assert_eq!(s.node("Friday").id, playlist.id);
    assert_eq!(ids(&s.playlist_rows(&playlist.id)), [tracks[0].as_str(), tracks[1].as_str()]);

    let redone = run(commands::redo_edit(s.handle(), s.state())).unwrap();
    assert!(redone.can_undo);
    assert!(!redone.can_redo);
    assert!(!s.has_node("Sets"));
    assert!(!s.has_node("Friday"));
}

/// #426: a folder drop's Replace existing is one step of library history.
/// One Undo takes the new playlist away and gives back the replaced folder
/// with its nested lists, order and tracks; one Redo replaces it again. The
/// history before it stays usable: Undo carries on to the older rename.
#[test]
fn a_folder_drop_replacement_is_one_undo_and_one_redo() {
    let s = shell();
    let tree_ids = |s: &Shell| s.tree().into_iter().map(|n| (n.id, n.depth)).collect::<Vec<_>>();
    run(commands::create_folder(s.handle(), s.state(), "Warm Up".into(), ROOT.into(), None)).unwrap();
    let old = s.node("Warm Up");
    run(commands::create_playlist(s.handle(), s.state(), "Early".into(), old.id.clone(), None)).unwrap();
    let early = s.node("Early");
    let tracks = vec![track_id(3), track_id(1)];
    run(commands::add_tracks_to_playlist(s.handle(), s.state(), early.id.clone(), tracks.clone(), None, None)).unwrap();
    run(commands::rename_playlist(s.handle(), s.state(), early.id.clone(), "Opening".into())).unwrap();
    let before = tree_ids(&s);

    let folder = s._dir.path().join("Warm Up");
    std::fs::create_dir_all(&folder).unwrap();
    write_wav(&folder.join("a.wav"), 1);
    let path = folder.display().to_string();
    let asked =
        run(commands::import_folder_playlist(s.handle(), s.state(), path.clone(), ROOT.into(), None, Some(0), None)).unwrap();
    assert_eq!(asked.conflict.as_deref(), Some(old.id.as_str()));
    let replaced = run(commands::import_folder_playlist(
        s.handle(), s.state(), path, ROOT.into(), Some(old.id.clone()), asked.at, None,
    ))
    .unwrap();
    let made = replaced.playlist.unwrap();
    assert!(!s.has_node("Opening"));
    let after = tree_ids(&s);
    assert_eq!(after[after.iter().position(|(_, depth)| *depth == 1).unwrap()].0, made, "put first");

    let undone = run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(undone.redo_label.as_deref(), Some("Replace Playlist"));
    assert_eq!(undone.undo_label.as_deref(), Some("Rename Playlist"), "older history is kept");
    assert_eq!(tree_ids(&s), before, "the folder, its list and the order are back");
    assert_eq!(ids(&s.playlist_rows(&early.id)), [tracks[0].as_str(), tracks[1].as_str()]);

    let redone = run(commands::redo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(redone.undo_label.as_deref(), Some("Replace Playlist"));
    assert_eq!(tree_ids(&s), after);
    assert_eq!(s.playlist_rows(&made).len(), 1);

    // Undo twice: the replacement, then the rename before it.
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(s.node("Early").id, early.id);
}

/// #426 review: a drop that replaces one folder and imports a new one under
/// the same parent, then a playlist made there later: neither is in the
/// history, yet Undo of the replacement runs, keeps both, and the older
/// history stays reachable behind it.
#[test]
fn a_folder_drop_replacement_undoes_after_newer_siblings() {
    let s = shell();
    run(commands::create_playlist(s.handle(), s.state(), "Warm Up".into(), ROOT.into(), None)).unwrap();
    let old = s.node("Warm Up");
    run(commands::add_tracks_to_playlist(s.handle(), s.state(), old.id.clone(), vec![track_id(2)], None, None)).unwrap();
    run(commands::rename_playlist(s.handle(), s.state(), playlist_id(0), "Renamed".into())).unwrap();

    let dropped = |name: &str| {
        let folder = s._dir.path().join("drop").join(name);
        std::fs::create_dir_all(&folder).unwrap();
        write_wav(&folder.join(format!("{name}.wav")), 1);
        folder.display().to_string()
    };
    let replace = dropped("Warm Up");
    let fresh = dropped("Brand New");
    let asked =
        run(commands::import_folder_playlist(s.handle(), s.state(), replace.clone(), ROOT.into(), None, Some(0), None)).unwrap();
    let replaced = run(commands::import_folder_playlist(
        s.handle(), s.state(), replace, ROOT.into(), Some(old.id.clone()), asked.at, None,
    ))
    .unwrap();
    let made = replaced.playlist.unwrap();
    let new_folder =
        run(commands::import_folder_playlist(s.handle(), s.state(), fresh, ROOT.into(), None, replaced.at, None)).unwrap();
    let new_list = new_folder.playlist.unwrap();
    // Made by another program: since #500 one made here is in the history.
    other_program(&s).create_playlist("Later", ROOT).unwrap();
    run(commands::reload_library(s.handle(), s.state())).unwrap();
    let later = s.node("Later");

    let undone = run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(undone.redo_label.as_deref(), Some("Replace Playlist"));
    assert_eq!(undone.undo_label.as_deref(), Some("Rename Playlist"), "older history is reachable");
    assert_eq!(s.node("Warm Up").id, old.id);
    assert_eq!(ids(&s.playlist_rows(&old.id)), [track_id(2).as_str()]);
    assert!(!s.tree().iter().any(|n| n.id == made));
    assert!(s.tree().iter().any(|n| n.id == new_list), "the drop's new folder stays");
    assert!(s.tree().iter().any(|n| n.id == later.id), "the later playlist stays");

    let redone = run(commands::redo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(redone.undo_label.as_deref(), Some("Replace Playlist"));
    assert!(s.tree().iter().any(|n| n.id == made));
    assert!(!s.tree().iter().any(|n| n.id == old.id));

    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(s.node("Playlist 0").id, playlist_id(0), "the rename before it undone too");
}

/// #426: Undo of a replacement refuses once the new playlist has changed.
/// Since #506 the refused entry leaves the history, so it cannot block the
/// entries older than it.
#[test]
fn a_folder_drop_replacement_refuses_undo_after_its_playlist_changed() {
    let s = shell();
    let folder = s._dir.path().join("Playlist 0");
    std::fs::create_dir_all(&folder).unwrap();
    write_wav(&folder.join("a.wav"), 1);
    let path = folder.display().to_string();
    let replaced = run(commands::import_folder_playlist(
        s.handle(), s.state(), path, ROOT.into(), Some(playlist_id(0)), None, None,
    ))
    .unwrap();
    let made = replaced.playlist.unwrap();
    // Another program adds a track: an add made here is its own Undo (#499).
    let mut other = rbl_db::write::Writer::open(s.location.clone(), s._dir.path().join("other-backups")).unwrap();
    other.disable_automatic_backups();
    other.add_tracks(&made, &[track_id(4)]).unwrap();
    drop(other);
    run(commands::reload_library(s.handle(), s.state())).unwrap();
    let tree_ids = |s: &Shell| s.tree().into_iter().map(|n| (n.id, n.name, n.depth)).collect::<Vec<_>>();
    let tree = tree_ids(&s);

    let error = run(commands::undo_edit(s.handle(), s.state())).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Conflict);
    assert!(error.message.starts_with("Can't undo Replace Playlist:"), "{}", error.message);
    assert_eq!(tree_ids(&s), tree, "nothing written");
    assert_eq!(s.playlist_rows(&made).len(), 2);
    // #506: the refused entry is gone, so it does not block what is older.
    assert_eq!(run(commands::undo_edit(s.handle(), s.state())).unwrap_err().kind, ErrorKind::NotFound);
}

#[test]
fn library_history_names_and_reverses_each_supported_edit() {
    let s = shell();
    run(commands::create_folder(s.handle(), s.state(), "Sets".into(), ROOT.into(), None)).unwrap();
    let folder = s.node("Sets");
    run(commands::create_playlist(s.handle(), s.state(), "Friday".into(), ROOT.into(), None)).unwrap();
    let playlist = s.node("Friday");

    let renamed = run(commands::rename_playlist(
        s.handle(), s.state(), playlist.id.clone(), "Saturday".into(),
    )).unwrap();
    assert_eq!(renamed.undo_label.as_deref(), Some("Rename Playlist"));
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(s.node("Friday").id, playlist.id);
    run(commands::redo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(s.node("Saturday").id, playlist.id);

    let moved = run(commands::move_playlist(
        s.handle(), s.state(), playlist.id.clone(), folder.id.clone(), Some(0),
    )).unwrap();
    assert_eq!(moved.undo_label.as_deref(), Some("Move Playlist"));
    assert_eq!(s.node("Saturday").depth, 2);
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(s.node("Saturday").depth, 1);

    let tracks = vec![track_id(1), track_id(2), track_id(3)];
    run(commands::add_tracks_to_playlist(
        s.handle(), s.state(), playlist.id.clone(), tracks.clone(),
        None, None
    )).unwrap();
    let removed = run(commands::remove_tracks_from_playlist(
        s.handle(), s.state(), playlist.id.clone(), vec![tracks[1].clone()],
    )).unwrap();
    assert_eq!(removed.undo_label.as_deref(), Some("Remove Tracks from Playlist"));
    assert_eq!(ids(&s.playlist_rows(&playlist.id)), [tracks[0].as_str(), tracks[2].as_str()]);
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(ids(&s.playlist_rows(&playlist.id)), [tracks[0].as_str(), tracks[1].as_str(), tracks[2].as_str()]);
    run(commands::redo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(ids(&s.playlist_rows(&playlist.id)), [tracks[0].as_str(), tracks[2].as_str()]);

    let track = track_id(7);
    let edited = run(commands::set_track_rating(s.handle(), s.state(), vec![track.clone()], 4)).unwrap();
    assert_eq!(edited.undo_label.as_deref(), Some("Track Edit"));
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(run(details::track_details(s.state(), track.clone())).unwrap().rating, 0);
    run(commands::redo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(run(details::track_details(s.state(), track.clone())).unwrap().rating, 4);

    let field = run(details::set_track_field(
        s.handle(), s.state(), vec![track.clone()], "title".into(), "Seven".into(), None, None,
    )).unwrap();
    assert_eq!(field.undo_label.as_deref(), Some("Track Edit"));
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(run(details::track_details(s.state(), track.clone())).unwrap().title, "Track 007");
    run(commands::redo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(run(details::track_details(s.state(), track)).unwrap().title, "Seven");
}

/// `parent`'s live children as `(ID, Seq)` in tree order, read from the file.
fn child_seqs(s: &Shell, parent: &str) -> Vec<(String, Option<i64>)> {
    let db = Db::open(s.location.clone(), OpenMode::ReadOnly).unwrap();
    let mut stmt = db
        .connection()
        .prepare("SELECT ID, Seq FROM djmdPlaylist WHERE ParentID = ?1 AND rb_local_deleted = 0 ORDER BY Seq, ID")
        .unwrap();
    stmt.query_map([parent], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
}

/// One column of one playlist row, read from the file.
fn playlist_column(s: &Shell, id: &str, column: &str) -> Option<String> {
    let db = Db::open(s.location.clone(), OpenMode::ReadOnly).unwrap();
    db.connection()
        .query_row(&format!("SELECT {column} FROM djmdPlaylist WHERE ID = ?1"), [id], |r| r.get(0))
        .unwrap()
}

/// Another program (rekordbox, while RBXport stays open) writing the
/// library: nothing in the app hears of it.
fn other_program(s: &Shell) -> rbl_db::write::Writer {
    let mut other = rbl_db::write::Writer::open(s.location.clone(), s._dir.path().join("other-backups")).unwrap();
    other.disable_automatic_backups();
    other
}

fn smart_rule(property: &str, value: &str) -> rbxport_lib::dto::SmartRuleDto {
    rbxport_lib::dto::SmartRuleDto {
        logic: "all".to_owned(),
        conditions: vec![rbxport_lib::dto::SmartConditionDto {
            property: property.to_owned(),
            operator: "11".to_owned(),
            left: value.to_owned(),
            right: String::new(),
            unit: String::new(),
        }],
    }
}

/// #513: a folder and an intelligent playlist made "after" a playlist take
/// that place among its siblings, and Undo/Redo give back the same place.
#[test]
fn folder_and_intelligent_playlist_creation_at_an_index_undo_and_redo_in_place() {
    let s = shell();
    let before = child_seqs(&s, ROOT);

    run(commands::create_folder(s.handle(), s.state(), "Crates".into(), ROOT.into(), Some(1))).unwrap();
    let folder = s.node("Crates");
    let with_folder = child_seqs(&s, ROOT);
    assert_eq!(with_folder[1].0, folder.id, "directly after the first playlist");

    run(commands::create_smart_playlist(
        s.handle(), s.state(), "Sevens".into(), ROOT.into(), smart_rule("name", "7"), Some(2),
    ))
    .unwrap();
    let smart = s.node("Sevens");
    let with_both = child_seqs(&s, ROOT);
    assert_eq!(with_both[2].0, smart.id, "directly after the folder");

    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(child_seqs(&s, ROOT), with_folder, "the run as it was before the smart playlist");
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(child_seqs(&s, ROOT), before, "every sibling's place as it was");
    run(commands::redo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(child_seqs(&s, ROOT), with_folder);
    run(commands::redo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(child_seqs(&s, ROOT), with_both, "the same rows in the same places");

    // Appended when no index is given, as before.
    run(commands::create_folder(s.handle(), s.state(), "Last".into(), ROOT.into(), None)).unwrap();
    let last = s.node("Last");
    assert_eq!(child_seqs(&s, ROOT).last().map(|(id, _)| id.clone()), Some(last.id));
}

/// #500: Create Playlist, Create Folder and Create Intelligent Playlist are
/// one entry each. Undo takes the same row away and gives the siblings back
/// their exact `Seq`; Redo brings the same row back in its place. The older
/// history stays behind them.
#[test]
fn each_creation_is_one_undo_and_one_redo_that_restore_the_exact_tree() {
    let s = shell();
    run(commands::rename_playlist(s.handle(), s.state(), playlist_id(0), "Renamed 500".into())).unwrap();
    let root = child_seqs(&s, ROOT);
    let history = |s: &Shell| commands::current_history(&s.state());

    // A playlist made at a place among the others renumbers the whole run.
    run(commands::create_playlist(s.handle(), s.state(), "Opening".into(), ROOT.into(), Some(0))).unwrap();
    let made = s.node("Opening");
    let after_playlist = child_seqs(&s, ROOT);
    assert_eq!(after_playlist[0].0, made.id, "put first");
    assert_eq!(history(&s).undo_label.as_deref(), Some("Create Playlist"));
    run(commands::create_folder(s.handle(), s.state(), "Crates".into(), ROOT.into(), None)).unwrap();
    let folder = s.node("Crates");
    assert_eq!(history(&s).undo_label.as_deref(), Some("Create Folder"));
    run(commands::create_smart_playlist(s.handle(), s.state(), "Sevens".into(), folder.id.clone(), smart_rule("name", "7"), None))
        .unwrap();
    let smart = s.node("Sevens");
    let smart_list = playlist_column(&s, &smart.id, "SmartList");
    let after_all = child_seqs(&s, ROOT);
    assert_eq!(history(&s).undo_label.as_deref(), Some("Create Intelligent Playlist"));

    let undone = run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(undone.redo_label.as_deref(), Some("Create Intelligent Playlist"));
    assert!(!s.has_node("Sevens"));
    assert!(child_seqs(&s, &folder.id).is_empty());
    let undone = run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(undone.redo_label.as_deref(), Some("Create Folder"));
    assert!(!s.has_node("Crates"));
    assert_eq!(child_seqs(&s, ROOT), after_playlist);
    let undone = run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(undone.redo_label.as_deref(), Some("Create Playlist"));
    assert_eq!(undone.undo_label.as_deref(), Some("Rename Playlist"), "the older history stays");
    assert!(!s.has_node("Opening"));
    assert_eq!(child_seqs(&s, ROOT), root, "the siblings have the Seq they had");

    for _ in 0..3 {
        run(commands::redo_edit(s.handle(), s.state())).unwrap();
    }
    assert_eq!(child_seqs(&s, ROOT), after_all, "the same rows, in the same places");
    assert_eq!(s.node("Opening").id, made.id);
    assert_eq!(s.node("Crates").id, folder.id);
    let smart_again = s.node("Sevens");
    assert_eq!((smart_again.id.as_str(), smart_again.depth), (smart.id.as_str(), 2));
    assert_eq!(playlist_column(&s, &smart.id, "SmartList"), smart_list, "the same rule");
    assert_eq!(s.playlist_rows(&smart.id).len(), 4, "and it lists what it did");
    assert!(!history(&s).can_redo);
}

/// #500, following #506: Undo of a creation never takes away what was put
/// in it since. A playlist given tracks, or a folder given a playlist, by
/// something outside the history is kept with them; only that entry leaves
/// the history, and the older entries still undo.
#[test]
fn undo_of_a_creation_keeps_the_tracks_and_playlists_added_to_it_since() {
    let s = shell();
    run(commands::rename_playlist(s.handle(), s.state(), playlist_id(0), "Renamed 500".into())).unwrap();
    run(commands::create_folder(s.handle(), s.state(), "Crates".into(), ROOT.into(), None)).unwrap();
    let folder = s.node("Crates");
    run(commands::create_playlist(s.handle(), s.state(), "Friday".into(), ROOT.into(), None)).unwrap();
    let playlist = s.node("Friday");

    let mut other = other_program(&s);
    other.add_tracks(&playlist.id, &[track_id(3), track_id(4)]).unwrap();
    let inside = other.create_playlist("Inside", &folder.id).unwrap();
    drop(other);
    run(commands::reload_library(s.handle(), s.state())).unwrap();
    let tree = s.tree().into_iter().map(|n| (n.id, n.depth)).collect::<Vec<_>>();

    let error = run(commands::undo_edit(s.handle(), s.state())).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Conflict);
    assert_eq!(
        error.message,
        "Can't undo Create Playlist: tracks have been added to the playlist since. The newer change was kept."
    );
    assert_eq!(ids(&s.playlist_rows(&playlist.id)), [track_id(3).as_str(), track_id(4).as_str()]);

    let error = run(commands::undo_edit(s.handle(), s.state())).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Conflict);
    assert_eq!(
        error.message,
        "Can't undo Create Folder: playlists have been added to the folder since. The newer change was kept."
    );
    assert_eq!(s.tree().into_iter().map(|n| (n.id, n.depth)).collect::<Vec<_>>(), tree, "nothing written");
    assert!(s.tree().iter().any(|n| n.id == inside));

    let undone = run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert!(!undone.can_undo, "only the refused entries left the history");
    assert_eq!(s.node("Playlist 0").id, playlist_id(0), "the older rename still undoes");
}

/// #500: a creation renamed or moved outside the history is kept as it is,
/// and Redo of one whose folder has gone since is refused.
#[test]
fn undo_and_redo_of_a_creation_refuse_a_playlist_changed_since() {
    let s = shell();
    run(commands::create_playlist(s.handle(), s.state(), "Friday".into(), ROOT.into(), None)).unwrap();
    let playlist = s.node("Friday");
    other_program(&s).rename(&playlist.id, "Saturday").unwrap();
    let error = run(commands::undo_edit(s.handle(), s.state())).unwrap_err();
    assert_eq!(error.message, "Can't undo Create Playlist: the playlist has been renamed since. The newer change was kept.");
    assert_eq!(child_seqs(&s, ROOT).iter().filter(|(id, _)| *id == playlist.id).count(), 1, "kept");

    run(commands::create_folder(s.handle(), s.state(), "Crates".into(), ROOT.into(), None)).unwrap();
    let folder = s.node("Crates");
    run(commands::create_playlist(s.handle(), s.state(), "Inside".into(), folder.id.clone(), None)).unwrap();
    let inside = s.node("Inside");
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    other_program(&s).delete_playlist(&folder.id).unwrap();
    let error = run(commands::redo_edit(s.handle(), s.state())).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Conflict);
    assert_eq!(
        error.message,
        "Can't redo Create Playlist: the folder it was made in is no longer there. The newer change was kept."
    );
    assert!(child_seqs(&s, &folder.id).iter().all(|(id, _)| *id != inside.id), "not brought back under a deleted folder");
}

/// #500: Edit Intelligent Playlist and Add Artwork on a playlist are one
/// entry each that give back the exact rule text and image reference; the
/// copied image stays on disk. A rule changed since outside the history is
/// kept.
#[test]
fn a_rule_edit_and_playlist_artwork_undo_to_the_exact_previous_values() {
    let s = shell();
    run(commands::create_smart_playlist(s.handle(), s.state(), "Sevens".into(), ROOT.into(), smart_rule("name", "7"), None)).unwrap();
    let smart = s.node("Sevens");
    let first = playlist_column(&s, &smart.id, "SmartList");
    run(commands::set_smart_rule(s.handle(), s.state(), smart.id.clone(), smart_rule("name", "8"))).unwrap();
    let second = playlist_column(&s, &smart.id, "SmartList");
    assert_ne!(first, second);
    assert_eq!(commands::current_history(&s.state()).undo_label.as_deref(), Some("Edit Intelligent Playlist"));

    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(playlist_column(&s, &smart.id, "SmartList"), first, "the exact rule text");
    assert_eq!(s.node("Sevens").id, smart.id, "the playlist stays: only the rule was undone");
    run(commands::redo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(playlist_column(&s, &smart.id, "SmartList"), second);

    let image = s._dir.path().join("cover-500.png");
    std::fs::write(&image, b"\x89PNG not really").unwrap();
    let before = playlist_column(&s, &playlist_id(1), "ImagePath");
    run(details::add_playlist_artwork(s.handle(), s.state(), playlist_id(1), image.display().to_string())).unwrap();
    let after = playlist_column(&s, &playlist_id(1), "ImagePath").expect("an image reference");
    assert_eq!(commands::current_history(&s.state()).undo_label.as_deref(), Some("Add Artwork"));
    let filed = s.location.share_root.join(after.trim_start_matches('/'));
    assert!(filed.is_file());
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(playlist_column(&s, &playlist_id(1), "ImagePath"), before, "the exact previous reference");
    assert!(filed.is_file(), "the copied image stays, as track artwork Undo leaves it");
    run(commands::redo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(playlist_column(&s, &playlist_id(1), "ImagePath").as_deref(), Some(after.as_str()));

    // Undo the artwork again, then the rule, after rekordbox changed the rule.
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    other_program(&s).set_smart_list(&smart.id, "<NODE Id=\"1\" LogicalOperator=\"1\"/>").unwrap();
    let error = run(commands::undo_edit(s.handle(), s.state())).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Conflict);
    assert_eq!(
        error.message,
        "Can't undo Edit Intelligent Playlist: the playlist's rule has changed since. The newer change was kept."
    );
    assert_eq!(playlist_column(&s, &smart.id, "SmartList").as_deref(), Some("<NODE Id=\"1\" LogicalOperator=\"1\"/>"));
}

#[test]
fn removing_from_collection_is_permanent_and_clears_history() {
    let s = shell();
    let track = track_id(5);
    run(commands::set_track_rating(s.handle(), s.state(), vec![track.clone()], 3)).unwrap();
    run(commands::remove_from_collection(s.handle(), s.state(), vec![track])).unwrap();
    let error = run(commands::undo_edit(s.handle(), s.state())).unwrap_err();
    assert_eq!(error.kind, ErrorKind::NotFound);
}

/// #427: an import writes outside the library history, so like any other
/// unrecorded edit it ends the redo branch: Redo after it would put back a
/// value over what it wrote. Undo of the edits before it stays.
#[test]
fn an_import_ends_the_redo_branch_and_keeps_undo() {
    let s = shell();
    let track = track_id(7);
    run(commands::set_track_rating(s.handle(), s.state(), vec![track.clone()], 4)).unwrap();
    run(commands::set_track_rating(s.handle(), s.state(), vec![track.clone()], 5)).unwrap();
    let undone = run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert!(undone.can_redo);

    let audio = write_wav(&s._dir.path().join("Issue 427.wav"), 1);
    let report = run(commands::import_files(s.handle(), s.state(), vec![audio.display().to_string()])).unwrap();
    assert_eq!(report.imported, 1);

    let error = run(commands::redo_edit(s.handle(), s.state())).unwrap_err();
    assert_eq!(error.kind, ErrorKind::NotFound, "the import ended the redo branch");
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(run(details::track_details(s.state(), track)).unwrap().rating, 0);
}

/// #506: a cue edit ends the redo branch; since #504 it does so as a
/// recorded edit, its own entry on top of the Undo that stays.
#[test]
fn a_cue_edit_ends_the_redo_branch_and_keeps_undo() {
    let s = shell();
    let track = track_id(7);
    run(commands::set_track_rating(s.handle(), s.state(), vec![track.clone()], 4)).unwrap();
    run(commands::set_track_rating(s.handle(), s.state(), vec![track.clone()], 5)).unwrap();
    assert!(run(commands::undo_edit(s.handle(), s.state())).unwrap().can_redo);

    // Opening the library for a write that changes nothing is no edit.
    s.state().write(|_| Ok(())).unwrap();
    let redone = run(commands::redo_edit(s.handle(), s.state())).expect("a write that changed nothing leaves Redo");
    assert_eq!(run(details::track_details(s.state(), track.clone())).unwrap().rating, 5);
    assert!(!redone.can_redo);
    assert!(run(commands::undo_edit(s.handle(), s.state())).unwrap().can_redo, "Redo offered again before the cue edit");
    run(cues::add_cue(s.handle(), s.state(), track.clone(), CueKind::Memory, 1_000)).unwrap();

    let error = run(commands::redo_edit(s.handle(), s.state())).unwrap_err();
    assert_eq!(error.kind, ErrorKind::NotFound, "the cue edit ended the redo branch");
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert!(run(commands::track_cues(s.state(), track.clone())).unwrap().is_empty(), "the cue edit undoes first");
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(run(details::track_details(s.state(), track)).unwrap().rating, 0);
}

/// #506: a write by another program while RBXport stays open (rekordbox
/// takes the file back between edits) is not seen here, so it cannot end
/// the redo branch. Redo over it is refused instead: the newer value is
/// kept, and the rest of the history stays usable.
#[test]
fn redo_refuses_a_rating_changed_by_another_program_and_keeps_the_rest() {
    let s = shell();
    let track = track_id(7);
    run(commands::rename_playlist(s.handle(), s.state(), playlist_id(0), "Renamed 506".into())).unwrap();
    run(commands::set_track_rating(s.handle(), s.state(), vec![track.clone()], 4)).unwrap();
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(run(details::track_details(s.state(), track.clone())).unwrap().rating, 0);

    // Another program sets 2: written straight to the file, not through
    // the app, so nothing here hears of it.
    let mut other = rbl_db::write::Writer::open(s.location.clone(), s._dir.path().join("other-backups")).unwrap();
    other.disable_automatic_backups();
    other.set_rating(&track, 2).unwrap();
    drop(other);

    let error = run(commands::redo_edit(s.handle(), s.state())).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Conflict);
    assert_eq!(error.message, "Can't redo Track Edit: the track has changed since. The newer change was kept.");
    assert_eq!(run(details::track_details(s.state(), track)).unwrap().rating, 2, "the newer rating is kept");
    assert_eq!(run(commands::redo_edit(s.handle(), s.state())).unwrap_err().kind, ErrorKind::NotFound);
    let undone = run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert!(!undone.can_undo);
    assert_eq!(s.node("Playlist 0").id, playlist_id(0), "the unrelated rename still undoes");
}

/// Gives a WAV the RIFF INFO tags Reload Tag reads a WAV's from (#503).
fn tag_wav(path: &Path, items: &[(lofty::prelude::ItemKey, &str)]) {
    use lofty::config::WriteOptions;
    use lofty::prelude::TagExt;
    use lofty::tag::{Tag, TagType};

    let mut tag = Tag::new(TagType::RiffInfo);
    for (key, value) in items {
        tag.insert_text(key.clone(), (*value).to_owned());
    }
    tag.save_to_path(path, WriteOptions::default()).unwrap();
}

/// Imports fresh WAVs named `names` through the app, returning each file
/// and its track id.
fn import_wavs(s: &Shell, names: &[&str]) -> Vec<(PathBuf, String)> {
    let files: Vec<PathBuf> = names.iter().map(|name| write_wav(&s._dir.path().join(format!("{name}.wav")), 1)).collect();
    let report = run(commands::import_files(
        s.handle(), s.state(), files.iter().map(|f| f.display().to_string()).collect(),
    )).unwrap();
    assert_eq!(report.imported as usize, files.len(), "{:?}", report.skipped);
    files.into_iter().zip(report.tracks.into_iter().map(|t| t.id)).collect()
}

/// The columns Reload Tag writes, as stored (#503): references by id.
type TagRow = (String, Option<String>, Option<String>, Option<String>, Option<i64>, Option<i64>);

fn tag_row(s: &Shell, id: &str) -> TagRow {
    let db = Db::open(s.location.clone(), OpenMode::ReadOnly).unwrap();
    db.connection()
        .query_row(
            "SELECT Title, Commnt, ArtistID, GenreID, TrackNo, Rating FROM djmdContent WHERE ID = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .unwrap()
}

/// #503: Reload Tag over a selection is one "Track Edit". Undo puts back
/// every value it replaced, the hand-edited title and the old artist and
/// genre ids included, and Redo the files' values; fields Reload Tag does
/// not write, and the entries before it, are left alone.
#[test]
fn reload_tag_over_a_selection_is_one_undo_and_one_redo() {
    let s = shell();
    let tracks = import_wavs(&s, &["Reload 503 A", "Reload 503 B"]);
    let (a, b) = (tracks[0].1.clone(), tracks[1].1.clone());
    run(details::set_track_field(s.handle(), s.state(), vec![a.clone()], "title".into(), "Typed by hand".into(), None, None)).unwrap();
    run(commands::set_track_rating(s.handle(), s.state(), vec![b.clone()], 4)).unwrap();
    let before = (tag_row(&s, &a), tag_row(&s, &b));
    assert_eq!(before.0.0, "Typed by hand");

    use lofty::prelude::ItemKey;
    for (file, title) in [(&tracks[0].0, "File A"), (&tracks[1].0, "File B")] {
        tag_wav(file, &[(ItemKey::TrackTitle, title), (ItemKey::TrackArtist, "Artist 503"), (ItemKey::Genre, "Genre 503"),
            (ItemKey::Comment, "note 503"), (ItemKey::TrackNumber, "5")]);
    }
    run(commands::reload_tags(s.handle(), s.state(), vec![a.clone(), b.clone()])).unwrap();
    let after = (tag_row(&s, &a), tag_row(&s, &b));
    assert_eq!((after.0.0.as_str(), after.1.0.as_str()), ("File A", "File B"));
    assert!(after.0.2.is_some() && after.0.2 == after.1.2, "both point at the one new artist row");
    assert_eq!(after.1.5, Some(4), "Reload Tag does not touch the rating");
    let history = commands::current_history(&s.state());
    assert_eq!(history.undo_label.as_deref(), Some("Track Edit"));
    assert!(!history.can_redo);

    let undone = run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!((tag_row(&s, &a), tag_row(&s, &b)), before, "one Undo puts back both tracks, ids included");
    assert!(undone.can_undo && undone.can_redo);
    // Redo must use the values captured at Reload Tag time, even when the
    // audio file's tags have changed since Undo.
    tag_wav(&tracks[0].0, &[(ItemKey::TrackTitle, "Changed after Undo")]);
    let audio_before_redo = std::fs::read(&tracks[0].0).unwrap();
    let redone = run(commands::redo_edit(s.handle(), s.state())).unwrap();
    assert_eq!((tag_row(&s, &a), tag_row(&s, &b)), after, "Redo writes the files' values again");
    assert_eq!(std::fs::read(&tracks[0].0).unwrap(), audio_before_redo, "Redo does not rewrite audio tags");
    assert!(!redone.can_redo);

    // The entries before it are still there, in order.
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(tag_row(&s, &b).5, Some(0), "the rating undoes next");
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(tag_row(&s, &a).0, "Reload 503 A", "then the typed title");

    // A reload that finds nothing new records nothing.
    let redo_label = commands::current_history(&s.state()).redo_label;
    tag_wav(&tracks[1].0, &[]);
    run(commands::reload_tags(s.handle(), s.state(), vec![b.clone()])).unwrap();
    let history = commands::current_history(&s.state());
    assert!(!history.can_undo, "nothing changed, nothing to undo");
    assert_eq!(history.redo_label, redo_label, "and the redo branch is kept");
}

/// #503 under #506: a value changed since the reload, by another program,
/// is kept; the Undo or Redo is refused without writing to any track of the
/// selection, only that entry is dropped, and older history still works.
#[test]
fn reload_tag_undo_and_redo_refuse_a_track_changed_since() {
    use lofty::prelude::ItemKey;

    let s = shell();
    let tracks = import_wavs(&s, &["Conflict 503 A", "Conflict 503 B"]);
    let (a, b) = (tracks[0].1.clone(), tracks[1].1.clone());
    run(commands::set_track_rating(s.handle(), s.state(), vec![a.clone()], 2)).unwrap();
    for (file, _) in &tracks {
        tag_wav(file, &[(ItemKey::TrackTitle, "Reloaded 503"), (ItemKey::Genre, "Genre 503")]);
    }
    run(commands::reload_tags(s.handle(), s.state(), vec![a.clone(), b.clone()])).unwrap();
    let reloaded_a = tag_row(&s, &a);

    let mut other = other_program(&s);
    other.set_field(&b, rbl_db::write::TrackField::Title, "Newer title").unwrap();
    drop(other);
    let error = run(commands::undo_edit(s.handle(), s.state())).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Conflict);
    assert_eq!(error.message, "Can't undo Track Edit: the track has changed since. The newer change was kept.");
    assert_eq!(tag_row(&s, &a), reloaded_a, "nothing written to the other track either");
    assert_eq!(tag_row(&s, &b).0, "Newer title", "the newer change is kept");
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(tag_row(&s, &a).5, Some(0), "the rating before it still undoes");

    // Redo the other way round: both titles typed over, reload again,
    // undo, then a newer change to the first track.
    run(details::set_track_field(s.handle(), s.state(), vec![a.clone()], "title".into(), "Typed A".into(), None, None)).unwrap();
    run(commands::reload_tags(s.handle(), s.state(), vec![a.clone(), b.clone()])).unwrap();
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!((tag_row(&s, &a).0.as_str(), tag_row(&s, &b).0.as_str()), ("Typed A", "Newer title"));
    let mut other = other_program(&s);
    other.set_field(&a, rbl_db::write::TrackField::Title, "Other A").unwrap();
    drop(other);
    let error = run(commands::redo_edit(s.handle(), s.state())).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Conflict);
    assert_eq!(error.message, "Can't redo Track Edit: the track has changed since. The newer change was kept.");
    assert_eq!(tag_row(&s, &a).0, "Other A", "the newer change is kept");
    assert_eq!(tag_row(&s, &b).0, "Newer title", "nothing redone on the other track");
    let history = commands::current_history(&s.state());
    assert!(!history.can_redo);
    assert_eq!(history.undo_label.as_deref(), Some("Track Edit"), "the typed title still undoes");
}

/// #503: a track whose file cannot be read stops Reload Tag, and the tracks
/// before it are put back, so there is never a half-reloaded selection with
/// nothing in the history to take it back.
#[test]
fn reload_tag_that_fails_partway_changes_no_track_and_records_nothing() {
    use lofty::prelude::ItemKey;

    let s = shell();
    let tracks = import_wavs(&s, &["Partway 503 A", "Partway 503 B"]);
    let (a, b) = (tracks[0].1.clone(), tracks[1].1.clone());
    tag_wav(&tracks[0].0, &[(ItemKey::TrackTitle, "Would change")]);
    std::fs::remove_file(&tracks[1].0).unwrap();
    let before = tag_row(&s, &a);
    let history = commands::current_history(&s.state());

    assert!(run(commands::reload_tags(s.handle(), s.state(), vec![a.clone(), b])).is_err());
    assert_eq!(tag_row(&s, &a), before, "the first track is put back");
    let now = commands::current_history(&s.state());
    assert_eq!((now.can_undo, now.undo_label), (history.can_undo, history.undo_label));
}

/// #499: one Add Tracks to Playlist, sent a slice at a time under one
/// transaction, is one Undo; Undo and Redo give back the exact order.
#[test]
fn an_add_sent_in_slices_is_one_undo_and_one_redo() {
    let s = shell();
    run(commands::create_playlist(s.handle(), s.state(), "Set 499".into(), ROOT.into(), None)).unwrap();
    let list = s.node("Set 499").id;
    let order = |s: &Shell| s.playlist_rows(&list).iter().map(|r| (r.id.clone(), r.track_no)).collect::<Vec<_>>();
    run(commands::add_tracks_to_playlist(s.handle(), s.state(), list.clone(), vec![track_id(5)], None, None)).unwrap();
    let before = order(&s);

    let job = Some("add-499".to_owned());
    run(commands::add_tracks_to_playlist(s.handle(), s.state(), list.clone(), vec![track_id(1), track_id(2)], None, job.clone())).unwrap();
    run(commands::add_tracks_to_playlist(s.handle(), s.state(), list.clone(), vec![track_id(3)], None, job)).unwrap();
    let after = order(&s);
    assert_eq!(after.len(), 4);
    let history = commands::current_history(&s.state());
    assert_eq!(history.undo_label.as_deref(), Some("Add Tracks to Playlist"));

    let undone = run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(order(&s), before, "both slices undone at once");
    assert_eq!(undone.undo_label.as_deref(), Some("Add Tracks to Playlist"), "the earlier add is its own entry");
    assert_eq!(undone.redo_label.as_deref(), Some("Add Tracks to Playlist"));
    run(commands::redo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(order(&s), after);

    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert!(order(&s).is_empty());
}

/// #499: an add with duplicates allowed undoes only the copies it added.
#[test]
fn undo_of_an_add_with_duplicates_leaves_the_tracks_already_there() {
    let s = shell();
    run(commands::create_playlist(s.handle(), s.state(), "Dupes 499".into(), ROOT.into(), None)).unwrap();
    let list = s.node("Dupes 499").id;
    let order = |s: &Shell| s.playlist_rows(&list).iter().map(|r| (r.id.clone(), r.track_no)).collect::<Vec<_>>();
    run(commands::add_tracks_to_playlist(s.handle(), s.state(), list.clone(), vec![track_id(1), track_id(2)], None, None)).unwrap();
    let before = order(&s);
    run(commands::add_tracks_to_playlist(s.handle(), s.state(), list.clone(), vec![track_id(2), track_id(1)], Some(true), None)).unwrap();
    assert_eq!(order(&s).len(), 4);
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(order(&s), before);
    run(commands::redo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(ids(&s.playlist_rows(&list)), [track_id(1), track_id(2), track_id(2), track_id(1)]);

    // Without duplicates the same tracks add nothing, and nothing is recorded.
    let history = commands::current_history(&s.state());
    run(commands::add_tracks_to_playlist(s.handle(), s.state(), list.clone(), vec![track_id(1)], None, None)).unwrap();
    let unchanged = commands::current_history(&s.state());
    assert_eq!((unchanged.can_undo, unchanged.undo_label), (history.can_undo, history.undo_label));
}

#[test]
fn playlist_add_reports_only_stored_visible_membership() {
    let s = shell_with_shape(Shape { tracks: 1, playlists: 2, tracks_per_playlist: 0, history_sessions: 0, start_usn: 1000 });
    let playlist = playlist_id(0);
    let track = track_id(0);
    assert!(s.playlist_rows(&playlist).is_empty());
    assert!(run(commands::playlist_duplicates(s.state(), playlist.clone(), vec![track.clone()])).unwrap().is_empty());

    let result = run(commands::add_tracks_to_playlist(s.handle(), s.state(), playlist.clone(), vec![track.clone(), track.clone()], None, None)).unwrap();
    assert_eq!(result.added, 1, "two attempted IDs made one membership");
    assert_eq!(ids(&s.playlist_rows(&playlist)), [track.as_str()]);
    assert_eq!(run(commands::playlist_duplicates(s.state(), playlist.clone(), vec![track.clone()])).unwrap(), [track.as_str()]);
    let other_playlist = playlist_id(1);
    assert!(run(commands::playlist_duplicates(s.state(), other_playlist.clone(), vec![track.clone()])).unwrap().is_empty());
    assert!(s.playlist_rows(&other_playlist).is_empty());
    let (_, filtered_count) = s.open(ViewSpecDto { query: "no matching track".into(), ..playlist_spec(&playlist) });
    assert_eq!(filtered_count, 0, "search can hide a stored playlist member");
    assert_eq!(run(commands::playlist_duplicates(s.state(), playlist.clone(), vec![track.clone()])).unwrap(), [track.as_str()],
        "duplicate detection considers the whole selected playlist, not its filtered view");
    let (_, unfiltered_count) = s.open(playlist_spec(&playlist));
    assert_eq!(unfiltered_count, 1, "clearing search reveals the stored member");
    let db = Db::open(s.location.clone(), OpenMode::ReadOnly).unwrap();
    let stored: i64 = db.connection().query_row(
        "SELECT COUNT(*) FROM djmdSongPlaylist WHERE PlaylistID = ?1 AND ContentID = ?2 AND rb_local_deleted = 0",
        rusqlite::params![playlist, track], |row| row.get(0),
    ).unwrap();
    assert_eq!(stored, 1);
    let invalid = run(commands::add_tracks_to_playlist(s.handle(), s.state(), playlist.clone(), vec!["999999".into()], None, None)).unwrap_err();
    assert_eq!(invalid.kind, ErrorKind::Conflict);
    assert_eq!(ids(&s.playlist_rows(&playlist)), [track.as_str()]);
}

#[test]
fn a_cross_playlist_append_is_visible_at_position_88_after_a_fresh_library_read() {
    let s = shell_with_shape(Shape { tracks: 88, playlists: 2, tracks_per_playlist: 0, history_sessions: 0, start_usn: 1000 });
    let source = playlist_id(0);
    let destination = playlist_id(1);
    let copied = track_id(87);
    let initial: Vec<_> = (0..87).map(track_id).collect();
    run(commands::add_tracks_to_playlist(s.handle(), s.state(), destination.clone(), initial, None, None)).unwrap();
    run(commands::add_tracks_to_playlist(s.handle(), s.state(), source.clone(), vec![copied.clone()], None, None)).unwrap();
    assert_eq!(s.playlist_rows(&destination).len(), 87);
    assert!(run(commands::playlist_duplicates(s.state(), destination.clone(), vec![copied.clone()])).unwrap().is_empty());
    let added = run(commands::add_tracks_to_playlist(s.handle(), s.state(), destination.clone(), vec![copied.clone()], None, None)).unwrap();
    assert_eq!(added.added, 1);
    let rows = s.playlist_rows(&destination);
    assert_eq!(rows.len(), 88);
    assert_eq!((&rows[87].id, rows[87].track_no), (&copied, 88));
    assert_eq!(ids(&s.playlist_rows(&source)), [copied.as_str()], "copying does not remove source membership");
    let title = rows[87].title.clone();
    let (searched, _) = s.open(ViewSpecDto { query: title.clone(), ..playlist_spec(&destination) });
    assert!(s.rows(searched).iter().any(|row| row.id == copied && row.track_no == 88));

    // Discard the command's live index and rebuild from an independent
    // read-only database connection, as a subsequent app start would.
    let db = Db::open(s.location.clone(), OpenMode::ReadOnly).unwrap();
    let (reopened, _) = rbl_index::load(&db).unwrap();
    let destination_index = reopened.playlists().index_of(destination.parse().unwrap()).unwrap();
    let spec = rbl_index::ViewSpec { source: rbl_index::TrackSource::Playlist(destination_index),
        sort: rbl_index::SortColumn::TrackNo, descending: false, query: String::new(), filter: Default::default() };
    let view = reopened.open_view(&spec);
    assert_eq!(view.len(), 88);
    assert_eq!(reopened.ids[view.rows[87] as usize].to_string(), copied);
    assert_eq!(view.track_no_at(87), 88);
    let narrowed = reopened.open_view(&rbl_index::ViewSpec { query: title, ..spec });
    let at = narrowed.rows.iter().position(|row| reopened.ids[*row as usize].to_string() == copied).unwrap();
    assert_eq!(narrowed.track_no_at(at), 88);
}

/// #499: a reorder, and Renumber Track Order, which comes the same way, is
/// one Undo that puts the old order back; Redo the new one.
#[test]
fn a_reorder_is_one_undo_and_one_redo() {
    let s = shell();
    run(commands::create_playlist(s.handle(), s.state(), "Order 499".into(), ROOT.into(), None)).unwrap();
    let list = s.node("Order 499").id;
    let tracks = vec![track_id(1), track_id(2), track_id(3)];
    run(commands::add_tracks_to_playlist(s.handle(), s.state(), list.clone(), tracks.clone(), None, None)).unwrap();
    run(commands::reorder_playlist(s.handle(), s.state(), list.clone(), vec![track_id(3), track_id(1), track_id(2)])).unwrap();
    assert_eq!(ids(&s.playlist_rows(&list)), [track_id(3), track_id(1), track_id(2)]);
    assert_eq!(commands::current_history(&s.state()).undo_label.as_deref(), Some("Reorder Playlist"));

    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    let rows = s.playlist_rows(&list);
    assert_eq!(ids(&rows), tracks.iter().map(String::as_str).collect::<Vec<_>>());
    assert_eq!(rows.iter().map(|r| r.track_no).collect::<Vec<_>>(), [1, 2, 3]);
    run(commands::redo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(ids(&s.playlist_rows(&list)), [track_id(3), track_id(1), track_id(2)]);
}

/// #499, #506: Undo of an add or a reorder over a playlist another program
/// changed since is refused; the newer tracks stay and so does the rest of
/// the history.
#[test]
fn undo_of_an_add_or_reorder_refuses_a_playlist_changed_since() {
    let s = shell();
    run(commands::create_playlist(s.handle(), s.state(), "Clash 499".into(), ROOT.into(), None)).unwrap();
    let list = s.node("Clash 499").id;
    run(commands::rename_playlist(s.handle(), s.state(), playlist_id(0), "Renamed 499".into())).unwrap();
    run(commands::add_tracks_to_playlist(s.handle(), s.state(), list.clone(), vec![track_id(1), track_id(2)], None, None)).unwrap();
    run(commands::reorder_playlist(s.handle(), s.state(), list.clone(), vec![track_id(2), track_id(1)])).unwrap();

    let outside = |track: String| {
        let mut other = rbl_db::write::Writer::open(s.location.clone(), s._dir.path().join("other-backups")).unwrap();
        other.disable_automatic_backups();
        other.add_tracks(&list, &[track]).unwrap();
    };
    outside(track_id(3));
    let error = run(commands::undo_edit(s.handle(), s.state())).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Conflict);
    assert_eq!(error.message, "Can't undo Reorder Playlist: the playlist's tracks have changed since. The newer change was kept.");
    let error = run(commands::undo_edit(s.handle(), s.state())).unwrap_err();
    assert_eq!(error.message, "Can't undo Add Tracks to Playlist: the playlist's tracks have changed since. The newer change was kept.");
    run(commands::reload_library(s.handle(), s.state())).unwrap();
    assert_eq!(ids(&s.playlist_rows(&list)), [track_id(2), track_id(1), track_id(3)], "the newer track is kept");

    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(s.node("Playlist 0").id, playlist_id(0), "the unrelated rename still undoes");
}

/// A rekordbox XML document over `files` (`TrackID` 1..N, named by
/// `names`) with one top-level playlist per `(name, keys)`.
fn xml_doc_501(files: &[PathBuf], names: &[&str], lists: &[(&str, &[usize])]) -> String {
    let location = |p: &Path| format!("file://localhost{}", p.to_string_lossy().replace(' ', "%20"));
    let tracks: String = files
        .iter()
        .zip(names)
        .enumerate()
        .map(|(i, (file, name))| format!(r#"<TRACK TrackID="{}" Name="{name}" Location="{}"/>"#, i + 1, location(file)))
        .collect();
    let nodes: String = lists
        .iter()
        .map(|(name, keys)| {
            let members: String = keys.iter().map(|k| format!(r#"<TRACK Key="{k}"/>"#)).collect();
            format!(r#"<NODE Name="{name}" Type="1" KeyType="0" Entries="{}">{members}</NODE>"#, keys.len())
        })
        .collect();
    format!(
        r#"<?xml version="1.0"?><DJ_PLAYLISTS Version="1.0.0"><COLLECTION Entries="{}">{tracks}</COLLECTION>
        <PLAYLISTS><NODE Type="0" Name="ROOT" Count="{}">{nodes}</NODE></PLAYLISTS></DJ_PLAYLISTS>"#,
        files.len(),
        lists.len(),
    )
}

/// A playlist's live membership row ids, in order, read from the database:
/// Undo must bring back these rows themselves, not lookalikes.
fn membership_rows(s: &Shell, playlist: &str) -> Vec<String> {
    let db = Db::open(s.location.clone(), OpenMode::ReadOnly).unwrap();
    let mut stmt = db
        .connection()
        .prepare("SELECT ID FROM djmdSongPlaylist WHERE PlaylistID = ?1 AND rb_local_deleted = 0 ORDER BY TrackNo")
        .unwrap();
    stmt.query_map([playlist], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
}

const REPLACE_501: &str = "Replace Playlist Contents";

/// #501: an XML import that replaces several playlists is one Undo step.
/// Undo puts back every replaced playlist's own membership rows in their
/// old order; Redo the file's. The track and the list the import added
/// stay, an unchanged list is not part of it, and the history before it
/// (a Remove Tracks from Playlist on a replaced list, a rename) still
/// undoes behind it.
#[test]
fn an_xml_import_that_replaces_lists_is_one_undo_and_one_redo() {
    let s = shell();
    let names = ["One", "Two", "Three", "Four"];
    let audio: Vec<PathBuf> =
        names.iter().map(|n| write_wav(&s._dir.path().join(format!("{n} 501.wav")), 1)).collect();
    let file = s._dir.path().join("collection-501.xml");
    std::fs::write(&file, xml_doc_501(&audio[..3], &names[..3], &[
        ("A 501", &[1, 2]),
        ("B 501", &[3, 1]),
        ("Same 501", &[2]),
    ])).unwrap();
    let path = file.display().to_string();
    let first = run(commands::import_xml(s.handle(), s.state(), path.clone(), None)).unwrap();
    assert_eq!((first.imported, first.playlists), (3, 3));
    let id_of = |title: &str| first.tracks.iter().find(|t| t.title == title).unwrap().id.clone();
    let (one, two, three) = (id_of("One"), id_of("Two"), id_of("Three"));
    let (a, b, same) = (s.node("A 501").id, s.node("B 501").id, s.node("Same 501").id);

    run(commands::rename_playlist(s.handle(), s.state(), playlist_id(0), "Renamed 501".into())).unwrap();
    run(commands::remove_tracks_from_playlist(s.handle(), s.state(), b.clone(), vec![one.clone()])).unwrap();
    let before = (membership_rows(&s, &a), membership_rows(&s, &b), membership_rows(&s, &same));
    assert_eq!(ids(&s.playlist_rows(&b)), [three.as_str()]);

    // The next export: A reordered with a new track, B emptied of nothing
    // but given "One" back, Same as it was, and a new list.
    std::fs::write(&file, xml_doc_501(&audio, &names, &[
        ("A 501", &[2, 4, 1]),
        ("B 501", &[1, 3]),
        ("Same 501", &[2]),
        ("New 501", &[4]),
    ])).unwrap();
    let asked = run(commands::import_xml(s.handle(), s.state(), path.clone(), None)).unwrap();
    assert_eq!(asked.same_named, vec!["A 501", "B 501", "Same 501"]);
    let replaced = run(commands::import_xml(s.handle(), s.state(), path, Some(true))).unwrap();
    assert_eq!((replaced.imported, replaced.playlists), (1, 1));
    let four = replaced.tracks[0].id.clone();
    let new = s.node("New 501").id;
    let history = commands::current_history(&s.state());
    assert_eq!(history.undo_label.as_deref(), Some(REPLACE_501));
    assert!(!history.can_redo);
    assert_eq!(ids(&s.playlist_rows(&a)), [two.as_str(), four.as_str(), one.as_str()]);
    assert_eq!(ids(&s.playlist_rows(&b)), [one.as_str(), three.as_str()]);
    let after = (membership_rows(&s, &a), membership_rows(&s, &b), membership_rows(&s, &same));
    assert_eq!(after.2, before.2, "an unchanged list is not rewritten");

    let undone = run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(undone.redo_label.as_deref(), Some(REPLACE_501));
    assert_eq!(undone.undo_label.as_deref(), Some("Remove Tracks from Playlist"), "older history is kept");
    assert_eq!((membership_rows(&s, &a), membership_rows(&s, &b), membership_rows(&s, &same)), before);
    assert_eq!(ids(&s.playlist_rows(&a)), [one.as_str(), two.as_str()]);
    assert_eq!(ids(&s.playlist_rows(&b)), [three.as_str()]);
    assert_eq!(ids(&s.playlist_rows(&new)), [four.as_str()], "the new list stays");
    assert!(run(details::track_details(s.state(), four.clone())).is_ok(), "the imported track stays");

    let redone = run(commands::redo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(redone.undo_label.as_deref(), Some(REPLACE_501));
    assert!(!redone.can_redo);
    assert_eq!((membership_rows(&s, &a), membership_rows(&s, &b), membership_rows(&s, &same)), after);
    assert_eq!(ids(&s.playlist_rows(&a)), [two.as_str(), four.as_str(), one.as_str()]);

    // Undo three times: the replacement, the removal, the rename.
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(ids(&s.playlist_rows(&b)), [three.as_str(), one.as_str()]);
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(s.node("Playlist 0").id, playlist_id(0));
}

/// #501: File › Import iTunes Library… with Replace existing is undone and
/// redone the same way.
#[test]
fn an_itunes_import_that_replaces_a_list_is_one_undo_and_one_redo() {
    let s = shell();
    let audio: Vec<PathBuf> =
        ["Alpha", "Beta"].iter().map(|n| write_wav(&s._dir.path().join(format!("{n} 501.wav")), 1)).collect();
    let location = |p: &Path| format!("file://{}", p.to_string_lossy().replace(' ', "%20"));
    let plist = |items: &[u32]| {
        let items: String =
            items.iter().map(|id| format!("<dict><key>Track ID</key><integer>{id}</integer></dict>")).collect();
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>Tracks</key><dict>
<key>101</key><dict><key>Track ID</key><integer>101</integer><key>Name</key><string>Alpha</string><key>Location</key><string>{}</string></dict>
<key>102</key><dict><key>Track ID</key><integer>102</integer><key>Name</key><string>Beta</string><key>Location</key><string>{}</string></dict>
</dict>
<key>Playlists</key><array>
<dict><key>Name</key><string>Warm Up 501</string><key>Playlist Persistent ID</key><string>P1</string><key>Playlist Items</key><array>{items}</array></dict>
</array></dict></plist>"#,
            location(&audio[0]),
            location(&audio[1]),
        )
    };
    let file = s._dir.path().join("Library-501.xml");
    std::fs::write(&file, plist(&[101, 102])).unwrap();
    let path = file.display().to_string();
    let first = run(commands::import_itunes(s.handle(), s.state(), path.clone(), None)).unwrap();
    assert_eq!((first.imported, first.playlists), (2, 1));
    let id_of = |title: &str| first.tracks.iter().find(|t| t.title == title).unwrap().id.clone();
    let (alpha, beta) = (id_of("Alpha"), id_of("Beta"));
    let list = s.node("Warm Up 501").id;
    let before = membership_rows(&s, &list);

    std::fs::write(&file, plist(&[102])).unwrap();
    assert_eq!(run(commands::import_itunes(s.handle(), s.state(), path.clone(), None)).unwrap().same_named, vec!["Warm Up 501"]);
    run(commands::import_itunes(s.handle(), s.state(), path, Some(true))).unwrap();
    assert_eq!(ids(&s.playlist_rows(&list)), [beta.as_str()]);
    assert_eq!(commands::current_history(&s.state()).undo_label.as_deref(), Some(REPLACE_501));

    let undone = run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert!(!undone.can_undo, "the first import is not in the history");
    assert_eq!(membership_rows(&s, &list), before);
    assert_eq!(ids(&s.playlist_rows(&list)), [alpha.as_str(), beta.as_str()]);

    run(commands::redo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(ids(&s.playlist_rows(&list)), [beta.as_str()]);
}

/// #501 under #506's policy: a replaced list changed since by something
/// outside the history (another program here) is not overwritten. Undo is
/// refused with a message, only that entry leaves the history, and the
/// older entry behind it stays.
#[test]
fn undo_of_an_xml_replacement_changed_since_is_refused_and_keeps_the_newer_change() {
    let s = shell();
    let names = ["One", "Two"];
    let audio: Vec<PathBuf> =
        names.iter().map(|n| write_wav(&s._dir.path().join(format!("{n} 501c.wav")), 1)).collect();
    let file = s._dir.path().join("collection-501c.xml");
    std::fs::write(&file, xml_doc_501(&audio, &names, &[("C 501", &[1, 2])])).unwrap();
    let path = file.display().to_string();
    run(commands::import_xml(s.handle(), s.state(), path.clone(), None)).unwrap();
    let list = s.node("C 501").id;
    run(commands::rename_playlist(s.handle(), s.state(), playlist_id(0), "Renamed 501".into())).unwrap();

    std::fs::write(&file, xml_doc_501(&audio, &names, &[("C 501", &[2])])).unwrap();
    run(commands::import_xml(s.handle(), s.state(), path, Some(true))).unwrap();
    assert_eq!(membership_rows(&s, &list).len(), 1);

    let mut other = rbl_db::write::Writer::open(s.location.clone(), s._dir.path().join("other-backups")).unwrap();
    other.disable_automatic_backups();
    other.add_tracks(&list, &[track_id(3)]).unwrap();
    drop(other);
    // Written straight to the file, so the index here has not heard of it:
    // what is kept is read back from the database.
    let newer = membership_rows(&s, &list);
    assert_eq!(newer.len(), 2);

    let error = run(commands::undo_edit(s.handle(), s.state())).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Conflict);
    assert_eq!(
        error.message,
        "Can't undo Replace Playlist Contents: the playlist's tracks have changed since. The newer change was kept.",
    );
    assert_eq!(membership_rows(&s, &list), newer, "the newer track is kept, nothing written");
    let history = commands::current_history(&s.state());
    assert_eq!(history.undo_label.as_deref(), Some("Rename Playlist"), "the older entry stays");
    assert!(!history.can_redo);
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(s.node("Playlist 0").id, playlist_id(0));
}

/// A multi-selection removed from the collection (#136) takes every selected
/// track out of the collection and out of each playlist it was in, and leaves
/// the rest alone. rekordbox's Delete key and Remove from Collection both pass
/// the whole selection to `DatabaseIF::removeFromCollection` [OBS static,
/// rekordbox 7.2.19 `browse::ListViewer::deleteKeyPressed` @0x1004069b8].
#[test]
fn removing_several_tracks_from_the_collection_removes_every_one() {
    let s = shell();
    run(commands::create_playlist(s.handle(), s.state(), "Set".into(), ROOT.into(), None)).unwrap();
    let playlist = s.node("Set").id;
    let members = vec![track_id(1), track_id(2), track_id(3), track_id(4)];
    run(commands::add_tracks_to_playlist(s.handle(), s.state(), playlist.clone(), members.clone(), None, None)).unwrap();

    let (view, before) = s.open(collection_spec());
    let all = s.rows(view);
    assert_eq!(all.len(), before as usize);

    let selected = vec![track_id(2), track_id(3), track_id(9)];
    run(commands::remove_from_collection(s.handle(), s.state(), selected.clone())).unwrap();

    let (view, after) = s.open(collection_spec());
    let left = s.rows(view);
    assert_eq!(after as usize, before as usize - selected.len(), "every selected track leaves");
    for id in &selected {
        assert!(!ids(&left).contains(&id.as_str()), "{id} is still in the collection");
    }
    let kept: Vec<&str> = ids(&all).into_iter().filter(|id| !selected.iter().any(|s| s == id)).collect();
    assert_eq!(ids(&left), kept, "the other tracks stay, in order");
    assert_eq!(
        ids(&s.playlist_rows(&playlist)),
        [members[0].as_str(), members[3].as_str()],
        "the removed tracks leave the playlist too",
    );
}

#[test]
fn every_edit_bumps_the_generation_and_tells_the_interface() {
    let s = shell();
    let (_, _, _, start) = s.state().summary();

    let first = run(commands::create_playlist(s.handle(), s.state(), "One".into(), ROOT.into(), None)).unwrap();
    let second = run(commands::set_track_rating(s.handle(), s.state(), vec![track_id(0)], 3)).unwrap();
    assert!(first > start);
    assert!(second.generation > first);
    assert_eq!(s.state().summary().3, second.generation, "the state reports the latest");

    // Both went out as `library:changed`, which is what makes the frontend
    // drop the pages it cached against the old generation.
    let deadline = Instant::now() + Duration::from_secs(2);
    while s.changes.lock().unwrap().len() < 2 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(*s.changes.lock().unwrap(), vec![first, second.generation]);
}

#[test]
fn library_backups_are_manual_only() {
    let s = shell();
    let backups = s._dir.path().join("backups");
    assert!(!backups.exists());

    run(commands::set_track_rating(s.handle(), s.state(), vec![track_id(0)], 3)).unwrap();
    assert!(!backups.exists(), "the first edit must not back up");

    // Every kind of edit opens its own writer; none should copy the database.
    run(commands::set_track_comment(s.handle(), s.state(), vec![track_id(0)], "x".into())).unwrap();
    run(commands::create_playlist(s.handle(), s.state(), "Later".into(), ROOT.into(), None)).unwrap();
    run(cues::add_cue(s.handle(), s.state(), track_id(0), CueKind::Memory, 1_000)).unwrap();
    run(details::set_track_field(s.handle(), s.state(), vec![track_id(0)], "title".into(), "T".into(), None, None)).unwrap();
    assert!(!backups.exists(), "edits must not back up automatically");

    let path = run(commands::back_up_library(s.state())).unwrap();
    assert!(Path::new(&path).is_file(), "manual backups remain available");
    run(commands::set_track_rating(s.handle(), s.state(), vec![track_id(0)], 4)).unwrap();
    assert_eq!(std::fs::read_dir(&backups).unwrap().count(), 1);
}

#[test]
fn an_edit_closes_the_views_that_were_open_over_the_old_library() {
    let s = shell();
    let (view, _) = s.open(playlist_spec(&playlist_id(0)));
    assert_eq!(s.rows(view).len(), 5);

    run(commands::add_tracks_to_playlist(s.handle(), s.state(), playlist_id(0), vec![track_id(30)], None, None)).unwrap();

    // The page the frontend held is gone; it reopens against the new tree.
    let err = run(commands::fetch_rows(s.state(), view, 0, 10, None)).unwrap_err();
    assert_eq!(err.kind, ErrorKind::NotFound);
    assert_eq!(s.playlist_rows(&playlist_id(0)).len(), 6);
}

#[test]
fn a_write_the_library_refuses_is_read_only_to_the_interface_and_changes_nothing() {
    let s = shell();
    let (_, _, _, generation) = s.state().summary();

    let err = run(commands::create_playlist(s.handle(), s.state(), "Orphan".into(), "no-such-folder".into(), None))
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::ReadOnly, "the status bar shows a refusal, not a crash");
    assert!(!s.has_node("Orphan"));
    assert_eq!(s.state().summary().3, generation, "nothing was reloaded");
    assert!(s.changes.lock().unwrap().is_empty());

    let err = run(commands::set_track_rating(s.handle(), s.state(), vec![track_id(0)], 9)).unwrap_err();
    assert_eq!(err.kind, ErrorKind::ReadOnly);
}

/// Every playlist and membership row, and the USN counter: what an import
/// that writes nothing must leave exactly as it was.
fn playlist_snapshot(s: &Shell) -> (Vec<String>, Vec<String>, i64) {
    let db = Db::open(s.location.clone(), OpenMode::ReadOnly).unwrap();
    let conn = db.connection();
    let rows = |sql: &str| -> Vec<String> {
        let mut stmt = conn.prepare(sql).unwrap();
        stmt.query_map([], |r| r.get::<_, String>(0)).unwrap().map(Result::unwrap).collect()
    };
    let lists = rows(
        "SELECT ID || '|' || ParentID || '|' || Name || '|' || Seq || '|' || rb_local_deleted || '|' || rb_local_usn
         FROM djmdPlaylist ORDER BY ID",
    );
    let members = rows(
        "SELECT ID || '|' || PlaylistID || '|' || ContentID || '|' || TrackNo || '|' || rb_local_deleted || '|' || rb_local_usn
         FROM djmdSongPlaylist ORDER BY ID",
    );
    let usn = conn
        .query_row("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'", [], |r| r.get(0))
        .unwrap();
    (lists, members, usn)
}

/// Issue #152: rekordbox asks "One or several lists with the same name
/// already exist." before an import that would replace lists, and Cancel
/// imports nothing. The command keeps that promise itself: without
/// `replace` it names the lists and writes, reloads and announces nothing;
/// with `replace` it replaces them.
#[test]
fn an_xml_import_that_would_replace_lists_writes_nothing_until_told_to() {
    let s = shell();
    let audio: Vec<PathBuf> =
        ["One", "Two"].iter().map(|n| write_wav(&s._dir.path().join(format!("{n}.wav")), 1)).collect();
    let location = |p: &Path| format!("file://localhost{}", p.to_string_lossy().replace(' ', "%20"));
    let doc = |keys: &[u8]| {
        let members: String = keys.iter().map(|k| format!(r#"<TRACK Key="{k}"/>"#)).collect();
        format!(
            r#"<?xml version="1.0"?><DJ_PLAYLISTS Version="1.0.0"><COLLECTION Entries="2">
            <TRACK TrackID="1" Name="One" Location="{}"/>
            <TRACK TrackID="2" Name="Two" Location="{}"/>
            </COLLECTION><PLAYLISTS><NODE Type="0" Name="ROOT" Count="1">
            <NODE Name="Issue 152" Type="1" KeyType="0" Entries="{}">{members}</NODE>
            </NODE></PLAYLISTS></DJ_PLAYLISTS>"#,
            location(&audio[0]),
            location(&audio[1]),
            keys.len(),
        )
    };
    let file = s._dir.path().join("collection.xml");
    std::fs::write(&file, doc(&[1, 2])).unwrap();
    let path = file.display().to_string();

    let first = run(commands::import_xml(s.handle(), s.state(), path.clone(), None)).unwrap();
    assert!(first.same_named.is_empty());
    assert_eq!((first.imported, first.playlists), (2, 1));
    let list = s.node("Issue 152").id;
    let titles = |s: &Shell| -> Vec<String> { s.playlist_rows(&list).iter().map(|r| r.title.clone()).collect() };
    assert_eq!(titles(&s), vec!["One", "Two"]);

    // The next export dropped "One".
    std::fs::write(&file, doc(&[2])).unwrap();
    let before = playlist_snapshot(&s);
    let generation = s.state().summary().3;
    let changes = s.changes.lock().unwrap().len();

    let asked = run(commands::import_xml(s.handle(), s.state(), path.clone(), None)).unwrap();
    assert_eq!(asked.same_named, vec!["Issue 152"]);
    assert_eq!((asked.imported, asked.playlists), (0, 0));
    assert_eq!(playlist_snapshot(&s), before, "no row and no USN changed");
    assert_eq!(s.state().summary().3, generation, "nothing was reloaded");
    assert_eq!(s.changes.lock().unwrap().len(), changes, "nothing was announced");
    assert_eq!(titles(&s), vec!["One", "Two"]);

    let replaced = run(commands::import_xml(s.handle(), s.state(), path, Some(true))).unwrap();
    assert!(replaced.same_named.is_empty());
    assert!(s.state().summary().3 > generation, "the replacement reloads the library");
    assert_eq!(s.node("Issue 152").id, list, "replaced where it stands, not doubled");
    assert_eq!(titles(&s), vec!["Two"]);
    assert_ne!(playlist_snapshot(&s).2, before.2);
}

// ----------------------------------------------------------- the Tag List

/// The Tag List in its own order: `trackNo` is the view's order rather than
/// a column, which for this source is the order the tracks were put on.
fn tag_list_spec() -> ViewSpecDto {
    ViewSpecDto { source: TrackSourceDto::TagList, sort: "trackNo".into(), ..collection_spec() }
}

#[test]
fn the_tag_list_takes_tracks_in_order_ignores_a_repeat_and_empties_on_clear() {
    let s = shell();
    let generation = s.state().summary().3;
    let (collection, _) = s.open(collection_spec());
    let (view, len) = s.open(tag_list_spec());
    assert_eq!(len, 0);
    assert!(s.rows(view).is_empty());

    let (t1, t2, t3) = (track_id(1), track_id(2), track_id(3));
    let first = run(commands::add_to_tag_list(s.handle(), s.state(), vec![t3.clone(), t1.clone()])).unwrap();
    let (view, _) = s.open(tag_list_spec());
    assert_eq!(ids(&s.rows(view)), [t3.as_str(), t1.as_str()], "on the end, in the order given");

    // A track already on the list is not put on twice.
    let second = run(commands::add_to_tag_list(s.handle(), s.state(), vec![t3.clone(), t2.clone()])).unwrap();
    let (view, _) = s.open(tag_list_spec());
    assert_eq!(ids(&s.rows(view)), [t3.as_str(), t1.as_str(), t2.as_str()]);

    // One off the front, and the rest close the gap it left.
    let third = run(commands::remove_from_tag_list(s.handle(), s.state(), vec![t3.clone()])).unwrap();
    let (view, _) = s.open(tag_list_spec());
    assert_eq!(ids(&s.rows(view)), [t1.as_str(), t2.as_str()]);

    // Taking off a track that is not on the list is not a refusal.
    let fourth = run(commands::remove_from_tag_list(s.handle(), s.state(), vec![t3])).unwrap();
    let (view, _) = s.open(tag_list_spec());
    assert_eq!(ids(&s.rows(view)), [t1.as_str(), t2.as_str()]);

    let fifth = run(commands::clear_tag_list(s.handle(), s.state())).unwrap();
    let (view, len) = s.open(tag_list_spec());
    assert_eq!(len, 0);
    assert!(s.rows(view).is_empty());

    // No other list shows Tag List membership, so the generation stays and
    // the list on screen keeps its view: tagging a track, from the menu or
    // from a player, does not reload the playlist being looked at.
    assert_eq!([first, second, third, fourth, fifth], [generation; 5]);
    assert!(!s.rows(collection).is_empty(), "the collection's view is still open");
    let deadline = Instant::now() + Duration::from_secs(2);
    while *s.tag_list_changes.lock().unwrap() < 5 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(*s.tag_list_changes.lock().unwrap(), 5);
    assert!(s.changes.lock().unwrap().is_empty(), "nothing told every list to refetch");
}

#[test]
fn a_tag_list_add_naming_a_track_that_is_not_there_is_read_only_and_adds_none_of_them() {
    let s = shell();
    let track = track_id(4);
    let generation = run(commands::add_to_tag_list(s.handle(), s.state(), vec![track.clone()])).unwrap();

    let err = run(commands::add_to_tag_list(s.handle(), s.state(), vec![track_id(5), "no-such-track".into()]))
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::ReadOnly, "the writer's refusal, as the status bar shows it");

    // The refusal came inside the writer's transaction, so the good track in
    // the same call did not go on either, and nothing was re-read.
    let (view, _) = s.open(tag_list_spec());
    assert_eq!(ids(&s.rows(view)), [track.as_str()]);
    assert_eq!(s.state().summary().3, generation);
    let deadline = Instant::now() + Duration::from_secs(2);
    while *s.tag_list_changes.lock().unwrap() == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(*s.tag_list_changes.lock().unwrap(), 1, "only the add that went through announced");
}

/// Waits for `n` `tag-list:changed`, which the mock app delivers on its own thread.
fn wait_for_tag_list_changes(s: &Shell, n: usize) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while *s.tag_list_changes.lock().unwrap() < n && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(*s.tag_list_changes.lock().unwrap(), n);
}

/// The live Tag List rows' ids in `TrackNo` order, read from the database:
/// Undo must bring back these rows themselves, not lookalikes.
fn tag_list_row_ids(s: &Shell) -> Vec<(String, i64)> {
    let db = Db::open(s.location.clone(), OpenMode::ReadOnly).unwrap();
    let mut stmt = db
        .connection()
        .prepare("SELECT ID, TrackNo FROM djmdSongTagList WHERE rb_local_deleted = 0 ORDER BY TrackNo, ID")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
}

#[test]
fn remove_from_tag_list_and_clear_tag_list_are_one_undo_each() {
    let s = shell();
    let (t1, t2, t3, t4) = (track_id(1), track_id(2), track_id(3), track_id(4));
    run(commands::add_to_tag_list(s.handle(), s.state(), vec![t3.clone(), t1.clone(), t4.clone(), t2.clone()])).unwrap();
    let full = tag_list_row_ids(&s);
    let tagged = || {
        let (view, _) = s.open(tag_list_spec());
        s.rows(view).into_iter().map(|r| r.id).collect::<Vec<_>>()
    };

    // The whole selection, one entry.
    run(commands::remove_from_tag_list(s.handle(), s.state(), vec![t1.clone(), t2.clone()])).unwrap();
    assert_eq!(tagged(), [t3.clone(), t4.clone()]);
    assert_eq!(commands::current_history(&s.state()).undo_label.as_deref(), Some("Remove from Tag List"));
    run(commands::clear_tag_list(s.handle(), s.state())).unwrap();
    assert!(tagged().is_empty());
    assert_eq!(commands::current_history(&s.state()).undo_label.as_deref(), Some("Clear Tag List"));

    let undone = run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(undone.undo_label.as_deref(), Some("Remove from Tag List"));
    assert_eq!(undone.redo_label.as_deref(), Some("Clear Tag List"));
    assert_eq!(tagged(), [t3.clone(), t4.clone()]);
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(tagged(), [t3.clone(), t1.clone(), t4.clone(), t2.clone()], "back in their places");
    assert_eq!(tag_list_row_ids(&s), full, "the same rows at the same numbers");

    let redone = run(commands::redo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(redone.undo_label.as_deref(), Some("Remove from Tag List"));
    assert_eq!(tagged(), [t3.clone(), t4.clone()]);
    run(commands::redo_edit(s.handle(), s.state())).unwrap();
    assert!(tagged().is_empty());

    // Each removal, clear, Undo and Redo told the Tag List alone, as the
    // add did; no list was made to refetch.
    wait_for_tag_list_changes(&s, 7);
    assert!(s.changes.lock().unwrap().is_empty(), "nothing told every list to refetch");

    // Taking off a track not on the list records nothing.
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    run(commands::remove_from_tag_list(s.handle(), s.state(), vec![track_id(9)])).unwrap();
    let history = commands::current_history(&s.state());
    assert_eq!(history.undo_label.as_deref(), Some("Remove from Tag List"));
    assert_eq!(history.redo_label.as_deref(), Some("Clear Tag List"), "a removal of nothing keeps Redo");
}

#[test]
fn undo_of_a_tag_list_removal_refuses_a_tag_added_since_and_keeps_the_rest() {
    let s = shell();
    run(commands::rename_playlist(s.handle(), s.state(), playlist_id(0), "Renamed 508".into())).unwrap();
    run(commands::add_to_tag_list(s.handle(), s.state(), vec![track_id(1), track_id(2)])).unwrap();
    run(commands::remove_from_tag_list(s.handle(), s.state(), vec![track_id(1)])).unwrap();

    // A player tags a track over LINK: outside the history.
    let mut other = rbl_db::write::Writer::open(s.location.clone(), s._dir.path().join("other-backups")).unwrap();
    other.disable_automatic_backups();
    other.tag_list_add(&[track_id(7)]).unwrap();
    drop(other);
    let newer = tag_list_row_ids(&s);

    let error = run(commands::undo_edit(s.handle(), s.state())).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Conflict);
    assert_eq!(error.message, "Can't undo Remove from Tag List: the Tag List has changed since. The newer change was kept.");
    assert_eq!(tag_list_row_ids(&s), newer, "nothing written");
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(s.node("Playlist 0").id, playlist_id(0), "the unrelated rename still undoes");
}

type Plays = Vec<(String, String, i64)>;

/// A history session's live plays as `(ID, ContentID, TrackNo)` in order,
/// and every track's `DJPlayCount`.
fn history_plays(s: &Shell, history: &str) -> (Plays, Vec<Option<i64>>) {
    let db = Db::open(s.location.clone(), OpenMode::ReadOnly).unwrap();
    let mut stmt = db
        .connection()
        .prepare("SELECT ID, ContentID, TrackNo FROM djmdSongHistory WHERE HistoryID = ?1 AND rb_local_deleted = 0 ORDER BY TrackNo, ID")
        .unwrap();
    let plays = stmt.query_map([history], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect();
    let mut stmt = db.connection().prepare("SELECT DJPlayCount FROM djmdContent ORDER BY ID").unwrap();
    let counts = stmt.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    (plays, counts)
}

#[test]
fn remove_from_history_is_one_undo_that_restores_the_plays_and_not_the_counts() {
    let s = shell();
    let session = fixture::history_id(0);
    let spec = ViewSpecDto { source: TrackSourceDto::History { id: session.clone() }, sort: "trackNo".into(), ..collection_spec() };
    let listed = || {
        let (view, _) = s.open(spec.clone());
        s.rows(view).into_iter().map(|r| r.id).collect::<Vec<_>>()
    };
    let (before, counts) = history_plays(&s, &session);
    let order = listed();
    assert_eq!(order, (0..5).map(track_id).collect::<Vec<_>>());

    run(commands::remove_from_history(s.handle(), s.state(), session.clone(), vec![track_id(1), track_id(3)])).unwrap();
    assert_eq!(listed(), [track_id(0), track_id(2), track_id(4)]);
    let (after, counted) = history_plays(&s, &session);
    assert_eq!(counted, counts, "Remove from History leaves DJ Play Count");

    let undone = run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(undone.redo_label.as_deref(), Some("Remove from History"));
    assert_eq!(listed(), order, "back in their places");
    assert_eq!(history_plays(&s, &session), (before, counts.clone()), "the same plays at the same numbers; counts as they were");

    run(commands::redo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(history_plays(&s, &session), (after, counts));
    assert_eq!(listed(), [track_id(0), track_id(2), track_id(4)]);
}

#[test]
fn undo_of_a_history_removal_refuses_a_play_added_since() {
    let s = shell();
    let session = fixture::history_id(0);
    run(commands::remove_from_history(s.handle(), s.state(), session.clone(), vec![track_id(2)])).unwrap();
    let mut other = rbl_db::write::Writer::open(s.location.clone(), s._dir.path().join("other-backups")).unwrap();
    other.disable_automatic_backups();
    other.add_to_history(&session, &track_id(8)).unwrap();
    drop(other);
    let newer = history_plays(&s, &session);

    let error = run(commands::undo_edit(s.handle(), s.state())).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Conflict);
    assert_eq!(error.message, "Can't undo Remove from History: the history has changed since. The newer change was kept.");
    assert_eq!(history_plays(&s, &session), newer, "the newer play and every count are kept");
    assert!(!commands::current_history(&s.state()).can_undo, "only that entry left the history");
}

// ----------------------------------------------------------- track editing

#[test]
fn a_rating_a_comment_and_a_colour_show_in_the_rows_after_the_edit() {
    let s = shell();
    let track = track_id(7);

    run(commands::set_track_rating(s.handle(), s.state(), vec![track.clone()], 4)).unwrap();
    run(commands::set_track_comment(s.handle(), s.state(), vec![track.clone()], "opener — long intro".into()))
        .unwrap();
    run(commands::set_track_color(s.handle(), s.state(), vec![track.clone()], Some("2".into()))).unwrap();

    let (view, _) = s.open(collection_spec());
    let rows = s.rows(view);
    let row = rows.iter().find(|r| r.id == track).expect("the track is still in the collection");
    assert_eq!(row.rating, 4);
    assert_eq!(row.comment, "opener — long intro");
    let colored = run(commands::fetch_rows(s.state(), view, 0, 50, Some(vec!["color".into()]))).unwrap();
    assert_eq!(colored.iter().find(|r| r.id == track).unwrap().extra.as_ref().unwrap()["color"], serde_json::json!(2));
    assert_eq!(run(details::track_details(s.state(), track.clone())).unwrap().color, "2");

    // Reload the disposable library from disk, rather than trusting the
    // in-memory row and detail updates from the edit command.
    run(commands::reload_library(s.handle(), s.state())).unwrap();
    let (view, _) = s.open(collection_spec());
    let reopened = run(commands::fetch_rows(s.state(), view, 0, 50, Some(vec!["color".into()]))).unwrap();
    assert_eq!(reopened.iter().find(|r| r.id == track).unwrap().extra.as_ref().unwrap()["color"], serde_json::json!(2));
    assert_eq!(run(details::track_details(s.state(), track.clone())).unwrap().color, "2");

    // And the sort that reads the column sees it too.
    let (view, _) = s.open(ViewSpecDto { sort: "rating".into(), descending: true, ..collection_spec() });
    assert_eq!(s.rows(view)[0].id, track);

    run(commands::set_track_rating(s.handle(), s.state(), vec![track.clone()], 0)).unwrap();
    run(commands::set_track_color(s.handle(), s.state(), vec![track.clone()], None)).unwrap();
    run(commands::reload_library(s.handle(), s.state())).unwrap();
    let (view, _) = s.open(collection_spec());
    assert_eq!(s.rows(view).iter().find(|r| r.id == track).unwrap().rating, 0);
    let cleared = run(commands::fetch_rows(s.state(), view, 0, 50, Some(vec!["color".into()]))).unwrap();
    assert_eq!(cleared.iter().find(|r| r.id == track).unwrap().extra.as_ref().unwrap()["color"], serde_json::json!(0));
}

#[test]
fn the_information_panel_reads_the_record_and_writes_a_field_the_rows_follow() {
    let s = shell();
    let track = track_id(9);

    let record = run(details::track_details(s.state(), track.clone())).unwrap();
    assert_eq!(record.id, track);
    assert_eq!(record.title, "Track 009");
    assert_eq!(record.rating, 0);
    assert_eq!(record.duration_sec, 300);

    run(details::set_track_field(s.handle(), s.state(), vec![track.clone()], "title".into(), "Nine".into(), None, None)).unwrap();
    run(details::set_track_field(s.handle(), s.state(), vec![track.clone()], "artist".into(), "Somebody".into(), None, None))
        .unwrap();
    run(details::set_track_field(s.handle(), s.state(), vec![track.clone()], "year".into(), "2019".into(), None, None)).unwrap();
    run(commands::set_track_rating(s.handle(), s.state(), vec![track.clone()], 2)).unwrap();

    let record = run(details::track_details(s.state(), track.clone())).unwrap();
    assert_eq!((record.title.as_str(), record.artist.as_str(), record.year, record.rating), ("Nine", "Somebody", 2019, 2));

    // The row in the table, the sort and the search all see the new title.
    let (view, len) = s.open(ViewSpecDto { query: "somebody".into(), ..collection_spec() });
    assert_eq!(len, 1);
    let rows = s.rows(view);
    assert_eq!((rows[0].title.as_str(), rows[0].artist.as_str()), ("Nine", "Somebody"));
    let (view, _) = s.open(ViewSpecDto { sort: "artist".into(), descending: true, ..collection_spec() });
    assert_eq!(s.rows(view)[0].id, track, "the one track with an artist sorts first");

    // A field the writer does not take is refused before anything is opened.
    let err = run(details::set_track_field(s.handle(), s.state(), vec![track.clone()], "bitrate".into(), "320".into(), None, None))
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::ReadOnly);
    let err = run(details::set_track_field(s.handle(), s.state(), vec![track], "year".into(), "soon".into(), None, None)).unwrap_err();
    assert_eq!(err.kind, ErrorKind::ReadOnly);
}

/// Issue #112: several tracks selected in the browser are one record in the
/// information panel — the first track's, with the fields they do not share
/// named — and an edit goes to every one of them as one step of history.
#[test]
fn the_information_panel_reads_and_writes_a_multiple_selection() {
    let s = shell();
    let tracks = vec![track_id(2), track_id(3), track_id(4)];

    let selection = run(details::selection_details(s.state(), tracks.clone())).unwrap();
    assert_eq!(selection.count, 3);
    assert_eq!(selection.first.id, tracks[0]);
    assert!(selection.mixed.iter().any(|f| f == "title"), "{:?}", selection.mixed);
    assert!(!selection.mixed.iter().any(|f| f == "genre"), "{:?}", selection.mixed);
    assert!(!selection.mixed.iter().any(|f| f == "artwork"), "none has artwork");

    let edit = run(details::set_track_field(s.handle(), s.state(), tracks.clone(), "genre".into(), "Techno".into(), None, None))
        .unwrap();
    assert_eq!(edit.undo_label.as_deref(), Some("Track Edit"));
    run(commands::set_track_rating(s.handle(), s.state(), tracks.clone(), 5)).unwrap();
    for track in &tracks {
        let record = run(details::track_details(s.state(), track.clone())).unwrap();
        assert_eq!((record.genre.as_str(), record.rating), ("Techno", 5), "{track}");
    }
    let untouched = run(details::track_details(s.state(), track_id(5))).unwrap();
    assert_eq!((untouched.genre.as_str(), untouched.rating), ("", 0));
    let selection = run(details::selection_details(s.state(), tracks.clone())).unwrap();
    assert_eq!(selection.first.genre, "Techno");
    assert!(!selection.mixed.iter().any(|f| f == "genre" || f == "rating"));

    // One undo takes the rating back from all three, and leaves the genre.
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    for track in &tracks {
        let record = run(details::track_details(s.state(), track.clone())).unwrap();
        assert_eq!((record.genre.as_str(), record.rating), ("Techno", 0), "{track}");
    }

    // rekordbox greys the Track Title box for several tracks; the command
    // refuses a title for more than one.
    let err = run(details::set_track_field(s.handle(), s.state(), tracks, "title".into(), "Same".into(), None, None))
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::ReadOnly);
}

/// The list keeps a selection's ids after the tracks behind them leave the
/// collection. An edit over that selection writes the tracks still there,
/// as one step that one Undo takes back, rather than failing on the gone
/// one after writing the tracks before it.
#[test]
fn an_edit_over_a_selection_with_a_removed_track_writes_the_rest_as_one_step() {
    let s = shell();
    let tracks = vec![track_id(2), track_id(3), track_id(4)];
    run(commands::remove_from_collection(s.handle(), s.state(), vec![track_id(3)])).unwrap();

    run(details::set_track_field(s.handle(), s.state(), tracks.clone(), "genre".into(), "Techno".into(), None, None))
        .unwrap();
    for track in [track_id(2), track_id(4)] {
        let record = run(details::track_details(s.state(), track.clone())).unwrap();
        assert_eq!(record.genre, "Techno", "{track}");
    }

    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    for track in [track_id(2), track_id(4)] {
        let record = run(details::track_details(s.state(), track.clone())).unwrap();
        assert_eq!(record.genre, "", "{track} undone");
    }
}

#[test]
fn a_cue_added_through_the_command_is_read_back_and_announced() {
    let s = shell();
    let track = track_id(4);
    let announced: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&announced);
    s.app.listen("cues:changed", move |event| {
        seen.lock().unwrap().push(event.payload().trim_matches('"').to_owned());
    });

    assert!(run(commands::track_cues(s.state(), track.clone())).unwrap().is_empty());

    let hot = run(cues::add_cue(s.handle(), s.state(), track.clone(), CueKind::Hot('B'), 12_000)).unwrap();
    let memory = run(cues::add_cue(s.handle(), s.state(), track.clone(), CueKind::Memory, 30_000)).unwrap();
    let looped = run(cues::add_loop(
        s.handle(),
        s.state(),
        track.clone(),
        CueKind::Memory,
        40_000,
        44_000,
        Some(8.0),
    ))
    .unwrap();

    let cues = run(commands::track_cues(s.state(), track.clone())).unwrap();
    assert_eq!(cues.len(), 3);
    let by_id = |id: &str| cues.iter().find(|c| c.id == id).unwrap();
    assert_eq!((by_id(&hot).letter.as_str(), by_id(&hot).position_ms, by_id(&hot).memory), ("B", 12_000, false));
    assert!(by_id(&memory).memory);
    assert_eq!((by_id(&looped).position_ms, by_id(&looped).out_ms), (40_000, 44_000));

    // The browser row carries the hot cue's letter without a reload.
    let (view, _) = s.open(collection_spec());
    let rows = s.rows(view);
    let row = rows.iter().find(|r| r.id == track).unwrap();
    assert_eq!(row.hot_cues.iter().map(|c| c.0).collect::<String>(), "B");

    run(cues::move_cue(s.handle(), s.state(), hot.clone(), 15_000)).unwrap();
    run(cues::delete_cue(s.handle(), s.state(), memory.clone())).unwrap();
    let cues = run(commands::track_cues(s.state(), track.clone())).unwrap();
    assert_eq!(cues.len(), 2);
    assert_eq!(cues.iter().find(|c| c.id == hot).unwrap().position_ms, 15_000);
    assert!(cues.iter().all(|c| c.id != memory));

    // Every edit named the track, so the decks showing it refetch.
    let deadline = Instant::now() + Duration::from_secs(2);
    while announced.lock().unwrap().len() < 5 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    let announced = announced.lock().unwrap();
    assert_eq!(announced.len(), 5);
    assert!(announced.iter().all(|t| *t == track));
}

#[test]
fn a_memory_cue_saved_by_the_command_survives_a_library_reopen() {
    let s = shell();
    let track = track_id(4);
    let added = run(cues::add_cue(s.handle(), s.state(), track.clone(), CueKind::Memory, 12_500)).unwrap();
    let live = run(commands::track_cues(s.state(), track.clone())).unwrap();
    assert_eq!(live.len(), 1);
    assert_eq!((live[0].id.as_str(), live[0].position_ms, live[0].memory), (added.as_str(), 12_500, true));

    // A fresh connection and index must find the committed row independently
    // of the command's in-memory cue update.
    let reopened = Db::open(s.location.clone(), OpenMode::ReadOnly).unwrap();
    let (index, _) = rbl_index::load(&reopened).unwrap();
    let row = index.row_of(&track).unwrap();
    let saved = index.cues_of(row);
    assert_eq!(saved.len(), 1);
    assert_eq!((saved[0].id.to_string(), saved[0].position_ms, saved[0].kind), (added, 12_500, 0));
}

#[test]
fn issue_608_collection_cue_read_does_not_accept_linux_usb_file_ids() {
    let s = shell();
    let collection_id = track_id(4);
    run(cues::add_cue(
        s.handle(),
        s.state(),
        collection_id.clone(),
        CueKind::Hot('A'),
        25,
    ))
    .unwrap();
    let collection_cues = run(commands::track_cues(s.state(), collection_id)).unwrap();
    assert_eq!(collection_cues.len(), 1);
    assert_eq!(
        (
            collection_cues[0].letter.as_str(),
            collection_cues[0].position_ms
        ),
        ("A", 25)
    );

    for usb_id in [
        "file:/run/media/tester/TEST_USB/Contents/Artist/Album/Track.wav",
        "file:/run/media/tester/TEST_USB/contents/artist/album/track.wav",
        "file:/run/media/tester/test_usb/Contents/Artist/Album/Track.wav",
    ] {
        assert!(run(commands::track_cues(s.state(), usb_id.into())).unwrap().is_empty(),
            "file: IDs cannot resolve the collection row, regardless of mount or folder case: {usb_id}");
    }
}

/// The directory the file system holding `folder` is mounted at, with a
/// trailing `/`; `None` off Linux or on the root file system.
fn linux_mount_point(folder: &std::path::Path) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        let dev = std::fs::metadata(folder).ok()?.dev();
        let mut mount = folder;
        for a in folder.ancestors().skip(1) {
            if std::fs::metadata(a).map(|m| m.dev()).ok() != Some(dev) {
                break;
            }
            mount = a;
        }
        if mount != std::path::Path::new("/") {
            return Some(format!("{}/", mount.to_string_lossy().trim_end_matches('/')));
        }
    }
    let _ = folder;
    None
}

/// A drive library's Location, in the Info panel and the browser column, is
/// the path rekordbox shows: the stored `FolderPath` with `BaseDBDrive`
/// swapped for `CurrentDBDrive` (`replaceDrivePath`), not the raw column.
#[test]
fn a_drive_librarys_location_reads_under_the_drives_current_mount() {
    let s = shell();
    let track = track_id(3);
    let location = s.state().location().unwrap();
    let folder = location.master_db.parent().unwrap().to_path_buf();
    fixture::point_at_audio(&location, 3, "/Volumes/Music/Tracks/a.mp3", 300).unwrap();
    let writer = rbl_db::write::Writer::open(location, s._dir.path().join("drive-backups")).unwrap();
    writer
        .library()
        .connection()
        .execute("UPDATE djmdProperty SET BaseDBDrive = '/Volumes/Music/', CurrentDBDrive = '/Volumes/Music 1/'", [])
        .unwrap();
    drop(writer);

    // On Windows a fixture folder off the default sits on a lettered drive,
    // which rekordbox takes as the current drive instead. On Linux a fixture
    // folder on its own file system (a tmpfs /tmp) is taken the same way, as
    // that mount.
    let expected = if cfg!(windows) {
        format!("{}/Tracks/a.mp3", &s._dir.path().to_string_lossy()[..2])
    } else if let Some(mount) = linux_mount_point(&folder) {
        format!("{mount}Tracks/a.mp3")
    } else {
        "/Volumes/Music 1/Tracks/a.mp3".to_owned()
    };
    let record = run(details::track_details(s.state(), track.clone())).unwrap();
    assert_eq!(record.path, expected);

    let (view, _) = s.open(collection_spec());
    let rows = run(commands::fetch_rows(s.state(), view, 0, commands::MAX_ROWS, Some(vec!["location".into()]))).unwrap();
    let row = rows.iter().find(|r| r.id == track).unwrap();
    assert_eq!(row.extra.as_ref().unwrap()["location"], expected.as_str());
}

#[test]
fn a_cue_added_outside_the_app_appears_without_reloading_the_library() {
    let s = shell();
    let track = track_id(4);
    assert!(run(commands::track_cues(s.state(), track.clone())).unwrap().is_empty());

    // Rekordbox can write a cue while RBX still holds its startup snapshot.
    let mut external = rbl_db::write::Writer::open(s.state().location().unwrap(), s._dir.path().join("external-backups")).unwrap();
    external.add_cue(&track, 7, 61).unwrap(); // Hot Cue F
    drop(external);

    let cues = run(commands::track_cues(s.state(), track)).unwrap();
    assert_eq!(cues.len(), 1);
    assert_eq!((cues[0].letter.as_str(), cues[0].position_ms), ("F", 61));
}

/// Collects every `cues:changed` the command emits, and waits for them: the
/// emit is the last thing each edit does and the listener runs off-thread.
fn cue_announcements(s: &Shell) -> impl Fn(usize) -> Vec<String> {
    let announced: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&announced);
    s.app.listen("cues:changed", move |event| {
        seen.lock().unwrap().push(event.payload().trim_matches('"').to_owned());
    });
    move |count: usize| {
        let deadline = Instant::now() + Duration::from_secs(2);
        while announced.lock().unwrap().len() < count && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        announced.lock().unwrap().clone()
    }
}

#[test]
fn memory_cues_are_converted_into_the_free_hot_slots_in_position_order_and_each_one_is_announced() {
    let s = shell();
    let track = track_id(5);
    let announced = cue_announcements(&s);

    // B is taken before the conversion, so the three memory cues take the
    // letters left: A, C and D, in order of position rather than of adding.
    run(cues::add_cue(s.handle(), s.state(), track.clone(), CueKind::Hot('B'), 1_000)).unwrap();
    run(cues::add_cue(s.handle(), s.state(), track.clone(), CueKind::Memory, 30_000)).unwrap();
    run(cues::add_loop(s.handle(), s.state(), track.clone(), CueKind::Memory, 10_000, 14_000, Some(8.0))).unwrap();
    run(cues::add_cue(s.handle(), s.state(), track.clone(), CueKind::Memory, 50_000)).unwrap();
    assert_eq!(announced(4).len(), 4, "the four cues that set the track up");

    let made = run(cues::convert_memory_cues_to_hot(s.handle(), s.state(), track.clone())).unwrap();
    assert_eq!(made, 3);

    let cues = run(commands::track_cues(s.state(), track.clone())).unwrap();
    assert_eq!(cues.len(), 7, "the memory cues are kept beside the hot cues they became");
    let mut hot: Vec<(String, u32, u32)> = cues
        .iter()
        .filter(|c| !c.memory)
        .map(|c| (c.letter.clone(), c.position_ms, c.out_ms))
        .collect();
    hot.sort();
    assert_eq!(
        hot,
        vec![
            ("A".to_owned(), 10_000, 14_000),
            ("B".to_owned(), 1_000, 0),
            ("C".to_owned(), 30_000, 0),
            ("D".to_owned(), 50_000, 0),
        ],
        "the loop stayed a loop when it became a hot cue"
    );

    // One `cues:changed` per cue written, so a deck showing the track
    // refetches after each of them rather than only at the end.
    let announced = announced(7);
    assert_eq!(announced.len(), 7);
    assert!(announced.iter().all(|t| *t == track));
}

#[test]
fn a_conversion_stops_at_the_last_free_hot_slot_and_a_track_with_no_memory_cues_is_a_no_op() {
    let s = shell();
    let track = track_id(6);
    let announced = cue_announcements(&s);

    // Fifteen of the sixteen slots taken, and two memory cues for the one
    // that is left.
    for letter in 'A'..='O' {
        run(cues::add_cue(s.handle(), s.state(), track.clone(), CueKind::Hot(letter), 1_000)).unwrap();
    }
    run(cues::add_cue(s.handle(), s.state(), track.clone(), CueKind::Memory, 20_000)).unwrap();
    run(cues::add_cue(s.handle(), s.state(), track.clone(), CueKind::Memory, 40_000)).unwrap();

    assert_eq!(run(cues::convert_memory_cues_to_hot(s.handle(), s.state(), track.clone())).unwrap(), 1);
    let cues = run(commands::track_cues(s.state(), track.clone())).unwrap();
    assert_eq!(cues.len(), 18, "one cue written, and the memory cue with nowhere to go is untouched");
    assert_eq!(
        cues.iter().find(|c| c.letter == "P").unwrap().position_ms,
        20_000,
        "the earlier memory cue took the last slot"
    );

    // Every slot is taken now, so a second conversion writes nothing at all.
    assert_eq!(run(cues::convert_memory_cues_to_hot(s.handle(), s.state(), track.clone())).unwrap(), 0);
    assert_eq!(run(commands::track_cues(s.state(), track.clone())).unwrap().len(), 18);

    // A track with no memory cues is the same no-op.
    let other = track_id(7);
    assert_eq!(run(cues::convert_memory_cues_to_hot(s.handle(), s.state(), other.clone())).unwrap(), 0);
    assert!(run(commands::track_cues(s.state(), other)).unwrap().is_empty());

    // Seventeen for the setup and one for the conversion: neither no-op
    // announced anything, because neither wrote anything.
    let announced = announced(18);
    assert_eq!(announced.len(), 18);
    assert!(announced.iter().all(|t| *t == track));
}

// ---------------------------------------------------------------- playing

#[test]
fn paused_move_commands_restart_the_tick_after_the_idle_ticker_stops() {
    for grid in [false, true] {
        let s = shell();
        let audio = s._dir.path().join("Paused Move.wav");
        write_wav(&audio, 10);
        let report = run(commands::import_files(s.handle(), s.state(), vec![audio.display().to_string()])).unwrap();
        let id = report.tracks[0].id.clone();
        run(commands::deck_load(s.handle(), s.state(), s.player(), s.preview(), "a".into(), id, 1)).unwrap();
        let loaded = s.pull_until("the paused deck to load", |t| t.a.loaded);
        assert!(!loaded.a.playing);

        s.wait_for_ticker_to_stop();
        let (sent, received) = std::sync::mpsc::channel();
        s.app.listen("deck:tick", move |event| {
            let _ = sent.send(serde_json::from_str::<serde_json::Value>(event.payload()).unwrap());
        });
        if grid {
            let times = (0..=20).map(|beat| f64::from(beat) * 500.0).collect();
            run(commands::deck_move_grid(s.handle(), s.player(), "a".into(), times, 2.0)).unwrap();
        } else {
            run(commands::deck_move(s.handle(), s.player(), "a".into(), 1_000.0)).unwrap();
        }
        s.pull_until("the paused move to reach the engine", |t| t.a.frames == i64::from(RATE));
        let tick = loop {
            let tick = received.recv_timeout(Duration::from_secs(2)).expect("a paused move must publish a new deck tick without PLAY");
            if tick["a"]["frames"].as_i64() == Some(i64::from(RATE)) { break tick; }
        };
        assert_eq!(tick["a"]["frames"].as_i64(), Some(i64::from(RATE)));
        assert_eq!(tick["a"]["playing"].as_bool(), Some(false));
        assert!(tick["a"]["generation"].as_u64().unwrap() > u64::from(loaded.a.generation));
    }
}

#[test]
fn a_paused_move_requested_from_the_final_idle_tick_is_not_lost() {
    let s = shell();
    let audio = s._dir.path().join("Closing Tick.wav");
    write_wav(&audio, 10);
    let report = run(commands::import_files(s.handle(), s.state(), vec![audio.display().to_string()])).unwrap();
    run(commands::deck_load(s.handle(), s.state(), s.player(), s.preview(), "a".into(), report.tracks[0].id.clone(), 1)).unwrap();
    s.pull_until("the paused deck to load", |t| t.a.loaded);
    s.wait_for_ticker_to_stop();

    let (sent, received) = std::sync::mpsc::channel();
    let count = std::sync::atomic::AtomicUsize::new(0);
    let handle = s.handle();
    let listener = s.app.listen("deck:tick", move |event| {
        let tick: serde_json::Value = serde_json::from_str(event.payload()).unwrap();
        let at = count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        // The fifth silent tick is the one after which the ticker stops.
        // Request a move inside its synchronous native event callback, while
        // the ticker still owns its running flag but has sampled the old head.
        if at == 5 {
            run(commands::deck_move(handle.clone(), handle.state::<Arc<Player>>(), "a".into(), 1_000.0)).unwrap();
        }
        let _ = sent.send((at, tick));
    });
    rbxport_lib::player::start_ticker(&s.handle());
    while received.recv_timeout(Duration::from_secs(2)).unwrap().0 != 5 {}
    s.pull_until("the move from the final tick to reach the engine", |t| t.a.frames == i64::from(RATE));
    loop {
        let (_, tick) = received.recv_timeout(Duration::from_secs(2)).expect("a move requested during the final idle tick must publish its new head");
        if tick["a"]["frames"].as_i64() == Some(i64::from(RATE)) {
            assert_eq!(tick["a"]["playing"].as_bool(), Some(false));
            break;
        }
    }
    s.app.unlisten(listener);
    s.wait_for_ticker_to_stop();
}

#[test]
fn an_imported_file_goes_into_a_playlist_and_plays_on_a_deck() {
    let s = shell();
    let audio = s._dir.path().join("Silent Two Seconds.wav");
    write_wav(&audio, 2);

    // Imported: the library grows by one, and the row is the file's.
    let report = run(commands::import_files(s.handle(), s.state(), vec![audio.display().to_string()])).unwrap();
    assert_eq!(report.imported, 1);
    assert!(report.skipped.is_empty());
    let id = report.tracks[0].id.clone();
    assert_eq!(run(commands::library_summary(s.state())).unwrap().track_count, 41);
    let (view, _) = s.open(ViewSpecDto { query: "silent".into(), ..collection_spec() });
    let rows = s.rows(view);
    assert_eq!(ids(&rows), [id.as_str()]);
    assert_eq!(rows[0].duration_sec, 2);

    // Into a playlist, and loaded from there.
    run(commands::add_tracks_to_playlist(s.handle(), s.state(), playlist_id(1), vec![id.clone()], None, None)).unwrap();
    assert_eq!(s.playlist_rows(&playlist_id(1)).len(), 6);

    // Nothing has opened the audio output yet: a window nobody played in
    // holds no device.
    assert!(s.sink.lock().unwrap().is_none());
    assert!(!s.deck_state().a.loaded);

    run(commands::deck_load(s.handle(), s.state(), s.player(), s.preview(), "a".into(), id.clone(), 1)).unwrap();
    let loaded = s.pull_until("the deck to load", |t| t.a.loaded);
    assert_eq!(loaded.sample_rate, RATE);
    assert_eq!(loaded.a.total_frames, u64::from(RATE) * 2);
    assert_eq!(loaded.a.load_id, 1);
    assert!(!loaded.a.playing);
    assert_eq!(loaded.a.frames, 0);
    assert!(!loaded.b.loaded, "the other deck is untouched");

    // Playing moves the clock; pausing stops it where it is.
    run(commands::deck_play(s.handle(), s.player(), s.preview(), "a".into())).unwrap();
    let playing = s.pull_until("the playhead to move", |t| t.a.frames > 4_096);
    assert!(playing.a.playing);
    run(commands::deck_pause(s.player(), "a".into())).unwrap();
    s.pull_until("the deck to pause", |t| !t.a.playing);
    // A pause is a fade, and the clock runs to the end of it; after that
    // the deck stays put however much the device pulls.
    let sink = s.sink.lock().unwrap().clone().unwrap();
    for _ in 0..8 {
        sink.pull(512);
    }
    let at = s.deck_state().a.frames;
    for _ in 0..8 {
        sink.pull(512);
    }
    assert_eq!(s.deck_state().a.frames, at, "a paused deck does not drift");

    // A seek lands where it was asked, in frames, whether paused or not.
    run(commands::deck_seek(s.handle(), s.player(), "a".into(), 500.0)).unwrap();
    let sought = s.pull_until("the seek to land", |t| t.a.frames == i64::from(RATE) / 2);
    assert!(sought.a.generation > loaded.a.generation, "the interface snaps rather than eases");

    // Unloaded: the deck is empty again.
    run(commands::deck_unload(s.player(), "a".into())).unwrap();
    let empty = s.pull_until("the deck to unload", |t| !t.a.loaded && t.a.frames == 0);
    assert_eq!(empty.a.frames, 0);
}

/// A WAV with a click every half second, so the analysis finds a tempo and
/// draws a waveform with something in it.
fn write_click_wav(path: &Path, seconds: u32) {
    let frames = RATE * seconds;
    let period = RATE / 2;
    let mut data = Vec::with_capacity(frames as usize * 2);
    for i in 0..frames {
        let since = i % period;
        let sample: i16 = if since < 400 { (20_000.0 * (1.0 - since as f32 / 400.0)) as i16 } else { 0 };
        data.extend_from_slice(&sample.to_le_bytes());
    }
    let data_len = u32::try_from(data.len()).unwrap();
    let mut out = Vec::with_capacity(44 + data.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1_u16.to_le_bytes()); // mono
    out.extend_from_slice(&RATE.to_le_bytes());
    out.extend_from_slice(&(RATE * 2).to_le_bytes());
    out.extend_from_slice(&2_u16.to_le_bytes());
    out.extend_from_slice(&16_u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(&data);
    std::fs::write(path, out).unwrap();
}

/// A small MP3 the import takes, under `name` in the shell's directory: the
/// file and its bytes.
fn write_key_mp3(s: &Shell, name: &str) -> (std::path::PathBuf, Vec<u8>) {
    let audio = s._dir.path().join(name);
    let seed = name.bytes().fold(0u8, u8::wrapping_add);
    let mut mp3 = Vec::new();
    for i in 0..40u8 {
        mp3.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x64]);
        mp3.extend(std::iter::repeat_n(i.wrapping_add(seed), 413));
    }
    std::fs::write(&audio, &mp3).unwrap();
    (audio, mp3)
}

/// A file's bytes and, where there is one, its inode: a write that replaces
/// the file shows even when it puts the same bytes back.
fn file_identity(path: &Path) -> (Vec<u8>, u64) {
    #[cfg(unix)]
    let inode = std::os::unix::fs::MetadataExt::ino(&std::fs::metadata(path).unwrap());
    #[cfg(not(unix))]
    let inode = 0;
    (std::fs::read(path).unwrap(), inode)
}

/// Preferences > Analysis > Key Analysis > "Write the value to the ID3 tag"
/// (#204): an edited key goes into the file's `TKEY` only with the setting
/// on, which the frontend says by sending `writeKeyTag`. The name goes in as
/// edited, as rekordbox's `modifyTrack` writes it [OBS chris-win11]. An edit
/// that leaves the key as it was does not touch the file: rekordbox's
/// `updateDB` hands only changed tracks on to `modifyTrackData` [static
/// 7.2.19 @0x100371814; #279].
#[test]
fn an_edited_key_goes_into_the_files_tag_only_with_the_preference_on() {
    let s = shell();
    let (audio, mp3) = write_key_mp3(&s, "issue-204 Key.mp3");
    let report = run(commands::import_files(s.handle(), s.state(), vec![audio.display().to_string()])).unwrap();
    let id = report.tracks[0].id.clone();
    s.state().write(|w| { w.ensure_detected_key("Am")?; w.ensure_detected_key("Fm") }).unwrap();

    run(details::set_track_field(s.handle(), s.state(), vec![id.clone()], "key".into(), "Am".into(), None, None)).unwrap();
    assert_eq!(std::fs::read(&audio).unwrap(), mp3, "off, the default: the file is not touched");

    run(details::set_track_field(s.handle(), s.state(), vec![id.clone()], "key".into(), "Fm".into(), Some(true), None)).unwrap();
    assert_eq!(rbl_db::key_tag::read_key(&audio).unwrap().as_deref(), Some("Fm"));
    assert!(std::fs::read(&audio).unwrap().ends_with(&mp3), "the audio is as it was");

    // The box typed into but left as it was: the panel still sends it.
    let tagged = file_identity(&audio);
    run(details::set_track_field(s.handle(), s.state(), vec![id.clone()], "key".into(), "Fm".into(), Some(true), None)).unwrap();
    assert_eq!(file_identity(&audio), tagged, "an unchanged key leaves the file alone");

    run(details::set_track_field(s.handle(), s.state(), vec![id.clone()], "key".into(), String::new(), Some(true), None)).unwrap();
    assert_eq!(rbl_db::key_tag::read_key(&audio).unwrap().unwrap_or_default(), "", "a cleared key empties the tag's");

    let cleared = file_identity(&audio);
    run(details::set_track_field(s.handle(), s.state(), vec![id], "key".into(), String::new(), Some(true), None)).unwrap();
    assert_eq!(file_identity(&audio), cleared, "clearing a key the track does not have leaves the file alone");
}

/// A key edited over several tracks, one of which already has it (#204):
/// rekordbox writes only the tracks whose key differs, so only their files
/// get the tag [static 7.2.19 `TrackInfoConcreteMediator::updateDB`
/// @0x100371814, `modifyTrack` -> `modifyTagData`; OBS #279 for the rows].
#[test]
fn a_key_edited_over_several_tracks_is_tagged_only_into_the_files_it_changed() {
    let s = shell();
    let (holding, holding_bytes) = write_key_mp3(&s, "issue-204 Holding.mp3");
    let (other, other_bytes) = write_key_mp3(&s, "issue-204 Other.mp3");
    let import = |path: &Path| {
        run(commands::import_files(s.handle(), s.state(), vec![path.display().to_string()])).unwrap().tracks[0].id.clone()
    };
    let (holding_id, other_id) = (import(&holding), import(&other));
    s.state().write(|w| w.ensure_detected_key("Am")).unwrap();
    run(details::set_track_field(s.handle(), s.state(), vec![holding_id.clone()], "key".into(), "Am".into(), None, None))
        .unwrap();
    assert_eq!(std::fs::read(&holding).unwrap(), holding_bytes);
    let before = file_identity(&holding);

    run(details::set_track_field(
        s.handle(),
        s.state(),
        vec![holding_id.clone(), other_id.clone()],
        "key".into(),
        "Am".into(),
        Some(true),
        None,
    ))
    .unwrap();

    assert_eq!(file_identity(&holding), before, "the track that already had Am keeps its file byte for byte");
    assert_eq!(rbl_db::key_tag::read_key(&other).unwrap().as_deref(), Some("Am"));
    assert!(std::fs::read(&other).unwrap().ends_with(&other_bytes), "the audio is as it was");
    for id in [holding_id, other_id] {
        assert_eq!(run(details::track_details(s.state(), id)).unwrap().key, "Am");
    }
}

/// An MP3 with an `ID3v2` tag holding `key` (none: no tag), imported: the file,
/// its bytes and the track's id (#507).
fn tagged_mp3(s: &Shell, name: &str, key: Option<&str>) -> (std::path::PathBuf, Vec<u8>, String) {
    let (audio, _) = write_key_mp3(s, name);
    if let Some(key) = key {
        rbl_db::key_tag::write_key(&audio, key).unwrap();
    }
    let id = run(commands::import_files(s.handle(), s.state(), vec![audio.display().to_string()])).unwrap().tracks[0].id.clone();
    let bytes = std::fs::read(&audio).unwrap();
    (audio, bytes, id)
}

fn key_of(s: &Shell, id: &str) -> String {
    run(details::track_details(s.state(), id.to_owned())).unwrap().key
}

fn file_key(path: &Path) -> Option<String> {
    rbl_db::key_tag::read_key(path).unwrap()
}

/// Sets the track's key straight in the database, as another program
/// would, outside the app's history.
fn set_key_elsewhere(s: &Shell, id: &str, key: &str) {
    let mut other = rbl_db::write::Writer::open(s.location.clone(), s._dir.path().join("other-backups")).unwrap();
    other.disable_automatic_backups();
    other.set_field(id, rbl_db::write::TrackField::Key, key).unwrap();
    drop(other);
    run(commands::reload_library(s.handle(), s.state())).unwrap();
}

/// #507 (Chris, 2026-10-22, option A): Undo of a key edit that wrote the
/// file's key tag puts back both the library's key and the file's, and Redo
/// writes both again.
#[test]
fn undo_and_redo_of_a_key_edit_restore_the_files_tag_with_the_library() {
    let s = shell();
    let (audio, original, id) = tagged_mp3(&s, "issue-507 Tagged.mp3", Some("Am"));
    s.state().write(|w| { w.ensure_detected_key("Am")?; w.ensure_detected_key("Fm")?; w.ensure_detected_key("Gm") }).unwrap();
    let imported = key_of(&s, &id);
    run(details::set_track_field(s.handle(), s.state(), vec![id.clone()], "key".into(), "Gm".into(), None, None)).unwrap();
    assert_eq!(std::fs::read(&audio).unwrap(), original, "a library-only edit");

    run(details::set_track_field(s.handle(), s.state(), vec![id.clone()], "key".into(), "Fm".into(), Some(true), None)).unwrap();
    assert_eq!((key_of(&s, &id), file_key(&audio)), ("Fm".into(), Some("Fm".into())));
    assert_eq!(commands::current_history(&s.state()).undo_label.as_deref(), Some("Track Edit"));

    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!((key_of(&s, &id), file_key(&audio)), ("Gm".into(), Some("Am".into())));
    assert_eq!(std::fs::read(&audio).unwrap(), original, "the tag is as it was");

    run(commands::redo_edit(s.handle(), s.state())).unwrap();
    assert_eq!((key_of(&s, &id), file_key(&audio)), ("Fm".into(), Some("Fm".into())));

    // Back past the key edit to the library-only one: the file stays.
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    let restored = file_identity(&audio);
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(key_of(&s, &id), imported);
    assert_eq!(file_identity(&audio), restored, "Undo of an edit that wrote no tag writes none");
    run(commands::redo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(file_identity(&audio), restored, "nor does its Redo");
}

/// #507: a file whose tag had no key gets none back on Undo; an MP3 that
/// had no tag at all comes back byte for byte.
#[test]
fn undo_of_a_key_written_into_a_file_without_one_takes_the_key_out_again() {
    let s = shell();
    let (audio, original, id) = tagged_mp3(&s, "issue-507 Bare.mp3", None);
    s.state().write(|w| w.ensure_detected_key("Dbm")).unwrap();
    assert_eq!(key_of(&s, &id), "");

    run(details::set_track_field(s.handle(), s.state(), vec![id.clone()], "key".into(), "Dbm".into(), Some(true), None)).unwrap();
    assert_eq!(file_key(&audio), Some("Dbm".into()));

    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(key_of(&s, &id), "");
    assert_eq!(file_key(&audio), None);
    assert_eq!(std::fs::read(&audio).unwrap(), original);

    run(commands::redo_edit(s.handle(), s.state())).unwrap();
    assert_eq!((key_of(&s, &id), file_key(&audio)), ("Dbm".into(), Some("Dbm".into())));
}

/// #507: a WAV, which rekordbox writes no key into, gets no file write from
/// the edit, so its Undo and Redo are the library's only.
#[test]
fn a_key_edit_that_wrote_no_file_undoes_in_the_library_only() {
    let s = shell();
    let audio = s._dir.path().join("issue-507 Click.wav");
    write_click_wav(&audio, 2);
    let id = run(commands::import_files(s.handle(), s.state(), vec![audio.display().to_string()])).unwrap().tracks[0].id.clone();
    s.state().write(|w| w.ensure_detected_key("Am")).unwrap();
    let before = file_identity(&audio);

    run(details::set_track_field(s.handle(), s.state(), vec![id.clone()], "key".into(), "Am".into(), Some(true), None)).unwrap();
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(key_of(&s, &id), "");
    run(commands::redo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(key_of(&s, &id), "Am");
    assert_eq!(file_identity(&audio), before);
}

/// #507 with #506's policy: a key tag changed in the file since (another
/// app, a tagger) refuses the Undo. Neither the library nor the file is
/// written, the newer tag stays, and only that entry leaves the history.
#[test]
fn undo_of_a_key_edit_is_refused_when_the_files_tag_changed_since() {
    let s = shell();
    let (audio, _, id) = tagged_mp3(&s, "issue-507 Retagged.mp3", Some("Am"));
    s.state().write(|w| w.ensure_detected_key("Fm")).unwrap();
    run(commands::set_track_rating(s.handle(), s.state(), vec![id.clone()], 3)).unwrap();
    run(details::set_track_field(s.handle(), s.state(), vec![id.clone()], "key".into(), "Fm".into(), Some(true), None)).unwrap();

    rbl_db::key_tag::write_key(&audio, "Gm").unwrap();
    let retagged = file_identity(&audio);

    let error = run(commands::undo_edit(s.handle(), s.state())).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Conflict);
    assert_eq!(
        error.message,
        "Can't undo Track Edit: the key tag of “issue-507 Retagged.mp3” has changed since. The newer change was kept."
    );
    assert_eq!(key_of(&s, &id), "Fm", "the library keeps the edited key");
    assert_eq!(file_identity(&audio), retagged, "the newer tag stays");
    let history = commands::current_history(&s.state());
    assert_eq!(history.undo_label.as_deref(), Some("Track Edit"), "the rating edit is still there");
    assert!(!history.can_redo);
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(run(details::track_details(s.state(), id)).unwrap().rating, 0);
}

/// #507: a key changed in the library since refuses the Redo, and the file,
/// whose tag the Undo put back, is not written either.
#[test]
fn redo_of_a_key_edit_is_refused_when_the_library_key_changed_since() {
    let s = shell();
    let (audio, _, id) = tagged_mp3(&s, "issue-507 Library.mp3", Some("Am"));
    s.state().write(|w| { w.ensure_detected_key("Fm")?; w.ensure_detected_key("Gm") }).unwrap();
    run(details::set_track_field(s.handle(), s.state(), vec![id.clone()], "key".into(), "Fm".into(), Some(true), None)).unwrap();
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    let undone = file_identity(&audio);

    set_key_elsewhere(&s, &id, "Gm");

    let error = run(commands::redo_edit(s.handle(), s.state())).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Conflict);
    assert_eq!(error.message, "Can't redo Track Edit: the track has changed since. The newer change was kept.");
    assert_eq!(key_of(&s, &id), "Gm");
    assert_eq!(file_identity(&audio), undone, "the file is not written");
    assert_eq!(run(commands::redo_edit(s.handle(), s.state())).unwrap_err().kind, ErrorKind::NotFound);
}

/// #507: a file that cannot be written back (made read-only since) fails
/// the Undo with nothing changed: the other file the edit wrote is put back
/// as it was, the library keeps the edited key, and the entry stays to be
/// tried again once the file can be written.
#[cfg(unix)]
#[test]
fn a_failed_tag_write_undoes_nothing_and_keeps_the_entry() {
    use std::os::unix::fs::PermissionsExt;
    let s = shell();
    let (first, _, first_id) = tagged_mp3(&s, "issue-507 First.mp3", Some("Am"));
    let (locked, _, locked_id) = tagged_mp3(&s, "issue-507 Locked.mp3", Some("Am"));
    s.state().write(|w| w.ensure_detected_key("Fm")).unwrap();
    let imported = (key_of(&s, &first_id), key_of(&s, &locked_id));
    run(details::set_track_field(
        s.handle(),
        s.state(),
        vec![first_id.clone(), locked_id.clone()],
        "key".into(),
        "Fm".into(),
        Some(true),
        None,
    ))
    .unwrap();
    assert_eq!((file_key(&first), file_key(&locked)), (Some("Fm".into()), Some("Fm".into())));

    // Undo runs last first, so the second track's file is written back
    // first; the first one's, locked, then fails, and the second has to be
    // put back.
    std::fs::set_permissions(&first, std::fs::Permissions::from_mode(0o444)).unwrap();
    let error = run(commands::undo_edit(s.handle(), s.state())).unwrap_err();
    assert_ne!(error.kind, ErrorKind::Conflict);
    assert_eq!(
        error.message,
        "Can't undo Track Edit: the key could not be written to “issue-507 First.mp3” (the file is read-only). Nothing was changed."
    );
    assert_eq!((file_key(&first), file_key(&locked)), (Some("Fm".into()), Some("Fm".into())), "the written file was put back");
    assert_eq!((key_of(&s, &first_id), key_of(&s, &locked_id)), ("Fm".into(), "Fm".into()));
    assert_eq!(commands::current_history(&s.state()).undo_label.as_deref(), Some("Track Edit"), "the entry stays");

    std::fs::set_permissions(&first, std::fs::Permissions::from_mode(0o644)).unwrap();
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!((file_key(&first), file_key(&locked)), (Some("Am".into()), Some("Am".into())));
    assert_eq!((key_of(&s, &first_id), key_of(&s, &locked_id)), imported);
}

/// #507: a file the edit wrote that is gone since is a change made since:
/// the Undo is refused and leaves the library's key, and only the entry
/// goes.
#[test]
fn undo_of_a_key_edit_whose_file_is_gone_is_refused() {
    let s = shell();
    let (audio, _, id) = tagged_mp3(&s, "issue-507 Gone.mp3", Some("Am"));
    s.state().write(|w| w.ensure_detected_key("Fm")).unwrap();
    run(details::set_track_field(s.handle(), s.state(), vec![id.clone()], "key".into(), "Fm".into(), Some(true), None)).unwrap();
    std::fs::remove_file(&audio).unwrap();

    let error = run(commands::undo_edit(s.handle(), s.state())).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Conflict);
    assert_eq!(error.message, "Can't undo Track Edit: “issue-507 Gone.mp3” is no longer there. The newer change was kept.");
    assert_eq!(key_of(&s, &id), "Fm");
    assert!(!commands::current_history(&s.state()).can_undo);
}

/// Twenty seconds of an A minor triad as 16-bit mono AIFF: something with a
/// key for analysis to find, in a format rekordbox writes a key into.
fn write_chord_aiff(path: &Path) {
    let rate = 44_100u32;
    let frames = rate * 20;
    let mut ssnd = vec![0u8; 8];
    for n in 0..frames {
        let t = f64::from(n) / f64::from(rate);
        let v: f64 = [220.0, 261.63, 329.63].iter().map(|f| (2.0 * std::f64::consts::PI * f * t).sin()).sum::<f64>() / 4.0;
        ssnd.extend_from_slice(&((v * 20_000.0) as i16).to_be_bytes());
    }
    let mut comm = Vec::new();
    comm.extend_from_slice(&1_u16.to_be_bytes());
    comm.extend_from_slice(&frames.to_be_bytes());
    comm.extend_from_slice(&16_u16.to_be_bytes());
    comm.extend_from_slice(&[0x40, 0x0E, 0xAC, 0x44, 0, 0, 0, 0, 0, 0]);
    let mut body = b"AIFF".to_vec();
    for (id, chunk) in [(b"COMM", &comm), (b"SSND", &ssnd)] {
        body.extend_from_slice(id);
        body.extend_from_slice(&(chunk.len() as u32).to_be_bytes());
        body.extend_from_slice(chunk);
    }
    let mut out = b"FORM".to_vec();
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(&body);
    std::fs::write(path, out).unwrap();
}

/// "Write the value to the ID3 tag" after analysis (#204): the detected key
/// goes into the file in the notation rekordbox stores it in — the classic
/// name under Classic, the Camelot code under Alphanumeric [OBS chris-win11:
/// `Dbm`, then `12A`, for the same track] — and nothing goes in without it.
#[test]
fn analysis_writes_the_detected_key_into_the_file_in_the_display_notation() {
    use rbxport_lib::analysis::AnalysisSettings;
    let s = shell();
    s.app.manage(Arc::new(rbxport_lib::grid::GridEditor::at(&s._dir.path().join("editor"))));
    let audio = s._dir.path().join("issue-204 Chord.aiff");
    write_chord_aiff(&audio);
    let report = run(commands::import_files(s.handle(), s.state(), vec![audio.display().to_string()])).unwrap();
    let id = report.tracks[0].id.clone();
    let key_only = AnalysisSettings { bpm_grid: false, ..AnalysisSettings::default() };
    let analyse = |notation: Option<&str>, display: Option<&str>, settings: AnalysisSettings| {
        run(rbxport_lib::analysis::analyse_track(
            s.handle(),
            s.state(),
            s.app.state::<Arc<rbxport_lib::grid::GridEditor>>(),
            id.clone(),
            None,
            Some(settings),
            notation.map(|n| serde_json::from_str(&format!("\"{n}\"")).unwrap()),
            None,
            display.map(|n| serde_json::from_str(&format!("\"{n}\"")).unwrap()),
        ))
        .expect("the chord analyses")
    };

    let untouched = std::fs::read(&audio).unwrap();
    let result = analyse(None, None, key_only.clone());
    assert!(!result.key.is_empty(), "a triad has a key");
    assert_eq!(std::fs::read(&audio).unwrap(), untouched, "the preference off: no write");

    let result = analyse(Some("classic"), Some("classic"), key_only.clone());
    assert_eq!(rbl_db::key_tag::read_key(&audio).unwrap().as_deref(), Some(result.key.as_str()));

    let alphanumeric = analyse(Some("alphanumeric"), Some("alphanumeric"), key_only.clone());
    let camelot = rbl_core::musickey::parse(&result.key).map(|k| {
        rbl_analysis::MusicalKey { name: result.key.clone(), tonic: k.pitch, minor: k.mode == rbl_core::musickey::Mode::Minor }.camelot()
    });
    assert_eq!(rbl_db::key_tag::read_key(&audio).unwrap(), camelot);
    let db = Db::open(s.location.clone(), OpenMode::ReadOnly).unwrap();
    let (key_id, scale_name): (String, String) = db.connection().query_row(
        "SELECT c.KeyID, k.ScaleName FROM djmdContent c JOIN djmdKey k ON k.ID = c.KeyID WHERE c.ID = ?1",
        [&id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap();
    assert!(!key_id.is_empty());
    assert_eq!(Some(scale_name), camelot, "analysis must persist the selected notation through KeyID");
    assert_eq!(Some(alphanumeric.key.as_str()), camelot.as_deref());

    // The display preference is independent of the optional audio-tag write.
    let tagged = std::fs::read(&audio).unwrap();
    let classic = analyse(None, Some("classic"), key_only.clone());
    assert_eq!(classic.key, result.key);
    assert_eq!(std::fs::read(&audio).unwrap(), tagged);
    let alphanumeric = analyse(None, Some("alphanumeric"), AnalysisSettings::default());
    assert_eq!(Some(alphanumeric.key.as_str()), camelot.as_deref());
    assert_eq!(std::fs::read(&audio).unwrap(), tagged);
    let db = Db::open(s.location.clone(), OpenMode::ReadOnly).unwrap();
    let stored: (String, String) = db.connection().query_row(
        "SELECT c.KeyID, k.ScaleName FROM djmdContent c JOIN djmdKey k ON k.ID = c.KeyID WHERE c.ID = ?1",
        [&id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap();
    assert_eq!(stored.0, key_id, "full analysis keeps the same key identity");
    assert_eq!(Some(stored.1), camelot);
    run(commands::reload_library(s.handle(), s.state())).unwrap();
    let (view, _) = s.open(collection_spec());
    let row = s.rows(view).into_iter().find(|row| row.id == id).unwrap();
    assert_eq!(row.key, alphanumeric.key, "the reloaded browser row exposes the saved key");
}

// ------------------------------- #1434: analysis of a file lofty cannot rewrite

/// The chord AIFF of [`write_chord_aiff`] with a last `ID3 ` chunk holding a
/// `TKEY`, odd-sized and without the pad byte the format asks for, its
/// `FORM` size counting only what is there: a layout some taggers leave.
/// lofty 0.22 drops that chunk by its size plus a pad byte, one byte past
/// the end of the file.
fn write_chord_aiff_with_unpadded_id3(path: &Path) -> Vec<u8> {
    write_chord_aiff(path);
    let mut bytes = std::fs::read(path).unwrap();
    // ID3v2.4, one UTF-8 `TKEY` of "Am": a 10-byte header and a 13-byte frame.
    let mut tag = b"ID3\x04\x00\x00\x00\x00\x00\x0D".to_vec();
    tag.extend_from_slice(b"TKEY\x00\x00\x00\x03\x00\x00\x03Am");
    assert_eq!(tag.len() % 2, 1, "an odd-sized chunk");
    bytes.extend_from_slice(b"ID3 ");
    bytes.extend_from_slice(&u32::try_from(tag.len()).unwrap().to_be_bytes());
    bytes.extend_from_slice(&tag);
    let form = u32::try_from(bytes.len() - 8).unwrap();
    bytes[4..8].copy_from_slice(&form.to_be_bytes());
    std::fs::write(path, &bytes).unwrap();
    bytes
}

/// One `analyse_track` call as the Analyze queue makes it: the deck drawing
/// on, and the key written into the file when `key_tag` is.
fn analyse_drawn(
    s: &Shell,
    id: &str,
    settings: rbxport_lib::analysis::AnalysisSettings,
    key_tag: bool,
) -> Result<rbxport_lib::analysis::AnalysisResultDto, rbxport_lib::AppError> {
    let notation = key_tag.then(|| serde_json::from_str("\"classic\"").unwrap());
    run(rbxport_lib::analysis::analyse_track(
        s.handle(),
        s.state(),
        s.app.state::<Arc<rbxport_lib::grid::GridEditor>>(),
        id.to_owned(),
        None,
        Some(settings),
        notation,
        Some(true),
        Some(serde_json::from_str("\"classic\"").unwrap()),
    ))
}

/// The files in `dir`, by name: a temporary copy left by a failed tag write
/// would show here.
fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> =
        std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

/// #1434: analysing such an AIFF with "Write the value to the ID3 tag" on
/// panicked in the key write after the analysis was saved, and the command
/// failed with an internal error. The analysis stands, as with any file a
/// key cannot be written into: the result is returned, the files and the row
/// agree, the audio file keeps its bytes, no copy is left beside it, and the
/// deck's drawing is over. With the preference off nothing touches the file.
#[test]
fn analysing_an_aiff_whose_last_odd_id3_chunk_lacks_its_pad_byte_saves_the_analysis_and_leaves_the_file() {
    use rbxport_lib::analysis::AnalysisSettings;
    let s = shell();
    s.app.manage(Arc::new(rbxport_lib::grid::GridEditor::at(&s._dir.path().join("editor"))));
    let folder = s._dir.path().join("issue-1434");
    std::fs::create_dir(&folder).unwrap();
    let audio = folder.join("issue-1434 Unpadded.aiff");
    let bytes = write_chord_aiff_with_unpadded_id3(&audio);
    assert_eq!(rbl_db::key_tag::read_key(&audio).unwrap().as_deref(), Some("Am"), "the tag reads");
    let report = run(commands::import_files(s.handle(), s.state(), vec![audio.display().to_string()])).unwrap();
    let id = report.tracks[0].id.clone();
    let before = names_in(&folder);

    for (settings, key_tag) in [
        (AnalysisSettings::default(), true),
        (AnalysisSettings { bpm_grid: false, ..AnalysisSettings::default() }, true),
        (AnalysisSettings::default(), false),
    ] {
        let what = format!("bpm_grid {} key_tag {key_tag}", settings.bpm_grid);
        let result = analyse_drawn(&s, &id, settings.clone(), key_tag).unwrap_or_else(|e| panic!("{what}: {e:?}"));
        assert!(!result.key.is_empty(), "{what}: a triad has a key");
        assert_eq!(std::fs::read(&audio).unwrap(), bytes, "{what}: the file keeps its bytes");
        assert_eq!(names_in(&folder), before, "{what}: no copy is left beside it");

        let db = Db::open(s.location.clone(), OpenMode::ReadOnly).unwrap();
        let (scale, path): (String, String) = db
            .connection()
            .query_row(
                "SELECT k.ScaleName, c.AnalysisDataPath FROM djmdContent c JOIN djmdKey k ON k.ID = c.KeyID WHERE c.ID = ?1",
                [&id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(scale, result.key, "{what}: the row has the key the answer names");
        if settings.bpm_grid {
            assert_eq!(path, result.analysis_path, "{what}: the row names the files");
            let dat = rbl_anlz::resolve(&s.state().share_root(), &path).unwrap();
            let anlz = rbl_anlz::Anlz::read(&dat).expect("the DAT is there");
            assert_eq!(anlz.beat_grid().unwrap().len() as u32, result.beats, "{what}: the grid the answer counts");
            // The drawing is over: the deck is served the saved preview.
            let served = run(commands::track_waveform(s.state(), id.clone(), "pwav".into(), None, None)).unwrap();
            let tauri::ipc::InvokeResponseBody::Raw(served) = tauri::ipc::IpcResponse::body(served).unwrap() else {
                panic!("{what}: raw waveform bytes")
            };
            assert_eq!(served, anlz.waveform(b"PWAV").unwrap().1, "{what}: the saved waveform, not the drawing");
        }
    }
}

/// #1434: that AIFF cut short anywhere in its first bytes or its trailing
/// `ID3 ` chunk, analysed again with the key write on and off: the command
/// answers or refuses, never panics. A refusal leaves the row as it was; the
/// file keeps its bytes unless the detected key was written into it, and no
/// copy is left beside it.
#[test]
fn analysing_a_truncated_aiff_answers_or_refuses_never_panics() {
    use rbxport_lib::analysis::AnalysisSettings;
    let s = shell();
    s.app.manage(Arc::new(rbxport_lib::grid::GridEditor::at(&s._dir.path().join("editor"))));
    let folder = s._dir.path().join("issue-1434-cut");
    std::fs::create_dir(&folder).unwrap();
    let audio = folder.join("issue-1434 Cut.aiff");
    let seed = write_chord_aiff_with_unpadded_id3(&audio);
    let report = run(commands::import_files(s.handle(), s.state(), vec![audio.display().to_string()])).unwrap();
    let id = report.tracks[0].id.clone();
    let key_only = AnalysisSettings { bpm_grid: false, ..AnalysisSettings::default() };
    let stored = |s: &Shell| -> (Option<String>, Option<i64>) {
        let db = Db::open(s.location.clone(), OpenMode::ReadOnly).unwrap();
        db.connection()
            .query_row("SELECT KeyID, BPM FROM djmdContent WHERE ID = ?1", [&id], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
    };
    for cut in (0..64).step_by(4).chain(seed.len() - 40..seed.len()) {
        let bytes = &seed[..cut];
        for key_tag in [true, false] {
            std::fs::write(&audio, bytes).unwrap();
            let what = format!("cut at {cut} of {}, key_tag {key_tag}", seed.len());
            let row_before = stored(&s);
            match analyse_drawn(&s, &id, key_only.clone(), key_tag) {
                Ok(result) => {
                    let now = std::fs::read(&audio).unwrap();
                    if now != bytes {
                        assert!(key_tag, "{what}: the file changed with the key write off");
                        assert_eq!(rbl_db::key_tag::read_key(&audio).unwrap().as_deref(), Some(result.key.as_str()), "{what}");
                    }
                }
                Err(e) => {
                    assert_ne!(e.kind, ErrorKind::Internal, "{what}: {e:?}");
                    assert_eq!(stored(&s), row_before, "{what}: a refusal leaves the row");
                    assert_eq!(std::fs::read(&audio).unwrap(), bytes, "{what}: the file keeps its bytes");
                }
            }
            let left = names_in(&folder);
            assert_eq!(left.len(), 1, "{what}: no copy is left beside it: {left:?}");
        }
    }
}

/// What Auto Analysis does after File > Import: the imported track's id goes
/// to `analyse_track`, and once the queue drains the library is re-read. The
/// track must then have a waveform and a grid to edit (#132).
#[test]
fn an_imported_file_analyses_into_a_waveform_and_a_grid() {
    let s = shell();
    s.app.manage(Arc::new(rbxport_lib::grid::GridEditor::at(&s._dir.path().join("editor"))));
    let audio = s._dir.path().join("Click Track.wav");
    write_click_wav(&audio, 20);

    let report = run(commands::import_files(s.handle(), s.state(), vec![audio.display().to_string()])).unwrap();
    assert_eq!(report.imported, 1);
    let id = report.tracks[0].id.clone();
    let row = |s: &Shell| {
        let (view, _) = s.open(ViewSpecDto { query: "click track".into(), ..collection_spec() });
        let rows = s.rows(view);
        assert_eq!(ids(&rows), [id.as_str()]);
        rows[0].clone()
    };
    assert_eq!(row(&s).analysed, 0, "an import alone is not analysed, as in rekordbox with Auto Analysis off");

    let result = run(rbxport_lib::analysis::analyse_track(
        s.handle(),
        s.state(),
        s.app.state::<Arc<rbxport_lib::grid::GridEditor>>(),
        id.clone(),
        None,
        None,
        None,
        None,
        None,
    ))
    .expect("the imported track analyses");
    assert_eq!(result.track_id, id);
    assert!(result.bpm_x100 > 0, "a click track has a tempo");
    assert!(result.beats > 0, "and a grid");
    assert!(!result.analysis_path.is_empty());

    run(commands::reload_library(s.handle(), s.state())).unwrap();
    assert_ne!(row(&s).analysed, 0, "the row says it is analysed, so the deck draws its waveform");
    let dat = rbl_anlz::resolve(&s.state().share_root(), &result.analysis_path).unwrap();
    let anlz = rbl_anlz::Anlz::read(&dat).expect("the DAT is there");
    assert_eq!(anlz.waveform(b"PWAV").unwrap().1.len(), 400, "the preview waveform");
    assert_eq!(anlz.beat_grid().unwrap().len() as u32, result.beats, "the grid the GRID panel edits");
    let ext = rbl_anlz::Anlz::read(&rbl_anlz::sibling(&dat, "EXT")).expect("the EXT is there");
    assert!(ext.waveform(b"PWV5").is_some(), "the colour detail waveform");
}

#[test]
fn a_track_whose_file_is_gone_is_refused_at_load_rather_than_failing_later() {
    let s = shell();
    // The fixture's tracks point at files that do not exist. That is caught
    // when the deck is asked for one, not by the engine mid-play.
    let err = run(commands::deck_load(s.handle(), s.state(), s.player(), s.preview(), "a".into(), "no-such-track".into(), 1))
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::NotFound);
    assert!(s.sink.lock().unwrap().is_none(), "the audio output was not opened for it");
}

/// rekordbox opens a track only when its file is there, and otherwise says
/// "Load error. The file could not be found." in the status bar and leaves
/// the deck alone [OBS static, rekordbox 7.2.19
/// `UiPlayer::handleMessageDragAndDrop` @0x101abadc4/0x101abb0f4].
#[test]
fn a_library_track_whose_file_is_gone_is_refused_in_rekordboxs_words() {
    let s = shell();
    let err = run(commands::deck_load(s.handle(), s.state(), s.player(), s.preview(), "a".into(), track_id(0), 1))
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::NotFound);
    assert_eq!(err.message, "Load error. The file could not be found.");
    assert!(s.sink.lock().unwrap().is_none(), "the audio output was not opened for it");
    assert!(!s.deck_state().a.loaded);
}

/// Relocate refuses a file the collection already holds, writing nothing,
/// as rekordbox's `MissingFileTable::showFileChooser` does ("This file is
/// already in the collection.") [OBS static @0x1012a8408].
#[test]
fn relocate_refuses_a_file_the_collection_already_holds() {
    let s = shell();
    let held = write_wav(&s._dir.path().join("held.wav"), 1).display().to_string();
    let report = run(commands::import_files(s.handle(), s.state(), vec![held.clone()])).unwrap();
    assert_eq!(report.imported, 1);
    let before = s.state().library().unwrap().audio_path_of(&track_id(1)).map(str::to_owned);

    let taken = run(commands::relocate_track(s.handle(), s.state(), track_id(1), held, None)).unwrap();
    assert_eq!(taken.relocated, 0);
    assert_eq!(taken.in_collection_total, 1);
    assert_eq!(s.state().library().unwrap().audio_path_of(&track_id(1)).map(str::to_owned), before, "nothing written");

    let free = write_wav(&s._dir.path().join("free.wav"), 1).display().to_string();
    assert!(run(commands::relocate_track(s.handle(), s.state(), track_id(1), free.clone(), None)).unwrap().relocated == 1);
    assert_eq!(s.state().library().unwrap().audio_path_of(&track_id(1)), Some(free.as_str()));
}

/// `FolderPath`, `FileNameL` and `rb_file_id` of a track, as stored.
fn file_link(s: &Shell, track: &str) -> (Option<String>, Option<String>, Option<String>) {
    let db = Db::open(s.location.clone(), OpenMode::ReadOnly).unwrap();
    db.connection()
        .query_row(
            "SELECT FolderPath, FileNameL, rb_file_id FROM djmdContent WHERE ID = ?1",
            [track],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap()
}

/// #502: one Relocate is one "Relocate" entry. Undo points the track back
/// at its old file, which is still missing, with its old file number;
/// Redo at the chosen file again. No file is moved or deleted.
#[test]
fn a_relocate_is_one_undo_that_restores_the_old_link() {
    let s = shell();
    let track = track_id(2);
    let before = file_link(&s, &track);
    let chosen = write_wav(&s._dir.path().join("chosen 502.wav"), 1);
    let path = chosen.display().to_string();

    assert!(run(commands::relocate_track(s.handle(), s.state(), track.clone(), path.clone(), None)).unwrap().relocated == 1);
    let after = file_link(&s, &track);
    assert_eq!(after.0.as_deref(), Some(path.as_str()));
    assert_eq!(after.1, before.1, "manual Relocate preserves FileNameL across the IPC command");
    assert_eq!(after.2, Some(rbl_db::file_id::column(&chosen)));
    let history = commands::current_history(&s.state());
    assert_eq!(history.undo_label.as_deref(), Some("Relocate"));

    let undone = undo(&s);
    assert_eq!(file_link(&s, &track), before);
    assert_eq!(s.state().library().unwrap().audio_path_of(&track), before.0.as_deref(), "the list shows the old path");
    assert!(!undone.can_undo);
    assert_eq!(undone.redo_label.as_deref(), Some("Relocate"));
    assert!(chosen.is_file(), "the chosen file stays where it is");

    redo(&s);
    assert_eq!(file_link(&s, &track), after);
    assert_eq!(s.state().library().unwrap().audio_path_of(&track), Some(path.as_str()));
}

/// #502 under #506's policy: a track pointed elsewhere since by something
/// outside the history keeps its newer file; only the Relocate entry goes,
/// and the earlier entries still undo.
#[test]
fn undo_of_a_relocate_refuses_a_track_pointed_elsewhere_since_and_keeps_the_rest() {
    let s = shell();
    let track = track_id(3);
    run(commands::rename_playlist(s.handle(), s.state(), playlist_id(0), "Renamed 502".into())).unwrap();
    let chosen = write_wav(&s._dir.path().join("chosen.wav"), 1).display().to_string();
    assert!(run(commands::relocate_track(s.handle(), s.state(), track.clone(), chosen, None)).unwrap().relocated == 1);

    let elsewhere = write_wav(&s._dir.path().join("elsewhere.wav"), 1);
    let mut other = external(&s);
    other.disable_automatic_backups();
    other.relocate(&track, &elsewhere).unwrap();
    drop(other);
    let newer = file_link(&s, &track);

    let error = run(commands::undo_edit(s.handle(), s.state())).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Conflict);
    assert_eq!(
        error.message,
        "Can't undo Relocate: the track has been pointed at another file since. The newer change was kept."
    );
    assert_eq!(file_link(&s, &track), newer, "the newer file is kept");
    let history = commands::current_history(&s.state());
    assert_eq!(history.undo_label.as_deref(), Some("Rename Playlist"));
    assert!(!history.can_redo);
    undo(&s);
    assert_eq!(s.node("Playlist 0").id, playlist_id(0), "the unrelated rename still undoes");
}

#[test]
fn auto_analysis_is_offered_the_unanalysed_tracks_whose_files_are_there_a_page_at_a_time() {
    let s = shell();
    // The fixture's own tracks are analysed and their files are elsewhere;
    // freshly imported files are not analysed yet.
    let files: Vec<String> = ["a.wav", "b.wav", "c.wav"]
        .iter()
        .map(|name| write_wav(&s._dir.path().join(name), 1).display().to_string())
        .collect();
    let report = run(commands::import_files(s.handle(), s.state(), files)).unwrap();
    assert_eq!(report.imported, 3);
    let imported: Vec<String> = report.tracks.iter().map(|t| t.id.clone()).collect();
    // One of them loses its file: there is nothing to analyse there.
    std::fs::remove_file(s._dir.path().join("b.wav")).unwrap();

    let first = run(commands::unanalysed_tracks(s.state(), 0, 1)).unwrap();
    assert_eq!(first.tracks.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), [imported[0].as_str()]);
    assert_eq!(first.tracks[0].title, "a");
    let from = first.next.expect("more to come");
    let second = run(commands::unanalysed_tracks(s.state(), from, 1)).unwrap();
    assert_eq!(second.tracks.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), [imported[2].as_str()]);
    assert_eq!(second.next, None, "the scan reached the end");

    let err = run(commands::unanalysed_tracks(s.state(), 0, commands::MAX_ROWS + 1)).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Malformed);
}

#[test]
fn the_two_decks_play_independently_and_the_master_level_is_the_engine_s() {
    let s = shell();
    let a = write_wav(&s._dir.path().join("a.wav"), 1);
    let b = write_wav(&s._dir.path().join("b.wav"), 3);
    let report = run(commands::import_files(
        s.handle(),
        s.state(),
        vec![a.display().to_string(), b.display().to_string()],
    ))
    .unwrap();
    assert_eq!(report.imported, 2);
    let (id_a, id_b) = (report.tracks[0].id.clone(), report.tracks[1].id.clone());

    run(commands::deck_load(s.handle(), s.state(), s.player(), s.preview(), "a".into(), id_a, 1)).unwrap();
    run(commands::deck_load(s.handle(), s.state(), s.player(), s.preview(), "b".into(), id_b, 2)).unwrap();
    s.pull_until("both decks to load", |t| t.a.loaded && t.b.loaded);

    run(commands::set_master_level(s.handle(), s.player(), s.preview(), 0.5)).unwrap();
    assert!((s.deck_state().master - 0.5).abs() < 1e-6);

    run(commands::deck_play(s.handle(), s.player(), s.preview(), "b".into())).unwrap();
    let tick = s.pull_until("deck B to move", |t| t.b.frames > 4_096);
    assert!(tick.b.playing);
    assert!(!tick.a.playing);
    assert_eq!(tick.a.frames, 0, "deck A stays put while B plays");

    // Deck A's one second runs out; deck B is still going.
    run(commands::deck_play(s.handle(), s.player(), s.preview(), "a".into())).unwrap();
    let ended = s.pull_until("deck A to reach its end", |t| !t.a.playing && t.a.frames > 0);
    assert!(ended.b.playing);
    assert!(ended.b.frames > ended.a.frames);
}

#[test]
fn a_waveform_click_previews_the_track_without_loading_a_deck() {
    let s = shell();
    let a = write_wav(&s._dir.path().join("deck.wav"), 3);
    let b = write_wav(&s._dir.path().join("preview.wav"), 4);
    let report = run(commands::import_files(
        s.handle(),
        s.state(),
        vec![a.display().to_string(), b.display().to_string()],
    ))
    .unwrap();
    let (on_deck, previewed) = (report.tracks[0].id.clone(), report.tracks[1].id.clone());

    // Nothing previewed yet: no preview output opened, and an idle state.
    assert_eq!(s.preview_state(), PreviewStateDto { track: None, playing: false, position_ms: 0.0, duration_ms: 0.0 });
    assert!(s.preview_sink.lock().unwrap().is_none());

    // Deck A is playing something else.
    run(commands::deck_load(s.handle(), s.state(), s.player(), s.preview(), "a".into(), on_deck.clone(), 1)).unwrap();
    s.pull_until("deck A to load", |t| t.a.loaded);
    run(commands::deck_play(s.handle(), s.player(), s.preview(), "a".into())).unwrap();
    s.pull_until("deck A to play", |t| t.a.playing && t.a.frames > 0);

    // A click halfway across the second track's waveform.
    run(commands::preview_play(s.handle(), s.state(), s.player(), s.preview(), previewed.clone(), 2_000.0)).unwrap();
    // rekordbox outside PERFORMANCE mode pauses the decks for a preview.
    let decks = s.pull_until("deck A to pause", |t| !t.a.playing);
    assert_eq!(decks.a.load_id, 1, "the deck keeps its own track; the preview did not load onto it");
    let playing = s.pull_preview_until("the preview to move past the click", |p| p.playing && p.position_ms > 2_050.0);
    assert_eq!(playing.track.as_deref(), Some(previewed.as_str()));
    assert!((playing.duration_ms - 4_000.0).abs() < 1.0);
    assert!(playing.position_ms < 3_000.0, "started at the click, not the top: {playing:?}");

    // A click on the same track moves it rather than reloading it.
    run(commands::preview_play(s.handle(), s.state(), s.player(), s.preview(), previewed.clone(), 500.0)).unwrap();
    let moved = s.pull_preview_until("the preview to move back", |p| p.playing && p.position_ms < 1_500.0);
    assert!(moved.position_ms >= 500.0);

    // Stopped where it is.
    run(commands::preview_stop(s.preview())).unwrap();
    s.pull_preview_until("the preview to stop", |p| !p.playing);

    // A track whose file is not there is refused, as rekordbox refuses it.
    std::fs::remove_file(&a).unwrap();
    let err = run(commands::preview_play(s.handle(), s.state(), s.player(), s.preview(), on_deck, 0.0)).unwrap_err();
    assert_eq!(err.kind, ErrorKind::NotFound);
}

/// rekordbox outside PERFORMANCE mode stops its preview when a deck plays
/// (`PreviewComponent::timerCallback`) and when a track is loaded onto a deck
/// (`ListViewer::loadTrack`). rbxport left the preview playing under the deck,
/// so the two were heard over each other (#242).
#[test]
fn a_deck_that_plays_or_loads_stops_the_preview() {
    let s = shell();
    let a = write_wav(&s._dir.path().join("deck.wav"), 3);
    // Long enough that a preview left playing would not run out by itself
    // while the test waits for it to stop.
    let b = write_wav(&s._dir.path().join("preview.wav"), 60);
    let report = run(commands::import_files(
        s.handle(),
        s.state(),
        vec![a.display().to_string(), b.display().to_string()],
    ))
    .unwrap();
    let (on_deck, previewed) = (report.tracks[0].id.clone(), report.tracks[1].id.clone());
    let preview = |at: f64| {
        run(commands::preview_play(s.handle(), s.state(), s.player(), s.preview(), previewed.clone(), at)).unwrap();
        s.pull_preview_until("the preview to play", |p| p.playing && p.position_ms > at);
    };
    // Stopped by the deck, well before the preview's own end.
    let stopped_by = |what: &str| {
        let stopped = s.pull_preview_until(what, |p| !p.playing);
        assert!(stopped.position_ms < 30_000.0, "{what}: the preview ran on to {stopped:?}");
        stopped
    };

    // Loading a deck while the preview plays stops it.
    preview(0.0);
    run(commands::deck_load(s.handle(), s.state(), s.player(), s.preview(), "a".into(), on_deck, 1)).unwrap();
    let stopped = stopped_by("loading deck A to stop the preview");
    assert_eq!(stopped.track.as_deref(), Some(previewed.as_str()), "stopped, not forgotten");
    s.pull_until("deck A to load", |t| t.a.loaded);

    // Playing a deck while the preview plays stops it, and the deck plays.
    preview(1_000.0);
    run(commands::deck_play(s.handle(), s.player(), s.preview(), "a".into())).unwrap();
    stopped_by("deck A's Play to stop the preview");
    s.pull_until("deck A to play", |t| t.a.playing && t.a.frames > 0);

    // A play held for the master's beat is a deck playing too.
    preview(2_000.0);
    s.pull_until("the preview to pause deck A", |t| !t.a.playing);
    run(commands::deck_play_after(s.handle(), s.player(), s.preview(), "a".into(), 50.0)).unwrap();
    stopped_by("deck A's held Play to stop the preview");
}

#[test]
fn the_preview_follows_the_master_knob_and_limiter() {
    let s = shell();
    let a = write_wav(&s._dir.path().join("preview.wav"), 4);
    let report = run(commands::import_files(s.handle(), s.state(), vec![a.display().to_string()])).unwrap();
    let track = report.tracks[0].id.clone();

    // The knob was turned down before any deck opened the device: the
    // preview starts at that level rather than at full (#207).
    s.player().set_master_level(0.25);
    assert!(s.player().opened().is_none());
    run(commands::preview_play(s.handle(), s.state(), s.player(), s.preview(), track, 0.0)).unwrap();
    s.pull_preview_until("the preview to play", |p| p.playing && p.position_ms > 0.0);
    let engine = s.preview().opened().expect("the preview opened its engine");
    assert!((engine.master().gain() - 0.25).abs() < 1e-6, "started at {}", engine.master().gain());

    // Turning the knob while it plays turns the preview too.
    run(commands::set_master_level(s.handle(), s.player(), s.preview(), 0.6)).unwrap();
    assert!((engine.master().gain() - 0.6).abs() < 1e-6, "followed to {}", engine.master().gain());

    // And the limiter set on the decks is the preview's as well.
    let wanted = rbxport_lib::dto::LimiterDto { input_gain_db: 3.0, enabled: true, ceiling_db: -1.0, release_ms: 120.0 };
    let set = run(commands::set_master_limiter(s.player(), s.preview(), wanted)).unwrap();
    assert!(engine.limiter().enabled());
    assert!((engine.limiter().ceiling_db() - set.ceiling_db).abs() < 1e-6);
    assert!((engine.limiter().input_gain_db() - set.input_gain_db).abs() < 1e-6);
}

#[test]
fn usb_export_preflight_reports_missing_source_audio() {
    let s = shell();
    let audio = s._dir.path().join("Will disappear.wav");
    write_wav(&audio, 2);
    let imported = run(commands::import_files(
        s.handle(),
        s.state(),
        vec![audio.display().to_string()],
    ))
    .unwrap();
    run(commands::add_tracks_to_playlist(
        s.handle(),
        s.state(),
        playlist_id(1),
        vec![imported.tracks[0].id.clone()],
        None, None
    ))
    .unwrap();
    std::fs::remove_file(&audio).unwrap();

    let missing = run(commands::validate_export_files(
        s.state(),
        vec![playlist_id(1)],
    ))
    .unwrap();
    assert!(missing
        .iter()
        .any(|file| file.path == audio.display().to_string()));
}

#[test]
fn export_track_puts_a_track_on_a_stick_by_itself_and_a_sync_keeps_it_there() {
    let s = shell();
    let one = s._dir.path().join("One.wav");
    let two = s._dir.path().join("Two.wav");
    write_wav(&one, 2);
    write_wav(&two, 2);
    let report = run(commands::import_files(
        s.handle(),
        s.state(),
        vec![one.display().to_string(), two.display().to_string()],
    ))
    .unwrap();
    let (first, second) = (report.tracks[0].id.clone(), report.tracks[1].id.clone());
    run(commands::add_tracks_to_playlist(s.handle(), s.state(), playlist_id(1), vec![first.clone()], None, None)).unwrap();

    // The second track goes on a blank stick on its own: one track, no
    // playlist, and the record says it is loose.
    let stick = tempfile::tempdir().unwrap();
    let written = run(commands::export_tracks_to_device(
        s.handle(),
        s.state(),
        vec![second.clone()],
        stick.path().display().to_string(),
        None,
        None,
        None,
        None,
    ))
    .unwrap();
    assert_eq!((written.tracks, written.playlists), (1, 0));
    let record = rbl_export::Manifest::load(stick.path()).expect("a record");
    assert_eq!(record.loose, vec![second.parse::<u64>().unwrap()]);

    // A sync of playlist 1 to the same stick keeps the loose track beside
    // the playlist's, and the record still says which is which.
    let mount = stick.path().to_path_buf();
    let reports = run(commands::sync_devices_with_mounts(
        s.handle(),
        s.state(),
        vec![playlist_id(1)],
        vec![stick.path().display().to_string()],
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        move || [mount].into_iter().collect(),
    ))
    .unwrap();
    let synced = reports[0].report.as_ref().expect("written");
    assert_eq!((synced.tracks, synced.playlists, synced.removed), (2, 1, 0));
    let record = rbl_export::Manifest::load(stick.path()).expect("a record");
    assert_eq!(record.loose, vec![second.parse::<u64>().unwrap()]);
    assert_eq!(record.playlists.len(), 1);

    // Exporting the first track loose too, on top of the synced playlist:
    // it is in the playlist already, so it is not loose, and nothing is
    // removed.
    let again = run(commands::export_tracks_to_device(
        s.handle(),
        s.state(),
        vec![first],
        stick.path().display().to_string(),
        None,
        None,
        None,
        None,
    ))
    .unwrap();
    assert_eq!((again.tracks, again.playlists, again.removed), (2, 1, 0));

    // Both playlist entry points honor cleanup. Only recorded USB copies
    // may disappear, never the source or an unrelated file on the stick.
    let unrelated = stick.path().join("Keep me.wav");
    write_wav(&unrelated, 1);
    let original_one = std::fs::read(&one).unwrap();
    let original_two = std::fs::read(&two).unwrap();
    let unrelated_bytes = std::fs::read(&unrelated).unwrap();
    for single_playlist in [false, true] {
        run(commands::export_tracks_to_device(
            s.handle(), s.state(), vec![second.clone()], stick.path().display().to_string(), None, None,
            None, None,
        )).unwrap();
        let before = rbl_export::Manifest::load(stick.path()).unwrap();
        let loose = before.tracks.iter().find(|t| t.library_id.to_string() == second).unwrap();
        let loose_audio = stick.path().join(loose.audio.trim_start_matches('/'));
        let loose_analysis = stick.path().join(loose.anlz_dir.trim_start_matches('/'));
        assert!(loose_audio.exists());
        let cleaned = if single_playlist {
            run(commands::export_playlist(
                s.handle(), s.state(), playlist_id(1), stick.path().display().to_string(), None, Some(true), None,
                None, None,
            )).unwrap()
        } else {
            let mount = stick.path().to_path_buf();
            run(commands::sync_devices_with_mounts(
                s.handle(), s.state(), vec![playlist_id(1)], vec![stick.path().display().to_string()],
                None, None, None, Some(true), None, None,
                None,
                None,
                move || [mount].into_iter().collect(),
            )).unwrap().remove(0).report.unwrap()
        };
        assert_eq!((cleaned.tracks, cleaned.playlists, cleaned.removed), (1, 1, 1));
        assert!(!loose_audio.exists());
        if !loose.anlz_dir.is_empty() { assert!(!loose_analysis.exists()); }
        let after = rbl_export::Manifest::load(stick.path()).unwrap();
        assert!(after.loose.is_empty());
        assert_eq!(after.tracks.len(), 1);
        assert!(stick.path().join(after.tracks[0].audio.trim_start_matches('/')).exists());
        assert_eq!(std::fs::read(&one).unwrap(), original_one);
        assert_eq!(std::fs::read(&two).unwrap(), original_two);
        assert_eq!(std::fs::read(&unrelated).unwrap(), unrelated_bytes);
    }
}

#[test]
fn a_stick_pulled_during_a_sync_is_reported_as_disconnected() {
    let s = shell();
    let audio = s._dir.path().join("Pulled.wav");
    write_wav(&audio, 2);
    let report = run(commands::import_files(s.handle(), s.state(), vec![audio.display().to_string()])).unwrap();
    run(commands::add_tracks_to_playlist(s.handle(), s.state(), playlist_id(1), vec![report.tracks[0].id.clone()], None, None)).unwrap();
    let stick = tempfile::tempdir().unwrap();
    let mount = stick.path().join("USB");
    std::fs::create_dir_all(&mount).unwrap();
    // The stick goes away as soon as the copy starts.
    let pulled = mount.clone();
    s.app.listen("export:progress", move |event| {
        if event.payload().contains("\"copying\"") || event.payload().contains("\"checking\"") {
            let _ = std::fs::remove_dir_all(&pulled);
        }
    });
    let reports = run(commands::sync_devices_with_mounts(
        s.handle(), s.state(), vec![playlist_id(1)], vec![mount.display().to_string()], None, None, None, None, None, None,
        None,
        None,
        move || [mount].into_iter().collect(),
    ))
    .unwrap();
    let error = reports[0].error.as_deref().expect("the sync failed");
    assert!(error.starts_with("The USB was disconnected during the sync."), "{error}");
}

#[test]
fn a_sync_writes_the_same_playlists_to_every_stick_and_each_stick_remembers_them() {
    let s = shell();
    // One real file in playlist 1, so there is something to copy; the
    // fixture's other rows point at audio that does not exist and are
    // skipped, which is a stick's ordinary condition, not a failure.
    let audio = s._dir.path().join("Silent Two Seconds.wav");
    write_wav(&audio, 2);
    let report = run(commands::import_files(s.handle(), s.state(), vec![audio.display().to_string()])).unwrap();
    let id = report.tracks[0].id.clone();
    run(commands::add_tracks_to_playlist(s.handle(), s.state(), playlist_id(1), vec![id], None, None)).unwrap();

    let progress: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&progress);
    s.app.listen("sync:progress", move |event| {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(event.payload()) {
            seen.lock().unwrap().push((
                value["path"].as_str().unwrap_or_default().to_owned(),
                value["state"].as_str().unwrap_or_default().to_owned(),
            ));
        }
    });

    // A stick that is not there says nothing about what it holds.
    let gone = s._dir.path().join("gone");
    let err = run(commands::device_sync_state(s.state(), gone.display().to_string())).unwrap_err();
    assert_eq!(err.kind, ErrorKind::NotFound);

    // A stick with nothing on it: no selection, nothing on the device.
    let stick_a = tempfile::tempdir().unwrap();
    let stick_b = tempfile::tempdir().unwrap();
    let fresh = run(commands::device_sync_state(s.state(), stick_a.path().display().to_string())).unwrap();
    assert!(fresh.selected.is_empty());
    assert!(fresh.on_device.is_empty());

    // Two sticks and one that was pulled: the two are written, the third
    // reports its error, and the run says which is which as it goes.
    let offered = [stick_a.path().to_path_buf(), stick_b.path().to_path_buf()];
    let reports = run(commands::sync_devices_with_mounts(
        s.handle(),
        s.state(),
        vec![playlist_id(1)],
        vec![
            stick_a.path().display().to_string(),
            gone.display().to_string(),
            stick_b.path().display().to_string(),
        ],
        None,
        Some(true),
        Some(true),
        None,
        None,
        None,
        None,
        None,
        move || offered.into_iter().collect(),
    ))
    .unwrap();
    assert_eq!(reports.len(), 3);
    let written_a = reports[0].report.as_ref().expect("stick A written");
    assert!(reports[0].error.is_none());
    assert!(!reports[0].ejected);
    assert!(reports[0].eject_error.as_deref().unwrap().contains("incomplete"), "skipped tracks keep the device mounted");
    assert_eq!(written_a.playlists, 1);
    assert_eq!(written_a.tracks, 1);
    assert!(written_a.verified);
    assert!(reports[1].report.is_none());
    assert_eq!(reports[1].error.as_deref(), Some("That device is no longer connected. It may have been unplugged or renamed."));
    let written_b = reports[2].report.as_ref().expect("stick B written");
    assert_eq!(written_b.tracks, written_a.tracks);
    // The workers run independently, and the Rust event listener can deliver
    // queued callbacks out of order under contention. Each destination still
    // gets a start and exactly one terminal state.
    let progress = progress.lock().unwrap();
    for (path, terminal) in [
        (stick_a.path().display().to_string(), "done"),
        (gone.display().to_string(), "failed"),
        (stick_b.path().display().to_string(), "done"),
    ] {
        let mut states = progress.iter().filter(|(seen, _)| seen == &path).map(|(_, state)| state.as_str()).collect::<Vec<_>>();
        states.sort_unstable();
        let mut expected = vec!["writing", terminal];
        expected.sort_unstable();
        assert_eq!(states, expected);
    }

    // Each stick remembers the selection it was given, by the tree's id,
    // and shows the playlist it holds.
    for stick in [&stick_a, &stick_b] {
        let state = run(commands::device_sync_state(s.state(), stick.path().display().to_string())).unwrap();
        assert_eq!(state.selected.len(), 1);
        assert_eq!(state.selected[0].library_id, playlist_id(1));
        assert_eq!(state.on_device, vec![state.selected[0].name.clone()]);
        assert!(state.automatic, "the record asked for automatic sync");
        // The sync record rekordbox reads is there, naming this library and
        // the playlist by its id, and it alone carries the selection once
        // our manifest is gone.
        let record = rbl_export::sync_record::read(stick.path()).expect("a sync record");
        assert!(record.automatic);
        assert_eq!(record.ticked, vec![playlist_id(1).parse::<u64>().unwrap()]);
        std::fs::remove_file(stick.path().join("PIONEER/rbxport/manifest.json")).unwrap();
        let from_record = run(commands::device_sync_state(s.state(), stick.path().display().to_string())).unwrap();
        assert_eq!(from_record.selected.len(), 1);
        assert_eq!(from_record.selected[0].library_id, playlist_id(1));
    }
}

#[test]
fn manual_sync_keeps_each_devices_automatic_setting() {
    let s = shell();
    let audio = s._dir.path().join("Sync settings.wav");
    write_wav(&audio, 2);
    let imported = run(commands::import_files(s.handle(), s.state(), vec![audio.display().to_string()])).unwrap();
    run(commands::create_playlist(s.handle(), s.state(), "Sync settings".into(), ROOT.into(), None)).unwrap();
    let playlist = s.node("Sync settings").id;
    run(commands::add_tracks_to_playlist(s.handle(), s.state(), playlist.clone(), vec![imported.tracks[0].id.clone()], None, None)).unwrap();
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let sync = |sticks: &[&tempfile::TempDir], automatic, delete_unlisted_music| {
        let mounts: std::collections::HashSet<_> = sticks.iter().map(|stick| stick.path().to_path_buf()).collect();
        let destinations = sticks.iter().map(|stick| stick.path().display().to_string()).collect();
        let reports = run(commands::sync_devices_with_mounts(
            s.handle(), s.state(), vec![playlist.clone()], destinations,
            None, automatic, None, delete_unlisted_music, None, None, None, None, move || mounts,
        )).unwrap();
        assert_eq!(reports.len(), sticks.len());
        for report in reports {
            assert!(report.error.is_none(), "{:?}", report.error);
            assert!(report.report.unwrap().verified);
        }
    };
    let read_flag = |stick: &tempfile::TempDir| rbl_export::sync_record::read(stick.path()).unwrap().automatic;
    sync(&[&first], Some(true), None);
    sync(&[&second], Some(false), None);
    assert!(read_flag(&first));
    assert!(!read_flag(&second));

    sync(&[&first, &second], None, None);
    assert!(read_flag(&first));
    assert!(!read_flag(&second));

    sync(&[&first], Some(false), None);
    assert!(!read_flag(&first));

    let journal = first.path().join(".rbxport-publication");
    let receipts = rbl_export::sync_record::FILES.map(|path| {
        let old = std::fs::read_to_string(first.path().join(path)).unwrap();
        let replacement = old.replace("AutomaticSync=\"0\"", "AutomaticSync=\"1\"");
        assert_ne!(replacement, old);
        let staged = journal.join(path);
        std::fs::create_dir_all(staged.parent().unwrap()).unwrap();
        std::fs::write(staged, replacement).unwrap();
        serde_json::json!({"path": path, "present": true, "had_target": true})
    });
    std::fs::write(journal.join("publication.json"), serde_json::to_vec(&receipts).unwrap()).unwrap();
    assert!(!read_flag(&first));
    sync(&[&first], None, Some(true));
    assert!(read_flag(&first));
    assert!(!journal.exists());
}

#[test]
fn device_sync_selection_keeps_renamed_playlists_and_excludes_device_only_lists_and_history() {
    let s = shell();
    let stick = tempfile::tempdir().unwrap();
    let selected_id = playlist_id(1).parse().unwrap();
    let playlists = [
        (selected_id, "Renamed on the device"),
        (7, "Device-only playlist"),
        (8, "Exported history"),
    ].map(|(id, name)| rbl_export::SourcePlaylist { id, name: name.into(), ..Default::default() });
    rbl_export::export(stick.path(), &[], &playlists).unwrap();

    let db_id = s.state().read_db(|db| rbl_db::export_info::db_id(db.connection())).unwrap();
    let mut manifest = rbl_export::Manifest::load(stick.path()).unwrap();
    manifest.db_id = db_id;
    for playlist in &mut manifest.playlists {
        match playlist.library_id {
            7 => {
                playlist.library_id = 0;
                playlist.device_only = true;
            }
            8 => {
                playlist.library_id = 0;
                playlist.history_id = 5;
            }
            _ => playlist.name = "Original playlist name".into(),
        }
    }
    manifest.save(stick.path()).unwrap();
    let source = rbl_export::SyncSource { db_id, automatic: true, ..Default::default() };
    let record = rbl_export::sync_record::render(&source, &[], 0, &Default::default());
    std::fs::write(stick.path().join("PIONEER/rekordbox/playlists3.sync"), record).unwrap();

    let state = run(commands::device_sync_state(s.state(), stick.path().display().to_string())).unwrap();
    assert_eq!(state.selected.len(), 1);
    assert_eq!(state.selected[0].library_id, playlist_id(1));
    assert!(state.on_device.iter().any(|name| name == "Renamed on the device"));
    assert_eq!(state.on_device.len(), 3);
    assert!(state.automatic);

    std::fs::remove_file(stick.path().join("PIONEER/rekordbox/playlists3.sync")).unwrap();
    let without_record = run(commands::device_sync_state(s.state(), stick.path().display().to_string())).unwrap();
    assert_eq!(without_record.selected.len(), 1);
    assert_eq!(without_record.selected[0].library_id, playlist_id(1));
    assert!(!without_record.automatic);
}

#[test]
fn device_sync_selection_follows_a_plus_receipt_written_after_another_library() {
    use rbl_export::{SyncNode, SyncSource};
    use std::collections::BTreeMap;

    let s = shell();
    let stick = tempfile::tempdir().unwrap();
    let selected = playlist_id(1).parse().unwrap();
    let owner = s.state().read_db(|db| rbl_db::export_info::db_id(db.connection())).unwrap();
    let previous = owner + 1;
    let playlists = [rbl_export::SourcePlaylist { id: selected, name: "Rename on OneLibrary".into(), ..Default::default() }];
    rbl_export::export(stick.path(), &[], &playlists).unwrap();
    let mut manifest = rbl_export::Manifest::load(stick.path()).unwrap();
    manifest.db_id = previous;
    manifest.save(stick.path()).unwrap();

    let dir = stick.path().join("PIONEER/rekordbox");
    let device_db = rbl_onelibrary::playlists::open_read_write(&dir.join("exportLibrary.db")).unwrap();
    device_db.execute("UPDATE playlist SET playlist_id=101 WHERE playlist_id=1", []).unwrap();
    drop(device_db);
    let write = |file, db_id, device_id, automatic| {
        let source = SyncSource { db_id, automatic, tree: vec![SyncNode { id: selected, parent: 0, attribute: 0 }], ..Default::default() };
        let record = rbl_export::sync_record::render_with_ids(&source, &[selected], 0, &BTreeMap::new(), &BTreeMap::from([(selected, device_id)]));
        std::fs::write(dir.join(file), record).unwrap();
    };
    write("playlists3.sync", previous, 1, false);
    write("playlists3Plus.sync", owner, 101, true);
    let state = || run(commands::device_sync_state(s.state(), stick.path().display().to_string())).unwrap();
    let selection = state();
    assert_eq!(selection.selected.len(), 1);
    assert_eq!(selection.selected[0].library_id, playlist_id(1));
    assert!(selection.automatic);
    assert_eq!(rbl_export::Manifest::load(stick.path()).unwrap().db_id, previous);

    write("playlists3.sync", previous + 1, 1, false);
    let conflicting = state();
    assert!(conflicting.selected.is_empty());
    assert!(!conflicting.automatic);
}

#[test]
fn exporting_a_folder_writes_the_folder_with_its_playlists_inside() {
    use rbxport_lib::dto::{SmartConditionDto, SmartRuleDto};
    let s = shell();
    let audio = s._dir.path().join("Folder Song.wav");
    write_wav(&audio, 2);
    let report = run(commands::import_files(s.handle(), s.state(), vec![audio.display().to_string()])).unwrap();
    let song = report.tracks[0].id.clone();

    run(commands::create_folder(s.handle(), s.state(), "Set".into(), ROOT.into(), None)).unwrap();
    let set = s.node("Set");
    run(commands::create_playlist(s.handle(), s.state(), "Inside".into(), set.id.clone(), None)).unwrap();
    run(commands::add_tracks_to_playlist(s.handle(), s.state(), s.node("Inside").id, vec![song], None, None)).unwrap();
    run(commands::create_folder(s.handle(), s.state(), "Later".into(), set.id.clone(), None)).unwrap();
    let rule = SmartRuleDto {
        logic: "all".to_owned(),
        conditions: vec![SmartConditionDto {
            property: "name".to_owned(), operator: "11".to_owned(), left: "Folder Song".to_owned(), right: String::new(), unit: String::new(),
        }],
    };
    run(commands::create_smart_playlist(s.handle(), s.state(), "Songs".into(), set.id.clone(), rule, None)).unwrap();

    let stick = tempfile::tempdir().unwrap();
    let written = run(commands::export_playlist(
        s.handle(), s.state(), set.id.clone(), stick.path().display().to_string(), None, None, None,
        None, None,
    ))
    .unwrap();
    assert_eq!(written.tracks, 1, "one track, however many playlists hold it");

    let snapshot = rbl_export::snapshot::Snapshot::read(stick.path()).unwrap();
    for library in [snapshot.one.expect("exportLibrary.db"), snapshot.legacy.expect("export.pdb")] {
        let named = |name: &str| library.playlists.iter().find(|p| p.name == name).unwrap_or_else(|| panic!("no {name} in {:?}", library.playlists));
        let set = named("Set");
        assert!(set.folder, "the folder is a folder on the stick, not an empty playlist");
        assert_eq!(set.parent, 0);
        let later = named("Later");
        assert!(later.folder && later.parent == set.id, "an empty folder under it keeps its place");
        for name in ["Inside", "Songs"] {
            let playlist = named(name);
            assert!(!playlist.folder);
            assert_eq!(playlist.parent, set.id);
            assert_eq!(playlist.tracks.len(), 1, "{name}");
        }
        assert_eq!(library.playlists.len(), 4);
    }
}

#[test]
fn an_intelligent_playlist_is_made_from_a_rule_and_its_rule_is_edited() {
    use rbxport_lib::dto::{SmartConditionDto, SmartRuleDto};
    let s = shell();
    let condition = |property: &str, operator: &str, left: &str, right: &str| SmartConditionDto {
        property: property.to_owned(),
        operator: operator.to_owned(),
        left: left.to_owned(),
        right: right.to_owned(),
        unit: String::new(),
    };
    // Track titles are "Track 000" to "Track 039": the ones ending in 7.
    let rule = SmartRuleDto { logic: "all".to_owned(), conditions: vec![condition("name", "11", "7", "")] };
    run(commands::create_smart_playlist(s.handle(), s.state(), "Sevens".to_owned(), ROOT.to_owned(), rule, None)).unwrap();
    let node = s.node("Sevens");
    assert_eq!(node.kind, "smartPlaylist");
    assert_eq!(s.playlist_rows(&node.id).len(), 4, "007, 017, 027, 037");

    // The rule reads back as it was given, and a new one takes effect.
    let read = run(commands::smart_rule(s.state(), node.id.clone())).unwrap();
    assert_eq!(read.logic, "all");
    assert_eq!(read.conditions.len(), 1);
    assert_eq!((read.conditions[0].property.as_str(), read.conditions[0].operator.as_str(), read.conditions[0].left.as_str()), ("name", "11", "7"));
    let wider = SmartRuleDto {
        logic: "any".to_owned(),
        conditions: vec![condition("name", "11", "7", ""), condition("name", "11", "8", "")],
    };
    run(commands::set_smart_rule(s.handle(), s.state(), node.id.clone(), wider)).unwrap();
    assert_eq!(s.playlist_rows(&node.id).len(), 8);
    // Not on a plain playlist, and not with a property this cannot answer.
    assert!(run(commands::set_smart_rule(
        s.handle(),
        s.state(),
        playlist_id(1),
        SmartRuleDto { logic: "all".to_owned(), conditions: vec![] }
    ))
    .is_err());
    assert!(run(commands::create_smart_playlist(
        s.handle(),
        s.state(),
        "Nope".to_owned(),
        ROOT.to_owned(),
        SmartRuleDto { logic: "all".to_owned(), conditions: vec![condition("hotCueCount", "1", "x", "")] }, None
    ))
    .is_err());
}

/// Issue #151: the rule is written as rekordbox 7.2.14's own dialog writes
/// it, a BPM in hundredths, so rekordbox reads the BPM rbx was given. Before,
/// "128" went in as written and rekordbox (and rbx) read it as 1.28 BPM.
#[test]
fn an_intelligent_playlist_is_written_in_rekordboxs_smartlist_format() {
    use rbxport_lib::dto::{SmartConditionDto, SmartRuleDto};
    let s = shell();
    // Fixture tempos are 128.00 + i/100: tracks 5 to 10 are 128.05 to 128.10.
    let rule = SmartRuleDto {
        logic: "all".to_owned(),
        conditions: vec![SmartConditionDto {
            property: "bpm".to_owned(),
            operator: "5".to_owned(),
            left: "128.05".to_owned(),
            right: "128.1".to_owned(),
            unit: String::new(),
        }],
    };
    run(commands::create_smart_playlist(s.handle(), s.state(), "Tempo".to_owned(), ROOT.to_owned(), rule, None)).unwrap();
    let node = s.node("Tempo");
    assert_eq!(s.playlist_rows(&node.id).len(), 6, "128.05 to 128.10 inclusive");

    let db = Db::open(s.location.clone(), OpenMode::ReadOnly).unwrap();
    let stored: String = db
        .connection()
        .query_row("SELECT SmartList FROM djmdPlaylist WHERE ID = ?1", [&node.id], |r| r.get(0))
        .unwrap();
    let id = node.id.parse::<u64>().unwrap() as u32 as i32;
    assert_eq!(
        stored,
        format!(
            r#"<NODE Id="{id}" LogicalOperator="1" AutomaticUpdate="0"><CONDITION PropertyName="bpm" Operator="5" ValueUnit="0" ValueLeft="12805" ValueRight="12810"/></NODE>"#
        )
    );

    // The editor gets the BPM back as it was typed.
    let read = run(commands::smart_rule(s.state(), node.id.clone())).unwrap();
    let c = &read.conditions[0];
    assert_eq!((c.left.as_str(), c.right.as_str(), c.unit.as_str()), ("128.05", "128.1", ""));
}

#[test]
fn a_my_tag_panel_tick_tags_the_whole_selection_as_one_step() {
    use rbl_db::fixture::{MY_TAG_CATEGORY, MY_TAG_PEAK, MY_TAG_WARM_UP};
    let s = shell();
    let tracks = vec![track_id(1), track_id(2)];
    run(details::set_my_tags(s.handle(), s.state(), track_id(1), vec![MY_TAG_WARM_UP.to_owned()], None)).unwrap();
    assert!(run(details::selection_my_tags(s.state(), tracks.clone())).unwrap().is_empty());

    let ticked = run(details::put_my_tag(s.handle(), s.state(), tracks.clone(), MY_TAG_PEAK.to_owned(), true, None)).unwrap();
    assert!(ticked.can_undo);
    assert_eq!(run(details::selection_my_tags(s.state(), tracks.clone())).unwrap(), vec![MY_TAG_PEAK.to_owned()]);

    // One undo takes it off both, and leaves track 1's Warm-up alone.
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert!(run(details::selection_my_tags(s.state(), tracks.clone())).unwrap().is_empty());
    assert_eq!(
        run(details::selection_my_tags(s.state(), vec![track_id(1)])).unwrap(),
        vec![MY_TAG_WARM_UP.to_owned()]
    );
    run(commands::redo_edit(s.handle(), s.state())).unwrap();

    // Unticking a shared tag removes it from both tracks, without replacing
    // track 1's unrelated Warm-up. The saved memberships survive a reload.
    run(details::put_my_tag(s.handle(), s.state(), tracks.clone(), MY_TAG_PEAK.to_owned(), false, None)).unwrap();
    run(commands::reload_library(s.handle(), s.state())).unwrap();
    assert!(run(details::selection_my_tags(s.state(), tracks.clone())).unwrap().is_empty());
    assert_eq!(run(details::selection_my_tags(s.state(), vec![track_id(1)])).unwrap(), vec![MY_TAG_WARM_UP.to_owned()]);
    assert!(run(details::selection_my_tags(s.state(), vec![track_id(2)])).unwrap().is_empty());

    // A new tag shows in the lookups under its category, by id.
    let made = run(details::create_my_tag(s.handle(), s.state(), MY_TAG_CATEGORY.to_owned())).unwrap();
    assert_eq!(made.name, "My Comment");
    let lookups = run(details::track_lookups(s.state())).unwrap();
    let category = lookups.my_tag_categories.iter().find(|c| c.id == MY_TAG_CATEGORY).unwrap();
    assert_eq!(category.tags.last().map(|t| t.id.as_str()), Some(made.id.as_str()));
    // The Track Filter's tag columns hear of it at once, before any rename.
    let filter_tags = || -> Vec<String> {
        run(commands::filter_values(s.state(), collection_spec()))
            .unwrap()
            .tags
            .into_iter()
            .flat_map(|c| c.tags)
            .collect()
    };
    assert!(filter_tags().iter().any(|t| t == "My Comment"), "{:?}", filter_tags());
    run(details::rename_my_tag(s.handle(), s.state(), made.id.clone(), "Opener".to_owned(), None)).unwrap();
    let lookups = run(details::track_lookups(s.state())).unwrap();
    let category = lookups.my_tag_categories.iter().find(|c| c.id == MY_TAG_CATEGORY).unwrap();
    assert_eq!(category.tags.last().map(|t| t.name.as_str()), Some("Opener"));

    // Deleting a tag takes it off the tracks and leaves nothing to undo
    // that could name it.
    run(details::delete_my_tag(s.handle(), s.state(), MY_TAG_PEAK.to_owned(), None)).unwrap();
    assert!(run(details::selection_my_tags(s.state(), tracks)).unwrap().is_empty());
    assert!(run(commands::undo_edit(s.handle(), s.state())).is_err());
}

/// #1053: dragging a My Tag is one recorded step the lookups follow, Undo
/// and Redo put back, and a refused drop writes nothing.
#[test]
fn dragging_a_my_tag_is_one_undoable_step_and_a_bad_drop_is_refused() {
    use rbl_db::fixture::{MY_TAG_CATEGORY, MY_TAG_PEAK, MY_TAG_WARM_UP};
    let s = shell();
    let order = |s: &Shell| -> Vec<String> {
        let lookups = run(details::track_lookups(s.state())).unwrap();
        lookups.my_tag_categories.iter().find(|c| c.id == MY_TAG_CATEGORY).unwrap().tags.iter().map(|t| t.id.clone()).collect()
    };
    let before = order(&s);
    assert_eq!(before, vec![MY_TAG_PEAK.to_owned(), MY_TAG_WARM_UP.to_owned()]);
    run(details::set_my_tags(s.handle(), s.state(), track_id(1), vec![MY_TAG_PEAK.to_owned()], None)).unwrap();

    let moved = run(details::move_my_tag(s.handle(), s.state(), MY_TAG_PEAK.to_owned(), MY_TAG_CATEGORY.to_owned(), 1)).unwrap();
    assert!(moved.can_undo);
    assert_eq!(order(&s), vec![MY_TAG_WARM_UP.to_owned(), MY_TAG_PEAK.to_owned()]);
    // The tick follows the tag, not its place.
    assert_eq!(run(details::selection_my_tags(s.state(), vec![track_id(1)])).unwrap(), vec![MY_TAG_PEAK.to_owned()]);
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(order(&s), before);
    run(commands::redo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(order(&s), vec![MY_TAG_WARM_UP.to_owned(), MY_TAG_PEAK.to_owned()]);

    // Into a place that is not a category: refused, order unchanged.
    assert!(run(details::move_my_tag(s.handle(), s.state(), MY_TAG_PEAK.to_owned(), MY_TAG_WARM_UP.to_owned(), 0)).is_err());
    assert_eq!(order(&s), vec![MY_TAG_WARM_UP.to_owned(), MY_TAG_PEAK.to_owned()]);
}

/// A colour rename reaches every list that names the colour, and the Track
/// Filter, which picks colours by id, keeps finding the same tracks. Like a
/// My Tag rename it is not recorded, and it ends the redo branch.
#[test]
fn a_colour_rename_is_read_at_once_keeps_the_filter_and_ends_the_redo_branch() {
    let s = shell();
    let track = track_id(1);
    run(commands::set_track_color(s.handle(), s.state(), vec![track.clone()], Some("1".into()))).unwrap();
    let by_pink = || {
        let mut spec = collection_spec();
        spec.filter.colors = Some(vec![1]);
        let (view, _) = s.open(spec);
        s.rows(view).into_iter().map(|r| r.id).collect::<Vec<_>>()
    };
    let pink = by_pink();
    assert!(pink.contains(&track), "{pink:?}");
    run(commands::set_track_color(s.handle(), s.state(), vec![track.clone()], Some("2".into()))).unwrap();
    assert!(run(commands::undo_edit(s.handle(), s.state())).unwrap().can_redo);

    let changes = s.changes.lock().unwrap().len();
    run(details::set_color_name(s.handle(), s.state(), 1, "Opener".to_owned())).unwrap();
    assert!(s.changes.lock().unwrap().len() > changes, "library:changed");
    let names = run(details::color_names(s.state(), None, None)).unwrap();
    assert_eq!(names, ["Opener", "Red", "Orange", "Yellow", "Green", "Aqua", "Blue", "Purple"]);
    assert_eq!(by_pink(), pink);
    assert!(run(commands::redo_edit(s.handle(), s.state())).is_err(), "the redo branch is gone");

    // Empty puts the stock name back.
    run(details::set_color_name(s.handle(), s.state(), 1, String::new())).unwrap();
    assert_eq!(run(details::color_names(s.state(), None, None)).unwrap()[0], "Pink");
}

/// Add "My Tag" to the "Comments" on (#605): a tick rewrites each selected
/// track's comment in the same Undo step, a rename or a delete rewrites the
/// selected tracks' only, and turning the setting on or off is one step.
#[test]
fn my_tag_comments_follow_ticks_renames_deletes_and_the_setting_with_undo() {
    use rbl_db::fixture::{MY_TAG_PEAK, MY_TAG_WARM_UP};
    let s = shell();
    let comment = |id: &str| -> Option<String> {
        let db = Db::open(s.location.clone(), OpenMode::ReadOnly).unwrap();
        db.connection().query_row("SELECT Commnt FROM djmdContent WHERE ID = ?1", [id], |r| r.get(0)).unwrap()
    };
    let set_comment = |id: &str, text: &str| {
        run(commands::set_track_comment(s.handle(), s.state(), vec![id.to_owned()], text.to_owned())).unwrap();
    };
    set_comment(&track_id(1), "Bandcamp");
    set_comment(&track_id(2), "");
    let tracks = vec![track_id(1), track_id(2)];

    // A tick with the setting on: both selected tracks, one step.
    run(details::put_my_tag(s.handle(), s.state(), tracks.clone(), MY_TAG_WARM_UP.to_owned(), true, Some(true))).unwrap();
    assert_eq!(comment(&track_id(1)).as_deref(), Some("Bandcamp /* Warm-up */"));
    assert_eq!(comment(&track_id(2)).as_deref(), Some(" /* Warm-up */"));
    run(details::put_my_tag(s.handle(), s.state(), vec![track_id(1)], MY_TAG_PEAK.to_owned(), true, Some(true))).unwrap();
    assert_eq!(comment(&track_id(1)).as_deref(), Some("Bandcamp /* Warm-up / Peak */"));

    // Undo puts the tag and the comment back together; Redo writes both.
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(comment(&track_id(1)).as_deref(), Some("Bandcamp /* Warm-up */"));
    assert_eq!(run(details::selection_my_tags(s.state(), vec![track_id(1)])).unwrap(), vec![MY_TAG_WARM_UP.to_owned()]);
    run(commands::redo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(comment(&track_id(1)).as_deref(), Some("Bandcamp /* Warm-up / Peak */"));

    // A comment written outside the history since refuses the Undo of the
    // tick that wrote it, tags and all.
    let mut other = rbl_db::write::Writer::open(s.location.clone(), s._dir.path().join("other-backups")).unwrap();
    other.disable_automatic_backups();
    other.set_comment(&track_id(2), "typed since").unwrap();
    drop(other);
    run(commands::reload_library(s.handle(), s.state())).unwrap();
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(comment(&track_id(1)).as_deref(), Some("Bandcamp /* Warm-up */"));
    let refused = run(commands::undo_edit(s.handle(), s.state())).unwrap_err();
    assert_eq!(refused.kind, ErrorKind::Conflict);
    assert_eq!(comment(&track_id(1)).as_deref(), Some("Bandcamp /* Warm-up */"));
    assert_eq!(comment(&track_id(2)).as_deref(), Some("typed since"));
    assert_eq!(run(details::selection_my_tags(s.state(), tracks.clone())).unwrap(), vec![MY_TAG_WARM_UP.to_owned()]);
    run(details::put_my_tag(s.handle(), s.state(), vec![track_id(1)], MY_TAG_PEAK.to_owned(), true, Some(true))).unwrap();

    // With the setting off, a tick leaves comments alone.
    run(details::put_my_tag(s.handle(), s.state(), vec![track_id(3)], MY_TAG_PEAK.to_owned(), true, None)).unwrap();
    let untouched = comment(&track_id(3));

    // A rename rewrites only the tracks selected with it.
    run(details::rename_my_tag(s.handle(), s.state(), MY_TAG_WARM_UP.to_owned(), "Opener".to_owned(), Some(vec![track_id(1)]))).unwrap();
    assert_eq!(comment(&track_id(1)).as_deref(), Some("Bandcamp /* Opener / Peak */"));
    assert_eq!(comment(&track_id(2)).as_deref(), Some("typed since"));

    // Turning the setting on rewrites every tagged track in the panel's
    // order (Peak before Opener), as one step.
    let on = run(details::write_my_tag_comments(s.handle(), s.state(), true)).unwrap();
    assert!(on.can_undo);
    assert_eq!(comment(&track_id(1)).as_deref(), Some("Bandcamp /* Peak / Opener */"));
    assert_eq!(comment(&track_id(2)).as_deref(), Some("typed since /* Opener */"));
    assert_ne!(comment(&track_id(3)), untouched);
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(comment(&track_id(1)).as_deref(), Some("Bandcamp /* Opener / Peak */"));
    assert_eq!(comment(&track_id(2)).as_deref(), Some("typed since"));
    assert_eq!(comment(&track_id(3)), untouched);
    run(commands::redo_edit(s.handle(), s.state())).unwrap();

    // A delete takes the tag out of the selected tracks' comments.
    run(details::delete_my_tag(s.handle(), s.state(), MY_TAG_PEAK.to_owned(), Some(vec![track_id(1)]))).unwrap();
    assert_eq!(comment(&track_id(1)).as_deref(), Some("Bandcamp /* Opener */"));

    // Off takes every block off a tagged track.
    run(details::write_my_tag_comments(s.handle(), s.state(), false)).unwrap();
    assert_eq!(comment(&track_id(1)).as_deref(), Some("Bandcamp"));
    assert_eq!(comment(&track_id(2)).as_deref(), Some("typed since"));
}

#[test]
fn an_intelligent_playlist_on_a_my_tag_holds_the_tracks_carrying_it() {
    // Issue #84: a rule on a My Tag opened empty and read back with no
    // property, which the editor drew as "Album artist".
    use rbl_db::fixture::MY_TAG_PEAK;
    use rbxport_lib::dto::{SmartConditionDto, SmartRuleDto};
    let s = shell();
    run(details::set_my_tags(s.handle(), s.state(), track_id(3), vec![MY_TAG_PEAK.to_owned()], None)).unwrap();
    run(details::set_my_tags(s.handle(), s.state(), track_id(5), vec![MY_TAG_PEAK.to_owned()], None)).unwrap();
    let rule = SmartRuleDto {
        logic: "all".to_owned(),
        conditions: vec![SmartConditionDto {
            property: "myTag".to_owned(),
            operator: "8".to_owned(),
            left: MY_TAG_PEAK.to_owned(),
            right: String::new(),
            unit: String::new(),
        }],
    };
    run(commands::create_smart_playlist(s.handle(), s.state(), "Peak".to_owned(), ROOT.to_owned(), rule, None)).unwrap();
    let node = s.node("Peak");
    assert_eq!(s.playlist_rows(&node.id).len(), 2);
    let read = run(commands::smart_rule(s.state(), node.id.clone())).unwrap();
    assert_eq!(
        (read.conditions[0].property.as_str(), read.conditions[0].operator.as_str(), read.conditions[0].left.as_str()),
        ("myTag", "8", MY_TAG_PEAK)
    );
    run(details::put_my_tag(s.handle(), s.state(), vec![track_id(3), track_id(5)], MY_TAG_PEAK.to_owned(), false, None)).unwrap();
    assert!(s.playlist_rows(&node.id).is_empty());
    run(commands::reload_library(s.handle(), s.state())).unwrap();
    assert!(s.playlist_rows(&node.id).is_empty());
    let after = run(commands::smart_rule(s.state(), node.id.clone())).unwrap();
    assert_eq!(after.conditions[0].left, MY_TAG_PEAK);
    run(details::put_my_tag(s.handle(), s.state(), vec![track_id(3), track_id(5)], MY_TAG_PEAK.to_owned(), true, None)).unwrap();
    assert_eq!(s.playlist_rows(&node.id).len(), 2);
}

#[test]
fn export_selection_materializes_an_intelligent_playlist_from_its_rule() {
    use rbxport_lib::dto::{SmartConditionDto, SmartRuleDto};

    let s = shell();
    let audio = write_wav(&s._dir.path().join("Smart Export Match.wav"), 1);
    let imported = run(commands::import_files(
        s.handle(),
        s.state(),
        vec![audio.display().to_string()],
    ))
    .unwrap();
    assert_eq!(imported.imported, 1);

    let rule = SmartRuleDto {
        logic: "all".to_owned(),
        conditions: vec![SmartConditionDto {
            property: "name".to_owned(),
            operator: "11".to_owned(),
            left: "Smart Export Match".to_owned(),
            right: String::new(),
            unit: String::new(),
        }],
    };
    run(commands::create_smart_playlist(
        s.handle(),
        s.state(),
        "Rule Export".to_owned(),
        ROOT.to_owned(),
        rule,
        None,
    ))
    .unwrap();
    let node = s.node("Rule Export");
    assert_eq!(node.kind, "smartPlaylist");
    assert_eq!(s.playlist_rows(&node.id).len(), 1);
    let missing = run(commands::validate_export_files(s.state(), vec![node.id.clone()]))
        .unwrap_or_else(|error| panic!("selection failed: {:?}", error.detail));
    assert!(missing.is_empty());
    std::fs::remove_file(&audio).unwrap();
    let missing = run(commands::validate_export_files(s.state(), vec![node.id]))
        .unwrap_or_else(|error| panic!("selection failed: {:?}", error.detail));
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].title, "Smart Export Match");
    assert_eq!(missing[0].path, audio.display().to_string());
}

/// A folder from Finder dropped onto the Playlists root: one playlist named
/// after it with the whole subtree flattened in, as rekordbox 7.2.19 does
/// (`TreeViewer::treeMessageImportExternalFoldersToList`) [OBS, static]; a
/// second drop of a same-named folder asks first; a loose file is ignored.
#[test]
fn a_folder_dropped_on_the_playlists_root_becomes_a_playlist() {
    let s = shell();
    let folder = s._dir.path().join("Warm Up");
    std::fs::create_dir_all(folder.join("Extras")).unwrap();
    write_wav(&folder.join("b.wav"), 1);
    write_wav(&folder.join("a.wav"), 1);
    write_wav(&folder.join("Extras/c.wav"), 1);
    let path = folder.display().to_string();

    let report =
        run(commands::import_folder_playlist(s.handle(), s.state(), path.clone(), "root".into(), None, None, None)).unwrap();
    assert!(report.folder);
    assert_eq!(report.name, "Warm Up");
    assert_eq!(report.imported, 3);
    assert_eq!(report.conflict, None);
    let playlist = report.playlist.clone().unwrap();
    let node = s.node("Warm Up");
    let top = s.node("Playlist 0").depth;
    assert_eq!((node.id.as_str(), node.kind, node.depth), (playlist.as_str(), "playlist", top));
    let titles: Vec<String> = s.playlist_rows(&playlist).into_iter().map(|r| r.title).collect();
    assert_eq!(titles, ["a", "b", "c"]);

    // The same folder again: nothing written until the replacement is agreed.
    let asked =
        run(commands::import_folder_playlist(s.handle(), s.state(), path.clone(), "root".into(), None, None, None)).unwrap();
    assert_eq!(asked.conflict.as_deref(), Some(playlist.as_str()));
    assert_eq!(asked.playlist, None);
    let replaced = run(commands::import_folder_playlist(
        s.handle(),
        s.state(),
        path,
        "root".into(),
        Some(playlist.clone()),
        asked.at,
        None,
    ))
    .unwrap();
    assert_eq!(replaced.existing, 3, "the files are reused, not imported twice");
    let removed = replaced.replaced.unwrap();
    assert_eq!((removed.lists, removed.tracks), (1, 3), "what the replacement removed is reported");
    let new_id = replaced.playlist.unwrap();
    assert_ne!(new_id, playlist);
    assert_eq!(s.tree().iter().filter(|n| n.name == "Warm Up").count(), 1);
    assert_eq!(s.playlist_rows(&new_id).len(), 3);

    // Imported as a copy (rbxport's default, #355): the list stays and the
    // folder lands beside it as "Warm Up (1)", reported in `renamed`.
    let copied = run(commands::import_folder_playlist(
        s.handle(),
        s.state(),
        folder.display().to_string(),
        "root".into(),
        None,
        None,
        Some(true),
    ))
    .unwrap();
    assert_eq!(copied.conflict, None);
    assert_eq!(copied.renamed.as_deref(), Some("Warm Up (1)"));
    assert!(copied.replaced.is_none());
    assert_eq!(s.node("Warm Up (1)").id, copied.playlist.unwrap());
    assert_eq!(s.node("Warm Up").id, new_id);

    let loose = run(commands::import_folder_playlist(
        s.handle(),
        s.state(),
        folder.join("a.wav").display().to_string(),
        "root".into(),
        None,
        None,
        None,
    ))
    .unwrap();
    assert!(!loose.folder);
    assert_eq!(loose.playlist, None);
}

/// Track › the information panel's "Playlists" row: every playlist (and
/// intelligent playlist) a track is in, with the folders above each spelled
/// out as a path, ordered by path then name. A track in no playlist lists
/// none, and an unknown track is refused.
#[test]
fn the_information_panel_names_the_playlists_a_track_is_in() {
    let s = shell();
    run(commands::create_folder(s.handle(), s.state(), "Shows".into(), ROOT.into(), None)).unwrap();
    let shows = s.node("Shows");
    run(commands::create_playlist(s.handle(), s.state(), "Friday".into(), shows.id.clone(), None)).unwrap();
    run(commands::create_playlist(s.handle(), s.state(), "Bright".into(), ROOT.into(), None)).unwrap();
    // The fixture's "Playlist 0" takes tracks 0 to 4, so track 3 is in it
    // before anything is written here: three lists, two without a path.
    let friday = s.node("Friday");
    let bright = s.node("Bright");
    run(commands::add_tracks_to_playlist(s.handle(), s.state(), friday.id.clone(), vec![track_id(3)], None, None)).unwrap();
    run(commands::add_tracks_to_playlist(s.handle(), s.state(), bright.id.clone(), vec![track_id(3)], None, None)).unwrap();

    let got = run(details::track_playlists(s.state(), track_id(3))).unwrap();
    assert_eq!(
        got.iter()
            .map(|list| (list.path.as_str(), list.name.as_str()))
            .collect::<Vec<_>>(),
        [("", "Bright"), ("", "Playlist 0"), ("Shows", "Friday")],
    );
    assert_eq!(got[2].id, friday.id, "the id is the playlist node's, so a name can open it");

    assert!(run(details::track_playlists(s.state(), track_id(20))).unwrap().is_empty());
    let refused = run(details::track_playlists(s.state(), "no such track".into()))
        .expect_err("an unknown track is refused");
    assert_eq!(refused.kind, ErrorKind::NotFound);
}

/// Sort Items (#443): one command puts a folder's children in rekordbox's
/// name order and is one Undo step; a second sort of a sorted folder writes
/// nothing and leaves the history alone.
#[test]
fn sort_items_orders_a_folder_as_one_undo_step() {
    let s = shell();
    run(commands::create_folder(s.handle(), s.state(), "Crate".into(), ROOT.into(), None)).unwrap();
    let folder = s.node("Crate");
    for name in ["delta", "Bravo", "alpha", "Écho", "echo"] {
        run(commands::create_playlist(s.handle(), s.state(), name.into(), folder.id.clone(), None)).unwrap();
    }
    let children = |s: &Shell| -> Vec<String> {
        let tree = s.tree();
        let at = tree.iter().position(|n| n.id == folder.id).unwrap();
        tree[at + 1..].iter().take_while(|n| n.depth > folder.depth)
            .filter(|n| n.depth == folder.depth + 1).map(|n| n.name.clone()).collect()
    };
    assert_eq!(children(&s), ["delta", "Bravo", "alpha", "Écho", "echo"]);

    let sorted = run(commands::sort_playlist_items(s.handle(), s.state(), folder.id.clone(), Some("en".into()))).unwrap();
    assert_eq!(sorted.undo_label.as_deref(), Some("Sort Items"));
    assert_eq!(children(&s), ["alpha", "Bravo", "delta", "echo", "Écho"]);

    // Already in order: nothing new to undo.
    let again = run(commands::sort_playlist_items(s.handle(), s.state(), folder.id.clone(), Some("en".into()))).unwrap();
    assert_eq!(again.undo_label.as_deref(), Some("Sort Items"));
    let undone = run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(children(&s), ["delta", "Bravo", "alpha", "Écho", "echo"], "one undo puts the whole order back");
    assert_eq!(undone.undo_label.as_deref(), Some("Create Playlist"), "the second sort recorded nothing: next are the creations (#500)");
    run(commands::redo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(children(&s), ["alpha", "Bravo", "delta", "echo", "Écho"]);

    // A playlist is not a folder.
    let alpha = s.node("alpha");
    assert!(run(commands::sort_playlist_items(s.handle(), s.state(), alpha.id, None)).is_err());
}

// ---------------------------------------------------------------- cue undo (#504)

/// Every live cue row of a track, every column but the change counters and
/// timestamps, in id order: what "the exact rows" means for an Undo.
fn live_cue_rows(s: &Shell, track: &str) -> Vec<Vec<rusqlite::types::Value>> {
    const COLUMNS: &str = "ID, ContentID, InMsec, InFrame, InMpegFrame, InMpegAbs, OutMsec, OutFrame, \
        OutMpegFrame, OutMpegAbs, Kind, Color, ColorTableIndex, ActiveLoop, Comment, BeatLoopSize, \
        CueMicrosec, InPointSeekInfo, OutPointSeekInfo, ContentUUID, UUID, rb_local_deleted";
    let db = Db::open(s.location.clone(), OpenMode::ReadOnly).unwrap();
    let mut stmt = db
        .connection()
        .prepare(&format!("SELECT {COLUMNS} FROM djmdCue WHERE ContentID = ?1 AND rb_local_deleted = 0 ORDER BY ID"))
        .unwrap();
    let rows = stmt
        .query_map([track], |r| (0..22).map(|i| r.get::<_, rusqlite::types::Value>(i)).collect())
        .unwrap();
    rows.collect::<rusqlite::Result<_>>().unwrap()
}

fn undo(s: &Shell) -> rbxport_lib::dto::EditHistoryDto {
    run(commands::undo_edit(s.handle(), s.state())).unwrap()
}

fn redo(s: &Shell) -> rbxport_lib::dto::EditHistoryDto {
    run(commands::redo_edit(s.handle(), s.state())).unwrap()
}

/// What a write from outside the history is: rekordbox with RBXport open,
/// or a player over LINK, through its own writer.
fn external(s: &Shell) -> rbl_db::write::Writer {
    rbl_db::write::Writer::open(s.state().location().unwrap(), s._dir.path().join("external-backups")).unwrap()
}

/// #504: each cue command is one entry. Undo puts the track's cue rows back
/// exactly as they were before it, Redo exactly as it left them, and the
/// index the decks read follows both.
#[test]
fn each_cue_and_loop_edit_is_one_undo_that_restores_the_exact_rows() {
    let s = shell();
    let track = track_id(4);
    let announced = cue_announcements(&s);
    let label = |s: &Shell| commands::current_history(&s.state()).undo_label;

    let empty = live_cue_rows(&s, &track);
    let hot = run(cues::add_cue(s.handle(), s.state(), track.clone(), CueKind::Hot('A'), 12_000)).unwrap();
    assert_eq!(label(&s).as_deref(), Some("Set Hot Cue"));
    let one = live_cue_rows(&s, &track);
    assert_eq!(undo(&s).redo_label.as_deref(), Some("Set Hot Cue"));
    assert_eq!(live_cue_rows(&s, &track), empty, "the added hot cue is gone");
    assert!(run(commands::track_cues(s.state(), track.clone())).unwrap().is_empty(), "and the decks' index follows");
    redo(&s);
    assert_eq!(live_cue_rows(&s, &track), one, "the same row, the same id, back");

    let looped = run(cues::add_loop(s.handle(), s.state(), track.clone(), CueKind::Memory, 40_000, 44_000, Some(8.0))).unwrap();
    assert_eq!(label(&s).as_deref(), Some("Set Loop"));
    let two = live_cue_rows(&s, &track);
    undo(&s);
    assert_eq!(live_cue_rows(&s, &track), one);
    redo(&s);
    assert_eq!(live_cue_rows(&s, &track), two);

    // Each attribute edit, undone and redone in turn.
    type Step = Box<dyn Fn(&Shell)>;
    let steps: Vec<(&str, Step)> = vec![
        ("Move Cue", Box::new({ let hot = hot.clone(); move |s: &Shell| run(cues::move_cue(s.handle(), s.state(), hot.clone(), 15_000)).unwrap() })),
        ("Move Hot Cue", Box::new({ let hot = hot.clone(); move |s: &Shell| run(cues::move_hot_cue(s.handle(), s.state(), hot.clone(), CueKind::Hot('C'))).unwrap() })),
        ("Cue Color", Box::new({ let hot = hot.clone(); move |s: &Shell| run(cues::set_cue_colour(s.handle(), s.state(), hot.clone(), Some(9))).unwrap() })),
        ("Cue Comment", Box::new({ let hot = hot.clone(); move |s: &Shell| run(cues::set_cue_comment(s.handle(), s.state(), hot.clone(), "Drop".into())).unwrap() })),
        ("Active Loop", Box::new({ let looped = looped.clone(); move |s: &Shell| run(cues::set_active_loop(s.handle(), s.state(), looped.clone(), true)).unwrap() })),
        ("Delete Cue", Box::new({ let hot = hot.clone(); move |s: &Shell| run(cues::delete_cue(s.handle(), s.state(), hot.clone())).unwrap() })),
    ];
    for (name, step) in steps {
        let before = live_cue_rows(&s, &track);
        step(&s);
        let after = live_cue_rows(&s, &track);
        assert_ne!(before, after, "{name} changed something");
        assert_eq!(label(&s).as_deref(), Some(name));
        undo(&s);
        assert_eq!(live_cue_rows(&s, &track), before, "{name} undone exactly");
        redo(&s);
        assert_eq!(live_cue_rows(&s, &track), after, "{name} redone exactly");
    }

    // A deleted hot cue comes back as itself, every column as it was.
    let without = live_cue_rows(&s, &track);
    undo(&s);
    let back = run(commands::track_cues(s.state(), track.clone())).unwrap();
    let restored = back.iter().find(|c| c.id == hot).expect("the deleted hot cue is back");
    assert_eq!((restored.letter.as_str(), restored.position_ms, restored.comment.as_str()), ("C", 15_000, "Drop"));
    redo(&s);
    assert_eq!(live_cue_rows(&s, &track), without);

    // Every write and every Undo/Redo named the track to the decks.
    assert!(announced(30).iter().all(|t| *t == track));
}

/// #504: a whole-track Convert Memory Cues to Hot Cues is one entry; the
/// memory cues it read stay where they were through Undo and Redo.
#[test]
fn a_conversion_is_one_undo_for_the_whole_track() {
    let s = shell();
    let track = track_id(5);
    run(cues::add_cue(s.handle(), s.state(), track.clone(), CueKind::Memory, 30_000)).unwrap();
    run(cues::add_loop(s.handle(), s.state(), track.clone(), CueKind::Memory, 10_000, 14_000, None)).unwrap();
    run(cues::add_cue(s.handle(), s.state(), track.clone(), CueKind::Memory, 50_000)).unwrap();
    let memory_only = live_cue_rows(&s, &track);

    assert_eq!(run(cues::convert_memory_cues_to_hot(s.handle(), s.state(), track.clone())).unwrap(), 3);
    let converted = live_cue_rows(&s, &track);
    assert_eq!(converted.len(), 6);
    let history = commands::current_history(&s.state());
    assert_eq!(history.undo_label.as_deref(), Some("Convert Memory Cues to Hot Cues"));

    let undone = undo(&s);
    assert_eq!(live_cue_rows(&s, &track), memory_only, "one Undo takes all three hot cues away");
    assert_eq!(undone.undo_label.as_deref(), Some("Set Memory Cue"), "and only the conversion");
    redo(&s);
    assert_eq!(live_cue_rows(&s, &track), converted);
}

/// #504 under #506's policy: a cue changed since the entry by something
/// outside the history keeps that change. The entry is refused with the
/// reason and dropped; the rest of the history is kept.
#[test]
fn undo_of_a_cue_changed_since_is_refused_and_keeps_the_newer_change() {
    let s = shell();
    let rated = track_id(7);
    run(commands::set_track_rating(s.handle(), s.state(), vec![rated.clone()], 4)).unwrap();
    let track = track_id(4);
    let hot = run(cues::add_cue(s.handle(), s.state(), track.clone(), CueKind::Hot('A'), 12_000)).unwrap();
    run(cues::move_cue(s.handle(), s.state(), hot.clone(), 20_000)).unwrap();

    external(&s).move_cue(&hot, 33_000).unwrap();
    let newer = live_cue_rows(&s, &track);

    let error = run(commands::undo_edit(s.handle(), s.state())).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Conflict);
    assert_eq!(error.message, "Can't undo Move Cue: the track's cues have changed since. The newer change was kept.");
    assert_eq!(live_cue_rows(&s, &track), newer, "nothing written");

    // The refused entry is gone and nothing went to Redo. The add before it
    // names the same row, which has changed since too, so it is refused in
    // turn; the rating edit before both is untouched and still undoes.
    let history = commands::current_history(&s.state());
    assert_eq!(history.undo_label.as_deref(), Some("Set Hot Cue"));
    assert!(!history.can_redo);
    assert!(run(commands::undo_edit(s.handle(), s.state())).is_err());
    assert_eq!(live_cue_rows(&s, &track), newer);
    assert_eq!(undo(&s).undo_label, None);
    assert_eq!(run(details::track_details(s.state(), rated)).unwrap().rating, 0);
}

/// Unrelated cues are not part of an entry: a change to another cue of the
/// same track since does not stop the Undo, and survives it.
#[test]
fn undo_leaves_the_track_s_other_cues_as_they_are_now() {
    let s = shell();
    let track = track_id(4);
    let first = run(cues::add_cue(s.handle(), s.state(), track.clone(), CueKind::Hot('A'), 1_000)).unwrap();
    let second = run(cues::add_cue(s.handle(), s.state(), track.clone(), CueKind::Memory, 2_000)).unwrap();
    run(cues::set_cue_comment(s.handle(), s.state(), first.clone(), "Intro".into())).unwrap();
    external(&s).move_cue(&second, 9_000).unwrap();

    undo(&s);
    let cues = run(commands::track_cues(s.state(), track)).unwrap();
    assert_eq!(cues.iter().find(|c| c.id == first).unwrap().comment, "", "the comment undone");
    assert_eq!(cues.iter().find(|c| c.id == second).unwrap().position_ms, 9_000, "the other cue's move kept");
}

/// A deleted hot cue is not put back over a hot cue set on its pad since:
/// that would leave two cues on one pad.
#[test]
fn undo_of_a_delete_is_refused_when_the_pad_was_set_again() {
    let s = shell();
    let track = track_id(4);
    let hot = run(cues::add_cue(s.handle(), s.state(), track.clone(), CueKind::Hot('B'), 1_000)).unwrap();
    run(cues::delete_cue(s.handle(), s.state(), hot)).unwrap();
    external(&s).add_cue(&track, 2, 7_000).unwrap(); // Hot Cue B, over LINK or in rekordbox
    let newer = live_cue_rows(&s, &track);

    let error = run(commands::undo_edit(s.handle(), s.state())).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Conflict);
    assert_eq!(error.message, "Can't undo Delete Cue: Hot Cue B has been set since. The newer change was kept.");
    assert_eq!(live_cue_rows(&s, &track), newer);
    let cues = run(commands::track_cues(s.state(), track)).unwrap();
    assert_eq!(cues.iter().filter(|c| c.letter == "B").count(), 1);
}

/// Redo is held to the same rule: an undone add is not redone onto a pad
/// set since.
#[test]
fn redo_of_a_cue_is_refused_when_the_pad_was_set_since() {
    let s = shell();
    let track = track_id(4);
    run(cues::add_cue(s.handle(), s.state(), track.clone(), CueKind::Hot('A'), 1_000)).unwrap();
    undo(&s);
    external(&s).add_cue(&track, 1, 5_000).unwrap();

    let error = run(commands::redo_edit(s.handle(), s.state())).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Conflict);
    assert_eq!(error.message, "Can't redo Set Hot Cue: Hot Cue A has been set since. The newer change was kept.");
    let cues = run(commands::track_cues(s.state(), track)).unwrap();
    assert_eq!(cues.iter().map(|c| c.position_ms).collect::<Vec<_>>(), [5_000]);
    assert!(!commands::current_history(&s.state()).can_redo);
}

/// A recorded cue edit after an Undo starts a new branch, as every recorded
/// edit does.
#[test]
fn a_cue_edit_after_an_undo_ends_the_redo_branch() {
    let s = shell();
    let track = track_id(7);
    run(commands::set_track_rating(s.handle(), s.state(), vec![track.clone()], 4)).unwrap();
    assert!(undo(&s).can_redo);
    run(cues::add_cue(s.handle(), s.state(), track, CueKind::Memory, 1_000)).unwrap();
    assert!(!commands::current_history(&s.state()).can_redo);
}

#[test]
fn a_device_grid_command_stays_bound_to_the_loaded_database_after_another_is_browsed() {
    use rbl_export::device_library::{self as device, Format};
    use rbxport_lib::grid::{self, GridEdit, GridEditor};
    let s = shell();
    s.app.manage(Arc::new(GridEditor::at(&s._dir.path().join("grid-editor"))));
    let personal_before = std::fs::read(&s.location.master_db).unwrap();
    let usb = s._dir.path().join("usb-grid");
    std::fs::create_dir(&usb).unwrap();
    let audio = s._dir.path().join("device-grid.wav");
    write_wav(&audio, 10);
    let beats: Vec<_> = (0..8).map(|i| rbl_anlz::Beat { beat_number: (i % 4 + 1) as u16, tempo_x100: 12_000, time_ms: i * 500 }).collect();
    let track = rbl_export::SourceTrack {
        id: 1, source_path: audio, title: "Device grid".into(), bpm_x100: 12_000, duration_sec: 10,
        analysis: vec![("DAT".into(), rbl_anlz::AnlzBuilder::new().path("/audio.wav").beat_grid(&beats).finish())],
        ..Default::default()
    };
    rbl_export::export(&usb, &[track], &[]).unwrap();
    let legacy = device::read(&usb, Format::DeviceLibrary).unwrap().track(1).unwrap().clone();
    let dat = usb.join(legacy.analysis_path.trim_start_matches('/'));
    let original = std::fs::read(&dat).unwrap();
    let alternate = usb.join("PIONEER/USBANLZ/alternate/ANLZ0000.DAT");
    std::fs::create_dir_all(alternate.parent().unwrap()).unwrap();
    let other_beats: Vec<_> = beats.iter().map(|b| rbl_anlz::Beat { tempo_x100: 13_000, time_ms: b.time_ms + 100, ..*b }).collect();
    let other = rbl_anlz::AnlzBuilder::new().path("/audio.wav").beat_grid(&other_beats).finish();
    std::fs::write(&alternate, &other).unwrap();
    let conn = rbl_onelibrary::playlists::open_read_write(&usb.join("PIONEER/rekordbox/exportLibrary.db")).unwrap();
    conn.execute("UPDATE content SET analysisDataFilePath='/PIONEER/USBANLZ/alternate/ANLZ0000.DAT' WHERE content_id=1", []).unwrap();
    drop(conn);
    let source = |format: &str| rbxport_lib::dto::DeviceTrackSourceDto { path: usb.to_string_lossy().into_owned(), format: format.into(), track_id: 1 };
    let id = rbl_index::folder::loose_id(&usb.join(legacy.path.trim_start_matches('/')));
    for format in ["deviceLibrary", "oneLibrary"] {
        s.open(ViewSpecDto { source: TrackSourceDto::Device { path: usb.to_string_lossy().into_owned(), format: format.into(), playlist: "0".into() }, ..collection_spec() });
    }
    let editor = || s.app.state::<Arc<GridEditor>>();
    let legacy_state = run(grid::grid_state(s.state(), editor(), id.clone(), Some(source("deviceLibrary")))).unwrap();
    let one_state = run(grid::grid_state(s.state(), editor(), id.clone(), Some(source("oneLibrary")))).unwrap();
    assert_eq!((legacy_state.bpm_x100, one_state.bpm_x100), (12_000, 13_000));
    assert!(run(grid::grid_edit(s.handle(), s.state(), s.player(), editor(), id.clone(), GridEdit::Nudge { ms: 5 }, None, None, None)).is_err(), "unbound device writes must be refused");
    let options = serde_json::from_value(serde_json::json!({ "deviceSource": source("deviceLibrary") })).unwrap();
    run(grid::grid_edit(s.handle(), s.state(), s.player(), editor(), id.clone(), GridEdit::Nudge { ms: 5 }, None, None, Some(options))).unwrap();
    assert_eq!(rbl_anlz::Anlz::read(&dat).unwrap().beat_grid().unwrap()[0].time_ms, 5);
    assert_eq!(std::fs::read(&alternate).unwrap(), other);
    assert!(run(grid::grid_undo(s.handle(), s.state(), s.player(), editor(), id.clone(), None, Some(source("oneLibrary")))).is_err());
    run(grid::grid_undo(s.handle(), s.state(), s.player(), editor(), id.clone(), None, Some(source("deviceLibrary")))).unwrap();
    assert_eq!(std::fs::read(&dat).unwrap(), original);
    run(grid::grid_redo(s.handle(), s.state(), s.player(), editor(), id, None, Some(source("deviceLibrary")))).unwrap();
    assert_eq!(rbl_anlz::Anlz::read(&dat).unwrap().beat_grid().unwrap()[0].time_ms, 5);
    assert_eq!(std::fs::read(&alternate).unwrap(), other);
    assert_eq!(std::fs::read(&s.location.master_db).unwrap(), personal_before);
}

#[test]
fn colour_name_reads_bind_the_requested_owner_and_never_write_the_master() {
    let s = shell_prepared(Shape { tracks: 1, ..Shape::default() }, |_, location| {
        let db = Db::open(location.clone(), OpenMode::ReadWrite).unwrap();
        db.connection().execute("UPDATE djmdColor SET Commnt='Master label' WHERE ID='1'", []).unwrap();
    });
    let before = std::fs::read(&s.location.master_db).unwrap();
    assert_eq!(run(details::color_names(s.state(), None, None)).unwrap()[0], "Master label");
    let stick = tempfile::tempdir().unwrap();
    let directory = stick.path().join("PIONEER/rekordbox");
    std::fs::create_dir_all(&directory).unwrap();
    let mut pdb = rbl_pdb::build::FileBuilder::new(4096);
    pdb.add_table(6, &[rbl_pdb::rows::color_row(1, "Device label")]);
    let path = directory.join("export.pdb");
    let bytes = pdb.finish(); std::fs::write(&path, &bytes).unwrap();
    let mount = stick.path().display().to_string();
    assert_eq!(run(details::color_names(s.state(), Some(mount.clone()), Some("deviceLibrary".into()))).unwrap()[0], "Device label");
    assert!(run(details::color_names(s.state(), Some(mount.clone()), Some("oneLibrary".into()))).is_err());
    assert_eq!(run(details::color_names(s.state(), Some(mount), None)).unwrap_err().kind, ErrorKind::Malformed);
    assert_eq!(std::fs::read(path).unwrap(), bytes);
    assert_eq!(std::fs::read(&s.location.master_db).unwrap(), before);
}

#[test]
fn loaded_row_matching_uses_confirmed_source_receipts_through_pause_and_relocation() {
    let s = shell_prepared(Shape { tracks: 3, ..Shape::default() }, |dir, location| {
        let a = write_wav(&dir.join("a.wav"), 1);
        let b = write_wav(&dir.join("b.wav"), 1);
        let db = Db::open(location.clone(), OpenMode::ReadWrite).unwrap();
        for id in [track_id(0), track_id(1)] {
            db.connection().execute("UPDATE djmdContent SET FolderPath=?1 WHERE ID=?2", [a.to_string_lossy().into_owned(), id]).unwrap();
        }
        db.connection().execute("UPDATE djmdContent SET FolderPath=?1 WHERE ID=?2", [b.to_string_lossy().into_owned(), track_id(2)]).unwrap();
    });
    let library = s.app.state::<Arc<AppState>>().library().unwrap();
    let same_file = rbl_index::folder::loose_id(Path::new(library.audio_path_of(&track_id(0)).unwrap()));
    let other_file = "file:/other-stick/same-name.mp3".to_owned();
    let rows = vec![track_id(0), track_id(1), track_id(2), same_file.clone(), other_file.clone(), "invalid".into()];
    let matches = |owners: Vec<String>| commands::loaded_rows(s.state(), s.player(), rows.clone(), owners.into_iter().map(|id| { let request = if id == track_id(2) {92} else {91}; (id, request) }).collect()).unwrap();
    assert!(s.player().opened().is_none());
    assert!(matches(vec![track_id(0)]).is_empty(), "selected IDs alone are not installed audio");
    assert!(s.player().opened().is_none(), "marker reads never open an audio device");
    run(commands::deck_load(s.handle(), s.state(), s.player(), s.preview(), "a".into(), track_id(0), 91)).unwrap();
    s.pull_until("A loaded", |tick| tick.a.loaded && tick.a.load_id == 91);
    let before = std::fs::read(&s.location.master_db).unwrap();
    assert_eq!(matches(vec![track_id(0)]), [track_id(0), track_id(1), same_file.clone()]);
    assert!(matches(vec!["invalid".into()]).is_empty());
    assert!(matches(vec![]).is_empty());
    assert!(commands::loaded_rows(s.state(), s.player(), vec![same_file.clone(); 129], vec![(track_id(0), 91)]).is_err());
    assert!(commands::loaded_rows(s.state(), s.player(), vec![track_id(0)], vec![(track_id(0), 91); 3]).is_err());
    run(commands::deck_play(s.handle(), s.player(), s.preview(), "a".into())).unwrap();
    s.pull_until("A playing", |tick| tick.a.playing);
    run(commands::deck_pause(s.player(), "a".into())).unwrap();
    assert_eq!(matches(vec![track_id(0)]), [track_id(0), track_id(1), same_file.clone()]);
    assert_eq!(std::fs::read(&s.location.master_db).unwrap(), before);
    run(commands::deck_load(s.handle(), s.state(), s.player(), s.preview(), "b".into(), track_id(2), 92)).unwrap();
    s.pull_until("B loaded", |tick| tick.b.loaded && tick.b.load_id == 92);
    assert_eq!(matches(vec![track_id(0), track_id(2)]), [track_id(0), track_id(1), track_id(2), same_file.clone()]);
    // A still owns a.wav while the same numeric library row is relocated.
    let db = Db::open(s.location.clone(), OpenMode::ReadWrite).unwrap();
    db.connection().execute("UPDATE djmdContent SET FolderPath=?1 WHERE ID=?2", [s._dir.path().join("b.wav").display().to_string(), track_id(0)]).unwrap();
    let (reloaded, _) = rbl_index::load(&db).unwrap();
    s.state().set_library_from_db(reloaded, false, 0, &db).unwrap();
    let relocated = std::fs::read(&s.location.master_db).unwrap();
    assert_eq!(matches(vec![track_id(0)]), [track_id(1), same_file.clone()], "do not reinterpret the installed owner through new metadata");
    assert_eq!(std::fs::read(&s.location.master_db).unwrap(), relocated);
    run(commands::deck_load(s.handle(), s.state(), s.player(), s.preview(), "a".into(), track_id(0), 93)).unwrap();
    s.pull_until("relocated A loaded", |tick| tick.a.loaded && tick.a.load_id == 93);
    assert!(matches(vec![track_id(0)]).is_empty(), "same row ID under an old load cannot satisfy a new owner");
    assert_eq!(commands::loaded_rows(s.state(), s.player(), rows.clone(), vec![(track_id(0), 93)]).unwrap(), [track_id(0), track_id(2)]);
    run(commands::deck_unload(s.player(), "a".into())).unwrap();
    assert!(matches(vec![track_id(0)]).is_empty());
    assert_eq!(matches(vec![track_id(2)]), [track_id(0), track_id(2)]);
}


#[test]
fn a_device_row_keeps_its_marker_when_loading_resolves_the_library_spelling() {
    let s = shell();
    let source = write_wav(&s._dir.path().join("source.wav"), 1);
    let stick = tempfile::tempdir().unwrap();
    rbl_export::export(stick.path(), &[rbl_export::SourceTrack {
        id: 1, source_path: source, title: "Case-bound source".into(), ..Default::default()
    }], &[]).unwrap();
    // Preserve the DB spelling while the real directory uses lower case.
    // Linux takes openable's cached-device fallback; case-insensitive hosts
    // still exercise the identical immutable file-ID/receipt contract.
    std::fs::rename(stick.path().join("Contents"), stick.path().join("case-transition")).unwrap();
    std::fs::rename(stick.path().join("case-transition"), stick.path().join("contents")).unwrap();
    let mount = stick.path().display().to_string();
    let spec = ViewSpecDto { source: TrackSourceDto::Device { path: mount.clone(), format: "deviceLibrary".into(), playlist: "0".into() }, ..collection_spec() };
    let view = run(commands::open_view(s.state(), spec)).unwrap();
    let rows = run(commands::fetch_rows(s.state(), view.view_id, 0, 1, None)).unwrap();
    let id = rows[0].id.clone();
    assert!(id.contains("/Contents/"));
    #[cfg(target_os = "linux")]
    assert!(!Path::new(id.strip_prefix("file:").unwrap()).exists(), "Linux must exercise fallback spelling");
    run(commands::deck_load(s.handle(), s.state(), s.player(), s.preview(), "a".into(), id.clone(), 201)).unwrap();
    s.pull_until("device audio installed", |tick| tick.a.loaded && tick.a.load_id == 201);
    let marked = commands::loaded_rows(s.state(), s.player(), vec![id.clone()], vec![(id.clone(), 201)]).unwrap();
    assert_eq!(marked.as_slice(), std::slice::from_ref(&id));
    assert!(commands::loaded_rows(s.state(), s.player(), vec![id.clone()], vec![(id, 200)]).unwrap().is_empty());
}

#[test]
fn missing_export_files_name_only_the_selected_containing_playlists() {
    let s = shell();
    let one = s._dir.path().join("ContextTrack One.wav");
    let two = s._dir.path().join("ContextTrack Two.wav");
    write_wav(&one, 1);
    write_wav(&two, 1);
    let imported = run(commands::import_files(s.handle(), s.state(), vec![one.display().to_string(), two.display().to_string()])).unwrap();
    let x = imported.tracks[0].id.clone();
    let y = imported.tracks[1].id.clone();
    run(commands::create_folder(s.handle(), s.state(), "Shows".into(), ROOT.into(), None)).unwrap();
    let shows = s.node("Shows");
    run(commands::create_playlist(s.handle(), s.state(), "Play".into(), shows.id.clone(), None)).unwrap();
    let a = s.node("Play");
    run(commands::create_folder(s.handle(), s.state(), "Archive".into(), ROOT.into(), None)).unwrap();
    let archive = s.node("Archive");
    run(commands::create_playlist(s.handle(), s.state(), "Play".into(), archive.id, None)).unwrap();
    let b = s.tree().into_iter().find(|node| node.name == "Play" && node.id != a.id).unwrap();
    run(commands::create_playlist(s.handle(), s.state(), "Unselected".into(), ROOT.into(), None)).unwrap();
    let outside = s.node("Unselected");
    for (id, tracks) in [(a.id.clone(), vec![x.clone(), x.clone()]), (b.id.clone(), vec![x.clone(), y.clone()]), (outside.id, vec![x.clone()])] {
        run(commands::add_tracks_to_playlist(s.handle(), s.state(), id, tracks, Some(true), None)).unwrap();
    }
    run(commands::create_smart_playlist(s.handle(), s.state(), "Rule".into(), ROOT.into(), smart_rule("name", "ContextTrack One"), None)).unwrap();
    let smart = s.node("Rule");
    assert_eq!(ids(&s.playlist_rows(&smart.id)), [x.as_str()]);
    std::fs::remove_file(&one).unwrap();
    std::fs::remove_file(&two).unwrap();
    let missing = run(commands::validate_export_files(s.state(), vec![shows.id, a.id.clone(), b.id.clone(), smart.id.clone()])).unwrap();
    let result = serde_json::to_value(missing).unwrap();
    assert_eq!(result.as_array().unwrap().len(), 2);
    let entry = |id: &str| result.as_array().unwrap().iter().find(|entry| entry["id"] == id).expect("preflight must retain each missing collection track ID");
    assert_eq!(entry(&x)["playlists"], serde_json::json!([
        { "id": a.id, "path": "Shows / Play" },
        { "id": b.id, "path": "Archive / Play" },
        { "id": smart.id, "path": "Rule" },
    ]));
    assert_eq!(entry(&y)["playlists"], serde_json::json!([
        { "id": b.id, "path": "Archive / Play" },
    ]));
}

#[test]
fn r1_option_is_captured_by_usb_export_commands_and_defaults_off() {
    let s = shell();
    let audio = s._dir.path().join("R1 generated.wav");
    write_wav(&audio, 1);
    let imported = run(commands::import_files(
        s.handle(),
        s.state(),
        vec![audio.display().to_string()],
    ))
    .unwrap();
    let id = imported.tracks[0].id.clone();
    let stick = tempfile::tempdir().unwrap();
    let report = run(commands::export_tracks_to_device(
        s.handle(),
        s.state(),
        vec![id.clone()],
        stick.path().display().to_string(),
        None,
        None,
        Some(true),
        None,
    ))
    .unwrap();
    assert!(report.verified);
    let file = stick.path().join("PIONEER/DBH/CbmDB.DBH");
    let parsed = rbl_export::cbm::parse_contents(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(parsed.records.len(), 1);
    let report = run(commands::export_tracks_to_device(
        s.handle(),
        s.state(),
        vec![id],
        stick.path().display().to_string(),
        None,
        None,
        None,
        None,
    ))
    .unwrap();
    assert!(report.verified);
    assert!(!file.exists());
    assert!(rbl_export::verify(stick.path()).unwrap().is_ok());
}


// ------------------------------------------------- #1238: metadata edits to tags

use rbl_db::tag_fields::{read_fields, TagField};

/// An MP3 with a DJ's tag (a title, artwork, other apps' frames), imported:
/// the file, its bytes and the track's id.
fn dj_mp3(s: &Shell, name: &str) -> (PathBuf, Vec<u8>, String) {
    use lofty::config::WriteOptions;
    use lofty::id3::v2::{Frame, FrameId, Id3v2Tag, TextInformationFrame};
    use lofty::picture::{MimeType, Picture, PictureType};
    use lofty::prelude::TagExt;
    let (audio, _) = write_key_mp3(s, name);
    let mut tag = Id3v2Tag::new();
    let text = |id: &str, value: &str| {
        Frame::Text(TextInformationFrame::new(FrameId::Valid(id.to_owned().into()), lofty::TextEncoding::UTF8, value.into()))
    };
    tag.insert(text("TIT2", "Before"));
    tag.insert(text("TRCK", "3/12"));
    tag.insert(text("TCOM", "Unrelated Composer"));
    tag.insert_user_text("SERATO_PLAYCOUNT".into(), "3".into());
    tag.insert_picture(Picture::new_unchecked(PictureType::CoverFront, Some(MimeType::Jpeg), None, vec![7; 600]));
    tag.save_to_path(&audio, WriteOptions::default()).unwrap();
    let id = run(commands::import_files(s.handle(), s.state(), vec![audio.display().to_string()])).unwrap().tracks[0].id.clone();
    let bytes = std::fs::read(&audio).unwrap();
    (audio, bytes, id)
}

fn edit_field(s: &Shell, ids: &[&str], field: &str, value: &str, write_tags: Option<bool>) -> rbxport_lib::AppResult<rbxport_lib::dto::EditHistoryDto> {
    run(details::set_track_field(
        s.handle(), s.state(), ids.iter().map(|id| (*id).to_owned()).collect(), field.into(), value.into(), None, write_tags,
    ))
}

fn details_of(s: &Shell, id: &str) -> rbxport_lib::details::TrackDetailsDto {
    run(details::track_details(s.state(), id.to_owned())).unwrap()
}

fn set_read_only(path: &Path, on: bool) {
    let mut permissions = std::fs::metadata(path).unwrap().permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(on);
    std::fs::set_permissions(path, permissions).unwrap();
}

/// The default, and an old frontend that never sends the setting: the
/// library changes and the file is not opened.
#[test]
fn a_metadata_edit_changes_only_the_library_unless_the_setting_is_on() {
    let s = shell();
    let (audio, bytes, id) = dj_mp3(&s, "issue-1238 Off.mp3");
    let identity = file_identity(&audio);

    for write_tags in [None, Some(false)] {
        let edit = edit_field(&s, &[&id], "title", &format!("Library only {write_tags:?}"), write_tags).unwrap();
        assert!(edit.tag_write.is_none(), "nothing is reported about files that were not in question");
    }
    edit_field(&s, &[&id], "genre", "Techno", None).unwrap();

    assert_eq!(details_of(&s, &id).genre, "Techno");
    assert_eq!(file_identity(&audio), identity);
    assert_eq!(std::fs::read(&audio).unwrap(), bytes);
}

/// With the setting on, each supported field reaches the file, keeps what the
/// tag held besides, and is what a reloaded library and a re-read file both say.
#[test]
fn an_enabled_metadata_edit_writes_each_supported_field_and_survives_a_reload() {
    let s = shell();
    let (audio, before, id) = dj_mp3(&s, "issue-1238 On.mp3");
    let edits = [
        ("title", "After", TagField::Title, "After"),
        ("artist", "New Artist", TagField::Artist, "New Artist"),
        ("album", "New Album", TagField::Album, "New Album"),
        ("year", "2021", TagField::Year, "2021"),
        ("trackNumber", "5", TagField::TrackNumber, "5/12"),
        ("discNumber", "2", TagField::DiscNumber, "2"),
        ("genre", "Techno", TagField::Genre, "Techno"),
        ("label", "New Label", TagField::Label, "New Label"),
        ("composer", "New Composer", TagField::Composer, "New Composer"),
        ("remixer", "A Remixer", TagField::Remixer, "A Remixer"),
        ("originalArtist", "Original", TagField::OriginalArtist, "Original"),
        ("lyricist", "A Lyricist", TagField::Lyricist, "A Lyricist"),
    ];
    for (field, value, ..) in edits {
        let edit = edit_field(&s, &[&id], field, value, Some(true)).unwrap();
        let report = edit.tag_write.expect("an enabled edit says what it did with the files");
        assert_eq!((report.written, report.skipped.len()), (1, 0), "{field}");
    }

    run(commands::reload_library(s.handle(), s.state())).unwrap();
    let held = details_of(&s, &id);
    assert_eq!((held.title.as_str(), held.artist.as_str(), held.album.as_str()), ("After", "New Artist", "New Album"));
    assert_eq!((held.year, held.track_number, held.disc_number), (2021, 5, 2));
    for (_, _, field, expected) in edits {
        assert_eq!(read_fields(&audio, &[field]).unwrap()[0].1.as_deref(), Some(expected), "{field:?}");
    }
    // The tag held more than the fields: it still does, and the audio is as it was.
    let after = std::fs::read(&audio).unwrap();
    assert!(after.ends_with(&before[before.len() - 40 * 417..]), "the audio is as it was");
    let tag = lofty::mpeg::MpegFile::read_from(
        &mut std::fs::File::open(&audio).unwrap(),
        lofty::config::ParseOptions::new().read_properties(false),
    )
    .unwrap();
    use lofty::file::AudioFile;
    let tag = tag.id3v2().unwrap();
    assert_eq!(tag.into_iter().filter(|f| f.id_str() == "APIC").count(), 1, "the artwork stays");
    assert!(tag.into_iter().any(|f| f.id_str() == "TXXX"), "another app's frame stays");
}

/// A format the writer has no tag code for is edited in the library and
/// reported, not claimed; a writable file in the same selection is written.
#[test]
fn an_unsupported_format_is_edited_in_the_library_and_reported_not_written() {
    let s = shell();
    let (audio, _, mp3_id) = dj_mp3(&s, "issue-1238 Mixed.mp3");
    let wav = import_wavs(&s, &["issue-1238 Unsupported"]).remove(0);
    let wav_bytes = std::fs::read(&wav.0).unwrap();

    let edit = edit_field(&s, &[&mp3_id, &wav.1], "genre", "House", Some(true)).unwrap();

    let report = edit.tag_write.unwrap();
    assert_eq!(report.written, 1);
    assert_eq!(report.skipped.len(), 1);
    assert_eq!(report.skipped[0].name, "issue-1238 Unsupported.wav");
    assert!(report.skipped[0].reason.contains("only the library"), "{}", report.skipped[0].reason);
    assert_eq!(std::fs::read(&wav.0).unwrap(), wav_bytes, "the WAV is not touched");
    assert_eq!(read_fields(&audio, &[TagField::Genre]).unwrap()[0].1.as_deref(), Some("House"));
    assert_eq!((details_of(&s, &mp3_id).genre, details_of(&s, &wav.1).genre), ("House".into(), "House".into()));

    // One step undoes the library and the file.
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(read_fields(&audio, &[TagField::Genre]).unwrap()[0].1, None);
    assert_eq!(details_of(&s, &mp3_id).genre, "");
    assert_eq!(details_of(&s, &wav.1).genre, "");
}

/// A read-only file stops an enabled edit: it is refused with the file named,
/// the library keeps its value, the file its bytes, and nothing is left to Undo.
#[test]
fn a_read_only_file_refuses_an_enabled_edit_and_changes_neither_side() {
    let s = shell();
    let (audio, bytes, id) = dj_mp3(&s, "issue-1238 Locked.mp3");
    let title = details_of(&s, &id).title;
    set_read_only(&audio, true);

    let error = edit_field(&s, &[&id], "title", "Never saved", Some(true)).unwrap_err();

    set_read_only(&audio, false);
    assert!(error.message.contains("issue-1238 Locked.mp3") && error.message.contains("read-only"), "{}", error.message);
    assert!(error.message.contains("Nothing was changed"), "{}", error.message);
    assert_eq!(details_of(&s, &id).title, title, "the library does not claim a save the file did not get");
    assert_eq!(std::fs::read(&audio).unwrap(), bytes);
    assert!(!commands::current_history(&s.state()).can_undo, "a refused edit is not in the history");

    // The same file with the setting off is a library edit, as before.
    set_read_only(&audio, true);
    edit_field(&s, &[&id], "title", "Library only", None).unwrap();
    set_read_only(&audio, false);
    assert_eq!(details_of(&s, &id).title, "Library only");
}

/// Several tracks, the second unwritable: the first file is put back and the
/// library keeps every track's value.
#[test]
fn a_failing_file_in_a_multi_track_edit_puts_back_the_files_written_and_the_library() {
    let s = shell();
    let (first, _, first_id) = dj_mp3(&s, "issue-1238 First.mp3");
    let (second, _, second_id) = dj_mp3(&s, "issue-1238 Second.mp3");
    set_read_only(&second, true);

    let error = edit_field(&s, &[&first_id, &second_id], "genre", "Garage", Some(true)).unwrap_err();

    set_read_only(&second, false);
    assert!(error.message.contains("issue-1238 Second.mp3"), "{}", error.message);
    assert_eq!(read_fields(&first, &[TagField::Genre]).unwrap()[0].1, None, "the file written first was put back");
    assert_eq!(read_fields(&first, &[TagField::Title]).unwrap()[0].1.as_deref(), Some("Before"));
    for id in [&first_id, &second_id] {
        assert_eq!(details_of(&s, id).genre, "", "the library was put back too");
    }
    assert!(!commands::current_history(&s.state()).can_undo);
}

/// Undo and Redo step the file with the library, and refuse, changing
/// neither, a file another program has written since.
#[test]
fn undo_and_redo_of_an_enabled_edit_step_the_file_with_the_library() {
    let s = shell();
    let (audio, _, id) = dj_mp3(&s, "issue-1238 Undo.mp3");
    edit_field(&s, &[&id], "trackNumber", "9", Some(true)).unwrap();
    assert_eq!(read_fields(&audio, &[TagField::TrackNumber]).unwrap()[0].1.as_deref(), Some("9/12"));

    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(read_fields(&audio, &[TagField::TrackNumber]).unwrap()[0].1.as_deref(), Some("3/12"), "the total and number as they were");
    assert_eq!(details_of(&s, &id).track_number, 3, "and the library's, as the import read it");

    run(commands::redo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(read_fields(&audio, &[TagField::TrackNumber]).unwrap()[0].1.as_deref(), Some("9/12"));
    assert_eq!(details_of(&s, &id).track_number, 9);

    // Another program retags the file; Undo then refuses and changes neither.
    rbl_db::tag_fields::write_fields(&audio, &[(TagField::TrackNumber, "4")]).unwrap();
    let error = run(commands::undo_edit(s.handle(), s.state())).unwrap_err();
    assert!(error.message.contains("has changed since"), "{}", error.message);
    assert_eq!(read_fields(&audio, &[TagField::TrackNumber]).unwrap()[0].1.as_deref(), Some("4/12"));
    assert_eq!(details_of(&s, &id).track_number, 9);
}

/// A library the write is refused for (here, replaced under the app, as a
/// restore or another program's database does; rekordbox running and an
/// unfinished restore refuse at the same point) opens no file.
#[test]
fn a_refused_library_write_opens_no_file() {
    let s = shell();
    let (audio, bytes, id) = dj_mp3(&s, "issue-1238 Refused.mp3");
    let swapped = s._dir.path().join("swapped-master.db");
    std::fs::copy(&s.location.master_db, &swapped).unwrap();
    std::fs::rename(&swapped, &s.location.master_db).unwrap();
    let identity = file_identity(&audio);

    let error = edit_field(&s, &[&id], "title", "Refused", Some(true)).unwrap_err();

    assert_eq!(error.kind, ErrorKind::ReadOnly, "{}", error.message);
    assert_eq!(file_identity(&audio), identity);
    assert_eq!(std::fs::read(&audio).unwrap(), bytes);
}

/// The key is a tag field too: with the setting on it is written once, by
/// the one path, even with the key's own setting on as well.
#[test]
fn an_enabled_key_edit_is_written_once_whatever_the_key_setting() {
    let s = shell();
    let (audio, _, id) = dj_mp3(&s, "issue-1238 Key.mp3");
    s.state().write(|w| w.ensure_detected_key("Fm")).unwrap();

    let edit = run(details::set_track_field(s.handle(), s.state(), vec![id.clone()], "key".into(), "Fm".into(), Some(true), Some(true))).unwrap();

    assert_eq!(edit.tag_write.unwrap().written, 1);
    assert_eq!(rbl_db::key_tag::read_key(&audio).unwrap().as_deref(), Some("Fm"));
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(rbl_db::key_tag::read_key(&audio).unwrap(), None);
}

// ------------------------------------- #1433: a file lofty cannot rewrite

/// An AIFF whose odd-sized `ID3 ` chunk is the last one and lacks its pad
/// byte, imported: the file, its bytes and the track's id. lofty 0.22 cut
/// such a chunk one byte past the end of the file and panicked inside
/// `set_track_field`, after the library row was written.
fn unpadded_aiff(s: &Shell, name: &str) -> (PathBuf, Vec<u8>, String) {
    use lofty::config::WriteOptions;
    use lofty::id3::v2::{Frame, FrameId, Id3v2Tag, TextInformationFrame};
    use lofty::prelude::TagExt;
    let frames = 4_410_u32;
    let mut comm = Vec::new();
    comm.extend_from_slice(&1_u16.to_be_bytes());
    comm.extend_from_slice(&frames.to_be_bytes());
    comm.extend_from_slice(&16_u16.to_be_bytes());
    comm.extend_from_slice(&[0x40, 0x0E, 0xAC, 0x44, 0, 0, 0, 0, 0, 0]);
    let mut ssnd = vec![0; 8];
    ssnd.extend((0..frames * 2).map(|i| (i.wrapping_mul(31) % 251) as u8));
    let mut bytes = b"FORM\0\0\0\0AIFF".to_vec();
    for (id, chunk) in [(b"COMM", &comm), (b"SSND", &ssnd)] {
        bytes.extend_from_slice(id);
        bytes.extend_from_slice(&u32::try_from(chunk.len()).unwrap().to_be_bytes());
        bytes.extend_from_slice(chunk);
    }
    let mut tag = Id3v2Tag::new();
    for (id, value) in [("TIT2", "Before"), ("TKEY", "Am"), ("TCON", "House")] {
        tag.insert(Frame::Text(TextInformationFrame::new(FrameId::Valid(id.into()), lofty::TextEncoding::UTF8, value.into())));
    }
    let mut raw = Vec::new();
    tag.dump_to(&mut raw, WriteOptions::default().preferred_padding(0)).unwrap();
    if raw.len() % 2 == 0 {
        raw.push(0);
        let size = raw.len() - 10;
        raw[6..10].copy_from_slice(&[(size >> 21) as u8 & 0x7f, (size >> 14) as u8 & 0x7f, (size >> 7) as u8 & 0x7f, size as u8 & 0x7f]);
    }
    bytes.extend_from_slice(b"ID3 ");
    bytes.extend_from_slice(&u32::try_from(raw.len()).unwrap().to_be_bytes());
    bytes.extend_from_slice(&raw);
    let form = u32::try_from(bytes.len() - 8).unwrap();
    bytes[4..8].copy_from_slice(&form.to_be_bytes());
    let audio = s._dir.path().join(name);
    std::fs::write(&audio, &bytes).unwrap();
    let report = run(commands::import_files(s.handle(), s.state(), vec![audio.display().to_string()])).unwrap();
    assert_eq!(report.imported, 1, "{:?}", report.skipped);
    (audio, bytes, report.tracks[0].id.clone())
}

/// With "Write metadata edits to the audio file's tags" on, the edit of such
/// a file is refused with the file named, a recoverable error rather than a
/// panic: the library row the edit wrote first is put back, the file keeps
/// its bytes and nothing is left to Undo. With the setting off it is the
/// library edit it always was.
#[test]
fn a_file_lofty_cannot_rewrite_refuses_an_enabled_edit_and_changes_neither_side() {
    let s = shell();
    let (audio, bytes, id) = unpadded_aiff(&s, "issue-1433 Unpadded.aiff");
    let before = details_of(&s, &id);
    let title = before.title.clone();

    for (field, value) in [("title", "Never saved"), ("genre", "Techno"), ("year", "2020")] {
        let error = edit_field(&s, &[&id], field, value, Some(true)).unwrap_err();
        assert!(!error.message.contains("panicked"), "{}", error.message);
        assert!(error.message.contains("issue-1433 Unpadded.aiff") && error.message.contains("Nothing was changed"), "{}", error.message);
    }
    let held = details_of(&s, &id);
    assert_eq!((&held.title, &held.genre, held.year), (&before.title, &before.genre, before.year), "the library does not claim a save the file did not get");
    assert_eq!(std::fs::read(&audio).unwrap(), bytes, "the file is unchanged");
    assert!(!commands::current_history(&s.state()).can_undo, "a refused edit is not in the history");
    assert_eq!(std::fs::read_dir(s._dir.path()).unwrap().filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().contains(".rbx-key-")).count(), 0, "no temporary copy is left");

    edit_field(&s, &[&id], "title", "Library only", None).unwrap();
    assert_eq!(details_of(&s, &id).title, "Library only");
    assert_eq!(std::fs::read(&audio).unwrap(), bytes);
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_eq!(details_of(&s, &id).title, title, "Undo puts back the library's title");
}

/// "Write the value to the ID3 tag" passes such a file over, as it does any
/// file whose key cannot be written: the library takes the key, the file
/// keeps its bytes, and Undo is a library-only Undo.
#[test]
fn a_key_edit_passes_over_a_file_lofty_cannot_rewrite() {
    let s = shell();
    let (audio, bytes, id) = unpadded_aiff(&s, "issue-1433 Key.aiff");
    s.state().write(|w| w.ensure_detected_key("Fm")).unwrap();

    run(details::set_track_field(s.handle(), s.state(), vec![id.clone()], "key".into(), "Fm".into(), Some(true), None)).unwrap();

    assert_eq!(details_of(&s, &id).key, "Fm");
    assert_eq!(std::fs::read(&audio).unwrap(), bytes, "the file is unchanged");
    run(commands::undo_edit(s.handle(), s.state())).unwrap();
    assert_ne!(details_of(&s, &id).key, "Fm");
    assert_eq!(std::fs::read(&audio).unwrap(), bytes);
}
