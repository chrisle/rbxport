# Audio timeline

Beats, cues and waveform columns are times on one timeline. Analysis, the
waveform, the player and range/loop export (`rbl_audio::timeline`) all start
and end a file in the same place, so a time written by one is the same sound in
the others.

| Source | Timeline |
| --- | --- |
| WAV, FLAC, AIFF, ALAC | As decoded. |
| MP3 | As rekordbox maps it (`rbl_core::mpeg`); encoder delay is **not** trimmed. |
| AAC in MP4 (`.m4a`, `.mp4`) | Starts after the declared priming, ends at the declared valid length; a leading empty edit is silence. |
| Ogg Vorbis (`.ogg`) | Ends at the final page granule; trailing overlap the decoder produces past it is trimmed. |
| Ogg Opus (`.opus`, Ogg Opus in `.ogg`) | Drops the `OpusHead` pre-skip and ends at the final page granule (`final_granule - pre_skip` valid frames). |
| Raw ADTS `.aac` | As decoded (no container to declare anything). |

## AAC in MP4

symphonia 0.5.5 decodes every packet and reads no timing from the MP4, so an
AAC file starts a whole priming late (1,024 samples from ffmpeg's encoder,
2,112 for iTunes-style files) and ends with the encoder's padding.
`rbl_core::mp4` reads what the file declares:

- `edts`/`elst`: one optional leading empty edit (`media_time` -1, silence of
  that length), then exactly one edit at rate 1.0, whose `media_time` is the
  priming and `segment_duration` the valid length. `segment_duration` is in
  the movie timescale (`mvhd`), `media_time` in the media timescale (`mdhd`);
  both are converted to sample frames, so a timescale that is not the sample
  rate is handled. The empty edit is a delay before the audio, so it is used
  only when it is no longer than the `mdhd` media duration; a longer one (or
  one with no media duration to compare with) is a damaged or hostile list
  and the whole edit list is ignored. The stream hands out accepted silence in
  chunks of at most `rbl_audio::SILENCE_CHUNK` frames, never in one buffer.
- `iTunSMPB` (`delay`, `padding`, `length`), only when there is no usable
  edit list.
- No edit list and no `iTunSMPB`: nothing is trimmed, as before. More than one
  real edit, a rate other than 1.0, a negative time other than the empty edit,
  or a priming longer than the media: the declaration is ignored, as before.

## Ogg Vorbis and Opus

Symphonia 0.5.5's Ogg demuxer (`symphonia-format-ogg`, features `ogg` and
`vorbis` in `crates/rbl-audio/Cargo.toml` and `crates/rbl-deck/Cargo.toml`)
reads Vorbis packets and an Opus `OpusHead` (for `CODEC_TYPE_OPUS`), but its
default reader does not apply pre-skip or the final granule as the stream
timeline, and it registers no Opus decoder. `rbl_audio::timeline`
(`crates/rbl-audio/src/lib.rs`) therefore delegates:
`rbl_audio::ogg::timing` (`crates/rbl-audio/src/ogg.rs`) reads the first page's
`OpusHead` pre-skip and last page granule of the logical stream, bounded by
`MAX_PAGES`, and returns the same `Timeline` struct used by AAC/MP3.

- **Vorbis**: `skip = 0`, `end = final granule`, `cut_at_end = true`. The
  Vorbis decoder's last block overlaps beyond the granule; the timeline cuts
  it off in `MonoStream`, `Streamer`, `write_range_wav` and compatibility
  conversion.
- **Opus**: `skip = OpusHead pre_skip` (scaled from 48 kHz if needed),
  `end = final granule`, `cut_at_end = true`; valid frames are
  `end - skip`. Symphonia's Ogg reader supplies the raw packets, and
  `rbl_audio::codec::make_decoder` returns `rbl_audio::codec::OpusDecoder`, a
  Symphonia `Decoder` wrapper around the pure-Rust `opus-pure` decoder. It
  applies `OpusHead` output gain and honours `packet.trim_start`/`trim_end`
  for gapless conversion. Mapping family 0 and standard family 1 layouts up
  to 8 channels are accepted; other mappings are unsupported.
- **Vorbis seek alignment**: after `Decoder::reset`, a fresh Vorbis decoder
  produces zero frames for the packet containing the seek target because its
  MDCT overlap state is gone, while the next packet matches the sequential
  decode exactly. `rbl-deck::decode::Streamer::seek` seeks at least two
  maximum Vorbis blocks (`8,192` source frames) earlier and, in
  `VorbisState::Warmup`, substitutes `packet.dur` frames of silence for that
  first packet. The normal discard path then resumes on the requested frame
  with the sequential PCM. Opus seeks stay packet-aligned; its fresh decoder
  state has a short transient but the requested frame and length are exact.

Evidence, fixtures and how to regenerate them:
[`crates/rbl-audio/tests/fixtures/README.md`](../../crates/rbl-audio/tests/fixtures/README.md).

- [OBS] on the runtime-generated 48 kHz click tracks (Ogg Vorbis and Ogg
  Opus, made with ffmpeg `libvorbis`/`libopus`), the first burst is at 0.5 s
  and the length is the declared 2.0 s (96,000 frames). Symphonia's raw Opus packet stream is 96,960
  frames for `pre_skip = 312` and final granule 96,312; Vorbis packets extend
  past the 96,000 granule. Decode, range export, compatibility conversion and
  deck playback all agree (`tests/ogg_timing.rs`, `tests/ogg_playback.rs`,
  `tests/codec_grid_matrix.rs`).
- [OBS] the existing `understated-duration-22k.ogg` fixture declares one
  second in its final granule; analysis `decode_mono`, `MonoStream`, range
  export and compatibility conversion now produce one second (44,100 frames
  after conversion to CD rate), not the six seconds held in its packets.
- [ASSUME] a container-honouring player's granule/pre-skip declaration is the
  right timeline for an Ogg file's beat grid, the same assumption as AAC
  `.m4a`.
- [UNKNOWN] whether rekordbox trims Vorbis granule overlap and Opus pre-skip
  when it builds its own grid; no rekordbox analysis of Ogg files has been
  compared.
- [UNKNOWN] rekordbox's `djmdContent.FileType` codes for Ogg Vorbis/Opus
  (extension fallback leaves them unset) and whether it writes `INITIALKEY`
  into Ogg/Opus files (key-tag writing remains MP3/AIFF/FLAC only).

AAC in MP4 evidence, fixtures and how to regenerate them:
[`crates/rbl-audio/tests/fixtures/README.md`](../../crates/rbl-audio/tests/fixtures/README.md).

- [OBS] on generated fixtures the declared timeline puts the first burst at
  0.5 s and the length at the declared 2.0 s; undeclared, it is 1,024 samples
  late.
- [ASSUME] a container-honouring player's timeline is the right one for an
  `.m4a`'s beat grid.
- [UNKNOWN] whether rekordbox trims AAC priming when it builds its own grid.
  Nothing here is inferred from rekordbox; that comparison is the missing
  evidence for #410.
- [UNKNOWN] ALAC (not trimmed: no evidence it declares priming) and HE-AAC.

MP3 keeps its non-gapless behaviour: rekordbox does not trim MP3 encoder delay
(`rbl_core::mpeg`), so neither does this. Raw ADTS AAC keeps its decoded
timeline (no container declaration), verified by
`raw_adts_aac_is_still_decoded_as_before`.
