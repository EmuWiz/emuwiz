//! Assignment rows for systems confirmed for a whole folder
//! ([`crate::confirmed_folders`]). A confirmed folder is the person's choice,
//! never identity: it ranks above folder-name guesses and a source folder's
//! default, below header, RomM, verified-catalogue evidence and a game's own
//! manual choice, so contradicting evidence always wins and is reported.

use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use rusqlite::{OptionalExtension, params};

use super::{
    ARCHIVE_MEMBER_PLATFORM_SOURCE, CONFIRMED_FOLDER_SOURCE, Database, FOLDER_NAME_AUTO_SOURCE,
    MANUAL_PLATFORM_SOURCE, db_error, is_folder_confirmation, provenance_priority,
};
use crate::Result;

/// A present game in the library, with its current system.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderGame {
    pub archive_id: i64,
    pub path: PathBuf,
    /// The folder the scan started from.
    pub source_root: PathBuf,
    /// That folder is still one of the person's game folders. A game of a
    /// removed one can be an old record: see `unsystemed_folders`.
    pub source_configured: bool,
    /// Played straight from the file (not from inside an archive).
    pub direct: bool,
    /// The current system and where it came from.
    pub current: Option<(String, String)>,
    /// A catalogue of the current system lists exactly this file.
    pub in_catalogue: bool,
}

/// The systems of the catalogues that list exactly the file of game `a`, one
/// a line (empty where an older record does not say); none: no such match.
const LISTED_UNDER: &str = "(SELECT group_concat(CASE \
     WHEN json_valid(CAST(i.facts_json AS TEXT)) THEN COALESCE(json_extract(\
     CAST(i.facts_json AS TEXT), '$.source.configured_platform'), '') ELSE '' END, char(10)) \
     FROM library_dat_identities i WHERE i.archive_id = a.id \
     AND i.verification_state = 'verified_single_match' AND i.revision_marked_stale = 0)";

/// Whether one of those matches is of `current`. A match left from a system
/// the game had earlier says nothing for the one it has now.
fn listed_under(systems: Option<&str>, current: &str) -> bool {
    systems.is_some_and(|systems| {
        systems.split('\n').any(|system| {
            system.is_empty() || crate::dat::catalogue_recognition::same_platform(system, current)
        })
    })
}

/// What confirming one game's system did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmOutcome {
    /// Now confirmed for this folder.
    Confirmed,
    /// Already confirmed, or the same system from stronger evidence.
    Already,
    /// The person chose a system for this game itself: it stays.
    OwnChoice,
    /// Stronger evidence says another system: it stays, and is reported.
    Conflict { platform: String, source: String },
}

/// A game, the system its folder name gave it, and what it had before
/// (platform, source).
pub type FolderNameChange = (i64, String, Option<(String, String)>);

impl Database {
    /// Present games whose path is inside `folder` (any depth).
    pub fn games_in_folder(&self, folder: &Path) -> Result<Vec<FolderGame>> {
        let mut prefix = folder.as_os_str().as_bytes().to_vec();
        if prefix.last() != Some(&b'/') {
            prefix.push(b'/');
        }
        self.folder_games(Some(&prefix), false)
    }

