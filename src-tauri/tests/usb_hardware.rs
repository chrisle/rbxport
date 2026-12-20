//! A Sync Manager export to a real, mounted USB stick (#122).
//!
//! Quit rekordbox and use a disposable empty test volume. The test writes and deletes
//! tracks. Both tests are ignored by the regular suite. Run them separately.
//!
//! ```sh
//! export RB_LITE_TEST=1 RBX_USB_STICK="/Volumes/TEST"
//! export RBX_USB_EXPECTATIONS="$(mktemp -d)/expected.json"
//! cargo test -p rbxport --test usb_hardware -- --ignored --exact usb_stick_takes_a_unicode_sync_and_reads_back
//! # Eject and reconnect the test volume, then update RBX_USB_STICK if needed.
//! RBX_USB_REMOUNTED=1 cargo test -p rbxport --test usb_hardware -- --ignored --exact usb_stick_reads_back_after_remount
//! ```
//!
//! For a directory simulation, set both RB_LITE_FAKE_VOLUMES and
//! RBX_USB_STICK to the same empty temporary directory. This does not
//! exercise hardware persistence or physical device discovery.
//!
//! The suite uses a fixture library in a temporary directory, tracks
//! imported and analysed by the app's own commands, and `sync_devices` /
//! `export_playlist` / `export_tracks_to_device` writing to the stick. The
//! checks after each export read the stick back without the exporter's own
//! reader where that is possible: `export.pdb` through `rbl-pdb`,
//! `exportLibrary.db` through SQL, and the audio by size and checksum.
//!
//! `RBX_USB_EXPECTATIONS` names a JSON file. The export test writes what the
//! stick must hold there, and `usb_stick_reads_back_after_remount` checks
//! the stick against it after the volume has been unmounted and mounted
//! again, so what is checked is what reached the medium.
#![allow(clippy::pedantic, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use rbl_db::fixture::{self, Shape};
use rbl_db::write::ROOT;
use rbl_db::{Library as Db, OpenMode};
use rbxport_lib::analysis;
use rbxport_lib::commands;
use rbxport_lib::details;
use rbxport_lib::dto::TreeNodeDto;
use rbxport_lib::grid::GridEditor;
use rbxport_lib::state::AppState;
use serde::{Deserialize, Serialize};
use tauri::test::MockRuntime;
use tauri::{AppHandle, Listener, Manager, State};
use unicode_normalization::UnicodeNormalization;

const RATE: u32 = 44_100;

fn nfc(s: &str) -> String {
    s.nfc().collect()
}

fn run<T>(fut: impl std::future::Future<Output = T>) -> T {
    tauri::async_runtime::block_on(fut)
}

struct Shell {
    dir: tempfile::TempDir,
    app: tauri::App<MockRuntime>,
}

impl Shell {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let shape = Shape { tracks: 0, playlists: 0, tracks_per_playlist: 0, history_sessions: 0, start_usn: 1000 };
        let location = fixture::build(dir.path(), shape).expect("build the fixture");
        let state = AppState::with_backups(dir.path().join("backups"));
        let db = Db::open(location.clone(), OpenMode::ReadOnly).expect("open the fixture");
        let (library, _) = rbl_index::load(&db).expect("index the fixture");
        state.set_library_from_db(library, false, 0, &db).unwrap();
        let app = tauri::test::mock_app();
        app.manage(Arc::new(state));
        app.manage(Arc::new(GridEditor::at(&dir.path().join("app"))));
        Self { dir, app }
    }
    fn handle(&self) -> AppHandle<MockRuntime> {
        self.app.handle().clone()
    }
    fn state(&self) -> State<'_, Arc<AppState>> {
        self.app.state::<Arc<AppState>>()
    }
    fn tree(&self) -> Vec<TreeNodeDto> {
        run(commands::playlist_tree(self.state())).unwrap()
    }
    fn node(&self, name: &str) -> String {
        self.tree().into_iter().find(|n| n.name == name).unwrap_or_else(|| panic!("no node {name}")).id
    }
    fn playlist(&self, name: &str, parent: &str, tracks: &[String]) -> String {
        run(commands::create_playlist(self.handle(), self.state(), name.into(), parent.into(), None)).unwrap();
        let id = self.node(name);
        if !tracks.is_empty() {
            run(commands::add_tracks_to_playlist(self.handle(), self.state(), id.clone(), tracks.to_vec(), None, None)).unwrap();
        }
        id
    }
    fn folder(&self, name: &str, parent: &str) -> String {
        run(commands::create_folder(self.handle(), self.state(), name.into(), parent.into(), None)).unwrap();
        self.node(name)
    }
    fn field(&self, track: &str, field: &str, value: &str) {
        run(details::set_track_field(self.handle(), self.state(), vec![track.into()], field.into(), value.into(), None, None))
            .unwrap_or_else(|e| panic!("set {field} on {track}: {e:?}"));
    }
}

/// Stereo 16-bit PCM: a kick on every beat over a quiet tone, so analysis
/// finds a grid and draws a waveform.
fn pcm(seconds: u32, bpm: f64, tone: f64) -> Vec<i16> {
    let frames = (RATE * seconds) as usize;
    let beat = f64::from(RATE) * 60.0 / bpm;
    let mut out = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let t = i as f64 / f64::from(RATE);
        let since = (i as f64 % beat) / f64::from(RATE);
        let kick = (-since * 30.0).exp() * (2.0 * std::f64::consts::PI * (55.0 + 90.0 * (-since * 40.0).exp()) * since).sin();
        let v = 0.7 * kick + 0.1 * (2.0 * std::f64::consts::PI * tone * t).sin();
        let s = (v * 30_000.0) as i16;
        out.push(s);
        out.push(s);
    }
    out
}

