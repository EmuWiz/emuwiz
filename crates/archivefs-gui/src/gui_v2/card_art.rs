//! Which library game's cover goes on a memory-card tile. A picture is
//! decoration: nothing here links a save to a game or changes anything. A
//! disc code the library verified wins; otherwise only the same name on the
//! same console, and the tile says the picture was chosen by name.

use super::card_picture::CardLook;
use super::library::Game;
use archivefs_core::game_identity::IdentityKind;
use archivefs_core::game_identity_view::GameIdentityView;
use archivefs_core::memory_card_manager::{CardSave, seen_cards::SeenCard};
use archivefs_core::save_library::{associate::plain_title, plain_code};
use std::collections::HashMap;
use std::path::Path;

/// Covers shown on one tile.
const MOST: usize = 2;

/// What one save (or card file) says about the game it belongs to.
#[derive(Clone, Debug, Default)]
pub(super) struct Wanted {
    code: Option<String>,
    name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Match {
    pub game: i64,
    pub title: String,
    pub by_name: bool,
}

/// The names and codes a card's saves carry, then what its file name says (a
/// per-game card is named after its game).
pub(super) fn for_card(path: &Path, saves: &[CardSave]) -> Vec<Wanted> {
    let mut wanted: Vec<Wanted> = saves
        .iter()
        .map(|save| Wanted {
            code: save.product_code.clone(),
            name: save.title.clone(),
        })
        .collect();
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("");
    // Flycast's per-game VMU: `<disc code>_vmu_save_A1.bin`.
    if let Some((code, _)) = stem.split_once("_vmu") {
        wanted.push(Wanted {
            code: Some(code.to_string()),
            name: None,
        });
    }
    let stem = stem
        .strip_suffix("_1")
        .or_else(|| stem.strip_suffix("_2"))
        .unwrap_or(stem);
    wanted.push(Wanted {
        code: None,
        name: Some(stem.to_string()),
    });
    wanted
}

/// The same for a card EmuWiz only lists: its lines read
/// `<name> (<code>), <size>`.
pub(super) fn for_seen(card: &SeenCard) -> Vec<Wanted> {
    let saves: Vec<CardSave> = Vec::new();
    let mut wanted: Vec<Wanted> = card
        .lines
        .iter()
        .filter_map(|line| {
            let (name, rest) = line.rsplit_once(" (")?;
            Some(Wanted {
                code: rest.split_once(')').map(|(code, _)| code.to_string()),
                name: Some(name.to_string()),
            })
        })
        .collect();
    wanted.extend(for_card(&card.path, &saves));
    wanted
}

struct Known {
    game: i64,
    title: String,
    codes: Vec<String>,
}

/// The library's games on consoles with memory cards, looked up by disc code
/// and by name.
#[derive(Default)]
pub(super) struct ArtIndex {
    games: Vec<Known>,
    by_code: HashMap<(CardLook, String), usize>,
    by_title: HashMap<(CardLook, String), usize>,
}

impl ArtIndex {
    pub(super) fn new(games: &[Game]) -> Self {
        let mut index = Self::default();
        for game in games {
            let platform = archivefs_core::canonical_platform_for_alias(&game.platform)
                .unwrap_or(&game.platform);
            let Some(look) = CardLook::for_system(platform) else {
                continue;
            };
            if !matches!(
                look,
                CardLook::Ps1
                    | CardLook::Ps2
                    | CardLook::Vmu
                    | CardLook::GameCube
                    | CardLook::N64Pak
            ) {
                continue;
            }
            let codes = GameIdentityView::build(
                game.archive.identity_report.as_ref(),
                !game.inspection_incomplete,
                &[],
                &[],
            )
            .verified_values(&[
                IdentityKind::Ps1Serial,
                IdentityKind::Ps2Serial,
                IdentityKind::DreamcastProductCode,
                IdentityKind::DolphinGameId,
            ]);
            index.add(look, game.archive.id, &game.title, &codes);
        }
        index
    }

    fn add(&mut self, look: CardLook, game: i64, title: &str, codes: &[String]) {
        let at = self.games.len();
        let codes: Vec<String> = codes.iter().map(|code| plain_code(code)).collect();
        for code in &codes {
            self.by_code.entry((look, code.clone())).or_insert(at);
            // A GameCube save carries the first four characters of the id.
            if look == CardLook::GameCube
                && let Some(short) = code.get(..4)
            {
                self.by_code.entry((look, short.to_string())).or_insert(at);
            }
        }
        self.by_title
            .entry((look, plain_title(title)))
            .or_insert(at);
        self.games.push(Known {
            game,
            title: title.to_string(),
            codes,
        });
    }

    /// Up to two different games the card's saves point at.
    pub(super) fn find(&self, look: CardLook, wanted: &[Wanted]) -> Vec<Match> {
        let mut found: Vec<Match> = Vec::new();
        for one in wanted {
            let code = one
                .code
                .as_deref()
                .map(plain_code)
                .filter(|code| !code.is_empty());
            let by_code = code
                .as_ref()
                .and_then(|code| self.by_code.get(&(look, code.clone())));
            let hit = by_code.map(|&at| (at, false)).or_else(|| {
                let name = plain_title(one.name.as_deref()?);
                // Too short to mean anything.
                if name.chars().count() < 4 {
                    return None;
                }
                let &at = self.by_title.get(&(look, name))?;
                // A game verified to be another disc is not this one.
                let other_disc = code.as_ref().is_some_and(|code| {
                    let known = &self.games[at].codes;
                    !known.is_empty() && !known.iter().any(|known| known.starts_with(code))
                });
                (!other_disc).then_some((at, true))
            });
            let Some((at, by_name)) = hit else { continue };
            let game = &self.games[at];
            if found.iter().any(|seen| seen.title == game.title) {
                continue;
            }
            found.push(Match {
                game: game.game,
                title: game.title.clone(),
                by_name,
            });
            if found.len() == MOST {
                break;
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wanted(code: Option<&str>, name: &str) -> Wanted {
        Wanted {
            code: code.map(str::to_string),
            name: Some(name.to_string()),
        }
    }

    #[test]
    fn a_disc_code_wins_and_a_name_never_crosses_consoles_or_discs() {
        let mut index = ArtIndex::default();
        index.add(
            CardLook::Ps1,
            1,
            "Ace Combat 2 (USA)",
            &["SLUS-00404".into()],
        );
        index.add(
            CardLook::GameCube,
            2,
            "Eternal Darkness",
            &["GEDE01".into()],
        );
        index.add(CardLook::Vmu, 3, "Space Channel 5 Part 2", &[]);

        let found = index.find(CardLook::Ps1, &[wanted(Some("SLUS00404"), "other words")]);
        assert_eq!((found[0].game, found[0].by_name), (1, false));
        let found = index.find(CardLook::GameCube, &[wanted(Some("GEDE"), "x")]);
        assert_eq!((found[0].game, found[0].by_name), (2, false));
        let found = index.find(CardLook::Vmu, &[wanted(None, "SPACECHANNEL5PART2")]);
        assert_eq!((found[0].game, found[0].by_name), (3, true));

        assert!(
            index
                .find(CardLook::Ps2, &[wanted(None, "Ace Combat 2")])
                .is_empty()
        );
        assert!(
            index
                .find(CardLook::Ps1, &[wanted(Some("SLES-99999"), "Ace Combat 2")])
                .is_empty()
        );
    }
}
