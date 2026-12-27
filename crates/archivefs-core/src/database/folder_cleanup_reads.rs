//! Reads for Library cleanup's folder clean-up
//! ([`crate::library_cleanup::folders`]). Read-only.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;

use super::*;

impl Database {
    /// Every record id in the library.
    pub(crate) fn all_record_ids(&self) -> Result<Vec<i64>> {
        let mut statement = self
            .connection
            .prepare("SELECT id FROM archives")
            .map_err(|error| db_error("list the library's records", error))?;
        statement
            .query_map([], |row| row.get(0))
            .and_then(|rows| rows.collect::<rusqlite::Result<_>>())
            .map_err(|error| db_error("list the library's records", error))
    }

    /// Every game folder ever in the library: its path, and whether it has
    /// been removed from the settings.
    pub(crate) fn source_folder_places(&self) -> Result<HashMap<i64, (PathBuf, bool)>> {
        let mut statement = self
            .connection
            .prepare("SELECT id, path, removed_from_config_at IS NOT NULL FROM source_folders")
            .map_err(|error| db_error("list the game folders", error))?;
        statement
            .query_map([], |row| {
                let path: Vec<u8> = match row.get_ref(1)? {
                    rusqlite::types::ValueRef::Text(t) | rusqlite::types::ValueRef::Blob(t) => {
                        t.to_vec()
                    }
                    _ => Vec::new(),
                };
                Ok((
                    row.get::<_, i64>(0)?,
                    (
                        PathBuf::from(OsStr::from_bytes(&path)),
                        row.get::<_, bool>(2)?,
                    ),
                ))
            })
            .and_then(|rows| rows.collect::<rusqlite::Result<_>>())
            .map_err(|error| db_error("list the game folders", error))
    }

    /// A record's place, and when it was first and last seen.
    pub(crate) fn record_place_and_seen(
        &self,
        id: i64,
    ) -> Result<Option<(PathBuf, String, String)>> {
        self.connection
            .query_row(
                "SELECT absolute_path_cached, first_seen_at, last_seen_at FROM archives WHERE id = ?1",
                [id],
                |row| {
                    let path: Vec<u8> = row.get(0)?;
                    Ok((
                        PathBuf::from(OsStr::from_bytes(&path)),
                        row.get(1)?,
                        row.get(2)?,
                    ))
                },
            )
            .optional()
            .map_err(|error| db_error("read when a game was seen", error))
    }

    /// When a record was marked missing, if it is.
    pub(crate) fn record_marked_missing_at(&self, id: i64) -> Result<Option<String>> {
        self.connection
            .query_row(
                "SELECT last_verified_missing_at FROM archives WHERE id = ?1",
                [id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()
            .map(Option::flatten)
            .map_err(|error| db_error("read when a game was marked missing", error))
    }

    /// Whether one scan saw both records present: then both files existed at
    /// once, and the newer one is a separate copy, not the old one moved.
    pub(crate) fn seen_present_in_one_scan(&self, a: i64, b: i64) -> Result<bool> {
        self.connection
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM archive_scan_observations x \
                 JOIN archive_scan_observations y ON y.scan_run_id = x.scan_run_id \
                 WHERE x.archive_id = ?1 AND y.archive_id = ?2 \
                 AND x.observation <> 'missing' AND y.observation <> 'missing')",
                [a, b],
                |row| row.get(0),
            )
            .map_err(|error| db_error("compare when two games were seen", error))
    }
}
