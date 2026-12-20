//! Which file each of a cover's four names on the stick gets: `a<id>.jpg` and
//! `b<id>.jpg` hold its small size, `a<id>_m.jpg` and `b<id>_m.jpg` its medium
//! size.
#![allow(clippy::pedantic, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::{Path, PathBuf};

use rbl_export::{ExportOptions, ExportRoot, SourcePlaylist, SourceTrack};

const DB_ID: u64 = 4_242;
const SMALL: &[u8] = b"\xff\xd8small\xff\xd9";
const MEDIUM: &[u8] = b"\xff\xd8medium, a little bigger\xff\xd9";

fn track(dir: &Path, id: u64, artwork: Option<PathBuf>) -> SourceTrack {
    let path = dir.join(format!("source-{id}.mp3"));
    std::fs::write(&path, vec![id as u8; 2048]).unwrap();
    SourceTrack {
        id,
        source_path: path,
        title: format!("Track {id}"),
        artist: "TRIODE".into(),
        bpm_x100: 12_800,
        duration_sec: 300,
        artwork,
        analysis: vec![("DAT".into(), rbl_anlz::AnlzBuilder::new().path("/x.mp3").finish())],
        ..SourceTrack::default()
    }
}

/// Syncs `tracks` with playlist 10 holding the ones at `indices`.
fn sync_to(dest: &Path, tracks: &[SourceTrack], indices: Vec<usize>) -> rbl_export::ExportReport {
    sync_under(dest, None, tracks, indices)
}

/// [`sync_to`], with the root a blank stick is given.
fn sync_under(dest: &Path, root: Option<ExportRoot>, tracks: &[SourceTrack], indices: Vec<usize>) -> rbl_export::ExportReport {
    let playlists = [SourcePlaylist { id: 10, name: "Set".into(), track_indices: indices, ..Default::default() }];
    let sync = rbl_export::SyncSource { db_id: DB_ID, ..Default::default() };
    let options = ExportOptions { root, sync: Some(&sync), ..Default::default() };
    rbl_export::export_with_options(dest, tracks, &playlists, &[], &options, &mut |_| {}).unwrap()
}

/// Writes `files` into `dir` and returns the first, the image a track names.
fn image(dir: &Path, files: &[(&str, &[u8])]) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    for (name, bytes) in files {
        std::fs::write(dir.join(name), bytes).unwrap();
    }
    dir.join(files[0].0)
}

/// A library cover: the `artwork.jpg` a track names, with the small and
/// medium sizes rekordbox keeps beside it.
fn library_cover(src: &Path) -> PathBuf {
    image(
        &src.join("share/PIONEER/Artwork/abc/def"),
        &[("artwork.jpg", b"\xff\xd8large\xff\xd9"), ("artwork_s.jpg", SMALL), ("artwork_m.jpg", MEDIUM)],
    )
}

/// The bytes cover `id`'s four names hold on the stick, escaped to read in a
/// failed assertion; empty for a missing file.
fn names(dest: &Path, id: u32) -> Vec<(String, String)> {
    names_under(dest, "PIONEER", id)
}

/// [`names`] under the root `root`.
fn names_under(dest: &Path, root: &str, id: u32) -> Vec<(String, String)> {
    let folder = dest.join(format!("{root}/Artwork/{:05}", id / 20 + 1));
    ["a", "b"]
        .iter()
        .flat_map(|letter| [format!("{letter}{id}.jpg"), format!("{letter}{id}_m.jpg")])
        .map(|name| {
            let bytes = std::fs::read(folder.join(&name)).unwrap_or_default();
            (name, bytes.escape_ascii().to_string())
        })
        .collect()
}

/// Cover `id` with `small` under its two small names and `medium` under its
/// two medium names.
fn sized(id: u32, small: &[u8], medium: &[u8]) -> Vec<(String, String)> {
    ["a", "b"]
        .iter()
        .flat_map(|letter| [(format!("{letter}{id}.jpg"), small), (format!("{letter}{id}_m.jpg"), medium)])
        .map(|(name, bytes)| (name, bytes.escape_ascii().to_string()))
        .collect()
}

/// The cover id `export.pdb` and `exportLibrary.db` each link `title` to.
fn cover_ids(dest: &Path, title: &str) -> (u32, u32) {
    let root = rbl_export::export_root_name(dest).unwrap();
    let databases = dest.join(root).join("rekordbox");
    let bytes = std::fs::read(databases.join("export.pdb")).unwrap();
    let pdb = rbl_pdb::Pdb::parse(&bytes).unwrap();
    let rows = pdb.track_rows(pdb.table(rbl_pdb::PageType::Tracks).unwrap());
    let legacy = rows.into_iter().find(|t| t.title == title).unwrap().artwork_id;
    let one = rbl_onelibrary::ExportLibrary::open_read_only(&databases.join("exportLibrary.db")).unwrap();
    let image = one.connection().query_row("SELECT image_id FROM content WHERE title = ?1", [title], |r| r.get(0));
    (legacy, image.unwrap())
}

