//! Installed games as Library entries.
//!
//! A game that an emulator already has installed (RPCS3 first) is one
//! `archives` row of kind [`INSTALLED_GAME_ARCHIVE_KIND`], whose location is
//! the installation folder. It belongs to a `source_folders` row of role
//! [`INSTALLED_GAMES_SOURCE_ROLE`] that is never part of the configuration,
//! so the scanner is never given it and no scan can judge its rows present
//! or missing: only the installer's own inventory says what is installed.
//!
//! Protection is structural. [`Database::load_archives`], the loader every
//! file-management planner reads, never returns these rows; the Library
//! asks for them explicitly with [`Database::load_library_archives`].
//! [`PersistedArchive::is_installed_game`] is the second line of defence for
//! code handed a row by id or from a Library selection.
//!
//! What makes an installed game the same game across rescans and restarts is
//! its stored identity (installer, platform, stable ID), never the folder
//! path. "Remove from EmuWiz" is a remembered hidden mark keyed by that
//! identity; nothing in the installation is touched by anything here.

use std::collections::BTreeSet;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use rusqlite::{OptionalExtension, params};

use super::{
    ARCHIVE_SELECT, ArchiveFsError, Database, PersistedArchive, Result, db_error, now_utc_string,
    persisted_archive_from_row, reserve_new_archive_id,
};
use crate::launch::installed_game::{
    InstalledFolderReport, InstalledGameIdentity, InstalledGameRecord, InstallerKind,
};

/// The stored `archive_kind` of an installed game's Library row.
pub const INSTALLED_GAME_ARCHIVE_KIND: &str = "installed_game";

/// The installed games that are shown: installed, or not checkable just now,
/// and not hidden by the player.
const SHOWN_INSTALLED_GAMES: &str = "FROM installed_games g \
     WHERE g.last_check <> 'not_installed' \
       AND NOT EXISTS (SELECT 1 FROM installed_game_hidden h \
         WHERE h.installer = g.installer AND h.platform = g.platform \
           AND h.stable_id = g.stable_id)";
/// The stored `source_role` of an installer's game folder.
pub const INSTALLED_GAMES_SOURCE_ROLE: &str = "installed_games";
/// The `platform_assignments.source` of an installed game's platform.
pub const INSTALLED_GAME_PLATFORM_SOURCE: &str = "installed_game";

impl PersistedArchive {
    /// These files belong to an emulator's installation; EmuWiz never plans
    /// a change to them.
    ///
    /// True for a row whose source kind is an installer's game folder. The
    /// kind is written only by [`Database::sync_installed_games`]; it is
    /// never worked out from a path.
    pub fn is_installed_game(&self) -> bool {
        self.archive_kind == INSTALLED_GAME_ARCHIVE_KIND
    }
}

/// What the installer's inventory last said about an installed game.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstalledCheck {
    /// The inventory was read and the game is installed.
    Installed,
    /// The inventory could not be read; the entry stays as it was.
    CouldNotBeChecked,
    /// The inventory was read and the game is not in it any more.
    NotInstalled,
}

impl InstalledCheck {
    fn stored(self) -> &'static str {
        match self {
            Self::Installed => "installed",
            Self::CouldNotBeChecked => "could_not_be_checked",
            Self::NotInstalled => "not_installed",
        }
    }

    fn from_stored(value: &str) -> Self {
        match value {
            "installed" => Self::Installed,
            "not_installed" => Self::NotInstalled,
            // Anything unknown is never read as proof either way.
            _ => Self::CouldNotBeChecked,
        }
    }
}

/// One installed game's Library row, with its stored identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledGameRow {
    pub archive_id: i64,
    pub identity: InstalledGameIdentity,
    pub install_folder: PathBuf,
    pub title: String,
    pub last_check: InstalledCheck,
    /// The player chose "Remove from EmuWiz" for this identity.
    pub hidden: bool,
}

/// What an installer's inventory says, for one game folder.
#[derive(Debug, Clone, Copy)]
pub enum InstalledInventory<'a> {
    /// The inventory was read: exactly these games are installed there.
    Read(&'a [InstalledGameRecord]),
    /// The inventory was read in part: these games are installed, and a
    /// game that is not among them is taken to be gone only when its stable
    /// ID is not in `not_judged`; with `not_judged` absent, never.
    Partial {
        installed: &'a [InstalledGameRecord],
        not_judged: Option<&'a [String]>,
    },
    /// The inventory could not be read (the profile or its disk is away).
    /// This says nothing about what is installed.
    CouldNotBeRead,
}

