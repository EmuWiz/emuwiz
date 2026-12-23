//! What only a person can decide about the collection, told apart from what is
//! merely not verified.
//!
//! Two things need a person: a title, where a file's exact bytes are listed
//! under several (see [`title_choice`](super::title_choice)), and the system of
//! a folder whose games have none. A game no catalogue lists, or one the
//! catalogues cannot settle, is a result, not a decision. Both lists
//! are made by the one count of the collection
//! ([`collection_counts`](super::collection_counts)), so a page that shows them
//! can never disagree with its numbers. Nothing here reads a game file.
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::title_choice::{MatchCase, match_case, no_choice_sentence};
use crate::confirmed_folders as folders;
use crate::database::{SavedDatEvidenceRow, SavedDatEvidenceStatus};
use crate::platform::detect::platform_for_folder_name;
use crate::{Database, PersistedArchive};

/// A game whose exact contents are listed under several titles.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenTitle {
    pub archive_id: i64,
    /// The catalogue whose result waits for the choice.
    pub source_id: String,
    /// The one title the file's own name agrees with, if there is exactly
    /// one. A suggestion; nothing is chosen by it.
    pub suggested: Option<String>,
}

/// A game whose saved result names entries, but where choosing between them
/// would prove nothing. Nobody is asked about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NothingToChoose {
    pub archive_id: i64,
    /// Why, in the words the game's own review page uses, where it has any.
    pub sentence: Option<String>,
}

/// What is known about the system of a folder's games.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum FolderSystem {
    /// A person says which system it is. The reason in one plain sentence.
    Ask(String),
    /// The folder has its system, but these files did not get it. A result
    /// with its reason, never asked again.
    ConfirmedButNotUsed {
        platform: String,
        /// The system does not use this kind of file. Otherwise the
        /// confirmation does not apply now (another drive is at that place).
        wrong_kind: bool,
    },
    /// EmuWiz sets this system by itself, from the folder's name; a hint,
    /// never a verified game. [`system_of_folder`] gives it only for what
    /// EmuWiz really does by itself, which today is nothing.
    Named(String),
}

/// Games in one folder that have no system yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnknownFolder {
    pub folder: PathBuf,
    pub system: FolderSystem,
    pub games: Vec<i64>,
    /// The kinds of file these games are, like `.tap`, each once.
    pub kinds: BTreeSet<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenDecisions {
    pub titles: Vec<OpenTitle>,
    /// Checked, with entries that do not settle it. Not a decision.
    pub nothing_to_choose: Vec<NothingToChoose>,
    /// Most games first.
    pub folders: Vec<UnknownFolder>,
}

impl OpenDecisions {
    /// The folders a person has to say something about. A folder that has its
    /// system already is not asked about again: see [`Self::folders_not_used`].
    pub fn folders_to_ask(&self) -> impl Iterator<Item = &UnknownFolder> {
        self.folders
            .iter()
            .filter(|folder| matches!(folder.system, FolderSystem::Ask(_)))
    }

    /// Folders that have a system which these files did not get. A result with
    /// its reason, not a question.
    pub fn folders_not_used(&self) -> impl Iterator<Item = &UnknownFolder> {
        self.folders
            .iter()
            .filter(|folder| matches!(folder.system, FolderSystem::ConfirmedButNotUsed { .. }))
    }

    /// How many games are in those folders.
    pub fn games_to_ask(&self) -> usize {
        self.folders_to_ask().map(|folder| folder.games.len()).sum()
    }

    /// The one sentence every page says about what needs a person; `None` when
    /// nothing does.
    pub fn sentence(&self) -> Option<String> {
        decisions_sentence(
            self.titles.len(),
            self.folders_to_ask().count(),
            self.games_to_ask(),
        )
    }

    /// How many answers are waited for: one for each title, one for each folder.
    pub fn answers(&self) -> usize {
        self.titles.len() + self.folders_to_ask().count()
    }
}

