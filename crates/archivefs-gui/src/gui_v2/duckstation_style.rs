//! APOLLO looks for PlayStation games in Browse & Play: choose a look,
//! Preview exactly which DuckStation settings change, Apply, press Play, Undo.
//!
//! The settings are written into DuckStation's own per-game settings file for
//! this disc (core [`archivefs_core::apollo::duckstation::graphics`] does the
//! work): only the resolution, texture smoothing and geometry correction, and
//! only while DuckStation is closed. The person's global settings, other
//! discs and any value they set for this disc themselves are left alone, and
//! Undo keeps any change they made since. The file is named by the serial the
//! disc itself states, in the folder of the DuckStation Play starts.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use archivefs_core::apollo::VisualPreset;
use archivefs_core::apollo::duckstation::graphics::{
    self, DuckStationStores, PreviewRow, disc_serial, game_ini_path, kept_note,
};
use archivefs_core::apollo::duckstation::{duckstation_run_state, installation};
use eframe::egui;

use crate::ui::components::{StatusTone, banner, technical_details};

const LOOKS: [VisualPreset; 3] = [
    VisualPreset::Original,
    VisualPreset::Balanced,
    VisualPreset::SmoothHd,
];

/// Everything the panel needs about one disc, found off the interface thread.
#[derive(Debug, Clone)]
pub(super) struct DuckSetup {
    game_ini: PathBuf,
    serial: String,
    /// The program of the DuckStation copy, for the running check; `None` for
    /// a Flatpak.
    program: Option<PathBuf>,
    label: String,
    stores: DuckStationStores,
    /// Whether an earlier Apply for this disc can be undone, read when the
    /// panel opened and after each Apply or Undo (never in the redraw).
    can_undo: bool,
}

enum Setup {
    Running(Receiver<Result<DuckSetup, String>>),
    Ready(Result<DuckSetup, String>),
}

#[derive(Default)]
pub(super) struct DuckStationStyleState {
    /// Set by the "Open Emulator Setup" button; the page drains it next frame.
    pub(super) open_setup: bool,
    game: Option<i64>,
    setup: Option<Setup>,
    /// `None` = leave DuckStation's settings for this disc alone.
    look: Option<VisualPreset>,
    replace_mine: bool,
    preview: Option<Result<Vec<PreviewRow>, String>>,
    message: Option<(StatusTone, String)>,
    job: Option<Receiver<(StatusTone, String, bool)>>,
    preview_job: Option<Receiver<Result<Vec<PreviewRow>, String>>>,
    can_undo: Option<bool>,
}

/// Whether the PlayStation 1 picture-style panel can be reached. OFF in
/// dev.10.7 (ORACLE 2026-12-25) until a non-author has seen it work through
/// EmuWiz in a window; then `true` in a one-line commit. The code stays.
pub(super) const DUCKSTATION_STYLES_SHOWN: bool = false;

/// PlayStation (the first one) only.
pub(super) fn applies_to_platform(platform: &str) -> bool {
    let name: String = platform
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_lowercase();
    matches!(
        name.as_str(),
        "playstation" | "sonyplaystation" | "playstation1" | "sonyplaystation1" | "ps1" | "psx"
    )
}

fn stores() -> Result<DuckStationStores, String> {
    Ok(DuckStationStores {
        journal: archivefs_core::app_dirs::data_path("duckstation-style-journal.json")
            .map_err(|e| e.to_string())?,
        backups: archivefs_core::app_dirs::data_path("duckstation-settings-backups")
            .map_err(|e| e.to_string())?,
    })
}

/// The DuckStation Play starts and the disc's own serial. Reads the disc.
fn discover(path: &Path) -> Result<DuckSetup, String> {
    let found = installation::play_installation()?;
    graphics::require_started(&found.settings_file())?;
    let serial = disc_serial(path)?;
    let game_ini = game_ini_path(&found.game_settings_dir(), &serial)?;
    let stores = stores()?;
    Ok(DuckSetup {
        can_undo: graphics::can_undo(&stores, &game_ini),
        stores,
        game_ini,
        serial,
        program: found.program.clone(),
        label: found.label.clone(),
    })
}

