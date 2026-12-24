//! Existing RetroArch save states matched to library games by file name
//! (owner 2026-12-02, 2b).
//!
//! A match is a hint, never identity: it lists a state under a game labelled
//! "Matched by filename", and a restore of it is always the Unknown tier
//! ("Try restore", backup first, Undo). Unambiguous matches are shown
//! automatically. When several games share the name, the person chooses, and
//! that choice is remembered (and can be changed or forgotten). Unmatched
//! states stay in the full list.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The game name inside a RetroArch state file name: `<name>.state`,
/// `<name>.stateN` (up to three digits) or `<name>.state.auto`.
pub fn retroarch_state_stem(file_name: &str) -> Option<&str> {
    let name = file_name.strip_suffix(".auto").unwrap_or(file_name);
    let auto = name.len() != file_name.len();
    let (stem, tail) = name.rsplit_once(".state")?;
    let ok = if auto {
        tail.is_empty()
    } else {
        tail.is_empty() || (tail.len() <= 3 && tail.bytes().all(|b| b.is_ascii_digit()))
    };
    (ok && !stem.is_empty()).then_some(stem)
}

/// The game name in a RetroArch battery save's file name (`Game.srm`): what
/// RetroArch names it after, like a state.
pub fn retroarch_save_stem(file_name: &str) -> Option<&str> {
    let (stem, extension) = file_name.rsplit_once('.')?;
    (!stem.is_empty() && extension.eq_ignore_ascii_case("srm")).then_some(stem)
}

/// A name reduced to what identifies the game: lower case, the `(...)` and
/// `[...]` tags (region, version, dump marks) dropped, letters and digits only.
pub fn plain_name(name: &str) -> String {
    let (mut depth, mut out) = (0u32, String::new());
    for c in name.chars() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            c if depth == 0 && c.is_alphanumeric() => out.extend(c.to_lowercase()),
            _ => {}
        }
    }
    out
}

/// Games that read as the same game as `save` once tags and punctuation are
/// ignored, with their plain names given by the caller (`id`, file stem or
/// title). A likely match: never verified, always the person's to confirm.
pub fn likely_games(save: &Path, games: &[(i64, String)]) -> Vec<i64> {
    let Some(stem) = save
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| retroarch_save_stem(n).or_else(|| retroarch_state_stem(n)))
    else {
        return Vec::new();
    };
    let wanted = plain_name(stem);
    if wanted.is_empty() {
        return Vec::new();
    }
    let mut ids: Vec<i64> = games
        .iter()
        .filter(|(_, name)| plain_name(name) == wanted)
        .map(|(id, _)| *id)
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// A library game, as far as file-name matching needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub id: i64,
    /// The game's own file (the one RetroArch names its states after).
    pub content: PathBuf,
    /// Names of the game file inside an archive, when the library knows them.
    /// A state may be named after the member (a staged copy of it) rather than
    /// after the archive. Empty when unknown; never read from the archive here.
    pub members: Vec<String>,
}

impl Candidate {
    fn named(&self, stem: &str) -> bool {
        self.content.file_stem().and_then(|s| s.to_str()) == Some(stem)
            || self
                .members
                .iter()
                .any(|member| Path::new(member).file_stem().and_then(|s| s.to_str()) == Some(stem))
    }
}

/// What a state's file name matches.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FilenameMatch {
    /// Exactly one game.
    Unique(i64),
    /// More than one: the person chooses (the ids, sorted).
    Ambiguous(Vec<i64>),
    Unmatched,
}

/// Matches `state` to games whose file stem is the state's game name. When
/// the state sits in a folder named like a game's own folder (RetroArch's
/// "sort by content folder"), only games in a folder of that name are kept;
/// that narrowing never adds a game, and if it leaves none the state is
/// unmatched rather than guessed.
pub fn match_state(state: &Path, games: &[Candidate]) -> FilenameMatch {
    let Some(stem) = state
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|name| retroarch_state_stem(name).or_else(|| retroarch_save_stem(name)))
    else {
        return FilenameMatch::Unmatched;
    };
    let mut ids: Vec<i64> = games
        .iter()
        .filter(|g| g.named(stem))
        .map(|g| g.id)
        .collect();
    let folder = state
        .parent()
        .and_then(Path::file_name)
        .and_then(|n| n.to_str());
    let in_folder: Vec<i64> = games
        .iter()
        .filter(|g| ids.contains(&g.id))
        .filter(|g| {
            g.content
                .parent()
                .and_then(Path::file_name)
                .and_then(|n| n.to_str())
                == folder
        })
        .map(|g| g.id)
        .collect();
    if !in_folder.is_empty() {
        ids = in_folder;
    }
    ids.sort_unstable();
    ids.dedup();
    match ids.as_slice() {
        [] => FilenameMatch::Unmatched,
        [id] => FilenameMatch::Unique(*id),
        _ => FilenameMatch::Ambiguous(ids),
    }
}

/// The person's own choices: state file -> game id. Kept in EmuWiz's data
/// folder, written whole (0600) and never treated as identity.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Associations {
    #[serde(default)]
    pub format_version: u32,
    #[serde(default)]
    pub states: BTreeMap<PathBuf, i64>,
}

