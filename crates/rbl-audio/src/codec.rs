//! Decoder construction shared by every decode path.
//!
//! Symphonia 0.5.5 ships an Ogg Opus demuxer (`symphonia-format-ogg` maps an
//! `OpusHead` to `CODEC_TYPE_OPUS`) but no Opus decoder. `opus-pure` provides
//! the decoder; this wraps it in Symphonia's `Decoder` trait so analysis,
//! waveform, range export, compatibility conversion and the deck all feed it
//! the same packets and see the same raw PCM timeline (before
//! [`crate::timeline`] applies pre-skip and end trim).

use symphonia::core::audio::{AsAudioBufferRef, AudioBuffer, AudioBufferRef, Channels, Signal, SignalSpec};
use symphonia::core::codecs::{
    CodecDescriptor, CodecParameters, Decoder, DecoderOptions, FinalizeResult, CODEC_TYPE_OPUS,
};
use symphonia::core::errors::{decode_error, unsupported_error, Result};
use symphonia::core::formats::Packet;
use symphonia::core::support_codec;
use symphonia::core::units::Duration;

/// A pure-Rust Opus decoder: framing is demuxed by Symphonia's Ogg reader and
/// the packet payload is decoded by `opus-pure` at Opus's native 48 kHz.
pub struct OpusDecoder {
    params: CodecParameters,
    inner: OpusInner,
    channels: usize,
    scratch: Vec<f32>,
    buf: AudioBuffer<f32>,
}

enum OpusInner {
    Single(Box<opus_pure::OpusDecoder>),
    Multi(Box<opus_pure::OpusMSDecoder>),
}

struct OpusHead {
    channels: usize,
    output_gain_q8: i16,
    mapping_family: u8,
}

const OUTPUT_RATE: u32 = 48_000;
const MAX_OUTPUT_CHANNELS: usize = 8;

fn parse_opus_head(data: &[u8]) -> Result<OpusHead> {
    if data.len() < 19 || &data[..8] != b"OpusHead" {
        return unsupported_error("opus: invalid OpusHead identification header");
    }
    if data[8] >> 4 != 0 {
        return unsupported_error("opus: unsupported OpusHead version");
    }
    let channels = usize::from(data[9]);
    if channels == 0 || channels > MAX_OUTPUT_CHANNELS {
        return unsupported_error("opus: unsupported channel count");
    }
    let output_gain_q8 = i16::from_le_bytes([data[16], data[17]]);
    let mapping_family = data[18];
    if mapping_family == 0 {
        if channels > 2 {
            return unsupported_error("opus: mapping family 0 supports only 1 or 2 channels");
        }
    } else if mapping_family == 1 {
        if !(1..=8).contains(&channels) || data.len() < 21 + channels {
            return unsupported_error("opus: malformed OpusHead channel mapping");
        }
        let layout = opus_pure::ChannelLayout::surround(channels, mapping_family)
            .map_err(|_| symphonia::core::errors::Error::Unsupported("opus: unsupported channel layout"))?;
        let stream_count = usize::from(data[19]);
        let coupled_count = usize::from(data[20]);
        let mapping = &data[21..21 + channels];
        if stream_count != layout.nb_streams
            || coupled_count != layout.nb_coupled_streams
            || mapping != layout.mapping.as_slice()
        {
            return unsupported_error("opus: non-standard channel mapping");
        }
    } else {
        return unsupported_error("opus: unsupported channel mapping family");
    }
    Ok(OpusHead { channels, output_gain_q8, mapping_family })
}

impl OpusDecoder {
    fn make_inner(head: &OpusHead) -> Result<OpusInner> {
        let rate = i32::try_from(OUTPUT_RATE).map_err(|_| symphonia::core::errors::Error::Unsupported("opus: invalid rate"))?;
        let inner = if head.mapping_family == 0 {
            let mut decoder = opus_pure::OpusDecoder::new(rate, head.channels)
                .map_err(|_| symphonia::core::errors::Error::Unsupported("opus: decoder could not be created"))?;
            decoder.gain_q8 = i32::from(head.output_gain_q8);
            OpusInner::Single(Box::new(decoder))
        } else {
            let mut decoder = opus_pure::OpusMSDecoder::new(rate, head.channels, head.mapping_family)
                .map_err(|_| symphonia::core::errors::Error::Unsupported("opus: surround decoder could not be created"))?;
            for stream in decoder.streams_mut() {
                stream.gain_q8 = i32::from(head.output_gain_q8);
            }
            OpusInner::Multi(Box::new(decoder))
        };
        Ok(inner)
    }

