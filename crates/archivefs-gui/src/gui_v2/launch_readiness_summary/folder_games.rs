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
    let folder = found.scummvm_games_folder();
    ui.add_space(theme::SPACE_SM);
    ui.strong("This folder holds more than one game");
    ui.label("Choose which one Play starts:");
    for (id, title) in games {
        if ui.radio(now == Some(id), title).clicked() && now != Some(id) {
            chosen = Some(id.to_string());
        }
    }
    let note = egui::Id::new(("scummvm-folder-choice", path));
    if let Some((id, folder)) = chosen.zip(folder) {
        match choose_game_in_folder(&folder, &id) {
            Ok(()) => {
                ui.data_mut(|data| data.remove::<String>(note));
                workflows.read_game_again(ui.ctx());
            }
            Err(why) => {
                ui.data_mut(|data| data.insert_temp(note, why));
            }
        }
    }
    if let Some(why) = ui.data(|data| data.get_temp::<String>(note)) {
        ui.label(format!("Your choice could not be saved: {why}"));
    }
}
