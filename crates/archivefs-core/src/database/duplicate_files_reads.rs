//! Read for Clean Up Library's "Review duplicate files" and "Potential
//! storage savings" ([`crate::library_cleanup::duplicates`]). Read-only.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;

use super::*;

/// One present game file in a game folder of the settings: its path, size
/// and file name, and the SHA-1 of its contents when a current, verified
/// check recorded one for this very file (same size as now).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresentFile {
    pub id: i64,
    pub path: PathBuf,
    pub size_bytes: u64,
    pub checked_sha1: Option<String>,
    /// The system the library has for it now, if any.
    pub platform: Option<String>,
}

/// A file that a rename kept under its name with a number, because another
/// file already had the name (`library_numbered_names`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NumberedName {
    pub archive_id: i64,
    /// The file that had the name, where it was at the rename.
    pub beside_path: PathBuf,
    /// Its library entry, which follows it when it is moved or renamed.
    pub beside_archive_id: Option<i64>,
}

impl Database {
    /// Every file kept with a number. None in a library from before EmuWiz
    /// recorded them.
    pub fn numbered_names(&self) -> Result<Vec<NumberedName>> {
        let recorded: bool = self
            .connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='library_numbered_names')",
                [],
                |row| row.get(0),
            )
            .map_err(|error| db_error("look for numbered files", error))?;
        if !recorded {
            return Ok(Vec::new());
        }
        let mut statement = self
            .connection
            .prepare(
                "SELECT archive_id, beside_path, beside_archive_id FROM library_numbered_names \
                 ORDER BY archive_id",
            )
            .map_err(|error| db_error("list numbered files", error))?;
        statement
            .query_map([], |row| {
                let path: Vec<u8> = row.get(1)?;
                Ok(NumberedName {
                    archive_id: row.get(0)?,
                    beside_path: PathBuf::from(OsStr::from_bytes(&path)),
                    beside_archive_id: row.get(2)?,
                })
            })
            .and_then(|rows| rows.collect::<rusqlite::Result<_>>())
            .map_err(|error| db_error("list numbered files", error))
    }

    /// Every present game file of the game folders in the settings, with its
    /// checked contents' SHA-1 where a current verified check has one.
    /// Installed games are not game files of a folder and are left out.
    pub fn present_files_for_duplicates(&self) -> Result<Vec<PresentFile>> {
        let mut statement = self
            .connection
            .prepare(&format!(
                "SELECT a.id, a.absolute_path_cached, a.size_bytes, \
                 (SELECT json_extract(d.facts_json, '$.audited_hashes.sha1') \
                    FROM library_dat_identities d \
                   WHERE d.archive_id = a.id \
                     AND d.verification_state = 'verified_single_match' \
                     AND d.revision_marked_stale = 0 \
                     AND json_extract(d.facts_json, '$.audit_file.size_bytes') = a.size_bytes \
                   LIMIT 1), \
                 (SELECT p.platform FROM platform_assignments p \
                   WHERE p.archive_id = a.id AND p.is_current = 1 LIMIT 1) \
                 FROM archives a JOIN source_folders s ON s.id = a.source_folder_id \
                 WHERE a.last_verified_missing_at IS NULL \
                   AND s.removed_from_config_at IS NULL \
                   AND a.archive_kind <> '{INSTALLED_GAME_ARCHIVE_KIND}' \
                   AND a.size_bytes > 0"
            ))
            .map_err(|error| db_error("list the present game files", error))?;
        statement
            .query_map([], |row| {
                let path: Vec<u8> = match row.get_ref(1)? {
                    rusqlite::types::ValueRef::Text(t) | rusqlite::types::ValueRef::Blob(t) => {
                        t.to_vec()
                    }
                    _ => Vec::new(),
                };
                Ok(PresentFile {
                    id: row.get(0)?,
                    path: PathBuf::from(OsStr::from_bytes(&path)),
                    size_bytes: row.get::<_, i64>(2)?.max(0) as u64,
                    checked_sha1: row.get(3)?,
                    platform: row.get(4)?,
                })
            })
            .and_then(|rows| rows.collect::<rusqlite::Result<_>>())
            .map_err(|error| db_error("list the present game files", error))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbered_files_are_read_and_an_older_library_simply_has_none() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open_or_create(dir.path().join("library.sqlite3")).unwrap();
        // As before the table existed, then with the agreed columns.
        db.connection
            .execute_batch("DROP TABLE IF EXISTS library_numbered_names")
            .unwrap();
        assert_eq!(db.numbered_names().unwrap(), []);
        db.connection
            .execute_batch(
                "CREATE TABLE library_numbered_names (archive_id INTEGER PRIMARY KEY, \
                 wanted_name BLOB NOT NULL, number INTEGER NOT NULL, beside_path BLOB NOT NULL, \
                 beside_archive_id INTEGER, transaction_id TEXT NOT NULL, created_at TEXT NOT NULL); \
                 INSERT INTO library_numbered_names VALUES \
                 (4, CAST('A.nes' AS BLOB), 1, CAST('/g/A.nes' AS BLOB), NULL, 't', 'now'), \
                 (5, CAST('B.nes' AS BLOB), 2, CAST('/g/B.nes' AS BLOB), 9, 't', 'now');",
            )
            .unwrap();
        let name = |archive_id, beside: &str, beside_archive_id| NumberedName {
            archive_id,
            beside_path: beside.into(),
            beside_archive_id,
        };
        assert_eq!(
            db.numbered_names().unwrap(),
            [name(4, "/g/A.nes", None), name(5, "/g/B.nes", Some(9))]
        );
    }
}
