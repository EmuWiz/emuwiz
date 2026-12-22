//! Saves per library game, from what is already loaded.
//!
//! The Save Manager reads the saves once and matches them to the library
//! (see [`super::associate`]). Pages that only want "does this game have saves,
//! and when did I last play" (Home, a game's own page) take it from here: a
//! pure pass over those two lists, so no card, folder or disc is read again.

use super::associate::{Association, Strength};
use super::{GameSaves, SaveLibrary};
use serde::Serialize;
use std::collections::HashMap;
use std::path::PathBuf;

/// What one library game has, counted separately because a memory-card save,
/// a save state and a whole card are different things to restore.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GameSaveSummary {
    pub card_saves: usize,
    pub save_states: usize,
    /// Newest file time among them, Unix seconds.
    pub newest_unix: Option<i64>,
    /// The weakest link counted: callers can say "linked by you" or "disc
    /// code verified" honestly.
    pub weakest: Option<Strength>,
}

impl GameSaveSummary {
    pub fn is_empty(&self) -> bool {
        self.card_saves == 0 && self.save_states == 0
    }
}

/// Saves by library game id. Only links better than a suggestion count: a
/// "possible match by name" never makes a game look like it has saves.
/// `games` and `associations` are parallel, as the Save Manager keeps them.
pub fn saves_by_game(
    library: &SaveLibrary,
    games: &[GameSaves],
    associations: &[Association],
) -> HashMap<i64, GameSaveSummary> {
    let mut out: HashMap<i64, GameSaveSummary> = HashMap::new();
    for (game, association) in games.iter().zip(associations) {
        for copy in association.copies.iter().filter(|c| c.strength.is_link()) {
            let summary = out.entry(copy.id).or_default();
            for entry in game
                .entries
                .iter()
                .filter_map(|at| library.entries.get(*at))
            {
                if entry.is_state() {
                    summary.save_states += 1;
                } else {
                    summary.card_saves += 1;
                }
                summary.newest_unix = summary.newest_unix.max(entry.modified_unix);
            }
            summary.weakest = Some(match summary.weakest {
                Some(known) => known.min(copy.strength),
                None => copy.strength,
            });
        }
    }
    out.retain(|_, summary| !summary.is_empty());
    out
}

/// How sure EmuWiz is that a save belongs to the game, in three words a
/// player understands. A matching name alone is never more than `Unknown`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub enum Certainty {
    /// Only a name or a catalogue suggestion connects it.
    Unknown,
    /// The person linked it themselves; EmuWiz has not checked it.
    Likely,
    /// The disc code inside the save matches the game, or the emulator
    /// recorded this exact game file.
    Confirmed,
}

impl Certainty {
    fn of(strength: Strength) -> Self {
        if strength >= Strength::RecordedByEmulator {
            Self::Confirmed
        } else if strength == Strength::ChosenByYou {
            Self::Likely
        } else {
            Self::Unknown
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::Likely => "likely",
            Self::Unknown => "not confirmed",
        }
    }
}

/// One emulator installation, as the caller's worker resolved it (for
/// example from `launch::play_installation::installations_of`): which
/// folders are its own and whether Play starts it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallationLabel {
    pub emulator: String,
    /// For example "xemu-kvm" or "PCSX2, Flatpak".
    pub display_name: String,
    /// Its settings folder and save folders.
    pub folders: Vec<PathBuf>,
    pub play_uses: bool,
}

/// One card or state file holding saves of the game.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SaveSpot {
    /// The card (file or folder) or the state file.
    pub path: PathBuf,
    pub emulator: String,
    /// The installation it belongs to, when one was given that owns it.
    pub installation: Option<String>,
    /// The installation Play starts owns it.
    pub play_uses: bool,
    pub card_saves: usize,
    pub save_states: usize,
    pub newest_unix: Option<i64>,
    pub certainty: Certainty,
    /// Why, in plain words (the link's own explanation).
    pub why: &'static str,
}

