//! "Track this save from now on" on the Saves page (S1): the person confirms
//! that a save an observed session read belongs to the game, and can take
//! that back. All rules, the backup first and the sealed records are the
//! core's (`sram_provenance::adopt`); this is the offer, the explicit
//! confirm and Undo.

use super::{App, library::Game};
use crate::ui::theme;
use archivefs_core::sram_provenance::{AdoptedSave, AdoptionOffer};
use eframe::egui;
use std::path::PathBuf;

#[derive(Default)]
pub(super) struct State {
    pub(super) offers: Vec<AdoptionOffer>,
    pub(super) adopted: Vec<AdoptedSave>,
    pub(super) job: Option<u64>,
    /// The offer whose confirm is open: nothing is recorded before its
    /// second, explicit click.
    pub(super) confirming: Option<(String, PathBuf)>,
    pub(super) message: Option<Result<String, String>>,
}

#[derive(Clone, Debug)]
pub(super) enum Job {
    Confirm {
        session: String,
        save: PathBuf,
    },
    Withdraw {
        id: String,
    },
    /// The person's game choices for states matched by file name, written
    /// whole to their small private file.
    RememberStateChoices(archivefs_core::save_library::state_names::Associations),
}

/// Worker: nothing here touches the save except the verified backup the
/// core makes first.
pub(super) fn run(job: Job) -> Result<String, String> {
    match job {
        Job::Confirm { session, save } => {
            // Confirming backs the save up first: one fresh look at its drive.
            archivefs_core::bounded_paths::refuse_unless_answering(&save)?;
            archivefs_core::sram_provenance::adopt_existing_save(&session, &save).map(|done| {
                format!(
                    "{} is tracked from now on. It was backed up first (backup {}). Its earlier history was not observed.",
                    shown_name(&done.save),
                    done.backup_snapshot
                )
            })
        }
        Job::RememberStateChoices(names) => {
            archivefs_core::save_library::state_names::default_path()
                .map_err(|e| e.to_string())
                .and_then(|path| names.save(&path))
                .map(|()| "Your choice of game is remembered. No save was changed.".into())
                .map_err(|why| format!("Your choice could not be remembered: {why}"))
        }
        Job::Withdraw { id } => archivefs_core::sram_provenance::withdraw_adoption(&id).map(|()| {
            "Your confirmation was taken back. The save and its backup were not changed.".into()
        }),
    }
}

/// The save's file name, as a person reads it; the full path is on hover.
fn shown_name(path: &std::path::Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// The same join as a save's origin: the game's own verified content
/// SHA-256, or its own file when no recorded hash disagrees.
fn for_game(game: Option<&Game>, sha256: &str, cartridge: &std::path::Path) -> bool {
    game.is_none_or(|game| super::saves_states::content_belongs_to_game(sha256, cartridge, game))
}

pub(super) const OFFER: &str = "EmuWiz saw this game read this save, but did not see it being made. If it is this game's save, you can have it tracked from now on. EmuWiz backs it up first, and you can take this back.";
pub(super) const CONFIRM: &str = "You are confirming that this save belongs to this game. EmuWiz records that as your statement, not as something it observed: the save's earlier history stays unknown.";
pub(super) const CONFIRMED: &str =
    "You confirmed this save belongs to this game. Its earlier history was not observed.";

pub(super) fn show(ui: &mut egui::Ui, app: &mut App, game: Option<&Game>) {
    let state = &app.saves_states.tracking;
    let offers: Vec<AdoptionOffer> = state
        .offers
        .iter()
        .filter(|o| for_game(game, &o.game_sha256, &o.cartridge_path))
        .cloned()
        .collect();
    let adopted: Vec<AdoptedSave> = state
        .adopted
        .iter()
        .filter(|a| for_game(game, &a.game_sha256, &a.cartridge_path))
        .cloned()
        .collect();
    if let Some(message) = &state.message {
        match message {
            Ok(text) => ui.label(text),
            Err(text) => ui.colored_label(theme::warning(ui), text),
        };
    }
    let busy = state.job.is_some();
    let confirming = state.confirming.clone();
    let mut start = None;
    let mut open = None;
    let mut close = false;
    for offer in &offers {
        ui.push_id(("track-save", &offer.session, &offer.save), |ui| {
            ui.strong(format!(
                "Save EmuWiz is not tracking: {}",
                shown_name(&offer.save)
            ))
            .on_hover_text(offer.save.display().to_string());
            ui.label(OFFER);
            let key = (offer.session.clone(), offer.save.clone());
            if confirming.as_ref() == Some(&key) {
                ui.colored_label(theme::warning(ui), CONFIRM);
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(!busy, egui::Button::new("Confirm: track this save"))
                        .clicked()
                    {
                        start = Some(Job::Confirm {
                            session: offer.session.clone(),
                            save: offer.save.clone(),
                        });
                    }
                    if ui.button("Cancel").clicked() {
                        close = true;
                    }
                });
            } else if ui
                .add_enabled(!busy, egui::Button::new("Track this save from now on…"))
                .clicked()
            {
                open = Some(key);
            }
        });
    }
    for save in &adopted {
        ui.push_id(("tracked-save", &save.id), |ui| {
            ui.strong(shown_name(&save.save))
                .on_hover_text(save.save.display().to_string());
            ui.label(format!(
                "{CONFIRMED} Confirmed {}.",
                super::history_view::format_time(u64::try_from(save.confirmed_at).unwrap_or(0))
            ));
            if ui
                .add_enabled(!busy, egui::Button::new("Undo: stop tracking this save"))
                .on_hover_text("Takes your confirmation back. The save and its backup are not changed, and nothing is deleted.")
                .clicked()
            {
                start = Some(Job::Withdraw {
                    id: save.id.clone(),
                });
            }
        });
    }
    let state = &mut app.saves_states.tracking;
    if close {
        state.confirming = None;
    }
    if let Some(key) = open {
        state.confirming = Some(key);
        state.message = None;
    }
    if let Some(job) = start {
        state.confirming = None;
        state.message = None;
        app.start_save_tracking(job);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Real run 2026-12-22: the tracking text showed the whole folder path.
    #[test]
    fn a_tracked_save_is_named_by_its_file_not_its_whole_path() {
        let save = std::path::Path::new("/home/someone/.config/retroarch/saves/Gambatte/Zelda.srm");
        assert_eq!(shown_name(save), "Zelda.srm");
        assert_eq!(shown_name(std::path::Path::new("/")), "/");
    }

    /// The card line for a save the player confirmed names it as their
    /// confirmation, never as EmuWiz's proof.
    #[test]
    fn a_confirmed_save_card_says_it_is_the_players_confirmation() {
        let line = super::super::saves_states::adopted_card_line(std::path::Path::new(
            "/roms/gb/Tetris (World).gb",
        ));
        assert!(line.contains("You confirmed this save belongs to Tetris (World)."));
        assert!(line.contains("not something EmuWiz observed"));
        assert!(!line.contains("Not matched"));
    }
}
