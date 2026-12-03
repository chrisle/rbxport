//! A read-only dry run of the recovery a sync would start with.
//!
//! Recovery replays, rolls back or sets aside an interrupted publication, and
//! which catalog it leaves depends on the journal's markers, its previous,
//! staged and published generations, a verification still owed, files another
//! writer changed, missing images, a malformed journal, SQLite companions and
//! the spelling of the paths. Predicting that with a second, hand-written
//! rule set would disagree with recovery sooner or later, so this does not
//! predict: it runs [`crate::recover_checked`] itself, on a private copy.
//!
//! The copy sits in the temp directory and holds the journal and every file
//! the journal can touch (the whole device when a verification is owed or the
//! legacy recovery is pending, since those read more). The device is only
//! read: nothing is created, locked, renamed or written on it. When a
//! verification is owed or the legacy recovery is pending, every file is
//! copied byte for byte, because the verification parses the ANLZ files and
//! hashes the R1 manifest files. Otherwise bulk files that no decision of
//! recovery reads the bytes of are stood in for by sparse files of the same
//! length and modification time; whatever changed after the publication
//! began, and every catalog, is copied byte for byte.

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Component, Path, PathBuf},
    time::{Duration, SystemTime},
};

use crate::{export_root_name_with, snapshot, SourceMyTag, PUBLICATION};

/// Above this a file that recovery never compares byte for byte is a stand-in.
const BULK: u64 = 4 << 20;

/// The My Tags of the catalog the device would hold once the next recovery
/// had run, or `None` when it would hold no `exportLibrary.db`. Nothing on
/// `destination` is changed. An error means the outcome could not be worked
/// out, and the caller must not go on to recover.
pub(crate) fn settled_my_tags(destination: &Path) -> crate::Result<Option<Vec<SourceMyTag>>> {
    if destination.join(PUBLICATION).symlink_metadata().is_err() {
        return live_my_tags(destination);
    }
    let replica = tempfile::tempdir()?;
    replicate(destination, replica.path())?;
    // The same function the sync runs; its error is what the sync will meet,
    // and the replica is left as the device would be at that point.
    let outcome = crate::recover_checked(replica.path(), None);
    if let Err(error) = &outcome {
        tracing::debug!(%error, "the dry-run recovery stopped; checking the catalog it left");
    }
    live_my_tags(replica.path())
}

fn live_my_tags(root: &Path) -> crate::Result<Option<Vec<SourceMyTag>>> {
    let name = export_root_name_with(root, None)?;
    snapshot::my_tags_read_only(&root.join(name).join("rekordbox/exportLibrary.db"))
}

#[derive(serde::Deserialize)]
struct Named {
    path: PathBuf,
}

fn is_plain(path: &Path) -> bool {
    !path.as_os_str().is_empty() && path.components().all(|part| matches!(part, Component::Normal(_)))
}

struct Replica<'a> {
    source: &'a Path,
    scratch: &'a Path,
    /// When another writer's change would be told from the publication's own.
    since: Option<SystemTime>,
    everything_exact: bool,
}

fn replicate(source: &Path, scratch: &Path) -> io::Result<()> {
    let journal = source.join(PUBLICATION);
    let since = fs::metadata(journal.join("publication.json")).and_then(|m| m.modified()).ok()
        .and_then(|modified| modified.checked_add(Duration::from_secs(2)));
    let legacy = crate::legacy_recovery::pending(source);
    let whole = legacy || rbl_core::durable::Publication::validation_pending(source, PUBLICATION);
    // A verification owed parses every ANLZ file and hashes the R1 manifest
    // files, so whenever one is owed (or the legacy recovery reads more) every
    // byte of the device is copied: a stand-in would change its outcome.
    let copy = Replica { source, scratch, since, everything_exact: whole };
    copy.tree(&journal)?;
    if whole {
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            if entry.file_name() != PUBLICATION {
                copy.tree(&entry.path())?;
            }
        }
        return Ok(());
    }
    // What the journal names, in the spelling it records and in NFC.
    let mut wanted: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = fs::read(journal.join("publication.json")).map_err(drop).and_then(|bytes| serde_json::from_slice::<Vec<Named>>(&bytes).map_err(drop)) {
        for entry in entries {
            if is_plain(&entry.path) {
                wanted.push(rbl_core::durable::nfc_path(&entry.path));
                wanted.push(entry.path);
            }
        }
    }
    if let Ok(bytes) = fs::read(journal.join(".moves.json")) {
        if let Ok(moves) = serde_json::from_slice::<BTreeMap<PathBuf, PathBuf>>(&bytes) {
            for (to, from) in moves {
                for path in [to, from] {
                    if is_plain(&path) { wanted.push(rbl_core::durable::nfc_path(&path)); wanted.push(path); }
                }
            }
        }
    }
    // What decides the root's name and which catalog is read afterwards.
    for root in ["PIONEER", ".PIONEER"] {
        for file in ["rekordbox/export.pdb", "rekordbox/exportLibrary.db", "rekordbox/exportLibrary.db-wal", "rekordbox/exportLibrary.db-shm", "DEVSETTING.DAT"] {
            wanted.push(Path::new(root).join(file));
        }
    }
    wanted.sort();
    wanted.dedup();
    for relative in wanted {
        copy.live(&relative)?;
    }
    Ok(())
}

