//! One answer to "is this library record a current game" (owner, r11):
//! current, missing, unavailable or obsolete, shared by the library,
//! identification, renaming, duplicates, artwork and cleanup. Obsolete
//! records (an old location a rename or move replaced, or a record of a
//! folder removed from the settings whose file is gone) stay readable as
//! history but are never listed or counted as games.
//!
//! Built only from what [`crate::catalogue_supersession`] already decides;
//! nothing here writes, and the only reads are bounded looks at the paths
//! of records whose folder was removed from the settings.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::PersistedArchive;
use crate::catalogue_supersession::{self as supersession, Retirement};

/// Where a library record stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RecordStanding {
    /// A game of a folder in the settings (or an installed game).
    Current,
    /// A game of a folder in the settings whose file was found gone.
    Missing,
    /// The record's storage did not answer or is not connected, so whether
    /// its file is there is not known. `removed_folder`: its folder is no
    /// longer in the settings, so it is not a current game either way.
    Unavailable { removed_folder: bool },
    /// History, never a current game.
    Obsolete(Obsolete),
}

/// Why a record is history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Obsolete {
    /// A rename or move replaced it with a current record.
    Superseded,
    /// Its folder was removed from the settings and its file is gone.
    Retired(Retirement),
}

impl RecordStanding {
    /// Whether pages list and count it as a game (a missing game is listed,
    /// as missing).
    pub fn is_current_game(self) -> bool {
        matches!(
            self,
            Self::Current
                | Self::Missing
                | Self::Unavailable {
                    removed_folder: false
                }
        )
    }
}

/// What a bounded look at a path of a removed folder found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathLook {
    There,
    /// The storage answered and the path is not there.
    Gone,
    /// No answer in time, or its folder's storage is not there at all.
    NoAnswer,
}

/// The standing of every record in `archives`. `configured` holds the ids of
/// the folders in the settings; `renames` are EmuWiz's own applied renames;
/// `look` is asked only for records of removed folders that no current
/// record replaces.
pub fn record_standings(
    archives: &[PersistedArchive],
    renames: &[(PathBuf, PathBuf)],
    configured: &HashSet<i64>,
    look: impl Fn(&PersistedArchive) -> PathLook,
) -> HashMap<i64, RecordStanding> {
    let installed =
        |a: &PersistedArchive| a.archive_kind == crate::database::INSTALLED_GAME_ARCHIVE_KIND;
    // An installed game's own folder counts as removed from the settings; it
    // is judged by its own presence, never retired with its folder.
    let effective: HashSet<i64> = configured
        .iter()
        .copied()
        .chain(
            archives
                .iter()
                .filter(|a| installed(a))
                .map(|a| a.source_folder_id),
        )
        .collect();
    let superseded = supersession::hiding_supersessions(archives, renames, Some(&effective));
    let mut looked: HashMap<i64, PathLook> = HashMap::new();
    for archive in archives {
        if !effective.contains(&archive.source_folder_id) && !superseded.contains_key(&archive.id) {
            looked.insert(archive.id, look(archive));
        }
    }
    let gone: HashSet<&Path> = archives
        .iter()
        .filter(|a| looked.get(&a.id) == Some(&PathLook::Gone))
        .map(|a| a.absolute_path.as_path())
        .collect();
    let retired =
        supersession::retire_absent_old_location_rows(archives, &superseded, &effective, |path| {
            gone.contains(path)
        });
    archives
        .iter()
        .map(|archive| {
            let standing = if superseded.contains_key(&archive.id) {
                RecordStanding::Obsolete(Obsolete::Superseded)
            } else if let Some(why) = retired.get(&archive.id) {
                RecordStanding::Obsolete(Obsolete::Retired(*why))
            } else if !effective.contains(&archive.source_folder_id) {
                match looked.get(&archive.id) {
                    Some(PathLook::There) => RecordStanding::Current,
                    _ => RecordStanding::Unavailable {
                        removed_folder: true,
                    },
                }
            } else if archive.last_verified_missing_at.is_some() {
                RecordStanding::Missing
            } else {
                RecordStanding::Current
            };
            (archive.id, standing)
        })
        .collect()
}

