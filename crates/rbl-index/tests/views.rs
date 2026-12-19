//! View semantics: ordering, search, windowing and the edge cases that would
//! otherwise show up as a panic in front of the user.
#![allow(clippy::pedantic, clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use rbl_index::testing::{add_history, add_playlist, add_smart_playlist, library_from, TestTrack};
use rbl_index::{ListTotals, SortColumn, TrackSource, ViewSpec};

fn track(id: u64, title: &'static str, artist: &'static str, bpm: u32) -> TestTrack {
    TestTrack {
        id,
        title,
        artist,
        bpm_x100: bpm,
        length_sec: 200 + id as u32,
        ..TestTrack::default()
    }
}

fn sample() -> Vec<TestTrack> {
    vec![
        track(1, "Zebra", "ARTBAT", 12800),
        track(2, "apple", "Meduza", 13000),
        track(3, "Ébano", "Tujamo", 12400),
        track(4, "Banana", "artbat", 0),
        track(5, "Cherry (Extended Mix)", "Kryder", 14000),
    ]
}

fn spec(sort: SortColumn, descending: bool, query: &str) -> ViewSpec {
    ViewSpec { source: TrackSource::Collection, sort, descending, query: query.to_owned(), filter: Default::default() }
}

#[test]
fn sorts_keys_by_their_names_with_the_sharps_apart_and_blanks_last() {
    let keyed: Vec<TestTrack> = [(1, "Fm"), (2, "F#"), (3, ""), (4, "F"), (5, "F#m"), (6, "Abm"), (7, "A")]
        .into_iter()
        .map(|(id, key)| TestTrack { id, title: "t", key, ..TestTrack::default() })
        .collect();
    let lib = library_from(&keyed);
    let view = lib.open_view(&spec(SortColumn::Key, false, ""));
    let keys: Vec<&str> = view.rows.iter().map(|&r| lib.key_name(r)).collect();
    // The general fold drops `#`, which used to put F and F# on top of each other.
    assert_eq!(keys, ["A", "Abm", "F", "F#", "F#m", "Fm", ""]);
}

#[test]
fn sorts_keys_round_the_camelot_wheel_for_the_alphanumeric_display() {
    let keyed: Vec<TestTrack> = [(1, "A"), (2, "Abm"), (3, "B"), (4, "Ebm"), (5, "E"), (6, "Odd"), (7, "G#m")]
        .into_iter()
        .map(|(id, key)| TestTrack { id, title: "t", key, ..TestTrack::default() })
        .collect();
    let lib = library_from(&keyed);
    let view = lib.open_view(&spec(SortColumn::KeyCamelot, false, ""));
    let keys: Vec<&str> = view.rows.iter().map(|&r| lib.key_name(r)).collect();
    // 1A, 1A (an enharmonic spelling), 1B, 2A, 11B, 12B, and what is not a key.
    assert_eq!(keys, ["Abm", "G#m", "B", "Ebm", "A", "E", "Odd"]);
    let view = lib.open_view(&spec(SortColumn::KeyCamelot, true, ""));
    assert_eq!(lib.key_name(view.rows[0]), "Odd", "descending is the same order reversed");
}

#[test]
fn sorts_by_title_case_and_accent_insensitively() {
    let lib = library_from(&sample());
    let view = lib.open_view(&spec(SortColumn::Title, false, ""));
    let titles: Vec<&str> = view.rows.iter().map(|&r| lib.title.get(r as usize)).collect();
    assert_eq!(titles, ["apple", "Banana", "Cherry (Extended Mix)", "Ébano", "Zebra"]);
}