fn write_wav(path: &Path, samples: &[i16]) {
    let data_len = u32::try_from(samples.len() * 2).unwrap();
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&2_u16.to_le_bytes());
    out.extend_from_slice(&RATE.to_le_bytes());
    out.extend_from_slice(&(RATE * 4).to_le_bytes());
    out.extend_from_slice(&4_u16.to_le_bytes());
    out.extend_from_slice(&16_u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    std::fs::write(path, out).unwrap();
}

fn write_aiff(path: &Path, samples: &[i16]) {
    let frames = u32::try_from(samples.len() / 2).unwrap();
    let data_len = u32::try_from(samples.len() * 2).unwrap();
    let mut comm = Vec::new();
    comm.extend_from_slice(&2_u16.to_be_bytes());
    comm.extend_from_slice(&frames.to_be_bytes());
    comm.extend_from_slice(&16_u16.to_be_bytes());
    // 44100 as an 80-bit IEEE extended.
    comm.extend_from_slice(&[0x40, 0x0E, 0xAC, 0x44, 0, 0, 0, 0, 0, 0]);
    let mut out = Vec::new();
    out.extend_from_slice(b"FORM");
    out.extend_from_slice(&(4 + 8 + 18 + 8 + 8 + data_len).to_be_bytes());
    out.extend_from_slice(b"AIFF");
    out.extend_from_slice(b"COMM");
    out.extend_from_slice(&18_u32.to_be_bytes());
    out.extend_from_slice(&comm);
    out.extend_from_slice(b"SSND");
    out.extend_from_slice(&(8 + data_len).to_be_bytes());
    out.extend_from_slice(&[0; 8]);
    for s in samples {
        out.extend_from_slice(&s.to_be_bytes());
    }
    std::fs::write(path, out).unwrap();
}

/// One source track and the metadata the test gives it.
struct Spec {
    dir: &'static str,
    file: String,
    title: String,
    artist: String,
    album: String,
    genre: String,
    seconds: u32,
}

/// Names that exercise what a stick's file system and both databases must
/// carry: accents in both normal forms, CJK, Hangul, Cyrillic, Greek, RTL
/// scripts, Thai, characters outside the BMP, combining marks, FAT-illegal
/// characters (in tags only; a Windows source cannot hold them in a file
/// name), names past rekordbox's directory and file name limits, and names
/// that collide once case and normal form are ignored.
fn specs() -> Vec<Spec> {
    let long_artist = "Sigur Rós & 坂本龍一 & Тестовый Исполнитель — Ünïcödé Ensemble";
    let long_album = "An Extremely Long Album Name — 非常に長いアルバム名 — Очень длинный";
    let long_file = format!("{} {}", "Ωμέγα".repeat(8), "長い名前のファイル".repeat(4));
    let base: Vec<(&str, &str, &str, &str, &str)> = vec![
        // (file stem, title, artist, album, genre)
        ("Kesä — Jää", "Kesä — Jää", "Värttinä", "Ääni", "Folk-Électro"),
        ("Cafe\u{301} Beyonce\u{301}", "Cafe\u{301} Beyonce\u{301} (NFD)", "Beyonce\u{301}", "Cafe\u{301} Album", "Pop"),
        ("東京ナイト 日本語", "東京ナイト", "坂本龍一", "東京", "テクノ"),
        ("北京之夜 中文", "北京之夜", "王菲", "中文专辑", "電子"),
        ("서울의 밤 한국어", "서울의 밤", "아이유", "한국어 앨범", "케이팝"),
        ("Москва Ночь", "Москва Ночь", "Кино", "Группа крови", "Рок"),
        ("Ελληνική Νύχτα", "Ελληνική Νύχτα", "Βαγγέλης", "Ωδή", "Ηλεκτρονική"),
        ("ليلة عربية", "ليلة عربية", "فيروز", "ألبوم", "طرب"),
        ("לילה עברית", "לילה עברית", "עומר אדם", "אלבום", "מזרחית"),
        ("ราตรี ไทย", "ราตรี ไทย", "เบิร์ด", "อัลบั้ม", "ลูกทุ่ง"),
        ("🎧 Emoji Mix 🔥", "🎧 Emoji Mix 🔥 𝄞", "DJ 🦄", "💿 Album 🌈", "🎛️ House"),
        ("Z\u{30C} Combining a\u{308}\u{301}", "Z\u{30C} a\u{308}\u{301} e\u{328}\u{301}", "Ŝ\u{323}tack", "Diacritics", "Ambient"),
        ("Ünïcödé ß ø æ œ Ł", "Ünïcödé ß ø æ œ Ł", "AC/DC: Live? <Now> *Star* \"Q\" |Pipe|", "Back\\Slash: Album?", "Rock/Metal"),
        ("Trailing dots", "Trailing dots...", "Artist with trailing dot...", "Album with dots...", "Trance"),
        (long_file.as_str(), "Long file name track", long_artist, long_album, "Prog"),
    ];
    let mut out = Vec::new();
    for (i, (stem, title, artist, album, genre)) in base.into_iter().enumerate() {
        let aiff = i % 3 == 1;
        out.push(Spec {
            dir: "src",
            file: format!("{stem}.{}", if aiff { "aiff" } else { "wav" }),
            title: title.into(),
            artist: artist.into(),
            album: album.into(),
            genre: genre.into(),
            seconds: 6,
        });
    }
    // Same file name and tags from two source folders, and names equal only
    // once case or normal form is ignored: each must land on its own path.
    for (dir, file) in [("src", "Collision Café.wav"), ("src2", "Collision Café.wav"), ("src3", "collision café.wav"), ("src4", "Collision Cafe\u{301}.wav")] {
        out.push(Spec { dir, file: file.into(), title: "Collision Café".into(), artist: "Même Artiste".into(), album: "Même Album".into(), genre: "House".into(), seconds: 5 });
    }
    // Volume, as #210 had: a 58-track playlist. Numbered tracks with mixed scripts.
    let scripts = ["Été", "夏", "여름", "Лето", "Καλοκαίρι", "صيف", "קיץ", "ฤดูร้อน", "☀️"];
    for n in 0..48 {
        let word = scripts[n % scripts.len()];
        out.push(Spec {
            dir: "bulk",
            file: format!("{n:02} {word} Track.wav"),
            title: format!("{word} {n:02}"),
            artist: format!("Artiste {word}"),
            album: format!("Album {}", n / 8),
            genre: "Techno".into(),
            seconds: 4,
        });
    }
    // Two long tracks, so the copy stage takes real time on a slow stick.
    out.push(Spec { dir: "long", file: "Long Mix Ⅰ — 長いミックス.wav".into(), title: "Long Mix Ⅰ".into(), artist: "Ünïcödé DJ".into(), album: "Mixes".into(), genre: "Techno".into(), seconds: 180 });
    out.push(Spec { dir: "long", file: "Long Mix Ⅱ — 긴 믹스.aiff".into(), title: "Long Mix Ⅱ".into(), artist: "Ünïcödé DJ".into(), album: "Mixes".into(), genre: "Techno".into(), seconds: 180 });
    out
}

