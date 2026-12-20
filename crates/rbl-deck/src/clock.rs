//! What the interface reads to know where a deck is.
//!
//! The audio callback is the only writer of `position`, and it writes it once
//! per callback rather than per frame. Everything else here is written by the
//! control side and read by both. Atomics rather than a lock: the callback is
//! realtime and must never wait for a reader.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};

/// Control-side seek identity, independent of internal audio generations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SeekRequest {
    serial: u64,
    load: u64,
}

impl SeekRequest {
    pub(crate) fn load(self) -> u64 { self.load }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PlaybackStart {
    Unloaded,
    Resume,
    Restart(SeekRequest),
}

/// One deck's shared state.
#[derive(Debug, Default)]
pub struct DeckClock {
    /// Frames of output produced since the track was loaded, at the device
    /// rate — the position of the playhead.
    position: AtomicU64,
    pre_roll: AtomicU64,
    /// The track's length in device-rate frames, or 0 when it is not known.
    total: AtomicU64,
    /// Bumped on every load and every seek. Blocks in the ring carry the
    /// generation they were decoded under, so the callback can drop the ones
    /// that belong to where the playhead used to be.
    generation: AtomicU32,
    /// The device rate, which is the rate everything downstream of the
    /// resampler is in.
    sample_rate: AtomicU32,
    transport: AtomicU64,
    scrubbing: AtomicBool,
    loaded: AtomicBool,
    /// The newest load the control side asked for. A decoder that finishes an
    /// older request discards it instead of installing the wrong track.
    requested_load: AtomicU64,
    /// The request that is actually installed, or 0 while empty/loading.
    load_id: AtomicU64,
    /// Serializes publishing a result with invalidating it. The audio thread
    /// never takes this; it is only shared by the caller and decode worker.
    load_gate: std::sync::Mutex<()>,
    seek_serial: AtomicU64,
    seek_pending: AtomicBool,
    /// The decode thread has pushed the last block it will push. The callback
    /// stops the deck when it has drained what is left.
    end_of_stream: AtomicBool,
    /// How fast the deck is playing, as a multiple of the file's own speed,
    /// in an `f32`'s bits. Read by the interface for the tempo readout, and by
    /// anything extrapolating the playhead between ticks.
    tempo: AtomicU32,
    master_tempo: AtomicBool,
    /// The key shift in semitones, as an `i8` widened: 0 is the track's own
    /// key. Read by the interface for its key readout.
    key_shift: AtomicI32,
    /// Output frames still to pass before a started deck makes a sound.
    ///
    /// Quantized play on a synced deck: the deck is playing as far as the
    /// transport is concerned, but the callback lets this many frames go by
    /// in silence first, so the first sound lands on the master's beat. Set
    /// with the start, counted down by the callback, and cleared by a pause,
    /// a seek or a load.
    start_in: AtomicU64,
    /// The loop's in and out points in device-rate frames, and whether the
    /// deck is inside it. A range of `0..0` is no loop. The decode thread
    /// reads these on every block and jumps back at the out point; the
    /// callback never looks at them.
    loop_in: AtomicU64,
    loop_out: AtomicU64,
    looping: AtomicBool,
    /// Saved memory loop to catch at its next in point, separate from the
    /// current loop so a hot cue or manual loop keeps playing.
    active_in: AtomicU64,
    active_out: AtomicU64,
    active_enabled: AtomicBool,
    active_fired: AtomicBool,
    auto_looping: AtomicBool,
    /// Output frames the callback had to leave silent (or fade down) in
    /// mid-playback because the decoder had not delivered; see `DeckGaps`.
    starved_frames: AtomicU64,
    /// Callbacks that contained at least one such frame.
    starved_callbacks: AtomicU64,
    /// The same, for the stretch between a seek landing and its first audio.
    seek_gap_frames: AtomicU64,
    seek_gap_callbacks: AtomicU64,
}

/// Silence the callback produced because audio was not ready, counted apart
/// for steady playback and for the moments after a seek. Diagnostic only: it
/// is written by the audio callback with relaxed atomics and changes nothing
/// it renders.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DeckGaps {
    /// Frames left silent while playing steadily and not seeking: a decode or
    /// I/O stall, or a ring the decoder failed to keep full.
    pub starved_frames: u64,
    /// Callbacks that contained such a gap.
    pub starved_callbacks: u64,
    /// Frames left silent between a seek's new generation being adopted and
    /// its first audio arriving, i.e. the decoder's seek-to-audio latency.
    pub seek_gap_frames: u64,
    /// Callbacks that contained such a gap.
    pub seek_gap_callbacks: u64,
}

