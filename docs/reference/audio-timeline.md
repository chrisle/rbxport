# Audio timeline

Beats, cues and waveform columns are times on one timeline. Analysis, the
waveform, the player and range/loop export (`rbl_audio::timeline`) all start
and end a file in the same place, so a time written by one is the same sound in
the others.

| Source | Timeline |
| --- | --- |
| WAV, FLAC, AIFF, ALAC | As decoded. |
| MP3, LAME/Xing delay and padding declared | True audio: the declared encoder delay, decoder delay and padding are trimmed (`enable_gapless`). |
| MP3, no LAME/Xing declaration | As decoded (no declaration to trim). |
| AAC in MP4 (`.m4a`, `.mp4`) | Starts after the declared priming, ends at the declared valid length; a leading empty edit is silence. |
| Ogg Vorbis (`.ogg`) | Ends at the final page granule; trailing overlap the decoder produces past it is trimmed. |
| Ogg Opus (`.opus`, Ogg Opus in `.ogg`) | Drops the `OpusHead` pre-skip and ends at the final page granule (`final_granule - pre_skip` valid frames). |
| Raw ADTS `.aac` | As decoded (no container to declare anything). |

## MP3

symphonia's MP3 reader decodes raw frames and, with gapless support off, keeps
the encoder delay declared in the LAME tag, the decoder's own 529-sample delay
and the encoder padding. `rbl_audio` and `rbl_deck` enable
`FormatOptions::enable_gapless`, so every decode path (analysis, waveform,
deck playback and range export) trims:

- from the front: `529 + LAME delay` samples;
- from the back: `LAME padding - 529` samples (saturating at zero);
- and uses the Xing/Info frame count for the valid length.

[OBS] On the click fixture (16 mono 10 ms 1 kHz bursts on an exact 0.5 s
lattice, first at frame 0, 8.000 s, 120 BPM; the test generates it from a WAV
through the bundled LAME encoder, matching the recorded ffmpeg command
`ffmpeg -i click.wav -c:a libmp3lame -b:a 320k`, `Lavc63.1.`, mono Info frame
matching the mono audio, delay 576, padding 1440):

| decode | first click | length |
| --- | --- | --- |
| WAV (`click.wav`) | frame 0 | 352,800 |
| ffmpeg gapless / Audacity / rbxport now | frame 2 (0.05 ms) | 352,800 |
| raw symphonia / Mixxx FFmpeg (no gapless) | frame 1,107 (576 + 529 + 2) | 354,816 |
| including rekordbox's frame map (+1,152 Info slot) | frame 2,259 (51.22 ms) | raw length + 1,152 silent slot |

The trim is `1,105` samples from the front and `911` from the back for the
ffmpeg-encoded file; the test-generated LAME file declares the same 1,105
front trim and its own trailing padding. `rbl_core::mpeg::lame_delay_padding` reads the declared fields and
`LameDelayPadding::front_trim`/`back_trim` derive those two numbers. A file
with no Xing/Info/LAME declaration is left as decoded; a no-tag CBR copy of
the fixture has 308 raw frames (354,816 samples) with the first click at frame
1,107. An Info frame whose channel mode disagrees with the audio still trims
the same declared delay/padding (`seek-noise.mp3`: delay 576 + 529 = 1,105
front, 551 back, 88,200 samples, 2.000 s).

### MP3 cues and rekordbox/Mixxx timelines

A cue at a visible transient in rbxport is stored on the true-audio timeline:
for the fixture, the first click is stored at frame 2 (analysis reports the
first beat at ~0 ms), the same as the WAV. Rekordbox writes cue, beat and
waveform times on its own timeline, which adds two offsets to true audio:

1. the untrimmed encoder+decoder delay (`529 + LAME delay`, 1,105 frames for
   the fixture), because rekordbox's decoder does not gapless-trim; and
2. its frame-map lead (`rbl_core::mpeg::rekordbox_lead_frames` =
   `frame_map + delay`), +1,152 more frames when the Info frame agrees with
   the audio's channel mode, 0 when the map restarts at the audio.

So `rekordbox_lead_frames(click320.mp3)` is `1,105 + 1,152 = 2,257` frames
(51.18 ms), while for the channel-mode-mismatched fixture it is `1,105`. The
decided contract at the boundaries is:

- **rbxport in-memory index, analysis and playback:** true-audio time
  (`click320.mp3` click at frame 2).
- **`master.db` `djmdCue` rows:** rekordbox timeline, so rekordbox and a
  stick read the same stored value. `rbl-index` subtracts the track's
  `rekordbox_offset_ms` when reading/reloading cues (`51` → `0` ms for the
  click); rbxport cue edits and the analysis first-beat cue add it when
  writing (`0` → `51` ms). The index snapshot format is bumped so a cached
  copy cannot keep the old raw values.
- **Rekordbox-authored ANLZ/XML into rbxport:** their times are already on
  rekordbox's timeline and stay on that timeline in `djmdCue`; the index
  subtracts the offset when showing/playing them (`2,259` → `2` frames).
- **XML out to rekordbox:** `rbl-index::xml_export` adds
  `rekordbox_offset_ms` (`0` → `51` ms). USB ANLZ exports read the stored
  `djmdCue` values directly, already on rekordbox's timeline (`2` → `2,259`
  frames). Mixxx reading that stick applies its own FFmpeg/case-D rekordbox
  offset (`26 ms`, one 1,152-frame Info frame) and places the cue at `1,107`,
  the click on Mixxx's raw-decode timeline. Thus the stored time lands on the
  click in rbxport, rekordbox and Mixxx.

[OBS] Measured with `click320.mp3`: Audacity/ffmpeg gapless = 0 ms, Mixxx
2.5.6 FFmpeg = 25.1 ms (1,107 frames; `N60dB` span 1,099..332,311), rbxport
before this change = 51.22 ms (2,259 frames = 1,107 raw + 1,152 Info slot),
rbxport after = 0.05 ms (2 frames). Mixxx's own rekordbox offset table has
`FFmpeg`/case D = 26 ms, exactly the 1,152-frame Info-frame difference.

[OBS] The frame-map rule itself is unchanged from the 200-MP3 `PWV3`
measurement documented at the top of `crates/rbl-core/src/mpeg.rs`: 86 files
with matching Info/audio channel mode sit 1,152 samples late against raw
symphonia, 113 with a restart sit at 0. `rekordbox_lead_frames` now returns
that frame-map lead plus the raw decoder delay, i.e. the offset against true
audio.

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

Evidence, fixtures and how to regenerate them:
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
  and the length is the declared 2.0 s (96,000 frames). Symphonia's raw Opus
  packet stream is 96,960 frames for `pre_skip = 312` and final granule
  96,312; Vorbis packets extend past the 96,000 granule. Decode, range export,
  compatibility conversion and deck playback all agree (`tests/ogg_timing.rs`,
  `tests/ogg_playback.rs`, `tests/codec_grid_matrix.rs`).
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

Raw ADTS AAC keeps its decoded timeline (no container declaration), verified
by `raw_adts_aac_is_still_decoded_as_before`.