/// See [`OpenDecisions::sentence`]: games waiting for a title, folders waiting
/// for a system, and the games in those folders.
pub fn decisions_sentence(titles: usize, folders: usize, games: usize) -> Option<String> {
    let counted =
        |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let titles = (titles > 0).then(|| {
        format!(
            "{} you to say which title is yours",
            counted(titles, "game needs", "games need")
        )
    });
    let folders = (folders > 0).then(|| {
        format!(
            "{} a system ({})",
            counted(folders, "folder needs", "folders need"),
            counted(games, "game", "games")
        )
    });
    match (titles, folders) {
        (None, None) => None,
        (Some(only), None) | (None, Some(only)) => Some(format!("{only}.")),
        (Some(titles), Some(folders)) => Some(format!("{titles}, and {folders}.")),
    }
}

/// The saved results that name entries without settling the game, split by
/// whether a person can.
#[derive(Default)]
pub(super) struct NamedEntries {
    pub titles: HashMap<i64, OpenTitle>,
    pub nothing_to_choose: HashMap<i64, NothingToChoose>,
}

/// Reads only the saved results that say several entries fit or disagree, of
/// games whose file is present.
pub(super) fn named_entries(
    db: &Database,
    archives: &[PersistedArchive],
    historical: &HashSet<i64>,
    rows_by_game: &HashMap<i64, Vec<SavedDatEvidenceRow>>,
) -> crate::Result<NamedEntries> {
    let mut found = NamedEntries::default();
    for archive in archives {
        if historical.contains(&archive.id) || archive.last_verified_missing_at.is_some() {
            continue;
        }
        let rows = rows_by_game.get(&archive.id).into_iter().flatten();
        for row in rows.filter(|row| {
            row.status == SavedDatEvidenceStatus::Current && names_entries(&row.saved_verdict)
        }) {
            let Some(saved) = db.library_dat_identity_for_item(archive.id, &row.dat_source_id)?
            else {
                continue;
            };
            let name = archive
                .absolute_path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            if let Some(MatchCase::SameBytes { name_agrees, .. }) = match_case(&saved, &name) {
                found.titles.insert(
                    archive.id,
                    OpenTitle {
                        archive_id: archive.id,
                        source_id: row.dat_source_id.clone(),
                        suggested: name_agrees,
                    },
                );
                break;
            }
            let nothing = found
                .nothing_to_choose
                .entry(archive.id)
                .or_insert_with(|| NothingToChoose {
                    archive_id: archive.id,
                    sentence: None,
                });
            if nothing.sentence.is_none() {
                nothing.sentence = no_choice_sentence(&saved);
            }
        }
    }
    found
        .nothing_to_choose
        .retain(|id, _| !found.titles.contains_key(id));
    Ok(found)
}

/// Whether a saved verdict names entries but settles nothing.
pub(super) fn names_entries(verdict: &str) -> bool {
    matches!(verdict, "conflicting" | "ambiguous_multiple_candidates")
}

/// What a folder the person has not confirmed needs: the one place that says
/// so. Nothing gives such a folder its system by itself, so it is a question,
/// with what its name points to in the reason.
fn system_of_folder(folder: &Path) -> FolderSystem {
    let points_to = folder
        .file_name()
        .and_then(|name| platform_for_folder_name(&name.to_string_lossy()));
    FolderSystem::Ask(match points_to {
        Some(platform) => format!(
            "The folder\u{2019}s name points to {}, but nothing confirms it yet.",
            crate::platform::display_name_for(platform.id)
        ),
        None => "The folder\u{2019}s name does not say a system.".to_string(),
    })
}