/// A deck's state at one instant, for the tick the interface extrapolates from.
#[derive(Debug, Clone, Copy, PartialEq)]
#[allow(clippy::struct_excessive_bools, reason = "a snapshot of the deck's flags, read together")]
pub struct DeckSnapshot {
    pub position_frames: u64,
    /// Track-rate frames of silence remaining before time zero.
    pub pre_roll_frames: u64,
    pub total_frames: u64,
    pub generation: u32,
    pub sample_rate: u32,
    pub playing: bool,
    pub loaded: bool,
    /// Which load request is installed, or 0 while empty/loading.
    pub load_id: u64,
    /// A multiple of the file's own speed: 1.0 is the track as recorded.
    pub tempo: f32,
    /// Whether the pitch is held while the speed changes.
    pub master_tempo: bool,
    /// Semitones the key is shifted by; 0 is the track's own.
    pub key_shift: i8,
    /// Output frames until a started deck sounds; 0 once it is under way.
    pub start_in_frames: u64,
    /// The loop's in and out points, device-rate frames; `0..0` for none.
    pub loop_in_frames: u64,
    pub loop_out_frames: u64,
    /// Whether the deck is inside the loop: RELOOP on, EXIT off.
    pub looping: bool,
    /// Stopped because it played to the end of the track, not paused.
    pub played_out: bool,
}

