//! Streaming export conversion. No source file is opened for writing.
use crate::{AudioError, Result};
use rubato::{FftFixedIn, Resampler};
use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Arc;
use symphonia::core::{
    audio::SampleBuffer,
    codecs::{
        CodecParameters, DecoderOptions, CODEC_TYPE_FLAC, CODEC_TYPE_MP3, CODEC_TYPE_OPUS,
        CODEC_TYPE_PCM_F32BE, CODEC_TYPE_PCM_F32LE, CODEC_TYPE_PCM_F64BE, CODEC_TYPE_PCM_F64LE,
        CODEC_TYPE_PCM_S16BE, CODEC_TYPE_PCM_S16LE, CODEC_TYPE_PCM_S24BE, CODEC_TYPE_PCM_S24LE,
        CODEC_TYPE_PCM_S32LE, CODEC_TYPE_VORBIS,
    },
    formats::{FormatOptions, FormatReader, Packet},
    io::{MediaSource, MediaSourceStream, MediaSourceStreamOptions},
    meta::MetadataOptions,
    probe::Hint,
};

/// Which side of a streaming conversion failed.
#[derive(Debug, thiserror::Error)]
pub enum ConversionError {
    #[error(transparent)]
    Source(#[from] AudioError),
    #[error(transparent)]
    Destination(#[from] std::io::Error),
    #[error("Compatibility conversion cancelled")]
    Cancelled,
}

type ConversionResult<T> = std::result::Result<T, ConversionError>;

pub const RATE: u32 = 44_100;
const CHUNK: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Wav,
    Aiff,
    Mp3,
}
impl Format {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Wav => "wav",
            Self::Aiff => "aiff",
            Self::Mp3 => "mp3",
        }
    }
}

/// Highest sample rate and bit depth written for maximum CDJ compatibility.
pub const MAX_RATE: u32 = 48_000;
pub const MAX_BITS: u32 = 24;

/// The container, sample rate and bit depth a conversion writes. A source
/// already within the 24-bit / 48 kHz ceiling keeps its resolution; only an
/// excessive dimension is clamped. MP3 is always 44.1 kHz at 320 kbps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub format: Format,
    pub rate: u32,
    pub bits: u32,
}

impl Target {
    pub fn new(format: Format, source_rate: Option<u32>, source_bits: Option<u32>) -> Self {
        if format == Format::Mp3 {
            return Self { format, rate: RATE, bits: 16 };
        }
        let rate = match source_rate {
            Some(rate @ (44_100 | 48_000)) => rate,
            Some(rate) if rate > MAX_RATE => MAX_RATE,
            _ => RATE,
        };
        let bits = if source_bits.is_some_and(|bits| bits > 16) { MAX_BITS } else { 16 };
        Self { format, rate, bits }
    }
    pub fn extension(self) -> &'static str { self.format.extension() }
    /// Cache and manifest key for this exact output.
    pub fn profile(self) -> String {
        match self.format {
            Format::Wav => format!("pcm{}-{}-stereo-v1", self.bits, self.rate),
            Format::Aiff => format!("pcm{}be-{}-stereo-v1", self.bits, self.rate),
            Format::Mp3 => "mp3-320-44100-stereo-v1".into(),
        }
    }
    /// Every profile a conversion can produce, for cache invalidation.
    pub fn all_profiles() -> Vec<String> {
        let mut profiles = vec!["mp3-320-44100-stereo-v1".to_owned()];
        for format in [Format::Wav, Format::Aiff] {
            for bits in [16, MAX_BITS] {
                for rate in [RATE, MAX_RATE] {
                    profiles.push(Self { format, rate, bits }.profile());
                }
            }
        }
        profiles
    }
    /// Nominal stream bitrate in kbps.
    pub fn bitrate(self) -> u32 {
        match self.format {
            Format::Wav | Format::Aiff => self.rate * self.bits * 2 / 1000,
            Format::Mp3 => 320,
        }
    }
    fn bytes_per_sample(self) -> u64 { u64::from(self.bits / 8) }
    fn header(self) -> u64 {
        match self.format {
            Format::Wav => 44,
            Format::Aiff => 54,
            Format::Mp3 => 0,
        }
    }
}

fn error(e: impl std::fmt::Display) -> AudioError {
    AudioError::Unsupported(e.to_string())
}
// Symphonia's format scan can report "unsupported" after a source read or
// seek failed. Retain the first OS error while leaving ordinary EOF alone.
struct ProbeSource {
    inner: Box<dyn MediaSource>,
    raw_error: Arc<AtomicI32>,
}

impl ProbeSource {
    fn remember_error(&self, error: &io::Error) {
        if error.kind() == io::ErrorKind::Interrupted {
            return;
        }
        if let Some(code) = error.raw_os_error() {
            let _ = self.raw_error.compare_exchange(0, code, Ordering::Relaxed, Ordering::Relaxed);
        }
    }
}

impl Read for ProbeSource {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        self.inner.read(bytes).inspect_err(|error| self.remember_error(error))
    }

    fn read_vectored(&mut self, bytes: &mut [io::IoSliceMut<'_>]) -> io::Result<usize> {
        self.inner.read_vectored(bytes).inspect_err(|error| self.remember_error(error))
    }
}

impl Seek for ProbeSource {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.inner.seek(position).inspect_err(|error| self.remember_error(error))
    }
}

impl MediaSource for ProbeSource {
    fn is_seekable(&self) -> bool { self.inner.is_seekable() }

    fn byte_len(&self) -> Option<u64> { self.inner.byte_len() }
}

struct ProbedFormat {
    reader: Box<dyn FormatReader>,
    raw_error: Arc<AtomicI32>,
}

fn observed_source_error(raw_error: &AtomicI32) -> Option<AudioError> {
    let code = raw_error.load(Ordering::Relaxed);
    (code != 0).then(|| AudioError::Io(io::Error::from_raw_os_error(code)))
}

impl ProbedFormat {
    fn next_packet(&mut self) -> Result<Option<Packet>> {
        use symphonia::core::errors::Error::IoError;

        let packet = self.reader.next_packet();
        if let Some(error) = observed_source_error(&self.raw_error) {
            return Err(error);
        }
        match packet {
            Ok(packet) => Ok(Some(packet)),
            Err(IoError(error)) if error.raw_os_error().is_some() => Err(AudioError::Io(error)),
            Err(IoError(error)) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(None),
            Err(cause) => Err(error(cause)),
        }
    }
}

pub(crate) fn open(path: &Path) -> Result<(Box<dyn FormatReader>, crate::aifc::Aifc)> {
    let (source, aifc) = crate::aifc::open(path)?;
    Ok((probe(source, path, aifc)?.reader, aifc))
}

