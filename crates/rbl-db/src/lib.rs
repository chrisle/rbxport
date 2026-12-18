//! Read access to rekordbox's `master.db`.
//!
//! # Safety around the user's library
//!
//! This crate opens the real database. Two rules are enforced here rather than
//! left to callers:
//!
//! - Opening is **read-only** unless [`OpenMode::ReadWrite`] is asked for
//!   explicitly, and read-write is refused while rekordbox is running.
//! - With `RBXPORT_TEST=1` set, read-write against the *detected* (i.e. real)
//!   database path is refused outright, so a test can never write to the
//!   user's library even by mistake.

pub mod cipher;
pub use cipher::WriteKeyCache;
pub mod details;
pub mod dropbox;
pub mod export_info;
pub mod file_id;
pub mod fixture;
pub mod import;
pub mod itunes;
pub mod key;
pub mod key_tag;
pub mod tag_fields;
pub mod locate;
pub mod my_tag_comment;
pub mod new_library;
pub mod path_map;
pub mod write;
pub mod xml;
mod schema;
pub mod track_path;
pub mod usn;

use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

use rusqlite::{Connection, OpenFlags};

/// Opts a deliberately launched app into the manual, session-only write override.
pub const UNSAFE_WRITES_ENV: &str = "RBX_DISABLE_READ_ONLY";
/// Prevents tests from opening the detected rekordbox library read-write.
pub const TEST_ENV: &str = "RBXPORT_TEST";
/// Accepted so older test scripts retain their installed-library protection.
const LEGACY_TEST_ENV: &str = "RB_LITE_TEST";

static UNSAFE_WRITES_ENABLED: AtomicBool = AtomicBool::new(false);

/// Arms writes while rekordbox is running, but only for a process explicitly
/// launched with [`UNSAFE_WRITES_ENV`]. The choice is not persisted.
pub fn enable_unsafe_writes() -> bool {
    if std::env::var_os(UNSAFE_WRITES_ENV).is_none() {
        return false;
    }
    UNSAFE_WRITES_ENABLED.store(true, Ordering::Release);
    true
}

pub fn unsafe_writes_enabled() -> bool {
    UNSAFE_WRITES_ENABLED.load(Ordering::Acquire)
}

/// Whether this process must refuse writes to the detected rekordbox library.
pub fn test_mode() -> bool {
    std::env::var_os(TEST_ENV).is_some() || std::env::var_os(LEGACY_TEST_ENV).is_some()
}
use serde::{Deserialize, Serialize};

pub use schema::{SchemaProbe, SchemaSupport};
pub use path_map::{PathRule, PathRules};
pub use track_path::{StoredPath, TrackPaths};

/// rekordbox's stock names for the eight track colours, `djmdColor` ids 1
/// to 8: what a new library is given, and what a colour whose `Commnt` is
/// NULL or empty is called. A library may rename them (Preferences ›
/// Advanced › Browse › Color); the index reads its own names.
pub const COLOR_NAMES: [&str; 8] =
    ["Pink", "Red", "Orange", "Yellow", "Green", "Aqua", "Blue", "Purple"];

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("rekordbox does not appear to be installed: {0}")]
    NotInstalled(String),
    #[error("could not derive the database key: {0}")]
    KeyDerivation(String),
    #[error("could not open the database: {0}")]
    Open(String),
    #[error("refusing to open the library for writing: {0}")]
    WriteRefused(String),
    #[error("unexpected database schema: {0}")]
    Schema(String),
    /// The requested edit conflicts with existing library state. Nothing was
    /// written. The message gives the reason so the caller can add context.
    #[error("{0}")]
    Conflict(String),
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, DbError>;

/// Where rekordbox keeps its database and how to unlock it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LibraryLocation {
    pub master_db: PathBuf,
    /// Root of the `share/` tree holding ANLZ files and artwork.
    pub share_root: PathBuf,
    /// Decrypted `SQLCipher` passphrase.
    #[serde(skip)]
    pub passphrase: String,
    /// True when this points at the user's real install rather than a fixture.
    pub is_real_install: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenMode {
    ReadOnly,
    ReadWrite,
}

/// Names an `options.json` to use instead of the installed agent's.
///
/// What points the compiled app at a fixture library on a test machine —
/// see `scripts/e2e-win/`. Unset in ordinary use.
pub const OPTIONS_ENV: &str = "RBXPORT_OPTIONS";

/// Where rekordbox's agent keeps `options.json`. rekordbox writes it; this
/// application only reads it.
pub(crate) fn options_location() -> Result<PathBuf> {
    if let Some(chosen) = std::env::var_os(OPTIONS_ENV) {
        return Ok(PathBuf::from(chosen));
    }
    let base = if cfg!(target_os = "windows") {
        dirs::config_dir().map(|p| p.join("Pioneer"))
    } else {
        dirs::home_dir().map(|p| p.join("Library/Application Support/Pioneer"))
    }
    .ok_or_else(|| DbError::NotInstalled("no home directory".into()))?;
    Ok(base.join("rekordboxAgent/storage/options.json"))
}