impl DeckClock {
    /// Adds one callback's gap frames. Callback side; relaxed and lock-free.
    pub fn add_gaps(&self, starved: u64, seek_gap: u64) {
        if starved > 0 {
            self.starved_frames.fetch_add(starved, Ordering::Relaxed);
            self.starved_callbacks.fetch_add(1, Ordering::Relaxed);
        }
        if seek_gap > 0 {
            self.seek_gap_frames.fetch_add(seek_gap, Ordering::Relaxed);
            self.seek_gap_callbacks.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn gaps(&self) -> DeckGaps {
        DeckGaps {
            starved_frames: self.starved_frames.load(Ordering::Relaxed),
            starved_callbacks: self.starved_callbacks.load(Ordering::Relaxed),
            seek_gap_frames: self.seek_gap_frames.load(Ordering::Relaxed),
            seek_gap_callbacks: self.seek_gap_callbacks.load(Ordering::Relaxed),
        }
    }

    pub fn snapshot(&self) -> DeckSnapshot {
        DeckSnapshot {
            position_frames: self.position.load(Ordering::Relaxed),
            pre_roll_frames: self.pre_roll(),
            total_frames: self.total.load(Ordering::Relaxed),
            generation: self.generation.load(Ordering::Relaxed),
            sample_rate: self.sample_rate.load(Ordering::Relaxed),
            playing: self.playing(),
            loaded: self.loaded.load(Ordering::Relaxed),
            load_id: self.load_id(),
            tempo: self.tempo(),
            master_tempo: self.master_tempo(),
            key_shift: self.key_shift(),
            start_in_frames: self.start_in.load(Ordering::Relaxed),
            loop_in_frames: self.loop_in.load(Ordering::Relaxed),
            loop_out_frames: self.loop_out.load(Ordering::Relaxed),
            looping: self.looping.load(Ordering::Relaxed)
                && (!self.auto_looping.load(Ordering::Relaxed)
                    || self.position() >= self.loop_in.load(Ordering::Relaxed)),
            played_out: self.played_out(),
        }
    }

    /// The loop, when there is one: `(in, out)` with in before out.
    pub fn loop_range(&self) -> Option<(u64, u64)> {
        let (from, to) = (self.loop_in.load(Ordering::Relaxed), self.loop_out.load(Ordering::Relaxed));
        (to > from).then_some((from, to))
    }

    /// Sets the loop; `None` clears it and leaves the loop off.
    pub fn set_loop(&self, range: Option<(u64, u64)>) {
        self.auto_looping.store(false, Ordering::Relaxed);
        let (from, to) = range.filter(|(from, to)| to > from).unwrap_or((0, 0));
        // Out first: a reader between the two stores sees either the old
        // range or `from..old_out`, never a range that ends before it starts
        // when the new one lies past the old.
        self.loop_out.store(to, Ordering::Relaxed);
        self.loop_in.store(from, Ordering::Relaxed);
        if range.is_none() {
            self.looping.store(false, Ordering::Relaxed);
        }
    }

    pub fn looping(&self) -> bool {
        self.looping.load(Ordering::Relaxed)
    }

    pub fn set_looping(&self, on: bool) {
        self.looping.store(on && self.loop_range().is_some(), Ordering::Relaxed);
        if !on {
            self.auto_looping.store(false, Ordering::Relaxed);
        }
    }

    /// Replace the saved candidate. Clearing its mark or disabling playback
    /// exits only a loop this candidate started, never a manual or hot loop.
    pub fn set_active_candidate(&self, range: Option<(u64, u64)>) -> bool {
        let current = self.active_enabled.load(Ordering::Relaxed).then(|| {
            (self.active_in.load(Ordering::Relaxed), self.active_out.load(Ordering::Relaxed))
        });
        if current == range { return false; }
        self.active_enabled.store(false, Ordering::Relaxed);
        if self.auto_looping.load(Ordering::Relaxed) {
            self.set_looping(false);
        }
        let (from, to) = range.filter(|(from, to)| to > from).unwrap_or((0, 0));
        self.active_out.store(to, Ordering::Relaxed);
        self.active_in.store(from, Ordering::Relaxed);
        self.active_fired.store(false, Ordering::Relaxed);
        self.active_enabled.store(to > from, Ordering::Relaxed);
        true
    }

    pub fn active_candidate(&self) -> Option<(u64, u64)> {
        if !self.active_enabled.load(Ordering::Relaxed) || self.active_fired.load(Ordering::Relaxed) {
            return None;
        }
        let (from, to) = (self.active_in.load(Ordering::Relaxed), self.active_out.load(Ordering::Relaxed));
        (to > from).then_some((from, to))
    }

    /// The decoder reached IN. It may have read ahead of the sound; the
    /// snapshot waits for the audible head before displaying the active flag.
    pub fn engage_active_candidate(&self, from: u64, to: u64) {
        if self.looping() || self.active_candidate() != Some((from, to)) { return; }
        self.set_loop(Some((from, to)));
        self.auto_looping.store(true, Ordering::Relaxed);
        self.active_fired.store(true, Ordering::Relaxed);
        self.set_looping(true);
    }

    /// A deliberate seek back before IN gives the saved loop a new crossing.
    pub fn rearm_active_before(&self, frame: u64) {
        if frame < self.active_in.load(Ordering::Relaxed) {
            self.active_fired.store(false, Ordering::Relaxed);
        }
    }

    /// Frames of silence the callback has still to let pass before the deck
    /// sounds.
    pub fn start_in(&self) -> u64 {
        self.start_in.load(Ordering::Relaxed)
    }

    pub fn set_start_in(&self, frames: u64) {
        self.start_in.store(frames, Ordering::Relaxed);
    }

    /// Lets up to `frames` of the wait pass; returns how many did.
    pub fn pass_start(&self, frames: u64) -> u64 {
        let waiting = self.start_in.load(Ordering::Relaxed);
        let passed = waiting.min(frames);
        if passed > 0 {
            // A control request may have cleared or replaced this wait.
            let _ = self.start_in.compare_exchange(waiting, waiting - passed, Ordering::Relaxed, Ordering::Relaxed);
        }
        passed
    }

    /// A tempo of zero means nothing has set one; a fresh clock plays a track
    /// at its own speed.
    pub fn tempo(&self) -> f32 {
        let stored = f32::from_bits(self.tempo.load(Ordering::Relaxed));
        if stored > 0.0 && stored.is_finite() { stored } else { 1.0 }
    }

    pub fn set_tempo(&self, tempo: f32) {
        self.tempo.store(tempo.to_bits(), Ordering::Relaxed);
    }

    pub fn master_tempo(&self) -> bool {
        self.master_tempo.load(Ordering::Relaxed)
    }

    pub fn set_master_tempo(&self, on: bool) {
        self.master_tempo.store(on, Ordering::Relaxed);
    }

    pub fn key_shift(&self) -> i8 {
        i8::try_from(self.key_shift.load(Ordering::Relaxed)).unwrap_or(0)
    }

    pub fn set_key_shift(&self, semitones: i8) {
        self.key_shift.store(i32::from(semitones), Ordering::Relaxed);
    }

    pub fn pre_roll(&self) -> u64 {
        self.pre_roll.load(Ordering::Relaxed)
    }

    pub fn set_pre_roll(&self, frames: u64) {
        self.pre_roll.store(frames, Ordering::Relaxed);
    }

    pub fn pass_pre_roll(&self, frames: u64) {
        #[allow(deprecated)] // `try_update` requires Rust 1.95; the workspace MSRV is 1.89.
        let _ = self
            .pre_roll
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
                Some(left.saturating_sub(frames))
            });
    }