fn open_compatibility(path: &Path) -> Result<(ProbedFormat, crate::aifc::Aifc)> {
    let (source, aifc) = crate::aifc::open(path).map_err(|cause| {
        // The AIFC alias header check synthesizes InvalidData for a sample
        // width mismatch. Storage errors carry the platform OS error.
        if cause.kind() == io::ErrorKind::InvalidData && cause.raw_os_error().is_none() {
            error(cause)
        } else {
            AudioError::Io(cause)
        }
    })?;
    let format = probe(source, path, aifc)?;
    if let Some(error) = observed_source_error(&format.raw_error) {
        return Err(error);
    }
    Ok((format, aifc))
}

fn probe(source: Box<dyn MediaSource>, path: &Path, aifc: crate::aifc::Aifc) -> Result<ProbedFormat> {
    let raw_error = Arc::new(AtomicI32::new(0));
    let source = ProbeSource { inner: source, raw_error: Arc::clone(&raw_error) };
    let stream = MediaSourceStream::new(Box::new(source), MediaSourceStreamOptions::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|s| s.to_str()) {
        hint.with_extension(ext);
    }
    let format = symphonia::default::get_probe()
        .format(
            &hint,
            stream,
            &FormatOptions {
                enable_gapless: true,
                ..Default::default()
            },
            &MetadataOptions::default(),
        )
        .map_err(|cause| {
            if let Some(error) = observed_source_error(&raw_error) {
                return error;
            }
            match cause {
                symphonia::core::errors::Error::IoError(error) if error.raw_os_error().is_some() => AudioError::Io(error),
                cause => error(aifc.describe(cause)),
            }
        })?
        .format;
    Ok(ProbedFormat { reader: format, raw_error })
}

