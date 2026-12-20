//! Decoding for analysis.
//!
//! Analysis wants one mono signal at a known rate, not the file's own layout.
//! Decoding is the expensive step, so it happens once and every later stage
//! reads the same buffer.

#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    reason = "sample counts and durations convert between usize and f64 throughout decoding"
)]

pub mod aifc;
pub mod compatibility;

use std::path::Path;

use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::DecoderOptions;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("unsupported or unreadable audio: {0}")]
    Unsupported(String),
    #[error("no audio track in the file")]
    NoTrack,
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, AudioError>;

/// Mono audio at a known sample rate.
#[derive(Debug, Clone)]
pub struct Audio {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
    /// Channels in the source, before the downmix.
    pub source_channels: u16,
}

impl Audio {
    pub fn duration_secs(&self) -> f64 {
        if self.sample_rate == 0 {
            return 0.0;
        }
        self.samples.len() as f64 / f64::from(self.sample_rate)
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }
}

/// Decodes a file to mono `f32`.
///
/// `max_secs` bounds the work: tempo and key are stable well before a whole
/// long mix is decoded, and an unbounded decode is how a 2-hour file becomes a
/// memory problem. A caller that needs the rest of the file as well, without
/// holding it, reads it from a [`MonoStream`] instead.
///
/// A decode that stops before the end of the file returns why
/// ([`MonoStream::take_failure`]) rather than the frames before the stop.
pub fn decode_mono(path: &Path, max_secs: Option<f64>) -> Result<Audio> {
    let mut stream = MonoStream::open(path)?;
    let cap = max_secs.map(|s| (s * f64::from(stream.sample_rate())) as usize);
    let mut samples: Vec<f32> = Vec::with_capacity(cap.unwrap_or(0).min(1 << 24));
    while let Some(chunk) = stream.next_chunk() {
        samples.extend_from_slice(chunk);
        if let Some(cap) = cap {
            if samples.len() >= cap {
                samples.truncate(cap);
                break;
            }
        }
    }

    if let Some(failure) = stream.take_failure() {
        return Err(failure);
    }
    if samples.is_empty() {
        return Err(AudioError::Unsupported("decoded no samples".into()));
    }

    Ok(Audio { samples, sample_rate: stream.sample_rate(), source_channels: stream.source_channels() })
}

/// A file decoded to mono `f32` one packet at a time.
///
/// What [`decode_mono`] collects into one buffer, for a caller that wants
/// to keep only part of it: the analysis keeps the first half hour for the
/// tempo and key and only folds the rest into the waveform, so a two-hour
/// mix is drawn to its end without its samples all being held at once.
///
/// [`MonoStream::next_chunk`] returns `None` both at the end of the file and
/// where decoding stopped before it. A caller that keeps what it was handed
/// as the whole file asks [`MonoStream::take_failure`] once it has `None`.
pub struct MonoStream {
    format: Box<dyn symphonia::core::formats::FormatReader>,
    decoder: Box<dyn symphonia::core::codecs::Decoder>,
    track_id: u32,
    sample_rate: u32,
    source_channels: u16,
    buffer: Option<SampleBuffer<f32>>,
    mono: Vec<f32>,
    /// The same frames as 16-bit stereo: see [`MonoStream::next_frames`].
    stereo: Vec<[i16; 2]>,
    /// Frames of silence still to hand out before the first decoded one.
    /// See [`timeline`].
    silence: u64,
    /// Decoded frames still to drop from the front: an MP3's frames that
    /// rekordbox does not map, or an AAC track's declared priming.
    skip: u64,
    /// Decoded frames still to hand out, when the container declares where
    /// the music ends: an AAC track's valid length.
    remaining: Option<u64>,
    /// How many frames the container says the file holds, lead included,
    /// when it says.
    expected: Option<u64>,
    /// How many frames the container declares the track holds, in the
    /// track's own time base, when it declares. Not for raw ADTS, whose
    /// count symphonia estimates from the file's size.
    declared: Option<u64>,
    /// The duration of the track's packets read so far, in the same base.
    read: u64,
    /// Why the stream stopped before the end of the file, when it did.
    failure: Option<AudioError>,
    /// Whether any packet has decoded: a file none of whose packets does is
    /// not a track of silence.
    decoded: bool,
}

/// Whether `error`, returned by a decoder for one packet, means that packet
/// is damaged and decoding may go on with the next one: a decode error, or an
/// I/O error when the decoder reads past the packet's end [DOC: symphonia-core
/// 0.5.5 `Decoder::decode`: "the packet is undecodeable and should be
/// discarded. Decoding may be continued with the next packet."]. Any other
/// error from a decoder ends the decode (a reset, which symphonia also calls
/// recoverable, comes from none of the decoders in this build). Analysis, the
/// deck and a range export all ask this, so a damaged packet is silence in all
/// three.
pub fn damaged_packet(error: &symphonia::core::errors::Error) -> bool {
    matches!(error, symphonia::core::errors::Error::DecodeError(_) | symphonia::core::errors::Error::IoError(_))
}

