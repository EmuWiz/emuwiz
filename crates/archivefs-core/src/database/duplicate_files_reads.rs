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

impl Database {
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
