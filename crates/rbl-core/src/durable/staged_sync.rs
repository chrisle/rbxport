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

    impl Batch {
        /// `fsync` each admitted entry, then one `F_FULLFSYNC`. A changed
        /// identity (FAT derives its inode numbers) falls back rather than
        /// failing the export; I/O errors fail it, naming the path.
        pub(super) fn sync(&self) -> io::Result<bool> {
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
                    barrier(
                        |file| rustix::fs::fsync(file),
                        &file,
                        "sync staged",
                        &at(path),
                    )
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
                    barrier(
                        |file| rustix::fs::fcntl_fullfsync(file),
                        &self.stage,
                        "flush staged",
                        &self.stage_path,
                    )
                },
            )
        }
    }

    /// Runs one sync, retrying EINTR as `File::sync_all` does. "Unsupported"
    /// is a fallback, checked before path context hides the OS error code.
    fn barrier(
        call: fn(&File) -> rustix::io::Result<()>,
        file: &File,
        action: &'static str,
        path: &Path,
    ) -> io::Result<Step> {
        match rustix::io::retry_on_intr(|| call(file)).map_err(io::Error::from) {
            Ok(()) => Ok(Step::Done),
            Err(error) if super::super::unsupported(&error) => Ok(Step::Fallback),
            Err(error) => Err(super::super::at(action, path)(error)),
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
                barrier(twice_interrupted, &file, "sync staged", Path::new("x")).unwrap(),
                Step::Done
            );
            assert_eq!(CALLS.with(std::cell::Cell::get), 3);
            let unsupported: fn(&File) -> rustix::io::Result<()> =
                |_| Err(rustix::io::Errno::NOTSUP);
            assert_eq!(
                barrier(unsupported, &file, "flush staged", Path::new("x")).unwrap(),
                Step::Fallback
            );
            let failing: fn(&File) -> rustix::io::Result<()> = |_| Err(rustix::io::Errno::IO);
            let error = barrier(failing, &file, "flush staged", Path::new("stage/x")).unwrap_err();
            assert!(error.to_string().contains("stage/x"), "{error}");
            let source = std::error::Error::source(error.get_ref().unwrap()).unwrap();
            assert_eq!(
                source.downcast_ref::<io::Error>().unwrap().raw_os_error(),
                Some(5)
            );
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
        let raw_unsupported = if cfg!(target_vendor = "apple") {
            45
        } else {
            95
        };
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
                    Inject::Raw(code) if code == raw_unsupported => assert!(!result.unwrap()),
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
