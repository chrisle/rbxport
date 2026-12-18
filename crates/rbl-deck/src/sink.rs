//! Where the mixed audio goes.
//!
//! Behind a trait so the engine can be tested without an audio device: the
//! null sink pulls the same callback the real one does, on the calling thread,
//! so a test can ask for exactly 512 frames and look at them.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use crate::health::{AudioHealth, HealthMeter, SignalProbe, SignalReport};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::{DeckError, Result};

/// Fills a stereo interleaved buffer. Called on the audio thread, so it obeys
/// the realtime rules: no allocation, no lock, no syscall, no panic.
pub type Render = Box<dyn FnMut(&mut [f32]) + Send>;

pub trait Sink: Send + Sync {
    fn health(&self) -> AudioHealth { AudioHealth::default() }
    /// The rate everything downstream of the resampler runs at.
    fn sample_rate(&self) -> u32;
    /// Starts rendering. Called when a deck starts playing.
    fn start(&self) -> Result<()>;
    /// Stops rendering once a deck's fade has had time to play out. A device
    /// keeps its stream running on silence (see `serve`); only the mixing
    /// stops.
    fn stop(&self) -> Result<()>;
    /// Whether the output has gone away under the stream: a device change,
    /// an unplugged or re-routed device. A stream in that state is bound to
    /// something that is no longer there and will not recover by itself, so
    /// the owner should drop it and open a new one. An underrun is not a
    /// loss. Sinks with no device behind them never are.
    fn lost(&self) -> bool { false }
}

/// Whether a stream error means the stream is dead, rather than glitched.
///
/// A Bluetooth route or rate change surfaces as one of these; an xrun is a
/// late buffer and the stream carries on.
pub fn is_loss(kind: &cpal::ErrorKind) -> bool {
    matches!(
        kind,
        cpal::ErrorKind::DeviceChanged | cpal::ErrorKind::DeviceNotAvailable | cpal::ErrorKind::StreamInvalidated
    )
}

/// How long the stream runs on after the last deck has stopped.
///
/// A stop is a fade, and a fade needs callbacks to happen in: pausing the
/// stream the instant the transport asks cuts the last two milliseconds off,
/// which is the click the fade exists to prevent. Sixty milliseconds is
/// several callbacks at any buffer size a device is likely to choose, and a
/// stream that lives that much longer costs nothing anyone can measure.
pub const LINGER: Duration = Duration::from_millis(60);

/// The same wait, in frames, for a sink that is pulled by hand.
pub const fn linger_frames(sample_rate: u32) -> usize {
    (sample_rate as usize * LINGER.as_millis() as usize) / 1000
}

/// What the thread that owns the cpal stream is asked to do.
enum Ask {
    Start,
    Stop,
    Quit,
}

/// The real device.
///
/// The stream lives on its own thread because `cpal::Stream` is not `Send` on
/// every platform — Core Audio's is not — and the engine has to be `Send` and
/// `Sync` to sit in Tauri's state. The thread owns it and takes instructions.
pub struct CpalSink {
    health: Arc<HealthMeter>,
    ask: Sender<Ask>,
    sample_rate: u32,
    running: AtomicBool,
    /// Set by the stream's error callback when the device is lost.
    lost: Arc<AtomicBool>,
}

impl CpalSink {
    /// Opens the default output device.
    pub fn open(render: Render) -> Result<Self> {
        Self::open_named(render, None)
    }

    /// Opens one output by id, or the default when `wanted` is `None`.
    ///
    /// By id rather than by position: a device list renumbers whenever
    /// something is plugged in, and a stored index would pick a different box
    /// after a reboot. An id that is no longer there falls back to the default
    /// rather than refusing to play — a missing interface should not be a
    /// silent app.
    pub fn open_named(render: Render, wanted: Option<String>) -> Result<Self> {
        Self::open_with(render, wanted, StreamWish::default())
    }

