//! Keep the existing desktop history UUID when a witnessed volume is remounted.
use std::io;
use std::path::{Path, PathBuf};

use rbl_db::{write::Writer, DbError, Result};
use rbl_export::snapshot::{History, HistoryFormat, HistorySource};
use serde::{Deserialize, Serialize};

pub(super) struct Store {
    folder: PathBuf,
    collection_folder: PathBuf,
    volume: String,
    scope: String,
    legacy_mount: String,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct Receipt {
    mount: String,
    source: (u8, i64, String),
    display_name: String,
    uuid: String,
    observed: Vec<(Option<i64>, u32, String)>,
}

impl Store {
    pub(super) fn new(
        root: &Path,
        library: &Path,
        db_id: u64,
        volume: &str,
        legacy_mount: String,
    ) -> Self {
        let collection = blake3::hash(library.as_os_str().as_encoded_bytes()).to_hex();
        let volume = blake3::hash(volume.as_bytes()).to_hex();
        let scope = format!("{collection}:{db_id}:{volume}");
        let collection_folder = collection_folder(root, library, db_id);
        let folder = collection_folder.join(volume.as_str());
        Self {
            folder,
            collection_folder,
            volume: volume.to_string(),
            scope,
            legacy_mount,
        }
    }

    pub(super) fn import(
        &self,
        writer: &mut Writer,
        session: &History,
        source: &HistorySource,
        tracks: &[String],
    ) -> Result<usize> {
        let format = match source.format {
            HistoryFormat::OneLibrary => 1,
            HistoryFormat::DeviceLibrary => 2,
        };
        let key = (format, source.session_id, session.name.clone());
        let encoded = serde_json::to_vec(&key).map_err(io::Error::other)?;
        let source_digest = blake3::hash(&encoded).to_hex();
        let path = self.folder.join(format!("{source_digest}.json"));
        let (legacy_name, legacy_uuid) = legacy_key(&self.legacy_mount, session);
        let digest = blake3::hash(format!("{}:{source_digest}", self.scope).as_bytes()).to_hex();
        let uuid = format!(
            "{}-{}-8{}-8{}-{}",
            &digest[..8],
            &digest[8..12],
            &digest[13..16],
            &digest[17..20],
            &digest[20..32],
        );
        let display_name = format!("{} (USB {})", session.name, &digest[..6]);
        let observed = source
            .plays
            .iter()
            .zip(tracks)
            .map(|(play, track)| (play.ordinal, play.content_id, track.clone()))
            .collect::<Vec<_>>();
        let proposed = Receipt {
            mount: self.legacy_mount.clone(),
            source: key,
            display_name,
            uuid,
            observed,
        };

        let _lease = lock_collection(&self.collection_folder)?;
        let marker = legacy_guard(&self.collection_folder, &legacy_uuid).join(&self.volume);
        match std::fs::read_to_string(&marker) {
            Ok(uuid) if uuid != proposed.uuid => return Err(conflict()),
            Ok(_) => (),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
        if let Some(receipt) = read(&path)? {
            if receipt.source != proposed.source
                || receipt.uuid != proposed.uuid
                || receipt.display_name != proposed.display_name
                || receipt.observed.is_empty()
                || !proposed.observed.starts_with(&receipt.observed)
            {
                return Err(conflict());
            }
            if receipt.mount != proposed.mount {
                let result =
                    writer.verify_usb_history_repeat(&receipt.uuid, &legacy_uuid, tracks)?;
                guard_legacy(&marker, &receipt.uuid)?;
                return Ok(result);
            }
            guard_legacy(&marker, &receipt.uuid)?;
            return writer.import_usb_history(&receipt.display_name, &receipt.uuid, tracks);
        }

        let conn = writer.library().connection();
        let known = |uuid: &str| -> rusqlite::Result<bool> {
            conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM djmdHistory WHERE UUID=?1)",
                [uuid],
                |row| row.get(0),
            )
        };
        // A previous build bound this only to a mount number or drive
        // letter. Seeing that legacy UUID is not proof of this volume.
        if known(&proposed.uuid)? {
            let result = writer.verify_usb_history_repeat(&proposed.uuid, &legacy_uuid, tracks)?;
            guard_legacy(&marker, &proposed.uuid)?;
            return Ok(result);
        }
        if known(&legacy_uuid)? {
            return writer.import_usb_history(&legacy_name, &legacy_uuid, tracks);
        }
        let ambiguous: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM djmdHistory WHERE Name=?1 AND ParentID='root' AND Attribute=0)",
            [&legacy_name], |row| row.get(0),
        )?;
        if ambiguous {
            return Err(conflict());
        }
        // A crash after the native commit must leave the route to its UUID
        // recoverable before considering a previous import on any mount.
        let new_marker = guard_legacy(&marker, &proposed.uuid)?;
        crate::durable::create_dir_all(&self.folder)?;
        let bytes = serde_json::to_vec(&proposed).map_err(io::Error::other)?;
        crate::durable::write(&path, &bytes)?;
        let result = writer.import_usb_history(&proposed.display_name, &proposed.uuid, tracks);
        if matches!(&result, Err(DbError::Conflict(_))) {
            // The immediate transaction refused before writing any rows.
            // Preserve the intent for other errors with an uncertain outcome.
            std::fs::remove_file(&path)?;
            crate::durable::sync_dir(&self.folder)?;
            if new_marker {
                std::fs::remove_file(&marker)?;
                if let Some(parent) = marker.parent() {
                    crate::durable::sync_dir(parent)?;
                }
            }
        }
        result
    }
}

