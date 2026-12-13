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
            line: "Sharp pixels or a CRT look live in Graphics & Enhancements. For PlayStation 2 widescreen and frame-rate patches, pick the game in Browse & Play and scroll down the right-hand panel to Enhancements.",
            button: "Open Graphics & Enhancements",
            route: Route::Tool(ToolPage::Graphics),
            limit: "",
        },
    ]
}

pub(super) fn show(ui: &mut egui::Ui) -> Option<Route> {
    grid(ui, "mods-patches-cards", &cards())
}

#[cfg(test)]
mod tests {
    use super::*;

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