    /// The same, asking the device for a rate and a buffer size.
    ///
    /// Asked, not demanded: a device that does not offer the rate is opened
    /// at its default, and a buffer size outside what it supports is left to
    /// it, with a warning either way. The rate actually opened is what
    /// `sample_rate` reports and what the decks resample to.
    pub fn open_with(render: Render, wanted: Option<String>, wish: StreamWish) -> Result<Self> {
        let (ask_tx, ask_rx) = std::sync::mpsc::channel();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();

        let health = Arc::new(HealthMeter::default());
        let callback_health = Arc::clone(&health);
        let lost = Arc::new(AtomicBool::new(false));
        let callback_lost = Arc::clone(&lost);
        std::thread::Builder::new()
            .name("rbl-deck-device".to_owned())
            .spawn(move || {
                device_thread(render, wanted.as_deref(), wish, &ask_rx, &ready_tx, callback_health, callback_lost);
            })
            .map_err(DeckError::Io)?;

        // The rate decides what the decoders resample to, so opening is not
        // finished until the device has said what it is.
        let sample_rate = ready_rx
            .recv()
            .map_err(|_| DeckError::Device("the audio thread stopped while starting".to_owned()))??;

        Ok(Self { health, ask: ask_tx, sample_rate, running: AtomicBool::new(false), lost })
    }
}

impl Sink for CpalSink {
    fn health(&self) -> AudioHealth { self.health.snapshot(self.running.load(Ordering::Relaxed)) }
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn lost(&self) -> bool { self.lost.load(Ordering::Relaxed) }

    fn start(&self) -> Result<()> {
        if self.running.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        self.ask
            .send(Ask::Start)
            .map_err(|_| DeckError::Device("the audio thread has stopped".to_owned()))
    }

    fn stop(&self) -> Result<()> {
        if !self.running.swap(false, Ordering::SeqCst) {
            return Ok(());
        }
        self.ask
            .send(Ask::Stop)
            .map_err(|_| DeckError::Device("the audio thread has stopped".to_owned()))
    }
}

impl Drop for CpalSink {
    fn drop(&mut self) {
        let _ = self.ask.send(Ask::Quit);
    }
}