/// Conservative common denominator for USB-capable CDJs: MP3 or integer PCM
/// WAV at any sample rate (always copied unchanged), or integer PCM AIFF,
/// mono/stereo at 44.1/48 kHz. Probe the codec, not only
/// its extension (a WAV can contain float PCM or ADPCM).
pub fn needs_conversion(path: &Path) -> Result<bool> {
    inspect(path).map(|p| !p.compatible)
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AudioProperties {
    /// M4A codec classification: 4 AAC, 6 ALAC, 0 unknown. None is an old probe/non-M4A.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mp4_file_type: Option<u16>,
    pub compatible: bool,
    pub sample_rate: Option<u32>,
    pub bit_depth: Option<u32>,
    pub channels: Option<u32>,
    pub frames: Option<u64>,
    /// Whether an MP3's frame count excludes its reported encoder delay and padding.
    /// None for other codecs and probes cached before this fact was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mp3_gapless: Option<bool>,
    /// The frame count the converter requires the decoder to produce.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversion_frames: Option<u64>,
}

impl AudioProperties {
    /// The output a conversion to `format` writes for this source.
    pub fn target(&self, format: Format) -> Target {
        Target::new(format, self.sample_rate, self.bit_depth)
    }
    /// Size of a successful PCM conversion when the input frame count is known.
    pub fn converted_pcm_bytes(&self, target: Target) -> Option<u64> {
        if target.format == Format::Mp3 { return None; }
        let rate = u64::from(self.sample_rate.filter(|rate| *rate > 0)?);
        let frames = self.conversion_frames?.checked_mul(u64::from(target.rate))? / rate;
        frames.checked_mul(2 * target.bytes_per_sample())?.checked_add(target.header())
    }
}

/// Bits per sample of the decoded source. Float PCM carries none in its
/// parameters but is wider than the 24-bit ceiling.
fn source_bits(params: &CodecParameters) -> Option<u32> {
    match params.codec {
        CODEC_TYPE_PCM_F32LE | CODEC_TYPE_PCM_F32BE | CODEC_TYPE_PCM_F64LE | CODEC_TYPE_PCM_F64BE => {
            params.bits_per_sample.or(Some(32))
        }
        _ => params.bits_per_sample,
    }
}

fn conversion_frames(params: &CodecParameters) -> Option<u64> {
    match params.codec {
        CODEC_TYPE_FLAC | CODEC_TYPE_PCM_S16LE | CODEC_TYPE_PCM_S24LE
        | CODEC_TYPE_PCM_S32LE | CODEC_TYPE_PCM_F32LE => params.n_frames,
        _ => None,
    }
}

pub fn inspect(path: &Path) -> Result<AudioProperties> {
    let (format, aifc) = open_compatibility(path)?;
    let track = format.reader.default_track().ok_or(AudioError::NoTrack)?;
    let p = &track.codec_params;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let codec_ok = match ext.as_str() {
        "mp3" => p.codec == CODEC_TYPE_MP3,
        "wav" => p.codec == CODEC_TYPE_PCM_S16LE || p.codec == CODEC_TYPE_PCM_S24LE,
        // A player reads the compression type itself, so an alias symphonia
        // is shown past (`in24` for `NONE`) is converted, not copied.
        "aif" | "aiff" => {
            !aifc.aliased && (p.codec == CODEC_TYPE_PCM_S16BE || p.codec == CODEC_TYPE_PCM_S24BE)
        }
        _ => false,
    };
    let mp4_file_type = (ext == "m4a").then_some(match p.codec {
        symphonia::core::codecs::CODEC_TYPE_ALAC => 6,
        symphonia::core::codecs::CODEC_TYPE_AAC => 4,
        _ => 0,
    });
    let mp3_gapless = (p.codec == CODEC_TYPE_MP3)
        .then_some(p.n_frames.is_some() && p.delay.is_some() && p.padding.is_some());
    // Ogg Opus reports its final granule as n_frames, which includes the
    // pre-skip; the track length is the declared granule minus the pre-skip.
    let frames = if matches!(p.codec, CODEC_TYPE_OPUS | CODEC_TYPE_VORBIS) {
        let timeline = crate::timeline(path, p.codec, p.sample_rate.unwrap_or(0));
        timeline
            .end
            .map(|end| end.saturating_sub(timeline.skip).saturating_add(timeline.silence))
            .or(p.n_frames)
    } else {
        p.n_frames
    };
    // MP3 and PCM WAV are copied byte for byte whatever their sample rate or
    // bitrate (maintainer decision on #217); only AIFF keeps the rate gate.
    let rate_ok = matches!(ext.as_str(), "mp3" | "wav") || matches!(p.sample_rate, Some(44_100 | 48_000));
    Ok(AudioProperties { mp4_file_type, compatible: codec_ok
        && rate_ok
        && p.channels.is_some_and(|c| matches!(c.count(), 1 | 2)),
        sample_rate: p.sample_rate, bit_depth: source_bits(p),
        channels: p.channels.and_then(|c| u32::try_from(c.count()).ok()), frames, mp3_gapless, conversion_frames: conversion_frames(p) })
}

struct Output {
    file: BufWriter<File>,
    target: Target,
    encoder: Option<mp3lame_encoder::Encoder>,
    bytes: Vec<u8>,
    frames: u64,
    byte_limit: Option<u64>,
    bytes_written: u64,
}
impl Output {
    fn new(path: &Path, target: Target, byte_limit: Option<u64>) -> ConversionResult<Self> {
        let format = target.format;
        // create_new also prevents accidentally overwriting a source path.
        let mut file = BufWriter::new(File::options().write(true).create_new(true).open(path)?);
        let encoder = if format == Format::Mp3 {
            use mp3lame_encoder::{Bitrate, Builder, Quality, VbrMode};
            Some(
                Builder::new()
                    .ok_or_else(|| error("cannot initialize MP3 encoder"))?
                    .with_num_channels(2)
                    .map_err(error)?
                    .with_sample_rate(RATE)
                    .map_err(error)?
                    .with_brate(Bitrate::Kbps320)
                    .map_err(error)?
                    .with_vbr_mode(VbrMode::Off)
                    .map_err(error)?
                    .with_quality(Quality::Best)
                    .map_err(error)?
                    .with_to_write_vbr_tag(true)
                    .map_err(error)?
                    .build()
                    .map_err(error)?,
            )
        } else {
            file.write_all(&vec![0; target.header() as usize])?;
            None
        };
        Ok(Self {
            file,
            target,
            encoder,
            bytes: Vec::with_capacity(16384),
            frames: 0,
            byte_limit,
            bytes_written: target.header(),
        })
    }
    fn check_bytes(byte_limit: Option<u64>, bytes_written: u64, additional: usize) -> ConversionResult<()> {
        if byte_limit.is_some_and(|limit| bytes_written.saturating_add(additional as u64) > limit) {
            return Err(ConversionError::Destination(io::Error::new(io::ErrorKind::StorageFull, "conversion exceeds internal cache limit")));
        }
        Ok(())
    }
    fn write(&mut self, left: &[f32], right: &[f32]) -> ConversionResult<()> {
        self.bytes.clear();
        if let Some(encoder) = &mut self.encoder {
            self.bytes
                .reserve(mp3lame_encoder::max_required_buffer_size(left.len()));
            encoder
                .encode_to_vec(mp3lame_encoder::DualPcm { left, right }, &mut self.bytes)
                .map_err(error)?;
        } else {
            let (overhead, message) = match self.target.format {
                Format::Wav => (36, "converted WAV exceeds the 4 GB RIFF limit"),
                Format::Aiff => (46, "converted AIFF exceeds the 4 GB FORM limit"),
                Format::Mp3 => (0, "converted PCM exceeds its container limit"),
            };
            let width = self.target.bytes_per_sample();
            if (self.frames + left.len() as u64) * 2 * width > u64::from(u32::MAX - overhead) {
                return Err(error(message).into());
            }
            let big = self.target.format == Format::Aiff;
            let scale = if self.target.bits == 24 { 8_388_608.0 } else { 32_768.0 };
            for (&l, &r) in left.iter().zip(right) {
                for sample in [l, r] {
                    let pcm = (sample.clamp(-1.0, 1.0) * scale).round().clamp(-scale, scale - 1.0) as i32;
                    let width = width as usize;
                    if big {
                        self.bytes.extend_from_slice(&pcm.to_be_bytes()[4 - width..]);
                    } else {
                        self.bytes.extend_from_slice(&pcm.to_le_bytes()[..width]);
                    }
                }
            }
        }
        Self::check_bytes(self.byte_limit, self.bytes_written, self.bytes.len())?;
        self.file.write_all(&self.bytes)?;
        self.bytes_written += self.bytes.len() as u64;
        self.frames += left.len() as u64;
        Ok(())
    }
    fn finish(mut self) -> ConversionResult<u64> {
        if self.frames == 0 {
            return Err(error("decoded no audio samples").into());
        }
        if let Some(encoder) = &mut self.encoder {
            self.bytes.clear();
            self.bytes.reserve(7200);
            encoder
                .flush_to_vec::<mp3lame_encoder::FlushGap>(&mut self.bytes)
                .map_err(error)?;
            Self::check_bytes(self.byte_limit, self.bytes_written, self.bytes.len())?;
            self.file.write_all(&self.bytes)?;
            self.bytes_written += self.bytes.len() as u64;
            // Replace the reserved Info frame with duration/delay/padding.
            self.bytes.clear();
            self.bytes.reserve(encoder.lame_tag_size());
            if encoder.lame_tag_encode_to_vec(&mut self.bytes).is_some() {
                self.file
                    .seek(SeekFrom::Start(encoder.id3v2_tag_size() as u64))?;
                self.file.write_all(&self.bytes)?;
            }
        } else {
            let width = self.target.bytes_per_sample();
            let size = u32::try_from(self.frames * 2 * width).map_err(error)?;
            let (rate, bits) = (self.target.rate, self.target.bits as u16);
            self.file.seek(SeekFrom::Start(0))?;
            match self.target.format {
                Format::Wav => {
                    self.file.write_all(b"RIFF")?;
                    self.file.write_all(&(size + 36).to_le_bytes())?;
                    self.file.write_all(b"WAVEfmt ")?;
                    self.file.write_all(&16_u32.to_le_bytes())?;
                    self.file.write_all(&1_u16.to_le_bytes())?;
                    self.file.write_all(&2_u16.to_le_bytes())?;
                    self.file.write_all(&rate.to_le_bytes())?;
                    self.file.write_all(&(rate * 2 * width as u32).to_le_bytes())?;
                    self.file.write_all(&(2 * width as u16).to_le_bytes())?;
                    self.file.write_all(&bits.to_le_bytes())?;
                    self.file.write_all(b"data")?;
                    self.file.write_all(&size.to_le_bytes())?;
                }
                Format::Aiff => {
                    let frames = u32::try_from(self.frames).map_err(error)?;
                    self.file.write_all(b"FORM")?;
                    self.file.write_all(&(size + 46).to_be_bytes())?;
                    self.file.write_all(b"AIFFCOMM")?;
                    self.file.write_all(&18_u32.to_be_bytes())?;
                    self.file.write_all(&2_u16.to_be_bytes())?;
                    self.file.write_all(&frames.to_be_bytes())?;
                    self.file.write_all(&bits.to_be_bytes())?;
                    self.file.write_all(&extended_rate(rate))?;
                    self.file.write_all(b"SSND")?;
                    self.file.write_all(&(size + 8).to_be_bytes())?;
                    self.file.write_all(&0_u32.to_be_bytes())?;
                    self.file.write_all(&0_u32.to_be_bytes())?;
                }
                Format::Mp3 => return Err(error("MP3 encoder did not initialize").into()),
            }
        }
        self.file.flush()?;
        // The destination is staged on the stick: `sync_all` alone is
        // `F_FULLFSYNC` on macOS, which exFAT rejects with ENOTSUP (#283).
        rbl_core::durable::flush(self.file.get_ref())?;
        Ok(self.file.get_ref().metadata()?.len())
    }
}

/// Decode in bounded packets, resample with an anti-aliasing filter, and
/// encode to a new staging file. Any decode failure aborts publication.
/// Mono is duplicated to stereo; unsupported surround layouts are refused.
#[allow(
    clippy::too_many_lines,
    reason = "linear streaming decode and resample loop"
)]
pub fn convert(source: &Path, destination: &Path, target: Format) -> Result<u64> {
    convert_observed(source, destination, target, &mut |_, _| true)
}

