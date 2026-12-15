//! Resumable depth-first search. A match stops the iterator immediately.
//! Only names in this batch are cached, even for a whole music drive.
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::Serialize;
use tauri::Emitter;

static RUNS: LazyLock<Mutex<HashMap<String, Arc<AtomicBool>>>> = LazyLock::new(Mutex::default);

pub(super) fn cancel(id: &str) {
    if let Some(flag) = RUNS.lock().get(id) {
        flag.store(true, Ordering::Relaxed);
    }
}

/// Each progress dialog can only cancel the run that opened it.
pub(super) struct Run {
    pub id: String,
    pub flag: Arc<AtomicBool>,
}

impl Run {
    pub fn start() -> Self {
        let id = uuid::Uuid::new_v4().to_string();
        let flag = Arc::new(AtomicBool::new(false));
        RUNS.lock().insert(id.clone(), Arc::clone(&flag));
        Self { id, flag }
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        RUNS.lock().remove(&self.id);
    }
}

#[derive(Clone, Serialize)]
struct Progress<'a> {
    id: &'a str,
    done: usize,
    total: usize,
    path: &'a str,
    saving: bool,
}

type Notify = Box<dyn FnMut(usize, usize, &Path, bool) + Send>;

#[derive(Default)]
pub(super) struct Walks {
    walked: HashMap<PathBuf, Cursor>,
    wanted: HashSet<String>,
    cancel: Arc<AtomicBool>,
    pub errors: usize,
    pub examined: usize,
    done: usize,
    total: usize,
    notify: Option<Notify>,
    previous: Option<Instant>,
}

impl Walks {
    #[cfg(test)]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reporting<R: tauri::Runtime>(app: tauri::AppHandle<R>, run: &Run, total: usize) -> Self {
        let id = run.id.clone();
        let notify = move |done, total, path: &Path, saving| {
            let _ = app.emit_to(
                "main",
                "relocate:progress",
                Progress {
                    id: &id,
                    done,
                    total,
                    path: &path.to_string_lossy(),
                    saving,
                },
            );
        };
        let mut this = Self {
            total,
            notify: Some(Box::new(notify)),
            ..Self::default()
        }
        .with_cancel(Arc::clone(&run.flag));
        this.update(Path::new(""), false);
        this
    }

    pub fn with_cancel(mut self, cancel: Arc<AtomicBool>) -> Self {
        self.cancel = cancel;
        self
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    pub fn start_track(&mut self, at: usize, path: &Path) {
        self.done = at;
        self.update(path, false);
    }

    pub fn saving(&mut self) {
        self.update(Path::new(""), true);
    }

    fn update(&mut self, path: &Path, saving: bool) {
        if let Some(notify) = &mut self.notify {
            if saving
                || self
                    .previous
                    .is_none_or(|last| last.elapsed() >= Duration::from_millis(100))
            {
                notify(self.done, self.total, path, saving);
                self.previous = Some(Instant::now());
            }
        }
    }

    pub fn prepare(&mut self, tracks: &[super::Wanted]) {
        self.wanted = tracks.iter().map(|t| t.name.clone()).collect();
        self.total = tracks.len();
        self.previous = None;
    }

    // Keep configured iterators and just the current last-hit folder open.
    pub fn release_previous(&mut self, previous: &Path, roots: &[PathBuf]) {
        if !roots.iter().any(|root| root == previous) {
            self.walked.remove(previous);
        }
    }

    pub fn find(&mut self, folder: &Path, name: &str) -> Option<PathBuf> {
        self.find_with_entry(folder, name, || {})
    }

    pub(super) fn find_with_entry(
        &mut self,
        folder: &Path,
        name: &str,
        mut on_entry: impl FnMut(),
    ) -> Option<PathBuf> {
        if self.cancelled() {
            return None;
        }
        let cursor = self.walked.entry(folder.to_path_buf()).or_insert_with(|| {
            let mut cursor = Cursor::default();
            cursor.open(folder, &mut self.errors);
            cursor
        });
        if let Some(hit) = cursor.files.get(name) {
            return Some(hit.clone());
        }
        while let Some(entries) = cursor.stack.last_mut() {
            let Some(entry) = entries.next() else {
                cursor.stack.pop();
                continue;
            };
            on_entry();
            if self.cancel.load(Ordering::Relaxed) {
                self.walked.remove(folder);
                return None;
            }
            let Ok(entry) = entry else {
                self.errors += 1;
                continue;
            };
            let path = entry.path();
            if let Some(notify) = &mut self.notify {
                if self
                    .previous
                    .is_none_or(|last| last.elapsed() >= Duration::from_millis(100))
                {
                    notify(self.done, self.total, &path, false);
                    self.previous = Some(Instant::now());
                }
            }
            let Ok(kind) = entry.file_type().and_then(|kind| {
                // perf-ok: stat just links, without opening media.
                if kind.is_symlink() {
                    std::fs::metadata(&path).map(|m| m.file_type())
                } else {
                    Ok(kind)
                }
            }) else {
                self.errors += 1;
                continue;
            };
            if kind.is_dir() {
                cursor.open(&path, &mut self.errors);
            } else if kind.is_file() {
                let Ok(key) = entry.file_name().into_string() else {
                    continue;
                };
                if self.wanted.is_empty() || self.wanted.contains(&key) {
                    let hit = key == name;
                    let first = cursor.files.entry(key).or_insert(path);
                    if hit {
                        return Some(first.clone());
                    }
                }
            }
        }
        None
    }
}

#[derive(Default)]
struct Cursor {
    stack: Vec<std::fs::ReadDir>,
    seen: HashSet<PathBuf>,
    files: HashMap<String, PathBuf>,
}

impl Cursor {
    fn open(&mut self, path: &Path, errors: &mut usize) {
        // Resolve directory links and Windows junctions for cycle detection.
        // Keep the spelling of the traversed path for the actual match.
        let Ok(real) = std::fs::canonicalize(path) else {
            *errors += 1;
            return;
        };
        if !self.seen.insert(real) {
            return;
        }
        match std::fs::read_dir(path) {
            Ok(entries) => self.stack.push(entries),
            Err(_) => *errors += 1,
        }
    }
}