/// The folder rekordbox keeps `master.db` and `share/` in when nothing says
/// otherwise: `~/Library/Pioneer/rekordbox` on macOS,
/// `%APPDATA%\Pioneer\rekordbox` on Windows [OBS 7.2.11, 7.2.14].
pub(crate) fn default_library_dir() -> Result<PathBuf> {
    let base = if cfg!(target_os = "windows") {
        dirs::config_dir()
    } else {
        dirs::home_dir().map(|p| p.join("Library"))
    };
    base.map(|p| p.join("Pioneer/rekordbox"))
        .ok_or_else(|| DbError::NotInstalled("no home directory".into()))
}

/// Finds the library to open and unwraps its passphrase: the one rekordbox
/// is set to use, else the one chosen in this application. See
/// [`locate`](mod@locate) for the order and what happens when it is missing.
pub fn detect() -> Result<LibraryLocation> {
    locate::locate()?.into_location()
}

/// The entries of rekordbox's agent `options.json` this application reads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct AgentOptions {
    /// `db-path`: the `master.db` rekordbox last started with.
    pub db_path: Option<PathBuf>,
    /// `dp`: the wrapped database passphrase.
    pub dp: Option<String>,
}

/// Reads `db-path` and `dp` from an agent `options.json`, never writing it.
pub(crate) fn read_agent_options(options_json: &Path) -> Result<AgentOptions> {
    let text = std::fs::read_to_string(options_json)?;
    let parsed: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| DbError::NotInstalled(format!("options.json is not valid JSON: {e}")))?;

    // `options` is an array of [key, value] pairs.
    let entries = parsed
        .get("options")
        .and_then(|v| v.as_array())
        .ok_or_else(|| DbError::NotInstalled("options.json has no `options` array".into()))?;

    let mut db_path: Option<PathBuf> = None;
    let mut dp: Option<String> = None;
    for entry in entries {
        let Some(pair) = entry.as_array() else { continue };
        let (Some(k), Some(v)) = (pair.first().and_then(|k| k.as_str()), pair.get(1)) else {
            continue;
        };
        match k {
            "db-path" => db_path = v.as_str().filter(|s| !s.is_empty()).map(PathBuf::from),
            "dp" => dp = v.as_str().filter(|s| !s.is_empty()).map(str::to_owned),
            _ => {}
        }
    }
    Ok(AgentOptions { db_path, dp })
}

/// The library an agent `options.json` names, with its passphrase.
pub fn detect_from(options_json: &Path) -> Result<LibraryLocation> {
    let AgentOptions { db_path, dp } = read_agent_options(options_json)?;
    let master_db = db_path.ok_or_else(|| DbError::NotInstalled("options.json has no db-path".into()))?;
    let passphrase = key::derive_password(
        &dp.ok_or_else(|| DbError::NotInstalled("options.json has no dp".into()))?,
    )?;

    let share_root = master_db
        .parent()
        .map_or_else(|| PathBuf::from("share"), |p| p.join("share"));

    Ok(LibraryLocation { master_db, share_root, passphrase, is_real_install: true })
}

/// True when rekordbox (or its agent) is running, in which case we must not write.
pub fn is_rekordbox_running() -> bool {
    process_running(|name| is_rekordbox_app(name) || is_rekordbox_agent(name))
}

/// True when the rekordbox application itself is running: the writer a USB
/// stick needs protecting from. rekordbox rewrote a stick's `export.pdb` and
/// `exportLibrary.db` within a minute of seeing it; its agent, which keeps
/// running after rekordbox is closed, changed no file on a stick replugged
/// beside it and left for two minutes [OBS 2026-10-09, rekordbox 7.2.14,
/// Windows 11, #122]. The library itself still waits for the agent too
/// ([`is_rekordbox_running`]): it syncs the library with the cloud.
pub fn is_rekordbox_app_running() -> bool {
    process_running(is_rekordbox_app)
}

fn process_running(matches: impl Fn(&str) -> bool) -> bool {
    use sysinfo::{ProcessRefreshKind, RefreshKind, System};
    let sys = System::new_with_specifics(
        RefreshKind::new().with_processes(ProcessRefreshKind::new()),
    );
    sys.processes().values().any(|p| matches(&p.name().to_string_lossy().to_ascii_lowercase()))
}

/// The app's process name, not its Electron helpers'. Takes a lowercase name.
fn is_rekordbox_app(name: &str) -> bool {
    name == "rekordbox" || name == "rekordbox.exe"
}

fn is_rekordbox_agent(name: &str) -> bool {
    name == "rekordboxagent" || name == "rekordboxagent.exe"
}

/// Why a read-write open must be refused, if it must.
///
/// Separated from [`Library::open`] so the rule can be tested without mutating
/// process-global state.
#[must_use]
pub fn write_refusal_reason(
    is_real_install: bool,
    test_mode: bool,
    rekordbox_running: bool,
) -> Option<&'static str> {
    write_refusal_reason_with_process_check(
        is_real_install, test_mode, unsafe_writes_enabled(), || rekordbox_running,
    )
}

/// [`write_refusal_reason`] that enumerates processes only when the answer
/// depends on it: never for a fixture, under `RBXPORT_TEST`, or with unsafe
/// writes on. Every independent write entry (restore, grid, link, backup)
/// calls this itself; nothing is remembered between calls, so a rekordbox
/// that started since the last one is always seen.
#[must_use]
pub fn write_refusal_reason_lazy(
    is_real_install: bool,
    test_mode: bool,
    rekordbox_running: impl FnOnce() -> bool,
) -> Option<&'static str> {
    write_refusal_reason_with_process_check(
        is_real_install, test_mode, unsafe_writes_enabled(), rekordbox_running,
    )
}

