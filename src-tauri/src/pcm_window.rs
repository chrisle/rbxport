//! Decimate stereo audio for the detail view without buffering the entire window.

const BLOCK: usize = 4096;

/// A short read signals EOF, as in `rbl_deck::decode::Streamer::fill`.
/// The caller supplies at least one frame and 1..=7500 columns.
pub(crate) fn peaks<E>(
    frames: usize,
    columns: usize,
    mut fill: impl FnMut(&mut [f32]) -> Result<usize, E>,
) -> Result<Vec<u8>, E> {
    let mut pcm = vec![0.0_f32; frames.min(BLOCK) * 2];
    let mut base = 0;
    let mut limit = 0;
    let mut eof = false;
    let mut out = Vec::with_capacity(columns * 8);
    // Use wide intermediates because the window length comes from IPC.
    let edge = |i: usize| (i as u128 * frames as u128 / columns as u128) as usize;
    for column in 0..columns {
        let mut start = edge(column);
        let end = edge(column + 1).max(start + 1);
        let mut left = (f32::INFINITY, f32::NEG_INFINITY);
        let mut right = (f32::INFINITY, f32::NEG_INFINITY);
        // Adjacent columns can share a frame when zoomed in. Keep the last
        // block until a column actually needs the next one.
        while start < end {
            if start >= limit {
                if eof {
                    break;
                }
                base = start;
                let wanted = BLOCK.min(frames - base);
                let read = fill(&mut pcm[..wanted * 2])?;
                limit = base + read;
                eof = read < wanted;
                if read == 0 {
                    break;
                }
            }
            let stop = end.min(limit);
            for pair in pcm[(start - base) * 2..(stop - base) * 2].chunks_exact(2) {
                left.0 = left.0.min(pair[0]);
                left.1 = left.1.max(pair[0]);
                right.0 = right.0.min(pair[1]);
                right.1 = right.1.max(pair[1]);
            }
            start = stop;
        }
        if !left.0.is_finite() {
            left = (0.0, 0.0);
        }
        if !right.0.is_finite() {
            right = (0.0, 0.0);
        }
        for sample in [left.0, left.1, right.0, right.1] {
            #[allow(
                clippy::cast_possible_truncation,
                reason = "clamped to [-1.0, 1.0] * i16::MAX, so it always fits"
            )]
            let pcm16 = (sample.clamp(-1.0, 1.0) * 32767.0) as i16;
            out.extend_from_slice(&pcm16.to_le_bytes());
        }
    }
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn samples(bytes: &[u8]) -> Vec<i16> {
        bytes
            .chunks_exact(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]))
            .collect()
    }

    #[test]
    fn peaks_span_blocks_and_pad_after_eof() {
        let mut calls = 0;
        let out = peaks(BLOCK * 6, 3, |pcm| {
            assert_eq!(pcm.len(), BLOCK * 2);
            calls += 1;
            match calls {
                1 => {
                    pcm[0] = -1.0;
                    pcm[1] = 0.5;
                    Ok(BLOCK)
                }
                2 => {
                    pcm[0] = 1.0;
                    pcm[1] = -0.5;
                    Ok(1)
                }
                _ => Err("read after EOF"),
            }
        })
        .unwrap();
        assert_eq!(
            samples(&out),
            [-32767, 32767, -16383, 16383, 0, 0, 0, 0, 0, 0, 0, 0]
        );
    }

    #[test]
    fn zoom_reuses_frames() {
        let out = peaks(2, 4, |pcm| {
            pcm.copy_from_slice(&[1.0, 0.0, 0.0, -1.0]);
            Ok::<_, ()>(2)
        })
        .unwrap();
        assert_eq!(
            samples(&out),
            [32767, 32767, 0, 0, 32767, 32767, 0, 0, 0, 0, -32767, -32767, 0, 0, -32767, -32767]
        );
    }
}
