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
//! The device is only read: nothing is created, locked, renamed or written on
//! it. The copy sits in the temp directory, and a device holds gigabytes of
//! audio, so the copy is byte for byte only where a decision of recovery
//! depends on the bytes, and everywhere else a sparse stand-in with the same
//! length and modification time (which is all recovery asks of a file it only
//! looks for or stamps). The byte-for-byte files are exactly these:
//!
//! * every catalog and every `.json` file or dot file (journal records,
//!   markers, the manifest, SQLite `-wal`/`-shm`), wherever they sit;
//! * every file that was written after the publication began, and the
//!   journal's files that answer to it, which recovery compares byte for byte
//!   with the journal's image, sealed or previous copy (see
//!   `check_external_changes`);
//! * while a verification is owed: the ANLZ `DAT`, `EXT` and `2EX` file of
//!   every track `export.pdb` lists, in the live tree and in the journal, which
//!   the verification parses; and the R1 files the manifest hashes
//!   (`generation.r1_files`) with the Cbm set, which `r1::verify` hashes and
//!   parses;
//! * while the single-move legacy recovery is pending: every file its journal
//!   names, the manifest's databases and its `ANLZ0000` outputs, which that
//!   recovery hashes.
//!
//! A verification that is owed also looks for every audio file and every
//! analysis companion, and the legacy recovery stamps every output, so those
//! two modes copy the whole tree, as stand-ins except for the list above.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Component, Path, PathBuf},
    time::{Duration, SystemTime},
};

use crate::{export_root_name_with, snapshot, SourceMyTag, PUBLICATION};

/// The roots a library can sit in.
const ROOTS: [&str; 2] = ["PIONEER", ".PIONEER"];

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

