//! Saves page: an Original Xbox game's saves inside xemu's virtual hard
//! drives.
//!
//! The drives are read by the worker, only while the process scan proves no
//! xemu is running (`archivefs_core::save_library::xbox_drive`). A save is
//! this game's when the console's own folder for it is named after the
//! game's verified Xbox title ID. A copy of one save can be exported; nothing
//! is ever written into a drive from here.

use crate::ui::theme;
use archivefs_core::save_library::xbox_drive::{self, DriveSaves};
use eframe::egui;
use std::path::PathBuf;

/// Said under the list: what this page does and does not do with a drive.
pub(super) const DRIVE_NOTE: &str = "Original Xbox saves live inside xemu's virtual hard drive. EmuWiz reads the drive only while xemu is closed and never writes into it from here. Export a copy keeps one save outside the drive. These saves cannot be edited in the Save Editor yet.";

const PICK_SLOT: &str = "xbox_save_export";

#[derive(Default)]
pub(super) struct State {
    pub(super) job: Option<u64>,
    /// Every xemu drive and its saves, as the worker last read them. `None`
    /// until read; cleared when the saves are listed again.
    pub(super) drives: Option<Vec<DriveSaves>>,
    pub(super) feedback: Option<(bool, String)>,
    /// The save waiting for the person to choose where its copy goes:
    /// (drive, title ID, save ID).
    export: Option<(PathBuf, String, String)>,
}

pub(super) enum Job {
    Read,
    Export {
        drive: PathBuf,
        title_id: String,
        save_id: String,
        destination: PathBuf,
    },
}

pub(super) enum Outcome {
    Read(Vec<DriveSaves>),
    Exported(Result<PathBuf, String>),
}

/// Backend worker entry point.
pub(super) fn run(job: Job) -> Outcome {
    match job {
        Job::Read => Outcome::Read(read_drives()),
        Job::Export {
            drive,
            title_id,
            save_id,
            destination,
        } => {
            let observer = archivefs_core::save_snapshots::history::default_closure_observer();
            use archivefs_core::save_snapshots::tree_restore::safety::{
                EmulatorQuiescence, QuiescenceProvider,
            };
            if observer.observe(&xbox_drive::drive_binding(&drive)) != EmulatorQuiescence::Closed {
                return Outcome::Exported(Err(
                    "Close xemu first: EmuWiz never reads a drive xemu may be using.".into(),
                ));
            }
            Outcome::Exported(
                xbox_drive::export_save(&drive, &title_id, &save_id, &destination)
                    .map_err(|e| e.to_string()),
            )
        }
    }
}

/// Every xemu that could be started, each with the drive its own settings
/// name, Play's first. Settings files are only read.
fn read_drives() -> Vec<DriveSaves> {
    #[cfg(test)]
    return Vec::new();
    #[cfg(not(test))]
    {
        let chosen = crate::emulator_install_choice::chosen_program("xemu");
        let Some(roots) = crate::emulator_setup::readiness_input::xemu_launch_roots(
            chosen.as_deref(),
            Vec::new(),
        ) else {
            return Vec::new();
        };
        let play = archivefs_core::launch::xemu_choice(&roots, None)
            .ok()
            .map(|choice| choice.profile_id);
        let drives: Vec<(String, PathBuf)> =
            archivefs_core::launch::xemu_installs(&roots, play.as_deref())
                .into_iter()
                .filter_map(|install| Some((install.profile_id, install.drive?)))
                .collect();
        xbox_drive::saves_on_drives(
            &drives,
            play.as_deref(),
            &archivefs_core::save_snapshots::history::default_closure_observer(),
        )
    }
}

pub(super) fn receive(app: &mut super::App, id: u64, outcome: Outcome) -> (String, bool) {
    let state = &mut app.saves_states.xbox;
    if state.job == Some(id) {
        state.job = None;
    }
    match outcome {
        Outcome::Read(drives) => {
            state.drives = Some(drives);
            ("Xbox drives checked. No files were changed.".into(), true)
        }
        Outcome::Exported(Ok(folder)) => {
            let message = format!(
                "A copy of the save is in {}. The drive was not changed.",
                folder.display()
            );
            state.feedback = Some((true, message.clone()));
            (message, true)
        }
        Outcome::Exported(Err(why)) => {
            let message = format!("The save was not exported. The drive was not changed. {why}");
            state.feedback = Some((false, message.clone()));
            (message, false)
        }
    }
}

