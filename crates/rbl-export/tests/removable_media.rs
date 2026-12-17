//! Exports to FAT32, exFAT and HFS+ volumes as macOS mounts them: the
//! filesystems DJ sticks use, whose drivers behave unlike the APFS temporary
//! directory the other tests write to (#122, #161).
//!
//! [OBS 2026-10-08, macOS 26.6.2, `hdiutil` images]: the FAT32 and exFAT
//! drivers list names in NFD whatever form they were written in; FAT32
//! renames, and exFAT deletes, a file only by the form it was stored in;
//! exFAT has no exclusive rename (`renameatx_np(RENAME_EXCL)` answers
//! ENOTSUP, os error 45).
//!
//! HFS+ sticks take the hidden `.PIONEER` root, as rekordbox gives a blank
//! HFS+ volume [OBS: see `docs/reference/usb-export-db.md`, Root selection],
//! so each volume exports under the root the app would choose for it.
//!
//! By default the shared volume list uses one disk image per format. It
//! skips a format where `hdiutil` cannot create or attach its image.
//!
//! With `RBX_REAL_USB=1`, tests that use the shared volume list run on the
//! sticks mounted as `/Volumes/USB A` and `/Volumes/USB B`, one test at a
//! time. The destination-replacement, large-cluster and dedicated HFS+ tests
//! always use disk images.
//! Each stick must hold a `.rbxport-disposable` file at its root to allow
//! deletion of rbxport and rekordbox data. Before each test on a stick,
//! `PIONEER`, `.PIONEER`, `Contents`, the tests' own folders, and rbxport's
//! working files are deleted. For a browsable library, run
//! `a_sync_writes_every_stick_at_once` on its own. It exports to each stick's
//! root. Its tracks are placeholder bytes, so a player can browse them but
//! not play them.
#![cfg(target_os = "macos")]
#![allow(clippy::pedantic, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard, PoisonError};

use rbl_core::durable::VolumeIdentity;
use rbl_export::cache::PreparationCache;
use rbl_export::{
    export_with_options, verify, ExportOptions, ExportReport, ExportRoot, SourcePlaylist, SourceTrack, SyncNode,
    SyncSource,
};

/// Set to `1` to test on real sticks instead of disk images.
const REAL_USB_ENV: &str = "RBX_REAL_USB";
/// The volume names of the real sticks, as mounted under `/Volumes`.
const REAL_STICKS: [&str; 2] = ["USB A", "USB B"];
/// The file on a real stick that says it may be overwritten.
const DISPOSABLE_MARKER: &str = ".rbxport-disposable";
/// What the tests write at a stick's root, deleted from a real stick before
/// each test.
const TEST_OUTPUT: [&str; 5] = ["PIONEER", ".PIONEER", "Contents", "export", "retained"];

/// Disk image formats, as `hdiutil create -fs` names them. Both HFS+
/// variants are included: Disk Utility's default "Mac OS Extended
/// (Journaled)" and plain HFS+.
const IMAGE_FORMATS: [&str; 4] = ["MS-DOS FAT32", "ExFAT", "HFS+", "JHFS+"];

/// Held while a test uses the real sticks, which every test shares.
static REAL_STICKS_IN_USE: Mutex<()> = Mutex::new(());

/// A mounted volume one test exports to: a disk image, detached on drop, or
/// a real stick.
struct Volume {
    /// Names the volume in assertion failures.
    label: String,
    mount: PathBuf,
    root: Option<ExportRoot>,
    /// The disk image's directory; `None` for a real stick.
    image: Option<tempfile::TempDir>,
}

impl Volume {
    /// A fresh disk image in `format`, or `None` where `hdiutil` cannot make one.
    fn image(format: &str) -> Option<Self> {
        let dir = tempfile::tempdir().ok()?;
        let image = dir.path().join("stick.dmg");
        let mount = dir.path().join("mnt");
        let created = Command::new("hdiutil")
            .args(["create", "-quiet", "-size", "64m", "-fs", format, "-volname", "RBXTEST", "-o"])
            .arg(&image)
            .status()
            .ok()?;
        if !created.success() {
            return None;
        }
        std::fs::create_dir_all(&mount).ok()?;
        let attached = Command::new("hdiutil")
            .args(["attach", "-quiet", "-nobrowse", "-mountpoint"])
            .arg(&mount)
            .arg(&image)
            .status()
            .ok()?;
        if !attached.success() {
            return None;
        }
        let root = ExportRoot::for_file_system(&mounted_type(&mount));
        Some(Self { label: format.to_owned(), mount, root, image: Some(dir) })
    }

    /// The real stick mounted as `/Volumes/<name>`, cleared of the last
    /// test's output. Panics rather than skip: the switch asked for it.
    fn stick(name: &str) -> Self {
        let mount = Path::new("/Volumes").join(name);
        let mounted_on = rustix::fs::statfs(&mount).map(|stat| c_string(&stat.f_mntonname)).unwrap_or_default();
        assert!(
            Path::new(&mounted_on) == mount,
            "{REAL_USB_ENV}=1, but no stick is mounted at {}",
            mount.display()
        );
        assert!(
            mount.join(DISPOSABLE_MARKER).is_file(),
            "refusing to write to {}: it has no {DISPOSABLE_MARKER}. Create that file on the stick to confirm \
             its rekordbox library and anything rbxport's tests write there may be deleted.",
            mount.display()
        );
        clear_test_output(&mount);
        let file_system = mounted_type(&mount);
        let root = ExportRoot::for_file_system(&file_system);
        Self { label: format!("{name} ({file_system})"), mount, root, image: None }
    }

    /// The rekordbox folder an export to this volume writes.
    fn library_dir(&self) -> &'static str {
        match self.root {
            Some(ExportRoot::Hidden) => ".PIONEER",
            _ => "PIONEER",
        }
    }

    /// Exports `playlists` to `destination` on this volume as a SYNC does.
    fn export(&self, destination: &Path, tracks: &[SourceTrack], playlists: &[SourcePlaylist]) -> ExportReport {
        self.export_with(destination, tracks, playlists, None)
    }

    /// [`Self::export`], sharing `cache` with exports to other volumes as the
    /// app shares one preparation cache across every stick.
    fn export_with(
        &self,
        destination: &Path,
        tracks: &[SourceTrack],
        playlists: &[SourcePlaylist],
        cache: Option<&PreparationCache>,
    ) -> ExportReport {
        let tree = playlists.iter().map(|p| SyncNode { id: p.id, parent: 0, attribute: 0 }).collect();
        let sync = SyncSource { db_id: 123, tree, automatic: false, cloud_db_id: 0 };
        let options = ExportOptions { sync: Some(&sync), root: self.root, cache, ..Default::default() };
        export_with_options(destination, tracks, playlists, &[], &options, &mut |_| {})
            .unwrap_or_else(|e| panic!("{}: {e}", self.label))
    }

    /// [`Self::export`] through the app's destination guard. `identity` is
    /// what `reserve_export` captures on the mount root before any work
    /// (`src-tauri/src/commands.rs`), handed down as
    /// `ExportOptions::expected_volume`; the export checks it before its
    /// first write, again after opening the publication, and the publication
    /// checks the same root at every track. Returns the error rather than
    /// panicking, so a refusal can be asserted.
    fn export_guarded(
        &self,
        destination: &Path,
        tracks: &[SourceTrack],
        playlists: &[SourcePlaylist],
        identity: &VolumeIdentity,
    ) -> rbl_export::Result<ExportReport> {
        let tree = playlists.iter().map(|p| SyncNode { id: p.id, parent: 0, attribute: 0 }).collect();
        let sync = SyncSource { db_id: 123, tree, automatic: false, cloud_db_id: 0 };
        let options = ExportOptions { sync: Some(&sync), root: self.root, expected_volume: Some(identity), ..Default::default() };
        export_with_options(destination, tracks, playlists, &[], &options, &mut |_| {})
    }
}

