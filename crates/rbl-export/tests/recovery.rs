//! Syncs onto a stick in states a USB export meets in use: an export that
//! stopped part way, on a stick something else then wrote to (#229), and a
//! stick whose files carry a clock ahead of this one. rekordbox rewrites
//! `export.pdb` and `exportLibrary.db` as soon as it sees a stick [OBS
//! 2026-10-09, rekordbox 7.2.14, Windows 11]; recovery refused such a stick
//! from then on, so it could not be synced again until it was reformatted.
#![allow(clippy::pedantic, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::Path;
use std::time::{Duration, SystemTime};

use rbl_export::{export_full, verify, Manifest, SourcePlaylist, SourceTrack, SyncNode, SyncSource};

fn tracks(src: &Path) -> Vec<SourceTrack> {
    tracks_with(src, &["DAT"], 4096)
}

/// Three tracks with `audio` bytes each, and one analysis file of every kind
/// in `analysis`.
fn tracks_with(src: &Path, analysis: &[&str], audio: usize) -> Vec<SourceTrack> {
    (0..3_u64)
        .map(|i| {
            let path = src.join(format!("Kesä {i}.mp3"));
            std::fs::write(&path, (0..audio).map(|n| (n % 249) as u8 + i as u8 + 1).collect::<Vec<u8>>()).unwrap();
            SourceTrack {
                id: i + 1,
                source_path: path,
                title: format!("Track {i}"),
                artist: "Björk".into(),
                album: "Album".into(),
                analysis: analysis.iter().map(|ext| ((*ext).to_owned(), rbl_anlz::AnlzBuilder::new().path("/x.mp3").finish())).collect(),
                ..Default::default()
            }
        })
        .collect()
}

fn sync(root: &Path, tracks: &[SourceTrack]) -> rbl_export::Result<rbl_export::ExportReport> {
    let playlists = vec![SourcePlaylist { id: 10, name: "Set".into(), track_indices: (0..tracks.len()).collect(), ..Default::default() }];
    let source = SyncSource { db_id: 123, tree: vec![SyncNode { id: 10, parent: 0, attribute: 0 }], automatic: false, cloud_db_id: 0 };
    export_full(root, tracks, &playlists, &[], None, Some(&source), &mut |_| {})
}

/// The file now carries the same bytes, written after the journal was: what
/// rekordbox leaves when it rewrites a database it sees.
fn rewrite_later(path: &Path) {
    let bytes = std::fs::read(path).unwrap();
    std::fs::write(path, bytes).unwrap();
    let later = std::fs::FileTimes::new().set_modified(SystemTime::now() + Duration::from_secs(30));
    std::fs::File::options().write(true).open(path).unwrap().set_times(later).unwrap();
}

/// A journal as a publication that stopped part way leaves it: `entries`
/// are (path, present, had_target), and `images` the new files it had not
/// published yet.
fn journal(root: &Path, entries: serde_json::Value, images: &[(&str, &[u8])], set_aside: &[(&str, &[u8])]) {
    let journal = root.join(".rbxport-publication");
    for (path, bytes) in images {
        let at = journal.join(path);
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(at, bytes).unwrap();
    }
    for (path, bytes) in set_aside {
        let at = journal.join(".previous").join(path);
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(at, bytes).unwrap();
    }
    std::fs::write(journal.join("publication.json"), serde_json::to_vec(&entries).unwrap()).unwrap();
}

fn recovered(root: &Path) -> Vec<std::path::PathBuf> {
    let dir = root.join("PIONEER/rbxport");
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("recovered-"))
        .collect()
}

#[test]
fn a_stick_rekordbox_wrote_to_after_an_interrupted_sync_syncs_again() {
    let stick = common::stick();
    let root = stick.path();
    let src = tempfile::tempdir().unwrap();
    let tracks = tracks(src.path());
    sync(root, &tracks).unwrap();
    let read = |p: &str| std::fs::read(root.join(p)).unwrap();
    let manifest = "PIONEER/rbxport/manifest.json";
    let pdb = "PIONEER/rekordbox/export.pdb";
    let db = "PIONEER/rekordbox/exportLibrary.db";
    let (manifest_before, pdb_before) = (read(manifest), read(pdb));

    // The next sync stopped after replacing the manifest and export.pdb and
    // before exportLibrary.db: the device's own two are set aside in the
    // journal, the new ones in place, and the new database still an image.
    std::fs::write(root.join(manifest), b"{\"the\": \"new manifest\"}").unwrap();
    std::fs::write(root.join(pdb), b"the new export.pdb").unwrap();
    journal(
        root,
        serde_json::json!([
            {"path": manifest, "present": true, "had_target": true, "exact": true},
            {"path": pdb, "present": true, "had_target": true, "exact": true},
            {"path": db, "present": true, "had_target": true, "exact": true},
        ]),
        &[(db, b"the new database")],
        &[(manifest, &manifest_before), (pdb, &pdb_before)],
    );
    // Then rekordbox saw the stick and rewrote its database.
    rewrite_later(&root.join(db));
    let rewritten = read(db);

    rbl_export::recover(root).unwrap();

    assert!(!root.join(".rbxport-publication").exists(), "the journal is set aside");
    assert_eq!(read(db), rewritten, "rekordbox's database is left as it is");
    assert_eq!(read(manifest), manifest_before, "the manifest is as before that sync");
    assert_eq!(read(pdb), pdb_before, "so is export.pdb");
    let kept = recovered(root);
    assert_eq!(kept.len(), 1);
    assert!(kept[0].join("publication.json").is_file());

    // And the stick takes the next sync.
    let again = sync(root, &tracks).unwrap();
    assert_eq!(again.tracks, 3);
    let check = verify(root).unwrap();
    assert!(check.is_ok(), "{:?} {:?}", check.missing_audio, check.errors);
    assert!(Manifest::load(root).is_some());
}

