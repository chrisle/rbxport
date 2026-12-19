//! Audio placement shared by planning and staging. No media is written here.
use super::{
    CompatibilityFormat, ExportError, Layout, ManifestTrack, Result, SourceTrack,
    analysis_directory, analysis_slot_key, audio_reservation_key, cache, copy_stamp, fat_file_name,
    fat_safe, file_hash_cancellable, files_equal, historical_audio_alias, incremental,
    is_device_gone, owns_library_file, path_key, same_copy, same_file, source_stamp, under,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

pub(super) struct PreparedAudio {
    pub place: Layout,
    pub size: u64,
    pub modified: i64,
    pub absent: bool,
    pub conversion: Option<rbl_audio::compatibility::Target>,
    pub expected_absent: bool,
}

pub(super) enum AudioPreparation<T = PreparedAudio> {
    Missing,
    Failed(String),
    Ready(T),
}

fn fitted_conversion_name(stem: &str, suffix: &str) -> String {
    let mut end = stem.len().min(super::FILE_NAME_MAX - suffix.len());
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{suffix}", &stem[..end])
}

fn converted_audio_path(
    destination: &Path,
    place: &Layout,
    export_id: u32,
    target: rbl_audio::compatibility::Target,
    previous: Option<&ManifestTrack>,
    reservations: &BTreeMap<String, usize>,
    analysis_available: impl Fn(&str) -> Result<bool>,
) -> Result<(String, String)> {
    let parent = place
        .audio
        .rsplit_once('/')
        .map_or("/Contents", |(parent, _)| parent);
    let audio_path = |basename: &str| format!("{parent}/{basename}");
    let original_stem = Path::new(&place.file_name)
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy();
    let extension = target.extension();
    let marker = format!("-rbx-cdj-{export_id}");
    let suffix = format!("{marker}.{extension}");
    let name = fat_safe(&format!("{original_stem}{suffix}"));
    let short_name = name.len() <= super::FILE_NAME_MAX;

    // Sanitize before shortening so a reserved-name escape counts toward
    // the byte limit. Cut only the stem, preserving the export ID.
    let stem = &name[..name.len() - suffix.len()];
    let directory = super::checked_under(destination, parent)?;
    let name_for = |serial: usize| {
        if serial == 0 {
            fitted_conversion_name(stem, &suffix)
        } else {
            fitted_conversion_name(stem, &format!("{marker}-{serial}.{extension}"))
        }
    };
    let previous = previous.filter(|old| old.conversion == target.profile());
    let available = |directory: &Path, basename: &str, audio: &str| -> Result<bool> {
        if reservations.contains_key(&audio_reservation_key(audio)) {
            return Ok(false);
        }
        let audio_available = match std::fs::symlink_metadata(directory.join(basename)) {
            Ok(metadata) => metadata.is_file() && previous.is_some_and(|old| {
                old.audio == audio && same_copy(old.copy_stamp, Some(source_stamp(&metadata)))
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
            Err(error) if is_device_gone(&error) => return Err(ExportError::DeviceGone),
            Err(error) => return Err(error.into()),
        };
        if !audio_available {
            return Ok(false);
        }
        analysis_available(audio)
    };
    // Keep an owned copy at its exact old generated name, including a
    // numbered name from a previous collision, while that name is free.
    let equivalent = |old: &str, candidate: &str| {
        old == candidate || short_name && path_key(old) == path_key(candidate)
    };
    if let Some((old_parent, old_name)) = previous
        .and_then(|old| old.audio.rsplit_once('/'))
        .filter(|(old_parent, _)| equivalent(old_parent, parent))
    {
        let numbered = old_name
            .rsplit_once(&format!("{marker}-"))
            .and_then(|(_, suffix)| suffix.strip_suffix(&format!(".{extension}")))
            .is_some_and(|suffix| {
                if let Ok(serial) = suffix.parse::<usize>() {
                    return equivalent(old_name, &name_for(serial));
                }
                // The old analysis collision loop appended the export ID
                // again after the ordinary conversion marker.
                short_name && suffix.strip_prefix(&format!("{export_id}-"))
                    .and_then(|serial| serial.parse::<u32>().ok())
                    .is_some_and(|serial| (1..=200_003).contains(&serial)
                        && equivalent(old_name, &format!("{stem}{marker}-{export_id}-{serial}.{extension}")))
            });
        if equivalent(old_name, &fat_file_name(&name)) || numbered {
            let old_audio = format!("{old_parent}/{old_name}");
            let old_directory = if old_parent == parent {
                directory.clone()
            } else {
                super::checked_under(destination, old_parent)?
            };
            if available(&old_directory, old_name, &old_audio)? {
                return Ok((old_audio, old_name.to_owned()));
            }
        }
    }
    // In addition to the known reservations, allow bounded retries around
    // uncataloged files and directories already on the device.
    for serial in 0..256 {
        let name = name_for(serial);
        let audio = audio_path(&name);
        if available(&directory, &name, &audio)? {
            return Ok((audio, name));
        }
    }
    Err(ExportError::Conflict("No free name for converted audio".into()))
}

fn audio_leaf(directory: &Path, name: &str) -> Result<Option<std::fs::Metadata>> {
    match std::fs::symlink_metadata(directory.join(name)) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) if is_device_gone(&error) => Err(ExportError::DeviceGone),
        Err(error) => Err(error.into()),
    }
}

// Existing managed files already belong to the prior generation. If that
// name only matches through case or normalization, verify the actual file.
fn ordinary_audio_path(
    destination: &Path,
    track: &SourceTrack,
    export_id: u32,
    place: &mut Layout,
    managed_paths: &BTreeMap<String, Vec<&str>>,
    reservations: &BTreeMap<String, usize>,
) -> Result<bool> {
    let parent = place.audio.rsplit_once('/').map_or("/Contents", |(parent, _)| parent);
    let directory = super::checked_under(destination, parent)?;
    match audio_leaf(&directory, &place.file_name)? {
        None => return Ok(true),
        Some(metadata) if metadata.is_file() => {
            let candidate = directory.join(&place.file_name);
            if managed_paths.get(&audio_reservation_key(&place.audio)).is_some_and(|paths| {
                paths.iter().any(|&old| old == place.audio || super::existing_audio_file(destination, old)
                    .is_some_and(|old| same_file(&old, &candidate)))
            }) {
                return Ok(false);
            }
        }
        Some(_) => {}
    }

    let default = super::layout(track, export_id).file_name;
    for serial in 0..=200_003 {
        let name = super::collision_audio_name(Path::new(&default), export_id, serial);
        let audio = super::sibling(&place.audio, &name);
        if reservations.contains_key(&audio_reservation_key(&audio)) || audio_leaf(&directory, &name)?.is_some() {
            continue;
        }
        place.audio = audio;
        place.file_name = name;
        return Ok(true);
    }
    Err(ExportError::Conflict("No free name for ordinary audio".into()))
}

pub(super) fn source_is_destination(destination: &Path, source: &Path) -> bool {
    if let (Ok(destination), Ok(source)) = (destination.canonicalize(), source.canonicalize()) {
        return source.starts_with(destination);
    }
    // The failed media may not be able to resolve the original pathname.
    source.strip_prefix(destination).is_ok_and(|relative| {
        relative.components().all(|part| matches!(part, std::path::Component::Normal(_)))
    })
}

pub(super) fn source_io_error(error: std::io::Error, on_destination: bool) -> ExportError {
    if !on_destination {
        ExportError::AudioSourceIo(error)
    } else if !super::is_usb_media_io(&error) && is_device_gone(&error) {
        ExportError::DeviceGone
    } else {
        ExportError::Io(error)
    }
}

fn failed_source_preparation<T>(
    destination: &Path,
    track: &SourceTrack,
    previously_exported: bool,
    error: ExportError,
) -> Result<AudioPreparation<T>> {
    let source = track.source_path.as_path();
    match error {
        ExportError::Io(error) => {
            let media_failure = super::is_usb_media_io(&error) || is_device_gone(&error);
            let on_destination = source_is_destination(destination, source);
            if previously_exported || (on_destination && media_failure)
                || error.kind() == std::io::ErrorKind::StorageFull
            {
                return Err(ExportError::naming_source(source_io_error(error, on_destination), track));
            }
            Ok(AudioPreparation::Failed(format!("Could not read the audio: {error}")))
        }
        ExportError::AudioProbe(error) => Ok(AudioPreparation::Failed(format!("Could not read the audio: {error}"))),
        error if previously_exported || matches!(error, ExportError::Cancelled) => Err(ExportError::naming_source(error, track)),
        error => Ok(AudioPreparation::Failed(format!("Could not read the audio: {error}"))),
    }
}

#[cfg(all(test, any(unix, windows)))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SourceFaultPoint {
    Metadata,
    Probe,
    Hash,
    CurrentHash,
}

#[cfg(all(test, any(unix, windows)))]
thread_local! {
    static SOURCE_FAULT: std::cell::RefCell<Option<(PathBuf, SourceFaultPoint)>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(all(test, any(unix, windows)))]
fn inject_source_fault(path: &Path, point: SourceFaultPoint) -> std::io::Result<()> {
    SOURCE_FAULT.with_borrow_mut(|fault| {
        if fault.as_ref().is_some_and(|(source, expected)| source == path && *expected == point) {
            fault.take();
            return Err(std::io::Error::from_raw_os_error(super::USB_MEDIA_FAILURE_CODES[0]));
        }
        Ok(())
    })
}

