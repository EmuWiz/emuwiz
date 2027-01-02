//! RetroArch's cheat files (`.cht`) and play-time logs (`.lrtl`) follow a
//! game EmuWiz renamed, and follow it back when that is undone.
//!
//! RetroArch finds them by the game's file name alone. They are not saves:
//! losing track of one costs a switch or a counter, never progress. So they
//! are never part of the game's own change. Whatever is in the way of one
//! (another game its core could play has the name, the name is taken,
//! RetroArch is open) leaves that one file where it is, says so, and never
//! stops a rename or an Undo.
//!
//! What was done, and which files already stood under the new name then, is
//! kept in a small record of its own beside the playlist records
//! (`<history id>.by-name`): an older EmuWiz never has to read it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::game_rename::{FilesByName, other_library_stems};
use super::playlist_follow::{FollowKind, record_folder};
use crate::dat::rename_apply::journal::{journal_path, read_journal};
use crate::dat::rename_apply::model::{RenameTransaction, TransactionOperation};
use crate::dat::rename_apply::noclobber::{NoClobberError, rename_noreplace};

/// How far one renamed game's files are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Step {
    /// Not followed yet: RetroArch was open, or the step was cut short.
    Waiting,
    Followed,
    /// The game has its old name back, its files not yet.
    WaitingBack,
    Back,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Game {
    step: Step,
    /// Files that already had the game's new name when it was renamed: an
    /// Undo never takes them for this game's.
    #[serde(default)]
    stood: Vec<PathBuf>,
}

/// The record of one rename.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    /// By the game's new path.
    games: BTreeMap<PathBuf, Game>,
    /// What the latest step set out to rename (from, to): one resumed later
    /// renames these and nothing that came by the name meanwhile.
    #[serde(default)]
    planned: BTreeSet<(PathBuf, PathBuf)>,
    /// Each file renamed (from, to), and back again.
    moved: Vec<(PathBuf, PathBuf)>,
    /// Each file left where it is, with why, at the latest step.
    left: Vec<(PathBuf, String)>,
}

fn record_file(journal_dir: &Path, id: &str) -> PathBuf {
    record_folder(journal_dir).join(format!("{id}.by-name"))
}

fn load(journal_dir: &Path, id: &str) -> Result<Record, String> {
    match std::fs::read(record_file(journal_dir, id)) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| error.to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Record::default()),
        Err(error) => Err(error.to_string()),
    }
}

fn save(journal_dir: &Path, id: &str, record: &Record) -> Result<(), String> {
    std::fs::create_dir_all(record_folder(journal_dir)).map_err(|error| error.to_string())?;
    let text = serde_json::to_string(record).map_err(|error| error.to_string())?;
    crate::atomic_write_text(&record_file(journal_dir, id), &text)
        .map_err(|error| error.to_string())?;
    CHANGES.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    Ok(())
}

static CHANGES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Goes up each time a record is written, so what shows [`account`] knows to
/// read it again: these files follow after the rename itself is done.
#[must_use]
pub fn changes() -> u64 {
    CHANGES.load(std::sync::atomic::Ordering::Acquire)
}

/// The folders RetroArch keeps such files in, as its settings say. Kept for
/// a short while: a rename of many batches asks for each of them.
pub(super) fn places_now() -> Vec<FilesByName> {
    use std::time::{Duration, Instant};
    static READ: std::sync::Mutex<Option<(Instant, Vec<FilesByName>)>> =
        std::sync::Mutex::new(None);
    let mut read = READ
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((at, places)) = &*read
        && at.elapsed() < Duration::from_secs(60)
    {
        return places.clone();
    }
    let places = super::game_rename::live_save_locations().by_name;
    *read = Some((Instant::now(), places.clone()));
    places
}

/// Whether a file of one of these renames still waits for RetroArch to close.
pub(super) fn waits(journal_dir: &Path, history_ids: &[&str]) -> bool {
    history_ids.iter().any(|id| {
        load(journal_dir, id).is_ok_and(|record| {
            record
                .games
                .values()
                .any(|game| matches!(game.step, Step::Waiting | Step::WaitingBack))
        })
    })
}

