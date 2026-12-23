//! Streaming decode: file → stereo `f32` at the device rate.
//!
//! Streaming, not the whole track. A ninety-minute mix decoded to `f32` is
//! about 950 MB, and a deck only ever needs the next few hundred milliseconds.
//!
//! Everything a deck plays lands at the device rate, so the mixer never has to
//! reason about two decks in different rates. Where the file is already at the
//! device rate — which is most of the library on a 44.1 kHz device — the
//! resampler is not built at all rather than run at a ratio of one.

use std::path::Path;

use rubato::{
    Resampler, SincFixedIn, SincInterpolationParameters, SincInterpolationType, WindowFunction,
};
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{Decoder, DecoderOptions, CODEC_TYPE_MP3, CODEC_TYPE_NULL, CODEC_TYPE_VORBIS};
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, SeekedTo};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::units::Time;

use crate::{DeckError, Result};

/// Frames handed to the resampler at a time.
const RESAMPLE_CHUNK: usize = 1024;

/// How far a coarse seek that overshot is asked to step back, in seconds.
///
/// Two first, because a coarse seek that misses at all misses by about a
/// packet; ten as the second try, because a format whose estimate is that far
/// out will not be fixed by another two. Decoding ten seconds forward and
/// throwing it away costs a few tens of milliseconds, which is still two
/// orders below the scan this exists to avoid.
const BACKOFF_SECONDS: [f64; 2] = [2.0, 10.0];

/// A quality that is inaudible on a monitoring path and cheap enough to run on
/// two decks at once. `[ASSUME]` — 128 taps at a 0.95 cutoff; revisit only if
/// a resampled track is ever measurably worse than the file.
fn sinc_parameters() -> SincInterpolationParameters {
    SincInterpolationParameters {
        sinc_len: 128,
        f_cutoff: 0.95,
        oversampling_factor: 128,
        interpolation: SincInterpolationType::Cubic,
        window: WindowFunction::BlackmanHarris2,
    }
}

pub struct Streamer {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
    /// MPEG coarse seeks estimate timestamps from byte offsets. Discarding
    /// samples from that estimate does not make the result frame-exact.
    seek_mode: SeekMode,
    /// The file's own rate, before resampling.
    source_rate: u32,
    device_rate: u32,
    resampler: Option<SincFixedIn<f32>>,
    /// Source-rate stereo, planar, waiting to be resampled.
    pending: [Vec<f32>; 2],
    /// Device-rate stereo, planar, straight out of the resampler.
    resampled: [Vec<f32>; 2],
    /// Device-rate stereo, interleaved, waiting to be handed to a block.
    ready: Vec<f32>,
    /// How much of `ready` has been handed out, in samples.
    taken: usize,
    /// Where the next decoded frame sits in the file, at the device rate:
    /// symphonia's timeline, which `lead` turns into the track's.
    position: u64,
    /// Device-rate frames the track's timeline runs ahead of the decoder's,
    /// `head - trim`: the track's frame `t` is the decoded frame `t - lead`.
    /// See [`rbl_audio::timeline`]. Zero unless the file's own timing moves
    /// its start: an MP3 whose first frames rekordbox maps differently, or an
    /// AAC `.m4a` with declared priming.
    lead: i64,
    /// Frames of silence the track opens with, before the decoder's first
    /// kept frame.
    head: u64,
    /// Decoded frames before the track's first frame, which are not played.
    trim: u64,
    /// Frames of silence still to hand out before the first decoded one: what
    /// is left of a positive `lead` when playing from inside it.
    silence: u64,
    /// Frames to throw away before handing anything out, so a seek lands on
    /// the frame it was asked for rather than on a packet boundary.
    skip: u64,
    total_frames: u64,
    /// The demuxer has no more packets; what is left is in the buffers.
    drained: bool,
    /// Every buffer is empty and the file is finished.
    finished: bool,
    /// Converts symphonia's own buffer to interleaved `f32`, reused per packet.
    interleaved: Option<SampleBuffer<f32>>,
    /// Vorbis needs one packet of overlap before it produces output; after a
    /// seek its first decoded packet is silent for that packet's duration so
    /// the playhead and the following packets stay on the file's timeline.
    vorbis: VorbisState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VorbisState {
    NotVorbis,
    Ready,
    /// The next successful decode is the first packet after a seek.
    Warmup,
}

impl Streamer {
    /// Opens a file and prepares it to be played at `device_rate`.
    pub fn open(path: &Path, device_rate: u32) -> Result<Self> {
        let (source, aifc) = rbl_audio::aifc::open(path).map_err(|e| {
            // Stage and error class only: the path and the system's text can
            // name the user's files, and the kind plus the OS code is what
            // tells a privacy refusal (EPERM 1, EACCES 13) from a missing file.
            tracing::warn!(
                operation = "track-open",
                kind = ?e.kind(),
                os_error = e.raw_os_error(),
                "the track could not be opened"
            );
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                DeckError::TrackAccessDenied(e)
            } else {
                DeckError::Io(e)
            }
        })?;
        Self::from_source(path, source, aifc, device_rate)
    }

    /// [`Self::open`] once the file is open: `source` is its bytes, `path`
    /// names its format and its timing.
    fn from_source(
        path: &Path,
        source: Box<dyn symphonia::core::io::MediaSource>,
        aifc: rbl_audio::aifc::Aifc,
        device_rate: u32,
    ) -> Result<Self> {
        // Read ahead on a thread of its own, so a slow disk's stall uses up
        // read-ahead rather than the audio ring (`readahead.rs`).
        let source = crate::readahead::ReadAhead::new(source).map_err(DeckError::Io)?;
        let stream = MediaSourceStream::new(
            Box::new(source),
            symphonia::core::io::MediaSourceStreamOptions::default(),
        );

        let mut hint = Hint::new();
        if let Some(extension) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(extension);
        }

        let probed = symphonia::default::get_probe()
            .format(
                &hint,
                stream,
                &FormatOptions { enable_gapless: true, ..Default::default() },
                &MetadataOptions::default(),
            )
            .map_err(|e| {
                tracing::warn!(operation = "format-probe", "audio format probe failed");
                DeckError::Decode(aifc.describe(e))
            })?;
        let format = probed.format;

        let track = format
            .tracks()
            .iter()
            .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
            .ok_or_else(|| DeckError::Decode("there is no audio track in that file".to_owned()))?;
        let track_id = track.id;
        let seek_mode = if track.codec_params.codec == CODEC_TYPE_MP3 {
            SeekMode::Accurate
        } else {
            SeekMode::Coarse
        };
        let source_rate = track.codec_params.sample_rate.unwrap_or(device_rate).max(1);
        // Cues, beats and waveforms are times on the file's own timeline, so
        // the deck plays on it: an MP3 starts after its declared gapless trim
        // and ends before its declared padding, and an AAC `.m4a` starts
        // after its declared priming and ends at its declared length.
        let timeline = rbl_audio::timeline(path, track.codec_params.codec, source_rate);
        // Length in device-rate frames, which is what the playhead counts. A
        // file that does not say gets zero, and the deck reports what it has
        // played rather than a fraction of a length it does not know.
        let total_frames = timeline
            .end
            .or(track.codec_params.n_frames)
            .map_or(0, |frames| scale_frames(frames, source_rate, device_rate));
        let head = scale_frames(timeline.silence, source_rate, device_rate);
        let trim = scale_frames(timeline.skip, source_rate, device_rate);
        let lead = i64::try_from(head).unwrap_or(i64::MAX).saturating_sub(i64::try_from(trim).unwrap_or(i64::MAX));

