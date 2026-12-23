//! Keep the existing desktop history UUID when a witnessed volume is remounted.
use std::collections::{BTreeSet, HashMap};
use std::io;
use std::path::{Path, PathBuf};

use rbl_db::{
    write::{UsbHistoryWrite, Writer},
    DbError, Result,
};
use rbl_export::snapshot::{History, HistoryFormat, HistorySource};
use serde::{Deserialize, Serialize};

use rbl_export::history_witness::{CatalogImage, OrdinalRewrite};

use super::history::Recording;

type SourceKey = (u8, i64);
type Observation = (Option<i64>, u32, Option<Recording>);
type Catalog<'a> = (&'a HistorySource, &'a HashMap<u32, Recording>);

pub(super) struct Store {
    folder: PathBuf,
    collection_folder: PathBuf,
    owner: u64,
    volume: Option<String>,
    epoch: String,
    scope: String,
    legacy_mount: String,
    image: Option<CatalogImage>,
    rewrite: Option<OrdinalRewrite>,
    /// The USB carries no sealed history epoch (a stock or older export). Its
    /// lineage is the stick's persistent volume plus the history number and
    /// ordered rows. An earlier receipt-less import is matched only by its
    /// ordered plays, never by name alone.
    unverified: bool,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Receipt {
    source: SourceKey,
    display_name: String,
    uuid: String,
    observed: Vec<Observation>,
    issued: BTreeSet<String>,
    #[serde(default)]
    original_legacy_uuid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_image: Option<CatalogImage>,
}

#[derive(Serialize, Deserialize)]
struct Alias {
    primary: SourceKey,
    primary_observed: Vec<Observation>,
    observed: Vec<Observation>,
}

#[derive(Serialize, Deserialize)]
struct Attempt {
    before: i64,
    written: i64,
    database: Option<CollectionFile>,
    prior_parent: Option<(String, Option<i64>)>,
    additions: Vec<(String, String)>,
    receipt: Receipt,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct CollectionFile {
    identity: rbl_core::durable::FileIdentity,
    created: std::time::SystemTime,
}

fn collection_file(path: &Path) -> io::Result<Option<CollectionFile>> {
    match rbl_core::durable::file_identity_and_creation(path) {
        Ok((identity, created)) => Ok(Some(CollectionFile { identity, created })),
        Err(error) if error.kind() == io::ErrorKind::Unsupported => Ok(None),
        Err(error) => Err(error),
    }
}

impl Store {
    pub(super) fn new(
        root: &Path,
        library: &Path,
        db_id: u64,
        volume: Option<&str>,
        epoch: &str,
        legacy_mount: String,
    ) -> Self {
        let collection = blake3::hash(library.as_os_str().as_encoded_bytes()).to_hex();
        let volume = volume.map(|id| blake3::hash(id.as_bytes()).to_hex().to_string());
        let epoch = blake3::hash(epoch.as_bytes()).to_hex().to_string();
        let scope = format!("{collection}:{db_id}:{epoch}");
        let collection_folder = collection_folder(root, library, db_id);
        let folder = collection_folder.join("epochs").join(&epoch);
        Self {
            folder,
            collection_folder,
            owner: db_id,
            volume,
            epoch,
            scope,
            legacy_mount,
            image: None,
            rewrite: None,
            unverified: false,
        }
    }

    /// Lineage for a stick without a sealed epoch (#581). The epoch handed to
    /// `new` must come from [`unverified_epoch`].
    pub(super) fn unverified(mut self) -> Self {
        self.unverified = true;
        self
    }

    pub(super) fn with_catalog_image(mut self, image: CatalogImage, rewrite: Option<OrdinalRewrite>) -> Self {
        self.image = Some(image);
        self.rewrite = rewrite;
        self
    }

    pub(super) fn import(
        &self,
        writer: &mut Writer,
        session: &History,
        source: &HistorySource,
        recordings: &HashMap<u32, Recording>,
        aliases: &[Catalog<'_>],
        tracks: &[Option<String>],
    ) -> Result<usize> {
        let key = source_key(source);
        let path = self.receipt_path(key);
        let (legacy_name, legacy_uuid) = legacy_key(&self.legacy_mount, session);
        let (uuid, digest) = self.source_identity(key);
        let digest = digest.to_hex();
        let display_name = format!("{} (USB {})", session.name, &digest[..6]);
        let observed = observations(source, recordings);
        let mut slots = observed_slots(&uuid, &observed, tracks)?;
        if slots.iter().all(|(_, track, _)| track.is_none()) {
            return Ok(0);
        }
        let mut proposed = Receipt {
            source: key,
            display_name,
            uuid,
            observed,
            issued: BTreeSet::new(),
            original_legacy_uuid: slots
                .iter()
                .all(|(_, matched, _)| matched.is_some())
                .then(|| legacy_uuid.clone()),
            source_image: if source.is_sparse() { self.image.clone() } else { None },
        };

        let _lease = lock_collection(&self.collection_folder)?;
        let seen = self
            .volume
            .as_ref()
            .map(|volume| seen_source(&self.collection_folder, volume, key));
        let marker = legacy_guard(&self.collection_folder, &legacy_uuid).join(&self.epoch);
        let alias_path = self.alias_path(key);
        if let Some(alias) = read::<Alias>(&alias_path)? {
            return self.verify_alias(
                writer,
                &proposed,
                &alias,
                (aliases, tracks),
                &legacy_uuid,
                &marker,
            );
        }

        if let Some(receipt) = recover_attempt(writer, &path, &proposed.uuid)? {
            check_legacy_guard(&marker, &proposed.uuid)?;
            if receipt.source != proposed.source
                || receipt.uuid != proposed.uuid
                || receipt.observed.is_empty()
            {
                return Err(conflict());
            }
            if !proposed.observed.starts_with(&receipt.observed) {
                if !self.matches_recorded_prefix(&proposed.observed, &receipt.observed)
                    && !self.proves_rewrite(&receipt, &proposed, source, aliases)
                {
                    return Err(conflict());
                }
                // The existing observations are the UUID seeds for their slots.
                proposed.observed[..receipt.observed.len()].clone_from_slice(&receipt.observed);
                slots = observed_slots(&receipt.uuid, &proposed.observed, tracks)?;
            }
            let extending = receipt.observed != proposed.observed;
            if extending && !legacy_append(&receipt, &proposed) {
                // A matching prefix alone is insufficient to extend a
                // partial receipt or one seen under another legacy identity.
                let complete = complete_tracks(tracks)?;
                let result =
                    writer.verify_usb_history_repeat(&receipt.uuid, &legacy_uuid, &complete)?;
                guard_legacy(&marker, &receipt.uuid)?;
                return Ok(result);
            }
            guard_legacy(&marker, &receipt.uuid)?;
            guard_seen(seen.as_deref(), &receipt.uuid)?;
            self.remember_aliases(writer, &receipt, aliases)?;
            proposed.display_name.clone_from(&receipt.display_name);
            proposed.issued.clone_from(&receipt.issued);
            proposed
                .original_legacy_uuid
                .clone_from(&receipt.original_legacy_uuid);
            proposed.source_image.clone_from(&receipt.source_image);
            let mode = if extending {
                UsbHistoryWrite::Append {
                    existing_prefix: receipt.observed.len(),
                }
            } else {
                UsbHistoryWrite::Existing
            };
            return import_with_receipt(writer, &path, &proposed, &legacy_uuid, &mut slots, mode);
        }

        if let Some(alias) = self.existing_alias_target(writer, &proposed, aliases)? {
            self.save_alias(&alias_path, &alias)?;
            return self.verify_alias(
                writer,
                &proposed,
                &alias,
                (aliases, tracks),
                &legacy_uuid,
                &marker,
            );
        }
        check_legacy_guard(&marker, &proposed.uuid)?;

        let conn = writer.library().connection();
        // A previous build bound this only to a mount number or drive
        // letter. Seeing that legacy UUID is not proof of this volume.
        if native_history_exists(writer, &proposed.uuid)? {
            let complete = complete_tracks(tracks)?;
            let result =
                writer.verify_usb_history_repeat(&proposed.uuid, &legacy_uuid, &complete)?;
            guard_legacy(&marker, &proposed.uuid)?;
            guard_seen(seen.as_deref(), &proposed.uuid)?;
            return Ok(result);
        }
        if native_history_exists(writer, &legacy_uuid)? {
            // Keep the established path for a fully matched old receipt,
            // without adopting it as a stable identity across mounts.
            let complete = complete_tracks(tracks)?;
            return writer.import_usb_history(&legacy_name, &legacy_uuid, &complete);
        }
        let ambiguous: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM djmdHistory WHERE Name=?1 AND ParentID='root' AND Attribute=0)",
            [&legacy_name], |row| row.get(0),
        )?;
        if ambiguous {
            return Err(conflict());
        }
        if self.unverified {
            match earlier_mount_import(writer, &session.name, tracks)? {
                // The same ordered plays are already in Histories (or were
                // removed from it) from a build that kept no receipt. Leave
                // them as they are and count nothing.
                EarlierImport::SameRows => return Ok(0),
                // The same-named earlier import is a prefix of this session
                // or the reverse: one may extend the other, and a receipt-less
                // record cannot say which plays were counted.
                EarlierImport::Overlaps => return Err(DbError::Conflict(
                    "An earlier import of this USB history is already in Histories without a receipt; it was left unchanged so its plays are not counted twice.".into(),
                )),
                EarlierImport::None => (),
            }
        }
        // A crash after the native commit must leave the route to its UUID
        // recoverable before considering a previous import on any mount.
        crate::durable::create_dir_all(&self.folder)?;
        let new_alias_markers = self.remember_aliases(writer, &proposed, aliases)?;
        let new_marker = guard_legacy(&marker, &proposed.uuid)?;
        let new_seen = guard_seen(seen.as_deref(), &proposed.uuid)?;
        let result = import_with_receipt(
            writer,
            &path,
            &proposed,
            &legacy_uuid,
            &mut slots,
            UsbHistoryWrite::Create,
        );
        if matches!(&result, Err(DbError::Conflict(_))) {
            // The immediate transaction refused before writing any rows.
            // Preserve the intent for other errors with an uncertain outcome.
            for path in new_alias_markers
                .iter()
                .map(PathBuf::as_path)
                .chain(new_marker.then_some(marker.as_path()))
                .chain(seen.as_deref().filter(|_| new_seen))
            {
                std::fs::remove_file(path)?;
                if let Some(parent) = path.parent() {
                    crate::durable::sync_dir(parent)?;
                }
            }
        }
        result
    }

