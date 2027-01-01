//! What a comparison of the library's files found out is kept: the SHA-256 of
//! each file it read, in the library row's own `content_hash` (full-file
//! SHA-256 hex, see `docs/DATABASE_DESIGN.md`), which a scan clears as soon as
//! the file's size or time is another. A recording's is its fingerprint from
//! the import and is never written here. So a comparison that
//! was stopped, or an EmuWiz that was closed, never reads those files again.
//!
//! It only ever says which files are worth comparing: before a copy is moved
//! both files are read again.

use std::collections::HashMap;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::params;

use super::organisation_paths::open_durable_connection;
use crate::repair::{ChecksumMemory, FullFileIdentity, SavedCopies};

/// Saved in parcels: each is one short write.
const PARCEL: usize = 200;
const PARCEL_EVERY: Duration = Duration::from_secs(10);

struct Saved {
    sha256: String,
    size: u64,
    modified: i64,
}

/// The saved checksums of a library, and the place for new ones.
pub struct ComparedFiles {
    database: PathBuf,
    known: HashMap<PathBuf, Saved>,
    waiting: Vec<(PathBuf, Saved)>,
    saved_at: Instant,
}

impl ComparedFiles {
    pub fn load(database: &Path) -> crate::Result<Self> {
        let db = super::Database::open_read_only(database)?;
        Ok(Self {
            database: database.to_path_buf(),
            known: read(&db)?,
            waiting: Vec::new(),
            saved_at: Instant::now(),
        })
    }

    /// Writes what is waiting. When the library is busy it stays waiting.
    fn save(&mut self) {
        self.saved_at = Instant::now();
        if self.waiting.is_empty() {
            return;
        }
        let write = || -> Result<(), String> {
            // Opened for each parcel: nothing holds the library in between.
            let mut connection = open_durable_connection(&self.database)?;
            let parcel = connection.transaction().map_err(|e| e.to_string())?;
            for (path, saved) in &self.waiting {
                parcel
                    .execute(
                        "UPDATE archives SET content_hash = ?1 WHERE absolute_path_cached = ?2 \
                         AND size_bytes = ?3 AND modified_time_unix_seconds = ?4 \
                         AND archive_kind <> 'preservation_recording'",
                        params![
                            saved.sha256,
                            path.as_os_str().as_bytes(),
                            i64::try_from(saved.size).unwrap_or(i64::MAX),
                            saved.modified
                        ],
                    )
                    .map_err(|e| e.to_string())?;
            }
            parcel.commit().map_err(|e| e.to_string())
        };
        match write() {
            Ok(()) => self.waiting.clear(),
            Err(why) => log::debug!("compared files are saved later: {why}"),
        }
    }
}

impl ChecksumMemory for ComparedFiles {
    fn known(&self, path: &Path) -> Option<FullFileIdentity> {
        let saved = self.known.get(path)?;
        let now = std::fs::symlink_metadata(path).ok()?;
        (now.is_file() && now.len() == saved.size && now.mtime() == saved.modified).then(|| {
            FullFileIdentity {
                size_bytes: saved.size,
                sha256: saved.sha256.clone(),
            }
        })
    }

    fn learned(&mut self, path: &Path, found: &FullFileIdentity) {
        let Ok(now) = std::fs::symlink_metadata(path) else {
            return;
        };
        if now.len() != found.size_bytes {
            return;
        }
        let saved = Saved {
            sha256: found.sha256.clone(),
            size: found.size_bytes,
            modified: now.mtime(),
        };
        self.waiting.push((path.to_path_buf(), saved));
        if self.waiting.len() >= PARCEL || self.saved_at.elapsed() >= PARCEL_EVERY {
            self.save();
        }
    }
}

/// Also when the comparison was stopped.
impl Drop for ComparedFiles {
    fn drop(&mut self) {
        self.save();
    }
}

fn read(db: &super::Database) -> crate::Result<HashMap<PathBuf, Saved>> {
    let failed = |error| super::db_error("read the compared files", error);
    let mut statement = db
        .connection
        .prepare(
            "SELECT CAST(a.absolute_path_cached AS BLOB), a.content_hash, a.size_bytes, \
             a.modified_time_unix_seconds \
             FROM archives a JOIN source_folders s ON s.id = a.source_folder_id \
             WHERE length(a.content_hash) = 64 AND a.last_verified_missing_at IS NULL \
               AND s.removed_from_config_at IS NULL AND a.size_bytes > 0 \
               AND a.modified_time_unix_seconds IS NOT NULL",
        )
        .map_err(failed)?;
    statement
        .query_map([], |row| {
            Ok((
                PathBuf::from(std::ffi::OsString::from_vec(row.get(0)?)),
                Saved {
                    sha256: row.get(1)?,
                    size: row.get::<_, i64>(2)?.max(0) as u64,
                    modified: row.get(3)?,
                },
            ))
        })
        .and_then(Iterator::collect)
        .map_err(failed)
}

impl super::Database {
    /// The files an earlier comparison found to be the same. Reads no file.
    pub fn compared_copies(&self) -> crate::Result<Vec<SavedCopies>> {
        let mut alike: std::collections::BTreeMap<(u64, String), Vec<PathBuf>> = Default::default();
        for (path, saved) in read(self)? {
            alike
                .entry((saved.size, saved.sha256))
                .or_default()
                .push(path);
        }
        Ok(alike
            .into_iter()
            .filter(|(_, paths)| paths.len() > 1)
            .map(|((_, sha256), mut paths)| {
                paths.sort();
                SavedCopies {
                    checksum: format!("sha256:{sha256}"),
                    paths,
                }
            })
            .collect())
    }
}

#[cfg(test)]
#[path = "compared_files_tests.rs"]
mod tests;