/// What one [`Database::sync_installed_games`] call changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct InstalledSyncOutcome {
    pub added: usize,
    pub refreshed: usize,
    pub no_longer_installed: usize,
    pub could_not_be_checked: usize,
}

fn path_bytes(path: &Path) -> &[u8] {
    path.as_os_str().as_bytes()
}

/// The query of [`Database::library_first_page_ids`]. Schema 33's index on
/// `archives(display_name COLLATE NOCASE, id)` lets it read only the first
/// rows in that order instead of every row.
fn first_page_sql() -> String {
    format!(
        "SELECT a.id FROM archives a \
         WHERE a.last_verified_missing_at IS NULL \
         AND ((a.archive_kind <> '{INSTALLED_GAME_ARCHIVE_KIND}' \
           AND a.source_folder_id IN (SELECT id FROM source_folders \
             WHERE removed_from_config_at IS NULL)) \
         OR EXISTS (SELECT 1 FROM installed_games g WHERE g.archive_id = a.id \
           AND g.last_check <> 'not_installed' \
           AND NOT EXISTS (SELECT 1 FROM installed_game_hidden h \
             WHERE h.installer = g.installer AND h.platform = g.platform \
               AND h.stable_id = g.stable_id))) \
         ORDER BY a.display_name COLLATE NOCASE, a.id LIMIT ?1"
    )
}