    /// An owned catalog can reassign USB content IDs when publishing both
    /// formats. Compare fully identified recordings at the original ordinals.
    fn matches_recorded_prefix(&self, current: &[Observation], saved: &[Observation]) -> bool {
        current.len() >= saved.len() && current.iter().zip(saved).all(|(current, saved)| {
            current == saved
                || (!self.unverified && current.0.is_some() && current.0 == saved.0
                    && current.2.as_ref().zip(saved.2.as_ref()).is_some_and(|(new, old)| {
                        new == old && old.master.is_some_and(|(owner, track)| {
                            owner != 0 && owner == self.owner && track != 0
                        })
                    }))
        })
    }

    fn proves_rewrite(
        &self, old: &Receipt, new: &Receipt, source: &HistorySource, aliases: &[Catalog<'_>],
    ) -> bool {
        let (Some(rewrite), Some(before_image)) = (&self.rewrite, &old.source_image) else {
            return false;
        };
        if source.format != HistoryFormat::OneLibrary
            || !matches!(aliases, [(alias, _)] if alias.format == HistoryFormat::DeviceLibrary)
            || old.observed.len() != new.observed.len()
            || !old.observed.iter().zip(&new.observed).all(|(a, b)| a.1 == b.1 && a.2.is_some() && a.2 == b.2)
        {
            return false;
        }
        let before = old.observed.iter().map(|play| play.0).collect::<Vec<_>>();
        let after = new.observed.iter().map(|play| play.0).collect::<Vec<_>>();
        rewrite.proves(before_image, source.session_id, &before, &after)
    }

    fn receipt_path(&self, key: SourceKey) -> PathBuf {
        self.folder
            .join(format!("{}.json", history_source_digest(key).to_hex()))
    }

    fn alias_path(&self, key: SourceKey) -> PathBuf {
        self.folder
            .join("aliases")
            .join(format!("{}.json", history_source_digest(key).to_hex()))
    }

    fn source_identity(&self, key: SourceKey) -> (String, blake3::Hash) {
        let source = history_source_digest(key).to_hex();
        let digest = blake3::hash(format!("{}:{source}", self.scope).as_bytes());
        (uuid_from_digest(digest.to_hex().as_str()), digest)
    }

    fn save_alias(&self, path: &Path, alias: &Alias) -> io::Result<()> {
        crate::durable::create_dir_all(self.folder.join("aliases"))?;
        save(path, alias)
    }

    fn verify_alias(
        &self,
        writer: &mut Writer,
        proposed: &Receipt,
        alias: &Alias,
        (siblings, tracks): (&[Catalog<'_>], &[Option<String>]),
        legacy_uuid: &str,
        marker: &Path,
    ) -> Result<usize> {
        if alias.primary == proposed.source {
            return Err(conflict());
        }
        let (primary_uuid, _) = self.source_identity(alias.primary);
        check_legacy_guard(marker, &primary_uuid)?;
        let primary_path = self.receipt_path(alias.primary);
        let mut receipt = recover_attempt(writer, &primary_path, &primary_uuid)?
            .filter(|receipt| receipt.source == alias.primary && receipt.uuid == primary_uuid)
            .ok_or_else(conflict)?;
        let seen = self
            .volume
            .as_ref()
            .map(|volume| seen_source(&self.collection_folder, volume, proposed.source));
        guard_legacy(marker, &primary_uuid)?;
        guard_seen(seen.as_deref(), &primary_uuid)?;
        if let Some((source, recordings)) = siblings
            .iter()
            .find(|(source, _)| source_key(source) == alias.primary)
        {
            let mut current = observations(source, recordings);
            // A sealed publication can pair a still-published prefix with a
            // longer player copy. Preserve the primary receipt's slot seeds
            // and consume the suffix from the catalog that actually saw it.
            if current.len() < proposed.observed.len()
                && !self.unverified
                && self.matches_recorded_prefix(&proposed.observed, &current)
                && self.matches_recorded_prefix(&proposed.observed, &alias.observed)
                && self.matches_recorded_prefix(&receipt.observed, &alias.primary_observed)
            {
                current.clone_from(&proposed.observed);
            }
            if !self.matches_recorded_prefix(&current, &receipt.observed) {
                return Err(conflict());
            }
            current[..receipt.observed.len()].clone_from_slice(&receipt.observed);
            let mode = if current == receipt.observed {
                UsbHistoryWrite::Existing
            } else if legacy_append(&receipt, proposed)
                && current.iter().all(|entry| entry.2.is_some())
            {
                UsbHistoryWrite::Append {
                    existing_prefix: receipt.observed.len(),
                }
            } else {
                return Err(conflict());
            };
            // The primary receipt supplies the already-issued slot identities.
            receipt.observed = current;
            let mut slots = observed_slots(&receipt.uuid, &receipt.observed, tracks)?;
            return import_with_receipt(
                writer,
                &primary_path,
                &receipt,
                legacy_uuid,
                &mut slots,
                mode,
            );
        }
        if !self.matches_recorded_prefix(&proposed.observed, &alias.observed)
            || !self.matches_recorded_prefix(&receipt.observed, &alias.primary_observed)
            || proposed.observed.iter().any(|entry| entry.2.is_none())
        {
            return Err(conflict());
        }
        let complete = complete_tracks(tracks)?;
        writer.verify_usb_history_repeat(&primary_uuid, legacy_uuid, &complete)
    }

    // The snapshot may choose OneLibrary after an earlier Device Library-only
    // import. Preserve the receipt that already owns the witnessed sibling.
    fn existing_alias_target(
        &self,
        writer: &Writer,
        proposed: &Receipt,
        aliases: &[Catalog<'_>],
    ) -> Result<Option<Alias>> {
        let mut target = None;
        for &(source, recordings) in aliases {
            let key = source_key(source);
            let (uuid, _) = self.source_identity(key);
            let path = self.receipt_path(key);
            if key == proposed.source {
                return Err(conflict());
            }
            let receipt = recover_attempt(writer, &path, &uuid)?;
            if let Some(receipt) = receipt {
                let current = observations(source, recordings);
                if target.is_some()
                    || native_history_exists(writer, &proposed.uuid)?
                    || !self.matches_recorded_prefix(&current, &receipt.observed)
                {
                    return Err(conflict());
                }
                // Record the already-admitted prefix. If a suffix is
                // refused, the observed alias still identifies that prefix.
                let mut observed = proposed.observed.clone();
                observed.truncate(receipt.observed.len());
                target = Some(Alias {
                    primary: key,
                    primary_observed: receipt.observed,
                    observed,
                });
            } else if native_history_exists(writer, &uuid)? {
                return Err(conflict());
            }
        }
        Ok(target)
    }

    // Remember witnesses before the native write so interruption cannot make
    // a catalog switch enroll a second session after the original commits.
    fn remember_aliases(
        &self,
        writer: &Writer,
        primary: &Receipt,
        aliases: &[Catalog<'_>],
    ) -> Result<Vec<PathBuf>> {
        let mut registrations = Vec::new();
        for &(source, recordings) in aliases {
            let key = source_key(source);
            let marker = self.alias_path(key);
            if let Some(alias) = read::<Alias>(&marker)? {
                if alias.primary != primary.source {
                    return Err(conflict());
                }
            } else {
                let receipt = self.receipt_path(key);
                let (uuid, _) = self.source_identity(key);
                if key == primary.source
                    || receipt.try_exists()?
                    || attempt_path(&receipt).try_exists()?
                    || native_history_exists(writer, &uuid)?
                {
                    return Err(conflict());
                }
                registrations.push((
                    marker,
                    Alias {
                        primary: primary.source,
                        primary_observed: primary.observed.clone(),
                        observed: {
                            let mut observed = observations(source, recordings);
                            observed.truncate(primary.observed.len());
                            observed
                        },
                    },
                ));
            }
        }
        let mut created = Vec::new();
        for (marker, alias) in registrations {
            self.save_alias(&marker, &alias)?;
            created.push(marker);
        }
        for &(source, _) in aliases {
            let seen = self
                .volume
                .as_ref()
                .map(|volume| seen_source(&self.collection_folder, volume, source_key(source)));
            if guard_seen(seen.as_deref(), &primary.uuid)? {
                created.extend(seen);
            }
        }
        Ok(created)
    }
}

/// The epoch for a stick without a sealed one: its persistent volume identity.
pub(super) fn unverified_epoch(persistent_volume: &str) -> String {
    format!("unverified-usb-history-v1:{persistent_volume}")
}

enum EarlierImport {
    None,
    SameRows,
    Overlaps,
}

/// Looks for a history an earlier build imported under a mount-derived
/// identity (the fixed legacy UUID prefix; a receipt-backed history never has
/// it). Such a record keeps no volume or history number, so the only evidence
/// that ties it to this session is its ordered plays:
/// - identical ordered plays (an unmatched play fits any), whatever the name, are the same session
///   (a rename or a replay), live or soft-deleted;
/// - a same-named history whose plays are a prefix of this session's, or the
///   reverse, may be the same session at another time.
///
/// A same name with unrelated plays, or a soft-deleted history with other
/// plays, is not evidence: a different stick's session is not refused by name.
fn earlier_mount_import(writer: &Writer, name: &str, tracks: &[Option<String>]) -> rusqlite::Result<EarlierImport> {
    let conn = writer.library().connection();
    let mut histories = conn.prepare(
        "SELECT ID, Name, rb_local_deleted FROM djmdHistory
         WHERE ParentID='root' AND Attribute=0 AND UUID LIKE '00000000-0000-4000-8000-%'",
    )?;
    let earlier = histories
        .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, i64>(2)? != 0)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let prefix = format!("{name} (USB ");
    let mut result = EarlierImport::None;
    for (id, earlier_name, deleted) in earlier {
        // Ordered rows with their removal flag. A removed history keeps its
        // rows, soft-deleted. A live one may have had plays removed after the
        // import, so it is judged both by its live rows and by its full row
        // set: either may be what the stick's session matched.
        let mut plays = conn.prepare(
            "SELECT ContentID, rb_local_deleted FROM djmdSongHistory WHERE HistoryID=?1 ORDER BY TrackNo",
        )?;
        let all = plays
            .query_map([&id], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? != 0)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let full: Vec<String> = all.iter().map(|(content, _)| content.clone()).collect();
        let mut candidates = vec![full];
        if !deleted {
            let live: Vec<String> = all.into_iter().filter(|(_, removed)| !removed).map(|(content, _)| content).collect();
            if live.len() != candidates[0].len() {
                candidates.push(live);
            }
        }
        for rows in candidates {
            if rows.is_empty() {
                continue;
            }
            // A play this library cannot match yet fits any earlier row.
            let fits = |left: &[String], right: &[Option<String>]| {
                left.len() <= right.len() && left.iter().zip(right).all(|(a, b)| b.as_ref().is_none_or(|b| a == b))
            };
            if rows.len() == tracks.len() && fits(&rows, tracks) {
                return Ok(EarlierImport::SameRows);
            }
            let shorter = rows.len() < tracks.len() && fits(&rows, tracks);
            let longer = tracks.len() < rows.len()
                && tracks.iter().zip(&rows).all(|(b, a)| b.as_ref().is_none_or(|b| a == b));
            if earlier_name.starts_with(&prefix) && (shorter || longer) {
                result = EarlierImport::Overlaps;
            }
        }
    }
    Ok(result)
}

fn legacy_append(previous: &Receipt, current: &Receipt) -> bool {
    previous.original_legacy_uuid.is_some()
        && previous.original_legacy_uuid == current.original_legacy_uuid
}

fn native_history_exists(writer: &Writer, uuid: &str) -> rusqlite::Result<bool> {
    writer.library().connection().query_row(
        "SELECT EXISTS (SELECT 1 FROM djmdHistory WHERE UUID=?1)",
        [uuid],
        |row| row.get(0),
    )
}

fn observations(source: &HistorySource, recordings: &HashMap<u32, Recording>) -> Vec<Observation> {
    source
        .plays
        .iter()
        .map(|play| {
            (
                play.ordinal,
                play.content_id,
                recordings.get(&play.content_id).cloned(),
            )
        })
        .collect()
}

fn observed_slots(
    uuid: &str,
    observed: &[Observation],
    tracks: &[Option<String>],
) -> io::Result<Vec<(String, Option<String>, bool)>> {
    let mut fingerprint = blake3::Hasher::new();
    fingerprint.update(b"RBXport USB history occurrence v1");
    fingerprint.update(uuid.as_bytes());
    observed
        .iter()
        .zip(tracks)
        .map(|(observation, track)| {
            let encoded = serde_json::to_vec(observation).map_err(io::Error::other)?;
            fingerprint.update(&(encoded.len() as u64).to_le_bytes());
            fingerprint.update(&encoded);
            Ok((
                uuid_from_digest(fingerprint.finalize().to_hex().as_str()),
                observation.2.as_ref().and(track.as_ref()).cloned(),
                true,
            ))
        })
        .collect()
}

fn import_with_receipt(
    writer: &mut Writer,
    path: &Path,
    receipt: &Receipt,
    alternate_uuid: &str,
    slots: &mut [(String, Option<String>, bool)],
    mode: UsbHistoryWrite,
) -> Result<usize> {
    for (uuid, _, may_insert) in slots.iter_mut() {
        *may_insert = !receipt.issued.contains(uuid);
    }
    let mut attempt = None;
    let database_path = writer.library().location().master_db.clone();
    let count = writer.import_matched_usb_history(
        &receipt.display_name,
        &receipt.uuid,
        alternate_uuid,
        slots,
        mode,
        |before, written, additions, prior_parent| {
            let mut receipt = receipt.clone();
            receipt
                .issued
                .extend(additions.iter().map(|(uuid, _)| uuid.clone()));
            let pending = Attempt {
                before,
                written,
                database: collection_file(&database_path)?,
                prior_parent: prior_parent.map(|(id, counter)| (id.to_owned(), counter)),
                additions: additions.to_vec(),
                receipt,
            };
            save(&attempt_path(path), &pending)?;
            attempt = Some(pending);
            Ok(())
        },
    )?;
    if let Some(attempt) = attempt {
        save(path, &attempt.receipt)?;
        clear_attempt(path)?;
    }
    Ok(count)
}

fn attempt_path(path: &Path) -> PathBuf {
    path.with_extension("pending")
}

fn recover_attempt(writer: &Writer, path: &Path, expected_uuid: &str) -> Result<Option<Receipt>> {
    let receipt = read::<Receipt>(path)?;
    let Some(pending) = read::<Attempt>(&attempt_path(path))? else {
        return Ok(receipt);
    };
    if pending.receipt.uuid != expected_uuid
        || pending.written <= pending.before
        || pending.additions.is_empty()
        || pending
            .additions
            .iter()
            .any(|(uuid, _)| !pending.receipt.issued.contains(uuid))
        || receipt.as_ref().is_some_and(|prior| {
            prior.uuid != pending.receipt.uuid
                || prior.source != pending.receipt.source
                || prior.source_image != pending.receipt.source_image
                || !pending.receipt.issued.is_superset(&prior.issued)
                || !pending.receipt.observed.starts_with(&prior.observed)
        })
    {
        return Err(conflict());
    }
    if receipt.as_ref() == Some(&pending.receipt) {
        clear_attempt(path)?;
        return Ok(receipt);
    }

    let conn = writer.library().connection();
    let tx = conn.unchecked_transaction()?;
    let counter = writer.usb_history_update_count()?;
    let mut histories =
        tx.prepare("SELECT ID, Attribute, rb_local_usn FROM djmdHistory WHERE UUID=?1")?;
    let mut rows = histories.query([expected_uuid])?;
    let parent: Option<(String, Option<i64>)> = if let Some(row) = rows.next()? {
        let id = row.get(0)?;
        let kind: i64 = row.get(1)?;
        let revision = row.get(2)?;
        if kind != 0 || rows.next()?.is_some() {
            return Err(conflict());
        }
        Some((id, revision))
    } else {
        None
    };
    if counter >= pending.written {
        if let Some((id, _)) = &parent {
            let mut check = tx.prepare(
                "SELECT COUNT(*) FROM djmdSongHistory
                 WHERE HistoryID=?1 AND UUID=?2 AND ContentID=?3 AND rb_local_usn>=?4",
            )?;
            let mut complete = true;
            for (uuid, content) in &pending.additions {
                let count: i64 = check.query_row(
                    rusqlite::params![id, uuid, content, pending.written],
                    |row| row.get(0),
                )?;
                complete &= count == 1;
            }
            if complete {
                save(path, &pending.receipt)?;
                clear_attempt(path)?;
                return Ok(Some(pending.receipt));
            }
        }
    }

    let same_database = pending.database.is_some()
        && pending.database == collection_file(&writer.library().location().master_db)?;
    let rolled_back = if pending.prior_parent.is_some() {
        counter >= pending.before && pending.prior_parent == parent
    } else {
        parent.is_none() && counter == pending.before
    };
    if same_database && rolled_back {
        clear_attempt(path)?;
        Ok(receipt)
    } else {
        Err(conflict())
    }
}

fn clear_attempt(path: &Path) -> io::Result<()> {
    std::fs::remove_file(attempt_path(path))?;
    crate::durable::sync_dir(
        path.parent()
            .ok_or_else(|| io::Error::other("invalid USB history receipt path"))?,
    )
}

fn save(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
    write_receipt_bytes(path, &bytes)
}

/// Receipt paths contain full identity digests. Even below the default Windows
/// profile directory they can exceed `MAX_PATH`. tempfile's Win32 persist calls
/// need both sibling paths in extended-length form. Resolve the existing
/// directory only: the final entry must be atomically replaced, not followed.
fn write_receipt_bytes(path: &Path, bytes: &[u8]) -> io::Result<()> {
    #[cfg(windows)]
    let path = &{
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("invalid USB history receipt path"))?;
        let name = path
            .file_name()
            .ok_or_else(|| io::Error::other("invalid USB history receipt name"))?;
        std::fs::canonicalize(parent)?.join(name)
    };
    crate::durable::write(path, bytes)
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

fn source_key(source: &HistorySource) -> SourceKey {
    let format = match source.format {
        HistoryFormat::OneLibrary => 1,
        HistoryFormat::DeviceLibrary => 2,
    };
    (format, source.session_id)
}

fn history_source_digest((format, id): SourceKey) -> blake3::Hash {
    let mut hash = blake3::Hasher::new();
    hash.update(b"RBXport history source v1");
    hash.update(&[format]);
    hash.update(&id.to_le_bytes());
    hash.finalize()
}

fn seen_source(collection: &Path, volume: &str, key: (u8, i64)) -> PathBuf {
    collection
        .join("verified-sources")
        .join(volume)
        .join(history_source_digest(key).to_hex().as_str())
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

fn guard_seen(marker: Option<&Path>, uuid: &str) -> io::Result<bool> {
    marker.map_or(Ok(false), |path| guard_legacy(path, uuid))
}

fn check_legacy_guard(marker: &Path, expected: &str) -> Result<()> {
    match std::fs::read_to_string(marker) {
        Ok(uuid) if uuid != expected => Err(conflict()),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn guard_legacy(marker: &Path, uuid: &str) -> io::Result<bool> {
    if marker.try_exists()? {
        return Ok(false);
    }
    let folder = marker
        .parent()
        .ok_or_else(|| io::Error::other("invalid USB history marker path"))?;
    crate::durable::create_dir_all(folder)?;
    write_receipt_bytes(marker, uuid.as_bytes())?;
    Ok(true)
}

#[allow(
    clippy::too_many_arguments,
    reason = "preserve the scope of the device and native collection"
)]
pub(super) fn import_legacy(
    writer: &mut Writer,
    root: &Path,
    library: &Path,
    db_id: u64,
    mount: &str,
    volume: Option<&str>,
    session: &History,
    source: &HistorySource,
    tracks: &[String],
) -> Result<usize> {
    let (name, uuid) = legacy_key(mount, session);
    if db_id == 0 {
        return writer.import_usb_history(&name, &uuid, tracks);
    }
    let collection = collection_folder(root, library, db_id);
    let _lease = lock_collection(&collection)?;
    if let Some(volume) = volume {
        let volume = blake3::hash(volume.as_bytes()).to_hex();
        if seen_source(&collection, volume.as_str(), source_key(source)).try_exists()? {
            return Err(conflict());
        }
    }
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

fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|_| conflict()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic, reason = "disposable mount fixtures fail immediately on setup errors")]
mod tests {
    use super::*;

    #[test]
    fn long_receipt_paths_support_first_write_and_atomic_replacement() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp
            .path()
            .join("local-roaming-profile-for-this-test")
            .join("rbxport")
            .join("backups");
        let store = Store::new(
            &root,
            &temp.path().join("master.db"),
            12_345_678,
            Some("volume"),
            "epoch",
            "mount".into(),
        );
        let target = attempt_path(&store.receipt_path((1, 7)));
        let parent = target.parent().unwrap();
        std::fs::create_dir_all(parent).unwrap();
        assert!(target.as_os_str().len() > 260);
        save(&target, &"first").unwrap();
        assert_eq!(read::<String>(&target).unwrap().as_deref(), Some("first"));
        save(&target, &"second").unwrap();
        assert_eq!(read::<String>(&target).unwrap().as_deref(), Some("second"));
        assert_eq!(std::fs::read_dir(parent).unwrap().count(), 1);

        let seen = seen_source(
            &store.collection_folder,
            store.volume.as_deref().unwrap(),
            (1, 7),
        );
        assert!(guard_legacy(&seen, "marker").unwrap());
        assert!(!guard_legacy(&seen, "other").unwrap());
        assert_eq!(std::fs::read_to_string(seen).unwrap(), "marker");
    }

    #[test]
    fn a_renumbered_play_needs_the_managed_owner_recording_and_original_position() {
        let directory = tempfile::tempdir().unwrap();
        let store = || Store::new(directory.path(), &directory.path().join("master.db"),
            123, Some("fixture"), "epoch", "mount".into());
        let recording = Recording {
            path: "Contents/first.mp3".into(),
            master: Some((123, 9)),
            fallback: None,
        };
        let saved = [(Some(2), 1, Some(recording.clone()))];
        let renumbered = [(Some(2), 101, Some(recording.clone()))];
        assert!(store().matches_recorded_prefix(&renumbered, &saved));
        assert!(!store().unverified().matches_recorded_prefix(&renumbered, &saved));
        assert!(!store().matches_recorded_prefix(&[(Some(3), 101, Some(recording.clone()))], &saved));
        let replaced = Recording { path: "Contents/other.mp3".into(), ..recording.clone() };
        assert!(!store().matches_recorded_prefix(&[(Some(2), 101, Some(replaced))], &saved));
        let foreign = Recording { master: Some((456, 9)), ..recording };
        assert!(!store().matches_recorded_prefix(
            &[(Some(2), 101, Some(foreign.clone()))], &[(Some(2), 1, Some(foreign))],
        ));
    }
    use rbl_export::snapshot::HistoryPlay;

    #[test]
    #[allow(clippy::too_many_lines, reason = "the fixture compares each recovery outcome")]
    fn recovery_distinguishes_a_rolled_back_import_from_a_committed_one() {
        let temp = tempfile::tempdir().unwrap();
        let location = rbl_db::fixture::build(
            temp.path(),
            rbl_db::fixture::Shape {
                history_sessions: 0,
                ..Default::default()
            },
        )
        .unwrap();
        let database = collection_file(&location.master_db).unwrap();
        let mut writer = Writer::open(location, temp.path().join("backups")).unwrap();
        let path = temp.path().join("receipt.json");
        let uuid = "d840300f-3814-823f-8d3a-17384759c3d0";
        let slot = "bd3b4487-d31c-8c63-8ec8-4a7f697eccb0";
        let tracks = [(slot.to_owned(), Some(rbl_db::fixture::track_id(0)), true)];
        let receipt = Receipt {
            source: (1, 7),
            display_name: "Partial (USB fixture)".into(),
            uuid: uuid.into(),
            observed: vec![(Some(1), 1, None)],
            issued: BTreeSet::from([slot.to_owned()]),
            original_legacy_uuid: None,
            source_image: None,
        };
        let record = |before,
                      written,
                      additions: &[(String, String)],
                      parent: Option<(&str, Option<i64>)>| {
            save(
                &attempt_path(&path),
                &Attempt {
                    before,
                    written,
                    database: database.clone(),
                    prior_parent: parent.map(|(id, counter)| (id.to_owned(), counter)),
                    additions: additions.to_vec(),
                    receipt: receipt.clone(),
                },
            )
        };
        let prior = writer.usb_history_update_count().unwrap();
        let stopped = writer.import_matched_usb_history(
            &receipt.display_name,
            uuid,
            "legacy",
            &tracks,
            UsbHistoryWrite::Create,
            |before, written, additions, parent| {
                record(before, written, additions, parent)?;
                Err(io::Error::other("interrupted before native commit").into())
            },
        );
        assert!(stopped.is_err());
        assert_eq!(writer.usb_history_update_count().unwrap(), prior);
        assert!(attempt_path(&path).is_file());
        let mut replaced = read::<Attempt>(&attempt_path(&path)).unwrap().unwrap();
        let other = tempfile::NamedTempFile::new_in(temp.path()).unwrap();
        replaced.database = collection_file(other.path()).unwrap();
        save(&attempt_path(&path), &replaced).unwrap();
        assert!(matches!(
            recover_attempt(&writer, &path, uuid),
            Err(DbError::Conflict(_))
        ));
        replaced.database.clone_from(&database);
        save(&attempt_path(&path), &replaced).unwrap();
        assert!(recover_attempt(&writer, &path, uuid).unwrap().is_none());
        assert!(!attempt_path(&path).exists());

        assert_eq!(
            writer
                .import_matched_usb_history(
                    &receipt.display_name,
                    uuid,
                    "legacy",
                    &tracks,
                    UsbHistoryWrite::Create,
                    |before, written, additions, parent| record(before, written, additions, parent)
                        .map_err(Into::into),
                )
                .unwrap(),
            1
        );
        assert!(writer.usb_history_update_count().unwrap() > prior);
        assert!(!path.exists());
        assert!(recover_attempt(&writer, &path, uuid)
            .unwrap()
            .is_some_and(|found| found == receipt));
        assert!(!attempt_path(&path).exists());
        assert_eq!(
            writer
                .import_matched_usb_history(
                    &receipt.display_name,
                    uuid,
                    "legacy",
                    &tracks,
                    UsbHistoryWrite::Existing,
                    |_, _, _, _| panic!("unchanged retry must not start a second native commit"),
                )
                .unwrap(),
            0
        );
        let missing = "0ad46337-4157-83c6-8e49-7405adcc82fb".to_owned();
        let mut unresolved = receipt.clone();
        unresolved.issued.insert(missing.clone());
        save(
            &attempt_path(&path),
            &Attempt {
                before: prior,
                written: writer.usb_history_update_count().unwrap(),
                database: database.clone(),
                prior_parent: None,
                additions: vec![(missing, rbl_db::fixture::track_id(1))],
                receipt: unresolved,
            },
        )
        .unwrap();
        assert!(matches!(
            recover_attempt(&writer, &path, uuid),
            Err(DbError::Conflict(_))
        ));
        assert!(
            attempt_path(&path).is_file(),
            "an unrelated counter advance cannot settle the attempt"
        );
        assert!(read::<Receipt>(&path)
            .unwrap()
            .is_some_and(|found| found == receipt));
        clear_attempt(&path).unwrap();

        // An unrelated library edit advances the global counter, but an
        // interrupted backfill leaves the existing history revision intact.
        let another = "a65c271c-9d50-8f2c-8724-5a750a330d5a".to_owned();
        let mut extended = receipt.clone();
        extended.issued.insert(another.clone());
        let mut more = tracks.to_vec();
        more.push((another, Some(rbl_db::fixture::track_id(1)), true));
        let current = writer.usb_history_update_count().unwrap();
        let stopped = writer.import_matched_usb_history(
            &receipt.display_name,
            uuid,
            "legacy",
            &more,
            UsbHistoryWrite::Existing,
            |before, written, additions, parent| {
                save(
                    &attempt_path(&path),
                    &Attempt {
                        before,
                        written,
                        database: database.clone(),
                        prior_parent: parent.map(|(id, usn)| (id.to_owned(), usn)),
                        additions: additions.to_vec(),
                        receipt: extended.clone(),
                    },
                )?;
                Err(io::Error::other("interrupted backfill before commit").into())
            },
        );
        assert!(stopped.is_err());
        writer.record_play(&rbl_db::fixture::track_id(2)).unwrap();
        assert!(writer.usb_history_update_count().unwrap() > current);
        assert!(recover_attempt(&writer, &path, uuid)
            .unwrap()
            .is_some_and(|found| found == receipt));
        assert!(!attempt_path(&path).exists());
    }

    /// #581: a stock or older stick keys its lineage on the stick, the history
    /// number and the ordered rows, never on the name, and an interrupted
    /// import neither doubles the plays nor the counts.
    #[test]
    fn unverified_lineage_retries_once_after_a_commit_or_a_rollback() {
        let temp = tempfile::tempdir().unwrap();
        let location = rbl_db::fixture::build(
            temp.path(),
            rbl_db::fixture::Shape { history_sessions: 0, ..Default::default() },
        )
        .unwrap();
        let root = temp.path().join("backups");
        let mut writer = Writer::open(location.clone(), root.clone()).unwrap();
        let db_id = rbl_db::export_info::db_id(writer.library().connection()).unwrap();
        let store = Store::new(
            &root, &location.master_db, db_id, Some("stock stick"),
            &unverified_epoch("stock stick"), "mount".into(),
        )
        .unverified();
        let session = |name: &str| History {
            id: 7, parent: 0, name: name.into(), folder: false, sequence: 7, tracks: vec![1, 2],
        };
        let source = HistorySource {
            format: HistoryFormat::OneLibrary,
            session_id: 7,
            plays: [1, 2].iter().enumerate().map(|(index, &content_id)| HistoryPlay {
                ordinal: Some(i64::try_from(index).unwrap() + 1),
                content_id,
            }).collect(),
        };
        let recordings = (1..=2)
            .map(|id| (id, Recording {
                path: format!("Contents/{id}.mp3"),
                master: Some((db_id, u64::from(id))),
                fallback: None,
            }))
            .collect::<HashMap<_, _>>();
        let tracks = [Some(rbl_db::fixture::track_id(0)), Some(rbl_db::fixture::track_id(1))];
        let count = |writer: &Writer, id: &str| -> i64 {
            writer.library().connection().query_row(
                "SELECT COALESCE(DJPlayCount, 0) FROM djmdContent WHERE ID=?1", [id], |row| row.get(0),
            ).unwrap()
        };
        let plays = |writer: &Writer| -> i64 {
            writer.library().connection().query_row(
                "SELECT COUNT(*) FROM djmdSongHistory WHERE rb_local_deleted=0", [], |row| row.get(0),
            ).unwrap()
        };
        let baseline = [count(&writer, tracks[0].as_ref().unwrap()), count(&writer, tracks[1].as_ref().unwrap())];
        let key = source_key(&source);
        let (uuid, _) = store.source_identity(key);
        let path = store.receipt_path(key);
        let observed = observations(&source, &recordings);
        let slots = observed_slots(&uuid, &observed, &tracks).unwrap();
        let additions: Vec<_> = slots.iter()
            .map(|(slot, track, _)| (slot.clone(), track.clone().unwrap()))
            .collect();
        let receipt = Receipt {
            source: key,
            display_name: String::new(),
            uuid: uuid.clone(),
            observed,
            issued: additions.iter().map(|(slot, _)| slot.clone()).collect(),
            original_legacy_uuid: None,
            source_image: None,
        };
        let pending = |before: i64, written: i64| Attempt {
            before,
            written,
            database: collection_file(&location.master_db).unwrap(),
            prior_parent: None,
            additions: additions.clone(),
            receipt: receipt.clone(),
        };
        std::fs::create_dir_all(&store.folder).unwrap();

        // Rollback: the attempt was recorded and the native write never
        // committed. The retry must write the session once.
        let counter = writer.usb_history_update_count().unwrap();
        save(&attempt_path(&path), &pending(counter, counter + 1)).unwrap();
        assert_eq!(store.import(&mut writer, &session("Night"), &source, &recordings, &[], &tracks).unwrap(), 2);
        assert_eq!(plays(&writer), 2);
        assert_eq!([count(&writer, tracks[0].as_ref().unwrap()), count(&writer, tracks[1].as_ref().unwrap())],
            [baseline[0] + 1, baseline[1] + 1]);
        assert!(!attempt_path(&path).exists());

        // Commit: the native write landed but the receipt did not. The retry
        // settles the attempt and neither inserts nor counts again, even
        // under a new name.
        let saved: Receipt = read(&path).unwrap().unwrap();
        std::fs::remove_file(&path).unwrap();
        let after = writer.usb_history_update_count().unwrap();
        save(&attempt_path(&path), &pending(counter, after)).unwrap();
        assert_eq!(store.import(&mut writer, &session("Night, renamed"), &source, &recordings, &[], &tracks).unwrap(), 0);
        assert_eq!(read::<Receipt>(&path).unwrap().unwrap().issued, saved.issued);
        assert!(!attempt_path(&path).exists());
        assert_eq!(plays(&writer), 2);
        assert_eq!([count(&writer, tracks[0].as_ref().unwrap()), count(&writer, tracks[1].as_ref().unwrap())],
            [baseline[0] + 1, baseline[1] + 1]);
    }

    /// #581: a receipt-less earlier import is tied to a session only by its
    /// ordered plays (and a same name for an extension), never by name alone.
    #[test]
    fn unverified_lineage_refuses_only_on_ordered_row_evidence() {
        const A: &str = "00000000-0000-4000-8000-00000000000a";
        const D: &str = "00000000-0000-4000-8000-00000000000d";

        let temp = tempfile::tempdir().unwrap();
        let location = rbl_db::fixture::build(
            temp.path(),
            rbl_db::fixture::Shape { history_sessions: 0, tracks: 4, ..Default::default() },
        )
        .unwrap();
        let root = temp.path().join("backups");
        let mut writer = Writer::open(location.clone(), root.clone()).unwrap();
        let db_id = rbl_db::export_info::db_id(writer.library().connection()).unwrap();
        let ids: Vec<String> = (0..4).map(rbl_db::fixture::track_id).collect();
        let recordings = (1..=4u32)
            .map(|id| (id, Recording {
                path: format!("Contents/{id}.mp3"),
                master: Some((db_id, u64::from(id))),
                fallback: None,
            }))
            .collect::<HashMap<_, _>>();
        let attempt = |writer: &mut Writer, volume: &str, number: i64, name: &str, rows: &[u32]| {
            let store = Store::new(
                &root, &location.master_db, db_id, Some(volume), &unverified_epoch(volume), format!("mount {volume}"),
            ).unverified();
            let session = History { id: number, parent: 0, name: name.into(), folder: false, sequence: number, tracks: rows.to_vec() };
            let source = HistorySource {
                format: HistoryFormat::OneLibrary,
                session_id: number,
                plays: rows.iter().enumerate().map(|(index, &content_id)| HistoryPlay {
                    ordinal: Some(i64::try_from(index).unwrap() + 1),
                    content_id,
                }).collect(),
            };
            let tracks: Vec<_> = rows.iter().map(|&row| Some(ids[row as usize - 1].clone())).collect();
            store.import(writer, &session, &source, &recordings, &[], &tracks)
        };
        let earlier = |writer: &mut Writer, name: &str, uuid: &str, rows: &[u32], deleted: bool| {
            let tracks: Vec<_> = rows.iter().map(|&row| ids[row as usize - 1].clone()).collect();
            writer.import_usb_history(name, uuid, &tracks).unwrap();
            if deleted {
                writer.library().connection().execute(
                    "UPDATE djmdHistory SET rb_local_deleted=1 WHERE UUID=?1", [uuid],
                ).unwrap();
            }
        };
        let live = |writer: &Writer| -> i64 {
            writer.library().connection().query_row(
                "SELECT COUNT(*) FROM djmdSongHistory WHERE rb_local_deleted=0", [], |row| row.get(0),
            ).unwrap()
        };
        let played = |writer: &Writer, index: usize| -> i64 {
            writer.library().connection().query_row(
                "SELECT COALESCE(DJPlayCount, 0) FROM djmdContent WHERE ID=?1", [&ids[index]], |row| row.get(0),
            ).unwrap()
        };

        // Stick A imported "HISTORY 001" (tracks 1,2) with an older build.
        earlier(&mut writer, "HISTORY 001 (USB 00000a)", A, &[1, 2], false);
        assert_eq!(live(&writer), 2);
        let base = played(&writer, 2);

        // Stick B, another persistent volume, has an unrelated session of the
        // same name: it is imported and counted, not refused by name.
        assert_eq!(attempt(&mut writer, "stick B", 1, "HISTORY 001", &[3, 4]).unwrap(), 2);
        assert_eq!(live(&writer), 4);
        assert_eq!(played(&writer, 2), base + 1);

        // Another volume with a different session sharing only A's first play
        // is an extension of A's by name, so it stays on the stick.
        assert!(matches!(attempt(&mut writer, "stick C", 1, "HISTORY 001", &[1, 2, 3]), Err(DbError::Conflict(_))));
        assert_eq!(live(&writer), 4);

        // The same ordered plays under a new name, a repeat, or a reused number
        // with the same rows is the earlier import: nothing is added or counted.
        let counts = [played(&writer, 0), played(&writer, 1)];
        assert_eq!(attempt(&mut writer, "stick A", 1, "Renamed", &[1, 2]).unwrap(), 0);
        assert_eq!(attempt(&mut writer, "stick A", 9, "HISTORY 001", &[1, 2]).unwrap(), 0);
        assert_eq!([played(&writer, 0), played(&writer, 1)], counts);
        assert_eq!(live(&writer), 4);

        // A reused number with different rows is a new session.
        assert_eq!(attempt(&mut writer, "stick A", 1, "Next", &[2, 4]).unwrap(), 2);
        assert_eq!(live(&writer), 6);

        // A soft-deleted earlier import with other rows is no evidence...
        earlier(&mut writer, "Gone (USB 00000d)", D, &[3], true);
        assert_eq!(attempt(&mut writer, "stick D", 1, "Gone", &[4, 1]).unwrap(), 2);
        // ...but the same rows are the removed import, and are not brought back.
        let before = live(&writer);
        assert_eq!(attempt(&mut writer, "stick D", 2, "Gone again", &[3]).unwrap(), 0);
        assert_eq!(live(&writer), before);
    }

    #[test]
    #[allow(clippy::too_many_lines, reason = "one fixture follows receipts through the remount sequence")]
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
            Some("same volume"),
            "verified epoch",
            "old mount".into(),
        );
        let after = Store::new(
            &root,
            &location.master_db,
            db_id,
            Some("same volume"),
            "verified epoch",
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
        let conn = writer.library().connection();
        conn.execute("UPDATE djmdContent SET DJPlayCount=65534 WHERE ID=?1", [&tracks[0]])
            .unwrap();
        conn.execute("UPDATE djmdContent SET DJPlayCount=65536 WHERE ID=?1", [&tracks[1]])
            .unwrap();
        let counts = |writer: &Writer| {
            [&tracks[0], &tracks[1]].map(|id| {
                writer
                    .library()
                    .connection()
                    .query_row("SELECT DJPlayCount FROM djmdContent WHERE ID=?1", [id], |row| {
                        row.get::<_, i64>(0)
                    })
                    .unwrap()
            })
        };
        let complete = tracks.each_ref().map(|track| Some(track.clone()));
        let partial = [complete[0].clone(), None, complete[2].clone()];
        assert_eq!(
            before
                .import(&mut writer, &session, &source, &recordings, &[], &partial)
                .unwrap(),
            2
        );
        assert_eq!(counts(&writer), [65535, 65536]);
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
                .import(&mut writer, &session, &source, &recordings, &[], &partial)
                .unwrap(),
            0
        );
        let mut reassigned = recordings.clone();
        reassigned.get_mut(&2).unwrap().fallback = Some((10003, "/different.mp3".to_owned()));
        assert!(matches!(
            after.import(&mut writer, &session, &source, &reassigned, &[], &complete),
            Err(DbError::Conflict(_))
        ));
        assert_eq!(
            after
                .import(&mut writer, &session, &source, &recordings, &[], &complete)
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
                .import(&mut writer, &session, &source, &recordings, &[], &complete)
                .unwrap(),
            0
        );
        assert_eq!(plays(&writer), filled);
        let unknown = Store::new(
            &root,
            &location.master_db,
            db_id,
            None,
            "verified epoch",
            "mount without platform id".into(),
        );
        assert_eq!(
            unknown
                .import(&mut writer, &session, &source, &recordings, &[], &complete)
                .unwrap(),
            0
        );
        assert_eq!(plays(&writer), filled);

        let mut renamed = session.clone();
        renamed.name = "Renamed history".into();
        assert_eq!(
            after
                .import(&mut writer, &renamed, &source, &recordings, &[], &complete)
                .unwrap(),
            0
        );
        assert!(matches!(
            import_legacy(
                &mut writer,
                &root,
                &location.master_db,
                db_id,
                "an unseen mount",
                Some("same volume"),
                &renamed,
                &source,
                &tracks
            ),
            Err(DbError::Conflict(_))
        ));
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
            session_id: 29,
            plays: source.plays.clone(),
        };
        assert!(matches!(
            before.import(
                &mut writer,
                &session,
                &switched_catalog,
                &recordings,
                &[],
                &complete
            ),
            Err(DbError::Conflict(_))
        ));
        let aliases = [(&switched_catalog, &recordings)];
        assert_eq!(
            before
                .import(
                    &mut writer,
                    &session,
                    &source,
                    &recordings,
                    &aliases,
                    &complete
                )
                .unwrap(),
            0,
        );
        let remounted_alias = Store::new(
            &root,
            &location.master_db,
            db_id,
            Some("same volume"),
            "verified epoch",
            "third mount".into(),
        );
        let alias_repeat = |writer: &mut Writer, recordings| {
            remounted_alias.import(
                writer,
                &session,
                &switched_catalog,
                recordings,
                &[],
                &complete,
            )
        };
        assert_eq!(alias_repeat(&mut writer, &recordings).unwrap(), 0);
        assert_eq!(plays(&writer), filled);
        assert_eq!(counts(&writer), [65535, 65536]);
        assert!(matches!(
            alias_repeat(&mut writer, &reassigned),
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
                    Some("same volume"),
                    &session,
                    &source,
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
                &[],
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
            after.import(
                &mut writer,
                &session,
                &changed_source,
                &recordings,
                &[],
                &longer
            ),
            Err(DbError::Conflict(_))
        ));
        assert!(matches!(
            before.import(
                &mut writer,
                &session,
                &changed_source,
                &recordings,
                &[],
                &longer
            ),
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
                .import(&mut writer, &session, &source, &recordings, &[], &complete)
                .unwrap(),
            0
        );
        assert_eq!(alias_repeat(&mut writer, &recordings).unwrap(), 0);
        let counts = writer
            .library()
            .connection()
            .query_row(
                "SELECT COUNT(*), SUM(rb_local_deleted) FROM djmdHistory",
                [],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )
            .unwrap();
        assert_eq!(counts, (1, 1));
        let other = Store::new(
            &root,
            &location.master_db,
            db_id,
            Some("other volume"),
            "different individually verified export",
            "old mount".into(),
        );
        assert_eq!(
            other
                .import(&mut writer, &session, &source, &recordings, &[], &complete)
                .unwrap(),
            3
        );

        let reverse = Store::new(
            &root,
            &location.master_db,
            db_id,
            None,
            "reverse switch epoch",
            "device only".into(),
        );
        assert_eq!(
            reverse
                .import(
                    &mut writer,
                    &session,
                    &switched_catalog,
                    &recordings,
                    &[],
                    &partial
                )
                .unwrap(),
            2,
        );
        let dual = Store::new(
            &root,
            &location.master_db,
            db_id,
            None,
            "reverse switch epoch",
            "both catalogs".into(),
        );
        assert_eq!(
            dual.import(
                &mut writer,
                &session,
                &source,
                &recordings,
                &aliases,
                &complete
            )
            .unwrap(),
            1,
        );
        let reverse_remount = Store::new(
            &root,
            &location.master_db,
            db_id,
            None,
            "reverse switch epoch",
            "one only".into(),
        );
        let count_before_switch = plays(&writer).len();
        assert_eq!(
            reverse_remount
                .import(&mut writer, &session, &source, &recordings, &[], &complete)
                .unwrap(),
            0,
        );
        assert_eq!(plays(&writer).len(), count_before_switch);

        let continuing = Store::new(
            &root,
            &location.master_db,
            db_id,
            None,
            "continuing epoch",
            "continuing mount".into(),
        );
        assert_eq!(
            continuing
                .import(&mut writer, &session, &source, &recordings, &[], &complete)
                .unwrap(),
            3,
        );
        let initial = plays(&writer);
        let detached = Store::new(
            &root,
            &location.master_db,
            db_id,
            None,
            "continuing epoch",
            "another mount".into(),
        );
        assert!(matches!(
            detached.import(
                &mut writer,
                &session,
                &changed_source,
                &recordings,
                &[],
                &longer
            ),
            Err(DbError::Conflict(_))
        ));
        assert_eq!(plays(&writer), initial);
        assert_eq!(
            continuing
                .import(
                    &mut writer,
                    &session,
                    &changed_source,
                    &recordings,
                    &[],
                    &longer
                )
                .unwrap(),
            1,
        );
        assert_eq!(
            continuing
                .import(
                    &mut writer,
                    &session,
                    &changed_source,
                    &recordings,
                    &[],
                    &longer
                )
                .unwrap(),
            0,
        );
        assert_eq!(plays(&writer).len(), initial.len() + 1);

        let legacy_first = Store::new(
            &root,
            &location.master_db,
            db_id,
            None,
            "dual continuing epoch",
            "dual mount".into(),
        );
        let mut original_legacy = HistorySource {
            format: HistoryFormat::DeviceLibrary,
            session_id: source.session_id,
            plays: source.plays.clone(),
        };
        assert_eq!(
            legacy_first
                .import(
                    &mut writer,
                    &session,
                    &original_legacy,
                    &recordings,
                    &[],
                    &complete
                )
                .unwrap(),
            3,
        );
        let legacy_receipt = source_key(&original_legacy);
        original_legacy.plays.clone_from(&changed_source.plays);
        let dual_extended = [(&original_legacy, &recordings)];
        assert_eq!(
            legacy_first
                .import(
                    &mut writer,
                    &session,
                    &changed_source,
                    &recordings,
                    &dual_extended,
                    &longer
                )
                .unwrap(),
            1,
        );
        let (uuid, _) = legacy_first.source_identity(legacy_receipt);
        let id: String = writer
            .library()
            .connection()
            .query_row("SELECT ID FROM djmdHistory WHERE UUID=?1", [&uuid], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(
            writer.remove_from_history(&id, &tracks[1..2]).unwrap().rows,
            1
        );
        let edited = plays(&writer);
        original_legacy.plays.push(HistoryPlay {
            ordinal: Some(5),
            content_id: 3,
        });
        changed_source.plays.clone_from(&original_legacy.plays);
        longer.push(Some(rbl_db::fixture::track_id(2)));
        let dual_grown = [(&original_legacy, &recordings)];
        assert!(matches!(
            legacy_first.import(
                &mut writer,
                &session,
                &changed_source,
                &recordings,
                &dual_grown,
                &longer
            ),
            Err(DbError::Conflict(_))
        ));
        assert_eq!(plays(&writer), edited);

        let mut old_legacy = HistorySource {
            format: HistoryFormat::DeviceLibrary,
            session_id: source.session_id,
            plays: source.plays.clone(),
        };
        let first_catalog = Store::new(
            &root,
            &location.master_db,
            db_id,
            None,
            "different mount epoch",
            "first mount".into(),
        );
        assert_eq!(
            first_catalog
                .import(
                    &mut writer,
                    &session,
                    &old_legacy,
                    &recordings,
                    &[],
                    &complete
                )
                .unwrap(),
            3,
        );
        let later_catalog = Store::new(
            &root,
            &location.master_db,
            db_id,
            None,
            "different mount epoch",
            "later mount".into(),
        );
        let mut unrelated = HistorySource {
            format: HistoryFormat::OneLibrary,
            session_id: source.session_id,
            plays: source.plays.clone(),
        };
        unrelated.plays[1].content_id = 3;
        old_legacy.plays.clone_from(&unrelated.plays);
        let changed_pair = [(&old_legacy, &recordings)];
        let wrong = [
            complete[0].clone(),
            Some(rbl_db::fixture::track_id(2)),
            complete[2].clone(),
        ];
        assert!(matches!(
            later_catalog.import(
                &mut writer,
                &session,
                &unrelated,
                &recordings,
                &changed_pair,
                &wrong
            ),
            Err(DbError::Conflict(_))
        ));
        assert!(!later_catalog.alias_path(source_key(&source)).exists());
        old_legacy.plays.clone_from(&changed_source.plays);
        let later_both = [(&old_legacy, &recordings)];
        assert!(matches!(
            later_catalog.import(
                &mut writer,
                &session,
                &changed_source,
                &recordings,
                &later_both,
                &longer
            ),
            Err(DbError::Conflict(_))
        ));
        assert_eq!(
            later_catalog
                .import(&mut writer, &session, &source, &recordings, &[], &complete)
                .unwrap(),
            0,
        );

        let (legacy_name, legacy_uuid) = legacy_key("reused mount", &session);
        assert_eq!(
            writer
                .import_usb_history(&legacy_name, &legacy_uuid, &tracks[..1])
                .unwrap(),
            1
        );
        let fresh = Store::new(
            &root,
            &location.master_db,
            db_id,
            None,
            "another fresh epoch",
            "reused mount".into(),
        );
        assert!(matches!(
            fresh.import(&mut writer, &session, &source, &recordings, &[], &partial),
            Err(DbError::Conflict(_))
        ));
        assert_eq!(
            fresh
                .import(&mut writer, &session, &source, &recordings, &[], &complete)
                .unwrap(),
            2,
        );
        assert!(!fresh.receipt_path(source_key(&source)).exists());
        let count: i64 = writer.library().connection().query_row(
            "SELECT COUNT(*) FROM djmdSongHistory AS play JOIN djmdHistory AS history ON history.ID=play.HistoryID WHERE history.UUID=?1",
            [&legacy_uuid], |row| row.get(0),
        ).unwrap();
        assert_eq!(count, 3);
    }
}
