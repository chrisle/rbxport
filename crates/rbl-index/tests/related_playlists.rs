#![allow(clippy::pedantic, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use rbl_index::testing::{add_folder, add_playlist, add_smart_playlist, library_from, TestTrack};

fn tracks() -> Vec<TestTrack> {
    vec![
        TestTrack {
            id: 1,
            title: "Alpha",
            artist: "Daft Punk",
            album: "Discovery",
            genre: "House",
            bpm_x100: 12_800,
            path: "/m/alpha.mp3",
            ..TestTrack::default()
        },
        TestTrack {
            id: 2,
            title: "Beta",
            artist: "Bicep",
            album: "Isles",
            genre: "Electronica",
            bpm_x100: 12_000,
            path: "/m/beta.mp3",
            ..TestTrack::default()
        },
    ]
}

#[test]
fn related_playlists_lists_ordinary_and_smart_containers() {
    let mut lib = library_from(&tracks());
    add_playlist(&mut lib, "Club", &[0]);
    let rule = "<NODE Id=\"1\" LogicalOperator=\"1\" AutomaticUpdate=\"1\"><CONDITION PropertyName=\"genre\" Operator=\"8\" ValueUnit=\"\" ValueLeft=\"house\" ValueRight=\"\"/></NODE>";
    add_smart_playlist(&mut lib, "House", rule);

    assert_eq!(lib.playlists_containing(0), vec![0, 1]);
    assert!(lib.playlists_containing(1).is_empty());
}

#[test]
fn a_folder_is_not_a_playlist_a_track_is_in() {
    let mut lib = library_from(&tracks());
    let folder = add_folder(&mut lib, "Gigs");
    // The builders top the tree, so the nesting is set by hand here.
    let nested = add_playlist(&mut lib, "Friday", &[0]);
    let mut playlists = (*lib.playlists()).clone();
    playlists.parent[nested] = folder as u32;
    lib.set_playlists(playlists);

    // The folder holds playlists, not tracks; the playlist under it holds one.
    assert_eq!(lib.playlists_containing(0), vec![nested]);
    assert!(lib.playlists_containing(1).is_empty());
}

#[test]
fn histories_containing_lists_sessions_that_played_the_track_not_folders() {
    use rbl_index::testing::add_history;
    let mut lib = library_from(&tracks());
    let first = add_history(&mut lib, "Friday", &[0, 1, 0]);
    let second = add_history(&mut lib, "Saturday", &[1]);
    // A year folder groups sessions and plays nothing, even if given members.
    let mut histories = (*lib.histories()).clone();
    let year = histories.ids.len();
    histories.ids.push(3000);
    histories.names.push("2026");
    histories.parent.push(rbl_index::NO_ID);
    histories.seq.push(9);
    histories.attribute.push(1);
    histories.smart.push("");
    histories.members.push(vec![0]);
    histories.parent[second] = year as u32;
    lib.set_histories(histories);

    // Track 0 was played twice in one session: listed once. Playlists are untouched.
    assert_eq!(lib.histories_containing(0), vec![first]);
    assert_eq!(lib.histories_containing(1), vec![first, second]);
    assert!(lib.playlists_containing(0).is_empty());
}