    /// Up to `limit` present files of `folder`, spread over all of them, with
    /// the size and date the library has. A scan
    /// refreshes both, so they say what is there, never what was.
    pub(crate) fn files_known_in_folder(
        &self,
        folder: &Path,
        limit: usize,
    ) -> Result<Vec<crate::confirmed_folders::KnownFile>> {
        let mut prefix = folder.as_os_str().as_bytes().to_vec();
        if prefix.last() != Some(&b'/') {
            prefix.push(b'/');
        }
        let length = i64::try_from(prefix.len()).unwrap_or(i64::MAX);
        let mut statement = self
            .connection
            .prepare(
                "SELECT CAST(absolute_path_cached AS BLOB), size_bytes, \
                 modified_time_unix_seconds FROM archives \
                 WHERE last_verified_missing_at IS NULL \
                 AND substr(CAST(absolute_path_cached AS BLOB), 1, ?1) = ?2 \
                 AND size_bytes IS NOT NULL \
                 AND modified_time_unix_seconds IS NOT NULL ORDER BY id",
            )
            .map_err(|error| db_error("failed to prepare the files of a folder", error))?;
        let rows = statement
            .query_map(params![length, prefix], |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .and_then(Iterator::collect::<std::result::Result<Vec<_>, _>>)
            .map_err(|error| db_error("failed to read the files of a folder", error))?;
        let step = rows.len().div_ceil(limit.max(1)).max(1);
        Ok(rows
            .into_iter()
            .step_by(step)
            .filter_map(|(path, size, modified_unix)| {
                Some(crate::confirmed_folders::KnownFile {
                    relative: PathBuf::from(std::ffi::OsString::from_vec(
                        path[prefix.len()..].to_vec(),
                    )),
                    size: u64::try_from(size).ok()?,
                    modified_unix,
                })
            })
            .collect())
    }

    /// [`Self::games_in_folder`], with games marked missing too.
    pub fn games_in_folder_with_missing(&self, folder: &Path) -> Result<Vec<FolderGame>> {
        let mut prefix = folder.as_os_str().as_bytes().to_vec();
        if prefix.last() != Some(&b'/') {
            prefix.push(b'/');
        }
        self.folder_games(Some(&prefix), true)
    }

    /// Every present game, read once. A caller that needs several folders'
    /// games filters this in memory instead of scanning the library per folder.
    pub fn all_folder_games(&self) -> Result<Vec<FolderGame>> {
        self.folder_games(None, false)
    }

    /// Every present game whose current system came from a folder: a folder
    /// name, a person's own folder name, or a source folder's default.
    pub fn games_with_folder_systems(&self) -> Result<Vec<FolderGame>> {
        Ok(self
            .folder_games(None, false)?
            .into_iter()
            .filter(|game| {
                game.current.as_ref().is_some_and(|(_, source)| {
                    matches!(
                        source.as_str(),
                        "folder_alias"
                            | super::CUSTOM_FOLDER_ALIAS_SOURCE
                            | super::SOURCE_PLATFORM_ASSIGNMENT_SOURCE
                            | CONFIRMED_FOLDER_SOURCE
                            | FOLDER_NAME_AUTO_SOURCE
                    )
                })
            })
            .collect())
    }

    fn folder_games(&self, prefix: Option<&[u8]>, with_missing: bool) -> Result<Vec<FolderGame>> {
        let sql = format!(
            "SELECT a.id, a.absolute_path_cached, s.path, a.archive_kind, p.platform, p.source, \
             s.removed_from_config_at IS NULL, \
             {LISTED_UNDER} \
             FROM archives a JOIN source_folders s ON s.id = a.source_folder_id \
             LEFT JOIN platform_assignments p ON p.archive_id = a.id AND p.is_current = 1 \
             WHERE (?2 OR a.last_verified_missing_at IS NULL) \
             AND a.archive_kind <> 'installed_game' \
             AND (?1 IS NULL OR substr(a.absolute_path_cached, 1, length(?1)) = ?1) \
             ORDER BY a.id"
        );
        let mut statement = self
            .connection
            .prepare(&sql)
            .map_err(|error| db_error("failed to prepare folder game lookup", error))?;
        let rows = statement
            .query_map(params![prefix, with_missing], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    path_column(row, 1)?,
                    path_column(row, 2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, bool>(6)?,
                    row.get::<_, Option<String>>(7)?,
                ))
            })
            .map_err(|error| db_error("failed to look up games in a folder", error))?;
        let mut games = Vec::new();
        for row in rows {
            let (archive_id, path, root, kind, platform, source, source_configured, listed) =
                row.map_err(|error| db_error("failed to read a game in a folder", error))?;
            games.push(FolderGame {
                archive_id,
                path,
                source_root: root,
                source_configured,
                direct: kind == "direct_game_image",
                in_catalogue: platform
                    .as_deref()
                    .is_some_and(|current| listed_under(listed.as_deref(), current)),
                current: platform.zip(source),
            });
        }
        Ok(games)
    }

    /// Runs `work` as ONE write transaction, however many writes it makes.
    ///
    /// A bulk change made one game at a time commits (and syncs the journal)
    /// once per game: thousands of tiny lock-and-sync cycles that take far
    /// longer than the work and keep other screens from reading the library
    /// ("database is locked"). Inside a transaction a game's own write is a
    /// nested savepoint, so it still succeeds or fails alone. Callers keep a
    /// batch to [`WRITE_BATCH`] games and pause between batches.
    ///
    /// Inside a transaction already, `work` simply runs in it.
    pub fn write_batch<T>(&mut self, work: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        if !self.connection.is_autocommit() {
            return work(self);
        }
        self.connection
            .execute_batch("BEGIN IMMEDIATE")
            .map_err(|error| db_error("failed to start a write batch", error))?;
        match work(self) {
            Ok(value) => {
                if let Err(error) = self.connection.execute_batch("COMMIT") {
                    let _ = self.connection.execute_batch("ROLLBACK");
                    return Err(db_error("failed to commit a write batch", error));
                }
                Ok(value)
            }
            Err(error) => {
                let _ = self.connection.execute_batch("ROLLBACK");
                Err(error)
            }
        }
    }

    /// A short fingerprint of the games that are present (not marked
    /// missing): their number, the newest row and the latest change. It
    /// differs when a game goes and another comes, or one is renamed or moved,
    /// though their number stays the same. One cheap query.
    pub fn present_archives_fingerprint(&self) -> Result<String> {
        self.connection
            .query_row(
                "SELECT COUNT(*), COALESCE(MAX(id), 0), COALESCE(MAX(updated_at), '') \
                 FROM archives WHERE last_verified_missing_at IS NULL",
                [],
                |row| {
                    Ok(format!(
                        "{}.{}.{}",
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?
                    ))
                },
            )
            .map_err(|error| db_error("failed to fingerprint the games", error))
    }

    /// How many distinct games taking back the folder-name systems would
    /// change now: the listed games still on exactly the system the look gave
    /// them, plus every game whose system is a folder confirmed from its name.
    /// A game is counted once, however many runs set it.
    pub fn count_folder_name_changes(&self, items: &[(i64, String)]) -> Result<usize> {
        // A game planned twice counts once.
        let mut items = items.to_vec();
        items.sort();
        items.dedup();
        let mut statement = self
            .connection
            .prepare(
                "SELECT 1 FROM platform_assignments WHERE archive_id = ?1 AND is_current = 1 \
                 AND platform = ?2 AND source = 'folder_alias'",
            )
            .map_err(|error| db_error("failed to prepare the Undo count", error))?;
        let mut looked = 0;
        for (archive_id, platform) in &items {
            if statement
                .exists(params![archive_id, platform])
                .map_err(|error| db_error("failed to count the Undo", error))?
            {
                looked += 1;
            }
        }
        let confirmed: i64 = self
            .connection
            .query_row(
                "SELECT COUNT(DISTINCT archive_id) FROM platform_assignments \
                 WHERE is_current = 1 AND source = ?1",
                params![FOLDER_NAME_AUTO_SOURCE],
                |row| row.get(0),
            )
            .map_err(|error| db_error("failed to count the Undo", error))?;
        Ok(looked + usize::try_from(confirmed).unwrap_or(0))
    }

    /// [`folder_name_may_set`], and no catalogue of its system lists the game.
    fn folder_name_is_free_to_set(
        &self,
        archive_id: i64,
        previous: &Option<(String, String)>,
        platform: &str,
    ) -> Result<bool> {
        Ok(folder_name_may_set(previous, platform)
            && match previous {
                Some((current, _)) if current != platform => {
                    !self.is_in_a_catalogue(archive_id, current)?
                }
                _ => true,
            })
    }

    /// What [`Self::set_from_folder_names`] would change for these games, read
    /// only, so the record can hold it before the library is written.
    pub fn plan_from_folder_names(&self, names: &[(i64, String)]) -> Result<Vec<FolderNameChange>> {
        let mut planned = Vec::new();
        for (archive_id, platform) in names {
            let previous = self.current_platform_assignment(*archive_id)?;
            if self.folder_name_is_free_to_set(*archive_id, &previous, platform)? {
                planned.push((*archive_id, platform.clone(), previous));
            }
        }
        Ok(planned)
    }

    /// Gives each game the system its folder name names, when it has none or
    /// only a guess from its path. Reads no game file. Returns what each game
    /// had before, so [`Self::restore_before_folder_names`] can put it back.
    pub fn set_from_folder_names(
        &mut self,
        names: &[(i64, String)],
    ) -> Result<Vec<FolderNameChange>> {
        self.write_batch(|db| {
            let mut done = Vec::new();
            for (archive_id, platform) in names {
                let previous = db.current_platform_assignment(*archive_id)?;
                let open = db.folder_name_is_free_to_set(*archive_id, &previous, platform)?;
                if !open {
                    continue;
                }
                db.connection
                    .execute(
                        "UPDATE platform_assignments SET is_current = 0 \
                         WHERE archive_id = ?1 AND is_current = 1",
                        params![archive_id],
                    )
                    .map_err(|error| db_error("failed to retire a system guess", error))?;
                db.connection
                    .execute(
                        "INSERT INTO platform_assignments \
                         (archive_id, platform, source, is_current, assigned_at) \
                         VALUES (?1, ?2, 'folder_alias', 1, ?3)",
                        params![archive_id, platform, super::now_utc_string()],
                    )
                    .map_err(|error| db_error("failed to record a folder-name system", error))?;
                done.push((*archive_id, platform.clone(), previous));
            }
            Ok(done)
        })
    }

    /// Takes back [`Self::set_from_folder_names`]: a game still on exactly the
    /// system that call gave it goes back to what it had; any other game
    /// (chosen, identified or changed since) is left alone. Returns how many
    /// went back.
    pub fn restore_before_folder_names(&mut self, items: &[FolderNameChange]) -> Result<usize> {
        self.write_batch(|db| {
            let mut restored = 0;
            // Last to first: a game changed twice (none → Apple II, then
            // Apple II → Apple IIGS) ends at the very first state, and a game
            // planned twice after a crash goes back once.
            for (archive_id, platform, previous) in items.iter().rev() {
                let current = db.current_platform_assignment(*archive_id)?;
                if current.as_ref() != Some(&(platform.clone(), "folder_alias".to_string())) {
                    continue;
                }
                db.connection
                    .execute(
                        "UPDATE platform_assignments SET is_current = 0 \
                         WHERE archive_id = ?1 AND is_current = 1",
                        params![archive_id],
                    )
                    .map_err(|error| db_error("failed to take back a folder-name system", error))?;
                if let Some((old_platform, old_source)) = previous {
                    db.connection
                        .execute(
                            "INSERT INTO platform_assignments \
                             (archive_id, platform, source, is_current, assigned_at) \
                             VALUES (?1, ?2, ?3, 1, ?4)",
                            params![
                                archive_id,
                                old_platform,
                                old_source,
                                super::now_utc_string()
                            ],
                        )
                        .map_err(|error| db_error("failed to restore a system guess", error))?;
                }
                restored += 1;
            }
            Ok(restored)
        })
    }

    /// Records `platform` as confirmed for this game's folder, unless the
    /// person chose a system for the game itself or stronger evidence says
    /// otherwise. Never replaces a stronger row.
    pub fn confirm_folder_platform(
        &mut self,
        archive_id: i64,
        platform: &str,
        by_name: bool,
    ) -> Result<ConfirmOutcome> {
        let current = self.current_platform_assignment(archive_id)?;
        if let Some((current_platform, source)) = &current {
            if source == MANUAL_PLATFORM_SOURCE {
                return Ok(ConfirmOutcome::OwnChoice);
            }
            // The system of an exact catalogue match stays, though the system
            // itself was saved from a folder.
            if current_platform != platform
                && self.is_in_a_catalogue(archive_id, current_platform)?
            {
                return Ok(ConfirmOutcome::Conflict {
                    platform: current_platform.clone(),
                    source: super::VERIFIED_DAT_PLATFORM_SOURCE.to_string(),
                });
            }
            // Another folder's confirmation is replaced: only the nearest
            // confirmed folder is applied to a game.
            // A confirmation from a folder's name only replaces what a name or
            // a guess gave: never a system a person set (their own folder
            // name, a source's system, a confirmed folder, a choice) nor
            // evidence about the game itself.
            if by_name && !name_may_replace(source) {
                return Ok(if current_platform == platform {
                    ConfirmOutcome::Already
                } else {
                    ConfirmOutcome::Conflict {
                        platform: current_platform.clone(),
                        source: source.clone(),
                    }
                });
            }
            // The person's confirmation is never weakened to one by name; a
            // name's is made the person's when they confirm the folder.
            let same_kind =
                source == CONFIRMED_FOLDER_SOURCE || (by_name && source == FOLDER_NAME_AUTO_SOURCE);
            if same_kind && current_platform == platform {
                return Ok(ConfirmOutcome::Already);
            }
            if own_content_beats_folder(source) {
                return Ok(if current_platform == platform {
                    ConfirmOutcome::Already
                } else {
                    ConfirmOutcome::Conflict {
                        platform: current_platform.clone(),
                        source: source.clone(),
                    }
                });
            }
        }
        let source = if by_name {
            FOLDER_NAME_AUTO_SOURCE
        } else {
            CONFIRMED_FOLDER_SOURCE
        };
        self.replace_current_platform(archive_id, platform, source)?;
        Ok(ConfirmOutcome::Confirmed)
    }

    /// Whether a catalogue of `current`, the game's system, lists exactly this
    /// file.
    fn is_in_a_catalogue(&self, archive_id: i64, current: &str) -> Result<bool> {
        self.connection
            .query_row(
                &format!("SELECT {LISTED_UNDER} FROM archives a WHERE a.id = ?1"),
                params![archive_id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()
            .map(|listed| listed_under(listed.flatten().as_deref(), current))
            .map_err(|error| db_error("failed to look up a game's catalogue match", error))
    }

    /// Takes a folder confirmation back for one game: what it was before
    /// becomes current again, and no confirmed row is left in its history to
    /// come back later. A system the person chose for the game stays.
    /// Returns whether the game's current system changed.
    pub fn unconfirm_folder_platform(&mut self, archive_id: i64) -> Result<bool> {
        let current = self.current_platform_assignment(archive_id)?;
        let was_confirmed = current
            .as_ref()
            .is_some_and(|(_, source)| is_folder_confirmation(source));
        let tx = self
            .connection
            .savepoint()
            .map_err(|error| db_error("failed to start unconfirm transaction", error))?;
        // The confirmed rows go first: only one row of a game is current.
        tx.execute(
            "DELETE FROM platform_assignments WHERE archive_id = ?1 AND source IN (?2, ?3)",
            params![archive_id, CONFIRMED_FOLDER_SOURCE, FOLDER_NAME_AUTO_SOURCE],
        )
        .map_err(|error| db_error("failed to remove a folder confirmation", error))?;
        if was_confirmed {
            let earlier: Option<i64> = tx
                .query_row(
                    "SELECT id FROM platform_assignments WHERE archive_id = ?1 \
                     AND source NOT IN (?2, ?3, ?4) ORDER BY id DESC LIMIT 1",
                    params![
                        archive_id,
                        MANUAL_PLATFORM_SOURCE,
                        CONFIRMED_FOLDER_SOURCE,
                        FOLDER_NAME_AUTO_SOURCE
                    ],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|error| db_error("failed to find the earlier system", error))?;
            if let Some(id) = earlier {
                tx.execute(
                    "UPDATE platform_assignments SET is_current = 1 WHERE id = ?1",
                    params![id],
                )
                .map_err(|error| db_error("failed to restore the earlier system", error))?;
            }
        }
        tx.commit()
            .map_err(|error| db_error("failed to commit unconfirm", error))?;
        Ok(was_confirmed)
    }
}

/// Whether a confirmation from a folder's name (not the person's) may replace
/// a game's current system: only a folder-name or path guess, or an earlier
/// confirmation by name.
pub(crate) fn name_may_replace(source: &str) -> bool {
    source == "folder_alias"
        || source == "heuristic-path-detector"
        || source == crate::unsystemed_folders::GUESS_SOURCE
        || source == FOLDER_NAME_AUTO_SOURCE
}

/// The one rule for a game that already has a system when its folder is
/// confirmed (the preview and the confirmation both use it): a system read
/// from the game's own content (a file inside an archive, a header, a
/// catalogue match, RomM) or chosen by the person for that game stays.
/// A guess from the path or the folder's name, a source default, or another
/// folder's confirmation does not: the confirmed folder replaces it.
pub(crate) fn own_content_beats_folder(source: &str) -> bool {
    !is_folder_confirmation(source)
        && (source == ARCHIVE_MEMBER_PLATFORM_SOURCE
            || provenance_priority(source) >= provenance_priority(CONFIRMED_FOLDER_SOURCE))
}

/// The most games written in one transaction by a bulk change.
pub const WRITE_BATCH: usize = 200;
/// How long a bulk change lets other readers in between batches.
pub const BATCH_PAUSE: std::time::Duration = std::time::Duration::from_millis(3);

/// A path stored as bytes, or as text by older versions.
fn path_column(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<PathBuf> {
    match row.get_ref(index)? {
        rusqlite::types::ValueRef::Text(bytes) | rusqlite::types::ValueRef::Blob(bytes) => {
            Ok(PathBuf::from(std::ffi::OsString::from_vec(bytes.to_vec())))
        }
        other => Err(rusqlite::Error::InvalidColumnType(
            index,
            "path".into(),
            other.data_type(),
        )),
    }
}

/// Endings that hold games of any system (containers and plain disc or disk
/// images): they say nothing about which system a file belongs to.
const ANY_SYSTEM_ENDINGS: &[&str] = &[
    "zip", "7z", "rar", "iso", "bin", "cue", "img", "chd", "rom", "dsk", "po", "do", "2mg", "woz",
    "nib",
];

/// Whether a system other than `platform` claims `extension` (strongly, or
/// weakly when the ending is not one every system uses): a `.nes` or a `.d64`
/// clearly belongs to another system. The Apple IIGS shares its disk endings
/// with the Apple II, so those do not count against it.
fn another_system_owns_the_ending(platform: &str, extension: &str) -> bool {
    crate::platform::PLATFORMS.iter().any(|other| {
        other.id != platform
            && !(platform == "Apple IIGS" && other.id == "Apple II")
            && (other.strong_extensions.contains(&extension)
                || (!ANY_SYSTEM_ENDINGS.contains(&extension)
                    && other.weak_extensions.contains(&extension)))
    })
}

/// Whether a file stored as it is uses a format the system's registry entry
/// lists; games inside archives and systems the registry does not know are
/// never second-guessed. The same rule as a source folder's default.
pub(crate) fn format_fits(direct: bool, path: &Path, platform: &str) -> bool {
    if !direct {
        return true;
    }
    let Some(extension) = path.extension().and_then(|value| value.to_str()) else {
        return false;
    };
    match crate::platform::platform_by_id(platform) {
        // A system known only by its folder (no file ending of its own) takes
        // whatever the folder holds: the folder is the only evidence there is.
        // Files that clearly belong to another system (a `.nes`, a `.d64`)
        // still do not: they stay out of this folder's system.
        Some(known) if known.strong_extensions.is_empty() && known.weak_extensions.is_empty() => {
            !another_system_owns_the_ending(platform, &extension.to_ascii_lowercase())
        }
        Some(known) => known.accepts_extension(&extension.to_ascii_lowercase()),
        None => true,
    }
}

/// No system, a path guess, or an earlier folder-name system the name now
/// corrects (the alias list moved a system, as Apple IIGS left Apple II).
/// Anything stronger stays.
///
/// A system EmuWiz knows by its folder name alone (no emulator route) never
/// replaces a system a game already has that is not one of those: a game is
/// never moved by a folder name from a system it can be played as to one it
/// cannot (owner, 31 Dec 2026). The one exception the owner allowed: an
/// extension or header GUESS (`registry_detector`, never a catalogue match,
/// a verified header or a person's choice) for a file whose ending belongs to
/// that system alone, which the caller checks
/// (`package_listing::has_listed_ending`): never `.bin`, `.md`, an archive or
/// any ending a playable system also uses. One Undo puts it back.
pub(crate) fn folder_name_may_set(previous: &Option<(String, String)>, platform: &str) -> bool {
    match previous {
        None => true,
        Some((current, source)) => {
            if crate::package_listing::is_name_only(platform)
                && !crate::package_listing::is_name_only(current)
            {
                return source == "registry_detector";
            }
            source == crate::unsystemed_folders::GUESS_SOURCE
                || (source == "folder_alias" && current != platform)
        }
    }
}