/// The other writer saw the new generation: the sync had published its
/// databases before it stopped, as it does within a second on HFS+.
#[test]
fn a_stick_rewritten_after_an_interrupted_sync_published_its_databases_syncs_again() {
    let stick = common::stick();
    let root = stick.path();
    let src = tempfile::tempdir().unwrap();
    let tracks = tracks(src.path());
    sync(root, &tracks).unwrap();
    let files = ["PIONEER/rbxport/manifest.json", "PIONEER/rekordbox/export.pdb", "PIONEER/rekordbox/exportExt.pdb", "PIONEER/rekordbox/exportLibrary.db"];
    let record = "PIONEER/rekordbox/playlists3.sync";
    let read = |p: &str| std::fs::read(root.join(p)).unwrap();
    let before: Vec<Vec<u8>> = files.iter().map(|f| read(f)).collect();
    let record_before = read(record);
    // A second, real sync, then put the stick back to where it was when
    // that sync stopped: databases published, the sync record not.
    sync(root, &tracks[1..]).unwrap();
    let record_after = read(record);
    std::fs::write(root.join(record), &record_before).unwrap();
    let mut entries: Vec<serde_json::Value> =
        files.iter().map(|f| serde_json::json!({"path": f, "present": true, "had_target": true, "exact": true})).collect();
    entries.push(serde_json::json!({"path": record, "present": true, "had_target": true, "exact": true}));
    let previous: Vec<(&str, &[u8])> = files.iter().zip(&before).map(|(f, b)| (*f, b.as_slice())).collect();
    journal(root, serde_json::Value::Array(entries), &[(record, &record_after)], &previous);
    // Then rekordbox saw the stick and rewrote its database.
    rewrite_later(&root.join("PIONEER/rekordbox/exportLibrary.db"));

    rbl_export::recover(root).unwrap();

    assert!(!root.join(".rbxport-publication").exists());
    assert_eq!(read(record), record_after, "the rest of the sync is published");
    assert_eq!(recovered(root).len(), 1);
    let again = sync(root, &tracks[1..]).unwrap();
    assert_eq!((again.tracks, again.reused), (2, 2));
    let check = verify(root).unwrap();
    assert!(check.is_ok(), "{:?} {:?}", check.missing_audio, check.errors);
}

#[test]
fn a_first_sync_rekordbox_wrote_to_part_way_leaves_no_manifest_of_its_own() {
    let stick = common::stick();
    let root = stick.path();
    // A first sync stopped after placing its manifest; the stick had none.
    // rekordbox then wrote a database of its own where the sync had not yet
    // put one.
    let db = "PIONEER/rekordbox/exportLibrary.db";
    let manifest = "PIONEER/rbxport/manifest.json";
    std::fs::create_dir_all(root.join("PIONEER/rbxport")).unwrap();
    std::fs::create_dir_all(root.join("PIONEER/rekordbox")).unwrap();
    std::fs::write(root.join(manifest), b"{\"the\": \"new manifest\"}").unwrap();
    std::fs::write(root.join(db), b"rekordbox's own").unwrap();
    journal(
        root,
        serde_json::json!([
            {"path": manifest, "present": true, "had_target": false, "exact": true},
            {"path": db, "present": true, "had_target": false, "exact": true},
        ]),
        &[(db, b"the new database")],
        &[],
    );
    rewrite_later(&root.join(db));

    rbl_export::recover(root).unwrap();

    assert!(!root.join(".rbxport-publication").exists());
    assert!(!root.join(manifest).exists(), "the half-published manifest is gone");
    assert_eq!(std::fs::read(root.join(db)).unwrap(), b"rekordbox's own");
    assert_eq!(recovered(root).len(), 1);
}

#[test]
fn an_interrupted_sync_nothing_touched_since_is_still_finished() {
    let stick = common::stick();
    let root = stick.path();
    let src = tempfile::tempdir().unwrap();
    sync(root, &tracks(src.path())).unwrap();
    let manifest = "PIONEER/rbxport/manifest.json";
    let new_manifest = std::fs::read(root.join(manifest)).unwrap();
    let earlier = b"{\"the\": \"earlier manifest\"}".to_vec();
    std::fs::write(root.join(manifest), &earlier).unwrap();
    journal(
        root,
        serde_json::json!([{"path": manifest, "present": true, "had_target": true, "exact": true}]),
        &[(manifest, &new_manifest)],
        &[],
    );

    rbl_export::recover(root).unwrap();

    // Rolled forward as before, nothing set aside.
    assert_eq!(std::fs::read(root.join(manifest)).unwrap(), new_manifest);
    assert!(recovered(root).is_empty());
}

/// FAT keeps local time with no zone, so a stick last written somewhere
/// ahead of this machine's clock carries files that look newer than now.
/// A sync's own publication took that for another writer and failed at 99%
/// with "the device changed after sync failed".
#[test]
fn a_stick_whose_files_look_newer_than_this_clock_still_syncs() {
    let stick = common::stick();
    let root = stick.path();
    let src = tempfile::tempdir().unwrap();
    let tracks = tracks(src.path());
    sync(root, &tracks).unwrap();
    let ahead = std::fs::FileTimes::new().set_modified(SystemTime::now() + Duration::from_secs(3600));
    for file in ["PIONEER/rekordbox/exportLibrary.db", "PIONEER/rekordbox/export.pdb", "PIONEER/rbxport/manifest.json"] {
        std::fs::File::options().write(true).open(root.join(file)).unwrap().set_times(ahead).unwrap();
    }

    let again = sync(root, &tracks[1..]).unwrap();
    assert_eq!((again.tracks, again.removed), (2, 1));
    assert!(verify(root).unwrap().is_ok());
}

/// Every path under `root` with its bytes (None for a directory).
fn tree_of(root: &Path) -> std::collections::BTreeMap<std::path::PathBuf, Option<Vec<u8>>> {
    fn walk(root: &Path, dir: &Path, out: &mut std::collections::BTreeMap<std::path::PathBuf, Option<Vec<u8>>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let relative = path.strip_prefix(root).unwrap().to_owned();
            if path.is_dir() {
                out.insert(relative, None);
                walk(root, &path, out);
            } else {
                out.insert(relative, Some(std::fs::read(&path).unwrap()));
            }
        }
    }
    let mut out = std::collections::BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn sync_with_tags(root: &Path, tracks: &[SourceTrack], my_tags: &[rbl_export::SourceMyTag], stages: &mut Vec<&'static str>) -> rbl_export::Result<rbl_export::ExportReport> {
    let source = SyncSource { db_id: 123, tree: Vec::new(), automatic: false, cloud_db_id: 0 };
    export_full(root, tracks, &[], my_tags, None, Some(&source), &mut |p| stages.push(p.stage))
}

fn set_stick_tag(root: &Path, id: i64, name: &str) {
    let conn = rbl_onelibrary::playlists::open_read_write(&root.join("PIONEER/rekordbox/exportLibrary.db")).unwrap();
    conn.execute("INSERT OR REPLACE INTO myTag(myTag_id, sequenceNo, name, attribute, myTag_id_parent) VALUES (?1, 5, ?2, 0, 0)", (id, name)).unwrap();
}