/// Progress is decoded milliseconds; false cancels between audio packets.
#[allow(clippy::too_many_lines, reason = "linear streaming decode and resample loop")]
pub fn convert_observed(source: &Path, destination: &Path, target: Format, progress: &mut dyn FnMut(u64, Option<u64>) -> bool) -> Result<u64> {
    convert_observed_limited(source, destination, target, None, progress)
}

/// Limit the bytes written to a conversion staging file. The limit is checked
/// before each encoded packet is written, including the final MP3 flush.
#[allow(clippy::too_many_lines, reason = "linear streaming decode and resample loop")]
pub fn convert_observed_limited(source: &Path, destination: &Path, target: Format, byte_limit: Option<u64>, progress: &mut dyn FnMut(u64, Option<u64>) -> bool) -> Result<u64> {
    convert_observed_limited_classified(source, destination, target, byte_limit, progress).map_err(|failure| match failure {
        ConversionError::Source(error) => error,
        ConversionError::Destination(error) => AudioError::Io(error),
        ConversionError::Cancelled => error("Compatibility conversion cancelled"),
    })
}

/// Convert into the export stage while retaining which side produced an error.
pub fn convert_observed_classified(source: &Path, destination: &Path, target: Format, progress: &mut dyn FnMut(u64, Option<u64>) -> bool) -> ConversionResult<u64> {
    convert_observed_limited_classified(source, destination, target, None, progress)
}

/// Convert into a bounded stage and retain source vs destination errors.
pub fn convert_observed_limited_classified(source: &Path, destination: &Path, target: Format, byte_limit: Option<u64>, progress: &mut dyn FnMut(u64, Option<u64>) -> bool) -> ConversionResult<u64> {
    let (format, _) = open_compatibility(source)?;
    let params = &format.reader.default_track().ok_or(AudioError::NoTrack)?.codec_params;
    let target = Target::new(target, params.sample_rate, source_bits(params));
    let timeline = ogg_timeline(source, params);
    convert_probed(format, destination, target, byte_limit, progress, timeline)
}

/// Convert to an exact target, such as the one a cache key or size estimate
/// was computed for.
pub fn convert_to_target_classified(source: &Path, destination: &Path, target: Target, byte_limit: Option<u64>, progress: &mut dyn FnMut(u64, Option<u64>) -> bool) -> ConversionResult<u64> {
    let (format, _) = open_compatibility(source)?;
    let params = &format.reader.default_track().ok_or(AudioError::NoTrack)?.codec_params;
    let timeline = ogg_timeline(source, params);
    convert_probed(format, destination, target, byte_limit, progress, timeline)
}

/// Ogg codecs carry their own start/end declaration (Opus pre-skip and end
/// granule, Vorbis end granule); other formats keep symphonia's reader
/// timeline unchanged.
fn ogg_timeline(source: &Path, params: &CodecParameters) -> crate::Timeline {
    if matches!(params.codec, CODEC_TYPE_OPUS | CODEC_TYPE_VORBIS) {
        crate::timeline(source, params.codec, params.sample_rate.unwrap_or(0))
    } else {
        crate::Timeline::default()
    }
}

#[allow(clippy::too_many_lines, reason = "linear streaming decode and resample loop")]
#[allow(clippy::too_many_arguments, reason = "conversion target, limit, progress and Ogg timeline")]
fn convert_probed(mut format: ProbedFormat, destination: &Path, target: Target, byte_limit: Option<u64>, progress: &mut dyn FnMut(u64, Option<u64>) -> bool, timeline: crate::Timeline) -> ConversionResult<u64> {
    let track = format.reader.default_track().ok_or(AudioError::NoTrack)?;
    let track_id = track.id;
    let params = &track.codec_params;
    let expected_frames = conversion_frames(params);
    let rate = params
        .sample_rate
        .ok_or_else(|| error("unknown sample rate"))?;
    // Some containers (AAC in MP4) do not declare the layout up front; it is
    // then taken from the first decoded packet.
    let mut channels = params
        .channels
        .map(symphonia::core::audio::Channels::count);
    if rate == 0 {
        return Err(error("unknown sample rate").into());
    }
    let mut decoder = crate::codec::make_decoder(params, &DecoderOptions::default())
        .map_err(error)?;
    let mut output = Output::new(destination, target, byte_limit)?;
    let out_rate = target.rate;
    let mut resampler = if rate == out_rate {
        None
    } else {
        Some(FftFixedIn::<f32>::new(rate as usize, out_rate as usize, CHUNK, 2, 2).map_err(error)?)
    };
    let mut delay = resampler.as_ref().map_or(0, Resampler::output_delay);
    let mut pending = [Vec::<f32>::new(), Vec::<f32>::new()];
    let mut input_frames = 0_u64;
    let mut decoded_at = 0_u64;
    let cut_at = timeline.cut_at_end.then_some(timeline.end).flatten().unwrap_or(u64::MAX);
    loop {
        if !progress(input_frames * 1000 / u64::from(rate), expected_frames.map(|n| n * 1000 / u64::from(rate))) {
            return Err(ConversionError::Cancelled);
        }
        let Some(packet) = format.next_packet()? else {
            break;
        };
        if packet.track_id() != track_id {
            continue;
        }
        let audio = decoder.decode(&packet).map_err(error)?;
        let frame_channels = audio.spec().channels.count();
        let channels = *channels.get_or_insert(frame_channels);
        if !matches!(channels, 1 | 2) {
            return Err(error("compatibility conversion requires mono or stereo audio").into());
        }
        if audio.spec().rate != rate || frame_channels != channels {
            return Err(error("audio format changed mid-track").into());
        }
        let mut samples = SampleBuffer::<f32>::new(audio.capacity() as u64, *audio.spec());
        samples.copy_interleaved_ref(audio);
        let frames = (samples.samples().len() / channels) as u64;
        let packet_start = decoded_at;
        decoded_at = decoded_at.saturating_add(frames);
        let keep_from = packet_start.max(timeline.skip);
        let keep_end = decoded_at.min(cut_at);
        if keep_end <= keep_from {
            continue;
        }
        let skipped = (keep_from - packet_start) as usize;
        let kept = (keep_end - keep_from) as usize;
        input_frames += kept as u64;
        for frame in samples.samples().chunks_exact(channels).skip(skipped).take(kept) {
            pending[0].push(frame[0]);
            pending[1].push(frame[channels - 1]);
        }
        if let Some(resampler) = &mut resampler {
            while pending[0].len() >= CHUNK {
                let input = [&pending[0][..CHUNK], &pending[1][..CHUNK]];
                let converted = resampler.process(&input, None).map_err(error)?;
                emit(
                    &mut output,
                    &converted,
                    &mut delay,
                    input_frames * u64::from(out_rate) / u64::from(rate),
                )?;
                for channel in &mut pending {
                    channel.drain(..CHUNK);
                }
            }
        } else {
            output.write(&pending[0], &pending[1])?;
            for channel in &mut pending {
                channel.clear();
            }
        }
    }
    if expected_frames.is_some_and(|expected| input_frames != expected) {
        return Err(error("audio ended before its declared length").into());
    }
    if let Some(resampler) = &mut resampler {
        let target_frames = input_frames * u64::from(out_rate) / u64::from(rate);
        while output.frames < target_frames {
            for channel in &mut pending {
                channel.resize(CHUNK, 0.0);
            }
            let converted = resampler.process(&pending, None).map_err(error)?;
            emit(&mut output, &converted, &mut delay, target_frames)?;
            for channel in &mut pending {
                channel.clear();
            }
        }
    }
    output.finish()
}
/// A sample rate as an IEEE 754 80-bit extended float (AIFF `COMM`).
fn extended_rate(rate: u32) -> [u8; 10] {
    let shift = rate.leading_zeros();
    let exponent = 16_383 + 31 - u16::try_from(shift).unwrap_or(0);
    let mantissa = u64::from(rate << shift) << 32;
    let mut out = [0; 10];
    out[..2].copy_from_slice(&exponent.to_be_bytes());
    out[2..].copy_from_slice(&mantissa.to_be_bytes());
    out
}