/// The most frames of opening silence [`MonoStream`] hands out in one chunk:
/// about a second and a half at 44.1 kHz, a few packets' worth.
pub const SILENCE_CHUNK: usize = 1 << 16;

/// Where a file's timeline starts and ends against the frames symphonia
/// decodes from it, in source-rate frames. Every time analysis writes (beats,
/// cues, waveform columns) and every time read back for audio is on this
/// timeline, so all decoding (analysis, waveform, the player's deck, a range
/// export) goes through [`timeline`] and starts and ends in the same place.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Timeline {
    /// Silence the track opens with, before the first kept decoded frame.
    pub silence: u64,
    /// Decoded frames dropped from the start.
    pub skip: u64,
    /// Where the decoded stream ends, counted from its first decoded frame,
    /// when the container says.
    pub end: Option<u64>,
    /// `end` is a declared valid length decoding stops at, not just the
    /// container's total.
    pub cut_at_end: bool,
}

impl Timeline {
    /// Decoded frames the track keeps, when the container declares a valid length.
    pub fn kept(&self) -> Option<u64> {
        self.cut_at_end.then(|| self.end.map(|end| end.saturating_sub(self.skip))).flatten()
    }
}

/// The timeline of a file whose first audio track is `codec` at `sample_rate`:
///
/// - an MP3 starts where rekordbox's does, see [`rbl_core::mpeg`];
/// - AAC in an MP4 starts after the encoder priming its edit list (or an
///   `iTunSMPB` tag) declares, and ends at the valid length it declares, with
///   a leading empty edit as silence. See [`rbl_core::mp4`]. Raw ADTS `.aac`
///   is not an MP4 and is left as decoded;
/// - anything else, ALAC included, is as decoded. ALAC carries no priming of
///   its own, and no evidence says its edit list is used the same way.
pub fn timeline(path: &Path, codec: symphonia::core::codecs::CodecType, sample_rate: u32) -> Timeline {
    use symphonia::core::codecs::{CODEC_TYPE_AAC, CODEC_TYPE_MP3};
    if codec == CODEC_TYPE_MP3 {
        let lead = std::fs::File::open(path).map_or(0, |mut file| rbl_core::mpeg::rekordbox_lead_frames(&mut file));
        return Timeline { silence: lead.max(0).unsigned_abs(), skip: lead.min(0).unsigned_abs(), ..Timeline::default() };
    }
    if codec == CODEC_TYPE_AAC {
        let timing = std::fs::File::open(path).ok().and_then(|mut file| rbl_core::mp4::aac_timing(&mut file, sample_rate));
        if let Some(t) = timing {
            return Timeline { silence: t.silence, skip: t.skip, end: t.end, cut_at_end: t.cut_at_end };
        }
    }
    Timeline::default()
}

impl MonoStream {
    /// Opens a file and its first audio track.
    pub fn open(path: &Path) -> Result<Self> {
        let (source, aifc) = aifc::open(path)?;
        Self::from_source(source, aifc, path)
    }

    /// The stream of the file at `path`, read from `source`.
    fn from_source(source: Box<dyn symphonia::core::io::MediaSource>, aifc: aifc::Aifc, path: &Path) -> Result<Self> {
        let stream = MediaSourceStream::new(source, symphonia::core::io::MediaSourceStreamOptions::default());

        let mut hint = Hint::new();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }

        let probed = symphonia::default::get_probe()
            .format(&hint, stream, &FormatOptions::default(), &MetadataOptions::default())
            .map_err(|e| AudioError::Unsupported(aifc.describe(e)))?;
        let format = probed.format;

