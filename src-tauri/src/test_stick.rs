//! The USB stick a test exports to.
//!
//! By default a temporary directory on the local disk. With
//! `RBX_USB_STICK=/Volumes/<name>`, a temporary directory on that stick
//! instead, so each test that uses [`stick`] writes through the stick's own
//! filesystem and driver. The stick must hold a `.rbxport-disposable` file at
//! its root, which says it may be written to; without it the test refuses.
//! Each directory is named `.rbxport-test-*` and removed when the test ends.
//! `crates/rbl-export/tests/common` does the same for the export crate.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::PathBuf;

/// Names the stick to export to, as its mount point.
const STICK_ENV: &str = "RBX_USB_STICK";
/// The file on a real stick that says it may be written to.
const DISPOSABLE_MARKER: &str = ".rbxport-disposable";

/// A fresh, empty directory standing for a USB stick.
pub(crate) fn stick() -> tempfile::TempDir {
    let Some(mount) = std::env::var_os(STICK_ENV).map(PathBuf::from) else {
        return tempfile::tempdir().unwrap();
    };
    assert!(
        mount.join(DISPOSABLE_MARKER).is_file(),
        "refusing to write to {}: it has no {DISPOSABLE_MARKER}. Create that file on the stick to confirm \
         rbxport's tests may write there.",
        mount.display()
    );
    tempfile::Builder::new()
        .prefix(".rbxport-test-")
        .tempdir_in(&mount)
        .unwrap_or_else(|e| panic!("could not make a test directory on {}: {e}", mount.display()))
}

/// A stick whose export stopped part way: `first` is published, the
/// journal is left behind and `second` is blocked by a directory. `tag`
/// tells two sticks' journals apart.
pub(crate) fn interrupted_stick(dir: &std::path::Path, tag: &[u8]) {
    use rbl_core::durable::{self, Publication};
    durable::write(&dir.join("first"), b"old").unwrap();
    std::fs::create_dir(dir.join("second")).unwrap();
    let publication = Publication::new(dir, ".rbxport-publication").unwrap();
    durable::write(&publication.stage().join("first"), &[b"new first ", tag].concat()).unwrap();
    durable::write(&publication.stage().join("second"), &[b"new second ", tag].concat()).unwrap();
    assert!(publication.commit(&["first".into(), "second".into()]).is_err());
}

/// Every file and folder under `root` with its bytes, so a refusal can
/// prove it changed nothing, lock files and staging folders included.
pub(crate) fn tree(root: &std::path::Path) -> Vec<(std::path::PathBuf, Option<Vec<u8>>)> {
    fn walk(root: &std::path::Path, at: &std::path::Path, out: &mut Vec<(std::path::PathBuf, Option<Vec<u8>>)>) {
        for entry in std::fs::read_dir(at).unwrap() {
            let path = entry.unwrap().path();
            let relative = path.strip_prefix(root).unwrap().to_owned();
            if path.is_dir() { out.push((relative, None)); walk(root, &path, out); }
            else { out.push((relative, Some(std::fs::read(&path).unwrap()))); }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}


/// A reserved stick with an interrupted export, and then its mount path
/// taken over by another disk that has an interrupted export and leftover
/// staging and retired folders of its own.
pub(crate) struct Replaced {
    pub(crate) parent: tempfile::TempDir,
    pub(crate) usb: std::path::PathBuf,
    pub(crate) original: std::path::PathBuf,
    pub(crate) volume: rbl_core::durable::VolumeIdentity,
    pub(crate) original_before: Vec<(std::path::PathBuf, Option<Vec<u8>>)>,
    pub(crate) other_before: Vec<(std::path::PathBuf, Option<Vec<u8>>)>,
}

pub(crate) fn reserved_then_replaced() -> Replaced {
    let parent = tempfile::tempdir().unwrap();
    let usb = parent.path().join("usb");
    let original = parent.path().join("original");
    std::fs::create_dir(&usb).unwrap();
    interrupted_stick(&usb, b"mine");
    let volume = rbl_core::durable::VolumeIdentity::capture(&usb).unwrap();
    let original_before = tree(&usb);
    std::fs::rename(&usb, &original).unwrap();
    std::fs::create_dir(&usb).unwrap();
    interrupted_stick(&usb, b"theirs");
    for leftover in [".rbxport-staging-other", ".rbxport-retired-other"] {
        std::fs::create_dir(usb.join(leftover)).unwrap();
        std::fs::write(usb.join(leftover).join("audio"), b"theirs").unwrap();
    }
    let other_before = tree(&usb);
    Replaced { parent, usb, original, volume, original_before, other_before }
}


/// Runs `select` three ways against the reserved stick: its path taken
/// over by another disk, its path gone, and the same volume back again.
/// The first two must refuse and leave every byte alone; the last must
/// still recover the stick's own interrupted export, or, when `recovers` is
/// false (a selection that only reads), leave it as it was.
pub(crate) fn refuses_a_replaced_mount_and_recovers_the_reserved_one(
    recovers: bool,
    select: &dyn Fn(&std::path::Path, &rbl_core::durable::VolumeIdentity) -> Result<(), String>,
) {
    let r = reserved_then_replaced();
    assert!(select(&r.usb, &r.volume).is_err(), "another disk at the reserved path was accepted");
    assert_eq!(tree(&r.usb), r.other_before, "the other disk was changed");
    assert_eq!(tree(&r.original), r.original_before, "the reserved stick was changed while unmounted");

    std::fs::remove_dir_all(&r.usb).unwrap();
    let siblings = |parent: &std::path::Path| {
        let mut names: Vec<_> = std::fs::read_dir(parent).unwrap().map(|e| e.unwrap().file_name()).collect();
        names.sort();
        names
    };
    let before = siblings(r.parent.path());
    assert!(select(&r.usb, &r.volume).is_err(), "a vanished mount path was accepted");
    assert!(!r.usb.exists(), "a vanished mount path was recreated");
    assert_eq!(siblings(r.parent.path()), before);
    assert_eq!(tree(&r.original), r.original_before);

    // The same volume back at the same path still recovers: only the
    // directory blocking the interrupted export has to go.
    std::fs::rename(&r.original, &r.usb).unwrap();
    std::fs::remove_dir(r.usb.join("second")).unwrap();
    select(&r.usb, &r.volume).unwrap();
    if recovers {
        assert!(!r.usb.join(".rbxport-publication").exists(), "the reserved stick was not recovered");
        assert_eq!(std::fs::read(r.usb.join("second")).unwrap(), b"new second mine");
        assert_eq!(std::fs::read(r.usb.join("first")).unwrap(), b"new first mine");
    } else {
        assert!(r.usb.join(".rbxport-publication").exists(), "a read-only selection recovered the stick");
    }
}

