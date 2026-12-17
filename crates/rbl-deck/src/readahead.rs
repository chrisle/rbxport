//! Reads a deck's file ahead of the decoder, on a thread of its own.
//!
//! The decoder used to read the file itself, 32 KiB at a time and only when it
//! needed the next bytes, on the thread that also fills the audio ring. The
//! ring holds about 186 ms at 44.1 kHz and half that at 96 kHz, so a disk read
//! that stalled for longer than that was heard as a dropout: an SD card or a
//! card reader waking up, or another file being read from the same card
//! (`docs/plans/slow-disk.md`). Here a reader thread keeps the bytes ahead of
//! the decoder in memory, so a stall uses up read-ahead rather than audio.
//!
//! A file up to [`WHOLE_FILE`] is kept whole once read, so a seek back, which
//! for an MP3 can rescan the file from its start, reads memory rather than the
//! disk. A larger one is kept as a window, [`AHEAD`] in front of the decoder
//! and [`BEHIND`] after it.
//!
//! A read that fails is tried again for a while before the error reaches the
//! decoder ([`RETRY_DELAYS`]): a card reader that resets, or a card that is
//! slow to answer, usually reads on the next try. One that is still failing
//! after that is reported, rather than taken as the end of the track.

use std::collections::VecDeque;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use symphonia::core::io::MediaSource;

/// A file this size or smaller is kept whole once read: almost every MP3 and
/// AAC file, and a few minutes of WAV. Two decks hold at most twice this.
pub const WHOLE_FILE: u64 = 64 * 1024 * 1024;

/// How far ahead of the decoder a larger file is read: about 48 s of 16-bit
/// 44.1 kHz WAV and 14 s of 24-bit 96 kHz.
pub const AHEAD: usize = 8 * 1024 * 1024;

/// How much a larger file keeps of what the decoder has already read, so a
/// demuxer's short step back does not go to the disk.
pub const BEHIND: usize = 1024 * 1024;

/// Bytes asked of the disk at a time. Larger reads suit SD cards and card
/// readers better than the decoder's own 32 KiB.
const CHUNK: usize = 256 * 1024;

/// The waits before each retry of a failed read: about 3 s in all. A read
/// interrupted by a signal is retried at once and not counted.
const RETRY_DELAYS: [Duration; 5] = [
    Duration::from_millis(50),
    Duration::from_millis(150),
    Duration::from_millis(300),
    Duration::from_millis(800),
    Duration::from_millis(1600),
];

/// A [`MediaSource`] that serves the bytes a reader thread has read ahead.
pub struct ReadAhead {
    shared: Arc<Shared>,
    /// Where the decoder is in the file.
    position: u64,
    len: Option<u64>,
    seekable: bool,
}

struct Shared {
    state: Mutex<State>,
    /// Signalled when the reader adds bytes, reaches the end or fails.
    filled: Condvar,
    /// Signalled when the decoder takes bytes, seeks or goes away.
    wanted: Condvar,
}

struct State {
    /// File bytes from `start` on.
    bytes: VecDeque<u8>,
    start: u64,
    /// Where the decoder is, which is how far ahead the reader may go.
    consumer: u64,
    /// The reader has reached the end of the file at `start + bytes.len()`.
    end: bool,
    /// The reader gave up on a read at `start + bytes.len()`.
    error: Option<io::Error>,
    /// Bumped by a seek outside what is held: the reader drops what it was
    /// reading and starts again at `start`.
    generation: u64,
    keep_whole: bool,
    closed: bool,
}

impl State {
    fn held_end(&self) -> u64 {
        self.start + self.bytes.len() as u64
    }

    /// Whether the reader should read more now.
    fn wants_more(&self) -> bool {
        !self.end
            && self.error.is_none()
            && (self.keep_whole || self.held_end() < self.consumer + AHEAD as u64)
    }
}

fn lock(shared: &Shared) -> MutexGuard<'_, State> {
    // A panic on the other side cannot leave the bytes half-written in a way
    // that matters more than stopping playback would.
    shared.state.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ReadAhead {
    /// Starts reading `source` ahead. Nothing is read on this thread.
    pub fn new(source: Box<dyn MediaSource>) -> io::Result<Self> {
        let len = source.byte_len();
        let seekable = source.is_seekable();
        let keep_whole = len.is_some_and(|len| len <= WHOLE_FILE);
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                bytes: VecDeque::new(),
                start: 0,
                consumer: 0,
                end: false,
                error: None,
                generation: 0,
                keep_whole,
                closed: false,
            }),
            filled: Condvar::new(),
            wanted: Condvar::new(),
        });
        let reader = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("deck-read-ahead".into())
            .spawn(move || read_ahead(&reader, source))?;
        Ok(Self { shared, position: 0, len, seekable })
    }
}