fn write_refusal_reason_with_process_check(
    is_real_install: bool,
    test_mode: bool,
    allow_running: bool,
    rekordbox_running: impl FnOnce() -> bool,
) -> Option<&'static str> {
    // Both rules protect the *installed* library. A fixture in a temp directory
    // is a different file that rekordbox has never heard of, so refusing to
    // write it while rekordbox runs protects nothing and makes the write tests
    // impossible to run on a machine where rekordbox is open.
    if !is_real_install {
        return None;
    }
    if test_mode {
        return Some("RBXPORT_TEST is set and this is the real library; tests must copy a fixture first");
    }
    if !allow_running && rekordbox_running() {
        return Some("rekordbox is running. Quit it before making changes.");
    }
    None
}

/// An open handle to the library.
#[derive(Debug)]
pub struct Library {
    conn: Connection,
    mode: OpenMode,
    location: LibraryLocation,
    opened_file: Option<rbl_core::durable::FileIdentity>,
    schema: SchemaProbe,
    /// This machine's Dropbox folder, found once per handle as rekordbox
    /// caches it ([`dropbox::local_public_path`]).
    dropbox: std::sync::OnceLock<Option<String>>,
    cloud: std::sync::OnceLock<track_path::CloudSettings>,
}

impl Library {
    /// Opens the library. See the module docs for the write rules.
    pub fn open(location: LibraryLocation, mode: OpenMode) -> Result<Self> {
        Self::open_inner(location, mode, None, None)
    }

    fn open_inner(
        location: LibraryLocation,
        mode: OpenMode,
        cache: Option<&mut WriteKeyCache>,
        expected_file: Option<rbl_core::durable::FileIdentity>,
    ) -> Result<Self> {
        Self::open_guarded(
            location, mode, cache, expected_file,
            test_mode(), unsafe_writes_enabled(), &is_rekordbox_running,
        )
    }

    /// The open with its guard inputs explicit, so a test can count scans.
    pub(crate) fn open_guarded(
        location: LibraryLocation,
        mode: OpenMode,
        mut cache: Option<&mut WriteKeyCache>,
        expected_file: Option<rbl_core::durable::FileIdentity>,
        in_test_mode: bool,
        allow_running: bool,
        running: &dyn Fn() -> bool,
    ) -> Result<Self> {
        if mode == OpenMode::ReadWrite {
            if let Some(reason) = write_refusal_reason_with_process_check(
                location.is_real_install,
                in_test_mode,
                allow_running,
                running,
            ) {
                return Err(DbError::WriteRefused(reason.into()));
            }
        }

        let flags = match mode {
            OpenMode::ReadOnly => OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            OpenMode::ReadWrite => OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        };

        let current_file = match expected_file {
            Some(file) => {
                Self::check_writer_file(&location, Some(file), cache.as_deref_mut())?;
                Some(file)
            }
            None if cache.is_some() || mode == OpenMode::ReadOnly => {
                rbl_core::durable::file_identity_at(&location.master_db).ok()
            }
            None => None,
        };
        let conn = Connection::open_with_flags(&location.master_db, flags)
            .map_err(|e| DbError::Open(format!("{}: {e}", location.master_db.display())))?;

        // Order matters: cipher settings must precede the key.
        cipher::ready()?;
        conn.pragma_update(None, "cipher", "sqlcipher")?;
        conn.pragma_update(None, "legacy", 4)?;
        conn.pragma_update(None, "key", &location.passphrase)?;
        let using_raw = match (cache.as_deref_mut(), current_file) {
            (Some(keys), Some(file)) => {
                let Ok(using_raw) = keys.use_key(&conn, &location, file) else {
                    drop(conn);
                    keys.clear();
                    return Self::open_guarded(location, mode, None, current_file, in_test_mode, allow_running, running);
                };
                using_raw
            }
            (Some(keys), None) => {
                keys.clear();
                false
            }
            (None, _) => false,
        };
        Self::check_writer_file(&location, current_file, cache.as_deref_mut())?;
        let opened = Self::finish_open(location.clone(), mode, conn, current_file);
        Self::check_writer_file(&location, current_file, cache.as_deref_mut())?;
        if using_raw && matches!(&opened,
            Err(DbError::Sqlite(rusqlite::Error::SqliteFailure(error, _)))
                if error.code == rusqlite::ErrorCode::NotADatabase)
        {
            drop(opened);
            if let Some(cache) = cache {
                cache.clear();
            }
            return Self::open_guarded(location, mode, None, current_file, in_test_mode, allow_running, running);
        }
        opened
    }

    fn check_writer_file(
        location: &LibraryLocation,
        file: Option<rbl_core::durable::FileIdentity>,
        cache: Option<&mut WriteKeyCache>,
    ) -> Result<()> {
        if let Some(file) = file {
            if rbl_core::durable::file_identity_at(&location.master_db).ok() != Some(file) {
                if let Some(cache) = cache {
                    cache.clear();
                }
                return Err(DbError::WriteRefused(
                    "The library database changed. Reload the library before editing.".into(),
                ));
            }
        }
        Ok(())
    }

