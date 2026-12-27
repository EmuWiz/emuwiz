//! What RomM will do with its entry for a game EmuWiz renames or moves, and,
//! after a later import, what it did. Read only: EmuWiz never tells RomM
//! about a rename or move (owner 2026-12-03, option A). It relies on RomM's
//! own behaviour, read from RomM 5.3.1's source: at its next scan RomM marks
//! an entry whose file is gone as missing, and a new file whose CRC32, MD5
//! and SHA-1 all match exactly one missing entry *on the same platform*
//! takes that entry over, with its metadata, cover, collections, notes and
//! saves. Anything else gets a new entry, and the old one stays missing.
//!
//! [`predict`] says, from EmuWiz's last import of RomM's records, which of
//! these each moved game falls into; it is always a prediction. [`confirm`]
//! reads a later import and says what RomM actually did; only that is a
//! confirmed result.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::identity_source::cache::IdentityCache;
use crate::identity_source::model::{ExternalIdentityRecord, HashAlgorithm};

/// What RomM is expected to do with a game's entry at its next scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// RomM keeps the entry (matched by its hashes on the same platform).
    Continues,
    /// Another game moved in the same change has identical hashes on that
    /// platform: RomM cannot tell them apart and makes new entries.
    Ambiguous,
    /// RomM's entry lacks a hash it needs, or the game is several files:
    /// RomM cannot match it, so it makes a new entry.
    MissingHashes,
    /// The game moved to another platform's folder: RomM never carries an
    /// entry across platforms.
    CrossPlatform,
    /// The new place is not a folder RomM reads as a platform.
    OutsideRomm,
    /// The last import still lists another game at the new name: unless RomM
    /// has scanned since, it gives that entry the file, and this one is
    /// reported missing.
    NameTaken,
}

/// One game's predicted RomM outcome, kept with the change's History.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Prediction {
    pub old: PathBuf,
    pub new: PathBuf,
    /// RomM's id for the game's entry.
    pub rom_id: String,
    /// The RomM server whose records made the prediction. Only an import
    /// from the same server can confirm it; older records without it are
    /// never confirmed.
    #[serde(default)]
    pub server_id: Option<String>,
    pub outcome: Outcome,
    /// Why, in words for the person.
    pub why: String,
}

/// What a later import shows RomM did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Confirmation {
    /// The same entry now lists the new name.
    Kept,
    /// RomM lists the new name under another entry.
    NewEntry { rom_id: String },
    /// No import since the change (or RomM has not scanned since), so
    /// nothing is known yet.
    NotYet,
    /// The import after the change does not list the new name at all.
    NotListed,
    /// The last import is from another RomM server (or the prediction does
    /// not say which server made it), so it cannot confirm anything.
    OtherServer,
}

/// The day (UTC) RomM's list was read, as `2026-12-03`.
pub fn read_on(imported_at: i64) -> String {
    crate::database::format_unix_timestamp_utc(imported_at)
        .chars()
        .take(10)
        .collect()
}

fn hashes(record: &ExternalIdentityRecord) -> Option<(String, String, String)> {
    let get = |algorithm| {
        record
            .hashes
            .iter()
            .find(|hash| hash.algorithm == algorithm)
            .map(|hash| hash.value.to_ascii_lowercase())
    };
    Some((
        get(HashAlgorithm::Crc32)?,
        get(HashAlgorithm::Md5)?,
        get(HashAlgorithm::Sha1)?,
    ))
}

/// The provider path of EmuWiz path `path`, through the same prefix mapping
/// that turned `record`'s provider path into its EmuWiz path (the trailing
/// components the two share are the part below the mapping).
fn provider_path_for(record: &ExternalIdentityRecord, path: &Path) -> Option<PathBuf> {
    let local = record.archivefs_path.as_deref()?;
    let provider = Path::new(&record.provider_path);
    let mut local_parts: Vec<Component> = local.components().collect();
    let mut provider_parts: Vec<Component> = provider.components().collect();
    while let (Some(a), Some(b)) = (local_parts.last(), provider_parts.last()) {
        if a != b || matches!(a, Component::RootDir | Component::Prefix(_)) {
            break;
        }
        local_parts.pop();
        provider_parts.pop();
    }
    let local_prefix: PathBuf = local_parts.iter().collect();
    let provider_prefix: PathBuf = provider_parts.iter().collect();
    let rest = path.strip_prefix(&local_prefix).ok()?;
    Some(provider_prefix.join(rest))
}