/// Reserve the final audio and analysis names in input order. Keep read
/// failures as explicit outcomes so the caller retains its reporting order.
#[allow(
    clippy::too_many_arguments,
    reason = "the existing placement inputs, shared without a second assignment"
)]
pub(super) fn prepare(
    destination: &Path,
    track: &SourceTrack,
    export_id: u32,
    mut place: Layout,
    previous: Option<&ManifestTrack>,
    fixed_audio: Option<&str>,
    managed_paths: &BTreeMap<String, Vec<&str>>,
    root_name: &str,
    r1_lookup: Option<&Path>,
    compatibility: Option<CompatibilityFormat>,
    cache: Option<&cache::PreparationCache>,
    written_analysis_paths: &mut BTreeSet<String>,
    written_audio_paths: &mut BTreeSet<String>,
    audio_reservations: &mut BTreeMap<String, usize>,
) -> Result<AudioPreparation> {
    // Read the source before claiming the previous entry: a track whose
    // audio has gone leaves its entry in `stale`, so the copy on the stick
    // is removed rather than orphaned by databases that no longer name it.
    let preserved = track.device.as_ref().is_some_and(|d| d.preserve);
    // A track the stick holds without its audio (deleted by hand, or
    // left by another writer) is carried as the stick has it: its rows,
    // path and analysis stay and nothing is copied. Leaving it out would
    // take another writer's track, its cues and its playlist entries off
    // the stick, which the conflict check refuses, and every later sync
    // to that stick with it (#317). rekordbox's export never revisits a
    // device track it was not given, so it leaves such a row in place.
    let mut absent = false;
    let metadata = || -> std::io::Result<std::fs::Metadata> {
        #[cfg(all(test, any(unix, windows)))]
        inject_source_fault(&track.source_path, SourceFaultPoint::Metadata)?;
        std::fs::metadata(&track.source_path)
    };
    let (size, modified) = match metadata() {
        Ok(meta) => source_stamp(&meta),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && preserved => {
            tracing::warn!(title = %track.title, path = %track.source_path.display(), "device track kept without its audio file");
            absent = true;
            (track.file_size, 0)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(AudioPreparation::Missing);
        }
        // Reconciliation has already looked for a verified on-device copy.
        // If an older row still exists, keep its current error protection.
        Err(e)
            if previous.is_none()
                && track.device.is_none()
                && incremental::unavailable_spotify_audio(&track.source_path, &e) =>
        {
            return Ok(AudioPreparation::Missing);
        }
        Err(error) => return Err(ExportError::naming_source(source_io_error(error, source_is_destination(destination, &track.source_path)), track)),
    };

    // Reconciliation may carry unrelated device tracks alongside this
    // selection. Their files remain untouched by compatibility conversion.
    let conversion = compatibility
        .filter(|_| !track.device.as_ref().is_some_and(|d| d.preserve))
        .map(CompatibilityFormat::audio);
    let probe = || {
        #[cfg(all(test, any(unix, windows)))]
        inject_source_fault(&track.source_path, SourceFaultPoint::Probe)?;
        cache.map_or_else(
            || rbl_audio::compatibility::inspect(&track.source_path).map_err(super::audio_probe_error),
            |cache| cache.properties(&track.source_path),
        )
    };
    let conversion = match conversion {
        Some(format) => match probe() {
            Ok(properties) if !properties.compatible => Some(properties.target(format)),
            Ok(_) => None,
            Err(error) => return failed_source_preparation(destination, track, previous.is_some(), error),
        },
        None => None,
    };
    if let Some(target) = conversion {
        let managed = previous.filter(|old| {
            !old.in_place
                && old.preserved != Some(true)
                && old.source == track.source_path.to_string_lossy()
                && old.audio_hash != 0
                && old.copy_stamp.is_some()
        });
        let (audio, name) = converted_audio_path(
            destination, &place, export_id, target, managed, audio_reservations,
            |audio| {
                let directory = analysis_directory(audio, root_name);
                if written_analysis_paths.contains(&analysis_slot_key(&directory, &place.anlz_name)) {
                    return Ok(false);
                }
                match r1_lookup {
                    Some(destination) => super::r1::analysis_collision(
                        destination, &analysis_directory(audio, "PIONEER"), audio,
                    ).map(|collision| !collision),
                    None => Ok(true),
                }
            },
        )?;
        place.audio = audio;
        place.file_name = name;
    }
    if let Some(old) = previous.filter(|old| {
        conversion.is_none() && fixed_audio.is_none() && path_key(&old.audio) == path_key(&place.audio)
    }) {
        place.audio.clone_from(&old.audio);
        place.file_name = Path::new(&old.audio)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
    }
    let mut expected_absent = false;
    if conversion.is_some() {
        // The converted audio candidate already checked its analysis
        // slot. Assign it without another filename rewrite.
        place.anlz_dir = analysis_directory(&place.audio, root_name);
        written_analysis_paths.insert(analysis_slot_key(&place.anlz_dir, &place.anlz_name));
    } else if !preserved {
        if fixed_audio != Some(place.audio.as_str()) {
            expected_absent = ordinary_audio_path(destination, track, export_id, &mut place, managed_paths, audio_reservations)?;
        }
        let analysis_available = |audio: &str, directory: &str| -> Result<bool> {
            if written_analysis_paths.contains(&analysis_slot_key(directory, &place.anlz_name)) {
                return Ok(false);
            }
            match r1_lookup {
                Some(destination) => super::r1::analysis_collision(
                    destination, &analysis_directory(audio, "PIONEER"), audio,
                ).map(|collision| !collision),
                None => Ok(true),
            }
        };
        place.anlz_dir = analysis_directory(&place.audio, root_name);
        if !analysis_available(&place.audio, &place.anlz_dir)? {
            let parent = place.audio.rsplit_once('/').map_or("/Contents", |(parent, _)| parent);
            let directory_on_disk = super::checked_under(destination, parent)?;
            let original = Path::new(&place.audio);
            let stem = original.file_stem().unwrap_or_default().to_string_lossy();
            let ext = original.extension().map_or(String::new(), |ext| format!(".{}", ext.to_string_lossy()));
            let mut suffix = 0_u32;
            loop {
                suffix += 1;
                if suffix > 200_003 {
                    return Err(ExportError::Conflict("Analysis directory space exhausted".into()));
                }
                let name = format!("{stem}-{export_id}-{suffix}{ext}");
                let audio = super::sibling(&place.audio, &name);
                let directory = analysis_directory(&audio, root_name);
                if audio_reservations.contains_key(&audio_reservation_key(&audio))
                    || !analysis_available(&audio, &directory)?
                {
                    continue;
                }
                if audio_leaf(&directory_on_disk, &name)?.is_some() {
                    continue;
                }
                expected_absent = true;
                place.file_name = name;
                place.audio = audio;
                place.anlz_dir = directory;
                break;
            }
        }
        written_analysis_paths.insert(analysis_slot_key(&place.anlz_dir, &place.anlz_name));
    }
    if !written_audio_paths.insert(path_key(&place.audio)) {
        return Err(ExportError::Conflict(format!(
            "Conversion would create duplicate audio path: {}",
            place.audio
        )));
    }
    *audio_reservations.entry(audio_reservation_key(&place.audio)).or_default() += 1;

    Ok(AudioPreparation::Ready(PreparedAudio {
        place,
        size,
        modified,
        absent,
        conversion,
        expected_absent,
    }))
}

/// Final read/reuse decision. Execution consumes this exact record rather than
/// assigning names or deciding relocation again after the early capacity gate.
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent existing receipt predicates can overlap; preserve their staging and manifest meanings"
)]
pub(super) struct ReadyAudio {
    pub key: String,
    pub placement: PreparedAudio,
    pub in_place: bool,
    pub adopted: bool,
    pub retained_audio: bool,
    pub moved: bool,
    pub moved_copy_stamp: Option<(u64, i64)>,
    pub source_receipt_matches: bool,
    pub copy_now: Option<(u64, i64)>,
    pub source_hash: u64,
    pub existing_audio_hash: Option<u64>,
    pub unchanged: bool,
    pub inspected_copy_stamp: Option<(u64, i64)>,
    pub uncertain: bool,
}

impl ReadyAudio {
    pub fn writes_audio(&self) -> bool {
        !self.placement.absent
            && !self.retained_audio
            && !self.moved
            && !self.in_place
            && !self.adopted
            && !self.unchanged
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "existing read decision inputs, shared by preview and execution"
)]
#[allow(clippy::too_many_lines, reason = "the per-track plan keeps its validation and publication decisions together")]
pub(super) fn inspect(
    destination: &Path,
    track: &SourceTrack,
    placement: PreparedAudio,
    recorded: Option<&ManifestTrack>,
    previous: Option<&super::Manifest>,
    in_place_path: Option<&str>,
    adopted_path: Option<&str>,
    source_contents_unchanged: &BTreeSet<String>,
    inspected_source_hashes: &std::collections::BTreeMap<String, u64>,
    cache: Option<&cache::PreparationCache>,
    cancelled: &dyn Fn() -> bool,
    preview: bool,
) -> Result<AudioPreparation<ReadyAudio>> {
    let PreparedAudio {
        place,
        size,
        modified,
        absent,
        conversion,
        ..
    } = &placement;
    let (size, modified, absent, conversion) = (*size, *modified, *absent, *conversion);
    let source = track.source_path.to_string_lossy().into_owned();
    let key = super::track_key(track.id, &source);
    let preserved = track.device.as_ref().is_some_and(|d| d.preserve);
    // Still the library's own file on the stick, not renamed for a
    // conversion or an analysis collision: point at it, copy nothing.
    let in_place = absent || in_place_path == Some(place.audio.as_str());
    // The stick's own copy, still where its row says and not renamed for
    // a conversion or an analysis collision: kept, nothing copied.
    let adopted = !in_place && adopted_path == Some(place.audio.as_str());
    let profile = conversion.map_or_else(String::new, rbl_audio::compatibility::Target::profile);
    let audio_dest = under(destination, &place.audio);
    let retained_audio = preserved && same_file(&track.source_path, &audio_dest);
    // Looked at, not yet claimed: a track that fails below must leave
    // its entry in `stale`.
    let previous_entry = recorded;
    let source_receipt_matches = previous
        .and_then(|m| m.generation.as_ref())
        .is_none_or(|g| {
            g.inputs.get(&source).is_none_or(|old| {
                incremental::revision(&track.source_path).is_ok_and(|now| now == *old)
            })
        });
    let moved = previous_entry.filter(|c| {
        c.audio != place.audio
            && c.size == size
            && c.conversion == profile
            && ((c.modified == modified && source_receipt_matches)
                || source_contents_unchanged.contains(&key))
            && !owns_library_file(destination, c)
            && !audio_dest.exists()
            && copy_stamp(&under(destination, &c.audio))
                .is_ok_and(|now| same_copy(c.copy_stamp, now))
    });
    // Unchanged means: same source bytes by size and time, same place on
    // the stick, and still actually there.
    let unchanged_metadata = !in_place
        && previous_entry.is_some_and(|c| {
            (c.audio == place.audio
                || (!c.in_place
                    && c.preserved != Some(true)
                    && c.conversion.is_empty()
                    && historical_audio_alias(destination, &c.audio)
                        .is_some_and(|portable| portable == place.audio)))
                && c.size == size
                && c.conversion == profile
                && ((c.modified == modified && source_receipt_matches)
                    || source_contents_unchanged.contains(&key))
        });
    // The stick's copy as it is now, by size and time only.
    let copy_now = if unchanged_metadata {
        copy_stamp(&audio_dest)?
    } else {
        None
    };
    // The copy is still the one this export recorded: nothing has
    // written to it since, so the bytes `audio_hash` names are the bytes
    // there. Trusting that, as rekordbox trusts its device database for
    // a track already exported, saves reading the whole stick back.
    let copy_unchanged =
        previous_entry.is_some_and(|c| c.audio_hash != 0 && same_copy(c.copy_stamp, copy_now));
    let uncertain = preview && unchanged_metadata && !copy_unchanged;
    let source_hash =
        if let Some(c) = previous_entry.filter(|_| conversion.is_some() && copy_unchanged) {
            c.conversion_source_hash
        } else if conversion.is_some() && !preview {
            match inspected_source_hashes.get(&key).map_or_else(
                || {
                    #[cfg(all(test, any(unix, windows)))]
                    inject_source_fault(&track.source_path, SourceFaultPoint::Hash)?;
                    cache.map_or_else(
                        || file_hash_cancellable(&track.source_path, cancelled).map_err(ExportError::Io),
                        |cache| cache.source_hash(&track.source_path, cancelled),
                    )
                },
                |hash| Ok(*hash),
            ) {
                Ok(hash) => hash,
                Err(_) if cancelled() => return Err(ExportError::Cancelled),
                Err(error) => return failed_source_preparation(destination, track, previous_entry.is_some(), error),
            }
        } else {
            0
        };
    let carried = recorded;
    // Otherwise the copy was written since this export recorded it, or
    // the record predates `copy_stamp`. Hash the USB copy once against
    // the recorded hash and the source: a same-size rewrite on the stick
    // is caught here, and the copy's new stamp is recorded so the next
    // sync can trust it again.
    let existing_audio_hash = if copy_unchanged {
        carried.map(|c| c.audio_hash)
    } else if unchanged_metadata && !preview {
        match carried.filter(|c| c.audio_hash != 0) {
            Some(_) => match file_hash_cancellable(&audio_dest, cancelled) {
                Ok(hash) => Some(hash),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e.into()),
            },
            None => None,
        }
    } else {
        None
    };
    let current_source_hash =
        if unchanged_metadata && !copy_unchanged && conversion.is_none() && !preview {
            Some(
                inspected_source_hashes
                    .get(&key)
                    .copied()
                    .map_or_else(
                        || {
                            #[cfg(all(test, any(unix, windows)))]
                            inject_source_fault(&track.source_path, SourceFaultPoint::CurrentHash)?;
                            file_hash_cancellable(&track.source_path, cancelled)
                        },
                        Ok,
                    )
                    .map_err(|error| {
                        if cancelled() {
                            ExportError::Cancelled
                        } else {
                            ExportError::naming_source(source_io_error(error, source_is_destination(destination, &track.source_path)), track)
                        }
                    })?,
            )
        } else {
            None
        };
    let unchanged = unchanged_metadata
        && !uncertain
        && if let Some(c) = carried {
            if copy_unchanged {
                true
            } else if conversion.is_some() && c.conversion_source_hash != source_hash {
                false
            } else if c.audio_hash != 0 {
                existing_audio_hash == Some(c.audio_hash)
                    && (conversion.is_some() || current_source_hash == existing_audio_hash)
            } else {
                files_equal(&track.source_path, &audio_dest)?
            }
        } else {
            false
        };

    let inspected_copy_stamp = if unchanged { copy_now } else { None };
    let moved_copy_stamp = moved.and_then(|old| old.copy_stamp);
    let moved = moved.is_some();
    Ok(AudioPreparation::Ready(ReadyAudio {
        key,
        placement,
        in_place,
        adopted,
        retained_audio,
        moved,
        moved_copy_stamp,
        source_receipt_matches,
        copy_now,
        source_hash,
        existing_audio_hash,
        unchanged,
        inspected_copy_stamp,
        uncertain,
    }))
}

