//! Takes the "could not be read to the end" mark off ZIPs that read well, so
//! a mark an earlier version set for its own size limit needs no scan to go.

use super::{Database, db_error};
use crate::archive_platform_members::{MemberPlatformObservation, observe_zip_platform};
use crate::{ARCHIVE_PARSER_VERSION, ArchiveHealth, Result, SCAN_CACHE_VERSION, SCANNER_VERSION};
use rusqlite::{TransactionBehavior, params};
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

/// A ZIP the library says could not be read to the end.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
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
            && !matches!(
                observe_zip_platform(&self.path),
                MemberPlatformObservation::Incomplete(_)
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
    /// The ZIPs that may have been marked without a fault, largest first.
    pub fn marked_zips(&self) -> Result<Vec<MarkedZip>> {
        let failed = |error| db_error("failed to look for ZIPs to read again", error);
        let mut statement = self
            .connection
            .prepare(&format!(
                "SELECT a.id, CAST(s.path AS BLOB), CAST(a.relative_path AS BLOB), \
                 f.size_bytes, f.modified_time_ns {MARKED} ORDER BY a.size_bytes DESC, a.id"
            ))
            .map_err(failed)?;
        statement
            .query_map(
                params![
                    ArchiveHealth::RetryAvailable.to_string(),
                    SCANNER_VERSION,
                    ARCHIVE_PARSER_VERSION,
                    SCAN_CACHE_VERSION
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
            .map_err(failed)?
            .collect::<std::result::Result<_, _>>()
            .map_err(failed)
    }

    /// Takes the mark off `seen`, which [`MarkedZip::reads_well_now`] said yes
    /// to. One whose record changed meanwhile keeps it. How many lost it.
    pub fn clear_marks_of(&mut self, seen: &[MarkedZip]) -> Result<usize> {
        let failed = |error| db_error("failed to clear ZIPs that read well", error);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(failed)?;
        let mut cleared = 0;
        for zip in seen {
            cleared += tx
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
        }
        tx.commit().map_err(failed)?;
        Ok(cleared)
    }
}