/// What a track on the stick must be, as the export test leaves it.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ExpectedTrack {
    title: String,
    artist: String,
    album: String,
    /// FNV-1a of the source, so the remount check needs no source.
    hash: u64,
    size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Expectations {
    root: String,
    tracks: Vec<ExpectedTrack>,
    /// Playlist name -> track titles in order; folders map to None.
    playlists: BTreeMap<String, Option<Vec<String>>>,
    /// Playlist name -> parent name ("" for the root).
    parents: BTreeMap<String, String>,
}

fn hash(path: &Path) -> u64 {
    let bytes = std::fs::read(path).unwrap();
    bytes.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3))
}

#[derive(Default)]
struct Events {
    export: Vec<(String, u32, u32, String)>,
    /// When each export event arrived, for how long each stage took.
    at: Vec<Instant>,
    sync: Vec<String>,
}

fn listen(app: &tauri::App<MockRuntime>) -> Arc<Mutex<Events>> {
    let events = Arc::new(Mutex::new(Events::default()));
    let e = Arc::clone(&events);
    app.listen("export:progress", move |event| {
        let v: serde_json::Value = serde_json::from_str(event.payload()).unwrap();
        let mut e = e.lock().unwrap();
        e.export.push((
            v["state"].as_str().unwrap().to_owned(),
            v["done"].as_u64().unwrap() as u32,
            v["total"].as_u64().unwrap() as u32,
            v["title"].as_str().unwrap_or_default().to_owned(),
        ));
        e.at.push(Instant::now());
    });
    let e = Arc::clone(&events);
    app.listen("sync:progress", move |event| {
        let v: serde_json::Value = serde_json::from_str(event.payload()).unwrap();
        e.lock().unwrap().sync.push(v["state"].as_str().unwrap().to_owned());
    });
    events
}

/// The Sync Manager's percentage (`exportPercent`): 99 until the backend
/// says done.
fn percent(state: &str, done: u32, total: u32) -> u32 {
    if state == "done" {
        100
    } else {
        (done * 100).checked_div(total).map_or(0, |p| p.min(99))
    }
}

/// The progress must climb to the 99% stages, publish, and then reach 100%.
fn assert_progress_completes(events: &Arc<Mutex<Events>>, report: &rbxport_lib::dto::ExportReportDto, label: &str) {
    let mut e = events.lock().unwrap();
    let states: Vec<&str> = e.export.iter().map(|(s, ..)| s.as_str()).collect();
    eprintln!("[{label}] export states: {:?}", dedup(&states.iter().copied().filter(|s| *s != "checking" && *s != "copying").collect::<Vec<_>>()));
    assert!(!states.contains(&"failed"), "[{label}] failed: {:?}", e.export.iter().find(|(s, ..)| s == "failed"));
    assert!(report.failed.is_empty(), "[{label}] failed tracks: {:?}", report.failed);
    if report.up_to_date {
        assert!(!states.contains(&"publishing"), "[{label}] published an unchanged generation");
    } else {
        for stage in ["database", "verifying", "publishing"] {
            assert!(states.contains(&stage), "[{label}] never reached {stage}");
        }
    }
    let (state, done, total, _) = e.export.last().unwrap().clone();
    assert_eq!(state, "done", "[{label}] last state");
    assert_eq!(done, total, "[{label}] done == total");
    assert_eq!(percent(&state, done, total), 100, "[{label}] reaches 100%");
    let at_99 = e.export.iter().filter(|(s, d, t, _)| percent(s, *d, *t) == 99).count();
    eprintln!("[{label}] events at 99%: {at_99}; final {state} {done}/{total} = 100%");
    // How long each stage ran: from its first event to the next stage's.
    let mut stages: Vec<(String, std::time::Duration)> = Vec::new();
    for (i, (stage, ..)) in e.export.iter().enumerate() {
        if i + 1 < e.at.len() {
            let spent = e.at[i + 1] - e.at[i];
            match stages.last_mut() {
                Some((last, total)) if last == stage => *total += spent,
                _ => stages.push((stage.clone(), spent)),
            }
        }
    }
    let mut totals: BTreeMap<String, std::time::Duration> = BTreeMap::new();
    for (stage, spent) in &stages {
        *totals.entry(stage.clone()).or_default() += *spent;
    }
    eprintln!("[{label}] stage times: {totals:?}");
    if !e.sync.is_empty() {
        assert_eq!(e.sync.last().map(String::as_str), Some("done"), "[{label}] sync states {:?}", e.sync);
    }
    e.export.clear();
    e.at.clear();
    e.sync.clear();
}