#[test]
fn sorts_by_comment_case_and_accent_insensitively() {
    let tracks = ["Zebra", "apple", "Ébano", "Banana"]
        .into_iter()
        .enumerate()
        .map(|(index, comment)| TestTrack {
            id: index as u64 + 1,
            title: "track",
            comment,
            ..TestTrack::default()
        })
        .collect::<Vec<_>>();
    let lib = library_from(&tracks);
    let view = lib.open_view(&spec(SortColumn::Comment, false, ""));
    let comments: Vec<&str> = view.rows.iter().map(|&row| lib.comment.get(row as usize)).collect();
    assert_eq!(comments, ["apple", "Banana", "Ébano", "Zebra"]);
}

#[test]
fn descending_is_the_exact_reverse_of_ascending() {
    let lib = library_from(&sample());
    let asc = lib.open_view(&spec(SortColumn::Title, false, ""));
    let desc = lib.open_view(&spec(SortColumn::Title, true, ""));
    let mut reversed = desc.rows.clone();
    reversed.reverse();
    assert_eq!(asc.rows, reversed);
}

#[test]
fn sorts_numerically_not_lexically() {
    let lib = library_from(&sample());
    let view = lib.open_view(&spec(SortColumn::Bpm, false, ""));
    let bpms: Vec<u32> = view.rows.iter().map(|&r| lib.bpm_x100[r as usize]).collect();
    assert_eq!(bpms, [0, 12400, 12800, 13000, 14000]);
}

#[test]
fn search_is_case_and_accent_insensitive() {
    let lib = library_from(&sample());
    assert_eq!(lib.open_view(&spec(SortColumn::Title, false, "ARTBAT")).len(), 2);
    assert_eq!(lib.open_view(&spec(SortColumn::Title, false, "ebano")).len(), 1);
    assert_eq!(lib.open_view(&spec(SortColumn::Title, false, "ÉBANO")).len(), 1);
}

#[test]
fn search_requires_every_token() {
    let lib = library_from(&sample());
    assert_eq!(lib.open_view(&spec(SortColumn::Title, false, "cherry extended")).len(), 1);
    assert_eq!(lib.open_view(&spec(SortColumn::Title, false, "cherry zebra")).len(), 0);
}

#[test]
fn search_ignores_punctuation() {
    let lib = library_from(&sample());
    assert_eq!(lib.open_view(&spec(SortColumn::Title, false, "(extended mix)")).len(), 1);
}

/// rbxport#891: a Japanese-only query used to fold to "", which the track
/// view treated as no filter and left the full list visible.
fn japanese_sample() -> Vec<TestTrack> {
    vec![
        TestTrack {
            id: 1,
            title: "ナイト・テスト曲",
            comment: "RBXTEST001",
            ..TestTrack::default()
        },
        TestTrack {
            id: 2,
            title: "Daylight Groove",
            comment: "RBXTEST002",
            ..TestTrack::default()
        },
    ]
}

#[test]
fn a_japanese_only_query_filters_to_the_matching_track() {
    let lib = library_from(&japanese_sample());
    let view = lib.open_view(&spec(SortColumn::Title, false, "ナイト・テスト曲"));
    assert_eq!(view.len(), 1);
    assert_eq!(lib.title.get(view.rows[0] as usize), "ナイト・テスト曲");
}

#[test]
fn a_non_matching_japanese_query_yields_zero_results_not_the_full_list() {
    let lib = library_from(&japanese_sample());
    let view = lib.open_view(&spec(SortColumn::Title, false, "見つからない"));
    assert_eq!(view.len(), 0);
}

#[test]
fn an_ascii_query_still_works_alongside_japanese_titles() {
    let lib = library_from(&japanese_sample());
    assert_eq!(lib.open_view(&spec(SortColumn::Title, false, "RBXTEST001")).len(), 1);
    assert_eq!(lib.open_view(&spec(SortColumn::Title, false, "Daylight")).len(), 1);
}

#[test]
fn accent_folding_is_unchanged_by_the_japanese_fix() {
    let lib = library_from(&sample());
    assert_eq!(lib.open_view(&spec(SortColumn::Title, false, "ebano")).len(), 1);
    assert_eq!(lib.open_view(&spec(SortColumn::Title, false, "ÉBANO")).len(), 1);
}

