//! Old records that hold nothing, offered for retirement in one batch.
//!
//! What is certain is cleaned up without this. What is left are records whose
//! file has gone and whose game cannot be proven to be elsewhere: a person
//! would have to look at each. Those with nothing of their own on them are
//! offered here, by place and with counts, and only when asked for. They stay
//! as they are when anything at all is on the record, when it is the only
//! trace of a game, or when it is not shown now, by a listing that was read,
//! that the file has gone from a drive that is there.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};

use super::relocation::Row;
use crate::bounded_paths::PathGate;
use crate::catalogue_health::SourceRootBinding;
use crate::metadata_engine::ENGINE_DIRECTORY_NAME;
use crate::metadata_engine::store::MetadataStore;
use crate::{Database, Result};

/// So many paths are shown as examples of one group.
const EXAMPLES: usize = 5;

/// A file's size and date, as far as the record has them.
type SizeAndDate = (Option<u64>, Option<i64>);
/// The names in a folder, as [`alike`] gives them; `Err(false)` when it is not there, `Err(true)` when
/// nothing can be said.
type Names = std::result::Result<HashSet<String>, bool>;

/// One record a clean-up could retire once a person says so.
#[derive(Debug, Clone)]
pub(super) struct Candidate {
    pub(super) id: i64,
    pub(super) source: i64,
    pub(super) root: PathBuf,
    /// The folder was taken out of the settings.
    pub(super) removed: bool,
    pub(super) path: PathBuf,
    /// The title is the one a scan gives it.
    pub(super) scan_title: bool,
}

/// The empty records of one library folder, or of one taken out of the
/// settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmptyGroup {
    pub folder: PathBuf,
    /// Taken out of the settings.
    pub removed: bool,
    /// Which drive it was on was recorded, and it is there now. Without that
    /// a drive no longer connected cannot be told from files deleted, so the
    /// person has to say it.
    pub drive_known: bool,
    /// One present game has the same name, size and date.
    pub likely_elsewhere: usize,
    /// Present games have the same name only, or several fit.
    pub same_name: usize,
    pub examples: Vec<PathBuf>,
    pub(super) ids: Vec<i64>,
}

impl EmptyGroup {
    #[must_use]
    pub fn count(&self) -> usize {
        self.ids.len()
    }
}

/// What can be retired, and what stays and why.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EmptyRecords {
    pub groups: Vec<EmptyGroup>,
    /// No present game has the name: the record is the only trace of it.
    pub only_trace: usize,
    /// The title is not the file's name: someone or something set it.
    pub own_title: usize,
    /// An identity report, checksum, check result, save, cheat or other
    /// history names it, or details or a picture are kept for it.
    pub holds_something: usize,
    /// The drive did not answer, or it was not shown that the file has gone.
    pub not_shown: usize,
}

impl EmptyRecords {
    /// The records of the groups whose folders are `chosen`.
    #[must_use]
    pub fn count_in(&self, chosen: &BTreeSet<PathBuf>) -> usize {
        self.groups
            .iter()
            .filter(|group| chosen.contains(&group.folder))
            .map(EmptyGroup::count)
            .sum()
    }
}

