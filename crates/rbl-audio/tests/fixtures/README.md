# rbl-audio test fixtures

All audio here is generated; none comes from a personal library.

## MP4/AAC timing fixtures (#410)

22,050 Hz mono click tracks: a 20 ms 1 kHz burst every 0.5 s (0.5, 1.0, 1.5 s),
2.0 s (44,100 samples) long. `make_mp4_timing_fixtures.py` regenerates the
derived files:

```sh
python3 -I make_mp4_timing_fixtures.py crates/rbl-audio/tests/fixtures
```

It needs `ffmpeg` (built and checked with 9.1, native `aac` encoder,
`Lavf63.16.100`). Variants are made by editing boxes, and a box is removed by
renaming it `free`, so no offset changes.

| File | How made | Declares |
| --- | --- | --- |
| `clicks-22k-aac-priming.m4a` | ffmpeg native AAC-LC, committed earlier; the exact command was not recorded | `elst`: one edit, `media_time` 1024, 44,100 ticks |
| `clicks-22k-aac-itunes-2112.m4a` | click track with 1,088 extra leading samples, `ffmpeg -c:a aac -b:a 16k`; `elst` rewritten, `iTunSMPB` added | `elst` `media_time` 2112, 44,100 ticks; `iTunSMPB` delay `0x840`, length `0xAC44` |
| `clicks-22k-aac-smpb-only.m4a` | the file above with `edts` renamed `free` | `iTunSMPB` only |
| `clicks-22k-aac-empty-edit.m4a` | `clicks-22k-aac-priming.m4a` with `elst` rewritten | 5,500-tick empty edit, then `media_time` 1024, 44,100 ticks |
| `clicks-22k-aac-no-edit-list.m4a` | `clicks-22k-aac-priming.m4a` with `edts` renamed `free` | nothing |
| `clicks-22k.aac` | `ffmpeg -c:a aac -b:a 16k -f adts` | raw ADTS, no boxes |
| `clicks-22k-alac.m4a` | `ffmpeg -c:a alac` | `elst` `media_time` 0, 44,100 ticks |

`stereo-96k.flac` is unrelated to #410.

### Evidence

- [OBS] ffmpeg 9.1 writes `elst` `media_time` 1024 for its native AAC encoder,
  with the 2.0 s valid length as the edit's duration; the media (`mdhd`) holds
  45 packets, 46,080 frames.
- [OBS] ffmpeg's own decode of these files honours the declaration: edit list
  and `iTunSMPB`-only files both decode to 44,100 samples with the first burst
  at 0.5 s. (Its empty-edit handling is not a reference: it drops the empty
  edit.)
- [OBS] symphonia 0.5.5 reads neither: it decodes every packet, so the first
  burst is 1,024 (or 2,112) samples late and the length is the padded one.
  Its MP4 reader passes only the `mdhd` duration on, as `n_frames`.
- [OBS] ffmpeg's ALAC writes an `elst` starting at media time 0.
- [ASSUME] a player that honours the declaration is the right timeline for a
  beat grid on an `.m4a`; `iTunSMPB` has the same `delay`/`padding`/`length`
  meaning as an edit list's start and duration, with the edit list winning
  when both are there.
- [UNKNOWN] whether rekordbox trims AAC priming (from the edit list, from
  `iTunSMPB`, or at all) when it builds its own grid. No rekordbox analysis
  of an AAC file has been compared, so this follows the file's own
  declaration only. That comparison is the missing evidence for #410.
- [UNKNOWN] ALAC: no evidence its edit list or `iTunSMPB` is a priming
  declaration (the generated file declares none), so ALAC is not trimmed.
- [UNKNOWN] HE-AAC (SBR) files, where the container timescale and the
  decoded rate may differ, and multi-edit files: the latter are left as
  decoded, deliberately.

## Ogg Vorbis and Ogg Opus tests (generated at runtime)