    fn finish_open(
        location: LibraryLocation, mode: OpenMode, conn: Connection,
        opened_file: Option<rbl_core::durable::FileIdentity>,
    ) -> Result<Self> {
        // Readers use committed snapshots. Writers explicitly require durable
        // journaling rather than depending on a connection's defaults.
        if mode == OpenMode::ReadWrite {
            configure_durability(&conn)?;
        }

        // The first read is what actually proves the key: a wrong passphrase
        // fails here rather than at open time.
        // Opening a hot rollback journal read-only cannot replay it. Recover
        // through the normal guarded writable opener, then return a fresh RO
        // handle. Never bypass the rekordbox/test write gates for recovery.
        if mode == OpenMode::ReadOnly {
            if let Err(rusqlite::Error::SqliteFailure(error, _)) = conn.query_row("PRAGMA schema_version", [], |r| r.get::<_, i64>(0)) {
                if matches!(error.extended_code, 264 | 776) {
                    drop(conn);
                    drop(Self::open(location.clone(), OpenMode::ReadWrite)?);
                    return Self::open(location, mode);
                }
            }
        }
        let schema = SchemaProbe::probe(&conn)?;

        Ok(Self { conn, mode, location, opened_file, schema, dropbox: std::sync::OnceLock::new(), cloud: std::sync::OnceLock::new() })
    }

    /// Convenience: detect and open the installed library read-only.
    pub fn open_installed_read_only() -> Result<Self> {
        Self::open(detect()?, OpenMode::ReadOnly)
    }

    /// Identity checked around the fresh open, for publishing a loaded index.
    pub fn opened_file(&self) -> Option<rbl_core::durable::FileIdentity> {
        self.opened_file
    }

    pub fn schema(&self) -> &SchemaProbe {
        &self.schema
    }

    pub fn location(&self) -> &LibraryLocation {
        &self.location
    }

    pub fn mode(&self) -> OpenMode {
        self.mode
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    /// Mutable access, for the transaction the writer runs each action in.
    pub fn connection_mut(&mut self) -> &mut Connection {
        &mut self.conn
    }

    /// Live (not soft-deleted) track count.
    pub fn live_track_count(&self) -> Result<u32> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM djmdContent WHERE rb_local_deleted = 0",
            [],
            |r| r.get(0),
        )?;
        Ok(u32::try_from(n).unwrap_or(u32::MAX))
    }

    /// Live playlist count.
    pub fn live_playlist_count(&self) -> Result<u32> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM djmdPlaylist WHERE rb_local_deleted = 0",
            [],
            |r| r.get(0),
        )?;
        Ok(u32::try_from(n).unwrap_or(u32::MAX))
    }
}

/// Where a track whose `FolderPath` starts with `/contents_<id>/` really
/// is: rekordbox's Cloud Library Sync keeps those under
/// `<Dropbox folder>/rekordbox/` [OBS 7.2.11]. The Dropbox folder is the
/// `DropboxSharingPath` setting when that is a real, non-symlinked folder,
/// else the Dropbox app's own folder ([`dropbox`]). `None` when there is
/// none, in which case such a track has no file this machine can see.
#[must_use]
pub fn cloud_contents_root() -> Option<PathBuf> {
    Some(PathBuf::from(dropbox::local_public_path()?).join("rekordbox"))
}

/// rekordbox's drive substitution for a library kept on an external drive.
///
/// [OBS 7.2.x macOS arm64, static] `djmdProperty` holds `BaseDBDrive` and
/// `CurrentDBDrive` (`AppSyncDBController::getDriveInfo` @0x100a83b68 runs
/// `select BaseDBDrive, CurrentDBDrive from djmdProperty`). Track paths are
/// read through `convertToRealPath` @0x10150f54c: when both values are
/// non-empty and differ, `db::replaceDrivePath(path, BaseDBDrive,
/// CurrentDBDrive)` @0x10199898c swaps a leading `BaseDBDrive` (juce
/// `startsWithIgnoreCase`) for `CurrentDBDrive`, cutting `BaseDBDrive`'s
/// length in characters. So a library made while its drive was mounted at
/// `/Volumes/Music/` keeps that prefix in `FolderPath` even after the drive
/// mounts at `/Volumes/Music 1/`; rekordbox finds the files, a reader of the
/// raw column does not. How `CurrentDBDrive` is chosen: [`current_drive`].
///
/// [ASSUME] juce compares ignoring case one character at a time through the
/// platform's wide-character case mapping; this compares each character's
/// Rust lowercase mapping, which agrees for every letter that maps to a
/// single character (`Ä`/`ä` included). [UNKNOWN] The Windows binary was
/// not analysed; the same columns exist there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveMapping {
    base: String,
    current: String,
}

impl DriveMapping {
    /// The substitution, or `None` when rekordbox would not make one: either
    /// value empty, or the two equal.
    #[must_use]
    pub fn new(base: &str, current: &str) -> Option<Self> {
        (!base.is_empty() && !current.is_empty() && base != current)
            .then(|| Self { base: base.to_owned(), current: current.to_owned() })
    }