/// A tag only the stick holds, too long for exportExt.pdb, is refused by a
/// read of the catalog alone: no lock, no cleanup of a leftover stage, no
/// progress and no journal settled, whatever else is waiting on the stick.
#[test]
fn a_stick_only_overlong_tag_is_refused_before_a_lock_cleanup_or_recovery_and_syncs_once_shortened() {
    let stick = common::stick();
    let root = stick.path();
    let src = tempfile::tempdir().unwrap();
    let all = tracks(src.path());
    let mine = [rbl_export::SourceMyTag { id: 1, seq: 1, name: "Mine".into(), attribute: 0, parent: 0 }];
    sync_with_tags(root, &all[..2], &mine, &mut Vec::new()).unwrap();
    set_stick_tag(root, 77, &"é".repeat(110));
    let lock = root.join(".rbxport-write.lock");
    let _ = std::fs::remove_file(&lock);
    let stage = root.join(".rbxport-staging-leftover");
    std::fs::create_dir_all(stage.join("PIONEER")).unwrap();
    std::fs::write(stage.join("PIONEER/stale.bin"), b"left by a crash").unwrap();

    let refuse = |expect_interrupted: bool| {
        let before = tree_of(root);
        let mut stages = Vec::new();
        let message = match sync_with_tags(root, &all, &mine, &mut stages) {
            Err(rbl_export::ExportError::Conflict(message)) => message,
            other => panic!("expected the My Tag refusal, got {other:?}"),
        };
        assert!(message.contains("already on the USB") && message.contains("110 UTF-16 units"), "{message}");
        assert!(message.contains("changed nothing"), "{message}");
        assert_eq!(message.contains("interrupted sync"), expect_interrupted, "{message}");
        assert!(stages.is_empty(), "no progress is reported: {stages:?}");
        assert!(!lock.exists(), "no lock is created");
        assert!(stage.exists(), "the leftover stage is not cleaned up");
        assert_eq!(tree_of(root), before, "every path and byte, journal and stage included, is as it was");
    };

    // No journal.
    refuse(false);

    // A pending journal whose staged catalog is byte-identical to the stick's.
    let catalog = "PIONEER/rekordbox/exportLibrary.db";
    let image = std::fs::read(root.join(catalog)).unwrap();
    journal(root, serde_json::json!([{"path": catalog, "present": true, "had_target": true, "exact": true}]), &[(catalog, &image)], &[]);
    refuse(true);
    assert!(rbl_export::recovery_pending(root), "the journal was not settled");

    // Shortened on the stick, the interrupted publication is settled and the sync goes through.
    set_stick_tag(root, 77, &"é".repeat(109));
    std::fs::write(root.join(".rbxport-publication").join(catalog), std::fs::read(root.join(catalog)).unwrap()).unwrap();
    let mut stages = Vec::new();
    sync_with_tags(root, &all, &mine, &mut stages).unwrap();
    assert!(stages.contains(&"recovering"), "{stages:?}");
    assert!(!rbl_export::recovery_pending(root));
    assert!(!stage.exists(), "an ordinary sync cleans the leftover stage up");
    assert!(verify(root).unwrap().is_ok());
}

// ---------------------------------------------------------------------------
// The My Tag gate against the recovery a pending journal would run.
//
// Every state below is judged twice: by `check_my_tags_before_recovery`, and
// by the recovery itself, run on a copy of the same tree with its modification
// times. The gate must refuse exactly when recovery would leave the catalog
// holding the overlong tag, and must leave the stick byte for byte as it was
// when it refuses.
// ---------------------------------------------------------------------------

const CATALOG: &str = "PIONEER/rekordbox/exportLibrary.db";
const LONG_TAG_ID: i64 = 77;

/// What a rig's stick holds: the analysis files of each track, the size of
/// its audio, and whether it carries the XDJ-R1 files.
#[derive(Clone, Copy)]
struct Shape {
    analysis: &'static [&'static str],
    audio: usize,
    r1: bool,
}

const SMALL: Shape = Shape { analysis: &["DAT"], audio: 4096, r1: false };

struct Rig {
    stick: tempfile::TempDir,
    _source: tempfile::TempDir,
    all: Vec<SourceTrack>,
    mine: Vec<rbl_export::SourceMyTag>,
    good: Vec<u8>,
    bad: Vec<u8>,
    r1: bool,
}

/// A sync of `tracks` to `root`, with the XDJ-R1 files when `r1`.
fn sync_shaped(root: &Path, tracks: &[SourceTrack], my_tags: &[rbl_export::SourceMyTag], r1: bool, stages: &mut Vec<&'static str>) -> rbl_export::Result<rbl_export::ExportReport> {
    if !r1 {
        return sync_with_tags(root, tracks, my_tags, stages);
    }
    let source = SyncSource { db_id: 123, tree: Vec::new(), automatic: false, cloud_db_id: 0 };
    let options = rbl_export::ExportOptions { sync: Some(&source), xdj_r1_support: true, ..Default::default() };
    rbl_export::export_with_options(root, tracks, &[], my_tags, &options, &mut |p| stages.push(p.stage))
}

/// Three WAV tracks of the kind the XDJ-R1 files are built from.
fn r1_tracks(src: &Path) -> Vec<SourceTrack> {
    (1..=3_u64)
        .map(|id| {
            let path = src.join(format!("track{id}.wav"));
            let len = 44100_u32 * 4;
            let mut b = Vec::new();
            b.extend(b"RIFF");
            b.extend((len + 36).to_le_bytes());
            b.extend(b"WAVEfmt ");
            b.extend(16_u32.to_le_bytes());
            b.extend(1_u16.to_le_bytes());
            b.extend(2_u16.to_le_bytes());
            b.extend(44100_u32.to_le_bytes());
            b.extend(176_400_u32.to_le_bytes());
            b.extend(4_u16.to_le_bytes());
            b.extend(16_u16.to_le_bytes());
            b.extend(b"data");
            b.extend(len.to_le_bytes());
            b.resize(b.len() + len as usize, 0);
            std::fs::write(&path, b).unwrap();
            SourceTrack {
                id,
                source_path: path,
                title: format!("Track {id}"),
                artist: "Artist".into(),
                album: "Album".into(),
                sample_rate: 44100,
                duration_sec: 1,
                metadata: rbl_core::ExportMetadata { bit_depth: 16, hot_cue_auto_load: true, ..Default::default() },
                ..Default::default()
            }
        })
        .collect()
}

fn set_tag_in(db: &Path, id: i64, name: &str) {
    let conn = rbl_onelibrary::playlists::open_read_write(db).unwrap();
    conn.execute("INSERT OR REPLACE INTO myTag(myTag_id, sequenceNo, name, attribute, myTag_id_parent) VALUES (?1, 5, ?2, 0, 0)", (id, name)).unwrap();
}

impl Rig {
    /// A synced stick whose catalog is `good`, and `bad`: the same catalog with
    /// a 110-unit tag only the stick holds.
    fn new() -> Self {
        Self::shaped(SMALL)
    }