/// A library cover takes the `artwork_s.jpg` and `artwork_m.jpg` beside the
/// `artwork.jpg` a track names. A cover added by hand has no sizes, so all
/// four names get the image itself, even when a file named like a medium
/// size sits beside it.
#[test]
fn library_and_hand_added_covers_keep_their_sizes() {
    let (src, dest) = (tempfile::tempdir().unwrap(), common::stick());
    let by_hand: &[u8] = b"\xff\xd8added by hand\xff\xd9";
    let stick_like: &[u8] = b"\xff\xd8named like a stick's cover\xff\xd9";
    let covers = [
        library_cover(src.path()),
        image(&src.path().join("Pictures"), &[("cover.jpg", by_hand), ("cover_m.jpg", MEDIUM)]),
        // A stick's name, but in no stick's cover folder.
        image(&src.path().join("Downloads"), &[("b3.jpg", stick_like), ("b3_m.jpg", MEDIUM)]),
    ];
    let tracks: Vec<_> = covers.into_iter().zip(1..).map(|(cover, id)| track(src.path(), id, Some(cover))).collect();

    let report = sync_to(dest.path(), &tracks, vec![0, 1, 2]);
    assert_eq!(report.artwork_files, 12, "three covers, four names each");
    assert_eq!(names(dest.path(), 1), sized(1, SMALL, MEDIUM));
    assert_eq!(names(dest.path(), 2), sized(2, by_hand, by_hand));
    assert_eq!(names(dest.path(), 3), sized(3, stick_like, stick_like));
}

/// On one stick rekordbox 7.2.14 wrote, `exportLibrary.db` names each cover
/// `b<id>.jpg`, and the stick holds only the `b` files of some covers [OBS
/// 2026-12-19, a file copy of that stick: its first sync from here wrote each
/// missing `a<id>_m.jpg` as a copy of the 80×80 `b<id>.jpg`, though the
/// 240×240 `b<id>_m.jpg` was beside it]. The sync carries the track and
/// writes the cover's missing names from the stick's own files, a medium name
/// from the medium file of the image the track names.
#[test]
fn a_carried_cover_with_only_its_b_files_gets_its_own_medium_size() {
    carried_cover(&["a1.jpg", "a1_m.jpg"], "b1.jpg", MEDIUM);
}

/// The same for a stick that holds only the `a` files of a cover.
#[test]
fn a_carried_cover_with_only_its_a_files_gets_its_own_medium_size() {
    carried_cover(&["b1.jpg", "b1_m.jpg"], "a1.jpg", MEDIUM);
}

/// The same under the `.PIONEER` root rekordbox gives an HFS+ stick: a stick
/// image is known by where it sits under the root, whatever the root's name.
#[test]
fn a_carried_cover_under_the_hidden_root_gets_its_own_medium_size() {
    carried_cover_under(Some(ExportRoot::Hidden), &["a1.jpg", "a1_m.jpg"], "b1.jpg", MEDIUM);
}

/// With no medium file on the stick, the small picture stands in for the
/// medium size, as it always has.
#[test]
fn a_carried_cover_without_a_medium_file_gets_its_small_size_twice() {
    carried_cover(&["a1.jpg", "a1_m.jpg", "b1_m.jpg"], "b1.jpg", SMALL);
}

/// The medium file of the other letter is not taken for the cover's own: on
/// such a stick the `a` and `b` files of one number can be two pictures. The
/// stick holds `b1.jpg` alone of the cover, and an `a1_m.jpg` of another
/// picture: the small picture stands in for `b1_m.jpg`. `a1_m.jpg` is not
/// looked at here: a name already on the stick is never written again, so it
/// stays the other picture, which is wrong for this cover and not what this
/// test is about. The test does pin that the cover keeps number 1: only the
/// two missing names are written, under that number.
#[test]
fn a_carried_cover_does_not_take_the_other_letters_medium_file() {
    let other: &[u8] = b"\xff\xd8another cover, medium\xff\xd9";
    let (_src, dest, tracks) = carried_stick(&["a1.jpg", "b1_m.jpg"], "b1.jpg");
    std::fs::write(dest.path().join("PIONEER/Artwork/00001/a1_m.jpg"), other).unwrap();
    let report = sync_to(dest.path(), &tracks[..1], vec![0]);
    assert_eq!(report.artwork_files, 2, "only the missing names are written");
    let mut expected = sized(1, SMALL, SMALL);
    expected.remove(1);
    let mut after = names(dest.path(), 1);
    after.remove(1);
    assert_eq!(after, expected);
}

