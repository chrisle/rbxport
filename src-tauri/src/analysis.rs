//! Analysing a track and keeping the result.
//!
//! One command does the whole job: decode, analyse, author the three
//! analysis files into the library's share tree, and register the result
//! on the track's row. The files go first — a row naming files that are not
//! there would show a track as analysed with nothing to draw — and each is
//! written beside its final name and renamed into place, so a crash mid-way
//! leaves the previous files whole.
//!
//! The index is not patched track by track: the columns are shared with
//! every open view, and a reload costs 233 ms on the reference library
//! [OBS]. The frontend draws the new BPM, key and analysed mark from the
//! answer itself, and asks for one reload when its queue drains.

use std::sync::Arc;

use tauri::State;

use crate::commands::{blocking, write_error};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::state::AppState;

/// How much of a file is held in memory for analysis, in seconds.
///
/// Tempo and key are global properties and three minutes settle them, so
/// thirty minutes is plenty for both and stops a two-hour mix from becoming
/// a gigabyte of samples. The grid and the waveforms still have to reach
/// the end of the track, as rekordbox's do — a CDJ draws nothing past where
/// they stop — so the rest of a longer file is decoded too, but streamed:
/// folded into the waveform as it goes, with the grid carried on at the
/// last tempo (see [`analyse_file`]).
const DECODE_CAP_SECS: f64 = 1800.0;

const ANALYSIS_LOCKED: &str = "This track's analysis is locked. Unlock it to analyze.";

/// How near an existing memory cue has to be to the first beat to count as
/// one already there. Re-analysing with the same settings places the first
/// beat on the same millisecond, so this only absorbs rounding; a beat that
/// moved further is a new place and gets its own cue.
const FIRST_BEAT_CUE_TOLERANCE_MS: u32 = 5;

/// How often a deck watching a track being analysed is shown the waveform
/// so far. A five-minute file decodes in about a fifth of a second in a
/// release build, so this is a handful of steps from left to right.
const DRAWING_INTERVAL: std::time::Duration = std::time::Duration::from_millis(50);

/// Where an analysis shows its waveform as the file decodes, for a deck that
/// has the track loaded.
pub(crate) struct Drawing<'a> {
    /// Called with each snapshot: the waveform so far, over the whole track.
    pub publish: &'a dyn Fn(rbl_analysis::waveform::Waveform),
    /// The track's length as the library has it, for a file whose container
    /// does not say how long it is.
    pub length_secs: Option<f64>,
}

/// Per-batch choices from the Analysis Setting dialog. Missing settings
/// preserve the defaults used by imports and older callers.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
#[allow(clippy::struct_excessive_bools, reason = "the dialog's independent checkboxes, sent together")]
pub struct AnalysisSettings {
    pub bpm_grid: bool,
    pub key: bool,
    pub high_precision: bool,
    pub min_bpm: f64,
    pub max_bpm: f64,
    /// Add a memory cue on the first beat of the new grid, unless one is
    /// already there. Only a BPM / Grid pass has a grid to place it on.
    pub first_beat_cue: bool,
    /// Explicit selected order; None preserves the optimized legacy preset.
    pub stage_order: Option<Vec<String>>,
    pub extension_stages: Vec<String>,
    pub stage_settings: std::collections::BTreeMap<String, serde_json::Value>,
}

impl Default for AnalysisSettings {
    fn default() -> Self {
        Self { bpm_grid: true, key: true, high_precision: true, min_bpm: 70.0, max_bpm: 180.0, first_beat_cue: false, stage_order: None, extension_stages: Vec::new(), stage_settings: std::collections::BTreeMap::new() }
    }
}

impl AnalysisSettings {
    fn options(&self, preset: rbl_analysis::AnalysisPreset) -> AppResult<rbl_analysis::AnalysisOptions> {
        if !self.bpm_grid && !self.key && self.extension_stages.is_empty() {
            return Err(AppError::new(ErrorKind::Malformed, "Select BPM / Grid or KEY to analyze."));
        }
        if !self.min_bpm.is_finite() || !self.max_bpm.is_finite()
            || self.min_bpm < 40.0 || self.max_bpm > 300.0 || self.min_bpm >= self.max_bpm {
            return Err(AppError::new(ErrorKind::Malformed, "Choose a valid BPM range between 40 and 300."));
        }
        let mut options = preset.options();
        options.tempo.min_bpm = self.min_bpm;
        options.tempo.max_bpm = self.max_bpm;
        options.tempo.placement = if self.high_precision {
            rbl_analysis::tempo::Placement::Attack
        } else {
            rbl_analysis::tempo::Placement::Envelope
        };
        Ok(options)
    }
}

/// What analysing one track produced.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalysisResultDto {
    /// Serializable extension results, keyed by each registered artifact ID.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub analysis_artifacts: std::collections::BTreeMap<String, serde_json::Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub completed_stages: Vec<String>,
    pub track_id: String,
    pub analysed: u8,
    /// BPM x100, as rekordbox stores it.
    pub bpm_x100: u32,
    pub key: String,
    pub beats: u32,
    /// Peak sample magnitude, 0..=1.
    pub peak: f32,
    pub duration_sec: u32,
    pub elapsed_ms: u64,
    /// Where the analysis files went, share-relative.
    pub analysis_path: String,
    /// Whether this pass added a memory cue on the first beat, so the
    /// command can tell decks showing the track to refetch its cues.
    #[serde(skip)]
    pub added_first_beat_cue: bool,
    /// The key this pass found, for "Write the value to the ID3 tag"; `None`
    /// when it found none or did not look.
    #[serde(skip)]
    pub detected_key: Option<crate::key_tag::DetectedKey>,
}

/// Registered analysis options for the dialog, including downstream stages.
#[tauri::command]
pub fn analysis_stages() -> AppResult<Vec<rbl_analysis::stages::StageDescriptor>> {
    let settings=AnalysisSettings::default();
    Ok(crate::analysis_pipeline::registry(&rbl_analysis::AnalysisPreset::Rbxport.options(),&settings)?.descriptors())
}

/// Analyses one track and keeps the result: the files in the share tree,
/// the BPM, key, length and analysis path on the row.
///
/// Refused, with the reason, while rekordbox holds the library; nothing is
/// written to the share tree either in that case, since the files are only
/// reachable through the row.
///
/// With `drawing`, the waveform is also shown as the file decodes: each
/// snapshot replaces the track's drawing, which `track_waveform` serves, and
/// `analysis:progress` names the track so a deck showing it fetches again.
#[tauri::command]
#[allow(clippy::too_many_arguments, reason = "Tauri injects the application states alongside command arguments")]
pub async fn analyse_track<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    editor: State<'_, Arc<crate::grid::GridEditor>>,
    track_id: String,
    mode: Option<String>,
    settings: Option<AnalysisSettings>,
    key_tag: Option<crate::key_tag::KeyNotation>,
    drawing: Option<bool>,
    key_display: Option<crate::key_tag::KeyNotation>,
) -> AppResult<AnalysisResultDto> {
    let preset = match mode.as_deref().unwrap_or("rbxport") {
        "rekordbox" => rbl_analysis::AnalysisPreset::Rekordbox,
        "rbxport" => rbl_analysis::AnalysisPreset::Rbxport,
        _ => return Err(AppError::new(ErrorKind::Malformed, "Unknown analysis mode.")),
    };
    let library = state.library()?;
    let share = state.share_root();
    let state = Arc::clone(&state);
    let editor = Arc::clone(&editor);
    let settings = settings.unwrap_or_default();
    let notation = key_display.or(key_tag).unwrap_or(crate::key_tag::KeyNotation::Classic);
    let drawing = drawing.unwrap_or(false);
    let drawn = track_id.clone();
    let progress = {
        let state = Arc::clone(&state);
        let app = app.clone();
        let track = track_id.clone();
        move |waveform: rbl_analysis::waveform::Waveform| {
            state.set_drawing(&track, Some(Arc::new(waveform)));
            // The track's id, well inside the 1 KB event cap; the waveform
            // itself is fetched, as the finished one is.
            let _ = tauri::Emitter::emit(&app, "analysis:progress", &track);
        }
    };
    let worker = Arc::clone(&state);
    let finished = blocking("analyse_track", move || {
        let state = worker;
        let length_secs = library.row_of(&track_id)
            .and_then(|row| library.length_sec.get(row as usize).copied())
            .filter(|&secs| secs > 0)
            .map(f64::from);
        let hook = Drawing { publish: &progress, length_secs };
        let result = analyse_and_save_notated(&state, &library, &share, &track_id, preset, &settings, &editor, drawing.then_some(&hook), notation)?;
        // After the library has the key, as rekordbox writes the tag after
        // `modTrackKeyInfo` stores it. Only with the preference on, which is
        // what `key_tag` being sent says.
        if let (Some(notation), Some(key)) = (key_tag, result.detected_key.as_ref()) {
            let path = library.row_of(&track_id).map_or("", |row| library.folder_path.get(row as usize));
            crate::key_tag::write_logged(&track_id, path, key.name_for(notation));
        }
        Ok(result)
    }).await;
    // Finished or failed, the drawing is over: from here a deck reads the
    // track's own files, or nothing.
    if drawing {
        state.set_drawing(&drawn, None);
    }
    let result = finished?;
    // The track's id, well inside the 1 KB event cap: a deck showing the
    // track redraws its waveform and grid from the new files.
    let _ = tauri::Emitter::emit(&app, "analysis:changed", &result.track_id);
    if result.added_first_beat_cue {
        let _ = tauri::Emitter::emit(&app, "cues:changed", &result.track_id);
    }
    Ok(result)
}

