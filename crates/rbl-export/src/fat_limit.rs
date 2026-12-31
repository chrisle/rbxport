//! The one-file size limit of a FAT destination, checked before a sync starts.
//!
//! A FAT stick cannot hold a file of 4 GiB or more. A copy that reaches the
//! limit fails only there, after the directories, the recovery, the lock and
//! every copy before it, so every file the sync would write is shown to fit
//! before anything on the stick is made, recovered, locked, staged or
//! reported, and a file that does not fit refuses the whole sync.
//!
//! How a file is shown to fit, in order:
//!
//! - a direct copy is the source file's own size;
//! - a conversion to WAV or AIFF from a codec whose frame count the converter
//!   itself enforces (FLAC and PCM, `conversion_frames`) is exact
//!   (`frames * 4 + header`);
//! - an MP3 conversion from such a codec has a safe upper bound from that
//!   enforced count;
//! - every other conversion (AAC, ALAC, MP3, Vorbis, mu-law, ADPCM, ...) is
//!   measured by doing it into the preparation cache, or a local temporary
//!   folder, never on the stick. The measurement stops at the limit. What a
//!   container declares for these (a frame count, a duration, an Xing header)
//!   is not enforced by the converter, can be wrong, and is not evidence.
//!
//! The evidence is gathered locally and fresh when `verify_all` asks for a
//! full check (see [`check`]), and a read that fails for want of the source
//! (as opposed to a source that is not audio) stops the sync before it touches
//! the stick: a size that could not be proved is not assumed to fit.
//!
//! exFAT and the other file systems have no such limit and are not asked for
//! one. When the operating system does not say what the file system is, no
//! limit is applied (the one place this fails open).

use std::path::Path;

use crate::{
    cache::PreparationCache, CompatibilityFormat, ExportError, ExportOptions, Result, SourceTrack,
};
use rbl_audio::compatibility::{
    convert_to_target_classified, AudioProperties, ConversionError, Format, Target, RATE,
};
use rbl_audio::AudioError;

/// Seconds of slack on an MP3 bound, for a very short stream.
const FIRM_FRAMES_SLACK_SECONDS: u64 = 2;
/// The bytes an MP3 holds beyond its audio frames: the Info frame, the
/// encoder's delay and the final flush.
const MP3_OVERHEAD: u64 = 16 * 1024;
/// A 320 kbit/s frame of 1152 samples at 44.1 kHz is 1044.9 bytes, 1045 with
/// its padding bit.
const MP3_FRAME_BYTES: u64 = 1045;
const MP3_FRAME_SAMPLES: u64 = 1152;
/// A measurement that stopped this close to the limit stopped at the limit;
/// further away it stopped because the temporary folder failed.
const MEASURE_MARGIN: u64 = 256 << 10;

/// How a file's size came about, for the message that names it.
enum Output {
    /// The source file is copied as it is.
    Copy,
    /// The source is converted to this format.
    Conversion(Target),
}

