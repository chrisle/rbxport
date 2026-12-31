//! Opt-in pre-intent barriers for a private stage on macOS FAT.
//!
//! The serial path flushes every staged file and directory with its own
//! `F_FULLFSYNC`, which on FAT asks the drive to flush its whole cache each
//! time. Here each is written out with a blocking `fsync` instead, then one
//! `F_FULLFSYNC` drains the drive cache before publication intent is written.
//! Apple documents `F_FULLFSYNC` as an `fsync` followed by asking the drive to
//! flush all buffered data, so the one barrier covers every `fsync` before it
//! on the same device [OBS `man 2 fcntl`, macOS 26].
//!
//! Only the pre-intent staging barriers change. Journal, rename, recovery,
//! retirement, verification and post-publication barriers are untouched.
//! Anything this cannot vouch for answers [`Step::Fallback`], and the caller
//! then runs the serial path in full: refusing to batch is always safe.
#[cfg(any(target_os = "macos", test))]
use std::path::Path;
use std::{io, path::PathBuf};

/// One batched step's outcome.
#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Done,
    /// Not an error: the batch can no longer vouch for the stage, so the
    /// serial path must redo every flush.
    Fallback,
}

/// Syncs every file, then every directory (children before parents), then
/// issues the final barrier. Real errors stop the commit; "unsupported" or a
/// [`Step::Fallback`] stops the batch and returns `Ok(false)`.
#[cfg(any(target_os = "macos", test))]
fn sequence(
    files: &[PathBuf],
    directories: &[PathBuf],
    mut sync: impl FnMut(&Path, bool) -> io::Result<Step>,
    barrier: impl FnOnce() -> io::Result<Step>,
) -> io::Result<bool> {
    for (paths, directory) in [(files, false), (directories, true)] {
        for path in paths {
            match sync(path, directory) {
                Ok(Step::Done) => {}
                Ok(Step::Fallback) => return Ok(false),
                Err(error) if super::unsupported(&error) => return Ok(false),
                Err(error) => return Err(error),
            }
        }
    }
    match barrier() {
        Ok(step) => Ok(step == Step::Done),
        Err(error) if super::unsupported(&error) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Batch the pre-intent barriers if the stage is on macOS FAT. `files` and
/// `directories` are relative to the stage; the stage itself is the empty
/// path. Returns whether every barrier was issued here; `Ok(false)` leaves
/// them all to the serial path.
#[cfg_attr(not(target_os = "macos"), allow(clippy::unnecessary_wraps, reason = "the shared staged-sync callback must propagate macOS I/O errors"))]
pub(super) fn flush(
    publication: &super::Publication,
    files: &[PathBuf],
    directories: &[PathBuf],
) -> io::Result<bool> {
    #[cfg(target_os = "macos")]
    {
        macos::flush(publication, files, directories, macos::is_msdos)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (publication, files, directories);
        Ok(false)
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::{io, Path, PathBuf, Step};
    use rustix::fs::{Mode, OFlags};
    use std::{collections::BTreeMap, fs::File, os::unix::fs::MetadataExt};

    type Identity = (u64, u64);

    fn identity(file: &File) -> io::Result<Identity> {
        let metadata = file.metadata()?;
        Ok((metadata.dev(), metadata.ino()))
    }

    /// Whether the stage is on FAT (`msdos`, kernel or `FSKit` driver). exFAT
    /// and everything else keep the serial path.
    pub(super) fn is_msdos(stage: &File) -> io::Result<bool> {
        let stats = rustix::fs::fstatfs(stage)?;
        Ok(stats
            .f_fstypename
            .iter()
            .map(|&byte| u8::try_from(byte).unwrap_or_default())
            .take_while(|&byte| byte != 0)
            .eq(b"msdos".iter().copied()))
    }

    /// Opens `path` one component at a time relative to `stage`, never
    /// following a symlink. `None` when a component is a link, has the wrong
    /// type, or is on another device: the batch cannot vouch for it. Only
    /// one path's descriptors are live at a time.
    fn open(stage: &File, path: &Path, directory: bool, device: u64) -> io::Result<Option<File>> {
        let mut current = stage.try_clone()?;
        let components: Vec<_> = path.components().collect();
        for (index, component) in components.iter().enumerate() {
            let std::path::Component::Normal(name) = component else {
                return Ok(None);
            };
            let dir = directory || index + 1 < components.len();
            let access = if dir {
                OFlags::RDONLY | OFlags::DIRECTORY
            } else {
                OFlags::WRONLY
            };
            let flags = access | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
            current = match rustix::io::retry_on_intr(|| {
                rustix::fs::openat(&current, *name, flags, Mode::empty())
            }) {
                Ok(fd) => File::from(fd),
                // A symlink (ELOOP), a non-directory where one is needed,
                // a directory where a file is (EISDIR), or a FIFO with no
                // reader (ENXIO): the wrong type, as checked below.
                Err(
                    rustix::io::Errno::LOOP
                    | rustix::io::Errno::NOTDIR
                    | rustix::io::Errno::ISDIR
                    | rustix::io::Errno::NXIO,
                ) => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            let metadata = current.metadata()?;
            if metadata.dev() != device
                || (dir && !metadata.is_dir())
                || (!dir && !metadata.is_file())
            {
                return Ok(None);
            }
        }
        Ok(Some(current))
    }

    pub(super) struct Batch {
        root: File,
        stage: File,
        stage_path: PathBuf,
        stage_name: std::ffi::OsString,
        stage_identity: Identity,
        device: u64,
        files: Vec<PathBuf>,
        directories: Vec<PathBuf>,
        expected: BTreeMap<(PathBuf, bool), Identity>,
    }

    /// Admission. `Ok(None)` (and any error, which the caller treats the
    /// same way) keeps the serial path, so serial reports its own errors.
    pub(super) fn prepare(
        publication: &super::super::Publication,
        files: &[PathBuf],
        directories: &[PathBuf],
        admit: impl FnOnce(&File) -> io::Result<bool>,
    ) -> io::Result<Option<Batch>> {
        if files.is_empty() {
            return Ok(None);
        }
        let root = File::open(&publication.root)?;
        // Deliberately exact, unlike `root_unchanged`: the batch syncs through
        // this open descriptor, and the FAT-root drift tolerance judges a
        // path, which could name a different directory than the descriptor.
        // A FAT root whose inode drifted therefore takes the serial path,
        // which is safe and reports its own errors (#778).
        if same_file::Handle::from_file(root.try_clone()?)? != publication.root_handle {
            return Ok(None);
        }
        let stage_path = publication.stage.path().to_owned();
        let Some(stage_name) = stage_path.file_name().map(ToOwned::to_owned) else {
            return Ok(None);
        };
        let device = root.metadata()?.dev();
        let Some(stage) = open(&root, Path::new(&stage_name), true, device)? else {
            return Ok(None);
        };
        if !admit(&stage)? {
            return Ok(None);
        }
        let mut expected = BTreeMap::new();
        for (list, directory) in [(files, false), (directories, true)] {
            for path in list {
                let Some(file) = open(&stage, path, directory, device)? else {
                    return Ok(None);
                };
                expected.insert((path.clone(), directory), identity(&file)?);
            }
        }
        Ok(Some(Batch {
            stage_identity: identity(&stage)?,
            root,
            stage,
            stage_path,
            stage_name,
            device,
            files: files.to_vec(),
            directories: directories.to_vec(),
            expected,
        }))
    }

    /// A sync call on one descriptor: `fsync` or `F_FULLFSYNC`.
    type Call<'a> = &'a dyn Fn(&File) -> rustix::io::Result<()>;

    impl Batch {
        /// `fsync` each admitted entry, then the stage's barrier
        /// ([`drive_barrier`]). A changed
        /// identity (FAT derives its inode numbers) falls back rather than
        /// failing the export; I/O errors fail it, naming the path.
        pub(super) fn sync(&self) -> io::Result<bool> {
            self.sync_with(&|file| rustix::fs::fsync(file), &|file| {
                rustix::fs::fcntl_fullfsync(file)
            })
        }

        /// [`Self::sync`] with the `fsync` and `F_FULLFSYNC` calls supplied,
        /// so a test can stand in for a stick that fails either.
        fn sync_with(&self, fsync: Call<'_>, full: Call<'_>) -> io::Result<bool> {
            let at = |path: &Path| self.stage_path.join(path);
            super::sequence(
                &self.files,
                &self.directories,
                |path, directory| {
                    let Some(file) = open(&self.stage, path, directory, self.device)
                        .map_err(super::super::at("open staged", &at(path)))?
                    else {
                        return Ok(Step::Fallback);
                    };
                    let current =
                        identity(&file).map_err(super::super::at("inspect staged", &at(path)))?;
                    if self.expected.get(&(path.to_owned(), directory)) != Some(&current) {
                        return Ok(Step::Fallback);
                    }
                    // Any error but "unsupported" fails, EIO included: this
                    // is the staged data not reaching the device.
                    barrier(fsync, &file, "sync staged", &at(path))
                },
                || {
                    let anchor = open(&self.root, Path::new(&self.stage_name), true, self.device)
                        .map_err(super::super::at("open staged", &self.stage_path))?;
                    let anchor = anchor
                        .map(|file| identity(&file))
                        .transpose()
                        .map_err(super::super::at("inspect staged", &self.stage_path))?;
                    if anchor != Some(self.stage_identity) {
                        return Ok(Step::Fallback);
                    }
                    drive_barrier(fsync, full, &self.stage, &self.stage_path)
                },
            )
        }
    }

    /// Runs one sync, retrying EINTR as `File::sync_all` does. "Unsupported"
    /// is a fallback, checked before path context hides the OS error code.
    fn barrier(call: Call<'_>, file: &File, action: &'static str, path: &Path) -> io::Result<Step> {
        match rustix::io::retry_on_intr(|| call(file)).map_err(io::Error::from) {
            Ok(()) => Ok(Step::Done),
            Err(error) if super::super::unsupported(&error) => Ok(Step::Fallback),
            Err(error) => Err(super::super::at(action, path)(error)),
        }
    }

    /// The final drive-cache barrier on the stage, under the shared rule in
    /// [`super::super::full_sync_after_fsync`]: `fsync` of the stage, then
    /// `F_FULLFSYNC` of the same descriptor, so the EIO rule's precondition
    /// holds here and not just because an earlier step happened to sync the
    /// stage. A missing barrier (unsupported, or rejected by the drive, #525)
    /// is a [`Step::Fallback`], not a success: the batch never claims a
    /// barrier it did not get, and the serial path then re-runs every
    /// per-entry `fsync` and applies the same rule to each `F_FULLFSYNC`.
    /// An error from the `fsync` fails as a per-entry one does; every other
    /// `F_FULLFSYNC` error fails as before.
    fn drive_barrier(
        fsync: Call<'_>,
        full: Call<'_>,
        stage: &File,
        path: &Path,
    ) -> io::Result<Step> {
        let full = || rustix::io::retry_on_intr(|| full(stage)).map_err(io::Error::from);
        match super::super::full_sync_after_fsync(|| fsync(stage), full) {
            Ok(super::super::DriveBarrier::Done) => Ok(Step::Done),
            Ok(super::super::DriveBarrier::Missing) => Ok(Step::Fallback),
            Err(error) if super::super::unsupported(&error) => Ok(Step::Fallback),
            Err(error) => Err(super::super::at("flush staged", path)(error)),
        }
    }

    pub(super) fn flush(
        publication: &super::super::Publication,
        files: &[PathBuf],
        directories: &[PathBuf],
        admit: impl FnOnce(&File) -> io::Result<bool>,
    ) -> io::Result<bool> {
        // Admission failure keeps the serial path, including its errors.
        // Once admitted, real sync failures must stop the commit.
        match prepare(publication, files, directories, admit) {
            Ok(Some(batch)) => batch.sync(),
            Ok(None) | Err(_) => Ok(false),
        }
    }

    #[cfg(test)]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    mod tests {
        use super::*;

        #[test]
        fn staged_barrier_descriptor_walk_refuses_links_special_files_and_foreign_device() {
            let root = tempfile::tempdir().unwrap();
            std::fs::create_dir(root.path().join("directory")).unwrap();
            std::fs::write(root.path().join("directory/file"), b"image").unwrap();
            std::os::unix::fs::symlink("directory", root.path().join("alias")).unwrap();
            std::os::unix::fs::symlink("directory/file", root.path().join("link")).unwrap();
            let stage = File::open(root.path()).unwrap();
            let device = stage.metadata().unwrap().dev();
            assert!(open(&stage, Path::new("directory/file"), false, device)
                .unwrap()
                .is_some());
            assert!(open(&stage, Path::new("alias/file"), false, device)
                .unwrap()
                .is_none());
            assert!(open(&stage, Path::new("link"), false, device)
                .unwrap()
                .is_none());
            assert!(open(&stage, Path::new("directory"), false, device)
                .unwrap()
                .is_none());
            assert!(open(&stage, Path::new("directory/file"), true, device)
                .unwrap()
                .is_none());
            assert!(open(
                &stage,
                Path::new("directory/file"),
                false,
                device.wrapping_add(1)
            )
            .unwrap()
            .is_none());
            assert!(open(&stage, Path::new("../outside"), false, device)
                .unwrap()
                .is_none());
            // A real failure is an error, not a refusal.
            assert_eq!(
                open(&stage, Path::new("directory/missing"), false, device)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::NotFound
            );
        }

        fn staged(root: &Path) -> (super::super::super::Publication, Vec<PathBuf>, Vec<PathBuf>) {
            let publication = super::super::super::Publication::new(root, ".journal").unwrap();
            std::fs::create_dir_all(publication.stage().join("a/b")).unwrap();
            std::fs::write(publication.stage().join("a/b/one"), b"one").unwrap();
            std::fs::write(publication.stage().join("two"), b"two").unwrap();
            let files = vec![PathBuf::from("a/b/one"), PathBuf::from("two")];
            let directories = vec![PathBuf::from("a/b"), PathBuf::from("a"), PathBuf::new()];
            (publication, files, directories)
        }

        /// The test volume is not FAT, so admit it explicitly: this runs the
        /// real descriptor walk, `fsync` and `F_FULLFSYNC` that production
        /// runs on FAT.
        #[test]
        fn staged_barrier_syncs_real_descriptors_when_admitted() {
            let root = tempfile::tempdir().unwrap();
            let (publication, files, directories) = staged(root.path());
            assert!(!is_msdos(&File::open(publication.stage()).unwrap()).unwrap());
            assert!(
                !flush(&publication, &files, &directories, is_msdos).unwrap(),
                "not FAT: serial"
            );
            assert!(
                !flush(&publication, &[], &directories, |_| Ok(true)).unwrap(),
                "nothing staged: serial"
            );
            assert!(flush(&publication, &files, &directories, |_| Ok(true)).unwrap());
        }

        /// FAT derives inode numbers. If one changes between admission and
        /// sync, the batch falls back to serial instead of failing the export.
        #[test]
        fn staged_barrier_falls_back_when_an_identity_changes_after_admission() {
            let root = tempfile::tempdir().unwrap();
            let (publication, files, directories) = staged(root.path());
            let batch = prepare(&publication, &files, &directories, |_| Ok(true))
                .unwrap()
                .unwrap();
            let image = publication.stage().join("two");
            std::fs::remove_file(&image).unwrap();
            std::fs::write(publication.stage().join("other"), b"hold the old inode").unwrap();
            std::fs::write(&image, b"two").unwrap();
            assert!(!batch.sync().unwrap());

            // A link swapped in for a directory also falls back.
            let batch = prepare(&publication, &files, &directories, |_| Ok(true))
                .unwrap()
                .unwrap();
            std::fs::rename(
                publication.stage().join("a"),
                publication.stage().join("moved"),
            )
            .unwrap();
            std::os::unix::fs::symlink("moved", publication.stage().join("a")).unwrap();
            assert!(!batch.sync().unwrap());
        }

        /// A staged file removed after admission is a real failure, reported
        /// with its path, as the serial path would.
        #[test]
        fn staged_barrier_names_the_path_of_a_real_failure() {
            let root = tempfile::tempdir().unwrap();
            let (publication, files, directories) = staged(root.path());
            let batch = prepare(&publication, &files, &directories, |_| Ok(true))
                .unwrap()
                .unwrap();
            std::fs::remove_file(publication.stage().join("a/b/one")).unwrap();
            let error = batch.sync().unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::NotFound);
            assert!(error.to_string().contains("a/b/one"), "{error}");
        }

        #[test]
        fn staged_barrier_retries_interrupted_syncs_and_falls_back_on_unsupported() {
            let file = tempfile::tempfile().unwrap();
            thread_local! { static CALLS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) }; }
            fn twice_interrupted(_: &File) -> rustix::io::Result<()> {
                CALLS.with(|calls| {
                    calls.set(calls.get() + 1);
                    if calls.get() <= 2 {
                        Err(rustix::io::Errno::INTR)
                    } else {
                        Ok(())
                    }
                })
            }
            assert_eq!(
                barrier(&twice_interrupted, &file, "sync staged", Path::new("x")).unwrap(),
                Step::Done
            );
            assert_eq!(CALLS.with(std::cell::Cell::get), 3);
            let unsupported: fn(&File) -> rustix::io::Result<()> =
                |_| Err(rustix::io::Errno::NOTSUP);
            assert_eq!(
                barrier(&unsupported, &file, "flush staged", Path::new("x")).unwrap(),
                Step::Fallback
            );
            let failing: fn(&File) -> rustix::io::Result<()> = |_| Err(rustix::io::Errno::IO);
            let error = barrier(&failing, &file, "flush staged", Path::new("stage/x")).unwrap_err();
            assert!(error.to_string().contains("stage/x"), "{error}");
            let source = std::error::Error::source(error.get_ref().unwrap()).unwrap();
            assert_eq!(
                source.downcast_ref::<io::Error>().unwrap().raw_os_error(),
                Some(5)
            );
        }

        fn os_error_of(error: &io::Error) -> Option<i32> {
            error
                .get_ref()
                .and_then(|inner| std::error::Error::source(inner))
                .and_then(|source| source.downcast_ref::<io::Error>())
                .map_or(error.raw_os_error(), io::Error::raw_os_error)
        }

        /// A stick on the pre-FSKit FAT driver that rejects SYNCHRONIZE
        /// CACHE fails the final `F_FULLFSYNC` with EIO after every staged
        /// entry and the stage itself were `fsync`ed (#525). The batch does
        /// not claim that barrier: it falls back, the serial path re-runs
        /// every flush, and the generation is published.
        #[test]
        fn staged_barrier_falls_back_when_the_drive_rejects_the_final_cache_flush() {
            use std::cell::RefCell;
            let root = tempfile::tempdir().unwrap();
            let (publication, files, directories) = staged(root.path());
            let events = RefCell::new(Vec::new());
            let fsync = |file: &File| {
                events.borrow_mut().push("fsync");
                rustix::fs::fsync(file)
            };
            let rejected = |_: &File| {
                events.borrow_mut().push("full");
                Err(rustix::io::Errno::IO)
            };
            let batch = prepare(&publication, &files, &directories, |_| Ok(true))
                .unwrap()
                .unwrap();
            assert!(
                !batch.sync_with(&fsync, &rejected).unwrap(),
                "fallback, not done"
            );
            // Five entries, then the stage's own fsync just before the barrier.
            let entries = files.len() + directories.len();
            assert_eq!(events.borrow().len(), entries + 2);
            assert_eq!(events.borrow()[entries..], ["fsync", "full"]);

            // Through the commit: the rejected barrier leaves the serial path
            // to publish, and the batch reports that it did not.
            let paths = [PathBuf::from("a/b/one"), PathBuf::from("two")];
            std::fs::create_dir_all(root.path().join("a/b")).unwrap();
            let synced = publication
                .commit_with_staged_sync(
                    &paths,
                    &std::collections::BTreeSet::default(),
                    |owner, images, dirs| {
                        prepare(owner, images, dirs, |_| Ok(true))?
                            .unwrap()
                            .sync_with(&fsync, &rejected)
                    },
                )
                .unwrap();
            assert!(!synced);
            assert_eq!(std::fs::read(root.path().join("a/b/one")).unwrap(), b"one");
            assert_eq!(std::fs::read(root.path().join("two")).unwrap(), b"two");

            // Only EIO (and "unsupported") is a missing barrier: the drive
            // going away or staying busy still fails, naming the stage.
            for code in [rustix::io::Errno::NXIO, rustix::io::Errno::BUSY] {
                let root = tempfile::tempdir().unwrap();
                let (publication, files, directories) = staged(root.path());
                let batch = prepare(&publication, &files, &directories, |_| Ok(true))
                    .unwrap()
                    .unwrap();
                let error = batch
                    .sync_with(&|file| rustix::fs::fsync(file), &|_| Err(code))
                    .unwrap_err();
                assert_eq!(os_error_of(&error), Some(code.raw_os_error()), "{error}");
                assert!(error.to_string().contains("flush staged"), "{error}");
            }
        }

        /// macOS 13.0 answers the final `F_FULLFSYNC` on exFAT with ENOTTY
        /// (#525): a missing barrier, so the batch falls back to serial.
        #[test]
        fn staged_barrier_falls_back_when_the_driver_has_no_full_flush() {
            let root = tempfile::tempdir().unwrap();
            let (publication, files, directories) = staged(root.path());
            let batch = prepare(&publication, &files, &directories, |_| Ok(true))
                .unwrap()
                .unwrap();
            let synced = batch
                .sync_with(&|file| rustix::fs::fsync(file), &|_| Err(rustix::io::Errno::NOTTY))
                .unwrap();
            assert!(!synced, "fallback, not done");
        }

        /// An EIO from a per-entry `fsync` is the staged data not reaching
        /// the device: it fails the commit before intent, naming the path,
        /// and `F_FULLFSYNC` is never asked. The rejected-barrier rule does
        /// not apply to it.
        #[test]
        fn staged_barrier_per_entry_fsync_io_error_stays_fatal() {
            use std::cell::Cell;
            for failing in 0..6 {
                let root = tempfile::tempdir().unwrap();
                let (publication, files, directories) = staged(root.path());
                let calls = Cell::new(0);
                let asked = Cell::new(false);
                let fsync = |file: &File| {
                    let index = calls.get();
                    calls.set(index + 1);
                    if index == failing {
                        Err(rustix::io::Errno::IO)
                    } else {
                        rustix::fs::fsync(file)
                    }
                };
                let full = |file: &File| {
                    asked.set(true);
                    rustix::fs::fcntl_fullfsync(file)
                };
                let batch = prepare(&publication, &files, &directories, |_| Ok(true))
                    .unwrap()
                    .unwrap();
                let error = batch.sync_with(&fsync, &full).unwrap_err();
                assert_eq!(os_error_of(&error), Some(5), "{error}");
                assert!(!asked.get(), "no barrier after a failed write");
                assert_eq!(calls.get(), failing + 1, "nothing runs after the failure");
                // Entries name their path; the sixth call is the stage's own
                // fsync before the barrier.
                let expected = ["a/b/one", "two", "a/b", "a", "sync staged", "flush staged"];
                assert!(error.to_string().contains(expected[failing]), "{error}");

                // Through the commit: no intent, destination untouched.
                let result = publication.commit_with_staged_sync(
                    &[PathBuf::from("a/b/one"), PathBuf::from("two")],
                    &std::collections::BTreeSet::default(),
                    |owner, images, dirs| {
                        calls.set(0);
                        prepare(owner, images, dirs, |_| Ok(true))?
                            .unwrap()
                            .sync_with(&fsync, &full)
                    },
                );
                assert_eq!(os_error_of(&result.unwrap_err()), Some(5));
                assert!(!root.path().join(".journal").exists());
                assert!(!publication.stage().join("publication.json").exists());
                assert!(!root.path().join("two").exists());
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn staged_barrier_orders_all_file_and_directory_syncs_before_anchor() {
        let events = RefCell::new(Vec::new());
        let files = [PathBuf::from("a/b/one"), PathBuf::from("two")];
        let dirs = [PathBuf::from("a/b"), PathBuf::from("a"), PathBuf::new()];
        let synced = sequence(
            &files,
            &dirs,
            |path, dir| {
                events.borrow_mut().push(format!(
                    "{}:{}",
                    if dir { "dir" } else { "file" },
                    path.display()
                ));
                Ok(Step::Done)
            },
            || {
                events.borrow_mut().push("anchor".to_owned());
                Ok(Step::Done)
            },
        );
        assert!(synced.unwrap());
        assert_eq!(
            *events.borrow(),
            [
                "file:a/b/one",
                "file:two",
                "dir:a/b",
                "dir:a",
                "dir:",
                "anchor"
            ]
        );
    }

    #[test]
    fn staged_barrier_propagates_each_error_and_falls_back_only_for_unsupported_or_refusal() {
        enum Inject {
            Kind(io::ErrorKind),
            Raw(i32),
            Fallback,
        }
        // The raw code `durable::unsupported` treats as "unsupported": ENOTSUP
        // on macOS, EOPNOTSUPP on Linux. Elsewhere (Windows) no raw code is,
        // so the injected 95 must propagate like any other error.
        let raw_unsupported = if cfg!(target_vendor = "apple") {
            45
        } else {
            95
        };
        let raw_falls_back = cfg!(any(target_vendor = "apple", target_os = "linux"));
        for failure in 0..3 {
            for inject in [
                Inject::Kind(io::ErrorKind::PermissionDenied),
                Inject::Raw(5),
                Inject::Kind(io::ErrorKind::StorageFull),
                Inject::Kind(io::ErrorKind::Unsupported),
                Inject::Raw(raw_unsupported),
                Inject::Fallback,
            ] {
                let calls = RefCell::new(0);
                let step = || {
                    let mut count = calls.borrow_mut();
                    let index = *count;
                    *count += 1;
                    if index != failure {
                        return Ok(Step::Done);
                    }
                    match inject {
                        Inject::Kind(kind) => Err(io::Error::new(kind, "injected")),
                        Inject::Raw(code) => Err(io::Error::from_raw_os_error(code)),
                        Inject::Fallback => Ok(Step::Fallback),
                    }
                };
                let result = sequence(&["file".into()], &[PathBuf::new()], |_, _| step(), step);
                match inject {
                    Inject::Kind(io::ErrorKind::Unsupported) | Inject::Fallback => {
                        assert!(!result.unwrap());
                    }
                    Inject::Raw(code) if raw_falls_back && code == raw_unsupported => {
                        assert!(!result.unwrap());
                    }
                    Inject::Raw(code) => assert_eq!(result.unwrap_err().raw_os_error(), Some(code)),
                    Inject::Kind(kind) => assert_eq!(result.unwrap_err().kind(), kind),
                }
                assert_eq!(
                    *calls.borrow(),
                    failure + 1,
                    "nothing runs after the step that stopped"
                );
            }
        }
    }
}