/// The whole job, apart from the event: what the command runs on a worker
/// thread, and what the tests run directly.
#[cfg(test)]
#[allow(clippy::too_many_arguments, reason = "the command's inputs, passed through to one worker")]
fn analyse_and_save(
    state: &AppState,
    library: &rbl_index::Library,
    share: &std::path::Path,
    track_id: &str,
    preset: rbl_analysis::AnalysisPreset,
    settings: &AnalysisSettings,
    editor: &crate::grid::GridEditor,
    drawing: Option<&Drawing<'_>>,
) -> AppResult<AnalysisResultDto> {
    analyse_and_save_notated(state, library, share, track_id, preset, settings, editor, drawing, crate::key_tag::KeyNotation::Classic)
}

#[allow(clippy::too_many_arguments, reason = "the command's inputs, passed through to one worker")]
fn analyse_and_save_notated(
    state: &AppState,
    library: &rbl_index::Library,
    share: &std::path::Path,
    track_id: &str,
    preset: rbl_analysis::AnalysisPreset,
    settings: &AnalysisSettings,
    editor: &crate::grid::GridEditor,
    drawing: Option<&Drawing<'_>>,
    notation: crate::key_tag::KeyNotation,
) -> AppResult<AnalysisResultDto> {
    let options = settings.options(preset)?;
    let registry=crate::analysis_pipeline::registry(&options,settings)?;
    let plan=crate::analysis_pipeline::plan(&registry,settings)?;
    let ordered=settings.stage_order.is_some() || !settings.extension_stages.is_empty();
    // By the id map rather than a scan: a queue analyses hundreds of
    // tracks, and each scan is 38,681 comparisons.
    let Some(row) = library.row_of(track_id) else {
        return Err(AppError::new(ErrorKind::NotFound, "That track is not in the library."));
    };
    let row = row as usize;
    if editor.is_locked(track_id) || state.analysis_locked_before_decode(track_id).map_err(write_error)? {
        return Err(AppError::new(ErrorKind::ReadOnly, ANALYSIS_LOCKED));
    }
    let path = library.folder_path.get(row);
    if path.is_empty() {
        return Err(AppError::new(ErrorKind::NotFound, "That track has no file path."));
    }
    // Checked before the decode, which is seconds of work that would
    // only end in the same refusal.
    if library_locked(state) {
        return Err(AppError::new(
            ErrorKind::ReadOnly,
            "rekordbox is running. Quit it before analysing.",
        ));
    }

    let started = std::time::Instant::now();
    if !settings.bpm_grid && !ordered {
        let audio = rbl_audio::decode_mono(std::path::Path::new(path), Some(DECODE_CAP_SECS)).map_err(|e| decode_error(&e))?;
        return analyse_key_only(state, library, row, track_id, &audio, editor, started, notation);
    }
    let captured=std::cell::RefCell::new(None);
    let (analysis,waves,duration_secs)=if ordered {
        analyse_file_with(std::path::Path::new(path),DECODE_CAP_SECS,drawing,&|samples,rate,complete| {
            let result=crate::analysis_pipeline::execute(&registry,&plan,samples,rate,complete)?;
            let analysis=result.analysis.clone();*captured.borrow_mut()=Some(result);Ok(analysis)
        })?
    } else {analyse_file(std::path::Path::new(path),&options,DECODE_CAP_SECS,drawing)?};
    let (analysis_artifacts,completed_stages)=captured.into_inner().map_or_else(||(std::collections::BTreeMap::new(),Vec::new()),|r|(r.artifacts,r.order));
    if !settings.bpm_grid {
        let mut result=if settings.key {
            save_key_only(state,library,row,track_id,analysis.key.as_ref(),analysis.peak,editor,started,notation)?
        } else {
            AnalysisResultDto {analysis_artifacts:std::collections::BTreeMap::new(),completed_stages:Vec::new(),track_id:track_id.into(),analysed:library.analysed.get(row).copied().unwrap_or(0),bpm_x100:library.bpm_x100.get(row).copied().unwrap_or(0),key:library.keys.name(library.key.get(row).copied().unwrap_or(0)).into(),beats:0,peak:analysis.peak,duration_sec:library.length_sec.get(row).copied().unwrap_or(0),elapsed_ms:u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),analysis_path:state.analysis_path_of(library,row,track_id),added_first_beat_cue:false,detected_key:None}
        };
        result.analysis_artifacts=analysis_artifacts;result.completed_stages=completed_stages;return Ok(result);
    }

    let _edit_guard = state.edit_gate.lock();
    ensure_analysis_unlocked(state, editor, track_id)?;
    let _files_guard = state.analysis_write.lock();
    let location = state.location()?;
    crate::file_journal::recover(state.backup_dir(), &location)?;
    let found_key = settings.key.then(|| analysis.key.as_ref().map(detected)).flatten();
    let detected_key = found_key.as_ref().map(|k| k.name_for(notation).to_owned());
    let master_identity = || rbl_core::durable::file_identity_at(&location.master_db)
        .map_err(rbl_db::DbError::from);
    let master = master_identity().map_err(write_error)?;
    let check_master = || {
        if master_identity()? != master {
            return Err(rbl_db::DbError::WriteRefused("The library database changed during analysis preparation.".into()));
        }
        Ok(())
    };
    let relative = state.write(|writer| {
        if writer.library().location().master_db != location.master_db {
            return Err(rbl_db::DbError::WriteRefused("The selected library changed during analysis preparation.".into()));
        }
        check_master()?;
        writer.import_artwork(track_id)?;
        // Artwork may read and write files before we reuse this DB handle.
        check_master()?;
        // Keep the current association or derive the desktop path from the UUID.
        let current = state.analysis_path_of(library, row, track_id);
        let relative = if current.is_empty() { writer.analysis_data_path_for(track_id)? } else { current };
        // Sparse libraries need the detected lookup key before registering the analysis.
        if let Some(key) = &detected_key {
            writer.ensure_detected_key(key)?;
        }
        Ok(relative)
    }).map_err(write_error)?;
    let dat = rbl_anlz::resolve(share, &relative);
    let existing = [
        rbl_anlz::Anlz::read(&dat).ok(),
        rbl_anlz::Anlz::read(&rbl_anlz::sibling(&dat, "EXT")).ok(),
        rbl_anlz::Anlz::read(&rbl_anlz::sibling(&dat, "2EX")).ok(),
    ];
    let beats: Vec<rbl_anlz::Beat> = analysis
        .tempo
        .beats
        .iter()
        .map(|b| rbl_anlz::Beat { beat_number: b.beat_number, tempo_x100: b.tempo_x100, time_ms: b.time_ms })
        .collect();
    // `PPTH` as rekordbox writes it in the share tree: `?/<file name>`. The
    // full path this wrote before is not what rekordbox derives for the
    // track (issue #323).
    // Every saved waveform uses the completed blue, RGB and 3-band pass.
    let files = rbl_anlz::author_with_rekordbox_waves(
        &rbl_anlz::share_tree_ppth(path),
        &beats,
        &waves,
        rbl_anlz::Existing { dat: existing[0].as_ref(), ext: existing[1].as_ref(), two_ex: existing[2].as_ref() },
    );
    // Clamp before narrowing so the conversion cannot truncate.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped into 0..=u32::MAX on the line above")]
    let to_u32 = |v: f64| v.round().clamp(0.0, f64::from(u32::MAX)) as u32;
    let bpm_x100 = to_u32(analysis.tempo.bpm * 100.0);
    let key = detected_key.clone().unwrap_or_else(|| library.keys.name(library.key.get(row).copied().unwrap_or(0)).to_owned());
    let duration_sec = to_u32(duration_secs);
    // The whole file was decoded, however long, so this is its length.
    let length_sec = Some(duration_sec);

    check_master().map_err(write_error)?;
    save_analysis_files(state, &location, track_id, &dat, files, bpm_x100, detected_key.as_deref(), &relative, length_sec, editor)?;
    state.note_analysis(track_id, &relative, &dat);
    let added_first_beat_cue = match beats.first() {
        Some(first) if settings.first_beat_cue => add_first_beat_cue(state, library, track_id, first.time_ms)?,
        _ => false,
    };

    Ok(AnalysisResultDto {
        analysis_artifacts,
        completed_stages,
        track_id: track_id.to_owned(),
        analysed: u8::try_from(rbl_db::write::ANALYSED_BY_THIS_APP).unwrap_or(u8::MAX),
        bpm_x100,
        key,
        beats: u32::try_from(beats.len()).unwrap_or(u32::MAX),
        peak: analysis.peak,
        duration_sec,
        elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        analysis_path: relative,
        added_first_beat_cue,
        detected_key: found_key,
    })
}