    /// `path` with a leading `BaseDBDrive` replaced by `CurrentDBDrive`, as
    /// rekordbox's `replaceDrivePath` does; anything else unchanged.
    #[must_use]
    pub fn apply<'a>(&self, path: &'a str) -> std::borrow::Cow<'a, str> {
        replace_drive_prefix(path, &self.base, &self.current)
    }

    /// Inverse of the reader substitution for a newly imported local file.
    /// rekordbox 7.2.19 macOS arm64 `dsqlAddTrack` stores Base + suffix(Current) when
    /// the working path starts with Current (case-insensitively).
    pub(crate) fn store<'a>(&self, path: &'a str) -> std::borrow::Cow<'a, str> {
        replace_drive_prefix(path, &self.current, &self.base)
    }
}

fn replace_drive_prefix<'a>(path: &'a str, from: &str, to: &str) -> std::borrow::Cow<'a, str> {
    let mut rest = path.char_indices();
    for want in from.chars() {
        match rest.next() {
            Some((_, got)) if got == want || got.to_lowercase().eq(want.to_lowercase()) => {}
            _ => return std::borrow::Cow::Borrowed(path),
        }
    }
    let tail = rest.next().map_or("", |(i, _)| &path[i..]);
    std::borrow::Cow::Owned(format!("{to}{tail}"))
}

/// rekordbox's `tools::UnifiedFilePath::getDrivePathFromFilePath(path, true)`
/// [OBS 7.2.x macOS arm64, static, @0x1014dc3e4]: `X:/` for a path whose
/// second character is `:`; for a path starting with `/`, the mount point
/// `/Volumes/<name>/` when it starts with `/Volumes/` (ignoring case, the
/// path's own spelling kept), otherwise `/`; anything else empty.
/// [ASSUME] rekordbox's `toUnifiedFilePath` turns `\` into `/` first.
fn drive_of(path: &str) -> String {
    const VOLUMES: &str = "/Volumes/";
    let path = path.replace('\\', "/");
    if path.chars().nth(1) == Some(':') {
        let letter: String = path.chars().take(2).collect();
        return format!("{letter}/");
    }
    if !path.starts_with('/') {
        return String::new();
    }
    if !path.get(..VOLUMES.len()).is_some_and(|p| p.eq_ignore_ascii_case(VOLUMES)) {
        return "/".to_owned();
    }
    match path[VOLUMES.len()..].find('/') {
        Some(i) => format!("{}/", &path[..VOLUMES.len() + i]),
        None => format!("{path}/"),
    }
}

/// The `CurrentDBDrive` rekordbox reads a library's paths through, given
/// the folder the library was opened from and the stored value.
///
/// [OBS 7.2.x macOS arm64, static] `DatabaseMediator::execSelectLibrary`
/// @0x100581888: for a library folder other than
/// `getDefaultLibraryFolderPath()`, it reads the stored drives
/// (`getMasterDbDriveInfo`); when the folder starts with the stored
/// `CurrentDBDrive` (case-sensitive juce `startsWith`, which is true for an
/// empty value) nothing changes; otherwise it takes
/// `getDrivePathFromFilePath(folder, true)` and, unless that is `/`, stores
/// it with `setCurrentDbDrive`. In every other case the stored value stands.
/// [ASSUME] the second `getMasterDbDriveInfo` out-parameter is
/// `CurrentDBDrive`, as in `getDriveInfo`.
fn current_drive(folder: &str, is_default_folder: bool, stored: Option<&str>) -> Option<String> {
    current_drive_with(folder, is_default_folder, stored, os_mount_point)
}

/// [`current_drive`] with the operating-system mount lookup supplied, for
/// a path [`drive_of`] places on `/`.
///
/// [ASSUME] rekordbox has no Linux client, so nothing is observed there.
/// A library authored on Windows and mounted on Linux keeps `E:/` as both
/// stored drives; its mount (`/media/<user>/Music/`) takes the place of
/// the `/Volumes/<name>/` rekordbox finds on macOS, so the same
/// substitution applies. Like [`DriveMapping`] this is read-only.
fn current_drive_with(
    folder: &str,
    is_default_folder: bool,
    stored: Option<&str>,
    mount_point: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    let stored_value = stored.unwrap_or("");
    if is_default_folder || folder.starts_with(stored_value) {
        return stored.map(str::to_owned);
    }
    let drive = drive_of(folder);
    if drive == "/" {
        mount_point(folder).or_else(|| stored.map(str::to_owned))
    } else {
        Some(drive)
    }
}

/// The directory a Linux library folder's file system is mounted at, with
/// a trailing `/`: the highest ancestor still on the folder's device
/// (`st_dev`). `None` off Linux, when the folder cannot be read, or when
/// it is on the root file system (there is no separate drive).
#[cfg(target_os = "linux")]
fn os_mount_point(folder: &str) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    // Resolve a selected symlink before walking parents: its lexical parent
    // can be on another filesystem without the symlink being a mount root.
    let folder = std::fs::canonicalize(folder).ok()?;
    mount_point_by(folder.to_str()?, |p| std::fs::metadata(p).ok().map(|m| m.dev()))
}

#[cfg(not(target_os = "linux"))]
fn os_mount_point(_folder: &str) -> Option<String> {
    None
}