        let decoder = rbl_audio::codec::make_decoder(&track.codec_params, &DecoderOptions::default())
            .map_err(|e| DeckError::Decode(e.to_string()))?;

        let resampler = if source_rate == device_rate {
            None
        } else {
            Some(
                SincFixedIn::<f32>::new(
                    f64::from(device_rate) / f64::from(source_rate),
                    1.0,
                    sinc_parameters(),
                    RESAMPLE_CHUNK,
                    2,
                )
                .map_err(|e| DeckError::Decode(e.to_string()))?,
            )
        };

        let vorbis = if track.codec_params.codec == CODEC_TYPE_VORBIS {
            VorbisState::Ready
        } else {
            VorbisState::NotVorbis
        };
        Ok(Self {
            format,
            decoder,
            track_id,
            seek_mode,
            source_rate,
            device_rate,
            resampler,
            pending: [Vec::new(), Vec::new()],
            resampled: [Vec::new(), Vec::new()],
            ready: Vec::new(),
            taken: 0,
            position: 0,
            lead,
            head,
            trim,
            silence: head,
            skip: trim,
            total_frames,
            drained: false,
            finished: false,
            interleaved: None,
            vorbis,
        })
    }

    /// The track's length in device-rate frames, or zero when the file does
    /// not say.
    pub fn total_frames(&self) -> u64 {
        if self.total_frames == 0 {
            return 0;
        }
        self.on_track(self.total_frames)
    }

    /// Where the next frame handed out sits, in device-rate frames.
    pub fn position(&self) -> u64 {
        self.on_track(self.position).saturating_sub(self.silence)
    }

    /// A decoded frame's place on the track's timeline.
    fn on_track(&self, decoded: u64) -> u64 {
        let decoded = i64::try_from(decoded).unwrap_or(i64::MAX);
        u64::try_from(decoded.saturating_add(self.lead)).unwrap_or(0)
    }

    /// The frame the next `fill` starts at, in device-rate frames.
    ///
    /// Not `position` straight after a seek: that is the packet boundary the
    /// demuxer landed on, and the overshoot to the frame asked for is only
    /// thrown away by the next `fill`.
    pub fn next_frame(&self) -> u64 {
        self.on_track(self.position + self.skip).saturating_sub(self.silence)
    }

    /// Nothing left: the file is finished and the buffers are empty.
    pub fn finished(&self) -> bool {
        self.finished
    }

    /// Moves to `frame`, counted at the device rate.
    ///
    /// Frame-exact. The demuxer only seeks to a packet boundary — WAV lands up
    /// to 576 frames early, a compressed format further — so whatever it
    /// overshoots by is decoded and thrown away. A cue point that is 7 ms out
    /// is a cue point in the wrong place.
    ///
    /// A frame at or past the end of the file lands at the end, finished, as
    /// a track that played out is; it is not an error.
    pub fn seek(&mut self, track_frame: u64) -> Result<u64> {
        // Inside the opening silence the decoder starts at its first kept
        // frame, after the silence still to come; otherwise the decoder's own
        // frame, past whatever is trimmed from its front.
        let silence = self.head.saturating_sub(track_frame);
        let frame = track_frame.saturating_sub(self.head).saturating_add(self.trim);
        let mut seconds = frame as f64 / f64::from(self.device_rate.max(1));
        if self.vorbis != VorbisState::NotVorbis {
            // Vorbis's largest block produces 4096 frames; seek two maximum
            // blocks earlier so the packet after reset can store its overlap
            // before the requested frame rather than at it.
            let pre_roll = 8192.0 / f64::from(self.source_rate.max(1));
            seconds = (seconds - pre_roll).max(0.0);
        }
        // MPEG needs an accurate packet timestamp. Coarse seeking can put
        // audio a packet ahead while reporting the requested timestamp: the
        // subsequent discard cannot repair that estimate. Compare PCM with
        // sequential decoding, not just SeekedTo, when checking accuracy.
        // Accurate MPEG seeks may scan from the start on backward jumps;
        // other formats retain the faster coarse path and overshoot fallback.
        //
        // What accurate does guarantee is landing at or before the target, and
        // the discard below only moves forward. So an overshoot is stepped
        // back from, and a format that still overshoots after that pays for
        // the accurate seek rather than being played from the wrong place.
        // A seek at or past the declared end is the end of the track. An MP3
        // with gapless padding still has raw packets past its valid length,
        // so the demuxer may answer such a seek instead of failing.
        let past_end = self.total_frames > 0 && frame >= self.total_frames;
        let landed = if past_end {
            None
        } else {
            match self.seek_landing(seconds, frame) {
                Ok(landed) => Some(landed),
                // A known end distinguishes an ordinary end seek from an
                // unexpectedly short read while seeking inside the file.
                Err(error) if self.total_frames > 0 && frame >= self.total_frames && past_the_end(&error) => None,
                Err(error) => return Err(DeckError::Decode(error.to_string())),
            }
        };

        self.decoder.reset();
        for channel in &mut self.pending {
            channel.clear();
        }
        for channel in &mut self.resampled {
            channel.clear();
        }
        self.ready.clear();
        self.taken = 0;
        if let Some(resampler) = self.resampler.as_mut() {
            resampler.reset();
        }
        let Some(landed) = landed else {
            // Keep the track loaded and let the next seek play it again.
            self.drained = true;
            self.finished = true;
            self.position = self.total_frames;
            self.skip = 0;
            self.silence = 0;
            self.vorbis = if self.vorbis == VorbisState::NotVorbis {
                VorbisState::NotVorbis
            } else {
                VorbisState::Ready
            };
            return Ok(self.position());
        };
        self.drained = false;
        self.finished = false;
        self.position = scale_frames(landed.actual_ts, self.source_rate, self.device_rate);
        self.skip = frame.saturating_sub(self.position);
        self.silence = silence;
        self.vorbis = if self.vorbis == VorbisState::NotVorbis {
            VorbisState::NotVorbis
        } else {
            VorbisState::Warmup
        };
        // The position it reports is where it will actually resume, which is
        // where it was asked to go once the overshoot has been discarded.
        Ok(track_frame.max(self.position()))
    }

    fn seek_landing(&mut self, seconds: f64, frame: u64) -> symphonia::core::errors::Result<SeekedTo> {
        let mut landed = self.seek_to(seconds, self.seek_mode)?;
        for back in BACKOFF_SECONDS {
            if self.landed_frame(&landed) <= frame {
                break;
            }
            landed = self.seek_to((seconds - back).max(0.0), SeekMode::Coarse)?;
        }
        if self.landed_frame(&landed) > frame {
            landed = self.seek_to(seconds, SeekMode::Accurate)?;
        }
        Ok(landed)
    }

    fn seek_to(&mut self, seconds: f64, mode: SeekMode) -> symphonia::core::errors::Result<SeekedTo> {
        self.format.seek(
            mode,
            SeekTo::Time { time: Time::from(seconds), track_id: Some(self.track_id) },
        )
    }

    /// Where a seek landed, in the device-rate frames the playhead counts.
    fn landed_frame(&self, landed: &SeekedTo) -> u64 {
        scale_frames(landed.actual_ts, self.source_rate, self.device_rate)
    }

    /// Fills `out` with interleaved stereo, returning the frames written.
    ///
    /// Fewer than asked for means the track ended; zero with `finished` set
    /// means there is nothing more at all.
    pub fn fill(&mut self, out: &mut [f32]) -> Result<usize> {
        self.discard_skipped()?;
        // The lead's silence first. It is part of the track, so it is handed
        // out even past a length the file declares wrongly short.
        let quiet = usize::try_from(self.silence).unwrap_or(usize::MAX).min(out.len() / 2);
        if quiet > 0 {
            if let Some(into) = out.get_mut(..quiet * 2) {
                into.fill(0.0);
            }
            self.silence -= quiet as u64;
            let rest = out.get_mut(quiet * 2..).unwrap_or(&mut []);
            return Ok(quiet + if rest.is_empty() { 0 } else { self.fill(rest)? });
        }
        let mut wanted = out.len() / 2;
        // Never past the length the file declares. The resampler's tail is
        // zero-padded to a full chunk, so without this a resampled track ends
        // with a few hundred frames of silence that never existed.
        if self.total_frames > 0 {
            let left = usize::try_from(self.total_frames.saturating_sub(self.position))
                .unwrap_or(usize::MAX);
            wanted = wanted.min(left);
            if wanted == 0 {
                self.finished = true;
                return Ok(0);
            }
        }
        let mut written = 0;
        while written < wanted {
            if self.taken >= self.ready.len() {
                self.ready.clear();
                self.taken = 0;
                if !self.pump()? {
                    break;
                }
                continue;
            }
            let available = (self.ready.len() - self.taken) / 2;
            let take = available.min(wanted - written);
            let from = self
                .ready
                .get(self.taken..self.taken + take * 2)
                .unwrap_or(&[]);
            if let Some(into) = out.get_mut(written * 2..written * 2 + take * 2) {
                into.copy_from_slice(from);
            }
            self.taken += take * 2;
            written += take;
            self.position += take as u64;
        }
        if written == 0 && self.drained {
            self.finished = true;
        }
        Ok(written)
    }

    /// Throws away what a seek overshot by, decoding it if it has to.
    fn discard_skipped(&mut self) -> Result<()> {
        while self.skip > 0 {
            if self.taken >= self.ready.len() {
                self.ready.clear();
                self.taken = 0;
                if !self.pump()? {
                    // The file ended inside the overshoot: there is nothing to
                    // skip to, and the deck is at the end.
                    self.skip = 0;
                    break;
                }
                continue;
            }
            let available = ((self.ready.len() - self.taken) / 2) as u64;
            let dropped = available.min(self.skip);
            self.taken += (dropped as usize) * 2;
            self.position += dropped;
            self.skip -= dropped;
        }
        Ok(())
    }

    /// Decodes and resamples until `ready` holds something, or the file ends.
    ///
    /// Returns false when there is nothing more to be had.
    fn pump(&mut self) -> Result<bool> {
        loop {
            if self.pending_frames() >= RESAMPLE_CHUNK {
                self.resample_chunk()?;
                if !self.ready.is_empty() {
                    return Ok(true);
                }
                continue;
            }
            if self.drained {
                // What is left is shorter than a chunk: flush it and stop.
                if self.pending_frames() > 0 {
                    self.resample_tail()?;
                    return Ok(!self.ready.is_empty());
                }
                return Ok(false);
            }
            if !self.decode_packet()? {
                self.drained = true;
            }
        }
    }

    fn pending_frames(&self) -> usize {
        self.pending.first().map_or(0, Vec::len)
    }

    /// Reads one packet into `pending`. False at the end of the stream.
    fn decode_packet(&mut self) -> Result<bool> {
        loop {
            // The end of the stream is reported as an error rather than a
            // condition, and a reader that has run out is not a failure. A
            // read that failed is: before, it ended the track as if it had
            // played to its end, with nothing said (`docs/plans/slow-disk.md`).
            let packet = match self.format.next_packet() {
                Ok(packet) => packet,
                Err(symphonia::core::errors::Error::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    return Ok(false);
                }
                Err(symphonia::core::errors::Error::IoError(e)) => {
                    // Kind and OS code only, as for an open that fails.
                    tracing::warn!(
                        operation = "track-read",
                        kind = ?e.kind(),
                        os_error = e.raw_os_error(),
                        "the track stopped being readable while it played"
                    );
                    return Err(DeckError::TrackRead(e));
                }
                Err(e) => {
                    tracing::warn!(error = %e, "the demuxer stopped early");
                    return Ok(false);
                }
            };
            if packet.track_id() != self.track_id {
                continue;
            }
            let packet_dur = usize::try_from(packet.dur).unwrap_or(0);
            let decoded = match self.decoder.decode(&packet) {
                Ok(decoded) => decoded,
                // One damaged packet should not end the track, nor move what
                // comes after it: it is played as the silence it lasts, as
                // rekordbox's decoder does. Dropped, every cue after the first
                // frames of a file that opens on a broken bit reservoir played
                // a frame early for each one.
                Err(symphonia::core::errors::Error::DecodeError(_)) => {
                    let frames = usize::try_from(packet.dur).unwrap_or(0);
                    for channel in &mut self.pending {
                        channel.resize(channel.len() + frames, 0.0);
                    }
                    if frames == 0 {
                        continue;
                    }
                    return Ok(true);
                }
                Err(e) => {
                    tracing::warn!(error = %e, "the decoder stopped early");
                    return Ok(false);
                }
            };

            let spec = *decoded.spec();
            if self.vorbis == VorbisState::Warmup {
                self.vorbis = VorbisState::Ready;
                if decoded.frames() == 0 && packet_dur > 0 {
                    for channel in &mut self.pending {
                        channel.resize(channel.len() + packet_dur, 0.0);
                    }
                    return Ok(true);
                }
            }
            let channels = spec.channels.count().max(1);
            let buffer = self
                .interleaved
                .get_or_insert_with(|| SampleBuffer::new(decoded.capacity() as u64, spec));
            buffer.copy_interleaved_ref(decoded);

            // Anything is played as stereo: mono is doubled, and more than two
            // channels keeps the first pair rather than downmixing a surround
            // bed nobody is monitoring.
            for frame in buffer.samples().chunks(channels) {
                let left = frame.first().copied().unwrap_or(0.0);
                let right = if channels == 1 {
                    left
                } else {
                    frame.get(1).copied().unwrap_or(0.0)
                };
                if let Some(channel) = self.pending.first_mut() {
                    channel.push(left);
                }
                if let Some(channel) = self.pending.get_mut(1) {
                    channel.push(right);
                }
            }
            return Ok(true);
        }
    }

    /// One `RESAMPLE_CHUNK` of source frames through the resampler, or
    /// straight through when the file is already at the device rate.
    fn resample_chunk(&mut self) -> Result<()> {
        let have = self.pending_frames();
        let Some(resampler) = self.resampler.as_mut() else {
            self.interleave_pending(RESAMPLE_CHUNK);
            return Ok(());
        };

        let needed = resampler.input_frames_next().min(have);
        let output = resampler.output_frames_max();
        for channel in &mut self.resampled {
            channel.clear();
            channel.resize(output, 0.0);
        }
        let input: Vec<&[f32]> = self
            .pending
            .iter()
            .map(|channel| channel.get(..needed).unwrap_or(&[]))
            .collect();
        let (used, made) = resampler
            .process_into_buffer(&input, &mut self.resampled, None)
            .map_err(|e| DeckError::Decode(e.to_string()))?;
        drop(input);
        for channel in &mut self.pending {
            channel.drain(..used.min(channel.len()));
        }
        self.interleave_resampled(made);
        Ok(())
    }

    /// The last, short chunk, zero-padded so the resampler can flush it.
    fn resample_tail(&mut self) -> Result<()> {
        let frames = self.pending_frames();
        let Some(resampler) = self.resampler.as_mut() else {
            self.interleave_pending(frames);
            return Ok(());
        };
        let output = resampler.output_frames_max();
        for channel in &mut self.resampled {
            channel.clear();
            channel.resize(output, 0.0);
        }
        let input: Vec<&[f32]> = self.pending.iter().map(Vec::as_slice).collect();
        let (_, made) = resampler
            .process_partial_into_buffer(Some(&input), &mut self.resampled, None)
            .map_err(|e| DeckError::Decode(e.to_string()))?;
        drop(input);
        for channel in &mut self.pending {
            channel.clear();
        }
        self.interleave_resampled(made);
        Ok(())
    }

    fn interleave_pending(&mut self, frames: usize) {
        let take = frames.min(self.pending_frames());
        self.ready.reserve(take * 2);
        for at in 0..take {
            let left = self
                .pending
                .first()
                .and_then(|c| c.get(at))
                .copied()
                .unwrap_or(0.0);
            let right = self
                .pending
                .get(1)
                .and_then(|c| c.get(at))
                .copied()
                .unwrap_or(0.0);
            self.ready.push(left);
            self.ready.push(right);
        }
        for channel in &mut self.pending {
            channel.drain(..take.min(channel.len()));
        }
    }

    fn interleave_resampled(&mut self, frames: usize) {
        self.ready.reserve(frames * 2);
        for at in 0..frames {
            let left = self
                .resampled
                .first()
                .and_then(|c| c.get(at))
                .copied()
                .unwrap_or(0.0);
            let right = self
                .resampled
                .get(1)
                .and_then(|c| c.get(at))
                .copied()
                .unwrap_or(0.0);
            self.ready.push(left);
            self.ready.push(right);
        }
    }
}