        let track = format
            .tracks()
            .iter()
            .find(|t| t.codec_params.codec != symphonia::core::codecs::CODEC_TYPE_NULL)
            .ok_or(AudioError::NoTrack)?;
        let track_id = track.id;
        let decoder = symphonia::default::get_codecs()
            .make(&track.codec_params, &DecoderOptions::default())
            .map_err(|e| AudioError::Unsupported(e.to_string()))?;
        let sample_rate = track.codec_params.sample_rate.unwrap_or(44_100);
        let source_channels = track
            .codec_params
            .channels
            .map_or(2, |c| u16::try_from(c.count()).unwrap_or(2));
        let timeline = timeline(path, track.codec_params.codec, sample_rate);
        let expected = timeline
            .end
            .or(track.codec_params.n_frames)
            .map(|frames| frames.saturating_add(timeline.silence).saturating_sub(timeline.skip));
        // Raw ADTS has no declared length: symphonia estimates one from the
        // file's size, which bytes after the audio only raise.
        let raw_aac = track.codec_params.codec == symphonia::core::codecs::CODEC_TYPE_AAC && !is_mp4(path);
        let declared = track.codec_params.n_frames.filter(|_| !raw_aac);
        Ok(Self {
            format,
            decoder,
            track_id,
            sample_rate,
            source_channels,
            buffer: None,
            mono: Vec::new(),
            stereo: Vec::new(),
            silence: timeline.silence,
            skip: timeline.skip,
            remaining: timeline.kept(),
            expected,
            declared,
            read: 0,
            failure: None,
            decoded: false,
        })
    }

    /// How many samples the stream is expected to hand out in all, from the
    /// container's frame count; `None` when the container does not declare
    /// one. An estimate: a damaged or truncated file can end sooner.
    pub fn expected_frames(&self) -> Option<u64> {
        self.expected
    }

    /// The rate of the samples handed out so far, or the one the container
    /// declares before the first packet.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Channels in the source, before the downmix.
    pub fn source_channels(&self) -> u16 {
        self.source_channels
    }

    /// The next packet's samples, downmixed, beside the same frames as
    /// 16-bit stereo: what rekordbox's waveform analysis reads, one channel
    /// twice for a mono file and the first two of any more.
    pub fn next_frames(&mut self) -> Option<(&[f32], &[[i16; 2]])> {
        self.next_chunk()?;
        Some((&self.mono, &self.stereo))
    }

    /// The next packet's samples, downmixed; `None` at the end of the file,
    /// or where decoding stopped before it: [`MonoStream::take_failure`]
    /// then says why.
    ///
    /// symphonia's readers end the stream with an unexpected end of file
    /// [`symphonia::core::errors::end_of_stream_error`], the same error a
    /// file cut short ends with, so that still ends the stream. Any other
    /// error from `next_packet` is unrecoverable, all but a reset to a new
    /// track list, which only its Ogg reader asks for and this build does not
    /// include [DOC: symphonia-core 0.5.5 `FormatReader::next_packet`: "All
    /// other errors are unrecoverable."]. It stops the stream short when the
    /// container declares a length the packets read have not reached. Once
    /// they reach it the audio is all there, and an error from what follows
    /// ends the stream: an MP4 whose samples sit in two `mdat` boxes ends with
    /// "isomp4: overread atom" after its last one [OBS 2026-12-19, symphonia
    /// 0.5.5, generated fixture]. With no declared length there is nothing to
    /// tell a damaged file from bytes after the audio, and the stream ends
    /// there as before: raw ADTS has none, only symphonia's estimate from the
    /// file's size, which noise after the last frame raises past the frames
    /// read [OBS 2026-12-19]. A damaged packet mid-file is skipped rather than
    /// discarding what came before it.
    pub fn next_chunk(&mut self) -> Option<&[f32]> {
        use symphonia::core::errors::Error;
        if self.silence > 0 {
            // At most `SILENCE_CHUNK` frames at a time, so the opening silence
            // never needs a buffer as long as the silence itself.
            let lead = usize::try_from(self.silence.min(SILENCE_CHUNK as u64)).unwrap_or(SILENCE_CHUNK);
            self.mono.clear();
            self.mono.resize(lead, 0.0);
            self.stereo.clear();
            self.stereo.resize(lead, [0, 0]);
            self.silence -= lead as u64;
            return Some(&self.mono);
        }
        loop {
            if self.remaining == Some(0) {
                return None;
            }
            let packet = match self.format.next_packet() {
                Ok(packet) => packet,
                Err(Error::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => return None,
                Err(_) if self.declared.is_none_or(|declared| self.read >= declared) => {
                    self.remaining = Some(0);
                    return None;
                }
                Err(e) => return self.stop(e),
            };
            if packet.track_id() != self.track_id {
                continue;
            }
            self.read = self.read.saturating_add(packet.dur);
            let frames = match self.decoder.decode(&packet) {
                Ok(d) => {
                    self.decoded = true;
                    d
                }
                // A damaged packet lasts as long as it would have, in silence,
                // as it does in rekordbox: dropping it would move everything
                // after it earlier. Any other error stops the stream.
                Err(e) if damaged_packet(&e) => {
                    let silence = usize::try_from(packet.dur).unwrap_or(0);
                    self.mono.clear();
                    self.mono.resize(silence, 0.0);
                    self.stereo.clear();
                    self.stereo.resize(silence, [0, 0]);
                    if self.drop_lead() {
                        return Some(&self.mono);
                    }
                    continue;
                }
                Err(e) => return self.stop(e),
            };

            let spec = *frames.spec();
            self.sample_rate = spec.rate;
            self.source_channels = u16::try_from(spec.channels.count()).unwrap_or(2);

            let interleaved =
                self.buffer.get_or_insert_with(|| SampleBuffer::new(frames.capacity() as u64, spec));
            interleaved.copy_interleaved_ref(frames);

            let channels = spec.channels.count().max(1);
            self.mono.clear();
            self.mono.extend(interleaved.samples().chunks(channels).map(|frame| frame.iter().sum::<f32>() / channels as f32));
            self.stereo.clear();
            self.stereo.extend(
                interleaved.samples().chunks(channels).map(|frame| [to_i16(frame[0]), to_i16(*frame.get(1).unwrap_or(&frame[0]))]),
            );
            if self.drop_lead() {
                return Some(&self.mono);
            }
        }
    }

    /// Why the stream stopped before the end of the file, once
    /// [`MonoStream::next_chunk`] has returned `None`: a packet symphonia could
    /// not decode on past, or a read that failed, before the packets read
    /// reached the length the container declares. What the stream handed out
    /// is then only the start of the file. A stream in which no packet has
    /// decoded reports "decoded no samples", each time it is asked: each
    /// damaged packet was silence in its place, but none of them was the
    /// file. `None` when the reader reached its end of stream, which is also
    /// where a file cut short ends.
    pub fn take_failure(&mut self) -> Option<AudioError> {
        self.failure
            .take()
            .or_else(|| (!self.decoded).then(|| AudioError::Unsupported("decoded no samples".into())))
    }

    /// Ends the stream short of the end of the file, for good, keeping why.
    fn stop(&mut self, error: symphonia::core::errors::Error) -> Option<&[f32]> {
        self.failure = Some(match error {
            symphonia::core::errors::Error::IoError(e) => AudioError::Io(e),
            e => AudioError::Unsupported(e.to_string()),
        });
        self.remaining = Some(0);
        None
    }

    /// Drops what the start still owes from the front of `mono`, keeps no
    /// more than the declared length allows, and says whether anything is
    /// left to hand out.
    fn drop_lead(&mut self) -> bool {
        let dropped = usize::try_from(self.skip).unwrap_or(usize::MAX).min(self.mono.len());
        self.mono.drain(..dropped);
        self.stereo.drain(..dropped);
        self.skip -= dropped as u64;
        if let Some(remaining) = self.remaining.as_mut() {
            let keep = usize::try_from(*remaining).unwrap_or(usize::MAX).min(self.mono.len());
            self.mono.truncate(keep);
            self.stereo.truncate(keep);
            *remaining -= keep as u64;
        }
        !self.mono.is_empty()
    }
}