/// "Where are my saves?" for one library game.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SavesAnswer {
    /// EmuWiz looks for this kind of game's saves at all. When false the
    /// answer says nothing about saves: "not covered yet", never "none".
    pub covered: bool,
    /// A confirmed or likely save was found. Saves only suggested by a name
    /// are listed but never make this true.
    pub exists: bool,
    /// The best certainty among the places listed.
    pub certainty: Certainty,
    /// Best first, then newest first.
    pub spots: Vec<SaveSpot>,
    /// Save folders that were not looked into, as "what: path (because)",
    /// and what could not be read, so an empty answer is never presented as
    /// "no saves".
    pub not_looked: Vec<String>,
}

impl SavesAnswer {
    /// For a game whose system EmuWiz does not look for saves of yet.
    pub fn not_covered() -> Self {
        Self {
            covered: false,
            exists: false,
            certainty: Certainty::Unknown,
            spots: Vec::new(),
            not_looked: Vec::new(),
        }
    }
}

const RECORDED_ANOTHER_FILE: &str =
    "The emulator recorded a different game file in this save state, so it may be another version.";
const ONLY_OTHER_STATES: &str = "Only other save states name this game file; this one does not. Check the disc to confirm, or link the game yourself.";

/// How sure one save is, judged on its own. A state that records its game
/// file is judged by that file alone: what the group's disc code says does
/// not make another version's state this game's. Everything else takes the
/// group's link, except a link that only states' recorded files made.
fn judged(
    entry: &super::SaveEntry,
    copy_strength: Strength,
    game_file: Option<&std::path::Path>,
) -> (Certainty, &'static str) {
    if let super::EntryKind::State {
        game_file: Some(recorded),
        ..
    } = &entry.kind
    {
        return if game_file == Some(recorded.as_path()) {
            (
                Certainty::Confirmed,
                Strength::RecordedByEmulator.explanation(),
            )
        } else {
            (Certainty::Unknown, RECORDED_ANOTHER_FILE)
        };
    }
    if copy_strength == Strength::RecordedByEmulator {
        return (Certainty::Unknown, ONLY_OTHER_STATES);
    }
    (Certainty::of(copy_strength), copy_strength.explanation())
}

/// Answers "where are this game's saves?" from what the Save Manager already
/// holds: no card, folder or disc is read, so it is safe on the window
/// thread. `game_file` is the game's own file, which a save state's
/// recorded file must be to confirm it. `installations` labels each place
/// with the copy that owns it (the deepest folder wins, so a Flatpak copy
/// inside the home folder is not taken for the native one).
pub fn where_are_saves(
    library: &SaveLibrary,
    games: &[GameSaves],
    associations: &[Association],
    game_id: i64,
    game_file: Option<&std::path::Path>,
    installations: &[InstallationLabel],
) -> SavesAnswer {
    let mut spots: Vec<SaveSpot> = Vec::new();
    for (game, association) in games.iter().zip(associations) {
        let Some(copy) = association
            .copies
            .iter()
            .filter(|copy| copy.id == game_id && copy.strength >= Strength::PossibleByName)
            .max_by_key(|copy| copy.strength)
        else {
            continue;
        };
        for entry in game
            .entries
            .iter()
            .filter_map(|at| library.entries.get(*at))
        {
            let (certainty, why) = judged(entry, copy.strength, game_file);
            let known = spots
                .iter()
                .position(|spot| spot.path == entry.source && spot.certainty == certainty);
            let index = known.unwrap_or_else(|| {
                let owner = installations
                    .iter()
                    .filter_map(|label| {
                        label
                            .folders
                            .iter()
                            .filter(|folder| entry.source.starts_with(folder))
                            .map(|folder| folder.components().count())
                            .max()
                            .filter(|_| label.emulator.eq_ignore_ascii_case(&entry.emulator))
                            .map(|depth| (depth, label))
                    })
                    .max_by_key(|(depth, _)| *depth)
                    .map(|(_, label)| label);
                spots.push(SaveSpot {
                    path: entry.source.clone(),
                    emulator: entry.emulator.clone(),
                    installation: owner.map(|label| label.display_name.clone()),
                    play_uses: owner.is_some_and(|label| label.play_uses),
                    card_saves: 0,
                    save_states: 0,
                    newest_unix: None,
                    certainty,
                    why,
                });
                spots.len() - 1
            });
            let spot = &mut spots[index];
            if entry.is_state() {
                spot.save_states += 1;
            } else {
                spot.card_saves += 1;
            }
            spot.newest_unix = spot.newest_unix.max(entry.modified_unix);
        }
    }
    spots.sort_by(|a, b| {
        b.certainty
            .cmp(&a.certainty)
            .then(b.newest_unix.cmp(&a.newest_unix))
            .then(a.path.cmp(&b.path))
    });
    let not_looked = library
        .skipped
        .iter()
        .map(|folder| {
            format!(
                "{}: {} ({})",
                folder.what,
                folder.path.display(),
                folder.because
            )
        })
        .chain(library.problems.iter().cloned())
        .collect();
    SavesAnswer {
        covered: true,
        exists: spots.iter().any(|spot| spot.certainty > Certainty::Unknown),
        certainty: spots
            .first()
            .map_or(Certainty::Unknown, |spot| spot.certainty),
        not_looked,
        spots,
    }
}