/// The library's games looked up by name, built once per library instead
/// of walking every game for every save (owner's library: 146,952 games;
/// Save Centre 2026-12-23). [`CandidateIndex::match_state`] gives exactly
/// what [`match_state`] gives over the same games.
#[derive(Clone, Debug, Default)]
pub struct CandidateIndex {
    games: Vec<Candidate>,
    /// File stem (the game's own or a member's) -> positions in `games`.
    by_stem: std::collections::HashMap<String, Vec<usize>>,
    /// Game id -> positions in `games` (an id may appear more than once).
    by_id: std::collections::HashMap<i64, Vec<usize>>,
}

impl CandidateIndex {
    pub fn new(games: Vec<Candidate>) -> Self {
        let mut by_stem: std::collections::HashMap<String, Vec<usize>> =
            std::collections::HashMap::new();
        let mut by_id: std::collections::HashMap<i64, Vec<usize>> =
            std::collections::HashMap::new();
        for (at, game) in games.iter().enumerate() {
            by_id.entry(game.id).or_default().push(at);
            let own = game.content.file_stem().and_then(|s| s.to_str());
            let members = game
                .members
                .iter()
                .filter_map(|member| Path::new(member).file_stem().and_then(|s| s.to_str()));
            for stem in own.into_iter().chain(members) {
                let list = by_stem.entry(stem.to_owned()).or_default();
                if list.last() != Some(&at) {
                    list.push(at);
                }
            }
        }
        Self {
            games,
            by_stem,
            by_id,
        }
    }

    pub fn games(&self) -> &[Candidate] {
        &self.games
    }

    pub fn contains(&self, id: i64) -> bool {
        self.by_id.contains_key(&id)
    }

    /// As [`match_state`] over [`Self::games`].
    pub fn match_state(&self, state: &Path) -> FilenameMatch {
        let Some(stem) = state
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|name| retroarch_state_stem(name).or_else(|| retroarch_save_stem(name)))
        else {
            return FilenameMatch::Unmatched;
        };
        let mut ids: Vec<i64> = self
            .by_stem
            .get(stem)
            .map(|at| at.iter().map(|&at| self.games[at].id).collect())
            .unwrap_or_default();
        ids.sort_unstable();
        ids.dedup();
        let folder = state
            .parent()
            .and_then(Path::file_name)
            .and_then(|n| n.to_str());
        // Every game carrying a matched id, as match_state checks them all.
        let mut in_folder: Vec<i64> = ids
            .iter()
            .flat_map(|id| self.by_id.get(id).into_iter().flatten())
            .map(|&at| &self.games[at])
            .filter(|g| {
                g.content
                    .parent()
                    .and_then(Path::file_name)
                    .and_then(|n| n.to_str())
                    == folder
            })
            .map(|g| g.id)
            .collect();
        if !in_folder.is_empty() {
            in_folder.sort_unstable();
            in_folder.dedup();
            ids = in_folder;
        }
        match ids.as_slice() {
            [] => FilenameMatch::Unmatched,
            [id] => FilenameMatch::Unique(*id),
            _ => FilenameMatch::Ambiguous(ids),
        }
    }
}

/// Where the choices are kept.
pub fn default_path() -> crate::Result<PathBuf> {
    Ok(crate::app_dirs::data_dir()?.join("state-associations.json"))
}

const MAX_BYTES: u64 = 4 * 1024 * 1024;

impl Associations {
    /// A missing, linked, oversized or unreadable file is no choices.
    pub fn load(path: &Path) -> Self {
        use std::io::Read;
        use std::os::unix::fs::OpenOptionsExt;
        let mut text = String::new();
        let read = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
            .and_then(|f| f.take(MAX_BYTES).read_to_string(&mut text));
        if read.is_err() {
            return Self::default();
        }
        serde_json::from_str(&text).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("{} could not be created: {e}", parent.display()))?;
        }
        let mut kept = self.clone();
        kept.format_version = 1;
        super::state_origin::save_json(path, &kept)
    }

    /// Remembers (or changes) the game for `state`.
    pub fn choose(&mut self, state: &Path, game: i64) {
        self.states.insert(state.to_path_buf(), game);
    }

    /// Forgets the choice for `state`.
    pub fn forget(&mut self, state: &Path) -> bool {
        self.states.remove(state).is_some()
    }

    /// The game for `state`: the person's choice wins over the automatic
    /// match, and is used only while the state file is still there and the
    /// game is still in the library.
    /// As [`Self::game_for`] for a state an inventory has just listed: the
    /// file is known to be there, so nothing is read from the filesystem
    /// (this is what a page asks while drawing).
    pub fn game_for_listed(&self, state: &Path, games: &[Candidate]) -> FilenameMatch {
        if let Some(id) = self.states.get(state)
            && games.iter().any(|g| g.id == *id)
        {
            return FilenameMatch::Unique(*id);
        }
        match_state(state, games)
    }
    /// As [`Self::game_for_listed`] over an index of the same games.
    pub fn game_for_listed_in(&self, state: &Path, index: &CandidateIndex) -> FilenameMatch {
        if let Some(id) = self.states.get(state)
            && index.contains(*id)
        {
            return FilenameMatch::Unique(*id);
        }
        index.match_state(state)
    }
    pub fn game_for(&self, state: &Path, games: &[Candidate]) -> FilenameMatch {
        if let Some(id) = self.states.get(state)
            && games.iter().any(|g| g.id == *id)
            && state.is_file()
        {
            return FilenameMatch::Unique(*id);
        }
        match_state(state, games)
    }
}

#[cfg(test)]
#[path = "state_names/tests.rs"]
mod tests;