/// What the latest step of these renames did, for an account of many batches
/// and for History. `None` when no such file was involved.
#[must_use]
pub fn account(journal_dir: &Path, history_ids: &[&str]) -> Option<String> {
    let (mut moved, mut left) = (BTreeSet::new(), Vec::new());
    let mut waiting = false;
    for id in history_ids {
        let Ok(record) = load(journal_dir, id) else {
            continue;
        };
        waiting |= record
            .games
            .values()
            .any(|game| matches!(game.step, Step::Waiting | Step::WaitingBack));
        for (from, to) in record.moved {
            // There and back again is nothing renamed.
            if !moved.remove(&(to.clone(), from.clone())) {
                moved.insert((from, to));
            }
        }
        left.extend(record.left);
    }
    left.sort();
    left.dedup();
    words(moved.len(), &left, waiting)
}

/// The sentence for an outcome message.
fn words(moved: usize, left: &[(PathBuf, String)], waiting: bool) -> Option<String> {
    let mut said = Vec::new();
    if moved > 0 {
        said.push(if moved == 1 {
            "1 RetroArch cheat file or play-time log was renamed with its game.".to_string()
        } else {
            format!(
                "{moved} RetroArch cheat files and play-time logs were renamed with their games."
            )
        });
    }
    if waiting {
        said.push("RetroArch is open, so the cheat files and play-time logs of these games keep their names for now; EmuWiz renames them by itself once RetroArch is closed.".into());
    }
    const SHOWN: usize = 3;
    said.extend(left.iter().take(SHOWN).map(|(_, why)| why.clone()));
    if left.len() > SHOWN {
        said.push(format!(
            "{} more were left as they are.",
            left.len() - SHOWN
        ));
    }
    (!said.is_empty()).then(|| said.join(" "))
}

