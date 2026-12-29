//! The look at start for games that arrived while EmuWiz was closed.
//!
//! Only folders are asked, not the games in them: a folder's change time
//! moves when a file in it is added, removed or renamed. Each folder's time
//! at the last completed look is remembered beside the library, so what did
//! not change since is not listed again, however often the watch is remade.
//! A folder never looked at counts as changed, unless the last complete
//! search of its game folder is newer than it.

use super::{Arrived, size_and_time};
use crate::bounded_paths::{PathGate, Progress};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// The remembered folder times, beside the library.
const FILE: &str = "watched-folders-v1.json";
/// So many folders are asked in one look through the path gate, so other
/// looks at the same drive get their turn.
const AT_ONCE: usize = 64;
/// The remembered time of a folder that is there but was not looked at to the
/// end. It must be written down: below a folder that did not change, only
/// remembered folders are asked.
const LOOK_AGAIN: i64 = i64::MIN;

/// Where the look at start remembers what it saw.
#[derive(Clone, Debug)]
pub struct WatchMemory {
    database: PathBuf,
}

impl WatchMemory {
    #[must_use]
    pub fn beside(database: &Path) -> Self {
        Self {
            database: database.to_path_buf(),
        }
    }

    fn file(&self) -> PathBuf {
        self.database.with_file_name(FILE)
    }

