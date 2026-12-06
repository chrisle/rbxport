#![allow(clippy::unwrap_used)]
//! Explicit path mappings (issue #1057) reach every reader through the one
//! resolver the index loads with. The rules are process-wide, so this file
//! holds a single test: nothing else in this binary may read them.
use rbl_db::path_map::{self, PathRule, PathRules};
use rbl_db::{fixture, Library, OpenMode};

fn rule(source: &str, target: &str) -> PathRule {
    PathRule { source: source.into(), target: target.into() }
}

#[test]
fn rules_map_what_they_cover_and_leave_the_stored_column_and_the_rest_alone() {
    let root = tempfile::tempdir().unwrap();
    let location = fixture::build(&root.path().join("PIONEER").join("Master"), fixture::Shape::default()).unwrap();
    fixture::point_at_audio(&location, 0, "E:/Music/Techno/a.mp3", 300).unwrap();
    fixture::point_at_audio(&location, 1, "E:/Music/House/b.mp3", 300).unwrap();
    fixture::point_at_audio(&location, 2, "/Users/dj/Music/c.mp3", 300).unwrap();
    let db = Library::open(location, OpenMode::ReadOnly).unwrap();
    let load = || {
        let (index, _) = rbl_index::load(&db).unwrap();
        move |i: usize| {
            let id: u64 = fixture::track_id(i).parse().unwrap();
            let row = index.ids.iter().position(|x| *x == id).unwrap();
            index.folder_path.get(row).to_owned()
        }
    };
    let stored = |i: usize| -> String {
        db.connection().query_row("SELECT FolderPath FROM djmdContent WHERE ID = ?1", [fixture::track_id(i)], |r| r.get(0)).unwrap()
    };

    // Default: no explicit rules, paths exactly as before.
    assert!(path_map::active().is_empty());
    let path_of = load();
    assert_eq!(path_of(0), "E:/Music/Techno/a.mp3");
    assert_eq!(path_of(1), "E:/Music/House/b.mp3");

    path_map::set_active(
        PathRules::new(&[rule("E:/Music", "/mnt/music"), rule("E:/Music/Techno", "/srv/techno")]).unwrap(),
    );
    let path_of = load();
    assert_eq!(path_of(0), "/srv/techno/a.mp3", "the most specific rule wins");
    assert_eq!(path_of(1), "/mnt/music/House/b.mp3");
    assert_eq!(path_of(2), "/Users/dj/Music/c.mp3", "a path no rule covers resolves as before");
    // The Info panel reads through the same resolver.
    assert_eq!(db.track_details(&fixture::track_id(0)).unwrap().unwrap().path, "/srv/techno/a.mp3");
    // Nothing was written.
    assert_eq!(stored(0), "E:/Music/Techno/a.mp3");
    assert_eq!(stored(1), "E:/Music/House/b.mp3");

    // Removing the rules is a return to the stored paths.
    path_map::set_active(PathRules::default());
    assert_eq!(load()(0), "E:/Music/Techno/a.mp3");
}
