//! Reads for Library cleanup's folder clean-up
//! ([`crate::library_cleanup::folders`]). Read-only.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;

use super::*;

/// An entry of a game folder that has ScummVM games.
pub(crate) struct EntryBesideGames {
    pub(crate) id: i64,
    pub(crate) source: i64,
    pub(crate) path: PathBuf,
    /// A folder listed as a ScummVM game, not a file.
    pub(crate) scummvm_game: bool,
    pub(crate) title: String,
    /// The library knows it as a game of its own ([`KNOWN_ON_ITS_OWN`]).
    pub(crate) known_on_its_own: bool,
}

/// What shows that the entry `o` of `archives` is a game of its own, although
/// it lies in the folder of a ScummVM game: a catalogue, its contents, an
/// import or ScreenScraper named it, or its system is another one. That its
/// folder is a ScummVM folder says nothing. (`dat_set_audit_results` has no
/// index by entry: it is read once, not for every entry.)
pub(crate) const KNOWN_ON_ITS_OWN: &str = "(\
    EXISTS (SELECT 1 FROM library_dat_identities d WHERE d.archive_id = o.id \
            AND d.verification_state NOT IN ('no_match', 'no_usable_evidence')) \
    OR o.id IN (SELECT archive_id FROM dat_set_audit_results WHERE archive_id IS NOT NULL) \
    OR EXISTS (SELECT 1 FROM verified_identity_facts d WHERE d.archive_id = o.id) \
    OR EXISTS (SELECT 1 FROM screenscraper_enrichments d WHERE d.archive_id = o.id) \
    OR EXISTS (SELECT 1 FROM discovery_import_records d WHERE d.archive_id = o.id) \
    OR EXISTS (SELECT 1 FROM platform_assignments d WHERE d.archive_id = o.id \
            AND d.is_current = 1 AND d.platform <> 'ScummVM'))";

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

    /// Whether one scan saw both records present: then both files existed at
    /// once, and the newer one is a separate copy, not the old one moved.
    pub(crate) fn seen_present_in_one_scan(&self, a: i64, b: i64) -> Result<bool> {
        self.connection
            .query_row(
                // Read by record on both sides: by scan, SQLite goes through
                // every game of each scan, for every old record.
                "SELECT EXISTS (SELECT 1 FROM archive_scan_observations x \
                 WHERE x.archive_id = ?1 AND x.observation <> 'missing' \
                 AND +x.scan_run_id IN (SELECT y.scan_run_id \
                 FROM archive_scan_observations y \
                 WHERE y.archive_id = ?2 AND y.observation <> 'missing'))",
                [a, b],
                |row| row.get(0),
            )
            .map_err(|error| db_error("compare when two games were seen", error))
    }

    /// These records, without their saved identity reports.
    pub(crate) fn records_by_id_without_reports(
        &self,
        ids: &[i64],
    ) -> Result<Vec<PersistedArchive>> {
        let select = ARCHIVE_SELECT.replace("a.identity_report_json", "NULL");
        let mut statement = self
            .connection
            .prepare(&format!("{select} WHERE a.id = ?1"))
            .map_err(|error| db_error("read some games", error))?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(archive) = statement
                .query_row([id], persisted_archive_from_row)
                .optional()
                .map_err(|error| db_error("read some games", error))?
            {
                out.push(archive);
            }
        }
        Ok(out)
    }

    /// The records a scan could have moved, and what they could be compared
    /// with: every record the scan run `scan_run_id` added, every record
    /// sharing a file name with one of them (old records marked missing and
    /// current ones alike), and the records at `also_paths`. Nothing else of
    /// the library is read.
    pub(crate) fn records_near_scan(
        &self,
        scan_run_id: i64,
        also_paths: &[PathBuf],
    ) -> Result<Vec<i64>> {
        // What the run added, and every record sharing a file name with one
        // of them: one query (SQLite builds a passing index for the join).
        let mut ids: BTreeSet<i64> = {
            let mut statement = self
                .connection
                .prepare(
                    "SELECT DISTINCT b.id FROM archive_scan_observations o \
                     JOIN archives a ON a.id = o.archive_id \
                     JOIN archives b ON b.file_name_cached = a.file_name_cached \
                     WHERE o.scan_run_id = ?1 AND o.observation = 'added'",
                )
                .map_err(|error| db_error("list what a scan added", error))?;
            statement
                .query_map([scan_run_id], |row| row.get(0))
                .and_then(|rows| rows.collect::<rusqlite::Result<_>>())
                .map_err(|error| db_error("list what a scan added", error))?
        };
        let mut by_path = self
            .connection
            .prepare("SELECT id FROM archives WHERE absolute_path_cached = ?1")
            .map_err(|error| db_error("look up a game by its place", error))?;
        for path in also_paths {
            let found: Vec<i64> = by_path
                .query_map([path.as_os_str().as_bytes()], |row| row.get(0))
                .and_then(|rows| rows.collect::<rusqlite::Result<_>>())
                .map_err(|error| db_error("look up a game by its place", error))?;
            ids.extend(found);
        }
        Ok(ids.into_iter().collect())
    }

    /// The listed ScummVM games, and every file listed in the same game folders.
    pub(crate) fn entries_beside_scummvm_games(&self) -> Result<Vec<EntryBesideGames>> {
        let mut statement = self
            .connection
            .prepare(&format!(
                "SELECT o.id, o.source_folder_id, o.absolute_path_cached, \
                        o.archive_kind = 'scummvm_directory', o.display_name, \
                        o.archive_kind <> 'scummvm_directory' AND {KNOWN_ON_ITS_OWN} \
                 FROM archives o JOIN source_folders s ON s.id = o.source_folder_id \
                 WHERE s.removed_from_config_at IS NULL \
                   AND o.archive_kind <> 'installed_game' \
                   AND (o.archive_kind <> 'scummvm_directory' \
                        OR o.last_verified_missing_at IS NULL) \
                   AND o.source_folder_id IN (SELECT source_folder_id FROM archives \
                        WHERE archive_kind = 'scummvm_directory' \
                          AND last_verified_missing_at IS NULL)",
            ))
            .map_err(|error| db_error("list files of ScummVM games", error))?;
        statement
            .query_map([], |row| {
                Ok(EntryBesideGames {
                    id: row.get(0)?,
                    source: row.get(1)?,
                    path: PathBuf::from(
                        <std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(
                            row.get(2)?,
                        ),
                    ),
                    scummvm_game: row.get(3)?,
                    title: row.get(4)?,
                    known_on_its_own: row.get(5)?,
                })
            })
            .and_then(|rows| rows.collect::<rusqlite::Result<_>>())
            .map_err(|error| db_error("list files of ScummVM games", error))
    }

    /// The files of the source at `source` that are listed as games of their
    /// own ([`KNOWN_ON_ITS_OWN`]): a scan goes on listing them where they lie
    /// in the folder of a ScummVM game. Left out, one would lose the system
    /// its own header gave it.
    pub(crate) fn files_known_on_their_own(&self, source: &Path) -> Result<HashSet<PathBuf>> {
        let mut statement = self
            .connection
            .prepare(&format!(
                "SELECT o.absolute_path_cached FROM archives o \
                 JOIN source_folders s ON s.id = o.source_folder_id \
                 WHERE s.path = ?1 \
                   AND o.archive_kind NOT IN ('scummvm_directory', 'installed_game') \
                   AND {KNOWN_ON_ITS_OWN}"
            ))
            .map_err(|error| db_error("list games in ScummVM folders", error))?;
        statement
            .query_map([source.as_os_str().as_bytes()], |row| {
                row.get::<_, Vec<u8>>(0)
            })
            .and_then(|rows| {
                rows.map(|row| {
                    row.map(|path| {
                        PathBuf::from(
                            <std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(path),
                        )
                    })
                })
                .collect::<rusqlite::Result<_>>()
            })
            .map_err(|error| db_error("list games in ScummVM folders", error))
    }

    /// The records the scan run `scan_run_id` added.
    pub(crate) fn records_added_by_scan(&self, scan_run_id: i64) -> Result<Vec<i64>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT archive_id FROM archive_scan_observations \
                 WHERE scan_run_id = ?1 AND observation = 'added'",
            )
            .map_err(|error| db_error("list what a scan added", error))?;
        statement
            .query_map([scan_run_id], |row| row.get(0))
            .and_then(|rows| rows.collect::<rusqlite::Result<_>>())
            .map_err(|error| db_error("list what a scan added", error))
    }

    #[cfg(test)]
    pub(crate) fn last_scan_run_id_for_tests(&self) -> i64 {
        self.connection
            .query_row("SELECT MAX(id) FROM scan_runs", [], |row| row.get(0))
            .expect("a scan ran")
    }

    /// Which of these records had their system taken from the folder name.
    pub(crate) fn folder_guessed_platform_ids_for(&self, ids: &[i64]) -> Result<HashSet<i64>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT EXISTS (SELECT 1 FROM platform_assignments \
                 WHERE archive_id = ?1 AND is_current = 1 AND source = 'folder_alias')",
            )
            .map_err(|error| db_error("read how a game's system was chosen", error))?;
        let mut out = HashSet::new();
        for id in ids {
            if statement
                .query_row([id], |row| row.get::<_, bool>(0))
                .map_err(|error| db_error("read how a game's system was chosen", error))?
            {
                out.insert(*id);
            }
        }
        Ok(out)
    }
}
