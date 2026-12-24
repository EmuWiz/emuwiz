//! What's New: the features added since the build the person last installed,
//! as large cards that each open the feature directly.
//!
//! The list is content only: every card points at an existing route, so a
//! card can never reach anything the sidebar could not. Add a card here when
//! a feature a player can see is merged; drop the oldest when it is no longer
//! new.

use eframe::egui::{self, RichText};

use super::nav_groups::{NavIcon, paint_icon};
use super::routes::{Route, Section, ToolPage};
use crate::ui::page_kit;

/// One new feature: what it is in a plain sentence, and where it opens.
pub(super) struct Card {
    pub title: &'static str,
    pub icon: NavIcon,
    pub line: &'static str,
    pub button: &'static str,
    pub route: Route,
    /// A known limit, shown under the card in plain words. Empty when there is none worth saying.
    pub limit: &'static str,
}

/// One entry in front: the card, and where to find the feature.
pub(super) struct Entry {
    pub card: Card,
    /// The page and button to look for, in the words on the screen.
    pub find: &'static str,
    /// A screenshot of the feature working in the window (PNG bytes), when there is one.
    pub picture: Option<&'static [u8]>,
}

/// What is new in dev.10.6, at most eight, newest first. Add an entry only
/// when the feature is merged and was seen working in the window.
pub(super) fn entries() -> Vec<Entry> {
    vec![
        Entry {
            card: Card {
                title: "Identify Games asks only real questions",
                icon: NavIcon::Tag,
                line: "Only a game that two titles share, or a folder whose system is unknown, is called a decision. You answer once per folder, so the number you see is the work that is left.",
                button: "Open Identify Games",
                route: Route::Section(Section::Check),
                limit: "",
            },
            find: "Identify Games, then Check my games.",
            picture: None,
        },
        Entry {
            card: Card {
                title: "One page for your game lists",
                icon: NavIcon::Book,
                line: "DAT Management shows one set of numbers and says in plain words what each list does. Only Check for updates installs anything, so the other buttons only look or read.",
                button: "Open DAT Management",
                route: Route::Section(Section::Dat),
                limit: "",
            },
            find: "DAT Management, then Check for updates.",
            picture: None,
        },
        Entry {
            card: Card {
                title: "Each game says if it is checked",
                icon: NavIcon::Magnifier,
                line: "A game's page now says whether it is checked against a game list, and which step is missing. A game that is already verified is never asked for a list.",
                button: "Open your games",
                route: Route::Section(Section::Games),
                limit: "A game list covers only the systems it was made for.",
            },
            find: "Game Library, open a game, then the Catalogue check line.",
            picture: None,
        },
        Entry {
            card: Card {
                title: "Choose which save to use",
                icon: NavIcon::Undo,
                line: "When a Super Nintendo game has several saves, EmuWiz shows the date of each one's progress and marks the newest only when that is certain. Nothing starts until you choose.",
                button: "Open Saves & States",
                route: Route::Section(Section::Saves),
                limit: "A copy made before this build has no date, so it is never marked newest.",
            },
            find: "Game Library, open a Super Nintendo game and press Play.",
            picture: None,
        },
        Entry {
            card: Card {
                title: "RetroArch settings come back after a restart",
                icon: NavIcon::Wrench,
                line: "If EmuWiz closes while RetroArch is open, your RetroArch settings are saved back afterwards. Anything you changed meanwhile is kept, and you are asked before anything is replaced.",
                button: "Open Activity",
                route: Route::Section(Section::Activity),
                limit: "",
            },
            find: "Home or Activity, where settings that are waiting are shown.",
            picture: None,
        },
        Entry {
            card: Card {
                title: "Controller pages for PlayStation 1 and 2",
                icon: NavIcon::Controller,
                line: "See which controller PCSX2 or DuckStation is set up for and what each button does. Preview a known-good setup, apply it, and Undo it.",
                button: "Open your games",
                route: Route::Section(Section::Games),
                limit: "The settings belong to the emulator and are shared by every game in it. EmuWiz cannot tell which physical pad is which number.",
            },
            find: "Game Library, open a PlayStation 1 or 2 game, then the Controller section.",
            picture: None,
        },
        Entry {
            card: Card {
                title: "PCSX2 and its BIOS",
                icon: NavIcon::Disk,
                line: "EmuWiz uses the BIOS folder you chose in PCSX2, and says so when PCSX2 will pick a BIOS by itself.",
                button: "Open your games",
                route: Route::Section(Section::Games),
                limit: "",
            },
            find: "Game Library, open a PlayStation 2 game and open the \"Can I play it?\" section.",
            picture: None,
        },
        Entry {
            card: Card {
                title: "Patch a Saturn game from a ZIP",
                icon: NavIcon::Puzzle,
                line: "Apply a patch to a Saturn game that is in a ZIP. EmuWiz patches a copy, you can Play it, and Undo puts things back.",
                button: "Open Mods & Patches",
                route: Route::Section(Section::Mods),
                limit: "",
            },
            find: "Mods & Patches, then pick the Saturn game and the patch.",
            picture: None,
        },
    ]
}

