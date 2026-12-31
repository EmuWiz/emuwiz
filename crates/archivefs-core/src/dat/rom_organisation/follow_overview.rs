//! Which systems have artwork or lists still waiting, and why.
//!
//! For showing and for one question: would a rename of these files meet
//! what still waits? Systems come from each rename's own journal, never from
//! the folders noted in its mark: a mark names the folders of every rename
//! that was caught up together with it. Reads marks and journals only, never
//! a game's drive; for a worker all the same.

use super::follow_waiting::{Waiting, note_of};
use crate::dat::rename_apply::journal::{display_read::DisplayRead, journal_path, read_journal};
use crate::dat::rename_apply::model::{RenameTransaction, TransactionOperation};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

/// What waits in one system for one reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitingInSystem {
    /// The system's folder; `None`: the rename's journal could not be read.
    pub folder: Option<PathBuf>,
    /// The system as shown: its name, or its folder's where that is unknown.
    pub system: Option<String>,
    /// `None`: the rename was cut short before a reason was noted, or an
    /// older EmuWiz made the mark.
    pub why: Option<Waiting>,
    /// Games of that system in these renames, each once.
    pub games: usize,
    /// History ids of the renames.
    pub renames: BTreeSet<String>,
    /// When the newest of them was made; 0 when that is not known.
    pub newest_unix: u64,
}

/// Everything that waits, by system.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Overview {
    pub waiting: Vec<WaitingInSystem>,
}

impl Overview {
    /// Whether any of `files` (old and new names of a rename) is in a system
    /// that waits. A rename whose journal cannot be read is not caught up
    /// either, so it is in the way of nothing.
    #[must_use]
    pub fn meets<'a>(&self, files: impl IntoIterator<Item = &'a Path>) -> bool {
        let folders: BTreeSet<&Path> = self
            .waiting
            .iter()
            .filter_map(|one| one.folder.as_deref())
            .collect();
        !folders.is_empty()
            && files
                .into_iter()
                .any(|file| file.ancestors().any(|above| folders.contains(above)))
    }
}

/// What a journal says about its rename.
struct Facts {
    made_unix: u64,
    /// Games by system folder, by the names they had.
    games: BTreeMap<PathBuf, BTreeSet<PathBuf>>,
}

/// The folder of the system `file` is in, below (or at) `root`.
fn system_folder(file: &Path, root: &Path) -> PathBuf {
    let Ok(below) = file.strip_prefix(root) else {
        return file.parent().unwrap_or(file).to_path_buf();
    };
    let mut folders = vec![root.to_path_buf()];
    for part in below.parent().into_iter().flat_map(Path::components) {
        let next = folders[folders.len() - 1].join(part);
        folders.push(next);
    }
    let name = |folder: &PathBuf| {
        folder
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let nearest_first: Vec<String> = folders.iter().rev().map(name).collect();
    crate::platform::detect::nearest_platform_folder(&nearest_first)
        .and_then(|(_, named)| folders.iter().find(|folder| name(folder) == named))
        .or(folders.get(1))
        .unwrap_or(&folders[0])
        .clone()
}

/// The system as shown, from its folder's name.
fn shown(folder: &Path) -> String {
    let name = folder
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| folder.display().to_string());
    crate::platform::detect::nearest_platform_folder(std::slice::from_ref(&name))
        .map(|(platform, _)| crate::platform::display_name_for(platform.id).to_owned())
        .unwrap_or(name)
}

fn facts_in(transaction: &RenameTransaction) -> Facts {
    let root = Path::new(&transaction.source_scan_root);
    let mut games: BTreeMap<PathBuf, BTreeSet<PathBuf>> = BTreeMap::new();
    for entry in &transaction.entries {
        if entry.operation != TransactionOperation::RenameMove {
            continue;
        }
        for file in [&entry.source_path, &entry.destination_path] {
            games.entry(system_folder(file, root)).or_default();
        }
        // A game on its way through a free name was counted by its old one.
        if !entry.source_path.to_string_lossy().contains(" (swapping") {
            games
                .entry(system_folder(&entry.source_path, root))
                .or_default()
                .insert(entry.source_path.clone());
        }
    }
    Facts {
        made_unix: transaction.created_at_unix,
        games,
    }
}