    fn reset_inner(&mut self) {
        let _ = match &mut self.inner {
            OpusInner::Single(decoder) => decoder.reset_state(),
            OpusInner::Multi(decoder) => decoder.reset_state(),
        };
    }
}

impl Decoder for OpusDecoder {
    fn try_new(params: &CodecParameters, _options: &DecoderOptions) -> Result<Self> {
        if params.codec != CODEC_TYPE_OPUS {
            return unsupported_error("opus: invalid codec type");
        }
        let head = match params.extra_data.as_deref() {
            Some(data) if !data.is_empty() => parse_opus_head(data)?,
            _ => {
                let channels = params
                    .channels
                    .map_or(2, symphonia::core::audio::Channels::count);
                if channels == 0 || channels > 2 {
                    return unsupported_error("opus: headerless streams need 1 or 2 channels");
                }
                OpusHead { channels, output_gain_q8: 0, mapping_family: 0 }
            }
        };
        let channels = head.channels;
        let mut effective = params.clone();
        effective
            .for_codec(CODEC_TYPE_OPUS)
            .with_sample_rate(OUTPUT_RATE);
        if effective.channels.is_none() {
            let layout = match channels {
                1 => Channels::FRONT_LEFT,
                2 => Channels::FRONT_LEFT | Channels::FRONT_RIGHT,
                _ => return unsupported_error("opus: missing surround channel layout"),
            };
            effective.with_channels(layout);
        }
        let spec = SignalSpec::new(
            OUTPUT_RATE,
            effective.channels.unwrap_or(Channels::FRONT_LEFT | Channels::FRONT_RIGHT),
        );
        let inner = Self::make_inner(&head)?;
        let max_frames = opus_pure::MAX_PACKET_SAMPLES;
        Ok(Self {
            params: effective,
            inner,
            channels,
            scratch: vec![0.0; max_frames * channels],
            buf: AudioBuffer::new(max_frames as Duration, spec),
        })
    }

    fn reset(&mut self) {
        self.reset_inner();
        self.buf.clear();
    }

    fn supported_codecs() -> &'static [CodecDescriptor] {
        &[support_codec!(CODEC_TYPE_OPUS, "opus", "Opus")]
    }

    fn codec_params(&self) -> &CodecParameters {
        &self.params
    }

    fn decode(&mut self, packet: &Packet) -> Result<AudioBufferRef<'_>> {
        if packet.buf().is_empty() {
            self.buf.clear();
            return decode_error("opus: empty packet");
        }
        let frame_size = opus_pure::MAX_PACKET_SAMPLES;
        let produced = match &mut self.inner {
            OpusInner::Single(decoder) => decoder.decode(packet.buf(), frame_size, &mut self.scratch),
            OpusInner::Multi(decoder) => decoder.decode(packet.buf(), frame_size, &mut self.scratch),
        };
        let Ok(produced) = produced else {
            self.buf.clear();
            return decode_error("opus: packet could not be decoded");
        };
        let trim_start = usize::try_from(packet.trim_start()).unwrap_or(usize::MAX).min(produced);
        let trim_end = usize::try_from(packet.trim_end()).unwrap_or(usize::MAX).min(produced - trim_start);
        let frames = produced - trim_start - trim_end;
        self.buf.clear();
        if frames == 0 {
            return Ok(self.buf.as_audio_buffer_ref());
        }
        self.buf.render_reserved(Some(frames));
        let channels = self.channels;
        let src = &self.scratch[trim_start * channels..(trim_start + frames) * channels];
        for channel in 0..channels {
            let plane = self.buf.chan_mut(channel);
            for (index, slot) in plane.iter_mut().enumerate() {
                *slot = src[index * channels + channel];
            }
        }
        Ok(self.buf.as_audio_buffer_ref())
    }

    fn finalize(&mut self) -> FinalizeResult {
        FinalizeResult::default()
    }

    fn last_decoded(&self) -> AudioBufferRef<'_> {
        self.buf.as_audio_buffer_ref()
    }
}

/// Builds the decoder Symphonia's default registry cannot supply: its Ogg
/// reader recognizes Opus but 0.5.5 registers no Opus decoder. Everything else
/// goes through the default registry unchanged.
pub fn make_decoder(params: &CodecParameters, options: &DecoderOptions) -> Result<Box<dyn Decoder>> {
    if params.codec == CODEC_TYPE_OPUS {
        return Ok(Box::new(OpusDecoder::try_new(params, options)?));
    }
    symphonia::default::get_codecs().make(params, options)
}