    pub fn position(&self) -> u64 {
        self.position.load(Ordering::Relaxed)
    }

    /// Written by the audio callback, once per callback.
    pub fn set_position(&self, frames: u64) {
        self.position.store(frames, Ordering::Relaxed);
    }

    pub fn total(&self) -> u64 {
        self.total.load(Ordering::Relaxed)
    }

    pub fn set_total(&self, frames: u64) {
        self.total.store(frames, Ordering::Relaxed);
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate.load(Ordering::Relaxed)
    }

    pub fn set_sample_rate(&self, rate: u32) {
        self.sample_rate.store(rate, Ordering::Relaxed);
    }

    pub(crate) fn transport(&self) -> u64 {
        self.transport.load(Ordering::Acquire)
    }

    pub fn playing(&self) -> bool {
        self.transport() & 1 != 0
    }

    #[allow(deprecated, reason = "fetch_update supports the workspace Rust 1.89 minimum")]
    pub fn set_playing(&self, playing: bool) {
        // The low bits hold playing and played-out. Advance the revision
        // even for consecutive Play commands so an old callback cannot stop one.
        let _ = self.transport.fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
            let flags = if playing { 1 } else { state & 2 };
            Some((state & !3).wrapping_add(4) | flags)
        });
    }

    /// Stop only the transport observed by the callback before rendering.
    pub(crate) fn play_out(&self, observed: u64) {
        let _ = self.transport.compare_exchange(
            observed, (observed & !3) | 2, Ordering::AcqRel, Ordering::Acquire,
        );
    }

    pub fn played_out(&self) -> bool {
        self.transport() & 2 != 0
    }

    /// Whether a drag is running.
    ///
    /// Separate from `playing`, because a scrub makes a sound whether or not
    /// the deck was playing and must not be mistaken for the transport having
    /// been started: the callback mixes it, the device stays awake for it, and
    /// letting go puts the transport back exactly as it was.
    pub fn scrubbing(&self) -> bool {
        self.scrubbing.load(Ordering::Relaxed)
    }

    pub fn set_scrubbing(&self, scrubbing: bool) {
        self.scrubbing.store(scrubbing, Ordering::Relaxed);
    }

    /// Whether the callback should be pulling audio from this deck at all.
    pub fn sounding(&self) -> bool {
        self.playing() || self.scrubbing()
    }

    pub fn loaded(&self) -> bool {
        self.loaded.load(Ordering::Relaxed)
    }

    pub fn set_loaded(&self, loaded: bool) {
        self.loaded.store(loaded, Ordering::Relaxed);
    }

    pub fn requested_load(&self) -> u64 {
        self.requested_load.load(Ordering::Acquire)
    }

    /// Makes `request` the only load whose result may be installed.
    pub fn request_load(&self, request: u64) {
        let _gate = self.load_gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.seek_serial.fetch_add(1, Ordering::AcqRel);
        self.seek_pending.store(false, Ordering::Release);
        self.requested_load.store(request, Ordering::Release);
        self.load_id.store(0, Ordering::Release);
        self.loaded.store(false, Ordering::Release);
        self.set_playing(false);
    }

    pub fn load_id(&self) -> u64 {
        self.load_id.load(Ordering::Acquire)
    }

    pub fn set_load_id(&self, request: u64) {
        self.load_id.store(request, Ordering::Release);
    }

    /// Publishes a decoder only if nothing newer was requested. Holding the
    /// same gate as `request_load` closes the last-instruction race between
    /// checking an id and marking its audio loaded.
    pub fn install_load(&self, request: u64) -> bool {
        let _gate = self.load_gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.requested_load.load(Ordering::Acquire) != request {
            return false;
        }
        self.load_id.store(request, Ordering::Release);
        self.loaded.store(true, Ordering::Release);
        true
    }

    /// An open failure belongs to the current selection only while its request
    /// still does. A newer selection must not receive the older error.
    pub fn finish_load_error(&self, request: u64) -> bool {
        let _gate = self.load_gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.requested_load.load(Ordering::Acquire) != request {
            return false;
        }
        self.load_id.store(0, Ordering::Release);
        self.loaded.store(false, Ordering::Release);
        true
    }

    /// Publish a new explicit target while excluding a decoder completion.
    /// This gate is never taken by the realtime callback or held over I/O.
    pub(crate) fn request_seek(&self, frame: u64, pre_roll: u64) -> Option<SeekRequest> {
        let _gate = self.load_gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let load = self.current_load()?;
        self.set_start_in(0);
        Some(self.publish_seek(load, frame, pre_roll))
    }

    /// Starts the current load, rewinding a finished track only while its
    /// EOF state still belongs to the current target. An explicit seek in
    /// progress keeps its target, and a later seek can clear this start wait.
    pub(crate) fn start_playback(&self, wait: u64) -> PlaybackStart {
        let _gate = self.load_gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(load) = self.current_load() else { return PlaybackStart::Unloaded };
        let start = if !self.seek_pending.load(Ordering::Acquire)
            && self.end_of_stream()
            && self.position() >= self.total()
        {
            PlaybackStart::Restart(self.publish_seek(load, 0, 0))
        } else {
            PlaybackStart::Resume
        };
        self.set_start_in(wait);
        self.set_playing(true);
        start
    }

    fn current_load(&self) -> Option<u64> {
        let load = self.load_id();
        (self.loaded() && load != 0 && self.requested_load() == load).then_some(load)
    }

    /// Caller holds `load_gate` and has verified the loaded identity.
    fn publish_seek(&self, load: u64, frame: u64, pre_roll: u64) -> SeekRequest {
        let serial = self.seek_serial.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        self.seek_pending.store(true, Ordering::Release);
        self.set_pre_roll(pre_roll);
        self.rearm_active_before(frame);
        self.set_position(frame);
        self.set_end_of_stream(false);
        self.bump_generation();
        SeekRequest { serial, load }
    }

    fn seek_matches(&self, request: SeekRequest) -> bool {
        self.loaded() && self.load_id() == request.load && self.requested_load() == request.load
            && self.seek_serial.load(Ordering::Acquire) == request.serial
    }

    pub(crate) fn seek_current(&self, request: SeekRequest) -> bool { self.seek_matches(request) }

    pub(crate) fn audio_current(&self, request: SeekRequest) -> bool {
        !self.seek_pending.load(Ordering::Acquire) && self.seek_matches(request)
    }

    /// Internal restarts may use the current source, but never outrank an
    /// explicit target that is still waiting for its command to complete.
    pub(crate) fn current_seek(&self) -> Option<SeekRequest> {
        let _gate = self.load_gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let request = SeekRequest { serial: self.seek_serial.load(Ordering::Acquire), load: self.load_id() };
        self.audio_current(request).then_some(request)
    }

    pub(crate) fn complete_seek(&self, request: SeekRequest, publish: impl FnOnce()) -> bool {
        let _gate = self.load_gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !self.seek_matches(request) { return false; }
        publish();
        self.seek_pending.store(false, Ordering::Release);
        true
    }

    pub(crate) fn with_current_audio(&self, request: SeekRequest, publish: impl FnOnce()) -> bool {
        let _gate = self.load_gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !self.audio_current(request) { return false; }
        publish();
        true
    }

    pub fn end_of_stream(&self) -> bool {
        self.end_of_stream.load(Ordering::Acquire)
    }

    #[allow(deprecated, reason = "fetch_update supports the workspace Rust 1.89 minimum")]
    pub fn set_end_of_stream(&self, ended: bool) {
        // More to come again — a seek, a load, a loop — so the deck is no
        // longer stopped at the end.
        if !ended {
            let _ = self.transport.fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                Some((state & !2).wrapping_add(4))
            });
        }
        self.end_of_stream.store(ended, Ordering::Release);
    }

    pub fn generation(&self) -> u32 {
        self.generation.load(Ordering::Acquire)
    }

    /// Release ordering, and always before the first block of the new
    /// generation is pushed: the callback must never see a block from a
    /// generation the counter has not reached.
    pub fn bump_generation(&self) -> u32 {
        self.generation.fetch_add(1, Ordering::AcqRel).wrapping_add(1)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic, reason = "a missing test request is a fixture failure")]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_clock_is_at_the_start_and_stopped() {
        let clock = DeckClock::default();
        let snapshot = clock.snapshot();
        assert_eq!(snapshot.position_frames, 0);
        assert!(!snapshot.playing);
        assert!(!snapshot.loaded);
    }

    #[test]
    fn the_generation_moves_forward_on_every_bump() {
        let clock = DeckClock::default();
        assert_eq!(clock.bump_generation(), 1);
        assert_eq!(clock.bump_generation(), 2);
        assert_eq!(clock.generation(), 2);
    }

    fn finished_deck() -> DeckClock {
        let clock = DeckClock::default();
        clock.request_load(1);
        clock.set_total(4_096);
        clock.set_position(4_096);
        assert!(clock.install_load(1));
        clock.set_end_of_stream(true);
        clock.play_out(clock.transport());
        clock
    }

    #[test]
    fn an_older_end_callback_cannot_stop_a_restart() {
        let clock = finished_deck();
        clock.set_playing(true);
        let observed = clock.transport();
        assert!(matches!(clock.start_playback(0), PlaybackStart::Restart(_)));
        clock.play_out(observed);
        assert!(clock.playing());
        assert!(!clock.played_out());
    }

    #[test]
    fn play_at_the_end_keeps_the_target_of_a_pending_explicit_seek() {
        let clock = finished_deck();
        let seek = clock.request_seek(2_048, 0).unwrap();
        let generation = clock.generation();

        assert_eq!(clock.start_playback(512), PlaybackStart::Resume);
        assert!(clock.playing());
        assert_eq!(clock.position(), 2_048);
        assert_eq!(clock.generation(), generation);
        assert_eq!(clock.start_in(), 512);
        assert!(clock.complete_seek(seek, || {}));
    }

    #[test]
    fn an_explicit_seek_supersedes_a_delayed_restart_and_clears_its_wait() {
        let clock = finished_deck();
        let PlaybackStart::Restart(restart) = clock.start_playback(512) else {
            panic!("play at EOF did not request a restart");
        };
        assert_eq!(clock.position(), 0);
        assert_eq!(clock.start_in(), 512);

        let seek = clock.request_seek(2_048, 0).unwrap();
        assert!(!clock.complete_seek(restart, || {}));
        assert!(clock.complete_seek(seek, || {}));
        assert_eq!(clock.position(), 2_048);
        assert_eq!(clock.start_in(), 0);
        assert!(clock.playing());
    }

    #[test]
    fn a_pending_replacement_load_cannot_restart_the_finished_track() {
        let clock = finished_deck();
        clock.request_load(2);
        let generation = clock.generation();

        assert_eq!(clock.start_playback(512), PlaybackStart::Unloaded);
        assert!(!clock.playing());
        assert_eq!(clock.start_in(), 0);
        assert_eq!(clock.generation(), generation);
    }
}