/// Owns the stream and does as it is told.
fn device_thread(
    render: Render,
    wanted: Option<&str>,
    wish: StreamWish,
    ask: &Receiver<Ask>,
    ready: &Sender<Result<u32>>,
    health: Arc<HealthMeter>,
    lost: Arc<AtomicBool>,
) {
    let probe = Arc::new(SignalProbe::default());
    let rendering = Arc::new(AtomicBool::new(false));
    let taps = Taps { health, probe: Arc::clone(&probe), rendering: Arc::clone(&rendering) };
    let built = build_stream(render, wanted, wish, taps, lost);
    let stream = match built {
        Ok((stream, rate)) => {
            if ready.send(Ok(rate)).is_err() {
                return;
            }
            stream
        }
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    serve(&stream, &rendering, ask, &probe);
    // Dropping the stream here, on the thread that built it.
    drop(stream);
}

/// What the callback shares with the rest of the sink.
struct Taps {
    health: Arc<HealthMeter>,
    probe: Arc<SignalProbe>,
    /// Whether the decks are rendered; silence is written while it is clear.
    rendering: Arc<AtomicBool>,
}

/// What the device thread needs of a stream: cpal's, or a test's.
///
/// There is deliberately no pause: see `serve`.
trait Transport {
    fn play(&self) -> std::result::Result<(), String>;
}

impl Transport for cpal::Stream {
    fn play(&self) -> std::result::Result<(), String> {
        StreamTrait::play(self).map_err(|e| e.to_string())
    }
}

/// Starts the stream, saying whether it did.
fn begin(stream: &impl Transport) -> bool {
    match stream.play() {
        Ok(()) => true,
        Err(e) => {
            tracing::error!(error = %e, "the audio device would not start");
            false
        }
    }
}

/// Runs the stream from the moment it is open until it is dropped, and turns
/// rendering on and off underneath it.
///
/// The stream is started at once and never paused: a stop only clears
/// `rendering`, after which the callback writes silence without rendering the
/// decks. A stream that would not start is tried again on the next start.
///
/// Never paused because a stream that stops lets the operating system stop
/// the device, and many USB DACs mute their outputs while their audio stream
/// is stopped and ramp back up when it returns: every Play or CUE then fades
/// in and loses its first transient (#1372). rekordbox keeps its output
/// running for as long as the device is open, closing it only on a device or
/// settings change, sleep or quit, and the same DAC does not mute behind it.
/// So the stream here stops only when the sink is dropped: on a device
/// change, a lost device or quit.
///
/// A stop is not taken at once: see `LINGER`. Until it is due, the thread
/// waits on the channel rather than on the clock, so a start that arrives in
/// the meantime simply cancels it.
fn serve(stream: &impl Transport, rendering: &AtomicBool, ask: &Receiver<Ask>, probe: &SignalProbe) {
    let mut playing = begin(stream);
    let mut due: Option<Instant> = None;
    loop {
        let next = match due {
            Some(at) => match ask.recv_timeout(at.saturating_duration_since(Instant::now())) {
                Ok(next) => next,
                Err(RecvTimeoutError::Timeout) => {
                    due = None;
                    rendering.store(false, Ordering::Release);
                    log_signal("audio output idle", probe.take());
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            },
            None => match ask.recv() {
                Ok(next) => next,
                Err(_) => break,
            },
        };
        match next {
            Ask::Start => {
                due = None;
                probe.take();
                rendering.store(true, Ordering::Release);
                if !playing {
                    playing = begin(stream);
                }
            }
            Ask::Stop => due = Some(Instant::now() + LINGER),
            Ask::Quit => break,
        }
    }
}

/// Fills a callback's buffer with silence when nothing is rendering, saying
/// whether it did. The decks are not asked for anything while idle, exactly
/// as when the stream used to be paused; the device just keeps receiving
/// samples.
fn idle_fill<T: cpal::SizedSample + cpal::FromSample<f32>>(rendering: &AtomicBool, out: &mut [T]) -> bool {
    if rendering.load(Ordering::Acquire) {
        return false;
    }
    for sample in out.iter_mut() {
        *sample = T::from_sample(0.0_f32);
    }
    true
}

/// The callback's stereo mixer signal before output channel mapping and
/// sample conversion. Both steps can affect what reaches the device.
fn log_signal(what: &str, report: SignalReport) {
    tracing::info!(callbacks = report.callbacks, peak = report.peak, audible = report.audible(), "{what}");
}

/// One output the audio can go to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioDevice {
    /// What to store and what to open by: cpal's own id, which it documents as
    /// stable across runs, disconnections and reboots. A position in a list is
    /// not — plugging an interface in renumbers everything after it.
    pub id: String,
    /// What to show. The device's own name, which is what a person recognises.
    pub name: String,
}

/// Every output the default host offers.
///
/// A device that will not give an id is skipped: it cannot be stored, so
/// offering it would be offering a choice that does not survive a restart.
#[must_use]
pub fn output_devices() -> Vec<AudioDevice> {
    let host = cpal::default_host();
    let Ok(devices) = host.output_devices() else { return Vec::new() };
    devices
        .filter_map(|device| {
            let id = device.id().ok()?;
            Some(AudioDevice { id: id.to_string(), name: device.to_string() })
        })
        .collect()
}

/// The one the engine opens when nothing has been chosen.
#[must_use]
pub fn default_output_device() -> Option<AudioDevice> {
    let device = cpal::default_host().default_output_device()?;
    let id = device.id().ok()?;
    Some(AudioDevice { id: id.to_string(), name: device.to_string() })
}

/// What Preferences › Audio asks of the device: a sample rate and a buffer
/// size, either of which may be left to the device.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StreamWish {
    pub sample_rate: Option<u32>,
    /// Frames per callback.
    pub buffer_frames: Option<u32>,
}