fn dedup<'a>(states: &[&'a str]) -> Vec<&'a str> {
    let mut out: Vec<&str> = Vec::new();
    for s in states {
        if out.last() != Some(s) {
            out.push(s);
        }
    }
    out
}

fn stick() -> PathBuf {
    assert_eq!(std::env::var("RB_LITE_TEST").as_deref(), Ok("1"));
    let path = PathBuf::from(std::env::var_os("RBX_USB_STICK").expect("set RBX_USB_STICK to a disposable test volume"));
    assert!(path.is_dir(), "RBX_USB_STICK {} is not mounted", path.display());
    assert!(path.is_absolute() && path.parent().is_some() && path.canonicalize().unwrap().parent().is_some());
    assert!(rbl_devices::list().iter().any(|device| device.mount_point == path), "expected an external test volume");
    path
}

fn expectations_path() -> PathBuf {
    PathBuf::from(std::env::var_os("RBX_USB_EXPECTATIONS").expect("RBX_USB_EXPECTATIONS"))
}

/// The root rekordbox uses on this file system [OBS: `.PIONEER` on HFS+].
fn expected_root(stick: &Path) -> &'static str {
    let device = rbl_devices::list().into_iter().find(|d| d.mount_point == stick);
    let fs = device.as_ref().map(|d| d.file_system.clone()).unwrap_or_default();
    eprintln!("device: {:?}", device.as_ref().map(|d| (&d.name, &d.file_system, d.removable, d.total_bytes)));
    match rbl_export::ExportRoot::for_file_system(&fs) {
        Some(rbl_export::ExportRoot::Hidden) => ".PIONEER",
        _ => "PIONEER",
    }
}