/// A path as the allowlist compares it: separators, Unicode form and case
/// folded, so a listing in NFD or another case still names the same file.
fn key(path: &Path) -> String {
    let parts: Vec<String> = path
        .components()
        .filter_map(|part| match part {
            Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    crate::path_key(&parts.join("/"))
}

struct Replica<'a> {
    source: &'a Path,
    scratch: &'a Path,
    /// When another writer's change would be told from the publication's own.
    since: Option<SystemTime>,
    /// Keys (see [`key`]) of the device paths recovery reads the bytes of.
    exact: BTreeSet<String>,
    /// Every file of the journal is byte for byte (the legacy recovery).
    whole_journal: bool,
}

fn replicate(source: &Path, scratch: &Path) -> io::Result<()> {
    let journal = source.join(PUBLICATION);
    let since = fs::metadata(journal.join("publication.json")).and_then(|m| m.modified()).ok()
        .and_then(|modified| modified.checked_add(Duration::from_secs(2)));
    // What the journal names, in the spelling it records and in NFC.
    let mut wanted: Vec<PathBuf> = Vec::new();
    let mut moved = 0_usize;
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
            moved = moves.len();
            for (to, from) in moves {
                for path in [to, from] {
                    if is_plain(&path) { wanted.push(rbl_core::durable::nfc_path(&path)); wanted.push(path); }
                }
            }
        }
    }
    // The legacy recovery hashes only when its journal is a single move; any
    // other journal it declines before reading a file.
    let legacy = crate::legacy_recovery::pending(source) && moved == 1;
    let owed = rbl_core::durable::Publication::validation_pending(source, PUBLICATION);
    let mut exact = BTreeSet::new();
    if owed { exact.extend(verification_reads(source, &journal)); }
    if legacy {
        exact.extend(wanted.iter().map(|path| key(path)));
        exact.extend(legacy_reads(source, &journal));
    }
    let copy = Replica { source, scratch, since, exact, whole_journal: legacy };
    copy.tree(&journal)?;
    if owed || legacy {
        // Verification looks for every audio file and analysis companion, and
        // the legacy recovery stamps every output: the tree is there, with
        // stand-ins for everything that is not on the list.
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            if entry.file_name() != PUBLICATION {
                copy.tree(&entry.path())?;
            }
        }
        return Ok(());
    }
    // What decides the root's name and which catalog is read afterwards.
    for root in ROOTS {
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

/// Where each copy of a library file may be: the device, and the journal,
/// which holds a staged image under the device's own relative name.
fn libraries<'a>(source: &'a Path, journal: &'a Path) -> impl Iterator<Item = PathBuf> + 'a {
    [source, journal].into_iter().flat_map(|base| ROOTS.map(|root| base.join(root)))
}

/// The paths a verification run after recovery parses or hashes. It reads
/// `export.pdb` of the tree recovery leaves, which is the device's or the
/// journal's staged one, so both are read, and so are the manifests.
///
/// * `verification::verify_assets`: for each track of `export.pdb`, the
///   `DAT`, `EXT` and `2EX` file beside the analysis path it names (read with
///   `rbl_anlz::parse`). Any other track's analysis file is never opened.
///   Audio, and an analysis companion the manifest lists, are only looked for.
/// * `r1::verify`, when the manifest lists R1 files: every one of them is
///   hashed (`check_files`), and the six Cbm files under `PIONEER/DBH` are
///   read and parsed (`read_set`, `cbm::validate`).
fn verification_reads(source: &Path, journal: &Path) -> BTreeSet<String> {
    let mut reads = BTreeSet::new();
    for library in libraries(source, journal) {
        let Some(tracks) = analysis_paths(&library.join("rekordbox/export.pdb")) else { continue };
        for track in tracks {
            for extension in ["DAT", "EXT", "2EX"] {
                reads.insert(key(&Path::new(&track).with_extension(extension)));
            }
        }
    }
    let mut r1 = false;
    for manifest in manifests(source, journal) {
        let files = manifest.pointer("/generation/r1_files").and_then(serde_json::Value::as_object);
        for path in files.into_iter().flatten().map(|(path, _)| path) {
            r1 = true;
            reads.insert(key(Path::new(path)));
        }
    }
    if r1 {
        reads.extend(crate::cbm::FILES.iter().map(|file| key(&Path::new("PIONEER/DBH").join(file))));
    }
    reads
}

/// The paths the legacy recovery hashes beyond the files its journal names:
/// the manifest's databases and its `ANLZ0000` outputs.
fn legacy_reads(source: &Path, journal: &Path) -> BTreeSet<String> {
    let mut reads = BTreeSet::new();
    for manifest in manifests(source, journal) {
        for path in manifest.pointer("/generation/databases").and_then(serde_json::Value::as_object).into_iter().flatten().map(|(path, _)| path) {
            reads.insert(key(Path::new(path)));
        }
        for path in manifest.pointer("/generation/outputs").and_then(serde_json::Value::as_object).into_iter().flatten().map(|(path, _)| path) {
            if Path::new(path).file_stem().is_some_and(|stem| stem == "ANLZ0000") {
                reads.insert(key(Path::new(path)));
            }
        }
    }
    reads
}

/// Every manifest recovery or a verification may read: the device's, the
/// journal's staged image, and the sealed and previous ones it keeps.
fn manifests(source: &Path, journal: &Path) -> Vec<serde_json::Value> {
    let bases = [source.to_owned(), journal.to_owned(), journal.join(".sealed"), journal.join(".previous")];
    bases
        .iter()
        .flat_map(|base| ROOTS.map(|root| base.join(root).join("rbxport/manifest.json")))
        .filter_map(|path| serde_json::from_slice(&fs::read(path).ok()?).ok())
        .collect()
}

/// The analysis path of each track `export.pdb` lists, as the verification
/// reads them; `None` when the file is absent or is not a Device Library.
fn analysis_paths(pdb: &Path) -> Option<Vec<String>> {
    let bytes = fs::read(pdb).ok()?;
    let parsed = rbl_pdb::Pdb::parse(&bytes).ok()?;
    let table = parsed.table(rbl_pdb::PageType::Tracks)?;
    Some(parsed.track_rows(table).into_iter().map(|row| row.analyze_path).filter(|path| !path.is_empty()).collect())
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

    /// Whether recovery, or the verification it runs, may read this file's
    /// bytes (see the module documentation for the list).
    fn is_read(&self, relative: &Path) -> bool {
        let name = relative.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let catalog = name.starts_with("exportLibrary.db") || name.starts_with("export.pdb") || relative.extension().is_some_and(|e| e.eq_ignore_ascii_case("json")) || name.starts_with('.');
        let published = Self::published_name(relative);
        let changed = self.since.is_some_and(|since| {
            fs::metadata(self.source.join(published)).and_then(|m| m.modified()).is_ok_and(|live| live > since)
        });
        catalog || changed || (self.whole_journal && relative.starts_with(PUBLICATION)) || self.exact.contains(&key(published))
    }

    fn file(&self, from: &Path, to: &Path, relative: &Path, meta: &fs::Metadata) -> io::Result<()> {
        if let Some(parent) = to.parent() { fs::create_dir_all(parent)?; }
        let modified = meta.modified()?;
        if self.is_read(relative) {
            fs::copy(from, to)?;
            fs::OpenOptions::new().write(true).open(to)?.set_modified(modified)?;
        } else {
            let stand_in = fs::File::create(to)?;
            stand_in.set_len(meta.len())?;
            stand_in.set_modified(modified)?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::pedantic, clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::{SourcePlaylist, SourceTrack};

    /// A file over this is one a copy might once have stood in for.
    const BIG: u64 = 4 << 20;

    /// A valid analysis file grown past 4 MiB: one more section the parser
    /// skips, its declared length corrected. The same length of zeros is not
    /// a valid file.
    fn grow(path: &Path) {
        let mut bytes = fs::read(path).unwrap();
        let extra = 5 << 20;
        bytes.extend_from_slice(b"PZZZ");
        bytes.extend_from_slice(&12_u32.to_be_bytes());
        bytes.extend_from_slice(&(12_u32 + extra).to_be_bytes());
        bytes.extend((0..extra).map(|i| (i % 251) as u8 + 1));
        let total = bytes.len() as u32;
        bytes[8..12].copy_from_slice(&total.to_be_bytes());
        fs::write(path, &bytes).unwrap();
        assert!(rbl_anlz::parse(&bytes).is_ok(), "the grown file must be a valid analysis file");
        assert!(rbl_anlz::parse(&vec![0; bytes.len()]).is_err(), "a stand-in of the same length must not parse");
    }

    fn files(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() { out.extend(files(&path)); } else { out.push(path); }
        }
        out.sort();
        out
    }

    /// Bytes the filesystem holds for a file (zero for a hole).
    #[cfg(unix)]
    fn allocated(path: &Path) -> u64 {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(path).unwrap().blocks() * 512
    }

    fn audio(src: &Path, id: u64, size: usize) -> SourceTrack {
        let path = src.join(format!("track{id}.mp3"));
        fs::write(&path, (0..size).map(|i| (i % 249) as u8 + 1).collect::<Vec<u8>>()).unwrap();
        SourceTrack {
            id,
            source_path: path,
            title: format!("Track {id}"),
            analysis: ["DAT", "EXT", "2EX"].map(|e| (e.to_owned(), rbl_anlz::AnlzBuilder::new().path("/x.mp3").finish())).to_vec(),
            ..Default::default()
        }
    }

    /// A synced stick of three tracks, each with a DAT, an EXT and a 2EX file
    /// and `size` bytes of audio.
    fn stick(size: usize) -> (tempfile::TempDir, tempfile::TempDir) {
        let source = tempfile::tempdir().unwrap();
        let stick = tempfile::tempdir().unwrap();
        let tracks: Vec<SourceTrack> = (1..=3).map(|id| audio(source.path(), id, size)).collect();
        let playlists = [SourcePlaylist { id: 10, name: "Set".into(), track_indices: vec![0, 1, 2], ..Default::default() }];
        let sync = crate::SyncSource { db_id: 123, tree: vec![crate::SyncNode { id: 10, parent: 0, attribute: 0 }], automatic: false, cloud_db_id: 0 };
        crate::export_full(stick.path(), &tracks, &playlists, &[], None, Some(&sync), &mut |_| {}).unwrap();
        (stick, source)
    }

    fn owe_a_verification(root: &Path) {
        let journal = root.join(PUBLICATION);
        fs::create_dir_all(&journal).unwrap();
        fs::write(journal.join("publication.json"), b"[]").unwrap();
        fs::write(journal.join(".verification-required"), b"1").unwrap();
    }

    fn replica(source: &Path) -> tempfile::TempDir {
        let scratch = tempfile::tempdir().unwrap();
        replicate(source, scratch.path()).unwrap();
        scratch
    }

    fn analysis_files(root: &Path) -> Vec<PathBuf> {
        files(&root.join("PIONEER/USBANLZ"))
    }

    fn first_with(root: &Path, extension: &str) -> PathBuf {
        analysis_files(root).into_iter().find(|p| p.extension().is_some_and(|e| e == extension)).unwrap()
    }

    fn assert_stand_in(source: &Path, copy: &Path, relative: &Path) {
        let (from, to) = (source.join(relative), copy.join(relative));
        assert_eq!(fs::metadata(&to).unwrap().len(), fs::metadata(&from).unwrap().len(), "{}", relative.display());
        assert_eq!(fs::metadata(&to).unwrap().modified().unwrap(), fs::metadata(&from).unwrap().modified().unwrap(), "{}", relative.display());
        assert!(fs::read(&to).unwrap().iter().all(|b| *b == 0), "{} was copied", relative.display());
        #[cfg(unix)]
        assert!(allocated(&to) < 64 * 1024, "{} holds {} bytes of the temp disk", relative.display(), allocated(&to));
    }

    fn assert_exact(source: &Path, copy: &Path, relative: &Path) {
        assert_eq!(fs::read(copy.join(relative)).unwrap(), fs::read(source.join(relative)).unwrap(), "{}", relative.display());
    }

    /// A verification still owed parses every ANLZ file `export.pdb` lists, so
    /// those are copied as they are even over 4 MiB, while the audio, which it
    /// only looks for, is a hole of the same length and time. The verification
    /// run on the copy finds what it finds on the stick.
    #[test]
    fn an_owed_verification_copies_the_analysis_it_parses_and_none_of_the_audio() {
        let (stick, _source) = stick(6 << 20);
        let grown: Vec<PathBuf> = ["DAT", "EXT", "2EX"].map(|e| first_with(stick.path(), e)).to_vec();
        for file in &grown { grow(file); }
        owe_a_verification(stick.path());
        let on_stick = crate::verification::verify(stick.path()).unwrap();
        assert!(on_stick.is_ok(), "{:?}", on_stick.errors);

        let copy = replica(stick.path());
        for file in analysis_files(stick.path()) {
            assert_exact(stick.path(), copy.path(), file.strip_prefix(stick.path()).unwrap());
        }
        for file in &grown {
            assert!(fs::metadata(file).unwrap().len() > BIG, "{}", file.display());
        }
        for file in files(&stick.path().join("Contents")) {
            assert_stand_in(stick.path(), copy.path(), file.strip_prefix(stick.path()).unwrap());
        }
        for catalog in ["PIONEER/rekordbox/export.pdb", "PIONEER/rekordbox/exportLibrary.db", "PIONEER/rbxport/manifest.json"] {
            assert_exact(stick.path(), copy.path(), Path::new(catalog));
        }
        let on_copy = crate::verification::verify(copy.path()).unwrap();
        assert!(on_copy.is_ok(), "{:?}", on_copy.errors);
        assert_eq!(on_copy.analysis_present, on_stick.analysis_present);
        assert_eq!(on_copy.audio_present, on_stick.audio_present);
    }

    /// The same copy of a stick whose large analysis file is damaged fails
    /// the verification exactly as the stick does.
    #[test]
    fn a_damaged_large_analysis_file_fails_on_the_copy_as_it_does_on_the_stick() {
        for extension in ["DAT", "EXT", "2EX"] {
            let (stick, _source) = stick(4096);
            let file = first_with(stick.path(), extension);
            grow(&file);
            let mut bytes = fs::read(&file).unwrap();
            bytes[..4].copy_from_slice(b"XXXX");
            fs::write(&file, bytes).unwrap();
            owe_a_verification(stick.path());
            let on_stick = crate::verification::verify(stick.path()).unwrap();
            assert!(!on_stick.is_ok(), "{extension}");
            let copy = replica(stick.path());
            let on_copy = crate::verification::verify(copy.path()).unwrap();
            assert_eq!(on_copy.errors, on_stick.errors, "{extension}");
        }
    }

    /// Nothing owed: no recovery decision reads an analysis or audio file, so
    /// all of them are holes, however large.
    #[test]
    fn nothing_is_read_in_bulk_while_no_verification_is_owed() {
        let (stick, _source) = stick(6 << 20);
        for extension in ["DAT", "EXT", "2EX"] { grow(&first_with(stick.path(), extension)); }
        let journal = stick.path().join(PUBLICATION);
        fs::create_dir_all(&journal).unwrap();
        let big = analysis_files(stick.path()).into_iter().find(|p| fs::metadata(p).unwrap().len() > BIG).unwrap();
        let relative = big.strip_prefix(stick.path()).unwrap();
        let entries = serde_json::json!([{"path": relative, "present": true, "had_target": true, "exact": true}]);
        fs::write(journal.join("publication.json"), serde_json::to_vec(&entries).unwrap()).unwrap();
        let copy = replica(stick.path());
        assert_stand_in(stick.path(), copy.path(), relative);
        assert_exact(stick.path(), copy.path(), Path::new("PIONEER/rekordbox/exportLibrary.db"));
    }

    /// A file written after the publication began is compared byte for byte
    /// with the journal's image by recovery, so it is exact whatever it is.
    #[test]
    fn a_file_written_since_the_publication_began_is_copied_as_it_is() {
        let (stick, _source) = stick(6 << 20);
        let audio = files(&stick.path().join("Contents")).into_iter().next().unwrap();
        let relative = audio.strip_prefix(stick.path()).unwrap().to_owned();
        let journal = stick.path().join(PUBLICATION);
        fs::create_dir_all(&journal).unwrap();
        let entries = serde_json::json!([{"path": relative, "present": true, "had_target": true, "exact": true}]);
        fs::write(journal.join("publication.json"), serde_json::to_vec(&entries).unwrap()).unwrap();
        fs::File::options().write(true).open(journal.join("publication.json")).unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(600)).unwrap();
        // Written later than the journal: another writer's file.
        fs::File::options().write(true).open(&audio).unwrap().set_modified(SystemTime::now()).unwrap();
        let copy = replica(stick.path());
        assert_exact(stick.path(), copy.path(), &relative);
    }

    /// The single-move legacy recovery hashes the files its journal names and
    /// nothing else; any other journal it declines before reading a file.
    #[test]
    fn the_legacy_recovery_copies_what_it_hashes_only_for_a_single_move() {
        for (moves, hashed) in [(serde_json::json!({"Contents/b.mp3": "Contents/a.mp3"}), true), (serde_json::json!({"Contents/b.mp3": "Contents/a.mp3", "Contents/d.mp3": "Contents/c.mp3"}), false)] {
            let device = tempfile::tempdir().unwrap();
            let big = |path: &str| {
                let at = device.path().join(path);
                fs::create_dir_all(at.parent().unwrap()).unwrap();
                fs::write(&at, (0..BIG + 4096).map(|i| (i % 251) as u8 + 1).collect::<Vec<u8>>()).unwrap();
            };
            for path in ["Contents/a.mp3", "Contents/other.mp3", ".rbxport-publication/.previous/Contents/a.mp3"] { big(path); }
            let journal = device.path().join(PUBLICATION);
            let entries = serde_json::json!([{"path": "Contents/a.mp3", "present": true, "had_target": true, "exact": true}]);
            fs::write(journal.join("publication.json"), serde_json::to_vec(&entries).unwrap()).unwrap();
            fs::write(journal.join(".moves.json"), serde_json::to_vec(&moves).unwrap()).unwrap();
            fs::write(journal.join(".incomplete"), b"Contents/a.mp3").unwrap();
            let copy = replica(device.path());
            for path in ["Contents/a.mp3", ".rbxport-publication/.previous/Contents/a.mp3"] {
                if hashed { assert_exact(device.path(), copy.path(), Path::new(path)); } else { assert_stand_in(device.path(), copy.path(), Path::new(path)); }
            }
            if hashed { assert_stand_in(device.path(), copy.path(), Path::new("Contents/other.mp3")); }
        }
    }

    fn wav(path: &Path) {
        let len = 44100_u32 * 4;
        let mut b = Vec::new();
        b.extend(b"RIFF");
        b.extend((len + 36).to_le_bytes());
        b.extend(b"WAVEfmt ");
        b.extend(16_u32.to_le_bytes());
        b.extend(1_u16.to_le_bytes());
        b.extend(2_u16.to_le_bytes());
        b.extend(44100_u32.to_le_bytes());
        b.extend(176_400_u32.to_le_bytes());
        b.extend(4_u16.to_le_bytes());
        b.extend(16_u16.to_le_bytes());
        b.extend(b"data");
        b.extend(len.to_le_bytes());
        b.resize(b.len() + len as usize, 0);
        fs::write(path, b).unwrap();
    }

    /// A synced stick carrying the XDJ-R1 files.
    fn r1_stick() -> (tempfile::TempDir, tempfile::TempDir) {
        let source = tempfile::tempdir().unwrap();
        let stick = tempfile::tempdir().unwrap();
        let tracks: Vec<SourceTrack> = (1..=2_u64)
            .map(|id| {
                let path = source.path().join(format!("track{id}.wav"));
                wav(&path);
                SourceTrack {
                    id,
                    source_path: path,
                    title: format!("Track {id}"),
                    artist: "Artist".into(),
                    album: "Album".into(),
                    sample_rate: 44100,
                    duration_sec: 1,
                    metadata: rbl_core::ExportMetadata { bit_depth: 16, hot_cue_auto_load: true, ..Default::default() },
                    ..Default::default()
                }
            })
            .collect();
        let options = crate::ExportOptions { xdj_r1_support: true, ..Default::default() };
        let playlists = [SourcePlaylist { id: 1, name: "Set".into(), track_indices: vec![0, 1], ..Default::default() }];
        crate::export_with_options(stick.path(), &tracks, &playlists, &[], &options, &mut |_| {}).unwrap();
        (stick, source)
    }

    /// The manifest takes `path`'s new bytes as the R1 file's hash.
    fn rehash(root: &Path, relative: &str) {
        let mut manifest = crate::Manifest::load(root).unwrap();
        let bytes = fs::read(root.join(relative)).unwrap();
        let generation = manifest.generation.as_mut().unwrap();
        generation.r1_files.insert(relative.to_owned(), blake3::hash(&bytes).to_hex().to_string());
        manifest.generation.as_mut().unwrap().structure = crate::incremental::manifest_structure(&manifest).unwrap();
        fs::write(crate::Manifest::path(root), serde_json::to_vec(&manifest).unwrap()).unwrap();
        assert!(crate::Manifest::load(root).unwrap().generation.is_some());
    }

    /// The R1 files the manifest hashes are read as they are, whatever their
    /// size: a grown ANLZ file the catalog also lists, and a large file only
    /// the manifest names, which nothing but the hash would ever read.
    #[test]
    fn an_owed_verification_copies_every_r1_file_the_manifest_hashes() {
        let (stick, _source) = r1_stick();
        let dat = first_with(stick.path(), "DAT");
        grow(&dat);
        rehash(stick.path(), dat.strip_prefix(stick.path()).unwrap().to_str().unwrap());
        let only_hashed = "PIONEER/R1/artwork.jpg";
        fs::create_dir_all(stick.path().join(only_hashed).parent().unwrap()).unwrap();
        fs::write(stick.path().join(only_hashed), (0..(BIG + 4096)).map(|i| (i % 251) as u8 + 1).collect::<Vec<u8>>()).unwrap();
        rehash(stick.path(), only_hashed);
        // Written before the journal: a file written after it would be another
        // writer's, which recovery compares byte for byte.
        fs::write(stick.path().join("PIONEER/stray.bin"), vec![7_u8; (BIG + 4096) as usize]).unwrap();
        owe_a_verification(stick.path());
        crate::r1::verify(stick.path()).unwrap();
        assert!(crate::verification::verify(stick.path()).unwrap().is_ok());

        let copy = replica(stick.path());
        let hashed: Vec<String> = crate::Manifest::load(stick.path()).unwrap().generation.unwrap().r1_files.into_keys().collect();
        assert!(hashed.len() >= 9, "{hashed:?}");
        for file in &hashed { assert_exact(stick.path(), copy.path(), Path::new(file)); }
        crate::r1::verify(copy.path()).unwrap();
        assert!(crate::verification::verify(copy.path()).unwrap().is_ok());
        for file in files(&stick.path().join("Contents")) {
            assert_stand_in(stick.path(), copy.path(), file.strip_prefix(stick.path()).unwrap());
        }
        // A file nothing hashes or parses is a hole, however large.
        assert_stand_in(stick.path(), copy.path(), Path::new("PIONEER/stray.bin"));
    }

    /// A hashed R1 file whose bytes are not the manifest's fails the
    /// verification on the copy as it does on the stick.
    #[test]
    fn a_damaged_large_r1_file_fails_on_the_copy_as_it_does_on_the_stick() {
        let (stick, _source) = r1_stick();
        let only_hashed = "PIONEER/R1/artwork.jpg";
        fs::create_dir_all(stick.path().join(only_hashed).parent().unwrap()).unwrap();
        fs::write(stick.path().join(only_hashed), (0..(BIG + 4096)).map(|i| (i % 251) as u8 + 1).collect::<Vec<u8>>()).unwrap();
        rehash(stick.path(), only_hashed);
        let mut bytes = fs::read(stick.path().join(only_hashed)).unwrap();
        bytes[0] ^= 0xff;
        fs::write(stick.path().join(only_hashed), bytes).unwrap();
        owe_a_verification(stick.path());
        let on_stick = crate::r1::verify(stick.path()).unwrap_err().to_string();
        let copy = replica(stick.path());
        assert_eq!(crate::r1::verify(copy.path()).unwrap_err().to_string().replace(copy.path().to_str().unwrap(), "") , on_stick.replace(stick.path().to_str().unwrap(), ""));
    }

    /// The hidden root is read like the standard one: its analysis files are
    /// exact, its audio a hole.
    #[test]
    fn an_owed_verification_under_the_hidden_root_copies_the_same_files() {
        let source = tempfile::tempdir().unwrap();
        let stick = tempfile::tempdir().unwrap();
        let tracks: Vec<SourceTrack> = (1..=2).map(|id| audio(source.path(), id, 6 << 20)).collect();
        let sync = crate::SyncSource { db_id: 123, tree: Vec::new(), automatic: false, cloud_db_id: 0 };
        let options = crate::ExportOptions { sync: Some(&sync), root: Some(crate::ExportRoot::Hidden), ..Default::default() };
        crate::export_with_options(stick.path(), &tracks, &[], &[], &options, &mut |_| {}).unwrap();
        assert!(stick.path().join(".PIONEER/rekordbox/export.pdb").is_file());
        let big = files(&stick.path().join(".PIONEER/USBANLZ")).into_iter().find(|p| p.extension().is_some_and(|e| e == "EXT")).unwrap();
        grow(&big);
        owe_a_verification(stick.path());
        assert!(crate::verification::verify(stick.path()).unwrap().is_ok());
        let copy = replica(stick.path());
        for file in files(&stick.path().join(".PIONEER/USBANLZ")) {
            assert_exact(stick.path(), copy.path(), file.strip_prefix(stick.path()).unwrap());
        }
        for file in files(&stick.path().join("Contents")) {
            assert_stand_in(stick.path(), copy.path(), file.strip_prefix(stick.path()).unwrap());
        }
        assert!(crate::verification::verify(copy.path()).unwrap().is_ok());
    }
}
