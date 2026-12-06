//! Preferences > Advanced > Browse > "Write metadata edits to the audio
//! file's tags" (#1238): an edit of a track's title, artist, album, year,
//! track or disc number, original artist, composer, remixer, lyricist, genre,
//! label or key also goes into the track's audio file.
//!
//! Chris approved it on 2026-12-06 as an opt-in setting, off by default and
//! so off for every existing user; with it off an edit changes the library
//! and nothing else. It is RBXport's own workflow: rekordbox writes only the
//! key (see [`crate::key_tag`]) [OBS #204]. The files are written by
//! [`rbl_db::tag_fields`], which shares the key writer's safe replacement.
//!
//! What an enabled edit promises, in the order it keeps it:
//!
//! - **The library is written first**, so a locked or protected library
//!   (rekordbox running, Library Protection, a refused value) refuses the
//!   edit before any file is opened.
//! - **No file, no claim.** A file that is read-only, whose tag cannot be
//!   read strictly or whose replacement does not check out stops the whole
//!   edit: the files already written are put back, then the library's rows
//!   are, and the error names the file. The interface never sees an edit that
//!   saved one and not the other. A file of a format with no writer (M4A, WAV,
//!   Ogg, ...) cannot be written at all, so it is not an error of the edit:
//!   the library is edited and the report says, per file, that the tag was
//!   not. Nothing is claimed for it.
//! - **One history entry** keeps each file written with the exact items it
//!   held and now holds. Undo and Redo put the files back with the library,
//!   or refuse and change neither (a file changed by another program since
//!   is a conflict, as for a key, #507).
//!
//! Boundary: the files are written, and the history recorded, under the edit
//! gate but after the library's transaction has committed; a failure of the
//! reload that follows leaves the edit written and unrecorded. Only the
//! tracks whose library value the edit changed are written, as for a key:
//! a file whose tag disagrees with an unchanged row is not brought into line.

use std::path::{Path, PathBuf};

use rbl_db::tag_fields::{read_fields, restore_fields, write_fields, FieldChange, TagField, TagSwap};
use rbl_db::write::TrackField;
use serde::Serialize;

/// One audio file an edit wrote, with the items it changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileTagWrite {
    pub(crate) path: PathBuf,
    pub(crate) changes: Vec<FieldChange>,
}

impl FileTagWrite {
    fn name(&self) -> String {
        name_of(&self.path)
    }
}

fn name_of(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// What an enabled edit did with the files, for the interface to say.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TagWriteReport {
    /// How many files now hold the edit.
    pub written: u32,
    /// How many already held it, and were left alone.
    pub unchanged: u32,
    /// The files whose tag was not written, though the library was edited.
    pub skipped: Vec<TagSkip>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TagSkip {
    pub name: String,
    pub reason: String,
}

fn verb(undo: bool) -> &'static str {
    if undo { "undo" } else { "redo" }
}

fn io(message: String) -> rbl_db::DbError {
    rbl_db::DbError::Io(std::io::Error::other(message))
}

/// Writes the library `value` of `field` into the file of each of `targets`
/// (a track's id and its file path). All or nothing: on the first file that
/// cannot be written, the ones already written are put back and the error
/// says which file and why.
pub(crate) fn write_edit(
    targets: &[(String, String)],
    field: TrackField,
    value: &str,
) -> Result<(Vec<FileTagWrite>, TagWriteReport), rbl_db::DbError> {
    let mut report = TagWriteReport::default();
    let mut files: Vec<FileTagWrite> = Vec::new();
    let tag_field = TagField::of(field);
    for (track_id, path) in targets {
        let name = if path.is_empty() { track_id.clone() } else { name_of(Path::new(path)) };
        let skip = |report: &mut TagWriteReport, reason: &str| {
            tracing::info!(track_id, reason, "the edit was not written to the file's tag");
            report.skipped.push(TagSkip { name: name.clone(), reason: reason.to_owned() });
        };
        let Some(tag_field) = tag_field else {
            skip(&mut report, "this field is not stored in a file's tag");
            continue;
        };
        if path.is_empty() {
            skip(&mut report, "the track has no file");
            continue;
        }
        match write_fields(Path::new(path), &[(tag_field, value)]) {
            Ok(TagSwap::Written(changes)) => {
                tracing::info!(track_id, path, field = tag_field.name(), "edit written to the file's tag");
                report.written += 1;
                files.push(FileTagWrite { path: PathBuf::from(path), changes });
            }
            Ok(TagSwap::Unchanged) => report.unchanged += 1,
            Ok(TagSwap::Unsupported) => skip(&mut report, "its format has no tag writer here, so only the library has the change"),
            Ok(failed @ (TagSwap::ReadOnly | TagSwap::Changed(_))) => {
                let why = if failed == TagSwap::ReadOnly { "the file is read-only".to_owned() } else { "the tag changed while it was written".to_owned() };
                return Err(abort(&files, &name, &why, tag_field));
            }
            Err(error) => return Err(abort(&files, &name, &error.to_string(), tag_field)),
        }
    }
    Ok((files, report))
}

