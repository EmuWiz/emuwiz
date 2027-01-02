//! Everything that can change one picked game, together on its Mods page:
//! which version the game is, its enhancements, and its cheats and trainers.
//!
//! Each part is the one its own page already shows, with its own preview,
//! switches and Undo; nothing here writes a file. Packages, recorded changes
//! and conflicts follow below it, in the workshop.

use eframe::egui;

use super::library::Game;
use super::routes::{Route, Section};
use crate::ui::page_kit::{self, Chip};
use crate::ui::theme;

/// How well a change is known to fit the game in hand. It says nothing about
/// what the change does once the game runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fit {
    /// Matched by the game's own ID or checksum.
    ThisVersion,
    /// A short checksum agrees, or would after a header is taken off.
    Likely,
    /// A general setting, or a match that was not proven.
    Experimental,
    /// Nothing says which version it is for.
    Unknown,
    /// Made for another game or another version of it.
    OtherVersion,
}

impl Fit {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::ThisVersion => "Made for this version",
            Self::Likely => "Probably made for this version",
            Self::Experimental => "Experimental: not tested with this game",
            Self::Unknown => "Not known if it fits this version",
            Self::OtherVersion => "Not made for this version",
        }
    }

    pub(crate) fn chip(self, ui: &mut egui::Ui) {
        let tone = match self {
            Self::ThisVersion => Chip::Good,
            Self::Likely | Self::Experimental | Self::Unknown => Chip::Attention,
            Self::OtherVersion => Chip::Problem,
        };
        page_kit::status_chip(ui, self.label(), tone);
    }
}

/// What is known of the exact version of the game in hand.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Version {
    /// The full name, with region and revision as the library holds them.
    pub(super) name: String,
    /// The ID the game itself carries, when it was read and is current.
    pub(super) game_id: Option<String>,
    pub(super) in_catalogue: bool,
}

impl Version {
    pub(super) fn of(game: &Game) -> Self {
        Self {
            name: game.title_to_read().to_string(),
            game_id: super::mods::selected_identity(Some(game)),
            in_catalogue: game.dat_exact.is_some(),
        }
    }

    pub(super) fn line(&self) -> &'static str {
        match (self.in_catalogue, self.game_id.is_some()) {
            (true, _) => {
                "This is an exact match with a game catalogue, so changes made for it can be told from changes made for another version."
            }
            (false, true) => {
                "The game's own ID was read from it. It was not matched with a game catalogue, so it may be a changed copy."
            }
            (false, false) => {
                "EmuWiz does not know which version this is yet. A patch made for another region or revision may not work with it."
            }
        }
    }
}

fn version_card(ui: &mut egui::Ui, game: &Game) -> Option<Route> {
    let version = Version::of(game);
    let mut go = None;
    super::game_detail_blue::side_card(ui, "Your version of the game", |ui| {
        ui.add(egui::Label::new(egui::RichText::new(&version.name).strong()).wrap());
        if let Some(id) = &version.game_id {
            ui.label(format!("Game ID: {id}"));
        }
        ui.label(version.line());
        if !version.in_catalogue && ui.button("Check this game now").clicked() {
            go = Some(Route::ReviewIdentity(game.archive.id));
        }
    });
    go
}

/// What the page says where a system has no enhancement EmuWiz can switch.
const NO_SWITCHES: &str =
    "EmuWiz has no widescreen or frame-rate switch for this system's emulators yet.";
/// PS3 games have these in RPCS3's own patch list, on the next view.
const RPCS3_PATCHES: &str = "For PS3 games, frame-rate, widescreen and similar changes are RPCS3's own patches. Which ones exist depends on the game.";
const NOTHING_INSTALLED: &str = "No emulator installed here offers a picture or widescreen setting EmuWiz can switch for this game.";

impl super::App {
    /// The picked game's version, enhancements, cheats and trainers.
    pub(super) fn everything_for_game(&mut self, ui: &mut egui::Ui, game: &Game) {
        if let Some(route) = version_card(ui, game) {
            self.go(route);
        }
        let own_patches = super::enhancements_panel::applies_to_platform(&game.platform);
        if own_patches {
            super::game_detail_blue::side_card(ui, "", |ui| {
                super::enhancements_panel::show_in_place(
                    ui,
                    &mut self.enhancements,
                    game.archive.id,
                    &game.archive.absolute_path,
                    &game.title,
                );
            });
        }
        self.game_enhancements.show(ui, game);
        if !own_patches {
            use super::game_enhancements_card::Offer;
            let line = match self.game_enhancements.offer() {
                Offer::Shown => None,
                Offer::Looking => Some("Looking for picture and widescreen settings…"),
                Offer::NoneInstalled => Some(NOTHING_INSTALLED),
                Offer::NotForSystem => Some(NO_SWITCHES),
            };
            if let Some(line) = line {
                let ps3 = super::mods::is_ps3(game);
                super::game_detail_blue::side_card(ui, "Graphics and enhancements", |ui| {
                    if ps3 {
                        ui.label(RPCS3_PATCHES);
                        if ui.button("Show RPCS3 patches").clicked() {
                            self.mods.select_activation();
                        }
                    } else {
                        ui.label(line);
                    }
                });
            }
        }
        super::game_detail_blue::side_card(ui, "Cheats and trainers", |ui| {
            self.detail_cheats(ui, game);
            self.classic_trainers.show(ui, game);
        });
        ui.add_space(theme::SPACE_SM);
    }

    /// The page of one game's changes, on its one view.
    pub(super) fn open_changes_for(&mut self, game: i64) {
        self.mods.open_game_view();
        self.go(Route::Task {
            section: Section::Mods,
            game,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(in_catalogue: bool, game_id: Option<&str>) -> Version {
        Version {
            name: "Sample Game (Europe) (Rev 1)".into(),
            game_id: game_id.map(Into::into),
            in_catalogue,
        }
    }

    #[test]
    fn a_version_is_known_by_catalogue_or_by_its_own_id_and_says_which() {
        assert!(version(true, None).line().contains("exact match"));
        assert!(
            version(false, Some("SLES-00001"))
                .line()
                .contains("not matched")
        );
        assert!(version(false, None).line().contains("does not know"));
    }

    #[test]
    fn the_two_kinds_of_fit_never_read_alike() {
        assert!(Fit::Experimental.label().contains("not tested"));
        assert!(!Fit::ThisVersion.label().contains("tested"));
    }
}