fn parent(path: &Path) -> PathBuf {
    path.parent().map(Path::to_path_buf).unwrap_or_default()
}

fn platform_label(record: &ExternalIdentityRecord) -> String {
    record
        .provider_platform_name
        .clone()
        .or_else(|| record.provider_platform_id.clone())
        .unwrap_or_else(|| "another platform".into())
}

/// The new path of `path` when it, or a folder it is in, moved.
/// Platform ids RomM lists in each platform folder.
type FolderPlatforms = BTreeMap<PathBuf, BTreeSet<Option<String>>>;
/// A platform id and a file's (CRC32, MD5, SHA-1).
type HashKey = (Option<String>, (String, String, String));
/// Games RomM could match per [`HashKey`].
type HashCounts = BTreeMap<HashKey, usize>;

/// RomM reported this record's file missing at its last scan.
fn missing_in_romm(record: &ExternalIdentityRecord) -> bool {
    record
        .evidence
        .iter()
        .any(|e| e == super::normalise::MISSING_FROM_FS_EVIDENCE)
}
/// A moved game's record, old local path and new local path.
type MovedGame<'a> = (&'a ExternalIdentityRecord, PathBuf, PathBuf);

fn moved_to(path: &Path, moves: &BTreeMap<PathBuf, PathBuf>) -> Option<(PathBuf, PathBuf)> {
    let old = path.ancestors().find(|a| moves.contains_key(*a))?;
    let new = moves.get(old)?;
    let rest = path.strip_prefix(old).ok()?;
    // Joining nothing would add a slash after the file's name.
    let new = if rest.as_os_str().is_empty() {
        new.clone()
    } else {
        new.join(rest)
    };
    Some((old.to_path_buf(), new))
}

/// The predicted RomM outcome of each moved game RomM lists, from `cache`
/// (EmuWiz's last import of RomM's records). Games RomM does not list are
/// left out. Undo is the same call with the moves reversed.
pub fn predict(cache: &IdentityCache, moves: &BTreeMap<PathBuf, PathBuf>) -> Vec<Prediction> {
    if moves.is_empty() {
        return Vec::new();
    }
    let records = &cache.records;
    // Each RomM platform folder (RomM's fs_path) and the platforms in it.
    let mut folders: FolderPlatforms = BTreeMap::new();
    // Every file RomM lists, by provider path.
    let mut listed: BTreeMap<PathBuf, BTreeSet<&str>> = BTreeMap::new();
    let mut files_of_game: BTreeMap<&str, usize> = BTreeMap::new();
    for record in records {
        let path = PathBuf::from(&record.provider_path);
        folders
            .entry(parent(&path))
            .or_default()
            .insert(record.provider_platform_id.clone());
        listed
            .entry(path)
            .or_default()
            .insert(record.provider_game_id.as_str());
        // RomM makes one record per game; a game of several files carries
        // them in `related_files` (one record per file in older imports).
        let files = files_of_game
            .entry(record.provider_game_id.as_str())
            .or_default();
        *files = (*files + 1).max(record.related_files.len());
    }
    // Each moved game's records, once per game.
    let mut moved: BTreeMap<&str, MovedGame<'_>> = BTreeMap::new();
    for record in records {
        let Some(local) = record.archivefs_path.as_deref() else {
            continue;
        };
        if let Some((_, new)) = moved_to(local, moves) {
            moved.entry(record.provider_game_id.as_str()).or_insert((
                record,
                local.to_path_buf(),
                new,
            ));
        }
    }
    // Candidates RomM could match per platform and hashes, for ambiguity:
    // the moved games, plus entries RomM already reports missing with the
    // same hashes on the same platform (each game once).
    let mut candidates: BTreeMap<HashKey, BTreeSet<&str>> = BTreeMap::new();
    for (game, (record, _, _)) in &moved {
        if let Some(found) = hashes(record) {
            candidates
                .entry((record.provider_platform_id.clone(), found))
                .or_default()
                .insert(game);
        }
    }
    for record in records.iter().filter(|r| missing_in_romm(r)) {
        if let Some(found) = hashes(record)
            && let Some(games) = candidates.get_mut(&(record.provider_platform_id.clone(), found))
        {
            games.insert(record.provider_game_id.as_str());
        }
    }
    let moved_hashes: HashCounts = candidates
        .into_iter()
        .map(|(key, games)| (key, games.len()))
        .collect();
    let mut out = Vec::new();
    for (game, (record, old, new)) in &moved {
        let (outcome, why) = classify(
            record,
            new,
            &folders,
            &listed,
            files_of_game.get(game).copied().unwrap_or(1),
            &moved_hashes,
            cache.imported_at_unix_seconds,
        );
        out.push(Prediction {
            old: old.clone(),
            new: new.clone(),
            rom_id: (*game).to_string(),
            server_id: Some(cache.server_id.clone()),
            outcome,
            why,
        });
    }
    // An Undo (or second change) before RomM's records were imported again:
    // RomM still lists the game under the name it is going back to, so its
    // entry is untouched.
    for (old, new) in moves {
        if out.iter().any(|p| &p.old == old) {
            continue;
        }
        if let Some(record) = records
            .iter()
            .find(|r| r.archivefs_path.as_deref() == Some(new.as_path()))
        {
            out.push(Prediction {
                old: old.clone(),
                new: new.clone(),
                rom_id: record.provider_game_id.clone(),
                server_id: Some(cache.server_id.clone()),
                outcome: Outcome::Continues,
                why: "RomM's records still name this file as it will be again (RomM has not seen the earlier change), so its entry stays as it is".into(),
            });
        }
    }
    out
}