fn emit(
    output: &mut Output,
    samples: &[Vec<f32>],
    delay: &mut usize,
    target_frames: u64,
) -> ConversionResult<()> {
    let skip = (*delay).min(samples[0].len());
    *delay -= skip;
    let count = (samples[0].len() - skip).min(target_frames.saturating_sub(output.frames) as usize);
    output.write(
        &samples[0][skip..skip + count],
        &samples[1][skip..skip + count],
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    fn fixture() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/stereo-96k.flac")
    }

    #[cfg(unix)]
    const MEDIA_ERROR: i32 = 5; // EIO
    #[cfg(windows)]
    const MEDIA_ERROR: i32 = 1117; // ERROR_IO_DEVICE

    #[cfg(any(unix, windows))]
    struct UnreadableAt(io::Cursor<Vec<u8>>);

    #[cfg(any(unix, windows))]
    impl Read for UnreadableAt {
        fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            match self.0.read(bytes)? {
                0 => Err(io::Error::from_raw_os_error(MEDIA_ERROR)),
                count => Ok(count),
            }
        }
    }

    #[cfg(any(unix, windows))]
    impl Seek for UnreadableAt {
        fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
            self.0.seek(position)
        }
    }

    #[cfg(any(unix, windows))]
    impl MediaSource for UnreadableAt {
        fn is_seekable(&self) -> bool { true }

        fn byte_len(&self) -> Option<u64> { None }
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn probe_distinguishes_media_read_error_from_malformed_audio() {
        let prefix = b"unrecognised audio header".to_vec();
        let faulting = Box::new(UnreadableAt(io::Cursor::new(prefix.clone())));
        let path = Path::new("unreadable.wav");
        assert!(matches!(probe(faulting, path, crate::aifc::Aifc::default()),
            Err(AudioError::Io(error)) if error.raw_os_error() == Some(MEDIA_ERROR)));
        assert!(matches!(
            probe(Box::new(io::Cursor::new(prefix)), path, crate::aifc::Aifc::default()),
            Err(AudioError::Unsupported(_)),
        ));

        let truncated = tempfile::NamedTempFile::with_suffix(".aiff").unwrap();
        for comm_bytes in [2, 18] {
            let mut bytes = b"FORM\0\0\0\x20AIFCCOMM\0\0\0\x16".to_vec();
            bytes.extend(vec![0; comm_bytes]);
            std::fs::write(truncated.path(), bytes).unwrap();
            assert!(matches!(inspect(truncated.path()), Err(AudioError::Unsupported(_))));
        }
    }

    #[test]
    fn compatibility_treats_invalid_aifc_alias_width_as_format_error() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("invalid.aiff");
        let destination = dir.path().join("staged.wav");
        let mut bytes = b"FORM\0\0\0\x22AIFCCOMM\0\0\0\x16".to_vec();
        bytes.extend([0, 2, 0, 0, 0, 1, 0, 16]);
        bytes.extend([0; 10]);
        bytes.extend(b"in24");
        std::fs::write(&source, bytes).unwrap();

        let low_level_error = crate::aifc::open(&source).err().unwrap();
        assert_eq!(low_level_error.kind(), io::ErrorKind::InvalidData);
        assert!(matches!(inspect(&source), Err(AudioError::Unsupported(message))
            if message.contains("COMM sample width is 16 bits")));
        assert!(matches!(
            convert_observed_classified(&source, &destination, Format::Wav, &mut |_, _| true),
            Err(ConversionError::Source(AudioError::Unsupported(message)))
                if message.contains("COMM sample width is 16 bits"),
        ));
        assert!(!destination.exists());
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn conversion_preserves_source_io_after_successful_probe() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("input.wav");
        let destination = dir.path().join("staged.wav");
        let mut generated = Output::new(&source, Target::new(Format::Wav, Some(RATE), Some(16)), None).unwrap();
        let samples = vec![0.25_f32; 32 * 1024];
        generated.write(&samples, &samples).unwrap();
        generated.finish().unwrap();

        let mut bytes = std::fs::read(&source).unwrap();
        bytes.truncate(48 * 1024);
        let unreadable = Box::new(UnreadableAt(io::Cursor::new(bytes)));
        let format = probe(unreadable, &source, crate::aifc::Aifc::default()).unwrap();
        let mut decoded_audio = false;
        let result = convert_probed(format, &destination, Target::new(Format::Wav, Some(RATE), Some(16)), None, &mut |position_ms, _| {
            decoded_audio |= position_ms > 0;
            true
        }, crate::Timeline::default());
        assert!(decoded_audio, "WAV packets were decoded before the fault");
        assert!(matches!(result, Err(ConversionError::Source(AudioError::Io(error)))
            if error.raw_os_error() == Some(MEDIA_ERROR)));
    }

    #[test]
    fn classified_conversion_distinguishes_source_destination_and_cancel() {
        let scratch = tempfile::tempdir().unwrap();
        let destination = scratch.path().join("output.wav");
        let source = scratch.path().join("missing.flac");
        let convert = |source: &Path, progress: &mut dyn FnMut(u64, Option<u64>) -> bool| {
            convert_observed_classified(source, &destination, Format::Wav, progress)
        };
        assert!(matches!(convert(&source, &mut |_, _| true),
            Err(ConversionError::Source(AudioError::Io(error))) if error.kind() == std::io::ErrorKind::NotFound));
        assert!(!destination.exists());

        std::fs::write(&destination, b"keep this file").unwrap();
        assert!(matches!(convert(&fixture(), &mut |_, _| true),
            Err(ConversionError::Destination(error)) if error.kind() == std::io::ErrorKind::AlreadyExists));
        assert_eq!(std::fs::read(&destination).unwrap(), b"keep this file");

        std::fs::remove_file(&destination).unwrap();
        assert!(matches!(convert(&fixture(), &mut |_, _| false), Err(ConversionError::Cancelled)));
    }

    #[test]
    fn finished_conversion_reports_destination_write_failure() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let mut output = Output {
            file: BufWriter::new(File::open(file.path()).unwrap()),
            target: Target::new(Format::Wav, Some(RATE), Some(16)),
            encoder: None,
            bytes: Vec::new(),
            frames: 0,
            byte_limit: None,
            bytes_written: 44,
        };
        output.write(&[0.0], &[0.0]).unwrap();
        assert!(matches!(output.finish(), Err(ConversionError::Destination(_))));
        assert_eq!(std::fs::read(file.path()).unwrap(), [] as [u8; 0]);
    }

    #[test]
    fn limited_conversion_stops_before_exceeding_cache_space() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("limited.wav");
        let limit = 1024;
        let error = convert_observed_limited(&fixture(), &dest, Format::Wav, Some(limit), &mut |_, _| true).unwrap_err();
        assert!(matches!(error, AudioError::Io(ref io) if io.kind() == std::io::ErrorKind::StorageFull));
        assert!(std::fs::metadata(&dest).unwrap().len() <= limit);
    }

    #[test]
    fn flac_to_wav_preserves_stereo_and_duration_at_the_ceiling_rate() {
        let dir = tempfile::tempdir().unwrap();
        let source = fixture();
        let before = std::fs::read(&source).unwrap();
        assert!(needs_conversion(&source).unwrap());
        let dest = dir.path().join("converted.wav");
        let size = convert(&source, &dest, Format::Wav).unwrap();
        // The 24-bit / 96 kHz fixture keeps 24 bits and is clamped to 48 kHz.
        assert_eq!(size, 44 + 12000 * 6);
        assert!(!needs_conversion(&dest).unwrap());
        let bytes = std::fs::read(&dest).unwrap();
        assert_eq!(&bytes[20..24], &[1, 0, 2, 0]);
        assert_eq!(&bytes[34..36], &[24, 0]);
        let frames: Vec<_> = bytes[44..]
            .chunks_exact(6)
            .map(|b| {
                let s24 = |a: [u8; 3]| (i32::from_le_bytes([0, a[0], a[1], a[2]]) >> 8) as f32 / 8_388_608.0;
                (s24([b[0], b[1], b[2]]), s24([b[3], b[4], b[5]]))
            })
            .collect();
        // Test the signal, not just its header: no pitch change, channel swap,
        // mono downmix, or resampler delay moving cues away from their audio.
        let error = frames
            .iter()
            .enumerate()
            .skip(100)
            .take(10000)
            .map(|(i, (l, r))| {
                let t = i as f32 / MAX_RATE as f32;
                (l - 0.5 * (std::f32::consts::TAU * 440.0 * t).sin()).abs()
                    + (r - 0.25 * (std::f32::consts::TAU * 880.0 * t).sin()).abs()
            })
            .sum::<f32>()
            / 10000.0;
        assert!(error < 0.002, "resampled stereo error: {error}");
        assert_eq!(std::fs::read(source).unwrap(), before);
    }

    #[test]
    fn flac_to_mp3_is_320_kbps_and_decodes_at_cd_rate() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("converted.mp3");
        convert(&fixture(), &dest, Format::Mp3).unwrap();
        assert!(!needs_conversion(&dest).unwrap());
        let audio = crate::decode_mono(&dest, None).unwrap();
        assert_eq!(audio.sample_rate, RATE);
        assert_eq!(audio.source_channels, 2);
        assert!(audio.samples.iter().any(|s| s.abs() > 0.1));
        let bytes = std::fs::read(dest).unwrap();
        // MPEG-1 Layer III bitrate index 14 is 320 kbps (first Info frame).
        assert_eq!(bytes[2] >> 4, 14);
        assert!(bytes.windows(4).any(|w| w == b"Info"));
        assert!(audio.duration_secs() >= 0.25 && audio.duration_secs() < 0.35);
        let restored = dir.path().join("decoded.wav");
        convert(&dir.path().join("converted.mp3"), &restored, Format::Wav).unwrap();
        assert_eq!(
            std::fs::metadata(restored).unwrap().len(),
            44 + 11025 * 4,
            "LAME delay and padding must be recoverable"
        );
    }

    /// Disposable MPEG-2 low-rate MP3 (LAME's default for 32 kbps is 16 kHz and
    /// for 64 kbps is 24 kHz): one second of a 1 kHz tone.
    fn low_rate_mp3(path: &Path, rate: u32, brate: mp3lame_encoder::Bitrate) {
        use mp3lame_encoder::{Builder, FlushNoGap, MonoPcm, Quality, VbrMode};
        let mut b = Builder::new().unwrap();
        b.set_num_channels(1).unwrap();
        b.set_sample_rate(rate).unwrap();
        b.set_brate(brate).unwrap();
        b.set_vbr_mode(VbrMode::Off).unwrap();
        b.set_quality(Quality::Good).unwrap();
        let mut enc = b.build().unwrap();
        let tone: Vec<f32> = (0..rate)
            .map(|n| (std::f32::consts::TAU * 1000.0 * n as f32 / rate as f32).sin() * 0.5)
            .collect();
        let mut out = Vec::with_capacity(mp3lame_encoder::max_required_buffer_size(tone.len()));
        enc.encode_to_vec(MonoPcm(&tone), &mut out).unwrap();
        enc.flush_to_vec::<FlushNoGap>(&mut out).unwrap();
        std::fs::write(path, out).unwrap();
    }

    /// Disposable PCM WAV (16-bit mono, 1 kHz tone, one second) at any rate.
    fn tone_wav(path: &Path, rate: u32) {
        let pcm: Vec<u8> = (0..rate)
            .flat_map(|n| {
                let v = (std::f32::consts::TAU * 1000.0 * n as f32 / rate as f32).sin() * 0.5;
                ((v * 32767.0) as i16).to_le_bytes()
            })
            .collect();
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + pcm.len() as u32).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        for v in [1u16, 1] { out.extend_from_slice(&v.to_le_bytes()); }
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&(rate * 2).to_le_bytes());
        for v in [2u16, 16] { out.extend_from_slice(&v.to_le_bytes()); }
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
        out.extend_from_slice(&pcm);
        std::fs::write(path, out).unwrap();
    }

    /// Issue #217 (maintainer acceptance 2026-12-03): MP3 and WAV inputs are
    /// copied unchanged whatever their sample rate or bitrate, including the
    /// 16/24 kHz low-bitrate MP3s; other formats are still converted.
    #[test]
    fn mp3_and_wav_never_need_conversion_whatever_the_rate_or_bitrate() {
        use mp3lame_encoder::Bitrate;
        let dir = tempfile::tempdir().unwrap();
        for (name, rate, brate) in [
            ("32k-16khz", 16_000_u32, Bitrate::Kbps32),
            ("64k-24khz", 24_000, Bitrate::Kbps64),
            ("64k-44khz", 44_100, Bitrate::Kbps64),
        ] {
            let src = dir.path().join(format!("{name}.mp3"));
            low_rate_mp3(&src, rate, brate);
            let props = inspect(&src).unwrap();
            assert_eq!(props.sample_rate, Some(rate), "{name} source rate");
            assert!(props.compatible && !needs_conversion(&src).unwrap(), "{name} stays a plain copy");
        }
        for rate in [8_000_u32, 22_050, 44_100, 48_000, 96_000] {
            let src = dir.path().join(format!("tone-{rate}.wav"));
            tone_wav(&src, rate);
            assert_eq!(inspect(&src).unwrap().sample_rate, Some(rate));
            assert!(!needs_conversion(&src).unwrap(), "{rate} Hz WAV stays a plain copy");
        }
        assert!(needs_conversion(&fixture()).unwrap(), "FLAC is still converted");
    }

    #[test]
    fn flac_to_aiff_is_big_endian_pcm_at_the_ceiling_rate() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("converted.aiff");
        let size = convert(&fixture(), &dest, Format::Aiff).unwrap();
        assert_eq!(size, 54 + 12000 * 6);
        assert!(!needs_conversion(&dest).unwrap());
        let bytes = std::fs::read(&dest).unwrap();
        assert_eq!(&bytes[..12], b"FORM\0\x01\x19nAIFF");
        assert_eq!(&bytes[12..20], b"COMM\0\0\0\x12");
        assert_eq!(&bytes[20..28], &[0, 2, 0, 0, 46, 224, 0, 24]);
        assert_eq!(&bytes[28..38], &[0x40, 0x0e, 0xbb, 0x80, 0, 0, 0, 0, 0, 0]);
        assert_eq!(&bytes[38..54], b"SSND\0\x01\x19H\0\0\0\0\0\0\0\0");
        let audio = crate::decode_mono(&dest, None).unwrap();
        assert_eq!(audio.sample_rate, MAX_RATE);
        assert_eq!(audio.source_channels, 2);
        assert!(audio.samples.iter().any(|sample| sample.abs() > 0.1));
    }

    #[test]
    fn refuses_to_overwrite_source_or_accept_invalid_audio() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.flac");
        let bytes = std::fs::read(fixture()).unwrap();
        std::fs::write(&source, &bytes).unwrap();
        assert!(convert(&source, &source, Format::Wav).is_err());
        assert_eq!(std::fs::read(&source).unwrap(), bytes);
        std::fs::write(&source, &bytes[..bytes.len() / 2]).unwrap();
        assert!(convert(&source, &dir.path().join("truncated.wav"), Format::Wav).is_err());
        std::fs::write(&source, b"invalid audio").unwrap();
        assert!(convert(&source, &dir.path().join("out.wav"), Format::Wav).is_err());
    }

    /// Disposable stereo PCM WAV, 0.1 s of two tones. `float` writes IEEE float.
    fn pcm_wav(path: &Path, rate: u32, bits: u32, float: bool) -> Vec<u8> {
        let frames = rate / 10;
        let width = (bits / 8) as usize;
        let mut pcm = Vec::new();
        for n in 0..frames {
            let t = n as f32 / rate as f32;
            for v in [0.5 * (std::f32::consts::TAU * 440.0 * t).sin(), 0.25 * (std::f32::consts::TAU * 880.0 * t).sin()] {
                match (float, bits) {
                    (true, _) => pcm.extend_from_slice(&v.to_le_bytes()),
                    (false, 32) => pcm.extend_from_slice(&((v * 2_147_483_647.0) as i32).to_le_bytes()),
                    (false, _) => {
                        let scale = (1_i64 << (bits - 1)) as f32 - 1.0;
                        pcm.extend_from_slice(&((v * scale) as i32).to_le_bytes()[..width]);
                    }
                }
            }
        }
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + pcm.len() as u32).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        for v in [if float { 3u16 } else { 1 }, 2] { out.extend_from_slice(&v.to_le_bytes()); }
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&(rate * 2 * width as u32).to_le_bytes());
        for v in [2 * width as u16, bits as u16] { out.extend_from_slice(&v.to_le_bytes()); }
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
        out.extend_from_slice(&pcm);
        std::fs::write(path, out).unwrap();
        pcm
    }

    #[test]
    fn target_keeps_resolution_within_the_ceiling_and_clamps_only_the_excess() {
        let wav = |rate, bits| Target::new(Format::Wav, rate, bits);
        for (rate, bits) in [(44_100, 16), (44_100, 24), (48_000, 16), (48_000, 24)] {
            assert_eq!((wav(Some(rate), Some(bits)).rate, wav(Some(rate), Some(bits)).bits), (rate, bits));
        }
        let pair = |t: Target| (t.rate, t.bits);
        assert_eq!(pair(wav(Some(96_000), Some(24))), (48_000, 24));
        assert_eq!(pair(wav(Some(96_000), Some(16))), (48_000, 16));
        assert_eq!(pair(wav(Some(88_200), Some(24))), (48_000, 24));
        assert_eq!(pair(wav(Some(192_000), Some(32))), (48_000, 24));
        assert_eq!(pair(wav(Some(44_100), Some(32))), (44_100, 24));
        assert_eq!(pair(wav(Some(48_000), Some(32))), (48_000, 24));
        assert_eq!(pair(wav(Some(44_100), Some(20))), (44_100, 24));
        // Unknown depth (lossy sources) and unsupported low rates fall back to CD.
        assert_eq!(pair(wav(Some(32_000), None)), (44_100, 16));
        assert_eq!(pair(wav(Some(22_050), Some(8))), (44_100, 16));
        assert_eq!(pair(Target::new(Format::Aiff, Some(96_000), Some(24))), (48_000, 24));
        // MP3 output is fixed whatever the source.
        assert_eq!(pair(Target::new(Format::Mp3, Some(96_000), Some(24))), (44_100, 16));
        assert_eq!(Target::new(Format::Mp3, Some(48_000), None).profile(), "mp3-320-44100-stereo-v1");
    }

    #[test]
    fn target_profiles_name_the_exact_output_and_stay_distinct() {
        let profiles = Target::all_profiles();
        let unique: std::collections::BTreeSet<_> = profiles.iter().collect();
        assert_eq!(unique.len(), profiles.len());
        // The unchanged 16-bit 44.1 kHz outputs keep their existing keys.
        assert!(profiles.contains(&"pcm16-44100-stereo-v1".to_owned()));
        assert!(profiles.contains(&"pcm16be-44100-stereo-v1".to_owned()));
        assert!(profiles.contains(&"mp3-320-44100-stereo-v1".to_owned()));
        for (format, rate, bits) in [(Format::Wav, 48_000, 24), (Format::Wav, 44_100, 24), (Format::Aiff, 48_000, 16)] {
            let profile = Target { format, rate, bits }.profile();
            assert!(profiles.contains(&profile), "{profile}");
        }
        let ceiling = Target::new(Format::Wav, Some(96_000), Some(24));
        let cd = Target::new(Format::Wav, Some(44_100), Some(16));
        assert_ne!(ceiling.profile(), cd.profile());
        assert_eq!(Target { format: Format::Wav, rate: 48_000, bits: 24 }.bitrate(), 2304);
        assert_eq!(cd.bitrate(), 1411);
    }

    #[test]
    fn extended_rate_matches_the_aiff_encoding_of_cd_and_dat_rates() {
        assert_eq!(extended_rate(44_100), [0x40, 0x0e, 0xac, 0x44, 0, 0, 0, 0, 0, 0]);
        assert_eq!(extended_rate(48_000), [0x40, 0x0e, 0xbb, 0x80, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn supported_resolutions_inside_the_ceiling_are_preserved_sample_for_sample() {
        std::env::set_var("RB_LITE_TEST", "1");
        let dir = tempfile::tempdir().unwrap();
        for (rate, bits) in [(44_100, 16), (44_100, 24), (48_000, 16), (48_000, 24)] {
            let source = dir.path().join(format!("src-{rate}-{bits}.wav"));
            let pcm = pcm_wav(&source, rate, bits, false);
            for format in [Format::Wav, Format::Aiff] {
                let dest = dir.path().join(format!("out-{rate}-{bits}.{}", format.extension()));
                let size = convert(&source, &dest, format).unwrap();
                let properties = inspect(&dest).unwrap();
                assert_eq!((properties.sample_rate, properties.bit_depth), (Some(rate), Some(bits)), "{format:?} {rate}/{bits}");
                assert!(properties.compatible, "{format:?} {rate}/{bits}");
                let target = Target::new(format, Some(rate), Some(bits));
                assert_eq!(size, target.header() + pcm.len() as u64);
                assert_eq!(inspect(&source).unwrap().converted_pcm_bytes(target), Some(size));
                let bytes = std::fs::read(&dest).unwrap();
                let width = (bits / 8) as usize;
                let written = &bytes[target.header() as usize..];
                if format == Format::Wav {
                    assert_eq!(written, &pcm[..]);
                } else {
                    let swapped: Vec<u8> = pcm.chunks_exact(width).flat_map(|s| s.iter().rev().copied()).collect();
                    assert_eq!(written, &swapped[..]);
                }
            }
        }
    }

    #[test]
    fn sources_above_the_ceiling_are_clamped_one_dimension_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        // (source rate, source bits, float, expected rate, expected bits)
        for (rate, bits, float, want_rate, want_bits) in [
            (96_000, 24, false, 48_000, 24),
            (96_000, 16, false, 48_000, 16),
            (88_200, 24, false, 48_000, 24),
            (192_000, 24, false, 48_000, 24),
            (44_100, 32, false, 44_100, 24),
            (48_000, 32, false, 48_000, 24),
            (44_100, 32, true, 44_100, 24),
            (96_000, 32, false, 48_000, 24),
            (96_000, 32, true, 48_000, 24),
        ] {
            let source = dir.path().join(format!("src-{rate}-{bits}-{float}.wav"));
            pcm_wav(&source, rate, bits, float);
            let source_properties = inspect(&source).unwrap();
            // Float and 32-bit WAV are not copied; 96 kHz integer WAV is (#217).
            assert_eq!(source_properties.compatible, !float && bits < 32, "{rate}/{bits}/{float}");
            let dest = dir.path().join(format!("out-{rate}-{bits}-{float}.wav"));
            let size = convert(&source, &dest, Format::Wav).unwrap();
            let properties = inspect(&dest).unwrap();
            assert_eq!((properties.sample_rate, properties.bit_depth), (Some(want_rate), Some(want_bits)), "{rate}/{bits}/{float}");
            assert!(properties.compatible);
            let target = source_properties.target(Format::Wav);
            assert_eq!((target.rate, target.bits), (want_rate, want_bits));
            assert_eq!(size, source_properties.converted_pcm_bytes(target).unwrap(), "estimate must match the file");
            assert_eq!(properties.frames, Some(u64::from(want_rate / 10)));
        }
    }

    #[test]
    fn container_conversion_keeps_resolution_within_the_ceiling() {
        let dir = tempfile::tempdir().unwrap();
        // A float WAV is not copied; a 24-bit one that is at 44.1 kHz stays 24/44.1.
        let aiff = dir.path().join("hi.aiff");
        let source = dir.path().join("hi.wav");
        pcm_wav(&source, 96_000, 24, false);
        convert(&source, &aiff, Format::Aiff).unwrap();
        let properties = inspect(&aiff).unwrap();
        assert_eq!((properties.sample_rate, properties.bit_depth), (Some(48_000), Some(24)));
        let bytes = std::fs::read(&aiff).unwrap();
        assert_eq!(&bytes[26..28], &[0, 24]);
        assert_eq!(&bytes[28..38], &[0x40, 0x0e, 0xbb, 0x80, 0, 0, 0, 0, 0, 0]);
        // The FLAC fixture converts to the same target its probe reports.
        let flac = inspect(&fixture()).unwrap();
        let dest = dir.path().join("flac.wav");
        convert(&fixture(), &dest, Format::Wav).unwrap();
        let out = inspect(&dest).unwrap();
        let target = flac.target(Format::Wav);
        assert_eq!((out.sample_rate, out.bit_depth), (Some(target.rate), Some(target.bits)));
        assert!(target.rate <= MAX_RATE && target.bits <= MAX_BITS);
    }

    #[test]
    fn mp3_and_compatible_pcm_wav_are_never_converted_at_any_resolution() {
        let dir = tempfile::tempdir().unwrap();
        for (rate, bits) in [(44_100, 16), (44_100, 24), (48_000, 16), (48_000, 24), (96_000, 24), (192_000, 24)] {
            let source = dir.path().join(format!("keep-{rate}-{bits}.wav"));
            pcm_wav(&source, rate, bits, false);
            assert!(!needs_conversion(&source).unwrap(), "{rate}/{bits} WAV stays a plain copy");
        }
        let mp3 = dir.path().join("keep.mp3");
        low_rate_mp3(&mp3, 44_100, mp3lame_encoder::Bitrate::Kbps64);
        assert!(!needs_conversion(&mp3).unwrap());
    }
}