impl Drop for Volume {
    fn drop(&mut self) {
        if self.image.is_some() {
            let _ = Command::new("hdiutil").args(["detach", "-quiet", "-force"]).arg(&self.mount).status();
        }
    }
}

/// The volumes one test runs on. While it holds real sticks, no other test
/// can take them.
struct Volumes {
    // Declared first so the volumes are dropped before the lock is released.
    list: Vec<Volume>,
    _in_use: Option<MutexGuard<'static, ()>>,
}

impl<'a> IntoIterator for &'a Volumes {
    type Item = &'a Volume;
    type IntoIter = std::slice::Iter<'a, Volume>;

    fn into_iter(self) -> Self::IntoIter {
        self.list.iter()
    }
}

fn volumes() -> Volumes {
    if std::env::var_os(REAL_USB_ENV).is_some_and(|value| value == "1") {
        let in_use = REAL_STICKS_IN_USE.lock().unwrap_or_else(PoisonError::into_inner);
        let list = REAL_STICKS.iter().map(|name| Volume::stick(name)).collect();
        return Volumes { list, _in_use: Some(in_use) };
    }
    let list = IMAGE_FORMATS
        .iter()
        .filter_map(|format| {
            let volume = Volume::image(format);
            if volume.is_none() {
                eprintln!("skipping {format}: hdiutil could not create or attach an image here");
            }
            volume
        })
        .collect();
    Volumes { list, _in_use: None }
}

/// The filesystem type macOS reports for the volume mounted at `mount`
/// (`statfs` `f_fstypename`, such as `msdos`, `exfat` or `hfs`): what the
/// app hands to [`ExportRoot::for_file_system`].
fn mounted_type(mount: &Path) -> String {
    let stat = rustix::fs::statfs(mount).unwrap_or_else(|e| panic!("{}: {e}", mount.display()));
    c_string(&stat.f_fstypename)
}

/// A NUL-terminated `statfs` name field as a string.
fn c_string(field: &[std::ffi::c_char]) -> String {
    let bytes: Vec<u8> = field.iter().take_while(|c| **c != 0).map(|c| *c as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Deletes what an earlier test left at a real stick's root, keeping
/// everything else on it, the marker included.
fn clear_test_output(mount: &Path) {
    for entry in std::fs::read_dir(mount).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().to_string_lossy().into_owned();
        let ours = TEST_OUTPUT.contains(&name.as_str()) || (name.starts_with(".rbxport-") && name != DISPOSABLE_MARKER);
        if !ours {
            continue;
        }
        let path = entry.path();
        let removed = if path.is_dir() { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
        removed.unwrap_or_else(|e| panic!("could not clear {}: {e}", path.display()));
    }
}

/// Tracks whose names arrive decomposed, as macOS hands them over.
fn tracks(src: &Path) -> Vec<SourceTrack> {
    let files = ["Kesa\u{308} (On Kaunis).mp3", "E\u{301}bano \u{2014} Tie\u{308}sto.mp3", "plain.mp3"];
    let artists = ["Bjo\u{308}rk", "TRIODE", "ARTBAT"];
    (0..files.len())
        .map(|i| {
            let path = src.join(files[i]);
            std::fs::write(&path, vec![i as u8 + 1; 4096]).unwrap();
            SourceTrack {
                id: i as u64 + 1,
                source_path: path,
                title: format!("Track {}", i + 1),
                artist: artists[i].into(),
                album: "Album".into(),
                analysis: vec![
                    ("DAT".into(), rbl_anlz::AnlzBuilder::new().path("/x.mp3").finish()),
                    ("EXT".into(), rbl_anlz::AnlzBuilder::new().path("/x.mp3").finish()),
                ],
                ..Default::default()
            }
        })
        .collect()
}

/// One playlist holding every track in `track_indices`.
fn playlist(id: u64, name: &str, track_indices: Vec<usize>) -> SourcePlaylist {
    SourcePlaylist { id, name: name.into(), track_indices, ..Default::default() }
}

/// Whether `path` was stored under exactly this form of its name: a FAT32
/// stick renames a file only by its stored form. HFS+ looks names up in any
/// normalization form, so there it shows only that the file is reachable.
fn stored_as(path: &Path) -> bool {
    let moved = path.with_file_name("probe.tmp");
    std::fs::rename(path, &moved).is_ok() && std::fs::rename(&moved, path).is_ok()
}

/// rbxport's staging and publication entries still at `root`.
fn leftovers(root: &Path) -> Vec<String> {
    std::fs::read_dir(root)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".rbxport-staging-") || n.starts_with(".rbxport-retired-") || n.starts_with(".tmp") || n == ".rbxport-publication")
        .collect()
}

#[test]
fn a_full_fat32_mount_preserves_the_reviewed_playlists_and_allows_retry() {
    use rbl_export::device_library::{self, Edit, Format};
    use std::io::Write;

    let Some(volume) = Volume::image("MS-DOS FAT32") else {
        eprintln!("skipping: could not mount a FAT32 image here");
        return;
    };
    let root = &volume.mount;
    let sources = tempfile::tempdir().unwrap();
    let backups = tempfile::tempdir().unwrap();
    volume.export(root, &tracks(sources.path()), &[playlist(10, "Set", vec![0, 1, 2, 0])]);
    let one = device_library::read(root, Format::OneLibrary).unwrap();
    let set = one.nodes.iter().find(|node| node.name == "Set").unwrap();
    let mut player_order = set.tracks.clone();
    player_order.swap(0, 1);
    device_library::apply(root, Format::OneLibrary, &Edit::Reorder {
        playlist: set.id,
        tracks: player_order.clone(),
    }).unwrap();

    let identity = VolumeIdentity::capture(root).unwrap();
    let preview = device_library::review_playlist_migration(root, &identity).unwrap();
    assert_eq!(preview.conflicts.len(), 1);
    let paths = [Format::DeviceLibrary, Format::OneLibrary].map(|format| {
        root.join(volume.library_dir()).join("rekordbox").join(format.file_name())
    });
    let before = paths.each_ref().map(|path| std::fs::read(path).unwrap());

    // Write actual blocks on the image after review. Leave room for creating
    // the publication stage, but less than either catalog needs to be staged.
    let ballast_path = root.join("test-fill");
    let mut ballast = std::fs::File::create(&ballast_path).unwrap();
    let block = vec![0x5a; 1024 * 1024];
    let mut remaining = fs2::available_space(root).unwrap().checked_sub(16 * 1024).unwrap();
    while remaining != 0 {
        let chunk = usize::try_from(remaining.min(block.len() as u64)).unwrap();
        ballast.write_all(&block[..chunk]).unwrap();
        remaining -= chunk as u64;
    }
    ballast.sync_all().unwrap();
    drop(ballast);
    let free = fs2::available_space(root).unwrap();
    assert!(before.iter().all(|bytes| free < bytes.len() as u64), "{free} bytes free");

    let apply = || device_library::apply_playlist_migration(
        root, backups.path(), "full-fat32", &identity, &preview.revision, &Default::default(),
    );
    let error = apply().err().expect("staging on the full image must fail");
    assert!(matches!(&error, rbl_export::ExportError::Io(error)
        if error.kind() == std::io::ErrorKind::StorageFull), "{error:?}");
    assert_eq!(paths.each_ref().map(|path| std::fs::read(path).unwrap()), before);
    assert_eq!(device_library::catalog_revision(root).unwrap(), preview.revision);
    assert!(leftovers(root).is_empty(), "{:?}", leftovers(root));
    assert_eq!(std::fs::read_dir(backups.path()).unwrap().count(), 1);

    std::fs::remove_file(ballast_path).unwrap();
    let applied = apply().unwrap();
    let legacy = device_library::read(root, Format::DeviceLibrary).unwrap();
    let one = device_library::read(root, Format::OneLibrary).unwrap();
    assert_eq!(legacy.nodes, one.nodes);
    assert_eq!(one.nodes.iter().filter(|node| !node.folder).count(), 2);
    assert!(one.nodes.iter().any(|node| node.tracks == player_order));
    let backup = applied.backup.unwrap();
    rbl_export::catalogs::restore_quiescent(
        &backup, root, backups.path(), "full-fat32", &identity,
    ).unwrap();
    assert_eq!(paths.each_ref().map(|path| std::fs::read(path).unwrap()), before);
    assert!(leftovers(root).is_empty(), "{:?}", leftovers(root));
}

