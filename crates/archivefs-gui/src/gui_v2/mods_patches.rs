//! Mods & Patches: one page that leads to every way of changing a game,
//! each on its existing route. It starts nothing and changes nothing itself.
//!
//! Picture styles, shaders and widescreen belong to Graphics & Enhancements;
//! the last card links there rather than duplicating them.

use eframe::egui;

use super::nav_groups::NavIcon;
use super::routes::{Route, Section, ToolPage};
use super::whats_new::{Card, grid};

pub(super) fn cards() -> Vec<Card> {
    vec![
        Card {
            title: "Improve a game",
            icon: NavIcon::Puzzle,
            line: "Pick a game and see the patches, fixes and texture packs found for it. You preview every change before it is installed, and can undo it.",
            button: "Choose a game",
            route: Route::Section(Section::Mods),
            limit: "",
        },
        Card {
            title: "Make a patch of your own",
            icon: NavIcon::Swap,
            line: "Change bytes in a copy of a game and save the result as a new file or as an IPS or BPS patch. To apply a patch or translation you already have, pick the game above.",
            button: "Open Hex Workshop",
            route: Route::Tool(ToolPage::HexWorkshop),
            limit: "",
        },
        Card {
            title: "Look inside a patch first",
            icon: NavIcon::Magnifier,
            line: "See what a patch package contains and which games it fits before you use it.",
            button: "Inspect a patch",
            route: Route::Tool(ToolPage::PatchPackagePreview),
            limit: "",
        },
        Card {
            title: "Amiga game settings",
            icon: NavIcon::Controller,
            line: "Review the settings an Amiga game's launcher will use before it runs.",
            button: "Review settings",
            route: Route::Tool(ToolPage::WhdloadOptions),
            limit: "",
        },
        Card {
            title: "Undo a change",
            icon: NavIcon::Undo,
            line: "See what EmuWiz changed and put things back the way they were.",
            button: "Open history",
            route: Route::Section(Section::History),
            limit: "",
        },
        Card {
            title: "Picture styles and shaders",
            icon: NavIcon::Palette,
            line: "Sharp pixels or a CRT look live in Graphics. PlayStation 2 widescreen and frame-rate patches are shown with the game once you pick a PlayStation 2 game above.",
            button: "Open Graphics",
            route: Route::Tool(ToolPage::Graphics),
            limit: "",
        },
    ]
}

/// The trusted places to look for patches: a data file, so entries can be
/// added without code. Links only.
const PLACES_JSON: &str = include_str!("patch_places.json");

#[derive(serde::Deserialize)]
pub(super) struct Place {
    pub(super) name: String,
    pub(super) url: String,
    pub(super) good_for: String,
    pub(super) rules: String,
}

pub(super) fn places() -> Vec<Place> {
    serde_json::from_str(PLACES_JSON).unwrap_or_default()
}

/// Names the places and opens one in the person's own browser when asked.
/// EmuWiz itself makes no request to any of them and downloads nothing.
fn show_places(ui: &mut egui::Ui) -> Option<Route> {
    ui.add_space(12.0);
    ui.heading("Trusted places to get patches");
    ui.label(
        "These are links only. EmuWiz does not contact these sites, download anything from them or \
         send them anything: a button opens the site in your own web browser. Patches never include \
         the game itself, so you still need your own copy.",
    );
    for place in places() {
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.strong(&place.name);
            ui.label(&place.good_for);
        });
        ui.label(egui::RichText::new(&place.rules).weak());
        if ui
            .button(format!("Open {} in your browser", place.name))
            .on_hover_text(&place.url)
            .clicked()
        {
            ui.ctx().open_url(egui::OpenUrl::new_tab(&place.url));
        }
    }
    ui.add_space(10.0);
    ui.label("Got a patch file?");
    if ui.button("Check it here").clicked() {
        return Some(Route::Tool(ToolPage::PatchPackagePreview));
    }
    None
}