/// Whether the file at `path` is an MP4: its first box is `ftyp`.
fn is_mp4(path: &Path) -> bool {
    let mut head = [0u8; 8];
    std::fs::File::open(path).and_then(|mut file| std::io::Read::read_exact(&mut file, &mut head)).is_ok() && &head[4..] == b"ftyp"
}

/// A decoded sample as a 16-bit decode holds it: symphonia's own conversion,
/// so the frames match what decoding straight to `i16` gives.
fn to_i16(sample: f32) -> i16 {
    (sample.clamp(-1.0, 1.0) * 32_768.0) as i16
}

/// Writes the stretch of a file between `from_secs` and `to_secs` as a
/// 16-bit PCM WAV at the file's own rate and channel count: rekordbox's
/// Export Loop As WAV. Returns the frames written. Nothing is written when
/// the range holds no audio.
pub fn write_range_wav(source: &Path, from_secs: f64, to_secs: f64, out: &Path) -> Result<u64> {
    if to_secs <= from_secs || from_secs < 0.0 || !to_secs.is_finite() {
        return Err(AudioError::Unsupported("the range is empty".into()));
    }
    let file = std::fs::File::open(source)?;
    let stream = MediaSourceStream::new(Box::new(file), symphonia::core::io::MediaSourceStreamOptions::default());
    let mut hint = Hint::new();
    if let Some(ext) = source.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let probed = symphonia::default::get_probe()
        .format(&hint, stream, &FormatOptions::default(), &MetadataOptions::default())
        .map_err(|e| AudioError::Unsupported(e.to_string()))?;
    let mut format = probed.format;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != symphonia::core::codecs::CODEC_TYPE_NULL)
        .ok_or(AudioError::NoTrack)?;
    let track_id = track.id;
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|e| AudioError::Unsupported(e.to_string()))?;

    let mut sample_rate = track.codec_params.sample_rate.unwrap_or(44_100);
    let mut channels = track.codec_params.channels.map_or(2, |c| c.count().max(1));
    // Interleaved frames of the range, as `i16`.
    let mut pcm: Vec<i16> = Vec::new();
    let mut buffer: Option<SampleBuffer<f32>> = None;
    // The range is on the file's timeline (see [`timeline`]): it opens with
    // `silence`, and the decoded frames before `skip` or from the declared end
    // are not on it. A decoded frame `d` is the track's frame `d - skip + silence`.
    let timeline = timeline(source, track.codec_params.codec, sample_rate);
    let mut first = (from_secs * f64::from(sample_rate)) as u64;
    let mut last = (to_secs * f64::from(sample_rate)) as u64;
    // The silence is written once the channel count is certain: a container
    // may not declare it before the first packet is decoded.
    let mut quiet = if first < timeline.silence { (timeline.silence.min(last) - first) as usize } else { 0 };
    let kept_to = timeline.cut_at_end.then_some(timeline.end).flatten().unwrap_or(u64::MAX);
    let mut decoded_at = 0u64;
    while let Ok(packet) = format.next_packet() {
        if packet.track_id() != track_id {
            continue;
        }
        let silent: Vec<f32>;
        let samples = match decoder.decode(&packet) {
            Ok(frames) => {
                let spec = *frames.spec();
                if spec.rate != sample_rate {
                    sample_rate = spec.rate;
                    first = (from_secs * f64::from(sample_rate)) as u64;
                    last = (to_secs * f64::from(sample_rate)) as u64;
                }
                channels = spec.channels.count().max(1);
                let interleaved = buffer.get_or_insert_with(|| SampleBuffer::new(frames.capacity() as u64, spec));
                interleaved.copy_interleaved_ref(frames);
                interleaved.samples()
            }
            // A damaged packet keeps its place, in silence, as in rekordbox.
            Err(e) if damaged_packet(&e) => {
                silent = vec![0.0; usize::try_from(packet.dur).unwrap_or(0) * channels];
                &silent
            }
            Err(_) => break,
        };
        if quiet > 0 {
            pcm.resize(quiet * channels, 0);
            quiet = 0;
        }
        let count = (samples.len() / channels) as u64;
        let packet_start = decoded_at;
        decoded_at += count;
        // The decoded frames of this packet that are on the track.
        let kept_from = packet_start.max(timeline.skip);
        let kept_end = decoded_at.min(kept_to);
        if kept_end <= kept_from {
            if packet_start >= kept_to {
                break;
            }
            continue;
        }
        let on_track = |decoded: u64| decoded - timeline.skip + timeline.silence;
        let (from, to) = (on_track(kept_from), on_track(kept_end));
        if last <= from {
            break;
        }
        if to <= first {
            continue;
        }
        let take_from = (first.max(from) - from + (kept_from - packet_start)) as usize;
        let take_to = (last.min(to) - from + (kept_from - packet_start)) as usize;
        for frame in samples.chunks(channels).take(take_to).skip(take_from) {
            for &sample in frame {
                pcm.push((sample.clamp(-1.0, 1.0) * 32767.0) as i16);
            }
        }
        if to >= last {
            break;
        }
    }
    if quiet > 0 {
        pcm.resize(quiet * channels, 0);
    }
    if pcm.is_empty() {
        return Err(AudioError::Unsupported("no audio in the range".into()));
    }
    let channels_u16 = u16::try_from(channels).unwrap_or(2);
    let block_align = channels_u16 * 2;
    let data_len = u32::try_from(pcm.len() * 2).unwrap_or(u32::MAX);
    let mut bytes = Vec::with_capacity(44 + pcm.len() * 2);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16_u32.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&channels_u16.to_le_bytes());
    bytes.extend_from_slice(&sample_rate.to_le_bytes());
    bytes.extend_from_slice(&(sample_rate * u32::from(block_align)).to_le_bytes());
    bytes.extend_from_slice(&block_align.to_le_bytes());
    bytes.extend_from_slice(&16_u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    for sample in &pcm {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    std::fs::write(out, bytes)?;
    Ok((pcm.len() / channels) as u64)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::pedantic)]