#[test]
fn a_stick_takes_an_export_and_its_resync() {
    for volume in &volumes() {
        let name = &volume.label;
        let root = volume.mount.join("export");
        std::fs::create_dir_all(&root).unwrap();
        let src = tempfile::tempdir().unwrap();
        let tracks = tracks(src.path());
        let every = |tracks: &[SourceTrack]| vec![playlist(10, "Set", (0..tracks.len()).collect())];

        // exFAT failed here with "could not write exportLibrary.db:
        // Operation not supported (os error 45)", FAT32 with "No such file
        // or directory (os error 2)" at 99%.
        let first = volume.export(&root, &tracks, &every(&tracks));
        assert_eq!(first.tracks, 3, "{name}");
        let again = volume.export(&root, &tracks, &every(&tracks));
        assert_eq!(again.reused, 3, "{name}");
        let fewer = volume.export(&root, &tracks[1..], &every(&tracks[1..]));
        assert_eq!(fewer.removed, 1, "{name}");

        let check = verify(&root).unwrap();
        assert!(check.is_ok(), "{name}: {:?}", check.errors);
        assert_eq!(check.tracks, 2, "{name}");
        // Published under the NFC name both databases carry.
        let audio = root.join("Contents/TRIODE/Album/\u{c9}bano \u{2014} Ti\u{eb}sto.mp3");
        assert!(stored_as(&audio), "{name}: not stored in NFC");
        // Nothing left behind: a stage exFAT could not delete would hold a
        // second copy of the audio.
        assert!(leftovers(&root).is_empty(), "{name}: {:?}", leftovers(&root));
    }
}

/// What a stick looked like after the earlier version failed to publish on
/// FAT32 (#161): the journal's paths are the stage's NFD listing while its
/// images were written in NFC. Every later sync and USB import failed to
/// recover it with "No such file or directory (os error 2)".
#[test]
fn an_interrupted_export_left_by_the_earlier_version_is_recovered() {
    for volume in &volumes() {
        let name = &volume.label;
        let root = volume.mount.join("export");
        let database = format!("{}/rekordbox/export.pdb", volume.library_dir());
        let journal = root.join(".rbxport-publication");
        let image = journal.join("Contents/Bj\u{f6}rk/Album/Kes\u{e4}.mp3");
        std::fs::create_dir_all(image.parent().unwrap()).unwrap();
        std::fs::write(&image, b"audio").unwrap();
        std::fs::create_dir_all(journal.join(&database).parent().unwrap()).unwrap();
        std::fs::write(journal.join(&database), b"pdb").unwrap();
        let entries = serde_json::json!([
            {"path": "Contents/Bjo\u{308}rk/Album/Kesa\u{308}.mp3", "present": true, "had_target": false},
            {"path": database, "present": true, "had_target": false},
        ]);
        std::fs::write(journal.join("publication.json"), serde_json::to_vec(&entries).unwrap()).unwrap();

        rbl_export::recover(&root).unwrap_or_else(|e| panic!("{name}: {e}"));

        assert!(!journal.exists(), "{name}");
        let published = root.join("Contents/Bj\u{f6}rk/Album/Kes\u{e4}.mp3");
        assert_eq!(std::fs::read(&published).unwrap(), b"audio", "{name}");
        assert!(stored_as(&published), "{name}: not stored in NFC");
        assert!(leftovers(&root).is_empty(), "{name}: {:?}", leftovers(&root));
    }
}