pub(super) fn show(ui: &mut egui::Ui, platform: Option<&str>) -> Option<Route> {
    let route = grid(ui, "mods-patches-cards", &cards_for(platform));
    let places = show_places(ui);
    route.or(places)
}

/// The cards that make sense for the picked game's system; all of them when
/// no game is picked.
pub(super) fn cards_for(platform: Option<&str>) -> Vec<Card> {
    let amiga = platform.is_none_or(super::picture_style::applies_to_platform);
    cards()
        .into_iter()
        .filter(|card| amiga || card.route != Route::Tool(ToolPage::WhdloadOptions))
        .collect()
}

/// How many games the picker lists at once.
const MAX_OFFERED: usize = 8;

/// What was typed into the page's own game picker.
#[derive(Default)]
pub(super) struct PickerState {
    search: String,
    /// The selection this page last drew for.
    seen: super::selected_game::Seen,
}

/// Of games given as (id, title, searchable text), the ones whose text holds
/// every typed word, those whose title starts with what was typed first.
/// Nothing until something is typed.
pub(super) fn offered<'a>(
    games: impl Iterator<Item = (i64, &'a str, &'a str)>,
    typed: &str,
) -> Vec<i64> {
    let wanted = typed.trim().to_lowercase();
    if wanted.is_empty() {
        return Vec::new();
    }
    let mut found: Vec<(i64, &str)> = games
        .filter(|(_, _, search)| wanted.split_whitespace().all(|word| search.contains(word)))
        .map(|(id, title, _)| (id, title))
        .collect();
    found.sort_by_key(|(_, title)| !title.to_lowercase().starts_with(&wanted));
    found
        .into_iter()
        .take(MAX_OFFERED)
        .map(|(id, _)| id)
        .collect()
}