fn name_of(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn stem_of(path: &Path) -> Option<&str> {
    path.file_stem()?.to_str()
}

/// The games (not their saves) of a rename as (old path, new path).
fn games_of(transaction: &RenameTransaction) -> Vec<(PathBuf, PathBuf)> {
    transaction
        .entries
        .iter()
        .filter(|entry| matches!(entry.operation, TransactionOperation::RenameMove))
        .filter(|entry| {
            !entry
                .unknown
                .contains_key(crate::database::organisation_paths::SAVE_KEY)
        })
        .map(|entry| (entry.source_path.clone(), entry.destination_path.clone()))
        // A game only moved to another folder keeps its name, and a name
        // that is not text is not one these files are looked up by.
        .filter(|(old, new)| {
            old.to_str().is_some()
                && new.to_str().is_some()
                && stem_of(old).is_some()
                && stem_of(old) != stem_of(new)
        })
        .collect()
}

/// Renames the files of every game in `steps` (each History id with its moves
/// from where the game was to where it is now), in the order given. Returns
/// the line for the outcome message. Safe to run again.
pub(super) fn follow(
    places: &[FilesByName],
    retroarch_running: bool,
    journal_dir: &Path,
    steps: &[(&str, &BTreeMap<PathBuf, PathBuf>)],
    kind: FollowKind,
) -> Option<String> {
    if places.is_empty() {
        return None;
    }
    // A game these same steps renamed is where its own step put it; its
    // files are its own step's to rename.
    let in_hand: BTreeSet<&Path> = steps
        .iter()
        .flat_map(|(_, moves)| moves.iter())
        .flat_map(|(from, to)| [from.as_path(), to.as_path()])
        .collect();
    let mut moved = 0;
    let mut left = Vec::new();
    let mut waiting = false;
    for (id, moves) in steps {
        let Some(transaction) =
            journal_path(journal_dir, id).and_then(|path| read_journal(&path).ok())
        else {
            continue;
        };
        match follow_one(
            places,
            retroarch_running,
            journal_dir,
            id,
            &transaction,
            moves,
            &in_hand,
            kind,
        ) {
            Ok(None) => (),
            Ok(Some(done)) => {
                moved += done.moved;
                left.extend(done.left);
                waiting |= done.waiting;
            }
            Err(why) => left.push((
                record_file(journal_dir, id),
                format!("RetroArch's cheat files and play-time logs of the renamed games keep their names, because the change could not be noted first ({why})."),
            )),
        }
    }
    words(moved, &left, waiting)
}

struct Done {
    moved: usize,
    left: Vec<(PathBuf, String)>,
    waiting: bool,
}

#[allow(clippy::too_many_arguments)]
fn follow_one(
    places: &[FilesByName],
    retroarch_running: bool,
    journal_dir: &Path,
    id: &str,
    transaction: &RenameTransaction,
    moves: &BTreeMap<PathBuf, PathBuf>,
    in_hand: &BTreeSet<&Path>,
    kind: FollowKind,
) -> Result<Option<Done>, String> {
    let mut record = load(journal_dir, id)?;
    // (the game's new path in the record, where it was, where it is)
    let games: Vec<(PathBuf, PathBuf, PathBuf)> = games_of(transaction)
        .into_iter()
        .map(|(old, new)| match kind {
            FollowKind::Follow => (new.clone(), old, new),
            FollowKind::Undo => (new.clone(), new, old),
        })
        .filter(|(_, from, to)| moves.get(from) == Some(to))
        .filter(|(key, _, _)| {
            let step = record.games.get(key).map(|game| game.step);
            match kind {
                FollowKind::Follow => matches!(step, None | Some(Step::Waiting)),
                FollowKind::Undo => step != Some(Step::Back),
            }
        })
        .collect();
    if games.is_empty() {
        return Ok(None);
    }
    let (now, done) = match kind {
        FollowKind::Follow => (Step::Waiting, Step::Followed),
        FollowKind::Undo => (Step::WaitingBack, Step::Back),
    };
    let resumed: BTreeSet<&PathBuf> = games
        .iter()
        .map(|(key, _, _)| key)
        .filter(|key| record.games.get(*key).is_some_and(|game| game.step == now))
        .collect();
    let mut left: Vec<(PathBuf, String)> = Vec::new();
    // Each file once, with every name its games now ask for: two copies of
    // one name that were renamed apart both found it until now.
    let mut wanted: BTreeMap<PathBuf, BTreeSet<PathBuf>> = BTreeMap::new();
    let mut owners: BTreeMap<PathBuf, (&FilesByName, PathBuf, PathBuf)> = BTreeMap::new();
    for (key, from, to) in &games {
        let (Some(was), Some(is)) = (stem_of(from), stem_of(to)) else {
            continue;
        };
        if kind == FollowKind::Follow && !record.games.contains_key(key) {
            let stood = places.iter().filter_map(|place| place.named(is)).collect();
            record.games.insert(
                key.clone(),
                Game {
                    step: Step::Waiting,
                    stood,
                },
            );
        }
        if kind == FollowKind::Undo && !record.games.contains_key(key) {
            // A rename that noted nothing (an older EmuWiz made it): what has
            // its new name may have been there before it.
            let stood: Vec<PathBuf> = places
                .iter()
                .filter(|place| place.could_play(to))
                .filter_map(|place| place.named(was))
                .collect();
            left.extend(stood.iter().map(|file| {
                (
                    file.clone(),
                    format!(
                        "{} keeps its name: the rename did not note whether it was there before, so it may not be this game's.",
                        name_of(file)
                    ),
                )
            }));
            record.games.insert(
                key.clone(),
                Game {
                    step: Step::WaitingBack,
                    stood,
                },
            );
        }
        for place in places {
            let Some(file) = place.named(was).filter(|_| place.could_play(to)) else {
                continue;
            };
            // Another's since before the rename.
            if kind == FollowKind::Undo
                && record
                    .games
                    .get(key)
                    .is_some_and(|game| game.stood.contains(&file))
            {
                continue;
            }
            let target = place.file_named(is);
            if resumed.contains(key) && !record.planned.contains(&(file.clone(), target.clone())) {
                continue;
            }
            wanted.entry(file.clone()).or_default().insert(target);
            owners
                .entry(file)
                .or_insert_with(|| (place, from.clone(), to.clone()));
        }
    }
    let waiting = retroarch_running && !wanted.is_empty();
    let set = |record: &mut Record, step: Step| {
        for (key, _, _) in &games {
            if let Some(game) = record.games.get_mut(key) {
                game.step = step;
            }
        }
    };
    if wanted.is_empty() {
        set(&mut record, done);
    } else {
        set(&mut record, now);
    }
    record.planned = wanted
        .iter()
        .flat_map(|(file, targets)| targets.iter().map(|target| (file.clone(), target.clone())))
        .collect();
    record.left = left.clone();
    // Noted before the first file moves.
    save(journal_dir, id, &record)?;
    if wanted.is_empty() || waiting {
        return Ok(Some(Done {
            moved: 0,
            left,
            waiting,
        }));
    }

    let library = transaction
        .entries
        .iter()
        .find_map(crate::database::organisation_paths::entry_database)
        .and_then(|path| crate::Database::open_read_only(path).ok());
    let mut ready: Vec<(PathBuf, PathBuf)> = Vec::new();
    for (file, targets) in wanted {
        let Some((place, from, to)) = owners.get(&file) else {
            continue;
        };
        let mut targets = targets.into_iter();
        let (Some(target), other_target) = (targets.next(), targets.next()) else {
            continue;
        };
        let why = if other_target.is_some() {
            Some("more than one of the renamed games used it".to_string())
        } else if !std::fs::symlink_metadata(&file).is_ok_and(|meta| meta.is_file()) {
            Some("it is not a plain file".to_string())
        } else {
            another_game(library.as_ref(), place, from, to, in_hand)
        };
        match why {
            Some(why) => left.push((
                file.clone(),
                format!("{} keeps its name: {why}.", name_of(&file)),
            )),
            None => ready.push((file, target)),
        }
    }
    // A name can be free only once another file of this same rename has left
    // it: tried again as long as that helps.
    let mut moved = 0;
    loop {
        let before = ready.len();
        ready.retain(|(file, target)| match rename_noreplace(file, target) {
            Ok(()) => {
                moved += 1;
                record.moved.push((file.clone(), target.clone()));
                false
            }
            Err(NoClobberError::DestinationExists) => true,
            Err(error) => {
                left.push((
                    file.clone(),
                    format!("{} keeps its name: {error}.", name_of(file)),
                ));
                false
            }
        });
        if ready.is_empty() || ready.len() == before {
            break;
        }
    }
    left.extend(ready.into_iter().map(|(file, target)| {
        (
            file.clone(),
            format!(
                "{} keeps its name: there is already another file called {}, and both were kept.",
                name_of(&file),
                name_of(&target)
            ),
        )
    }));
    if kind == FollowKind::Follow {
        // A name one of these files left, or came to, holds no stranger's.
        let ours: BTreeSet<&PathBuf> = record.moved.iter().flat_map(|(a, b)| [a, b]).collect();
        for game in record.games.values_mut() {
            game.stood.retain(|file| !ours.contains(file));
        }
    }
    set(&mut record, done);
    record.left = left.clone();
    save(journal_dir, id, &record)?;
    Ok(Some(Done {
        moved,
        left,
        waiting: false,
    }))
}

/// Why a file may be another game's too: a library game outside these steps
/// that has the old or the new name and that this folder's core could play.
/// The same name on another system says nothing.
fn another_game(
    library: Option<&crate::Database>,
    place: &FilesByName,
    from: &Path,
    to: &Path,
    in_hand: &BTreeSet<&Path>,
) -> Option<String> {
    let Some(library) = library else {
        return Some("EmuWiz could not check which other games use that name".into());
    };
    for name in [stem_of(from)?, stem_of(to)?] {
        let others = match other_library_stems(library, to, name) {
            Ok(others) => others,
            Err(error) => return Some(error),
        };
        let other = others.into_iter().find(|(path, stem)| {
            stem == name && !in_hand.contains(path.as_path()) && place.could_play(path)
        });
        if let Some((path, _)) = other {
            return Some(format!(
                "{} has the same name and could use it as well",
                path.display()
            ));
        }
    }
    None
}