/// [`os_mount_point`] over any `device_of`, so tests need no real mount.
#[cfg(any(target_os = "linux", test))]
fn mount_point_by(folder: &str, device_of: impl Fn(&Path) -> Option<u64>) -> Option<String> {
    let path = Path::new(folder);
    let device = device_of(path)?;
    let mut mount = path;
    for ancestor in path.ancestors().skip(1) {
        // An unreadable ancestor is not evidence of a mount boundary.
        if device_of(ancestor)? != device {
            break;
        }
        mount = ancestor;
    }
    let text = mount.to_str()?;
    (text != "/" && !text.is_empty()).then(|| format!("{}/", text.trim_end_matches('/')))
}

impl Library {
    /// rekordbox's drive substitution for this library's track paths, if it
    /// makes one, with `CurrentDBDrive` chosen as rekordbox chooses it when
    /// it opens this library ([`current_drive`]). Read-only: the stored
    /// value is not updated.
    pub fn drive_mapping(&self) -> Option<DriveMapping> {
        let (base, stored): (Option<String>, Option<String>) = self
            .conn
            .query_row("SELECT BaseDBDrive, CurrentDBDrive FROM djmdProperty", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .ok()?;
        let folder = self.location.master_db.parent()?;
        let is_default = default_library_dir().is_ok_and(|d| d == folder);
        let current = current_drive(&folder.to_string_lossy(), is_default, stored.as_deref())?;
        DriveMapping::new(&base?, &current)
    }

    /// `djmdProperty.DeviceID`: the device this library belongs to, which
    /// rekordbox compares a cloud-shared track's `DeviceID` with
    /// ([`track_path`]).
    pub fn own_device_id(&self) -> Option<String> {
        self.conn
            .query_row("SELECT DeviceID FROM djmdProperty LIMIT 1", [], |r| r.get::<_, Option<String>>(0))
            .ok()
            .flatten()
            .filter(|id| !id.is_empty())
    }

    /// Everything [`TrackPaths::resolve`] needs from this library and this
    /// machine, read once.
    pub fn track_paths(&self) -> TrackPaths {
        let cloud = self.cloud.get_or_init(|| {
            if self.location.is_real_install { track_path::CloudSettings::local() } else { track_path::CloudSettings::default() }
        });
        TrackPaths::new(self.drive_mapping(), self.dropbox_folder(), self.own_device_id())
            .with_cloud(cloud)
            .with_rules(path_map::active())
    }

    /// Supply local service settings for a disposable fixture, without
    /// reading the installed account's settings or contacting the service.
    pub fn set_fixture_cloud_settings(&self, google_drive: Option<String>, sync_enabled: bool, google_notice: bool) -> bool {
        !self.location.is_real_install && self.cloud.set(track_path::CloudSettings {
            dropbox_share: self.dropbox_folder(),
            google_drive,
            sync_enabled,
            google_notice,
            on_demand: false,
        }).is_ok()
    }

    /// This machine's Dropbox folder as rekordbox uses it
    /// ([`dropbox::local_public_path`]), found on first use and kept for
    /// the life of this handle, as rekordbox keeps it for its session.
    pub fn dropbox_folder(&self) -> Option<String> {
        self.dropbox.get_or_init(|| self.location.is_real_install.then(dropbox::local_public_path).flatten()).clone()
    }

    /// Fixes [`Self::dropbox_folder`] instead of looking it up, so a test
    /// does not depend on the machine it runs on. `false` when the folder
    /// was already looked up or fixed.
    pub fn set_dropbox_folder(&self, folder: Option<String>) -> bool {
        self.dropbox.set(folder).is_ok()
    }

    /// The path columns of one live track, or `None` when there is none.
    pub fn stored_path(&self, id: &str) -> Result<Option<StoredPath>> {
        use rusqlite::OptionalExtension;
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {} FROM djmdContent WHERE ID = ?1 AND rb_local_deleted = 0", StoredPath::COLUMNS),
                [id],
                StoredPath::from_row,
            )
            .optional()?)
    }

    /// The path columns of every live track with its id, in id order.
    pub fn stored_paths(&self) -> Result<Vec<(String, StoredPath)>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT CAST(ID AS TEXT), {} FROM djmdContent WHERE rb_local_deleted = 0 ORDER BY ID",
            StoredPath::COLUMNS
        ))?;
        let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, StoredPath::from_row_at(row, 1)?)))?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// The `rb_file_id` of one live track as rekordbox reads it
    /// ([`file_id::parse`]): 0 when the track has none or is not there.
    pub fn file_id(&self, id: &str) -> Result<u64> {
        use rusqlite::OptionalExtension;
        let stored: Option<Option<String>> = self
            .conn
            .query_row(
                "SELECT CAST(rb_file_id AS TEXT) FROM djmdContent WHERE ID = ?1 AND rb_local_deleted = 0",
                [id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(stored.flatten().map_or(0, |text| file_id::parse(&text)))
    }

    /// A stored `FolderPath` as rekordbox reads it: through the drive
    /// substitution, if this library has one.
    ///
    /// An explicit path mapping ([`path_map`]) that covers the path takes
    /// the place of the drive substitution, as it does for every reader.
    pub fn real_folder_path(&self, folder_path: &str) -> String {
        TrackPaths::new(self.drive_mapping(), None, None).with_rules(path_map::active()).stored_to_local(folder_path)
    }
}

/// A library `FolderPath` as a path on this machine: a cloud-library path
/// (`/contents_<id>/…`) placed under the cloud root when one is known,
/// anything else as it is.
#[must_use]
pub fn resolve_folder_path(folder_path: &str, cloud_root: Option<&Path>) -> String {
    match (folder_path.strip_prefix("/contents_"), cloud_root) {
        (Some(_), Some(root)) => root.join(folder_path.trim_start_matches('/')).to_string_lossy().into_owned(),
        _ => folder_path.to_owned(),
    }
}

/// Require crash-safe journals and durable commits on every writable handle.
pub fn configure_durability(conn: &Connection) -> Result<()> {
    let mode: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
    if !matches!(mode.to_ascii_lowercase().as_str(), "delete" | "truncate" | "persist" | "wal") {
        return Err(DbError::WriteRefused(format!("unsafe database journal mode: {mode}")));
    }
    conn.pragma_update(None, "synchronous", "EXTRA")?;
    conn.pragma_update(None, "fullfsync", true)?;
    conn.pragma_update(None, "checkpoint_fullfsync", true)?;
    conn.pragma_update(None, "read_uncommitted", false)?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn drive_mapping_follows_rekordboxs_replace_drive_path_conditions() {
        assert!(DriveMapping::new("", "/Volumes/A/").is_none());
        assert!(DriveMapping::new("/Volumes/A/", "").is_none());
        assert!(DriveMapping::new("/Volumes/A/", "/Volumes/A/").is_none());
        let m = DriveMapping::new("/Volumes/A/", "/Volumes/A 1/").unwrap();
        assert_eq!(m.apply("/Volumes/A/x/y.mp3"), "/Volumes/A 1/x/y.mp3");
        assert_eq!(m.apply("/VOLUMES/a/y.mp3"), "/Volumes/A 1/y.mp3");
        assert_eq!(m.apply("/Volumes/AB/y.mp3"), "/Volumes/AB/y.mp3");
        assert_eq!(m.apply("/Vol"), "/Vol");
        assert_eq!(m.apply("/Volumes/Ä"), "/Volumes/Ä");
    }

    #[test]
    fn drive_mapping_folds_case_beyond_ascii_like_juce() {
        let m = DriveMapping::new("/Volumes/Äb/", "/Volumes/Äb 1/").unwrap();
        assert_eq!(m.apply("/volumes/äB/x.mp3"), "/Volumes/Äb 1/x.mp3");
        assert_eq!(m.apply("/Volumes/Äb"), "/Volumes/Äb");
    }

    #[test]
    fn the_drive_of_a_path_is_its_mount_point_as_rekordbox_takes_it() {
        assert_eq!(drive_of("/Volumes/X/sub/PIONEER/Master"), "/Volumes/X/");
        assert_eq!(drive_of("/volumes/Music 1/PIONEER/Master"), "/volumes/Music 1/");
        assert_eq!(drive_of("/Volumes/X"), "/Volumes/X/");
        assert_eq!(drive_of("/Users/me/PIONEER/Master"), "/");
        assert_eq!(drive_of("/VolumesX/a"), "/");
        assert_eq!(drive_of("D:\\PIONEER\\Master"), "D:/");
        assert_eq!(drive_of("relative/path"), "");
    }

    #[test]
    fn current_drive_follows_exec_select_library() {
        let stored = Some("/Volumes/Old/");
        // A library under /Volumes records that mount, not the folder above PIONEER/Master.
        assert_eq!(current_drive("/Volumes/X/sub/PIONEER/Master", false, stored).as_deref(), Some("/Volumes/X/"));
        assert_eq!(current_drive("/Volumes/Music 1/PIONEER/Master", false, stored).as_deref(), Some("/Volumes/Music 1/"));
        // Off /Volumes the drive is "/", and rekordbox keeps the stored value.
        assert_eq!(current_drive("/Users/me/PIONEER/Master", false, stored).as_deref(), Some("/Volumes/Old/"));
        assert_eq!(current_drive("/Users/me/PIONEER/Master", false, None), None);
        // The default library folder never updates it.
        assert_eq!(current_drive("/Volumes/X/rekordbox", true, stored).as_deref(), Some("/Volumes/Old/"));
        // A folder already under the stored drive (case-sensitive) keeps it.
        assert_eq!(current_drive("/Volumes/Old/PIONEER/Master", false, stored).as_deref(), Some("/Volumes/Old/"));
        assert_eq!(current_drive("/Volumes/old/PIONEER/Master", false, stored).as_deref(), Some("/Volumes/old/"));
        // An empty stored value: juce startsWith("") is true, so nothing changes.
        assert_eq!(current_drive("/Volumes/X/PIONEER/Master", false, Some("")).as_deref(), Some(""));
    }

    #[test]
    fn a_linux_mount_stands_in_for_the_windows_drive_letter() {
        // Device ids by directory: /media/u/Music is its own file system.
        let dev = |p: &Path| -> Option<u64> {
            let p = p.to_str()?;
            if p.starts_with("/media/u/Music") {
                Some(7)
            } else if p.starts_with("/media") || p == "/" || p.starts_with("/home") {
                Some(1)
            } else {
                None
            }
        };
        assert_eq!(mount_point_by("/media/u/Music/PIONEER/Master", dev).as_deref(), Some("/media/u/Music/"));
        assert_eq!(mount_point_by("/home/u/PIONEER/Master", dev), None, "root file system: no drive");
        assert_eq!(mount_point_by("/nowhere/PIONEER/Master", dev), None);

        // A Windows-authored library: both stored drives are E:/.
        let mount = |f: &str| mount_point_by(f, dev);
        let folder = "/media/u/Music/PIONEER/Master";
        let current = current_drive_with(folder, false, Some("E:/"), mount).unwrap();
        assert_eq!(current, "/media/u/Music/");
        let m = DriveMapping::new("E:/", &current).unwrap();
        assert_eq!(m.apply("E:/Music/Tracks/a.flac"), "/media/u/Music/Music/Tracks/a.flac");
        assert_eq!(m.apply("e:/x.flac"), "/media/u/Music/x.flac");
        assert_eq!(m.apply("F:/x.flac"), "F:/x.flac");

        // Unchanged: the root file system keeps the stored value, the
        // default folder never updates it, /Volumes and drive letters win.
        assert_eq!(current_drive_with("/home/u/PIONEER/Master", false, Some("E:/"), mount).as_deref(), Some("E:/"));
        assert_eq!(current_drive_with(folder, true, Some("E:/"), mount).as_deref(), Some("E:/"));
        assert_eq!(current_drive_with("/Volumes/X/PIONEER/Master", false, Some("E:/"), mount).as_deref(), Some("/Volumes/X/"));
        assert_eq!(current_drive_with("D:/PIONEER/Master", false, Some("E:/"), mount).as_deref(), Some("D:/"));
    }

    #[test]
    fn an_unreadable_ancestor_does_not_manufacture_a_mount_point() {
        let folder = "/media/u/Music/PIONEER/Master";
        assert_eq!(mount_point_by(folder, |p| {
            (p != Path::new("/media/u/Music/PIONEER")).then_some(7)
        }), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_real_mount_point_is_an_ancestor_on_the_same_device() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("PIONEER").join("Master");
        std::fs::create_dir_all(&folder).unwrap();
        // None when the temp dir is on the root file system.
        if let Some(mount) = os_mount_point(&folder.to_string_lossy()) {
            assert!(folder.to_string_lossy().starts_with(&mount) && mount.ends_with('/'));
        }
        assert_eq!(os_mount_point("/nonexistent/PIONEER/Master"), None);
    }

    #[test]
    fn detect_from_reports_a_missing_options_file_clearly() {
        let err = detect_from(Path::new("/nonexistent/options.json")).unwrap_err();
        assert!(matches!(err, DbError::Io(_)));
    }

    #[test]
    fn detect_from_rejects_options_without_a_db_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("options.json");
        std::fs::write(&path, r#"{"options":[["something","else"]]}"#).unwrap();
        assert!(matches!(detect_from(&path), Err(DbError::NotInstalled(_))));
    }

    #[test]
    fn read_write_against_the_real_library_is_refused_in_test_mode() {
        // Guards the rule that a test can never write to the user's library.
        // Expressed against the pure predicate so the test needs no global env
        // mutation (which is `unsafe` in edition 2024 and racy across threads).
        // The real library, protected by both rules.
        assert!(write_refusal_reason(true, true, false).is_some());
        assert!(write_refusal_reason(true, false, true).is_some());
        assert!(write_refusal_reason(true, true, true).is_some());
        assert!(write_refusal_reason(true, false, false).is_none());
        // A fixture is a different file: neither rule applies to it, including
        // while rekordbox is running, which is how the write tests can run at
        // all on a machine with rekordbox open.
        assert!(write_refusal_reason(false, true, false).is_none());
        assert!(write_refusal_reason(false, false, true).is_none());
        assert!(write_refusal_reason(false, true, true).is_none());
    }

    #[test]
    fn writer_guard_only_scans_processes_when_needed() {
        let scanned = std::cell::Cell::new(false);
        let process_check = || {
            scanned.set(true);
            true
        };
        assert!(write_refusal_reason_with_process_check(false, false, false, process_check).is_none());
        assert!(write_refusal_reason_with_process_check(true, true, true, process_check).is_some());
        assert!(write_refusal_reason_with_process_check(true, false, true, process_check).is_none());
        assert!(!scanned.get());
        assert!(write_refusal_reason_with_process_check(true, false, false, process_check).is_some());
        assert!(scanned.get());
        assert!(write_refusal_reason_with_process_check(true, false, false, || false).is_none());
    }
}

#[cfg(test)]
mod process_name_tests {
    use super::{is_rekordbox_agent, is_rekordbox_app};

    #[test]
    fn the_app_and_its_agent_are_told_apart() {
        for name in ["rekordbox", "rekordbox.exe"] {
            assert!(is_rekordbox_app(name) && !is_rekordbox_agent(name), "{name}");
        }
        for name in ["rekordboxagent", "rekordboxagent.exe"] {
            assert!(is_rekordbox_agent(name) && !is_rekordbox_app(name), "{name}");
        }
        for name in ["rekordbox helper", "rekordbox helper (renderer)", "rbxport.exe"] {
            assert!(!is_rekordbox_app(name) && !is_rekordbox_agent(name), "{name}");
        }
    }
}