#[test]
fn a_writer_during_finalization_leaves_a_generation_to_verify_after_retry() {
    let volume = Volume::image("MS-DOS FAT32").expect("could not mount a disposable FAT32 image");
    let root = volume.mount.join("export");
    std::fs::create_dir_all(&root).unwrap();
    let src = tempfile::tempdir().unwrap();
    let tracks = tracks(src.path());
    volume.export(&root, &tracks[..1], &[playlist(10, "Set", vec![0])]);
    let catalog = root.join("PIONEER/rekordbox/exportLibrary.db");
    let rollback = catalog.with_extension("db-journal");
    let publication = root.join(".rbxport-publication");
    let sync = SyncSource {
        db_id: 123,
        tree: vec![SyncNode { id: 10, parent: 0, attribute: 0 }],
        automatic: false,
        cloud_db_id: 0,
    };
    let mut writer = None;
    let result = export_with_options(
        &root, &tracks[..2], &[playlist(10, "Set", vec![0, 1])], &[],
        &ExportOptions { sync: Some(&sync), root: volume.root, ..Default::default() },
        &mut |progress| {
            if progress.stage == "finalizing" {
                let connection = rbl_onelibrary::playlists::open_read_write(&catalog).unwrap();
                connection.execute_batch(
                    "PRAGMA journal_mode=DELETE;
                     PRAGMA cache_spill=OFF;
                     BEGIN IMMEDIATE;
                     UPDATE property SET deviceName='External edit';",
                ).unwrap();
                writer = Some((connection, std::fs::read(&catalog).unwrap(), std::fs::read(&rollback).unwrap()));
            }
        },
    );

    let error = result.unwrap_err();
    assert!(error.to_string().contains("rollback journal"), "{error:?}");
    assert!(publication.join(".verification-required").exists());
    assert!(!publication.join(".rollback").exists());
    assert_eq!(rbl_export::recover(&root).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    let (writer, catalog_bytes, journal_bytes) = writer.unwrap();
    assert_eq!(std::fs::read(&catalog).unwrap(), catalog_bytes);
    assert_eq!(std::fs::read(&rollback).unwrap(), journal_bytes);

    writer.execute_batch("ROLLBACK").unwrap();
    drop(writer);
    rbl_export::recover(&root).unwrap();
    assert!(!publication.exists());
    let check = verify(&root).unwrap();
    assert!(check.is_ok(), "{:?}", check.errors);
    assert_eq!(check.tracks, 2);
}

#[test]
fn a_disconnect_during_finalization_leaves_a_generation_to_verify_after_remount() {
    let volume = Volume::image("MS-DOS FAT32").expect("mount disposable FAT32 image");
    let mount = &volume.mount;
    let source = tempfile::tempdir().unwrap();
    let tracks = tracks(source.path());
    volume.export(mount, &tracks[..1], &[playlist(10, "Set", vec![0])]);
    let identity = VolumeIdentity::capture(mount).unwrap();
    let sync = SyncSource {
        db_id: 123,
        tree: vec![SyncNode { id: 10, parent: 0, attribute: 0 }],
        automatic: false,
        cloud_db_id: 0,
    };
    let options = ExportOptions {
        sync: Some(&sync), root: volume.root, expected_volume: Some(&identity), ..Default::default()
    };
    let verification = mount.join(".rbxport-publication/.verification-required");
    let catalogs = ["export.pdb", "exportLibrary.db"].map(|name| {
        mount.join(volume.library_dir()).join("rekordbox").join(name)
    });
    let mut published = None;
    let error = export_with_options(
        mount, &tracks[..2], &[playlist(10, "Set", vec![0, 1])], &[], &options,
        &mut |event| {
            if event.stage == "finalizing" {
                assert!(verification.is_file());
                published = Some(catalogs.each_ref().map(|file| std::fs::read(file).unwrap()));
                detach(mount);
                std::fs::create_dir_all(mount).unwrap();
            }
        },
    ).unwrap_err();
    let published = published.expect("the export published before the disconnect");
    assert_eq!(std::fs::read_dir(mount).unwrap().count(), 0);

    let image = volume.image.as_ref().unwrap().path().join("stick.dmg");
    let attached = Command::new("hdiutil").args(["attach", "-quiet", "-nobrowse", "-mountpoint"])
        .arg(mount).arg(image).status().unwrap();
    assert!(attached.success(), "could not remount the FAT32 fixture");
    assert!(verification.is_file());
    let reconnected = VolumeIdentity::capture(mount).unwrap();
    rbl_export::recover_bound(mount, &reconnected).unwrap();
    assert!(!rbl_export::recovery_pending(mount));
    let check = verify(mount).unwrap();
    assert!(check.is_ok(), "{:?}", check.errors);
    assert_eq!(check.tracks, 2);
    assert_eq!(catalogs.each_ref().map(|file| std::fs::read(file).unwrap()), published);
    assert!(matches!(&error,
        rbl_export::ExportError::Publication(rbl_export::PublicationError::VerificationRecoveryRequired { cause, .. })
            if cause.to_string().contains("destination volume changed during publication")
    ), "{error:?}");
}

#[test]
fn coordinated_playlist_edits_verify_audio_aliases_on_mounted_filesystems() {
    use rbl_export::device_library::{self, Edit, Format};
    use unicode_normalization::UnicodeNormalization;

    for format in IMAGE_FORMATS.into_iter().chain(["Case-sensitive HFS+"]) {
        let volume = Volume::image(format).unwrap_or_else(|| panic!("could not mount a disposable {format} image"));
        let root = volume.mount.join("export");
        let sources = tempfile::tempdir().unwrap();
        let tracks = tracks(sources.path());
        let playlists = [playlist(8, "Set", vec![0, 1, 0, 2])];
        let owner = SyncSource {
            db_id: 123,
            tree: vec![SyncNode { id: 8, parent: 0, attribute: 0 }],
            ..Default::default()
        };
        let options = ExportOptions { root: volume.root, sync: Some(&owner), ..Default::default() };
        let publish = || export_with_options(&root, &tracks, &playlists, &[], &options, &mut |_| {});
        assert!(publish().unwrap_or_else(|error| panic!("{format}: {error}")).verified);
        let classic = device_library::read(&root, Format::DeviceLibrary).unwrap();
        let first = classic.track(1).unwrap();
        let original = root.join(first.path.trim_start_matches('/'));
        let alias = original.with_file_name(original.file_name().unwrap().to_str().unwrap().to_uppercase().nfd().collect::<String>());
        let alias_path = format!("/{}", alias.strip_prefix(&root).unwrap().to_str().unwrap());
        assert_ne!(first.path, alias_path);

        let dir = root.join(volume.library_dir()).join("rekordbox");
        let one_path = dir.join("exportLibrary.db");
        let writer = rbl_onelibrary::playlists::open_read_write(&one_path).unwrap();
        writer.execute("UPDATE content SET path=?1 WHERE content_id=1", [&alias_path]).unwrap();
        writer.execute_batch(
            "PRAGMA foreign_keys=OFF;
             UPDATE content SET content_id=content_id+200;
             UPDATE playlist_content SET content_id=content_id+200;",
        ).unwrap();
        drop(writer);

        let catalogs = || [std::fs::read(dir.join("export.pdb")).unwrap(), std::fs::read(&one_path).unwrap()];
        let before = catalogs();
        let edit = Edit::Add { playlist: classic.nodes[0].id, tracks: vec![201, 201], duplicates: true };
        let revision = device_library::paired_edit_revision(&root).unwrap_or_else(|error| panic!("{format}: {error}")).unwrap();
        assert_eq!(catalogs(), before);
        if format == "Case-sensitive HFS+" {
            assert!(!alias.exists(), "fixture must distinguish the two spellings");
            std::fs::write(&alias, b"a different recording").unwrap();
            assert!(device_library::apply_paired(&root, &revision, &edit).is_err());
            assert!(rbl_export::plan::preview(&root, &tracks, &playlists, &[], &options).is_err());
            assert_eq!(catalogs(), before);
            std::fs::remove_file(&alias).unwrap();
        }

        assert_eq!(device_library::apply_paired(&root, &revision, &edit).unwrap().changed, 2);
        assert_eq!(device_library::read(&root, Format::OneLibrary).unwrap().track(201).unwrap().path, alias_path);
        let preview = rbl_export::plan::preview(&root, &tracks, &playlists, &[], &options).unwrap();
        assert_eq!((preview.estimate.tracks_kept, preview.estimate.copy_bytes), (3, 0), "{format}");
        let report = publish().unwrap_or_else(|error| panic!("{format}: {error}"));
        assert!(report.verified);
        assert_eq!(report.bytes_copied, 0, "{format}");
        for catalog in [Format::DeviceLibrary, Format::OneLibrary] {
            let after = device_library::read(&root, catalog).unwrap();
            assert_eq!(after.nodes[0].tracks, [201, 202, 201, 203, 201, 201], "{format}");
        }
        assert_eq!(std::fs::read(original).unwrap(), std::fs::read(&tracks[0].source_path).unwrap(), "{format}");
        assert!(publish().unwrap().up_to_date, "{format}");
        eprintln!("verified audio aliases on {format}");
    }
}

#[test]
fn duplicate_playlist_cleanup_keeps_order_and_media_on_fat32() {
    use rbl_export::device_library::{remove_duplicates, review_duplicates};
    use rbl_export::snapshot::Snapshot;

    let volume = Volume::image("MS-DOS FAT32").expect("could not mount a disposable FAT32 image");
    let root = volume.mount.join("export");
    let source = tempfile::tempdir().unwrap();
    let tracks = tracks(source.path());
    let folder = |id, name: &str| SourcePlaylist { folder: true, ..playlist(id, name, Vec::new()) };
    let list = |id, parent_id, name, indices| SourcePlaylist { parent_id, ..playlist(id, name, indices) };
    let playlists = [
        folder(1, "Upstairs"),
        folder(2, "Downstairs"),
        list(3, 1, "Élan", vec![0, 1, 0]),
        list(4, 1, "Élan", vec![0, 1, 0]),
        list(5, 2, "Élan", vec![0, 1, 0]),
        list(6, 1, "Élan", vec![0, 0, 1]),
        list(7, 1, "élan", vec![0, 1, 0]),
        list(8, 1, "E\u{301}lan", vec![0, 1, 0]),
        list(9, 1, "Empty", vec![]),
        list(10, 1, "Empty", vec![]),
    ];
    rbl_export::export(&root, &tracks, &playlists).unwrap();
    let identity = VolumeIdentity::capture(&root).unwrap();
    let review = review_duplicates(&root, &identity).unwrap();
    assert!(review.can_remove);
    assert_eq!(review.groups.len(), 1);
    let group = &review.groups[0];
    assert_eq!(group.parent, ["Upstairs"]);
    assert_eq!(group.tracks, ["Track 1", "Track 2", "Track 1"]);
    let [retained, deleted] = group.playlists.as_slice() else { panic!("expected two duplicate copies"); };
    let before = Snapshot::read(&root).unwrap().one.unwrap();
    let assets: Vec<_> = before.tracks.iter().flat_map(|track| {
        let audio = root.join(track.path.trim_start_matches('/'));
        let dat = root.join(track.analysis.trim_start_matches('/'));
        let ext = dat.with_extension("EXT");
        [audio, dat, ext].map(|path| {
            let contents = std::fs::read(&path).unwrap();
            (path, contents)
        })
    }).collect();

    let selected = [deleted.id].into_iter().collect();
    assert_eq!(remove_duplicates(&root, &identity, &review.revision, &selected).unwrap(), 1);
    assert!(remove_duplicates(&root, &identity, &review.revision, &selected).is_err());
    let snapshot = Snapshot::read(&root).unwrap();
    assert_eq!(snapshot.legacy, snapshot.one);
    let after = snapshot.one.unwrap();
    assert_eq!(before.tracks, after.tracks);
    let projection = |library: &rbl_export::snapshot::Library| library.playlists.iter()
        .filter(|playlist| playlist.id != deleted.id)
        .map(|playlist| (playlist.id, playlist.parent, playlist.name.clone(), playlist.folder, playlist.tracks.clone()))
        .collect::<Vec<_>>();
    assert_eq!(after.playlists.len() + 1, before.playlists.len());
    assert!(after.playlists.iter().any(|playlist| playlist.id == retained.id));
    assert_eq!(projection(&before), projection(&after));
    for (path, contents) in assets {
        assert_eq!(std::fs::read(path).unwrap(), contents);
    }
    assert!(review_duplicates(&root, &identity).unwrap().groups.is_empty());
    assert!(verify(&root).unwrap().is_ok());
}

/// #283: a stick synced once takes a second sync that adds a playlist of
/// tracks it does not hold yet, at the volume's root as the Sync Manager
/// writes it.
#[test]
fn a_stick_takes_another_playlist_on_a_later_sync() {
    for volume in &volumes() {
        let name = &volume.label;
        let root = &volume.mount;
        let src = tempfile::tempdir().unwrap();
        let tracks = tracks(src.path());
        let set = playlist(10, "Set", vec![0, 1]);
        let warm_up = playlist(11, "Warm-up", vec![2]);

        volume.export(root, &tracks[..2], std::slice::from_ref(&set));
        let report = volume.export(root, &tracks, &[set, warm_up]);
        assert_eq!((report.tracks, report.reused), (3, 2), "{name}");

        let check = verify(root).unwrap();
        assert!(check.is_ok(), "{name}: {:?}", check.errors);
        assert_eq!(check.tracks, 3, "{name}");
        assert!(root.join(volume.library_dir()).is_dir(), "{name}: wrong rekordbox root");
        assert!(leftovers(root).is_empty(), "{name}: {:?}", leftovers(root));
    }
}

#[test]
fn device_library_backup_restores_to_a_new_mount() {
    use rbl_export::catalogs::{device_backup, restore_target_revision};

    for format in IMAGE_FORMATS {
        let Some(source) = Volume::image(format) else {
            eprintln!("skipping {format}: could not mount the source image");
            continue;
        };
        let replacement = Volume::image(format).unwrap_or_else(|| panic!("{format}: replacement image"));
        let originals = tempfile::tempdir().unwrap();
        let backups = tempfile::tempdir().unwrap();
        let tracks = tracks(originals.path());
        source.export(&source.mount, &tracks, &[playlist(10, "Set", vec![2, 0, 1])]);
        let asset = format!("{}/Artwork/Caf\u{e9}.jpg", source.library_dir());
        let artwork = source.mount.join(&asset);
        std::fs::create_dir_all(artwork.parent().unwrap()).unwrap();
        std::fs::write(artwork, b"fixture artwork").unwrap();

        let source_identity = VolumeIdentity::capture(&source.mount).unwrap();
        let file_system = mounted_type(&source.mount);
        device_backup::capture(&source.mount, backups.path(), &source_identity, "fixture", format, &file_system)
            .unwrap_or_else(|error| panic!("{format}: capture: {error}"));
        let (archive, _) = device_backup::latest(backups.path()).unwrap().unwrap();
        drop(source);

        let target = &replacement.mount;
        let target_identity = VolumeIdentity::capture(target).unwrap();
        let revision = restore_target_revision(target).unwrap();
        let replacement_audio = Default::default();
        assert!(
            device_backup::restore(&archive, target, &file_system, &source_identity, &revision, &replacement_audio).is_err(),
            "{format}: accepted the detached source identity for the replacement"
        );
        assert!(!target.join(replacement.library_dir()).exists(), "{format}");
        device_backup::restore(&archive, target, &file_system, &target_identity, &revision, &replacement_audio)
            .unwrap_or_else(|error| panic!("{format}: restore: {error}"));
        assert_eq!(std::fs::read(target.join(&asset)).unwrap(), b"fixture artwork", "{format}");
        let restored = verify(target).unwrap();
        assert!(restored.is_ok(), "{format}: {:?}", restored.errors);
        assert_eq!(restored.tracks, 3, "{format}");
        assert!(leftovers(target).is_empty(), "{format}: {:?}", leftovers(target));
    }
}

/// A generation whose databases do not read back is rolled back to the
/// previous one, and recovering again afterwards changes nothing.
#[test]
fn published_invalid_databases_roll_back_on_every_stick_format() {
    for volume in &volumes() {
        let name = &volume.label;
        let root = volume.mount.join("retained");
        let source = tempfile::tempdir().unwrap();
        let tracks = tracks(source.path());
        volume.export(&root, &tracks, &[playlist(10, "Set", (0..tracks.len()).collect())]);

        let databases = ["export.pdb", "exportLibrary.db"]
            .map(|file| PathBuf::from(format!("{}/rekordbox/{file}", volume.library_dir())));
        let original: Vec<Vec<u8>> = databases.iter().map(|p| std::fs::read(root.join(p)).unwrap()).collect();

        // Publish a generation whose databases are garbage, retaining the old one.
        {
            let publication = rbl_core::durable::Publication::new(&root, ".rbxport-publication").unwrap();
            for path in &databases {
                let staged = publication.stage().join(path);
                rbl_core::durable::create_dir_all(staged.parent().unwrap()).unwrap();
                rbl_core::durable::write(&staged, b"invalid generation").unwrap();
            }
            publication.commit_retained(&databases).unwrap();
        }

        assert!(rbl_export::recover(&root).is_err(), "{name}: invalid generation was accepted");
        for (path, bytes) in databases.iter().zip(&original) {
            assert_eq!(&std::fs::read(root.join(path)).unwrap(), bytes, "{name}: {} not rolled back", path.display());
        }
        rbl_export::recover(&root).unwrap_or_else(|e| panic!("{name}: {e}"));
        rbl_export::recover(&root).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(verify(&root).unwrap().is_ok(), "{name}");
        assert!(leftovers(&root).is_empty(), "{name}: {:?}", leftovers(&root));
    }
}

/// A SYNC to several sticks at once, as the Sync Manager runs it: one export
/// per stick on its own thread, all sharing one preparation cache. Each
/// stick ends up with the whole selection and nothing of another's.
#[test]
fn a_sync_writes_every_stick_at_once() {
    let volumes = volumes();
    let source = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let cache = PreparationCache::new(cache_dir.path().to_owned());
    let tracks = tracks(source.path());
    let set = [playlist(10, "Set", (0..tracks.len()).collect())];

    let reports: Vec<ExportReport> = std::thread::scope(|scope| {
        let workers: Vec<_> = volumes
            .into_iter()
            .map(|volume| scope.spawn(|| volume.export_with(&volume.mount, &tracks, &set, Some(&cache))))
            .collect();
        workers.into_iter().map(|worker| worker.join().unwrap()).collect()
    });

    for (volume, report) in volumes.into_iter().zip(&reports) {
        let name = &volume.label;
        assert_eq!(report.tracks, 3, "{name}");
        assert!(report.failed.is_empty() && report.skipped.is_empty(), "{name}: {report:?}");
        let check = verify(&volume.mount).unwrap();
        assert!(check.is_ok(), "{name}: {:?}", check.errors);
        assert_eq!(check.tracks, 3, "{name}");
        assert!(volume.mount.join(volume.library_dir()).is_dir(), "{name}: wrong rekordbox root");
        assert!(leftovers(&volume.mount).is_empty(), "{name}: {:?}", leftovers(&volume.mount));
    }
}

/// A blank exFAT image with 128 KiB clusters, as Windows formats a stick
/// over 32 GB, mounted at a fresh folder; `None` where the tools cannot
/// make one. Detached on drop through [`Volume`].
fn large_cluster_exfat() -> Option<Volume> {
    let dir = tempfile::tempdir().ok()?;
    let image = dir.path().join("stick.dmg");
    let mount = dir.path().join("mnt");
    let run = |command: &mut Command| command.output().ok().filter(|o| o.status.success());
    run(Command::new("hdiutil").args(["create", "-quiet", "-size", "512m", "-layout", "NONE", "-type", "UDIF", "-o"]).arg(&image))?;
    let attached = run(Command::new("hdiutil").args(["attach", "-nomount"]).arg(&image))?;
    let device = String::from_utf8_lossy(&attached.stdout).split_whitespace().next()?.to_owned();
    let formatted = run(Command::new("newfs_exfat").args(["-b", "131072", "-v", "RBXTEST", &device]));
    std::fs::create_dir_all(&mount).ok()?;
    let mounted = formatted.and_then(|_| run(Command::new("diskutil").args(["mount", "-mountPoint"]).arg(&mount).arg(&device)));
    if mounted.is_none() {
        let _ = Command::new("hdiutil").args(["detach", "-quiet", "-force", &device]).status();
        return None;
    }
    Some(Volume { label: "exFAT, 128 KiB clusters".into(), mount, root: None, image: Some(dir) })
}

/// The space a sync says it needs covers what it really takes at its fullest
/// on a stick with large clusters, AppleDouble companions included, so a
/// sync the check lets start does not run out of room part way (#591).
/// [OBS 2026-10-19, macOS 26] 120 tracks: estimated peak 727,131,648 B,
/// sampled 725,483,520 B; 4 KiB rounding had said 457,576,388 B.
#[test]
fn the_space_check_covers_a_large_cluster_stick() {
    let Some(volume) = large_cluster_exfat() else {
        eprintln!("skipping: could not make a 128 KiB-cluster exFAT image here");
        return;
    };
    assert_eq!(rbl_export::plan::allocation_unit(&volume.mount), 128 * 1024);
    let source = tempfile::tempdir().unwrap();
    let art = source.path().join("art.jpg");
    std::fs::write(&art, vec![0xff_u8; 30_000]).unwrap();
    let tracks: Vec<SourceTrack> = (1..=40_u64)
        .map(|id| {
            let path = source.path().join(format!("track-{id}.mp3"));
            std::fs::write(&path, vec![id as u8; 500_000 + (id as usize * 7_919_191) % 6_000_000]).unwrap();
            let anlz = |n: usize| rbl_anlz::AnlzBuilder::new().path("/x.mp3").waveform_preview(b"PWAV", &vec![7_u8; n]).finish();
            SourceTrack {
                id, source_path: path, title: format!("Track {id}"), artist: format!("Artist {}", id % 7),
                album: format!("Album {}", id % 13), duration_sec: 120, sample_rate: 44_100,
                analysis: vec![("DAT".into(), anlz(2_000)), ("EXT".into(), anlz(40_000)), ("2EX".into(), anlz(200_000))],
                artwork: (id % 3 == 0).then(|| art.clone()),
                ..Default::default()
            }
        })
        .collect();
    let set = [playlist(10, "Set", (0..tracks.len()).collect())];
    let tree = set.iter().map(|p| SyncNode { id: p.id, parent: 0, attribute: 0 }).collect();
    let sync = SyncSource { db_id: 123, tree, automatic: false, cloud_db_id: 0 };
    let options = ExportOptions { sync: Some(&sync), ..Default::default() };
    let plan = rbl_export::plan::preview(&volume.mount, &tracks, &set, &[], &options).unwrap();
    assert!(!plan.unknown_size);

    let free = || fs2::available_space(&volume.mount).unwrap();
    let before = free();
    let done = std::sync::atomic::AtomicBool::new(false);
    let fullest = std::thread::scope(|scope| {
        let sampler = scope.spawn(|| {
            let mut least = u64::MAX;
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                least = least.min(free());
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            least
        });
        let report = export_with_options(&volume.mount, &tracks, &set, &[], &options, &mut |_| {}).unwrap();
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(report.failed.is_empty(), "{report:?}");
        before - sampler.join().unwrap().min(free())
    });
    let used = before - free();
    assert!(plan.peak_bytes >= fullest, "estimated peak {} < used at the fullest {fullest}", plan.peak_bytes);
    // And not so far over that it turns away a sync that fits.
    assert!(plan.peak_bytes <= fullest + fullest / 20, "estimated peak {} far over {fullest}", plan.peak_bytes);
    let net = u64::try_from(plan.net_additional_bytes).unwrap();
    assert!(net.abs_diff(used) <= used / 100, "estimated {net}, used {used}");
}

/// A Journaled HFS+ image at its root: what rbxport's Format HFS+ and Disk
/// Utility make, mounted read-write as macOS mounts it.
fn hfs_plus() -> Option<Volume> {
    let volume = Volume::image("JHFS+");
    if volume.is_none() {
        eprintln!("skipping Journaled HFS+: hdiutil could not create or attach an image here");
    }
    volume
}

/// The Sync Manager's SYNC to an HFS+ stick: the hidden `.PIONEER` root
/// rekordbox uses there, then a resync that adds a playlist and one that
/// drops a track (#285).
///
/// [OBS 2026-10-13, macOS 26, `hdiutil` image]: HFS+ stores names in NFD
/// but, unlike FAT32 and exFAT, renames and deletes them by either form,
/// and accepts `F_FULLFSYNC`; plain and case-sensitive HFS+ behave the same.
#[test]
fn an_hfs_plus_stick_takes_a_sync_and_its_resyncs_under_the_hidden_root() {
    let Some(volume) = hfs_plus() else { return };
    let root = &volume.mount;
    let src = tempfile::tempdir().unwrap();
    let tracks = tracks(src.path());
    let set = SourcePlaylist { id: 10, name: "Set".into(), track_indices: vec![0, 1], ..Default::default() };
    let added = SourcePlaylist { id: 11, name: "Warm-up".into(), track_indices: vec![2], ..Default::default() };
    let node = |id| SyncNode { id, parent: 0, attribute: 0 };
    let sync = |tracks: &[SourceTrack], playlists: &[SourcePlaylist], tree: Vec<SyncNode>| {
        let source = SyncSource { db_id: 123, tree, automatic: false, cloud_db_id: 0 };
        let options = ExportOptions { sync: Some(&source), root: Some(ExportRoot::Hidden), ..Default::default() };
        export_with_options(root, tracks, playlists, &[], &options, &mut |_| {}).unwrap()
    };

    let first = sync(&tracks[..2], std::slice::from_ref(&set), vec![node(10)]);
    assert_eq!((first.tracks, first.failed.len()), (2, 0));
    let second = sync(&tracks, &[set.clone(), added], vec![node(10), node(11)]);
    assert_eq!((second.tracks, second.reused, second.failed.len()), (3, 2, 0));
    let set = SourcePlaylist { track_indices: vec![0], ..set };
    let third = sync(&tracks[..1], &[set], vec![node(10)]);
    assert_eq!((third.removed, third.failed.len()), (2, 0));

    assert!(root.join(".PIONEER/rekordbox/exportLibrary.db").is_file());
    assert!(!root.join("PIONEER").exists());
    let check = verify(root).unwrap();
    assert!(check.is_ok(), "{:?}", check.errors);
    assert_eq!(check.tracks, 1);
    assert!(root.join("Contents/Bj\u{f6}rk/Album/Kes\u{e4} (On Kaunis).mp3").is_file());
    assert!(leftovers(root).is_empty(), "{:?}", leftovers(root));
}

/// A stick mounted read-only, as Linux mounts a Journaled HFS+ volume
/// without `force` (AlphaTheta's players pass `force`; see alphatheta-docs
/// `devices/xdj-rx3/operating-system/storage-mounting.md`), is refused
/// before anything is written, with the system's reason (#285).
#[test]
fn a_read_only_hfs_plus_stick_is_refused_up_front_with_the_reason() {
    let Some(volume) = hfs_plus() else { return };
    let src = tempfile::tempdir().unwrap();
    let tracks = tracks(src.path());
    volume.export(&volume.mount, &tracks, &[playlist(10, "Set", (0..tracks.len()).collect())]);
    let before = verify(&volume.mount).unwrap();

    let image = volume.image.as_ref().unwrap().path().join("stick.dmg");
    assert!(Command::new("hdiutil").args(["detach", "-quiet", "-force"]).arg(&volume.mount).status().unwrap().success());
    let attached = Command::new("hdiutil")
        .args(["attach", "-quiet", "-readonly", "-nobrowse", "-mountpoint"])
        .arg(&volume.mount)
        .arg(&image)
        .status()
        .unwrap();
    assert!(attached.success());

    let source = SyncSource { db_id: 123, tree: vec![SyncNode { id: 10, parent: 0, attribute: 0 }], automatic: false, cloud_db_id: 0 };
    let options = ExportOptions { sync: Some(&source), root: volume.root, ..Default::default() };
    let lists = [playlist(10, "Set", vec![0])];
    let error = export_with_options(&volume.mount, &tracks[..1], &lists, &[], &options, &mut |_| {}).unwrap_err();
    let rbl_export::ExportError::Io(io) = &error else { panic!("{error:?}") };
    assert_eq!(io.kind(), std::io::ErrorKind::ReadOnlyFilesystem, "{error}");
    assert!(error.to_string().contains("Read-only file system"), "{error}");
    let after = verify(&volume.mount).unwrap();
    assert_eq!((after.tracks, after.is_ok()), (before.tracks, true));
}

/// The app's destination guard on a stick that stays where it is (#778,
/// #708: syncs refused with "The destination changed since export started"
/// on sticks nobody had touched). The tests above export without the guard,
/// so they cannot show that the identity `reserve_export` captures on the
/// mount root still matches what the export reopens at each of its checks.
/// Here one identity passes a first export, a no-op resync and a resync that
/// removes a track on every format, FAT32 and exFAT included.
#[test]
fn the_destination_guard_passes_a_stick_that_stays_put_through_an_export_and_its_resyncs() {
    for volume in &volumes() {
        let name = &volume.label;
        let root = &volume.mount;
        let src = tempfile::tempdir().unwrap();
        let tracks = tracks(src.path());
        let every = |tracks: &[SourceTrack]| vec![playlist(10, "Set", (0..tracks.len()).collect())];
        let identity = VolumeIdentity::capture(root).unwrap_or_else(|e| panic!("{name}: {e}"));

        let first = volume.export_guarded(root, &tracks, &every(&tracks), &identity).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(first.tracks, 3, "{name}");
        let again = volume.export_guarded(root, &tracks, &every(&tracks), &identity).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!((again.up_to_date, again.reused), (true, 3), "{name}");
        let fewer = volume.export_guarded(root, &tracks[1..], &every(&tracks[1..]), &identity).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(fewer.removed, 1, "{name}");

        identity.check(root).unwrap_or_else(|e| panic!("{name}: {e}"));
        let check = verify(root).unwrap();
        assert!(check.is_ok(), "{name}: {:?}", check.errors);
        assert_eq!(check.tracks, 2, "{name}");
        assert!(leftovers(root).is_empty(), "{name}: {:?}", leftovers(root));
    }
}

/// Detaches whatever is attached at `mount`, as pulling the stick does, while
/// this process still holds a handle on its root.
fn detach(mount: &Path) {
    let status = Command::new("hdiutil").args(["detach", "-quiet", "-force"]).arg(mount).status().unwrap();
    assert!(status.success(), "could not detach {}", mount.display());
}

/// A second blank image in `format`, attached but not mounted. It takes its
/// device while the first image is still attached, because macOS hands a
/// detached device's number to the next one attached and the guard compares
/// device and inode; a replacement that reused the number would be a
/// different question. Detached on drop.
struct Unmounted {
    device: String,
    _image: tempfile::TempDir,
}

fn unmounted(format: &str) -> Option<Unmounted> {
    let dir = tempfile::tempdir().ok()?;
    let image = dir.path().join("other.dmg");
    let run = |command: &mut Command| command.output().ok().filter(|o| o.status.success());
    run(Command::new("hdiutil").args(["create", "-quiet", "-size", "64m", "-fs", format, "-volname", "RBXTEST", "-o"]).arg(&image))?;
    let attached = run(Command::new("hdiutil").args(["attach", "-nomount"]).arg(&image))?;
    // One line per device; the filesystem is on the last one, whether the
    // image has a partition map (`/dev/diskNs1`) or not (`/dev/diskN`).
    let listing = String::from_utf8_lossy(&attached.stdout);
    let device = listing.lines().rev().find_map(|line| line.split_whitespace().next())?.to_owned();
    Some(Unmounted { device, _image: dir })
}

impl Drop for Unmounted {
    fn drop(&mut self) {
        let _ = Command::new("hdiutil").args(["detach", "-quiet", "-force", &self.device]).status();
    }
}

/// Exercises the real filesystem lookup, without the unit tests' FAT override.
#[test]
fn a_mounted_fat32_image_refuses_an_oversized_source_before_writing() {
    let volume = Volume::image("MS-DOS FAT32").expect("mount disposable FAT32 image");
    let mount = &volume.mount;
    assert_eq!(mounted_type(mount), "msdos");

    let source = tempfile::tempdir().unwrap();
    let path = source.path().join("long-mix.mp3");
    let oversized = u64::from(u32::MAX) + 1;
    std::fs::File::create(&path).unwrap().set_len(oversized).unwrap();
    let tracks = [SourceTrack {
        id: 1,
        title: "Long Mix".into(),
        source_path: path,
        ..Default::default()
    }];
    let entries = || {
        std::fs::read_dir(mount).unwrap().map(|entry| entry.unwrap().file_name())
            .collect::<std::collections::BTreeSet<_>>()
    };
    let before = entries();
    let mut progress = Vec::new();
    let error = rbl_export::export_cancellable(
        mount, &tracks, &[], &[], &ExportOptions::default(),
        &mut |event| progress.push(event.stage.to_owned()),
        &|| false,
    ).unwrap_err();

    assert!(matches!(&error, rbl_export::ExportError::Conflict(message)
        if message.contains("FAT32 stick holds no file of 4294967296 bytes")
            && message.contains("'Long Mix'")), "{error}");
    assert!(progress.is_empty(), "reported progress before refusing: {progress:?}");
    assert_eq!(entries(), before, "wrote to the FAT32 image before refusing");
}

/// The guard's positive control on real volume mounts, in the order a
/// replaced stick goes through. The image the identity was captured on is
/// detached, which leaves its mount path a plain folder on the boot volume;
/// then another image of the same format is mounted at that path. Both are
/// refused before anything is written, and the refusal names both identities
/// from the compared handles (#806, #1008). A fresh capture on the
/// replacement passes, as a new reservation would. Images only, whatever
/// `RBX_REAL_USB` says: no real stick can be swapped under a test.
#[test]
fn another_volume_at_the_same_mount_path_is_refused_before_any_write() {
    use std::os::unix::fs::MetadataExt;

    let identity_label = |path: &Path| {
        let metadata = std::fs::metadata(path).unwrap();
        format!("dev {} ino {}", metadata.dev(), metadata.ino())
    };
    for format in IMAGE_FORMATS {
        let Some(volume) = Volume::image(format) else {
            eprintln!("skipping {format}: hdiutil could not create or attach an image here");
            continue;
        };
        let Some(other) = unmounted(format) else {
            eprintln!("skipping {format}: hdiutil could not create or attach a second image here");
            continue;
        };
        let name = &volume.label;
        let mount = &volume.mount;
        let kind = mounted_type(mount);
        let src = tempfile::tempdir().unwrap();
        let tracks = tracks(src.path());
        let set = [playlist(10, "Set", (0..tracks.len()).collect())];
        let original_label = identity_label(mount);
        let identity = VolumeIdentity::capture(mount).unwrap_or_else(|e| panic!("{name}: {e}"));
        let expected_refusal = |current| {
            format!("The destination changed since export started (at start: {original_label}; now: {current})")
        };
        let report = volume.export_guarded(mount, &tracks, &set, &identity).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(report.tracks, 3, "{name}");

        // Pulled and not yet replaced: the path names an empty folder, as a
        // `/Volumes/<name>` macOS could not remove does. Stands whether or
        // not hdiutil left the mount folder behind.
        detach(mount);
        std::fs::create_dir_all(mount).unwrap();
        let folder_label = identity_label(mount);
        assert_ne!(folder_label, original_label, "{name}: fixture folder must differ from the original");
        let stale = volume.export_guarded(mount, &tracks, &set, &identity).unwrap_err();
        assert_eq!(stale.to_string(), expected_refusal(&folder_label), "{name}: detached");
        assert_eq!(std::fs::read_dir(mount).unwrap().count(), 0, "{name}: wrote into the empty mount folder");

        // Another volume of the same kind under the same path.
        let mounted = Command::new("diskutil").args(["mount", "-mountPoint"]).arg(mount).arg(&other.device).output().unwrap();
        assert!(
            mounted.status.success(),
            "{name}: could not mount {} at {}: {}",
            other.device,
            mount.display(),
            String::from_utf8_lossy(&mounted.stderr)
        );
        assert_eq!(mounted_type(mount), kind, "{name}: the replacement is not the same kind of volume");
        let new_label = identity_label(mount);
        assert_ne!(new_label, original_label, "{name}: replacement must differ from the original");
        assert_ne!(new_label, folder_label, "{name}: replacement must differ from the detached folder");
        let replaced = volume.export_guarded(mount, &tracks, &set, &identity).unwrap_err();
        assert_eq!(replaced.to_string(), expected_refusal(&new_label), "{name}: replaced");
        eprintln!("[OBS] {name}: replacement refused: {replaced}");
        for entry in ["Contents", "PIONEER", ".PIONEER", ".rbxport-write.lock"] {
            assert!(!mount.join(entry).exists(), "{name}: {entry} was written to the replacement");
        }
        assert!(leftovers(mount).is_empty(), "{name}: {:?}", leftovers(mount));
        let fresh = VolumeIdentity::capture(mount).unwrap_or_else(|e| panic!("{name}: {e}"));
        fresh.check(mount).unwrap_or_else(|e| panic!("{name}: {e}"));
        drop(other);

        // The first image attached again at the same path, as a stick pulled
        // and pushed back in. Recorded, not asserted: whether the OS reuses
        // its device number decides it.
        let image = volume.image.as_ref().unwrap().path().join("stick.dmg");
        let back = Command::new("hdiutil").args(["attach", "-quiet", "-nobrowse", "-mountpoint"]).arg(mount).arg(&image).status().unwrap();
        assert!(back.success(), "{name}: could not attach the first image again");
        match identity.check(mount) {
            Ok(()) => eprintln!("[OBS] {name}: the same image attached again at the same path keeps its identity"),
            Err(e) => eprintln!("[OBS] {name}: the same image attached again at the same path is refused: {e}"),
        }
    }
}