/// The error of an edit one file stopped, after putting back the files it had
/// written. The caller puts the library back.
fn abort(written: &[FileTagWrite], name: &str, why: &str, field: TagField) -> rbl_db::DbError {
    let refs: Vec<&FileTagWrite> = written.iter().collect();
    let stranded = revert(&refs, false);
    tracing::warn!(name, why, stranded, "an edit was not written to a file's tag, so it was not made");
    let outcome = if stranded == 0 {
        "Nothing was changed.".to_owned()
    } else {
        format!("{stranded} file(s) already written could not be changed back.")
    };
    io(format!("The {} could not be written to “{name}” ({why}). {outcome}", field.name()))
}

/// Refuses, before anything is written, an Undo (`undo`) or Redo of `files`
/// when one no longer holds the items the step expects: changed by another
/// app since. A file that is gone is a change too. Either is
/// [`rbl_db::DbError::Conflict`]: the entry leaves the history and the newer
/// state stays (#506). A file that cannot be read fails the step and keeps
/// the entry, to try again.
pub(crate) fn check_restore(files: &[FileTagWrite], undo: bool, label: &str) -> Result<(), rbl_db::DbError> {
    for file in files {
        if matches!(std::fs::metadata(&file.path), Err(error) if error.kind() == std::io::ErrorKind::NotFound) {
            return Err(rbl_db::DbError::Conflict(format!("“{}” is no longer there", file.name())));
        }
        let fields: Vec<TagField> = file.changes.iter().map(|c| c.field).collect();
        match read_fields(&file.path, &fields) {
            Ok(found) => {
                let expected = file.changes.iter().map(|c| (c.field, if undo { c.after.clone() } else { c.before.clone() }));
                if !found.into_iter().eq(expected) {
                    return Err(changed(file));
                }
            }
            Err(error) => {
                return Err(io(format!(
                    "Can't {} {label}: the tag of “{}” could not be read ({error}). Nothing was changed.",
                    verb(undo),
                    file.name(),
                )));
            }
        }
    }
    Ok(())
}

fn changed(file: &FileTagWrite) -> rbl_db::DbError {
    rbl_db::DbError::Conflict(format!("the tag of “{}” has changed since", file.name()))
}

/// Puts each of `files` to what the Undo (`undo`) or Redo gives it, each only
/// while it still holds what the step expects. When one cannot be written,
/// the ones already written are put back as they were and the step fails with
/// nothing changed, so the library is never left with a value its files do
/// not hold, nor the files with one the library does not.
pub(crate) fn restore(files: &[FileTagWrite], undo: bool, label: &str) -> Result<(), rbl_db::DbError> {
    let ordered: Vec<&FileTagWrite> = if undo { files.iter().rev().collect() } else { files.iter().collect() };
    for (at, file) in ordered.iter().enumerate() {
        let why = match restore_fields(&file.path, &file.changes, undo) {
            Ok(TagSwap::Written(_) | TagSwap::Unchanged) => continue,
            // Checked before anything was written; another writer got there
            // in between.
            Ok(TagSwap::Changed(_)) => None,
            Ok(TagSwap::ReadOnly) => Some("the file is read-only".to_owned()),
            Ok(TagSwap::Unsupported) => Some("the file is no longer one a tag is written into".to_owned()),
            Err(error) => Some(error.to_string()),
        };
        let stranded = revert(ordered.get(..at).unwrap_or_default(), undo);
        let why = match why {
            Some(why) => why,
            None if stranded == 0 => return Err(changed(file)),
            None => "its tag has changed since".to_owned(),
        };
        tracing::warn!(path = %file.path.display(), undo, %why, stranded, "file tag not restored");
        return Err(failure(undo, label, &file.name(), &why, stranded));
    }
    Ok(())
}

/// Puts `written` back as they were before [`restore`] wrote them (or, for an
/// edit that failed, before it wrote them), last first; answers how many
/// could not be.
pub(crate) fn revert(written: &[&FileTagWrite], undo: bool) -> usize {
    written
        .iter()
        .rev()
        .filter(|file| match restore_fields(&file.path, &file.changes, !undo) {
            Ok(TagSwap::Written(_)) => false,
            other => {
                tracing::error!(path = %file.path.display(), ?other, "a file tag could not be changed back after a failed edit, Undo or Redo");
                true
            }
        })
        .count()
}

fn failure(undo: bool, label: &str, name: &str, why: &str, stranded: usize) -> rbl_db::DbError {
    let outcome = if stranded == 0 {
        "Nothing was changed.".to_owned()
    } else {
        format!("{stranded} file(s) already written could not be changed back.")
    };
    io(format!("Can't {} {label}: the tag of “{name}” could not be written ({why}). {outcome}", verb(undo)))
}
