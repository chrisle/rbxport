//! Static-reference save vectors: the payload is opaque and must survive
//! beat-number-only changes, but cannot survive timing/tempo changes.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use rbl_anlz::{parse, Beat};
use rbl_anlz::write::AnlzBuilder;
use rbl_core::FourCc;
fn fixture() -> (rbl_anlz::Anlz, Vec<Beat>) {
    let beats = vec![Beat {beat_number:1,tempo_x100:12000,time_ms:0},Beat {beat_number:2,tempo_x100:12000,time_ms:500}];
    let mut header = vec![0;44];
    for (at,value) in [(4,0x0100_0002_u32),(12,(1<<16)|0x2ee0),(16,0),(20,(2<<16)|0x2ee0),(24,500),(28,2),(32,24503)] { header[at..at+4].copy_from_slice(&value.to_be_bytes()); }
    let mut builder=AnlzBuilder::new();
    builder.raw(FourCc::new(b"PQT2"),header,vec![0x12,0x34,0x56,0x78]);
    (parse(&builder.finish()).unwrap(),beats)
}
#[test]
fn renumbering_preserves_payload_and_updates_checksum() {
    let (file,old)=fixture(); let mut new=old.clone(); new[0].beat_number=4;new[1].beat_number=1;
    let saved=parse(&file.with_extended_grid_edit(&old,&new,0).unwrap()).unwrap();
    let section=saved.section(b"PQT2").unwrap();
    assert_eq!(section.payload,[0x12,0x34,0x56,0x78]);
    assert_eq!(&section.header[32..36],24505_u32.to_be_bytes());
    assert_eq!(&section.header[12..16],((4_u32<<16)|0x2ee0).to_be_bytes());
}
#[test]
fn retiming_or_an_invalid_old_checksum_clears_payload() {
    let (file,old)=fixture();let mut new=old.clone();new[1].time_ms+=1;
    let saved=parse(&file.with_extended_grid_edit(&old,&new,0).unwrap()).unwrap();
    assert_eq!(saved.section(b"PQT2").unwrap().payload, [] as [u8; 0]);
    let mut bad=file.clone();bad.sections[0].header[32]=1;
    let saved=parse(&bad.with_extended_grid_edit(&old,&old,0).unwrap()).unwrap();
    assert_eq!(saved.section(b"PQT2").unwrap().payload, [] as [u8; 0]);
}

/// First-bar metadata (header[36..44], meaning [UNKNOWN]) is synthetic here:
/// the test only proves the bytes are carried, not what they mean.
const FIRST_BAR: [u8; 8] = [0xA1, 0xB2, 0xC3, 0xD4, 0x05, 0x06, 0x07, 0x08];
fn with_first_bar() -> (rbl_anlz::Anlz, Vec<Beat>) {
    let (mut file, beats) = fixture();
    file.sections[0].header[36..44].copy_from_slice(&FIRST_BAR);
    (file, beats)
}
#[test]
fn first_bar_metadata_survives_renumbering_and_payload_clearing() {
    let (file, old) = with_first_bar();
    let mut renumbered = old.clone(); renumbered[0].beat_number = 4; renumbered[1].beat_number = 1;
    let saved = parse(&file.with_extended_grid_edit(&old, &renumbered, 0).unwrap()).unwrap();
    assert_eq!(&saved.section(b"PQT2").unwrap().header[36..44], FIRST_BAR);
    let mut retimed = old.clone(); retimed[1].time_ms += 1;
    let saved = parse(&file.with_extended_grid_edit(&old, &retimed, 0).unwrap()).unwrap();
    let section = saved.section(b"PQT2").unwrap();
    assert!(section.payload.is_empty());
    assert_eq!(&section.header[36..44], FIRST_BAR);
}
#[test]
fn first_bar_metadata_survives_clearing_the_extended_grid() {
    let (file, _) = with_first_bar();
    let cleared = parse(&file.with_extended_grid_cleared().unwrap()).unwrap();
    let section = cleared.section(b"PQT2").unwrap();
    assert!(section.payload.is_empty());
    assert_eq!(&section.header[36..44], FIRST_BAR);
    assert!(section.header[8..36].iter().all(|&b| b == 0), "no grid copy remains");
    assert_eq!(&section.header[4..8], 0x0100_0002_u32.to_be_bytes());
    // An empty section with metadata is already emptied: nothing to rewrite.
    assert!(cleared.with_extended_grid_cleared().is_none());
}
#[test]
fn a_short_pqt2_header_has_no_metadata_to_carry() {
    let mut builder = AnlzBuilder::new();
    builder.raw(FourCc::new(b"PQT2"), vec![0; 32], vec![1, 2]);
    let file = parse(&builder.finish()).unwrap();
    let cleared = parse(&file.with_extended_grid_cleared().unwrap()).unwrap();
    assert_eq!(cleared.section(b"PQT2").unwrap().header, rbl_anlz::write::extended_grid_empty_section().header);
}
