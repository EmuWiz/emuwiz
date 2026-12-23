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
    /// Folders confirmed by themselves because their own name is the system's.
    #[serde(default)]
    pub folders: Vec<(PathBuf, String)>,
    /// Games those folder confirmations set.
    #[serde(default)]
    pub folder_games: usize,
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
    /// Folders confirmed by themselves once already. Each is done at most
    /// once, so a folder the person takes back is never confirmed again.
    #[serde(default)]
    auto_seen: Vec<PathBuf>,
    /// The table version the folder confirmations last ran for: when it is
    /// the current one, opening the app costs one small file read.
    #[serde(default)]
    confirmed_for_table: String,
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

/// What a game's folder names say about its system: the one answer Detect
/// Systems and Identify Games both use. It reads no file. A name is a hint,
/// never a verified identity.
///
/// [`system_from_folder_name`] knows nothing of a folder the person confirmed
/// or of a stronger source (their choice, a header, a catalogue match): every
/// caller must check those first, and never let a folder name win over them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FolderNameSays {
    /// The nearest folder named for a system gives it (exact alias only).
    System(String),
    /// The names do not settle it; `reason` is one plain sentence.
    Ask { reason: String },
}

/// Names that are a place, a format or a collection, not a system.
const NOT_A_SYSTEM: &[&str] = &[
    "roms",
    "rom",
    "games",
    "game",
    "hacks",
    "hack",
    "ipf",
    "downloads",
    "misc",
    "other",
    "new",
    "backup",
    "tosec",
    "no-intro",
    "nointro",
];

/// Folder name -> system, or ask with the reason. The single rule for the
/// folder-name tier: exact alias in the platform list, nearest folder wins,
/// never a file ending alone.
#[must_use]
pub fn system_from_folder_name(path: &Path, source_root: &Path) -> FolderNameSays {
    if let Some((platform, _)) =
        crate::detect_platform_from_folder_alias_with_match(path, source_root)
    {
        return FolderNameSays::System(platform.to_string());
    }
    let nearest = path
        .parent()
        .and_then(Path::file_name)
        .map(|name| name.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let reason = if NOT_A_SYSTEM.contains(&nearest.as_str()) || nearest.is_empty() {
        "This name does not say a system."
    } else {
        "No system in the list goes by this folder's name."
    };
    FolderNameSays::Ask {
        reason: reason.into(),
    }
}

/// The games with no system, or a guess from the path, and the system their
/// folder name gives. Read-only; reads no game file.
pub fn from_folder_names(
    database: &Database,
    rules: &[folders::Rule],
) -> crate::Result<Vec<(i64, String)>> {
    let mut found = Vec::new();
    for game in database.all_folder_games()? {
        // A folder the person confirmed is theirs, whatever its name says.
        if folders::nearest(rules, &game.path).is_some() {
            continue;
        }
        let FolderNameSays::System(platform) =
            system_from_folder_name(&game.path, &game.source_root)
        else {
            continue;
        };
        let open = match &game.current {
            None => true,
            Some((current, source)) => {
                source == crate::unsystemed_folders::GUESS_SOURCE
                    || (source == "folder_alias" && *current != platform)
            }
        };
        if open {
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
            ..Batch::default()
        };
    }
    save(&path, &record)?;
    Ok(Some(looked))
}

/// Systems whose discs share a format with another system (Xbox and Xbox 360
/// both use XDVDFS), where a confirmed folder would vouch for a disc's
/// identity. A folder name never does that on its own: these always ask.
const NEVER_BY_NAME: &[&str] = &["Xbox", "Xbox360"];

/// What confirming the folders whose own name is the system's did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AutoConfirmed {
    pub folders: usize,
    pub games: usize,
}

/// Confirms, once each, the folders whose own name is the system's name
/// (`.../amiga` for Amiga) and where every game agrees, so they are not asked
/// about. Confirming never changes a game that stronger evidence or the
/// person put on another system, nor a file the system does not use, so those
/// do not make a folder ask. A different system in a subfolder, a folder that
/// cannot be reached now, and the systems in `NEVER_BY_NAME` still ask. The
/// one Undo is [`undo`]; a folder taken back is never confirmed again.
pub fn confirm_named_folders(
    database: &mut Database,
    database_path: &Path,
    store: &Path,
) -> crate::Result<Option<AutoConfirmed>> {
    let path = record_path(database_path);
    let mut record = load(&path);
    if record.confirmed_for_table == table_version() {
        return Ok(None);
    }
    let candidates = folders::preview(database, store)?;
    let mut done: Vec<(PathBuf, String)> = Vec::new();
    let mut games = 0;
    for candidate in candidates {
        let named_by_itself = candidate
            .folder
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .and_then(|name| crate::platform::detect::platform_for_folder_name(&name))
            .is_some_and(|platform| platform.id == candidate.platform);
        if !named_by_itself
            || candidate.games == 0
            || candidate.mixed > 0
            || candidate.replaced > 0
            || NEVER_BY_NAME.contains(&candidate.platform.as_str())
            || candidate.already_confirmed
            || !candidate.reachable()
            || record.auto_seen.contains(&candidate.folder)
        {
            continue;
        }
        match folders::confirm_by_name(
            database,
            store,
            &[(candidate.folder.clone(), candidate.platform.clone())],
        ) {
            Ok(applied) if applied.inactive.is_empty() && !applied.cancelled => {
                games += applied.confirmed;
                record.auto_seen.push(candidate.folder.clone());
                done.push((candidate.folder, candidate.platform));
            }
            Ok(_) => {}
            Err(error) => log::warn!("a folder named for its system was not confirmed: {error}"),
        }
    }
    record.confirmed_for_table = table_version();
    if done.is_empty() {
        save(&path, &record)?;
        return Ok(None);
    }
    let result = AutoConfirmed {
        folders: done.len(),
        games,
    };
    record.last.folders = done;
    record.last.folder_games = games;
    save(&path, &record)?;
    Ok(Some(result))
}

/// How many games the last look and the last folder confirmations set, which
/// [`undo`] can still take back.
pub fn undoable(database_path: &Path) -> usize {
    let last = load(&record_path(database_path)).last;
    last.items.len() + last.folder_games
}

/// Takes the last look back, and the folders confirmed by themselves. A game
/// changed since (chosen, identified or confirmed) is left as it is. Returns
/// how many went back.
pub fn undo(database: &mut Database, database_path: &Path, store: &Path) -> crate::Result<usize> {
    let path = record_path(database_path);
    let mut record = load(&path);
    let mut restored = 0;
    if !record.last.folders.is_empty() {
        let names: Vec<PathBuf> = record
            .last
            .folders
            .iter()
            .map(|(folder, _)| folder.clone())
            .collect();
        restored += folders::undo(database, store, &names)?;
    }
    let items: Vec<crate::database::confirmed_folders::FolderNameChange> = record
        .last
        .items
        .iter()
        .map(|item| (item.archive_id, item.platform.clone(), item.before.clone()))
        .collect();
    restored += database.restore_before_folder_names(&items)?;
    record.last = Batch::default();
    save(&path, &record)?;
    Ok(restored)
}

#[cfg(test)]
#[path = "folder_redetect_tests.rs"]
mod tests;