/// [`record_standings`] for the library at `database_path`: its own rename
/// journals, its configured folders, and one bounded look per path of a
/// removed folder (a folder whose storage is not there at all is not looked
/// into file by file). For a worker thread, never the window's.
pub fn library_record_standings(
    db: &crate::Database,
    database_path: &Path,
    archives: &[PersistedArchive],
) -> crate::Result<HashMap<i64, RecordStanding>> {
    let renames = database_path
        .parent()
        .map(|dir| {
            supersession::applied_renames_from_journals(
                &dir.join(crate::dat::rename_apply::RENAME_TRANSACTIONS_DIRECTORY),
            )
        })
        .unwrap_or_default();
    let configured: HashSet<i64> = db
        .list_source_folders()?
        .into_iter()
        .map(|source| source.id)
        .collect();
    let gate = crate::bounded_paths::PathGate::new();
    // A removed folder's root, from its records: when it is not there (an
    // unplugged drive, an unmounted collection) or empty, none of its files
    // is looked at one by one.
    let roots: std::cell::RefCell<HashMap<PathBuf, bool>> = Default::default();
    let look = |archive: &PersistedArchive| {
        if let Some(root) = source_root(archive) {
            let known = roots.borrow().get(&root).copied();
            let present = known.unwrap_or_else(|| {
                let owned = root.clone();
                let present = gate.ask(&root, move || {
                    std::fs::read_dir(&owned).is_ok_and(|mut entries| entries.next().is_some())
                }) == Some(true);
                roots.borrow_mut().insert(root, present);
                present
            });
            if !present {
                return PathLook::NoAnswer;
            }
        }
        let owned = archive.absolute_path.clone();
        match gate.ask(&archive.absolute_path, move || {
            std::fs::symlink_metadata(&owned).map_err(|e| e.kind())
        }) {
            Some(Ok(_)) => PathLook::There,
            Some(Err(std::io::ErrorKind::NotFound)) => PathLook::Gone,
            _ => PathLook::NoAnswer,
        }
    };
    Ok(record_standings(archives, &renames, &configured, look))
}

/// The library's records that are current games ([`RecordStanding::is_current_game`]),
/// for pages that list or count games: one call instead of
/// [`crate::Database::load_archives`]. For a worker thread.
pub fn load_current_archives(
    db: &crate::Database,
    database_path: &Path,
) -> crate::Result<Vec<PersistedArchive>> {
    let archives = db.load_archives()?;
    let standings = library_record_standings(db, database_path, &archives)?;
    Ok(archives
        .into_iter()
        .filter(|a| standings.get(&a.id).is_none_or(|s| s.is_current_game()))
        .collect())
}

/// The folder a record was found in: its path without its relative path.
fn source_root(archive: &PersistedArchive) -> Option<PathBuf> {
    let mut root = archive.absolute_path.clone();
    for _ in archive.relative_path.components() {
        if !root.pop() {
            return None;
        }
    }
    Some(root)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: i64, folder: i64, root: &str, rel: &str, kind: &str) -> PersistedArchive {
        PersistedArchive {
            id,
            source_folder_id: folder,
            relative_path: rel.into(),
            absolute_path: Path::new(root).join(rel),
            archive_kind: kind.into(),
            display_name: rel.into(),
            normalized_name: rel.to_lowercase(),
            size_bytes: Some(10 + id as u64),
            modified_time_unix_seconds: Some(1),
            platform: Some("SNES".into()),
            platform_source: None,
            last_known_health: "Pending".into(),
            last_seen_at: "x".into(),
            last_verified_missing_at: None,
            identity_report: None,
        }
    }

    #[test]
    fn each_record_gets_one_standing_and_only_current_games_are_listed() {
        let mut missing = row(2, 1, "/games", "snes/Gone.sfc", "zip");
        missing.last_verified_missing_at = Some("2026-12-01T00:00:00Z".into());
        let rows = vec![
            row(1, 1, "/games", "snes/Here.sfc", "zip"),
            missing,
            // Folder 5 was removed from the settings.
            row(3, 5, "/old", "snes/Lost.sfc", "zip"),
            row(4, 5, "/old", "snes/Still.sfc", "zip"),
            // Folder 6 was removed and its drive is unplugged.
            row(5, 6, "/usb", "snes/Away.sfc", "zip"),
            // An installed game: its folder counts as removed.
            row(6, 7, "/installed", "Game/game.exe", "installed_game"),
        ];
        let configured = HashSet::from([1]);
        let standings = record_standings(&rows, &[], &configured, |archive| match archive.id {
            3 => PathLook::Gone,
            4 => PathLook::There,
            5 => PathLook::NoAnswer,
            other => panic!("record {other} must not be looked at"),
        });
        let of = |id| standings[&id];
        assert_eq!(of(1), RecordStanding::Current);
        assert_eq!(of(2), RecordStanding::Missing);
        assert_eq!(
            of(3),
            RecordStanding::Obsolete(Obsolete::Retired(Retirement::NotFoundAnywhere))
        );
        assert_eq!(of(4), RecordStanding::Current);
        // An unplugged drive is never "gone", and never a current game.
        assert_eq!(
            of(5),
            RecordStanding::Unavailable {
                removed_folder: true
            }
        );
        assert_eq!(of(6), RecordStanding::Current);
        let listed: Vec<i64> = rows
            .iter()
            .map(|r| r.id)
            .filter(|id| standings[id].is_current_game())
            .collect();
        assert_eq!(listed, vec![1, 2, 4, 6]);
    }

    #[test]
    fn a_record_a_rename_replaced_is_history() {
        let rows = vec![
            row(1, 5, "/old", "snes/Game.sfc", "zip"),
            row(2, 1, "/games", "snes/Game.sfc", "zip"),
        ];
        let mut rows = rows;
        rows[1].size_bytes = rows[0].size_bytes;
        let standings = record_standings(&rows, &[], &HashSet::from([1]), |_| PathLook::NoAnswer);
        assert_eq!(
            standings[&1],
            RecordStanding::Obsolete(Obsolete::Superseded)
        );
        assert_eq!(standings[&2], RecordStanding::Current);
    }
}
