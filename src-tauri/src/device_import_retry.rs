//! A USB playlist commit precedes its analysis writes. Keep enough evidence
//! to retry those writes for the exact tracks that commit created.

use std::io;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use super::{MissingFile, PreparedDeviceAnalysis};

#[derive(Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct Source {
    format: String,
    device_id: u32,
    path: String,
    analysis: String,
    bpm: u32,
    key: String,
    bundle: String,
    audio: String,
}

impl Source {
    pub(super) fn read(
        stick: &MissingFile,
        copy: &Path,
        analysis: &PreparedDeviceAnalysis,
    ) -> io::Result<Self> {
        let audio = stick.verified_copy.as_ref().ok_or_else(|| io::Error::other("the copied audio was not verified"))?;
        if !audio.still_at(copy)? {
            return Err(io::Error::other("the copied audio changed during import"));
        }
        let mut bundle = blake3::Hasher::new();
        for (extension, bytes) in &analysis.files {
            bundle.update(extension.as_bytes());
            bundle.update(&(bytes.len() as u64).to_le_bytes());
            bundle.update(bytes);
        }
        Ok(Self {
            format: stick.format.to_owned(),
            device_id: stick.device_id,
            path: stick.device_path.clone(),
            analysis: stick.analysis.clone(),
            bpm: stick.bpm_x100,
            key: stick.key.clone(),
            bundle: bundle.finalize().to_hex().to_string(),
            audio: audio.digest(),
        })
    }
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
struct CollectionRow {
    uuid: String,
    folder: String,
    bpm: Option<i64>,
    key: Option<String>,
    analysed: Option<i64>,
    analysis: Option<String>,
    revision: Option<String>,
    cue_revision: Option<String>,
    cues: bool,
}

impl CollectionRow {
    fn read(conn: &Connection, content: &str) -> rusqlite::Result<Option<Self>> {
        conn.query_row(
            "SELECT UUID, FolderPath, BPM, KeyID, Analysed, AnalysisDataPath,
                    CAST(AnalysisUpdated AS TEXT), CAST(CueUpdated AS TEXT),
                    EXISTS(SELECT 1 FROM djmdCue WHERE ContentID = c.ID)
             FROM djmdContent c WHERE ID = ?1 AND rb_local_deleted = 0",
            [content],
            |row| Ok(Self {
                uuid: row.get(0)?, folder: row.get(1)?, bpm: row.get(2)?, key: row.get(3)?,
                analysed: row.get(4)?, analysis: row.get(5)?, revision: row.get(6)?,
                cue_revision: row.get(7)?, cues: row.get(8)?,
            }),
        ).optional()
    }
}

#[derive(Deserialize, Serialize)]
pub(super) struct Receipt {
    library: PathBuf,
    database_id: u64,
    copy: PathBuf,
    row: CollectionRow,
    source: Source,
}

impl Receipt {
    pub(super) fn save(
        root: &Path,
        library: &Path,
        conn: &Connection,
        content: &str,
        copy: &Path,
        source: Source,
    ) -> rbl_db::Result<()> {
        let row = CollectionRow::read(conn, content)?.ok_or_else(|| io::Error::other("new device track is missing"))?;
        let receipt = Self {
            // A library with no id is refused: a receipt keyed by 0 would be
            // fresh for any other library without an id at the same path
            // (#774).
            library: library.to_owned(), database_id: rbl_db::export_info::owner_db_id(conn)?,
            copy: copy.to_owned(), row, source,
        };
        let at = path(root, library, content)?;
        crate::durable::create_dir_all(at.parent().unwrap_or(root))?;
        crate::durable::write(&at, &serde_json::to_vec(&receipt).map_err(io::Error::other)?)?;
        Ok(())
    }