    fn shaped(shape: Shape) -> Self {
        let stick = common::stick();
        let source = tempfile::tempdir().unwrap();
        let all = if shape.r1 { r1_tracks(source.path()) } else { tracks_with(source.path(), shape.analysis, shape.audio) };
        let mine = vec![rbl_export::SourceMyTag { id: 1, seq: 1, name: "Mine".into(), attribute: 0, parent: 0 }];
        sync_shaped(stick.path(), &all[..2], &mine, shape.r1, &mut Vec::new()).unwrap();
        let good = std::fs::read(stick.path().join(CATALOG)).unwrap();
        let scratch = tempfile::tempdir().unwrap();
        let copy = scratch.path().join("exportLibrary.db");
        std::fs::write(&copy, &good).unwrap();
        set_tag_in(&copy, LONG_TAG_ID, &"é".repeat(110));
        assert!(!scratch.path().join("exportLibrary.db-wal").exists(), "the bad catalog must be one file");
        let bad = std::fs::read(&copy).unwrap();
        assert_ne!(good, bad);
        Self { stick, _source: source, all, mine, good, bad, r1: shape.r1 }
    }

    /// A sync of `tracks` as this rig's stick is synced.
    fn sync(&self, tracks: &[SourceTrack], stages: &mut Vec<&'static str>) -> rbl_export::Result<rbl_export::ExportReport> {
        sync_shaped(self.root(), tracks, &self.mine, self.r1, stages)
    }

    fn root(&self) -> &Path { self.stick.path() }

    fn live(&self, bytes: &[u8]) { std::fs::write(self.root().join(CATALOG), bytes).unwrap(); }

    fn journal(&self, images: &[(&str, &[u8])], previous: &[(&str, &[u8])], markers: &[&str]) {
        let catalog = serde_json::json!([{"path": CATALOG, "present": true, "had_target": true, "exact": true}]);
        std::fs::create_dir_all(self.root().join(".rbxport-publication")).unwrap();
        journal(self.root(), catalog, images, previous);
        for marker in markers {
            std::fs::write(self.root().join(".rbxport-publication").join(marker), b"1").unwrap();
        }
    }

    fn gate(&self) -> rbl_export::Result<()> {
        rbl_export::check_my_tags_before_recovery(self.root(), &self.mine, None)
    }

    /// Whether the real recovery, run on a copy that keeps every modification
    /// time, leaves the overlong tag in the catalog.
    fn recovery_leaves_the_long_tag(&self) -> bool {
        let copy = tempfile::tempdir().unwrap();
        copy_with_times(self.root(), copy.path());
        let _ = rbl_export::recover(copy.path());
        let name = rbl_export::export_root_name(copy.path()).unwrap();
        has_long_tag(&copy.path().join(name).join("rekordbox/exportLibrary.db"))
    }

    /// The gate and recovery agree; a refusal leaves the tree untouched.
    fn assert_gate_matches_recovery(&self, what: &str, refuses: bool) {
        let before = tree_of(self.root());
        let leaves = self.recovery_leaves_the_long_tag();
        assert_eq!(leaves, refuses, "{what}: the test's own expectation disagrees with recovery");
        match self.gate() {
            Err(rbl_export::ExportError::Conflict(message)) => {
                assert!(refuses, "{what}: refused a recovery that leaves a catalog that fits: {message}");
                assert!(message.contains("My Tag") && message.contains("changed nothing"), "{what}: {message}");
            }
            Ok(()) => assert!(!refuses, "{what}: let a recovery that leaves the overlong tag start"),
            Err(other) => panic!("{what}: {other:?}"),
        }
        assert_eq!(tree_of(self.root()), before, "{what}: the check changed the stick");
    }

    fn assert_syncs_through(&self, what: &str) {
        let mut stages = Vec::new();
        let report = self.sync(&self.all, &mut stages).unwrap_or_else(|e| panic!("{what}: {e}"));
        assert!(report.verified, "{what}");
        assert!(!rbl_export::recovery_pending(self.root()), "{what}");
        assert!(!has_long_tag(&self.root().join(CATALOG)), "{what}: the overlong tag is on the stick");
        assert!(verify(self.root()).unwrap().is_ok(), "{what}");
    }

    fn assert_refused_by_sync(&self, what: &str) {
        let before = tree_of(self.root());
        let mut stages = Vec::new();
        match self.sync(&self.all, &mut stages) {
            Err(rbl_export::ExportError::Conflict(message)) => assert!(message.contains("My Tag"), "{what}: {message}"),
            other => panic!("{what}: expected the My Tag refusal, got {other:?}"),
        }
        assert!(stages.is_empty(), "{what}: {stages:?}");
        assert_eq!(tree_of(self.root()), before, "{what}: tree and journal bytes");
        assert!(rbl_export::recovery_pending(self.root()), "{what}");
    }
}

fn has_long_tag(db: &Path) -> bool {
    let Ok(bytes) = std::fs::read(db) else { return false };
    let scratch = tempfile::tempdir().unwrap();
    std::fs::write(scratch.path().join("exportLibrary.db"), bytes).unwrap();
    if let Ok(wal) = std::fs::read(db.with_file_name("exportLibrary.db-wal")) {
        std::fs::write(scratch.path().join("exportLibrary.db-wal"), wal).unwrap();
    }
    let Ok(library) = rbl_onelibrary::ExportLibrary::open_read_only(&scratch.path().join("exportLibrary.db")) else { return false };
    library.connection().query_row("SELECT COUNT(*) FROM myTag WHERE myTag_id = ?1", [LONG_TAG_ID], |r| r.get::<_, i64>(0)).unwrap() > 0
}

fn copy_with_times(from: &Path, to: &Path) {
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            std::fs::create_dir_all(&target).unwrap();
            copy_with_times(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
            let modified = entry.metadata().unwrap().modified().unwrap();
            std::fs::File::options().write(true).open(&target).unwrap().set_modified(modified).unwrap();
        }
    }
}

fn live_path(rig: &Rig) -> std::path::PathBuf { rig.root().join(CATALOG) }

/// Staged good image over a bad live catalog, no previous file: recovery
/// publishes the good one, so the sync is not refused and then goes through.
#[test]
fn a_staged_good_catalog_over_a_bad_live_one_is_recovered_not_refused() {
    let rig = Rig::new();
    rig.live(&rig.bad);
    rig.journal(&[(CATALOG, &rig.good)], &[], &[]);
    rig.assert_gate_matches_recovery("staged good, live bad, no previous", false);
    rig.assert_syncs_through("staged good, live bad, no previous");
}

/// A bad staged image, but rekordbox wrote a good catalog after the journal:
/// recovery sets the journal aside and keeps the live file.
#[test]
fn a_bad_staged_catalog_beside_a_newer_good_live_one_is_recovered_not_refused() {
    let rig = Rig::new();
    rig.journal(&[(CATALOG, &rig.bad)], &[], &[]);
    rig.live(&rig.good);
    rewrite_later(&live_path(&rig));
    rig.assert_gate_matches_recovery("staged bad, newer good live", false);
    rig.assert_syncs_through("staged bad, newer good live");
    assert_eq!(recovered(rig.root()).len(), 1, "the journal was set aside as for any other writer");
}