fn classify(
    record: &ExternalIdentityRecord,
    new: &Path,
    folders: &FolderPlatforms,
    listed: &BTreeMap<PathBuf, BTreeSet<&str>>,
    files: usize,
    moved_hashes: &HashCounts,
    imported_at: i64,
) -> (Outcome, String) {
    let old_provider = PathBuf::from(&record.provider_path);
    let old_folder = parent(&old_provider);
    let Some(new_provider) = provider_path_for(record, new) else {
        return (
            Outcome::OutsideRomm,
            "the new place is outside the folders RomM reads, so RomM will mark its entry missing"
                .into(),
        );
    };
    let new_folder = parent(&new_provider);
    if new_folder != old_folder {
        match folders.get(&new_folder) {
            Some(platforms) if !platforms.contains(&record.provider_platform_id) => {
                return (
                    Outcome::CrossPlatform,
                    format!(
                        "it moves to another RomM platform's folder ({}); RomM never carries an entry to another platform, so it makes a new one and the old one (with its notes, collections and saves) stays missing",
                        new_folder.display()
                    ),
                );
            }
            Some(_) => {}
            None if new_folder.starts_with(&old_folder) => {
                return (
                    Outcome::OutsideRomm,
                    "RomM reads only games directly in its platform folder, not in a folder inside it, so it treats this as another game".into(),
                );
            }
            None => {
                return (
                    Outcome::OutsideRomm,
                    format!(
                        "{} is not a RomM platform folder (none in the last import), so RomM will mark its entry missing",
                        new_folder.display()
                    ),
                );
            }
        }
    }
    if listed
        .get(&new_provider)
        .is_some_and(|games| games.iter().any(|g| *g != record.provider_game_id))
    {
        return (
            Outcome::NameTaken,
            format!(
                "EmuWiz's copy of RomM's list, read on {}, still has another game under this name, though that name was free on disk. If RomM has not scanned since, it will show this game under that other entry, and this game's own entry (with its notes and collections) will be missing. Scan in RomM, then import its records again to see what it really did",
                read_on(imported_at)
            ),
        );
    }
    if files > 1 {
        return (
            Outcome::MissingHashes,
            "a game of several files: RomM matches it by hashes of the whole game, which its imported records do not hold, so it may make a new entry".into(),
        );
    }
    let Some(found) = hashes(record) else {
        return (
            Outcome::MissingHashes,
            "RomM's entry does not have all three hashes (CRC32, MD5, SHA-1) it needs to recognise the file, so it makes a new entry".into(),
        );
    };
    if moved_hashes
        .get(&(record.provider_platform_id.clone(), found))
        .is_some_and(|count| *count > 1)
    {
        return (
            Outcome::Ambiguous,
            "another game moved in this change, or an entry RomM already reports missing, is identical on this platform; RomM cannot tell them apart, so it makes a new entry and does not keep this one".into(),
        );
    }
    (
        Outcome::Continues,
        format!(
            "RomM keeps its entry (metadata, cover, collections, notes, saves) at its next scan of {}",
            platform_label(record)
        ),
    )
}