    /// What was remembered; nothing when there is none or it cannot be read
    /// (then the last complete search still says what is old).
    fn load(&self) -> Record {
        std::fs::read(self.file())
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// When the last complete search of `source` began, in nanoseconds.
    fn last_search(&self, source: &Path) -> Option<i64> {
        crate::Database::open_read_only(&self.database)
            .and_then(|database| database.last_complete_search(source))
            .ok()
            .flatten()
            .and_then(|seconds| seconds.checked_mul(1_000_000_000))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    /// Each folder's change time when it was last looked at.
    folders: BTreeMap<PathBuf, i64>,
    /// Files that were not whole then, with their size and change time: one
    /// that is finished in place does not change its folder.
    unfinished: BTreeMap<PathBuf, (u64, i64)>,
}

/// One look at start: what to list, and what to remember once it is listed.
#[derive(Debug)]
pub(super) struct StartLook {
    /// Changed folders, and games directly in a changed game folder.
    pub paths: Vec<PathBuf>,
    /// Folders in the same systems where nothing changed.
    pub skip: Vec<PathBuf>,
    pub not_before: Instant,
    times: BTreeMap<PathBuf, i64>,
    gone: Vec<PathBuf>,
    looked: BTreeSet<PathBuf>,
}

/// One game folder with its system folders and the games directly in it.
#[derive(Debug, Default)]
pub(super) struct Source {
    pub path: PathBuf,
    pub systems: Vec<PathBuf>,
    pub files: Vec<PathBuf>,
}

enum Said {
    Same(u64),
    Changed {
        time: i64,
        device: u64,
        below: Vec<PathBuf>,
        looked_before: bool,
    },
    Gone,
    /// Not a folder, on another drive, or it cannot be read.
    Nothing,
}

fn change_time(metadata: &std::fs::Metadata) -> i64 {
    metadata
        .ctime()
        .saturating_mul(1_000_000_000)
        .saturating_add(metadata.ctime_nsec())
}

/// `on`: the drive it must be on; `None` for a system folder, which may be a
/// link.
fn ask(
    folder: &Path,
    on: Option<u64>,
    before: Option<i64>,
    searched: Option<i64>,
    progress: &Progress,
) -> Said {
    progress.tick();
    let metadata = if on.is_some() {
        std::fs::symlink_metadata(folder)
    } else {
        std::fs::metadata(folder)
    };
    let metadata = match metadata {
        Ok(metadata) if metadata.is_dir() => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Said::Gone,
        _ => return Said::Nothing,
    };
    if on.is_some_and(|on| on != metadata.dev()) {
        return Said::Nothing;
    }
    let time = change_time(&metadata);
    if before == Some(time) {
        return Said::Same(metadata.dev());
    }
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Said::Nothing;
    };
    let mut below = Vec::new();
    for entry in entries {
        progress.tick();
        let Ok(entry) = entry else {
            return Said::Nothing;
        };
        // A link further down is not followed by a search either.
        if entry.file_type().is_ok_and(|kind| kind.is_dir())
            && !entry.file_name().to_string_lossy().starts_with('.')
        {
            below.push(entry.path());
        }
    }
    Said::Changed {
        time,
        device: metadata.dev(),
        below,
        looked_before: searched.is_some_and(|searched| time < searched),
    }
}

/// Finds the folders that changed since they were last looked at.
pub(super) fn find(
    sources: Vec<Source>,
    memory: Option<&WatchMemory>,
    gate: &PathGate,
    stop: &AtomicBool,
) -> StartLook {
    let record = memory.map(WatchMemory::load).unwrap_or_default();
    let mut known_below: BTreeMap<&Path, Vec<&PathBuf>> = BTreeMap::new();
    for folder in record.folders.keys() {
        if let Some(parent) = folder.parent() {
            known_below.entry(parent).or_default().push(folder);
        }
    }
    let mut look = StartLook {
        paths: Vec::new(),
        skip: Vec::new(),
        not_before: Instant::now(),
        times: BTreeMap::new(),
        gone: Vec::new(),
        looked: BTreeSet::new(),
    };
    for source in sources {
        let searched = memory.and_then(|memory| memory.last_search(&source.path));
        let recorded = record.folders.contains_key(&source.path);
        // Folders below each system folder that are there now.
        let mut in_system: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
        let mut changed: BTreeSet<PathBuf> = BTreeSet::new();
        let mut next: VecDeque<(PathBuf, Option<u64>)> = std::iter::once(&source.path)
            .chain(&source.systems)
            .map(|folder| (folder.clone(), None))
            .collect();
        let systems: BTreeSet<&PathBuf> = source.systems.iter().collect();
        while !next.is_empty() && !stop.load(Ordering::Relaxed) {
            let batch: Vec<_> = next
                .drain(..next.len().min(AT_ONCE))
                .map(|(folder, on)| {
                    let before = record.folders.get(&folder).copied();
                    // A folder that is new in one looked at before may have
                    // been moved here with everything in it.
                    let looked = before.is_some_and(|before| before != LOOK_AGAIN);
                    let searched = searched.filter(|_| looked || !recorded);
                    (folder, on, before, searched)
                })
                .collect();
            let answered = gate.ask_while_progressing(&source.path, move |progress| {
                batch
                    .into_iter()
                    .map(|(folder, on, before, searched)| {
                        let said = ask(&folder, on, before, searched, progress);
                        (folder, said)
                    })
                    .collect::<Vec<_>>()
            });
            // The drive does not answer: what is left is found next time.
            let Some(answered) = answered else {
                break;
            };
            for (folder, said) in answered {
                let (device, below) = match said {
                    Said::Nothing => continue,
                    Said::Gone => {
                        look.times.remove(&folder);
                        // A system folder that is not there may be a drive
                        // that is away: it stays remembered.
                        if folder.parent() != Some(source.path.as_path()) {
                            look.gone.push(folder);
                        }
                        continue;
                    }
                    Said::Same(device) => (
                        device,
                        known_below
                            .get(folder.as_path())
                            .into_iter()
                            .flatten()
                            .map(|folder| (*folder).clone())
                            .collect(),
                    ),
                    Said::Changed {
                        time,
                        device,
                        below,
                        looked_before,
                    } => {
                        look.times.insert(folder.clone(), time);
                        // Until each has answered for itself.
                        for below in &below {
                            if !record.folders.contains_key(below) {
                                look.times.insert(below.clone(), LOOK_AGAIN);
                            }
                        }
                        if !looked_before {
                            changed.insert(folder.clone());
                        }
                        (device, below)
                    }
                };
                if folder == source.path {
                    continue;
                }
                if systems.contains(&folder) {
                    in_system.insert(folder, below.clone());
                }
                next.extend(below.into_iter().map(|folder| (folder, Some(device))));
            }
        }
        // A file that was not whole and is another one now.
        let unfinished: Vec<_> = record
            .unfinished
            .iter()
            .filter(|(file, _)| file.starts_with(&source.path))
            .map(|(file, was)| (file.clone(), *was))
            .collect();
        if !unfinished.is_empty() {
            let grown = gate.ask(&source.path, move || {
                unfinished
                    .into_iter()
                    .filter(|(file, was)| size_and_time(file).is_some_and(|now| now != *was))
                    .map(|(file, _)| file)
                    .collect::<Vec<_>>()
            });
            for file in grown.into_iter().flatten() {
                if file.parent() == Some(source.path.as_path()) {
                    look.paths.push(file);
                } else if let Some(folder) = file.parent() {
                    changed.insert(folder.to_path_buf());
                }
            }
        }
        if changed.remove(&source.path) {
            look.looked.insert(source.path.clone());
            look.paths.extend(source.files);
        }
        for (system, below) in in_system {
            if changed.iter().any(|folder| folder.starts_with(&system)) {
                look.skip.extend(
                    below
                        .into_iter()
                        .filter(|below| !changed.iter().any(|folder| folder.starts_with(below))),
                );
            }
        }
        look.looked.extend(changed.iter().cloned());
        look.paths.extend(changed);
    }
    look.paths.sort();
    look.paths.dedup();
    look
}

impl StartLook {
    /// Remembers what was looked at, now that `arrived` came of it. What was
    /// still changing or was refused is left out, so it is looked at again.
    pub(super) fn remember(&self, memory: &WatchMemory, arrived: &Arrived) {
        let old = memory.load();
        let mut record = old.clone();
        for gone in &self.gone {
            record.folders.retain(|folder, _| !folder.starts_with(gone));
        }
        for (folder, time) in &self.times {
            let changing = arrived
                .fresh
                .iter()
                .any(|path| path.parent() == Some(folder.as_path()) || folder.starts_with(path));
            let refused = arrived
                .refused
                .iter()
                .any(|(source, _)| folder.starts_with(source));
            let time = if changing || refused {
                LOOK_AGAIN
            } else {
                *time
            };
            if folder.to_str().is_some() {
                record.folders.insert(folder.clone(), time);
            }
        }
        // A name that is not text cannot be written down: the folder it is in
        // is listed each time instead.
        for folder in self.times.keys().filter(|folder| folder.to_str().is_none()) {
            if let Some(above) = folder.ancestors().find(|above| above.to_str().is_some()) {
                record.folders.insert(above.to_path_buf(), LOOK_AGAIN);
            }
        }
        record.unfinished.retain(|file, _| {
            !file
                .parent()
                .is_some_and(|folder| self.looked.contains(folder))
        });
        for file in &arrived.unfinished {
            if file.to_str().is_some()
                && let Some(now) = size_and_time(file)
            {
                record.unfinished.insert(file.clone(), now);
            }
        }
        if record == old {
            return;
        }
        let saved = serde_json::to_vec(&record)
            .map_err(std::io::Error::other)
            .and_then(|bytes| crate::homebrew_library::write_atomic(&memory.file(), &bytes));
        if let Err(error) = saved {
            log::warn!("the folders looked at could not be remembered: {error}");
        }
    }

    /// The listing could not run: tried again after a minute.
    pub(super) fn later(mut self) -> Self {
        self.not_before = Instant::now() + Duration::from_secs(60);
        self
    }
}

#[cfg(test)]
#[path = "start_look_tests.rs"]
mod tests;
