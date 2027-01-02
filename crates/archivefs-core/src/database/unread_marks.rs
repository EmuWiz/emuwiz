//! Takes the "could not be read to the end" mark off a ZIP that reads well, so
//! a mark an earlier version set for its own size limit needs no scan to go.
//! It says nothing about what the ZIP holds: no game is verified by it.

use super::{Database, db_error};
use crate::archive_platform_members::{MemberPlatformObservation, observe_zip_platform};
use crate::{ARCHIVE_PARSER_VERSION, ArchiveHealth, Result, SCAN_CACHE_VERSION, SCANNER_VERSION};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::time::UNIX_EPOCH;

/// Marked ZIPs whose first inspection had no problem: only that saves a
/// fingerprint, and it is still the one of the file the row describes.
const MARKED: &str = "FROM archives a \
     JOIN source_folders s ON s.id = a.source_folder_id \
     JOIN scan_fingerprints f \
       ON f.source_folder_id = a.source_folder_id AND f.relative_path = a.relative_path \
     WHERE a.archive_kind = 'zip' AND a.last_known_health = ?1 \
     AND a.last_verified_missing_at IS NULL AND s.removed_from_config_at IS NULL \
     AND f.archive_kind = 'zip' AND f.non_archive_kind IS NULL \
     AND f.scanner_version = ?2 AND f.parser_version = ?3 AND f.cache_version = ?4 \
     AND f.size_bytes = a.size_bytes \
     AND f.modified_time_ns / 1000000000 = a.modified_time_unix_seconds";

/// What [`Database::clear_mark_of`] did: the game that lost its mark, and
/// [`Database::library_change_counter`] just before and after, with no other
/// change between.
#[derive(Debug, Clone)]
pub struct ClearedMark {
    pub game: i64,
    pub counter: Option<(i64, i64)>,
}

/// A ZIP the library says could not be read to the end.
#[derive(Debug, Clone)]
pub struct MarkedZip {
    id: i64,
    pub path: PathBuf,
    size: i64,
    modified_ns: i64,
}

impl MarkedZip {
    /// Whether the unchanged file reads well now: the same look a scan takes.
    /// It reads the file, so never with the database held.
    pub fn reads_well_now(&self) -> bool {
        self.is_unchanged()
            && matches!(
                observe_zip_platform(&self.path),
                MemberPlatformObservation::Complete(_) | MemberPlatformObservation::OverLimit(_)
            )
            && self.is_unchanged()
    }

    fn is_unchanged(&self) -> bool {
        std::fs::metadata(&self.path).is_ok_and(|file| {
            let modified = (file.modified().ok()).and_then(|at| at.duration_since(UNIX_EPOCH).ok());
            i64::try_from(file.len()) == Ok(self.size)
                && modified.map(|at| at.as_nanos() as i64) == Some(self.modified_ns)
        })
    }
}

impl Database {
    /// This game, when it is a ZIP that may have been marked without a fault.
    pub fn marked_zip(&self, game: i64) -> Result<Option<MarkedZip>> {
        self.connection
            .query_row(
                &format!(
                    "SELECT a.id, CAST(s.path AS BLOB), CAST(a.relative_path AS BLOB), \
                     f.size_bytes, f.modified_time_ns {MARKED} AND a.id = ?5"
                ),
                params![
                    ArchiveHealth::RetryAvailable.to_string(),
                    SCANNER_VERSION,
                    ARCHIVE_PARSER_VERSION,
                    SCAN_CACHE_VERSION,
                    game
                ],
                |row| {
                    let root = PathBuf::from(OsString::from_vec(row.get(1)?));
                    Ok(MarkedZip {
                        id: row.get(0)?,
                        path: root.join(OsString::from_vec(row.get(2)?)),
                        size: row.get(3)?,
                        modified_ns: row.get(4)?,
                    })
                },
            )
            .optional()
            .map_err(|error| db_error("failed to look for a ZIP to read again", error))
    }

    /// Takes the mark off `zip`, which [`MarkedZip::reads_well_now`] said yes
    /// to. `None`: its record changed meanwhile, and the mark stays.
    pub fn clear_mark_of(&mut self, zip: &MarkedZip) -> Result<Option<ClearedMark>> {
        let failed = |error| db_error("failed to clear a ZIP that reads well", error);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(failed)?;
        let counter = || -> Result<Option<i64>> {
            let sql = "SELECT revision FROM catalogue_health_epoch WHERE id = 1";
            tx.query_row(sql, [], |row| row.get(0))
                .optional()
                .map_err(failed)
        };
        let before = counter()?;
        let changed = tx
            .execute(
                &format!(
                    "UPDATE archives SET last_known_health = ?5 WHERE id = ?6 AND id IN \
                     (SELECT a.id {MARKED} AND f.size_bytes = ?7 AND f.modified_time_ns = ?8)"
                ),
                params![
                    ArchiveHealth::RetryAvailable.to_string(),
                    SCANNER_VERSION,
                    ARCHIVE_PARSER_VERSION,
                    SCAN_CACHE_VERSION,
                    ArchiveHealth::Pending.to_string(),
                    zip.id,
                    zip.size,
                    zip.modified_ns
                ],
            )
            .map_err(failed)?;
        let counter = before.zip(counter()?);
        tx.commit().map_err(failed)?;
        Ok((changed > 0).then_some(ClearedMark {
            game: zip.id,
            counter,
        }))
    }
}