/// One line each. Only changes a player can notice.
pub(super) fn smaller_improvements() -> &'static [&'static str] {
    &[
        "A game whose file is missing is no longer counted as ready to play.",
        "Snes9x cheat files can be imported, including older ones.",
        "Game names with a release number are now recognised.",
        "Pressing Reset or Remove on a DOS game no longer makes EmuWiz stop responding.",
        "When a game waits or cannot start, EmuWiz says why and shows the button that fixes it.",
        "The Details of a game stay in view when you open them.",
    ]
}

/// Limits, plainly.
pub(super) fn what_to_know() -> &'static [&'static str] {
    &[
        "Nothing here changes your game files. Everything that changes a setting or a copy can be undone.",
    ]
}

/// The dev.10.5 cards, kept under "Earlier" now that dev.10.6 is in front.
pub(super) fn earlier_cards() -> Vec<Card> {
    vec![
        Card {
            title: "Research a game's hidden features",
            icon: NavIcon::Magnifier,
            line: "Ask an AI model that you run yourself to look for hidden menus and debug features in a disposable copy of a game.",
            button: "Open Research Centre",
            route: Route::Tool(ToolPage::ResearchCentre),
            limit: "Needs a model server you run yourself. Mega Drive games only for now. Nothing changes your game, and anything found is saved turned off.",
        },
        Card {
            title: "ROSETTA Museum",
            icon: NavIcon::Book,
            line: "Read what is known about a game's hidden content, with the evidence and the emulator limits beside each entry.",
            button: "Open ROSETTA Museum",
            route: Route::Tool(ToolPage::RosettaMuseum),
            limit: "A finding is shown only for the exact game file it was checked on; unproven ones are marked and never applied.",
        },
        Card {
            title: "Identify and organise your games",
            icon: NavIcon::Tag,
            line: "Redesigned pages to identify games, detect which system a folder is for, and organise your library.",
            button: "Open Identify Games",
            route: Route::Section(Section::Check),
            limit: "",
        },
        Card {
            title: "Make your own save editor",
            icon: NavIcon::Disk,
            line: "Give EmuWiz a few copies of a save and it works out where the values are, so you can edit lives, gold or items in a game that has no editor.",
            button: "Open Save Editor",
            route: Route::Tool(ToolPage::SaveEditor),
            limit: "",
        },
        Card {
            title: "PS2 cheats that keep your progress",
            icon: NavIcon::Sparkle,
            line: "Find and change values in a PlayStation 2 game and keep the result when you stop playing.",
            button: "Open Mods & Patches",
            route: Route::Section(Section::Mods),
            limit: "",
        },
        Card {
            title: "Flatpak emulators just launch",
            icon: NavIcon::Box,
            line: "Emulators installed as Flatpaks start from Play, and multi-disc games open on the right disc.",
            button: "Choose a game to play",
            route: Route::Section(Section::Launch),
            limit: "",
        },
        Card {
            title: "Fix broken links in your library",
            icon: NavIcon::Wrench,
            line: "When games were moved, links to them stop working. EmuWiz finds the files and repairs the links, with Undo.",
            button: "Open Setup & Doctor",
            route: Route::Section(Section::Setup),
            limit: "",
        },
        Card {
            title: "More emulators built in",
            icon: NavIcon::Controller,
            line: "Mesen, Hatari, Atari800, Caprice32 and Amiberry now work from EmuWiz like the others.",
            button: "See your emulators",
            route: Route::Section(Section::Emulators),
            limit: "",
        },
        Card {
            title: "Snes9x restore points",
            icon: NavIcon::Undo,
            line: "Go back to an earlier save of a Super Nintendo game. EmuWiz keeps the last ten by default.",
            button: "Open Saves & States",
            route: Route::Section(Section::Saves),
            limit: "",
        },
        Card {
            title: "Safer saves in RetroArch",
            icon: NavIcon::Card,
            line: "EmuWiz asks before an older save replaces a newer one, and every restore can be undone.",
            button: "Open Saves & States",
            route: Route::Section(Section::Saves),
            limit: "",
        },
        Card {
            title: "Amiga picture styles",
            icon: NavIcon::Palette,
            line: "Choose how an Amiga game looks, such as sharp pixels or a CRT screen.",
            button: "Open Graphics",
            route: Route::Tool(ToolPage::ProfileSettings),
            limit: "",
        },
        Card {
            title: "Saturn patches and disc files",
            icon: NavIcon::Puzzle,
            line: "Apply a patch to a Saturn game or swap a disc file, keeping the original and an Undo.",
            button: "Open Mods & Patches",
            route: Route::Section(Section::Mods),
            limit: "",
        },
        Card {
            title: "Play history",
            icon: NavIcon::Clock,
            line: "See what you played and when. It stays on your computer, and you can turn it off or clear it.",
            button: "Open Settings",
            route: Route::Section(Section::Settings),
            limit: "",
        },
        Card {
            title: "Artwork and details found for you",
            icon: NavIcon::Picture,
            line: "Covers and game information come from several sources, in the order you prefer.",
            button: "Open Artwork",
            route: Route::Section(Section::Artwork),
            limit: "",
        },
        Card {
            title: "Smaller GameCube and Wii games",
            icon: NavIcon::Stack,
            line: "Turn a game into a smaller file that is checked to be identical, with Undo.",
            button: "Open Storage",
            route: Route::Section(Section::Storage),
            limit: "",
        },
        Card {
            title: "Game lists update themselves",
            icon: NavIcon::Book,
            line: "The lists EmuWiz uses to recognise your games refresh in the background.",
            button: "Open DAT Catalogues",
            route: Route::Section(Section::Dat),
            limit: "",
        },
    ]
}