#[test]
fn a_bad_staged_catalog_that_recovery_would_publish_is_refused_and_the_journal_stays() {
    let rig = Rig::new();
    rig.journal(&[(CATALOG, &rig.bad)], &[], &[]);
    rig.assert_gate_matches_recovery("staged bad over older good live", true);
    rig.assert_refused_by_sync("staged bad over older good live");
}

#[test]
fn a_rollback_is_judged_by_the_generation_it_restores() {
    // Rolling back to a bad previous file.
    let rig = Rig::new();
    rig.journal(&[], &[(CATALOG, &rig.bad)], &[".rollback"]);
    rig.assert_gate_matches_recovery("rollback to a bad previous", true);
    rig.assert_refused_by_sync("rollback to a bad previous");

    // Rolling back to a good previous file replaces a bad live one.
    let rig = Rig::new();
    rig.live(&rig.bad);
    rig.journal(&[], &[(CATALOG, &rig.good)], &[".rollback"]);
    rig.assert_gate_matches_recovery("rollback to a good previous over a bad live", false);
    rig.assert_syncs_through("rollback to a good previous over a bad live");
}

/// A publication that finished but still owes its verification: a good live
/// catalog stays when the stick verifies, and goes back to a bad previous one
/// when it does not.
#[test]
fn a_verification_still_owed_is_judged_by_whether_it_passes() {
    let rig = Rig::new();
    rig.journal(&[], &[(CATALOG, &rig.bad)], &[".verification-required"]);
    rig.assert_gate_matches_recovery("verification passes", false);
    rig.assert_syncs_through("verification passes");

    let rig = Rig::new();
    rig.journal(&[], &[(CATALOG, &rig.bad)], &[".verification-required"]);
    let audio = walk_files(&rig.root().join("Contents")).into_iter().next().unwrap();
    std::fs::remove_file(audio).unwrap();
    rig.assert_gate_matches_recovery("verification fails and the bad previous comes back", true);
    rig.assert_refused_by_sync("verification fails and the bad previous comes back");
}

fn walk_files(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() { out.extend(walk_files(&path)); } else { out.push(path); }
    }
    out.sort();
    out
}

/// The size past which a copy once stood in for a file with zeros.
const BIG: u64 = 4 << 20;

/// `path` grown past 4 MiB and still a valid analysis file: one more section
/// the parser skips, its declared length corrected. The same length of zeros
/// does not parse.
fn grow_an_analysis_file(path: &Path) {
    let mut bytes = std::fs::read(path).unwrap();
    let extra = 5 << 20;
    bytes.extend_from_slice(b"PZZZ");
    bytes.extend_from_slice(&12_u32.to_be_bytes());
    bytes.extend_from_slice(&(12_u32 + extra).to_be_bytes());
    bytes.extend((0..extra).map(|i| (i % 251) as u8 + 1));
    let total = bytes.len() as u32;
    bytes[8..12].copy_from_slice(&total.to_be_bytes());
    std::fs::write(path, &bytes).unwrap();
    assert!(rbl_anlz::parse(&bytes).is_ok(), "the grown file must be a valid analysis file");
    assert!(rbl_anlz::parse(&vec![0; bytes.len()]).is_err(), "a zero stand-in of the same length must not parse");
    assert!(bytes.len() as u64 > BIG);
}

/// The first exported `ANLZ0000.<extension>` on the stick, grown past 4 MiB.
fn grow_analysis(root: &Path, extension: &str) -> std::path::PathBuf {
    let path = walk_files(&root.join("PIONEER/USBANLZ")).into_iter().find(|p| p.extension().is_some_and(|e| e == extension)).unwrap();
    grow_an_analysis_file(&path);
    path
}

/// A file the manifest hashes for the XDJ-R1 (`generation.r1_files`), grown
/// past 4 MiB, with the manifest taking its new hash: a stick whose R1 set is
/// intact, which `r1::verify` therefore accepts. With `only_hashed`, a large
/// file that only the manifest names, which nothing but its hash would read.
fn grow_an_r1_file(root: &Path, only_hashed: bool) -> std::path::PathBuf {
    let manifest_path = Manifest::path(root);
    let mut manifest: Manifest = serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
    let files = &manifest.generation.as_ref().unwrap().r1_files;
    assert!(!files.is_empty(), "the stick must carry the R1 files");
    let key = if only_hashed {
        "PIONEER/R1/artwork.jpg".to_owned()
    } else {
        files
            .keys()
            .find(|k| !rbl_export::cbm::FILES.iter().any(|f| k.ends_with(f)))
            .unwrap_or_else(|| panic!("no hashed R1 file besides the Cbm set: {:?}", files.keys().collect::<Vec<_>>()))
            .clone()
    };
    let path = root.join(&key);
    if only_hashed {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, (0..(5 << 20)).map(|i| (i % 251) as u8 + 1).collect::<Vec<u8>>()).unwrap();
    } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dat") || e.eq_ignore_ascii_case("ext") || e.eq_ignore_ascii_case("2ex")) {
        grow_an_analysis_file(&path);
    } else {
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.extend((0..(5 << 20)).map(|i| (i % 251) as u8 + 1));
        std::fs::write(&path, bytes).unwrap();
    }
    let generation = manifest.generation.as_mut().unwrap();
    generation.r1_files.insert(key, blake3::hash(&std::fs::read(&path).unwrap()).to_hex().to_string());
    let structure = rbl_export::incremental::manifest_structure(&manifest).unwrap();
    manifest.generation.as_mut().unwrap().structure = structure;
    std::fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    assert!(Manifest::load(root).unwrap().generation.is_some(), "the manifest must still own its generation");
    path
}

/// A publication that finished and owes its verification, whose live catalog
/// is the bad one over a good previous: verification passing finalizes the bad
/// catalog, failing restores the good one. The verification parses or hashes
/// `file`, so it must be read as it is and not as a stand-in of the same
/// length, or the dry run would see a failure the stick does not have and let
/// the sync recover into a bad catalog.
fn assert_an_owed_verification_reads(rig: &Rig, file: &Path, what: &str) {
    rig.live(&rig.bad);
    rig.journal(&[], &[(CATALOG, &rig.good)], &[".verification-required"]);
    assert!(std::fs::metadata(file).unwrap().len() > BIG, "{what}");
    // Recovery verifies, finalizes the bad catalog: refused, nothing changed.
    rig.assert_gate_matches_recovery(&format!("{what}: verification passes, bad live"), true);
    rig.assert_refused_by_sync(&format!("{what}: verification passes, bad live"));

    // The same stick whose large file is genuinely damaged: verification
    // fails, the good previous catalog returns, nothing is refused.
    let original = std::fs::read(file).unwrap();
    let mut bytes = original.clone();
    bytes[..4].copy_from_slice(b"XXXX");
    std::fs::write(file, bytes).unwrap();
    rig.assert_gate_matches_recovery(&format!("{what}: verification fails over the damaged file"), false);
    // The first sync's recovery reports the rollback it made (not a My Tag
    // refusal); the catalog it restored is the good one, and the next syncs.
    let first = rig.sync(&rig.all, &mut Vec::new());
    assert!(matches!(&first, Err(e) if e.to_string().contains("did not verify")), "{what}: {first:?}");
    assert!(!has_long_tag(&live_path(rig)), "{what}");
    // The rollback restores the catalogs, not the damaged file; a sync of an R1
    // stick refuses a hashed file that changed, so put it back first.
    std::fs::write(file, original).unwrap();
    rig.assert_syncs_through(&format!("{what}: after the rollback"));
}