/// A journal's facts, read once for as long as its file is unchanged. `None`
/// when it cannot be read now.
fn facts_of(journal: &Path) -> Option<Arc<Facts>> {
    type Kept = HashMap<PathBuf, (u64, SystemTime, Arc<Facts>)>;
    static KEPT: Mutex<Option<Kept>> = Mutex::new(None);
    let metadata = std::fs::metadata(journal).ok()?;
    let (size, changed) = (metadata.len(), metadata.modified().ok()?);
    let mut kept = KEPT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let kept = kept.get_or_insert_default();
    if let Some((s, c, facts)) = kept.get(journal)
        && (*s, *c) == (size, changed)
    {
        return Some(facts.clone());
    }
    let facts = Arc::new(facts_in(&read_journal(journal).ok()?));
    kept.insert(journal.to_path_buf(), (size, changed, facts.clone()));
    Some(facts)
}

/// What waits now, the system with the most games first.
#[must_use]
pub fn read(journal_dir: &Path) -> Overview {
    // Only what the journals recorded: a drive that is away says nothing
    // about which system a rename was of.
    let _records = DisplayRead::records_only();
    type Found = (BTreeSet<PathBuf>, BTreeSet<String>, u64);
    let mut found: BTreeMap<(Option<PathBuf>, Option<Waiting>), Found> = BTreeMap::new();
    for id in super::playlist_follow::pending_follow_ids(journal_dir) {
        let why = note_of(journal_dir, &id).map(|note| note.why);
        let facts = journal_path(journal_dir, &id).and_then(|path| facts_of(&path));
        let Some(facts) = facts.filter(|facts| !facts.games.is_empty()) else {
            found.entry((None, why)).or_default().1.insert(id);
            continue;
        };
        for (folder, games) in &facts.games {
            let at = found
                .entry((Some(folder.clone()), why.clone()))
                .or_default();
            at.0.extend(games.iter().cloned());
            at.1.insert(id.clone());
            at.2 = at.2.max(facts.made_unix);
        }
    }
    let mut waiting: Vec<WaitingInSystem> = found
        .into_iter()
        .map(
            |((folder, why), (games, renames, newest_unix))| WaitingInSystem {
                system: folder.as_deref().map(shown),
                folder,
                why,
                games: games.len(),
                renames,
                newest_unix,
            },
        )
        .collect();
    waiting.sort_by(|a, b| b.games.cmp(&a.games).then(a.system.cmp(&b.system)));
    Overview { waiting }
}

#[cfg(test)]
mod tests {
    use super::super::playlist_follow::mark_follow_pending;
    use super::*;

    fn rename(dir: &Path, id: &str, moves: &[(&str, &str)]) {
        let entries: Vec<serde_json::Value> = moves
            .iter()
            .map(|(old, new)| {
                serde_json::json!({
                    "source_path": format!("/games/{old}"),
                    "destination_path": format!("/games/{new}"),
                    "original_basename": "",
                    "proposed_basename": "",
                    "identity": {
                        "size_bytes": 1,
                        "modified_unix": 1,
                        "kind": "regular_file",
                    },
                })
            })
            .collect();
        let journal = serde_json::json!({
            "transaction_id": id,
            "plan_generation": 1,
            "created_at_unix": 5,
            "source_scan_root": "/games",
            "entries": entries,
        });
        std::fs::write(dir.join(format!("{id}.json")), journal.to_string()).unwrap();
        mark_follow_pending(dir, id);
    }

