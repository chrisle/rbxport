//! Explicit path mappings (issue #1057): where each stored library root
//! lives on this computer.
//!
//! The rules are kept in a small file beside the backup state, on this
//! machine only, and handed to `rbl_db::path_map`, the one place a stored
//! `FolderPath` becomes a local path. Every reader of an audio path (playback,
//! waveform and preview, analysis, reveal, export and copy, the missing-file
//! checks) reads the index's `folder_path`, which `rbl_index::load` resolves
//! through `rbl_db::TrackPaths`; so a rule reaches all of them at once, and
//! none can disagree. Saving rules reloads the library.
//!
//! Nothing here writes the library unless [`write_mapped_paths`] is asked to,
//! with a confirmation, and then only through the editor's own gates: Library
//! Protection, rekordbox running, the writer's transaction and the edit
//! history (Undo).

use std::path::Path;
use std::sync::{Arc, Mutex};

use serde::Serialize;
use tauri::State;

use rbl_db::path_map::{self, Overlap, PathRule, PathRules, Preview, RootCandidate};
use rbl_db::write::mapped_paths::{MappedChange, MappedPlan, SkipReason};
use rbl_db::{StoredPath, TrackPaths};

use crate::commands::{blocking, recorded_edit_with, write_error, Touched};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::state::{AppState, LibraryEdit};

/// The saved rules, beside the backup state.
pub(crate) const FILE: &str = "path-mappings.json";
/// The file's own format version.
const VERSION: u64 = 1;
/// The history's name for a permanent write: Undo Write Mapped Paths.
pub(crate) const WRITE_LABEL: &str = "Write Mapped Paths";
/// Example translations a preview carries.
const SAMPLES: usize = 8;
/// Example before/after pairs a write plan carries.
const PLAN_SAMPLES: usize = 8;

/// Why the saved file was not used, until the next successful save.
static WARNING: Mutex<Option<String>> = Mutex::new(None);

fn warning() -> Option<String> {
    WARNING.lock().ok().and_then(|w| w.clone())
}

fn set_warning(text: Option<String>) {
    if let Ok(mut w) = WARNING.lock() {
        *w = text;
    }
}

#[derive(Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PathMappingsDto {
    pub rules: Vec<PathRule>,
    pub overlaps: Vec<Overlap>,
    pub warning: Option<String>,
}

fn state_dto(rules: &PathRules) -> PathMappingsDto {
    PathMappingsDto { rules: rules.rules().to_vec(), overlaps: rules.overlaps(), warning: warning() }
}

// ----------------------------------------------------------- persistence

/// What the file holds, whichever version wrote it:
/// - `{"version": 1, "rules": [{"source", "target"}]}`, today's;
/// - a bare `[{"source", "target"}]` list, the first draft's;
/// - `{"E:/": "/mnt/data/"}`, the shape proposed in the issue.
pub(crate) fn parse(text: &str) -> Result<Vec<PathRule>, String> {
    let value: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let list = |items: &serde_json::Value| -> Result<Vec<PathRule>, String> {
        serde_json::from_value(items.clone()).map_err(|e| e.to_string())
    };
    match &value {
        serde_json::Value::Array(_) => list(&value),
        serde_json::Value::Object(map) if map.contains_key("rules") || map.contains_key("version") => {
            if map.get("version").and_then(serde_json::Value::as_u64).is_some_and(|v| v > VERSION) {
                return Err("it was saved by a newer version of RBXport".to_owned());
            }
            map.get("rules").map_or_else(|| Ok(Vec::new()), list)
        }
        serde_json::Value::Object(map) => map
            .iter()
            .map(|(source, target)| {
                target
                    .as_str()
                    .map(|target| PathRule { source: source.clone(), target: target.to_owned() })
                    .ok_or_else(|| format!("{source:?} does not map to a folder"))
            })
            .collect(),
        _ => Err("it is not a list of mappings".to_owned()),
    }
}

