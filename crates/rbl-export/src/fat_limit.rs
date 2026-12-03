//! The one-file size limit of a FAT destination, checked before a sync starts.
//!
//! A FAT stick cannot hold a file of 4 GiB or more. A copy that reaches the
//! limit fails only there, after the directories, the recovery, the lock and
//! every copy before it, so the refusal is made first, from sizes the sync
//! already reads without moving any audio: a direct copy is the source file's
//! own size, and a compatibility conversion's size follows from the frame
//! count its probe reads. exFAT and the other file systems have no such limit
//! and are not asked for one.

use std::path::Path;

use crate::{cache::PreparationCache, CompatibilityFormat, ExportError, Result, SourceTrack};
use rbl_audio::compatibility::Format;

/// How a file's size came about, for the message that names it.
enum Output {
    /// The source file is copied as it is.
    Copy,
    /// The source is converted to this format.
    Conversion(Format),
}

#[cfg(test)]
thread_local! {
    /// A file system standing in for the destination's, so a test needs no
    /// FAT image. `None` asks the operating system.
    pub(crate) static FILE_SYSTEM: std::cell::RefCell<Option<rbl_core::file_system::FileSystem>> = const { std::cell::RefCell::new(None) };
}

/// The largest file `destination`'s file system holds, `None` for no limit.
fn limit(destination: &Path) -> Option<u64> {
    #[cfg(test)]
    if let Some(file_system) = FILE_SYSTEM.with(|injected| injected.borrow().clone()) {
        return file_system.max_file_bytes();
    }
    rbl_core::file_system::max_file_bytes(destination)
}