impl Drop for ReadAhead {
    fn drop(&mut self) {
        lock(&self.shared).closed = true;
        self.shared.wanted.notify_all();
    }
}

impl Read for ReadAhead {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut state = lock(&self.shared);
        loop {
            let offset = self.position.checked_sub(state.start).and_then(|at| usize::try_from(at).ok());
            if let Some(at) = offset.filter(|&at| at < state.bytes.len()) {
                let (front, back) = state.bytes.as_slices();
                let from = if at < front.len() { front.get(at..) } else { back.get(at - front.len()..) };
                let from = from.unwrap_or(&[]);
                let n = from.len().min(buf.len());
                if let (Some(dst), Some(src)) = (buf.get_mut(..n), from.get(..n)) {
                    dst.copy_from_slice(src);
                }
                self.position += n as u64;
                state.consumer = self.position;
                if !state.keep_whole {
                    let behind = self.position.saturating_sub(state.start).saturating_sub(BEHIND as u64);
                    let dropped = usize::try_from(behind).unwrap_or(usize::MAX).min(state.bytes.len());
                    state.bytes.drain(..dropped);
                    state.start += dropped as u64;
                }
                drop(state);
                self.shared.wanted.notify_all();
                return Ok(n);
            }
            if offset.is_some_and(|at| at == state.bytes.len()) {
                if state.end {
                    return Ok(0);
                }
                if let Some(error) = state.error.take() {
                    // The first to ask gets the error itself, OS code and
                    // all; a later read gets its kind and text.
                    state.error = Some(io::Error::new(error.kind(), error.to_string()));
                    return Err(error);
                }
            }
            if offset.is_none_or(|at| at > state.bytes.len()) {
                // Outside what is held: a read after a seek the reader has not
                // caught up with. Start again from here.
                restart(&mut state, self.position);
                self.shared.wanted.notify_all();
            }
            state = self.shared.filled.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// Drops what is held and has the reader start again at `at`.
fn restart(state: &mut State, at: u64) {
    state.bytes.clear();
    state.start = at;
    state.consumer = at;
    state.end = false;
    state.error = None;
    state.generation += 1;
}

impl Seek for ReadAhead {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let target = match pos {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::Current(by) => self.position.checked_add_signed(by),
            SeekFrom::End(by) => self
                .len
                .ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "the length of the file is not known"))?
                .checked_add_signed(by),
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "a seek before the start of the file"))?;
        let mut state = lock(&self.shared);
        let held = state.start..=state.held_end();
        if !held.contains(&target) {
            restart(&mut state, target);
        }
        state.consumer = target;
        drop(state);
        self.shared.wanted.notify_all();
        self.position = target;
        Ok(target)
    }
}

impl MediaSource for ReadAhead {
    fn is_seekable(&self) -> bool {
        self.seekable
    }

    fn byte_len(&self) -> Option<u64> {
        self.len
    }
}

/// The reader thread: keeps `shared` filled from `source` until the decoder
/// goes away.
fn read_ahead(shared: &Shared, mut source: Box<dyn MediaSource>) {
    let mut chunk = vec![0_u8; CHUNK];
    // Where `source` is; `u64::MAX` when it has to be sought first.
    let mut at = 0_u64;
    loop {
        let (from, current) = {
            let mut state = lock(shared);
            while !state.closed && !state.wants_more() {
                state = shared.wanted.wait(state).unwrap_or_else(PoisonError::into_inner);
            }
            if state.closed {
                return;
            }
            (state.held_end(), state.generation)
        };
        let outcome = if from == at || source.seek(SeekFrom::Start(from)).is_ok_and(|landed| landed == from) {
            at = from;
            read_with_retries(&mut source, &mut chunk, shared, current)
        } else {
            Err(io::Error::other("the file could not be read from the place asked for"))
        };
        let mut state = lock(shared);
        if state.generation != current || state.held_end() != from {
            // A seek moved the decoder while this was being read: what was
            // read is for a place it no longer wants.
            at = u64::MAX;
            continue;
        }
        match outcome {
            Ok(0) => state.end = true,
            Ok(n) => {
                state.bytes.extend(chunk.get(..n).unwrap_or(&[]));
                at += n as u64;
            }
            Err(error) => {
                tracing::warn!(
                    operation = "track-read",
                    kind = ?error.kind(),
                    os_error = error.raw_os_error(),
                    "the track could not be read"
                );
                state.error = Some(error);
                at = u64::MAX;
            }
        }
        drop(state);
        shared.filled.notify_all();
    }
}