fn detected(key: &rbl_analysis::key::MusicalKey) -> crate::key_tag::DetectedKey {
    crate::key_tag::DetectedKey { classic: key.name.clone(), camelot: key.camelot() }
}

fn decode_error(e: &rbl_audio::AudioError) -> AppError {
    AppError::new(ErrorKind::Malformed, "That file could not be decoded.").with_detail(e.to_string())
}

/// Decodes and analyses a whole file, holding at most `head_secs` of it.
///
/// The tempo, key and level come from the first `head_secs`. A file longer
/// than that is decoded on to its end without being kept: its waveform is
/// built from every sample, start to finish, and the grid is carried on at
/// the head's last tempo, so both reach the end of the track the way
/// rekordbox's do [OBS: a 40.8-minute rekordbox export has `PWV5`/`PWV7`
/// for all 2,447.9 s and its last beat at 2,447.5 s]. Before this the
/// waveform and grid stopped at the half hour (#156).
///
/// With `drawing`, every sample also goes through a waveform builder from
/// the start, and a snapshot of it is published as the file decodes, laid
/// out over the length the container declares (or the library's, when it
/// does not): the waveform fills in from the left. That is a second
/// waveform pass, about a fifth of the analysis, so only a deck that is
/// watching asks for it.
///
/// rekordbox's own colour and 3-band waveforms are drawn from every frame
/// of the file, in stereo, as the decode goes.
///
/// Resolves to the analysis, those waveforms and the file's length in seconds.
fn analyse_file(
    path: &std::path::Path,
    options: &rbl_analysis::AnalysisOptions,
    head_secs: f64,
    drawing: Option<&Drawing<'_>>,
) -> AppResult<(rbl_analysis::Analysis, rbl_anlz::RekordboxWaves, f64)> {
    analyse_file_with(path,head_secs,drawing,&|samples,rate,_complete|Ok(rbl_analysis::analyse_with(samples,rate,*options)))
}

fn analyse_file_with(
    path:&std::path::Path,head_secs:f64,drawing:Option<&Drawing<'_>>,
    run:&impl Fn(&[f32],u32,bool)->AppResult<rbl_analysis::Analysis>,
)->AppResult<(rbl_analysis::Analysis,rbl_anlz::RekordboxWaves,f64)> {
    let mut stream = rbl_audio::MonoStream::open(path).map_err(|e| decode_error(&e))?;
    let mut creator = rbl_analysis::wave_creator::WaveCreator::new(stream.sample_rate());
    if let Some(frames) = stream.expected_frames() {
        creator.reserve(frames);
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a positive number of seconds at an audio rate")]
    let cap = (head_secs.max(0.0) * f64::from(stream.sample_rate())) as usize;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a positive number of seconds at an audio rate")]
    let expected = stream.expected_frames().and_then(|frames| usize::try_from(frames).ok())
        .or_else(|| drawing?.length_secs.map(|secs| (secs * f64::from(stream.sample_rate())) as usize))
        .unwrap_or(0);
    let mut head: Vec<f32> = Vec::with_capacity(cap.min(1 << 24));
    // The whole file's waveform, which begins with the head: built past the
    // head, or from the first sample for a drawing.
    let mut builder: Option<rbl_analysis::waveform::Builder> = None;
    // How much of the head the builder has been given.
    let mut fed = 0;
    let mut past_head = false;
    let mut shown = std::time::Instant::now();
    while let Some((chunk, frames)) = stream.next_frames() {
        creator.push(frames);
        if past_head {
            if let Some(builder) = builder.as_mut() {
                builder.push(chunk);
            }
        } else {
            head.extend_from_slice(chunk);
            if drawing.is_some() || head.len() > cap {
                let builder = builder.get_or_insert_with(|| rbl_analysis::waveform::Builder::new(stream.sample_rate()));
                builder.push(&head[fed..]);
                fed = head.len();
            }
            if head.len() > cap {
                head.truncate(cap);
                head.shrink_to_fit();
                past_head = true;
            }
        }
        if let (Some(drawing), Some(builder)) = (drawing, builder.as_ref()) {
            if shown.elapsed() >= DRAWING_INTERVAL {
                (drawing.publish)(builder.snapshot(expected));
                shown = std::time::Instant::now();
            }
        }
    }
    // All of it, while the tempo, key and phrases are worked out.
    if let (Some(drawing), Some(builder)) = (drawing, builder.as_ref()) {
        (drawing.publish)(builder.snapshot(builder.samples()));
    }
    if head.is_empty() {
        return Err(decode_error(&rbl_audio::AudioError::Unsupported("decoded no samples".into())));
    }
    let rate = stream.sample_rate();
    let audio = rbl_audio::Audio { samples: head, sample_rate: rate, source_channels: stream.source_channels() };
    let mut analysis = run(&audio.samples,rate,!past_head)?;
    let waves = rekordbox_waves(creator.finish());
    let Some(builder) = builder.filter(|_| past_head) else {
        return Ok((analysis, waves, audio.duration_secs()));
    };
    #[allow(clippy::cast_precision_loss, reason = "a sample count well inside f64's exact range")]
    let duration_secs = builder.samples() as f64 / f64::from(rate.max(1));
    analysis.peak = analysis.peak.max(builder.peak());
    analysis.tempo.extend_to(duration_secs);
    analysis.waveform = builder.finish();
    Ok((analysis, waves, duration_secs))
}

/// The analyser's waveforms as the file author takes them: the same payloads.
fn rekordbox_waves(waves: rbl_analysis::wave_creator::Waves) -> rbl_anlz::RekordboxWaves {
    rbl_anlz::RekordboxWaves {
        pwav: waves.pwav,
        pwv2: waves.pwv2,
        pwvc: waves.pwvc,
        pwv3: waves.pwv3,
        pwv4: waves.pwv4,
        pwv5: waves.pwv5,
        pwv6: waves.pwv6,
        pwv7: waves.pwv7,
    }
}

/// Prepare a loose file for a USB-only export. All work stays in memory;
/// the export journal publishes its analysis and device rows together.
pub(crate) fn usb_source(path: &std::path::Path, notation: crate::key_tag::KeyNotation) -> AppResult<rbl_export::SourceTrack> {
    let tags = rbl_db::import::read_tags(path).map_err(|error| {
        AppError::new(
            ErrorKind::Malformed,
            "That USB file could not be read as audio.",
        )
        .with_detail(error.to_string())
    })?;
    let options = AnalysisSettings::default().options(rbl_analysis::AnalysisPreset::Rekordbox)?;
    let (analysis, waves, duration) = analyse_file(path, &options, DECODE_CAP_SECS, None)?;
    let beats: Vec<rbl_anlz::Beat> = analysis
        .tempo
        .beats
        .iter()
        .map(|beat| rbl_anlz::Beat {
            beat_number: beat.beat_number,
            tempo_x100: beat.tempo_x100,
            time_ms: beat.time_ms,
        })
        .collect();
    let files = rbl_anlz::author_with_rekordbox_waves(
        "/pending",
        &beats,
        &waves,
        rbl_anlz::Existing {
            dat: None,
            ext: None,
            two_ex: None,
        },
    );
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped before narrowing"
    )]
    let bpm_x100 = (analysis.tempo.bpm * 100.0)
        .round()
        .clamp(0.0, f64::from(u32::MAX)) as u32;
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped before narrowing"
    )]
    let duration_sec = duration.round().clamp(0.0, f64::from(u16::MAX)) as u16;
    Ok(rbl_export::SourceTrack {
        id: 0,
        source_path: path.to_path_buf(),
        title: tags.title,
        artist: tags.artist,
        album: tags.album,
        genre: tags.genre,
        label: tags.label,
        key: analysis
            .key
            .as_ref()
            .map_or(tags.key, |key| detected(key).name_for(notation).to_owned()),
        comment: tags.comment,
        duration_sec,
        bpm_x100,
        bitrate: tags.bitrate,
        sample_rate: tags.sample_rate,
        file_size: tags.file_size,
        year: tags.year,
        metadata: rbl_core::ExportMetadata {
            track_number: u32::from(tags.track_no),
            bit_depth: u16::from(tags.bit_depth),
            analysed: u32::try_from(rbl_db::write::ANALYSED_BY_THIS_APP).unwrap_or_default(),
            content_link: rbl_core::device_content_link(rbl_db::write::CONTENT_LINK_LOCAL),
            ..rbl_core::ExportMetadata::default()
        },
        cues: Some(Vec::new()),
        analysis: vec![
            ("DAT".into(), files.dat),
            ("EXT".into(), files.ext),
            ("2EX".into(), files.two_ex),
        ],
        ..rbl_export::SourceTrack::default()
    })
}