/// The device's configuration for a wish: its default, at the wished rate
/// if it offers that rate, with the wished buffer if that is in its range.
fn configure(device: &cpal::Device, wish: StreamWish) -> Result<(cpal::StreamConfig, cpal::SampleFormat)> {
    let supported = device
        .default_output_config()
        .map_err(|e| DeckError::Device(e.to_string()))?;
    let format = supported.sample_format();
    let buffer_range = *supported.buffer_size();
    let mut config: cpal::StreamConfig = supported.into();

    if let Some(rate) = wish.sample_rate {
        // Among the device's ranges, one at the default format that covers
        // the rate; a device that cannot run there keeps its default.
        let offers = device.supported_output_configs().is_ok_and(|mut ranges| {
            ranges.any(|range| {
                range.sample_format() == format
                    && range.channels() == config.channels
                    && range.min_sample_rate() <= rate
                    && rate <= range.max_sample_rate()
            })
        });
        if offers {
            config.sample_rate = rate;
        } else {
            tracing::warn!(rate, opened = config.sample_rate, "the audio device does not offer that sample rate");
        }
    }
    if let Some(frames) = wish.buffer_frames {
        match buffer_range {
            cpal::SupportedBufferSize::Range { min, max } if (min..=max).contains(&frames) => {
                config.buffer_size = cpal::BufferSize::Fixed(frames);
            }
            cpal::SupportedBufferSize::Range { min, max } => {
                tracing::warn!(frames, min, max, "the audio device does not offer that buffer size");
            }
            cpal::SupportedBufferSize::Unknown => {
                // The device will not say; asking is harmless, and it may take it.
                config.buffer_size = cpal::BufferSize::Fixed(frames);
            }
        }
    }
    Ok((config, format))
}

fn build_stream(
    render: Render,
    wanted: Option<&str>,
    wish: StreamWish,
    taps: Taps,
    lost: Arc<AtomicBool>,
) -> Result<(cpal::Stream, u32)> {
    let host = cpal::default_host();
    // The named one if it is there, and the default if it is not: a device
    // that has been unplugged since it was chosen should not stop the app
    // making a sound.
    let device = wanted
        .and_then(|id| {
            host.output_devices().ok().and_then(|mut devices| {
                devices.find(|device| device.id().is_ok_and(|found| found.to_string() == id))
            })
        })
        .or_else(|| host.default_output_device())
        .ok_or(DeckError::NoDevice)?;
    if let (Some(wanted), Ok(opened)) = (wanted, device.id()) {
        if wanted != opened.to_string() {
            tracing::warn!(wanted, opened = %device, "that audio device is not here; using another");
        }
    }
    let (config, format) = configure(&device, wish)?;
    let rate = config.sample_rate;
    let channels = config.channels;
    tracing::debug!(device = %device, rate, buffer = ?config.buffer_size, "audio output opened");
    // What the device agreed to, beyond the rate: a Bluetooth output can offer
    // a format or channel count the callback has to be told about.
    tracing::info!(
        device = %device,
        rate,
        channels,
        format = %format,
        buffer = ?config.buffer_size,
        "audio output negotiated"
    );

    let error = move |e: cpal::Error| {
        match e.kind() {
            cpal::ErrorKind::Xrun => tracing::warn!(error = %e, "audio buffer underrun or overrun"),
            cpal::ErrorKind::DeviceChanged => tracing::info!(error = %e, "audio output changed"),
            _ => tracing::error!(error = %e, "audio device error"),
        }
        // Remembered, so the owner can open a fresh stream: this one is bound
        // to a route that is gone and nothing else will notice.
        if is_loss(&e.kind()) {
            lost.store(true, Ordering::Relaxed);
        }
    };
    let stream = match format {
        cpal::SampleFormat::F32 => build::<f32, _>(&device, config, channels, render, error, taps),
        cpal::SampleFormat::I16 => build::<i16, _>(&device, config, channels, render, error, taps),
        cpal::SampleFormat::U16 => build::<u16, _>(&device, config, channels, render, error, taps),
        cpal::SampleFormat::I32 => build::<i32, _>(&device, config, channels, render, error, taps),
        other => Err(DeckError::Device(format!("this device wants {other} samples, which we do not write"))),
    }?;
    Ok((stream, rate))
}