#[test]
fn refining_a_view_matches_searching_from_scratch() {
    let lib = library_from(&sample());
    let broad = lib.open_view(&spec(SortColumn::Title, false, "a"));
    let refined = lib.refine(&broad, "artbat");
    let direct = lib.open_view(&spec(SortColumn::Title, false, "artbat"));
    let mut a = refined.rows.clone();
    let mut b = direct.rows.clone();
    a.sort_unstable();
    b.sort_unstable();
    assert_eq!(a, b);
}

#[test]
fn clearing_the_query_restores_the_previous_set() {
    let lib = library_from(&sample());
    let broad = lib.open_view(&spec(SortColumn::Title, false, "a"));
    assert_eq!(lib.refine(&broad, "").rows, broad.rows);
}

#[test]
fn window_clamps_instead_of_panicking() {
    let lib = library_from(&sample());
    let view = lib.open_view(&spec(SortColumn::Title, false, ""));
    assert_eq!(view.window(0, 2).len(), 2);
    assert_eq!(view.window(3, 100).len(), 2);
    assert_eq!(view.window(500, 64).len(), 0);
    assert_eq!(view.window(0, 0).len(), 0);
    assert_eq!(view.window(usize::MAX, 64).len(), 0);
}

#[test]
fn ids_in_range_works_in_either_direction_and_clamps() {
    let lib = library_from(&sample());
    let view = lib.open_view(&spec(SortColumn::Title, false, ""));
    let forward = lib.ids_in_range(&view, 1, 3);
    let backward = lib.ids_in_range(&view, 3, 1);
    assert_eq!(forward, backward);
    assert_eq!(forward.len(), 3);
    assert_eq!(lib.ids_in_range(&view, 0, 999).len(), 5);
}

#[test]
fn a_playlist_view_holds_only_its_own_rows() {
    let mut lib = library_from(&sample());
    let pl = add_playlist(&mut lib, "Set", &[4, 0, 2]);
    let view = lib.open_view(&ViewSpec {
        source: TrackSource::Playlist(pl),
        sort: SortColumn::Title,
        descending: false,
        query: String::new(),
        filter: Default::default(),
    });
    let titles: Vec<&str> = view.rows.iter().map(|&r| lib.title.get(r as usize)).collect();
    assert_eq!(titles, ["Cherry (Extended Mix)", "Ébano", "Zebra"]);
}

#[test]
fn searching_within_a_playlist_stays_within_it() {
    let mut lib = library_from(&sample());
    let pl = add_playlist(&mut lib, "Set", &[0, 1]);
    let view = lib.open_view(&ViewSpec {
        source: TrackSource::Playlist(pl),
        sort: SortColumn::Title,
        descending: false,
        query: "artbat".to_owned(),
        filter: Default::default(),
    });
    // Row 3 ("Banana" / "artbat") also matches, but is not in this playlist.
    assert_eq!(view.len(), 1);
}

#[test]
fn an_unknown_playlist_index_yields_an_empty_view_rather_than_panicking() {
    let lib = library_from(&sample());
    let view = lib.open_view(&ViewSpec {
        source: TrackSource::Playlist(999),
        sort: SortColumn::Title,
        descending: false,
        query: String::new(),
        filter: Default::default(),
    });
    assert!(view.is_empty());
}

#[test]
fn an_empty_library_sorts_and_searches_without_panicking() {
    let lib = library_from(&[]);
    let view = lib.open_view(&spec(SortColumn::Title, false, ""));
    assert!(view.is_empty());
    assert!(lib.open_view(&spec(SortColumn::Bpm, true, "anything")).is_empty());
    assert!(lib.ids_in_range(&view, 0, 10).is_empty());
    assert_eq!(view.window(0, 64).len(), 0);
}

