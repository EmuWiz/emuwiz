//! Doctor's finding about storage that is not connected: which folder, how many
//! games, and that they are kept. Read from what the library load already
//! found; nothing is looked at here.

use super::App;
use super::home_blue::front::{storage_line, storage_title};
use super::routes::{Route, Section};
use crate::ui::components::{ActionStyle, action_button, card};
use eframe::egui;

const FOLDERS_NAMED: usize = 5;

impl App {
    pub(super) fn doctor_storage_card(&mut self, ui: &mut egui::Ui) {
        let away = &self.library.storage_findings;
        if away.is_empty() {
            return;
        }
        let (mut folders, mut missing) = (false, false);
        card(ui, |ui| {
            ui.strong(storage_title(away));
            for (finding, games) in away.iter().take(FOLDERS_NAMED) {
                ui.label(storage_line(finding, *games));
            }
            if let Some(more @ 1..) = away.len().checked_sub(FOLDERS_NAMED) {
                ui.label(format!("And {more} more folders."));
            }
            ui.label("Nothing has been removed from your library. If a drive or network folder is not connected, connect it and scan your library again.");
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
    use archivefs_core::catalogue_health::{FolderFinding, FolderState};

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
        assert!(!shown(&mut app).contains("Unavailable storage"));
        let mut library = (*app.library).clone();
        library.storage_findings = vec![(
            FolderFinding {
                folder: "/emuwiz-test/disk".into(),
                state: FolderState::Away,
            },
            1200,
        )];
        app.library = std::sync::Arc::new(library);
        let text = shown(&mut app);
        assert!(text.contains("Unavailable storage: 1,200 games"), "{text}");
        assert!(
            text.contains("/emuwiz-test/disk · 1,200 games: the drive or mount is not connected"),
            "{text}"
        );
    }
}