/// Sorts `candidates` into what can be retired and what stays. Reads the
/// records, EmuWiz's own history files and folder listings; no game file.
pub(super) fn sort(
    db: &Database,
    gate: &PathGate,
    rows: &[Row],
    active: &HashSet<i64>,
    candidates: Vec<Candidate>,
) -> Result<EmptyRecords> {
    let mut out = EmptyRecords::default();
    if candidates.is_empty() {
        return Ok(out);
    }
    let mut present: HashMap<&OsStr, Vec<SizeAndDate>> = HashMap::new();
    let mut dates: HashMap<i64, SizeAndDate> = HashMap::new();
    for row in rows.iter().filter(|row| !row.installed) {
        if row.missing || !active.contains(&row.source_id) {
            dates.insert(row.id, (row.size, row.modified));
        } else if let Some(name) = row.path.file_name() {
            present
                .entry(name)
                .or_default()
                .push((row.size, row.modified));
        }
    }
    let marked = db.records_with_marks()?;
    let paths: HashSet<&Path> = candidates.iter().map(|c| c.path.as_path()).collect();
    // Corrections and pictures a person chose are kept by the game's path.
    let stored = db.path().parent().and_then(|data| {
        MetadataStore::new(&data.join(ENGINE_DIRECTORY_NAME))
            .paths_stored(paths.iter().copied())
            .ok()
    });
    let (Some(named), Some(stored)) = (named_in_history(db.path(), &paths), stored) else {
        out.holds_something = paths.len();
        return Ok(out);
    };
    let stored: HashSet<PathBuf> = stored.into_iter().map(Path::to_path_buf).collect();
    let mut by_root: BTreeMap<(PathBuf, i64), Vec<Candidate>> = BTreeMap::new();
    for candidate in candidates {
        if marked.contains(&candidate.id)
            || named.contains(&candidate.path)
            || stored.contains(&candidate.path)
        {
            out.holds_something += 1;
        } else if !candidate.scan_title {
            out.own_title += 1;
        } else if !candidate
            .path
            .file_name()
            .is_some_and(|name| present.contains_key(name))
        {
            out.only_trace += 1;
        } else {
            by_root
                .entry((candidate.root.clone(), candidate.source))
                .or_default()
                .push(candidate);
        }
    }
    for ((folder, source), candidates) in by_root {
        let recorded = db
            .catalogue_source_binding(source)?
            .and_then(|(json, _)| serde_json::from_str::<SourceRootBinding>(&json).ok());
        let root = folder.clone();
        let paths: Vec<PathBuf> = candidates.iter().map(|c| c.path.clone()).collect();
        let had_binding = recorded.is_some();
        let gone = gate
            .ask_while_progressing(&folder, move |progress| {
                let is_there = |recorded: &SourceRootBinding| {
                    SourceRootBinding::inspect(&root).is_some_and(|now| now.same_storage(recorded))
                };
                if recorded
                    .as_ref()
                    .is_some_and(|recorded| !is_there(recorded))
                {
                    return Vec::new();
                }
                gone_from(&root, &paths, &mut || progress.tick())
            })
            .unwrap_or_default();
        let mut group = EmptyGroup {
            removed: candidates.iter().any(|c| c.removed),
            drive_known: had_binding,
            folder,
            likely_elsewhere: 0,
            same_name: 0,
            examples: Vec::new(),
            ids: Vec::new(),
        };
        let gone: HashSet<usize> = gone.into_iter().collect();
        for (at, candidate) in candidates.into_iter().enumerate() {
            if !gone.contains(&at) {
                out.not_shown += 1;
                continue;
            }
            let was = dates.get(&candidate.id).copied().unwrap_or_default();
            let alike = candidate
                .path
                .file_name()
                .and_then(|name| present.get(name))
                .map_or(0, |here| {
                    here.iter()
                        .filter(|now| **now == was && was.0.is_some() && was.1.is_some())
                        .count()
                });
            if alike == 1 {
                group.likely_elsewhere += 1;
            } else {
                group.same_name += 1;
            }
            if group.examples.len() < EXAMPLES {
                group.examples.push(candidate.path);
            }
            group.ids.push(candidate.id);
        }
        group.ids.sort_unstable();
        if !group.ids.is_empty() {
            out.groups.push(group);
        }
    }
    Ok(out)
}

/// Which of `paths` (by position) are not there: the nearest folder above
/// that is there was listed, on the drive of `root`, and does not name the
/// rest. An empty `root` may be where a drive goes, and shows nothing.
#[cfg(unix)]
fn gone_from(root: &Path, paths: &[PathBuf], tick: &mut dyn FnMut()) -> Vec<usize> {
    use std::os::unix::fs::MetadataExt;
    let Ok(top) = fs::symlink_metadata(root) else {
        return Vec::new();
    };
    if !top.is_dir() || crate::bounded_paths::holds_nothing(root).unwrap_or(true) {
        return Vec::new();
    }
    let mut known: HashMap<PathBuf, Names> = HashMap::new();
    let mut out = Vec::new();
    for (at, path) in paths.iter().enumerate() {
        // A path that goes back up says nothing about this folder.
        if path
            .components()
            .any(|part| part == std::path::Component::ParentDir)
        {
            continue;
        }
        let mut child = path.as_path();
        while let Some(folder) = child.parent().filter(|folder| folder.starts_with(root)) {
            tick();
            if !known.contains_key(folder) {
                let names = match fs::symlink_metadata(folder) {
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(false),
                    Ok(meta) if meta.is_dir() && meta.dev() == top.dev() => {
                        names_in(folder, tick).ok_or(true)
                    }
                    _ => Err(true),
                };
                known.insert(folder.to_path_buf(), names);
            }
            match &known[folder] {
                Err(false) => child = folder,
                Ok(names)
                    if child
                        .file_name()
                        .is_some_and(|name| !names.contains(&alike(name))) =>
                {
                    out.push(at);
                    break;
                }
                _ => break,
            }
        }
    }
    out
}