const ANALYSIS: Shape = Shape { analysis: &["DAT", "EXT", "2EX"], audio: 4096, r1: false };

#[test]
fn a_verification_owed_reads_a_large_dat_file_as_it_is() {
    let rig = Rig::shaped(ANALYSIS);
    let file = grow_analysis(rig.root(), "DAT");
    assert_an_owed_verification_reads(&rig, &file, "DAT");
}

#[test]
fn a_verification_owed_reads_a_large_ext_file_as_it_is() {
    let rig = Rig::shaped(ANALYSIS);
    let file = grow_analysis(rig.root(), "EXT");
    assert_an_owed_verification_reads(&rig, &file, "EXT");
}

#[test]
fn a_verification_owed_reads_a_large_2ex_file_as_it_is() {
    let rig = Rig::shaped(ANALYSIS);
    let file = grow_analysis(rig.root(), "2EX");
    assert_an_owed_verification_reads(&rig, &file, "2EX");
}

/// The R1 set is content-hashed by the verification: a hashed file over 4 MiB
/// whose bytes are not the manifest's fails it. One is an analysis file the
/// catalog lists too; the other only the manifest names.
#[test]
fn a_verification_owed_hashes_a_large_r1_file_as_it_is() {
    for only_hashed in [false, true] {
        let rig = Rig::shaped(Shape { analysis: &[], audio: 0, r1: true });
        let file = grow_an_r1_file(rig.root(), only_hashed);
        assert!(rbl_export::verify(rig.root()).unwrap().is_ok(), "the grown R1 stick must verify");
        assert_an_owed_verification_reads(&rig, &file, if only_hashed { "R1 file only the manifest names" } else { "R1 analysis file" });
    }
}

/// Large audio is only looked for: it stays a hole in the copy, and the gate
/// and recovery still agree, with the audio present and with it gone.
#[test]
fn large_audio_is_never_read_and_the_gate_still_matches_recovery() {
    let rig = Rig::shaped(Shape { analysis: &["DAT", "EXT", "2EX"], audio: 5 << 20, r1: false });
    let audio = walk_files(&rig.root().join("Contents"));
    assert!(audio.iter().all(|p| std::fs::metadata(p).unwrap().len() > BIG));
    rig.live(&rig.bad);
    rig.journal(&[], &[(CATALOG, &rig.good)], &[".verification-required"]);
    rig.assert_gate_matches_recovery("large audio present, verification passes", true);
    rig.assert_refused_by_sync("large audio present, verification passes");
    std::fs::remove_file(&audio[0]).unwrap();
    rig.assert_gate_matches_recovery("large audio missing, verification fails", false);
    let first = rig.sync(&rig.all, &mut Vec::new());
    assert!(first.is_err(), "{first:?}");
    assert!(!has_long_tag(&live_path(&rig)));
}

/// A journal with no record of what it published, and a malformed one, with a
/// verification owed: recovery stops before it replays or verifies anything,
/// so the catalog it leaves is the live one, bad or good, and the gate says so.
#[test]
fn a_missing_or_malformed_record_with_a_verification_owed_leaves_the_live_catalog() {
    for (live_bad, refuses) in [(true, true), (false, false)] {
        let rig = Rig::new();
        rig.live(if live_bad { &rig.bad } else { &rig.good });
        rig.journal(&[(CATALOG, &rig.good)], &[(CATALOG, &rig.good)], &[".verification-required"]);
        std::fs::remove_file(rig.root().join(".rbxport-publication/publication.json")).unwrap();
        rig.assert_gate_matches_recovery(&format!("owed verification, no record, live bad: {live_bad}"), refuses);
        std::fs::write(rig.root().join(".rbxport-publication/publication.json"), b"[{\"path\":").unwrap();
        rig.assert_gate_matches_recovery(&format!("owed verification, torn record, live bad: {live_bad}"), refuses);
        // A readable record with a moves file that is not one: recovery stops
        // on it before it publishes the staged image.
        let entries = serde_json::json!([{"path": CATALOG, "present": true, "had_target": true, "exact": true}]);
        std::fs::write(rig.root().join(".rbxport-publication/publication.json"), serde_json::to_vec(&entries).unwrap()).unwrap();
        std::fs::write(rig.root().join(".rbxport-publication/.moves.json"), b"not json").unwrap();
        rig.assert_gate_matches_recovery(&format!("owed verification, malformed moves, live bad: {live_bad}"), refuses);
    }
}

/// A journal recorded in the older, non-exact spelling that lists a staged
/// audio image and the catalog by names in decomposed (NFD) form: the stick
/// keeps NFC names, and the copy the gate recovers must answer to both.
#[test]
fn a_journal_listing_decomposed_names_follows_recovery() {
    use unicode_normalization::UnicodeNormalization;
    let rig = Rig::shaped(Shape { analysis: &["DAT"], audio: 5 << 20, r1: false });
    let audio = walk_files(&rig.root().join("Contents")).into_iter().next().unwrap();
    let nfc = audio.strip_prefix(rig.root()).unwrap().to_str().unwrap().nfc().collect::<String>();
    let nfd = nfc.nfd().collect::<String>();
    assert!(nfc.contains('ä'), "{nfc}");
    assert_ne!(nfc, nfd);
    let entries = serde_json::json!([
        {"path": nfd, "present": true, "had_target": true},
        {"path": CATALOG, "present": true, "had_target": true},
    ]);
    let image = vec![9_u8; (BIG + 4096) as usize];
    // The journal records the listed spelling, while the image was written in NFC.
    journal(rig.root(), entries, &[(&nfc, &image), (CATALOG, &rig.bad)], &[]);
    rig.assert_gate_matches_recovery("decomposed names, bad staged catalog", true);
    rig.assert_refused_by_sync("decomposed names, bad staged catalog");

    let rig = Rig::shaped(Shape { analysis: &["DAT"], audio: 5 << 20, r1: false });
    let entries = serde_json::json!([{"path": nfd, "present": true, "had_target": true}, {"path": CATALOG, "present": true, "had_target": true}]);
    journal(rig.root(), entries, &[(&nfc, &image), (CATALOG, &rig.good)], &[]);
    rig.assert_gate_matches_recovery("decomposed names, good staged catalog", false);
}

