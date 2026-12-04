//! Measures the silence the audio callback produced because decoded audio was
//! not ready, for steady playback and for seeks, separately (issue #760).
//!
//! Generates a disposable sine WAV in the temp directory; reads nothing else.
//! Pulls a `NullSink` in real time, so it exercises the decode thread, ring and
//! callback — NOT a physical audio device or driver, and nothing is audible.
//!
//! `cargo run --release -p rbl-deck --example gapcheck -- [steady_seconds] [seeks]`
#![allow(clippy::pedantic, clippy::print_stdout, clippy::unwrap_used, clippy::expect_used)]

use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

const RATE: u32 = 44_100;
const BUFFER: usize = 512;

fn write_sine(path: &std::path::Path, seconds: u32) {
    let frames = RATE * seconds;
    let mut data = Vec::with_capacity(frames as usize * 4);
    for i in 0..frames {
        let s = ((i as f32 * 440.0 * std::f32::consts::TAU / RATE as f32).sin() * 12_000.0) as i16;
        data.extend_from_slice(&s.to_le_bytes());
        data.extend_from_slice(&s.to_le_bytes());
    }
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&2_u16.to_le_bytes());
    wav.extend_from_slice(&RATE.to_le_bytes());
    wav.extend_from_slice(&(RATE * 4).to_le_bytes());
    wav.extend_from_slice(&4_u16.to_le_bytes());
    wav.extend_from_slice(&16_u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
    wav.extend_from_slice(&data);
    std::fs::write(path, wav).unwrap();
}

fn main() {
    let steady: u64 = std::env::args().nth(1).and_then(|a| a.parse().ok()).unwrap_or(20);
    let seeks: u64 = std::env::args().nth(2).and_then(|a| a.parse().ok()).unwrap_or(40);
    let dir = std::env::temp_dir().join(format!("rbx-gapcheck-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("sine.wav");
    write_sine(&path, 120);

    let (tx, rx) = mpsc::channel();
    let events: rbl_deck::EventSink = Arc::new(move |e| { let _ = tx.send(e); });
    let (sink_tx, sink_rx) = mpsc::channel();
    let engine = rbl_deck::Engine::with_sink(
        move |render| {
            let sink = Arc::new(rbl_deck::NullSink::new(RATE, render));
            let _ = sink_tx.send(Arc::clone(&sink));
            Ok(sink as Arc<dyn rbl_deck::Sink>)
        },
        &events,
    )
    .expect("engine");
    let sink = sink_rx.recv().expect("sink");
    engine.master().set_gain(1.0);
    engine.load(rbl_deck::Deck::A, &path);
    let Ok(rbl_deck::DeckEvent::Loaded { .. }) = rx.recv_timeout(Duration::from_secs(20)) else {
        println!("did not load");
        return;
    };
    let deck = rbl_deck::Deck::A;
    let period = Duration::from_secs_f64(BUFFER as f64 / f64::from(RATE));
    let pull_for = |dur: Duration| {
        let start = Instant::now();
        while start.elapsed() < dur {
            let next = Instant::now() + period;
            let _ = sink.pull(BUFFER);
            let left = next.saturating_duration_since(Instant::now());
            if !left.is_zero() { std::thread::sleep(left); }
        }
    };

    engine.play(deck);
    pull_for(Duration::from_millis(300));
    let base = engine.deck_gaps(deck);
    pull_for(Duration::from_secs(steady));
    let after = engine.deck_gaps(deck);
    println!("STEADY {steady}s: starved {} frames in {} callbacks (seek gaps {})",
        after.starved_frames - base.starved_frames,
        after.starved_callbacks - base.starved_callbacks,
        after.seek_gap_frames - base.seek_gap_frames);

    // Each seek: the silence between its new generation landing and its first
    // audio, from the callback's own counters (frames, so exact).
    let before = engine.deck_gaps(deck);
    for i in 0..seeks {
        let at = 10_000.0 + (i as f64 * 1_700.0) % 90_000.0;
        pull_for(Duration::from_millis(150));
        engine.seek_ms(deck, at);
        // A device's next callback lands anywhere in its period after the
        // seek, not at the instant of it. Spread that over the seeks so the
        // decode thread has had between 0 and one period to answer.
        std::thread::sleep(period.mul_f64((i % 10) as f64 / 10.0));
        pull_for(Duration::from_millis(400));
    }
    let end = engine.deck_gaps(deck);
    let gap = end.seek_gap_frames - before.seek_gap_frames;
    println!("SEEKS {seeks}: seek gap {gap} frames ({:.1} ms per seek) in {} callbacks; steady starved during seeks {}",
        gap as f64 * 1000.0 / f64::from(RATE) / seeks.max(1) as f64,
        end.seek_gap_callbacks - before.seek_gap_callbacks,
        end.starved_frames - before.starved_frames);
    engine.pause(deck);
    let _ = std::fs::remove_dir_all(&dir);
}