/// The saved rules, or none and why not: a missing file is simply no rules.
pub(crate) fn load(dir: &Path) -> (PathRules, Option<String>) {
    let file = dir.join(FILE);
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (PathRules::default(), None),
        Err(e) => return (PathRules::default(), Some(format!("The saved path mappings could not be read ({e}); none are applied."))),
    };
    let ignored = |why: String| (PathRules::default(), Some(format!("The saved path mappings were ignored: {why}.")));
    match parse(&text).and_then(|rules| PathRules::new(&rules).map_err(|e| e.to_string())) {
        Ok(rules) => (rules, None),
        Err(why) => ignored(why),
    }
}

/// Makes the saved rules the ones every resolver applies. Called before the
/// library is read at start; harmless to call again.
pub(crate) fn activate_saved(dir: &Path) {
    let (rules, problem) = load(dir);
    if let Some(problem) = &problem {
        tracing::warn!("{problem}");
    }
    set_warning(problem);
    path_map::set_active(rules);
}

fn store(dir: &Path, rules: &PathRules) -> std::io::Result<()> {
    let body = serde_json::json!({ "version": VERSION, "rules": rules.rules() });
    let bytes = serde_json::to_vec_pretty(&body).map_err(std::io::Error::other)?;
    crate::durable::create_dir_all(dir)?;
    crate::durable::write(&dir.join(FILE), &bytes)
}

/// The rules for a list from the window, or why they are refused.
pub(crate) fn validate(rules: &[PathRule]) -> AppResult<PathRules> {
    PathRules::new(rules).map_err(|e| AppError::new(ErrorKind::Malformed, format!("Those path mappings cannot be used: {e}.")))
}

// -------------------------------------------------------------- analysis

type Rows = Vec<(String, StoredPath)>;

fn exists(path: &str) -> bool {
    // perf-ok: one `stat` per track, as the browser's missing check does;
    // whole-library scans run under `blocking`.
    !path.is_empty() && Path::new(path).exists()
}

/// Cloud-library tracks keep the cloud's path, not a drive's.
fn is_cloud(stored: &StoredPath) -> bool {
    stored.content_link & rbl_db::track_path::CLOUD_SHARED != 0
        || stored.service_id != 0
        || stored.folder_path.get(..10).is_some_and(|p| p.eq_ignore_ascii_case("/contents_"))
}

/// The highest useful stored roots with no file at their resolved path, or
/// with `parent`, that root's child folders.
///
/// `resolver` is the one the library reads with now (rules included), so a
/// root a rule already fixes is not offered again.
pub(crate) fn discover(resolver: &TrackPaths, rows: &Rows, parent: Option<&str>, found: &dyn Fn(&str) -> bool) -> Vec<RootCandidate> {
    let tracks: Vec<(&str, bool)> = rows
        .iter()
        .filter(|(_, stored)| !is_cloud(stored) && !stored.folder_path.is_empty())
        .map(|(_, stored)| (stored.folder_path.as_str(), found(&resolver.resolve(stored))))
        .collect();
    match parent {
        Some(root) => path_map::child_roots(root, tracks),
        None => path_map::discover_roots(tracks),
    }
}

/// What `draft` would do to the library, counted before it is saved.
pub(crate) fn preview(base: &TrackPaths, rows: &Rows, draft: &PathRules, found: &dyn Fn(&str) -> bool) -> Preview {
    let automatic = base.without_rules();
    let with_rules = automatic.clone().with_rules(Arc::new(draft.clone()));
    let resolved: Vec<(&str, String, String)> = rows
        .iter()
        .map(|(_, stored)| (stored.folder_path.as_str(), automatic.resolve(stored), with_rules.resolve(stored)))
        .collect();
    path_map::preview(draft, resolved.iter().map(|(s, a, e)| (*s, a.as_str(), e.as_str())), found, SAMPLES)
}

fn skip_counts(plan: &MappedPlan) -> SkipCountsDto {
    let mut counts = SkipCountsDto::default();
    for skip in &plan.skipped {
        match skip.reason {
            SkipReason::NoFile => counts.no_file += 1,
            SkipReason::CloudShared => counts.cloud_shared += 1,
            SkipReason::Unstorable => counts.unstorable += 1,
            SkipReason::Changed => {}
        }
    }
    counts
}

// -------------------------------------------------------------- commands