/// The card on Home that leads to the page. True when its button is pressed.
pub(super) fn home_card(ui: &mut egui::Ui) -> bool {
    let mut open = false;
    page_kit::card_frame(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.vertical(|ui| {
                ui.label(
                    RichText::new("New in this build")
                        .size(page_kit::H2)
                        .strong(),
                );
                ui.label(
                    RichText::new(format!(
                        "{} new things to try, from clearer game checks to choosing the right save.",
                        entries().len()
                    ))
                    .size(page_kit::BODY),
                );
            });
            open = page_kit::primary_button(ui, "See what's new").clicked();
        });
    });
    ui.add_space(page_kit::GAP);
    open
}

/// The page: dev.10.6 in front, then smaller changes, what to know, and the
/// earlier build. Returns the route of the button that was pressed.
pub(super) fn show(ui: &mut egui::Ui) -> Option<Route> {
    let mut open = None;
    ui.label(RichText::new("New in dev.10.6").size(page_kit::H2).strong());
    let items = entries();
    page_kit::card_grid(ui, "whats-new-front", 380.0, items.len(), |ui, index| {
        let item = &items[index];
        if let Some(bytes) = item.picture {
            show_picture(ui, item.card.title, bytes);
        }
        if card_body(ui, &item.card, item.find) {
            open = Some(item.card.route.clone());
        }
    });
    ui.add_space(page_kit::GAP);
    ui.label(
        RichText::new("Smaller improvements")
            .size(page_kit::H3)
            .strong(),
    );
    for line in smaller_improvements() {
        ui.label(RichText::new(format!("• {line}")).size(page_kit::BODY));
    }
    ui.add_space(page_kit::GAP);
    ui.label(RichText::new("What to know").size(page_kit::H3).strong());
    for line in what_to_know() {
        ui.label(RichText::new(format!("• {line}")).size(page_kit::BODY));
    }
    ui.add_space(page_kit::GAP);
    egui::CollapsingHeader::new(RichText::new("Earlier: dev.10.5").size(page_kit::H3))
        .id_salt("whats-new-earlier")
        .show(ui, |ui| {
            if let Some(route) = grid(ui, "whats-new-cards", &earlier_cards()) {
                open = Some(route);
            }
        });
    open
}

/// A screenshot of the feature, decoded once and kept as a texture.
fn show_picture(ui: &mut egui::Ui, name: &str, bytes: &'static [u8]) {
    let id = egui::Id::new(("whats-new-picture", name));
    let texture: Option<egui::TextureHandle> = ui.ctx().data_mut(|d| d.get_temp(id));
    let texture = texture.or_else(|| {
        let rgba = image::load_from_memory(bytes).ok()?.to_rgba8();
        let image = egui::ColorImage::from_rgba_unmultiplied(
            [rgba.width() as usize, rgba.height() as usize],
            rgba.as_raw(),
        );
        let handle = ui.ctx().load_texture(
            format!("whats-new-{name}"),
            image,
            egui::TextureOptions::LINEAR,
        );
        ui.ctx().data_mut(|d| d.insert_temp(id, handle.clone()));
        Some(handle)
    });
    if let Some(texture) = texture {
        let width = ui.available_width().min(520.0);
        let height = width * texture.size()[1] as f32 / texture.size()[0] as f32;
        ui.add(egui::Image::new((texture.id(), egui::vec2(width, height))));
    }
}

