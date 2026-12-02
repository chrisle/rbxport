//! Waiting for `SQLCipher` to finish its process-wide setup.
//!
//! `sqlite3_initialize` marks SQLite initialized and releases its lock before
//! it runs `SQLCipher`'s own setup (`sqlcipher_extra_init`: the private heap and
//! the crypto provider's random seed). A connection opened on another thread
//! in that window is keyed before `SQLCipher` is ready, and `PRAGMA key` fails
//! with "An error occurred with PRAGMA key or rekey". The tests that open
//! their libraries first in a busy test binary hit it (bundled `SQLCipher`
//! 4.14.0, `sqlite3.c` `sqlcipherCodecAttach` returning `sqlcipher_init_error`
//! while `sqlcipher_init` is still 0).

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rusqlite::Connection;

static READY: AtomicBool = AtomicBool::new(false);

/// Returns once a key can be set on a connection in this process.
///
/// Keys a throwaway in-memory database until `SQLCipher` accepts it, so a
/// caller that raced another thread's first open waits for that open's setup
/// to finish instead of failing. Costs one atomic load after the first call.
pub fn ready() -> rusqlite::Result<()> {
    if READY.load(Ordering::Acquire) {
        return Ok(());
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let conn = Connection::open_in_memory()?;
        match conn.pragma_update(None, "key", "ready") {
            Ok(()) => {
                READY.store(true, Ordering::Release);
                return Ok(());
            }
            Err(error) if Instant::now() >= deadline => return Err(error),
            Err(_) => std::thread::sleep(Duration::from_millis(1)),
        }
    }
}

const SQLCIPHER_ITERATIONS: u32 = 256_000;
const KEY_TOKEN_LENGTH: usize = 67;

#[derive(PartialEq, Eq)]
struct KeyScope {
    path: std::path::PathBuf,
    file: rbl_core::durable::FileIdentity,
    salt: [u8; 16],
    passphrase: [u8; 32],
}

/// A single derived key for short-lived writers. Keep one per application
/// state. The key is never written to the database or stored in its location.
#[derive(Default)]
pub struct WriteKeyCache {
    entry: Option<(KeyScope, zeroize::Zeroizing<[u8; KEY_TOKEN_LENGTH]>)>,
}

impl WriteKeyCache {
    /// Drop the prior library's key on a switch or a restore.
    pub fn retain_for(
        &mut self,
        location: &super::LibraryLocation,
        file: Option<rbl_core::durable::FileIdentity>,
    ) {
        if self.entry.as_ref().is_some_and(|(scope, _)| {
            scope.path != location.master_db
                || Some(scope.file) != file
                || scope.passphrase != fingerprint(location.passphrase.as_bytes())
        }) {
            self.clear();
        }
    }

    pub fn clear(&mut self) {
        self.entry = None;
    }

    pub(crate) fn use_key(
        &mut self,
        conn: &Connection,
        location: &super::LibraryLocation,
        file: rbl_core::durable::FileIdentity,
    ) -> rusqlite::Result<bool> {
        let Some(scope) = key_scope(conn, location, file) else {
            self.clear();
            return Ok(false);
        };
        if self
            .entry
            .as_ref()
            .is_none_or(|(previous, _)| previous != &scope)
        {
            let Some(iterations) = std::num::NonZeroU32::new(SQLCIPHER_ITERATIONS) else {
                return Ok(false);
            };
            let mut key = zeroize::Zeroizing::new([0_u8; 32]);
            ring::pbkdf2::derive(
                ring::pbkdf2::PBKDF2_HMAC_SHA512,
                iterations,
                &scope.salt,
                location.passphrase.as_bytes(),
                key.as_mut(),
            );
            let mut token = zeroize::Zeroizing::new([0_u8; KEY_TOKEN_LENGTH]);
            token[..2].copy_from_slice(b"x'");
            if hex::encode_to_slice(key.as_ref(), &mut token[2..66]).is_err() {
                return Ok(false);
            }
            token[66] = b'\'';
            self.entry = Some((scope, token));
        }
        if let Some((_, token)) = &self.entry {
            bind_raw_key(conn, token)?;
            return Ok(true);
        }
        Ok(false)
    }
}

fn key_scope(
    conn: &Connection,
    location: &super::LibraryLocation,
    file: rbl_core::durable::FileIdentity,
) -> Option<KeyScope> {
    // A raw key supplied by the caller already skips PBKDF2. The configured
    // codec can be inspected without a page read, while its passphrase still
    // has not been used. Ask SQLite's VFS for its own file's salt.
    let passphrase = location.passphrase.as_bytes();
    if passphrase.is_empty()
        || passphrase.contains(&0)
        || passphrase
            .get(..2)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"x'"))
    {
        return None;
    }
    let pragma = |name: &str| {
        conn.pragma_query_value(None, name, |row| row.get::<_, String>(0))
            .ok()
    };
    if pragma("kdf_iter")?.parse::<u32>().ok()? != SQLCIPHER_ITERATIONS
        || pragma("cipher_kdf_algorithm")? != "PBKDF2_HMAC_SHA512"
        || pragma("cipher_plaintext_header_size")?
            .parse::<u32>()
            .ok()?
            != 0
    {
        return None;
    }
    let mut salt = [0_u8; 16];
    hex::decode_to_slice(pragma("cipher_salt")?, &mut salt).ok()?;
    if &salt == b"SQLite format 3\0" {
        return None;
    }
    Some(KeyScope {
        path: location.master_db.clone(),
        file,
        salt,
        passphrase: fingerprint(passphrase),
    })
}

