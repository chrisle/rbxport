//! Stock track-load cue records for the supported legacy read request.

use crate::{Argument, Message, catalog::LegacyTrackCue as Cue, kind};

pub(crate) fn reply(request: &Message, mut cues: Vec<Cue>) -> Message {
    cues.retain(|cue| cue.kind <= 4);
    // The stock builder keeps memory records before hot records. The existing
    // catalog order is preserved for equal kinds.
    cues.sort_by_key(|cue| ((1..=3).contains(&cue.kind), cue.kind));
    let mut records = Vec::new();
    let mut sidecars = Vec::new();
    let mut hot = 0_u32;
    let mut memory = 0_u32;
    for cue in cues {
        let is_hot = (1..=3).contains(&cue.kind);
        if is_hot {
            if hot == 3 {
                continue;
            }
            hot += 1;
        } else {
            if memory == 10 {
                continue;
            }
            memory += 1;
        }
        let out_ms = cue.out_ms.filter(|&end| end > 0);
        let active_loop = cue.kind == 4 && out_ms.is_some();
        let slot = if active_loop { 0 } else { u32::from(cue.kind) };
        let flags =
            0x100 | slot << 16 | u32::from(out_ms.is_some()) | if active_loop { 0x200 } else { 0 };
        let frame = |ms| u32::try_from(u64::from(ms) * 3 / 20).unwrap_or(0);
        for word in [
            flags,
            0,
            0,
            frame(cue.in_ms),
            out_ms.map_or(0, |end| frame(end).saturating_sub(1)),
            cue.mpeg_words[0],
            cue.mpeg_words[1],
            cue.mpeg_words[2],
            cue.mpeg_words[3],
        ] {
            records.extend_from_slice(&word.to_le_bytes());
        }
        sidecars.extend_from_slice(&cue.in_ms.to_le_bytes());
        sidecars.extend_from_slice(&out_ms.unwrap_or(cue.in_ms).to_le_bytes());
    }
    Message::new(
        request.transaction,
        kind::HOT_CUE_BANK_REPLY,
        vec![
            Argument::Number(u32::from(request.kind)),
            Argument::Number(u32::from(hot + memory == 0)),
            Argument::Number(36 * (hot + memory)),
            Argument::Blob(records),
            Argument::Number(36),
            Argument::Number(hot),
            Argument::Number(memory),
            Argument::Number(8 * (hot + memory)),
            Argument::Blob(sidecars),
            Argument::Number(0),
            Argument::Blob(Vec::new()),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::{Argument, Cue, Message, reply};

    #[test]
    fn stock_payload_orders_memory_and_corrects_loop_and_point_frames() {
        let cue = |kind, in_ms, out_ms, mpeg_words| Cue {
            kind,
            in_ms,
            out_ms,
            mpeg_words,
        };
        let request = Message::new(42, 0x2104, Vec::new());
        let response = reply(
            &request,
            vec![
                cue(1, 3_000, Some(4_000), [1, 2, 3, 4]),
                cue(4, 2_000, Some(2_500), [5, 6, 7, 8]),
                cue(0, 5_000, None, [0; 4]),
                cue(5, 1_000, None, [9; 4]),
            ],
        );
        let records = [
            0x100_u32, 0, 0, 750, 0, 0, 0, 0, 0, 0x301, 0, 0, 300, 374, 5, 6, 7, 8, 0x10101, 0, 0,
            450, 599, 1, 2, 3, 4,
        ];
        let sidecars = [5_000_u32, 5_000, 2_000, 2_500, 3_000, 4_000];
        let expected = Message::new(
            42,
            0x4702,
            vec![
                Argument::Number(0x2104),
                Argument::Number(0),
                Argument::Number(108),
                Argument::Blob(records.into_iter().flat_map(u32::to_le_bytes).collect()),
                Argument::Number(36),
                Argument::Number(1),
                Argument::Number(2),
                Argument::Number(24),
                Argument::Blob(sidecars.into_iter().flat_map(u32::to_le_bytes).collect()),
                Argument::Number(0),
                Argument::Blob(Vec::new()),
            ],
        );
        assert_eq!(response.encode(), expected.encode());
    }

    #[test]
    fn stock_legacy_reply_bounds_both_wire_groups() {
        let request = Message::new(6, 0x2104, Vec::new());
        let non_hot = (0..12).map(|in_ms| Cue {
            kind: 0,
            in_ms,
            out_ms: None,
            mpeg_words: [0; 4],
        });
        let hot = (1..=3).map(|kind| Cue {
            kind,
            in_ms: u32::from(kind),
            out_ms: None,
            mpeg_words: [0; 4],
        });
        let response = reply(&request, hot.chain(non_hot).collect());
        assert_eq!(response.arguments[2], Argument::Number(468));
        assert_eq!(response.arguments[5], Argument::Number(3));
        assert_eq!(response.arguments[6], Argument::Number(10));
        assert_eq!(response.arguments[7], Argument::Number(104));
    }

    #[test]
    fn kind_four_without_a_loop_keeps_its_slot_and_memory_count() {
        let request = Message::new(7, 0x2104, Vec::new());
        let response = reply(
            &request,
            vec![Cue {
                kind: 4,
                in_ms: 120,
                out_ms: None,
                mpeg_words: [0; 4],
            }],
        );
        let Argument::Blob(records) = &response.arguments[3] else {
            panic!("expected cue records");
        };
        assert_eq!(&records[..4], &0x0004_0100_u32.to_le_bytes());
        assert_eq!(response.arguments[5], Argument::Number(0));
        assert_eq!(response.arguments[6], Argument::Number(1));
    }

    #[test]
    fn stock_empty_cue_list_uses_status_one() {
        let request = Message::new(5, 0x2104, Vec::new());
        let response = reply(&request, Vec::new());
        assert_eq!(response.arguments[1], Argument::Number(1));
        assert_eq!(response.arguments[3], Argument::Blob(Vec::new()));
        assert_eq!(response.arguments[8], Argument::Blob(Vec::new()));
    }
}