impl Replica<'_> {
    /// One file the journal may publish over, remove or restore; a directory
    /// there is kept as one, since recovery refuses it.
    fn live(&self, relative: &Path) -> io::Result<()> {
        let from = self.source.join(relative);
        match fs::symlink_metadata(&from) {
            Ok(meta) if meta.is_dir() => fs::create_dir_all(self.scratch.join(relative)),
            Ok(meta) if meta.is_file() => self.file(&from, &self.scratch.join(relative), relative, &meta),
            Ok(_) => Ok(()),
            Err(error) if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// `from` and everything under it, to the same relative place.
    fn tree(&self, from: &Path) -> io::Result<()> {
        let relative = from.strip_prefix(self.source).map_err(io::Error::other)?;
        let meta = match fs::symlink_metadata(from) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        if meta.is_dir() {
            fs::create_dir_all(self.scratch.join(relative))?;
            for entry in fs::read_dir(from)? {
                self.tree(&entry?.path())?;
            }
            Ok(())
        } else if meta.is_file() {
            self.file(from, &self.scratch.join(relative), relative, &meta)
        } else {
            Ok(())
        }
    }

    /// The device path a file stands for: a journal's image, previous, sealed
    /// or rejected file answers to the file it was or will be published as.
    fn published_name(relative: &Path) -> &Path {
        let Ok(inside) = relative.strip_prefix(PUBLICATION) else { return relative };
        let mut parts = inside.components();
        match parts.next() {
            Some(Component::Normal(first)) if matches!(first.to_str(), Some(".previous" | ".sealed" | ".rejected")) => parts.as_path(),
            _ => inside,
        }
    }

    fn file(&self, from: &Path, to: &Path, relative: &Path, meta: &fs::Metadata) -> io::Result<()> {
        if let Some(parent) = to.parent() { fs::create_dir_all(parent)?; }
        let modified = meta.modified()?;
        let name = relative.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let catalog = name.starts_with("exportLibrary.db") || name.starts_with("export.pdb") || relative.extension().is_some_and(|e| e.eq_ignore_ascii_case("json")) || name.starts_with('.');
        let changed = self.since.is_some_and(|since| {
            let name = Self::published_name(relative);
            let live = self.source.join(name);
            fs::metadata(&live).and_then(|m| m.modified()).is_ok_and(|live| live > since)
        });
        if meta.len() > BULK && !catalog && !changed && !self.everything_exact {
            let stand_in = fs::File::create(to)?;
            stand_in.set_len(meta.len())?;
            stand_in.set_modified(modified)?;
        } else {
            fs::copy(from, to)?;
            fs::OpenOptions::new().write(true).open(to)?.set_modified(modified)?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::pedantic, clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn large(root: &Path) -> PathBuf {
        let file = root.join("PIONEER/USBANLZ/P000/00000001/ANLZ0000.DAT");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let bytes: Vec<u8> = (0..(BULK + 4096)).map(|i| (i % 251) as u8 + 1).collect();
        fs::write(&file, bytes).unwrap();
        file
    }

    fn replica(source: &Path) -> tempfile::TempDir {
        let scratch = tempfile::tempdir().unwrap();
        replicate(source, scratch.path()).unwrap();
        scratch
    }

    /// Verification reads every byte of the analysis and manifest files, so a
    /// stick that owes one is copied exactly, whatever the size.
    #[test]
    fn a_large_file_is_copied_byte_for_byte_while_a_verification_is_owed() {
        let device = tempfile::tempdir().unwrap();
        let file = large(device.path());
        fs::create_dir_all(device.path().join(PUBLICATION)).unwrap();
        fs::write(device.path().join(PUBLICATION).join("publication.json"), b"[]").unwrap();
        fs::write(device.path().join(PUBLICATION).join(".verification-required"), b"1").unwrap();
        let copy = replica(device.path());
        let relative = file.strip_prefix(device.path()).unwrap();
        assert_eq!(fs::read(copy.path().join(relative)).unwrap(), fs::read(&file).unwrap());
    }

    /// Where no verification is owed recovery never reads such a file, so the
    /// copy keeps only its length and modification time.
    #[test]
    fn a_large_file_recovery_never_reads_is_a_stand_in_when_no_verification_is_owed() {
        let device = tempfile::tempdir().unwrap();
        let file = large(device.path());
        fs::create_dir_all(device.path().join(PUBLICATION)).unwrap();
        let relative = file.strip_prefix(device.path()).unwrap();
        let entries = serde_json::json!([{"path": relative, "present": true, "had_target": true, "exact": true}]);
        fs::write(device.path().join(PUBLICATION).join("publication.json"), serde_json::to_vec(&entries).unwrap()).unwrap();
        let copy = replica(device.path());
        let stand_in = fs::read(copy.path().join(relative)).unwrap();
        assert_eq!(stand_in.len() as u64, fs::metadata(&file).unwrap().len());
        assert!(stand_in.iter().all(|b| *b == 0));
    }
}
