//! The analysis blobs against the bytes rekordbox 7.2.11 sent a CDJ-3000 for
//! the same track (`fixtures/`: the track's `PQTZ`, `PWAV`, `PWV2`, `PWV3`,
//! `PWV4` and `PQT2` sections, and the captured replies).
#![allow(
    clippy::pedantic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic
)]

use rbl_anlz::Anlz;
use rbl_index::Cue;
use rbl_anlz::cues::HotCueColourType;
use rbl_link::blobs::{self, Analysis, ExtendedCue};

const DAT: &[u8] = include_bytes!("fixtures/ANLZ0001.DAT");
const EXT: &[u8] = include_bytes!("fixtures/ANLZ0001.EXT");

fn analysis() -> (Anlz, Anlz) {
    (rbl_anlz::parse(DAT).unwrap(), rbl_anlz::parse(EXT).unwrap())
}

#[test]
fn the_beat_grid_matches_the_capture() {
    let (dat, ext) = analysis();
    let a = Analysis {
        dat: Some(&dat),
        ext: Some(&ext),
        two_ex: None,
    };
    assert_eq!(
        a.beat_grid().unwrap(),
        include_bytes!("fixtures/captured-beat-grid.bin")
    );
}

#[test]
fn the_waveform_preview_matches_the_capture() {
    let (dat, ext) = analysis();
    let a = Analysis {
        dat: Some(&dat),
        ext: Some(&ext),
        two_ex: None,
    };
    assert_eq!(
        a.waveform_preview().unwrap(),
        include_bytes!("fixtures/captured-waveform-preview.bin")
    );
}

#[test]
fn the_waveform_detail_matches_the_capture() {
    let (dat, ext) = analysis();
    let a = Analysis {
        dat: Some(&dat),
        ext: Some(&ext),
        two_ex: None,
    };
    assert_eq!(
        a.waveform_detail().unwrap(),
        include_bytes!("fixtures/captured-waveform-detail.bin")
    );
}

#[test]
fn analysis_tags_match_the_capture_including_the_padding() {
    let (dat, ext) = analysis();
    let a = Analysis {
        dat: Some(&dat),
        ext: Some(&ext),
        two_ex: None,
    };
    // PWV4 is a multiple of four already; PQT2 is 810 bytes and goes out as 812.
    assert_eq!(
        a.tag(b"PWV4", b"EXT").unwrap(),
        include_bytes!("fixtures/captured-tag-PWV4.bin")
    );
    assert_eq!(
        a.tag(b"PQT2", b"EXT").unwrap(),
        include_bytes!("fixtures/captured-tag-PQT2.bin")
    );
    assert!(a.tag(b"PWV6", b"2EX").is_none(), "no .2EX here");
    assert!(
        a.tag(b"PSSI", b"EXT").is_none(),
        "not in the trimmed fixture"
    );
}

#[test]
fn the_vbr_compatibility_placeholder_keeps_its_existing_bytes() {
    // Check the fallback directly. The old normalized capture lacks its
    // original final sample-count word.
    assert_eq!(blobs::vbr_compatibility_blob(), vec![0; 1604]);
}

#[test]
fn the_extended_cue_list_matches_the_capture() {
    // The track's cues as `djmdCue` holds them: hot cues A–D and four
    // memory cues at the same places (rekordbox's auto cues). The capture's
    // hot cues are all colour 21, green.
    let cue = |slot: u8, ms: u32| ExtendedCue {
        position_ms: ms,
        out_ms: 0,
        hot_slot: slot,
        comment: "CUE(Auto)".into(),
        colour: if slot == 0 { 0 } else { 21 },
        memory_colour: None,
    };
    // Memory cues in rekordbox's table order, which the reply keeps.
    let cues = vec![
        cue(0, 2004),
        cue(0, 467),
        cue(0, 23521),
        cue(0, 201803),
        cue(1, 467),
        cue(2, 83),
        cue(3, 23521),
        cue(4, 201803),
    ];
    let (blob, count) = blobs::extended_cues_blob(&cues, HotCueColourType::Colorful);
    assert_eq!(count, 8);
    assert_eq!(blob, include_bytes!("fixtures/captured-extended-cues.bin"));
}

#[test]
fn an_index_cue_becomes_an_extended_cue_by_its_hot_letter() {
    let hot_d = Cue {
        id: 1,
        position_ms: 100,
        out_ms: 0,
        kind: 5,
        colour: 0,        memory_colour: None,
    };
    assert_eq!(ExtendedCue::from(&hot_d).hot_slot, 4, "kind 5 is D");
    let memory = Cue {
        id: 2,
        position_ms: 200,
        out_ms: 900,
        kind: 0,
        colour: 0,        memory_colour: None,
    };
    let e = ExtendedCue::from(&memory);
    assert_eq!((e.hot_slot, e.out_ms), (0, 900));
    // A loop is marked 02 and carries its end.
    let (blob, _) = blobs::extended_cues_blob(&[e], HotCueColourType::Colorful);
    assert_eq!(blob[6], 2);
    assert_eq!(&blob[16..20], &900_u32.to_le_bytes());
}