/// One read, tried again after each of [`RETRY_DELAYS`] while it fails and
/// the decoder still wants it.
fn read_with_retries(source: &mut Box<dyn MediaSource>, chunk: &mut [u8], shared: &Shared, generation: u64) -> io::Result<usize> {
    let mut delays = RETRY_DELAYS.iter();
    loop {
        let error = match source.read(chunk) {
            Ok(n) => return Ok(n),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => error,
        };
        let Some(&delay) = delays.next() else { return Err(error) };
        tracing::debug!(operation = "track-read", kind = ?error.kind(), os_error = error.raw_os_error(), "retrying a failed read");
        let state = lock(shared);
        let (state, _) = shared
            .wanted
            .wait_timeout_while(state, delay, |state| !state.closed && state.generation == generation)
            .unwrap_or_else(PoisonError::into_inner);
        if state.closed || state.generation != generation {
            // Nobody wants this read any more; the caller sees the generation
            // has moved and drops it.
            return Err(error);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A source over `bytes` that can stall or fail on chosen reads.
    struct Flaky {
        bytes: Vec<u8>,
        at: usize,
        reads: Arc<AtomicUsize>,
        /// Reads (counted from 0) that fail, and with what.
        fail: Vec<(usize, io::ErrorKind)>,
        /// Fail every read from this one on.
        fail_from: Option<usize>,
        stall: Option<(usize, Duration)>,
        max_read: usize,
    }

    impl Flaky {
        fn new(bytes: Vec<u8>) -> Self {
            Self { bytes, at: 0, reads: Arc::default(), fail: Vec::new(), fail_from: None, stall: None, max_read: 4096 }
        }
    }

    impl Read for Flaky {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let read = self.reads.fetch_add(1, Ordering::SeqCst);
            if let Some((every, how_long)) = self.stall {
                if read % every == every - 1 {
                    std::thread::sleep(how_long);
                }
            }
            if self.fail_from.is_some_and(|from| read >= from) {
                return Err(io::Error::from(io::ErrorKind::Other));
            }
            if let Some(&(_, kind)) = self.fail.iter().find(|(n, _)| *n == read) {
                return Err(io::Error::from(kind));
            }
            let n = buf.len().min(self.max_read).min(self.bytes.len() - self.at);
            buf[..n].copy_from_slice(&self.bytes[self.at..self.at + n]);
            self.at += n;
            Ok(n)
        }
    }

    impl Seek for Flaky {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            let SeekFrom::Start(at) = pos else { panic!("the reader seeks from the start") };
            self.at = usize::try_from(at).unwrap().min(self.bytes.len());
            Ok(self.at as u64)
        }
    }

    impl MediaSource for Flaky {
        fn is_seekable(&self) -> bool {
            true
        }
        fn byte_len(&self) -> Option<u64> {
            Some(self.bytes.len() as u64)
        }
    }

    fn pattern(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8).collect()
    }

    fn read_all(source: &mut ReadAhead) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        let mut buf = vec![0_u8; 32 * 1024];
        loop {
            let n = source.read(&mut buf)?;
            if n == 0 {
                return Ok(out);
            }
            out.extend_from_slice(&buf[..n]);
        }
    }

    #[test]
    fn serves_the_file_as_it_is() {
        let bytes = pattern(3 * CHUNK + 17);
        let mut source = ReadAhead::new(Box::new(Flaky::new(bytes.clone()))).unwrap();
        assert_eq!(read_all(&mut source).unwrap(), bytes);
        assert_eq!(source.read(&mut [0; 8]).unwrap(), 0, "the end stays the end");
    }

    #[test]
    fn seeks_inside_and_outside_what_is_held() {
        let bytes = pattern(2 * CHUNK);
        let mut source = ReadAhead::new(Box::new(Flaky::new(bytes.clone()))).unwrap();
        let mut buf = [0_u8; 100];
        source.read_exact(&mut buf).unwrap();
        source.seek(SeekFrom::Start(CHUNK as u64 + 5)).unwrap();
        source.read_exact(&mut buf).unwrap();
        assert_eq!(buf, bytes[CHUNK + 5..CHUNK + 105]);
        source.seek(SeekFrom::Current(-150)).unwrap();
        source.read_exact(&mut buf).unwrap();
        assert_eq!(buf, bytes[CHUNK - 45..CHUNK + 55]);
        assert_eq!(source.seek(SeekFrom::End(-10)).unwrap(), bytes.len() as u64 - 10);
        let mut tail = Vec::new();
        source.read_to_end(&mut tail).unwrap();
        assert_eq!(tail, bytes[bytes.len() - 10..]);
    }

    #[test]
    fn a_large_file_is_read_as_a_window_and_seeks_far_back_still_read() {
        let bytes = pattern(AHEAD + 2 * BEHIND + CHUNK);
        let mut flaky = Flaky::new(bytes.clone());
        flaky.max_read = CHUNK;
        let mut source = ReadAhead::new(Box::new(flaky)).unwrap();
        lock(&source.shared).keep_whole = false;
        let all = read_all(&mut source).unwrap();
        assert_eq!(all, bytes);
        {
            let state = lock(&source.shared);
            assert!(state.bytes.len() <= BEHIND + CHUNK, "only a window is held, {}", state.bytes.len());
        }
        source.seek(SeekFrom::Start(3)).unwrap();
        let mut buf = [0_u8; 10];
        source.read_exact(&mut buf).unwrap();
        assert_eq!(buf, bytes[3..13]);
    }

    #[test]
    fn a_stalled_read_is_covered_by_what_was_read_ahead() {
        let bytes = pattern(4 * CHUNK);
        let mut flaky = Flaky::new(bytes.clone());
        flaky.max_read = CHUNK;
        // The last read stalls; by then the decoder has three chunks in hand.
        flaky.stall = Some((4, Duration::from_millis(400)));
        let mut source = ReadAhead::new(Box::new(flaky)).unwrap();
        // Give the reader its head start, as a deck's load does.
        std::thread::sleep(Duration::from_millis(100));
        let started = std::time::Instant::now();
        let mut buf = vec![0_u8; 3 * CHUNK];
        source.read_exact(&mut buf).unwrap();
        assert!(started.elapsed() < Duration::from_millis(200), "the first three chunks were waiting, {:?}", started.elapsed());
        assert_eq!(buf, bytes[..3 * CHUNK]);
    }

    #[test]
    fn a_read_that_fails_and_then_works_is_retried() {
        let bytes = pattern(CHUNK + 9);
        let mut flaky = Flaky::new(bytes.clone());
        flaky.fail = vec![(0, io::ErrorKind::Interrupted), (1, io::ErrorKind::Other), (2, io::ErrorKind::TimedOut)];
        let mut source = ReadAhead::new(Box::new(flaky)).unwrap();
        assert_eq!(read_all(&mut source).unwrap(), bytes);
    }

    #[test]
    fn a_read_that_keeps_failing_is_an_error_not_the_end() {
        let bytes = pattern(CHUNK * 2);
        let mut flaky = Flaky::new(bytes.clone());
        flaky.max_read = CHUNK;
        flaky.fail_from = Some(1);
        let reads = Arc::clone(&flaky.reads);
        let mut source = ReadAhead::new(Box::new(flaky)).unwrap();
        let mut buf = vec![0_u8; CHUNK];
        source.read_exact(&mut buf).unwrap();
        assert_eq!(buf, bytes[..CHUNK]);
        let error = source.read(&mut buf).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert_eq!(reads.load(Ordering::SeqCst), 2 + RETRY_DELAYS.len(), "one good read, then the failing one and its retries");
        // What was read before the failure is still there.
        source.seek(SeekFrom::Start(0)).unwrap();
        source.read_exact(&mut buf).unwrap();
        assert_eq!(buf, bytes[..CHUNK]);
    }

    #[test]
    fn the_reader_stops_when_the_deck_lets_go() {
        let flaky = Flaky::new(pattern(CHUNK));
        let reads = Arc::clone(&flaky.reads);
        let source = ReadAhead::new(Box::new(flaky)).unwrap();
        let shared = Arc::downgrade(&source.shared);
        drop(source);
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while shared.strong_count() > 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(shared.strong_count(), 0, "the reader thread let go of its state");
        assert!(reads.load(Ordering::SeqCst) <= 2);
    }
}