mod tests {
    use super::*;

    /// Writes a 16-bit PCM WAV, so the test needs no fixture file.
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
        for s in samples {
            out.extend_from_slice(&((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
        }
        std::fs::write(path, out).unwrap();
    }

    #[test]
    fn a_range_is_written_as_a_wav_of_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("two.wav");
        // Stereo, 1000 Hz, 2 seconds: the left channel a ramp, the right zero.
        let mut samples = Vec::new();
        for i in 0..2000 {
            samples.push(i as f32 / 2000.0);
            samples.push(0.0);
        }
        write_wav(&source, 1000, 2, &samples);
        let out = dir.path().join("loop.wav");
        let frames = write_range_wav(&source, 0.5, 1.0, &out).unwrap();
        assert_eq!(frames, 500);
        let back = decode_mono(&out, None).unwrap();
        assert_eq!((back.sample_rate, back.source_channels, back.samples.len()), (1000, 2, 500));
        // The mono mix of the ramp from 0.5 s: half of 0.25.
        assert!((back.samples[0] - 0.125).abs() < 0.01, "{}", back.samples[0]);
        assert!(write_range_wav(&source, 1.0, 0.5, &out).is_err());
    }

    /// rekordbox's waveforms read both channels, so the stream hands out each
    /// chunk's frames as the file holds them beside the downmix; a mono file's
    /// one channel stands for both.
    #[test]
    fn the_frames_beside_the_downmix_are_the_files_own_stereo() {
        let dir = tempfile::tempdir().unwrap();
        let stereo = dir.path().join("stereo.wav");
        let samples: Vec<f32> = (0..2_000).flat_map(|i| [i as f32 / 4_000.0, -0.25]).collect();
        write_wav(&stereo, 8_000, 2, &samples);
        let mut stream = MonoStream::open(&stereo).unwrap();
        let mut frames = Vec::new();
        while let Some((mono, chunk)) = stream.next_frames() {
            assert_eq!(mono.len(), chunk.len());
            frames.extend_from_slice(chunk);
        }
        let written = |x: f32| (x * 32767.0) as i16;
        assert_eq!(frames.len(), 2_000);
        assert_eq!(frames[1_000], [written(0.25), written(-0.25)]);

        let mono = dir.path().join("mono.wav");
        write_wav(&mono, 8_000, 1, &[0.5; 100]);
        let mut stream = MonoStream::open(&mono).unwrap();
        let (_, chunk) = stream.next_frames().unwrap();
        assert_eq!(chunk[0], [written(0.5), written(0.5)]);
    }

    #[test]
    fn decodes_a_mono_wav() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tone.wav");
        let samples: Vec<f32> = (0..44_100)
            .map(|i| (i as f32 * 2.0 * std::f32::consts::PI * 440.0 / 44_100.0).sin() * 0.5)
            .collect();
        write_wav(&path, 44_100, 1, &samples);

        let audio = decode_mono(&path, None).unwrap();
        assert_eq!(audio.sample_rate, 44_100);
        assert_eq!(audio.source_channels, 1);
        assert!((audio.duration_secs() - 1.0).abs() < 0.01);
        // The tone should survive round-tripping through 16-bit.
        let peak = audio.samples.iter().fold(0.0_f32, |a, s| a.max(s.abs()));
        assert!((peak - 0.5).abs() < 0.01, "peak was {peak}");
    }