/// The device's own buffer never reaches this in practice; a callback asking
/// for more is served in several passes rather than by allocating.
const SCRATCH_FRAMES: usize = 4096;

fn build<T, E>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    channels: u16,
    mut render: Render,
    error: E,
    taps: Taps,
) -> Result<cpal::Stream>
where
    T: cpal::SizedSample + cpal::FromSample<f32>,
    E: FnMut(cpal::Error) + Send + 'static,
{
    // Allocated here, on the control thread, and only written to inside the
    // callback: the callback itself never allocates.
    let mut scratch = vec![0.0_f32; SCRATCH_FRAMES * 2];
    let lanes = channels.max(1) as usize;
    let rate = config.sample_rate;
    let Taps { health, probe, rendering } = taps;

    device
        .build_output_stream(
            config,
            move |out: &mut [T], _: &cpal::OutputCallbackInfo| {
                if idle_fill(&rendering, out) {
                    return;
                }
                let started = Instant::now();
                for chunk in out.chunks_mut(SCRATCH_FRAMES * lanes) {
                    let frames = chunk.len() / lanes;
                    // The chunk is bounded by the scratch, so this cannot be
                    // short; silence is the right answer if it ever were.
                    let Some(stereo) = scratch.get_mut(..frames * 2) else {
                        for sample in chunk.iter_mut() {
                            *sample = T::from_sample(0.0_f32);
                        }
                        continue;
                    };
                    stereo.fill(0.0);
                    render(stereo);
                    probe.record(stereo);
                    write_output_channels(stereo, chunk, lanes);
                }
                health.record(started.elapsed(), out.len() / lanes, rate);
            },
            error,
            None,
        )
        .map_err(|e| DeckError::Device(e.to_string()))
}

fn write_output_channels<T: cpal::SizedSample + cpal::FromSample<f32>>(stereo: &[f32], out: &mut [T], lanes: usize) {
    let (frames, _) = stereo.as_chunks::<2>();
    if lanes == 1 {
        // A mono output needs both sides of the mix, at unity gain for
        // centered material and without clipping in-phase stereo.
        for ([left, right], sample) in frames.iter().zip(out) {
            *sample = T::from_sample((left + right) * 0.5);
        }
        return;
    }
    // Preserve the left and right channels and silence any extra lanes.
    for (frame, lane) in frames.iter().zip(out.chunks_mut(lanes)) {
        for (at, sample) in lane.iter_mut().enumerate() {
            let value = frame.get(at).copied().unwrap_or(0.0);
            *sample = T::from_sample(value);
        }
    }
}

/// A sink with no device behind it: the test pulls it by hand.
pub struct NullSink {
    render: Mutex<Render>,
    sample_rate: u32,
    running: AtomicBool,
    /// Frames still to be pulled after a stop, so a fade has somewhere to
    /// happen. The device does the same thing: see `LINGER`.
    linger: AtomicUsize,
    /// Whether the pretend device has been lost; a test sets it.
    lost: AtomicBool,
}

impl NullSink {
    pub fn new(sample_rate: u32, render: Render) -> Self {
        Self {
            render: Mutex::new(render),
            sample_rate,
            running: AtomicBool::new(false),
            linger: AtomicUsize::new(0),
            lost: AtomicBool::new(false),
        }
    }

    /// Pretends the device went away, as a route or rate change would.
    pub fn lose(&self) {
        self.lost.store(true, Ordering::SeqCst);
    }

    /// Pulls `frames` stereo frames, as a device callback would.
    ///
    /// Silence once the stream is down. A stream that was just stopped is
    /// still pulled for `LINGER`, which is where the decks fade themselves
    /// out; the real device behaves the same way.
    pub fn pull(&self, frames: usize) -> Vec<f32> {
        let mut out = vec![0.0_f32; frames * 2];
        if !self.running.load(Ordering::SeqCst) {
            let left = self.linger.load(Ordering::SeqCst);
            if left == 0 {
                return out;
            }
            self.linger.store(left.saturating_sub(frames), Ordering::SeqCst);
        }
        if let Ok(mut render) = self.render.lock() {
            render(&mut out);
        }
        out
    }