#[cfg(test)]
thread_local! {
    /// A file system standing in for the destination's, so a test needs no
    /// FAT image. `None` asks the operating system.
    pub(crate) static FILE_SYSTEM: std::cell::RefCell<Option<rbl_core::file_system::FileSystem>> = const { std::cell::RefCell::new(None) };
    /// A smaller limit than FAT's, so a test can put a conversion of a few
    /// kilobytes on either side of it. Used only when `FILE_SYSTEM` is FAT.
    pub(crate) static LIMIT: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// The largest file `destination`'s file system holds, `None` for no limit.
pub(crate) fn limit(destination: &Path) -> Option<u64> {
    #[cfg(test)]
    if let Some(file_system) = FILE_SYSTEM.with(|injected| injected.borrow().clone()) {
        return file_system
            .max_file_bytes()
            .map(|fat| LIMIT.with(std::cell::Cell::get).unwrap_or(fat));
    }
    rbl_core::file_system::max_file_bytes(destination)
}

/// What a conversion to `target` is known to write.
enum Size {
    /// Exactly this many bytes.
    Exact(u64),
    /// No more than this many bytes.
    AtMost(u64),
    /// Nothing is known before decoding: the conversion has to be measured.
    Unknown,
}

/// The frames a conversion writes at 44.1 kHz for `frames` read at `rate`.
fn resampled(frames: u64, rate: u32) -> Option<u64> {
    let rate = u64::from(rate).max(1);
    frames
        .checked_mul(u64::from(RATE))?
        .checked_add(rate - 1)
        .map(|n| n / rate)
}

fn mp3_bytes(frames: u64) -> Option<u64> {
    frames
        .div_ceil(MP3_FRAME_SAMPLES)
        .checked_add(4)?
        .checked_mul(MP3_FRAME_BYTES)?
        .checked_add(MP3_OVERHEAD)
}

/// What converting the track to `target` writes, as far as the converter's
/// own enforcement proves.
///
/// Only `conversion_frames` is evidence: the converter fails the conversion
/// unless the decoder produces exactly that many frames. The frame count a
/// container merely declares (`frames`) is not enforced for AAC, ALAC, MP3,
/// Vorbis, mu-law or ADPCM, so it says nothing about what is written.
fn size_of(properties: &AudioProperties, target: Target) -> Size {
    let Some(frames) = properties.conversion_frames else {
        return Size::Unknown;
    };
    let Some(rate) = properties.sample_rate.filter(|rate| *rate > 0) else {
        return Size::Unknown;
    };
    if target.format != Format::Mp3 {
        return properties
            .converted_pcm_bytes(target)
            .map_or(Size::Unknown, Size::Exact);
    }
    // An estimate that overflows is an estimate that does not fit.
    resampled(frames, rate)
        .and_then(|n| n.checked_add(u64::from(RATE) * FIRM_FRAMES_SLACK_SECONDS))
        .and_then(mp3_bytes)
        .map_or(Size::Unknown, Size::AtMost)
}

/// The outcome of doing a conversion away from the stick.
enum Measured {
    /// It came to this many bytes, which fit.
    Fits,
    /// It came to this many bytes (when it ran to the end), over the limit.
    Over(Option<u64>),
    /// The source cannot be decoded; the sync reports that, track by track.
    Unreadable,
}

fn classify(bytes: u64, limit: u64) -> Measured {
    if bytes > limit {
        Measured::Over(Some(bytes))
    } else {
        Measured::Fits
    }
}

/// A source that could not be decoded. Audio that is not audio is left for the
/// sync to report, track by track; a read that failed for want of the source
/// (a storage error, a permission) proves nothing about the track, and the
/// sync stops here, before it touches the stick.
fn unreadable(track: &SourceTrack, error: AudioError) -> Result<Measured> {
    match error {
        AudioError::Io(error) => Err(ExportError::unreadable_source(track, error)),
        AudioError::Unsupported(_) | AudioError::NoTrack => Ok(Measured::Unreadable),
    }
}

/// Converts `track` to `target` away from the stick and says how big it is.
///
/// The preparation cache is used when there is one and the track may use it:
/// a conversion already made is read off its receipt, and one made now is the
/// one the sync will copy. A conversion the cache cannot hold (over its own
/// size cap, unwritable) is made in a local temporary folder, and stopped
/// when it passes the limit.
fn measure(
    track: &SourceTrack,
    target: Target,
    limit: u64,
    cache: Option<&PreparationCache>,
    cancelled: &dyn Fn() -> bool,
) -> Result<Measured> {
    if let Some(cache) = cache.filter(|_| !track.cache_bypass) {
        if let Some(bytes) = cache.converted_size(&track.source_path, target) {
            return Ok(classify(bytes, limit));
        }
        // The size is the length of the file the sync would copy, not what a
        // receipt says about it.
        match cache.with_converted(
            &track.source_path,
            target,
            &mut |_, _| {},
            cancelled,
            |path, _, _| Ok(std::fs::metadata(path)?.len()),
        ) {
            Ok(bytes) => return Ok(classify(bytes, limit)),
            Err(ExportError::Cancelled) => return Err(ExportError::Cancelled),
            Err(_) => {}
        }
    }
    let folder = tempfile::tempdir().map_err(ExportError::Io)?;
    let measured = folder
        .path()
        .join(format!("measured.{}", target.extension()));
    let converted = convert_to_target_classified(
        &track.source_path,
        &measured,
        target,
        Some(limit),
        &mut |_, _| !cancelled(),
    );
    match converted {
        Ok(bytes) => Ok(classify(bytes, limit)),
        Err(ConversionError::Cancelled) => Err(ExportError::Cancelled),
        Err(ConversionError::Source(error)) => unreadable(track, error),
        Err(ConversionError::Destination(error)) => {
            let written = std::fs::metadata(&measured).map_or(0, |meta| meta.len());
            if error.kind() == std::io::ErrorKind::StorageFull
                && written.saturating_add(MEASURE_MARGIN) > limit
            {
                Ok(Measured::Over(None))
            } else {
                // Nothing on the stick has been touched; a sync that cannot
                // be shown to fit does not start.
                Err(ExportError::Io(error))
            }
        }
    }
}

/// [`refuse_oversize`] for the options a sync or a preview runs with: one
/// place decides what evidence may be used, so the two never differ.
///
/// An explicit full check (`verify_all`) does not trust a probe or a
/// conversion the preparation cache holds for a source whose file information
/// has not changed, so the evidence for it is gathered from the source itself.
pub(crate) fn check(
    destination: &Path,
    tracks: &[SourceTrack],
    options: &ExportOptions<'_>,
    cancelled: &dyn Fn() -> bool,
) -> Result<()> {
    refuse_oversize(
        destination,
        tracks,
        options.compatibility,
        options.cache.filter(|_| !options.verify_all),
        cancelled,
    )
}

/// Refuses a sync that would write a file the destination cannot hold,
/// before it touches the destination.
///
/// Only files the sync would write are checked: a track the stick already
/// holds, or carries without its audio, is not copied. A track that cannot be
/// read is left for the sync to report. Nothing is written to, locked on or
/// reported from the destination; a conversion whose size the converter does
/// not enforce is made away from it.
pub(crate) fn refuse_oversize(
    destination: &Path,
    tracks: &[SourceTrack],
    compatibility: Option<CompatibilityFormat>,
    cache: Option<&PreparationCache>,
    cancelled: &dyn Fn() -> bool,
) -> Result<()> {
    let Some(limit) = limit(destination) else {
        return Ok(());
    };
    // `None` bytes: over the limit, by how much not known.
    let mut found: Vec<(&SourceTrack, Option<u64>, Output)> = Vec::new();
    let mut to_measure: Vec<(&SourceTrack, Target)> = Vec::new();
    for track in tracks
        .iter()
        .filter(|track| !track.device.as_ref().is_some_and(|device| device.preserve))
    {
        let metadata = match std::fs::metadata(&track.source_path) {
            Ok(metadata) => metadata,
            // A source that is not there is the sync's to report.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            // Windows refuses a Spotify track URI as a file name (os error
            // 123, #623). It has no audio to size; the sync reports it.
            Err(error) if crate::incremental::unavailable_spotify_audio(&track.source_path, &error) => continue,
            // Any other failure says nothing about the track, and the sync
            // stops; the refusal names the track and the cause (#774, #834).
            Err(error) => return Err(ExportError::unreadable_source(track, error)),
        };
        if !metadata.is_file() {
            continue;
        }
        let copy = |found: &mut Vec<_>| {
            // A source already on the stick is used where it is, not copied.
            if metadata.len() > limit && crate::on_stick(destination, &track.source_path).is_none()
            {
                found.push((track, Some(metadata.len()), Output::Copy));
            }
        };
        let Some(target) = compatibility else {
            copy(&mut found);
            continue;
        };
        let probed = match cache {
            Some(cache) => cache.properties(&track.source_path),
            None => rbl_audio::compatibility::inspect(&track.source_path)
                .map_err(crate::audio_probe_error),
        };
        let properties = match probed {
            Ok(properties) => properties,
            // Not audio: the sync reports it, and writes nothing for it.
            Err(ExportError::AudioProbe(_)) => continue,
            // Anything else (a read that failed, a source that changed) is not
            // an answer; a track that cannot be proved to fit stops the sync,
            // and says which track and why.
            Err(ExportError::Io(error) | ExportError::AudioSourceIo(error)) => {
                return Err(ExportError::unreadable_source(track, error));
            }
            Err(ExportError::Conflict(why)) => {
                return Err(ExportError::Conflict(format!("{}: {why}", ExportError::track_label(track))));
            }
            Err(error) => return Err(error),
        };
        if properties.compatible {
            copy(&mut found);
            continue;
        }
        let target = properties.target(target.audio());
        match size_of(&properties, target) {
            Size::Exact(bytes) if bytes > limit => {
                found.push((track, Some(bytes), Output::Conversion(target)));
            }
            Size::Exact(_) => {}
            Size::AtMost(bytes) if bytes <= limit => {}
            Size::AtMost(_) | Size::Unknown => to_measure.push((track, target)),
        }
    }
    if found.is_empty() {
        for (track, target) in to_measure {
            if cancelled() {
                return Err(ExportError::Cancelled);
            }
            match measure(track, target, limit, cache, cancelled)? {
                Measured::Fits | Measured::Unreadable => {}
                Measured::Over(bytes) => {
                    found.push((track, bytes, Output::Conversion(target)));
                    break;
                }
            }
        }
    }
    let Some((track, bytes, output)) = found.first() else {
        return Ok(());
    };
    let what = match (output, bytes) {
        (Output::Copy, Some(bytes)) => format!("'{}' is {bytes} bytes", track.title),
        (Output::Copy, None) => format!("'{}' is over the limit", track.title),
        (Output::Conversion(format), Some(bytes)) => format!(
            "'{}' would be {bytes} bytes once converted to {}",
            track.title,
            format.extension().to_uppercase()
        ),
        (Output::Conversion(format), None) => format!(
            "'{}' would be {} bytes or more once converted to {}",
            track.title,
            limit.saturating_add(1),
            format.extension().to_uppercase()
        ),
    };
    let more = match found.len() - 1 {
        0 => String::new(),
        1 => " One more track is over it too.".to_owned(),
        others => format!(" {others} more tracks are over it too."),
    };
    Err(ExportError::Conflict(format!(
        "{what}, and a FAT32 stick holds no file of {} bytes or more (4 GiB). Nothing was written. \
         Format the stick as exFAT or leave the track out of the sync.{more}",
        limit.saturating_add(1)
    )))
}

/// Whether a conversion stopped by the size guard stopped at the
/// destination's limit, rather than for want of space.
pub(crate) fn guard_stopped(destination: &Path, staged: &Path, error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::StorageFull
        && limit(destination).is_some_and(|limit| {
            std::fs::metadata(staged)
                .map_or(0, |meta| meta.len())
                .saturating_add(MEASURE_MARGIN)
                > limit
        })
}

/// The refusal for a conversion the size guard stopped at the limit.
pub(crate) fn guard_refusal(destination: &Path, title: &str) -> ExportError {
    let bytes = limit(destination).map_or(0, |limit| limit.saturating_add(1));
    ExportError::Conflict(format!(
        "'{title}' would be {bytes} bytes or more once converted, and a FAT32 stick holds no file of {bytes} bytes or more (4 GiB). \
         Nothing more was written. Format the stick as exFAT or leave the track out of the sync."
    ))
}

/// The refusal for a finished conversion of `bytes` bytes that the
/// destination cannot hold. The sync has proved every conversion fits before
/// it starts, so this is the check that a conversion made again since (a
/// source that changed) still does; it stops the sync, it does not skip the
/// track.
pub(crate) fn refuse_converted(destination: &Path, title: &str, bytes: u64) -> Result<()> {
    match limit(destination) {
        Some(limit) if bytes > limit => Err(ExportError::Conflict(format!(
            "'{title}' is {bytes} bytes once converted, and a FAT32 stick holds no file of {} bytes or more (4 GiB). \
             Nothing more was written. Format the stick as exFAT or leave the track out of the sync.",
            limit.saturating_add(1)
        ))),
        _ => Ok(()),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::{ExportOptions, ExportProgress};
    use rbl_core::file_system::FileSystem;
    use std::cell::{Cell, RefCell};
    use std::path::PathBuf;

    const FAT: u64 = rbl_core::file_system::FAT_MAX_FILE_BYTES;

    /// `path` made `len` bytes long, past whatever it holds, with no disk
    /// space taken for the rest.
    fn sparse(path: &Path, len: u64) {
        std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(path)
            .unwrap()
            .set_len(len)
            .unwrap();
    }

    /// A WAV whose `data` chunk claims `data` bytes of 32-bit mono 11.025 kHz
    /// PCM, which a player cannot read as it is: converting it to 44.1 kHz
    /// 24-bit stereo writes `6 * data + 44` bytes, from a file a sixth that size.
    fn mono_wav(path: &Path, data: u32) {
        let mut header = Vec::new();
        header.extend_from_slice(b"RIFF");
        header.extend_from_slice(&data.saturating_add(36).to_le_bytes());
        header.extend_from_slice(b"WAVEfmt ");
        header.extend_from_slice(&16_u32.to_le_bytes());
        // 32-bit PCM (a WAV that still converts: 16/24-bit WAV is copied at
        // any rate), one channel, 11,025 frames a second, 44,100 bytes a second.
        header.extend_from_slice(&1_u16.to_le_bytes());
        header.extend_from_slice(&1_u16.to_le_bytes());
        header.extend_from_slice(&11_025_u32.to_le_bytes());
        header.extend_from_slice(&44_100_u32.to_le_bytes());
        header.extend_from_slice(&4_u16.to_le_bytes());
        header.extend_from_slice(&32_u16.to_le_bytes());
        header.extend_from_slice(b"data");
        header.extend_from_slice(&data.to_le_bytes());
        std::fs::write(path, &header).unwrap();
        sparse(path, header.len() as u64 + u64::from(data));
    }

    /// Runs `body` with `file_system` standing in for the destination's, and
    /// puts back whatever stood in before.
    fn on(file_system: FileSystem, body: impl FnOnce()) {
        let before = FILE_SYSTEM.with(|injected| injected.borrow_mut().replace(file_system));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(body));
        FILE_SYSTEM.with(|injected| *injected.borrow_mut() = before);
        if let Err(panic) = result {
            std::panic::resume_unwind(panic);
        }
    }

    fn track(path: PathBuf) -> SourceTrack {
        SourceTrack {
            id: 1,
            title: "Long Mix".into(),
            artist: "DJ".into(),
            album: "Live".into(),
            source_path: path,
            duration_sec: 60,
            ..Default::default()
        }
    }

    fn mix(dir: &Path, bytes: u64) -> SourceTrack {
        let path = dir.join("mix.mp3");
        sparse(&path, bytes);
        track(path)
    }

    /// A sync as the app runs it, stopped as soon as it reports anything.
    /// Returns what it reported and what it left in the destination.
    fn sync(
        destination: &Path,
        tracks: &[SourceTrack],
    ) -> (Result<crate::ExportReport>, Vec<String>, Vec<String>) {
        let stages = RefCell::new(Vec::new());
        let stop = Cell::new(false);
        let result = crate::export_cancellable(
            destination,
            tracks,
            &[],
            &[],
            &ExportOptions::default(),
            &mut |event: &ExportProgress| {
                stages.borrow_mut().push(event.stage.to_owned());
                stop.set(true);
            },
            &|| stop.get(),
        );
        let mut left: Vec<String> = std::fs::read_dir(destination)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        (result, stages.into_inner(), left)
    }

    fn refused(error: &ExportError) -> bool {
        matches!(error, ExportError::Conflict(message) if message.contains("FAT32 stick holds no file of 4294967296 bytes"))
    }

    #[test]
    fn a_file_over_the_limit_is_refused_before_recovery_locks_directories_and_progress() {
        let source = tempfile::tempdir().unwrap();
        let stick = tempfile::tempdir().unwrap();
        // A journal left by an interrupted sync: recovery would report it.
        std::fs::write(stick.path().join(crate::PUBLICATION), b"unfinished").unwrap();
        let tracks = [mix(source.path(), FAT + 1)];
        on(FileSystem::Fat, || {
            let (result, stages, left) = sync(stick.path(), &tracks);
            let error = result.unwrap_err();
            assert!(refused(&error), "{error}");
            assert!(
                error.to_string().contains("'Long Mix' is 4294967296 bytes"),
                "{error}"
            );
            assert_eq!(stages, Vec::<String>::new(), "progress was reported");
            assert_eq!(
                left,
                [crate::PUBLICATION],
                "the stick was touched: {left:?}"
            );
        });
        assert_eq!(
            std::fs::read(stick.path().join(crate::PUBLICATION)).unwrap(),
            b"unfinished"
        );
    }

    #[test]
    fn one_byte_under_the_limit_passes_and_the_limit_itself_is_refused() {
        let source = tempfile::tempdir().unwrap();
        let stick = tempfile::tempdir().unwrap();
        on(FileSystem::Fat, || {
            let below = [mix(source.path(), FAT)];
            refuse_oversize(stick.path(), &below, None, None, &|| false).unwrap();
            // The sync itself goes past the gate: it reports and makes the stick's folders.
            let (result, stages, left) = sync(stick.path(), &below);
            assert!(
                result.as_ref().is_err_and(|error| !refused(error)),
                "{result:?}"
            );
            assert!(
                !stages.is_empty() && left.contains(&"Contents".to_owned()),
                "{stages:?} {left:?}"
            );

            let at = [mix(source.path(), FAT + 1)];
            assert!(refused(
                &refuse_oversize(stick.path(), &at, None, None, &|| false).unwrap_err()
            ));
        });
    }

    #[test]
    fn exfat_and_unknown_file_systems_take_a_file_over_the_fat_limit() {
        let source = tempfile::tempdir().unwrap();
        for file_system in [
            FileSystem::Other("exfat".into()),
            FileSystem::Other("NTFS".into()),
            FileSystem::Unknown,
        ] {
            let stick = tempfile::tempdir().unwrap();
            let tracks = [mix(source.path(), FAT + 1)];
            on(file_system, || {
                refuse_oversize(stick.path(), &tracks, None, None, &|| false).unwrap();
                let (result, stages, left) = sync(stick.path(), &tracks);
                assert!(
                    result.as_ref().is_err_and(|error| !refused(error)),
                    "{result:?}"
                );
                assert!(
                    !stages.is_empty() && left.contains(&"Contents".to_owned()),
                    "{stages:?} {left:?}"
                );
            });
        }
    }

    #[test]
    fn every_file_over_the_limit_is_counted_and_the_first_is_named() {
        let source = tempfile::tempdir().unwrap();
        let stick = tempfile::tempdir().unwrap();
        let mut second = mix(source.path(), FAT + 5);
        second.source_path = source.path().join("second.mp3");
        sparse(&second.source_path, FAT + 5);
        second.title = "Second".into();
        let tracks = [mix(source.path(), FAT + 1), second];
        on(FileSystem::Fat, || {
            let message = refuse_oversize(stick.path(), &tracks, None, None, &|| false)
                .unwrap_err()
                .to_string();
            assert!(
                message.contains("'Long Mix'")
                    && message.contains("One more track is over it too."),
                "{message}"
            );
        });
    }

    #[test]
    fn audio_already_on_the_stick_or_kept_without_its_file_is_not_a_copy() {
        let stick = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(stick.path().join("Contents")).unwrap();
        let held = mix(&stick.path().join("Contents"), FAT + 1);
        let mut preserved = track(stick.path().join("gone.mp3"));
        preserved.device = Some(crate::DeviceTrack {
            preserve: true,
            ..Default::default()
        });
        let missing = track(stick.path().join("missing.mp3"));
        on(FileSystem::Fat, || {
            refuse_oversize(
                stick.path(),
                &[held, preserved, missing],
                None,
                None,
                &|| false,
            )
            .unwrap();
        });
    }

    #[test]
    fn a_conversion_over_the_limit_is_refused_from_a_file_that_is_not() {
        let source = tempfile::tempdir().unwrap();
        let stick = tempfile::tempdir().unwrap();
        let out = |data: u32| u64::from(data) * 6 + 44;
        // The two sides of the limit, each from a source a sixth the size.
        let (just_under, just_over) = (715_827_872_u32, 715_827_876_u32);
        assert!(out(just_under) <= FAT && out(just_over) > FAT);
        let under = source.path().join("under.wav");
        let over = source.path().join("over.wav");
        mono_wav(&under, just_under);
        mono_wav(&over, just_over);
        on(FileSystem::Fat, || {
            let wav = Some(CompatibilityFormat::Wav);
            refuse_oversize(stick.path(), &[track(under.clone())], wav, None, &|| false).unwrap();
            let error = refuse_oversize(stick.path(), &[track(over.clone())], wav, None, &|| false)
                .unwrap_err();
            assert!(refused(&error), "{error}");
            assert!(
                error.to_string().contains(&format!(
                    "'Long Mix' would be {} bytes once converted to WAV",
                    out(just_over)
                )),
                "{error}"
            );
            // The same conversion is not refused on a file system that holds it.
            on(FileSystem::Other("exfat".into()), || {
                refuse_oversize(stick.path(), &[track(over.clone())], wav, None, &|| false).unwrap();
            });

            // Through the sync itself, which refuses before it touches the stick.
            let options = ExportOptions {
                compatibility: wav,
                ..Default::default()
            };
            let stages = RefCell::new(Vec::<String>::new());
            let error = crate::export_cancellable(
                stick.path(),
                &[track(over.clone())],
                &[],
                &[],
                &options,
                &mut |event| stages.borrow_mut().push(event.stage.to_owned()),
                &|| false,
            )
            .unwrap_err();
            assert!(refused(&error), "{error}");
            assert!(stages.borrow().is_empty());
            assert_eq!(std::fs::read_dir(stick.path()).unwrap().count(), 0);
        });
    }

    #[test]
    fn a_selection_preview_refuses_the_same_files_without_touching_the_stick() {
        let source = tempfile::tempdir().unwrap();
        let stick = tempfile::tempdir().unwrap();
        let tracks = [mix(source.path(), FAT + 1)];
        on(FileSystem::Fat, || {
            let error =
                crate::plan::preview(stick.path(), &tracks, &[], &[], &ExportOptions::default())
                    .unwrap_err();
            assert!(refused(&error), "{error}");
        });
        assert_eq!(std::fs::read_dir(stick.path()).unwrap().count(), 0);
    }

    // ---- Conversions whose size is not known before they are made ----

    /// An 8 kHz mono mu-law WAV of `data` bytes of silence. Its codec is one
    /// whose decoded length the converter is not told, as for AAC or Vorbis,
    /// and it is far from compatible, so converting it to 44.1 kHz stereo is
    /// several times its size.
    fn mulaw(path: &Path, data: u32) {
        let mut file = Vec::new();
        file.extend_from_slice(b"RIFF");
        file.extend_from_slice(&data.saturating_add(50).to_le_bytes());
        file.extend_from_slice(b"WAVEfmt ");
        file.extend_from_slice(&18_u32.to_le_bytes());
        // mu-law, one channel, 8,000 frames a second, one byte a frame.
        file.extend_from_slice(&7_u16.to_le_bytes());
        file.extend_from_slice(&1_u16.to_le_bytes());
        file.extend_from_slice(&8_000_u32.to_le_bytes());
        file.extend_from_slice(&8_000_u32.to_le_bytes());
        file.extend_from_slice(&1_u16.to_le_bytes());
        file.extend_from_slice(&8_u16.to_le_bytes());
        file.extend_from_slice(&0_u16.to_le_bytes());
        file.extend_from_slice(b"fact");
        file.extend_from_slice(&4_u32.to_le_bytes());
        file.extend_from_slice(&data.to_le_bytes());
        file.extend_from_slice(b"data");
        file.extend_from_slice(&data.to_le_bytes());
        file.resize(file.len() + data as usize, 0xFF);
        std::fs::write(path, file).unwrap();
    }

    fn size_for(properties: &AudioProperties, format: Format) -> Size {
        size_of(properties, properties.target(format))
    }

    fn target_of(source: &Path, format: Format) -> Target {
        rbl_audio::compatibility::inspect(source).unwrap().target(format)
    }

    /// What converting `source` to `format` really writes.
    fn converted_size(source: &Path, format: Format) -> u64 {
        let folder = tempfile::tempdir().unwrap();
        rbl_audio::compatibility::convert(
            source,
            &folder.path().join(format!("out.{}", format.extension())),
            format,
        )
        .unwrap()
    }

    fn flac() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../rbl-audio/tests/fixtures/stereo-96k.flac")
    }

    /// Everything under `root`, by path, with each file's bytes.
    fn tree(root: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
        fn walk(root: &Path, at: &Path, into: &mut std::collections::BTreeMap<PathBuf, Vec<u8>>) {
            for entry in std::fs::read_dir(at).unwrap() {
                let path = entry.unwrap().path();
                let relative = path.strip_prefix(root).unwrap().to_owned();
                if path.is_dir() {
                    into.insert(relative, Vec::new());
                    walk(root, &path, into);
                } else {
                    into.insert(relative, std::fs::read(&path).unwrap());
                }
            }
        }
        let mut into = std::collections::BTreeMap::new();
        walk(root, root, &mut into);
        into
    }

    /// How the sync is run: with the cache and whether the track may use it.
    #[derive(Clone, Copy, Debug)]
    enum Way {
        /// No cache: the converter writes where the sync stages.
        Direct,
        /// A cache with nothing in it.
        CacheMiss,
        /// A cache the conversion is already in.
        CacheHit,
        /// A cache, but a track that must not use it.
        Bypass,
        /// A cache too small to hold the conversion.
        CacheTooSmall,
    }

    const WAYS: [Way; 5] = [
        Way::Direct,
        Way::CacheMiss,
        Way::CacheHit,
        Way::Bypass,
        Way::CacheTooSmall,
    ];

    /// The outcome of a sync or preview of `track` as `way` runs it.
    struct Run {
        sync: Result<crate::ExportReport>,
        preview: Result<crate::plan::SyncPlan>,
        stages: Vec<String>,
        before: std::collections::BTreeMap<PathBuf, Vec<u8>>,
        after: std::collections::BTreeMap<PathBuf, Vec<u8>>,
        cache_before: std::collections::BTreeMap<PathBuf, Vec<u8>>,
        cache_after: std::collections::BTreeMap<PathBuf, Vec<u8>>,
    }

    /// How one conversion is run onto a FAT stick whose largest file is
    /// `limit` bytes.
    #[derive(Clone, Copy)]
    struct Case {
        format: CompatibilityFormat,
        way: Way,
        limit: u64,
        /// The stick holds an unfinished journal, which any step of the sync
        /// past the check would act on.
        journal: bool,
        verify_all: bool,
        /// A receipt for the conversion in the cache that understates it.
        stale_receipt: bool,
    }

    impl Case {
        fn new(format: CompatibilityFormat, way: Way, limit: u64) -> Self {
            Self {
                format,
                way,
                limit,
                journal: false,
                verify_all: false,
                stale_receipt: false,
            }
        }
    }

    /// Runs the real sync (and the preview) of one track as `case` says.
    fn run(source: &Path, case: Case) -> Run {
        let Case {
            format,
            way,
            limit,
            journal,
            verify_all,
            stale_receipt,
        } = case;
        let stick = tempfile::tempdir().unwrap();
        let cache_dir = tempfile::tempdir().unwrap();
        if journal {
            std::fs::write(stick.path().join(crate::PUBLICATION), b"unfinished").unwrap();
        }
        let cache = match way {
            Way::Direct => None,
            Way::CacheTooSmall => {
                Some(PreparationCache::new(cache_dir.path().into()).with_conversion_limit(1024))
            }
            _ => Some(PreparationCache::new(cache_dir.path().into())),
        };
        let mut one = track(source.to_owned());
        one.cache_bypass = matches!(way, Way::Bypass);
        let options = ExportOptions {
            compatibility: Some(format),
            cache: cache.as_ref(),
            verify_all,
            ..Default::default()
        };
        if matches!(way, Way::CacheHit) {
            // The conversion is already made and kept.
            cache
                .as_ref()
                .unwrap()
                .with_converted(
                    source,
                    target_of(source, format.audio()),
                    &mut |_, _| {},
                    &|| false,
                    |_, _, _| Ok(()),
                )
                .unwrap();
            if stale_receipt {
                for entry in std::fs::read_dir(cache_dir.path()).unwrap() {
                    let path = entry.unwrap().path();
                    if path.extension().is_some_and(|e| e == "json") {
                        let mut receipt: serde_json::Value =
                            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
                        if receipt.get("size").is_some() {
                            receipt["size"] = 1.into();
                            std::fs::write(&path, serde_json::to_vec(&receipt).unwrap()).unwrap();
                        }
                    }
                }
            }
        }
        let before = tree(stick.path());
        let cache_before = tree(cache_dir.path());
        let stages = RefCell::new(Vec::new());
        LIMIT.with(|cell| cell.set(Some(limit)));
        let preview =
            crate::plan::preview(stick.path(), std::slice::from_ref(&one), &[], &[], &options);
        let sync = crate::export_cancellable(
            stick.path(),
            &[one],
            &[],
            &[],
            &options,
            &mut |event| stages.borrow_mut().push(event.stage.to_owned()),
            &|| false,
        );
        LIMIT.with(|cell| cell.set(None));
        let after = tree(stick.path());
        Run {
            sync,
            preview,
            stages: stages.into_inner(),
            before,
            after,
            cache_before,
            cache_after: tree(cache_dir.path()),
        }
    }

    /// The conversion fits a stick whose limit is its size, and is refused at
    /// one byte less, by the preview and the sync, with the stick untouched,
    /// whichever way it is made.
    fn assert_boundary(
        path: &Path,
        format: CompatibilityFormat,
        ways: &[Way],
        verify_all: bool,
        stale: bool,
    ) {
        let size = converted_size(path, format.audio());
        for &way in ways {
            on(FileSystem::Fat, || {
                let at = |limit, journal| {
                    run(
                        path,
                        Case {
                            journal,
                            verify_all,
                            stale_receipt: stale,
                            ..Case::new(format, way, limit)
                        },
                    )
                };
                // Just under: one byte of room to spare is room enough.
                let fits = at(size, false);
                let label =
                    format!("{path:?} {format:?} {way:?} verify_all {verify_all} limit {size}");
                assert!(
                    fits.preview.is_ok(),
                    "{label}: preview {:?}",
                    fits.preview.as_ref().err()
                );
                assert!(fits.sync.is_ok(), "{label}: {:?}", fits.sync.as_ref().err());
                assert_ne!(fits.stages.len(), 0);

                // Over by one byte: refused, and nothing is changed.
                let over = at(size - 1, true);
                let label = format!("{path:?} {format:?} {way:?} verify_all {verify_all}");
                let sync_error = over
                    .sync
                    .as_ref()
                    .err()
                    .unwrap_or_else(|| panic!("{label}: not refused"));
                let preview_error = over
                    .preview
                    .as_ref()
                    .err()
                    .unwrap_or_else(|| panic!("{label}: preview not refused"));
                for error in [sync_error, preview_error] {
                    assert!(refused_at(error, size - 1), "{label}: {error}");
                }
                assert_eq!(over.stages, Vec::<String>::new(), "{label}: progress");
                assert_eq!(over.before, over.after, "{label}: the stick was touched");
                assert_eq!(
                    over.after
                        .get(Path::new(crate::PUBLICATION))
                        .map(Vec::as_slice),
                    Some(&b"unfinished"[..])
                );
                if verify_all {
                    assert_eq!(
                        over.cache_before, over.cache_after,
                        "{label}: a full check read or wrote the preparation cache"
                    );
                }
            });
        }
    }

    fn refused_at(error: &ExportError, limit: u64) -> bool {
        matches!(error, ExportError::Conflict(message)
            if message.contains(&format!("FAT32 stick holds no file of {} bytes", limit + 1)))
    }

    /// The same sync, a file just under the limit and a file at the limit
    /// (that is, over what the stick holds by one byte), for every way a
    /// conversion is made, to both audio formats a codec of unknown length
    /// can be converted to. The preview and the sync agree each time.
    #[test]
    fn an_unknown_length_codec_is_measured_before_the_stick_is_touched_whichever_way_it_is_converted(
    ) {
        let source = tempfile::tempdir().unwrap();
        let path = source.path().join("voice.wav");
        mulaw(&path, 8_000);
        let probe = rbl_audio::compatibility::inspect(&path).unwrap();
        // The point of the fixture: the converter is not told the length.
        assert!(
            !probe.compatible && probe.conversion_frames.is_none(),
            "{probe:?}"
        );
        assert!(probe.converted_pcm_bytes(probe.target(Format::Wav)).is_none());
        for format in [CompatibilityFormat::Wav, CompatibilityFormat::Aiff] {
            assert_boundary(&path, format, &WAYS, false, false);
        }
    }

    /// The prior behaviour, spelled out: with no limit in force the same
    /// conversion goes through, which is what a stick that holds it must do.
    #[test]
    fn the_same_conversion_is_taken_where_the_file_system_holds_it() {
        let source = tempfile::tempdir().unwrap();
        let path = source.path().join("voice.wav");
        mulaw(&path, 8_000);
        let size = converted_size(&path, Format::Wav);
        for file_system in [FileSystem::Other("exfat".into()), FileSystem::Unknown] {
            for way in WAYS {
                on(file_system.clone(), || {
                    let run = run(&path, Case::new(CompatibilityFormat::Wav, way, size - 1));
                    assert!(run.sync.is_ok(), "{way:?}: {:?}", run.sync.err());
                    assert!(run.preview.is_ok());
                });
            }
        }
    }

    /// A conversion that is remade between the check and the copy, and then
    /// does not fit, stops the sync; it is not left out with a warning. Run
    /// as the sync runs it, with the limit tightened once the sync is under
    /// way, for each way a conversion is made.
    #[test]
    fn a_conversion_over_the_limit_after_the_check_stops_the_sync_for_every_way_it_is_made() {
        let source = tempfile::tempdir().unwrap();
        let path = source.path().join("voice.wav");
        mulaw(&path, 8_000);
        let size = converted_size(&path, Format::Wav);
        for way in WAYS {
            let stick = tempfile::tempdir().unwrap();
            let cache_dir = tempfile::tempdir().unwrap();
            let cache = match way {
                Way::Direct => None,
                Way::CacheTooSmall => {
                    Some(PreparationCache::new(cache_dir.path().into()).with_conversion_limit(1024))
                }
                _ => Some(PreparationCache::new(cache_dir.path().into())),
            };
            let mut one = track(path.clone());
            one.cache_bypass = matches!(way, Way::Bypass);
            let options = ExportOptions {
                compatibility: Some(CompatibilityFormat::Wav),
                cache: cache.as_ref(),
                ..Default::default()
            };
            if matches!(way, Way::CacheHit) {
                cache
                    .as_ref()
                    .unwrap()
                    .with_converted(&path, target_of(&path, Format::Wav), &mut |_, _| {}, &|| false, |_, _, _| {
                        Ok(())
                    })
                    .unwrap();
            }
            on(FileSystem::Fat, || {
                LIMIT.with(|cell| cell.set(Some(size)));
                let result = crate::export_cancellable(
                    stick.path(),
                    &[one],
                    &[],
                    &[],
                    &options,
                    // The check has passed by the first track's progress.
                    &mut |event| {
                        if event.stage == "copying" {
                            LIMIT.with(|cell| cell.set(Some(size - 1)));
                        }
                    },
                    &|| false,
                );
                LIMIT.with(|cell| cell.set(None));
                let error =
                    result.expect_err(&format!("{way:?}: the sync went on without the track"));
                assert!(refused_at(&error, size - 1), "{way:?}: {error}");
            });
            // Nothing was published: no track, no audio.
            assert!(
                !tree(stick.path())
                    .keys()
                    .any(|path| path.extension().is_some_and(|e| e == "wav")),
                "{way:?}"
            );
        }
    }

    /// A known frame count of a codec the converter decodes exactly, such as
    /// FLAC, gives the exact size of a WAV or AIFF, and a bound over what an
    /// MP3 comes to. The long case: the bound for a day of audio at 44.1 kHz
    /// fits the stick, and the bound for 30 hours does not.
    #[test]
    fn the_estimates_are_exact_for_pcm_and_never_below_what_an_mp3_writes() {
        let probe = rbl_audio::compatibility::inspect(&flac()).unwrap();
        assert!(
            !probe.compatible && probe.conversion_frames.is_some(),
            "{probe:?}"
        );
        for format in [Format::Wav, Format::Aiff] {
            let Size::Exact(bytes) = size_for(&probe, format) else {
                panic!("{format:?} is not exact")
            };
            assert_eq!(bytes, converted_size(&flac(), format), "{format:?}");
        }
        let Size::AtMost(bound) = size_for(&probe, Format::Mp3) else {
            panic!("MP3 has no bound")
        };
        let real = converted_size(&flac(), Format::Mp3);
        assert!(
            bound >= real,
            "bound {bound} is under the {real} bytes written"
        );
        // Not absurdly above: the fixed slack of seconds and overhead, on a
        // short file, and a small margin on a long one.
        assert!(bound < real + 128 * 1024, "{bound} {real}");

        let hours = |hours: u64| AudioProperties {
            mp4_file_type: None,
            compatible: false,
            sample_rate: Some(44_100),
            bit_depth: Some(24),
            channels: Some(2),
            frames: Some(44_100 * 3600 * hours),
            mp3_gapless: None,
            conversion_frames: Some(44_100 * 3600 * hours),
        };
        // 320 kbit/s is 144,000,000 bytes an hour.
        let Size::AtMost(day) = size_for(&hours(24), Format::Mp3) else {
            panic!()
        };
        assert!((3_456_000_000..FAT).contains(&day), "{day}");
        let Size::AtMost(long) = size_for(&hours(30), Format::Mp3) else {
            panic!()
        };
        assert!(long > FAT, "{long}");
        // A length that overflows is a length that is not known to fit.
        let huge = AudioProperties {
            conversion_frames: Some(u64::MAX / 2),
            frames: None,
            ..hours(1)
        };
        assert!(matches!(size_for(&huge, Format::Mp3), Size::Unknown));
    }

    /// A codec whose length only the decoder knows (AAC, Vorbis, MP3, ...)
    /// has no size before it is decoded, whatever its container declares.
    #[test]
    fn a_declared_length_is_not_evidence_for_a_codec_of_unknown_length() {
        let declared = |frames: Option<u64>| AudioProperties {
            mp4_file_type: Some(4),
            compatible: false,
            sample_rate: Some(48_000),
            bit_depth: None,
            channels: Some(2),
            frames,
            mp3_gapless: None,
            conversion_frames: None,
        };
        // Ten minutes of 48 kHz audio, or nothing declared at all.
        for frames in [Some(48_000 * 600), Some(1), None] {
            for format in [Format::Wav, Format::Aiff, Format::Mp3] {
                assert!(
                    matches!(size_for(&declared(frames), format), Size::Unknown),
                    "{frames:?} {format:?}"
                );
            }
        }
        // And a count the converter enforces still needs a rate.
        let firm_no_rate = AudioProperties {
            sample_rate: None,
            conversion_frames: Some(48_000),
            ..declared(Some(48_000))
        };
        assert!(matches!(size_for(&firm_no_rate, Format::Wav), Size::Unknown));
    }

    /// The firm codecs keep the cheap path: FLAC and PCM are sized from the
    /// count the converter enforces, and nothing is decoded to check them.
    #[test]
    fn a_track_with_an_enforced_length_is_sized_without_being_decoded() {
        let stick = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let cache_dir = tempfile::tempdir().unwrap();
        let cache = PreparationCache::new(cache_dir.path().into());
        // A mono PCM WAV of a gigabyte, whose conversion would take far longer
        // than this test: only its size can have been used. (Its limit is the
        // real one, so a conversion of 4 GiB less a byte is on the fits side.)
        let under = source.path().join("under.wav");
        mono_wav(&under, 715_827_872);
        for track in [track(under.clone()), track(flac())] {
            on(FileSystem::Fat, || {
                for cache in [None, Some(&cache)] {
                    refuse_oversize(
                        stick.path(),
                        std::slice::from_ref(&track),
                        Some(CompatibilityFormat::Wav),
                        cache,
                        &|| false,
                    )
                    .unwrap();
                }
            });
        }
        assert!(
            cache.converted_size(&under, target_of(&flac(), Format::Wav)).is_none()
                && cache.converted_size(&flac(), target_of(&flac(), Format::Wav)).is_none(),
            "a track of enforced length was converted to be checked"
        );
        assert_eq!(std::fs::read_dir(stick.path()).unwrap().count(), 0);
    }

    /// What the last version of this check believed: the frame count a
    /// container declares, doubled, plus two seconds.
    fn declared_bound(properties: &AudioProperties, target: Format) -> u64 {
        let frames = resampled(properties.frames.unwrap(), properties.sample_rate.unwrap())
            .unwrap()
            .checked_mul(2)
            .unwrap()
            + 2 * u64::from(RATE);
        match target {
            Format::Mp3 => mp3_bytes(frames).unwrap(),
            Format::Wav => frames * 4 + 44,
            Format::Aiff => frames * 4 + 54,
        }
    }

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../rbl-audio/tests/fixtures")
            .join(name)
    }

    /// Real files whose container says one second and whose audio is six:
    /// an M4A whose `mdhd` duration is understated, which the decoder reads to
    /// its end, and an MP3 that is two files end to end and keeps the first
    /// one's Xing count. The converter is not told their length, so what they
    /// come to is only known by converting them, and that is done away from
    /// the stick, whichever way the sync makes them.
    #[test]
    fn a_container_that_understates_its_length_is_measured_before_the_stick_is_touched() {
        // The MP3 twin of this fixture is now copied unchanged at any rate (#217),
        // so only the M4A still reaches the converter.
        for name in ["understated-duration-22k.m4a"] {
            let path = fixture(name);
            let probe = rbl_audio::compatibility::inspect(&path).unwrap();
            assert!(
                !probe.compatible && probe.conversion_frames.is_none(),
                "{name}: {probe:?}"
            );
            // It does say about a second (22,050 frames at 22.05 kHz).
            let declared = probe.frames.unwrap_or_else(|| panic!("{name}: {probe:?}"));
            assert!(declared < 30_000, "{name}: declares {declared} frames");
            for format in [
                CompatibilityFormat::Wav,
                CompatibilityFormat::Aiff,
                CompatibilityFormat::Mp3,
            ] {
                let real = converted_size(&path, format.audio());
                // Whatever the container declares is not evidence.
                assert!(matches!(size_for(&probe, format.audio()), Size::Unknown));
                // The M4A holds six times what it declares, and the prior
                // logic would have passed a stick that cannot hold it. The
                // MP3 reader of this build stops at the Xing count, so the
                // MP3 holds what it declares (the case is the same sync).
                let outgrows = declared_bound(&probe, format.audio()) < real - 1;
                assert_eq!(
                    outgrows,
                    name == "understated-duration-22k.m4a",
                    "{name} {format:?} {real}"
                );
                // The MP3 encoder is slow in a test build: two ways of making
                // it are enough (the others do not depend on the format).
                let ways = if matches!(format, CompatibilityFormat::Mp3) {
                    &WAYS[..2]
                } else {
                    &WAYS[..]
                };
                assert_boundary(&path, format, ways, false, false);
            }
        }
    }

    /// An Ogg Vorbis file whose last page says one second. Ogg is decodable
    /// now, and its final granule is the timeline declaration, so the sync
    /// converts the declared second; the length is still known only by
    /// converting (Vorbis has no exact-size frame count), so a stick too
    /// small for it is refused before anything is written.
    #[test]
    fn an_ogg_file_converts_on_its_declared_timeline() {
        let path = fixture("understated-duration-22k.ogg");
        let probe = rbl_audio::compatibility::inspect(&path).unwrap();
        assert!(!probe.compatible && probe.conversion_frames.is_none(), "{probe:?}");
        assert_eq!(probe.sample_rate, Some(22_050), "{probe:?}");
        assert_eq!(probe.frames, Some(22_050), "{probe:?}");
        for format in [CompatibilityFormat::Wav, CompatibilityFormat::Aiff] {
            assert!(
                matches!(size_for(&probe, format.audio()), Size::Unknown),
                "{format:?}: a declared Vorbis granule is not an enforced frame count"
            );
            assert_boundary(&path, format, &WAYS, false, false);
        }
        let stick = tempfile::tempdir().unwrap();
        on(FileSystem::Fat, || {
            for cache in [None, Some(&PreparationCache::new(stick.path().join("c")))] {
                refuse_oversize(
                    stick.path(),
                    &[track(path.clone())],
                    Some(CompatibilityFormat::Wav),
                    cache,
                    &|| false,
                )
                .unwrap();
            }
        });
    }

    /// A full check does not take the preparation cache's word for a probe or
    /// a conversion: the evidence is the source itself. Run with a receipt in
    /// the cache that says the conversion is one byte, and with an empty
    /// cache that the check must leave as it is.
    #[test]
    fn a_full_check_does_not_use_what_the_cache_holds() {
        let path = fixture("understated-duration-22k.m4a");
        let format = CompatibilityFormat::Wav;
        let size = converted_size(&path, format.audio());
        // The receipt is not believed for a full check, nor for an ordinary one.
        assert_boundary(&path, format, &WAYS, true, true);
        assert_boundary(&path, format, &WAYS, false, true);
        // And a full check with a cold cache neither reads nor fills it.
        for way in [Way::CacheMiss, Way::CacheHit] {
            on(FileSystem::Fat, || {
                let run = run(
                    &path,
                    Case {
                        verify_all: true,
                        journal: true,
                        ..Case::new(format, way, size - 1)
                    },
                );
                assert!(run.sync.is_err() && run.preview.is_err(), "{way:?}");
                assert_eq!(run.cache_before, run.cache_after, "{way:?}");
            });
        }
    }

    /// A receipt that is not what the cache holds is not a size.
    #[test]
    fn a_receipt_that_disagrees_with_the_cached_file_is_not_a_size() {
        let path = fixture("understated-duration-22k.m4a");
        let cache_dir = tempfile::tempdir().unwrap();
        let cache = PreparationCache::new(cache_dir.path().into());
        cache
            .with_converted(&path, target_of(&path, Format::Wav), &mut |_, _| {}, &|| false, |_, _, _| {
                Ok(())
            })
            .unwrap();
        let real = cache.converted_size(&path, target_of(&path, Format::Wav)).unwrap();
        assert_eq!(real, converted_size(&path, Format::Wav));
        for entry in std::fs::read_dir(cache_dir.path()).unwrap() {
            let receipt = entry.unwrap().path();
            if receipt.extension().is_some_and(|e| e == "json") {
                let mut value: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(&receipt).unwrap()).unwrap();
                if value.get("size").is_some() {
                    value["size"] = 1.into();
                    std::fs::write(&receipt, serde_json::to_vec(&value).unwrap()).unwrap();
                }
            }
        }
        assert_eq!(cache.converted_size(&path, target_of(&path, Format::Wav)), None);
    }

    /// A read that fails for want of the source proves nothing about the
    /// track. It stops the sync before the stick is touched; it is not a
    /// track the sync reports and goes on without.
    #[cfg(unix)]
    #[test]
    fn a_source_that_cannot_be_read_stops_the_sync_before_the_stick_is_touched() {
        use std::os::unix::fs::PermissionsExt;
        let source = tempfile::tempdir().unwrap();
        let path = source.path().join("locked.m4a");
        std::fs::copy(fixture("understated-duration-22k.m4a"), &path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::File::open(&path).is_ok() {
            return; // permissions are not enforced for this user
        }
        let stick = tempfile::tempdir().unwrap();
        let cache_dir = tempfile::tempdir().unwrap();
        let cache = PreparationCache::new(cache_dir.path().into());
        std::fs::write(stick.path().join(crate::PUBLICATION), b"unfinished").unwrap();
        let before = tree(stick.path());
        on(FileSystem::Fat, || {
            for cache in [None, Some(&cache)] {
                let options = ExportOptions {
                    compatibility: Some(CompatibilityFormat::Wav),
                    cache,
                    ..Default::default()
                };
                let stages = RefCell::new(Vec::<String>::new());
                let result = crate::export_cancellable(
                    stick.path(),
                    &[track(path.clone())],
                    &[],
                    &[],
                    &options,
                    &mut |event| stages.borrow_mut().push(event.stage.to_owned()),
                    &|| false,
                );
                assert!(
                    matches!(&result, Err(ExportError::TrackSourceIo { title, path, source })
                        if source.kind() == std::io::ErrorKind::PermissionDenied
                            && title == "Long Mix" && path.ends_with("locked.m4a")),
                    "{result:?}"
                );
                assert!(stages.borrow().is_empty());
                assert_eq!(tree(stick.path()), before);
                let preview =
                    crate::plan::preview(stick.path(), &[track(path.clone())], &[], &[], &options);
                // The estimate and the sync stop for the same track, and say so.
                let message = preview.as_ref().unwrap_err().to_string();
                assert!(
                    matches!(&preview, Err(ExportError::TrackSourceIo { title, .. }) if title == "Long Mix"),
                    "{preview:?}"
                );
                assert!(message.contains("'Long Mix'") && message.contains("locked.m4a"), "{message}");
                assert_eq!(message, result.as_ref().unwrap_err().to_string());
            }
        });
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    /// Only a source that is not audio is left for the sync; a failed read is
    /// not.
    #[test]
    fn only_audio_that_is_not_audio_is_left_for_the_sync() {
        let named = track(PathBuf::from("/music/Mix.flac"));
        assert!(matches!(
            unreadable(&named, AudioError::Unsupported("x".into())),
            Ok(Measured::Unreadable)
        ));
        assert!(matches!(
            unreadable(&named, AudioError::NoTrack),
            Ok(Measured::Unreadable)
        ));
        let io = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        assert!(matches!(
            unreadable(&named, AudioError::Io(io)),
            Err(ExportError::TrackSourceIo { ref title, ref path, ref source })
                if title == "Long Mix" && path.contains("Mix.flac")
                    && source.kind() == std::io::ErrorKind::PermissionDenied
        ));
    }

    /// A cancelled check is a cancelled sync, not a refusal.
    #[test]
    fn a_check_that_is_cancelled_while_measuring_stops_with_cancelled() {
        let source = tempfile::tempdir().unwrap();
        let path = source.path().join("voice.wav");
        mulaw(&path, 8_000);
        let stick = tempfile::tempdir().unwrap();
        on(FileSystem::Fat, || {
            LIMIT.with(|cell| cell.set(Some(1000)));
            let result = refuse_oversize(
                stick.path(),
                &[track(path.clone())],
                Some(CompatibilityFormat::Wav),
                None,
                &|| true,
            );
            LIMIT.with(|cell| cell.set(None));
            assert!(matches!(result, Err(ExportError::Cancelled)), "{result:?}");
        });
    }

    /// A source that cannot be decoded is not a file the stick cannot hold;
    /// the sync reports it track by track as it always did.
    #[test]
    fn a_source_that_cannot_be_read_is_left_for_the_sync_to_report() {
        let source = tempfile::tempdir().unwrap();
        let path = source.path().join("broken.ogg");
        std::fs::write(&path, b"not audio at all").unwrap();
        let stick = tempfile::tempdir().unwrap();
        on(FileSystem::Fat, || {
            refuse_oversize(
                stick.path(),
                &[track(path.clone())],
                Some(CompatibilityFormat::Wav),
                None,
                &|| false,
            )
            .unwrap();
        });
    }

    /// A Spotify track URI is no file on Windows: `metadata` fails with os
    /// error 123 before the FAT size check could skip it (#623).
    #[test]
    fn the_spotify_rule_matches_only_that_uri_on_windows_with_error_123() {
        use crate::incremental::unavailable_spotify_audio_on as rule;
        let uri = Path::new("spotify:track:6rqhFgbbKwnb9MLmUQDhG6");
        let invalid = std::io::Error::from_raw_os_error(123);
        assert!(rule(true, uri, &invalid));
        assert!(!rule(false, uri, &invalid));
        assert!(!rule(true, Path::new("missing|local.mp3"), &invalid));
        assert!(!rule(true, uri, &std::io::Error::from_raw_os_error(5)));
    }

    #[cfg(windows)]
    #[test]
    fn a_spotify_source_does_not_stop_the_size_check_on_a_fat_stick() {
        let source = tempfile::tempdir().unwrap();
        let stick = tempfile::tempdir().unwrap();
        let spotify = track(PathBuf::from("spotify:track:6rqhFgbbKwnb9MLmUQDhG6"));
        let other = track(PathBuf::from("missing|local.mp3"));
        let local = mix(source.path(), FAT + 1);
        on(FileSystem::Fat, || {
            refuse_oversize(stick.path(), &[spotify.clone()], None, None, &|| false).unwrap();
            assert!(matches!(
                refuse_oversize(stick.path(), &[other.clone()], None, None, &|| false),
                Err(ExportError::TrackSourceIo { source: error, .. }) if error.raw_os_error() == Some(123)
            ));
            assert!(refused(&refuse_oversize(stick.path(), &[spotify, local], None, None, &|| false).unwrap_err()));
        });
    }

    /// A source the OS will not stat (neither missing nor a Spotify URI) stops a
    /// FAT sync, and the refusal names that track, its file and the OS's
    /// reason, not the bare error. A stick that takes any file size never
    /// stats the source here (#774, #834).
    #[test]
    fn a_source_that_cannot_be_statted_is_refused_naming_the_track_and_the_cause() {
        let source = tempfile::tempdir().unwrap();
        let stick = tempfile::tempdir().unwrap();
        let before = tree(stick.path());
        let good = mix(source.path(), 1000);
        let mut bad = track(PathBuf::from("bad\0name.mp3"));
        bad.id = 2;
        bad.title = "Broken Name".into();
        on(FileSystem::Fat, || {
            let error = refuse_oversize(stick.path(), &[good.clone(), bad.clone()], None, None, &|| false).unwrap_err();
            assert!(
                matches!(&error, ExportError::TrackSourceIo { title, path, source }
                    if title == "Broken Name" && path.starts_with("bad")
                        && source.kind() == std::io::ErrorKind::InvalidInput),
                "{error:?}"
            );
            let message = error.to_string();
            assert!(message.contains("'Broken Name'") && message.contains("bad"), "{message}");
            assert!(message.starts_with("Could not prepare audio for export:"), "{message}");
            // The NUL in the name is shown as a replacement, never raw.
            assert!(!message.chars().any(char::is_control), "{message:?}");
            // Judged ahead of recovery: the sync reports the same refusal.
            let (result, stages, _) = sync(stick.path(), &[good.clone(), bad.clone()]);
            assert_eq!(result.unwrap_err().to_string(), message);
            assert_eq!(stages, [] as [std::string::String; 0]);
        });
        assert_eq!(tree(stick.path()), before);
        on(FileSystem::Other("exfat".into()), || {
            refuse_oversize(stick.path(), &[good.clone(), bad.clone()], None, None, &|| false).unwrap();
        });
    }

    /// The same, for the failure a user can actually meet: a music folder the
    /// account may not search.
    #[cfg(unix)]
    #[test]
    fn a_source_in_a_folder_that_denies_access_is_refused_with_its_title_path_and_reason() {
        use std::os::unix::fs::PermissionsExt;
        let source = tempfile::tempdir().unwrap();
        let folder = source.path().join("locked");
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("song.mp3");
        sparse(&path, 1000);
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o000)).unwrap();
        let denied = std::fs::metadata(&path).is_err();
        let stick = tempfile::tempdir().unwrap();
        let mut locked = track(path.clone());
        locked.title = "Locked Song".into();
        if denied {
            on(FileSystem::Fat, || {
                let error = refuse_oversize(stick.path(), &[locked.clone()], None, None, &|| false).unwrap_err();
                assert!(
                    matches!(&error, ExportError::TrackSourceIo { title, path: shown, source }
                        if title == "Locked Song" && shown.ends_with("locked/song.mp3")
                            && source.kind() == std::io::ErrorKind::PermissionDenied),
                    "{error:?}"
                );
                assert!(error.to_string().contains("Permission denied"), "{error}");
            });
        }
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    /// Naming a track changes the message, not what the error is: it still
    /// reads as a source failure, never as the stick's.
    #[test]
    fn a_named_source_failure_keeps_its_cause_and_is_not_the_sticks_failure() {
        let named = ExportError::unreadable_source(
            &track(PathBuf::from("/music/a.mp3")),
            std::io::Error::from(std::io::ErrorKind::PermissionDenied),
        );
        assert!(named.source_io().is_some());
        assert!(ExportError::naming_source(ExportError::AudioSourceIo(std::io::Error::other("x")), &track(PathBuf::from("/m/b.mp3")))
            .to_string().contains("'Long Mix' (/m/b.mp3)"));
        assert!(matches!(
            ExportError::naming_source(ExportError::Cancelled, &track(PathBuf::from("/m/b.mp3"))),
            ExportError::Cancelled
        ));
    }

    #[test]
    fn a_conversion_whose_length_was_unknown_is_refused_before_it_is_copied() {
        let stick = tempfile::tempdir().unwrap();
        on(FileSystem::Fat, || {
            refuse_converted(stick.path(), "Mix", FAT).unwrap();
            let error = refuse_converted(stick.path(), "Mix", FAT + 1).unwrap_err();
            assert!(refused(&error), "{error}");
        });
        on(FileSystem::Other("exfat".into()), || {
            refuse_converted(stick.path(), "Mix", FAT + 1).unwrap();
        });
    }
}
