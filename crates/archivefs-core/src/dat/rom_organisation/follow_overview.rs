//! Which systems have artwork or lists still waiting, and why.
//!
//! For showing and for one question: would a rename of these files meet
//! what still waits? Systems come from each rename's own journal, never from
//! the folders noted in its mark: a mark names the folders of every rename
//! that was caught up together with it. Reads marks and journals only, never
//! a game's drive; for a worker all the same.

use super::follow_left::{Left, left_of_step};
use super::follow_waiting::{Waiting, note_of};
use crate::dat::rename_apply::journal::{display_read::DisplayRead, journal_path, read_journal};
use crate::dat::rename_apply::model::{RenameTransaction, TransactionOperation};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

/// What waits in one system for one reason, of the rename just made or of
/// earlier ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitingInSystem {
    /// The system's folder; `None`: the rename's journal could not be read, or
    /// the games lie in no system's folder.
    pub folder: Option<PathBuf>,
    /// The system as shown: its name, or its folder's where that is unknown.
    pub system: Option<String>,
    /// Whether it is of the rename just made.
    pub current: bool,
    /// The reason in words, without a file or folder. `None`: the rename was
    /// cut short before one was noted, or an older EmuWiz made the mark.
    pub why: Option<String>,
    /// The files, lists or folders the reason is about.
    pub places: BTreeSet<PathBuf>,
    /// Games of that system in these renames, each once.
    pub games: usize,
    /// History ids of the renames.
    pub renames: BTreeSet<String>,
}

/// All that waits in one system, each game and rename once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemTotal {
    pub system: Option<String>,
    pub games: usize,
    pub renames: usize,
}

/// Everything that waits, by system.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Overview {
    pub waiting: Vec<WaitingInSystem>,
    /// The system with the most games first.
    pub totals: Vec<SystemTotal>,
}

impl Overview {
    /// Whether any of `files` (old and new names of a rename) is in a system
    /// that waits. What waits in no known system is in the way of nothing
    /// else: a rename whose journal cannot be read is not caught up either.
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
    /// Games by system folder (see [`system_folder`]), by the names they had.
    games: BTreeMap<Option<PathBuf>, BTreeSet<PathBuf>>,
    root: PathBuf,
}

