# Missing audio formats plan: Ogg Vorbis, Opus and beyond

Date: December 15, 2026. Branch: `audio-formats` from `main` at `cbca3116`
(v1.12.0). This plan and the first milestone are independent of the MP3
decoder-offset branch.

## Outcome of this milestone

Ogg Vorbis (`.ogg`) and Ogg Opus (`.opus`) now work end to end:

- dependency and codec support;
- mono analysis, waveform streaming (`rbl_audio::MonoStream` / `decode_mono`);
- range export (`rbl_audio::write_range_wav`);
- compatibility probe/conversion (`rbl_audio::compatibility`);
- deck playback, seeking and position (`rbl_deck::decode::Streamer`);
- tag/import metadata and Vorbis-comment key/label reading (`rbl_db::import`),
  including an Opus stream carried in a `.ogg` extension (lofty sniffs the
  first Ogg page instead of trusting the extension);
- generated fixtures, decode/timeline/seek/import tests and reference docs.

Raw ADTS AAC is verified unchanged by regression test. WMA/ASF, APE, WavPack,
Musepack and DSD (DSF/DFF) are deliberately deferred (see below) and are not
added to `AUDIO_EXTENSIONS` until a decoder and timeline exist for them.

## Gap inventory

| Format | Before this branch | Evidence |
| --- | --- | --- |
| Ogg Vorbis (`.ogg`) | In `AUDIO_EXTENSIONS` and Explorer, lofty reads tags, but `rbl-audio` and `rbl-deck` enabled Symphonia without `ogg`/`vorbis`; any decode or playback failed at probe. | [OBS] `crates/rbl-audio/Cargo.toml`, `crates/rbl-deck/Cargo.toml`; understated fixture README noted no Ogg reader. |
| Ogg Opus (`.opus`, Ogg Opus in `.ogg`) | In `AUDIO_EXTENSIONS`; Symphonia 0.5.5's `symphonia-format-ogg` recognizes `OpusHead` and emits `CODEC_TYPE_OPUS` with `delay` = pre-skip, but Symphonia 0.5.5 registers no Opus decoder (`core (codec):unsupported codec`). | [OBS] probe of `symphonia-format-ogg 0.5.5` `mappings/opus.rs` and a generated `.opus` file; Symphonia's reader reported `codec=CodecType(4101) delay=Some(312) padding=Some(648) n_frames=Some(96960)` for a 2.0 s track. |
| Ogg tag fields | `rbl_db::import::keyed`/`tag_label` only took Vorbis comments for `FileType::Flac`; `field_sources` had no `Vorbis`/`Opus` arm. | [OBS] `crates/rbl-db/src/import.rs` before this change; lofty 0.22.4 has `FileType::Vorbis` and `FileType::Opus`. |
| Ogg `djmdContent.FileType` | No extension fallback; browser and info display kept empty. | [UNKNOWN] no reference rows or static parse evidence establish rekordbox codes for Ogg/Opus. Left unset in the database rather than invented; the UI now falls back to the filename extension (`OPUS`, `OGG`, `OPUS File`, `OGG File`). |
| Ogg key-tag writing | `rbl_db::key_tag` handles MP3/AIFF/FLAC only. | [UNKNOWN]/deferred: rekordbox's write path for Ogg/Opus was not audited; `format_of` returns unsupported. |
| Raw ADTS `.aac` | Already decoded by Symphonia; no container priming declaration. | [OBS] `clicks-22k.aac` still starts 1,024 samples late on its timeline (`raw_adts_aac_is_still_decoded_as_before`). |
| WMA/ASF, APE, WavPack, Musepack, DSD (DSF/DFF) | Not in `AUDIO_EXTENSIONS`; no decoder in the enabled Symphonia features (WMA/APE/WavPack/Musepack/DSD are not supported by Symphonia 0.5.5 at all). | [OBS] Symphonia 0.5.5 feature list; lofty 0.22.4 can read tags for APE/MPC/WavPack but not WMA, which is tag-only, not decode support. |

## Chosen decoder and dependency approach

### Ogg Vorbis

Enable Symphonia's existing first-party features `ogg` and `vorbis` in both
`rbl-audio` and `rbl-deck`. `symphonia-format-ogg 0.5.5` already maps Vorbis
headers, granule positions and packets, and `symphonia-codec-vorbis 0.5.5`
decodes them. No new crate or C dependency is added for Vorbis.

### Ogg Opus

