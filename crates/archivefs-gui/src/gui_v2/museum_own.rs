//! The Museum's "Your own discoveries": the games in the library that have
//! cheats saved on this computer, kept apart from the Museum's exhibits.
//!
//! Nothing is discovered or verified here. The section reads the count the
//! Cheats Centre already keeps (made away from the drawing thread) and says
//! how far each game's cheats were proved, in the words the Cheats Centre and
//! the Research Centre use: "Confirmed by you" for a cheat the person saw
//! change the game, "Experimental (not verified)" for every other one. Neither
//! is ever called verified: that word belongs to the Museum's own list.

use eframe::egui;

use super::{
    App,
    nav_groups::{NavIcon, paint_icon},
    routes::{Route, Section},
};
use crate::ui::{neon, page_kit as kit};

/// The words shared with the Cheats Centre and the Research Centre.
pub(super) const CONFIRMED_BY_YOU: &str = "Confirmed by you";
pub(super) const EXPERIMENTAL: &str = "Experimental (not verified)";

/// The most games listed under each heading; the rest are one button away.
const MAX_ROWS: usize = 6;

/// One library game with saved cheats: its id, how many cheats are saved and
/// how many of those the person saw working.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Own {
    pub(super) game: i64,
    pub(super) cheats: usize,
    pub(super) confirmed: usize,
}

/// Games with at least one cheat the person saw working, then the games whose
/// cheats are all still experimental. The order within each is kept.
pub(super) fn grouped(own: &[Own]) -> (Vec<Own>, Vec<Own>) {
    own.iter().copied().partition(|game| game.confirmed > 0)
}

/// What one row says about its game's cheats. A game under "Confirmed by you"
/// can still hold experimental cheats, so the row counts both.
pub(super) fn row_words(own: Own) -> String {
    let cheats = if own.cheats == 1 {
        "1 cheat".to_owned()
    } else {
        format!("{} cheats", own.cheats)
    };
    match (own.confirmed, own.cheats.saturating_sub(own.confirmed)) {
        (0, _) => format!("{cheats} saved, none confirmed by you yet"),
        (_, 0) => format!("{cheats} saved, all confirmed by you"),
        (confirmed, rest) => {
            format!("{cheats} saved: {confirmed} confirmed by you, {rest} experimental")
        }
    }
}

fn small(ui: &mut egui::Ui, text: impl Into<String>) {
    ui.add(egui::Label::new(egui::RichText::new(text.into()).size(kit::SMALL)).wrap());
}

impl App {
    /// The open game's way from the Museum to the Research Centre: the same
    /// button Game Details has, so an exhibit is never a dead end.
    pub(super) fn museum_investigate_link(&mut self, ui: &mut egui::Ui) {
        let Some(game) =
            (self.cheats_centre.known.museum_game()).and_then(|id| self.library.game(id).cloned())
        else {
            return;
        };
        // The game whose exhibits are open is the selected game elsewhere too.
        self.select_game(game.archive.id);
        ui.horizontal_wrapped(|ui| {
            small(
                ui,
                format!("Want to look for more in {}?", game.shown_title()),
            );
            self.detail_investigate_link(ui, &game);
        });
        ui.add_space(kit::GAP);
    }