pub(super) fn job_failed(app: &mut super::App, error: &str) {
    let state = &mut app.saves_states.xbox;
    state.job = None;
    state.feedback = Some((
        false,
        format!("The step did not finish. The drive was not changed. {error}"),
    ));
}

/// Whether this game is an Original Xbox game (not Xbox 360).
pub(super) fn is_xbox_game(game: &super::library::Game) -> bool {
    super::cheat_finder_page::screens::is_xbox(&game.platform)
}

fn size_text(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}

/// The Xbox section of an Xbox game's Saves page.
pub(super) fn show(ui: &mut egui::Ui, app: &mut super::App, game: &super::library::Game) {
    ui.add_space(theme::SPACE_SM);
    ui.heading("Xbox saves");
    let busy = app.saves_states.xbox.job.is_some();
    if app.saves_states.xbox.drives.is_none() && !busy {
        app.start_xbox_saves("Reading Xbox drives", Job::Read);
    }
    // Only a chosen folder consumes the waiting save; a cancelled pick
    // leaves nothing behind but the waiting choice, replaced by the next.
    if let Some(destination) = crate::ui::picker::take(ui.ctx(), egui::Id::new(PICK_SLOT))
        && let Some((drive, title_id, save_id)) = app.saves_states.xbox.export.take()
    {
        app.start_xbox_saves(
            "Exporting an Xbox save",
            Job::Export {
                drive,
                title_id,
                save_id,
                destination,
            },
        );
    }
    let Some(drives) = app.saves_states.xbox.drives.clone() else {
        ui.weak("Reading xemu's drives…");
        return;
    };
    if drives.is_empty() {
        ui.weak("No xemu with a virtual hard drive was found. Set up xemu in Emulator Setup to play Original Xbox games and keep their saves.");
        return;
    }
    for drive in &drives {
        if let Err(why) = &drive.listing {
            ui.colored_label(
                theme::warning(ui),
                format!("{}: {why}", drive.drive.display()),
            );
        }
    }
    let title_id = game
        .archive
        .identity_report
        .as_ref()
        .and_then(|report| report.verified_xbox_title_id())
        .map(str::to_string);
    let Some(title_id) = title_id else {
        ui.label("EmuWiz has not read this game's Xbox title ID, so it cannot tell which saves on the drive are its. Saves are never matched by name alone.");
        ui.weak(DRIVE_NOTE);
        return;
    };
    let saves = xbox_drive::saves_for_title(&drives, &title_id);
    if saves.is_empty() {
        ui.weak("No saves for this game on any xemu drive.");
    }
    for (drive, save) in saves {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.strong(save.save_name.as_deref().unwrap_or("Unnamed save"));
                if let Some(title) = &save.title_name {
                    ui.label(format!("· {title}"));
                }
                ui.label(format!(
                    "· {} · {} file(s)",
                    size_text(save.size_bytes),
                    save.files.len()
                ));
            });
            ui.weak(if drive.in_use_by_play {
                format!("On the drive Play uses ({})", drive.drive.display())
            } else {
                format!(
                    "On another xemu's drive, not used by Play ({})",
                    drive.drive.display()
                )
            });
            ui.label(
                egui::RichText::new(format!(
                    "Matched by the console's own folder for title ID {}: not a confirmed identity.",
                    save.title_id
                ))
                .color(theme::muted(ui)),
            );
            if ui
                .add_enabled(!busy, egui::Button::new("Export a copy…"))
                .on_hover_text("Copies this save's files out of the drive into a folder you choose. The drive is only read.")
                .clicked()
            {
                app.saves_states.xbox.export = Some((
                    drive.drive.clone(),
                    save.title_id.clone(),
                    save.save_id.clone(),
                ));
                crate::ui::picker::request(
                    ui.ctx(),
                    egui::Id::new(PICK_SLOT),
                    crate::ui::picker::PickRequest::folder("Choose where to put the copy"),
                );
            }
        });
    }
    if let Some((ok, message)) = &app.saves_states.xbox.feedback {
        let color = if *ok {
            theme::success(ui)
        } else {
            theme::warning(ui)
        };
        ui.colored_label(color, message);
    }
    ui.weak(DRIVE_NOTE);
}
