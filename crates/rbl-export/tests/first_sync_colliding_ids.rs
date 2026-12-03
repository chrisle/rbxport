//! #1214: a USB whose `export.pdb` and `exportLibrary.db` number two unrelated
//! recordings with the same ID, while an owner record (masterDbId,
//! masterContentId) is incomplete. The real first sync runs against both
//! on-disk catalogs, then a repeat sync and a sync after one catalog is
//! renumbered. Nothing the stick holds may be lost or moved to another track.
#![allow(
    clippy::pedantic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic
)]

mod common;

use rbl_anlz::cues::ExportCue;
use rbl_export::snapshot::Snapshot;
use rbl_export::{
    export_with_options, ExportOptions, Manifest, SourcePlaylist, SourceTrack, SyncSource,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const DB_ID: u64 = 42;
const PAGE: usize = 4096;

fn sync() -> SyncSource {
    SyncSource {
        db_id: DB_ID,
        ..Default::default()
    }
}

fn source(dir: &Path, id: u64, file: &str, title: &str, artist: &str) -> SourceTrack {
    let path = dir.join(file);
    std::fs::write(&path, format!("audio of {title}").repeat(64)).unwrap();
    SourceTrack {
        id,
        source_path: path,
        title: title.into(),
        artist: artist.into(),
        bpm_x100: 12_800,
        duration_sec: 200,
        date_added: "2026-09-06".into(),
        cues: Some(vec![ExportCue {
            kind: 1,
            time_ms: 1000,
            color_code: 46,
            comment: format!("{title} drop"),
            ..Default::default()
        }]),
        analysis: vec![(
            "DAT".into(),
            rbl_anlz::AnlzBuilder::new()
                .path(&format!("/{file}"))
                .finish(),
        )],
        ..Default::default()
    }
}

fn export_one(
    dest: &Path,
    src: &Path,
    id: u64,
    file: &str,
    title: &str,
    artist: &str,
    playlist: &str,
) {
    let tracks = [source(src, id, file, title, artist)];
    let playlists = [SourcePlaylist {
        id: 3,
        name: playlist.into(),
        track_indices: vec![0],
        ..Default::default()
    }];
    let sync = sync();
    let options = ExportOptions {
        sync: Some(&sync),
        ..Default::default()
    };
    assert!(
        export_with_options(dest, &tracks, &playlists, &[], &options, &mut |_| {})
            .unwrap()
            .verified
    );
}

fn files(root: &Path, under: &str) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(root: &Path, at: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        let Ok(entries) = std::fs::read_dir(at) else {
            return;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                out.insert(
                    path.strip_prefix(root).unwrap().to_owned(),
                    std::fs::read(&path).unwrap(),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, &root.join(under), &mut out);
    out
}

fn one_db(root: &Path) -> rusqlite::Connection {
    rbl_onelibrary::playlists::open_read_write(&root.join("PIONEER/rekordbox/exportLibrary.db"))
        .unwrap()
}

fn u4(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// Overwrites the master IDs of every track row of `export.pdb` in place.
fn set_legacy_owner(root: &Path, owner: (u32, u32)) {
    let path = root.join("PIONEER/rekordbox/export.pdb");
    let mut file = std::fs::read(&path).unwrap();
    let tables = u4(&file, 8) as usize;
    let entry = (0..tables)
        .map(|i| 28 + i * 16)
        .find(|&at| u4(&file, at) == 0)
        .unwrap();
    let (mut page, last) = (
        u4(&file, entry + 8) as usize,
        u4(&file, entry + 12) as usize,
    );
    loop {
        let base_page = page * PAGE;
        if file[base_page + 0x1b] & 0x40 == 0 {
            let count = (u4(&file, base_page + 0x18) & 0x1fff) as usize;
            for slot in 0..count {
                let base = base_page + PAGE - (slot / 16) * 0x24;
                let offset = u16::from_le_bytes([
                    file[base - 6 - 2 * (slot % 16)],
                    file[base - 5 - 2 * (slot % 16)],
                ]) as usize;
                let row = base_page + 0x28 + offset;
                file[row + 0x14..row + 0x18].copy_from_slice(&owner.1.to_le_bytes());
                file[row + 0x18..row + 0x1c].copy_from_slice(&owner.0.to_le_bytes());
            }
        }
        if page == last {
            break;
        }
        page = u4(&file, base_page + 0x0c) as usize;
    }
    std::fs::write(&path, file).unwrap();
}

fn title_of(snapshot: &Snapshot, id: u32) -> String {
    snapshot
        .one
        .as_ref()
        .unwrap()
        .tracks
        .iter()
        .find(|t| t.id == id)
        .unwrap()
        .title
        .clone()
}

/// Playlist name -> the titles it holds, as the merged library has them.
fn playlists(snapshot: &Snapshot) -> BTreeMap<String, Vec<String>> {
    let library = snapshot.one.as_ref().unwrap();
    library
        .playlists
        .iter()
        .map(|p| {
            (
                p.name.clone(),
                p.tracks.iter().map(|id| title_of(snapshot, *id)).collect(),
            )
        })
        .collect()
}

fn histories(snapshot: &Snapshot, legacy: bool) -> Vec<(String, Vec<String>)> {
    let list = if legacy {
        &snapshot.legacy_history
    } else {
        &snapshot.history
    };
    let mut out: Vec<_> = list
        .iter()
        .map(|h| {
            (
                h.name.clone(),
                h.tracks.iter().map(|id| title_of(snapshot, *id)).collect(),
            )
        })
        .collect();
    out.sort();
    out
}

fn cues_by_title(root: &Path) -> BTreeMap<String, Vec<String>> {
    let db = one_db(root);
    let mut stmt = db
        .prepare("SELECT c.title, cue.kind, cue.inUsec, cue.cueComment FROM cue JOIN content c USING(content_id) ORDER BY 1, 2, 3")
        .unwrap();
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for row in stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                format!(
                    "{}:{}:{}",
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, Option<String>>(3)?.unwrap_or_default()
                ),
            ))
        })
        .unwrap()
    {
        let (title, cue) = row.unwrap();
        out.entry(title).or_default().push(cue);
    }
    out
}