/// Refuses a sync that would write a file the destination cannot hold,
/// before it touches the destination.
///
/// Only files the sync would write are checked: a track the stick already
/// holds, or carries without its audio, is not copied. Nothing here moves
/// audio; a probe that fails is left for the sync to report.
pub(crate) fn refuse_oversize(
    destination: &Path,
    tracks: &[SourceTrack],
    compatibility: Option<CompatibilityFormat>,
    cache: Option<&PreparationCache>,
) -> Result<()> {
    let Some(limit) = limit(destination) else {
        return Ok(());
    };
    let mut found: Vec<(&SourceTrack, u64, Output)> = Vec::new();
    for track in tracks
        .iter()
        .filter(|track| !track.device.as_ref().is_some_and(|device| device.preserve))
    {
        let Ok(metadata) = std::fs::metadata(&track.source_path) else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let size = metadata.len();
        let (bytes, output) = match compatibility {
            None => (size, Output::Copy),
            Some(target) => {
                let properties = match cache {
                    Some(cache) => cache.properties(&track.source_path).ok(),
                    None => rbl_audio::compatibility::inspect(&track.source_path).ok(),
                };
                match properties {
                    Some(properties) if properties.compatible => (size, Output::Copy),
                    Some(properties) => match converted_bytes(&properties, target.audio()) {
                        Some(bytes) => (bytes, Output::Conversion(target.audio())),
                        None => continue,
                    },
                    None => continue,
                }
            }
        };
        if bytes > limit && crate::on_stick(destination, &track.source_path).is_none() {
            found.push((track, bytes, output));
        }
    }
    let Some((track, bytes, output)) = found.first() else {
        return Ok(());
    };
    let what = match output {
        Output::Copy => format!("'{}' is {bytes} bytes", track.title),
        Output::Conversion(format) => format!(
            "'{}' would be {bytes} bytes once converted to {}",
            track.title,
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

/// Refuses to copy a finished conversion of `bytes` bytes that the
/// destination cannot hold: the case `refuse_oversize` could not see because
/// the decoded length is only known after decoding.
pub(crate) fn refuse_converted(destination: &Path, title: &str, bytes: u64) -> Result<()> {
    match limit(destination) {
        Some(limit) if bytes > limit => Err(ExportError::Conflict(format!(
            "'{title}' is {bytes} bytes once converted, and a FAT32 stick holds no file of {} bytes or more (4 GiB). \
             Format the stick as exFAT or leave the track out of the sync.",
            limit.saturating_add(1)
        ))),
        _ => Ok(()),
    }
}

/// What converting the track writes, when its probe says: exact for PCM, and
/// for MP3 the bytes of the whole frames alone, which the real file only
/// exceeds. `None` when the decoded length is not known before decoding.
fn converted_bytes(
    properties: &rbl_audio::compatibility::AudioProperties,
    target: Format,
) -> Option<u64> {
    match target {
        Format::Wav | Format::Aiff => properties.converted_pcm_bytes(target),
        Format::Mp3 => {
            let rate = u64::from(properties.sample_rate.filter(|rate| *rate > 0)?);
            let frames = properties
                .conversion_frames?
                .checked_mul(u64::from(rbl_audio::compatibility::RATE))?
                / rate;
            // 320 kbit/s at 44.1 kHz is 1044.9 bytes for each 1152 samples.
            (frames / 1152).checked_mul(1044)
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::{ExportOptions, ExportProgress};
    use rbl_audio::compatibility::AudioProperties;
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

    /// A WAV whose `data` chunk claims `data` bytes of 16-bit mono 22.05 kHz
    /// PCM, which a player cannot read as it is: converting it to 44.1 kHz
    /// stereo writes `4 * data + 44` bytes, from a file a quarter that size.
    fn mono_wav(path: &Path, data: u32) {
        let mut header = Vec::new();
        header.extend_from_slice(b"RIFF");
        header.extend_from_slice(&data.saturating_add(36).to_le_bytes());
        header.extend_from_slice(b"WAVEfmt ");
        header.extend_from_slice(&16_u32.to_le_bytes());
        // PCM, one channel, 22,050 frames a second, 44,100 bytes a second.
        header.extend_from_slice(&1_u16.to_le_bytes());
        header.extend_from_slice(&1_u16.to_le_bytes());
        header.extend_from_slice(&22_050_u32.to_le_bytes());
        header.extend_from_slice(&44_100_u32.to_le_bytes());
        header.extend_from_slice(&2_u16.to_le_bytes());
        header.extend_from_slice(&16_u16.to_le_bytes());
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
            refuse_oversize(stick.path(), &below, None, None).unwrap();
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
                &refuse_oversize(stick.path(), &at, None, None).unwrap_err()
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
                refuse_oversize(stick.path(), &tracks, None, None).unwrap();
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
            let message = refuse_oversize(stick.path(), &tracks, None, None)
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
            refuse_oversize(stick.path(), &[held, preserved, missing], None, None).unwrap();
        });
    }

    #[test]
    fn a_conversion_over_the_limit_is_refused_from_a_file_that_is_not() {
        let source = tempfile::tempdir().unwrap();
        let stick = tempfile::tempdir().unwrap();
        let out = |data: u32| u64::from(data) * 4 + 44;
        // The two sides of the limit, each from a source of a quarter the size.
        let (just_under, just_over) = (1_073_741_812_u32, 1_073_741_814_u32);
        assert!(out(just_under) <= FAT && out(just_over) > FAT);
        let under = source.path().join("under.wav");
        let over = source.path().join("over.wav");
        mono_wav(&under, just_under);
        mono_wav(&over, just_over);
        on(FileSystem::Fat, || {
            let wav = Some(CompatibilityFormat::Wav);
            refuse_oversize(stick.path(), &[track(under.clone())], wav, None).unwrap();
            let error =
                refuse_oversize(stick.path(), &[track(over.clone())], wav, None).unwrap_err();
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
                refuse_oversize(stick.path(), &[track(over.clone())], wav, None).unwrap()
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

    fn properties(rate: u32, frames: u64) -> AudioProperties {
        AudioProperties {
            mp4_file_type: None,
            compatible: false,
            sample_rate: Some(rate),
            bit_depth: Some(24),
            channels: Some(2),
            frames: Some(frames),
            mp3_gapless: None,
            conversion_frames: Some(frames),
        }
    }

    #[test]
    fn a_pcm_conversion_is_four_bytes_a_frame_and_its_header() {
        let under = (FAT - 44) / 4;
        assert_eq!(
            converted_bytes(&properties(44_100, under), Format::Wav),
            Some(under * 4 + 44)
        );
        assert!(converted_bytes(&properties(44_100, under), Format::Wav).unwrap() <= FAT);
        assert!(converted_bytes(&properties(44_100, under + 1), Format::Wav).unwrap() > FAT);
        // A 96 kHz source is resampled to 44.1 kHz first.
        assert_eq!(
            converted_bytes(&properties(96_000, 96_000 * 10), Format::Aiff),
            Some(44_100 * 10 * 4 + 54)
        );
    }

    #[test]
    fn an_mp3_conversion_is_never_estimated_above_what_it_writes() {
        let hour = properties(44_100, 44_100 * 3600);
        let floor = converted_bytes(&hour, Format::Mp3).unwrap();
        // 320 kbit/s is 144,000,000 bytes an hour.
        assert!(floor <= 144_000_000 && floor > 143_000_000, "{floor}");
        let unknown = AudioProperties {
            conversion_frames: None,
            ..hour
        };
        assert_eq!(converted_bytes(&unknown, Format::Mp3), None);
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
            refuse_converted(stick.path(), "Mix", FAT + 1).unwrap()
        });
    }
}