pub(super) type PreparedTrack = Result<AudioPreparation<ReadyAudio>>;

#[allow(
    clippy::too_many_arguments,
    reason = "prepare one immutable assignment from the established execution inputs"
)]
pub(super) fn batch(
    destination: &Path,
    tracks: &[SourceTrack],
    ids: &[u32],
    layouts: Vec<Layout>,
    previous_in_place: &BTreeSet<String>,
    previous: Option<&super::Manifest>,
    root_name: &str,
    in_place_paths: &[Option<String>],
    adopted_paths: &[Option<String>],
    compatibility: Option<CompatibilityFormat>,
    cache: Option<&cache::PreparationCache>,
    source_contents_unchanged: &BTreeSet<String>,
    inspected_source_hashes: &std::collections::BTreeMap<String, u64>,
    xdj_r1_support: bool,
    cancelled: &dyn Fn() -> bool,
    check_root: &mut dyn FnMut(usize, &SourceTrack) -> Result<()>,
    preview: bool,
) -> Result<Vec<PreparedTrack>> {
    let recorded: std::collections::BTreeMap<_, _> = previous
        .into_iter()
        .flat_map(|m| &m.tracks)
        .map(|t| (t.key(), t))
        .collect();
    let mut managed_paths = BTreeMap::<String, Vec<&str>>::new();
    for old in recorded.values().filter(|old| {
        !previous_in_place.contains(&path_key(&old.audio)) && !super::carried_entry(destination, old)
    }) {
        let portable = if cfg!(windows) {
            super::historical_audio_spelling(&old.audio)
        } else {
            None
        };
        let key = audio_reservation_key(portable.as_deref().unwrap_or(&old.audio));
        managed_paths.entry(key).or_default().push(&old.audio);
    }
    let mut written_audio_paths = BTreeSet::new();
    let mut audio_reservations = BTreeMap::new();
    // A conversion or analysis conflict can change an allocated basename.
    // Protect omitted library-owned files and tracks still to prepare.
    for path in previous_in_place {
        audio_reservations.insert(path.to_uppercase(), 1);
    }
    for layout in &layouts {
        *audio_reservations.entry(audio_reservation_key(&layout.audio)).or_insert(0_usize) += 1;
    }
    let mut written_analysis_paths: BTreeSet<String> = tracks
        .iter()
        .zip(&layouts)
        .filter(|(t, _)| t.device.as_ref().is_some_and(|d| d.preserve))
        .map(|(_, place)| analysis_slot_key(&place.anlz_dir, &place.anlz_name))
        .collect();
    // The analysis directory is a hash of the audio path with only 200003
    // values, so two paths can share one (#1378). A track the stick already
    // holds keeps its slot: a newly selected track prepared before it is
    // the one renamed. Otherwise the earlier track was moved to a numbered
    // name on every sync that added a colliding track ahead of it. Each
    // reservation is released when its own track is prepared.
    let mut reserved_analysis: Vec<Option<String>> = vec![None; tracks.len()];
    for (index, (track, place)) in tracks.iter().zip(&layouts).enumerate() {
        if track.device.as_ref().is_some_and(|d| d.preserve) || track.preparation_error.is_some() {
            continue;
        }
        let Some(old) = recorded.get(&super::track_key(track.id, &track.source_path.to_string_lossy())) else {
            continue;
        };
        if old.preserved == Some(true) || old.source != track.source_path.to_string_lossy() {
            continue;
        }
        let slot = analysis_slot_key(&analysis_directory(&old.audio, root_name), &place.anlz_name);
        if written_analysis_paths.insert(slot.clone()) {
            reserved_analysis[index] = Some(slot);
        }
    }
    let mut ready = Vec::with_capacity(tracks.len());
    for (index, (track, place)) in tracks.iter().zip(layouts).enumerate() {
        check_root(index, track)?;
        if cancelled() {
            return Err(ExportError::Cancelled);
        }
        if let Some(slot) = reserved_analysis.get_mut(index).and_then(Option::take) {
            written_analysis_paths.remove(&slot);
        }
        let key = audio_reservation_key(&place.audio);
        if let Some(count) = audio_reservations.get_mut(&key) {
            *count -= 1;
            if *count == 0 {
                audio_reservations.remove(&key);
            }
        }
        let old = recorded
            .get(&super::track_key(track.id, &track.source_path.to_string_lossy()))
            .copied();
        let prepared = if let Some(error) = &track.preparation_error {
            Ok(AudioPreparation::Failed(error.clone()))
        } else {
            let in_place_path = in_place_paths.get(index).and_then(Option::as_deref);
            let adopted_path = adopted_paths.get(index).and_then(Option::as_deref);
            prepare(
                destination,
                track,
                ids.get(index).copied().unwrap_or(0),
                place,
                old,
                in_place_path.or(adopted_path),
                &managed_paths,
                root_name,
                xdj_r1_support.then_some(destination),
                compatibility,
                cache,
                &mut written_analysis_paths,
                &mut written_audio_paths,
                &mut audio_reservations,
            )
            .and_then(|prepared| match prepared {
                AudioPreparation::Missing => Ok(AudioPreparation::Missing),
                AudioPreparation::Failed(error) => Ok(AudioPreparation::Failed(error)),
                AudioPreparation::Ready(placement) => inspect(
                    destination,
                    track,
                    placement,
                    old,
                    previous,
                    in_place_path,
                    adopted_path,
                    source_contents_unchanged,
                    inspected_source_hashes,
                    cache,
                    cancelled,
                    preview,
                ),
            })
        };
        let stop = prepared.is_err();
        ready.push(prepared);
        if stop {
            break;
        }
    }
    Ok(ready)
}

/// Additional temporary allocation only: a relocation preserves the same
/// permanent audio bytes. Include the same per-file/folder reserve as the late
/// materializer, which still rechecks actual free space before copying.
#[derive(Default, Clone, Copy)]
pub(super) struct OverlapSpace {
    /// Proven minimum, independent of shared folder/companion estimates.
    pub allocated: u64,
    pub temporary: u64,
}

pub(super) fn overlap_space(
    destination: &Path,
    previous: Option<&super::Manifest>,
    entries: &[PreparedTrack],
    trusted: &BTreeSet<String>,
    unit: u64,
) -> Result<OverlapSpace> {
    // A prepared fatal error prevents publication. Preserve its original
    // outcome rather than performing additional accounting reads first.
    if entries.iter().any(Result::is_err) {
        return Ok(OverlapSpace::default());
    }
    let ready: Vec<_> = entries
        .iter()
        .filter_map(|entry| match entry {
            Ok(AudioPreparation::Ready(ready)) => Some(ready),
            _ => None,
        })
        .collect();
    if !ready.iter().any(|audio| audio.moved) {
        return Ok(OverlapSpace::default());
    }
    let recorded: std::collections::BTreeMap<_, _> = previous
        .into_iter()
        .flat_map(|m| &m.tracks)
        .map(|t| (t.key(), t))
        .collect();
    let mut moves = Vec::new();
    let mut paths = Vec::new();
    let mut retained = BTreeSet::new();
    let mut relocated = BTreeSet::new();
    for audio in &ready {
        let place = &audio.placement.place;
        retained.insert(place.audio.to_lowercase());
        if audio.writes_audio() || audio.moved {
            paths.push(PathBuf::from(place.audio.trim_start_matches('/')));
        }
        if audio.moved {
            // The recorded key is deliberately retained in the ready record;
            // no lookup by destination or numeric device ID can change owner.
            if let Some(old) = recorded.get(&audio.key) {
                let from = PathBuf::from(old.audio.trim_start_matches('/'));
                relocated.insert(from.clone());
                let stamp = audio.moved_copy_stamp.ok_or_else(|| {
                    ExportError::Conflict("Missing relocation copy receipt".into())
                })?;
                if copy_stamp(&under(destination, &old.audio))? != Some(stamp) {
                    return Err(ExportError::Conflict(
                        "Exported media changed during sync. Retry after closing other writers."
                            .into(),
                    ));
                }
                moves.push((
                    PathBuf::from(place.audio.trim_start_matches('/')),
                    from,
                    stamp.0,
                ));
            }
        }
    }
    if moves.is_empty() {
        return Ok(OverlapSpace::default());
    }
    for old in previous.into_iter().flat_map(|m| &m.tracks) {
        let candidate = old.audio.trim_start_matches('/');
        if old.audio.is_empty()
            || retained.contains(&old.audio.to_lowercase())
            || relocated.contains(Path::new(candidate))
            || super::owns_library_file(destination, old)
            || super::carried_entry(destination, old)
        {
            continue;
        }
        if trusted.contains(candidate)
            || copy_stamp(&under(destination, candidate))
                .is_ok_and(|now| same_copy(old.copy_stamp, now))
        {
            paths.push(PathBuf::from(candidate));
        }
    }
    let publication_paths = rbl_core::durable::RelocationPaths::new(&paths)?;
    let mut bytes = 0_u64;
    let mut count = 0_u64;
    let mut folders = BTreeSet::new();
    for (to, from, size) in moves {
        if !publication_paths.overlaps(destination, None, &from)? {
            continue;
        }
        bytes = bytes.saturating_add(super::plan::allocation(size, unit));
        count += 1;
        folders.extend(
            to.ancestors()
                .skip(1)
                .filter(|p| !p.as_os_str().is_empty())
                .map(Path::to_path_buf),
        );
    }
    if count == 0 {
        return Ok(OverlapSpace::default());
    }
    Ok(OverlapSpace {
        allocated: bytes,
        temporary: bytes.saturating_add(
            count
                .saturating_add((folders.len() as u64).saturating_mul(2))
                .saturating_add(2)
                .saturating_mul(unit),
        ),
    })
}

/// Cheap preview shares naming and receipt-based decisions. Adoption needs a
/// byte comparison and can reserve different names, so that assignment remains
/// explicitly uncertain until execution has verified it.
#[allow(
    clippy::too_many_arguments,
    reason = "the plan's existing inputs and measured allocation unit"
)]
pub(super) fn preview_overlap(
    destination: &Path,
    tracks: &[SourceTrack],
    previous: Option<&super::Manifest>,
    root_name: &str,
    estimate: &super::estimate::Estimate,
    options: &super::ExportOptions<'_>,
    trusted: &BTreeSet<String>,
    unit: u64,
) -> Result<(u64, bool)> {
    if estimate.uncertain_adoption_bytes > 0 {
        return Ok((0, true));
    }
    // No recorded audio means no existing relocation source to materialize.
    // Keep first-export estimates out of placement/probe preparation entirely.
    if previous.is_none_or(|manifest| manifest.tracks.is_empty()) {
        return Ok((0, false));
    }
    let previous_in_place = super::previous_in_place(destination, previous);
    let in_place = super::in_place_paths(destination, tracks, &previous_in_place);
    let adopted = vec![None; tracks.len()];
    let ids = super::assign_ids(tracks, previous);
    let layouts = super::layouts(
        destination,
        tracks,
        &ids,
        root_name,
        previous,
        &in_place,
        &previous_in_place,
    )?;
    let entries = batch(
        destination,
        tracks,
        &ids,
        layouts,
        &previous_in_place,
        previous,
        root_name,
        &in_place,
        &adopted,
        options.compatibility,
        options.cache,
        &BTreeSet::new(),
        &std::collections::BTreeMap::new(),
        options.xdj_r1_support,
        &|| false,
        &mut |_, _| Ok(()),
        true,
    )?;
    let uncertain = entries.len() != tracks.len()
        || entries.iter().any(|entry| match entry {
            Ok(AudioPreparation::Ready(audio)) => audio.uncertain,
            Err(_) => true,
            _ => false,
        });
    Ok((
        overlap_space(destination, previous, &entries, trusted, unit)?.temporary,
        uncertain,
    ))
}