/// Two sticks, each exporting one recording as ID 1 in both catalogs, are
/// merged: the first's `export.pdb` with the second's `exportLibrary.db`. One
/// numeric ID then names Alpha in one catalog and Beta in the other, with
/// distinct audio and analysis, a playlist, cues and history on each side.
fn colliding_stick(
    legacy_owner: (u32, u32),
    one_owner: (u32, u32),
) -> (tempfile::TempDir, tempfile::TempDir) {
    let src = tempfile::tempdir().unwrap();
    let (a, b) = (common::stick(), tempfile::tempdir().unwrap());
    export_one(
        a.path(),
        src.path(),
        11,
        "alpha.mp3",
        "Alpha",
        "Artist A",
        "Set A",
    );
    export_one(
        b.path(),
        src.path(),
        12,
        "beta.mp3",
        "Beta",
        "Artist B",
        "Set B",
    );
    for under in ["Contents", "PIONEER/USBANLZ"] {
        for (path, bytes) in files(b.path(), under) {
            let target = a.path().join(&path);
            assert!(!target.exists(), "{} would collide", path.display());
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(target, bytes).unwrap();
        }
    }
    std::fs::copy(
        b.path().join("PIONEER/rekordbox/exportLibrary.db"),
        a.path().join("PIONEER/rekordbox/exportLibrary.db"),
    )
    .unwrap();
    std::fs::remove_file(Manifest::path(a.path())).unwrap();
    set_legacy_owner(a.path(), legacy_owner);
    one_db(a.path())
        .execute(
            "UPDATE content SET masterDbId=?1, masterContentId=?2",
            [i64::from(one_owner.0), i64::from(one_owner.1)],
        )
        .unwrap();

    // History: Alpha on the Device Library side, Beta on the OneLibrary side.
    let db = one_db(a.path());
    db.execute("INSERT INTO history VALUES (7, 1, 'Night', 0, 0)", [])
        .unwrap();
    db.execute(
        "INSERT INTO history_content(history_id,content_id,sequenceNo) VALUES (7,1,1)",
        [],
    )
    .unwrap();
    drop(db);
    let pdb = a.path().join("PIONEER/rekordbox/export.pdb");
    let bytes = std::fs::read(&pdb).unwrap();
    let bytes =
        rbl_pdb::build::replace_table(&bytes, 11, &[rbl_pdb::rows::simple_named_row(7, "Day")])
            .unwrap();
    let mut play = 1_u32.to_le_bytes().to_vec();
    play.extend_from_slice(&7_u32.to_le_bytes());
    play.extend_from_slice(&1_u16.to_le_bytes());
    play.extend_from_slice(&[0, 0]);
    std::fs::write(
        &pdb,
        rbl_pdb::build::replace_table(&bytes, 12, &[play]).unwrap(),
    )
    .unwrap();
    drop(src);
    (a, b)
}