/// The folder of the system `file` is in, below (or at) `root`. `None`: it
/// lies loose in a library whose own folder names no system.
fn system_folder(file: &Path, root: &Path) -> Option<PathBuf> {
    let inside = file.starts_with(root);
    let base = if inside { root } else { Path::new("/") };
    // From the library's folder down to the file's own.
    let mut folders: Vec<&Path> = file
        .ancestors()
        .skip(1)
        .take_while(|folder| folder.starts_with(base))
        .collect();
    let names: Vec<String> = folders
        .iter()
        .map(|folder| {
            folder
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
        .collect();
    if let Some((_, named)) = crate::platform::detect::nearest_platform_folder(&names) {
        let at = names.iter().position(|name| *name == named)?;
        return Some(folders[at].to_path_buf());
    }
    if !inside {
        return folders.first().map(|folder| folder.to_path_buf());
    }
    folders.reverse();
    folders.get(1).map(|folder| folder.to_path_buf())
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
    let mut games: BTreeMap<Option<PathBuf>, BTreeSet<PathBuf>> = BTreeMap::new();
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
        games,
        root: root.to_path_buf(),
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

/// What waits now. `just_made`: the History ids of the rename just made.
#[must_use]
pub fn read(journal_dir: &Path, just_made: &[String]) -> Overview {
    // Only what the journals recorded: a drive that is away says nothing
    // about which system a rename was of.
    let _records = DisplayRead::records_only();
    #[derive(Default)]
    struct Found {
        games: BTreeSet<PathBuf>,
        renames: BTreeSet<String>,
        places: BTreeSet<PathBuf>,
    }
    type Reason = (Option<PathBuf>, bool, Option<String>);
    let mut found: BTreeMap<Reason, Found> = BTreeMap::new();
    for id in super::playlist_follow::pending_follow_ids(journal_dir) {
        let why = note_of(journal_dir, &id).map(|note| note.why);
        let words = why.as_ref().map(Waiting::words_without_place);
        let place = why.as_ref().and_then(Waiting::place);
        let facts = journal_path(journal_dir, &id).and_then(|path| facts_of(&path));
        let nothing = BTreeMap::from([(None, BTreeSet::new())]);
        let games = facts
            .as_ref()
            .map(|facts| &facts.games)
            .filter(|games| !games.is_empty())
            .unwrap_or(&nothing);
        for (folder, games) in games {
            let current = just_made.contains(&id);
            let at = found
                .entry((folder.clone(), current, words.clone()))
                .or_default();
            at.games.extend(games.iter().cloned());
            at.renames.insert(id.clone());
            at.places.extend(place.map(Path::to_path_buf));
        }
    }
    let mut totals: BTreeMap<Option<String>, (BTreeSet<PathBuf>, BTreeSet<String>)> =
        BTreeMap::new();
    let mut waiting = Vec::new();
    for ((folder, current, why), found) in found {
        let system = folder.as_deref().map(shown);
        let games = found.games.len();
        let total = totals.entry(system.clone()).or_default();
        total.0.extend(found.games);
        total.1.extend(found.renames.iter().cloned());
        waiting.push(WaitingInSystem {
            folder,
            system,
            current,
            why,
            places: found.places,
            games,
            renames: found.renames,
        });
    }
    let mut totals: Vec<SystemTotal> = totals
        .into_iter()
        .map(|(system, (games, renames))| SystemTotal {
            system,
            games: games.len(),
            renames: renames.len(),
        })
        .collect();
    totals.sort_by_key(|one| std::cmp::Reverse((one.games, one.renames)));
    Overview { waiting, totals }
}

/// What picture repairs did in one system, and what they left on purpose.
/// Nothing waits for these files and they are in the way of nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LeftInSystem {
    /// As [`WaitingInSystem::system`].
    pub system: Option<String>,
    /// Pictures and manuals the repairs gave their right names.
    pub put_right: usize,
    /// Files left as they are, each once, for as long as they are there.
    pub left: BTreeMap<PathBuf, Left>,
    /// Files that were to be dealt with and could not be, with the recorded
    /// words. These are warnings.
    pub failed: BTreeMap<PathBuf, String>,
}

/// The part of a repair's record that says what it did. One repair writes the
/// same record beside each of its renames.
#[derive(serde::Deserialize)]
struct Repaired {
    #[serde(default)]
    created: Vec<PathBuf>,
    #[serde(default)]
    moved: Vec<(PathBuf, PathBuf)>,
}

/// `files` without those that are certainly gone. A folder that does not
/// answer, or whose drive is away, says nothing: its files stay listed.
fn still_there<T>(files: BTreeMap<PathBuf, T>) -> BTreeMap<PathBuf, T> {
    let mut folders: BTreeMap<PathBuf, BTreeMap<PathBuf, T>> = BTreeMap::new();
    for (file, why) in files {
        let folder = file.parent().unwrap_or(&file).to_path_buf();
        folders.entry(folder).or_default().insert(file, why);
    }
    let gate = Arc::new(crate::bounded_paths::PathGate::new());
    crate::bounded_paths::with_gate(&gate, || {
        for (folder, files) in &mut folders {
            if let Some(Ok(there)) = crate::bounded_paths::list_folder(folder).answered() {
                let there: BTreeSet<PathBuf> = there.into_iter().map(|(file, _)| file).collect();
                files.retain(|file, _| there.contains(file));
            }
        }
    });
    folders.into_values().flatten().collect()
}

/// What repairs put right and left, by system. Only renames a repair has dealt
/// with are read. Lists the folders of the files left: for a worker.
#[must_use]
pub fn read_left(journal_dir: &Path) -> Vec<LeftInSystem> {
    /// Left on purpose, or a failure in the recorded words.
    type Why = Result<Left, String>;
    let mut repaired = BTreeSet::new();
    let mut left: BTreeMap<PathBuf, (Why, PathBuf)> = BTreeMap::new();
    let mut right: BTreeMap<PathBuf, PathBuf> = BTreeMap::new();
    let entries = std::fs::read_dir(super::playlist_follow::record_folder(journal_dir));
    for entry in entries.into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some((id, "repaired" | "settled")) = name.rsplit_once('.') {
            repaired.insert(id.to_owned());
        }
    }
    let _records = DisplayRead::records_only();
    for id in &repaired {
        let root = journal_path(journal_dir, id)
            .and_then(|path| facts_of(&path))
            .map(|facts| facts.root.clone())
            .unwrap_or_default();
        if let Some(step) = left_of_step(journal_dir, id) {
            // Told whether or not the rename still has a mark: a mark names
            // one file, and a failure is never told by nothing at all.
            for (file, why) in step.other {
                left.insert(file, (Err(why), root.clone()));
            }
            for (file, why) in step.left {
                left.entry(file).or_insert((Ok(why), root.clone()));
            }
        }
        let done = std::fs::read(super::follow_settled::file(journal_dir, id, "settled"))
            .ok()
            .and_then(|text| serde_json::from_slice::<Repaired>(&text).ok());
        if let Some(done) = done {
            let moved = done.moved.into_iter().map(|(_, to)| to);
            right.extend(moved.chain(done.created).map(|file| (file, root.clone())));
        }
    }
    let system = |file: &Path, root: &Path| system_folder(file, root).as_deref().map(shown);
    let mut found: BTreeMap<Option<String>, LeftInSystem> = BTreeMap::new();
    for (file, root) in &right {
        found.entry(system(file, root)).or_default().put_right += 1;
    }
    for (file, (why, root)) in still_there(left) {
        let at = found.entry(system(&file, &root)).or_default();
        match why {
            Ok(why) => {
                at.left.insert(file, why);
            }
            Err(why) => {
                at.failed.insert(file, why);
            }
        }
    }
    found
        .into_iter()
        .map(|(system, found)| LeftInSystem { system, ..found })
        .collect()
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
        let found = read(dir.path(), &[]);
        let seen: Vec<_> = found
            .totals
            .iter()
            .map(|one| (one.system.clone().unwrap(), one.games, one.renames))
            .collect();
        let shown = |folder: &str| shown(Path::new(folder));
        assert_eq!(seen, [(shown("zxs"), 2, 2), (shown("snes"), 1, 1)]);
        assert!(found.meets([Path::new("/games/zxs/new/Z.tap")]));
        assert!(!found.meets([Path::new("/games/gb/Z.gb")]));
        assert!(!found.meets([Path::new("/games/Z.gb")]));
    }

    /// Each rename has a file of its own that failed, for the same reason:
    /// that is one reason, not one line for each file. A game renamed twice
    /// is one game, and the rename just made stays apart.
    #[test]
    fn one_reason_is_told_once_and_the_last_rename_apart() {
        let dir = tempfile::tempdir().unwrap();
        for (id, games) in [
            ("1-1", ("zxs/A.tap", "zxs/B.tap")),
            ("1-2", ("zxs/A.tap", "zxs/C.tap")),
            ("1-3", ("zxs/A.tap", "zxs/D.tap")),
        ] {
            rename(dir.path(), id, &[games]);
            let stuck = Waiting::Artwork(format!("/games/zxs/covers/{id}.png").into());
            super::super::follow_waiting::note(dir.path(), id, &stuck, &BTreeMap::new());
        }
        let found = read(dir.path(), &["1-3".into()]);
        let seen: Vec<_> = found
            .waiting
            .iter()
            .map(|one| (one.current, one.renames.len(), one.places.len(), one.games))
            .collect();
        assert_eq!(seen, [(false, 2, 2, 1), (true, 1, 1, 1)]);
        assert_eq!((found.totals[0].games, found.totals[0].renames), (1, 3));
    }

    #[test]
    fn a_rename_that_cannot_be_read_is_listed_and_in_the_way_of_nothing() {
        let dir = tempfile::tempdir().unwrap();
        mark_follow_pending(dir.path(), "1-9");
        let found = read(dir.path(), &[]);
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
        let found = read(dir.path(), &[]);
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
        assert!(read(dir.path(), &[]).meets([Path::new("/games/zxs/Z.tap")]));
        let settled = super::super::follow_settled::file(dir.path(), "1-1", "settled");
        std::fs::write(settled, "{}").unwrap();
        assert_eq!(read(dir.path(), &[]), Overview::default());
    }

    #[test]
    fn the_system_folder_is_found_wherever_the_library_starts() {
        let at = |file: &str, root: &str| {
            let folder = system_folder(Path::new(file), Path::new(root));
            folder.map(|folder| folder.display().to_string())
        };
        assert_eq!(at("/g/roms/snes/a/b.sfc", "/g").unwrap(), "/g/roms/snes");
        assert_eq!(at("/g/snes/a/b.sfc", "/g/snes").unwrap(), "/g/snes");
        assert_eq!(at("/g/own things/a/b.bin", "/g").unwrap(), "/g/own things");
        assert_eq!(at("/h/own things/b.bin", "/g").unwrap(), "/h/own things");
        assert_eq!(at("/g/b.bin", "/g"), None);
    }

    /// A game loose in the library's own folder once made the whole library
    /// "its system".
    #[test]
    fn a_game_in_no_systems_folder_is_in_the_way_of_nothing() {
        let dir = tempfile::tempdir().unwrap();
        rename(dir.path(), "1-1", &[("A.bin", "B.bin")]);
        let found = read(dir.path(), &[]);
        assert_eq!(
            (found.waiting[0].system.clone(), found.waiting[0].games),
            (None, 1)
        );
        assert!(!found.meets([Path::new("/games/gb/Z.gb"), Path::new("/games/A.bin")]));
    }

    #[test]
    fn a_file_left_is_listed_until_it_is_certainly_gone() {
        let dir = tempfile::tempdir().unwrap();
        let covers = dir.path().join("covers");
        std::fs::create_dir(&covers).unwrap();
        std::fs::write(covers.join("here.png"), "").unwrap();
        let file = |name: &str| (dir.path().join(name), Left::SharedName);
        let left = still_there(BTreeMap::from([
            file("covers/here.png"),
            file("covers/gone.png"),
            file("folder away/unknown.png"),
        ]));
        let names: Vec<_> = left
            .keys()
            .map(|file| file.file_name().unwrap().to_str().unwrap())
            .collect();
        assert_eq!(names, ["here.png", "unknown.png"]);
    }

    /// A file a repair could not deal with is told apart from those left on
    /// purpose, with the rename's mark and without it.
    #[test]
    fn a_failure_is_told_with_and_without_a_mark() {
        use super::super::playlist_follow as follow;
        let dir = tempfile::tempdir().unwrap();
        let (journals, covers) = (dir.path().join("journals"), dir.path().join("covers"));
        for folder in [&journals, &covers] {
            std::fs::create_dir(folder).unwrap();
        }
        let (shared, broken) = (covers.join("a.png"), covers.join("b.png"));
        for file in [&shared, &broken] {
            std::fs::write(file, "").unwrap();
        }
        rename(&journals, "1-1", &[("zxs/A.tap", "zxs/B.tap")]);
        follow::record_event_for(
            follow::Target::RomMedia,
            &journals,
            &["1-1"],
            follow::FollowKind::Follow,
            &BTreeMap::from([("/games/zxs/A.tap".into(), "/games/zxs/B.tap".into())]),
            &crate::retroarch_playlist_relink::RelinkReport {
                skipped: vec![
                    (shared.clone(), Left::SharedName.recorded().into()),
                    (broken.clone(), "it could not be renamed".into()),
                ],
                ..Default::default()
            },
        );
        let settled = super::super::follow_settled::file(&journals, "1-1", "settled");
        std::fs::write(settled, "{}").unwrap();
        assert_eq!(read(&journals, &[]), Overview::default());
        let found = read_left(&journals);
        std::thread::sleep(std::time::Duration::from_millis(50));
        mark_follow_pending(&journals, "1-1");
        assert_eq!(read(&journals, &[]).waiting.len(), 1);
        assert_eq!(read_left(&journals), found);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].left, BTreeMap::from([(shared, Left::SharedName)]));
        assert_eq!(
            found[0].failed,
            BTreeMap::from([(broken, "it could not be renamed".to_string())])
        );
    }

    /// One repair writes the same record beside each of its renames: what it
    /// did is counted once, in the system of each file.
    #[test]
    fn what_a_repair_did_is_counted_once_and_by_system() {
        let dir = tempfile::tempdir().unwrap();
        let journals = dir.path().join("journals");
        std::fs::create_dir(&journals).unwrap();
        let done = serde_json::json!({
            "created": ["/games/gb/covers/C.png"],
            "moved": [["/games/zxs/manuals/M (swapping).pdf", "/games/zxs/manuals/M.pdf"]],
        });
        for id in ["1-1", "1-2"] {
            rename(&journals, id, &[("zxs/A.tap", "zxs/B.tap")]);
            let settled = super::super::follow_settled::file(&journals, id, "settled");
            std::fs::write(settled, done.to_string()).unwrap();
        }
        let found = read_left(&journals);
        assert_eq!(found.len(), 2);
        assert!(
            found
                .iter()
                .all(|one| one.put_right == 1 && one.left.is_empty())
        );
        assert_eq!(read(&journals, &[]), Overview::default(), "nothing waits");
    }
}