pub(super) fn show(
    ui: &mut egui::Ui,
    state: &mut DuckStationStyleState,
    game_id: i64,
    path: &Path,
) {
    if state.game != Some(game_id) {
        *state = DuckStationStyleState {
            game: Some(game_id),
            replace_mine: false,
            ..DuckStationStyleState::default()
        };
    }
    if state.setup.is_none() {
        let (tx, rx) = mpsc::channel();
        let (path, ctx) = (path.to_path_buf(), ui.ctx().clone());
        std::thread::Builder::new()
            .name("apollo-duckstation-discovery".into())
            .spawn(move || {
                let _ = tx.send(discover(&path));
                ctx.request_repaint();
            })
            .ok();
        state.setup = Some(Setup::Running(rx));
    }
    if let Some(Setup::Running(rx)) = &state.setup {
        match rx.try_recv() {
            Ok(found) => state.setup = Some(Setup::Ready(found)),
            Err(TryRecvError::Disconnected) => {
                state.setup = Some(Setup::Ready(Err("The check did not finish.".into())));
            }
            Err(TryRecvError::Empty) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Checking this disc and your DuckStation…");
                });
                return;
            }
        }
    }
    let setup = match &state.setup {
        Some(Setup::Ready(Ok(setup))) => setup.clone(),
        Some(Setup::Ready(Err(reason))) => {
            banner(
                ui,
                "Picture styles are not available for this game",
                reason,
                StatusTone::Info,
            );
            if ui.button("Open Emulator Setup").clicked() {
                state.open_setup = true;
            }
            return;
        }
        _ => return,
    };
    let stores = setup.stores.clone();
    if let Some(rx) = &state.job {
        match rx.try_recv() {
            Ok((tone, text, can_undo)) => {
                state.message = Some((tone, text));
                state.can_undo = Some(can_undo);
                state.job = None;
                state.preview = None;
            }
            Err(TryRecvError::Disconnected) => {
                state.job = None;
                state.preview = None;
            }
            Err(TryRecvError::Empty) => {}
        }
    }

    ui.small("The style is for this disc only; other discs of a set have their own settings.");
    let mut changed = false;
    if ui
        .radio(state.look.is_none(), "DuckStation's own settings")
        .on_hover_text("Play with your own emulator settings, unchanged.")
        .clicked()
    {
        state.look = None;
        changed = true;
    }
    for look in LOOKS {
        if ui.radio(state.look == Some(look), look.label()).clicked() {
            state.look = Some(look);
            changed = true;
        }
        // Under its name, so it wraps inside a narrow side panel.
        ui.indent(look.label(), |ui| {
            ui.label(egui::RichText::new(look.summary()).weak());
        });
    }
    let mut keep_mine = !state.replace_mine;
    if ui
        .checkbox(&mut keep_mine, "Keep my own settings for this game")
        .on_hover_text(
            "Leaves any setting this game's DuckStation file already has exactly as you set it.",
        )
        .changed()
    {
        state.replace_mine = !keep_mine;
        changed = true;
    }
    let plan = state.look.and_then(graphics::plan).unwrap_or_default();
    // The file is looked at on a worker thread, once per change, never in the
    // redraw.
    if changed || (state.preview.is_none() && state.preview_job.is_none()) {
        let (tx, rx) = mpsc::channel();
        let (game_ini, plan, ctx) = (setup.game_ini.clone(), plan.clone(), ui.ctx().clone());
        std::thread::Builder::new()
            .name("apollo-duckstation-preview".into())
            .spawn(move || {
                let _ = tx.send(graphics::preview(&game_ini, &plan));
                ctx.request_repaint();
            })
            .ok();
        state.preview = None;
        state.preview_job = Some(rx);
    }
    if let Some(rx) = &state.preview_job {
        match rx.try_recv() {
            Ok(rows) => {
                state.preview = Some(rows);
                state.preview_job = None;
            }
            Err(TryRecvError::Disconnected) => {
                state.preview = Some(Err("The check did not finish.".into()));
                state.preview_job = None;
            }
            Err(TryRecvError::Empty) => {}
        }
    }

    if let Some(Ok(rows)) = &state.preview
        && !state.replace_mine
        && let Some(note) = kept_note(rows)
    {
        ui.label(note);
    }
    if let Some(Err(error)) = &state.preview {
        ui.label(
            egui::RichText::new(format!(
                "This game's settings file can't be changed safely: {}. EmuWiz leaves it exactly as it is.",
                error.trim_end_matches('.')
            ))
            .color(ui.visuals().warn_fg_color),
        );
    }

    let blocked =
        matches!(state.preview, Some(Err(_))) || state.job.is_some() || state.preview.is_none();
    ui.small("Only resolution, texture smoothing and geometry correction for this disc are written. Close DuckStation before applying; the style applies from the next start of the game. Undo belongs to the DuckStation folder used at the time of Apply.");
    let can_undo = state.can_undo.unwrap_or(setup.can_undo);
    ui.horizontal_wrapped(|ui| {
        if ui
            .add_enabled(!blocked && !plan.is_empty(), egui::Button::new("Apply"))
            .on_hover_text("Saves the style into this game's DuckStation settings, after backing them up. Press Play to see it.")
            .clicked()
            && let Some(look) = state.look
        {
            let (tx, rx) = mpsc::channel();
            let (stores, setup, replace, ctx) =
                (stores.clone(), setup.clone(), state.replace_mine, ui.ctx().clone());
            std::thread::Builder::new()
                .name("apollo-duckstation-apply".into())
                .spawn(move || {
                    let plan = graphics::plan(look).unwrap_or_default();
                    let run = || duckstation_run_state(setup.program.as_deref());
                    let outcome = match graphics::apply(&stores, &setup.game_ini, look, &plan, replace, &run) {
                        Ok(r) if r.written == 0 && r.kept_yours > 0 => (
                            StatusTone::Info,
                            "Nothing was changed: this disc's own settings already cover these, and they are kept.".to_string(),
                        ),
                        Ok(r) if r.written == 0 => (
                            StatusTone::Info,
                            "Nothing needed changing: DuckStation already has this style.".to_string(),
                        ),
                        Ok(_) => (
                            StatusTone::Success,
                            format!("{} applied to this game. Press Play to see it.", look.label()),
                        ),
                        Err(e) => (StatusTone::Blocked, format!("Nothing was changed: {e}")),
                    };
                    let can_undo = graphics::can_undo(&stores, &setup.game_ini);
                    let _ = tx.send((outcome.0, outcome.1, can_undo));
                    ctx.request_repaint();
                })
                .ok();
            state.job = Some(rx);
        }
        if ui
            .add_enabled(can_undo && state.job.is_none(), egui::Button::new("Undo last change"))
            .on_hover_text("Puts back what these settings were before Apply. Anything you changed yourself since stays as you set it.")
            .clicked()
        {
            let (tx, rx) = mpsc::channel();
            let (stores, setup, ctx) = (stores.clone(), setup.clone(), ui.ctx().clone());
            std::thread::Builder::new()
                .name("apollo-duckstation-undo".into())
                .spawn(move || {
                    let run = || duckstation_run_state(setup.program.as_deref());
                    let outcome = match graphics::undo(&stores, &setup.game_ini, &run) {
                        Ok(Some(r)) if r.file_missing => (
                            StatusTone::Info,
                            "This disc's settings file is gone, so there was nothing to put back. The record was dropped.".to_string(),
                        ),
                        Ok(Some(r)) if r.kept_as_you_set.is_empty() => (
                            StatusTone::Success,
                            format!("Undone: {} setting(s) put back.", r.restored),
                        ),
                        Ok(Some(r)) => (
                            StatusTone::Success,
                            format!(
                                "Undone: {} put back. Kept as you set them: {}.",
                                r.restored,
                                r.kept_as_you_set.join(", ")
                            ),
                        ),
                        Ok(None) => (StatusTone::Info, "Nothing to undo.".to_string()),
                        Err(e) => (StatusTone::Blocked, format!("Undo failed: {e}")),
                    };
                    let can_undo = graphics::can_undo(&stores, &setup.game_ini);
                    let _ = tx.send((outcome.0, outcome.1, can_undo));
                    ctx.request_repaint();
                })
                .ok();
            state.job = Some(rx);
        }
    });
    if state.job.is_some() {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label("Working…");
        });
    }
    if let Some((tone, text)) = &state.message {
        let colour = match tone {
            StatusTone::Blocked | StatusTone::Warning => ui.visuals().warn_fg_color,
            _ => ui.visuals().text_color(),
        };
        ui.label(egui::RichText::new(text).color(colour));
    }

    technical_details(ui, ("apollo_duckstation_details", game_id), |ui| {
        ui.label(format!(
            "Saved in {}'s own settings for this game (disc {}).",
            setup.label, setup.serial
        ));
        match &state.preview {
            Some(Ok(rows)) if rows.is_empty() => {
                ui.label("Nothing would change.");
            }
            Some(Ok(rows)) => {
                for row in rows {
                    let now = row.current.as_deref().unwrap_or("DuckStation's own");
                    let new = if row.unchanged {
                        format!("{} (same)", row.new)
                    } else if row.overrides_yours && state.replace_mine {
                        format!("{} (replaces your value)", row.new)
                    } else if row.overrides_yours {
                        format!("{} (skipped: yours kept)", row.new)
                    } else {
                        row.new.to_string()
                    };
                    ui.label(egui::RichText::new(row.label).strong());
                    ui.add(egui::Label::new(format!("Now: {now}    New: {new}")).wrap());
                }
            }
            _ => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_panel_belongs_to_the_first_playstation_only() {
        for yes in ["PlayStation", "Sony - PlayStation", "PS1", "PSX"] {
            assert!(applies_to_platform(yes), "{yes}");
        }
        for no in [
            "Sony - PlayStation 2",
            "PlayStation Portable",
            "PS2",
            "PlayStation 3",
            "Commodore Amiga",
        ] {
            assert!(!applies_to_platform(no), "{no}");
        }
    }
}
