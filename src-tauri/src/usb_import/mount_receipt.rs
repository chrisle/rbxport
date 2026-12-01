//! Keep the existing desktop history UUID when a witnessed volume is remounted.
use std::collections::{BTreeSet, HashMap};
use std::io;
use std::path::{Path, PathBuf};

use rbl_db::{write::Writer, DbError, Result};
use rbl_export::snapshot::{History, HistoryFormat, HistorySource};
use serde::{Deserialize, Serialize};

use super::history::Recording;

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
    observed: Vec<(Option<i64>, u32, Option<Recording>)>,
    issued: BTreeSet<String>,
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
        recordings: &HashMap<u32, Recording>,
        tracks: &[Option<String>],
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
        let uuid = uuid_from_digest(digest.as_str());
        let display_name = format!("{} (USB {})", session.name, &digest[..6]);
        let observed: Vec<_> = source
            .plays
            .iter()
            .map(|play| {
                (
                    play.ordinal,
                    play.content_id,
                    recordings.get(&play.content_id).cloned(),
                )
            })
            .collect();
        let mut fingerprint = blake3::Hasher::new();
        fingerprint.update(b"RBXport USB history occurrence v1");
        fingerprint.update(uuid.as_bytes());
        let mut slots = observed
            .iter()
            .zip(tracks)
            .map(|(observation, track)| {
                let encoded = serde_json::to_vec(observation).map_err(io::Error::other)?;
                fingerprint.update(&(encoded.len() as u64).to_le_bytes());
                fingerprint.update(&encoded);
                Ok::<_, io::Error>((
                    uuid_from_digest(fingerprint.finalize().to_hex().as_str()),
                    observation.2.as_ref().and(track.as_ref()).cloned(),
                    true,
                ))
            })
            .collect::<io::Result<Vec<_>>>()?;
        if slots.iter().all(|(_, track, _)| track.is_none()) {
            return Ok(0);
        }
        let mut proposed = Receipt {
            mount: self.legacy_mount.clone(),
            source: key,
            display_name,
            uuid,
            observed,
            issued: BTreeSet::new(),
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
            if receipt.mount != proposed.mount && receipt.observed.len() != proposed.observed.len()
            {
                // A changed source after remount cannot append based on a
                // prefix alone. An already-imported repeat can still be read.
                let complete = complete_tracks(tracks)?;
                let result =
                    writer.verify_usb_history_repeat(&receipt.uuid, &legacy_uuid, &complete)?;
                guard_legacy(&marker, &receipt.uuid)?;
                return Ok(result);
            }
            guard_legacy(&marker, &receipt.uuid)?;
            proposed.mount.clone_from(&receipt.mount);
            proposed.issued.clone_from(&receipt.issued);
            issue_slots(&mut proposed, &mut slots);
            let changed = proposed != receipt;
            if changed {
                save(&path, &proposed)?;
            }
            let result = writer.import_matched_usb_history(
                &receipt.display_name,
                &receipt.uuid,
                &legacy_uuid,
                &slots,
                false,
            );
            if changed && matches!(&result, Ok(0) | Err(DbError::Conflict(_))) {
                save(&path, &receipt)?;
            }
            return result;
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
            let complete = complete_tracks(tracks)?;
            let result =
                writer.verify_usb_history_repeat(&proposed.uuid, &legacy_uuid, &complete)?;
            guard_legacy(&marker, &proposed.uuid)?;
            return Ok(result);
        }
        if known(&legacy_uuid)? {
            return writer.import_usb_history(
                &legacy_name,
                &legacy_uuid,
                &complete_tracks(tracks)?,
            );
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
        issue_slots(&mut proposed, &mut slots);
        save(&path, &proposed)?;
        let result = writer.import_matched_usb_history(
            &proposed.display_name,
            &proposed.uuid,
            &legacy_uuid,
            &slots,
            true,
        );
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

// Record attempted additions before the native commit. A missing issued row
// may be a desktop purge, even if the process stopped immediately after commit.
fn issue_slots(receipt: &mut Receipt, slots: &mut [(String, Option<String>, bool)]) {
    for (uuid, content, may_insert) in slots {
        *may_insert = content.is_some() && receipt.issued.insert(uuid.clone());
    }
}

fn save(path: &Path, receipt: &Receipt) -> io::Result<()> {
    let bytes = serde_json::to_vec(receipt).map_err(io::Error::other)?;
    crate::durable::write(path, &bytes)
}

fn uuid_from_digest(digest: &str) -> String {
    format!(
        "{}-{}-8{}-8{}-{}",
        &digest[..8],
        &digest[8..12],
        &digest[13..16],
        &digest[17..20],
        &digest[20..32]
    )
}

fn complete_tracks(tracks: &[Option<String>]) -> Result<Vec<String>> {
    tracks
        .iter()
        .cloned()
        .collect::<Option<_>>()
        .ok_or_else(conflict)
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
        let recordings = (1..=3)
            .map(|id| {
                (
                    id,
                    Recording {
                        path: format!("Contents/{id}.mp3"),
                        master: Some(if id == 2 {
                            (0, 0)
                        } else {
                            (db_id, u64::from(id))
                        }),
                        fallback: (id == 2).then(|| (10001, "/original.mp3".to_owned())),
                    },
                )
            })
            .collect::<HashMap<_, _>>();
        let tracks = [
            rbl_db::fixture::track_id(0),
            rbl_db::fixture::track_id(1),
            rbl_db::fixture::track_id(0),
        ];
        let complete = tracks.each_ref().map(|track| Some(track.clone()));
        let partial = [complete[0].clone(), None, complete[2].clone()];
        assert_eq!(
            before
                .import(&mut writer, &session, &source, &recordings, &partial)
                .unwrap(),
            2
        );
        let plays = |writer: &Writer| {
            let mut query = writer.library().connection().prepare(
                "SELECT ID, UUID, ContentID, TrackNo, rb_local_deleted FROM djmdSongHistory ORDER BY TrackNo, ID",
            ).unwrap();
            query
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, i64>(4)?,
                    ))
                })
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
        };
        let first = plays(&writer);
        assert_eq!(
            first.iter().map(|row| (&row.2, row.3)).collect::<Vec<_>>(),
            [(&tracks[0], 1), (&tracks[0], 2)]
        );
        assert_eq!(
            after
                .import(&mut writer, &session, &source, &recordings, &partial)
                .unwrap(),
            0
        );
        let mut reassigned = recordings.clone();
        reassigned.get_mut(&2).unwrap().fallback = Some((10003, "/different.mp3".to_owned()));
        assert!(matches!(
            after.import(&mut writer, &session, &source, &reassigned, &complete),
            Err(DbError::Conflict(_))
        ));
        assert_eq!(
            after
                .import(&mut writer, &session, &source, &recordings, &complete)
                .unwrap(),
            1
        );
        let filled = plays(&writer);
        assert_eq!(
            filled.iter().map(|row| (&row.2, row.3)).collect::<Vec<_>>(),
            [(&tracks[0], 1), (&tracks[1], 2), (&tracks[0], 3)]
        );
        for (prior, next) in first.iter().zip([&filled[0], &filled[2]]) {
            assert_eq!((&prior.0, &prior.1), (&next.0, &next.1));
        }
        assert_eq!(
            after
                .import(&mut writer, &session, &source, &recordings, &complete)
                .unwrap(),
            0
        );
        assert_eq!(plays(&writer), filled);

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
            before.import(
                &mut writer,
                &session,
                &switched_catalog,
                &recordings,
                &complete
            ),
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
            after.import(
                &mut writer,
                &session,
                &changed_source,
                &recordings,
                &complete
            ),
            Err(DbError::Conflict(_))
        ));
        changed_source.plays = source.plays.clone();
        changed_source.plays.push(HistoryPlay {
            ordinal: Some(4),
            content_id: 3,
        });
        let mut longer = complete.to_vec();
        longer.push(Some(rbl_db::fixture::track_id(2)));
        assert!(matches!(
            after.import(&mut writer, &session, &changed_source, &recordings, &longer),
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
                .import(&mut writer, &session, &source, &recordings, &complete)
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
                .import(&mut writer, &session, &source, &recordings, &complete)
                .unwrap(),
            3
        );
    }
}