fn library_selection(src: &Path) -> (Vec<SourceTrack>, Vec<SourcePlaylist>) {
    (
        vec![source(src, 13, "zed.mp3", "Zed", "Artist Z")],
        vec![SourcePlaylist {
            id: 9,
            name: "Set Z".into(),
            track_indices: vec![0],
            ..Default::default()
        }],
    )
}

fn run(
    dest: &Path,
    tracks: &[SourceTrack],
    playlists: &[SourcePlaylist],
) -> rbl_export::ExportReport {
    let sync = sync();
    let options = ExportOptions {
        sync: Some(&sync),
        ..Default::default()
    };
    export_with_options(dest, tracks, playlists, &[], &options, &mut |_| {}).unwrap()
}

#[test]
fn first_and_repeat_sync_keep_both_recordings_apart_whatever_the_incomplete_owner() {
    let owners = [
        ((0, 0), (42, 102)),
        ((42, 101), (0, 0)),
        ((42, 0), (42, 102)),
        ((0, 0), (0, 0)),
        ((42, 101), (42, 0)),
    ];
    for (legacy_owner, one_owner) in owners {
        let label = format!("{legacy_owner:?} {one_owner:?}");
        let (stick, _) = colliding_stick(legacy_owner, one_owner);
        let root = stick.path();
        let before = Snapshot::read(root).unwrap();
        assert_eq!(
            title_of(&before, 1),
            "Beta",
            "{label}: the one library holds Beta as 1"
        );
        assert_eq!(
            before.legacy.as_ref().unwrap().tracks[0].title,
            "Alpha",
            "{label}: the device library holds Alpha as 1"
        );
        let (cues_before, protected) = (
            cues_by_title(root),
            (files(root, "Contents"), files(root, "PIONEER/USBANLZ")),
        );

        let src = tempfile::tempdir().unwrap();
        let (tracks, lists) = library_selection(src.path());
        let first = run(root, &tracks, &lists);
        assert!(first.verified, "{label}");

        let after = Snapshot::read(root).unwrap();
        assert_eq!(after.legacy, after.one, "{label}: the two libraries agree");
        let titles: Vec<_> = after
            .one
            .as_ref()
            .unwrap()
            .tracks
            .iter()
            .map(|t| t.title.clone())
            .collect();
        for title in ["Alpha", "Beta", "Zed"] {
            assert_eq!(
                titles.iter().filter(|t| *t == title).count(),
                1,
                "{label}: {title} in {titles:?}"
            );
        }
        let lists_after = playlists(&after);
        assert_eq!(lists_after["Set A"], ["Alpha"], "{label}");
        assert_eq!(lists_after["Set B"], ["Beta"], "{label}");
        assert_eq!(lists_after["Set Z"], ["Zed"], "{label}");
        assert_eq!(
            histories(&after, false),
            [
                ("Day".into(), vec!["Alpha".into()]),
                ("Night".into(), vec!["Beta".into()])
            ],
            "{label}"
        );
        assert_eq!(histories(&after, true), histories(&after, false), "{label}");
        let cues_after = cues_by_title(root);
        // Beta's cues live in the OneLibrary catalog and must survive; Alpha's
        // are in its analysis files, compared byte for byte below.
        assert_eq!(
            cues_after["Beta"], cues_before["Beta"],
            "{label}: Beta's cues"
        );
        // The files and analysis the stick held are untouched.
        let (audio, analysis) = (files(root, "Contents"), files(root, "PIONEER/USBANLZ"));
        for (path, bytes) in protected.0.iter().chain(&protected.1) {
            let now = audio
                .get(path)
                .or_else(|| analysis.get(path))
                .unwrap_or_else(|| panic!("{label}: {} lost", path.display()));
            assert_eq!(now, bytes, "{label}: {}", path.display());
        }
        // Each track keeps the identity it was exported under.
        let owner_of = |snapshot: &Snapshot, title: &str| {
            let id = snapshot
                .one
                .as_ref()
                .unwrap()
                .tracks
                .iter()
                .find(|t| t.title == title)
                .unwrap()
                .id;
            snapshot.identity[&id]
        };
        let beta = before.identity[&1];
        let kept = owner_of(&after, "Beta");
        assert!(
            (beta.0 == 0 || beta.0 == kept.0) && (beta.1 == 0 || beta.1 == kept.1),
            "{label}: Beta {beta:?} became {kept:?}"
        );
        assert_eq!(owner_of(&after, "Zed").0, DB_ID, "{label}");

        // A repeat sync changes nothing: the pairing is stable.
        let snapshot_one = after;
        let repeat = run(root, &tracks, &lists);
        assert!(repeat.verified, "{label}");
        assert_eq!(repeat.bytes_copied, 0, "{label}");
        let again = Snapshot::read(root).unwrap();
        assert_eq!(again.legacy, snapshot_one.legacy, "{label}");
        assert_eq!(again.one, snapshot_one.one, "{label}");
        assert_eq!(again.history, snapshot_one.history, "{label}");
        assert_eq!(again.legacy_history, snapshot_one.legacy_history, "{label}");
        assert_eq!(again.identity, snapshot_one.identity, "{label}");
        assert_eq!(playlists(&again), playlists(&snapshot_one), "{label}");
        assert_eq!(cues_by_title(root), cues_after, "{label}");
    }
}