/// Groups games without a system by the folder they are in, with what the
/// person's confirmations and then the folder names say.
pub(super) fn unknown_folders<'a>(
    games: impl Iterator<Item = &'a PersistedArchive>,
    confirmed: &[folders::Rule],
) -> Vec<UnknownFolder> {
    let mut found: BTreeMap<(PathBuf, FolderSystem), (Vec<i64>, BTreeSet<String>)> =
        BTreeMap::new();
    for game in games {
        let Some(folder) = game.absolute_path.parent() else {
            continue;
        };
        let system = match folders::nearest(confirmed, &game.absolute_path) {
            Some(rule) => FolderSystem::ConfirmedButNotUsed {
                wrong_kind: !crate::database::confirmed_folders::format_fits(
                    game.archive_kind == "direct_game_image",
                    &game.absolute_path,
                    &rule.platform,
                ),
                platform: rule.platform.clone(),
            },
            None => system_of_folder(folder),
        };
        let (games, kinds) = found.entry((folder.to_path_buf(), system)).or_default();
        games.push(game.id);
        if let Some(extension) = game.absolute_path.extension() {
            kinds.insert(format!(".{}", extension.to_string_lossy().to_lowercase()));
        }
    }
    let mut folders: Vec<UnknownFolder> = found
        .into_iter()
        .map(|((folder, system), (games, kinds))| UnknownFolder {
            folder,
            system,
            games,
            kinds,
        })
        .collect();
    folders.sort_by_key(|folder| std::cmp::Reverse(folder.games.len()));
    folders
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(id: i64, relative: &str) -> PersistedArchive {
        PersistedArchive {
            id,
            source_folder_id: 1,
            relative_path: relative.into(),
            absolute_path: Path::new("/library").join(relative),
            archive_kind: "direct".into(),
            display_name: relative.into(),
            normalized_name: relative.into(),
            size_bytes: Some(1),
            modified_time_unix_seconds: None,
            platform: None,
            platform_source: None,
            last_known_health: "ok".into(),
            last_seen_at: "2026-12-23T00:00:00Z".into(),
            last_verified_missing_at: None,
            identity_report: None,
        }
    }

    #[test]
    fn games_without_a_system_are_one_question_for_each_folder() {
        let games = [
            game(1, "zz-odd-name/a.bin"),
            game(2, "zz-odd-name/b.bin"),
            game(3, "misc/c.bin"),
            game(4, "dreamcast/d.bin"),
        ];
        let decisions = OpenDecisions {
            folders: unknown_folders(games.iter(), &[]),
            ..Default::default()
        };
        assert_eq!(decisions.folders.len(), 3);
        assert_eq!(decisions.folders[0].games, vec![1, 2], "most games first");
        // A folder named for a system is still a question: nothing sets it.
        assert_eq!(decisions.folders_to_ask().count(), 3);
        assert_eq!(decisions.games_to_ask(), 4);
        assert_eq!(decisions.answers(), 3);
        assert_eq!(
            decisions.sentence().as_deref(),
            Some("3 folders need a system (4 games).")
        );
        assert_eq!(OpenDecisions::default().sentence(), None);
        assert!(decisions.folders.iter().any(|folder| {
            folder.folder == Path::new("/library/dreamcast")
                && matches!(&folder.system, FolderSystem::Ask(why) if why.contains("points to"))
        }));
    }

    #[test]
    fn a_confirmed_folder_goes_before_its_name() {
        let rule = folders::Rule {
            folder: "/library/dreamcast".into(),
            platform: "Saturn".into(),
            binding: None,
            confirmed_at_unix: 0,
        };
        let mut disk = game(1, "dreamcast/d.d64");
        disk.archive_kind = "direct_game_image".into();
        let found = unknown_folders([disk].iter(), &[rule]);
        assert_eq!(
            found[0].system,
            FolderSystem::ConfirmedButNotUsed {
                platform: "Saturn".into(),
                wrong_kind: true,
            }
        );
        assert_eq!(found[0].kinds, BTreeSet::from([".d64".to_string()]));
        // It has its system: a result with its reason, never asked again.
        let decisions = OpenDecisions {
            folders: found,
            ..Default::default()
        };
        assert_eq!((decisions.answers(), decisions.games_to_ask()), (0, 0));
        assert_eq!(decisions.sentence(), None);
        assert_eq!(decisions.folders_not_used().count(), 1);
    }
}
