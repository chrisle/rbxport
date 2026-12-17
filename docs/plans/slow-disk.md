# Playback on slow disks (SD cards)

Status: proposed changes 1 and 2 are in (17 Dec 2026). A deck now reads its
file through `crates/rbl-deck/src/readahead.rs`: a reader thread keeps a file
up to 64 MiB whole in memory once read, and a larger one 8 MiB ahead of the
decoder, retrying a failed read for about 3 s. `Streamer::decode_packet` ends
the track only on symphonia's end of stream; any other read error stops the
deck with `DeckError::TrackRead`, which the window shows, and is logged with
its kind and OS code. Both are covered by tests with simulated stalls and
failures; the decoded ring is unchanged (change 3). [UNKNOWN] Not yet tried on
the reporting user's card. Change 4, a notice about a slow disk, is not done.

## Symptom

A track that lives on a slow volume, such as an SD card, stutters during
playback or stops partway through as if it had ended.

## How a deck reads its file today

- Each deck has one decode thread (`crates/rbl-deck/src/deck.rs`). It opens
  the file, demuxes, decodes, resamples and stretches, then pushes finished
  512-frame blocks into an `rtrb` ring that the audio callback drains.
- The ring holds `RING_BLOCKS = 16` blocks (`block.rs`): 8192 frames, about
  186 ms at 44.1 kHz and 85 ms at 96 kHz. That is all the audio that exists
  ahead of the playhead.
- File reads are synchronous and happen on that same decode thread, inside
  `Streamer::fill` → `pump` → `decode_packet` → `format.next_packet()`
  (`decode.rs`). The source is a plain `std::fs::File` (`rbl_audio::aifc::open`)
  wrapped in symphonia's `MediaSourceStream` with default options.
- `MediaSourceStream` reads at most 32 KiB per `read()` call (its
  `MAX_BLOCK_LEN`), only when its buffer is empty, and never ahead of demand.
  32 KiB is about 186 ms of 16-bit/44.1 kHz WAV, 57 ms of 24-bit/96 kHz WAV,
  and around 1 s of a 320 kbps MP3.

So the only buffer between the disk and the speaker is the decoded ring, and
there is no byte read-ahead beyond the next 32 KiB.

## Cause 1: stutter — a slow read outlasts the ring

When a `read()` takes longer than the audio left in the ring, the callback
runs dry. `DeckReader::mix_into` (`lib.rs`) then fades the last sample down,
writes silence, and counts the frames as `starved_frames`. The deck keeps
playing, so it is heard as a dropout, not a stop.

The budget is ~186 ms at 44.1 kHz and less than half that at 96 kHz, and it is
shared by everything else the thread does in that time (decode, resample,
Rubber Band when keylock or tempo is on). With high-bitrate WAV/AIFF the
budget and the read size are about the same length of audio, so a read that
is even modestly slower than real time empties the ring.

[ASSUME] SD cards and USB card readers have occasional read stalls of hundreds
of milliseconds (wear levelling, power-saving wake, a reader shared with
other I/O). This is general knowledge, not measured on Chris's hardware; see
"How to confirm" below.

Other I/O on the same card makes it worse. Loading a track on the other deck
opens and probes its file and reads its timing (`rbl_audio::timeline` opens
the file again for MP3 and M4A), and `deck_load` reads the analysis file for
the beat grid. If the library or ANLZ files also sit on the card, those reads
compete with the playing deck.

## Cause 2: stop — a read error is treated as the end of the file

`Streamer::decode_packet` does:

```rust
let Ok(packet) = self.format.next_packet() else {
    return Ok(false);
};
```

Every error from `next_packet` is taken as end of stream, including real I/O
errors (`EIO`, a timed-out or reset card reader, a card that briefly
unmounts). `pump` then sets `drained`, `fill` sets `finished`, `produce` calls
`end_stream(true)`, and once the ring empties the callback calls `play_out()`.
The deck stops as though the track ended. Nothing is logged and no
`DeckEvent::Error` is sent, so neither the user nor a debug report sees why.

`MediaSourceStream::fetch` calls `inner.read()` directly, so an
`ErrorKind::Interrupted` read would also surface as an error and end the
track. [UNKNOWN] whether macOS returns `EINTR` for file reads here in practice.

## Cause 3: long silence after a seek on MP3

MP3 seeks use `SeekMode::Accurate`, and `decode.rs` notes that an accurate
backward seek may scan the file from the start. Loops shorter than
`LOOP_AUDIO_FRAMES` (~6 s) are held in memory, but a hot cue, a backward beat
jump or a long loop on a large MP3 reads the file from the start through the
target. On a slow card that is a long `seek_gap`, which sounds like the deck
stopped.

## How to confirm

1. A debug report from an affected session already carries the counters
   (`report.rs`): "Deck X silence while audio was due: steady N frames ...;
   after a seek N frames ...". Steady frames > 0 confirms cause 1; large
   after-seek frames points at cause 3.
2. A track that stops early with steady starvation near zero and no error in
   the log points at cause 2. Logging the swallowed error (fix 2 below) makes
   this certain.
3. Reproduce without hardware: a test `MediaSource` that wraps a file and
   sleeps on some reads (for example 300 ms every 20th read) or returns
   `EIO` once. Play it through `Engine` with the null sink and assert on
   `deck_gaps` and on whether the deck reports an error or plays out.
4. On the card itself, measure read latency while idle and while another file
   is copied: `dd if=/Volumes/<card>/<file> of=/dev/null bs=32k` under
   `sudo fs_usage -w -f diskio` shows per-read times.

## Proposed changes

1. **Read ahead of the decoder, off the decode thread.** Give each deck a
   reader thread that fills a byte buffer of a few MiB ahead of the demuxer
   (for example 4 MiB: ~24 s of 16/44.1 WAV, ~7 s of 24/96 WAV, minutes of
   MP3), exposed to symphonia as a `MediaSource` that blocks only when the
   buffer is genuinely empty. Seeks invalidate and refill from the new
   offset. This turns a disk stall into lost read-ahead rather than lost
   audio. A simpler variant is to read the whole file into memory on load
   when it is small enough (most MP3/AAC files are under 20 MB), falling back
   to read-ahead for large WAV/AIFF; that also removes cause 3's rescans.
2. **Separate I/O errors from end of stream.** In `decode_packet`, return
   `Ok(false)` only for `IoError` with `UnexpectedEof` (symphonia's end of
   stream); retry `Interrupted` and, a bounded number of times, other I/O
   errors after a short wait; otherwise return a `DeckError::Io` so the deck
   sends `DeckEvent::Error` and logs the kind and OS code (no path, matching
   the existing `track-open` logging).
3. **Keep the decoded ring as it is.** Deepening it would help a little but
   costs memory per block and does not address multi-hundred-millisecond
   stalls; the byte buffer is the cheaper place to absorb them.
4. **Optionally surface it.** If starvation is counted while playing a file
   on a removable volume, a one-time notice that the disk is too slow would
   explain the dropouts. Needs a translated string via `useTranslation()`.

## Open questions

- [UNKNOWN] How rekordbox desktop buffers a deck's file (read-ahead size,
  whole-file load, behavior on a read error). Nothing in `../alphatheta-docs`
  covers it. A static look at rekordbox's JUCE `AudioFormatReader` /
  `BufferingAudioSource` use, or an `fs_usage` capture of rekordbox playing a
  track from an SD card, would establish it. This only matters if we want the
  same behavior on read errors; the read-ahead itself is not a parity
  feature.
- [UNKNOWN] The actual stall lengths on the reporting user's card and reader.
