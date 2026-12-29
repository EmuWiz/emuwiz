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
            title: "Patch or translate a game",
            icon: NavIcon::Swap,
            line: "Apply an IPS or BPS patch, such as a fan translation, to a copy of a game. Your original file is only read.",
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
            line: "Sharp pixels or a CRT look live in Graphics. For PlayStation 2 widescreen and frame-rate patches, pick the game in Game Library and scroll down the right-hand panel to Enhancements.",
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

pub(super) fn show(ui: &mut egui::Ui) -> Option<Route> {
    let route = grid(ui, "mods-patches-cards", &cards());
    let places = show_places(ui);
    route.or(places)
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