fn collection_folder(root: &Path, library: &Path, db_id: u64) -> PathBuf {
    let collection = blake3::hash(library.as_os_str().as_encoded_bytes()).to_hex();
    root.join("usb-history-v1")
        .join(collection.as_str())
        .join(db_id.to_string())
}

fn legacy_guard(collection: &Path, uuid: &str) -> PathBuf {
    collection.join("legacy-mounts").join(uuid)
}

fn lock_collection(collection: &Path) -> io::Result<std::fs::File> {
    crate::durable::create_dir_all(collection)?;
    let lease = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(collection.join(".receipt.lock"))?;
    fs2::FileExt::lock_exclusive(&lease)?;
    Ok(lease)
}

fn guard_legacy(marker: &Path, uuid: &str) -> io::Result<bool> {
    if marker.try_exists()? {
        return Ok(false);
    }
    let folder = marker
        .parent()
        .ok_or_else(|| io::Error::other("invalid USB history marker path"))?;
    crate::durable::create_dir_all(folder)?;
    crate::durable::write(marker, uuid.as_bytes())?;
    Ok(true)
}

pub(super) fn import_legacy(
    writer: &mut Writer,
    root: &Path,
    library: &Path,
    db_id: u64,
    mount: &str,
    session: &History,
    tracks: &[String],
) -> Result<usize> {
    let (name, uuid) = legacy_key(mount, session);
    if db_id == 0 {
        return writer.import_usb_history(&name, &uuid, tracks);
    }
    let collection = collection_folder(root, library, db_id);
    let _lease = lock_collection(&collection)?;
    match std::fs::read_dir(legacy_guard(&collection, &uuid)) {
        Ok(mut markers) => {
            if markers.next().transpose()?.is_some() {
                return Err(conflict());
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
    }
    writer.import_usb_history(&name, &uuid, tracks)
}

fn legacy_key(mount: &str, session: &History) -> (String, String) {
    let key = format!("{mount}:{}:{}", session.id, session.name);
    let hash = rbl_export::manifest::hash(key.as_bytes());
    (
        format!("{} (USB {:06x})", session.name, hash & 0x00ff_ffff),
        format!("00000000-0000-4000-8000-{:012x}", hash & 0xffff_ffff_ffff),
    )
}

fn conflict() -> DbError {
    DbError::Conflict(
        "This USB history changed since its last import; it was left unchanged.".into(),
    )
}

fn read(path: &Path) -> Result<Option<Receipt>> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|_| conflict()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbl_export::snapshot::HistoryPlay;

    #[test]
    fn remount_reuses_live_and_deleted_receipts() {
        let temp = tempfile::tempdir().unwrap();
        let location = rbl_db::fixture::build(
            temp.path(),
            rbl_db::fixture::Shape {
                history_sessions: 0,
                ..Default::default()
            },
        )
        .unwrap();
        let root = temp.path().join("backups");
        let mut writer = Writer::open(location.clone(), root.clone()).unwrap();
        let db_id = rbl_db::export_info::db_id(writer.library().connection()).unwrap();
        let before = Store::new(
            &root,
            &location.master_db,
            db_id,
            "same volume",
            "old mount".into(),
        );
        let after = Store::new(
            &root,
            &location.master_db,
            db_id,
            "same volume",
            "new mount".into(),
        );
        let session = History {
            id: 7,
            parent: 0,
            name: "History 002".into(),
            folder: false,
            sequence: 7,
            tracks: vec![1, 2, 1],
        };
        let source = HistorySource {
            format: HistoryFormat::OneLibrary,
            session_id: 7,
            plays: session
                .tracks
                .iter()
                .enumerate()
                .map(|(index, &content_id)| HistoryPlay {
                    ordinal: Some(i64::try_from(index).unwrap() + 1),
                    content_id,
                })
                .collect(),
        };
        let tracks = [
            rbl_db::fixture::track_id(0),
            rbl_db::fixture::track_id(1),
            rbl_db::fixture::track_id(0),
        ];
        assert_eq!(
            before
                .import(&mut writer, &session, &source, &tracks)
                .unwrap(),
            3
        );
        assert_eq!(
            after
                .import(&mut writer, &session, &source, &tracks)
                .unwrap(),
            0
        );

        let old_uuid: String = writer
            .library()
            .connection()
            .query_row("SELECT UUID FROM djmdHistory", [], |row| row.get(0))
            .unwrap();
        assert_ne!(old_uuid, legacy_key("old mount", &session).1);
        let new_uuid = legacy_key("new mount", &session).1;
        assert_ne!(old_uuid, new_uuid);
        let switched_catalog = HistorySource {
            format: HistoryFormat::DeviceLibrary,
            session_id: source.session_id,
            plays: source.plays.clone(),
        };
        assert!(matches!(
            before.import(&mut writer, &session, &switched_catalog, &tracks),
            Err(DbError::Conflict(_))
        ));
        for transient in ["old mount", "new mount"] {
            assert!(matches!(
                import_legacy(
                    &mut writer,
                    &root,
                    &location.master_db,
                    db_id,
                    transient,
                    &session,
                    &tracks
                ),
                Err(DbError::Conflict(_))
            ));
        }

        let mut changed_source = HistorySource {
            format: source.format,
            session_id: source.session_id,
            plays: source.plays.clone(),
        };
        changed_source.plays[0].content_id = 9;
        assert!(matches!(
            after.import(&mut writer, &session, &changed_source, &tracks),
            Err(DbError::Conflict(_))
        ));
        changed_source.plays = source.plays.clone();
        changed_source.plays.push(HistoryPlay {
            ordinal: Some(4),
            content_id: 3,
        });
        let mut longer = tracks.to_vec();
        longer.push(rbl_db::fixture::track_id(2));
        assert!(matches!(
            after.import(&mut writer, &session, &changed_source, &longer),
            Err(DbError::Conflict(_))
        ));
        writer
            .library()
            .connection()
            .execute(
                "UPDATE djmdHistory SET rb_local_deleted=1 WHERE UUID=?1",
                [&old_uuid],
            )
            .unwrap();
        assert_eq!(
            after
                .import(&mut writer, &session, &source, &tracks)
                .unwrap(),
            0
        );
        let counts = writer
            .library()
            .connection()
            .query_row(
                "SELECT COUNT(*), SUM(rb_local_deleted) FROM djmdHistory WHERE UUID IN (?1, ?2)",
                [&old_uuid, &new_uuid],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )
            .unwrap();
        assert_eq!(counts, (1, 1));
        let other = Store::new(
            &root,
            &location.master_db,
            db_id,
            "other volume",
            "old mount".into(),
        );
        assert_eq!(
            other
                .import(&mut writer, &session, &source, &tracks)
                .unwrap(),
            3
        );
    }
}