    pub fn running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }
}

impl Sink for NullSink {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn lost(&self) -> bool {
        self.lost.load(Ordering::SeqCst)
    }

    fn start(&self) -> Result<()> {
        self.linger.store(0, Ordering::SeqCst);
        self.running.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn stop(&self) -> Result<()> {
        if self.running.swap(false, Ordering::SeqCst) {
            self.linger.store(linger_frames(self.sample_rate), Ordering::SeqCst);
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    #[allow(clippy::float_cmp, reason = "the fixture uses exact binary sample values")]
    fn mono_preserves_audio_from_both_stereo_channels() {
        let frames = [0.0, 0.5, 0.5, 0.0, -0.5, -0.5, 0.5, -0.5, 1.0, 1.0];
        let mut output = [99.0; 5];
        write_output_channels(&frames, &mut output, 1);
        assert_eq!(output, [0.25, 0.25, -0.5, 0.0, 1.0]);
        let mut pcm = [i16::MAX; 5];
        write_output_channels(&frames, &mut pcm, 1);
        assert_eq!(pcm, [8192, 8192, -16384, 0, i16::MAX]);
    }

    #[test]
    #[allow(clippy::float_cmp, reason = "the driver receives the exact input samples")]
    fn stereo_and_extra_lanes_keep_the_existing_channel_layout() {
        let frames = [0.25, -0.5, -0.75, 1.0];
        let mut stereo = [99.0; 4];
        write_output_channels(&frames, &mut stereo, 2);
        assert_eq!(stereo, frames);
        let mut multichannel = [99.0; 8];
        write_output_channels(&frames, &mut multichannel, 4);
        assert_eq!(multichannel, [0.25, -0.5, 0.0, 0.0, -0.75, 1.0, 0.0, 0.0]);
    }

    #[test]
    fn device_loss_is_not_an_xrun() {
        assert!(is_loss(&cpal::ErrorKind::DeviceChanged));
        assert!(is_loss(&cpal::ErrorKind::DeviceNotAvailable));
        assert!(is_loss(&cpal::ErrorKind::StreamInvalidated));
        assert!(!is_loss(&cpal::ErrorKind::Xrun));
        assert!(!is_loss(&cpal::ErrorKind::DeviceBusy));
    }

    #[test]
    fn a_null_sink_reports_loss_only_when_told() {
        let sink = NullSink::new(44_100, Box::new(|_| {}));
        assert!(!sink.lost());
        sink.lose();
        assert!(sink.lost());
    }

    /// A stream that counts how often it was started, and can refuse the
    /// first start the way a busy device does.
    struct FakeStream {
        plays: Arc<AtomicUsize>,
        refuse_first: bool,
    }

    impl Transport for FakeStream {
        fn play(&self) -> std::result::Result<(), String> {
            let before = self.plays.fetch_add(1, Ordering::SeqCst);
            if self.refuse_first && before == 0 { Err("busy".to_owned()) } else { Ok(()) }
        }
    }

    struct Served {
        ask: Sender<Ask>,
        plays: Arc<AtomicUsize>,
        rendering: Arc<AtomicBool>,
        thread: std::thread::JoinHandle<()>,
    }

    fn serve_fake(refuse_first: bool) -> Served {
        let (ask, rx) = std::sync::mpsc::channel();
        let plays = Arc::new(AtomicUsize::new(0));
        let rendering = Arc::new(AtomicBool::new(false));
        let stream = FakeStream { plays: Arc::clone(&plays), refuse_first };
        let gate = Arc::clone(&rendering);
        let thread = std::thread::spawn(move || serve(&stream, &gate, &rx, &SignalProbe::default()));
        Served { ask, plays, rendering, thread }
    }

    fn eventually(what: &str, check: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !check() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn the_stream_starts_when_opened_and_keeps_running_while_idle() {
        let served = serve_fake(false);
        eventually("the stream to start", || served.plays.load(Ordering::SeqCst) == 1);
        assert!(!served.rendering.load(Ordering::SeqCst), "nothing renders before a deck plays");

        served.ask.send(Ask::Start).unwrap();
        eventually("rendering to start", || served.rendering.load(Ordering::SeqCst));
        served.ask.send(Ask::Stop).unwrap();
        // The fade still renders for `LINGER`, then the stream goes idle.
        assert!(served.rendering.load(Ordering::SeqCst));
        eventually("rendering to stop", || !served.rendering.load(Ordering::SeqCst));
        std::thread::sleep(LINGER * 2);

        // Play or CUE again: rendering resumes on a stream that never
        // stopped, so a USB DAC has had no reason to mute.
        served.ask.send(Ask::Start).unwrap();
        eventually("rendering to resume", || served.rendering.load(Ordering::SeqCst));
        assert_eq!(served.plays.load(Ordering::SeqCst), 1, "the stream was restarted, so it had stopped");

        served.ask.send(Ask::Quit).unwrap();
        served.thread.join().unwrap();
    }

    #[test]
    fn a_start_inside_the_linger_keeps_rendering() {
        let served = serve_fake(false);
        served.ask.send(Ask::Start).unwrap();
        served.ask.send(Ask::Stop).unwrap();
        served.ask.send(Ask::Start).unwrap();
        eventually("rendering to start", || served.rendering.load(Ordering::SeqCst));
        std::thread::sleep(LINGER * 3);
        assert!(served.rendering.load(Ordering::SeqCst), "a cancelled stop still silenced the decks");
        served.ask.send(Ask::Quit).unwrap();
        served.thread.join().unwrap();
    }

    #[test]
    fn a_stream_that_would_not_start_is_tried_again_on_play() {
        let served = serve_fake(true);
        eventually("the first attempt", || served.plays.load(Ordering::SeqCst) == 1);
        served.ask.send(Ask::Start).unwrap();
        eventually("the second attempt", || served.plays.load(Ordering::SeqCst) == 2);
        served.ask.send(Ask::Stop).unwrap();
        served.ask.send(Ask::Start).unwrap();
        served.ask.send(Ask::Quit).unwrap();
        served.thread.join().unwrap();
        assert_eq!(served.plays.load(Ordering::SeqCst), 2, "a running stream was started again");
    }

    #[test]
    fn the_server_ends_when_the_sink_is_dropped() {
        let served = serve_fake(false);
        drop(served.ask);
        served.thread.join().unwrap();
    }

    #[test]
    #[allow(clippy::float_cmp, reason = "silence and untouched samples are exact")]
    fn an_idle_callback_writes_silence_without_rendering() {
        let rendering = AtomicBool::new(false);
        let mut float = [0.7_f32; 8];
        assert!(idle_fill(&rendering, &mut float));
        assert_eq!(float, [0.0; 8]);
        let mut pcm = [123_i16; 8];
        assert!(idle_fill(&rendering, &mut pcm));
        assert_eq!(pcm, [0; 8]);
        // Unsigned samples are silent at the midpoint, not at zero.
        let mut unsigned = [0_u16; 4];
        assert!(idle_fill(&rendering, &mut unsigned));
        assert_eq!(unsigned, [32_768; 4]);

        rendering.store(true, Ordering::SeqCst);
        let mut playing = [0.7_f32; 8];
        assert!(!idle_fill(&rendering, &mut playing));
        assert_eq!(playing, [0.7; 8], "a rendering callback must be left to the mixer");
    }

    #[test]
    fn a_stopped_null_sink_gives_silence_and_does_not_pull() {
        let sink = NullSink::new(44_100, Box::new(|out| out.fill(0.5)));
        assert_eq!(sink.pull(4), vec![0.0; 8]);
        sink.start().expect("start");
        assert_eq!(sink.pull(4), vec![0.5; 8]);
    }
}
