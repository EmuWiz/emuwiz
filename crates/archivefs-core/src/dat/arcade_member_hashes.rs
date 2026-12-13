//! A disposable cache of arcade set members' SHA-1 and CRC32, so the MAME
//! Arcade check after a library scan reads again only the members that
//! changed instead of every member of every set.
//!
//! It lives beside the library as `<library>.arcade-member-hashes.sqlite3`
//! and is never authority: deleting it only means the next check reads every
//! member again. A hash is reused only while the member's shared
//! [`FileFingerprint`] (path, size, modification time, device, inode and
//! change time) is exactly the one observed when it was read; a replaced or
//! rewritten file changes its change time, so it is read again. The caller
//! never uses it on storage that cannot show a replaced file (network or
//! FUSE, see [`storage_is_weak`](crate::identity_source::hashing::storage_is_weak)).
//!
//! Why not an existing cache: `AuditHashCache` keeps at most 100,000 entries
//! in one JSON document (an arcade folder has several hundred thousand
//! members), `LocalHashCache` searches a list, and `mame_member_evidence`
//! holds reconstruction decisions rather than plain hashes.
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

pub use crate::identity_source::hashing::FileFingerprint;

/// Member hashes kept between checks. Any failure to open, read or save it
/// leaves it empty: every member is then simply read.
#[derive(Default)]
pub struct MemberHashCache {
    connection: Option<rusqlite::Connection>,
    fresh: Vec<(FileFingerprint, String, String)>,
}

/// The cache file beside the library database at `database_path`.
pub fn cache_path(database_path: &Path) -> PathBuf {
    let mut name = database_path.as_os_str().to_os_string();
    name.push(".arcade-member-hashes.sqlite3");
    PathBuf::from(name)
}

impl MemberHashCache {
    /// Opens (or creates, private to this user) the cache beside the library.
    pub fn open_beside(database_path: &Path) -> Self {
        let path = cache_path(database_path);
        if std::fs::symlink_metadata(&path).is_ok_and(|m| !m.file_type().is_file()) {
            return Self::default();
        }
        let opened = rusqlite::Connection::open(&path).and_then(|connection| {
            connection.execute_batch(
                "CREATE TABLE IF NOT EXISTS member_hashes (
                     path BLOB PRIMARY KEY,
                     fingerprint TEXT NOT NULL,
                     sha1 TEXT NOT NULL,
                     crc32 TEXT NOT NULL
                 )",
            )?;
            Ok(connection)
        });
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
        Self {
            connection: opened.ok(),
            fresh: Vec::new(),
        }
    }

    /// The hashes read earlier for this file, if it is still exactly that file.
    pub fn lookup(&self, current: &FileFingerprint) -> Option<(String, String)> {
        let connection = self.connection.as_ref()?;
        let (saved, sha1, crc32) = connection
            .query_row(
                "SELECT fingerprint, sha1, crc32 FROM member_hashes WHERE path = ?1",
                [current.path.as_os_str().as_bytes()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )
            .ok()?;
        let saved: FileFingerprint = serde_json::from_str(&saved).ok()?;
        // A fingerprint without an object stamp never vouches for anything.
        (saved.object.is_some() && &saved == current).then_some((sha1, crc32))
    }

    /// A file read earlier with this content. The caller looks at it again.
    pub fn holding(&self, crc32: &str, sha1: &str) -> Option<PathBuf> {
        use std::os::unix::ffi::OsStringExt as _;
        let connection = self.connection.as_ref()?;
        let mut statement = connection
            .prepare("SELECT path FROM member_hashes WHERE crc32 = ?1 AND sha1 = ?2")
            .ok()?;
        let paths = statement
            .query_map([crc32, sha1], |row| row.get::<_, Vec<u8>>(0))
            .ok()?;
        paths
            .flatten()
            .map(|path| PathBuf::from(std::ffi::OsString::from_vec(path)))
            .find(|path| path.is_file())
    }

    /// The CRC32 of every file read so far, by path. Not checked against the
    /// files as they are now: a hint for an overview, never proof.
    pub fn known_crc32(&self) -> std::collections::HashMap<PathBuf, String> {
        use std::os::unix::ffi::OsStringExt as _;
        let Some(connection) = self.connection.as_ref() else {
            return Default::default();
        };
        let Ok(mut statement) = connection.prepare("SELECT path, crc32 FROM member_hashes") else {
            return Default::default();
        };
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, String>(1)?))
        });
        rows.into_iter()
            .flatten()
            .flatten()
            .map(|(path, crc32)| {
                (
                    PathBuf::from(std::ffi::OsString::from_vec(path)),
                    crc32.to_ascii_lowercase(),
                )
            })
            .collect()
    }

    /// Remembers hashes read while the file had fingerprint `read_as`
    /// (saved by [`Self::save`]).
    pub fn record(&mut self, read_as: FileFingerprint, sha1: &str, crc32: &str) {
        if self.connection.is_some() && read_as.object.is_some() {
            self.fresh
                .push((read_as, sha1.to_string(), crc32.to_string()));
        }
    }

    /// Saves what was read since the last save, in one transaction.
    pub fn save(&mut self) {
        let fresh = std::mem::take(&mut self.fresh);
        let Some(connection) = self.connection.as_mut() else {
            return;
        };
        let Ok(tx) = connection.transaction() else {
            return;
        };
        for (fingerprint, sha1, crc32) in &fresh {
            let Ok(encoded) = serde_json::to_string(fingerprint) else {
                continue;
            };
            let _ = tx.execute(
                "INSERT INTO member_hashes (path, fingerprint, sha1, crc32)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(path) DO UPDATE SET
                  fingerprint = excluded.fingerprint, sha1 = excluded.sha1, crc32 = excluded.crc32",
                rusqlite::params![
                    fingerprint.path.as_os_str().as_bytes(),
                    encoded,
                    sha1,
                    crc32
                ],
            );
        }
        let _ = tx.commit();
    }
}