#[test]
fn every_sort_column_produces_a_full_permutation() {
    let lib = library_from(&sample());
    for column in SortColumn::ALL {
        for descending in [false, true] {
            let view = lib.open_view(&spec(column, descending, ""));
            let mut rows = view.rows.clone();
            rows.sort_unstable();
            rows.dedup();
            assert_eq!(rows.len(), 5, "{column:?} desc={descending} dropped or duplicated rows");
        }
    }
}

#[test]
fn hot_cue_letters_follow_rekordbox_s_kind_numbering() {
    use rbl_index::Cue;
    // 1,2,3 then 5 — kind 4 is unused, which is why D is 5. Counted across all
    // 1,040,598 cues in the reference library.
    let letter = |kind: u8| Cue { kind, ..Cue::default() }.hot_letter();
    assert_eq!(letter(0), None, "kind 0 is a memory cue");
    assert_eq!(letter(1), Some('A'));
    assert_eq!(letter(2), Some('B'));
    assert_eq!(letter(3), Some('C'));
    assert_eq!(letter(4), None, "kind 4 is not used");
    assert_eq!(letter(5), Some('D'));
    assert_eq!(letter(6), Some('E'));
    assert_eq!(letter(9), Some('H'));
    // rekordbox 7 has sixteen hot cues, not the eight recorded before.
    assert_eq!(letter(10), Some('I'));
    assert_eq!(letter(17), Some('P'));
    assert_eq!(letter(18), None, "past the sixteenth");
    assert_eq!(letter(255), None);
}

#[test]
fn a_letter_round_trips_through_the_kind_it_is_stored_as() {
    use rbl_index::Cue;
    for letter in 'A'..='P' {
        let kind = Cue::kind_of_letter(letter).expect("a slot rekordbox has");
        assert_ne!(kind, 4, "kind 4 is unused");
        assert_eq!(Cue { kind, ..Cue::default() }.hot_letter(), Some(letter));
    }
    assert_eq!(Cue::kind_of_letter('a'), Some(1), "case does not matter");
    assert_eq!(Cue::kind_of_letter('Q'), None, "rekordbox 7 stops at P");
    assert_eq!(Cue::kind_of_letter('1'), None);
    assert_eq!(Cue::kind_of_letter('é'), None);
}

#[test]
fn a_memory_cue_is_distinguishable_from_a_hot_one() {
    use rbl_index::Cue;
    assert!(Cue { kind: 0, ..Cue::default() }.is_memory());
    assert!(!Cue { kind: 1, ..Cue::default() }.is_memory());
}

#[test]
fn a_playlist_keeps_its_own_order_when_sorting_is_off() {
    // `TrackNo` means "the order this view produced", not a column to rank by.
    // Ranking by it puts a playlist into collection order, so turning sorting
    // off would silently rearrange somebody's set — a one-way door.
    let mut library = library_from(&sample());
    // Deliberately not ascending row order: that is the whole point.
    let members = vec![4_u32, 1, 3, 0];
    add_playlist(&mut library, "Set", &members);

    let natural = ViewSpec {
        source: TrackSource::Playlist(0),
        sort: SortColumn::TrackNo,
        descending: false,
        query: String::new(),
        filter: Default::default(),
    };
    assert_eq!(library.open_view(&natural).rows, members, "the membership order, untouched");

    let backwards = ViewSpec { descending: true, ..natural.clone() };
    assert_eq!(library.open_view(&backwards).rows, vec![0_u32, 3, 1, 4]);

    // And sorting by something real still sorts it.
    let by_title = ViewSpec { sort: SortColumn::Title, ..natural };
    assert_ne!(library.open_view(&by_title).rows, members);
}

#[test]
fn the_collection_in_its_own_order_is_the_row_order() {
    let library = library_from(&sample());
    let rows = library.open_view(&spec(SortColumn::TrackNo, false, "")).rows;
    assert_eq!(rows, vec![0_u32, 1, 2, 3, 4]);
}