/// Adds a memory cue at `first_beat_ms` unless a memory cue is already
/// there, and re-reads the track's cues into the index. Resolves to whether
/// a cue was added.
///
/// Runs after the analysis is published, so a refusal here leaves the new
/// grid in place; the error says the analysis was saved and only the cue
/// is missing.
fn add_first_beat_cue(
    state: &AppState,
    library: &rbl_index::Library,
    track_id: &str,
    first_beat_ms: u32,
) -> AppResult<bool> {
    // The index is current: every cue edit re-reads its track's cues.
    let Some(row) = library.row_of(track_id) else { return Ok(false) };
    if !needs_first_beat_cue(&library.cues_of(row), first_beat_ms) {
        return Ok(false);
    }
    state
        .write_then(
            |writer| writer.add_cue(track_id, rbl_index::Cue::MEMORY, first_beat_ms),
            |db, _cue| rbl_index::reload_cues_of(db, library, track_id).map_err(rbl_db::DbError::from),
        )
        .map_err(|e| {
            let cause = write_error(e);
            AppError::new(cause.kind, "The analysis was saved, but the first-beat memory cue could not be added.")
                .with_detail(cause.message)
        })?;
    Ok(true)
}

/// Whether no memory cue (or memory loop) already starts on the first beat.
fn needs_first_beat_cue(cues: &[rbl_index::Cue], first_beat_ms: u32) -> bool {
    !cues.iter().any(|cue| cue.is_memory() && cue.position_ms.abs_diff(first_beat_ms) <= FIRST_BEAT_CUE_TOLERANCE_MS)
}

/// Journals, publishes and registers a fresh analysis — the on-disk half of
/// [`analyse_and_save`], once the analysis itself has been computed.
#[allow(clippy::too_many_arguments, reason = "everything analyse_and_save already computed, passed through")]
fn save_analysis_files(
    state: &AppState,
    location: &rbl_db::LibraryLocation,
    track_id: &str,
    dat: &std::path::Path,
    files: rbl_anlz::AnalysisFiles,
    bpm_x100: u32,
    detected_key: Option<&str>,
    relative: &str,
    length_sec: Option<u32>,
    editor: &crate::grid::GridEditor,
) -> AppResult<()> {
    let journal = crate::file_journal::FileJournal::prepare(state.backup_dir(), location, track_id,
        bpm_x100, Some(relative.to_owned()), true, &[
            (dat.to_owned(), files.dat), (rbl_anlz::sibling(dat, "EXT"), files.ext),
            (rbl_anlz::sibling(dat, "2EX"), files.two_ex),
        ])?;
    if let Err(e) = journal.publish() {
        journal.rollback()?;
        return Err(e);
    }
    let written = state
        .write(|writer| {
            writer.set_complete_local_analysis(
                track_id,
                &rbl_db::write::AnalysisWrite {
                    bpm_x100,
                    key: detected_key,
                    analysis_path: relative,
                    length_sec,
                },
            )
        })
        .map_err(write_error);
    if let Err(e) = written {
        journal.reconcile(location)?;
        return Err(e);
    }
    journal.commit()?;
    editor.forget_history(track_id);
    Ok(())
}

fn ensure_analysis_unlocked(state: &AppState, editor: &crate::grid::GridEditor, track: &str) -> AppResult<()> {
    if editor.is_locked(track) || crate::grid::database_locked(&state.location()?, track)? {
        return Err(AppError::new(ErrorKind::ReadOnly, ANALYSIS_LOCKED));
    }
    Ok(())
}

/// A key-only pass never authors files or updates grid metadata.
#[allow(clippy::too_many_arguments, reason = "the analysis pass and selected key notation share this fixture-safe path")]
fn analyse_key_only(state: &AppState, library: &rbl_index::Library, row: usize, track_id: &str,
    audio: &rbl_audio::Audio, editor: &crate::grid::GridEditor, started: std::time::Instant,
    notation: crate::key_tag::KeyNotation) -> AppResult<AnalysisResultDto> {
    let key=rbl_analysis::detect_key(&audio.samples,audio.sample_rate);
    save_key_only(state,library,row,track_id,key.as_ref(),audio.samples.iter().fold(0_f32,|peak,s|peak.max(s.abs())),editor,started,notation)
}

#[allow(clippy::too_many_arguments, reason="Same key-only persistence contract as the analysis worker")]
fn save_key_only(state:&AppState,library:&rbl_index::Library,row:usize,track_id:&str,key:Option<&rbl_analysis::MusicalKey>,peak:f32,editor:&crate::grid::GridEditor,started:std::time::Instant,notation:crate::key_tag::KeyNotation)->AppResult<AnalysisResultDto> {
    let found_key=key.map(detected);
    let key = found_key.as_ref().map(|key| key.name_for(notation).to_owned());
    let _edit_guard = state.edit_gate.lock();
    ensure_analysis_unlocked(state, editor, track_id)?;
    // Match full analysis: only use keys already named by this library.
    // A sparse imported library may not contain every recognised key.
    let key = if let Some(key) = key {
        state.write(|writer| {
            writer.ensure_detected_key(&key)?;
            writer.set_field(track_id, rbl_db::write::TrackField::Key, &key)?;
            Ok(Some(key))
        }).map_err(write_error)?
    } else { None };
    Ok(AnalysisResultDto {
        analysis_artifacts: std::collections::BTreeMap::new(),
        completed_stages: Vec::new(),
        track_id: track_id.to_owned(),
        analysed: library.analysed.get(row).copied().unwrap_or(0),
        bpm_x100: library.bpm_x100.get(row).copied().unwrap_or(0),
        key: key.unwrap_or_else(|| library.keys.name(library.key.get(row).copied().unwrap_or(0)).to_owned()),
        beats: 0,
        peak,
        duration_sec: library.length_sec.get(row).copied().unwrap_or(0),
        elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        analysis_path: state.analysis_path_of(library, row, track_id),
        added_first_beat_cue: false,
        detected_key: found_key,
    })
}

/// PHRASE EDIT: CUT splits the phrase under `beat`, CLEAR takes it out.
/// The track's EXT file is rewritten in place with its other sections as
/// they were; nothing in the database changes. Resolves to whether anything
/// changed — a cut on a phrase's first beat, or no phrase under the beat,
/// is nothing.
#[tauri::command]
pub async fn edit_phrase<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    track_id: String,
    beat: u16,
    action: String,
) -> AppResult<bool> {
    let library = state.library()?;
    let share = state.share_root();
    let state = Arc::clone(&state);
    let edit = match action.as_str() {
        "cut" => rbl_anlz::PhraseEdit::Cut { beat },
        "clear" => rbl_anlz::PhraseEdit::Clear { beat },
        other => return Err(AppError::new(ErrorKind::Malformed, format!("{other:?} is not a phrase edit."))),
    };
    let reported = track_id.clone();
    let changed = blocking("edit_phrase", move || {
        if library_locked(&state) {
            return Err(AppError::new(ErrorKind::ReadOnly, "rekordbox is running. Quit it before editing phrases."));
        }
        let Some(row) = library.row_of(&track_id) else {
            return Err(AppError::new(ErrorKind::NotFound, "That track is not in the library."));
        };
        let relative = state.analysis_path_of(&library, row as usize, &track_id);
        if relative.is_empty() {
            return Err(AppError::new(ErrorKind::NotFound, "That track has no analysis."));
        }
        let ext = rbl_anlz::sibling(&rbl_anlz::resolve(&share, &relative), "EXT");
        let _edit_guard = state.edit_gate.lock();
        let _files = state.analysis_write.lock();
        let file = rbl_anlz::Anlz::read(&ext).map_err(|e| {
            AppError::new(ErrorKind::NotFound, "That track's analysis file could not be read.").with_detail(e.to_string())
        })?;
        let Some(bytes) = file.with_phrase_edit(edit) else { return Ok(false) };
        crate::durable::write(&ext, &bytes).map_err(|e| {
            AppError::new(ErrorKind::Internal, "The analysis file could not be written.").with_detail(e.to_string())
        })?;
        Ok(true)
    })
    .await?;
    if changed {
        let _ = tauri::Emitter::emit(&app, "analysis:changed", &reported);
    }
    Ok(changed)
}

/// Whether the library cannot be written right now: rekordbox holds the
/// installed library's file. A fixture is never held.
fn library_locked(state: &AppState) -> bool {
    state.location().is_ok_and(|location| location.is_real_install) && rbl_db::is_rekordbox_running()
}