    /// The games with saved cheats, in two groups, each with a way to its cheats.
    pub(super) fn museum_own_discoveries(&mut self, ui: &mut egui::Ui) {
        // One game's exhibits are open: the page is about that game.
        if self.cheats_centre.known.museum_game().is_some() {
            return;
        }
        let library = self.library.clone();
        self.cheats_centre.count_saved(ui.ctx(), &library);
        neon::section_heading(
            ui,
            Some(&|p, r, _| paint_icon(p, NavIcon::Sparkle, r, neon::GOLD)),
            "Your own discoveries",
            false,
        );
        small(
            ui,
            "Cheats saved on this computer for games in your library. They are your own finds and \
             are kept apart from the Museum's exhibits below.",
        );
        ui.add_space(6.0);
        let own = match self.cheats_centre.own_discoveries() {
            Ok(own) => own,
            Err(why) => {
                small(
                    ui,
                    "Your saved cheats could not be read just now, so they are not listed here. \
                     They have not been changed.",
                );
                egui::CollapsingHeader::new("Technical details")
                    .id_salt("museum_own_unreadable")
                    .show(ui, |ui| small(ui, why));
                ui.add_space(kit::GAP);
                return;
            }
        };
        let mut open = None;
        let looking = !self.library_ready_for_saves()
            || (!library.games.is_empty() && !self.cheats_centre.saved_known);
        if own.is_empty() && looking {
            small(ui, "Looking at your saved cheats\u{2026}");
        } else if own.is_empty() {
            ui.horizontal_wrapped(|ui| {
                small(ui, "No cheats are saved for a game in your library yet.");
                if kit::secondary_button(ui, "Open the Cheats Centre").clicked() {
                    open = Some(None);
                }
            });
        }
        let (confirmed, experimental) = grouped(&own);
        for (heading, games) in [(CONFIRMED_BY_YOU, confirmed), (EXPERIMENTAL, experimental)] {
            if games.is_empty() {
                continue;
            }
            ui.label(
                egui::RichText::new(format!("{heading} ({})", games.len()))
                    .size(kit::BODY)
                    .strong(),
            );
            for own in games.iter().take(MAX_ROWS) {
                let Some(game) = library.game(own.game) else {
                    continue;
                };
                ui.horizontal_wrapped(|ui| {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(game.shown_title())
                                .size(kit::BODY)
                                .strong(),
                        )
                        .wrap(),
                    );
                    small(ui, format!("{} · {}", game.system_name(), row_words(*own)));
                    let button = kit::secondary_button(ui, "Open its cheats");
                    button.widget_info(|| {
                        egui::WidgetInfo::labeled(
                            egui::WidgetType::Button,
                            true,
                            format!("Open the cheats of {}", game.shown_title()),
                        )
                    });
                    if button.clicked() {
                        open = Some(Some(own.game));
                    }
                });
            }
            if games.len() > MAX_ROWS {
                small(
                    ui,
                    format!("and {} more in the Cheats Centre", games.len() - MAX_ROWS),
                );
            }
            ui.add_space(6.0);
        }
        ui.add_space(kit::GAP);
        if let Some(game) = open {
            if let Some(game) = game {
                // The same game on every page: it is not picked again there.
                self.select_game(game);
                self.cheats_centre.pick(game);
            }
            self.go(Route::Section(Section::CheatsMods));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn own(game: i64, cheats: usize, confirmed: usize) -> Own {
        Own {
            game,
            cheats,
            confirmed,
        }
    }

    #[test]
    fn a_game_is_confirmed_only_when_the_person_saw_one_of_its_cheats_work() {
        let (confirmed, experimental) = grouped(&[own(1, 3, 0), own(2, 2, 1), own(3, 1, 1)]);
        assert_eq!(confirmed, vec![own(2, 2, 1), own(3, 1, 1)]);
        assert_eq!(experimental, vec![own(1, 3, 0)]);
    }

    #[test]
    fn a_row_counts_confirmed_and_experimental_cheats_apart_and_never_says_verified() {
        assert_eq!(
            row_words(own(1, 3, 0)),
            "3 cheats saved, none confirmed by you yet"
        );
        assert_eq!(
            row_words(own(1, 1, 1)),
            "1 cheat saved, all confirmed by you"
        );
        assert_eq!(
            row_words(own(1, 3, 2)),
            "3 cheats saved: 2 confirmed by you, 1 experimental"
        );
        for words in [own(1, 3, 0), own(1, 1, 1), own(1, 3, 2)].map(row_words) {
            assert!(!words.to_lowercase().contains("verified"), "{words}");
        }
        assert!(!CONFIRMED_BY_YOU.to_lowercase().contains("verified"));
        assert!(EXPERIMENTAL.contains("not verified"));
    }

    /// Opened before the library is read, the Museum does not count: an answer
    /// of "none" then would be wrong and would stand until the next count.
    #[test]
    fn saved_cheats_are_not_counted_before_the_library_is_read() {
        let mut centre = crate::gui_v2::cheats_centre::CheatsCentre::default();
        let nothing = std::sync::Arc::new(crate::gui_v2::library::Library::default());
        centre.count_saved(&egui::Context::default(), &nothing);
        assert!(!centre.saved_known);
        assert!(!centre.is_counting());
    }
}