Symphonia 0.5.5 has the Ogg Opus demuxer but no Opus decoder. Add
[`opus-pure`](https://crates.io/crates/opus-pure) `0.2.6` to `rbl-audio`
only:

- pure Rust, zero dependencies, no `build.rs`, no `unsafe`/FFI requirement
  in our use, and no system `libopus` or flake change;
- BSD-3-Clause (compatible with the workspace's GPL/MIT licensing split);
- decoder for RFC 6716 Opus packets (SILK, CELT, Hybrid; 8/12/16/24/48 kHz;
  mono/stereo and multistream), with RFC 8251 fixes;
- `rbl_audio::codec::OpusDecoder` wraps it in Symphonia's `Decoder` trait so
  analysis, waveform, range export, compatibility conversion and playback all
  use the same decoder factory (`rbl_audio::codec::make_decoder`). Packets
  still come from Symphonia's Ogg demuxer, so seeking and packet timestamps
  stay in one place. The wrapper honours `packet.trim_start`/`trim_end` for
  Symphonia's gapless conversion mode and applies `OpusHead` output gain.
- Mapping family 0 (mono/stereo) and standard family 1 Vorbis surround
  mappings up to 8 channels are accepted; non-standard mappings report an
  unsupported error rather than decoding with the wrong layout.

Alternative considered: `symphonia-opus 0.1.3`. It is also pure Rust and
conformant, but is built for Symphonia 0.6's `symphonia-core` and would either
require a second Symphonia version in the tree or a whole-crate upgrade from
0.5.5. `opus-pure` keeps the existing 0.5.5 demuxers and the MP3/MP4 timing
work untouched. Official libopus wrappers (`audiopus`/`opus-head-sys`) were
not used because they add C/package/link requirements that the pure-Rust
decoder avoids; this decision can be revisited if performance or codec edge
cases require libopus.

## Timeline and seeking design

`rbl_audio::timeline(path, codec, sample_rate)` in
`crates/rbl-audio/src/lib.rs` delegates Ogg codecs to
`rbl-audio/src/ogg.rs::timing`:

- Ogg page parsing is bounded (`MAX_PAGES`) and reads only page headers and
  skips bodies; it validates the first packet (`OpusHead` or Vorbis
  identification) and takes the last non-negative granule of that logical
  stream (stopping at its EOS page).
- **Ogg Vorbis**: `skip = 0`, `end = final granule`, `cut_at_end = true`.
  Vorbis decoders overlap-add one packet beyond the last granule; the declared
  granule is the end of the track, so the trailing decoded overlap is trimmed.
- **Ogg Opus**: `skip = OpusHead pre_skip` (48 kHz, converted to the decoded
  rate if needed), `end = final granule`, `cut_at_end = true`. Valid frames are
  `final_granule - pre_skip`; Symphonia's raw packet stream decodes pre-skip
  and trailing padding, and the shared timeline trims both.
- **Raw ADTS AAC** remains untouched: it has no MP4 edit list, `iTunSMPB` or
  Ogg granule declaration.

Seeking in `rbl-deck/src/decode.rs::Streamer`:

- Opus packets are independent decoders at the packet boundary; the Ogg
  demuxer seeks to the packet containing the requested frame, and the existing
  discard logic trims to the exact frame. Decoder state starts fresh after a
  seek, so there is a short transient but positions and lengths match the
  sequential timeline (covered by tests).
- Vorbis's first packet after `Decoder::reset` produces no samples because its
  MDCT overlap state was cleared, while the following packet reproduces the
  sequential PCM exactly from the next packet's timestamp. To keep playback
  aligned and exact, `Streamer` seeks at least two maximum Vorbis blocks
  (`8,192` source frames) before the target and treats the first packet after
  reset as `packet.dur` frames of silence (`VorbisState::Warmup`). The normal
  skip/discard path then resumes on the exact requested frame with the
  sequential PCM from that point onward. Pre-roll is before the target by
  construction, so the silent overlap packet is discarded before playback.

## Format scope

Supported: existing MP3, AAC in M4A, ALAC, FLAC, WAV, AIFF/AIFC PCM, raw ADTS
AAC, ADPCM (Symphonia) **plus Ogg Vorbis and Ogg Opus**.

Deferred for a later milestone, with reasons:

| Format | Why deferred | What the next milestone needs |
| --- | --- | --- |
| WMA / ASF (`.wma`, `.asf`) | Symphonia 0.5.5 has no WMA/ASF demuxer or codec; lofty has no WMA tag parser. ffmpeg here can generate `wmav1`/`wmav2` fixtures, but no decoder is in the workspace. | A vetted pure-Rust WMA/ASF decoder (or an approved C dependency), ASF demuxer, sample-rate/duration timeline, deck seek tests, tag/import support. |
| Monkey's Audio / APE (`.ape`) | No Symphonia decoder; ffmpeg build here has no APE encoder to generate fixtures cleanly (would need a separate source or committed fixture). lofty can read APE tags. | Pure-Rust APE decoder, frame/seek timeline, generated or documented fixture provenance, extension/file-type policy. |
| WavPack (`.wv`) | No Symphonia decoder; lofty tags exist; ffmpeg here can encode `wavpack`, but container/frame timing and seek behavior need their own plan. | Pure-Rust WavPack decoder, block/frame timeline, fixture generator, deck tests. |
| Musepack (`.mpc`) | No Symphonia decoder; lofty tags exist; no ffmpeg encoder here. | Pure-Rust decoder and fixture strategy (SV7/SV8), seek/gapless timeline. |
| DSD (`.dsf`, `.dff`) | No Symphonia support; DSF/DFF container parsing plus 1-bit DSD-to-PCM decimation/filter is audio-specific DSP, and this ffmpeg build has no DSD encoder for fixtures. | Define DSD sample-rate/output-rate policy and filter, add container parser, fixture strategy, analysis/playback tests. |

They stay out of `AUDIO_EXTENSIONS` and `file_type` fallback for now so an
import cannot create a row whose playback later fails. When one is added, do
not invent `djmdContent.FileType` codes without evidence; leave unset and
document `[UNKNOWN]` until reference rows establish the code.

## Milestones

1. **Done — plan and inventory**: gap inventory, dependency choice, timeline
   design, evidence markers.
2. **Done — Ogg Vorbis + Opus decode path**: enable `ogg`/`vorbis` features,
   add `opus-pure` and `rbl_audio::codec`, wire `MonoStream`, `decode_mono`,
   `write_range_wav`, `Streamer` and compatibility conversion; add
   `rbl-audio/src/ogg.rs` timeline.
3. **Done — tags/import**: lofty Vorbis/Opus tags through `field_sources`,
   `keyed`, `tag_label`; `file_type` left unset with `[UNKNOWN]`; tests for
   both fixtures.
4. **Done — timeline/seek tests and docs**: runtime-generated Ogg test
   files, analysis/range/seek/playback tests, grid alignment test, fixture
   README and `docs/reference/audio-timeline.md`.
5. **Next / deferred**: evaluate and implement WMA/ASF, APE, WavPack,
   Musepack and DSD one family at a time, each with its own decoder,
   timeline, seek tests and docs. Also decide key-tag writeback for
   Ogg/Opus and obtain rekordbox reference evidence for Ogg/Opus tag sources
   and file-type codes.

## Evidence and unknowns

- [OBS] ffmpeg 9.0.2 with `libvorbis`/`libopus` generates the Ogg test audio
  at runtime through `crates/rbl-audio/tests/support/ogg_fixtures.rs` (no Ogg
  audio is committed): the click fixtures are 48 kHz stereo 2.0 s tracks and
  the tagged fixtures are 0.25 s tones with Vorbis comments. Running the Ogg
  tests requires `ffmpeg` on PATH.
- [OBS] On the generated 48 kHz Opus fixture, ffprobe/OpusHead declares
  `pre_skip = 312` and final granule `96312` (`initial_padding=312`,
  `duration_ts=96312`), while the packets decode to `96960` frames; the track
  valid length is `96312 - 312 = 96000` frames (2.0 s).
- [OBS] On the generated 48 kHz Vorbis fixture the final granule is `96000`,
  while undecorated Symphonia packet decoding produces trailing overlap beyond
  it; `rbl_audio::timeline` cuts at the granule.
- [OBS] The existing `understated-duration-22k.ogg` fixture declares 1 s in
  its final granule while its packets cover about 6 s; with Ogg/Vorbis enabled
  our timeline and compatibility conversion now read the declared 1 s (the
  FAT sync test was updated accordingly).
- [OBS] `cargo test -p rbl-audio --test ogg_timing`,
  `cargo test -p rbl-deck --test ogg_playback`, the grid matrix and
  `rbl-db` import tests cover decode, range export, compatibility conversion,
  seeks, playback/analysis beat alignment and Vorbis comments on both Ogg
  formats.
- [ASSUME] A container-honouring player's Ogg Vorbis granule and Ogg Opus
  pre-skip/end-granule declarations are the right timeline for analysis and
  beat grids, consistent with the AAC `.m4a` decision in
  `docs/reference/audio-timeline.md`.
- [ASSUME] Rekordbox reads Ogg Vorbis/Opus tags from Vorbis comments the same
  way it does for FLAC; static ParseTag evidence only covered FLAC.
- [UNKNOWN] Whether rekordbox trims Opus pre-skip and Vorbis final-granule
  overlap when it builds its own grid; no rekordbox analysis of Ogg files was
  compared.
- [UNKNOWN] Rekordbox `djmdContent.FileType` codes for Ogg Vorbis/Opus (left
  unset in the database; the UI displays `OPUS`/`OGG` from the extension) and
  whether rekordbox's "Write the value to the ID3 tag"/key-write path writes
  `INITIALKEY` into Ogg/Opus files (key-tag writing stays unsupported there).
- [UNKNOWN] Rekordbox's exact Ogg/Opus tag extraction for fields beyond those
  covered by the import test (Vorbis comments are read via lofty; Ogg/Opus
  static `ParseTag` branches were not audited).