#[derive(Debug, Serialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SkipCountsDto {
    pub no_file: u32,
    pub cloud_shared: u32,
    pub unstorable: u32,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PathMappingPreviewDto {
    #[serde(flatten)]
    pub counts: Preview,
    pub overlaps: Vec<Overlap>,
}

#[derive(Debug, Serialize)]
pub struct MappedPathChangeDto {
    pub id: String,
    pub before: String,
    pub after: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MappedPathWritePlanDto {
    pub tracks: u32,
    pub samples: Vec<MappedPathChangeDto>,
    pub skipped: SkipCountsDto,
}

#[derive(Debug, Serialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SkippedByDto {
    pub no_file: u32,
    pub cloud_shared: u32,
    pub unstorable: u32,
    pub changed: u32,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MappedPathWriteReportDto {
    pub written: u32,
    pub skipped: u32,
    pub skipped_by: SkippedByDto,
    pub backup: Option<String>,
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// The saved rules and anything wrong with the file.
#[tauri::command]
pub async fn get_path_mappings() -> AppResult<PathMappingsDto> {
    Ok(state_dto(&path_map::active()))
}

/// The stored roots whose files are not found, highest useful first; or the
/// child folders of `parent` for a narrower override.
#[tauri::command]
pub async fn discover_path_roots(state: State<'_, Arc<AppState>>, parent: Option<String>) -> AppResult<Vec<RootCandidate>> {
    let state = Arc::clone(&state);
    blocking("discover_path_roots", move || {
        let (resolver, rows) = state.read_db(|db| Ok((db.track_paths(), db.stored_paths()?))).map_err(write_error)?;
        Ok(discover(&resolver, &rows, parent.as_deref(), &exists))
    })
    .await
}

/// What `rules` would do, counted and sampled, without saving or writing.
#[tauri::command]
pub async fn preview_path_mappings(state: State<'_, Arc<AppState>>, rules: Vec<PathRule>) -> AppResult<PathMappingPreviewDto> {
    let draft = validate(&rules)?;
    let state = Arc::clone(&state);
    blocking("preview_path_mappings", move || {
        let (base, rows) = state.read_db(|db| Ok((db.track_paths(), db.stored_paths()?))).map_err(write_error)?;
        let counts = preview(&base, &rows, &draft, &exists);
        Ok(PathMappingPreviewDto { counts, overlaps: draft.overlaps() })
    })
    .await
}

/// Saves `rules` on this computer and applies them: the library is read
/// again through them. The stored library paths are not touched.
#[tauri::command]
pub async fn save_path_mappings<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    rules: Vec<PathRule>,
) -> AppResult<PathMappingsDto> {
    let next = validate(&rules)?;
    let dir = state.backup_dir().to_path_buf();
    {
        let next = next.clone();
        blocking("save_path_mappings", move || {
            store(&dir, &next).map_err(|e| AppError::new(ErrorKind::Internal, format!("The path mappings could not be saved: {e}")))
        })
        .await?;
    }
    set_warning(None);
    path_map::set_active(next.clone());
    if state.library().is_ok() {
        if let Err(error) = crate::commands::reload(app, Arc::clone(&state)).await {
            // The file and the running rules agree; only the view of the
            // library is stale. Say so rather than undo a saved choice.
            tracing::warn!(error = %error.message, "the library was not re-read after saving path mappings");
            return Err(AppError::new(
                error.kind,
                format!("The path mappings were saved, but the library could not be re-read: {}", error.message),
            ));
        }
    }
    Ok(state_dto(&next))
}

/// Which tracks the saved rules would repoint if written to the library, and
/// which they would leave alone. Reads only.
#[tauri::command]
pub async fn plan_mapped_path_write(state: State<'_, Arc<AppState>>) -> AppResult<MappedPathWritePlanDto> {
    let state = Arc::clone(&state);
    blocking("plan_mapped_path_write", move || {
        let plan = plan_for(&state, &path_map::active())?;
        Ok(MappedPathWritePlanDto {
            tracks: count(plan.changes.len()),
            skipped: skip_counts(&plan),
            samples: plan
                .changes
                .iter()
                .take(PLAN_SAMPLES)
                .map(|c| MappedPathChangeDto { id: c.id.clone(), before: c.before.clone(), after: c.after.clone() })
                .collect(),
        })
    })
    .await
}

fn plan_for(state: &AppState, rules: &PathRules) -> AppResult<MappedPlan> {
    state
        .read_db(|db| rbl_db::write::mapped_paths::plan(db, rules, Path::is_file))
        .map_err(write_error)
}

/// The refusals before a permanent write, in the order they are checked.
/// `protection` is Library Protection as the window last said (an error
/// when it is on or unknown), `read_only` the library's own state (rekordbox
/// running, or a schema it cannot write).
pub(crate) fn check_write_allowed(
    confirm: bool,
    protection: Result<(), String>,
    read_only: bool,
) -> AppResult<()> {
    if !confirm {
        return Err(AppError::new(ErrorKind::ReadOnly, "Confirm before writing mapped paths to the library. Nothing was written."));
    }
    protection.map_err(|message| AppError::new(ErrorKind::ReadOnly, format!("{message} Nothing was written.")))?;
    if read_only {
        return Err(AppError::new(
            ErrorKind::ReadOnly,
            "The library is open read-only (rekordbox may be running). Nothing was written.",
        ));
    }
    Ok(())
}

/// Replaces the stored paths of the tracks the saved rules cover with their
/// local paths, as one undoable edit. A separate, explicit action: using a
/// mapping never does this.
///
/// `expected_tracks` is the count the plan showed; if the library says
/// otherwise now nothing is written. With `backup` a library backup is made
/// first, and a failed backup stops the write.
#[tauri::command]
pub async fn write_mapped_paths<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, Arc<AppState>>,
    bridge: State<'_, Arc<crate::scripting::Bridge>>,
    confirm: bool,
    backup: bool,
    expected_tracks: u32,
) -> AppResult<MappedPathWriteReportDto> {
    check_write_allowed(
        confirm,
        bridge.refuse_if_protected().map_err(|e| e.message),
        state.summary().0,
    )?;
    let rules = path_map::active();
    let planner = Arc::clone(&state);
    let plan = {
        let rules = Arc::clone(&rules);
        blocking("write_mapped_paths_plan", move || plan_for(&planner, &rules)).await?
    };
    if count(plan.changes.len()) != expected_tracks {
        return Err(AppError::new(
            ErrorKind::Conflict,
            format!(
                "The tracks to change are no longer the ones previewed ({} now, {expected_tracks} shown). Preview again. Nothing was written.",
                plan.changes.len()
            ),
        ));
    }
    if plan.changes.is_empty() {
        return Ok(MappedPathWriteReportDto { written: 0, skipped: 0, skipped_by: SkippedByDto::default(), backup: None });
    }
    let backup_path = if backup {
        let owner = Arc::clone(&state);
        let made = blocking("write_mapped_paths_backup", move || crate::backups::create(&owner)).await;
        Some(made.map_err(|e| {
            AppError::new(e.kind, format!("The backup could not be made, so nothing was written: {}", e.message))
        })?)
    } else {
        None
    };
    let changes: Vec<MappedChange> = plan.changes;
    let outcome = Arc::new(std::sync::OnceLock::new());
    let result = Arc::clone(&outcome);
    recorded_edit_with(
        app,
        state,
        "write_mapped_paths",
        Touched::Tracks,
        move |w| {
            let (_, relocation, outcome) = w.write_mapped_paths(&changes)?;
            let _ = result.set(outcome);
            Ok(relocation)
        },
        move |history, relocation| {
            let edit = LibraryEdit::Relocate(relocation);
            if !edit.is_empty() {
                history.record(edit, WRITE_LABEL);
            }
        },
    )
    .await?;
    let outcome = outcome.get().cloned().unwrap_or_default();
    let mut by = SkippedByDto::default();
    for skip in &outcome.skipped {
        match skip.reason {
            SkipReason::NoFile => by.no_file += 1,
            SkipReason::CloudShared => by.cloud_shared += 1,
            SkipReason::Unstorable => by.unstorable += 1,
            SkipReason::Changed => by.changed += 1,
        }
    }
    Ok(MappedPathWriteReportDto {
        written: count(outcome.written.len()),
        skipped: count(outcome.skipped.len()),
        skipped_by: by,
        backup: backup_path,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, reason = "disposable fixtures")]
mod tests {
    use super::*;
    use tauri::Manager;

    /// The rules are process-wide; tests that set them take turns.
    static RULES: Mutex<()> = Mutex::new(());

    fn rule(source: &str, target: &str) -> PathRule {
        PathRule { source: source.into(), target: target.into() }
    }

    fn row(path: &str) -> (String, StoredPath) {
        (path.to_owned(), StoredPath { folder_path: path.into(), ..StoredPath::default() })
    }

    #[test]
    fn every_stored_format_migrates_and_a_missing_file_means_no_rules() {
        let current = r#"{"version":1,"rules":[{"source":"E:/Music","target":"/mnt/m"}]}"#;
        let bare = r#"[{"source":"E:/Music","target":"/mnt/m"}]"#;
        let map = r#"{"E:/Music":"/mnt/m"}"#;
        for text in [current, bare, map] {
            assert_eq!(parse(text).unwrap(), [rule("E:/Music", "/mnt/m")], "{text}");
        }
        assert_eq!(parse(r#"{"version":1}"#).unwrap(), []);
        assert!(parse(r#"{"version":9,"rules":[]}"#).unwrap_err().contains("newer"));
        assert!(parse(r#"{"E:/":5}"#).is_err());
        assert!(parse("3").is_err());
        assert!(parse("not json").is_err());

        let dir = tempfile::tempdir().unwrap();
        let (rules, problem) = load(dir.path());
        assert!(rules.is_empty() && problem.is_none(), "an existing user has no rules and no warning");
        std::fs::write(dir.path().join(FILE), map).unwrap();
        let (rules, problem) = load(dir.path());
        assert_eq!(rules.rules(), [rule("E:/Music", "/mnt/m")]);
        assert!(problem.is_none());
    }

    #[test]
    fn an_unusable_file_is_ignored_with_a_reason_and_left_in_place() {
        let dir = tempfile::tempdir().unwrap();
        for bad in ["{broken", r#"[{"source":"E:/a","target":"/x"},{"source":"e:\\A","target":"/y"}]"#, r#"[{"source":"rel","target":"/x"}]"#] {
            std::fs::write(dir.path().join(FILE), bad).unwrap();
            let (rules, problem) = load(dir.path());
            assert!(rules.is_empty());
            assert!(problem.unwrap().contains("ignored"), "{bad}");
            assert_eq!(std::fs::read_to_string(dir.path().join(FILE)).unwrap(), bad);
        }
    }

    #[test]
    fn saved_rules_round_trip_through_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let rules = validate(&[rule("E:/Music", "/mnt/m"), rule("E:/Music/Techno", "/srv/t")]).unwrap();
        store(dir.path(), &rules).unwrap();
        assert_eq!(load(dir.path()).0.rules(), rules.rules());
        assert!(validate(&[rule("E:/a", "/x"), rule("E:/a/", "/y")]).is_err());
        assert!(validate(&[rule("E:/a", "relative")]).is_err());
    }

    #[test]
    fn discovery_offers_unresolved_roots_once_and_skips_cloud_and_found_tracks() {
        let rows: Rows = vec![
            row("E:/Music/a.mp3"),
            row("E:/Music/Deep/b.mp3"),
            row("E:/Samples/c.wav"),
            row("/contents_1/x/d.mp3"),
            row("E:/Music/found.mp3"),
        ];
        let resolver = TrackPaths::default();
        let found = |p: &str| p == "E:/Music/found.mp3";
        let roots = discover(&resolver, &rows, None, &found);
        let named: Vec<_> = roots.iter().map(|r| (r.source.as_str(), r.tracks)).collect();
        assert_eq!(named, [("E:/Music", 2), ("E:/Samples", 1)]);
        let kids = discover(&resolver, &rows, Some("E:/Music"), &found);
        assert_eq!(kids.iter().map(|r| r.source.as_str()).collect::<Vec<_>>(), ["E:/Music/Deep"]);
        // A root a rule already fixes is not offered again.
        let fixed = TrackPaths::default().with_rules(Arc::new(validate(&[rule("E:/Music", "/mnt/m")]).unwrap()));
        let found_there = |p: &str| p.starts_with("/mnt/m/");
        let roots = discover(&fixed, &rows, None, &found_there);
        assert_eq!(roots.iter().map(|r| r.source.as_str()).collect::<Vec<_>>(), ["E:/Samples"]);
    }

    #[test]
    fn a_preview_counts_found_and_missing_before_and_after_without_saving() {
        let rows: Rows = vec![row("E:/Music/a.mp3"), row("E:/Music/gone.mp3"), row("D:/x.mp3")];
        let draft = validate(&[rule("E:/Music", "/mnt/m")]).unwrap();
        let there = |p: &str| p == "/mnt/m/a.mp3" || p == "D:/x.mp3";
        let p = preview(&TrackPaths::default(), &rows, &draft, &there);
        assert_eq!((p.total, p.mapped, p.mapped_found, p.mapped_missing), (3, 2, 1, 1));
        assert_eq!((p.found_before, p.missing_before, p.found_after, p.missing_after), (1, 2, 2, 1));
        assert_eq!(p.samples[0].local, "/mnt/m/a.mp3");
    }

    #[test]
    fn a_write_is_refused_without_confirmation_protection_or_a_writable_library() {
        let on = || Err("Editing is locked by Library Protection.".to_owned());
        assert!(check_write_allowed(false, Ok(()), false).unwrap_err().message.contains("Confirm"));
        assert!(check_write_allowed(true, on(), false).unwrap_err().message.contains("Library Protection"));
        assert!(check_write_allowed(true, Ok(()), true).unwrap_err().message.contains("read-only"));
        assert!(check_write_allowed(true, Ok(()), false).is_ok());
        // Unconfirmed wins over everything, so nothing is touched.
        assert!(check_write_allowed(false, on(), true).unwrap_err().message.contains("Confirm"));
    }

    struct World {
        dir: tempfile::TempDir,
        app: tauri::App<tauri::test::MockRuntime>,
    }

    fn world() -> World {
        let dir = tempfile::tempdir().unwrap();
        let location = rbl_db::fixture::build(dir.path(), rbl_db::fixture::Shape::default()).unwrap();
        for (n, path) in [(0, "E:/Music/a.mp3"), (1, "E:/Music/gone.mp3"), (2, "D:/Other/x.mp3")] {
            rbl_db::fixture::point_at_audio(&location, n, path, 300).unwrap();
        }
        let local = dir.path().join("local");
        std::fs::create_dir_all(&local).unwrap();
        std::fs::write(local.join("a.mp3"), b"disposable").unwrap();
        let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
        let (library, _) = rbl_index::load(&db).unwrap();
        let state = Arc::new(AppState::with_backups(dir.path().join("backups")));
        state.set_library(library, false, db.schema().db_version, 0, location);
        let app = tauri::test::mock_app();
        app.manage(state);
        app.manage(Arc::new(crate::scripting::Bridge::default()));
        World { dir, app }
    }

    fn run<T>(future: impl std::future::Future<Output = T>) -> T {
        tauri::async_runtime::block_on(future)
    }

    impl World {
        fn state(&self) -> tauri::State<'_, Arc<AppState>> {
            self.app.state::<Arc<AppState>>()
        }

        fn protection(&self, on: bool) {
            run(crate::scripting::script_preferences(
                self.app.state::<Arc<crate::scripting::Bridge>>(),
                serde_json::json!({ "advanced": { "protectLibrary": on } }),
            ))
            .unwrap();
        }

        fn stored(&self, n: usize) -> String {
            self.state()
                .read_db(|db| Ok(db.connection().query_row("SELECT FolderPath FROM djmdContent WHERE ID = ?1", [rbl_db::fixture::track_id(n)], |r| r.get(0))?))
                .unwrap()
        }

        fn resolved(&self, n: usize) -> String {
            let library = self.state().library().unwrap();
            let row = library.row_of(&rbl_db::fixture::track_id(n)).unwrap();
            library.folder_path.get(row as usize).to_owned()
        }

        fn local(&self) -> String {
            self.dir.path().join("local").to_string_lossy().replace('\\', "/")
        }

        fn write(&self, confirm: bool, backup: bool, expected: u32) -> AppResult<MappedPathWriteReportDto> {
            run(write_mapped_paths(
                self.app.handle().clone(),
                self.state(),
                self.app.state::<Arc<crate::scripting::Bridge>>(),
                confirm,
                backup,
                expected,
            ))
        }

        fn undo_label(&self) -> Option<String> {
            crate::commands::current_history(&self.state()).undo_label
        }
    }

    #[test]
    fn using_a_mapping_is_local_and_never_writes_the_library() {
        let _turn = RULES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let w = world();
        assert_eq!(w.resolved(0), "E:/Music/a.mp3", "no rules: the stored path, as before");

        let saved = run(save_path_mappings(w.app.handle().clone(), w.state(), vec![rule("E:/Music", &w.local())])).unwrap();
        assert_eq!(saved.rules.len(), 1);
        assert!(saved.warning.is_none());

        // The central index resolves through the rule; every consumer reads it.
        assert_eq!(w.resolved(0), format!("{}/a.mp3", w.local()));
        assert_eq!(w.resolved(1), format!("{}/gone.mp3", w.local()));
        assert_eq!(w.resolved(2), "D:/Other/x.mp3", "a path no rule covers resolves as before");
        // Location says which part the mapping put there, and only where it did.
        let shown = |n: usize| w.state().read_db(|db| db.track_details(&rbl_db::fixture::track_id(n))).unwrap().unwrap();
        assert_eq!((shown(0).path, shown(0).mapped_root), (format!("{}/a.mp3", w.local()), Some(w.local())));
        assert_eq!(shown(2).mapped_root, None);
        // Stored paths unchanged; history empty; the rules are saved locally.
        assert_eq!((w.stored(0).as_str(), w.stored(1).as_str()), ("E:/Music/a.mp3", "E:/Music/gone.mp3"));
        assert_eq!(w.undo_label(), None);
        assert_eq!(load(w.state().backup_dir()).0.rules().len(), 1);
        assert_eq!(run(get_path_mappings()).unwrap().rules.len(), 1);

        // The preview and discovery commands only read.
        let shown = run(preview_path_mappings(w.state(), vec![rule("E:/Music", &w.local())])).unwrap();
        assert_eq!(shown.counts.mapped, 2);
        assert_eq!(shown.counts.mapped_found, 1);
        let roots = run(discover_path_roots(w.state(), None)).unwrap();
        let named: Vec<_> = roots.iter().map(|r| r.source.as_str()).collect();
        assert_eq!(&named[..2], ["E:/Music", "D:/Other"], "the rest of the fixture has no file either");
        assert_eq!((w.stored(0).as_str(), w.undo_label()), ("E:/Music/a.mp3", None));

        // A refused rule set changes nothing.
        assert!(run(save_path_mappings(w.app.handle().clone(), w.state(), vec![rule("rel", "/x")])).is_err());
        assert_eq!(run(get_path_mappings()).unwrap().rules.len(), 1);

        path_map::set_active(PathRules::default());
    }

    #[test]
    fn writing_mapped_paths_is_gated_confirmed_optionally_backed_up_undoable_and_honest() {
        let _turn = RULES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let w = world();
        run(save_path_mappings(w.app.handle().clone(), w.state(), vec![rule("E:/Music", &w.local())])).unwrap();
        let plan = run(plan_mapped_path_write(w.state())).unwrap();
        assert_eq!(plan.tracks, 1);
        assert_eq!(plan.skipped.no_file, 1, "the track with no file there is left alone");
        assert_eq!(plan.samples[0].before, "E:/Music/a.mp3");
        assert_eq!(w.stored(0), "E:/Music/a.mp3", "planning writes nothing");

        // Gates: no confirmation, protection unknown or on, a stale count.
        assert!(w.write(false, true, 1).is_err());
        assert!(w.write(true, true, 1).is_err(), "Library Protection unknown until the window says");
        w.protection(true);
        assert!(w.write(true, true, 1).unwrap_err().message.contains("Library Protection"));
        w.protection(false);
        assert_eq!(w.write(true, true, 5).unwrap_err().kind, ErrorKind::Conflict);
        let backups = || crate::backups::list(&w.state()).unwrap().len();
        let none_yet = backups();
        assert_eq!(w.stored(0), "E:/Music/a.mp3");
        assert_eq!(w.undo_label(), None);

        // Without a backup: written, no backup made, one undo step.
        let report = w.write(true, false, 1).unwrap();
        assert_eq!((report.written, report.skipped), (1, 0));
        assert!(report.backup.is_none());
        assert_eq!(backups(), none_yet);
        assert_eq!(w.stored(0), plan.samples[0].after);
        assert_eq!(w.stored(1), "E:/Music/gone.mp3", "the other track keeps its stored path");
        assert_eq!(w.undo_label().as_deref(), Some(WRITE_LABEL));
        run(crate::commands::undo_edit(w.app.handle().clone(), w.state())).unwrap();
        assert_eq!(w.stored(0), "E:/Music/a.mp3");

        // With a backup (the default the window offers): one is made first.
        let report = w.write(true, true, 1).unwrap();
        assert_eq!(report.written, 1);
        assert!(report.backup.is_some());
        assert_eq!(backups(), none_yet + 1);

        // Nothing is left to change: an honest empty report.
        assert_eq!(run(plan_mapped_path_write(w.state())).unwrap().tracks, 0);
        let again = w.write(true, true, 0).unwrap();
        assert_eq!((again.written, again.skipped), (0, 0));

        path_map::set_active(PathRules::default());
    }

    /// The audit: playback, waveform and preview, analysis, reveal, copy and
    /// export read `Library::audio_path_of` or the index's `folder_path`;
    /// drag-out and the missing-file checks read the same. They all see the
    /// mapped path, because the one resolver put it there.
    #[test]
    fn every_audio_path_consumer_sees_the_mapped_path() {
        let _turn = RULES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let w = world();
        let (a, gone) = (rbl_db::fixture::track_id(0), rbl_db::fixture::track_id(1));
        let local_a = format!("{}/a.mp3", w.local());
        run(save_path_mappings(w.app.handle().clone(), w.state(), vec![rule("E:/Music", &w.local())])).unwrap();
        let library = w.state().library().unwrap();

        // Playback, waveform/preview, reveal, copy/export and scripting: the id's audio path.
        assert_eq!(library.audio_path_of(&a), Some(local_a.as_str()));
        // Analysis and export read the row's folder_path directly.
        assert_eq!(library.folder_path.get(library.row_of(&a).unwrap() as usize), local_a);
        // Drag-out resolves through the library and requires the file.
        assert_eq!(crate::file_drag::track_paths(&w.state(), std::slice::from_ref(&a)).unwrap(), [std::path::PathBuf::from(&local_a)]);
        // Missing-file checks: found where the mapping points, missing where not.
        assert!(!crate::relocate::is_missing(library.audio_path_of(&a).unwrap()));
        assert!(crate::relocate::is_missing(library.audio_path_of(&gone).unwrap()));
        assert_eq!(library.audio_path_of(&gone), Some(format!("{}/gone.mp3", w.local()).as_str()));
        // The Info panel's Location reads the same way.
        let details = w.state().read_db(|db| db.track_details(&a)).unwrap().unwrap();
        assert_eq!(details.path, local_a);
        // Dropping the rules sends every consumer back to the stored path.
        run(save_path_mappings(w.app.handle().clone(), w.state(), vec![])).unwrap();
        let library = w.state().library().unwrap();
        assert_eq!(library.audio_path_of(&a), Some("E:/Music/a.mp3"));
        path_map::set_active(PathRules::default());
    }

    #[test]
    fn a_library_open_read_only_refuses_the_write() {
        let _turn = RULES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let w = world();
        run(save_path_mappings(w.app.handle().clone(), w.state(), vec![rule("E:/Music", &w.local())])).unwrap();
        w.protection(false);
        let location = w.state().location().unwrap();
        let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
        let (library, _) = rbl_index::load(&db).unwrap();
        w.state().set_library(library, true, db.schema().db_version, 0, location);
        let error = w.write(true, true, 1).unwrap_err();
        assert_eq!(error.kind, ErrorKind::ReadOnly);
        assert_eq!(w.stored(0), "E:/Music/a.mp3");
        path_map::set_active(PathRules::default());
    }
}