/// Rows in view order, read through `value`.
fn ordered<T>(lib: &rbl_index::Library, column: SortColumn, descending: bool, value: impl Fn(usize) -> T) -> Vec<T> {
    lib.open_view(&spec(column, descending, "")).rows.iter().map(|&row| value(row as usize)).collect()
}

#[test]
fn numeric_detail_columns_sort_by_number_with_blanks_first() {
    // rekordbox 7.2.11's comparators for these subtract the two numbers
    // [OBS: `ListViewSorter::compareFileSize` and its neighbours].
    let values = [10_u16, 9, 100, 0];
    let tracks: Vec<TestTrack> = values.iter().enumerate().map(|(index, &value)| TestTrack {
        id: index as u64 + 1,
        title: "t",
        file_size: u64::from(value) * 1_000_000_000,
        year: value,
        sample_rate: u32::from(value),
        bitrate: u32::from(value),
        disc_no: value,
        track_number: u32::from(value),
        bit_depth: value,
        ..TestTrack::default()
    }).collect();
    let lib = library_from(&tracks);
    let checks: [(SortColumn, &dyn Fn(usize) -> u64); 7] = [
        (SortColumn::Size, &|row| lib.file_size[row] / 1_000_000_000),
        (SortColumn::Year, &|row| u64::from(lib.year[row])),
        (SortColumn::SampleRate, &|row| u64::from(lib.sample_rate[row])),
        (SortColumn::Bitrate, &|row| u64::from(lib.bitrate[row])),
        (SortColumn::DiscNo, &|row| u64::from(lib.disc_no[row])),
        (SortColumn::TrackNumber, &|row| u64::from(lib.track_number[row])),
        (SortColumn::BitDepth, &|row| u64::from(lib.bit_depth[row])),
    ];
    for (column, value) in checks {
        assert_eq!(ordered(&lib, column, false, value), [0, 9, 10, 100], "{column:?}");
        assert_eq!(ordered(&lib, column, true, value), [100, 10, 9, 0], "{column:?} descending");
    }
}

#[test]
fn the_tag_track_number_is_not_the_views_own_order() {
    let tracks: Vec<TestTrack> = [3_u32, 1, 2].iter().enumerate()
        .map(|(index, &track_number)| TestTrack { id: index as u64 + 1, title: "t", track_number, ..TestTrack::default() })
        .collect();
    let lib = library_from(&tracks);
    assert_eq!(lib.open_view(&spec(SortColumn::TrackNo, false, "")).rows, [0, 1, 2]);
    assert_eq!(lib.open_view(&spec(SortColumn::TrackNumber, false, "")).rows, [1, 2, 0]);
}

#[test]
fn colour_sorts_in_palette_order_not_by_name() {
    // `compareColor` subtracts `ColorID`s: no colour, then pink (1) to purple (8).
    let tracks: Vec<TestTrack> = [8_u8, 0, 2, 1].iter().enumerate()
        .map(|(index, &color)| TestTrack { id: index as u64 + 1, title: "t", color, ..TestTrack::default() })
        .collect();
    let lib = library_from(&tracks);
    assert_eq!(ordered(&lib, SortColumn::Color, false, |row| lib.color[row]), [0, 1, 2, 8]);
}

#[test]
fn file_type_sorts_by_rekordbox_s_code_not_its_name() {
    // `compareFileType` subtracts the type codes: MP3 1, M4A 4, FLAC 5, WAV 11, AIFF 12.
    let tracks: Vec<TestTrack> = [12_u8, 1, 11, 5, 4].iter().enumerate()
        .map(|(index, &file_type)| TestTrack { id: index as u64 + 1, title: "t", file_type, ..TestTrack::default() })
        .collect();
    let lib = library_from(&tracks);
    assert_eq!(ordered(&lib, SortColumn::FileType, false, |row| lib.file_type[row]), [1, 4, 5, 11, 12]);
}

