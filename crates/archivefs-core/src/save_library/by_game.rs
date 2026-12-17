//! Saves per library game, from what is already loaded.
//!
//! The Save Manager reads the saves once and matches them to the library
//! (see [`super::associate`]). Pages that only want "does this game have saves,
//! and when did I last play" (Home, a game's own page) take it from here: a
//! pure pass over those two lists, so no card, folder or disc is read again.

use super::associate::{Association, Strength};
use super::{GameSaves, SaveLibrary};
use std::collections::HashMap;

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
}