/// #617: a memory cue's colour goes over LINK one row up from its `Color`
/// at 0x3a, as rekordbox 7.2.19's `GetUsbCueExtSharedContent` @0x1018c9c98
/// writes it; none, and every hot cue, is 0 there.
#[test]
fn a_memory_cues_colour_is_sent_one_row_up() {
    let memory = |colour: Option<u8>| Cue {
        id: 2,
        position_ms: 200,
        out_ms: 0,
        kind: 0,
        colour: 0,
        memory_colour: colour,
    };
    for (colour, row) in [(Some(0), 1), (Some(1), 2), (Some(7), 8), (None, 0)] {
        let (blob, _) = blobs::extended_cues_blob(&[ExtendedCue::from(&memory(colour))], HotCueColourType::Colorful);
        assert_eq!(blob[0x3a], row, "Color {colour:?}");
    }
    let hot = Cue { kind: 1, colour: 42, memory_colour: Some(3), ..memory(None) };
    let (blob, _) = blobs::extended_cues_blob(&[ExtendedCue::from(&hot)], HotCueColourType::Colorful);
    assert_eq!(blob[0x3a], 0, "a hot cue's colour is its code, after the comment");
}

#[test]
fn the_waveform_preview_sends_pwv2_as_height_alone() {
    // PWV2 written by this app before issue #278 carried whiteness and
    // zero columns; a Nexus player discards the whole preview reply when a
    // PWV2 byte is above 15 and reads a zero column as unfinished. The PWAV
    // columns keep their whiteness byte; a zero height rises to rekordbox's 2.
    let blob = blobs::waveform_preview_blob(&[0xa3, 0x20], &[0x48, 0xef, 0x00, 0x0f]);
    assert_eq!(&blob[..4], &[0x03, 0x05, 0x02, 0x01]);
    assert_eq!(&blob[4..8], &[8, 15, 1, 15]);
}

/// The four colour bytes of the only entry in a reply: code, then RGB,
/// after the comment and the word that follows it.
fn colour_of(blob: &[u8]) -> &[u8] {
    let comment = usize::from(u16::from_le_bytes([blob[0x48], blob[0x49]]));
    &blob[0x4e + comment..0x52 + comment]
}

#[test]
fn a_hot_cue_carries_its_own_colour() {
    // Issue 275: every hot cue was sent as green whatever its colour.
    let hot = |kind: u8, colour: u8| {
        ExtendedCue::from(&Cue {
            id: 1,
            position_ms: 100,
            out_ms: 0,
            kind,
            colour,
            memory_colour: None,
        })
    };
    for (kind, colour, expected) in [
        (1, 42, [42, 0xff, 0x00, 0x00]),
        (2, 9, [9, 0x00, 0xe0, 0xff]),
        (3, 30, [30, 0xe6, 0xff, 0x00]),
        (5, 56, [56, 0xb3, 0x00, 0xff]),
    ] {
        let (blob, _) = blobs::extended_cues_blob(&[hot(kind, colour)], HotCueColourType::Colorful);
        assert_eq!(colour_of(&blob), expected, "kind {kind}, colour {colour}");
    }
    // Without a colour, the code is 0 and the RGB the slot's default, as
    // the USB export writes it: A is palette entry 43.
    let (blob, _) = blobs::extended_cues_blob(&[hot(1, 0)], HotCueColourType::Colorful);
    assert_eq!(colour_of(&blob), [0, 0xff, 0x00, 0x17]);
    // A code past the 65-entry palette is sent the same way.
    let (blob, _) = blobs::extended_cues_blob(&[hot(1, 65)], HotCueColourType::Colorful);
    assert_eq!(colour_of(&blob), [0, 0xff, 0x00, 0x17]);
}