#[test]
fn publish_track_information_puts_ticked_tracks_first() {
    // `comparePublic` returns `b` when `a` is off and `b - 1` when it is on.
    let tracks: Vec<TestTrack> = [false, true, false, true].iter().enumerate()
        .map(|(index, &publish)| TestTrack { id: index as u64 + 1, title: "t", publish, ..TestTrack::default() })
        .collect();
    let lib = library_from(&tracks);
    assert_eq!(lib.open_view(&spec(SortColumn::PublishTrackInfo, false, "")).rows, [1, 3, 0, 2]);
    assert_eq!(lib.open_view(&spec(SortColumn::PublishTrackInfo, true, "")).rows, [2, 0, 3, 1]);
}

#[test]
fn detail_text_columns_fold_case_and_accents_with_blanks_first() {
    let words = ["Zebra", "", "apple", "Ébano"];
    let tracks: Vec<TestTrack> = words.iter().enumerate().map(|(index, &word)| TestTrack {
        id: index as u64 + 1,
        title: "t",
        composer: word,
        album_artist: word,
        remixer: word,
        original_artist: word,
        mix_name: word,
        lyricist: word,
        message: word,
        ..TestTrack::default()
    }).collect();
    let lib = library_from(&tracks);
    for column in [
        SortColumn::Composer, SortColumn::AlbumArtist, SortColumn::Remixer, SortColumn::OriginalArtist,
        SortColumn::MixName, SortColumn::Lyricist, SortColumn::Message,
    ] {
        assert_eq!(ordered(&lib, column, false, |row| words[row]), ["", "apple", "Ébano", "Zebra"], "{column:?}");
    }
}

#[test]
fn location_keeps_a_folders_tracks_together() {
    // The general fold drops `/`, which would put `AB/a.mp3` between two
    // tracks of folder `A`.
    let paths = ["/m/AB/a.mp3", "/m/A/z.mp3", "/m/a/b.mp3"];
    let tracks: Vec<TestTrack> = paths.iter().enumerate()
        .map(|(index, &path)| TestTrack { id: index as u64 + 1, title: "t", path, ..TestTrack::default() })
        .collect();
    let lib = library_from(&tracks);
    assert_eq!(ordered(&lib, SortColumn::Location, false, |row| paths[row]), ["/m/a/b.mp3", "/m/A/z.mp3", "/m/AB/a.mp3"]);
    assert_eq!(ordered(&lib, SortColumn::FileName, false, |row| lib.file_name.get(row).to_owned()), ["a.mp3", "b.mp3", "z.mp3"]);
}

#[test]
fn date_created_sorts_as_the_date_reads() {
    let dates = ["2024-11-02", "", "2023-01-30", "2024-02-15"];
    let tracks: Vec<TestTrack> = dates.iter().enumerate()
        .map(|(index, &date_created)| TestTrack { id: index as u64 + 1, title: "t", date_created, ..TestTrack::default() })
        .collect();
    let lib = library_from(&tracks);
    assert_eq!(ordered(&lib, SortColumn::DateCreated, false, |row| dates[row]), ["", "2023-01-30", "2024-02-15", "2024-11-02"]);
}

fn playlist_spec(source: TrackSource, query: &str) -> ViewSpec {
    ViewSpec { source, sort: SortColumn::TrackNo, descending: false, query: query.to_owned(), filter: Default::default() }
}

/// rekordbox's status bar tallies an open playlist by adding each row's
/// stored length and size; a row with neither still counts as a track
/// (`browse::ListViewer::updateStatusBarWithListTrackNum`, rekordbox 7.2.19).
#[test]
fn a_playlist_totals_every_row_including_ones_with_no_length_or_size() {
    let tracks = vec![
        TestTrack { id: 1, title: "A", length_sec: 330, file_size: 12_000_000, ..TestTrack::default() },
        // Never analysed, no duration or size read: still one of the tracks.
        TestTrack { id: 2, title: "B", length_sec: 0, file_size: 0, ..TestTrack::default() },
        TestTrack { id: 3, title: "C", length_sec: 3600, file_size: 150_000_000, ..TestTrack::default() },
    ];
    let mut lib = library_from(&tracks);
    // The same track twice is two entries in rekordbox, and both count.
    let pl = add_playlist(&mut lib, "Set", &[0, 1, 2, 0]);
    let view = lib.open_view(&playlist_spec(TrackSource::Playlist(pl), ""));
    assert_eq!(view.totals(), Some(ListTotals { tracks: 4, seconds: 330 + 3600 + 330, bytes: 174_000_000 }));
}