/// What `cache`, imported after a change made at `changed_at` (Unix
/// seconds), shows RomM did with `prediction`'s game.
pub fn confirm(cache: &IdentityCache, prediction: &Prediction, changed_at: i64) -> Confirmation {
    if prediction.server_id.as_deref() != Some(cache.server_id.as_str()) {
        return Confirmation::OtherServer;
    }
    if cache.imported_at_unix_seconds <= changed_at {
        return Confirmation::NotYet;
    }
    // Only entries RomM finds on its filesystem at the new name count: an
    // entry it reports missing there (the original one, met while undoing a
    // rename) says nothing about what RomM did with the file.
    let at_new: Vec<&ExternalIdentityRecord> = cache
        .records
        .iter()
        .filter(|r| {
            r.archivefs_path.as_deref() == Some(prediction.new.as_path()) && !missing_in_romm(r)
        })
        .collect();
    if at_new
        .iter()
        .any(|r| r.provider_game_id == prediction.rom_id)
    {
        return Confirmation::Kept;
    }
    if let Some(other) = at_new.first() {
        return Confirmation::NewEntry {
            rom_id: other.provider_game_id.clone(),
        };
    }
    if cache.records.iter().any(|r| {
        r.archivefs_path.as_deref() == Some(prediction.old.as_path()) && !missing_in_romm(r)
    }) {
        // RomM still lists the old name as present: it has not scanned since.
        // (Once it reports the old file missing it has scanned, and nothing
        // at the new name means it did not take the game up there.)
        return Confirmation::NotYet;
    }
    Confirmation::NotListed
}

/// A preview line for one prediction, always marked as predicted.
pub fn prediction_line(prediction: &Prediction) -> String {
    let file = prediction
        .new
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    let head = match prediction.outcome {
        Outcome::Continues => "keeps its entry",
        Outcome::Ambiguous => "ambiguous match",
        Outcome::MissingHashes => "missing hashes",
        Outcome::CrossPlatform => "moves to another platform",
        Outcome::OutsideRomm => "outside RomM",
        Outcome::NameTaken => "another entry had this name",
    };
    format!("RomM (predicted) {file}: {head}; {}", prediction.why)
}

/// A History line for one prediction and what a later import confirmed.
pub fn confirmation_line(prediction: &Prediction, confirmation: &Confirmation) -> String {
    let file = prediction
        .new
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    match confirmation {
        Confirmation::Kept => {
            format!("RomM (confirmed by the last import) {file}: RomM kept its entry")
        }
        Confirmation::NewEntry { rom_id } => format!(
            "RomM (confirmed by the last import) {file}: RomM made a new entry ({rom_id}); the old one ({}) is missing in RomM",
            prediction.rom_id
        ),
        Confirmation::NotListed => {
            format!("RomM (confirmed by the last import) {file}: RomM does not list the new name")
        }
        Confirmation::NotYet => format!(
            "{} (not confirmed yet: import RomM's records after its next scan)",
            prediction_line(prediction)
        ),
        Confirmation::OtherServer => format!(
            "{} (not confirmed: the last import is from another RomM server)",
            prediction_line(prediction)
        ),
    }
}

#[cfg(test)]
#[path = "continuity_tests.rs"]
mod tests;