/// A medium file that is a link is not taken, even one to a file on the
/// stick: here `b1_m.jpg` leads to another cover's medium file. The small
/// picture stands in for the medium size.
#[cfg(unix)]
#[test]
fn a_carried_cover_whose_medium_file_is_a_link_gets_its_small_size_twice() {
    let other: &[u8] = b"\xff\xd8another cover, medium\xff\xd9";
    let (_src, dest, tracks) = carried_stick(&["a1.jpg", "a1_m.jpg"], "b1.jpg");
    let folder = dest.path().join("PIONEER/Artwork/00001");
    std::fs::write(folder.join("b9_m.jpg"), other).unwrap();
    std::fs::remove_file(folder.join("b1_m.jpg")).unwrap();
    std::os::unix::fs::symlink(folder.join("b9_m.jpg"), folder.join("b1_m.jpg")).unwrap();
    let report = sync_to(dest.path(), &tracks[..1], vec![0]);
    assert_eq!(report.artwork_files, 2, "only the missing names are written");
    assert_eq!(std::fs::read(folder.join("a1_m.jpg")).unwrap(), SMALL);
}

/// A medium file that does not open is not taken: the sync never needed it
/// before, so it goes on, and the small picture stands in for the medium
/// size, as it always has. Needs a user the file's mode refuses (not root).
#[cfg(unix)]
#[test]
fn a_carried_cover_whose_medium_file_does_not_open_gets_its_small_size_twice() {
    use std::os::unix::fs::PermissionsExt;
    let (_src, dest, tracks) = carried_stick(&["a1.jpg", "a1_m.jpg"], "b1.jpg");
    let medium = dest.path().join("PIONEER/Artwork/00001/b1_m.jpg");
    std::fs::set_permissions(&medium, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::File::open(&medium).is_ok() {
        return; // running as root, where nothing is refused
    }
    let report = sync_to(dest.path(), &tracks[..1], vec![0]);
    std::fs::set_permissions(&medium, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(report.artwork_files, 2, "only the missing names are written");
    let mut expected = sized(1, SMALL, MEDIUM);
    expected[1] = sized(1, SMALL, SMALL)[1].clone();
    assert_eq!(names(dest.path(), 1), expected);
}

/// A stick rbxport wrote, edited toward the shape of a stick rekordbox
/// wrote: its cover 1 is track 2's, the cover's files `removed` are gone,
/// `exportLibrary.db` names its file `named`, and rbxport's record of the
/// sync is removed. export.pdb's own cover rows are not edited. With the
/// source folder and the two tracks.
fn carried_stick(removed: &[&str], named: &str) -> (tempfile::TempDir, tempfile::TempDir, [SourceTrack; 2]) {
    carried_stick_under(None, removed, named)
}

/// [`carried_stick`], first synced with the root `root`.
fn carried_stick_under(
    root: Option<ExportRoot>,
    removed: &[&str],
    named: &str,
) -> (tempfile::TempDir, tempfile::TempDir, [SourceTrack; 2]) {
    let (src, dest) = (tempfile::tempdir().unwrap(), common::stick());
    let tracks = [track(src.path(), 1, None), track(src.path(), 2, Some(library_cover(src.path())))];
    sync_under(dest.path(), root, &tracks, vec![0, 1]);
    let name = rbl_export::export_root_name(dest.path()).unwrap();
    assert_eq!(name, if root.is_some() { ".PIONEER" } else { "PIONEER" });
    std::fs::remove_file(rbl_export::Manifest::path(dest.path())).unwrap();
    assert_eq!(names_under(dest.path(), name, 1), sized(1, SMALL, MEDIUM));
    for file in removed {
        std::fs::remove_file(dest.path().join(name).join("Artwork/00001").join(file)).unwrap();
    }
    let catalog = dest.path().join(name).join("rekordbox/exportLibrary.db");
    let one = rbl_onelibrary::playlists::open_read_write(&catalog).unwrap();
    one.execute("UPDATE image SET path = ?1", [format!("/{name}/Artwork/00001/{named}")]).unwrap();
    drop(one);
    (src, dest, tracks)
}

/// On [`carried_stick`], the first sync carries track 2 and writes only the
/// cover's missing names; the medium ones then hold `medium`.
fn carried_cover(removed: &[&str], named: &str, medium: &[u8]) {
    carried_cover_under(None, removed, named, medium);
}

/// [`carried_cover`] on a stick first synced with the root `root`.
fn carried_cover_under(root: Option<ExportRoot>, removed: &[&str], named: &str, medium: &[u8]) {
    let (_src, dest, tracks) = carried_stick_under(root, removed, named);
    let name = rbl_export::export_root_name(dest.path()).unwrap();

    // Track 2 is not selected: the stick keeps it, and its cover.
    let report = sync_to(dest.path(), &tracks[..1], vec![0]);
    assert_eq!(report.tracks, 2);
    assert_eq!(report.artwork_files, removed.len(), "only the missing names are written");
    assert_eq!(names_under(dest.path(), name, 1), sized(1, SMALL, medium));
    assert_eq!(cover_ids(dest.path(), "Track 2"), (1, 1), "the cover keeps its id");

    let again = sync_to(dest.path(), &tracks[..1], vec![0]);
    assert_eq!(again.artwork_files, 0);
    assert_eq!(names_under(dest.path(), name, 1), sized(1, SMALL, medium));
}