    pub(super) fn load(root: &Path, library: &Path, content: &str) -> io::Result<Option<Self>> {
        match std::fs::read(path(root, library, content)?) {
            Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(io::Error::other),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(super) fn is_source(&self, copy: &Path, source: &Source) -> bool {
        self.copy == copy && self.source == *source
    }

    pub(super) fn still_fresh(&self, conn: &Connection, library: &Path, content: &str) -> rbl_db::Result<bool> {
        // Neither side may lack an id: 0 equals 0 for two libraries that
        // have none, including a receipt an earlier build saved with 0.
        let current = rbl_db::export_info::db_id(conn)?;
        Ok(self.library == library
            && self.database_id != 0
            && current != 0
            && self.database_id == current
            && !self.row.cues
            && self.row.analysis.as_deref().is_none_or(str::is_empty)
            && CollectionRow::read(conn, content)?.as_ref() == Some(&self.row))
    }

    pub(super) fn remove(root: &Path, library: &Path, content: &str) -> io::Result<()> {
        let at = path(root, library, content)?;
        match std::fs::remove_file(&at) {
            Ok(()) => crate::durable::sync_dir(at.parent().unwrap_or(root)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }
}

fn path(root: &Path, library: &Path, content: &str) -> io::Result<PathBuf> {
    if content.is_empty() || !content.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid device import track ID"));
    }
    let collection = blake3::hash(library.as_os_str().as_encoded_bytes()).to_hex();
    Ok(root.join("device-import-analysis").join(collection.as_str()).join(format!("{content}.json")))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn source() -> Source {
        Source {
            format: "OneLibrary".into(), device_id: 1, path: "/Contents/a.wav".into(), analysis: String::new(),
            bpm: 12_000, key: String::new(), bundle: "b".into(), audio: "a".into(),
        }
    }

    /// A fixture library whose `DBID` `edit` sets, opened for reading.
    fn library(dir: &Path, edit: Option<&str>) -> (rbl_db::LibraryLocation, rbl_db::Library) {
        let location = rbl_db::fixture::build(dir, rbl_db::fixture::Shape::default()).unwrap();
        let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadWrite).unwrap();
        if let Some(sql) = edit {
            db.connection().execute_batch(sql).unwrap();
        }
        (location, db)
    }

    const NO_ID: [(&str, &str); 4] = [
        ("no row", "DELETE FROM djmdProperty"),
        ("NULL", "UPDATE djmdProperty SET DBID = NULL"),
        ("zero", "UPDATE djmdProperty SET DBID = 0"),
        ("unreadable", "UPDATE djmdProperty SET DBID = 'abc'"),
    ];

    /// #774: a receipt is keyed by the library's id. Two libraries with none
    /// at one path, holding an identical row, must never share a fresh one,
    /// so a library with no id saves no receipt at all.
    #[test]
    fn a_library_with_no_id_saves_no_receipt() {
        let content = rbl_db::fixture::track_id(0);
        for (label, edit) in NO_ID {
            let (dir, root) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let (location, db) = library(dir.path(), Some(edit));
            let copy = dir.path().join("copy.wav");
            assert!(Receipt::save(root.path(), &location.master_db, db.connection(), &content, &copy, source()).is_err(), "{label}");
            assert!(Receipt::load(root.path(), &location.master_db, &content).unwrap().is_none(), "{label}: nothing on disk");
        }
    }

    /// A receipt that says 0, as an earlier build saved for a library with
    /// no id, is fresh for no library, including a no-id one at that path
    /// whose row is identical.
    #[test]
    fn a_receipt_naming_no_library_id_is_never_fresh() {
        let content = rbl_db::fixture::track_id(0);
        let (dir, root) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (location, db) = library(dir.path(), None);
        let copy = dir.path().join("copy.wav");
        Receipt::save(root.path(), &location.master_db, db.connection(), &content, &copy, source()).unwrap();
        let receipt = Receipt::load(root.path(), &location.master_db, &content).unwrap().unwrap();
        assert!(receipt.still_fresh(db.connection(), &location.master_db, &content).unwrap(), "an owned receipt is fresh for its library");

        let at = path(root.path(), &location.master_db, &content).unwrap();
        let mut json: serde_json::Value = serde_json::from_slice(&std::fs::read(&at).unwrap()).unwrap();
        json["database_id"] = 0.into();
        std::fs::write(&at, serde_json::to_vec(&json).unwrap()).unwrap();
        let legacy = Receipt::load(root.path(), &location.master_db, &content).unwrap().unwrap();
        for (label, edit) in NO_ID {
            // A second library at the same path with the same row and no id.
            let other = tempfile::tempdir().unwrap();
            let (_, no_id) = library(other.path(), Some(edit));
            assert!(!legacy.still_fresh(no_id.connection(), &location.master_db, &content).unwrap_or(false), "{label}: 0 equals 0");
        }
        assert!(!legacy.still_fresh(db.connection(), &location.master_db, &content).unwrap(), "0 is not the library's id");
        // And an owned receipt is not fresh for a no-id library either.
        let other = tempfile::tempdir().unwrap();
        let (_, no_id) = library(other.path(), Some("UPDATE djmdProperty SET DBID = NULL"));
        assert!(!receipt.still_fresh(no_id.connection(), &location.master_db, &content).unwrap());
    }
}