No Ogg Vorbis or Ogg Opus audio is committed. The test suites generate these
files into temporary directories at runtime through
`crates/rbl-audio/tests/support/ogg_fixtures.rs`, which writes a temporary WAV
and invokes `ffmpeg` with `libvorbis` or `libopus` (checked with ffmpeg 9.0.2).
Running the Ogg tests therefore needs `ffmpeg` with those encoders on PATH.

Runtime files:

| File | How made | What it tests |
| --- | --- | --- |
| `clicks-48k.ogg` | 48 kHz stereo 2.0 s click track, `libvorbis` 96 kbps | Vorbis decode and final-granule end trim |
| `clicks-48k.opus` | 48 kHz stereo 2.0 s click track, `libopus` 96 kbps | Opus pre-skip and final-granule end trim |
| `tagged-48k.ogg` | 48 kHz stereo 0.25 s tone with Vorbis comments | tag/import field extraction |
| `tagged-48k.opus` | 48 kHz stereo 0.25 s tone with Vorbis comments | tag/import field extraction, and Opus in a `.ogg` extension |

The click track has a 20 ms 1 kHz burst every 0.5 s (0.5, 1.0, 1.5 s), 2.0 s
(96,000 frames at 48 kHz) long. The helper patches ffmpeg's Ogg `DESCRIPTION`
comment key to `COMMENT` in place (same byte length) and recomputes that
page's CRC, so the tagged files do not depend on ffmpeg's metadata key mapping.

### Evidence

- [OBS] ffmpeg 9.0.2 `libopus` writes `OpusHead` `pre_skip = 312` and a final
  granule of `96312` for the 2.0 s 48 kHz click track (`duration_ts = 96312`);
  the packets decode to `96960` frames, so the declared valid audio is
  `96312 - 312 = 96000` frames.
- [OBS] ffmpeg's Vorbis click track has a final granule of `96000` while its
  packets decode past it (overlap-add); the declared length is `96000`.
- [OBS] `rbl_audio::decode_mono`, `MonoStream`, `write_range_wav`,
  compatibility conversion and `rbl_deck::decode::Streamer` all produce the
  2.0 s timeline and burst positions on both runtime fixtures; Ogg seek tests
  compare Vorbis seeks sample-for-sample with sequential PCM and Opus
  bursts/positions after reset.
- [ASSUME] container granule/pre-skip declaration is the right analysis
  timeline; [UNKNOWN] whether rekordbox trims the same values.

## Understated-length fixtures (#1228)

6 s of a 22,050 Hz mono tone sweep, in containers that declare about 1 s.
`make_understated_length_fixtures.py` regenerates them (ffmpeg with
`libmp3lame`, `aac` and `vorbis`):

```sh
python3 -I make_understated_length_fixtures.py crates/rbl-audio/tests/fixtures
```

| File | How made | Declares |
| --- | --- | --- |
| `understated-xing-22k.mp3` | a 1 s MP3 with its Xing header, then 5 s of MP3 frames without one | Xing frame count of the first second |
| `understated-duration-22k.m4a` | ffmpeg native AAC-LC, `mdhd` duration rewritten | 22,050 ticks (1 s) |
| `understated-duration-22k.ogg` | ffmpeg native Vorbis (stereo), last page granule and CRC rewritten | 1 s |

- [OBS] symphonia 0.5.5 decodes the whole M4A (about 6 s) whatever `mdhd` says.
- [OBS] With gapless enabled, which the converter uses, symphonia's MP3 reader
  trims decoded audio at the Xing count, so the MP3 converts to about 1 s. That
  is the reader's behaviour, not something the converter enforces; the FAT check
  does not rely on it.
- [OBS] This branch enables symphonia `ogg`/`vorbis` and adds a pure-Rust
  Opus decoder, so the understated OGG is now decodable. Its last page declares
  1 s while its packets cover about 6 s; our analysis timeline trims to the
  declared 1 s, and compatibility conversion with gapless on converts the
  declared 1 s (44,100 frames at CD rate).