/// One card: icon and title, the sentence, where to find it, its limit and
/// its button. True when the button was pressed.
fn card_body(ui: &mut egui::Ui, item: &Card, find: &str) -> bool {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(34.0, 34.0), egui::Sense::hover());
        paint_icon(
            ui.painter(),
            item.icon,
            rect,
            crate::ui::theme::blue::ACCENT,
        );
        ui.label(RichText::new(item.title).size(page_kit::H3).strong());
    });
    ui.label(RichText::new(item.line).size(page_kit::BODY));
    if !find.is_empty() {
        ui.label(
            RichText::new(format!("Where: {find}"))
                .size(page_kit::SMALL)
                .color(crate::ui::theme::blue::SECONDARY_TEXT),
        );
    }
    if !item.limit.is_empty() {
        ui.label(
            RichText::new(format!("Limit: {}", item.limit))
                .size(page_kit::SMALL)
                .color(crate::ui::theme::blue::SECONDARY_TEXT),
        );
    }
    ui.add_space(8.0);
    page_kit::secondary_button(ui, item.button).clicked()
}

/// Large cards in a grid, each with an icon, one sentence and a button.
/// Returns the route of the button pressed. Shared by pages made of cards.
pub(super) fn grid(ui: &mut egui::Ui, id: &str, cards: &[Card]) -> Option<Route> {
    let mut open = None;
    page_kit::card_grid(ui, id, 380.0, cards.len(), |ui, index| {
        let item = &cards[index];
        if card_body(ui, item, "") {
            open = Some(item.route.clone());
        }
    });
    open
}

#[cfg(test)]
mod tests {
    use super::*;

    const JARGON: [&str; 8] = [
        "CHD", "SHA", "journal", "schema", "hash", "PR #", "#1", "worker",
    ];

    fn plain(label: &str, text: &str) {
        for jargon in JARGON {
            assert!(
                !text.contains(jargon),
                "{label}: plain words only ({jargon})"
            );
        }
    }

    #[test]
    fn the_front_is_short_plain_and_says_where_to_look() {
        let items = entries();
        assert!(items.len() <= 8, "at most eight in front");
        for entry in &items {
            let card = &entry.card;
            assert!(!card.title.is_empty() && !card.button.is_empty());
            assert!(card.line.ends_with('.'), "{}: one sentence", card.title);
            assert!(card.line.len() <= 190, "{}: keep it short", card.title);
            assert!(card.limit.len() <= 190, "{}: short limit", card.title);
            assert!(
                !entry.find.is_empty(),
                "{}: says where to find it",
                card.title
            );
            assert!(
                entry.find.ends_with('.'),
                "{}: find is a sentence",
                card.title
            );
            for text in [card.title, card.line, card.limit, entry.find] {
                plain(card.title, text);
            }
            assert!(
                !card.line.to_lowercase().contains("fast")
                    && !card.title.to_lowercase().contains("fast"),
                "{}: no speed claim that was not measured",
                card.title
            );
        }
        let mut titles: Vec<_> = items.iter().map(|e| e.card.title).collect();
        titles.sort_unstable();
        titles.dedup();
        assert_eq!(titles.len(), items.len(), "no two entries share a title");
    }

    #[test]
    fn smaller_improvements_and_limits_are_one_plain_line_each() {
        for line in smaller_improvements().iter().chain(what_to_know()) {
            assert!(line.ends_with('.') && line.len() <= 200, "{line}");
            plain("line", line);
        }
        assert!(!what_to_know().is_empty());
    }

    #[test]
    fn every_earlier_card_is_still_plain_and_distinct() {
        let cards = earlier_cards();
        for item in &cards {
            assert!(!item.title.is_empty() && !item.button.is_empty());
            assert!(item.line.ends_with('.'), "{}: one sentence", item.title);
            assert!(item.line.len() <= 170, "{}: keep it short", item.title);
            for text in [item.title, item.line, item.limit] {
                plain(item.title, text);
            }
        }
        let mut titles: Vec<_> = cards.iter().map(|c| c.title).collect();
        titles.sort_unstable();
        titles.dedup();
        assert_eq!(titles.len(), cards.len(), "no two cards share a title");
    }
}
