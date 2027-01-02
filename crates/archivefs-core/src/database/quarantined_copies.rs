//! Read-only: what a copy in quarantine has in the library, and which present
//! files may be identical to it by their saved checksums.

use std::collections::HashSet;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;

use rusqlite::{OptionalExtension, params};

use super::{Database, db_error};
use crate::Result;

/// A present game file, with the SHA-256 a comparison saved for it.
pub(crate) struct SizedFile {
    pub id: i64,
    pub path: PathBuf,
    pub size: u64,
    pub sha256: Option<String>,
}

impl Database {
    /// The present files of the game folders that have one of `sizes`.
    pub(crate) fn present_files_of_sizes(&self, sizes: &HashSet<u64>) -> Result<Vec<SizedFile>> {
        let error = |error| db_error("failed to list the present files", error);
        let mut statement = self
            .connection
            .prepare(
                "SELECT a.id, CAST(a.absolute_path_cached AS BLOB), a.size_bytes, a.content_hash \
                 FROM archives a JOIN source_folders s ON s.id = a.source_folder_id \
                 WHERE a.last_verified_missing_at IS NULL AND s.removed_from_config_at IS NULL \
                   AND a.size_bytes > 0",
            )
            .map_err(error)?;
        let rows = statement
            .query_map([], |row| {
                Ok(SizedFile {
                    id: row.get(0)?,
                    path: PathBuf::from(OsString::from_vec(row.get(1)?)),
                    size: row.get::<_, i64>(2)?.max(0) as u64,
                    sha256: row.get(3)?,
                })
            })
            .map_err(error)?;
        rows.filter(|row| row.as_ref().map_or(true, |row| sizes.contains(&row.size)))
            .collect::<rusqlite::Result<_>>()
            .map_err(error)
    }

    /// The names of the collections a record is in, favourites first, and
    /// whether it has accepted game details.
    pub(crate) fn belongings_of(&self, id: i64) -> Result<(Vec<String>, bool)> {
        let read = || -> rusqlite::Result<(Vec<String>, bool)> {
            let collections = self
                .connection
                .prepare_cached(
                    "SELECT c.name FROM game_collection_items i \
                     JOIN game_collections c ON c.id = i.collection_id \
                     JOIN archives a ON a.id = i.archive_id AND a.created_at = i.archive_created_at \
                     WHERE i.archive_id = ?1 ORDER BY c.kind, c.name",
                )?
                .query_map([id], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            let details = self
                .connection
                .prepare_cached("SELECT 1 FROM screenscraper_enrichments WHERE archive_id = ?1")?
                .exists([id])?;
            Ok((collections, details))
        };
        read().map_err(|error| db_error("failed to read saved games", error))
    }

    /// The SHA-1 a catalogue check read for this record when its file had
    /// this size.
    pub(crate) fn checked_sha1_of(&self, id: i64, size: u64) -> Result<Option<String>> {
        let sha1 = "json_extract(facts_json, '$.audited_hashes.sha1')";
        self.connection
            .prepare_cached(&format!(
                "SELECT {sha1} FROM library_dat_identities WHERE archive_id = ?1 \
                 AND json_extract(facts_json, '$.audit_file.size_bytes') = ?2 \
                 AND {sha1} IS NOT NULL LIMIT 1"
            ))
            .and_then(|mut statement| {
                statement
                    .query_row(
                        params![id, i64::try_from(size).unwrap_or(i64::MAX)],
                        |row| row.get(0),
                    )
                    .optional()
            })
            .map_err(|error| db_error("failed to read a saved checksum", error))
    }
}