impl Database {
    /// Every Library row the file-management side may plan with, plus the
    /// installed games that are to be shown: installed, or not checkable
    /// just now, and not hidden by the player. Only the Library and code
    /// that works by row id call this; planners call
    /// [`Self::load_archives`], which never returns an installed game.
    pub fn load_library_archives(&self) -> Result<Vec<PersistedArchive>> {
        let mut statement = self
            .connection
            .prepare(&format!(
                "{ARCHIVE_SELECT} WHERE a.archive_kind <> '{INSTALLED_GAME_ARCHIVE_KIND}' \
                 OR EXISTS (SELECT 1 {SHOWN_INSTALLED_GAMES} AND g.archive_id = a.id) \
                 ORDER BY a.id"
            ))
            .map_err(|error| db_error("failed to prepare the Library rows", error))?;
        let rows = statement
            .query_map([], persisted_archive_from_row)
            .map_err(|error| db_error("failed to query the Library rows", error))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|error| db_error("failed to read the Library rows", error))
    }

    /// How many installed games [`Self::load_library_archives`] returns.
    pub fn shown_installed_games(&self) -> Result<usize> {
        self.connection
            .query_row(
                &format!("SELECT COUNT(*) {SHOWN_INSTALLED_GAMES}"),
                [],
                |row| row.get::<_, i64>(0),
            )
            .map(|games| usize::try_from(games).unwrap_or(0))
            .map_err(|error| db_error("failed to count the installed games", error))
    }

    /// The rows of `ids` that [`Self::load_library_archives`] would return,
    /// by the same rule, in id order. Ids it would not list are left out.
    pub fn load_library_archives_by_ids(&self, ids: &[i64]) -> Result<Vec<PersistedArchive>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let wanted = vec!["?"; ids.len()].join(",");
        let mut statement = self
            .connection
            .prepare(&format!(
                "{ARCHIVE_SELECT} WHERE a.id IN ({wanted}) AND (a.archive_kind <> '{INSTALLED_GAME_ARCHIVE_KIND}' \
                 OR EXISTS (SELECT 1 FROM installed_games g WHERE g.archive_id = a.id \
                   AND g.last_check <> 'not_installed' \
                   AND NOT EXISTS (SELECT 1 FROM installed_game_hidden h \
                     WHERE h.installer = g.installer AND h.platform = g.platform \
                       AND h.stable_id = g.stable_id))) \
                 ORDER BY a.id"
            ))
            .map_err(|error| db_error("failed to prepare the Library rows by id", error))?;
        let rows = statement
            .query_map(
                rusqlite::params_from_iter(ids.iter()),
                persisted_archive_from_row,
            )
            .map_err(|error| db_error("failed to query the Library rows by id", error))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|error| db_error("failed to read the Library rows by id", error))
    }

    /// The ids of the first `limit` rows the Library would list, in display
    /// name order (case folded for ASCII, then id): the same listing rule as
    /// [`Self::load_library_archives`], only rows of a source still in the
    /// settings (not removed) or an installed game, and no row marked missing. A start shows these first; the
    /// whole list decides the final order.
    pub fn library_first_page_ids(&self, limit: usize) -> Result<Vec<i64>> {
        let mut statement = self
            .connection
            .prepare(&first_page_sql())
            .map_err(|error| db_error("failed to prepare the first page", error))?;
        let rows = statement
            .query_map([limit as i64], |row| row.get(0))
            .map_err(|error| db_error("failed to query the first page", error))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|error| db_error("failed to read the first page", error))
    }

    /// How SQLite reads [`Self::library_first_page_ids`]: one line per step.
    #[cfg(test)]
    pub(crate) fn first_page_plan(&self) -> Vec<String> {
        let mut statement = self
            .connection
            .prepare(&format!("EXPLAIN QUERY PLAN {}", first_page_sql()))
            .unwrap();
        statement
            .query_map([400_i64], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    }

    /// A number that changes whenever a row the Library lists, its system,
    /// its source or its scan record changes (kept by the database's own
    /// triggers). `None` when this database does not keep one.
    pub fn library_change_counter(&self) -> Result<Option<i64>> {
        self.catalogue_health_epoch()
    }

    /// Changes whenever which installed games the Library lists could change:
    /// every installed game's check result and every hidden entry.
    pub fn installed_visibility_stamp(&self) -> Result<String> {
        let mut text = String::new();
        let mut read = |sql: &str| -> Result<()> {
            let mut statement = self
                .connection
                .prepare(sql)
                .map_err(|error| db_error("failed to prepare the installed stamp", error))?;
            let mut rows = statement
                .query([])
                .map_err(|error| db_error("failed to query the installed stamp", error))?;
            while let Some(row) = rows
                .next()
                .map_err(|error| db_error("failed to read the installed stamp", error))?
            {
                let line: String = row
                    .get(0)
                    .map_err(|error| db_error("failed to read the installed stamp", error))?;
                text.push_str(&line);
                text.push('\n');
            }
            text.push('|');
            Ok(())
        };
        read(
            "SELECT archive_id || ' ' || installer || ' ' || platform || ' ' || stable_id || ' ' || last_check \
             FROM installed_games ORDER BY archive_id, installer, platform, stable_id",
        )?;
        read(
            "SELECT installer || ' ' || platform || ' ' || stable_id FROM installed_game_hidden \
             ORDER BY installer, platform, stable_id",
        )?;
        use sha2::Digest;
        Ok(sha2::Sha256::digest(text.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect())
    }

    /// The ids of the sources that are installers' game folders. The Library
    /// counts them as current locations although they are not configured.
    pub fn installed_game_source_ids(&self) -> Result<Vec<i64>> {
        let mut statement = self
            .connection
            .prepare("SELECT id FROM source_folders WHERE source_role = ?1 ORDER BY id")
            .map_err(|error| db_error("failed to prepare installed game sources", error))?;
        let rows = statement
            .query_map([INSTALLED_GAMES_SOURCE_ROLE], |row| row.get(0))
            .map_err(|error| db_error("failed to query installed game sources", error))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|error| db_error("failed to read installed game sources", error))
    }

    /// Every installed game EmuWiz knows, hidden and no-longer-installed
    /// ones included, in row order.
    pub fn installed_game_rows(&self) -> Result<Vec<InstalledGameRow>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT g.archive_id, g.installer, g.platform, g.stable_id, g.last_check, \
                        a.absolute_path_cached, a.display_name, \
                        EXISTS (SELECT 1 FROM installed_game_hidden h \
                          WHERE h.installer = g.installer AND h.platform = g.platform \
                            AND h.stable_id = g.stable_id) \
                 FROM installed_games g, archives a WHERE a.id = g.archive_id \
                 ORDER BY g.archive_id",
            )
            .map_err(|error| db_error("failed to prepare installed games", error))?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, Vec<u8>>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, bool>(7)?,
                ))
            })
            .map_err(|error| db_error("failed to query installed games", error))?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|error| db_error("failed to read installed games", error))?;
        Ok(rows
            .into_iter()
            .filter_map(
                |(archive_id, installer, platform, stable_id, check, folder, title, hidden)| {
                    // A row written by a newer EmuWiz for an installer this
                    // one does not know is left alone, not shown.
                    let installer = InstallerKind::from_id(&installer)?;
                    Some(InstalledGameRow {
                        archive_id,
                        identity: InstalledGameIdentity {
                            installer,
                            platform,
                            stable_id,
                        },
                        install_folder: PathBuf::from(std::ffi::OsString::from_vec(folder)),
                        title,
                        last_check: InstalledCheck::from_stored(&check),
                        hidden,
                    })
                },
            )
            .collect())
    }

    /// Brings the Library's rows for one installer's game folder
    /// (`install_root`, for RPCS3 `<dev_hdd0>/game`) into line with what the
    /// installer's inventory says. Writes only EmuWiz's own database.
    ///
    /// A read inventory adds a row for each startable game it lists (keeping
    /// the row, and so its id, of a game already known by identity), and
    /// marks the folder's other games as no longer installed. Nothing is
    /// ever deleted, so a game installed again is the same entry. An
    /// inventory that could not be read changes only the "last check" of the
    /// rows: every entry and identity stays.
    pub fn sync_installed_games(
        &mut self,
        install_root: &Path,
        installer: InstallerKind,
        inventory: InstalledInventory<'_>,
    ) -> Result<InstalledSyncOutcome> {
        let now = now_utc_string();
        let mut outcome = InstalledSyncOutcome::default();
        let tx = self
            .connection
            .transaction()
            .map_err(|error| db_error("failed to start the installed games update", error))?;
        let source: Option<(i64, String)> = tx
            .query_row(
                "SELECT id, source_role FROM source_folders WHERE path = ?1",
                [path_bytes(install_root)],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|error| db_error("failed to look up the installed games folder", error))?;
        if let Some((_, role)) = &source
            && role != INSTALLED_GAMES_SOURCE_ROLE
        {
            // The folder is one of the player's own game folders: its rows
            // are the scanner's, and installed-game rows are never mixed in.
            return Err(ArchiveFsError::Database(format!(
                "{} is one of your game folders, so it is not also listed as an installation",
                install_root.display()
            )));
        }
        let (records, not_judged) = match inventory {
            InstalledInventory::CouldNotBeRead => {
                if let Some((source_id, _)) = source {
                    outcome.could_not_be_checked = tx
                        .execute(
                            "UPDATE installed_games SET last_check = ?2, last_check_at = ?3 \
                             WHERE last_check = 'installed' AND archive_id IN \
                               (SELECT id FROM archives WHERE source_folder_id = ?1)",
                            params![source_id, InstalledCheck::CouldNotBeChecked.stored(), now],
                        )
                        .map_err(|error| {
                            db_error("failed to record an unreadable inventory", error)
                        })?;
                }
                tx.commit().map_err(|error| {
                    db_error("failed to commit the installed games update", error)
                })?;
                return Ok(outcome);
            }
            InstalledInventory::Read(records) => (records, Some(&[] as &[String])),
            InstalledInventory::Partial {
                installed,
                not_judged,
            } => (installed, not_judged),
        };
        let source_id = match source {
            Some((id, _)) => id,
            None if records.is_empty() => {
                // Nothing installed and nothing known: nothing to record.
                return Ok(outcome);
            }
            None => {
                // Never part of the configuration, so no scan is given it.
                tx.execute(
                    "INSERT INTO source_folders (path, first_seen_at, last_seen_in_config_at, \
                       removed_from_config_at, source_role) VALUES (?1, ?2, ?2, ?2, ?3)",
                    params![path_bytes(install_root), now, INSTALLED_GAMES_SOURCE_ROLE],
                )
                .map_err(|error| db_error("failed to record the installed games folder", error))?;
                tx.last_insert_rowid()
            }
        };
        let mut listed = BTreeSet::new();
        for record in records {
            // Only something that can be played is a Library entry, and only
            // from the installer and the folder this call is about.
            let Ok(relative) = record.install_folder.strip_prefix(install_root) else {
                continue;
            };
            if record.startable.is_err()
                || record.identity.installer != installer
                || relative.as_os_str().is_empty()
            {
                continue;
            }
            let identity = &record.identity;
            let title = record
                .title
                .clone()
                .unwrap_or_else(|| identity.stable_id.clone());
            let file_name = record
                .install_folder
                .file_name()
                .unwrap_or(relative.as_os_str());
            let known: Option<i64> = tx
                .query_row(
                    "SELECT g.archive_id FROM installed_games g, archives a \
                     WHERE a.id = g.archive_id AND a.source_folder_id = ?1 \
                       AND g.installer = ?2 AND g.platform = ?3 AND g.stable_id = ?4",
                    params![
                        source_id,
                        installer.id(),
                        identity.platform,
                        identity.stable_id
                    ],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|error| db_error("failed to look up an installed game", error))?;
            let archive_id = match known {
                Some(archive_id) => {
                    // Only what changed is written: a Library load that finds
                    // every installed game as it was writes nothing at all, so
                    // a plain load stays a reader.
                    let renamed = tx
                        .execute(
                            "UPDATE archives SET relative_path = ?2, absolute_path_cached = ?3, \
                           file_name_cached = ?4, display_name = ?5, normalized_name = ?6, \
                           last_seen_at = ?7, updated_at = ?7 WHERE id = ?1 \
                           AND (relative_path IS NOT ?2 OR absolute_path_cached IS NOT ?3 \
                             OR file_name_cached IS NOT ?4 OR display_name IS NOT ?5 \
                             OR normalized_name IS NOT ?6)",
                            params![
                                archive_id,
                                path_bytes(relative),
                                path_bytes(&record.install_folder),
                                file_name.as_bytes(),
                                title,
                                title.to_lowercase(),
                                now
                            ],
                        )
                        .map_err(|error| db_error("failed to refresh an installed game", error))?;
                    let rechecked = tx
                        .execute(
                            "UPDATE installed_games SET last_check = ?2, last_check_at = ?3 \
                             WHERE archive_id = ?1 AND last_check IS NOT ?2",
                            params![archive_id, InstalledCheck::Installed.stored(), now],
                        )
                        .map_err(|error| db_error("failed to refresh an installed game", error))?;
                    if renamed + rechecked > 0 {
                        outcome.refreshed += 1;
                    }
                    archive_id
                }
                None => {
                    // Never an id a kept record of a removed game still names.
                    let archive_id = reserve_new_archive_id(&tx)?;
                    tx.execute(
                        "INSERT INTO archives (id, source_folder_id, relative_path, \
                           absolute_path_cached, file_name_cached, archive_kind, display_name, \
                           normalized_name, first_seen_at, last_seen_at, created_at, updated_at) \
                         VALUES (?9, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8, ?8, ?8)",
                        params![
                            source_id,
                            path_bytes(relative),
                            path_bytes(&record.install_folder),
                            file_name.as_bytes(),
                            INSTALLED_GAME_ARCHIVE_KIND,
                            title,
                            title.to_lowercase(),
                            now,
                            archive_id
                        ],
                    )
                    .map_err(|error| db_error("failed to add an installed game", error))?;
                    tx.execute(
                        "INSERT INTO installed_games (archive_id, installer, platform, \
                           stable_id, last_check, last_check_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        params![
                            archive_id,
                            installer.id(),
                            identity.platform,
                            identity.stable_id,
                            InstalledCheck::Installed.stored(),
                            now
                        ],
                    )
                    .map_err(|error| db_error("failed to record an installed game", error))?;
                    tx.execute(
                        "INSERT INTO platform_assignments (archive_id, platform, source, \
                           is_current, assigned_at) VALUES (?1, ?2, ?3, 1, ?4)",
                        params![
                            archive_id,
                            identity.platform,
                            INSTALLED_GAME_PLATFORM_SOURCE,
                            now
                        ],
                    )
                    .map_err(|error| db_error("failed to record an installed game", error))?;
                    outcome.added += 1;
                    archive_id
                }
            };
            listed.insert(archive_id);
        }
        // The inventory was read, and these are not in it any more.
        let known: Vec<(i64, String, String)> = {
            let mut statement = tx
                .prepare(
                    "SELECT g.archive_id, g.stable_id, g.last_check \
                     FROM installed_games g, archives a \
                     WHERE a.id = g.archive_id AND a.source_folder_id = ?1 \
                       AND g.last_check <> 'not_installed'",
                )
                .map_err(|error| db_error("failed to prepare known installed games", error))?;
            statement
                .query_map([source_id], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })
                .map_err(|error| db_error("failed to query known installed games", error))?
                .collect::<rusqlite::Result<_>>()
                .map_err(|error| db_error("failed to read known installed games", error))?
        };
        for (archive_id, stable_id, last_check) in known {
            if listed.contains(&archive_id) {
                continue;
            }
            // Gone only when the listing could judge it; otherwise the
            // entry stays, as "could not be checked".
            let judged = not_judged.is_some_and(|ids| !ids.contains(&stable_id));
            let check = if judged {
                outcome.no_longer_installed += 1;
                InstalledCheck::NotInstalled
            } else if last_check == InstalledCheck::Installed.stored() {
                outcome.could_not_be_checked += 1;
                InstalledCheck::CouldNotBeChecked
            } else {
                continue;
            };
            tx.execute(
                "UPDATE installed_games SET last_check = ?2, last_check_at = ?3 \
                 WHERE archive_id = ?1",
                params![archive_id, check.stored(), now],
            )
            .map_err(|error| db_error("failed to record an installed game's check", error))?;
        }
        tx.commit()
            .map_err(|error| db_error("failed to commit the installed games update", error))?;
        Ok(outcome)
    }

    /// The folders of every installer whose games the Library knows.
    pub fn installed_game_roots(&self) -> Result<Vec<PathBuf>> {
        let mut statement = self
            .connection
            .prepare("SELECT path FROM source_folders WHERE source_role = ?1 ORDER BY id")
            .map_err(|error| db_error("failed to prepare installed game folders", error))?;
        let rows = statement
            .query_map([INSTALLED_GAMES_SOURCE_ROLE], |row| {
                row.get::<_, Vec<u8>>(0)
            })
            .map_err(|error| db_error("failed to query installed game folders", error))?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|error| db_error("failed to read installed game folders", error))?;
        Ok(rows
            .into_iter()
            .map(|path| PathBuf::from(std::ffi::OsString::from_vec(path)))
            .collect())
    }

    /// One whole look at an installer's game folders, as
    /// [`Self::sync_installed_games`] for each. A folder the Library knows
    /// that this look did not reach (its profile or disk is away, or the
    /// installer is no longer found) is treated as unreadable: its entries
    /// stay, as "could not be checked".
    pub fn sync_installed_game_folders(
        &mut self,
        installer: InstallerKind,
        folders: &[InstalledFolderReport],
    ) -> Result<InstalledSyncOutcome> {
        let mut total = InstalledSyncOutcome::default();
        let mut add = |outcome: InstalledSyncOutcome| {
            total.added += outcome.added;
            total.refreshed += outcome.refreshed;
            total.no_longer_installed += outcome.no_longer_installed;
            total.could_not_be_checked += outcome.could_not_be_checked;
        };
        for folder in folders {
            let inventory = if !folder.listed {
                InstalledInventory::CouldNotBeRead
            } else if folder.complete && folder.not_judged.is_empty() {
                InstalledInventory::Read(&folder.records)
            } else {
                InstalledInventory::Partial {
                    installed: &folder.records,
                    not_judged: folder.complete.then_some(&folder.not_judged[..]),
                }
            };
            add(self.sync_installed_games(&folder.install_root, installer, inventory)?);
        }
        for root in self.installed_game_roots()? {
            if !folders.iter().any(|folder| folder.install_root == root) {
                add(self.sync_installed_games(
                    &root,
                    installer,
                    InstalledInventory::CouldNotBeRead,
                )?);
            }
        }
        Ok(total)
    }

    /// "Remove from EmuWiz" (`hidden` true) and "Show again" (`hidden`
    /// false) for one installed game, remembered by its identity. Only
    /// EmuWiz's own database is written: the game stays installed, and its
    /// row, id, favourites and history stay too.
    pub fn set_installed_game_hidden(
        &mut self,
        identity: &InstalledGameIdentity,
        hidden: bool,
    ) -> Result<()> {
        if hidden {
            self.connection
                .execute(
                    "INSERT OR IGNORE INTO installed_game_hidden \
                       (installer, platform, stable_id, hidden_at) VALUES (?1, ?2, ?3, ?4)",
                    params![
                        identity.installer.id(),
                        identity.platform,
                        identity.stable_id,
                        now_utc_string()
                    ],
                )
                .map_err(|error| db_error("failed to hide an installed game", error))?;
        } else {
            self.connection
                .execute(
                    "DELETE FROM installed_game_hidden \
                     WHERE installer = ?1 AND platform = ?2 AND stable_id = ?3",
                    params![
                        identity.installer.id(),
                        identity.platform,
                        identity.stable_id
                    ],
                )
                .map_err(|error| db_error("failed to show an installed game again", error))?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "installed_games_tests.rs"]
mod tests;
