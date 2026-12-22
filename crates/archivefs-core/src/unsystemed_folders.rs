//! Folders holding games that have no system yet.
//!
//! The Detect Systems page used to list only folders whose NAME suggests a
//! system, so a folder of `.d64`/`.adf`/`.dsk` files (the very case it
//! describes), a mixed folder, or a folder whose system was only a guess from
//! the path never got a row, while Home sent the person there. This reads the
//! library once, read-only, and lists each such folder with what is in it and
//! which systems could take it, so the page can ask "Which system is this?".
//! Nothing is changed here: the person's choice is applied by
//! [`crate::confirmed_folders::confirm`] (a whole folder) or by a per-game
//! choice (one kind of file in a mixed folder).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::confirmed_folders::{self as folders, Reach};
use crate::database::Database;

/// The source of a system that was only guessed from a file or folder name.
pub const GUESS_SOURCE: &str = "heuristic-path-detector";
/// Folders listed at most; the rest are counted.
pub const MAX_FOLDERS: usize = 60;

/// One kind of file in a folder (`.d64`), or games inside archives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kind {
    /// `".d64"`, or `None` for games inside archives (any system may fit).
    pub extension: Option<String>,
    pub games: usize,
    /// Where these games are, for a per-game choice.
    pub paths: Vec<PathBuf>,
    /// The systems (ids) that use this kind of file, best known first.
    pub systems: Vec<&'static str>,
}

/// A folder with games that have no system yet (or only a guess).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsystemedFolder {
    pub folder: PathBuf,
    /// Games with no system, plus games whose system was only a guess.
    pub games: usize,
    /// Of those, games whose system was only a guess from the path.
    pub guessed: usize,
    pub kinds: Vec<Kind>,
    /// Systems that use every kind of file here: the whole folder can be one
    /// system. Empty when the folder holds kinds no single system shares.
    pub together: Vec<&'static str>,
    /// The one system every guess agrees on, to offer first.
    pub suggested: Option<String>,
    pub reach: Reach,
}

impl UnsystemedFolder {
    /// A folder that holds kinds of files no single system shares: each kind
    /// is chosen on its own.
    pub fn mixed(&self) -> bool {
        self.kinds.len() > 1 && self.together.is_empty()
    }
}

/// What was found, and how much was left off the list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Unsystemed {
    pub folders: Vec<UnsystemedFolder>,
    /// Folders not listed (the list is capped).
    pub more_folders: usize,
    /// Games with no system anywhere, including the unlisted folders.
    pub total_games: usize,
}

/// One game in a folder: where it is, whether it is played from its own
/// file, whether its system was only a guess, and that guess.
type Entry = (PathBuf, bool, bool, Option<String>);

fn systems_using(extension: &str) -> Vec<&'static str> {
    let mut ids: Vec<&'static str> = crate::platform::PLATFORMS
        .iter()
        .filter(|platform| platform.accepts_extension(extension))
        .map(|platform| platform.id)
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// The folders that hold games with no system (or only a guessed one),
/// outside any folder the person already confirmed. Read-only.
pub fn unsystemed_folders(
    database: &Database,
    store: &Path,
    prober: &crate::source_availability::SourceProber,
) -> crate::Result<Unsystemed> {
    let rules = folders::load(store)?.rules;
    let mut by_folder: BTreeMap<PathBuf, Vec<Entry>> = BTreeMap::new();
    let mut total = 0usize;
    for game in database.all_folder_games()? {
        let (guessed, guess) = match &game.current {
            None => (false, None),
            Some((platform, source)) if source == GUESS_SOURCE => (true, Some(platform.clone())),
            Some(_) => continue,
        };
        if folders::nearest(&rules, &game.path).is_some() {
            continue;
        }
        let Some(parent) = game.path.parent() else {
            continue;
        };
        total += 1;
        by_folder.entry(parent.to_path_buf()).or_default().push((
            game.path.clone(),
            game.direct,
            guessed,
            guess,
        ));
    }
    let mut listed: Vec<(PathBuf, Vec<Entry>)> = by_folder.into_iter().collect();
    listed.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
    let more_folders = listed.len().saturating_sub(MAX_FOLDERS);
    listed.truncate(MAX_FOLDERS);
    let mut out = Vec::new();
    for (folder, games) in listed {
        let mut kinds: BTreeMap<Option<String>, Kind> = BTreeMap::new();
        let mut guesses: Vec<String> = Vec::new();
        let mut guessed = 0usize;
        for (path, direct, was_guess, guess) in &games {
            if *was_guess {
                guessed += 1;
            }
            if let Some(guess) = guess {
                guesses.push(guess.clone());
            }
            let extension = if *direct {
                crate::platform::extension_of(path)
            } else {
                None
            };
            let kind = kinds.entry(extension.clone()).or_insert_with(|| Kind {
                systems: match &extension {
                    Some(extension) => systems_using(extension),
                    None => crate::platform::canonical_ids(),
                },
                extension: extension.map(|extension| format!(".{extension}")),
                games: 0,
                paths: Vec::new(),
            });
            kind.games += 1;
            kind.paths.push(path.clone());
        }
        let kinds: Vec<Kind> = kinds.into_values().collect();
        let mut together: Vec<&'static str> = kinds
            .first()
            .map(|kind| kind.systems.clone())
            .unwrap_or_default();
        for kind in kinds.iter().skip(1) {
            together.retain(|id| kind.systems.contains(id));
        }
        guesses.sort();
        guesses.dedup();
        let suggested = match guesses.as_slice() {
            [only] if together.contains(&only.as_str()) => Some(only.clone()),
            _ => None,
        };
        out.push(UnsystemedFolder {
            reach: folders::reach(prober, &folder),
            folder,
            games: games.len(),
            guessed,
            kinds,
            together,
            suggested,
        });
    }
    Ok(Unsystemed {
        folders: out,
        more_folders,
        total_games: total,
    })
}

#[cfg(test)]
#[path = "unsystemed_folders_tests.rs"]
mod tests;
