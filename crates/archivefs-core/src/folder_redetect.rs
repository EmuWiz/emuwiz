//! Looking again at games that have no system, when the platform list's
//! folder names change.
//!
//! A game with no system (or only a guess from its path) is looked at again
//! from its folder NAME, once for each version of the platform list's folder
//! names, so a folder added to the list (`dragon-32-slash-64`) is recognised
//! without a rescan. It reads no game file and touches nothing the person
//! chose, identified by content or confirmed: only games with no system, or
//! with a guess from the path, can change. One Undo puts the whole batch back.
//!
//! The folder name is a hint for the system, never a verified game.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::confirmed_folders as folders;
use crate::database::Database;

const FILE_NAME: &str = "folder-name-systems.json";

/// What one look changed, kept so it can be undone.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Batch {
    pub items: Vec<Item>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub archive_id: i64,
    pub platform: String,
    /// The system and source the game had before, if any.
    pub before: Option<(String, String)>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Record {
    /// The folder-name table the last look used.
    table: String,
    last: Batch,
}

fn record_path(database_path: &Path) -> PathBuf {
    database_path.with_file_name(FILE_NAME)
}

/// A fingerprint of every platform's folder names: it changes exactly when
/// the list a folder is recognised from changes, with nothing to bump by hand.
pub fn table_version() -> String {
    // FNV-1a over each platform id and its folder aliases, in list order.
    let mut hash: u64 = 0xcbf29ce484222325;
    let mut feed = |text: &str| {
        for byte in text.bytes().chain(std::iter::once(0)) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
    };
    for platform in crate::platform::PLATFORMS {
        feed(platform.id);
        for alias in platform.folder_aliases {
            feed(alias);
        }
    }
    format!("{hash:016x}")
}

fn load(path: &Path) -> Record {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn save(path: &Path, record: &Record) -> crate::Result<()> {
    let text = serde_json::to_string(record)
        .map_err(|error| crate::ArchiveFsError::Database(error.to_string()))?;
    crate::atomic_write_text(path, &text)
}

/// What a look found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Looked {
    /// Games that now have the system their folder names.
    pub set: usize,
    /// Of those, how many only had a guess from their path before.
    pub replaced_guess: usize,
}

/// The games with no system, or a guess from the path, and the system their
/// folder name gives. Read-only; reads no game file.
pub fn from_folder_names(
    database: &Database,
    rules: &[folders::Rule],
) -> crate::Result<Vec<(i64, String)>> {
    let mut found = Vec::new();
    for game in database.all_folder_games()? {
        let open = match &game.current {
            None => true,
            Some((_, source)) => source == crate::unsystemed_folders::GUESS_SOURCE,
        };
        // A folder the person confirmed is theirs, whatever its name says.
        if !open || folders::nearest(rules, &game.path).is_some() {
            continue;
        }
        if let Some((platform, _)) =
            crate::detect_platform_from_folder_alias_with_match(&game.path, &game.source_root)
        {
            found.push((game.archive_id, platform.to_string()));
        }
    }
    Ok(found)
}

/// Looks again, but only when the folder-name table differs from the one the
/// last look used. `None` means nothing was due.
pub fn look_again_if_due(
    database: &mut Database,
    database_path: &Path,
    store: &Path,
) -> crate::Result<Option<Looked>> {
    let path = record_path(database_path);
    let mut record = load(&path);
    let version = table_version();
    if record.table == version {
        return Ok(None);
    }
    let rules = folders::load(store)?.rules;
    let names = from_folder_names(database, &rules)?;
    let done = database.set_from_folder_names(&names)?;
    let looked = Looked {
        set: done.len(),
        replaced_guess: done
            .iter()
            .filter(|(_, _, before)| before.is_some())
            .count(),
    };
    record.table = version;
    // One Undo: the newest look that changed something.
    if !done.is_empty() {
        record.last = Batch {
            items: done
                .into_iter()
                .map(|(archive_id, platform, before)| Item {
                    archive_id,
                    platform,
                    before,
                })
                .collect(),
        };
    }
    save(&path, &record)?;
    Ok(Some(looked))
}

/// How many games the last look set and can still be taken back.
pub fn undoable(database_path: &Path) -> usize {
    load(&record_path(database_path)).last.items.len()
}

/// Takes the last look back. A game changed since (chosen, identified or
/// confirmed) is left as it is. Returns how many went back.
pub fn undo(database: &mut Database, database_path: &Path) -> crate::Result<usize> {
    let path = record_path(database_path);
    let mut record = load(&path);
    let items: Vec<(i64, String, Option<(String, String)>)> = record
        .last
        .items
        .iter()
        .map(|item| (item.archive_id, item.platform.clone(), item.before.clone()))
        .collect();
    let restored = database.restore_before_folder_names(&items)?;
    record.last = Batch::default();
    save(&path, &record)?;
    Ok(restored)
}

#[cfg(test)]
#[path = "folder_redetect_tests.rs"]
mod tests;