#[cfg(not(unix))]
fn gone_from(_: &Path, _: &[PathBuf], _: &mut dyn FnMut()) -> Vec<usize> {
    Vec::new()
}

/// A name as drives compare it that take upper and lower case, or two ways of
/// writing an accent, for the same.
fn alike(name: &OsStr) -> String {
    use unicode_normalization::UnicodeNormalization;
    name.to_string_lossy()
        .nfc()
        .collect::<String>()
        .to_lowercase()
}

/// All the names in `folder`, or `None` when it was not read to the end.
fn names_in(folder: &Path, tick: &mut dyn FnMut()) -> Option<HashSet<String>> {
    fs::read_dir(folder)
        .ok()?
        .map(|entry| {
            tick();
            Some(alike(&entry.ok()?.file_name()))
        })
        .collect()
}

/// Folders beside the library that name files without keeping anything for
/// them: what was downloaded or worked out again, programs, and the journals
/// of moves, whose Undo needs no library record. `metadata-engine` names its
/// games by a digest and is asked itself.
const NOTHING_KEPT_IN: [&str; 16] = [
    "audit-cache",
    "cache",
    "cheat-sources",
    "dat-folders",
    "dolphin-cheat-catalogue",
    "emulators",
    "flatpak",
    "gui-v2-thumbnails-v1",
    "homebrew",
    "identity",
    "known-discoveries",
    "managed-dats",
    "metadata-engine",
    "no_intro_pack",
    "platform-artwork",
    "release-feed-cache",
];

/// The paths any of EmuWiz's own files beside the library names, or `None`
/// when one cannot be read: then any record could be named there. All but
/// [`NOTHING_KEPT_IN`] are read, so a history added later counts by itself.
fn named_in_history(database: &Path, paths: &HashSet<&Path>) -> Option<HashSet<PathBuf>> {
    fn look(value: &serde_json::Value, paths: &HashSet<&Path>, out: &mut HashSet<PathBuf>) {
        match value {
            serde_json::Value::String(text) if paths.contains(Path::new(text)) => {
                out.insert(PathBuf::from(text));
            }
            serde_json::Value::Array(items) => items.iter().for_each(|v| look(v, paths, out)),
            serde_json::Value::Object(fields) => fields.iter().for_each(|(name, v)| {
                if paths.contains(Path::new(name)) {
                    out.insert(PathBuf::from(name));
                }
                look(v, paths, out);
            }),
            _ => {}
        }
    }
    let mut out = HashSet::new();
    let data = database.parent()?;
    let library = database.file_name()?.to_str()?;
    let mut folders = vec![data.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let top = folder == data;
        for entry in fs::read_dir(&folder).ok()? {
            let entry = entry.ok()?;
            let (path, kind) = (entry.path(), entry.file_type().ok()?);
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if kind.is_dir() {
                let nothing_kept = NOTHING_KEPT_IN.contains(&name.as_ref())
                    || name.starts_with("rename-transactions");
                if !(top && nothing_kept) {
                    folders.push(path);
                }
                continue;
            }
            // The library's own receipts, and the index a search writes anew.
            if !kind.is_file() || (top && (name.starts_with(library) || name == "index.json")) {
                continue;
            }
            if name.ends_with(".json") {
                let value = serde_json::from_slice(&fs::read(&path).ok()?).ok()?;
                look(&value, paths, &mut out);
            } else if name.ends_with(".jsonl") {
                for line in fs::read_to_string(&path).ok()?.lines() {
                    if !line.trim().is_empty() {
                        look(&serde_json::from_str(line).ok()?, paths, &mut out);
                    }
                }
            }
        }
    }
    Some(out)
}

#[cfg(test)]
#[path = "empty_records_tests.rs"]
mod tests;
