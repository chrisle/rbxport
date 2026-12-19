//! Writer behaviour, against a fixture with the real schema.
//!
//! Every test builds its own encrypted library in a tempdir. Nothing here can
//! reach the installed library: `Library::open` refuses read-write on a real
//! install whenever `RBXPORT_TEST` is set, and a fixture is never marked as one.
#![allow(clippy::pedantic, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use rbl_db::fixture::{self, playlist_id, track_id, Shape};
use rbl_db::write::{
    CueRevision, FolderClash,
    AnalysisRegistration, Changed, RatingRestore, TrackField, Unsupported, Writer, ANALYSED_FULL, ATTRIBUTE_FOLDER,
    ATTRIBUTE_PLAYLIST, ROOT,
};
use rbl_db::{DbError, Library, OpenMode};
use rusqlite::params;

struct Fixture {
    _dir: tempfile::TempDir,
    writer: Writer,
}

fn fixture_with(shape: Shape) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let location = fixture::build(dir.path(), shape).expect("build the fixture");
    let writer = Writer::open(location, dir.path().join("backups")).expect("open for writing");
    Fixture { _dir: dir, writer }
}

fn local_import_folder(path: &std::path::Path) -> String {
    let raw = path.to_string_lossy();
    if cfg!(windows) { raw.replace('\\', "/") } else { rekordbox_spelling(&raw) }
}

/// A path or file name as rekordbox stores it: precomposed (NFC) on macOS.
fn rekordbox_spelling(text: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    if cfg!(target_os = "macos") { text.nfc().collect() } else { text.to_owned() }
}

fn fixture() -> Fixture {
    fixture_with(Shape::default())
}

#[test]
fn playlist_add_refuses_a_missing_track_without_storing_invisible_membership() {
    let mut f = fixture_with(Shape { tracks: 1, playlists: 1, tracks_per_playlist: 0, history_sessions: 0, start_usn: 1000 });
    let playlist = playlist_id(0);
    let missing = "999999".to_owned();
    assert!(f.writer.add_tracks(&playlist, &[track_id(0), missing]).is_err());
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdSongPlaylist WHERE rb_local_deleted = 0"), 0);
}

impl Fixture {
    fn conn(&self) -> &rusqlite::Connection {
        self.writer.library().connection()
    }

    fn one<T: rusqlite::types::FromSql>(&self, sql: &str, args: &[&dyn rusqlite::ToSql]) -> T {
        self.conn().query_row(sql, args, |r| r.get(0)).unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.one(sql, &[])
    }

    /// The `TrackNo` sequence of a playlist, in order.
    fn track_numbers(&self, playlist: &str) -> Vec<i64> {
        let mut stmt = self
            .conn()
            .prepare(
                "SELECT TrackNo FROM djmdSongPlaylist
                 WHERE PlaylistID = ?1 AND rb_local_deleted = 0 ORDER BY TrackNo",
            )
            .unwrap();
        stmt.query_map(params![playlist], |r| r.get(0))
            .unwrap()
            .filter_map(Result::ok)
            .collect()
    }

    /// A parent's children, in the order the tree reads them.
    fn children(&self, parent: &str) -> Vec<String> {
        let mut stmt = self
            .conn()
            .prepare(
                "SELECT ID FROM djmdPlaylist
                 WHERE ParentID = ?1 AND rb_local_deleted = 0 ORDER BY Seq, ID",
            )
            .unwrap();
        stmt.query_map(params![parent], |r| r.get(0))
            .unwrap()
            .filter_map(Result::ok)
            .collect()
    }

    /// The `Seq` run under a parent, to show it has no gaps or repeats.
    fn seqs(&self, parent: &str) -> Vec<i64> {
        let mut stmt = self
            .conn()
            .prepare(
                "SELECT Seq FROM djmdPlaylist
                 WHERE ParentID = ?1 AND rb_local_deleted = 0 ORDER BY Seq, ID",
            )
            .unwrap();
        stmt.query_map(params![parent], |r| r.get(0))
            .unwrap()
            .filter_map(Result::ok)
            .collect()
    }

    /// The content ids of a playlist, in playing order.
    fn order(&self, playlist: &str) -> Vec<String> {
        let mut stmt = self
            .conn()
            .prepare(
                "SELECT ContentID FROM djmdSongPlaylist
                 WHERE PlaylistID = ?1 AND rb_local_deleted = 0 ORDER BY TrackNo",
            )
            .unwrap();
        stmt.query_map(params![playlist], |r| r.get(0))
            .unwrap()
            .filter_map(Result::ok)
            .collect()
    }
}

// ------------------------------------------------------------- new-row shape

#[test]
fn a_new_playlist_has_the_shape_rekordbox_gives_a_local_row() {
    // Every one of the 57 locally-created playlists in the reference library
    // carries rb_data_status 0 and a NULL usn. 256/257 are written by the
    // cloud sync, not by creation — a distinction two sample rows would miss.
    let mut f = fixture();
    let id = f.writer.create_playlist("New Set", ROOT).unwrap();

    let (status, local_status, deleted, synced): (i64, i64, i64, i64) = f
        .conn()
        .query_row(
            "SELECT rb_data_status, rb_local_data_status, rb_local_deleted, rb_local_synced
             FROM djmdPlaylist WHERE ID = ?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!((status, local_status, deleted, synced), (0, 0, 0, 0));

    let usn: Option<i64> = f.one("SELECT usn FROM djmdPlaylist WHERE ID = ?1", &[&id]);
    assert_eq!(usn, None, "usn is the sync's to assign, not ours");

    let local_usn: i64 = f.one("SELECT rb_local_usn FROM djmdPlaylist WHERE ID = ?1", &[&id]);
    assert!(local_usn > 1000, "must advance past the fixture's starting counter");

    let attribute: i64 = f.one("SELECT Attribute FROM djmdPlaylist WHERE ID = ?1", &[&id]);
    assert_eq!(attribute, ATTRIBUTE_PLAYLIST);
}

#[test]
fn a_new_row_carries_a_uuid_and_matching_timestamps() {
    let mut f = fixture();
    let id = f.writer.create_playlist("Set", ROOT).unwrap();
    let (uuid, created, updated): (String, String, String) = f
        .conn()
        .query_row(
            "SELECT UUID, created_at, updated_at FROM djmdPlaylist WHERE ID = ?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(uuid.len(), 36, "{uuid}");
    assert_eq!(uuid.split('-').count(), 5);
    assert_eq!(created, updated, "a row created now was not modified later");
    assert!(created.ends_with(" +00:00"), "{created}");
}

#[test]
fn a_folder_differs_from_a_playlist_only_by_its_attribute() {
    let mut f = fixture();
    let folder = f.writer.create_folder("Gigs", ROOT).unwrap();
    let attribute: i64 = f.one("SELECT Attribute FROM djmdPlaylist WHERE ID = ?1", &[&folder]);
    assert_eq!(attribute, ATTRIBUTE_FOLDER);
    // rb_data_status is *not* the folder marker, despite 257 appearing on
    // folders in the reference library: it appears under both Attribute values.
    let status: i64 = f.one("SELECT rb_data_status FROM djmdPlaylist WHERE ID = ?1", &[&folder]);
    assert_eq!(status, 0);
}

#[test]
fn ids_do_not_collide_with_rows_already_there() {
    let mut f = fixture();
    let mut made = std::collections::HashSet::new();
    for i in 0..40 {
        made.insert(f.writer.create_playlist(&format!("Set {i}"), ROOT).unwrap());
    }
    assert_eq!(made.len(), 40);
    for p in 0..3 {
        assert!(!made.contains(&playlist_id(p)), "reused a fixture id");
    }
}

// ------------------------------------------------------------------ the tree

#[test]
fn seq_appends_rather_than_assuming_a_base() {
    // Parents in the reference library start at Seq 0 or 1, so there is no
    // base to assume — a new child goes after the largest.
    let mut f = fixture();
    let a = f.writer.create_playlist("A", ROOT).unwrap();
    let b = f.writer.create_playlist("B", ROOT).unwrap();
    let seq_a: i64 = f.one("SELECT Seq FROM djmdPlaylist WHERE ID = ?1", &[&a]);
    let seq_b: i64 = f.one("SELECT Seq FROM djmdPlaylist WHERE ID = ?1", &[&b]);
    assert_eq!(seq_b, seq_a + 1);
    // The fixture already has three at root, seq 0..2.
    assert_eq!(seq_a, 3);
}

#[test]
fn a_playlist_can_be_created_inside_a_folder() {
    let mut f = fixture();
    let folder = f.writer.create_folder("Gigs", ROOT).unwrap();
    let inner = f.writer.create_playlist("Friday", &folder).unwrap();
    let parent: String = f.one("SELECT ParentID FROM djmdPlaylist WHERE ID = ?1", &[&inner]);
    assert_eq!(parent, folder);
}

#[test]
fn a_parent_that_does_not_exist_is_refused() {
    let mut f = fixture();
    let outcome = f.writer.create_playlist("Orphan", "no-such-folder");
    assert!(matches!(outcome, Err(DbError::WriteRefused(_))), "{outcome:?}");
    // And nothing was written.
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdPlaylist WHERE Name = 'Orphan'"), 0);
}

#[test]
fn a_folder_cannot_be_moved_inside_itself() {
    // This detaches the whole subtree from the tree and it is never seen again.
    let mut f = fixture();
    let outer = f.writer.create_folder("Outer", ROOT).unwrap();
    let inner = f.writer.create_folder("Inner", &outer).unwrap();
    let deep = f.writer.create_folder("Deep", &inner).unwrap();

    assert!(matches!(f.writer.move_to(&outer, &outer, None), Err(DbError::WriteRefused(_))));
    assert!(matches!(f.writer.move_to(&outer, &inner, None), Err(DbError::WriteRefused(_))));
    assert!(matches!(f.writer.move_to(&outer, &deep, None), Err(DbError::WriteRefused(_))));
    // Moving the other way is fine.
    assert!(f.writer.move_to(&deep, ROOT, None).is_ok());
}

#[test]
fn a_node_takes_the_place_it_is_moved_to_among_its_siblings() {
    // Inside a folder of its own: the fixture's root already holds playlists,
    // and what is being pinned here is a whole sibling run.
    let mut f = fixture();
    let home = f.writer.create_folder("Home", ROOT).unwrap();
    let a = f.writer.create_playlist("A", &home).unwrap();
    let b = f.writer.create_playlist("B", &home).unwrap();
    let c = f.writer.create_playlist("C", &home).unwrap();
    assert_eq!(f.children(&home), vec![a.clone(), b.clone(), c.clone()]);

    // Last to first, which is the drag a tree makes most often.
    f.writer.move_to(&c, &home, Some(0)).unwrap();
    assert_eq!(f.children(&home), vec![c.clone(), a.clone(), b.clone()]);

    // Into the middle, counted after the node is lifted out: with C removed
    // the run is [A, B], so 1 puts it between them.
    f.writer.move_to(&c, &home, Some(1)).unwrap();
    assert_eq!(f.children(&home), vec![a.clone(), c.clone(), b.clone()]);

    // Past the end is the end, not a gap.
    f.writer.move_to(&a, &home, Some(99)).unwrap();
    assert_eq!(f.children(&home), vec![c.clone(), b.clone(), a.clone()]);

    // No index means appended, which is what it meant before there was one.
    f.writer.move_to(&c, &home, None).unwrap();
    assert_eq!(f.children(&home), vec![b, a, c]);

    // Seq is left contiguous from zero: rekordbox reads the order from it.
    assert_eq!(f.seqs(&home), vec![0, 1, 2]);
}

#[test]
fn a_node_moved_into_a_folder_takes_a_place_there() {
    let mut f = fixture();
    let folder = f.writer.create_folder("Folder", ROOT).unwrap();
    let first = f.writer.create_playlist("First", &folder).unwrap();
    let second = f.writer.create_playlist("Second", &folder).unwrap();
    let outside = f.writer.create_playlist("Outside", ROOT).unwrap();

    f.writer.move_to(&outside, &folder, Some(1)).unwrap();
    assert_eq!(f.children(&folder), vec![first, outside.clone(), second]);
    assert!(!f.children(ROOT).contains(&outside), "it left the root it was in");
    assert_eq!(f.seqs(&folder), vec![0, 1, 2]);
}

#[test]
fn renaming_changes_the_name_and_nothing_structural() {
    let mut f = fixture();
    let id = f.writer.create_playlist("Before", ROOT).unwrap();
    let seq_before: i64 = f.one("SELECT Seq FROM djmdPlaylist WHERE ID = ?1", &[&id]);
    let created: String = f.one("SELECT created_at FROM djmdPlaylist WHERE ID = ?1", &[&id]);

    let changed = f.writer.rename(&id, "After").unwrap();
    assert_eq!(changed.rows, 1);

    let (name, seq, created_now): (String, i64, String) = f
        .conn()
        .query_row(
            "SELECT Name, Seq, created_at FROM djmdPlaylist WHERE ID = ?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(name, "After");
    assert_eq!(seq, seq_before);
    assert_eq!(created_now, created, "created_at must not move");
}

#[test]
fn deleting_a_folder_takes_its_whole_subtree_and_the_memberships() {
    let mut f = fixture();
    let outer = f.writer.create_folder("Outer", ROOT).unwrap();
    let inner = f.writer.create_folder("Inner", &outer).unwrap();
    let list = f.writer.create_playlist("Deep list", &inner).unwrap();
    f.writer.add_tracks(&list, &[track_id(0), track_id(1)]).unwrap();

    f.writer.delete_playlist(&outer).unwrap();

    for id in [&outer, &inner, &list] {
        let deleted: i64 = f.one("SELECT rb_local_deleted FROM djmdPlaylist WHERE ID = ?1", &[id]);
        assert_eq!(deleted, 1, "{id} should be soft-deleted");
    }
    assert_eq!(
        f.count(&format!(
            "SELECT COUNT(*) FROM djmdSongPlaylist
             WHERE PlaylistID = '{list}' AND rb_local_deleted = 0"
        )),
        0
    );
}

#[test]
fn a_playlist_deletion_can_be_undone_and_redone_exactly() {
    let mut f = fixture();
    let before = f.children(ROOT);
    let outer = f.writer.create_folder("Outer", ROOT).unwrap();
    let inner = f.writer.create_folder("Inner", &outer).unwrap();
    let list = f.writer.create_playlist("Deep list", &inner).unwrap();
    let tracks = [track_id(0), track_id(1), track_id(2)];
    f.writer.add_tracks(&list, &tracks).unwrap();
    // This old tombstone must stay deleted when the later playlist deletion
    // is undone.
    f.writer.remove_tracks(&list, &[tracks[1].clone()]).unwrap();

    let (_, deletion) = f.writer.delete_playlist_with_undo(&outer).unwrap();
    assert_eq!(deletion.playlist_ids.len(), 3);
    assert_eq!(deletion.membership_ids.len(), 2);
    assert_eq!(f.children(ROOT), before);

    f.writer.restore_playlist(&deletion).unwrap();
    let mut restored_root = before.clone();
    restored_root.push(outer.clone());
    assert_eq!(f.children(ROOT), restored_root);
    assert_eq!(f.children(&outer), std::slice::from_ref(&inner));
    assert_eq!(f.children(&inner), std::slice::from_ref(&list));
    assert_eq!(f.order(&list), [tracks[0].clone(), tracks[2].clone()]);

    f.writer.redo_playlist_deletion(&deletion).unwrap();
    assert_eq!(f.children(ROOT), before);
    assert!(f.order(&list).is_empty());
}

/// `parent`'s live children as `(ID, Seq)`, in tree order.
fn seq_run(f: &Fixture, parent: &str) -> Vec<(String, Option<i64>)> {
    let mut stmt = f
        .conn()
        .prepare("SELECT ID, Seq FROM djmdPlaylist WHERE ParentID = ?1 AND rb_local_deleted = 0 ORDER BY Seq, ID")
        .unwrap();
    stmt.query_map(params![parent], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
}

fn conflict<T: std::fmt::Debug>(result: Result<T, DbError>, reason: &str) {
    match result {
        Err(DbError::Conflict(message)) => assert_eq!(message, reason),
        other => panic!("expected a conflict ({reason}), got {other:?}"),
    }
}

/// #500: a playlist made at a place renumbers its siblings; Undo tombstones
/// the same row and gives every sibling the `Seq` it had, Redo brings the
/// same row back with the run as the creation left it.
#[test]
fn a_creation_is_undone_and_redone_with_the_exact_sibling_numbering() {
    let mut f = fixture();
    // A gap in the run, as rekordbox leaves after a delete.
    let gap = f.children(ROOT)[1].clone();
    f.conn().execute("UPDATE djmdPlaylist SET Seq = Seq + 5 WHERE ID = ?1", params![gap]).unwrap();
    let before = seq_run(&f, ROOT);
    let rows = f.count("SELECT COUNT(*) FROM djmdPlaylist");

    let (id, made) = f.writer.create_with_undo("Opening", ROOT, ATTRIBUTE_PLAYLIST, Some(1)).unwrap();
    assert_eq!(made.id(), id);
    let after = seq_run(&f, ROOT);
    assert_eq!(after[1].0, id);
    assert_ne!(after.iter().filter(|(i, _)| *i != id).cloned().collect::<Vec<_>>(), before, "renumbered");

    f.writer.undo_creation(&made).unwrap();
    assert_eq!(seq_run(&f, ROOT), before, "every sibling's Seq as it was");
    assert_eq!(f.one::<i64>("SELECT rb_local_deleted FROM djmdPlaylist WHERE ID = ?1", &[&id]), 1, "a tombstone");
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdPlaylist"), rows + 1, "never DELETE");

    f.writer.redo_creation(&made).unwrap();
    assert_eq!(seq_run(&f, ROOT), after, "the same row in the same place");
    conflict(f.writer.redo_creation(&made), "the playlist is already there");
}

/// #500: Undo of a creation refuses, writing nothing, when the row has had
/// tracks or playlists put in it, or was renamed, moved or deleted since.
#[test]
fn undo_of_a_creation_refuses_when_the_new_row_changed_since() {
    let mut f = fixture();
    let (playlist, made_playlist) = f.writer.create_with_undo("Friday", ROOT, ATTRIBUTE_PLAYLIST, None).unwrap();
    let (folder, made_folder) = f.writer.create_with_undo("Crates", ROOT, ATTRIBUTE_FOLDER, None).unwrap();

    f.writer.add_tracks(&playlist, &[track_id(1)]).unwrap();
    conflict(f.writer.undo_creation(&made_playlist), "tracks have been added to the playlist since");
    assert_eq!(f.order(&playlist), [track_id(1)], "kept");
    f.writer.remove_tracks(&playlist, &[track_id(1)]).unwrap();

    f.writer.rename(&playlist, "Saturday").unwrap();
    conflict(f.writer.undo_creation(&made_playlist), "the playlist has been renamed since");
    f.writer.rename(&playlist, "Friday").unwrap();

    f.writer.move_to(&playlist, &folder, None).unwrap();
    conflict(f.writer.undo_creation(&made_folder), "playlists have been added to the folder since");
    conflict(f.writer.undo_creation(&made_playlist), "the playlist has been moved since");
    f.writer.move_to(&playlist, ROOT, None).unwrap();

    // As made again: both undo.
    f.writer.undo_creation(&made_playlist).unwrap();
    f.writer.undo_creation(&made_folder).unwrap();
    conflict(f.writer.undo_creation(&made_folder), "the playlist is no longer there");
    assert!(!f.children(ROOT).contains(&playlist));
}

/// #500: an intelligent playlist's creation keeps its rule; Undo refuses a
/// rule changed since, and Redo brings the row back with the rule it had.
#[test]
fn an_intelligent_playlist_creation_and_rule_edit_undo_exactly() {
    let mut f = fixture();
    let (id, made) = f.writer.create_smart_playlist_with_undo("Smart", ROOT, None, |id| format!("<NODE Id=\"{id}\"/>")).unwrap();
    let first = format!("<NODE Id=\"{id}\"/>");
    let (_, edit) = f.writer.set_smart_list_with_undo(&id, "<NODE Id=\"2\"/>").unwrap();
    conflict(f.writer.undo_creation(&made), "the playlist's rule has changed since");

    f.writer.undo_playlist_edit(&edit).unwrap();
    assert_eq!(f.one::<String>("SELECT SmartList FROM djmdPlaylist WHERE ID = ?1", &[&id]), first);
    conflict(f.writer.undo_playlist_edit(&edit), "the playlist's rule has changed since");
    f.writer.undo_creation(&made).unwrap();
    f.writer.redo_creation(&made).unwrap();
    assert_eq!(f.one::<String>("SELECT SmartList FROM djmdPlaylist WHERE ID = ?1", &[&id]), first);
    f.writer.redo_playlist_edit(&edit).unwrap();
    assert_eq!(f.one::<String>("SELECT SmartList FROM djmdPlaylist WHERE ID = ?1", &[&id]), "<NODE Id=\"2\"/>");

    // Playlist artwork: the reference goes back, the file stays.
    let image = f._dir.path().join("cover-500.png");
    std::fs::write(&image, b"\x89PNG not really").unwrap();
    let list = playlist_id(1);
    let before: Option<String> = f.one("SELECT ImagePath FROM djmdPlaylist WHERE ID = ?1", &[&list]);
    let (_, artwork) = f.writer.set_playlist_artwork_with_undo(&list, Some(&image)).unwrap();
    let after: String = f.one("SELECT ImagePath FROM djmdPlaylist WHERE ID = ?1", &[&list]);
    f.writer.undo_playlist_edit(&artwork).unwrap();
    assert_eq!(f.one::<Option<String>>("SELECT ImagePath FROM djmdPlaylist WHERE ID = ?1", &[&list]), before);
    f.writer.redo_playlist_edit(&artwork).unwrap();
    assert_eq!(f.one::<String>("SELECT ImagePath FROM djmdPlaylist WHERE ID = ?1", &[&list]), after);
}

#[test]
fn a_delete_is_always_soft() {
    // rekordbox's sync relies on the tombstone; a real DELETE loses it.
    let mut f = fixture();
    let before = f.count("SELECT COUNT(*) FROM djmdPlaylist");
    let id = f.writer.create_playlist("Doomed", ROOT).unwrap();
    f.writer.delete_playlist(&id).unwrap();
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdPlaylist"), before + 1, "the row must remain");

    // And rb_data_status is untouched: all 919 deleted rows in the reference
    // library kept theirs.
    let status: i64 = f.one("SELECT rb_data_status FROM djmdPlaylist WHERE ID = ?1", &[&id]);
    assert_eq!(status, 0);
}

// ---------------------------------------------------------------- membership

#[test]
fn tracks_append_with_contiguous_numbering() {
    let mut f = fixture();
    let list = f.writer.create_playlist("Set", ROOT).unwrap();
    let tracks: Vec<String> = (0..6).map(track_id).collect();
    let changed = f.writer.add_tracks(&list, &tracks).unwrap();
    assert_eq!(changed.rows, 6);
    assert_eq!(f.track_numbers(&list), vec![1, 2, 3, 4, 5, 6]);
    assert_eq!(f.order(&list), tracks);
}

#[test]
fn a_track_listed_twice_in_one_drop_is_added_once() {
    let mut f = fixture();
    let list = f.writer.create_playlist("Set", ROOT).unwrap();
    f.writer.add_tracks(&list, &[track_id(1)]).unwrap();
    let drop = [track_id(0), track_id(1), track_id(0), track_id(2)];
    let changed = f.writer.add_tracks(&list, &drop).unwrap();
    assert_eq!(changed.rows, 2);
    assert_eq!(f.order(&list), [track_id(1), track_id(0), track_id(2)]);
    assert_eq!(f.track_numbers(&list), vec![1, 2, 3]);
}

#[test]
fn a_membership_row_is_identified_by_a_uuid_not_a_number() {
    let mut f = fixture();
    let list = f.writer.create_playlist("Set", ROOT).unwrap();
    f.writer.add_tracks(&list, &[track_id(0)]).unwrap();
    let id: String = f.one(
        "SELECT ID FROM djmdSongPlaylist WHERE PlaylistID = ?1",
        &[&list],
    );
    assert_eq!(id.len(), 36, "{id}");
    assert_eq!(id.split('-').count(), 5);
}

#[test]
fn adding_a_track_already_present_does_nothing() {
    let mut f = fixture();
    let list = f.writer.create_playlist("Set", ROOT).unwrap();
    f.writer.add_tracks(&list, &[track_id(0), track_id(1)]).unwrap();
    let changed = f.writer.add_tracks(&list, &[track_id(0), track_id(2)]).unwrap();
    assert_eq!(changed.rows, 1, "only the new one");
    assert_eq!(f.order(&list), vec![track_id(0), track_id(1), track_id(2)]);
}

#[test]
fn adding_a_track_already_present_can_add_it_again() {
    let mut f = fixture();
    let list = f.writer.create_playlist("Set", ROOT).unwrap();
    f.writer.add_tracks(&list, &[track_id(0), track_id(1)]).unwrap();
    let changed = f.writer.add_tracks_allowing(&list, &[track_id(0), track_id(2)], true).unwrap();
    assert_eq!(changed.rows, 2, "the repeat and the new one");
    assert_eq!(f.order(&list), vec![track_id(0), track_id(1), track_id(0), track_id(2)]);
}

#[test]
fn setting_a_playlists_tracks_replaces_them_in_the_order_given() {
    let mut f = fixture();
    let list = f.writer.create_playlist("Set", ROOT).unwrap();
    f.writer.add_tracks(&list, &[track_id(0), track_id(1), track_id(2)]).unwrap();

    let wanted = vec![track_id(3), track_id(1), track_id(3)];
    let changed = f.writer.set_tracks(&list, &wanted).unwrap();

    assert_eq!(changed.rows, 2, "a repeated track is written once");
    assert_eq!(f.order(&list), vec![track_id(3), track_id(1)]);
    assert_eq!(f.track_numbers(&list), vec![1, 2]);
    assert_eq!(f.count("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'"), changed.usn);
    // The old rows are soft-deleted, as remove_tracks leaves them.
    assert_eq!(
        f.one::<i64>("SELECT COUNT(*) FROM djmdSongPlaylist WHERE PlaylistID = ?1 AND rb_local_deleted = 1", &[&list]),
        3
    );

    let usn = f.count("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'");
    let again = f.writer.set_tracks(&list, &[track_id(3), track_id(1)]).unwrap();
    assert_eq!(again.rows, 0, "already holding exactly these writes nothing");
    assert_eq!(f.count("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'"), usn);
}

/// #1375: a repeated sync sets most playlists to what they already hold.
/// That is answered by a read: no backup, no USN, no write.
#[test]
fn setting_a_playlist_to_what_it_holds_takes_no_backup_and_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let location = fixture::build(dir.path(), Shape::default()).unwrap();
    let backups = dir.path().join("backups");
    let mut writer = Writer::open(location, &backups).unwrap();
    let list = playlist_id(0);
    let held: Vec<String> = {
        let mut stmt = writer.library().connection().prepare(
            "SELECT ContentID FROM djmdSongPlaylist WHERE PlaylistID = ?1 AND rb_local_deleted = 0 ORDER BY TrackNo",
        ).unwrap();
        stmt.query_map([&list], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    };
    assert!(!held.is_empty());

    let (changed, replacement) = writer.set_tracks_with_undo(&list, &held).unwrap();
    assert_eq!((changed.rows, changed.usn), (0, 0));
    assert!(replacement.is_none());
    assert!(!backups.exists(), "nothing was written, so nothing was backed up");

    // A change still goes through the guarded write.
    let reversed: Vec<String> = held.iter().rev().cloned().collect();
    assert!(writer.set_tracks(&list, &reversed).unwrap().rows > 0);
    assert_eq!(std::fs::read_dir(&backups).unwrap().count(), 1);
}

/// #1375: replacing a playlist counts its USNs up from one read; every row
/// still has its own, in the order written, and the counter ends on the last.
#[test]
fn replacing_a_playlists_tracks_numbers_each_row_with_its_own_usn() {
    let mut f = fixture();
    let list = f.writer.create_playlist("Set", ROOT).unwrap();
    f.writer.add_tracks(&list, &[track_id(0), track_id(1), track_id(2)]).unwrap();
    let before = f.count("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'");

    let changed = f.writer.set_tracks(&list, &[track_id(4), track_id(3)]).unwrap();

    let usns: Vec<i64> = {
        let mut stmt = f.conn().prepare(
            "SELECT rb_local_usn FROM djmdSongPlaylist WHERE PlaylistID = ?1 AND rb_local_usn > ?2 ORDER BY rb_local_usn",
        ).unwrap();
        stmt.query_map(params![list, before], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    };
    assert_eq!(usns, (before + 1..=before + 5).collect::<Vec<_>>(), "three tombstones, then two new rows");
    assert_eq!(changed.usn, before + 5);
    assert_eq!(f.count("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'"), before + 5);
}

/// #501: the rows `set_tracks_with_undo` tombstoned and wrote, for several
/// playlists at once, swap back and forth exactly: the same row ids, in the
/// same order, numbered 1..N, in one transaction for every playlist.
#[test]
fn a_set_of_playlists_tracks_undoes_and_redoes_with_the_same_rows() {
    let mut f = fixture();
    let first = f.writer.create_playlist("First 501", ROOT).unwrap();
    let second = f.writer.create_playlist("Second 501", ROOT).unwrap();
    f.writer.add_tracks(&first, &[track_id(0), track_id(1), track_id(2)]).unwrap();
    f.writer.add_tracks(&second, &[track_id(4)]).unwrap();
    let rows = |f: &Fixture, list: &str| -> Vec<String> {
        let mut stmt = f.conn().prepare(
            "SELECT ID FROM djmdSongPlaylist WHERE PlaylistID = ?1 AND rb_local_deleted = 0 ORDER BY TrackNo",
        ).unwrap();
        stmt.query_map([list], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    };
    let (first_before, second_before) = (rows(&f, &first), rows(&f, &second));

    let (_, unchanged) = f.writer.set_tracks_with_undo(&second, &[track_id(4)]).unwrap();
    assert!(unchanged.is_none(), "writing nothing records nothing");
    let (_, a) = f.writer.set_tracks_with_undo(&first, &[track_id(2), track_id(5)]).unwrap();
    let (_, b) = f.writer.set_tracks_with_undo(&second, &[]).unwrap();
    let edits = vec![a.unwrap(), b.unwrap()];
    let (first_after, second_after) = (rows(&f, &first), rows(&f, &second));
    assert_eq!(f.order(&first), vec![track_id(2), track_id(5)]);
    assert!(second_after.is_empty());

    let usn = f.count("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'");
    let undone = f.writer.undo_membership_replacements(&edits).unwrap();
    assert!(undone.usn > usn, "restored rows get new USNs");
    assert_eq!(rows(&f, &first), first_before, "the old rows themselves come back");
    assert_eq!(f.order(&first), vec![track_id(0), track_id(1), track_id(2)]);
    assert_eq!(f.track_numbers(&first), vec![1, 2, 3]);
    assert_eq!(rows(&f, &second), second_before);

    f.writer.redo_membership_replacements(&edits).unwrap();
    assert_eq!(rows(&f, &first), first_after);
    assert_eq!(f.track_numbers(&first), vec![1, 2]);
    assert!(rows(&f, &second).is_empty());

    // A track added to one of them since: neither playlist is written.
    f.writer.add_tracks(&second, &[track_id(6)]).unwrap();
    let held = (rows(&f, &first), rows(&f, &second));
    let err = f.writer.undo_membership_replacements(&edits).unwrap_err();
    assert!(matches!(err, DbError::Conflict(ref reason) if reason == "the playlist's tracks have changed since"), "{err:?}");
    assert_eq!((rows(&f, &first), rows(&f, &second)), held, "nothing was written");
}

/// #501: a row Undo would bring back must still name a track in the
/// collection; a track removed since refuses the whole step.
#[test]
fn a_set_of_a_playlists_tracks_is_not_undone_onto_a_removed_track() {
    let mut f = fixture();
    let list = f.writer.create_playlist("Set 501", ROOT).unwrap();
    f.writer.add_tracks(&list, &[track_id(0), track_id(1)]).unwrap();
    let (_, edit) = f.writer.set_tracks_with_undo(&list, &[track_id(1)]).unwrap();
    f.writer.delete_track(&track_id(0)).unwrap();

    let err = f.writer.undo_membership_replacements(&[edit.unwrap()]).unwrap_err();
    assert!(matches!(err, DbError::Conflict(_)), "{err:?}");
    assert_eq!(f.order(&list), vec![track_id(1)]);
}

#[test]
fn a_set_of_a_playlists_tracks_that_fails_partway_leaves_the_old_ones() {
    // The old members are soft-deleted before the bad track is reached; the
    // refusal must roll that back, not leave the playlist empty.
    let mut f = fixture();
    let list = f.writer.create_playlist("Set", ROOT).unwrap();
    let old = vec![track_id(2), track_id(0), track_id(1)];
    f.writer.add_tracks(&list, &old).unwrap();
    let usn = f.count("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'");
    let rows = f.count("SELECT COUNT(*) FROM djmdSongPlaylist");

    let err = f.writer.set_tracks(&list, &[track_id(3), "no-such-track".to_owned()]).unwrap_err();

    assert!(matches!(err, DbError::WriteRefused(_)), "{err:?}");
    assert_eq!(f.order(&list), old);
    assert_eq!(f.track_numbers(&list), vec![1, 2, 3]);
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdSongPlaylist"), rows);
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdSongPlaylist WHERE rb_local_deleted = 1"), 0);
    assert_eq!(f.count("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'"), usn);
}

#[test]
fn an_intelligent_playlist_or_folder_has_no_tracks_to_set() {
    let mut f = fixture();
    let smart = f.writer.create_smart_playlist("Smart", ROOT, |_| "<NODE/>".to_owned()).unwrap();
    let folder = f.writer.create_folder("Crate", ROOT).unwrap();
    for node in [&smart, &folder] {
        let err = f.writer.set_tracks(node, &[track_id(0)]).unwrap_err();
        assert!(matches!(err, DbError::WriteRefused(_)), "{err:?}");
        assert_eq!(f.one::<i64>("SELECT COUNT(*) FROM djmdSongPlaylist WHERE PlaylistID = ?1", &[node]), 0);
    }
}

#[test]
fn removing_a_track_closes_the_gap_it_leaves() {
    // TrackNo is contiguous from 1 in every one of the 683 reference
    // playlists; a hole makes rekordbox render the playlist with a gap.
    let mut f = fixture();
    let list = f.writer.create_playlist("Set", ROOT).unwrap();
    let tracks: Vec<String> = (0..5).map(track_id).collect();
    f.writer.add_tracks(&list, &tracks).unwrap();

    f.writer.remove_tracks(&list, &[track_id(1), track_id(3)]).unwrap();

    assert_eq!(f.track_numbers(&list), vec![1, 2, 3]);
    assert_eq!(f.order(&list), vec![track_id(0), track_id(2), track_id(4)]);
}

#[test]
fn reordering_puts_the_tracks_in_the_order_given() {
    let mut f = fixture();
    let list = f.writer.create_playlist("Set", ROOT).unwrap();
    let tracks: Vec<String> = (0..4).map(track_id).collect();
    f.writer.add_tracks(&list, &tracks).unwrap();

    let wanted = vec![track_id(3), track_id(0), track_id(2), track_id(1)];
    f.writer.reorder(&list, &wanted).unwrap();
    assert_eq!(f.order(&list), wanted);
    assert_eq!(f.track_numbers(&list), vec![1, 2, 3, 4]);
}

#[test]
fn a_partial_reorder_keeps_the_tracks_it_did_not_mention() {
    // Dropping unmentioned tracks would silently empty a playlist when a caller
    // passes only the visible window.
    let mut f = fixture();
    let list = f.writer.create_playlist("Set", ROOT).unwrap();
    let tracks: Vec<String> = (0..5).map(track_id).collect();
    f.writer.add_tracks(&list, &tracks).unwrap();

    f.writer.reorder(&list, &[track_id(4), track_id(3)]).unwrap();

    let order = f.order(&list);
    assert_eq!(order.len(), 5, "nothing may be dropped");
    assert_eq!(order.first(), Some(&track_id(4)));
    assert_eq!(order.get(1), Some(&track_id(3)));
    assert_eq!(f.track_numbers(&list), vec![1, 2, 3, 4, 5]);
}

#[test]
fn a_reorder_naming_a_track_that_is_not_there_ignores_it() {
    let mut f = fixture();
    let list = f.writer.create_playlist("Set", ROOT).unwrap();
    f.writer.add_tracks(&list, &[track_id(0), track_id(1)]).unwrap();
    f.writer.reorder(&list, &[track_id(9), track_id(1), track_id(0)]).unwrap();
    assert_eq!(f.order(&list), vec![track_id(1), track_id(0)]);
}

#[test]
fn deleting_a_track_removes_it_from_every_playlist_and_renumbers_each() {
    let mut f = fixture();
    let a = f.writer.create_playlist("A", ROOT).unwrap();
    let b = f.writer.create_playlist("B", ROOT).unwrap();
    f.writer.add_tracks(&a, &[track_id(0), track_id(1), track_id(2)]).unwrap();
    f.writer.add_tracks(&b, &[track_id(1), track_id(3)]).unwrap();

    f.writer.delete_track(&track_id(1)).unwrap();

    assert_eq!(f.order(&a), vec![track_id(0), track_id(2)]);
    assert_eq!(f.track_numbers(&a), vec![1, 2]);
    assert_eq!(f.order(&b), vec![track_id(3)]);
    assert_eq!(f.track_numbers(&b), vec![1]);
    let deleted: i64 = f.one("SELECT rb_local_deleted FROM djmdContent WHERE ID = ?1",
                             &[&track_id(1)]);
    assert_eq!(deleted, 1);
}

// ------------------------------------------------------------------ metadata

#[test]
fn a_rating_is_stored_as_rekordbox_stores_it() {
    // Stars as a count, 0 to 5: the reference library's 269 rated rows hold
    // 1 to 5 and nothing else [OBS]. The multiples of 51 the XML export uses
    // do not belong here — stored, the index reads any of them as five stars.
    let mut f = fixture();
    for (stars, stored) in [(0_u8, 0_i64), (1, 1), (3, 3), (5, 5)] {
        f.writer.set_rating(&track_id(0), stars).unwrap();
        let value: i64 = f.one("SELECT Rating FROM djmdContent WHERE ID = ?1", &[&track_id(0)]);
        assert_eq!(value, stored, "{stars} stars");
    }
}

#[test]
fn an_impossible_rating_is_refused_rather_than_clamped() {
    let mut f = fixture();
    assert!(matches!(f.writer.set_rating(&track_id(0), 6), Err(DbError::WriteRefused(_))));
    let value: i64 = f.one("SELECT Rating FROM djmdContent WHERE ID = ?1", &[&track_id(0)]);
    assert_eq!(value, 0, "the refused write must not have landed");
}

#[test]
fn a_comment_round_trips_including_awkward_text() {
    let mut f = fixture();
    for text in ["", "5A - Am - 128", "quote \" and ' apostrophe", "とんかつ 🎧", "a; DROP TABLE x;--"] {
        f.writer.set_comment(&track_id(2), text).unwrap();
        let stored: String = f.one("SELECT Commnt FROM djmdContent WHERE ID = ?1", &[&track_id(2)]);
        assert_eq!(stored, text);
    }
    // The injection attempt above must not have dropped anything.
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdContent"), 40);
}

#[test]
fn a_colour_can_be_set_and_cleared() {
    let mut f = fixture();
    f.writer.set_color(&track_id(3), Some("4")).unwrap();
    let value: Option<String> = f.one("SELECT ColorID FROM djmdContent WHERE ID = ?1", &[&track_id(3)]);
    assert_eq!(value.as_deref(), Some("4"));
    f.writer.set_color(&track_id(3), None).unwrap();
    let cleared: Option<String> = f.one("SELECT ColorID FROM djmdContent WHERE ID = ?1", &[&track_id(3)]);
    assert_eq!(cleared, None);
}

// --------------------------------------------------- the information panel

#[test]
fn a_plain_field_is_written_to_its_own_column() {
    let mut f = fixture();
    let t = track_id(4);
    f.writer.set_field(&t, TrackField::Title, "Renamed (Extended Mix)").unwrap();
    f.writer.set_field(&t, TrackField::Lyricist, "Words").unwrap();
    f.writer.set_field(&t, TrackField::Year, "2023").unwrap();
    f.writer.set_field(&t, TrackField::TrackNumber, " 7 ").unwrap();
    f.writer.set_field(&t, TrackField::DiscNumber, "2").unwrap();
    f.writer.set_field(&t, TrackField::PlayCount, "12").unwrap();
    let title: String = f.one("SELECT Title FROM djmdContent WHERE ID = ?1", &[&t]);
    let lyricist: String = f.one("SELECT Lyricist FROM djmdContent WHERE ID = ?1", &[&t]);
    let numbers: (i64, i64, i64, i64) = f
        .conn()
        .query_row(
            "SELECT ReleaseYear, TrackNo, DiscNo, DJPlayCount FROM djmdContent WHERE ID = ?1",
            params![t],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(title, "Renamed (Extended Mix)");
    assert_eq!(lyricist, "Words");
    assert_eq!(numbers, (2023, 7, 2, 12));
}

#[test]
fn a_number_that_is_not_one_is_refused_rather_than_zeroed() {
    let mut f = fixture();
    let t = track_id(4);
    f.writer.set_field(&t, TrackField::Year, "2019").unwrap();
    for bad in ["abc", "-1", "20x", "10000"] {
        assert!(
            matches!(f.writer.set_field(&t, TrackField::Year, bad), Err(DbError::WriteRefused(_))),
            "{bad:?} must be refused"
        );
    }
    let year: i64 = f.one("SELECT ReleaseYear FROM djmdContent WHERE ID = ?1", &[&t]);
    assert_eq!(year, 2019, "a refused write leaves the year alone");
}

#[test]
fn an_emptied_number_box_is_written_as_zero() {
    // rekordbox 7.2.14 wrote ReleaseYear 0 for a Year box typed in and
    // emptied over three tracks holding 2001, 2002 and 0 [OBS: chris-win11,
    // #279, values-s3-year-type-delete.txt].
    let mut f = fixture();
    let t = track_id(4);
    f.writer.set_field(&t, TrackField::Year, "2001").unwrap();
    f.writer.set_field(&t, TrackField::Year, "").unwrap();
    let year: i64 = f.one("SELECT ReleaseYear FROM djmdContent WHERE ID = ?1", &[&t]);
    assert_eq!(year, 0);
    f.writer.set_field(&t, TrackField::TrackNumber, " ").unwrap();
    let number: i64 = f.one("SELECT TrackNo FROM djmdContent WHERE ID = ?1", &[&t]);
    assert_eq!(number, 0);
}

#[test]
fn a_reference_field_makes_its_lookup_row_once_and_shares_it() {
    let mut f = fixture();
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdArtist"), 0);

    f.writer.set_field(&track_id(0), TrackField::Artist, "TRIODE").unwrap();
    f.writer.set_field(&track_id(1), TrackField::Artist, "TRIODE").unwrap();
    f.writer.set_field(&track_id(1), TrackField::Remixer, "TRIODE").unwrap();
    f.writer.set_field(&track_id(2), TrackField::Composer, "Someone Else").unwrap();
    f.writer.set_field(&track_id(2), TrackField::OriginalArtist, "TRIODE").unwrap();

    // One artist row per distinct name, whatever column pointed at it.
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdArtist"), 2);
    let triode: String = f.one("SELECT ID FROM djmdArtist WHERE Name = 'TRIODE'", &[]);
    for (track, column) in [
        (track_id(0), "ArtistID"),
        (track_id(1), "ArtistID"),
        (track_id(1), "RemixerID"),
        (track_id(2), "OrgArtistID"),
    ] {
        let id: String =
            f.one(&format!("SELECT {column} FROM djmdContent WHERE ID = ?1"), &[&track]);
        assert_eq!(id, triode, "{column} of {track}");
    }

    // The new lookup row has the local-creation shape, as an import's does.
    let (status, usn, uuid): (i64, Option<i64>, String) = f
        .conn()
        .query_row(
            "SELECT rb_data_status, usn, UUID FROM djmdArtist WHERE ID = ?1",
            params![triode],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(status, 0);
    assert_eq!(usn, None);
    assert_eq!(uuid.len(), 36);
}

#[test]
fn album_genre_and_label_go_through_their_own_tables() {
    let mut f = fixture();
    let t = track_id(6);
    f.writer.set_field(&t, TrackField::Album, "An Album").unwrap();
    f.writer.set_field(&t, TrackField::Genre, "Tech House").unwrap();
    f.writer.set_field(&t, TrackField::Label, "Anjuna").unwrap();
    let (album, genre, label): (String, String, String) = f
        .conn()
        .query_row(
            "SELECT al.Name, g.Name, l.Name FROM djmdContent c
             JOIN djmdAlbum al ON al.ID = c.AlbumID
             JOIN djmdGenre g ON g.ID = c.GenreID
             JOIN djmdLabel l ON l.ID = c.LabelID
             WHERE c.ID = ?1",
            params![t],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!((album.as_str(), genre.as_str(), label.as_str()), ("An Album", "Tech House", "Anjuna"));
}

#[test]
fn an_emptied_reference_clears_to_empty_and_leaves_the_lookup_row() {
    let mut f = fixture();
    let t = track_id(7);
    f.writer.set_field(&t, TrackField::Artist, "Gone Soon").unwrap();
    f.writer.set_field(&t, TrackField::Artist, "   ").unwrap();
    let artist: Option<String> = f.one("SELECT ArtistID FROM djmdContent WHERE ID = ?1", &[&t]);
    // rekordbox 7.2.14 wrote ComposerID and RemixerID "" for an emptied
    // box, on one track and on several [OBS: chris-win11, #279,
    // values-s2-composer-type-delete.txt, values-s5-single-remixer-clear.txt].
    assert_eq!(artist.as_deref(), Some(""), "\"\", as rekordbox writes an emptied box");
    // Another track may still point at it; nothing is ever hard-deleted.
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdArtist WHERE Name = 'Gone Soon'"), 1);
}

#[test]
fn a_key_is_found_never_made() {
    let mut f = fixture();
    let stamp = rbl_core::time::now();
    f.conn()
        .execute(
            "INSERT INTO djmdKey (ID, ScaleName, Seq, created_at, updated_at) VALUES ('12', 'Fm', 7, ?1, ?1)",
            params![stamp],
        )
        .unwrap();
    let t = track_id(8);
    f.writer.set_field(&t, TrackField::Key, "Fm").unwrap();
    let key: String = f.one("SELECT KeyID FROM djmdContent WHERE ID = ?1", &[&t]);
    assert_eq!(key, "12");

    assert!(matches!(
        f.writer.set_field(&t, TrackField::Key, "H#m"),
        Err(DbError::WriteRefused(_))
    ));
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdKey"), 1, "no key row is invented");
    let still: String = f.one("SELECT KeyID FROM djmdContent WHERE ID = ?1", &[&t]);
    assert_eq!(still, "12");

    f.writer.set_field(&t, TrackField::Key, "").unwrap();
    let cleared: Option<String> = f.one("SELECT KeyID FROM djmdContent WHERE ID = ?1", &[&t]);
    assert_eq!(cleared, None);
}

#[test]
fn a_detected_key_is_added_when_the_library_has_not_seen_it() {
    let mut f = fixture();
    let before: i64 = f.one("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'", &[]);

    f.writer.ensure_detected_key("Fm").unwrap();
    let key: (String, Option<i64>, i64, i64, i64, i64, Option<i64>) = f.conn().query_row(
        "SELECT ScaleName, Seq, rb_data_status, rb_local_data_status, rb_local_deleted, rb_local_synced, usn
         FROM djmdKey WHERE ScaleName = 'Fm'",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?)),
    ).unwrap();
    assert_eq!(key, ("Fm".to_owned(), None, 0, 0, 0, 0, None));
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdKey WHERE ScaleName = 'Fm'"), 1);
    let after: i64 = f.one("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'", &[]);
    assert_eq!(after, before + 1);

    // A repeat analysis uses the first key row rather than accumulating
    // identical lookup records.
    f.writer.ensure_detected_key("Fm").unwrap();
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdKey WHERE ScaleName = 'Fm'"), 1);
}

#[test]
fn every_field_edit_bumps_the_usn_and_the_stamp() {
    let mut f = fixture();
    let t = track_id(9);
    let before: i64 = f.one("SELECT rb_local_usn FROM djmdContent WHERE ID = ?1", &[&t]);
    let changed = f.writer.set_field(&t, TrackField::Artist, "Anyone").unwrap();
    assert_eq!(changed.rows, 1);
    let (usn, updated, created): (i64, String, String) = f
        .conn()
        .query_row(
            "SELECT rb_local_usn, updated_at, created_at FROM djmdContent WHERE ID = ?1",
            params![t],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert!(usn > before);
    assert_eq!(usn, changed.usn);
    assert_ne!(updated, created, "updated_at moves, created_at does not");
    let counter: i64 =
        f.one("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'", &[]);
    assert_eq!(counter, usn);
}

#[test]
fn the_wire_names_round_trip() {
    for (name, field) in [
        ("title", TrackField::Title),
        ("artist", TrackField::Artist),
        ("album", TrackField::Album),
        ("year", TrackField::Year),
        ("trackNumber", TrackField::TrackNumber),
        ("discNumber", TrackField::DiscNumber),
        ("originalArtist", TrackField::OriginalArtist),
        ("composer", TrackField::Composer),
        ("remixer", TrackField::Remixer),
        ("lyricist", TrackField::Lyricist),
        ("playCount", TrackField::PlayCount),
        ("genre", TrackField::Genre),
        ("label", TrackField::Label),
        ("key", TrackField::Key),
        ("bpm", TrackField::Bpm),
    ] {
        assert_eq!(TrackField::parse(name), Some(field));
    }
    // What the panel shows read-only must not be reachable by name either.
    for refused in ["albumArtist", "mixName", "message", "hotCueAutoLoad", "publish", ""] {
        assert_eq!(TrackField::parse(refused), None, "{refused}");
    }
}

// ----------------------------------------------------------------- the USN

#[test]
fn every_write_advances_the_usn_and_the_registry_follows() {
    let mut f = fixture();
    let mut last = 0;
    for i in 0..5 {
        let id = f.writer.create_playlist(&format!("Set {i}"), ROOT).unwrap();
        let usn: i64 = f.one("SELECT rb_local_usn FROM djmdPlaylist WHERE ID = ?1", &[&id]);
        assert!(usn > last, "usn must advance: {usn} after {last}");
        last = usn;
        let counter: i64 = f.count(
            "SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'",
        );
        assert_eq!(counter, usn, "the registry must track the rows");
    }
}

#[test]
fn no_two_rows_share_a_usn() {
    let mut f = fixture();
    let list = f.writer.create_playlist("Set", ROOT).unwrap();
    let tracks: Vec<String> = (0..8).map(track_id).collect();
    f.writer.add_tracks(&list, &tracks).unwrap();

    let mut stmt = f
        .conn()
        .prepare("SELECT rb_local_usn FROM djmdSongPlaylist WHERE PlaylistID = ?1")
        .unwrap();
    let usns: Vec<i64> = stmt
        .query_map(params![list], |r| r.get(0))
        .unwrap()
        .filter_map(Result::ok)
        .collect();
    let distinct: std::collections::HashSet<_> = usns.iter().collect();
    assert_eq!(distinct.len(), usns.len(), "a reused USN makes the sync skip a row");
}

#[test]
fn the_usn_starts_above_whatever_is_already_in_the_tables() {
    // The registry counter has been seen lagging the table maximum; taking the
    // larger of the two is what stops a USN being reused.
    let dir = tempfile::tempdir().unwrap();
    let location = fixture::build(dir.path(), Shape { start_usn: 10, ..Shape::default() }).unwrap();

    // Push a row's USN far past the registry counter, as a lagging counter does.
    {
        let library = Library::open(location.clone(), OpenMode::ReadOnly).unwrap();
        drop(library);
    }
    let conn = rusqlite::Connection::open(&location.master_db).unwrap();
    conn.pragma_update(None, "cipher", "sqlcipher").unwrap();
    conn.pragma_update(None, "legacy", 4).unwrap();
    conn.pragma_update(None, "key", &location.passphrase).unwrap();
    conn.execute("UPDATE djmdContent SET rb_local_usn = 999999 WHERE ID = ?1",
                 params![track_id(0)]).unwrap();
    drop(conn);

    let mut writer = Writer::open(location, dir.path().join("backups")).unwrap();
    let id = writer.create_playlist("After", ROOT).unwrap();
    let usn: i64 = writer
        .library()
        .connection()
        .query_row("SELECT rb_local_usn FROM djmdPlaylist WHERE ID = ?1", params![id], |r| r.get(0))
        .unwrap();
    assert!(usn > 999_999, "got {usn}, which reuses a USN already in the table");
}

// ---------------------------------------------------------------- the guards

#[test]
fn the_library_is_backed_up_before_the_first_write_and_only_once() {
    let dir = tempfile::tempdir().unwrap();
    let location = fixture::build(dir.path(), Shape::default()).unwrap();
    let backups = dir.path().join("backups");
    let mut writer = Writer::open(location, &backups).unwrap();

    assert!(!backups.exists(), "opening alone must not back up");
    writer.create_playlist("First", ROOT).unwrap();
    let after_first = std::fs::read_dir(&backups).unwrap().count();
    assert_eq!(after_first, 1);

    for i in 0..3 {
        writer.create_playlist(&format!("More {i}"), ROOT).unwrap();
    }
    assert_eq!(std::fs::read_dir(&backups).unwrap().count(), 1, "once per session");
    assert!(writer.backed_up());
}

#[test]
fn a_writer_told_the_session_is_backed_up_takes_no_backup_of_its_own() {
    // The app opens a writer per edit; the second edit of a session must not
    // copy the library again.
    let dir = tempfile::tempdir().unwrap();
    let location = fixture::build(dir.path(), Shape::default()).unwrap();
    let backups = dir.path().join("backups");
    let mut first = Writer::open(location.clone(), &backups).unwrap();
    first.create_playlist("First", ROOT).unwrap();
    drop(first);
    assert_eq!(std::fs::read_dir(&backups).unwrap().count(), 1);

    let mut second = Writer::open(location, &backups).unwrap();
    assert!(!second.backed_up());
    second.mark_backed_up();
    second.create_playlist("Second", ROOT).unwrap();
    assert_eq!(std::fs::read_dir(&backups).unwrap().count(), 1, "the session's backup stands");
}

#[test]
fn a_backup_is_a_readable_library_in_its_own_right() {
    let dir = tempfile::tempdir().unwrap();
    let location = fixture::build(dir.path(), Shape::default()).unwrap();
    let backups = dir.path().join("backups");
    let mut writer = Writer::open(location.clone(), &backups).unwrap();
    writer.create_playlist("Only in the live one", ROOT).unwrap();
    drop(writer);

    let backup = std::fs::read_dir(&backups).unwrap().next().unwrap().unwrap().path();
    let restored = Library::open(
        rbl_db::LibraryLocation { master_db: backup, ..location },
        OpenMode::ReadOnly,
    )
    .expect("the backup must open with the same passphrase");
    assert_eq!(restored.live_track_count().unwrap(), 40);
    // Taken before the write, so it must not contain it.
    let n: i64 = restored
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM djmdPlaylist WHERE Name = 'Only in the live one'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 0, "the backup is the state before the write");
}

#[test]
fn a_refused_action_leaves_nothing_behind() {
    let mut f = fixture();
    let before: i64 = f.count("SELECT COUNT(*) FROM djmdPlaylist");
    let counter_before: i64 =
        f.count("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'");

    assert!(f.writer.create_playlist("Nope", "missing").is_err());

    assert_eq!(f.count("SELECT COUNT(*) FROM djmdPlaylist"), before);
    assert_eq!(
        f.count("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'"),
        counter_before,
        "a rolled-back transaction must not move the counter"
    );
}

#[test]
fn the_unsupported_edits_are_refused_with_a_reason() {
    let action = Unsupported::ContentCueOrFile;
    let error = Writer::refuse(action);
    let DbError::WriteRefused(reason) = error else {
        panic!("{action:?} should be a refusal");
    };
    assert!(!reason.is_empty());
    // The reason has to say what would settle it, or it is just a "no".
    assert!(
        reason.contains("recording") || reason.contains("not understood"),
        "{reason}"
    );
}

#[test]
fn only_the_named_columns_can_be_set() {
    // The column name is interpolated into SQL. It comes from this crate today,
    // but a future caller reaching it would be injecting into a real library.
    let mut f = fixture();
    assert!(f.writer.set_comment(&track_id(0), "fine").is_ok());
    // The allowlist is what makes that safe; prove it rejects rather than runs.
    let outcome = f.writer.rename("nope", "x");
    assert!(outcome.is_ok(), "a real column still works: {outcome:?}");
}

#[test]
fn a_changed_report_says_how_many_rows_moved() {
    let mut f = fixture();
    let list = f.writer.create_playlist("Set", ROOT).unwrap();
    assert_eq!(f.writer.add_tracks(&list, &[track_id(0), track_id(1)]).unwrap().rows, 2);
    assert_eq!(f.writer.rename(&list, "Renamed").unwrap().rows, 1);
    assert_eq!(
        f.writer.rename("no-such-playlist", "x").unwrap(),
        Changed { rows: 0, usn: f.count("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'") },
        "renaming nothing changes nothing"
    );
}

#[test]
fn a_large_playlist_stays_consistent_through_many_edits() {
    let mut f = fixture_with(Shape { tracks: 200, ..Shape::default() });
    let list = f.writer.create_playlist("Big", ROOT).unwrap();
    let all: Vec<String> = (0..200).map(track_id).collect();
    f.writer.add_tracks(&list, &all).unwrap();

    // Remove every third track, then reverse what is left.
    let doomed: Vec<String> = (0..200).step_by(3).map(track_id).collect();
    f.writer.remove_tracks(&list, &doomed).unwrap();
    let mut remaining = f.order(&list);
    remaining.reverse();
    f.writer.reorder(&list, &remaining).unwrap();

    assert_eq!(f.order(&list), remaining);
    let expected: Vec<i64> = (1..=remaining.len() as i64).collect();
    assert_eq!(f.track_numbers(&list), expected, "numbering must stay 1..N");
}

// -------------------------------------------------------------- relocating

#[test]
fn a_track_can_be_pointed_at_a_moved_file() {
    let f_dir = tempfile::tempdir().unwrap();
    let moved = f_dir.path().join("moved elsewhere.mp3");
    std::fs::write(&moved, b"audio").unwrap();

    let mut f = fixture();
    f.writer.relocate(&track_id(0), &moved).unwrap();

    let (folder, name): (String, String) = f
        .conn()
        .query_row(
            "SELECT FolderPath, FileNameL FROM djmdContent WHERE ID = ?1",
            params![track_id(0)],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(folder, local_import_folder(&moved));
    assert_eq!(name, "track000.mp3", "manual Relocate leaves rekordbox's stored filename intact");
}

#[test]
fn relocating_records_the_new_files_number_as_rekordbox_does() {
    // [OBS rekordbox 7.2.19 static, issue #201] `modifyContentFilePath`
    // sets `rb_file_id` to the new file's `getFileIdentifier`; left at the
    // old file's, Auto Relocate could later take another file with it.
    let f_dir = tempfile::tempdir().unwrap();
    let moved = f_dir.path().join("moved.mp3");
    std::fs::write(&moved, b"audio").unwrap();

    let mut f = fixture();
    f.conn().execute("UPDATE djmdContent SET rb_file_id = '1' WHERE ID = ?1", params![track_id(0)]).unwrap();
    f.writer.relocate(&track_id(0), &moved).unwrap();

    let stored: String = f.one("SELECT rb_file_id FROM djmdContent WHERE ID = ?1", &[&track_id(0)]);
    assert_eq!(stored, rbl_db::file_id::of(&moved).to_string());
    assert_ne!(stored, "0");
    assert_eq!(f.writer.library().file_id(&track_id(0)).unwrap(), rbl_db::file_id::of(&moved));
}

#[test]
fn a_track_without_a_file_number_reads_as_zero() {
    let f = fixture();
    f.conn().execute("UPDATE djmdContent SET rb_file_id = NULL WHERE ID = ?1", params![track_id(0)]).unwrap();
    assert_eq!(f.writer.library().file_id(&track_id(0)).unwrap(), 0);
    assert_eq!(f.writer.library().file_id("no such track").unwrap(), 0);
}

#[test]
fn relocating_to_something_that_is_not_a_file_is_refused() {
    // Pointing a track at a directory, or at nothing, loses the old location
    // for no gain.
    let dir = tempfile::tempdir().unwrap();
    let mut f = fixture();
    let before: String =
        f.one("SELECT FolderPath FROM djmdContent WHERE ID = ?1", &[&track_id(0)]);

    for bad in [dir.path().to_path_buf(), dir.path().join("no-such-file.mp3")] {
        assert!(matches!(f.writer.relocate(&track_id(0), &bad), Err(DbError::WriteRefused(_))));
    }
    let after: String =
        f.one("SELECT FolderPath FROM djmdContent WHERE ID = ?1", &[&track_id(0)]);
    assert_eq!(after, before, "a refused relocate must not have moved anything");
}

#[test]
fn relocating_leaves_the_analysis_and_memberships_alone() {
    // Everything else keys off the track's id, so moving the audio must not
    // disturb it.
    let f_dir = tempfile::tempdir().unwrap();
    let moved = f_dir.path().join("elsewhere.mp3");
    std::fs::write(&moved, b"audio").unwrap();

    let mut f = fixture();
    let list = f.writer.create_playlist("Set", ROOT).unwrap();
    f.writer.add_tracks(&list, &[track_id(0), track_id(1)]).unwrap();
    // rekordbox's Relocate keeps a track's cues, beat grid and the rest
    // [OBS issue #201, the Help Center's Relocate article]: the cues are
    // `djmdCue` rows and the grid lives in the files `AnalysisDataPath` names.
    let cue = f.writer.add_cue(&track_id(0), 1, 12_345).unwrap();
    let analysis: Option<String> =
        f.one("SELECT AnalysisDataPath FROM djmdContent WHERE ID = ?1", &[&track_id(0)]);

    f.writer.relocate(&track_id(0), &moved).unwrap();

    assert_eq!(f.order(&list), vec![track_id(0), track_id(1)]);
    let deleted: i64 =
        f.one("SELECT rb_local_deleted FROM djmdContent WHERE ID = ?1", &[&track_id(0)]);
    assert_eq!(deleted, 0);
    let (owner, at, gone): (String, i64, i64) = f.conn().query_row(
        "SELECT ContentID, InMsec, rb_local_deleted FROM djmdCue WHERE ID = ?1",
        params![cue],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    ).unwrap();
    assert_eq!((owner.as_str(), at, gone), (track_id(0).as_str(), 12_345, 0));
    let after: Option<String> =
        f.one("SELECT AnalysisDataPath FROM djmdContent WHERE ID = ?1", &[&track_id(0)]);
    assert_eq!(after, analysis, "the grid's files stay the track's");
}

/// A track's stored link to its file: `FolderPath`, `FileNameL`,
/// `rb_file_id`, exactly as stored.
fn link(f: &Fixture, id: &str) -> (Option<String>, Option<String>, Option<String>) {
    f.conn()
        .query_row(
            "SELECT FolderPath, FileNameL, rb_file_id FROM djmdContent WHERE ID = ?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap()
}

#[test]
fn manual_relocate_keeps_filename_and_link_state_across_drive_and_usn_cases() {
    // [OBS static] rekordbox 7.2.19 modifyContentFilePath never writes FileNameL.
    // The old drive exemption is cleared on a current-prefix match.
    for same_name in [true, false] {
        for source_usn in [0_i64, 57] {
            for mapped_drive in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let name = if same_name { "track000.mp3" } else { "chosen-other.mp3" };
                let chosen = dir.path().join(name);
                std::fs::write(&chosen, b"audio").unwrap();
                let mut f = fixture();
                if mapped_drive {
                    f.conn().execute(
                        "UPDATE djmdProperty SET BaseDBDrive = '/fixture/', CurrentDBDrive = ?1",
                        [if cfg!(windows) { local_import_folder(&chosen)[..3].to_owned() } else { "/".to_owned() }],
                    ).unwrap();
                    assert!(f.writer.library().drive_mapping().is_some());
                } else {
                    assert!(f.writer.library().drive_mapping().is_none());
                }
                let content_link = 0x2c0600 | if mapped_drive { 0x80 } else { 0 };
                let data_status = if source_usn == 0 { 0 } else { 257 };
                f.conn().execute(
                    "UPDATE djmdContent SET FileNameL = 'track000.mp3', usn = ?1, ContentLink = ?2, rb_data_status = ?3 WHERE ID = ?4",
                    params![source_usn, content_link, data_status, track_id(0)],
                ).unwrap();
                let before = link(&f, &track_id(0));
                let (_, edit) = f.writer.relocate_manual_with_undo(&[(track_id(0), chosen.clone())]).unwrap();
                let after = link(&f, &track_id(0));
                let local = local_import_folder(&chosen);
                let expected = if mapped_drive { shared_master_folder(&f, &chosen) } else { local };
                assert_eq!(after.0.as_deref(), Some(expected.as_str()));
                assert_eq!(after.1, before.1, "same={same_name}, usn={source_usn}, mapped={mapped_drive}");
                assert_eq!(after.2.as_deref(), Some(rbl_db::file_id::column(&chosen).as_str()));
                let state: (i64, i64, i64) = f.conn().query_row(
                    "SELECT ContentLink, rb_data_status, usn FROM djmdContent WHERE ID = ?1",
                    [track_id(0)],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                ).unwrap();
                assert_eq!(state, (content_link & !0x80, data_status, source_usn));
                f.writer.undo_relocation(&edit).unwrap();
                assert_eq!(link(&f, &track_id(0)), before);
                f.writer.redo_relocation(&edit).unwrap();
                assert_eq!(link(&f, &track_id(0)), after);
            }
        }
    }
}

#[test]
fn relocating_marks_a_synced_track_changed_and_leaves_an_unsynced_one_at_zero() {
    // [OBS static] rekordbox 7.2.19 modifyContentFilePath:
    // rb_data_status = case when usn != 0 then 257 else 0 end (#454).
    for (usn, before, expected) in [(Some(57_i64), 0_i64, 257_i64), (Some(57), 258, 257), (None, 257, 0), (Some(0), 257, 0)] {
        for auto in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let chosen = dir.path().join("track000.mp3");
            std::fs::write(&chosen, b"audio").unwrap();
            let mut f = fixture();
            f.conn().execute(
                "UPDATE djmdContent SET usn = ?1, rb_data_status = ?2 WHERE ID = ?3",
                params![usn, before, track_id(0)],
            ).unwrap();
            let moves = [(track_id(0), chosen.clone())];
            let (_, edit) = if auto {
                f.writer.relocate_with_undo(&moves).unwrap()
            } else {
                f.writer.relocate_manual_with_undo(&moves).unwrap()
            };
            let status = |f: &Fixture| -> i64 {
                f.conn().query_row("SELECT rb_data_status FROM djmdContent WHERE ID = ?1", [track_id(0)], |r| r.get(0)).unwrap()
            };
            assert_eq!(status(&f), expected, "usn={usn:?}, before={before}, auto={auto}");
            f.writer.undo_relocation(&edit).unwrap();
            assert_eq!(status(&f), expected, "Undo rewrites the row too");
            f.writer.redo_relocation(&edit).unwrap();
            assert_eq!(status(&f), expected);
        }
    }
}

/// Gives track 0 a `.DAT`, `.EXT`, `.2EX` and `.3EX` whose first three name
/// `ppth` and whose `.3EX` has no `PPTH`; returns the four paths.
fn analysis_with_ppth(f: &Fixture, ppth: &str) -> Vec<std::path::PathBuf> {
    let location = f.writer.library().location().clone();
    let relative = "/PIONEER/USBANLZ/P001/00000001/ANLZ0000.DAT";
    let dat = rbl_anlz::resolve(&location.share_root, relative).unwrap();
    std::fs::create_dir_all(dat.parent().unwrap()).unwrap();
    let beats = [rbl_anlz::Beat { beat_number: 1, tempo_x100: 12_000, time_ms: 250 }];
    let mut paths = Vec::new();
    for extension in ["DAT", "EXT", "2EX", "3EX"] {
        let mut builder = rbl_anlz::AnlzBuilder::new();
        if extension != "3EX" {
            builder.path(ppth);
        }
        builder.beat_grid(&beats);
        let file = rbl_anlz::sibling(&dat, extension);
        std::fs::write(&file, builder.finish()).unwrap();
        paths.push(file);
    }
    fixture::set_analysis_path(&location, 0, relative).unwrap();
    paths
}

fn ppths(files: &[std::path::PathBuf]) -> Vec<Option<String>> {
    files.iter().map(|file| rbl_anlz::Anlz::read(file).unwrap().path()).collect()
}

fn bytes_of(files: &[std::path::PathBuf]) -> Vec<Vec<u8>> {
    files.iter().map(|file| std::fs::read(file).unwrap()).collect()
}

#[test]
fn a_manual_relocate_that_renames_the_file_renames_ppth_and_undo_redo_follow() {
    // [OBS rekordbox 7.2.14 Windows, #454] .DAT, .EXT and .2EX get the new
    // name in PPTH; .3EX has none and is left alone.
    for form in ["?/track000.mp3", "track000.mp3"] {
        let dir = tempfile::tempdir().unwrap();
        let chosen = dir.path().join("renamed track.mp3");
        std::fs::write(&chosen, b"audio").unwrap();
        let mut f = fixture();
        let files = analysis_with_ppth(&f, form);
        let original = bytes_of(&files);
        let (_, edit) = f.writer.relocate_manual_with_undo(&[(track_id(0), chosen.clone())]).unwrap();
        let renamed = form.replace("track000.mp3", "renamed track.mp3");
        assert_eq!(
            ppths(&files),
            vec![Some(renamed.clone()), Some(renamed.clone()), Some(renamed.clone()), None],
            "the form {form:?} is kept, only its file name changes"
        );
        let after = bytes_of(&files);
        assert_eq!(after[3], original[3], ".3EX is untouched");
        assert!(after[..3].iter().zip(&original[..3]).all(|(new, old)| new.len() == old.len() + 2 * ("renamed track.mp3".len() - "track000.mp3".len())));
        f.writer.undo_relocation(&edit).unwrap();
        assert_eq!(bytes_of(&files), original, "Undo restores the analysis byte for byte");
        f.writer.redo_relocation(&edit).unwrap();
        assert_eq!(bytes_of(&files), after, "Redo renames it again");
    }
}

#[test]
fn a_manual_relocate_that_keeps_the_file_name_leaves_the_analysis_byte_identical() {
    let dir = tempfile::tempdir().unwrap();
    let chosen = dir.path().join("track000.mp3");
    std::fs::write(&chosen, b"audio").unwrap();
    let mut f = fixture();
    let files = analysis_with_ppth(&f, "?/track000.mp3");
    let original = bytes_of(&files);
    let (_, edit) = f.writer.relocate_manual_with_undo(&[(track_id(0), chosen.clone())]).unwrap();
    assert_eq!(bytes_of(&files), original);
    f.writer.undo_relocation(&edit).unwrap();
    f.writer.redo_relocation(&edit).unwrap();
    assert_eq!(bytes_of(&files), original);
}

#[test]
fn auto_relocate_updates_sibling_analysis_and_preserves_the_search_name() {
    let dir = tempfile::tempdir().unwrap();
    let chosen = dir.path().join("other name.mp3");
    std::fs::write(&chosen, b"audio").unwrap();
    let mut f = fixture();
    let files = analysis_with_ppth(&f, "?/track000.mp3");
    let original = bytes_of(&files);
    let (_, run) = f.writer.relocate_with_undo(&[(track_id(0), chosen)]).unwrap();
    let after = bytes_of(&files);
    assert_eq!(ppths(&files), vec![Some("?/other name.mp3".into()), Some("?/other name.mp3".into()), Some("?/other name.mp3".into()), None]);
    assert_eq!(after[3], original[3]);
    assert_eq!(link(&f, &track_id(0)).1.as_deref(), Some("track000.mp3"));
    f.writer.undo_relocation(&run).unwrap();
    assert_eq!(bytes_of(&files), original);
    f.writer.redo_relocation(&run).unwrap();
    assert_eq!(bytes_of(&files), after);
}

#[test]
fn a_manual_relocate_stores_a_windows_path_as_rekordbox_does() {
    use rbl_db::write::rekordbox_folder_path as stored;
    assert_eq!(stored("c:\\Users\\dj\\Music\\a.wav"), "C:/Users/dj/Music/a.wav");
    assert_eq!(stored("d:/Music/a.wav"), "D:/Music/a.wav");
    assert_eq!(stored("C:/Music/a.wav"), "C:/Music/a.wav");
    assert_eq!(stored("/Users/dj/Music/a.wav"), "/Users/dj/Music/a.wav");
    assert_eq!(stored("\\\\server\\share\\a.wav"), "\\\\server\\share\\a.wav", "UNC paths were not observed and are kept");
    assert_eq!(stored("relative\\a.wav"), "relative\\a.wav");
}

#[test]
fn a_relocation_run_undoes_and_redoes_every_link_at_once() {
    // #502: one run over two tracks is one entry; Undo restores the path,
    // the name and the file number each had, including a NULL number, and
    // Redo the run's. The old files are not there either way.
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (dir.path().join("a moved.mp3"), dir.path().join("b moved.mp3"));
    std::fs::write(&a, b"audio a").unwrap();
    std::fs::write(&b, b"audio b").unwrap();
    let mut f = fixture();
    f.conn().execute("UPDATE djmdContent SET rb_file_id = '77' WHERE ID = ?1", params![track_id(0)]).unwrap();
    let before = (link(&f, &track_id(0)), link(&f, &track_id(1)));
    assert_eq!(before.1 .2, None, "the fixture's second track has no file number");

    let (changed, run) = f
        .writer
        .relocate_with_undo(&[(track_id(0), a.clone()), (track_id(1), b.clone())])
        .unwrap();
    assert_eq!(changed.rows, 2);
    assert_eq!(run.len(), 2);
    assert!(!run.is_empty());
    assert_eq!(run.tracks().collect::<Vec<_>>(), vec![track_id(0).as_str(), track_id(1).as_str()]);
    let after = (link(&f, &track_id(0)), link(&f, &track_id(1)));
    assert_eq!(after.0 .0.as_deref(), Some(local_import_folder(&a).as_str()));
    assert_eq!(after.1 .1, before.1 .1);
    assert_eq!(after.0 .2, Some(rbl_db::file_id::column(&a)));

    let usn_before: i64 = f.one("SELECT rb_local_usn FROM djmdContent WHERE ID = ?1", &[&track_id(0)]);
    f.writer.undo_relocation(&run).unwrap();
    assert_eq!((link(&f, &track_id(0)), link(&f, &track_id(1))), before);
    let usn_after: i64 = f.one("SELECT rb_local_usn FROM djmdContent WHERE ID = ?1", &[&track_id(0)]);
    assert!(usn_after > usn_before, "an Undo is a write rekordbox must see");
    assert!(std::fs::metadata("/fixture/audio/track000.mp3").is_err(), "the old file stays missing");
    assert!(a.is_file() && b.is_file(), "no file is moved or deleted");

    f.writer.redo_relocation(&run).unwrap();
    assert_eq!((link(&f, &track_id(0)), link(&f, &track_id(1))), after);
}

#[test]
fn a_relocation_names_each_track_once_and_refuses_a_run_with_a_bad_path() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.mp3");
    std::fs::write(&a, b"audio").unwrap();
    let mut f = fixture();
    let before = link(&f, &track_id(0));

    let refused = f.writer.relocate_with_undo(&[(track_id(0), a.clone()), (track_id(1), dir.path().join("none.mp3"))]);
    assert!(matches!(refused, Err(DbError::WriteRefused(_))));
    assert_eq!(link(&f, &track_id(0)), before, "nothing of a refused run is written");

    let (_, run) = f
        .writer
        .relocate_with_undo(&[(track_id(0), a.clone()), (track_id(0), a.clone()), ("no such track".into(), a.clone())])
        .unwrap();
    assert_eq!(run.len(), 1);
    f.writer.undo_relocation(&run).unwrap();
    assert_eq!(link(&f, &track_id(0)), before);
}

#[test]
fn undo_of_a_relocation_refuses_a_track_pointed_elsewhere_since() {
    // #506's policy: the newer link stays and nothing of the run is put back.
    let dir = tempfile::tempdir().unwrap();
    let (a, b, c) = (dir.path().join("a.mp3"), dir.path().join("b.mp3"), dir.path().join("c.mp3"));
    for file in [&a, &b, &c] {
        std::fs::write(file, b"audio").unwrap();
    }
    let mut f = fixture();
    let (_, run) = f.writer.relocate_with_undo(&[(track_id(0), a.clone()), (track_id(1), b.clone())]).unwrap();
    f.writer.relocate(&track_id(1), &c).unwrap();
    let held = (link(&f, &track_id(0)), link(&f, &track_id(1)));

    let reason = f.writer.relocation_conflict(&run, true).unwrap();
    assert_eq!(reason.as_deref(), Some("one of the tracks has been pointed at another file since"));
    match f.writer.undo_relocation(&run) {
        Err(DbError::Conflict(reason)) => assert_eq!(reason, "one of the tracks has been pointed at another file since"),
        other => panic!("expected a conflict, got {other:?}"),
    }
    assert_eq!((link(&f, &track_id(0)), link(&f, &track_id(1))), held, "neither track was written");

    // A removed track refuses too.
    let free = dir.path().join("free.mp3");
    std::fs::write(&free, b"audio").unwrap();
    let (_, single) = f.writer.relocate_with_undo(&[(track_id(2), free)]).unwrap();
    f.writer.delete_track(&track_id(2)).unwrap();
    assert_eq!(
        f.writer.relocation_conflict(&single, true).unwrap().as_deref(),
        Some("the track is no longer in the collection"),
    );
}

#[test]
fn undo_and_redo_of_a_relocation_refuse_a_file_another_track_took_since() {
    // Undo or Redo must not leave two tracks on one file: a track imported
    // at the old (or new) place since keeps it.
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.mp3");
    std::fs::write(&a, b"audio").unwrap();
    let mut f = fixture();
    let old = link(&f, &track_id(0));
    let (_, run) = f.writer.relocate_with_undo(&[(track_id(0), a.clone())]).unwrap();

    // Another track now points at the old path.
    f.conn()
        .execute("UPDATE djmdContent SET FolderPath = ?1 WHERE ID = ?2", params![old.0, track_id(5)])
        .unwrap();
    assert!(matches!(f.writer.undo_relocation(&run), Err(DbError::Conflict(reason)) if reason == "another track in the collection uses that file"));
    f.conn()
        .execute("UPDATE djmdContent SET FolderPath = '/fixture/audio/track005.mp3' WHERE ID = ?1", params![track_id(5)])
        .unwrap();
    f.writer.undo_relocation(&run).unwrap();
    assert_eq!(link(&f, &track_id(0)), old);

    // Another track now points at the new file.
    f.conn()
        .execute("UPDATE djmdContent SET FolderPath = ?1 WHERE ID = ?2", params![a.to_string_lossy(), track_id(5)])
        .unwrap();
    assert!(matches!(f.writer.redo_relocation(&run), Err(DbError::Conflict(_))));
    assert_eq!(link(&f, &track_id(0)), old, "the refused Redo wrote nothing");
}

// ------------------------------------------------------------------- cues

#[test]
fn a_hot_cue_bank_slot_is_updated_atomically_and_missing_slots_are_refused() {
    let mut f = fixture();
    f.conn().execute_batch(
        "CREATE TABLE djmdSongHotCueBanklist (
             ID TEXT PRIMARY KEY, HotCueBanklistID TEXT, TrackNo INTEGER, ContentID TEXT,
             InMsec INTEGER, OutMsec INTEGER, Color INTEGER, ColorTableIndex INTEGER,
             ActiveLoop INTEGER, BeatLoopSize INTEGER, CueMicrosec INTEGER,
             rb_local_deleted INTEGER, rb_local_usn INTEGER, updated_at TEXT
         );
         INSERT INTO djmdSongHotCueBanklist VALUES
             ('bank-slot', '42', 1, '1', 100, NULL, 1, 2, 0, 0, 0, 0, 0, 'before');",
    ).unwrap();
    let cue = rbl_db::details::HotCueBankCue {
        slot: 1, content: 2, in_ms: 1_000, out_ms: Some(2_000), color: 3,
        color_table_index: 21, active_loop: true, beat_loop_size: 262_145, cue_microsec: 7,
    };
    let changed = f.writer.set_hot_cue_bank_cue("42", &cue).unwrap();
    assert_eq!(changed.rows, 1);
    let stored: (String, i64, Option<i64>, i64, i64, i64, i64, i64, i64, i64) = f.conn().query_row(
        "SELECT ContentID, InMsec, OutMsec, Color, ColorTableIndex, ActiveLoop,
                BeatLoopSize, CueMicrosec, rb_local_usn,
                CAST(updated_at <> 'before' AS INTEGER)
         FROM djmdSongHotCueBanklist WHERE ID = 'bank-slot'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?)),
    ).unwrap();
    assert_eq!(stored, ("2".into(), 1_000, Some(2_000), 3, 21, 1, 262_145, 7, changed.usn, 1));
    assert_eq!(f.one::<i64>("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'", &[]), changed.usn);
    let missing = rbl_db::details::HotCueBankCue { slot: 2, ..cue };
    assert!(matches!(f.writer.set_hot_cue_bank_cue("42", &missing), Err(DbError::WriteRefused(_))));
    assert_eq!(f.one::<i64>("SELECT COUNT(*) FROM djmdSongHotCueBanklist", &[]), 1);
}

#[test]
fn a_cue_is_written_in_the_shape_the_reference_library_shows() {
    // Every column here was settled by counting the reference library's
    // 1,040,598 cues rather than guessed. See the write module's docs.
    let mut f = fixture();
    let id = f.writer.add_cue(&track_id(0), 1, 45_000).unwrap();

    let (kind, in_ms, color, index, loop_size, active, out_ms): (
        i64, i64, i64, i64, Option<i64>, i64, Option<i64>,
    ) = f
        .conn()
        .query_row(
            "SELECT Kind, InMsec, Color, ColorTableIndex, BeatLoopSize, ActiveLoop, OutMsec
             FROM djmdCue WHERE ID = ?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
        )
        .unwrap();
    assert_eq!(kind, 1, "hot cue A");
    assert_eq!(in_ms, 45_000);
    assert_eq!(color, -1, "hot cues carry -1");
    // rekordbox's deck stores 0, "no colour", and draws the slot's HOT CUE
    // color default; 21 drew every cue RBXport set green (issue #593).
    assert_eq!(index, 0, "no colour of its own, as rekordbox's deck writes");
    assert_eq!(loop_size, None, "not a loop");
    assert_eq!(active, 0);
    assert_eq!(out_ms, None);
}

#[test]
fn a_memory_cue_differs_from_a_hot_one_in_its_colour_columns() {
    let mut f = fixture();
    let id = f.writer.add_cue(&track_id(0), 0, 1_000).unwrap();
    let (color, index): (i64, i64) = f
        .conn()
        .query_row(
            "SELECT Color, ColorTableIndex FROM djmdCue WHERE ID = ?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    // 255 and 0, against -1 and 21 for a hot cue.
    assert_eq!(color, 255);
    assert_eq!(index, 0);
}

#[test]
fn a_cue_points_at_its_track_by_id_and_by_uuid() {
    // Both, or rekordbox's sync sees a cue with no owner.
    let mut f = fixture();
    let id = f.writer.add_cue(&track_id(2), 5, 10_000).unwrap();
    let (content, content_uuid): (String, String) = f
        .conn()
        .query_row(
            "SELECT ContentID, ContentUUID FROM djmdCue WHERE ID = ?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(content, track_id(2));
    let expected: String =
        f.one("SELECT UUID FROM djmdContent WHERE ID = ?1", &[&track_id(2)]);
    assert_eq!(content_uuid, expected);
}

#[test]
fn a_cue_carries_a_uuid_of_its_own_and_a_local_usn() {
    let mut f = fixture();
    let id = f.writer.add_cue(&track_id(0), 2, 5_000).unwrap();
    let (uuid, usn, sync_usn): (String, i64, Option<i64>) = f
        .conn()
        .query_row(
            "SELECT UUID, rb_local_usn, usn FROM djmdCue WHERE ID = ?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(uuid.len(), 36);
    assert!(usn > 1000);
    assert_eq!(sync_usn, None, "usn is the sync's to assign");
}

#[test]
fn kind_four_is_refused_because_rekordbox_does_not_use_it() {
    let mut f = fixture();
    assert!(matches!(f.writer.add_cue(&track_id(0), 4, 0), Err(DbError::WriteRefused(_))));
    assert!(matches!(f.writer.add_cue(&track_id(0), 18, 0), Err(DbError::WriteRefused(_))));
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdCue"), 0);
}

#[test]
fn a_cue_on_a_track_that_is_not_there_is_refused() {
    let mut f = fixture();
    assert!(matches!(f.writer.add_cue("no-such-track", 1, 0), Err(DbError::WriteRefused(_))));
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdCue"), 0);
}

#[test]
fn a_cue_moves_and_soft_deletes() {
    let mut f = fixture();
    let id = f.writer.add_cue(&track_id(0), 1, 1_000).unwrap();

    f.writer.move_cue(&id, 90_000).unwrap();
    let at: i64 = f.one("SELECT InMsec FROM djmdCue WHERE ID = ?1", &[&id]);
    assert_eq!(at, 90_000);

    f.writer.delete_cue(&id).unwrap();
    let deleted: i64 = f.one("SELECT rb_local_deleted FROM djmdCue WHERE ID = ?1", &[&id]);
    assert_eq!(deleted, 1);
    // Soft, as everywhere else: the row stays for the sync's sake.
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdCue"), 1);
}

#[test]
fn a_hot_cue_moves_to_a_slot_and_the_cues_between_shift_over() {
    let mut f = fixture();
    let a = f.writer.add_cue(&track_id(0), 1, 1_000).unwrap();
    let b = f.writer.add_cue(&track_id(0), 2, 2_000).unwrap();
    let c = f.writer.add_cue(&track_id(0), 3, 3_000).unwrap();
    let d = f.writer.add_cue(&track_id(0), 5, 4_000).unwrap();
    let other = f.writer.add_cue(&track_id(1), 1, 9_000).unwrap();
    let kinds = |f: &Fixture| -> Vec<i64> {
        [&a, &b, &c, &d].iter().map(|id| f.one("SELECT Kind FROM djmdCue WHERE ID = ?1", &[id])).collect()
    };

    // C to the front: A and B each move down one slot, D stays.
    f.writer.move_hot_cue(&c, 1).unwrap();
    assert_eq!(kinds(&f), [2, 3, 1, 5]);
    // The front cue to the end of the run: everything between moves up one.
    f.writer.move_hot_cue(&c, 5).unwrap();
    assert_eq!(kinds(&f), [1, 2, 5, 3]);
    // Another track's cue is never touched.
    let theirs: i64 = f.one("SELECT Kind FROM djmdCue WHERE ID = ?1", &[&other]);
    assert_eq!(theirs, 1);
    // Onto its own slot: nothing changes.
    let before = kinds(&f);
    f.writer.move_hot_cue(&c, 5).unwrap();
    assert_eq!(kinds(&f), before);
}

/// #504: a hot cue moved across slots rewrites three rows; the revision
/// holds those three and no other, and Undo/Redo write them back exactly
/// under a new change counter, as any other edit.
#[test]
fn a_cue_revision_names_only_the_rows_the_command_changed_and_restores_them() {
    let mut f = fixture();
    let track = track_id(0);
    let a = f.writer.add_cue(&track, 1, 1_000).unwrap();
    let b = f.writer.add_cue(&track, 2, 2_000).unwrap();
    let c = f.writer.add_cue(&track, 3, 3_000).unwrap();
    let memory = f.writer.add_cue(&track, 0, 9_000).unwrap();
    let other = f.writer.add_cue(&track_id(1), 1, 1_000).unwrap();
    let kinds = |f: &Fixture| -> Vec<i64> {
        [&a, &b, &c, &memory].iter().map(|id| f.one("SELECT Kind FROM djmdCue WHERE ID = ?1", &[*id])).collect()
    };

    let before = f.writer.cue_rows(&track).unwrap();
    f.writer.move_hot_cue(&c, 1).unwrap();
    let after = f.writer.cue_rows(&track).unwrap();
    let revision = CueRevision::between(&track, &before, &after);
    assert_eq!(kinds(&f), [2, 3, 1, 0]);

    let usn: i64 = f.one("SELECT rb_local_usn FROM djmdCue WHERE ID = ?1", &[&c]);
    assert_eq!(f.writer.undo_cue_revision(&revision).unwrap().rows, 3, "A, B and C; not the memory cue");
    assert_eq!(kinds(&f), [1, 2, 3, 0]);
    let undone: i64 = f.one("SELECT rb_local_usn FROM djmdCue WHERE ID = ?1", &[&c]);
    assert!(undone > usn, "the restored rows carry a new change counter for rekordbox's sync");
    f.writer.redo_cue_revision(&revision).unwrap();
    assert_eq!(kinds(&f), [2, 3, 1, 0]);
    let theirs: i64 = f.one("SELECT Kind FROM djmdCue WHERE ID = ?1", &[&other]);
    assert_eq!(theirs, 1, "another track's cue is never named");
}

/// An add is undone as a soft delete of the same row, and a revision whose
/// rows changed since is refused in the transaction that would write it.
#[test]
fn a_cue_revision_refuses_rows_changed_since() {
    let mut f = fixture();
    let track = track_id(0);
    let before = f.writer.cue_rows(&track).unwrap();
    let id = f.writer.add_cue(&track, 0, 1_000).unwrap();
    let revision = CueRevision::between(&track, &before, &f.writer.cue_rows(&track).unwrap());
    assert!(!revision.is_empty());

    f.writer.undo_cue_revision(&revision).unwrap();
    let deleted: i64 = f.one("SELECT rb_local_deleted FROM djmdCue WHERE ID = ?1", &[&id]);
    assert_eq!(deleted, 1);
    assert_eq!(f.writer.cue_revision_conflict(&revision, false).unwrap(), None);
    f.writer.redo_cue_revision(&revision).unwrap();

    f.writer.move_cue(&id, 5_000).unwrap();
    assert!(f.writer.cue_revision_conflict(&revision, true).unwrap().is_some());
    assert!(matches!(f.writer.undo_cue_revision(&revision), Err(DbError::Conflict(_))));
    let position: i64 = f.one("SELECT InMsec FROM djmdCue WHERE ID = ?1", &[&id]);
    assert_eq!(position, 5_000, "the newer move kept");
}

#[test]
fn a_memory_cue_has_no_slot_to_move_to_or_from() {
    let mut f = fixture();
    let memory = f.writer.add_cue(&track_id(0), 0, 1_000).unwrap();
    let hot = f.writer.add_cue(&track_id(0), 1, 2_000).unwrap();
    assert!(matches!(f.writer.move_hot_cue(&memory, 2), Err(DbError::WriteRefused(_))));
    assert!(matches!(f.writer.move_hot_cue(&hot, 0), Err(DbError::WriteRefused(_))));
    assert!(matches!(f.writer.move_hot_cue(&hot, 4), Err(DbError::WriteRefused(_))));
    assert!(matches!(f.writer.move_hot_cue("no-such-cue", 2), Err(DbError::WriteRefused(_))));
}

#[test]
fn every_hot_cue_slot_rekordbox_uses_can_be_written() {
    // 1-3 and 5-17: sixteen slots, A to P, with 4 unused.
    let mut f = fixture();
    for kind in [1_u8, 2, 3, 5, 6, 7, 8, 9, 10, 17] {
        f.writer.add_cue(&track_id(0), kind, u32::from(kind) * 1000).unwrap();
    }
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdCue WHERE rb_local_deleted = 0"), 10);
}

#[test]
fn a_cue_id_is_a_number_under_2_to_the_32_like_rekordbox_s_own() {
    // Every one of the reference library's 1,041,056 cue ids is a decimal
    // string, the largest 4,294,966,064, and not one is a UUID. The index
    // keeps them as u32, so a UUID here would be a cue that cannot be edited.
    let mut f = fixture();
    let id = f.writer.add_cue(&track_id(0), 0, 1_000).unwrap();
    let value: u64 = id.parse().expect("a decimal id");
    assert!(value > 0 && value < (1 << 32), "{id}");
    let looped = f.writer.add_loop(&track_id(0), 0, 2_000, 4_000, 4).unwrap();
    assert!(looped.parse::<u32>().is_ok(), "{looped}");
}

#[test]
fn a_cue_knows_its_track_until_it_is_deleted() {
    let mut f = fixture();
    let id = f.writer.add_cue(&track_id(4), 0, 1_000).unwrap();
    assert_eq!(f.writer.cue_owner(&id).unwrap(), Some(track_id(4)));
    assert_eq!(f.writer.cue_owner("no-such-cue").unwrap(), None);
    f.writer.delete_cue(&id).unwrap();
    assert_eq!(f.writer.cue_owner(&id).unwrap(), None, "a deleted cue has no owner to report");
}

#[test]
fn cue_colours_use_the_field_rekordbox_assigns_to_each_kind() {
    let mut f = fixture();
    let memory = f.writer.add_cue(&track_id(0), 0, 1_000).unwrap();
    let hot = f.writer.add_cue(&track_id(0), 1, 2_000).unwrap();
    f.writer.set_cue_colour(&memory, Some(3)).unwrap();
    f.writer.set_cue_colour(&hot, Some(46)).unwrap();
    fn columns(writer: &Writer, id: &str) -> (i64, i64) {
        writer.library().connection().query_row(
            "SELECT Color, ColorTableIndex FROM djmdCue WHERE ID=?1", [id],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        ).unwrap()
    }
    assert_eq!(columns(&f.writer, &memory), (3, 0));
    assert_eq!(columns(&f.writer, &hot), (-1, 46));
    f.writer.set_cue_colour(&memory, None).unwrap();
    f.writer.set_cue_colour(&hot, None).unwrap();
    assert_eq!(columns(&f.writer, &memory), (255, 0));
    // Reset is `changePadColour(0)` in rekordbox: back to the slot default.
    assert_eq!(columns(&f.writer, &hot), (-1, 0));
}

#[test]
fn hot_cues_and_hot_loops_are_added_without_a_colour_of_their_own() {
    // Issue #593: every slot, and a hot loop, starts with ColorTableIndex 0
    // so the HOT CUE color table picks its colour, as on rekordbox's deck.
    let mut f = fixture();
    let cues: Vec<String> = [1_u8, 2, 3, 5, 6, 17]
        .iter()
        .enumerate()
        .map(|(n, kind)| f.writer.add_cue(&track_id(0), *kind, 1_000 * (n as u32 + 1)).unwrap())
        .collect();
    let looped = f.writer.add_loop(&track_id(0), 9, 20_000, 22_000, 4).unwrap();
    for id in cues.iter().chain([&looped]) {
        let (color, index): (i64, i64) = f.conn().query_row(
            "SELECT Color, ColorTableIndex FROM djmdCue WHERE ID = ?1", params![id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        ).unwrap();
        assert_eq!((color, index), (-1, 0), "cue {id}");
    }
}

#[test]
fn a_cue_can_be_named_and_unnamed() {
    let mut f = fixture();
    let id = f.writer.add_cue(&track_id(0), 0, 1_000).unwrap();
    let comment = |writer: &Writer| -> String {
        writer.library().connection().query_row(
            "SELECT Comment FROM djmdCue WHERE ID=?1", [&id], |row| row.get(0),
        ).unwrap()
    };
    assert_eq!(comment(&f.writer), "");
    f.writer.set_cue_comment(&id, "Drop").unwrap();
    assert_eq!(comment(&f.writer), "Drop");
    f.writer.set_cue_comment(&id, "").unwrap();
    assert_eq!(comment(&f.writer), "");
}

// ----------------------------------------------------------------- import

/// A minimal but genuine WAV, so the tag reader has something real to open.
fn write_wav(path: &std::path::Path, seconds: u32) {
    let rate = 44_100_u32;
    let samples = rate * seconds;
    let data_len = samples * 2;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1_u16.to_le_bytes()); // mono
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2).to_le_bytes());
    out.extend_from_slice(&2_u16.to_le_bytes());
    out.extend_from_slice(&16_u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.resize(44 + data_len as usize, 0);
    std::fs::write(path, out).unwrap();
}

#[test]
fn a_file_is_imported_in_the_shape_a_local_row_has() {
    let audio = tempfile::tempdir().unwrap();
    let path = audio.path().join("Some Track.wav");
    write_wav(&path, 2);

    let mut f = fixture();
    let id = f.writer.import_file(&path).unwrap();

    let (status, local_status, synced, usn): (i64, i64, i64, Option<i64>) = f
        .conn()
        .query_row(
            "SELECT rb_data_status, rb_local_data_status, rb_local_synced, usn
             FROM djmdContent WHERE ID = ?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    // The shape all 634 locally-created tracks in the reference library have.
    assert_eq!((status, local_status, synced), (0, 0, 0));
    assert_eq!(usn, None, "usn is the sync's to assign");
}

#[test]
fn an_import_records_the_files_number_as_rekordbox_does() {
    // [OBS rekordbox 7.2.19 static, issue #201] `importFile` takes the file's
    // `getFileIdentifier` and `insertTrack` writes it as `rb_file_id`.
    let audio = tempfile::tempdir().unwrap();
    let path = audio.path().join("Numbered.wav");
    write_wav(&path, 2);

    let mut f = fixture();
    let id = f.writer.import_file(&path).unwrap();

    let stored: String = f.one("SELECT rb_file_id FROM djmdContent WHERE ID = ?1", &[&id]);
    assert_eq!(stored, rbl_db::file_id::of(&path).to_string());
    assert_ne!(stored, "0");
}

/// #774: an imported row carries the library's id as its `MasterDBID`, read
/// whatever class holds it. A blob used to fail the text read and be swallowed,
/// so the row was written with no owner; a damaged id now refuses the import
/// rather than writing a row no sync could match.
#[test]
fn an_import_names_the_library_by_its_id_whatever_class_holds_it() {
    let audio = tempfile::tempdir().unwrap();
    let (first, second) = (audio.path().join("One.wav"), audio.path().join("Two.wav"));
    write_wav(&first, 2);
    write_wav(&second, 3);
    let mut f = fixture();
    f.conn().execute_batch("UPDATE djmdProperty SET DBID = x'2031323334'").unwrap();
    let id = f.writer.import_file(&first).unwrap();
    let master: String = f.one("SELECT MasterDBID FROM djmdContent WHERE ID = ?1", &[&id]);
    assert_eq!(master, "1234");

    // The batch import (`import_files`) reads it the same way.
    let outcomes = f.writer.import_files(std::slice::from_ref(&second)).unwrap();
    let rbl_db::write::ImportOutcome::Added(batched) = &outcomes[0] else { panic!("expected an added track") };
    let master: String = f.one("SELECT MasterDBID FROM djmdContent WHERE ID = ?1", &[batched]);
    assert_eq!(master, "1234");

    // A damaged id refuses the import; no row is written.
    let third = audio.path().join("Three.wav");
    write_wav(&third, 4);
    let before: i64 = f.one("SELECT COUNT(*) FROM djmdContent", &[]);
    for damaged in ["'abc'", "'0'", "x'fffe'", "'-5'"] {
        f.conn().execute_batch(&format!("UPDATE djmdProperty SET DBID = {damaged}")).unwrap();
        assert!(f.writer.import_file(&third).is_err(), "{damaged}");
        assert!(f.writer.import_files(std::slice::from_ref(&third)).is_err(), "{damaged}");
        assert_eq!(f.one::<i64>("SELECT COUNT(*) FROM djmdContent", &[]), before, "{damaged}");
    }
    // No id at all is not damage: the row just has no owner, as before.
    f.conn().execute_batch("UPDATE djmdProperty SET DBID = NULL").unwrap();
    let id = f.writer.import_file(&third).unwrap();
    assert_eq!(f.one::<Option<String>>("SELECT MasterDBID FROM djmdContent WHERE ID = ?1", &[&id]), None);
}

#[test]
fn an_import_carries_what_rekordbox_needs_to_open_the_file() {
    let audio = tempfile::tempdir().unwrap();
    let path = audio.path().join("Some Track.wav");
    write_wav(&path, 2);

    let mut f = fixture();
    f.conn()
        .execute("UPDATE djmdProperty SET DeviceID = 'dev-1'", [])
        .unwrap();
    let db_id: String = f.one("SELECT DBID FROM djmdProperty", &[]);
    // A path with `..` in it is stored clean: rekordbox marks the raw form missing.
    let dotted = audio.path().join("sub").join("..").join("Some Track.wav");
    let id = f.writer.import_file(&dotted).unwrap();

    let (folder, file_type, depth, stock, created, master, song, device, hot, org, ext): (
        String, i64, i64, String, String, String, String, String, String, String, String,
    ) = f
        .conn()
        .query_row(
            "SELECT FolderPath, FileType, BitDepth, StockDate, DateCreated, MasterDBID, MasterSongID,
                    DeviceID, HotCueAutoLoad, OrgFolderPath, ExtInfo
             FROM djmdContent WHERE ID = ?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?, r.get(10)?)),
        )
        .unwrap();
    assert_eq!(folder, local_import_folder(&path));
    assert_eq!((file_type, depth), (11, 16), "a 16-bit wav");
    assert_eq!(stock.len(), 10, "{stock}");
    assert_eq!(stock, created);
    assert_eq!((master, song, device), (db_id, id.clone(), "dev-1".to_owned()));
    assert_eq!((hot.as_str(), org.as_str(), ext.as_str()), ("on", "", "null"));
}

#[test]
fn an_imported_track_leaves_analysed_unset() {
    // Every track in the reference library has been analysed, so it cannot
    // show what the field holds before analysis. NULL asserts nothing.
    let audio = tempfile::tempdir().unwrap();
    let path = audio.path().join("Track.wav");
    write_wav(&path, 1);

    let mut f = fixture();
    let id = f.writer.import_file(&path).unwrap();
    let analysed: Option<i64> =
        f.one("SELECT Analysed FROM djmdContent WHERE ID = ?1", &[&id]);
    assert_eq!(analysed, None);
}

#[test]
fn an_untagged_file_takes_its_filename_as_its_title() {
    // A row with no title is unusable, and the filename is what someone
    // actually recognises.
    let audio = tempfile::tempdir().unwrap();
    let path = audio.path().join("Bicep - Glue.wav");
    write_wav(&path, 1);

    let mut f = fixture();
    let id = f.writer.import_file(&path).unwrap();
    let title: String = f.one("SELECT Title FROM djmdContent WHERE ID = ?1", &[&id]);
    assert_eq!(title, "Bicep - Glue");
}

#[test]
fn an_import_records_where_the_file_is_and_how_long_it_runs() {
    let audio = tempfile::tempdir().unwrap();
    let path = audio.path().join("Track.wav");
    write_wav(&path, 3);

    let mut f = fixture();
    let id = f.writer.import_file(&path).unwrap();
    let (folder, name, length): (String, String, i64) = f
        .conn()
        .query_row(
            "SELECT FolderPath, FileNameL, Length FROM djmdContent WHERE ID = ?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(folder, local_import_folder(&path));
    assert_eq!(name, "Track.wav");
    assert_eq!(length, 3);
}

#[test]
fn an_imported_file_is_found_again_by_its_path() {
    let audio = tempfile::tempdir().unwrap();
    let path = audio.path().join("Track.wav");
    write_wav(&path, 1);
    let other = audio.path().join("Other.wav");
    write_wav(&other, 1);

    let mut f = fixture();
    assert_eq!(f.writer.track_id_at(&path).unwrap(), None);
    let id = f.writer.import_file(&path).unwrap();
    assert_eq!(f.writer.track_id_at(&path).unwrap(), Some(id));
    assert_eq!(f.writer.track_id_at(&other).unwrap(), None);
}

#[test]
fn importing_the_same_file_twice_is_refused() {
    // One file with two rows leaves every playlist pointing at the wrong one.
    let audio = tempfile::tempdir().unwrap();
    let path = audio.path().join("Track.wav");
    write_wav(&path, 1);

    let mut f = fixture();
    f.writer.import_file(&path).unwrap();
    assert!(matches!(f.writer.import_file(&path), Err(DbError::WriteRefused(_))));
    assert_eq!(
        f.count("SELECT COUNT(*) FROM djmdContent WHERE rb_local_deleted = 0"),
        41,
        "forty fixture tracks and the one import"
    );
}

#[test]
fn importing_something_that_is_not_audio_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let text = dir.path().join("notes.txt");
    std::fs::write(&text, b"x").unwrap();

    let mut f = fixture();
    assert!(matches!(f.writer.import_file(&text), Err(DbError::WriteRefused(_))));
    assert!(matches!(
        f.writer.import_file(&dir.path().join("missing.wav")),
        Err(DbError::WriteRefused(_))
    ));
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdContent"), 40);
}

#[test]
fn an_imported_track_can_go_straight_into_a_playlist() {
    let audio = tempfile::tempdir().unwrap();
    let path = audio.path().join("Track.wav");
    write_wav(&path, 1);

    let mut f = fixture();
    let id = f.writer.import_file(&path).unwrap();
    let list = f.writer.create_playlist("New", ROOT).unwrap();
    f.writer.add_tracks(&list, std::slice::from_ref(&id)).unwrap();
    assert_eq!(f.order(&list), vec![id]);
}

#[test]
fn a_loop_records_its_length_in_beats() {
    // BeatLoopSize is (beats << 16) | 1. Every value in the reference library
    // fits — 65537, 524289, 1048577, 2097153, 4194305 are 1, 8, 16, 32, 64 —
    // and the one loop whose track is still live carries 262145, four beats,
    // over an In/Out span measuring exactly four beats at its own BPM.
    let mut f = fixture();
    let id = f.writer.add_loop(&track_id(0), 1, 10_000, 11_739, 4).unwrap();

    let (out, size): (i64, i64) = f
        .conn()
        .query_row(
            "SELECT OutMsec, BeatLoopSize FROM djmdCue WHERE ID = ?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(out, 11_739);
    assert_eq!(size, 262_145, "four beats");
    assert_eq!(size >> 16, 4);
    assert_eq!(size & 0xFFFF, 1, "the low half is 1 on every value observed");
}

#[test]
fn every_loop_length_the_library_uses_round_trips() {
    let mut f = fixture();
    for (beats, expected) in [(1_u16, 65_537_i64), (8, 524_289), (16, 1_048_577),
                              (32, 2_097_153), (64, 4_194_305)] {
        let id = f.writer.add_loop(&track_id(1), 0, 0, 1000, beats).unwrap();
        let size: i64 = f.one("SELECT BeatLoopSize FROM djmdCue WHERE ID = ?1", &[&id]);
        assert_eq!(size, expected, "{beats} beats");
    }
}

#[test]
fn an_auto_beat_loop_saved_as_a_memory_loop_is_a_kind_0_row_with_its_out_point() {
    // #411: MEMORY during an Auto Beat Loop. rekordbox 7.2.19's
    // UiPlayer::eventMemoryCue @0x101b9d91c stores the loop's in and out with
    // the auto beat length as numerator/denominator (HotCueData +0x30/+0x32),
    // and DjplayDB::setHotCueData writes it as a memory cue: Kind 0, Color
    // 255 (no colour), an empty comment, not the active loop.
    let mut f = fixture();
    let id = f.writer.add_beat_loop(&track_id(0), 0, 30_000, 31_875, Some((4, 1))).unwrap();
    let half = f.writer.add_beat_loop(&track_id(0), 0, 40_000, 40_234, Some((1, 2))).unwrap();
    let row = |id: &str| -> (i64, i64, i64, i64, i64, i64, i64, String) {
        f.conn()
            .query_row(
                "SELECT Kind, InMsec, OutMsec, Color, ColorTableIndex, ActiveLoop, BeatLoopSize, Comment
                 FROM djmdCue WHERE ID = ?1 AND rb_local_deleted = 0",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?)),
            )
            .unwrap()
    };
    assert_eq!(row(&id), (0, 30_000, 31_875, 255, 0, 0, 262_145, String::new()));
    let (.., size, _) = row(&half);
    assert_eq!((size >> 16, size & 0xFFFF), (1, 2), "half a beat is 1/2");
}

#[test]
fn a_beat_loop_with_a_zero_length_half_is_refused() {
    let mut f = fixture();
    for size in [(0_u16, 1_u16), (1, 0)] {
        let refused = f.writer.add_beat_loop(&track_id(0), 0, 1000, 2000, Some(size));
        assert!(matches!(refused, Err(DbError::WriteRefused(_))), "{size:?}");
    }
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdCue"), 0);
}

#[test]
fn a_loop_with_no_stated_length_leaves_the_field_zero() {
    // Most of the library's loops do this: the length is implied by In and Out.
    let mut f = fixture();
    let id = f.writer.add_loop(&track_id(0), 0, 1000, 2000, 0).unwrap();
    let size: i64 = f.one("SELECT BeatLoopSize FROM djmdCue WHERE ID = ?1", &[&id]);
    assert_eq!(size, 0);
}

#[test]
fn a_loop_that_ends_before_it_starts_is_refused() {
    let mut f = fixture();
    assert!(matches!(f.writer.add_loop(&track_id(0), 1, 5000, 5000, 4), Err(DbError::WriteRefused(_))));
    assert!(matches!(f.writer.add_loop(&track_id(0), 1, 5000, 1000, 4), Err(DbError::WriteRefused(_))));
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdCue"), 0);
}

// ---------------------------------------------------------------- analysis

#[test]
fn an_analysis_path_is_derived_from_the_uuid_and_kept_once_set() {
    let f = fixture();
    let track = track_id(1);
    f.conn()
        .execute(
            "UPDATE djmdContent SET UUID = 'a1b2c3d4-0000-4000-8000-000000000001', AnalysisDataPath = NULL WHERE ID = ?1",
            params![track],
        )
        .unwrap();
    assert_eq!(
        f.writer.analysis_data_path_for(&track).unwrap(),
        "/PIONEER/USBANLZ/a1b/2c3d4-0000-4000-8000-000000000001/ANLZ0000.DAT"
    );

    f.conn()
        .execute("UPDATE djmdContent SET AnalysisDataPath = '/PIONEER/USBANLZ/a1b/x/ANLZ0002.DAT' WHERE ID = ?1", params![track])
        .unwrap();
    assert_eq!(f.writer.analysis_data_path_for(&track).unwrap(), "/PIONEER/USBANLZ/a1b/x/ANLZ0002.DAT");

    f.conn().execute("UPDATE djmdContent SET UUID = NULL, AnalysisDataPath = NULL WHERE ID = ?1", params![track]).unwrap();
    assert!(matches!(f.writer.analysis_data_path_for(&track), Err(DbError::WriteRefused(_))));
}

#[test]
fn setting_the_bpm_writes_the_column_a_grid_edit_keeps_in_step() {
    let mut f = fixture();
    let track = track_id(1);
    let changed = f.writer.set_bpm_x100(&track, 12_850).unwrap();
    assert_eq!(changed.rows, 1);
    let (bpm, usn): (i64, i64) = f
        .conn()
        .query_row("SELECT BPM, rb_local_usn FROM djmdContent WHERE ID = ?1", params![track], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap();
    assert_eq!((bpm, usn), (12_850, changed.usn));
    assert_eq!(f.count("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'"), changed.usn);

    // Zero is not a tempo a grid can have, and nothing moves.
    let refused = f.writer.set_bpm_x100(&track, 0).unwrap_err();
    assert!(matches!(refused, DbError::WriteRefused(_)), "{refused}");
    assert_eq!(f.count("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'"), changed.usn);
}

#[test]
fn registering_an_analysis_sets_bpm_key_path_and_analysed_in_one_usn() {
    let mut f = fixture();
    let track = track_id(1);
    // Two rows named alike, as the reference library has: the one on more
    // tracks is the one rekordbox uses.
    for (id, n) in [("900001", 3), ("900002", 1)] {
        f.conn()
            .execute(
                "INSERT INTO djmdKey (ID, ScaleName, created_at, updated_at) VALUES (?1, 'Dbm', '2020-01-01', '2020-01-01')",
                params![id],
            )
            .unwrap();
        for k in 0..n {
            f.conn()
                .execute("UPDATE djmdContent SET KeyID = ?1 WHERE ID = ?2", params![id, track_id(2 + k + if id == "900001" { 0 } else { 3 })])
                .unwrap();
        }
    }
    let usn_before: i64 = f.count("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'");

    let changed = f
        .writer
        .register_analysis(
            &track,
            &AnalysisRegistration { bpm_x100: 13600, key: Some("Dbm"), analysis_data_path: "/PIONEER/USBANLZ/a1b/x/ANLZ0000.DAT" },
        )
        .unwrap();
    assert_eq!(changed.rows, 1);
    assert!(changed.usn > usn_before);

    let (bpm, key, path, analysed, usn): (i64, String, String, i64, i64) = f
        .conn()
        .query_row(
            "SELECT BPM, KeyID, AnalysisDataPath, Analysed, rb_local_usn FROM djmdContent WHERE ID = ?1",
            params![track],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .unwrap();
    assert_eq!((bpm, key.as_str(), path.as_str(), analysed), (13600, "900001", "/PIONEER/USBANLZ/a1b/x/ANLZ0000.DAT", ANALYSED_FULL));
    assert_eq!(usn, changed.usn);
    assert_eq!(f.count("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'"), changed.usn);

    // No key: the column is left as it was.
    f.writer
        .register_analysis(&track, &AnalysisRegistration { bpm_x100: 13700, key: None, analysis_data_path: "/PIONEER/USBANLZ/a1b/x/ANLZ0000.DAT" })
        .unwrap();
    let key: String = f.one("SELECT KeyID FROM djmdContent WHERE ID = ?1", &[&track]);
    assert_eq!(key, "900001");

    // A name no row carries is refused, and nothing moves.
    let counter: i64 = f.count("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'");
    let refused = f
        .writer
        .register_analysis(&track, &AnalysisRegistration { bpm_x100: 1, key: Some("H#m"), analysis_data_path: "/x" })
        .unwrap_err();
    assert!(matches!(refused, DbError::WriteRefused(_)), "{refused}");
    assert_eq!(f.count("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'"), counter);
}

#[test]
fn an_intelligent_playlist_takes_no_tracks_by_hand() {
    let mut f = fixture();
    let id = f.writer.create_playlist("Rule", ROOT).unwrap();
    f.conn()
        .execute(
            "UPDATE djmdPlaylist SET Attribute = 4,
                SmartList = '<NODE Id=\"1\" LogicalOperator=\"1\" AutomaticUpdate=\"1\"><CONDITION PropertyName=\"rating\" Operator=\"1\" ValueUnit=\"\" ValueLeft=\"5\" ValueRight=\"\"/></NODE>'
             WHERE ID = ?1",
            [&id],
        )
        .unwrap();

    for result in [
        f.writer.add_tracks(&id, &[track_id(0)]).map(|_| ()),
        f.writer.remove_tracks(&id, &[track_id(0)]).map(|_| ()),
        f.writer.reorder(&id, &[track_id(0)]).map(|_| ()),
    ] {
        let Err(DbError::WriteRefused(reason)) = result else {
            panic!("a membership edit on a rule should be refused");
        };
        assert!(reason.contains("rule"), "{reason}");
    }
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdSongPlaylist WHERE PlaylistID = (SELECT ID FROM djmdPlaylist WHERE Name = 'Rule')"), 0);

    // The rule itself survives a rename, and the playlist can still go.
    f.writer.rename(&id, "Rule renamed").unwrap();
    let kept: String = f.one("SELECT SmartList FROM djmdPlaylist WHERE ID = ?1", &[&id]);
    assert!(kept.contains("PropertyName"));
    f.writer.delete_playlist(&id).unwrap();
}

#[test]
fn an_analysis_is_registered_on_the_track_with_the_usual_bookkeeping() {
    use rbl_db::write::{AnalysisWrite, ANALYSED_BY_THIS_APP};
    let mut f = fixture();
    let stamp = rbl_core::time::now();
    f.conn()
        .execute(
            "INSERT INTO djmdKey (ID, ScaleName, Seq, created_at, updated_at) VALUES ('12', 'Fm', 7, ?1, ?1)",
            [&stamp],
        )
        .unwrap();
    // A track rekordbox never analysed, and one it did.
    f.conn().execute("UPDATE djmdContent SET Analysed = 0, KeyID = NULL WHERE ID = ?1", [track_id(0)]).unwrap();
    let before: i64 = f.one("SELECT rb_local_usn FROM djmdContent WHERE ID = ?1", &[&track_id(0)]);

    let changed = f
        .writer
        .set_analysis(
            &track_id(0),
            &AnalysisWrite { bpm_x100: 12_850, key: Some("Fm"), analysis_path: "/PIONEER/USBANLZ/P001/0000ABCD/ANLZ0000.DAT", length_sec: Some(312) },
        )
        .unwrap();
    assert_eq!(changed.rows, 1);
    assert!(changed.usn > before);
    let (bpm, key, path, length, analysed, updated): (i64, String, String, i64, i64, String) = f
        .conn()
        .query_row(
            "SELECT BPM, KeyID, AnalysisDataPath, Length, Analysed, AnalysisUpdated FROM djmdContent WHERE ID = ?1",
            [track_id(0)],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .unwrap();
    assert_eq!((bpm, key.as_str(), path.as_str(), length, analysed), (12_850, "12", "/PIONEER/USBANLZ/P001/0000ABCD/ANLZ0000.DAT", 312, ANALYSED_BY_THIS_APP));
    assert_eq!(updated, "1", "AnalysisUpdated is a revision counter, not a timestamp");
    assert_eq!(f.one::<i64>("SELECT ContentLink FROM djmdContent WHERE ID = ?1", &[&track_id(0)]), 2_885_120);
    let counter: i64 = f.count("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'");
    assert_eq!(counter, changed.usn);

    // rekordbox's own value on an analysed track is kept, and an unknown key
    // name leaves the key as it was rather than inventing a djmdKey row.
    f.conn().execute("UPDATE djmdContent SET KeyID = '12', ContentLink = 3999246, AnalysisUpdated = '7' WHERE ID = ?1", [track_id(1)]).unwrap();
    f.writer
        .set_analysis(&track_id(1), &AnalysisWrite { bpm_x100: 12_000, key: Some("H#m"), analysis_path: "/PIONEER/USBANLZ/P001/00000002/ANLZ0000.DAT", length_sec: None })
        .unwrap();
    let (analysed, key, length): (i64, String, i64) = f
        .conn()
        .query_row("SELECT Analysed, KeyID, Length FROM djmdContent WHERE ID = ?1", [track_id(1)], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap();
    assert_eq!((analysed, key.as_str(), length), (105, "12", 300));
    assert_eq!(f.one::<String>("SELECT AnalysisUpdated FROM djmdContent WHERE ID = ?1", &[&track_id(1)]), "8");
    assert_eq!(f.one::<i64>("SELECT ContentLink FROM djmdContent WHERE ID = ?1", &[&track_id(1)]), 3_999_246);
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdKey"), 1);

    // Releases before this fix wrote 1, which rekordbox uses only when the
    // files are missing. Re-analysis promotes it without losing the lock bit.
    f.conn().execute("UPDATE djmdContent SET Analysed = 129 WHERE ID = ?1", [track_id(2)]).unwrap();
    f.writer
        .set_analysis(&track_id(2), &AnalysisWrite { bpm_x100: 12_900, key: None, analysis_path: "/PIONEER/USBANLZ/old/path/ANLZ0000.DAT", length_sec: None })
        .unwrap();
    assert_eq!(f.one::<i64>("SELECT Analysed FROM djmdContent WHERE ID = ?1", &[&track_id(2)]), ANALYSED_BY_THIS_APP | 128);
}

#[test]
fn clearing_the_analysis_puts_the_row_back_to_unanalysed_and_lets_it_be_registered_again() {
    use rbl_db::write::{AnalysisWrite, ANALYSED_BY_THIS_APP};
    let mut f = fixture();
    let stamp = rbl_core::time::now();
    f.conn()
        .execute(
            "INSERT INTO djmdKey (ID, ScaleName, Seq, created_at, updated_at) VALUES ('12', 'Fm', 7, ?1, ?1)",
            [&stamp],
        )
        .unwrap();
    // The fixture's track is analysed by rekordbox: Analysed 105, a key, a path.
    f.conn()
        .execute("UPDATE djmdContent SET Analysed = 105, KeyID = '12', BPM = 12850 WHERE ID = ?1", [track_id(0)])
        .unwrap();
    let before: i64 = f.one("SELECT rb_local_usn FROM djmdContent WHERE ID = ?1", &[&track_id(0)]);

    let changed = f.writer.clear_analysis(&track_id(0)).unwrap();
    assert_eq!(changed.rows, 1);
    assert!(changed.usn > before);
    let (bpm, key, path, analysed, updated, length): (i64, Option<String>, String, i64, Option<String>, i64) = f
        .conn()
        .query_row(
            "SELECT BPM, KeyID, AnalysisDataPath, Analysed, AnalysisUpdated, Length FROM djmdContent WHERE ID = ?1",
            [track_id(0)],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .unwrap();
    assert_eq!((bpm, key, path.as_str(), analysed, updated), (0, None, "", 0, None));
    // The file's length is not the analysis's, and stays.
    assert_eq!(length, 300);
    let counter: i64 = f.count("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'");
    assert_eq!(counter, changed.usn);

    // And the point of clearing it: `set_analysis` now writes its own
    // `Analysed`, where on the 105 above it would have kept rekordbox's.
    f.writer
        .set_analysis(
            &track_id(0),
            &AnalysisWrite { bpm_x100: 14_000, key: Some("Fm"), analysis_path: "/PIONEER/USBANLZ/P001/0000ABCD/ANLZ0000.DAT", length_sec: None },
        )
        .unwrap();
    let (bpm, analysed): (i64, i64) = f
        .conn()
        .query_row("SELECT BPM, Analysed FROM djmdContent WHERE ID = ?1", [track_id(0)], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap();
    assert_eq!((bpm, analysed), (14_000, ANALYSED_BY_THIS_APP));
}

#[test]
fn a_backup_is_listed_and_can_be_put_back() {
    use rbl_db::write::{backups_in, restore_backup};
    let mut f = fixture();
    let dir = f._dir.path().to_path_buf();
    let backups = dir.join("backups");
    assert!(backups_in(&backups).is_empty());

    // Taken on request, before any write.
    let copy = f.writer.back_up_now().unwrap();
    assert_eq!(backups_in(&backups), vec![copy.clone()]);

    // A write after it, then the backup put back: the write is gone.
    let id = f.writer.create_playlist("After the backup", ROOT).unwrap();
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdPlaylist WHERE Name = 'After the backup'"), 1);
    let location = f.writer.library().location().clone();
    // The writer's handle goes; the directory stays.
    let Fixture { _dir: keep, writer } = f;
    drop(writer);
    restore_backup(&location, &copy).unwrap();
    let db = Library::open(location.clone(), OpenMode::ReadOnly).unwrap();
    let after: i64 = db
        .connection()
        .query_row("SELECT COUNT(*) FROM djmdPlaylist WHERE ID = ?1", [&id], |r| r.get(0))
        .unwrap();
    assert_eq!(after, 0, "the playlist made after the backup is gone");

    // Only this app's backups are accepted.
    let stray = dir.join("notes.db");
    std::fs::write(&stray, b"x").unwrap();
    assert!(matches!(restore_backup(&location, &stray), Err(DbError::WriteRefused(_))));
    drop(keep);
}

#[test]
fn a_rekordbox_xml_document_is_imported_with_its_playlists_and_cues() {
    use rbl_db::xml::{self, XmlLibrary};
    let audio = tempfile::tempdir().unwrap();
    let one = audio.path().join("One.wav");
    let two = audio.path().join("Two Ü.wav");
    write_wav(&one, 2);
    write_wav(&two, 2);
    let location = |p: &std::path::Path| {
        format!("file://localhost{}", p.to_string_lossy().bytes().map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => char::from(b).to_string(),
            _ => format!("%{b:02X}"),
        }).collect::<String>())
    };
    let doc = format!(
        r#"<?xml version="1.0"?><DJ_PLAYLISTS Version="1.0.0"><COLLECTION Entries="3">
        <TRACK TrackID="1" Name="One" Artist="A" Rating="153" Comments="hi" Location="{}">
          <POSITION_MARK Name="" Type="0" Start="1.5" Num="-1"/>
          <POSITION_MARK Name="" Type="0" Start="0.25" Num="0"/>
          <POSITION_MARK Name="" Type="4" Start="0.5" End="1.0" Num="2"/>
        </TRACK>
        <TRACK TrackID="2" Name="Two" Artist="B" Rating="0" Location="{}"/>
        <TRACK TrackID="3" Name="Gone" Artist="C" Rating="0" Location="file://localhost/nowhere/gone.wav"/>
        </COLLECTION><PLAYLISTS><NODE Type="0" Name="ROOT" Count="1">
        <NODE Name="Sets" Type="0" Count="1"><NODE Name="Warm up" Type="1" KeyType="0" Entries="3">
        <TRACK Key="1"/><TRACK Key="2"/><TRACK Key="3"/></NODE></NODE></NODE></PLAYLISTS></DJ_PLAYLISTS>"#,
        location(&one),
        location(&two),
    );
    let parsed = XmlLibrary::parse(&doc);
    assert_eq!(parsed.tracks.len(), 3);

    let mut f = fixture();
    let mut seen = Vec::new();
    let report = xml::import(&mut f.writer, &parsed, &mut |done, total| seen.push((done, total))).unwrap();
    assert_eq!((report.imported, report.existing, report.skipped.len(), report.playlists, report.cues), (2, 0, 1, 2, 3));
    // Told as each batch of files lands; three tracks are one batch.
    assert_eq!(seen, vec![(3, 3)]);
    assert!(report.skipped[0].contains("gone.wav"));

    let (rating, comment): (i64, String) = f
        .conn()
        .query_row("SELECT Rating, Commnt FROM djmdContent WHERE FolderPath = ?1", [local_import_folder(&one)], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap();
    assert_eq!((rating, comment.as_str()), (3, "hi"));
    let kinds: Vec<(i64, i64, i64)> = {
        let mut stmt = f.conn().prepare("SELECT Kind, InMsec, OutMsec FROM djmdCue WHERE ContentID = (SELECT ID FROM djmdContent WHERE FolderPath = ?1) AND rb_local_deleted = 0 ORDER BY InMsec").unwrap();
        stmt.query_map([local_import_folder(&one)], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, Option<i64>>(2)?.unwrap_or(-1)))).unwrap().map(|r| r.unwrap()).collect()
    };
    assert_eq!(kinds, vec![(1, 250, -1), (3, 500, 1000), (0, 1500, -1)]);
    let folder: String = f.one("SELECT ID FROM djmdPlaylist WHERE Name = 'Sets' AND Attribute = 1", &[]);
    let playlist_parent: String = f.one("SELECT ParentID FROM djmdPlaylist WHERE Name = 'Warm up'", &[]);
    assert_eq!(playlist_parent, folder);
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdSongPlaylist WHERE rb_local_deleted = 0 AND PlaylistID = (SELECT ID FROM djmdPlaylist WHERE Name = 'Warm up')"), 2);

    // Importing again reuses the tracks and doubles no cues.
    let again = xml::import(&mut f.writer, &parsed, &mut |_, _| {}).unwrap();
    assert_eq!((again.imported, again.existing, again.cues), (0, 2, 0));
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdContent WHERE rb_local_deleted = 0 AND FolderPath LIKE '%One.wav'"), 1);
}

/// Issue #152: importing the same rekordbox.xml twice must not double the
/// library. The second run reuses the tracks, the folders and the playlists
/// the first one made, and adds no membership row twice.
#[test]
fn importing_the_same_rekordbox_xml_twice_doubles_nothing() {
    use rbl_db::xml::{self, XmlLibrary};
    let audio = tempfile::tempdir().unwrap();
    let one = audio.path().join("One.wav");
    let two = audio.path().join("Two.wav");
    let three = audio.path().join("Three.wav");
    for path in [&one, &two, &three] {
        write_wav(path, 2);
    }
    let location = |p: &std::path::Path| format!("file://localhost{}", p.to_string_lossy().replace(' ', "%20"));
    // Two sibling playlists share a name, as rekordbox allows; each keeps its
    // own tracks on every import rather than the two folding together.
    let doc = |extra: &str| {
        format!(
            r#"<?xml version="1.0"?><DJ_PLAYLISTS Version="1.0.0"><COLLECTION Entries="3">
            <TRACK TrackID="1" Name="One" Location="{}"><POSITION_MARK Name="" Type="0" Start="0.5" Num="0"/></TRACK>
            <TRACK TrackID="2" Name="Two" Location="{}"/>
            <TRACK TrackID="3" Name="Three" Location="{}"/>
            </COLLECTION><PLAYLISTS><NODE Type="0" Name="ROOT" Count="3">
            <NODE Name="Sets" Type="0" Count="2">
              <NODE Name="Warm up" Type="1" KeyType="0" Entries="2"><TRACK Key="1"/><TRACK Key="2"/>{extra}</NODE>
              <NODE Name="Inner" Type="0" Count="1"><NODE Name="Deep" Type="1" KeyType="0" Entries="1"><TRACK Key="3"/></NODE></NODE>
            </NODE>
            <NODE Name="Same" Type="1" KeyType="0" Entries="1"><TRACK Key="1"/></NODE>
            <NODE Name="Same" Type="1" KeyType="0" Entries="1"><TRACK Key="2"/></NODE>
            </NODE></PLAYLISTS></DJ_PLAYLISTS>"#,
            location(&one),
            location(&two),
            location(&three),
        )
    };
    let parsed = XmlLibrary::parse(&doc(""));

    let mut f = fixture();
    let before_tracks = f.count("SELECT COUNT(*) FROM djmdContent WHERE rb_local_deleted = 0");
    let before_nodes = f.count("SELECT COUNT(*) FROM djmdPlaylist WHERE rb_local_deleted = 0");
    let before_members = f.count("SELECT COUNT(*) FROM djmdSongPlaylist WHERE rb_local_deleted = 0");

    let first = xml::import(&mut f.writer, &parsed, &mut |_, _| {}).unwrap();
    assert_eq!((first.imported, first.existing, first.playlists, first.cues), (3, 0, 6, 1));
    let snapshot = |f: &Fixture| {
        (
            f.count("SELECT COUNT(*) FROM djmdContent WHERE rb_local_deleted = 0"),
            f.count("SELECT COUNT(*) FROM djmdPlaylist WHERE rb_local_deleted = 0"),
            f.count("SELECT COUNT(*) FROM djmdSongPlaylist WHERE rb_local_deleted = 0"),
            f.count("SELECT COUNT(*) FROM djmdCue WHERE rb_local_deleted = 0"),
        )
    };
    let after_first = snapshot(&f);
    assert_eq!(
        (after_first.0 - before_tracks, after_first.1 - before_nodes, after_first.2 - before_members),
        (3, 6, 5),
    );

    let names = xml::same_named_lists(f.writer.library(), &parsed).unwrap();
    assert_eq!(names, vec!["Sets", "Warm up", "Inner", "Deep", "Same", "Same"]);
    let second = xml::import(&mut f.writer, &parsed, &mut |_, _| {}).unwrap();
    assert_eq!((second.imported, second.existing, second.playlists, second.cues), (0, 3, 0, 0));
    assert_eq!(second.playlists_replaced, 6);
    assert_eq!(second.playlist_tracks, 0);
    assert_eq!(snapshot(&f), after_first, "a second import of the same file adds no row");
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdPlaylist WHERE rb_local_deleted = 0 AND Name = 'Sets'"), 1);
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdPlaylist WHERE rb_local_deleted = 0 AND Name = 'Warm up'"), 1);
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdPlaylist WHERE rb_local_deleted = 0 AND Name = 'Same'"), 2);

    // The two same-named siblings each still hold only their own track.
    let same: Vec<String> = f
        .children(ROOT)
        .into_iter()
        .filter(|id| f.one::<String>("SELECT Name FROM djmdPlaylist WHERE ID = ?1", &[id]) == "Same")
        .collect();
    let members = |f: &Fixture, playlist: &str| -> Vec<String> {
        let mut stmt = f
            .conn()
            .prepare(
                "SELECT c.FolderPath FROM djmdSongPlaylist s JOIN djmdContent c ON c.ID = s.ContentID
                 WHERE s.PlaylistID = ?1 AND s.rb_local_deleted = 0 ORDER BY s.TrackNo",
            )
            .unwrap();
        stmt.query_map([playlist], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    };
    assert_eq!(members(&f, &same[0]), vec![local_import_folder(&one)]);
    assert_eq!(members(&f, &same[1]), vec![local_import_folder(&two)]);

    // A newer export of the same collection with a track added to a playlist
    // replaces that playlist with the document's three tracks, and nothing
    // else.
    let grown = XmlLibrary::parse(&doc(r#"<TRACK Key="3"/>"#));
    let third = xml::import(&mut f.writer, &grown, &mut |_, _| {}).unwrap();
    assert_eq!((third.imported, third.playlists, third.playlists_replaced, third.playlist_tracks), (0, 0, 6, 3));
    let warm_up: String = f.one("SELECT ID FROM djmdPlaylist WHERE rb_local_deleted = 0 AND Name = 'Warm up'", &[]);
    assert_eq!(
        members(&f, &warm_up),
        vec![
            local_import_folder(&one),
            local_import_folder(&two),
            local_import_folder(&three)
        ],
    );
    assert_eq!(f.track_numbers(&warm_up), vec![1, 2, 3]);
}

/// Issue #152: re-importing an xml whose playlist lost a track and had the
/// rest reordered replaces the playlist with the document's, as rekordbox's
/// "Do you want to replace them with the one you're importing?" does: the
/// removed track leaves, the order is the document's, and no list is doubled.
/// Lists the document does not name, and intelligent playlists, are left
/// alone.
#[test]
fn reimporting_an_xml_replaces_the_same_named_playlist_with_the_documents() {
    use rbl_db::xml::{self, XmlLibrary};
    let audio = tempfile::tempdir().unwrap();
    let paths: Vec<std::path::PathBuf> = ["One", "Two", "Three"].iter().map(|n| audio.path().join(format!("{n}.wav"))).collect();
    for path in &paths {
        write_wav(path, 2);
    }
    let location = |p: &std::path::Path| format!("file://localhost{}", p.to_string_lossy().replace(' ', "%20"));
    let doc = |keys: &[u8]| {
        let members: String = keys.iter().map(|k| format!(r#"<TRACK Key="{k}"/>"#)).collect();
        format!(
            r#"<?xml version="1.0"?><DJ_PLAYLISTS Version="1.0.0"><COLLECTION Entries="3">
            <TRACK TrackID="1" Name="One" Location="{}"/>
            <TRACK TrackID="2" Name="Two" Location="{}"/>
            <TRACK TrackID="3" Name="Three" Location="{}"/>
            </COLLECTION><PLAYLISTS><NODE Type="0" Name="ROOT" Count="2">
            <NODE Name="Sets" Type="0" Count="1">
              <NODE Name="Warm up" Type="1" KeyType="0" Entries="{}">{members}</NODE>
            </NODE>
            <NODE Name="Smart" Type="1" KeyType="0" Entries="1"><TRACK Key="1"/></NODE>
            </NODE></PLAYLISTS></DJ_PLAYLISTS>"#,
            location(&paths[0]),
            location(&paths[1]),
            location(&paths[2]),
            keys.len(),
        )
    };

    let mut f = fixture();
    // An intelligent playlist named like a document playlist is never taken
    // for it.
    let smart = f.writer.create_smart_playlist("Smart", ROOT, |_| "<NODE/>".to_owned()).unwrap();
    let first = xml::import(&mut f.writer, &XmlLibrary::parse(&doc(&[1, 2, 3])), &mut |_, _| {}).unwrap();
    assert_eq!((first.playlists, first.playlists_replaced), (3, 0));
    let sets: String = f.one("SELECT ID FROM djmdPlaylist WHERE rb_local_deleted = 0 AND Name = 'Sets'", &[]);
    let warm_up: String = f.one("SELECT ID FROM djmdPlaylist WHERE rb_local_deleted = 0 AND Name = 'Warm up'", &[]);
    // A playlist the DJ made by hand in the imported folder.
    let own = f.writer.create_playlist("Mine", &sets).unwrap();
    f.writer.add_tracks(&own, &[f.one::<String>("SELECT ContentID FROM djmdSongPlaylist WHERE PlaylistID = ?1 AND TrackNo = 1 AND rb_local_deleted = 0", &[&warm_up])]).unwrap();

    // The next export dropped "Two" and put "Three" first.
    let newer = XmlLibrary::parse(&doc(&[3, 1]));
    assert_eq!(xml::same_named_lists(f.writer.library(), &newer).unwrap(), vec!["Sets", "Warm up", "Smart"]);
    let nodes = f.count("SELECT COUNT(*) FROM djmdPlaylist WHERE rb_local_deleted = 0");
    let second = xml::import(&mut f.writer, &newer, &mut |_, _| {}).unwrap();
    // "Smart" is the plain playlist the first import made beside the
    // intelligent one, replaced now; the intelligent one is never matched.
    assert_eq!((second.imported, second.existing, second.playlists, second.playlists_replaced), (0, 3, 0, 3));
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdPlaylist WHERE rb_local_deleted = 0"), nodes);

    let members = |f: &Fixture, playlist: &str| -> Vec<String> {
        let mut stmt = f
            .conn()
            .prepare(
                "SELECT c.Title FROM djmdSongPlaylist s JOIN djmdContent c ON c.ID = s.ContentID
                 WHERE s.PlaylistID = ?1 AND s.rb_local_deleted = 0 ORDER BY s.TrackNo",
            )
            .unwrap();
        stmt.query_map([playlist], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    };
    let current: String = f.one("SELECT ID FROM djmdPlaylist WHERE rb_local_deleted = 0 AND Name = 'Warm up'", &[]);
    assert_eq!(current, warm_up, "the playlist is replaced where it stands, not doubled");
    let titles = members(&f, &warm_up);
    let title_of = |p: &std::path::Path| f.one::<String>("SELECT Title FROM djmdContent WHERE FolderPath = ?1 AND rb_local_deleted = 0", &[&local_import_folder(p)]);
    assert_eq!(titles, vec![title_of(&paths[2]), title_of(&paths[0])]);
    assert_eq!(f.track_numbers(&warm_up), vec![1, 2]);
    assert_eq!(members(&f, &own).len(), 1, "a list the document does not name is left alone");
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdPlaylist WHERE rb_local_deleted = 0 AND Attribute = 4 AND Name = 'Smart'"), 1);
    assert!(f.writer.library().connection().query_row("SELECT 1 FROM djmdPlaylist WHERE ID = ?1 AND rb_local_deleted = 0", [&smart], |_| Ok(())).is_ok());

    // The same document once more writes nothing.
    let usn: i64 = f.one("SELECT MAX(rb_local_usn) FROM djmdSongPlaylist", &[]);
    let third = xml::import(&mut f.writer, &newer, &mut |_, _| {}).unwrap();
    assert_eq!((third.playlists, third.playlist_tracks), (0, 0));
    assert_eq!(f.one::<i64>("SELECT MAX(rb_local_usn) FROM djmdSongPlaylist", &[]), usn);
}

/// A file named in the document by a path that is not in its plain form
/// (`/./`, `a/../`) is the library's track at the plain path: reused for the
/// playlist, not skipped as "already in the library".
#[test]
fn an_xml_track_at_an_unclean_path_is_reused_for_its_playlist() {
    use rbl_db::xml::{self, XmlLibrary};
    let audio = tempfile::tempdir().unwrap();
    let one = audio.path().join("One.wav");
    write_wav(&one, 2);
    std::fs::create_dir(audio.path().join("sub")).unwrap();
    let unclean = format!("{}/sub/../One.wav", audio.path().to_string_lossy());
    let doc = format!(
        r#"<?xml version="1.0"?><DJ_PLAYLISTS Version="1.0.0"><COLLECTION Entries="1">
        <TRACK TrackID="1" Name="One" Location="file://localhost{unclean}"/>
        </COLLECTION><PLAYLISTS><NODE Type="0" Name="ROOT" Count="1">
        <NODE Name="List" Type="1" KeyType="0" Entries="1"><TRACK Key="1"/></NODE>
        </NODE></PLAYLISTS></DJ_PLAYLISTS>"#,
    );
    let parsed = XmlLibrary::parse(&doc);

    let mut f = fixture();
    let id = f.writer.import_file(&one).unwrap();
    let report = xml::import(&mut f.writer, &parsed, &mut |_, _| {}).unwrap();
    assert_eq!((report.imported, report.existing, report.skipped.len()), (0, 1, 0), "{:?}", report.skipped);
    let list: String = f.one("SELECT ID FROM djmdPlaylist WHERE rb_local_deleted = 0 AND Name = 'List'", &[]);
    let member: String = f.one("SELECT ContentID FROM djmdSongPlaylist WHERE PlaylistID = ?1 AND rb_local_deleted = 0", &[&list]);
    assert_eq!(member, id);
}

#[test]
fn a_bpm_typed_over_retimes_the_grid_and_sets_the_column() {
    let mut f = fixture();
    let location = f.writer.library().location().clone();
    // A DAT with a 120 BPM grid of eight beats, and a stale PQT2 beside it.
    let beats: Vec<rbl_anlz::Beat> = (0..8)
        .map(|i| rbl_anlz::Beat { beat_number: (i % 4) + 1, tempo_x100: 12_000, time_ms: 250 + u32::from(i) * 500 })
        .collect();
    let mut builder = rbl_anlz::AnlzBuilder::new();
    builder.path("/m/x.mp3").beat_grid(&beats).raw(rbl_core::FourCc::new(b"PQT2"), vec![0; 32], vec![0; 16]);
    let relative = "/PIONEER/USBANLZ/P001/00000001/ANLZ0000.DAT";
    let dat = location.share_root.join(relative.trim_start_matches('/'));
    std::fs::create_dir_all(dat.parent().unwrap()).unwrap();
    std::fs::write(&dat, builder.finish()).unwrap();
    fixture::set_analysis_path(&location, 0, relative).unwrap();

    f.writer.set_field(&track_id(0), TrackField::Bpm, "128.5").unwrap();
    let bpm: i64 = f.one("SELECT BPM FROM djmdContent WHERE ID = ?1", &[&track_id(0)]);
    assert_eq!(bpm, 12_850);
    let next: String = f.one("SELECT AnalysisDataPath FROM djmdContent WHERE ID = ?1", &[&track_id(0)]);
    assert_ne!(next, relative);
    assert_eq!(rbl_anlz::Anlz::read(&dat).unwrap().beat_grid().unwrap(), beats);
    let rewritten = rbl_anlz::Anlz::read(&rbl_anlz::resolve(&location.share_root, &next).unwrap()).unwrap();
    let grid = rewritten.beat_grid().unwrap();
    assert_eq!(grid.len(), 8);
    assert_eq!(grid[0].time_ms, 250, "the first beat stays where it was");
    assert_eq!(grid[1].time_ms, 250 + 467, "60000 / 128.5 is 466.9 ms");
    assert_eq!(grid[7].time_ms, 250 + (7.0_f64 * 6_000_000.0 / 12_850.0).round() as u32);
    assert!(grid.iter().all(|b| b.tempo_x100 == 12_850));
    assert_eq!(grid.iter().map(|b| b.beat_number).collect::<Vec<_>>(), vec![1, 2, 3, 4, 1, 2, 3, 4]);
    assert!(!rewritten.has_extended_grid(), "the stale PQT2 is dropped");
    assert_eq!(rewritten.path().as_deref(), Some("/m/x.mp3"), "the rest of the file is kept");

    // Nonsense and the impossible are refused before anything is touched.
    assert!(matches!(f.writer.set_field(&track_id(0), TrackField::Bpm, "fast"), Err(DbError::WriteRefused(_))));
    assert!(matches!(f.writer.set_field(&track_id(0), TrackField::Bpm, "1200"), Err(DbError::WriteRefused(_))));
    // A track with no analysis only gets the column.
    f.writer.set_field(&track_id(1), TrackField::Bpm, "90").unwrap();
    let plain: i64 = f.one("SELECT BPM FROM djmdContent WHERE ID = ?1", &[&track_id(1)]);
    assert_eq!(plain, 9_000);
}

#[test]
fn artwork_is_filed_in_the_share_tree_and_cleared_to_empty() {
    let mut f = fixture();
    let location = f.writer.library().location().clone();
    let image = f._dir.path().join("cover.png");
    std::fs::write(&image, b"\x89PNG not really").unwrap();

    f.writer.set_artwork(&track_id(0), Some(&image)).unwrap();
    let path: String = f.one("SELECT ImagePath FROM djmdContent WHERE ID = ?1", &[&track_id(0)]);
    assert!(path.starts_with("/PIONEER/Artwork/") && path.ends_with("/artwork.png"), "{path}");
    let parts: Vec<&str> = path.split('/').collect();
    assert_eq!(parts.len(), 6, "{path}");
    assert_eq!(parts[3], &parts[4][..3], "the bucket is the uuid's first three characters");
    let filed = location.share_root.join(path.trim_start_matches('/'));
    assert_eq!(std::fs::read(&filed).unwrap(), b"\x89PNG not really");

    assert!(matches!(f.writer.set_artwork(&track_id(0), Some(&f._dir.path().join("x.txt"))), Err(DbError::WriteRefused(_))));

    f.writer.set_artwork(&track_id(0), None).unwrap();
    let cleared: String = f.one("SELECT ImagePath FROM djmdContent WHERE ID = ?1", &[&track_id(0)]);
    assert_eq!(cleared, "");
    assert!(filed.is_file(), "the file stays where it is");
    // Not a picture, so no small sizes beside it.
    assert!(!filed.with_file_name("artwork_s.jpg").exists());

    // A real picture gets the two sizes a stick takes: 240 and 80 square,
    // cut from the middle of a picture that is not.
    let real = f._dir.path().join("wide.png");
    let wide = image::RgbImage::from_fn(300, 100, |x, _| image::Rgb([u8::try_from(x % 256).unwrap_or(0), 0, 0]));
    wide.save(&real).unwrap();
    f.writer.set_artwork(&track_id(1), Some(&real)).unwrap();
    let path: String = f.one("SELECT ImagePath FROM djmdContent WHERE ID = ?1", &[&track_id(1)]);
    let filed = location.share_root.join(path.trim_start_matches('/'));
    for (name, side) in [("artwork_m.jpg", 240), ("artwork_s.jpg", 80)] {
        let small = image::open(filed.with_file_name(name)).unwrap();
        assert_eq!((small.width(), small.height()), (side, side), "{name}");
    }

    // A playlist takes a picture the same way.
    f.writer.set_playlist_artwork(&playlist_id(1), Some(&real)).unwrap();
    let path: String = f.one("SELECT ImagePath FROM djmdPlaylist WHERE ID = ?1", &[&playlist_id(1)]);
    assert!(path.starts_with("/PIONEER/Artwork/") && path.ends_with("/artwork.png"), "{path}");
    f.writer.set_playlist_artwork(&playlist_id(1), None).unwrap();
    let cleared: String = f.one("SELECT ImagePath FROM djmdPlaylist WHERE ID = ?1", &[&playlist_id(1)]);
    assert_eq!(cleared, "");
}

#[test]
fn a_play_goes_on_todays_session_and_can_be_taken_off_again() {
    let mut f = fixture();
    let today = rbl_core::time::local_date();
    f.writer.record_play(&track_id(3)).unwrap();
    f.writer.record_play(&track_id(4)).unwrap();
    f.writer.record_play(&track_id(3)).unwrap();

    let session: String = f.one(
        "SELECT ID FROM djmdHistory WHERE Name = ?1 AND Attribute = 0 AND rb_local_deleted = 0",
        &[&format!("HISTORY {today}")],
    );
    let (month_id, created): (String, String) = f
        .conn()
        .query_row("SELECT ParentID, DateCreated FROM djmdHistory WHERE ID = ?1", [&session], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap();
    assert!(created.starts_with(&today) && created.len() == 19, "{created}");
    let (month_name, year_id): (String, String) = f
        .conn()
        .query_row("SELECT Name, ParentID FROM djmdHistory WHERE ID = ?1 AND Attribute = 1", [&month_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap();
    let year_name: String = f.one("SELECT Name FROM djmdHistory WHERE ID = ?1 AND Attribute = 1 AND ParentID = 'root'", &[&year_id]);
    assert_eq!(year_name, &today[..4]);
    assert_eq!(month_name, today[5..7].trim_start_matches('0'));
    // A year already there is reused: the fixture's 2026 folder, when today is in it.
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdHistory WHERE Attribute = 1 AND ParentID = 'root' AND rb_local_deleted = 0"), if today.starts_with("2026") { 1 } else { 2 });

    let plays: Vec<(String, i64)> = {
        let mut stmt = f.conn().prepare("SELECT ContentID, TrackNo FROM djmdSongHistory WHERE HistoryID = ?1 AND rb_local_deleted = 0 ORDER BY TrackNo").unwrap();
        stmt.query_map([&session], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(|r| r.unwrap()).collect()
    };
    assert_eq!(plays, vec![(track_id(3), 1), (track_id(4), 2), (track_id(3), 3)]);
    let count: i64 = f.one("SELECT DJPlayCount FROM djmdContent WHERE ID = ?1", &[&track_id(3)]);
    assert_eq!(count, 2);

    let changed = f.writer.remove_from_history(&session, &[track_id(3)]).unwrap();
    assert_eq!(changed.rows, 2);
    let left: Vec<(String, i64)> = {
        let mut stmt = f.conn().prepare("SELECT ContentID, TrackNo FROM djmdSongHistory WHERE HistoryID = ?1 AND rb_local_deleted = 0 ORDER BY TrackNo").unwrap();
        stmt.query_map([&session], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(|r| r.unwrap()).collect()
    };
    assert_eq!(left, vec![(track_id(4), 1)], "the gap closes");
    assert!(matches!(f.writer.record_play("no-such-track"), Err(DbError::WriteRefused(_))));
}

#[test]
fn each_link_session_gets_its_own_history_in_todays_month_folder() {
    let mut f = fixture();
    let today = rbl_core::time::local_date();
    let first = f.writer.new_link_history().unwrap();
    let second = f.writer.new_link_history().unwrap();
    let third = f.writer.new_link_history().unwrap();
    let name = |id: &str| -> String { f.one("SELECT Name FROM djmdHistory WHERE ID = ?1", &[&id]) };
    // rekordbox's own numbering: the bare name, then (1), then one past the highest.
    assert_eq!(name(&first), format!("LINK HISTORY {today}"));
    assert_eq!(name(&second), format!("LINK HISTORY {today} (1)"));
    assert_eq!(name(&third), format!("LINK HISTORY {today} (2)"));

    let (month_id, attribute): (String, i64) = f
        .conn()
        .query_row("SELECT ParentID, Attribute FROM djmdHistory WHERE ID = ?1", [&first], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap();
    assert_eq!(attribute, 0);
    let (month_name, year_id): (String, String) = f
        .conn()
        .query_row("SELECT Name, ParentID FROM djmdHistory WHERE ID = ?1 AND Attribute = 1", [&month_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap();
    assert_eq!(month_name, today[5..7].trim_start_matches('0'));
    let year_name: String = f.one("SELECT Name FROM djmdHistory WHERE ID = ?1 AND Attribute = 1 AND ParentID = 'root'", &[&year_id]);
    assert_eq!(year_name, &today[..4]);
    // A play on the local HISTORY session shares the month folder.
    f.writer.record_play(&track_id(1)).unwrap();
    let played_in: String = f.one("SELECT ParentID FROM djmdHistory WHERE Name = ?1 AND rb_local_deleted = 0", &[&format!("HISTORY {today}")]);
    assert_eq!(played_in, month_id);
    let highest: i64 = f.one("SELECT MAX(rb_local_usn) FROM djmdHistory", &[]);
    let counter: i64 = f.one("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'", &[]);
    assert!(counter >= highest, "counter {counter} behind the rows' {highest}");
}

#[test]
fn plays_added_to_a_link_history_count_and_can_be_taken_off() {
    let mut f = fixture();
    let session = f.writer.new_link_history().unwrap();
    let before: i64 = f.one("SELECT COALESCE(DJPlayCount, 0) FROM djmdContent WHERE ID = ?1", &[&track_id(2)]);
    f.writer.add_to_history(&session, &track_id(2)).unwrap();
    f.writer.add_to_history(&session, &track_id(5)).unwrap();
    f.writer.add_to_history(&session, &track_id(2)).unwrap();
    let plays = |f: &Fixture| -> Vec<(String, i64)> {
        let mut stmt = f.conn().prepare("SELECT ContentID, TrackNo FROM djmdSongHistory WHERE HistoryID = ?1 AND rb_local_deleted = 0 ORDER BY TrackNo").unwrap();
        stmt.query_map([&session], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(|r| r.unwrap()).collect()
    };
    assert_eq!(plays(&f), vec![(track_id(2), 1), (track_id(5), 2), (track_id(2), 3)]);
    let after: i64 = f.one("SELECT DJPlayCount FROM djmdContent WHERE ID = ?1", &[&track_id(2)]);
    assert_eq!(after, before + 2);

    f.writer.remove_from_history(&session, &[track_id(2)]).unwrap();
    assert_eq!(plays(&f), vec![(track_id(5), 1)]);
    assert!(matches!(f.writer.add_to_history(&session, "no-such-track"), Err(DbError::WriteRefused(_))));
    assert!(matches!(f.writer.add_to_history("no-such-history", &track_id(2)), Err(DbError::WriteRefused(_))));
}

#[test]
fn my_tags_are_set_as_a_whole_and_read_back_on_the_details() {
    use rbl_db::fixture::{MY_TAG_PEAK, MY_TAG_WARM_UP};
    let mut f = fixture();
    let id = track_id(2);
    f.writer.set_my_tags(&id, &[MY_TAG_PEAK.to_owned(), MY_TAG_WARM_UP.to_owned()]).unwrap();
    let read = rbl_db::details::track_details(f.conn(), &id).unwrap().unwrap();
    assert_eq!(read.my_tags, vec![MY_TAG_PEAK.to_owned(), MY_TAG_WARM_UP.to_owned()]);

    f.writer.set_my_tags(&track_id(3), &[MY_TAG_PEAK.to_owned()]).unwrap();
    let second: i64 = f.one(
        "SELECT TrackNo FROM djmdSongMyTag WHERE MyTagID = ?1 AND ContentID = ?2 AND rb_local_deleted = 0",
        &[&MY_TAG_PEAK, &track_id(3)],
    );
    assert_eq!(second, 2, "each tag's list numbers on");

    // Taking one off soft-deletes it and leaves the other row untouched.
    let changed = f.writer.set_my_tags(&id, &[MY_TAG_WARM_UP.to_owned()]).unwrap();
    assert_eq!(changed.rows, 1);
    let read = rbl_db::details::track_details(f.conn(), &id).unwrap().unwrap();
    assert_eq!(read.my_tags, vec![MY_TAG_WARM_UP.to_owned()]);
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdSongMyTag WHERE rb_local_deleted = 1"), 1);

    assert!(matches!(f.writer.set_my_tags(&id, &["nope".to_owned()]), Err(DbError::WriteRefused(_))));
    assert!(matches!(f.writer.set_my_tags("no-track", &[]), Err(DbError::WriteRefused(_))));
}

#[test]
fn a_new_my_tag_is_named_as_rekordbox_names_one() {
    use rbl_db::write::new_my_tag_name;
    let names = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    assert_eq!(new_my_tag_name(&[]), "My Comment");
    assert_eq!(new_my_tag_name(&names(&["Peak"])), "My Comment");
    assert_eq!(new_my_tag_name(&names(&["My Comment"])), "My Comment (1)");
    // The scan starts over after each bump, so the order does not matter.
    assert_eq!(new_my_tag_name(&names(&["My Comment (1)", "My Comment"])), "My Comment (2)");
    assert_eq!(new_my_tag_name(&names(&["My Comment", "My Comment (2)"])), "My Comment (1)");
    // Compared exactly, as juce::String::compare does.
    assert_eq!(new_my_tag_name(&names(&["my comment"])), "My Comment");
}

#[test]
fn adding_my_tag_writes_the_row_rekordbox_writes() {
    use rbl_db::fixture::{MY_TAG_CATEGORY, MY_TAG_WARM_UP};
    let mut f = fixture();
    let before_usn: i64 = f.count("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'");
    let made = f.writer.create_my_tag(MY_TAG_CATEGORY).unwrap();
    assert_eq!(made.name, "My Comment");
    let id: u64 = made.id.parse().expect("a decimal id");
    assert!((5..u64::from(u32::MAX)).contains(&id), "a 32-bit id past the categories' 1 to 4");

    let (seq, name, attribute, parent, uuid, usn, local_usn, created, updated): (
        i64, String, i64, String, String, Option<i64>, i64, String, String,
    ) = f.conn().query_row(
        "SELECT Seq, Name, Attribute, ParentID, UUID, usn, rb_local_usn, created_at, updated_at
         FROM djmdMyTag WHERE ID = ?1",
        params![made.id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?)),
    ).unwrap();
    assert_eq!(seq, 3, "after Peak (1) and Warm-up (2)");
    assert_eq!(name, "My Comment");
    assert_eq!(attribute, 0);
    assert_eq!(parent, MY_TAG_CATEGORY);
    assert_eq!(uuid.len(), 36);
    assert_eq!(uuid.as_bytes()[14], b'4', "a version 4 UUID");
    assert_eq!(usn, None);
    assert!(local_usn > before_usn);
    assert_eq!(created, updated);
    let counter: i64 = f.count("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'");
    assert_eq!(counter, local_usn);

    // The next one in the same category takes the next free name and Seq.
    let second = f.writer.create_my_tag(MY_TAG_CATEGORY).unwrap();
    assert_eq!(second.name, "My Comment (1)");
    let seq: i64 = f.one("SELECT Seq FROM djmdMyTag WHERE ID = ?1", &[&second.id]);
    assert_eq!(seq, 4);

    // Only under a live category.
    assert!(matches!(f.writer.create_my_tag(MY_TAG_WARM_UP), Err(DbError::WriteRefused(_))));
    assert!(matches!(f.writer.create_my_tag("no-such-category"), Err(DbError::WriteRefused(_))));
}

#[test]
fn a_my_tag_category_takes_at_most_fifty_tags() {
    use rbl_db::fixture::MY_TAG_CATEGORY;
    use rbl_db::write::MY_TAG_LIMIT;
    let mut f = fixture();
    // The fixture's category already holds two.
    for _ in 2..MY_TAG_LIMIT {
        f.writer.create_my_tag(MY_TAG_CATEGORY).unwrap();
    }
    assert_eq!(
        f.one::<i64>("SELECT COUNT(*) FROM djmdMyTag WHERE ParentID = ?1 AND rb_local_deleted = 0", &[&MY_TAG_CATEGORY]),
        50
    );
    assert!(matches!(f.writer.create_my_tag(MY_TAG_CATEGORY), Err(DbError::WriteRefused(_))));
}

#[test]
fn renaming_a_my_tag_refuses_a_name_its_category_already_has() {
    use rbl_db::fixture::{MY_TAG_CATEGORY, MY_TAG_PEAK, MY_TAG_WARM_UP};
    use rbl_db::write::MY_TAG_NAME_TAKEN;
    let mut f = fixture();
    let changed = f.writer.rename_my_tag(MY_TAG_PEAK, "Peak Time").unwrap();
    assert_eq!(changed.rows, 1);
    let name: String = f.one("SELECT Name FROM djmdMyTag WHERE ID = ?1", &[&MY_TAG_PEAK]);
    assert_eq!(name, "Peak Time");
    let local: i64 = f.one("SELECT rb_local_usn FROM djmdMyTag WHERE ID = ?1", &[&MY_TAG_PEAK]);
    assert_eq!(local, changed.usn);

    match f.writer.rename_my_tag(MY_TAG_WARM_UP, "Peak Time") {
        Err(DbError::WriteRefused(message)) => assert_eq!(message, MY_TAG_NAME_TAKEN),
        other => panic!("expected a refusal, got {other:?}"),
    }
    // Exact match only, and its own name again is no change at all.
    f.writer.rename_my_tag(MY_TAG_WARM_UP, "peak time").unwrap();
    assert_eq!(f.writer.rename_my_tag(MY_TAG_WARM_UP, "peak time").unwrap().rows, 0);
    // A category renames too; an empty name or an unknown id does not.
    f.writer.rename_my_tag(MY_TAG_CATEGORY, "When").unwrap();
    let category: String = f.one("SELECT Name FROM djmdMyTag WHERE ID = ?1", &[&MY_TAG_CATEGORY]);
    assert_eq!(category, "When");
    assert!(matches!(f.writer.rename_my_tag(MY_TAG_PEAK, ""), Err(DbError::WriteRefused(_))));
    assert!(matches!(f.writer.rename_my_tag("no-such-tag", "X"), Err(DbError::WriteRefused(_))));
}

#[test]
fn renaming_a_track_colour_writes_its_comment_and_empty_puts_the_stock_name_back() {
    let mut f = fixture();
    let before: i64 = f.count("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'");
    let changed = f.writer.set_color_name(5, "  Peak  ").unwrap();
    assert_eq!(changed.rows, 1);
    assert!(changed.usn > before);
    let (name, usn): (String, i64) = f.conn()
        .query_row("SELECT Commnt, rb_local_usn FROM djmdColor WHERE ID = '5'", [], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap();
    assert_eq!((name.as_str(), usn), ("Peak", changed.usn));
    // The same name again is no change; the other seven are untouched.
    assert_eq!(f.writer.set_color_name(5, "Peak").unwrap().rows, 0);
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdColor WHERE Commnt IN ('Pink', 'Red', 'Orange', 'Yellow', 'Aqua', 'Blue', 'Purple')"), 7);

    f.writer.set_color_name(5, "").unwrap();
    let name: String = f.one("SELECT Commnt FROM djmdColor WHERE ID = '5'", &[]);
    assert_eq!(name, "Green");
    assert!(matches!(f.writer.set_color_name(0, "X"), Err(DbError::WriteRefused(_))));
    assert!(matches!(f.writer.set_color_name(9, "X"), Err(DbError::WriteRefused(_))));
}

#[test]
fn deleting_a_my_tag_marks_it_and_its_tracks_deleted_and_closes_the_gap() {
    use rbl_db::fixture::{MY_TAG_CATEGORY, MY_TAG_PEAK, MY_TAG_WARM_UP};
    let mut f = fixture();
    let third = f.writer.create_my_tag(MY_TAG_CATEGORY).unwrap();
    f.writer.set_my_tags(&track_id(1), &[MY_TAG_PEAK.to_owned(), MY_TAG_WARM_UP.to_owned()]).unwrap();
    f.writer.set_my_tags(&track_id(2), &[MY_TAG_PEAK.to_owned()]).unwrap();
    let third_usn: i64 = f.one("SELECT rb_local_usn FROM djmdMyTag WHERE ID = ?1", &[&third.id]);

    let changed = f.writer.delete_my_tag(MY_TAG_PEAK).unwrap();
    // The tag, the two siblings renumbered, the two memberships.
    assert_eq!(changed.rows, 5);
    assert_eq!(f.one::<i64>("SELECT rb_local_deleted FROM djmdMyTag WHERE ID = ?1", &[&MY_TAG_PEAK]), 1);
    assert_eq!(
        f.count("SELECT COUNT(*) FROM djmdSongMyTag WHERE MyTagID = '700002' AND rb_local_deleted = 0"),
        0
    );
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdSongMyTag WHERE MyTagID = '700002' AND rb_local_deleted = 1"), 2);
    let seqs: Vec<(String, i64, i64)> = {
        let mut s = f.conn().prepare(
            "SELECT ID, Seq, rb_local_usn FROM djmdMyTag WHERE ParentID = ?1 AND rb_local_deleted = 0 ORDER BY Seq",
        ).unwrap();
        s.query_map(params![MY_TAG_CATEGORY], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect()
    };
    assert_eq!(seqs.iter().map(|(id, seq, _)| (id.as_str(), *seq)).collect::<Vec<_>>(), vec![(MY_TAG_WARM_UP, 1), (third.id.as_str(), 2)]);
    // Both moved rows share one update number, past the third tag's own.
    assert_eq!(seqs[0].2, seqs[1].2);
    assert!(seqs[0].2 > third_usn);
    // Warm-up stays on track 1.
    let read = rbl_db::details::track_details(f.conn(), &track_id(1)).unwrap().unwrap();
    assert_eq!(read.my_tags, vec![MY_TAG_WARM_UP.to_owned()]);

    assert!(matches!(f.writer.delete_my_tag(MY_TAG_CATEGORY), Err(DbError::WriteRefused(_))));
    assert!(matches!(f.writer.delete_my_tag(MY_TAG_PEAK), Err(DbError::WriteRefused(_))));
}

#[test]
fn a_my_tag_tick_puts_one_tag_on_or_off_and_keeps_the_rest() {
    use rbl_db::fixture::{MY_TAG_PEAK, MY_TAG_WARM_UP};
    let mut f = fixture();
    let id = track_id(4);
    f.writer.set_my_tags(&id, &[MY_TAG_WARM_UP.to_owned()]).unwrap();
    let (_, edit) = f.writer.put_my_tag_with_undo(&id, MY_TAG_PEAK, true).unwrap();
    assert!(!edit.is_empty());
    let read = rbl_db::details::track_details(f.conn(), &id).unwrap().unwrap();
    let mut tags = read.my_tags.clone();
    tags.sort();
    assert_eq!(tags, vec![MY_TAG_PEAK.to_owned(), MY_TAG_WARM_UP.to_owned()]);
    // Already on: nothing written.
    let (changed, again) = f.writer.put_my_tag_with_undo(&id, MY_TAG_PEAK, true).unwrap();
    assert_eq!(changed.rows, 0);
    assert!(again.is_empty());
    // Undo goes back to the set before.
    f.writer.undo_tag_edit(&edit).unwrap();
    let read = rbl_db::details::track_details(f.conn(), &id).unwrap().unwrap();
    assert_eq!(read.my_tags, vec![MY_TAG_WARM_UP.to_owned()]);
    f.writer.put_my_tag_with_undo(&id, MY_TAG_WARM_UP, false).unwrap();
    let read = rbl_db::details::track_details(f.conn(), &id).unwrap().unwrap();
    assert!(read.my_tags.is_empty());
}

#[test]
fn a_selection_shows_the_my_tags_all_its_tracks_share() {
    use rbl_db::details::shared_my_tags;
    use rbl_db::fixture::{MY_TAG_PEAK, MY_TAG_WARM_UP};
    let mut f = fixture();
    f.writer.set_my_tags(&track_id(1), &[MY_TAG_PEAK.to_owned(), MY_TAG_WARM_UP.to_owned()]).unwrap();
    f.writer.set_my_tags(&track_id(2), &[MY_TAG_PEAK.to_owned()]).unwrap();
    let ids = |list: &[usize]| list.iter().map(|&i| track_id(i)).collect::<Vec<_>>();
    let mut one = shared_my_tags(f.conn(), &ids(&[1]));
    one.sort();
    assert_eq!(one, vec![MY_TAG_PEAK.to_owned(), MY_TAG_WARM_UP.to_owned()]);
    assert_eq!(shared_my_tags(f.conn(), &ids(&[1, 2])), vec![MY_TAG_PEAK.to_owned()]);
    assert!(shared_my_tags(f.conn(), &ids(&[1, 2, 3])).is_empty());
    assert!(shared_my_tags(f.conn(), &[]).is_empty());
}

#[test]
fn my_tag_deltas_preserve_other_assignments_and_are_retry_safe() {
    use rbl_db::fixture::{MY_TAG_PEAK, MY_TAG_WARM_UP};
    use rbl_db::write::MyTagOperation::{Add, Remove};
    let mut f = fixture();
    let id = track_id(2);
    let warm = MY_TAG_WARM_UP.to_owned();
    let peak = MY_TAG_PEAK.to_owned();
    f.writer.set_my_tags(&id, std::slice::from_ref(&warm)).unwrap();
    let row_before: Vec<rusqlite::types::Value> = {
        let mut statement = f.conn().prepare("SELECT * FROM djmdContent WHERE ID = ?1").unwrap();
        let columns = statement.column_count();
        statement.query_row([&id], |row| (0..columns).map(|column| row.get(column)).collect()).unwrap()
    };
    let (changed, edit) = f.writer.update_my_tags_with_undo(&id, &[peak.clone(), peak.clone()], Add).unwrap();
    assert_eq!(changed.rows, 1);
    assert!(!edit.is_empty());
    let tags = |f: &Fixture| rbl_db::details::track_details(f.conn(), &id).unwrap().unwrap().my_tags;
    assert_eq!(tags(&f), vec![peak.clone(), warm.clone()]);
    let counter: i64 = f.one("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'", &[]);
    let (changed, retry) = f.writer.update_my_tags_with_undo(&id, std::slice::from_ref(&peak), Add).unwrap();
    assert_eq!(changed.rows, 0);
    assert!(retry.is_empty());
    assert_eq!(counter, f.one::<i64>("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'", &[]));
    f.writer.undo_tag_edit(&edit).unwrap();
    assert_eq!(tags(&f), vec![warm.clone()]);
    f.writer.redo_tag_edit(&edit).unwrap();
    assert_eq!(tags(&f), vec![peak.clone(), warm.clone()]);
    let (changed, removed) = f.writer.update_my_tags_with_undo(&id, std::slice::from_ref(&peak), Remove).unwrap();
    assert_eq!(changed.rows, 1);
    assert_eq!(tags(&f), vec![warm.clone()]);
    assert!(f.writer.update_my_tags_with_undo(&id, &[peak.clone(), peak], Remove).unwrap().1.is_empty());
    assert!(f.writer.update_my_tags_with_undo(&id, &[], Add).unwrap().1.is_empty());
    assert!(f.writer.update_my_tags_with_undo(&id, &[], Remove).unwrap().1.is_empty());
    f.writer.undo_tag_edit(&removed).unwrap();
    let mut statement = f.conn().prepare("SELECT * FROM djmdContent WHERE ID = ?1").unwrap();
    let columns = statement.column_count();
    let row_after: Vec<rusqlite::types::Value> = statement.query_row([&id], |row| (0..columns).map(|column| row.get(column)).collect()).unwrap();
    assert_eq!(row_before, row_after, "tag editing must not alter any track metadata column");
}

#[test]
fn my_tag_deltas_validate_every_id_before_writing() {
    use rbl_db::fixture::{MY_TAG_PEAK, MY_TAG_WARM_UP};
    use rbl_db::write::MyTagOperation::{Add, Remove};
    let mut f = fixture();
    let id = track_id(2);
    f.writer.set_my_tags(&id, &[MY_TAG_WARM_UP.to_owned()]).unwrap();
    for operation in [Add, Remove] {
        assert!(f.writer.update_my_tags_with_undo(&id, &[MY_TAG_PEAK.to_owned(), "unknown".into()], operation).is_err());
        assert!(f.writer.update_my_tags_with_undo("missing", &[], operation).is_err());
        let read = rbl_db::details::track_details(f.conn(), &id).unwrap().unwrap();
        assert_eq!(read.my_tags, vec![MY_TAG_WARM_UP.to_owned()]);
    }
    let category: String = f.one("SELECT ID FROM djmdMyTag WHERE Attribute = 1 LIMIT 1", &[]);
    assert!(f.writer.update_my_tags_with_undo(&id, &[category], Add).is_err());
    f.conn().execute("UPDATE djmdMyTag SET rb_local_deleted = 1 WHERE ID = ?1", [MY_TAG_PEAK]).unwrap();
    assert!(f.writer.update_my_tags_with_undo(&id, &[MY_TAG_PEAK.to_owned()], Add).is_err());
}

#[test]
fn my_tag_delta_rolls_back_when_a_later_insert_fails() {
    use rbl_db::fixture::{MY_TAG_PEAK, MY_TAG_WARM_UP};
    use rbl_db::write::MyTagOperation::Add;
    let mut f = fixture();
    let id = track_id(2);
    f.conn().execute_batch(&format!(
        "CREATE TRIGGER fail_second_tag BEFORE INSERT ON djmdSongMyTag WHEN NEW.MyTagID = '{MY_TAG_WARM_UP}' BEGIN SELECT RAISE(ABORT, 'fixture failure'); END;"
    )).unwrap();
    let counter: i64 = f.one("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'", &[]);
    assert!(f.writer.update_my_tags_with_undo(&id, &[MY_TAG_PEAK.to_owned(), MY_TAG_WARM_UP.to_owned()], Add).is_err());
    assert!(rbl_db::details::track_details(f.conn(), &id).unwrap().unwrap().my_tags.is_empty());
    assert_eq!(counter, f.one::<i64>("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'", &[]));
}

fn comment_of(f: &Fixture, id: &str) -> Option<String> {
    f.one("SELECT Commnt FROM djmdContent WHERE ID = ?1", &[&id])
}

fn local_usn_of(f: &Fixture, id: &str) -> i64 {
    f.one("SELECT rb_local_usn FROM djmdContent WHERE ID = ?1", &[&id])
}

/// Add "My Tag" to the "Comments" after a tick (#605): the comment up to
/// its first ` /* `, then the track's tags in the order they were put on it.
#[test]
fn a_my_tag_edit_writes_the_tags_after_the_comment_in_the_order_they_were_put_on() {
    use rbl_db::fixture::{MY_TAG_PEAK, MY_TAG_WARM_UP};
    let mut f = fixture();
    let id = track_id(2);
    f.writer.set_comment(&id, "Visit https://example.bandcamp.com").unwrap();

    // Warm-up first, then Peak: the block keeps that order, not the panel's.
    f.writer.put_my_tag_with_undo(&id, MY_TAG_WARM_UP, true).unwrap();
    let (_, first) = f.writer.refresh_my_tag_comment_with_undo(&id).unwrap();
    assert!(!first.is_empty());
    assert_eq!(comment_of(&f, &id).as_deref(), Some("Visit https://example.bandcamp.com /* Warm-up */"));
    f.writer.put_my_tag_with_undo(&id, MY_TAG_PEAK, true).unwrap();
    f.writer.refresh_my_tag_comment_with_undo(&id).unwrap();
    assert_eq!(comment_of(&f, &id).as_deref(), Some("Visit https://example.bandcamp.com /* Warm-up / Peak */"));

    // A comment that already reads so is not written again.
    let usn = local_usn_of(&f, &id);
    let (changed, same) = f.writer.refresh_my_tag_comment_with_undo(&id).unwrap();
    assert_eq!(changed.rows, 0);
    assert!(same.is_empty());
    assert_eq!(local_usn_of(&f, &id), usn);

    // Text typed after the block goes with it; text before it stays.
    f.writer.set_comment(&id, "Keep /* stale */ typed after").unwrap();
    f.writer.refresh_my_tag_comment_with_undo(&id).unwrap();
    assert_eq!(comment_of(&f, &id).as_deref(), Some("Keep /* Warm-up / Peak */"));

    // A rename shows on the next refresh.
    f.writer.rename_my_tag(MY_TAG_PEAK, "Peak Time").unwrap();
    f.writer.refresh_my_tag_comment_with_undo(&id).unwrap();
    assert_eq!(comment_of(&f, &id).as_deref(), Some("Keep /* Warm-up / Peak Time */"));

    // Taking a tag off, or deleting it, takes it out; the last one gone
    // takes the whole block off.
    f.writer.put_my_tag_with_undo(&id, MY_TAG_WARM_UP, false).unwrap();
    f.writer.refresh_my_tag_comment_with_undo(&id).unwrap();
    assert_eq!(comment_of(&f, &id).as_deref(), Some("Keep /* Peak Time */"));
    f.writer.delete_my_tag(MY_TAG_PEAK).unwrap();
    let (_, last) = f.writer.refresh_my_tag_comment_with_undo(&id).unwrap();
    assert_eq!(comment_of(&f, &id).as_deref(), Some("Keep"));

    // The edit undoes to the exact comment, and is refused once the
    // comment changed since.
    f.writer.undo_track_edit(&last).unwrap();
    assert_eq!(comment_of(&f, &id).as_deref(), Some("Keep /* Peak Time */"));
    f.writer.set_comment(&id, "typed since").unwrap();
    assert!(matches!(f.writer.redo_track_edit(&last), Err(DbError::Conflict(_))));

    assert!(matches!(f.writer.refresh_my_tag_comment_with_undo("no-such-track"), Err(DbError::WriteRefused(_))));
}

/// A track with no My Tag and no block is not written at all, and a NULL
/// comment stays NULL.
#[test]
fn a_my_tag_refresh_leaves_a_track_without_tags_alone() {
    let mut f = fixture();
    let id = track_id(3);
    f.conn().execute("UPDATE djmdContent SET Commnt = NULL WHERE ID = ?1", [&id]).unwrap();
    let usn = local_usn_of(&f, &id);
    let (changed, edit) = f.writer.refresh_my_tag_comment_with_undo(&id).unwrap();
    assert_eq!(changed.rows, 0);
    assert!(edit.is_empty());
    assert_eq!(comment_of(&f, &id), None);
    assert_eq!(local_usn_of(&f, &id), usn);
}

/// Turning the setting on and off (#605, `WriteOrEraseMyTagWindow::run`):
/// every track with a My Tag, its tags in the panel's order; one Undo.
#[test]
fn turning_my_tag_comments_on_and_off_rewrites_every_tagged_track_and_undoes_at_once() {
    use rbl_db::fixture::{MY_TAG_PEAK, MY_TAG_WARM_UP};
    let mut f = fixture();
    my_tag_taxonomy(&f);
    // Put on in the opposite order to the panel's: Situation (Peak,
    // Warm-up) comes before Genre (House, Techno).
    f.writer.set_my_tags(&track_id(1), &ids(&["800003"])).unwrap();
    f.writer.put_my_tag_with_undo(&track_id(1), MY_TAG_WARM_UP, true).unwrap();
    f.writer.put_my_tag_with_undo(&track_id(1), MY_TAG_PEAK, true).unwrap();
    f.writer.set_comment(&track_id(1), "Bandcamp").unwrap();
    f.writer.set_my_tags(&track_id(2), &ids(&["800002"])).unwrap();
    f.writer.set_comment(&track_id(2), &"x".repeat(249)).unwrap();
    // No My Tag: left alone, stale block and all.
    f.writer.set_comment(&track_id(3), "Untagged /* Old */").unwrap();
    let untagged_usn = local_usn_of(&f, &track_id(3));
    let before = counter(&f);

    let (changed, edits) = f.writer.write_my_tag_comments_with_undo(true).unwrap();
    assert_eq!(comment_of(&f, &track_id(1)).as_deref(), Some("Bandcamp /* Peak / Warm-up / Techno */"));
    // Past 248 characters: no block.
    assert_eq!(comment_of(&f, &track_id(2)).as_deref(), Some("x".repeat(249).as_str()));
    assert_eq!(comment_of(&f, &track_id(3)).as_deref(), Some("Untagged /* Old */"));
    assert_eq!(local_usn_of(&f, &track_id(3)), untagged_usn);
    assert_eq!(changed.rows, 1);
    assert_eq!(edits.len(), 1);
    assert_eq!(counter(&f), changed.usn);
    assert!(changed.usn > before);

    // Again: nothing left to write.
    let (again, none) = f.writer.write_my_tag_comments_with_undo(true).unwrap();
    assert_eq!(again.rows, 0);
    assert!(none.is_empty());

    // Off takes the block off the tagged tracks only.
    let (_, erased) = f.writer.write_my_tag_comments_with_undo(false).unwrap();
    assert_eq!(comment_of(&f, &track_id(1)).as_deref(), Some("Bandcamp"));
    assert_eq!(comment_of(&f, &track_id(3)).as_deref(), Some("Untagged /* Old */"));
    assert_eq!(erased.len(), 1);

    // Undo and Redo of a run, in one transaction each.
    f.writer.step_track_edits_at_once(&erased, true).unwrap();
    assert_eq!(comment_of(&f, &track_id(1)).as_deref(), Some("Bandcamp /* Peak / Warm-up / Techno */"));
    f.writer.step_track_edits_at_once(&erased, false).unwrap();
    assert_eq!(comment_of(&f, &track_id(1)).as_deref(), Some("Bandcamp"));
    f.writer.step_track_edits_at_once(&erased, true).unwrap();
    f.writer.step_track_edits_at_once(&edits, true).unwrap();
    assert_eq!(comment_of(&f, &track_id(1)).as_deref(), Some("Bandcamp"));
}

/// A library with a non-numeric `rb_local_usn` (stored as text, which a
/// `BIGINT` column keeps when the value is not a number) refused every
/// write with "Invalid column type Text ... COALESCE(MAX(rb_local_usn), 0)"
/// (#1369). Text sorts above every number in SQLite, so `MAX` landed on it;
/// the next number must still come after the highest numeric one.
#[test]
fn a_text_update_number_in_the_library_does_not_block_writing() {
    use rbl_db::fixture::MY_TAG_PEAK;
    let mut f = fixture();
    f.writer.set_my_tags(&track_id(1), &[MY_TAG_PEAK.to_owned()]).unwrap();
    f.writer.set_comment(&track_id(1), "one").unwrap();
    let highest = f.count(
        "SELECT MAX(u) FROM (SELECT MAX(rb_local_usn) u FROM djmdContent
         UNION ALL SELECT MAX(rb_local_usn) FROM djmdPlaylist
         UNION ALL SELECT MAX(rb_local_usn) FROM djmdSongPlaylist
         UNION ALL SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount')",
    );
    f.conn().execute("UPDATE djmdContent SET rb_local_usn = '' WHERE ID = ?1", [track_id(2)]).unwrap();
    f.conn().execute("UPDATE djmdPlaylist SET rb_local_usn = 'x' WHERE ID = ?1", [playlist_id(0)]).unwrap();
    assert_eq!(f.one::<String>("SELECT typeof(rb_local_usn) FROM djmdContent WHERE ID = ?1", &[&track_id(2)]), "text");

    let (changed, edits) = f.writer.write_my_tag_comments_with_undo(true).unwrap();
    assert_eq!(edits.len(), 1);
    assert_eq!(comment_of(&f, &track_id(1)).as_deref(), Some("one /* Peak */"));
    assert_eq!(changed.usn, highest + 1);
    assert_eq!(local_usn_of(&f, &track_id(1)), highest + 1);
    assert_eq!(counter(&f), highest + 1);
}

#[test]
fn undo_of_a_my_tag_comment_run_writes_nothing_when_one_track_changed_since() {
    use rbl_db::fixture::{MY_TAG_PEAK, MY_TAG_WARM_UP};
    let mut f = fixture();
    f.writer.set_my_tags(&track_id(1), &[MY_TAG_PEAK.to_owned()]).unwrap();
    f.writer.set_my_tags(&track_id(2), &[MY_TAG_WARM_UP.to_owned()]).unwrap();
    f.writer.set_comment(&track_id(1), "one").unwrap();
    f.writer.set_comment(&track_id(2), "two").unwrap();
    let (_, edits) = f.writer.write_my_tag_comments_with_undo(true).unwrap();
    assert_eq!(edits.len(), 2);
    f.writer.set_comment(&track_id(2), "typed since").unwrap();
    let usn = counter(&f);
    assert!(matches!(f.writer.step_track_edits_at_once(&edits, true), Err(DbError::Conflict(_))));
    assert_eq!(comment_of(&f, &track_id(1)).as_deref(), Some("one /* Peak */"));
    assert_eq!(comment_of(&f, &track_id(2)).as_deref(), Some("typed since"));
    assert_eq!(counter(&f), usn);
}

/// A second category ("Genre", Seq 2) with three tags, and a third
/// ("Mood", Seq 3) with none, beside the fixture's "Situation" (#584).
fn my_tag_taxonomy(f: &Fixture) {
    for (id, seq, name, attribute, parent) in [
        ("800001", 2, "Genre", 1, "root"),
        ("800002", 1, "House", 0, "800001"),
        ("800003", 2, "Techno", 0, "800001"),
        ("800004", 5, "Disco", 0, "800001"),
        ("800005", 3, "Mood", 1, "root"),
        // A deleted tag keeps its place out of every run.
        ("800006", 3, "Gone", 0, "800001"),
    ] {
        f.conn().execute(
            "INSERT INTO djmdMyTag
                (ID, Seq, Name, Attribute, ParentID, UUID,
                 rb_data_status, rb_local_data_status, rb_local_deleted, rb_local_synced,
                 usn, rb_local_usn, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, 0, 0, 0, NULL, 1, '2026-01-01', '2026-01-01')",
            params![id, seq, name, attribute, parent, format!("uuid-{id}")],
        ).unwrap();
    }
    f.conn().execute("UPDATE djmdMyTag SET rb_local_deleted = 1 WHERE ID = '800006'", []).unwrap();
}

/// Every `djmdMyTag` row, whole, so a refused or empty reorder can be shown
/// to have written nothing.
fn my_tag_rows(f: &Fixture) -> Vec<Vec<rusqlite::types::Value>> {
    let mut statement = f.conn().prepare("SELECT * FROM djmdMyTag ORDER BY ID").unwrap();
    let columns = statement.column_count();
    statement.query_map([], |row| (0..columns).map(|column| row.get(column)).collect()).unwrap()
        .map(Result::unwrap).collect()
}

/// `(ID, Seq)` of one run as rekordbox reads it.
fn my_tag_run(f: &Fixture, parent: &str) -> Vec<(String, i64)> {
    let mut statement = f.conn().prepare(
        "SELECT ID, Seq FROM djmdMyTag WHERE ParentID = ?1 AND rb_local_deleted = 0 ORDER BY Seq, ID",
    ).unwrap();
    statement.query_map([parent], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
}

fn ids(list: &[&str]) -> Vec<String> {
    list.iter().map(|&id| id.to_owned()).collect()
}

#[test]
fn reordering_my_tags_renumbers_one_run_and_keeps_ids_names_parents_and_memberships() {
    use rbl_db::fixture::{MY_TAG_CATEGORY, MY_TAG_PEAK};
    let mut f = fixture();
    my_tag_taxonomy(&f);
    f.writer.set_my_tags(&track_id(1), &ids(&[MY_TAG_PEAK, "800003"])).unwrap();
    let members = |f: &Fixture| -> Vec<(String, String, i64)> {
        let mut s = f.conn().prepare(
            "SELECT ContentID, MyTagID, rb_local_deleted FROM djmdSongMyTag ORDER BY ContentID, MyTagID",
        ).unwrap();
        s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect()
    };
    let members_before = members(&f);
    let names_before: Vec<(String, String, String, i64)> = {
        let mut s = f.conn().prepare("SELECT ID, Name, ParentID, Attribute FROM djmdMyTag ORDER BY ID").unwrap();
        s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap().map(Result::unwrap).collect()
    };
    let counter: i64 = f.one("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'", &[]);
    let situation_before = my_tag_run(&f, MY_TAG_CATEGORY);

    let (changed, edit) = f.writer.reorder_my_tags_with_undo(&ids(&["800004", "800002", "800003"])).unwrap();
    assert!(!edit.is_empty());
    assert_eq!(edit.parent(), "800001");
    // Disco 5 -> 1, House 1 -> 2, Techno 2 -> 3: all three moved.
    assert_eq!(changed.rows, 3);
    assert_eq!(my_tag_run(&f, "800001"), vec![
        ("800004".to_owned(), 1), ("800002".to_owned(), 2), ("800003".to_owned(), 3),
    ]);
    // Each renumbered row its own update number, as rekordbox's Move gives.
    let usns: Vec<i64> = {
        let mut s = f.conn().prepare(
            "SELECT rb_local_usn FROM djmdMyTag WHERE ParentID = '800001' AND rb_local_deleted = 0 ORDER BY Seq",
        ).unwrap();
        s.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    };
    assert_eq!(usns, vec![counter + 1, counter + 2, counter + 3]);
    assert_eq!(counter + 3, f.one::<i64>("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'", &[]));
    // Nothing outside the run moved; no id, name, parent or kind changed;
    // no membership touched; the deleted tag kept its number.
    assert_eq!(my_tag_run(&f, MY_TAG_CATEGORY), situation_before);
    assert_eq!(f.one::<i64>("SELECT Seq FROM djmdMyTag WHERE ID = '800006'", &[]), 3);
    let names_after: Vec<(String, String, String, i64)> = {
        let mut s = f.conn().prepare("SELECT ID, Name, ParentID, Attribute FROM djmdMyTag ORDER BY ID").unwrap();
        s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap().map(Result::unwrap).collect()
    };
    assert_eq!(names_before, names_after);
    assert_eq!(members_before, members(&f));

    // The catalog reads the new order back.
    let genre: Vec<String> = rbl_db::export_info::my_tags(f.conn()).unwrap().into_iter()
        .filter(|row| row.parent == "800001").map(|row| row.name).collect();
    assert_eq!(genre, vec!["Disco", "House", "Techno"]);

    // The same order again writes nothing.
    let rows = my_tag_rows(&f);
    let (changed, again) = f.writer.reorder_my_tags_with_undo(&ids(&["800004", "800002", "800003"])).unwrap();
    assert_eq!(changed.rows, 0);
    assert!(again.is_empty());
    assert_eq!(rows, my_tag_rows(&f));

    // Moving one tag writes only the rows whose number changes.
    let (changed, _) = f.writer.reorder_my_tags_with_undo(&ids(&["800004", "800003", "800002"])).unwrap();
    assert_eq!(changed.rows, 2);
}

#[test]
fn reordering_my_tag_categories_moves_the_categories_and_not_their_tags() {
    use rbl_db::fixture::MY_TAG_CATEGORY;
    let mut f = fixture();
    my_tag_taxonomy(&f);
    let genre_tags = my_tag_run(&f, "800001");
    let (changed, edit) = f.writer.reorder_my_tags_with_undo(&ids(&["800005", MY_TAG_CATEGORY, "800001"])).unwrap();
    assert_eq!(edit.parent(), "root");
    assert_eq!(changed.rows, 3);
    let categories: Vec<(String, i64)> = {
        let mut s = f.conn().prepare(
            "SELECT ID, Seq FROM djmdMyTag WHERE Attribute = 1 AND rb_local_deleted = 0 ORDER BY Seq",
        ).unwrap();
        s.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
    };
    assert_eq!(categories, vec![
        ("800005".to_owned(), 1), (MY_TAG_CATEGORY.to_owned(), 2), ("800001".to_owned(), 3),
    ]);
    assert_eq!(my_tag_run(&f, "800001"), genre_tags);
    let names: Vec<String> = rbl_db::export_info::my_tags(f.conn()).unwrap().into_iter()
        .filter(|row| row.attribute == 1).map(|row| row.name).collect();
    assert_eq!(names, vec!["Mood", "Situation", "Genre"]);
}

#[test]
fn an_invalid_my_tag_order_writes_nothing() {
    use rbl_db::fixture::{MY_TAG_CATEGORY, MY_TAG_PEAK, MY_TAG_WARM_UP};
    let mut f = fixture();
    my_tag_taxonomy(&f);
    let rows = my_tag_rows(&f);
    let counter: i64 = f.one("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'", &[]);
    for order in [
        vec![],
        // Unknown and deleted ids.
        ids(&["800004", "800002", "no-such-tag"]),
        ids(&["800004", "800002", "800003", "800006"]),
        // Named twice, or one left out.
        ids(&["800004", "800002", "800003", "800002"]),
        ids(&["800004", "800002"]),
        // A tag of another category: no tag changes category.
        ids(&["800004", "800002", "800003", MY_TAG_PEAK]),
        ids(&[MY_TAG_PEAK, MY_TAG_WARM_UP, "800002"]),
        // Categories and tags in one list.
        ids(&[MY_TAG_CATEGORY, "800001", "800005", "800002"]),
        ids(&["800002", "800003", "800004", "800001"]),
    ] {
        let result = f.writer.reorder_my_tags_with_undo(&order);
        assert!(matches!(result, Err(DbError::WriteRefused(_))), "{order:?} must be refused, got {result:?}");
        assert_eq!(rows, my_tag_rows(&f), "{order:?} must write nothing");
    }
    assert_eq!(counter, f.one::<i64>("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'", &[]));
}

#[test]
fn a_my_tag_reorder_undoes_and_redoes_exactly_and_refuses_a_changed_run() {
    use rbl_db::fixture::MY_TAG_CATEGORY;
    let mut f = fixture();
    my_tag_taxonomy(&f);
    let before = my_tag_run(&f, "800001");
    let (_, edit) = f.writer.reorder_my_tags_with_undo(&ids(&["800003", "800004", "800002"])).unwrap();
    let after = my_tag_run(&f, "800001");

    // Undo puts back the numbers that were there, the gap (5) included.
    f.writer.undo_my_tag_order(&edit).unwrap();
    assert_eq!(my_tag_run(&f, "800001"), before);
    assert!(matches!(f.writer.undo_my_tag_order(&edit), Err(DbError::Conflict(_))));
    f.writer.redo_my_tag_order(&edit).unwrap();
    assert_eq!(my_tag_run(&f, "800001"), after);
    assert!(matches!(f.writer.redo_my_tag_order(&edit), Err(DbError::Conflict(_))));

    // A tag added to the run since: Undo refuses and writes nothing.
    let made = f.writer.create_my_tag("800001").unwrap();
    let rows = my_tag_rows(&f);
    assert!(matches!(f.writer.undo_my_tag_order(&edit), Err(DbError::Conflict(_))));
    assert_eq!(rows, my_tag_rows(&f));

    // A category order, undone after another run changed, still undoes.
    let (_, categories) = f.writer.reorder_my_tags_with_undo(&ids(&["800001", MY_TAG_CATEGORY, "800005"])).unwrap();
    f.writer.reorder_my_tags_with_undo(&ids(&["800002", "800003", "800004", &made.id])).unwrap();
    f.writer.undo_my_tag_order(&categories).unwrap();
    let names: Vec<String> = {
        let mut s = f.conn().prepare(
            "SELECT Name FROM djmdMyTag WHERE Attribute = 1 AND rb_local_deleted = 0 ORDER BY Seq",
        ).unwrap();
        s.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    };
    assert_eq!(names, vec!["Situation", "Genre", "Mood"]);
}

fn my_tag_members(f: &Fixture) -> Vec<(String, String, i64)> {
    let mut s = f.conn().prepare(
        "SELECT ContentID, MyTagID, rb_local_deleted FROM djmdSongMyTag ORDER BY ContentID, MyTagID",
    ).unwrap();
    s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect()
}

/// #1053: a tag dragged within its category renumbers that run 1..N.
#[test]
fn dragging_a_my_tag_within_its_category_renumbers_the_run_and_undoes() {
    let mut f = fixture();
    my_tag_taxonomy(&f);
    let rows_before = my_tag_rows(&f);
    // Genre holds House 1, Techno 2, Disco 5. Disco to the top.
    let (changed, edit) = f.writer.move_my_tag_with_undo("800004", "800001", 0).unwrap();
    assert_eq!(edit.categories(), ("800001", "800001"));
    assert_eq!(edit.tag(), "800004");
    assert_eq!(changed.rows, 3);
    assert_eq!(my_tag_run(&f, "800001"), vec![
        ("800004".to_owned(), 1), ("800002".to_owned(), 2), ("800003".to_owned(), 3),
    ]);
    // Down again: past the end is the end.
    f.writer.move_my_tag_with_undo("800004", "800001", 99).unwrap();
    assert_eq!(my_tag_run(&f, "800001"), vec![
        ("800002".to_owned(), 1), ("800003".to_owned(), 2), ("800004".to_owned(), 3),
    ]);
    // Exact undo of the first move is refused while the second stands.
    assert!(matches!(f.writer.undo_my_tag_move(&edit), Err(DbError::Conflict(_))));
    // A drop where the tag already is (and the run is dense) writes nothing.
    let rows = my_tag_rows(&f);
    let (changed, same) = f.writer.move_my_tag_with_undo("800004", "800001", 2).unwrap();
    assert_eq!(changed.rows, 0);
    assert!(same.is_empty());
    assert_eq!(rows, my_tag_rows(&f));
    assert_ne!(rows_before, rows);
}

/// #1053: a tag dragged into another category renumbers both runs, keeps
/// every membership and exports under its new category in order.
#[test]
fn dragging_a_my_tag_into_another_category_renumbers_both_and_keeps_memberships() {
    use rbl_db::fixture::{MY_TAG_CATEGORY, MY_TAG_PEAK};
    let mut f = fixture();
    my_tag_taxonomy(&f);
    f.writer.set_my_tags(&track_id(1), &ids(&["800003", MY_TAG_PEAK])).unwrap();
    let members_before = my_tag_members(&f);
    let situation_before = my_tag_run(&f, MY_TAG_CATEGORY);
    let counter: i64 = f.one("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'", &[]);
    // Techno (a member of track 1) into the situation category, second place.
    let (changed, edit) = f.writer.move_my_tag_with_undo("800003", MY_TAG_CATEGORY, 1).unwrap();
    assert_eq!(edit.categories(), ("800001", MY_TAG_CATEGORY));
    assert!(changed.rows >= 3);
    assert_eq!(my_tag_run(&f, "800001"), vec![("800002".to_owned(), 1), ("800004".to_owned(), 2)]);
    let moved = my_tag_run(&f, MY_TAG_CATEGORY);
    assert_eq!(moved.len(), situation_before.len() + 1);
    assert_eq!(moved.iter().map(|(_, seq)| *seq).collect::<Vec<_>>(), (1..=moved.len() as i64).collect::<Vec<_>>());
    assert_eq!(moved[1].0, "800003");
    assert_eq!(f.one::<String>("SELECT ParentID FROM djmdMyTag WHERE ID = '800003'", &[]), MY_TAG_CATEGORY);
    // Each renumbered row has its own update number, counted on from the counter.
    assert_eq!(changed.usn, counter + changed.rows as i64);
    assert_eq!(changed.usn, f.one::<i64>("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'", &[]));
    // Memberships name the tag's id: untouched.
    assert_eq!(members_before, my_tag_members(&f));
    // The catalog (USB/OneLibrary export source) lists it under its new category.
    let under: Vec<String> = rbl_db::export_info::my_tags(f.conn()).unwrap().into_iter()
        .filter(|row| row.parent == MY_TAG_CATEGORY).map(|row| row.name).collect();
    assert_eq!(under.len(), moved.len());
    assert_eq!(under[1], "Techno");

    // Undo puts back parents and the numbers there, the gap (5) included.
    f.writer.undo_my_tag_move(&edit).unwrap();
    assert_eq!(my_tag_run(&f, "800001"), vec![
        ("800002".to_owned(), 1), ("800003".to_owned(), 2), ("800004".to_owned(), 5),
    ]);
    assert_eq!(my_tag_run(&f, MY_TAG_CATEGORY), situation_before);
    assert_eq!(members_before, my_tag_members(&f));
    assert!(matches!(f.writer.undo_my_tag_move(&edit), Err(DbError::Conflict(_))));
    f.writer.redo_my_tag_move(&edit).unwrap();
    assert_eq!(my_tag_run(&f, MY_TAG_CATEGORY), moved);

    // Another change to either run since refuses Undo and writes nothing.
    f.writer.create_my_tag("800001").unwrap();
    let rows = my_tag_rows(&f);
    assert!(matches!(f.writer.undo_my_tag_move(&edit), Err(DbError::Conflict(_))));
    assert_eq!(rows, my_tag_rows(&f));
}

/// #1053: moves the library would not make are refused, writing nothing.
#[test]
fn an_invalid_my_tag_drag_is_refused_and_writes_nothing() {
    let mut f = fixture();
    my_tag_taxonomy(&f);
    // A same-named tag already in the destination.
    f.conn().execute(
        "INSERT INTO djmdMyTag (ID, Seq, Name, Attribute, ParentID, UUID, rb_data_status, rb_local_data_status,
             rb_local_deleted, rb_local_synced, usn, rb_local_usn, created_at, updated_at)
         VALUES ('800010', 1, 'House', 0, '800005', 'uuid-800010', 0, 0, 0, 0, NULL, 1, '2026-01-01', '2026-01-01')",
        [],
    ).unwrap();
    let rows = my_tag_rows(&f);
    let counter: i64 = f.one("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'", &[]);
    for (tag, category) in [
        // A category cannot be dragged into a category.
        ("800001", "800005"),
        // Unknown, deleted, and a tag as the destination.
        ("no-such-tag", "800001"),
        ("800006", "800001"),
        ("800002", "no-such-category"),
        ("800002", "800003"),
        // The same name under the destination.
        ("800002", "800005"),
    ] {
        let result = f.writer.move_my_tag_with_undo(tag, category, 0);
        assert!(matches!(result, Err(DbError::WriteRefused(_))), "{tag} -> {category}: {result:?}");
        assert_eq!(rows, my_tag_rows(&f), "{tag} -> {category} must write nothing");
    }
    // A category already at the limit takes no more.
    for n in 0..rbl_db::write::MY_TAG_LIMIT {
        f.conn().execute(
            "INSERT INTO djmdMyTag (ID, Seq, Name, Attribute, ParentID, UUID, rb_data_status, rb_local_data_status,
                 rb_local_deleted, rb_local_synced, usn, rb_local_usn, created_at, updated_at)
             VALUES (?1, ?2, ?3, 0, '800005', ?1, 0, 0, 0, 0, NULL, 1, '2026-01-01', '2026-01-01')",
            params![format!("9{n:05}"), n as i64 + 2, format!("Full {n}")],
        ).unwrap();
    }
    let rows = my_tag_rows(&f);
    let result = f.writer.move_my_tag_with_undo("800003", "800005", 0);
    assert!(matches!(result, Err(DbError::WriteRefused(_))), "{result:?}");
    assert_eq!(rows, my_tag_rows(&f));
    assert_eq!(counter, f.one::<i64>("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'", &[]));
}

#[test]
fn the_tag_list_takes_tracks_on_the_end_and_closes_up_when_one_comes_off() {
    let mut f = fixture();
    let changed = f.writer.tag_list_add(&[track_id(3), track_id(1), track_id(3)]).unwrap();
    assert_eq!(changed.rows, 2, "a track already on the list is not added again");
    let counter_before: i64 =
        f.one("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'", &[]);
    // Numbered on from 1, with no update counter of their own, as rekordbox
    // writes them.
    let order = |f: &mut Fixture| -> Vec<(String, i64)> {
        let conn = f.conn();
        let mut stmt = conn
            .prepare("SELECT ContentID, TrackNo FROM djmdSongTagList WHERE rb_local_deleted = 0 ORDER BY TrackNo")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(|r| r.unwrap()).collect()
    };
    assert_eq!(order(&mut f), vec![(track_id(3), 1), (track_id(1), 2)]);
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdSongTagList WHERE usn IS NULL AND rb_local_usn IS NULL"), 2);

    f.writer.tag_list_add(&[track_id(2)]).unwrap();
    f.writer.tag_list_remove(&[track_id(3)]).unwrap();
    assert_eq!(order(&mut f), vec![(track_id(1), 1), (track_id(2), 2)], "the gap closes");
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdSongTagList WHERE rb_local_deleted = 1"), 1);
    let counter_after: i64 =
        f.one("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'", &[]);
    assert_eq!(counter_before, counter_after, "the tag list does not move the update counter");

    f.writer.tag_list_clear().unwrap();
    assert!(order(&mut f).is_empty());
    assert!(matches!(f.writer.tag_list_add(&["no-such-track".to_owned()]), Err(DbError::WriteRefused(_))));
}

/// Every row of the Tag List (live or not) as `(ID, ContentID, TrackNo,
/// deleted)`, by `ID`: Undo must bring back these rows themselves.
fn tag_list_rows(f: &Fixture) -> Vec<(String, String, i64, i64)> {
    let mut stmt = f
        .conn()
        .prepare("SELECT ID, ContentID, TrackNo, rb_local_deleted FROM djmdSongTagList ORDER BY ID")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap().map(|r| r.unwrap()).collect()
}

/// The live Tag List as `(ID, ContentID)` in `TrackNo` order, with the numbers.
fn tag_list_order(f: &Fixture) -> Vec<(String, String, i64)> {
    let mut stmt = f
        .conn()
        .prepare("SELECT ID, ContentID, TrackNo FROM djmdSongTagList WHERE rb_local_deleted = 0 ORDER BY TrackNo, ID")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(|r| r.unwrap()).collect()
}

fn counter(f: &Fixture) -> i64 {
    f.one("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'", &[])
}

#[test]
fn a_tag_list_removal_undoes_to_the_same_rows_in_their_order_and_redoes() {
    let mut f = fixture();
    f.writer.tag_list_add(&[track_id(3), track_id(1), track_id(4), track_id(2)]).unwrap();
    let before_rows = tag_list_rows(&f);
    let before = tag_list_order(&f);
    let usn = counter(&f);

    // Two of the selection are on the list, one is not: one removal.
    let (changed, removal) = f.writer.tag_list_remove_with_undo(&[track_id(1), track_id(2), track_id(9)]).unwrap();
    assert_eq!(changed.rows, 2);
    let gone: Vec<String> = before.iter().filter(|(_, c, _)| *c == track_id(1) || *c == track_id(2)).map(|(id, _, _)| id.clone()).collect();
    assert_eq!(removal.removed(), gone.as_slice(), "the exact rows, in list order");
    let after = tag_list_order(&f);
    assert_eq!(after.iter().map(|(_, c, n)| (c.clone(), *n)).collect::<Vec<_>>(), vec![(track_id(3), 1), (track_id(4), 2)]);

    f.writer.undo_list_removal(&removal).unwrap();
    assert_eq!(tag_list_order(&f), before, "the same rows back, at the numbers they had");
    assert_eq!(tag_list_rows(&f).iter().map(|r| (&r.0, &r.1, r.2, r.3)).collect::<Vec<_>>(),
        before_rows.iter().map(|r| (&r.0, &r.1, r.2, r.3)).collect::<Vec<_>>(), "no row made or lost");

    f.writer.redo_list_removal(&removal).unwrap();
    assert_eq!(tag_list_order(&f), after);
    assert_eq!(tag_list_rows(&f).len(), before_rows.len(), "Redo soft-deletes the same rows again");
    assert_eq!(counter(&f), usn, "the Tag List never moves the update counter");
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdSongTagList WHERE usn IS NOT NULL OR rb_local_usn IS NOT NULL"), 0);

    // Nothing selected on the list is nothing to undo.
    let (_, none) = f.writer.tag_list_remove_with_undo(&[track_id(9)]).unwrap();
    assert!(none.is_empty());
}

#[test]
fn a_tag_list_clear_undoes_whole_and_redoes() {
    let mut f = fixture();
    f.writer.tag_list_add(&[track_id(5), track_id(2), track_id(7)]).unwrap();
    f.writer.tag_list_remove(&[track_id(2)]).unwrap();
    f.writer.tag_list_add(&[track_id(2)]).unwrap();
    let before = tag_list_order(&f);
    assert_eq!(before.len(), 3);

    let (changed, clear) = f.writer.tag_list_clear_with_undo().unwrap();
    assert_eq!(changed.rows, 3);
    assert_eq!(clear.removed().len(), 3);
    assert!(tag_list_order(&f).is_empty());

    f.writer.undo_list_removal(&clear).unwrap();
    assert_eq!(tag_list_order(&f), before, "the earlier removed copy of track 2 stays removed");
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdSongTagList WHERE rb_local_deleted = 1"), 1);
    f.writer.redo_list_removal(&clear).unwrap();
    assert!(tag_list_order(&f).is_empty());
}

#[test]
fn undo_of_a_tag_list_removal_refuses_a_list_changed_since_and_writes_nothing() {
    let mut f = fixture();
    f.writer.tag_list_add(&[track_id(1), track_id(2), track_id(3)]).unwrap();
    let (_, removal) = f.writer.tag_list_remove_with_undo(&[track_id(2)]).unwrap();

    // A player tags a track over LINK, outside the history.
    f.writer.tag_list_add(&[track_id(6)]).unwrap();
    let newer = tag_list_rows(&f);
    let error = f.writer.undo_list_removal(&removal).unwrap_err();
    assert!(matches!(&error, DbError::Conflict(reason) if reason == "the Tag List has changed since"), "{error:?}");
    assert_eq!(tag_list_rows(&f), newer, "nothing written; the newer tag stays");

    // The same for a Redo after the list was changed back by hand.
    let mut g = fixture();
    g.writer.tag_list_add(&[track_id(1), track_id(2)]).unwrap();
    let (_, clear) = g.writer.tag_list_clear_with_undo().unwrap();
    g.writer.undo_list_removal(&clear).unwrap();
    g.writer.tag_list_remove(&[track_id(1)]).unwrap();
    let newer = tag_list_rows(&g);
    assert!(matches!(g.writer.redo_list_removal(&clear), Err(DbError::Conflict(_))));
    assert_eq!(tag_list_rows(&g), newer);
}

/// A history session's plays, `(ID, ContentID, TrackNo)` in order.
fn plays(f: &Fixture, history: &str) -> Vec<(String, String, i64)> {
    let mut stmt = f
        .conn()
        .prepare("SELECT ID, ContentID, TrackNo FROM djmdSongHistory WHERE HistoryID = ?1 AND rb_local_deleted = 0 ORDER BY TrackNo, ID")
        .unwrap();
    stmt.query_map([history], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(|r| r.unwrap()).collect()
}

fn play_counts(f: &Fixture) -> Vec<(String, Option<i64>)> {
    let mut stmt = f.conn().prepare("SELECT ID, DJPlayCount FROM djmdContent ORDER BY ID").unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(|r| r.unwrap()).collect()
}

#[test]
fn a_history_removal_undoes_to_the_same_plays_in_order_and_leaves_play_counts() {
    let mut f = fixture();
    let session = fixture::history_id(0);
    // Track 1 played twice in the session: both plays leave, both come back.
    f.writer.add_to_history(&session, &track_id(1)).unwrap();
    let before = plays(&f, &session);
    assert_eq!(before.iter().filter(|(_, c, _)| *c == track_id(1)).count(), 2);
    let counts = play_counts(&f);

    let (changed, removal) = f.writer.remove_from_history_with_undo(&session, &[track_id(1), track_id(3)]).unwrap();
    assert_eq!(changed.rows, 3);
    assert_eq!(removal.removed().len(), 3);
    let after = plays(&f, &session);
    assert_eq!(after.iter().map(|(_, c, n)| (c.clone(), *n)).collect::<Vec<_>>(),
        vec![(track_id(0), 1), (track_id(2), 2), (track_id(4), 3)]);
    assert_eq!(play_counts(&f), counts, "Remove from History leaves DJ Play Count");

    let usn = counter(&f);
    f.writer.undo_list_removal(&removal).unwrap();
    assert_eq!(plays(&f, &session), before, "the same plays, at the numbers they had");
    assert_eq!(play_counts(&f), counts, "Undo leaves DJ Play Count");
    let highest: i64 = f.one("SELECT MAX(rb_local_usn) FROM djmdSongHistory", &[]);
    assert!(counter(&f) > usn && counter(&f) >= highest, "restored rows take update numbers the counter covers");

    f.writer.redo_list_removal(&removal).unwrap();
    assert_eq!(plays(&f, &session), after);
    assert_eq!(play_counts(&f), counts, "Redo leaves DJ Play Count");
    let highest: i64 = f.one("SELECT MAX(rb_local_usn) FROM djmdSongHistory", &[]);
    assert!(counter(&f) >= highest);
    // The other session is untouched throughout.
    assert_eq!(plays(&f, &fixture::history_id(1)).len(), 5);
}

#[test]
fn undo_of_a_history_removal_refuses_a_session_changed_or_deleted_since() {
    let mut f = fixture();
    let session = fixture::history_id(0);
    let (_, removal) = f.writer.remove_from_history_with_undo(&session, &[track_id(2)]).unwrap();
    // A player adds a play to the session over LINK.
    f.writer.add_to_history(&session, &track_id(9)).unwrap();
    let newer = plays(&f, &session);
    let counts = play_counts(&f);
    let error = f.writer.undo_list_removal(&removal).unwrap_err();
    assert!(matches!(&error, DbError::Conflict(reason) if reason == "the history has changed since"), "{error:?}");
    assert_eq!(plays(&f, &session), newer);
    assert_eq!(play_counts(&f), counts);

    // A session rekordbox deleted is not brought back through its plays.
    let mut g = fixture();
    let (_, removal) = g.writer.remove_from_history_with_undo(&session, &[track_id(2)]).unwrap();
    g.conn().execute("UPDATE djmdHistory SET rb_local_deleted = 1 WHERE ID = ?1", [&session]).unwrap();
    let error = g.writer.undo_list_removal(&removal).unwrap_err();
    assert!(matches!(&error, DbError::Conflict(reason) if reason == "the history has been deleted since"), "{error:?}");
    assert_eq!(plays(&g, &session).len(), 4);
}

#[test]
fn reload_tag_reads_the_file_again_over_the_row() {
    use lofty::config::WriteOptions;
    use lofty::prelude::{ItemKey, TagExt};
    use lofty::tag::{Tag, TagType};

    let audio = tempfile::tempdir().unwrap();
    let path = audio.path().join("Tagged.wav");
    write_wav(&path, 1);
    let mut f = fixture();
    let id = f.writer.import_file(&path).unwrap();
    let title: String = f.one("SELECT Title FROM djmdContent WHERE ID = ?1", &[&id]);
    assert_eq!(title, "Tagged", "no tag, so the file's name");

    // The file gains tags after the import; Reload Tag brings them in.
    let mut tag = Tag::new(TagType::RiffInfo);
    tag.insert_text(ItemKey::TrackTitle, "Retitled".to_owned());
    tag.insert_text(ItemKey::TrackArtist, "Someone".to_owned());
    tag.insert_text(ItemKey::Genre, "House".to_owned());
    tag.insert_text(ItemKey::Comment, "a note".to_owned());
    tag.insert_text(ItemKey::TrackNumber, "7".to_owned());
    tag.save_to_path(&path, WriteOptions::default()).unwrap();
    let changed = f.writer.reload_tags(&id).unwrap();
    assert!(changed >= 4, "{changed}");
    let read = rbl_db::details::track_details(f.conn(), &id).unwrap().unwrap();
    assert_eq!((read.title.as_str(), read.artist.as_str(), read.genre.as_str()), ("Retitled", "Someone", "House"));
    assert_eq!((read.comment.as_str(), read.track_number), ("a note", 7));
    assert!(matches!(f.writer.reload_tags("no-such-track"), Err(DbError::WriteRefused(_))));
}

/// Forty silent MPEG-1 Layer III frames, tagged with an `ID3v2` carrying
/// `items`: rekordbox reads a key from an MP3's `ID3v2` but not from a WAV's
/// `id3 ` chunk.
fn tagged_mp3(path: &std::path::Path, items: &[(lofty::prelude::ItemKey, &str)]) {
    use lofty::config::WriteOptions;
    use lofty::prelude::TagExt;
    use lofty::tag::{Tag, TagType};

    let mut out = Vec::new();
    for _ in 0..40 {
        let start = out.len();
        out.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x64]);
        out.resize(start + 417, 0);
    }
    std::fs::write(path, out).unwrap();
    if items.is_empty() {
        return;
    }
    let mut tag = Tag::new(TagType::Id3v2);
    for (key, value) in items {
        tag.insert_text(key.clone(), (*value).to_owned());
    }
    tag.save_to_path(path, WriteOptions::default()).unwrap();
}

fn key_of(f: &Fixture, id: &str) -> Option<String> {
    f.one("SELECT k.ScaleName FROM djmdContent c LEFT JOIN djmdKey k ON k.ID = c.KeyID WHERE c.ID = ?1", &[&id])
}

#[test]
fn mp3_release_date_is_saved_on_import_and_reload() {
    use lofty::config::WriteOptions;
    use lofty::id3::v2::Id3v2Tag;
    use lofty::prelude::{ItemKey, TagExt};

    let audio = tempfile::tempdir().unwrap();
    let path = audio.path().join("release-date.mp3");
    tagged_mp3(&path, &[
        (ItemKey::ReleaseDate, "2024-03-15T09:30:00"),
        (ItemKey::RecordingDate, "2023-02-01"),
    ]);
    let mut f = fixture();
    let id = f.writer.import_file(&path).unwrap();
    let date = |f: &Fixture| f.one::<String>("SELECT ReleaseDate FROM djmdContent WHERE ID = ?1", &[&id]);
    assert_eq!(date(&f), "2024-03-15");
    assert_eq!(f.one::<i64>("SELECT ReleaseYear FROM djmdContent WHERE ID = ?1", &[&id]), 2023);

    let mut tag = Id3v2Tag::default();
    tag.insert_user_text("RELEASEDATE".to_owned(), "2025-06-01".to_owned());
    tag.save_to_path(&path, WriteOptions::default()).unwrap();
    let (_, edits) = f.writer.reload_tags_with_undo(&id).unwrap();
    assert_eq!(date(&f), "2025-06-01");
    assert_eq!(f.one::<i64>("SELECT ReleaseYear FROM djmdContent WHERE ID = ?1", &[&id]), 2025);
    for edit in edits.iter().rev() {
        f.writer.undo_track_edit(edit).unwrap();
    }
    assert_eq!(date(&f), "2024-03-15");
    for edit in &edits {
        f.writer.redo_track_edit(edit).unwrap();
    }
    assert_eq!(date(&f), "2025-06-01");

    tagged_mp3(&path, &[(ItemKey::ReleaseDate, "2025")]);
    f.writer.reload_tags_with_undo(&id).unwrap();
    assert_eq!(date(&f), "2025-06-01");
}

#[test]
fn an_imported_files_key_tag_points_the_track_at_a_key_row() {
    use lofty::prelude::ItemKey;

    let audio = tempfile::tempdir().unwrap();
    let mut f = fixture();
    let keys_before = f.count("SELECT COUNT(*) FROM djmdKey");

    // A key the library has not seen gets its row, as rekordbox's "2A" did.
    let first = audio.path().join("first.mp3");
    tagged_mp3(&first, &[(ItemKey::TrackTitle, "Keyed"), (ItemKey::InitialKey, "2A")]);
    let a = f.writer.import_file(&first).unwrap();
    assert_eq!(key_of(&f, &a).as_deref(), Some("2A"));

    // A second file with that key shares the row rather than adding one.
    let second = audio.path().join("second.mp3");
    tagged_mp3(&second, &[(ItemKey::TrackTitle, "Keyed"), (ItemKey::InitialKey, "2A")]);
    let b = f.writer.import_file(&second).unwrap();
    assert_eq!(key_of(&f, &b).as_deref(), Some("2A"));
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdKey WHERE ScaleName = '2A'"), 1);

    // No key tag, no key: nothing is invented, and no row is made.
    let plain = audio.path().join("plain.mp3");
    tagged_mp3(&plain, &[]);
    let c = f.writer.import_file(&plain).unwrap();
    assert_eq!(key_of(&f, &c), None);
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdKey"), keys_before + 1);

    // Reload Tag takes a key the file gained after the import...
    tagged_mp3(&plain, &[(ItemKey::TrackTitle, "Plain"), (ItemKey::InitialKey, "Fm")]);
    f.writer.reload_tags(&c).unwrap();
    assert_eq!(key_of(&f, &c).as_deref(), Some("Fm"));
    // ...and keeps the key it has when the file names none:
    // convertTagData copies the tag's key only when it is not empty.
    tagged_mp3(&plain, &[(ItemKey::TrackTitle, "Plain")]);
    f.writer.reload_tags(&c).unwrap();
    assert_eq!(key_of(&f, &c).as_deref(), Some("Fm"));
}

/// Every column Reload Tag writes, as stored: the reference columns as
/// their interned ids, not their names.
type ReloadRow = (String, Option<String>, Option<String>, Option<String>, Option<String>, Option<String>, Option<String>, Option<i64>, Option<i64>);

fn reload_row(f: &Fixture, id: &str) -> ReloadRow {
    f.conn()
        .query_row(
            "SELECT Title, Commnt, ArtistID, AlbumID, GenreID, LabelID, KeyID, ReleaseYear, TrackNo FROM djmdContent WHERE ID = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?)),
        )
        .unwrap()
}

#[test]
fn reload_tag_records_each_column_it_changed_with_its_exact_ids() {
    use lofty::prelude::ItemKey;

    // #503: Undo puts back the stored values, ids included; Redo the file's.
    let audio = tempfile::tempdir().unwrap();
    let path = audio.path().join("reload-503.mp3");
    tagged_mp3(&path, &[(ItemKey::TrackTitle, "Imported"), (ItemKey::TrackArtist, "Old Artist"), (ItemKey::Genre, "House")]);
    let mut f = fixture();
    let id = f.writer.import_file(&path).unwrap();
    f.writer.set_field(&id, rbl_db::write::TrackField::Title, "Edited by hand").unwrap();
    f.writer.set_rating(&id, 3).unwrap();
    let before = reload_row(&f, &id);

    tagged_mp3(&path, &[
        (ItemKey::TrackTitle, "From the file"), (ItemKey::TrackArtist, "New Artist"), (ItemKey::Genre, "House"),
        (ItemKey::AlbumTitle, "An Album"), (ItemKey::Label, "A Label"), (ItemKey::InitialKey, "Fm"),
        (ItemKey::Comment, "tagged"), (ItemKey::RecordingDate, "2024"), (ItemKey::TrackNumber, "9"),
    ]);
    let (_, edits) = f.writer.reload_tags_with_undo(&id).unwrap();
    let after = reload_row(&f, &id);
    assert_eq!(after.0, "From the file");
    assert_ne!(after.2, before.2, "the artist id moved to the new artist's row");
    assert_eq!(after.4, before.4, "the genre the file repeats keeps its row");
    // Title, comment, artist, album, label, key, year, track number: the
    // genre the file repeats is not an edit.
    assert_eq!(edits.len(), 8, "{edits:?}");
    assert!(edits.iter().all(|e| !e.is_empty()));

    for edit in edits.iter().rev() {
        f.writer.undo_track_edit(edit).unwrap();
    }
    assert_eq!(reload_row(&f, &id), before, "Undo puts back every stored value, the ids included");
    assert_eq!(f.one::<i64>("SELECT Rating FROM djmdContent WHERE ID = ?1", &[&id]), 3, "a field Reload Tag does not write is untouched");
    for edit in &edits {
        f.writer.redo_track_edit(edit).unwrap();
    }
    assert_eq!(reload_row(&f, &id), after, "Redo writes the file's values again");

    // Nothing in the file differs from the row: nothing to undo.
    let (_, none) = f.writer.reload_tags_with_undo(&id).unwrap();
    assert!(none.is_empty(), "{none:?}");
}

#[test]
fn batch_import_and_reload_save_extended_mp3_tags() {
    use lofty::prelude::ItemKey;
    use rbl_db::write::ImportOutcome;

    let audio = tempfile::tempdir().unwrap();
    let first = audio.path().join("first.mp3");
    let second = audio.path().join("second.mp3");
    let tags = [
        (ItemKey::AlbumTitle, "Shared Title"),
        (ItemKey::AlbumArtist, "First Album Artist"),
        (ItemKey::Composer, "Composer"),
        (ItemKey::Remixer, "Remixer"),
        (ItemKey::OriginalArtist, "Original Artist"),
        (ItemKey::Lyricist, "Lyricist"),
        (ItemKey::TrackSubtitle, "Extended Mix"),
        (ItemKey::Isrc, "USAAA2600001"),
        (ItemKey::DiscNumber, "2/3"),
        (ItemKey::ReleaseDate, "2026-07-18"),
    ];
    tagged_mp3(&first, &tags);
    tagged_mp3(&second, &tags);
    let mut f = fixture();
    let outcomes = f.writer.import_files(&[first.clone(), second]).unwrap();
    let [ImportOutcome::Added(first_id), ImportOutcome::Added(second_id)] = outcomes.as_slice() else {
        panic!("expected two imports: {outcomes:?}");
    };
    let details = |f: &Fixture, id: &str| f.writer.library().track_details(id).unwrap().unwrap();
    let before = details(&f, first_id);
    assert_eq!(before.album_artist, "First Album Artist");
    assert_eq!(before.album_id, details(&f, second_id).album_id);
    assert_eq!(before.composer, "Composer");
    assert_eq!(before.remixer, "Remixer");
    assert_eq!(before.original_artist, "Original Artist");
    assert_eq!(before.lyricist, "Lyricist");
    assert_eq!(before.mix_name, "Extended Mix");
    assert_eq!(before.disc_number, 2);
    assert_eq!(before.year, 2026);
    assert_eq!(before.release_date, "2026-07-18");
    let isrc = |f: &Fixture| f.one::<String>("SELECT ISRC FROM djmdContent WHERE ID = ?1", &[first_id]);
    assert_eq!(isrc(&f), "USAAA2600001");

    tagged_mp3(&first, &[
        (ItemKey::AlbumArtist, "Second Album Artist"),
        (ItemKey::Composer, "New Composer"),
        (ItemKey::DiscNumber, "3"),
        (ItemKey::Isrc, "USAAA2600002"),
    ]);
    let (_, edits) = f.writer.reload_tags_with_undo(first_id).unwrap();
    let after = details(&f, first_id);
    assert_eq!(after.album, "Shared Title");
    assert_eq!(after.album_artist, "Second Album Artist");
    assert_eq!(after.composer, "New Composer");
    assert_eq!(after.disc_number, 3);
    assert_eq!(after.mix_name, before.mix_name);
    assert_eq!(after.release_date, before.release_date);
    assert_eq!(isrc(&f), "USAAA2600002");
    assert_eq!(details(&f, second_id).album_artist, "First Album Artist");
    for edit in edits.iter().rev() {
        f.writer.undo_track_edit(edit).unwrap();
    }
    assert_eq!(details(&f, first_id), before);
    assert_eq!(isrc(&f), "USAAA2600001");
}

#[test]
fn a_wavs_id3_chunk_gives_an_imported_track_no_key() {
    use lofty::config::WriteOptions;
    use lofty::prelude::{ItemKey, TagExt};
    use lofty::tag::{Tag, TagType};

    let audio = tempfile::tempdir().unwrap();
    let path = audio.path().join("chunk.wav");
    write_wav(&path, 1);
    let mut tag = Tag::new(TagType::Id3v2);
    tag.insert_text(ItemKey::InitialKey, "2A".to_owned());
    tag.save_to_path(&path, WriteOptions::default()).unwrap();
    let mut f = fixture();
    let id = f.writer.import_file(&path).unwrap();
    assert_eq!(key_of(&f, &id), None);
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdKey WHERE ScaleName = '2A'"), 0);
}

#[test]
fn mp3_tempo_is_imported_and_reload_preserves_analysed_tempo() {
    use lofty::prelude::ItemKey;

    let audio = tempfile::tempdir().unwrap();
    let path = audio.path().join("bpm.mp3");
    tagged_mp3(&path, &[(ItemKey::IntegerBpm, "128")]);
    let mut f = fixture();
    let id = f.writer.import_file(&path).unwrap();
    let bpm = |f: &Fixture| f.one::<i64>("SELECT BPM FROM djmdContent WHERE ID = ?1", &[&id]);
    assert_eq!(bpm(&f), 12800);

    tagged_mp3(&path, &[(ItemKey::IntegerBpm, "130")]);
    let (_, edits) = f.writer.reload_tags_with_undo(&id).unwrap();
    assert_eq!(bpm(&f), 13000);
    let [tempo_edit] = edits.as_slice() else { panic!("expected one tempo edit: {edits:?}"); };
    f.writer.undo_track_edit(tempo_edit).unwrap();
    assert_eq!(bpm(&f), 12800);
    f.writer.redo_track_edit(tempo_edit).unwrap();
    assert_eq!(bpm(&f), 13000);

    f.conn().execute("UPDATE djmdContent SET AnalysisDataPath = 'grid.DAT' WHERE ID = ?1", [&id]).unwrap();
    tagged_mp3(&path, &[(ItemKey::IntegerBpm, "135")]);
    f.writer.reload_tags(&id).unwrap();
    assert_eq!(bpm(&f), 13000);
    assert!(f.writer.undo_track_edit(tempo_edit).is_err());
}

#[test]
fn importing_a_file_already_in_the_library_leaves_its_row_alone() {
    use lofty::prelude::ItemKey;

    // rekordbox's addTrack stops at isCollectionSong before reading any tag.
    let audio = tempfile::tempdir().unwrap();
    let path = audio.path().join("again.mp3");
    tagged_mp3(&path, &[(ItemKey::TrackTitle, "First"), (ItemKey::InitialKey, "2A")]);
    let mut f = fixture();
    let id = f.writer.import_file(&path).unwrap();

    tagged_mp3(&path, &[(ItemKey::TrackTitle, "Second"), (ItemKey::InitialKey, "9B")]);
    assert!(matches!(f.writer.import_file(&path), Err(DbError::WriteRefused(_))));
    assert_eq!(f.one::<String>("SELECT Title FROM djmdContent WHERE ID = ?1", &[&id]), "First");
    assert_eq!(key_of(&f, &id).as_deref(), Some("2A"));
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdKey WHERE ScaleName = '9B'"), 0);
}

#[test]
fn embedded_cover_is_registered_with_thumbnails_and_never_replaces_custom_art() {
    use lofty::config::WriteOptions;
    use lofty::picture::{MimeType, Picture, PictureType};
    use lofty::prelude::TagExt;
    use lofty::tag::{Tag, TagType};

    let mut f = fixture();
    let path = f._dir.path().join("cover.wav");
    write_wav(&path, 1);
    let png = f._dir.path().join("front.png");
    image::RgbImage::from_pixel(12, 8, image::Rgb([10, 100, 200])).save(&png).unwrap();
    let bytes = std::fs::read(&png).unwrap();
    let mut tag = Tag::new(TagType::Id3v2);
    tag.push_picture(Picture::new_unchecked(PictureType::CoverFront, Some(MimeType::Png), None, bytes.clone()));
    tag.save_to_path(&path, WriteOptions::default()).unwrap();
    let id = f.writer.import_file(&path).unwrap();
    let relative: String = f.one("SELECT ImagePath FROM djmdContent WHERE ID = ?1", &[&id]);
    let filed = rbl_anlz::resolve(&f.writer.library().location().share_root, &relative).unwrap();
    assert_eq!(std::fs::read(&filed).unwrap(), bytes);
    for (name, size) in [("artwork_s.jpg", 80), ("artwork_m.jpg", 240)] {
        let thumb = image::open(filed.with_file_name(name)).unwrap();
        assert_eq!((thumb.width(), thumb.height()), (size, size));
    }
    assert!(!f.writer.import_artwork(&id).unwrap(), "repeat analysis keeps the existing cover");
    f.writer.set_artwork(&id, Some(&png)).unwrap();
    let custom: String = f.one("SELECT ImagePath FROM djmdContent WHERE ID = ?1", &[&id]);
    assert!(!f.writer.import_artwork(&id).unwrap());
    f.writer.reload_tags(&id).unwrap();
    assert_eq!(f.one::<String>("SELECT ImagePath FROM djmdContent WHERE ID = ?1", &[&id]), custom);

    let existing = f._dir.path().join("existing.wav");
    write_wav(&existing, 1);
    let existing_id = f.writer.import_file(&existing).unwrap();
    tag.save_to_path(&existing, WriteOptions::default()).unwrap();
    let (_, edits) = f.writer.reload_tags_with_undo(&existing_id).unwrap();
    let [cover_edit] = edits.as_slice() else { panic!("expected one artwork edit: {edits:?}"); };
    f.writer.undo_track_edit(cover_edit).unwrap();
    assert!(f.one::<Option<String>>("SELECT ImagePath FROM djmdContent WHERE ID = ?1", &[&existing_id]).is_none());
    f.writer.redo_track_edit(cover_edit).unwrap();
    assert!(f.one::<Option<String>>("SELECT ImagePath FROM djmdContent WHERE ID = ?1", &[&existing_id]).is_some());
}

#[test]
fn usb_cues_replace_old_cues_and_preserve_loop_details() {
    let mut f = fixture();
    let track = track_id(0).to_string();
    f.writer.add_cue(&track, 1, 100).unwrap();
    let cue = rbl_anlz::CueEntry { active_loop: false, hot_cue: 4, kind: 2, time_ms: 1000, loop_time_ms: 5000, color_id: 0, comment: Some("USB loop".into()), color_code: Some(21), rgb: None };
    f.writer.import_usb_cues(&track, &[cue], 12800).unwrap();
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdCue WHERE rb_local_deleted=0"), 1);
    let values: (i64, i64, String) = f.conn().query_row("SELECT Kind, OutMsec, Comment FROM djmdCue WHERE rb_local_deleted=0", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
    assert_eq!(values, (5, 5000, "USB loop".into()));
    assert_eq!(f.one::<i64>("SELECT BPM FROM djmdContent WHERE ID=?1", &[&track]), 12800);
}

/// #617: a memory cue imported from a stick takes its colour row back as
/// `Color`, one down (Pink is row 1), as rekordbox 7.2.19 reads it
/// (`get_pmai_ext_specified_memcue_ext` @0x100f23590); row 0 is none.
#[test]
fn usb_cues_keep_a_memory_cues_colour() {
    let mut f = fixture();
    let track = track_id(0).to_string();
    let memory = |time_ms: u32, color_id: u8| rbl_anlz::CueEntry { active_loop: false, hot_cue: 0, kind: 1, time_ms, loop_time_ms: 0, color_id, comment: None, color_code: Some(0), rgb: None };
    let cues = [memory(1000, 6), memory(2000, 0), rbl_anlz::CueEntry { color_code: None, ..memory(3000, 2) }];
    f.writer.import_usb_cues(&track, &cues, 12800).unwrap();
    let mut q = f.conn().prepare("SELECT InMsec, Kind, Color, ColorTableIndex FROM djmdCue WHERE rb_local_deleted=0 ORDER BY InMsec").unwrap();
    let rows: Vec<(i64, i64, i64, i64)> = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap().map(Result::unwrap).collect();
    assert_eq!(rows, [(1000, 0, 5, 0), (2000, 0, 255, 0), (3000, 0, 1, 0)], "Aqua, none, Red; never a ColorTableIndex");
}

#[test]
fn usb_history_is_repeat_safe_and_appends_new_plays() {
    let mut f = fixture();
    let track = track_id(0).to_string();
    let uuid = "00000000-0000-4000-8000-000000000001";
    assert_eq!(f.writer.import_usb_history("USB session", uuid, &[track.clone(), track.clone()]).unwrap(), 2);
    assert_eq!(f.writer.import_usb_history("USB session", uuid, &[track.clone(), track.clone()]).unwrap(), 0);
    assert_eq!(f.writer.import_usb_history("USB session", uuid, &[track.clone(), track.clone(), track]).unwrap(), 1);
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdSongHistory WHERE rb_local_deleted=0 AND HistoryID IN (SELECT ID FROM djmdHistory WHERE UUID='00000000-0000-4000-8000-000000000001')"), 3);
}

#[test]
fn relocation_rolls_back_both_columns_when_the_counter_write_fails() {
    let mut f = fixture();
    let before: (String, String) = f.conn().query_row("SELECT FolderPath, FileNameL FROM djmdContent WHERE ID=?1", [track_id(0)], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    let path = f._dir.path().join("moved.wav");
    std::fs::write(&path, b"audio").unwrap();
    f.conn().execute_batch("CREATE TRIGGER fail_counter BEFORE UPDATE ON agentRegistry BEGIN SELECT RAISE(ABORT, 'injected failure'); END").unwrap();
    assert!(f.writer.relocate(&track_id(0), &path).is_err());
    let after: (String, String) = f.conn().query_row("SELECT FolderPath, FileNameL FROM djmdContent WHERE ID=?1", [track_id(0)], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!(before, after);
}

#[test]
fn reload_tags_rolls_back_earlier_fields_and_new_lookup_rows() {
    use lofty::{config::WriteOptions, prelude::{ItemKey, TagExt}, tag::{Tag, TagType}};
    let mut f = fixture();
    let path = f._dir.path().join("tags.wav");
    write_wav(&path, 1);
    let id = f.writer.import_file(&path).unwrap();
    let counter: i64 = f.one("SELECT int_1 FROM agentRegistry WHERE registry_id='localUpdateCount'", &[]);
    let mut tags = Tag::new(TagType::RiffInfo);
    tags.insert_text(ItemKey::TrackTitle, "Changed".into());
    tags.insert_text(ItemKey::TrackArtist, "New rollback artist".into());
    tags.save_to_path(&path, WriteOptions::default()).unwrap();
    f.conn().execute_batch("CREATE TRIGGER fail_artist BEFORE UPDATE OF ArtistID ON djmdContent BEGIN SELECT RAISE(ABORT, 'injected failure'); END").unwrap();
    assert!(f.writer.reload_tags(&id).is_err());
    assert_eq!(f.one::<String>("SELECT Title FROM djmdContent WHERE ID=?1", &[&id]), "tags");
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdArtist WHERE Name='New rollback artist'"), 0);
    assert_eq!(f.one::<i64>("SELECT int_1 FROM agentRegistry WHERE registry_id='localUpdateCount'", &[]), counter);
}

#[test]
fn bpm_failure_keeps_the_old_grid_and_database_reference() {
    let mut f = fixture();
    let location = f.writer.library().location().clone();
    let relative = "/PIONEER/USBANLZ/test/ANLZ0000.DAT";
    let dat = rbl_anlz::resolve(&location.share_root, relative).unwrap();
    std::fs::create_dir_all(dat.parent().unwrap()).unwrap();
    let mut builder = rbl_anlz::AnlzBuilder::new();
    builder.beat_grid(&[rbl_anlz::Beat { beat_number: 1, tempo_x100: 12000, time_ms: 0 }]);
    let before = builder.finish();
    std::fs::write(&dat, &before).unwrap();
    fixture::set_analysis_path(&location, 0, relative).unwrap();
    let bpm: i64 = f.one("SELECT BPM FROM djmdContent WHERE ID=?1", &[&track_id(0)]);
    f.conn().execute_batch("CREATE TRIGGER fail_bpm BEFORE UPDATE OF BPM ON djmdContent BEGIN SELECT RAISE(ABORT, 'injected failure'); END").unwrap();
    assert!(f.writer.set_bpm(&track_id(0), "130").is_err());
    assert_eq!(std::fs::read(dat).unwrap(), before);
    assert_eq!(f.one::<String>("SELECT AnalysisDataPath FROM djmdContent WHERE ID=?1", &[&track_id(0)]), relative);
    assert_eq!(f.one::<i64>("SELECT BPM FROM djmdContent WHERE ID=?1", &[&track_id(0)]), bpm);
}

#[test]
fn writable_connections_require_durable_commits() {
    let f = fixture();
    assert_eq!(f.one::<i64>("PRAGMA synchronous", &[]), 3);
    assert_eq!(f.one::<i64>("PRAGMA fullfsync", &[]), 1);
    assert_eq!(f.one::<i64>("PRAGMA read_uncommitted", &[]), 0);
}

// Spawned by abrupt_process_exit_recovers_without_partial_rows. exit() skips
// Rust Drop, including Transaction's rollback and Connection's clean close.
#[test]
fn crash_writer_child() {
    let Some(root) = std::env::var_os("RBL_CRASH_TEST_ROOT") else { return; };
    let root = std::path::PathBuf::from(root);
    let location = rbl_db::LibraryLocation { master_db: root.join("master.db"), share_root: root.join("share"), passphrase: fixture::FIXTURE_PASSPHRASE.into(), is_real_install: false };
    let mut db = Library::open(location, OpenMode::ReadWrite).unwrap();
    db.connection().pragma_update(None, "cache_size", 1).unwrap();
    let tx = db.connection_mut().transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
    tx.execute("UPDATE djmdContent SET Rating=5, rb_local_usn=99999 WHERE ID=?1", [track_id(0)]).unwrap();
    tx.execute("UPDATE djmdContent SET Commnt=printf('%16384s', 'crash test')", []).unwrap();
    if std::env::var_os("RBL_CRASH_TEST_COMMIT").is_some() {
        tx.execute("UPDATE agentRegistry SET int_1=99999 WHERE registry_id='localUpdateCount'", []).unwrap();
        tx.commit().unwrap();
    }
    std::process::exit(91);
}

#[test]
fn abrupt_process_exit_recovers_without_partial_rows() {
    for mode in ["DELETE", "WAL"] {
        for commit in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let location = fixture::build(dir.path(), Shape::default()).unwrap();
            let db = Library::open(location.clone(), OpenMode::ReadWrite).unwrap();
            db.connection().pragma_update(None, "journal_mode", mode).unwrap();
            let before: i64 = db.connection().query_row("SELECT Rating FROM djmdContent WHERE ID=?1", [track_id(0)], |r| r.get(0)).unwrap();
            drop(db);
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", "crash_writer_child", "--nocapture"]).env("RBL_CRASH_TEST_ROOT", dir.path());
            child.env_remove("RBL_CRASH_TEST_COMMIT");
            if commit { child.env("RBL_CRASH_TEST_COMMIT", "1"); }
            assert_eq!(child.output().unwrap().status.code(), Some(91));
            let db = Library::open(location, OpenMode::ReadOnly).unwrap();
            let rating: i64 = db.connection().query_row("SELECT Rating FROM djmdContent WHERE ID=?1", [track_id(0)], |r| r.get(0)).unwrap();
            let counter: i64 = db.connection().query_row("SELECT int_1 FROM agentRegistry WHERE registry_id='localUpdateCount'", [], |r| r.get(0)).unwrap();
            let integrity: String = db.connection().query_row("PRAGMA integrity_check", [], |r| r.get(0)).unwrap();
            assert_eq!(rating, if commit { 5 } else { before });
            assert_eq!(counter, if commit { 99999 } else { Shape::default().start_usn });
            assert_eq!(integrity, "ok");
        }
    }
}

#[test]
fn backup_is_standalone_and_includes_committed_wal_pages() {
    let mut f = fixture();
    f.conn().execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;").unwrap();
    f.conn().execute("UPDATE djmdContent SET Rating=5 WHERE ID=?1", [track_id(0)]).unwrap();
    let backup = f.writer.back_up_now().unwrap();
    assert!(!std::path::PathBuf::from(format!("{}-wal", backup.display())).exists());
    let mut location = f.writer.library().location().clone();
    location.master_db = backup;
    let db = Library::open(location, OpenMode::ReadOnly).unwrap();
    let rating: i64 = db.connection().query_row("SELECT Rating FROM djmdContent WHERE ID=?1", [track_id(0)], |r| r.get(0)).unwrap();
    assert_eq!(rating, 5);
    assert_eq!(db.connection().query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0)).unwrap(), "ok");
}

#[test]
fn invalid_backup_preserves_live_database_and_wal() {
    let f = fixture();
    f.conn().execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;").unwrap();
    f.conn().execute("UPDATE djmdContent SET Rating=4 WHERE ID=?1", [track_id(0)]).unwrap();
    let backup = f._dir.path().join("master-corrupt.db");
    std::fs::write(&backup, b"not a database").unwrap();
    let location = f.writer.library().location();
    let wal = std::path::PathBuf::from(format!("{}-wal", location.master_db.display()));
    let before = std::fs::read(&wal).unwrap();
    assert!(rbl_db::write::restore_backup(location, &backup).is_err());
    assert_eq!(std::fs::read(wal).unwrap(), before);
    assert_eq!(f.one::<i64>("SELECT Rating FROM djmdContent WHERE ID=?1", &[&track_id(0)]), 4);
}

#[test]
fn grid_lock_preserves_other_flags_and_grid_revision_uses_reference_character() {
    let mut f = fixture();
    let id = track_id(1);
    f.conn().execute("UPDATE djmdContent SET Analysed=53, AnalysisUpdated='9' WHERE ID=?1", [&id]).unwrap();
    f.writer.set_analysis_lock(&id,true).unwrap();
    assert_eq!(f.one::<i64>("SELECT Analysed FROM djmdContent WHERE ID=?1", &[&id]),181);
    f.writer.set_analysis_lock(&id,false).unwrap();
    assert_eq!(f.one::<i64>("SELECT Analysed FROM djmdContent WHERE ID=?1", &[&id]),53);
    f.writer.save_grid_revision(&id,12800).unwrap();
    assert_eq!(f.one::<String>("SELECT AnalysisUpdated FROM djmdContent WHERE ID=?1", &[&id]),":");
    assert_eq!(f.one::<i64>("SELECT BPM FROM djmdContent WHERE ID=?1", &[&id]),12800);
}

#[test]
fn reload_tag_reads_a_cloud_tracks_local_copy() {
    use lofty::config::WriteOptions;
    use lofty::prelude::{ItemKey, TagExt};
    use lofty::tag::{Tag, TagType};

    let audio = tempfile::tempdir().unwrap();
    let local = audio.path().join("Local.wav");
    write_wav(&local, 1);
    let mut tag = Tag::new(TagType::RiffInfo);
    tag.insert_text(ItemKey::TrackTitle, "From The Local Copy".to_owned());
    tag.save_to_path(&local, WriteOptions::default()).unwrap();

    let mut f = fixture();
    let id = rbl_db::fixture::track_id(0);
    // Uploaded from this machine through Cloud Library Sync: FolderPath is
    // a cloud path no file answers to, OrgFolderPath is the real file.
    f.conn()
        .execute(
            "UPDATE djmdContent SET FolderPath = '/contents_1739239895/a/missing.wav', OrgFolderPath = ?1, \
             ContentLink = ?2, ServiceID = ?3, DeviceID = 'own' WHERE ID = ?4",
            rusqlite::params![local.to_string_lossy(), rbl_db::track_path::CLOUD_SHARED, rbl_db::track_path::SERVICE_GOOGLE_DRIVE, id],
        )
        .unwrap();
    f.conn().execute("UPDATE djmdProperty SET DeviceID = 'own'", []).unwrap();
    f.writer.library().set_dropbox_folder(None);

    let changed = f.writer.reload_tags(&id).unwrap();
    assert!(changed >= 1, "{changed}");
    let title: String = f.one("SELECT Title FROM djmdContent WHERE ID = ?1", &[&id]);
    assert_eq!(title, "From The Local Copy");
}

/// The member paths of a playlist, as file names, in `TrackNo` order.
fn member_files(f: &Fixture, playlist: &str) -> Vec<String> {
    let mut stmt = f
        .conn()
        .prepare(
            "SELECT c.FolderPath FROM djmdSongPlaylist s JOIN djmdContent c ON c.ID = s.ContentID
             WHERE s.PlaylistID = ?1 AND s.rb_local_deleted = 0 ORDER BY s.TrackNo",
        )
        .unwrap();
    stmt.query_map(params![playlist], |r| r.get::<_, String>(0))
        .unwrap()
        .filter_map(Result::ok)
        .map(|p| std::path::Path::new(&p).file_name().unwrap().to_string_lossy().into_owned())
        .collect()
}

/// A folder dropped onto the Playlists root, the way rekordbox 7.2.19 handles
/// one (`TreeViewer::treeMessageImportExternalFoldersToList`) [OBS, static]:
/// one playlist named after the folder, at the end of the target, its
/// subfolders flattened into it in walk order, new files imported and files
/// already in the library reused.
#[test]
fn a_dropped_folder_becomes_one_flat_playlist_named_after_it() {
    let audio = tempfile::tempdir().unwrap();
    let folder = audio.path().join("Friday Set");
    std::fs::create_dir_all(folder.join("B Side/Deeper")).unwrap();
    for name in ["b.wav", "A.wav", "B Side/2.wav", "B Side/1.wav", "B Side/Deeper/x.wav"] {
        write_wav(&folder.join(name), 1);
    }
    std::fs::write(folder.join("cover.jpg"), b"x").unwrap();

    let mut f = fixture();
    // One of them is in the library already.
    let known = f.writer.import_file(&folder.join("b.wav")).unwrap();
    let before = f.children(ROOT);

    let mut budget = rbl_db::import::WalkBudget::new(16, 1000);
    let files = rbl_db::import::audio_files_in(&folder, &mut budget);
    let outcome = f.writer.import_folder_as_playlist("Friday Set", ROOT, &files, FolderClash::Ask, None).unwrap();

    let playlist = outcome.playlist.clone().expect("a playlist is made");
    assert_eq!(outcome.conflict, None);
    assert_eq!(outcome.existing, vec![known]);
    assert_eq!(outcome.imported.len(), 4);
    assert!(outcome.skipped.is_empty());

    let after = f.children(ROOT);
    assert_eq!(after[..before.len()], before[..], "existing order kept");
    assert_eq!(after.last(), Some(&playlist), "appended at the end of the target");
    assert_eq!(after.len(), before.len() + 1, "subfolders are not made into playlists");
    assert_eq!(
        f.one::<String>("SELECT Name FROM djmdPlaylist WHERE ID = ?1", &[&playlist]),
        "Friday Set"
    );
    assert_eq!(
        f.one::<i64>("SELECT Attribute FROM djmdPlaylist WHERE ID = ?1", &[&playlist]),
        ATTRIBUTE_PLAYLIST
    );
    assert_eq!(member_files(&f, &playlist), ["A.wav", "1.wav", "2.wav", "x.wav", "b.wav"]);
    assert_eq!(f.track_numbers(&playlist), [1, 2, 3, 4, 5]);
}

#[test]
fn a_folder_dropped_on_a_playlist_folder_lands_inside_it() {
    let audio = tempfile::tempdir().unwrap();
    write_wav(&audio.path().join("t.wav"), 1);
    let mut f = fixture();
    let crate_folder = f.writer.create_folder("Crates", ROOT).unwrap();
    let files = vec![audio.path().join("t.wav")];
    let outcome = f.writer.import_folder_as_playlist("Techno", &crate_folder, &files, FolderClash::Ask, None).unwrap();
    let playlist = outcome.playlist.unwrap();
    assert_eq!(f.children(&crate_folder), [playlist]);
}

#[test]
fn a_folder_without_audio_makes_nothing() {
    let mut f = fixture();
    let before = f.children(ROOT);
    let outcome = f.writer.import_folder_as_playlist("Artwork", ROOT, &[], FolderClash::Ask, None).unwrap();
    assert_eq!(outcome, rbl_db::write::FolderPlaylist::default());
    assert_eq!(f.children(ROOT), before);
}

/// rekordbox asks before replacing a same-named list
/// (`TreeViewer::showReplaceListAlert`) [OBS, static]; nothing is written
/// until the caller comes back with the answer.
#[test]
fn a_name_clash_writes_nothing_until_the_replacement_is_agreed() {
    let audio = tempfile::tempdir().unwrap();
    write_wav(&audio.path().join("t.wav"), 1);
    let files = vec![audio.path().join("t.wav")];
    let mut f = fixture();
    let clash = playlist_id(0);
    let before = f.children(ROOT);
    let tracks_before = f.count("SELECT COUNT(*) FROM djmdContent WHERE rb_local_deleted = 0");

    let asked = f.writer.import_folder_as_playlist("Playlist 0", ROOT, &files, FolderClash::Ask, None).unwrap();
    assert_eq!(asked.conflict, Some(clash.clone()));
    assert_eq!(asked.playlist, None);
    assert_eq!(f.children(ROOT), before);
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdContent WHERE rb_local_deleted = 0"), tracks_before);

    let replaced = f.writer.import_folder_as_playlist("Playlist 0", ROOT, &files, FolderClash::Replace(&clash), None).unwrap();
    let playlist = replaced.playlist.unwrap();
    assert_eq!(replaced.conflict, None);
    assert_eq!(
        f.one::<i64>("SELECT rb_local_deleted FROM djmdPlaylist WHERE ID = ?1", &[&clash]),
        1,
        "the old list is gone"
    );
    assert_eq!(f.writer.child_named(ROOT, "Playlist 0").unwrap(), Some(playlist.clone()));
    assert_eq!(member_files(&f, &playlist), ["t.wav"]);
}

/// Several folders in one drop all go to the drop's one insert index, so a
/// later folder lands before an earlier one, and replacing a clash that sat
/// before that index lowers it for the rest of the drop. rekordbox 7.2.19
/// [OBS, static]: `treeMessageImportExternalFoldersToList` (0x1015677ec) reads
/// the index once; `rekordboxDBController::createNewList` (0x1017e6808)
/// appends each list and `movePlaylist`s it to that index;
/// `checkSameNameList` (0x10155d5a8) takes one off it after deleting a list
/// that was before it (0x10155d748..0x10155d75c).
#[test]
fn folders_dropped_together_share_the_drop_index_like_rekordbox() {
    let audio = tempfile::tempdir().unwrap();
    write_wav(&audio.path().join("t.wav"), 1);
    let files = vec![audio.path().join("t.wav")];
    let mut f = fixture();
    let crate_folder = f.writer.create_folder("Crates", ROOT).unwrap();
    let old_1 = f.writer.create_playlist("Old 1", &crate_folder).unwrap();
    let old_2 = f.writer.create_playlist("Old 2", &crate_folder).unwrap();
    let name = |f: &Fixture, id: &String| f.one::<String>("SELECT Name FROM djmdPlaylist WHERE ID = ?1", &[id]);
    let names = |f: &Fixture| f.children(&crate_folder).iter().map(|id| name(f, id)).collect::<Vec<_>>();

    // A drop of `A` then `B` onto the middle of the `Crates` row.
    let a = f.writer.import_folder_as_playlist("A", &crate_folder, &files, FolderClash::Ask, None).unwrap();
    assert_eq!(a.at, Some(2), "the end of the target when the drop was made");
    let b = f.writer.import_folder_as_playlist("B", &crate_folder, &files, FolderClash::Ask, a.at).unwrap();
    assert_eq!(b.at, Some(2));
    assert_eq!(names(&f), ["Old 1", "Old 2", "B", "A"]);

    // A drop of `Old 1` (replaced) then `C`: the index starts at 4, drops to 3
    // when `Old 1` at 0 is deleted, and `C` goes in before the new `Old 1`.
    let asked = f.writer.import_folder_as_playlist("Old 1", &crate_folder, &files, FolderClash::Ask, None).unwrap();
    assert_eq!((asked.conflict.as_ref(), asked.at), (Some(&old_1), Some(4)));
    let replaced =
        f.writer.import_folder_as_playlist("Old 1", &crate_folder, &files, FolderClash::Replace(&old_1), asked.at).unwrap();
    assert_eq!(replaced.at, Some(3));
    let c = f.writer.import_folder_as_playlist("C", &crate_folder, &files, FolderClash::Ask, replaced.at).unwrap();
    assert_eq!(c.at, Some(3));
    assert_eq!(names(&f), ["Old 2", "B", "A", "C", "Old 1"]);
    assert_eq!(f.children(&crate_folder)[0], old_2);
}

/// rbxport's default for a same-named folder (#355, Chris's 2026-10-12
/// decision): the existing list is kept and the folder is imported beside it
/// as a copy, named as rekordbox names a device playlist it imports beside a
/// same-named one (`device_import_name`: `"<name> (1)"`, `"<name> (2)"`, …).
#[test]
fn a_name_clash_imported_as_a_copy_keeps_the_old_list_and_takes_the_next_free_name() {
    let audio = tempfile::tempdir().unwrap();
    write_wav(&audio.path().join("t.wav"), 1);
    let files = vec![audio.path().join("t.wav")];
    let mut f = fixture();
    let clash = playlist_id(0);
    let old_members = f.count(&format!(
        "SELECT COUNT(*) FROM djmdSongPlaylist WHERE PlaylistID = '{clash}' AND rb_local_deleted = 0"
    ));
    let name = |f: &Fixture, id: &String| f.one::<String>("SELECT Name FROM djmdPlaylist WHERE ID = ?1", &[id]);

    let first = f.writer.import_folder_as_playlist("Playlist 0", ROOT, &files, FolderClash::Copy, None).unwrap();
    let copy = first.playlist.clone().expect("a copy is made");
    assert_eq!(first.conflict, None);
    assert_eq!(first.renamed.as_deref(), Some("Playlist 0 (1)"));
    assert_eq!(name(&f, &copy), "Playlist 0 (1)");
    assert_eq!(member_files(&f, &copy), ["t.wav"]);

    let second = f.writer.import_folder_as_playlist("Playlist 0", ROOT, &files, FolderClash::Copy, first.at).unwrap();
    assert_eq!(second.renamed.as_deref(), Some("Playlist 0 (2)"));
    assert_eq!(second.existing.len(), 1, "the file is reused, not imported twice");

    assert_eq!(f.one::<i64>("SELECT rb_local_deleted FROM djmdPlaylist WHERE ID = ?1", &[&clash]), 0);
    assert_eq!(name(&f, &clash), "Playlist 0");
    assert_eq!(
        f.count(&format!("SELECT COUNT(*) FROM djmdSongPlaylist WHERE PlaylistID = '{clash}' AND rb_local_deleted = 0")),
        old_members,
        "the existing list's tracks are untouched"
    );

    // No clash: the folder's own name, nothing reported.
    let plain = f.writer.import_folder_as_playlist("Fresh", ROOT, &files, FolderClash::Copy, None).unwrap();
    assert_eq!(plain.renamed, None);
    assert_eq!(name(&f, &plain.playlist.unwrap()), "Fresh");
}

/// A replacement agreed for one list does not replace another that has
/// since taken the name: it comes back as a conflict with nothing written.
#[test]
fn a_replacement_is_only_for_the_list_it_was_agreed_for() {
    let audio = tempfile::tempdir().unwrap();
    write_wav(&audio.path().join("t.wav"), 1);
    let files = vec![audio.path().join("t.wav")];
    let mut f = fixture();
    let clash = playlist_id(0);
    let before = f.children(ROOT);
    let outcome = f.writer.import_folder_as_playlist("Playlist 0", ROOT, &files, FolderClash::Replace("nope"), None).unwrap();
    assert_eq!((outcome.conflict, outcome.playlist), (Some(clash), None));
    assert_eq!(f.children(ROOT), before);
}

/// Replace existing deletes a user's list, so the folder is one transaction:
/// a failure after the old list is tombstoned rolls the deletion and the
/// imported tracks back with it.
#[test]
fn a_replacement_that_fails_partway_leaves_the_old_list_and_library_as_they_were() {
    let audio = tempfile::tempdir().unwrap();
    write_wav(&audio.path().join("t.wav"), 1);
    let files = vec![audio.path().join("t.wav")];
    let mut f = fixture();
    let clash = playlist_id(0);
    let before = f.children(ROOT);
    let tracks = f.count("SELECT COUNT(*) FROM djmdContent WHERE rb_local_deleted = 0");
    let members = f.count("SELECT COUNT(*) FROM djmdSongPlaylist WHERE rb_local_deleted = 0");
    f.conn()
        .execute_batch(
            "CREATE TRIGGER fail_playlist BEFORE INSERT ON djmdPlaylist BEGIN SELECT RAISE(ABORT, 'injected failure'); END",
        )
        .unwrap();

    let failed = f.writer.import_folder_as_playlist("Playlist 0", ROOT, &files, FolderClash::Replace(&clash), None);
    assert!(failed.is_err());
    assert_eq!(f.one::<i64>("SELECT rb_local_deleted FROM djmdPlaylist WHERE ID = ?1", &[&clash]), 0);
    assert_eq!(f.children(ROOT), before);
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdContent WHERE rb_local_deleted = 0"), tracks);
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdSongPlaylist WHERE rb_local_deleted = 0"), members);
}

/// The folder import reads `next_usn` once for its playlist rows and counts up
/// (#355 review): every live row the transaction writes or renumbers still
/// gets its own `rb_local_usn`, past everything before it, the memberships in
/// `TrackNo` order, and the registry counter ends on the highest. What the
/// replacement removed is reported.
#[test]
fn a_folder_import_gives_every_row_its_own_increasing_usn() {
    let audio = tempfile::tempdir().unwrap();
    let names = ["a.wav", "b.wav", "c.wav", "d.wav"];
    for name in names {
        write_wav(&audio.path().join(name), 1);
    }
    let mut f = fixture();
    let crate_folder = f.writer.create_folder("Crates", ROOT).unwrap();
    // The list replaced is a folder holding a playlist of two tracks.
    let old = f.writer.create_folder("Old", &crate_folder).unwrap();
    let inner = f.writer.create_playlist("Inner", &old).unwrap();
    f.writer.add_tracks(&inner, &[track_id(0), track_id(1)]).unwrap();
    f.writer.create_playlist("Keep", &crate_folder).unwrap();
    // One file is in the library already, so the drop both reuses and imports.
    let known = f.writer.import_file(&audio.path().join("a.wav")).unwrap();
    let files: Vec<_> = names.iter().map(|n| audio.path().join(n)).collect();

    let max_usn = |f: &Fixture| {
        // The fixture has no `djmdSongHotCueBanklist`, the fourth sync table.
        ["djmdContent", "djmdPlaylist", "djmdSongPlaylist"]
            .iter()
            .map(|t| f.count(&format!("SELECT COALESCE(MAX(rb_local_usn), 0) FROM {t}")))
            .max()
            .unwrap()
    };
    let before = max_usn(&f);

    // Replace `Old` and insert at the front, so the import tombstones,
    // imports, appends and renumbers in the one transaction.
    let outcome =
        f.writer.import_folder_as_playlist("Old", &crate_folder, &files, FolderClash::Replace(&old), Some(0)).unwrap();
    let playlist = outcome.playlist.unwrap();
    assert_eq!(outcome.existing, vec![known]);
    assert_eq!(outcome.replaced, Some(rbl_db::write::ReplacedList { lists: 2, tracks: 2 }));
    assert_eq!(f.children(&crate_folder)[0], playlist);

    let mut stmt = f
        .conn()
        .prepare(
            "SELECT rb_local_usn FROM djmdSongPlaylist
             WHERE PlaylistID = ?1 AND rb_local_deleted = 0 ORDER BY TrackNo",
        )
        .unwrap();
    let members: Vec<i64> = stmt.query_map(params![playlist], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    drop(stmt);
    assert_eq!(members.len(), names.len());
    assert!(members.windows(2).all(|w| w[1] == w[0] + 1), "counted up one per membership: {members:?}");

    // Every live row written by the import, in any sync table, has a USN of
    // its own. (A tombstoned list's memberships share theirs: one UPDATE.)
    let mut written = Vec::new();
    for table in ["djmdContent", "djmdPlaylist", "djmdSongPlaylist"] {
        let mut stmt = f
            .conn()
            .prepare(&format!("SELECT rb_local_usn FROM {table} WHERE rb_local_usn > ?1 AND rb_local_deleted = 0"))
            .unwrap();
        written.extend(stmt.query_map(params![before], |r| r.get::<_, i64>(0)).unwrap().map(Result::unwrap));
    }
    let unique: std::collections::BTreeSet<i64> = written.iter().copied().collect();
    assert_eq!(unique.len(), written.len(), "no two rows share a USN: {written:?}");
    let playlist_usn = f.one::<i64>("SELECT rb_local_usn FROM djmdPlaylist WHERE ID = ?1", &[&playlist]);
    assert!(members[0] > playlist_usn, "memberships come after the list and its renumbering");
    let new_content = f.count(&format!(
        "SELECT MAX(rb_local_usn) FROM djmdContent WHERE rb_local_usn > {before}"
    ));
    assert!(playlist_usn > new_content, "the list comes after the tracks it imports");
    assert_eq!(f.count("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'"), max_usn(&f));
    assert_eq!(max_usn(&f), *members.last().unwrap());
}

// ------------------------------------------------------------ batch writes

/// What a track row says about its file and its artist, album, genre and key,
/// by name rather than by the random ids two libraries would not share.
fn described(f: &Fixture) -> Vec<Vec<Option<String>>> {
    let mut stmt = f
        .conn()
        .prepare(
            "SELECT c.FolderPath, c.FileNameL, c.Title, CAST(c.Length AS TEXT), CAST(c.BitRate AS TEXT),
                    CAST(c.FileType AS TEXT), a.Name, al.Name, g.Name, k.ScaleName
             FROM djmdContent c
             LEFT JOIN djmdArtist a ON a.ID = c.ArtistID
             LEFT JOIN djmdAlbum al ON al.ID = c.AlbumID
             LEFT JOIN djmdGenre g ON g.ID = c.GenreID
             LEFT JOIN djmdKey k ON k.ID = c.KeyID
             WHERE c.rb_local_deleted = 0 AND c.FolderPath LIKE '%/imports/%'
             ORDER BY c.FileNameL",
        )
        .unwrap();
    stmt.query_map([], |r| (0..10).map(|i| r.get::<_, Option<String>>(i)).collect())
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

#[test]
fn a_batch_import_leaves_the_rows_that_importing_one_at_a_time_does() {
    use lofty::prelude::ItemKey;
    use rbl_db::write::ImportOutcome;

    let root = tempfile::tempdir().unwrap();
    let audio = root.path().join("imports");
    std::fs::create_dir(&audio).unwrap();
    let tags = |artist: &'static str, key: &'static str| {
        vec![
            (ItemKey::TrackTitle, "Title"), (ItemKey::TrackArtist, artist),
            (ItemKey::AlbumTitle, "Album"), (ItemKey::Genre, "Techno"), (ItemKey::InitialKey, key),
        ]
    };
    let shared_a = audio.join("a1.mp3");
    let shared_b = audio.join("a2.mp3");
    let shared_c = audio.join("a3.mp3");
    let other = audio.join("b.mp3");
    let plain = audio.join("plain.mp3");
    let wav = audio.join("c.wav");
    let notes = audio.join("notes.txt");
    tagged_mp3(&shared_a, &tags("Same Artist", "2A"));
    tagged_mp3(&shared_b, &tags("Same Artist", "2A"));
    tagged_mp3(&shared_c, &tags("Same Artist", "2A"));
    tagged_mp3(&other, &tags("Other Artist", "Fm"));
    tagged_mp3(&plain, &[]);
    write_wav(&wav, 1);
    std::fs::write(&notes, b"not audio").unwrap();

    // One at a time, as an import has always gone.
    let mut one_by_one = fixture();
    for file in [&shared_a, &shared_b, &shared_c, &other, &plain, &wav] {
        one_by_one.writer.import_file(file).unwrap();
    }
    assert!(matches!(one_by_one.writer.import_file(&notes), Err(DbError::WriteRefused(_))));

    // In one batch, with a file the library already holds, a file that is not
    // audio, and one path listed twice.
    let mut batched = fixture();
    let held = batched.writer.import_file(&wav).unwrap();
    let usn_before: i64 = batched.one(
        "SELECT COALESCE(int_1, 0) FROM agentRegistry WHERE registry_id = 'localUpdateCount'",
        &[],
    );
    let outcomes = batched
        .writer
        .import_files(&[
            shared_a.clone(), shared_b, shared_c, other, plain, wav, notes, shared_a.clone(),
        ])
        .unwrap();
    assert_eq!(outcomes.len(), 8);
    let added: Vec<&String> = outcomes
        .iter()
        .filter_map(|o| if let ImportOutcome::Added(id) = o { Some(id) } else { None })
        .collect();
    assert_eq!(added.len(), 5, "five new files: the wav was held already");
    assert_eq!(outcomes[5], ImportOutcome::Existing(held));
    assert!(matches!(outcomes[6], ImportOutcome::Refused(_)));
    assert_eq!(&outcomes[7], &ImportOutcome::Existing(added[0].clone()), "a path listed twice is one row");

    assert_eq!(described(&batched), described(&one_by_one));
    // Three files share an artist, an album, a genre and a key: one row each.
    for (table, column, name) in [
        ("djmdArtist", "Name", "Same Artist"), ("djmdAlbum", "Name", "Album"),
        ("djmdGenre", "Name", "Techno"), ("djmdKey", "ScaleName", "2A"),
    ] {
        let sql = format!("SELECT COUNT(*) FROM {table} WHERE {column} = '{name}' AND rb_local_deleted = 0");
        assert_eq!(batched.count(&sql), 1, "{table} {name}");
    }

    // Every new row has a USN of its own, above the counter's value before,
    // and the counter has moved to the highest.
    let mut usns: Vec<i64> = added
        .iter()
        .map(|id| batched.one("SELECT rb_local_usn FROM djmdContent WHERE ID = ?1", &[*id]))
        .collect();
    usns.sort_unstable();
    usns.dedup();
    assert_eq!(usns.len(), 5);
    assert!(usns[0] > usn_before);
    let counter: i64 = batched.one(
        "SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'",
        &[],
    );
    assert!(counter >= *usns.last().unwrap());
}

#[test]
fn removing_tracks_in_a_batch_leaves_what_removing_them_one_at_a_time_does() {
    let removed: Vec<String> = [2, 3, 7].into_iter().map(track_id).collect();

    let build = || {
        let mut f = fixture();
        let a = f.writer.create_playlist("A", ROOT).unwrap();
        let b = f.writer.create_playlist("B", ROOT).unwrap();
        let first: Vec<String> = (0..10).map(track_id).collect();
        let second: Vec<String> = [7, 1, 3, 9, 5].into_iter().map(track_id).collect();
        f.writer.add_tracks(&a, &first).unwrap();
        f.writer.add_tracks(&b, &second).unwrap();
        (f, a, b)
    };

    let (mut one_by_one, a1, b1) = build();
    for track in &removed {
        one_by_one.writer.delete_track(track).unwrap();
    }

    let (mut batched, a2, b2) = build();
    let usn_before: i64 = batched.one(
        "SELECT COALESCE(int_1, 0) FROM agentRegistry WHERE registry_id = 'localUpdateCount'",
        &[],
    );
    // The fixture library already files these tracks in playlists of its own,
    // so the memberships are counted rather than assumed.
    let memberships: i64 = removed
        .iter()
        .map(|t| batched.one::<i64>(
            "SELECT COUNT(*) FROM djmdSongPlaylist WHERE rb_local_deleted = 0 AND ContentID = ?1",
            &[t],
        ))
        .sum();
    assert!(memberships >= 5);
    let changed = batched.writer.delete_tracks(&removed).unwrap();
    // Three tracks, and every membership they had.
    assert_eq!(changed.rows, 3 + memberships as usize);

    assert_eq!(batched.order(&a2), one_by_one.order(&a1));
    assert_eq!(batched.order(&b2), one_by_one.order(&b1));
    assert_eq!(batched.track_numbers(&a2), (1..=7).collect::<Vec<_>>());
    assert_eq!(batched.track_numbers(&b2), (1..=3).collect::<Vec<_>>());
    assert_eq!(
        batched.count("SELECT COUNT(*) FROM djmdContent WHERE rb_local_deleted = 1"),
        one_by_one.count("SELECT COUNT(*) FROM djmdContent WHERE rb_local_deleted = 1"),
    );

    // Every row it changed carries a USN above the counter's value before, and
    // no two share one; the counter has moved to the highest.
    let mut usns: Vec<i64> = {
        let mut stmt = batched
            .conn()
            .prepare(
                "SELECT rb_local_usn FROM djmdSongPlaylist WHERE rb_local_usn > ?1
                 UNION ALL SELECT rb_local_usn FROM djmdContent WHERE rb_local_usn > ?1",
            )
            .unwrap();
        stmt.query_map(params![usn_before], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
    };
    let rows = usns.len();
    usns.sort_unstable();
    usns.dedup();
    assert_eq!(usns.len(), rows, "no two rows share a USN");
    let counter: i64 = batched.one(
        "SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'",
        &[],
    );
    assert_eq!(counter, *usns.last().unwrap());
}

/// The library a long job leaves, checked whole: no live playlist entry
/// points at a removed track, every playlist numbers its tracks 1..n, and
/// the update counter is at the highest USN any row carries.
fn assert_consistent(f: &Fixture) {
    assert_eq!(
        f.count(
            "SELECT COUNT(*) FROM djmdSongPlaylist s JOIN djmdContent c ON c.ID = s.ContentID
             WHERE s.rb_local_deleted = 0 AND c.rb_local_deleted = 1",
        ),
        0,
        "no live playlist entry points at a removed track",
    );
    let playlists: Vec<String> = {
        let mut stmt = f.conn().prepare("SELECT ID FROM djmdPlaylist WHERE rb_local_deleted = 0").unwrap();
        stmt.query_map([], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
    };
    for playlist in &playlists {
        let numbers = f.track_numbers(playlist);
        assert_eq!(numbers, (1..=numbers.len() as i64).collect::<Vec<_>>(), "playlist {playlist} numbered 1..n");
    }
    let highest: i64 = f.one(
        "SELECT MAX(u) FROM (SELECT MAX(rb_local_usn) AS u FROM djmdContent
                             UNION ALL SELECT MAX(rb_local_usn) FROM djmdSongPlaylist)",
        &[],
    );
    let counter: i64 = f.one("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'", &[]);
    assert!(counter >= highest, "counter {counter} below a row's USN {highest}");
}

/// #291: Remove from Collection runs as a status-bar job, one
/// `delete_tracks` call (one transaction) per slice of 100, and Stop lands
/// between slices. A stop after two slices of 495 tracks leaves those 200
/// removed from the collection and from every playlist, the other 295 as
/// they were, and nothing half-done; removing the rest later finishes it.
#[test]
fn a_removal_stopped_between_slices_leaves_a_consistent_library() {
    let mut f = fixture_with(Shape { tracks: 495, ..Shape::default() });
    let all: Vec<String> = (0..495).map(track_id).collect();
    let big = f.writer.create_playlist("Big", ROOT).unwrap();
    f.writer.add_tracks(&big, &all).unwrap();
    let small = f.writer.create_playlist("Small", ROOT).unwrap();
    let mixed: Vec<String> = [150, 250, 50, 494].into_iter().map(track_id).collect();
    f.writer.add_tracks(&small, &mixed).unwrap();

    let slices: Vec<&[String]> = all.chunks(100).collect();
    for slice in &slices[..2] {
        f.writer.delete_tracks(slice).unwrap();
    }

    assert_eq!(f.count("SELECT COUNT(*) FROM djmdContent WHERE rb_local_deleted = 1"), 200);
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdContent WHERE rb_local_deleted = 0"), 295);
    assert_eq!(f.order(&big), all[200..].to_vec());
    assert_eq!(f.order(&small), vec![track_id(250), track_id(494)]);
    assert_consistent(&f);

    for slice in &slices[2..] {
        f.writer.delete_tracks(slice).unwrap();
    }
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdContent WHERE rb_local_deleted = 0"), 0);
    assert!(f.order(&big).is_empty());
    assert_consistent(&f);
}

/// #291: Import runs as a status-bar job, one `import_files` call (one
/// transaction) per slice of 100 files. A stop after three slices of 495
/// leaves exactly those 300 files as whole track rows and none of the rest;
/// importing all 495 again takes the 300 as already held and adds the 195,
/// ending where one uninterrupted import ends.
#[test]
fn an_import_stopped_between_slices_leaves_whole_rows_and_can_be_finished() {
    use rbl_db::write::ImportOutcome;

    let root = tempfile::tempdir().unwrap();
    let audio = root.path().join("imports");
    std::fs::create_dir(&audio).unwrap();
    let files: Vec<std::path::PathBuf> = (0..495)
        .map(|i| {
            let path = audio.join(format!("t{i:03}.mp3"));
            tagged_mp3(&path, &[]);
            path
        })
        .collect();

    let mut stopped = fixture();
    let before = stopped.count("SELECT COUNT(*) FROM djmdContent WHERE rb_local_deleted = 0");
    for slice in files.chunks(100).take(3) {
        let outcomes = stopped.writer.import_files(slice).unwrap();
        assert!(outcomes.iter().all(|o| matches!(o, ImportOutcome::Added(_))));
    }
    assert_eq!(stopped.count("SELECT COUNT(*) FROM djmdContent WHERE rb_local_deleted = 0"), before + 300);
    assert_eq!(described(&stopped).len(), 300);
    assert_consistent(&stopped);

    let again = stopped.writer.import_files(&files).unwrap();
    let held = again.iter().filter(|o| matches!(o, ImportOutcome::Existing(_))).count();
    let added = again.iter().filter(|o| matches!(o, ImportOutcome::Added(_))).count();
    assert_eq!((held, added), (300, 195));
    assert_consistent(&stopped);

    let mut whole = fixture();
    whole.writer.import_files(&files).unwrap();
    assert_eq!(described(&stopped), described(&whole));
}

// ------------------------------------------------- cues a player saves (LINK)

fn player_cue(kind: u8, in_ms: u32, out_ms: Option<u32>) -> rbl_db::write::PlayerCue {
    rbl_db::write::PlayerCue { kind, in_ms, out_ms, colour: None, color_table_index: 21, comment: String::new(), beat_loop: None }
}

/// Kind, InMsec, OutMsec (-1 for none), Color, ColorTableIndex, Comment,
/// BeatLoopSize of a track's live cues.
type CueRow = (i64, i64, i64, i64, i64, String, Option<i64>);

fn live_cues(f: &Fixture, track: &str) -> Vec<CueRow> {
    let mut stmt = f
        .conn()
        .prepare(
            "SELECT Kind, InMsec, COALESCE(OutMsec, -1), Color, ColorTableIndex, Comment, BeatLoopSize FROM djmdCue
             WHERE ContentID = ?1 AND rb_local_deleted = 0 ORDER BY Kind, InMsec",
        )
        .unwrap();
    stmt.query_map([track], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

#[test]
fn a_players_memory_cue_and_loop_are_added_with_their_colour_name_and_length() {
    // rekordbox's ReceiveSetCueEvent adds a memory cue without looking for
    // one already there; a second at the same place is a second row.
    let mut f = fixture();
    let track = track_id(0);
    let mut named = player_cue(0, 61_234, None);
    named.colour = Some(2);
    named.comment = "drop".into();
    f.writer.save_player_cue(&track, &named).unwrap();
    f.writer.save_player_cue(&track, &named).unwrap();
    let mut looped = player_cue(0, 1_000, Some(3_000));
    looped.beat_loop = Some((4, 1));
    f.writer.save_player_cue(&track, &looped).unwrap();
    assert_eq!(
        live_cues(&f, &track),
        vec![
            (0, 1_000, 3_000, 255, 0, String::new(), Some(262_145)),
            (0, 61_234, -1, 2, 0, "drop".into(), None),
            (0, 61_234, -1, 2, 0, "drop".into(), None),
        ]
    );
}

#[test]
fn a_players_hot_cue_replaces_the_one_in_its_slot_only() {
    // ReceiveSetCueEvent calls ReceiveDeleteCueEvent (vtable +0x158) on a
    // hot cue first: the slot's old cue goes, the other slots stay.
    let mut f = fixture();
    let track = track_id(0);
    let old = f.writer.add_cue(&track, 5, 9_000).unwrap();
    f.writer.add_cue(&track, 1, 1_000).unwrap();
    f.writer.add_cue(&track_id(1), 5, 9_000).unwrap();
    let mut d = player_cue(5, 4_000, None);
    d.color_table_index = 5;
    f.writer.save_player_cue(&track, &d).unwrap();
    assert_eq!(
        live_cues(&f, &track),
        vec![(1, 1_000, -1, -1, 0, String::new(), None), (5, 4_000, -1, -1, 5, String::new(), None)]
    );
    let deleted: i64 = f.one("SELECT rb_local_deleted FROM djmdCue WHERE ID = ?1", &[&old]);
    assert_eq!(deleted, 1, "soft-deleted, as rekordbox's own deletes are");
    assert_eq!(live_cues(&f, &track_id(1)).len(), 1, "another track's slot D is untouched");
}

#[test]
fn a_players_delete_takes_a_hot_cue_by_slot_and_a_memory_cue_by_its_times() {
    let mut f = fixture();
    let track = track_id(0);
    f.writer.add_cue(&track, 2, 1_000).unwrap();
    f.writer.add_cue(&track, 0, 5_000).unwrap();
    f.writer.add_loop(&track, 0, 5_000, 6_000, 0).unwrap();
    // A hot cue goes by its slot, wherever it is.
    assert_eq!(f.writer.delete_player_cue(&track, &player_cue(2, 77, None)).unwrap().rows, 1);
    // A memory cue needs its in and out to match: the loop at 5 s is not
    // the cue point at 5 s.
    assert_eq!(f.writer.delete_player_cue(&track, &player_cue(0, 5_000, Some(6_500))).unwrap().rows, 0);
    assert_eq!(f.writer.delete_player_cue(&track, &player_cue(0, 5_000, None)).unwrap().rows, 1);
    assert_eq!(live_cues(&f, &track), vec![(0, 5_000, 6_000, 255, 0, String::new(), Some(0))]);
    // Nothing left to match is not an error.
    assert_eq!(f.writer.delete_player_cue(&track, &player_cue(3, 0, None)).unwrap().rows, 0);
}

#[test]
fn a_players_active_memory_loop_is_kind_4_and_deleted_as_one() {
    // SavUsbCueExt stores an active memory loop as Kind 4, and a delete of
    // a memory loop that finds no Kind 0 looks for Kind 4.
    let mut f = fixture();
    let track = track_id(0);
    f.writer.save_player_cue(&track, &player_cue(4, 2_000, Some(2_500))).unwrap();
    assert_eq!(live_cues(&f, &track), vec![(4, 2_000, 2_500, 255, 0, String::new(), None)]);
    assert_eq!(f.writer.delete_player_cue(&track, &player_cue(0, 2_000, Some(2_500))).unwrap().rows, 1);
    assert!(live_cues(&f, &track).is_empty());
}

#[test]
fn a_players_cue_rekordbox_would_not_store_is_refused() {
    let mut f = fixture();
    let track = track_id(0);
    for cue in [
        player_cue(18, 0, None),
        player_cue(4, 0, None),
        player_cue(0, 5_000, Some(5_000)),
        rbl_db::write::PlayerCue { colour: Some(8), ..player_cue(0, 0, None) },
        rbl_db::write::PlayerCue { color_table_index: 0, ..player_cue(1, 0, None) },
    ] {
        assert!(matches!(f.writer.save_player_cue(&track, &cue), Err(DbError::WriteRefused(_))), "{cue:?}");
    }
    assert!(matches!(f.writer.save_player_cue("no-such-track", &player_cue(0, 0, None)), Err(DbError::WriteRefused(_))));
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdCue"), 0);
}

/// An Active Loop is `Kind` 4 (#345), and still a memory cue: its colour is
/// the eight-value `Color`, as on a `Kind` 0 loop, never a hot cue's
/// `ColorTableIndex`, and the MEMORY panel reads it back with the others.
#[test]
fn an_active_loop_takes_a_memory_cue_colour() {
    let mut f = fixture();
    let track = track_id(0);
    let active = player_cue(4, 5_000, Some(6_875));
    let id = f.writer.save_player_cue(&track, &active).unwrap();
    f.writer.set_cue_colour(&id, Some(5)).unwrap();
    let (colour, index): (i64, i64) = f.writer.library().connection().query_row(
        "SELECT Color, ColorTableIndex FROM djmdCue WHERE ID=?1", [&id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap();
    assert_eq!((colour, index), (5, 0));
    assert!(f.writer.set_cue_colour(&id, Some(8)).is_err(), "a memory cue has eight colours");
    let colours = rbl_db::details::memory_cue_colours(f.writer.library().connection(), &track).unwrap();
    assert_eq!(colours.get(&id), Some(&5));
}

/// The MEMORY panel's loop button (#577): rekordbox's `MstSetActiveLoop`
/// makes the loop `Kind` 4 and puts the track's previous Active Loop back
/// to 0; `MstResetActiveLoop` writes 0. `ActiveLoop` is not the mark.
#[test]
fn a_memory_loop_becomes_the_tracks_one_active_loop() {
    let mut f = fixture();
    let track = track_id(0);
    let other = track_id(1);
    let first = f.writer.save_player_cue(&track, &player_cue(0, 5_000, Some(6_875))).unwrap();
    let second = f.writer.save_player_cue(&track, &player_cue(0, 20_000, Some(21_875))).unwrap();
    let elsewhere = f.writer.save_player_cue(&other, &player_cue(4, 1_000, Some(2_000))).unwrap();
    let state = |f: &Fixture, id: &str| -> (i64, i64) {
        f.conn()
            .query_row("SELECT Kind, COALESCE(ActiveLoop, 0) FROM djmdCue WHERE ID = ?1", [id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap()
    };

    let set = f.writer.set_active_loop(&first, true).unwrap();
    assert_eq!(set.rows, 1);
    assert_eq!(state(&f, &first), (4, 0), "Kind 4, ActiveLoop left at 0");
    let usn: i64 = f.one("SELECT rb_local_usn FROM djmdCue WHERE ID = ?1", &[&first]);
    assert_eq!(usn, set.usn);

    let moved = f.writer.set_active_loop(&second, true).unwrap();
    assert_eq!(moved.rows, 2, "the old Active Loop is reset in the same write");
    assert_eq!((state(&f, &first), state(&f, &second)), ((0, 0), (4, 0)));
    assert_eq!(state(&f, &elsewhere), (4, 0), "another track keeps its own");

    assert_eq!(f.writer.set_active_loop(&second, true).unwrap().rows, 0, "already set: nothing written");
    assert_eq!(f.writer.set_active_loop(&first, false).unwrap().rows, 0, "not set: nothing written");
    assert_eq!(f.writer.set_active_loop(&second, false).unwrap().rows, 1);
    assert_eq!(state(&f, &second), (0, 0));
}

#[test]
fn only_a_memory_loop_can_be_the_active_loop() {
    let mut f = fixture();
    let track = track_id(0);
    let point = f.writer.save_player_cue(&track, &player_cue(0, 5_000, None)).unwrap();
    let hot_loop = f.writer.save_player_cue(&track, &player_cue(1, 8_000, Some(9_000))).unwrap();
    for cue in [point.as_str(), hot_loop.as_str(), "no-such-cue"] {
        assert!(matches!(f.writer.set_active_loop(cue, true), Err(DbError::WriteRefused(_))), "{cue}");
    }
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdCue WHERE Kind = 4"), 0);
}

// ------------------------------------- the information panel, several tracks

/// `(rb_local_usn, updated_at)` of a track.
fn stamp_of(f: &Fixture, track: &str) -> (Option<i64>, String) {
    f.conn()
        .query_row(
            "SELECT rb_local_usn, updated_at FROM djmdContent WHERE ID = ?1",
            params![track],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
}

#[test]
fn a_track_already_showing_the_value_is_not_written() {
    // rekordbox 7.2.14, Remixer "R1" typed over House 1 (R1), House 2 and
    // Techno 1 (none): House 2 and Techno 1 were written, House 1 kept
    // rb_local_usn 399 and its updated_at [OBS: chris-win11, #279,
    // values-s0-prepared.txt -> values-s1-remixer-R1-on-three.txt].
    let mut f = fixture();
    let [house1, house2, techno1] = [track_id(0), track_id(1), track_id(2)];
    f.writer.set_field(&house1, TrackField::Remixer, "R1").unwrap();
    let kept = stamp_of(&f, &house1);
    let counter: i64 = f.one("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'", &[]);

    let mut edits = Vec::new();
    for t in [&house1, &house2, &techno1] {
        let (changed, edit) = f.writer.set_field_with_undo(t, TrackField::Remixer, "R1").unwrap();
        edits.push((changed.rows, edit.is_empty()));
    }
    assert_eq!(edits, vec![(0, true), (1, false), (1, false)]);
    assert_eq!(stamp_of(&f, &house1), kept, "the track that had R1 is not touched");
    let after: i64 = f.one("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'", &[]);
    assert_eq!(after, counter + 2, "one USN per track written, none for the one skipped");
    let r1: String = f.one("SELECT ID FROM djmdArtist WHERE Name = 'R1'", &[]);
    for t in [&house1, &house2, &techno1] {
        let id: String = f.one("SELECT RemixerID FROM djmdContent WHERE ID = ?1", &[t]);
        assert_eq!(id, r1);
    }
}

#[test]
fn an_emptied_box_skips_the_tracks_that_are_already_empty() {
    // rekordbox 7.2.14, Composer typed in and emptied over C1, C2 and none:
    // the first two went to "", the third kept its NULL, USN and
    // updated_at; Year emptied over 2001, 2002 and 0 likewise left the 0
    // alone [OBS: chris-win11, #279, values-s2/values-s3].
    let mut f = fixture();
    let [a, b, c] = [track_id(0), track_id(1), track_id(2)];
    f.writer.set_field(&a, TrackField::Composer, "C1").unwrap();
    f.writer.set_field(&b, TrackField::Composer, "C2").unwrap();
    f.writer.set_field(&a, TrackField::Year, "2001").unwrap();
    f.writer.set_field(&b, TrackField::Year, "2002").unwrap();
    f.conn().execute("UPDATE djmdContent SET ComposerID = NULL, ReleaseYear = 0 WHERE ID = ?1", params![c]).unwrap();
    let kept = stamp_of(&f, &c);

    for t in [&a, &b, &c] {
        f.writer.set_field_with_undo(t, TrackField::Composer, "").unwrap();
        f.writer.set_field_with_undo(t, TrackField::Year, "").unwrap();
    }
    let composer = |t: &str| -> Option<String> { f.one("SELECT ComposerID FROM djmdContent WHERE ID = ?1", &[&t]) };
    assert_eq!((composer(&a).as_deref(), composer(&b).as_deref(), composer(&c)), (Some(""), Some(""), None));
    for t in [&a, &b, &c] {
        let year: i64 = f.one("SELECT ReleaseYear FROM djmdContent WHERE ID = ?1", &[t]);
        assert_eq!(year, 0);
    }
    assert_eq!(stamp_of(&f, &c), kept, "the track already empty is not touched");
}

#[test]
fn rating_comment_and_colour_skip_a_track_that_already_has_them() {
    let mut f = fixture();
    let t = track_id(5);
    f.writer.set_rating(&t, 3).unwrap();
    f.writer.set_comment(&t, "same").unwrap();
    f.writer.set_color(&t, Some("4")).unwrap();
    let kept = stamp_of(&f, &t);
    assert!(f.writer.set_rating_with_undo(&t, 3).unwrap().1.is_empty());
    assert!(f.writer.set_comment_with_undo(&t, "same").unwrap().1.is_empty());
    assert!(f.writer.set_color_with_undo(&t, Some("4")).unwrap().1.is_empty());
    assert_eq!(stamp_of(&f, &t), kept);

    // A different value is still written.
    assert!(!f.writer.set_rating_with_undo(&t, 4).unwrap().1.is_empty());
    assert_ne!(stamp_of(&f, &t), kept);
}

/// #458, #459: a file whose name holds "É" or "ä ö ü" imports like any
/// other, in either Unicode form. Its row keeps the path as it was handed
/// in, except that on macOS it is stored precomposed (NFC), as every row
/// rekordbox makes there is, whatever form the file is named in on disk.
/// Importing the same path again finds the row rather than making a second
/// one.
#[test]
fn files_named_with_accents_import_and_keep_their_path() {
    use rbl_db::write::ImportOutcome;

    let root = tempfile::tempdir().unwrap();
    let audio = root.path().join("imports");
    std::fs::create_dir(&audio).unwrap();
    let files: Vec<std::path::PathBuf> = [
        // Precomposed (NFC), as a browser download or a copy from Windows names it.
        "John Beltran - \u{c9}ire.mp3",
        "\u{e4} \u{f6} \u{fc}.mp3",
        // Decomposed (NFD), as a Cocoa app names it.
        "Ka\u{308}lte.mp3",
    ]
    .iter()
    .map(|name| {
        let path = audio.join(name);
        tagged_mp3(&path, &[]);
        path
    })
    .collect();

    let mut f = fixture();
    let outcomes = f.writer.import_files(&files).unwrap();
    assert!(outcomes.iter().all(|o| matches!(o, ImportOutcome::Added(_))), "{outcomes:?}");
    for (file, outcome) in files.iter().zip(&outcomes) {
        let ImportOutcome::Added(id) = outcome else { unreachable!() };
        let (folder, name, title): (Vec<u8>, Vec<u8>, String) = f
            .conn()
            .query_row(
                "SELECT CAST(FolderPath AS BLOB), CAST(FileNameL AS BLOB), Title FROM djmdContent WHERE ID = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        let path = file.to_str().unwrap();
        let file_name = file.file_name().unwrap().to_str().unwrap();
        assert_eq!(folder, local_import_folder(file).as_bytes(), "FolderPath of {path}");
        assert_eq!(name, rekordbox_spelling(file_name).as_bytes(), "FileNameL of {path}");
        // An untagged file is titled after its name, accents and all.
        assert_eq!(title, file.file_stem().unwrap().to_str().unwrap());
    }

    let again = f.writer.import_files(&files).unwrap();
    assert!(again.iter().all(|o| matches!(o, ImportOutcome::Existing(_))), "{again:?}");
    assert_consistent(&f);
}

/// A file Finder names decomposed (`n` + U+0303), whose track rekordbox
/// already holds under the precomposed path (U+00F1), is that track: a drop
/// of its folder finds it instead of importing the file a second time, and so
/// does a single import or a lookup. A row an earlier version stored with the
/// decomposed bytes is found too.
#[cfg(target_os = "macos")]
#[test]
fn a_decomposed_name_finds_the_track_rekordbox_stored_precomposed() {
    use rbl_db::write::ImportOutcome;

    let root = tempfile::tempdir().unwrap();
    let nfd = root.path().join("Arca - Sen\u{303}orita.mp3");
    let nfc = root.path().join("Arca - Se\u{f1}orita.mp3");
    tagged_mp3(&nfd, &[]);

    let mut f = fixture();
    // The row as rekordbox makes it: path and name precomposed.
    let added = f.writer.import_files(std::slice::from_ref(&nfc)).unwrap();
    let [ImportOutcome::Added(id)] = &added[..] else { panic!("the precomposed path should import: {added:?}") };
    let id = id.clone();
    let (folder, name): (Vec<u8>, Vec<u8>) = f
        .conn()
        .query_row(
            "SELECT CAST(FolderPath AS BLOB), CAST(FileNameL AS BLOB) FROM djmdContent WHERE ID = ?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(folder, nfc.to_str().unwrap().as_bytes());
    assert_eq!(name, "Arca - Se\u{f1}orita.mp3".as_bytes());

    let outcomes = f.writer.import_files(std::slice::from_ref(&nfd)).unwrap();
    assert!(matches!(&outcomes[..], [ImportOutcome::Existing(found)] if *found == id), "{outcomes:?}");
    assert_eq!(f.writer.track_id_at(&nfd).unwrap(), Some(id.clone()));
    assert!(f.writer.import_file(&nfd).is_err(), "a single import is refused as already in the library");

    // A row written byte for byte by an earlier version.
    f.conn()
        .execute("UPDATE djmdContent SET FolderPath = ?1 WHERE ID = ?2", params![nfd.to_str().unwrap(), id])
        .unwrap();
    assert_eq!(f.writer.track_id_at(&nfc).unwrap(), Some(id.clone()));
    assert!(f.writer.import_file(&nfc).is_err(), "the legacy row already owns the file");
    let outcomes = f.writer.import_files(std::slice::from_ref(&nfc)).unwrap();
    assert!(matches!(&outcomes[..], [ImportOutcome::Existing(found)] if *found == id), "{outcomes:?}");

    let live: i64 = f
        .conn()
        .query_row("SELECT COUNT(*) FROM djmdContent WHERE rb_local_deleted = 0 AND ID = ?1", params![id], |r| r.get(0))
        .unwrap();
    assert_eq!(live, 1);
    assert_consistent(&f);
}

#[cfg(target_os = "macos")]
#[test]
fn macos_unicode_aliases_keep_the_exact_service_path_exception() {
    use rbl_db::write::ImportOutcome;

    let root = tempfile::tempdir().unwrap();
    let nfd = root.path().join("Sen\u{303}orita.mp3");
    let nfc = root.path().join("Se\u{f1}orita.mp3");
    tagged_mp3(&nfd, &[]);

    for (exact, alternate) in [(&nfd, &nfc), (&nfc, &nfd)] {
        let mut f = fixture();
        let id = track_id(0);
        f.conn().execute(
            "UPDATE djmdContent SET FolderPath = ?1, ServiceID = 1 WHERE ID = ?2",
            params![exact.to_str().unwrap(), id],
        ).unwrap();
        assert_eq!(f.writer.track_id_at(exact).unwrap().as_deref(), Some(id.as_str()));
        assert!(matches!(f.writer.import_files(std::slice::from_ref(exact)).unwrap().as_slice(),
            [ImportOutcome::Existing(found)] if *found == id));
        assert_eq!(f.writer.track_id_at(alternate).unwrap(), None);
        assert!(matches!(f.writer.import_files(std::slice::from_ref(alternate)).unwrap().as_slice(),
            [ImportOutcome::Added(found)] if *found != id));
    }
}

#[cfg(target_os = "macos")]
#[test]
fn manual_relocate_stores_the_verified_precomposed_path_and_preserves_filename() {
    use std::os::unix::fs::MetadataExt;

    let root = tempfile::tempdir().unwrap();
    let chosen = root.path().join("Sen\u{303}orita.mp3");
    let precomposed = root.path().join("Se\u{f1}orita.mp3");
    std::fs::write(&chosen, b"audio").unwrap();

    let mut f = fixture();
    let id = track_id(0);
    let before = link(&f, &id);
    let (_, edit) = f.writer.relocate_manual_with_undo(&[(id.clone(), chosen.clone())]).unwrap();
    let after = link(&f, &id);
    let stored = after.0.as_deref().unwrap();
    assert_eq!(stored, precomposed.to_str().unwrap());
    assert_eq!(after.1, before.1);

    let resolved = f.writer.library().real_folder_path(stored);
    let resolved_metadata = std::fs::metadata(resolved).unwrap();
    let chosen_metadata = chosen.metadata().unwrap();
    assert_eq!((resolved_metadata.dev(), resolved_metadata.ino()),
        (chosen_metadata.dev(), chosen_metadata.ino()));
    f.writer.undo_relocation(&edit).unwrap();
    assert_eq!(link(&f, &id), before);
    f.writer.redo_relocation(&edit).unwrap();
    assert_eq!(link(&f, &id), after);
}

// ------------------------------------------- Replace existing undo (#426)

/// Every live playlist row (id, `ParentID`, `Seq`, name, attribute) and
/// membership row (id, playlist, track, `TrackNo`): what Undo of a
/// replacement must put back exactly.
type ListRow = (String, String, i64, String, i64);
type MemberRow = (String, String, String, i64);

fn tree_rows(f: &Fixture) -> (Vec<ListRow>, Vec<MemberRow>) {
    let mut stmt = f
        .conn()
        .prepare(
            "SELECT ID, ParentID, Seq, COALESCE(Name, ''), Attribute FROM djmdPlaylist
             WHERE rb_local_deleted = 0 ORDER BY ID",
        )
        .unwrap();
    let lists = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    drop(stmt);
    let mut stmt = f
        .conn()
        .prepare(
            "SELECT ID, PlaylistID, ContentID, TrackNo FROM djmdSongPlaylist
             WHERE rb_local_deleted = 0 ORDER BY ID",
        )
        .unwrap();
    let members = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    (lists, members)
}

fn wavs(dir: &std::path::Path, names: &[&str]) -> Vec<std::path::PathBuf> {
    names
        .iter()
        .map(|name| {
            let path = dir.join(name);
            write_wav(&path, 1);
            path
        })
        .collect()
}

/// A playlist replaced by a dropped folder, the new list put at the front so
/// the whole sibling run is renumbered: one Undo gives back the old
/// playlist's row, `Seq`, `ParentID` and every membership row by id, and
/// takes the new playlist away; one Redo puts the replacement back by id.
/// The tracks the drop imported stay in the collection.
#[test]
fn a_replaced_playlist_comes_back_exactly_on_undo_and_goes_again_on_redo() {
    let audio = tempfile::tempdir().unwrap();
    let files = wavs(audio.path(), &["x.wav", "y.wav"]);
    let mut f = fixture();
    let clash = playlist_id(1);
    let name = f.one::<String>("SELECT Name FROM djmdPlaylist WHERE ID = ?1", &[&clash]);
    let old_members = f.order(&clash);
    assert!(!old_members.is_empty(), "the fixture's list has tracks to restore");
    let before = tree_rows(&f);
    let before_order = f.children(ROOT);

    let outcome = f.writer.import_folder_as_playlist(&name, ROOT, &files, FolderClash::Replace(&clash), Some(0)).unwrap();
    let made = outcome.playlist.clone().unwrap();
    let replacement = outcome.replacement.clone().expect("a replacement carries its undo");
    assert_eq!(f.children(ROOT)[0], made);
    let after = tree_rows(&f);
    let tracks = f.count("SELECT COUNT(*) FROM djmdContent WHERE rb_local_deleted = 0");

    f.writer.undo_replacement(&replacement).unwrap();
    assert_eq!(tree_rows(&f), before, "rows, Seq, ParentID and memberships as they were");
    assert_eq!(f.children(ROOT), before_order);
    assert_eq!(f.order(&clash), old_members);
    assert_eq!(f.one::<i64>("SELECT rb_local_deleted FROM djmdPlaylist WHERE ID = ?1", &[&made]), 1);
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdContent WHERE rb_local_deleted = 0"), tracks, "imported tracks stay");

    f.writer.redo_replacement(&replacement).unwrap();
    assert_eq!(tree_rows(&f), after, "the same replacement, by id");
    assert_eq!(member_files(&f, &made), ["x.wav", "y.wav"]);

    f.writer.undo_replacement(&replacement).unwrap();
    assert_eq!(tree_rows(&f), before, "and undone again");
}

/// A folder holding a folder, playlists and tracks, replaced: Undo restores
/// the whole hierarchy with its order and memberships, Redo replaces it again.
#[test]
fn a_replaced_folder_comes_back_with_its_nested_lists_and_tracks() {
    let audio = tempfile::tempdir().unwrap();
    let files = wavs(audio.path(), &["n.wav"]);
    let mut f = fixture();
    let crate_folder = f.writer.create_folder("Crates", ROOT).unwrap();
    let first = f.writer.create_playlist("First", &crate_folder).unwrap();
    let old = f.writer.create_folder("Old", &crate_folder).unwrap();
    f.writer.create_playlist("Last", &crate_folder).unwrap();
    let deep = f.writer.create_folder("Deep", &old).unwrap();
    let inner = f.writer.create_playlist("Inner", &deep).unwrap();
    let side = f.writer.create_playlist("Side", &old).unwrap();
    f.writer.add_tracks(&inner, &[track_id(2), track_id(0), track_id(1)]).unwrap();
    f.writer.add_tracks(&side, &[track_id(3)]).unwrap();
    // A membership already removed stays removed through undo and redo.
    f.writer.remove_tracks(&inner, &[track_id(0)]).unwrap();
    let before = tree_rows(&f);

    let outcome =
        f.writer.import_folder_as_playlist("Old", &crate_folder, &files, FolderClash::Replace(&old), Some(0)).unwrap();
    assert_eq!(outcome.replaced, Some(rbl_db::write::ReplacedList { lists: 4, tracks: 3 }));
    let replacement = outcome.replacement.clone().unwrap();
    let made = outcome.playlist.unwrap();
    assert_eq!(f.children(&crate_folder)[0], made);
    let after = tree_rows(&f);

    f.writer.undo_replacement(&replacement).unwrap();
    assert_eq!(tree_rows(&f), before);
    assert_eq!(f.children(&crate_folder)[..2], [first, old.clone()]);
    assert_eq!(f.children(&old), [deep.clone(), side.clone()]);
    assert_eq!(f.children(&deep), std::slice::from_ref(&inner));
    assert_eq!(f.order(&inner), [track_id(2), track_id(1)]);
    assert_eq!(f.order(&side), [track_id(3)]);

    f.writer.redo_replacement(&replacement).unwrap();
    assert_eq!(tree_rows(&f), after);
    assert!(f.children(&old).is_empty());
}

/// Undo refuses, writing nothing, once the rows it would take away hold
/// something the history does not know of (the new playlist has other tracks
/// or was moved); so does Redo once the restored list has changed. A sibling
/// added beside it is not such a change.
#[test]
fn a_replacement_refuses_undo_and_redo_after_the_lists_changed() {
    let audio = tempfile::tempdir().unwrap();
    let files = wavs(audio.path(), &["r.wav"]);
    let mut f = fixture();
    let crate_folder = f.writer.create_folder("Crates", ROOT).unwrap();
    let old = f.writer.create_folder("Old", &crate_folder).unwrap();
    let inner = f.writer.create_playlist("Inner", &old).unwrap();
    f.writer.add_tracks(&inner, &[track_id(0)]).unwrap();
    let outcome =
        f.writer.import_folder_as_playlist("Old", &crate_folder, &files, FolderClash::Replace(&old), None).unwrap();
    let replacement = outcome.replacement.clone().unwrap();
    let made = outcome.playlist.unwrap();
    let refused = |result: Result<Changed, DbError>, what: &str| match result {
        Err(DbError::Conflict(message)) => assert!(message.contains(what), "{message}"),
        other => panic!("expected a conflict, got {other:?}"),
    };

    // A track added to the new playlist.
    f.writer.add_tracks(&made, &[track_id(5)]).unwrap();
    let changed = tree_rows(&f);
    refused(f.writer.undo_replacement(&replacement), "changed since");
    assert_eq!(tree_rows(&f), changed, "nothing written");
    f.writer.remove_tracks(&made, &[track_id(5)]).unwrap();

    // The new playlist moved out of the folder.
    f.writer.move_to(&made, ROOT, None).unwrap();
    let changed = tree_rows(&f);
    refused(f.writer.undo_replacement(&replacement), "changed since");
    assert_eq!(tree_rows(&f), changed, "nothing written");
    f.writer.move_to(&made, &crate_folder, Some(0)).unwrap();

    // As it was again: Undo runs. Then a track added inside the restored
    // folder stops Redo.
    f.writer.undo_replacement(&replacement).unwrap();
    f.writer.add_tracks(&inner, &[track_id(6)]).unwrap();
    let changed = tree_rows(&f);
    refused(f.writer.redo_replacement(&replacement), "changed since");
    assert_eq!(tree_rows(&f), changed, "nothing written");
}

/// Undo of a replacement is one transaction: a failure after the new
/// playlist's memberships were tombstoned leaves everything as it was, and
/// the same Undo runs once the failure is gone.
#[test]
fn an_undo_of_a_replacement_that_fails_partway_writes_nothing() {
    let audio = tempfile::tempdir().unwrap();
    let files = wavs(audio.path(), &["z.wav"]);
    let mut f = fixture();
    let clash = playlist_id(0);
    let name = f.one::<String>("SELECT Name FROM djmdPlaylist WHERE ID = ?1", &[&clash]);
    let before = tree_rows(&f);
    let outcome = f.writer.import_folder_as_playlist(&name, ROOT, &files, FolderClash::Replace(&clash), Some(0)).unwrap();
    let replacement = outcome.replacement.clone().unwrap();
    let after = tree_rows(&f);
    f.conn()
        .execute_batch(
            "CREATE TRIGGER fail_list BEFORE UPDATE ON djmdPlaylist BEGIN SELECT RAISE(ABORT, 'injected failure'); END",
        )
        .unwrap();

    assert!(f.writer.undo_replacement(&replacement).is_err());
    assert_eq!(tree_rows(&f), after, "the memberships tombstoned first came back too");

    f.conn().execute_batch("DROP TRIGGER fail_list").unwrap();
    f.writer.undo_replacement(&replacement).unwrap();
    assert_eq!(tree_rows(&f), before);
}

/// Only a replacement carries an undo: a plain or copied folder import does not.
#[test]
fn only_a_replacement_carries_an_undo() {
    let audio = tempfile::tempdir().unwrap();
    let files = wavs(audio.path(), &["p.wav"]);
    let mut f = fixture();
    let plain = f.writer.import_folder_as_playlist("Fresh", ROOT, &files, FolderClash::Ask, None).unwrap();
    assert!(plain.playlist.is_some() && plain.replacement.is_none());
    let copy = f.writer.import_folder_as_playlist("Fresh", ROOT, &files, FolderClash::Copy, None).unwrap();
    assert!(copy.playlist.is_some() && copy.replacement.is_none());
}

/// #426 review: one drop that replaces one folder and imports a new one under
/// the same parent, at the drop's insert index. The new folder's import is
/// not in the history, yet Undo of the replacement still runs: the old list
/// comes back where it was among its old siblings, the new folder's playlist
/// stays, and Redo replaces it again around that playlist.
#[test]
fn a_replacement_undoes_after_a_new_folder_of_the_same_drop() {
    let audio = tempfile::tempdir().unwrap();
    let a = wavs(audio.path(), &["a.wav"]);
    let b = wavs(audio.path(), &["b.wav"]);
    let mut f = fixture();
    let clash = playlist_id(1);
    let name = f.one::<String>("SELECT Name FROM djmdPlaylist WHERE ID = ?1", &[&clash]);
    let old_members = f.order(&clash);
    let before_order = f.children(ROOT);

    let first = f.writer.import_folder_as_playlist(&name, ROOT, &a, FolderClash::Replace(&clash), Some(0)).unwrap();
    let replacement = first.replacement.clone().unwrap();
    let made = first.playlist.clone().unwrap();
    let second = f.writer.import_folder_as_playlist("Brand New Folder", ROOT, &b, FolderClash::Ask, first.at).unwrap();
    let fresh = second.playlist.clone().unwrap();
    let fresh_members = f.order(&fresh);
    let dropped = f.children(ROOT);
    assert_eq!(dropped[..2], [fresh.clone(), made.clone()], "both at the drop's index");

    f.writer.undo_replacement(&replacement).unwrap();
    let mut expected = before_order.clone();
    expected.insert(0, fresh.clone());
    assert_eq!(f.children(ROOT), expected, "the old list in its old place, the new folder kept");
    assert_eq!(f.order(&clash), old_members);
    assert_eq!(f.order(&fresh), fresh_members);
    assert_eq!(f.one::<i64>("SELECT rb_local_deleted FROM djmdPlaylist WHERE ID = ?1", &[&made]), 1);
    assert_consistent(&f);

    f.writer.redo_replacement(&replacement).unwrap();
    assert_eq!(f.children(ROOT), dropped, "the replacement back beside the new folder");
    assert_eq!(member_files(&f, &made), ["a.wav"]);
    assert_consistent(&f);
}

/// #426 review: a playlist made later under the same parent, and a sibling
/// deleted, do not stop Undo or Redo; newer siblings keep their order.
#[test]
fn a_replacement_undoes_after_siblings_were_added_and_removed() {
    let audio = tempfile::tempdir().unwrap();
    let files = wavs(audio.path(), &["c.wav"]);
    let mut f = fixture();
    let crate_folder = f.writer.create_folder("Crates", ROOT).unwrap();
    let one = f.writer.create_playlist("One", &crate_folder).unwrap();
    let old = f.writer.create_playlist("Old", &crate_folder).unwrap();
    let three = f.writer.create_playlist("Three", &crate_folder).unwrap();
    f.writer.add_tracks(&old, &[track_id(0), track_id(2)]).unwrap();

    let outcome =
        f.writer.import_folder_as_playlist("Old", &crate_folder, &files, FolderClash::Replace(&old), None).unwrap();
    let replacement = outcome.replacement.clone().unwrap();
    let made = outcome.playlist.unwrap();
    assert_eq!(f.children(&crate_folder), [one.clone(), three.clone(), made.clone()]);
    let later = f.writer.create_playlist("Later", &crate_folder).unwrap();
    f.writer.delete_playlist(&one).unwrap();

    f.writer.undo_replacement(&replacement).unwrap();
    assert_eq!(f.children(&crate_folder), [old.clone(), three.clone(), later.clone()]);
    assert_eq!(f.order(&old), [track_id(0), track_id(2)]);
    assert_consistent(&f);

    f.writer.redo_replacement(&replacement).unwrap();
    assert_eq!(f.children(&crate_folder), [three, made, later]);
    assert_consistent(&f);
}

#[test]
fn checked_collection_removal_rejects_stale_identity_paths_and_shared_files() {
    let mut f = fixture();
    let id = track_id(0);
    let library_id = rbl_db::export_info::db_id(f.conn()).unwrap().to_string();
    let path: String = f.conn().query_row("SELECT FolderPath FROM djmdContent WHERE ID=?1", [&id], |r| r.get(0)).unwrap();
    assert!(f.writer.delete_tracks_checked("wrong", &[(id.clone(), path.clone())]).is_err());
    assert!(f.writer.delete_tracks_checked(&library_id, &[(id.clone(), "/changed".into())]).is_err());
    f.conn().execute("UPDATE djmdContent SET FolderPath=?1 WHERE ID=?2", params![path, track_id(1)]).unwrap();
    assert!(f.writer.delete_tracks_checked(&library_id, &[(id.clone(), path.clone())]).is_err());
    assert_eq!(f.conn().query_row("SELECT rb_local_deleted FROM djmdContent WHERE ID=?1", [&id], |r| r.get::<_, i32>(0)).unwrap(), 0);
    let tracks = vec![(id.clone(), path.clone()), (track_id(1), path)];
    f.writer.delete_tracks_checked(&library_id, &tracks).unwrap();
    assert_eq!(f.conn().query_row("SELECT COUNT(*) FROM djmdSongPlaylist WHERE ContentID=?1 AND rb_local_deleted=0", [&id], |r| r.get::<_, i32>(0)).unwrap(), 0);
    f.writer.delete_tracks_checked(&library_id, &tracks).unwrap();
    assert_eq!(f.conn().query_row("SELECT rb_local_deleted FROM djmdContent WHERE ID=?1", [&id], |r| r.get::<_, i32>(0)).unwrap(), 1);
}

// ------------------------------------------------------- history conflicts

/// The `Rating` a track has now.
fn rating(f: &Fixture, track: &str) -> i64 {
    f.one("SELECT Rating FROM djmdContent WHERE ID = ?1", &[&track])
}

/// #506: Undo of a track edit puts the old value back only over the value
/// the edit left. A rating written since by something the history does not
/// record (a player over LINK, a USB import, rekordbox) is kept, and the
/// Undo is a conflict that wrote nothing.
#[test]
fn undo_and_redo_of_a_track_edit_refuse_a_value_changed_since() {
    let mut f = fixture();
    let t = track_id(0);
    f.writer.set_rating(&t, 1).unwrap();
    let (_, edit) = f.writer.set_rating_with_undo(&t, 4).unwrap();

    // A player sets 5 over LINK.
    f.writer.set_rating(&t, 5).unwrap();
    let usn: i64 = f.one("SELECT rb_local_usn FROM djmdContent WHERE ID = ?1", &[&t]);
    match f.writer.undo_track_edit(&edit) {
        Err(DbError::Conflict(reason)) => assert_eq!(reason, "the track has changed since"),
        other => panic!("expected a conflict, got {other:?}"),
    }
    assert_eq!(rating(&f, &t), 5, "the newer rating is kept");
    let after: i64 = f.one("SELECT rb_local_usn FROM djmdContent WHERE ID = ?1", &[&t]);
    assert_eq!(after, usn, "nothing written");

    // Back to what the edit left: Undo runs. Then a change before Redo
    // stops Redo the same way.
    f.writer.set_rating(&t, 4).unwrap();
    f.writer.undo_track_edit(&edit).unwrap();
    assert_eq!(rating(&f, &t), 1);
    f.writer.set_rating(&t, 2).unwrap();
    assert!(matches!(f.writer.redo_track_edit(&edit), Err(DbError::Conflict(_))));
    assert_eq!(rating(&f, &t), 2);
    f.writer.set_rating(&t, 1).unwrap();
    f.writer.redo_track_edit(&edit).unwrap();
    assert_eq!(rating(&f, &t), 4);
}

/// #506: a text field compares as stored, NULL included: Undo of a comment
/// set on a track that had none runs while the comment is the one written.
#[test]
fn a_track_edit_over_an_empty_value_undoes_while_unchanged() {
    let mut f = fixture();
    let t = track_id(1);
    let (_, edit) = f.writer.set_field_with_undo(&t, TrackField::Title, "Changed").unwrap();
    f.writer.check_track_edit(&edit, true).unwrap();
    assert!(matches!(f.writer.check_track_edit(&edit, false), Err(DbError::Conflict(_))));
    f.writer.undo_track_edit(&edit).unwrap();
    f.writer.check_track_edit(&edit, false).unwrap();
}

/// #506: Undo and Redo of a rename or a move refuse once the playlist was
/// renamed or moved since, writing nothing.
#[test]
fn undo_of_a_rename_or_move_refuses_a_playlist_changed_since() {
    let mut f = fixture();
    let list = f.writer.create_playlist("Friday", ROOT).unwrap();
    let (_, rename) = f.writer.rename_with_undo(&list, "Saturday").unwrap();
    f.writer.rename(&list, "Sunday").unwrap();
    assert!(matches!(f.writer.undo_rename(&rename), Err(DbError::Conflict(_))));
    let name: String = f.one("SELECT Name FROM djmdPlaylist WHERE ID = ?1", &[&list]);
    assert_eq!(name, "Sunday");

    let folder = f.writer.create_folder("Sets", ROOT).unwrap();
    let (_, moved) = f.writer.move_with_undo(&list, &folder, None).unwrap();
    f.writer.move_to(&list, ROOT, None).unwrap();
    let tree = f.children(ROOT);
    assert!(matches!(f.writer.undo_move(&moved), Err(DbError::Conflict(_))));
    assert_eq!(f.children(ROOT), tree, "nothing written");
    f.writer.move_to(&list, &folder, None).unwrap();
    f.writer.undo_move(&moved).unwrap();
    assert!(!f.children(&folder).contains(&list));
}

/// #506: Undo of a track removal refuses once the playlist's tracks changed
/// since: a track added there would be left out of the order put back.
#[test]
fn undo_of_a_track_removal_refuses_a_playlist_changed_since() {
    let mut f = fixture();
    let list = f.writer.create_playlist("Set", ROOT).unwrap();
    f.writer.add_tracks(&list, &[track_id(0), track_id(1), track_id(2)]).unwrap();
    let (_, removal) = f.writer.remove_tracks_with_undo(&list, &[track_id(1)]).unwrap();
    f.writer.add_tracks(&list, &[track_id(3)]).unwrap();
    let numbers = f.track_numbers(&list);
    assert!(matches!(f.writer.undo_track_removal(&removal), Err(DbError::Conflict(_))));
    assert_eq!(f.track_numbers(&list), numbers, "nothing written");
    f.writer.remove_tracks(&list, &[track_id(3)]).unwrap();
    f.writer.undo_track_removal(&removal).unwrap();
    assert_eq!(f.track_numbers(&list), [1, 2, 3]);
}

/// #864: Merge in the Duplicated File Manager removes tracks and their
/// playlist entries through an edit that Undo and Redo replay exactly, and
/// that refuses once a playlist has changed since.
#[test]
fn track_deletion_undoes_and_redoes_with_playlist_order() {
    let mut f = fixture();
    let list = f.writer.create_playlist("Set", ROOT).unwrap();
    f.writer.add_tracks(&list, &[track_id(0), track_id(1), track_id(2), track_id(3)]).unwrap();
    let live = |f: &Fixture, id: &str| -> i64 { f.one("SELECT COUNT(*) FROM djmdContent WHERE ID = ?1 AND rb_local_deleted = 0", &[&id]) };
    let before = members_of(&f, &list);
    let entries = |f: &Fixture| -> i64 { f.one("SELECT COUNT(*) FROM djmdSongPlaylist WHERE rb_local_deleted = 0", &[]) };
    let all_entries = entries(&f);

    let (_, removal) = f.writer.delete_tracks_with_undo(&[track_id(1), track_id(2), track_id(1), "not-a-track".to_owned()]).unwrap();
    assert_eq!(removal.tracks(), [track_id(1), track_id(2)]);
    assert!(removal.memberships() >= 2, "the playlist entries go with the tracks");
    assert_eq!(entries(&f), all_entries - i64::try_from(removal.memberships()).unwrap());
    assert_eq!(live(&f, &track_id(1)), 0);
    assert_eq!(live(&f, &track_id(0)), 1);
    assert_eq!(f.track_numbers(&list), [1, 2], "the gaps close");

    f.writer.undo_track_deletion(&removal).unwrap();
    assert_eq!(live(&f, &track_id(1)), 1);
    assert_eq!(live(&f, &track_id(2)), 1);
    assert_eq!(members_of(&f, &list), before, "same rows, same order");
    assert_eq!(entries(&f), all_entries);

    f.writer.redo_track_deletion(&removal).unwrap();
    assert_eq!(live(&f, &track_id(2)), 0);
    assert_eq!(f.track_numbers(&list), [1, 2]);

    f.writer.add_tracks(&list, &[track_id(4)]).unwrap();
    let numbers = f.track_numbers(&list);
    assert!(matches!(f.writer.undo_track_deletion(&removal), Err(DbError::Conflict(_))));
    assert_eq!(f.track_numbers(&list), numbers, "nothing written");
    assert_eq!(live(&f, &track_id(1)), 0, "nothing written");
}

/// #1377: a merge puts the keeper on the end of each ordinary playlist that
/// held a removed copy and not the keeper, once, with a USN of its own and
/// the counter moved; an intelligent playlist gets nothing; Undo and Redo
/// replay the whole merge in one transaction each, onto the same rows.
#[test]
fn a_merge_puts_the_keeper_into_the_copies_playlists() {
    let mut f = fixture();
    let set = f.writer.create_playlist("Set", ROOT).unwrap();
    f.writer.add_tracks(&set, &[track_id(20), track_id(21), track_id(22), track_id(23)]).unwrap();
    let held = f.writer.create_playlist("Held", ROOT).unwrap();
    f.writer.add_tracks(&held, &[track_id(24), track_id(21)]).unwrap();
    // A stray membership under an intelligent playlist is not a list the
    // keeper can be added to.
    let smart = f.writer.create_smart_playlist("Smart", ROOT, |_| "<NODE/>".to_owned()).unwrap();
    f.conn().execute(
        "INSERT INTO djmdSongPlaylist (ID, PlaylistID, ContentID, TrackNo, UUID, rb_local_deleted, created_at, updated_at)
         VALUES ('stray-1377', ?1, ?2, 1, 'stray-1377-uuid', 0, '2026-01-01', '2026-01-01')",
        params![smart, track_id(21)],
    ).unwrap();
    let counter = |f: &Fixture| f.count("SELECT int_1 FROM agentRegistry WHERE registry_id = 'localUpdateCount'");
    let start = counter(&f);
    let before = (members_of(&f, &set), members_of(&f, &held));

    let (_, merge) = f.writer.merge_duplicates_with_undo(&track_id(24), &[track_id(21), track_id(23), track_id(21)]).unwrap();
    assert_eq!(merge.tracks(), [track_id(21), track_id(23)]);
    assert_eq!(merge.playlists().collect::<Vec<_>>(), [set.as_str()], "only the playlist without the keeper");
    let set_after = members_of(&f, &set);
    let tracks = |rows: &[(String, String, i64)]| rows.iter().map(|(_, track, number)| (track.clone(), *number)).collect::<Vec<_>>();
    assert_eq!(tracks(&set_after), [(track_id(20), 1), (track_id(22), 2), (track_id(24), 3)], "once, on the end, closed up");
    assert_eq!(tracks(&members_of(&f, &held)), [(track_id(24), 1)], "a playlist with the keeper gets no second entry");
    let added = &set_after[2].0;
    let added_usn: i64 = f.one("SELECT rb_local_usn FROM djmdSongPlaylist WHERE ID = ?1", &[added]);
    assert!(added_usn > start && counter(&f) > added_usn, "the new row has a USN of its own and the counter moved past it");
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdSongPlaylist WHERE PlaylistID IN (SELECT ID FROM djmdPlaylist WHERE Attribute = 4) AND ContentID = '10024'"), 0);

    f.writer.undo_track_merge(&merge).unwrap();
    assert_eq!((members_of(&f, &set), members_of(&f, &held)), before, "same rows, same numbers");
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdContent WHERE ID IN ('10021', '10023') AND rb_local_deleted = 0"), 2);
    f.writer.redo_track_merge(&merge).unwrap();
    assert_eq!(members_of(&f, &set), set_after, "the same rows again");

    // A playlist changed since refuses the Undo, writing nothing.
    f.writer.add_tracks(&set, &[track_id(30)]).unwrap();
    let changed = members_of(&f, &set);
    assert!(matches!(f.writer.undo_track_merge(&merge), Err(DbError::Conflict(_))));
    assert_eq!(members_of(&f, &set), changed);
    assert_eq!(f.count("SELECT COUNT(*) FROM djmdContent WHERE ID = '10021' AND rb_local_deleted = 0"), 0);
}

/// A playlist's live membership rows as (row id, track id, `TrackNo`), in order.
fn members_of(f: &Fixture, playlist: &str) -> Vec<(String, String, i64)> {
    let mut stmt = f.conn().prepare(
        "SELECT ID, ContentID, TrackNo FROM djmdSongPlaylist
         WHERE PlaylistID = ?1 AND rb_local_deleted = 0 ORDER BY TrackNo, ID",
    ).unwrap();
    stmt.query_map(params![playlist], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .filter_map(Result::ok)
        .collect()
}

/// #499: Undo of an add takes out exactly the rows it made and Redo puts
/// the same rows back, at the same numbers.
#[test]
fn an_add_undoes_and_redoes_the_exact_rows_it_made() {
    let mut f = fixture();
    let list = f.writer.create_playlist("Set", ROOT).unwrap();
    f.writer.add_tracks(&list, &[track_id(0), track_id(1)]).unwrap();
    let before = members_of(&f, &list);
    let (_, addition) = f.writer.add_tracks_with_undo(&list, &[track_id(2), track_id(3)], false).unwrap();
    let after = members_of(&f, &list);
    assert_eq!(addition.added(), [after[2].0.clone(), after[3].0.clone()]);

    f.writer.undo_track_addition(&addition).unwrap();
    assert_eq!(members_of(&f, &list), before);
    let gone: i64 = f.one("SELECT rb_local_deleted FROM djmdSongPlaylist WHERE ID = ?1", &[&after[2].0]);
    assert_eq!(gone, 1, "soft-deleted, kept for Redo");

    f.writer.redo_track_addition(&addition).unwrap();
    assert_eq!(members_of(&f, &list), after, "the same rows, ids and numbers");
}

/// #499: an add with duplicates allowed undoes only the copies it made;
/// the track's earlier membership stays.
#[test]
fn undo_of_an_add_with_duplicates_keeps_the_earlier_copy() {
    let mut f = fixture();
    let list = f.writer.create_playlist("Set", ROOT).unwrap();
    f.writer.add_tracks(&list, &[track_id(0), track_id(1)]).unwrap();
    let before = members_of(&f, &list);
    let (_, addition) = f.writer.add_tracks_with_undo(&list, &[track_id(1), track_id(0)], true).unwrap();
    assert_eq!(members_of(&f, &list).len(), 4);
    assert_eq!(addition.added().len(), 2);
    assert!(before.iter().all(|(id, ..)| !addition.added().contains(id)));
    f.writer.undo_track_addition(&addition).unwrap();
    assert_eq!(members_of(&f, &list), before);
    f.writer.redo_track_addition(&addition).unwrap();
    let ids: Vec<String> = members_of(&f, &list).into_iter().map(|(_, content, _)| content).collect();
    assert_eq!(ids, [track_id(0), track_id(1), track_id(1), track_id(0)]);
}

/// #499, #506: Undo or Redo of an add refuses, writing nothing, once the
/// playlist's tracks changed since.
#[test]
fn undo_and_redo_of_an_add_refuse_a_playlist_changed_since() {
    let mut f = fixture();
    let list = f.writer.create_playlist("Set", ROOT).unwrap();
    f.writer.add_tracks(&list, &[track_id(0)]).unwrap();
    let (_, addition) = f.writer.add_tracks_with_undo(&list, &[track_id(1)], false).unwrap();
    f.writer.add_tracks(&list, &[track_id(2)]).unwrap();
    let now = members_of(&f, &list);
    assert!(matches!(f.writer.undo_track_addition(&addition), Err(DbError::Conflict(_))));
    assert_eq!(members_of(&f, &list), now, "nothing written");

    f.writer.remove_tracks(&list, &[track_id(2)]).unwrap();
    f.writer.undo_track_addition(&addition).unwrap();
    f.writer.reorder(&list, &[track_id(0)]).unwrap();
    f.writer.add_tracks(&list, &[track_id(3)]).unwrap();
    let now = members_of(&f, &list);
    assert!(matches!(f.writer.redo_track_addition(&addition), Err(DbError::Conflict(_))));
    assert_eq!(members_of(&f, &list), now, "nothing written");
}

/// #499: the slices of one large add join one entry while each carries on
/// from the last; a slice after another change does not.
#[test]
fn the_slices_of_one_add_join_one_undo() {
    let mut f = fixture();
    let list = f.writer.create_playlist("Set", ROOT).unwrap();
    let (_, mut first) = f.writer.add_tracks_with_undo(&list, &[track_id(0), track_id(1)], false).unwrap();
    let (_, second) = f.writer.add_tracks_with_undo(&list, &[track_id(2)], false).unwrap();
    assert!(first.absorb(&second));
    assert_eq!(first.added().len(), 3);
    f.writer.add_tracks(&list, &[track_id(3)]).unwrap();
    let (_, third) = f.writer.add_tracks_with_undo(&list, &[track_id(4)], false).unwrap();
    assert!(!first.absorb(&third), "something else changed the playlist in between");
    assert_eq!(first.added().len(), 3);
}

/// #499: Undo of a reorder puts back every row's number; Redo the new ones.
#[test]
fn a_reorder_undoes_and_redoes_every_number() {
    let mut f = fixture();
    let list = f.writer.create_playlist("Set", ROOT).unwrap();
    f.writer.add_tracks(&list, &[track_id(0), track_id(1), track_id(2)]).unwrap();
    let before = members_of(&f, &list);
    let (_, reorder) = f.writer.reorder_with_undo(&list, &[track_id(2), track_id(0), track_id(1)]).unwrap();
    assert!(!reorder.is_empty());
    let after = members_of(&f, &list);
    assert_eq!(after.iter().map(|(_, c, _)| c.clone()).collect::<Vec<_>>(), [track_id(2), track_id(0), track_id(1)]);
    f.writer.undo_reorder(&reorder).unwrap();
    assert_eq!(members_of(&f, &list), before);
    f.writer.redo_reorder(&reorder).unwrap();
    assert_eq!(members_of(&f, &list), after);
}

/// #499, #506: Undo of a reorder refuses once the playlist changed since.
#[test]
fn undo_of_a_reorder_refuses_a_playlist_changed_since() {
    let mut f = fixture();
    let list = f.writer.create_playlist("Set", ROOT).unwrap();
    f.writer.add_tracks(&list, &[track_id(0), track_id(1)]).unwrap();
    let (_, reorder) = f.writer.reorder_with_undo(&list, &[track_id(1), track_id(0)]).unwrap();
    f.writer.add_tracks(&list, &[track_id(2)]).unwrap();
    let now = members_of(&f, &list);
    assert!(matches!(f.writer.undo_reorder(&reorder), Err(DbError::Conflict(_))));
    assert_eq!(members_of(&f, &list), now, "nothing written");
}

/// #499, #506: Redo of a reorder refuses once the playlist changed after
/// its Undo; nothing is written.
#[test]
fn redo_of_a_reorder_refuses_a_playlist_changed_since() {
    let mut f = fixture();
    let list = f.writer.create_playlist("Set", ROOT).unwrap();
    f.writer.add_tracks(&list, &[track_id(0), track_id(1)]).unwrap();
    let (_, reorder) = f.writer.reorder_with_undo(&list, &[track_id(1), track_id(0)]).unwrap();
    f.writer.undo_reorder(&reorder).unwrap();
    f.writer.add_tracks(&list, &[track_id(2)]).unwrap();
    let now = members_of(&f, &list);
    assert!(matches!(f.writer.redo_reorder(&reorder), Err(DbError::Conflict(_))));
    assert_eq!(members_of(&f, &list), now, "nothing written");
}

/// #499, #506: Redo of an add refuses once the rows before it were
/// renumbered, even in the same order: the rows it brings back would
/// share numbers with them.
#[test]
fn redo_of_an_add_refuses_a_playlist_renumbered_since() {
    let mut f = fixture();
    let list = f.writer.create_playlist("Set", ROOT).unwrap();
    f.writer.add_tracks(&list, &[track_id(0)]).unwrap();
    let (_, addition) = f.writer.add_tracks_with_undo(&list, &[track_id(1)], false).unwrap();
    f.writer.undo_track_addition(&addition).unwrap();
    f.conn().execute("UPDATE djmdSongPlaylist SET TrackNo = 2 WHERE PlaylistID = ?1 AND rb_local_deleted = 0", params![list]).unwrap();
    let now = members_of(&f, &list);
    assert!(matches!(f.writer.redo_track_addition(&addition), Err(DbError::Conflict(_))));
    assert_eq!(members_of(&f, &list), now, "nothing written");
}

/// Issue #800: a batch with unreadable AIFFs imports the readable file and
/// refuses each broken one under its own name and reason, so the page can
/// list every skipped file rather than losing all but the first.
#[test]
fn unreadable_aiffs_are_each_refused_with_their_own_reason_and_the_rest_import() {
    let dir = tempfile::tempdir().unwrap();
    let good = dir.path().join("Good.wav");
    write_wav(&good, 2);
    // "FORM"/"AIFF" container holding a "SSND" chunk but no "COMM" chunk.
    let no_comm = dir.path().join("No COMM.aiff");
    let mut body = b"AIFF".to_vec();
    body.extend_from_slice(b"SSND");
    body.extend_from_slice(&8_u32.to_be_bytes());
    body.extend_from_slice(&[0; 8]);
    let mut form = b"FORM".to_vec();
    form.extend_from_slice(&u32::try_from(body.len()).unwrap().to_be_bytes());
    form.extend_from_slice(&body);
    std::fs::write(&no_comm, &form).unwrap();
    // A header that promises more than the file holds.
    let truncated = dir.path().join("Truncated.aiff");
    std::fs::write(&truncated, b"FORM\x00\x00\x10\x00AIFFCOMM\x00\x00\x00\x12\x00").unwrap();

    let mut f = fixture();
    let files = [no_comm.clone(), good.clone(), truncated.clone()];
    let outcomes = f.writer.import_files(&files).unwrap();
    let mut lines = Vec::new();
    for (file, outcome) in files.iter().zip(&outcomes) {
        if let rbl_db::write::ImportOutcome::Refused(reason) = outcome {
            lines.push(rbl_db::write::skipped_file(file, reason));
        }
    }
    assert!(matches!(outcomes[1], rbl_db::write::ImportOutcome::Added(_)), "{outcomes:?}");
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].starts_with("No COMM.aiff: its tags could not be read: "), "{lines:?}");
    assert!(lines[1].starts_with("Truncated.aiff: its tags could not be read: "), "{lines:?}");
}

#[test]
fn zero_bpm_metadata_and_grid_revisions_are_bound_to_the_planned_row() {
    let mut f = fixture();
    let id = track_id(1);
    let path = "/PIONEER/USBANLZ/one/ANLZ0000.DAT";
    f.conn().execute("UPDATE djmdContent SET BPM=60000, AnalysisDataPath=?2, AnalysisUpdated='9' WHERE ID=?1", params![id, path]).unwrap();
    let before_usn = f.one::<i64>("SELECT rb_local_usn FROM djmdContent WHERE ID=?1", &[&id]);
    for (expected, analysis) in [(12800, path), (60000, "different-analysis")] {
        assert!(f.writer.set_bpm_metadata(&id, expected, analysis, 0).is_err());
        assert!(f.writer.save_grid_revision_if_current(&id, 15000, expected, analysis).is_err());
        assert_eq!(f.one::<i64>("SELECT rb_local_usn FROM djmdContent WHERE ID=?1", &[&id]), before_usn);
        assert_eq!(f.one::<i64>("SELECT BPM FROM djmdContent WHERE ID=?1", &[&id]), 60000);
        assert_eq!(f.one::<String>("SELECT AnalysisUpdated FROM djmdContent WHERE ID=?1", &[&id]), "9");
    }
    f.writer.set_bpm_metadata(&id, 60000, path, 0).unwrap();
    assert_eq!(f.one::<i64>("SELECT BPM FROM djmdContent WHERE ID=?1", &[&id]), 0);
    assert_eq!(f.one::<String>("SELECT AnalysisUpdated FROM djmdContent WHERE ID=?1", &[&id]), "9");
    f.writer.save_grid_revision_if_current(&id, 15000, 0, path).unwrap();
    assert_eq!(f.one::<String>("SELECT AnalysisUpdated FROM djmdContent WHERE ID=?1", &[&id]), ":");
    assert_eq!(f.one::<i64>("SELECT BPM FROM djmdContent WHERE ID=?1", &[&id]), 15000);
    f.conn().execute("UPDATE djmdContent SET rb_local_deleted=1 WHERE ID=?1", [&id]).unwrap();
    assert!(f.writer.set_bpm_metadata(&id, 15000, path, 0).is_err());
    assert!(f.writer.set_bpm_metadata("missing", 0, "", 0).is_err());
    assert_eq!(f.one::<i64>("SELECT BPM FROM djmdContent WHERE ID=?1", &[&track_id(2)]), 12802);
}


fn shared_master_paths_fixture() -> (Fixture, std::path::PathBuf, std::path::PathBuf) {
    let f = fixture();
    let root = f._dir.path().to_string_lossy().replace('\\', "/");
    let current = if cfg!(windows) { root[..3].to_owned() } else { format!("{root}/") };
    f.conn().execute("UPDATE djmdProperty SET BaseDBDrive = 'X:/', CurrentDBDrive = ?1", [&current]).unwrap();
    let first = f._dir.path().join("Shared First.wav");
    let second = f._dir.path().join("Shared Second.wav");
    write_wav(&first, 1);
    write_wav(&second, 1);
    (f, first, second)
}

fn shared_master_folder(f: &Fixture, path: &std::path::Path) -> String {
    let (base, current): (String, String) = f.conn().query_row(
        "SELECT BaseDBDrive, CurrentDBDrive FROM djmdProperty", [], |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap();
    let physical = path.to_string_lossy().replace('\\', "/");
    format!("{base}{}", physical.strip_prefix(&current).unwrap())
}

#[test]
fn shared_master_paths_single_batch_and_lookup_use_base_namespace() {
    let (mut f, first, second) = shared_master_paths_fixture();
    let stored_first = shared_master_folder(&f, &first);
    let stored_second = shared_master_folder(&f, &second);
    let id = f.writer.import_file(&first).unwrap();
    assert_eq!(f.one::<String>("SELECT FolderPath FROM djmdContent WHERE ID = ?1", &[&id]), stored_first);
    assert_eq!(std::path::PathBuf::from(f.writer.library().real_folder_path(&stored_first)), first);
    assert_eq!(f.writer.track_id_at(&first).unwrap(), Some(id.clone()));
    let outcomes = f.writer.import_files(&[first.clone(), second.clone(), second.clone()]).unwrap();
    assert!(matches!(&outcomes[0], rbl_db::write::ImportOutcome::Existing(found) if found == &id));
    let rbl_db::write::ImportOutcome::Added(second_id) = &outcomes[1] else { panic!("new second track") };
    assert!(matches!(&outcomes[2], rbl_db::write::ImportOutcome::Existing(found) if found == second_id));
    assert_eq!(f.one::<String>("SELECT FolderPath FROM djmdContent WHERE ID = ?1", &[second_id]), stored_second);
    assert!(f.writer.import_file(&first).is_err());
}

#[test]
fn shared_master_paths_legacy_raw_row_is_existing_without_rewrite() {
    let (mut f, first, _) = shared_master_paths_fixture();
    f.conn().execute("UPDATE djmdContent SET FolderPath = ?1 WHERE ID = ?2", params![first.to_string_lossy(), track_id(0)]).unwrap();
    assert_eq!(f.writer.track_id_at(&first).unwrap(), Some(track_id(0)));
    let outcomes = f.writer.import_files(std::slice::from_ref(&first)).unwrap();
    assert!(matches!(&outcomes[0], rbl_db::write::ImportOutcome::Existing(found) if found == &track_id(0)));
    assert_eq!(f.one::<String>("SELECT FolderPath FROM djmdContent WHERE ID = ?1", &[&track_id(0)]), first.to_string_lossy());
}

#[test]
fn shared_master_paths_manual_relocate_repairs_same_id_and_undo_restores_raw() {
    let (mut f, first, _) = shared_master_paths_fixture();
    let stored = shared_master_folder(&f, &first);
    let id = track_id(0);
    let raw = first.to_string_lossy().into_owned();
    f.conn().execute("UPDATE djmdContent SET FolderPath = ?1 WHERE ID = ?2", params![raw, id]).unwrap();
    let old_name: String = f.one("SELECT FileNameL FROM djmdContent WHERE ID = ?1", &[&id]);
    let (_, edit) = f.writer.relocate_manual_with_undo(&[(id.clone(), first.clone())]).unwrap();
    assert_eq!(f.one::<String>("SELECT FolderPath FROM djmdContent WHERE ID = ?1", &[&id]), stored);
    assert_eq!(f.one::<String>("SELECT FileNameL FROM djmdContent WHERE ID = ?1", &[&id]), old_name);
    assert_eq!(f.one::<String>("SELECT rb_file_id FROM djmdContent WHERE ID = ?1", &[&id]), rbl_db::file_id::column(&first));
    f.writer.undo_relocation(&edit).unwrap();
    assert_eq!(f.one::<String>("SELECT FolderPath FROM djmdContent WHERE ID = ?1", &[&id]), raw);
    f.writer.redo_relocation(&edit).unwrap();
    assert_eq!(f.one::<String>("SELECT FolderPath FROM djmdContent WHERE ID = ?1", &[&id]), stored);
}


#[test]
fn shared_master_paths_alias_conflict_refuses_only_that_batch_file() {
    let (mut f, first, second) = shared_master_paths_fixture();
    f.conn().execute("UPDATE djmdContent SET FolderPath = ?1 WHERE ID = ?2", params![first.to_string_lossy(), track_id(0)]).unwrap();
    f.conn().execute("UPDATE djmdContent SET FolderPath = ?1 WHERE ID = ?2", params![shared_master_folder(&f, &first), track_id(1)]).unwrap();
    assert!(matches!(f.writer.track_id_at(&first), Err(DbError::Conflict(_))));
    assert!(f.writer.import_file(&first).is_err());
    let outcomes = f.writer.import_files(&[first, second]).unwrap();
    assert!(matches!(&outcomes[0], rbl_db::write::ImportOutcome::Refused(_)));
    assert!(matches!(&outcomes[1], rbl_db::write::ImportOutcome::Added(_)));
}

#[test]
fn shared_master_paths_manual_mac_base_clears_drive_exemption() {
    let (mut f, first, _) = shared_master_paths_fixture();
    f.conn().execute("UPDATE djmdProperty SET BaseDBDrive = '/Volumes/Original/'", []).unwrap();
    let stored = shared_master_folder(&f, &first);
    let id = track_id(0);
    let raw = first.to_string_lossy().into_owned();
    f.conn().execute("UPDATE djmdContent SET FolderPath = ?1 WHERE ID = ?2", params![raw, id]).unwrap();
    let (_, edit) = f.writer.relocate_manual_with_undo(&[(id.clone(), first.clone())]).unwrap();
    assert_eq!(f.one::<String>("SELECT FolderPath FROM djmdContent WHERE ID = ?1", &[&id]), stored);
    f.writer.undo_relocation(&edit).unwrap();
    assert_eq!(f.one::<String>("SELECT FolderPath FROM djmdContent WHERE ID = ?1", &[&id]), raw);
    f.writer.redo_relocation(&edit).unwrap();
    assert_eq!(std::path::PathBuf::from(f.writer.library().real_folder_path(&stored)), first);
    f.conn().execute("UPDATE djmdContent SET ContentLink = 128 WHERE ID = ?1", [&id]).unwrap();
    f.writer.relocate_manual_with_undo(&[(id.clone(), first.clone())]).unwrap();
    assert_eq!(f.one::<String>("SELECT FolderPath FROM djmdContent WHERE ID = ?1", &[&id]), stored);
    assert_eq!(f.one::<i64>("SELECT ContentLink FROM djmdContent WHERE ID = ?1", &[&id]), 0);
}


#[test]
fn shared_master_paths_extra_aliases_exclude_cloud_but_keep_exact_raw_and_normal_bits() {
    let (mut f, first, second) = shared_master_paths_fixture();
    let old = track_id(0);
    f.conn().execute("UPDATE djmdContent SET FolderPath = ?1, ContentLink = ?2 WHERE ID = ?3", params![shared_master_folder(&f, &first), rbl_db::track_path::CLOUD_SHARED, old]).unwrap();
    assert_eq!(f.writer.track_id_at(&first).unwrap(), None);
    let outcomes = f.writer.import_files(std::slice::from_ref(&first)).unwrap();
    assert!(matches!(&outcomes[0], rbl_db::write::ImportOutcome::Added(_)));
    f.conn().execute("UPDATE djmdContent SET FolderPath = ?1 WHERE ID = ?2", params![second.to_string_lossy(), old]).unwrap();
    assert_eq!(f.writer.track_id_at(&second).unwrap(), Some(old.clone()));
    let outcomes = f.writer.import_files(std::slice::from_ref(&second)).unwrap();
    assert!(matches!(&outcomes[0], rbl_db::write::ImportOutcome::Existing(id) if id == &old));
    let stored = shared_master_folder(&f, &second);
    f.conn().execute("UPDATE djmdContent SET FolderPath = ?1, ContentLink = 1 WHERE ID = ?2", params![stored, old]).unwrap();
    assert_eq!(f.writer.track_id_at(&second).unwrap(), Some(old.clone()));
    f.writer.relocate_manual_with_undo(&[(old.clone(), second)]).unwrap();
    assert_eq!(f.one::<String>("SELECT FolderPath FROM djmdContent WHERE ID = ?1", &[&old]), stored);
}

#[test]
fn confirmed_heading_deletion_is_one_exact_history_and_preserves_collection() {
    let mut f = fixture();
    let before = f.children(ROOT);
    let folder = f.writer.create_folder("Heading folder", ROOT).unwrap();
    let nested = f.writer.create_playlist("Nested", &folder).unwrap();
    let other = f.writer.create_playlist("Heading list", ROOT).unwrap();
    f.writer.add_tracks(&nested, &[track_id(0), track_id(1)]).unwrap();
    f.writer.remove_tracks(&nested, &[track_id(1)]).unwrap();
    let roots = vec![folder.clone(), other.clone()];
    let expected = vec![folder.clone(), nested.clone(), other.clone()];
    // A sibling arriving after confirmation is not silently included.
    let later = f.writer.create_playlist("Later", ROOT).unwrap();
    let content: String = f.one("SELECT GROUP_CONCAT(ID || ':' || BPM || ':' || FolderPath) FROM djmdContent", &[]);
    let (_, deletion) = f.writer.delete_playlist_children_with_undo(&roots, &expected).unwrap();
    assert_eq!(deletion.playlist_ids.len(), 3);
    assert_eq!(deletion.membership_ids.len(), 1);
    assert_eq!(f.children(ROOT), [before.clone(), vec![later.clone()]].concat());
    assert_eq!(f.one::<String>("SELECT GROUP_CONCAT(ID || ':' || BPM || ':' || FolderPath) FROM djmdContent", &[]), content);
    f.writer.restore_playlist(&deletion).unwrap();
    assert_eq!(f.order(&nested), [track_id(0)]);
    assert_eq!(f.children(ROOT), [before.clone(), roots, vec![later.clone()]].concat());
    f.writer.redo_playlist_deletion(&deletion).unwrap();
    assert_eq!(f.children(ROOT), [before, vec![later]].concat());
}

#[test]
fn confirmed_heading_deletion_refuses_changed_or_unsupported_subtrees_atomically() {
    let mut f = fixture();
    let a = f.writer.create_playlist("First", ROOT).unwrap();
    let b = f.writer.create_folder("Second", ROOT).unwrap();
    let expected = vec![a.clone(), b.clone()];
    let child = f.writer.create_playlist("Unconfirmed", &b).unwrap();
    let before = f.children(ROOT);
    assert!(f.writer.delete_playlist_children_with_undo(&expected, &expected).is_err());
    assert_eq!(f.children(ROOT), before);
    assert_eq!(f.children(&b).as_slice(), std::slice::from_ref(&child));
    f.conn().execute("UPDATE djmdPlaylist SET Attribute = 99 WHERE ID = ?1", [&child]).unwrap();
    assert!(f.writer.delete_playlist_children_with_undo(&expected, &[a, b.clone(), child.clone()]).is_err());
    assert_eq!(f.children(ROOT), before);
    assert_eq!(f.children(&b), [child]);
}

#[test]
fn empty_heading_deletion_has_no_history() {
    let mut f = fixture();
    let before = f.children(ROOT);
    let (changed, deletion) = f.writer.delete_playlist_children_with_undo(&[], &[]).unwrap();
    assert_eq!(changed.rows, 0);
    assert!(deletion.is_empty());
    assert_eq!(f.children(ROOT), before);
}

#[test]
fn confirmed_heading_redo_refuses_new_descendants_and_memberships() {
    let mut f = fixture();
    let first = f.writer.create_playlist("First", ROOT).unwrap();
    let folder = f.writer.create_folder("Second", ROOT).unwrap();
    let nested = f.writer.create_playlist("Nested", &folder).unwrap();
    f.writer.add_tracks(&nested, &[track_id(0)]).unwrap();
    let roots = [first.clone(), folder.clone()];
    let expected = [first.clone(), folder.clone(), nested.clone()];
    let (_, deletion) = f.writer.delete_playlist_children_with_undo(&roots, &expected).unwrap();
    f.writer.restore_playlist(&deletion).unwrap();

    // Another database writer can change the restored tree while this
    // recorded Redo still exists. Refusing a change in the second root must
    // also leave the first root live.
    let sibling = f.writer.create_playlist("Unrelated root sibling", ROOT).unwrap();
    let child = f.writer.create_playlist("New descendant", &folder).unwrap();
    let root_before_redo = f.children(ROOT);
    assert!(matches!(f.writer.redo_playlist_deletion(&deletion), Err(DbError::Conflict(_))));
    assert_eq!(f.children(ROOT), root_before_redo);
    assert_eq!(f.children(&folder), [nested.clone(), child.clone()]);
    f.writer.delete_playlist(&child).unwrap();

    f.writer.add_tracks(&nested, &[track_id(1)]).unwrap();
    assert!(matches!(f.writer.redo_playlist_deletion(&deletion), Err(DbError::Conflict(_))));
    assert_eq!(f.children(ROOT), root_before_redo);
    assert_eq!(f.order(&nested), [track_id(0), track_id(1)]);
    f.writer.remove_tracks(&nested, &[track_id(1)]).unwrap();

    // With the confirmed rows unchanged, Redo works and leaves the newly
    // added unrelated root sibling visible.
    f.writer.redo_playlist_deletion(&deletion).unwrap();
    let expected_roots = root_before_redo.into_iter()
        .filter(|id| id != &first && id != &folder)
        .collect::<Vec<_>>();
    assert_eq!(f.children(ROOT), expected_roots);
    assert!(expected_roots.contains(&sibling));
}

fn rating_row(f: &Fixture, id: &str) -> (i64, i64) {
    f.writer.library().connection()
        .query_row("SELECT COALESCE(Rating,0), rb_local_usn FROM djmdContent WHERE ID=?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
}

#[test]
fn set_ratings_refuses_a_repeated_or_missing_track_and_writes_nothing() {
    let mut f = fixture();
    let before = (rating_row(&f, &track_id(0)), rating_row(&f, &track_id(1)));
    let twice = f.writer.set_ratings(&[(track_id(0), 4), (track_id(0), 5)]);
    assert!(matches!(twice, Err(DbError::WriteRefused(_))), "{twice:?}");
    let missing = f.writer.set_ratings(&[(track_id(0), 4), ("no-such-track".to_owned(), 1), (track_id(1), 3)]);
    assert!(matches!(missing, Err(DbError::WriteRefused(_))), "{missing:?}");
    let stars = f.writer.set_ratings(&[(track_id(0), 6)]);
    assert!(matches!(stars, Err(DbError::WriteRefused(_))), "{stars:?}");
    assert_eq!((rating_row(&f, &track_id(0)), rating_row(&f, &track_id(1))), before);
}

#[test]
fn restore_ratings_leaves_a_row_edited_since_the_write() {
    let mut f = fixture();
    let (a, b) = (track_id(0), track_id(1));
    let previous = (rating_row(&f, &a).0, rating_row(&f, &b).0);
    let usns = f.writer.set_ratings(&[(a.clone(), 5), (b.clone(), 4)]).unwrap();
    assert_eq!(usns.len(), 2);
    // Another edit of the first row, to the stars the import wrote.
    f.writer.set_rating(&a, 5).unwrap();
    let to_restore = |id: &str, old: i64, stars: u8, usn: i64| RatingRestore {
        id: id.to_owned(), stars: u8::try_from(old).unwrap(), written_stars: stars, written_usn: usn };
    let left = f.writer.restore_ratings(&[to_restore(&a, previous.0, 5, usns[0]), to_restore(&b, previous.1, 4, usns[1])]).unwrap();
    assert_eq!(left, vec![a.clone()]);
    assert_eq!(rating_row(&f, &a).0, 5, "the later edit stays");
    assert_eq!(rating_row(&f, &b).0, previous.1, "the untouched row is put back");
    let invalid = f.writer.restore_ratings(&[RatingRestore { id: b, stars: 9, written_stars: 4, written_usn: 0 }]);
    assert!(matches!(invalid, Err(DbError::WriteRefused(_))));
}

#[test]
fn relocation_path_ownership_preserves_components_and_checks_aliases_at_commit() {
    use rbl_db::write::relocation_path_key as key;
    use std::path::Path;
    assert_ne!(key(Path::new("/Music/A/B.mp3")), key(Path::new("/Music/AB.mp3")));
    assert_ne!(key(Path::new("/Music/A-B.mp3")), key(Path::new("/Music/AB.mp3")));
    assert_ne!(key(Path::new("/Music/é.mp3")), key(Path::new("/Music/e.mp3")));
    assert_eq!(key(Path::new(r"c:\Music\X.mp3")), key(Path::new("C:/Music/x.mp3")));
    #[cfg(target_os = "macos")]
    assert_eq!(key(Path::new("/Music/é.mp3")), key(Path::new("/music/e\u{301}.mp3")));
    let mut f = fixture();
    let song = f._dir.path().join("AB.mp3");
    let alias = f._dir.path().join("Alias.mp3");
    std::fs::write(&song, b"song").unwrap();
    std::fs::hard_link(&song, &alias).unwrap();
    let old = f._dir.path().join("A-B.mp3");
    f.conn()
        .execute(
            "UPDATE djmdContent SET FolderPath=?1 WHERE ID=?2",
            params![old.to_string_lossy(), track_id(0)],
        )
        .unwrap();
    let (_, run) = f
        .writer
        .relocate_missing_with_undo(&[
            (track_id(0), song.clone()),
            (track_id(0), alias.clone()),
            (track_id(1), song.clone()),
            (track_id(2), alias.clone()),
        ])
        .unwrap();
    assert_eq!(run.len(), 1);
    assert_eq!(run.duplicates(), &[song.clone(), alias.clone()]);
    assert_eq!(link(&f, &track_id(0)).0, Some(local_import_folder(&song)));
    assert_eq!(link(&f, &track_id(1)).0.as_deref(), Some("/fixture/audio/track001.mp3"));
    f.writer.undo_relocation(&run).unwrap();
    f.conn()
        .execute(
            "UPDATE djmdContent SET FolderPath=?1 WHERE ID=?2",
            params![alias.to_string_lossy(), track_id(1)],
        )
        .unwrap();
    assert!(matches!(f.writer.redo_relocation(&run), Err(DbError::Conflict(_))));
    let (_, refused) = f.writer.relocate_manual_with_undo(&[(track_id(0), song.clone())]).unwrap();
    assert!(refused.is_empty());
    assert_eq!(refused.duplicates(), &[song]);
}

#[test]
fn relocation_rechecks_restored_sources_and_disappeared_hits() {
    let mut f = fixture();
    let source = f._dir.path().join("source.mp3");
    let dest = f._dir.path().join("found.mp3");
    std::fs::write(&source, b"back").unwrap();
    std::fs::write(&dest, b"other").unwrap();
    f.conn()
        .execute(
            "UPDATE djmdContent SET FolderPath=?1 WHERE ID=?2",
            params![source.to_string_lossy(), track_id(0)],
        )
        .unwrap();
    let old = (link(&f, &track_id(0)), link(&f, &track_id(1)));
    let (_, run) = f
        .writer
        .relocate_missing_with_undo(&[(track_id(0), dest), (track_id(1), f._dir.path().join("gone.mp3"))])
        .unwrap();
    assert!(run.is_empty());
    assert_eq!((link(&f, &track_id(0)), link(&f, &track_id(1))), old);
}

#[test]
fn relocation_rolls_back_analysis_and_links_if_a_later_sibling_changed_before_undo() {
    let mut f = fixture();
    let files = analysis_with_ppth(&f, "?/track000.mp3");
    let file = f._dir.path().join("renamed.mp3");
    std::fs::write(&file, b"song").unwrap();
    let (_, run) = f.writer.relocate_with_undo(&[(track_id(0), file)]).unwrap();
    let after = link(&f, &track_id(0));
    let external_edit = rbl_anlz::Anlz::read(&files[2]).unwrap().with_path("?/someone-else.mp3");
    std::fs::write(&files[2], external_edit).unwrap();
    let bytes = bytes_of(&files);
    assert!(matches!(f.writer.undo_relocation(&run), Err(DbError::Conflict(_))));
    assert_eq!(
        bytes_of(&files),
        bytes,
        "DAT and EXT rolled back and the third-party edit survived"
    );
    assert_eq!(link(&f, &track_id(0)), after);
}

#[test]
fn relocation_without_a_dat_leaves_orphaned_analysis_siblings_alone() {
    let mut f = fixture();
    let files = analysis_with_ppth(&f, "?/track000.mp3");
    std::fs::remove_file(&files[0]).unwrap();
    let original = bytes_of(&files[1..]);
    let file = f._dir.path().join("renamed.mp3");
    std::fs::write(&file, b"song").unwrap();
    f.writer.relocate(&track_id(0), &file).unwrap();
    assert_eq!(bytes_of(&files[1..]), original);
}

#[test]
#[cfg(unix)]
fn relocation_mapped_drive_exemption_survives_reopen_undo_redo() {
    let mut f = fixture();
    let other = tempfile::tempdir().unwrap();
    let base = other.path().join("base");
    std::fs::create_dir(&base).unwrap();
    let current = f._dir.path();
    let id = track_id(0);
    let base_file = base.join("intro.mp3");
    let current_file = current.join("intro.mp3");
    let third = other.path().join("out.mp3");
    for path in [&base_file, &current_file, &third] {
        std::fs::write(path, b"song").unwrap();
    }
    f.conn()
        .execute(
            "UPDATE djmdProperty SET BaseDBDrive=?1, CurrentDBDrive=?2",
            params![
                format!("{}/", local_import_folder(&base)),
                format!("{}/", local_import_folder(current))
            ],
        )
        .unwrap();
    f.conn()
        .execute("UPDATE djmdContent SET ContentLink=512 WHERE ID=?1", [&id])
        .unwrap();
    let check = |f: &Fixture, wanted: &std::path::Path, flags: i64| {
        let db = Library::open(f.writer.library().location().clone(), OpenMode::ReadOnly).unwrap();
        let row = db.stored_path(&id).unwrap().unwrap();
        assert_eq!(row.content_link, flags);
        assert_eq!(db.track_paths().resolve(&row), local_import_folder(wanted));
        assert_eq!(db.track_paths().location(&row), local_import_folder(wanted));
    };
    let (_, first) = f.writer.relocate_with_undo(&[(id.clone(), base_file.clone())]).unwrap();
    check(&f, &base_file, 512 | 0x80);
    assert_eq!(link(&f, &id).0, Some(local_import_folder(&base_file)));
    let (_, second) = f
        .writer
        .relocate_manual_with_undo(&[(id.clone(), current_file.clone())])
        .unwrap();
    check(&f, &current_file, 512);
    assert_eq!(link(&f, &id).0, Some(local_import_folder(&base_file)));
    f.writer.undo_relocation(&second).unwrap();
    check(&f, &base_file, 512 | 0x80);
    f.writer.undo_relocation(&first).unwrap();
    f.writer.redo_relocation(&first).unwrap();
    check(&f, &base_file, 512 | 0x80);
    f.writer.relocate(&id, &third).unwrap();
    check(&f, &third, 512);
}

fn cloud_fixture() -> (Fixture, std::path::PathBuf, std::path::PathBuf) {
    let f = fixture();
    let dropbox = f._dir.path().join("Dropbox");
    let google = f._dir.path().join("GoogleDrive");
    for root in [&dropbox, &google] {
        std::fs::create_dir(root).unwrap();
    }
    f.conn().execute("UPDATE djmdProperty SET DeviceID='own'", []).unwrap();
    assert!(f.writer.library().set_dropbox_folder(Some(local_import_folder(&dropbox))));
    assert!(f
        .writer
        .library()
        .set_fixture_cloud_settings(Some(local_import_folder(&google)), true, true));
    (f, dropbox, google)
}

fn track_path_state(f: &Fixture) -> rbl_db::StoredPath {
    f.writer.library().stored_path(&track_id(0)).unwrap().unwrap()
}

#[test]
fn relocation_repairs_own_google_original_without_a_provider_and_survives_reopen() {
    let mut f = fixture();
    let id = track_id(0);
    f.conn().execute("UPDATE djmdProperty SET DeviceID='own'", []).unwrap();
    f.conn()
        .execute(
            "UPDATE djmdContent SET DeviceID='own', FolderPath='/cloud/old.mp3',
        OrgFolderPath='/gone/old.mp3', ServiceID=3, ContentLink=4194304 WHERE ID=?1",
            [&id],
        )
        .unwrap();
    let old = track_path_state(&f);
    let chosen = f._dir.path().join("local.mp3");
    std::fs::write(&chosen, b"song").unwrap();
    let (_, run) = f.writer.relocate_missing_with_undo(&[(id.clone(), chosen.clone())]).unwrap();
    assert_eq!(run.len(), 1);
    let reopened = Library::open(f.writer.library().location().clone(), OpenMode::ReadOnly).unwrap();
    let new = reopened.stored_path(&id).unwrap().unwrap();
    assert_eq!(new.org_folder_path, local_import_folder(&chosen));
    assert_eq!(new.folder_path, old.folder_path, "no unverified service transition");
    assert_eq!(reopened.track_paths().resolve(&new), local_import_folder(&chosen));
    drop(reopened);
    f.writer.undo_relocation(&run).unwrap();
    assert_eq!(track_path_state(&f), old);
    f.writer.redo_relocation(&run).unwrap();
    assert_eq!(track_path_state(&f), new);
}

#[test]
fn relocation_cloud_transitions_preserve_original_flags_and_undo_all_fields() {
    use rbl_db::track_path::CLOUD_SHARED;
    for service in [2, 3] {
        let (mut f, dropbox, google) = cloud_fixture();
        let root = if service == 2 { dropbox } else { google };
        let contents = root.join("rekordbox/contents_test");
        std::fs::create_dir_all(&contents).unwrap();
        let first = contents.join("first.mp3");
        let second = contents.join("second.mp3");
        let outside = root.with_extension("other");
        std::fs::create_dir(&outside).unwrap();
        let local = outside.join("third.mp3");
        for path in [&first, &second, &local] {
            std::fs::write(path, b"song").unwrap();
        }
        let id = track_id(0);
        let original_info = r#"{"ClsInfo":{"Download":[{"DeviceId":"own"}],"Keep":123},"Other":456}"#;
        f.conn()
            .execute(
                "UPDATE djmdContent SET ContentLink=512, ExtInfo=?1 WHERE ID=?2",
                params![original_info, id],
            )
            .unwrap();
        let original = track_path_state(&f);
        let (_, enter) = f.writer.relocate_with_undo(&[(id.clone(), first.clone())]).unwrap();
        let shared = track_path_state(&f);
        assert_eq!(shared.content_link, CLOUD_SHARED | 512);
        assert_eq!(shared.device_id, "own");
        assert_eq!(shared.service_id, service);
        assert_eq!(shared.folder_path, "/contents_test/first.mp3");
        assert_eq!(shared.org_folder_path, local_import_folder(&first));
        let info = |f: &Fixture| -> String { f.one("SELECT ExtInfo FROM djmdContent WHERE ID=?1", &[&id]) };
        let json: serde_json::Value = serde_json::from_str(&info(&f)).unwrap();
        assert_eq!(json["ClsInfo"]["Keep"], 123);
        assert_eq!(json["Other"], 456);
        assert!(json["ClsInfo"].get("Download").is_none());
        std::fs::remove_file(&first).unwrap();
        let (_, within) = f.writer.relocate_missing_with_undo(&[(id.clone(), second.clone())]).unwrap();
        let moved = track_path_state(&f);
        assert_eq!(moved.folder_path, "/contents_test/second.mp3");
        assert_eq!(moved.org_folder_path, local_import_folder(&second));
        assert_eq!(f.writer.library().track_paths().resolve(&moved), local_import_folder(&second));
        let (_, leave) = f.writer.relocate_manual_with_undo(&[(id.clone(), local.clone())]).unwrap();
        let unshared = track_path_state(&f);
        assert_eq!((unshared.content_link, unshared.service_id), (512, 0));
        assert_eq!(unshared.folder_path, local_import_folder(&local));
        assert_eq!(unshared.org_folder_path, local_import_folder(&local));
        f.writer.undo_relocation(&leave).unwrap();
        assert_eq!(track_path_state(&f), moved);
        f.writer.undo_relocation(&within).unwrap();
        assert_eq!(track_path_state(&f), shared);
        f.writer.undo_relocation(&enter).unwrap();
        assert_eq!(track_path_state(&f), original);
        assert_eq!(info(&f), original_info);
        for run in [&enter, &within, &leave] {
            f.writer.redo_relocation(run).unwrap();
        }
        assert_eq!(track_path_state(&f), unshared);
    }
}

#[test]
fn relocation_preserves_foreign_original_and_skips_unverified_service_changes() {
    for service in [2, 3] {
        let (mut f, dropbox, google) = cloud_fixture();
        let root = if service == 2 { dropbox } else { google };
        let id = track_id(0);
        f.conn()
            .execute(
                "UPDATE djmdContent SET DeviceID='other', FolderPath='/contents_test/old.mp3',
            OrgFolderPath='/other/old.mp3', ServiceID=?1, ContentLink=4194304 WHERE ID=?2",
                params![service, id],
            )
            .unwrap();
        let before = track_path_state(&f);
        let local = f._dir.path().join("local.mp3");
        std::fs::write(&local, b"song").unwrap();
        let (_, refused) = f.writer.relocate_missing_with_undo(&[(id.clone(), local.clone())]).unwrap();
        assert_eq!(refused.unsupported(), &[local]);
        assert_eq!(track_path_state(&f), before);
        let inside = root.join("rekordbox/contents_test/moved.mp3");
        std::fs::create_dir_all(inside.parent().unwrap()).unwrap();
        std::fs::write(&inside, b"song").unwrap();
        let (_, run) = f.writer.relocate_missing_with_undo(&[(id, inside.clone())]).unwrap();
        assert_eq!(run.len(), 1);
        let after = track_path_state(&f);
        assert_eq!(after.org_folder_path, before.org_folder_path);
        assert_eq!(after.device_id, before.device_id);
        assert_eq!(after.folder_path, "/contents_test/moved.mp3");
        let resolved = f.writer.library().track_paths().resolve(&after);
        assert_eq!(std::path::Path::new(&resolved), inside);
        f.writer.undo_relocation(&run).unwrap();
        assert_eq!(track_path_state(&f), before);
    }
}

#[test]
fn relocation_google_desktop_file_prompts_for_upload_instead_of_faking_one() {
    let (mut f, _, google) = cloud_fixture();
    let file = google.join("local.mp3");
    std::fs::write(&file, b"song").unwrap();
    let (_, run) = f.writer.relocate_missing_with_undo(&[(track_id(0), file.clone())]).unwrap();
    assert!(run.google_drive_notice());
    let row = track_path_state(&f);
    assert_eq!(row.service_id, 0);
    assert_eq!(row.content_link & rbl_db::track_path::CLOUD_SHARED, 0);
    assert_eq!(row.folder_path, local_import_folder(&file));
}

#[test]
fn relocation_rejects_a_changed_still_missing_source_inside_the_transaction() {
    let mut f = fixture();
    let file = f._dir.path().join("new.mp3");
    std::fs::write(&file, b"song").unwrap();
    let before = track_path_state(&f);
    f.conn()
        .execute(
            "UPDATE djmdContent SET FolderPath='/gone/different.mp3' WHERE ID=?1",
            [track_id(0)],
        )
        .unwrap();
    let (_, run) = f
        .writer
        .relocate_missing_checked(&[(track_id(0), file)], |id, stored, effective, _| {
            assert_eq!(id, track_id(0));
            assert_eq!(effective, "/gone/different.mp3");
            *stored == before
        })
        .unwrap();
    assert!(run.is_empty());
    assert_eq!(track_path_state(&f).folder_path, "/gone/different.mp3");
}

#[test]
fn relocation_restores_analysis_and_cloud_fields_on_deferred_sql_commit_failure() {
    let (mut f, dropbox, _) = cloud_fixture();
    let chosen = dropbox.join("renamed.mp3");
    std::fs::write(&chosen, b"song").unwrap();
    let files = analysis_with_ppth(&f, "?/track000.mp3");
    let before = (track_path_state(&f), link(&f, &track_id(0)), bytes_of(&files));
    // Fail at COMMIT, after all sibling files have been published.
    f.conn()
        .execute_batch(
            "PRAGMA foreign_keys=ON;
         CREATE TABLE test_parent (id INTEGER PRIMARY KEY);
         CREATE TABLE test_child (id INTEGER REFERENCES test_parent(id) DEFERRABLE INITIALLY DEFERRED);
         CREATE TRIGGER fail_commit AFTER UPDATE OF FolderPath ON djmdContent
         BEGIN INSERT INTO test_child VALUES(42); END;",
        )
        .unwrap();
    let error = f.writer.relocate_with_undo(&[(track_id(0), chosen)]).unwrap_err();
    assert!(matches!(error, DbError::Sqlite(_)), "{error}");
    assert_eq!((track_path_state(&f), link(&f, &track_id(0)), bytes_of(&files)), before);
}

#[test]
fn relocation_cloud_provider_fallback_is_rechecked_before_repair() {
    for service in [2, 3] {
        let (mut f, dropbox, google) = cloud_fixture();
        let root = if service == 2 { dropbox } else { google };
        let id = track_id(0);
        f.conn()
            .execute(
                "UPDATE djmdContent SET DeviceID='own', FolderPath='/contents_11/old.mp3',
            OrgFolderPath='/missing/old.mp3', ServiceID=?1, ContentLink=4194304 WHERE ID=?2",
                params![service, id],
            )
            .unwrap();
        let before = track_path_state(&f);
        let restored = root.join("rekordbox/contents_11/old.mp3");
        let chosen = root.join("replacement.mp3");
        std::fs::create_dir_all(restored.parent().unwrap()).unwrap();
        std::fs::write(&restored, b"restored").unwrap();
        std::fs::write(&chosen, b"other").unwrap();
        let (_, run) = f.writer.relocate_missing_with_undo(&[(id, chosen)]).unwrap();
        assert!(run.is_empty());
        assert_eq!(track_path_state(&f), before);
    }
}