/// Whether a demuxer refused a seek because the file ends before the place
/// asked for. Each format says so in its own way: MP3 finds a timestamp by
/// scanning its frames up to it, and for one past the last frame that scan
/// runs out of file, an end-of-stream read; WAV, AIFF, FLAC and MP4 check the
/// timestamp against the length they declare and call it out of range.
fn past_the_end(error: &symphonia::core::errors::Error) -> bool {
    use symphonia::core::errors::{Error, SeekErrorKind};
    matches!(error, Error::SeekError(SeekErrorKind::OutOfRange))
        || matches!(error, Error::IoError(e) if e.kind() == std::io::ErrorKind::UnexpectedEof)
}

/// A frame count from one rate into another, without overflowing on a long mix.
fn scale_frames(frames: u64, from: u32, to: u32) -> u64 {
    if from == to || from == 0 {
        return frames;
    }
    let scaled = u128::from(frames) * u128::from(to) / u128::from(from.max(1));
    u64::try_from(scaled).unwrap_or(u64::MAX)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn probe_failure_stage_does_not_log_paths_or_change_the_error() {
        let dir = tempfile::tempdir().unwrap();
        let log = tempfile::NamedTempFile::new().unwrap();
        let writer = log.reopen().unwrap();
        let subscriber = tracing_subscriber::fmt().without_time().with_ansi(false)
            .with_max_level(tracing::Level::WARN)
            .with_writer(move || writer.try_clone().unwrap()).finish();
        let invalid = dir.path().join("private-name-invalid.wav");
        std::fs::write(&invalid, b"not an audio file").unwrap();
        tracing::subscriber::with_default(subscriber, || {
            let error = Streamer::open(&invalid, 44_100).err().unwrap();
            assert!(matches!(&error, DeckError::Decode(_)));
            assert!(error.to_string().starts_with("unsupported or unreadable audio: "));
            let valid = dir.path().join("private-name-valid.wav");
            write_wav(&valid, 44_100, 2, &[0.; 100]);
            assert!(Streamer::open(&valid, 44_100).is_ok());
        });
        let logged = std::fs::read_to_string(log.path()).unwrap();
        assert!(logged.contains("operation=\"format-probe\""), "{logged}");
        assert_eq!(logged.lines().count(), 1, "valid audio emits no failure event");
        assert!(!logged.contains("private-name"));
        assert!(!logged.contains(&*dir.path().to_string_lossy()));
        assert!(!logged.contains("unsupported"), "no arbitrary error text is logged");
    }

    fn open_failure_log(path: &Path) -> (DeckError, String) {
        let log = tempfile::NamedTempFile::new().unwrap();
        let writer = log.reopen().unwrap();
        let subscriber = tracing_subscriber::fmt().without_time().with_ansi(false)
            .with_max_level(tracing::Level::WARN)
            .with_writer(move || writer.try_clone().unwrap()).finish();
        let error = tracing::subscriber::with_default(subscriber, || Streamer::open(path, 44_100).err().unwrap());
        (error, std::fs::read_to_string(log.path()).unwrap())
    }

    #[test]
    fn open_failure_logs_the_stage_and_kind_without_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("private-name-missing.wav");
        let (error, logged) = open_failure_log(&missing);
        assert!(matches!(error, DeckError::Io(_)));
        assert!(logged.contains("operation=\"track-open\""), "{logged}");
        assert!(logged.contains("kind=NotFound"), "{logged}");
        assert!(!logged.contains("private-name"), "{logged}");
        assert!(!logged.contains(&*dir.path().to_string_lossy()), "{logged}");
        assert!(!logged.contains("No such file"), "no system error text is logged: {logged}");
    }

    #[cfg(unix)]
    #[test]
    fn refused_open_logs_permission_denied_and_the_os_code_without_the_path() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("private-name-denied.wav");
        std::fs::write(&path, b"RIFF").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::File::open(&path).is_ok() { return; } // running as root
        let (error, logged) = open_failure_log(&path);
        assert!(matches!(error, DeckError::TrackAccessDenied(_)));
        assert!(logged.contains("operation=\"track-open\""), "{logged}");
        assert!(logged.contains("kind=PermissionDenied"), "{logged}");
        assert!(logged.contains("os_error=Some(13)"), "{logged}");
        assert!(!logged.contains("private-name"), "{logged}");
        assert!(!logged.contains(&*dir.path().to_string_lossy()), "{logged}");
    }

    /// A 16-bit PCM WAV, so the tests need no fixture file.
    fn write_wav(path: &Path, sample_rate: u32, channels: u16, samples: &[f32]) {
        let bits = 16_u16;
        let block_align = channels * bits / 8;
        let byte_rate = sample_rate * u32::from(block_align);
        let data_len = u32::try_from(samples.len() * 2).unwrap();
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16_u32.to_le_bytes());
        out.extend_from_slice(&1_u16.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&sample_rate.to_le_bytes());
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&block_align.to_le_bytes());
        out.extend_from_slice(&bits.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        for sample in samples {
            out.extend_from_slice(&((sample.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
        }
        std::fs::write(path, out).unwrap();
    }

    fn tone(path: &Path, rate: u32, seconds: f32) {
        let frames = (rate as f32 * seconds) as usize;
        let mut samples = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let value = (i as f32 * 2.0 * std::f32::consts::PI * 440.0 / rate as f32).sin() * 0.5;
            samples.push(value);
            samples.push(-value);
        }
        write_wav(path, rate, 2, &samples);
    }

    #[test]
    fn an_aifc_labelled_in24_plays() {
        // #527: QuickTime and Core Audio label 24-bit big-endian PCM `in24`,
        // which symphonia 0.5 refuses on its own.
        let frames = 2_205_u32;
        let mut comm = Vec::new();
        comm.extend_from_slice(&2_u16.to_be_bytes());
        comm.extend_from_slice(&frames.to_be_bytes());
        comm.extend_from_slice(&24_u16.to_be_bytes());
        comm.extend_from_slice(&[0x40, 0x0E, 0xAC, 0x44, 0, 0, 0, 0, 0, 0]);
        comm.extend_from_slice(b"in24");
        comm.extend_from_slice(&[0, 0]);
        let data: Vec<u8> = (0..frames * 2).flat_map(|i| (i32::try_from(i).unwrap() << 8).to_be_bytes()[1..].to_vec()).collect();
        let mut body = b"AIFC".to_vec();
        body.extend_from_slice(b"COMM");
        body.extend_from_slice(&u32::try_from(comm.len()).unwrap().to_be_bytes());
        body.extend_from_slice(&comm);
        body.extend_from_slice(b"SSND");
        body.extend_from_slice(&u32::try_from(data.len() + 8).unwrap().to_be_bytes());
        body.extend_from_slice(&[0; 8]);
        body.extend_from_slice(&data);
        let mut file = b"FORM".to_vec();
        file.extend_from_slice(&u32::try_from(body.len()).unwrap().to_be_bytes());
        file.extend_from_slice(&body);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("issue-527-in24.aif");
        std::fs::write(&path, file).unwrap();

        // Before #527 this was "unsupported feature: aifc: Compression type
        // not implemented".
        let mut streamer = Streamer::open(&path, 44_100).unwrap();
        let played = drain(&mut streamer);
        assert!(played.len().abs_diff(frames as usize * 2) <= 2, "{} samples", played.len());
        assert!(played.iter().any(|s| *s != 0.0));
    }

    /// A stereo 16-bit AIFF of `frames` frames, the left channel a ramp and
    /// the right its inverse, with a chunk of metadata after the sound.
    fn aiff_then_metadata(path: &Path, frames: u32) {
        let mut comm = Vec::new();
        comm.extend_from_slice(&2_u16.to_be_bytes());
        comm.extend_from_slice(&frames.to_be_bytes());
        comm.extend_from_slice(&16_u16.to_be_bytes());
        comm.extend_from_slice(&[0x40, 0x0E, 0xAC, 0x44, 0, 0, 0, 0, 0, 0]);
        let mut sound = vec![0_u8; 8];
        for i in 0..frames {
            let value = i16::try_from(i * 10).unwrap();
            sound.extend_from_slice(&value.to_be_bytes());
            sound.extend_from_slice(&(-value).to_be_bytes());
        }
        let mut body = b"AIFF".to_vec();
        for (tag, data) in [(b"COMM", comm.as_slice()), (b"SSND", sound.as_slice()), (b"ID3 ", &[0x7F_u8; 8][..])] {
            body.extend_from_slice(tag);
            body.extend_from_slice(&u32::try_from(data.len()).unwrap().to_be_bytes());
            body.extend_from_slice(data);
        }
        let mut file = b"FORM".to_vec();
        file.extend_from_slice(&u32::try_from(body.len()).unwrap().to_be_bytes());
        file.extend_from_slice(&body);
        std::fs::write(path, file).unwrap();
    }

    #[test]
    fn an_aiff_ends_with_its_samples_not_with_the_chunk_after_them() {
        // symphonia 0.5.5 counts the sound chunk's eight-byte prefix as
        // samples: this file was two frames longer than it is, and the last
        // two were the header of the chunk after the sound.
        for frames in [3_u32, 2_205] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("metadata-after.aif");
            aiff_then_metadata(&path, frames);
            let mut streamer = Streamer::open(&path, 44_100).unwrap();
            assert_eq!(streamer.total_frames(), u64::from(frames));
            let played = drain(&mut streamer);
            assert_eq!(played.len(), frames as usize * 2, "{frames} frames");
            for (i, frame) in played.chunks_exact(2).enumerate() {
                let value = (i * 10) as f32 / 32_768.0;
                assert!((frame[0] - value).abs() < 1e-6 && (frame[1] + value).abs() < 1e-6, "frame {i} of {frames}");
            }
            assert_eq!(streamer.position(), u64::from(frames));
        }
    }

    #[test]
    fn a_seek_in_an_aiff_knows_where_its_samples_end() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("metadata-after.aif");
        let frames = 2_205_u64;
        aiff_then_metadata(&path, u32::try_from(frames).unwrap());
        let mut streamer = Streamer::open(&path, 44_100).unwrap();
        // The last frame is the last one handed out.
        assert_eq!(streamer.seek(frames - 1).unwrap(), frames - 1);
        let mut out = vec![0.0_f32; 64];
        assert_eq!(streamer.fill(&mut out).unwrap(), 1);
        let last = ((frames - 1) * 10) as f32 / 32_768.0;
        assert!((out[0] - last).abs() < 1e-6 && (out[1] + last).abs() < 1e-6, "{} {}", out[0], out[1]);
        assert_eq!(streamer.fill(&mut out).unwrap(), 0);
        assert!(streamer.finished());
        // Seeking to or beyond a known end clamps to it. With the old
        // length the decoder would play two frames of trailing metadata.
        for target in [frames, frames + 1] {
            assert_eq!(streamer.seek(target).unwrap(), frames);
            assert_eq!(streamer.fill(&mut out).unwrap(), 0);
            assert!(streamer.finished());
        }
    }

    #[test]
    fn a_file_at_the_device_rate_comes_back_frame_for_frame() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tone.wav");
        tone(&path, 44_100, 0.5);

        let mut streamer = Streamer::open(&path, 44_100).unwrap();
        assert_eq!(streamer.total_frames(), 22_050);

        let mut out = vec![0.0_f32; 1024];
        let mut frames = 0;
        while !streamer.finished() {
            frames += streamer.fill(&mut out).unwrap();
        }
        assert_eq!(frames, 22_050);
        // Stereo is kept: the right channel is the inverse of the left.
        assert_eq!(streamer.position(), 22_050);
    }

    #[test]
    fn a_seek_back_to_the_start_after_the_first_blocks_still_decodes() {
        // The first drag on a freshly loaded track: the worker has decoded the
        // ring's worth from the top, then the drag seeks back to 0 and fills
        // its window from there. At both a matching and a different device
        // rate, that window must hold audio.
        for device_rate in [44_100_u32, 48_000] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("tone.wav");
            tone(&path, 44_100, 1.0);
            let mut streamer = Streamer::open(&path, device_rate).unwrap();
            let mut out = vec![0.0_f32; 512];
            for _ in 0..16 {
                assert!(streamer.fill(&mut out).unwrap() > 0);
            }
            assert_eq!(streamer.seek(0).unwrap(), 0);
            let mut window = vec![0.0_f32; 8192];
            let frames = streamer.fill(&mut window).unwrap();
            assert!(
                frames > 0,
                "no audio after seeking back to 0 at {device_rate} Hz"
            );
            assert!(
                window.iter().any(|s| *s != 0.0),
                "silence after seeking back to 0 at {device_rate} Hz"
            );
        }
    }

    #[test]
    fn mp3_seeks_keep_the_sequential_audio_timeline() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("seek.mp3");
        std::fs::write(&path, include_bytes!("../tests/fixtures/seek-noise.mp3")).unwrap();
        let mut linear = Streamer::open(&path, 44_100).unwrap();
        let mut reference = vec![0.0; 44_100 * 2 * 2];
        linear.fill(&mut reference).unwrap();
        let mut seeked = Streamer::open(&path, 44_100).unwrap();
        // Include backward seeks and zero: a coarse MP3 seek can label the
        // second packet as time zero even though continuous decoding doesn't.
        for at in [0, 22_050, 11_025, 0] {
            seeked.seek(at as u64).unwrap();
            let mut samples = vec![0.0; 16_384];
            assert_eq!(seeked.fill(&mut samples).unwrap(), 8192);
            // Ignore decoder warmup and compare actual PCM, not the reported
            // position (which can agree while the audio is a packet ahead).
            let error = samples[8192..]
                .iter()
                .zip(&reference[at * 2 + 8192..at * 2 + samples.len()])
                .map(|(a, b)| (a - b).abs())
                .fold(0.0_f32, f32::max);
            assert!(error < 1e-5, "seek to {at}: PCM shifted, max error {error}");
        }
    }

    /// A LAME MP3 of a second of tone whose Info frame is in the audio's own
    /// channel mode.
    fn lame_mp3(dir: &Path) -> std::path::PathBuf {
        let wav = dir.join("tone.wav");
        tone(&wav, 44_100, 1.0);
        let mp3 = dir.join("tone.mp3");
        rbl_audio::compatibility::convert(&wav, &mp3, rbl_audio::compatibility::Format::Mp3).unwrap();
        mp3
    }

    /// The file as symphonia decodes it, interleaved stereo, with or without
    /// its declared gapless trim.
    fn symphonia_stereo_with(path: &Path, gapless: bool) -> Vec<f32> {
        let file = std::fs::File::open(path).unwrap();
        let stream = MediaSourceStream::new(Box::new(file), symphonia::core::io::MediaSourceStreamOptions::default());
        let mut format = symphonia::default::get_probe()
            .format(&Hint::new(), stream, &FormatOptions { enable_gapless: gapless, ..Default::default() }, &MetadataOptions::default())
            .unwrap()
            .format;
        let track = format.default_track().unwrap().clone();
        let mut decoder = symphonia::default::get_codecs().make(&track.codec_params, &DecoderOptions::default()).unwrap();
        let mut out = Vec::new();
        while let Ok(packet) = format.next_packet() {
            let Ok(audio) = decoder.decode(&packet) else { continue };
            let mut buffer = SampleBuffer::<f32>::new(audio.capacity() as u64, *audio.spec());
            buffer.copy_interleaved_ref(audio);
            out.extend_from_slice(buffer.samples());
        }
        out
    }

    fn drain(streamer: &mut Streamer) -> Vec<f32> {
        let mut all = Vec::new();
        let mut out = vec![0.0_f32; 1000];
        while !streamer.finished() {
            let frames = streamer.fill(&mut out).unwrap();
            all.extend_from_slice(&out[..frames * 2]);
        }
        all
    }

    #[test]
    fn an_mp3_plays_on_its_true_audio_timeline() {
        // The deck used to add the 1,152-frame rekordbox Info slot on top of
        // the untrimmed LAME delay (2,259 frames for the click fixture). It
        // now plays the file's true audio: declared LAME delay/padding trimmed,
        // no frame-map silence.
        let dir = tempfile::tempdir().unwrap();
        let mp3 = lame_mp3(dir.path());
        let raw = symphonia_stereo_with(&mp3, false);
        let true_audio = symphonia_stereo_with(&mp3, true);
        let mut streamer = Streamer::open(&mp3, 44_100).unwrap();
        let declared = streamer.total_frames();
        let played = drain(&mut streamer);
        assert_eq!(played, true_audio);
        assert!(played.len() < raw.len());
        assert_eq!(streamer.position() as usize, played.len() / 2);
        assert_eq!(declared as usize, played.len() / 2);
    }

    #[test]
    fn a_seek_into_an_mp3_lands_on_the_true_audio_timeline() {
        let dir = tempfile::tempdir().unwrap();
        let mp3 = lame_mp3(dir.path());
        let true_audio = symphonia_stereo_with(&mp3, true);
        let mut streamer = Streamer::open(&mp3, 44_100).unwrap();
        for at in [500_usize, 10_000, 0, 1152] {
            assert_eq!(streamer.seek(at as u64).unwrap(), at as u64);
            assert_eq!(streamer.next_frame(), at as u64);
            let mut out = vec![0.0_f32; 16_384];
            assert_eq!(streamer.fill(&mut out).unwrap(), 8192);
            // Past the decoder's warm-up after a seek, as the sequential
            // timeline test does: the PCM, not just the reported position.
            let from = at * 2;
            let warm = if from == 0 { 0 } else { 4096 };
            let error = out[warm..]
                .iter()
                .zip(&true_audio[from + warm..])
                .map(|(a, b)| (a - b).abs())
                .fold(0.0_f32, f32::max);
            assert!(error < 1e-5, "seek to {at}: PCM shifted, max error {error}");
            assert_eq!(streamer.position(), at as u64 + 8192);
        }
    }

    #[test]
    fn a_restarted_frame_map_does_not_drop_or_move_true_audio() {
        // The first audio frame differs in channel mode from the Info frame
        // before it and the audio after it, so rekordbox's frame map restarts
        // at the second audio frame. rbxport's decoded timeline is the file's
        // true audio either way, so no audio is dropped or delayed.
        let dir = tempfile::tempdir().unwrap();
        let mut bytes = std::fs::read(lame_mp3(dir.path())).unwrap();
        let info = bytes.windows(2).position(|w| w == [0xFF, 0xFB]).unwrap();
        let first = info + 1044 + usize::from((bytes[info + 2] >> 1) & 1);
        assert_eq!(bytes[first..first + 2], [0xFF, 0xFB]);
        // Stereo and joint stereo share their side information's layout, so
        // the frame still decodes.
        bytes[first + 3] ^= 0x40;
        let moved = dir.path().join("restart.mp3");
        std::fs::write(&moved, &bytes).unwrap();
        // Frame-map -1,152 + untrimmed delay 1,105 = -47 against true audio.
        assert_eq!(rbl_core::mpeg::rekordbox_lead_frames(&mut std::io::Cursor::new(&bytes)), -47);

        let true_audio = symphonia_stereo_with(&moved, true);
        let mut streamer = Streamer::open(&moved, 44_100).unwrap();
        let declared = streamer.total_frames();
        let played = drain(&mut streamer);
        assert_eq!(played, true_audio);
        assert_eq!(streamer.position() as usize, played.len() / 2);
        assert_eq!(declared as usize, played.len() / 2);

        for at in [0_usize, 10_000] {
            assert_eq!(streamer.seek(at as u64).unwrap(), at as u64);
            assert_eq!(streamer.next_frame(), at as u64);
            let mut out = vec![0.0_f32; 16_384];
            assert_eq!(streamer.fill(&mut out).unwrap(), 8192);
            // Even track frame 0 is a seek into the stream here, so the
            // decoder warms up after it as after any other seek.
            let warm = 4096;
            let from = at * 2;
            let error = out[warm..]
                .iter()
                .zip(&true_audio[from + warm..])
                .map(|(a, b)| (a - b).abs())
                .fold(0.0_f32, f32::max);
            assert!(error < 1e-5, "seek to {at}: PCM shifted, max error {error}");
            assert_eq!(streamer.position(), at as u64 + 8192);
        }
    }

    #[test]
    fn an_mp3_whose_info_frame_disagrees_with_its_audio_still_has_its_delay_offset() {
        // ffmpeg's Info frame says stereo over joint-stereo audio, so the
        // frame-map part is 0; rekordbox still plays the untrimmed 1,105-frame
        // encoder/decoder delay (LAME delay 576 + 529).
        let mut fixture = std::io::Cursor::new(include_bytes!("../tests/fixtures/seek-noise.mp3").to_vec());
        assert_eq!(rbl_core::mpeg::rekordbox_lead_frames(&mut fixture), 1_105);
    }

    #[test]
    fn a_damaged_mp3_packet_is_played_as_silence_in_its_place() {
        let dir = tempfile::tempdir().unwrap();
        let mp3 = lame_mp3(dir.path());
        let whole = drain(&mut Streamer::open(&mp3, 44_100).unwrap());
        // The fourth frame claims more big values than a granule holds.
        let mut bytes = std::fs::read(&mp3).unwrap();
        let mut at = bytes.windows(2).position(|w| w == [0xFF, 0xFB]).unwrap();
        for _ in 0..3 {
            at += 1044 + usize::from((bytes[at + 2] >> 1) & 1);
        }
        bytes[at + 8] = 0xFF;
        bytes[at + 9] |= 0x80;
        let damaged = dir.path().join("damaged.mp3");
        std::fs::write(&damaged, bytes).unwrap();
        let played = drain(&mut Streamer::open(&damaged, 44_100).unwrap());
        assert_eq!(played.len(), whole.len(), "a dropped packet moves everything after it");
        let tail = whole.len() - 22_050;
        assert_eq!(&played[tail..], &whole[tail..]);
    }

    #[test]
    fn a_file_at_another_rate_is_resampled_to_the_device() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tone48.wav");
        tone(&path, 48_000, 0.5);

        let mut streamer = Streamer::open(&path, 44_100).unwrap();
        // 24,000 frames at 48 kHz is 22,050 at 44.1 kHz.
        assert_eq!(streamer.total_frames(), 22_050);

        let mut out = vec![0.0_f32; 2048];
        let mut frames = 0;
        while !streamer.finished() {
            frames += streamer.fill(&mut out).unwrap();
        }
        // Exactly the length the file declares: the resampler's zero-padded
        // tail is not audio and is not handed out.
        assert_eq!(frames, 22_050);
    }

    #[test]
    fn a_seek_lands_where_it_was_asked_and_the_position_follows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tone.wav");
        tone(&path, 44_100, 2.0);

        let mut streamer = Streamer::open(&path, 44_100).unwrap();
        let landed = streamer.seek(44_100).unwrap();
        assert_eq!(landed, 44_100);

        let mut out = vec![0.0_f32; 512];
        let frames = streamer.fill(&mut out).unwrap();
        assert_eq!(frames, 256);
        // Frame-exact: the demuxer lands on a packet boundary up to 576 frames
        // early and the overshoot is decoded and dropped.
        assert_eq!(streamer.position(), 44_100 + 256);
    }

    #[test]
    fn a_seek_past_the_end_finishes_rather_than_hanging() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tone.wav");
        tone(&path, 44_100, 0.2);

        let mut streamer = Streamer::open(&path, 44_100).unwrap();
        // The end of the track, not a file that cannot be read: the WAV
        // demuxer refuses a timestamp past the length it declares, and the
        // deck used to pass that refusal on as "unsupported or unreadable
        // audio" (#843).
        let landed = streamer.seek(44_100 * 10).expect("a seek past the end lands at the end");
        assert_eq!(landed, streamer.total_frames());
        let mut out = vec![0.0_f32; 512];
        let mut guard = 0;
        while !streamer.finished() && guard < 100 {
            let _ = streamer.fill(&mut out);
            guard += 1;
        }
        assert!(streamer.finished(), "a seek past the end never finished");
    }

    fn m4a_fixture(name: &str) -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../rbl-audio/tests/fixtures").join(name)
    }

    /// Left channel of what the deck plays and the first frame over 0.2.
    fn burst_frame(played: &[f32]) -> usize {
        played.chunks(2).position(|f| f[0].abs() > 0.2).unwrap()
    }

    #[test]
    fn an_aac_m4a_plays_from_its_declared_start_to_its_declared_end() {
        // #410: the same timeline analysis and the waveform use. The first
        // burst is due at 0.5 s of the 22.05 kHz fixture.
        for (name, silence) in [
            ("clicks-22k-aac-priming.m4a", 0),
            ("clicks-22k-aac-itunes-2112.m4a", 0),
            ("clicks-22k-aac-smpb-only.m4a", 0),
            ("clicks-22k-aac-empty-edit.m4a", 5_500),
        ] {
            let mut streamer = Streamer::open(&m4a_fixture(name), 22_050).unwrap();
            assert_eq!(streamer.total_frames(), 44_100 + silence, "{name}");
            let played = drain(&mut streamer);
            assert_eq!(played.len() / 2, 44_100 + silence as usize, "{name}");
            let burst = burst_frame(&played);
            assert!((11_025 + silence as usize..=11_028 + silence as usize).contains(&burst), "{name}: {burst}");
            assert!(played[..silence as usize * 2].iter().all(|&s| s == 0.0), "{name}");
        }
    }

    #[test]
    fn a_seek_into_an_aac_m4a_lands_on_the_same_timeline() {
        for name in ["clicks-22k-aac-itunes-2112.m4a", "clicks-22k-aac-empty-edit.m4a"] {
            let path = m4a_fixture(name);
            let all = drain(&mut Streamer::open(&path, 22_050).unwrap());
            // Inside the opening silence, inside the music, and in the last packet.
            for target in [0_u64, 100, 6_000, 11_025, 20_000, 40_000] {
                let mut streamer = Streamer::open(&path, 22_050).unwrap();
                streamer.seek(target).unwrap();
                let played = drain(&mut streamer);
                assert_eq!(played, all[target as usize * 2..], "{name} from {target}");
            }
        }
    }

    #[test]
    fn a_resampled_aac_m4a_keeps_the_declared_start() {
        let mut streamer = Streamer::open(&m4a_fixture("clicks-22k-aac-itunes-2112.m4a"), 44_100).unwrap();
        assert_eq!(streamer.total_frames(), 88_200);
        let played = drain(&mut streamer);
        assert_eq!(played.len() / 2, 88_200);
        // 0.5 s at 44.1 kHz, give or take the resampler's own group delay.
        let burst = burst_frame(&played);
        assert!((22_050 - 100..=22_050 + 100).contains(&burst), "{burst}");
    }

    /// #843: a seek to or past the end of an MP3 is the end of the track, as
    /// it is for a WAV, not a file that cannot be read. symphonia's MP3
    /// demuxer finds a timestamp by scanning the frames up to it, and for one
    /// past the last frame that scan runs out of file. The deck passed that
    /// on as "unsupported or unreadable audio: end of stream", and the
    /// interface takes a deck error for a failed load and drops the track.
    #[test]
    fn a_seek_to_or_past_the_end_of_an_mp3_ends_the_track_rather_than_failing() {
        let dir = tempfile::tempdir().unwrap();
        let mp3 = lame_mp3(dir.path());
        let mut streamer = Streamer::open(&mp3, 44_100).unwrap();
        let total = streamer.total_frames();
        assert!(total > 0);
        for at in [total, total + 1, total + 44_100 * 10] {
            let landed = streamer.seek(at).unwrap_or_else(|e| panic!("a seek to {at} of {total} failed: {e}"));
            assert_eq!(landed, total, "a seek to {at} lands at the end");
            let mut out = vec![0.0_f32; 1024];
            assert_eq!(streamer.fill(&mut out).unwrap(), 0, "nothing is played past the end");
            assert!(streamer.finished(), "a seek to {at} leaves the track finished");
        }
        // PLAY on a deck that has ended seeks to 0: the whole file plays again.
        assert_eq!(streamer.seek(0).unwrap(), 0);
        assert!(!streamer.finished());
        assert_eq!(drain(&mut streamer).len(), total as usize * 2);
    }

    /// #843: only a seek at or past the known end is the end of the track. A
    /// short read while seeking to an earlier position is a damaged file and
    /// stays a decode error.
    #[test]
    fn a_short_read_before_the_end_is_still_a_decode_error() {
        let dir = tempfile::tempdir().unwrap();
        let mp3 = lame_mp3(dir.path());
        // The file has lost its tail, as a partial copy has, while its header
        // still declares the whole length. (Cut after it was opened, the deck
        // would already hold the file in memory: see `readahead.rs`.)
        std::fs::OpenOptions::new().write(true).open(&mp3).unwrap().set_len(2_000).unwrap();
        let mut streamer = Streamer::open(&mp3, 44_100).unwrap();
        let total = streamer.total_frames();
        assert!(total > 0, "the header still declares the length");
        let error = streamer.seek(total / 2).expect_err("a seek into a missing tail is not an end seek");
        assert!(matches!(error, DeckError::Decode(_)), "{error:?}");
    }

    /// A file whose reads start failing partway, as a card that is pulled or
    /// a reader that resets and stays down.
    struct FailsAfter {
        file: std::fs::File,
        at: u64,
        good: u64,
    }

    impl std::io::Read for FailsAfter {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.at >= self.good {
                return Err(std::io::Error::from_raw_os_error(5));
            }
            let room = usize::try_from(self.good - self.at).unwrap().min(buf.len());
            let n = self.file.read(&mut buf[..room])?;
            self.at += n as u64;
            Ok(n)
        }
    }

    impl std::io::Seek for FailsAfter {
        fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
            self.at = self.file.seek(pos)?;
            Ok(self.at)
        }
    }

    impl symphonia::core::io::MediaSource for FailsAfter {
        fn is_seekable(&self) -> bool {
            true
        }
        fn byte_len(&self) -> Option<u64> {
            self.file.metadata().ok().map(|m| m.len())
        }
    }

    /// `docs/plans/slow-disk.md`, cause 2: a read that failed was taken as
    /// the end of the stream, so the deck stopped as though the track had
    /// played out, and nothing said why.
    #[test]
    fn a_file_that_stops_being_readable_is_an_error_not_the_end_of_the_track() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tone.wav");
        tone(&path, 44_100, 3.0);
        let source = FailsAfter { file: std::fs::File::open(&path).unwrap(), at: 0, good: 200_000 };
        let mut streamer = Streamer::from_source(&path, Box::new(source), rbl_audio::aifc::Aifc::default(), 44_100).unwrap();
        let mut block = vec![0.0_f32; 1024];
        let mut played = 0;
        let error = loop {
            match streamer.fill(&mut block) {
                Ok(0) => panic!("the track ended after {played} frames instead of reporting the failed read"),
                Ok(frames) => played += frames,
                Err(error) => break error,
            }
        };
        assert!(matches!(&error, DeckError::TrackRead(e) if e.raw_os_error() == Some(5)), "{error:?}");
        assert!(played > 40_000, "what could be read was played first: {played} frames");
        assert!(!streamer.finished());
    }

    #[test]
    fn a_mono_file_is_played_as_stereo() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mono.wav");
        write_wav(&path, 44_100, 1, &vec![0.5_f32; 4_410]);

        let mut streamer = Streamer::open(&path, 44_100).unwrap();
        let mut out = vec![0.0_f32; 64];
        let frames = streamer.fill(&mut out).unwrap();
        assert!(frames > 0);
        // Both channels carry the same signal rather than one being silent.
        assert!((out[0] - out[1]).abs() < 1e-3, "{} vs {}", out[0], out[1]);
        assert!(out[0] > 0.4);
    }

    #[test]
    fn a_file_that_is_not_audio_is_refused_rather_than_played_as_noise() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.txt");
        std::fs::write(&path, b"this is not a wav").unwrap();
        assert!(Streamer::open(&path, 44_100).is_err());
    }
}
