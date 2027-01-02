//! A ScummVM folder that holds more than one game: which one Play starts, and
//! the choice of another.

use crate::gui_v2::{App, library::Game};
use crate::selected_evidence_page::SelectedEvidenceState;
use crate::ui::theme;
use archivefs_core::scummvm_detection::choose_game_in_folder;
use eframe::egui;

/// Under the card of a ScummVM game folder. Draws nothing for one game.
pub(in crate::gui_v2) fn show(app: &mut App, ui: &mut egui::Ui, game: &Game) {
    if game.archive.archive_kind != "scummvm_directory" {
        return;
    }
    let Some(workflows) = app.native_workflows.as_mut() else {
        return;
    };
    let path = &game.archive.absolute_path;
    let SelectedEvidenceState::Ready { report, .. } =
        &workflows.app.selected_evidence_ui.selected_evidence
    else {
        return;
    };
    if report.path != *path {
        return;
    }
    let found = &report.game_identity_report;
    let now = found.verified_scummvm_game_id();
    let mut chosen = None;
    let mut games = found.scummvm_games_in_folder().peekable();
    if games.peek().is_none() {
        return;
    }
    ui.add_space(theme::SPACE_SM);
    ui.strong("This folder holds more than one game");
    ui.label("Choose which one Play starts:");
    for (id, title) in games {
        if ui.radio(now == Some(id), title).clicked() && now != Some(id) {
            chosen = Some(id.to_string());
        }
    }
    if let Some(id) = chosen {
        choose_game_in_folder(path, &id);
        workflows.recheck_readiness_in_place(ui.ctx());
    }
}