impl super::App {
    /// Mods & Patches with its own game picker: pick a game here, and the
    /// page opens each thing for that game directly. The library is the one
    /// already in memory; nothing is read from disk to draw this.
    pub(super) fn mods_patches_page(&mut self, ui: &mut egui::Ui) {
        let mut go = None;
        // A game picked on another page: what was typed here is stale.
        let mut seen = self.tools.mods_patches.seen;
        if self.selected_game_changed(&mut seen) {
            self.tools.mods_patches.search.clear();
        }
        self.tools.mods_patches.seen = seen;
        let picked = self
            .selected_game()
            .and_then(|id| self.library.game(id).cloned());
        ui.strong(if picked.is_some() {
            "Change to another game"
        } else {
            "Which game do you want to change?"
        });
        ui.add(
            egui::TextEdit::singleline(&mut self.tools.mods_patches.search)
                .hint_text("Type part of a game's name…")
                .desired_width(420.0),
        );
        let offered = offered(
            self.library
                .games
                .iter()
                .map(|game| (game.archive.id, game.title.as_str(), game.search.as_str())),
            &self.tools.mods_patches.search,
        );
        if offered.is_empty() && !self.tools.mods_patches.search.trim().is_empty() {
            ui.label("No game of yours has that name.");
        }
        let mut chosen = None;
        for id in offered {
            let Some(game) = self.library.game(id) else {
                continue;
            };
            let label = format!("{} · {}", game.shown_title(), game.platform);
            if ui.button(label).clicked() {
                self.tools.mods_patches.search.clear();
                chosen = Some(id);
            }
        }
        if let Some(id) = chosen {
            self.select_game(id);
        }
        ui.add_space(10.0);
        if let Some(game) = &picked {
            let id = game.archive.id;
            ui.heading(format!("{} · {}", game.shown_title(), game.platform));
            ui.horizontal_wrapped(|ui| {
                if ui
                    .button("Everything for this game: installed, available and enhancements")
                    .clicked()
                {
                    go = Some(Route::Task {
                        section: Section::Mods,
                        game: id,
                    });
                }
                // The workshop's view of the game holds the one door that
                // applies a patch file: it inspects the file first and
                // writes a patched copy, never the original.
                if ui
                    .button("Apply a patch file to this game")
                    .on_hover_text(
                        "Opens this game's view; choose the patch under \"Inspect a mod package\". The patch goes onto a copy and your file is only read.",
                    )
                    .clicked()
                {
                    go = Some(Route::Task {
                        section: Section::Mods,
                        game: id,
                    });
                }
            });
            ui.add_space(12.0);
        }
        let platform = picked.as_ref().map(|game| game.platform.as_str());
        if let Some(route) = show(ui, platform) {
            go = Some(route);
        }
        if let Some(route) = go {
            let route = super::tool_pages::mods_hub_route(route, self.active_game);
            self.go(route);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_trusted_places_are_https_links_with_a_plain_reason_and_rule() {
        let places = places();
        assert!(
            places.len() >= 5,
            "the data file must parse and not be empty"
        );
        for (i, a) in places.iter().enumerate() {
            assert!(a.url.starts_with("https://"), "{}", a.url);
            assert!(!a.good_for.is_empty() && !a.rules.is_empty() && !a.name.is_empty());
            for b in &places[i + 1..] {
                assert_ne!(a.name, b.name);
                assert_ne!(a.url, b.url);
            }
        }
        assert!(places.iter().any(|p| p.name == "ROMhacking.net"));
        // No place that hands out games, and none on the research list's
        // "never automated" rows.
        for p in &places {
            let host = p.url.to_ascii_lowercase();
            for banned in ["archive.org", "vimm", "discord", "dropbox", "romsmania"] {
                assert!(!host.contains(banned), "{host}");
            }
        }
    }

    #[test]
    fn the_places_list_makes_no_network_call() {
        // The page is links only: its source names no HTTP client or socket.
        let src = include_str!("mods_patches.rs");
        let code = src.split("#[cfg(test)]").next().unwrap();
        for needle in [
            ["u", "req"].concat(),
            ["http", "_agent"].concat(),
            ["req", "west"].concat(),
            ["Tcp", "Stream"].concat(),
            ["Managed", "SourceTransport"].concat(),
        ] {
            assert!(
                !code.contains(&needle),
                "network symbol {needle} in the page"
            );
        }
        // Opening a link is the one outward action, and it is the browser's.
        assert!(code.contains("open_url"));
    }

    #[test]
    fn the_amiga_door_shows_only_without_a_game_or_for_an_amiga_game() {
        let amiga = |cards: Vec<Card>| {
            cards
                .iter()
                .any(|card| card.route == Route::Tool(ToolPage::WhdloadOptions))
        };
        assert!(amiga(cards_for(None)));
        assert!(amiga(cards_for(Some("Commodore Amiga"))));
        assert!(!amiga(cards_for(Some("Sony PlayStation 2"))));
        assert_eq!(
            cards_for(Some("Sony PlayStation 2")).len(),
            cards().len() - 1
        );
    }

    #[test]
    fn the_picker_offers_nothing_until_typed_and_the_typed_start_first() {
        let games = [
            (1, "Super Mario World", "super mario world"),
            (2, "Mario Kart", "mario kart"),
            (3, "Tetris", "tetris"),
        ];
        assert!(offered(games.into_iter(), "  ").is_empty());
        assert_eq!(offered(games.into_iter(), "mario"), [2, 1]);
        assert_eq!(offered(games.into_iter(), "World Mario"), [1]);
        assert!(offered(games.into_iter(), "zelda").is_empty());
    }

    #[test]
    fn every_card_is_plain_and_distinct() {
        let cards = cards();
        for item in &cards {
            assert!(!item.title.is_empty() && !item.line.is_empty() && !item.button.is_empty());
        }
        for (i, a) in cards.iter().enumerate() {
            for b in &cards[i + 1..] {
                assert_ne!(a.title, b.title);
            }
        }
    }
}
