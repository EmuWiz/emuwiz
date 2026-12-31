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
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use super::relocation::Row;
use crate::bounded_paths::PathGate;
use crate::catalogue_health::SourceRootBinding;
use crate::metadata_engine::ENGINE_DIRECTORY_NAME;
use crate::metadata_engine::store::MetadataStore;
use crate::storage_state::{StorageState, look_for_all};
use crate::{Database, Result};

/// So many paths are shown as examples of one group.
const EXAMPLES: usize = 5;

/// A file's size and date, as far as the record has them.
type SizeAndDate = (Option<u64>, Option<i64>);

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
    /// Present games have the same name and size, but another date, or several
    /// fit.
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
    /// Present games have the name, but none is known to have the size too: it
    /// may have been another version.
    pub other_size: usize,
    /// The title is not the file's name: someone or something set it.
    pub own_title: usize,
    /// An identity report, checksum, check result, save, cheat or other
    /// history names it, or details or a picture are kept for it.
    pub holds_something: usize,
    /// One of EmuWiz's own history files could not be read, so any record could
    /// be named in it: nothing is retired.
    pub not_readable: usize,
    /// The drive did not answer, or it was not shown that the file has gone.
    pub not_shown: usize,
    /// Records of folders taken out of the settings that cannot be judged now.
    /// Shown, never offered: an unplugged drive and an unmounted collection
    /// look exactly like deleted files.
    pub not_judged: Vec<NotJudged>,
}

/// Old records of one folder whose storage gave no clear answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotJudged {
    pub folder: PathBuf,
    pub state: StorageState,
    pub count: usize,
}

