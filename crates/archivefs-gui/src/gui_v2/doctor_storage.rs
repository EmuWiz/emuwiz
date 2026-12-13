//! Doctor's finding about storage that is not connected: which folder, how many
//! games, and that they are kept. Read from what the library load already
//! found; nothing is looked at here.

use super::App;
use super::routes::{Route, Section};
use crate::ui::components::{ActionStyle, action_button, card};
use archivefs_core::catalogue_health::FolderState;
use eframe::egui;

const FOLDERS_NAMED: usize = 5;

fn line(state: FolderState, folder: &str, games: usize) -> String {
    let games = match games {
        0 => String::new(),
        1 => " 1 game is kept in your list.".into(),
        many => format!(" {many} games are kept in your list."),
    };
    match state {
        FolderState::Away => format!("{folder} is not connected, or is empty.{games}"),
        FolderState::NotResponding => format!("{folder} does not answer.{games}"),
        FolderState::NotConfirmed => {
            format!(
                "{folder} is there, but it does not look like the storage that was scanned.{games}"
            )
        }
    }
}

impl App {
    pub(super) fn doctor_storage_card(&mut self, ui: &mut egui::Ui) {
        let away = &self.library.storage_away;
        if away.is_empty() {
            return;
        }
        let (mut folders, mut missing) = (false, false);
        card(ui, |ui| {
            ui.strong("Some of your game storage is not available");
            for (finding, games) in away.iter().take(FOLDERS_NAMED) {
                ui.label(line(
                    finding.state,
                    &finding.folder.to_string_lossy(),
                    *games,
                ));
            }
            if let Some(more @ 1..) = away.len().checked_sub(FOLDERS_NAMED) {
                ui.label(format!("And {more} more folders."));
            }
            ui.label("EmuWiz does not treat these games as deleted. Connect the drive or network folder, then scan your library again.");
            ui.horizontal_wrapped(|ui| {
                folders =
                    action_button(ui, "Review game folders", ActionStyle::Primary, true).clicked();
                missing = action_button(ui, "Review missing games", ActionStyle::Secondary, true)
                    .clicked();
            });
        });
        ui.add_space(8.0);
        if folders {
            self.go(Route::Section(Section::Sources));
        } else if missing {
            self.problem_nav.focus_missing_review = true;
            self.go(Route::Section(Section::Problems));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui_v2::tests::{fixture, frame, text};
    use archivefs_core::catalogue_health::FolderFinding;

    #[test]
    fn doctor_names_storage_that_is_not_available_and_says_the_games_are_kept() {
        let context = egui::Context::default();
        let mut app = fixture(&context);
        app.simple.enabled = true;
        app.loaded = true;
        app.router.go(Route::Section(Section::Setup));
        let shown = |app: &mut App| {
            frame(&context, app, [1440.0, 1600.0]);
            text(&frame(&context, app, [1440.0, 1600.0])).join("\n")
        };
        assert!(!shown(&mut app).contains("game storage is not available"));
        let mut library = (*app.library).clone();
        library.set_storage(&[FolderFinding {
            folder: "/emuwiz-test/disk".into(),
            state: FolderState::Away,
        }]);
        library.storage_away[0].1 = 1200;
        app.library = std::sync::Arc::new(library);
        let text = shown(&mut app);
        assert!(
            text.contains("Some of your game storage is not available"),
            "{text}"
        );
        assert!(
            text.contains("/emuwiz-test/disk is not connected, or is empty. 1200 games are kept"),
            "{text}"
        );
    }
}