/// The first sync renumbered one recording. A later sync with a different
/// selection keeps those numbers and every association: nothing is renumbered
/// or paired again, and no recording is duplicated.
#[test]
fn a_later_sync_after_the_renumbering_keeps_ids_and_associations() {
    let (stick, _) = colliding_stick((0, 0), (42, 102));
    let root = stick.path();
    let src = tempfile::tempdir().unwrap();
    let (tracks, lists) = library_selection(src.path());
    assert!(run(root, &tracks, &lists).verified);
    let settled = Snapshot::read(root).unwrap();
    let ids = |snapshot: &Snapshot| -> BTreeMap<String, u32> {
        snapshot
            .one
            .as_ref()
            .unwrap()
            .tracks
            .iter()
            .map(|t| (t.title.clone(), t.id))
            .collect()
    };
    let (cues_settled, lists_settled) = (cues_by_title(root), playlists(&settled));
    assert_ne!(ids(&settled)["Alpha"], ids(&settled)["Beta"]);

    let mut tracks = tracks;
    tracks.push(source(src.path(), 14, "yodel.mp3", "Yodel", "Artist Y"));
    let mut lists = lists;
    lists.push(SourcePlaylist {
        id: 10,
        name: "Set Y".into(),
        track_indices: vec![0, 1],
        ..Default::default()
    });
    let later = run(root, &tracks, &lists);
    assert!(later.verified);
    let after = Snapshot::read(root).unwrap();
    assert_eq!(after.legacy, after.one);
    let (before_ids, after_ids) = (ids(&settled), ids(&after));
    for title in ["Alpha", "Beta", "Zed"] {
        assert_eq!(
            after_ids[title], before_ids[title],
            "{title} keeps its number"
        );
    }
    assert_eq!(after_ids.len(), 4);
    let lists_after = playlists(&after);
    for (name, titles) in &lists_settled {
        assert_eq!(&lists_after[name], titles, "{name}");
    }
    assert_eq!(lists_after["Set Y"], ["Zed", "Yodel"]);
    assert_eq!(histories(&after, false), histories(&settled, false));
    assert_eq!(histories(&after, true), histories(&settled, true));
    assert_eq!(cues_by_title(root)["Beta"], cues_settled["Beta"]);
}

/// The same two rows, with the second one's audio path respelled by case,
/// are indistinguishable from one recording: the sync refuses and changes
/// nothing, as it did before #1214.
#[test]
fn identical_rows_respelled_by_case_still_stop_the_first_sync_untouched() {
    let (stick, _) = colliding_stick((0, 0), (42, 102));
    let root = stick.path();
    // Make Beta's row say what Alpha's does, its audio path spelled in upper
    // case and its analysis path its own: the strings differ, nothing else.
    let alpha = Snapshot::read(root).unwrap().legacy.unwrap().tracks[0].clone();
    let db = one_db(root);
    db.execute(
        "UPDATE content SET title=?1, path=?2",
        [alpha.title.clone(), alpha.path.to_uppercase()],
    )
    .unwrap();
    db.execute("UPDATE artist SET name=?1", [alpha.artist.clone()])
        .unwrap();
    drop(db);
    // Alpha's audio is gone from the stick, so no file can say what the
    // respelled name refers to.
    std::fs::remove_file(root.join(alpha.path.trim_start_matches('/'))).unwrap();
    let tree = (files(root, "PIONEER"), files(root, "Contents"));
    let src = tempfile::tempdir().unwrap();
    let (tracks, lists) = library_selection(src.path());
    let sync = sync();
    let options = ExportOptions {
        sync: Some(&sync),
        ..Default::default()
    };
    let result = export_with_options(root, &tracks, &lists, &[], &options, &mut |_| {});
    let message = result
        .expect_err("ambiguous rows must not be separated")
        .to_string();
    assert!(
        message.contains("differ on") || message.contains("different audio"),
        "{message}"
    );
    assert_eq!(
        (files(root, "PIONEER"), files(root, "Contents")),
        tree,
        "the stick is untouched"
    );
}
