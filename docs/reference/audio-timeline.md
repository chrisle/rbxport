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

MP3 keeps its non-gapless behaviour: rekordbox does not trim MP3 encoder delay
(`rbl_core::mpeg`), so neither does this.