/// rekordbox 7.3's `ReceiveGetHotCueEvent`: an uncoloured hot cue follows
/// HOT CUE color, a coloured one and a hot loop do not. The track is a
/// player's report of green A-C, light blue G and red H.
#[test]
fn uncoloured_hot_cues_follow_the_hot_cue_color_in_link() {
    let colour = |kind: u8, colour: u8, out_ms: u32, kind_of: HotCueColourType| {
        let cue = ExtendedCue::from(&Cue { id: 1, position_ms: 100, out_ms, kind, colour, memory_colour: None });
        let (blob, _) = blobs::extended_cues_blob(&[cue], kind_of);
        <[u8; 4]>::try_from(colour_of(&blob)).unwrap()
    };
    for kind in [1, 2, 3, 5, 9] {
        assert_eq!(colour(kind, 0, 0, HotCueColourType::Cdj), [0, 0x00, 0xff, 0x00], "kind {kind}");
    }
    for mode in [HotCueColourType::Cdj, HotCueColourType::Cold1, HotCueColourType::Cold2, HotCueColourType::Colorful] {
        assert_eq!(colour(8, 9, 0, mode), [9, 0x00, 0xe0, 0xff]);
        assert_eq!(colour(9, 42, 0, mode), [42, 0xff, 0x00, 0x00]);
        assert_eq!(colour(2, 0, 200, mode), [0, 255, 140, 0]);
    }
    // B: COLD1's index 18 and COLD2's 11, as each looks when set by hand.
    for (mode, index) in [(HotCueColourType::Cold1, 18), (HotCueColourType::Cold2, 11)] {
        assert_eq!(colour(2, 0, 0, mode)[1..], colour(2, index, 0, mode)[1..]);
    }
}

#[test]
fn every_hot_slot_gets_its_full_colour_default_in_link() {
    let colours=[[255,0,23],[0,196,255],[51,255,0],[77,0,255],
        [0,255,48],[255,94,0],[0,0,255],[255,232,0]];
    for slot in 1_u8..=8 {
        let kind=if slot<=3 {slot} else {slot+1};
        for (colour,rgb) in [(0,colours[usize::from(slot-1)%8]),(42,[255,0,0])] {
            let cue=ExtendedCue::from(&Cue{id:1,position_ms:100,out_ms:0,kind,colour,memory_colour:None});
            let (blob,count)=blobs::extended_cues_blob(&[cue], HotCueColourType::Colorful);
            assert_eq!(count,1);
            assert_eq!(colour_of(&blob),[colour,rgb[0],rgb[1],rgb[2]],"slot {slot}, colour {colour}");
        }
    }
}

#[test]
fn uncoloured_hot_loops_get_the_loop_default_in_link() {
    for slot in 1_u8..=8 {
        let kind=if slot<=3 {slot} else {slot+1};
        for (colour,rgb) in [(0,[255,140,0]),(42,[255,0,0])] {
            let cue=ExtendedCue::from(&Cue{id:1,position_ms:1000,out_ms:2000,kind,colour,memory_colour:None});
            let (blob,count)=blobs::extended_cues_blob(&[cue], HotCueColourType::Colorful);assert_eq!(count,1);
            assert_eq!(colour_of(&blob),[colour,rgb[0],rgb[1],rgb[2]],"slot {slot}, colour {colour}");
            assert_eq!(blob[4],slot);assert_eq!(blob[6],2);
            assert_eq!(&blob[0x0c..0x10],1000_u32.to_le_bytes());
            assert_eq!(&blob[0x10..0x14],2000_u32.to_le_bytes());
        }
    }
    // Invalid LINK palette codes retain the existing normalization to zero,
    // then follow the appropriate point or loop default for hot slot E.
    for (out_ms,rgb) in [(0,[0,255,48]),(2000,[255,140,0])] {
        let cue=ExtendedCue::from(&Cue{id:1,position_ms:1000,out_ms,kind:6,colour:65,memory_colour:None});
        let (blob,_)=blobs::extended_cues_blob(&[cue], HotCueColourType::Colorful);
        assert_eq!(colour_of(&blob),[0,rgb[0],rgb[1],rgb[2]]);
        assert_eq!(blob[6],if out_ms>1000 {2} else {1});
    }
    for out_ms in [0,1000] {
        let cue=ExtendedCue::from(&Cue{id:1,position_ms:1000,out_ms,kind:6,colour:0,memory_colour:None});
        let (blob,_)=blobs::extended_cues_blob(&[cue], HotCueColourType::Colorful);
        assert_eq!(colour_of(&blob),[0,0,255,48]);assert_eq!(blob[6],1);
        assert_eq!(&blob[0x10..0x14],u32::MAX.to_le_bytes());
    }
    let memory=ExtendedCue{position_ms:1000,out_ms:2000,hot_slot:0,comment:String::new(),colour:0,memory_colour:Some(5)};
    let (blob,_)=blobs::extended_cues_blob(&[memory], HotCueColourType::Colorful);
    assert_eq!(blob[4],0);assert_eq!(blob[6],2);assert_eq!(blob[0x3a],6);
    assert_eq!(colour_of(&blob),[0,0,0,0]);
}

#[test]
fn a_memory_cue_carries_no_colour() {
    let memory = ExtendedCue::from(&Cue {
        id: 2,
        position_ms: 200,
        out_ms: 0,
        kind: 0,
        colour: 42,
        memory_colour: None,
    });
    let (blob, _) = blobs::extended_cues_blob(&[memory], HotCueColourType::Colorful);
    assert_eq!(colour_of(&blob), [0; 4]);
}