#[cfg(test)]
mod tests {
    use super::super::associate::GameCopy;
    use super::super::storage::Storage;
    use super::super::{CardPlatform, EntryKind, SaveEntry, states};
    use super::*;
    use crate::memory_card_manager::CardFormat;
    use std::path::PathBuf;

    fn entry(state: bool, modified: i64) -> SaveEntry {
        SaveEntry {
            kind: if state {
                EntryKind::State {
                    slot: states::Slot::Number(1),
                    version: None,
                    game_file: None,
                }
            } else {
                EntryKind::CardSave {
                    name: "BASLUS-20915".into(),
                    card_format: CardFormat::Ps1Raw,
                    export_format: None,
                    repairable: false,
                }
            },
            platform: CardPlatform::PlayStation,
            emulator: "test".into(),
            source: PathBuf::from("/x"),
            title: None,
            product_code: None,
            code_evidence: "test",
            size_bytes: 1,
            modified_unix: Some(modified),
            internal_modified: None,
            notes: Vec::new(),
        }
    }

    fn group(entries: Vec<usize>) -> GameSaves {
        GameSaves {
            platform: CardPlatform::PlayStation,
            product_code: Some("SLUS-20915".into()),
            vmu_file: None,
            title: "Game".into(),
            entries,
        }
    }

    fn matched(id: i64, strength: Strength) -> Association {
        Association {
            strength,
            copies: vec![GameCopy {
                id,
                strength,
                storage: Storage::Local,
            }],
        }
    }

    #[test]
    fn a_game_counts_its_saves_and_states_apart_and_its_newest_time() {
        let library = SaveLibrary {
            entries: vec![entry(false, 100), entry(true, 300), entry(true, 200)],
            ..SaveLibrary::default()
        };
        let out = saves_by_game(
            &library,
            &[group(vec![0, 1, 2])],
            &[matched(7, Strength::DiscChecked)],
        );
        let summary = out[&7];
        assert_eq!((summary.card_saves, summary.save_states), (1, 2));
        assert_eq!(summary.newest_unix, Some(300));
        assert_eq!(summary.weakest, Some(Strength::DiscChecked));
    }

    #[test]
    fn a_guess_never_makes_a_game_look_like_it_has_saves() {
        let library = SaveLibrary {
            entries: vec![entry(false, 100)],
            ..SaveLibrary::default()
        };
        for weak in [Strength::PossibleByName, Strength::SuggestedByCatalogue] {
            let out = saves_by_game(&library, &[group(vec![0])], &[matched(7, weak)]);
            assert!(out.is_empty(), "{weak:?} counted");
        }
        let out = saves_by_game(
            &library,
            &[group(vec![0])],
            &[matched(7, Strength::ChosenByYou)],
        );
        assert_eq!(out[&7].card_saves, 1);
    }