/// Reads the stick back and checks it against `want`, without the
/// exporter's reader: `export.pdb` through `rbl-pdb`, `exportLibrary.db`
/// through SQL, every audio file byte for byte, and the analysis files.
fn check_stick(stick: &Path, want: &Expectations, label: &str) {
    let root = stick.join(&want.root);
    let other = stick.join(if want.root == "PIONEER" { ".PIONEER" } else { "PIONEER" });
    assert!(!other.join("rekordbox").exists(), "[{label}] a second library root exists: {}", other.display());
    let db_dir = root.join("rekordbox");
    for file in ["export.pdb", "exportExt.pdb", "exportLibrary.db"] {
        let path = db_dir.join(file);
        let len = std::fs::metadata(&path).unwrap_or_else(|e| panic!("[{label}] {}: {e}", path.display())).len();
        assert!(len > 0, "[{label}] {file} is empty");
    }
    for leftover in std::fs::read_dir(stick).unwrap().chain(std::fs::read_dir(&root).unwrap()) {
        let name = leftover.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!["rbxport-publication", "rbxport-staging", "rbxport-retired"].iter().any(|n| name.contains(n)) && !name.ends_with(".tmp"), "[{label}] leftover {name}");
    }

    // export.pdb, parsed.
    let bytes = std::fs::read(db_dir.join("export.pdb")).unwrap();
    let pdb = rbl_pdb::Pdb::parse(&bytes).expect("export.pdb parses");
    let named = |kind| -> BTreeMap<u32, String> {
        pdb.table(kind).map(|t| pdb.named_rows(t).into_iter().map(|r| (r.id, r.name)).collect()).unwrap_or_default()
    };
    let artists = named(rbl_pdb::PageType::Artists);
    let albums = named(rbl_pdb::PageType::Albums);
    let rows = pdb.track_rows(pdb.table(rbl_pdb::PageType::Tracks).expect("track table"));
    assert_eq!(rows.len(), want.tracks.len(), "[{label}] pdb track count");
    let mut pdb_by_id: BTreeMap<u32, (String, String)> = BTreeMap::new();
    let mut matched = BTreeSet::new();
    let mut paths = BTreeSet::new();
    for row in &rows {
        let artist = artists.get(&row.artist_id).cloned().unwrap_or_default();
        let album = albums.get(&row.album_id).cloned().unwrap_or_default();
        let audio = stick.join(row.file_path.trim_start_matches('/'));
        assert!(paths.insert(nfc(&row.file_path).to_lowercase()), "[{label}] two tracks share {}", row.file_path);
        let size = std::fs::metadata(&audio).unwrap_or_else(|e| panic!("[{label}] audio {} for {:?}: {e}", audio.display(), row.title)).len();
        let h = hash(&audio);
        let found = want.tracks.iter().enumerate().find(|(i, t)| {
            !matched.contains(i) && t.title == nfc(&row.title) && t.artist == nfc(&artist) && t.album == nfc(&album) && t.hash == h && t.size == size
        });
        let Some((i, _)) = found else {
            panic!("[{label}] pdb row {:?} / {artist:?} / {album:?} at {} matches no expected track", row.title, row.file_path);
        };
        matched.insert(i);
        // The directory listing names the file the database names.
        let parent = audio.parent().unwrap();
        let listed: Vec<String> = std::fs::read_dir(parent).unwrap().map(|e| nfc(&e.unwrap().file_name().to_string_lossy())).collect();
        assert!(listed.contains(&nfc(&row.filename)), "[{label}] {} not listed in {}: {listed:?}", row.filename, parent.display());
        // Analysis: DAT, EXT and 2EX, each naming this audio path.
        assert!(!row.analyze_path.is_empty(), "[{label}] {} has no analysis path", row.title);
        for ext in ["DAT", "EXT", "2EX"] {
            let anlz = stick.join(Path::new(row.analyze_path.trim_start_matches('/')).with_extension(ext));
            let file = rbl_anlz::Anlz::read(&anlz).unwrap_or_else(|e| panic!("[{label}] {}: {e}", anlz.display()));
            assert_eq!(file.path().as_deref(), Some(row.file_path.as_str()), "[{label}] {} names another file", anlz.display());
            if ext == "DAT" {
                assert!(file.sections.iter().any(|s| &s.tag.0 == b"PQTZ" && s.as_beat_grid().is_some_and(|b| !b.is_empty())), "[{label}] {} has no beat grid", anlz.display());
            }
        }
        pdb_by_id.insert(row.id, (row.title.clone(), row.file_path.clone()));
    }
    assert_eq!(matched.len(), want.tracks.len(), "[{label}] every expected track is on the stick");

    // Playlists in export.pdb.
    let tree = pdb.playlist_nodes(pdb.table(rbl_pdb::PageType::PlaylistTree).expect("playlist tree"));
    let entries = pdb.playlist_entries(pdb.table(rbl_pdb::PageType::PlaylistEntries).expect("entries"));
    let names: BTreeMap<u32, String> = tree.iter().map(|n| (n.id, n.name.clone())).collect();
    let mut pdb_playlists: BTreeMap<String, Option<Vec<String>>> = BTreeMap::new();
    let mut pdb_parents: BTreeMap<String, String> = BTreeMap::new();
    for node in &tree {
        let tracks = (!node.is_folder).then(|| {
            let mut e: Vec<_> = entries.iter().filter(|e| e.playlist_id == node.id).collect();
            e.sort_by_key(|e| e.entry_index);
            e.iter().map(|e| nfc(&pdb_by_id[&e.track_id].0)).collect()
        });
        pdb_playlists.insert(nfc(&node.name), tracks);
        pdb_parents.insert(nfc(&node.name), nfc(&names.get(&node.parent_id).cloned().unwrap_or_default()));
    }
    assert_eq!(pdb_playlists, want.playlists, "[{label}] export.pdb playlists");
    assert_eq!(pdb_parents, want.parents, "[{label}] export.pdb folder tree");

    // exportLibrary.db, through SQL.
    let one = rbl_onelibrary::ExportLibrary::open_read_only(&db_dir.join("exportLibrary.db")).expect("exportLibrary.db opens");
    let conn = one.connection();
    let integrity: String = conn.query_row("PRAGMA integrity_check", [], |r| r.get(0)).unwrap();
    assert_eq!(integrity, "ok", "[{label}] exportLibrary.db integrity");
    let mut q = conn
        .prepare("SELECT content_id, title, path, COALESCE((SELECT name FROM artist WHERE artist_id=content.artist_id_artist),''), COALESCE((SELECT name FROM album WHERE album_id=content.album_id),'') FROM content")
        .unwrap();
    let content: BTreeMap<u32, (String, String, String, String)> = q
        .query_map([], |r| Ok((r.get::<_, u32>(0)?, (r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(content.len(), want.tracks.len(), "[{label}] exportLibrary.db content count");
    for (id, (title, path, artist, album)) in &content {
        let (pdb_title, pdb_path) = pdb_by_id.get(id).unwrap_or_else(|| panic!("[{label}] content {id} not in export.pdb"));
        assert_eq!((title, path), (pdb_title, pdb_path), "[{label}] content {id} differs between databases");
        assert!(want.tracks.iter().any(|t| t.title == nfc(title) && t.artist == nfc(artist) && t.album == nfc(album)), "[{label}] content {title:?}/{artist:?}/{album:?}");
    }
    let mut q = conn.prepare("SELECT playlist_id, COALESCE(playlist_id_parent,0), name, COALESCE(attribute,0) FROM playlist").unwrap();
    let playlists: Vec<(u32, u32, String, u32)> = q
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let one_names: BTreeMap<u32, String> = playlists.iter().map(|p| (p.0, p.2.clone())).collect();
    let mut one_playlists: BTreeMap<String, Option<Vec<String>>> = BTreeMap::new();
    let mut one_parents: BTreeMap<String, String> = BTreeMap::new();
    for (id, parent, name, attribute) in &playlists {
        let tracks = (*attribute != 1).then(|| {
            let mut q = conn.prepare("SELECT content_id FROM playlist_content WHERE playlist_id=?1 ORDER BY sequenceNo").unwrap();
            q.query_map([id], |r| r.get::<_, u32>(0)).unwrap().map(|c| nfc(&content[&c.unwrap()].0)).collect()
        });
        one_playlists.insert(nfc(name), tracks);
        one_parents.insert(nfc(name), nfc(&one_names.get(parent).cloned().unwrap_or_default()));
    }
    assert_eq!(one_playlists, want.playlists, "[{label}] exportLibrary.db playlists");
    assert_eq!(one_parents, want.parents, "[{label}] exportLibrary.db folder tree");

    // And the exporter's own full verification, assets included.
    let report = rbl_export::verify(stick).expect("verify");
    assert!(report.is_ok(), "[{label}] verify: {:?} {:?}", report.missing_audio, report.errors);
    assert_eq!(report.tracks, want.tracks.len());
    assert_eq!(report.analysis_present, want.tracks.len(), "[{label}] analysis present");
    assert_eq!(report.beat_grids, want.tracks.len(), "[{label}] beat grids");
    assert_eq!(report.overview_waveforms, want.tracks.len(), "[{label}] overview waveforms");
    assert_eq!(report.detail_waveforms, want.tracks.len(), "[{label}] detail waveforms");
    eprintln!("[{label}] stick checked: {} tracks, {} playlists, both databases agree", want.tracks.len(), want.playlists.len());
}

struct Library {
    shell: Shell,
    /// Track id -> what it should look like on the stick.
    tracks: BTreeMap<String, ExpectedTrack>,
    ids: Vec<String>,
}

fn build_library() -> Library {
    let shell = Shell::new();
    let mut files = Vec::new();
    let specs = specs();
    let started = Instant::now();
    for (i, spec) in specs.iter().enumerate() {
        let dir = shell.dir.path().join("audio").join(spec.dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(&spec.file);
        let samples = pcm(spec.seconds, 120.0 + (i % 11) as f64, 220.0 + 20.0 * i as f64);
        if spec.file.ends_with(".aiff") { write_aiff(&path, &samples) } else { write_wav(&path, &samples) }
        files.push(path);
    }
    let report = run(commands::import_files(shell.handle(), shell.state(), files.iter().map(|p| p.display().to_string()).collect())).unwrap();
    assert!(report.skipped.is_empty(), "import skipped {:?}", report.skipped);
    assert_eq!(report.tracks.len(), specs.len(), "every file imported");
    let mut tracks = BTreeMap::new();
    let mut ids = Vec::new();
    for ((imported, spec), path) in report.tracks.iter().zip(&specs).zip(&files) {
        let id = imported.id.clone();
        shell.field(&id, "title", &spec.title);
        shell.field(&id, "artist", &spec.artist);
        shell.field(&id, "album", &spec.album);
        shell.field(&id, "genre", &spec.genre);
        let editor = shell.app.state::<Arc<GridEditor>>();
        let result = run(analysis::analyse_track(shell.handle(), shell.state(), editor, id.clone(), None, None, None, None, None))
            .unwrap_or_else(|e| panic!("analyse {}: {e:?}", spec.file));
        assert!(result.beats > 0, "{} analysed with no beats", spec.file);
        tracks.insert(id.clone(), ExpectedTrack {
            title: nfc(&spec.title),
            artist: nfc(&spec.artist),
            album: nfc(&spec.album),
            hash: hash(path),
            size: std::fs::metadata(path).unwrap().len(),
        });
        ids.push(id);
    }
    // The analysis queue asks for one reload when it drains, as the window does.
    run(commands::reload_library(shell.handle(), shell.state())).unwrap();
    eprintln!("library: {} tracks imported, tagged and analysed in {:?}", ids.len(), started.elapsed());
    Library { shell, tracks, ids }
}

fn expectations(lib: &Library, root: &str, playlists: &[(&str, &str, Option<&[String]>)]) -> Expectations {
    let mut on_stick: BTreeSet<&String> = BTreeSet::new();
    let mut want_playlists = BTreeMap::new();
    let mut parents = BTreeMap::new();
    for (name, parent, tracks) in playlists {
        parents.insert(nfc(name), nfc(parent));
        want_playlists.insert(nfc(name), tracks.map(|ids| {
            on_stick.extend(ids.iter());
            ids.iter().map(|id| lib.tracks[id].title.clone()).collect()
        }));
    }
    Expectations { root: root.to_owned(), tracks: on_stick.into_iter().map(|id| lib.tracks[id].clone()).collect(), playlists: want_playlists, parents }
}

fn sync(lib: &Library, stick: &Path, playlists: Vec<String>, cleanup: bool, label: &str) -> rbxport_lib::dto::ExportReportDto {
    let started = Instant::now();
    let reports = run(commands::sync_devices(
        lib.shell.handle(),
        lib.shell.state(),
        playlists,
        vec![stick.display().to_string()],
        None,
        Some(true),
        Some(false),
        Some(cleanup),
        None,
        Some(true),
        None,
        Some(BTreeMap::from([(stick.display().to_string(), rbl_devices::volume_id(stick))])),
        None,
    ))
    .unwrap();
    assert_eq!(reports.len(), 1);
    let r = &reports[0];
    assert!(r.error.is_none(), "[{label}] sync failed: {:?}", r.error);
    let report = r.report.clone().expect("report");
    eprintln!(
        "[{label}] {:?}: tracks {} playlists {} copied {} B reused {} removed {} +{}/-{} playlists, skipped {:?}, verified {}",
        started.elapsed(), report.tracks, report.playlists, report.bytes_copied, report.reused, report.removed,
        report.playlists_added, report.playlists_removed, report.skipped, report.verified
    );
    assert!(report.verified, "[{label}] not verified");
    assert!(report.skipped.is_empty(), "[{label}] skipped {:?}", report.skipped);
    report
}

#[test]
#[ignore = "writes to the named disposable USB test volume"]
fn usb_stick_takes_a_unicode_sync_and_reads_back() {
    assert!(std::env::var_os("RBX_USB_REMOUNTED").is_none(), "run only the readback test after remounting");
    assert!(!rbl_db::is_rekordbox_app_running(), "quit rekordbox before starting a USB write test");
    let stick = stick();
    if let Some(out) = std::env::var_os("RBX_USB_EXPECTATIONS") {
        let out = PathBuf::from(out);
        assert!(!out.try_exists().unwrap(), "use a new expectations file");
        let parent = out.parent().filter(|path| !path.as_os_str().is_empty()).unwrap_or(Path::new("."));
        assert!(!parent.canonicalize().unwrap().starts_with(stick.canonicalize().unwrap()));
    }
    // An internal error reaches the report as a generic message; its detail
    // is only logged.
    let _ = tracing_subscriber::fmt().with_writer(std::io::stderr).with_env_filter("warn").try_init();
    // RBX_USB_STUCK: the stick holds an export an earlier version left
    // half-published, and the first sync must recover it.
    let stuck = std::env::var("RBX_USB_STUCK").as_deref() == Ok("1");
    if stuck {
        let journal = stick.join(".rbxport-publication/publication.json");
        let entries: Vec<serde_json::Value> = serde_json::from_slice(&std::fs::read(&journal).expect("a stuck stick has a publication journal")).unwrap();
        eprintln!("stuck stick: journal with {} entries", entries.len());
    } else {
        for name in ["PIONEER", ".PIONEER", "Contents"] {
            assert!(!stick.join(name).exists(), "{} already holds {name}: format the stick first", stick.display());
        }
    }
    let root = expected_root(&stick);
    eprintln!("stick {} -> root {root}", stick.display());

    let lib = build_library();
    let s = &lib.shell;
    let id = |i: usize| lib.ids[i].clone();
    let ids = |r: std::ops::Range<usize>| r.map(|i| lib.ids[i].clone()).collect::<Vec<_>>();
    let n = lib.ids.len();
    // 0..15 named scripts, 15..19 collisions, 19..67 bulk, 67..69 long.
    let été = ids(0..15);
    let collisions = ids(15..19);
    let bulk: Vec<String> = ids(19..67).into_iter().chain(ids(0..10)).collect(); // 58 tracks, as #210
    assert_eq!(n, 69);

    let p_ete = s.playlist("Été 2026 ☀️ — 夏のセット", ROOT, &été);
    let p_bulk = s.playlist("Плейлист 58 треков", ROOT, &bulk);
    let fetes = s.folder("Fêtes 🎉 フォルダ", ROOT);
    let _p_sub = s.playlist("Sub — 서브 리스트", &fetes, &collisions);
    let unter = s.folder("Ünter Ördner", &fetes);
    let p_tief = s.playlist("Tief 🌊 深い", &unter, &[id(3), id(10), id(67), id(68)]);
    let p_emoji = s.playlist("🎛️ Peak Time 🔊", ROOT, &[id(10), id(11), id(12)]);
    let p_new = s.playlist("Nouveau — 新しい", ROOT, &[id(13), id(14)]);

    let events = listen(&s.app);
    let first_selection = vec![p_ete.clone(), p_bulk.clone(), fetes.clone(), p_emoji.clone()];
    let want1 = expectations(&lib, root, &[
        ("Été 2026 ☀️ — 夏のセット", "", Some(&été)),
        ("Плейлист 58 треков", "", Some(&bulk)),
        ("Fêtes 🎉 フォルダ", "", None),
        ("Sub — 서브 리스트", "Fêtes 🎉 フォルダ", Some(&collisions)),
        ("Ünter Ördner", "Fêtes 🎉 フォルダ", None),
        ("Tief 🌊 深い", "Ünter Ördner", Some(&[id(3), id(10), id(67), id(68)])),
        ("🎛️ Peak Time 🔊", "", Some(&[id(10), id(11), id(12)])),
    ]);

    // 1. A fresh stick.
    let r1 = sync(&lib, &stick, first_selection.clone(), false, "sync 1 (fresh)");
    assert_progress_completes(&events, &r1, "sync 1 (fresh)");
    assert_eq!(r1.tracks as usize, want1.tracks.len());
    if stuck {
        assert!(!stick.join(".rbxport-publication").exists(), "the stuck journal was not recovered");
        eprintln!("[sync 1 (fresh)] stuck journal recovered; reused {}", r1.reused);
    } else {
        assert_eq!(r1.reused, 0);
    }
    check_stick(&stick, &want1, "sync 1 (fresh)");

    // 2. The same selection again: nothing to copy, still 100%.
    let r2 = sync(&lib, &stick, first_selection.clone(), false, "sync 2 (unchanged)");
    assert_progress_completes(&events, &r2, "sync 2 (unchanged)");
    assert_eq!(r2.reused, r2.tracks, "every track reused");
    assert_eq!(r2.bytes_copied, 0, "nothing re-copied");
    check_stick(&stick, &want1, "sync 2 (unchanged)");

    // 3. Change the selection: rename a playlist, drop one, add one, and
    // remove a track from another, with cleanup on.
    run(commands::rename_playlist(s.handle(), s.state(), p_emoji.clone(), "🎚️ Renamed — 改名".into())).unwrap();
    run(commands::remove_tracks_from_playlist(s.handle(), s.state(), p_tief.clone(), vec![id(67)])).unwrap();
    let removed_titles: BTreeSet<_> = ids(19..68).iter().map(|id| lib.tracks[id].title.clone()).collect();
    let removed_audio: Vec<String> = {
        let pdb = std::fs::read(stick.join(root).join("rekordbox/export.pdb")).unwrap();
        let pdb = rbl_pdb::Pdb::parse(&pdb).unwrap();
        pdb.track_rows(pdb.table(rbl_pdb::PageType::Tracks).unwrap()).into_iter()
            .filter(|r| removed_titles.contains(&nfc(&r.title)))
            .map(|r| r.file_path).collect()
    };
    assert_eq!(removed_audio.len(), 49);
    let second_selection = vec![p_ete.clone(), fetes.clone(), p_emoji.clone(), p_new.clone()];
    let want3 = expectations(&lib, root, &[
        ("Été 2026 ☀️ — 夏のセット", "", Some(&été)),
        ("Fêtes 🎉 フォルダ", "", None),
        ("Sub — 서브 리스트", "Fêtes 🎉 フォルダ", Some(&collisions)),
        ("Ünter Ördner", "Fêtes 🎉 フォルダ", None),
        ("Tief 🌊 深い", "Ünter Ördner", Some(&[id(3), id(10), id(68)])),
        ("🎚️ Renamed — 改名", "", Some(&[id(10), id(11), id(12)])),
        ("Nouveau — 新しい", "", Some(&[id(13), id(14)])),
    ]);
    let r3 = sync(&lib, &stick, second_selection.clone(), true, "sync 3 (changed, cleanup)");
    assert_progress_completes(&events, &r3, "sync 3 (changed, cleanup)");
    assert_eq!(r3.removed as usize, 48 + 1, "the bulk-only tracks and Long Mix Ⅰ are removed");
    assert_eq!(r3.bytes_copied, 0, "every remaining track was already there");
    for path in &removed_audio {
        assert!(!stick.join(path.trim_start_matches('/')).exists(), "removed track still on the stick: {path}");
    }
    check_stick(&stick, &want3, "sync 3 (changed, cleanup)");

    // 4. The single-playlist Export path, onto the same stick.
    let started = Instant::now();
    let r4 = run(commands::export_playlist(s.handle(), s.state(), p_bulk.clone(), stick.display().to_string(), None, Some(false), None, None, None)).unwrap();
    eprintln!("[export 4 (playlist)] {:?}: tracks {} copied {} reused {} verified {}", started.elapsed(), r4.tracks, r4.bytes_copied, r4.reused, r4.verified);
    assert!(r4.verified && r4.skipped.is_empty());
    assert_progress_completes(&events, &r4, "export 4 (playlist)");
    // Direct Export adds a playlist alongside the ones already present.
    // Ten of its 58 tracks are shared with the first playlist.
    let mut want4 = want3.clone();
    want4.tracks.extend(ids(19..67).iter().map(|id| lib.tracks[id].clone()));
    let bulk_name = "Плейлист 58 треков".to_owned();
    want4.parents.insert(bulk_name.clone(), String::new());
    want4.playlists.insert(bulk_name, Some(bulk.iter().map(|id| lib.tracks[id].title.clone()).collect()));
    assert_eq!(r4.tracks as usize, want4.tracks.len());
    check_stick(&stick, &want4, "export 4 (playlist)");

    // 5. Back to the second selection, then one loose track by Export Track.
    let r5 = sync(&lib, &stick, second_selection, true, "sync 5 (restore)");
    assert_progress_completes(&events, &r5, "sync 5 (restore)");
    assert_eq!(r5.tracks as usize, want3.tracks.len());
    check_stick(&stick, &want3, "sync 5 (restore)");
    let loose = id(67);
    let r6 = run(commands::export_tracks_to_device(s.handle(), s.state(), vec![loose.clone()], stick.display().to_string(), None, None, None, None)).unwrap();
    assert!(r6.verified && r6.skipped.is_empty());
    assert_progress_completes(&events, &r6, "export 6 (loose track)");
    assert_eq!(r6.tracks as usize, want3.tracks.len() + 1);
    let mut want6 = want3;
    want6.tracks.push(lib.tracks[&loose].clone());
    check_stick(&stick, &want6, "export 6 (loose track)");

    if let Some(out) = std::env::var_os("RBX_USB_EXPECTATIONS") {
        let file = std::fs::File::create_new(&out).expect("use a new expectations file outside the stick");
        serde_json::to_writer_pretty(file, &want6).unwrap();
        eprintln!("expectations written to {}", PathBuf::from(out).display());
    }
}

#[test]
#[ignore = "requires a previous export and remounted USB test volume"]
fn usb_stick_reads_back_after_remount() {
    assert_eq!(std::env::var("RBX_USB_REMOUNTED").as_deref(), Ok("1"));
    let stick = stick();
    let bytes = std::fs::read(expectations_path()).expect("read expectations from the export run");
    let want: Expectations = serde_json::from_slice(&bytes).unwrap();
    check_stick(&stick, &want, "after remount");
}