fn fingerprint(passphrase: &[u8]) -> [u8; 32] {
    let mut fingerprint = [0_u8; 32];
    fingerprint.copy_from_slice(ring::digest::digest(&ring::digest::SHA256, passphrase).as_ref());
    fingerprint
}

/// Reattach the codec before its first page read. Send the key directly to
/// `SQLCipher` so the raw bytes never appear in a SQL statement or its errors.
#[allow(
    unsafe_code,
    reason = "SQLCipher copies a fixed-size raw key from the live connection and buffer"
)]
fn bind_raw_key(conn: &Connection, token: &[u8; KEY_TOKEN_LENGTH]) -> rusqlite::Result<()> {
    // SAFETY: the connection has exclusive use by this opener. The token
    // remains alive throughout the call and sqlite3_key copies its bytes.
    let code = unsafe { rusqlite::ffi::sqlite3_key(conn.handle(), token.as_ptr().cast(), 67) };
    if code != rusqlite::ffi::SQLITE_OK {
        return Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(code),
            None,
        ));
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    use crate::{Library, OpenMode, fixture, write::Writer};

    fn rating(location: &crate::LibraryLocation) -> i64 {
        Library::open(location.clone(), OpenMode::ReadOnly)
            .unwrap()
            .connection()
            .query_row(
                "SELECT Rating FROM djmdContent WHERE ID=?1",
                [fixture::track_id(0)],
                |row| row.get(0),
            )
            .unwrap()
    }

    #[test]
    fn cached_writer_rebinds_the_cipher_and_preserves_write_guards() {
        let temp = tempfile::tempdir().unwrap();
        let location = fixture::build(temp.path(), fixture::Shape::default()).unwrap();
        let mut cache = WriteKeyCache::default();
        let backup = temp.path().join("backups");
        for stars in [3, 0] {
            let mut writer =
                Writer::open_cached(location.clone(), &backup, &mut cache, None).unwrap();
            assert!(cache.entry.is_some());
            assert_eq!(writer.library().location().passphrase, location.passphrase);
            let synchronous: i64 = writer
                .library()
                .connection()
                .pragma_query_value(None, "synchronous", |row| row.get(0))
                .unwrap();
            assert_eq!(synchronous, 3);
            writer.disable_automatic_backups();
            writer.set_rating(&fixture::track_id(0), stars).unwrap();
        }
        assert_eq!(rating(&location), 0);
        if crate::test_mode() {
            let mut protected = location.clone();
            protected.is_real_install = true;
            assert!(matches!(
                Writer::open_cached(protected, &backup, &mut cache, None),
                Err(crate::DbError::WriteRefused(_)),
            ));
        }

        // Failure with a deliberately invalid cached key proves that the
        // native connection used it. A fresh passphrase open must recover.
        let (_, token) = cache.entry.as_mut().unwrap();
        token[2] = if token[2] == b'0' { b'1' } else { b'0' };
        drop(Writer::open_cached(location.clone(), &backup, &mut cache, None).unwrap());
        assert!(cache.entry.is_none());

        let mut wrong = location.clone();
        wrong.passphrase = "wrong fixture password".into();
        assert!(Writer::open_cached(wrong, &backup, &mut cache, None).is_err());
        assert_eq!(rating(&location), 0);
    }

    #[test]
    fn cached_writer_validates_a_replacement_at_the_same_path() {
        let active = tempfile::tempdir().unwrap();
        let replacement = tempfile::tempdir().unwrap();
        let location = fixture::build(active.path(), fixture::Shape::default()).unwrap();
        let incoming = fixture::build(
            replacement.path(),
            fixture::Shape {
                tracks: 2,
                ..Default::default()
            },
        )
        .unwrap();
        let backup = active.path().join("backups");
        let mut cache = WriteKeyCache::default();
        drop(Writer::open_cached(location.clone(), &backup, &mut cache, None).unwrap());
        let old_salt = cache.entry.as_ref().unwrap().0.salt;

        let old_path = active.path().join("old.db");
        std::fs::rename(&location.master_db, &old_path).unwrap();
        std::fs::copy(&incoming.master_db, &location.master_db).unwrap();
        let mut writer = Writer::open_cached(location.clone(), &backup, &mut cache, None).unwrap();
        assert_ne!(cache.entry.as_ref().unwrap().0.salt, old_salt);
        assert_eq!(writer.library().live_track_count().unwrap(), 2);
        writer.disable_automatic_backups();
        writer.set_rating(&fixture::track_id(0), 5).unwrap();
        drop(writer);
        assert_ne!(rating(&location), 0);
        let mut old = location;
        old.master_db = old_path;
        assert_eq!(rating(&old), 0);
    }

    #[test]
    fn many_threads_keying_at_once_all_succeed() {
        let threads: Vec<_> = (0..16)
            .map(|_| {
                std::thread::spawn(|| {
                    ready()?;
                    let conn = Connection::open_in_memory()?;
                    conn.pragma_update(None, "key", "secret")
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap().unwrap();
        }
    }
}