    /// One stuck Spectrum manual was noted in the mark of every rename caught
    /// up with it, and with the folders of them all: the systems still have
    /// to be told apart (owner, 2026-12-31).
    #[test]
    fn systems_come_from_each_rename_and_not_from_a_shared_note() {
        let dir = tempfile::tempdir().unwrap();
        rename(
            dir.path(),
            "1-1",
            &[
                ("zxs/A.tap", "zxs/B (swapping).tap"),
                ("zxs/B (swapping).tap", "zxs/B.tap"),
            ],
        );
        rename(dir.path(), "1-2", &[("zxs/B.tap", "zxs/A.tap")]);
        rename(dir.path(), "1-3", &[("snes/x/C.sfc", "snes/x/D.sfc")]);
        let stuck = Waiting::Artwork("/games/zxs/manuals/M (swapping).pdf".into());
        let all = BTreeMap::from([
            ("/games/zxs/A.tap".into(), "/games/zxs/B.tap".into()),
            ("/games/snes/x/C.sfc".into(), "/games/snes/x/D.sfc".into()),
        ]);
        for id in ["1-1", "1-2", "1-3"] {
            super::super::follow_waiting::note(dir.path(), id, &stuck, &all);
        }
        let found = read(dir.path());
        let seen: Vec<_> = found
            .waiting
            .iter()
            .map(|one| (one.folder.clone().unwrap(), one.games, one.renames.len()))
            .collect();
        assert_eq!(
            seen,
            [("/games/zxs".into(), 2, 2), ("/games/snes".into(), 1, 1)]
        );
        assert!(found.waiting.iter().all(|one| one.newest_unix == 5));
        assert!(found.meets([Path::new("/games/zxs/new/Z.tap")]));
        assert!(!found.meets([Path::new("/games/gb/Z.gb")]));
        assert!(!found.meets([Path::new("/games/Z.gb")]));
    }

    #[test]
    fn a_rename_that_cannot_be_read_is_listed_and_in_the_way_of_nothing() {
        let dir = tempfile::tempdir().unwrap();
        mark_follow_pending(dir.path(), "1-9");
        let found = read(dir.path());
        assert_eq!(found.waiting.len(), 1);
        assert_eq!(found.waiting[0].system, None);
        assert!(found.waiting[0].renames.contains("1-9"));
        assert!(!found.meets([Path::new("/games/gb/Z.gb")]));
    }

    #[test]
    fn a_rename_of_several_systems_waits_in_those_and_in_no_other() {
        let dir = tempfile::tempdir().unwrap();
        rename(
            dir.path(),
            "1-1",
            &[("zxs/A.tap", "zxs/B.tap"), ("gb/C.gb", "gb/D.gb")],
        );
        let found = read(dir.path());
        assert!(found.meets([Path::new("/games/zxs/Z.tap")]));
        assert!(found.meets([Path::new("/games/gb/Z.gb")]));
        assert!(!found.meets([Path::new("/games/snes/Z.sfc")]));
    }

    /// Settled with files left as they are by rule: not waiting, in the way
    /// of nothing.
    #[test]
    fn a_settled_rename_is_in_the_way_of_nothing() {
        let dir = tempfile::tempdir().unwrap();
        rename(dir.path(), "1-1", &[("zxs/A.tap", "zxs/B.tap")]);
        assert!(read(dir.path()).meets([Path::new("/games/zxs/Z.tap")]));
        let settled = super::super::follow_settled::file(dir.path(), "1-1", "settled");
        std::fs::write(settled, "{}").unwrap();
        assert_eq!(read(dir.path()), Overview::default());
    }

    #[test]
    fn the_system_folder_is_found_wherever_the_library_starts() {
        let at = |file: &str, root: &str| {
            let folder = system_folder(Path::new(file), Path::new(root));
            folder.display().to_string()
        };
        assert_eq!(at("/g/roms/snes/a/b.sfc", "/g"), "/g/roms/snes");
        assert_eq!(at("/g/snes/a/b.sfc", "/g/snes"), "/g/snes");
        assert_eq!(at("/g/own things/a/b.bin", "/g"), "/g/own things");
        assert_eq!(at("/g/b.bin", "/g"), "/g");
    }
}