/// `verify` recovers before it reads, outside any sync, so it takes the same
/// gate: a journal that would publish a My Tag exportExt.pdb cannot describe
/// is refused with the stick untouched, a good one is recovered and verified,
/// and a stick that merely holds such a tag, with nothing pending, verifies.
#[test]
fn verify_refuses_a_journal_that_would_publish_an_overlong_tag() {
    let rig = Rig::new();
    rig.journal(&[(CATALOG, &rig.bad)], &[], &[]);
    let before = tree_of(rig.root());
    match verify(rig.root()) {
        Err(rbl_export::ExportError::Conflict(message)) => assert!(message.contains("My Tag") && message.contains("interrupted sync") && message.contains("changed nothing"), "{message}"),
        other => panic!("verify must refuse the journal, got {other:?}"),
    }
    assert_eq!(tree_of(rig.root()), before, "tree and journal bytes");
    assert!(rbl_export::recovery_pending(rig.root()));
    // The sync refuses it too, the same way.
    rig.assert_refused_by_sync("verify route, bad staged catalog");

    // A verification owed over a good previous catalog, whose live one is bad.
    let rig = Rig::new();
    rig.live(&rig.bad);
    rig.journal(&[], &[(CATALOG, &rig.good)], &[".verification-required"]);
    let before = tree_of(rig.root());
    assert!(matches!(verify(rig.root()), Err(rbl_export::ExportError::Conflict(m)) if m.contains("My Tag")));
    assert_eq!(tree_of(rig.root()), before);

    // A good staged catalog is recovered, then verified.
    let rig = Rig::new();
    rig.journal(&[(CATALOG, &rig.good)], &[], &[]);
    assert!(verify(rig.root()).unwrap().is_ok());
    assert!(!rbl_export::recovery_pending(rig.root()));

    // Nothing pending: the tag on the stick does not stop a read-back.
    let rig = Rig::new();
    rig.live(&rig.bad);
    assert!(verify(rig.root()).unwrap().is_ok());
}

/// A lost image: recovery restores the previous file over a missing live one
/// before it stops, so what it leaves is the previous catalog.
#[test]
fn a_missing_staged_image_is_judged_by_what_recovery_restores() {
    let rig = Rig::new();
    std::fs::remove_file(live_path(&rig)).unwrap();
    rig.journal(&[], &[(CATALOG, &rig.bad)], &[]);
    rig.assert_gate_matches_recovery("lost image, bad previous, no live", true);
    rig.assert_refused_by_sync("lost image, bad previous, no live");

    let rig = Rig::new();
    std::fs::remove_file(live_path(&rig)).unwrap();
    rig.journal(&[], &[(CATALOG, &rig.good)], &[]);
    rig.assert_gate_matches_recovery("lost image, good previous, no live", false);

    // Nothing at all to restore: no catalog is left, and recovery's own error
    // is what the sync reports.
    let rig = Rig::new();
    std::fs::remove_file(live_path(&rig)).unwrap();
    rig.journal(&[], &[], &[]);
    rig.assert_gate_matches_recovery("lost image, no previous, no live", false);
    assert!(!matches!(sync_with_tags(rig.root(), &rig.all, &rig.mine, &mut Vec::new()), Err(rbl_export::ExportError::Conflict(m)) if m.contains("My Tag")));
}

#[test]
fn a_malformed_journal_is_judged_by_the_catalog_it_leaves_in_place() {
    for (live_bad, refuses) in [(true, true), (false, false)] {
        let rig = Rig::new();
        rig.live(if live_bad { &rig.bad } else { &rig.good });
        rig.journal(&[(CATALOG, &rig.good)], &[], &[]);
        std::fs::write(rig.root().join(".rbxport-publication/publication.json"), b"{ not a journal").unwrap();
        rig.assert_gate_matches_recovery(&format!("malformed journal, live bad: {live_bad}"), refuses);
    }
    // And with no record at all.
    let rig = Rig::new();
    rig.journal(&[(CATALOG, &rig.good)], &[], &[]);
    std::fs::remove_file(rig.root().join(".rbxport-publication/publication.json")).unwrap();
    rig.assert_gate_matches_recovery("journal without a record", false);
}

/// A journal naming a file another writer replaced after it began, with the
/// SQLite companion belonging to the database beside it.
#[test]
fn companions_and_changed_files_follow_recovery() {
    let rig = Rig::new();
    let wal = format!("{CATALOG}-wal");
    let entries = serde_json::json!([
        {"path": CATALOG, "present": true, "had_target": true, "exact": true},
        {"path": wal, "present": true, "had_target": false, "exact": true},
    ]);
    // A staged good catalog, and a staged wal that is not a valid one: the
    // catalog recovery leaves is judged as it reads.
    journal(rig.root(), entries, &[(CATALOG, &rig.good), (&wal, b"")], &[]);
    rig.assert_gate_matches_recovery("good image with an empty companion", false);
}

/// The hidden root, and a journal recorded in the older, non-exact spelling.
#[test]
fn a_hidden_root_and_an_older_journal_spelling_follow_recovery() {
    let stick = common::stick();
    let source = tempfile::tempdir().unwrap();
    let all = tracks(source.path());
    let mine = [rbl_export::SourceMyTag { id: 1, seq: 1, name: "Mine".into(), attribute: 0, parent: 0 }];
    let sync = SyncSource { db_id: 123, tree: Vec::new(), automatic: false, cloud_db_id: 0 };
    let options = rbl_export::ExportOptions { sync: Some(&sync), root: Some(rbl_export::ExportRoot::Hidden), ..Default::default() };
    rbl_export::export_with_options(stick.path(), &all[..2], &[], &mine, &options, &mut |_| {}).unwrap();
    let catalog = ".PIONEER/rekordbox/exportLibrary.db";
    let good = std::fs::read(stick.path().join(catalog)).unwrap();
    let scratch = tempfile::tempdir().unwrap();
    std::fs::write(scratch.path().join("exportLibrary.db"), &good).unwrap();
    set_tag_in(&scratch.path().join("exportLibrary.db"), LONG_TAG_ID, &"é".repeat(110));
    let bad = std::fs::read(scratch.path().join("exportLibrary.db")).unwrap();

    // `exact: false` is how journals written before the field recorded a name.
    let entries = serde_json::json!([{"path": catalog, "present": true, "had_target": true}]);
    journal(stick.path(), entries, &[(catalog, &bad)], &[]);
    let before = tree_of(stick.path());
    match rbl_export::check_my_tags_before_recovery(stick.path(), &mine, None) {
        Err(rbl_export::ExportError::Conflict(message)) => assert!(message.contains("My Tag"), "{message}"),
        other => panic!("a bad catalog under the hidden root must be refused, got {other:?}"),
    }
    assert_eq!(tree_of(stick.path()), before);
}