/// One line for each folder and each reason.
pub(super) fn not_judged(found: impl Iterator<Item = (PathBuf, StorageState)>) -> Vec<NotJudged> {
    let mut counts: BTreeMap<(PathBuf, &str), NotJudged> = BTreeMap::new();
    for (folder, state) in found {
        counts
            .entry((folder.clone(), state.label()))
            .or_insert(NotJudged {
                folder,
                state,
                count: 0,
            })
            .count += 1;
    }
    counts.into_values().collect()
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
/// Also gives the records kept for what they are: something is on them, or
/// they are the only trace of a game. `marked` are the records the library
/// itself holds something for.
pub(super) fn sort(
    db: &Database,
    gate: &PathGate,
    rows: &[Row],
    active: &HashSet<i64>,
    marked: &HashSet<i64>,
    candidates: Vec<Candidate>,
) -> Result<(EmptyRecords, HashSet<i64>)> {
    let mut out = EmptyRecords::default();
    let mut kept = HashSet::new();
    if candidates.is_empty() {
        return Ok((out, kept));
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
    let paths: HashSet<&Path> = candidates.iter().map(|c| c.path.as_path()).collect();
    // Corrections and pictures a person chose are kept by the game's path.
    let stored = db.path().parent().and_then(|data| {
        MetadataStore::new(&data.join(ENGINE_DIRECTORY_NAME))
            .paths_stored(paths.iter().copied())
            .ok()
    });
    let (Some(named), Some(stored)) = (named_in_history(db.path(), &paths), stored) else {
        out.not_readable = paths.len();
        return Ok((out, kept));
    };
    let stored: HashSet<PathBuf> = stored.into_iter().map(Path::to_path_buf).collect();
    let mut by_root: BTreeMap<(PathBuf, i64), Vec<Candidate>> = BTreeMap::new();
    for candidate in candidates {
        if marked.contains(&candidate.id)
            || named.contains(&candidate.path)
            || stored.contains(&candidate.path)
        {
            out.holds_something += 1;
            kept.insert(candidate.id);
        } else if !candidate.scan_title {
            out.own_title += 1;
            kept.insert(candidate.id);
        } else if let Some(here) = candidate
            .path
            .file_name()
            .and_then(|name| present.get(name))
        {
            let size = dates.get(&candidate.id).and_then(|was| was.0);
            if size.is_some() && here.iter().any(|now| now.0 == size) {
                by_root
                    .entry((candidate.root.clone(), candidate.source))
                    .or_default()
                    .push(candidate);
            } else {
                out.other_size += 1;
            }
        } else {
            out.only_trace += 1;
            kept.insert(candidate.id);
        }
    }
    for ((folder, source), candidates) in by_root {
        let recorded = db
            .catalogue_source_binding(source)?
            .and_then(|(json, _)| serde_json::from_str::<SourceRootBinding>(&json).ok());
        let root = folder.clone();
        let paths: Vec<PathBuf> = candidates.iter().map(|c| c.path.clone()).collect();
        let had_binding = recorded.is_some();
        let removed = candidates.iter().any(|c| c.removed);
        // Forget found every mount inside a folder of the settings present;
        // of a folder taken out nobody looked at them.
        let states = gate
            .ask_while_progressing(&folder, move |progress| {
                look_for_all(&root, recorded.as_ref(), !removed, &paths, &mut || {
                    progress.tick()
                })
                .states
            })
            .unwrap_or_default();
        let mut group = EmptyGroup {
            removed,
            drive_known: had_binding,
            folder,
            likely_elsewhere: 0,
            same_name: 0,
            examples: Vec::new(),
            ids: Vec::new(),
        };
        for (at, candidate) in candidates.into_iter().enumerate() {
            if !states.get(at).is_some_and(|state| state.confirmed_gone()) {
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
    Ok((out, kept))
}

/// Which of `records` (id and path) are still old records with nothing on them
/// that are not the only trace of a game: asked inside the transaction that
/// removes them, as [`sort`] asked before. Whether the file is still gone is
/// asked there too.
pub(crate) fn still_empty(
    connection: &rusqlite::Connection,
    database: &Path,
    records: &[(i64, &Path)],
) -> Result<HashSet<i64>> {
    let paths: HashSet<&Path> = records.iter().map(|(_, path)| *path).collect();
    let stored = database.parent().and_then(|data| {
        MetadataStore::new(&data.join(ENGINE_DIRECTORY_NAME))
            .paths_stored(paths.iter().copied())
            .ok()
    });
    let (Some(named), Some(stored)) = (named_in_history(database, &paths), stored) else {
        return Ok(HashSet::new());
    };
    let stored: HashSet<PathBuf> = stored.into_iter().map(Path::to_path_buf).collect();
    let marked = crate::database::forget_missing::marked_records(connection)?;
    let read = |error| crate::database::db_error("look at old records again", error);
    let mut statement = connection
        .prepare(
            "SELECT a.id, a.absolute_path_cached, a.size_bytes, a.display_name, \
             a.last_verified_missing_at IS NULL AND s.removed_from_config_at IS NULL \
             AND lower(s.source_role)='games' \
             FROM archives a JOIN source_folders s ON s.id=a.source_folder_id \
             WHERE a.archive_kind <> 'installed_game'",
        )
        .map_err(read)?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Vec<u8>>(1)?,
                row.get::<_, Option<i64>>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, bool>(4)?,
            ))
        })
        .map_err(read)?;
    let asked: HashMap<i64, &Path> = records.iter().copied().collect();
    let mut present: HashSet<(std::ffi::OsString, i64)> = HashSet::new();
    let mut old: Vec<(i64, std::ffi::OsString, i64)> = Vec::new();
    for row in rows {
        let (id, path, size, title, is_present) = row.map_err(read)?;
        let path =
            PathBuf::from(<std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(path));
        let (Some(name), Some(size)) = (path.file_name(), size) else {
            continue;
        };
        if is_present {
            present.insert((name.to_os_string(), size));
        } else if asked.get(&id) == Some(&path.as_path())
            && !marked.contains(&id)
            && !named.contains(&path)
            && !stored.contains(&path)
            && crate::database::forget_missing::title_from_scan(&title, &path)
        {
            old.push((id, name.to_os_string(), size));
        }
    }
    Ok(old
        .into_iter()
        .filter(|(_, name, size)| present.contains(&(name.clone(), *size)))
        .map(|(id, _, _)| id)
        .collect())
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