    fn at(path: &str, emulator: &str, state: bool, modified: i64) -> SaveEntry {
        SaveEntry {
            source: PathBuf::from(path),
            emulator: emulator.into(),
            ..entry(state, modified)
        }
    }

    fn label(name: &str, folder: &str, play_uses: bool) -> InstallationLabel {
        InstallationLabel {
            emulator: "pcsx2".into(),
            display_name: name.into(),
            folders: vec![PathBuf::from(folder)],
            play_uses,
        }
    }

    /// Each card is listed once with its own copy of the emulator, the one
    /// Play starts is marked, and a disc-code match is confirmed.
    #[test]
    fn where_are_saves_lists_each_place_with_its_copy_and_what_play_uses() {
        let library = SaveLibrary {
            entries: vec![
                at(
                    "/home/p/.config/PCSX2/memcards/Mcd001.ps2",
                    "PCSX2",
                    false,
                    100,
                ),
                at(
                    "/home/p/.config/PCSX2/memcards/Mcd001.ps2",
                    "PCSX2",
                    false,
                    300,
                ),
                at(
                    "/home/p/.var/app/net.pcsx2.PCSX2/config/PCSX2/memcards/Mcd001.ps2",
                    "PCSX2",
                    false,
                    200,
                ),
            ],
            ..SaveLibrary::default()
        };
        let installations = [
            label("PCSX2", "/home/p/.config/PCSX2", false),
            label("PCSX2, Flatpak", "/home/p/.var/app/net.pcsx2.PCSX2", true),
        ];
        let answer = where_are_saves(
            &library,
            &[group(vec![0, 1, 2])],
            &[matched(7, Strength::DiscVerified)],
            7,
            None,
            &installations,
        );
        assert!(answer.exists);
        assert_eq!(answer.certainty, Certainty::Confirmed);
        assert_eq!(answer.spots.len(), 2);
        let native = &answer.spots[0];
        assert_eq!(native.installation.as_deref(), Some("PCSX2"));
        assert_eq!(
            (native.card_saves, native.newest_unix, native.play_uses),
            (2, Some(300), false)
        );
        let flatpak = &answer.spots[1];
        assert_eq!(flatpak.installation.as_deref(), Some("PCSX2, Flatpak"));
        assert!(flatpak.play_uses);
    }

    /// A save only a name connects is listed as not confirmed and never
    /// makes the game "have saves"; a link the person made is "likely".
    #[test]
    fn a_name_match_is_never_a_save_and_a_link_by_you_is_likely() {
        let library = SaveLibrary {
            entries: vec![at("/c/Mcd001.ps2", "PCSX2", false, 100)],
            ..SaveLibrary::default()
        };
        let by_name = where_are_saves(
            &library,
            &[group(vec![0])],
            &[matched(7, Strength::PossibleByName)],
            7,
            None,
            &[],
        );
        assert!(!by_name.exists);
        assert_eq!(by_name.certainty, Certainty::Unknown);
        assert_eq!(by_name.spots.len(), 1);
        assert_eq!(by_name.spots[0].installation, None);
        let linked = where_are_saves(
            &library,
            &[group(vec![0])],
            &[matched(7, Strength::ChosenByYou)],
            7,
            None,
            &[],
        );
        assert!(linked.exists);
        assert_eq!(linked.certainty, Certainty::Likely);
        let other_game = where_are_saves(
            &library,
            &[group(vec![0])],
            &[matched(8, Strength::DiscVerified)],
            7,
            None,
            &[],
        );
        assert!(!other_game.exists && other_game.spots.is_empty());
    }

    /// Folders that were not looked into are named, so "nothing found" is
    /// never said as "no saves".
    #[test]
    fn an_empty_answer_names_what_was_not_looked_at() {
        let library = SaveLibrary {
            skipped: vec![super::super::SkippedFolder {
                path: PathBuf::from("/mnt/share/saves"),
                what: "RetroArch save folder".into(),
                storage: Storage::Remote,
                because: "on network storage",
            }],
            problems: vec!["Mcd002.ps2 could not be read".into()],
            ..SaveLibrary::default()
        };
        let answer = where_are_saves(&library, &[], &[], 7, None, &[]);
        assert!(!answer.exists && answer.spots.is_empty());
        assert_eq!(
            answer.not_looked,
            vec![
                "RetroArch save folder: /mnt/share/saves (on network storage)".to_string(),
                "Mcd002.ps2 could not be read".to_string(),
            ]
        );
    }