#[test]
fn an_empty_playlist_totals_zero_tracks() {
    let mut lib = library_from(&sample());
    let pl = add_playlist(&mut lib, "Empty", &[]);
    let view = lib.open_view(&playlist_spec(TrackSource::Playlist(pl), ""));
    assert_eq!(view.totals(), Some(ListTotals::default()));
}

/// The tally is the playlist's: rekordbox takes it when the playlist is
/// picked, and a search does not retake it.
#[test]
fn searching_a_playlist_keeps_the_whole_playlists_totals() {
    let mut lib = library_from(&sample());
    let pl = add_playlist(&mut lib, "Set", &[0, 1, 3]);
    let whole = lib.open_view(&playlist_spec(TrackSource::Playlist(pl), "")).totals();
    let searched = lib.open_view(&playlist_spec(TrackSource::Playlist(pl), "artbat"));
    assert_eq!(searched.len(), 2);
    assert_eq!(searched.totals(), whole);
    assert_eq!(lib.refine(&searched, "zebra").totals(), whole);
    assert_eq!(whole.map(|t| (t.tracks, t.seconds)), Some((3, 201 + 202 + 204)));
}

#[test]
fn an_intelligent_playlist_totals_the_tracks_its_rule_admits() {
    let mut lib = library_from(&sample());
    let rule = r#"<NODE Id="1" LogicalOperator="1" AutomaticUpdate="0"><CONDITION PropertyName="artist" Operator="1" ValueUnit="" ValueLeft="ARTBAT" ValueRight=""/></NODE>"#;
    let index = add_smart_playlist(&mut lib, "Artbat", rule);
    let view = lib.open_view(&playlist_spec(TrackSource::SmartPlaylist(index), ""));
    assert_eq!(view.len(), 2);
    assert_eq!(view.totals().map(|t| (t.tracks, t.seconds)), Some((2, 201 + 204)));
}

/// The status bar's time for the tracks picked in a list: their stored
/// lengths, whichever list they were picked in.
#[test]
fn a_selections_time_is_its_tracks_stored_lengths() {
    let lib = library_from(&[
        TestTrack { id: 10, title: "A", length_sec: 330, ..TestTrack::default() },
        TestTrack { id: 20, title: "B", length_sec: 0, ..TestTrack::default() },
        TestTrack { id: 30, title: "C", length_sec: 3600, ..TestTrack::default() },
    ]);
    let ids = |ids: &[&str]| ids.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();
    assert_eq!(lib.seconds_of(&ids(&["30", "10"])), 3930);
    // A track with no length adds nothing; nor does an id the library does
    // not hold, such as a loose file's.
    assert_eq!(lib.seconds_of(&ids(&["10", "20", "99", "file:/loose/one.mp3"])), 330);
    assert_eq!(lib.seconds_of(&[]), 0);
}

/// rekordbox clears the bar for the collection and for a history rather
/// than tallying them.
#[test]
fn the_collection_and_a_history_have_no_totals() {
    let mut lib = library_from(&sample());
    let history = add_history(&mut lib, "2026-10-16", &[0, 1]);
    assert_eq!(lib.open_view(&playlist_spec(TrackSource::Collection, "")).totals(), None);
    assert_eq!(lib.open_view(&playlist_spec(TrackSource::History(history), "")).totals(), None);
}