/// Enforce the fully bound budget, or the verified audio allocation minimum when
/// the rest of the estimate is uncertain. Keep an already prepared fatal error's
/// original outcome: it must not become a new capacity error.
pub(super) fn preflight(
    entries: &[PreparedTrack],
    original_peak: u64,
    estimated_overlap: u64,
    resolved_overlap: OverlapSpace,
    unknown: bool,
    unit: u64,
    available: impl FnOnce() -> std::io::Result<u64>,
) -> Result<()> {
    if entries.iter().any(Result::is_err) {
        return Ok(());
    }
    let required = if unknown {
        entries
            .iter()
            .fold(resolved_overlap.allocated, |allocated, entry| {
                let Ok(AudioPreparation::Ready(audio)) = entry else {
                    return allocated;
                };
                // Conversion output remains unknown here. Moves and accepted existing
                // copies are excluded by the same decision execution consumes.
                if audio.writes_audio() && audio.placement.conversion.is_none() {
                    allocated.saturating_add(super::plan::allocation(audio.placement.size, unit))
                } else {
                    allocated
                }
            })
    } else {
        original_peak.max(
            original_peak
                .saturating_sub(estimated_overlap)
                .saturating_add(resolved_overlap.temporary),
        )
    };
    if required > 0 && available()? < required {
        return Err(ExportError::Conflict(format!(
            "Not enough temporary space to sync safely: approximately {required} bytes required while the previous library is retained"
        )));
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn late_source_identity_prefers_the_canonical_volume() {
        let local = tempfile::tempdir().unwrap();
        let destination = tempfile::tempdir().unwrap();
        let local_audio = local.path().join("audio.wav");
        let destination_audio = destination.path().join("audio.wav");
        std::fs::write(&local_audio, b"local").unwrap();
        std::fs::write(&destination_audio, b"destination").unwrap();
        let local_alias = destination.path().join("local-link.wav");
        std::os::unix::fs::symlink(&local_audio, &local_alias).unwrap();
        let destination_alias = local.path().join("device-link.wav");
        std::os::unix::fs::symlink(&destination_audio, &destination_alias).unwrap();
        assert!(!source_is_destination(destination.path(), &local_alias));
        assert!(source_is_destination(destination.path(), &destination_alias));
        assert!(source_is_destination(destination.path(), &destination.path().join("unavailable.wav")));
        assert!(!source_is_destination(destination.path(), &destination.path().join("../unavailable.wav")));
    }

    #[cfg(any(unix, windows))]
    fn late_source_failure_preserves_the_existing_export(point: SourceFaultPoint) {
        let source = tempfile::tempdir().unwrap();
        let destination = tempfile::tempdir().unwrap();
        let local_cache = tempfile::tempdir().unwrap();
        let root = destination.path();
        let cache = cache::PreparationCache::new(local_cache.path().to_owned());
        let fixture = include_bytes!("../../rbl-audio/tests/fixtures/stereo-96k.flac");
        let tracks = [(1, "Previous track", "previous.flac"), (2, "New track", "new.flac")].map(|(id, title, file)| {
            let source_path = source.path().join(file);
            std::fs::write(&source_path, fixture).unwrap();
            SourceTrack { id, title: title.into(), source_path, ..Default::default() }
        });
        let playlist = |count| super::super::SourcePlaylist {
            id: 1, name: "Selected".into(), track_indices: (0..count).collect(), ..Default::default()
        };
        let sync = super::super::SyncSource { db_id: 42, ..Default::default() };
        let ordinary = point == SourceFaultPoint::CurrentHash;
        let options = super::super::ExportOptions { cache: Some(&cache), sync: Some(&sync),
            compatibility: (!ordinary).then_some(CompatibilityFormat::Wav), ..Default::default() };
        let initial = super::super::ExportOptions { compatibility: None, ..options };
        let report = super::super::export_with_options(root, &tracks[..1], &[playlist(1)], &[], &initial, &mut |_| {}).unwrap();
        assert_eq!(report.tracks, 1);
        let manifest = super::super::Manifest::load(root).unwrap();
        let recorded_audio = under(root, &manifest.tracks[0].audio);
        if ordinary {
            // A device-side timestamp change needs fresh verification of both
            // copies, even though the collection's source bytes are unchanged.
            std::fs::File::options().write(true).open(&recorded_audio).unwrap()
                .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000))
                .unwrap();
        }
        let previous_bytes = [
            recorded_audio,
            super::super::Manifest::path(root),
            root.join("PIONEER/rekordbox/export.pdb"),
            root.join("PIONEER/rekordbox/exportLibrary.db"),
        ].map(|path| {
            let bytes = std::fs::read(&path).unwrap();
            (path, bytes)
        });

        // Reconciliation and its earlier compatibility precheck have already
        // succeeded when the production placement callback reports this track.
        let mut armed = false;
        let result = super::super::export_with_options(root, &tracks, &[playlist(2)], &[], &options, &mut |event| {
            if !armed && event.stage == "planning" && event.title == tracks[0].title {
                SOURCE_FAULT.with_borrow_mut(|fault| *fault = Some((tracks[0].source_path.clone(), point)));
                armed = true;
            }
        });
        assert!(armed && SOURCE_FAULT.with_borrow(Option::is_none), "{point:?}");
        // Still the source's failure, now saying which track it was.
        assert!(matches!(result, Err(ExportError::TrackSourceIo { ref title, ref path, ref source })
            if source.raw_os_error() == Some(super::super::USB_MEDIA_FAILURE_CODES[0])
                && *title == tracks[0].title
                && *path == tracks[0].source_path.display().to_string()), "{point:?} {result:?}");
        for (path, bytes) in previous_bytes {
            assert_eq!(std::fs::read(path).unwrap(), bytes, "{point:?}");
        }
        let verification = super::super::verify(root).unwrap();
        assert!(verification.is_ok());
        assert_eq!(verification.playlist_entries, 1);
        assert!(!super::super::recovery_pending(root));

        let retried = super::super::export_with_options(root, &tracks, &[playlist(2)], &[], &options, &mut |_| {}).unwrap();
        assert_eq!(retried.tracks, 2);
        assert_eq!(retried.converted, if ordinary { 0 } else { 2 });
        assert_eq!(super::super::verify(root).unwrap().playlist_entries, 2);
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn late_source_metadata_failure_preserves_previous_export() {
        late_source_failure_preserves_the_existing_export(SourceFaultPoint::Metadata);
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn late_source_probe_failure_preserves_previous_export() {
        late_source_failure_preserves_the_existing_export(SourceFaultPoint::Probe);
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn late_source_hash_failure_preserves_previous_export() {
        late_source_failure_preserves_the_existing_export(SourceFaultPoint::Hash);
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn late_source_recheck_failure_preserves_previous_export() {
        late_source_failure_preserves_the_existing_export(SourceFaultPoint::CurrentHash);
    }

    fn overlap(bytes: u64) -> OverlapSpace {
        OverlapSpace {
            allocated: bytes,
            temporary: bytes,
        }
    }

    fn generated_wave(path: &Path, rate: u32, seconds: u32) {
        let data = rate * 4 * seconds;
        let mut bytes = Vec::with_capacity(44 + data as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16_u32.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes());
        bytes.extend_from_slice(&2_u16.to_le_bytes());
        bytes.extend_from_slice(&rate.to_le_bytes());
        bytes.extend_from_slice(&(rate * 4).to_le_bytes());
        bytes.extend_from_slice(&4_u16.to_le_bytes());
        bytes.extend_from_slice(&16_u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data.to_le_bytes());
        bytes.resize(44 + data as usize, 0);
        std::fs::write(path, bytes).unwrap();
    }

    /// A 32-bit PCM WAV: MP3 and 16/24-bit WAV are copied at any rate (#217),
    /// so a source that still needs conversion must differ in codec.
    fn generated_convertible_wave(path: &Path, rate: u32, seconds: u32) {
        let data = rate * 8 * seconds;
        let mut bytes = Vec::with_capacity(44 + data as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16_u32.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes());
        bytes.extend_from_slice(&2_u16.to_le_bytes());
        bytes.extend_from_slice(&rate.to_le_bytes());
        bytes.extend_from_slice(&(rate * 8).to_le_bytes());
        bytes.extend_from_slice(&8_u16.to_le_bytes());
        bytes.extend_from_slice(&32_u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data.to_le_bytes());
        bytes.resize(44 + data as usize, 0);
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn full_verification_retains_played_track_when_desktop_audio_is_undecodable() {
        let source = tempfile::tempdir().unwrap();
        let cache_dir = tempfile::tempdir().unwrap();
        let cache = crate::cache::PreparationCache::new(cache_dir.path().to_owned());
        let path = source.path().join("Played.wav");
        let tracks = [SourceTrack {
            id: 1,
            source_path: path.clone(),
            title: "Played".into(),
            cues: Some(vec![rbl_anlz::cues::ExportCue { time_ms: 275, ..Default::default() }]),
            analysis: vec![("DAT".into(), rbl_anlz::AnlzBuilder::new().path("/Played.wav").finish())],
            ..Default::default()
        }];
        let playlists = [crate::SourcePlaylist {
            id: 10,
            name: "Set".into(),
            track_indices: vec![0],
            ..Default::default()
        }];
        let sync = crate::SyncSource { db_id: 123, ..Default::default() };
        let export = |root: &Path, verify_all, progress: &mut dyn FnMut(&crate::ExportProgress)| {
            crate::export_with_options(
                root, &tracks, &playlists, &[],
                &crate::ExportOptions {
                    compatibility: Some(CompatibilityFormat::Wav),
                    verify_all,
                    sync: Some(&sync),
                    cache: Some(&cache),
                    ..Default::default()
                },
                progress,
            )
        };
        for (verify_all, has_verified_receipt, change_usb_audio) in [
            (false, true, false), (true, true, false), (true, false, false), (true, true, true),
        ] {
            let destination = tempfile::tempdir().unwrap();
            let root = destination.path();
            generated_wave(&path, 44_100, 1);
            assert!(export(root, false, &mut |_| {}).unwrap().verified);
            let mut manifest = crate::Manifest::load(root).unwrap();
            assert_ne!(manifest.tracks[0].audio_hash, 0);
            if !has_verified_receipt {
                manifest.tracks[0].audio_hash = 0;
            }
            if change_usb_audio {
                manifest.generation = None;
            }
            manifest.save(root).unwrap();
            let track = &manifest.tracks[0];
            let audio = under(root, &track.audio);
            let audio_before = std::fs::read(&audio).unwrap();
            let dat = under(root, &track.anlz_dir).join("ANLZ0000.DAT");
            let pdb = root.join("PIONEER/rekordbox/export.pdb");
            let bytes = std::fs::read(&pdb).unwrap();
            let bytes = rbl_pdb::build::replace_table(&bytes, 11, &[rbl_pdb::rows::simple_named_row(7, "Played set")]).unwrap();
            let mut play = track.export_id.to_le_bytes().to_vec();
            play.extend_from_slice(&7_u32.to_le_bytes());
            play.extend_from_slice(&1_u16.to_le_bytes());
            play.extend_from_slice(&[1, 0]);
            std::fs::write(&pdb, rbl_pdb::build::replace_table(&bytes, 12, &[play]).unwrap()).unwrap();
            let before = crate::snapshot::Snapshot::read(root).unwrap();
            assert_eq!(before.legacy_history[0].tracks, [track.export_id]);
            assert!(crate::verification::verify_content(root).unwrap().is_ok());

            std::fs::write(&path, b"RIFF invalid audio").unwrap();
            assert!(rbl_audio::compatibility::needs_conversion(&path).is_err());
            let mut verified_all = false;
            let mut changed_audio = audio_before.clone();
            *changed_audio.last_mut().unwrap() ^= 1;
            let result = export(root, verify_all, &mut |p| {
                verified_all |= p.stage == "verifying-all";
                if change_usb_audio && p.stage == "verifying" {
                    std::fs::write(&audio, &changed_audio).unwrap();
                }
            });
            assert_eq!(verified_all, verify_all);
            if change_usb_audio {
                assert_eq!(result.unwrap_err().to_string(), "USB sync conflict: Source changed while it was being prepared");
                assert_eq!(crate::snapshot::Snapshot::read(root).unwrap(), before);
                assert_eq!(std::fs::read(&audio).unwrap(), changed_audio);
                continue;
            }
            if !has_verified_receipt {
                assert_eq!(
                    result.unwrap_err().to_string(),
                    "USB sync conflict: A track being removed is still referenced by USB history. Import and clear that history in rekordbox first."
                );
                assert_eq!(crate::snapshot::Snapshot::read(root).unwrap(), before);
                assert_eq!(std::fs::read(&audio).unwrap(), audio_before);
                continue;
            }
            let report = result.unwrap();
            assert!(report.verified);
            assert_eq!(report.failed, [] as [std::string::String; 0]);
            assert_eq!((report.kept_existing, report.bytes_copied, report.converted), (1, 0, 0));
            assert!(report.warnings.iter().any(|warning| warning.track_id == 1 && warning.reason == "update-failed"));
            let after = crate::snapshot::Snapshot::read(root).unwrap();
            assert_eq!(after.history, before.history);
            assert_eq!(after.legacy_history, before.legacy_history);
            assert_eq!(after.legacy, before.legacy);
            assert_eq!(after.one, before.one);
            assert_eq!(std::fs::read(&audio).unwrap(), audio_before);
            assert_eq!(rbl_anlz::Anlz::read(&dat).unwrap().legacy_cue_entries()[0].time_ms, 275);
        }
    }

    #[test]
    fn long_compatibility_names_keep_their_ids_and_avoid_carried_audio() {
        let source = tempfile::tempdir().unwrap();
        let destination = tempfile::tempdir().unwrap();
        let root = destination.path();
        let basename = format!("{}.wav", "é".repeat(80));
        let first = SourceTrack {
            id: 2,
            source_path: source.path().join(&basename),
            artist: "Ànne / &".into(),
            ..Default::default()
        };
        generated_convertible_wave(&first.source_path, 24_000, 1);
        let existing_audio = crate::layout(&first, 2).audio;
        let carried = |audio: &str, legacy_analysis: &str| {
            let existing = crate::under(root, audio);
            std::fs::create_dir_all(existing.parent().unwrap()).unwrap();
            generated_wave(&existing, 44_100, 1);
            assert_ne!(legacy_analysis, analysis_directory(audio, "PIONEER"));
            SourceTrack {
                source_path: existing,
                device: Some(crate::DeviceTrack {
                    preserve: true,
                    audio: audio.into(),
                    analysis_dir: legacy_analysis.into(),
                    ..Default::default()
                }),
                ..Default::default()
            }
        };
        let occupied_audio = format!("/Contents/Ànne _ &/UnknownAlbum/{}-rbx-cdj-2.wav", "é".repeat(53));
        let analysis_alias = format!("/Contents/Ànne _ &/UnknownAlbum/{}-rbx-cdj-2-1.wav", "é".repeat(52));
        let occupied_analysis = analysis_directory(&analysis_alias, "PIONEER");
        let omitted_audio = format!("/Contents/Ànne _ &/UnknownAlbum/{}-rbx-cdj-3.wav", "é".repeat(53));
        let omitted = crate::under(root, &omitted_audio);
        std::fs::create_dir_all(omitted.parent().unwrap()).unwrap();
        generated_wave(&omitted, 44_100, 1);
        let omitted_before = std::fs::read(&omitted).unwrap();
        let uncataloged_audio = format!("/Contents/Ànne _ &/UnknownAlbum/{}-rbx-cdj-3-1.wav", "é".repeat(52));
        let uncataloged = crate::under(root, &uncataloged_audio);
        std::fs::write(&uncataloged, b"independent file").unwrap();
        let previous_in_place = BTreeSet::from([path_key(&omitted_audio)]);
        let second_directory = source.path().join("second");
        std::fs::create_dir(&second_directory).unwrap();
        let second = SourceTrack { id: 3, source_path: second_directory.join(basename), ..first.clone() };
        generated_convertible_wave(&second.source_path, 24_000, 1);
        let short = SourceTrack { id: 4, source_path: source.path().join("Regular.wav"), ..first.clone() };
        generated_convertible_wave(&short.source_path, 24_000, 1);
        let tracks = [
            carried(&existing_audio, "/PIONEER/USBANLZ/P000/00000001"),
            first,
            second,
            short,
            carried(&occupied_audio, &occupied_analysis),
        ];
        let ids = [1, 2, 3, 4, 5];
        let no_existing_paths = [None, None, None, None, None];
        let placements = crate::layouts(root, &tracks, &ids, "PIONEER", None, &no_existing_paths, &previous_in_place).unwrap();
        let prepared = batch(
            root, &tracks, &ids, placements, &previous_in_place, None, "PIONEER", &no_existing_paths,
            &no_existing_paths, Some(CompatibilityFormat::Wav), None, &BTreeSet::new(),
            &std::collections::BTreeMap::new(), false, &|| false, &mut |_, _| Ok(()), false,
        ).unwrap();
        let ready: Vec<_> = prepared.into_iter().map(|track| match track.unwrap() {
            AudioPreparation::Ready(audio) => audio,
            _ => panic!("valid WAV should be ready"),
        }).collect();
        let carried = &ready[0];
        assert_eq!(carried.placement.place.audio, existing_audio);
        assert!(carried.retained_audio);
        for (audio, suffix) in ready[1..3].iter().zip(["-rbx-cdj-2-2.wav", "-rbx-cdj-3-2.wav"]) {
            let place = &audio.placement.place;
            assert!(place.audio.starts_with("/Contents/Ànne _ &/"));
            assert!(place.file_name.ends_with(suffix));
            assert!(place.file_name.len() <= crate::FILE_NAME_MAX);
            assert!(place.file_name.starts_with('é'));
            assert_ne!(place.audio, existing_audio);
            assert!(audio.writes_audio());
        }
        assert_ne!(ready[1].placement.place.audio, ready[2].placement.place.audio);
        assert_eq!(ready[3].placement.place.file_name, "Regular-rbx-cdj-4.wav");
        assert_eq!(ready[4].placement.place.audio, occupied_audio);
        assert_eq!(ready[4].placement.place.anlz_dir, occupied_analysis);
        assert_ne!(ready[1].placement.place.anlz_dir, occupied_analysis);
        assert!(ready[4].retained_audio);
        assert_eq!(std::fs::read(omitted).unwrap(), omitted_before);
        assert_eq!(std::fs::read(uncataloged).unwrap(), b"independent file");
    }

    fn occupied_ordinary_audio_name(directory: bool) {
        let source = tempfile::tempdir().unwrap();
        let destination = tempfile::tempdir().unwrap();
        let root = destination.path();
        let prefix = "/Contents/Ànne _ &/UnknownAlbum/";
        let first = format!("{prefix}tone.wav");
        let occupied = if directory { format!("{prefix}tone-2.wav") } else { first.clone() };
        let blocker = under(root, &occupied);
        if directory {
            std::fs::create_dir_all(&blocker).unwrap();
        } else {
            std::fs::create_dir_all(blocker.parent().unwrap()).unwrap();
        }
        let unrelated = if directory { blocker.join("unrelated.wav") } else { blocker };
        generated_wave(&unrelated, 44_100, 3);
        let unrelated_bytes = std::fs::read(&unrelated).unwrap();

        let mut tracks = Vec::new();
        for (index, artist) in ["Ànne / &", "A\u{300}nne _ &"].into_iter().take(if directory { 2 } else { 1 }).enumerate() {
            let folder = source.path().join(index.to_string());
            std::fs::create_dir(&folder).unwrap();
            let audio = folder.join("tone.wav");
            generated_wave(&audio, 44_100, u32::try_from(index).unwrap() + 1);
            tracks.push(SourceTrack {
                id: 10 + index as u64,
                title: format!("Tone {index}"),
                artist: artist.into(),
                source_path: audio,
                analysis: vec![("DAT".into(), rbl_anlz::AnlzBuilder::new().path("/original.wav").finish())],
                ..Default::default()
            });
        }
        let playlist = crate::SourcePlaylist {
            id: 10,
            name: "Set".into(),
            track_indices: (0..tracks.len()).collect(),
            ..Default::default()
        };
        let options = crate::ExportOptions::default();
        let preview = || crate::plan::preview(root, &tracks, std::slice::from_ref(&playlist), &[], &options).unwrap();
        let publish = || crate::export_with_options(root, &tracks, std::slice::from_ref(&playlist), &[], &options, &mut |_| {});
        let estimated = preview().estimate.copy_bytes;
        let report = publish().unwrap();
        assert!(report.verified);
        assert_eq!((report.bytes_copied, report.converted), (estimated, 0));
        assert!(std::fs::read(&unrelated).unwrap() == unrelated_bytes, "ordinary export overwrote an unrelated WAV");

        let paths = if directory { vec![first, format!("{prefix}tone-2-1.wav")] } else { vec![format!("{prefix}tone-1.wav")] };
        let manifest = crate::Manifest::load(root).unwrap();
        let catalogs = crate::snapshot::Snapshot::read(root).unwrap();
        let legacy = catalogs.legacy.unwrap();
        let one = catalogs.one.unwrap();
        for (index, expected) in paths.iter().enumerate() {
            let id = u32::try_from(index).unwrap() + 1;
            let saved = manifest.tracks.iter().find(|track| track.export_id == id).unwrap();
            assert_eq!(&saved.audio, expected);
            assert_eq!(std::fs::read(under(root, expected)).unwrap(), std::fs::read(&tracks[index].source_path).unwrap());
            assert_eq!(saved.anlz_dir, analysis_directory(expected, "PIONEER"));
            let dat = under(root, &saved.anlz_dir).join("ANLZ0000.DAT");
            assert_eq!(rbl_anlz::Anlz::read(&dat).unwrap().path().as_deref(), Some(expected.as_str()));
            for catalog in [&legacy, &one] {
                assert!(catalog.tracks.iter().any(|track| track.id == id && &track.path == expected));
                assert_eq!(catalog.playlists[0].tracks.len(), tracks.len());
            }
        }

        let repeat = publish().unwrap();
        assert!(repeat.verified);
        assert_eq!(repeat.bytes_copied, 0);
        assert_eq!(preview().estimate.copy_bytes, 0);
        assert!(std::fs::read(&unrelated).unwrap() == unrelated_bytes, "repeat overwrote an unrelated WAV");
    }

    #[test]
    fn ordinary_export_keeps_a_file_at_the_default_audio_name() {
        occupied_ordinary_audio_name(false);
    }

    #[test]
    fn ordinary_export_skips_a_directory_at_the_first_collision_suffix() {
        occupied_ordinary_audio_name(true);
    }

    #[test]
    fn ordinary_export_keeps_the_live_spelling_of_an_in_place_file() {
        let destination = tempfile::tempdir().unwrap();
        let root = destination.path();
        let live = "/Music/Ànne.wav";
        let audio = under(root, live);
        std::fs::create_dir_all(audio.parent().unwrap()).unwrap();
        generated_wave(&audio, 44_100, 1);
        let tracks = [SourceTrack { id: 10, source_path: audio, ..Default::default() }];
        let ids = [1];
        let old: crate::Manifest = serde_json::from_value(serde_json::json!({
            "version": 1, "written": "", "playlists": [], "tracks": [{
                "export_id": 1, "library_id": 10, "source": tracks[0].source_path,
                "audio": "/Music/A\u{300}nne.wav", "anlz_dir": "", "analysis": 0,
                "size": 0, "modified": 0, "in_place": true,
            }],
        })).unwrap();
        let previous_in_place = [path_key(&old.tracks[0].audio)].into_iter().collect();
        let in_place = [Some(live.to_owned())];
        let layouts = super::super::layouts(root, &tracks, &ids, "PIONEER", Some(&old), &in_place, &previous_in_place).unwrap();
        let ready = batch(
            root, &tracks, &ids, layouts, &previous_in_place, Some(&old), "PIONEER",
            &in_place, &[None], None, None, &BTreeSet::new(), &BTreeMap::new(), false,
            &|| false, &mut |_, _| Ok(()), false,
        ).unwrap();
        let AudioPreparation::Ready(ready) = ready[0].as_ref().unwrap() else {
            panic!("expected an in-place track");
        };
        assert_eq!(ready.placement.place.audio, live);
        assert!(ready.in_place);
        assert!(!ready.writes_audio());
    }

    #[test]
    fn ordinary_export_does_not_replace_a_file_that_appears_after_planning() {
        let source = tempfile::tempdir().unwrap();
        let destination = tempfile::tempdir().unwrap();
        let root = destination.path();
        let audio = source.path().join("tone.wav");
        generated_wave(&audio, 44_100, 1);
        let track = SourceTrack { id: 10, source_path: audio, artist: "Ànne / &".into(), ..Default::default() };
        let planned = root.join("Contents/Ànne _ &/UnknownAlbum/tone.wav");
        let mut appeared = false;
        let result = crate::export_with_options(
            root, std::slice::from_ref(&track), &[], &[], &crate::ExportOptions::default(),
            &mut |progress| {
                if progress.stage == "publishing" && !appeared {
                    std::fs::create_dir_all(planned.parent().unwrap()).unwrap();
                    std::fs::write(&planned, b"arrived after planning").unwrap();
                    appeared = true;
                }
            },
        );
        assert!(appeared);
        assert!(matches!(result, Err(ExportError::Io(ref error))
            if error.kind() == std::io::ErrorKind::AlreadyExists && error.to_string().contains("Publication target appeared")),
            "{result:?}");
        assert_eq!(std::fs::read(&planned).unwrap(), b"arrived after planning");
        assert!(!root.join(".rbxport-publication").exists());
        assert!(!root.join("PIONEER/rekordbox/export.pdb").exists());

        assert!(crate::export(root, std::slice::from_ref(&track), &[]).unwrap().verified);
        let saved = crate::Manifest::load(root).unwrap();
        assert_eq!(saved.tracks[0].audio, "/Contents/Ànne _ &/UnknownAlbum/tone-1.wav");
        assert_eq!(std::fs::read(&planned).unwrap(), b"arrived after planning");
    }

    /// #1378: a track added ahead of an already-synced track whose audio
    /// path shares its analysis directory is the one numbered. The synced
    /// file keeps its name instead of moving to `<name>-<id>-1`.
    #[test]
    fn analysis_collision_numbers_the_new_track_not_the_synced_one() {
        let source = tempfile::tempdir().unwrap();
        let destination = tempfile::tempdir().unwrap();
        let root = destination.path();
        let make_track = |id, name: &str, seconds| {
            let path = source.path().join(name);
            generated_wave(&path, 44_100, seconds);
            SourceTrack {
                id,
                source_path: path,
                title: name.into(),
                artist: "Ànne / &".into(),
                analysis: vec![("DAT".into(), rbl_anlz::AnlzBuilder::new().path("/original.wav").finish())],
                ..Default::default()
            }
        };
        let synced = make_track(20, "Après.wav", 3);
        let added = make_track(10, "Carried-326278.wav", 1);
        let prefix = "/Contents/Ànne _ &/UnknownAlbum/";
        // The two default paths share one analysis directory.
        assert_eq!(
            analysis_directory(&format!("{prefix}Après.wav"), "PIONEER"),
            analysis_directory(&format!("{prefix}Carried-326278.wav"), "PIONEER"),
        );
        let publish = |tracks: &[SourceTrack]| {
            let playlist = crate::SourcePlaylist {
                id: 1,
                name: "List".into(),
                track_indices: (0..tracks.len()).collect(),
                ..Default::default()
            };
            crate::export_with_options(root, tracks, &[playlist], &[], &crate::ExportOptions::default(), &mut |_| {})
        };
        let names = || {
            let mut names: Vec<_> = std::fs::read_dir(root.join("Contents/Ànne _ &/UnknownAlbum"))
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        };
        let audio_of = |library_id: u64| {
            crate::Manifest::load(root).unwrap().tracks.iter()
                .find(|track| track.library_id == library_id).unwrap().audio.clone()
        };
        assert!(publish(std::slice::from_ref(&synced)).unwrap().verified);
        assert_eq!(audio_of(20), format!("{prefix}Après.wav"));

        // The added track comes first in this sync's order.
        let report = publish(&[added.clone(), synced.clone()]).unwrap();
        assert!(report.verified);
        assert_eq!(audio_of(20), format!("{prefix}Après.wav"), "the synced file was renamed");
        let added_audio = audio_of(10);
        assert_eq!(added_audio, format!("{prefix}Carried-326278-2-1.wav"));
        assert_eq!(names(), ["Après.wav", "Carried-326278-2-1.wav"]);
        assert_eq!(report.bytes_copied, std::fs::metadata(&added.source_path).unwrap().len());
        for (audio, library_id) in [(format!("{prefix}Après.wav"), 20_u64), (added_audio.clone(), 10)] {
            let entry = crate::Manifest::load(root).unwrap().tracks.into_iter()
                .find(|track| track.library_id == library_id).unwrap();
            assert_eq!(entry.anlz_dir, analysis_directory(&audio, "PIONEER"));
            let dat = under(root, &entry.anlz_dir).join("ANLZ0000.DAT");
            assert_eq!(rbl_anlz::Anlz::read(&dat).unwrap().path().as_deref(), Some(audio.as_str()));
        }

        // Either order afterwards leaves both files where they are.
        for order in [[synced.clone(), added.clone()], [added.clone(), synced.clone()]] {
            let repeat = publish(&order).unwrap();
            assert!(repeat.verified);
            assert_eq!(repeat.bytes_copied, 0);
            assert_eq!(names(), ["Après.wav", "Carried-326278-2-1.wav"]);
            assert_eq!(audio_of(20), format!("{prefix}Après.wav"));
            assert_eq!(audio_of(10), added_audio);
        }
    }

    #[test]
    fn ordinary_analysis_collision_preserves_unmanaged_audio() {
        let source = tempfile::tempdir().unwrap();
        let destination = tempfile::tempdir().unwrap();
        let root = destination.path();
        let make_track = |id, name: &str, seconds| {
            let path = source.path().join(name);
            generated_wave(&path, 44_100, seconds);
            SourceTrack {
                id,
                source_path: path,
                title: name.into(),
                artist: "Ànne / &".into(),
                analysis: vec![("DAT".into(), rbl_anlz::AnlzBuilder::new().path("/original.wav").finish())],
                ..Default::default()
            }
        };
        let carried = make_track(10, "Carried-326278.wav", 1);
        let selected = make_track(20, "Après.wav", 3);
        let prefix = "/Contents/Ànne _ &/UnknownAlbum/";
        let initial = format!("{prefix}Après.wav");
        let first_alternative = format!("{prefix}Après-2-1.wav");
        let second_alternative = format!("{prefix}Après-2-2.wav");
        let publish = |tracks: &[SourceTrack], list_id, name: &str| {
            let playlist = crate::SourcePlaylist {
                id: list_id,
                name: name.into(),
                track_indices: (0..tracks.len()).collect(),
                ..Default::default()
            };
            crate::export_with_options(
                root, tracks, &[playlist], &[],
                &crate::ExportOptions { keep_unlisted: true, ..Default::default() },
                &mut |_| {},
            )
        };
        assert!(publish(std::slice::from_ref(&carried), 10, "Existing").unwrap().verified);
        let before = crate::Manifest::load(root).unwrap();
        let collision = before.tracks.iter().find(|track| track.export_id == 1).unwrap();
        assert_eq!(collision.audio, format!("{prefix}Carried-326278.wav"));
        assert_eq!(collision.anlz_dir, analysis_directory(&initial, "PIONEER"));
        assert_ne!(collision.anlz_dir, analysis_directory(&first_alternative, "PIONEER"));
        assert_ne!(collision.anlz_dir, analysis_directory(&second_alternative, "PIONEER"));
        let carried_bytes = std::fs::read(under(root, &collision.audio)).unwrap();
        let occupied_path = under(root, &first_alternative);
        generated_wave(&occupied_path, 44_100, 2);
        let occupied_bytes = std::fs::read(&occupied_path).unwrap();

        let report = publish(std::slice::from_ref(&selected), 20, "New").unwrap();
        assert!(report.verified);
        assert_eq!(report.converted, 0);
        assert!(std::fs::read(&occupied_path).unwrap() == occupied_bytes, "ordinary export overwrote unmanaged audio");
        let manifest = crate::Manifest::load(root).unwrap();
        let new = manifest.tracks.iter().find(|track| track.export_id == 2).unwrap();
        assert_eq!(new.audio, second_alternative);
        assert_eq!(new.anlz_dir, analysis_directory(&new.audio, "PIONEER"));
        assert_eq!(std::fs::read(under(root, &new.audio)).unwrap(), std::fs::read(&selected.source_path).unwrap());
        let dat = under(root, &new.anlz_dir).join("ANLZ0000.DAT");
        assert_eq!(rbl_anlz::Anlz::read(&dat).unwrap().path().as_deref(), Some(new.audio.as_str()));
        let catalog_paths = [&collision.audio, &new.audio];
        let snapshot = crate::snapshot::Snapshot::read(root).unwrap();
        for catalog in [snapshot.legacy.unwrap(), snapshot.one.unwrap()] {
            assert_eq!(catalog.playlists.len(), 2);
            assert_eq!(catalog.tracks.len(), catalog_paths.len());
            for (path, export_id) in catalog_paths.iter().zip(1_u32..) {
                assert!(catalog.tracks.iter().any(|track| track.id == export_id && &track.path == *path));
            }
        }

        let repeat = publish(std::slice::from_ref(&selected), 20, "New").unwrap();
        assert!(repeat.verified);
        assert_eq!((repeat.bytes_copied, repeat.converted), (0, 0));
        assert!(std::fs::read(&occupied_path).unwrap() == occupied_bytes, "rebuild overwrote unmanaged audio");
        assert!(std::fs::read(under(root, &collision.audio)).unwrap() == carried_bytes, "rebuild replaced the carried track");
    }

    #[test]
    fn short_compatibility_name_avoids_carried_audio_and_reuses_verified_output() {
        let source = tempfile::tempdir().unwrap();
        let destination = tempfile::tempdir().unwrap();
        let root = destination.path();
        let old = SourceTrack {
            id: 10,
            source_path: source.path().join("Après-rbx-cdj-2.wav"),
            title: "Existing".into(),
            artist: "Ànne / &".into(),
            ..Default::default()
        };
        let selected = SourceTrack {
            id: 20,
            source_path: source.path().join("Après.wav"),
            title: "New".into(),
            artist: old.artist.clone(),
            analysis: vec![("DAT".into(), rbl_anlz::AnlzBuilder::new().path("/original.wav").finish())],
            ..Default::default()
        };
        generated_wave(&old.source_path, 44_100, 1);
        generated_convertible_wave(&selected.source_path, 24_000, 1);
        let publish = |track: &SourceTrack, list_id, compatibility| {
            let playlist = crate::SourcePlaylist {
                id: list_id,
                name: track.title.clone(),
                track_indices: vec![0],
                ..Default::default()
            };
            crate::export_with_options(
                root, std::slice::from_ref(track), &[playlist], &[],
                &crate::ExportOptions { compatibility, keep_unlisted: true, ..Default::default() },
                &mut |_| {},
            )
        };
        assert!(publish(&old, 10, None).unwrap().verified);
        let old_manifest = crate::Manifest::load(root).unwrap();
        let old_audio = &old_manifest.tracks[0].audio;
        assert_eq!(old_audio, "/Contents/Ànne _ &/UnknownAlbum/Après-rbx-cdj-2.wav");
        let old_file = under(root, old_audio);
        let old_bytes = std::fs::read(&old_file).unwrap();

        let report = publish(&selected, 20, Some(CompatibilityFormat::Wav)).unwrap();
        assert!(report.verified);
        assert_eq!(report.converted, 1);
        let mut manifest = crate::Manifest::load(root).unwrap();
        let new = manifest.tracks.iter().find(|track| track.export_id == 2).unwrap();
        let new_audio = new.audio.clone();
        assert_eq!(new_audio, "/Contents/Ànne _ &/UnknownAlbum/Après-rbx-cdj-2-1.wav");
        assert_eq!(std::fs::read(&old_file).unwrap(), old_bytes);
        let snapshot = crate::snapshot::Snapshot::read(root).unwrap();
        for catalog in [snapshot.legacy.unwrap(), snapshot.one.unwrap()] {
            assert_eq!(catalog.playlists.len(), 2);
            assert!(catalog.tracks.iter().any(|track| track.id == 1 && &track.path == old_audio));
            assert!(catalog.tracks.iter().any(|track| track.id == 2 && track.path == new_audio));
        }
        let dat = under(root, &new.anlz_dir).join("ANLZ0000.DAT");
        assert_eq!(rbl_anlz::Anlz::read(&dat).unwrap().path().as_deref(), Some(new_audio.as_str()));

        manifest.generation = None;
        manifest.save(root).unwrap();
        let renamed = SourceTrack { artist: "ànne / &".into(), ..selected };
        let repeat = publish(&renamed, 20, Some(CompatibilityFormat::Wav)).unwrap();
        assert!(repeat.verified);
        assert_eq!((repeat.bytes_copied, repeat.converted), (0, 0));
        let rebuilt = crate::Manifest::load(root).unwrap();
        let rebuilt_track = rebuilt.tracks.iter().find(|track| track.export_id == 2).unwrap();
        assert_eq!(rebuilt_track.audio, new_audio);
        assert_eq!(std::fs::read(&old_file).unwrap(), old_bytes);

        // A short conversion from an older build can carry two export ID
        // markers after its separate analysis-collision suffix step.
        let mut historical = rebuilt_track.clone();
        historical.audio = "/Contents/Ànne _ &/UnknownAlbum/Après-rbx-cdj-2-2-1.wav".into();
        let historical_file = under(root, &historical.audio);
        std::fs::copy(under(root, &new_audio), &historical_file).unwrap();
        historical.copy_stamp = copy_stamp(&historical_file).unwrap();
        let reservations = BTreeMap::from([(audio_reservation_key(old_audio), 1)]);
        let (resolved, _) = converted_audio_path(
            root, &crate::layout(&renamed, 2), 2, rbl_audio::compatibility::Target::new(rbl_audio::compatibility::Format::Wav, Some(44_100), Some(24)),
            Some(&historical), &reservations, |_| Ok(true),
        ).unwrap();
        assert_eq!(resolved, historical.audio);
    }

    #[test]
    fn a_long_legacy_conversion_keeps_its_verified_name_on_rebuild() {
        use rbl_audio::compatibility::{Format, convert};
        let source = tempfile::tempdir().unwrap();
        let destination = tempfile::tempdir().unwrap();
        let root = destination.path();
        let stem = "é".repeat(80);
        let mut track = SourceTrack {
            id: 1,
            source_path: source.path().join(format!("{stem}.wav")),
            artist: "Ànne / &".into(),
            analysis: vec![("DAT".into(), rbl_anlz::AnlzBuilder::new().path("/original.wav").finish())],
            ..Default::default()
        };
        generated_convertible_wave(&track.source_path, 24_000, 1);
        let legacy_name = crate::fat_file_name(&format!("{stem}-rbx-cdj-1.wav"));
        assert!(!legacy_name.contains("-rbx-cdj-"), "the old name lost its conversion ID");
        let seed = source.path().join(&legacy_name);
        convert(&track.source_path, &seed, Format::Wav).unwrap();
        let publish = |track: &SourceTrack, compatibility| {
            let playlist = crate::SourcePlaylist {
                id: 1, name: "Set".into(), track_indices: vec![0], ..Default::default()
            };
            crate::export_with_options(
                root, std::slice::from_ref(track), &[playlist], &[],
                &crate::ExportOptions { compatibility, ..Default::default() }, &mut |_| {},
            ).unwrap()
        };
        let original = track.source_path.clone();
        track.source_path = seed;
        assert!(publish(&track, None).verified);
        track.source_path = original;
        // Retain the genuine export's existing output receipt and catalogs.
        // Bind the manifest input to the file this legacy WAV was made from.
        let mut manifest = crate::Manifest::load(root).unwrap();
        manifest.generation = None;
        let entry = &mut manifest.tracks[0];
        assert_eq!(entry.export_id, 1);
        assert!(entry.audio.ends_with(&legacy_name));
        let legacy_path = under(root, &entry.audio);
        let legacy_bytes = std::fs::read(&legacy_path).unwrap();
        (entry.size, entry.modified) = source_stamp(&std::fs::metadata(&track.source_path).unwrap());
        entry.source = track.source_path.to_string_lossy().into_owned();
        entry.conversion = rbl_audio::compatibility::Target::new(rbl_audio::compatibility::Format::Wav, Some(44_100), Some(24)).profile();
        entry.conversion_source_hash = file_hash_cancellable(&track.source_path, &|| false).unwrap();
        manifest.save(root).unwrap();

        let retained = publish(&track, Some(CompatibilityFormat::Wav));
        assert!(retained.verified);
        assert_eq!((retained.reused, retained.bytes_copied, retained.converted), (1, 0, 0));
        let old_audio = manifest.tracks[0].audio.clone();
        let mut manifest = crate::Manifest::load(root).unwrap();
        assert_eq!(manifest.tracks[0].audio, old_audio);
        assert_eq!(std::fs::read(&legacy_path).unwrap(), legacy_bytes);
        let dat = under(root, &manifest.tracks[0].anlz_dir).join("ANLZ0000.DAT");
        assert_eq!(rbl_anlz::Anlz::read(&dat).unwrap().path().as_deref(), Some(old_audio.as_str()));

        // A record without a full output receipt uses the established
        // verified relocation instead of assigning the old truncated name.
        manifest.generation = None;
        manifest.tracks[0].audio_hash = 0;
        manifest.save(root).unwrap();
        let migrated = publish(&track, Some(CompatibilityFormat::Wav));
        assert!(migrated.verified);
        assert_eq!((migrated.reused, migrated.bytes_copied, migrated.converted), (1, 0, 0));
        let manifest = crate::Manifest::load(root).unwrap();
        let entry = &manifest.tracks[0];
        assert!(entry.audio.ends_with("-rbx-cdj-1.wav"));
        let wav_path = under(root, &entry.audio);
        assert_eq!(std::fs::read(&wav_path).unwrap(), legacy_bytes);
        assert!(!legacy_path.exists());
        assert_ne!(entry.size, legacy_bytes.len() as u64, "input and converted sizes must differ");
        let device = root.join("PIONEER/rekordbox");
        let bytes = std::fs::read(device.join("export.pdb")).unwrap();
        let pdb = rbl_pdb::Pdb::parse(&bytes).unwrap();
        let tracks = pdb.track_rows(pdb.table(rbl_pdb::PageType::Tracks).unwrap());
        assert_eq!(tracks[0].file_size as usize, legacy_bytes.len());
        let one = rbl_onelibrary::ExportLibrary::open_read_only(&device.join("exportLibrary.db")).unwrap();
        let size: u32 = one.connection().query_row("SELECT fileSize FROM content", [], |row| row.get(0)).unwrap();
        assert_eq!(size as usize, legacy_bytes.len());
        drop(one);
        let dat = under(root, &entry.anlz_dir).join("ANLZ0000.DAT");
        assert_eq!(rbl_anlz::Anlz::read(&dat).unwrap().path().as_deref(), Some(entry.audio.as_str()));
        let repeat = publish(&track, Some(CompatibilityFormat::Wav));
        assert_eq!((repeat.reused, repeat.bytes_copied, repeat.converted), (1, 0, 0));

        let changed = publish(&track, Some(CompatibilityFormat::Aiff));
        assert!(changed.verified);
        assert_eq!(changed.converted, 1);
        let manifest = crate::Manifest::load(root).unwrap();
        assert!(manifest.tracks[0].audio.ends_with("-rbx-cdj-1.aiff"));
        assert!(!wav_path.exists());
    }

    fn generated_prepared_plan(
        root: &Path,
        plan: &crate::plan::SyncPlan,
        previous: &crate::Manifest,
        options: &crate::ExportOptions<'_>,
        unchanged: &BTreeSet<String>,
        hashes: &std::collections::BTreeMap<String, u64>,
    ) -> Vec<PreparedTrack> {
        let previous_in_place = crate::previous_in_place(root, Some(previous));
        let in_place = crate::in_place_paths(root, &plan.tracks, &previous_in_place);
        let adopted = crate::adopted_paths(
            root,
            &plan.tracks,
            Some(previous),
            &in_place,
            options.sync.map_or(0, |source| source.db_id),
            &mut |_| {},
            &|| false,
        )
        .unwrap();
        let kept = in_place
            .iter()
            .zip(&adopted)
            .map(|(local, adopted)| local.clone().or_else(|| adopted.clone()))
            .collect::<Vec<_>>();
        let ids = crate::assign_ids(&plan.tracks, Some(previous));
        let places = crate::layouts(
            root,
            &plan.tracks,
            &ids,
            "PIONEER",
            Some(previous),
            &kept,
            &previous_in_place,
        )
        .unwrap();
        batch(
            root,
            &plan.tracks,
            &ids,
            places,
            &previous_in_place,
            Some(previous),
            "PIONEER",
            &in_place,
            &adopted,
            options.compatibility,
            options.cache,
            unchanged,
            hashes,
            options.xdj_r1_support,
            &|| false,
            &mut |_, _| Ok(()),
            false,
        )
        .unwrap()
    }

    #[test]
    #[allow(
        clippy::too_many_lines,
        reason = "actual export/plan/preparation causal fixture with independent revision and conversion controls"
    )]
    fn unknown_preview_still_preflights_known_ordinary_audio_copies() {
        let temporary = tempfile::tempdir().unwrap();
        let source = crate::SyncSource {
            db_id: 123,
            tree: vec![crate::SyncNode {
                id: 10,
                parent: 0,
                attribute: 0,
            }],
            ..Default::default()
        };
        let options = crate::ExportOptions {
            sync: Some(&source),
            ..Default::default()
        };
        let playlist = |indices| crate::SourcePlaylist {
            id: 10,
            name: "Generated".into(),
            track_indices: indices,
            ..Default::default()
        };
        let mut unexpectedly_accepted = Vec::new();
        for changed_bytes in [false, true] {
            let base = temporary.path().join(if changed_bytes {
                "changed-bytes"
            } else {
                "mtime-only"
            });
            std::fs::create_dir_all(&base).unwrap();
            let root = base.join("stick");
            let paths = [base.join("a.wav"), base.join("b.wav"), base.join("c.wav")];
            for (index, path) in paths.iter().enumerate() {
                generated_wave(path, 44_100, if index == 2 { 8 } else { 1 });
            }
            let tracks: Vec<_> = paths
                .iter()
                .enumerate()
                .map(|(index, path)| SourceTrack {
                    id: index as u64 + 1,
                    source_path: path.clone(),
                    title: format!("Generated{index}"),
                    duration_sec: if index == 2 { 8 } else { 1 },
                    ..Default::default()
                })
                .collect();
            let initial = crate::export_with_options(
                &root,
                &tracks[..1],
                &[playlist(vec![0])],
                &[],
                &options,
                &mut |_| {},
            )
            .unwrap();
            assert!(initial.verified);
            let previous = crate::Manifest::load(&root).unwrap();
            let a_key = crate::track_key(tracks[0].id, &tracks[0].source_path.to_string_lossy());
            let old = previous
                .tracks
                .iter()
                .find(|entry| entry.key() == a_key)
                .unwrap();
            let published_audio = root.join(old.audio.trim_start_matches('/'));
            let audio_before = std::fs::read(&published_audio).unwrap();
            let audio_time = std::fs::metadata(&published_audio)
                .unwrap()
                .modified()
                .unwrap();
            let database_files = [
                "rekordbox/export.pdb",
                "rekordbox/exportExt.pdb",
                "rekordbox/exportLibrary.db",
                "rbxport/manifest.json",
            ]
            .map(|relative| {
                let path = root.join("PIONEER").join(relative);
                let bytes = std::fs::read(&path).unwrap();
                (path, bytes)
            });
            let previous_time = std::fs::metadata(&paths[0]).unwrap().modified().unwrap();
            if changed_bytes {
                let mut bytes = std::fs::read(&paths[0]).unwrap();
                bytes[44] = 1;
                std::fs::write(&paths[0], bytes).unwrap();
            }
            std::fs::OpenOptions::new()
                .write(true)
                .open(&paths[0])
                .unwrap()
                .set_modified(previous_time + std::time::Duration::from_secs(2))
                .unwrap();
            let lists = [playlist(vec![0, 1, 2])];
            let plan = crate::plan::preview(&root, &tracks, &lists, &[], &options).unwrap();
            assert!(
                plan.unknown_size,
                "same-size revision makes preview uncertainty reachable"
            );
            let hash = file_hash_cancellable(&paths[0], &|| false).unwrap();
            let mut unchanged = BTreeSet::new();
            if old.audio_hash != 0 && old.audio_hash == hash {
                unchanged.insert(a_key.clone());
            }
            assert_eq!(unchanged.contains(&a_key), !changed_bytes);
            let hashes = std::collections::BTreeMap::from([(a_key, hash)]);
            let prepared =
                generated_prepared_plan(&root, &plan, &previous, &options, &unchanged, &hashes);
            assert_eq!(prepared.len(), 3);
            for (index, entry) in prepared.iter().enumerate() {
                let Ok(AudioPreparation::Ready(audio)) = entry else {
                    panic!("all generated inputs must prepare")
                };
                assert!(audio.placement.conversion.is_none());
                assert_eq!(audio.writes_audio(), index != 0 || changed_bytes);
                assert_eq!(audio.unchanged, index == 0 && !changed_bytes);
            }
            let unit = crate::plan::allocation_unit(&root);
            let trusted = incremental::trusted_paths(&root, Some(&previous)).unwrap();
            let overlap = overlap_space(&root, Some(&previous), &prepared, &trusted, unit).unwrap();
            assert_eq!(overlap.allocated, 0);
            let small = crate::plan::allocation(std::fs::metadata(&paths[1]).unwrap().len(), unit);
            let large = crate::plan::allocation(std::fs::metadata(&paths[2]).unwrap().len(), unit);
            let available = small + unit;
            assert!(available >= small && available < large);
            assert!(
                preflight(
                    &prepared,
                    plan.peak_bytes,
                    plan.overlap_bytes,
                    overlap,
                    false,
                    unit,
                    || Ok(available)
                )
                .is_err(),
                "known-plan control refuses the same bound"
            );
            let queried = std::cell::Cell::new(false);
            let result = preflight(
                &prepared,
                plan.peak_bytes,
                plan.overlap_bytes,
                overlap,
                plan.unknown_size,
                unit,
                || {
                    queried.set(true);
                    Ok(available)
                },
            );
            eprintln!(
                "ordinary_copy_probe changed_bytes={changed_bytes} preview_unknown={} small={small} large={large} available={available} capacity_queried={} accepted={}",
                plan.unknown_size,
                queried.get(),
                result.is_ok()
            );
            unexpectedly_accepted.push(result.is_ok());
            let floor = small + large + if changed_bytes { small } else { 0 };
            assert!(
                preflight(
                    &prepared,
                    plan.peak_bytes,
                    plan.overlap_bytes,
                    overlap,
                    true,
                    unit,
                    || Ok(floor - 1)
                )
                .is_err()
            );
            preflight(
                &prepared,
                plan.peak_bytes,
                plan.overlap_bytes,
                overlap,
                true,
                unit,
                || Ok(floor),
            )
            .unwrap();
            // Relocation images are an independent allocation, charged once
            // beside ordinary writes rather than replacing their minimum.
            assert!(
                preflight(
                    &prepared,
                    plan.peak_bytes,
                    plan.overlap_bytes,
                    super::tests::overlap(unit),
                    true,
                    unit,
                    || Ok(floor + unit - 1)
                )
                .is_err()
            );
            preflight(
                &prepared,
                plan.peak_bytes,
                plan.overlap_bytes,
                super::tests::overlap(unit),
                true,
                unit,
                || Ok(floor + unit),
            )
            .unwrap();
            assert_eq!(std::fs::read(&published_audio).unwrap(), audio_before);
            assert_eq!(
                std::fs::metadata(&published_audio)
                    .unwrap()
                    .modified()
                    .unwrap(),
                audio_time
            );
            for (path, bytes) in database_files {
                assert_eq!(std::fs::read(path).unwrap(), bytes);
            }
            assert!(!crate::recovery_pending(&root));
        }
        // An unknown conversion's original source length is not its output
        // allocation. Preserve that distinction rather than guessing a floor.
        let root = temporary.path().join("unknown-conversion");
        let path = temporary.path().join("96khz.wav");
        generated_convertible_wave(&path, 96_000, 1);
        let track = SourceTrack {
            id: 4,
            source_path: path,
            title: "Generated conversion".into(),
            duration_sec: 0,
            ..Default::default()
        };
        let converted = crate::ExportOptions {
            compatibility: Some(CompatibilityFormat::Mp3),
            ..Default::default()
        };
        let empty = crate::Manifest {
            generation: None,
            db_id: 0,
            baseline: None,
            version: crate::manifest::MANIFEST_VERSION,
            written: String::new(),
            tracks: Vec::new(),
            playlists: Vec::new(),
            loose: Vec::new(),
        };
        let plan =
            crate::plan::preview(&root, &[track], &[playlist(vec![0])], &[], &converted).unwrap();
        assert!(plan.unknown_size);
        let prepared = generated_prepared_plan(
            &root,
            &plan,
            &empty,
            &converted,
            &BTreeSet::new(),
            &std::collections::BTreeMap::new(),
        );
        let Ok(AudioPreparation::Ready(audio)) = &prepared[0] else {
            panic!("valid generated conversion")
        };
        assert!(audio.writes_audio() && audio.placement.conversion.is_some());
        let unit = crate::plan::allocation_unit(&root);
        preflight(
            &prepared,
            plan.peak_bytes,
            0,
            OverlapSpace::default(),
            true,
            unit,
            || Ok(0),
        )
        .unwrap();
        assert!(
            unexpectedly_accepted.iter().all(|accepted| !accepted),
            "known ordinary copies must refuse this constrained capacity even when preview was uncertain"
        );
    }

    #[test]
    fn a_preview_without_recorded_tracks_does_not_probe_or_prepare_audio() {
        let temporary = tempfile::tempdir().unwrap();
        let track = SourceTrack {
            id: 1,
            source_path: Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../rbl-audio/tests/fixtures/stereo-96k.flac"),
            ..Default::default()
        };
        let empty = super::super::Manifest {
            generation: None,
            db_id: 123,
            baseline: None,
            version: super::super::manifest::MANIFEST_VERSION,
            written: String::new(),
            tracks: Vec::new(),
            playlists: Vec::new(),
            loose: Vec::new(),
        };
        for previous in [None, Some(&empty)] {
            let cache_root = temporary.path().join("unneeded-cache");
            let cache = cache::PreparationCache::new(cache_root.clone());
            let options = super::super::ExportOptions {
                compatibility: Some(CompatibilityFormat::Aiff),
                cache: Some(&cache),
                ..Default::default()
            };
            let mut estimate = super::super::estimate::Estimate::default();
            assert_eq!(
                preview_overlap(
                    temporary.path(),
                    std::slice::from_ref(&track),
                    previous,
                    "PIONEER",
                    &estimate,
                    &options,
                    &BTreeSet::new(),
                    4096
                )
                .unwrap(),
                (0, false)
            );
            assert!(
                !cache_root.exists(),
                "without a recorded track no audio preparation/probe is needed"
            );
            estimate.uncertain_adoption_bytes = 1;
            assert_eq!(
                preview_overlap(
                    temporary.path(),
                    std::slice::from_ref(&track),
                    previous,
                    "PIONEER",
                    &estimate,
                    &options,
                    &BTreeSet::new(),
                    4096
                )
                .unwrap(),
                (0, true)
            );
            assert!(!cache_root.exists());
        }
    }

    #[test]
    fn preflight_checks_known_overlap_even_with_uncertain_base() {
        let unit = 4096;
        assert!(preflight(&[], 1_000_000, 0, overlap(8192), true, unit, || Ok(8191)).is_err());
        preflight(
            &[],
            1_000_000,
            0,
            OverlapSpace {
                allocated: 8192,
                temporary: 16384,
            },
            true,
            unit,
            || Ok(8192),
        )
        .unwrap();
        preflight(&[], 1_000_000, 0, overlap(0), true, unit, || {
            panic!("no known requirement")
        })
        .unwrap();
    }

    #[test]
    fn preflight_preserves_original_and_saturated_peaks() {
        let unit = 4096;
        assert!(
            preflight(&[], u64::MAX, u64::MAX, overlap(1), false, unit, || Ok(
                u64::MAX - 1
            ))
            .is_err()
        );
        assert!(preflight(&[], 100, 90, overlap(1), false, unit, || Ok(99)).is_err());
        assert!(preflight(&[], 100, 0, overlap(50), false, unit, || Ok(149)).is_err());
        preflight(&[], 100, 0, overlap(50), false, unit, || Ok(150)).unwrap();
    }

    #[test]
    fn fatal_prepared_errors_are_not_masked_but_skipped_tracks_keep_the_overlap_floor() {
        let unit = 4096;
        let fatal = [Err(ExportError::Cancelled)];
        preflight(&fatal, u64::MAX, 0, overlap(8192), false, unit, || {
            panic!("retain the prepared fatal error")
        })
        .unwrap();
        let skipped = [Ok(AudioPreparation::Failed("read failed".into()))];
        assert!(
            preflight(&skipped, u64::MAX, 0, overlap(8192), true, unit, || Ok(
                8191
            ))
            .is_err()
        );
        preflight(&skipped, u64::MAX, 0, overlap(8192), true, unit, || {
            Ok(8192)
        })
        .unwrap();
    }
}