    fn state_of(path: &str, game_file: &str, modified: i64) -> SaveEntry {
        SaveEntry {
            kind: EntryKind::State {
                slot: states::Slot::Number(1),
                version: None,
                game_file: Some(PathBuf::from(game_file)),
            },
            ..at(path, "PCSX2", true, modified)
        }
    }

    /// A disc-code group confirms the game, but a state recording another
    /// version's file is judged by that file: not confirmed for this game.
    #[test]
    fn a_state_recording_another_version_is_not_confirmed_by_the_group() {
        let library = SaveLibrary {
            entries: vec![
                state_of("/s/game.p2s", "/games/Game (USA).iso", 100),
                state_of("/s/other.p2s", "/games/Game (Europe).iso", 200),
            ],
            ..SaveLibrary::default()
        };
        let answer = where_are_saves(
            &library,
            &[group(vec![0, 1])],
            &[matched(7, Strength::DiscVerified)],
            7,
            Some(std::path::Path::new("/games/Game (USA).iso")),
            &[],
        );
        let of = |path: &str| {
            answer
                .spots
                .iter()
                .find(|spot| spot.path == PathBuf::from(path))
                .unwrap()
        };
        assert_eq!(of("/s/game.p2s").certainty, Certainty::Confirmed);
        assert_eq!(of("/s/other.p2s").certainty, Certainty::Unknown);
        assert_eq!(of("/s/other.p2s").why, RECORDED_ANOTHER_FILE);
        assert_eq!(answer.spots[0].path, PathBuf::from("/s/game.p2s"));
    }

    /// A link made only by other states' recorded files confirms nothing
    /// else in the group: the card save stays "not confirmed".
    #[test]
    fn a_recorded_state_does_not_confirm_the_rest_of_its_group() {
        let library = SaveLibrary {
            entries: vec![
                state_of("/s/game.p2s", "/games/Game (USA).iso", 100),
                at("/c/Mcd001.ps2", "PCSX2", false, 50),
            ],
            ..SaveLibrary::default()
        };
        let answer = where_are_saves(
            &library,
            &[group(vec![0, 1])],
            &[matched(7, Strength::RecordedByEmulator)],
            7,
            Some(std::path::Path::new("/games/Game (USA).iso")),
            &[],
        );
        let card = answer
            .spots
            .iter()
            .find(|spot| spot.path == PathBuf::from("/c/Mcd001.ps2"))
            .unwrap();
        assert_eq!(card.certainty, Certainty::Unknown);
        assert_eq!(answer.certainty, Certainty::Confirmed);
    }

    /// A Flatpak copy's folder sits inside the home folder another copy
    /// owns: the deepest folder decides, whatever the order given.
    #[test]
    fn the_deepest_installation_folder_labels_a_place() {
        let library = SaveLibrary {
            entries: vec![at(
                "/home/p/.var/app/net.pcsx2.PCSX2/config/PCSX2/memcards/Mcd001.ps2",
                "PCSX2",
                false,
                100,
            )],
            ..SaveLibrary::default()
        };
        let installations = [
            label("PCSX2", "/home/p", false),
            label("PCSX2, Flatpak", "/home/p/.var/app/net.pcsx2.PCSX2", true),
        ];
        for order in [[0, 1], [1, 0]] {
            let given = order.map(|at| installations[at].clone());
            let answer = where_are_saves(
                &library,
                &[group(vec![0])],
                &[matched(7, Strength::DiscVerified)],
                7,
                None,
                &given,
            );
            assert_eq!(
                answer.spots[0].installation.as_deref(),
                Some("PCSX2, Flatpak")
            );
            assert!(answer.spots[0].play_uses);
        }
    }
}