/// Writes the three files beside `dat`, each through a temporary name so a
/// reader never sees a half-written one.
///
/// Only ever called from inside `analyse_track`'s `blocking` closure.
#[cfg(test)]
fn write_analysis_files(dat: &std::path::Path, files: &rbl_anlz::AnalysisFiles) -> std::io::Result<()> {
    if let Some(dir) = dat.parent() {
        // perf-ok: runs inside the command's spawn_blocking closure
        std::fs::create_dir_all(dir)?;
    }
    for (path, bytes) in [
        (dat.to_path_buf(), &files.dat),
        (rbl_anlz::sibling(dat, "EXT"), &files.ext),
        (rbl_anlz::sibling(dat, "2EX"), &files.two_ex),
    ] {
        crate::durable::write(&path, bytes)?;
    }
    Ok(())
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
mod tests {
    use super::*;

    #[test]
    fn the_files_land_beside_the_dat_with_no_temporaries_left() {
        let dir = tempfile::tempdir().unwrap();
        let dat = dir.path().join("PIONEER/USBANLZ/P001/00000001/ANLZ0000.DAT");
        let files = rbl_anlz::AnalysisFiles { dat: b"PMAI".to_vec(), ext: b"PMAI!".to_vec(), two_ex: b"PMAI!!".to_vec() };
        write_analysis_files(&dat, &files).unwrap();
        assert_eq!(std::fs::read(&dat).unwrap(), b"PMAI");
        assert_eq!(std::fs::read(rbl_anlz::sibling(&dat, "EXT")).unwrap(), b"PMAI!");
        assert_eq!(std::fs::read(rbl_anlz::sibling(&dat, "2EX")).unwrap(), b"PMAI!!");
        let names: Vec<String> = std::fs::read_dir(dat.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(names.iter().all(|n| std::path::Path::new(n).extension() != Some("tmp".as_ref())), "{names:?}");
    }

    const CLICK_WAV_RATE: u32 = 22_050;

    /// A mono 16-bit WAV of a click every `beat_secs`, loud enough for the
    /// tempo detector and long enough for a few hundred waveform columns.
    fn write_click_wav(path: &std::path::Path, seconds: u32, beat_secs: f32) {
        let rate = CLICK_WAV_RATE;
        let frames = rate * seconds;
        let mut data = Vec::with_capacity(frames as usize * 2);
        let period = (beat_secs * rate as f32) as u32;
        for i in 0..frames {
            let since = i % period.max(1);
            let sample: i16 = if since < 400 { (20_000.0 * (1.0 - since as f32 / 400.0)) as i16 } else { 0 };
            data.extend_from_slice(&sample.to_le_bytes());
        }
        let data_len = u32::try_from(data.len()).unwrap();
        let mut out = Vec::with_capacity(44 + data.len());
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16_u32.to_le_bytes());
        out.extend_from_slice(&1_u16.to_le_bytes());
        out.extend_from_slice(&1_u16.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&(rate * 2).to_le_bytes());
        out.extend_from_slice(&2_u16.to_le_bytes());
        out.extend_from_slice(&16_u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        out.extend_from_slice(&data);
        std::fs::write(path, out).unwrap();
    }

    #[test]
    fn usb_source_analyses_a_loose_audio_file_without_writing_it() {
        use crate::key_tag::KeyNotation;
        let dir = tempfile::tempdir().unwrap();
        let audio = dir.path().join("loose.wav");
        write_click_wav(&audio, 4, 0.5);
        let mut original = std::fs::read(&audio).unwrap();
        // Keep the fixture's WAV header and replace its clicks with an A-minor triad.
        for (frame, bytes) in (0_u32..).zip(original[44..].chunks_exact_mut(2)) {
            let time = f64::from(frame) / 22_050.0;
            let chord: f64 = [220.0, 261.63, 329.63].iter()
                .map(|frequency| (std::f64::consts::TAU * frequency * time).sin()).sum();
            bytes.copy_from_slice(&((chord * 5_000.0) as i16).to_le_bytes());
        }
        std::fs::write(&audio, &original).unwrap();
        let classic = usb_source(&audio, KeyNotation::Classic).unwrap();
        let source = usb_source(&audio, KeyNotation::Alphanumeric).unwrap();
        assert_eq!(classic.key, "Am");
        assert_eq!(source.key, "8A");
        assert_eq!(source.id, 0);
        assert_eq!(source.source_path, audio);
        assert_eq!(source.cues, Some(Vec::new()));
        assert_eq!(source.metadata.analysed, 105);
        assert_eq!(source.analysis.len(), 3);
        for (_, bytes) in &source.analysis {
            assert!(rbl_anlz::parse(bytes).is_ok());
        }
        assert_eq!(std::fs::read(&audio).unwrap(), original);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    /// A fixture library whose first track is a 20-second click track that
    /// has never been analysed, indexed as such.
    fn unanalysed_click_track(dir: &std::path::Path) -> (AppState, rbl_db::LibraryLocation) {
        use rbl_db::fixture::{self, track_id, Shape};
        use rbl_db::{Library as Db, OpenMode};

        let location = fixture::build(dir, Shape::default()).expect("build the fixture");
        let audio = dir.join("click.wav");
        write_click_wav(&audio, 20, 0.5);
        fixture::point_at_audio(&location, 0, audio.to_str().unwrap(), 20).unwrap();
        let db = Db::open(location.clone(), OpenMode::ReadWrite).unwrap();
        db.connection()
            .execute("UPDATE djmdContent SET Analysed = 0, AnalysisDataPath = '', ImagePath = '', ContentLink = NULL WHERE ID = ?1", [track_id(0)])
            .unwrap();
        let (library, _) = rbl_index::load(&db).unwrap();
        let state = AppState::with_backups(dir.join("backups"));
        state.set_library(library, false, None, 0, location.clone());
        crate::backups::create(&state).unwrap();
        (state, location)
    }

    fn measure_click_playback(path: &std::path::Path, trim: f32) -> (f64, f64) {
        use rbl_deck::{Deck, DeckEvent, Engine, EventSink, NullSink, Sink};
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        const BLOCK: usize = 512;
        const SETTLED_FRAME: u64 = 10_240;
        const MEASURE_FRAMES: usize = 2_048;
        let (sent, events) = std::sync::mpsc::channel();
        let on_event: EventSink = Arc::new(move |event| { let _ = sent.send(event); });
        let mut sink = None;
        let engine = Engine::with_sink(|render| {
            let opened = Arc::new(NullSink::new(CLICK_WAV_RATE, render));
            sink = Some(Arc::clone(&opened));
            Ok(opened as Arc<dyn Sink>)
        }, &on_event).unwrap();
        let sink = sink.unwrap();
        engine.mixer().channels[0].set_trim(trim);
        engine.master().set_gain(0.75);
        engine.load(Deck::A, path);
        let loaded = events.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(loaded, DeckEvent::Loaded { deck: Deck::A, .. }), "{loaded:?}");
        engine.play(Deck::A);

        // Let the mixer settle before measuring the same second click in each
        // run. Pace the warmup so the decoder can top up the ring.
        let position = || engine.snapshot().a.position_frames;
        let deadline = Instant::now() + Duration::from_secs(5);
        while position() < SETTLED_FRAME {
            assert!(Instant::now() < deadline, "deck stalled at frame {}", position());
            let remaining = usize::try_from(SETTLED_FRAME - position()).unwrap();
            sink.pull(remaining.min(BLOCK));
            std::thread::sleep(Duration::from_millis(8));
        }
        let samples = sink.pull(MEASURE_FRAMES);
        assert_eq!(position(), SETTLED_FRAME + MEASURE_FRAMES as u64, "measurement must not underrun");
        let power: f64 = samples.iter().map(|sample| f64::from(*sample).powi(2)).sum();
        let peak = samples.iter().map(|sample| f64::from(sample.abs())).fold(0.0, f64::max);
        ((power / samples.len() as f64).sqrt(), peak)
    }

    /// #485 characterization. It fails if reanalysis rewrites the stored
    /// mixer gain/peak row, the audio file, or the browser preview in a way
    /// that no longer matches the fresh analysis. It passes on dev because the
    /// native deck never applies the stored Rekordbox mixer gain, so mixed
    /// playback is independent of reanalysis by construction; it does not
    /// reproduce or rule out the reporter's track, format or playback route.
    #[test]
    fn reanalysis_replaces_preview_but_keeps_mixer_row_audio_and_mixed_level() {
        let dir = tempfile::tempdir().unwrap();
        let (state, location) = unanalysed_click_track(dir.path());
        let editor = crate::grid::GridEditor::at(&dir.path().join("editor"));
        let track = rbl_db::fixture::track_id(0);
        let share = &location.share_root;
        let settings = AnalysisSettings { key: false, ..AnalysisSettings::default() };
        let analyse = |library: &rbl_index::Library| {
            analyse_and_save(&state, library, share, &track, rbl_analysis::AnalysisPreset::Rbxport,
                &settings, &editor, None).unwrap()
        };

        let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadWrite).unwrap();
        let mixer_schema = include_str!("../../crates/rbl-db/src/master_schema.sql").lines()
            .find(|line| line.starts_with("CREATE TABLE `djmdMixerParam`")).unwrap();
        db.connection().execute_batch(mixer_schema).unwrap();
        let (gain_high, gain_low) = rbl_db::write::auto_gain::encode_auto_gain(-6.0).unwrap();
        db.connection().execute(
            "INSERT INTO djmdMixerParam (ID, ContentID, GainHigh, GainLow, PeakHigh, PeakLow, created_at, updated_at)
             VALUES ('mixer', ?1, ?2, ?3, 16256, 0, 'fixture', 'fixture')",
            rusqlite::params![track, gain_high, gain_low],
        ).unwrap();
        let assert_original_mixer = || {
            let mut stmt = db.connection().prepare(
                "SELECT m.ID, m.GainHigh, m.GainLow, m.PeakHigh, m.PeakLow FROM djmdMixerParam m
                 JOIN djmdContent c ON c.ID = m.ContentID WHERE m.ContentID = ?1
                 AND m.rb_local_deleted = 0 AND c.rb_local_deleted = 0 ORDER BY m.ID",
            ).unwrap();
            let rows = stmt.query_map([&track], |row| {
                let id = row.get::<_, String>(0)?;
                let levels = [row.get::<_, u16>(1)?, row.get(2)?, row.get(3)?, row.get(4)?];
                Ok((id, levels))
            }).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap();
            assert_eq!(rows, [("mixer".to_owned(), [gain_high, gain_low, 16256, 0])],
                "the original mixer row must be the only live one, with its gain and peak intact");
        };
        let initial = analyse(&state.library().unwrap());
        let (library, _) = rbl_index::load(&db).unwrap();
        state.set_library(library, false, None, 0, location.clone());
        let library = state.library().unwrap();
        let audio = std::path::Path::new(library.audio_path_of(&track).unwrap());
        let media = std::fs::read(audio).unwrap();
        assert_original_mixer();

        // Model a taller pre-existing Three Band preview by changing PWV6
        // alone. The baseline is a generated fixture with a seeded preview.
        let dat = rbl_anlz::resolve(share, &initial.analysis_path);
        let overview = rbl_anlz::sibling(&dat, "2EX");
        let browser_wave = || crate::commands::waveform_bytes(&state, &library, share, &track, "bands", None, None).unwrap();
        let original_wave = browser_wave();
        let mut existing = rbl_anlz::Anlz::read(&overview).unwrap();
        let columns = &mut existing.sections.iter_mut()
            .find(|section| section.tag == rbl_core::FourCc::new(b"PWV6")).unwrap().payload;
        for value in columns {
            *value = value.saturating_mul(2).min(127);
        }
        std::fs::write(&overview, existing.to_bytes()).unwrap();
        let before_wave = browser_wave();
        let before = measure_click_playback(audio, 0.5);

        let result = analyse(&library);
        let after_wave = browser_wave();
        let after = measure_click_playback(audio, 0.5);
        let trim_control = measure_click_playback(audio, 1.0);

        assert_eq!(result.analysis_path, initial.analysis_path);
        assert_original_mixer();
        assert_eq!(std::fs::read(audio).unwrap(), media);
        assert_eq!(before_wave.len(), after_wave.len());
        assert_eq!(after_wave, original_wave, "analysis replaced the seeded preview");
        assert!(after_wave.iter().any(|&sample| sample != 0));
        assert!(before_wave.iter().zip(&after_wave).all(|(before, after)| before >= after));
        assert_ne!(before_wave, after_wave, "the browser receives lower bands after reanalysis");
        for (metric, (before, after, control)) in [
            ("RMS", (before.0, after.0, trim_control.0)),
            ("peak", (before.1, after.1, trim_control.1)),
        ] {
            eprintln!("{metric}: before={before:.8}, after={after:.8}, unity trim={control:.8}");
            assert!(before > 0.001 && (after / before - 1.0).abs() < 1e-4, "{metric} changed after reanalysis");
            assert!((control / before - 2.0).abs() < 0.02, "{metric} did not respond to doubled trim");
        }
    }

    /// The index is re-read only once an analysis run is over. Until then a
    /// deck holding a track the run has analysed still reads its waveform.
    #[test]
    fn a_track_analysed_since_the_index_was_read_is_drawn_before_the_reload() {
        let dir = tempfile::tempdir().unwrap();
        let (state, location) = unanalysed_click_track(dir.path());
        let share = location.share_root.clone();
        let library = state.library().unwrap();
        let editor = crate::grid::GridEditor::at(&dir.path().join("editor"));
        let track = rbl_db::fixture::track_id(0);
        let read = |library: &rbl_index::Library| crate::commands::waveform_bytes(&state, library, &share, &track, "bandsDetail", None, None).unwrap();
        assert!(read(&library).is_empty(), "unanalysed, the deck has nothing to draw");

        let result = analyse_and_save(&state, &library, &share, &track, rbl_analysis::AnalysisPreset::Rbxport,
            &AnalysisSettings::default(), &editor, None).expect("analysed");
        let dat = rbl_anlz::resolve(&share, &result.analysis_path);
        let written = rbl_anlz::Anlz::read(&rbl_anlz::sibling(&dat, "2EX")).unwrap().waveform(b"PWV7").unwrap().1.to_vec();
        assert_eq!(library.analysis_path.get(library.row_of(&track).unwrap() as usize), "", "the index has not been re-read");
        assert_eq!(read(&library), written, "but the deck reads the new waveform");
        assert!(crate::grid::state_with(&editor, &library, &share, &track, state.registered_analysis(&track).as_deref()).is_ok(),
            "and the grid panel the new grid");

        let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
        let (reloaded, _) = rbl_index::load(&db).unwrap();
        state.set_library(reloaded, false, None, 0, location);
        assert_eq!(state.registered_analysis(&track), None, "the reloaded index has it, so the note is dropped");
        assert_eq!(read(&state.library().unwrap()), written);
    }

    /// A deck that loads an unanalysed track watches its waveform fill in:
    /// every snapshot spans the whole track, and once the analysis is over
    /// the deck is served the files' rekordbox waveform in its place.
    #[test]
    fn a_watched_analysis_draws_the_whole_track_as_it_decodes() {
        let dir = tempfile::tempdir().unwrap();
        let (state, location) = unanalysed_click_track(dir.path());
        let share = location.share_root.clone();
        let library = state.library().unwrap();
        let editor = crate::grid::GridEditor::at(&dir.path().join("editor"));
        let track = rbl_db::fixture::track_id(0);

        let snapshots = std::sync::Mutex::new(Vec::new());
        let publish = |waveform: rbl_analysis::waveform::Waveform| snapshots.lock().unwrap().push(waveform);
        let drawing = Drawing { publish: &publish, length_secs: Some(20.0) };
        let result = analyse_and_save(&state, &library, &share, &track, rbl_analysis::AnalysisPreset::Rbxport,
            &AnalysisSettings::default(), &editor, Some(&drawing)).expect("analysed");

        let snapshots = snapshots.into_inner().unwrap();
        assert!(!snapshots.is_empty(), "the deck is shown the waveform before the analysis is over");
        // Twenty seconds at 150 columns a second, from the first snapshot on.
        assert!(snapshots.iter().all(|w| w.columns.len() == 3_000), "each snapshot spans the whole track");
        let last = snapshots.last().unwrap();
        let dat = rbl_anlz::resolve(&share, &result.analysis_path);
        let two = rbl_anlz::Anlz::read(&rbl_anlz::sibling(&dat, "2EX")).unwrap();
        let written = two.waveform(b"PWV7").unwrap().1;
        let preview = crate::commands::drawing_bytes(last, "bandsDetail", None, None);
        assert_eq!(preview.len(), written.len(), "the last snapshot spans what the files hold");
        assert!(two.section(b"PWVC").is_some(), "the files hold rekordbox's own waveform");
        // The preview is drawn from the columns; once the drawing is over the
        // deck reads the files, so it switches to rekordbox's own waveform.
        assert_eq!(crate::commands::waveform_bytes(&state, &library, &share, &track, "bandsDetail", None, None).unwrap(), written,
            "once the analysis is over the deck is served the files' waveform");
        assert_ne!(preview, written, "which is not the preview's");
        assert_eq!(crate::commands::drawing_bytes(last, "bands", None, None).len(), 3_600, "and a whole overview");
    }

    #[test]
    fn analysing_a_fixture_track_writes_its_files_and_registers_them() {
        use rbl_db::fixture::{self, track_id, Shape};
        use rbl_db::{Library as Db, OpenMode};

        let dir = tempfile::tempdir().unwrap();
        let location = fixture::build(dir.path(), Shape::default()).expect("build the fixture");
        let audio = dir.path().join("click.wav");
        write_click_wav(&audio, 20, 0.5);
        // Keep the click onsets and add an A-minor chord for key detection.
        let mut wav = std::fs::read(&audio).unwrap();
        for (frame, sample) in (0_u32..).zip(wav[44..].chunks_exact_mut(2)) {
            let time = f64::from(frame) / 22_050.0;
            let chord: f64 = [220.0, 261.63, 329.63].iter()
                .map(|frequency| (std::f64::consts::TAU * frequency * time).sin()).sum();
            let click = i16::from_le_bytes([sample[0], sample[1]]);
            sample.copy_from_slice(&(click + (chord * 3_200.0) as i16).to_le_bytes());
        }
        std::fs::write(&audio, wav).unwrap();
        fixture::point_at_audio(&location, 0, audio.to_str().unwrap(), 20).unwrap();
        {
            let db = Db::open(location.clone(), OpenMode::ReadWrite).unwrap();
            db.connection()
                .execute("UPDATE djmdContent SET Analysed = 0, AnalysisDataPath = '', ImagePath = '', ContentLink = NULL WHERE ID = ?1", [track_id(0)])
                .unwrap();
        }

        let db = Db::open(location.clone(), OpenMode::ReadOnly).unwrap();
        let (library, _) = rbl_index::load(&db).unwrap();
        let state = AppState::with_backups(dir.path().join("backups"));
        let share = location.share_root.clone();
        state.set_library(library, false, None, 0, location.clone());
        crate::backups::create(&state).unwrap();
        let library = state.library().unwrap();

        let editor = crate::grid::GridEditor::at(&dir.path().join("editor"));
        let settings = AnalysisSettings::default();
        let opens = state.writer_opens();
        let result = analyse_and_save(&state, &library, &share, &track_id(0), rbl_analysis::AnalysisPreset::Rbxport, &settings, &editor, None).expect("analysed");
        assert!(result.detected_key.is_some(), "the first pass exercised key registration");
        assert_eq!(state.writer_opens() - opens, 2, "one preparation writer and one journal registration writer");
        assert_eq!(result.track_id, track_id(0));
        assert_eq!(result.analysed, 105);
        assert_eq!(
            result.analysis_path,
            "/PIONEER/USBANLZ/fix/ture-content-00000000-0000-4000-8000-000000000000/ANLZ0000.DAT",
            "new desktop analyses use the row UUID just as rekordbox does"
        );
        assert!(result.bpm_x100 > 0, "a click track has a tempo");
        assert_eq!(result.duration_sec, 20);

        // The three files, parseable, with the grid and every waveform.
        let dat_path = rbl_anlz::resolve(&share, &result.analysis_path);
        let dat = rbl_anlz::Anlz::read(&dat_path).expect("the DAT is there");
        // `PPTH` and the section layout are rekordbox's own share-tree shape
        // (issue #323): `?/<file name>`, not the full path.
        assert_eq!(dat.path().unwrap(), "?/click.wav");
        let tags = |file: &rbl_anlz::Anlz| file.sections.iter().map(|s| s.tag.to_string()).collect::<Vec<_>>();
        assert_eq!(tags(&dat), ["PPTH", "PVBR", "PQTZ", "PWAV", "PWV2", "PCOB", "PCOB"]);
        assert_eq!(dat.beat_grid().unwrap().len() as u32, result.beats);
        assert_eq!(dat.waveform(b"PWAV").unwrap().1.len(), 400);
        let ext = rbl_anlz::Anlz::read(&rbl_anlz::sibling(&dat_path, "EXT")).expect("the EXT is there");
        assert_eq!(ext.waveform(b"PWV5").unwrap().0, 2);
        assert_eq!(tags(&ext), ["PPTH", "PWV3", "PCOB", "PCOB", "PCO2", "PCO2", "PWV5", "PWV4"]);
        let two = rbl_anlz::Anlz::read(&rbl_anlz::sibling(&dat_path, "2EX")).expect("the 2EX is there");
        // `PWVC` after `PWV6`, as rekordbox writes its own: the gain they were drawn at.
        assert_eq!(tags(&two), ["PPTH", "PWV7", "PWV6", "PWVC"]);
        assert_eq!(ext.path().unwrap(), "?/click.wav");
        assert_eq!(two.path().unwrap(), "?/click.wav");
        assert_eq!(two.waveform(b"PWV6").unwrap().1.len(), 3600);

        // And the row says so.
        let (bpm, path, analysed, length, updated): (i64, String, i64, i64, String) = db
            .connection()
            .query_row(
                "SELECT BPM, AnalysisDataPath, Analysed, Length, AnalysisUpdated FROM djmdContent WHERE ID = ?1",
                [track_id(0)],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
        assert_eq!(bpm, i64::from(result.bpm_x100));
        assert_eq!(path, result.analysis_path);
        assert_eq!(analysed, rbl_db::write::ANALYSED_BY_THIS_APP);
        assert_eq!(length, 20);
        assert_eq!(updated, "1");
        let stored_key: String = db.connection().query_row(
            "SELECT k.ScaleName FROM djmdContent c JOIN djmdKey k ON k.ID = c.KeyID WHERE c.ID = ?1",
            [track_id(0)], |r| r.get(0),
        ).unwrap();
        assert_eq!(stored_key, result.key);
        let link: i64 = db.connection().query_row("SELECT ContentLink FROM djmdContent WHERE ID = ?1", [track_id(0)], |r| r.get(0)).unwrap();
        assert_eq!(link, 0x002c_0600, "rekordbox needs the track registration to display its preview");

        // Older analysis can have cues but lack current waveform registration.
        // Reanalysis replaces an incomplete 2EX and preserves unrelated row flags.
        let update_db = Db::open(location.clone(), OpenMode::ReadWrite).unwrap();
        update_db.connection().execute(
            "UPDATE djmdContent SET Analysed = ?1, ContentLink = ?2 WHERE ID = ?3",
            (0x59, 0x0020_1602, track_id(0)),
        ).unwrap();
        let two_path = rbl_anlz::sibling(&dat_path, "2EX");
        let mut old_two = two;
        old_two.sections.retain(|section| section.tag != rbl_core::FourCc::new(b"PWV6"));
        std::fs::write(&two_path, old_two.to_bytes()).unwrap();

        let again = analyse_and_save(&state, &library, &share, &track_id(0), rbl_analysis::AnalysisPreset::Rbxport, &settings, &editor, None).expect("analysed again");
        assert_eq!(again.analysis_path, result.analysis_path);
        let rewritten_two = rbl_anlz::Anlz::read(&two_path).unwrap();
        assert_eq!(tags(&rewritten_two), ["PPTH", "PWV7", "PWV6", "PWVC"]);
        assert_eq!(rewritten_two.waveform(b"PWV6").unwrap().1.len(), 3600);
        let flags: (i64, i64) = db.connection().query_row(
            "SELECT Analysed, ContentLink FROM djmdContent WHERE ID = ?1",
            [track_id(0)],
            |r| Ok((r.get(0)?, r.get(1)?)),
        ).unwrap();
        assert_eq!(flags, (0x79, 0x002c_1602));
        let exports = rbl_db::export_info::track_extras(db.connection(), &[track_id(0)]).unwrap();
        let metadata = &exports[&track_id(0)].metadata;
        assert_eq!(metadata.analysed, 0x79);
        assert_eq!(metadata.content_link, 0x000c_1700);
        let names: Vec<String> = std::fs::read_dir(dat_path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names.len(), 3, "{names:?}");

        // A key-only pass preserves every analysis file and all grid metadata.
        let (fresh, _) = rbl_index::load(&db).unwrap();
        let saved_files: Vec<_> = [dat_path.clone(), rbl_anlz::sibling(&dat_path, "EXT"), rbl_anlz::sibling(&dat_path, "2EX")]
            .into_iter().map(|path| { let bytes = std::fs::read(&path).unwrap(); (path, bytes) }).collect();
        let metadata = || db.connection().query_row(
            "SELECT BPM, AnalysisDataPath, Analysed, Length, AnalysisUpdated, ContentLink FROM djmdContent WHERE ID = ?1", [track_id(0)],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?, r.get::<_, String>(4)?, r.get::<_, i64>(5)?)),
        ).unwrap();
        let before = metadata();
        let key_only = AnalysisSettings { bpm_grid: false, ..settings.clone() };
        let result = analyse_and_save(&state, &fresh, &share, &track_id(0), rbl_analysis::AnalysisPreset::Rbxport, &key_only, &editor, None).unwrap();
        assert_eq!(metadata(), before);
        assert_eq!(result.bpm_x100, again.bpm_x100);
        for (path, bytes) in &saved_files { assert_eq!(std::fs::read(path).unwrap(), *bytes); }

        // Unchecking KEY must leave its database reference untouched.
        let key_before: Option<String> = db.connection().query_row("SELECT KeyID FROM djmdContent WHERE ID = ?1", [track_id(0)], |r| r.get(0)).unwrap();
        let grid_only = AnalysisSettings { key: false, ..settings.clone() };
        analyse_and_save(&state, &fresh, &share, &track_id(0), rbl_analysis::AnalysisPreset::Rbxport, &grid_only, &editor, None).unwrap();
        let key_after: Option<String> = db.connection().query_row("SELECT KeyID FROM djmdContent WHERE ID = ?1", [track_id(0)], |r| r.get(0)).unwrap();
        assert_eq!(key_after, key_before);

        // No cue unless asked for: the passes above left the track's cues alone.
        let cues = |library: &rbl_index::Library| library.cues_of(library.row_of(&track_id(0)).unwrap());
        assert!(cues(&fresh).iter().all(|cue| !cue.is_memory()));

        // Asked for, a memory cue lands on the grid's first beat, once: a
        // second pass finds it there and adds nothing.
        let first_beat = rbl_anlz::Anlz::read(&dat_path).unwrap().beat_grid().unwrap()[0].time_ms;
        let with_cue = AnalysisSettings { first_beat_cue: true, ..settings.clone() };
        let result = analyse_and_save(&state, &fresh, &share, &track_id(0), rbl_analysis::AnalysisPreset::Rbxport, &with_cue, &editor, None).unwrap();
        assert!(result.added_first_beat_cue);
        let memory: Vec<u32> = cues(&fresh).iter().filter(|cue| cue.is_memory()).map(|cue| cue.position_ms).collect();
        assert_eq!(memory, [first_beat], "the index follows without a reload");
        let again = analyse_and_save(&state, &fresh, &share, &track_id(0), rbl_analysis::AnalysisPreset::Rbxport, &with_cue, &editor, None).unwrap();
        assert!(!again.added_first_beat_cue);
        let stored: i64 = db.connection().query_row(
            "SELECT COUNT(*) FROM djmdCue WHERE ContentID = ?1 AND Kind = 0 AND rb_local_deleted = 0", [track_id(0)], |r| r.get(0),
        ).unwrap();
        assert_eq!(stored, 1);
        // Key-only has no grid to place it on.
        let key_with_cue = AnalysisSettings { bpm_grid: false, first_beat_cue: true, ..settings.clone() };
        assert!(!analyse_and_save(&state, &fresh, &share, &track_id(0), rbl_analysis::AnalysisPreset::Rbxport, &key_with_cue, &editor, None).unwrap().added_first_beat_cue);

        // A refused cue write says the analysis was saved and only the cue
        // is missing, keeps the cause for the log, and adds nothing.
        let marker = dir.path().join("backups").join(rbl_backup::journal::NAME);
        std::fs::write(&marker, b"{}").unwrap();
        let refused = add_first_beat_cue(&state, &fresh, &track_id(0), first_beat + 1_000).unwrap_err();
        std::fs::remove_file(&marker).unwrap();
        assert_eq!(refused.kind, ErrorKind::ReadOnly);
        assert_eq!(refused.message, "The analysis was saved, but the first-beat memory cue could not be added.");
        assert!(refused.detail.as_deref().is_some_and(|detail| detail.contains("library restore is unfinished")), "{:?}", refused.detail);
        let memory: Vec<u32> = cues(&fresh).iter().filter(|cue| cue.is_memory()).map(|cue| cue.position_ms).collect();
        assert_eq!(memory, [first_beat], "the index is unchanged");
        let stored: i64 = db.connection().query_row(
            "SELECT COUNT(*) FROM djmdCue WHERE ContentID = ?1 AND Kind = 0 AND rb_local_deleted = 0", [track_id(0)], |r| r.get(0),
        ).unwrap();
        assert_eq!(stored, 1, "the database is unchanged");

        // Locks refuse both kinds of analysis before any files are rewritten.
        editor.set_locked(&track_id(0), true).unwrap();
        assert!(analyse_and_save(&state, &fresh, &share, &track_id(0), rbl_analysis::AnalysisPreset::Rbxport, &settings, &editor, None).is_err());
        assert!(analyse_and_save(&state, &fresh, &share, &track_id(0), rbl_analysis::AnalysisPreset::Rbxport, &key_only, &editor, None).is_err());
    }

    /// #156: a file longer than what is held for the tempo still gets a
    /// waveform and a grid to its end, the same waveform it gets when it
    /// is held whole.
    #[test]
    fn a_file_longer_than_the_held_head_is_drawn_and_gridded_to_its_end() {
        let dir = tempfile::tempdir().unwrap();
        let audio = dir.path().join("long.wav");
        write_click_wav(&audio, 24, 0.5);
        let options = AnalysisSettings::default().options(rbl_analysis::AnalysisPreset::Rbxport).unwrap();

        let (whole, whole_waves, whole_secs) = analyse_file(&audio, &options, 60.0, None).unwrap();
        let (headed, headed_waves, headed_secs) = analyse_file(&audio, &options, 8.0, None).unwrap();
        assert!((whole_secs - 24.0).abs() < 0.01 && (headed_secs - 24.0).abs() < 0.01, "{whole_secs} {headed_secs}");
        // rekordbox's own waveforms are drawn from every frame either way.
        assert_eq!(headed_waves, whole_waves);
        assert_eq!(headed_waves.pwv7.len(), 24 * 150 * 3);

        // Every 1/150 s column of all 24 seconds, identical to the whole decode's.
        assert_eq!(headed.waveform.columns.len(), 24 * 150);
        assert_eq!(headed.waveform.columns, whole.waveform.columns);
        let loud_after_head = headed.waveform.columns[20 * 150..].iter().filter(|c| c.peak > 100).count();
        assert!(loud_after_head >= 8, "the clicks past the head are drawn: {loud_after_head}");
        // The overview spans the whole file too: its last buckets have clicks.
        assert!(headed.waveform.overview[1_100..].iter().any(|b| b.iter().any(|&v| v > 0)));
        let off: usize = headed.waveform.overview.iter().flatten().zip(whole.waveform.overview.iter().flatten())
            .map(|(&a, &b)| usize::from(a.abs_diff(b))).sum();
        assert!(off <= 3 * 1_200 / 20, "{off}");

        // The grid reaches the end, on the clicks, at the same tempo.
        let last = headed.tempo.beats.last().unwrap().time_ms;
        assert!(last > 23_000, "the grid stops at {last} ms");
        // Beat for beat where the whole decode's grid has them; a beat that
        // lands on the file's last millisecond may be in only one of the two.
        assert!(headed.tempo.beats.len().abs_diff(whole.tempo.beats.len()) <= 1);
        for (a, b) in headed.tempo.beats.iter().zip(&whole.tempo.beats) {
            assert!(a.time_ms.abs_diff(b.time_ms) <= 20, "{} vs {}", a.time_ms, b.time_ms);
        }
        assert!(headed.tempo.beats.windows(2).all(|p| p[1].beat_number == p[0].beat_number % 4 + 1));
        assert!((headed.peak - whole.peak).abs() < f32::EPSILON);
    }

    #[test]
    fn a_memory_cue_near_the_first_beat_counts_and_hot_cues_do_not() {
        let cue = |kind: u8, position_ms: u32, out_ms: u32| rbl_index::Cue { id: 1, position_ms, out_ms, kind, colour: 0, memory_colour: None };
        assert!(needs_first_beat_cue(&[], 120));
        assert!(!needs_first_beat_cue(&[cue(0, 120, 0)], 120));
        assert!(!needs_first_beat_cue(&[cue(0, 125, 0)], 120), "within the tolerance");
        assert!(!needs_first_beat_cue(&[cue(0, 120, 4_000)], 120), "a memory loop marks the beat too");
        assert!(needs_first_beat_cue(&[cue(0, 126, 0)], 120));
        assert!(needs_first_beat_cue(&[cue(1, 120, 0)], 120), "a hot cue is not a memory cue");
    }

    #[test]
    fn analysis_choices_validate_and_reach_the_tempo_options() {
        let preset = rbl_analysis::AnalysisPreset::Rbxport;
        let defaults = AnalysisSettings::default();
        let chosen = AnalysisSettings { high_precision: false, min_bpm: 98.0, max_bpm: 195.0, ..defaults.clone() };
        let options = chosen.options(preset).unwrap();
        assert_eq!(options.tempo.placement, rbl_analysis::tempo::Placement::Envelope);
        assert!((options.tempo.min_bpm - 98.0).abs() < f64::EPSILON);
        assert!((options.tempo.max_bpm - 195.0).abs() < f64::EPSILON);
        assert!(AnalysisSettings { bpm_grid: false, key: false, ..defaults.clone() }.options(preset).is_err());
        for (min_bpm, max_bpm) in [(180.0, 70.0), (70.0, 70.0), (0.0, 180.0), (70.0, 301.0), (f64::NAN, 180.0)] {
            assert!(AnalysisSettings { min_bpm, max_bpm, ..defaults.clone() }.options(preset).is_err());
        }
    }
}
