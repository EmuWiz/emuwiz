//! Graphics & Enhancements: where picture styles, shaders and display
//! options are found. The styles themselves are chosen per game, in Game
//! Details, by the one shared panel; this page explains that, shows which
//! installed emulators support them, and holds the display options that are
//! not tied to one game. It changes nothing by itself.

use eframe::egui;

use super::App;
use super::emulator_centre::{EmulatorTile, PRESET_EMULATORS, tiles};
use super::routes::{Route, Section};
use crate::ui::page_kit::{self, Chip, status_chip};

/// What each styled emulator offers, in a player's words.
fn offers(id: &str) -> &'static str {
    match id {
        "retroarch" => "Shaders and CRT looks for classic systems, with a preview.",
        "fs-uae" => "Amiga picture styles, with a preview.",
        "mame" => "Arcade and Neo Geo screen styles, added only while the game runs.",
        "pcsx2" => "PlayStation 2 looks, with a preview of exactly which settings change.",
        _ => "Picture styles.",
    }
}

/// The styled emulators in a stable order, each with its tile if known.
fn styled(all: &[EmulatorTile]) -> Vec<(String, Option<&EmulatorTile>)> {
    PRESET_EMULATORS
        .iter()
        .map(|id| {
            let tile = all.iter().find(|t| t.id.to_lowercase() == *id);
            let name = tile.map_or_else(
                || super::emulator_centre::display_name(id),
                |t| t.name.clone(),
            );
            (name, tile)
        })
        .collect()
}

impl App {
    pub(super) fn graphics_page(&mut self, ui: &mut egui::Ui) {
        let mut go: Option<Route> = None;
        let all = self
            .environment
            .as_ref()
            .map(|environment| tiles(&environment.lifecycle, &environment.play_states))
            .unwrap_or_default();
        ui.label(
            egui::RichText::new(
                "Make your games look the way you like: choose a game, pick a style, see what will change, play, and Undo if you prefer the old look. Your saves and your own emulator choices are kept.",
            )
            .size(page_kit::BODY),
        );
        ui.add_space(page_kit::GAP);

        page_kit::card_frame(ui, |ui| {
            ui.label(
                egui::RichText::new("Picture styles")
                    .size(page_kit::H3)
                    .strong(),
            );
            ui.label(
                egui::RichText::new(
                    "Styles are chosen per game: in Game Library, pick a game and scroll down the right-hand panel to \"Picture, performance and audio\". PlayStation 2 widescreen and frame-rate patches are just above it, under \"Enhancements\". Nothing changes until you press Apply.",
                )
                .size(page_kit::BODY),
            );
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                if page_kit::primary_button(ui, "Choose a game").clicked() {
                    go = Some(Route::BrowsePlay);
                }
                if page_kit::secondary_button(ui, "Mods and patches").clicked() {
                    go = Some(Route::Section(Section::Mods));
                }
            });
        });
        ui.add_space(page_kit::GAP);

        page_kit::section_title(ui, "Emulators with picture styles");
        let list = styled(&all);
        page_kit::card_grid(ui, "graphics_emulators", 380.0, list.len(), |ui, index| {
            let (name, tile) = &list[index];
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new(name).size(page_kit::H3).strong());
                match tile {
                    Some(t) if t.status.is_installed() => {
                        status_chip(ui, "Installed", Chip::Good);
                    }
                    _ => {
                        status_chip(ui, "Not installed", Chip::Neutral);
                    }
                }
            });
            let id = PRESET_EMULATORS[index];
            ui.label(egui::RichText::new(offers(id)).size(page_kit::BODY));
            if page_kit::secondary_button(ui, "Open in Emulators").clicked() {
                go = Some(Route::Section(Section::EmulatorsFamily));
            }
        });

        ui.add_space(page_kit::GAP);
        page_kit::card_frame(ui, |ui| {
            ui.label(
                egui::RichText::new("Amiga display (Amiberry floppy games)")
                    .size(page_kit::H3)
                    .strong(),
            );
            ui.label(
                egui::RichText::new(
                    "Used when EmuWiz starts an Amiga floppy game in Amiberry. Your Amiberry profile is never changed; the choice applies only to that game's private session.",
                )
                .size(page_kit::BODY),
            );
            if super::amiga_display::controls(ui, &mut self.amiga_display) {
                self.preferences_dirty = Some(std::time::Instant::now());
            }
        });

        if let Some(route) = go {
            self.go(route);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_styled_emulator_is_listed_even_before_it_is_found() {
        let list = styled(&[]);
        assert_eq!(list.len(), PRESET_EMULATORS.len());
        assert_eq!(list[0].0, "RetroArch");
        assert!(list.iter().all(|(_, tile)| tile.is_none()));
    }

    #[test]
    fn each_styled_emulator_has_a_plain_description() {
        for id in PRESET_EMULATORS {
            assert_ne!(offers(id), "Picture styles.", "{id} needs its own line");
        }
    }

    #[test]
    fn mame_and_pcsx2_are_listed_because_their_game_panels_exist() {
        let names: Vec<String> = styled(&[]).into_iter().map(|(name, _)| name).collect();
        assert!(names.contains(&"MAME".to_string()), "{names:?}");
        assert!(names.contains(&"PCSX2".to_string()), "{names:?}");
    }
}