/// A stick that cannot be checked is refused, never quietly recovered.
#[test]
fn a_stick_that_cannot_be_checked_is_refused_before_anything_changes() {
    // A catalog that is not a database, and no journal.
    let rig = Rig::new();
    rig.live(b"not a database, not even close, but long enough to look like one");
    let before = tree_of(rig.root());
    let mut stages = Vec::new();
    match sync_with_tags(rig.root(), &rig.all, &rig.mine, &mut stages) {
        Err(rbl_export::ExportError::Conflict(message)) => assert!(message.contains("could not be checked") && message.contains("changed"), "{message}"),
        other => panic!("{other:?}"),
    }
    assert!(stages.is_empty());
    assert_eq!(tree_of(rig.root()), before);
}

/// A journal image that cannot be read makes the dry run fail, and the sync
/// stops there instead of letting recovery start unchecked.
#[cfg(unix)]
#[test]
fn an_unreadable_journal_image_refuses_before_recovery_starts() {
    use std::os::unix::fs::PermissionsExt;
    let rig = Rig::new();
    rig.journal(&[(CATALOG, &rig.good)], &[], &[]);
    let image = rig.root().join(".rbxport-publication").join(CATALOG);
    std::fs::set_permissions(&image, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read(&image).is_ok() { return; } // running as a user that ignores modes
    let before = tree_of_unreadable_ok(rig.root());
    let mut stages = Vec::new();
    let result = sync_with_tags(rig.root(), &rig.all, &rig.mine, &mut stages);
    std::fs::set_permissions(&image, std::fs::Permissions::from_mode(0o644)).unwrap();
    match result {
        Err(rbl_export::ExportError::Conflict(message)) => assert!(message.contains("could not be checked") && message.contains("not settled"), "{message}"),
        other => panic!("{other:?}"),
    }
    assert!(stages.is_empty(), "{stages:?}");
    assert!(rbl_export::recovery_pending(rig.root()));
    assert_eq!(tree_of_unreadable_ok(rig.root()), before);
}

#[cfg(unix)]
fn tree_of_unreadable_ok(root: &Path) -> Vec<std::path::PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            out.push(path.clone());
            if path.is_dir() { walk(&path, out); }
        }
    }
    let mut out = Vec::new();
    walk(root, &mut out);
    out.sort();
    out
}

/// A tag committed only to the `-wal` beside the catalog is read, with and
/// without a journal, as the sync itself reads it.
#[test]
fn a_tag_held_in_the_write_ahead_log_is_seen() {
    let rig = Rig::new();
    let live = live_path(&rig);
    let conn = rbl_onelibrary::playlists::open_read_write(&live).unwrap();
    conn.pragma_update(None, "journal_mode", "WAL").unwrap();
    conn.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
    conn.execute("INSERT OR REPLACE INTO myTag(myTag_id, sequenceNo, name, attribute, myTag_id_parent) VALUES (?1, 5, ?2, 0, 0)", (LONG_TAG_ID, "é".repeat(110))).unwrap();
    let wal = rig.root().join("PIONEER/rekordbox/exportLibrary.db-wal");
    assert!(std::fs::metadata(&wal).unwrap().len() > 0, "the tag is only in the log");
    // Copy what a second reader would find while the first still holds it.
    let frozen = tempfile::tempdir().unwrap();
    copy_with_times(rig.root(), frozen.path());
    drop(conn);
    let (live_bytes, wal_bytes) = (std::fs::read(frozen.path().join(CATALOG)).unwrap(), std::fs::read(frozen.path().join("PIONEER/rekordbox/exportLibrary.db-wal")).unwrap());
    let stick = Rig::new();
    std::fs::write(stick.root().join(CATALOG), live_bytes).unwrap();
    std::fs::write(stick.root().join("PIONEER/rekordbox/exportLibrary.db-wal"), wal_bytes).unwrap();
    let before = tree_of(stick.root());
    match stick.gate() {
        Err(rbl_export::ExportError::Conflict(message)) => assert!(message.contains("110 UTF-16 units"), "{message}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(tree_of(stick.root()), before);
}

/// Creating a library on a stick recovers first too, so it takes the same gate.
#[test]
fn creating_a_library_refuses_a_journal_that_would_publish_an_overlong_tag() {
    let rig = Rig::new();
    rig.journal(&[(CATALOG, &rig.bad)], &[], &[]);
    let before = tree_of(rig.root());
    match rbl_export::create_library(rig.root(), None, &rig.mine, None) {
        Err(rbl_export::ExportError::Conflict(message)) => assert!(message.contains("My Tag") && message.contains("interrupted sync"), "{message}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(tree_of(rig.root()), before);
}

/// The export stopped after writing its journal and before publishing any
/// of it, while the publication still awaited its own verification. rekordbox
/// 7.3 then opened the stick and rewrote its catalogs [OBS phase 15 case U4,
/// RBXTEST force-unmounted at the journal]. Every later sync failed with
/// `DeviceChanged` on `export.pdb` and the stick stayed busy.
#[test]
fn a_stick_rekordbox_wrote_to_before_an_interrupted_sync_was_verified_syncs_again() {
    let stick = common::stick();
    let root = stick.path();
    let src = tempfile::tempdir().unwrap();
    let tracks = tracks(src.path());
    sync(root, &tracks).unwrap();
    let read = |p: &str| std::fs::read(root.join(p)).unwrap();
    let manifest = "PIONEER/rbxport/manifest.json";
    let pdb = "PIONEER/rekordbox/export.pdb";
    let db = "PIONEER/rekordbox/exportLibrary.db";
    let manifest_before = read(manifest);

    journal(
        root,
        serde_json::json!([
            {"path": manifest, "present": true, "had_target": true, "exact": true},
            {"path": pdb, "present": true, "had_target": true, "exact": true},
            {"path": db, "present": true, "had_target": true, "exact": true},
        ]),
        &[(manifest, b"{\"the\": \"new manifest\"}"), (pdb, b"the new export.pdb"), (db, b"the new database")],
        &[],
    );
    std::fs::write(root.join(".rbxport-publication/.verification-required"), b"1").unwrap();
    rewrite_later(&root.join(pdb));
    rewrite_later(&root.join(db));
    let (pdb_rewritten, db_rewritten) = (read(pdb), read(db));
    assert!(rbl_export::recovery_pending(root));

    rbl_export::recover(root).unwrap();

    assert!(!rbl_export::recovery_pending(root), "the journal is settled");
    assert_eq!(read(pdb), pdb_rewritten, "rekordbox's catalogs are left as they are");
    assert_eq!(read(db), db_rewritten);
    assert_eq!(read(manifest), manifest_before, "the unpublished manifest stays as before");
    assert_eq!(recovered(root).len(), 1);

    let again = sync(root, &tracks).unwrap();
    assert_eq!(again.tracks, 3);
    let check = verify(root).unwrap();
    assert!(check.is_ok(), "{:?} {:?}", check.missing_audio, check.errors);
}
