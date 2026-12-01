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
            library: library.to_owned(), database_id: rbl_db::export_info::db_id(conn)?,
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
        Ok(self.library == library
            && self.database_id == rbl_db::export_info::db_id(conn)?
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