    #[test]
    fn a_stream_knows_its_length_before_it_is_decoded() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tone.wav");
        write_wav(&path, 8_000, 2, &vec![0.25; 2 * 12_000]);

        let mut stream = MonoStream::open(&path).unwrap();
        assert_eq!(stream.expected_frames(), Some(12_000));
        let mut handed_out = 0;
        while let Some(chunk) = stream.next_chunk() {
            handed_out += chunk.len();
        }
        assert_eq!(handed_out, 12_000, "the estimate is what the stream then hands out");
    }

    #[test]
    fn downmixes_stereo_to_mono() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stereo.wav");
        // Left +0.5, right -0.5 must cancel to silence.
        let mut samples = Vec::new();
        for _ in 0..1000 {
            samples.push(0.5);
            samples.push(-0.5);
        }
        write_wav(&path, 44_100, 2, &samples);

        let audio = decode_mono(&path, None).unwrap();
        assert_eq!(audio.source_channels, 2);
        assert_eq!(audio.samples.len(), 1000);
        let peak = audio.samples.iter().fold(0.0_f32, |a, s| a.max(s.abs()));
        assert!(peak < 0.01, "opposite channels should cancel, peak was {peak}");
    }

    #[test]
    fn respects_the_duration_cap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("long.wav");
        let samples: Vec<f32> = (0..44_100 * 10).map(|i| (i as f32 / 1000.0).sin()).collect();
        write_wav(&path, 44_100, 1, &samples);

        let audio = decode_mono(&path, Some(2.0)).unwrap();
        assert!(audio.duration_secs() <= 2.05, "got {}", audio.duration_secs());
        assert!(audio.duration_secs() >= 1.95);
    }

    #[test]
    fn a_missing_file_is_an_error() {
        assert!(decode_mono(Path::new("/definitely/not/here.wav"), None).is_err());
    }

    #[test]
    fn a_non_audio_file_is_an_error_not_a_panic() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("not-audio.wav");
        std::fs::write(&path, b"this is not a wav file at all").unwrap();
        assert!(decode_mono(&path, None).is_err());
    }

    /// Only an MP4 declares its length to the frame: raw ADTS, which
    /// symphonia only estimates, is told apart by its first box.
    #[test]
    fn an_mp4_is_told_from_raw_adts() {
        let fixture = |name: &str| Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name);
        assert!(is_mp4(&fixture("clicks-22k-aac-no-edit-list.m4a")));
        assert!(!is_mp4(&fixture("clicks-22k.aac")));
        assert!(!is_mp4(&fixture("missing.m4a")));
    }

    /// A file's bytes, then a read that fails, as a card reader's can partway
    /// through a file.
    struct FailsAtEnd(std::io::Cursor<Vec<u8>>);

    impl std::io::Read for FailsAtEnd {
        fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
            match std::io::Read::read(&mut self.0, bytes)? {
                0 => Err(std::io::Error::other("the card stopped answering")),
                count => Ok(count),
            }
        }
    }

    impl std::io::Seek for FailsAtEnd {
        fn seek(&mut self, position: std::io::SeekFrom) -> std::io::Result<u64> {
            std::io::Seek::seek(&mut self.0, position)
        }
    }

    impl symphonia::core::io::MediaSource for FailsAtEnd {
        fn is_seekable(&self) -> bool {
            true
        }

        fn byte_len(&self) -> Option<u64> {
            None
        }
    }

    /// A read that fails partway through the file stops the stream with the
    /// error, where before it ended the stream as if the file ended there.
    #[test]
    fn a_read_that_fails_partway_stops_the_stream_with_the_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tone.wav");
        write_wav(&path, 8_000, 1, &vec![0.25; 32_768]);
        let mut bytes = std::fs::read(&path).unwrap();
        // The header and half the samples.
        bytes.truncate(44 + 32_768);
        let source = Box::new(FailsAtEnd(std::io::Cursor::new(bytes)));
        let mut stream = MonoStream::from_source(source, aifc::Aifc::default(), &path).unwrap();
        let mut handed_out = 0;
        while let Some(chunk) = stream.next_chunk() {
            handed_out += chunk.len();
        }
        assert!(handed_out > 0, "the frames before the failed read are handed out");
        let failure = stream.take_failure();
        assert!(
            matches!(&failure, Some(AudioError::Io(e)) if e.to_string().contains("the card stopped answering")),
            "{failure:?}"
        );
        // Stopped for good: asked again, it neither reads nor fails again.
        assert!(stream.next_chunk().is_none());
        assert!(stream.take_failure().is_none());
    }

    /// A LAME MP3 of a second of stereo tone, joint stereo with a LAME Info
    /// frame in the same mode: the kind of file rekordbox's timeline starts a
    /// frame earlier on (#277).
    pub(crate) fn lame_mp3(dir: &Path) -> std::path::PathBuf {
        let wav = dir.join("tone.wav");
        let samples: Vec<f32> = (0..44_100)
            .flat_map(|i| {
                let v = (i as f32 * std::f32::consts::TAU * 440.0 / 44_100.0).sin() * 0.5;
                [v, v * 0.5]
            })
            .collect();
        write_wav(&wav, 44_100, 2, &samples);
        let mp3 = dir.join("tone.mp3");
        crate::compatibility::convert(&wav, &mp3, crate::compatibility::Format::Mp3).unwrap();
        mp3
    }

    /// Where an MP3's frame `index` starts, counting its Info frame as 0.
    fn frame_at(bytes: &[u8], index: usize) -> usize {
        let mut at = bytes.windows(2).position(|w| w == [0xFF, 0xFB]).unwrap();
        for _ in 0..index {
            at += 1044 + usize::from((bytes[at + 2] >> 1) & 1);
        }
        assert_eq!(&bytes[at..at + 2], &[0xFF, 0xFB]);
        at
    }

    /// The MP3 with its fourth frame claiming 511 big values in its first
    /// granule, more than a granule holds: symphonia refuses to decode it, as
    /// it does the broken frames some files open with.
    fn damaged_mp3(mp3: &Path) -> std::path::PathBuf {
        let mut bytes = std::fs::read(mp3).unwrap();
        let at = frame_at(&bytes, 3);
        // Side information: main_data_begin (9 bits), private bits (3),
        // scfsi (8), part2_3_length (12), then big_values (9).
        bytes[at + 8] = 0xFF;
        bytes[at + 9] |= 0x80;
        let damaged = mp3.with_file_name("damaged.mp3");
        std::fs::write(&damaged, bytes).unwrap();
        damaged
    }

    /// The MP3 with its first audio frame in plain stereo, where the Info
    /// frame and the rest are joint: rekordbox starts its map a frame after
    /// that one, so its timeline begins a frame into symphonia's.
    fn restarted_mp3(mp3: &Path) -> std::path::PathBuf {
        let mut bytes = std::fs::read(mp3).unwrap();
        let at = frame_at(&bytes, 1);
        bytes[at + 3] &= 0x3F;
        let restarted = mp3.with_file_name("restarted.mp3");
        std::fs::write(&restarted, bytes).unwrap();
        restarted
    }

    /// Everything `next_frames` hands out, the downmix and the stereo frames
    /// as two runs, each chunk's two views checked to be as long.
    fn frames_of(path: &Path) -> (Vec<f32>, Vec<[i16; 2]>) {
        let mut stream = MonoStream::open(path).unwrap();
        let (mut mono, mut stereo) = (Vec::new(), Vec::new());
        while let Some((chunk, frames)) = stream.next_frames() {
            assert_eq!(chunk.len(), frames.len(), "a chunk's downmix and stereo are the same frames");
            mono.extend_from_slice(chunk);
            stereo.extend_from_slice(frames);
        }
        (mono, stereo)
    }

    /// Each stereo frame is the one its downmix sample was made from: a frame
    /// out of step on a 440 Hz tone is off by thousands of times more.
    fn assert_in_step(mono: &[f32], stereo: &[[i16; 2]]) {
        assert_eq!(mono.len(), stereo.len());
        let worst = mono
            .iter()
            .zip(stereo)
            .map(|(m, [l, r])| (m - (f32::from(*l) + f32::from(*r)) / 65_536.0).abs())
            .fold(0.0_f32, f32::max);
        assert!(worst < 2.0 / 32_768.0, "{worst}");
    }

    /// The file as symphonia decodes it, mono, with nothing moved.
    fn symphonia_mono(path: &Path) -> Vec<f32> {
        let file = std::fs::File::open(path).unwrap();
        let stream = MediaSourceStream::new(Box::new(file), Default::default());
        let mut format = symphonia::default::get_probe()
            .format(&Hint::new(), stream, &FormatOptions::default(), &MetadataOptions::default())
            .unwrap()
            .format;
        let track = format.default_track().unwrap().clone();
        let mut decoder = symphonia::default::get_codecs().make(&track.codec_params, &DecoderOptions::default()).unwrap();
        let mut mono = Vec::new();
        while let Ok(packet) = format.next_packet() {
            let Ok(decoded) = decoder.decode(&packet) else { continue };
            let mut buffer = SampleBuffer::<f32>::new(decoded.capacity() as u64, *decoded.spec());
            buffer.copy_interleaved_ref(decoded);
            mono.extend(buffer.samples().chunks(2).map(|f| f.iter().sum::<f32>() / 2.0));
        }
        mono
    }

    #[test]
    fn an_mp3_is_decoded_on_rekordbox_s_timeline() {
        let dir = tempfile::tempdir().unwrap();
        let mp3 = lame_mp3(dir.path());
        assert_eq!(rbl_core::mpeg::rekordbox_lead_frames(&mut std::fs::File::open(&mp3).unwrap()), 1152);
        let raw = symphonia_mono(&mp3);
        let audio = decode_mono(&mp3, None).unwrap();
        // rekordbox plays the Info frame as a frame of silence; then the same
        // samples, a frame later.
        assert_eq!(audio.samples.len(), raw.len() + 1152);
        assert!(audio.samples[..1152].iter().all(|&s| s == 0.0));
        assert_eq!(&audio.samples[1152..], &raw[..]);
    }

    #[test]
    fn a_damaged_mp3_packet_keeps_its_place_in_silence() {
        let dir = tempfile::tempdir().unwrap();
        let mp3 = lame_mp3(dir.path());
        let whole = decode_mono(&mp3, None).unwrap().samples;
        let damaged = damaged_mp3(&mp3);
        let audio = decode_mono(&damaged, None).unwrap().samples;
        assert_eq!(audio.len(), whole.len(), "a dropped packet moves everything after it");
        // What follows the damage is where it was.
        let tail = whole.len() - 22_050;
        let drift = audio[tail..].iter().zip(&whole[tail..]).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(drift < 1e-6, "{drift}");
    }

    #[test]
    fn an_mp3_s_stereo_frames_open_with_the_silence_rekordbox_plays() {
        let dir = tempfile::tempdir().unwrap();
        let mp3 = lame_mp3(dir.path());
        let (mono, stereo) = frames_of(&mp3);
        assert_eq!(mono, decode_mono(&mp3, None).unwrap().samples);
        assert!(stereo[..1152].iter().all(|&frame| frame == [0, 0]));
        assert_in_step(&mono, &stereo);
    }

    #[test]
    fn an_mp3_s_stereo_frames_drop_what_rekordbox_does_not_play() {
        let dir = tempfile::tempdir().unwrap();
        let restarted = restarted_mp3(&lame_mp3(dir.path()));
        assert_eq!(rbl_core::mpeg::rekordbox_lead_frames(&mut std::fs::File::open(&restarted).unwrap()), -1152);
        let (mono, stereo) = frames_of(&restarted);
        assert_eq!(mono.len(), symphonia_mono(&restarted).len() - 1152);
        assert_in_step(&mono, &stereo);
    }

    #[test]
    fn a_damaged_mp3_packet_is_silence_in_the_stereo_frames_too() {
        let dir = tempfile::tempdir().unwrap();
        let mp3 = lame_mp3(dir.path());
        let (mono, stereo) = frames_of(&damaged_mp3(&mp3));
        assert_eq!(mono, decode_mono(&damaged_mp3(&mp3), None).unwrap().samples);
        assert_eq!(stereo.len(), frames_of(&mp3).1.len(), "the damaged packet keeps its place");
        // The Info frame's silence and two good frames, then the damaged one.
        assert!(stereo[3 * 1152..4 * 1152].iter().all(|&frame| frame == [0, 0]));
        assert_in_step(&mono, &stereo);
    }

    #[test]
    fn a_range_of_an_mp3_is_cut_on_rekordbox_s_timeline() {
        let dir = tempfile::tempdir().unwrap();
        let mp3 = lame_mp3(dir.path());
        let raw = symphonia_mono(&mp3);
        let out = dir.path().join("range.wav");
        // From 10 ms, inside the frame rekordbox plays as silence, to 50 ms.
        let frames = write_range_wav(&mp3, 0.01, 0.05, &out).unwrap();
        assert_eq!(frames, 2205 - 441);
        let cut = decode_mono(&out, None).unwrap().samples;
        let quiet = 1152 - 441;
        assert!(cut[..quiet].iter().all(|&s| s == 0.0));
        let drift = cut[quiet..].iter().zip(&raw).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(drift < 1e-3, "{drift}");
    }
}

pub mod legacy;
